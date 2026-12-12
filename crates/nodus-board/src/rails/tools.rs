//! What the board tools do with rails (RAIL-130…RAIL-133, RAIL-150,
//! RAIL-171), on the board: `list_rails`, `add_tickets`, `delete_ticket` and
//! `mark_ticket_done` from any session, and `finish_ticket` from a session
//! working on a ticket. Errors are the words Claude reads.

use std::collections::HashMap;

use nodus_domain::js::{slice_utf16, trim};
use nodus_domain::{
    BoardNode, BoardRail, BoardTicket, CheckKind, PrRef, RailCheck, RailChecks, TicketCheck, TicketReport,
    TicketSource, TicketSourceKind, TicketStatus, label, parse_label,
};
use nodus_store::BoardState;
use serde_json::{Map, Value, json};

use super::order::Tickets;
use super::outputs::{outputs_of, rails_after};
use super::{IN_A_VIEW, NOT_ON_A_RAIL, NewTicket, RailMessage, delete_ticket, finish_on, loose};
use crate::board::Board;
use crate::{BoardError, Effects};

/// RAIL-132: at most this many tickets in one call.
const MAX_AT_ONCE: usize = 50;
/// RAIL-133: what `finish_ticket` says to a session that isn't on a ticket.
pub const NOT_ON_A_TICKET: &str = "finish_ticket is only for a session working on a ticket";
/// RAIL-148: what `finish_ticket` says to a `send_to` that isn't a list of
/// names.
pub const SEND_TO_NAMES: &str = "send_to lists rails by name, as list_rails gives them in after";
/// RAIL-150: what `delete_ticket` says when it isn't told which ticket.
pub const SAY_WHICH_TICKET: &str = "Say which ticket in ticket: T-41, its id or its title, as list_rails gives them";
/// RAIL-171: what `mark_ticket_done` says of the ticket the caller's own
/// try works on, which would stop the turn that asked.
pub const YOURS_AT_WORK: &str = "That’s the ticket you’re working on: use finish_ticket";
/// RAIL-171: the same, to a dropped session (RAIL-137), which has no
/// `finish_ticket`.
const YOURS_AS_YOUR_TURN_ENDS: &str =
    "That’s the ticket you’re working on: end your turn with a short summary of what you did and checked";
/// RAIL-171: what `mark_ticket_done` says without a summary.
const SAY_WHAT_WAS_DONE: &str = "Say what was done in summary";

/// RAIL-171: what `mark_ticket_done` and `finish_ticket` say of a ticket
/// that's done.
fn done_already(ticket: &BoardTicket) -> String {
    format!("{} is done already", ticket.label())
}

/// RAIL-133: what `finish_ticket` says to a ticket's session once its try
/// is over, pointing it to `mark_ticket_done` (RAIL-171).
fn try_over(ticket: &BoardTicket) -> String {
    format!(
        "{}’s try is over, so finish_ticket can’t report on it. Use mark_ticket_done to mark it done.",
        ticket.label()
    )
}

/// A text field of a tool's arguments, trimmed; None when it isn't a string.
pub(super) fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(trim)
}

/// A list of strings from a tool's arguments; what isn't a string is left out.
pub(super) fn strings(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// `"Code, Review or Release"`.
fn either(names: &[&str]) -> String {
    super::text::joined(names, "or")
}

/// A rail by its id or its name, case and spaces at the ends aside.
pub(super) fn rail_named<'a>(rails: &[&'a BoardRail], asked: &str) -> Option<&'a BoardRail> {
    rails
        .iter()
        .find(|r| r.id == asked)
        .or_else(|| {
            let lower = asked.to_lowercase();
            rails.iter().find(|r| trim(&r.name).to_lowercase() == lower)
        })
        .copied()
}

/// RAIL-132: the rail a call names, by its id or its name (case and spaces
/// at the ends aside), or the board's only one when it names none.
pub(super) fn find_rail<'a>(rails: &[&'a BoardRail], asked: Option<&str>) -> Result<&'a BoardRail, String> {
    let names: Vec<&str> = rails.iter().map(|r| r.name.as_str()).collect();
    if rails.is_empty() {
        return Err("This board has no rails yet. The user can add one from New › New rail.".into());
    }
    match asked.filter(|a| !a.is_empty()) {
        Some(asked) => rail_named(rails, asked)
            .ok_or_else(|| format!("There’s no rail called “{asked}”. Its rails: {}.", names.join(", "))),
        None if rails.len() == 1 => Ok(rails[0]),
        None => Err(format!("Say which rail: {}", either(&names))),
    }
}

/// RAIL-148: `finish_ticket`'s `send_to`: None when it's left out (or
/// null), else the names in it, a lone name taken as a list of one.
fn send_to_names(args: &Value) -> Result<Option<Vec<String>>, String> {
    match args.get("send_to") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(one)) => Ok(Some(vec![one.clone()])),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| i.as_str().map(str::to_owned).ok_or_else(|| SEND_TO_NAMES.to_owned()))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(SEND_TO_NAMES.into()),
    }
}

/// RAIL-133, RAIL-171: the pull requests a report gives, each once; links
/// that aren't pull requests are left out.
fn pull_requests(args: &Value) -> Vec<String> {
    let mut prs: Vec<String> = Vec::new();
    for url in strings(args, "pull_requests") {
        let url = trim(&url).to_owned();
        if PrRef::parse(&url).is_some() && !prs.contains(&url) && prs.len() < BoardTicket::LINKS_MAX {
            prs.push(url);
        }
    }
    prs
}

/// RAIL-148: the rails `send_to` names, by id or name, as their ids, each
/// once. Each must be one of the rails `rail`'s arrows lead to (`after`).
fn picked_rails(rail: &str, after: &[&BoardRail], asked: &[String]) -> Result<Vec<String>, String> {
    let mut ids: Vec<String> = Vec::new();
    for name in asked {
        let name = trim(name);
        let Some(to) = rail_named(after, name) else {
            let names: Vec<&str> = after.iter().map(|r| r.name.as_str()).collect();
            return Err(if names.is_empty() {
                format!("There’s no arrow from “{rail}” to “{name}”. It sends to no other rail, so leave send_to out.")
            } else {
                format!(
                    "There’s no arrow from “{rail}” to “{name}”. It can send to: {}.",
                    names.join(", ")
                )
            });
        };
        if !ids.contains(&to.id) {
            ids.push(to.id.clone());
        }
    }
    Ok(ids)
}

/// The board's rails, oldest first.
pub(super) fn rails_of(board: &BoardState) -> Vec<&BoardRail> {
    let mut rails: Vec<&BoardRail> = board.rails.values().collect();
    rails.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    rails
}

/// RAIL-131: a rail as `list_rails` gives it.
pub(super) fn rail_json(board: &BoardState, rail: &BoardRail, tickets: &Tickets<'_>) -> Value {
    let after: Vec<Value> = outputs_of(board.links.values(), &rail.id)
        .into_iter()
        .filter_map(|l| {
            let to = board.rails.get(l.to.node.as_deref()?)?;
            Some(json!({ "rail": to.name, "transfer": l.transfer.map(nodus_domain::Transfer::as_str) }))
        })
        .collect();
    let listed: Vec<Value> = tickets
        .on_rail(&rail.id)
        .into_iter()
        .map(|t| ticket_json(t, tickets))
        .collect();
    let mut out = Map::new();
    out.insert("id".into(), json!(rail.id));
    out.insert("name".into(), json!(rail.name));
    out.insert("mode".into(), json!(rail.mode.as_str()));
    out.insert("pace".into(), json!(rail.pace));
    out.insert("processor".into(), json!(rail.processor.as_str()));
    if let Some(paused) = &rail.paused {
        out.insert("paused".into(), serde_json::to_value(paused).unwrap_or(Value::Null));
    }
    if let Some(job) = &rail.job {
        out.insert("job".into(), json!(job));
    }
    if let Some(checks) = &rail.checks {
        out.insert("checks".into(), checks_json(checks));
    }
    out.insert("after".into(), Value::Array(after));
    out.insert("tickets".into(), Value::Array(listed));
    Value::Object(out)
}

/// 28 CHECK-036: a rail's checks as `list_rails` gives them: its Before
/// line, the commands that run in each ticket's worktree, those CI runs
/// instead, its agent checks, and whether it waits for CI. Lines ticked
/// off are left out.
fn checks_json(checks: &RailChecks) -> Value {
    let texts = |keep: &dyn Fn(&RailCheck) -> bool| -> Vec<&str> {
        checks
            .list
            .iter()
            .filter(|c| !c.off && keep(c))
            .map(|c| c.text.as_str())
            .collect()
    };
    let mut out = Map::new();
    if let Some(before) = &checks.before {
        out.insert("before".into(), json!(before));
    }
    out.insert(
        "commands".into(),
        json!(texts(&|c| c.kind == CheckKind::Command && !c.ci_only)),
    );
    let ci_only = texts(&|c| c.kind == CheckKind::Command && c.ci_only);
    if !ci_only.is_empty() {
        out.insert("ci_only".into(), json!(ci_only));
    }
    let agents = texts(&|c| c.kind == CheckKind::Agent);
    if !agents.is_empty() {
        out.insert("agent_checks".into(), json!(agents));
    }
    if checks.ci {
        out.insert("ci".into(), json!(true));
    }
    // CHECK-145: Claude hears that the user hasn't allowed them yet.
    if checks.waiting() {
        out.insert("waiting_for_the_user".into(), json!(true));
    }
    Value::Object(out)
}

/// RAIL-131: a ticket as `list_rails` gives it.
fn ticket_json(ticket: &BoardTicket, tickets: &Tickets<'_>) -> Value {
    let needs: Vec<String> = ticket
        .needs
        .iter()
        .filter_map(|n| tickets.get(n))
        .map(BoardTicket::label)
        .collect();
    let mut out = Map::new();
    out.insert("id".into(), json!(ticket.id));
    out.insert("number".into(), json!(ticket.label()));
    out.insert("title".into(), json!(ticket.title));
    out.insert("status".into(), json!(ticket.status.as_str()));
    out.insert("needs".into(), json!(needs));
    out.insert("brief".into(), json!(ticket.brief));
    out.insert("done_when".into(), json!(ticket.done_when));
    if !ticket.links.is_empty() {
        out.insert("links".into(), json!(ticket.links));
    }
    if let Some(summary) = &ticket.results.summary {
        out.insert("summary".into(), json!(summary));
    }
    if !ticket.results.prs.is_empty() {
        out.insert("pull_requests".into(), json!(ticket.results.prs));
    }
    if let Some(reason) = &ticket.reason {
        out.insert("reason".into(), json!(reason));
    }
    Value::Object(out)
}

/// RAIL-132: a need as a call names it: `T-41`, a ticket's id, or the key
/// of a ticket earlier in the call. Its id.
pub(super) fn find_need(board: &BoardState, need: &str, keys: &HashMap<String, String>) -> Option<String> {
    let need = trim(need);
    if let Some(id) = keys.get(need) {
        return Some(id.clone());
    }
    if board.tickets.contains_key(need) {
        return Some(need.to_owned());
    }
    let number = parse_label(need)?;
    board
        .tickets
        .values()
        .find(|t| t.number == number)
        .map(|t| t.id.clone())
}

/// RAIL-150: the ticket a call names as `T-41` or by its id, anywhere on
/// the board.
fn named_ticket<'a>(board: &'a BoardState, asked: &str) -> Option<&'a BoardTicket> {
    board.tickets.get(asked).or_else(|| {
        let number = parse_label(asked)?;
        board.tickets.values().find(|t| t.number == number)
    })
}

/// RAIL-150: the ticket `delete_ticket` names on `rail`: `T-41` or its id
/// anywhere on the board, or its title (case and spaces at the ends aside)
/// among the rail's own tickets. One on another rail, or off the rails, is
/// refused, saying where it is. `doing` is what the call does to it
/// (`delete`), for when two have its title.
fn ticket_on<'a>(board: &'a BoardState, rail: &BoardRail, asked: &str, doing: &str) -> Result<&'a BoardTicket, String> {
    if let Some(ticket) = named_ticket(board, asked) {
        if ticket.rail == rail.id {
            return Ok(ticket);
        }
        return Err(match board.rails.get(&ticket.rail) {
            Some(on) => format!("{} isn’t on “{}”. It’s on “{}”.", ticket.label(), rail.name, on.name),
            None => format!("{} isn’t on “{}”. It isn’t on a rail.", ticket.label(), rail.name),
        });
    }
    if parse_label(asked).is_some() {
        return Err(format!("There’s no ticket {asked} on this board"));
    }
    let lower = asked.to_lowercase();
    let titled: Vec<&BoardTicket> = Tickets::new(board.tickets.values())
        .on_rail(&rail.id)
        .into_iter()
        .filter(|t| trim(&t.title).to_lowercase() == lower)
        .collect();
    match titled.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "There’s no ticket “{asked}” on “{}”. Name it as list_rails gives it: T-41, its id or its title.",
            rail.name
        )),
        many => {
            let labels: Vec<String> = many.iter().map(|t| t.label()).collect();
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            Err(format!(
                "More than one ticket on “{}” is called “{asked}”: {}. Name the one to {doing} by its number.",
                rail.name,
                super::text::joined(&labels, "and")
            ))
        }
    }
}

/// RAIL-150 `delete_ticket`, on the board: the ticket a call names, on a
/// rail the call names (as `add_tickets` finds it), taken off as `Delete
/// ticket` takes it (TICKET-025). The one `self_id` works on is refused:
/// deleting it would stop the very turn asking.
fn delete_from(
    board: &mut BoardState,
    self_id: &str,
    args: &Value,
    now: f64,
    effects: &mut Effects,
) -> Result<Value, String> {
    let asked = text(args, "ticket").filter(|t| !t.is_empty()).ok_or(SAY_WHICH_TICKET)?;
    let rail = find_rail(&rails_of(board), text(args, "rail"))?;
    let ticket = ticket_on(board, rail, asked, "delete")?;
    let working_on = board.nodes.get(self_id).and_then(BoardNode::ticket);
    if working_on.as_deref() == Some(ticket.id.as_str()) {
        return Err(format!(
            "{} is the ticket you’re working on. Report on it instead of deleting it.",
            ticket.label()
        ));
    }
    let id = ticket.id.clone();
    let answer = json!({ "ok": true, "rail": rail.name, "ticket": ticket.label(), "title": ticket.title });
    delete_ticket(board, &id, now, effects);
    Ok(answer)
}

/// RAIL-130: whether a session on a ticket was started for it, and so has
/// `finish_ticket`. A session dropped on a rail made its ticket itself
/// (RAIL-137).
fn started_for(ticket: &BoardTicket, session_id: &str) -> bool {
    !(ticket.source.kind == TicketSourceKind::Session && ticket.source.id.as_deref() == Some(session_id))
}

/// RAIL-171 `mark_ticket_done`, on the board: the ticket a call names, as
/// `delete_ticket` finds it (RAIL-150), and the report it's done with: the
/// call's summary and pull requests, and its `send_to` as `finish_ticket`'s
/// (RAIL-148). A loose or held ticket gets `Mark done`'s words, one that's
/// done is refused, and so is the one the caller's own try works on, since
/// marking it would stop the turn that asks.
fn done_by(board: &BoardState, self_id: &str, args: &Value, now: f64) -> Result<(String, TicketReport), String> {
    let asked = text(args, "ticket").filter(|t| !t.is_empty()).ok_or(SAY_WHICH_TICKET)?;
    // TICKET-032, TICKET-053: it's done on a rail, which these aren't on.
    match named_ticket(board, asked) {
        Some(t) if t.is_loose() => return Err(NOT_ON_A_RAIL.into()),
        Some(t) if t.held_by().is_some() => return Err(IN_A_VIEW.into()),
        _ => {}
    }
    let rail = find_rail(&rails_of(board), text(args, "rail"))?;
    let ticket = ticket_on(board, rail, asked, "mark done")?;
    if ticket.is_done() {
        return Err(done_already(ticket));
    }
    let working_on = board.nodes.get(self_id).and_then(BoardNode::ticket);
    if working_on.as_deref() == Some(ticket.id.as_str()) && loose::at_work(board, ticket) {
        return Err(if started_for(ticket, self_id) {
            YOURS_AT_WORK
        } else {
            YOURS_AS_YOUR_TURN_ENDS
        }
        .into());
    }
    let summary = slice_utf16(text(args, "summary").unwrap_or_default(), 0, BoardTicket::SUMMARY_MAX);
    if summary.is_empty() {
        return Err(SAY_WHAT_WAS_DONE.into());
    }
    let send_to = match send_to_names(args)? {
        Some(asked) => Some(picked_rails(&rail.name, &rails_after(board, &rail.id), &asked)?),
        None => None,
    };
    let report = TicketReport {
        at: now,
        done: true,
        summary,
        checks: Vec::new(),
        prs: pull_requests(args),
        send_to,
    };
    Ok((ticket.id.clone(), report))
}

/// RAIL-171: what `mark_ticket_done` did: its answer, and the messages its
/// rail's arrows send Claude cards (RAIL-105), for the core to deliver.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkedDone {
    pub answer: Value,
    pub messages: Vec<RailMessage>,
}

impl Board {
    /// RAIL-131 `list_rails`: the board's rails, oldest first, each with
    /// where its arrows lead and its tickets in its order.
    pub fn list_rails(&self, project_id: &str) -> Value {
        self.read_board(project_id, |_, board| {
            let tickets = Tickets::new(board.tickets.values());
            let rails: Vec<Value> = rails_of(board)
                .into_iter()
                .map(|r| rail_json(board, r, &tickets))
                .collect();
            json!({ "rails": rails })
        })
    }

    /// RAIL-132 `add_tickets`: tickets on a rail of the session's board, in
    /// the order given, from the session. A need is `T-41`, a ticket's id,
    /// or the `key` of one earlier in the call.
    pub fn add_tickets_from(&self, project_id: &str, self_id: &str, args: &Value) -> Result<Value, String> {
        let asked = text(args, "rail");
        let given: Vec<Value> = match args.get("tickets") {
            Some(Value::Array(items)) => items.clone(),
            _ => return Err("Each ticket needs a title and a brief".into()),
        };
        if given.len() > MAX_AT_ONCE {
            return Err(format!("At most {MAX_AT_ONCE} tickets at once"));
        }
        let title = self
            .session_title(project_id, self_id)
            .unwrap_or_else(|_| "A session".into());
        let source = TicketSource::from(TicketSourceKind::Session, self_id, &title);
        let (rail, new, keys) = self.read_board(project_id, |_, board| {
            let rail = find_rail(&rails_of(board), asked)?.clone();
            let mut keys: HashMap<String, String> = HashMap::new();
            let mut new: Vec<NewTicket> = Vec::new();
            let mut wanted_keys: Vec<Option<String>> = Vec::new();
            for item in &given {
                let (Some(title), Some(brief)) = (text(item, "title"), text(item, "brief")) else {
                    return Err("Each ticket needs a title and a brief".to_owned());
                };
                if title.is_empty() || brief.is_empty() {
                    return Err("Each ticket needs a title and a brief".into());
                }
                let id = uuid::Uuid::new_v4().to_string();
                let mut needs = Vec::new();
                for need in strings(item, "needs") {
                    let found = find_need(board, &need, &keys)
                        .ok_or_else(|| format!("There’s no ticket {} on this board", trim(&need)))?;
                    needs.push(found);
                }
                let key = text(item, "key").filter(|k| !k.is_empty()).map(str::to_owned);
                if let Some(key) = &key {
                    keys.insert(key.clone(), id.clone());
                }
                wanted_keys.push(key);
                new.push(NewTicket {
                    id: Some(id),
                    title: Some(title.to_owned()),
                    brief: brief.to_owned(),
                    done_when: strings(item, "done_when"),
                    needs,
                    links: strings(item, "links"),
                    source: source.clone(),
                });
            }
            Ok((rail, new, wanted_keys))
        })?;
        let added = self.add_tickets(project_id, &rail.id, &new).map_err(|err| match err {
            BoardError::Invalid(why) => why,
            err => err.to_string(),
        })?;
        let ids: Vec<&str> = added.iter().map(|t| t.id.as_str()).collect();
        self.record_session_maker(project_id, self_id, &[], &ids);
        let listed: Vec<Value> = added
            .iter()
            .zip(keys)
            .map(|(t, key)| {
                let mut out = Map::new();
                if let Some(key) = key {
                    out.insert("key".into(), json!(key));
                }
                out.insert("id".into(), json!(t.id));
                out.insert("number".into(), json!(t.label()));
                Value::Object(out)
            })
            .collect();
        Ok(json!({ "rail": rail.name, "tickets": listed }))
    }

    /// RAIL-150 `delete_ticket`: a ticket off a rail of the session's board,
    /// at once, as `Delete ticket` does (TICKET-025): its sessions stopped
    /// and archived, and tickets that needed it no longer needing it.
    pub fn delete_ticket_from(&self, project_id: &str, self_id: &str, args: &Value) -> Result<Value, String> {
        let now = self.now();
        let mut effects = Effects::default();
        let deleted = self
            .store
            .update(|state| delete_from(state.board_mut(project_id), self_id, args, now, &mut effects))?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(deleted)
    }

    /// RAIL-171 `mark_ticket_done`: a ticket on a rail of the session's
    /// board done as `Mark done` does it (RAIL-084), with the call's report
    /// (RAIL-065): a working one's session is stopped first, then its rail's
    /// arrows act, along the ones `send_to` picks (RAIL-148). The caller's
    /// own session isn't stopped: it's mid-turn, asking.
    pub fn mark_ticket_done_from(&self, project_id: &str, self_id: &str, args: &Value) -> Result<MarkedDone, String> {
        let now = self.now();
        let mut effects = Effects::default();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let (id, report) = done_by(board, self_id, args, now)?;
            if let Some(t) = board.tickets.get_mut(&id) {
                t.report = Some(report);
            }
            finish_on(board, &id, true, Some(self_id), now, &mut effects).map_err(|err| match err {
                BoardError::Invalid(why) => why,
                err => err.to_string(),
            })
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        let messages = self.send_along(project_id, &ticket.id);
        Ok(MarkedDone {
            answer: json!({ "ok": true, "ticket": ticket.label() }),
            messages,
        })
    }

    /// RAIL-130: whether a session works on a ticket it was started for,
    /// and so has `finish_ticket`. A session dropped on a rail wasn't
    /// (RAIL-137).
    pub fn is_ticket_session(&self, session_id: &str) -> bool {
        self.store.read(|state| {
            let Some(project_id) = state.project_id_for_session(session_id) else {
                return false;
            };
            let Some(board) = state.board(project_id) else {
                return false;
            };
            let Some(ticket) = board.nodes.get(session_id).and_then(BoardNode::ticket) else {
                return false;
            };
            board.tickets.get(&ticket).is_some_and(|t| started_for(t, session_id))
        })
    }

    /// RAIL-063, RAIL-133 `finish_ticket`: the session's report on the
    /// ticket it works on, kept until its turn ends. Links that aren't pull
    /// requests are left out. `send_to` picks which of its rail's arrows to
    /// other rails act (RAIL-148). Once its try is over, it's pointed to
    /// `mark_ticket_done` (RAIL-171).
    pub fn finish_ticket_from(&self, session_id: &str, args: &Value) -> Result<Value, String> {
        let Some((project_id, ticket)) = self.ticket_of_session(session_id) else {
            return Err(NOT_ON_A_TICKET.into());
        };
        if ticket.latest_session() != Some(session_id) {
            return Err(NOT_ON_A_TICKET.into());
        }
        // TICKET-037: a loose ticket's ▶ session reports as a rail's does.
        let at_work = self.read_board(&project_id, |_, board| loose::at_work(board, &ticket));
        if !at_work {
            // RAIL-171: one that needs the user on its rail is marked done
            // instead; one moved on, or loose, isn't this session's to.
            return Err(match ticket.status {
                TicketStatus::Done => done_already(&ticket),
                TicketStatus::NeedsYou if ticket.on_rail() => try_over(&ticket),
                _ => NOT_ON_A_TICKET.into(),
            });
        }
        let summary = slice_utf16(text(args, "summary").unwrap_or_default(), 0, BoardTicket::SUMMARY_MAX);
        if summary.is_empty() {
            return Err("Say what you did in summary".into());
        }
        let send_to = match send_to_names(args)? {
            Some(asked) => Some(self.read_board(&project_id, |_, board| {
                let name = board.rails.get(&ticket.rail).map_or("this rail", |r| r.name.as_str());
                picked_rails(name, &rails_after(board, &ticket.rail), &asked)
            })?),
            None => None,
        };
        let checks: Vec<TicketCheck> = match args.get("checks") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|c| {
                    let check = slice_utf16(text(c, "check")?, 0, BoardTicket::CHECK_MAX);
                    (!check.is_empty()).then(|| TicketCheck {
                        check,
                        passed: c.get("passed") == Some(&Value::Bool(true)),
                    })
                })
                .take(BoardTicket::CHECKS_MAX)
                .collect(),
            _ => Vec::new(),
        };
        let report = TicketReport {
            at: self.now(),
            done: args.get("done") == Some(&Value::Bool(true)),
            summary,
            checks,
            prs: pull_requests(args),
            send_to,
        };
        self.set_ticket_report(&project_id, &ticket.id, report);
        Ok(json!({ "ok": true, "ticket": label(ticket.number) }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::ticket;
    use super::*;

    #[test]
    fn rail_132_names_the_rails_to_choose_from() {
        assert_eq!(either(&["Code"]), "Code");
        assert_eq!(either(&["Code", "Review"]), "Code or Review");
        assert_eq!(either(&["Code", "Review", "Release"]), "Code, Review or Release");
    }

    #[test]
    fn rail_132_finds_a_rail_by_id_or_name() {
        let code = BoardRail::new("r1", "Code", 0.0, 0.0, 1.0);
        let review = BoardRail::new("r2", "Review", 0.0, 0.0, 2.0);
        let rails = [&code, &review];
        assert_eq!(find_rail(&rails, Some("r2")).unwrap().id, "r2");
        assert_eq!(find_rail(&rails, Some("code")).unwrap().id, "r1");
        assert_eq!(
            find_rail(&rails, Some("Ship")).unwrap_err(),
            "There’s no rail called “Ship”. Its rails: Code, Review."
        );
        assert_eq!(find_rail(&rails, None).unwrap_err(), "Say which rail: Code or Review");
        assert_eq!(find_rail(&[&code], None).unwrap().id, "r1");
        assert_eq!(
            find_rail(&[], None).unwrap_err(),
            "This board has no rails yet. The user can add one from New › New rail."
        );
    }

    /// Code (with its brain) and Review; T-1 and T-2 on Code, T-2 needing
    /// T-1 and T-1 worked on by `worker`; T-3 on Review.
    fn two_rails() -> BoardState {
        let mut board = BoardState::default();
        let mut code = BoardRail::new("code", "Code", 0.0, 0.0, 1.0);
        code.brain_id = Some("brain".into());
        board.rails.insert("code".into(), code);
        board
            .rails
            .insert("review".into(), BoardRail::new("review", "Review", 0.0, 0.0, 2.0));
        let mut one = ticket("t1", 1, "code");
        one.status = TicketStatus::Working;
        one.sessions = vec!["worker".into()];
        let mut two = ticket("t2", 2, "code");
        two.needs = vec!["t1".into()];
        for t in [one, two, ticket("t3", 3, "review")] {
            board.tickets.insert(t.id.clone(), t);
        }
        for id in ["planner", "brain", "worker"] {
            board
                .nodes
                .insert(id.into(), crate::archive::bare_node(id, 0.0, 0.0, false, 0.0));
        }
        let worker = board.nodes.get_mut("worker").unwrap();
        worker.set_rail(Some("code"));
        worker.set_ticket(Some("t1"));
        board
    }

    /// A ticket on `rail` called `title`.
    fn titled(id: &str, number: u32, rail: &str, title: &str) -> BoardTicket {
        BoardTicket {
            title: title.into(),
            ..ticket(id, number, rail)
        }
    }

    #[test]
    fn rail_150_a_session_or_a_brain_deletes_a_ticket_on_a_rail() {
        let mut board = two_rails();
        let mut effects = Effects::default();
        let mut delete =
            |board: &mut BoardState, by: &str, args: Value| delete_from(board, by, &args, 5.0, &mut effects);

        // An ordinary session, naming it as T-2.
        assert_eq!(
            delete(&mut board, "planner", json!({ "rail": "code", "ticket": "T-2" })).unwrap(),
            json!({ "ok": true, "rail": "Code", "ticket": "T-2", "title": "Ticket 2" })
        );
        assert!(!board.tickets.contains_key("t2"));

        // The rail's brain, naming it by its title: its session is stopped
        // and archived, as Delete ticket does.
        assert_eq!(
            delete(&mut board, "brain", json!({ "rail": " CODE ", "ticket": " ticket 1 " })).unwrap()["ticket"],
            "T-1"
        );
        assert!(!board.tickets.contains_key("t1"));
        let worker = &board.nodes["worker"];
        assert!(worker.archived && worker.ticket().is_none());

        // By its id, and the only rail left needs no naming.
        board.rails.shift_remove("code");
        delete(&mut board, "planner", json!({ "ticket": "t3" })).unwrap();
        assert!(board.tickets.is_empty());
        assert_eq!(effects.stop, vec!["worker".to_owned()]);
    }

    #[test]
    fn rail_150_a_ticket_that_needed_a_deleted_one_no_longer_does() {
        let mut board = two_rails();
        let mut effects = Effects::default();
        delete_from(
            &mut board,
            "planner",
            &json!({ "rail": "Code", "ticket": "T-1" }),
            5.0,
            &mut effects,
        )
        .unwrap();
        assert!(board.tickets.get("t2").unwrap().needs.is_empty());
    }

    #[test]
    fn rail_150_delete_ticket_refuses_what_isnt_its_rails_to_delete() {
        let mut board = two_rails();
        for t in [
            titled("t4", 4, "code", "Same"),
            titled("t5", 5, "code", "same"),
            titled("t6", 6, "", "Loose"),
        ] {
            board.tickets.insert(t.id.clone(), t);
        }
        let mut effects = Effects::default();
        let mut refused = |by: &str, args: Value| {
            let mut board = board.clone();
            delete_from(&mut board, by, &args, 5.0, &mut effects).unwrap_err()
        };
        let cases = [
            ("planner", json!({ "rail": "code" }), SAY_WHICH_TICKET),
            ("planner", json!({ "rail": "code", "ticket": " " }), SAY_WHICH_TICKET),
            ("planner", json!({ "ticket": "T-1" }), "Say which rail: Code or Review"),
            (
                "planner",
                json!({ "rail": "Ship", "ticket": "T-1" }),
                "There’s no rail called “Ship”. Its rails: Code, Review.",
            ),
            (
                "planner",
                json!({ "rail": "code", "ticket": "T-3" }),
                "T-3 isn’t on “Code”. It’s on “Review”.",
            ),
            (
                "brain",
                json!({ "rail": "code", "ticket": "t6" }),
                "T-6 isn’t on “Code”. It isn’t on a rail.",
            ),
            (
                "planner",
                json!({ "rail": "code", "ticket": "T-99" }),
                "There’s no ticket T-99 on this board",
            ),
            (
                "planner",
                json!({ "rail": "review", "ticket": "Ticket 1" }),
                "There’s no ticket “Ticket 1” on “Review”. Name it as list_rails gives it: T-41, its id or its title.",
            ),
            (
                "planner",
                json!({ "rail": "code", "ticket": "SAME" }),
                "More than one ticket on “Code” is called “SAME”: T-4 and T-5. Name the one to delete by its number.",
            ),
            (
                "worker",
                json!({ "rail": "code", "ticket": "T-1" }),
                "T-1 is the ticket you’re working on. Report on it instead of deleting it.",
            ),
        ];
        for (by, args, said) in cases {
            assert_eq!(refused(by, args), said);
        }
        assert!(effects.is_empty(), "nothing was stopped");
    }

    /// RAIL-148: a Router rail's job, as spec 23 suggests it.
    const ROUTER_JOB: &str = "Each ticket here is a raw request. Decide whether it’s a fix (something that’s broken, or doesn’t do what its spec says) or a new feature (anything else); read the code it’s about if you need to. Don’t change any code or open a pull request. Call finish_ticket with done true, a one-line verdict as the summary, and send_to [\"Fixer\"] for a fix or [\"Building\"] for a feature.";

    /// RAIL-148: a ticket that lands on Router, whose arrows move tickets on
    /// to Fixer and Building, is told the rail's job (fix or feature) and
    /// where it can send the ticket; its verdict's send_to then picks the
    /// one arrow that acts, which moves it there.
    #[test]
    fn rail_148_a_ticket_on_router_is_told_to_triage_and_send_to_routes_it_to_fixer_or_building() {
        use nodus_domain::{BoardLink, InkColor, LinkEnd, Transfer};

        use super::super::outputs::{moves_along, routed};
        use super::super::text::{Checkout, routing};
        use super::super::turns::ticket_start;

        let mut board = BoardState::default();
        let mut router = BoardRail::new("router", "Router", 0.0, 0.0, 1.0);
        router.job = Some(ROUTER_JOB.into());
        board.rails.insert("router".into(), router);
        board
            .rails
            .insert("fixer".into(), BoardRail::new("fixer", "Fixer", 400.0, 0.0, 2.0));
        board.rails.insert(
            "building".into(),
            BoardRail::new("building", "Building", 800.0, 0.0, 3.0),
        );
        for (id, to, at) in [("to-fixer", "fixer", 1.0), ("to-building", "building", 2.0)] {
            let arrow = BoardLink {
                id: id.into(),
                from: LinkEnd::on("router"),
                to: LinkEnd::on(to),
                color: InkColor::Graphite,
                label: String::new(),
                by: None,
                transfer: Some(Transfer::Move),
                created_at: at,
                style: Default::default(),
                extra: Map::new(),
            };
            board.links.insert(id.into(), arrow);
        }
        board
            .tickets
            .insert("t1".into(), titled("t1", 1, "router", "The footer overlaps the dock"));

        // Its first prompt: the rail's job, then where it can send it.
        let (_, _, prompt, _) = ticket_start(&board, "t1", Checkout::Folder).unwrap();
        assert!(
            prompt.starts_with("[Nodus] Ticket T-1 on the rail “Router”: The footer overlaps the dock\n\n"),
            "{prompt}"
        );
        assert!(
            prompt.contains(&format!("\n\nOn this rail: {ROUTER_JOB}\n\n")),
            "{prompt}"
        );
        let sends = routing(&["Fixer", "Building"]).unwrap();
        assert!(prompt.ends_with(&format!("\n\n{sends}")), "{prompt}");
        assert!(sends.contains("Pick where this one goes with finish_ticket’s send_to"));

        // Its verdict: a fix goes to Fixer, a feature to Building, each
        // named as the prompt names them (case aside), along one arrow
        // that moves it (RAIL-149).
        let is_rail = |id: &str| board.rails.contains_key(id);
        for (verdict, to) in [("Fixer", "fixer"), ("building", "building")] {
            let asked = send_to_names(&json!({ "send_to": [verdict] })).unwrap().unwrap();
            let picked = picked_rails("Router", &rails_after(&board, "router"), &asked).unwrap();
            assert_eq!(picked, [to]);
            let acting = routed(board.links.values(), "router", Some(picked.as_slice()), is_rail);
            assert_eq!(acting.len(), 1, "{verdict}");
            let moves = moves_along(&acting, is_rail).expect("it moves the ticket");
            assert_eq!(moves.to.node.as_deref(), Some(to));
        }
        // A rail Router has no arrow to is refused, naming the two it has.
        assert_eq!(
            picked_rails("Router", &rails_after(&board, "router"), &["Builder".to_owned()]).unwrap_err(),
            "There’s no arrow from “Router” to “Builder”. It can send to: Fixer, Building."
        );
    }
}
