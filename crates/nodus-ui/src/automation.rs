//! The test driver (decision D11), off unless `NODUS_AUTOMATION` names a
//! Unix socket (a named pipe on Windows). It takes one JSON command per line and answers each with one
//! JSON line: `{"ok":true,…}` or `{"ok":false,"error":"…"}`.
//!
//! ```text
//! {"cmd":"resize","width":1440,"height":900}       the window's content size
//! {"cmd":"parity","frozen":true,"now":1792508400000} hold infinite animations, freeze "now"
//! {"cmd":"core","method":"settings.update","args":[{"theme":"dark"}]}
//! {"cmd":"core","method":"sessions.deliver","args":["<project>","<session>","text"]}   Queued | Sent
//! {"cmd":"core","method":"sessions.write","args":["<session>","\r"]}   keys into its terminal
//! {"cmd":"core","method":"edge.status"}              edge builds as the core has them (30); "edge.size"
//!                                                  the edge folder's bytes
//! {"cmd":"menu","command":"settings"}               a menu command, as the menu sends it
//! {"cmd":"settings","section":"Privacy"}          Settings, open at a section, by its label
//! {"cmd":"action","name":"nodus::ZoomIn"}            a GPUI action by name (a menu item's)
//! {"cmd":"key","keystroke":"cmd-o"}                 a keystroke through GPUI
//! {"cmd":"key-up","keystroke":"l"}                 that key coming up (a key held: key, wait, key-up)
//! {"cmd":"type","text":"Hello"}                    text typed into what has the keyboard
//! {"cmd":"modifiers","meta":true}                   modifiers held (⌘ for the rail's numbers)
//! {"cmd":"mouse","kind":"click","x":100,"y":200}    move | down | up | click | double | right
//! {"cmd":"scroll","x":720,"y":400,"dy":-600}       a trackpad scroll at a point
//! {"cmd":"scroll","x":720,"y":400,"dy":-1,"lines":true,"meta":true}   a mouse wheel's notch, ⌘ held
//! {"cmd":"scroll","x":720,"y":400,"dy":-8,"phase":"ended"}   fingers lifting off the trackpad
//!                                                  ("started" | "moved", the default | "ended")
//! {"cmd":"pinch","x":720,"y":400,"delta":0.02}     a trackpad pinch step (+ zooms in)
//! {"cmd":"files","kind":"entered","x":700,"y":400,"paths":["/…"]}   entered | pending | submit | exited
//! {"cmd":"emit","event":"updateStatus","payload":{"state":"ready","version":"0.9.5","current":"0.9.4"}}
//! {"cmd":"emit","event":"edgeStatus","payload":{"offered":true,"projects":["…"],"state":{"state":"upToDate","commit":"…"}}}
//! {"cmd":"connect","url":"http://127.0.0.1:7420","token":"…","link":["shop"]}
//!                                                  adds a server (SRV-060) and links its projects by
//!                                                  name or id ("link":"all" for every one); gives
//!                                                  {server, linked}
//! {"cmd":"phones"}                                 the Mac's paired phones and where it listens
//!                                                  (27 MOB-030): {url, phones, pairing}, pairing
//!                                                  what Settings → Phones last drew of its QR:
//!                                                  {state: none | making | code | expired |
//!                                                  nothing | paired | removed, link, caption,
//!                                                  leftOut, tailscale}; "action": "code"
//!                                                  puts the pairing QR up and gives {code,
//!                                                  expiresAt, url} once it listens, "hide" takes it
//!                                                  down, "remove" with "id" forgets a phone,
//!                                                  "tailscale" with "up" stands in for Tailscale
//!                                                  (MOB-057; without "up", Tailscale again) (Mac
//!                                                  only; NODUS_PHONES_BIND=127.0.0.1:0 listens on
//!                                                  loopback in a debug build)
//! {"cmd":"call"}                                   this app's board call (UI-343…UI-349):
//!                                                  {mine: {phase, slot, muted, prompting,
//!                                                  talkingWhileMuted, mutedHint, me, levels…} | null,
//!                                                  people, joining, notice, stats: {slot: counts}}
//! {"cmd":"call-feed","path":"/…/speech.wav"}     what the call's microphone hears next
//!                                                  (48 kHz mono WAV), as if someone spoke
//! {"cmd":"call-muted-talk","talking":true}         the voice unit hears you start (or stop)
//!                                                  talking while muted (VOICE-057, UI-349)
//! {"cmd":"open","project":"storefront"}          a project's board, by name
//! {"cmd":"board","project":"storefront"}         that board as the core has it (cards, notes, ink, views)
//! {"cmd":"doc","path":"docs/intent.md","x":400,"y":300}   a doc card put on the open board
//!                                                  (spec 24), its top left there (the view's
//!                                                  middle without x, y), or its card shown
//!                                                  when the file has one: {docId, card, x, y}
//! {"cmd":"node","id":"…"}                        a node's box in the window as placed now
//!                                                  (points): {x, y, w, h, z, open, selected}
//! {"cmd":"doc-editor","id":"…"}                  a doc's editor as last drawn: {text, sel,
//!                                                  rows: [{start, end, marks, x, y, w, h}], save,
//!                                                  message, focused, raw, ask: {kind: bar |
//!                                                  selection | write, x, y} (what floats over the
//!                                                  text), claude (its turn under way), claudeId,
//!                                                  bar: [Ask Claude…, Comment] boxes, comments:
//!                                                  {words: [{id, start, end}], cards: [{id, x, y,
//!                                                  w, h}] (`draft` the one being written),
//!                                                  drafting, ringed, awaiting}}
//! {"cmd":"rails-ui"}                              rails' pills and add bar as last drawn, and the
//!                                                  chips of tickets being prepared (points):
//!                                                  {pills: [{rail, x, y, w, h}], bar: {rail, text,
//!                                                  focused, x, y, w, h} | null, chips: [{rail, key,
//!                                                  sentence, state, x, y, w, h}], card: {heading,
//!                                                  title, brief, error, chip} | null, kept,
//!                                                  lanes: [{rail, name, text, focused, error,
//!                                                  drafting, guesses ("coming" | [{label,
//!                                                  sentence}] | null), boxes: [{part: field |
//!                                                  guess, x, y, w, h}]}] (RAIL-174's that ask),
//!                                                  grow: {rail, end, making, describe, guesses,
//!                                                  hot, field: {text, focused} | null, menu: {x,
//!                                                  y, w, h}, rows: [{part: guess:<i> | thinking |
//!                                                  describe | empty | field, x, y, w, h}]} | null
//!                                                  (RAIL-190's menu), sentences: [{rail, name,
//!                                                  text, shows: lane | tooltip | none, hovered,
//!                                                  parts: [{part: who | pace | does | order |
//!                                                  rail | told, bit, text, link, x, y, w, h}]}]
//!                                                  (RAIL-187's, parts as drawn in the lane; checks
//!                                                  28 CHECK-105's), job: the rail whose What it
//!                                                  does… is up | null, checks: {pace: [{rail,
//!                                                  text, x, y, w, h}] (RAIL-023's buttons, which
//!                                                  `Checks…` opens the menu under), work: {rail:
//!                                                  Claude's words in its footer} (CHECK-107), menu:
//!                                                  {rail, hot, asking: add | change | null, field:
//!                                                  {text, focused} | null, box: {x, y, w, h}, rows:
//!                                                  [{part: before | line:<id> | ci | add | change |
//!                                                  none | field, x, y, w, h}]} | null (CHECK-101),
//!                                                  stations: [{rail, w, h, stacked, box, frames
//!                                                  (its last drawing asked for the next frame,
//!                                                  RAIL-207), wells:
//!                                                  [{station, count, cols, box, label}], tickets:
//!                                                  [{id, station, index, box, light, live}], beads:
//!                                                  [{id, movedTo, box, light}], preparing: [box]}]
//!                                                  (RAIL-197's as drawn, boxes {x, y, w, h};
//!                                                  light 1, or 0.28 dimmed, RAIL-199; live a
//!                                                  working chip's {time, step, waiting, stepIn,
//!                                                  prs: [{label, checks}], edgeLight: its lap's
//!                                                  phase | null} | null, RAIL-200…RAIL-202),
//!                                                  peek: {ticket, lines, waiting, x, y, w} | null
//!                                                  (RAIL-203's as drawn)}
//! {"cmd":"bar"}                                   the board's prompt bar as last drawn (points):
//!                                                  {text, target, into, open, focused, sending,
//!                                                  takes, attached: [chips, BAR-046], pill: {x, y,
//!                                                  w, h}, toast}
//! {"cmd":"pick","label":"Restore to board"}       the open context menu's row or tile, chosen
//! {"cmd":"wait","ms":300}
//! {"cmd":"idle"}                                    until the window stops drawing
//! {"cmd":"screenshot","path":"/…/scene.light.rust.png"}
//! {"cmd":"window"}                                  the window's number and size
//! {"cmd":"stub","name":"summarize","phases":["done",null],"results":[{…}]}   what summarize answers (spec 11)
//! {"cmd":"stub","name":"pickFolder","path":"/…"}   the folder picker answers this at once
//! {"cmd":"stub","name":"pickFile","path":"/…"}     so does Replace App Key…'s file picker
//! {"cmd":"stub","name":"microphone","allowed":false}   Join's microphone check says no (UI-344)
//! {"cmd":"opened"}                                  pages the app opened in the browser (it only notes
//!                                                  them while driven): {urls}
//! {"cmd":"whats-new","seen":"1.0.15"}              What's new with the slides since that version
//!                                                  (every slide without "seen"): {slides}
//! {"cmd":"usage-note"}                             the note about counting (29 USAGE-190): {due,
//!                                                  open, told (the core heard it was seen),
//!                                                  visible (the window, as the OS has it), boxes:
//!                                                  {card, counted, turnOff, ok}} (points)
//! {"cmd":"terminal","action":"open",…}                the terminal's windows (terminal::driver)
//! {"cmd":"views"}                                   views' frames: live or snapshot, and why
//! {"cmd":"native-click","x":500,"y":300}            a click AppKit routes (into a page, or GPUI);
//!                                                   "button": "right" or "control" (⌃-click);
//!                                                   "queue": true posts a left click through the
//!                                                   app's queue too, as a real one comes
//! {"cmd":"native-mouse","kind":"down","x":500,"y":300}   a left drag's step as AppKit routes it
//!                                                   ("down" | "drag" | "up" | "move")
//! {"cmd":"native-copy"}                             ⌘C as AppKit routes it in an active app:
//!                                                   "gpui" | "responder" | "app" took it
//! {"cmd":"os-pointer","x":500,"y":300,"down":true}   stands in for the OS's pointer and button
//!                                                   (VIEW-170's page drags read them); without
//!                                                   x, y it's the OS's again
//! {"cmd":"hit","x":500,"y":300}                     the native view a click there reaches
//! {"cmd":"responder"}                               the class of the window's first responder
//! {"cmd":"quit"}
//! ```
//!
//! Input is synthetic (`Window::dispatch_event`): it never moves the user's
//! pointer, and the window ignores the real one while driven. Screenshots
//! are the patched GPUI's `Window::render_to_image`: the content only, as
//! the goldens are.

use std::time::Duration;

use gpui::{
    App, AsyncApp, ExternalPaths, FileDropEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, TouchPhase, point, px, size,
};
use nodus_domain::{Event, GroupPatch, MenuCommand, ProjectPatch, SettingsPatch};
use serde_json::{Value, json};

use crate::parity::Parity;
use crate::shell::window;

type Reply = std::sync::mpsc::Sender<Value>;

/// Starts listening when `NODUS_AUTOMATION` is set.
pub fn start(cx: &mut App) {
    let Some(path) = std::env::var_os("NODUS_AUTOMATION").filter(|p| !p.is_empty()) else {
        return;
    };
    // A driven app is mostly covered or off screen: a user-initiated
    // activity keeps App Nap from holding its timers back, and the Mac from
    // idling to sleep under a long run. (A Mac already asleep, with only
    // dark wakes, still needs `caffeinate -s`.)
    let awake = cx.prevent_idle_sleep("Nodus is driven by its test driver");
    cx.spawn(async move |_| {
        if let Ok(guard) = awake.await {
            std::mem::forget(guard);
        }
    })
    .detach();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Value, Reply)>();
    std::thread::Builder::new()
        .name("nodus-automation".into())
        .spawn(move || listen(&path, &tx))
        .ok();
    cx.spawn(async move |cx| {
        while let Some((command, reply)) = rx.recv().await {
            let answer = match run(&command, cx).await {
                Ok(value) => {
                    let mut out = json!({ "ok": true });
                    if !value.is_null() {
                        out["result"] = value;
                    }
                    out
                }
                Err(error) => json!({ "ok": false, "error": error }),
            };
            let _ = reply.send(answer);
        }
    })
    .detach();
}

/// Takes clients one at a time: a Unix socket at `path`, or on Windows the
/// named pipe `path` names (`\\.\pipe\<name>`, as `packaging/smoke.py`
/// opens it).
fn listen(path: &std::ffi::OsStr, tx: &tokio::sync::mpsc::UnboundedSender<(Value, Reply)>) {
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(path);
        let Ok(listener) = std::os::unix::net::UnixListener::bind(path) else {
            return;
        };
        for stream in listener.incoming().flatten() {
            let Ok(writer) = stream.try_clone() else { continue };
            if !serve(stream, writer, tx) {
                return;
            }
        }
    }
    #[cfg(windows)]
    for pipe in nodus_platform::pipe::serve(&path.to_string_lossy()) {
        let Ok(pipe) = pipe else { continue };
        let Ok(writer) = pipe.try_clone() else { continue };
        if !serve(pipe, writer, tx) {
            return;
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (path, tx);
}

/// Answers one client's commands, a JSON line for each line, until it goes.
/// False once the app has gone.
#[cfg(any(unix, windows))]
fn serve(
    reader: impl std::io::Read,
    mut writer: impl std::io::Write,
    tx: &tokio::sync::mpsc::UnboundedSender<(Value, Reply)>,
) -> bool {
    use std::io::BufRead as _;
    for line in std::io::BufReader::new(reader).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(command) => {
                let (reply, answer) = std::sync::mpsc::channel();
                if tx.send((command, reply)).is_err() {
                    return false;
                }
                answer
                    .recv()
                    .unwrap_or_else(|_| json!({ "ok": false, "error": "app gone" }))
            }
            Err(err) => json!({ "ok": false, "error": err.to_string() }),
        };
        if writeln!(writer, "{answer}").and_then(|()| writer.flush()).is_err() {
            break;
        }
    }
    true
}

fn num(v: &Value, key: &str) -> f32 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

async fn run(command: &Value, cx: &mut AsyncApp) -> Result<Value, String> {
    let name = command.get("cmd").and_then(Value::as_str).unwrap_or_default();
    let nodus = cx.update(|cx| cx.global::<window::Core>().0.clone());
    // `"window": "capture"` sends input to, and shoots, the capture panel.
    let panel = command.get("window").and_then(Value::as_str) == Some("capture");
    cx.update(|cx| cx.set_global(Target { panel }));
    if let Some(answer) = crate::capture::automation::run(name, command, &nodus, cx).await {
        return answer;
    }
    match name {
        "resize" => {
            let (w, h) = (num(command, "width"), num(command, "height"));
            with_window(cx, move |window, _| {
                // A screen smaller than the shot keeps a titled window inside it.
                #[cfg(target_os = "macos")]
                crate::mac::make_borderless(window);
                window.resize(size(px(w), px(h)));
            })?;
            Ok(Value::Null)
        }
        "parity" => {
            let frozen = command.get("frozen").and_then(Value::as_bool).unwrap_or(true);
            let now = command.get("now").and_then(Value::as_f64);
            cx.update(|cx| cx.set_global(Parity { frozen, now_ms: now }));
            with_window(cx, |window, _| window.refresh())?;
            Ok(Value::Null)
        }
        // As 0.9.4's scenes replaced `projects:add`: the folder picker
        // answers this path at once instead of showing (projects-toast).
        "stub" if command.get("name").and_then(Value::as_str) == Some("pickFolder") => {
            let path = command
                .get("path")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from);
            cx.update(|cx| cx.set_global(crate::app::PickFolderStub(path)));
            Ok(Value::Null)
        }
        // UI-344: Join's microphone check answers this, without asking macOS.
        "stub" if command.get("name").and_then(Value::as_str) == Some("microphone") => {
            let allowed = command.get("allowed").and_then(Value::as_bool).unwrap_or(true);
            cx.update(|cx| cx.set_global(crate::board::presence::MicrophoneStub(allowed)));
            Ok(Value::Null)
        }
        "stub" if command.get("name").and_then(Value::as_str) == Some("pickFile") => {
            let path = command
                .get("path")
                .and_then(Value::as_str)
                .map(std::path::PathBuf::from);
            cx.update(|cx| cx.set_global(crate::settings::servers::PickFileStub(path)));
            Ok(Value::Null)
        }
        // What's new, which only a packaged build shows, after an update
        // (UPD-096): every slide, or those new since `seen`.
        "whats-new" => {
            use crate::shell::whats_new::slides::{SLIDES, shown_here};
            let seen = command.get("seen").and_then(Value::as_str).map(str::to_owned);
            let here = SLIDES.iter().filter(|s| shown_here(s));
            let slides: Vec<_> = match seen {
                Some(seen) => {
                    let unseen = nodus_core::Unseen { seen: Some(seen) };
                    here.filter(|s| unseen.includes(s.version)).collect()
                }
                None => here.collect(),
            };
            let count = slides.len();
            cx.update(|cx| {
                if let Some(shell) = window::main_shell(cx) {
                    shell.update(cx, |shell, cx| shell.show_whats_new(slides, cx));
                }
            });
            Ok(json!({ "slides": count }))
        }
        "settings" => {
            let label = command.get("section").and_then(Value::as_str).unwrap_or_default();
            let section = crate::settings::Section::ALL
                .into_iter()
                .find(|s| s.label().eq_ignore_ascii_case(label))
                .ok_or_else(|| format!("no section {label}"))?;
            cx.update(|cx| {
                if let Some(shell) = window::main_shell(cx) {
                    let state = shell.read(cx).state.clone();
                    state.update(cx, |s, cx| s.open_settings_at(section, cx));
                }
            });
            Ok(Value::Null)
        }
        "usage-note" => with_window(cx, |window, cx| {
            let shell = window::main_shell(cx).ok_or("no main window")?;
            let shell = shell.read(cx);
            let counting = shell.state.read(cx).settings.as_ref().map(|s| s.count_usage);
            Ok::<_, String>(shell.usage_note.report(counting, window))
        })?,
        "opened" => {
            let urls = cx.update(|cx| {
                cx.try_global::<crate::servers::OpenedUrls>()
                    .map(|o| o.0.clone())
                    .unwrap_or_default()
            });
            Ok(json!({ "urls": urls }))
        }
        // As 0.9.4's scenes replaced an IPC handler: what the merge dialog's
        // summarize answers (each source's phase; results, or none: pending).
        "stub" => {
            let phases = command
                .get("phases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|p| p.as_str().and_then(nodus_domain::SummarizePhase::parse))
                        .collect()
                })
                .unwrap_or_default();
            let results = command
                .get("results")
                .map(|r| serde_json::from_value(r.clone()).map_err(|e| e.to_string()))
                .transpose()?;
            cx.update(|cx| {
                cx.set_global(crate::board::overlays::merge::SummarizeStub { phases, results });
            });
            Ok(Value::Null)
        }
        "core" => core(&nodus, command).await,
        // A GPUI action by name, as its menu item sends it
        // (`{"cmd":"action","name":"nodus::DeleteSelection"}`).
        "action" => {
            let name = command
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let action = cx
                .update(|cx| cx.build_action(&name, None))
                .map_err(|e| e.to_string())?;
            with_window(cx, move |window, cx| window.dispatch_action(action, cx))?;
            Ok(Value::Null)
        }
        "menu" => {
            let command = command.get("command").and_then(Value::as_str).unwrap_or_default();
            let command = MenuCommand::parse(command).ok_or("unknown menu command")?;
            nodus.emit(Event::Menu(command));
            Ok(Value::Null)
        }
        "key" => {
            let spec = command.get("keystroke").and_then(Value::as_str).unwrap_or_default();
            let spec: &'static str = Box::leak(spec.to_owned().into_boxed_str());
            let keystroke = Keystroke::parse(spec).map_err(|e| e.to_string())?;
            with_window(cx, move |window, cx| {
                window.dispatch_keystroke(keystroke, cx);
            })?;
            Ok(Value::Null)
        }
        "key-up" => {
            let spec = command.get("keystroke").and_then(Value::as_str).unwrap_or_default();
            let spec: &'static str = Box::leak(spec.to_owned().into_boxed_str());
            let keystroke = Keystroke::parse(spec).map_err(|e| e.to_string())?;
            with_window(cx, move |window, cx| {
                window.dispatch_event(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
            })?;
            Ok(Value::Null)
        }
        "type" => {
            // Text typed into whatever has the keyboard, a character at a time.
            let text = command
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            with_window(cx, move |window, cx| {
                for ch in text.chars() {
                    let s = ch.to_string();
                    let key = if ch == ' ' {
                        "space".to_owned()
                    } else {
                        s.to_lowercase()
                    };
                    window.dispatch_keystroke(
                        Keystroke {
                            modifiers: Modifiers {
                                shift: ch.is_uppercase(),
                                ..Modifiers::default()
                            },
                            key,
                            key_char: Some(s),
                        },
                        cx,
                    );
                }
            })?;
            Ok(Value::Null)
        }
        "modifiers" => {
            let modifiers = Modifiers {
                platform: command.get("meta").and_then(Value::as_bool).unwrap_or(false),
                control: command.get("ctrl").and_then(Value::as_bool).unwrap_or(false),
                alt: command.get("alt").and_then(Value::as_bool).unwrap_or(false),
                shift: command.get("shift").and_then(Value::as_bool).unwrap_or(false),
                function: false,
            };
            with_window(cx, move |window, cx| {
                window.dispatch_event(
                    PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                        modifiers,
                        capslock: Default::default(),
                    }),
                    cx,
                );
            })?;
            Ok(Value::Null)
        }
        "mouse" => {
            let kind = command
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("click")
                .to_owned();
            let position = point(px(num(command, "x")), px(num(command, "y")));
            let modifiers = Modifiers {
                platform: command.get("meta").and_then(Value::as_bool).unwrap_or(false),
                shift: command.get("shift").and_then(Value::as_bool).unwrap_or(false),
                ..Modifiers::default()
            };
            with_window(cx, move |window, cx| {
                let mv = |button| {
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position,
                        pressed_button: button,
                        modifiers,
                    })
                };
                let down = |button, count| {
                    PlatformInput::MouseDown(MouseDownEvent {
                        button,
                        position,
                        modifiers,
                        click_count: count,
                        first_mouse: false,
                    })
                };
                let up = |button, count| {
                    PlatformInput::MouseUp(MouseUpEvent {
                        button,
                        position,
                        modifiers,
                        click_count: count,
                    })
                };
                let events = match kind.as_str() {
                    "move" => vec![mv(None)],
                    "down" => vec![mv(None), down(MouseButton::Left, 1)],
                    "up" => vec![up(MouseButton::Left, 1)],
                    "drag" => vec![mv(Some(MouseButton::Left))],
                    "right" => vec![mv(None), down(MouseButton::Right, 1), up(MouseButton::Right, 1)],
                    "double" => vec![
                        mv(None),
                        down(MouseButton::Left, 1),
                        up(MouseButton::Left, 1),
                        down(MouseButton::Left, 2),
                        up(MouseButton::Left, 2),
                    ],
                    _ => vec![mv(None), down(MouseButton::Left, 1), up(MouseButton::Left, 1)],
                };
                for event in events {
                    window.dispatch_event(event, cx);
                }
            })?;
            Ok(Value::Null)
        }
        "scroll" => {
            let position = point(px(num(command, "x")), px(num(command, "y")));
            let (dx, dy) = (num(command, "dx"), num(command, "dy"));
            let flag = |key: &str| command.get(key).and_then(Value::as_bool).unwrap_or(false);
            let delta = if flag("lines") {
                ScrollDelta::Lines(point(dx, dy))
            } else {
                ScrollDelta::Pixels(point(px(dx), px(dy)))
            };
            let modifiers = Modifiers {
                platform: flag("meta"),
                control: flag("ctrl"),
                alt: flag("alt"),
                shift: flag("shift"),
                function: false,
            };
            let touch_phase = match command.get("phase").and_then(Value::as_str) {
                Some("started") => TouchPhase::Started,
                Some("ended") => TouchPhase::Ended,
                _ => TouchPhase::Moved,
            };
            with_window(cx, move |window, cx| {
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position,
                        delta,
                        modifiers,
                        touch_phase,
                        source: Default::default(),
                    }),
                    cx,
                );
            })?;
            Ok(Value::Null)
        }
        "pinch" => {
            let position = point(px(num(command, "x")), px(num(command, "y")));
            let delta = num(command, "delta");
            with_window(cx, move |window, cx| {
                window.dispatch_event(
                    PlatformInput::Pinch(gpui::PinchEvent {
                        position,
                        delta,
                        modifiers: Modifiers::default(),
                        phase: TouchPhase::Moved,
                    }),
                    cx,
                );
            })?;
            Ok(Value::Null)
        }
        "files" => {
            // Files from the OS dragged over the window: entered, over, gone.
            let kind = command
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("entered")
                .to_owned();
            let position = point(px(num(command, "x")), px(num(command, "y")));
            let paths: Vec<std::path::PathBuf> = command
                .get("paths")
                .and_then(Value::as_array)
                .map(|p| p.iter().filter_map(Value::as_str).map(Into::into).collect())
                .unwrap_or_default();
            with_window(cx, move |window, cx| {
                let event = match kind.as_str() {
                    "pending" => FileDropEvent::Pending { position },
                    "exited" => FileDropEvent::Exited,
                    "submit" => FileDropEvent::Submit { position },
                    _ => FileDropEvent::Entered {
                        position,
                        paths: ExternalPaths(paths.into()),
                    },
                };
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            })?;
            Ok(Value::Null)
        }
        "emit" => {
            // An event as a domain would send it (the updater's status, until
            // nodus-updater is wired in).
            let what = command.get("event").and_then(Value::as_str).unwrap_or_default();
            let payload = command.get("payload").cloned().unwrap_or(Value::Null);
            let event = match what {
                "updateStatus" => Event::UpdateStatus(serde_json::from_value(payload).map_err(|e| e.to_string())?),
                // Edge builds' status (30 EDGE-011), as the edge builder sends it.
                "edgeStatus" => Event::EdgeStatus(serde_json::from_value(payload).map_err(|e| e.to_string())?),
                "projectsChanged" => Event::ProjectsChanged,
                // A session's status, as the session host reports it.
                "status" => Event::Status {
                    session_id: payload["sessionId"].as_str().unwrap_or_default().to_owned(),
                    status: serde_json::from_value(payload["status"].clone()).map_err(|e| e.to_string())?,
                    live: payload["live"].as_bool().unwrap_or(true),
                },
                // A session's status line, as Claude reports it (board-expanded).
                "usage" => Event::Usage {
                    session_id: payload["sessionId"].as_str().unwrap_or_default().to_owned(),
                    usage: serde_json::from_value(payload["usage"].clone()).map_err(|e| e.to_string())?,
                },
                "captureContext" => Event::CaptureContext(crate::capture::automation::context_patch(&payload)?),
                other => return Err(format!("unknown event {other}")),
            };
            nodus.emit(event);
            Ok(Value::Null)
        }
        "wait" => {
            let ms = command.get("ms").and_then(Value::as_u64).unwrap_or(100);
            cx.background_executor().timer(Duration::from_millis(ms)).await;
            Ok(Value::Null)
        }
        "idle" => {
            // Every finite animation here is shorter than this.
            cx.background_executor().timer(Duration::from_millis(900)).await;
            Ok(Value::Null)
        }
        "window" => {
            let info = with_window(cx, |window, _| {
                let size = window.viewport_size();
                #[cfg(target_os = "macos")]
                let number = crate::mac::window_number(window);
                #[cfg(not(target_os = "macos"))]
                let number: Option<isize> = None;
                json!({ "number": number, "width": f32::from(size.width), "height": f32::from(size.height), "scale": window.scale_factor() })
            })?;
            Ok(info)
        }
        "screenshot" => {
            let path = command
                .get("path")
                .and_then(Value::as_str)
                .ok_or("screenshot needs a path")?
                .to_owned();
            screenshot(cx, &path).await
        }
        "connect" => connect(&nodus, command, cx).await,
        #[cfg(target_os = "macos")]
        "phones" => crate::phones::drive(command, cx).await,
        // UI-343…UI-347: this app's call, the board on show's call as its
        // server last said, and each sender's jitter buffer counts.
        "call" => Ok(call_state(&nodus, cx)),
        // What the call's microphone hears next, as if someone spoke: a WAV
        // file, 48 kHz mono, 16-bit or float (`say -o x.wav
        // --data-format=LEF32@48000`). Echo cancellation takes out anything
        // the speakers play, so a person can't be stood in for that way.
        "call-feed" => {
            let path = command
                .get("path")
                .and_then(Value::as_str)
                .ok_or("call-feed needs a path")?;
            let samples = read_wav(std::path::Path::new(path))?;
            let seconds = samples.len() as f64 / 48_000.0;
            if !nodus.calls().feed(&samples) {
                return Err("not in a call".into());
            }
            Ok(json!({ "seconds": seconds }))
        }
        // The voice unit's muted-speech signal, which no speaker can set off
        // either: `You’re muted` shows under Mute (UI-349).
        "call-muted-talk" => {
            let talking = command.get("talking").and_then(Value::as_bool).unwrap_or(true);
            if !nodus.calls().stand_in_muted_talk(talking) {
                return Err("not in a call".into());
            }
            Ok(json!({ "talking": talking }))
        }
        "open" => {
            // A project's board by name, as a double-click on its folder opens it.
            let name = command.get("project").and_then(Value::as_str).unwrap_or_default();
            let projects = nodus.projects().list().await;
            let id = projects
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.id.clone())
                .ok_or("no such project")?;
            cx.update(|cx| {
                if let Some(shell) = window::main_shell(cx) {
                    let state = shell.read(cx).state.clone();
                    state.update(cx, |s, cx| s.navigate(crate::state::Route::Board(id), cx));
                }
            });
            Ok(Value::Null)
        }
        "terminal" => crate::terminal::driver::run(command, cx).await,
        // The step New doc, drops and the session tools share (spec 24).
        "doc" => {
            let path = command
                .get("path")
                .and_then(Value::as_str)
                .ok_or("doc needs a path")?
                .to_owned();
            let at = match (
                command.get("x").and_then(Value::as_f64),
                command.get("y").and_then(Value::as_f64),
            ) {
                (Some(x), Some(y)) => Some(nodus_board::geometry::Point { x, y }),
                _ => None,
            };
            let task = cx
                .update(|cx| {
                    let canvas = window::main_shell(cx)?.read(cx).board()?.clone();
                    Some(canvas.update(cx, |c, cx| c.put_doc(path, at, cx)))
                })
                .ok_or("no board open")?;
            let put = task.await.map_err(|e| e.message().to_owned())?;
            Ok(json!({ "docId": put.doc.id, "card": put.card.as_str(), "x": put.doc.x, "y": put.doc.y }))
        }
        // A node's box in the window as it's placed now, and whether a doc
        // is open in place (DOC-030).
        "node" => {
            let id = command
                .get("id")
                .and_then(Value::as_str)
                .ok_or("node needs an id")?
                .to_owned();
            cx.update(|cx| {
                let canvas = window::main_shell(cx)?.read(cx).board()?.clone();
                let canvas = canvas.read(cx);
                let (x, y, w, h, z) = canvas.node_on_screen(&id)?;
                let open = canvas
                    .board
                    .as_ref()
                    .and_then(|b| b.docs.iter().find(|d| d.id == id))
                    .map(nodus_domain::BoardDoc::is_open);
                let selected = canvas.node(&id).is_some_and(|n| n.selected);
                Some(json!({ "x": x, "y": y, "w": w, "h": h, "z": z, "open": open, "selected": selected }))
            })
            .ok_or_else(|| format!("no node {id}"))
        }
        // Spec 23 TICKET-010, TICKET-066, TICKET-067: rails' pills, the add
        // bar, the chips of tickets being prepared, the ticket card's draft.
        "bar" => with_window(cx, |_, cx| {
            let canvas = window::main_shell(cx).and_then(|s| s.read(cx).board().cloned());
            canvas
                .map(|c| c.read(cx).bar_report(cx))
                .ok_or_else(|| "no board".to_owned())
        })?,
        "rails-ui" => with_window(cx, |window, cx| {
            let canvas = window::main_shell(cx).and_then(|s| s.read(cx).board().cloned());
            canvas
                .map(|c| c.read(cx).rails_report(window, cx))
                .ok_or_else(|| "no board".to_owned())
        })?,
        // A doc's editor as last drawn (spec 24): its text, selection, the
        // rows of its lines on screen, what its title bar and message line
        // say, whether it has the keyboard and shows the raw markdown.
        "doc-editor" => {
            let id = command
                .get("id")
                .and_then(Value::as_str)
                .ok_or("doc-editor needs an id")?
                .to_owned();
            with_window(cx, move |window, cx| {
                let editor = crate::doc_editor::find(&id, cx).ok_or_else(|| format!("no editor for {id}"))?;
                let e = editor.read(cx);
                let rect = |b: &gpui::Bounds<gpui::Pixels>| {
                    json!({
                        "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
                        "w": f32::from(b.size.width), "h": f32::from(b.size.height),
                    })
                };
                let rows: Vec<Value> = e
                    .rows()
                    .into_iter()
                    .map(|(range, b, marks)| {
                        json!({
                            "start": range.start, "end": range.end, "marks": marks,
                            "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
                            "w": f32::from(b.size.width), "h": f32::from(b.size.height),
                        })
                    })
                    .collect();
                let sel = e.selection();
                let comments = {
                    let margin = crate::doc_editor::comments::find(&id, cx).map(|m| m.read(cx));
                    let words: Vec<Value> = e
                        .comment_spots(cx)
                        .iter()
                        .map(|(cid, at)| {
                            json!({ "id": cid, "start": at.as_ref().map(|r| r.start), "end": at.as_ref().map(|r| r.end) })
                        })
                        .collect();
                    let cards: Option<Vec<Value>> = margin.map(|m| {
                        m.drawn()
                            .into_iter()
                            .map(|(cid, b)| {
                                let mut r = rect(&b);
                                r["id"] = json!(cid);
                                r
                            })
                            .collect()
                    });
                    let awaiting: Option<Vec<String>> = margin.map(|m| {
                        let mut ids: Vec<String> = m.awaiting().into_iter().collect();
                        ids.sort();
                        ids
                    });
                    json!({
                        "words": words,
                        "cards": cards,
                        "drafting": margin.is_some_and(crate::doc_editor::comments::CommentMargin::drafting),
                        "ringed": margin.and_then(|m| m.ringed().map(str::to_owned)),
                        "awaiting": awaiting,
                    })
                };
                // The message line: the editor's own news, else who changed the file.
                let message = e.message().map(|m| m.text).or_else(|| {
                    let state = window::main_shell(cx)?.read(cx).state.clone();
                    let s = state.read(cx);
                    let board = s.board.as_ref()?;
                    let doc = board.docs.iter().find(|d| d.id == id)?;
                    let title = |sid: &str| {
                        board
                            .cards
                            .iter()
                            .find(|c| c.node.session_id == sid)
                            .map(crate::board::layout::card_title)
                    };
                    let now = crate::parity::now_ms(cx);
                    crate::board::docs::change_message(&doc.path, s.docs.changes.get(&id), now, title)
                });
                Ok(json!({
                    "text": e.text(),
                    "sel": [sel.start, sel.end],
                    "rows": rows,
                    "save": e.save_state().map(|s| s.label()),
                    "message": message,
                    "focused": e.focus.is_focused(window),
                    "raw": crate::doc_editor::shows_raw(&id, cx),
                    // DOC-090…DOC-094: what floats over the text, and its Claude.
                    "ask": e.ask_float().map(|(kind, p)| json!({
                        "kind": kind, "x": f32::from(p.x), "y": f32::from(p.y),
                    })),
                    "claude": e.claude_working(),
                    "claudeId": e.claude_id(cx),
                    // DOC-090, DOC-111…DOC-114: the bar's buttons, the
                    // threads' words in the text and their cards in the margin.
                    "bar": e.bar_buttons().iter().map(rect).collect::<Vec<_>>(),
                    "comments": comments,
                }))
            })?
        }
        // The open context menu's row or tile with this label, chosen as a click
        // chooses it (closes, then runs); the labels when there's none.
        "pick" => {
            let want = command
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            with_window(cx, move |window, cx| {
                let shell = window::main_shell(cx).ok_or("no main window")?;
                let layer = shell.read(cx).menus.clone();
                let items = layer
                    .read(cx)
                    .menu
                    .as_ref()
                    .map(|m| m.items.clone())
                    .unwrap_or_default();
                use crate::components::context_menu::MenuItem;
                let choices = items.into_iter().flat_map(|item| match item {
                    MenuItem::Item {
                        label,
                        disabled,
                        on_select,
                        ..
                    } => vec![(label, (!disabled).then_some(on_select))],
                    MenuItem::Tiles(tiles) => tiles.into_iter().map(|t| (t.label, Some(t.on_select))).collect(),
                    MenuItem::Separator | MenuItem::Custom(_) => Vec::new(),
                });
                let mut labels = Vec::new();
                for (label, on_select) in choices {
                    if let Some(on_select) = on_select.filter(|_| label.as_ref() == want) {
                        layer.update(cx, |l, cx| l.close(window, cx));
                        on_select(window, cx);
                        return Ok(Value::Null);
                    }
                    labels.push(label.to_string());
                }
                Err(format!("no item {want:?} in {labels:?}"))
            })?
        }
        // A project's board as the core has it now (by name or id).
        "board" => {
            let key = command.get("project").and_then(Value::as_str).unwrap_or_default();
            let projects = nodus.projects().list().await;
            let id = projects
                .iter()
                .find(|p| p.name == key || p.id == key)
                .map(|p| p.id.clone())
                .ok_or("no such project")?;
            let board = nodus.board().load(&id).await.map_err(|e| e.ipc_message())?;
            let mut out = serde_json::to_value(board).map_err(|e| e.to_string())?;
            // Where the board is on screen now (its saved viewport lags).
            let live = cx.update(|cx| {
                let shell = window::main_shell(cx)?;
                let open = shell.read(cx).state.read(cx).route.project_id() == Some(id.as_str());
                let canvas = shell.read(cx).board()?.read(cx);
                open.then(|| serde_json::to_value(canvas.viewport).ok()).flatten()
            });
            out["liveViewport"] = live.unwrap_or(Value::Null);
            Ok(out)
        }
        // The menu bar as AppKit shows it, its own additions included.
        "menus" => {
            #[cfg(target_os = "macos")]
            // Outside an update: AppKit asks the app to validate the items.
            let menus = crate::mac::menu_bar();
            #[cfg(not(target_os = "macos"))]
            let menus = Value::Null;
            Ok(menus)
        }
        // Views' frames: live or behind a snapshot, and why (spec 04).
        "views" => Ok(cx.update(|cx| crate::views::frames::describe(cx))),
        // A click AppKit routes itself (into a page's webview, or GPUI), and
        // which view a click at a point would reach.
        #[cfg(target_os = "macos")]
        "native-click" => {
            let (x, y) = (f64::from(num(command, "x")), f64::from(num(command, "y")));
            let number = with_window(cx, |window, _| crate::mac::window_number(window))?.ok_or("no window")?;
            let button = command.get("button").and_then(Value::as_str).unwrap_or("left");
            let queued = command.get("queue") == Some(&Value::Bool(true));
            crate::views::native_click(number, x, y, button == "right", button == "control", queued);
            Ok(Value::Null)
        }
        #[cfg(target_os = "macos")]
        "native-mouse" => {
            let (x, y) = (f64::from(num(command, "x")), f64::from(num(command, "y")));
            let number = with_window(cx, |window, _| crate::mac::window_number(window))?.ok_or("no window")?;
            let kind = command.get("kind").and_then(Value::as_str).unwrap_or("move").to_owned();
            crate::views::native_mouse(number, x, y, &kind);
            Ok(Value::Null)
        }
        #[cfg(target_os = "macos")]
        "native-copy" => {
            let number = with_window(cx, |window, _| crate::mac::window_number(window))?.ok_or("no window")?;
            let (tx, rx) = tokio::sync::oneshot::channel();
            crate::views::native_copy(number, move |took| {
                let _ = tx.send(took);
            });
            Ok(Value::String(rx.await.map_err(|e| e.to_string())?.to_owned()))
        }
        // Keys typed as AppKit delivers them (the platform's path, not GPUI's
        // dispatch): lowercase letters and spaces.
        #[cfg(target_os = "macos")]
        "native-keys" => {
            let text = command
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let number = with_window(cx, |window, _| crate::mac::window_number(window))?.ok_or("no window")?;
            crate::views::native_keys(number, text);
            Ok(Value::Null)
        }
        #[cfg(target_os = "macos")]
        "responder" => Ok(Value::String(with_window(cx, |window, _| {
            crate::views::responder_class(window)
        })?)),
        #[cfg(target_os = "macos")]
        "hit" => {
            let (x, y) = (f64::from(num(command, "x")), f64::from(num(command, "y")));
            Ok(Value::String(with_window(cx, move |window, _| {
                crate::views::hit_class(window, x, y)
            })?))
        }
        "os-pointer" => {
            let place = command
                .get("x")
                .is_some()
                .then(|| crate::board::ticket_drag::DriverPointer {
                    x: num(command, "x"),
                    y: num(command, "y"),
                    down: command.get("down") == Some(&Value::Bool(true)),
                });
            cx.update(|cx| {
                match place {
                    Some(p) => cx.set_global(p),
                    None if cx.has_global::<crate::board::ticket_drag::DriverPointer>() => {
                        cx.remove_global::<crate::board::ticket_drag::DriverPointer>();
                    }
                    None => {}
                }
                // A page's drag reads it at the board's next frame.
                cx.refresh_windows();
            });
            Ok(Value::Null)
        }
        "quit" => {
            cx.update(|cx| cx.quit());
            Ok(Value::Null)
        }
        other => Err(format!("unknown command {other}")),
    }
}

/// Which window a command is for: the main one, or the capture panel.
#[derive(Default)]
struct Target {
    panel: bool,
}

impl gpui::Global for Target {}

fn with_window<R>(cx: &mut AsyncApp, f: impl FnOnce(&mut gpui::Window, &mut App) -> R) -> Result<R, String> {
    cx.update(|cx| {
        if cx.try_global::<Target>().is_some_and(|t| t.panel) {
            let handle = crate::capture::PanelSlot::live(cx).ok_or("no capture panel")?;
            return gpui::AppContext::update_window(cx, handle.into(), |_, window, cx| f(window, cx))
                .map_err(|e| e.to_string());
        }
        let handle = window::main_window(cx).ok_or("no main window")?;
        // Through the window, not its root view: input dispatched here
        // reaches views that update the root themselves.
        gpui::AppContext::update_window(cx, handle.into(), |_, window, cx| {
            // A driven window is often covered by others, and GPUI stops
            // drawing a covered window: draw the current state first, so
            // input hits what's there now and a shot shows it, running what
            // the last frames left for the next one (a field taking the
            // focus two frames on), as those frames would.
            for _ in 0..2 {
                window.run_next_frame_callbacks(cx);
                window.draw(cx).clear(cx);
            }
            f(window, cx)
        })
        .map_err(|e| e.to_string())
    })
}

/// Saves the window's last frame as a PNG, at the drawable's size (device
/// pixels), drawn again offscreen by the patched GPUI: what GPUI draws and
/// nothing else, so no traffic lights, as the goldens have none.
async fn screenshot(cx: &mut AsyncApp, path: &str) -> Result<Value, String> {
    // Views' pages are WebKit's, which can be slow to start: pages that
    // should show as pictures get theirs first (up to 5s), or the shot holds
    // their empty bodies.
    for _ in 0..100 {
        if cx.update(|cx| crate::views::swap::pictures_ready(cx)) {
            break;
        }
        cx.background_executor().timer(Duration::from_millis(50)).await;
    }
    // Let the frame in flight land first.
    cx.background_executor().timer(Duration::from_millis(50)).await;
    let mut image = with_window(cx, |window, _| window.render_to_image().map_err(|e| e.to_string()))??;
    // GPUI draws sRGB values and the window shows them as sRGB (the patched
    // GPUI tags its layer so); the goldens hold what Chromium sent a Display P3
    // screen. Converted, the two compare value for value.
    for pixel in image.pixels_mut() {
        // A see-through window (the capture panel) reads back premultiplied;
        // the goldens' PNGs are straight alpha. Opaque pixels don't change.
        let a = pixel[3];
        if a > 0 && a < 255 {
            for c in 0..3 {
                pixel[c] = ((u16::from(pixel[c]) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8;
            }
        }
        let [r, g, b] = srgb_to_display_p3([pixel[0], pixel[1], pixel[2]]);
        pixel[0] = r;
        pixel[1] = g;
        pixel[2] = b;
    }
    image.save(path).map_err(|e| e.to_string())?;
    Ok(json!({ "path": path, "width": image.width(), "height": image.height() }))
}

/// An sRGB colour in Display P3 (same white point and transfer curve; the
/// primaries differ).
pub fn srgb_to_display_p3(rgb: [u8; 3]) -> [u8; 3] {
    fn linear(v: u8) -> f64 {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    fn encode(v: f64) -> u8 {
        let v = v.clamp(0.0, 1.0);
        let v = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0).round() as u8
    }
    let [r, g, b] = rgb.map(linear);
    [
        encode(0.822_462_1 * r + 0.177_538 * g),
        encode(0.033_194_1 * r + 0.966_805_8 * g),
        encode(0.017_082_7 * r + 0.072_397_4 * g + 0.910_519_9 * b),
    ]
}

/// Calls a core command by its `window.api` name.
/// `connect`: adds the server as Connect to Server… does, then links the
/// projects asked for, by name or id, or all of them.
async fn connect(nodus: &nodus_core::Nodus, command: &Value, cx: &mut AsyncApp) -> Result<Value, String> {
    let field = |key: &str| command.get(key).and_then(Value::as_str).unwrap_or_default();
    let server = nodus
        .servers()
        .add(field("url"), field("token"))
        .await
        .map_err(|e| e.message)?;
    // Its projects can be asked for once it's connected.
    for _ in 0..150 {
        if nodus
            .servers()
            .status(&server.id)
            .is_some_and(|s| s.state == nodus_domain::ServerState::Connected)
        {
            break;
        }
        cx.background_executor().timer(Duration::from_millis(100)).await;
    }
    let wanted: Option<Vec<String>> = match command.get("link") {
        Some(Value::String(all)) if all == "all" => None,
        Some(Value::Array(names)) => Some(names.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
        _ => Some(Vec::new()),
    };
    let mut linked = Vec::new();
    if wanted.as_ref().is_none_or(|w| !w.is_empty()) {
        let theirs = nodus.servers().projects(&server.id).await.map_err(|e| e.message)?;
        for project in theirs {
            let pick = wanted
                .as_ref()
                .is_none_or(|w| w.iter().any(|n| *n == project.name || *n == project.id));
            if pick {
                let project = nodus
                    .servers()
                    .link(&server.id, &project.id)
                    .await
                    .map_err(|e| e.message)?;
                linked.push(project);
            }
        }
    }
    Ok(serde_json::json!({ "server": server, "linked": linked }))
}

/// The driver's `call`: `{mine, people, joining, notice, stats}`. `mine` is
/// this app's call or null; `people` the board on show's call (or, on the
/// grid, this app's call's); `stats` each sender's jitter buffer counts in
/// this app's call, by slot, wherever the app is.
fn call_state(nodus: &nodus_core::Nodus, cx: &mut AsyncApp) -> Value {
    let mine = nodus.calls().current();
    let (people, joining, notice, in_mine, muted_hint) = cx.update(|cx| {
        let Some(shell) = window::main_shell(cx) else {
            return (Vec::new(), false, None, Vec::new(), false);
        };
        let state = shell.read(cx).state.read(cx);
        let project = state
            .route
            .project_id()
            .map(str::to_owned)
            .or_else(|| mine.as_ref().map(|c| c.project_id.clone()));
        let peers = state.peers.read(cx);
        let muted_hint = peers.muted_hint();
        let in_mine = mine
            .as_ref()
            .map_or_else(Vec::new, |c| peers.call_people(&c.project_id).to_vec());
        match project {
            Some(project) => (
                peers.call_people(&project).to_vec(),
                peers.joining(&project),
                peers
                    .notice(&project)
                    .map(|n| json!({ "message": n.message, "microphone": n.microphone })),
                in_mine,
                muted_hint,
            ),
            None => (Vec::new(), false, None, in_mine, muted_hint),
        }
    });
    let slots: Vec<u8> = in_mine.iter().map(|p| p.slot).collect();
    let stats: serde_json::Map<String, Value> = nodus
        .calls()
        .stats(&slots)
        .into_iter()
        .map(|(slot, s)| {
            let counts = json!({
                "received": s.received, "played": s.played, "fec": s.fec, "concealed": s.concealed,
                "skipped": s.skipped, "late": s.late, "gaps": s.gaps, "spurts": s.spurts,
            });
            (slot.to_string(), counts)
        })
        .collect();
    let mine = mine.map(|c| {
        json!({
            "server": c.server_id, "project": c.project_id, "phase": format!("{:?}", c.phase),
            "slot": c.slot, "muted": c.muted, "prompting": c.prompting,
            "talkingWhileMuted": c.talking_while_muted, "mutedHint": muted_hint, "me": c.me,
            "levels": c.levels, "deviceError": c.device_error,
        })
    });
    json!({ "mine": mine, "people": people, "joining": joining, "notice": notice, "stats": stats })
}

/// A WAV file's samples as 48 kHz mono floats: 16-bit PCM or 32-bit float.
fn read_wav(path: &std::path::Path) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let (mut format, mut at) = (None, 12);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]]) as usize;
        let body = bytes.get(at + 8..at + 8 + len).ok_or("a WAV chunk runs past the end")?;
        match id {
            b"fmt " if body.len() >= 16 => {
                let kind = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                format = Some((kind, channels, rate, bits));
            }
            b"data" => {
                return match format {
                    Some((1, 1, 48_000, 16)) => Ok(body
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0)
                        .collect()),
                    // 0xFFFE: WAVE_FORMAT_EXTENSIBLE, as `say` writes float.
                    Some((3 | 0xfffe, 1, 48_000, 32)) => {
                        Ok(body.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
                    }
                    other => Err(format!("not 48 kHz mono 16-bit or float: {other:?}")),
                };
            }
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    Err("no data in the WAV file".into())
}

async fn core(nodus: &nodus_core::Nodus, command: &Value) -> Result<Value, String> {
    let method = command.get("method").and_then(Value::as_str).unwrap_or_default();
    let args = command
        .get("args")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
    let text = |i: usize| arg(i).as_str().unwrap_or_default().to_owned();
    let err = |e: nodus_core::CommandError| e.ipc_message();
    match method {
        "settings.get" => serde_json::to_value(nodus.settings().get().await).map_err(|e| e.to_string()),
        "settings.update" => {
            let patch: SettingsPatch = serde_json::from_value(arg(0)).map_err(|e| e.to_string())?;
            serde_json::to_value(nodus.settings().update(patch).await).map_err(|e| e.to_string())
        }
        "projects.list" => serde_json::to_value(nodus.projects().list().await).map_err(|e| e.to_string()),
        "projects.add" => {
            let path = arg(0).as_str().map(str::to_owned);
            serde_json::to_value(nodus.projects().add(path).await.map_err(err)?).map_err(|e| e.to_string())
        }
        "projects.update" => {
            let patch: ProjectPatch = serde_json::from_value(arg(1)).map_err(|e| e.to_string())?;
            serde_json::to_value(nodus.projects().update(&text(0), patch).await.map_err(err)?)
                .map_err(|e| e.to_string())
        }
        "projects.remove" => {
            nodus.projects().remove(&text(0)).await;
            Ok(Value::Null)
        }
        "groups.list" => serde_json::to_value(nodus.groups().list().await).map_err(|e| e.to_string()),
        "groups.create" => serde_json::to_value(nodus.groups().create(&text(0)).await).map_err(|e| e.to_string()),
        "groups.update" => {
            let patch: GroupPatch = serde_json::from_value(arg(1)).map_err(|e| e.to_string())?;
            serde_json::to_value(nodus.groups().update(&text(0), patch).await.map_err(err)?).map_err(|e| e.to_string())
        }
        "groups.remove" => {
            nodus.groups().remove(&text(0)).await;
            Ok(Value::Null)
        }
        "menuCommand" => {
            nodus.app().menu_command(&text(0)).await;
            Ok(Value::Null)
        }
        "projects.stats" => serde_json::to_value(nodus.projects().stats().await).map_err(|e| e.to_string()),
        "sessions.create" => {
            let opts: nodus_domain::CreateSessionOptions = serde_json::from_value(arg(1)).map_err(|e| e.to_string())?;
            serde_json::to_value(nodus.sessions().create(&text(0), &opts).await.map_err(err)?)
                .map_err(|e| e.to_string())
        }
        "sessions.kill" => {
            nodus.sessions().kill(&text(0)).await;
            Ok(Value::Null)
        }
        "sessions.deliver" => {
            let delivery = nodus
                .sessions()
                .deliver(&text(0), &text(1), &text(2))
                .await
                .map_err(err)?;
            Ok(Value::String(format!("{delivery:?}")))
        }
        "sessions.queue" => serde_json::to_value(nodus.sessions().queue(&text(0))).map_err(|e| e.to_string()),
        // Keys typed into a running session's terminal, as the user types them.
        "sessions.write" => {
            nodus.sessions().write(&text(0), &text(1));
            Ok(Value::Null)
        }
        "updates.status" => serde_json::to_value(nodus.updates().status().await).map_err(|e| e.to_string()),
        "edge.status" => serde_json::to_value(nodus.edge().status().await).map_err(|e| e.to_string()),
        "edge.size" => Ok(Value::from(nodus.edge().size().await)),
        "voice.keySource" => serde_json::to_value(nodus.voice().key_source().await).map_err(|e| e.to_string()),
        "servers.list" => serde_json::to_value(nodus.servers().list().await).map_err(|e| e.to_string()),
        "servers.projects" => {
            serde_json::to_value(nodus.servers().projects(&text(0)).await.map_err(err)?).map_err(|e| e.to_string())
        }
        "servers.link" => serde_json::to_value(nodus.servers().link(&text(0), &text(1)).await.map_err(err)?)
            .map_err(|e| e.to_string()),
        "servers.unlink" => {
            nodus.servers().unlink(&text(0)).await.map_err(err)?;
            Ok(Value::Null)
        }
        "servers.remove" => {
            nodus.servers().remove(&text(0)).await;
            Ok(Value::Null)
        }
        other => Err(format!("unknown core method {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srgb_to_display_p3_as_chromium_shows_it() {
        // --accent, as the goldens hold it.
        let [r, g, b] = srgb_to_display_p3([0x00, 0x7a, 0xff]);
        assert!(
            r.abs_diff(0x35) <= 1 && g.abs_diff(0x79) <= 1 && b.abs_diff(0xfa) <= 4,
            "{r:x} {g:x} {b:x}"
        );
        // Greys don't move.
        assert_eq!(srgb_to_display_p3([0xf5, 0xf5, 0xf4]), [0xf5, 0xf5, 0xf4]);
    }
}
