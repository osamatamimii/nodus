//! The fake machine itself (27 MOB-197), which `main.rs` runs and
//! `tests/machine.rs` starts and stops: a board machine's hello, its proof
//! (SRV-030) and its WebSocket, answering from a fixtures folder.
//!
//! ```text
//! <fixtures>/hello.json                               what GET /api/hello answers (nodus_wire::Hello)
//! <fixtures>/events.json                              events sent as each socket opens (nodus_domain::Event[]), if any
//! <fixtures>/answers/<group>/<name>.json              a call's answer: `projects:list` → answers/projects/list.json
//! <fixtures>/answers/<group>/<name>/<projectId>.json  one project's answer, before the one for all: `board:load`
//! <fixtures>/chats/<sessionId>.jsonl                  a session's transcript, which `session:chat` reads in chunks
//! <fixtures>/files/<id>.html                         a view's page as a machine serves it, for GET /api/files/<id>
//! <fixtures>/files/<name>.png                         a board picture (a picture shape's `image`), for GET /api/files/<name>
//! <fixtures>/screens/<sessionId>.ansi                 a session's terminal output at 100 × 30, for session:open
//! <fixtures>/states/<state>/…                         a state of its own: each file it has stands in for one above
//! ```
//!
//! Answers are read on each call, so a test can change one as it runs. `watch`
//! answers null, and a call with no answer fails in the fake machine's words.
//! Every call is appended to the record file, when there is one, as a JSON
//! line `{ "call", "args" }`, and kept by the machine that had it, for
//! `GET /fake/calls`.
//!
//! What a phone sends a session lands as it would on a Mac (27 S12): it keeps
//! each session's queue and turn, tells every open socket with `queue` and
//! `status` events, and answers `session:queue` and `board:load` with them.
//!
//! ```text
//! session:queue      the session's queue: as the state's `queue` events had it, until the phone changes it
//! session:enqueue    → the prompt, queued after the others
//! session:set-queue  the session's queue replaced
//! session:send       null, and Claude works: `working`, running
//! session:write      null; Esc in it ends a turn: `done`, still running; into a dialog, answers it (below)
//! session:open       the session's screen (MOB-145), as a machine sends it: its size first (`pty-size`),
//!                    then the answer, its replay half the screen, then the rest as `pty-data`; running
//! views:call        a page's `submit`: null, kept for the test (CHAT-031)
//! ```
//!
//! One line from the phone (27 S15) starts a session as a Mac or a server
//! would, and a stand-in for Claude guesses where it goes:
//!
//! ```text
//! capture:guess      the first project the phone sent whose name the line has (any case), "It names <name>.";
//!                    else no project and why, as a machine says it (MOB-073)
//! session:create     → its card, at the spot asked, its title the prompt's first line, and Claude working; it's
//!                    on its project's board:load from then on, and its chat is the prompt. A prompt with
//!                    `CANT-START` in it fails, in the machine's words, and nothing is made (MOB-165)
//! board:save-note    null
//! ```
//!
//! An iPad's changes to a board (27 S18) are kept as a machine keeps them,
//! a patch per thing (SRV-184): `board:load` answers with them from then
//! on, and every open socket hears `board-changed` after each (SRV-186).
//!
//! ```text
//! board:save-nodes     each card's fields patched (`null` clears one); an archived card leaves its frame
//! board:save-note      the note, put in or replaced by id; also board:save-shapes, board:save-links,
//!                      board:save-section and board:add-ink, a list of each
//! board:remove-notes   the notes gone, and the links they held; also board:remove-shapes, with its
//!                      links, board:remove-links, board:remove-ink, and board:remove-section, whose
//!                      cards leave it
//! views:save           the view's x, y, w and h
//! rails:change         the rail's x and y
//! ```
//!
//! A ticket that needs you is settled from the phone (27 S16) as a machine
//! settles it, and kept so from then on: `board:load` has it as it is now,
//! `needs:list` no longer lists it, and every open socket hears
//! `board-changed` and `needs`:
//!
//! ```text
//! rails:retry        null; it's `working` on a second try and its session works, or `waiting` with no session
//! rails:mark-done    → the ticket, done; an arrow that moves tickets on from its rail moves it there, `waiting`
//! ```
//!
//! Keys written into a session whose screen shows a dialog answer it: the
//! screen clears to Claude's next lines, and Claude works (Esc: its turn
//! ends). The answered screen is what the session replays from then on.
//!
//! A board's call (27 S19) is joined on `/api/call` as on a server
//! (SRV-188…SRV-192), proved first, but with no UDP offer, so the audio
//! stays on the call socket. Who's in starts as the state's `call` events
//! have it; the phone joining, leaving, closing its call socket and saying
//! it's prompting change it, and every open socket hears `call`. Each
//! control is recorded as a call, and the audio frames are counted:
//!
//! ```text
//! call:join       { project } → joined, as `octo` on the device `d-phone`, in the lowest free slot; an unknown
//!                 project is refused, `Unknown project <id>`
//! call:leave      {} → left
//! call:prompting  { on }: the roster says it
//! ```
//!
//! It answers from one state at a time: the fixtures as they are, or one of
//! `states/` (`--state`, a spare's `?state=`, or `POST /fake/state`). With
//! live times ([`Fixtures::live_times`]), every time it sends is moved on by
//! as long as it's been since [`FIXTURES_NOW`], when the fixtures happen, so
//! a need from 12 minutes before then has waited 12 minutes now.
//!
//! It pairs phones as a Mac or a server does (MOB-011…MOB-022), and has a few
//! routes of its own for tests, outside the wire:
//!
//! ```text
//! GET  /fake/calls                      the calls this machine had, not its spares', one JSON line each
//! GET  /fake/call-audio                 → { frames }: the audio frames its call sockets were sent
//! GET  /fake/pair-link[?as=mac|server]  a pairing link with a fresh code, as text: nodus://pair#…
//! POST /api/pair/redeem                 { code, deviceName, platform } → { token }, a token it takes from then on
//! POST /fake/spare[?state=<state>]      → { url }: another fake machine on a free port, with tokens of its own
//! POST /fake/state[?name=<state>]       answers from that state from now on (no name: the fixtures as they
//!                                       are), forgets what the phone changed, and sends every open socket
//!                                       the state's events
//! POST /fake/stop                       stops this one, as a machine that went to sleep
//! ```
//!
//! The link names it as the Mac when its hello says `mac`, else as a server.
//! Each code works once, for 10 minutes. A redeem is recorded as the call
//! `pair:redeem`, with the phone's name and platform but not the code.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt as _, StreamExt as _};
use nodus_domain::{CallPerson, CallRoster, Event, Need, QueuedPrompt, SessionStatus};
use nodus_transcripts::chat::{CHAT_CHUNK_BYTES, read_chunk};
use nodus_views::VIEW_CSP;
use nodus_wire::{
    Answer, CALL_PATH, CallControl, CallError, CallFrame, CallReply, FILES_PATH, Frame, HELLO_PATH, Hello, HttpError,
    MAX_FRAME, MachineKind, PAIR_LINK_VERSION, PAIR_REDEEM_PATH, PROVE_PATH, PairLink, PairMachine, PairRedeem,
    PairRedeemed, Proof, SOCKET_PATH, hint, proof, secret_hash,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast};
use tokio::task::{AbortHandle, JoinSet};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Message, Utf8Bytes};

/// The token a fake machine takes unless it's told another.
pub const TOKEN: &str = "dev";

/// When the fixtures happen, in ms since the epoch: 9 December 2025, 09:00
/// UTC, `DAY` in tests/fixtures.rs.
pub const FIXTURES_NOW: f64 = 1_765_270_800_000.0;

/// The fields that hold a time, which live times move: a need's `since`, a
/// queued prompt's `at`, a project's or card's `createdAt` and `openedAt`, a
/// transcript's `updatedAt`.
const TIMES: [&str; 6] = ["since", "at", "createdAt", "openedAt", "updatedAt", "archivedAt"];

/// The longest request head it reads, and the longest body.
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;

/// How long a pairing code lives (MOB-012).
const CODE_LIVES: Duration = Duration::from_secs(10 * 60);

/// What a code that's unknown, used or expired gets, in a server's words
/// (MOB-022).
const CODE_GONE: &str = "That code has expired or was used. Show a new one on your Mac.";

/// The size of every screen in the fixtures, as they were recorded.
const SCREEN_SIZE: (f64, f64) = (100.0, 30.0);

/// What a session's screen shows once its dialog is answered: Claude's
/// next lines, on a cleared screen.
/// What `session:create` says for a prompt with `CANT-START` in it.
const CANT_START: &str = "Claude Code isn’t installed on this machine. Install it and try again.";

/// What the stand-in for Claude's guess says when the line names none of
/// the projects (MOB-073).
const NO_GUESS: &str = "Claude couldn’t say where it goes.";

/// `capture:guess` (MOB-071), as a stand-in for Claude: the first project
/// the phone sent whose name the line has, in any case.
fn guess(args: &Value) -> Value {
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let projects = args
        .get("projects")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let named = projects.iter().find(|p| {
        let name = p.get("name").and_then(Value::as_str).unwrap_or_default().to_lowercase();
        !name.is_empty() && text.contains(&name)
    });
    match named {
        Some(project) => json!({
            "projectId": project["id"],
            "why": format!("It names {}.", project["name"].as_str().unwrap_or_default()),
        }),
        None => json!({ "why": NO_GUESS }),
    }
}

const ANSWERED: &str = "\x1b[2J\x1b[H\u{23fa} Bash(python3 -c \"print(6*7)\")\r\n  \u{23bf}  42\r\n";

/// How much of a screen goes in each `pty-data` after the open's replay.
const SCREEN_CHUNK: usize = 1024;

/// The fake machine's routes for tests.
const CALLS_PATH: &str = "/fake/calls";
const CALL_AUDIO_PATH: &str = "/fake/call-audio";
const PAIR_LINK_PATH: &str = "/fake/pair-link";
const SPARE_PATH: &str = "/fake/spare";
const STATE_PATH: &str = "/fake/state";
const STOP_PATH: &str = "/fake/stop";

/// What a fake machine answers from, and with which token.
pub struct Fixtures {
    dir: PathBuf,
    token: String,
    /// The state it answers from: one of `states/`, or the fixtures as
    /// they are.
    state: Mutex<Option<String>>,
    /// How far live times move the fixtures' times, in ms.
    shift: Option<f64>,
    record: Option<Mutex<File>>,
    record_path: Option<PathBuf>,
    /// The calls this machine had, as the record file's lines.
    calls: Mutex<Vec<String>>,
}

impl Fixtures {
    /// Reads `dir`'s hello and events, so a fixture that doesn't fit the
    /// wire fails here, not halfway through a test. `record`, when given,
    /// is a file the calls are appended to.
    pub fn load(dir: &Path, token: &str, record: Option<&Path>) -> io::Result<Self> {
        let file = match record {
            Some(path) => Some(Mutex::new(OpenOptions::new().create(true).append(true).open(path)?)),
            None => None,
        };
        let fixtures = Self {
            dir: dir.to_owned(),
            token: token.to_owned(),
            state: Mutex::new(None),
            shift: None,
            record: file,
            record_path: record.map(Path::to_owned),
            calls: Mutex::new(Vec::new()),
        };
        fixtures.check()?;
        Ok(fixtures)
    }

    /// The same, answering from `state` in `states/`.
    pub fn in_state(self, state: Option<&str>) -> io::Result<Self> {
        self.set_state(state)?;
        Ok(self)
    }

    /// The same, with every time it sends moved on from [`FIXTURES_NOW`] to
    /// now.
    pub fn live_times(mut self) -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        self.shift = Some(now.as_millis() as f64 - FIXTURES_NOW);
        self
    }

    /// The same fixtures again, for a spare machine, with the same record
    /// file, in `state`. With live times, its times are now as it starts, so
    /// a test that starts one sees the fixtures' waits as they are.
    fn again(&self, state: Option<&str>) -> io::Result<Self> {
        let again = Self::load(&self.dir, &self.token, self.record_path.as_deref())?.in_state(state)?;
        Ok(if self.shift.is_some() {
            again.live_times()
        } else {
            again
        })
    }

    /// Answers from `state` from now on: one of `states/`, or with none,
    /// the fixtures as they are. One that isn't there, or whose hello or
    /// events don't read, leaves it as it was.
    fn set_state(&self, state: Option<&str>) -> io::Result<()> {
        let state = state.filter(|name| !name.is_empty());
        if let Some(name) = state
            && (name.contains(['/', '\\', '.']) || !self.dir.join("states").join(name).is_dir())
        {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("No state {name}")));
        }
        let was = std::mem::replace(&mut *self.lock_state(), state.map(str::to_owned));
        if let Err(err) = self.check() {
            *self.lock_state() = was;
            return Err(err);
        }
        Ok(())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the state's hello and events read.
    fn check(&self) -> io::Result<()> {
        self.hello()?;
        self.events()?;
        Ok(())
    }

    /// Where a fixture is in the state it answers from: the state's own, or
    /// the one it stands in for. None when neither is there.
    fn find(&self, path: &str) -> Option<PathBuf> {
        let own = self
            .lock_state()
            .as_ref()
            .map(|state| self.dir.join("states").join(state).join(path));
        own.into_iter().chain([self.dir.join(path)]).find(|file| file.exists())
    }

    /// What `GET /api/hello` answers in this state.
    fn hello(&self) -> io::Result<Hello> {
        let file = self
            .find("hello.json")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No hello.json"))?;
        read_json(&file)
    }

    /// A view's page, `files/<id>.html` in this state (MOB-194). An id
    /// that isn't one a machine would serve finds nothing.
    fn file(&self, id: &str) -> Option<String> {
        if !nodus_wire::files::file_id_ok(id) {
            return None;
        }
        fs::read_to_string(self.find(&format!("files/{id}.html"))?).ok()
    }

    /// A board picture, `files/<name>.png` in this state (MOB-202), by the
    /// name its shape keeps, as a server serves it (SRV-163).
    fn picture(&self, name: &str) -> Option<Vec<u8>> {
        if !nodus_wire::files::file_id_ok(name) || !name.ends_with(".png") {
            return None;
        }
        fs::read(self.find(&format!("files/{name}"))?).ok()
    }

    /// A session's terminal output, `screens/<sessionId>.ansi` in this
    /// state (MOB-145): none for a session with no screen.
    fn screen(&self, session: &str) -> Option<String> {
        if session.is_empty() || session.contains(['/', '\\', '.']) {
            return None;
        }
        let bytes = fs::read(self.find(&format!("screens/{session}.ansi"))?).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The events each socket gets as it opens, in this state.
    fn events(&self) -> io::Result<Vec<Event>> {
        match self.find("events.json") {
            Some(file) => read_json(&file),
            None => Ok(Vec::new()),
        }
    }

    /// The answer to one call.
    fn answer(&self, call: &CallFrame) -> Result<Value, CallError> {
        let name = call.call.as_str();
        match name {
            "watch" => Ok(Value::Null),
            "session:chat" => Ok(self.chat(&call.args)),
            _ => {
                let mut value = self.as_written(call)?;
                self.move_times(&mut value);
                Ok(value)
            }
        }
    }

    /// A call's answer file as it's written, its times the fixtures'.
    fn as_written(&self, call: &CallFrame) -> Result<Value, CallError> {
        let name = call.call.as_str();
        let answer = match name.split_once(':') {
            Some((group, rest)) => format!("answers/{group}/{rest}"),
            None => format!("answers/{name}"),
        };
        let project = call
            .args
            .get("projectId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && !id.contains(['/', '\\', '.']));
        let file = project
            .and_then(|id| self.find(&format!("{answer}/{id}.json")))
            .or_else(|| self.find(&format!("{answer}.json")))
            .ok_or_else(|| CallError::new(name, format!("The fake machine has no answer for {name}")))?;
        read_json(&file).map_err(|err| CallError::new(name, format!("{}: {err}", file.display())))
    }

    /// An event as it goes over the socket, its times moved.
    fn event_text(&self, event: &Event) -> Message {
        let text = Frame::Event(event.clone()).to_text();
        if self.shift.is_none() {
            return Message::Text(Utf8Bytes::from(text));
        }
        let mut value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        self.move_times(&mut value);
        Message::Text(Utf8Bytes::from(value.to_string()))
    }

    /// Moves every time in `value` on to now, with live times.
    fn move_times(&self, value: &mut Value) {
        if let Some(shift) = self.shift {
            move_times(value, shift);
        }
    }

    /// `session:chat` (SRV-166) from `chats/<sessionId>.jsonl`, in a
    /// server's chunks: no file is no text yet.
    fn chat(&self, args: &Value) -> Value {
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default();
        let path = self.dir.join("chats").join(format!("{}.jsonl", text("sessionId")));
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let chunk = read_chunk(&path, None, text("file"), offset, CHAT_CHUNK_BYTES);
        serde_json::to_value(chunk).unwrap_or(Value::Null)
    }

    fn record(&self, call: &str, args: &Value) {
        let line = json!({ "call": call, "args": args }).to_string();
        if let Some(file) = &self.record {
            let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = writeln!(file, "{line}");
        }
        self.calls.lock().unwrap_or_else(PoisonError::into_inner).push(line);
    }

    /// The calls this machine had, one JSON line each.
    fn calls(&self) -> String {
        let calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        calls.iter().map(|line| format!("{line}\n")).collect()
    }

    /// The queue the state's events give a session, or none.
    fn queue_of(&self, session: &str) -> Vec<QueuedPrompt> {
        self.events()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|event| match event {
                Event::Queue { session_id, items } if session_id == session => Some(items),
                _ => None,
            })
            .next_back()
            .unwrap_or_default()
    }

    /// A time the phone sent, as the fixtures have it: live times move it
    /// on again as it goes out.
    fn fixture_time(&self, time: f64) -> f64 {
        time - self.shift.unwrap_or(0.0)
    }
}

/// Adds `shift` ms to every time in `value`: a number in one of [`TIMES`]
/// that's a time in ms since the epoch, not a count.
fn move_times(value: &mut Value, shift: f64) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                match field.as_f64() {
                    Some(time) if TIMES.contains(&key.as_str()) && time > 1e12 => {
                        *field = json!((time + shift).round());
                    }
                    _ => move_times(field, shift),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| move_times(item, shift)),
        _ => {}
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let text = fs::read_to_string(path)?;
    nodus_domain::json::from_str(&text).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// One running fake machine: its fixtures, the tokens it takes (its own,
/// and each one a phone redeemed), the codes it made, and its spares.
struct State {
    fixtures: Fixtures,
    url: String,
    tokens: Mutex<Vec<String>>,
    codes: Mutex<Vec<(String, Instant)>>,
    minted: AtomicU64,
    spares: Mutex<Vec<FakeMachine>>,
    /// What the phone changed: each session's queue and turn.
    sessions: Mutex<Sessions>,
    /// The audio frames its call sockets were sent (27 S19).
    call_frames: AtomicU64,
    /// Events for every open socket, as a state comes in or a session
    /// changes.
    events: broadcast::Sender<Event>,
    stopping: Notify,
}

/// Each session's queue and turn, once the phone changed them, as a Mac or
/// a server keeps them. The rest are as the state has them.
#[derive(Default)]
struct Sessions {
    /// Their times as the fixtures have them.
    queues: HashMap<String, Vec<QueuedPrompt>>,
    /// Each session's status and whether it's running.
    turns: HashMap<String, (SessionStatus, bool)>,
    queued: u64,
    /// The sessions whose dialog the phone answered (MOB-146).
    answered: HashSet<String>,
    /// The sessions the phone started (27 S15), oldest first: each one's
    /// project, its card, its times as the fixtures have them, and its
    /// first prompt.
    started: Vec<Started>,
    /// The tickets the phone retried or marked done (27 S16), by id, as
    /// the board has them from then on, their times the fixtures'.
    tickets: HashMap<String, Value>,
    /// The board changes the phone made (27 S18), oldest first: each one's
    /// project, call and arguments.
    changes: Vec<(String, String, Value)>,
    /// Each board's call once the phone joined or left it (27 S19), by
    /// project.
    calls: HashMap<String, CallRoster>,
    /// The phone's call sockets that are in a call, by their number: its
    /// project and their slot.
    in_call: HashMap<u64, (String, u8)>,
}

/// A session the phone started (MOB-164).
struct Started {
    project: String,
    card: Value,
    prompt: String,
}

impl State {
    /// The token whose hash's hint this is (SRV-030).
    fn token_hinted(&self, given: &str) -> Option<String> {
        let tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        tokens.iter().find(|token| hint(&secret_hash(token)) == given).cloned()
    }

    fn takes(&self, token: &str) -> bool {
        let tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        tokens.iter().any(|kept| kept == token)
    }

    /// Whether a request's `Authorization: Bearer` token is one it takes,
    /// proved on the same connection first (SRV-030).
    fn admits(&self, head: &str, proved: Option<&str>) -> bool {
        header(head, "authorization")
            .and_then(|value| {
                value
                    .get(..7)
                    .filter(|b| b.eq_ignore_ascii_case("bearer "))
                    .map(|_| &value[7..])
            })
            .is_some_and(|token| proved == Some(token) && self.takes(token))
    }

    /// Something no other code or token is: not secret, as nothing a fake
    /// machine keeps is.
    fn mint(&self, kind: &str) -> String {
        let n = self.minted.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("fake-{kind}-{n}-{nanos:x}")
    }

    /// A pairing link with a fresh code (MOB-011), naming this machine as
    /// the Mac or as a server.
    fn pair_link(&self, query: &str) -> io::Result<String> {
        let hello = self.fixtures.hello()?;
        let code = self.mint("code");
        self.codes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((code.clone(), Instant::now()));
        let me = PairMachine {
            url: self.url.clone(),
            name: hello.name,
            code,
        };
        let as_mac = match query_value(query, "as") {
            "mac" => true,
            "server" => false,
            _ => hello.kind == MachineKind::Mac,
        };
        let link = if as_mac {
            PairLink {
                v: PAIR_LINK_VERSION,
                mac: Some(me),
                servers: Vec::new(),
            }
        } else {
            PairLink {
                v: PAIR_LINK_VERSION,
                mac: None,
                servers: vec![me],
            }
        };
        Ok(link.to_link())
    }

    /// `POST /api/pair/redeem` (MOB-022): a live code, used up, for a new
    /// token this machine takes from now on.
    fn redeem(&self, body: &[u8]) -> Result<PairRedeemed, (&'static str, String)> {
        let redeem: PairRedeem = serde_json::from_slice(body).map_err(|err| ("400 Bad Request", err.to_string()))?;
        self.fixtures.record(
            "pair:redeem",
            &json!({ "deviceName": redeem.device_name, "platform": redeem.platform }),
        );
        let mut codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner);
        codes.retain(|(_, made)| made.elapsed() < CODE_LIVES);
        let at = codes
            .iter()
            .position(|(code, _)| *code == redeem.code)
            .ok_or(("401 Unauthorized", CODE_GONE.to_owned()))?;
        codes.remove(at);
        let token = self.mint("token");
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(token.clone());
        Ok(PairRedeemed { token })
    }

    /// The answer to one call: a session's queue and turn as the phone left
    /// them (27 S12), else the state's.
    fn answer(&self, call: &CallFrame) -> Result<Value, CallError> {
        let name = call.call.as_str();
        let args = &call.args;
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let session = text("sessionId");
        let fixtures = &self.fixtures;
        match name {
            "session:queue" => {
                let mut queue = json!(self.queue(&session));
                fixtures.move_times(&mut queue);
                Ok(queue)
            }
            "session:enqueue" => {
                let mut sessions = self.lock_sessions();
                sessions.queued += 1;
                let prompt = QueuedPrompt {
                    id: format!("fake-q-{}", sessions.queued),
                    text: text("text"),
                    at: fixtures.fixture_time(now_ms()),
                };
                drop(sessions);
                let mut queue = self.queue(&session);
                queue.push(prompt.clone());
                self.set_queue(&session, queue);
                let mut prompt = json!(prompt);
                fixtures.move_times(&mut prompt);
                Ok(prompt)
            }
            "session:set-queue" => {
                let items: Vec<QueuedPrompt> = serde_json::from_value(args.get("items").cloned().unwrap_or_default())
                    .map_err(|err| CallError::new(name, format!("Bad arguments: {err}")))?;
                let items = items
                    .into_iter()
                    .map(|item| QueuedPrompt {
                        at: fixtures.fixture_time(item.at),
                        ..item
                    })
                    .collect();
                self.set_queue(&session, items);
                Ok(Value::Null)
            }
            "session:send" => {
                self.set_turn(&session, SessionStatus::Working, true);
                Ok(Value::Null)
            }
            "session:write" => {
                let esc = text("data").contains('\u{1b}');
                // MOB-146: keys into a dialog answer it, and Claude goes on.
                if fixtures.screen(&session).is_some() && self.lock_sessions().answered.insert(session.clone()) {
                    let _ = self.events.send(Event::PtyData {
                        session_id: session.clone(),
                        data: ANSWERED.to_owned(),
                    });
                    if !esc {
                        self.set_turn(&session, SessionStatus::Working, true);
                    }
                }
                if esc {
                    self.set_turn(&session, SessionStatus::Done, true);
                }
                Ok(Value::Null)
            }
            // CHAT-031: a page's answers, which a Mac or a server hands to
            // the session that put the view up. The fake machine only keeps
            // the call, for the test to read.
            "views:call" if text("method") == "submit" => Ok(Value::Null),
            "capture:guess" => Ok(guess(args)),
            "session:create" => self.start(args),
            name if BOARD_CHANGES.contains(&name) => {
                let project = text("projectId");
                self.lock_sessions()
                    .changes
                    .push((project.clone(), name.to_owned(), args.clone()));
                let _ = self.events.send(Event::BoardChanged { project_id: project });
                Ok(Value::Null)
            }
            "session:chat"
                if self
                    .lock_sessions()
                    .started
                    .iter()
                    .any(|s| s.card["sessionId"] == session) =>
            {
                Ok(self.started_chat(&session, args))
            }
            "rails:retry" | "rails:mark-done" => self.settle(call),
            "needs:list" => {
                let mut needs = json!(self.needs()?);
                fixtures.move_times(&mut needs);
                Ok(needs)
            }
            "board:load" => {
                let mut board = fixtures.as_written(call)?;
                self.with_kept_tickets(&mut board);
                fixtures.move_times(&mut board);
                let sessions = self.lock_sessions();
                if let Some(cards) = board.get_mut("cards").and_then(Value::as_array_mut) {
                    let project = text("projectId");
                    for started in sessions.started.iter().filter(|s| s.project == project) {
                        let mut card = started.card.clone();
                        fixtures.move_times(&mut card);
                        cards.push(card);
                    }
                    for card in cards {
                        let id = card.get("sessionId").and_then(Value::as_str).unwrap_or_default();
                        if let Some(&(status, live)) = sessions.turns.get(id) {
                            card["status"] = json!(status);
                            card["live"] = json!(live);
                        }
                    }
                }
                // After the times move: the phone's are its own.
                let project = text("projectId");
                for (_, call, args) in sessions.changes.iter().filter(|(p, _, _)| *p == project) {
                    change(&mut board, call, args);
                }
                Ok(board)
            }
            _ => fixtures.answer(call),
        }
    }

    /// `session:create` (MOB-164): a card where it was asked for, Claude
    /// working on the prompt, as a machine starts one. A project it doesn't
    /// have, or a prompt with `CANT-START`, fails and makes nothing.
    fn start(&self, args: &Value) -> Result<Value, CallError> {
        let name = "session:create";
        let project = args
            .get("projectId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let opts = args.get("opts").cloned().unwrap_or_default();
        let prompt = opts
            .get("initialPrompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let known = self
            .fixtures
            .answer(&CallFrame {
                id: 0,
                call: "projects:list".to_owned(),
                args: json!({}),
            })
            .ok()
            .and_then(|projects| projects.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .any(|p| p["id"] == project.as_str());
        if !known {
            return Err(CallError::new(name, format!("Unknown project {project}")));
        }
        if prompt.contains("CANT-START") {
            return Err(CallError::new(name, CANT_START));
        }
        let at = self.fixtures.fixture_time(now_ms());
        let mut sessions = self.lock_sessions();
        let id = format!("fake-s-{}", sessions.started.len() + 1);
        let title: String = prompt.lines().next().unwrap_or_default().chars().take(80).collect();
        let card = json!({
            "sessionId": id,
            "x": opts.get("x").cloned().unwrap_or(json!(0)),
            "y": opts.get("y").cloned().unwrap_or(json!(0)),
            "archived": false,
            "createdByApp": true,
            "autoMode": opts.get("autoMode").cloned().unwrap_or(json!(false)),
            "expanded": opts.get("expanded").cloned().unwrap_or(json!(false)),
            "createdAt": at,
            "meta": {
                "sessionId": id,
                "title": title,
                "messageCount": 1,
                "createdAt": at,
                "updatedAt": at,
                "transcriptPath": format!("/Users/example/.claude/projects/{id}.jsonl"),
            },
            "status": "working",
            "live": true,
        });
        sessions.started.push(Started {
            project,
            card: card.clone(),
            prompt,
        });
        drop(sessions);
        self.set_turn(&id, SessionStatus::Working, true);
        let mut card = card;
        self.fixtures.move_times(&mut card);
        Ok(card)
    }

    /// A started session's chat (SRV-166): its prompt, as Claude Code's
    /// transcript has the user's first message, in one chunk.
    fn started_chat(&self, session: &str, args: &Value) -> Value {
        let sessions = self.lock_sessions();
        let prompt = sessions
            .started
            .iter()
            .find(|s| s.card["sessionId"] == session)
            .map(|s| s.prompt.clone())
            .unwrap_or_default();
        let line = json!({
            "type": "user",
            "uuid": format!("{session}-u-1"),
            "timestamp": "2025-12-09T09:00:00Z",
            "message": { "role": "user", "content": prompt },
        });
        let text = format!("{line}\n");
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let all = text.len() as u64;
        json!({
            "file": format!("fake-{session}"),
            "text": if offset == 0 { text } else { String::new() },
            "offset": all,
        })
    }

    /// `session:open` (MOB-145), as a machine sends it: the terminal's size,
    /// the answer with half the screen as its replay, then the rest as the
    /// session's output. A session with no screen opens with nothing to
    /// replay, at the size it starts at.
    fn open_session(&self, call: &CallFrame) -> Vec<Message> {
        let session = call
            .args
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let answered = self.lock_sessions().answered.contains(&session);
        let Some(mut screen) = self.fixtures.screen(&session) else {
            return vec![text(&Frame::Answer(Answer {
                id: call.id,
                result: Ok(json!({ "replay": "", "live": true })),
            }))];
        };
        if answered {
            screen.push_str(ANSWERED);
        }
        let (cols, rows) = SCREEN_SIZE;
        let mut half = screen.len() / 2;
        while !screen.is_char_boundary(half) {
            half -= 1;
        }
        let (replay, rest) = screen.split_at(half);
        let mut frames = vec![
            self.fixtures.event_text(&Event::PtySize {
                session_id: session.clone(),
                cols,
                rows,
            }),
            text(&Frame::Answer(Answer {
                id: call.id,
                result: Ok(json!({ "replay": replay, "live": true })),
            })),
        ];
        let mut rest = rest;
        while !rest.is_empty() {
            let mut end = rest.len().min(SCREEN_CHUNK);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            let (data, after) = rest.split_at(end);
            frames.push(self.fixtures.event_text(&Event::PtyData {
                session_id: session.clone(),
                data: data.to_owned(),
            }));
            rest = after;
        }
        frames
    }

    /// `rails:retry` and `rails:mark-done` (RAIL-084, MOB-183), as a
    /// machine settles a ticket that needs you. Retry makes it `working` on
    /// a second try, its session working again, or `waiting` when it has
    /// no session yet. Mark done makes it done, and an arrow that moves
    /// tickets on from its rail moves it to the next one, `waiting` there.
    /// Every open socket hears that the board and what needs you changed.
    /// A ticket that doesn't need you is refused in the machine's words.
    fn settle(&self, call: &CallFrame) -> Result<Value, CallError> {
        let name = call.call.as_str();
        let text = |key: &str| {
            call.args
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let (project, id) = (text("projectId"), text("ticketId"));
        let mut board = self.fixtures.as_written(&CallFrame {
            id: 0,
            call: "board:load".to_owned(),
            args: json!({ "projectId": project }),
        })?;
        self.with_kept_tickets(&mut board);
        let mut ticket = board["tickets"]
            .as_array()
            .and_then(|tickets| tickets.iter().find(|t| t["id"] == id.as_str()))
            .cloned()
            .ok_or_else(|| CallError::new(name, "That ticket is gone"))?;
        if ticket["status"] != "needsYou" {
            return Err(CallError::new(name, "That ticket doesn’t need you"));
        }
        let fields = ticket.as_object_mut().expect("a ticket is an object");
        fields.remove("reason");
        let session = fields
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|s| s.last())
            .and_then(Value::as_str)
            .map(str::to_owned);
        let now = self.fixtures.fixture_time(now_ms());
        let answer = if name == "rails:retry" {
            match &session {
                Some(_) => {
                    fields.insert("status".into(), json!("working"));
                    fields.insert("tries".into(), json!(1));
                }
                None => {
                    fields.insert("status".into(), json!("waiting"));
                    fields.remove("tries");
                }
            }
            Value::Null
        } else {
            let rail = fields["rail"].as_str().unwrap_or_default().to_owned();
            fields.remove("tries");
            fields.insert("status".into(), json!("done"));
            fields.insert("doneAt".into(), json!(now));
            let passed = fields.entry("passed").or_insert_with(|| json!([]));
            if let Some(passed) = passed.as_array_mut()
                && passed.last() != Some(&json!(rail))
            {
                passed.push(json!(rail));
            }
            let next = board["links"].as_array().into_iter().flatten().find_map(|link| {
                (link["from"]["node"] == rail.as_str() && link["transfer"] == "move")
                    .then(|| link["to"]["node"].as_str().map(str::to_owned))
                    .flatten()
            });
            if let Some(next) = next {
                fields.insert("rail".into(), json!(next));
                fields.insert("status".into(), json!("waiting"));
                fields.insert("since".into(), json!(now));
            }
            ticket.clone()
        };
        self.lock_sessions().tickets.insert(id, ticket);
        if name == "rails:retry"
            && let Some(session) = &session
        {
            self.set_turn(session, SessionStatus::Working, true);
        }
        let _ = self.events.send(Event::BoardChanged { project_id: project });
        if let Ok(needs) = self.needs() {
            let _ = self.events.send(Event::Needs { needs });
        }
        let mut answer = answer;
        self.fixtures.move_times(&mut answer);
        Ok(answer)
    }

    /// A board as the fixtures write it, with the tickets the phone
    /// settled as they are now.
    fn with_kept_tickets(&self, board: &mut Value) {
        let sessions = self.lock_sessions();
        if let Some(tickets) = board.get_mut("tickets").and_then(Value::as_array_mut) {
            for ticket in tickets {
                if let Some(kept) = ticket["id"].as_str().and_then(|id| sessions.tickets.get(id)) {
                    *ticket = kept.clone();
                }
            }
        }
    }

    /// What needs you, as the state has it, less the tickets the phone
    /// settled; its times the fixtures'.
    fn needs(&self) -> Result<Vec<Need>, CallError> {
        let name = "needs:list";
        let needs = self.fixtures.as_written(&CallFrame {
            id: 0,
            call: name.to_owned(),
            args: json!({}),
        })?;
        let needs: Vec<Need> =
            serde_json::from_value(needs).map_err(|err| CallError::new(name, format!("needs/list.json: {err}")))?;
        let sessions = self.lock_sessions();
        Ok(needs
            .into_iter()
            .filter(|need| {
                need.ticket_id
                    .as_ref()
                    .and_then(|id| sessions.tickets.get(id))
                    .is_none_or(|kept| kept["status"] == "needsYou")
            })
            .collect())
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session's queue: as the phone left it, else as the state has it.
    fn queue(&self, session: &str) -> Vec<QueuedPrompt> {
        let kept = self.lock_sessions().queues.get(session).cloned();
        kept.unwrap_or_else(|| self.fixtures.queue_of(session))
    }

    /// Keeps a session's queue and tells every open socket.
    fn set_queue(&self, session: &str, items: Vec<QueuedPrompt>) {
        self.lock_sessions().queues.insert(session.to_owned(), items.clone());
        let _ = self.events.send(Event::Queue {
            session_id: session.to_owned(),
            items,
        });
    }

    /// Keeps a session's turn and tells every open socket, when it changed:
    /// a status event comes only on a change.
    fn set_turn(&self, session: &str, status: SessionStatus, live: bool) {
        let was = self.lock_sessions().turns.insert(session.to_owned(), (status, live));
        if was != Some((status, live)) {
            let _ = self.events.send(Event::Status {
                session_id: session.to_owned(),
                status,
                live,
            });
        }
    }

    /// One of the state's events as a socket that opens now gets it: a
    /// session's queue and turn as the phone left them.
    fn as_kept(&self, event: Event) -> Event {
        // What needs you, less the tickets the phone settled (27 S16).
        if let Event::Needs { needs } = event {
            return Event::Needs {
                needs: self.needs().unwrap_or(needs),
            };
        }
        let sessions = self.lock_sessions();
        match event {
            Event::Queue { session_id, items } => Event::Queue {
                items: sessions.queues.get(&session_id).cloned().unwrap_or(items),
                session_id,
            },
            Event::Status {
                session_id,
                status,
                live,
            } => {
                let (status, live) = sessions.turns.get(&session_id).copied().unwrap_or((status, live));
                Event::Status {
                    session_id,
                    status,
                    live,
                }
            }
            // Who's in a call, as the phone left it (27 S19).
            Event::Call(roster) => Event::Call(sessions.calls.get(&roster.project).cloned().unwrap_or(roster)),
            event => event,
        }
    }

    /// A board's call now: as the phone left it, or as the state's `call`
    /// events have it, or empty.
    fn roster(&self, sessions: &Sessions, project: &str) -> CallRoster {
        if let Some(roster) = sessions.calls.get(project) {
            return roster.clone();
        }
        let told = self
            .fixtures
            .events()
            .unwrap_or_default()
            .into_iter()
            .rev()
            .find_map(|event| match event {
                Event::Call(roster) if roster.project == project => Some(roster),
                _ => None,
            });
        told.unwrap_or_else(|| CallRoster {
            project: project.to_owned(),
            people: Vec::new(),
        })
    }

    /// Keeps a call's roster, and tells every open socket (SRV-192).
    fn keep_roster(&self, sessions: &mut Sessions, roster: CallRoster) {
        sessions.calls.insert(roster.project.clone(), roster.clone());
        // No socket open is no one to tell.
        let _ = self.events.send(Event::Call(roster));
    }

    /// Whether the state lists `project`.
    fn knows(&self, project: &str) -> bool {
        let listed = self.fixtures.find("answers/projects/list.json");
        let projects: Vec<Value> = listed.and_then(|file| read_json(&file).ok()).unwrap_or_default();
        projects.iter().any(|p| p["id"] == project)
    }

    /// A control frame from call socket `socket` (SRV-189), recorded, and
    /// what it answers.
    fn call_control(&self, socket: u64, text: &str) -> Vec<CallReply> {
        match CallControl::read(text) {
            Some(CallControl::Join { project }) => {
                self.fixtures.record("call:join", &json!({ "project": project }));
                if !self.knows(&project) {
                    let message = format!("Unknown project {project}");
                    return vec![CallReply::Refused { project, message }];
                }
                let mut replies = Vec::new();
                let mut sessions = self.lock_sessions();
                if let Some((there, slot)) = sessions.in_call.get(&socket).cloned() {
                    if there == project {
                        return vec![CallReply::Joined {
                            project,
                            slot,
                            udp: None,
                        }];
                    }
                    self.out_of_call(&mut sessions, socket);
                    replies.push(CallReply::Left {
                        project: there,
                        other_device: false,
                    });
                }
                let mut roster = self.roster(&sessions, &project);
                let slot = (0..)
                    .find(|slot| roster.people.iter().all(|p| p.slot != *slot))
                    .unwrap_or(0);
                roster.people.push(CallPerson {
                    login: "octo".into(),
                    device: "d-phone".into(),
                    slot,
                    board: None,
                    prompting: false,
                });
                sessions.in_call.insert(socket, (project.clone(), slot));
                self.keep_roster(&mut sessions, roster);
                replies.push(CallReply::Joined {
                    project,
                    slot,
                    udp: None,
                });
                replies
            }
            Some(CallControl::Leave {}) => {
                self.fixtures.record("call:leave", &json!({}));
                let mut sessions = self.lock_sessions();
                self.out_of_call(&mut sessions, socket)
                    .map(|project| CallReply::Left {
                        project,
                        other_device: false,
                    })
                    .into_iter()
                    .collect()
            }
            Some(CallControl::Prompting { on }) => {
                self.fixtures.record("call:prompting", &json!({ "on": on }));
                let mut sessions = self.lock_sessions();
                if let Some((project, slot)) = sessions.in_call.get(&socket).cloned() {
                    let mut roster = self.roster(&sessions, &project);
                    for person in roster.people.iter_mut().filter(|p| p.slot == slot) {
                        person.prompting = on;
                    }
                    self.keep_roster(&mut sessions, roster);
                }
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    /// Takes call socket `socket` out of its call, if it's in one, and
    /// gives the project it was in.
    fn out_of_call(&self, sessions: &mut Sessions, socket: u64) -> Option<String> {
        let (project, slot) = sessions.in_call.remove(&socket)?;
        let mut roster = self.roster(sessions, &project);
        roster.people.retain(|p| p.slot != slot);
        self.keep_roster(sessions, roster);
        Some(project)
    }

    /// `POST /fake/state`: answers from `name` from now on, forgetting what
    /// the phone changed, and tells every open socket, with the state's
    /// events.
    fn switch(&self, name: Option<&str>) -> io::Result<()> {
        self.fixtures.set_state(name)?;
        *self.lock_sessions() = Sessions::default();
        for event in self.fixtures.events()? {
            // No socket open is no one to tell.
            let _ = self.events.send(event);
        }
        Ok(())
    }
}

/// The board changes the fake machine keeps (27 S18), with views' and
/// rails' moves.
const BOARD_CHANGES: [&str; 13] = [
    "board:save-nodes",
    "board:save-note",
    "board:remove-notes",
    "board:save-shapes",
    "board:remove-shapes",
    "board:save-links",
    "board:remove-links",
    "board:save-section",
    "board:remove-section",
    "board:add-ink",
    "board:remove-ink",
    "views:save",
    "rails:change",
];

/// One of the phone's changes made on a `board:load` answer, as a machine
/// keeps it: by id, a patch per thing (SRV-184).
fn change(board: &mut Value, call: &str, args: &Value) {
    let ids = |key: &str| -> Vec<Value> { args[key].as_array().cloned().unwrap_or_default() };
    fn list<'a>(board: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
        if !board[key].is_array() {
            board[key] = json!([]);
        }
        board[key].as_array_mut().expect("a list")
    }
    let put = |board: &mut Value, key: &str, item: &Value| {
        let items = list(board, key);
        match items.iter_mut().find(|i| i["id"] == item["id"]) {
            Some(old) => *old = item.clone(),
            None => items.push(item.clone()),
        }
    };
    let drop = |board: &mut Value, key: &str, gone: &[Value], id: &str| {
        list(board, key).retain(|i| !gone.contains(&i[id]));
    };
    let patch = |item: &mut Value, fields: &Value| {
        for (key, value) in fields.as_object().into_iter().flatten() {
            if value.is_null() {
                item.as_object_mut().map(|o| o.shift_remove(key));
            } else {
                item[key] = value.clone();
            }
        }
    };
    match call {
        "board:save-nodes" => {
            for fields in ids("patches") {
                let cards = list(board, "cards");
                if let Some(card) = cards.iter_mut().find(|c| c["sessionId"] == fields["sessionId"]) {
                    patch(card, &fields);
                    if fields["archived"] == true {
                        patch(card, &json!({ "sectionId": null, "expanded": null }));
                    }
                }
            }
        }
        "board:save-note" => put(board, "notes", &args["note"]),
        "board:save-section" => put(board, "sections", &args["section"]),
        "board:save-shapes" | "board:save-links" | "board:add-ink" => {
            let (key, items) = match call {
                "board:save-shapes" => ("shapes", ids("shapes")),
                "board:save-links" => ("links", ids("links")),
                _ => ("ink", ids("strokes")),
            };
            for item in &items {
                put(board, key, item);
            }
        }
        "board:remove-notes" => drop(board, "notes", &ids("noteIds"), "id"),
        "board:remove-shapes" => drop(board, "shapes", &ids("ids"), "id"),
        "board:remove-links" => drop(board, "links", &ids("ids"), "id"),
        "board:remove-ink" => drop(board, "ink", &ids("ids"), "id"),
        "board:remove-section" => {
            drop(board, "sections", &[args["sectionId"].clone()], "id");
            for card in list(board, "cards") {
                if card["sectionId"] == args["sectionId"] {
                    patch(card, &json!({ "sectionId": null }));
                }
            }
        }
        "views:save" => {
            let fields = &args["patch"];
            if let Some(view) = list(board, "views").iter_mut().find(|v| v["id"] == fields["id"]) {
                patch(view, fields);
            }
        }
        "rails:change" => {
            if let Some(rail) = list(board, "rails").iter_mut().find(|r| r["id"] == args["railId"]) {
                patch(rail, &args["patch"]);
            }
        }
        _ => {}
    }
    // The links whose ends nothing holds go, as the core prunes them.
    if matches!(call, "board:remove-notes" | "board:remove-shapes") {
        let held: HashSet<String> = ["cards", "notes", "views", "shapes", "rails", "docs"]
            .iter()
            .flat_map(|key| board[*key].as_array().cloned().unwrap_or_default())
            .filter_map(|i| {
                i.get("sessionId")
                    .or_else(|| i.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        let end_held = |end: &Value| end["node"].as_str().is_none_or(|id| held.contains(id));
        list(board, "links").retain(|l| end_held(&l["from"]) && end_held(&l["to"]));
    }
}

/// A fake machine, listening until it's stopped or dropped.
pub struct FakeMachine {
    address: SocketAddr,
    serving: AbortHandle,
}

impl FakeMachine {
    /// Listens on `bind` (`127.0.0.1:7420`; port 0 picks one) and answers
    /// from `fixtures`.
    pub async fn start(bind: &str, fixtures: Fixtures) -> io::Result<Self> {
        Self::listen(TcpListener::bind(bind).await?, fixtures)
    }

    /// Answers on `listener`. Not async, so a fake machine's own route can
    /// start a spare.
    fn listen(listener: TcpListener, fixtures: Fixtures) -> io::Result<Self> {
        let address = listener.local_addr()?;
        let state = Arc::new(State {
            tokens: Mutex::new(vec![fixtures.token.clone()]),
            fixtures,
            url: format!("http://{address}"),
            codes: Mutex::new(Vec::new()),
            minted: AtomicU64::new(0),
            spares: Mutex::new(Vec::new()),
            sessions: Mutex::new(Sessions::default()),
            call_frames: AtomicU64::new(0),
            events: broadcast::channel(64).0,
            stopping: Notify::new(),
        });
        let serving = tokio::spawn(async move {
            // Dropped with the task, which ends every connection with it.
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        connections.spawn(serve(stream, Arc::clone(&state)));
                        while connections.try_join_next().is_some() {}
                    }
                    () = state.stopping.notified() => break,
                }
            }
            // A stopped machine's spares go with it.
            state.spares.lock().unwrap_or_else(PoisonError::into_inner).clear();
        })
        .abort_handle();
        Ok(Self { address, serving })
    }

    /// Its address, as a phone is given it: `http://127.0.0.1:7420`.
    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Stops listening and closes every connection.
    pub fn stop(&self) {
        self.serving.abort();
    }
}

impl Drop for FakeMachine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One connection: its proof, then its socket, as the wire's client opens
/// them on one connection (SRV-030). The socket opens only after a proof.
/// The other routes answer once and close, as the client expects.
async fn serve(mut stream: TcpStream, state: Arc<State>) {
    let mut proved = None;
    while let Some(head) = read_head(&mut stream).await {
        let method = head.split(' ').next().unwrap_or_default();
        let target = head.split(' ').nth(1).unwrap_or_default();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        match (method, path) {
            (_, HELLO_PATH) => {
                let _ = match state.fixtures.hello() {
                    Ok(hello) => {
                        let body = nodus_domain::json::to_string(&hello).unwrap_or_default();
                        respond(&mut stream, "200 OK", &body).await
                    }
                    Err(err) => failed(&mut stream, &err).await,
                };
                return;
            }
            (_, PROVE_PATH) => {
                let Some(token) = state.token_hinted(query_value(query, "hint")) else {
                    // As a server does for a token it doesn't keep.
                    let _ = respond(&mut stream, "404 Not Found", "").await;
                    return;
                };
                let body = json!(Proof {
                    proof: proof(&secret_hash(&token), query_value(query, "nonce"))
                });
                if respond(&mut stream, "200 OK", &body.to_string()).await.is_err() {
                    return;
                }
                proved = Some(token);
            }
            (_, path @ (SOCKET_PATH | CALL_PATH)) => {
                let authorized = state.admits(&head, proved.as_deref());
                let Some(key) = header(&head, "sec-websocket-key").filter(|_| authorized) else {
                    let _ = respond(&mut stream, "401 Unauthorized", "").await;
                    return;
                };
                let accept = derive_accept_key(key.as_bytes());
                let upgrade = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if stream.write_all(upgrade.as_bytes()).await.is_err() {
                    return;
                }
                let config = WebSocketConfig::default()
                    .max_message_size(Some(MAX_FRAME))
                    .max_frame_size(Some(MAX_FRAME));
                let socket = WebSocketStream::from_raw_socket(stream, Role::Server, Some(config)).await;
                if path == CALL_PATH {
                    call(socket, &state).await;
                } else {
                    talk(socket, &state).await;
                }
                return;
            }
            ("POST", PAIR_REDEEM_PATH) => {
                let Some(body) = read_body(&mut stream, &head).await else {
                    return;
                };
                let _ = match state.redeem(&body) {
                    Ok(redeemed) => respond(&mut stream, "200 OK", &json!(redeemed).to_string()).await,
                    Err((status, message)) => {
                        respond(&mut stream, status, &json!(HttpError { message }).to_string()).await
                    }
                };
                return;
            }
            ("GET", path) if path.starts_with(FILES_PATH) => {
                // As the socket, only after a proof on this connection.
                if !state.admits(&head, proved.as_deref()) {
                    let _ = respond(&mut stream, "401 Unauthorized", "").await;
                    return;
                }
                let id = &path[FILES_PATH.len()..];
                let _ = match (state.fixtures.file(id), state.fixtures.picture(id)) {
                    (Some(page), _) => respond_page(&mut stream, &page).await,
                    (None, Some(picture)) => respond_picture(&mut stream, &picture).await,
                    (None, None) => respond(&mut stream, "404 Not Found", "").await,
                };
                return;
            }
            ("GET", CALLS_PATH) => {
                let calls = state.fixtures.calls();
                let _ = respond_as(&mut stream, "200 OK", "application/x-ndjson", &calls).await;
                return;
            }
            ("GET", CALL_AUDIO_PATH) => {
                let frames = state.call_frames.load(Ordering::Relaxed);
                let _ = respond(&mut stream, "200 OK", &json!({ "frames": frames }).to_string()).await;
                return;
            }
            ("GET", PAIR_LINK_PATH) => {
                let _ = match state.pair_link(query) {
                    Ok(link) => respond_as(&mut stream, "200 OK", "text/plain; charset=utf-8", &link).await,
                    Err(err) => failed(&mut stream, &err).await,
                };
                return;
            }
            ("POST", SPARE_PATH) => {
                let spare = match (
                    state.fixtures.again(Some(query_value(query, "state"))),
                    TcpListener::bind("127.0.0.1:0").await,
                ) {
                    (Ok(fixtures), Ok(listener)) => FakeMachine::listen(listener, fixtures),
                    (Err(err), _) | (_, Err(err)) => Err(err),
                };
                let _ = match spare {
                    Ok(spare) => {
                        let body = json!({ "url": spare.url() }).to_string();
                        state.spares.lock().unwrap_or_else(PoisonError::into_inner).push(spare);
                        respond(&mut stream, "200 OK", &body).await
                    }
                    Err(err) => failed(&mut stream, &err).await,
                };
                return;
            }
            ("POST", STATE_PATH) => {
                let _ = match state.switch(Some(query_value(query, "name"))) {
                    Ok(()) => respond(&mut stream, "200 OK", "{}").await,
                    Err(err) => failed(&mut stream, &err).await,
                };
                return;
            }
            ("POST", STOP_PATH) => {
                let _ = respond(&mut stream, "200 OK", "{}").await;
                let _ = stream.shutdown().await;
                state.stopping.notify_one();
                return;
            }
            _ => {
                let _ = respond(&mut stream, "404 Not Found", "").await;
                return;
            }
        }
    }
}

/// The socket: the state's events first, then an answer to each call, and
/// the events of each state that comes in after.
async fn talk(socket: WebSocketStream<TcpStream>, state: &State) {
    let fixtures = &state.fixtures;
    let (mut sink, mut stream) = socket.split();
    let mut later = state.events.subscribe();
    for event in fixtures.events().unwrap_or_default() {
        if sink.send(fixtures.event_text(&state.as_kept(event))).await.is_err() {
            return;
        }
    }
    loop {
        let sending = tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(frame))) => match Frame::parse(frame.as_str()) {
                    Ok(Frame::Call(call)) if call.call == "session:open" => {
                        fixtures.record(&call.call, &call.args);
                        for frame in state.open_session(&call) {
                            if sink.send(frame).await.is_err() {
                                return;
                            }
                        }
                        continue;
                    }
                    Ok(Frame::Call(call)) => {
                        fixtures.record(&call.call, &call.args);
                        text(&Frame::Answer(Answer {
                            id: call.id,
                            result: state.answer(&call),
                        }))
                    }
                    _ => continue,
                },
                Some(Ok(_)) => continue,
                _ => return,
            },
            event = later.recv() => match event {
                Ok(event) => fixtures.event_text(&event),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            },
        };
        if sink.send(sending).await.is_err() {
            return;
        }
    }
}

/// A call socket (27 S19): its controls answered, its audio counted, and
/// out of its call once it closes.
async fn call(socket: WebSocketStream<TcpStream>, state: &State) {
    let number = state.minted.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    while let Some(Ok(message)) = stream.next().await {
        let replies = match message {
            Message::Text(text) => state.call_control(number, text.as_str()),
            Message::Binary(_) => {
                state.call_frames.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Message::Close(_) => break,
            _ => continue,
        };
        for reply in replies {
            if sink
                .send(Message::Text(Utf8Bytes::from(reply.to_text())))
                .await
                .is_err()
            {
                break;
            }
        }
    }
    let mut sessions = state.lock_sessions();
    state.out_of_call(&mut sessions, number);
}

fn text(frame: &Frame) -> Message {
    Message::Text(Utf8Bytes::from(frame.to_text()))
}

fn now_ms() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    now.as_millis() as f64
}

/// A query's value by its key, or empty.
fn query_value<'a>(query: &'a str, key: &str) -> &'a str {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_default()
}

/// A request's head, read byte by byte so nothing after it is taken. None
/// once the connection has closed, or the head is too long.
async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > MAX_HEAD || stream.read(&mut byte).await.ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).ok()
}

/// The body after `head`, as long as its `Content-Length` says, up to
/// [`MAX_BODY`].
async fn read_body(stream: &mut TcpStream, head: &str) -> Option<Vec<u8>> {
    let length = header(head, "content-length")?
        .parse::<usize>()
        .ok()
        .filter(|&len| len <= MAX_BODY)?;
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).await.ok()?;
    Some(body)
}

/// A header's value, by its lowercase name.
fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// An answer that leaves the connection open for the next request.
async fn respond(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    respond_as(stream, status, "application/json", body).await
}

/// What a route that couldn't do it answers: why, as a server says it.
async fn failed(stream: &mut TcpStream, err: &io::Error) -> io::Result<()> {
    let status = if err.kind() == io::ErrorKind::NotFound {
        "404 Not Found"
    } else {
        "500 Internal Server Error"
    };
    let body = json!(HttpError {
        message: err.to_string()
    });
    respond(stream, status, &body.to_string()).await
}

/// A view's page, as a machine serves one (VIEW-022): HTML, with the page's
/// own policy, never kept.
async fn respond_page(stream: &mut TcpStream, page: &str) -> io::Result<()> {
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: {VIEW_CSP}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    );
    stream.write_all(answer.as_bytes()).await
}

/// A board picture, as a server serves one (SRV-163): kept, since a name
/// is never used for other bytes.
async fn respond_picture(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nX-Content-Type-Options: nosniff\r\nCache-Control: private, max-age=31536000, immutable\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(bytes).await
}

async fn respond_as(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> io::Result<()> {
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(answer.as_bytes()).await
}
