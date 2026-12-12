//! A rail's tickets in stations (RAIL-040…RAIL-048, RAIL-197…RAIL-206): Up
//! next, Working and Checking side by side in wells under the header, or
//! stacked as rows on a rail narrower than them; then the Finished row of
//! beads and the status bar at the panel's foot. Positions are in board
//! units from the rail's top-left corner.
//!
//! It's what the raised panel draws (T-216): the height a rail is drawn at,
//! where each ticket, bead and prepared chip is, where a ticket dragged in
//! lands, how wide the stations want the rail, and the counts the status
//! bar shows.

use std::collections::HashSet;

use nodus_domain::{BoardRail, BoardTicket, Rect, TicketStatus};

use super::checks::CheckPlan;
use super::order::Tickets;
use super::outputs::moved_on;
use crate::geometry::{GAP, intersects};

/// RAIL-022: the header's height; the wells start under it (RAIL-197).
pub const HEADER_H: f64 = 40.0;
/// RAIL-042: how far in from the panel's sides the chips, the Finished row
/// and the status bar are.
pub const PAD: f64 = 20.0;
/// RAIL-042, RAIL-043: a chip's width, and the room between columns.
pub const CHIP_W: f64 = 180.0;
pub const COL_GAP: f64 = 24.0;
const COL_STEP: f64 = CHIP_W + COL_GAP;
/// RAIL-043: a chip in Up next or Checking, and the room between them.
pub const CHIP_H: f64 = 44.0;
pub const CHIP_GAP: f64 = 10.0;
/// RAIL-043, RAIL-200: a working chip, and the room between them.
pub const WORKING_H: f64 = 84.0;
pub const WORKING_GAP: f64 = 12.0;
/// RAIL-197: a well is this far out from its chips at the sides. Its label
/// is this far in from its left and top, and this tall; its chips start
/// this far under its top; and it runs down this far under its last chip,
/// or its label when it has none.
pub const WELL_PAD: f64 = 8.0;
pub const LABEL_INSET: f64 = 8.0;
pub const LABEL_H: f64 = 14.0;
pub const CHIPS_TOP: f64 = 28.0;
pub const WELL_END: f64 = 10.0;
/// RAIL-205: how far apart stacked wells are.
pub const WELL_GAP: f64 = 8.0;
/// RAIL-204: the Finished row is this far under the wells. Its beads start
/// this far in from the panel's left, each this big and this far from the
/// next, in rows this far apart.
pub const FINISHED_GAP: f64 = 16.0;
pub const BEADS_X: f64 = 92.0;
pub const BEAD_W: f64 = 48.0;
pub const BEAD_H: f64 = 20.0;
pub const BEAD_GAP: f64 = 6.0;
pub const BEAD_ROW: f64 = 26.0;
/// RAIL-025: the status bar is this far under the Finished row, and this
/// tall. An exception's line is this far under the bar, and this tall. The
/// panel ends this far under the last of them.
pub const BAR_GAP: f64 = 16.0;
pub const BAR_H: f64 = 4.0;
pub const NOTE_GAP: f64 = 6.0;
pub const NOTE_H: f64 = 14.0;
pub const FOOT: f64 = 16.0;
/// RAIL-028: the narrowest a rail is drawn, so one chip fits.
pub const MIN_W: f64 = 220.0;

/// RAIL-197: where a ticket stands on its rail until it's done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Station {
    UpNext,
    Working,
    Checking,
}

impl Station {
    /// RAIL-041: a ticket's station, by its status: a done one is a bead in
    /// the Finished row instead (RAIL-204).
    pub fn of(status: TicketStatus) -> Option<Self> {
        match status {
            TicketStatus::Waiting => Some(Self::UpNext),
            TicketStatus::Working | TicketStatus::NeedsYou => Some(Self::Working),
            TicketStatus::Checking => Some(Self::Checking),
            TicketStatus::Done => None,
        }
    }

    /// RAIL-197: its label's words, before the count.
    pub fn name(self) -> &'static str {
        match self {
            Self::UpNext => "Up next",
            Self::Working => "Working",
            Self::Checking => "Checking",
        }
    }

    /// RAIL-043, RAIL-200: how tall its chips are.
    pub fn chip_h(self) -> f64 {
        match self {
            Self::Working => WORKING_H,
            Self::UpNext | Self::Checking => CHIP_H,
        }
    }

    /// RAIL-043: the room between its chips, down a column.
    fn chip_gap(self) -> f64 {
        match self {
            Self::Working => WORKING_GAP,
            Self::UpNext | Self::Checking => CHIP_GAP,
        }
    }
}

/// RAIL-197: a station's well, with its label inside the top.
#[derive(Debug, Clone, PartialEq)]
pub struct Well {
    pub station: Station,
    pub rect: Rect,
    /// The line its label (`Up next 3`) is written on.
    pub label: Rect,
    /// Its tickets: what its label counts, not the prepared chips.
    pub count: usize,
    /// How many columns of chips it has.
    pub cols: usize,
}

/// Where a ticket's chip is drawn in its station.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub id: String,
    pub station: Station,
    /// Its place in the station's order: RAIL-198's in Up next, the rail's
    /// in Working and Checking (RAIL-041).
    pub index: usize,
    pub col: usize,
    pub row: usize,
    pub rect: Rect,
}

/// RAIL-204: a bead in the Finished row.
#[derive(Debug, Clone, PartialEq)]
pub struct Bead {
    pub id: String,
    /// RAIL-048: for the place of a ticket that moved on (a dashed bead),
    /// where it went from here: a rail's id, or "" for the board. None for
    /// a ticket done here (a solid bead).
    pub moved_to: Option<String>,
    pub rect: Rect,
}

/// RAIL-204: the Finished row: its label, then its beads.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    /// The row's box, from its label to its last row of beads.
    pub rect: Rect,
    /// The line `Finished 5` is written on, beside the first row.
    pub label: Rect,
    /// In ticket number order, left to right and then down.
    pub beads: Vec<Bead>,
    /// How many beads fit in a row.
    pub per_row: usize,
}

/// RAIL-025: a state the status bar has a segment for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarPart {
    Finished,
    Checking,
    Working,
    NeedsYou,
    UpNext,
}

/// RAIL-025, RAIL-108: how many of a rail's tickets are in each state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Its done tickets and the places of those that moved on.
    pub finished: usize,
    pub checking: usize,
    pub working: usize,
    pub needs_you: usize,
    pub up_next: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.finished + self.checking + self.working + self.needs_you + self.up_next
    }

    /// RAIL-025: the status bar's segments: each state that has tickets,
    /// with its count, in the bar's order.
    pub fn parts(&self) -> Vec<(BarPart, usize)> {
        [
            (BarPart::Finished, self.finished),
            (BarPart::Checking, self.checking),
            (BarPart::Working, self.working),
            (BarPart::NeedsYou, self.needs_you),
            (BarPart::UpNext, self.up_next),
        ]
        .into_iter()
        .filter(|&(_, n)| n > 0)
        .collect()
    }
}

/// What a rail shows besides its tickets, which its layout makes room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Extras {
    /// TICKET-066: the chips of tickets Claude is preparing for it.
    pub preparing: usize,
    /// RAIL-025: an exception's line under the status bar that the board
    /// doesn't keep, such as Claude's look while it works on the rail's
    /// checks (28 CHECK-107). A pause and waiting for the host it knows.
    pub note: bool,
}

/// A rail's stations, its Finished row and its status bar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    /// RAIL-028, RAIL-029: the size it's drawn at.
    pub width: f64,
    pub height: f64,
    /// RAIL-205: its stations are rows, top to bottom.
    pub stacked: bool,
    /// Up next, Working, then Checking when it shows. None on an empty
    /// rail (RAIL-026).
    pub wells: Vec<Well>,
    /// Its tickets' chips, by station and in each station's order.
    pub slots: Vec<Slot>,
    /// TICKET-066: where the tickets Claude is preparing will land, in the
    /// order they were sent: in Up next, after its tickets.
    pub preparing: Vec<Rect>,
    pub finished: Option<Finished>,
    /// RAIL-025: none while it has no tickets and nothing moved on.
    pub bar: Option<Rect>,
    /// RAIL-025: the line under the bar for an exception.
    pub note: Option<Rect>,
    pub counts: Counts,
}

impl Layout {
    pub fn slot(&self, id: &str) -> Option<&Slot> {
        self.slots.iter().find(|s| s.id == id)
    }

    pub fn bead(&self, id: &str) -> Option<&Bead> {
        self.finished.as_ref()?.beads.iter().find(|b| b.id == id)
    }

    pub fn well(&self, station: Station) -> Option<&Well> {
        self.wells.iter().find(|w| w.station == station)
    }

    /// Where a ticket on this rail is drawn: its chip, or its solid bead
    /// once it's done here (RAIL-204). A place isn't the ticket's own.
    pub fn ticket_rect(&self, id: &str) -> Option<Rect> {
        self.slot(id)
            .map(|s| s.rect)
            .or_else(|| self.bead(id).filter(|b| b.moved_to.is_none()).map(|b| b.rect))
    }

    /// RAIL-026: an empty rail has no stations; its lane says what it is.
    pub fn is_empty(&self) -> bool {
        self.wells.is_empty()
    }
}

/// RAIL-048: the tickets that moved on from this rail whose places it still
/// draws: done on it, on another rail now, and not cleared (RAIL-033).
pub fn places<'a>(rail: &BoardRail, tickets: &Tickets<'a>) -> Vec<&'a BoardTicket> {
    tickets
        .all()
        .iter()
        .copied()
        .filter(|t| t.rail != rail.id && t.passed.contains(&rail.id) && !rail.cleared.contains(&t.id))
        .collect()
}

/// RAIL-048: where a ticket went from `rail_id`: the rail after it in its
/// `passed`, else the one it's on.
pub fn moved_to<'a>(ticket: &'a BoardTicket, rail_id: &str) -> &'a str {
    ticket
        .passed
        .iter()
        .rposition(|r| r == rail_id)
        .and_then(|i| ticket.passed.get(i + 1))
        .unwrap_or(&ticket.rail)
}

/// RAIL-197: whether a rail shows Checking: while its checks run (28
/// CHECK-004), or while a ticket on it is still checking.
pub fn has_checking(rail: &BoardRail, tickets: &Tickets<'_>) -> bool {
    CheckPlan::of(rail).runs()
        || tickets
            .all()
            .iter()
            .any(|t| t.rail == rail.id && t.status == TicketStatus::Checking)
}

/// RAIL-002, RAIL-205: how wide `n` stations are side by side, with the
/// gaps between them and the panel's sides: 424 for Up next and Working,
/// 628 with Checking too.
pub fn stations_width(n: usize) -> f64 {
    2.0 * PAD + n as f64 * CHIP_W + n.saturating_sub(1) as f64 * COL_GAP
}

/// RAIL-002, RAIL-206: the width a rail's stations want.
pub fn ideal_width(rail: &BoardRail, tickets: &Tickets<'_>) -> f64 {
    stations_width(if has_checking(rail, tickets) { 3 } else { 2 })
}

/// RAIL-028: how wide a rail is drawn: as it was given, never under 220.
pub fn drawn_width(rail: &BoardRail) -> f64 {
    rail.w.max(MIN_W)
}

/// RAIL-042, RAIL-205: how many columns of chips fit across a panel `w`
/// wide, at least one.
fn columns(w: f64) -> usize {
    let n = ((w - 2.0 * PAD + COL_GAP) / COL_STEP).floor();
    if n.is_finite() && n >= 1.0 { n as usize } else { 1 }
}

/// RAIL-029: how tall a rail is drawn: the height it was given, or taller,
/// down to its stations' foot.
pub fn drawn_height(rail: &BoardRail, tickets: &Tickets<'_>) -> f64 {
    layout(rail, tickets).height
}

/// The box a rail is drawn in, which links hold and other things keep clear
/// of (RAIL-020, RAIL-028, RAIL-029).
pub fn drawn_rect(rail: &BoardRail, tickets: &Tickets<'_>) -> Rect {
    let l = layout(rail, tickets);
    Rect {
        x: rail.x,
        y: rail.y,
        w: l.width,
        h: l.height,
    }
}

/// RAIL-198: Up next's order: each ticket after the ones it needs that are
/// in Up next too, and otherwise in the rail's order, which `waiting` comes
/// in. A loop of needs (refused, TICKET-024) goes on from its first ticket.
fn needs_first(waiting: Vec<&BoardTicket>) -> Vec<&BoardTicket> {
    let here: HashSet<&str> = waiting.iter().map(|t| t.id.as_str()).collect();
    let mut placed: HashSet<&str> = HashSet::new();
    let mut left = waiting;
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let next = left
            .iter()
            .position(|t| {
                t.needs
                    .iter()
                    .all(|n| *n == t.id || !here.contains(n.as_str()) || placed.contains(n.as_str()))
            })
            .unwrap_or(0);
        let t = left.remove(next);
        placed.insert(t.id.as_str());
        out.push(t);
    }
    out
}

/// A station being laid out: its chips, then where its well goes.
struct Column {
    station: Station,
    ids: Vec<String>,
    /// Up next's prepared chips, after its tickets (TICKET-066).
    preparing: usize,
    top: f64,
    first_col: usize,
    cols: usize,
    chips: Vec<Rect>,
}

impl Column {
    fn new(station: Station, tickets: &[&BoardTicket], preparing: usize) -> Self {
        Self {
            station,
            ids: tickets.iter().map(|t| t.id.clone()).collect(),
            preparing,
            top: HEADER_H,
            first_col: 0,
            cols: 1,
            chips: Vec::new(),
        }
    }

    /// RAIL-042, RAIL-043, RAIL-205: its chips fill its columns left to
    /// right, then down, from 28 under its well's top.
    fn place(&mut self) {
        let (h, gap) = (self.station.chip_h(), self.station.chip_gap());
        self.chips = (0..self.ids.len() + self.preparing)
            .map(|i| Rect {
                x: PAD + (self.first_col + i % self.cols) as f64 * COL_STEP,
                y: self.top + CHIPS_TOP + (i / self.cols) as f64 * (h + gap),
                w: CHIP_W,
                h,
            })
            .collect();
    }

    /// RAIL-197: where its well's things end: its last chip, or its label
    /// when it has none.
    fn end(&self) -> f64 {
        self.chips
            .iter()
            .map(|r| r.y + r.h)
            .fold(self.top + LABEL_INSET + LABEL_H, f64::max)
    }
}

/// RAIL-040…RAIL-048, RAIL-197…RAIL-205: a rail's tickets in stations, the
/// places of those that moved on in its Finished row, and its status bar.
pub fn layout(rail: &BoardRail, tickets: &Tickets<'_>) -> Layout {
    layout_with(rail, tickets, Extras::default())
}

/// [`layout`] with room for what else the rail shows: chips of tickets
/// being prepared, after Up next's tickets (TICKET-066), and an exception's
/// line under the bar (RAIL-025).
///
/// A rail given more height than its stations need (RAIL-029's `h`) gives
/// the rest to its wells: side by side they all run down, and stacked the
/// last one does, so the Finished row and the status bar stay at the
/// panel's foot.
pub fn layout_with(rail: &BoardRail, tickets: &Tickets<'_>, extras: Extras) -> Layout {
    let width = drawn_width(rail);
    let on = tickets.on_rail(&rail.id);
    let moved = places(rail, tickets);

    // RAIL-041: each ticket in its station, in the rail's order.
    let mut up_next = Vec::new();
    let mut working = Vec::new();
    let mut checking = Vec::new();
    let mut done = Vec::new();
    for &t in &on {
        match Station::of(t.status) {
            Some(Station::UpNext) => up_next.push(t),
            Some(Station::Working) => working.push(t),
            Some(Station::Checking) => checking.push(t),
            None => done.push(t),
        }
    }
    let up_next = needs_first(up_next);
    let counts = Counts {
        finished: done.len() + moved.len(),
        checking: checking.len(),
        working: working.iter().filter(|t| t.status == TicketStatus::Working).count(),
        needs_you: working.iter().filter(|t| t.status == TicketStatus::NeedsYou).count(),
        up_next: up_next.len(),
    };

    // RAIL-026: an empty rail draws no stations, just its lane.
    if on.is_empty() && moved.is_empty() && extras.preparing == 0 {
        return Layout {
            width,
            height: rail.h.max(HEADER_H),
            counts,
            ..Layout::default()
        };
    }

    let mut columns_of = vec![
        Column::new(Station::UpNext, &up_next, extras.preparing),
        Column::new(Station::Working, &working, 0),
    ];
    // RAIL-197: Checking only while the rail's checks run, or a ticket on it
    // is still checking.
    if CheckPlan::of(rail).runs() || !checking.is_empty() {
        columns_of.push(Column::new(Station::Checking, &checking, 0));
    }

    let n = columns_of.len();
    let stacked = width < stations_width(n);
    let cols = columns(width);
    let mut wells_bottom;
    if stacked {
        // RAIL-205: full-width wells, top to bottom, each with as many
        // columns as fit.
        let mut top = HEADER_H;
        for c in &mut columns_of {
            c.top = top;
            c.cols = cols;
            c.place();
            top = c.end() + WELL_END + WELL_GAP;
        }
        wells_bottom = top - WELL_GAP;
    } else {
        // RAIL-042: side by side, Up next taking the width to spare as more
        // columns; all the wells run down to the fullest one's end.
        let up_cols = cols - (n - 1);
        let mut first_col = 0;
        for c in &mut columns_of {
            c.first_col = first_col;
            c.cols = if c.station == Station::UpNext { up_cols } else { 1 };
            first_col += c.cols;
            c.place();
        }
        wells_bottom = columns_of.iter().map(Column::end).fold(0.0, f64::max) + WELL_END;
    }

    // RAIL-204: the Finished row's beads, in ticket number order.
    let mut beads: Vec<(&BoardTicket, Option<String>)> = done
        .iter()
        .map(|&t| (t, None))
        .chain(moved.iter().map(|&t| (t, Some(moved_to(t, &rail.id).to_owned()))))
        .collect();
    beads.sort_by(|a, b| a.0.number.cmp(&b.0.number).then_with(|| a.0.id.cmp(&b.0.id)));
    let per_row = {
        let n = ((width - BEADS_X - PAD + BEAD_GAP) / (BEAD_W + BEAD_GAP)).floor();
        if n.is_finite() && n >= 1.0 { n as usize } else { 1 }
    };
    let bead_rows = beads.len().div_ceil(per_row).max(1);
    let finished_h = (bead_rows - 1) as f64 * BEAD_ROW + BEAD_H;

    // RAIL-025: the bar while it has tickets or places; under it the line
    // for an exception: a pause, waiting for the host (SRV-227), or what
    // the window says.
    let has_bar = counts.total() > 0;
    let has_note = has_bar && (extras.note || rail.paused.is_some() || !rail.waits_for_host().is_empty());
    let foot = FINISHED_GAP
        + finished_h
        + if has_bar { BAR_GAP + BAR_H } else { 0.0 }
        + if has_note { NOTE_GAP + NOTE_H } else { 0.0 }
        + FOOT;

    // RAIL-029: never shorter than it was given; the wells take the rest.
    let height = rail.h.max(wells_bottom + foot);
    wells_bottom = height - foot;

    let inner = width - 2.0 * PAD;
    let wells: Vec<Well> = columns_of
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let x = PAD + c.first_col as f64 * COL_STEP - WELL_PAD;
            let w = if stacked {
                inner + 2.0 * WELL_PAD
            } else {
                c.cols as f64 * COL_STEP - COL_GAP + 2.0 * WELL_PAD
            };
            let bottom = if !stacked || i == n - 1 {
                wells_bottom
            } else {
                c.end() + WELL_END
            };
            Well {
                station: c.station,
                rect: Rect {
                    x,
                    y: c.top,
                    w,
                    h: bottom - c.top,
                },
                label: Rect {
                    x: x + LABEL_INSET,
                    y: c.top + LABEL_INSET,
                    w: w - 2.0 * LABEL_INSET,
                    h: LABEL_H,
                },
                count: c.ids.len(),
                cols: c.cols,
            }
        })
        .collect();

    let mut slots = Vec::new();
    let mut preparing = Vec::new();
    for c in &columns_of {
        for (i, rect) in c.chips.iter().enumerate() {
            match c.ids.get(i) {
                Some(id) => slots.push(Slot {
                    id: id.clone(),
                    station: c.station,
                    index: i,
                    col: i % c.cols,
                    row: i / c.cols,
                    rect: *rect,
                }),
                None => preparing.push(*rect),
            }
        }
    }

    let row_top = wells_bottom + FINISHED_GAP;
    let finished = Finished {
        rect: Rect {
            x: PAD,
            y: row_top,
            w: inner,
            h: finished_h,
        },
        label: Rect {
            x: PAD,
            y: row_top + (BEAD_H - LABEL_H) / 2.0,
            w: BEADS_X - PAD - BEAD_GAP,
            h: LABEL_H,
        },
        beads: beads
            .into_iter()
            .enumerate()
            .map(|(i, (t, moved_to))| Bead {
                id: t.id.clone(),
                moved_to,
                rect: Rect {
                    x: BEADS_X + (i % per_row) as f64 * (BEAD_W + BEAD_GAP),
                    y: row_top + (i / per_row) as f64 * BEAD_ROW,
                    w: BEAD_W,
                    h: BEAD_H,
                },
            })
            .collect(),
        per_row,
    };
    let bar = has_bar.then_some(Rect {
        x: PAD,
        y: row_top + finished_h + BAR_GAP,
        w: inner,
        h: BAR_H,
    });
    let note = bar.filter(|_| has_note).map(|bar| Rect {
        x: PAD,
        y: bar.y + bar.h + NOTE_GAP,
        w: inner,
        h: NOTE_H,
    });

    Layout {
        width,
        height,
        stacked,
        wells,
        slots,
        preparing,
        finished: Some(finished),
        bar,
        note,
        counts,
    }
}

/// TICKET-027, TICKET-034: where a ticket let go over `rail` lands: in its
/// Up next, waiting there from `now` as `rails:move-ticket` leaves it, so
/// after the tickets there unless one of them needs it (RAIL-198), and
/// before the chips being prepared (TICKET-066).
pub fn drop_slot(rail: &BoardRail, tickets: &Tickets<'_>, ticket: &BoardTicket, now: f64, extras: Extras) -> Rect {
    let mut landed = ticket.clone();
    moved_on(&mut landed, &rail.id, now);
    let rest = tickets.all().iter().copied().filter(|t| t.id != ticket.id);
    let all = Tickets::new(rest.chain(std::iter::once(&landed)));
    layout_with(rail, &all, extras)
        .slot(&ticket.id)
        .map_or_else(Rect::default, |s| s.rect)
}

/// RAIL-206: the width a rail narrower than its stations widens to: theirs,
/// when the room it needs to its right, as tall as it would be drawn there,
/// is clear of `around` (the board's things, frames and other rails, not
/// itself) and of the dock, as RAIL-012 keeps a new rail clear of them.
/// None when it's as wide as its stations already, or something's in the
/// way, so it stacks them (RAIL-205).
pub fn widen_to(rail: &BoardRail, tickets: &Tickets<'_>, around: &[Rect], dock: Option<Rect>) -> Option<f64> {
    let ideal = ideal_width(rail, tickets);
    if rail.w >= ideal {
        return None;
    }
    let wide = BoardRail {
        w: ideal,
        ..rail.clone()
    };
    let room = Rect {
        x: rail.x + rail.w,
        y: rail.y,
        w: ideal - rail.w,
        h: drawn_height(&wide, tickets),
    };
    let blocked =
        around.iter().any(|o| intersects(room, *o, GAP / 2.0)) || dock.is_some_and(|d| intersects(room, d, GAP));
    (!blocked).then_some(ideal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::{rail, ticket};
    use nodus_domain::{PauseWhy, RailChecks, RailPause, RailProcessor};

    fn rail_at(w: f64, h: f64) -> BoardRail {
        BoardRail { w, h, ..rail("code") }
    }

    fn with_checks(rail: BoardRail) -> BoardRail {
        BoardRail {
            checks: Some(RailChecks {
                ci: true,
                ..RailChecks::default()
            }),
            ..rail
        }
    }

    fn paused(rail: BoardRail) -> BoardRail {
        BoardRail {
            paused: Some(RailPause {
                why: PauseWhy::You,
                until: None,
            }),
            ..rail
        }
    }

    fn in_status(id: &str, number: u32, status: TicketStatus) -> BoardTicket {
        BoardTicket {
            status,
            ..ticket(id, number, "code")
        }
    }

    fn needing(id: &str, number: u32, needs: &[&str]) -> BoardTicket {
        BoardTicket {
            needs: needs.iter().map(|n| (*n).to_owned()).collect(),
            ..ticket(id, number, "code")
        }
    }

    /// A ticket that was on `code` and moved on to `to`.
    fn moved(id: &str, number: u32, to: &str) -> BoardTicket {
        BoardTicket {
            passed: vec!["code".into()],
            ..ticket(id, number, to)
        }
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    fn ids(l: &Layout, station: Station) -> Vec<&str> {
        l.slots
            .iter()
            .filter(|s| s.station == station)
            .map(|s| s.id.as_str())
            .collect()
    }

    #[test]
    fn rail_197_stations_stand_in_wells_under_the_header() {
        let a = ticket("a", 1, "code");
        let b = ticket("b", 2, "code");
        let c = in_status("c", 3, TicketStatus::Working);
        let d = in_status("d", 4, TicketStatus::NeedsYou);
        let l = layout(&rail_at(424.0, 240.0), &Tickets::new([&a, &b, &c, &d]));
        assert!(!l.stacked);
        // RAIL-043: Up next's chips are 44 tall and 10 apart, Working's 84
        // and 12 apart, all 180 wide, from 28 under the wells' top at 40.
        let at = |id: &str| l.slot(id).unwrap().rect;
        assert_eq!(
            (at("a"), at("b")),
            (rect(20.0, 68.0, 180.0, 44.0), rect(20.0, 122.0, 180.0, 44.0))
        );
        assert_eq!(
            (at("c"), at("d")),
            (rect(224.0, 68.0, 180.0, 84.0), rect(224.0, 164.0, 180.0, 84.0))
        );
        // Both wells run down to 10 under Working's last chip, 8 out from
        // their chips, with the labels 8 in from their left and top.
        let stations: Vec<Station> = l.wells.iter().map(|w| w.station).collect();
        assert_eq!(stations, [Station::UpNext, Station::Working]);
        let (up, work) = (l.well(Station::UpNext).unwrap(), l.well(Station::Working).unwrap());
        assert_eq!(
            (up.rect, work.rect),
            (rect(12.0, 40.0, 196.0, 218.0), rect(216.0, 40.0, 196.0, 218.0))
        );
        assert_eq!(
            (up.label, work.label),
            (rect(20.0, 48.0, 180.0, 14.0), rect(224.0, 48.0, 180.0, 14.0))
        );
        assert_eq!((up.count, work.count), (2, 2));
        assert_eq!(Station::UpNext.name(), "Up next");
        // RAIL-201: a ticket that needs you stays in Working.
        assert_eq!(ids(&l, Station::Working), ["c", "d"]);
        let want = Counts {
            working: 1,
            needs_you: 1,
            up_next: 2,
            ..Counts::default()
        };
        assert_eq!(l.counts, want);
    }

    #[test]
    fn rail_197_checking_shows_while_checks_run_or_a_ticket_checks() {
        let a = ticket("a", 1, "code");
        let c = in_status("c", 2, TicketStatus::Checking);
        let checked = with_checks(rail_at(628.0, 470.0));
        let l = layout(&checked, &Tickets::new([&a]));
        let stations: Vec<Station> = l.wells.iter().map(|w| w.station).collect();
        assert_eq!(stations, [Station::UpNext, Station::Working, Station::Checking]);
        // An empty Checking runs down with the others.
        let well = l.well(Station::Checking).unwrap();
        assert_eq!(well.rect, rect(420.0, 40.0, 196.0, l.wells[0].rect.h));
        assert_eq!((well.count, has_checking(&checked, &Tickets::new([&a]))), (0, true));
        // A rail whose checks don't run (a `none` rail, CHECK-004) has none.
        let none = BoardRail {
            processor: RailProcessor::None,
            ..checked.clone()
        };
        assert!(layout(&none, &Tickets::new([&a])).well(Station::Checking).is_none());
        // A ticket still checking keeps it, with its 44-tall chip.
        let l = layout(&none, &Tickets::new([&a, &c]));
        assert_eq!(l.slot("c").unwrap().rect, rect(428.0, 68.0, 180.0, 44.0));
        assert_eq!(l.counts.checking, 1);
        // Without checks or a checking ticket, there's no Checking.
        let plain = layout(&rail_at(628.0, 470.0), &Tickets::new([&a]));
        assert!(plain.well(Station::Checking).is_none());
    }

    #[test]
    fn rail_197_an_empty_rail_draws_no_stations() {
        let empty = layout(&rail_at(424.0, 470.0), &Tickets::new([]));
        assert!(empty.is_empty());
        assert_eq!((empty.finished.is_none(), empty.bar, empty.height), (true, None, 470.0));
        // Tickets on other rails don't count.
        let elsewhere = ticket("x", 1, "review");
        assert!(layout(&rail_at(424.0, 470.0), &Tickets::new([&elsewhere])).is_empty());
        // A prepared chip brings the stations, but no bar: no ticket yet.
        let one = Extras {
            preparing: 1,
            note: false,
        };
        let l = layout_with(&rail_at(424.0, 470.0), &Tickets::new([]), one);
        assert!(!l.is_empty());
        assert_eq!(l.preparing, [rect(20.0, 68.0, 180.0, 44.0)]);
        assert_eq!((l.well(Station::UpNext).unwrap().count, l.bar), (0, None));
        assert!(l.finished.unwrap().beads.is_empty());
    }

    #[test]
    fn rail_198_up_next_puts_needs_first_then_the_rails_order() {
        let a = needing("a", 1, &["c"]);
        let b = needing("b", 2, &[]);
        let c = needing("c", 3, &["w"]);
        let e = needing("e", 4, &[]);
        let w = in_status("w", 5, TicketStatus::Working);
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new([&a, &b, &c, &e, &w]));
        // a waits for c, which is in Up next too; c's need is working.
        assert_eq!(ids(&l, Station::UpNext), ["b", "c", "a", "e"]);
        let index: Vec<usize> = l
            .slots
            .iter()
            .filter(|s| s.station == Station::UpNext)
            .map(|s| s.index)
            .collect();
        assert_eq!(index, [0, 1, 2, 3]);
        // The rail's order is `since`, then number.
        let late = BoardTicket {
            since: 1.0,
            ..needing("late", 9, &[])
        };
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new([&b, &e, &late]));
        assert_eq!(ids(&l, Station::UpNext), ["late", "b", "e"]);
        // A loop (refused, TICKET-024) goes on from its first ticket.
        let x = needing("x", 1, &["y"]);
        let y = needing("y", 2, &["x"]);
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new([&y, &x]));
        assert_eq!(ids(&l, Station::UpNext), ["x", "y"]);
    }

    #[test]
    fn rail_042_width_to_spare_goes_to_up_next_as_more_columns() {
        let made: Vec<BoardTicket> = (1..=5).map(|n| ticket(&format!("t{n}"), n, "code")).collect();
        let w = in_status("w", 6, TicketStatus::Working);
        let mut all: Vec<&BoardTicket> = made.iter().collect();
        all.push(&w);
        let at = |rail: &BoardRail| {
            let l = layout(rail, &Tickets::new(all.iter().copied()));
            (
                l.well(Station::UpNext).unwrap().cols,
                l.slot("t5").unwrap().rect,
                l.slot("w").unwrap().rect.x,
            )
        };
        // 628 without checks: two Up next columns, filled left to right.
        let l = layout(&rail_at(628.0, 470.0), &Tickets::new(all.iter().copied()));
        let up: Vec<(f64, f64)> = l
            .slots
            .iter()
            .filter(|s| s.station == Station::UpNext)
            .map(|s| (s.rect.x, s.rect.y))
            .collect();
        assert_eq!(
            up,
            [
                (20.0, 68.0),
                (224.0, 68.0),
                (20.0, 122.0),
                (224.0, 122.0),
                (20.0, 176.0)
            ]
        );
        assert_eq!(l.wells[0].rect, rect(12.0, 40.0, 400.0, l.wells[1].rect.h));
        assert_eq!(at(&rail_at(628.0, 470.0)).2, 428.0);
        // One more for each whole 204.
        assert_eq!(at(&rail_at(831.0, 470.0)).0, 2);
        assert_eq!((at(&rail_at(832.0, 470.0)).0, at(&rail_at(832.0, 470.0)).2), (3, 632.0));
        // With Checking, 628 is just its three stations.
        let checked = at(&with_checks(rail_at(628.0, 470.0)));
        assert_eq!((checked.0, checked.1), (1, rect(20.0, 284.0, 180.0, 44.0)));
    }

    #[test]
    fn rail_205_a_narrow_rail_stacks_its_stations() {
        let a = ticket("a", 1, "code");
        let b = ticket("b", 2, "code");
        let w = in_status("w", 3, TicketStatus::Working);
        // Building, at 375, is narrower than its two stations (424).
        let l = layout(&rail_at(375.0, 240.0), &Tickets::new([&a, &b, &w]));
        assert!(l.stacked);
        let (up, work) = (l.well(Station::UpNext).unwrap(), l.well(Station::Working).unwrap());
        // Full width, 8 apart, top to bottom, one column each.
        assert_eq!(up.rect, rect(12.0, 40.0, 351.0, 136.0));
        assert_eq!(work.rect, rect(12.0, 184.0, 351.0, 122.0));
        assert_eq!(l.slot("a").unwrap().rect, rect(20.0, 68.0, 180.0, 44.0));
        assert_eq!(l.slot("b").unwrap().rect.y, 122.0);
        assert_eq!(l.slot("w").unwrap().rect, rect(20.0, 212.0, 180.0, 84.0));
        assert_eq!(work.label, rect(20.0, 192.0, 335.0, 14.0));
        // An empty station's well holds just its label: 8, 14, then 10.
        let l = layout(&with_checks(rail_at(375.0, 240.0)), &Tickets::new([&a]));
        assert_eq!(l.well(Station::Working).unwrap().rect, rect(12.0, 130.0, 351.0, 32.0));
        // With Checking, a rail under 628 stacks, as many columns in each
        // well as fit.
        let l = layout(&with_checks(rail_at(500.0, 240.0)), &Tickets::new([&a, &b, &w]));
        assert!(l.stacked);
        assert_eq!(l.wells.iter().map(|w| w.cols).collect::<Vec<_>>(), [2, 2, 2]);
        let (ra, rb) = (l.slot("a").unwrap().rect, l.slot("b").unwrap().rect);
        assert_eq!((ra.x, rb.x, rb.y), (20.0, 224.0, 68.0));
        // The Finished row and the bar follow the last well.
        let checking = l.well(Station::Checking).unwrap();
        let finished = l.finished.as_ref().unwrap();
        assert_eq!(finished.rect.y, checking.rect.y + checking.rect.h + 16.0);
    }

    #[test]
    fn rail_028_a_rail_narrower_than_220_is_drawn_220_wide() {
        let a = ticket("a", 1, "code");
        let old = rail_at(200.0, 470.0);
        let l = layout(&old, &Tickets::new([&a]));
        let rect_w = drawn_rect(&old, &Tickets::new([&a])).w;
        assert_eq!((l.width, drawn_width(&old), rect_w), (220.0, 220.0, 220.0));
        assert_eq!(l.slot("a").unwrap().rect, rect(20.0, 68.0, 180.0, 44.0));
        assert_eq!(l.wells[0].rect.w, 196.0);
        // Two beads fit a row there.
        assert_eq!(l.finished.unwrap().per_row, 2);
    }

    #[test]
    fn rail_204_the_finished_row_holds_beads_in_number_order() {
        let d5 = in_status("d5", 5, TicketStatus::Done);
        let d1 = in_status("d1", 1, TicketStatus::Done);
        let d3 = in_status("d3", 3, TicketStatus::Done);
        let p2 = moved("p2", 2, "review");
        let p4 = moved("p4", 4, "review");
        let mut cleared = rail_at(424.0, 240.0);
        cleared.cleared = vec!["p4".into()];
        let l = layout(&cleared, &Tickets::new([&d5, &d1, &d3, &p2, &p4]));
        let finished = l.finished.as_ref().unwrap();
        // No ticket in the stations: the wells hold their labels (32) and
        // run down to the room the rail was given (96 more); the row is 16
        // under them, its label beside its first row.
        assert_eq!(l.wells[0].rect, rect(12.0, 40.0, 196.0, 32.0 + 96.0));
        let top = 40.0 + 32.0 + 96.0 + 16.0;
        assert_eq!(finished.label, rect(20.0, top + 3.0, 66.0, 14.0));
        // Beads from 92 in, 48×20 and 6 apart, in number order; the cleared
        // place isn't drawn (RAIL-033).
        let beads: Vec<(&str, Option<&str>, f64)> = finished
            .beads
            .iter()
            .map(|b| (b.id.as_str(), b.moved_to.as_deref(), b.rect.x))
            .collect();
        assert_eq!(
            beads,
            [
                ("d1", None, 92.0),
                ("p2", Some("review"), 146.0),
                ("d3", None, 200.0),
                ("d5", None, 254.0)
            ]
        );
        assert!(
            finished
                .beads
                .iter()
                .all(|b| b.rect.y == top && (b.rect.w, b.rect.h) == (48.0, 20.0))
        );
        assert_eq!(l.counts.finished, 4);
        // A done ticket is still its ticket; a place isn't.
        assert_eq!(l.ticket_rect("d1"), Some(rect(92.0, top, 48.0, 20.0)));
        assert_eq!(l.ticket_rect("p2"), None);
        // They wrap in rows 26 apart: five fit across 424.
        let many: Vec<BoardTicket> = (1..=7)
            .map(|n| in_status(&format!("d{n}"), n, TicketStatus::Done))
            .collect();
        let l = layout(&rail_at(424.0, 240.0), &Tickets::new(&many));
        let finished = l.finished.unwrap();
        assert_eq!(finished.per_row, 5);
        let at = |i: usize| (finished.beads[i].rect.x, finished.beads[i].rect.y - finished.rect.y);
        assert_eq!((at(4), at(5), at(6)), ((308.0, 0.0), (92.0, 26.0), (146.0, 26.0)));
        assert_eq!(finished.rect.h, 46.0);
    }

    #[test]
    fn rail_204_with_none_finished_it_keeps_one_rows_room() {
        let a = ticket("a", 1, "code");
        let l = layout(&rail_at(424.0, 240.0), &Tickets::new([&a]));
        let finished = l.finished.unwrap();
        assert!(finished.beads.is_empty());
        assert_eq!((finished.rect.h, l.counts.finished), (20.0, 0));
    }

    #[test]
    fn rail_048_a_ticket_that_moved_on_is_a_dashed_bead() {
        let gone = moved("gone", 1, "review");
        let loose = BoardTicket {
            rail: String::new(),
            x: Some(500.0),
            y: Some(80.0),
            status: TicketStatus::Done,
            passed: vec!["code".into()],
            ..ticket("loose", 2, "code")
        };
        let further = BoardTicket {
            passed: vec!["code".into(), "review".into()],
            ..ticket("further", 3, "release")
        };
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new([&gone, &loose, &further]));
        let to = |id: &str| l.bead(id).unwrap().moved_to.clone();
        // Where it went from here: the next rail in its `passed`, else the
        // one it's on, or the board.
        assert_eq!(
            (to("gone"), to("loose"), to("further")),
            (Some("review".into()), Some(String::new()), Some("review".into()))
        );
        assert!(l.slots.is_empty());
        // Only places: the stations show, empty, and the bar counts them.
        assert_eq!((l.wells.len(), l.counts.finished, l.bar.is_some()), (2, 3, true));
        // A ticket that hasn't been here leaves nothing.
        let never = ticket("never", 4, "review");
        assert!(layout(&rail_at(424.0, 470.0), &Tickets::new([&never])).is_empty());
    }

    #[test]
    fn rail_025_the_status_bar_sits_16_under_the_finished_row() {
        let up: Vec<BoardTicket> = (1..=3).map(|n| ticket(&format!("u{n}"), n, "code")).collect();
        let w = in_status("w", 4, TicketStatus::Working);
        let n = in_status("n", 5, TicketStatus::NeedsYou);
        let c = in_status("c", 6, TicketStatus::Checking);
        let d = in_status("d", 7, TicketStatus::Done);
        let p = moved("p", 8, "review");
        let mut all: Vec<&BoardTicket> = up.iter().collect();
        all.extend([&w, &n, &c, &d, &p]);
        let tickets = Tickets::new(all.iter().copied());
        let rail = rail_at(628.0, 240.0);
        let l = layout(&rail, &tickets);
        let finished = l.finished.as_ref().unwrap();
        let bar = l.bar.unwrap();
        assert_eq!(bar, rect(20.0, finished.rect.y + 20.0 + 16.0, 588.0, 4.0));
        // The panel ends 16 under it.
        assert_eq!((l.height, l.note), (bar.y + 4.0 + 16.0, None));
        // One segment for each state with tickets, in the bar's order.
        assert_eq!(
            l.counts.parts(),
            [
                (BarPart::Finished, 2),
                (BarPart::Checking, 1),
                (BarPart::Working, 1),
                (BarPart::NeedsYou, 1),
                (BarPart::UpNext, 3)
            ]
        );
        assert_eq!(l.counts.total(), 8);
        let few = Counts {
            working: 2,
            ..Counts::default()
        };
        assert_eq!(few.parts(), [(BarPart::Working, 2)]);
        // An exception's line 6 under it, and the panel 16 under that: a
        // pause, waiting for the host, or what the window says.
        let l = layout(&paused(rail.clone()), &tickets);
        let note = l.note.unwrap();
        assert_eq!(note, rect(20.0, l.bar.unwrap().y + 4.0 + 6.0, 588.0, 14.0));
        assert_eq!(l.height, note.y + 14.0 + 16.0);
        let mut waits = rail.clone();
        waits.set_waits_for_host(&["u1".to_owned()]);
        assert_eq!(layout(&waits, &tickets).note, Some(note));
        let told = Extras {
            preparing: 0,
            note: true,
        };
        assert_eq!(layout_with(&rail, &tickets, told).note, Some(note));
    }

    #[test]
    fn rail_029_a_rail_grows_down_and_its_wells_take_the_room_it_was_given() {
        let one = ticket("a", 1, "code");
        // The default rail (470 tall) is taller than one ticket needs: the
        // wells run down, the Finished row and the bar stay at its foot.
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new([&one]));
        assert_eq!(l.height, 470.0);
        assert_eq!(l.wells[0].rect, rect(12.0, 40.0, 196.0, 358.0));
        assert_eq!(l.wells[1].rect.h, 358.0);
        assert_eq!(l.bar.unwrap().y, 470.0 - 16.0 - 4.0);
        // It holds six in Up next; a seventh grows it down, 54 a ticket.
        let made: Vec<BoardTicket> = (1..=8).map(|n| ticket(&format!("t{n}"), n, "code")).collect();
        let height = |n: usize| drawn_height(&rail_at(424.0, 470.0), &Tickets::new(&made[..n]));
        assert_eq!((height(6), height(7), height(8)), (470.0, 518.0, 572.0));
        // From the last chip: 10 to the wells' end, 16 to the Finished row,
        // 20 of beads, 16 to the bar, 4 of bar and 16 to the panel's end.
        let l = layout(&rail_at(424.0, 470.0), &Tickets::new(&made));
        let last = l.slots.iter().map(|s| s.rect.y + s.rect.h).fold(0.0, f64::max);
        assert_eq!(l.height - last, 10.0 + 16.0 + 20.0 + 16.0 + 4.0 + 16.0);
        assert_eq!(drawn_rect(&rail_at(424.0, 470.0), &Tickets::new(&made)).h, 572.0);
        // Never shorter than it was given.
        assert_eq!(drawn_height(&rail_at(424.0, 900.0), &Tickets::new(&made)), 900.0);
        // Stacked, the last well takes the room.
        let l = layout(&rail_at(300.0, 600.0), &Tickets::new([&one]));
        let (up, work) = (&l.wells[0], &l.wells[1]);
        assert_eq!((up.rect.h, work.rect.y), (82.0, 130.0));
        assert_eq!(work.rect.y + work.rect.h + 16.0, l.finished.as_ref().unwrap().rect.y);
        assert_eq!(l.height, 600.0);
    }

    #[test]
    fn ticket_066_prepared_chips_come_after_up_next() {
        let a = ticket("a", 1, "code");
        let b = ticket("b", 2, "code");
        let w = in_status("w", 3, TicketStatus::Working);
        let rail = rail_at(628.0, 240.0);
        let tickets = Tickets::new([&a, &b, &w]);
        let without = layout(&rail, &tickets);
        let three = Extras {
            preparing: 3,
            note: false,
        };
        let l = layout_with(&rail, &tickets, three);
        // The tickets stay where they were; the chips fill on after them.
        assert_eq!(l.slots, without.slots);
        assert_eq!(
            l.preparing,
            [
                rect(20.0, 122.0, 180.0, 44.0),
                rect(224.0, 122.0, 180.0, 44.0),
                rect(20.0, 176.0, 180.0, 44.0)
            ]
        );
        // Up next's label counts its tickets, not the chips.
        assert_eq!(l.well(Station::UpNext).unwrap().count, 2);
        // The first is where the ticket lands.
        let c = ticket("c", 4, "code");
        let landed = layout(&rail, &Tickets::new([&a, &b, &w, &c]));
        assert_eq!(landed.slot("c").unwrap().rect, l.preparing[0]);
        // They grow the rail as tickets do.
        assert_eq!((without.height, l.height), (240.0, 302.0));
    }

    #[test]
    fn ticket_027_a_ticket_dropped_in_lands_at_the_end_of_up_next() {
        let a = ticket("a", 1, "code");
        let b = ticket("b", 2, "code");
        let w = in_status("w", 3, TicketStatus::Working);
        let x = BoardTicket {
            status: TicketStatus::Done,
            passed: vec!["review".into()],
            ..ticket("x", 4, "review")
        };
        let rail = rail_at(424.0, 470.0);
        let none = Extras::default();
        // Waiting there from now: after a and b.
        let tickets = Tickets::new([&a, &b, &w, &x]);
        assert_eq!(
            drop_slot(&rail, &tickets, &x, 1000.0, none),
            rect(20.0, 176.0, 180.0, 44.0)
        );
        // Before a ticket there that needs it (RAIL-198).
        let b_needs_x = needing("b", 2, &["x"]);
        let needs = Tickets::new([&a, &b_needs_x, &w, &x]);
        assert_eq!(
            drop_slot(&rail, &needs, &x, 1000.0, none),
            rect(20.0, 122.0, 180.0, 44.0)
        );
        // Before the chips being prepared.
        let two = Extras {
            preparing: 2,
            note: false,
        };
        let before = layout_with(&rail, &tickets, two);
        assert_eq!(drop_slot(&rail, &tickets, &x, 1000.0, two), before.preparing[0]);
        // A loose ticket lands the same way.
        let loose = BoardTicket {
            x: Some(900.0),
            y: Some(40.0),
            ..ticket("l", 5, "")
        };
        let tickets = Tickets::new([&a, &b, &loose]);
        assert_eq!(
            drop_slot(&rail, &tickets, &loose, 1000.0, none),
            rect(20.0, 176.0, 180.0, 44.0)
        );
    }

    #[test]
    fn rail_002_rail_206_stations_want_424_or_628() {
        assert_eq!((stations_width(2), stations_width(3)), (424.0, 628.0));
        let a = ticket("a", 1, "code");
        let tickets = Tickets::new([&a]);
        assert_eq!(ideal_width(&rail_at(375.0, 470.0), &tickets), 424.0);
        assert_eq!(ideal_width(&with_checks(rail_at(424.0, 470.0)), &tickets), 628.0);
        // Getting Checking makes a 424 rail too narrow, so it stacks until
        // it widens.
        assert!(layout(&with_checks(rail_at(424.0, 470.0)), &tickets).stacked);
    }

    #[test]
    fn rail_206_a_narrow_rail_widens_when_the_room_to_its_right_is_clear() {
        let a = ticket("a", 1, "code");
        let tickets = Tickets::new([&a]);
        let building = rail_at(375.0, 470.0);
        assert_eq!(widen_to(&building, &tickets, &[], None), Some(424.0));
        // Something within 16 of where its new edge would be stops it.
        let note = |x: f64| rect(x, 100.0, 200.0, 100.0);
        assert_eq!(widen_to(&building, &tickets, &[note(441.0)], None), Some(424.0));
        assert_eq!(widen_to(&building, &tickets, &[note(439.0)], None), None);
        // Under it only as far down as it would be drawn.
        let under = |y: f64| rect(400.0, y, 100.0, 50.0);
        assert_eq!(widen_to(&building, &tickets, &[under(487.0)], None), Some(424.0));
        assert_eq!(widen_to(&building, &tickets, &[under(485.0)], None), None);
        // The dock, 32 clear.
        let dock = |x: f64| Some(rect(x, 0.0, 300.0, 900.0));
        assert_eq!(widen_to(&building, &tickets, &[], dock(457.0)), Some(424.0));
        assert_eq!(widen_to(&building, &tickets, &[], dock(455.0)), None);
        // One as wide as its stations stays as it is; one with checks wants
        // 628.
        assert_eq!(widen_to(&rail_at(424.0, 470.0), &tickets, &[], None), None);
        let checked = with_checks(rail_at(424.0, 470.0));
        assert_eq!(widen_to(&checked, &tickets, &[], None), Some(628.0));
    }

    /// Whether two boxes overlap by more than a hair (touching is fine).
    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.w - 1e-9 && b.x < a.x + a.w - 1e-9 && a.y < b.y + b.h - 1e-9 && b.y < a.y + a.h - 1e-9
    }

    /// Whether `inner` is inside `outer`, at least `margin` in from its
    /// sides.
    fn inside(inner: Rect, outer: Rect, margin: f64) -> bool {
        inner.x >= outer.x + margin - 1e-9
            && inner.y >= outer.y - 1e-9
            && inner.x + inner.w <= outer.x + outer.w - margin + 1e-9
            && inner.y + inner.h <= outer.y + outer.h + 1e-9
    }

    /// Each station's tickets as they read, top to bottom and left to
    /// right, then the beads the same way.
    fn reading_order(l: &Layout) -> Vec<Vec<String>> {
        let read = |mut rs: Vec<(Rect, String)>| {
            rs.sort_by(|a, b| a.0.y.total_cmp(&b.0.y).then(a.0.x.total_cmp(&b.0.x)));
            rs.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
        };
        let mut out: Vec<Vec<String>> = [Station::UpNext, Station::Working, Station::Checking]
            .into_iter()
            .map(|st| {
                read(
                    l.slots
                        .iter()
                        .filter(|s| s.station == st)
                        .map(|s| (s.rect, s.id.clone()))
                        .collect(),
                )
            })
            .collect();
        out.push(read(
            l.finished
                .iter()
                .flat_map(|f| &f.beads)
                .map(|b| (b.rect, b.id.clone()))
                .collect(),
        ));
        out
    }

    /// What every layout keeps to: nothing overlaps; each chip is in its
    /// well, 8 from its sides and under its label; everything is inside
    /// the panel, under the header; the Finished row comes 16 under the
    /// wells and the bar under it, the panel ending 16 under the last of
    /// them; Up next has needs first; and each ticket and place is drawn
    /// once.
    fn assert_sound(l: &Layout, rail: &BoardRail, tickets: &Tickets<'_>, extras: Extras, case: usize) {
        let panel = rect(0.0, 0.0, l.width, l.height);
        let body = rect(0.0, HEADER_H, l.width, l.height - HEADER_H);
        assert!(l.height >= rail.h, "case {case}: shorter than it was given");
        assert_eq!(l.width, rail.w.max(MIN_W), "case {case}");
        if l.is_empty() {
            assert!(
                l.slots.is_empty() && l.preparing.is_empty() && l.bar.is_none(),
                "case {case}"
            );
            assert_eq!(extras.preparing, 0, "case {case}");
            return;
        }
        let mut boxes: Vec<(String, Rect)> = Vec::new();
        for (i, a) in l.wells.iter().enumerate() {
            let name = format!("case {case}: {:?}", a.station);
            assert!(inside(a.rect, body, PAD - WELL_PAD), "{name} well leaves the panel");
            assert!(inside(a.label, a.rect, LABEL_INSET), "{name} label leaves its well");
            for b in &l.wells[i + 1..] {
                assert!(!overlap(a.rect, b.rect), "{name} well over {:?}'s", b.station);
            }
            boxes.push((format!("{:?} label", a.station), a.label));
        }
        let chips = l.slots.iter().map(|s| (s.id.clone(), s.station, s.rect)).chain(
            l.preparing
                .iter()
                .map(|r| ("preparing".to_owned(), Station::UpNext, *r)),
        );
        for (id, station, r) in chips {
            let well = l.well(station).unwrap().rect;
            let name = format!("case {case}: {id}");
            assert!(inside(r, well, WELL_PAD), "{name} leaves its well");
            assert!(r.y >= well.y + CHIPS_TOP - 1e-9, "{name} over its well's label");
            assert!(
                r.y + r.h <= well.y + well.h - WELL_END + 1e-9,
                "{name} at its well's end"
            );
            assert!(inside(r, panel, PAD), "{name} leaves the panel");
            assert_eq!((r.w, r.h), (CHIP_W, station.chip_h()), "{name}");
            boxes.push((id, r));
        }
        let wells_end = l.wells.iter().map(|w| w.rect.y + w.rect.h).fold(0.0, f64::max);
        let finished = l.finished.as_ref().unwrap();
        assert_eq!(finished.rect.y, wells_end + FINISHED_GAP, "case {case}");
        assert!(
            inside(finished.rect, panel, PAD),
            "case {case}: the Finished row leaves the panel"
        );
        boxes.push(("Finished label".to_owned(), finished.label));
        for b in &finished.beads {
            assert!(
                inside(b.rect, finished.rect, 0.0),
                "case {case}: bead {} leaves its row",
                b.id
            );
            boxes.push((b.id.clone(), b.rect));
        }
        let mut last = finished.rect.y + finished.rect.h;
        for (name, r) in [("bar", l.bar), ("note", l.note)] {
            if let Some(r) = r {
                assert!(r.y >= last, "case {case}: {name} over what's above it");
                assert!(inside(r, panel, PAD), "case {case}: {name} leaves the panel");
                last = r.y + r.h;
                boxes.push((name.to_owned(), r));
            }
        }
        assert_eq!(l.height, last + FOOT, "case {case}: the panel ends 16 under its foot");
        for (i, (a, ra)) in boxes.iter().enumerate() {
            for (b, rb) in &boxes[i + 1..] {
                assert!(!overlap(*ra, *rb), "case {case}: {a} {ra:?} over {b} {rb:?}");
            }
        }

        // Each ticket on the rail and each place once; the counts agree.
        let drawn: Vec<&str> = l
            .slots
            .iter()
            .map(|s| s.id.as_str())
            .chain(finished.beads.iter().map(|b| b.id.as_str()))
            .collect();
        let unique: HashSet<&str> = drawn.iter().copied().collect();
        assert_eq!(unique.len(), drawn.len(), "case {case}: a ticket drawn twice");
        let on = tickets.on_rail(&rail.id).len();
        assert_eq!(drawn.len(), on + places(rail, tickets).len(), "case {case}");
        assert_eq!(l.counts.total(), drawn.len(), "case {case}");
        assert_eq!(l.preparing.len(), extras.preparing, "case {case}");
        assert_eq!(l.well(Station::UpNext).unwrap().count, l.counts.up_next, "case {case}");
        assert_eq!(l.bar.is_some(), l.counts.total() > 0, "case {case}");
        // RAIL-198: in Up next, each after what it needs there.
        for s in l.slots.iter().filter(|s| s.station == Station::UpNext) {
            for n in &tickets.get(&s.id).unwrap().needs {
                if let Some(need) = l.slot(n).filter(|n| n.station == Station::UpNext) {
                    assert!(need.index < s.index, "case {case}: {} before its need {n}", s.id);
                }
            }
        }
    }

    #[test]
    fn rail_197_every_layout_keeps_its_slots_apart() {
        // Made-up rails: up to 40 tickets in every status, each needing up
        // to two made before it, some moved on and some of those cleared,
        // with and without checks, a pause, an exception's line or prepared
        // chips, as tall as 240 to 900, each at two widths from 220 to 1200.
        let mut seed: u64 = 7;
        let mut next = |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let statuses = [
            TicketStatus::Waiting,
            TicketStatus::Waiting,
            TicketStatus::Working,
            TicketStatus::NeedsYou,
            TicketStatus::Checking,
            TicketStatus::Done,
        ];
        let cases = 600;
        let (mut stacked, mut side_by_side) = (0, 0);
        for case in 0..cases {
            let count = next(41) as u32;
            let mut made: Vec<BoardTicket> = Vec::new();
            for i in 1..=count {
                let mut needs: Vec<String> = Vec::new();
                for _ in 0..next(3) {
                    if i > 1 {
                        let n = format!("t{}", 1 + next(u64::from(i - 1)));
                        if !needs.contains(&n) {
                            needs.push(n);
                        }
                    }
                }
                let mut t = BoardTicket {
                    needs,
                    status: statuses[next(statuses.len() as u64) as usize],
                    since: next(50) as f64,
                    ..ticket(&format!("t{i}"), i, "code")
                };
                match next(8) {
                    // Moved on from here, to keep a place.
                    0 => {
                        t.rail = "review".into();
                        t.passed = vec!["code".into()];
                    }
                    // Never here.
                    1 => t.rail = "review".into(),
                    _ => {}
                }
                made.push(t);
            }
            let mut shown = BoardRail {
                h: 240.0 + next(661) as f64,
                ..rail("code")
            };
            if next(2) == 0 {
                shown = with_checks(shown);
            }
            if next(4) == 0 {
                shown = paused(shown);
            }
            shown.cleared = made
                .iter()
                .filter(|t| t.rail != "code" && next(3) == 0)
                .map(|t| t.id.clone())
                .collect();
            let extras = Extras {
                preparing: next(4) as usize,
                note: next(5) == 0,
            };
            let tickets = Tickets::new(&made);
            let mut orders = Vec::new();
            for _ in 0..2 {
                let at = BoardRail {
                    w: 220.0 + next(981) as f64,
                    ..shown.clone()
                };
                let l = layout_with(&at, &tickets, extras);
                assert_sound(&l, &at, &tickets, extras, case);
                match (l.is_empty(), l.stacked) {
                    (true, _) => {}
                    (false, true) => stacked += 1,
                    (false, false) => side_by_side += 1,
                }
                orders.push(reading_order(&l));
            }
            assert_eq!(orders[0], orders[1], "case {case}: the order changed with the width");
        }
        assert!(cases >= 400);
        assert!(
            stacked > 100 && side_by_side > 400,
            "{stacked} stacked, {side_by_side} side by side"
        );
    }
}
