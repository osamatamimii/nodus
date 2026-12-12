//! A server project in the app, end to end (SRV-160…164, SRV-027, SRV-028):
//! the real `nodus-server serve` on a fixed loopback port, set up as
//! `serve.rs` sets it up (a scratch data folder, an env file, a dev token,
//! a stand-in `claude`), and a headless app core with a data folder of its
//! own, which adds the server and links its project. Everything the app
//! does goes through the core's ordinary API, as the window's calls do.
//! The real claude is never run, and every server and host a test starts
//! is stopped before it ends.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nodus_core::domain::{
    BoardSnapshot, CaptureAttachment, CaptureKind, CaptureRecent, CaptureServer, CaptureSubmission, ChatEntry,
    CreateSessionOptions, Event, FEATURE_ATTACHMENTS, FileAttachment, ImageAttachment, NodePatch, ProjectPatch,
    ServerState, SessionStatus, TabAttachment, TextAttachment, Viewport, attached_message,
};
use nodus_core::{ChatSource, Delivery, EnvSource, HostLauncher, Nodus, NodusConfig, SafeStorage};
use nodus_host_proto::HostPaths;
use nodus_transcripts::ChatLog;
use nodus_wire::Request;
use nodus_wire::client::{Client, hello};
use serde_json::json;
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(20);
/// Long enough for the backoff to come round after a restart (1, 2, 4… s).
const RECONNECT: Duration = Duration::from_secs(45);
const TOKEN: &str = "a-dev-token";
/// A frame at 60 Hz: how long the window's thread may give a request.
const FRAME: Duration = Duration::from_micros(16_667);

// ---------------------------------------------------------------------------
// The world a test runs in.

struct World {
    dir: tempfile::TempDir,
    port: u16,
}

impl World {
    fn new() -> Self {
        // Short, so the host's socket path fits macOS's 104 bytes.
        let dir = tempfile::Builder::new()
            .prefix("nodus-rem-")
            .tempdir_in("/tmp")
            .unwrap();
        // A port of its own, so the server comes back where the app expects it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let world = Self { dir, port };
        let root = world.root();
        for folder in ["home", "bin", "log", "data", "app", "apphome"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        write_stand_in(&root.join("bin/claude"), &root.join("log"));
        std::fs::write(
            world.data().join("env"),
            format!(
                "PATH={}/bin:/usr/bin:/bin\nHOME=/nowhere\nSHELL=/bin/sh\nLANG=en_US.UTF-8\n",
                root.display()
            ),
        )
        .unwrap();
        // SRV-101: one Claude account in the pool, so sessions can start.
        std::fs::write(
            world.data().join("claude-accounts.json"),
            r#"[{"id":"seed","label":"Test","token":"test-token","addedAt":1,"state":"ok"}]"#,
        )
        .unwrap();
        world
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn data(&self) -> PathBuf {
        self.root().join("data")
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The binary, with nothing of this process's environment but a PATH.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nodus-server"));
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", self.root().join("home"))
            .env("NODUS_USER_DATA", self.data());
        command
    }

    /// The server on its port, once it's listening.
    fn serve(&self) -> Server {
        let home = self.root().join("home");
        let bind = format!("127.0.0.1:{}", self.port);
        let mut child = self
            .command(&[
                "serve",
                "--bind",
                &bind,
                "--dev-token",
                TOKEN,
                "--run-home",
                &home.to_string_lossy(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let output = Arc::new(Mutex::new(String::new()));
        let (listening, heard) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let kept = Arc::clone(&output);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.contains("listening http://") {
                    let _ = listening.send(());
                }
                kept.lock().unwrap().push_str(&line);
                kept.lock().unwrap().push('\n');
            }
        });
        heard
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("the server didn't listen: {}", output.lock().unwrap()));
        Server { child }
    }

    /// A repository with one commit, as a bare clone to add by URL.
    fn bare_repo(&self, name: &str) -> PathBuf {
        let work = self.root().join(format!("{name}-work"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("README.md"), "# Shop\n").unwrap();
        git(&work, &["init", "-q"]);
        git(&work, &["add", "README.md"]);
        git(
            &work,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                "First",
            ],
        );
        let bare = self.root().join(format!("{name}.git"));
        git(
            &self.root(),
            &[
                "clone",
                "-q",
                "--bare",
                &work.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
        );
        bare
    }

    /// A clone of `bare` on the server, added with `projects:add`.
    /// Projects from GitHub are tests/github.rs's.
    async fn add_project(&self, bare: &Path) {
        let clone = self.root().join("projects/shop/main");
        git(
            &self.root(),
            &["clone", "-q", &bare.to_string_lossy(), &clone.to_string_lossy()],
        );
        let (client, _events) = Client::connect(&self.url(), TOKEN).await.unwrap();
        client
            .call(&Request::ProjectsAdd {
                repo_path: clone.to_string_lossy().into_owned(),
                name: Some("shop".into()),
            })
            .await
            .unwrap();
        client.close();
    }

    /// The app's core, headless, started and launched as the app does it,
    /// with a data folder and home of its own and a synthetic Keychain.
    async fn app(&self) -> Nodus {
        let home = self.root().join("apphome");
        let vars: BTreeMap<String, String> = [
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", home.display().to_string()),
            ("SHELL", "/bin/sh".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let env = nodus_platform::Env::with_vars(vars, Some(&home)).await;
        let nodus = Nodus::start(NodusConfig {
            env: EnvSource::Given(env),
            home,
            host_launcher: Some(Arc::new(NoHost)),
            secrets: Some(Arc::new(SafeStorage::with_mac_password(b"a test password"))),
            ..NodusConfig::new(self.root().join("app"), tokio::runtime::Handle::current())
        })
        .unwrap();
        nodus.launch().await.unwrap();
        nodus
    }
}

impl Drop for World {
    /// The session host outlives its server, as it should; here it goes too.
    fn drop(&mut self) {
        let _ = Command::new("pkill")
            .args(["-f", &self.root().to_string_lossy()])
            .status();
    }
}

/// The app runs no sessions of its own here: its host is never started.
struct NoHost;

impl HostLauncher for NoHost {
    fn start(&self, _paths: &HostPaths) -> std::io::Result<()> {
        Err(std::io::Error::other("no local sessions in this test"))
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git").args(args).current_dir(dir).status().unwrap();
    assert!(status.success(), "git {args:?}");
}

/// The stand-in `claude`: `--version` answers at once; otherwise it keeps
/// its arguments in `log/args.<session>`, turns on bracketed paste, says
/// it's ready and echoes every line it reads, which it also keeps in
/// `log/input.<session>`.
fn write_stand_in(file: &Path, log: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
env > "{log}/env.$NODUS_SESSION"
printf '%s\n' "$@" > "{log}/args.$NODUS_SESSION"
printf '\033[?2004h'
echo "stand-in ready"
while IFS= read -r line; do echo "got: $line"; printf '%s\n' "$line" >> "{log}/input.$NODUS_SESSION"; done
"#,
        log = log.display()
    );
    std::fs::write(file, script).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Server {
    child: Child,
}

impl Server {
    /// SIGTERM, as systemd stops it for a restart, then waits for it to go.
    fn stop(mut self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The server held where it is (SIGSTOP): still connected, answering
/// nothing, as a slow or wedged server is, until this goes (SIGCONT).
struct Frozen(u32);

impl Frozen {
    fn new(server: &Server) -> Self {
        let pid = server.child.id();
        let status = Command::new("kill").args(["-STOP", &pid.to_string()]).status().unwrap();
        assert!(status.success());
        Self(pid)
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        let _ = Command::new("kill").args(["-CONT", &self.0.to_string()]).status();
    }
}

// ---------------------------------------------------------------------------
// The core's events, as the window receives them.

struct Heard {
    events: broadcast::Receiver<Event>,
    /// Output so far, by session, starting with what an open replayed.
    output: BTreeMap<String, String>,
    seen: Vec<Event>,
}

impl Heard {
    fn new(events: broadcast::Receiver<Event>) -> Self {
        Self {
            events,
            output: BTreeMap::new(),
            seen: Vec::new(),
        }
    }

    async fn next_within(&mut self, within: Duration) -> Event {
        loop {
            let event = tokio::time::timeout(within, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("no event in time; seen {:#?}", self.seen));
            match event {
                Ok(event) => {
                    if let Event::PtyData { session_id, data } = &event {
                        self.output.entry(session_id.clone()).or_default().push_str(data);
                    }
                    self.seen.push(event.clone());
                    return event;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("the core went"),
            }
        }
    }

    /// The first event, from now, that `wanted` picks.
    async fn until(&mut self, within: Duration, wanted: impl Fn(&Event) -> bool) -> Event {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = self.next_within(left.max(Duration::from_millis(1))).await;
            if wanted(&event) {
                return event;
            }
        }
    }

    async fn server_went(&mut self, server_id: &str, state: ServerState, within: Duration) {
        let want = Event::ServerStatus {
            server_id: server_id.to_owned(),
            state,
        };
        self.until(within, |event| *event == want).await;
    }

    /// Waits until a session has printed `text`, from what reached the core.
    async fn printed(&mut self, session_id: &str, text: &str) {
        while !self.output.get(session_id).is_some_and(|out| out.contains(text)) {
            self.next_within(WAIT).await;
        }
    }
}

/// What the server itself holds of a board, asked over its own WebSocket.
async fn server_board(world: &World, project_id: &str) -> BoardSnapshot {
    let (client, _events) = Client::connect(&world.url(), TOKEN).await.unwrap();
    client
        .call_as(&Request::BoardLoad {
            project_id: project_id.to_owned(),
        })
        .await
        .unwrap()
}

async fn within<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, work).await.expect("in time")
}

// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_project_opens_and_runs_like_a_local_one() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;

    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());

    // SRV-027: a wrong token is turned down before anything is kept.
    let err = within(app.servers().add(&world.url(), "not-the-token"))
        .await
        .unwrap_err();
    assert_eq!(err.message, nodus_remote::TOKEN_REFUSED);
    assert!(within(app.servers().list()).await.is_empty());

    // SRV-060: a fresh server still needs setting up, which the dev token
    // gets past on loopback.
    assert!(within(hello(&world.url())).await.unwrap().needs_setup);

    // Added, it's kept with its token sealed, and connects.
    let added = within(app.servers().add(&format!("127.0.0.1:{}/", world.port), TOKEN))
        .await
        .unwrap();
    assert_eq!(added.url, world.url());
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let status = app.servers().status(&added.id).unwrap();
    assert_eq!(status.state, ServerState::Connected);
    assert_eq!(status.version.as_deref(), Some(nodus_core::VERSION));
    app.shutdown();
    drop((app, heard));
    let state = std::fs::read_to_string(world.root().join("app/state.json")).unwrap();
    assert!(state.contains("\"servers\"") && !state.contains(TOKEN), "{state}");
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    // Launched again, it connects from what it kept, token and all.
    if app.servers().status(&added.id).unwrap().state != ServerState::Connected {
        heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    }

    // SRV-161: the server's projects, for the picker, and one linked.
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].name, "shop");
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    assert_eq!(project.id, theirs[0].id);
    assert_eq!(project.server.as_deref(), Some(added.id.as_str()));
    assert!(project.repo_path.is_empty());

    // SRV-160: in the grid with the local projects, named as the server
    // names it, even after someone renames it there.
    let listed = within(app.projects().list()).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].id.as_str(), listed[0].name.as_str()),
        (project.id.as_str(), "shop")
    );
    let (someone, _events) = Client::connect(&world.url(), TOKEN).await.unwrap();
    someone
        .call(&Request::ProjectsUpdate {
            id: project.id.clone(),
            patch: ProjectPatch {
                name: Some("Shop".into()),
                ..ProjectPatch::default()
            },
        })
        .await
        .unwrap();
    drop(someone);
    assert_eq!(within(app.projects().list()).await[0].name, "Shop");
    // Its group is this app's own; its name goes to the server.
    let group = within(app.groups().create("Clients")).await;
    let filed = within(app.projects().update(
        &project.id,
        ProjectPatch {
            group_id: Some(Some(group.id.clone())),
            name: Some("The shop".into()),
            ..ProjectPatch::default()
        },
    ))
    .await
    .unwrap();
    assert_eq!(filed.group_id.as_deref(), Some(group.id.as_str()));
    assert_eq!(filed.name, "The shop");
    let on_server = server_board(&world, &project.id).await;
    assert_eq!(on_server.project.name, "The shop");
    assert_eq!(on_server.project.group_id, None);

    // board:load, from the server.
    let board = within(app.board().load(&project.id)).await.unwrap();
    assert!(board.cards.is_empty() && !board.offline);
    assert_eq!(board.project.server.as_deref(), Some(added.id.as_str()));
    assert!(board.project.repo_path.is_empty());
    let git = within(app.git().status(&project.id)).await.unwrap().unwrap();
    assert!(git.oid.is_some(), "{git:?}");

    // session:create runs it on the server, expanded only here (SRV-164).
    let opts: CreateSessionOptions = serde_json::from_value(
        json!({ "x": 0, "y": 0, "name": "Fix login", "initialPrompt": "look", "expanded": true }),
    )
    .unwrap();
    let card = within(app.sessions().create(&project.id, &opts)).await.unwrap();
    let id = card.node.session_id.clone();
    assert!(card.live);
    assert_eq!(card.node.expanded, Some(true));
    assert_eq!(card.node.title.as_deref(), Some("Fix login"));

    // Its output arrives as the core's own PtyData, after what open replays.
    let opened = within(app.sessions().open(&project.id, &id, 100.0, 30.0))
        .await
        .unwrap();
    assert!(opened.live);
    heard.output.entry(id.clone()).or_default().push_str(&opened.replay);
    heard.printed(&id, "stand-in ready").await;
    assert_eq!(app.board().session_project(&id).as_deref(), Some(project.id.as_str()));

    // session:write, key by key, in order.
    for key in ["t", "y", "p", "e", "d", "\r"] {
        app.sessions().write(&id, key);
    }
    heard.printed(&id, "got: typed").await;
    app.sessions().resize(&id, 90.0, 25.0);

    // SRV-164: the viewport and expanded cards are kept here, never there.
    let viewport = Viewport {
        x: 12.0,
        y: -34.5,
        zoom: 0.75,
    };
    within(app.board().save_viewport(&project.id, viewport)).await;
    within(app.board().save_nodes(
        &project.id,
        &[NodePatch {
            session_id: id.clone(),
            x: Some(400.0),
            ..NodePatch::default()
        }],
    ))
    .await
    .unwrap();
    let mine = within(app.board().load(&project.id)).await.unwrap();
    assert_eq!(mine.viewport, Some(viewport));
    assert_eq!(mine.cards[0].node.expanded, Some(true));
    assert_eq!(mine.cards[0].node.x, 400.0);
    let theirs = server_board(&world, &project.id).await;
    assert_eq!(theirs.viewport, None);
    assert_eq!(theirs.cards[0].node.expanded, None);
    assert_eq!(theirs.cards[0].node.x, 400.0);

    // SRV-028: the server goes, and the board still opens, read-only, as
    // it was last seen.
    server.stop();
    heard.server_went(&added.id, ServerState::Offline, WAIT).await;
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::BoardChanged { project_id } if *project_id == project.id),
        )
        .await;
    let cached = within(app.board().load(&project.id)).await.unwrap();
    assert!(cached.offline);
    assert_eq!(cached.cards.len(), 1);
    assert_eq!(cached.cards[0].node.session_id, id);
    assert_eq!(cached.viewport, Some(viewport));
    assert_eq!(cached.cards[0].node.expanded, Some(true));
    let err = within(app.git().status(&project.id)).await.unwrap_err();
    assert_eq!(
        (err.channel, err.message.as_str()),
        ("git:status", nodus_remote::OFFLINE)
    );
    assert_eq!(app.servers().status(&added.id).unwrap().state, ServerState::Offline);
    // Typing into it now goes nowhere, and nothing breaks.
    app.sessions().write(&id, "lost\r");

    // Back where it was, the app reconnects by itself and watches again.
    let server = world.serve();
    heard.server_went(&added.id, ServerState::Connected, RECONNECT).await;
    let fresh = within(app.board().load(&project.id)).await.unwrap();
    assert!(!fresh.offline);
    assert_eq!(fresh.cards[0].node.session_id, id);
    // The session ran on in the host; opened again, it replays and streams.
    let reopened = within(app.sessions().open(&project.id, &id, 100.0, 30.0))
        .await
        .unwrap();
    assert!(reopened.replay.contains("got: typed"), "{:?}", reopened.replay);
    app.sessions().write(&id, "again\r");
    heard.printed(&id, "got: again").await;
    // Its status reaches the app as the project is watched again.
    within(app.sessions().kill(&id)).await;
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::PtyExit { session_id, .. } if *session_id == id),
        )
        .await;

    // Unlinked, it leaves the grid, and stays on the server.
    within(app.servers().unlink(&project.id)).await.unwrap();
    assert!(within(app.projects().list()).await.is_empty());
    assert_eq!(within(app.servers().projects(&added.id)).await.unwrap().len(), 1);
    within(app.servers().remove(&added.id)).await;
    assert!(within(app.servers().list()).await.is_empty());

    app.shutdown();
    server.stop();
}

/// SRV-163: a server board's pictures, its views' pages and the files
/// dropped on its terminals go through its server, never a local path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_projects_files_go_through_its_server() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();

    // A picture goes up to the server, under the name it picks, and is
    // kept here, so it isn't fetched back.
    let name = within(app.board().save_image(&project.id, b"\x89PNG one".to_vec(), "PNG"))
        .await
        .unwrap();
    assert!(name.ends_with(".png"), "{name}");
    let uploads = world.data().join("uploads");
    assert_eq!(std::fs::read(uploads.join(&name)).unwrap(), b"\x89PNG one");
    let here = app.board().image_path(&project.id, &name).unwrap();
    assert!(
        here.starts_with(world.root().join("app/server-files")),
        "{}",
        here.display()
    );
    assert_eq!(std::fs::read(&here).unwrap(), b"\x89PNG one");
    assert!(!world.root().join("app/board-images").exists());

    // One only the server has (a session's board tools put it there) is
    // fetched once asked for, and the board changes when it's in.
    let theirs_only = "6f1c2d3e-4a5b-4c6d-8e7f-901a2b3c4d5e.png";
    std::fs::create_dir_all(world.data().join("board-images")).unwrap();
    std::fs::write(world.data().join("board-images").join(theirs_only), b"\x89PNG two").unwrap();
    assert_eq!(app.board().image_path(&project.id, theirs_only), None);
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::BoardChanged { project_id } if *project_id == project.id),
        )
        .await;
    let fetched = app.board().image_path(&project.id, theirs_only).unwrap();
    assert_eq!(std::fs::read(fetched).unwrap(), b"\x89PNG two");

    // A view's page comes from the server, not the local core, and is
    // shown as last seen while the server is away.
    let view = within(app.views().create(
        &project.id,
        &serde_json::from_value(json!({ "description": "orders today", "x": 0, "y": 0 })).unwrap(),
    ))
    .await
    .unwrap();
    let page_dir = world.data().join("views").join(&view.id);
    std::fs::create_dir_all(&page_dir).unwrap();
    std::fs::write(page_dir.join("index.html"), "<h1>From the server</h1>").unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let url = format!("nodus-view://{}/", view.id);
    let serve = |app: &Nodus| {
        let (app, url) = (app.clone(), url.clone());
        tokio::task::spawn_blocking(move || app.views().serve_page(&url))
    };
    let page = within(serve(&app)).await.unwrap();
    assert_eq!(page.status, 200);
    assert!(page.body.contains("From the server"), "{}", page.body);
    assert!(page.header("Content-Security-Policy").is_some());
    assert!(!world.root().join("app/views").join(&view.id).exists());

    // VIEW-182: while the server takes its time, the frame's request
    // doesn't wait for it: `serve_page_later` returns at once and the page
    // comes after the server's wait, as `serve_page` gives it: the last
    // page seen, else the 503.
    let unseen = within(app.views().create(
        &project.id,
        &serde_json::from_value(json!({ "description": "refunds", "x": 400, "y": 0 })).unwrap(),
    ))
    .await
    .unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let frozen = Frozen::new(&server);
    let mut later = Vec::new();
    for id in [&view.id, &unseen.id] {
        let url = format!("nodus-view://{id}/");
        let (sent, mut answered) = tokio::sync::oneshot::channel();
        let asked = Instant::now();
        app.views().serve_page_later(&url, move |page| {
            let _ = sent.send((page, asked.elapsed()));
        });
        let took = asked.elapsed();
        assert!(took < FRAME, "the request waited {took:?}");
        assert!(answered.try_recv().is_err(), "answered before it returned");
        let (app, url) = (app.clone(), url.clone());
        later.push((
            answered,
            tokio::task::spawn_blocking(move || app.views().serve_page(&url)),
        ));
    }
    let mut statuses = Vec::new();
    for (answered, served) in later {
        let (page, after) = within(answered).await.unwrap();
        assert!(after > Duration::from_secs(2), "answered after {after:?}");
        assert_eq!(page, within(served).await.unwrap());
        statuses.push((page.status, page.body.contains("From the server")));
    }
    assert_eq!(statuses, [(200, true), (503, false)]);
    drop(frozen);

    // Files dropped on a server terminal are uploaded; their server paths
    // are what's typed.
    let opts: CreateSessionOptions = serde_json::from_value(json!({ "x": 0, "y": 0, "name": "Drop" })).unwrap();
    let card = within(app.sessions().create(&project.id, &opts)).await.unwrap();
    let id = card.node.session_id;
    assert!(app.sessions().on_server(&id));
    let dropped = world.root().join("apphome/notes.txt");
    std::fs::write(&dropped, "local notes").unwrap();
    let paths = within(
        app.sessions()
            .upload_paths(&id, &[dropped.clone(), world.root().join("apphome")]),
    )
    .await
    .unwrap();
    assert_eq!(paths.len(), 1, "a folder is left out: {paths:?}");
    assert!(
        paths[0].starts_with(&uploads.to_string_lossy().into_owned()),
        "{paths:?}"
    );
    assert!(paths[0].ends_with(".txt"));
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "local notes");

    server.stop();
    heard.server_went(&added.id, ServerState::Offline, WAIT).await;
    let away = within(serve(&app)).await.unwrap();
    assert_eq!((away.status, away.body.contains("From the server")), (200, true));
    let err = within(app.board().save_image(&project.id, b"x".to_vec(), "png"))
        .await
        .unwrap_err();
    assert_eq!(err.message, nodus_remote::OFFLINE);
    app.shutdown();
}

/// A picture: a 1×1 PNG.
const PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x04\x00\x00\x00\xb5\x1c\x0c\x02\x00\x00\x00\x0b\x49\x44\x41\x54\x78\xda\x63\x64\x60\x00\x00\x00\x06\x00\x02\x30\x81\xd0\x2f\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

/// SRV-250…SRV-253: a picture and a file attached to a message on a server
/// board go up to the server when it's sent, and Claude is given the paths
/// there, where they are; what can't go is left out, and over 50 MB is
/// refused before anything is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_messages_pictures_and_files_go_up_to_the_server_session() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    // SRV-252: its hello says it takes them.
    let info = app.servers().status(&added.id).unwrap();
    assert!(info.has(FEATURE_ATTACHMENTS), "{:?}", info.features);
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let opts: CreateSessionOptions = serde_json::from_value(json!({ "x": 0, "y": 0, "name": "Look" })).unwrap();
    let card = within(app.sessions().create(&project.id, &opts)).await.unwrap();
    let id = card.node.session_id.clone();
    let opened = within(app.sessions().open(&project.id, &id, 100.0, 30.0))
        .await
        .unwrap();
    heard.output.entry(id.clone()).or_default().push_str(&opened.replay);
    heard.printed(&id, "stand-in ready").await;

    // Dropped on its chat: the picture is copied into captures/ as on a
    // local board; a folder and a file over 50 MB can't go to a server.
    let desk = world.root().join("apphome/Desktop");
    std::fs::create_dir_all(desk.join("src")).unwrap();
    std::fs::write(desk.join("shot.png"), PNG).unwrap();
    std::fs::write(desk.join("Q3 report.md"), "# Q3\nUp 4%.\n").unwrap();
    let dump = desk.join("dump.sql");
    std::fs::File::create(&dump)
        .unwrap()
        .set_len(nodus_remote::MAX_UPLOAD + 1)
        .unwrap();
    let dropped: Vec<String> = ["shot.png", "Q3 report.md", "src", "dump.sql"]
        .iter()
        .map(|name| desk.join(name).to_string_lossy().into_owned())
        .collect();
    let came = within(app.capture().attach_dropped(dropped, true)).await;
    assert_eq!(came.folders, ["src"]);
    assert_eq!(came.too_big_to_send, ["dump.sql"]);
    let [CaptureAttachment::Image(picture), CaptureAttachment::File(file)] = came.attachments.as_slice() else {
        panic!("{came:?}")
    };
    assert!(
        picture
            .path
            .starts_with(&*world.root().join("app/captures").to_string_lossy())
    );

    // Sent, they go up first, and the message carries the paths there.
    let ready = within(app.sessions().upload_attachments(&project.id, came.attachments.clone()))
        .await
        .unwrap();
    let [CaptureAttachment::Image(up_picture), CaptureAttachment::File(up_file)] = ready.as_slice() else {
        panic!("{ready:?}")
    };
    let attachments = world.data().join("uploads/attachments");
    for (there, here) in [(&up_picture.path, &picture.path), (&up_file.path, &file.path)] {
        assert!(Path::new(there).starts_with(&attachments), "{there}");
        assert_eq!(std::fs::read(there).unwrap(), std::fs::read(here).unwrap());
    }
    assert!(up_file.path.ends_with("/Q3 report.md"), "{}", up_file.path);
    assert_eq!((up_file.name.as_str(), up_file.size), ("Q3 report.md", 12));
    // The sent message's chip shows the copy here.
    assert_eq!(
        app.sessions().attached_here(&up_picture.path).as_deref(),
        Some(picture.path.as_str())
    );

    let message = attached_message("What’s in these?", &ready);
    within(app.sessions().send(&project.id, &id, &message)).await.unwrap();
    // Claude is given the server's paths (16 CHAT-067, CHAT-068).
    heard
        .printed(&id, &format!("got: - An image: `{}`", up_picture.path))
        .await;
    heard.printed(&id, &format!("got: - A file: `{}`", up_file.path)).await;

    // Given back from the queue (CHAT-070), what's there already isn't
    // sent again.
    let again = within(app.sessions().upload_attachments(&project.id, ready.clone()))
        .await
        .unwrap();
    assert_eq!(again, ready);
    assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 2);

    // Over 50 MB is refused before anything is sent.
    let big = CaptureAttachment::File(FileAttachment {
        path: dump.to_string_lossy().into_owned(),
        name: "dump.sql".into(),
        size: nodus_remote::MAX_UPLOAD + 1,
    });
    let err = within(app.sessions().upload_attachments(&project.id, vec![big]))
        .await
        .unwrap_err();
    assert_eq!(err.message, nodus_remote::TOO_BIG);
    assert_eq!(std::fs::read_dir(&attachments).unwrap().count(), 2);

    app.shutdown();
    server.stop();
}

/// SRV-252: a server whose hello doesn't say `attachments`, as one from
/// before them, is sent none: no upload is tried, and the words still go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_server_is_sent_no_attachments() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (before, asked) = hello_without_attachments(front, &world.url()).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&before, TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let info = app.servers().status(&added.id).unwrap();
    assert!(info.version.is_some() && !info.has(FEATURE_ATTACHMENTS), "{info:?}");
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    within(app.board().load(&project.id)).await.unwrap();

    let notes = world.root().join("apphome/notes.md");
    std::fs::write(&notes, "# notes").unwrap();
    let attached = vec![CaptureAttachment::File(FileAttachment {
        path: notes.to_string_lossy().into_owned(),
        name: "notes.md".into(),
        size: 7,
    })];
    let err = within(app.sessions().upload_attachments(&project.id, attached))
        .await
        .unwrap_err();
    assert_eq!(err.message, nodus_remote::NO_ATTACHMENTS);
    let asked = String::from_utf8_lossy(&asked.lock().unwrap()).into_owned();
    assert!(asked.contains("GET /api/ws "), "{asked}");
    assert!(!asked.contains("PUT "), "{asked}");
    assert!(!world.data().join("uploads").exists());

    // The words alone go as ever.
    let opts: CreateSessionOptions = serde_json::from_value(json!({ "x": 0, "y": 0, "name": "Words" })).unwrap();
    let card = within(app.sessions().create(&project.id, &opts)).await.unwrap();
    let id = card.node.session_id.clone();
    let opened = within(app.sessions().open(&project.id, &id, 100.0, 30.0))
        .await
        .unwrap();
    heard.output.entry(id.clone()).or_default().push_str(&opened.replay);
    heard.printed(&id, "stand-in ready").await;
    within(app.sessions().send(&project.id, &id, "just the words"))
        .await
        .unwrap();
    let got = |out: &String| out.lines().any(|l| l.contains("got: ") && l.contains("just the words"));
    while !heard.output.get(&id).is_some_and(got) {
        heard.next_within(WAIT).await;
    }

    app.shutdown();
    server.stop();
}

/// What a stand-in Claude on the server was started with or read, once it
/// has `wanted`.
async fn logged(world: &World, file: &str, wanted: &str) -> String {
    let path = world.root().join("log").join(file);
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if text.contains(wanted) || Instant::now() > deadline {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Every attachment kept on the server (SRV-250), by its path there.
fn kept_attachments(world: &World) -> Vec<PathBuf> {
    let Ok(folders) = std::fs::read_dir(world.data().join("uploads/attachments")) else {
        return Vec::new();
    };
    let mut kept: Vec<PathBuf> = folders
        .flat_map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap())
        .map(|file| file.unwrap().path())
        .collect();
    kept.sort();
    kept
}

/// 07 CAP-178…CAP-180: floating capture lists a linked server project, its
/// server marked, before its board was ever opened. A capture with a
/// screenshot sent there goes up first, and the server session it starts
/// is given the screenshot's path there; one sent into that session with a
/// file does the same. Once the server is gone the project is still
/// listed, marked offline, and a capture fails saying why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_goes_to_a_server_project_through_its_server() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();

    let targets = within(app.capture().targets()).await;
    let listed = targets.projects.iter().find(|p| p.id == project.id).expect("listed");
    let marked = |online: bool| CaptureServer {
        name: added.name.clone(),
        online,
        attachments: true,
    };
    assert_eq!(listed.server, Some(marked(true)));

    // A screenshot, kept in captures/ as the panel keeps one (CAP-158).
    let captures = world.root().join("app/captures");
    std::fs::create_dir_all(&captures).unwrap();
    let shot = captures.join("cart.png");
    std::fs::write(&shot, PNG).unwrap();
    let screenshot = CaptureAttachment::Image(ImageAttachment {
        path: shot.to_string_lossy().into_owned(),
        thumb: String::new(),
        copied: None,
    });
    let receipt = within(app.capture().submit(&CaptureSubmission {
        text: "Why is the cart total wrong?".into(),
        kind: CaptureKind::Session,
        project_id: project.id.clone(),
        session_id: None,
        attachments: vec![screenshot.clone()],
    }))
    .await
    .unwrap();
    let id = receipt.session_id.clone().unwrap();
    let kept = kept_attachments(&world);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].ends_with("cart.png"), "{kept:?}");
    assert_eq!(std::fs::read(&kept[0]).unwrap(), PNG);
    let there = format!("- A screenshot: {}", kept[0].display());
    let args = logged(&world, &format!("args.{id}"), &there).await;
    assert!(
        args.contains("Why is the cart total wrong?") && args.contains(&there),
        "{args}"
    );
    assert!(!args.contains(&*captures.to_string_lossy()), "{args}");
    // On the server's board, with the words stuck on it; nothing here.
    let board = server_board(&world, &project.id).await;
    assert!(board.cards.iter().any(|c| c.node.session_id == id));
    assert!(
        board
            .notes
            .iter()
            .any(|n| n.session_id.as_deref() == Some(id.as_str()) && n.text == "Why is the cart total wrong?"),
        "{:?}",
        board.notes
    );

    // Into it, with a file.
    let log = world.root().join("apphome/errors.log");
    std::fs::write(&log, "TypeError: total.minus is not a function\n").unwrap();
    within(app.capture().submit(&CaptureSubmission {
        text: "and these errors".into(),
        kind: CaptureKind::Into,
        project_id: project.id.clone(),
        session_id: Some(id.clone()),
        attachments: vec![CaptureAttachment::File(FileAttachment {
            path: log.to_string_lossy().into_owned(),
            name: "errors.log".into(),
            size: 42,
        })],
    }))
    .await
    .unwrap();
    let kept = kept_attachments(&world);
    let up = kept
        .iter()
        .find(|p| p.ends_with("errors.log"))
        .expect("the file went up");
    let input = logged(&world, &format!("input.{id}"), &format!("- A file: {}", up.display())).await;
    assert!(input.contains(&format!("- A file: {}", up.display())), "{input}");
    // Its session is listed for the next capture.
    let targets = within(app.capture().targets()).await;
    assert!(
        targets
            .sessions
            .iter()
            .any(|s| s.project_id == project.id && s.session_id == id),
        "{:?}",
        targets.sessions
    );

    // The server gone: still listed, marked, and a capture says why.
    server.stop();
    heard.server_went(&added.id, ServerState::Offline, WAIT).await;
    let targets = within(app.capture().targets()).await;
    let listed = targets
        .projects
        .iter()
        .find(|p| p.id == project.id)
        .expect("still listed");
    assert_eq!(listed.server, Some(marked(false)));
    let words = |attachments: Vec<CaptureAttachment>| CaptureSubmission {
        text: "One more thing".into(),
        kind: CaptureKind::Session,
        project_id: project.id.clone(),
        session_id: None,
        attachments,
    };
    let err = within(app.capture().submit(&words(vec![screenshot])))
        .await
        .unwrap_err();
    assert_eq!(
        err.message,
        format!("Couldn’t send the attachments: {}", nodus_remote::OFFLINE)
    );
    let err = within(app.capture().submit(&words(Vec::new()))).await.unwrap_err();
    assert_eq!(err.message, nodus_remote::OFFLINE);
    app.shutdown();
}

/// The panel's recents once `wanted` says they're as expected: the server
/// board is read in the background, so a few asks may come first.
async fn recents_until(app: &Nodus, wanted: impl Fn(&[CaptureRecent]) -> bool) -> Vec<CaptureRecent> {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let recents = within(app.capture().targets()).await.recents;
        if wanted(&recents) {
            return recents;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "recents never came: {recents:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 07 CAP-150, CAP-178: what a capture made on a server project is among
/// the panel's recents once its board is read again, which each send does
/// at once: a session with its card's title, a note on the board. Unlinked,
/// the project's captures are dropped from the recents.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_capture_is_a_recent_while_its_project_is_linked() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    assert!(within(app.capture().targets()).await.recents.is_empty());

    let capture = |kind: CaptureKind, text: &str| CaptureSubmission {
        text: text.into(),
        kind,
        project_id: project.id.clone(),
        session_id: None,
        attachments: Vec::new(),
    };
    let session = within(
        app.capture()
            .submit(&capture(CaptureKind::Session, "Why is the cart total wrong?")),
    )
    .await
    .unwrap();
    let id = session.session_id.clone().unwrap();
    let note = within(
        app.capture()
            .submit(&capture(CaptureKind::Note, "Ask finance about VAT")),
    )
    .await
    .unwrap();
    let recents = recents_until(&app, |r| r.len() == 2).await;
    let seen: Vec<_> = recents
        .iter()
        .map(|r| {
            (
                r.kind,
                r.project_id.as_str(),
                r.title.as_str(),
                r.session_id.as_deref(),
                r.note_id.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                CaptureKind::Note,
                project.id.as_str(),
                "Ask finance about VAT",
                None,
                note.note_id.as_deref()
            ),
            (
                CaptureKind::Session,
                project.id.as_str(),
                "Why is the cart total wrong",
                Some(id.as_str()),
                None
            ),
        ]
    );
    assert!(recents[1].status.is_some());

    // Unlinked: out of the grid, its board forgotten, its captures dropped.
    within(app.servers().unlink(&project.id)).await.unwrap();
    assert!(within(app.capture().targets()).await.recents.is_empty());
    app.shutdown();
    server.stop();
}

/// 07 CAP-178, CAP-180, 18 SRV-252: a server whose hello doesn't say
/// `attachments` is listed and marked so; a capture with a screenshot
/// sends nothing to it and says why, and the words with a tab and copied
/// text, which need no upload, go as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capture_for_an_older_server_goes_without_attachments() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let front = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (before, asked) = hello_without_attachments(front, &world.url()).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&before, TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();

    let targets = within(app.capture().targets()).await;
    let listed = targets.projects.iter().find(|p| p.id == project.id).expect("listed");
    assert_eq!(
        listed.server,
        Some(CaptureServer {
            name: added.name.clone(),
            online: true,
            attachments: false,
        })
    );

    let shot = world.root().join("app/captures/cart.png");
    std::fs::create_dir_all(shot.parent().unwrap()).unwrap();
    std::fs::write(&shot, PNG).unwrap();
    let capture = |attachments: Vec<CaptureAttachment>| CaptureSubmission {
        text: "Why is the cart total wrong?".into(),
        kind: CaptureKind::Session,
        project_id: project.id.clone(),
        session_id: None,
        attachments,
    };
    let err = within(
        app.capture()
            .submit(&capture(vec![CaptureAttachment::Image(ImageAttachment {
                path: shot.to_string_lossy().into_owned(),
                thumb: String::new(),
                copied: None,
            })])),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.message,
        format!("Couldn’t send the attachments: {}", nodus_remote::NO_ATTACHMENTS)
    );
    let sent = String::from_utf8_lossy(&asked.lock().unwrap()).into_owned();
    assert!(!sent.contains("PUT "), "{sent}");
    assert!(!world.data().join("uploads").exists());
    assert!(
        server_board(&world, &project.id).await.cards.is_empty(),
        "nothing was made"
    );

    let receipt = within(app.capture().submit(&capture(vec![
        CaptureAttachment::Tab(TabAttachment {
            url: "https://shop.test/cart".into(),
            title: "Cart".into(),
            app: "Safari".into(),
        }),
        CaptureAttachment::Text(TextAttachment {
            text: "Total: 9.99".into(),
        }),
    ])))
    .await
    .unwrap();
    let id = receipt.session_id.unwrap();
    let args = logged(&world, &format!("args.{id}"), "Total: 9.99").await;
    assert!(
        args.contains("- The Safari tab I had open: Cart (https://shop.test/cart)") && args.contains("Total: 9.99"),
        "{args}"
    );
    app.shutdown();
    server.stop();
}

/// The live recipe for attachments (T-178), run by hand: `cargo test -p
/// nodus-server --test remote live_server_for_apps -- --ignored
/// --nocapture`. The server on `127.0.0.1:$NODUS_LIVE_PORT` (7465 by
/// default) with the board `shop`, and on the next port a front whose hello
/// leaves `attachments` out, as an older server's does. It prints both
/// addresses, the dev token for the app driver's `connect`, and the world,
/// whose `log/input.<session>` keeps what each stand-in Claude read; it
/// stops when `<world>/stop` appears, or after 30 minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the live recipe: run by hand, for the app to connect to"]
async fn live_server_for_apps() {
    use std::io::Write as _;
    let mut world = World::new();
    world.port = std::env::var("NODUS_LIVE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7465);
    let _server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let front = tokio::net::TcpListener::bind(("127.0.0.1", world.port + 1))
        .await
        .unwrap();
    let (before, _) = hello_without_attachments(front, &world.url()).await;
    let _ = writeln!(
        std::io::stdout().lock(),
        "LIVE url={} before={before} token={TOKEN} world={}",
        world.url(),
        world.root().display()
    );
    let stop = world.root().join("stop");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30 * 60);
    while !stop.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// A front for `upstream` on `listener` that answers `GET /api/hello` as a
/// server from before attachments would, without `attachments` in its
/// features, and passes everything else on. Gives its address and every
/// byte the app sent through it, a request after the proof on the same
/// connection (SRV-030) included.
async fn hello_without_attachments(listener: tokio::net::TcpListener, upstream: &str) -> (String, Arc<Mutex<Vec<u8>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = upstream.trim_start_matches("http://").to_owned();
    let hello = hello(&format!("http://{upstream}")).await.unwrap();
    let features: Vec<String> = hello
        .features
        .into_iter()
        .filter(|f| f != FEATURE_ATTACHMENTS)
        .collect();
    let body = json!({
        "name": hello.name, "version": hello.version, "protocol": hello.protocol,
        "needsSetup": hello.needs_setup, "features": features
    })
    .to_string();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let (upstream, body, seen) = (upstream.clone(), body.clone(), Arc::clone(&seen));
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                seen.lock().unwrap().extend_from_slice(&head);
                if head.starts_with(b"GET /api/hello") {
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                    return;
                }
                let Ok(there) = tokio::net::TcpStream::connect(&upstream).await else {
                    return;
                };
                let (mut from_app, mut to_app) = stream.into_split();
                let (mut from_server, mut to_server) = there.into_split();
                if to_server.write_all(&head).await.is_err() {
                    return;
                }
                let back = tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_app).await });
                let mut chunk = vec![0u8; 16 * 1024];
                while let Ok(n @ 1..) = from_app.read(&mut chunk).await {
                    seen.lock().unwrap().extend_from_slice(&chunk[..n]);
                    if to_server.write_all(&chunk[..n]).await.is_err() {
                        break;
                    }
                }
                back.abort();
            });
        }
    });
    (url, asked)
}

/// A hook from a server session, as its Claude Code posts it with the
/// session's own token (SRV-143), from the environment its stand-in logged.
async fn session_hook(world: &World, session_id: &str, event: &str, payload: serde_json::Value) {
    let env = logged(world, &format!("env.{session_id}"), "NODUS_TOKEN=").await;
    let var = |name: &str| {
        env.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("no {name} in {env}"))
            .to_owned()
    };
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!(
            "http://127.0.0.1:{}/hook?evt={event}&sid={session_id}",
            var("NODUS_PORT")
        ))
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", var("NODUS_TOKEN")))
        .body(payload.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status().as_u16(), 204);
}

/// 16 QUEUE-018: a server card whose turn ended on a dropped connection is
/// sent `Continue.` by the server's core. The app hears the wait as
/// `continuing` events, and its Cancel goes to the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_card_continues_by_itself_after_a_dropped_connection() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let card = within(app.sessions().create(&project.id, &CreateSessionOptions::default()))
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    let dropped =
        json!({ "error": "server_error", "last_assistant_message": "API Error: Connection lost mid-response" });
    let wait = |wait_ms: Option<u64>| Event::Continuing {
        session_id: id.clone(),
        wait_ms,
    };

    // QUEUE-017: cancelled from the app, nothing is sent.
    session_hook(&world, &id, "StopFailure", dropped.clone()).await;
    heard.until(WAIT, |e| *e == wait(Some(10_000))).await;
    within(app.sessions().cancel_continue(&id)).await.unwrap();
    heard.until(WAIT, |e| *e == wait(None)).await;

    // Left to run, the server sends it after its first wait.
    session_hook(&world, &id, "StopFailure", dropped).await;
    heard.until(WAIT, |e| *e == wait(Some(10_000))).await;
    let from = Instant::now();
    heard.until(WAIT, |e| *e == wait(None)).await;
    assert!(from.elapsed() >= Duration::from_secs(9), "{:?}", from.elapsed());
    let input = logged(&world, &format!("input.{id}"), "Continue.").await;
    assert_eq!(input.matches("Continue.").count(), 1, "{input}");

    app.shutdown();
    server.stop();
}

/// 18 SRV-254: a session can put a link to one of the server's own files
/// where its transcript goes. `serve` never reads through it, and refuses a
/// session or agent id that isn't safe in a path (SESS-008), even one that
/// leads back to the card's own files.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_reads_no_transcript_through_a_link() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let card = within(app.sessions().create(&project.id, &CreateSessionOptions::default()))
        .await
        .unwrap();
    let (id, sessions) = (card.node.session_id.clone(), app.sessions());

    let folder = server_board(&world, &project.id).await.project.repo_path;
    let transcript = nodus_transcripts::transcript_path(&world.root().join("home"), &folder, &id);
    let dir = transcript.parent().unwrap().to_owned();
    std::fs::create_dir_all(&dir).unwrap();
    let line = |text: &str| {
        format!(
            "{}\n",
            json!({ "type": "user", "message": { "role": "user", "content": text } })
        )
    };
    let secret = world.root().join("github-app.pem");
    std::fs::write(&secret, line("-----BEGIN RSA PRIVATE KEY-----")).unwrap();
    std::os::unix::fs::symlink(&secret, &transcript).unwrap();
    let chunk = within(sessions.chat(&project.id, &id, "", 0)).await.unwrap();
    assert_eq!((chunk.text.as_str(), chunk.offset), ("", 0));
    assert!(within(sessions.transcript(&project.id, &id)).await.is_err());

    // Its own transcript, and its agent's, are read.
    std::fs::remove_file(&transcript).unwrap();
    std::fs::write(&transcript, line("look")).unwrap();
    let agents = dir.join(&id).join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("agent-a1.jsonl"), line("go")).unwrap();
    let chunk = within(sessions.chat(&project.id, &id, "", 0)).await.unwrap();
    assert!(chunk.text.contains("look"), "{chunk:?}");
    let said = within(sessions.transcript(&project.id, &id)).await.unwrap();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].text, "look");
    let found = within(sessions.agents(&project.id, &id)).await.unwrap();
    assert_eq!(found.len(), 1);

    // Not through an id that isn't one, though it names the same files.
    let around = format!("../{}/{id}", dir.file_name().unwrap().to_string_lossy());
    for bad in [around.as_str(), "../x", "a/b", ""] {
        assert!(within(sessions.chat(&project.id, bad, "", 0)).await.is_err(), "{bad}");
        assert!(within(sessions.transcript(&project.id, bad)).await.is_err(), "{bad}");
        assert!(
            within(sessions.agents(&project.id, bad)).await.unwrap().is_empty(),
            "{bad}"
        );
        let agent = within(sessions.agent_transcript(&project.id, bad, "a1")).await;
        assert!(agent.is_err(), "{bad}");
        let agent = within(sessions.agent_transcript(&project.id, &id, bad)).await;
        assert!(agent.is_err(), "{bad}");
    }

    app.shutdown();
    server.stop();
}

/// SRV-166, SRV-167: a server card's chat is read from its transcript on
/// the server, through `session:chat`, and its queue is the server's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_cards_chat_and_queue_reach_the_app() {
    let world = World::new();
    let server = world.serve();
    let bare = world.bare_repo("shop");
    world.add_project(&bare).await;
    let app = world.app().await;
    let mut heard = Heard::new(app.subscribe());
    let added = within(app.servers().add(&world.url(), TOKEN)).await.unwrap();
    heard.server_went(&added.id, ServerState::Connected, WAIT).await;
    let theirs = within(app.servers().projects(&added.id)).await.unwrap();
    let project = within(app.servers().link(&added.id, &theirs[0].id)).await.unwrap();
    within(app.board().load(&project.id)).await.unwrap();
    let opts: CreateSessionOptions =
        serde_json::from_value(json!({ "x": 0, "y": 0, "name": "Fix login", "initialPrompt": "look" })).unwrap();
    let card = within(app.sessions().create(&project.id, &opts)).await.unwrap();
    let id = card.node.session_id.clone();
    assert!(card.live && card.status == SessionStatus::Working);

    // CHAT-029: it shows its chat, read from its server.
    let sessions = app.sessions();
    assert_eq!(sessions.chat_source(&project.id, &id), Some(ChatSource::Server));
    assert!(sessions.has_chat(&project.id));

    // Claude Code writes its transcript under the sessions' home.
    let folder = server_board(&world, &project.id).await.project.repo_path;
    let transcript = nodus_transcripts::transcript_path(&world.root().join("home"), &folder, &id);
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let line = |uuid: &str, kind: &str, content: serde_json::Value| {
        let role = if kind == "user" { "user" } else { "assistant" };
        format!(
            "{}\n",
            json!({ "type": kind, "uuid": uuid, "timestamp": "2026-11-19T10:00:00Z",
                    "message": { "role": role, "content": content } })
        )
    };
    let append = |text: &str| {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    };
    // What the chat view does: ask from where it got to, feed what comes.
    let follow = |log: &ChatLog| {
        let (sessions, project_id, id) = (app.sessions(), project.id.clone(), id.clone());
        let (file, offset) = log.at();
        async move { sessions.chat(&project_id, &id, &file, offset).await }
    };

    // No transcript yet: an empty chat (CHAT-001).
    let mut log = ChatLog::fed();
    let chunk = within(follow(&log)).await.unwrap();
    assert_eq!((chunk.text.as_str(), chunk.offset), ("", 0));
    assert!(!log.feed(chunk));

    append(&line("u1", "user", json!("look")));
    append(&line(
        "a1",
        "assistant",
        json!([{ "type": "text", "text": "Looking." }]),
    ));
    // A line still being written waits for its newline.
    let partial = line("a2", "assistant", json!([{ "type": "text", "text": "Found it." }]));
    append(&partial[..20]);
    let chunk = within(follow(&log)).await.unwrap();
    assert!(!chunk.more && !chunk.restart);
    assert!(log.feed(chunk));
    let said: Vec<String> = log
        .entries()
        .iter()
        .map(|e| match e {
            ChatEntry::User { text, .. } => format!("user: {text}"),
            ChatEntry::Text { markdown, .. } => format!("claude: {markdown}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(said, ["user: look", "claude: Looking."]);
    append(&partial[20..]);
    let chunk = within(follow(&log)).await.unwrap();
    assert!(log.feed(chunk));
    assert_eq!(log.entries().len(), 3);
    // Nothing new: nothing changes.
    let chunk = within(follow(&log)).await.unwrap();
    assert!(chunk.text.is_empty());
    assert!(!log.feed(chunk));

    // CHAT-003: replaced, it's read again from the start.
    std::fs::write(&transcript, line("u9", "user", json!("start over"))).unwrap();
    let chunk = within(follow(&log)).await.unwrap();
    assert!(chunk.restart);
    assert!(log.feed(chunk));
    assert!(matches!(log.entries(), [ChatEntry::User { text, .. }] if text == "start over"));

    // SRV-167: its queue is the server's. The first look asks for it.
    assert!(sessions.queue(&id).is_empty());
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::Queue { session_id, items } if *session_id == id && items.is_empty()),
        )
        .await;
    // QUEUE-013: working, what's sent is queued there, and comes back as events.
    let delivered = within(sessions.deliver(&project.id, &id, "  run the tests\n"))
        .await
        .unwrap();
    assert_eq!(delivered, Delivery::Queued);
    let first = heard
        .until(
            WAIT,
            |e| matches!(e, Event::Queue { session_id, items } if *session_id == id && items.len() == 1),
        )
        .await;
    let Event::Queue { items, .. } = first else {
        unreachable!()
    };
    assert_eq!(items[0].text, "run the tests");
    let second = within(sessions.enqueue(&id, "then commit")).await.unwrap();
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::Queue { session_id, items } if *session_id == id && items.len() == 2),
        )
        .await;
    assert_eq!(sessions.queue(&id), vec![items[0].clone(), second.clone()]);
    within(sessions.set_queue(&id, vec![second.clone()])).await.unwrap();
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::Queue { session_id, items } if *session_id == id && items.len() == 1),
        )
        .await;
    assert_eq!(sessions.queue(&id), vec![second]);

    // Stopped, it has no turn to queue behind, and the queue goes with it.
    within(sessions.kill(&id)).await;
    heard
        .until(
            WAIT,
            |e| matches!(e, Event::Status { session_id, live: false, .. } if *session_id == id),
        )
        .await;
    let err = within(sessions.enqueue(&id, "and push")).await.unwrap_err();
    assert_eq!(
        (err.channel, err.message.as_str()),
        ("session:enqueue", "That session isn’t running")
    );

    app.shutdown();
    server.stop();
}
