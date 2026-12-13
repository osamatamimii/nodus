//! What just happened on the board that motion marks (spec 15): something
//! new arriving (MOTION-010), Claude drawing (MOTION-020…MOTION-025), a
//! session stopping to ask (MOTION-013), a long run finishing (MOTION-031)
//! the news running up a lineage edge (MOTION-035), a message running
//! from one session to another (MOTION-044), and on rails, tickets riding
//! arrows (RAIL-110), gliding between stations, folding into beads and
//! fading in, and status bars easing (RAIL-207). The canvas shows it
//! each board it rebuilds from; the nodes, links, edges, rails and the pen
//! ask it where each thing is in its moment. Rails' lighting (RAIL-199) is
//! here too.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use nodus_board::geometry::Point;
use nodus_board::rails::order::{self, Tickets};
use nodus_board::rails::outputs::{self, StatusPart};
use nodus_board::rails::stations::Layout;
use nodus_domain::{BoardRail, BoardSnapshot, BoardTicket, Rect, SessionStatus, ShapeKind, TicketStatus};

use super::cards::present;

/// A pop: scale and fade in (MOTION-010).
pub const POP_MS: f64 = 300.0;
/// The raise of a session that stopped to ask (MOTION-013).
pub const LIFT_MS: f64 = 560.0;
/// How high it raises, in board units.
pub const LIFT_UP: f32 = 6.0;
/// The ring round a card whose long run finished (MOTION-031).
pub const RING_MS: f64 = 1700.0;
/// The pulse up a lineage edge (MOTION-035): along it, then a ring at the parent.
pub const PULSE_TRAVEL_MS: f64 = 900.0;
pub const PULSE_MS: f64 = 1250.0;
/// Messages between the same two sessions set off this far apart (MOTION-044).
const MESSAGE_GAP_MS: u64 = 300;
/// At most this many messages run at once; more just arrive.
const MAX_MESSAGES: usize = 12;
/// RAIL-111: a ticket in transit folds to its pill, rides its rail's arrow
/// and unfolds in the next rail; tickets leaving one rail together set off
/// this far apart.
pub const FOLD_MS: f64 = 160.0;
pub const UNFOLD_MS: f64 = 200.0;
const TRANSIT_GAP_MS: u64 = 120;
/// RAIL-111: the ride takes 1.1 ms a board unit of the arrow, within these.
const RIDE_MIN_MS: f64 = 480.0;
const RIDE_MAX_MS: f64 = 1400.0;
/// RAIL-207: a ticket moving to its next station glides there, eased out.
pub const GLIDE_MS: f64 = 450.0;
/// RAIL-207: a ticket that finishes folds into its bead, its title gone
/// in the first 120 ms.
pub const FINISH_MS: f64 = 300.0;
pub const FINISH_TITLE_MS: f64 = 120.0;
/// RAIL-207: a ticket added fades in where it lands, rising 4 units, as
/// `nodus-enter` does (MOTION-036).
pub const ENTER_MS: f64 = 220.0;
pub const ENTER_RISE: f32 = 4.0;
/// RAIL-207: a status bar's segments ease to their new widths.
pub const BAR_MS: f64 = 450.0;
/// RAIL-199: what isn't lit fades to this, and back, over `LIGHT_MS`.
pub const DIM: f32 = 0.28;
pub const LIGHT_MS: f64 = 120.0;
/// RAIL-207: a working chip's new live step fades in, rising, over this.
pub const STEP_MS: f64 = 240.0;
/// A run this long gets the ring when it finishes (MOTION-031).
const LONG_RUN: Duration = Duration::from_secs(30);
/// What Claude made this recently is drawn; older (⌘Z bringing it back, a
/// board opened later) pops like anything else (MOTION-025).
const FRESH_MS: f64 = 15_000.0;
/// More than this many things from Claude at once arrive as the user's do
/// (MOTION-025), and more than this many arriving at once just appear
/// (MOTION-010): a paste or ⌘Z of a crowd shouldn't fade in dozens of layers.
const MAX_DRAWN: usize = 40;
const MAX_POPS: usize = 40;
/// A batch drawn in about this long, at most (MOTION-020).
const BUDGET_MS: f64 = 4000.0;
/// The quickest a batch is drawn, as a share of its own pace.
const FASTEST: f64 = 0.18;
/// The pen's way from the session's card to the first thing, and between things.
const FIRST_TRAVEL_MS: f64 = 420.0;
const TRAVEL_MS: f64 = 300.0;
/// The pen stays after the last thing, then fades.
const LINGER_MS: f64 = 350.0;
const PEN_FADE_MS: f64 = 300.0;

/// What Claude draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum What {
    Shape(ShapeKind),
    Link,
    Note,
    View,
    Doc,
}

/// Where something is in its moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Arrival {
    /// Claude will draw it after what comes before it: not shown yet.
    Waiting,
    /// Claude is drawing it, 0…1 (linear) through it.
    Drawing(f32),
    /// Popping in, 0…1 (linear) through it.
    Pop(f32),
}

/// One thing in a drawing: when the pen travels to it and when it's drawn,
/// in ms from the drawing's start.
#[derive(Debug, Clone)]
pub struct Step {
    pub id: String,
    pub what: What,
    pub travel: (f64, f64),
    pub draw: (f64, f64),
}

/// What one session is drawing, and its pen.
#[derive(Debug, Clone)]
pub struct Drawing {
    pub session: String,
    /// What the pen's label says: the session's title.
    pub title: String,
    /// Where the pen sets off: the session's card, if it's on the board.
    pub origin: Option<Point>,
    pub start: Instant,
    pub steps: Vec<Step>,
}

/// Where a drawing's pen is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PenAt {
    /// On its way to step `to`, from the step before it (or the origin),
    /// 0…1 (eased) of the way.
    Travel { to: usize, p: f32 },
    /// Drawing step `at`, 0…1 through it.
    Draw { at: usize, p: f32 },
    /// Done: resting at the last step's end.
    Rest,
}

impl Drawing {
    fn end_ms(&self) -> f64 {
        self.steps.last().map_or(0.0, |s| s.draw.1) + LINGER_MS + PEN_FADE_MS
    }

    fn ms(&self, now: Instant) -> f64 {
        since(self.start, now)
    }

    /// The pen this frame, and how much of it shows.
    pub fn pen(&self, now: Instant) -> (PenAt, f32) {
        let ms = self.ms(now);
        let last = self.steps.last().map_or(0.0, |s| s.draw.1);
        let opacity = if ms < 200.0 {
            (ms / 200.0) as f32
        } else if ms > last + LINGER_MS {
            (1.0 - (ms - last - LINGER_MS) / PEN_FADE_MS).clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        for (i, s) in self.steps.iter().enumerate() {
            if ms < s.travel.1 {
                let span = (s.travel.1 - s.travel.0).max(1.0);
                let p = ((ms - s.travel.0) / span).clamp(0.0, 1.0) as f32;
                return (
                    PenAt::Travel {
                        to: i,
                        p: crate::theme::motion::ease_in_out(p),
                    },
                    opacity,
                );
            }
            if ms < s.draw.1 {
                let span = (s.draw.1 - s.draw.0).max(1.0);
                let p = ((ms - s.draw.0) / span).clamp(0.0, 1.0) as f32;
                return (PenAt::Draw { at: i, p }, opacity);
            }
        }
        (PenAt::Rest, opacity)
    }
}

/// How long Claude takes to draw one thing, at its own pace.
fn draw_ms(what: What, text: &str) -> f64 {
    match what {
        What::Shape(
            ShapeKind::Rect
            | ShapeKind::Ellipse
            | ShapeKind::Diamond
            | ShapeKind::Cylinder
            | ShapeKind::Parallelogram
            | ShapeKind::Hexagon,
        ) => 680.0,
        What::Shape(ShapeKind::Text) => (40.0 * text.chars().count() as f64).clamp(260.0, 720.0),
        What::Shape(ShapeKind::Image) => 480.0,
        What::Link | What::Note | What::View | What::Doc => 520.0,
    }
}

/// A session's run: its status, and since when it's been running.
#[derive(Debug, Clone, Copy)]
struct Run {
    status: SessionStatus,
    since: Option<Instant>,
}

/// A message running from one session to another (MOTION-044).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub from: String,
    pub to: String,
    /// When it sets off: later than now for one queued behind another.
    pub at: Instant,
    /// The first between them: the line between them draws in behind it.
    pub opens: bool,
}

/// RAIL-110: a ticket leaving a rail along an arrow: moved on, or a copy
/// made of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Transit {
    /// The ticket that arrives (a copy's own id).
    pub ticket: String,
    pub from_rail: String,
    pub to_rail: String,
    /// The arrow it rides.
    pub link: String,
    /// A copy: the original stays where it was, so nothing folds there.
    pub copy: bool,
    /// When it sets off.
    pub at: Instant,
    pub ride_ms: f64,
    /// Where its chip was on the rail it left (the rail's units), which
    /// folds from there into its place's bead; None when it was a bead
    /// already, or the rail wasn't drawn.
    pub from: Option<Rect>,
}

/// Where a ticket in transit is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Leg {
    /// Its chip folding to its pill where it was, 0…1 (0 while it waits
    /// to set off).
    Fold(f32),
    /// Its pill along the arrow, 0…1 (linear).
    Ride(f32),
    /// Unfolding into its chip in the next rail, 0…1.
    Unfold(f32),
}

impl Transit {
    fn fold_ms(&self) -> f64 {
        if self.copy { 0.0 } else { FOLD_MS }
    }

    fn end_ms(&self) -> f64 {
        self.fold_ms() + self.ride_ms + UNFOLD_MS
    }

    /// Where it is at `now`; None once it has arrived.
    pub fn leg(&self, now: Instant) -> Option<Leg> {
        if now < self.at {
            return Some(Leg::Fold(0.0));
        }
        let ms = since(self.at, now);
        let fold = self.fold_ms();
        if ms < fold {
            Some(Leg::Fold((ms / fold) as f32))
        } else if ms < fold + self.ride_ms {
            Some(Leg::Ride(((ms - fold) / self.ride_ms) as f32))
        } else if ms < self.end_ms() {
            Some(Leg::Unfold(((ms - fold - self.ride_ms) / UNFOLD_MS) as f32))
        } else {
            None
        }
    }

    /// Milliseconds since its fold ended (negative before), for its place
    /// fading in on the rail it left (RAIL-111).
    pub fn since_fold(&self, now: Instant) -> f64 {
        if now < self.at {
            return -self.fold_ms();
        }
        since(self.at, now) - self.fold_ms()
    }
}

/// RAIL-207: where a rail draws one of its tickets, in the rail's units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Spot {
    /// Its chip in a station.
    Chip(Rect),
    /// Its bead in the Finished row: solid, or dashed once it moved on.
    Bead(Rect),
}

/// RAIL-207: what a rail drew, as the canvas laid it out for a board.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RailSpots {
    /// The width its stations were laid out at: a resize, or RAIL-206's
    /// widening, reflows them with no glide (RAIL-028).
    pub width: f64,
    pub spots: HashMap<String, Spot>,
    /// RAIL-025: how many tickets each of the status bar's parts has, in
    /// the bar's order: finished, checking, working, needs you, up next.
    pub counts: [usize; 5],
}

impl RailSpots {
    /// What `rail` draws as `layout` lays it out.
    pub fn of(layout: &Layout, rail: &BoardRail, tickets: &Tickets<'_>) -> Self {
        let mut spots: HashMap<String, Spot> = layout
            .slots
            .iter()
            .map(|s| (s.id.clone(), Spot::Chip(s.rect)))
            .collect();
        if let Some(row) = &layout.finished {
            spots.extend(row.beads.iter().map(|b| (b.id.clone(), Spot::Bead(b.rect))));
        }
        let c = outputs::footer_counts(rail, tickets);
        Self {
            width: layout.width,
            spots,
            counts: [c.finished, c.checking, c.running, c.need_you, c.waiting],
        }
    }
}

/// RAIL-025: the status bar's parts, in its order.
const BAR_PARTS: [StatusPart; 5] = [
    StatusPart::Finished,
    StatusPart::Checking,
    StatusPart::Working,
    StatusPart::NeedsYou,
    StatusPart::UpNext,
];

/// RAIL-025: where each of the status bar's five parts starts and how wide
/// it is, in a bar `room` wide: the parts with tickets as RAIL-025 sizes
/// them, those without none wide where they'd start, so a part coming or
/// going eases from or to nothing. None with no tickets: no bar.
pub fn bar_spans(counts: [usize; 5], room: f64) -> Option<[(f64, f64); 5]> {
    let parts: Vec<(StatusPart, usize)> = BAR_PARTS.into_iter().zip(counts).filter(|&(_, n)| n > 0).collect();
    let widths = outputs::status_widths(&parts, room);
    if widths.is_empty() {
        return None;
    }
    let mut spans = [(0.0, 0.0); 5];
    let (mut x, mut drawn) = (0.0, widths.into_iter());
    for (span, n) in spans.iter_mut().zip(counts) {
        if n == 0 {
            *span = (x, 0.0);
            continue;
        }
        let w = drawn.next().unwrap_or(0.0);
        *span = (x, w);
        x += w + outputs::STATUS_GAP;
    }
    Some(spans)
}

/// RAIL-207: how a ticket moves on its rail.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Move {
    /// To its next station, or along its station as it reflows, from
    /// where its chip was drawn.
    Glide(Rect),
    /// From its chip into its bead in the Finished row.
    Fold(Rect),
    /// Added: fading in where it lands.
    Enter,
}

#[derive(Debug, Clone, Copy)]
struct RailMove {
    kind: Move,
    at: Instant,
}

/// RAIL-207: where a ticket is in its move on its rail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RailStep {
    /// Gliding from `from` into its slot, 0…1 eased out.
    Glide { from: Rect, e: f32 },
    /// Folding from its chip at `from` into its bead, 0…1 linear.
    Fold { from: Rect, p: f32 },
    /// Fading in where it landed, 0…1 eased out.
    Enter(f32),
}

impl RailMove {
    fn step(&self, now: Instant) -> Option<RailStep> {
        let ms = since(self.at, now);
        let part = |of: f64| (ms < of).then(|| (ms / of) as f32);
        let ease = crate::theme::motion::ease_out;
        match self.kind {
            Move::Glide(from) => part(GLIDE_MS).map(|p| RailStep::Glide { from, e: ease(p) }),
            Move::Fold(from) => part(FINISH_MS).map(|p| RailStep::Fold { from, p }),
            Move::Enter => part(ENTER_MS).map(|p| RailStep::Enter(ease(p))),
        }
    }
}

/// RAIL-207: a rail's status bar easing from one set of widths to the
/// next, in a bar `room` wide.
#[derive(Debug, Clone, Copy)]
struct BarEase {
    room: f64,
    from: [(f64, f64); 5],
    to: [(f64, f64); 5],
    at: Instant,
}

impl BarEase {
    fn at(&self, now: Instant) -> Option<[(f64, f64); 5]> {
        let p = since(self.at, now) / BAR_MS;
        if p >= 1.0 {
            return None;
        }
        let e = f64::from(crate::theme::motion::ease_out(p as f32));
        let mut out = self.to;
        for ((o, a), b) in out.iter_mut().zip(self.from).zip(self.to) {
            *o = (a.0 + (b.0 - a.0) * e, a.1 + (b.1 - a.1) * e);
        }
        Some(out)
    }
}

/// RAIL-207: a fold into a bead at `p` (0…1 of its 300 ms): how much of
/// the chip's title (with its mark and perforation) still shows, gone in
/// the first 120 ms, and how far the bead itself has come in, over the
/// last 90 ms.
pub fn fold_at(p: f32) -> (f32, f32) {
    let title = (1.0 - f64::from(p) * FINISH_MS / FINISH_TITLE_MS).max(0.0) as f32;
    (title, ((p - 0.7) / 0.3).clamp(0.0, 1.0))
}

/// A rect `e` of the way from `a` to `b`.
pub fn lerp_rect(a: Rect, b: Rect, e: f64) -> Rect {
    let mix = |p: f64, q: f64| p + (q - p) * e;
    Rect {
        x: mix(a.x, b.x),
        y: mix(a.y, b.y),
        w: mix(a.w, b.w),
        h: mix(a.h, b.h),
    }
}

/// RAIL-199: what stays lit while the pointer is on `focus`'s chip or
/// bead, or its chip is lifted: it, the unmet needs it waits on (a done
/// one waits on nothing), and the tickets not yet done that need it.
pub fn lit(tickets: &Tickets<'_>, focus: &BoardTicket) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::from([focus.id.clone()]);
    if focus.status != TicketStatus::Done {
        out.extend(order::unmet_needs(tickets, focus).into_iter().map(|t| t.id.clone()));
    }
    out.extend(
        tickets
            .all()
            .iter()
            .filter(|t| t.status != TicketStatus::Done && t.needs.iter().any(|n| n == &focus.id))
            .map(|t| t.id.clone()),
    );
    out
}

/// RAIL-199: a chip or bead easing between lit and dimmed.
#[derive(Debug, Clone, Copy)]
struct Fade {
    from: f32,
    to: f32,
    at: Instant,
}

impl Fade {
    fn level(&self, now: Instant) -> f32 {
        if self.done(now) {
            return self.to;
        }
        let p = (since(self.at, now) / LIGHT_MS) as f32;
        self.from + (self.to - self.from) * crate::theme::motion::ease_out(p)
    }

    fn done(&self, now: Instant) -> bool {
        since(self.at, now) >= LIGHT_MS
    }
}

/// RAIL-199: how lit each chip and bead on the rails is, by its rail and
/// its key (a ticket's id, or a prepared chip's).
#[derive(Default)]
pub struct Lights {
    fades: HashMap<(String, String), Fade>,
}

impl Lights {
    /// How lit `key` on `rail` is at `now`, easing over 120 ms to `to`
    /// (1, or [`DIM`]) when that's new; straight there when `instant`
    /// (reduced motion). Also whether it's still easing.
    pub fn level(&mut self, rail: &str, key: &str, to: f32, now: Instant, instant: bool) -> (f32, bool) {
        let id = (rail.to_owned(), key.to_owned());
        let current = self.fades.get(&id).map_or(1.0, |f| f.level(now));
        match self.fades.get(&id) {
            Some(f) if f.to == to && !instant => {
                if f.done(now) && to >= 1.0 {
                    self.fades.remove(&id);
                    return (1.0, false);
                }
                (f.level(now), !f.done(now))
            }
            None if to >= 1.0 => (1.0, false),
            _ if instant => {
                if to >= 1.0 {
                    self.fades.remove(&id);
                } else {
                    let at = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
                    self.fades.insert(id, Fade { from: to, to, at });
                }
                (to, false)
            }
            _ => {
                self.fades.insert(
                    id,
                    Fade {
                        from: current,
                        to,
                        at: now,
                    },
                );
                (current, true)
            }
        }
    }

    /// How lit `key` on `rail` is at `now`, as it was last drawn.
    pub fn current(&self, rail: &str, key: &str, now: Instant) -> f32 {
        self.fades
            .get(&(rail.to_owned(), key.to_owned()))
            .map_or(1.0, |f| f.level(now))
    }

    /// Forgets a rail's chips whose fades are over, but those still dim:
    /// a ticket that left a rail while dimmed doesn't keep its fade.
    pub fn tidy(&mut self, rail: &str, drawn: &HashSet<String>) {
        self.fades.retain(|(r, key), _| r != rail || drawn.contains(key));
    }
}

/// RAIL-207: each working chip's live step as last drawn, by its ticket:
/// the rail it was on, the step, and since when it has said that.
#[derive(Default)]
pub struct StepFades {
    seen: HashMap<String, (String, String, Instant)>,
}

impl StepFades {
    /// How far `text`, ticket `id`'s live step on `rail` at `now`, has
    /// faded in (0…1, eased out), and whether it still is. One seen for
    /// the first time, or on another rail, is in already: only a change
    /// fades in. At once when `instant` (reduced motion).
    pub fn at(&mut self, rail: &str, id: &str, text: &str, now: Instant, instant: bool) -> (f32, bool) {
        let long_ago = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        let since_at = if let Some((on, was, at)) = self.seen.get_mut(id) {
            if on != rail {
                (*on, *was, *at) = (rail.to_owned(), text.to_owned(), long_ago);
            } else if was != text {
                (*was, *at) = (text.to_owned(), now);
            }
            *at
        } else {
            self.seen
                .insert(id.to_owned(), (rail.to_owned(), text.to_owned(), long_ago));
            long_ago
        };
        let p = since(since_at, now) / STEP_MS;
        if instant || p >= 1.0 {
            return (1.0, false);
        }
        (crate::theme::motion::ease_out(p as f32), true)
    }

    /// Forgets a rail's chips that weren't drawn working: one that works
    /// again later starts with its step in.
    pub fn tidy(&mut self, rail: &str, drawn: &HashSet<String>) {
        self.seen.retain(|id, (on, _, _)| on != rail || drawn.contains(id));
    }
}

/// Something new from Claude, waiting to be put in its session's drawing.
struct New {
    id: String,
    what: What,
    created_at: f64,
    text: String,
}

/// The board's moments.
#[derive(Default)]
pub struct Moments {
    /// Seen a board yet: what's on the first one was already there.
    seeded: bool,
    known: HashSet<String>,
    pops: HashMap<String, Instant>,
    /// Made by hand: no pop when it comes in (it may come in later, from the store).
    hushed: HashSet<String>,
    runs: HashMap<String, Run>,
    lifts: HashMap<String, Instant>,
    rings: HashMap<String, Instant>,
    pulses: HashMap<String, Instant>,
    /// Scheduled actions' runs that just came out beside their tile
    /// (SCHED-037), and goals' sessions that were just checked in on (GOAL-035).
    starts: HashMap<String, Instant>,
    /// How many check-ins each goal has had, to see a new one.
    check_ins: HashMap<String, u32>,
    pub drawings: Vec<Drawing>,
    /// Messages between sessions seen so far, and the pairs that talked.
    talks: HashSet<String>,
    pairs: HashSet<(String, String)>,
    messages: Vec<Message>,
    /// RAIL-110: the rail each ticket was on in the board seen last (none
    /// before the first), and the tickets in transit.
    ticket_rails: Option<HashMap<String, String>>,
    transits: Vec<Transit>,
    /// RAIL-207: what each rail drew in the board seen last (none before
    /// the first), tickets' moves on their rails by (rail, ticket), and
    /// status bars easing. Unlike the rest, these don't keep the board
    /// drawing: a rail asks for frames while one of its moves is on screen.
    rail_spots: Option<HashMap<String, RailSpots>>,
    rail_moves: HashMap<(String, String), RailMove>,
    bars: HashMap<String, BarEase>,
    /// TICKET-027: tickets carried to a rail by hand, which glide into
    /// their place themselves rather than fade in.
    carried_to: HashMap<String, String>,
}

impl Moments {
    /// Forgets the board: the next one's things were already there.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Takes in the board as rebuilt. `now_ms` is the wall clock things are
    /// stamped with; `still` (parity shots, reduced motion) notes what's
    /// there without marking anything; `rect_of` finds a node's box.
    pub fn observe(
        &mut self,
        board: &BoardSnapshot,
        now: Instant,
        now_ms: f64,
        still: bool,
        rect_of: &dyn Fn(&str) -> Option<Rect>,
    ) {
        let mut ids: HashSet<String> = HashSet::new();
        ids.extend(board.cards.iter().map(|c| c.node.session_id.clone()));
        ids.extend(board.shapes.iter().map(|s| s.id.clone()));
        ids.extend(board.links.iter().map(|l| l.id.clone()));
        ids.extend(board.notes.iter().map(|n| n.id.clone()));
        ids.extend(board.views.iter().map(|v| v.id.clone()));
        ids.extend(board.docs.iter().map(|d| d.id.clone()));
        ids.extend(board.consultants.iter().map(|c| c.id.clone()));
        let first = !self.seeded;
        self.seeded = true;
        if !first && !still {
            self.arrivals(board, &ids, now, now_ms, rect_of);
            // GOAL-035: a light runs from a goal to its session at a check-in.
            for goal in &board.goals {
                if self.check_ins.get(&goal.id).is_some_and(|n| *n < goal.check_ins) {
                    self.starts.insert(goal.session_id.clone(), now);
                }
            }
            // SCHED-037: a light runs from a tile to its new run.
            for card in &board.cards {
                let id = &card.node.session_id;
                let tiled = card
                    .node
                    .run_of
                    .as_ref()
                    .is_some_and(|r| board.tiles.iter().any(|t| &t.id == r));
                if tiled && !self.known.contains(id) {
                    self.starts.insert(id.clone(), now);
                }
            }
        }
        self.known = ids;
        self.check_ins = board.goals.iter().map(|g| (g.id.clone(), g.check_ins)).collect();
        self.statuses(board, now, first || still);
        self.talks(board, now, now_ms, first || still);
    }

    /// MOTION-044: a message one session just sent another runs from its
    /// card to the other's. Only ones sent in the last 15s: older ones were
    /// there before (a board opened later, a transcript read late).
    fn talks(&mut self, board: &BoardSnapshot, now: Instant, now_ms: f64, still: bool) {
        for talk in &board.talks {
            let pair = if talk.from < talk.to {
                (talk.from.clone(), talk.to.clone())
            } else {
                (talk.to.clone(), talk.from.clone())
            };
            let opens = self.pairs.insert(pair.clone());
            if !self.talks.insert(talk.id.clone())
                || still
                || (now_ms - talk.at).abs() >= FRESH_MS
                || self.messages.len() >= MAX_MESSAGES
            {
                continue;
            }
            // One after another between the same two, after any still running.
            let at = self
                .messages
                .iter()
                .filter(|m| (m.from == pair.0 && m.to == pair.1) || (m.from == pair.1 && m.to == pair.0))
                .map(|m| m.at + Duration::from_millis(MESSAGE_GAP_MS))
                .max()
                .map_or(now, |next| next.max(now));
            self.messages.push(Message {
                from: talk.from.clone(),
                to: talk.to.clone(),
                at,
                opens,
            });
        }
    }

    fn arrivals(
        &mut self,
        board: &BoardSnapshot,
        ids: &HashSet<String>,
        now: Instant,
        now_ms: f64,
        rect_of: &dyn Fn(&str) -> Option<Rect>,
    ) {
        let fresh = |created_at: f64| (now_ms - created_at).abs() < FRESH_MS;
        let mut batches: Vec<(String, Vec<New>)> = Vec::new();
        let mut add = |session: &str, new: New| match batches.iter_mut().find(|(s, _)| s == session) {
            Some((_, items)) => items.push(new),
            None => batches.push((session.to_owned(), vec![new])),
        };
        let mut pops: Vec<String> = Vec::new();
        let is_new = |id: &str| ids.contains(id) && !self.known.contains(id);
        for s in board.shapes.iter().filter(|s| is_new(&s.id)) {
            match &s.by {
                Some(by) if fresh(s.created_at) => add(
                    by,
                    New {
                        id: s.id.clone(),
                        what: What::Shape(s.kind),
                        created_at: s.created_at,
                        text: s.text.clone(),
                    },
                ),
                _ => pops.push(s.id.clone()),
            }
        }
        // A link the user drew is drawn by their hand; one Claude drew is drawn.
        for l in board.links.iter().filter(|l| is_new(&l.id)) {
            if let Some(by) = &l.by
                && fresh(l.created_at)
            {
                add(
                    by,
                    New {
                        id: l.id.clone(),
                        what: What::Link,
                        created_at: l.created_at,
                        text: String::new(),
                    },
                );
            }
        }
        for n in board.notes.iter().filter(|n| is_new(&n.id)) {
            match &n.from {
                Some(from) if fresh(n.created_at) => add(
                    from,
                    New {
                        id: n.id.clone(),
                        what: What::Note,
                        created_at: n.created_at,
                        text: String::new(),
                    },
                ),
                _ => pops.push(n.id.clone()),
            }
        }
        for v in board.views.iter().filter(|v| is_new(&v.id)) {
            match &v.from {
                Some(from) if fresh(v.created_at) => add(
                    from,
                    New {
                        id: v.id.clone(),
                        what: What::View,
                        created_at: v.created_at,
                        text: String::new(),
                    },
                ),
                // A live page can't scale with its card (D3): one pops only before it has a page.
                _ if v.version == 0 => pops.push(v.id.clone()),
                _ => {}
            }
        }
        // DOC-026: a doc a session put up is put down as a note is; any
        // other pops in.
        for d in board.docs.iter().filter(|d| is_new(&d.id)) {
            match &d.from {
                Some(from) if fresh(d.created_at) => add(
                    from,
                    New {
                        id: d.id.clone(),
                        what: What::Doc,
                        created_at: d.created_at,
                        text: String::new(),
                    },
                ),
                _ => pops.push(d.id.clone()),
            }
        }
        for c in board
            .cards
            .iter()
            .filter(|c| !c.node.archived && is_new(&c.node.session_id))
        {
            pops.push(c.node.session_id.clone());
        }
        // CONS-055: a consultant's card pops in as a card does.
        pops.extend(board.consultants.iter().filter(|c| is_new(&c.id)).map(|c| c.id.clone()));
        for (session, mut items) in batches {
            if items.len() > MAX_DRAWN {
                pops.extend(items.into_iter().filter(|n| n.what != What::Link).map(|n| n.id));
                continue;
            }
            // Oldest first; things before the links that join them.
            items.sort_by(|a, b| {
                a.created_at
                    .partial_cmp(&b.created_at)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then((a.what == What::Link).cmp(&(b.what == What::Link)))
            });
            let card = board.cards.iter().find(|c| c.node.session_id == session);
            let title = card.map_or_else(
                || {
                    board
                        .notes
                        .iter()
                        .find(|n| n.from.as_deref() == Some(session.as_str()))
                        .and_then(|n| n.from_title.clone())
                        .unwrap_or_else(|| "Claude".to_owned())
                },
                present::title,
            );
            let origin = card
                .filter(|c| !c.node.archived)
                .and_then(|c| rect_of(&c.node.session_id))
                .map(|r| Point {
                    x: r.x + 24.0,
                    y: r.y + 20.0,
                });
            self.draw(&session, title, origin, items, now);
        }
        let crowd = pops.len() > MAX_POPS;
        for id in pops {
            if !self.hushed.remove(&id) && !crowd {
                self.pops.insert(id, now);
            }
        }
    }

    /// Puts things in `session`'s drawing: after what it's drawing now, or
    /// in a new one from its card.
    fn draw(&mut self, session: &str, title: String, origin: Option<Point>, items: Vec<New>, now: Instant) {
        let pace: f64 = items
            .iter()
            .enumerate()
            .map(|(i, n)| if i == 0 { FIRST_TRAVEL_MS } else { TRAVEL_MS } + draw_ms(n.what, &n.text))
            .sum();
        let k = (BUDGET_MS / pace.max(1.0)).clamp(FASTEST, 1.0);
        let running = self
            .drawings
            .iter()
            .position(|d| d.session == session && d.ms(now) < d.end_ms());
        let (index, mut at, mut first) = match running {
            Some(i) => {
                let d = &self.drawings[i];
                let last = d.steps.last().map_or(0.0, |s| s.draw.1);
                (i, last.max(d.ms(now)), false)
            }
            None => {
                self.drawings.retain(|d| d.session != session);
                self.drawings.push(Drawing {
                    session: session.to_owned(),
                    title,
                    origin,
                    start: now,
                    steps: Vec::new(),
                });
                (self.drawings.len() - 1, 0.0, true)
            }
        };
        let drawing = &mut self.drawings[index];
        for n in items {
            let travel = k * if first { FIRST_TRAVEL_MS } else { TRAVEL_MS };
            first = false;
            let draw = k * draw_ms(n.what, &n.text);
            drawing.steps.push(Step {
                id: n.id,
                what: n.what,
                travel: (at, at + travel),
                draw: (at + travel, at + travel + draw),
            });
            at += travel + draw;
        }
    }

    fn statuses(&mut self, board: &BoardSnapshot, now: Instant, still: bool) {
        let mut seen = HashSet::new();
        for card in board.cards.iter().filter(|c| !c.node.archived) {
            let id = &card.node.session_id;
            seen.insert(id.clone());
            let status = card.status;
            let Some(run) = self.runs.get(id).copied() else {
                let since = (status != SessionStatus::Done).then_some(now);
                self.runs.insert(id.clone(), Run { status, since });
                continue;
            };
            if run.status == status {
                continue;
            }
            let ran = run.since.is_some_and(|s| now.duration_since(s) >= LONG_RUN);
            if !still {
                match (run.status, status) {
                    (SessionStatus::Working, SessionStatus::Waiting) => {
                        self.lifts.insert(id.clone(), now);
                    }
                    (_, SessionStatus::Done) => {
                        if ran && !present::is_expanded(card) {
                            self.rings.insert(id.clone(), now);
                        }
                        self.pulses.insert(id.clone(), now);
                    }
                    _ => {}
                }
            }
            let since = match status {
                SessionStatus::Done => None,
                _ => run.since.or(Some(now)),
            };
            self.runs.insert(id.clone(), Run { status, since });
        }
        self.runs.retain(|id, _| seen.contains(id));
    }

    /// Something the user is making by hand, which shows as they make it:
    /// no pop (a shape drawn corner to corner, a sheet dragged off the pad).
    pub fn hush(&mut self, id: &str) {
        if self.pops.remove(id).is_none() && !self.known.contains(id) {
            self.hushed.insert(id.to_owned());
        }
    }

    /// Drops what's over.
    pub fn tick(&mut self, now: Instant) {
        let within = |at: &Instant, ms: f64| since(*at, now) < ms;
        self.pops.retain(|_, at| within(at, POP_MS));
        self.lifts.retain(|_, at| within(at, LIFT_MS));
        self.rings.retain(|_, at| within(at, RING_MS));
        self.pulses.retain(|_, at| within(at, PULSE_MS));
        self.starts.retain(|_, at| within(at, PULSE_MS));
        self.messages.retain(|m| within(&m.at, PULSE_MS));
        self.drawings.retain(|d| d.ms(now) < d.end_ms());
        self.transits.retain(|t| t.leg(now).is_some());
        self.rail_moves.retain(|_, m| m.step(now).is_some());
        self.bars.retain(|_, b| b.at(now).is_some());
    }

    /// Something is moving: the board wants the next frame.
    pub fn active(&self) -> bool {
        !(self.pops.is_empty()
            && self.lifts.is_empty()
            && self.rings.is_empty()
            && self.pulses.is_empty()
            && self.starts.is_empty()
            && self.messages.is_empty()
            && self.drawings.is_empty()
            && self.transits.is_empty())
    }

    /// RAIL-110: tickets that left a rail along an arrow since the board
    /// seen last: one whose rail changed, or a new copy, where an arrow
    /// runs from the rail it (or its original) was on to the one it's on.
    /// With no arrow between them it just appears (RAIL-113), and what was
    /// already there when the board opened stays put. `link_len` is how
    /// long an arrow is drawn, in board units.
    pub fn observe_transits(
        &mut self,
        board: &BoardSnapshot,
        now: Instant,
        still: bool,
        link_len: &dyn Fn(&str) -> Option<f64>,
    ) {
        let rails: HashMap<String, String> = board.tickets.iter().map(|t| (t.id.clone(), t.rail.clone())).collect();
        let Some(before) = self.ticket_rails.replace(rails) else {
            return;
        };
        if still {
            return;
        }
        for ticket in &board.tickets {
            let left = match before.get(&ticket.id) {
                Some(old) => (old != &ticket.rail).then(|| (old.clone(), false)),
                None => ticket
                    .copied_from
                    .as_deref()
                    .and_then(|o| board.tickets.iter().find(|t| t.id == o))
                    .map(|o| (o.rail.clone(), true)),
            };
            let Some((from, copy)) = left.filter(|(from, _)| from != &ticket.rail) else {
                continue;
            };
            let Some(link) = board.links.iter().find(|l| {
                l.from.node.as_deref() == Some(from.as_str()) && l.to.node.as_deref() == Some(ticket.rail.as_str())
            }) else {
                continue;
            };
            let ride_ms = (link_len(&link.id).unwrap_or(0.0) * 1.1).clamp(RIDE_MIN_MS, RIDE_MAX_MS);
            let at = self
                .transits
                .iter()
                .filter(|t| t.from_rail == from)
                .map(|t| t.at + Duration::from_millis(TRANSIT_GAP_MS))
                .max()
                .map_or(now, |next| next.max(now));
            self.transits.retain(|t| t.ticket != ticket.id);
            self.transits.push(Transit {
                ticket: ticket.id.clone(),
                from_rail: from,
                to_rail: ticket.rail.clone(),
                link: link.id.clone(),
                copy,
                at,
                ride_ms,
                from: None,
            });
        }
    }

    /// TICKET-027: a ticket the user carried to `rail` by hand, which
    /// glides there itself: it doesn't ride an arrow (RAIL-110).
    pub fn carried(&mut self, ticket: &str, rail: &str) {
        if let Some(rails) = self.ticket_rails.as_mut() {
            rails.insert(ticket.to_owned(), rail.to_owned());
        }
        self.transits.retain(|t| t.ticket != ticket);
        self.carried_to.insert(ticket.to_owned(), rail.to_owned());
    }

    /// RAIL-207: takes in where each rail draws its tickets now (after
    /// [`Self::observe_transits`]), against the board seen last:
    /// - a chip whose place in its rail changed glides there from where it
    ///   was (or, mid-glide, from where it's drawn), unless the rail was
    ///   laid out at another width (a resize, RAIL-206);
    /// - a chip that became a bead folds into it: a ticket that finished,
    ///   or one that moved on with no arrow; one riding an arrow folds as
    ///   RAIL-111 says, from where its chip was;
    /// - a ticket new on a rail that was there fades in where it lands,
    ///   but not one riding an arrow in (it unfolds, RAIL-110) or carried
    ///   there by hand (TICKET-027), nor a crowd at once;
    /// - a status bar whose counts changed eases to its new widths.
    ///
    /// `still` (parity shots, reduced motion) moves nothing.
    pub fn observe_rails(&mut self, rails: HashMap<String, RailSpots>, now: Instant, still: bool) {
        let Some(before) = self.rail_spots.replace(rails) else {
            return;
        };
        if still {
            self.rail_moves.clear();
            self.bars.clear();
            return;
        }
        let Some(after) = self.rail_spots.as_ref() else {
            return;
        };
        // TICKET-027: one carried by hand glides itself from where it was
        // let go: nothing folds where it was, or fades in where it lands.
        let carried = self.carried_to.clone();
        let mut landed: Vec<String> = Vec::new();
        let mut enters: Vec<(String, String)> = Vec::new();
        for (rail, drawn) in after {
            let Some(was) = before.get(rail) else { continue };
            let same_width = (was.width - drawn.width).abs() < 0.5;
            for (id, spot) in &drawn.spots {
                let key = (rail.clone(), id.clone());
                let kind = match (was.spots.get(id), spot) {
                    // Beads glide too, as the Finished row makes room.
                    (Some(Spot::Chip(a)), Spot::Chip(b)) | (Some(Spot::Bead(a)), Spot::Bead(b))
                        if a != b && same_width =>
                    {
                        // Mid-glide, from where it's drawn now.
                        let from = match self.rail_moves.get(&key).and_then(|m| m.step(now)) {
                            Some(RailStep::Glide { from, e }) => lerp_rect(from, *a, f64::from(e)),
                            _ => *a,
                        };
                        Some(Move::Glide(from))
                    }
                    (Some(Spot::Chip(_)), Spot::Bead(_)) if carried.contains_key(id) => None,
                    (Some(Spot::Chip(a)), Spot::Bead(_)) => {
                        let riding = self
                            .transits
                            .iter_mut()
                            .find(|t| &t.ticket == id && &t.from_rail == rail && !t.copy);
                        match riding {
                            Some(t) => {
                                t.from = Some(*a);
                                None
                            }
                            None => Some(Move::Fold(*a)),
                        }
                    }
                    (Some(Spot::Bead(_)), Spot::Chip(_)) => Some(Move::Enter),
                    (None, _) => {
                        let riding = self.transits.iter().any(|t| &t.ticket == id && &t.to_rail == rail);
                        let by_hand = carried.get(id) == Some(rail);
                        if by_hand {
                            landed.push(id.clone());
                        } else if !riding {
                            enters.push(key.clone());
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(kind) = kind {
                    self.rail_moves.insert(key, RailMove { kind, at: now });
                }
            }
            // RAIL-025: the bar eases from where it's drawn to its new widths.
            let room = drawn.width - 2.0 * nodus_board::rails::stations::PAD;
            if was.counts == drawn.counts {
                continue;
            }
            let to = bar_spans(drawn.counts, room);
            let from = match self.bars.get(rail) {
                Some(b) if (b.room - room).abs() < 0.5 => b.at(now).or(Some(b.to)),
                _ => bar_spans(was.counts, room),
            };
            match (from, to) {
                (Some(from), Some(to)) if same_width => {
                    self.bars.insert(
                        rail.clone(),
                        BarEase {
                            room,
                            from,
                            to,
                            at: now,
                        },
                    );
                }
                _ => {
                    self.bars.remove(rail);
                }
            }
        }
        if enters.len() <= MAX_POPS {
            for key in enters {
                self.rail_moves.insert(
                    key,
                    RailMove {
                        kind: Move::Enter,
                        at: now,
                    },
                );
            }
        }
        for id in landed {
            self.carried_to.remove(&id);
        }
        // Moves on rails that are gone, or of tickets gone from them.
        self.rail_moves
            .retain(|(rail, id), _| after.get(rail).is_some_and(|r| r.spots.contains_key(id)));
    }

    /// RAIL-207: where `ticket` is in its move on `rail`; None once it's
    /// simply in its place.
    pub fn rail_step(&self, rail: &str, ticket: &str, now: Instant) -> Option<RailStep> {
        self.rail_moves
            .get(&(rail.to_owned(), ticket.to_owned()))
            .and_then(|m| m.step(now))
    }

    /// RAIL-207: a rail's status bar's spans while they ease, in a bar
    /// `room` wide; None once they're where its counts put them, or while
    /// it's drawn at another width (resized mid-ease).
    pub fn bar(&self, rail: &str, room: f64, now: Instant) -> Option<[(f64, f64); 5]> {
        self.bars
            .get(rail)
            .filter(|b| (b.room - room).abs() < 0.5)
            .and_then(|b| b.at(now))
    }

    /// RAIL-110: the ticket's transit, while it's under way.
    pub fn transit(&self, ticket: &str) -> Option<&Transit> {
        self.transits.iter().find(|t| t.ticket == ticket)
    }

    /// RAIL-112: the tickets in transit and where each is.
    pub fn transits(&self, now: Instant) -> impl Iterator<Item = (&Transit, Leg)> {
        self.transits.iter().filter_map(move |t| t.leg(now).map(|l| (t, l)))
    }

    /// Where `id` is in its arrival; None once it's simply there.
    pub fn arrival(&self, id: &str, now: Instant) -> Option<Arrival> {
        for d in &self.drawings {
            if let Some(s) = d.steps.iter().find(|s| s.id == id) {
                let ms = d.ms(now);
                if ms < s.draw.0 {
                    return Some(Arrival::Waiting);
                }
                if ms < s.draw.1 {
                    let p = (ms - s.draw.0) / (s.draw.1 - s.draw.0).max(1.0);
                    return Some(Arrival::Drawing(p as f32));
                }
                return None;
            }
        }
        let at = self.pops.get(id)?;
        let p = since(*at, now) / POP_MS;
        (p < 1.0).then_some(Arrival::Pop(p as f32))
    }

    /// How far a card is raised (board units, up negative): a quick raise,
    /// then down on the spring (MOTION-013).
    pub fn lift(&self, id: &str, now: Instant) -> f32 {
        let Some(at) = self.lifts.get(id) else { return 0.0 };
        let t = (since(*at, now) / LIFT_MS) as f32;
        lift_at(t)
    }

    /// The ring round a card whose long run just finished: 0…1 through it.
    pub fn ring(&self, id: &str, now: Instant) -> Option<f32> {
        let at = self.rings.get(id)?;
        let t = since(*at, now) / RING_MS;
        (t < 1.0).then_some(t as f32)
    }

    /// The pulse from a session that just finished up its lineage edges, in
    /// ms since it set off.
    pub fn pulse(&self, child: &str, now: Instant) -> Option<f64> {
        let at = self.pulses.get(child)?;
        let ms = since(*at, now);
        (ms < PULSE_MS).then_some(ms)
    }

    /// The light from a tile to the run that just came out beside it, in ms
    /// since it set off (SCHED-037).
    pub fn start(&self, run: &str, now: Instant) -> Option<f64> {
        let at = self.starts.get(run)?;
        let ms = since(*at, now);
        (ms < PULSE_MS).then_some(ms)
    }

    /// The messages running between sessions now (MOTION-044), each with
    /// the ms since it set off.
    pub fn messages(&self, now: Instant) -> impl Iterator<Item = (&Message, f64)> {
        self.messages
            .iter()
            .filter(move |m| m.at <= now)
            .map(move |m| (m, since(m.at, now)))
            .filter(|(_, ms)| *ms < PULSE_MS)
    }
}

/// Milliseconds from `at` to `now` on the moments' clock.
pub fn since(at: Instant, now: Instant) -> f64 {
    now.saturating_duration_since(at).as_secs_f64() * 1000.0
}

/// The lift at `t` (0…1): up in the first fifth on `--ease-out`, then back
/// down on `--ease-spring`, which overshoots below rest and settles.
pub fn lift_at(t: f32) -> f32 {
    use crate::theme::motion::{ease_out, ease_spring};
    if t >= 1.0 {
        0.0
    } else if t < 0.2 {
        -LIFT_UP * ease_out(t / 0.2)
    } else {
        -LIFT_UP * (1.0 - ease_spring((t - 0.2) / 0.8))
    }
}

/// The ring's turn (degrees) and opacity at `t` (0…1): once round, in over
/// the first 15%, out over the last 35%.
pub fn ring_at(t: f32) -> (f64, f32) {
    use crate::theme::motion::{ease_in_out, ease_out};
    let angle = 360.0 * f64::from(ease_in_out(t));
    let opacity = if t < 0.15 {
        ease_out(t / 0.15)
    } else if t > 0.65 {
        1.0 - ease_in_out((t - 0.65) / 0.35)
    } else {
        1.0
    };
    (angle, opacity)
}

/// A pop at `t` (0…1): scale (on the spring) and opacity.
pub fn pop_at(t: f32) -> (f32, f32) {
    use crate::theme::motion::{ease_out, ease_spring};
    (0.9 + 0.1 * ease_spring(t), ease_out((t / 0.6).min(1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::{BoardShape, InkColor};

    fn shape(id: &str, by: Option<&str>, created_at: f64) -> BoardShape {
        BoardShape {
            id: id.into(),
            kind: ShapeKind::Rect,
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 60.0,
            color: InkColor::Red,
            text: String::new(),
            image: None,
            by: by.map(str::to_owned),
            created_at,
            style: Default::default(),
            extra: serde_json::Map::new(),
        }
    }

    fn board(shapes: Vec<BoardShape>) -> BoardSnapshot {
        BoardSnapshot {
            project: nodus_domain::Project {
                id: "p".into(),
                name: "p".into(),
                repo_path: "/r".into(),
                color: nodus_domain::FolderColor::Blue,
                created_at: 0.0,
                opened_at: None,
                group_id: None,
                actions: None,
                focused: None,
                archived: None,
                server: None,
                worktrees: None,
                extra: serde_json::Map::new(),
            },
            cards: vec![],
            archive: Rect::default(),
            sections: vec![],
            notes: vec![],
            views: vec![],
            ink: vec![],
            shapes,
            links: vec![],
            groups: vec![],
            talks: vec![],
            tiles: vec![],
            goals: vec![],
            coordinator: None,
            rails: vec![],
            tickets: vec![],
            docs: vec![],
            consultants: vec![],
            consults: vec![],
            viewport: None,
            offline: false,
        }
    }

    #[test]
    fn what_was_there_first_doesnt_arrive() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe(&board(vec![shape("a", Some("s"), 1000.0)]), now, 1000.0, false, &|_| {
            None
        });
        assert_eq!(m.arrival("a", now), None);
        assert!(!m.active());
    }

    #[test]
    fn claude_draws_in_order_and_the_user_pops() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe(&board(vec![]), now, 1000.0, false, &|_| None);
        let next = board(vec![
            shape("one", Some("s"), 1000.0),
            shape("two", Some("s"), 1001.0),
            shape("mine", None, 1001.0),
            shape("old", Some("s"), -20_000.0),
        ]);
        m.observe(&next, now, 1002.0, false, &|_| None);
        assert_eq!(m.drawings.len(), 1);
        assert_eq!(m.arrival("one", now), Some(Arrival::Waiting));
        assert_eq!(m.arrival("two", now), Some(Arrival::Waiting));
        assert_eq!(m.arrival("mine", now), Some(Arrival::Pop(0.0)));
        // ⌘Z bringing back something Claude drew long ago pops.
        assert_eq!(m.arrival("old", now), Some(Arrival::Pop(0.0)));
        let d = &m.drawings[0];
        assert!(d.steps[0].draw.1 <= d.steps[1].travel.0);
        let mid = now + Duration::from_millis((d.steps[0].draw.0 + 10.0) as u64);
        assert!(matches!(m.arrival("one", mid), Some(Arrival::Drawing(_))));
        assert_eq!(m.arrival("two", mid), Some(Arrival::Waiting));
        let done = now + Duration::from_secs(10);
        m.tick(done);
        assert!(!m.active());
        assert_eq!(m.arrival("one", done), None);
    }

    #[test]
    fn doc_026_a_sessions_doc_is_put_down_and_the_users_pops() {
        let doc = |id: &str, from: Option<&str>| -> nodus_domain::BoardDoc {
            serde_json::from_value(serde_json::json!({
                "id": id, "path": format!("{id}.md"), "x": 0, "y": 0, "from": from, "createdAt": 1000,
            }))
            .unwrap()
        };
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe(&board(vec![]), now, 1000.0, false, &|_| None);
        let mut next = board(vec![]);
        next.docs = vec![doc("spec", Some("s")), doc("dropped", None)];
        m.observe(&next, now, 1002.0, false, &|_| None);
        assert_eq!(m.drawings.len(), 1);
        assert_eq!(m.drawings[0].steps[0].what, What::Doc);
        assert_eq!(m.arrival("spec", now), Some(Arrival::Waiting));
        assert_eq!(m.arrival("dropped", now), Some(Arrival::Pop(0.0)));
    }

    #[test]
    fn a_big_drawing_keeps_to_its_budget() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe(&board(vec![]), now, 0.0, false, &|_| None);
        let many: Vec<BoardShape> = (0..30)
            .map(|i| shape(&format!("s{i}"), Some("s"), f64::from(i)))
            .collect();
        m.observe(&board(many), now, 30.0, false, &|_| None);
        // 30 × (300 + 680) + 120 at its own pace; drawn at the fastest.
        let end = m.drawings[0].steps.last().map(|s| s.draw.1).unwrap_or_default();
        assert!((end - 29_520.0 * FASTEST).abs() < 1.0, "{end}");
        let too_many: Vec<BoardShape> = (0..50).map(|i| shape(&format!("t{i}"), Some("u"), 40.0)).collect();
        m.observe(&board(too_many), now, 40.0, false, &|_| None);
        assert!(m.drawings.iter().all(|d| d.session != "u"));
        // Fifty at once is a crowd: they just appear.
        assert_eq!(m.arrival("t0", now), None);
    }

    #[test]
    fn still_boards_mark_nothing() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe(&board(vec![]), now, 0.0, true, &|_| None);
        m.observe(&board(vec![shape("a", Some("s"), 0.0)]), now, 0.0, true, &|_| None);
        assert!(!m.active());
    }

    fn talk(id: &str, from: &str, to: &str, at: f64) -> nodus_domain::BoardTalk {
        nodus_domain::BoardTalk {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            at,
        }
    }

    #[test]
    fn a_message_runs_from_one_session_to_the_other() {
        let mut m = Moments::default();
        let now = Instant::now();
        let old = BoardSnapshot {
            talks: vec![talk("m0", "a", "b", 0.0)],
            ..board(vec![])
        };
        m.observe(&old, now, 100_000.0, false, &|_| None);
        assert_eq!(m.messages(now).count(), 0, "what was said before the board opened");
        let next = BoardSnapshot {
            talks: vec![
                talk("m0", "a", "b", 0.0),
                talk("m1", "b", "a", 99_000.0),
                talk("m2", "b", "a", 99_500.0),
                talk("m3", "a", "c", 99_600.0),
                // Read late: long since sent.
                talk("m4", "c", "b", 10_000.0),
            ],
            ..board(vec![])
        };
        m.observe(&next, now, 100_000.0, false, &|_| None);
        let running: Vec<(&str, &str, bool)> = m
            .messages(now)
            .map(|(msg, _)| (msg.from.as_str(), msg.to.as_str(), msg.opens))
            .collect();
        assert_eq!(running, vec![("b", "a", false), ("a", "c", true)]);
        // The second between a and b waits its turn behind the first.
        let later = now + Duration::from_millis(MESSAGE_GAP_MS);
        assert_eq!(m.messages(later).count(), 3);
        m.observe(&next, later, 100_300.0, false, &|_| None);
        assert_eq!(m.messages(later).count(), 3, "each message runs once");
        let done = now + Duration::from_secs(5);
        m.tick(done);
        assert!(!m.active());
    }

    fn ticket(id: &str, rail: &str, copied_from: Option<&str>) -> BoardTicket {
        serde_json::from_value(serde_json::json!({
            "id": id, "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
            "rail": rail, "status": "waiting", "since": 0, "createdAt": 0, "copiedFrom": copied_from,
        }))
        .unwrap()
    }

    fn arrow(id: &str, from: &str, to: &str) -> nodus_domain::BoardLink {
        serde_json::from_value(serde_json::json!({
            "id": id, "from": { "node": from, "x": 0, "y": 0 }, "to": { "node": to, "x": 0, "y": 0 },
            "color": "graphite", "label": "", "createdAt": 0,
        }))
        .unwrap()
    }

    fn rails(tickets: Vec<BoardTicket>, links: Vec<nodus_domain::BoardLink>) -> BoardSnapshot {
        BoardSnapshot {
            tickets,
            links,
            ..board(vec![])
        }
    }

    #[test]
    fn ticket_027_a_ticket_carried_by_hand_rides_no_arrow() {
        let mut m = Moments::default();
        let now = Instant::now();
        let links = vec![arrow("l", "code", "review")];
        m.observe_transits(
            &rails(vec![ticket("t", "code", None)], links.clone()),
            now,
            false,
            &|_| None,
        );
        m.carried("t", "review");
        m.observe_transits(&rails(vec![ticket("t", "review", None)], links), now, false, &|_| {
            Some(1000.0)
        });
        assert!(m.transit("t").is_none());
    }

    #[test]
    fn rail_110_a_ticket_moved_along_an_arrow_travels() {
        let mut m = Moments::default();
        let now = Instant::now();
        let link = arrow("l", "code", "review");
        m.observe_transits(
            &rails(vec![ticket("t", "code", None)], vec![link.clone()]),
            now,
            false,
            &|_| None,
        );
        assert!(
            m.transit("t").is_none(),
            "what was there when the board opened stays put"
        );
        let moved = rails(
            vec![ticket("t", "code", None), ticket("u", "code", None)],
            vec![link.clone()],
        );
        m.observe_transits(&moved, now, false, &|_| None);
        let moved = rails(
            vec![ticket("t", "review", None), ticket("u", "review", None)],
            vec![link],
        );
        m.observe_transits(&moved, now, false, &|_| Some(1000.0));
        let t = m.transit("t").cloned().unwrap();
        assert_eq!(
            (t.from_rail.as_str(), t.to_rail.as_str(), t.link.as_str(), t.copy),
            ("code", "review", "l", false)
        );
        assert_eq!(t.ride_ms, 1100.0);
        assert_eq!(t.leg(now), Some(Leg::Fold(0.0)));
        let ride = now + Duration::from_millis(160 + 550);
        assert!(matches!(t.leg(ride), Some(Leg::Ride(p)) if (p - 0.5).abs() < 0.01));
        assert!(matches!(
            t.leg(now + Duration::from_millis(160 + 1100 + 100)),
            Some(Leg::Unfold(_))
        ));
        assert_eq!(t.leg(now + Duration::from_millis(160 + 1100 + 200)), None);
        // RAIL-111: the second leaving the same rail sets off 120 ms later.
        let u = m.transit("u").unwrap();
        assert_eq!(u.at.duration_since(t.at), Duration::from_millis(120));
        assert!(m.active());
        m.tick(now + Duration::from_secs(5));
        assert!(!m.active());
    }

    #[test]
    fn rail_110_a_copy_travels_from_its_originals_rail() {
        let mut m = Moments::default();
        let now = Instant::now();
        let links = vec![arrow("a", "code", "review"), arrow("b", "code", "docs")];
        m.observe_transits(
            &rails(vec![ticket("t", "code", None)], links.clone()),
            now,
            false,
            &|_| None,
        );
        let copied = rails(
            vec![
                ticket("t", "code", None),
                ticket("c1", "review", Some("t")),
                ticket("c2", "docs", Some("t")),
            ],
            links,
        );
        m.observe_transits(&copied, now, false, &|_| Some(10.0));
        let c1 = m.transit("c1").unwrap();
        assert!(c1.copy && c1.link == "a" && c1.ride_ms == 480.0);
        assert_eq!(
            c1.leg(now),
            Some(Leg::Ride(0.0)),
            "a copy doesn't fold: its original stays"
        );
        assert_eq!(m.transit("c2").unwrap().link, "b");
        assert!(m.transit("t").is_none());
    }

    #[test]
    fn rail_113_with_no_arrow_it_just_appears() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe_transits(&rails(vec![ticket("t", "code", None)], vec![]), now, false, &|_| None);
        m.observe_transits(&rails(vec![ticket("t", "review", None)], vec![]), now, false, &|_| None);
        assert!(m.transit("t").is_none());
        // Nor while the board is drawn still.
        let link = arrow("l", "review", "release");
        m.observe_transits(
            &rails(vec![ticket("t", "release", None)], vec![link]),
            now,
            true,
            &|_| None,
        );
        assert!(m.transit("t").is_none());
    }

    #[test]
    fn lifts_and_settles() {
        assert_eq!(lift_at(0.0), 0.0);
        assert!((lift_at(0.2) + LIFT_UP).abs() < 1e-4);
        assert!(
            (0..100).any(|i| lift_at(0.2 + i as f32 * 0.008) > 0.0),
            "the spring overshoots"
        );
        assert_eq!(lift_at(1.0), 0.0);
        let (a, o) = ring_at(1.0);
        assert!((a - 360.0).abs() < 1e-6 && o.abs() < 1e-5);
        assert_eq!(pop_at(1.0), (1.0, 1.0));
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    /// One rail's drawing, `width` wide.
    fn drawn(width: f64, spots: &[(&str, Spot)], counts: [usize; 5]) -> RailSpots {
        RailSpots {
            width,
            spots: spots.iter().map(|(id, s)| ((*id).to_owned(), *s)).collect(),
            counts,
        }
    }

    fn on(rails: Vec<(&str, RailSpots)>) -> HashMap<String, RailSpots> {
        rails.into_iter().map(|(id, r)| (id.to_owned(), r)).collect()
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const UP: Rect = Rect {
        x: 28.0,
        y: 68.0,
        w: 180.0,
        h: 44.0,
    };
    const WORKING: Rect = Rect {
        x: 232.0,
        y: 68.0,
        w: 180.0,
        h: 84.0,
    };
    const BEAD: Rect = Rect {
        x: 92.0,
        y: 186.0,
        w: 48.0,
        h: 20.0,
    };

    #[test]
    fn rail_207_a_ticket_glides_to_its_next_station_in_450_ms_eased_out() {
        let mut m = Moments::default();
        let now = Instant::now();
        let up = drawn(424.0, &[("t", Spot::Chip(UP))], [0, 0, 0, 0, 1]);
        m.observe_rails(on(vec![("r", up.clone())]), now, false);
        assert_eq!(
            m.rail_step("r", "t", now),
            None,
            "what was there when the board opened stays put"
        );
        let working = drawn(424.0, &[("t", Spot::Chip(WORKING))], [0, 0, 1, 0, 0]);
        m.observe_rails(on(vec![("r", working.clone())]), now, false);
        assert_eq!(m.rail_step("r", "t", now), Some(RailStep::Glide { from: UP, e: 0.0 }));
        let Some(RailStep::Glide { e, .. }) = m.rail_step("r", "t", now + ms(225)) else {
            panic!("still gliding halfway");
        };
        assert!((e - crate::theme::motion::ease_out(0.5)).abs() < 1e-4, "{e}");
        assert!(e > 0.5, "eased out: more than half the way at half the time");
        assert!(m.rail_step("r", "t", now + ms(449)).is_some());
        assert_eq!(m.rail_step("r", "t", now + ms(450)), None);
        // It doesn't keep the board drawing: its rail asks for frames.
        assert!(!m.active());
        m.tick(now + ms(450));
        assert!(m.rail_moves.is_empty());
    }

    #[test]
    fn rail_207_a_glide_changed_midway_sets_off_from_where_it_is() {
        let mut m = Moments::default();
        let now = Instant::now();
        let checking = rect(436.0, 68.0, 180.0, 44.0);
        m.observe_rails(
            on(vec![("r", drawn(628.0, &[("t", Spot::Chip(UP))], [0; 5]))]),
            now,
            false,
        );
        m.observe_rails(
            on(vec![("r", drawn(628.0, &[("t", Spot::Chip(WORKING))], [0; 5]))]),
            now,
            false,
        );
        let mid = now + ms(225);
        let Some(RailStep::Glide { e, .. }) = m.rail_step("r", "t", mid) else {
            panic!("gliding");
        };
        m.observe_rails(
            on(vec![("r", drawn(628.0, &[("t", Spot::Chip(checking))], [0; 5]))]),
            mid,
            false,
        );
        assert_eq!(
            m.rail_step("r", "t", mid),
            Some(RailStep::Glide {
                from: lerp_rect(UP, WORKING, f64::from(e)),
                e: 0.0
            })
        );
    }

    #[test]
    fn rail_028_a_resize_reflows_with_no_glide() {
        let mut m = Moments::default();
        let now = Instant::now();
        let wide = rect(232.0, 68.0, 180.0, 44.0);
        m.observe_rails(
            on(vec![("r", drawn(424.0, &[("t", Spot::Chip(UP))], [0; 5]))]),
            now,
            false,
        );
        m.observe_rails(
            on(vec![("r", drawn(628.0, &[("t", Spot::Chip(wide))], [0; 5]))]),
            now,
            false,
        );
        assert_eq!(m.rail_step("r", "t", now), None);
    }

    #[test]
    fn rail_207_a_ticket_that_finishes_folds_into_its_bead_in_300_ms() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe_rails(
            on(vec![(
                "r",
                drawn(424.0, &[("t", Spot::Chip(WORKING))], [0, 0, 1, 0, 0]),
            )]),
            now,
            false,
        );
        m.observe_rails(
            on(vec![("r", drawn(424.0, &[("t", Spot::Bead(BEAD))], [1, 0, 0, 0, 0]))]),
            now,
            false,
        );
        assert_eq!(
            m.rail_step("r", "t", now),
            Some(RailStep::Fold { from: WORKING, p: 0.0 })
        );
        let Some(RailStep::Fold { p, .. }) = m.rail_step("r", "t", now + ms(150)) else {
            panic!("folding");
        };
        assert!((p - 0.5).abs() < 1e-4, "linear: {p}");
        assert_eq!(m.rail_step("r", "t", now + ms(300)), None);
        // Its title is gone in the first 120 ms; the bead comes in at the end.
        let title = |at: f64| fold_at((at / FINISH_MS) as f32).0;
        assert_eq!(title(0.0), 1.0);
        assert!((title(60.0) - 0.5).abs() < 1e-4);
        assert_eq!(title(120.0), 0.0);
        assert_eq!(title(200.0), 0.0);
        assert_eq!(fold_at(0.5).1, 0.0);
        assert_eq!(fold_at(1.0).1, 1.0);
    }

    #[test]
    fn rail_111_a_ticket_riding_an_arrow_folds_where_its_chip_was() {
        let mut m = Moments::default();
        let now = Instant::now();
        let link = arrow("l", "code", "review");
        m.observe_transits(
            &rails(vec![ticket("t", "code", None)], vec![link.clone()]),
            now,
            false,
            &|_| None,
        );
        m.observe_rails(
            on(vec![
                ("code", drawn(424.0, &[("t", Spot::Chip(WORKING))], [0; 5])),
                ("review", drawn(424.0, &[], [0; 5])),
            ]),
            now,
            false,
        );
        m.observe_transits(
            &rails(vec![ticket("t", "review", None)], vec![link]),
            now,
            false,
            &|_| Some(10.0),
        );
        m.observe_rails(
            on(vec![
                ("code", drawn(424.0, &[("t", Spot::Bead(BEAD))], [0; 5])),
                ("review", drawn(424.0, &[("t", Spot::Chip(UP))], [0; 5])),
            ]),
            now,
            false,
        );
        assert_eq!(m.transit("t").and_then(|t| t.from), Some(WORKING));
        // Not a fold of its own, and it doesn't fade in where it arrives:
        // it unfolds there (RAIL-110).
        assert_eq!(m.rail_step("code", "t", now), None);
        assert_eq!(m.rail_step("review", "t", now), None);
    }

    #[test]
    fn rail_207_a_ticket_added_fades_in_but_not_one_carried_by_hand() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe_rails(
            on(vec![("r", drawn(424.0, &[("a", Spot::Chip(UP))], [0; 5]))]),
            now,
            false,
        );
        m.carried("c", "r");
        let next = drawn(
            424.0,
            &[
                ("a", Spot::Chip(UP)),
                ("b", Spot::Chip(rect(28.0, 122.0, 180.0, 44.0))),
                ("c", Spot::Chip(rect(28.0, 176.0, 180.0, 44.0))),
            ],
            [0; 5],
        );
        m.observe_rails(
            on(vec![
                ("r", next),
                ("new", drawn(424.0, &[("d", Spot::Chip(UP))], [0; 5])),
            ]),
            now,
            false,
        );
        assert_eq!(m.rail_step("r", "b", now), Some(RailStep::Enter(0.0)));
        let Some(RailStep::Enter(e)) = m.rail_step("r", "b", now + ms(110)) else {
            panic!("fading in");
        };
        assert!(e > 0.5 && e < 1.0, "{e}");
        assert_eq!(m.rail_step("r", "b", now + ms(220)), None);
        assert_eq!(m.rail_step("r", "c", now), None, "it glides in itself (TICKET-027)");
        assert!(m.carried_to.is_empty());
        assert_eq!(m.rail_step("new", "d", now), None, "a new rail's tickets came with it");
        assert_eq!(m.rail_step("r", "a", now), None);
    }

    #[test]
    fn rail_207_reduced_motion_moves_nothing() {
        let mut m = Moments::default();
        let now = Instant::now();
        m.observe_rails(
            on(vec![("r", drawn(424.0, &[("t", Spot::Chip(UP))], [0, 0, 0, 0, 1]))]),
            now,
            true,
        );
        m.observe_rails(
            on(vec![(
                "r",
                drawn(424.0, &[("t", Spot::Chip(WORKING))], [0, 0, 1, 0, 0]),
            )]),
            now,
            true,
        );
        assert_eq!(m.rail_step("r", "t", now), None);
        assert_eq!(m.bar("r", 384.0, now), None);
    }

    #[test]
    fn rail_025_bar_spans_fill_the_bar_and_parts_without_tickets_are_none_wide() {
        assert_eq!(bar_spans([0; 5], 384.0), None);
        let spans = bar_spans([1, 0, 1, 0, 2], 384.0).unwrap();
        // Three parts, two gaps: 380 to share, 4 each and the rest by count.
        let free = 384.0 - 2.0 * outputs::STATUS_GAP - 3.0 * outputs::STATUS_MIN;
        assert_eq!(spans[0], (0.0, 4.0 + free / 4.0));
        assert_eq!(spans[1], (spans[0].1 + 2.0, 0.0), "checking: none, where it'd start");
        assert_eq!(spans[2].0, spans[1].0);
        assert!(
            (spans[4].0 + spans[4].1 - 384.0).abs() < 1e-9,
            "the last one ends at the bar's end"
        );
        assert_eq!(spans[3].1, 0.0);
    }

    #[test]
    fn rail_207_the_status_bar_eases_to_its_new_widths_in_450_ms() {
        let mut m = Moments::default();
        let now = Instant::now();
        let (before, after) = ([0, 0, 1, 0, 3], [1, 0, 1, 0, 2]);
        m.observe_rails(on(vec![("r", drawn(424.0, &[], before))]), now, false);
        m.observe_rails(on(vec![("r", drawn(424.0, &[], after))]), now, false);
        let room = 424.0 - 40.0;
        let (from, to) = (bar_spans(before, room).unwrap(), bar_spans(after, room).unwrap());
        assert_eq!(m.bar("r", room, now), Some(from));
        let half = m.bar("r", room, now + ms(225)).unwrap();
        let e = f64::from(crate::theme::motion::ease_out(0.5));
        assert!((half[4].1 - (from[4].1 + (to[4].1 - from[4].1) * e)).abs() < 1e-6);
        assert!(half[0].1 > 0.0 && half[0].1 < to[0].1, "finished grows from nothing");
        assert_eq!(m.bar("r", room, now + ms(450)), None, "then it's drawn from its counts");
        assert_eq!(m.bar("r", room + 50.0, now), None, "resized: no ease");
    }

    fn need(id: &str, status: &str, needs: &[&str], passed: &[&str]) -> BoardTicket {
        serde_json::from_value(serde_json::json!({
            "id": id, "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
            "rail": "r", "status": status, "since": 0, "createdAt": 0, "needs": needs, "passed": passed,
        }))
        .unwrap()
    }

    #[test]
    fn rail_199_the_ticket_what_it_waits_on_and_what_waits_on_it_stay_lit() {
        let made = vec![
            need("a", "working", &[], &[]),
            need("b", "waiting", &["a"], &[]),
            need("c", "waiting", &["b"], &[]),
            need("d", "done", &["a"], &["r"]),
            need("e", "waiting", &[], &[]),
            need("f", "done", &[], &["r"]),
            need("g", "waiting", &["f"], &[]),
        ];
        let tickets = Tickets::new(&made);
        let set = |id: &str| {
            let mut v: Vec<String> = lit(&tickets, tickets.get(id).unwrap()).into_iter().collect();
            v.sort();
            v
        };
        assert_eq!(set("b"), ["a", "b", "c"], "its unmet need, and what waits on it");
        assert_eq!(set("a"), ["a", "b"], "a done one that needed it doesn't");
        assert_eq!(set("g"), ["g"], "a need met here isn't waited on");
        assert_eq!(set("e"), ["e"]);
        assert_eq!(set("d"), ["d"], "a bead pointed at waits on nothing");
    }

    #[test]
    fn rail_199_the_rest_fade_to_28_percent_over_120_ms_and_back() {
        let mut l = Lights::default();
        let now = Instant::now();
        assert_eq!(l.level("r", "t", 1.0, now, false), (1.0, false));
        assert_eq!(l.level("r", "t", DIM, now, false), (1.0, true), "sets off from full");
        let (half, easing) = l.level("r", "t", DIM, now + ms(60), false);
        assert!(easing && half < 1.0 && half > DIM, "{half}");
        assert_eq!(l.level("r", "t", DIM, now + ms(120), false), (DIM, false));
        // Back up from where it is, over the same 120 ms.
        let back = now + ms(200);
        assert_eq!(l.level("r", "t", 1.0, back, false), (DIM, true));
        assert_eq!(l.level("r", "t", 1.0, back + ms(120), false), (1.0, false));
        assert!(l.fades.is_empty(), "lit again, it's forgotten");
        // Reduced motion: straight there, nothing easing.
        assert_eq!(l.level("r", "t", DIM, back, true), (DIM, false));
        assert_eq!(l.level("r", "t", DIM, back + ms(1), false), (DIM, false));
        assert_eq!(l.level("r", "t", 1.0, back, true), (1.0, false));
        l.level("r", "gone", DIM, back, true);
        l.tidy("r", &HashSet::new());
        assert!(l.fades.is_empty());
    }

    #[test]
    fn rail_207_a_new_live_step_fades_in_over_240_ms() {
        let mut s = StepFades::default();
        let now = Instant::now();
        // The step a chip first shows is in already.
        assert_eq!(s.at("r", "t", "Read rail.rs", now, false), (1.0, false));
        assert_eq!(s.at("r", "t", "Read rail.rs", now + ms(10), false), (1.0, false));
        // A new one fades in from nothing.
        let changed = now + ms(100);
        assert_eq!(s.at("r", "t", "Bash cargo test", changed, false), (0.0, true));
        let (half, fading) = s.at("r", "t", "Bash cargo test", changed + ms(120), false);
        assert!(fading && half > 0.5 && half < 1.0, "{half}");
        assert_eq!(
            s.at("r", "t", "Bash cargo test", changed + ms(240), false),
            (1.0, false)
        );
        // Reduced motion: in at once.
        assert_eq!(s.at("r", "t", "Edit rail.rs", changed + ms(300), true), (1.0, false));
        // One no longer drawn working is forgotten, so it starts in again.
        s.tidy("r", &HashSet::new());
        assert_eq!(s.at("r", "t", "Edit ticket.rs", changed + ms(400), false), (1.0, false));
    }
}
