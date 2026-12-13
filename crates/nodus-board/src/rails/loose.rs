//! Loose tickets made on the board and run where they are (TICKET-035…
//! TICKET-038). `New ticket here…` puts one on the board with no rail, and
//! its ▶ starts a Claude session on it beside it, as a fresh rail would:
//! its prompt, its worktree, and its turns' ends read the same way. The
//! core decides when, as it steps the rails; this is the board's side.

use nodus_domain::js;
use nodus_domain::{BoardTicket, Rect, TicketStatus};
use nodus_store::BoardState;

use super::{NewTicket, TICKET_GONE, let_go, make, order, outputs};
use crate::board::Board;
use crate::geometry::Point;
use crate::{BoardError, Effects};

/// TICKET-031: a loose ticket's chip, and a chip held in a view's tray
/// (VIEW-168): smaller than one on a rail (RAIL-043).
pub const CHIP_W: f64 = 124.0;
pub const CHIP_H: f64 = 44.0;

/// TICKET-030: a loose ticket's chip on the board.
pub fn chip_rect(ticket: &BoardTicket) -> Option<Rect> {
    let (x, y) = ticket.loose_at()?;
    Some(Rect {
        x,
        y,
        w: CHIP_W,
        h: CHIP_H,
    })
}

/// TICKET-036: why ▶ doesn't start a ticket.
pub const ON_A_RAIL: &str = "It’s on a rail, which runs it in its turn.";
pub const WORKING_ALREADY: &str = "It’s working already.";
pub const DONE_ALREADY: &str = "It’s done.";

/// TICKET-036: whether a loose ticket's latest session is the one its ▶
/// started, whatever the ticket's state.
pub fn runs_here(board: &BoardState, ticket: &BoardTicket) -> bool {
    ticket.is_loose()
        && ticket
            .latest_session()
            .and_then(|s| board.nodes.get(s))
            .is_some_and(|n| order::own_session(ticket, n))
}

/// RAIL-062…RAIL-067, TICKET-037: whether a ticket's session is at work on
/// it, as the board has its sessions ([`order::at_work`]).
pub fn at_work(board: &BoardState, ticket: &BoardTicket) -> bool {
    order::at_work(ticket, |s| board.nodes.get(s))
}

/// TICKET-036: why a ticket can't be started where it is, if it can't: one
/// on a rail is its rail's to run, and one working or done is left be.
pub fn why_not_here(board: &BoardState, ticket: &BoardTicket) -> Option<&'static str> {
    if ticket.held_by().is_some() {
        // TICKET-053: a held ticket has no ▶.
        Some(super::IN_A_VIEW)
    } else if !ticket.is_loose() {
        Some(ON_A_RAIL)
    } else if ticket.status == TicketStatus::Done {
        Some(DONE_ALREADY)
    } else if ticket.status == TicketStatus::Working || at_work(board, ticket) {
        Some(WORKING_ALREADY)
    } else {
        None
    }
}

impl Board {
    /// TICKET-035 `rails:add-loose-ticket`: a ticket made on the board with
    /// no rail, loose with its chip's top-left at `at` (rounded), waiting,
    /// with the board's next number.
    pub fn add_loose_ticket(&self, project_id: &str, at: Point, new: &NewTicket) -> Result<BoardTicket, BoardError> {
        let now = self.now();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let mut ticket = make(board, "", std::slice::from_ref(new), now)?.remove(0);
            outputs::went_loose(&mut ticket, js::round(at.x), js::round(at.y));
            board.tickets.insert(ticket.id.clone(), ticket.clone());
            Ok::<_, BoardError>(ticket)
        })?;
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// TICKET-036: a loose ticket's ▶, the board's side: the ticket made
    /// `working` on its first try, before its session starts, as a rail
    /// claims one (RAIL-053). Its last report, reason and dropped
    /// session's step go, so its new session's turn is judged by its own
    /// report (RAIL-064). A session its ▶ started before, idle after its
    /// tries, is stopped first, so two never work in its worktree.
    pub fn claim_here(&self, project_id: &str, ticket_id: &str) -> Result<BoardTicket, BoardError> {
        let mut effects = Effects::default();
        let now = self.now();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(ticket) = board.tickets.get(ticket_id).cloned() else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            if let Some(why) = why_not_here(board, &ticket) {
                return Err(BoardError::Invalid(why.into()));
            }
            if runs_here(board, &ticket) {
                let_go(board, &ticket, &mut effects);
            }
            let t = board.tickets.get_mut(ticket_id).expect("just found");
            t.set_working(now);
            t.tries = 1;
            t.report = None;
            t.reason = None;
            t.step = None;
            Ok(t.clone())
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::ticket;

    #[test]
    fn ticket_031_a_loose_ticket_s_chip_is_124_by_44_where_it_is() {
        let on_rail = ticket("a", 1, "code");
        assert_eq!(chip_rect(&on_rail), None);
        let loose = BoardTicket {
            rail: String::new(),
            x: Some(500.0),
            y: Some(80.0),
            ..on_rail
        };
        assert_eq!(
            chip_rect(&loose),
            Some(Rect {
                x: 500.0,
                y: 80.0,
                w: 124.0,
                h: 44.0
            })
        );
    }
}
