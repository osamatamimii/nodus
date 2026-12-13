//! Rails on the canvas (spec 23), the board's side of them: making one and
//! writing its name (RAIL-010…RAIL-013), moving and resizing it (RAIL-027,
//! RAIL-028), its menus and what they do (RAIL-023, RAIL-030…RAIL-033), its
//! tickets' clicks, menu and card, the pill and the add bar under it with
//! its mic, and the tickets Claude prepares from it, as chips until they
//! land (TICKET-010…TICKET-012, TICKET-018, TICKET-020…TICKET-025,
//! TICKET-066, TICKET-067),
//! sticky notes and sessions dropped on it (TICKET-014, TICKET-015), links
//! drawn from its ports (RAIL-024) and its arrows' transfers (RAIL-102). A
//! rail is drawn by `cards/rail.rs` and a ticket by `cards/ticket.rs`; the
//! pill and the add bar by `overlays/add_bar.rs`; the dialogs are
//! `rail_dialogs.rs`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::component::input::{InputEvent, InputState};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, Pixels, Point as GPoint, SharedString, Subscription,
    Task, WeakEntity, Window,
};
use nodus_board::geometry::{Point, Size};
use nodus_board::rails::order::Tickets;
use nodus_board::rails::stations::{self, Extras};
use nodus_board::rails::{NewTicket, RailPatch, TicketPatch, checks, loose, outputs};
use nodus_core::{CommandResult, Nodus, TicketDraft};
use nodus_domain::{
    BoardRail, BoardSnapshot, BoardTicket, PauseWhy, RailMode, RailProcessor, Rect, SessionCard, TicketStatus,
    Transfer, js,
};
use nodus_voice::controller::Phase;

use super::canvas::{BoardCanvas, Gesture};
use super::scene::{FlowNode, NodeKind};
use crate::components::context_menu::MenuItem;
use crate::components::icon::Icon;
use crate::usage::{Feature, Kind, Via};

/// RAIL-028: the grab zone at a rail's bottom-right corner, in board units.
pub const RESIZE_ZONE: f64 = 16.0;
/// TICKET-020: how long the pointer rests on a ticket before its card shows.
const HOVER_MS: u64 = 500;
/// RAIL-203: the pointer rests this long on a working chip before its peek.
const PEEK_MS: u64 = 300;
/// How long the card waits for the pointer to come over it from the chip.
const LEAVE_MS: u64 = 120;
/// RAIL-048: the ring round a ticket's chip a place's click pans to.
pub const RING_MS: f64 = 1000.0;
/// TICKET-010: how long a rail's pill stays once the pointer leaves the
/// rail, so it can cross the gap to the pill.
pub const PILL_GRACE: Duration = Duration::from_millis(250);

/// TICKET-010: the add bar open under a rail.
pub(crate) struct AddBar {
    pub rail: String,
    pub input: Entity<InputState>,
    /// TICKET-018: its mic, held here so the bar knows while it listens.
    /// It goes, and stops, with the bar (VOICE-035).
    pub mic: Entity<crate::voice::Mic>,
    /// The mic's phase when it last changed.
    heard: Phase,
    /// TICKET-018: what was said, typed in at the caret when next drawn.
    said: Option<String>,
    _sub: Subscription,
    _mic_sub: Subscription,
}

/// TICKET-018: what the add bar's mic types in at the caret: what was
/// said, on one line, after a space when the field has words already.
/// Nothing for nothing said.
pub(crate) fn typed_in(value: &str, said: &str) -> Option<String> {
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    if said.is_empty() {
        None
    } else if js::trim(value).is_empty() {
        Some(said)
    } else {
        Some(format!(" {said}"))
    }
}

/// TICKET-010, TICKET-018: whether an add bar the keyboard has left
/// closes, given its mic's phase before and now, and whether its notice is
/// up. Not while the mic listens or writes down, nor while its notice is
/// up, nor just after it wrote something down, which is on its way into
/// the field.
pub(crate) fn left_bar_closes(was: Phase, now: Phase, notice: bool) -> bool {
    now == Phase::Idle && !notice && was != Phase::Transcribing
}

/// TICKET-010: what Return (or ⌘Return, Ctrl+Return elsewhere) in the add
/// bar sends Claude to prepare: the field's words, trimmed; nothing while
/// it's empty. Both keys prepare the ticket.
pub(crate) fn bar_sentence(value: &str, _secondary: bool) -> Option<String> {
    let sentence = js::trim(value);
    (!sentence.is_empty()).then(|| sentence.to_owned())
}

/// TICKET-067: the ticket card's line for a ticket Claude couldn't
/// prepare, from the run's failure (TICKET-011) or the rail's refusal.
pub fn prepare_failure(error: &str) -> String {
    let why = error.strip_prefix("Claude couldn’t draft it: ").unwrap_or(error);
    let why = match why {
        "Drafting the ticket took too long" => "it took too long",
        why => why,
    };
    format!("Claude couldn’t prepare it: {why}")
}

/// TICKET-010: whether a rail's pill shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PillState {
    /// The pointer is over the rail or the pill, or left them within the
    /// grace (PILL_GRACE).
    pub hovered: bool,
    pub selected: bool,
    /// Nothing is drawn in its lane: no tickets, places or chips.
    pub empty: bool,
    /// A read-only board, or one whose rails can't change.
    pub locked: bool,
    /// Its add bar is open, in the pill's place.
    pub bar_open: bool,
    /// Something is dragged, or a rail resized.
    pub busy: bool,
}

impl PillState {
    pub fn shows(&self) -> bool {
        !self.locked && !self.bar_open && !self.busy && (self.hovered || self.selected || self.empty)
    }
}

/// TICKET-010: the rail the pointer is over, or was until `left`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PillHover {
    pub rail: String,
    pub left: Option<Instant>,
}

impl PillHover {
    /// Whether `rail`'s pill is still hovered at `now`: the pointer is on
    /// it, or left it less than PILL_GRACE ago.
    pub fn holds(&self, rail: &str, now: Instant) -> bool {
        self.rail == rail
            && self
                .left
                .is_none_or(|at| now.saturating_duration_since(at) < PILL_GRACE)
    }
}

/// TICKET-018: what the add bar's mic does with what was said: it goes
/// into the field on `rail`, if that's still the one open.
fn said_into(canvas: WeakEntity<BoardCanvas>, rail: String) -> crate::voice::OnText {
    Rc::new(move |text: String, cx: &mut gpui::App| {
        let _ = canvas.update(cx, |c, cx| {
            if let Some(field) = c.rails.add.as_mut()
                && field.rail == rail
            {
                let said = field.said.get_or_insert_default();
                if !said.is_empty() {
                    said.push(' ');
                }
                said.push_str(&text);
                cx.notify();
            }
        });
    })
}

/// RAIL-013: a rail's name being written.
pub(crate) struct RenameField {
    pub rail: String,
    pub input: Entity<InputState>,
    _sub: Subscription,
}

/// TICKET-010, TICKET-066: a sentence Claude is preparing a ticket from
/// for a rail, in the background, and its chip on the rail.
pub(crate) struct Drafting {
    /// Which one this is, so it takes only itself off when it's done.
    pub key: u64,
    pub rail: String,
    pub sentence: String,
    pub state: Prep,
    _task: Task<()>,
}

/// Where a ticket being prepared is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Prep {
    /// Claude is at it (TICKET-066).
    Preparing,
    /// TICKET-067: Claude couldn't prepare it, or the rail wouldn't take
    /// it: Claude's draft then, and why not.
    Failed { draft: Option<TicketDraft>, error: String },
    /// It's on the rail as this ticket: its chip goes once the board has
    /// it, so it takes the chip's place with no gap.
    Landed(String),
}

/// TICKET-012: the ticket Claude drafted, from the user, as it goes on the
/// rail.
pub(crate) fn drafted_ticket(draft: &TicketDraft) -> NewTicket {
    NewTicket {
        title: Some(draft.title.clone()),
        done_when: draft.done_when.clone(),
        links: draft.links.clone(),
        ..NewTicket::from_you(&draft.brief)
    }
}

/// TICKET-012: a ticket that couldn't go on its rail by itself, Claude's
/// draft or the user's sentence, up in the ticket card with why not; or
/// TICKET-035's, made on the board with no rail, its fields empty.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DraftCard {
    /// Which draft this is, so a new one gets fields of its own.
    pub key: u64,
    /// TICKET-067: the chip it came from (a `Drafting`'s key), which
    /// `Add ticket` turns into the ticket and `Cancel` drops.
    pub chip: Option<u64>,
    /// Its rail; empty for one made on the board.
    pub rail: String,
    /// The rail's name when it was drafted, for the card's title.
    pub rail_name: String,
    /// TICKET-035: where one made on the board goes, its chip's top-left.
    pub at: Option<Point>,
    pub title: String,
    pub brief: String,
    pub done_when: Vec<String>,
    pub links: Vec<String>,
    /// Why it isn't on the rail, under the fields; none for one made on
    /// the board.
    pub error: Option<String>,
}

impl DraftCard {
    /// TICKET-012: Claude's title, brief, checks and links when the rail
    /// wouldn't take its draft; or, when the draft failed, the sentence as
    /// the title (its first line, cut to 80) and the brief.
    pub fn of(key: u64, rail: &BoardRail, sentence: &str, draft: Option<TicketDraft>, error: String) -> Self {
        let (title, brief, done_when, links) = match draft {
            Some(d) => (d.title, d.brief, d.done_when, d.links),
            None => (
                nodus_board::rails::first_line(sentence),
                sentence.to_owned(),
                Vec::new(),
                Vec::new(),
            ),
        };
        Self {
            key,
            chip: None,
            rail: rail.id.clone(),
            rail_name: rail.name.clone(),
            at: None,
            title,
            brief,
            done_when,
            links,
            error: Some(error),
        }
    }

    /// TICKET-035: a ticket to make on the board with no rail, its chip
    /// centred on `p`, the board menu's spot.
    pub fn loose(key: u64, p: Point) -> Self {
        Self {
            key,
            chip: None,
            rail: String::new(),
            rail_name: String::new(),
            at: Some(Point {
                x: js::round(p.x - loose::CHIP_W / 2.0),
                y: js::round(p.y - loose::CHIP_H / 2.0),
            }),
            title: String::new(),
            brief: String::new(),
            done_when: Vec::new(),
            links: Vec::new(),
            error: None,
        }
    }

    /// TICKET-012, TICKET-035: the card's title.
    pub fn heading(&self) -> String {
        if self.at.is_some() {
            "New ticket".to_owned()
        } else {
            format!("New ticket on “{}”", self.rail_name)
        }
    }
}

/// TICKET-015: a Claude card let go over a rail, asking for its next step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TakeSession {
    pub rail: String,
    pub session: String,
    /// The popover's title.
    pub heading: String,
    /// It has queued messages, so the field may be left empty.
    pub queued: bool,
    /// Where it was let go, in board units: the card's middle.
    pub at: Point,
    /// Where its drag started, to go back to.
    pub back: Point,
    pub error: Option<String>,
    /// `Put on rail` is on its way to the core.
    pub busy: bool,
}

/// TICKET-015: the popover's title.
pub fn take_heading(card: &str, rail: &str) -> String {
    format!("Put “{card}” on “{rail}”")
}

/// TICKET-015: the step field's placeholder.
pub fn step_placeholder(queued: bool) -> &'static str {
    if queued {
        "Its next step. Leave it empty to use its queued message."
    } else {
        "Its next step"
    }
}

/// TICKET-020: the ticket the pointer rests on, and its card.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hover {
    pub ticket: String,
    pub over_chip: bool,
    pub over_card: bool,
    /// RAIL-203: the 300 ms are up: a working chip's peek shows.
    pub peek: bool,
    /// The 500 ms are up: the card shows.
    pub shown: bool,
}

/// RAIL-203: a peek as last drawn, in window points, for the driver.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PeekDrawn {
    pub ticket: String,
    pub lines: Vec<String>,
    pub waiting: bool,
    pub at: (f32, f32, f32, f32),
}

/// What the canvas keeps for its rails.
#[derive(Default)]
pub(crate) struct RailsUi {
    /// RAIL-206: the width each rail's stations wanted when it was last
    /// drawn here, so a rail narrower than them widens the first time it's
    /// drawn and when it gets Checking, and a resize isn't undone.
    pub fitted: std::collections::HashMap<String, f64>,
    pub rename: Option<RenameField>,
    /// TICKET-010: the add bar, one at a time.
    pub add: Option<AddBar>,
    /// TICKET-010, ASK-028: what was typed in each rail's add bar, kept
    /// for the next time it opens there.
    pub kept: std::collections::HashMap<String, String>,
    /// TICKET-010: the rail whose pill shows for the pointer, and each
    /// pill's box as last drawn, in canvas px (x, y, w, h).
    pub pill: Option<PillHover>,
    pub pill_boxes: Vec<(String, super::overlays::add_bar::CanvasBox)>,
    pill_timer: Option<Task<()>>,
    pub hover: Option<Hover>,
    hover_timer: Option<Task<()>>,
    /// RAIL-199: how lit each chip and bead is, as the pointer rests on a
    /// ticket or a chip is lifted.
    pub lights: super::moments::Lights,
    /// RAIL-207: the rails whose last drawing asked for the next frame, as
    /// something on them moved (for the driver).
    pub asks_frames: std::collections::HashSet<String>,
    /// RAIL-207: working chips' live steps fading in as they change.
    pub steps: super::moments::StepFades,
    /// RAIL-200…RAIL-202: what each working chip showed when last drawn,
    /// by its ticket (for the driver).
    pub live: std::collections::HashMap<String, super::cards::ticket::Live>,
    /// RAIL-203: the peek as last drawn (for the driver).
    pub peek: Option<PeekDrawn>,
    /// RAIL-034: the rail a dragged note would land on.
    pub hot: Option<String>,
    /// RAIL-031: `What it does…` up for this rail.
    pub job: Option<String>,
    /// TICKET-023: the ticket card up for this ticket.
    pub edit: Option<String>,
    /// TICKET-010, TICKET-066: the sentences Claude is preparing tickets
    /// from, any number at once and on any rails, oldest first, and how many
    /// there have been. These chips are this app's: they aren't saved or
    /// sent to a server board's other members.
    pub drafting: Vec<Drafting>,
    draftings: u64,
    /// TICKET-012, TICKET-067: a ticket that couldn't go on its rail, up in
    /// the ticket card, and how many there have been.
    pub draft: Option<DraftCard>,
    drafts: u64,
    /// TICKET-015: a session card let go over a rail, asking for its step.
    pub take: Option<TakeSession>,
    /// RAIL-084: `Retry with a note…` up for this ticket.
    pub retry_note: Option<String>,
    /// RAIL-048: a chip ringed after its place was clicked, and since when.
    pub ring: Option<(String, Instant)>,
    ring_timer: Option<Task<()>>,
    /// TICKET-010: the rail whose add bar opens when next drawn.
    pub pending_add: Option<String>,
    /// TICKET-027, TICKET-028: a chip gliding into its place once let go.
    pub settle: Option<super::ticket_drag::Settle>,
    /// TICKET-028: the hint under a working ticket that was dragged.
    pub held_hint: Option<super::ticket_drag::HeldHint>,
    pub hint_timer: Option<Task<()>>,
    /// TICKET-036: loose tickets whose ▶ is on its way to the core.
    pub starting: std::collections::HashSet<String>,
    /// VIEW-169, VIEW-170: a ticket a page handed over, followed by the
    /// OS's pointer.
    pub page_drag: Option<super::ticket_drag::PageDrag>,
    /// VIEW-168: how far each view's tray has scrolled sideways, in board
    /// units.
    pub tray_scroll: std::collections::HashMap<String, f64>,
    /// VIEW-174: the view that takes tickets a lifted chip would go into.
    pub hot_view: Option<String>,
    /// VIEW-174: where its page should hear the chip's centre is, and what
    /// it heard last: `(view, ticket, x, y)`.
    pub over: Option<super::ticket_drag::Over>,
    pub over_sent: Option<(String, String, f64, f64)>,
    /// TICKET-060: a chip fading out where it was let go into a view whose
    /// page draws its tickets.
    pub fade: Option<super::ticket_drag::Fade>,
    /// RAIL-174…RAIL-178: the empty lanes that ask what their rail does.
    pub lanes: super::rail_lane::Lanes,
    /// Each lane's field and guesses as last drawn, for the driver.
    pub lane_boxes: Vec<super::rail_lane::LaneBox>,
    /// RAIL-190…RAIL-192: the arrow out of a rail and its menu.
    pub grow: super::rail_grow::Growing,
    /// RAIL-187…RAIL-189: the sentences set-up rails explain themselves in.
    pub sentence: super::rail_sentence::Sentences,
    /// 28 CHECK-101…CHECK-107: the pace buttons the checks menu opens
    /// under, the checks menu and Claude's work on rails' checks.
    pub checks: super::rail_checks::ChecksUi,
}

impl RailsUi {
    /// One of the rails' dialogs is up: the board's keys wait.
    pub fn dialog_open(&self) -> bool {
        self.job.is_some()
            || self.edit.is_some()
            || self.retry_note.is_some()
            || self.draft.is_some()
            || self.take.is_some()
    }

    /// TICKET-010: how many of a rail's tickets Claude is preparing now:
    /// its add bar's ✦ twinkles while there are any.
    pub fn preparing_on(&self, rail: &str) -> usize {
        self.drafting
            .iter()
            .filter(|d| d.rail == rail && d.state == Prep::Preparing)
            .count()
    }

    /// TICKET-066, TICKET-067: the chips a rail shows, oldest first: those
    /// being prepared, those Claude couldn't prepare, and those that landed
    /// as tickets the board doesn't have yet (`on_board`).
    pub fn chips_on<'a>(
        &'a self,
        rail: &'a str,
        on_board: &'a dyn Fn(&str) -> bool,
    ) -> impl Iterator<Item = &'a Drafting> {
        self.drafting
            .iter()
            .filter(move |d| d.rail == rail && !matches!(&d.state, Prep::Landed(id) if on_board(id)))
    }

    /// TICKET-066: chips whose ticket the board has now go, the ticket in
    /// their place, and so do those of rails that are gone.
    pub fn settle_chips(&mut self, on_board: &dyn Fn(&str) -> bool, rail_here: &dyn Fn(&str) -> bool) {
        self.drafting
            .retain(|d| rail_here(&d.rail) && !matches!(&d.state, Prep::Landed(id) if on_board(id)));
    }

    /// TICKET-067: the ticket card's draft closes; a chip it came from stays.
    pub fn close_draft(&mut self) {
        self.draft = None;
    }

    /// How far through its ring a ticket's chip is (RAIL-048).
    pub fn ring(&self, ticket: &str, now: Instant) -> Option<f32> {
        let (id, at) = self.ring.as_ref()?;
        let ms = now.saturating_duration_since(*at).as_secs_f64() * 1000.0;
        (id == ticket && ms < RING_MS).then_some((ms / RING_MS) as f32)
    }
}

/// A rail's box with its bottom-right corner moved by (`dx`, `dy`) board
/// units, never under 200×240 (RAIL-028).
pub fn resized(rect: Rect, dx: f64, dy: f64) -> Rect {
    Rect {
        w: (rect.w + dx).max(stations::MIN_W),
        h: (rect.h + dy).max(BoardRail::MIN_H),
        ..rect
    }
}

/// RAIL-032: what `Delete rail…` asks.
pub fn delete_question(name: &str, tickets: usize) -> (String, String) {
    let message = match tickets {
        0 => "It has no tickets.".to_owned(),
        1 => "Its 1 ticket goes with it. Sessions still working on them stop and go to the archive.".to_owned(),
        n => format!("Its {n} tickets go with it. Sessions still working on them stop and go to the archive."),
    };
    (format!("Delete “{name}”?"), message)
}

/// 29 USAGE-127: the kind of rail setting a change from its menus is: a
/// pace, who works its tickets (`mode`), a brain given or taken away
/// (`brain`, as `set_rail_mode` sets a rail's mode), a pause, or its
/// checks; none for a name, a job, a spot or a size.
pub fn setting_kind(patch: &RailPatch) -> Option<Kind> {
    if patch.pace.is_some() {
        Some(Kind::Pace)
    } else if patch.processor.is_some() {
        Some(Kind::Mode)
    } else if patch.mode.is_some() {
        Some(Kind::Brain)
    } else if patch.paused.is_some() {
        Some(Kind::Pause)
    } else if patch.checks.is_some() {
        Some(Kind::Checks)
    } else {
        None
    }
}

/// 29 USAGE-126: an arrow between rails, counted as the transfer it has.
pub fn transfer_kind(transfer: Transfer) -> Kind {
    match transfer {
        Transfer::Move => Kind::Move,
        Transfer::Copy => Kind::Copy,
    }
}

/// RAIL-032: what ⌫ asks for the rails selected, each a name and its
/// tickets: one rail as `Delete rail…` does, several once for them all.
pub fn delete_rails_question(rails: &[(String, usize)]) -> Option<(String, String)> {
    match rails {
        [] => None,
        [(name, tickets)] => Some(delete_question(name, *tickets)),
        _ => {
            let message = match rails.iter().map(|(_, n)| n).sum::<usize>() {
                0 => "They have no tickets.".to_owned(),
                1 => "Their 1 ticket goes with them. Sessions still working on them stop and go to the archive."
                    .to_owned(),
                n => format!(
                    "Their {n} tickets go with them. Sessions still working on them stop and go to the archive."
                ),
            };
            Some((format!("Delete {} rails?", rails.len()), message))
        }
    }
}

/// RAIL-023: what the pace button says.
pub fn pace_label(rail: &BoardRail) -> String {
    match rail.processor {
        RailProcessor::Session => "one session".to_owned(),
        RailProcessor::None => "passes tickets on".to_owned(),
        RailProcessor::Fresh => format!("{} at a time", rail.pace),
    }
}

/// RAIL-023: the paces the menu offers.
pub const PACES: [u32; 6] = [1, 2, 3, 4, 6, 8];

/// RAIL-023: what may work a rail's tickets, as its menu says it.
pub const PROCESSORS: [(RailProcessor, &str); 3] = [
    (RailProcessor::Fresh, "A fresh session for each ticket"),
    (RailProcessor::Session, "One session takes them in turn"),
    (RailProcessor::None, "No session: passes them on"),
];

/// TICKET-023: a ticket card's checks, one a line.
pub fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| js::trim(l).to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// TICKET-023: a ticket card's links, comma-separated.
pub fn links_of(text: &str) -> Vec<String> {
    text.split(',')
        .map(|l| js::trim(l).to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// What a menu row does to the canvas, one step ⌘Z takes back (BOARD-191).
fn item(
    me: &WeakEntity<BoardCanvas>,
    label: impl Into<SharedString>,
    icon: Icon,
    run: impl Fn(&mut BoardCanvas, &mut Context<'_, BoardCanvas>) + 'static,
) -> MenuItem {
    let me = me.clone();
    MenuItem::item(label, icon, move |_, cx| {
        if let Some(canvas) = me.upgrade() {
            canvas.update(cx, |c, cx| c.recorded(cx, |c, cx| run(c, cx)));
        }
    })
}

/// A row with no icon, ticked when it's the current one (RAIL-023).
fn choice(
    me: &WeakEntity<BoardCanvas>,
    label: String,
    current: bool,
    run: impl Fn(&mut BoardCanvas, &mut Context<'_, BoardCanvas>) + 'static,
) -> MenuItem {
    let me = me.clone();
    MenuItem::Item {
        label: label.into(),
        icon: None,
        hint: current.then(|| "✓".into()),
        danger: false,
        disabled: false,
        on_select: Rc::new(move |_, cx| {
            if let Some(canvas) = me.upgrade() {
                canvas.update(cx, |c, cx| run(c, cx));
            }
        }),
    }
}

fn disabled(mut item: MenuItem, off: bool) -> MenuItem {
    if let MenuItem::Item { disabled, .. } = &mut item {
        *disabled = off;
    }
    item
}

impl BoardCanvas {
    // ---- what's on the board --------------------------------------------------------

    pub(crate) fn rail(&self, id: &str) -> Option<&BoardRail> {
        self.board.as_ref()?.rails.iter().find(|r| r.id == id)
    }

    pub(crate) fn ticket(&self, id: &str) -> Option<&BoardTicket> {
        self.board.as_ref()?.tickets.iter().find(|t| t.id == id)
    }

    /// The rail whose drawn box holds a board point, top first: not one of
    /// the things dragged, so what moves along with a rail never drops on it.
    pub(crate) fn rail_at(&self, p: Point, dragged: &[(String, Point)]) -> Option<String> {
        // RAIL-161, SRV-222: none takes what's dropped where rails can't change.
        if self.rails_locked() {
            return None;
        }
        super::scene::paint_order(&self.nodes)
            .into_iter()
            .rev()
            .map(|i| &self.nodes[i])
            .filter(|n| matches!(n.kind, NodeKind::Rail { .. }) && !dragged.iter().any(|(id, _)| id == &n.id))
            .find(|n| super::layout::contains_point(n.rect(), p))
            .map(|n| n.id.clone())
    }

    /// What a rail shows besides its tickets, which its stations make room
    /// for: the chips of tickets Claude is preparing for it (TICKET-066),
    /// and an exception's line under its status bar the board doesn't keep
    /// (RAIL-025): Claude's look while it works on the rail's checks (28
    /// CHECK-107), or the ask to allow them (CHECK-143).
    pub(crate) fn rail_extras(&self, board: &BoardSnapshot, rail: &BoardRail) -> Extras {
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        Extras {
            preparing: self.rails.chips_on(&rail.id, &on_board).count(),
            note: self.checks_work_words(board, &rail.id).is_some()
                || (!self.checks_off && super::rail_checks::asks_to_allow(rail)),
        }
    }

    /// A rail's stations as drawn (RAIL-197): at the width its node has now
    /// (live while it's resized, RAIL-028), with room for its extras.
    pub(crate) fn rail_layout(&self, board: &BoardSnapshot, rail: &BoardRail, w: f64) -> stations::Layout {
        let tickets = Tickets::new(&board.tickets);
        let extras = self.rail_extras(board, rail);
        if (rail.w - w).abs() < f64::EPSILON {
            stations::layout_with(rail, &tickets, extras)
        } else {
            stations::layout_with(&BoardRail { w, ..rail.clone() }, &tickets, extras)
        }
    }

    /// A ticket's chip on the board: its rail's node and its chip there, or
    /// its solid bead once it's done (RAIL-204), its own node while it's
    /// loose (TICKET-030), or its chip in its view's tray (VIEW-168).
    pub(crate) fn ticket_box(&self, ticket_id: &str) -> Option<Rect> {
        let board = self.board.as_ref()?;
        let ticket = board.tickets.iter().find(|t| t.id == ticket_id)?;
        if ticket.is_loose() {
            return self.node(ticket_id).map(FlowNode::rect);
        }
        if let Some(view) = ticket.held_by() {
            return self.tray_chip(view, ticket_id);
        }
        let rail = board.rails.iter().find(|r| r.id == ticket.rail)?;
        let node = self.node(&rail.id)?;
        let at = self.rail_layout(board, rail, node.size.w).ticket_rect(ticket_id)?;
        Some(Rect {
            x: node.position.x + at.x,
            y: node.position.y + at.y,
            ..at
        })
    }

    /// RAIL-024: where a rail's links meet its box, from its top-left, with
    /// their colours.
    pub(crate) fn rail_link_ends(
        &self,
        links: &[nodus_domain::BoardLink],
        rail: &str,
    ) -> Vec<(Point, nodus_domain::InkColor)> {
        let Some(origin) = self.node(rail).map(|n| n.position) else {
            return Vec::new();
        };
        links
            .iter()
            .filter_map(|link| {
                let from = link.from.node.as_deref() == Some(rail);
                let to = link.to.node.as_deref() == Some(rail);
                if !from && !to {
                    return None;
                }
                let line = self.link_line(link)?;
                let p = if from { line.first() } else { line.last() }?;
                Some((
                    Point {
                        x: p.x - origin.x,
                        y: p.y - origin.y,
                    },
                    link.color,
                ))
            })
            .collect()
    }

    /// RAIL-024: whether a board point is on a rail's port, which draws a
    /// link of its own when pressed.
    pub(crate) fn rail_port_at(&self, p: Point) -> bool {
        if self.rails_locked() {
            return false;
        }
        let Some(board) = self.board.as_ref() else { return false };
        let reach = 5.0 + 3.0 / self.viewport.zoom.max(0.01);
        self.nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Rail { .. }) && !n.hidden)
            .any(|n| {
                let ends: Vec<(Point, gpui::Rgba)> = self
                    .rail_link_ends(&board.links, &n.id)
                    .into_iter()
                    .map(|(at, _)| (at, gpui::Rgba::default()))
                    .collect();
                super::cards::rail::ports(n.size.w, n.size.h, &ends)
                    .iter()
                    .any(|port| (n.position.x + port.at.x - p.x).hypot(n.position.y + port.at.y - p.y) <= reach)
            })
    }

    // ---- calling the core ------------------------------------------------------------

    /// Runs a rail command on the core; a failure is the board's toast
    /// (ACT-083), a success goes to `then`.
    pub(super) fn rails_do<T, F>(
        &mut self,
        cx: &mut Context<'_, Self>,
        call: impl FnOnce(Nodus, String) -> F,
        then: impl FnOnce(&mut Self, T, &mut Context<'_, Self>) + 'static,
    ) where
        T: Send + 'static,
        F: Future<Output = CommandResult<T>> + Send + 'static,
    {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let fut = call(nodus, self.project_id.clone());
        cx.spawn(async move |this, cx| {
            let result = crate::board::on_core(&rt, fut).await;
            let _ = this.update(cx, |c, cx| match result {
                Ok(value) => then(c, value, cx),
                Err(err) => c.show_toast(err.ipc_message(), cx),
            });
        })
        .detach();
    }

    /// A rail changed here at once, before the core has it: in what the
    /// board draws, and in the store's board it follows.
    pub(super) fn patch_rail_here(&mut self, id: &str, f: impl Fn(&mut BoardRail), cx: &mut Context<'_, Self>) {
        for board in [self.board.as_mut(), self.source.as_mut()].into_iter().flatten() {
            if let Some(rail) = board.rails.iter_mut().find(|r| r.id == id) {
                f(rail);
            }
        }
        self.rebuild(cx);
        self.state.update(cx, |s, cx| {
            if let Some(rail) = s.board.as_mut().and_then(|b| b.rails.iter_mut().find(|r| r.id == id)) {
                f(rail);
                cx.notify();
            }
        });
    }

    /// RAIL-206: a rail narrower than its stations widens to fit them the
    /// first time it's drawn here, and when it gets Checking, while the
    /// room to its right is clear of the board's things, frames, other
    /// rails and the dock; it's saved so (`rails:change` with `w`).
    /// Otherwise it stacks them (RAIL-205). A rail being resized, or one
    /// whose width the user set since it was last fitted, is left as it is;
    /// a read-only board's rails don't widen.
    pub(crate) fn fit_rails(&mut self, board: &BoardSnapshot, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        let tickets = Tickets::new(&board.tickets);
        let dock = Some(nodus_board::geometry::dock_rect(board.archive));
        let mut widen: Vec<(String, f64)> = Vec::new();
        for rail in &board.rails {
            let ideal = stations::ideal_width(rail, &tickets);
            if self.rails.fitted.insert(rail.id.clone(), ideal) == Some(ideal) || self.held.contains_key(&rail.id) {
                continue;
            }
            let around: Vec<Rect> = self
                .nodes
                .iter()
                .filter(|n| n.id != rail.id && !n.hidden && !matches!(n.kind, NodeKind::Archive { .. } | NodeKind::Pad))
                .map(FlowNode::rect)
                .collect();
            if let Some(w) = stations::widen_to(rail, &tickets, &around, dock) {
                widen.push((rail.id.clone(), js::round(w)));
            }
        }
        for (id, w) in widen {
            let patch = RailPatch {
                w: Some(w),
                ..RailPatch::default()
            };
            self.change_rail(&id, patch, cx);
        }
    }

    /// `rails:change`, shown at once.
    pub(crate) fn change_rail(&mut self, id: &str, patch: RailPatch, cx: &mut Context<'_, Self>) {
        let here = patch.clone();
        self.patch_rail_here(
            id,
            move |r| {
                if let Some(name) = &here.name {
                    let name = js::trim(name);
                    r.name = if name.is_empty() {
                        BoardRail::NAME.to_owned()
                    } else {
                        name.to_owned()
                    };
                }
                if let Some(x) = here.x {
                    r.x = x;
                }
                if let Some(y) = here.y {
                    r.y = y;
                }
                if let Some(w) = here.w {
                    r.w = w;
                }
                if let Some(h) = here.h {
                    r.h = h;
                }
                if let Some(pace) = here.pace {
                    r.pace = pace as u32;
                }
                if let Some(job) = &here.job {
                    let job = Some(js::trim(job).to_owned()).filter(|j| !j.is_empty());
                    // RAIL-172: a new job takes `does` away, unless it's said.
                    if job != r.job && here.does.is_none() {
                        r.does = None;
                    }
                    r.job = job;
                }
                if let Some(does) = &here.does {
                    r.does = Some(js::trim(does).to_owned()).filter(|d| !d.is_empty());
                }
                if let Some(processor) = here.processor {
                    r.processor = processor;
                }
                // RAIL-120: `✦ brain` at 50% while its brain starts.
                // RAIL-129: made simple, its brain goes.
                match here.mode {
                    Some(RailMode::Brain) if r.mode != RailMode::Brain => {
                        r.mode = RailMode::Brain;
                        r.brain_id = None;
                    }
                    Some(RailMode::Simple) => {
                        r.mode = RailMode::Simple;
                        r.brain_id = None;
                    }
                    _ => {}
                }
                // 28 CHECK-103: its checks as they're sent, kept by `rails:change`.
                if let Some(checks) = &here.checks {
                    r.checks.clone_from(checks);
                }
                // RAIL-093, RAIL-094: `Go on` lifts any pause; `Pause` is the user's.
                match here.paused {
                    Some(true) if r.paused.is_none() => {
                        r.paused = Some(nodus_domain::RailPause {
                            why: PauseWhy::You,
                            until: None,
                        });
                    }
                    Some(false) => r.paused = None,
                    _ => {}
                }
            },
            cx,
        );
        let id = id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().change(&p, &id, &patch).await },
            |_, _, _| {},
        );
    }

    // ---- making a rail (RAIL-010…RAIL-013) --------------------------------------------

    /// RAIL-012: a new rail, its top-left at `at` (the board menu's spot) or
    /// its middle in the middle of the view; the board pans to it and its
    /// lane's field `What does it do?` takes the keyboard (RAIL-175).
    /// Counted once it's made, `via` its caller (29 USAGE-120).
    pub(crate) fn new_rail(&mut self, at: Option<Point>, via: Via, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        let middle = at.is_none().then(|| {
            let corner = self.viewport_centre(Size { w: 0.0, h: 0.0 });
            Point {
                x: corner.x,
                y: corner.y,
            }
        });
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().create(&p, at, middle).await },
            move |c, rail, cx| {
                c.ensure_visible(Point { x: rail.x, y: rail.y }, Size { w: rail.w, h: rail.h }, cx);
                c.rail_made(&rail, cx);
                c.used(Feature::RailNew, via, None, cx);
            },
        );
    }

    /// RAIL-013: the field over a rail's header, made when its writing starts.
    pub(crate) fn rail_name_field(
        &mut self,
        rail: &BoardRail,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Entity<InputState> {
        if let Some(field) = &self.rails.rename
            && field.rail == rail.id
        {
            return field.input.clone();
        }
        let input = crate::components::text_field::new_input(&rail.name, "Rail name", false, window, cx);
        let (id, before) = (rail.id.clone(), rail.name.clone());
        let done = Rc::new(std::cell::Cell::new(false));
        // Return or leaving keeps it; an empty name is `Rail`.
        let sub = cx.subscribe_in(&input, window, move |c, field, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) && !done.replace(true) {
                let value = field.read(cx).value().to_string();
                let name = js::trim(&value).to_owned();
                c.rails.rename = None;
                c.set_renaming(None, cx);
                if name != before {
                    let patch = RailPatch {
                        name: Some(name),
                        ..RailPatch::default()
                    };
                    // BOARD-191: a step ⌘Z takes back.
                    c.recorded(cx, |c, cx| c.change_rail(&id, patch, cx));
                }
            }
        });
        crate::components::text_field::focus_all(&input, window, cx);
        self.rails.rename = Some(RenameField {
            rail: rail.id.clone(),
            input: input.clone(),
            _sub: sub,
        });
        input
    }

    /// Esc in the name's field leaves it as it was.
    pub(crate) fn cancel_rail_rename(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.rails.rename.take().is_some() {
            self.set_renaming(None, cx);
            window.focus(&self.focus, cx);
        }
    }

    // ---- moving and resizing (RAIL-027, RAIL-028) --------------------------------------

    /// RAIL-027: rails dragged to new spots, saved rounded.
    pub(crate) fn move_rails(&mut self, moved: &[(String, Point)], cx: &mut Context<'_, Self>) {
        for (id, p) in moved {
            self.change_rail(
                id,
                RailPatch {
                    x: Some(js::round(p.x)),
                    y: Some(js::round(p.y)),
                    ..RailPatch::default()
                },
                cx,
            );
        }
    }

    /// RAIL-028: the corner pressed.
    pub(crate) fn start_rail_resize(
        &mut self,
        id: &str,
        at: GPoint<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.rails_locked() {
            return;
        }
        let Some(rect) = self.node(id).map(FlowNode::rect) else {
            return;
        };
        window.focus(&self.focus, cx);
        self.close_menu(cx);
        self.pointer = Some(at);
        self.gesture = Gesture::RailResize {
            id: id.to_owned(),
            start: at,
            rect,
        };
        cx.notify();
    }

    fn rail_resized(&self, start: GPoint<Pixels>, rect: Rect, at: GPoint<Pixels>) -> Rect {
        let zoom = self.viewport.zoom.max(0.01);
        let dx = f64::from(f32::from(at.x - start.x)) / zoom;
        let dy = f64::from(f32::from(at.y - start.y)) / zoom;
        resized(rect, dx, dy)
    }

    /// It follows the pointer with no glide, its stations reflowing.
    pub(crate) fn rail_resize_move(
        &mut self,
        id: &str,
        start: GPoint<Pixels>,
        rect: Rect,
        at: GPoint<Pixels>,
        cx: &mut Context<'_, Self>,
    ) {
        let next = self.rail_resized(start, rect, at);
        if self.held.get(id) != Some(&next) {
            self.held.insert(id.to_owned(), next);
            self.rebuild(cx);
        }
    }

    /// Let go: saved rounded, its frame growing round it (FRAME-016).
    pub(crate) fn end_rail_resize(
        &mut self,
        id: &str,
        start: GPoint<Pixels>,
        rect: Rect,
        at: GPoint<Pixels>,
        cx: &mut Context<'_, Self>,
    ) {
        let r = self.rail_resized(start, rect, at);
        let (w, h) = (js::round(r.w), js::round(r.h));
        if (w, h) != (js::round(rect.w), js::round(rect.h)) {
            self.change_rail(
                id,
                RailPatch {
                    w: Some(w),
                    h: Some(h),
                    ..RailPatch::default()
                },
                cx,
            );
        }
        self.held.remove(id);
        self.rebuild(cx);
        if let Some(r) = self.node(id).map(FlowNode::rect) {
            self.grow_frames_round(&[(id.to_owned(), rect, r)], cx);
        }
    }

    // ---- menus (RAIL-023, RAIL-030) --------------------------------------------------

    /// RAIL-030: a rail's menu.
    pub(crate) fn rail_menu(&self, rail: &BoardRail, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        if self.rails_locked() {
            return Vec::new();
        }
        let id = rail.id.clone();
        let finished = self
            .board
            .as_ref()
            .map_or(0, |b| outputs::footer_counts(rail, &Tickets::new(&b.tickets)).finished);
        let mut items = Vec::new();
        {
            let id = id.clone();
            items.push(item(me, "Add ticket", Icon::Plus, move |c, cx| {
                c.open_add_bar(&id, cx);
            }));
        }
        {
            let id = id.clone();
            items.push(item(me, "Rename", Icon::Pencil, move |c, cx| {
                c.rails.rename = None;
                c.set_renaming(Some(id.clone()), cx);
            }));
        }
        {
            let id = id.clone();
            items.push(item(me, "What it does…", Icon::PencilLine, move |c, cx| {
                c.rails.job = Some(id.clone());
                cx.notify();
            }));
        }
        // 28 CHECK-106: `Add checks`, while it has none and a session works
        // its tickets; off while Claude works on them.
        if !self.checks_off && rail.processor != RailProcessor::None && !super::rail_checks::shows_checks(rail) {
            let id = id.clone();
            let busy = self.rails.checks.work.contains_key(&rail.id);
            items.push(disabled(
                item(me, super::rail_checks::ADD_CHECKS, Icon::ListChecks, move |c, cx| {
                    c.add_checks(&id, cx);
                }),
                busy,
            ));
        }
        items.push(MenuItem::Separator);
        items.extend(Self::brain_items(rail, me));
        // RAIL-030, RAIL-093, RAIL-094: `Pause`; `Go on` from the user's
        // pause, `Go on now` from the usage limit's.
        let (label, icon, paused) = match rail.paused.as_ref().map(|p| p.why) {
            None => ("Pause", Icon::Ban, true),
            Some(PauseWhy::You) => ("Go on", Icon::Play, false),
            Some(PauseWhy::Limit) => ("Go on now", Icon::Play, false),
        };
        {
            let id = id.clone();
            items.push(item(me, label, icon, move |c, cx| c.pause_rail(&id, paused, cx)));
        }
        {
            let id = id.clone();
            items.push(disabled(
                item(me, "Clear finished", Icon::Check, move |c, cx| c.clear_rail(&id, cx)),
                finished == 0,
            ));
        }
        items.push(MenuItem::Separator);
        items.push(item(me, "Delete rail…", Icon::Trash2, move |c, cx| c.delete_rail(&id, cx)).danger());
        items
    }

    /// RAIL-030, RAIL-120, RAIL-127, RAIL-129: a rail's brain rows, in its
    /// menu and from the order in its sentence (RAIL-189): `Give it a
    /// brain` on a simple rail; `Open its brain`, off while its brain
    /// starts, and `Make it simple` on one with a brain.
    pub(crate) fn brain_items(rail: &BoardRail, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let id = rail.id.clone();
        match rail.mode {
            RailMode::Simple => vec![item(me, "Give it a brain", Icon::Sparkles, move |c, cx| {
                c.set_rail_mode(&id, RailMode::Brain, cx);
            })],
            RailMode::Brain => {
                let open = {
                    let id = id.clone();
                    disabled(
                        item(me, "Open its brain", Icon::Bot, move |c, cx| c.open_rail_brain(&id, cx)),
                        rail.brain_id.is_none(),
                    )
                };
                let simple = MenuItem::Item {
                    label: "Make it simple".into(),
                    icon: None,
                    hint: None,
                    danger: false,
                    disabled: false,
                    on_select: {
                        let me = me.clone();
                        Rc::new(move |_, cx| {
                            if let Some(canvas) = me.upgrade() {
                                canvas.update(cx, |c, cx| c.set_rail_mode(&id, RailMode::Simple, cx));
                            }
                        })
                    },
                };
                vec![open, simple]
            }
        }
    }

    /// RAIL-023: the pace button's menu, at a window point.
    pub(crate) fn open_pace_menu(&mut self, id: &str, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        let me = cx.entity().downgrade();
        let items = self.pace_items(id, &me);
        if !items.is_empty() {
            self.open_menu(at, items, cx);
        }
    }

    /// RAIL-023: the paces, ticked, then who works its tickets, then
    /// `Checks…`: the pace button's menu, and who works them and the pace
    /// in its sentence (RAIL-189). A pace or a worker is a step for ⌘Z
    /// (RAIL-186).
    pub(crate) fn pace_items(&self, id: &str, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let Some(rail) = self.rail(id) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if rail.processor == RailProcessor::Fresh {
            for pace in PACES {
                let id = id.to_owned();
                items.push(choice(
                    me,
                    format!("{pace} at a time"),
                    rail.pace == pace,
                    move |c, cx| {
                        let patch = RailPatch {
                            pace: Some(f64::from(pace)),
                            ..RailPatch::default()
                        };
                        c.setting_used(&patch, cx);
                        c.rail_step(&id, cx, |c, cx| c.change_rail(&id, patch, cx));
                    },
                ));
            }
        }
        // RAIL-023: what works its tickets.
        if !items.is_empty() {
            items.push(MenuItem::Separator);
        }
        for (processor, label) in PROCESSORS {
            let id = id.to_owned();
            items.push(choice(
                me,
                label.to_owned(),
                rail.processor == processor,
                move |c, cx| {
                    let patch = RailPatch {
                        processor: Some(processor),
                        ..RailPatch::default()
                    };
                    c.setting_used(&patch, cx);
                    c.rail_step(&id, cx, |c, cx| c.change_rail(&id, patch, cx));
                },
            ));
        }
        // RAIL-023: while a session works its tickets, `Checks…` opens the
        // checks menu under the pace button (28 CHECK-101), also on a rail
        // with none, so it can get some.
        if rail.processor != RailProcessor::None && !self.checks_locked() {
            let id = id.to_owned();
            items.push(MenuItem::Separator);
            items.push(choice(me, "Checks…".to_owned(), false, move |c, cx| {
                c.open_checks_from_pace(&id, cx);
            }));
        }
        items
    }

    /// RAIL-120, RAIL-129: `Give it a brain` and `Make it simple`, a step
    /// for ⌘Z (RAIL-186). Giving it one waits for its brain to start; one
    /// that can't leaves the rail simple and says why (the board comes
    /// back as the core has it).
    fn set_rail_mode(&mut self, id: &str, mode: RailMode, cx: &mut Context<'_, Self>) {
        let patch = RailPatch {
            mode: Some(mode),
            ..RailPatch::default()
        };
        self.setting_used(&patch, cx);
        self.rail_step(id, cx, |c, cx| c.change_rail(id, patch, cx));
    }

    /// 29 USAGE-127: a rail's setting changed from one of its menus.
    pub(crate) fn setting_used(&self, patch: &RailPatch, cx: &gpui::App) {
        if let Some(kind) = setting_kind(patch) {
            self.used(Feature::RailSetting, Via::Menu, Some(kind), cx);
        }
    }

    /// RAIL-127: a rail's brain in the session window, as `Open its brain`
    /// and a click on `✦ brain` open it. Nothing while it starts.
    pub(crate) fn open_rail_brain(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some(brain) = self.rail(id).and_then(|r| r.brain_id.clone()) else {
            return;
        };
        self.rails.hover = None;
        self.state.update(cx, |s, cx| s.open_terminal(&brain, cx));
    }

    /// RAIL-094: `Pause`, `Go on`.
    fn pause_rail(&mut self, id: &str, paused: bool, cx: &mut Context<'_, Self>) {
        let patch = RailPatch {
            paused: Some(paused),
            ..RailPatch::default()
        };
        self.setting_used(&patch, cx);
        self.change_rail(id, patch, cx);
    }

    /// RAIL-033: `Clear finished`.
    fn clear_rail(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let id = id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().clear(&p, &id).await },
            |c, _, cx| c.used(Feature::RailSetting, Via::Menu, Some(Kind::Clear), cx),
        );
    }

    /// RAIL-032: `Delete rail…`, asked first; counted once it's answered yes.
    fn delete_rail(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        self.delete_rails_then(
            &[id.to_owned()],
            |c, cx| c.used(Feature::RailSetting, Via::Menu, Some(Kind::Delete), cx),
            cx,
        );
    }

    /// RAIL-032: deletes these rails, asked first, then does `then`. A
    /// cancel keeps them and skips `then` too, as BOARD-121's notes do, so
    /// one ⌫ asks one question at a time. A read-only board's rails stay.
    pub(crate) fn delete_rails_then(
        &mut self,
        ids: &[String],
        then: impl FnOnce(&mut Self, &mut Context<'_, Self>) + 'static,
        cx: &mut Context<'_, Self>,
    ) {
        let rails: Vec<(String, String, usize)> = match &self.board {
            Some(b) if !b.offline => b
                .rails
                .iter()
                .filter(|r| ids.contains(&r.id))
                .map(|r| {
                    let tickets = b.tickets.iter().filter(|t| t.rail == r.id).count();
                    (r.id.clone(), r.name.clone(), tickets)
                })
                .collect(),
            _ => Vec::new(),
        };
        let asked: Vec<(String, usize)> = rails.iter().map(|(_, name, n)| (name.clone(), *n)).collect();
        let Some((title, message)) = delete_rails_question(&asked) else {
            then(self, cx);
            return;
        };
        let ask = self.confirm(title, message, "Delete", true, cx);
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |c, cx| {
                for (id, ..) in rails {
                    c.rails_do(
                        cx,
                        move |n, p| async move { n.rails().remove(&p, &id).await },
                        |_, _, _| {},
                    );
                }
                then(c, cx);
            });
        })
        .detach();
    }

    // ---- tickets (TICKET-010…TICKET-025) ----------------------------------------------

    /// TICKET-010: the add bar opens under a rail, in its pill's place,
    /// with the keyboard; one on another rail closes, its words kept.
    pub(crate) fn open_add_bar(&mut self, rail: &str, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        self.keep_bar_words(cx);
        self.rails.add = None;
        self.rails.hover = None;
        // Made with the window when next drawn.
        self.rails.pending_add = Some(rail.to_owned());
        cx.notify();
    }

    /// ASK-028: what's typed in the open bar is kept for the next time it
    /// opens on its rail.
    fn keep_bar_words(&mut self, cx: &gpui::App) {
        let Some(bar) = self.rails.add.as_ref() else { return };
        let value = bar.input.read(cx).value().to_string();
        if js::trim(&value).is_empty() {
            self.rails.kept.remove(&bar.rail);
        } else {
            self.rails.kept.insert(bar.rail.clone(), value);
        }
    }

    /// The add bar's field and its rail, made the first frame after it was
    /// asked for; none while no bar is open, or its rail is gone or can't
    /// change.
    pub(crate) fn add_bar_field(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<(String, Entity<InputState>)> {
        let open = self
            .rails
            .add
            .as_ref()
            .map(|b| b.rail.clone())
            .or_else(|| self.rails.pending_add.clone())?;
        if self.rails_locked() || self.rail(&open).is_none() {
            self.rails.add = None;
            self.rails.pending_add = None;
            return None;
        }
        if let Some(bar) = self.rails.add.as_mut() {
            // TICKET-018: what was said goes in at the caret, and the field
            // takes the keyboard for Return to prepare it.
            if let Some(said) = bar.said.take() {
                bar.input.update(cx, |s, cx| {
                    if let Some(words) = typed_in(&s.value(), &said) {
                        s.insert(words, window, cx);
                    }
                    s.focus(window, cx);
                });
            }
            return Some((bar.rail.clone(), bar.input.clone()));
        }
        let rail = self.rails.pending_add.take()?;
        let kept = self.rails.kept.get(&rail).cloned().unwrap_or_default();
        let input =
            crate::components::text_field::new_input(&kept, "What needs doing? One sentence.", false, window, cx);
        let sub = cx.subscribe_in(&input, window, move |c, field, e: &InputEvent, window, cx| match e {
            // TICKET-010: Return, or ⌘Return, prepares it with Claude in the
            // background; the field empties for the next one. Empty, Return
            // does nothing.
            InputEvent::PressEnter { secondary, .. } => {
                if let Some(sentence) = bar_sentence(&field.read(cx).value(), *secondary) {
                    c.prepare_from_bar(&sentence, window, cx);
                }
            }
            // The send button follows what's typed.
            InputEvent::Change => cx.notify(),
            // A press anywhere else closes it, unless its mic is busy
            // (TICKET-018); the board's own presses close it too
            // (`focus_board`). Not when the window just went to the back.
            InputEvent::Blur if window.is_window_active() => c.add_bar_pressed_away(window, cx),
            _ => {}
        });
        // TICKET-018: the mic, which types what was said in at the caret.
        let (nodus, project) = (self.nodus(cx), self.project_id.clone());
        let on_text = said_into(cx.entity().downgrade(), rail.clone());
        let mic = cx.new(|cx| crate::voice::Mic::new(&nodus, project, on_text, window, cx));
        let mic_sub = cx.observe_in(&mic, window, |c, mic, window, cx| {
            let Some(bar) = c.rails.add.as_mut().filter(|b| b.mic == mic) else {
                return;
            };
            let m = mic.read(cx);
            let (now, notice) = (m.phase(), m.state.notice.is_some());
            let was = std::mem::replace(&mut bar.heard, now);
            // Left while it listened: it closes once the mic is done with
            // nothing to type in.
            let away = bar.said.is_none() && !bar.input.read(cx).focus_handle(cx).is_focused(window);
            if away && left_bar_closes(was, now, notice) {
                c.close_add_bar(false, window, cx);
            }
        });
        let focus = input.clone();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                focus.update(cx, |s, cx| s.focus(window, cx));
            });
        });
        self.rails.add = Some(AddBar {
            rail: rail.clone(),
            input: input.clone(),
            mic,
            heard: Phase::Idle,
            said: None,
            _sub: sub,
            _mic_sub: mic_sub,
        });
        Some((rail, input))
    }

    /// TICKET-010: a press anywhere else closes the add bar, its words
    /// kept, unless its mic is busy (TICKET-018).
    pub(crate) fn add_bar_pressed_away(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.rails.add.is_some() && self.add_bar_mic_lets_go(cx) {
            self.close_add_bar(false, window, cx);
        }
    }

    /// TICKET-018: the open bar's mic is idle, its notice down and nothing
    /// it wrote down on the way, so leaving the bar can close it.
    fn add_bar_mic_lets_go(&self, cx: &gpui::App) -> bool {
        self.rails.add.as_ref().is_none_or(|b| {
            let m = b.mic.read(cx);
            b.said.is_none() && left_bar_closes(b.heard, m.phase(), m.state.notice.is_some())
        })
    }

    /// TICKET-018: the add bar's mic, between its field and the send
    /// button: the session mic of a composer (05 VOICE-041…VOICE-045), the
    /// bar's buttons' size.
    pub(crate) fn add_bar_mic(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let bar = self.rails.add.as_ref()?;
        let props = crate::voice::SessionMicProps {
            project_id: self.project_id.clone(),
            variant: crate::voice::MicVariant::Bar,
            scale: 1.0,
            own_field: Some(bar.input.read(cx).focus_handle(cx)),
            on_text: said_into(cx.entity().downgrade(), bar.rail.clone()),
        };
        let id = SharedString::from(format!("rail-mic-{}", bar.rail));
        Some(crate::voice::held_mic(id, &bar.mic, props, window, cx))
    }

    /// Esc (`to_board`, which gives the keyboard back to the board) or a
    /// click elsewhere closes the add bar, its words kept; tickets being
    /// prepared from it go on.
    pub(crate) fn close_add_bar(&mut self, to_board: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.keep_bar_words(cx);
        self.rails.pending_add = None;
        if self.rails.add.take().is_some() {
            if to_board {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    /// TICKET-010: the send button, or Return: the open bar's words go to
    /// Claude to prepare, and the field empties, keeping the keyboard.
    pub(crate) fn submit_add_bar(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(value) = self.rails.add.as_ref().map(|b| b.input.read(cx).value().to_string()) else {
            return;
        };
        if let Some(sentence) = bar_sentence(&value, false) {
            self.prepare_from_bar(&sentence, window, cx);
        }
    }

    fn prepare_from_bar(&mut self, sentence: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(bar) = self.rails.add.as_ref() else { return };
        let (rail, input) = (bar.rail.clone(), bar.input.clone());
        input.update(cx, |f, cx| {
            f.set_value("", window, cx);
            f.focus(window, cx);
        });
        self.rails.kept.remove(&rail);
        self.draft_ticket(&rail, sentence, cx);
    }

    /// TICKET-011, TICKET-012: Claude prepares a ticket from the sentence
    /// in the background and it goes straight on the rail; its chip holds
    /// its place until it's there (TICKET-066), however many are being
    /// prepared. When it can't, the chip says so, for the user to finish it
    /// in the ticket card (TICKET-067).
    fn draft_ticket(&mut self, rail: &str, sentence: &str, cx: &mut Context<'_, Self>) {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail_id, text) = (self.project_id.clone(), rail.to_owned(), sentence.to_owned());
        self.rails.draftings += 1;
        let key = self.rails.draftings;
        let task = cx.spawn(async move |this, cx| {
            let added = crate::board::on_core(&rt, async move {
                let rails = nodus.rails();
                let draft = rails
                    .draft_ticket(&project_id, &rail_id, &text)
                    .await
                    .map_err(|err| (None, err.message().to_owned()))?;
                match rails.add_ticket(&project_id, &rail_id, &drafted_ticket(&draft)).await {
                    Ok(ticket) => Ok(ticket.id),
                    Err(err) => Err((Some(draft), err.message().to_owned())),
                }
            })
            .await;
            let _ = this.update(cx, |c, cx| {
                // Only this one; the bar, and the others, stay as they are.
                let state = match added {
                    Ok(id) => {
                        // 29 USAGE-122: from the add bar, once it's there.
                        c.used(Feature::TicketAdd, Via::Field, None, cx);
                        Prep::Landed(id)
                    }
                    Err((draft, error)) => Prep::Failed { draft, error },
                };
                c.chip_now(key, state, cx);
            });
        });
        self.rails.drafting.push(Drafting {
            key,
            rail: rail.to_owned(),
            sentence: sentence.to_owned(),
            state: Prep::Preparing,
            _task: task,
        });
        self.rebuild(cx);
    }

    /// A chip's ticket landed, or couldn't: it's drawn so, and goes once
    /// the board has its ticket (TICKET-066).
    fn chip_now(&mut self, key: u64, state: Prep, cx: &mut Context<'_, Self>) {
        if let Some(d) = self.rails.drafting.iter_mut().find(|d| d.key == key) {
            d.state = state;
        }
        self.rebuild(cx);
    }

    /// TICKET-067: a click on a chip Claude couldn't prepare opens the
    /// ticket card with the sentence (or Claude's fields) and why not.
    pub(crate) fn open_failed_chip(&mut self, key: u64, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        let Some(d) = self.rails.drafting.iter().find(|d| d.key == key) else {
            return;
        };
        let Prep::Failed { draft, error } = &d.state else {
            return;
        };
        let Some(rail) = self.rail(&d.rail).cloned() else {
            return;
        };
        let (sentence, draft, error) = (d.sentence.clone(), draft.clone(), prepare_failure(error));
        self.rails.hover = None;
        self.rails.drafts += 1;
        self.rails.draft = Some(DraftCard {
            chip: Some(key),
            ..DraftCard::of(self.rails.drafts, &rail, &sentence, draft, error)
        });
        cx.notify();
    }

    /// TICKET-067: `Cancel` on the card of a chip Claude couldn't prepare:
    /// the chip goes, and the card closes.
    pub(crate) fn drop_chip(&mut self, key: Option<u64>, cx: &mut Context<'_, Self>) {
        self.rails.close_draft();
        if let Some(key) = key {
            self.rails.drafting.retain(|d| d.key != key);
            self.rebuild(cx);
        }
        cx.notify();
    }

    /// The driver's `rails-ui` (automation.rs), in window points: the pills
    /// as last drawn, the add bar and where it goes, each chip on its rail,
    /// the ticket card's draft, the lanes that ask, the arrow out's menu
    /// and the rails' sentences.
    pub(crate) fn rails_report(&self, window: &Window, cx: &gpui::App) -> serde_json::Value {
        use serde_json::json;
        let (ox, oy) = (f32::from(self.bounds.origin.x), f32::from(self.bounds.origin.y));
        let (cw, ch) = self.canvas_size();
        let pills: Vec<serde_json::Value> = self
            .rails
            .pill_boxes
            .iter()
            .map(|(rail, (x, y, w, h))| json!({ "rail": rail, "x": ox + x, "y": oy + y, "w": w, "h": h }))
            .collect();
        let bar = self.rails.add.as_ref().map(|b| {
            let input = b.input.read(cx);
            let at = self.node(&b.rail).map(|n| {
                let o = super::overlays::selection::under_origin(
                    self.screen_box(n),
                    super::overlays::add_bar::BAR_W,
                    super::overlays::add_bar::BAR_H,
                    (cw as f32, ch as f32),
                );
                (ox + o.0, oy + o.1)
            });
            json!({
                "rail": b.rail,
                "text": input.value().to_string(),
                "focused": input.focus_handle(cx).is_focused(window),
                "x": at.map(|a| a.0),
                "y": at.map(|a| a.1),
                "w": super::overlays::add_bar::BAR_W,
                "h": super::overlays::add_bar::BAR_H,
            })
        });
        let mut chips = Vec::new();
        let mut drawn = Vec::new();
        if let Some(board) = self.board.as_ref() {
            // RAIL-197, RAIL-204: each rail's stations as drawn.
            let vp = self.viewport;
            for rail in &board.rails {
                let Some(node) = self.node(&rail.id) else { continue };
                let l = self.rail_layout(board, rail, node.size.w);
                let at = |r: Rect| {
                    json!({
                        "x": f64::from(ox) + vp.x + (node.position.x + r.x) * vp.zoom,
                        "y": f64::from(oy) + vp.y + (node.position.y + r.y) * vp.zoom,
                        "w": r.w * vp.zoom, "h": r.h * vp.zoom,
                    })
                };
                let wells: Vec<serde_json::Value> = l
                    .wells
                    .iter()
                    .map(|w| json!({ "station": w.station.name(), "count": w.count, "cols": w.cols, "box": at(w.rect), "label": at(w.label) }))
                    .collect();
                // RAIL-199: how lit each is.
                let now = Instant::now();
                let light = |id: &str| self.rails.lights.current(&rail.id, id, now);
                // RAIL-200…RAIL-202: what a working chip showed.
                let live = |id: &str| {
                    self.rails.live.get(id).map(|l| {
                        json!({
                            "time": l.time, "step": l.step, "waiting": l.waiting, "stepIn": l.step_in,
                            "prs": l.prs.iter().map(|p| json!({ "label": p.label, "checks": p.checks })).collect::<Vec<_>>(),
                            "edgeLight": l.light,
                        })
                    })
                };
                let tickets: Vec<serde_json::Value> = l
                    .slots
                    .iter()
                    .map(|s| json!({ "id": s.id, "station": s.station.name(), "index": s.index, "box": at(s.rect), "light": light(&s.id), "live": live(&s.id) }))
                    .collect();
                let beads: Vec<serde_json::Value> = l
                    .finished
                    .iter()
                    .flat_map(|f| &f.beads)
                    .map(|b| json!({ "id": b.id, "movedTo": b.moved_to, "box": at(b.rect), "light": light(&b.id) }))
                    .collect();
                drawn.push(json!({
                    "rail": rail.id, "w": l.width, "h": l.height, "stacked": l.stacked, "box": at(Rect { x: 0.0, y: 0.0, w: l.width, h: l.height }),
                    "frames": self.rails.asks_frames.contains(&rail.id),
                    "wells": wells, "tickets": tickets, "beads": beads,
                    "preparing": l.preparing.iter().map(|r| at(*r)).collect::<Vec<_>>(),
                }));
            }
            let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
            for rail in &board.rails {
                let Some(node) = self.node(&rail.id) else { continue };
                let on: Vec<&Drafting> = self.rails.chips_on(&rail.id, &on_board).collect();
                let layout = self.rail_layout(board, rail, node.size.w);
                let vp = self.viewport;
                for (d, r) in on.iter().zip(&layout.preparing) {
                    let state = match &d.state {
                        Prep::Preparing => "preparing",
                        Prep::Failed { .. } => "failed",
                        Prep::Landed(_) => "landed",
                    };
                    chips.push(json!({
                        "rail": rail.id, "key": d.key, "sentence": d.sentence, "state": state,
                        "x": f64::from(ox) + vp.x + (node.position.x + r.x) * vp.zoom,
                        "y": f64::from(oy) + vp.y + (node.position.y + r.y) * vp.zoom,
                        "w": r.w * vp.zoom, "h": r.h * vp.zoom,
                    }));
                }
            }
        }
        let card = self.rails.draft.as_ref().map(
            |d| json!({ "heading": d.heading(), "title": d.title, "brief": d.brief, "error": d.error, "chip": d.chip }),
        );
        let lanes = self.lanes_report(window, cx);
        let grow = self.grow_report(window, cx);
        let sentences = self.sentences_report();
        let checks = self.checks_report(window, cx);
        // RAIL-203: the peek, as last drawn.
        let peek = self.rails.peek.as_ref().map(|p| {
            json!({ "ticket": p.ticket, "lines": p.lines, "waiting": p.waiting, "x": p.at.0, "y": p.at.1, "w": p.at.2 })
        });
        json!({ "pills": pills, "bar": bar, "chips": chips, "card": card, "kept": self.rails.kept, "lanes": lanes, "grow": grow, "sentences": sentences, "job": self.rails.job, "checks": checks, "stations": drawn, "peek": peek })
    }

    /// TICKET-010: the pointer moved: the rail it's over, or the pill it's
    /// on, shows its pill, and one it left keeps it for PILL_GRACE.
    pub(crate) fn pill_hover_move(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        let over = self.pill_under(at).or_else(|| {
            self.bounds
                .contains(&at)
                .then(|| self.rail_at(self.to_flow(at), &[]))
                .flatten()
        });
        self.pill_hover_to(over, cx);
    }

    /// The rail whose pill, as last drawn, is under a window point.
    pub(crate) fn pill_under(&self, at: GPoint<Pixels>) -> Option<String> {
        let (x, y) = self.local(at);
        let (x, y) = (x as f32, y as f32);
        self.rails
            .pill_boxes
            .iter()
            .find(|(_, (bx, by, bw, bh))| x >= *bx && x <= bx + bw && y >= *by && y <= by + bh)
            .map(|(id, _)| id.clone())
    }

    fn pill_hover_to(&mut self, over: Option<String>, cx: &mut Context<'_, Self>) {
        match (over, self.rails.pill.as_ref()) {
            (Some(rail), Some(h)) if h.rail == rail && h.left.is_none() => {}
            (Some(rail), _) => {
                self.rails.pill = Some(PillHover { rail, left: None });
                self.rails.pill_timer = None;
                cx.notify();
            }
            (None, Some(h)) if h.left.is_none() => {
                self.rails.pill = Some(PillHover {
                    rail: h.rail.clone(),
                    left: Some(Instant::now()),
                });
                self.rails.pill_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PILL_GRACE).await;
                    let _ = this.update(cx, |c, cx| {
                        if c.rails.pill.as_ref().is_some_and(|h| h.left.is_some()) {
                            c.rails.pill = None;
                            cx.notify();
                        }
                    });
                }));
            }
            (None, _) => {}
        }
    }

    /// TICKET-012: `Add ticket` on the card of a draft that couldn't go on
    /// its rail: the ticket with the card's fields, on its rail, its chip
    /// becoming it (TICKET-067); or, TICKET-035, loose on the board `at`
    /// its spot. The card closes on success, and says why not on a failure.
    pub(crate) fn add_drafted_ticket(
        &mut self,
        rail: &str,
        at: Option<Point>,
        chip: Option<u64>,
        new: NewTicket,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), String>> {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail) = (self.project_id.clone(), rail.to_owned());
        cx.spawn(async move |this, cx| {
            let added = crate::board::on_core(&rt, async move {
                match at {
                    Some(at) => nodus.rails().add_loose_ticket(&project_id, at, &new).await,
                    None => nodus.rails().add_ticket(&project_id, &rail, &new).await,
                }
            })
            .await
            .map_err(|err| err.message().to_owned())?;
            let _ = this.update(cx, |c, cx| {
                // 29 USAGE-122: from the ticket card.
                c.used(Feature::TicketAdd, Via::Card, None, cx);
                if let Some(key) = chip {
                    c.chip_now(key, Prep::Landed(added.id), cx);
                }
            });
            Ok(())
        })
    }

    /// TICKET-035: `New ticket here…`: the ticket card opens as a draft
    /// with no rail, to make the ticket loose at `p` (its chip centred
    /// there) once it's saved.
    pub(crate) fn new_ticket_here(&mut self, p: Point, cx: &mut Context<'_, Self>) {
        if self.rails_locked() {
            return;
        }
        self.rails.hover = None;
        self.rails.drafts += 1;
        self.rails.draft = Some(DraftCard::loose(self.rails.drafts, p));
        cx.notify();
    }

    /// TICKET-036: whether a ticket's ▶ shows: loose, neither working nor
    /// done, its own session not at work on it (waiting for the user
    /// mid-turn), on a board that can change, and not on its way already.
    pub(crate) fn can_start_here(&self, ticket: &BoardTicket) -> bool {
        let Some(board) = self.source.as_ref() else {
            return false;
        };
        let node = |s: &str| board.cards.iter().find(|c| c.node.session_id == s).map(|c| &c.node);
        ticket.is_loose()
            && matches!(ticket.status, TicketStatus::Waiting | TicketStatus::NeedsYou)
            && !nodus_board::rails::order::at_work(ticket, node)
            && !self.rails_locked()
            && !self.rails.starting.contains(&ticket.id)
    }

    /// TICKET-036: ▶ (or the menu's `Start session`): a Claude session on the
    /// loose ticket beside it, without opening its window; the board pans
    /// to show it. A failure says why, and the ticket needs the user.
    /// Counted once it has started, `via` its caller (29 USAGE-123).
    pub(crate) fn start_ticket_here(&mut self, id: &str, via: Via, cx: &mut Context<'_, Self>) {
        if !self.ticket(id).is_some_and(|t| self.can_start_here(t)) {
            return;
        }
        self.rails.hover = None;
        self.rails.starting.insert(id.to_owned());
        cx.notify();
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, ticket_id) = (self.project_id.clone(), id.to_owned());
        cx.spawn(async move |this, cx| {
            let tid = ticket_id.clone();
            let started =
                crate::board::on_core(&rt, async move { nodus.rails().start_here(&project_id, &tid).await }).await;
            let _ = this.update(cx, |c, cx| {
                c.rails.starting.remove(&ticket_id);
                match started {
                    Ok(card) => {
                        let (x, y) = (card.node.x, card.node.y);
                        let size = nodus_board::geometry::card_size(Some(&card.node));
                        c.state.update(cx, |s, cx| s.upsert_card(card, cx));
                        c.ensure_visible(Point { x, y }, size, cx);
                        c.used(Feature::TicketPlay, via, None, cx);
                    }
                    Err(err) => c.show_toast(err.ipc_message(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// RAIL-204: a click on a solid bead (a ticket done on its rail) shows
    /// its card (TICKET-020) beside it at once, until the pointer leaves
    /// both, as resting on it does.
    pub(crate) fn open_bead_card(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        self.rails.hover_timer = None;
        self.rails.hover = Some(Hover {
            ticket: id.to_owned(),
            over_chip: true,
            over_card: false,
            peek: false,
            shown: true,
        });
        cx.notify();
    }

    /// TICKET-021: a ticket's latest session in the session window, a done
    /// one's too, or its card to edit when it has none yet.
    pub(crate) fn open_ticket(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        // SRV-231, RAIL-170: on a read-only board a click opens nothing; its
        // card still shows while the pointer rests on it.
        if self.read_only() {
            return;
        }
        let Some(ticket) = self.ticket(id).cloned() else { return };
        self.rails.hover = None;
        let cards = self.source.as_ref().map_or(&[][..], |b| &b.cards[..]);
        match ticket_click(&ticket, cards, self.rails_locked()) {
            TicketClick::Session(session) => self.state.update(cx, |s, cx| s.open_terminal(&session, cx)),
            TicketClick::Edit => {
                self.rails.edit = Some(ticket.id);
                cx.notify();
            }
            TicketClick::Nothing => {}
        }
    }

    /// RAIL-048: a place's click: the board pans to the ticket where it is
    /// now and rings its chip for a second.
    pub(crate) fn show_ticket(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some(r) = self.ticket_box(id) else { return };
        self.ensure_visible(Point { x: r.x, y: r.y }, Size { w: r.w, h: r.h }, cx);
        self.rails.ring = Some((id.to_owned(), Instant::now()));
        self.rails.ring_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(RING_MS as u64 + 20))
                .await;
            let _ = this.update(cx, |c, cx| {
                c.rails.ring = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// TICKET-022: a ticket's menu, at a window point.
    pub(crate) fn open_ticket_menu(&mut self, id: &str, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        self.release_keys(cx);
        if self.rails_locked() {
            return;
        }
        let Some(ticket) = self.ticket(id).cloned() else { return };
        self.rails.hover = None;
        let items = self.ticket_menu(&ticket, &cx.entity().downgrade());
        self.open_menu(at, items, cx);
    }

    /// TICKET-022: a ticket's menu. A loose one (TICKET-031) has no
    /// `Retry` or `Mark done`, since it doesn't run, and its `Delete`
    /// takes the selected loose tickets when it's among them, as a note's
    /// does.
    pub(crate) fn ticket_menu(&self, ticket: &BoardTicket, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        if self.rails_locked() {
            return Vec::new();
        }
        let id = ticket.id.as_str();
        let mut items = Vec::new();
        // TICKET-056: a held ticket's menu.
        if ticket.held_by().is_some() {
            let edit = id.to_owned();
            items.push(item(me, "Edit ticket…", Icon::Pencil, move |c, cx| {
                c.rails.edit = Some(edit.clone());
                cx.notify();
            }));
            if let Some(url) = ticket.url.clone() {
                items.push(item(me, "Open link", Icon::ExternalLink, move |_, cx| {
                    crate::servers::open_url(&url, cx);
                }));
            }
            items.push(MenuItem::Separator);
            let gone = vec![id.to_owned()];
            items.push(
                item(me, "Delete ticket", Icon::Trash2, move |c, cx| {
                    c.delete_tickets(&gone, cx);
                })
                .danger(),
            );
            return items;
        }
        let has_session = ticket.latest_session().is_some_and(|s| {
            self.source
                .as_ref()
                .is_some_and(|b| b.cards.iter().any(|c| c.node.session_id == s && !c.node.archived))
        });
        if has_session {
            let id = id.to_owned();
            items.push(item(me, "Open its session", Icon::Maximize2, move |c, cx| {
                c.open_ticket(&id, cx);
            }));
        }
        {
            let id = id.to_owned();
            items.push(item(me, "Edit ticket…", Icon::Pencil, move |c, cx| {
                c.rails.edit = Some(id.clone());
                cx.notify();
            }));
        }
        // TICKET-036: as its ▶ does.
        if self.can_start_here(ticket) {
            let id = id.to_owned();
            items.push(item(me, "Start session", Icon::Play, move |c, cx| {
                c.start_ticket_here(&id, Via::Menu, cx);
            }));
        }
        let runs = !ticket.is_loose();
        if runs && ticket.status == TicketStatus::NeedsYou {
            let one = id.to_owned();
            items.push(item(me, "Retry", Icon::RotateCw, move |c, cx| {
                c.retry_ticket(&one, None, cx);
            }));
            let two = id.to_owned();
            items.push(item(me, "Retry with a note…", Icon::RotateCw, move |c, cx| {
                c.rails.retry_note = Some(two.clone());
                cx.notify();
            }));
        }
        // 28 CHECK-112: `Check again`, while CHECK-025 allows it.
        if runs && !self.checks_off && checks::can_check_again(ticket, self.rail(&ticket.rail)) {
            let id = id.to_owned();
            items.push(item(me, "Check again", Icon::RotateCw, move |c, cx| {
                c.check_again(&id, cx);
            }));
        }
        if runs && ticket.status != TicketStatus::Done {
            let id = id.to_owned();
            items.push(item(me, "Mark done", Icon::Check, move |c, cx| {
                c.mark_ticket_done(&id, cx);
            }));
        }
        items.push(MenuItem::Separator);
        let sel = if runs { Vec::new() } else { self.selected_tickets() };
        let gone = if sel.len() > 1 && sel.iter().any(|s| s == id) {
            sel
        } else {
            vec![id.to_owned()]
        };
        let label = match gone.len() {
            1 => "Delete ticket".to_owned(),
            n => format!("Delete {n} tickets"),
        };
        items.push(
            item(me, label, Icon::Trash2, move |c, cx| {
                c.delete_tickets(&gone, cx);
            })
            .danger(),
        );
        items
    }

    /// The selected loose tickets' ids (TICKET-031).
    pub(crate) fn selected_tickets(&self) -> Vec<String> {
        self.selected_ids(|k| matches!(k, NodeKind::Ticket { .. }))
    }

    /// RAIL-084: `Retry`, or `Retry with a note…`, from a ticket's menu.
    pub(crate) fn retry_ticket(&mut self, id: &str, note: Option<String>, cx: &mut Context<'_, Self>) {
        let id = id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().retry(&p, &id, note.as_deref()).await },
            |c, _, cx| c.used(Feature::TicketRetry, Via::Menu, None, cx),
        );
    }

    /// 28 CHECK-025, CHECK-112: `Check again` (`rails:check-again`).
    fn check_again(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let id = id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().check_again(&p, &id).await },
            |_, _, _| {},
        );
    }

    /// RAIL-084: `Mark done`, from a ticket's menu.
    fn mark_ticket_done(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let id = id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().mark_done(&p, &id).await },
            |c, _, cx| c.used(Feature::TicketMarkDone, Via::Menu, None, cx),
        );
    }

    /// TICKET-025: `Delete ticket`, at once; ⌫ on loose ones (TICKET-031).
    pub(crate) fn delete_tickets(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| {
            if let Some(board) = s.board.as_mut() {
                board.tickets.retain(|t| !ids.contains(&t.id));
                cx.notify();
            }
        });
        for id in ids {
            let id = id.clone();
            self.rails_do(
                cx,
                move |n, p| async move { n.rails().remove_ticket(&p, &id).await },
                |_, _, _| {},
            );
        }
    }

    /// TICKET-023: the ticket card's changes. The card closes on success,
    /// and says why not on a failure.
    pub(crate) fn save_ticket(
        &mut self,
        id: &str,
        patch: TicketPatch,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), String>> {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id) = (self.project_id.clone(), id.to_owned());
        cx.spawn(async move |_, _| {
            crate::board::on_core(&rt, async move {
                nodus.rails().change_ticket(&project_id, &id, &patch).await
            })
            .await
            .map(|_| ())
            .map_err(|err| err.message().to_owned())
        })
    }

    // ---- the ticket's card (TICKET-020) ---------------------------------------------

    /// The pointer came onto a ticket's chip, or left it.
    pub(crate) fn ticket_hover(&mut self, id: &str, hovered: bool, cx: &mut Context<'_, Self>) {
        if hovered {
            // Not while something's dragged, nor under a menu.
            if matches!(
                self.gesture,
                Gesture::Drag(_) | Gesture::RailResize { .. } | Gesture::TicketDrag { .. }
            ) || self.menus.read(cx).is_open()
            {
                return;
            }
            match &mut self.rails.hover {
                Some(h) if h.ticket == id => h.over_chip = true,
                _ => {
                    self.rails.hover = Some(Hover {
                        ticket: id.to_owned(),
                        over_chip: true,
                        over_card: false,
                        peek: false,
                        shown: false,
                    });
                    let id = id.to_owned();
                    // RAIL-203: its peek at 300 ms, then its card at 500.
                    self.rails.hover_timer = Some(cx.spawn(async move |this, cx| {
                        for (wait, card) in [(PEEK_MS, false), (HOVER_MS - PEEK_MS, true)] {
                            cx.background_executor().timer(Duration::from_millis(wait)).await;
                            let still = this.update(cx, |c, cx| {
                                let menu = c.menus.read(cx).is_open();
                                let Some(h) = &mut c.rails.hover else { return false };
                                if h.ticket != id || !h.over_chip || menu {
                                    return false;
                                }
                                if card {
                                    h.shown = true;
                                } else {
                                    h.peek = true;
                                }
                                cx.notify();
                                true
                            });
                            if !matches!(still, Ok(true)) {
                                return;
                            }
                        }
                    }));
                }
            }
        } else if let Some(h) = &mut self.rails.hover
            && h.ticket == id
        {
            h.over_chip = false;
            self.hover_may_end(cx);
        }
        cx.notify();
    }

    /// The pointer came onto the card, or left it.
    pub(crate) fn ticket_card_hover(&mut self, hovered: bool, cx: &mut Context<'_, Self>) {
        if let Some(h) = &mut self.rails.hover {
            h.over_card = hovered;
            if !hovered {
                self.hover_may_end(cx);
            }
        }
    }

    /// The card goes once the pointer has left both, after a moment to
    /// cross the gap between them.
    fn hover_may_end(&mut self, cx: &mut Context<'_, Self>) {
        self.rails.hover_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(LEAVE_MS)).await;
            let _ = this.update(cx, |c, cx| {
                if c.rails.hover.as_ref().is_some_and(|h| !h.over_chip && !h.over_card) {
                    c.rails.hover = None;
                    cx.notify();
                }
            });
        }));
    }

    // ---- sticky notes dropped on a rail (TICKET-014) -----------------------------------

    /// Notes let go over a rail become its tickets; those with no words go
    /// back to where they were dragged from.
    pub(crate) fn notes_to_rail(&mut self, rail: &str, notes: Vec<String>, cx: &mut Context<'_, Self>) {
        if notes.is_empty() {
            return;
        }
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail, held) = (self.project_id.clone(), rail.to_owned(), notes.clone());
        cx.spawn(async move |this, cx| {
            let done = crate::board::on_core(&rt, async move {
                nodus.rails().note_to_ticket(&project_id, &rail, &notes).await
            })
            .await;
            // Gone once the board has them as tickets; back where they were
            // dragged from when it didn't.
            if done.is_ok() {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
            }
            let _ = this.update(cx, |c, cx| {
                for id in &held {
                    c.busy.remove(id);
                }
                match done {
                    // 29 USAGE-122: once a drop.
                    Ok(_) => c.used(Feature::TicketAdd, Via::Note, None, cx),
                    Err(err) => c.show_toast(err.ipc_message(), cx),
                }
                c.rebuild(cx);
            });
        })
        .detach();
    }

    // ---- a session dropped on a rail (TICKET-015) --------------------------------------

    /// A Claude card let go with its middle at `at` over a rail: the
    /// popover asks for its next step. It stays where it was let go until
    /// then.
    pub(crate) fn ask_to_take(
        &mut self,
        rail: &str,
        session: &str,
        at: Point,
        back: Point,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(board) = self.board.as_ref() else { return };
        let Some(card) = board.cards.iter().find(|c| c.node.session_id == session) else {
            return;
        };
        let card_title = super::layout::card_title(card);
        let rail_name = self.rail(rail).map(|r| r.name.clone()).unwrap_or_default();
        let queued = !self.nodus(cx).sessions().queue(session).is_empty();
        self.rails.hover = None;
        self.rails.take = Some(TakeSession {
            rail: rail.to_owned(),
            session: session.to_owned(),
            heading: take_heading(&card_title, &rail_name),
            queued,
            at,
            back,
            error: None,
            busy: false,
        });
        cx.notify();
    }

    /// `Cancel`, Esc or a press elsewhere: the card goes back where its
    /// drag started.
    pub(crate) fn cancel_take(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(take) = self.rails.take.take() else { return };
        if let Some(n) = self.node_mut(&take.session) {
            n.position = take.back;
        }
        self.busy.remove(&take.session);
        window.focus(&self.focus, cx);
        self.rebuild(cx);
        cx.notify();
    }

    /// `Put on rail`: the card becomes a ticket worked in it, its step what
    /// the field says (its first queued message when it's empty). It leaves
    /// the board once the core has it; a refusal shows under the field.
    pub(crate) fn put_on_rail(&mut self, step: String, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(take) = self.rails.take.as_mut().filter(|t| !t.busy) else {
            return;
        };
        take.busy = true;
        take.error = None;
        let (rail, session) = (take.rail.clone(), take.session.clone());
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let project_id = self.project_id.clone();
        let focus = self.focus.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let s = session.clone();
            let done = crate::board::on_core(&rt, async move {
                let step = Some(step.as_str()).filter(|s| !js::trim(s).is_empty());
                nodus.rails().take_session(&project_id, &rail, &s, step).await
            })
            .await;
            let ok = done.is_ok();
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |c, cx| {
                    match done {
                        Ok(_) => {
                            c.rails.take = None;
                            window.focus(&focus, cx);
                            c.used(Feature::TicketAdd, Via::Session, None, cx);
                        }
                        Err(err) => {
                            if let Some(t) = c.rails.take.as_mut().filter(|t| t.session == session) {
                                t.busy = false;
                                t.error = Some(err.message().to_owned());
                            }
                        }
                    }
                    cx.notify();
                });
            });
            // Off the board's drawing once the board has it working for
            // the rail; until then where it was let go.
            if ok {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let _ = this.update(cx, |c, cx| {
                    c.busy.remove(&session);
                    c.rebuild(cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    // ---- links from its ports and their transfers (RAIL-024, RAIL-102) -----------------

    /// RAIL-102: an arrow's chip clicked: `moves` ⇄ `copies`.
    pub(crate) fn switch_transfer(&mut self, link_id: &str, cx: &mut Context<'_, Self>) {
        let Some(board) = self.board.as_ref() else { return };
        let Some(link) = board.links.iter().find(|l| l.id == link_id) else {
            return;
        };
        let next = match transfer_of(board, link) {
            Some(Transfer::Move) => Transfer::Copy,
            Some(Transfer::Copy) => Transfer::Move,
            None => return,
        };
        self.set_transfer(link_id, next, Via::Button, cx);
    }

    /// RAIL-102: an arrow between rails set to move or copy, from its chip
    /// or from `Moves` and `Copies` in a rail's sentence (RAIL-189): shown
    /// at once, and a step for ⌘Z (BOARD-191). Counted as the transfer it
    /// now has, `via` its caller (29 USAGE-126).
    pub(crate) fn set_transfer(&mut self, link_id: &str, next: Transfer, via: Via, cx: &mut Context<'_, Self>) {
        let Some(board) = self.board.as_ref() else { return };
        let Some(link) = board.links.iter().find(|l| l.id == link_id) else {
            return;
        };
        if transfer_of(board, link).is_none() || link.transfer == Some(next) {
            return;
        }
        self.used(Feature::RailArrow, via, Some(transfer_kind(next)), cx);
        let mut change = nodus_board::drawing::Change::default();
        change.link(
            Some(link.clone()),
            Some(nodus_domain::BoardLink {
                transfer: Some(next),
                ..link.clone()
            }),
        );
        self.history.commit(None, change);
        for board in [self.board.as_mut(), self.source.as_mut()].into_iter().flatten() {
            if let Some(l) = board.links.iter_mut().find(|l| l.id == link_id) {
                l.transfer = Some(next);
            }
        }
        self.state.update(cx, |s, cx| {
            if let Some(l) = s
                .board
                .as_mut()
                .and_then(|b| b.links.iter_mut().find(|l| l.id == link_id))
            {
                l.transfer = Some(next);
                cx.notify();
            }
        });
        let id = link_id.to_owned();
        self.rails_do(
            cx,
            move |n, p| async move { n.rails().set_transfer(&p, &id, next).await },
            |_, _, _| {},
        );
    }

    /// RAIL-102, RAIL-149: whether an arrow's chip says when it moves: a
    /// `moves` one while its rail has other arrows to rails.
    pub(crate) fn moves_alone(board: &BoardSnapshot, link: &nodus_domain::BoardLink) -> bool {
        transfer_of(board, link) == Some(Transfer::Move) && rails_after(board, link) > 1
    }
}

/// TICKET-021: what a click on a ticket opens.
#[derive(Debug, PartialEq, Eq)]
pub enum TicketClick {
    /// Its latest session, in the session window.
    Session(String),
    /// Its card, to edit.
    Edit,
    Nothing,
}

/// TICKET-021: a ticket's latest session while its card is on the board,
/// archived too, as a done ticket's is; else its card to edit, unless the
/// rails can't be changed from here.
pub fn ticket_click(ticket: &BoardTicket, cards: &[SessionCard], locked: bool) -> TicketClick {
    let session = ticket
        .latest_session()
        .filter(|s| cards.iter().any(|c| c.node.session_id == *s));
    match session {
        Some(session) => TicketClick::Session(session.to_owned()),
        None if !locked => TicketClick::Edit,
        None => TicketClick::Nothing,
    }
}

/// How many arrows to rails the rail `link` leaves from has.
fn rails_after(board: &BoardSnapshot, link: &nodus_domain::BoardLink) -> usize {
    let Some(from) = link.from.node.as_deref() else {
        return 0;
    };
    let is_rail = |id: Option<&str>| id.is_some_and(|id| board.rails.iter().any(|r| r.id == id));
    board
        .links
        .iter()
        .filter(|l| l.from.node.as_deref() == Some(from) && is_rail(l.to.node.as_deref()))
        .count()
}

/// RAIL-101: what an arrow does with a ticket: the transfer the core
/// settled for it (it says the board changed when settling gives one, so
/// a new arrow's chip shows once that's back). Only an arrow between two
/// rails on the board shows one.
pub fn transfer_of(board: &BoardSnapshot, link: &nodus_domain::BoardLink) -> Option<Transfer> {
    let is_rail = |id: Option<&str>| id.is_some_and(|id| board.rails.iter().any(|r| r.id == id));
    (is_rail(link.from.node.as_deref()) && is_rail(link.to.node.as_deref()))
        .then_some(link.transfer)
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_028_never_goes_under_its_smallest() {
        let r = Rect {
            x: 10.0,
            y: 20.0,
            w: 286.0,
            h: 470.0,
        };
        assert_eq!(
            resized(r, 134.0, -10.0),
            Rect {
                w: 420.0,
                h: 460.0,
                ..r
            }
        );
        // RAIL-028: never under 220×240, so one chip fits.
        assert_eq!(
            resized(r, -500.0, -500.0),
            Rect {
                w: 220.0,
                h: 240.0,
                ..r
            }
        );
    }

    #[test]
    fn rail_032_asks_with_how_many_go() {
        assert_eq!(
            delete_question("Code", 0),
            ("Delete “Code”?".to_owned(), "It has no tickets.".to_owned())
        );
        assert_eq!(
            delete_question("Code", 1).1,
            "Its 1 ticket goes with it. Sessions still working on them stop and go to the archive."
        );
        assert_eq!(
            delete_question("Code", 5).1,
            "Its 5 tickets go with it. Sessions still working on them stop and go to the archive."
        );
    }

    #[test]
    fn rail_032_asks_once_for_the_rails_selected() {
        let rails = |r: &[(&str, usize)]| r.iter().map(|(n, t)| ((*n).to_owned(), *t)).collect::<Vec<_>>();
        assert_eq!(delete_rails_question(&[]), None);
        assert_eq!(
            delete_rails_question(&rails(&[("Code", 2)])),
            Some(delete_question("Code", 2))
        );
        assert_eq!(
            delete_rails_question(&rails(&[("Code", 0), ("Review", 0)])),
            Some(("Delete 2 rails?".to_owned(), "They have no tickets.".to_owned()))
        );
        assert_eq!(
            delete_rails_question(&rails(&[("Code", 1), ("Review", 0)])).map(|q| q.1),
            Some(
                "Their 1 ticket goes with them. Sessions still working on them stop and go to the archive.".to_owned()
            )
        );
        assert_eq!(
            delete_rails_question(&rails(&[("Code", 2), ("Review", 3), ("Release", 0)])),
            Some((
                "Delete 3 rails?".to_owned(),
                "Their 5 tickets go with them. Sessions still working on them stop and go to the archive.".to_owned()
            ))
        );
    }

    #[test]
    fn rail_023_says_its_pace() {
        let mut rail = BoardRail::new("r", "Code", 0.0, 0.0, 0.0);
        assert_eq!(pace_label(&rail), "2 at a time");
        rail.processor = RailProcessor::Session;
        assert_eq!(pace_label(&rail), "one session");
        rail.processor = RailProcessor::None;
        assert_eq!(pace_label(&rail), "passes tickets on");
    }

    #[test]
    fn rail_101_an_arrows_chip_shows_the_settled_transfer() {
        let mut board: BoardSnapshot = serde_json::from_value(serde_json::json!({
            "project": { "id": "p", "name": "p", "repoPath": "/r", "color": "blue", "createdAt": 0 },
            "cards": [], "archive": { "x": 0, "y": 0, "w": 0, "h": 0 }, "sections": [], "notes": [],
            "views": [], "ink": [],
        }))
        .unwrap();
        for id in ["a", "b", "c"] {
            board.rails.push(BoardRail::new(id, id, 0.0, 0.0, 0.0));
        }
        let link = |id: &str, from: &str, to: &str, transfer: Option<&str>| -> nodus_domain::BoardLink {
            serde_json::from_value(serde_json::json!({
                "id": id, "from": { "node": from, "x": 0, "y": 0 }, "to": { "node": to, "x": 0, "y": 0 },
                "color": "graphite", "label": "", "createdAt": 0, "transfer": transfer,
            }))
            .unwrap()
        };
        board.links = vec![
            link("ab", "a", "b", Some("move")),
            link("an", "a", "note", Some("move")),
            link("new", "b", "c", None),
        ];
        assert_eq!(transfer_of(&board, &board.links[0]), Some(Transfer::Move));
        assert_eq!(
            transfer_of(&board, &board.links[1]),
            None,
            "an arrow to a note has none"
        );
        assert_eq!(
            transfer_of(&board, &board.links[2]),
            None,
            "a new arrow's chip waits for the core to settle it"
        );
        assert!(
            !BoardCanvas::moves_alone(&board, &board.links[0]),
            "its rail's only arrow"
        );
        // RAIL-149: a second arrow after `a` leaves both as they are, and
        // only the `moves` one says when it moves.
        board.links.push(link("ac", "a", "c", Some("copy")));
        assert_eq!(transfer_of(&board, &board.links[0]), Some(Transfer::Move));
        assert!(BoardCanvas::moves_alone(&board, &board.links[0]));
        assert!(!BoardCanvas::moves_alone(&board, &board.links[3]));
    }

    #[test]
    fn ticket_021_a_click_opens_its_latest_session_done_or_not() {
        let ticket = |status: &str, sessions: &[&str]| -> BoardTicket {
            serde_json::from_value(serde_json::json!({
                "id": "t", "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
                "rail": "r", "status": status, "since": 0, "createdAt": 0, "sessions": sessions,
            }))
            .unwrap()
        };
        let card = |id: &str, archived: bool| -> SessionCard {
            serde_json::from_value(serde_json::json!({
                "sessionId": id, "x": 0, "y": 0, "archived": archived, "createdAt": 0,
                "status": "done", "live": false,
            }))
            .unwrap()
        };
        let open = |s: &str| TicketClick::Session(s.to_owned());
        // A working ticket's live session.
        let cards = [card("s1", true), card("s2", false)];
        assert_eq!(
            ticket_click(&ticket("working", &["s1", "s2"]), &cards, false),
            open("s2")
        );
        // A done one's, archived as it finished.
        let cards = [card("s1", true), card("s2", true)];
        assert_eq!(ticket_click(&ticket("done", &["s1", "s2"]), &cards, false), open("s2"));
        assert_eq!(
            ticket_click(&ticket("done", &["s2"]), &cards, true),
            open("s2"),
            "rails that can't be changed still open a session"
        );
        // No session yet: its card, to edit, where the rails can be changed.
        assert_eq!(ticket_click(&ticket("waiting", &[]), &cards, false), TicketClick::Edit);
        assert_eq!(
            ticket_click(&ticket("waiting", &[]), &cards, true),
            TicketClick::Nothing
        );
        // Its session's card gone from the board: nothing to show it in.
        assert_eq!(
            ticket_click(&ticket("done", &["gone"]), &cards, false),
            TicketClick::Edit
        );
    }

    #[test]
    fn ticket_012_a_draft_goes_on_the_rail_as_drafted() {
        let drafted = TicketDraft {
            title: "Export orders as CSV".into(),
            brief: "Add a CSV export to the orders page.".into(),
            done_when: vec!["the export test passes".into()],
            links: vec!["src/export.rs".into()],
        };
        // From the user, with Claude's title, brief, checks and links.
        assert_eq!(
            drafted_ticket(&drafted),
            NewTicket {
                title: Some("Export orders as CSV".into()),
                done_when: vec!["the export test passes".into()],
                links: vec!["src/export.rs".into()],
                ..NewTicket::from_you("Add a CSV export to the orders page.")
            }
        );
    }

    #[test]
    fn ticket_012_the_card_opens_only_with_why_it_isnt_on_the_rail() {
        let rail = BoardRail::new("r", "Code", 0.0, 0.0, 0.0);
        // The rail wouldn't take the draft: Claude's fields.
        let drafted = TicketDraft {
            title: "Export orders as CSV".into(),
            brief: "Add a CSV export to the orders page.".into(),
            done_when: vec!["the export test passes".into()],
            links: vec!["src/export.rs".into()],
        };
        let card = DraftCard::of(
            1,
            &rail,
            "csv export for orders",
            Some(drafted),
            "That rail is gone".into(),
        );
        assert_eq!(card.heading(), "New ticket on “Code”");
        assert_eq!(
            (
                card.title.as_str(),
                card.done_when.len(),
                card.links.len(),
                card.error.as_deref()
            ),
            ("Export orders as CSV", 1, 1, Some("That rail is gone"))
        );
        // The draft failed: the sentence's first line, cut to 80, and all of it.
        let long = format!("{}\nand the rest", "x".repeat(90));
        let card = DraftCard::of(
            2,
            &rail,
            &long,
            None,
            "Claude couldn’t draft it: Drafting the ticket took too long".into(),
        );
        assert_eq!(card.title, "x".repeat(80));
        assert_eq!(card.brief, long);
        assert!(card.done_when.is_empty() && card.links.is_empty());
        assert_eq!(
            card.error.as_deref(),
            Some("Claude couldn’t draft it: Drafting the ticket took too long")
        );
    }

    fn drafting(key: u64, rail: &str, state: Prep) -> Drafting {
        Drafting {
            key,
            rail: rail.into(),
            sentence: format!("sentence {key}"),
            state,
            _task: Task::ready(()),
        }
    }

    #[test]
    fn ticket_066_any_number_are_prepared_at_once_each_rail_with_its_chips() {
        let mut ui = RailsUi::default();
        let failed = Prep::Failed {
            draft: None,
            error: "no".into(),
        };
        ui.drafting.extend([
            drafting(1, "a", Prep::Preparing),
            drafting(2, "b", Prep::Preparing),
            drafting(3, "a", Prep::Preparing),
            drafting(4, "a", failed),
            drafting(5, "a", Prep::Landed("t9".into())),
        ]);
        // ✦ twinkles while any of a rail's tickets are being prepared.
        assert_eq!(
            (ui.preparing_on("a"), ui.preparing_on("b"), ui.preparing_on("c")),
            (2, 1, 0)
        );
        // The chips, oldest first: one that couldn't be prepared stays, and
        // one that landed stays until the board has its ticket.
        let none = |_: &str| false;
        let keys: Vec<u64> = ui.chips_on("a", &none).map(|d| d.key).collect();
        assert_eq!(keys, [1, 3, 4, 5]);
        let has_t9 = |id: &str| id == "t9";
        let keys: Vec<u64> = ui.chips_on("a", &has_t9).map(|d| d.key).collect();
        assert_eq!(keys, [1, 3, 4]);
        assert_eq!(ui.chips_on("b", &has_t9).count(), 1);
        // The board has it: its chip goes, the ticket in its place; and so
        // do the chips of a rail that's gone.
        ui.settle_chips(&has_t9, &|rail| rail == "a");
        let keys: Vec<u64> = ui.drafting.iter().map(|d| d.key).collect();
        assert_eq!(keys, [1, 3, 4]);
    }

    #[test]
    fn ticket_010_return_and_cmd_return_both_prepare_the_ticket() {
        for secondary in [false, true] {
            assert_eq!(
                bar_sentence("  Export orders as CSV  ", secondary).as_deref(),
                Some("Export orders as CSV")
            );
            // Empty, Return does nothing.
            assert_eq!(bar_sentence(" \t ", secondary), None);
            assert_eq!(bar_sentence("", secondary), None);
        }
    }

    #[test]
    fn ticket_010_when_a_rails_pill_shows() {
        let at = PillState::default();
        assert!(!at.shows(), "not at rest on a rail with tickets");
        // Hovered, selected or empty.
        for show in [
            PillState { hovered: true, ..at },
            PillState { selected: true, ..at },
            PillState { empty: true, ..at },
        ] {
            assert!(show.shows());
            // Never on a read-only board, while its bar is open, or while
            // something is dragged or a rail resized.
            assert!(!PillState { locked: true, ..show }.shows());
            assert!(!PillState { bar_open: true, ..show }.shows());
            assert!(!PillState { busy: true, ..show }.shows());
        }
    }

    #[test]
    fn ticket_010_a_pill_stays_250ms_once_the_pointer_leaves() {
        let now = Instant::now();
        let on = PillHover {
            rail: "a".into(),
            left: None,
        };
        assert!(on.holds("a", now) && !on.holds("b", now));
        let left = PillHover { left: Some(now), ..on };
        assert!(left.holds("a", now + Duration::from_millis(200)));
        assert!(!left.holds("a", now + PILL_GRACE));
    }

    #[test]
    fn ticket_067_says_why_claude_couldnt_prepare_it() {
        assert_eq!(
            prepare_failure("Claude couldn’t draft it: claude exited with code 1"),
            "Claude couldn’t prepare it: claude exited with code 1"
        );
        assert_eq!(
            prepare_failure("Drafting the ticket took too long"),
            "Claude couldn’t prepare it: it took too long"
        );
        // The rail wouldn't take Claude's draft.
        assert_eq!(
            prepare_failure("A rail holds at most 500 tickets"),
            "Claude couldn’t prepare it: A rail holds at most 500 tickets"
        );
    }

    #[test]
    fn ticket_018_what_was_said_goes_in_at_the_caret_on_one_line() {
        // An empty field takes it as said; one with words, after a space.
        assert_eq!(
            typed_in("", "Export orders as CSV.").as_deref(),
            Some("Export orders as CSV.")
        );
        assert_eq!(typed_in("  ", " csv export ").as_deref(), Some("csv export"));
        assert_eq!(
            typed_in("Orders page:", "add a CSV export").as_deref(),
            Some(" add a CSV export")
        );
        // The field is one line.
        assert_eq!(
            typed_in("", "first line\nsecond  line").as_deref(),
            Some("first line second line")
        );
        assert_eq!(typed_in("words", " \n "), None);
    }

    #[test]
    fn ticket_018_a_bar_left_stays_open_while_its_mic_is_busy() {
        use Phase::*;
        // Idle, as without a mic: a click elsewhere closes it.
        assert!(left_bar_closes(Idle, Idle, false));
        // Not while it opens the mic, listens or writes down.
        for busy in [Opening, Recording, Transcribing] {
            assert!(!left_bar_closes(Idle, busy, false));
        }
        // Cancelled: it closes.
        assert!(left_bar_closes(Recording, Idle, false));
        // Just written down: the words are on their way into the field.
        assert!(!left_bar_closes(Transcribing, Idle, false));
        // Its notice is up (nothing heard, no key): not until it goes.
        assert!(!left_bar_closes(Transcribing, Idle, true));
        assert!(left_bar_closes(Idle, Idle, false));
    }

    #[test]
    fn ticket_067_its_card_closes_and_the_chip_stays() {
        let mut ui = RailsUi::default();
        let rail = BoardRail::new("r", "Code", 0.0, 0.0, 0.0);
        ui.drafting.push(drafting(
            7,
            "r",
            Prep::Failed {
                draft: None,
                error: "no".into(),
            },
        ));
        ui.draft = Some(DraftCard {
            chip: Some(7),
            ..DraftCard::of(1, &rail, "sentence 7", None, prepare_failure("no"))
        });
        // Esc or a click away: the card goes, the chip stays.
        ui.close_draft();
        assert!(ui.draft.is_none());
        assert_eq!(ui.chips_on("r", &|_| false).count(), 1);
    }

    #[test]
    fn ticket_035_a_ticket_made_here_opens_an_empty_card_with_no_rail() {
        let card = DraftCard::loose(3, Point { x: 500.4, y: 300.0 });
        assert_eq!(card.heading(), "New ticket");
        assert_eq!(card.rail, "");
        // Its chip goes centred on the menu's spot, rounded.
        assert_eq!(card.at, Some(Point { x: 438.0, y: 278.0 }));
        assert!(card.title.is_empty() && card.brief.is_empty() && card.error.is_none());
        // A rail's draft has no spot.
        let rail = BoardRail::new("r", "Code", 0.0, 0.0, 0.0);
        assert_eq!(DraftCard::of(1, &rail, "x", None, "no".into()).at, None);
    }

    #[test]
    fn ticket_015_asks_for_the_next_step() {
        assert_eq!(
            take_heading("Fix the login", "Review"),
            "Put “Fix the login” on “Review”"
        );
        assert_eq!(step_placeholder(false), "Its next step");
        assert_eq!(
            step_placeholder(true),
            "Its next step. Leave it empty to use its queued message."
        );
    }

    #[test]
    fn ticket_023_reads_checks_and_links() {
        assert_eq!(
            lines(" the export test passes \n\n  lint is clean"),
            vec!["the export test passes", "lint is clean"]
        );
        assert_eq!(
            links_of("RAIL-061, src/export.rs ,,"),
            vec!["RAIL-061", "src/export.rs"]
        );
    }
}
