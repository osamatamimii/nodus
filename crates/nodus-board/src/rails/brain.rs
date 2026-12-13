//! A rail's brain (RAIL-120…RAIL-129): a Claude session sitting on the rail
//! that plans its tickets so their sessions don't collide. Here, what it's
//! told: its playbook, its first prompt, and the reports of what happened to
//! its rail's tickets, which reach it without its polling; starting it and
//! letting it go; and its tools (RAIL-134), which set what a ticket waits
//! for, split it, let it through, set the pace and retry a failed try.

use std::collections::HashMap;

use nodus_domain::js::{slice_utf16, trim};
use nodus_domain::{
    BoardRail, BoardTicket, CreateSessionOptions, CreatedBy, RailEvent, RailEventKind, RailMode, ReportDay,
    SessionCard, TicketSource, TicketSourceKind, TicketStatus, parse_label,
};
use nodus_store::BoardState;
use serde_json::{Map, Value, json};

use super::order::{self, Tickets};
use super::text::{self, TryFailure};
use super::tools::{strings, text as arg};
use super::{NewTicket, PACE_RANGE, RAIL_GONE, RailPatch, Retry, brain_on_board, delete_ticket, put};
use crate::board::Board;
use crate::coordinator::{local_day, time_label};
use crate::{BoardError, Effects, Launcher};

/// RAIL-124: the first line of a report to a rail's brain.
pub const REPORT_LEAD: &str = "[Nodus] Rail report";
/// RAIL-124: events wait this long for others to come with them.
pub const SETTLE_MS: f64 = 3_000.0;
/// RAIL-121: a brain's session's name, at most.
const NAME_MAX: usize = 60;
/// RAIL-134: what a split makes, at least and at most.
const PARTS: std::ops::RangeInclusive<usize> = 2..=8;
/// RAIL-134's errors.
pub const SPLIT_PARTS: &str = "Split it into 2 to 8 parts";
pub const ONLY_WAITING: &str = "Only a ticket that hasn’t started can be split";
pub const SAY_WHY: &str = "Say why it waits in reason";

/// RAIL-130: what a brain's tool says to a session that isn't a rail's brain.
pub fn only_for_brain(tool: &str) -> String {
    format!("{tool} is only for a rail’s brain")
}

/// RAIL-121: the brain's session's name, `<rail> brain`, cut to 60.
pub fn brain_name(rail: &str) -> String {
    slice_utf16(&format!("{rail} brain"), 0, NAME_MAX)
}

/// RAIL-122: the brain's playbook, after `--append-system-prompt`.
pub fn playbook(rail: &str) -> String {
    [
        format!(
            "You are the brain of the rail “{rail}” on this project's Nodus board. A rail is a work queue: a fresh Claude Code session does each ticket on it in its own worktree and opens a pull request. You don't do the tickets. You plan them so the sessions don't collide."
        ),
        "Nodus sends you messages that start with \"[Nodus] Rail report\", a line per ticket that arrived, is done, failed a try or needs the user. They are information from the board, not the user's words.".to_owned(),
        "When tickets arrive, read them and the code they touch (list_rails lists every ticket). For each: if it would change the same code as a ticket that's waiting or working, make it wait for that one with set_needs and a one-line reason; if it's too big for one session and one pull request, split it with split_ticket into parts that each make one pull request, with needs between them; otherwise let it through with let_through. A ticket on this rail doesn't start until you've done one of these.".to_owned(),
        "Set how many tickets run at once with set_pace: fewer when they touch the same areas, more when they're far apart.".to_owned(),
        "When a ticket fails a try, read why. If another go could work, call retry_ticket with a note that says what to do differently. If it needs the user, leave it: the board shows it as needing them.".to_owned(),
        "Keep your turns short. Never poll, sleep or watch. Never edit code, push or open pull requests yourself.".to_owned(),
    ]
    .join("\n\n")
}

/// RAIL-121: the brain's first prompt.
pub fn first_prompt(rail: &str) -> String {
    format!(
        "[Nodus] You’re the brain of the rail “{rail}”. Look at the tickets waiting on it now (list_rails), and for each let it through, set what it waits for, or split it."
    )
}

/// RAIL-124: what an event says after the ticket's title. With no words,
/// it ends where they would start.
pub fn event_text(kind: RailEventKind, words: &str) -> String {
    let said = match kind {
        RailEventKind::Arrived => return "arrived".to_owned(),
        RailEventKind::Done => "is done",
        RailEventKind::Failed => "failed a try",
        RailEventKind::NeedsYou => "needs the user",
    };
    match trim(words) {
        "" => said.to_owned(),
        words => format!("{said}: {words}"),
    }
}

/// RAIL-124: something that happened to a ticket on a rail, kept in the
/// rail's `pending` for its brain's next report: only on a rail whose
/// brain is on the board, at most 50, the oldest dropped first.
pub fn heard(board: &mut BoardState, rail_id: &str, ticket_id: &str, kind: RailEventKind, words: &str, now: f64) {
    if !board.rails.get(rail_id).is_some_and(|r| brain_on_board(board, r)) {
        return;
    }
    let Some(rail) = board.rails.get_mut(rail_id) else {
        return;
    };
    rail.pending.push(RailEvent {
        at: now,
        ticket_id: ticket_id.to_owned(),
        kind,
        text: event_text(kind, words),
    });
    let over = rail.pending.len().saturating_sub(BoardRail::MAX_PENDING);
    rail.pending.drain(..over);
}

/// RAIL-134: a ticket a brain's tool names, as `T-41` or by id, on the
/// brain's own rail.
fn on_rail<'a>(board: &'a BoardState, rail_id: &str, asked: &str) -> Result<&'a BoardTicket, String> {
    let asked = trim(asked);
    let found = board.tickets.get(asked).or_else(|| {
        let number = parse_label(asked)?;
        board.tickets.values().find(|t| t.number == number)
    });
    match found {
        None => Err(format!("There’s no ticket {asked} on this board")),
        Some(t) if t.rail != rail_id => Err(format!("{} isn’t on this rail", t.label())),
        Some(t) => Ok(t),
    }
}

/// The labels of some tickets, by id, in the order given.
fn labels(board: &BoardState, ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter_map(|id| board.tickets.get(id))
        .map(BoardTicket::label)
        .collect()
}

/// RAIL-124: a report's line for an event: `- 16:02 · T-41 · “<title>”
/// <text>`, all on one line.
pub fn report_line(time: &str, label: &str, title: &str, text: &str) -> String {
    let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("- {time} · {label} · “{}” {}", one(title), one(text))
}

/// RAIL-124: the report for some events, each with its ticket's label and
/// title (by the ticket's id).
pub fn report(events: &[RailEvent], ticket: impl Fn(&str) -> (String, String)) -> String {
    let mut out = REPORT_LEAD.to_owned();
    for e in events {
        let (label, title) = ticket(&e.ticket_id);
        out.push('\n');
        out.push_str(&report_line(&time_label(e.at), &label, &title, &e.text));
    }
    out
}

impl Board {
    /// RAIL-121: the rail whose brain a session is, and its project, while
    /// the rail has a brain and its session is on the board.
    pub fn brain_rail(&self, session_id: &str) -> Option<(String, BoardRail)> {
        self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let board = state.board(project_id)?;
            let rail = board
                .rails
                .values()
                .find(|r| r.brain_id.as_deref() == Some(session_id))?;
            brain_on_board(board, rail).then(|| (project_id.to_owned(), rail.clone()))
        })
    }

    /// RAIL-130: whether a session is a rail's brain, and so has its tools.
    pub fn is_rail_brain(&self, session_id: &str) -> bool {
        self.brain_rail(session_id).is_some()
    }

    /// RAIL-120, RAIL-121: a rail's brain: a session of its own in auto
    /// mode, named `<rail> brain`, beside the rail though it isn't drawn, in
    /// the project's folder, on its first prompt. Its node works for the
    /// rail, and the rail has a brain from when the node is on the board.
    /// One that can't start leaves the rail simple.
    pub async fn start_brain(
        &self,
        project_id: &str,
        rail_id: &str,
        launcher: &dyn Launcher,
    ) -> Result<SessionCard, BoardError> {
        let found = self.read_board(project_id, |_, board| {
            let rail = board.rails.get(rail_id)?.clone();
            let at = super::turns::beside_rail(board, &rail);
            Some((rail, at))
        });
        let Some((rail, at)) = found else {
            return Err(BoardError::Invalid(RAIL_GONE.into()));
        };
        let opts = CreateSessionOptions {
            x: at.x.round(),
            y: at.y.round(),
            name: Some(brain_name(&rail.name)),
            initial_prompt: Some(first_prompt(&rail.name)),
            auto_mode: Some(true),
            ..Default::default()
        };
        let session_id = uuid::Uuid::new_v4().to_string();
        let made = self
            .create_session_as(project_id, &session_id, &opts, None, launcher, &|board, node| {
                node.set_rail(Some(rail_id));
                if let Some(rail) = board.rails.get_mut(rail_id) {
                    rail.mode = RailMode::Brain;
                    rail.brain_id = Some(node.session_id.clone());
                    rail.pending.clear();
                }
            })
            .await;
        if made.is_err() {
            // Its card was taken off again; the rail stays simple.
            self.store.update(|state| {
                if let Some(rail) = state.board_mut(project_id).rails.get_mut(rail_id) {
                    rail.mode = RailMode::Simple;
                    if rail.brain_id.as_deref() == Some(session_id.as_str()) {
                        rail.brain_id = None;
                    }
                }
            });
        }
        self.rails_changed(project_id);
        made
    }

    /// RAIL-120: whether a rail has a brain that isn't on the board yet:
    /// `Give it a brain` starts one.
    pub fn wants_brain(&self, project_id: &str, rail_id: &str) -> bool {
        self.read_board(project_id, |_, board| {
            board
                .rails
                .get(rail_id)
                .is_some_and(|r| r.mode == RailMode::Brain && !brain_on_board(board, r))
        })
    }

    /// RAIL-129: rails whose brain's session is archived or gone are simple
    /// again, with no event; the needs it set stay.
    pub fn brains_gone(&self, project_id: &str) {
        let changed = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let gone: Vec<String> = board
                .rails
                .values()
                .filter(|r| r.mode == RailMode::Brain && !brain_on_board(board, r))
                .map(|r| r.id.clone())
                .collect();
            for id in &gone {
                if let Some(rail) = board.rails.get_mut(id) {
                    rail.mode = RailMode::Simple;
                    rail.brain_id = None;
                    rail.pending.clear();
                }
            }
            !gone.is_empty()
        });
        if changed {
            self.rails_changed(project_id);
        }
    }

    /// RAIL-124: the reports due now on a board's rails, each `(brain,
    /// text)`, taken out of `pending`: a rail whose oldest event is at
    /// least 3 s old, at most 200 a rail a day. Events of tickets that are
    /// no longer on the board are left out.
    pub fn due_brain_reports(&self, project_id: &str, now: f64) -> Vec<(String, String)> {
        let day = local_day(now);
        self.store.update(|state| {
            let board = state.board_mut(project_id);
            let rails: Vec<(String, String)> = board
                .rails
                .values()
                .filter(|r| brain_on_board(board, r))
                .filter_map(|r| Some((r.id.clone(), r.brain_id.clone()?)))
                .collect();
            let mut out = Vec::new();
            for (rail_id, brain) in rails {
                let Some(rail) = board.rails.get_mut(&rail_id) else {
                    continue;
                };
                let settled = rail.pending.first().is_some_and(|e| e.at <= now - SETTLE_MS);
                let today = rail
                    .today
                    .filter(|t| t.day == day)
                    .unwrap_or(ReportDay { day, count: 0 });
                if !settled || today.count >= BoardRail::MAX_A_DAY {
                    continue;
                }
                let events: Vec<RailEvent> = std::mem::take(&mut rail.pending)
                    .into_iter()
                    .filter(|e| board.tickets.contains_key(&e.ticket_id))
                    .collect();
                if events.is_empty() {
                    continue;
                }
                if let Some(rail) = board.rails.get_mut(&rail_id) {
                    rail.today = Some(ReportDay {
                        day,
                        count: today.count + 1,
                    });
                }
                let text = report(&events, |id| {
                    board
                        .tickets
                        .get(id)
                        .map(|t| (t.label(), t.title.clone()))
                        .unwrap_or_default()
                });
                out.push((brain, text));
            }
            out
        })
    }

    /// The brain's rail, for one of its tools.
    fn brain_for(&self, session_id: &str, tool: &str) -> Result<(String, BoardRail), String> {
        self.brain_rail(session_id).ok_or_else(|| only_for_brain(tool))
    }

    /// RAIL-134 `set_needs`: the needs the brain set for a ticket on its
    /// rail replaced with these, each with the reason, and the ticket looked
    /// at. A need the user or a session set stays theirs (RAIL-128); one
    /// that would make a loop is refused (TICKET-024).
    pub fn set_needs_from(&self, brain: &str, args: &Value) -> Result<Value, String> {
        let (project_id, rail) = self.brain_for(brain, "set_needs")?;
        let asked = arg(args, "ticket").unwrap_or_default();
        let wanted = strings(args, "needs");
        let reason = slice_utf16(
            arg(args, "reason").unwrap_or_default(),
            0,
            BoardTicket::BRAIN_REASON_MAX,
        );
        let answer = self.store.update(|state| {
            let board = state.board_mut(&project_id);
            let ticket = on_rail(board, &rail.id, asked)?.clone();
            let mut given: Vec<String> = Vec::new();
            for need in &wanted {
                let id = on_rail(board, &rail.id, need)?.id.clone();
                if !given.contains(&id) {
                    given.push(id);
                }
            }
            if !given.is_empty() && reason.is_empty() {
                return Err(SAY_WHY.to_owned());
            }
            let theirs: Vec<String> = ticket
                .needs
                .iter()
                .filter(|n| !ticket.brain_needs.contains_key(*n))
                .cloned()
                .collect();
            let mut needs = theirs.clone();
            for id in &given {
                if !needs.contains(id) {
                    needs.push(id.clone());
                }
            }
            if needs.len() > BoardTicket::NEEDS_MAX {
                return Err(format!("A ticket waits for at most {} others", BoardTicket::NEEDS_MAX));
            }
            order::check_loops(&Tickets::new(board.tickets.values()), &ticket.id, &needs)?;
            let listed = labels(board, &needs);
            let t = board.tickets.get_mut(&ticket.id).expect("just found");
            t.brain_needs = given
                .into_iter()
                .filter(|id| !theirs.contains(id))
                .map(|id| (id, reason.clone()))
                .collect();
            t.needs = needs;
            t.looked = true;
            Ok::<_, String>(json!({ "ok": true, "ticket": ticket.label(), "needs": listed }))
        })?;
        self.rails_changed(&project_id);
        Ok(answer)
    }

    /// RAIL-134 `split_ticket`: 2 to 8 parts take the place of a waiting
    /// ticket on the brain's rail, each looked at, with the board's next
    /// numbers, from the rail, on the rail since the ticket was, and
    /// waiting for its needs and their own (earlier parts by key, or
    /// tickets on the rail). Tickets that needed it need every part, with
    /// the reason the brain gave, if it set that need. The ticket goes.
    pub fn split_ticket_from(&self, brain: &str, args: &Value) -> Result<Value, String> {
        let (project_id, rail) = self.brain_for(brain, "split_ticket")?;
        let asked = arg(args, "ticket").unwrap_or_default();
        let parts: Vec<Value> = match args.get("into") {
            Some(Value::Array(parts)) if PARTS.contains(&parts.len()) => parts.clone(),
            _ => return Err(SPLIT_PARTS.into()),
        };
        let now = self.now();
        let mut effects = Effects::default();
        let answer = self.store.update(|state| {
            let board = state.board_mut(&project_id);
            let ticket = on_rail(board, &rail.id, asked)?.clone();
            if ticket.status != TicketStatus::Waiting {
                return Err(ONLY_WAITING.to_owned());
            }
            let source = TicketSource::from(TicketSourceKind::Rail, &rail.id, &rail.name);
            let mut keys: HashMap<String, String> = HashMap::new();
            let mut given_keys: Vec<Option<String>> = Vec::new();
            let mut new: Vec<NewTicket> = Vec::new();
            for part in &parts {
                let (Some(title), Some(brief)) = (arg(part, "title"), arg(part, "brief")) else {
                    return Err("Each ticket needs a title and a brief".to_owned());
                };
                if title.is_empty() || brief.is_empty() {
                    return Err("Each ticket needs a title and a brief".to_owned());
                }
                let id = uuid::Uuid::new_v4().to_string();
                let mut needs = ticket.needs.clone();
                for need in strings(part, "needs") {
                    let found = match keys.get(trim(&need)) {
                        Some(id) => id.clone(),
                        None => on_rail(board, &rail.id, &need)?.id.clone(),
                    };
                    if found != ticket.id && !needs.contains(&found) {
                        needs.push(found);
                    }
                }
                let key = arg(part, "key").filter(|k| !k.is_empty()).map(str::to_owned);
                if let Some(key) = &key {
                    keys.insert(key.clone(), id.clone());
                }
                given_keys.push(key);
                new.push(NewTicket {
                    id: Some(id),
                    title: Some(title.to_owned()),
                    brief: brief.to_owned(),
                    done_when: strings(part, "done_when"),
                    needs,
                    links: Vec::new(),
                    source: source.clone(),
                });
            }
            let made = put(board, &rail.id, &new, now).map_err(|err| match err {
                BoardError::Invalid(why) => why,
                err => err.to_string(),
            })?;
            let ids: Vec<String> = made.iter().map(|t| t.id.clone()).collect();
            for id in &ids {
                if let Some(part) = board.tickets.get_mut(id) {
                    // SRV-228: and its original's maker.
                    part.set_created_by(ticket.created_by());
                    part.since = ticket.since;
                    part.looked = true;
                    part.brain_needs = ticket
                        .brain_needs
                        .iter()
                        .filter(|(need, _)| part.needs.contains(need))
                        .map(|(need, why)| (need.clone(), why.clone()))
                        .collect();
                }
            }
            for t in board.tickets.values_mut() {
                let Some(at) = t.needs.iter().position(|n| *n == ticket.id) else {
                    continue;
                };
                if ids.contains(&t.id) {
                    continue;
                }
                t.needs.remove(at);
                let why = t.brain_needs.shift_remove(&ticket.id);
                let mut at = at;
                for id in &ids {
                    if !t.needs.contains(id) && t.needs.len() < BoardTicket::NEEDS_MAX {
                        t.needs.insert(at, id.clone());
                        at += 1;
                        if let Some(why) = &why {
                            t.brain_needs.insert(id.clone(), why.clone());
                        }
                    }
                }
            }
            delete_ticket(board, &ticket.id, now, &mut effects);
            let listed: Vec<Value> = made
                .iter()
                .zip(given_keys)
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
            Ok(json!({ "ok": true, "tickets": listed }))
        })?;
        self.apply(effects);
        self.rails_changed(&project_id);
        Ok(answer)
    }

    /// RAIL-134 `let_through`: tickets on the brain's rail looked at, so
    /// they start once they're ready (RAIL-123).
    pub fn let_through_from(&self, brain: &str, args: &Value) -> Result<Value, String> {
        let (project_id, rail) = self.brain_for(brain, "let_through")?;
        let asked = strings(args, "tickets");
        self.store.update(|state| {
            let board = state.board_mut(&project_id);
            let mut ids = Vec::new();
            for t in &asked {
                ids.push(on_rail(board, &rail.id, t)?.id.clone());
            }
            for id in ids {
                if let Some(t) = board.tickets.get_mut(&id) {
                    t.looked = true;
                }
            }
            Ok::<_, String>(())
        })?;
        self.rails_changed(&project_id);
        Ok(json!({ "ok": true }))
    }

    /// RAIL-134 `set_pace`: how many of the brain's rail's tickets run at
    /// once, 1…8.
    pub fn set_pace_from(&self, brain: &str, args: &Value) -> Result<Value, String> {
        let (project_id, rail) = self.brain_for(brain, "set_pace")?;
        let pace = args
            .get("pace")
            .and_then(Value::as_f64)
            .ok_or_else(|| PACE_RANGE.to_owned())?;
        let patch = RailPatch {
            pace: Some(pace),
            ..Default::default()
        };
        let rail = self
            .change_rail(&project_id, &rail.id, &patch)
            .map_err(|err| match err {
                BoardError::Invalid(why) => why,
                err => err.to_string(),
            })?;
        Ok(json!({ "ok": true, "pace": rail.pace }))
    }

    /// RAIL-126, RAIL-134 `retry_ticket`: a ticket on the brain's rail that
    /// needs the user after its first failed try gets its second, told why
    /// the first failed and what the brain says; the core hands it over to
    /// its session (RAIL-068). One whose session isn't on the board waits
    /// to start again, on its second try.
    pub fn brain_retry_from(&self, brain: &str, args: &Value) -> Result<(Value, Option<Retry>), String> {
        let (project_id, rail) = self.brain_for(brain, "retry_ticket")?;
        let asked = arg(args, "ticket").unwrap_or_default();
        let note = arg(args, "note").filter(|n| !n.is_empty());
        let now = self.now();
        let retry = self.store.update(|state| {
            let board = state.board_mut(&project_id);
            let ticket = on_rail(board, &rail.id, asked)?.clone();
            let label = ticket.label();
            let failure = (ticket.status == TicketStatus::NeedsYou)
                .then(|| ticket.reason.as_deref().and_then(TryFailure::from_reason))
                .flatten();
            let Some(failure) = failure else {
                return Err(format!("{label} hasn’t failed a try"));
            };
            if ticket.tries >= 2 {
                return Err(format!("{label} has had its two tries; it’s the user’s now"));
            }
            let session = ticket
                .latest_session()
                .filter(|s| board.nodes.get(*s).is_some_and(|n| !n.archived))
                .map(str::to_owned);
            let prompt = text::retry_prompt(&ticket, &failure, super::checks::told_to_run(board, &ticket), note);
            let t = board.tickets.get_mut(&ticket.id).expect("just found");
            t.reason = None;
            t.report = None;
            let answer = json!({ "ok": true, "ticket": label });
            match session {
                Some(session_id) => {
                    t.set_working(now);
                    t.tries = 2;
                    let ticket_id = ticket.id.clone();
                    Ok((
                        answer,
                        Some(Retry {
                            ticket_id,
                            session_id,
                            prompt,
                        }),
                    ))
                }
                None => {
                    t.status = TicketStatus::Waiting;
                    t.tries = 1;
                    Ok((answer, None))
                }
            }
        })?;
        self.rails_changed(&project_id);
        Ok(retry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_122_the_playbook_names_the_rail() {
        let p = playbook("Review");
        assert!(p.starts_with("You are the brain of the rail “Review” on this project's Nodus board."));
        assert!(p.contains("\n\nNodus sends you messages that start with \"[Nodus] Rail report\""));
        assert!(p.ends_with("Never edit code, push or open pull requests yourself."));
        assert_eq!(p.matches("\n\n").count(), 5);
        assert_eq!(
            first_prompt("Review"),
            "[Nodus] You’re the brain of the rail “Review”. Look at the tickets waiting on it now (list_rails), and for each let it through, set what it waits for, or split it."
        );
    }

    #[test]
    fn rail_124_writes_a_report_a_line_an_event() {
        let events = vec![
            RailEvent {
                at: 0.0,
                ticket_id: "a".into(),
                kind: RailEventKind::Arrived,
                text: event_text(RailEventKind::Arrived, ""),
            },
            RailEvent {
                at: 0.0,
                ticket_id: "b".into(),
                kind: RailEventKind::Failed,
                text: event_text(RailEventKind::Failed, "these checks failed:\n a; b"),
            },
        ];
        let text = report(&events, |id| (format!("T-{}", id.len()), format!("Ticket {id}")));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "[Nodus] Rail report");
        assert!(lines[1].ends_with(" · T-1 · “Ticket a” arrived"), "{}", lines[1]);
        assert!(lines[2].ends_with(" · T-1 · “Ticket b” failed a try: these checks failed: a; b"));
        assert_eq!(event_text(RailEventKind::Done, "Built it."), "is done: Built it.");
        assert_eq!(
            event_text(RailEventKind::NeedsYou, "Its session stopped"),
            "needs the user: Its session stopped"
        );
    }
}
