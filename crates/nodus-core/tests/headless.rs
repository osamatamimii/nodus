//! The whole app, headless, through `nodus-core`: a scratch data folder, a
//! fake home with synthetic transcripts, the real Rust session host (run in
//! this process, as `Nodus host` would run it), and a stand-in `claude` on
//! the PATH that answers `--version`, logs its arguments and environment,
//! turns on bracketed paste and echoes what it reads. The real claude is
//! never run. Every host and process a test starts is stopped before it ends.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nodus_core::domain::{
    CreateSessionOptions, CreateViewOptions, Event, Project, QueuedPrompt, Review, SessionKind, SessionStatus,
    SettingsPatch, ViewEvent,
};
use nodus_core::usage::{Board, By, Feature, Recorded, Use, Via};
use nodus_core::{AppShell, BoxFuture, EnvSource, HostLauncher, Nodus, NodusConfig, ReplaceChoice, RunnerSource};
use nodus_host_proto::HostPaths;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

const WAIT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// The world a test runs in.

/// Runs the Rust session host in this process, as `Nodus host` would run
/// it, so the test can wait for it to exit.
#[derive(Default)]
struct InProcessHost {
    started: Mutex<Vec<JoinHandle<i32>>>,
    /// The socket the last host started listens on.
    socket: Mutex<Option<PathBuf>>,
}

impl HostLauncher for InProcessHost {
    fn start(&self, paths: &HostPaths) -> std::io::Result<()> {
        nodus_host_proto::ensure_private_dir(&paths.dir)?;
        *self.socket.lock().unwrap() = Some(paths.socket.clone());
        let (log, _lines) = nodus_host::Logger::memory();
        let args = [
            paths.socket.to_string_lossy().into_owned(),
            paths.key.to_string_lossy().into_owned(),
        ];
        let host = tokio::spawn(async move { nodus_host::run(&args, log).await });
        self.started.lock().unwrap().push(host);
        Ok(())
    }
}

impl InProcessHost {
    fn count(&self) -> usize {
        self.started.lock().unwrap().len()
    }

    /// A live session's queue as the host keeps it, from the welcome it
    /// gives a connection (QUEUE-004). The hello is on another protocol, so
    /// the connection never counts as an app.
    async fn queue(&self, session_id: &str) -> Vec<QueuedPrompt> {
        let socket = self.socket.lock().unwrap().clone().expect("a host started");
        let mut stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        stream
            .write_all(b"{\"type\":\"hello\",\"protocol\":0}\n")
            .await
            .unwrap();
        let mut line = String::new();
        tokio::io::BufReader::new(stream).read_line(&mut line).await.unwrap();
        let welcome: Value = serde_json::from_str(&line).unwrap();
        let session = welcome["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["sessionId"] == session_id);
        session
            .and_then(|s| s.get("queue"))
            .map(|queue| serde_json::from_value(queue.clone()).unwrap())
            .unwrap_or_default()
    }

    /// Waits until the host holds `items` as a session's queue: the app
    /// says `Event::Queue` as it sends them, before the host has read them.
    async fn holds(&self, session_id: &str, items: &[QueuedPrompt]) {
        tokio::time::timeout(WAIT, async {
            while self.queue(session_id).await != items {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the host never held {items:?}"));
    }

    /// Waits for every host started to exit, and gives their exit codes.
    async fn exited(&self) -> Vec<i32> {
        let hosts: Vec<JoinHandle<i32>> = std::mem::take(&mut *self.started.lock().unwrap());
        let mut codes = Vec::new();
        for host in hosts {
            codes.push(tokio::time::timeout(WAIT, host).await.expect("the host exits").unwrap());
        }
        codes
    }
}

/// A window that's closed, counting quits.
#[derive(Default)]
struct Shell {
    quits: AtomicUsize,
}

impl AppShell for Shell {
    fn is_open(&self) -> bool {
        false
    }
    fn is_focused(&self) -> bool {
        false
    }
    fn is_loading(&self) -> bool {
        false
    }
    fn show(&self) {}
    fn quit(&self) {
        self.quits.fetch_add(1, Ordering::SeqCst);
    }
    fn other_version(&self) -> BoxFuture<ReplaceChoice> {
        Box::pin(async { ReplaceChoice::Quit })
    }
    fn exit_now(&self) {
        panic!("a test never quits at once");
    }
}

struct World {
    dir: tempfile::TempDir,
    home: PathBuf,
    user_data: PathBuf,
    host: Arc<InProcessHost>,
    shell: Arc<Shell>,
    env: BTreeMap<String, String>,
    /// What each core started here was asked to record (29 USAGE-050).
    tap: Recorded,
}

impl World {
    async fn new() -> Self {
        // Short, so the host's socket path fits macOS's 104 bytes.
        let dir = tempfile::Builder::new()
            .prefix("nodus-core-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let bin = root.join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        write_stand_in(&bin.join("claude"), &root.join("log"));
        std::fs::create_dir_all(root.join("log")).unwrap();
        let env: BTreeMap<String, String> = [
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("HOME", home.display().to_string()),
            ("SHELL", "/bin/sh".to_owned()),
            ("LANG", "en_US.UTF-8".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        Self {
            user_data: root.join("userData"),
            home,
            dir,
            host: Arc::default(),
            shell: Arc::default(),
            env,
            tap: Recorded::default(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// The app, started and launched as index.ts does it.
    async fn start(&self) -> Nodus {
        self.start_with(RunnerSource::Local).await
    }

    /// The app, with its git and background `claude -p` calls run by `runner`.
    async fn start_with(&self, runner: RunnerSource) -> Nodus {
        let waits = NodusConfig::new(&self.user_data, tokio::runtime::Handle::current()).continue_waits;
        self.start_full(runner, waits).await
    }

    /// The app, whose sessions wait `waits` before each `Continue.` after a
    /// dropped connection (16 QUEUE-016).
    async fn start_continuing(&self, waits: &[Duration]) -> Nodus {
        self.start_full(RunnerSource::Local, waits.to_vec()).await
    }

    async fn start_full(&self, runner: RunnerSource, continue_waits: Vec<Duration>) -> Nodus {
        let env = nodus_platform::Env::with_vars(self.env.clone(), Some(&self.home)).await;
        let nodus = Nodus::start(NodusConfig {
            env: EnvSource::Given(env),
            home: self.home.clone(),
            shell: Some(Arc::clone(&self.shell) as _),
            host_launcher: Some(Arc::clone(&self.host) as _),
            runner,
            continue_waits,
            usage_tap: Some(self.tap.clone()),
            ..NodusConfig::new(&self.user_data, tokio::runtime::Handle::current())
        })
        .unwrap();
        nodus.launch().await.unwrap();
        nodus
    }

    /// A git repository to add as a project.
    async fn repo(&self, name: &str) -> PathBuf {
        let repo = self.root().join(name);
        std::fs::create_dir_all(&repo).unwrap();
        let _ = tokio::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .await;
        repo
    }

    /// Each time the stand-in ran for a session, its arguments.
    fn argvs(&self, session_id: &str) -> Vec<Vec<String>> {
        let mut runs = Vec::new();
        for entry in std::fs::read_dir(self.root().join("log")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with(&format!("argv.{session_id}.")) {
                let text = std::fs::read_to_string(&path).unwrap();
                let mut args: Vec<String> = text.split('\0').map(str::to_owned).collect();
                args.pop();
                runs.push(args);
            }
        }
        runs
    }

    /// The environment the stand-in ran in for a session, as `NAME=value` lines.
    fn env_of(&self, session_id: &str) -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(self.root().join("log").join(format!("env.{session_id}"))).unwrap();
        text.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    /// Stops everything: Quit and Stop Sessions, then waits for the host to go.
    async fn stop(&self, nodus: Nodus) {
        nodus.menu().quit_and_stop_sessions().await;
        nodus.shutdown();
        for code in self.host.exited().await {
            assert_eq!(code, 0);
        }
    }
}

/// The stand-in `claude`: `--version` answers at once; otherwise it logs its
/// environment and then its arguments (each ended by NUL) by session, turns
/// on bracketed paste, says it's ready and echoes every line it reads. Each
/// log is renamed into place whole, and the environment first: a test that
/// sees a run's arguments reads that run's environment, never a half-written
/// one (`env >` empties the file before it fills it). A headless `-p` run
/// answers with `<log>/answer.json` when a test wrote one, after
/// `<log>/answer.delay` seconds when that's there too, and leaves its
/// arguments in `<log>/p-argv.<pid>` and its folder in `<log>/p-cwd.<pid>`.
fn write_stand_in(file: &Path, log: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
if [ "$1" = "-p" ] && [ -f "{log}/answer.json" ]; then
  pwd > "{log}/tmp.c.$$" && mv "{log}/tmp.c.$$" "{log}/p-cwd.$$"
  for a in "$@"; do printf '%s\000' "$a"; done > "{log}/tmp.p.$$" && mv "{log}/tmp.p.$$" "{log}/p-argv.$$"
  [ -f "{log}/answer.delay" ] && sleep "$(cat "{log}/answer.delay")"
  cat "{log}/answer.json"; exit 0
fi
env > "{log}/tmp.env.$$" && mv "{log}/tmp.env.$$" "{log}/env.$NODUS_SESSION"
for a in "$@"; do printf '%s\000' "$a"; done > "{log}/tmp.argv.$$" && mv "{log}/tmp.argv.$$" "{log}/argv.$NODUS_SESSION.$$"
printf '\033[?2004h'
echo "stand-in ready"
while IFS= read -r line; do echo "got: $line"; done
"#,
        log = log.display()
    );
    std::fs::write(file, script).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// ---------------------------------------------------------------------------
// Events.

struct Events {
    rx: broadcast::Receiver<Event>,
    /// Output so far, by session.
    output: BTreeMap<String, String>,
    seen: Vec<Event>,
}

impl Events {
    fn new(nodus: &Nodus) -> Self {
        Self {
            rx: nodus.subscribe(),
            output: BTreeMap::new(),
            seen: Vec::new(),
        }
    }

    async fn next(&mut self) -> Event {
        let event = tokio::time::timeout(WAIT, self.rx.recv())
            .await
            .unwrap_or_else(|_| panic!("no event in time; seen {:#?}", self.seen))
            .unwrap();
        if let Event::PtyData { session_id, data } = &event {
            self.output.entry(session_id.clone()).or_default().push_str(data);
        }
        self.seen.push(event.clone());
        event
    }

    /// The first event, from now, that `wanted` picks.
    async fn until(&mut self, wanted: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = self.next().await;
            if wanted(&event) {
                return event;
            }
        }
    }

    /// Waits until a session has printed `text`.
    async fn printed(&mut self, session_id: &str, text: &str) {
        while !self.output.get(session_id).is_some_and(|out| out.contains(text)) {
            self.next().await;
        }
    }

    async fn status(&mut self, session_id: &str, status: SessionStatus, live: bool) {
        let want = Event::Status {
            session_id: session_id.to_owned(),
            status,
            live,
        };
        self.until(|e| *e == want).await;
    }
}

// ---------------------------------------------------------------------------
// The session host's HTTP side, as claude's hooks and MCP client reach it.

async fn post(port: u16, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    tokio::time::timeout(WAIT, stream.read_to_string(&mut answer))
        .await
        .expect("an answer")
        .unwrap();
    let status = answer[9..12].parse().unwrap();
    let body = answer
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// Where a session's hooks post, and their token, from its environment.
fn hook_target(env: &BTreeMap<String, String>) -> (u16, String) {
    (env["NODUS_PORT"].parse().unwrap(), env["NODUS_TOKEN"].clone())
}

async fn hook(port: u16, token: &str, session_id: &str, event: &str, payload: &Value) {
    let (status, _) = post(
        port,
        &format!("/hook?evt={event}&sid={session_id}"),
        &[("Authorization", &format!("Bearer {token}"))],
        &payload.to_string(),
    )
    .await;
    assert_eq!(status, 204);
}

async fn mcp(port: u16, token: &str, session_id: &str, message: &Value) -> Value {
    let (status, body) = post(
        port,
        "/mcp",
        &[
            ("Authorization", &format!("Bearer {token}")),
            ("X-Nodus-Session", session_id),
        ],
        &message.to_string(),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

// ---------------------------------------------------------------------------
// Transcripts on disk.

fn transcript_line(kind: &str, text: &str, second: u32) -> String {
    let at = format!("2026-11-01T10:00:{second:02}.000Z");
    let line = if kind == "user" {
        json!({ "type": "user", "timestamp": at, "gitBranch": "main", "message": { "role": "user", "content": text } })
    } else {
        json!({ "type": "assistant", "timestamp": at, "message": { "id": format!("m{second}"), "content": [{ "type": "text", "text": text }] } })
    };
    format!("{line}\n")
}

fn write_transcript(home: &Path, project: &Project, session_id: &str, lines: &[String]) -> PathBuf {
    let dir = nodus_transcripts::transcript_dir(home, &project.repo_path);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{session_id}.jsonl"));
    std::fs::write(&file, lines.concat()).unwrap();
    file
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|w| w[0] == flag && w[1] == value)
}

// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_run_in_the_host_and_hooks_drive_their_status() {
    let world = World::new().await;
    let nodus = world.start().await;
    let info = nodus.app().info().await;
    assert_eq!(info.claude_version.as_deref(), Some("9.9.9 (Claude Code)"));
    assert!(info.claude_path.unwrap().ends_with("/bin/claude"));
    // No host was running, and the launch starts none (PLAT-010 step 8).
    assert_eq!(world.host.count(), 0);

    let repo = world.repo("shop").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);

    // A terminal card: a login shell in the project folder, through a host started for it (SESS-131).
    let terminal = nodus
        .sessions()
        .create(
            &project.id,
            &CreateSessionOptions {
                x: 0.0,
                y: 0.0,
                kind: Some(SessionKind::Terminal),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(world.host.count(), 1);
    assert!(terminal.live);
    assert_eq!(terminal.node.kind, Some(SessionKind::Terminal));
    let terminal_id = terminal.node.session_id.clone();

    // A Claude card with a first prompt: working at once (SESS-129).
    let card = nodus
        .sessions()
        .create(
            &project.id,
            &CreateSessionOptions {
                x: 320.0,
                y: 0.0,
                name: Some("  Fix login  ".into()),
                initial_prompt: Some(" -look at the login form ".into()),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    assert_eq!(card.node.title.as_deref(), Some("Fix login"));
    assert!(card.live && card.status == SessionStatus::Working);
    events.status(&id, SessionStatus::Working, true).await;
    events.printed(&id, "stand-in ready").await;

    // SESS-121…124: its command line, with the hooks and the board tools the host relays.
    let argv = &world.argvs(&id)[0];
    assert!(has_pair(argv, "--session-id", &id), "{argv:?}");
    assert!(has_pair(argv, "--name", "Fix login"));
    assert!(has_pair(argv, "--permission-mode", "acceptEdits"));
    assert!(has_pair(argv, "--mcp-config", nodus_tools::BOARD_MCP_CONFIG));
    assert_eq!(
        argv[argv.len() - 2..],
        ["--".to_owned(), "-look at the login form".to_owned()]
    );
    let settings = &argv[argv.iter().position(|a| a == "--settings").unwrap() + 1];
    assert!(settings.contains("\"statusLine\""));
    let env = world.env_of(&id);
    assert_eq!(env["NODUS_SESSION"], id);
    assert!(env.contains_key("NODUS_HOOK_CONFIG"));
    assert_eq!(env["TERM"], "xterm-256color");
    let (port, token) = hook_target(&env);

    // HOST-216…219: what's running, by project.
    let stats = nodus.projects().stats().await;
    assert_eq!(stats[&project.id].running.sessions, 1);
    assert_eq!(stats[&project.id].running.terminals, 1);
    assert_eq!(stats[&project.id].working, 1);

    // Typing goes to the process (HOST-223, SESS-138).
    nodus.sessions().write(&id, "typed\r");
    events.printed(&id, "got: typed").await;

    // A live session opens resized, with its output to replay (HOST-222, SESS-135).
    let opened = nodus.sessions().open(&project.id, &id, 100.0, 30.0).await.unwrap();
    assert!(opened.live);
    assert!(opened.replay.contains("stand-in ready"), "{:?}", opened.replay);
    nodus.sessions().resize(&id, 90.0, 25.0);

    // Hooks posted to the host move its status (HOST-132…159, HOST-068…078).
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.status(&id, SessionStatus::Done, true).await;
    hook(port, &token, &id, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    events.status(&id, SessionStatus::Working, true).await;
    hook(port, &token, &id, "PermissionRequest", &json!({})).await;
    events.status(&id, SessionStatus::Waiting, true).await;
    // SESS-143: waiting on a question, a prompt sent from the board is refused.
    let err = nodus.sessions().send(&project.id, &id, "more").await.unwrap_err();
    assert_eq!(
        err.ipc_message(),
        "Error invoking remote method 'session:send': Error: It’s waiting for your answer. Open it to reply."
    );
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.status(&id, SessionStatus::Done, true).await;
    // The status line, as usage (HOST-166…173).
    hook(
        port,
        &token,
        &id,
        "StatusLine",
        &json!({ "model": { "display_name": "Opus 5.5" }, "cost": { "total_cost_usd": 0.25 } }),
    )
    .await;
    let usage = events.until(|e| matches!(e, Event::Usage { .. })).await;
    let Event::Usage { session_id, usage } = usage else {
        unreachable!()
    };
    assert_eq!(session_id, id);
    assert_eq!(usage.model.as_deref(), Some("Opus 5.5"));
    assert_eq!(usage.cost_usd, Some(0.25));

    // A prompt sent to a live session is pasted, then sent (SESS-144).
    nodus
        .sessions()
        .send(&project.id, &id, "  second prompt ")
        .await
        .unwrap();
    events.printed(&id, "second prompt\x1b[201~").await;

    // The board tools, through the host's MCP endpoint (TOOL-014, NOTE-001…).
    let note = mcp(
        port,
        &token,
        &id,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                 "params": { "name": "create_note", "arguments": { "text": "Remember the milk" } } }),
    )
    .await;
    assert_eq!(note["id"], 1);
    assert!(note["result"]["isError"].is_null(), "{note}");
    events
        .until(|e| {
            *e == Event::BoardChanged {
                project_id: project.id.clone(),
            }
        })
        .await;
    let listed = mcp(
        port,
        &token,
        &id,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "list_notes", "arguments": {} } }),
    )
    .await;
    assert!(listed.to_string().contains("Remember the milk"), "{listed}");
    let board = nodus.board().load(&project.id).await.unwrap();
    assert_eq!(board.notes.len(), 1);
    assert_eq!(board.notes[0].text, "Remember the milk");
    assert_eq!(board.notes[0].from.as_deref(), Some(id.as_str()));

    // Killing it waits for the exit, then it reads as done and gone (HOST-224, SESS-148).
    // The status machine hears of the exit before the window does (pty.ts's `exited`).
    nodus.sessions().kill(&id).await;
    events.status(&id, SessionStatus::Done, false).await;
    events
        .until(|e| matches!(e, Event::PtyExit { session_id, .. } if *session_id == id))
        .await;
    let stats = nodus.projects().stats().await;
    assert_eq!(stats[&project.id].running.sessions, 0);
    assert_eq!(stats[&project.id].running.terminals, 1);

    // Sent a prompt while stopped, it starts again with it (SESS-145): no
    // transcript yet, so as a new session with the same id.
    events.output.remove(&id);
    nodus.sessions().send(&project.id, &id, "again").await.unwrap();
    events.printed(&id, "stand-in ready").await;
    let runs = world.argvs(&id);
    assert_eq!(runs.len(), 2);
    let again = runs
        .iter()
        .find(|args| args.last().map(String::as_str) == Some("again"))
        .unwrap();
    assert!(has_pair(again, "--session-id", &id));
    assert!(!again.contains(&"--name".to_owned()));

    // SESS-153: stopping waits for every process to exit.
    nodus.sessions().stop(&[id.clone(), terminal_id.clone()]).await;
    let stats = nodus.projects().stats().await;
    assert_eq!(stats[&project.id].running, Default::default());

    // Opening a stopped terminal starts a fresh shell at its size (SESS-136).
    let reopened = nodus
        .sessions()
        .open(&project.id, &terminal_id, 80.0, 24.0)
        .await
        .unwrap();
    assert_eq!((reopened.replay.as_str(), reopened.live), ("", true));
    assert_eq!(nodus.projects().stats().await[&project.id].running.terminals, 1);

    world.stop(nodus).await;
    assert_eq!(world.shell.quits.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_board_merges_the_transcripts_on_disk_and_follows_them() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("docs").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let old = "00000000-0000-4000-8000-0000000000a1";
    let file = write_transcript(
        &world.home,
        &project,
        old,
        &[
            transcript_line("user", "Fix the login", 1),
            transcript_line("assistant", "Done, the form validates now", 2),
        ],
    );
    let mut events = Events::new(&nodus);

    // SESS-072…081: the session on disk is imported into the archive.
    let board = nodus.board().load(&project.id).await.unwrap();
    assert_eq!(board.cards.len(), 1);
    let card = &board.cards[0];
    assert_eq!(card.node.session_id, old);
    assert!(card.node.archived && !card.live && card.status == SessionStatus::Done);
    let meta = card.meta.as_ref().unwrap();
    assert_eq!(meta.title, "Fix the login");
    assert_eq!(
        meta.last_assistant_text.as_deref(),
        Some("Done, the form validates now")
    );
    assert!(nodus.projects().list().await[0].opened_at.is_some());
    assert_eq!(nodus.projects().stats().await[&project.id].total, 1);

    // SESS-162, SESS-175: its conversation, and search.
    let said = nodus.sessions().transcript(&project.id, old).await.unwrap();
    assert_eq!(said.len(), 2);
    let hits = nodus.sessions().search(&project.id, "validates").await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, old);
    // SESS-163
    let err = nodus
        .sessions()
        .agent_transcript(&project.id, old, "../x")
        .await
        .unwrap_err();
    assert_eq!(err.message, "Not an agent of this session");
    assert!(nodus.sessions().agents(&project.id, old).await.unwrap().is_empty());

    // The folder is watched: the transcript growing is a board change
    // (SESS-063…069). The OS's file events start a moment after the load.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let mut grown = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
    std::io::Write::write_all(&mut grown, transcript_line("user", "And the signup form", 3).as_bytes()).unwrap();
    drop(grown);
    events
        .until(|e| {
            *e == Event::BoardChanged {
                project_id: project.id.clone(),
            }
        })
        .await;

    // The board's own changes are kept (SESS-090…106).
    nodus
        .board()
        .save_viewport(
            &project.id,
            nodus_core::domain::Viewport {
                x: 1.5,
                y: 2.0,
                zoom: 0.75,
            },
        )
        .await;
    let board = nodus.board().load(&project.id).await.unwrap();
    assert_eq!(board.viewport.unwrap().zoom, 0.75);
    // SESS-107: a removed card's session is hidden for good.
    nodus.board().remove_node(&project.id, old).await;
    assert!(nodus.board().load(&project.id).await.unwrap().cards.is_empty());

    // Unknown projects, in 0.9.4's words.
    let err = nodus.board().load("nope").await.unwrap_err();
    assert_eq!(
        err.ipc_message(),
        "Error invoking remote method 'board:load': Error: Unknown project nope"
    );

    // Removing the project stops watching it (PLAT-075).
    nodus.projects().remove(&project.id).await;
    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_starts_its_brain_and_a_relaunch_adopts_the_host() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("stats").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);

    // VIEW-100, SESS-134: a view, and its brain on building it.
    let view = nodus
        .views()
        .create(
            &project.id,
            &CreateViewOptions {
                description: "Show the open issues".into(),
                x: 100.4,
                y: 200.0,
            },
        )
        .await
        .unwrap();
    assert_eq!((view.title.as_str(), view.x, view.version), ("New view", 100.0, 0));
    let brain = view.session_id.clone().expect("a brain");
    events
        .until(|e| {
            *e == Event::BoardChanged {
                project_id: project.id.clone(),
            }
        })
        .await;
    events.printed(&brain, "stand-in ready").await;
    let argv = &world.argvs(&brain)[0];
    assert!(has_pair(argv, "--session-id", &brain), "{argv:?}");
    assert!(has_pair(argv, "--permission-mode", "auto"));
    let system = &argv[argv.iter().position(|a| a == "--append-system-prompt").unwrap() + 1];
    assert!(system.contains("Show the open issues") && system.contains(&view.id));
    assert_eq!(argv[argv.len() - 1], "Build this view:\n\nShow the open issues");
    assert!(!argv.contains(&"--name".to_owned()));
    // views:brain gives the brain it has.
    assert_eq!(nodus.views().brain(&project.id, &view.id).await.unwrap(), brain);
    // A brain is running in the background, not as a card (SESS-160).
    let stats = nodus.projects().stats().await;
    assert_eq!(stats[&project.id].running.background, 1);
    assert_eq!(stats[&project.id].active, 0);

    // The page its frame loads, and what the page asks for.
    let page = nodus.views().serve_page(&format!("nodus-view://{}/", view.id));
    assert_eq!(page.status, 200);
    assert!(page.body.contains("window.nodus"));
    let saved = nodus
        .views()
        .call(&project.id, &view.id, "setState", &json!({ "state": { "tab": 2 } }))
        .await
        .unwrap();
    assert_eq!(saved, Value::Null);
    let told = events
        .until(|e| {
            matches!(
                e,
                Event::View {
                    event: ViewEvent::State,
                    ..
                }
            )
        })
        .await;
    assert_eq!(
        told,
        Event::View {
            project_id: project.id.clone(),
            view_id: view.id.clone(),
            event: ViewEvent::State,
            payload: json!({ "tab": 2 }),
        }
    );
    // VIEW-066: the project folder's git status, as the window reads it.
    let git = nodus
        .views()
        .call(&project.id, &view.id, "git", &Value::Null)
        .await
        .unwrap();
    if repo.join(".git").exists() {
        assert!(git["files"].is_array(), "{git}");
    }
    let err = nodus
        .views()
        .call(&project.id, "missing", "sessions", &Value::Null)
        .await
        .unwrap_err();
    assert_eq!(err.channel, "views:call");

    // Quitting lets go of the host; its sessions keep running (PLAT-033, HOST-111).
    nodus.shutdown();
    drop(nodus);
    drop(events);

    // The next launch adopts them, with what happened in them (HOST-105…108).
    let nodus = world.start().await;
    assert_eq!(world.host.count(), 1, "adopted, not started again");
    let opened = nodus.sessions().open(&project.id, &brain, 80.0, 24.0).await.unwrap();
    assert!(opened.live);
    assert!(opened.replay.contains("stand-in ready"), "{:?}", opened.replay);
    let board = nodus.board().load(&project.id).await.unwrap();
    let card = board.cards.iter().find(|c| c.node.session_id == brain).unwrap();
    assert!(card.live && card.status == SessionStatus::Working);
    assert_eq!(nodus.projects().stats().await[&project.id].running.background, 1);

    // Removing the view takes its brain with it (VIEW-117).
    let mut events = Events::new(&nodus);
    nodus.views().remove(&project.id, &view.id).await.unwrap();
    events
        .until(|e| matches!(e, Event::PtyExit { session_id, .. } if *session_id == brain))
        .await;
    let board = nodus.board().load(&project.id).await.unwrap();
    assert!(board.views.is_empty() && board.cards.is_empty());

    world.stop(nodus).await;
}

/// QUEUE-013: prompts queued for a running session through the core reach
/// the window as `Event::Queue`, and go to Claude when its turn ends: from
/// the host, as the Stop hook's answer, or typed in for a hook that doesn't
/// ask for one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_prompts_go_to_claude_when_its_turn_ends() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("queue").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let card = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    events.printed(&id, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&id));
    let queue_event = |items: &[QueuedPrompt]| Event::Queue {
        session_id: id.clone(),
        items: items.to_vec(),
    };

    let sessions = nodus.sessions();
    assert!(sessions.queue(&id).is_empty());
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    let first = sessions.enqueue(&id, "  run the tests\n").await.unwrap();
    let second = sessions.enqueue(&id, "then commit").await.unwrap();
    assert_eq!(
        (first.text.as_str(), second.text.as_str()),
        ("run the tests", "then commit")
    );
    assert!(first.id != second.id && first.at >= before && second.at >= first.at);
    assert_eq!(sessions.queue(&id), vec![first.clone(), second.clone()]);
    events.until(|e| *e == queue_event(std::slice::from_ref(&first))).await;
    events
        .until(|e| *e == queue_event(&[first.clone(), second.clone()]))
        .await;
    world.host.holds(&id, &[first.clone(), second.clone()]).await;

    // The turn ends: the host answers the Stop hook with the first, and the
    // card carries on working.
    let (status, body) = post(
        port,
        &format!("/hook?evt=Stop&sid={id}&reply=1"),
        &[("Authorization", &format!("Bearer {token}"))],
        "{}",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "decision": "block", "reason": nodus_core::domain::queued_reason("run the tests") })
    );
    events.status(&id, SessionStatus::Working, true).await;
    events.until(|e| *e == queue_event(std::slice::from_ref(&second))).await;
    assert_eq!(sessions.queue(&id), vec![second.clone()]);

    // Edited away, then one more, for a hook that doesn't ask: it's typed in.
    sessions.set_queue(&id, vec![]).await.unwrap();
    events.until(|e| *e == queue_event(&[])).await;
    let third = sessions.enqueue(&id, "and push").await.unwrap();
    events.until(|e| *e == queue_event(std::slice::from_ref(&third))).await;
    // The host's echo of the emptied queue reaches the app before its Stop
    // does, and doesn't take the third back out of the app's.
    world.host.holds(&id, std::slice::from_ref(&third)).await;
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.until(|e| *e == queue_event(&[])).await;
    events.printed(&id, "and push\x1b[201~").await;
    assert!(sessions.queue(&id).is_empty());

    let err = sessions.enqueue(&id, " \n ").await.unwrap_err();
    assert_eq!(err.message(), "There’s nothing to queue");
    // Not for a session that isn't running.
    let err = sessions.enqueue("nobody", "hello").await.unwrap_err();
    assert_eq!(
        err.ipc_message(),
        "Error invoking remote method 'session:enqueue': Error: That session isn’t running"
    );
    let err = sessions.set_queue("nobody", vec![]).await.unwrap_err();
    assert_eq!(err.channel, "session:set-queue");
    assert!(sessions.queue("nobody").is_empty());

    world.stop(nodus).await;
}

/// Waits until the stand-in has run `count` times for a session, and gives
/// every run's arguments.
async fn runs(world: &World, session_id: &str, count: usize) -> Vec<Vec<String>> {
    tokio::time::timeout(WAIT, async {
        loop {
            let runs = world.argvs(session_id);
            if runs.len() >= count {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no run {count} of {session_id}: {:?}", world.argvs(session_id)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_switch_starts_claude_again_on_it() {
    use nodus_core::domain::{ModelSwitch, SessionEffort, SessionModel};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("models").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let sessions = nodus.sessions();
    // MODEL-001: started on the card's model and effort.
    let card = sessions
        .create(
            &project.id,
            &CreateSessionOptions {
                model: Some("opus".into()),
                effort: Some("high".into()),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    assert_eq!((card.node.model(), card.node.effort()), (Some("opus"), Some("high")));
    events.printed(&id, "stand-in ready").await;
    let first = &runs(&world, &id, 1).await[0];
    assert!(
        has_pair(first, "--model", "opus") && has_pair(first, "--effort", "high"),
        "{first:?}"
    );
    let node = async || {
        let board = nodus.board().load(&project.id).await.unwrap();
        board.cards.into_iter().find(|c| c.node.session_id == id).unwrap().node
    };

    // MODEL-011: idle, it's started again on the new model at once, its
    // effort kept.
    sessions
        .set_model(&project.id, &id, ModelSwitch::Model(Some(SessionModel::Sonnet)))
        .await
        .unwrap();
    let all = runs(&world, &id, 2).await;
    assert!(
        all.iter()
            .any(|a| has_pair(a, "--model", "sonnet") && has_pair(a, "--effort", "high")),
        "{all:?}"
    );
    assert_eq!(node().await.model(), Some("sonnet"));
    events.status(&id, SessionStatus::Done, false).await;
    events.status(&id, SessionStatus::Done, true).await;

    // Mid-turn, the card takes it now and Claude when the turn ends.
    let (port, token) = hook_target(&world.env_of(&id));
    hook(port, &token, &id, "UserPromptSubmit", &json!({})).await;
    events.status(&id, SessionStatus::Working, true).await;
    sessions
        .set_model(&project.id, &id, ModelSwitch::Effort(Some(SessionEffort::Max)))
        .await
        .unwrap();
    assert_eq!(node().await.effort(), Some("max"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.argvs(&id).len(), 2, "not while it works");
    hook(port, &token, &id, "Stop", &json!({})).await;
    let all = runs(&world, &id, 3).await;
    assert!(
        all.iter()
            .any(|a| has_pair(a, "--model", "sonnet") && has_pair(a, "--effort", "max")),
        "{all:?}"
    );

    // Back to Claude Code's own model: no --model.
    events.status(&id, SessionStatus::Done, false).await;
    events.status(&id, SessionStatus::Done, true).await;
    sessions
        .set_model(&project.id, &id, ModelSwitch::Model(None))
        .await
        .unwrap();
    let all = runs(&world, &id, 4).await;
    assert!(
        all.iter()
            .any(|a| !a.contains(&"--model".to_owned()) && has_pair(a, "--effort", "max")),
        "{all:?}"
    );
    assert_eq!(node().await.model(), None);

    // Not while Claude asks something: the restart would lose the question.
    events.status(&id, SessionStatus::Done, true).await;
    let (port, token) = hook_target(&world.env_of(&id));
    hook(port, &token, &id, "PermissionRequest", &json!({})).await;
    events.status(&id, SessionStatus::Waiting, true).await;
    let err = sessions
        .set_model(&project.id, &id, ModelSwitch::Model(Some(SessionModel::Haiku)))
        .await
        .unwrap_err();
    assert_eq!(err.message(), "Claude is asking you something. Answer it, then switch.");
    assert_eq!(node().await.model(), None);

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_control_starts_the_cards_but_not_a_brain() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("phone").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let remote = |argv: &[String]| {
        argv.iter()
            .filter(|a| a.starts_with("--remote-control"))
            .cloned()
            .collect::<Vec<_>>()
    };
    let sessions = nodus.sessions();

    // Off, as it starts: no Remote Control.
    let before = sessions
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    events.printed(&before.node.session_id, "stand-in ready").await;
    assert!(remote(&world.argvs(&before.node.session_id)[0]).is_empty());

    // SESS-216: on, a card starts with it under its title.
    nodus
        .settings()
        .update(SettingsPatch {
            remote_control: Some(true),
            ..SettingsPatch::default()
        })
        .await;
    let card = sessions
        .create(
            &project.id,
            &CreateSessionOptions {
                name: Some("Fix login".into()),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    events.printed(&id, "stand-in ready").await;
    assert_eq!(remote(&world.argvs(&id)[0]), ["--remote-control=Fix login"]);

    // A view's brain doesn't.
    let view = nodus
        .views()
        .create(
            &project.id,
            &CreateViewOptions {
                description: "Show the open issues".into(),
                x: 0.0,
                y: 400.0,
            },
        )
        .await
        .unwrap();
    let brain = view.session_id.clone().expect("a brain");
    events.printed(&brain, "stand-in ready").await;
    assert!(remote(&world.argvs(&brain)[0]).is_empty());

    world.stop(nodus).await;
}

#[test]
fn a_consultants_board_tools_are_board_tools() {
    // CONS-012: allowed like every board tool, so a copy never stops to ask.
    let board: Vec<&str> = nodus_views::CONSULTANT_TOOLS
        .into_iter()
        .filter(|tool| tool.starts_with("mcp__"))
        .collect();
    assert_eq!(board.len(), 3);
    for tool in board {
        assert!(nodus_tools::BOARD_TOOL_RULES.contains(&tool), "{tool}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_consultants_reach_its_sessions_and_never_its_repository() {
    // CONS-010, CONS-016, CONS-020, CONS-021
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("consulted").await;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]).await;
    let add = |repo: &Path| {
        let path = repo.to_string_lossy().into_owned();
        let projects = nodus.projects();
        async move { projects.add(Some(path)).await.unwrap().unwrap() }
    };
    let project = add(&repo).await;
    let other = add(&world.repo("plain").await).await;
    let mut events = Events::new(&nodus);
    let sessions = nodus.sessions();
    let value = |argv: &[String], flag: &str| argv.iter().position(|a| a == flag).map(|at| argv[at + 1].clone());
    let shared = world.user_data.join("claude-plugin").to_string_lossy().into_owned();

    // The owner writes a UX consultant into Nodus's data folder.
    let folder = world.user_data.join("consultants").join(&project.id).join("ux");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("brain.md"),
        "Owner: Saleem\nAsk me about: how the app looks and reads\n\nNeutral first.\n",
    )
    .unwrap();
    std::fs::write(folder.join("lessons.md"), "- 2026-11-14: Colour only for meaning.\n").unwrap();

    let card = sessions
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    events.printed(&id, "stand-in ready").await;
    let argv = &world.argvs(&id)[0];
    let plugin = world.user_data.join("claude-plugin").join(&project.id);
    assert_eq!(value(argv, "--plugin-dir"), Some(plugin.to_string_lossy().into_owned()));
    assert_eq!(
        value(argv, "--add-dir"),
        Some(folder.parent().unwrap().to_string_lossy().into_owned())
    );
    let note = value(argv, "--append-system-prompt").expect("the consultants' note");
    assert!(
        note.contains("- ux (the nodus:consult-ux agent): how the app looks and reads\n"),
        "{note}"
    );
    let agent = std::fs::read_to_string(plugin.join("agents/consult-ux.md")).unwrap();
    assert!(agent.contains("Ask me about: how the app looks and reads."));
    assert!(plugin.join("skills/views/SKILL.md").exists());

    // A view's brain in that project hears of them after its own prompt.
    let view = nodus
        .views()
        .create(
            &project.id,
            &CreateViewOptions {
                description: "Show the open issues".into(),
                x: 0.0,
                y: 400.0,
            },
        )
        .await
        .unwrap();
    let brain = view.session_id.clone().expect("a brain");
    events.printed(&brain, "stand-in ready").await;
    let brain_argv = &world.argvs(&brain)[0];
    assert_eq!(brain_argv.iter().filter(|a| *a == "--append-system-prompt").count(), 1);
    let prompt = value(brain_argv, "--append-system-prompt").unwrap();
    assert!(prompt.starts_with("You are the brain of"), "{prompt}");
    assert!(prompt.ends_with(&note), "{prompt}");

    // Another project's sessions load the shared plugin, as before.
    let plain = sessions
        .create(&other.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    events.printed(&plain.node.session_id, "stand-in ready").await;
    let plain_argv = &world.argvs(&plain.node.session_id)[0];
    assert_eq!(value(plain_argv, "--plugin-dir"), Some(shared.clone()));
    assert_eq!(value(plain_argv, "--add-dir"), None);
    assert_eq!(value(plain_argv, "--append-system-prompt"), None);

    // The consultant gone: its agent goes, and the next session is back on the shared plugin.
    std::fs::remove_dir_all(&folder).unwrap();
    let after = sessions
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    events.printed(&after.node.session_id, "stand-in ready").await;
    let after_argv = &world.argvs(&after.node.session_id)[0];
    assert_eq!(value(after_argv, "--plugin-dir"), Some(shared));
    assert!(!plugin.join("agents/consult-ux.md").exists());

    // Nothing of it went into the repository.
    assert_eq!(git(&repo, &["status", "--porcelain", "--ignored"]).await, "");

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owners_review_writes_lessons_and_rewrites_the_agent() {
    // CONS-086…CONS-089
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("reviewed").await;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]).await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let card = nodus
        .consultants()
        .create(&project.id, "UX", "Saleem", "UI, copy", 0.0, 0.0)
        .await
        .unwrap()
        .card;
    let folder = world.user_data.join("consultants").join(&project.id).join("ux");
    // Three lines a settled consultation put on its list (CONS-081).
    let line = |id: &str, kind: &str, text: &str| {
        serde_json::json!({ "id": id, "kind": kind, "text": text, "consult": "s1/t1",
            "session": "s1", "asker": "T-61 Settings sheet", "at": 1.0 })
    };
    std::fs::write(
        folder.join("review.json"),
        serde_json::json!([
            line("l1", "lesson", "Every empty state offers the next step."),
            line("l2", "assumption", "Captions at 11px are fine."),
            line("l3", "assumption", "Grey 500 for hints."),
        ])
        .to_string(),
    )
    .unwrap();
    let board = nodus.board().load(&project.id).await.unwrap();
    assert_eq!(board.consultants[0].review.len(), 3);
    // The project's agent, as a session starting there writes it.
    nodus_views::write_project_plugin(&world.user_data, &project.id, nodus_core::VERSION).unwrap();
    let agent = world
        .user_data
        .join("claude-plugin")
        .join(&project.id)
        .join("agents/consult-ux.md");
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    let modified = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
    assert!(!read(&agent).contains("Every empty state"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let day = nodus_board::consult_review::lesson_day(now.as_millis() as f64);
    let consultants = nodus.consultants();

    // Accept: the line into lessons.md, and the agent has it.
    std::thread::sleep(Duration::from_millis(20));
    let at = modified(&agent);
    consultants
        .review(&project.id, &card.id, "l1", &Review::Accept)
        .await
        .unwrap();
    assert_eq!(
        read(&folder.join("lessons.md")),
        format!("- {day}: Every empty state offers the next step.\n")
    );
    assert_ne!(modified(&agent), at, "the agent is written again");
    assert!(read(&agent).contains(&format!("\n- {day}: Every empty state offers the next step.\n")));

    // Skip: nothing written, the agent left alone.
    std::thread::sleep(Duration::from_millis(20));
    let at = modified(&agent);
    consultants
        .review(&project.id, &card.id, "l3", &Review::Skip)
        .await
        .unwrap();
    assert_eq!(read(&folder.join("lessons.md")).lines().count(), 1);
    assert_eq!(modified(&agent), at);

    // Correct: the owner's line instead, a ticket to fix what followed, and the agent has it.
    let correct = Review::Correct {
        text: "Captions are 12px; 11px only for times.".into(),
        ticket: true,
    };
    let done = consultants.review(&project.id, &card.id, "l2", &correct).await.unwrap();
    assert_eq!(
        read(&folder.join("lessons.md")),
        format!("- {day}: Every empty state offers the next step.\n- {day}: Captions are 12px; 11px only for times.\n")
    );
    assert_ne!(modified(&agent), at);
    assert!(read(&agent).contains(&format!("\n- {day}: Captions are 12px; 11px only for times.\n")));
    assert!(!read(&agent).contains("Captions at 11px are fine."));
    let ticket = done.ticket.expect("a loose ticket");
    let board = nodus.board().load(&project.id).await.unwrap();
    assert!(board.tickets.iter().any(|t| t.id == ticket.id && t.is_loose()));
    assert!(board.consultants[0].review.is_empty());
    assert_eq!(board.consultants[0].week.lessons, 2);

    // A line reviewed already says so.
    let err = consultants
        .review(&project.id, &card.id, "l2", &Review::Skip)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "That line was reviewed already");
    // Nothing of it went into the repository.
    assert_eq!(git(&repo, &["status", "--porcelain", "--ignored"]).await, "");

    world.stop(nodus).await;
}

/// git in `dir`, as nobody's config sees it, failing the test when it fails.
async fn git(dir: &Path, args: &[&str]) -> String {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_with_worktrees_gives_each_claude_card_its_own() {
    use nodus_core::domain::ProjectPatch;
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let sessions = nodus.sessions();
    let start = async |kind: Option<SessionKind>| {
        let card = sessions
            .create(
                &project.id,
                &CreateSessionOptions {
                    kind,
                    ..CreateSessionOptions::default()
                },
            )
            .await
            .unwrap();
        (card.node.session_id.clone(), card.node.worktree())
    };
    let trust = |accepted: bool| {
        let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": accepted } } });
        std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    };
    trust(true);

    // Off until it's turned on.
    let (plain, worktree) = start(None).await;
    events.printed(&plain, "stand-in ready").await;
    assert_eq!(worktree, None);
    assert!(!runs(&world, &plain, 1).await[0].contains(&"--worktree".to_owned()));

    // SESS-217, SESS-219: on, a Claude card gets one Claude Code makes.
    let on = ProjectPatch {
        worktrees: Some(true),
        ..ProjectPatch::default()
    };
    assert_eq!(
        nodus.projects().update(&project.id, on).await.unwrap().worktrees,
        Some(true)
    );
    let (id, worktree) = start(None).await;
    let worktree = worktree.expect("the card's worktree");
    let name = format!("nodus-{}", &id[..8]);
    assert_eq!(
        worktree.path,
        repo.join(".claude/worktrees").join(&name).to_string_lossy()
    );
    assert_eq!(worktree.branch, format!("worktree-{name}"));
    events.printed(&id, "stand-in ready").await;
    let first = &runs(&world, &id, 1).await[0];
    assert!(has_pair(first, "--worktree", &name), "{first:?}");

    // A terminal stays in the project's folder.
    let (terminal, worktree) = start(Some(SessionKind::Terminal)).await;
    assert_eq!(worktree, None);
    nodus.board().remove_node(&project.id, &terminal).await;

    // SESS-218: a folder Claude Code doesn't trust yet starts in place, so
    // its trust dialog shows.
    trust(false);
    let (untrusted, worktree) = start(None).await;
    events.printed(&untrusted, "stand-in ready").await;
    assert_eq!(worktree, None);
    assert!(!runs(&world, &untrusted, 1).await[0].contains(&"--worktree".to_owned()));

    // SESS-220: removing the card removes its worktree, its uncommitted
    // changes saved first, and keeps its branch while only it has commits.
    // The stand-in doesn't make worktrees, so this does as Claude Code would.
    let path = PathBuf::from(&worktree_of(&nodus, &project.id, &id).await.path);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("worktree-{name}"),
            &path.to_string_lossy(),
            "HEAD",
        ],
    )
    .await;
    git(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "claude session",
            &path.to_string_lossy(),
        ],
    )
    .await;
    std::fs::write(path.join("login.ts"), "export {}\n").unwrap();
    git(&path, &["add", "-A"]).await;
    git(&path, &["commit", "-qm", "Login"]).await;
    std::fs::write(path.join("README.md"), "shop, edited\n").unwrap();
    std::fs::write(path.join("notes.txt"), "new\n").unwrap();
    nodus.board().remove_node(&project.id, &id).await;
    assert!(!path.exists(), "the worktree is gone");
    assert!(
        git(&repo, &["branch", "--list", &format!("worktree-{name}")])
            .await
            .contains(&name)
    );
    let saved: Vec<PathBuf> = std::fs::read_dir(world.user_data.join("saved"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].file_name().unwrap().to_string_lossy().starts_with(&id));
    let patch = std::fs::read_to_string(saved[0].join("changes.patch")).unwrap();
    assert!(patch.contains("shop, edited") && patch.contains("notes.txt"), "{patch}");
    assert!(!patch.contains("login.ts"), "commits stay on the branch");

    // One with nothing in it goes with its branch, and nothing is saved.
    trust(true);
    let (empty, worktree) = start(None).await;
    let worktree = worktree.expect("the card's worktree");
    events.printed(&empty, "stand-in ready").await;
    git(
        &repo,
        &["worktree", "add", "-q", "-b", &worktree.branch, &worktree.path, "HEAD"],
    )
    .await;
    nodus.board().remove_node(&project.id, &empty).await;
    assert!(!Path::new(&worktree.path).exists());
    assert_eq!(git(&repo, &["branch", "--list", &worktree.branch]).await, "");
    assert_eq!(std::fs::read_dir(world.user_data.join("saved")).unwrap().count(), 1);

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_resumes_its_copy_of_the_conversation_in_its_sources_worktree() {
    use nodus_core::domain::{ForkFrom, ProjectPatch};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let on = ProjectPatch {
        worktrees: Some(true),
        ..ProjectPatch::default()
    };
    nodus.projects().update(&project.id, on).await.unwrap();
    let mut events = Events::new(&nodus);
    let sessions = nodus.sessions();

    let source = sessions
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    let source_id = source.node.session_id.clone();
    let worktree = source.node.worktree().expect("the source's worktree");
    events.printed(&source_id, "stand-in ready").await;
    // What Claude Code would have made and written by now.
    git(
        &repo,
        &["worktree", "add", "-q", "-b", &worktree.branch, &worktree.path, "HEAD"],
    )
    .await;
    let dir = nodus_transcripts::transcript_dir(&world.home, &worktree.path);
    std::fs::create_dir_all(&dir).unwrap();
    let line = |kind: &str, uuid: &str, parent: Option<&str>| {
        format!(
            "{}\n",
            json!({ "type": kind, "uuid": uuid, "parentUuid": parent, "sessionId": source_id,
                    "message": { "role": kind, "content": uuid } })
        )
    };
    let said = [
        line("user", "u1", None),
        line("assistant", "a1", Some("u1")),
        line("user", "u2", Some("a1")),
        line("assistant", "a2", Some("u2")),
    ];
    std::fs::write(dir.join(format!("{source_id}.jsonl")), said.concat()).unwrap();

    // SESS-222: the fork resumes its own copy, up to that message, by name,
    // where its source works, and makes no worktree of its own.
    let fork = sessions
        .create(
            &project.id,
            &CreateSessionOptions {
                name: Some("Shop (fork)".into()),
                fork: Some(ForkFrom {
                    session_id: source_id.clone(),
                    message_id: "a1".into(),
                }),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    let fork_id = fork.node.session_id.clone();
    assert_eq!(fork.node.worktree(), Some(worktree.clone()));
    assert_eq!(fork.node.parents, Some(vec![source_id.clone()]));
    assert!(fork.live && fork.status == SessionStatus::Done);
    events.printed(&fork_id, "stand-in ready").await;
    let argv = &runs(&world, &fork_id, 1).await[0];
    assert!(has_pair(argv, "--resume", &fork_id), "{argv:?}");
    assert!(has_pair(argv, "--name", "Shop (fork)"), "{argv:?}");
    assert!(
        !argv.iter().any(|a| a == "--worktree" || a == "--session-id"),
        "{argv:?}"
    );
    let copied = std::fs::read_to_string(dir.join(format!("{fork_id}.jsonl"))).unwrap();
    assert_eq!(copied.lines().count(), 2);

    // SESS-223: the worktree stays while either card still uses it.
    nodus.board().remove_node(&project.id, &fork_id).await;
    assert!(Path::new(&worktree.path).exists(), "the source still works there");
    nodus.board().remove_node(&project.id, &source_id).await;
    assert!(!Path::new(&worktree.path).exists());

    world.stop(nodus).await;
}

/// A card's worktree, as the board has it.
async fn worktree_of(nodus: &Nodus, project_id: &str, session_id: &str) -> nodus_core::domain::Worktree {
    let board = nodus.board().load(project_id).await.unwrap();
    let card = board
        .cards
        .into_iter()
        .find(|c| c.node.session_id == session_id)
        .unwrap();
    card.node.worktree().expect("a worktree")
}

/// The argument after `flag`, if it's there.
fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == flag)?;
    args.get(at + 1).map(String::as_str)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_coordinator_starts_with_its_playbook_and_hears_from_its_members() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("crew").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    // A session from before there was a coordinator starts with no note.
    let before = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&before, "stand-in ready").await;
    assert!(arg_after(&world.argvs(&before)[0], "--append-system-prompt").is_none());

    // COORD-012, COORD-030, COORD-031: the coordinator, in auto mode, with
    // its playbook and the ask rules.
    let card = nodus
        .coordinator()
        .create(
            &project.id,
            &CreateSessionOptions {
                x: 900.0,
                initial_prompt: Some("Release in batches.".into()),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap();
    let c = card.node.session_id.clone();
    events.printed(&c, "stand-in ready").await;
    let argv = &world.argvs(&c)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    let playbook = arg_after(argv, "--append-system-prompt").unwrap();
    assert!(playbook.contains("[Nodus] Board report"), "{playbook}");
    // COORD-063 is a server board's alone.
    assert!(!playbook.contains("Nodus server"), "{playbook}");
    let settings: Value = serde_json::from_str(arg_after(argv, "--settings").unwrap()).unwrap();
    assert!(
        settings["permissions"]["ask"]
            .as_array()
            .unwrap()
            .contains(&json!("Bash(gh pr merge:*)"))
    );
    assert!(settings["hooks"].is_object(), "the hooks are still there");
    assert_eq!(argv[argv.len() - 1], "Release in batches.");

    // COORD-040: a session started now is told about it.
    let member = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&member, "stand-in ready").await;
    let note = arg_after(&world.argvs(&member)[0], "--append-system-prompt")
        .unwrap()
        .to_owned();
    assert!(note.contains("has a coordinator"), "{note}");
    assert!(!note.contains("started you"));

    // COORD-020: a member's turn ending waits for the next report.
    let (port, token) = hook_target(&world.env_of(&member));
    hook(port, &token, &member, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    events.status(&member, SessionStatus::Working, true).await;
    hook(port, &token, &member, "Stop", &json!({})).await;
    events.status(&member, SessionStatus::Done, true).await;
    let pending = tokio::time::timeout(WAIT, async {
        loop {
            let board = nodus.board().load(&project.id).await.unwrap();
            let pending = board.coordinator.map(|c| c.pending).unwrap_or_default();
            if !pending.is_empty() {
                return pending;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("no event for the member's turn");
    assert_eq!(pending[0].session_id, member);
    assert!(pending[0].text.starts_with("ended its turn"), "{pending:?}");

    // COORD-032: the coordinator's tools, which others don't have.
    let (port, token) = hook_target(&world.env_of(&c));
    let names = |listed: &Value| -> Vec<String> {
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let theirs = names(&mcp(port, &token, &c, &list).await);
    assert!(
        theirs.ends_with(&["start_session".to_owned(), "message_session".to_owned()]),
        "{theirs:?}"
    );
    let (member_port, member_token) = hook_target(&world.env_of(&member));
    let members = names(&mcp(member_port, &member_token, &member, &list).await);
    assert!(!members.contains(&"start_session".to_owned()));
    let refused = mcp(
        member_port,
        &member_token,
        &member,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                 "params": { "name": "start_session", "arguments": { "title": "x", "prompt": "y" } } }),
    )
    .await;
    assert_eq!(refused["result"]["isError"], json!(true));

    // COORD-033: a session inside it, told who started it.
    let started = mcp(
        port,
        &token,
        &c,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                 "params": { "name": "start_session", "arguments": { "title": "Release notes", "prompt": "Draft the notes." } } }),
    )
    .await;
    assert!(started["result"]["isError"].is_null(), "{started}");
    let text = started["result"]["content"][0]["text"].as_str().unwrap();
    let inside = serde_json::from_str::<Value>(text).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    events.printed(&inside, "stand-in ready").await;
    let argv = &world.argvs(&inside)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    assert!(
        arg_after(argv, "--append-system-prompt")
            .unwrap()
            .contains("started you")
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|x| x.node.session_id == inside).unwrap().node;
    assert!(node.inside());

    // COORD-034: a message to an idle member is typed in, marked as the coordinator's.
    let sent = mcp(
        port,
        &token,
        &c,
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                 "params": { "name": "message_session", "arguments": { "session_id": member, "text": "Merge #64." } } }),
    )
    .await;
    assert!(sent["result"]["isError"].is_null(), "{sent}");
    events.printed(&member, "Merge #64.").await;
    let stranger = mcp(
        port,
        &token,
        &c,
        &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                 "params": { "name": "message_session", "arguments": { "session_id": "nobody", "text": "Hi." } } }),
    )
    .await;
    assert_eq!(stranger["result"]["isError"], json!(true));

    world.stop(nodus).await;
}

// ---------------------------------------------------------------------------
// Sessions that sessions start (04 TOOL-117).

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_starts_a_helper_beside_it_and_helpers_start_only_a_few() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("helpers").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let caller = nodus
        .sessions()
        .create(
            &project.id,
            &CreateSessionOptions {
                auto_mode: Some(true),
                model: Some("sonnet".into()),
                ..CreateSessionOptions::default()
            },
        )
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&caller, "stand-in ready").await;

    // Its tool, allowed like the other board tools.
    let argv = &world.argvs(&caller)[0];
    assert!(argv.contains(&"mcp__nodus__create_session".to_owned()), "{argv:?}");

    // The helper runs the prompt in the caller's mode, on its model, through
    // the same launch as every session, as an ordinary card.
    let (port, token) = hook_target(&world.env_of(&caller));
    let made = tool(
        port,
        &token,
        &caller,
        "create_session",
        json!({ "prompt": "Run the tests and fix what fails.", "title": "Tests" }),
    )
    .await
    .unwrap();
    let helper = made["session_id"].as_str().unwrap().to_owned();
    events.printed(&helper, "stand-in ready").await;
    let argv = &world.argvs(&helper)[0];
    assert_eq!(argv[argv.len() - 1], "Run the tests and fix what fails.");
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    assert!(has_pair(argv, "--model", "sonnet"), "{argv:?}");
    assert!(
        arg_after(argv, "--append-system-prompt").is_none(),
        "no coordinator, no note"
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let card = board.cards.iter().find(|x| x.node.session_id == helper).unwrap();
    assert_eq!(card.node.started_by().as_deref(), Some(caller.as_str()));
    assert_eq!(card.node.title.as_deref(), Some("Tests"));
    assert!(!card.node.inside() && card.node.expanded.is_none());

    // The helper starts two, and those start none.
    let (helper_port, helper_token) = hook_target(&world.env_of(&helper));
    let mut theirs = Vec::new();
    for prompt in ["Check the docs.", "Check the site."] {
        let made = tool(
            helper_port,
            &helper_token,
            &helper,
            "create_session",
            json!({ "prompt": prompt }),
        )
        .await
        .unwrap();
        theirs.push(made["session_id"].as_str().unwrap().to_owned());
    }
    let refused = tool(
        helper_port,
        &helper_token,
        &helper,
        "create_session",
        json!({ "prompt": "More." }),
    )
    .await
    .unwrap_err();
    assert!(
        refused.starts_with("You were started by another session, so you can start at most 2"),
        "{refused}"
    );
    events.printed(&theirs[0], "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&theirs[0]));
    let refused = tool(
        port,
        &token,
        &theirs[0],
        "create_session",
        json!({ "prompt": "Deeper." }),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("so you can’t start sessions"), "{refused}");

    world.stop(nodus).await;
}

// ---------------------------------------------------------------------------
// Rails (spec 23).

/// A ticket as the board has it now.
async fn ticket_now(nodus: &Nodus, project_id: &str, ticket_id: &str) -> Option<nodus_core::domain::BoardTicket> {
    let board = nodus.board().load(project_id).await.unwrap();
    board.tickets.into_iter().find(|t| t.id == ticket_id)
}

/// Waits until a ticket is as `wanted` says, and gives it.
async fn ticket_until(
    nodus: &Nodus,
    project_id: &str,
    ticket_id: &str,
    wanted: impl Fn(&nodus_core::domain::BoardTicket) -> bool,
) -> nodus_core::domain::BoardTicket {
    let mut last = None;
    let found = tokio::time::timeout(WAIT, async {
        loop {
            let ticket = ticket_now(nodus, project_id, ticket_id).await;
            if let Some(t) = ticket.as_ref().filter(|t| wanted(t)) {
                return t.clone();
            }
            last = ticket;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("the ticket never got there: {last:#?}"))
}

/// A ticket from the user, with a title, a brief and checks.
fn new_ticket(title: &str, brief: &str, done_when: &[&str], needs: &[&str]) -> nodus_core::NewTicket {
    nodus_core::NewTicket {
        title: Some(title.to_owned()),
        done_when: done_when.iter().map(|c| (*c).to_owned()).collect(),
        needs: needs.iter().map(|n| (*n).to_owned()).collect(),
        ..nodus_core::NewTicket::from_you(brief)
    }
}

/// A turn of a ticket's session, as its hooks say it: a prompt, then the
/// turn's end.
async fn turn(world: &World, events: &mut Events, session_id: &str, end: &str, payload: Value) {
    let (port, token) = hook_target(&world.env_of(session_id));
    hook(port, &token, session_id, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    hook(port, &token, session_id, end, &payload).await;
    events.status(session_id, SessionStatus::Done, true).await;
}

// ---------------------------------------------------------------------------
// 16 QUEUE-015…QUEUE-017: a session goes on by itself after a dropped
// connection.

/// How the fake API answers a turn.
#[derive(Debug, Clone, Copy)]
enum Reply {
    Answer,
    /// It answers once the test lets it ([`FakeApi::let_answer`]), as a
    /// long turn does.
    Late,
    /// It drops the connection after a while, as a lost connection does
    /// (`server_error`).
    Drop(Duration),
    /// 429: the usage limit (`rate_limit`).
    Limit,
}

const DROP: Reply = Reply::Drop(Duration::ZERO);

/// The API the API stand-in asks once a turn, answering each as it's told,
/// in order, then answering.
struct FakeApi {
    url: String,
    plan: Arc<Mutex<std::collections::VecDeque<Reply>>>,
    asked: Arc<AtomicUsize>,
    /// One permit for each late answer that can go.
    late: Arc<tokio::sync::Semaphore>,
    task: JoinHandle<()>,
}

impl FakeApi {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let plan: Arc<Mutex<std::collections::VecDeque<Reply>>> = Arc::default();
        let asked = Arc::new(AtomicUsize::new(0));
        let late = Arc::new(tokio::sync::Semaphore::new(0));
        let (replies, count, gate) = (Arc::clone(&plan), Arc::clone(&asked), Arc::clone(&late));
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                let reply = replies.lock().unwrap().pop_front().unwrap_or(Reply::Answer);
                let gate = Arc::clone(&gate);
                tokio::spawn(async move {
                    let mut request = [0u8; 4096];
                    let _ = stream.read(&mut request).await;
                    let status = match reply {
                        Reply::Answer => "200 OK",
                        Reply::Late => {
                            gate.acquire().await.unwrap().forget();
                            "200 OK"
                        }
                        Reply::Limit => "429 Too Many Requests",
                        Reply::Drop(after) => {
                            tokio::time::sleep(after).await;
                            return;
                        }
                    };
                    let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        Self {
            url,
            plan,
            asked,
            late,
            task,
        }
    }

    /// How the next turns are answered.
    fn plan(&self, replies: &[Reply]) {
        *self.plan.lock().unwrap() = replies.iter().copied().collect();
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    /// The oldest late answer goes.
    fn let_answer(&self) {
        self.late.add_permits(1);
    }
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A world whose stand-in `claude` asks `api` once a turn and says how the
/// turn went through its hooks, as Claude Code does: `UserPromptSubmit` for
/// each line it reads, then `Stop` when the API answered, or `StopFailure`
/// with `server_error` when the connection dropped and `rate_limit` at 429.
async fn api_world(api: &FakeApi) -> World {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::new().await;
    world.env.insert("FAKE_API".into(), api.url.clone());
    let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
env > "LOG/tmp.env.$$" && mv "LOG/tmp.env.$$" "LOG/env.$NODUS_SESSION"
hook() {
  curl -s -o /dev/null -X POST -H "Authorization: Bearer $NODUS_TOKEN" -H "Content-Type: application/json" \
    --data "$2" "http://127.0.0.1:$NODUS_PORT/hook?evt=$1&sid=$NODUS_SESSION"
}
printf '\033[?2004h'
echo "stand-in ready"
while IFS= read -r line; do
  prompt=$(printf '%s' "$line" | tr -d '\033\r"\\' | sed 's/\[20[01]~//g')
  echo "got: $prompt"
  hook UserPromptSubmit "{\"prompt\":\"$prompt\"}"
  code=$(curl -s -o /dev/null -w '%{http_code}' -m 20 "$FAKE_API/v1/messages")
  case "$code" in
    200) hook Stop '{}' ;;
    429) hook StopFailure '{"error":"rate_limit","last_assistant_message":"You hit your limit"}' ;;
    *) hook StopFailure '{"error":"server_error","last_assistant_message":"API Error: Connection lost mid-response"}' ;;
  esac
done
"#
    .replace("LOG", &world.root().join("log").display().to_string());
    let file = world.root().join("bin/claude");
    std::fs::write(&file, script).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    world
}

/// The next `ev:continuing` for a session: how long until `Continue.` goes,
/// or none once nothing waits.
async fn continuing(events: &mut Events, session_id: &str) -> Option<u64> {
    let event = events
        .until(|e| matches!(e, Event::Continuing { session_id: s, .. } if s == session_id))
        .await;
    match event {
        Event::Continuing { wait_ms, .. } => wait_ms,
        _ => unreachable!(),
    }
}

/// Whether any `ev:continuing` so far started a wait for a session.
fn waited(events: &Events, session_id: &str) -> bool {
    events
        .seen
        .iter()
        .any(|e| matches!(e, Event::Continuing { session_id: s, wait_ms: Some(_) } if s == session_id))
}

/// How many times the API stand-in read `Continue.` for a session.
fn continued(events: &Events, session_id: &str) -> usize {
    events
        .output
        .get(session_id)
        .map_or(0, |out| out.matches("got: Continue.").count())
}

/// A running Claude card in a new project, ready for prompts.
async fn api_session(world: &World, nodus: &Nodus, events: &mut Events) -> (Project, String) {
    let project = plain_project(world, nodus, "shop").await;
    let card = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap();
    let id = card.node.session_id.clone();
    events.printed(&id, "stand-in ready").await;
    (project, id)
}

/// QUEUE-015, QUEUE-016: a turn that ends on a dropped connection is sent
/// `Continue.` after 10 s, 30 s, 90 s (shorter here), three times in a row
/// at most; a turn that runs ends the streak.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_connection_continues_by_itself_three_times_at_most() {
    let api = FakeApi::start().await;
    let world = api_world(&api).await;
    let waits = [200, 400, 800].map(Duration::from_millis);
    let nodus = world.start_continuing(&waits).await;
    let mut events = Events::new(&nodus);
    let (project, id) = api_session(&world, &nodus, &mut events).await;
    let sessions = nodus.sessions();

    // Every turn drops: the user's, then three of Nodus's own.
    api.plan(&[DROP; 4]);
    sessions.send(&project.id, &id, "Fix the build").await.unwrap();
    for wait in waits {
        assert_eq!(continuing(&mut events, &id).await, Some(wait.as_millis() as u64));
        let from = std::time::Instant::now();
        assert_eq!(continuing(&mut events, &id).await, None);
        assert!(
            from.elapsed() >= wait - Duration::from_millis(20),
            "{:?}",
            from.elapsed()
        );
        events.status(&id, SessionStatus::Working, true).await;
        events.status(&id, SessionStatus::Done, true).await;
    }
    // The fourth failure in a row is left to the user.
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(api.asked(), 4);
    assert_eq!(continued(&events, &id), 3);
    let since_last_end = events.seen.iter().rev().take_while(|e| {
        !matches!(
            e,
            Event::Status {
                status: SessionStatus::Done,
                ..
            }
        )
    });
    assert!(
        !since_last_end
            .into_iter()
            .any(|e| matches!(e, Event::Continuing { .. })),
        "{:#?}",
        events.seen
    );

    // Continue by hand: the user's prompt starts a new streak, from the
    // first wait. Nodus's Continue. then runs to the end.
    api.plan(&[DROP, Reply::Answer]);
    sessions.send(&project.id, &id, "Continue.").await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, Some(200));
    assert_eq!(continuing(&mut events, &id).await, None);
    events.status(&id, SessionStatus::Working, true).await;
    events.status(&id, SessionStatus::Done, true).await;
    assert_eq!(api.asked(), 6);

    // A turn that ran ended the streak: the next failure waits the first
    // wait again (a turn Claude started itself, by its hooks alone).
    let (port, token) = hook_target(&world.env_of(&id));
    let dropped =
        json!({ "error": "server_error", "last_assistant_message": "API Error: Connection lost mid-response" });
    hook(port, &token, &id, "StopFailure", &dropped).await;
    assert_eq!(continuing(&mut events, &id).await, Some(200));
    sessions.cancel_continue(&id).await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, None);

    world.stop(nodus).await;
}

/// QUEUE-017: Cancel stops the wait, and so does anything sent meanwhile,
/// which goes in its place, or the session stopping; Continue by hand
/// still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_or_a_message_stops_the_wait() {
    let api = FakeApi::start().await;
    let world = api_world(&api).await;
    let wait = Duration::from_millis(500);
    let nodus = world.start_continuing(&[wait; 3]).await;
    let mut events = Events::new(&nodus);
    let (project, id) = api_session(&world, &nodus, &mut events).await;
    let sessions = nodus.sessions();

    api.plan(&[DROP]);
    sessions.send(&project.id, &id, "Fix the build").await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, Some(500));
    sessions.cancel_continue(&id).await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, None);
    tokio::time::sleep(wait * 3).await;
    assert_eq!(api.asked(), 1);
    assert_eq!(continued(&events, &id), 0);
    // Nothing waits: cancelling again does nothing.
    sessions.cancel_continue(&id).await.unwrap();

    // Continue, pressed: it runs.
    api.plan(&[Reply::Answer]);
    sessions.send(&project.id, &id, "Continue.").await.unwrap();
    events.status(&id, SessionStatus::Working, true).await;
    events.status(&id, SessionStatus::Done, true).await;
    assert_eq!(api.asked(), 2);

    // A message sent while it waits goes instead of Continue.
    api.plan(&[DROP, Reply::Answer]);
    sessions.send(&project.id, &id, "Fix the tests").await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, Some(500));
    sessions.send(&project.id, &id, "Try the other way").await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, None);
    events.printed(&id, "got: Try the other way").await;
    events.status(&id, SessionStatus::Done, true).await;
    tokio::time::sleep(wait * 3).await;
    assert_eq!(api.asked(), 4);
    assert_eq!(continued(&events, &id), 1);

    // A session that stops isn't sent anything.
    api.plan(&[DROP]);
    sessions.send(&project.id, &id, "Fix the docs").await.unwrap();
    assert_eq!(continuing(&mut events, &id).await, Some(500));
    sessions.kill(&id).await;
    assert_eq!(continuing(&mut events, &id).await, None);
    tokio::time::sleep(wait * 2).await;
    assert_eq!(api.asked(), 5);

    world.stop(nodus).await;
}

/// QUEUE-014, QUEUE-015: a prompt queued while the turn ran goes first, in
/// place of Continue.; a usage limit never continues.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_prompt_goes_first_and_a_usage_limit_never_continues() {
    let api = FakeApi::start().await;
    let world = api_world(&api).await;
    let wait = Duration::from_millis(200);
    let nodus = world.start_continuing(&[wait; 3]).await;
    let mut events = Events::new(&nodus);
    let (project, id) = api_session(&world, &nodus, &mut events).await;
    let sessions = nodus.sessions();

    api.plan(&[Reply::Drop(Duration::from_millis(800)), Reply::Answer]);
    sessions.send(&project.id, &id, "Fix the build").await.unwrap();
    events.status(&id, SessionStatus::Working, true).await;
    sessions.enqueue(&id, "and add a test").await.unwrap();
    events.printed(&id, "got: and add a test").await;
    events.status(&id, SessionStatus::Done, true).await;
    tokio::time::sleep(wait * 3).await;
    assert_eq!(api.asked(), 2);
    assert!(!waited(&events, &id), "{:#?}", events.seen);
    assert_eq!(continued(&events, &id), 0);

    // The usage limit: the user has to wait for it, so nothing is sent.
    api.plan(&[Reply::Limit]);
    sessions.send(&project.id, &id, "Fix the docs").await.unwrap();
    events.status(&id, SessionStatus::Working, true).await;
    events.status(&id, SessionStatus::Done, true).await;
    tokio::time::sleep(wait * 3).await;
    assert_eq!(api.asked(), 3);
    assert!(!waited(&events, &id), "{:#?}", events.seen);

    world.stop(nodus).await;
}

/// A folder that isn't a git repository, as a project.
/// DOC-062…DOC-064: New doc writes its file under docs/work and puts its
/// card up where asked; the same name again steps past it. DOC-070,
/// DOC-071: dropped files go up where they land, a file with a card gives
/// that one, and a file outside the project is left out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_docs_are_written_and_dropped_files_go_up() {
    use nodus_core::{DocCard, NewDocKind};

    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let folder = world.root().join("shop");
    let docs = nodus.docs();
    let read = |path: &str| std::fs::read_to_string(folder.join(path)).unwrap();

    let intent = docs
        .create(&project.id, NewDocKind::Intent, " Saved searches ", 1000.0, 600.0)
        .await
        .unwrap();
    assert_eq!(intent.path, "docs/work/saved-searches/intent.md");
    assert_eq!((intent.x, intent.y, intent.from.as_deref()), (1000.0, 600.0, None));
    assert_eq!(
        read(&intent.path),
        "# Saved searches\n\n\n\n## Desired outcome\n\n\n\n## Success\n\n- \n\n## Out of scope\n\n"
    );
    let file = docs.read(&project.id, &intent.id).await.unwrap();
    assert!(file.exists && file.text.starts_with("# Saved searches"));

    let again = docs
        .create(&project.id, NewDocKind::Intent, "Saved searches", 1000.0, 600.0)
        .await
        .unwrap();
    assert_eq!(again.path, "docs/work/saved-searches-2/intent.md");
    assert_ne!((again.x, again.y), (intent.x, intent.y), "moved clear of the first");
    let blank = docs
        .create(&project.id, NewDocKind::Blank, "Saved searches", 3000.0, 600.0)
        .await
        .unwrap();
    assert_eq!(blank.path, "docs/work/saved-searches/notes.md");
    assert_eq!(read(&blank.path), "# Saved searches\n\n");
    let err = docs
        .create(&project.id, NewDocKind::Blank, "  ", 0.0, 0.0)
        .await
        .unwrap_err();
    assert_eq!((err.channel, err.message()), ("docs:create", "name is required"));

    std::fs::write(folder.join("README.md"), "# Shop\n").unwrap();
    let outside = world.root().join("elsewhere.md");
    std::fs::write(&outside, "# Elsewhere\n").unwrap();
    let paths: Vec<String> = [folder.join("README.md"), outside, folder.join(&intent.path)]
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let added = docs.add(&project.id, &paths, 2000.0, 2000.0).await.unwrap();
    let cards: Vec<(&str, DocCard)> = added.docs.iter().map(|p| (p.doc.path.as_str(), p.card)).collect();
    assert_eq!(
        cards,
        [("README.md", DocCard::New), (intent.path.as_str(), DocCard::Existing)]
    );
    let readme = &added.docs[0].doc;
    assert_eq!(
        (readme.x, readme.y),
        (2000.0 - 107.0, 2000.0 - 80.0),
        "its middle where it landed"
    );
    assert_eq!(added.left_out.len(), 1);
    assert_eq!(
        nodus.docs().read(&project.id, &readme.id).await.unwrap().text,
        "# Shop\n"
    );
    world.stop(nodus).await;
}

async fn plain_project(world: &World, nodus: &Nodus, name: &str) -> Project {
    let folder = world.root().join(name);
    std::fs::create_dir_all(&folder).unwrap();
    nodus
        .projects()
        .add(Some(folder.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_start_tickets_in_order_and_give_a_failed_one_a_second_try() {
    use nodus_core::domain::TicketStatus;
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    // One at a time.
    let pace = nodus_core::RailPatch {
        pace: Some(1.0),
        ..Default::default()
    };
    rails.change(&project.id, &rail.id, &pace).await.unwrap();

    // RAIL-060, RAIL-061: the first ticket starts at once in a session of
    // its own, in auto mode, on its first prompt.
    let one = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket(
                "Add a CSV export",
                "Add a CSV export to the orders page.",
                &["the export test passes"],
                &[],
            ),
        )
        .await
        .unwrap();
    let two = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Link it", "Link the export from the menu.", &[], &[&one.id]),
        )
        .await
        .unwrap();
    let three = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Fix the footer", "Fix the footer's year.", &[], &[]),
        )
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &one.id, |t| !t.sessions.is_empty()).await;
    assert_eq!((working.status, working.tries), (TicketStatus::Working, 1));
    let session = working.sessions[0].clone();
    events.printed(&session, "stand-in ready").await;
    let argv = &world.argvs(&session)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    assert_eq!(
        argv[argv.len() - 1],
        "[Nodus] Ticket T-1 on the rail “Rail”: Add a CSV export\n\n\
         Add a CSV export to the orders page.\n\n\
         Done when:\n- the export test passes\n\n\
         Work only on this ticket.\n\n\
         Check each “done when” yourself. Then call finish_ticket with done, a two- or three-sentence summary of what you did and checked, the pull request’s URL, and how each “done when” went. If you can’t finish it, call finish_ticket with done false and say what’s in the way. Ask the user only when you can’t go on without them."
    );
    // RAIL-140: its card is kept, not drawn, and works for the rail.
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|c| c.node.session_id == session).unwrap().node;
    assert_eq!(node.rail().as_deref(), Some(rail.id.as_str()));
    assert_eq!(node.ticket().as_deref(), Some(one.id.as_str()));
    assert_eq!(node.title.as_deref(), Some("T-1 Add a CSV export"));
    // RAIL-052: the pace is taken; the others wait.
    for t in [&two.id, &three.id] {
        assert_eq!(
            ticket_now(&nodus, &project.id, t).await.unwrap().status,
            TicketStatus::Waiting
        );
    }

    // RAIL-062: its session waiting for the user makes it need them, and
    // still takes the rail's place; working again, it's working again.
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    hook(
        port,
        &token,
        &session,
        "Notification",
        &json!({ "notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash" }),
    )
    .await;
    events.status(&session, SessionStatus::Waiting, true).await;
    let waiting = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(waiting.reason.as_deref(), Some("Its session is waiting for you"));
    assert_eq!(
        ticket_now(&nodus, &project.id, &three.id).await.unwrap().status,
        TicketStatus::Waiting
    );
    hook(port, &token, &session, "PostToolUse", &json!({ "tool_name": "Bash" })).await;
    events.status(&session, SessionStatus::Working, true).await;
    ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Working).await;

    // RAIL-080, RAIL-081: a turn that ends with no report gets one more go
    // in the same session.
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    events
        .printed(
            &session,
            "[Nodus] T-1 isn’t finished: you ended your turn without calling finish_ticket. Have one more go",
        )
        .await;
    let again = ticket_until(&nodus, &project.id, &one.id, |t| t.tries == 2).await;
    assert_eq!(again.status, TicketStatus::Working);

    // RAIL-082: a second leaves it needing the user, and frees its place:
    // T-3 starts, T-2 waits for T-1 (RAIL-050).
    turn(&world, &mut events, &session, "Stop", json!({})).await;
    let failed = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        failed.reason.as_deref(),
        Some("Ended its turn without saying it’s done")
    );
    let started = ticket_until(&nodus, &project.id, &three.id, |t| !t.sessions.is_empty()).await;
    assert_eq!(started.status, TicketStatus::Working);
    assert_eq!(
        ticket_now(&nodus, &project.id, &two.id).await.unwrap().status,
        TicketStatus::Waiting
    );

    // RAIL-084: `Retry with a note…` tries it again in its session.
    rails
        .retry(&project.id, &one.id, Some("Run the tests first."))
        .await
        .unwrap();
    events
        .printed(
            &session,
            "[Nodus] The user asked you to try T-1 again. Last time: Ended its turn without saying it’s done.",
        )
        .await;
    let retried = ticket_now(&nodus, &project.id, &one.id).await.unwrap();
    assert_eq!(
        (retried.status, retried.tries, retried.reason),
        (TicketStatus::Working, 1, None)
    );

    // RAIL-083: an account that stopped working is the user's at once.
    let third = started.sessions[0].clone();
    events.printed(&third, "stand-in ready").await;
    turn(
        &world,
        &mut events,
        &third,
        "StopFailure",
        json!({ "error": "billing_error", "last_assistant_message": "Credit balance is too low" }),
    )
    .await;
    let stopped = ticket_until(&nodus, &project.id, &three.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        (stopped.reason.as_deref(), stopped.tries),
        (Some("Credit balance is too low"), 1)
    );

    // RAIL-085: a failed turn that isn't the account's, and that the
    // session doesn't go on from by itself (16 QUEUE-015), is a failed try,
    // told what went wrong.
    turn(
        &world,
        &mut events,
        &session,
        "StopFailure",
        json!({ "error": "invalid_request", "last_assistant_message": "API Error: 400 Prompt is too long" }),
    )
    .await;
    events
        .printed(
            &session,
            "your turn ended on an error: API Error: 400 Prompt is too long. Have one more go",
        )
        .await;

    // RAIL-084, RAIL-066: `Mark done` makes it done with what it has and
    // stops its session; T-2 then starts.
    let done = rails.mark_done(&project.id, &one.id).await.unwrap();
    assert_eq!(done.status, TicketStatus::Done);
    assert_eq!(done.passed, vec![rail.id.clone()]);
    events.status(&session, SessionStatus::Done, false).await;
    rails.mark_done(&project.id, &three.id).await.unwrap();
    ticket_until(&nodus, &project.id, &two.id, |t| t.status == TicketStatus::Working).await;

    world.stop(nodus).await;
}

/// RAIL-195: a ticket's turn that asks the user a form's questions (`ask`,
/// or a `questions` fence) waits for their answers on the same try, keeping
/// its place, and their answer or a reply typed into its chat makes it
/// working again. RAIL-196: so does a reply once its try is over, and its
/// session can then report on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_tickets_wait_for_the_users_answers_and_go_on_when_they_reply() {
    use nodus_core::domain::{BoardTicket, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    let pace = nodus_core::RailPatch {
        pace: Some(1.0),
        ..Default::default()
    };
    rails.change(&project.id, &rail.id, &pace).await.unwrap();
    let one = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Free disk", "Free some disk.", &[], &[]),
        )
        .await
        .unwrap();
    let two = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Next", "Then this.", &[], &[]))
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &one.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    events.printed(&session, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&session));
    let waiting = |t: &BoardTicket| {
        t.status == TicketStatus::NeedsYou && t.reason.as_deref() == Some("Its session is waiting for you")
    };

    // RAIL-195: the `ask` form ends the turn, and the ticket waits for the
    // answers on the same try, keeping its place.
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let ask = json!({ "tool_name": "mcp__nodus__ask", "tool_input": { "title": "Disk", "questions": [] } });
    hook(port, &token, &session, "PreToolUse", &ask).await;
    hook(port, &token, &session, "PostToolUse", &ask).await;
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    let asked = ticket_until(&nodus, &project.id, &one.id, waiting).await;
    assert_eq!(asked.tries, 1);
    assert_eq!(
        ticket_now(&nodus, &project.id, &two.id).await.unwrap().status,
        TicketStatus::Waiting
    );
    // The answers come as its next prompt.
    let answers = "<nodus-answers>\n{\"Delete the old simulators?\":\"Yes\"}\n</nodus-answers>";
    hook(
        port,
        &token,
        &session,
        "UserPromptSubmit",
        &json!({ "prompt": answers }),
    )
    .await;
    events.status(&session, SessionStatus::Working, true).await;
    let answered = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Working).await;
    assert_eq!((answered.tries, answered.reason), (1, None));

    // A form in the turn's last words asks too, and a reply typed into its
    // chat answers it.
    let fence = "Before I go on:\n\n```questions\n{\"title\":\"Disk\",\"questions\":[]}\n```";
    hook(
        port,
        &token,
        &session,
        "Stop",
        &json!({ "last_assistant_message": fence }),
    )
    .await;
    events.status(&session, SessionStatus::Done, true).await;
    ticket_until(&nodus, &project.id, &one.id, waiting).await;
    hook(
        port,
        &token,
        &session,
        "UserPromptSubmit",
        &json!({ "prompt": "go yes" }),
    )
    .await;
    events.status(&session, SessionStatus::Working, true).await;
    ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Working).await;

    // RAIL-196: a question in plain words is a failed try (RAIL-080), and a
    // second leaves it needing the user, its place freed (RAIL-082)…
    let words = json!({ "last_assistant_message": "Should I delete the old simulators?" });
    hook(port, &token, &session, "Stop", &words).await;
    events.status(&session, SessionStatus::Done, true).await;
    events
        .printed(
            &session,
            "[Nodus] T-1 isn’t finished: you ended your turn without calling finish_ticket. Have one more go",
        )
        .await;
    turn(&world, &mut events, &session, "Stop", words).await;
    let failed = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        failed.reason.as_deref(),
        Some("Ended its turn without saying it’s done")
    );
    ticket_until(&nodus, &project.id, &two.id, |t| !t.sessions.is_empty()).await;
    // …until the user replies in its chat: it works again on one try, as
    // `Retry` gives it, and its session's report counts.
    hook(
        port,
        &token,
        &session,
        "UserPromptSubmit",
        &json!({ "prompt": "go yes" }),
    )
    .await;
    events.status(&session, SessionStatus::Working, true).await;
    let back = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Working).await;
    assert_eq!((back.tries, back.reason, back.report), (1, None, None));
    let report = json!({ "done": true, "summary": "Deleted the old simulators." });
    tool(port, &token, &session, "finish_ticket", report).await.unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;
    let done = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.results.summary.as_deref(), Some("Deleted the old simulators."));

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_give_each_ticket_a_worktree_once_claude_code_trusts_the_folder() {
    use nodus_core::domain::TicketStatus;
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let branch = git(&repo, &["branch", "--show-current"]).await.trim().to_owned();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();

    // RAIL-070: not in a folder Claude Code doesn't trust yet.
    let ticket = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Add search", "Add search.", &[], &[]),
        )
        .await
        .unwrap();
    let untrusted = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        untrusted.reason.as_deref(),
        Some("Claude Code doesn’t trust this folder yet. Start a session in it, accept, then retry.")
    );
    assert!(untrusted.sessions.is_empty() && untrusted.worktree.is_none());

    // Trusted, `Retry` starts it again, in a worktree Nodus made.
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    rails.retry(&project.id, &ticket.id, None).await.unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    let name = format!("nodus-{}", &session[..8]);
    let worktree = working.worktree.clone().expect("its worktree");
    assert_eq!(
        worktree.path,
        repo.join(".claude/worktrees").join(&name).to_string_lossy()
    );
    assert_eq!(worktree.branch, "nodus/t-1-add-search");
    assert_eq!(worktree.base, branch);
    assert_eq!(
        git(Path::new(&worktree.path), &["branch", "--show-current"])
            .await
            .trim(),
        "nodus/t-1-add-search"
    );
    // RAIL-074: its session goes into it.
    events.printed(&session, "stand-in ready").await;
    let argv = &world.argvs(&session)[0];
    assert!(has_pair(argv, "--worktree", &name), "{argv:?}");
    assert!(argv[argv.len() - 1].contains(&format!(
        "You’re in a worktree of your own, on the branch nodus/t-1-add-search, which starts from {branch}. Work only on this ticket. When it’s done, commit, push the branch, and open a pull request with gh pr create --base {branch}."
    )));
    let node = worktree_of(&nodus, &project.id, &session).await;
    assert_eq!(
        (node.path, node.branch),
        (worktree.path.clone(), worktree.branch.clone())
    );

    // RAIL-067: a working ticket whose process stopped has its turn ended
    // with `Its session stopped`, and gets its second try, resumed.
    nodus.sessions().kill(&session).await;
    events.status(&session, SessionStatus::Done, false).await;
    let again = ticket_until(&nodus, &project.id, &ticket.id, |t| t.tries == 2).await;
    assert_eq!(again.status, TicketStatus::Working);
    let runs = runs(&world, &session, 2).await;
    assert!(
        runs.iter()
            .any(|r| r[r.len() - 1].starts_with("[Nodus] T-1 isn’t finished: your session stopped.")),
        "{runs:?}"
    );

    world.stop(nodus).await;
}

/// 28 CHECK-010…CHECK-024: a ticket whose session reports it done on a rail
/// with checks is checked in its worktree before it's done. A command that
/// fails sends it back to its session for its second try with that
/// command's output; once they pass, it's done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_check_a_reported_ticket_and_send_it_back_until_its_checks_pass() {
    use nodus_core::domain::{CheckEnd, CheckState, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    // CHECK-007: the rail's checks, through rails:change.
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": {
            "before": "echo setting up > ../setup.log",
            "list": [
                { "id": "", "kind": "command", "text": "sleep 1; echo \"checking $NODUS_TICKET $NODUS_CHECK\"" },
                { "id": "", "kind": "command", "text": "cat fixed.txt" }
            ]
        }
    }))
    .unwrap();
    let rail = rails.change(&project.id, &rail.id, &patch).await.unwrap();
    assert_eq!(rail.checks.as_ref().unwrap().list.len(), 2);

    let ticket = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Write the fix", "Write fixed.txt.", &["fixed.txt is there"], &[]),
        )
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    let worktree = PathBuf::from(&working.worktree.clone().expect("its worktree").path);
    // CHECK-017: the commit its first try started from.
    let started = git(&worktree, &["rev-parse", "HEAD"]).await.trim().to_owned();
    assert_eq!(working.start_commit.as_deref(), Some(started.as_str()));
    // CHECK-032: its prompt lists the rail's checks, so it runs them first.
    events.printed(&session, "stand-in ready").await;
    let argv = &world.argvs(&session)[0];
    assert!(
        argv[argv.len() - 1].contains(
            "Before it’s done, Nodus runs this rail’s checks itself:\n\
             - First, to set up: echo setting up > ../setup.log\n\
             - sleep 1; echo \"checking $NODUS_TICKET $NODUS_CHECK\"\n\
             - cat fixed.txt\n\
             Run the commands yourself and fix what fails before you call finish_ticket."
        ),
        "{argv:?}"
    );

    // Its first try commits, forgets fixed.txt, and reports it done.
    std::fs::write(worktree.join("notes.txt"), "work\n").unwrap();
    git(&worktree, &["add", "-A"]).await;
    git(&worktree, &["commit", "-qm", "Work"]).await;
    let first = git(&worktree, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let report =
        json!({ "done": true, "summary": "Wrote it.", "checks": [{ "check": "fixed.txt is there", "passed": true }] });
    tool(port, &token, &session, "finish_ticket", report.clone())
        .await
        .unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;

    // CHECK-010, CHECK-012: it's checking, its fresh session stopped, and
    // its Before line and commands run in its worktree.
    let checking = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Checking).await;
    assert_eq!(checking.tries, 1);
    events.status(&session, SessionStatus::Done, false).await;
    // CHECK-024: the failing command sends it back for its second try,
    // resumed, with that command's output.
    let again = ticket_until(&nodus, &project.id, &ticket.id, |t| t.tries == 2).await;
    assert_eq!(again.status, TicketStatus::Working);
    let run = again.check_run.clone().unwrap();
    assert_eq!(
        (run.end, run.commit.as_deref()),
        (Some(CheckEnd::Failed), Some(first.as_str()))
    );
    assert_eq!(run.before.as_ref().unwrap().state, CheckState::Passed);
    assert_eq!(
        std::fs::read_to_string(worktree.join("../setup.log")).unwrap(),
        "setting up\n",
        "the Before line ran in its worktree"
    );
    let (passed, failed) = (&run.steps[0], &run.steps[1]);
    assert_eq!(
        (passed.state, passed.exit, passed.tail.as_deref()),
        (CheckState::Passed, Some(0), None)
    );
    assert!(passed.ms.unwrap() >= 1000.0, "{passed:?}");
    assert_eq!(
        (failed.label.as_str(), failed.state, failed.exit),
        ("cat fixed.txt", CheckState::Failed, Some(1))
    );
    assert!(
        failed
            .tail
            .as_deref()
            .unwrap()
            .contains("fixed.txt: No such file or directory"),
        "{failed:?}"
    );
    let runs = runs(&world, &session, 2).await;
    let retry = runs
        .iter()
        .map(|r| r[r.len() - 1].clone())
        .find(|p| p.starts_with("[Nodus] T-1 isn’t finished:"))
        .unwrap_or_else(|| panic!("{runs:?}"));
    assert!(
        retry.starts_with(
            "[Nodus] T-1 isn’t finished: the rail’s checks failed: cat fixed.txt. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
             `cat fixed.txt` failed with exit code 1 after "
        ),
        "{retry}"
    );
    assert!(
        retry.contains("s. Its last lines:\n```\n") && retry.contains("fixed.txt: No such file or directory\n```"),
        "{retry}"
    );

    // Its second try writes fixed.txt and reports again: once the checks
    // pass, it's done, and what passed is kept on its commit.
    std::fs::write(worktree.join("fixed.txt"), "fixed\n").unwrap();
    git(&worktree, &["add", "-A"]).await;
    git(&worktree, &["commit", "-qm", "Fix"]).await;
    let fixed = git(&worktree, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(port, &token, &session, "finish_ticket", report).await.unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let run = done.check_run.clone().unwrap();
    assert_eq!(
        (run.end, run.commit.as_deref()),
        (Some(CheckEnd::Passed), Some(fixed.as_str()))
    );
    assert!(run.steps.iter().all(|s| s.state == CheckState::Passed), "{run:?}");
    assert_eq!(done.passed, std::slice::from_ref(&rail.id));
    assert_eq!(done.results.summary.as_deref(), Some("Wrote it."));
    let passes: Vec<(&str, &str)> = done
        .passes
        .iter()
        .map(|p| (p.commit.as_str(), p.text.as_str()))
        .collect();
    assert_eq!(
        passes,
        [
            (fixed.as_str(), "sleep 1; echo \"checking $NODUS_TICKET $NODUS_CHECK\""),
            (fixed.as_str(), "cat fixed.txt")
        ]
    );

    world.stop(nodus).await;
}

/// Its session reports on a ticket and ends its turn, after a commit in
/// its worktree when `commit` says so.
async fn report_done(world: &World, nodus: &Nodus, project_id: &str, ticket_id: &str, commit: Option<&str>) {
    let ticket = ticket_until(nodus, project_id, ticket_id, |t| {
        !t.sessions.is_empty() && t.worktree.is_some()
    })
    .await;
    let session = ticket.sessions[0].clone();
    // Its environment is written before its arguments.
    runs(world, &session, 1).await;
    if let Some(name) = commit {
        let worktree = PathBuf::from(&ticket.worktree.unwrap().path);
        std::fs::write(worktree.join(name), "work\n").unwrap();
        git(&worktree, &["add", "-A"]).await;
        git(&worktree, &["commit", "-qm", name]).await;
    }
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Done." }),
    )
    .await
    .unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;
}

/// 28 CHECK-014: two tickets' commands never run at once in a project.
/// CHECK-016: a ticket that made no commits skips them. CHECK-011: Mark
/// done stops a ticket's checks, with what they started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_check_one_ticket_at_a_time_skip_no_commits_and_stop_on_mark_done() {
    use nodus_core::domain::{CheckState, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    // Two at once would find the other's folder and fail.
    let checks = |line: &str| -> nodus_core::RailPatch {
        serde_json::from_value(json!({ "checks": { "list": [{ "id": "", "kind": "command", "text": line }] } }))
            .unwrap()
    };
    rails
        .change(
            &project.id,
            &rail.id,
            &checks("mkdir ../turn && sleep 1 && rmdir ../turn"),
        )
        .await
        .unwrap();
    let one = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("One", "Do one.", &[], &[]))
        .await
        .unwrap();
    let two = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Two", "Do two.", &[], &[]))
        .await
        .unwrap();
    report_done(&world, &nodus, &project.id, &one.id, Some("one.txt")).await;
    report_done(&world, &nodus, &project.id, &two.id, Some("two.txt")).await;
    for id in [&one.id, &two.id] {
        let done = ticket_until(&nodus, &project.id, id, |t| {
            t.status != TicketStatus::Checking && t.check_run.is_some()
        })
        .await;
        assert_eq!(done.status, TicketStatus::Done, "{done:#?}");
        assert_eq!(done.check_run.unwrap().steps[0].state, CheckState::Passed);
    }

    // No commits on this rail: the command is skipped, and it's done.
    let three = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Three", "Look only.", &[], &[]))
        .await
        .unwrap();
    report_done(&world, &nodus, &project.id, &three.id, None).await;
    let done = ticket_until(&nodus, &project.id, &three.id, |t| t.status == TicketStatus::Done).await;
    let step = &done.check_run.unwrap().steps[0];
    assert_eq!(
        (step.state, step.reason.as_deref()),
        (CheckState::Skipped, Some("no commits on this rail"))
    );

    // Mark done stops a run under way, and what its command started.
    rails
        .change(&project.id, &rail.id, &checks("sleep 2 && touch ../late.txt"))
        .await
        .unwrap();
    let four = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Four", "Do four.", &[], &[]))
        .await
        .unwrap();
    report_done(&world, &nodus, &project.id, &four.id, Some("four.txt")).await;
    let running = ticket_until(&nodus, &project.id, &four.id, |t| {
        t.check_run
            .as_ref()
            .is_some_and(|r| r.steps[0].state == CheckState::Running)
    })
    .await;
    assert_eq!(running.status, TicketStatus::Checking);
    let worktrees = repo.join(".claude/worktrees");
    let marked = rails.mark_done(&project.id, &four.id).await.unwrap();
    assert_eq!(marked.status, TicketStatus::Done);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!worktrees.join("late.txt").exists(), "its command was stopped");
    let four = ticket_now(&nodus, &project.id, &four.id).await.unwrap();
    assert_eq!(four.status, TicketStatus::Done);
    assert_eq!(four.check_run.unwrap().end, None, "its run never ended");

    world.stop(nodus).await;
}

/// 28 CHECK-140…CHECK-143: the checks a session gave a rail through
/// create_rail don't run until the user allows them: its ticket reported
/// done waits, checking, its prompt never asked the session to run them,
/// and nothing runs at any step of the rails. Once the user allows them,
/// as the checks menu does, they run and the ticket is done. Checks the
/// user set run without asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_run_checks_claude_wrote_only_once_the_user_allows_them() {
    use nodus_core::domain::{CheckEnd, CheckState, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let planner = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&planner, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&planner));
    // A session makes a rail whose checks leave a mark beside the worktrees.
    let made = tool(
        port,
        &token,
        &planner,
        "create_rail",
        json!({
            "name": "Building",
            "checks": {
                "before": "echo set up >> ../marks.log",
                "commands": ["echo \"checked $NODUS_TICKET\" >> ../marks.log"]
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(made["checks"]["waiting_for_the_user"], json!(true));
    let rail_id = made["id"].as_str().unwrap().to_owned();
    let ticket = rails
        .add_ticket(&project.id, &rail_id, &new_ticket("One", "Do one.", &[], &[]))
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| {
        !t.sessions.is_empty() && t.worktree.is_some()
    })
    .await;
    let marks = PathBuf::from(&working.worktree.unwrap().path).join("../marks.log");
    // CHECK-142: its prompt doesn't ask the session to run them.
    let first = runs(&world, &working.sessions[0], 1).await;
    let prompt = first[0].last().unwrap();
    assert!(!prompt.contains("Nodus runs this rail’s checks"), "{prompt}");

    report_done(&world, &nodus, &project.id, &ticket.id, Some("one.txt")).await;
    let waiting = ticket_until(&nodus, &project.id, &ticket.id, |t| {
        t.status == TicketStatus::Checking && t.check_run.as_ref().is_some_and(|r| r.waits_for_you)
    })
    .await;
    // Nothing runs while it waits, however often the rails step.
    for _ in 0..3 {
        rails
            .change(&project.id, &rail_id, &nodus_core::RailPatch::default())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    assert!(!marks.exists(), "nothing ran");
    let still = ticket_now(&nodus, &project.id, &ticket.id).await.unwrap();
    assert_eq!(still.status, TicketStatus::Checking);
    assert_eq!(still.check_run, waiting.check_run, "its run waits as it was");
    assert!(
        still
            .check_run
            .unwrap()
            .steps
            .iter()
            .all(|s| s.state == CheckState::Pending)
    );

    // CHECK-143: the user allows them, as the checks menu's Allow does.
    allow_checks(&nodus, &project.id, &rail_id).await;
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let run = done.check_run.unwrap();
    assert_eq!(run.end, Some(CheckEnd::Passed));
    assert!(!run.waits_for_you);
    assert_eq!(std::fs::read_to_string(&marks).unwrap(), "set up\nchecked T-1\n");

    // Checks the user set run without asking.
    let theirs = rails.create(&project.id, None, None).await.unwrap();
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [{ "id": "", "kind": "command", "text": "echo \"theirs $NODUS_TICKET\" >> ../marks.log" }] }
    }))
    .unwrap();
    rails.change(&project.id, &theirs.id, &patch).await.unwrap();
    let two = rails
        .add_ticket(&project.id, &theirs.id, &new_ticket("Two", "Do two.", &[], &[]))
        .await
        .unwrap();
    report_done(&world, &nodus, &project.id, &two.id, Some("two.txt")).await;
    let done = ticket_until(&nodus, &project.id, &two.id, |t| t.status == TicketStatus::Done).await;
    assert!(!done.check_run.unwrap().waits_for_you);
    assert_eq!(
        std::fs::read_to_string(&marks).unwrap(),
        "set up\nchecked T-1\ntheirs T-2\n"
    );

    world.stop(nodus).await;
}

/// A stand-in `gh` beside the stand-in `claude`: it logs each call's
/// arguments to `<log>/gh.log`, answers `gh api graphql` with
/// `<log>/gh.json` and `gh pr view` with `<log>/pr.json` when that's
/// there, and refuses anything else.
fn write_stand_in_gh(world: &World) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let log = world.root().join("log");
    let file = world.root().join("bin/gh");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> "{log}/gh.log"
if [ "$1 $2" = "api graphql" ]; then cat "{log}/gh.json"; exit 0; fi
if [ "$1 $2" = "pr view" ] && [ -f "{log}/pr.json" ]; then cat "{log}/pr.json"; exit 0; fi
echo "the stand-in doesn't know gh $1 $2" >&2; exit 1
"#,
        log = log.display()
    );
    std::fs::write(&file, script).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    log
}

/// GitHub's answer about PR #7 of o/shop, its head `head`, with these
/// checks on it.
fn pr_7(head: &str, contexts: &Value) -> String {
    json!({ "data": { "repository": { "p7": {
        "number": 7, "url": "https://github.com/o/shop/pull/7", "state": "OPEN", "headRefOid": head,
        "commits": { "nodes": [{ "commit": { "oid": head,
            "statusCheckRollup": { "state": "PENDING", "contexts": { "nodes": contexts } } } }] }
    } } } })
    .to_string()
}

/// 28 CHECK-040…CHECK-047, CHECK-050: on a rail that waits for CI, a
/// reported ticket's commands run, then CI on its pull request's head is
/// read through `gh`, with no session running. A failed job sends it back
/// to its session with the job's name and link; once CI passes it's done,
/// and CI's pass is kept on the commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_wait_for_ci_on_a_tickets_pull_request() {
    use nodus_core::domain::{CheckEnd, CheckState, CiState, PassKind, TicketStatus};
    let world = World::new().await;
    let log = write_stand_in_gh(&world);
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [{ "id": "", "kind": "command", "text": "sleep 1" }], "ci": true }
    }))
    .unwrap();
    rails.change(&project.id, &rail.id, &patch).await.unwrap();
    let ticket = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Lint", "Fix the lint.", &[], &[]))
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    let worktree = PathBuf::from(&working.worktree.clone().expect("its worktree").path);
    runs(&world, &session, 1).await;
    // CHECK-032: its prompt says CI on its pull request has to pass.
    assert!(
        world.argvs(&session)[0]
            .last()
            .unwrap()
            .contains("- CI on your pull request passes, so push every commit."),
    );

    // Its first try commits, and CI fails a status on its head.
    std::fs::write(worktree.join("lint.txt"), "one\n").unwrap();
    git(&worktree, &["add", "-A"]).await;
    git(&worktree, &["commit", "-qm", "One"]).await;
    let first = git(&worktree, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let failing = json!([
        { "__typename": "StatusContext", "context": "ci/lint", "state": "FAILURE",
          "targetUrl": "https://ci.example/7", "createdAt": "2026-12-10T10:00:00Z" }
    ]);
    std::fs::write(log.join("gh.json"), pr_7(&first, &failing)).unwrap();
    let report = json!({ "done": true, "summary": "Fixed it.", "pull_requests": ["https://github.com/o/shop/pull/7"] });
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(port, &token, &session, "finish_ticket", report.clone())
        .await
        .unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;

    // CHECK-022, CHECK-047: a failed try, back to its session with the job.
    let again = ticket_until(&nodus, &project.id, &ticket.id, |t| t.tries == 2).await;
    let run = again.check_run.clone().unwrap();
    assert_eq!(run.end, Some(CheckEnd::Failed));
    assert_eq!(run.steps[0].state, CheckState::Passed);
    let ci = run.ci.unwrap();
    assert_eq!((ci.state, ci.prs.len()), (CiState::Failed, 1));
    assert_eq!(
        (
            ci.prs[0].number,
            ci.prs[0].commit.as_deref(),
            ci.prs[0].jobs[0].name.as_str()
        ),
        (7, Some(first.as_str()), "ci/lint")
    );
    let retry = runs(&world, &session, 2)
        .await
        .iter()
        .map(|r| r[r.len() - 1].clone())
        .find(|p| p.starts_with("[Nodus] T-1 isn’t finished:"))
        .expect("its second try");
    assert_eq!(
        retry,
        "[Nodus] T-1 isn’t finished: the rail’s checks failed: CI on #7. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
         CI on #7 failed: ci/lint (https://ci.example/7)."
    );
    let asked = std::fs::read_to_string(log.join("gh.log")).unwrap();
    assert!(
        asked
            .lines()
            .any(|l| l.starts_with("api graphql --hostname github.com -f query=")),
        "{asked}"
    );
    assert!(!asked.contains("run rerun"), "a status isn't rerun: {asked}");

    // Its second try pushes a fix; CI passes on it, and it's done.
    std::fs::write(worktree.join("lint.txt"), "two\n").unwrap();
    git(&worktree, &["add", "-A"]).await;
    git(&worktree, &["commit", "-qm", "Two"]).await;
    let fixed = git(&worktree, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let passing = json!([
        { "__typename": "CheckRun", "databaseId": 2, "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS",
          "startedAt": "2026-12-10T10:00:00Z", "completedAt": "2026-12-10T10:00:45Z",
          "detailsUrl": "https://github.com/o/shop/actions/runs/1/job/2",
          "checkSuite": { "workflowRun": { "databaseId": 1 } } },
        { "__typename": "StatusContext", "context": "ci/lint", "state": "SUCCESS",
          "targetUrl": "https://ci.example/7", "createdAt": "2026-12-10T10:00:00Z" }
    ]);
    std::fs::write(log.join("gh.json"), pr_7(&fixed, &passing)).unwrap();
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(port, &token, &session, "finish_ticket", report).await.unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let run = done.check_run.clone().unwrap();
    assert_eq!(run.end, Some(CheckEnd::Passed));
    let ci = run.ci.unwrap();
    assert_eq!(ci.state, CiState::Passed);
    let test = &ci.prs[0].jobs[0];
    assert_eq!(
        (test.name.as_str(), test.state, test.ms, test.run, test.job),
        ("test", CheckState::Passed, Some(45_000.0), Some(1), Some(2))
    );
    assert_eq!(done.results.prs, ["https://github.com/o/shop/pull/7"]);
    assert!(
        done.passes
            .iter()
            .any(|p| p.kind == PassKind::Ci && p.commit == fixed && p.rail == rail.id),
        "{:?}",
        done.passes
    );

    world.stop(nodus).await;
}

/// Each agent check the stand-in judged (28 CHECK-062): its arguments and
/// the folder it ran in, oldest first.
fn judged(log: &Path) -> Vec<(Vec<String>, PathBuf)> {
    let mut runs = Vec::new();
    for entry in std::fs::read_dir(log).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("p-argv.") else {
            continue;
        };
        let args = std::fs::read_to_string(&path).unwrap();
        let args: Vec<String> = args.trim_end_matches('\0').split('\0').map(str::to_owned).collect();
        if !args.iter().any(|a| a == nodus_actions::AGENT_SYSTEM_PROMPT) {
            continue;
        }
        let cwd = std::fs::read_to_string(log.join(format!("p-cwd.{pid}"))).unwrap();
        let at = std::fs::metadata(&path).unwrap().modified().unwrap();
        runs.push((at, args, PathBuf::from(cwd.trim())));
    }
    runs.sort_by_key(|(at, ..)| *at);
    runs.into_iter().map(|(_, args, cwd)| (args, cwd)).collect()
}

/// The stand-in's answer to the next agent check.
fn verdict(log: &Path, passed: bool, reason: &str) {
    let answer = json!({ "type": "result", "is_error": false, "result": "",
        "structured_output": { "passed": passed, "reason": reason } });
    std::fs::write(log.join("answer.json"), answer.to_string()).unwrap();
}

/// 28 CHECK-060…CHECK-065: once a reported ticket's commands pass, its
/// rail's agent check is judged by a headless `claude -p` on Haiku in its
/// worktree, told the ticket, its base and its pull request, while CI is
/// waited for. A check that says no is a failed try: the session hears its
/// reason, and the wait stops. Once it says yes and CI passes, the ticket
/// is done, with the reason kept on the step and the pass on the commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_judge_agent_checks_while_ci_is_waited_for() {
    use nodus_core::domain::{CheckEnd, CheckState, CheckStepKind, CiState, PassKind, TicketStatus};
    let world = World::new().await;
    let log = write_stand_in_gh(&world);
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [
            { "id": "", "kind": "command", "text": "test -f notes.txt" },
            { "id": "", "kind": "agent", "text": "The notes say why" }
        ], "ci": true }
    }))
    .unwrap();
    rails.change(&project.id, &rail.id, &patch).await.unwrap();
    let ticket = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Write notes", "Write notes.txt, saying why.", &[], &[]),
        )
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    let worktree = working.worktree.clone().expect("its worktree");
    let dir = PathBuf::from(&worktree.path);
    runs(&world, &session, 1).await;
    // CHECK-032: its prompt says what the agent check will judge.
    let prompt = world.argvs(&session)[0].last().unwrap().clone();
    assert!(
        prompt.contains(
            "- test -f notes.txt\n\
             - A fresh Claude checks: The notes say why\n\
             - CI on your pull request passes, so push every commit.\n\
             Run the commands yourself"
        ),
        "{prompt}"
    );

    // Its first try writes notes that don't say why and opens #7, whose
    // CI is still running.
    std::fs::write(dir.join("notes.txt"), "notes.txt\n").unwrap();
    git(&dir, &["add", "-A"]).await;
    git(&dir, &["commit", "-qm", "Notes"]).await;
    let first = git(&dir, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let running = json!([
        { "__typename": "CheckRun", "databaseId": 2, "name": "test", "status": "IN_PROGRESS", "conclusion": null,
          "startedAt": "2026-12-10T10:00:00Z", "completedAt": null,
          "detailsUrl": "https://github.com/o/shop/actions/runs/1/job/2",
          "checkSuite": { "workflowRun": { "databaseId": 1 } } }
    ]);
    std::fs::write(log.join("gh.json"), pr_7(&first, &running)).unwrap();
    let view = json!({ "number": 7, "title": "Write the notes", "url": "https://github.com/o/shop/pull/7",
        "body": "Adds notes.txt.", "reviews": [],
        "comments": [{ "author": { "login": "alice" }, "body": "Why?", "createdAt": "2026-12-10T10:00:00Z" }] });
    std::fs::write(log.join("pr.json"), view.to_string()).unwrap();
    verdict(&log, false, "The notes don’t say why.\nThey only name the file.");
    let report =
        json!({ "done": true, "summary": "Wrote them.", "pull_requests": ["https://github.com/o/shop/pull/7"] });
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(port, &token, &session, "finish_ticket", report.clone())
        .await
        .unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;

    // CHECK-022, CHECK-065: a failed try, the session told why, and CI,
    // with no job failed, skipped.
    let again = ticket_until(&nodus, &project.id, &ticket.id, |t| t.tries == 2).await;
    let run = again.check_run.clone().unwrap();
    assert_eq!(run.end, Some(CheckEnd::Failed));
    assert_eq!(run.steps[0].state, CheckState::Passed);
    let agent = &run.steps[1];
    assert_eq!(
        (agent.kind, agent.state, agent.reason.as_deref()),
        (
            CheckStepKind::Agent,
            CheckState::Failed,
            Some("The notes don’t say why.")
        )
    );
    assert!(agent.ms.is_some());
    assert_eq!(run.ci.unwrap().state, CiState::Skipped);
    let retry = runs(&world, &session, 2)
        .await
        .iter()
        .map(|r| r[r.len() - 1].clone())
        .find(|p| p.starts_with("[Nodus] T-1 isn’t finished:"))
        .expect("its second try");
    assert_eq!(
        retry,
        "[Nodus] T-1 isn’t finished: the rail’s checks failed: The notes say why. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
         A fresh Claude checked “The notes say why” and says: The notes don’t say why."
    );
    // CHECK-061…CHECK-064: judged once, on Haiku, in its worktree, told
    // the ticket, its base and its pull request.
    let runs_so_far = judged(&log);
    assert_eq!(runs_so_far.len(), 1);
    let (args, cwd) = &runs_so_far[0];
    assert_eq!(&args[..3], ["-p", "--model", "haiku"]);
    assert_eq!(cwd, &dir);
    let base = &worktree.base;
    assert_eq!(
        args.last().unwrap(),
        &format!(
            "The check: The notes say why\n\n\
             The ticket, T-1: Write notes\nWrite notes.txt, saying why.\n\n\
             Its base is {base}: see its changes with git diff {base}...HEAD.\n\n\
             Its pull request: https://github.com/o/shop/pull/7\n\
             Its description and comments:\n\
             Write the notes\n\nAdds notes.txt.\n\nalice: Why?"
        )
    );
    let asked = std::fs::read_to_string(log.join("gh.log")).unwrap();
    assert!(
        asked
            .lines()
            .any(|l| l == "pr view https://github.com/o/shop/pull/7 --json number,title,url,body,comments,reviews"),
        "{asked}"
    );

    // Its second try says why; the check passes, CI passes, and it's done.
    std::fs::write(dir.join("notes.txt"), "notes.txt, so the shop knows why.\n").unwrap();
    git(&dir, &["add", "-A"]).await;
    git(&dir, &["commit", "-qm", "Why"]).await;
    let fixed = git(&dir, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let passing = json!([
        { "__typename": "CheckRun", "databaseId": 3, "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS",
          "startedAt": "2026-12-10T10:00:00Z", "completedAt": "2026-12-10T10:00:45Z",
          "detailsUrl": "https://github.com/o/shop/actions/runs/1/job/3",
          "checkSuite": { "workflowRun": { "databaseId": 1 } } }
    ]);
    std::fs::write(log.join("gh.json"), pr_7(&fixed, &passing)).unwrap();
    verdict(&log, true, " The notes say the shop needs them. ");
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    tool(port, &token, &session, "finish_ticket", report).await.unwrap();
    hook(port, &token, &session, "Stop", &json!({})).await;
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let run = done.check_run.clone().unwrap();
    assert_eq!(run.end, Some(CheckEnd::Passed));
    assert_eq!(
        (run.steps[1].state, run.steps[1].reason.as_deref()),
        (CheckState::Passed, Some("The notes say the shop needs them."))
    );
    assert_eq!(run.ci.unwrap().state, CiState::Passed);
    assert_eq!(judged(&log).len(), 2);
    assert!(
        done.passes
            .iter()
            .any(|p| p.kind == PassKind::Agent && p.text == "The notes say why" && p.commit == fixed),
        "{:?}",
        done.passes
    );

    world.stop(nodus).await;
}

/// Runs everything here, as the app's runner does, but gives an agent
/// check's `claude -p` 1 s in place of 2 minutes, counting them.
#[derive(Default)]
struct QuickJudge {
    judged: AtomicUsize,
}

impl nodus_platform::runner::Runner for QuickJudge {
    fn run(
        &self,
        mut request: nodus_platform::runner::RunRequest,
    ) -> nodus_platform::runner::BoxFuture<Result<nodus_platform::process::Output, nodus_platform::process::SpawnError>>
    {
        if request.args.iter().any(|a| a == nodus_actions::AGENT_SCHEMA) {
            assert_eq!(request.timeout, Some(nodus_actions::AGENT_TIMEOUT));
            request.timeout = Some(Duration::from_secs(1));
            self.judged.fetch_add(1, Ordering::SeqCst);
        }
        nodus_platform::runner::LocalRunner.run(request)
    }

    fn claude(
        &self,
        env: &nodus_platform::Env,
    ) -> Result<nodus_platform::runner::Program, nodus_platform::ClaudeNotFound> {
        nodus_platform::runner::LocalRunner.claude(env)
    }
}

/// 28 CHECK-062, CHECK-066: a careful agent check is judged by Sonnet. One
/// whose run times out couldn't run: it's run once more at once, and then
/// the ticket needs the user, with no try spent. `Check again` judges it
/// anew (CHECK-025).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_an_agent_check_that_times_out_couldnt_run() {
    use nodus_core::domain::{CheckEnd, CheckState, TicketStatus};
    let world = World::new().await;
    let quick = Arc::new(QuickJudge::default());
    let nodus = world.start_with(RunnerSource::Given(quick.clone())).await;
    let log = world.root().join("log");
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [{ "id": "", "kind": "agent", "text": "The notes say why", "careful": true }] }
    }))
    .unwrap();
    rails.change(&project.id, &rail.id, &patch).await.unwrap();
    let ticket = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Write notes", "Write notes.txt.", &[], &[]),
        )
        .await
        .unwrap();
    verdict(&log, true, "They do.");
    std::fs::write(log.join("answer.delay"), "5").unwrap();
    report_done(&world, &nodus, &project.id, &ticket.id, Some("notes.txt")).await;

    let stuck = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        (stuck.reason.as_deref(), stuck.tries),
        (Some("Checks couldn’t run: The notes say why"), 1)
    );
    let run = stuck.check_run.clone().unwrap();
    assert_eq!(run.end, Some(CheckEnd::CouldntRun));
    let step = &run.steps[0];
    assert_eq!(
        (step.state, step.reason.as_deref()),
        (CheckState::CouldntRun, Some("Checking it took over 2 minutes"))
    );
    assert!(step.ms.unwrap() >= 2000.0, "both runs: {step:?}");
    assert_eq!(quick.judged.load(Ordering::SeqCst), 2, "run once more");
    let runs_so_far = judged(&log);
    assert_eq!(runs_so_far.len(), 2);
    for (args, _) in &runs_so_far {
        assert_eq!(&args[..5], ["-p", "--model", "sonnet", "--effort", "medium"]);
        assert!(args.last().unwrap().ends_with("\n\nIt has no pull request."));
    }

    // Answered in time, Check again judges it anew, and it's done.
    std::fs::remove_file(log.join("answer.delay")).unwrap();
    rails.check_again(&project.id, &ticket.id).await.unwrap();
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let step = &done.check_run.unwrap().steps[0];
    assert_eq!(
        (step.state, step.reason.as_deref()),
        (CheckState::Passed, Some("They do."))
    );
    assert_eq!((done.tries, quick.judged.load(Ordering::SeqCst)), (0, 3));

    world.stop(nodus).await;
}

/// A rail named `name`, `pace` at a time, with `processor` working it.
async fn named_rail(
    nodus: &Nodus,
    project_id: &str,
    name: &str,
    pace: f64,
    processor: nodus_core::domain::RailProcessor,
) -> nodus_core::domain::BoardRail {
    let rails = nodus.rails();
    let rail = rails.create(project_id, None, None).await.unwrap();
    let patch = nodus_core::RailPatch {
        name: Some(name.into()),
        pace: Some(pace),
        processor: Some(processor),
        ..Default::default()
    };
    rails.change(project_id, &rail.id, &patch).await.unwrap()
}

/// An arrow from one thing on the board to another.
async fn arrow(nodus: &Nodus, project_id: &str, id: &str, from: &str, to: &str) {
    let link: nodus_core::domain::BoardLink = serde_json::from_value(json!({
        "id": id, "from": { "node": from }, "to": { "node": to }, "color": "graphite", "createdAt": 0
    }))
    .unwrap();
    nodus.board().save_links(project_id, &[link]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_send_finished_tickets_along_their_arrows() {
    use nodus_core::domain::{RailProcessor, TicketStatus, Transfer};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let code = named_rail(&nodus, &project.id, "Code", 2.0, RailProcessor::Fresh).await;
    let review = named_rail(&nodus, &project.id, "Review", 2.0, RailProcessor::Fresh).await;
    arrow(&nodus, &project.id, "code-review", &code.id, &review.id).await;
    // RAIL-101: the only arrow to a rail moves.
    let board = nodus.board().load(&project.id).await.unwrap();
    let link = board.links.iter().find(|l| l.id == "code-review").unwrap();
    assert_eq!(link.transfer, Some(Transfer::Move));
    // An arrow to a card and one to a sticky note.
    let card = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&card, "stand-in ready").await;
    arrow(&nodus, &project.id, "code-card", &code.id, &card).await;
    let note: nodus_core::domain::BoardNote = serde_json::from_value(json!({
        "id": "shipped", "text": "Shipped", "color": "yellow", "x": 0, "y": -600, "createdAt": 0
    }))
    .unwrap();
    nodus.board().save_note(&project.id, &note).await;
    arrow(&nodus, &project.id, "code-note", &code.id, "shipped").await;

    let one = rails
        .add_ticket(
            &project.id,
            &code.id,
            &new_ticket("Add a CSV export", "Add it.", &[], &[]),
        )
        .await
        .unwrap();
    let two = rails
        .add_ticket(
            &project.id,
            &code.id,
            &new_ticket("Link it", "Link it.", &[], &[&one.id]),
        )
        .await
        .unwrap();
    let first = ticket_until(&nodus, &project.id, &one.id, |t| !t.sessions.is_empty()).await;
    assert_eq!(
        ticket_now(&nodus, &project.id, &two.id).await.unwrap().status,
        TicketStatus::Waiting
    );

    // RAIL-103: done on Code, T-1 moves on to Review and starts there in a
    // session of its own; its place stays on Code.
    rails.mark_done(&project.id, &one.id).await.unwrap();
    let moved = ticket_until(&nodus, &project.id, &one.id, |t| {
        t.rail == review.id && t.sessions.len() == 2
    })
    .await;
    assert_eq!(moved.status, TicketStatus::Working);
    assert_eq!(moved.passed, vec![code.id.clone()]);
    assert_eq!(moved.sessions[0], first.sessions[0]);
    // RAIL-105: the card hears of it; RAIL-106: the note gets its line.
    events
        .printed(&card, "[Nodus] From the rail “Code”: T-1 Add a CSV export is done.")
        .await;
    let board = nodus.board().load(&project.id).await.unwrap();
    let note = board.notes.iter().find(|n| n.id == "shipped").unwrap();
    assert_eq!(note.text, "Shipped\n• Add a CSV export");

    // RAIL-050: T-2 starts on Code now T-1 was done there, but on Review it
    // waits for T-1 to be done there too, though the pace has room.
    ticket_until(&nodus, &project.id, &two.id, |t| t.status == TicketStatus::Working).await;
    rails.mark_done(&project.id, &two.id).await.unwrap();
    let waits = ticket_until(&nodus, &project.id, &two.id, |t| t.rail == review.id).await;
    assert_eq!(waits.status, TicketStatus::Waiting);
    rails.mark_done(&project.id, &one.id).await.unwrap();
    ticket_until(&nodus, &project.id, &two.id, |t| t.status == TicketStatus::Working).await;
    // Review has no arrows: T-1 stays there, done.
    let kept = ticket_now(&nodus, &project.id, &one.id).await.unwrap();
    assert_eq!(
        (kept.rail.as_str(), kept.status),
        (review.id.as_str(), TicketStatus::Done)
    );
    assert_eq!(kept.passed, vec![code.id.clone(), review.id.clone()]);

    // RAIL-101, RAIL-102: a second rail after Code moves too, and either
    // arrow switches.
    let release = named_rail(&nodus, &project.id, "Release", 2.0, RailProcessor::None).await;
    arrow(&nodus, &project.id, "code-release", &code.id, &release.id).await;
    let board = nodus.board().load(&project.id).await.unwrap();
    let transfer = |id: &str| board.links.iter().find(|l| l.id == id).unwrap().transfer;
    assert_eq!(
        (transfer("code-review"), transfer("code-release")),
        (Some(Transfer::Move), Some(Transfer::Move))
    );
    for t in [Transfer::Copy, Transfer::Move] {
        rails.set_transfer(&project.id, "code-review", t).await.unwrap();
    }
    // RAIL-149, RAIL-104: a ticket done on Code and sent along both arrows
    // that move is copied to both, with the board's next numbers; the
    // original stays done on Code.
    let three = rails
        .add_ticket(
            &project.id,
            &code.id,
            &new_ticket("Fix the footer", "Fix it.", &[], &[]),
        )
        .await
        .unwrap();
    ticket_until(&nodus, &project.id, &three.id, |t| t.status == TicketStatus::Working).await;
    rails.mark_done(&project.id, &three.id).await.unwrap();
    let original = ticket_now(&nodus, &project.id, &three.id).await.unwrap();
    assert_eq!(
        (original.rail.as_str(), original.status),
        (code.id.as_str(), TicketStatus::Done)
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let mut copies: Vec<_> = board
        .tickets
        .iter()
        .filter(|t| t.copied_from.as_deref() == Some(three.id.as_str()))
        .map(|t| (t.number, t.rail.clone()))
        .collect();
    copies.sort();
    assert_eq!(copies, vec![(4, review.id.clone()), (5, release.id.clone())]);
    // RAIL-069: Release has no session, so its copy is done at once.
    let shipped = board.tickets.iter().find(|t| t.number == 5).unwrap();
    let shipped = ticket_until(&nodus, &project.id, &shipped.id, |t| t.status == TicketStatus::Done).await;
    assert!(shipped.sessions.is_empty());
    assert_eq!(shipped.passed, vec![release.id.clone()]);

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_stop_a_ticket_going_round_them_20_times() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "loop").await;
    let there = named_rail(&nodus, &project.id, "There", 2.0, RailProcessor::None).await;
    let back = named_rail(&nodus, &project.id, "Back", 2.0, RailProcessor::None).await;
    arrow(&nodus, &project.id, "there-back", &there.id, &back.id).await;
    arrow(&nodus, &project.id, "back-there", &back.id, &there.id).await;
    let ticket = nodus
        .rails()
        .add_ticket(&project.id, &there.id, &new_ticket("Spin", "Spin.", &[], &[]))
        .await
        .unwrap();
    // RAIL-103: it needs the user after its 20th move.
    let stuck = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(stuck.reason.as_deref(), Some("It has gone round the rails 20 times"));
    assert_eq!(stuck.passed.len(), 21);
    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_take_a_ticket_dragged_from_another_and_step_it_at_once() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "drag").await;
    let rails = nodus.rails();
    // A paused rail starts nothing: its ticket waits there.
    let held = named_rail(&nodus, &project.id, "Held", 2.0, RailProcessor::Fresh).await;
    let pause = nodus_core::RailPatch {
        paused: Some(true),
        ..Default::default()
    };
    rails.change(&project.id, &held.id, &pause).await.unwrap();
    let ticket = rails
        .add_ticket(&project.id, &held.id, &new_ticket("Spin", "Spin.", &[], &[]))
        .await
        .unwrap();
    let pass = named_rail(&nodus, &project.id, "Pass", 2.0, RailProcessor::None).await;
    // TICKET-027: dragged onto a rail that passes tickets on, it's done there
    // at once, since the new rail is stepped straight away.
    let moved = rails.move_ticket(&project.id, &ticket.id, &pass.id).await.unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status),
        (pass.id.as_str(), TicketStatus::Waiting)
    );
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.passed, vec![pass.id.clone()]);
    // A rail that's gone takes nothing.
    let other = rails
        .add_ticket(&project.id, &held.id, &new_ticket("Wait", "Wait.", &[], &[]))
        .await
        .unwrap();
    let gone = rails.move_ticket(&project.id, &other.id, "nowhere").await.unwrap_err();
    assert_eq!(gone.message(), "That rail is gone");
    world.stop(nodus).await;
}

/// What a board tool answered, as JSON, or why it failed.
async fn tool(port: u16, token: &str, session_id: &str, name: &str, args: Value) -> Result<Value, String> {
    let reply = mcp(
        port,
        token,
        session_id,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } }),
    )
    .await;
    let text = reply["result"]["content"][0]["text"].as_str().unwrap().to_owned();
    if reply["result"]["isError"] == json!(true) {
        Err(text)
    } else {
        Ok(serde_json::from_str(&text).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_take_tickets_from_claude_and_finish_them_when_it_reports() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let code = named_rail(&nodus, &project.id, "Code", 2.0, RailProcessor::Fresh).await;
    let review = named_rail(&nodus, &project.id, "Review", 2.0, RailProcessor::Fresh).await;
    arrow(&nodus, &project.id, "code-review", &code.id, &review.id).await;
    let planner = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&planner, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&planner));
    let names = |listed: &Value| -> Vec<String> {
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let theirs = names(&mcp(port, &token, &planner, &list).await);
    assert!(theirs.contains(&"add_tickets".to_owned()) && !theirs.contains(&"finish_ticket".to_owned()));
    // RAIL-171: every session can mark a ticket done, right after delete_ticket.
    let after_delete = |tools: &[String]| {
        let at = tools.iter().position(|t| t == "delete_ticket")?;
        tools.get(at + 1).cloned()
    };
    assert_eq!(after_delete(&theirs).as_deref(), Some("mark_ticket_done"));

    // TICKET-016, RAIL-132: Claude puts a ticket on a rail; it starts at once.
    let added = tool(
        port,
        &token,
        &planner,
        "add_tickets",
        json!({ "rail": "code", "tickets": [{ "title": "Add a CSV export", "brief": "Add it.", "done_when": ["the export test passes"] }] }),
    )
    .await
    .unwrap();
    assert_eq!(added["rail"], "Code");
    let id = added["tickets"][0]["id"].as_str().unwrap().to_owned();
    let working = ticket_until(&nodus, &project.id, &id, |t| !t.sessions.is_empty()).await;
    assert_eq!(working.source.id.as_deref(), Some(planner.as_str()));
    let worker = working.sessions[0].clone();
    events.printed(&worker, "stand-in ready").await;
    let listed = tool(port, &token, &planner, "list_rails", json!({})).await.unwrap();
    assert_eq!(
        listed["rails"][0]["after"],
        json!([{ "rail": "Review", "transfer": "move" }])
    );
    assert_eq!(listed["rails"][0]["tickets"][0]["status"], "working");

    // RAIL-130, RAIL-133: its session has finish_ticket, last; RAIL-063:
    // its report waits for the turn's end.
    let (port, token) = hook_target(&world.env_of(&worker));
    let theirs = names(&mcp(port, &token, &worker, &list).await);
    assert_eq!(theirs.last().map(String::as_str), Some("finish_ticket"));
    assert_eq!(after_delete(&theirs).as_deref(), Some("mark_ticket_done"));
    hook(port, &token, &worker, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let finished = tool(
        port,
        &token,
        &worker,
        "finish_ticket",
        json!({
            "done": true,
            "summary": "Added the export and its test.",
            "pull_requests": ["https://github.com/o/shop/pull/93"],
            "checks": [{ "check": "the export test passes", "passed": true }]
        }),
    )
    .await
    .unwrap();
    assert_eq!(finished, json!({ "ok": true, "ticket": "T-1" }));
    // RAIL-171: it can't mark its own working ticket done, which would stop
    // the turn asking.
    let marked = tool(
        port,
        &token,
        &worker,
        "mark_ticket_done",
        json!({ "rail": "code", "ticket": "T-1", "summary": "Done." }),
    )
    .await;
    assert_eq!(
        marked,
        Err("That’s the ticket you’re working on: use finish_ticket".to_owned())
    );
    assert_eq!(
        ticket_now(&nodus, &project.id, &id).await.unwrap().status,
        TicketStatus::Working
    );

    // RAIL-064…RAIL-066, RAIL-103: the turn ends, it's done on Code, its
    // session's process stops, and it moves on to Review.
    hook(port, &token, &worker, "Stop", &json!({})).await;
    events.status(&worker, SessionStatus::Done, false).await;
    let moved = ticket_until(&nodus, &project.id, &id, |t| {
        t.rail == review.id && t.sessions.len() == 2
    })
    .await;
    assert_eq!(moved.passed, vec![code.id.clone()]);
    assert_eq!(moved.results.summary.as_deref(), Some("Added the export and its test."));
    assert_eq!(moved.results.prs, vec!["https://github.com/o/shop/pull/93"]);
    assert_eq!((moved.report, moved.tries), (None, 1));
    // RAIL-061: its next session hears what Code left.
    let next = moved.sessions[1].clone();
    events.printed(&next, "stand-in ready").await;
    let argv = &world.argvs(&next)[0];
    assert!(
        argv[argv.len() - 1].contains(
            "Earlier, on “Code”: Added the export and its test.\nPull requests: https://github.com/o/shop/pull/93"
        ),
        "{argv:?}"
    );

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_loose_tickets_play_runs_it_where_it_is_and_its_report_finishes_it() {
    use nodus_core::domain::TicketStatus;
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();

    // TICKET-035: made on the board with no rail, it waits; nothing starts it.
    let ticket = rails
        .add_loose_ticket(
            &project.id,
            nodus_board::geometry::Point { x: 600.0, y: 80.0 },
            &new_ticket(
                "Add search",
                "Add a search box to the orders page.",
                &["the search test passes"],
                &[],
            ),
        )
        .await
        .unwrap();
    assert!(ticket.is_loose());
    assert_eq!((ticket.x, ticket.y), (Some(600.0), Some(80.0)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting = ticket_now(&nodus, &project.id, &ticket.id).await.unwrap();
    assert_eq!((waiting.status, waiting.sessions.len()), (TicketStatus::Waiting, 0));

    // TICKET-036: ▶ starts a session on it beside it, on the board, in auto
    // mode, on the prompt a fresh rail gives (RAIL-061), naming no rail.
    let card = rails.start_here(&project.id, &ticket.id).await.unwrap();
    let session = card.node.session_id.clone();
    let working = ticket_now(&nodus, &project.id, &ticket.id).await.unwrap();
    assert_eq!(
        (working.status, working.tries, working.sessions.clone()),
        (TicketStatus::Working, 1, vec![session.clone()])
    );
    events.printed(&session, "stand-in ready").await;
    let argv = &world.argvs(&session)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    assert_eq!(
        argv[argv.len() - 1],
        "[Nodus] Ticket T-1: Add search\n\n\
         Add a search box to the orders page.\n\n\
         Done when:\n- the search test passes\n\n\
         Work only on this ticket.\n\n\
         Check each “done when” yourself. Then call finish_ticket with done, a two- or three-sentence summary of what you did and checked, the pull request’s URL, and how each “done when” went. If you can’t finish it, call finish_ticket with done false and say what’s in the way. Ask the user only when you can’t go on without them."
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|c| c.node.session_id == session).unwrap().node;
    assert_eq!((node.rail(), node.ticket()), (None, Some(ticket.id.clone())));
    assert!(!node.off_board());
    assert_eq!(node.title.as_deref(), Some("T-1 Add search"));
    let again = rails.start_here(&project.id, &ticket.id).await.unwrap_err();
    assert_eq!(again.message(), "It’s working already.");

    // RAIL-080, RAIL-081: a turn that ends with no report gets one more go
    // in the same session, as on a rail.
    turn(&world, &mut events, &session, "Stop", json!({})).await;
    events
        .printed(
            &session,
            "[Nodus] T-1 isn’t finished: you ended your turn without calling finish_ticket. Have one more go",
        )
        .await;
    let second = ticket_until(&nodus, &project.id, &ticket.id, |t| t.tries == 2).await;
    assert_eq!(second.status, TicketStatus::Working);

    // RAIL-133, RAIL-064, TICKET-037: its session has finish_ticket; its
    // report, then its turn's end, make the ticket done where it is.
    let (port, token) = hook_target(&world.env_of(&session));
    let list = mcp(
        port,
        &token,
        &session,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.last(), Some(&"finish_ticket"));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let finished = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({
            "done": true,
            "summary": "Added the search box and its test.",
            "checks": [{ "check": "the search test passes", "passed": true }]
        }),
    )
    .await
    .unwrap();
    assert_eq!(finished, json!({ "ok": true, "ticket": "T-1" }));
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    assert!(done.is_loose() && done.passed.is_empty());
    assert_eq!(
        done.results.summary.as_deref(),
        Some("Added the search box and its test.")
    );
    let again = rails.start_here(&project.id, &ticket.id).await.unwrap_err();
    assert_eq!(again.message(), "It’s done.");

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_with_a_brain_wait_for_it_and_hear_from_it() {
    use nodus_core::domain::{RailMode, RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let review = named_rail(&nodus, &project.id, "Review", 2.0, RailProcessor::Fresh).await;
    let mode = |mode| nodus_core::RailPatch {
        mode: Some(mode),
        ..Default::default()
    };

    // RAIL-120…RAIL-122: `Give it a brain` starts its session, in auto
    // mode, with its playbook, on its first prompt, off the board.
    let given = rails
        .change(&project.id, &review.id, &mode(RailMode::Brain))
        .await
        .unwrap();
    assert_eq!(given.mode, RailMode::Brain);
    let brain = given.brain_id.clone().expect("its brain");
    events.printed(&brain, "stand-in ready").await;
    let argv = &world.argvs(&brain)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    let playbook = arg_after(argv, "--append-system-prompt").unwrap();
    assert!(
        playbook.starts_with("You are the brain of the rail “Review” on this project's Nodus board."),
        "{playbook}"
    );
    assert_eq!(
        argv[argv.len() - 1],
        "[Nodus] You’re the brain of the rail “Review”. Look at the tickets waiting on it now (list_rails), and for each let it through, set what it waits for, or split it."
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|c| c.node.session_id == brain).unwrap().node;
    assert_eq!((node.rail(), node.ticket()), (Some(review.id.clone()), None));
    assert_eq!(node.title.as_deref(), Some("Review brain"));
    // Its first turn ends, so what it's sent next is typed in.
    turn(&world, &mut events, &brain, "Stop", json!({})).await;
    // RAIL-130: its tools end with its five.
    let (port, token) = hook_target(&world.env_of(&brain));
    let list = mcp(
        port,
        &token,
        &brain,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names.ends_with(&["set_needs", "split_ticket", "let_through", "set_pace", "retry_ticket"]),
        "{names:?}"
    );

    // RAIL-123: tickets wait for the brain.
    let add = |title: &'static str| {
        let rails = nodus.rails();
        let project_id = project.id.clone();
        let rail_id = review.id.clone();
        async move {
            rails
                .add_ticket(&project_id, &rail_id, &new_ticket(title, title, &[], &[]))
                .await
                .unwrap()
        }
    };
    let one = add("Add a CSV export").await;
    let two = add("Link it").await;
    let three = add("Export everything").await;
    // RAIL-124: the three arrivals reach it as one report, once settled.
    // The stand-in echoes each line it reads, `got: - <H:MM> · T-1 …`.
    while events.output.get(&brain).map_or(0, |o| o.matches("got: - ").count()) < 3 {
        events.next().await;
    }
    let out = &events.output[&brain];
    // Each line the stand-in read, as it echoes it.
    let read = |text: &str| {
        out.split("got: ")
            .skip(1)
            .filter(|line| line.lines().next().unwrap_or_default().contains(text))
            .count()
    };
    assert_eq!(read("[Nodus] Rail report"), 1, "{out}");
    assert_eq!(read("arrived"), 3, "{out}");
    for t in [&one, &two, &three] {
        let t = ticket_now(&nodus, &project.id, &t.id).await.unwrap();
        assert_eq!((t.status, t.sessions.len()), (TicketStatus::Waiting, 0));
    }

    // RAIL-134: let through, T-1 starts; T-2 waits for it now.
    assert_eq!(
        tool(port, &token, &brain, "let_through", json!({ "tickets": ["T-1"] })).await,
        Ok(json!({ "ok": true }))
    );
    let started = ticket_until(&nodus, &project.id, &one.id, |t| !t.sessions.is_empty()).await;
    let worker = started.sessions[0].clone();
    assert_eq!(
        tool(
            port,
            &token,
            &brain,
            "set_needs",
            json!({ "ticket": "T-2", "needs": ["T-1"], "reason": "Both touch export.rs" })
        )
        .await,
        Ok(json!({ "ok": true, "ticket": "T-2", "needs": ["T-1"] }))
    );
    // A ticket's session can't use them.
    events.printed(&worker, "stand-in ready").await;
    let (worker_port, worker_token) = hook_target(&world.env_of(&worker));
    assert_eq!(
        tool(
            worker_port,
            &worker_token,
            &worker,
            "let_through",
            json!({ "tickets": ["T-2"] })
        )
        .await,
        Err("let_through is only for a rail’s brain".to_owned())
    );
    // A split takes T-3's place; its first part starts at the pace's room.
    let split = tool(
        port,
        &token,
        &brain,
        "split_ticket",
        json!({ "ticket": "T-3", "into": [
            { "key": "csv", "title": "Export to CSV", "brief": "The CSV half." },
            { "title": "Export to PDF", "brief": "The PDF half.", "needs": ["csv"] }
        ] }),
    )
    .await
    .unwrap();
    assert!(ticket_now(&nodus, &project.id, &three.id).await.is_none());
    let csv = split["tickets"][0]["id"].as_str().unwrap().to_owned();
    let pdf = split["tickets"][1]["id"].as_str().unwrap().to_owned();
    ticket_until(&nodus, &project.id, &csv, |t| t.status == TicketStatus::Working).await;
    for waits in [&two.id, &pdf] {
        assert_eq!(
            ticket_now(&nodus, &project.id, waits).await.unwrap().status,
            TicketStatus::Waiting
        );
    }

    // RAIL-126: a failed try isn't retried at once; the brain hears of it
    // and gives it its second, with its note.
    turn(&world, &mut events, &worker, "Stop", json!({})).await;
    let failed = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        (failed.reason.as_deref(), failed.tries),
        (Some("Ended its turn without saying it’s done"), 1)
    );
    events
        .printed(
            &brain,
            "· T-1 · “Add a CSV export” failed a try: Ended its turn without saying it’s done",
        )
        .await;
    assert_eq!(
        tool(
            port,
            &token,
            &brain,
            "retry_ticket",
            json!({ "ticket": "T-1", "note": "Run the tests first." })
        )
        .await,
        Ok(json!({ "ok": true, "ticket": "T-1" }))
    );
    events
        .printed(&worker, "The rail’s brain says: Run the tests first.")
        .await;
    let again = ticket_now(&nodus, &project.id, &one.id).await.unwrap();
    assert_eq!((again.status, again.tries), (TicketStatus::Working, 2));
    assert_eq!(
        tool(
            port,
            &token,
            &brain,
            "retry_ticket",
            json!({ "ticket": "T-1", "note": "x" })
        )
        .await,
        Err("T-1 hasn’t failed a try".to_owned())
    );

    // RAIL-129: `Make it simple` archives the brain; what it set stays.
    let simple = rails
        .change(&project.id, &review.id, &mode(RailMode::Simple))
        .await
        .unwrap();
    assert_eq!((simple.mode, simple.brain_id), (RailMode::Simple, None));
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|c| c.node.session_id == brain).unwrap().node;
    assert!(node.archived && node.rail().is_none());
    let two = ticket_now(&nodus, &project.id, &two.id).await.unwrap();
    assert_eq!(
        two.brain_needs.get(&one.id).map(String::as_str),
        Some("Both touch export.rs")
    );

    world.stop(nodus).await;
}

/// Every rail on a board as it is now.
async fn rails_now(nodus: &Nodus, project_id: &str) -> Vec<nodus_core::domain::BoardRail> {
    nodus.board().load(project_id).await.unwrap().rails
}

/// How many times a session's stand-in has read `Continue.`, pasted in.
fn continues(events: &Events, session_id: &str) -> usize {
    events
        .output
        .get(session_id)
        .map_or(0, |o| o.matches("got: \u{1b}[200~Continue.\u{1b}[201~").count())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_pause_at_the_usage_limit_and_go_on_when_it_resets() {
    use nodus_core::domain::{PauseWhy, RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let shop = plain_project(&world, &nodus, "shop").await;
    let docs = plain_project(&world, &nodus, "docs").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let code = named_rail(&nodus, &shop.id, "Code", 2.0, RailProcessor::Fresh).await;
    let write = named_rail(&nodus, &docs.id, "Write", 2.0, RailProcessor::Fresh).await;
    let held = named_rail(&nodus, &docs.id, "Held", 2.0, RailProcessor::Fresh).await;
    let pause = |paused: bool| nodus_core::RailPatch {
        paused: Some(paused),
        ..Default::default()
    };
    // RAIL-094: the user's pause.
    let paused = rails.change(&docs.id, &held.id, &pause(true)).await.unwrap();
    assert_eq!(paused.paused.map(|p| p.why), Some(PauseWhy::You));
    let one = rails
        .add_ticket(&shop.id, &code.id, &new_ticket("Add a CSV export", "Add it.", &[], &[]))
        .await
        .unwrap();
    let two = rails
        .add_ticket(&shop.id, &code.id, &new_ticket("Link it", "Link it.", &[], &[]))
        .await
        .unwrap();
    let first = ticket_until(&nodus, &shop.id, &one.id, |t| !t.sessions.is_empty())
        .await
        .sessions[0]
        .clone();
    let second = ticket_until(&nodus, &shop.id, &two.id, |t| !t.sessions.is_empty())
        .await
        .sessions[0]
        .clone();
    events.printed(&first, "stand-in ready").await;
    events.printed(&second, "stand-in ready").await;
    let limit = json!({ "error": "rate_limit", "last_assistant_message": "You've hit your limit" });

    // RAIL-090, RAIL-091: with no status line yet, every rail on every
    // local board pauses for an hour; the user's stays theirs; the ticket
    // keeps working, on the same try.
    let before = nodus_board_now();
    turn(&world, &mut events, &first, "StopFailure", limit.clone()).await;
    let shop_rails = tokio::time::timeout(WAIT, async {
        loop {
            let rails = rails_now(&nodus, &shop.id).await;
            if rails[0].paused.is_some() {
                return rails;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the rails pause");
    let hour = shop_rails[0].paused.as_ref().unwrap();
    assert_eq!(hour.why, PauseWhy::Limit);
    let until = hour.until.unwrap();
    assert!(
        until >= before + 3_600_000.0 && until <= nodus_board_now() + 3_600_000.0,
        "{until}"
    );
    let docs_rails = rails_now(&nodus, &docs.id).await;
    let docs_pause = |id: &str| docs_rails.iter().find(|r| r.id == id).unwrap().paused.clone().unwrap();
    assert_eq!(
        (docs_pause(&write.id).why, docs_pause(&write.id).until),
        (PauseWhy::Limit, Some(until))
    );
    assert_eq!(docs_pause(&held.id).why, PauseWhy::You);
    let stopped = ticket_now(&nodus, &shop.id, &one.id).await.unwrap();
    assert_eq!(
        (stopped.status, stopped.tries, stopped.reason),
        (TicketStatus::Working, 1, None)
    );

    // RAIL-092: another stop with a sooner reset moves nothing.
    let (port, token) = hook_target(&world.env_of(&second));
    let soon = (nodus_board_now() / 1000.0).floor() + 8.0;
    hook(
        port,
        &token,
        &second,
        "StatusLine",
        &json!({ "rate_limits": { "five_hour": { "used_percentage": 100, "resets_at": soon }, "seven_day": { "used_percentage": 40 } } }),
    )
    .await;
    turn(&world, &mut events, &second, "StopFailure", limit.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        rails_now(&nodus, &shop.id).await[0].paused.as_ref().unwrap().until,
        Some(until)
    );

    // RAIL-093: `Go on now` on any rail lets every limit go, and each
    // ticket stopped at it is sent `Continue.`; the user's pause stays.
    let gone = rails.change(&docs.id, &write.id, &pause(false)).await.unwrap();
    assert_eq!(gone.paused, None);
    while continues(&events, &first) < 1 || continues(&events, &second) < 1 {
        events.next().await;
    }
    // The second goes back to work on it.
    hook(
        port,
        &token,
        &second,
        "UserPromptSubmit",
        &json!({ "prompt": "Continue." }),
    )
    .await;
    events.status(&second, SessionStatus::Working, true).await;
    assert_eq!(rails_now(&nodus, &shop.id).await[0].paused, None);
    let docs_rails = rails_now(&nodus, &docs.id).await;
    assert_eq!(
        docs_rails
            .iter()
            .find(|r| r.id == held.id)
            .unwrap()
            .paused
            .as_ref()
            .map(|p| p.why),
        Some(PauseWhy::You)
    );

    // RAIL-091, RAIL-093: stopped again, the rails wait for the five hours'
    // reset the status line gave, and go on by themselves after it.
    turn(&world, &mut events, &first, "StopFailure", limit).await;
    let paused = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(p) = rails_now(&nodus, &shop.id).await[0].paused.clone() {
                return p;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the rails pause again");
    assert_eq!(paused.until, Some(soon * 1000.0));
    while continues(&events, &first) < 2 {
        events.next().await;
    }
    assert_eq!(rails_now(&nodus, &shop.id).await[0].paused, None);
    // One at work isn't sent it again.
    assert_eq!(continues(&events, &second), 1);
    let working = ticket_now(&nodus, &shop.id, &one.id).await.unwrap();
    assert_eq!((working.status, working.tries), (TicketStatus::Working, 1));

    world.stop(nodus).await;
}

/// RAIL-064, RAIL-080, 16 QUEUE-015: a ticket's turn that a dropped
/// connection ended isn't judged while its session goes on by itself: the
/// turn after it is, so its report there makes it done on its first try.
/// Only once going on gives up (three `Continue.`s that failed, or the
/// user's Cancel) is it a failed try, with why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_let_a_ticket_go_on_after_a_dropped_connection() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let api = FakeApi::start().await;
    let world = api_world(&api).await;
    let nodus = world.start_continuing(&[Duration::from_millis(300); 3]).await;
    let mut events = Events::new(&nodus);
    let project = plain_project(&world, &nodus, "shop").await;
    let code = named_rail(&nodus, &project.id, "Code", 2.0, RailProcessor::Fresh).await;
    let dropped =
        json!({ "error": "server_error", "last_assistant_message": "API Error: Connection lost mid-response" });
    let retried = |events: &Events, session_id: &str| events.output.get(session_id)?.find("isn’t finished");

    // Its first turn drops: the ticket keeps working on its first try while
    // the session is sent `Continue.`.
    let (one, first) = started_ticket(&nodus, &project.id, &code.id, "Add a CSV export").await;
    events.printed(&first, "stand-in ready").await;
    api.plan(&[Reply::Late]);
    turn(&world, &mut events, &first, "StopFailure", dropped.clone()).await;
    assert_eq!(continuing(&mut events, &first).await, Some(300));
    assert_eq!(continuing(&mut events, &first).await, None);
    events.status(&first, SessionStatus::Working, true).await;
    let going_on = ticket_now(&nodus, &project.id, &one).await.unwrap();
    assert_eq!(
        (going_on.status, going_on.tries, going_on.reason),
        (TicketStatus::Working, 1, None)
    );
    // It finishes in the turn `Continue.` started, and reports: done, its
    // first try the only one.
    let (port, token) = hook_target(&world.env_of(&first));
    let report = json!({
        "done": true,
        "summary": "Added the export.",
        "checks": [{ "check": "it works", "passed": true }]
    });
    let finished = tool(port, &token, &first, "finish_ticket", report).await.unwrap();
    assert_eq!(finished, json!({ "ok": true, "ticket": "T-1" }));
    api.let_answer();
    let done = ticket_until(&nodus, &project.id, &one, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.results.summary.as_deref(), Some("Added the export."));
    assert_eq!(done.sessions, vec![first.clone()]);
    events.printed(&first, "got: Continue.").await;
    assert_eq!(retried(&events, &first), None);
    assert_eq!(continued(&events, &first), 1);

    // RAIL-080, RAIL-081: three `Continue.`s that fail in a row give up,
    // and only then is the try a failed one, told the last error.
    let (two, second) = started_ticket(&nodus, &project.id, &code.id, "Link it").await;
    events.printed(&second, "stand-in ready").await;
    // Its second try's turn, and the next ticket's, answer late.
    api.plan(&[DROP, DROP, DROP, Reply::Late, Reply::Late]);
    turn(&world, &mut events, &second, "StopFailure", dropped.clone()).await;
    events
        .printed(
            &second,
            "got: [Nodus] T-2 isn’t finished: your turn ended on an error: API Error: Connection lost mid-response. Have one more go",
        )
        .await;
    assert_eq!(continued(&events, &second), 3);
    let output = &events.output[&second];
    assert!(output.rfind("got: Continue.") < retried(&events, &second), "{output}");
    let again = ticket_until(&nodus, &project.id, &two, |t| t.tries == 2).await;
    assert_eq!((again.status, again.reason), (TicketStatus::Working, None));

    // QUEUE-017: Cancel gives up at once.
    let (three, third) = started_ticket(&nodus, &project.id, &code.id, "Fix the footer").await;
    events.printed(&third, "stand-in ready").await;
    turn(&world, &mut events, &third, "StopFailure", dropped).await;
    assert_eq!(continuing(&mut events, &third).await, Some(300));
    nodus.sessions().cancel_continue(&third).await.unwrap();
    assert_eq!(continuing(&mut events, &third).await, None);
    events
        .printed(
            &third,
            "got: [Nodus] T-3 isn’t finished: your turn ended on an error: API Error: Connection lost mid-response. Have one more go",
        )
        .await;
    ticket_until(&nodus, &project.id, &three, |t| t.tries == 2).await;
    assert_eq!(continued(&events, &third), 0);

    world.stop(nodus).await;
}

/// A ticket from the user on a rail, once its session has started: its id
/// and its session's.
async fn started_ticket(nodus: &Nodus, project_id: &str, rail_id: &str, title: &str) -> (String, String) {
    let ticket = nodus
        .rails()
        .add_ticket(project_id, rail_id, &new_ticket(title, "Do it.", &["it works"], &[]))
        .await
        .unwrap();
    let working = ticket_until(nodus, project_id, &ticket.id, |t| !t.sessions.is_empty()).await;
    (ticket.id, working.sessions[0].clone())
}

/// The time now, as the board keeps it (ms).
fn nodus_board_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_pass_tickets_on_or_take_them_in_one_session() {
    use nodus_core::domain::{NodePatch, RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let triage = named_rail(&nodus, &project.id, "Triage", 2.0, RailProcessor::None).await;
    let review = named_rail(&nodus, &project.id, "Review", 2.0, RailProcessor::Session).await;
    arrow(&nodus, &project.id, "triage-review", &triage.id, &review.id).await;
    let add = |rail: &str, title: &'static str| {
        let rails = nodus.rails();
        let (project_id, rail_id) = (project.id.clone(), rail.to_owned());
        async move {
            rails
                .add_ticket(&project_id, &rail_id, &new_ticket(title, title, &[], &[]))
                .await
                .unwrap()
        }
    };
    let one = add(&triage.id, "Add a CSV export").await;
    let two = add(&triage.id, "Link it").await;

    // RAIL-069: Triage has no session, so both pass straight on to Review.
    let moved = ticket_until(&nodus, &project.id, &one.id, |t| {
        t.rail == review.id && !t.sessions.is_empty()
    })
    .await;
    assert_eq!(moved.passed, std::slice::from_ref(&triage.id));
    // RAIL-068: Review's one session takes T-1, named after the rail, told
    // it takes them in turn; T-2 waits, though the pace has room.
    let session = moved.sessions[0].clone();
    events.printed(&session, "stand-in ready").await;
    let argv = &world.argvs(&session)[0];
    assert!(has_pair(argv, "--permission-mode", "auto"), "{argv:?}");
    assert_eq!(
        argv[argv.len() - 1],
        "[Nodus] Ticket T-1 on the rail “Review”: Add a CSV export\n\n\
         Add a CSV export\n\n\
         This session takes the rail’s tickets in turn: finish this one before the next comes.\n\n\
         Check each “done when” yourself. Then call finish_ticket with done, a two- or three-sentence summary of what you did and checked, the pull request’s URL, and how each “done when” went. If you can’t finish it, call finish_ticket with done false and say what’s in the way. Ask the user only when you can’t go on without them."
    );
    let board = nodus.board().load(&project.id).await.unwrap();
    let rail = board.rails.iter().find(|r| r.id == review.id).unwrap();
    assert_eq!(rail.session_id.as_deref(), Some(session.as_str()));
    let node = &board.cards.iter().find(|c| c.node.session_id == session).unwrap().node;
    assert_eq!(node.title.as_deref(), Some("Review"));
    assert_eq!(
        (node.rail(), node.ticket()),
        (Some(review.id.clone()), Some(one.id.clone()))
    );
    let waiting = ticket_until(&nodus, &project.id, &two.id, |t| t.rail == review.id).await;
    assert_eq!((waiting.status, waiting.sessions.len()), (TicketStatus::Waiting, 0));

    // RAIL-064, RAIL-068: its report and turn's end make T-1 done, and T-2
    // is delivered into the same session, which goes on running.
    let (port, token) = hook_target(&world.env_of(&session));
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let finished = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Reviewed the export." }),
    )
    .await;
    assert_eq!(finished, Ok(json!({ "ok": true, "ticket": "T-1" })));
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    events
        .printed(&session, "[Nodus] Ticket T-2 on the rail “Review”: Link it")
        .await;
    let done = ticket_until(&nodus, &project.id, &one.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.passed, vec![triage.id.clone(), review.id.clone()]);
    let next = ticket_until(&nodus, &project.id, &two.id, |t| t.status == TicketStatus::Working).await;
    assert_eq!(next.sessions, std::slice::from_ref(&session));
    let node = nodus.board().load(&project.id).await.unwrap();
    let node = &node.cards.iter().find(|c| c.node.session_id == session).unwrap().node;
    assert_eq!(node.ticket(), Some(two.id.clone()));

    // RAIL-068: a rail whose session was archived starts a new one at its
    // next ticket.
    rails.mark_done(&project.id, &two.id).await.unwrap();
    nodus
        .board()
        .save_nodes(
            &project.id,
            &[NodePatch {
                session_id: session.clone(),
                archived: Some(true),
                ..Default::default()
            }],
        )
        .await
        .unwrap();
    let three = add(&review.id, "Fix the footer").await;
    let started = ticket_until(&nodus, &project.id, &three.id, |t| !t.sessions.is_empty()).await;
    assert_ne!(started.sessions[0], session);
    let board = nodus.board().load(&project.id).await.unwrap();
    let rail = board.rails.iter().find(|r| r.id == review.id).unwrap();
    assert_eq!(rail.session_id.as_deref(), Some(started.sessions[0].as_str()));

    world.stop(nodus).await;
}

/// Waits until a session's queue holds `count` prompts.
async fn queued(events: &mut Events, session_id: &str, count: usize) {
    events
        .until(|e| matches!(e, Event::Queue { session_id: s, items } if s == session_id && items.len() == count))
        .await;
}

/// A session's turn ends on a Stop hook that asks for a reply (16
/// QUEUE-008): the prompt the host hands over, if it hands one.
async fn stop_for_reply(world: &World, session_id: &str) -> Option<String> {
    let (port, token) = hook_target(&world.env_of(session_id));
    let (status, body) = post(
        port,
        &format!("/hook?evt=Stop&sid={session_id}&reply=1"),
        &[("Authorization", &format!("Bearer {token}"))],
        "{}",
    )
    .await;
    if status != 200 {
        return None;
    }
    let answer: Value = serde_json::from_str(&body).unwrap();
    answer["reason"].as_str().map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_one_session_keeps_a_late_report_off_the_ticket_handed_over_after_it() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let release = named_rail(&nodus, &project.id, "Release", 2.0, RailProcessor::Session).await;
    let merge = rails
        .add_ticket(
            &project.id,
            &release.id,
            &new_ticket("Merge #88", "Merge it.", &[], &[]),
        )
        .await
        .unwrap();
    let cut = rails
        .add_ticket(
            &project.id,
            &release.id,
            &new_ticket("Release v1.0.39", "Cut it.", &[], &[&merge.id]),
        )
        .await
        .unwrap();
    let session = ticket_until(&nodus, &project.id, &merge.id, |t| !t.sessions.is_empty())
        .await
        .sessions[0]
        .clone();
    events.printed(&session, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&session));

    // RAIL-062: T-1's turn waits for the user, who marks it done (RAIL-084).
    // It wasn't `working`, so its session goes on.
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    hook(
        port,
        &token,
        &session,
        "PermissionRequest",
        &json!({ "tool_name": "Bash" }),
    )
    .await;
    ticket_until(&nodus, &project.id, &merge.id, |t| t.status == TicketStatus::NeedsYou).await;
    rails.mark_done(&project.id, &merge.id).await.unwrap();
    // RAIL-068: T-2 is ready, and handed to the session mid-turn: its prompt
    // waits in the session's queue (16 QUEUE-013).
    let handed = ticket_until(&nodus, &project.id, &cut.id, |t| !t.sessions.is_empty()).await;
    assert_eq!(
        (handed.status, handed.sessions),
        (TicketStatus::Working, vec![session.clone()])
    );
    queued(&mut events, &session, 1).await;

    // T-1's turn goes on and reports late: never on T-2.
    hook(port, &token, &session, "PostToolUse", &json!({ "tool_name": "Bash" })).await;
    let late = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Merged #88." }),
    )
    .await;
    assert_eq!(
        late,
        Err("finish_ticket is only for a session working on a ticket".to_owned())
    );
    let waiting = ticket_now(&nodus, &project.id, &cut.id).await.unwrap();
    assert_eq!((waiting.status, waiting.report), (TicketStatus::Working, None));

    // T-1's turn ends, and the Stop hook hands T-2's prompt over (QUEUE-005).
    let handed_over = stop_for_reply(&world, &session).await.unwrap_or_default();
    assert!(
        handed_over.contains("[Nodus] Ticket T-2 on the rail “Release”: Release v1.0.39"),
        "{handed_over}"
    );
    // RAIL-064: T-2 is judged by its own turn, which ends with no report: a
    // failed try, so its second is delivered (RAIL-081).
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    events.printed(&session, "[Nodus] T-2 isn’t finished").await;
    let retried = ticket_until(&nodus, &project.id, &cut.id, |t| t.tries == 2).await;
    assert_eq!(
        (retried.status, retried.report, retried.results.summary),
        (TicketStatus::Working, None, None)
    );

    // Its second turn reports on T-2, and makes it done.
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    let finished = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Cut v1.0.39." }),
    )
    .await;
    assert_eq!(finished, Ok(json!({ "ok": true, "ticket": "T-2" })));
    hook(port, &token, &session, "Stop", &json!({})).await;
    let done = ticket_until(&nodus, &project.id, &cut.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.results.summary.as_deref(), Some("Cut v1.0.39."));
    let merged = ticket_now(&nodus, &project.id, &merge.id).await.unwrap();
    assert_eq!((merged.status, merged.results.summary), (TicketStatus::Done, None));

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_one_session_gives_a_ticket_the_stop_hook_hands_over_its_own_turn() {
    use nodus_core::domain::{RailProcessor, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let release = named_rail(&nodus, &project.id, "Release", 2.0, RailProcessor::Session).await;
    let stuck = rails
        .add_ticket(
            &project.id,
            &release.id,
            &new_ticket("Fix the stuck card", "Fix it.", &[], &[]),
        )
        .await
        .unwrap();
    let docs = rails
        .add_ticket(
            &project.id,
            &release.id,
            &new_ticket("Open doc cards", "Open them.", &[], &[]),
        )
        .await
        .unwrap();
    let session = ticket_until(&nodus, &project.id, &stuck.id, |t| !t.sessions.is_empty())
        .await
        .sessions[0]
        .clone();
    events.printed(&session, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&session));

    // RAIL-081, RAIL-082: T-1's two tries end with no report, so it needs the
    // user, and T-2 is delivered into the session between turns.
    turn(&world, &mut events, &session, "Stop", json!({})).await;
    events.printed(&session, "[Nodus] T-1 isn’t finished").await;
    turn(&world, &mut events, &session, "Stop", json!({})).await;
    events
        .printed(&session, "[Nodus] Ticket T-2 on the rail “Release”: Open doc cards")
        .await;
    ticket_until(&nodus, &project.id, &stuck.id, |t| t.status == TicketStatus::NeedsYou).await;
    hook(port, &token, &session, "UserPromptSubmit", &json!({ "prompt": "go" })).await;
    events.status(&session, SessionStatus::Working, true).await;
    // RAIL-084: the user retries T-1 while T-2's turn runs: its prompt waits
    // in the session's queue (16 QUEUE-013).
    rails.retry(&project.id, &stuck.id, None).await.unwrap();
    queued(&mut events, &session, 1).await;

    // RAIL-068: T-2's turn reports on T-2.
    let finished = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Opened doc cards." }),
    )
    .await;
    assert_eq!(finished, Ok(json!({ "ok": true, "ticket": "T-2" })));
    // T-2's turn ends as the Stop hook hands T-1's retry over (QUEUE-005),
    // with no `done` between them: T-2 is done.
    let handed_over = stop_for_reply(&world, &session).await.unwrap_or_default();
    assert!(
        handed_over.contains("[Nodus] The user asked you to try T-1 again."),
        "{handed_over}"
    );
    let done = ticket_until(&nodus, &project.id, &docs.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(done.results.summary.as_deref(), Some("Opened doc cards."));

    // The turn the Stop hook handed over is T-1's: its report is taken, and
    // T-1 is done at its end. No ticket is left working.
    let finished = tool(
        port,
        &token,
        &session,
        "finish_ticket",
        json!({ "done": true, "summary": "Fixed the stuck card." }),
    )
    .await;
    assert_eq!(finished, Ok(json!({ "ok": true, "ticket": "T-1" })));
    hook(port, &token, &session, "Stop", &json!({})).await;
    events.status(&session, SessionStatus::Done, true).await;
    let fixed = ticket_until(&nodus, &project.id, &stuck.id, |t| t.status == TicketStatus::Done).await;
    assert_eq!(fixed.results.summary.as_deref(), Some("Fixed the stuck card."));
    let board = nodus.board().load(&project.id).await.unwrap();
    assert!(
        board.tickets.iter().all(|t| t.status == TicketStatus::Done),
        "{:#?}",
        board.tickets
    );

    world.stop(nodus).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_draft_a_ticket_with_claude_and_say_why_when_they_cant() {
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    // TICKET-011: the stand-in answers with no draft.
    let err = rails
        .draft_ticket(&project.id, &rail.id, "Add a CSV export")
        .await
        .unwrap_err();
    assert_eq!(err.message(), "Claude couldn’t draft it: claude exited with code 0");
    let err = rails.draft_ticket(&project.id, "gone", "x").await.unwrap_err();
    assert_eq!(err.message(), "That rail is gone");
    world.stop(nodus).await;
}

/// RAIL-182…RAIL-185, RAIL-177, TICKET-065: a rail set up from one line by
/// a headless `claude -p`, with the rails the line asks for beside it, their
/// arrows and a brain; one draft of a rail at a time, its tickets waiting
/// meanwhile; and a bad answer leaving the board as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_set_up_from_one_line_with_claude() {
    use nodus_core::domain::{RailMode, RailProcessor, TicketStatus, Transfer};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let review = named_rail(&nodus, &project.id, "Review", 2.0, RailProcessor::Fresh).await;
    let rail = rails.create(&project.id, None, None).await.unwrap();
    assert_eq!(rail.name, "Rail");
    let answer = world.root().join("log/answer.json");
    let delay = world.root().join("log/answer.delay");

    // RAIL-185: what the lane would show; none of them changes the board.
    let before = nodus.board().load(&project.id).await.unwrap();
    let err = rails.draft_rail(&project.id, &rail.id, "  ").await.unwrap_err();
    assert_eq!((err.channel, err.message()), ("rails:draft-rail", "Say what it does"));
    let err = rails.draft_rail(&project.id, "gone", "x").await.unwrap_err();
    assert_eq!(err.message(), "That rail is gone");
    let err = rails.draft_rail(&project.id, &rail.id, "build it").await.unwrap_err();
    assert_eq!(err.message(), "Claude couldn’t set it up: claude exited with code 0");
    std::fs::write(
        &answer,
        r#"{"type":"result","is_error":false,"result":"","structured_output":{"more":[{"name":"Merge","job":"","does":"","processor":"none","pace":1,"brain":false}],"arrows":[]}}"#,
    )
    .unwrap();
    let err = rails.draft_rail(&project.id, &rail.id, "build it").await.unwrap_err();
    assert_eq!(err.message(), "Claude’s answer wasn’t a rail");
    let after = nodus.board().load(&project.id).await.unwrap();
    assert_eq!((after.rails, after.links), (before.rails, before.links));

    // `build, review, then merge`, slowly enough to try things meanwhile.
    std::fs::write(
        &answer,
        r#"{"type":"result","is_error":false,"result":"","structured_output":{"rail":{"name":"Build","job":"Build what the ticket says, with tests.","does":"builds each ticket with tests","processor":"fresh","pace":3,"brain":false,"checks":{"before":"","checks":[{"kind":"command","name":"cargo test","text":"cargo test","ciOnly":false,"careful":false}],"ci":true,"from":"ci.yml"}},"more":[{"name":"Review","job":"Review the PR, fix what you find and approve it.","does":"reviews each PR","processor":"fresh","pace":2,"brain":true},{"name":"Merge","job":"Merge the PR.","does":"merges each PR","processor":"session","pace":1,"brain":false}],"arrows":[{"from":"Build","to":"Review","transfer":"move"},{"from":"Review","to":"Merge","transfer":"copy"}]}}"#,
    )
    .unwrap();
    std::fs::write(&delay, "3").unwrap();
    let drafting = tokio::spawn({
        let (nodus, project_id, rail_id) = (nodus.clone(), project.id.clone(), rail.id.clone());
        async move {
            nodus
                .rails()
                .draft_rail(&project_id, &rail_id, "build, review, then merge")
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    // RAIL-177: one draft of a rail at a time.
    let err = rails.draft_rail(&project.id, &rail.id, "again").await.unwrap_err();
    assert_eq!(err.message(), "It’s being set up already");
    // TICKET-065: a ticket that comes meanwhile waits for the setup.
    let ticket = rails
        .add_ticket(&project.id, &rail.id, &new_ticket("Add an export", "Add it.", &[], &[]))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let waiting = ticket_now(&nodus, &project.id, &ticket.id).await.unwrap();
    assert_eq!((waiting.status, waiting.sessions.len()), (TicketStatus::Waiting, 0));

    let setup = drafting.await.unwrap().unwrap();
    std::fs::remove_file(&delay).unwrap();
    assert_eq!(setup.rail.name, "Build");
    assert_eq!(setup.rail.does.as_deref(), Some("builds each ticket with tests"));
    assert_eq!((setup.rail.pace, setup.rail.mode), (3, RailMode::Simple));
    let made: Vec<(&str, RailProcessor, u32)> = setup
        .made
        .iter()
        .map(|r| (r.name.as_str(), r.processor, r.pace))
        .collect();
    // RAIL-184: the board's Review is taken, so Claude's is Review 2.
    assert_eq!(
        made,
        [
            ("Review 2", RailProcessor::Fresh, 2),
            ("Merge", RailProcessor::Session, 1)
        ]
    );
    assert!(setup.failed.is_empty(), "{:?}", setup.failed);
    // 28 CHECK-083: Build gets the draft's checks; the others none.
    let checks = setup.rail.checks.clone().expect("Build's checks");
    assert_eq!(
        (checks.list[0].text.as_str(), checks.ci, checks.from.as_deref()),
        ("cargo test", true, Some("ci.yml"))
    );
    assert!(setup.made.iter().all(|r| r.checks.is_none()));
    // RAIL-120: Review 2's brain started, a session working for it.
    let second = &setup.made[0];
    assert_eq!(second.mode, RailMode::Brain);
    let brain = second.brain_id.clone().expect("its brain");
    events.printed(&brain, "stand-in ready").await;
    // RAIL-186: the step holds the rails as they are now, its brain too.
    assert!(setup.change.rails.contains(&(None, Some(second.clone()))));
    assert!(
        setup
            .change
            .rails
            .contains(&(Some(rail.clone()), Some(setup.rail.clone())))
    );
    assert_eq!(setup.change.links.len(), 2);
    let board = nodus.board().load(&project.id).await.unwrap();
    let arrows: Vec<(String, String, Option<Transfer>)> = board
        .links
        .iter()
        .map(|l| (l.from.node.clone().unwrap(), l.to.node.clone().unwrap(), l.transfer))
        .collect();
    assert_eq!(
        arrows,
        [
            (rail.id.clone(), second.id.clone(), Some(Transfer::Move)),
            (second.id.clone(), setup.made[1].id.clone(), Some(Transfer::Copy)),
        ]
    );
    assert!(board.rails.iter().any(|r| r.id == review.id && r.name == "Review"));
    // RAIL-184: the rails are stepped once it's applied, so the ticket goes on.
    ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;

    // RAIL-186: ⇧⌘Z's `rails:restore` puts a rail the step took away back.
    let merge = setup.made[1].clone();
    rails.remove(&project.id, &merge.id).await.unwrap();
    let back = rails.restore(&project.id, &merge).await.unwrap();
    assert_eq!((back.id.as_str(), back.name.as_str()), (merge.id.as_str(), "Merge"));
    let err = rails.restore(&project.id, &merge).await.unwrap_err();
    assert_eq!(
        (err.channel, err.message()),
        ("rails:restore", "That rail is on the board already")
    );
    world.stop(nodus).await;
}

/// The runs of the stand-in's headless `claude -p` told `system_prompt`:
/// each one's arguments, oldest first.
fn asked_with(log: &Path, system_prompt: &str) -> Vec<Vec<String>> {
    let mut runs = Vec::new();
    for entry in std::fs::read_dir(log).unwrap() {
        let path = entry.unwrap().path();
        if !path.file_name().unwrap().to_string_lossy().starts_with("p-argv.") {
            continue;
        }
        let args = std::fs::read_to_string(&path).unwrap();
        let args: Vec<String> = args.trim_end_matches('\0').split('\0').map(str::to_owned).collect();
        if args.iter().any(|a| a == system_prompt) {
            let at = std::fs::metadata(&path).unwrap().modified().unwrap();
            runs.push((at, args));
        }
    }
    runs.sort_by_key(|(at, _)| *at);
    runs.into_iter().map(|(_, args)| args).collect()
}

/// The stand-in's next headless answer: `output` as its structured output.
#[allow(clippy::needless_pass_by_value)] // Called with `json!` values.
fn answer_with(log: &Path, output: Value) {
    let answer = json!({ "type": "result", "is_error": false, "result": "", "structured_output": output });
    std::fs::write(log.join("answer.json"), answer.to_string()).unwrap();
}

/// 28 CHECK-084…CHECK-087: `Add checks`, `Add a check…` and `Change
/// them…`: Claude's checks for a rail from a headless `claude -p` that may
/// only read the project, told the rail's line or its checks now and the
/// user's words, applied at once as one step; one run a rail at a time;
/// and each failure leaving the rail as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_claude_chooses_and_changes_a_rails_checks() {
    use nodus_core::domain::{CheckKind, RailProcessor};
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let rails = nodus.rails();
    let ideas = named_rail(&nodus, &project.id, "Ideas", 1.0, RailProcessor::Fresh).await;
    let rail = named_rail(&nodus, &project.id, "Building", 2.0, RailProcessor::Fresh).await;
    arrow(&nodus, &project.id, "l1", &ideas.id, &rail.id).await;
    let log = world.root().join("log");

    // CHECK-087: what the board's toast would say; none changes the rail.
    let err = rails.draft_checks(&project.id, "gone").await.unwrap_err();
    assert_eq!(
        (err.channel, err.message()),
        ("rails:draft-checks", "That rail is gone")
    );
    let err = rails.draft_checks(&project.id, &rail.id).await.unwrap_err();
    assert_eq!(
        err.message(),
        "Claude couldn’t choose checks: claude exited with code 0"
    );
    answer_with(&log, json!({ "before": "", "checks": [], "ci": false, "from": "" }));
    let err = rails.draft_checks(&project.id, &rail.id).await.unwrap_err();
    assert_eq!(err.message(), "Claude found no checks for “Building”");
    let err = rails
        .change_checks(&project.id, &rail.id, "  ", true)
        .await
        .unwrap_err();
    assert_eq!(
        (err.channel, err.message()),
        ("rails:change-checks", "Say what to check")
    );
    assert_eq!(rails_now(&nodus, &project.id).await[1].checks, None);

    // `Add checks`, slowly enough to try another meanwhile.
    answer_with(
        &log,
        json!({
            "before": "npm ci", "ci": true, "from": "package.json and .github/workflows/ci.yml",
            "checks": [
                { "kind": "command", "name": "npm lint", "text": "npm run lint", "ciOnly": false, "careful": false },
                { "kind": "command", "name": "npm test", "text": "npm test", "ciOnly": false, "careful": false },
                { "kind": "command", "name": "e2e", "text": "npm run e2e", "ciOnly": true, "careful": false }
            ]
        }),
    );
    std::fs::write(log.join("answer.delay"), "2").unwrap();
    let choosing = tokio::spawn({
        let (nodus, project_id, rail_id) = (nodus.clone(), project.id.clone(), rail.id.clone());
        async move { nodus.rails().draft_checks(&project_id, &rail_id).await }
    });
    tokio::time::sleep(Duration::from_millis(600)).await;
    let err = rails
        .change_checks(&project.id, &rail.id, "lint too", true)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "Its checks are being changed already");
    let set = choosing.await.unwrap().unwrap();
    std::fs::remove_file(log.join("answer.delay")).unwrap();
    let checks = set.rail.checks.clone().unwrap();
    let lines: Vec<(&str, bool)> = checks.list.iter().map(|c| (c.text.as_str(), c.ci_only)).collect();
    assert_eq!(
        lines,
        [("npm run lint", false), ("npm test", false), ("npm run e2e", true)]
    );
    assert!(checks.list.iter().all(|c| c.id.len() == 8));
    assert_eq!(
        (checks.before.as_deref(), checks.ci, checks.from.as_deref()),
        (Some("npm ci"), true, Some("package.json and .github/workflows/ci.yml"))
    );
    // One step: the rail as it was and is (RAIL-186).
    let was = rails_now(&nodus, &project.id).await;
    assert_eq!(was[1], set.rail);
    assert_eq!(set.change.rails.len(), 1);
    assert_eq!(set.change.rails[0].0.as_ref().map(|r| r.checks.clone()), Some(None));
    // CHECK-084: asked about the rail, read-only, in the project's folder.
    let asked = asked_with(&log, &nodus_actions::choose_system_prompt());
    assert_eq!(asked.len(), 2, "the stand-in logs only the runs it answers");
    let args = asked.last().unwrap();
    assert_eq!(&args[..3], ["-p", "--model", "sonnet"]);
    assert!(args.contains(&"Read,Glob,Grep".to_owned()));
    assert_eq!(
        args.last().unwrap(),
        "Choose the checks for the rail “Building”.\n\n- Building: a fresh session for each ticket, 2 at a time, simple.\nIts tickets come from: Ideas."
    );

    // `Add a check…`: Claude makes the words an agent check, careful; an
    // empty Before line keeps the rail's.
    answer_with(
        &log,
        json!({
            "check": { "kind": "agent", "name": "", "text": "The PR shows the change in light and dark", "ciOnly": false, "careful": true },
            "before": ""
        }),
    );
    let set = rails
        .change_checks(&project.id, &rail.id, "  screenshots in light and dark  ", true)
        .await
        .unwrap();
    let checks = set.rail.checks.clone().unwrap();
    let last = checks.list.last().unwrap();
    assert_eq!(
        (last.kind, last.text.as_str(), last.careful),
        (CheckKind::Agent, "The PR shows the change in light and dark", true)
    );
    assert_eq!((checks.list.len(), checks.before.as_deref()), (4, Some("npm ci")));
    let asked = asked_with(&log, &nodus_actions::add_system_prompt());
    assert_eq!(
        asked[0].last().unwrap(),
        "Add a check to the rail “Building”. The user wrote:\n\nscreenshots in light and dark\n\nIts checks now:\n\
         - command: npm run lint\n- command: npm test\n- command, CI only: npm run e2e\nBefore: npm ci\n\
         It waits for CI on the pull request."
    );
    // CHECK-085: one it has already isn't added twice.
    let err = rails
        .change_checks(&project.id, &rail.id, "light and dark", true)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "It has that check already");
    // CHECK-141: Claude's commands and Before line wait for the user, but a
    // command the user typed word for word is theirs.
    assert!(checks.before_waiting && checks.list[..3].iter().all(|c| c.waiting));
    answer_with(
        &log,
        json!({
            "check": { "kind": "command", "name": "", "text": "npm run typecheck", "ciOnly": false, "careful": false },
            "before": ""
        }),
    );
    let typed = rails
        .change_checks(&project.id, &rail.id, " npm run typecheck ", true)
        .await
        .unwrap()
        .rail
        .checks
        .unwrap();
    let last = typed.list.last().unwrap();
    assert_eq!((last.text.as_str(), last.waiting), ("npm run typecheck", false));
    assert!(typed.list[0].waiting, "Claude's still wait");

    // `Change them…`: the whole list as the words change it; a line that
    // stays keeps its id.
    let test_id = checks.list[1].id.clone();
    answer_with(
        &log,
        json!({
            "before": "npm ci", "ci": true, "from": "package.json",
            "checks": [
                { "kind": "command", "name": "", "text": "npm test", "ciOnly": false, "careful": false },
                { "kind": "command", "name": "e2e", "text": "npm run e2e", "ciOnly": true, "careful": false }
            ]
        }),
    );
    let set = rails
        .change_checks(&project.id, &rail.id, "drop lint and the agent check", false)
        .await
        .unwrap();
    let checks = set.rail.checks.clone().unwrap();
    let lines: Vec<&str> = checks.list.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(lines, ["npm test", "npm run e2e"]);
    assert_eq!(checks.list[0].id, test_id);
    assert_eq!(checks.list[0].name.as_deref(), Some("npm test"), "its name stays");
    let asked = asked_with(&log, &nodus_actions::change_system_prompt());
    assert!(
        asked[0]
            .last()
            .unwrap()
            .starts_with("Change the checks of the rail “Building”. The user wrote:\n\ndrop lint and the agent check\n\nIts checks now:\n- command: npm run lint\n")
    );
    // A failure says so, and an answer with nothing takes them all away.
    std::fs::write(
        log.join("answer.json"),
        r#"{"type":"result","is_error":true,"result":"Not logged in"}"#,
    )
    .unwrap();
    let err = rails
        .change_checks(&project.id, &rail.id, "x", false)
        .await
        .unwrap_err();
    assert_eq!(err.message(), "Claude couldn’t change the checks: Not logged in");
    answer_with(&log, json!({ "before": "", "checks": [], "ci": false, "from": "" }));
    let set = rails
        .change_checks(&project.id, &rail.id, "no checks", false)
        .await
        .unwrap();
    assert_eq!(set.rail.checks, None);
    world.stop(nodus).await;
}

/// 28 CHECK-088: a reported ticket's check that couldn't run has Claude
/// fix the rail's Before line (the stand-in's answer), applied as one step
/// that glows. CHECK-144: the line is Claude's, so the run waits for the
/// user; once they allow it, the run goes again with it, no try spent: the
/// ticket is done. One that still can't run after the fix needs the user,
/// still with no try spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_claude_fixes_the_setup_of_a_check_that_couldnt_run() {
    use nodus_core::domain::{CheckEnd, CheckState, Event, TicketStatus};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    std::fs::write(repo.join("README.md"), "shop\n").unwrap();
    git(&repo, &["add", "-A"]).await;
    git(&repo, &["commit", "-qm", "First"]).await;
    let config = json!({ "projects": { repo.to_string_lossy(): { "hasTrustDialogAccepted": true } } });
    std::fs::write(world.home.join(".claude.json"), config.to_string()).unwrap();
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let mut events = Events::new(&nodus);
    let rails = nodus.rails();
    let rail = rails.create(&project.id, None, None).await.unwrap();
    // `./tool.sh` isn't there until something sets it up.
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [
            { "id": "", "kind": "command", "text": "test -f notes.txt" },
            { "id": "", "kind": "command", "text": "./tool.sh" }
        ] }
    }))
    .unwrap();
    rails.change(&project.id, &rail.id, &patch).await.unwrap();
    let ticket = rails
        .add_ticket(
            &project.id,
            &rail.id,
            &new_ticket("Notes", "Write notes.txt.", &[], &[]),
        )
        .await
        .unwrap();
    let working = ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    let session = working.sessions[0].clone();
    let log = world.root().join("log");
    let set_up = "printf '#!/bin/sh\\necho tool ready\\n' > tool.sh && chmod +x tool.sh";
    answer_with(
        &log,
        json!({ "setup": ["./tool.sh"], "before": set_up, "why": "tool.sh wasn’t there: the Before line makes it." }),
    );
    report_done(&world, &nodus, &project.id, &ticket.id, Some("notes.txt")).await;

    // The fix lands on the rail as one step, for the window to glow.
    let fixed = events.until(|e| matches!(e, Event::RailSetupFixed { .. })).await;
    let Event::RailSetupFixed { rail_id, change, .. } = fixed else {
        unreachable!()
    };
    assert_eq!(rail_id, rail.id);
    assert_eq!(change["rails"][0][0]["checks"]["before"], Value::Null);
    assert_eq!(change["rails"][0][1]["checks"]["before"], set_up);
    assert_eq!(change["rails"][0][1]["checks"]["beforeWaiting"], true);
    // CHECK-144: the run waits for the user to allow Claude's line, with
    // Claude's why, and nothing more of it runs.
    let waits = ticket_until(&nodus, &project.id, &ticket.id, |t| {
        t.check_run.as_ref().is_some_and(|r| r.waits_for_you)
    })
    .await;
    assert_eq!(waits.status, TicketStatus::Checking);
    let before = waits.check_run.unwrap().before.expect("the fixed Before line");
    assert_eq!(
        (before.text.as_str(), before.state, before.reason.as_deref()),
        (
            set_up,
            CheckState::Pending,
            Some("tool.sh wasn’t there: the Before line makes it.")
        )
    );
    let worktree = PathBuf::from(&waits.worktree.unwrap().path);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!worktree.join("tool.sh").exists(), "Claude's line didn't run");
    allow_checks(&nodus, &project.id, &rail.id).await;
    // Done on its first try: its session was never sent back (a done
    // ticket's tries go back to 0, RAIL-065).
    let done = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::Done).await;
    let run = done.check_run.clone().unwrap();
    assert_eq!((run.end, run.fixing), (Some(CheckEnd::Passed), false));
    let before = run.before.clone().expect("the fixed Before line ran");
    assert_eq!((before.text.as_str(), before.state), (set_up, CheckState::Passed));
    assert!(run.steps.iter().all(|s| s.state == CheckState::Passed), "{run:?}");
    assert_eq!(
        rails_now(&nodus, &project.id).await[0]
            .checks
            .as_ref()
            .unwrap()
            .before
            .as_deref(),
        Some(set_up)
    );
    // CHECK-088: Claude heard what couldn't run, in the ticket's worktree.
    let asked = asked_with(&log, nodus_actions::FIX_SYSTEM_PROMPT);
    assert_eq!(asked.len(), 1);
    let prompt = asked[0].last().unwrap();
    assert!(
        prompt.starts_with(
            "The rail “Rail”. It has no Before line.\n\n./tool.sh: `./tool.sh` couldn’t start (exit code 127). Its last lines:\n```\n"
        ),
        "{prompt}"
    );
    assert!(prompt.contains("tool.sh"), "{prompt}");
    // No try spent: its session was never sent back.
    assert_eq!(runs(&world, &session, 1).await.len(), 1);

    // A check the fix doesn't help still can't run: the user's, no try spent.
    let patch: nodus_core::RailPatch = serde_json::from_value(json!({
        "checks": { "list": [{ "id": "", "kind": "command", "text": "./missing.sh" }], "before": "true" }
    }))
    .unwrap();
    let other = rails.create(&project.id, None, None).await.unwrap();
    rails.change(&project.id, &other.id, &patch).await.unwrap();
    let ticket = rails
        .add_ticket(&project.id, &other.id, &new_ticket("More", "Write more.txt.", &[], &[]))
        .await
        .unwrap();
    ticket_until(&nodus, &project.id, &ticket.id, |t| !t.sessions.is_empty()).await;
    answer_with(
        &log,
        json!({ "setup": ["./missing.sh"], "before": "echo set up", "why": "It wants setting up." }),
    );
    report_done(&world, &nodus, &project.id, &ticket.id, Some("more.txt")).await;
    ticket_until(&nodus, &project.id, &ticket.id, |t| {
        t.check_run.as_ref().is_some_and(|r| r.waits_for_you)
    })
    .await;
    allow_checks(&nodus, &project.id, &other.id).await;
    let needs = ticket_until(&nodus, &project.id, &ticket.id, |t| t.status == TicketStatus::NeedsYou).await;
    assert_eq!(
        (needs.tries, needs.reason.as_deref()),
        (1, Some("Checks couldn’t run: ./missing.sh"))
    );
    let run = needs.check_run.unwrap();
    assert_eq!(run.end, Some(CheckEnd::CouldntRun));
    assert_eq!(
        run.before.as_ref().map(|b| (b.text.as_str(), b.state)),
        Some(("echo set up", CheckState::Passed))
    );
    assert_eq!(
        (run.steps[0].state, run.steps[0].exit),
        (CheckState::CouldntRun, Some(127))
    );
    // Once a run: the first, and the run after the user allowed the line.
    assert_eq!(asked_with(&log, nodus_actions::FIX_SYSTEM_PROMPT).len(), 3);
    world.stop(nodus).await;
}

/// 28 CHECK-143: the user allows a rail's checks, as the checks menu's
/// `Allow` does: `rails:change` with nothing waiting.
async fn allow_checks(nodus: &Nodus, project_id: &str, rail_id: &str) {
    let rail = rails_now(nodus, project_id)
        .await
        .into_iter()
        .find(|r| r.id == rail_id)
        .unwrap();
    let patch = nodus_core::RailPatch {
        checks: Some(Some(nodus_board::rails::checks::allowed(&rail.checks.unwrap()))),
        ..Default::default()
    };
    nodus.rails().change(project_id, rail_id, &patch).await.unwrap();
}

/// The prompts of the guessing runs (RAIL-180) the stand-in saw, sorted,
/// each run checked to be on Haiku.
fn guess_prompts(log: &Path) -> Vec<String> {
    let mut prompts = Vec::new();
    for entry in std::fs::read_dir(log).unwrap() {
        let path = entry.unwrap().path();
        if !path.file_name().unwrap().to_string_lossy().starts_with("p-argv.") {
            continue;
        }
        let args = std::fs::read_to_string(&path).unwrap();
        let args: Vec<&str> = args.trim_end_matches('\0').split('\0').collect();
        if args
            .iter()
            .any(|a| a.starts_with("You guess what a rail on Nodus could do."))
        {
            assert_eq!(&args[..3], ["-p", "--model", "haiku"]);
            prompts.push(args.last().unwrap().to_string());
        }
    }
    prompts.sort();
    prompts
}

/// RAIL-179…RAIL-181: Claude's guesses at what a rail could do, and at the
/// rail after one, from a headless `claude -p` on Haiku told the board's
/// rails; kept so they aren't asked for twice, one run shared by two asks,
/// a failure kept, and the board's rails changing asking again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rails_guess_what_a_rail_could_do() {
    use nodus_core::domain::RailProcessor;
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let rails = nodus.rails();
    let building = named_rail(&nodus, &project.id, "Building", 3.0, RailProcessor::Fresh).await;
    let rail = rails.create(&project.id, None, None).await.unwrap();
    let log = world.root().join("log");
    let (answer, delay) = (log.join("answer.json"), log.join("answer.delay"));

    let err = rails.suggest(&project.id, "gone", false).await.unwrap_err();
    assert_eq!((err.channel, err.message()), ("rails:suggest", "That rail is gone"));

    // RAIL-180: a failure gives no guesses, and is kept for 60 s (RAIL-181).
    std::fs::write(&answer, r#"{"type":"result","is_error":true,"result":"Not logged in"}"#).unwrap();
    let err = rails.suggest(&project.id, &rail.id, false).await.unwrap_err();
    assert_eq!(err.message(), "Not logged in");
    std::fs::write(
        &answer,
        r#"{"type":"result","is_error":false,"result":"","structured_output":{"guesses":[{"label":"Review the PRs","sentence":"Review each pull request from Building, fix what you find and approve it."},{"label":"review the PRs","sentence":"Review them again."},{"label":"Release","sentence":"Tag a release once a week."},{"label":"Fix CI","sentence":"Fix what breaks the build."},{"label":"Docs","sentence":"Write the docs."}]}}"#,
    )
    .unwrap();
    let err = rails.suggest(&project.id, &rail.id, false).await.unwrap_err();
    assert_eq!(err.message(), "Not logged in");
    // Its own guesses, told the board's other rails.
    assert_eq!(
        guess_prompts(&log),
        [
            "Guess what the new rail “Rail” could do.\n\nThe board’s rails:\n- Building: a fresh session for each ticket, 3 at a time, simple."
        ]
    );

    // RAIL-179: the rail after Building, told every rail.
    let next = rails.suggest(&project.id, &building.id, true).await.unwrap();
    let labels: Vec<&str> = next.guesses.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, ["Review the PRs", "Release", "Fix CI"]);
    assert_eq!(
        next.guesses[0].sentence,
        "Review each pull request from Building, fix what you find and approve it."
    );
    let prompts = guess_prompts(&log);
    assert_eq!(prompts.len(), 2);
    assert!(prompts.contains(&"Guess the rail that comes after “Building”: its finished tickets go on to it.\n\nThe board’s rails:\n- Building: a fresh session for each ticket, 3 at a time, simple.\n- Rail: a fresh session for each ticket, 2 at a time, simple.".to_owned()));
    // The answer as the wire carries it.
    assert_eq!(
        serde_json::to_value(&next).unwrap()["guesses"][1],
        json!({ "label": "Release", "sentence": "Tag a release once a week." })
    );

    // RAIL-181: asked again, or once the rail moved, it's given at once.
    let moved = nodus_core::RailPatch {
        x: Some(1400.0),
        y: Some(900.0),
        ..Default::default()
    };
    rails.change(&project.id, &building.id, &moved).await.unwrap();
    assert_eq!(rails.suggest(&project.id, &building.id, true).await.unwrap(), next);
    assert_eq!(guess_prompts(&log).len(), 2);

    // The board's rails changed: asked again, two asks sharing one run.
    let job = nodus_core::RailPatch {
        job: Some("Build what the ticket says.".into()),
        ..Default::default()
    };
    rails.change(&project.id, &building.id, &job).await.unwrap();
    std::fs::write(&delay, "2").unwrap();
    let (one, two) = tokio::join!(
        rails.suggest(&project.id, &rail.id, false),
        rails.suggest(&project.id, &rail.id, false)
    );
    std::fs::remove_file(&delay).unwrap();
    assert_eq!(one.unwrap(), next);
    assert_eq!(two.unwrap(), next);
    let prompts = guess_prompts(&log);
    assert_eq!(prompts.len(), 3);
    assert!(prompts.contains(&"Guess what the new rail “Rail” could do.\n\nThe board’s rails:\n- Building: a fresh session for each ticket, 3 at a time, simple. Job: Build what the ticket says.".to_owned()));
    world.stop(nodus).await;
}

/// DOC-080…DOC-083, DOC-093, DOC-100, DOC-027: a doc's own Claude starts on
/// the first ask with its playbook, takes the next one typed in, is resumed
/// once stopped (so it remembers), queues what's asked while it works,
/// makes the changes read meanwhile its own, and goes with its doc.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docs_claude_starts_on_the_first_ask_and_is_resumed_after() {
    use nodus_core::domain::{DOC_BY_CLAUDE, DOC_BY_EDITOR, DocAsk, DocChip};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("billing").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    let text = "# Billing\n\n## Goals\n\nCharge teams by seat.\n\n/";
    std::fs::write(repo.join("docs/billing.md"), format!("{text}\n")).unwrap();
    let docs = nodus.docs();
    let doc = docs
        .put(&project.id, "docs/billing.md", 900.0, 900.0, None)
        .await
        .unwrap()
        .doc;
    nodus.board().load(&project.id).await.unwrap();
    let mut events = Events::new(&nodus);

    // DOC-081: the first ask starts it, on that ask, with its playbook.
    let start = text.find("Charge").unwrap();
    let selection = DocAsk::Selection {
        start,
        end: start + "Charge teams by seat.".len(),
        text: DocChip::Shorter.ask().into(),
    };
    docs.ask(&project.id, &doc.id, &selection, text).await.unwrap();
    let id = nodus.board().load(&project.id).await.unwrap().docs[0]
        .session_id
        .clone()
        .expect("its Claude");
    events.printed(&id, "stand-in ready").await;
    let argv = &runs(&world, &id, 1).await[0];
    assert!(has_pair(argv, "--session-id", &id), "{argv:?}");
    assert!(has_pair(argv, "--permission-mode", "auto"));
    let system = &argv[argv.iter().position(|a| a == "--append-system-prompt").unwrap() + 1];
    assert!(system.starts_with("You are the Claude of one doc on the user's Nodus board: docs/billing.md,"));
    assert_eq!(
        argv[argv.len() - 1],
        "[Nodus] The user asks about docs/billing.md, line 5, where they selected:\n\n> Charge teams by seat.\n\nMake it shorter; keep what it says."
    );
    // DOC-002, DOC-083: its node says whose it is; it runs in the background.
    let board = nodus.board().load(&project.id).await.unwrap();
    let node = &board.cards.iter().find(|c| c.node.session_id == id).unwrap().node;
    assert_eq!(node.doc_of().as_deref(), Some(doc.id.as_str()));
    assert_eq!(node.title.as_deref(), Some("docs/billing.md’s Claude"));
    let stats = nodus.projects().stats().await;
    assert_eq!(
        (stats[&project.id].running.background, stats[&project.id].active),
        (1, 0)
    );
    // docs:claude gives the one it has.
    assert_eq!(docs.claude(&project.id, &doc.id).await.unwrap(), id);

    // DOC-100: what changes in the file while it works (from its start on
    // the ask) is its Claude's.
    let (port, token) = hook_target(&world.env_of(&id));
    assert!(events.seen.contains(&Event::Status {
        session_id: id.clone(),
        status: SessionStatus::Working,
        live: true,
    }));
    std::fs::write(repo.join("docs/billing.md"), "# Billing\n\nSeat pricing.\n\n/\n").unwrap();
    let by = |e: &Event| match e {
        Event::DocFile { by, .. } => Some(by.clone()),
        _ => None,
    };
    let told = events.until(|e| by(e).is_some()).await;
    assert_eq!(by(&told).as_deref(), Some(DOC_BY_CLAUDE));

    // DOC-081: asked while it works, the ask waits for its turn to end.
    let write = DocAsk::Write {
        line: 5,
        text: DocChip::Risks.ask().into(),
    };
    let now = "# Billing\n\nSeat pricing.\n\n/";
    let asked = docs.ask(&project.id, &doc.id, &write, now).await.unwrap();
    assert_eq!((asked.session_id.as_str(), asked.queued), (id.as_str(), true));
    let queued = nodus.sessions().queue(&id);
    assert_eq!(queued.len(), 1);
    assert!(
        queued[0]
            .text
            .contains("at line 5, which holds only “/”, under the heading “Billing”")
    );
    nodus.sessions().set_queue(&id, vec![]).await.unwrap();

    // Done, it's typed in at its prompt.
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.status(&id, SessionStatus::Done, true).await;
    assert!(!docs.ask(&project.id, &doc.id, &write, now).await.unwrap().queued);
    events.printed(&id, "Write a short section on the risks.").await;
    // A change read well after its turn ended is the editor's.
    tokio::time::sleep(Duration::from_millis(1700)).await;
    std::fs::write(repo.join("docs/billing.md"), "# Billing\n\nSeats.\n\n/\n").unwrap();
    let told = events.until(|e| by(e).is_some()).await;
    assert_eq!(by(&told).as_deref(), Some(DOC_BY_EDITOR));

    // DOC-083: it can't archive itself.
    let err = tool(port, &token, &id, "archive_self", json!({})).await.unwrap_err();
    assert_eq!(err, "A doc’s Claude stays with its doc; removing the doc stops it");

    // DOC-080: stopped, the next ask resumes its conversation.
    nodus.sessions().kill(&id).await;
    write_transcript(
        &world.home,
        &project,
        &id,
        &[
            transcript_line("user", "[Nodus] The user asks about docs/billing.md", 1),
            transcript_line("assistant", "Made it shorter.", 2),
        ],
    );
    let again = DocAsk::Selection {
        start: 0,
        end: "# Billing".len(),
        text: "What did I ask you before?".into(),
    };
    docs.ask(&project.id, &doc.id, &again, "# Billing\n\nSeats.\n\n/")
        .await
        .unwrap();
    // The runs' logs aren't in the order they ran.
    let all = runs(&world, &id, 2).await;
    let argv = all
        .iter()
        .find(|a| has_pair(a, "--resume", &id))
        .unwrap_or_else(|| panic!("no resume: {all:?}"));
    assert!(argv.iter().any(|a| a.starts_with("You are the Claude of one doc")));
    assert!(argv[argv.len() - 1].ends_with("What did I ask you before?"));
    assert_eq!(
        docs.claude_words(&project.id, &doc.id).as_deref(),
        Some("Made it shorter.")
    );

    // DOC-081: opened before anything's asked, a doc's Claude starts idle.
    std::fs::write(repo.join("docs/plan.md"), "# Plan\n").unwrap();
    let plan = docs
        .put(&project.id, "docs/plan.md", 1400.0, 900.0, None)
        .await
        .unwrap()
        .doc;
    let idle = docs.claude(&project.id, &plan.id).await.unwrap();
    let argv = &runs(&world, &idle, 1).await[0];
    assert!(argv.iter().any(|a| a.contains("board: docs/plan.md,")));
    assert!(!argv.iter().any(|a| a.starts_with("[Nodus]")), "no prompt: {argv:?}");
    let nothing = DocAsk::Write {
        line: 1,
        text: " ".into(),
    };
    let err = docs.ask(&project.id, &plan.id, &nothing, "# Plan").await.unwrap_err();
    assert_eq!(err.message(), "Say what its Claude should do");

    // DOC-027: removing the doc stops its Claude and takes its node off.
    let mut events = Events::new(&nodus);
    docs.remove(&project.id, std::slice::from_ref(&plan.id)).await.unwrap();
    events
        .until(|e| matches!(e, Event::PtyExit { session_id, .. } if *session_id == idle))
        .await;
    let board = nodus.board().load(&project.id).await.unwrap();
    assert!(board.cards.iter().all(|c| c.node.session_id != idle));
    assert!(board.cards.iter().any(|c| c.node.session_id == id));
    world.stop(nodus).await;
}

/// DOC-130…DOC-134: a session writes a doc with create_doc, through the
/// host, and its card goes up beside the session's own; written again, the
/// same card is shown, and the window hears the change was the session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_writes_a_doc_and_its_card_goes_up_beside_it() {
    let world = World::new().await;
    let nodus = world.start().await;
    let project = plain_project(&world, &nodus, "shop").await;
    let mut events = Events::new(&nodus);
    let writer = nodus
        .sessions()
        .create(&project.id, &CreateSessionOptions::default())
        .await
        .unwrap()
        .node
        .session_id;
    events.printed(&writer, "stand-in ready").await;
    let (port, token) = hook_target(&world.env_of(&writer));
    let path = "docs/work/billing/spec.md";
    let made = tool(
        port,
        &token,
        &writer,
        "create_doc",
        json!({ "path": path, "markdown": "# Billing spec\n\nWhat it does." }),
    )
    .await
    .unwrap();
    assert_eq!(made["card"], "new");
    let doc_id = made["doc_id"].as_str().unwrap().to_owned();
    let file = world.root().join("shop").join(path);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# Billing spec\n\nWhat it does.\n"
    );
    events
        .until(|e| matches!(e, Event::BoardChanged { project_id } if *project_id == project.id))
        .await;

    // DOC-133, DOC-134: beside its card, titled from the file.
    let listed = tool(port, &token, &writer, "list_board", json!({})).await.unwrap();
    let card = listed["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["this_session"] == true)
        .unwrap()
        .clone();
    let doc = &listed["docs"][0];
    assert_eq!(
        (doc["id"].as_str(), doc["title"].as_str(), doc["role"].as_str()),
        (Some(doc_id.as_str()), Some("Billing spec"), Some("spec"))
    );
    assert_eq!(doc["yours"], true);
    // Right of it, or left where the dock is right of a new board's card.
    let n = |v: &Value, k: &str| v[k].as_f64().unwrap();
    let right = n(&card, "x") + n(&card, "w") + 32.0;
    let left = n(&card, "x") - 32.0 - n(doc, "w");
    assert!(
        (n(doc, "x") == right || n(doc, "x") == left) && n(doc, "y") == n(&card, "y"),
        "{doc} beside {card}"
    );

    // DOC-130, DOC-053: written again, the card that's there is shown, and
    // the change is told as the session's.
    let again = tool(
        port,
        &token,
        &writer,
        "create_doc",
        json!({ "path": path, "markdown": "# Billing spec\n\n## Criteria\n\n- One\n", "replace": true }),
    )
    .await
    .unwrap();
    assert_eq!(again, json!({ "doc_id": doc_id, "path": path, "card": "existing" }));
    let changed = events
        .until(|e| matches!(e, Event::DocFile { doc_id: d, .. } if *d == doc_id))
        .await;
    assert!(
        matches!(&changed, Event::DocFile { by, file, .. } if *by == writer && file.text.contains("## Criteria")),
        "{changed:?}"
    );
    events
        .until(|e| matches!(e, Event::DocShown { doc_id: d, .. } if *d == doc_id))
        .await;
    let listed = tool(port, &token, &writer, "list_board", json!({})).await.unwrap();
    assert_eq!(listed["docs"].as_array().unwrap().len(), 1);
    assert_eq!(
        tool(port, &token, &writer, "open_doc", json!({ "path": path }))
            .await
            .unwrap()["card"],
        "existing"
    );
    world.stop(nodus).await;
}

/// DOC-110…DOC-116: comments are kept with the board, never in the file; one
/// that mentions @Claude sends its doc's Claude the thread, which answers
/// with reply_to_comment, or with its last words when its turn ends without.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_comment_that_mentions_claude_gets_its_reply_in_the_thread() {
    use nodus_core::domain::{DocAnchor, DocAsk, DocBy};
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("billing").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    let text = "# Billing\n\n## Goals\n\nCharge teams by seat.";
    std::fs::write(repo.join("docs/billing.md"), format!("{text}\n")).unwrap();
    let docs = nodus.docs();
    let doc = docs
        .put(&project.id, "docs/billing.md", 900.0, 900.0, None)
        .await
        .unwrap()
        .doc;
    nodus.board().load(&project.id).await.unwrap();
    let mut events = Events::new(&nodus);

    // DOC-110, DOC-112: kept with the board, not in the file.
    let at = text.find("teams").unwrap();
    let anchor = DocAnchor::of_selection(text, at..at + "teams".len()).unwrap();
    let comment = docs
        .comment(&project.id, &doc.id, &anchor, "@Claude per seat or per team?")
        .await
        .unwrap();
    let board = nodus.board().load(&project.id).await.unwrap();
    assert_eq!(board.docs[0].comments, std::slice::from_ref(&comment));
    assert_eq!(
        std::fs::read_to_string(repo.join("docs/billing.md")).unwrap(),
        format!("{text}\n")
    );
    let err = docs.comment(&project.id, "gone", &anchor, "x").await.unwrap_err();
    assert_eq!(err.message(), "That doc is gone");

    // DOC-113: the thread goes to its Claude, which starts on it.
    let ask = DocAsk::Comment {
        comment_id: comment.id.clone(),
    };
    let asked = docs.ask(&project.id, &doc.id, &ask, text).await.unwrap();
    let id = asked.session_id.clone();
    assert_eq!(docs.awaiting(&project.id, &doc.id), std::slice::from_ref(&comment.id));
    events.printed(&id, "stand-in ready").await;
    let argv = &runs(&world, &id, 1).await[0];
    assert_eq!(
        argv[argv.len() - 1],
        format!(
            "[Nodus] A comment on docs/billing.md, id {}, on “teams” (line 5):\n\nYou: @Claude per seat or per team?\n\nAnswer it with reply_to_comment. Change the doc only if it asks you to.",
            comment.id
        )
    );
    let system = &argv[argv.iter().position(|a| a == "--append-system-prompt").unwrap() + 1];
    assert!(system.contains("Answer a comment with reply_to_comment."));

    // DOC-115: it has the tool, and answers in the thread.
    let (port, token) = hook_target(&world.env_of(&id));
    let listed = mcp(
        port,
        &token,
        &id,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names.last(), Some(&"reply_to_comment"));
    let replied = tool(
        port,
        &token,
        &id,
        "reply_to_comment",
        json!({ "comment_id": comment.id, "text": "Per seat: line 5 says so." }),
    )
    .await
    .unwrap();
    assert_eq!(replied, json!({ "ok": true }));
    assert!(docs.awaiting(&project.id, &doc.id).is_empty(), "answered");
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.status(&id, SessionStatus::Done, true).await;

    // A reply that asks again, whose turn ends without reply_to_comment: its
    // last words become the reply. The board tells the time in whole
    // milliseconds: past the one Claude replied in, as a person's reply is.
    tokio::time::sleep(Duration::from_millis(5)).await;
    docs.reply(&project.id, &doc.id, &comment.id, "@Claude say so up top")
        .await
        .unwrap();
    assert!(!docs.ask(&project.id, &doc.id, &ask, text).await.unwrap().queued);
    events.printed(&id, "You: @Claude say so up top").await;
    hook(port, &token, &id, "UserPromptSubmit", &json!({ "prompt": "x" })).await;
    events.status(&id, SessionStatus::Working, true).await;
    write_transcript(
        &world.home,
        &project,
        &id,
        &[
            transcript_line("user", "[Nodus] A comment on docs/billing.md", 1),
            transcript_line("assistant", "Added a line on seats to the intro.", 2),
        ],
    );
    hook(port, &token, &id, "Stop", &json!({})).await;
    events.status(&id, SessionStatus::Done, true).await;
    events
        .until(|e| matches!(e, Event::BoardChanged { project_id } if *project_id == project.id))
        .await;
    let thread = nodus.board().load(&project.id).await.unwrap().docs[0].comments[0].clone();
    let said: Vec<(DocBy, &str)> = thread.replies.iter().map(|r| (r.by, r.text.as_str())).collect();
    assert_eq!(
        said,
        [
            (DocBy::Claude, "Per seat: line 5 says so."),
            (DocBy::You, "@Claude say so up top"),
            (DocBy::Claude, "Added a line on seats to the intro."),
        ]
    );
    assert!(docs.awaiting(&project.id, &doc.id).is_empty());

    // DOC-114: saved, a thread's line follows its words.
    let moved = format!("# Billing\n\nIntro.\n\n{}", &text["# Billing\n\n".len()..]);
    docs.save(&project.id, &doc.id, &moved, text).await.unwrap();
    let thread = nodus.board().load(&project.id).await.unwrap().docs[0].comments[0].clone();
    assert_eq!(thread.anchor.line, 7);

    // DOC-116: resolved, it goes.
    docs.resolve(&project.id, &doc.id, &comment.id).await.unwrap();
    assert!(
        nodus.board().load(&project.id).await.unwrap().docs[0]
            .comments
            .is_empty()
    );
    let err = docs.resolve(&project.id, &doc.id, &comment.id).await.unwrap_err();
    assert_eq!(err.message(), "That comment is gone");

    world.stop(nodus).await;
}

/// 29 USAGE-134, USAGE-136: an automation's run and a goal's check-in that
/// the app's own schedules started count as yours, `via: schedule`, on a
/// laptop board, once each has gone; nothing counts before they're due.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_134_136_schedules_that_ran_in_the_app_count_as_yours() {
    let world = World::new().await;
    let nodus = world.start().await;
    let repo = world.repo("shop").await;
    let project = nodus
        .projects()
        .add(Some(repo.to_string_lossy().into_owned()))
        .await
        .unwrap()
        .unwrap();
    let action = json!({
        "id": "a1", "name": "PR sweep", "icon": "git-pull-request", "description": "", "prompt": "Sum up the PRs.",
        "schedule": { "words": "every 2 hours", "every": 120 }
    });
    nodus.actions().save(&project.id, &action).await.unwrap();
    let goal = nodus
        .goals()
        .create(&project.id, &json!({ "mission": "Get the tests green", "every": 60 }))
        .await
        .unwrap();
    // Its session stopped, so its work doesn't hold the check-in back.
    nodus.sessions().stop(std::slice::from_ref(&goal.session_id)).await;
    let scheduled =
        |tap: &Recorded| -> Vec<Use> { tap.take().into_iter().filter(|u| u.via == Via::Schedule).collect() };
    nodus.run_due_schedules().await;
    nodus.run_due_goals().await;
    assert_eq!(scheduled(&world.tap), [], "neither is due yet");

    // Both made due, as a day away would make them, and the app opened again.
    nodus.shutdown();
    drop(nodus);
    let file = world.user_data.join("state.json");
    let mut state: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let board = &mut state["boards"][&project.id];
    let handled = board["tiles"]["a1"]["handled"].as_f64().unwrap();
    board["tiles"]["a1"]["handled"] = json!(handled - 86_400_000.0);
    board["goals"][&goal.id]["nextAt"] = json!(handled - 60_000.0);
    std::fs::write(&file, state.to_string()).unwrap();
    let nodus = world.start().await;
    nodus.run_due_schedules().await;
    nodus.run_due_goals().await;
    let yours = |feature| Use {
        feature,
        via: Via::Schedule,
        kind: None,
        by: By::You,
        board: Board::Laptop,
    };
    assert_eq!(
        scheduled(&world.tap),
        [yours(Feature::AutomationRun), yours(Feature::GoalCheckIn)]
    );
    world.stop(nodus).await;
}
