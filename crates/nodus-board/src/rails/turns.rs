//! A ticket's tries, the board's side (RAIL-060…RAIL-069, RAIL-080…RAIL-084,
//! RAIL-137, RAIL-196): claimed before its session starts, started in a
//! session of its own, its session waiting for the user, and its turn ending
//! done or failed, or a prompt bringing it back to work; and rails pausing at
//! the usage limit and going on (RAIL-090…RAIL-093). The core decides when,
//! as it steps the rails.

use std::collections::HashMap;

use nodus_domain::js::{slice_utf16, trim};
use nodus_domain::{
    BoardRail, BoardTicket, CreateSessionOptions, CreatedBy as _, PauseWhy, RailEventKind, RailPause, Rect,
    SessionCard, TicketReport, TicketStatus, TicketWorktree, Worktree,
};

use nodus_store::BoardState;

use super::order::{Tickets, WAITING_FOR_YOU, own_session, takes_a_place};
use super::outputs::rails_after;
use super::text::{self, Checkout, TryFailure};
use super::{Retry, loose, stations};
use crate::board::Board;
use crate::geometry::{GAP, Point, card_size, dock_rect, find_spot_beside};
use crate::notes::obstacles;
use crate::{BoardError, Launcher};

/// RAIL-061, RAIL-068: what a ticket starts with: itself, its rail, its
/// first prompt (with `checkout`'s sentences), and the spot beside its rail
/// as it's drawn, clear of the rest, for a new session. A loose ticket run
/// where it is (TICKET-036) has no rail, and its session goes beside it.
pub(super) fn ticket_start(
    board: &BoardState,
    ticket_id: &str,
    checkout: Checkout<'_>,
) -> Option<(BoardTicket, Option<BoardRail>, String, Point)> {
    let ticket = board.tickets.get(ticket_id)?.clone();
    let rail = board.rails.get(&ticket.rail).cloned();
    if rail.is_none() && !ticket.is_loose() {
        return None;
    }
    let earlier = text::earlier_rail(&ticket)
        .and_then(|id| board.rails.get(id))
        .map(|r| r.name.clone())
        .or_else(|| ticket.copied_from.as_ref().and(ticket.source.title.clone()));
    let needs: Vec<&BoardTicket> = ticket.needs.iter().filter_map(|n| board.tickets.get(n)).collect();
    let after: Vec<&str> = rail
        .as_ref()
        .map(|rail| rails_after(board, &rail.id).iter().map(|r| r.name.as_str()).collect())
        .unwrap_or_default();
    let prompt = text::first_prompt(&ticket, rail.as_ref(), earlier.as_deref(), &needs, &after, checkout);
    let at = match (&rail, loose::chip_rect(&ticket)) {
        (Some(rail), _) => beside_rail(board, rail),
        (None, chip) => beside(board, chip?),
    };
    Some((ticket, rail, prompt, at))
}

/// Where a rail's hidden session is put: beside the rail as it's drawn,
/// clear of the rest (RAIL-060, RAIL-068, RAIL-121).
pub(super) fn beside_rail(board: &BoardState, rail: &BoardRail) -> Point {
    let tickets = Tickets::new(board.tickets.values());
    beside(board, stations::drawn_rect(rail, &tickets))
}

/// Where a new session goes beside `anchor`: the nearest free spot for a
/// card, clear of the board's things and rails and of the dock.
fn beside(board: &BoardState, anchor: Rect) -> Point {
    let mut around = obstacles(board, None);
    around.extend(super::rail_rects(board).into_iter().map(|(_, r)| r));
    find_spot_beside(anchor, card_size(None), &around, Some(dock_rect(board.archive)), GAP)
}

impl Board {
    /// RAIL-053, RAIL-060: a waiting ticket made `working`, with one more
    /// try, before its session starts, so it never starts twice. Its last
    /// report goes: a try is judged by its own (RAIL-064). None when it
    /// isn't waiting any more.
    pub fn claim_ticket(&self, project_id: &str, ticket_id: &str) -> Option<BoardTicket> {
        let now = self.now();
        let claimed = self.store.update(|state| {
            let ticket = state.board_mut(project_id).tickets.get_mut(ticket_id)?;
            if ticket.status != TicketStatus::Waiting {
                return None;
            }
            ticket.set_working(now);
            ticket.tries = (ticket.tries + 1).min(2);
            ticket.report = None;
            ticket.reason = None;
            Some(ticket.clone())
        });
        if claimed.is_some() {
            self.rails_changed(project_id);
        }
        claimed
    }

    /// RAIL-071: the worktree made for a ticket, which it keeps as it moves
    /// on (RAIL-075).
    pub fn set_ticket_worktree(&self, project_id: &str, ticket_id: &str, worktree: &TicketWorktree) {
        self.store.update(|state| {
            if let Some(ticket) = state.board_mut(project_id).tickets.get_mut(ticket_id) {
                ticket.worktree = Some(worktree.clone());
            }
        });
    }

    /// RAIL-060, RAIL-061: a claimed ticket's own session, `session_id`, in
    /// auto mode, named `T-41 <title>`, beside its rail though it isn't
    /// drawn, in the ticket's worktree (whose branch started from `start`)
    /// or the project's folder, on the ticket's first prompt. Its node says
    /// it works for the rail on the ticket before its process starts. One
    /// that can't start leaves the ticket needing the user. TICKET-036: a
    /// loose ticket's goes beside it, on the board, working for no rail.
    /// SRV-249: on a server, it's driven for the ticket's maker.
    pub async fn start_ticket(
        &self,
        project_id: &str,
        ticket_id: &str,
        session_id: &str,
        start: Option<&str>,
        launcher: &dyn Launcher,
    ) -> Result<SessionCard, BoardError> {
        let found = self.read_board(project_id, |_, board| {
            let ticket = board.tickets.get(ticket_id)?;
            let checkout = match (&ticket.worktree, start) {
                (Some(_), Some(start)) => Checkout::Worktree { start },
                (Some(w), None) => Checkout::Worktree { start: &w.base },
                (None, _) => Checkout::Folder,
            };
            ticket_start(board, ticket_id, checkout)
        });
        let Some((ticket, rail, prompt, at)) = found else {
            return Err(BoardError::Invalid(super::TICKET_GONE.into()));
        };
        let opts = CreateSessionOptions {
            x: at.x.round(),
            y: at.y.round(),
            name: Some(text::session_name(&ticket)),
            initial_prompt: Some(prompt),
            auto_mode: Some(true),
            ..Default::default()
        };
        let worktree = ticket.worktree.as_ref().map(|w| Worktree {
            path: w.path.clone(),
            branch: w.branch.clone(),
        });
        let made = self
            .create_session_as(project_id, session_id, &opts, None, launcher, &|board, node| {
                node.set_rail(rail.as_ref().map(|r| r.id.as_str()));
                node.set_ticket(Some(ticket_id));
                node.set_driven_by(ticket.created_by());
                // RAIL-074, RAIL-075: in the ticket's worktree.
                node.set_worktree(worktree.as_ref());
                if let Some(t) = board.tickets.get_mut(ticket_id) {
                    t.sessions.push(node.session_id.clone());
                }
            })
            .await;
        self.started(project_id, ticket_id, session_id, made)
    }

    /// RAIL-068: a claimed ticket on a `session` rail, in the rail's one
    /// session, which takes its tickets in turn. While that session is on
    /// the board, the ticket is handed to it: what to deliver into it comes
    /// back for the core (16 QUEUE-013), and its node works on the ticket
    /// once the core says (`hand_ticket_to`, or the turn its prompt starts,
    /// `turn_started`). Otherwise a new one starts, kept in the rail's
    /// `sessionId`: in auto mode, named after the rail, beside it though it
    /// isn't drawn, in the project's folder (or the worktree SESS-217 gives
    /// it), on the ticket's prompt. One that can't start leaves the ticket
    /// needing the user.
    pub async fn start_in_one_session(
        &self,
        project_id: &str,
        ticket_id: &str,
        launcher: &dyn Launcher,
    ) -> Result<Option<Retry>, BoardError> {
        let now_in = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let (_, rail, prompt, _) = ticket_start(board, ticket_id, Checkout::OneSession)?;
            let rail = rail?;
            let session_id = rail.session_id.clone().filter(|s| {
                board
                    .nodes
                    .get(s)
                    .is_some_and(|n| !n.archived && n.rail().as_deref() == Some(rail.id.as_str()))
            })?;
            if let Some(t) = board.tickets.get_mut(ticket_id)
                && t.latest_session() != Some(session_id.as_str())
            {
                t.sessions.push(session_id.clone());
            }
            Some(Retry {
                ticket_id: ticket_id.to_owned(),
                session_id,
                prompt,
            })
        });
        if let Some(delivery) = now_in {
            self.rails_changed(project_id);
            return Ok(Some(delivery));
        }
        let found = self.read_board(project_id, |_, board| {
            ticket_start(board, ticket_id, Checkout::OneSession)
        });
        let Some((_, Some(rail), prompt, at)) = found else {
            return Err(BoardError::Invalid(super::TICKET_GONE.into()));
        };
        let opts = CreateSessionOptions {
            x: at.x.round(),
            y: at.y.round(),
            name: Some(slice_utf16(&rail.name, 0, BoardRail::NAME_MAX)),
            initial_prompt: Some(prompt),
            auto_mode: Some(true),
            ..Default::default()
        };
        let session_id = uuid::Uuid::new_v4().to_string();
        let made = self
            .create_session_as(project_id, &session_id, &opts, None, launcher, &|board, node| {
                node.set_rail(Some(&rail.id));
                node.set_ticket(Some(ticket_id));
                if let Some(r) = board.rails.get_mut(&rail.id) {
                    r.session_id = Some(node.session_id.clone());
                }
                if let Some(t) = board.tickets.get_mut(ticket_id) {
                    t.sessions.push(node.session_id.clone());
                }
            })
            .await;
        self.started(project_id, ticket_id, &session_id, made).map(|_| None)
    }

    /// A ticket's new session made, or not: one that couldn't start is
    /// taken off the ticket, which needs the user (RAIL-060).
    fn started(
        &self,
        project_id: &str,
        ticket_id: &str,
        session_id: &str,
        made: Result<SessionCard, BoardError>,
    ) -> Result<SessionCard, BoardError> {
        match made {
            Ok(card) => {
                self.rails_changed(project_id);
                Ok(card)
            }
            Err(err) => {
                // Its card was taken off again, and so it is from the ticket.
                self.store.update(|state| {
                    if let Some(t) = state.board_mut(project_id).tickets.get_mut(ticket_id) {
                        t.sessions.retain(|s| s != session_id);
                    }
                });
                self.ticket_needs_you(project_id, ticket_id, &format!("Couldn’t start its session: {err}"));
                Err(err)
            }
        }
    }

    /// RAIL-068: a session working for a rail works on a ticket from now:
    /// one handed to it between turns, or the one its turn started on.
    pub fn hand_ticket_to(&self, project_id: &str, session_id: &str, ticket_id: &str) {
        let changed = self.store.update(|state| {
            let Some(node) = state.board_mut(project_id).nodes.get_mut(session_id) else {
                return false;
            };
            if node.rail().is_none() || node.ticket().as_deref() == Some(ticket_id) {
                return false;
            }
            node.set_ticket(Some(ticket_id));
            true
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-068: a session working for a rail starts a turn on `prompt`.
    /// When that's the prompt of another ticket than the one it works on
    /// (`text::prompt_ticket`), the turn is that ticket's: the session works
    /// on it from now, if it was handed to it (it's on the session's rail,
    /// takes a place, and this is its latest session). The project and the
    /// ticket the session worked on before; None for a prompt of no other
    /// ticket.
    pub fn turn_started(&self, session_id: &str, prompt: &str) -> Option<(String, Option<String>)> {
        let number = text::prompt_ticket(prompt)?;
        let (project_id, before, handed) = self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let board = state.board(project_id)?;
            let node = board.nodes.get(session_id)?;
            let rail = node.rail()?;
            let before = node.ticket();
            let ticket = board.tickets.values().find(|t| t.number == number)?;
            if before.as_deref() == Some(ticket.id.as_str()) {
                return None;
            }
            let handed = (ticket.rail == rail && ticket.latest_session() == Some(session_id) && takes_a_place(ticket))
                .then(|| ticket.id.clone());
            Some((project_id.to_owned(), before, handed))
        })?;
        if let Some(ticket_id) = handed {
            self.hand_ticket_to(&project_id, session_id, &ticket_id);
        }
        Some((project_id, before))
    }

    /// RAIL-082: a ticket needing the user, with why (up to 300 units). Its
    /// rail's brain hears of it (RAIL-124).
    pub fn ticket_needs_you(&self, project_id: &str, ticket_id: &str, reason: &str) {
        self.needs_you_as(project_id, ticket_id, reason, RailEventKind::NeedsYou);
    }

    /// RAIL-126: a failed try on a rail with a brain: the ticket needs the
    /// user with why, and the brain hears it failed a try, which it may
    /// retry; or, after its second, that it needs the user.
    pub fn ticket_try_failed(&self, project_id: &str, ticket_id: &str, reason: &str, retryable: bool) {
        let kind = if retryable {
            RailEventKind::Failed
        } else {
            RailEventKind::NeedsYou
        };
        self.needs_you_as(project_id, ticket_id, reason, kind);
    }

    fn needs_you_as(&self, project_id: &str, ticket_id: &str, reason: &str, kind: RailEventKind) {
        let reason = slice_utf16(trim(reason), 0, BoardTicket::REASON_MAX);
        let now = self.now();
        let changed = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(t) = board.tickets.get_mut(ticket_id) else {
                return false;
            };
            t.status = TicketStatus::NeedsYou;
            t.reason = Some(reason.clone());
            let rail = t.rail.clone();
            super::brain::heard(board, &rail, ticket_id, kind, &reason, now);
            // VIEW-178: and the brain of the view it was made in.
            super::held::heard_needs_you(board, ticket_id, &reason, now);
            true
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-062: a working ticket whose session waits for the user mid-turn
    /// needs them; working again, it's `working` again.
    pub fn ticket_session_waiting(&self, project_id: &str, ticket_id: &str, waiting: bool) {
        let now = self.now();
        let changed = self.store.update(|state| {
            let Some(t) = state.board_mut(project_id).tickets.get_mut(ticket_id) else {
                return false;
            };
            let waits = t.status == TicketStatus::NeedsYou && t.reason.as_deref() == Some(WAITING_FOR_YOU);
            match (waiting, t.status) {
                (true, TicketStatus::Working) => {
                    t.status = TicketStatus::NeedsYou;
                    t.reason = Some(WAITING_FOR_YOU.to_owned());
                    true
                }
                (false, TicketStatus::NeedsYou) if waits => {
                    t.set_working(now);
                    t.reason = None;
                    true
                }
                _ => false,
            }
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-196: a prompt started a turn of a ticket's latest session while
    /// the ticket needs the user: it's `working` again. One whose session
    /// waited for them (RAIL-062, RAIL-195) goes on with the same try; one
    /// whose try was over gets one more, as `Retry` gives it (RAIL-084),
    /// judged by its own report (RAIL-063). Not one a view holds
    /// (TICKET-053), nor a loose one whose session isn't its ▶'s (TICKET-032).
    pub fn ticket_prompted(&self, project_id: &str, ticket_id: &str, session_id: &str) {
        let now = self.now();
        let changed = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(ticket) = board.tickets.get(ticket_id) else {
                return false;
            };
            let runs = ticket.on_rail() || board.nodes.get(session_id).is_some_and(|n| own_session(ticket, n));
            if ticket.status != TicketStatus::NeedsYou
                || ticket.latest_session() != Some(session_id)
                || ticket.held_by().is_some()
                || !runs
            {
                return false;
            }
            let Some(t) = board.tickets.get_mut(ticket_id) else {
                return false;
            };
            if t.reason.as_deref() != Some(WAITING_FOR_YOU) {
                t.tries = 1;
                t.report = None;
            }
            t.set_working(now);
            t.reason = None;
            true
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-081: a ticket's first failed try gets one more, in the same
    /// session: `working` on its second try, with no report yet. What to
    /// deliver into its session; None when it has had both tries, or its
    /// session isn't on the board.
    pub fn retry_after_failure(&self, project_id: &str, ticket_id: &str, failure: &TryFailure) -> Option<Retry> {
        let now = self.now();
        let retry = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let ticket = board.tickets.get(ticket_id)?;
            if ticket.tries >= 2 {
                return None;
            }
            let session_id = ticket
                .latest_session()
                .filter(|s| board.nodes.get(*s).is_some_and(|n| !n.archived))?
                .to_owned();
            let prompt = text::retry_prompt(ticket, failure, super::checks::told_to_run(board, ticket), None);
            let t = board.tickets.get_mut(ticket_id)?;
            t.set_working(now);
            t.tries = 2;
            t.report = None;
            t.reason = None;
            Some(Retry {
                ticket_id: ticket_id.to_owned(),
                session_id,
                prompt,
            })
        });
        if retry.is_some() {
            self.rails_changed(project_id);
        }
        retry
    }

    /// RAIL-063, RAIL-133: what a ticket's session reported on it, kept
    /// until its turn ends.
    pub fn set_ticket_report(&self, project_id: &str, ticket_id: &str, report: TicketReport) -> bool {
        let set = self.store.update(|state| {
            let Some(t) = state.board_mut(project_id).tickets.get_mut(ticket_id) else {
                return false;
            };
            t.report = Some(report);
            true
        });
        if set {
            self.rails_changed(project_id);
        }
        set
    }

    /// RAIL-064, RAIL-065, RAIL-066: a ticket done as its session's turn
    /// ends; a fresh session's process is stopped, a rail's one session
    /// goes on.
    pub fn ticket_finished(&self, project_id: &str, ticket_id: &str) -> Result<BoardTicket, BoardError> {
        self.finish(project_id, ticket_id, false)
    }

    /// RAIL-090, RAIL-092: a board's rails paused at the usage limit until
    /// `until` (ms). A rail the user paused stays theirs, and one paused at
    /// the limit already only goes on later, never sooner.
    pub fn pause_at_limit(&self, project_id: &str, until: f64) {
        let changed = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let mut changed = false;
            for rail in board.rails.values_mut() {
                let later = match &rail.paused {
                    None => until,
                    Some(RailPause {
                        why: PauseWhy::Limit,
                        until: was,
                    }) => was.map_or(until, |was| was.max(until)),
                    Some(_) => continue,
                };
                let pause = Some(RailPause {
                    why: PauseWhy::Limit,
                    until: Some(later),
                });
                if rail.paused != pause {
                    rail.paused = pause;
                    changed = true;
                }
            }
            changed
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-093: a board's rails paused at the usage limit go on: those whose
    /// `until` has come by `now`, or every one with none (`Go on now`).
    /// Their ids.
    pub fn lift_limit(&self, project_id: &str, now: Option<f64>) -> Vec<String> {
        let lifted: Vec<String> = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let mut lifted = Vec::new();
            for rail in board.rails.values_mut() {
                let Some(pause) = rail.paused.as_ref().filter(|p| p.why == PauseWhy::Limit) else {
                    continue;
                };
                if now.is_none_or(|now| pause.until.is_none_or(|until| until <= now)) {
                    rail.paused = None;
                    lifted.push(rail.id.clone());
                }
            }
            lifted
        });
        if !lifted.is_empty() {
            self.rails_changed(project_id);
        }
        lifted
    }

    /// SRV-227, RAIL-025: records on each of a board's rails the tickets
    /// that wait only for a host of another protocol to go (`held`, by
    /// rail id), and takes it off the rest. Nothing is written while it's
    /// as it was, as on a board that never waited.
    pub fn wait_for_host(&self, project_id: &str, held: &HashMap<String, Vec<String>>) {
        let held_on = |rail: &BoardRail| held.get(&rail.id).cloned().unwrap_or_default();
        let differs = self.store.read(|state| {
            state
                .board(project_id)
                .is_some_and(|b| b.rails.values().any(|r| r.waits_for_host() != held_on(r)))
        });
        if !differs {
            return;
        }
        self.store.update(|state| {
            for rail in state.board_mut(project_id).rails.values_mut() {
                let ids = held_on(rail);
                rail.set_waits_for_host(&ids);
            }
        });
        self.rails_changed(project_id);
    }
}
