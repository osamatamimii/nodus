//! Rails (spec 23): work queues on the board that run tickets. A ticket is
//! the work; by default each gets a fresh Claude session of its own, in a
//! worktree of its own, that ends with a pull request and a short report
//! on the ticket. A rail draws its tickets as a small dependency diagram,
//! runs each once what it needs is done, as many at a time as its pace
//! allows, and sends finished ones along its arrows: to the next rail, to a
//! session, or onto a sticky note.
//!
//! The modules here are pure: [`order`] says what runs when, [`diagram`]
//! where each ticket is drawn ([`stations`] where it will be, once the
//! rail's panel draws stations), [`outputs`] what a finished ticket does,
//! [`text`] and [`brain`] what sessions are told. The [`Board`] methods
//! below keep rails and tickets as the window and the core change them,
//! [`loose`]'s a ticket made on the board and run where it is, and
//! [`held`]'s the tickets a view holds; the core steps the rails and starts
//! their sessions.

mod arrows;
pub mod brain;
pub mod checks;
mod create_rail;
mod create_ticket;
pub mod diagram;
pub mod held;
pub mod loose;
pub mod order;
pub mod outputs;
pub mod setup;
pub mod state;
pub mod stations;
pub mod text;
mod tools;
mod turns;

use std::collections::HashSet;

use nodus_domain::js::{self, slice_utf16, trim};
use nodus_domain::{
    BoardNode, BoardNote, BoardRail, BoardSnapshot, BoardTicket, CreatedBy, Event, PauseWhy, RailChecks, RailEventKind,
    RailMode, RailPause, RailProcessor, Rect, SessionKind, TicketSource, TicketSourceKind, TicketStatus,
    TicketWorktree, Transfer,
};
use nodus_store::BoardState;
use serde::{Deserialize, Serialize};
use serde_json::Map;

pub use arrows::RailMessage;
pub use create_rail::MadeRail;
pub use held::IN_A_VIEW;
pub use order::Tickets;
pub use setup::{GuessContext, RailSetUp, SetupContext};
pub use tools::{MarkedDone, NOT_ON_A_TICKET, SAY_WHICH_TICKET, YOURS_AT_WORK};

use crate::archive::archive_node;
use crate::board::Board;
use crate::cards::set;
use crate::geometry::{GAP, Point, Size, card_size, dock_rect, find_free_spot, find_spot_beside};
use crate::notes::{obstacles, rightmost_card};
use crate::{BoardError, Effects};

/// RAIL-006's errors.
pub const RAIL_GONE: &str = "That rail is gone";
/// What a server board's tickets in views say (SRV-233), and an app from
/// before rails were on server boards says of every rail command there.
pub const NOT_ON_SERVERS: &str = "Rails aren’t on server boards yet";
/// RAIL-160, SRV-222: what an app says of a rail command on the board of a
/// server whose hello doesn't say `rails`.
pub const UPDATE_THE_SERVER: &str = "Rails aren’t on server boards yet. Update the server in Settings → Servers.";
pub const TICKET_GONE: &str = "That ticket is gone";
pub const LINK_GONE: &str = "That link is gone";
/// TICKET-023: a ticket needs both.
pub const NEEDS_TITLE_AND_BRIEF: &str = "Give it a title and a brief";
/// TICKET-015: a dropped session with nothing to do next.
pub const SAY_THE_STEP: &str = "Say what it should do next";
/// RAIL-134: what a pace can be.
pub const PACE_RANGE: &str = "The pace is a whole number from 1 to 8";
/// RAIL-102, RAIL-149: what a `moves` chip says while its rail leads to
/// other rails.
pub const MOVES_ALONE: &str =
    "Moves when a ticket goes only this way. Sent along more than one arrow that moves, it’s copied.";
/// TICKET-028: why a working ticket can't be dragged to another rail.
pub const STILL_WORKING: &str = "It’s working. Wait for it, or use Mark done.";
/// 28 CHECK-011: why a checking ticket can't be moved.
pub const BEING_CHECKED: &str = "It’s being checked. Wait for it, or use Mark done.";
/// TICKET-032: why a loose ticket can't be retried or marked done.
pub const NOT_ON_A_RAIL: &str = "It isn’t on a rail. Drop it on one first.";

const SIZE: Size = Size {
    w: BoardRail::W,
    h: BoardRail::H,
};

/// TICKET-002: the board's next ticket number, kept as `lastTicket` so a
/// deleted ticket's is never given again.
pub fn take_number(board: &mut BoardState) -> u32 {
    let highest = board.tickets.values().map(|t| t.number).max().unwrap_or(0);
    board.last_ticket = board.last_ticket.max(highest) + 1;
    board.last_ticket
}

/// The box each rail is drawn in, oldest first (RAIL-029): what links hold,
/// and what notes, views and drawings keep clear of (RAIL-020).
pub fn rail_rects(board: &BoardState) -> Vec<(&BoardRail, Rect)> {
    let tickets = Tickets::new(board.tickets.values());
    let mut rails: Vec<&BoardRail> = board.rails.values().collect();
    rails.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    rails
        .into_iter()
        .map(|r| (r, diagram::drawn_rect(r, &tickets)))
        .collect()
}

/// RAIL-123: whether a rail's brain is a session on the board.
pub fn brain_on_board(board: &BoardState, rail: &BoardRail) -> bool {
    rail.mode == RailMode::Brain
        && rail
            .brain_id
            .as_deref()
            .and_then(|id| board.nodes.get(id))
            .is_some_and(|n| !n.archived)
}

/// RAIL-002: `Rail`, or `Rail 2`, `Rail 3`… when that's taken on the board.
pub fn new_rail_name(board: &BoardState) -> String {
    let taken = |name: &str| board.rails.values().any(|r| trim(&r.name) == name);
    if !taken(BoardRail::NAME) {
        return BoardRail::NAME.to_owned();
    }
    (2..)
        .map(|n| format!("{} {n}", BoardRail::NAME))
        .find(|name| !taken(name))
        .expect("a free name")
}

/// RAIL-001: a board keeps at most 50 rails.
fn room_for_a_rail(board: &BoardState) -> Result<(), BoardError> {
    if board.rails.values().count() >= BoardRail::MAX {
        return Err(BoardError::Invalid(format!(
            "A board holds at most {} rails",
            BoardRail::MAX
        )));
    }
    Ok(())
}

/// RAIL-012: what a new rail keeps clear of besides the dock: the board's
/// things (its rails among them), frames and goals.
fn rail_obstacles(board: &BoardState) -> Vec<Rect> {
    let mut around = obstacles(board, None);
    around.extend(crate::frames::board_frames(board).into_iter().map(|(_, r)| r));
    around.extend(board.goals.values().map(nodus_domain::BoardGoal::rect));
    around
}

/// RAIL-002: a new rail called `name` on the board, its top-left corner at
/// `spot`, rounded.
fn put_rail(board: &mut BoardState, name: &str, spot: Point, now: f64) -> BoardRail {
    let rail = BoardRail::new(
        &uuid::Uuid::new_v4().to_string(),
        name,
        js::round(spot.x),
        js::round(spot.y),
        now,
    );
    board.rails.insert(rail.id.clone(), rail.clone());
    rail
}

/// RAIL-001: a rail's name as it's kept: trimmed, up to 60, `Rail` when empty.
fn rail_name(name: &str) -> String {
    let name = slice_utf16(trim(name), 0, BoardRail::NAME_MAX);
    if name.is_empty() {
        BoardRail::NAME.to_owned()
    } else {
        name
    }
}

/// A text as a ticket keeps it: trimmed, cut to `max`.
fn clip(text: &str, max: usize) -> String {
    slice_utf16(trim(text), 0, max)
}

/// TICKET-013, TICKET-014: a text's first line with words, cut to a title.
pub fn first_line(text: &str) -> String {
    let line = text.lines().map(trim).find(|l| !l.is_empty()).unwrap_or_default();
    clip(line, BoardTicket::TITLE_MAX)
}

/// TICKET-001: a list as a ticket keeps it: each item trimmed and cut, the
/// empty ones left out, at most `count` of them.
fn clean_list(items: &[String], each: usize, count: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let item = clip(item, each);
        if !item.is_empty() && !out.contains(&item) && out.len() < count {
            out.push(item);
        }
    }
    out
}

/// A ticket to put on a rail (`rails:add-ticket`, a note, a session's
/// `add_tickets`), as the wire carries it too (SRV-221).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTicket {
    /// Its id, when the caller picked one so later tickets in the same call
    /// can need it; a new one otherwise.
    #[serde(skip)]
    pub id: Option<String>,
    /// TICKET-013: the brief's first line when there's none.
    #[serde(default)]
    pub title: Option<String>,
    pub brief: String,
    #[serde(default)]
    pub done_when: Vec<String>,
    /// The tickets it waits for, by id.
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub links: Vec<String>,
    #[serde(skip, default = "from_you")]
    pub source: TicketSource,
}

fn from_you() -> TicketSource {
    TicketSource::of(TicketSourceKind::You)
}

impl NewTicket {
    /// A ticket from the user, written as `brief`.
    pub fn from_you(brief: &str) -> Self {
        Self {
            id: None,
            title: None,
            brief: brief.to_owned(),
            done_when: Vec::new(),
            needs: Vec::new(),
            links: Vec::new(),
            source: from_you(),
        }
    }
}

/// `rails:change`'s patch (RAIL-006).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailPatch {
    pub name: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub w: Option<f64>,
    pub h: Option<f64>,
    pub pace: Option<f64>,
    pub processor: Option<RailProcessor>,
    pub job: Option<String>,
    /// RAIL-172: written by ⌘Z and ⇧⌘Z of a draft (RAIL-186); a job
    /// changed without it takes it away.
    pub does: Option<String>,
    pub mode: Option<RailMode>,
    /// The user's pause, or going on, also from the usage limit (RAIL-093).
    pub paused: Option<bool>,
    /// 28 CHECK-007: its whole checks, or `null` for none.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "nodus_domain::nullable")]
    pub checks: Option<Option<RailChecks>>,
}

/// `rails:change-ticket`'s patch (RAIL-006).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TicketPatch {
    pub title: Option<String>,
    pub brief: Option<String>,
    pub done_when: Option<Vec<String>>,
    pub needs: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
}

/// What `Retry` asks of the core (RAIL-084): the message to deliver into
/// the ticket's session, which the core hands the ticket over to (RAIL-068).
/// None when the ticket is waiting again instead, to start as any other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    pub ticket_id: String,
    pub session_id: String,
    pub prompt: String,
}

/// TICKET-024, RAIL-132: a ticket's needs, checked: each on the board (or
/// among `also`, tickets being added with it), once, at most 20. A ticket
/// with no number yet, held in a view, can't be needed (TICKET-052).
fn checked_needs(board: &BoardState, needs: &[String], also: &[String]) -> Result<Vec<String>, BoardError> {
    let mut out: Vec<String> = Vec::new();
    for need in needs {
        let need = trim(need);
        let numbered = board.tickets.get(need).is_some_and(|t| t.number > 0);
        if !numbered && !also.iter().any(|a| a == need) {
            return Err(BoardError::Invalid(format!("There’s no ticket {need} on this board")));
        }
        if !out.iter().any(|n| n == need) && out.len() < BoardTicket::NEEDS_MAX {
            out.push(need.to_owned());
        }
    }
    Ok(out)
}

/// TICKET-025: a ticket off the board. Its sessions go to the archive,
/// stopped first (RAIL-142); a rail's own session or brain stays, no longer
/// on it. Tickets that needed it lose that need.
pub fn delete_ticket(board: &mut BoardState, ticket_id: &str, now: f64, effects: &mut Effects) -> bool {
    let Some(ticket) = board.tickets.shift_remove(ticket_id) else {
        return false;
    };
    let rails_own: HashSet<String> = board
        .rails
        .values()
        .flat_map(|r| [r.session_id.clone(), r.brain_id.clone()])
        .flatten()
        .collect();
    for session in &ticket.sessions {
        if rails_own.contains(session) {
            if let Some(node) = board.nodes.get_mut(session)
                && node.ticket().as_deref() == Some(ticket_id)
            {
                node.set_ticket(None);
                effects.stop.push(session.clone());
            }
            continue;
        }
        archive_node(board, session, now, effects);
    }
    for t in board.tickets.values_mut() {
        t.needs.retain(|n| n != ticket_id);
        t.brain_needs.shift_remove(ticket_id);
    }
    true
}

/// RAIL-065, RAIL-066: [`Board::finish`] on the board. `asking` is the
/// session that asked for it mid-turn (`mark_ticket_done`, RAIL-171): its
/// process is never stopped, even where a fresh rail's would be.
pub(crate) fn finish_on(
    board: &mut BoardState,
    ticket_id: &str,
    stop_working: bool,
    asking: Option<&str>,
    now: f64,
    effects: &mut Effects,
) -> Result<BoardTicket, BoardError> {
    let Some(mut ticket) = board.tickets.get(ticket_id).cloned() else {
        return Err(BoardError::Invalid(TICKET_GONE.into()));
    };
    if ticket.is_done() {
        return Ok(ticket);
    }
    let card_prs: Vec<String> = ticket
        .sessions
        .iter()
        .filter_map(|s| board.nodes.get(s))
        .flat_map(BoardNode::prs)
        .map(|pr| pr.url)
        .collect();
    let working = ticket.status == TicketStatus::Working;
    outputs::ticket_done(&mut ticket, &card_prs, now);
    // RAIL-124: and its rail's brain hears of it.
    let summary = ticket.results.summary.clone().unwrap_or_default();
    brain::heard(board, &ticket.rail, ticket_id, RailEventKind::Done, &summary, now);
    // VIEW-178: and the brain of the view it was made in.
    held::heard_done(board, &ticket, now);
    release_session(board, &ticket, working && stop_working, asking, effects);
    board.tickets.insert(ticket.id.clone(), ticket.clone());
    Ok(ticket)
}

/// RAIL-066, 28 CHECK-010: a ticket's latest session lets go of it as its
/// try is over: a rail's one session goes on to its next ticket, and any
/// other session on a rail has its process stopped. `stop_turn` stops a
/// rail's one session too, mid-turn (`Mark done`); `asking`, the session
/// that asked for it mid-turn, is never stopped.
pub(crate) fn release_session(
    board: &mut BoardState,
    ticket: &BoardTicket,
    stop_turn: bool,
    asking: Option<&str>,
    effects: &mut Effects,
) {
    let rails_own = board
        .rails
        .get(&ticket.rail)
        .is_some_and(|r| r.session_id.as_deref() == ticket.latest_session());
    if let Some(session) = ticket.latest_session()
        && let Some(node) = board.nodes.get_mut(session)
        && node.ticket().as_deref() == Some(ticket.id.as_str())
    {
        if rails_own {
            node.set_ticket(None);
        }
        if (stop_turn || (!rails_own && ticket.on_rail())) && asking != Some(session) {
            effects.stop.push(session.to_owned());
        }
    }
}

/// TICKET-027, TICKET-030: a ticket taken off its rail by hand lets go of a
/// session still on it (waiting for the user mid-turn, or idle after a
/// failed try): it's stopped, so two never work in its worktree. A rail's
/// one session lets go of it and stays, stopped only mid-turn.
fn let_go(board: &mut BoardState, ticket: &BoardTicket, effects: &mut Effects) {
    let rails_own = board
        .rails
        .get(&ticket.rail)
        .is_some_and(|r| r.session_id.as_deref() == ticket.latest_session());
    let mid_turn = order::takes_a_place(ticket);
    if let Some(session) = ticket.latest_session()
        && let Some(node) = board.nodes.get_mut(session)
        && node.ticket().as_deref() == Some(ticket.id.as_str())
    {
        if rails_own {
            node.set_ticket(None);
        }
        if mid_turn || !rails_own {
            effects.stop.push(session.to_owned());
        }
    }
}

/// TICKET-015: whether a card can be put on a rail: a Claude session on the
/// board that isn't a run, a view's brain, the coordinator, a goal's or
/// already working for a rail.
pub fn takes_session(board: &BoardState, session_id: &str) -> bool {
    let Some(node) = board.nodes.get(session_id) else {
        return false;
    };
    node_takes(node)
        && !board.coordinators.values().any(|c| c.session_id == session_id)
        && !board.goals.values().any(|g| g.session_id == session_id)
}

/// TICKET-015, as the window has the board: whether a card let go over a
/// rail asks for its next step, rather than going back where it was.
pub fn takes_card(board: &BoardSnapshot, session_id: &str) -> bool {
    board
        .cards
        .iter()
        .find(|c| c.node.session_id == session_id)
        .is_some_and(|c| node_takes(&c.node))
        && board.coordinator.as_ref().is_none_or(|c| c.session_id != session_id)
        && !board.goals.iter().any(|g| g.session_id == session_id)
}

/// A Claude session on the board, not a run, a view's brain or one
/// already working for a rail; the coordinator's and goals' are looked
/// for beside it.
fn node_takes(node: &BoardNode) -> bool {
    !node.archived
        && node.kind != Some(SessionKind::Terminal)
        && !set(node.run_of.as_deref())
        && !set(node.view_of.as_deref())
        && node.rail().is_none()
}

/// TICKET-013, TICKET-017: tickets put on a rail in the order given, each
/// waiting there from now with the board's next number. A need may be a
/// ticket on the board or one given earlier in the same call (by the id the
/// caller gave it). Nothing is added when one fails. The rail's brain hears
/// they arrived (RAIL-124).
pub fn put_tickets(
    board: &mut BoardState,
    rail_id: &str,
    new: &[NewTicket],
    now: f64,
) -> Result<Vec<BoardTicket>, BoardError> {
    let made = put(board, rail_id, new, now)?;
    for t in &made {
        brain::heard(board, rail_id, &t.id, RailEventKind::Arrived, "", now);
    }
    Ok(made)
}

/// [`put_tickets`], with nothing for the rail's brain to hear: its own
/// split's parts (RAIL-125).
fn put(board: &mut BoardState, rail_id: &str, new: &[NewTicket], now: f64) -> Result<Vec<BoardTicket>, BoardError> {
    if !board.rails.contains_key(rail_id) {
        return Err(BoardError::Invalid(RAIL_GONE.into()));
    }
    make(board, rail_id, new, now)
}

/// New tickets on `rail_id` (empty for none, TICKET-035), each waiting
/// from now with the board's next number. Nothing is made when one fails.
fn make(board: &mut BoardState, rail_id: &str, new: &[NewTicket], now: f64) -> Result<Vec<BoardTicket>, BoardError> {
    if board.tickets.values().count() + new.len() > BoardTicket::MAX {
        return Err(BoardError::Invalid(format!(
            "A board holds at most {} tickets",
            BoardTicket::MAX
        )));
    }
    let mut made: Vec<BoardTicket> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for n in new {
        let brief = clip(&n.brief, BoardTicket::BRIEF_MAX);
        let title = match n.title.as_deref().map(first_line) {
            Some(title) if !title.is_empty() => title,
            _ => first_line(&brief),
        };
        if title.is_empty() || brief.is_empty() {
            return Err(BoardError::Invalid(NEEDS_TITLE_AND_BRIEF.into()));
        }
        let id = n.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if board.tickets.contains_key(&id) || ids.contains(&id) {
            return Err(BoardError::Invalid(
                "A ticket with that id is already on the board".into(),
            ));
        }
        let needs = checked_needs(board, &n.needs, &ids)?;
        if needs.contains(&id) {
            return Err(BoardError::Invalid("A ticket can’t need itself".into()));
        }
        ids.push(id.clone());
        made.push(BoardTicket {
            id,
            number: 0,
            title,
            brief,
            done_when: clean_list(&n.done_when, BoardTicket::CHECK_MAX, BoardTicket::CHECKS_MAX),
            needs,
            brain_needs: Default::default(),
            links: clean_list(&n.links, BoardTicket::LINK_MAX, BoardTicket::LINKS_MAX),
            key: None,
            url: None,
            source: n.source.clone(),
            rail: rail_id.to_owned(),
            x: None,
            y: None,
            view: None,
            status: TicketStatus::Waiting,
            since: now,
            looked: false,
            tries: 0,
            reason: None,
            report: None,
            results: Default::default(),
            sessions: Vec::new(),
            worktree: None,
            copied_from: None,
            passed: Vec::new(),
            step: None,
            done_at: None,
            start_commit: None,
            check_run: None,
            passes: Vec::new(),
            created_at: now,
            extra: Map::new(),
        });
    }
    for t in &mut made {
        t.number = take_number(board);
        board.tickets.insert(t.id.clone(), t.clone());
    }
    Ok(made)
}

impl Board {
    /// SRV-228: who made these rails and tickets, a member's login, on a
    /// server's board. None records nothing, as everywhere else.
    pub fn record_maker(&self, project_id: &str, rails: &[&str], tickets: &[&str], by: Option<&str>) {
        let Some(by) = by.filter(|by| !by.is_empty()) else {
            return;
        };
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            for id in rails {
                if let Some(rail) = board.rails.get_mut(id) {
                    rail.set_created_by(Some(by));
                }
            }
            for id in tickets {
                if let Some(ticket) = board.tickets.get_mut(id) {
                    ticket.set_created_by(Some(by));
                }
            }
        });
    }

    /// SRV-228: what a session made with its tools records the session's
    /// starter: a member, on a server's board; none for a session nobody
    /// started (a rail's own), or anywhere else.
    pub(crate) fn record_session_maker(&self, project_id: &str, self_id: &str, rails: &[&str], tickets: &[&str]) {
        let starter = self.read_board(project_id, |_, board| {
            board.nodes.get(self_id)?.created_by().map(str::to_owned)
        });
        self.record_maker(project_id, rails, tickets, starter.as_deref());
    }

    fn rails_changed(&self, project_id: &str) {
        self.events.emit(Event::BoardChanged {
            project_id: project_id.to_owned(),
        });
    }

    /// A rail, by id.
    pub fn rail(&self, project_id: &str, rail_id: &str) -> Option<BoardRail> {
        self.read_board(project_id, |_, board| board.rails.get(rail_id).cloned())
    }

    /// A ticket, by id.
    pub fn ticket(&self, project_id: &str, ticket_id: &str) -> Option<BoardTicket> {
        self.read_board(project_id, |_, board| board.tickets.get(ticket_id).cloned())
    }

    /// A board's rails and tickets, each oldest first (RAIL-131).
    pub fn rails_and_tickets(&self, project_id: &str) -> (Vec<BoardRail>, Vec<BoardTicket>) {
        self.read_board(project_id, |_, board| {
            let mut rails: Vec<BoardRail> = board.rails.values().cloned().collect();
            rails.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
            let mut tickets: Vec<BoardTicket> = board.tickets.values().cloned().collect();
            tickets.sort_by(|a, b| a.created_at.total_cmp(&b.created_at).then(a.number.cmp(&b.number)));
            (rails, tickets)
        })
    }

    /// RAIL-003: the rail a session works for, and its project.
    pub fn rail_of_session(&self, session_id: &str) -> Option<(String, BoardRail)> {
        self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let board = state.board(project_id)?;
            let rail = board.nodes.get(session_id)?.rail()?;
            Some((project_id.to_owned(), board.rails.get(&rail)?.clone()))
        })
    }

    /// RAIL-003: the ticket a session works on now, and its project.
    pub fn ticket_of_session(&self, session_id: &str) -> Option<(String, BoardTicket)> {
        self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let board = state.board(project_id)?;
            let ticket = board.nodes.get(session_id)?.ticket()?;
            Some((project_id.to_owned(), board.tickets.get(&ticket)?.clone()))
        })
    }

    /// RAIL-002, RAIL-012: a new rail with its top-left corner `at`, or its
    /// middle at `middle` (the view's), or else beside the rightmost card; in
    /// the nearest spot clear of the board's things, frames and the dock.
    pub fn create_rail(
        &self,
        project_id: &str,
        at: Option<Point>,
        middle: Option<Point>,
    ) -> Result<BoardRail, BoardError> {
        let now = self.now();
        let rail = self.store.update(|state| {
            let board = state.board_mut(project_id);
            room_for_a_rail(board)?;
            let around = rail_obstacles(board);
            let dock = dock_rect(board.archive);
            let preferred = match (at, middle) {
                (Some(at), _) => at,
                (None, Some(m)) => Point {
                    x: m.x - SIZE.w / 2.0,
                    y: m.y - SIZE.h / 2.0,
                },
                (None, None) => match rightmost_card(board) {
                    Some(card) => {
                        let size = card_size(Some(card));
                        let anchor = Rect {
                            x: card.x,
                            y: card.y,
                            w: size.w,
                            h: size.h,
                        };
                        find_spot_beside(anchor, SIZE, &around, Some(dock), GAP)
                    }
                    None => Point {
                        x: dock.x + dock.w + 80.0,
                        y: dock.y,
                    },
                },
            };
            let spot = find_free_spot(
                Point {
                    x: js::round(preferred.x),
                    y: js::round(preferred.y),
                },
                &around,
                Some(dock),
                SIZE,
            );
            let name = new_rail_name(board);
            Ok::<_, BoardError>(put_rail(board, &name, spot, now))
        })?;
        self.rails_changed(project_id);
        Ok(rail)
    }

    /// RAIL-006 `rails:change`: renamed, moved, resized, its pace, processor,
    /// job, `does` or mode changed, paused or going on. A new job takes
    /// `does` away unless the patch says it (RAIL-172). Made simple, its
    /// brain goes to the archive (RAIL-129); given one, the core starts it
    /// (RAIL-120).
    pub fn change_rail(&self, project_id: &str, rail_id: &str, patch: &RailPatch) -> Result<BoardRail, BoardError> {
        let pace = match patch.pace {
            Some(p) if p.fract() != 0.0 || !(1.0..=f64::from(BoardRail::MAX_PACE)).contains(&p) => {
                return Err(BoardError::Invalid(PACE_RANGE.into()));
            }
            Some(p) => Some(p as u32),
            None => None,
        };
        let now = self.now();
        let mut effects = Effects::default();
        let rail = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let rail = board
                .rails
                .get_mut(rail_id)
                .ok_or_else(|| BoardError::Invalid(RAIL_GONE.into()))?;
            let mut brain_goes = None;
            if let Some(name) = &patch.name {
                rail.name = rail_name(name);
            }
            let finite = |v: Option<f64>| v.filter(|v| v.is_finite());
            if let Some(x) = finite(patch.x) {
                rail.x = js::round(x);
            }
            if let Some(y) = finite(patch.y) {
                rail.y = js::round(y);
            }
            if let Some(w) = finite(patch.w) {
                rail.w = js::round(w.clamp(BoardRail::MIN_W, BoardRail::MAX_SIDE));
            }
            if let Some(h) = finite(patch.h) {
                rail.h = js::round(h.clamp(BoardRail::MIN_H, BoardRail::MAX_SIDE));
            }
            if let Some(pace) = pace {
                rail.pace = pace;
            }
            if let Some(processor) = patch.processor {
                rail.processor = processor;
            }
            if let Some(job) = &patch.job {
                let job = Some(clip(job, BoardRail::JOB_MAX)).filter(|j| !j.is_empty());
                if job != rail.job && patch.does.is_none() {
                    rail.does = None;
                }
                rail.job = job;
            }
            if let Some(does) = &patch.does {
                rail.does = setup::does_line(does);
            }
            // CHECK-007: its whole checks; a ticket already checking keeps
            // the run it began with.
            if let Some(given) = &patch.checks {
                rail.checks = match given {
                    Some(given) => checks::cleaned(given, rail.checks.as_ref()).map_err(BoardError::Invalid)?,
                    None => None,
                };
            }
            if let Some(mode) = patch.mode {
                // RAIL-129: `Make it simple` archives its brain; the needs
                // it set stay. RAIL-120: a brain is started by the core.
                if mode == RailMode::Simple && rail.mode == RailMode::Brain {
                    brain_goes = rail.brain_id.take();
                    rail.pending.clear();
                }
                rail.mode = mode;
            }
            match patch.paused {
                Some(true) => {
                    rail.paused = Some(RailPause {
                        why: PauseWhy::You,
                        until: None,
                    });
                }
                Some(false) => rail.paused = None,
                None => {}
            }
            let rail = rail.clone();
            if let Some(brain) = brain_goes {
                archive_node(board, &brain, now, &mut effects);
            }
            Ok::<_, BoardError>(rail)
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(rail)
    }

    /// RAIL-032: a rail off the board, with its tickets (each as `Delete
    /// ticket` does), its one session and its brain (archived), and the
    /// links it held.
    pub fn remove_rail(&self, project_id: &str, rail_id: &str) -> Result<(), BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(rail) = board.rails.get(rail_id).cloned() else {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            };
            let on: Vec<String> = board
                .tickets
                .values()
                .filter(|t| t.rail == rail_id)
                .map(|t| t.id.clone())
                .collect();
            for id in on {
                delete_ticket(board, &id, now, &mut effects);
            }
            board.rails.shift_remove(rail_id);
            for session in [rail.session_id, rail.brain_id].into_iter().flatten() {
                archive_node(board, &session, now, &mut effects);
            }
            crate::shapes::prune_links(board);
            Ok(())
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(())
    }

    /// RAIL-033 `Clear finished`: the rail's done tickets go, as `Delete
    /// ticket` does, and the places of those that moved on are cleared.
    pub fn clear_rail(&self, project_id: &str, rail_id: &str) -> Result<(), BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(rail) = board.rails.get(rail_id).cloned() else {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            };
            let moved: Vec<String> = diagram::places(&rail, &Tickets::new(board.tickets.values()))
                .into_iter()
                .map(|t| t.id.clone())
                .collect();
            let done: Vec<String> = board
                .tickets
                .values()
                .filter(|t| t.rail == rail_id && t.is_done())
                .map(|t| t.id.clone())
                .collect();
            for id in done {
                delete_ticket(board, &id, now, &mut effects);
            }
            if let Some(rail) = board.rails.get_mut(rail_id) {
                rail.cleared.extend(moved);
                let over = rail.cleared.len().saturating_sub(BoardRail::MAX_CLEARED);
                rail.cleared.drain(..over);
            }
            Ok(())
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(())
    }

    /// TICKET-013, TICKET-017: tickets put on a rail ([`put_tickets`]).
    pub fn add_tickets(
        &self,
        project_id: &str,
        rail_id: &str,
        new: &[NewTicket],
    ) -> Result<Vec<BoardTicket>, BoardError> {
        let now = self.now();
        let added = self
            .store
            .update(|state| put_tickets(state.board_mut(project_id), rail_id, new, now))?;
        self.rails_changed(project_id);
        Ok(added)
    }

    /// RAIL-006 `rails:add-ticket`: one ticket on a rail.
    pub fn add_ticket(&self, project_id: &str, rail_id: &str, new: &NewTicket) -> Result<BoardTicket, BoardError> {
        let mut added = self.add_tickets(project_id, rail_id, std::slice::from_ref(new))?;
        Ok(added.remove(0))
    }

    /// TICKET-023, TICKET-024 `rails:change-ticket`: its title, brief,
    /// checks, needs or links. A need that would make a loop is refused. A
    /// working ticket's changes reach its next try.
    pub fn change_ticket(
        &self,
        project_id: &str,
        ticket_id: &str,
        patch: &TicketPatch,
    ) -> Result<BoardTicket, BoardError> {
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(mut ticket) = board.tickets.get(ticket_id).cloned() else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            if let Some(title) = &patch.title {
                ticket.title = first_line(title);
            }
            if let Some(brief) = &patch.brief {
                ticket.brief = clip(brief, BoardTicket::BRIEF_MAX);
            }
            if ticket.title.is_empty() || ticket.brief.is_empty() {
                return Err(BoardError::Invalid(NEEDS_TITLE_AND_BRIEF.into()));
            }
            if let Some(checks) = &patch.done_when {
                ticket.done_when = clean_list(checks, BoardTicket::CHECK_MAX, BoardTicket::CHECKS_MAX);
            }
            if let Some(links) = &patch.links {
                ticket.links = clean_list(links, BoardTicket::LINK_MAX, BoardTicket::LINKS_MAX);
            }
            if let Some(needs) = &patch.needs {
                let needs = checked_needs(board, needs, &[])?;
                order::check_loops(&Tickets::new(board.tickets.values()), ticket_id, &needs)
                    .map_err(BoardError::Invalid)?;
                ticket.brain_needs.retain(|n, _| needs.contains(n));
                ticket.needs = needs;
            }
            board.tickets.insert(ticket.id.clone(), ticket.clone());
            Ok(ticket)
        })?;
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// TICKET-025 `rails:remove-ticket`: off the board at once.
    pub fn remove_ticket(&self, project_id: &str, ticket_id: &str) -> Result<(), BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        let removed = self
            .store
            .update(|state| delete_ticket(state.board_mut(project_id), ticket_id, now, &mut effects));
        if !removed {
            return Err(BoardError::Invalid(TICKET_GONE.into()));
        }
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(())
    }

    /// TICKET-014 `rails:note-to-ticket`: free sticky notes as tickets on a
    /// rail, in the order of their tops, then lefts: the first line the
    /// title, the whole text the brief. The notes go. One with no words
    /// stays, and isn't among the tickets returned.
    pub fn notes_to_tickets(
        &self,
        project_id: &str,
        rail_id: &str,
        note_ids: &[String],
    ) -> Result<Vec<BoardTicket>, BoardError> {
        let mut notes: Vec<BoardNote> = self.read_board(project_id, |_, board| {
            note_ids
                .iter()
                .filter_map(|id| board.notes.get(id))
                .filter(|n| !set(n.session_id.as_deref()) && !trim(&n.text).is_empty())
                .cloned()
                .collect()
        });
        notes.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        if notes.is_empty() {
            if !self.read_board(project_id, |_, board| board.rails.contains_key(rail_id)) {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            }
            return Ok(Vec::new());
        }
        let new: Vec<NewTicket> = notes
            .iter()
            .map(|n| NewTicket {
                title: Some(first_line(&n.text)),
                source: TicketSource::of(TicketSourceKind::Note),
                ..NewTicket::from_you(&n.text)
            })
            .collect();
        let added = self.add_tickets(project_id, rail_id, &new)?;
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            for note in &notes {
                board.notes.shift_remove(&note.id);
            }
            crate::shapes::prune_links(board);
        });
        Ok(added)
    }

    /// TICKET-015 `rails:take-session`, the board's side: a ticket for a
    /// Claude card dropped on a rail, its brief and `step` what it should do
    /// next, with the card's worktree when it has one. The card works for
    /// the rail from now, off the board's drawing.
    pub fn take_session(
        &self,
        project_id: &str,
        rail_id: &str,
        session_id: &str,
        step: &str,
        worktree: Option<TicketWorktree>,
    ) -> Result<BoardTicket, BoardError> {
        let ok = self.read_board(project_id, |_, board| {
            if !board.rails.contains_key(rail_id) {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            }
            if !takes_session(board, session_id) {
                return Err(BoardError::Invalid("That session can’t go on a rail".into()));
            }
            Ok(())
        });
        ok?;
        let step = clip(step, BoardTicket::BRIEF_MAX);
        if step.is_empty() {
            return Err(BoardError::Invalid(SAY_THE_STEP.into()));
        }
        let title = self.session_title(project_id, session_id)?;
        let new = NewTicket {
            title: Some(slice_utf16(trim(&title), 0, BoardTicket::TITLE_MAX)),
            source: TicketSource::from(TicketSourceKind::Session, session_id, &title),
            ..NewTicket::from_you(&step)
        };
        let now = self.now();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            if !takes_session(board, session_id) {
                return Err(BoardError::Invalid("That session can’t go on a rail".into()));
            }
            let mut ticket = put_tickets(board, rail_id, std::slice::from_ref(&new), now)?.remove(0);
            ticket.step = Some(step);
            ticket.sessions = vec![session_id.to_owned()];
            ticket.worktree = worktree;
            board.tickets.insert(ticket.id.clone(), ticket.clone());
            if let Some(node) = board.nodes.get_mut(session_id) {
                node.set_rail(Some(rail_id));
                node.set_ticket(Some(&ticket.id));
            }
            Ok(ticket)
        })?;
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// RAIL-084 `Retry` and `Retry with a note…`: a ticket that needs the
    /// user works again in its latest session, on one try, which the core
    /// hands it over to (RAIL-068). One whose session isn't on the board
    /// (it couldn't start, or was archived or removed) waits again instead,
    /// to start as any other.
    pub fn retry_ticket(
        &self,
        project_id: &str,
        ticket_id: &str,
        note: Option<&str>,
    ) -> Result<Option<Retry>, BoardError> {
        let retry = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(ticket) = board.tickets.get(ticket_id).cloned() else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            // TICKET-032, TICKET-053: a loose or held ticket doesn't run.
            if ticket.is_loose() {
                return Err(BoardError::Invalid(NOT_ON_A_RAIL.into()));
            }
            if ticket.held_by().is_some() {
                return Err(BoardError::Invalid(IN_A_VIEW.into()));
            }
            if ticket.status != TicketStatus::NeedsYou {
                return Err(BoardError::Invalid("That ticket doesn’t need you".into()));
            }
            let session = ticket
                .latest_session()
                .filter(|s| board.nodes.get(*s).is_some_and(|n| !n.archived))
                .map(str::to_owned);
            let prompt = text::user_retry_prompt(&ticket, note, checks::told_to_run(board, &ticket));
            let t = board.tickets.get_mut(ticket_id).expect("just found");
            t.reason = None;
            match session {
                Some(session_id) => {
                    t.status = TicketStatus::Working;
                    t.tries = 1;
                    // RAIL-064: the try is judged by its own report.
                    t.report = None;
                    Ok(Some(Retry {
                        ticket_id: ticket_id.to_owned(),
                        session_id,
                        prompt,
                    }))
                }
                None => {
                    t.status = TicketStatus::Waiting;
                    t.tries = 0;
                    Ok(None)
                }
            }
        })?;
        self.rails_changed(project_id);
        Ok(retry)
    }

    /// RAIL-084 `Mark done`: done as RAIL-065 has it, with what it has; the
    /// core then has its rail's arrows act. A working ticket's session is
    /// stopped first, as a fresh rail's is once its ticket is done (RAIL-066).
    pub fn mark_done(&self, project_id: &str, ticket_id: &str) -> Result<BoardTicket, BoardError> {
        // TICKET-032, TICKET-053: it's done on a rail, which a loose or held
        // one isn't on.
        match self.ticket(project_id, ticket_id) {
            Some(t) if t.is_loose() => return Err(BoardError::Invalid(NOT_ON_A_RAIL.into())),
            Some(t) if t.held_by().is_some() => return Err(BoardError::Invalid(IN_A_VIEW.into())),
            _ => {}
        }
        self.finish(project_id, ticket_id, true)
    }

    /// TICKET-027 `rails:move-ticket`: a ticket dragged onto another rail,
    /// moved there as an arrow moves it (RAIL-103), whatever its state but
    /// `working` (TICKET-028). The rail it left keeps its place only when it
    /// was done there (RAIL-048, which `passed` says). A session still on it
    /// is let go of ([`let_go`]). The new rail's brain hears it arrived
    /// (RAIL-124). A loose ticket (TICKET-034) comes onto the rail the same
    /// way, into its queue, and so does one a view holds, numbered as it
    /// leaves the view (TICKET-055).
    pub fn move_ticket(&self, project_id: &str, ticket_id: &str, rail_id: &str) -> Result<BoardTicket, BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        let (ticket, moved) = self.store.update(|state| {
            let board = state.board_mut(project_id);
            if !board.rails.contains_key(rail_id) {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            }
            let Some(mut ticket) = board.tickets.get(ticket_id).cloned() else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            if ticket.rail == rail_id {
                return Ok((ticket, false));
            }
            if ticket.status == TicketStatus::Working {
                return Err(BoardError::Invalid(STILL_WORKING.into()));
            }
            if ticket.status == TicketStatus::Checking {
                return Err(BoardError::Invalid(BEING_CHECKED.into()));
            }
            // A loose one let go of its session as it left its rail; one
            // its ▶ started lets go of that one now (TICKET-038).
            if ticket.on_rail() || loose::runs_here(board, &ticket) {
                let_go(board, &ticket, &mut effects);
            }
            let name = board.rails.get(rail_id).map(|r| r.name.clone()).unwrap_or_default();
            held::leave_view(board, &mut ticket, held::Went::Rail(&name), now);
            outputs::moved_on(&mut ticket, rail_id, now);
            board.tickets.insert(ticket.id.clone(), ticket.clone());
            brain::heard(board, rail_id, ticket_id, RailEventKind::Arrived, "", now);
            Ok((ticket, true))
        })?;
        if moved {
            self.apply(effects);
            self.rails_changed(project_id);
        }
        Ok(ticket)
    }

    /// TICKET-030 `rails:ticket-to-board`: a ticket dragged off its rail and
    /// let go over open board, loose there with its chip's top-left at `at`
    /// (rounded); or a loose one moved to `at`. It's the same ticket as it
    /// was, on no rail: the rail it left keeps its place only when it was
    /// done there (RAIL-048), and a session still on it is let go of as on
    /// a move to another rail ([`let_go`]). A working ticket stays on its
    /// rail (TICKET-028); a loose one working where it is just moves, its
    /// session working on (TICKET-038). One a view holds comes out of it
    /// loose, numbered as it leaves the view (TICKET-055).
    pub fn ticket_to_board(&self, project_id: &str, ticket_id: &str, at: Point) -> Result<BoardTicket, BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(mut ticket) = board.tickets.get(ticket_id).cloned() else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            if ticket.status == TicketStatus::Working && !ticket.is_loose() {
                return Err(BoardError::Invalid(STILL_WORKING.into()));
            }
            if ticket.status == TicketStatus::Checking {
                return Err(BoardError::Invalid(BEING_CHECKED.into()));
            }
            if ticket.on_rail() {
                let_go(board, &ticket, &mut effects);
            }
            held::leave_view(board, &mut ticket, held::Went::Board, now);
            outputs::went_loose(&mut ticket, js::round(at.x), js::round(at.y));
            board.tickets.insert(ticket.id.clone(), ticket.clone());
            Ok(ticket)
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// RAIL-065, RAIL-066: a ticket done on its rail, with what it has. A
    /// fresh session's process is stopped once its ticket is done; the
    /// rail's one session goes on, unless `stop_working` asks for a working
    /// one's turn to be stopped too (`Mark done`). TICKET-037: a loose one
    /// done where it is keeps its session, a card on the board like any.
    pub(crate) fn finish(
        &self,
        project_id: &str,
        ticket_id: &str,
        stop_working: bool,
    ) -> Result<BoardTicket, BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        let ticket = self.store.update(|state| {
            finish_on(
                state.board_mut(project_id),
                ticket_id,
                stop_working,
                None,
                now,
                &mut effects,
            )
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// RAIL-102 `rails:set-transfer`: whether an arrow from a rail to a rail
    /// moves its tickets or copies them, however many other rails its rail
    /// leads to (RAIL-149 settles it when a ticket is sent).
    pub fn set_transfer(&self, project_id: &str, link_id: &str, transfer: Transfer) -> Result<(), BoardError> {
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(link) = board.links.get(link_id) else {
                return Err(BoardError::Invalid(LINK_GONE.into()));
            };
            let is_rail = |id: Option<&str>| id.is_some_and(|id| board.rails.contains_key(id));
            if !is_rail(link.from.node.as_deref()) || !is_rail(link.to.node.as_deref()) {
                return Err(BoardError::Invalid(
                    "Only an arrow from a rail to another rail moves or copies".into(),
                ));
            }
            if let Some(link) = board.links.get_mut(link_id) {
                link.transfer = Some(transfer);
            }
            outputs::settle_transfers(board);
            Ok(())
        })?;
        self.rails_changed(project_id);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use nodus_domain::{BoardRail, BoardTicket, TicketSource, TicketSourceKind, TicketStatus};
    use serde_json::Map;

    use super::*;

    /// A new rail named after its id.
    pub(crate) fn rail(id: &str) -> BoardRail {
        BoardRail::new(id, id, 0.0, 0.0, 1.0)
    }

    /// A waiting ticket, made and put on its rail in the order of its number.
    pub(crate) fn ticket(id: &str, number: u32, rail: &str) -> BoardTicket {
        BoardTicket {
            id: id.into(),
            number,
            title: format!("Ticket {number}"),
            brief: "Do it.".into(),
            done_when: Vec::new(),
            needs: Vec::new(),
            brain_needs: Default::default(),
            links: Vec::new(),
            key: None,
            url: None,
            source: TicketSource::of(TicketSourceKind::You),
            rail: rail.into(),
            x: None,
            y: None,
            view: None,
            status: TicketStatus::Waiting,
            since: f64::from(number) * 10.0,
            looked: false,
            tries: 0,
            reason: None,
            report: None,
            results: Default::default(),
            sessions: Vec::new(),
            worktree: None,
            copied_from: None,
            passed: Vec::new(),
            step: None,
            done_at: None,
            start_commit: None,
            check_run: None,
            passes: Vec::new(),
            created_at: f64::from(number) * 10.0,
            extra: Map::new(),
        }
    }

    #[test]
    fn ticket_015_says_which_cards_go_on_a_rail() {
        let card = |id: &str, more: serde_json::Value| {
            let mut card = serde_json::json!({
                "sessionId": id, "x": 0, "y": 0, "archived": false, "createdAt": 0,
                "status": "done", "live": false,
            });
            card.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            card
        };
        let board: BoardSnapshot = serde_json::from_value(serde_json::json!({
            "project": { "id": "p", "name": "p", "repoPath": "/r", "color": "blue", "createdAt": 0 },
            "cards": [
                card("claude", serde_json::json!({})),
                card("terminal", serde_json::json!({ "kind": "terminal" })),
                card("run", serde_json::json!({ "runOf": "action" })),
                card("brain", serde_json::json!({ "viewOf": "view" })),
                card("ticket", serde_json::json!({ "rail": "r", "ticket": "t" })),
                card("archived", serde_json::json!({ "archived": true })),
                card("coordinator", serde_json::json!({})),
            ],
            "archive": { "x": 0, "y": 0, "w": 0, "h": 0 }, "sections": [], "notes": [], "views": [], "ink": [],
            "coordinator": { "sessionId": "coordinator", "createdAt": 0 },
        }))
        .unwrap();
        let takes: Vec<&str> = board
            .cards
            .iter()
            .map(|c| c.node.session_id.as_str())
            .filter(|id| takes_card(&board, id))
            .collect();
        assert_eq!(takes, vec!["claude"]);
        assert!(!takes_card(&board, "not on the board"));
    }

    #[test]
    fn ticket_002_numbers_keep_counting() {
        let mut board = BoardState::default();
        assert_eq!((take_number(&mut board), take_number(&mut board)), (1, 2));
        // A ticket numbered past it, from a newer version, isn't given again.
        board.tickets.insert("t".into(), ticket("t", 9, "r"));
        assert_eq!(take_number(&mut board), 10);
        board.tickets.shift_remove("t");
        assert_eq!(take_number(&mut board), 11);
    }
}
