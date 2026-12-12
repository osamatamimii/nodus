//! A project's rails at a glance (27 MOB-180…MOB-185), read from its board
//! by the Mac's own rules, so Swift only draws them: each rail's name, its
//! counts (MOB-180), what its footer says when it's paused or waits for
//! the server's host (MOB-181), and its tickets in needs order (23
//! RAIL-041), each saying what it's doing in the words of its card on the
//! Mac (TICKET-020), with the session a tap opens (MOB-182).

use nodus_board::rails::list;
use nodus_board::rails::order::Tickets;
use nodus_board::rails::outputs;
use nodus_board::rails::state::{self, Tone};
use nodus_domain::{BoardRail, BoardSnapshot, BoardTicket, TicketStatus};
use serde_json::{Value, json};

/// What a board can't be read as rails with: it isn't one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum RailsError {
    #[error("{message}")]
    Unreadable { message: String },
}

/// The rails of `board`, a `board:load` answer, as the Rails tab shows
/// them (MOB-180), oldest first as the board has them: a JSON array of
/// `{ id, name, counts: [{ text, needsYou? }], footer?: { text, waiting? },
/// tickets: [{ id, label, title, status, state, needsYou?, unmet?,
/// sessionId? }] }`. A ticket's `status` is the domain's, or `movedOn` for
/// the place of one that went on to another rail (RAIL-048), which come
/// after the rail's own. `now` (ms) says when a rail paused at the usage
/// limit goes on (RAIL-091), and how long a checking ticket's CI has run
/// (28 CHECK-111).
#[uniffi::export]
pub fn rails_at_a_glance(board: &str, now: f64) -> Result<String, RailsError> {
    let board: BoardSnapshot = serde_json::from_str(board).map_err(|err| RailsError::Unreadable {
        message: format!("The board can’t be read: {err}"),
    })?;
    Ok(Value::Array(glance(&board, now)).to_string())
}

pub(crate) fn glance(board: &BoardSnapshot, now: f64) -> Vec<Value> {
    let tickets = Tickets::new(&board.tickets);
    let is_rail = |id: &str| board.rails.iter().any(|r| r.id == id);
    let rail_name = |id: &str| board.rails.iter().find(|r| r.id == id).map(|r| r.name.clone());
    board
        .rails
        .iter()
        .map(|rail| {
            let moves_on = outputs::leads_to_a_rail(&board.links, &rail.id, is_rail);
            let counts = outputs::footer_counts(rail, &tickets);
            let brain = state::brain_on_board(rail, board.cards.iter().map(|c| &c.node));
            let listed: Vec<Value> = list::listed(rail, &tickets)
                .into_iter()
                .map(|line| match line.moved_to {
                    Some(to) => {
                        let to = rail_name(&to).unwrap_or_default();
                        ticket_json(line.ticket, "movedOn", &state::moved_on_line(line.ticket, &to), false)
                    }
                    None => {
                        let (said, tone) = ticket_state(board, line.ticket, rail, &tickets, brain, now);
                        let mut out =
                            ticket_json(line.ticket, line.ticket.status.as_str(), &said, tone == Tone::NeedsYou);
                        // RAIL-046: what it needs isn't all done.
                        if line.ticket.status == TicketStatus::Waiting
                            && !nodus_board::rails::order::needs_met(&tickets, line.ticket)
                        {
                            out["unmet"] = json!(true);
                        }
                        out
                    }
                })
                .collect();
            let counts: Vec<Value> = outputs::count_parts(&counts, moves_on)
                .into_iter()
                .map(|(text, need)| {
                    if need {
                        json!({ "text": text, "needsYou": true })
                    } else {
                        json!({ "text": text })
                    }
                })
                .collect();
            let mut out = json!({
                "id": rail.id,
                "name": rail.name,
                "counts": counts,
                "tickets": listed,
            });
            if let Some(footer) = footer(rail, now) {
                out["footer"] = footer;
            }
            out
        })
        .collect()
}

/// TICKET-020: what a ticket on `rail` says it's doing, as its card on the
/// Mac does: a working one's server session that waits for an account or
/// is being set up says so (RAIL-163, RAIL-166).
fn ticket_state(
    board: &BoardSnapshot,
    ticket: &BoardTicket,
    rail: &BoardRail,
    tickets: &Tickets<'_>,
    brain_on_board: bool,
    now: f64,
) -> (String, Tone) {
    let session = ticket
        .latest_session()
        .filter(|_| ticket.status == TicketStatus::Working)
        .and_then(|s| board.cards.iter().find(|c| c.node.session_id == s))
        .and_then(|c| state::session_line(&c.node));
    match session {
        Some(line) => (line, Tone::Plain),
        None => state::state_line(ticket, Some(rail), tickets, brain_on_board, now),
    }
}

fn ticket_json(ticket: &BoardTicket, status: &str, said: &str, needs_you: bool) -> Value {
    let mut out = json!({
        "id": ticket.id,
        "label": ticket.label(),
        "title": ticket.title,
        "status": status,
        "state": said,
    });
    if needs_you {
        out["needsYou"] = json!(true);
    }
    if let Some(session) = ticket.latest_session() {
        out["sessionId"] = json!(session);
    }
    out
}

/// MOB-181: what the rail's footer says besides its counts, as the Mac's
/// does (RAIL-025): `Paused`, `Paused at the usage limit · goes on at
/// <time>`, or, on a server, `Waiting for nodus-host to restart` in the
/// waiting colour. None while it runs as it should.
fn footer(rail: &BoardRail, now: f64) -> Option<Value> {
    if let Some(pause) = &rail.paused {
        return Some(json!({ "text": outputs::paused_text(pause, now) }));
    }
    (!rail.waits_for_host().is_empty()).then(|| json!({ "text": outputs::WAITING_FOR_HOST, "waiting": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::{PauseWhy, RailPause};

    fn board(rails: &Value, tickets: &Value, cards: &Value) -> String {
        json!({
            "project": { "id": "p", "name": "P", "repoPath": "/Users/example/p", "color": "blue", "createdAt": 0 },
            "cards": cards, "archive": { "x": 0, "y": 0, "w": 1, "h": 1 },
            "sections": [], "notes": [], "views": [], "ink": [],
            "rails": rails, "tickets": tickets,
        })
        .to_string()
    }

    fn rail(id: &str) -> Value {
        json!(BoardRail::new(id, "Code", 0.0, 0.0, 1.0))
    }

    /// MOB-181: a paused rail and one waiting for the server's host say so
    /// under their tickets, as the Mac's footer does; one that runs says
    /// nothing there.
    #[test]
    fn mob_181_the_footer_says_what_the_macs_does() {
        let mut limited = BoardRail::new("a", "A", 0.0, 0.0, 1.0);
        limited.paused = Some(RailPause {
            why: PauseWhy::Limit,
            until: None,
        });
        let mut host = BoardRail::new("b", "B", 0.0, 0.0, 1.0);
        host.set_waits_for_host(&["t".into()]);
        let read: Value = serde_json::from_str(
            &rails_at_a_glance(&board(&json!([limited, host, rail("c")]), &json!([]), &json!([])), 0.0).unwrap(),
        )
        .unwrap();
        assert_eq!(read[0]["footer"], json!({ "text": "Paused at the usage limit" }));
        assert_eq!(
            read[1]["footer"],
            json!({ "text": "Waiting for nodus-host to restart", "waiting": true })
        );
        assert!(read[2].get("footer").is_none());
        assert_eq!(read[2]["counts"], json!([{ "text": "No tickets yet" }]));
        assert_eq!(read[2]["tickets"], json!([]));
    }

    /// TICKET-020, RAIL-166: a working ticket says what its card on the Mac
    /// says, its server session's setup too; and the session a tap opens
    /// is its last.
    #[test]
    fn mob_180_a_ticket_says_what_its_card_says() {
        let ticket = json!({
            "id": "t", "number": 9, "title": "Ship it", "brief": "Ship it", "source": { "kind": "you" },
            "rail": "c", "status": "working", "since": 1, "createdAt": 1, "sessions": ["s-old", "s"],
        });
        let card = json!({
            "sessionId": "s", "x": 0, "y": 0, "archived": false, "createdAt": 0, "rail": "c",
            "setup": { "state": "running", "line": "npm ci" }, "status": "working", "live": true,
        });
        let read: Value = serde_json::from_str(
            &rails_at_a_glance(&board(&json!([rail("c")]), &json!([ticket]), &json!([card])), 0.0).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read[0]["tickets"][0],
            json!({
                "id": "t", "label": "T-9", "title": "Ship it", "status": "working",
                "state": "Working · setting up: npm ci", "sessionId": "s",
            })
        );
        assert_eq!(read[0]["counts"], json!([{ "text": "1 working" }]));
    }

    #[test]
    fn a_board_that_isnt_one_says_so() {
        let err = rails_at_a_glance("{}", 0.0).unwrap_err();
        assert!(err.to_string().starts_with("The board can’t be read: "), "{err}");
    }
}
