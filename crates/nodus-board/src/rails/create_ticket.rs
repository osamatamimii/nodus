//! What `create_ticket` does on a board (RAIL-152), added after 1.0.44: one
//! ticket from a session, made as `add_tickets` makes one (RAIL-132). Named
//! a rail, it goes into that rail's queue. Without one it sits loose on the
//! board (TICKET-030), as `New ticket here…` puts one (TICKET-035): beside
//! the session's card, near a point or inside a frame, where it doesn't run
//! until its ▶ starts it or it's dropped on a rail.
//!
//! As `create_rail` does, it checks everything it's given before it changes
//! anything, so a call that fails leaves the board as it was.

use std::collections::HashMap;

use nodus_domain::js::{self, trim};
use nodus_domain::{TicketSource, TicketSourceKind};
use nodus_store::BoardState;
use serde_json::{Value, json};

use super::loose::{CHIP_H, CHIP_W};
use super::tools::{find_need, find_rail, rails_of, strings};
use super::{NewTicket, make, outputs, put_tickets};
use crate::BoardError;
use crate::board::Board;
use crate::frames::{At, grow_frame, place_by_tool, tool_at};
use crate::geometry::Size;

/// A loose ticket's chip (TICKET-031), which `at` places.
const CHIP: Size = Size { w: CHIP_W, h: CHIP_H };

const RAIL: &str = "rail must be a rail’s name or id from list_rails; leave it out for a loose ticket";

/// A text field, trimmed: empty when it's left out, an error when it isn't
/// a string.
fn field(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(trim(text).to_owned()),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

/// The rail a call names, by its id or its name as `add_tickets` finds one
/// (RAIL-132), as its id and name; none when it's left out, for a loose
/// ticket.
fn rail(board: &BoardState, args: &Value) -> Result<Option<(String, String)>, String> {
    let asked = match args.get("rail") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(asked)) => trim(asked),
        Some(_) => return Err(RAIL.into()),
    };
    if asked.is_empty() {
        return Ok(None);
    }
    let rails = rails_of(board);
    if rails.is_empty() {
        return Err(format!(
            "There’s no rail called “{asked}”: this board has no rails yet. Leave rail out for a loose ticket."
        ));
    }
    find_rail(&rails, Some(asked)).map(|r| Some((r.id.clone(), r.name.clone())))
}

/// RAIL-152 `create_ticket` on a board, for the session `self_id`: the
/// ticket on its rail or loose, and its answer.
fn create(
    board: &mut BoardState,
    self_id: &str,
    args: &Value,
    source: TicketSource,
    now: f64,
) -> Result<Value, String> {
    let (title, brief) = (field(args, "title")?, field(args, "brief")?);
    if title.is_empty() {
        return Err("title is required: 3 to 8 words that say what gets done".into());
    }
    if brief.is_empty() {
        return Err("brief is required: what to do and why. The session that does it reads only this.".into());
    }
    let rail = rail(board, args)?;
    let at = tool_at(board, args)?;
    if let (Some((_, name)), Some(_)) = (&rail, &at) {
        return Err(format!(
            "at is for a loose ticket. One on “{name}” goes into its queue, so leave at out."
        ));
    }
    let mut needs = Vec::new();
    for need in strings(args, "needs") {
        let found = find_need(board, &need, &HashMap::new())
            .ok_or_else(|| format!("There’s no ticket {} on this board", trim(&need)))?;
        needs.push(found);
    }
    let new = NewTicket {
        id: None,
        title: Some(title),
        brief,
        done_when: strings(args, "done_when"),
        needs,
        links: strings(args, "links"),
        source,
    };
    let invalid = |err: BoardError| match err {
        BoardError::Invalid(why) => why,
        err => err.to_string(),
    };
    if let Some((rail, name)) = rail {
        // RAIL-132: into its queue, after the tickets there, and its brain
        // hears it arrived (RAIL-124).
        let ticket = put_tickets(board, &rail, &[new], now).map_err(invalid)?.remove(0);
        return Ok(json!({ "id": ticket.id, "number": ticket.label(), "title": ticket.title, "rail": name }));
    }
    // TICKET-030, TICKET-035: loose, its chip where a card would go.
    let (spot, grows) = place_by_tool(board, self_id, at.as_ref(), CHIP, "a ticket")?;
    let mut ticket = make(board, "", &[new], now).map_err(invalid)?.remove(0);
    outputs::went_loose(&mut ticket, js::round(spot.x), js::round(spot.y));
    board.tickets.insert(ticket.id.clone(), ticket.clone());
    let mut answer = json!({
        "id": ticket.id,
        "number": ticket.label(),
        "title": ticket.title,
        "x": ticket.x,
        "y": ticket.y,
        "w": CHIP_W,
        "h": CHIP_H,
    });
    if let Some((frame, grown)) = grows {
        grow_frame(board, &frame, grown);
    }
    if let Some(At::Frame(frame)) = at {
        answer["frame"] = json!(frame);
    }
    Ok(answer)
}

impl Board {
    /// RAIL-152 `create_ticket`: one ticket on the session's board, from
    /// the session, on the rail the call names or loose on the board.
    pub fn create_ticket_from(&self, project_id: &str, self_id: &str, args: &Value) -> Result<Value, String> {
        let title = self
            .session_title(project_id, self_id)
            .unwrap_or_else(|_| "A session".into());
        let source = TicketSource::from(TicketSourceKind::Session, self_id, &title);
        let now = self.now();
        let made = self
            .store
            .update(|state| create(state.board_mut(project_id), self_id, args, source, now))?;
        if let Some(id) = made.get("id").and_then(Value::as_str) {
            self.record_session_maker(project_id, self_id, &[], &[id]);
        }
        self.rails_changed(project_id);
        Ok(made)
    }
}
