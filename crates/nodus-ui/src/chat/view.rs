//! The chat view's state: following the transcript, the rows the list shows,
//! what the composer sends where, and when the terminal is docked.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui::component::input::{InputEvent, TextareaState};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FollowMode, Global, InteractiveElement,
    IntoElement, ListAlignment, ListState, ParentElement, Render, StatefulInteractiveElement as _, Styled,
    Subscription, Task, WeakEntity, Window, div, list, px, relative,
};
use nodus_board::mention::{Composed, Mention};
use nodus_core::ChatSource;
use nodus_domain::{Answers, CaptureAttachment, ChatEntry, QueuedPrompt, SessionCard, SessionStatus};
use nodus_transcripts::ChatLog;
use serde_json::Value;

use crate::components::attach::Destination;
use crate::components::mention::Mentions as _;
use crate::state::AppState;
use crate::terminal::actions::card;
use crate::terminal::host::{HostEvent, TerminalHost};
use crate::terminal::store::{Terminals, TerminalsEvent};
use crate::theme::{self, fonts};
use crate::usage::{Feature, Via};

/// How often the transcript is looked at while the chat is up (CHAT-018).
const POLL: Duration = Duration::from_millis(250);

/// How often a server session's transcript is asked for while the session
/// isn't running, when nothing is writing to it (SRV-166).
const POLL_IDLE: Duration = Duration::from_secs(2);

/// The chat views on screen, by session, so the card's mic and wake reach
/// the composer rather than the terminal (CHAT-030).
#[derive(Default)]
pub struct ChatViews(HashMap<String, WeakEntity<ChatView>>);

impl Global for ChatViews {}

impl ChatViews {
    /// The chat showing a session, if one is.
    pub fn get(session_id: &str, cx: &App) -> Option<Entity<ChatView>> {
        cx.try_global::<Self>()?.0.get(session_id)?.upgrade()
    }

    fn put(session_id: &str, view: WeakEntity<ChatView>, cx: &mut App) {
        cx.default_global::<Self>().0.insert(session_id.to_owned(), view);
    }
}

/// One row of the list: a message, one of Claude's blocks, or a run of tool
/// calls drawn together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    User(usize),
    Entry(usize),
    /// Entries `start..end`, all tool calls.
    Tools(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    pub kind: RowKind,
    /// The first of Claude's rows after the user spoke: it carries the name.
    pub header: bool,
    /// Claude's last words in a turn it used tools in, which sum it up
    /// (CHAT-051).
    pub summary: bool,
    /// Claude's last words in a turn, which a fork can start after (CHAT-054).
    pub fork: bool,
}

impl Row {
    fn end(&self) -> usize {
        match self.kind {
            RowKind::User(i) | RowKind::Entry(i) => i + 1,
            RowKind::Tools(_, end) => end,
        }
    }
}

/// CHAT-009: consecutive tool calls make one row; Claude's first row after
/// the user's carries its name.
pub(crate) fn rows_of(entries: &[ChatEntry]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut claude_spoke = false;
    let mut i = 0;
    while i < entries.len() {
        let entry = &entries[i];
        if entry.is_user() {
            rows.push(Row {
                kind: RowKind::User(i),
                header: false,
                summary: false,
                fork: false,
            });
            claude_spoke = false;
            i += 1;
            continue;
        }
        if let ChatEntry::Notice { .. } | ChatEntry::Error { .. } = entry {
            rows.push(Row {
                kind: RowKind::Entry(i),
                header: false,
                summary: false,
                fork: false,
            });
            i += 1;
            continue;
        }
        let header = !claude_spoke;
        claude_spoke = true;
        if let ChatEntry::Tool { .. } = entry {
            let start = i;
            while i < entries.len() && matches!(entries[i], ChatEntry::Tool { .. }) {
                i += 1;
            }
            rows.push(Row {
                kind: RowKind::Tools(start, i),
                header,
                summary: false,
                fork: false,
            });
            continue;
        }
        rows.push(Row {
            kind: RowKind::Entry(i),
            header,
            summary: false,
            fork: false,
        });
        i += 1;
    }
    mark_summaries(&mut rows, entries);
    mark_forks(&mut rows, entries);
    rows
}

/// CHAT-054: a fork can start after Claude's words that end a turn: those
/// with nothing after them before the user's next message (or the chat's
/// end) but notices. Whether the turn is over yet is the view's to say.
fn mark_forks(rows: &mut [Row], entries: &[ChatEntry]) {
    for r in 0..rows.len() {
        let RowKind::Entry(i) = rows[r].kind else {
            continue;
        };
        if !matches!(entries[i], ChatEntry::Text { .. }) {
            continue;
        }
        rows[r].fork = rows[r + 1..]
            .iter()
            .take_while(|next| !matches!(next.kind, RowKind::User(j) if entries[j].starts_turn()))
            .all(|next| matches!(next.kind, RowKind::Entry(j) if matches!(entries[j], ChatEntry::Notice { .. })));
    }
}

/// CHAT-051: a turn's summary is Claude's words after it used a tool, with
/// nothing after them before the user's next message (or the chat's end)
/// but notices, and none of those `Interrupted` (an API error the turn
/// ended on isn't a notice).
fn mark_summaries(rows: &mut [Row], entries: &[ChatEntry]) {
    let mut used_tools = false;
    for r in 0..rows.len() {
        let i = match rows[r].kind {
            RowKind::User(i) => {
                // CHAT-050: what was sent while Claude worked is in its turn.
                if entries[i].starts_turn() {
                    used_tools = false;
                }
                continue;
            }
            RowKind::Tools(..) => {
                used_tools = true;
                continue;
            }
            // A consultation is an Agent call (CONS-034).
            RowKind::Entry(i) if matches!(entries[i], ChatEntry::Consult { .. }) => {
                used_tools = true;
                continue;
            }
            RowKind::Entry(i) => i,
        };
        if !used_tools || !matches!(entries[i], ChatEntry::Text { .. }) {
            continue;
        }
        rows[r].summary = rows[r + 1..]
            .iter()
            .take_while(|next| !matches!(next.kind, RowKind::User(j) if entries[j].starts_turn()))
            .all(|next| match next.kind {
                RowKind::Entry(j) => matches!(&entries[j], ChatEntry::Notice { text, .. } if text != "Interrupted"),
                _ => false,
            });
    }
}

/// Where the session's terminal is: docked under the chat or out of sight.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Dock {
    pub open: bool,
    /// Opened by the chat itself (Claude asked, a slash command ran), so it
    /// closes again when that's over.
    pub auto: bool,
}

/// A message sent while Claude worked, which Claude Code holds until its
/// next step (CHAT-052).
pub(crate) struct Handed {
    pub id: String,
    pub text: String,
    /// The chat's entries when it was sent: it's one that comes after.
    before: HashSet<String>,
}

/// Words compared as the user said them, whatever the spacing.
fn said(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// CHAT-052: what was sent while Claude worked goes from the queue's box
/// once the transcript has it, as the user's message at Claude's next step
/// (CHAT-050) or at the turn's end: a message of the user's the chat didn't
/// have when it was sent. It's matched by its words, else the oldest goes,
/// as Claude Code may have changed them (a long paste).
fn took_handed(handed: &mut Vec<Handed>, entries: &[ChatEntry]) {
    for entry in entries {
        if handed.is_empty() {
            return;
        }
        let ChatEntry::User {
            id,
            text,
            queued: false,
            ..
        } = entry
        else {
            continue;
        };
        let after: Vec<usize> = (0..handed.len()).filter(|&i| !handed[i].before.contains(id)).collect();
        let Some(&oldest) = after.first() else {
            continue;
        };
        let words = said(text);
        let at = after
            .iter()
            .copied()
            .find(|&i| said(&handed[i].text) == words)
            .unwrap_or(oldest);
        handed.remove(at);
        // Each poll reads every entry again: this one took its message.
        for h in handed.iter_mut() {
            h.before.insert(id.clone());
        }
    }
}

pub struct ChatView {
    pub(crate) state: Entity<AppState>,
    pub session_id: String,
    pub(crate) project_id: String,
    pub(crate) terminal: Entity<TerminalHost>,
    log: Option<Arc<Mutex<ChatLog>>>,
    /// The transcript is its server's, asked for with `session:chat` (SRV-166).
    pub(crate) remote: bool,
    pub(crate) entries: Arc<[ChatEntry]>,
    pub(crate) loaded: bool,
    pub(crate) rows: Vec<Row>,
    pub(crate) list: ListState,
    pub(crate) composer: Entity<TextareaState>,
    /// The composer's `/` menu (CHAT-042).
    pub(crate) slash: super::slash::SlashMenu,
    /// The composer's `@` picker (CHAT-056).
    pub(crate) mention: crate::components::mention::MentionMenu,
    /// Claude's charts and forms, read once each.
    pub(crate) shows: super::shows::Shows,
    /// Tool runs shown in full, by their first call's id.
    pub(crate) opened: HashSet<String>,
    /// When entries that came in while the chat was up arrived, by id, so
    /// they move in (CHAT-040).
    pub(crate) born: HashMap<String, Instant>,
    /// When Claude's turn started, as this chat saw it: the clock its
    /// working motion runs on (CHAT-019).
    pub(crate) working_since: Option<Instant>,
    /// When Claude's last turn ended, so the working line eases away
    /// (MOTION-040).
    pub(crate) turn_ended: Option<Instant>,
    /// When tool calls that ran while the chat was up finished, by id, so
    /// their ticks spring in (MOTION-042).
    pub(crate) finished: HashMap<String, Instant>,
    /// Consultations the user opened (true) or folded by hand, which holds
    /// while the chat is up (CONS-042).
    pub(crate) consult_open: HashMap<String, bool>,
    /// When consultations whose copy worked while the chat was up stopped
    /// working, by id, so they fold and their dot fades in (CONS-043).
    pub(crate) consult_ended: HashMap<String, Instant>,
    /// Each consultation's talk's height as last laid out, which it folds
    /// from (CONS-043).
    pub(crate) consult_heights: Rc<RefCell<HashMap<String, f32>>>,
    pub(crate) dock: Dock,
    /// Everything draws this many times its size (a card on a zoomed board).
    pub(crate) scale: f32,
    /// In an expanded card rather than the session window.
    pub(crate) in_card: bool,
    /// The terminal may attach here (it can't while the session window has it).
    pub(crate) terminal_enabled: bool,
    /// What the last send or queue couldn't do.
    pub(crate) error: Option<String>,
    /// The pictures and files the next message carries (CHAT-063).
    pub(crate) attached: crate::components::attach::Attached,
    pub(crate) sending: bool,
    /// The API error whose `Continue` was pressed, which offers it once (CHAT-053).
    pub(crate) continued: Option<String>,
    /// Words for the composer that came without a window (the card's mic),
    /// or that went back to it, their mentions with them (CHAT-062).
    pending: Option<Composed>,
    /// Claude shows a dialog in its terminal (a trust check, a permission
    /// prompt, a picker), so the terminal docks and nothing is typed in.
    pub(crate) dialog: bool,
    /// The model menu is open (MODEL-033).
    pub(crate) model_open: bool,
    /// Where its chip was drawn, whose own press toggles it.
    pub(crate) model_chip: Option<gpui::Bounds<gpui::Pixels>>,
    /// The messages' area as last painted, whose hover says a wheel event
    /// is over them (XCARD-034).
    messages_hitbox: Rc<Cell<Option<gpui::HitboxId>>>,
    /// The terminal drew something since the screen was last looked at.
    screen_dirty: bool,
    ticks: u32,
    /// The queue as last seen, to give back what an ended session didn't take.
    last_queue: Vec<QueuedPrompt>,
    /// What was sent while Claude worked and isn't in the transcript yet
    /// (CHAT-052).
    pub(crate) handed: Vec<Handed>,
    last_status: Option<SessionStatus>,
    /// When the session is sent `Continue.`, as last drawn (CHAT-073).
    last_continuing: Option<Instant>,
    focus: FocusHandle,
    _poll: Option<Task<()>>,
    /// Redraws the countdown each second while it runs (CHAT-073).
    _count: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        state: Entity<AppState>,
        session_id: String,
        project_id: String,
        terminal: Entity<TerminalHost>,
        in_card: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .context_menu(true)
                .submit_on_enter(true)
                .placeholder("Message Claude…")
        });
        let nodus = state.read(cx).nodus.clone();
        let source = nodus.sessions().chat_source(&project_id, &session_id);
        let remote = source == Some(ChatSource::Server);
        let log = source.map(|source| {
            Arc::new(Mutex::new(match source {
                ChatSource::File(file, owner) => ChatLog::new(file, owner),
                ChatSource::Server => ChatLog::fed(),
            }))
        });
        let list = ListState::new(0, ListAlignment::Bottom, px(1200.));
        list.set_follow_mode(FollowMode::Tail);
        let terminals = Terminals::global(cx);
        let subscriptions = vec![
            cx.observe(&state, |this, _, cx| {
                this.follow_status(cx);
                cx.notify();
            }),
            cx.subscribe(&terminal, |_, _, _: &HostEvent, cx| cx.notify()),
            cx.subscribe(&terminals, |this: &mut Self, _, e: &TerminalsEvent, _| match e {
                TerminalsEvent::Output(id) | TerminalsEvent::Changed(id) if *id == this.session_id => {
                    this.screen_dirty = true;
                }
                _ => {}
            }),
            cx.subscribe_in(&composer, window, |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    this.error = None;
                    this.slash_changed(cx);
                    this.mention_changed(window, cx);
                    cx.notify();
                }
                // CHAT-020: Return sends (or queues), ⌘Return sends at once.
                InputEvent::PressEnter {
                    secondary,
                    shift: false,
                } => this.press_enter(*secondary, window, cx),
                _ => {}
            }),
        ];
        let queue = nodus.sessions().queue(&session_id);
        state.update(cx, |s, _| {
            s.queues.insert(session_id.clone(), queue);
        });
        ChatViews::put(&session_id, cx.entity().downgrade(), cx);
        let mut this = Self {
            state,
            session_id,
            project_id,
            terminal,
            log,
            remote,
            entries: Arc::from(Vec::new()),
            loaded: false,
            rows: Vec::new(),
            list,
            composer,
            slash: super::slash::SlashMenu::default(),
            mention: crate::components::mention::MentionMenu::default(),
            shows: super::shows::Shows::default(),
            opened: HashSet::new(),
            born: HashMap::new(),
            working_since: None,
            turn_ended: None,
            finished: HashMap::new(),
            consult_open: HashMap::new(),
            consult_ended: HashMap::new(),
            consult_heights: Rc::default(),
            dock: Dock::default(),
            scale: 1.0,
            in_card,
            terminal_enabled: true,
            error: None,
            attached: crate::components::attach::Attached::default(),
            sending: false,
            continued: None,
            pending: None,
            dialog: false,
            model_open: false,
            model_chip: None,
            messages_hitbox: Rc::default(),
            screen_dirty: true,
            ticks: 0,
            last_queue: Vec::new(),
            handed: Vec::new(),
            last_status: None,
            last_continuing: None,
            focus: cx.focus_handle(),
            _poll: None,
            _count: None,
            _subscriptions: subscriptions,
        };
        this.follow_status(cx);
        this.poll(cx);
        this
    }

    /// CHAT-018: reads what the transcript gained, off the main thread,
    /// every [`POLL`] while the chat is up.
    fn poll(&mut self, cx: &mut Context<'_, Self>) {
        let Some(log) = self.log.clone() else {
            self.loaded = true;
            return;
        };
        if self.remote {
            self.poll_server(log, cx);
            return;
        }
        self._poll = Some(cx.spawn(async move |this, cx| {
            let mut first = true;
            loop {
                let reading = Arc::clone(&log);
                let (changed, entries, skills) = cx
                    .background_spawn(async move {
                        let mut log = reading.lock().unwrap_or_else(PoisonError::into_inner);
                        let changed = log.refresh();
                        (changed, log.snapshot(), log.skills())
                    })
                    .await;
                let gone = this
                    .update(cx, |this, cx| {
                        if changed || first {
                            this.set_entries(entries, cx);
                        }
                        // CHAT-043: the skills Claude Code listed, for the `/` menu.
                        this.slash.set_listed(skills);
                        this.look_at_screen(cx);
                    })
                    .is_err();
                if gone {
                    break;
                }
                first = false;
                cx.background_executor().timer(POLL).await;
            }
        }));
    }

    /// SRV-166: a server session's transcript, asked of its server with
    /// `session:chat` and fed to the log off the main thread: every [`POLL`]
    /// while the session runs, every [`POLL_IDLE`] while it doesn't, and at
    /// once while there's more to read. While the server can't be reached
    /// it's asked again later; a server older than the call keeps the
    /// card's terminal ([`super::shows_chat`]), which the card shows from
    /// its next frame.
    fn poll_server(&mut self, log: Arc<Mutex<ChatLog>>, cx: &mut Context<'_, Self>) {
        let nodus = self.state.read(cx).nodus.clone();
        let (project, session) = (self.project_id.clone(), self.session_id.clone());
        self._poll = Some(cx.spawn(async move |this, cx| {
            // What came in pieces shows once it's all in, so a long
            // transcript opens at once rather than moving in (CHAT-040).
            let mut dirty = false;
            loop {
                let (file, offset) = log.lock().unwrap_or_else(PoisonError::into_inner).at();
                let asked = nodus.sessions().chat(&project, &session, &file, offset).await;
                let (read, more) = match asked {
                    Ok(chunk) => {
                        let more = chunk.more;
                        let feeding = Arc::clone(&log);
                        let read = cx
                            .background_spawn(async move {
                                let mut log = feeding.lock().unwrap_or_else(PoisonError::into_inner);
                                let changed = log.feed(chunk);
                                (changed, (!more).then(|| log.snapshot()), log.skills())
                            })
                            .await;
                        (Some(read), more)
                    }
                    Err(_) if !nodus.sessions().has_chat(&project) => break,
                    Err(_) => (None, false),
                };
                // Until the server first answers, the chat is blank rather
                // than empty.
                let live = this
                    .update(cx, |this, cx| {
                        if let Some((changed, entries, skills)) = read {
                            dirty |= changed;
                            if let Some(entries) = entries.filter(|_| dirty || !this.loaded) {
                                this.set_entries(entries, cx);
                                dirty = false;
                            }
                            this.slash.set_listed(skills);
                        }
                        this.look_at_screen(cx);
                        this.card(cx).is_some_and(|c| c.live)
                    })
                    .ok();
                let Some(live) = live else {
                    break;
                };
                if !more {
                    cx.background_executor()
                        .timer(if live { POLL } else { POLL_IDLE })
                        .await;
                }
            }
            // The card draws its terminal again.
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    /// New entries: the rows from the first changed one are measured again.
    fn set_entries(&mut self, entries: Arc<[ChatEntry]>, cx: &mut Context<'_, Self>) {
        let first_change = self
            .entries
            .iter()
            .zip(entries.iter())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| self.entries.len().min(entries.len()));
        // CHAT-040: what's new since the chat opened moves in; what it opened
        // with is already there.
        if self.loaded {
            let now = Instant::now();
            self.born
                .retain(|_, at| now.duration_since(*at) < Duration::from_secs(5));
            let known: HashSet<&str> = self.entries.iter().map(ChatEntry::id).collect();
            for entry in entries.iter() {
                if !known.contains(entry.id()) {
                    self.born.insert(entry.id().to_owned(), now);
                }
            }
            // MOTION-042: the calls that were running and now aren't.
            self.finished
                .retain(|_, at| now.duration_since(*at) < Duration::from_secs(5));
            let running: HashSet<&str> = self
                .entries
                .iter()
                .filter_map(|e| match e {
                    ChatEntry::Tool {
                        id,
                        done: false,
                        failed: false,
                        ..
                    } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            for entry in entries.iter() {
                if let ChatEntry::Tool { id, done, failed, .. } = entry
                    && (*done || *failed)
                    && running.contains(id.as_str())
                {
                    self.finished.insert(id.clone(), now);
                }
            }
            self.consults_changed(&entries, now);
        }
        self.took_handed(&entries);
        let rows = rows_of(&entries);
        let from = self
            .rows
            .iter()
            .position(|r| r.end() >= first_change)
            .unwrap_or(self.rows.len());
        let from = from.min(rows.len());
        self.list.splice(from..self.rows.len(), rows.len() - from);
        self.rows = rows;
        self.entries = entries;
        self.loaded = true;
        cx.notify();
    }

    /// CONS-043, CONS-044: what changed in the consultations: rounds and
    /// answers that came in move in, and a block whose copy stopped working
    /// folds.
    fn consults_changed(&mut self, entries: &[ChatEntry], now: Instant) {
        self.consult_ended
            .retain(|_, at| now.duration_since(*at) < Duration::from_secs(5));
        let before: HashMap<&str, &nodus_domain::Consult> = self
            .entries
            .iter()
            .filter_map(|e| match e {
                ChatEntry::Consult { id, consult, .. } => Some((id.as_str(), consult)),
                _ => None,
            })
            .collect();
        for entry in entries {
            let ChatEntry::Consult { id, consult, .. } = entry else {
                continue;
            };
            let Some(was) = before.get(id.as_str()) else {
                continue;
            };
            for (r, round) in consult.rounds.iter().enumerate() {
                let old = was.rounds.get(r);
                if old.is_none() {
                    self.born.insert(format!("{id}:{r}"), now);
                }
                if round.answer.is_some() && old.is_none_or(|o| o.answer.is_none()) {
                    self.born.insert(format!("{id}:{r}:a"), now);
                }
            }
            let working = nodus_domain::ConsultState::Working;
            if was.state() == working && consult.state() != working {
                self.consult_ended.insert(id.clone(), now);
            }
        }
    }

    pub(crate) fn card(&self, cx: &App) -> Option<SessionCard> {
        card(self.state.read(cx), &self.session_id)
    }

    /// The prompts waiting for this session's turn to end.
    pub(crate) fn queue(&self, cx: &App) -> Vec<QueuedPrompt> {
        self.state
            .read(cx)
            .queues
            .get(&self.session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// CHAT-033: a dialog on Claude's screen (its folder trust check, a
    /// permission prompt, a picker) docks the terminal until it's answered.
    fn look_at_screen(&mut self, cx: &mut Context<'_, Self>) {
        // Output held for a synchronized update lands without an event, so
        // the screen is looked at every second as well.
        self.ticks = self.ticks.wrapping_add(1);
        if !std::mem::take(&mut self.screen_dirty) && !self.ticks.is_multiple_of(4) {
            return;
        }
        let registry = Terminals::global(cx).read(cx).registry.clone();
        let text = registry
            .with_terminal(&self.session_id, |t| nodus_terminal::screen_text(t))
            .unwrap_or_default();
        let dialog = nodus_terminal::shows_dialog(&text);
        if dialog == self.dialog {
            return;
        }
        self.dialog = dialog;
        if dialog && !self.dock.open {
            self.dock = Dock { open: true, auto: true };
            self.wake_terminal(cx);
        } else if !dialog && self.dock.auto && self.card(cx).map(|c| c.status) != Some(SessionStatus::Waiting) {
            self.dock = Dock::default();
        }
        cx.notify();
    }

    /// CHAT-024: the terminal docks itself while Claude waits on the user
    /// there, and goes again when it stops waiting.
    fn follow_status(&mut self, cx: &mut Context<'_, Self>) {
        let status = self.card(cx).map(|c| c.status);
        let working = self
            .card(cx)
            .is_some_and(|c| c.live && c.status == SessionStatus::Working);
        if !working {
            if self.working_since.take().is_some() {
                self.turn_ended = Some(Instant::now());
            }
        } else if self.working_since.is_none() {
            self.working_since = Some(Instant::now());
            self.turn_ended = None;
        }
        let waiting = status == Some(SessionStatus::Waiting);
        let was_waiting = self.last_status == Some(SessionStatus::Waiting);
        if waiting && !was_waiting && !self.dock.open {
            self.dock = Dock { open: true, auto: true };
            self.wake_terminal(cx);
        } else if !waiting && was_waiting && self.dock.auto {
            self.dock = Dock::default();
        }
        // CHAT-032: a session that stopped with prompts still queued (QUEUE-012)
        // gives them back to the composer.
        let queue = self.queue(cx);
        let live = self.card(cx).is_some_and(|c| c.live);
        if queue.is_empty() && !self.last_queue.is_empty() && !live {
            // CHAT-070: with what they carried.
            let left = std::mem::take(&mut self.last_queue)
                .into_iter()
                .map(|p| self.give_back(&p.text))
                .fold(Composed::default(), |all, p| all.join("\n\n", p));
            let pending = self.pending.take().unwrap_or_default();
            self.pending = Some(pending.join("\n\n", left));
            self.error = Some("Claude stopped before your queued messages went out. They’re back in the box.".into());
        }
        self.last_queue = queue;
        if !live {
            self.handed.clear();
        }
        // CHAT-019: the last row carries the working line, so it's measured again.
        if status != self.last_status && !self.rows.is_empty() {
            let last = self.rows.len() - 1;
            self.list.splice(last..last + 1, 1);
        }
        self.last_status = status;
        self.count_down(cx);
    }

    /// When the session is sent `Continue.`, while it waits to be after a
    /// turn that failed on a dropped connection (QUEUE-015).
    pub(crate) fn continuing_at(&self, cx: &App) -> Option<Instant> {
        self.state.read(cx).continuing.get(&self.session_id).copied()
    }

    /// CHAT-073: the countdown on the last error row came or went, so the
    /// row is measured again; while it runs, it's drawn again as each
    /// second goes.
    fn count_down(&mut self, cx: &mut Context<'_, Self>) {
        let at = self.continuing_at(cx);
        if at == self.last_continuing {
            return;
        }
        self.last_continuing = at;
        if !self.rows.is_empty() {
            let last = self.rows.len() - 1;
            self.list.splice(last..last + 1, 1);
        }
        self._count = at.map(|at| {
            cx.spawn(async move |this, cx| {
                loop {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let to_next = match left.subsec_millis() {
                        0 => 1000,
                        ms => ms,
                    };
                    cx.background_executor()
                        .timer(Duration::from_millis(u64::from(to_next)))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
    }

    /// CHAT-073: Cancel on the countdown. The row offers Continue as before.
    pub(crate) fn cancel_continue(&mut self, cx: &mut Context<'_, Self>) {
        let nodus = self.state.read(cx).nodus.clone();
        let session = self.session_id.clone();
        self.state.update(cx, |s, cx| {
            s.continuing.remove(&session);
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            if let Err(err) = nodus.sessions().cancel_continue(&session).await {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(err.message().to_owned());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn set_dock(&mut self, open: bool, cx: &mut Context<'_, Self>) {
        self.dock = Dock { open, auto: false };
        if open {
            self.wake_terminal(cx);
        }
        cx.notify();
    }

    /// A card's terminal attaches only once the card is woken (XCARD-025).
    fn wake_terminal(&self, cx: &mut App) {
        if self.in_card {
            crate::board::cards::expanded_card::wake_card_terminal(&self.session_id, cx);
        }
    }

    /// Set by the card each frame: the board's zoom, and whether the
    /// terminal may attach here.
    pub fn set_frame(&mut self, scale: f32, terminal_enabled: bool) {
        self.scale = scale;
        self.terminal_enabled = terminal_enabled;
    }

    /// Gives the composer the keyboard.
    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let handle = self.composer_handle(cx);
        window.focus(&handle, cx);
    }

    /// The composer's focus, for giving it the keyboard from outside.
    pub fn composer_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }

    /// CHAT-030: words said into the mic go into the composer, at the caret.
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = nodus_domain::js::trim(text);
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |s, cx| {
            let joined = if s.value().trim().is_empty() {
                text.to_owned()
            } else {
                format!(" {text}")
            };
            s.insert(joined, window, cx);
        });
        self.focus_composer(window, cx);
    }

    /// [`Self::insert_text`] on the next frame, for callers without a window.
    pub fn insert_later(&mut self, text: &str, cx: &mut Context<'_, Self>) {
        let pending = self.pending.take().unwrap_or_default();
        self.pending = Some(pending.join(" ", Composed::plain(text)));
        cx.notify();
    }

    /// CHAT-020…023: the composer's words go to Claude.
    ///
    /// - While Claude works (or waits on the user), Return queues them: they
    ///   go when the turn ends.
    /// - `now` types them in at once: Claude takes them at its next step.
    /// - An idle session gets them typed; one that isn't running resumes with them.
    ///
    /// CHAT-059: what each `@` mention stands for goes ahead of the words,
    /// unless they're a slash command, which goes as typed. CHAT-067: what's
    /// attached follows them, and goes with nothing typed too; on a server's
    /// board it's uploaded first (18 SRV-253).
    pub(crate) fn submit(&mut self, now: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        let composed = self.mention_composed(cx);
        let text = composed.text.trim().to_owned();
        if text.is_empty() && self.attached.is_empty() {
            return;
        }
        let message = if text.starts_with('/') {
            text
        } else {
            let mentions: Vec<Mention> = composed.mentions.into_iter().map(|(_, m)| m).collect();
            self.mention_message(&text, &mentions, cx)
        };
        let attachments = self.attached.take();
        self.composer.update(cx, |s, cx| s.set_value("", window, cx));
        if self.destination(cx) == Destination::Server && !attachments.is_empty() {
            self.upload_then_deliver(message, attachments, now, cx);
            return;
        }
        self.deliver(nodus_domain::attached_message(&message, &attachments), now, cx);
    }

    /// 18 SRV-253: what's attached goes up to the board's server, then the
    /// message goes with the paths there. If an upload fails nothing goes:
    /// the words and the chips come back, and the line over the composer
    /// says why.
    fn upload_then_deliver(
        &mut self,
        words: String,
        attachments: Vec<CaptureAttachment>,
        now: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let nodus = self.state.read(cx).nodus.clone();
        let project = self.project_id.clone();
        self.error = None;
        self.sending = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let ready = crate::components::attach::ready_to_send(nodus, project, attachments.clone()).await;
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                match ready {
                    Ok(ready) => this.deliver(nodus_domain::attached_message(&words, &ready), now, cx),
                    Err(why) => {
                        let message = nodus_domain::attached_message(&words, &attachments);
                        this.pending = Some(this.give_back(&message));
                        this.error = Some(why);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Return (⌘Return when `now`): CHAT-058's `@` picker picks its row
    /// and CHAT-045's `/` menu runs its command while they're open, else
    /// CHAT-020 sends the composer's words.
    fn press_enter(&mut self, now: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.mention_pick(None, window, cx) && !self.slash_run(now, window, cx) {
            self.submit(now, window, cx);
        }
    }

    pub(crate) fn deliver(&mut self, text: String, now: bool, cx: &mut Context<'_, Self>) {
        let nodus = self.state.read(cx).nodus.clone();
        self.error = None;
        // CHAT-033: words typed into a dialog would answer it; they wait in
        // the queue while Claude works, else in the composer.
        if self.dialog && (now || !self.busy(cx)) {
            self.pending = Some(self.give_back(&text));
            self.error = Some("Claude is asking something in the terminal below. Answer it first.".into());
            cx.notify();
            return;
        }
        // CHAT-025: a slash command may open a picker, which only the terminal shows.
        if text.starts_with('/') && (now || !self.busy(cx)) {
            self.dock = Dock { open: true, auto: true };
            self.wake_terminal(cx);
        }
        // CHAT-052: sent while Claude works, it shows until Claude takes it.
        let working = self.working(cx);
        if now && working {
            // 29 USAGE-067: ⌘Return, or Send now, while Claude works.
            self.used(Feature::SendNow, cx);
        }
        let handed = (now && working).then(|| {
            let id = uuid::Uuid::new_v4().to_string();
            self.handed.push(Handed {
                id: id.clone(),
                text: text.clone(),
                before: self.entries.iter().map(|e| e.id().to_owned()).collect(),
            });
            id
        });
        self.sending = true;
        cx.notify();
        let (project, session) = (self.project_id.clone(), self.session_id.clone());
        cx.spawn(async move |this, cx| {
            let result = if now {
                nodus.sessions().send(&project, &session, &text).await.map(|()| None)
            } else {
                nodus.sessions().deliver(&project, &session, &text).await.map(Some)
            };
            if let Ok(Some(nodus_core::Delivery::Queued)) = result {
                // 29 USAGE-066.
                crate::usage::used(&nodus, Some(&project), Feature::PromptQueued, Via::Chat, None);
            }
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                if let Err(err) = result {
                    this.error = Some(err.ipc_message());
                    if let Some(id) = handed {
                        this.handed.retain(|h| h.id != id);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Claude is running and in a turn, working.
    fn working(&self, cx: &App) -> bool {
        self.card(cx)
            .is_some_and(|c| c.live && c.status == SessionStatus::Working)
    }

    /// 29 USAGE-050: one use from this chat, on its session's board.
    pub(super) fn used(&self, feature: Feature, cx: &App) {
        let nodus = &self.state.read(cx).nodus;
        crate::usage::used(nodus, Some(&self.project_id), feature, Via::Chat, None);
    }

    fn took_handed(&mut self, entries: &[ChatEntry]) {
        if !self.handed.is_empty() {
            took_handed(&mut self.handed, entries);
        }
    }

    /// MODEL-032: the session's model or effort, picked from the menu. Not
    /// while Claude asks something, which the restart would lose.
    pub(crate) fn switch_model(&mut self, switch: nodus_domain::ModelSwitch, cx: &mut Context<'_, Self>) {
        self.model_open = false;
        self.error = None;
        let waiting = self
            .card(cx)
            .is_some_and(|c| c.live && c.status == SessionStatus::Waiting);
        if self.dialog || waiting {
            self.error = Some("Claude is asking you something. Answer it, then switch.".into());
            cx.notify();
            return;
        }
        let done = crate::model_menu::switch(&self.state, &self.project_id, &self.session_id, switch, Via::Chat, cx);
        cx.spawn(async move |this, cx| {
            if let Err(err) = done.await {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(err);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// CHAT-054: a new session with this one's conversation up to the
    /// transcript message `message_id`, which the board starts beside it.
    pub(crate) fn fork_at(&mut self, message_id: String, cx: &mut Context<'_, Self>) {
        let from = nodus_domain::ForkFrom {
            session_id: self.session_id.clone(),
            message_id,
        };
        // 29 USAGE-061.
        self.used(Feature::SessionFork, cx);
        self.state.update(cx, |s, cx| s.fork_session(from, cx));
    }

    /// Claude is running and in a turn (or waiting on the user in one).
    pub(crate) fn busy(&self, cx: &App) -> bool {
        self.card(cx)
            .is_some_and(|c| c.live && matches!(c.status, SessionStatus::Working | SessionStatus::Waiting))
    }

    /// CHAT-022: Esc for Claude, as in its terminal.
    pub(crate) fn interrupt(&mut self, cx: &mut Context<'_, Self>) {
        let nodus = self.state.read(cx).nodus.clone();
        nodus.sessions().write(&self.session_id, "\x1b");
    }

    /// CHAT-027: answers to a form, sent like anything typed.
    pub(crate) fn send_answers(&mut self, to: &str, title: &str, answers: Value, cx: &mut Context<'_, Self>) {
        let message = Answers {
            to: to.to_owned(),
            title: title.to_owned(),
            answers,
        }
        .to_message();
        self.deliver(message, false, cx);
    }

    /// CHAT-021: a queued prompt taken out of the queue.
    pub(crate) fn unqueue(&mut self, id: &str, cx: &mut Context<'_, Self>) -> Option<QueuedPrompt> {
        let mut items = self.queue(cx);
        let at = items.iter().position(|p| p.id == id)?;
        let item = items.remove(at);
        let nodus = self.state.read(cx).nodus.clone();
        let session = self.session_id.clone();
        cx.spawn(async move |this, cx| {
            if let Err(err) = nodus.sessions().set_queue(&session, items).await {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(err.ipc_message());
                    cx.notify();
                });
            }
        })
        .detach();
        Some(item)
    }

    /// CHAT-021: back into the composer to change it.
    pub(crate) fn edit_queued(&mut self, id: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(item) = self.unqueue(id, cx) {
            // CHAT-062: its mentions come back as chips; CHAT-070: and what
            // it carried.
            let composed = self.give_back(&item.text);
            self.put_composed(&composed, true, window, cx);
            self.focus_composer(window, cx);
        }
    }

    /// CHAT-023, CHAT-049: a queued prompt goes now, typed in at Claude's
    /// prompt: with Claude idle (it was interrupted, so no turn ended), or
    /// while it works, which takes it at its next step.
    pub(crate) fn send_queued_now(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        if let Some(item) = self.unqueue(id, cx) {
            // 29 USAGE-067: once; `deliver` counts it while Claude works.
            if !self.working(cx) {
                self.used(Feature::SendNow, cx);
            }
            self.deliver(item.text, true, cx);
        }
    }

    pub(crate) fn toggle_tools(&mut self, first_id: &str, cx: &mut Context<'_, Self>) {
        if !self.opened.remove(first_id) {
            self.opened.insert(first_id.to_owned());
        }
        if let Some(ix) = self.rows.iter().position(|r| match r.kind {
            RowKind::Tools(start, _) => self.entries.get(start).is_some_and(|e| e.id() == first_id),
            _ => false,
        }) {
            self.list.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    /// The board's view a page put up: the window closes and the board
    /// shows it (CHAT-028).
    pub(crate) fn show_on_board(&mut self, view_id: &str, cx: &mut Context<'_, Self>) {
        let view_id = view_id.to_owned();
        self.state.update(cx, |s, cx| s.show_node(view_id, cx));
    }

    pub(crate) fn px(&self, v: f32) -> gpui::Pixels {
        px(v * self.scale)
    }

    /// XCARD-034: whether a wheel event pushing `dy` (+ toward the top)
    /// scrolls the messages: `None` when the pointer isn't over them (the
    /// composer, the terminal, the `/` menu), `Some(false)` when they can't
    /// go that way, being at the top or the bottom or too short to scroll.
    pub fn wheel_scrolls(&self, dy: gpui::Pixels, window: &Window) -> Option<bool> {
        if !self.messages_hitbox.get()?.should_handle_scroll(window) {
            return None;
        }
        if self.rows.is_empty() || self.list.max_offset_for_scrollbar().y <= px(0.) {
            return Some(false);
        }
        Some(if dy > px(0.) {
            let top = self.list.logical_scroll_top();
            top.item_ix > 0 || top.offset_in_item > px(0.5)
        } else if dy < px(0.) {
            // Scrolled back to the bottom, the list follows its tail again.
            !self.list.is_following_tail()
        } else {
            true
        })
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if let Some(pending) = self.pending.take() {
            if pending.mentions.is_empty() {
                self.insert_text(&pending.text, window, cx);
            } else {
                self.put_composed(&pending, false, window, cx);
                self.focus_composer(window, cx);
            }
        }
        let live = self.card(cx).is_some_and(|c| c.live);
        // CHAT-034: the session window's terminal attaches while the session
        // runs (to watch its screen) or the dock is up, which resumes it; a
        // card's terminal follows the card.
        if !self.in_card {
            let attach = live || self.dock.open;
            self.terminal.update(cx, |h, cx| h.set_enabled(attach, cx));
        }
        let t = theme::tokens(cx);
        let messages = self.render_messages(window, cx);
        let dock = self.dock.open.then(|| self.render_dock(window, cx));
        let composer = self.render_composer(window, cx);
        // CHAT-034: while it isn't docked, the running session's terminal is
        // laid out off screen at the dock's size, so its screen can be read.
        let hidden = (!self.dock.open && live && self.terminal_enabled).then(|| {
            div()
                .absolute()
                .top_0()
                .left(px(-20000.))
                .w_full()
                .when(self.in_card, |d| d.h(relative(0.5)))
                .when(!self.in_card, |d| d.h(px(320.)))
                .child(self.terminal.clone())
        });
        div()
            .id(("chat", cx.entity_id()))
            .track_focus(&self.focus)
            // CHAT-064: files dropped on the chat or its composer are
            // attached (the docked terminal takes its own, TERM-032); on a
            // server that takes none, the composer says so (SRV-252).
            .group(self.drop_group(cx))
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, window, cx| {
                this.attach_dropped(paths.paths(), window, cx);
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg_elevated)
            // The session window's body clips square, so its rounded foot is
            // painted here.
            .when(!self.in_card, |d| d.rounded_b(theme::tokens::RADIUS_XL))
            .font_family(fonts::UI)
            .text_color(t.text_primary)
            .text_size(self.px(13.5))
            .line_height(self.px(20.))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(messages)
                    .child(messages_hitbox(self.messages_hitbox.clone()))
                    .children(self.render_edges(window, cx)),
            )
            .children(dock)
            .child(composer)
            .children(hidden)
    }
}

impl ChatView {
    fn render_messages(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let t = theme::tokens(cx);
        if self.rows.is_empty() {
            let card = self.card(cx);
            let live = card.as_ref().is_some_and(|c| c.live);
            // DOC-084: a doc's Claude says what it is.
            if self.loaded && card.is_some_and(|c| c.node.doc_of().is_some()) {
                return div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(self.px(24.))
                    .text_center()
                    .text_size(self.px(11.5))
                    .line_height(self.px(16.))
                    .text_color(t.text_tertiary)
                    .child(nodus_domain::CHAT_EMPTY)
                    .into_any_element();
            }
            let (title, line) = if !self.loaded {
                ("", "")
            } else if live {
                (
                    "Ask Claude anything",
                    "Charts, questions and pages Claude makes show up here.",
                )
            } else {
                ("No messages yet", "Send a message to start this session.")
            };
            // CHAT-035: Claude's mark over the words, once there's something to say.
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(self.px(4.))
                .when(self.loaded, |d| {
                    d.child(super::look::avatar(40. * self.scale, &t).mb(self.px(10.)))
                })
                .child(
                    div()
                        .text_size(self.px(16.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(div().text_size(self.px(12.5)).text_color(t.text_secondary).child(line))
                .into_any_element();
        }
        list(
            self.list.clone(),
            cx.processor(|this, ix: usize, window, cx| this.render_row(ix, window, cx)),
        )
        .size_full()
        .into_any_element()
    }

    /// CHAT-036: the list's edges fade into the chat, and a button takes the
    /// list back to the newest row once it's been scrolled up from it.
    fn render_edges(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Vec<gpui::AnyElement> {
        if self.rows.is_empty() {
            return Vec::new();
        }
        let t = theme::tokens(cx);
        let fade = |top: bool, h: f32| {
            let (from, to) = (theme::tokens::alpha(t.bg_elevated, 0.), gpui::Hsla::from(t.bg_elevated));
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(self.px(h))
                .when(top, Styled::top_0)
                .when(!top, Styled::bottom_0)
                .bg(gpui::linear_gradient(
                    if top { 0. } else { 180. },
                    gpui::linear_color_stop(from, 0.),
                    gpui::linear_color_stop(to, 1.),
                ))
                .into_any_element()
        };
        let away = !self.list.is_following_tail() && self.list.is_scrolled_to_end() == Some(false);
        let id = cx.entity_id();
        let shown = crate::components::tween::transition(
            window,
            cx,
            ("chat-latest", id),
            if away { 1f32 } else { 0. },
            Duration::from_millis(180),
            theme::motion::ease_out,
        );
        let mut edges = vec![fade(true, 14.), fade(false, 22.)];
        if shown > 0.01 {
            let me = cx.entity().downgrade();
            edges.push(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(self.px(10.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("chat-latest")
                            .size(self.px(32.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(super::look::field_bg(&t))
                            .border_1()
                            .border_color(t.border)
                            .shadow(t.md())
                            .hover(|d| d.bg(t.bg_hover))
                            .opacity(shown)
                            .translate(px(0.), self.px(6. * (1. - shown)))
                            .child(crate::components::icon::icon(
                                crate::components::icon::Icon::ChevronDown,
                                15. * self.scale,
                                2.2,
                                t.text_secondary,
                            ))
                            .tooltip(crate::components::tooltip::native_tooltip("Jump to the latest".into()))
                            .on_click(move |_, _, cx| {
                                let _ = me.update(cx, |this, cx| {
                                    this.list.set_follow_mode(FollowMode::Tail);
                                    cx.notify();
                                });
                            }),
                    )
                    .into_any_element(),
            );
        }
        edges
    }

    /// CHAT-024: the terminal, under the chat.
    fn render_dock(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let t = theme::tokens(cx);
        let waiting = self.dialog || self.card(cx).is_some_and(|c| c.status == SessionStatus::Waiting);
        let label = if waiting { "Claude needs you here" } else { "Terminal" };
        let me = cx.entity().downgrade();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(self.px(8.))
            .h(self.px(30.))
            .px(self.px(14.))
            .text_size(self.px(12.))
            .text_color(rgba_white(0.72))
            .child(
                div()
                    .size(self.px(7.))
                    .rounded_full()
                    .bg(if waiting { t.status_waiting } else { t.status_done }),
            )
            .child(div().flex_1().child(label))
            .child(
                div()
                    .id("chat-dock-close")
                    .cursor_pointer()
                    .p(self.px(4.))
                    .rounded(self.px(5.))
                    .hover(|d| d.bg(rgba_white(0.08)))
                    .child(crate::components::icon::icon(
                        crate::components::icon::Icon::ChevronDown,
                        13. * self.scale,
                        2.,
                        rgba_white(0.6),
                    ))
                    .on_click(move |_, _, cx| {
                        let _ = me.update(cx, |this, cx| this.set_dock(false, cx));
                    }),
            );
        let body = if self.terminal_enabled {
            div()
                .flex_1()
                .min_h_0()
                .pl(self.px(12.))
                .pr(self.px(4.))
                .pb(self.px(8.))
                .child(self.terminal.clone())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(self.px(12.))
                .text_color(rgba_white(0.6))
                .child("The session window has this terminal open.")
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .when(self.in_card, |d| d.h(relative(0.5)))
            .when(!self.in_card, |d| d.h(px(320.)))
            .bg(t.term_bg)
            .border_t_1()
            .border_color(t.border)
            .child(header)
            .child(body)
            .into_any_element()
    }
}

fn rgba_white(a: f32) -> gpui::Rgba {
    theme::tokens::rgba(255, 255, 255, a)
}

/// The messages' area, noted each frame for [`ChatView::wheel_scrolls`]; it
/// doesn't stop the pointer, and what's drawn over it (the `/` menu) does.
fn messages_hitbox(cell: Rc<Cell<Option<gpui::HitboxId>>>) -> impl IntoElement {
    gpui::canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_, hitbox, _, _| cell.set(Some(hitbox.id)),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(id: &str) -> ChatEntry {
        ChatEntry::User {
            id: id.into(),
            at: 0.,
            text: "hi".into(),
            queued: false,
            mid_turn: false,
            answers: None,
        }
    }

    fn said_by_user(id: &str, text: &str, queued: bool) -> ChatEntry {
        ChatEntry::User {
            id: id.into(),
            at: 0.,
            text: text.into(),
            queued,
            mid_turn: !queued,
            answers: None,
        }
    }

    fn handed(id: &str, text: &str, before: &[&str]) -> Handed {
        Handed {
            id: id.into(),
            text: text.into(),
            before: before.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn chat_052_what_was_sent_goes_once_the_transcript_has_it() {
        let mut sent = vec![
            handed("h1", "fix  the\ntests", &["u1"]),
            handed("h2", "then push", &["u1"]),
        ];
        // What the chat had when they were sent, and a queued prompt, don't count.
        took_handed(
            &mut sent,
            &[
                said_by_user("u1", "then push", false),
                said_by_user("q1", "then push", true),
            ],
        );
        assert_eq!(sent.len(), 2);
        // Matched by its words, whatever the spacing.
        let mut seen = vec![said_by_user("u1", "x", false), said_by_user("m1", "then push", false)];
        took_handed(&mut sent, &seen);
        assert_eq!(sent.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["h1"]);
        // The next poll reads them again; m1 took its message already.
        took_handed(&mut sent, &seen);
        assert_eq!(sent.len(), 1);
        // Words Claude Code changed take the oldest.
        seen.push(said_by_user("m2", "[Pasted text #1]", false));
        took_handed(&mut sent, &seen);
        assert!(sent.is_empty());
    }

    fn tool(id: &str) -> ChatEntry {
        ChatEntry::Tool {
            id: id.into(),
            at: 0.,
            name: "Bash".into(),
            detail: String::new(),
            failed: false,
            done: true,
            changes: None,
        }
    }

    fn text(id: &str) -> ChatEntry {
        ChatEntry::Text {
            id: id.into(),
            at: 0.,
            markdown: "x".into(),
        }
    }

    #[test]
    fn cons_034_a_consultation_is_a_row_of_its_own_and_the_turns_tool_use() {
        let consult = ChatEntry::Consult {
            id: "c".into(),
            at: 0.,
            consult: nodus_domain::Consult {
                consultant: "ux".into(),
                rounds: vec![nodus_domain::ConsultRound::asked("Button or text?")],
            },
        };
        let entries = vec![user("u"), tool("t1"), consult, tool("t2"), text("a")];
        let rows = rows_of(&entries);
        let kinds: Vec<_> = rows.iter().map(|r| (r.kind, r.header, r.summary)).collect();
        assert_eq!(
            kinds,
            [
                (RowKind::User(0), false, false),
                (RowKind::Tools(1, 2), true, false),
                (RowKind::Entry(2), false, false),
                (RowKind::Tools(3, 4), false, false),
                (RowKind::Entry(4), false, true),
            ]
        );
        // Words straight after a consultation sum the turn up too.
        let rows = rows_of(&[user("u"), entries[2].clone(), text("a")]);
        assert!(rows[2].summary);
    }

    #[test]
    fn tool_runs_group_and_claude_is_named_once_per_reply() {
        let entries = vec![
            user("u"),
            text("a"),
            tool("t1"),
            tool("t2"),
            ChatEntry::Visual {
                id: "v".into(),
                at: 0.,
                spec: json!({}),
            },
            user("u2"),
            tool("t3"),
        ];
        let rows = rows_of(&entries);
        let kinds: Vec<_> = rows.iter().map(|r| (r.kind, r.header)).collect();
        assert_eq!(
            kinds,
            [
                (RowKind::User(0), false),
                (RowKind::Entry(1), true),
                (RowKind::Tools(2, 4), false),
                (RowKind::Entry(4), false),
                (RowKind::User(5), false),
                (RowKind::Tools(6, 7), true),
            ]
        );
    }

    #[test]
    fn chat_051_the_last_words_of_a_turn_that_used_tools_sum_it_up() {
        let notice = |id: &str, text: &str| ChatEntry::Notice {
            id: id.into(),
            at: 0.,
            text: text.into(),
        };
        let entries = vec![
            // A reply with no tools isn't summed up.
            user("u1"),
            text("a"),
            // Words before more tools aren't the summary; the last are, a
            // notice after them or not.
            user("u2"),
            text("b"),
            tool("t1"),
            text("c"),
            notice("n1", "Earlier messages were summarized to free up context"),
            // Interrupted words don't sum anything up.
            user("u3"),
            tool("t2"),
            text("d"),
            notice("n2", "Interrupted"),
            // Nor do words cut off by an API error, which ends the turn.
            user("u3b"),
            tool("t2b"),
            text("d2"),
            ChatEntry::Error {
                id: "e1".into(),
                at: 0.,
                text: "API Error: Connection lost mid-response.".into(),
                passing: true,
            },
            // Nor do words before a form.
            user("u4"),
            tool("t3"),
            text("e"),
            ChatEntry::Questions {
                id: "q".into(),
                at: 0.,
                spec: json!({}),
                answered: None,
            },
            // The chat's last turn.
            user("u5"),
            tool("t4"),
            text("f"),
        ];
        let summed: Vec<_> = rows_of(&entries)
            .iter()
            .filter(|r| r.summary)
            .map(|r| match r.kind {
                RowKind::Entry(i) => entries[i].id().to_owned(),
                other => panic!("{other:?} marked"),
            })
            .collect();
        assert_eq!(summed, ["c", "f"]);
    }

    #[test]
    fn chat_054_a_fork_starts_after_the_words_that_end_a_turn() {
        let notice = |id: &str| ChatEntry::Notice {
            id: id.into(),
            at: 0.,
            text: "Interrupted".into(),
        };
        let entries = vec![
            // A reply with no tools ends its turn too.
            user("u1"),
            text("a"),
            // Words before more tools don't; the last do, notices after them or not.
            user("u2"),
            text("b"),
            tool("t1"),
            text("c"),
            notice("n1"),
            // Nor words cut off by an API error or followed by a form.
            user("u3"),
            text("d"),
            ChatEntry::Error {
                id: "e1".into(),
                at: 0.,
                text: "API Error: Connection lost mid-response.".into(),
                passing: true,
            },
            user("u4"),
            text("e"),
            ChatEntry::Questions {
                id: "q".into(),
                at: 0.,
                spec: json!({}),
                answered: None,
            },
            // What the user sent mid-turn doesn't end it.
            user("u5"),
            text("f"),
            said_by_user("m1", "and the README", false),
            text("g"),
        ];
        let forks: Vec<_> = rows_of(&entries)
            .iter()
            .filter(|r| r.fork)
            .map(|r| match r.kind {
                RowKind::Entry(i) => entries[i].id().to_owned(),
                other => panic!("{other:?} marked"),
            })
            .collect();
        assert_eq!(forks, ["a", "c", "g"]);
    }

    #[test]
    fn chat_050_what_was_sent_while_claude_worked_doesnt_end_its_turn() {
        let entries = vec![
            user("u1"),
            tool("t1"),
            // Words before what the user sent mid-turn aren't the summary,
            text("a"),
            said_by_user("m1", "and the README", false),
            // and the turn's tools still count after it.
            text("b"),
        ];
        let summed: Vec<_> = rows_of(&entries)
            .iter()
            .filter(|r| r.summary)
            .map(|r| match r.kind {
                RowKind::Entry(i) => entries[i].id().to_owned(),
                other => panic!("{other:?} marked"),
            })
            .collect();
        assert_eq!(summed, ["b"]);
    }
}
