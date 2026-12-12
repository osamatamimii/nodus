//! The service: every domain composed into one, started and stopped in the
//! order the main process does it (`src/main/index.ts`, `registerIpc` and
//! `shutdown` in `src/main/ipc.ts`).

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use nodus_actions::Actions;
use nodus_board::Board;
use nodus_domain::{AppSettings, BoardNode, Event, EventSink, OpenCardRequest, SessionKind, SessionStatus};
use nodus_git::Git;
use nodus_platform::Env;
use nodus_platform::runner::{LocalRunner, Runner};
use nodus_platform::secrets::SafeStorage;
use nodus_sessions::agents::Agents;
use nodus_sessions::client::{ClientError, HostClient, HostLauncher, HostRunner, ProcessLauncher, Wiring};
use nodus_sessions::hooks::{self, HookEndpoint, StatusMachine, SystemClock};
use nodus_sessions::launch::{self, SpawnOptions};
use nodus_sessions::notify::{NotificationId, Notifier, Notify};
use nodus_store::Store;
use nodus_tools::{McpRelay, McpServer, StoreHandlers, StoreHandlersConfig};
use nodus_transcripts::Transcripts;
use nodus_updater::{RealSystem, Updater};
use nodus_views::{Views, ViewsConfig};
use nodus_voice::Voice;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, watch};

use crate::notifications::{NoNotifier, Notifications, SystemNotifier};
use crate::servers::Remotes;
use crate::shell::{AppShell, Headless, ShellPrompt, ShellWindow};
use crate::wiring::{
    Broadcast, CoreBrains, CoreMetas, CoreProjects, CoreRunner, CoreSessions, CoreUpdaterApp, CoreViewHost,
    CoreViewTools, StatusChange, StatusFanout,
};
use crate::{
    ActionsApi, AppApi, BoardApi, GitApi, GroupsApi, MenuApi, ProjectsApi, SessionsApi, SettingsApi, UpdatesApi,
    ViewsApi, VoiceApi,
};

/// How many events a slow subscriber may fall behind before it misses some.
const EVENT_BACKLOG: usize = 4096;

/// What `projects.add` without a path waits on: the folder the user picked,
/// or none when they cancelled.
pub type PickFolder = Pin<Box<dyn Future<Output = Option<PathBuf>> + Send>>;

/// The native dialogs the main process showed for a command. The app gives
/// the windowed ones; a headless server has none to give.
pub trait Dialogs: Send + Sync {
    /// The folder picker of Add Project (PLAT-068): title and button
    /// `Add Project`, message `Choose the local repository for this project`,
    /// folders only, with New Folder; a sheet on the main window when there
    /// is one.
    fn pick_folder(&self) -> PickFolder;
}

/// No dialogs: every picker comes back cancelled.
struct NoDialogs;

impl Dialogs for NoDialogs {
    fn pick_folder(&self) -> PickFolder {
        Box::pin(async { None })
    }
}

/// Run every time settings are applied (`applySettings`, PLAT-066): at
/// startup, before the window opens, and after every `settings.update`. The
/// app sets the theme source and syncs View › Focus Mode here; the
/// notifications and capture tracks hang the Dock badge and the double tap
/// on it.
pub type SettingsHook = Arc<dyn Fn(&AppSettings) + Send + Sync>;

/// Where the user's environment and `claude` come from.
pub enum EnvSource {
    /// Read the login shell's environment in the background, as the app does
    /// at startup (PLAT-010 step 4).
    Capture,
    /// This environment, now (tests, and a server that has its own).
    Given(Env),
}

/// Where the processes the core starts run, other than sessions' terminals:
/// git, the background `claude -p` calls and views' commands (SRV-005).
pub enum RunnerSource {
    /// Here, in this process, as the app always has ([`LocalRunner`]).
    Local,
    /// In the session host, through its `exec`, as the host's user: on a
    /// server `nodus-run`, never `nodus` ([`HostRunner`]). Programs are
    /// found there too.
    Host,
    /// This one (tests).
    Given(Arc<dyn Runner>),
}

/// How the core reaches its session host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMode {
    /// Starts one when none is running, as the app does (HOST-091), with
    /// [`NodusConfig::host_launcher`].
    Launch,
    /// Connects to the host already listening at this socket, which
    /// something else runs and restarts (systemd), and never starts one:
    /// it's waited for, tried every second, until it's up (SRV-004).
    Connect(PathBuf),
}

/// What the service starts with.
pub struct NodusConfig {
    /// The data folder: state.json and the rest (PLAT-003, PLAT-004).
    pub user_data: PathBuf,
    pub env: EnvSource,
    /// The windowed dialogs; none for a headless server or a test.
    pub dialogs: Option<Arc<dyn Dialogs>>,
    /// Where the core's own work runs (the login shell, transcript watchers,
    /// the session host client, timers).
    pub runtime: Handle,
    /// The home folder whose `.claude/projects` holds the transcripts
    /// (`os.homedir()`).
    pub home: PathBuf,
    /// The app around the core: its window, quitting, and the question about
    /// another version's sessions. None for a headless Nodus ([`Headless`]).
    pub shell: Option<Arc<dyn AppShell>>,
    /// How the user hears about sessions while the app is in the background.
    pub notifications: Notifications,
    /// How the session host is reached: started by the core, or already
    /// running on its own (`nodus serve`).
    pub host: HostMode,
    /// How a session host is started when none is running, in
    /// [`HostMode::Launch`]. None runs this binary as `Nodus host <socket>
    /// <key>` (HOST-091).
    pub host_launcher: Option<Arc<dyn HostLauncher>>,
    /// Where git, the background `claude -p` calls and views' commands run.
    pub runner: RunnerSource,
    /// GitHub and the OS as the updater reaches them. None for the real ones.
    pub updates: Option<Arc<dyn nodus_updater::System>>,
    /// Where the xAI key is sealed (0.9.4's safeStorage). None for the
    /// system's: the Keychain on macOS, `Local State` and DPAPI on Windows.
    pub secrets: Option<Arc<SafeStorage>>,
    /// What only a server gives: sessions' own tokens, git through its
    /// GitHub App, and a worktree per card ([`crate::hosting`]). None in the
    /// app, where none of that runs.
    pub hosting: Option<Arc<dyn crate::Hosting>>,
    /// More folders a board's pictures are in, after `board-images`: a
    /// server's uploads (SRV-163), which the board tools read pictures
    /// from (TOOL-111). None in the app.
    pub picture_dirs: Vec<PathBuf>,
    /// Where a board call's audio comes from (UI-344). None for the Mac's
    /// voice unit, after asking for the microphone (VOICE-009, VOICE-046).
    pub call_audio: Option<Arc<dyn crate::CallAudio>>,
    /// Where `voice:transcribe` sends recordings instead of xAI: for tests.
    pub voice_url: Option<String>,
    /// How long a session whose turn ended on an error another request can
    /// get past waits before it's sent `Continue.`, each time in a row, as
    /// many times as there are waits (16 QUEUE-015, QUEUE-016): 10 s, 30 s
    /// and 90 s; shorter for tests.
    pub continue_waits: Vec<std::time::Duration>,
    /// Counting which features get used (spec 29): the app gives its own
    /// process's ([`crate::usage::Setup::from_process`]), tests a stub's.
    /// None counts nothing, and a server never does (USAGE-006).
    pub usage: Option<crate::usage::Setup>,
    /// Where tests read every `feature_used` the core is asked to record,
    /// whether or not it counts (T-226).
    pub usage_tap: Option<crate::usage::Recorded>,
}

impl NodusConfig {
    /// A headless service on `user_data`: the login shell's environment, the
    /// user's home folder, no window, dialogs or notifications, and hosts
    /// started from this binary. Change what differs with struct update
    /// syntax.
    pub fn new(user_data: impl Into<PathBuf>, runtime: Handle) -> Self {
        Self {
            user_data: user_data.into(),
            env: EnvSource::Capture,
            dialogs: None,
            runtime,
            home: std::env::home_dir().unwrap_or_default(),
            shell: None,
            notifications: Notifications::Off,
            host: HostMode::Launch,
            host_launcher: None,
            runner: RunnerSource::Local,
            updates: None,
            secrets: None,
            hosting: None,
            picture_dirs: Vec::new(),
            call_audio: None,
            voice_url: None,
            continue_waits: crate::continuing::WAITS.to_vec(),
            usage: None,
            usage_tap: None,
        }
    }
}

/// The launcher of [`HostMode::Connect`], which is never asked: that host
/// isn't the core's to start (SRV-004).
struct NeverLaunch;

impl HostLauncher for NeverLaunch {
    fn start(&self, _paths: &nodus_host_proto::HostPaths) -> std::io::Result<()> {
        Err(std::io::Error::other("The session host runs on its own here"))
    }
}

/// The calls a server makes for one member ([`Nodus::by`]).
pub struct By<'a> {
    nodus: &'a Nodus,
    member: Option<&'a str>,
}

impl<'a> By<'a> {
    /// [`Nodus::board`], for the member.
    pub fn board(&self) -> BoardApi<'a> {
        BoardApi {
            nodus: self.nodus,
            by: self.member,
        }
    }

    /// [`Nodus::sessions`], for the member.
    pub fn sessions(&self) -> SessionsApi<'a> {
        SessionsApi {
            nodus: self.nodus,
            by: self.member,
        }
    }

    /// [`Nodus::views`], for the member.
    pub fn views(&self) -> ViewsApi<'a> {
        ViewsApi {
            nodus: self.nodus,
            by: self.member,
        }
    }

    /// [`Nodus::rails`], for the member: what they make records them
    /// (SRV-228).
    pub fn rails(&self) -> crate::RailsApi<'a> {
        crate::RailsApi {
            nodus: self.nodus,
            by: self.member,
        }
    }

    /// [`Nodus::coordinator`], for the member: the coordinator's first
    /// words are theirs (SRV-242).
    pub fn coordinator(&self) -> crate::CoordinatorApi<'a> {
        crate::CoordinatorApi {
            nodus: self.nodus,
            by: self.member,
        }
    }

    /// [`Nodus::needs`], the member's own (27 MOB-067): the rows of the
    /// sessions they started or nobody did, and every ticket and view.
    pub fn needs(&self) -> Vec<nodus_domain::Need> {
        self.nodus.inner.needs_of(self.member)
    }
}

/// The user chose Quit when sessions from another version were running: the
/// app leaves at once, with code 0 and without its quit path (HOST-103).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the user chose to quit")]
pub struct QuitAtOnce;

/// Every domain composed into one service. Cheap to clone; clones share it.
#[derive(Clone)]
pub struct Nodus {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) store: Arc<Store>,
    /// The boards: their cards merged with the transcripts on disk (03).
    pub(crate) board: Arc<Board>,
    pub(crate) events: broadcast::Sender<Event>,
    pub(crate) dialogs: Arc<dyn Dialogs>,
    pub(crate) settings_hooks: Mutex<Vec<SettingsHook>>,
    /// A card to open that someone set with [`Nodus::set_open_request`];
    /// notifications keep their own.
    pub(crate) open_request: Mutex<Option<OpenCardRequest>>,
    /// The user's environment, once the login shell has given it.
    pub(crate) env: watch::Receiver<Option<Arc<Env>>>,
    pub(crate) runtime: Handle,
    pub(crate) user_data: PathBuf,
    pub(crate) shell: Arc<dyn AppShell>,
    /// The session host and the sessions in it (`pty.ts`).
    pub(crate) host: HostClient,
    /// What starts git, `claude -p` and views' commands (SRV-005).
    pub(crate) runner: Arc<dyn Runner>,
    /// Each session's status, agents and usage (`hooks.ts`).
    pub(crate) status: StatusMachine,
    /// Where claude's hooks post (`hookSettings`, `hookEnv`).
    pub(crate) endpoint: Arc<HookEndpoint>,
    /// Subagents (`agents.ts`).
    pub(crate) agents: Agents,
    pub(crate) views: Views,
    pub(crate) notify: Notify,
    pub(crate) updater: Arc<Updater>,
    /// Edge builds (spec 30 part E).
    pub(crate) edge: Arc<crate::edge::Edge>,
    /// The actions rail's buttons (05).
    pub(crate) actions: Actions,
    /// The xAI key and transcribing recordings (05).
    pub(crate) voice: Voice,
    /// Floating capture (07).
    pub(crate) capture: crate::capture::CaptureCore,
    /// Where the xAI key and servers' tokens are sealed (0.9.4's safeStorage).
    pub(crate) secrets: Arc<SafeStorage>,
    /// The connections to Nodus servers, which server projects' calls go
    /// through (SRV-160).
    pub(crate) remotes: Remotes,
    /// `BOARD_TOOL_RULES`, as arguments.
    board_tool_rules: Vec<String>,
    /// Nodus's own Claude Code plugin, written at start, for `--plugin-dir`
    /// (VIEW-159); none when it couldn't be written.
    claude_plugin: Option<String>,
    /// A server's part ([`crate::hosting`]); none in the app.
    pub(crate) hosted: Option<crate::hosting::Hosted>,
    /// Running sessions switched to another model or effort mid-turn, by
    /// id, with their projects: started again when the turn ends (MODEL-011).
    pub(crate) model_restarts: Mutex<HashMap<String, String>>,
    /// COORD-020: members waiting for the user, for their coordinator.
    pub(crate) coordinator_waits: crate::coordinator::Waits,
    /// SRV-244: on a server, turns the pool holds for another account.
    pub(crate) coordinator_held: crate::coordinator::Held,
    /// The servers sessions started, for their cards' drawers (DRAWER-021).
    pub(crate) drawers: crate::drawer::Drawers,
    /// Rails' steps, and what their sessions did since (spec 23).
    pub(crate) rails: crate::rails::Rails,
    /// Docs' files as last read, followed on disk (spec 24, DOC-050).
    pub(crate) docs: Arc<crate::docs::DocFiles>,
    /// Docs' Claudes' idle timers and turns (DOC-081, DOC-100).
    pub(crate) doc_claudes: crate::docs::DocClaudes,
    /// This app's board call, one at a time across servers (UI-343).
    pub(crate) calls: crate::calls::Calls,
    /// The forms nobody has answered, and since when sessions wait, for
    /// what needs the user (27 MOB-060).
    pub(crate) needs: crate::needs::Needs,
    /// Sessions whose turn ended on a dropped connection, waiting to be
    /// sent `Continue.` (16 QUEUE-015…QUEUE-018).
    pub(crate) continuing: crate::continuing::Continuing,
    /// Counting which features get used (spec 29).
    pub(crate) usage: crate::usage::Usage,
}

impl Nodus {
    /// Starts the service as the main process starts before its window opens
    /// (PLAT-010 steps 2 to 7): loads state.json, starts reading the user's
    /// environment, sets up the session host client, the status machine,
    /// notifications, the boards, views and board tools, and starts the
    /// updater. Settings hooks the app adds run at once (step 3).
    ///
    /// Then await [`Nodus::launch`] (steps 8 and 9) before the window opens.
    pub fn start(config: NodusConfig) -> std::io::Result<Self> {
        let store = Arc::new(Store::open(&config.user_data)?);
        // Timers and tasks the domains start as they're made run here.
        let _runtime = config.runtime.enter();
        let (events, _) = broadcast::channel(EVENT_BACKLOG);
        let (env_tx, env) = watch::channel(None);
        match config.env {
            EnvSource::Given(env) => {
                env_tx.send_replace(Some(Arc::new(env)));
            }
            EnvSource::Capture => {
                config.runtime.spawn(async move {
                    let env = Env::init().await;
                    env_tx.send_replace(Some(Arc::new(env)));
                });
            }
        }
        let host_launcher: Arc<dyn HostLauncher> = match (&config.host, config.host_launcher) {
            (HostMode::Connect(_), _) => Arc::new(NeverLaunch),
            (HostMode::Launch, Some(launcher)) => launcher,
            (HostMode::Launch, None) => Arc::new(ProcessLauncher::current_exe()?),
        };
        let shell = config.shell.unwrap_or_else(|| Arc::new(Headless));
        let secrets = config
            .secrets
            .unwrap_or_else(|| Arc::new(SafeStorage::system(&config.user_data)));
        let (changes, status_changes) = mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|core: &Weak<Inner>| {
            let broadcast = Broadcast(events.clone());
            let sink: Arc<dyn EventSink> = Arc::new(broadcast.clone());
            let sessions = Arc::new(CoreSessions(core.clone()));
            let transcripts = Arc::new(Transcripts::new(config.home.clone()));
            let board = Board::new(
                Arc::clone(&store),
                Arc::clone(&transcripts),
                Arc::clone(&sessions) as _,
                Arc::clone(&sink),
                config.runtime.clone(),
            );
            // CONS-050: the app's boards show its data folder's consultants;
            // a server's have none (CONS-017).
            let board = Arc::new(if config.hosting.is_none() {
                board.with_consultants(config.user_data.clone())
            } else {
                board
            });
            let views = Views::new(ViewsConfig {
                user_data: config.user_data.clone(),
                store: Arc::clone(&store),
                board: Arc::clone(&board),
                sessions: Arc::clone(&sessions) as _,
                brains: Arc::new(CoreBrains(core.clone())),
                host: Arc::new(CoreViewHost(core.clone())),
                events: Arc::clone(&sink),
                env: env.clone(),
                runner: Arc::new(CoreRunner(core.clone())),
                clock: nodus_board::real_clock(),
                runtime: config.runtime.clone(),
            });
            let tools = StoreHandlers::new(StoreHandlersConfig {
                store: Arc::clone(&store),
                board: Arc::clone(&board),
                sessions: Arc::clone(&sessions) as _,
                events: Arc::clone(&sink),
                projects: Arc::new(CoreProjects(core.clone())),
                views: Arc::new(CoreViewTools(views.clone())),
                coordinators: Some(Arc::new(crate::coordinator::CoreCoordinatorTools(core.clone()))),
                starter: Some(Arc::new(crate::coordinator::CoreCoordinatorTools(core.clone()))),
                rails: Some(Arc::new(crate::rails::CoreRailTools(core.clone()))),
                docs: Some(Arc::new(crate::docs::CoreDocTools(core.clone()))),
                clock: nodus_board::real_clock(),
                home: Some(config.home.clone()),
                on_server: config.hosting.is_some(),
                pictures: std::iter::once(crate::board::images_dir(&config.user_data))
                    .chain(config.picture_dirs.iter().cloned())
                    .collect(),
            });
            // USAGE-170: and counts Claude's calls that succeed.
            let server = Arc::new(
                McpServer::new(crate::VERSION, Some(tools)).counting(Arc::new(crate::usage::ClaudeUses(core.clone()))),
            );
            let agents = Agents::new(&config.home, Arc::new(SystemClock));
            let pending_work = agents.clone();
            let status = StatusMachine::new(
                Arc::new(StatusFanout {
                    events: broadcast.clone(),
                    changes,
                }),
                Arc::new(SystemClock),
                move |transcript| pending_work.has_pending_work(transcript),
            );
            let endpoint = Arc::new(HookEndpoint::new());
            // SRV-142: a server records who sent each prompt as its hook
            // comes; RAIL-085: the app keeps how each turn failed.
            let session_input: Arc<dyn hooks::SessionInput> = Arc::new(crate::prompts::PromptInput {
                status: status.clone(),
                core: core.clone(),
            });
            let wiring = Wiring {
                events: Arc::clone(&sink),
                status: session_input,
                endpoint: Arc::clone(&endpoint),
                // MOB-063: with the forms its calls put up.
                board_tools: Arc::new(crate::needs::FormRelay {
                    relay: McpRelay(server),
                    core: core.clone(),
                }),
                prompt: Arc::new(ShellPrompt(Arc::clone(&shell))),
                launcher: host_launcher,
                server: config
                    .hosting
                    .is_some()
                    .then(|| Arc::new(crate::hosting::CoreServerSessions(core.clone())) as _),
            };
            let host = match &config.host {
                HostMode::Launch => HostClient::new(&config.user_data, wiring),
                HostMode::Connect(socket) => HostClient::standalone(&config.user_data, socket, wiring),
            };
            let notifier: Arc<dyn Notifier> = match config.notifications {
                Notifications::Off => Arc::new(NoNotifier),
                Notifications::System => Arc::new(SystemNotifier::new(core.clone())),
                Notifications::Custom(notifier) => notifier,
            };
            let notify = Notify::new(
                Arc::clone(&store),
                status.clone(),
                notifier,
                Arc::new(ShellWindow(Arc::clone(&shell))),
                Arc::new(CoreMetas(transcripts)),
                Arc::clone(&sink),
            );
            let capture = crate::capture::CaptureCore::new(
                core,
                &store,
                config.user_data.clone(),
                env.clone(),
                Arc::new(CoreRunner(core.clone())),
                Arc::clone(&sink),
                &config.runtime,
            );
            let runner: Arc<dyn Runner> = match config.runner {
                RunnerSource::Local => Arc::new(LocalRunner),
                RunnerSource::Host => Arc::new(HostRunner::new(host.clone())),
                RunnerSource::Given(runner) => runner,
            };
            // SRV-101: on a server, Claude Code runs on the pool's accounts.
            let runner: Arc<dyn Runner> = if config.hosting.is_some() {
                Arc::new(crate::pool::PoolRunner {
                    inner: runner,
                    core: core.clone(),
                })
            } else {
                runner
            };
            let docs = crate::docs::DocFiles::new(
                &config.runtime,
                Arc::clone(&sink),
                crate::docs::editing_session(core.clone()),
            );
            let updater = Updater::new(
                Arc::new(CoreUpdaterApp(core.clone())),
                config
                    .updates
                    .unwrap_or_else(|| Arc::new(RealSystem::new(std::env::current_exe().unwrap_or_default()))),
                sink,
            );
            let edge = crate::edge::Edge::new(
                Arc::new(crate::edge::CoreEdgeHost(core.clone())),
                Arc::clone(&runner),
                &config.user_data,
            );
            Inner {
                store: Arc::clone(&store),
                board,
                events: events.clone(),
                dialogs: config.dialogs.unwrap_or_else(|| Arc::new(NoDialogs)),
                settings_hooks: Mutex::new(Vec::new()),
                open_request: Mutex::new(None),
                env,
                runtime: config.runtime.clone(),
                user_data: config.user_data.clone(),
                shell,
                host,
                runner,
                status,
                endpoint,
                agents,
                views,
                notify,
                updater,
                edge,
                actions: Actions::new(Arc::clone(&store)),
                voice: match &config.voice_url {
                    Some(url) => Voice::new(Arc::clone(&store), Arc::clone(&secrets))
                        .with_endpoint(url, nodus_voice::stt::TIMEOUT),
                    None => Voice::new(Arc::clone(&store), Arc::clone(&secrets)),
                },
                capture,
                secrets,
                remotes: Remotes::new(&config.user_data),
                board_tool_rules: nodus_tools::BOARD_TOOL_RULES.iter().map(|&r| r.to_owned()).collect(),
                claude_plugin: match nodus_views::write_plugin(&config.user_data, crate::VERSION) {
                    Ok(dir) => Some(dir.to_string_lossy().into_owned()),
                    Err(err) => {
                        tracing::warn!("[views] couldn’t write the nodus plugin: {err}");
                        None
                    }
                },
                hosted: config
                    .hosting
                    .clone()
                    .map(|hosting| crate::hosting::Hosted::new(hosting, &config.home)),
                model_restarts: Mutex::new(HashMap::new()),
                coordinator_waits: crate::coordinator::Waits::default(),
                coordinator_held: crate::coordinator::Held::default(),
                drawers: crate::drawer::Drawers::default(),
                rails: crate::rails::Rails::default(),
                docs,
                doc_claudes: crate::docs::DocClaudes::default(),
                calls: crate::calls::Calls::new(config.call_audio.clone()),
                needs: crate::needs::Needs::default(),
                continuing: crate::continuing::Continuing::new(config.continue_waits.clone()),
                usage: crate::usage::Usage::new(
                    config.usage.clone(),
                    config.usage_tap.clone(),
                    &config.user_data,
                    config.hosting.is_some(),
                ),
            }
        });
        config
            .runtime
            .spawn(follow_status(Arc::downgrade(&inner), status_changes));
        // SRV-127: on a server, whether cards' previews are up.
        if inner.hosted.is_some() {
            config.runtime.spawn(Inner::watch_previews(Arc::downgrade(&inner)));
        }
        // DRAWER-014, DRAWER-021: what cards' drawers show. Servers are only
        // looked for where processes can be read (macOS). A server asks
        // GitHub about its own boards' pull requests (SRV-224).
        if cfg!(target_os = "macos") {
            config.runtime.spawn(Inner::watch_servers(Arc::downgrade(&inner)));
        }
        config.runtime.spawn(Inner::watch_prs(Arc::downgrade(&inner)));
        let nodus = Self { inner };
        // PLAT-066 step 2: the Dock badge is recounted whenever settings are
        // applied (nothing until notifications are armed, at launch).
        let core = Arc::downgrade(&nodus.inner);
        nodus.on_settings_applied(Arc::new(move |_| {
            if let Some(core) = core.upgrade() {
                core.notify.update_badge();
            }
        }));
        // VIEW-085: views' schedules tick from now on.
        nodus.inner.views.start_schedules();
        // SCHED-020: and scheduled actions'.
        nodus
            .inner
            .runtime
            .spawn(crate::schedules::follow_schedules(Arc::downgrade(&nodus.inner)));
        // COORD-021: and coordinators' reports.
        nodus
            .inner
            .runtime
            .spawn(crate::coordinator::follow_coordinators(Arc::downgrade(&nodus.inner)));
        // RAIL-053, SRV-220: and rails' steps, on this core's own boards.
        nodus
            .inner
            .runtime
            .spawn(crate::rails::follow_rails(Arc::downgrade(&nodus.inner)));
        // USAGE-003, USAGE-011, USAGE-030: and counting, once the login
        // shell's environment is known.
        nodus
            .inner
            .runtime
            .spawn(crate::usage::follow_usage(Arc::downgrade(&nodus.inner)));
        // MOB-069: and what needs the user, from how it is now.
        nodus.inner.runtime.spawn(crate::needs::follow_needs(
            Arc::downgrade(&nodus.inner),
            nodus.subscribe(),
            nodus.needs(),
        ));
        // PLAT-010 step 7.
        nodus.inner.updater.start();
        // 30 EDGE-004: and edge builds, while they're on.
        nodus
            .inner
            .runtime
            .spawn(crate::edge::follow(Arc::downgrade(&nodus.inner.edge)));
        Ok(nodus)
    }

    /// The rest of the launch, before the window opens (PLAT-010 steps 8 and
    /// 9, HOST-221): adopts the sessions a running session host has, without
    /// starting one, then arms notifications so what the adoption replayed
    /// is never news. A host that can't be reached is logged as `[host]
    /// connect failed` and the launch carries on; the window waits for this
    /// either way (PLAT-011).
    ///
    /// Subscribe after this, as the window does: the statuses the adoption
    /// replays reach no window, and the window reads them from board loads.
    ///
    /// `Err` when the user chose Quit over another version's sessions: the
    /// shell has been asked to exit at once (HOST-103).
    pub async fn launch(&self) -> Result<(), QuitAtOnce> {
        self.on_core(async {
            match self.inner.host.connect_host(false).await {
                Ok(()) => {}
                Err(ClientError::Quit) => {
                    self.inner.shell.exit_now();
                    return Err(QuitAtOnce);
                }
                Err(ClientError::Failed(err)) => tracing::error!("[host] connect failed {err}"),
            }
            self.inner.notify.arm();
            // RAIL-053: rails are stepped once their sessions are known.
            self.inner.rails_launched();
            // SRV-160: the saved servers, connecting from now on.
            self.connect_servers().await;
            Ok(())
        })
        .await
    }

    /// Runs `work` in the core's tokio runtime's context, whichever executor
    /// polls it: the window awaits commands on GPUI's, and they start tasks,
    /// timers, processes and HTTP requests on tokio's. Every async command
    /// goes through this, so the API can be awaited from anywhere.
    pub(crate) fn on_core<F: Future>(&self, work: F) -> OnCore<F> {
        OnCore {
            runtime: self.inner.runtime.clone(),
            work: Box::pin(work),
        }
    }

    /// What quitting does before the app goes, on every path that quits
    /// normally (PLAT-032, HOST-225): lets go of the session host without
    /// stopping its sessions (step 2), stops watching transcripts (step 3),
    /// writes views' pending runtime and stops their schedules (step 4), and
    /// writes a pending state.json save (step 5). Then, with an update
    /// downloaded on macOS, starts the swap that puts it in once the app has
    /// gone (UPD-057, `will-quit`). Capture's key hook (step 1) is capture's.
    pub fn shutdown(&self) {
        // PLAT-142: so a log that ends without it ended in a crash.
        tracing::info!("[app] quitting");
        // Step 1: capture's key hook and permission poll (CAP-039).
        self.inner.capture.stop();
        self.inner.close_rails();
        // UI-347: quitting leaves the board call.
        self.inner.calls.leave();
        self.inner.remotes.close_all();
        self.inner.host.disconnect();
        self.inner.board.watcher().unwatch_all();
        self.inner.docs.forget_all();
        self.inner.views.flush();
        // USAGE-159: an update the app downloaded by itself goes in as it
        // quits; Restart to Update counted its press.
        if self.inner.updater.installs_on_quit() {
            use crate::usage::{Board, By, Feature, Via};
            self.usage()
                .record(Feature::UpdateInstall, Via::Auto, None, By::You, Board::Laptop);
        }
        // USAGE-011, USAGE-015: the day's open time, and the last batch.
        self.inner.usage.quit(&self.inner);
        self.inner.store.flush();
        self.inner.updater.on_will_quit();
    }

    /// `window.api` (top level): app info, the open-card request, menu commands.
    pub fn app(&self) -> AppApi<'_> {
        AppApi { nodus: self }
    }

    /// `window.api.docs` (spec 24).
    pub fn docs(&self) -> crate::DocsApi<'_> {
        crate::DocsApi { nodus: self }
    }

    /// `window.api.settings`.
    pub fn settings(&self) -> SettingsApi<'_> {
        SettingsApi { nodus: self }
    }

    /// `window.api.edge`: edge builds (spec 30 part E).
    pub fn edge(&self) -> crate::EdgeApi<'_> {
        crate::EdgeApi { nodus: self }
    }

    /// `window.api.projects`.
    pub fn projects(&self) -> ProjectsApi<'_> {
        ProjectsApi { nodus: self }
    }

    /// `window.api.groups`.
    pub fn groups(&self) -> GroupsApi<'_> {
        GroupsApi { nodus: self }
    }

    /// `window.api.board`.
    pub fn board(&self) -> BoardApi<'_> {
        BoardApi { nodus: self, by: None }
    }

    /// `window.api.sessions`.
    pub fn sessions(&self) -> SessionsApi<'_> {
        SessionsApi { nodus: self, by: None }
    }

    /// `window.api.views`, and the pages their frames load.
    pub fn views(&self) -> ViewsApi<'_> {
        ViewsApi { nodus: self, by: None }
    }

    /// The calls a server makes for one of its members (SRV-183): the
    /// cards, notes, views, shapes, links, sections and ink they add record
    /// them as `createdBy`, and a card they start makes its commits as them
    /// (SRV-082). With no member (a development token), the same calls as
    /// [`Nodus::board`] and the rest make.
    pub fn by<'a>(&'a self, member: Option<&'a str>) -> By<'a> {
        By { nodus: self, member }
    }

    /// What needs the user on this machine's own projects, oldest first
    /// (27 MOB-060…MOB-068): Claude sessions waiting on them, forms and
    /// pages nobody has answered, tickets that need them and views whose
    /// brains wait on them. `Event::Needs` carries it again whenever it
    /// changes (MOB-069).
    pub fn needs(&self) -> Vec<nodus_domain::Need> {
        self.inner.needs_of(None)
    }

    /// `window.api.updates`.
    pub fn updates(&self) -> UpdatesApi<'_> {
        UpdatesApi { nodus: self }
    }

    /// `window.api.capture` (07).
    pub fn capture(&self) -> crate::CaptureApi<'_> {
        crate::CaptureApi { nodus: self }
    }

    /// The values 0.9.4's pages kept in `localStorage` (CAP-157).
    pub fn local_storage(&self) -> crate::LocalStorageApi<'_> {
        crate::LocalStorageApi { nodus: self }
    }

    /// The UI's page zoom (PLAT-057, PLAT-139).
    pub fn zoom(&self) -> crate::ZoomApi<'_> {
        crate::ZoomApi { nodus: self }
    }

    /// What the application menu's own items do (01): Check for Updates…
    /// and Quit and Stop Sessions.
    pub fn menu(&self) -> MenuApi<'_> {
        MenuApi { nodus: self }
    }

    /// `window.api.git`.
    pub fn git(&self) -> GitApi<'_> {
        GitApi {
            nodus: self,
            session_id: None,
        }
    }

    /// `window.api.git` for a card: on a server project, its worktree's
    /// status, diffs and log (SRV-128); with none, the project folder's.
    pub fn git_for<'a>(&'a self, session_id: Option<&'a str>) -> GitApi<'a> {
        GitApi {
            nodus: self,
            session_id,
        }
    }

    /// `window.api.actions`.
    pub fn actions(&self) -> ActionsApi<'_> {
        ActionsApi { nodus: self }
    }

    /// `window.api.goals` (spec 21).
    pub fn goals(&self) -> crate::GoalsApi<'_> {
        crate::GoalsApi { nodus: self }
    }

    /// `window.api.consultants` (spec 25, part 3).
    pub fn consultants(&self) -> crate::ConsultantsApi<'_> {
        crate::ConsultantsApi { nodus: self }
    }

    /// Report a Problem (13).
    pub fn feedback(&self) -> crate::FeedbackApi<'_> {
        crate::FeedbackApi { nodus: self }
    }

    /// `window.api.voice`.
    pub fn voice(&self) -> VoiceApi<'_> {
        VoiceApi { nodus: self }
    }

    /// Every event from now on (`window.api.on.*`). Each subscriber gets each
    /// event; drop the receiver to unsubscribe (PLAT-127).
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Where domains send their events, to reach every subscriber.
    pub fn sink(&self) -> Arc<dyn EventSink> {
        Arc::new(Broadcast(self.inner.events.clone()))
    }

    /// Sends an event to every subscriber. Dropped when no one listens, as
    /// 0.9.4 drops events while there's no window (PLAT-123).
    pub fn emit(&self, event: Event) {
        let _ = self.inner.events.send(event);
    }

    /// Runs `hook` every time settings are applied, and once now with the
    /// current settings, so the window opens in the saved theme (UI-004).
    pub fn on_settings_applied(&self, hook: SettingsHook) {
        let settings = self.inner.store.read(|state| state.settings.clone());
        hook(&settings);
        lock(&self.inner.settings_hooks).push(hook);
    }

    /// Records a card to open, for `takeOpenRequest`.
    pub fn set_open_request(&self, request: Option<OpenCardRequest>) {
        *lock(&self.inner.open_request) = request;
    }

    /// Marks `folder` as trusted for Claude Code in the session host's
    /// user's `.claude.json`, so a session started in it doesn't stop at the
    /// trust dialog (SRV-126). For a repository that's its root, or the main
    /// checkout's for a worktree; outside one, the folder itself.
    pub async fn trust_folder(&self, folder: &str) -> Result<(), String> {
        self.on_core(self.inner.host.trust(folder)).await
    }

    /// `notify.openCard` (HOST-212): brings the window up on a card, or a
    /// project's board. Capture's open uses it (07).
    pub fn open_card(&self, request: OpenCardRequest) {
        self.inner.notify.open_card(request);
    }

    /// The user clicked a notification a [`Notifications::Custom`] notifier
    /// showed (HOST-211). The system's report their clicks themselves.
    pub fn notification_clicked(&self, id: NotificationId) {
        self.inner.notify.clicked(id);
    }

    /// The card to open that's waiting for the window, once (UI-044).
    pub(crate) fn take_open_request(&self) -> Option<OpenCardRequest> {
        self.inner
            .notify
            .take_open_request()
            .or_else(|| lock(&self.inner.open_request).take())
    }

    /// The user's environment, once the login shell has given it (PLAT-128).
    pub(crate) async fn env(&self) -> Arc<Env> {
        self.inner.env().await
    }

    pub(crate) fn apply_settings(&self, settings: &AppSettings) {
        let hooks = lock(&self.inner.settings_hooks).clone();
        for hook in hooks {
            hook(settings);
        }
    }

    /// What `settings:update` does after applying and saving (PLAT-065 step
    /// 4, UPD-013): turning automatic updates on checks straight away.
    pub(crate) fn settings_updated(&self, patch: &serde_json::Value) {
        if truthy(patch.get("autoUpdate")) {
            let updater = Arc::clone(&self.inner.updater);
            self.inner.runtime.spawn(async move { updater.check(false).await });
        }
        if patch.get("edgeBuilds").is_some() {
            self.inner.edge.settings_changed();
            // 30 EDGE-003: turned off, releases are looked for again.
            let settings = self.inner.store.read(|state| state.settings.clone());
            if !settings.edge_builds.on && settings.auto_update {
                let updater = Arc::clone(&self.inner.updater);
                self.inner.runtime.spawn(async move { updater.check(false).await });
            }
        }
    }

    /// What goes before a project leaves state.json (PLAT-075 steps 1 to 3):
    /// its processes are stopped (not waited for), its transcripts no longer
    /// watched, and its views' folders deleted.
    pub(crate) fn project_removing(&self, project_id: &str) {
        let inner = &self.inner;
        inner.host.kill_project(project_id);
        inner.board.watcher().unwatch_project(project_id);
        inner.docs.forget(project_id);
        let board = inner.store.read(|state| state.board(project_id).cloned());
        inner.views.remove_project_views(board.as_ref());
    }
}

impl Inner {
    /// The user's environment, once the login shell has given it (PLAT-128).
    pub(crate) async fn env(&self) -> Arc<Env> {
        let mut env = self.env.clone();
        if let Ok(env) = env.wait_for(Option::is_some).await
            && let Some(env) = env.as_ref()
        {
            return Arc::clone(env);
        }
        // The capture task ended without an answer (its runtime went away).
        Arc::new(Env::from_process())
    }

    /// Git with the user's environment, run by the core's runner (GIT-001,
    /// SRV-005).
    pub(crate) fn git(&self, env: &Env) -> Git {
        Git::from_env(env, Arc::clone(&self.runner))
    }

    /// `pty.spawnSession` (SESS-119…131): starts a session's process in the
    /// session host, connecting to (or starting) one first. Its command line
    /// is built once connected, since the hook endpoint comes from the host,
    /// and the board tools go only to a host that relays them (HOST-107). A
    /// live session is left as it is, and starts of one session at once share
    /// the first (SESS-130). The error is shown as it is.
    pub(crate) async fn spawn_session(&self, mut opts: SpawnOptions) -> Result<(), String> {
        // RAIL-067: on its way, so a rail's step doesn't take it for stopped.
        let _starting = self.starting_session(&opts.session_id);
        // SRV-123: a card whose worktree is being set up starts after.
        self.wait_for_setup(&opts.session_id).await;
        // On a server: the session's own token, git through the App, its
        // preview port, and its worktree (SRV-122, SRV-143).
        let mut extras = match self.session_extras(&opts.project_id, &opts.session_id).await {
            Some((extras, cwd, token)) => {
                if !cwd.is_empty() {
                    opts.cwd = cwd;
                }
                opts.session_token = token;
                extras
            }
            None => Vec::new(),
        };
        // The hook port is the connected host's, which the command below
        // gets once connected: one read here, before the first connect after
        // a start, would be 0 and win over it.
        extras.retain(|(name, _)| name != "NODUS_PORT");
        // SRV-101: and an account from the pool, whose token reaches the
        // process only through this spawn.
        extras.extend(self.take_account(&opts.project_id, &opts.session_id, opts.kind)?);
        // SESS-216: the app's sessions, when the user turned Remote Control on.
        if self.hosted().is_none() {
            opts.remote_control = self.store.read(|state| {
                let node = state
                    .board(&opts.project_id)
                    .and_then(|b| b.nodes.get(&opts.session_id));
                state
                    .settings
                    .remote_control
                    .then(|| launch::remote_control(node))
                    .flatten()
            });
        }
        // COORD-030, COORD-031, COORD-040: the board's coordinator starts
        // with its playbook and ask rules, and its members with a note.
        let coordination = self.coordination(&opts.project_id, &opts.session_id);
        // RAIL-122: and a rail's brain with its playbook, DOC-082: and a
        // doc's Claude with its, ASK-051: and an answer bubble's session
        // with its note.
        let note = coordination
            .note
            .or_else(|| self.rail_note(&opts.project_id, &opts.session_id))
            .or_else(|| self.doc_note(&opts.project_id, &opts.session_id))
            .or_else(|| self.answer_note(&opts.project_id, &opts.session_id));
        if let Some(note) = note {
            launch::append_system_prompt(&mut opts.extra_args, &note);
        }
        let ask_rules = coordination.ask_rules;
        let env = self.env().await;
        let launch_env = launch::LaunchEnv::from_env(&env);
        let powershell = hooks::uses_powershell(&env);
        let endpoint = Arc::clone(&self.endpoint);
        let rules = self.board_tool_rules.clone();
        // CONS-010: a project with consultants has a plugin of its own, with
        // an agent for each, and their folder and a note (CONS-020, CONS-021).
        let (plugin, consultants) = match self.project_plugin(&opts) {
            Some(project) => (
                Some(project.plugin_dir.to_string_lossy().into_owned()),
                Some((project.consultants_dir.to_string_lossy().into_owned(), project.note)),
            ),
            None => (self.claude_plugin.clone(), None),
        };
        // CONS-070: a chat with a consultant runs as a fresh copy of its agent.
        if let Some(agent) = self.consultant_chat(
            &opts.project_id,
            &opts.session_id,
            plugin.as_deref().map(std::path::Path::new),
        ) {
            opts.extra_args
                .get_or_insert_with(Vec::new)
                .extend(["--agent".to_owned(), agent]);
            launch::append_system_prompt(&mut opts.extra_args, crate::consultants::CHAT_NOTE);
        }
        let spawned = self
            .host
            .spawn_session(&opts, move |opts, host| {
                let settings = endpoint.settings(powershell);
                let settings: Arc<str> = if ask_rules {
                    nodus_board::coordinator::with_ask_rules(&settings).into()
                } else {
                    settings
                };
                let hook_env = endpoint.env(&opts.session_id);
                let tools = host.relays_mcp.then_some(launch::BoardTools {
                    mcp_config: nodus_tools::BOARD_MCP_CONFIG,
                    allowed_tools: &rules,
                    plugin_dir: plugin.as_deref(),
                    consultants: consultants
                        .as_ref()
                        .map(|(dir, note)| launch::Consultants { dir, note }),
                });
                let mut command = launch::command_for(
                    opts,
                    &launch_env,
                    launch::Hooks {
                        settings: &settings,
                        env: &hook_env,
                    },
                    tools,
                )
                .map_err(|err| err.to_string())?;
                command.env.extend(extras);
                Ok(command)
            })
            .await;
        match spawned {
            Ok(()) => Ok(()),
            Err(ClientError::Failed(err)) => Err(err),
            Err(ClientError::Quit) => {
                self.shell.exit_now();
                Err(QuitAtOnce.to_string())
            }
        }
    }

    /// CONS-010, CONS-016, CONS-017: the plugin of a session's project when
    /// the project has consultants, written for it as it starts, since Claude
    /// Code reads agents only then. A terminal has no Claude to give it to,
    /// and a server's sessions can't read the app's data folder (SRV-005).
    /// When it can't be written, the session starts with the shared plugin.
    fn project_plugin(&self, opts: &SpawnOptions) -> Option<nodus_views::ProjectPlugin> {
        if opts.kind == Some(SessionKind::Terminal) || self.hosted().is_some() {
            return None;
        }
        nodus_views::write_project_plugin(&self.user_data, &opts.project_id, crate::VERSION).unwrap_or_else(|err| {
            tracing::warn!(
                "[consultants] couldn’t write the plugin of project {}: {err}",
                opts.project_id
            );
            None
        })
    }

    /// A view's brain's extra arguments, every time it starts (SESS-133).
    /// MODEL-011: starts a running session again on its card's model and
    /// effort when its turn ends.
    pub(crate) fn restart_when_done(&self, project_id: &str, session_id: &str) {
        lock(&self.model_restarts).insert(session_id.to_owned(), project_id.to_owned());
    }

    fn take_model_restart(&self, session_id: &str) -> Option<String> {
        lock(&self.model_restarts).remove(session_id)
    }

    /// MODEL-011: a running Claude stopped and started again on its card's
    /// model and effort, resuming its conversation, at its terminal's size.
    /// A card that left the board meanwhile isn't started.
    pub(crate) async fn restart_on_model(&self, project_id: &str, session_id: &str) -> Result<(), String> {
        let size = self
            .host
            .size(session_id)
            .unwrap_or((launch::DEFAULT_COLS, launch::DEFAULT_ROWS));
        self.host.kill(session_id).await;
        let (project, node) = self.store.read(|state| {
            (
                state.project(project_id).ok().cloned(),
                state.board(project_id).and_then(|b| b.nodes.get(session_id).cloned()),
            )
        });
        let (Some(project), Some(node)) = (project, node.filter(|n| !n.archived)) else {
            return Ok(());
        };
        let brain_args = self.brain_args(project_id, &node);
        let opts = launch::for_open(
            project_id,
            &project.repo_path,
            session_id,
            Some(&node),
            self.board.has_transcript(&project, session_id),
            brain_args,
            size,
        );
        self.spawn_session(opts).await
    }

    pub(crate) fn brain_args(&self, project_id: &str, node: &BoardNode) -> Option<Vec<String>> {
        self.store.read(|state| {
            state
                .board(project_id)
                .and_then(|board| nodus_views::brain_args(board, node))
        })
    }
}

/// HOST-220, SESS-154: what follows each status change, in order, after
/// `ev:status` has gone to the window: the notifier sees it, then, when it's
/// `done`, an action run finishes and a session that asked to be is
/// archived, then the view brain hook. Runs on a task of its own, so the
/// status machine, the board and the session host never wait on it.
async fn follow_status(core: Weak<Inner>, mut changes: mpsc::UnboundedReceiver<StatusChange>) {
    while let Some(change) = changes.recv().await {
        let Some(core) = core.upgrade() else {
            return;
        };
        let StatusChange {
            session_id,
            status,
            live,
        } = change;
        // Before a finished run leaves the board, while it can still be named.
        core.notify.status_changed(&session_id, status, live);
        // COORD-020: what a member does, for its coordinator.
        core.coordinator_status(&session_id, status);
        // RAIL-062, RAIL-064: what a ticket's session does, for its rail.
        core.rail_status(&session_id, status, live);
        if status == SessionStatus::Done {
            core.board.on_done(&session_id);
            // MODEL-011: a switch made mid-turn, now the turn is over.
            if let Some(project_id) = core.take_model_restart(&session_id).filter(|_| live) {
                let restarting = Arc::clone(&core);
                core.runtime.spawn(async move {
                    if let Err(err) = restarting.restart_on_model(&project_id, &session_id).await {
                        tracing::warn!("[model] couldn't start {session_id} again: {err}");
                    }
                });
                continue;
            }
        }
        core.views.brain_status(&session_id, status, live);
        core.doc_claude_status(&session_id, status, live);
    }
}

/// A future polled inside the core's runtime context ([`Nodus::on_core`]).
pub(crate) struct OnCore<F: Future> {
    runtime: Handle,
    work: Pin<Box<F>>,
}

impl<F: Future> OnCore<F> {
    /// `work`, polled inside `runtime`'s context, for what outlives a
    /// borrow of the core (a setup session's calls).
    pub(crate) fn new(runtime: &Handle, work: F) -> Self {
        Self {
            runtime: runtime.clone(),
            work: Box::pin(work),
        }
    }
}

impl<F: Future> Future for OnCore<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<F::Output> {
        let this = &mut *self;
        let _context = this.runtime.enter();
        this.work.as_mut().poll(cx)
    }
}

/// Whether JavaScript counts the value as true.
fn truthy(value: Option<&serde_json::Value>) -> bool {
    use serde_json::Value;
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
