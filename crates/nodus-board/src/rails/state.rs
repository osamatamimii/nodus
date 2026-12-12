//! What a ticket says it's doing (23 TICKET-020): its card's state line on
//! the Mac, and its line in the phone's Rails tab (27 MOB-180), in the same
//! words; what a working ticket's server session waits for (RAIL-163,
//! RAIL-166); and where a ticket that moved on went (RAIL-048).

use nodus_domain::{BoardNode, BoardRail, BoardTicket, PauseWhy, RailMode, SetupState, TicketStatus, label};

use super::order::{self, Tickets};
use super::{checks, outputs};

/// How a ticket's state line is coloured (TICKET-020).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// `Needs you: …`, in the waiting status colour.
    NeedsYou,
}

/// RAIL-163, RAIL-166: what a working ticket says of its session on a
/// server, in place of `Working`: that it waits for a Claude account, in
/// the pool's words, or that its worktree is being set up, with the setup's
/// last line. None otherwise.
pub fn session_line(session: &BoardNode) -> Option<String> {
    if let Some(note) = session
        .account_note()
        .filter(|note| note.starts_with("Waiting for a Claude account"))
    {
        return Some(note);
    }
    let setup = session.setup().filter(|s| s.state == SetupState::Running)?;
    Some(if setup.line.trim().is_empty() {
        "Working · setting up".to_owned()
    } else {
        format!("Working · setting up: {}", setup.line.trim())
    })
}

/// TICKET-031, TICKET-036: what a loose ticket that's waiting says it's doing.
pub const NOT_ON_A_RAIL: &str = "Not on a rail. ▶ runs it here, or drop it on one to queue it.";

/// TICKET-056: what a ticket a view holds says it's doing.
pub fn in_view_line(view: &str) -> String {
    format!("In “{view}”. Drag it onto a rail to queue it.")
}

/// TICKET-020: what a ticket is doing: `Waiting for T-40` (`… and 2
/// more`), `Waiting for the brain`, `Waiting for nodus-host to restart`
/// (SRV-227), `Waiting for its turn`, `Working` (`Working · second try`),
/// `Checking · …` (28 CHECK-111, at `now`), `Done`, `Needs you: <reason>`,
/// or `Paused at the usage limit`; loose and waiting, [`NOT_ON_A_RAIL`]
/// (TICKET-031).
pub fn state_line(
    ticket: &BoardTicket,
    rail: Option<&BoardRail>,
    tickets: &Tickets<'_>,
    brain_on_board: bool,
    now: f64,
) -> (String, Tone) {
    let limited = rail
        .and_then(|r| r.paused.as_ref())
        .is_some_and(|p| p.why == PauseWhy::Limit);
    match ticket.status {
        TicketStatus::Done => ("Done".to_owned(), Tone::Plain),
        TicketStatus::NeedsYou => match ticket.reason.as_deref().filter(|r| !r.trim().is_empty()) {
            Some(reason) => (format!("Needs you: {reason}"), Tone::NeedsYou),
            None => ("Needs you".to_owned(), Tone::NeedsYou),
        },
        TicketStatus::Working if limited => ("Paused at the usage limit".to_owned(), Tone::Plain),
        TicketStatus::Working if ticket.tries >= 2 => ("Working · second try".to_owned(), Tone::Plain),
        TicketStatus::Working => ("Working".to_owned(), Tone::Plain),
        // 28 CHECK-111: which of its rail's checks run.
        TicketStatus::Checking => (
            checks::checking_line(ticket, tickets.all().iter().copied(), now),
            Tone::Plain,
        ),
        TicketStatus::Waiting if ticket.is_loose() => (NOT_ON_A_RAIL.to_owned(), Tone::Plain),
        // SRV-227: ready, it waits only for the server's host to restart.
        TicketStatus::Waiting if rail.is_some_and(|r| r.holds_for_host(&ticket.id)) => {
            (outputs::WAITING_FOR_HOST.to_owned(), Tone::Plain)
        }
        TicketStatus::Waiting => {
            let unmet = order::unmet_needs(tickets, ticket);
            if let Some(first) = unmet.first() {
                let more = unmet.len() - 1;
                if more == 0 {
                    (format!("Waiting for {}", first.label()), Tone::Plain)
                } else {
                    (format!("Waiting for {} and {more} more", first.label()), Tone::Plain)
                }
            } else if rail.is_some_and(|r| r.mode == RailMode::Brain) && brain_on_board && !ticket.looked {
                ("Waiting for the brain".to_owned(), Tone::Plain)
            } else {
                ("Waiting for its turn".to_owned(), Tone::Plain)
            }
        }
    }
}

/// RAIL-048: what a place says when the pointer rests on it: `T-41 →
/// Review`, or `T-41 → the board` when it went from here to sit loose
/// there (TICKET-030), the name of no rail.
pub fn place_text(ticket: &BoardTicket, to: &str) -> String {
    let to = if to.is_empty() && ticket.is_loose() {
        "the board"
    } else {
        to
    };
    format!("{} → {to}", label(ticket.number))
}

/// 27 MOB-180: what the place of a ticket that moved on says in a list,
/// with the name of the rail it went to from here: `Moved on to Review`,
/// or `Moved on to the board` when it went to sit loose there (TICKET-030).
pub fn moved_on_line(ticket: &BoardTicket, to: &str) -> String {
    match to {
        "" if ticket.is_loose() => "Moved on to the board".to_owned(),
        "" => "Moved on".to_owned(),
        to => format!("Moved on to {to}"),
    }
}

/// RAIL-123, TICKET-020: whether a rail has a brain whose session's card
/// is on the board, not archived, so its tickets wait for it to look at
/// them. `nodes` are the board's cards.
pub fn brain_on_board<'a>(rail: &BoardRail, mut nodes: impl Iterator<Item = &'a BoardNode>) -> bool {
    rail.mode == RailMode::Brain
        && rail
            .brain_id
            .as_deref()
            .is_some_and(|brain| nodes.any(|n| n.session_id == brain && !n.archived))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::ticket;

    // RAIL-163, RAIL-166: a working ticket's server session says it's being
    // set up, or waits for a Claude account.
    #[test]
    fn rail_163_166_say_what_a_servers_session_waits_for() {
        let mut node: BoardNode = serde_json::from_value(
            serde_json::json!({ "sessionId": "s", "x": 0, "y": 0, "archived": false, "createdAt": 0 }),
        )
        .unwrap();
        assert_eq!(session_line(&node), None);
        node.set_setup(Some(&nodus_domain::WorktreeSetup {
            state: SetupState::Running,
            line: "installing".into(),
        }));
        assert_eq!(session_line(&node).as_deref(), Some("Working · setting up: installing"));
        node.set_account_note(Some("Waiting for a Claude account until 14:05 UTC"));
        assert_eq!(
            session_line(&node).as_deref(),
            Some("Waiting for a Claude account until 14:05 UTC")
        );
        node.set_account_note(Some("Moved to Team Max"));
        node.set_setup(None);
        assert_eq!(session_line(&node), None);
    }

    #[test]
    fn ticket_020_says_what_it_waits_for() {
        let a = BoardTicket {
            status: TicketStatus::Working,
            ..ticket("a", 40, "code")
        };
        let b = ticket("b", 41, "code");
        let c = ticket("c", 42, "code");
        let d = BoardTicket {
            needs: vec!["a".into(), "b".into(), "c".into()],
            ..ticket("d", 43, "code")
        };
        let all = [a.clone(), b.clone(), c.clone(), d.clone()];
        let tickets = Tickets::new(&all);
        assert_eq!(
            state_line(&d, None, &tickets, false, 0.0).0,
            "Waiting for T-40 and 2 more"
        );
        let one = BoardTicket {
            needs: vec!["a".into()],
            ..d.clone()
        };
        assert_eq!(state_line(&one, None, &tickets, false, 0.0).0, "Waiting for T-40");
        assert_eq!(state_line(&b, None, &tickets, false, 0.0).0, "Waiting for its turn");
        assert_eq!(state_line(&a, None, &tickets, false, 0.0).0, "Working");
        let second = BoardTicket { tries: 2, ..a.clone() };
        assert_eq!(
            state_line(&second, None, &tickets, false, 0.0).0,
            "Working · second try"
        );
        let stuck = BoardTicket {
            status: TicketStatus::NeedsYou,
            reason: Some("Checks failed: the export test".into()),
            ..b.clone()
        };
        assert_eq!(
            state_line(&stuck, None, &tickets, false, 0.0),
            ("Needs you: Checks failed: the export test".to_owned(), Tone::NeedsYou)
        );
    }

    /// SRV-227: a ready ticket the server's rail holds for the host to
    /// restart says so in place of `Waiting for its turn`; one waiting for
    /// a need, or not held, says what it did.
    #[test]
    fn ticket_020_says_it_waits_for_the_host_to_restart() {
        let a = ticket("a", 40, "code");
        let b = BoardTicket {
            needs: vec!["a".into()],
            ..ticket("b", 41, "code")
        };
        let c = ticket("c", 42, "code");
        let all = [a.clone(), b.clone(), c.clone()];
        let tickets = Tickets::new(&all);
        let mut rail = BoardRail::new("code", "Code", 0.0, 0.0, 1.0);
        assert_eq!(
            state_line(&a, Some(&rail), &tickets, false, 0.0).0,
            "Waiting for its turn"
        );
        rail.set_waits_for_host(&["a".into()]);
        assert_eq!(
            state_line(&a, Some(&rail), &tickets, false, 0.0),
            ("Waiting for nodus-host to restart".to_owned(), Tone::Plain)
        );
        assert_eq!(state_line(&b, Some(&rail), &tickets, false, 0.0).0, "Waiting for T-40");
        assert_eq!(
            state_line(&c, Some(&rail), &tickets, false, 0.0).0,
            "Waiting for its turn"
        );
        let working = BoardTicket {
            status: TicketStatus::Working,
            ..a.clone()
        };
        assert_eq!(state_line(&working, Some(&rail), &tickets, false, 0.0).0, "Working");
    }

    /// 28 CHECK-111: a checking ticket says which of its rail's checks runs.
    #[test]
    fn check_111_a_checking_ticket_says_which_check_runs() {
        use nodus_domain::{CheckRun, CheckState, CheckStep, CheckStepKind};
        let mut test = CheckStep::pending("0000000a", CheckStepKind::Command, "cargo test", "cargo test");
        test.state = CheckState::Running;
        let t = BoardTicket {
            status: TicketStatus::Checking,
            check_run: Some(CheckRun {
                rail: "code".into(),
                commit: None,
                at: 0.0,
                before: None,
                steps: vec![test],
                ci: None,
                end: None,
                ended_at: None,
                fixing: false,
                waits_for_you: false,
            }),
            ..ticket("t", 41, "code")
        };
        let all = [t.clone()];
        let tickets = Tickets::new(&all);
        assert_eq!(
            state_line(&t, None, &tickets, false, 0.0),
            ("Checking · cargo test · 1 of 1".to_owned(), Tone::Plain)
        );
    }

    #[test]
    fn ticket_031_a_loose_ticket_says_it_isnt_on_a_rail() {
        let a = ticket("a", 40, "code");
        let loose = BoardTicket {
            needs: vec!["a".into()],
            ..ticket("t", 41, "")
        };
        let all = [a.clone(), loose.clone()];
        let tickets = Tickets::new(&all);
        assert_eq!(
            state_line(&loose, None, &tickets, false, 0.0),
            (NOT_ON_A_RAIL.to_owned(), Tone::Plain)
        );
        let done = BoardTicket {
            status: TicketStatus::Done,
            ..loose.clone()
        };
        assert_eq!(state_line(&done, None, &tickets, false, 0.0).0, "Done");
        // RAIL-048: a place it left where it was done says where it went.
        let went = BoardTicket {
            passed: vec!["code".into()],
            ..loose.clone()
        };
        assert_eq!(place_text(&went, ""), "T-41 → the board");
        let on = BoardTicket {
            passed: vec!["code".into(), "review".into()],
            ..loose
        };
        assert_eq!(place_text(&on, "Review"), "T-41 → Review");
        assert_eq!(place_text(&a, "Review"), "T-40 → Review");
        // 27 MOB-180: and in the phone's list.
        assert_eq!(moved_on_line(&went, ""), "Moved on to the board");
        assert_eq!(moved_on_line(&on, "Review"), "Moved on to Review");
    }

    /// RAIL-123: a brain rail's tickets wait for its brain only while its
    /// card is on the board.
    #[test]
    fn rail_123_a_brain_is_on_the_board_while_its_card_is() {
        let node = |id: &str, archived: bool| -> BoardNode {
            serde_json::from_value(
                serde_json::json!({ "sessionId": id, "x": 0, "y": 0, "archived": archived, "createdAt": 0 }),
            )
            .unwrap()
        };
        let mut rail = BoardRail::new("code", "Code", 0.0, 0.0, 1.0);
        rail.brain_id = Some("brain".into());
        let on = [node("s", false), node("brain", false)];
        assert!(!brain_on_board(&rail, on.iter()), "a simple rail has none");
        rail.mode = RailMode::Brain;
        assert!(brain_on_board(&rail, on.iter()));
        assert!(!brain_on_board(&rail, [node("brain", true)].iter()));
        rail.brain_id = None;
        assert!(!brain_on_board(&rail, on.iter()));
    }
}
