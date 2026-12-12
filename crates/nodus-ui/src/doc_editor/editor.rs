//! A doc's editor (DOC-040…DOC-056): the file's text as plain markdown,
//! drawn as it reads but for the lines the caret or selection is on, where
//! the marks show; edited in place, its history its own, and saved into
//! the file by itself, merging what changes on disk meanwhile. One editor
//! per doc while the app runs, so its history survives collapsing; the
//! open doc on the board and its pane in the session window draw it.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Bounds, ClipboardItem, Context, DispatchPhase, ElementInputHandler, Entity, EntityInputHandler, FocusHandle,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ScrollHandle, StatefulInteractiveElement, Styled, Task, UTF16Selection, Window, canvas, div, fill,
    point, px, size,
};
use nodus_core::{DocAsked, DocSave, Nodus};
use nodus_domain::markdown::{MdKind, link_at, md_lines};
use nodus_domain::merge::{changed_lines, merge3, moved_line};
use nodus_domain::{DOC_BY_CLAUDE, DocFile, SessionStatus, didnt_change, editor_text, file_name, js, turn_said};

use super::asks::{AskAt, Asks};
use super::history::{Edit, History, Kind};
use super::keys::{self, Change, KEY_CONTEXT, line_index};
use super::lines::{self, ITEM_IN, Words, item_indent};
use super::{ABOVE, BELOW, COLUMN, Message, OnRemove, SIDES, page, shows_raw};
use crate::board::docs::MESSAGE_FOR_MS;
use crate::board::units::fu;
use crate::state::AppState;
use crate::theme::{self, tokens::alpha};

/// DOC-051: how long after the last change the doc saves itself.
pub const SAVE_AFTER: Duration = Duration::from_millis(600);
/// DOC-052: a failed save is tried again this often.
pub const RETRY_EVERY: Duration = Duration::from_secs(5);
/// DOC-053: how long the lines a change on disk touched glow.
pub const GLOW_FOR: Duration = Duration::from_millis(2200);
/// DOC-053: the glow, the accent at 10%.
const GLOW: f32 = 0.10;
/// DOC-101: its Claude's changes glow in its colour at 15%.
const CLAUDE_GLOW: f32 = 0.15;
/// DOC-100: a change read this soon after its Claude's turn ended is
/// still the turn's (the core's own margin, with room for the event).
const TURN_TAIL: Duration = Duration::from_millis(1600);
/// The caret's width, in board units.
const CARET_W: f32 = 1.5;
/// Room kept between the caret and the text's edges as it scrolls.
const REVEAL_ROOM: f32 = 24.0;

/// A line as last drawn: where it is in the text, whether its marks
/// showed, and its words.
struct Drawn {
    range: Range<usize>,
    kind: MdKind,
    marks: bool,
    words: Option<Words>,
}

/// What the editor last drew, for the pointer, the caret and the input
/// method: its lines and their rows on screen.
#[derive(Default)]
struct Frame {
    lines: Vec<Drawn>,
    rows: Vec<Bounds<Pixels>>,
    /// Laid out and placed, so its words' layouts can be asked.
    ready: bool,
    /// Pixels per board unit where it's drawn (the board's zoom).
    scale: f32,
    /// The caret is to be scrolled into view at the next paint.
    reveal: bool,
}

/// How a drag with the button held selects: by character, word or line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    Line,
}

/// Saving (DOC-051, DOC-052).
#[derive(Default)]
struct Saving {
    /// The save waiting out [`SAVE_AFTER`].
    timer: Option<Task<()>>,
    in_flight: bool,
    /// Another change came while one was being written.
    again: bool,
    /// Why the last save failed, until one works.
    failed: Option<String>,
    retry: Option<Task<()>>,
    /// Whether git lists the file as changed or untracked.
    uncommitted: Option<bool>,
}

/// Its Claude's turn, from an ask (or from it starting to work) to the
/// end of its turn (DOC-094, DOC-101, DOC-102).
#[derive(Debug, Clone)]
struct ClaudeTurn {
    /// Its history step's turn.
    n: u64,
    /// The text before it, which the message line counts from (DOC-101).
    before: String,
    /// The line the ask is about, where the flag sits (DOC-094).
    line: Option<usize>,
    /// From a selection's or a write's ask (DOC-102).
    asked: bool,
    /// The ask waits for the turn under way to end (DOC-081).
    queued: bool,
    /// Its Claude is at work on it.
    working: bool,
    /// The file changed during it.
    changed: bool,
}

/// What the title bar says about saving (DOC-052).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Saving,
    Saved { uncommitted: bool },
    Failed(String),
}

impl SaveState {
    pub fn label(&self) -> String {
        match self {
            Self::Saving => "Saving…".into(),
            Self::Saved { uncommitted: true } => "Saved · not committed".into(),
            Self::Saved { uncommitted: false } => "Saved".into(),
            Self::Failed(why) => format!("Couldn’t save: {why}"),
        }
    }
}

pub struct DocEditor {
    pub doc_id: String,
    project_id: String,
    path: String,
    state: Entity<AppState>,
    nodus: Nodus,
    pub focus: FocusHandle,
    /// The text as the editor holds it: `\n` between lines (DOC-040).
    text: String,
    /// The file's text when last read or saved, as the editor holds it;
    /// none until it's read, and while it's gone or can't be edited.
    base: Option<String>,
    loaded: bool,
    /// DOC-064, CONS-052: the caret was put on the line a new doc starts on
    /// as its text came in, so the open that follows leaves it there.
    placed: bool,
    sel: Range<usize>,
    /// The caret is the selection's start.
    reversed: bool,
    /// Where ↑ and ↓ aim, kept across lines of other widths.
    goal_x: Option<Pixels>,
    /// What the input method is composing.
    marked: Option<Range<usize>>,
    history: History,
    save: Saving,
    /// Changes read from the file while a save was being written, and who
    /// made them.
    queued: Vec<(DocFile, String)>,
    /// DOC-053, DOC-101: the lines a change on disk touched, glowing since
    /// then, in Claude's colour when its Claude made it.
    glow: Option<(Vec<usize>, Instant, bool)>,
    /// DOC-054, DOC-101: what the message line says, since when.
    message: Option<(Message, Instant)>,
    /// Its Claude's session, once known (DOC-080).
    claude_id: Option<String>,
    /// Its Claude's turn under way (DOC-094, DOC-101).
    claude: Option<ClaudeTurn>,
    /// Its Claude's turns so far, each one history step (DOC-101).
    turns: u64,
    /// The selection bar and the ask box (DOC-090…DOC-092).
    pub(super) asks: Asks,
    /// The selection bar was drawn last frame (for the test driver).
    pub(super) bar_seen: bool,
    dragging: Option<(Unit, Range<usize>)>,
    frame: Rc<RefCell<Frame>>,
    scroll: ScrollHandle,
    /// What a doc whose file is gone offers: taking its card off (DOC-056).
    pub on_remove: Option<OnRemove>,
    /// A read-only board's doc can be read, selected and copied (DOC-048).
    pub editable: bool,
    /// Counts the text's changes, so what's read from it is kept until it
    /// changes again.
    rev: u64,
    /// DOC-111, DOC-114: where the threads' words are, as last found, for
    /// the text at `rev` and those anchors.
    spots: RefCell<Option<Spots>>,
}

/// DOC-114: the threads' words as found in the text: by thread id, in the
/// order of their words, those gone last.
#[derive(Debug, Clone, Default)]
pub struct Spots {
    rev: u64,
    anchors: Vec<(String, nodus_domain::DocAnchor)>,
    pub found: Rc<Vec<(String, Option<Range<usize>>)>>,
}

/// Real milliseconds, for the history's 900 ms (the parity clock is
/// frozen in tests).
fn wall_ms() -> f64 {
    thread_local! {
        static START: Instant = Instant::now();
    }
    START.with(|s| s.elapsed().as_secs_f64() * 1000.0)
}

impl DocEditor {
    pub fn new(
        doc_id: String,
        project_id: String,
        path: String,
        state: Entity<AppState>,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let nodus = state.read(cx).nodus.clone();
        Self {
            doc_id,
            project_id,
            path,
            state,
            nodus,
            focus: cx.focus_handle(),
            text: String::new(),
            base: None,
            loaded: false,
            placed: false,
            sel: 0..0,
            reversed: false,
            goal_x: None,
            marked: None,
            history: History::default(),
            save: Saving::default(),
            queued: Vec::new(),
            glow: None,
            message: None,
            claude_id: None,
            claude: None,
            turns: 0,
            asks: Asks::default(),
            bar_seen: false,
            dragging: None,
            frame: Rc::default(),
            scroll: ScrollHandle::new(),
            on_remove: None,
            editable: true,
            rev: 0,
            spots: RefCell::default(),
        }
    }

    /// DOC-111, DOC-114: where each of the doc's threads' words are in the
    /// text now, in their order, those gone last; found again only when
    /// the text or the threads changed.
    pub fn comment_spots(&self, cx: &gpui::App) -> Rc<Vec<(String, Option<Range<usize>>)>> {
        // Only the anchors are read: what's said in the threads doesn't
        // move them.
        let anchors: Vec<(String, nodus_domain::DocAnchor)> = self
            .state
            .read(cx)
            .board
            .as_ref()
            .and_then(|b| b.docs.iter().find(|d| d.id == self.doc_id))
            .map(|d| d.comments.iter().map(|c| (c.id.clone(), c.anchor.clone())).collect())
            .unwrap_or_default();
        let mut spots = self.spots.borrow_mut();
        if let Some(s) = spots.as_ref()
            && s.rev == self.rev
            && s.anchors == anchors
        {
            return s.found.clone();
        }
        let mut found: Vec<(String, Option<Range<usize>>)> = anchors
            .iter()
            .map(|(id, anchor)| (id.clone(), nodus_domain::find_anchor(&self.text, anchor)))
            .collect();
        // DOC-111: in the order of their words, those gone last, oldest
        // first among equals (a stable sort, as `threads_in_order` has it).
        found.sort_by_key(|(_, at)| at.as_ref().map_or(usize::MAX, |r| r.start));
        let found = Rc::new(found);
        *spots = Some(Spots {
            rev: self.rev,
            anchors,
            found: found.clone(),
        });
        found
    }

    /// DOC-090: the selection bar's buttons as last drawn, `Ask Claude…`
    /// then `Comment` (for the test driver).
    pub fn bar_buttons(&self) -> Vec<Bounds<Pixels>> {
        self.asks.bar_buttons.borrow().clone()
    }

    /// DOC-111: a click on a thread selects its words, the text taking the
    /// keyboard to show them.
    pub fn select_words(&mut self, words: Range<usize>, window: &mut Window, cx: &mut Context<'_, Self>) {
        let words = clamp(&self.text, words);
        self.set_sel(words, false);
        // The selection bar waits for the next selection.
        self.asks.hidden_for = Some(self.selection());
        window.focus(&self.focus, cx);
        self.moved(cx);
    }

    /// DOC-112: `Comment` in the selection bar: a new thread on the words
    /// selected, written in the margin.
    pub(super) fn comment_on_selection(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(anchor) = nodus_domain::DocAnchor::of_selection(&self.text, self.selection()) else {
            return;
        };
        self.asks.hidden_for = Some(self.selection());
        let margin = super::comments::margin(&self.doc_id, &self.project_id, &cx.entity(), &self.state, cx);
        margin.update(cx, |m, cx| m.start_draft(anchor, window, cx));
        cx.notify();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Range<usize> {
        self.sel.clone()
    }

    /// Each line's bytes in the text, its row on screen and whether its
    /// marks showed, as last drawn (for the test driver).
    pub fn rows(&self) -> Vec<(Range<usize>, Bounds<Pixels>, bool)> {
        let frame = self.frame.borrow();
        frame
            .lines
            .iter()
            .zip(&frame.rows)
            .map(|(l, r)| (l.range.clone(), *r, l.marks))
            .collect()
    }

    fn head(&self) -> usize {
        if self.reversed { self.sel.start } else { self.sel.end }
    }

    fn anchor(&self) -> usize {
        if self.reversed { self.sel.end } else { self.sel.start }
    }

    /// Edits made and not yet saved.
    fn dirty(&self) -> bool {
        self.base.as_ref().is_some_and(|b| *b != self.text)
    }

    fn can_edit(&self) -> bool {
        self.editable && self.base.is_some()
    }

    /// DOC-090: its Claude can be asked from the text; not on a read-only
    /// board.
    pub(super) fn can_ask(&self) -> bool {
        self.can_edit()
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    /// Pixels per board unit where it was last drawn.
    pub(super) fn scale(&self) -> f32 {
        let scale = self.frame.borrow().scale;
        if scale > 0.0 { scale } else { 1.0 }
    }

    /// The text's scrolled view on screen, once drawn.
    pub(super) fn view_bounds(&self) -> Option<Bounds<Pixels>> {
        let view = self.scroll.bounds();
        (view.size.height > px(0.)).then_some(view)
    }

    /// Line `i`'s row on screen, as last drawn.
    pub(super) fn row_bounds(&self, i: usize) -> Option<Bounds<Pixels>> {
        let frame = self.frame.borrow();
        if !frame.ready || frame.rows.len() != frame.lines.len() {
            return None;
        }
        frame.rows.get(i).copied()
    }

    // ---- the file ----------------------------------------------------------------------------

    /// The file's text taken as the editor's, the caret at its end
    /// (DOC-030).
    fn load(&mut self, file: &DocFile, cx: &mut Context<'_, Self>) {
        self.loaded = true;
        if !file.readable() {
            return;
        }
        self.text = editor_text(&file.text);
        self.rev += 1;
        self.base = Some(self.text.clone());
        // DOC-064, CONS-052: a new doc's caret on the line it starts on.
        let at = match super::take_caret_line(&self.doc_id, cx) {
            Some(line) => {
                self.placed = true;
                super::line_start(&self.text, line)
            }
            None => self.text.len(),
        };
        self.set_sel(at..at, false);
        self.check_git(cx);
    }

    /// DOC-030: the doc just opened: the caret at the end of its text, or,
    /// for a new doc (DOC-064, CONS-052), on the line it starts on, whether
    /// its text came in first or comes later.
    pub fn opened(&mut self, cx: &mut Context<'_, Self>) {
        if std::mem::take(&mut self.placed) {
            return;
        }
        let line = if self.loaded {
            super::take_caret_line(&self.doc_id, cx)
        } else {
            None
        };
        let at = line.map_or(self.text.len(), |line| super::line_start(&self.text, line));
        self.set_sel(at..at, false);
        cx.notify();
    }

    /// DOC-053: the file read again and changed on disk. Nodus's own save
    /// (`by: nodus`) is already the editor's; a change while a save is being
    /// written waits for it.
    pub fn file_changed(&mut self, file: &DocFile, by: &str, cx: &mut Context<'_, Self>) {
        if by == nodus_domain::DOC_BY_NODUS {
            return;
        }
        if self.save.in_flight {
            self.queued.push((file.clone(), by.to_owned()));
            return;
        }
        self.take_file(file, by, cx);
    }

    /// DOC-053, DOC-054: the file's text taken as one step, merged with
    /// edits not yet saved; the caret kept on its line and column, and the
    /// lines that changed glowing. Its Claude's changes in one turn are one
    /// step, and the message line says what the turn did (DOC-101).
    fn take_file(&mut self, file: &DocFile, by: &str, cx: &mut Context<'_, Self>) {
        if !self.loaded {
            self.load(file, cx);
            cx.notify();
            return;
        }
        if !file.readable() {
            // DOC-056: gone (or no longer text): nothing to save into.
            self.base = None;
            self.save.timer = None;
            self.save.retry = None;
            cx.notify();
            return;
        }
        let theirs = editor_text(&file.text);
        if self.base.as_deref() == Some(theirs.as_str()) {
            return;
        }
        let (new, conflict) = match &self.base {
            Some(base) if *base != self.text => {
                let merged = merge3(base, &self.text, &theirs);
                (merged.text, merged.conflict)
            }
            _ => (theirs.clone(), false),
        };
        self.base = Some(theirs);
        if new != self.text {
            let claude = by == DOC_BY_CLAUDE;
            let kind = if claude {
                Kind::Claude(self.claude_turn().n)
            } else {
                Kind::Other
            };
            let old = std::mem::take(&mut self.text);
            let (anchor, head) = (self.anchor(), self.head());
            let place = |at: usize, new: &str| keep_place(&old, new, at);
            let (anchor, head) = (place(anchor, &new), place(head, &new));
            if let Some(edit) = Edit::between(&old, &new) {
                let after = anchor.min(head)..anchor.max(head);
                self.history
                    .record(vec![edit], self.sel.clone(), after, kind, wall_ms());
            }
            self.glow(changed_lines(&old, &new), claude, cx);
            if let Some(turn) = self.claude.as_mut() {
                turn.line = turn.line.map(|l| moved_line(&old, &new, l));
            }
            self.text = new;
            self.rev += 1;
            self.sel = anchor.min(head)..anchor.max(head);
            self.reversed = head < anchor;
            self.marked = None;
            if claude {
                self.claude_changed(cx);
            }
            self.check_slash(cx);
        }
        if conflict {
            let name = file_name(&self.path).to_owned();
            self.say(format!("Kept your edit where {name} changed on disk too"), cx);
        }
        self.check_git(cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// DOC-053, DOC-101: these lines glow for 2.2 s, fading out; in
    /// Claude's colour when its Claude changed them.
    fn glow(&mut self, lines: Vec<usize>, claude: bool, cx: &mut Context<'_, Self>) {
        if lines.is_empty() {
            return;
        }
        self.glow = Some((lines, Instant::now(), claude));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GLOW_FOR).await;
            let _ = this.update(cx, |e, cx| {
                if e.glow.as_ref().is_some_and(|(_, at, _)| at.elapsed() >= GLOW_FOR) {
                    e.glow = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// DOC-033: the message line says this for 6 s.
    fn say(&mut self, message: String, cx: &mut Context<'_, Self>) {
        self.say_message(Message::plain(message), cx);
    }

    /// DOC-033: the message line says this for 6 s (the comment margin's
    /// news: a post that failed).
    pub(super) fn tell(&mut self, message: String, cx: &mut Context<'_, Self>) {
        self.say(message, cx);
        cx.notify();
    }

    /// DOC-033, DOC-101: the message line says this for 6 s.
    fn say_message(&mut self, message: Message, cx: &mut Context<'_, Self>) {
        self.message = Some((message, Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(MESSAGE_FOR_MS as u64 + 50))
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// What the message line says, while it's said (DOC-033).
    pub fn message(&self) -> Option<Message> {
        self.message
            .as_ref()
            .filter(|(_, at)| at.elapsed().as_millis() < MESSAGE_FOR_MS as u128)
            .map(|(m, _)| m.clone())
    }

    // ---- saving ------------------------------------------------------------------------------

    /// DOC-052: what the title bar says, once the file has been read.
    pub fn save_state(&self) -> Option<SaveState> {
        self.base.as_ref()?;
        if let Some(why) = &self.save.failed {
            return Some(SaveState::Failed(why.clone()));
        }
        if self.save.in_flight || self.save.timer.is_some() || self.dirty() {
            return Some(SaveState::Saving);
        }
        Some(SaveState::Saved {
            uncommitted: self.save.uncommitted == Some(true),
        })
    }

    /// DOC-051: saved 600 ms after the last change.
    fn schedule_save(&mut self, cx: &mut Context<'_, Self>) {
        if !self.dirty() {
            return;
        }
        self.save.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |e, cx| {
                e.save.timer = None;
                e.save_now(cx);
            });
        }));
    }

    /// DOC-051: a pending save written now (the doc collapsing, its pane
    /// closing, the board closing).
    pub fn flush(&mut self, cx: &mut Context<'_, Self>) {
        self.save.timer = None;
        self.save_now(cx);
    }

    /// DOC-052: `docs:save`, one at a time. A change made meanwhile is
    /// saved after it; one read from disk meanwhile is taken after it.
    fn save_now(&mut self, cx: &mut Context<'_, Self>) {
        if !self.dirty() || !self.editable {
            return;
        }
        if self.save.in_flight {
            self.save.again = true;
            return;
        }
        let Some(base) = self.base.clone() else { return };
        let text = self.text.clone();
        self.save.in_flight = true;
        self.save.retry = None;
        let (nodus, project_id, doc_id) = (self.nodus.clone(), self.project_id.clone(), self.doc_id.clone());
        let rt = crate::board::core_rt(cx);
        let written = text.clone();
        cx.spawn(async move |this, cx| {
            let saved = crate::board::on_core(&rt, async move {
                nodus.docs().save(&project_id, &doc_id, &text, &base).await
            })
            .await;
            let _ = this.update(cx, |e, cx| e.saved(saved, written, cx));
        })
        .detach();
        cx.notify();
    }

    fn saved(&mut self, saved: Result<DocSave, nodus_core::CommandError>, written: String, cx: &mut Context<'_, Self>) {
        self.save.in_flight = false;
        match saved {
            Ok(DocSave::Saved { .. }) => {
                self.base = Some(written);
                self.save.failed = None;
                self.check_git(cx);
            }
            // DOC-054: the change on disk comes as `ev:doc-file`, to merge.
            Ok(DocSave::Changed) => {}
            Err(err) => {
                tracing::warn!("[docs] couldn’t save {}: {}", self.doc_id, err.message);
                self.save.failed = Some(err.message);
                // DOC-052: tried again every 5 s (and at the next change).
                self.save.retry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RETRY_EVERY).await;
                    let _ = this.update(cx, |e, cx| {
                        e.save.retry = None;
                        e.save_now(cx);
                    });
                }));
            }
        }
        for (file, by) in std::mem::take(&mut self.queued) {
            self.take_file(&file, &by, cx);
        }
        if std::mem::take(&mut self.save.again) && self.save.failed.is_none() {
            self.save_now(cx);
        } else if self.save.failed.is_none() {
            self.schedule_save(cx);
        }
        cx.notify();
    }

    /// DOC-051: the app quitting: a pending save written before it goes.
    pub fn save_before_quit(&mut self) {
        if !self.dirty() || !self.editable {
            return;
        }
        let Some(base) = self.base.as_deref() else { return };
        if let Err(err) = self
            .nodus
            .docs()
            .save_now(&self.project_id, &self.doc_id, &self.text, base)
        {
            tracing::warn!("[docs] couldn’t save {} as the app quit: {}", self.doc_id, err.message);
        }
    }

    /// DOC-052: whether git lists the file as changed or untracked.
    pub fn check_git(&mut self, cx: &mut Context<'_, Self>) {
        let (nodus, project_id, doc_id) = (self.nodus.clone(), self.project_id.clone(), self.doc_id.clone());
        let rt = crate::board::core_rt(cx);
        cx.spawn(async move |this, cx| {
            let uncommitted =
                crate::board::on_core(&rt, async move { nodus.docs().uncommitted(&project_id, &doc_id).await }).await;
            let _ = this.update(cx, |e, cx| {
                if e.save.uncommitted != Some(uncommitted) {
                    e.save.uncommitted = Some(uncommitted);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---- editing -----------------------------------------------------------------------------

    fn set_sel(&mut self, sel: Range<usize>, reversed: bool) {
        self.reversed = reversed && !sel.is_empty();
        self.sel = sel;
    }

    fn move_to(&mut self, at: usize, cx: &mut Context<'_, Self>) {
        self.set_sel(at..at, false);
        self.moved(cx);
    }

    fn select_to(&mut self, head: usize, cx: &mut Context<'_, Self>) {
        let anchor = self.anchor();
        if head < anchor {
            self.set_sel(head..anchor, true);
        } else {
            self.set_sel(anchor..head, false);
        }
        self.moved(cx);
    }

    fn moved(&mut self, cx: &mut Context<'_, Self>) {
        // DOC-090: the bar put away for a selection comes back for the
        // next one, even the same words selected again.
        if self.asks.hidden_for.as_ref() != Some(&self.sel) {
            self.asks.hidden_for = None;
        }
        self.marked = None;
        self.frame.borrow_mut().reveal = true;
        cx.notify();
    }

    /// A change to the text: its edits made, recorded as one step (or part
    /// of the typing before), the selection after it, and a save to come.
    fn apply(&mut self, change: Change, kind: Kind, cx: &mut Context<'_, Self>) {
        if !self.can_edit() || change.edits.is_empty() {
            return;
        }
        let before = self.sel.clone();
        for edit in &change.edits {
            edit.apply(&mut self.text);
        }
        self.history
            .record(change.edits, before, change.sel.clone(), kind, wall_ms());
        self.set_sel(change.sel, false);
        self.edited(cx);
    }

    fn edited(&mut self, cx: &mut Context<'_, Self>) {
        self.rev += 1;
        self.goal_x = None;
        self.marked = None;
        self.frame.borrow_mut().reveal = true;
        self.schedule_save(cx);
        self.check_slash(cx);
        cx.notify();
    }

    /// `range` replaced by `new`, the caret after it.
    fn replace(&mut self, range: Range<usize>, new: &str, kind: Kind, cx: &mut Context<'_, Self>) {
        let caret = range.start + new.len();
        let edit = Edit::replace(&self.text, range, new);
        self.apply(
            Change {
                edits: vec![edit],
                sel: caret..caret,
            },
            kind,
            cx,
        );
    }

    /// Backspace and its kin: the selection, or `from`..caret, goes.
    fn delete_back(&mut self, from: impl Fn(&str, usize) -> usize, kind: Kind, cx: &mut Context<'_, Self>) {
        let range = if self.sel.is_empty() {
            let at = self.head();
            from(&self.text, at)..at
        } else {
            self.sel.clone()
        };
        if !range.is_empty() {
            self.replace(range, "", kind, cx);
        }
    }

    fn backspace(&mut self, _: &keys::Backspace, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.delete_back(keys::prev_char, Kind::Typing, cx);
    }

    fn delete_word_left(&mut self, _: &keys::DeleteWordLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.delete_back(keys::prev_word, Kind::Other, cx);
    }

    fn delete_to_line_start(&mut self, _: &keys::DeleteToLineStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.delete_back(|t, at| t[..at].rfind('\n').map_or(0, |i| i + 1), Kind::Other, cx);
    }

    fn delete(&mut self, _: &keys::Delete, _: &mut Window, cx: &mut Context<'_, Self>) {
        let range = if self.sel.is_empty() {
            let at = self.head();
            at..keys::next_char(&self.text, at)
        } else {
            self.sel.clone()
        };
        if !range.is_empty() {
            self.replace(range, "", Kind::Typing, cx);
        }
    }

    fn left(&mut self, _: &keys::Left, _: &mut Window, cx: &mut Context<'_, Self>) {
        let at = if self.sel.is_empty() {
            keys::prev_char(&self.text, self.head())
        } else {
            self.sel.start
        };
        self.goal_x = None;
        self.move_to(at, cx);
    }

    fn right(&mut self, _: &keys::Right, _: &mut Window, cx: &mut Context<'_, Self>) {
        let at = if self.sel.is_empty() {
            keys::next_char(&self.text, self.head())
        } else {
            self.sel.end
        };
        self.goal_x = None;
        self.move_to(at, cx);
    }

    fn select_left(&mut self, _: &keys::SelectLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(keys::prev_char(&self.text, self.head()), cx);
    }

    fn select_right(&mut self, _: &keys::SelectRight, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(keys::next_char(&self.text, self.head()), cx);
    }

    fn word_left(&mut self, _: &keys::WordLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(keys::prev_word(&self.text, self.head()), cx);
    }

    fn word_right(&mut self, _: &keys::WordRight, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(keys::next_word(&self.text, self.head()), cx);
    }

    fn select_word_left(&mut self, _: &keys::SelectWordLeft, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(keys::prev_word(&self.text, self.head()), cx);
    }

    fn select_word_right(&mut self, _: &keys::SelectWordRight, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(keys::next_word(&self.text, self.head()), cx);
    }

    fn line_bounds(&self, at: usize) -> Range<usize> {
        let start = self.text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = self.text[at..].find('\n').map_or(self.text.len(), |i| at + i);
        start..end
    }

    fn line_start(&mut self, _: &keys::LineStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(self.line_bounds(self.head()).start, cx);
    }

    fn line_end(&mut self, _: &keys::LineEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(self.line_bounds(self.head()).end, cx);
    }

    fn select_line_start(&mut self, _: &keys::SelectLineStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(self.line_bounds(self.head()).start, cx);
    }

    fn select_line_end(&mut self, _: &keys::SelectLineEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(self.line_bounds(self.head()).end, cx);
    }

    fn doc_start(&mut self, _: &keys::DocStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(0, cx);
    }

    fn doc_end(&mut self, _: &keys::DocEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.move_to(self.text.len(), cx);
    }

    fn select_doc_start(&mut self, _: &keys::SelectDocStart, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(0, cx);
    }

    fn select_doc_end(&mut self, _: &keys::SelectDocEnd, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.goal_x = None;
        self.select_to(self.text.len(), cx);
    }

    /// ↑ and ↓: a row up or down on screen, aiming where the caret was.
    fn vertical(&mut self, down: bool, select: bool, cx: &mut Context<'_, Self>) {
        let head = self.head();
        let target = match self.caret_rect(head) {
            Some(rect) => {
                let x = *self.goal_x.get_or_insert(rect.left());
                // A row further on when one lands where the caret is.
                (1..=3)
                    .map(|rows| {
                        let step = rect.size.height * (rows - 1) as f32;
                        let y = if down {
                            rect.bottom() + px(1.) + step
                        } else {
                            rect.top() - px(1.) - step
                        };
                        self.offset_at(point(x, y)).unwrap_or(head)
                    })
                    .find(|at| *at != head)
                    .unwrap_or(head)
            }
            None if down => self.line_bounds(head).end.saturating_add(1).min(self.text.len()),
            None => self.line_bounds(head).start.saturating_sub(1),
        };
        let goal = self.goal_x;
        if select {
            self.select_to(target, cx);
        } else {
            self.move_to(target, cx);
        }
        self.goal_x = goal;
    }

    fn up(&mut self, _: &keys::Up, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.vertical(false, false, cx);
    }

    fn down(&mut self, _: &keys::Down, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.vertical(true, false, cx);
    }

    fn select_up(&mut self, _: &keys::SelectUp, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.vertical(false, true, cx);
    }

    fn select_down(&mut self, _: &keys::SelectDown, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.vertical(true, true, cx);
    }

    /// DOC-043: Return continues a list, or ends it on an empty item.
    fn newline(&mut self, _: &keys::Newline, _: &mut Window, cx: &mut Context<'_, Self>) {
        let change = keys::newline(&self.text, self.sel.clone(), false);
        self.apply(change, Kind::Other, cx);
    }

    /// DOC-043: ⇧Return starts a plain line.
    fn plain_newline(&mut self, _: &keys::PlainNewline, _: &mut Window, cx: &mut Context<'_, Self>) {
        let change = keys::newline(&self.text, self.sel.clone(), true);
        self.apply(change, Kind::Other, cx);
    }

    /// DOC-043: Tab indents a list item; elsewhere it puts in two spaces.
    fn indent(&mut self, _: &keys::Indent, _: &mut Window, cx: &mut Context<'_, Self>) {
        match keys::indent(&self.text, self.sel.clone(), false) {
            Some(change) => self.apply(change, Kind::Other, cx),
            None => self.replace(self.sel.clone(), "  ", Kind::Typing, cx),
        }
    }

    fn outdent(&mut self, _: &keys::Outdent, _: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(change) = keys::indent(&self.text, self.sel.clone(), true) {
            self.apply(change, Kind::Other, cx);
        }
    }

    /// DOC-045: ⌘B and ⌘I.
    fn bold(&mut self, _: &keys::Bold, _: &mut Window, cx: &mut Context<'_, Self>) {
        let change = keys::wrap(&self.text, self.sel.clone(), "**");
        self.apply(change, Kind::Other, cx);
    }

    fn italic(&mut self, _: &keys::Italic, _: &mut Window, cx: &mut Context<'_, Self>) {
        let change = keys::wrap(&self.text, self.sel.clone(), "*");
        self.apply(change, Kind::Other, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.set_sel(0..self.text.len(), false);
        self.marked = None;
        cx.notify();
    }

    /// DOC-045: copy and cut carry plain text.
    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.sel.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.sel.clone()].to_owned()));
        }
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<'_, Self>) {
        if self.sel.is_empty() || !self.can_edit() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.sel.clone()].to_owned()));
        self.replace(self.sel.clone(), "", Kind::Other, cx);
    }

    /// DOC-045: pasted rich text comes in as its plain text, `\r` taken out.
    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.replace(self.sel.clone(), &text, Kind::Other, cx);
    }

    /// DOC-046: the doc's own undo and redo, saved like any edit.
    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_edit() {
            return;
        }
        if let Some(sel) = self.history.undo(&mut self.text) {
            let sel = clamp(&self.text, sel);
            self.set_sel(sel, false);
            self.edited(cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.can_edit() {
            return;
        }
        if let Some(sel) = self.history.redo(&mut self.text) {
            let sel = clamp(&self.text, sel);
            self.set_sel(sel, false);
            self.edited(cx);
        }
    }

    // ---- the pointer -------------------------------------------------------------------------

    /// The byte of the text under a point, from the lines as last drawn.
    fn offset_at(&self, p: Point<Pixels>) -> Option<usize> {
        let frame = self.frame.borrow();
        if !frame.ready || frame.rows.len() != frame.lines.len() || frame.rows.is_empty() {
            return None;
        }
        let last = frame.rows.len() - 1;
        if p.y >= frame.rows[last].bottom() {
            return Some(self.text.len());
        }
        let i = frame.rows.iter().position(|r| p.y < r.bottom()).unwrap_or(last);
        let line = &frame.lines[i];
        Some(match &line.words {
            Some(w) => {
                let b = w.layout.bounds();
                let inside = point(
                    p.x.clamp(b.left(), b.right()),
                    p.y.clamp(b.top(), (b.bottom() - px(1.)).max(b.top())),
                );
                let shown = w.layout.index_for_position(inside).unwrap_or_else(|i| i);
                w.to_src(shown).min(line.range.end)
            }
            None => line.range.start,
        })
    }

    /// Where the caret sits for byte `at`: a thin box a line tall.
    fn caret_rect(&self, at: usize) -> Option<Bounds<Pixels>> {
        let frame = self.frame.borrow();
        if !frame.ready || frame.rows.len() != frame.lines.len() || frame.lines.is_empty() {
            return None;
        }
        let i = frame
            .lines
            .iter()
            .position(|l| at <= l.range.end)
            .unwrap_or(frame.lines.len() - 1);
        let width = px((CARET_W * frame.scale).max(1.));
        let line = &frame.lines[i];
        match &line.words {
            Some(w) => {
                let p = w.position(w.to_shown(at))?;
                Some(Bounds::new(p, size(width, w.layout.line_height())))
            }
            None => {
                let row = frame.rows[i];
                Some(Bounds::new(row.origin, size(width, row.size.height)))
            }
        }
    }

    /// DOC-044: the task line whose box is under a point, if it's a line
    /// the caret isn't on (whose marks were hidden).
    fn task_box_at(&self, p: Point<Pixels>) -> Option<usize> {
        let frame = self.frame.borrow();
        if !frame.ready || frame.rows.len() != frame.lines.len() {
            return None;
        }
        let i = frame.rows.iter().position(|r| r.contains(&p))?;
        let line = &frame.lines[i];
        let MdKind::Task { indent, .. } = line.kind else {
            return None;
        };
        if line.marks {
            return None;
        }
        let left = frame.rows[i].left() + px(item_indent(indent) * frame.scale);
        (p.x >= left && p.x < left + px(ITEM_IN * frame.scale)).then_some(i)
    }

    fn press(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        // DOC-044: a task's box ticks without moving the caret.
        if e.click_count == 1
            && !e.modifiers.shift
            && self.can_edit()
            && let Some(i) = self.task_box_at(e.position)
        {
            let lines = md_lines(&self.text);
            if let Some(edit) = lines.get(i).and_then(|l| keys::toggle_task(&self.text, l)) {
                let sel = self.sel.clone();
                let reversed = self.reversed;
                self.apply(
                    Change {
                        edits: vec![edit],
                        sel: sel.clone(),
                    },
                    Kind::Other,
                    cx,
                );
                self.set_sel(sel, reversed);
                self.frame.borrow_mut().reveal = false;
            }
            return;
        }
        let Some(at) = self.offset_at(e.position) else {
            return;
        };
        // DOC-041: ⌘-click (Ctrl-click) on a link opens it.
        if e.modifiers.secondary(cx)
            && let Some(url) = self.link_under(at)
        {
            crate::servers::open_url(&url, cx);
            return;
        }
        // DOC-111: a click on a thread's words scrolls the margin to it and
        // rings it; the caret goes there as any click puts it.
        if e.click_count == 1 && !e.modifiers.modified() {
            let spots = self.comment_spots(cx);
            if let Some((id, _)) = spots
                .iter()
                .find(|(_, r)| r.as_ref().is_some_and(|r| r.start <= at && at < r.end))
            {
                super::comments::show_thread(&self.doc_id, id, cx);
            }
        }
        self.goal_x = None;
        let unit = match e.click_count {
            1 => Unit::Char,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let origin = match unit {
            Unit::Char => at..at,
            Unit::Word => keys::word_at(&self.text, at),
            Unit::Line => keys::line_at(&self.text, at),
        };
        if e.modifiers.shift && unit == Unit::Char {
            self.select_to(at, cx);
            self.dragging = Some((unit, self.anchor()..self.anchor()));
        } else {
            self.set_sel(origin.clone(), false);
            self.dragging = Some((unit, origin));
            self.moved(cx);
        }
    }

    /// A drag with the button held: the selection runs from where it began.
    fn drag_to(&mut self, p: Point<Pixels>, cx: &mut Context<'_, Self>) {
        let Some((unit, origin)) = self.dragging.clone() else {
            return;
        };
        let Some(at) = self.offset_at(p) else { return };
        let here = match unit {
            Unit::Char => at..at,
            Unit::Word => keys::word_at(&self.text, at),
            Unit::Line => keys::line_at(&self.text, at),
        };
        let (start, end) = (origin.start.min(here.start), origin.end.max(here.end));
        let reversed = here.start < origin.start;
        if self.sel != (start..end) || self.reversed != reversed {
            self.set_sel(start..end, reversed);
            self.moved(cx);
        }
    }

    /// The link's url whose words are at byte `at`, if any it may open.
    fn link_under(&self, at: usize) -> Option<String> {
        link_to_open(&self.text, at)
    }

    // ---- drawing -----------------------------------------------------------------------------

    /// The lines the caret or selection is on, whose marks show (DOC-040).
    fn mark_lines(&self, lines: &[nodus_domain::markdown::MdLine], focused: bool) -> Range<usize> {
        if !focused || lines.is_empty() {
            return 0..0;
        }
        line_index(lines, self.sel.start)..line_index(lines, self.sel.end) + 1
    }

    fn render_text(&mut self, raw: bool, window: &mut Window, cx: &mut Context<'_, Self>) -> gpui::AnyElement {
        let t = theme::tokens(cx);
        let focused = self.focus.is_focused(window);
        // DOC-091: the words asked about stay selected under the ask box.
        let asking = matches!(self.asks.open.as_ref().map(|o| &o.at), Some(AskAt::Selection(_)));
        let md = md_lines(&self.text);
        let marks = if raw { 0..0 } else { self.mark_lines(&md, focused) };
        // DOC-053, DOC-101: fading out over its 2.2 s.
        let (glowing, glow_color): (&[usize], gpui::Hsla) = match self.glow.as_ref() {
            Some((lines, at, claude)) if at.elapsed() < GLOW_FOR => {
                window.request_animation_frame();
                let left = 1.0 - at.elapsed().as_secs_f32() / GLOW_FOR.as_secs_f32();
                let (color, a) = if *claude {
                    (theme::ai::SPARKLE, CLAUDE_GLOW)
                } else {
                    (t.accent, GLOW)
                };
                (lines.as_slice(), alpha(color, a * left))
            }
            _ => (&[], t.accent.into()),
        };
        // DOC-094: the line its Claude is working on.
        let flag_line = self.claude.as_ref().and_then(|c| c.line);
        let mut drawn = Vec::with_capacity(md.len());
        let mut rows = Vec::with_capacity(md.len());
        for (i, l) in md.iter().enumerate() {
            let shows = marks.contains(&i);
            let (el, words) = if raw {
                let (el, w) = lines::raw_line(l.text(&self.text), l.range.start, &t);
                (el, Some(w))
            } else {
                lines::line(&self.text, l, shows, &t)
            };
            drawn.push(Drawn {
                range: l.range.clone(),
                kind: l.kind,
                marks: shows || raw,
                words,
            });
            rows.push(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when(glowing.contains(&i), |d| d.bg(glow_color))
                    .when(flag_line == Some(i), |d| d.relative().child(flag()))
                    .child(el),
            );
        }
        {
            let mut frame = self.frame.borrow_mut();
            frame.lines = drawn;
            frame.ready = false;
        }
        let frame = self.frame.clone();
        let me = cx.entity();
        let (sel, head) = (self.sel.clone(), self.head());
        let selecting = self.dragging.is_some();
        let selection_color = gpui::component::theme::Theme::global(cx).selection;
        let caret_color = gpui::Hsla::from(t.accent);
        let focus = self.focus.clone();
        let editable = self.can_edit();

        let collapsed = sel.is_empty();
        // DOC-111: the threads' words, in the yellow notes tone at 28%.
        let commented: Vec<Range<usize>> = self
            .comment_spots(cx)
            .iter()
            .filter_map(|(_, words)| words.clone())
            .collect();
        let comment_color = alpha(super::comments::NOTE_TONE, super::comments::WORDS_TINT);
        // Under the text: the threads' words, then the selection.
        let under = {
            let me = me.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    let editor = me.read(cx);
                    for words in &commented {
                        for rect in editor.selection_rects(words) {
                            window.paint_quad(fill(rect, comment_color));
                        }
                    }
                    if !(focused || asking) || sel.is_empty() {
                        return;
                    }
                    for rect in editor.selection_rects(&sel) {
                        window.paint_quad(fill(rect, selection_color));
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        // Over it: the caret, the input method's hold, and a drag.
        let over = {
            let frame = frame.clone();
            canvas(
                move |_, window, _| {
                    let mut f = frame.borrow_mut();
                    f.ready = true;
                    f.scale = crate::board::units::scale(window);
                },
                move |bounds, _, window, cx| {
                    if focused {
                        let editor = me.read(cx);
                        if let Some(caret) = editor.caret_rect(head) {
                            if collapsed {
                                window.paint_quad(fill(caret, caret_color));
                            }
                            editor.reveal(caret, window);
                        }
                    }
                    if editable {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, me.clone()), cx);
                    }
                    if selecting {
                        let m = me.clone();
                        window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture && e.pressed_button == Some(MouseButton::Left) {
                                m.update(cx, |ed, cx| ed.drag_to(e.position, cx));
                            }
                        });
                        let m = me.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                m.update(cx, |ed, cx| {
                                    ed.dragging = None;
                                    cx.notify();
                                });
                            }
                        });
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let rows_frame = self.frame.clone();
        div()
            .relative()
            .w_full()
            .max_w(fu(COLUMN))
            .mx_auto()
            .text_color(t.text_primary)
            .child(under)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .on_children_prepainted(move |bounds, _, _| rows_frame.borrow_mut().rows = bounds)
                    .children(rows),
            )
            .child(over)
            .into_any_element()
    }

    /// The selection's boxes, line by line, as last drawn.
    pub(super) fn selection_rects(&self, sel: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let frame = self.frame.borrow();
        if !frame.ready || frame.rows.len() != frame.lines.len() {
            return Vec::new();
        }
        let newline_w = px(6. * frame.scale);
        let mut rects = Vec::new();
        for (line, row) in frame.lines.iter().zip(&frame.rows) {
            if line.range.end < sel.start || line.range.start > sel.end {
                continue;
            }
            let (s, e) = (sel.start.max(line.range.start), sel.end.min(line.range.end));
            let past_end = sel.end > line.range.end;
            let Some(w) = &line.words else {
                if past_end {
                    rects.push(Bounds::new(row.origin, size(newline_w, row.size.height)));
                }
                continue;
            };
            let b = w.layout.bounds();
            let lh = w.layout.line_height();
            // It starts on the row its first word is on, and ends where its
            // last one does.
            let (Some(a), Some(z)) = (w.position(w.to_shown(s)), w.layout.position_for_index(w.to_shown(e))) else {
                continue;
            };
            let end_x = |x: Pixels| if past_end { (x + newline_w).max(x) } else { x };
            if a.y == z.y {
                let right = end_x(z.x);
                if right > a.x {
                    rects.push(Bounds::from_corners(a, point(right, a.y + lh)));
                }
                continue;
            }
            rects.push(Bounds::from_corners(a, point(b.right(), a.y + lh)));
            let mut y = a.y + lh;
            while y < z.y {
                rects.push(Bounds::from_corners(point(b.left(), y), point(b.right(), y + lh)));
                y += lh;
            }
            rects.push(Bounds::from_corners(point(b.left(), z.y), point(end_x(z.x), z.y + lh)));
        }
        rects
    }

    /// Scrolls the caret into view after a key or an edit moved it.
    fn reveal(&self, caret: Bounds<Pixels>, window: &mut Window) {
        let mut frame = self.frame.borrow_mut();
        if !std::mem::take(&mut frame.reveal) {
            return;
        }
        let view = self.scroll.bounds();
        if view.size.height <= px(0.) {
            return;
        }
        let room = px(REVEAL_ROOM * frame.scale);
        let mut offset = self.scroll.offset();
        if caret.bottom() + room > view.bottom() {
            offset.y -= caret.bottom() + room - view.bottom();
        } else if caret.top() - room < view.top() {
            offset.y += view.top() - (caret.top() - room);
        }
        let max = self.scroll.max_offset();
        offset.y = offset.y.clamp(-max.y, px(0.));
        if offset != self.scroll.offset() {
            self.scroll.set_offset(offset);
            window.refresh();
        }
    }
}

/// Its Claude (DOC-080…DOC-102): asking it, following its turns, and what
/// its changes say.
impl DocEditor {
    /// The session of its Claude, once it has one: as an ask or `Its Claude`
    /// gave it, else as the board has it.
    pub fn claude_id(&self, cx: &gpui::App) -> Option<String> {
        self.claude_id.clone().or_else(|| {
            let board = self.state.read(cx).board.as_ref()?;
            board.docs.iter().find(|d| d.id == self.doc_id)?.session_id.clone()
        })
    }

    /// Its Claude's session as an ask or `Its Claude` gave it, without
    /// reading the board (for code that's updating it).
    pub fn known_claude_id(&self) -> Option<String> {
        self.claude_id.clone()
    }

    /// Its Claude's session, as `docs:claude` gave it.
    pub fn set_claude_id(&mut self, id: String) {
        self.claude_id = Some(id);
    }

    /// The turn under way, or one begun now, counted from the text as it is.
    fn claude_turn(&mut self) -> &mut ClaudeTurn {
        if self.claude.is_none() {
            self.turns += 1;
            self.claude = Some(ClaudeTurn {
                n: self.turns,
                before: self.text.clone(),
                line: None,
                asked: false,
                queued: false,
                working: false,
                changed: false,
            });
        }
        self.claude.as_mut().expect("a turn")
    }

    /// DOC-101: its Claude changed the file: the message line says what
    /// the turn has done so far, and how to take it back.
    fn claude_changed(&mut self, cx: &mut Context<'_, Self>) {
        let Some(turn) = self.claude.as_mut() else { return };
        turn.changed = true;
        let Some(said) = turn_said(&turn.before, &self.text) else {
            return;
        };
        let undo = if crate::platform::Platform::CURRENT.is_mac() {
            "⌘Z"
        } else {
            "Ctrl+Z"
        };
        self.say_message(
            Message {
                text: format!("{said} · {undo} to undo"),
                claude: true,
                its_claude: false,
            },
            cx,
        );
    }

    /// DOC-093, DOC-094: what's asked goes to its Claude through
    /// `docs:ask`, any pending save written first so the file matches, and
    /// the flag goes on the line it's about while it works.
    pub(super) fn ask_claude(&mut self, at: &AskAt, asked: &str, cx: &mut Context<'_, Self>) {
        let line = match at {
            AskAt::Selection(sel) => self.text[..sel.start].matches('\n').count(),
            AskAt::Write(line) => *line,
        };
        let ask = at.ask(&self.text, asked);
        let (n, text) = self.begin_ask(Some(line), true, cx);
        let (nodus, project_id, doc_id) = (self.nodus.clone(), self.project_id.clone(), self.doc_id.clone());
        let rt = crate::board::core_rt(cx);
        cx.spawn(async move |this, cx| {
            let asked = crate::board::on_core(
                &rt,
                async move { nodus.docs().ask(&project_id, &doc_id, &ask, &text).await },
            )
            .await;
            let _ = this.update(cx, |e, cx| e.asked(n, asked, cx));
        })
        .detach();
        cx.notify();
    }

    /// DOC-093, DOC-094: an ask begins: any pending save written first, so
    /// the file matches the text asked about, and a turn of its own, with
    /// the flag on `line` (from 0) while its Claude works. `asked` for the
    /// text's own asks, which say so when they change nothing (DOC-102).
    /// Gives the turn and the text as it's asked.
    pub(super) fn begin_ask(&mut self, line: Option<usize>, asked: bool, cx: &mut Context<'_, Self>) -> (u64, String) {
        self.flush(cx);
        self.claude = None;
        let turn = self.claude_turn();
        turn.line = line;
        turn.asked = asked;
        let n = turn.n;
        cx.notify();
        (n, self.text.clone())
    }

    /// What `docs:ask` answered for turn `n`: its Claude, or why it
    /// couldn't be asked, on the message line (DOC-081).
    pub(super) fn asked(
        &mut self,
        n: u64,
        asked: Result<DocAsked, nodus_core::CommandError>,
        cx: &mut Context<'_, Self>,
    ) {
        match asked {
            Ok(asked) => {
                self.claude_id = Some(asked.session_id);
                if let Some(turn) = self.claude.as_mut().filter(|t| t.n == n) {
                    turn.queued = asked.queued;
                }
            }
            // DOC-081: `Couldn’t start its Claude: <why>`.
            Err(err) => {
                if self.claude.as_ref().is_some_and(|t| t.n == n) {
                    self.claude = None;
                }
                self.say(err.message, cx);
            }
        }
        cx.notify();
    }

    /// Its Claude's status changed: working, it has a turn (and the flag);
    /// done, the turn ends once its last changes have been read (DOC-100),
    /// saying why when an ask changed nothing (DOC-102).
    pub fn claude_status(&mut self, status: SessionStatus, cx: &mut Context<'_, Self>) {
        match status {
            SessionStatus::Working => {
                let turn = self.claude_turn();
                turn.working = true;
                turn.queued = false;
            }
            SessionStatus::Waiting => {}
            SessionStatus::Done => {
                let Some(turn) = self.claude.as_mut().filter(|t| !t.queued) else {
                    return;
                };
                turn.working = false;
                let n = turn.n;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(TURN_TAIL).await;
                    let _ = this.update(cx, |e, cx| e.end_turn(n, cx));
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn end_turn(&mut self, n: u64, cx: &mut Context<'_, Self>) {
        let Some(turn) = self.claude.take_if(|t| t.n == n && !t.working && !t.queued) else {
            return;
        };
        cx.notify();
        if !turn.asked || turn.changed {
            return;
        }
        // DOC-102: in its last words.
        let (nodus, project_id, doc_id) = (self.nodus.clone(), self.project_id.clone(), self.doc_id.clone());
        let rt = crate::board::core_rt(cx);
        cx.spawn(async move |this, cx| {
            let words =
                crate::board::on_core(&rt, async move { nodus.docs().claude_words(&project_id, &doc_id) }).await;
            let _ = this.update(cx, |e, cx| {
                let message = Message {
                    text: didnt_change(words.as_deref()),
                    claude: true,
                    its_claude: true,
                };
                e.say_message(message, cx);
            });
        })
        .detach();
    }

    /// DOC-022, DOC-094: its Claude is at work on this doc.
    pub fn claude_working(&self) -> bool {
        self.claude.is_some()
    }
}

/// Where byte `at` of `old` goes in `new`: its line moved by the lines
/// added or removed above it, its column kept (DOC-053).
fn keep_place(old: &str, new: &str, at: usize) -> usize {
    let line = old[..at].matches('\n').count();
    let col = at - old[..at].rfind('\n').map_or(0, |i| i + 1);
    let target = moved_line(old, new, line);
    let starts: Vec<usize> = std::iter::once(0)
        .chain(new.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let start = starts[target.min(starts.len() - 1)];
    let end = new[start..].find('\n').map_or(new.len(), |i| start + i);
    let mut at = (start + col).min(end);
    while !new.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// A selection kept inside the text and on character boundaries.
fn clamp(text: &str, sel: Range<usize>) -> Range<usize> {
    let fix = |mut at: usize| {
        at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    fix(sel.start)..fix(sel.end)
}

impl Render for DocEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = theme::tokens(cx);
        let read = self.state.read(cx).docs.read.get(&self.doc_id).cloned();
        let raw = shows_raw(&self.doc_id, cx);
        let root = div()
            .id(gpui::SharedString::from(format!("doc-editor-{}", self.doc_id)))
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .size_full();
        let Some(read) = read else {
            return root.into_any_element();
        };
        if !self.loaded {
            self.load(&read.file, cx);
        }
        // DOC-049, DOC-056: a file that's gone, too large or not text.
        if !read.file.readable() {
            return root
                .child(page(
                    gpui::SharedString::from(format!("doc-page-{}", self.doc_id)),
                    &self.path,
                    &read.file,
                    self.on_remove.clone(),
                    &t,
                ))
                .into_any_element();
        }
        // Placed from the text as last laid out, before it's laid out again.
        let asks = self.render_asks(window, cx);
        let text = self.render_text(raw, window, cx);
        // DOC-091: the ask box's field has the keys while it's open: the
        // field passes on Return and the keys it doesn't use, which the text
        // mustn't take.
        let keys = self.asks.open.is_none();
        root.cursor_text()
            // DOC-090: Esc puts the selection bar away, and doesn't fold the doc.
            .on_key_down(cx.listener(|e, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() && e.bar_shows(window) {
                    cx.stop_propagation();
                    e.asks.hidden_for = Some(e.selection());
                    cx.notify();
                }
            }))
            .when(keys, |d| {
                d.on_action(cx.listener(Self::backspace))
                    .on_action(cx.listener(Self::delete))
                    .on_action(cx.listener(Self::delete_word_left))
                    .on_action(cx.listener(Self::delete_to_line_start))
                    .on_action(cx.listener(Self::left))
                    .on_action(cx.listener(Self::right))
                    .on_action(cx.listener(Self::up))
                    .on_action(cx.listener(Self::down))
                    .on_action(cx.listener(Self::select_left))
                    .on_action(cx.listener(Self::select_right))
                    .on_action(cx.listener(Self::select_up))
                    .on_action(cx.listener(Self::select_down))
                    .on_action(cx.listener(Self::word_left))
                    .on_action(cx.listener(Self::word_right))
                    .on_action(cx.listener(Self::select_word_left))
                    .on_action(cx.listener(Self::select_word_right))
                    .on_action(cx.listener(Self::line_start))
                    .on_action(cx.listener(Self::line_end))
                    .on_action(cx.listener(Self::select_line_start))
                    .on_action(cx.listener(Self::select_line_end))
                    .on_action(cx.listener(Self::doc_start))
                    .on_action(cx.listener(Self::doc_end))
                    .on_action(cx.listener(Self::select_doc_start))
                    .on_action(cx.listener(Self::select_doc_end))
                    .on_action(cx.listener(Self::newline))
                    .on_action(cx.listener(Self::plain_newline))
                    .on_action(cx.listener(Self::indent))
                    .on_action(cx.listener(Self::outdent))
                    .on_action(cx.listener(Self::bold))
                    .on_action(cx.listener(Self::italic))
                    .on_action(cx.listener(Self::select_all))
                    .on_action(cx.listener(Self::copy))
                    .on_action(cx.listener(Self::cut))
                    .on_action(cx.listener(Self::paste))
                    .on_action(cx.listener(Self::undo))
                    .on_action(cx.listener(Self::redo))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|e, _: &MouseUpEvent, _, cx| {
                    e.dragging = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .id(gpui::SharedString::from(format!("doc-scroll-{}", self.doc_id)))
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().w_full().pt(fu(ABOVE)).px(fu(SIDES)).pb(fu(BELOW)).child(text)),
            )
            .children(asks)
            .into_any_element()
    }
}

/// DOC-094: `✦ Claude` at the start of the line its Claude works on (10/14,
/// white on its colour, corners 3 but the bottom left), with a 2-unit bar
/// of the same colour down the line, as a second caret.
fn flag() -> impl IntoElement {
    let color = theme::ai::SPARKLE;
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(fu(-6.))
        .w(fu(2.))
        .bg(color)
        .child(
            div()
                .absolute()
                .bottom_full()
                .left_0()
                .px(fu(4.))
                .rounded_t(fu(3.))
                .rounded_br(fu(3.))
                .bg(color)
                .text_size(fu(10.))
                .line_height(fu(14.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::white())
                .whitespace_nowrap()
                .child("✦ Claude"),
        )
}

impl EntityInputHandler for DocEditor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<String> {
        let range = self.bytes_of_utf16(&range);
        *adjusted = Some(self.utf16_of_bytes(&range));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<'_, Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.utf16_of_bytes(&self.sel),
            reversed: self.reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<'_, Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| self.utf16_of_bytes(m))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<'_, Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range
            .map(|r| self.bytes_of_utf16(&r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.sel.clone());
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.replace(range, &text, Kind::Typing, cx);
        // DOC-092: `/` alone on a line asks its Claude to write there.
        if text == "/" {
            self.slash_typed(window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range
            .map(|r| self.bytes_of_utf16(&r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.sel.clone());
        let start = range.start;
        self.replace(range, text, Kind::Typing, cx);
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(sel) = selected {
            let a = start + js::utf16_to_byte(text, sel.start);
            let b = start + js::utf16_to_byte(text, sel.end);
            self.set_sel(a..b, false);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.bytes_of_utf16(&range);
        self.caret_rect(range.start)
    }

    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<'_, Self>,
    ) -> Option<usize> {
        let at = self.offset_at(p)?;
        Some(js::byte_to_utf16(&self.text, at))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<'_, Self>) -> bool {
        self.can_edit()
    }
}

impl DocEditor {
    fn utf16_of_bytes(&self, range: &Range<usize>) -> Range<usize> {
        js::byte_to_utf16(&self.text, range.start)..js::byte_to_utf16(&self.text, range.end)
    }

    fn bytes_of_utf16(&self, range: &Range<usize>) -> Range<usize> {
        js::utf16_to_byte(&self.text, range.start)..js::utf16_to_byte(&self.text, range.end)
    }
}

/// DOC-041, DOC-140: the url of the link whose words are at byte `at` of a
/// doc's `text`, for ⌘-click to open: a web or mail link only, since any
/// other scheme could start an app.
fn link_to_open(text: &str, at: usize) -> Option<String> {
    let lines = md_lines(text);
    let line = &lines[line_index(&lines, at)];
    link_at(line.text(text), at - line.range.start).filter(|url| nodus_platform::shell::is_web_or_mail_link(url))
}

/// The editor as tests drive it: text, a selection, and the edits keys make.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_053_keeps_the_caret_on_its_line_and_column() {
        let old = "# T\nalpha\nbeta";
        // Two lines added above beta: the caret at "be|ta" stays there.
        let new = "# T\nnew one\nnew two\nalpha\nbeta";
        let at = old.find("beta").unwrap() + 2;
        assert_eq!(keep_place(old, new, at), new.find("beta").unwrap() + 2);
        // A shorter line: the column is kept to its end.
        assert_eq!(keep_place("abcdef", "ab", 5), 2);
        // Never inside a character.
        assert_eq!(keep_place("aaaa", "aé", 2), 1);
    }

    #[test]
    fn doc_140_cmd_click_opens_web_and_mail_links_only() {
        let text = "# Links\n\
                    See [the site](https://example.com/a) or [write](mailto:a@example.com).\n\
                    Run [the calculator](file:///System/Applications/Calculator.app) or [code](vscode://file/etc/hosts).\n\
                    Plain words.";
        let on = |words: &str| text.find(words).unwrap() + 1;
        assert_eq!(link_to_open(text, on("the site")), Some("https://example.com/a".into()));
        assert_eq!(link_to_open(text, on("write")), Some("mailto:a@example.com".into()));
        // Links to apps aren't opened: the click is a click in the text.
        assert_eq!(link_to_open(text, on("the calculator")), None);
        assert_eq!(link_to_open(text, on("code")), None);
        assert_eq!(link_to_open(text, on("Plain")), None);
    }

    #[test]
    fn doc_052_says_how_saving_goes() {
        assert_eq!(SaveState::Saving.label(), "Saving…");
        assert_eq!(SaveState::Saved { uncommitted: true }.label(), "Saved · not committed");
        assert_eq!(SaveState::Saved { uncommitted: false }.label(), "Saved");
        assert_eq!(
            SaveState::Failed("Permission denied".into()).label(),
            "Couldn’t save: Permission denied"
        );
    }
}
