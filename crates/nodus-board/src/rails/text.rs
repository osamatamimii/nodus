//! What Nodus says to a ticket's session (RAIL-061, RAIL-068, RAIL-081,
//! RAIL-084, RAIL-137) and to a card its rail's arrow points at (RAIL-105),
//! why a try failed (RAIL-080), the names a ticket's session and branch
//! get (RAIL-060, RAIL-071), and the sentence a rail explains itself in
//! (RAIL-187…RAIL-189).

use nodus_domain::js::{slice_utf16, trim};
use nodus_domain::markdown::fenced;
use nodus_domain::{
    BoardLink, BoardRail, BoardTicket, CheckEnd, CheckRun, CheckState, CheckStep, CheckStepKind, CiState, RailMode,
    RailProcessor, TicketReport, Transfer, branch_slug, parse_label,
};

use super::checks::{self, CheckPlan};

/// RAIL-060: a ticket's session's name, at most.
const SESSION_NAME_MAX: usize = 60;

/// RAIL-061: what ends a ticket's first prompt (28 CHECK-031: “done when”,
/// so "checks" only means a rail's).
pub const FINISH_RULES: &str = "Check each “done when” yourself. Then call finish_ticket with done, a two- or three-sentence summary of what you did and checked, the pull request’s URL, and how each “done when” went. If you can’t finish it, call finish_ticket with done false and say what’s in the way. Ask the user only when you can’t go on without them.";

/// RAIL-068: what a rail's one session is told with each ticket.
pub const ONE_SESSION: &str = "This session takes the rail’s tickets in turn: finish this one before the next comes.";

/// RAIL-137: what ends a dropped session's step.
pub const STEP_END: &str = "When it’s done, end your turn with a short summary of what you did and checked.";

/// `"Code, Review and Release"`, with `word` before the last.
pub fn joined(names: &[&str], word: &str) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} {word} {last}", rest.join(", ")),
    }
}

/// RAIL-061, RAIL-148: what a ticket's first prompt says about `send_to`
/// when its rail's arrows lead to two or more rails (`after`, their names).
pub fn routing(after: &[&str]) -> Option<String> {
    (after.len() > 1).then(|| {
        format!(
            "This rail sends finished tickets on to {}. Pick where this one goes with finish_ticket’s send_to: the names of the rails it should go to, or [] to keep it done here. Leave it out and it goes to all of them.",
            joined(after, "and")
        )
    })
}

/// RAIL-060: `T-41 <title>`, cut to 60 units.
pub fn session_name(ticket: &BoardTicket) -> String {
    slice_utf16(&format!("{} {}", ticket.label(), ticket.title), 0, SESSION_NAME_MAX)
}

/// RAIL-071: a ticket's branch, `nodus/t-41-<title slug>`, with the first 4
/// of its id added when that name is `taken`.
pub fn ticket_branch(ticket: &BoardTicket, taken: bool) -> String {
    let slug = branch_slug(&ticket.title);
    let mut branch = format!("nodus/t-{}", ticket.number);
    if !slug.is_empty() {
        branch.push('-');
        branch.push_str(&slug);
    }
    if taken {
        let short: String = ticket.id.chars().filter(char::is_ascii_alphanumeric).take(4).collect();
        branch.push('-');
        branch.push_str(&short);
    }
    branch
}

/// RAIL-061: the rail whose results its first prompt says it left: the
/// last it was done on, or for a copy not yet done anywhere, the rail it
/// was copied from. By id.
pub fn earlier_rail(ticket: &BoardTicket) -> Option<&str> {
    match ticket.passed.last() {
        Some(last) if *last != ticket.rail => Some(last),
        Some(_) => ticket.passed.iter().rev().nth(1).map(String::as_str),
        None => ticket
            .copied_from
            .as_ref()
            .and(ticket.source.id.as_deref())
            .filter(|_| ticket.source.kind == nodus_domain::TicketSourceKind::Rail),
    }
}

/// The first line of a ticket's prompts (RAIL-061, RAIL-137); a loose
/// one's, on no rail, says none (TICKET-036).
fn lead(ticket: &BoardTicket, rail: Option<&BoardRail>) -> String {
    match rail {
        Some(rail) => format!(
            "[Nodus] Ticket {} on the rail “{}”: {}",
            ticket.label(),
            rail.name,
            ticket.title
        ),
        None => format!("[Nodus] Ticket {}: {}", ticket.label(), ticket.title),
    }
}

/// Where a ticket's worktree branch starts, for its first prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkout<'a> {
    /// RAIL-070: in the project's folder, with no branch of its own.
    Folder,
    /// In its worktree (`ticket.worktree`), whose branch starts from this.
    Worktree { start: &'a str },
    /// RAIL-068: in the rail's one session, which takes the tickets in turn.
    OneSession,
}

/// RAIL-061: a ticket's first prompt. `earlier_rail` names the rail it was
/// last done on, `needs` are what it waits for, as tickets, and `after`
/// names the rails its rail's arrows lead to (RAIL-148). A loose ticket run
/// where it is (TICKET-036) has no `rail`, so no rail's job.
pub fn first_prompt(
    ticket: &BoardTicket,
    rail: Option<&BoardRail>,
    earlier_rail: Option<&str>,
    needs: &[&BoardTicket],
    after: &[&str],
    checkout: Checkout<'_>,
) -> String {
    let mut sections: Vec<String> = vec![lead(ticket, rail), ticket.brief.clone()];
    if !ticket.done_when.is_empty() {
        let mut checks = "Done when:".to_owned();
        for check in &ticket.done_when {
            checks.push_str(&format!("\n- {check}"));
        }
        sections.push(checks);
    }
    if let Some(job) = rail.and_then(|r| r.job.as_deref()).map(trim).filter(|j| !j.is_empty()) {
        sections.push(format!("On this rail: {job}"));
    }
    // CHECK-032: the rail's checks, so its session runs them first.
    sections.extend(rail.and_then(|r| checks_section(&CheckPlan::of(r))));
    let mut earlier = Vec::new();
    if let (Some(name), Some(summary)) = (earlier_rail, ticket.results.summary.as_deref()) {
        earlier.push(format!("Earlier, on “{name}”: {summary}"));
    }
    if !ticket.results.prs.is_empty() {
        earlier.push(format!("Pull requests: {}", ticket.results.prs.join(", ")));
    }
    sections.push(earlier.join("\n"));
    if !needs.is_empty() {
        let waits: Vec<String> = needs.iter().map(|n| format!("{} {}", n.label(), n.title)).collect();
        sections.push(format!("It waits for: {}", waits.join(", ")));
    }
    // TICKET-057: where it lives outside Nodus first.
    let related: Vec<&str> = ticket.url.iter().chain(&ticket.links).map(String::as_str).collect();
    if !related.is_empty() {
        sections.push(format!("Related: {}", related.join(", ")));
    }
    sections.push(match (checkout, &ticket.worktree) {
        (Checkout::OneSession, _) => ONE_SESSION.to_owned(),
        (Checkout::Worktree { start }, Some(worktree)) => {
            let mut s = format!(
                "You’re in a worktree of your own, on the branch {}, which starts from {start}. Work only on this ticket. When it’s done, commit, push the branch, and open a pull request with gh pr create --base {}.",
                worktree.branch, worktree.base
            );
            if !ticket.results.prs.is_empty() {
                s.push_str(&format!(
                    " This ticket already has {}: push to that branch rather than opening another.",
                    ticket.results.prs.join(", ")
                ));
            }
            s
        }
        _ => "Work only on this ticket.".to_owned(),
    });
    sections.push(FINISH_RULES.to_owned());
    sections.extend(routing(after));
    join_sections(sections)
}

/// Sections a blank line apart, empty ones left out.
fn join_sections(sections: Vec<String>) -> String {
    sections
        .into_iter()
        .filter(|s| !trim(s).is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A reason put in a sentence that ends with its own full stop.
fn clause(text: &str) -> &str {
    trim(text).trim_end_matches('.')
}

/// RAIL-137: a dropped session's step, for a session without finish_ticket.
pub fn step_prompt(ticket: &BoardTicket, rail: &BoardRail, step: &str) -> String {
    join_sections(vec![
        lead(ticket, Some(rail)),
        trim(step).to_owned(),
        STEP_END.to_owned(),
    ])
}

/// RAIL-081: a first failed try's second go, with the brain's note when it
/// asked for it (RAIL-134). `checks_run` says its rail's checks run
/// (CHECK-004): then it's told to run them too (CHECK-033). After the
/// rail's checks failed, it's told what failed, from its check run
/// (CHECK-024).
pub fn retry_prompt(ticket: &BoardTicket, failure: &TryFailure, checks_run: bool, brain_note: Option<&str>) -> String {
    let again = match failure {
        TryFailure::RailChecks(_) => {
            "fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket"
        }
        _ if checks_run => {
            "fix what failed, check each “done when” again and run the rail’s checks, then call finish_ticket"
        }
        _ => "fix what failed, check each “done when” again, then call finish_ticket",
    };
    let mut out = format!(
        "[Nodus] {} isn’t finished: {}. Have one more go: {again}.",
        ticket.label(),
        clause(&failure.for_claude())
    );
    if let TryFailure::RailChecks(_) = failure
        && let Some(blocks) = ticket
            .check_run
            .as_ref()
            .filter(|r| ran_here(ticket, r))
            .and_then(failed_blocks)
    {
        out.push_str("\n\n");
        out.push_str(&blocks);
    }
    if let Some(note) = brain_note.map(trim).filter(|n| !n.is_empty()) {
        out.push_str(&format!("\n\nThe rail’s brain says: {note}"));
    }
    out
}

/// RAIL-084: the user's `Retry`, and `Retry with a note…`. On a rail whose
/// checks run, it's told to run them (CHECK-033); after they failed, to
/// run them first, with what failed (CHECK-024).
pub fn user_retry_prompt(ticket: &BoardTicket, note: Option<&str>, checks_run: bool) -> String {
    let mut out = format!("[Nodus] The user asked you to try {} again.", ticket.label());
    if let Some(reason) = ticket.reason.as_deref().map(clause).filter(|r| !r.is_empty()) {
        out.push_str(&format!(" Last time: {reason}."));
    }
    let failed = ticket
        .check_run
        .as_ref()
        .filter(|r| ran_here(ticket, r) && r.end == Some(CheckEnd::Failed))
        .filter(|_| ticket.reason.as_deref().is_some_and(|r| r.starts_with(CHECKS_FAILED)));
    match failed {
        Some(run) => {
            out.push_str(" Run the rail’s checks, check each “done when” again, then call finish_ticket.");
            if let Some(blocks) = failed_blocks(run) {
                out.push_str("\n\n");
                out.push_str(&blocks);
            }
        }
        None if checks_run => {
            out.push_str(" Check each “done when” again and run the rail’s checks, then call finish_ticket.");
        }
        None => out.push_str(" Check each “done when” again, then call finish_ticket."),
    }
    if let Some(note) = note.map(trim).filter(|n| !n.is_empty()) {
        out.push_str(&format!("\n\nThe user says: {note}"));
    }
    out
}

/// Whether a check run was its ticket's on the rail it's on now.
fn ran_here(ticket: &BoardTicket, run: &CheckRun) -> bool {
    run.rail == ticket.rail
}

/// CHECK-024: a block for each check that failed in a run, blank lines
/// between them, CI's last; none when nothing failed.
fn failed_blocks(run: &CheckRun) -> Option<String> {
    let mut blocks: Vec<String> = run
        .steps
        .iter()
        .filter(|s| s.state == CheckState::Failed)
        .map(failed_block)
        .collect();
    blocks.extend(ci_blocks(run));
    (!blocks.is_empty()).then(|| blocks.join("\n\n"))
}

/// CHECK-040, CHECK-041, CHECK-047: what a session hears of CI that
/// failed: that it has no pull request, that one ran on another commit,
/// or each failed job with its link and last lines.
fn ci_blocks(run: &CheckRun) -> Vec<String> {
    let Some(ci) = run.ci.as_ref().filter(|c| c.state == CiState::Failed) else {
        return Vec::new();
    };
    if ci.prs.is_empty() {
        return vec![checks::NO_PR.to_owned()];
    }
    let mut out = Vec::new();
    for pr in &ci.prs {
        if let Some(commit) = run.commit.as_deref().filter(|c| checks::ran_elsewhere(pr, Some(c))) {
            out.push(checks::push_it(pr, commit));
            continue;
        }
        for job in pr.jobs.iter().filter(|j| j.state == CheckState::Failed) {
            let link = job.url.as_deref().map(|u| format!(" ({u})")).unwrap_or_default();
            let first = format!("{} failed: {}{link}.", pr.label(), job.name);
            out.push(match job.tail.as_deref().filter(|t| !trim(t).is_empty()) {
                Some(tail) => format!("{first} Its last lines:\n{}", fenced(tail)),
                None => first,
            });
        }
    }
    out
}

/// CHECK-024: what a session hears of one failed step: a command's exit
/// and last lines, or an agent check's reason.
fn failed_block(step: &CheckStep) -> String {
    if step.kind == CheckStepKind::Agent {
        let reason = step.reason.as_deref().map(trim).unwrap_or_default();
        return format!("A fresh Claude checked “{}” and says: {reason}", step.text);
    }
    let what = match step.exit {
        Some(exit) => format!(
            "`{}` failed with exit code {exit} after {}.",
            step.text,
            took(step.ms.unwrap_or_default())
        ),
        None => format!("`{}` was stopped after 20 minutes.", step.text),
    };
    match step.tail.as_deref().filter(|t| !trim(t).is_empty()) {
        Some(tail) => format!("{what} Its last lines:\n{}", fenced(tail)),
        None => format!("{what} It printed nothing."),
    }
}

/// CHECK-024: how long a check took: `45s`, `1m 12s` under 10 minutes,
/// `12m` under an hour, then `1h 5m`.
pub fn took(ms: f64) -> String {
    let secs = (ms.max(0.0) / 1000.0).round() as u64;
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    match secs {
        0..60 => format!("{s}s"),
        60..600 => format!("{m}m {s}s"),
        600..3600 => format!("{m}m"),
        _ => format!("{h}h {m}m"),
    }
}

/// CHECK-032: the first prompt's section on the rail's checks, while they
/// run: the Before line, each command that runs here, each `ciOnly` one
/// while it waits for CI, each agent check and CI; none when it checks
/// nothing, or while they wait for the user (CHECK-142), so a session
/// isn't asked to run commands the user hasn't allowed.
pub fn checks_section(plan: &CheckPlan<'_>) -> Option<String> {
    if !plan.runs() || plan.waits {
        return None;
    }
    let mut lines = vec!["Before it’s done, Nodus runs this rail’s checks itself:".to_owned()];
    if let Some(before) = plan.before {
        lines.push(format!("- First, to set up: {before}"));
    }
    lines.extend(plan.commands.iter().map(|c| format!("- {}", c.text)));
    lines.extend(
        plan.ci_only
            .iter()
            .map(|c| format!("- {} (CI runs this one; don’t run it here)", c.text)),
    );
    lines.extend(
        plan.agents
            .iter()
            .map(|c| format!("- A fresh Claude checks: {}", c.text)),
    );
    if plan.ci {
        lines.push("- CI on your pull request passes, so push every commit.".to_owned());
    }
    lines.push(if plan.commands.is_empty() {
        "Make sure of these before you call finish_ticket.".to_owned()
    } else {
        "Run the commands yourself and fix what fails before you call finish_ticket.".to_owned()
    });
    Some(lines.join("\n"))
}

/// RAIL-068: the number of the ticket a prompt is for, when it's one of a
/// ticket's prompts: its first or a step (RAIL-061, RAIL-137), a second try
/// (RAIL-081) or the user's retry (RAIL-084). None for any other words.
pub fn prompt_ticket(prompt: &str) -> Option<u32> {
    let rest = prompt.trim_start().strip_prefix("[Nodus] ")?;
    let label = if let Some(lead) = rest.strip_prefix("Ticket ") {
        lead.split_once(" on the rail “")?.0
    } else if let Some(retry) = rest.strip_prefix("The user asked you to try ") {
        retry.split_once(" again.")?.0
    } else {
        rest.split_once(" isn’t finished: ")?.0
    };
    parse_label(label)
}

/// RAIL-105: what a rail's arrow sends a Claude card when a ticket is done.
pub fn rail_message(rail: &BoardRail, ticket: &BoardTicket) -> String {
    let mut out = format!(
        "[Nodus] From the rail “{}”: {} {} is done.",
        rail.name,
        ticket.label(),
        ticket.title
    );
    let mut body = Vec::new();
    if let Some(summary) = ticket.results.summary.as_deref().map(trim).filter(|s| !s.is_empty()) {
        body.push(summary.to_owned());
    }
    if !ticket.results.prs.is_empty() {
        body.push(format!("Pull requests: {}", ticket.results.prs.join(", ")));
    }
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(&body.join("\n"));
    }
    out
}

/// RAIL-080: why a try failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TryFailure {
    /// Its turn ended with no report from that turn.
    NoReport,
    /// It said it isn't done, with its summary.
    NotDone(String),
    /// It said these done-when lines failed (28 CHECK-030).
    DoneWhen(Vec<String>),
    /// The rail's checks failed, by their labels (28 CHECK-022).
    RailChecks(Vec<String>),
    /// The turn ended on an API error that isn't the usage limit.
    Error(String),
    /// Its session stopped (RAIL-067).
    Stopped,
}

impl TryFailure {
    /// What its session is told, in RAIL-081's retry.
    pub fn for_claude(&self) -> String {
        match self {
            Self::NoReport => "you ended your turn without calling finish_ticket".to_owned(),
            Self::NotDone(summary) => format!("you said it isn’t done: {}", trim(summary)),
            Self::DoneWhen(lines) => format!("you said these “done when” lines failed: {}", lines.join("; ")),
            Self::RailChecks(labels) => format!("the rail’s checks failed: {}", labels.join(", ")),
            Self::Error(message) => format!("your turn ended on an error: {}", trim(message)),
            Self::Stopped => "your session stopped".to_owned(),
        }
    }

    /// What the user is told: the ticket's `reason`, up to 300 units.
    pub fn for_user(&self) -> String {
        let text = match self {
            Self::NoReport => NO_REPORT.to_owned(),
            Self::NotDone(summary) => format!("{NOT_DONE}{}", trim(summary)),
            Self::DoneWhen(lines) => format!("{DONE_WHEN}{}", lines.join("; ")),
            Self::RailChecks(labels) => format!("{CHECKS_FAILED}{}", labels.join(", ")),
            Self::Error(message) => format!("{ERROR}{}", trim(message)),
            Self::Stopped => STOPPED.to_owned(),
        };
        slice_utf16(&text, 0, BoardTicket::REASON_MAX)
    }

    /// RAIL-134: a failed try again, from the reason the user was given
    /// ([`Self::for_user`]), so a rail's brain can retry it with what its
    /// session is told. None for a reason that isn't a failed try: the
    /// account's own error (RAIL-083), a session waiting for the user, one
    /// that couldn't start, checks that couldn't run (CHECK-021). A reason
    /// from before Checks, `Checks failed: <done-when lines>`, reads as the
    /// rail's checks failing (CHECK-030).
    pub fn from_reason(reason: &str) -> Option<Self> {
        let reason = trim(reason);
        match reason {
            NO_REPORT => return Some(Self::NoReport),
            STOPPED => return Some(Self::Stopped),
            _ => {}
        }
        if let Some(summary) = reason.strip_prefix(NOT_DONE) {
            return Some(Self::NotDone(summary.to_owned()));
        }
        if let Some(lines) = reason.strip_prefix(DONE_WHEN) {
            return Some(Self::DoneWhen(lines.split("; ").map(str::to_owned).collect()));
        }
        if let Some(labels) = reason.strip_prefix(CHECKS_FAILED) {
            return Some(Self::RailChecks(labels.split(", ").map(str::to_owned).collect()));
        }
        reason
            .strip_prefix(ERROR)
            .map(|message| Self::Error(message.to_owned()))
    }
}

/// RAIL-080: the user's words for why a try failed.
const NO_REPORT: &str = "Ended its turn without saying it’s done";
const NOT_DONE: &str = "Not done: ";
/// CHECK-030: done-when lines its session said failed.
const DONE_WHEN: &str = "Done when not met: ";
/// CHECK-022: the rail's checks that failed.
pub const CHECKS_FAILED: &str = "Checks failed: ";
/// CHECK-021: checks that couldn't run, which aren't a failed try.
pub const CHECKS_COULDNT_RUN: &str = "Checks couldn’t run: ";
const ERROR: &str = "Its turn ended on an error: ";
const STOPPED: &str = "Its session stopped";

/// RAIL-064, RAIL-080: how a turn went, from the report its session made
/// in that turn (none when it made none): done when it says so and no
/// done-when line failed.
pub fn verdict(report: Option<&TicketReport>) -> Result<(), TryFailure> {
    let Some(report) = report else {
        return Err(TryFailure::NoReport);
    };
    if !report.done {
        return Err(TryFailure::NotDone(report.summary.clone()));
    }
    let failed: Vec<String> = report
        .checks
        .iter()
        .filter(|c| !c.passed)
        .map(|c| c.check.clone())
        .collect();
    if failed.is_empty() {
        Ok(())
    } else {
        Err(TryFailure::DoneWhen(failed))
    }
}

/// RAIL-188: a card's title or a note's line in the sentence, at most.
const TOLD_MAX: usize = 30;

/// RAIL-188: a run of a rail's sentence: plain words, or a part (RAIL-189).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bit {
    pub text: String,
    pub part: Option<Part>,
}

/// RAIL-189: what a part of the sentence says, and so the menu it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Who works the tickets (`A fresh session`): RAIL-023's menu.
    Who,
    /// The pace (`2 at a time`, `one at a time`): RAIL-023's menu too.
    Pace,
    /// What its session does with each (RAIL-172): RAIL-031's dialog.
    Does,
    /// The order, its brain's or the oldest first: RAIL-030's brain rows.
    Order,
    /// A rail its tickets come from or go to, by the link between them:
    /// `Moves`, `Copies` and `Remove arrow`.
    Rail { link: String },
    /// A card or a note told when each is done, by the link to it:
    /// `Remove arrow`.
    Told { link: String },
    /// 28 CHECK-105: what makes each done (its commands, its agent checks,
    /// CI): the checks menu (CHECK-101).
    Checks,
}

/// What a link's other end is, for a rail's sentence (RAIL-188).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// A rail, by its name.
    Rail(String),
    /// A Claude card its arrow tells (RAIL-105), by its title.
    Card(String),
    /// A free sticky note its arrow lists each on (RAIL-106), by its text.
    Note(String),
}

/// RAIL-188: names and parts joined as a list: `A`, `A and B`, `A, B and C`.
fn push_list(out: &mut Vec<Bit>, items: Vec<(String, Part)>, word: &str) {
    let n = items.len();
    for (i, (text, part)) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(said(if i + 1 == n {
                format!(" {word} ")
            } else {
                ", ".to_owned()
            }));
        }
        out.push(Bit { text, part: Some(part) });
    }
}

fn said(text: impl Into<String>) -> Bit {
    Bit {
        text: text.into(),
        part: None,
    }
}

fn part(text: impl Into<String>, part: Part) -> Bit {
    Bit {
        text: text.into(),
        part: Some(part),
    }
}

/// RAIL-188: a card's title or a note's first line in quotes, cut to 30
/// units with `…`; a note with no words is `a sticky note`.
fn quoted(text: &str) -> String {
    let line = text.lines().map(trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.is_empty() {
        return "a sticky note".to_owned();
    }
    format!("“{}”", crate::merge::truncate(line, TOLD_MAX))
}

/// RAIL-187, RAIL-188: the sentence a rail explains itself in, written
/// from its settings and its links (`links`, the board's, in any order),
/// in up to four sentences: where its tickets come from, who works them
/// and how, where they go, and the cards and notes told. `end` says what
/// a link's other end is: none for anything else, which the sentence
/// leaves out.
pub fn sentence(rail: &BoardRail, links: &[BoardLink], end: impl Fn(&str) -> Option<End>) -> Vec<Bit> {
    let mut sorted: Vec<&BoardLink> = links.iter().collect();
    sorted.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    let other = |id: Option<&str>| id.filter(|id| *id != rail.id).map(str::to_owned);
    // Each end once, by its oldest link.
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut after: Vec<(String, String, Transfer)> = Vec::new();
    let mut cards: Vec<(String, String)> = Vec::new();
    let mut notes: Vec<(String, String)> = Vec::new();
    for l in &sorted {
        if l.to.node.as_deref() == Some(rail.id.as_str())
            && let Some(from) = other(l.from.node.as_deref())
            && let Some(End::Rail(_)) = end(&from)
            && !sources.iter().any(|(_, n)| *n == from)
        {
            sources.push((l.id.clone(), from));
            continue;
        }
        if l.from.node.as_deref() != Some(rail.id.as_str()) {
            continue;
        }
        let Some(to) = other(l.to.node.as_deref()) else {
            continue;
        };
        let taken = after.iter().any(|(_, t, _)| *t == to) || cards.iter().chain(&notes).any(|(_, t)| *t == to);
        if taken {
            continue;
        }
        match end(&to) {
            Some(End::Rail(_)) => after.push((l.id.clone(), to, l.transfer.unwrap_or(Transfer::Move))),
            Some(End::Card(_)) => cards.push((l.id.clone(), to)),
            Some(End::Note(_)) => notes.push((l.id.clone(), to)),
            None => {}
        }
    }
    let name_of = |id: &str| match end(id) {
        Some(End::Rail(name)) => name,
        Some(End::Card(title)) => quoted(&title),
        Some(End::Note(text)) => quoted(&text),
        None => String::new(),
    };
    let rails = |items: &[(String, String)]| -> Vec<(String, Part)> {
        items
            .iter()
            .map(|(link, id)| (name_of(id), Part::Rail { link: link.clone() }))
            .collect()
    };
    let told = |items: &[(String, String)]| -> Vec<(String, Part)> {
        items
            .iter()
            .map(|(link, id)| (name_of(id), Part::Told { link: link.clone() }))
            .collect()
    };

    let mut out: Vec<Bit> = Vec::new();
    // Where tickets come from.
    if !sources.is_empty() {
        out.push(said("Tickets come from "));
        push_list(&mut out, rails(&sources), "and");
        out.push(said(". "));
    }
    // Who works them, and how.
    let order = match rail.mode {
        RailMode::Simple => "oldest first",
        RailMode::Brain => "as its brain plans them",
    };
    let does = rail
        .does
        .as_deref()
        .map(|d| trim(d).trim_end_matches('.').trim_end())
        .filter(|d| !d.is_empty());
    let does = match (does, rail.job.as_deref().map(trim).filter(|j| !j.is_empty())) {
        (Some(does), _) => does.to_owned(),
        (None, Some(_)) => "works each ticket as its job says".to_owned(),
        (None, None) => "does each ticket as it’s written".to_owned(),
    };
    match rail.processor {
        RailProcessor::Fresh | RailProcessor::Session => {
            let (who, pace) = if rail.processor == RailProcessor::Fresh {
                ("A fresh session", format!("{} at a time", rail.pace))
            } else {
                ("One session", "one at a time".to_owned())
            };
            out.extend([
                part(who, Part::Who),
                said(" "),
                part(does, Part::Does),
                said(", "),
                part(pace, Part::Pace),
                said(", "),
            ]);
        }
        RailProcessor::None => {
            out.extend([
                part("No session", Part::Who),
                said(" works them: each passes straight on, "),
            ]);
        }
    }
    out.extend([part(order, Part::Order), said(".")]);
    // 28 CHECK-105: what makes each done, while its checks run.
    out.extend(checks_sentence(&CheckPlan::of(rail)));
    // Where they go.
    match after.as_slice() {
        [] => out.push(said(" Then they stay here, done.")),
        [(link, to, transfer)] => {
            out.push(said(match transfer {
                Transfer::Move => " Then they move to ",
                Transfer::Copy => " Then a copy goes to ",
            }));
            out.push(part(name_of(to), Part::Rail { link: link.clone() }));
            out.push(said("."));
        }
        several => {
            out.push(said(" Then each goes on to "));
            let items: Vec<(String, String)> = several.iter().map(|(l, t, _)| (l.clone(), t.clone())).collect();
            if rail.processor == RailProcessor::None {
                push_list(&mut out, rails(&items), "and");
                out.push(said("."));
            } else {
                push_list(&mut out, rails(&items), "or");
                out.push(said(", as its session picks."));
            }
        }
    }
    // The cards and notes told.
    if !cards.is_empty() {
        out.push(said(" "));
        let n = cards.len();
        push_list(&mut out, told(&cards), "and");
        out.push(said(if n == 1 {
            " hears when each is done."
        } else {
            " hear when each is done."
        }));
    }
    if !notes.is_empty() {
        out.push(said(" Each is listed on "));
        push_list(&mut out, told(&notes), "and");
        out.push(said("."));
    }
    out
}

/// RAIL-187: the sentence as plain words, as the header's tooltip says it.
pub fn plain(bits: &[Bit]) -> String {
    bits.iter().map(|b| b.text.as_str()).collect()
}

/// 28 CHECK-105: how many commands the sentence names before `and <n>
/// more`.
const SENTENCE_COMMANDS: usize = 4;

/// CHECK-105: the commands' labels as the sentence says them, joined by
/// `, ` and ` and `: each leaves out the words it starts with that the
/// label before it starts with too, as long as a word is left (`cargo
/// fmt, clippy and test`); after four, `and <n> more`.
pub fn command_labels(labels: &[String]) -> String {
    let words: Vec<Vec<&str>> = labels.iter().map(|l| l.split_whitespace().collect()).collect();
    let said: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(i, these)| {
            let shared = i
                .checked_sub(1)
                .map_or(0, |b| these.iter().zip(&words[b]).take_while(|(a, b)| a == b).count());
            these[shared.min(these.len().saturating_sub(1))..].join(" ")
        })
        .collect();
    if said.len() <= SENTENCE_COMMANDS {
        let names: Vec<&str> = said.iter().map(String::as_str).collect();
        return joined(&names, "and");
    }
    format!(
        "{} and {} more",
        said[..SENTENCE_COMMANDS].join(", "),
        said.len() - SENTENCE_COMMANDS
    )
}

/// CHECK-105: the sentence after who works the tickets, while a rail's
/// checks run: ` It’s done once <parts>.`, its parts the commands that run
/// here (`cargo test passes in its worktree`), the agent checks
/// (`Claude’s check passes`) and CI (`CI is green`), each a menu. Nothing
/// while it checks nothing.
fn checks_sentence(plan: &CheckPlan<'_>) -> Vec<Bit> {
    if !plan.runs() {
        return Vec::new();
    }
    let mut parts: Vec<(String, &str)> = Vec::new();
    let commands: Vec<String> = plan.commands.iter().map(|c| c.label()).collect();
    match commands.len() {
        0 => {}
        1 => parts.push((command_labels(&commands), " passes in its worktree")),
        _ => parts.push((command_labels(&commands), " pass in its worktree")),
    }
    match plan.agents.len() {
        0 => {}
        1 => parts.push(("Claude’s check".to_owned(), " passes")),
        n => parts.push((format!("Claude’s {n} checks"), " pass")),
    }
    if plan.ci {
        parts.push(("CI".to_owned(), " is green"));
    }
    let n = parts.len();
    let mut out = vec![said(" It’s done once ")];
    for (i, (words, after)) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push(said(if i + 1 == n { " and " } else { ", " }));
        }
        out.extend([part(words, Part::Checks), said(after)]);
    }
    out.push(said("."));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::{rail, ticket};
    use nodus_domain::{CheckKind, RailCheck, RailChecks, TicketCheck, TicketWorktree};

    fn t41() -> BoardTicket {
        BoardTicket {
            title: "CSV export".into(),
            brief: "Add a CSV export to the orders page.".into(),
            done_when: vec!["the export test passes".into(), "cargo clippy is clean".into()],
            links: vec!["RAIL-061".into(), "src/export.rs".into()],
            ..ticket("0f3a9c2e-7d41-4b8a-9e2f-123456789abc", 41, "code")
        }
    }

    fn code() -> BoardRail {
        BoardRail {
            name: "Code".into(),
            job: Some("Write it with tests.".into()),
            ..rail("code")
        }
    }

    #[test]
    fn rail_061_the_first_prompt_in_a_worktree() {
        let mut t = t41();
        t.worktree = Some(TicketWorktree {
            path: "/r/.claude/worktrees/nodus-12345678".into(),
            branch: "nodus/t-41-csv-export".into(),
            base: "main".into(),
        });
        t.results.summary = Some("Planned it.".into());
        t.passed = vec!["plan".into()];
        let need = BoardTicket {
            title: "Orders API".into(),
            ..ticket("n", 40, "code")
        };
        let prompt = first_prompt(
            &t,
            Some(&code()),
            Some("Plan"),
            &[&need],
            &["Review"],
            Checkout::Worktree { start: "origin/main" },
        );
        assert_eq!(
            prompt,
            "[Nodus] Ticket T-41 on the rail “Code”: CSV export\n\n\
             Add a CSV export to the orders page.\n\n\
             Done when:\n- the export test passes\n- cargo clippy is clean\n\n\
             On this rail: Write it with tests.\n\n\
             Earlier, on “Plan”: Planned it.\n\n\
             It waits for: T-40 Orders API\n\n\
             Related: RAIL-061, src/export.rs\n\n\
             You’re in a worktree of your own, on the branch nodus/t-41-csv-export, which starts from origin/main. Work only on this ticket. When it’s done, commit, push the branch, and open a pull request with gh pr create --base main.\n\n\
             Check each “done when” yourself. Then call finish_ticket with done, a two- or three-sentence summary of what you did and checked, the pull request’s URL, and how each “done when” went. If you can’t finish it, call finish_ticket with done false and say what’s in the way. Ask the user only when you can’t go on without them."
        );
        // With pull requests already, it's told to push to that branch.
        t.results.prs = vec!["https://github.com/a/b/pull/93".into()];
        let prompt = first_prompt(
            &t,
            Some(&code()),
            Some("Plan"),
            &[],
            &[],
            Checkout::Worktree {
                start: "nodus/t-40-orders",
            },
        );
        assert!(prompt.contains("Earlier, on “Plan”: Planned it.\nPull requests: https://github.com/a/b/pull/93\n\n"));
        assert!(prompt.contains("which starts from nodus/t-40-orders."));
        assert!(prompt.contains(
            "--base main. This ticket already has https://github.com/a/b/pull/93: push to that branch rather than opening another."
        ));
    }

    #[test]
    fn rail_061_the_first_prompt_without_a_worktree_leaves_out_empty_sections() {
        let t = BoardTicket {
            done_when: Vec::new(),
            links: Vec::new(),
            ..t41()
        };
        let prompt = first_prompt(&t, Some(&rail("code")), None, &[], &[], Checkout::Folder);
        assert_eq!(
            prompt,
            format!(
                "[Nodus] Ticket T-41 on the rail “code”: CSV export\n\nAdd a CSV export to the orders page.\n\nWork only on this ticket.\n\n{FINISH_RULES}"
            )
        );
        // RAIL-068: a rail's one session takes them in turn.
        let prompt = first_prompt(&t, Some(&rail("code")), None, &[], &[], Checkout::OneSession);
        assert!(prompt.contains(&format!("\n\n{ONE_SESSION}\n\n{FINISH_RULES}")));
        assert!(!prompt.contains("Work only on this ticket."));
    }

    #[test]
    fn ticket_036_a_loose_tickets_first_prompt_names_no_rail() {
        let mut t = BoardTicket {
            rail: String::new(),
            links: Vec::new(),
            ..t41()
        };
        t.worktree = Some(TicketWorktree {
            path: "/r/.claude/worktrees/nodus-12345678".into(),
            branch: "nodus/t-41-csv-export".into(),
            base: "main".into(),
        });
        let prompt = first_prompt(&t, None, None, &[], &[], Checkout::Worktree { start: "origin/main" });
        assert_eq!(
            prompt,
            format!(
                "[Nodus] Ticket T-41: CSV export\n\n\
                 Add a CSV export to the orders page.\n\n\
                 Done when:\n- the export test passes\n- cargo clippy is clean\n\n\
                 You’re in a worktree of your own, on the branch nodus/t-41-csv-export, which starts from origin/main. Work only on this ticket. When it’s done, commit, push the branch, and open a pull request with gh pr create --base main.\n\n\
                 {FINISH_RULES}"
            )
        );
        t.worktree = None;
        assert!(
            first_prompt(&t, None, None, &[], &[], Checkout::Folder)
                .ends_with(&format!("\n\nWork only on this ticket.\n\n{FINISH_RULES}"))
        );
    }

    #[test]
    fn rail_148_a_rail_with_two_rails_after_it_says_how_to_pick() {
        let t = t41();
        // One rail after it, or none: nothing to pick, so nothing said.
        for after in [&[][..], &["Review"][..]] {
            let prompt = first_prompt(&t, Some(&rail("code")), None, &[], after, Checkout::Folder);
            assert!(prompt.ends_with(FINISH_RULES), "{after:?}");
        }
        let prompt = first_prompt(
            &t,
            Some(&rail("router")),
            None,
            &[],
            &["Fixer", "Building"],
            Checkout::Folder,
        );
        assert!(prompt.ends_with(&format!(
            "{FINISH_RULES}\n\nThis rail sends finished tickets on to Fixer and Building. Pick where this one goes with finish_ticket’s send_to: the names of the rails it should go to, or [] to keep it done here. Leave it out and it goes to all of them."
        )));
        assert!(
            routing(&["Fixer", "Building", "Docs"])
                .unwrap()
                .contains("on to Fixer, Building and Docs.")
        );
        assert_eq!(joined(&["Code", "Review"], "or"), "Code or Review");
    }

    #[test]
    fn rail_061_names_the_rail_it_was_last_done_on() {
        let mut t = t41();
        assert_eq!(earlier_rail(&t), None);
        t.passed = vec!["plan".into()];
        assert_eq!(earlier_rail(&t), Some("plan"));
        t.passed = vec!["plan".into(), "code".into()];
        assert_eq!(earlier_rail(&t), Some("plan"), "done here already, the one before");
        let copy = BoardTicket {
            copied_from: Some("o".into()),
            source: nodus_domain::TicketSource::from(nodus_domain::TicketSourceKind::Rail, "plan", "Plan"),
            ..t41()
        };
        assert_eq!(earlier_rail(&copy), Some("plan"));
    }

    #[test]
    fn rail_137_a_dropped_sessions_step() {
        assert_eq!(
            step_prompt(&t41(), &code(), " Finish the parser "),
            "[Nodus] Ticket T-41 on the rail “Code”: CSV export\n\nFinish the parser\n\nWhen it’s done, end your turn with a short summary of what you did and checked."
        );
    }

    #[test]
    fn rail_081_rail_084_retries() {
        let mut t = t41();
        assert_eq!(
            retry_prompt(&t, &TryFailure::NoReport, false, None),
            "[Nodus] T-41 isn’t finished: you ended your turn without calling finish_ticket. Have one more go: fix what failed, check each “done when” again, then call finish_ticket."
        );
        assert!(
            retry_prompt(
                &t,
                &TryFailure::DoneWhen(vec!["a".into()]),
                false,
                Some("Mock the clock.")
            )
            .ends_with("then call finish_ticket.\n\nThe rail’s brain says: Mock the clock.")
        );
        assert_eq!(
            user_retry_prompt(&t, None, false),
            "[Nodus] The user asked you to try T-41 again. Check each “done when” again, then call finish_ticket."
        );
        t.reason = Some("Not done: the tests fail.".into());
        assert_eq!(
            user_retry_prompt(&t, Some("Use the fixture."), false),
            "[Nodus] The user asked you to try T-41 again. Last time: Not done: the tests fail. Check each “done when” again, then call finish_ticket.\n\nThe user says: Use the fixture."
        );
    }

    #[test]
    fn rail_068_a_tickets_prompts_say_which_ticket() {
        let mut t = t41();
        let first = first_prompt(&t, Some(&code()), None, &[], &[], Checkout::OneSession);
        assert_eq!(prompt_ticket(&first), Some(41));
        assert_eq!(prompt_ticket(&step_prompt(&t, &code(), "Go on")), Some(41));
        assert_eq!(
            prompt_ticket(&retry_prompt(&t, &TryFailure::NoReport, true, Some("Run it."))),
            Some(41)
        );
        t.reason = Some("Not done: the tests fail.".into());
        assert_eq!(prompt_ticket(&user_retry_prompt(&t, Some("Use it."), true)), Some(41));
        // A ticket's title naming another, as the rail's name may.
        t.title = "Fix T-12's footer".into();
        let rail = BoardRail {
            name: "T-9".into(),
            ..code()
        };
        assert_eq!(
            prompt_ticket(&first_prompt(&t, Some(&rail), None, &[], &[], Checkout::OneSession)),
            Some(41)
        );
        // Anything else isn't a ticket's.
        assert_eq!(prompt_ticket("go"), None);
        assert_eq!(prompt_ticket(&rail_message(&code(), &t)), None);
        assert_eq!(
            prompt_ticket("[Nodus] Rail report\n- 10:46 · T-8 · “New menu” arrived"),
            None
        );
        assert_eq!(prompt_ticket("[Nodus] Ticket T-x on the rail “Code”: a"), None);
    }

    #[test]
    fn rail_105_a_message_to_a_linked_card() {
        let mut t = t41();
        assert_eq!(
            rail_message(&code(), &t),
            "[Nodus] From the rail “Code”: T-41 CSV export is done."
        );
        t.results.summary = Some("Built it; tests pass.".into());
        t.results.prs = vec![
            "https://github.com/a/b/pull/93".into(),
            "https://github.com/a/b/pull/94".into(),
        ];
        assert_eq!(
            rail_message(&code(), &t),
            "[Nodus] From the rail “Code”: T-41 CSV export is done.\n\nBuilt it; tests pass.\nPull requests: https://github.com/a/b/pull/93, https://github.com/a/b/pull/94"
        );
    }

    #[test]
    fn rail_080_why_a_try_failed() {
        let report = |done: bool, checks: &[(&str, bool)]| TicketReport {
            at: 1.0,
            done,
            summary: "The parser is half done.".into(),
            checks: checks
                .iter()
                .map(|(c, p)| TicketCheck {
                    check: (*c).into(),
                    passed: *p,
                })
                .collect(),
            prs: Vec::new(),
            send_to: None,
        };
        assert_eq!(verdict(Some(&report(true, &[("a", true)]))), Ok(()));
        assert_eq!(verdict(None), Err(TryFailure::NoReport));
        let not_done = verdict(Some(&report(false, &[]))).unwrap_err();
        assert_eq!(
            not_done.for_claude(),
            "you said it isn’t done: The parser is half done."
        );
        assert_eq!(not_done.for_user(), "Not done: The parser is half done.");
        let failed = verdict(Some(&report(true, &[("a", false), ("b", true), ("c", false)]))).unwrap_err();
        assert_eq!(failed.for_claude(), "you said these “done when” lines failed: a; c");
        assert_eq!(failed.for_user(), "Done when not met: a; c");
        let error = TryFailure::Error("Overloaded".into());
        assert_eq!(error.for_claude(), "your turn ended on an error: Overloaded");
        assert_eq!(error.for_user(), "Its turn ended on an error: Overloaded");
        assert_eq!(
            (TryFailure::Stopped.for_claude(), TryFailure::Stopped.for_user()),
            ("your session stopped".to_owned(), "Its session stopped".to_owned())
        );
        assert_eq!(TryFailure::NotDone("x".repeat(400)).for_user().chars().count(), 300);
    }

    #[test]
    fn rail_134_reads_a_failed_try_back_from_its_reason() {
        for failure in [
            TryFailure::NoReport,
            TryFailure::NotDone("The parser is half done.".into()),
            TryFailure::DoneWhen(vec!["a".into(), "c".into()]),
            TryFailure::RailChecks(vec!["cargo clippy".into(), "CI on #93".into()]),
            TryFailure::Error("Overloaded".into()),
            TryFailure::Stopped,
        ] {
            assert_eq!(TryFailure::from_reason(&failure.for_user()), Some(failure));
        }
        assert_eq!(TryFailure::from_reason("Its session is waiting for you"), None);
        assert_eq!(TryFailure::from_reason("Credit balance is too low"), None);
        assert_eq!(TryFailure::from_reason("Couldn’t start its session: no claude"), None);
        // CHECK-021: checks that couldn't run aren't a failed try.
        assert_eq!(TryFailure::from_reason("Checks couldn’t run: cargo test"), None);
        // CHECK-030: a reason from before Checks reads as the rail's checks.
        let old = TryFailure::from_reason("Checks failed: the export test passes; lint").unwrap();
        assert_eq!(old, TryFailure::RailChecks(vec!["the export test passes; lint".into()]));
        assert_eq!(
            old.for_claude(),
            "the rail’s checks failed: the export test passes; lint"
        );
    }

    fn checks_rail() -> BoardRail {
        let mut fmt = RailCheck::new("0000000a", CheckKind::Command, "cargo fmt --all --check");
        fmt.name = Some("cargo fmt".into());
        let mut e2e = RailCheck::new("0000000b", CheckKind::Command, "npm run e2e");
        e2e.ci_only = true;
        BoardRail {
            checks: Some(RailChecks {
                list: vec![
                    fmt,
                    RailCheck::new("0000000c", CheckKind::Command, "cargo test"),
                    e2e,
                    RailCheck::new("0000000d", CheckKind::Agent, "Its Done when"),
                ],
                before: Some("docker compose up -d postgres".into()),
                ..RailChecks::default()
            }),
            ..code()
        }
    }

    #[test]
    fn check_032_the_first_prompt_lists_the_rails_checks() {
        let t = BoardTicket {
            links: Vec::new(),
            ..t41()
        };
        let prompt = first_prompt(&t, Some(&checks_rail()), None, &[], &[], Checkout::Folder);
        assert!(
            prompt.contains(
                "On this rail: Write it with tests.\n\n\
                 Before it’s done, Nodus runs this rail’s checks itself:\n\
                 - First, to set up: docker compose up -d postgres\n\
                 - cargo fmt --all --check\n\
                 - cargo test\n\
                 - A fresh Claude checks: Its Done when\n\
                 Run the commands yourself and fix what fails before you call finish_ticket.\n\n\
                 Work only on this ticket."
            ),
            "{prompt}"
        );
        // CHECK-049: on a rail that waits for CI, what only CI runs is
        // listed, and CI.
        let mut waits = checks_rail();
        waits.checks.as_mut().unwrap().ci = true;
        let prompt = first_prompt(&t, Some(&waits), None, &[], &[], Checkout::Folder);
        assert!(
            prompt.contains(
                "- cargo test\n\
                 - npm run e2e (CI runs this one; don’t run it here)\n\
                 - A fresh Claude checks: Its Done when\n\
                 - CI on your pull request passes, so push every commit.\n\
                 Run the commands yourself"
            ),
            "{prompt}"
        );
        // With no command that runs here.
        let rail = checks_rail();
        let list = &rail.checks.as_ref().unwrap().list;
        let plan = CheckPlan {
            before: None,
            commands: Vec::new(),
            ci_only: vec![&list[2]],
            agents: vec![&list[3]],
            ci: true,
            waits: false,
        };
        assert_eq!(
            checks_section(&plan).unwrap(),
            "Before it’s done, Nodus runs this rail’s checks itself:\n\
             - npm run e2e (CI runs this one; don’t run it here)\n\
             - A fresh Claude checks: Its Done when\n\
             - CI on your pull request passes, so push every commit.\n\
             Make sure of these before you call finish_ticket."
        );
        // A rail that checks nothing says nothing.
        assert!(!first_prompt(&t, Some(&code()), None, &[], &[], Checkout::Folder).contains("Nodus runs"));
        assert_eq!(checks_section(&CheckPlan::default()), None);
    }

    /// T-41 after a run on "code" where cargo fmt passed, cargo clippy
    /// failed, cargo test was stopped at its limit and an agent check said
    /// no.
    fn failed_run() -> BoardTicket {
        let step = |id: &str, kind: CheckStepKind, text: &str, state: CheckState| CheckStep {
            state,
            ..CheckStep::pending(id, kind, text, text)
        };
        let mut clippy = step(
            "b",
            CheckStepKind::Command,
            "cargo clippy -- -D warnings",
            CheckState::Failed,
        );
        clippy.label = "cargo clippy".into();
        clippy.exit = Some(101);
        clippy.ms = Some(72_400.0);
        clippy.tail = Some("error: unused import: `std::fmt`\n --> src/lib.rs:1:5".into());
        let mut test = step("c", CheckStepKind::Command, "cargo test", CheckState::Failed);
        test.ms = Some(1_200_000.0);
        test.tail = Some("test export ... ```".into());
        let mut quiet = step("d", CheckStepKind::Command, "make lint", CheckState::Failed);
        quiet.exit = Some(2);
        quiet.ms = Some(400.0);
        let mut agent = step("e", CheckStepKind::Agent, "Its Done when", CheckState::Failed);
        agent.reason = Some("The export test isn’t there.".into());
        BoardTicket {
            reason: Some("Checks failed: cargo clippy, cargo test, make lint, Its Done when".into()),
            check_run: Some(CheckRun {
                rail: "code".into(),
                commit: Some("c1".into()),
                at: 1.0,
                before: None,
                steps: vec![
                    step("a", CheckStepKind::Command, "cargo fmt", CheckState::Passed),
                    clippy,
                    test,
                    quiet,
                    agent,
                ],
                ci: None,
                end: Some(CheckEnd::Failed),
                ended_at: Some(2.0),
                fixing: false,
                waits_for_you: false,
            }),
            ..t41()
        }
    }

    const BLOCKS: &str = "`cargo clippy -- -D warnings` failed with exit code 101 after 1m 12s. Its last lines:\n\
         ```\nerror: unused import: `std::fmt`\n --> src/lib.rs:1:5\n```\n\n\
         `cargo test` was stopped after 20 minutes. Its last lines:\n\
         ````\ntest export ... ```\n````\n\n\
         `make lint` failed with exit code 2 after 0s. It printed nothing.\n\n\
         A fresh Claude checked “Its Done when” and says: The export test isn’t there.";

    #[test]
    fn check_024_a_failed_runs_second_try_says_what_failed() {
        let t = failed_run();
        let failure = TryFailure::RailChecks(vec!["cargo clippy".into(), "cargo test".into()]);
        assert_eq!(
            retry_prompt(&t, &failure, true, None),
            format!(
                "[Nodus] T-41 isn’t finished: the rail’s checks failed: cargo clippy, cargo test. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n{BLOCKS}"
            )
        );
        // The brain's retry adds its note last (RAIL-134).
        assert!(
            retry_prompt(&t, &failure, true, Some("Run clippy first."))
                .ends_with("says: The export test isn’t there.\n\nThe rail’s brain says: Run clippy first.")
        );
        // A run on another rail, or none, gives the reason alone.
        let moved = BoardTicket {
            rail: "review".into(),
            ..t.clone()
        };
        assert!(retry_prompt(&moved, &failure, true, None).ends_with("then call finish_ticket."));
        // The user's Retry after the checks failed runs them first, with the
        // same blocks, then the user's note.
        assert_eq!(
            user_retry_prompt(&t, Some("Use the fixture."), true),
            format!(
                "[Nodus] The user asked you to try T-41 again. Last time: Checks failed: cargo clippy, cargo test, make lint, Its Done when. Run the rail’s checks, check each “done when” again, then call finish_ticket.\n\n{BLOCKS}\n\nThe user says: Use the fixture."
            )
        );
    }

    #[test]
    fn check_040_check_041_check_047_ci_that_failed_in_the_second_try() {
        use nodus_domain::{CiJob, CiPr, CiWait};
        let job = |name: &str, state: CheckState, url: Option<&str>, tail: Option<&str>| CiJob {
            name: name.into(),
            state,
            ms: None,
            url: url.map(str::to_owned),
            run: None,
            job: None,
            reran: false,
            tail: tail.map(str::to_owned),
        };
        let pr = |number: u32, commit: &str, jobs: Vec<CiJob>| CiPr {
            url: format!("https://github.com/o/r/pull/{number}"),
            number,
            commit: Some(commit.into()),
            jobs,
        };
        let mut t = failed_run();
        let run = t.check_run.as_mut().unwrap();
        run.commit = Some("abc1234def".into());
        run.steps.truncate(2);
        run.ci = Some(CiWait {
            state: CiState::Failed,
            prs: vec![
                pr(
                    93,
                    "abc1234def",
                    vec![
                        job("build", CheckState::Passed, None, None),
                        job(
                            "test",
                            CheckState::Failed,
                            Some("https://github.com/o/r/actions/runs/1/job/2"),
                            Some("test export ... FAILED"),
                        ),
                        job("ci/lint", CheckState::Failed, None, None),
                    ],
                ),
                pr(94, "0ld0000aaa", vec![job("x", CheckState::Failed, None, Some("old"))]),
            ],
            ..CiWait::pending(1.0)
        });
        assert_eq!(checks::failed_labels(run), ["cargo clippy", "CI on #93", "CI on #94"]);
        let failure = TryFailure::RailChecks(checks::failed_labels(run));
        let prompt = retry_prompt(&t, &failure, true, None);
        assert!(
            prompt.ends_with(
                "Its last lines:\n```\nerror: unused import: `std::fmt`\n --> src/lib.rs:1:5\n```\n\n\
                 CI on #93 failed: test (https://github.com/o/r/actions/runs/1/job/2). Its last lines:\n\
                 ```\ntest export ... FAILED\n```\n\n\
                 CI on #93 failed: ci/lint.\n\n\
                 CI on #94 ran on 0ld0000, but your branch is at abc1234. Push it."
            ),
            "{prompt}"
        );
        // With no pull request, its label is CI, and it's told to open one.
        let run = t.check_run.as_mut().unwrap();
        run.steps.clear();
        run.ci.as_mut().unwrap().prs.clear();
        assert_eq!(checks::failed_labels(run), ["CI"]);
        assert!(
            retry_prompt(&t, &TryFailure::RailChecks(vec!["CI".into()]), true, None).ends_with(
                "the rail’s checks failed: CI. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
                 There’s no pull request for CI to run on. Open one with gh pr create."
            )
        );
    }

    #[test]
    fn check_033_other_retries_on_a_checked_rail_run_its_checks() {
        let t = t41();
        assert_eq!(
            retry_prompt(&t, &TryFailure::NoReport, true, None),
            "[Nodus] T-41 isn’t finished: you ended your turn without calling finish_ticket. Have one more go: fix what failed, check each “done when” again and run the rail’s checks, then call finish_ticket."
        );
        assert_eq!(
            user_retry_prompt(&t, None, true),
            "[Nodus] The user asked you to try T-41 again. Check each “done when” again and run the rail’s checks, then call finish_ticket."
        );
        // After another failure, a run that failed before isn't told again.
        let mut later = failed_run();
        later.reason = Some("Ended its turn without saying it’s done".into());
        assert!(user_retry_prompt(&later, None, true).ends_with("and run the rail’s checks, then call finish_ticket."));
    }

    #[test]
    fn check_024_times_read_short() {
        for (ms, said) in [
            (0.0, "0s"),
            (45_000.0, "45s"),
            (72_400.0, "1m 12s"),
            (599_000.0, "9m 59s"),
            (720_000.0, "12m"),
            (3_900_000.0, "1h 5m"),
        ] {
            assert_eq!(took(ms), said, "{ms}");
        }
    }

    #[test]
    fn rail_060_rail_071_names_a_tickets_session_and_branch() {
        let t = t41();
        assert_eq!(session_name(&t), "T-41 CSV export");
        let long = BoardTicket {
            title: "a".repeat(100),
            ..t41()
        };
        assert_eq!(session_name(&long).len(), 60);
        assert_eq!(ticket_branch(&t, false), "nodus/t-41-csv-export");
        assert_eq!(ticket_branch(&t, true), "nodus/t-41-csv-export-0f3a");
        assert_eq!(ticket_branch(&long, false), format!("nodus/t-41-{}", "a".repeat(40)));
        let bare = BoardTicket {
            title: "✨".into(),
            ..t41()
        };
        assert_eq!(ticket_branch(&bare, false), "nodus/t-41");
    }

    // ---- the sentence (RAIL-187…RAIL-189) ----

    fn link(id: &str, from: &str, to: &str, at: f64, transfer: Option<Transfer>) -> BoardLink {
        BoardLink {
            id: id.into(),
            from: nodus_domain::LinkEnd::on(from),
            to: nodus_domain::LinkEnd::on(to),
            color: nodus_domain::InkColor::Graphite,
            label: String::new(),
            by: None,
            transfer,
            created_at: at,
            style: Default::default(),
            extra: serde_json::Map::new(),
        }
    }

    /// What each id on the test board is: rails, `card…` a Claude card,
    /// `note…` a note; anything else (a shape) isn't one of them.
    fn ends(id: &str) -> Option<End> {
        match id {
            "building" => Some(End::Rail("Building".into())),
            "fixer" => Some(End::Rail("Fixer".into())),
            "review" => Some(End::Rail("Review".into())),
            "release" => Some(End::Rail("Release".into())),
            "docs" => Some(End::Rail("Docs".into())),
            "card" => Some(End::Card("Release notes".into())),
            "card2" => Some(End::Card("A very long title for a session card".into())),
            "note" => Some(End::Note("\n  Shipped \nthis week".into())),
            "empty-note" => Some(End::Note("  ".into())),
            _ => None,
        }
    }

    fn said_for(rail: &BoardRail, links: &[BoardLink]) -> String {
        plain(&sentence(rail, links, ends))
    }

    fn reviews() -> BoardRail {
        BoardRail {
            pace: 1,
            job: Some("Review the PR.".into()),
            does: Some("reviews each PR, fixes what it finds and approves it".into()),
            ..rail("review")
        }
    }

    #[test]
    fn rail_188_the_specs_example() {
        let links = [
            link("in", "building", "review", 1.0, Some(Transfer::Move)),
            link("out", "review", "release", 2.0, Some(Transfer::Move)),
        ];
        assert_eq!(
            said_for(&reviews(), &links),
            "Tickets come from Building. A fresh session reviews each PR, fixes what it finds and approves it, 1 at a time, oldest first. Then they move to Release."
        );
    }

    #[test]
    fn rail_188_who_works_them_on_each_processor() {
        let fresh = BoardRail { pace: 3, ..reviews() };
        assert_eq!(
            said_for(&fresh, &[]),
            "A fresh session reviews each PR, fixes what it finds and approves it, 3 at a time, oldest first. Then they stay here, done."
        );
        let one = BoardRail {
            processor: RailProcessor::Session,
            ..fresh.clone()
        };
        assert_eq!(
            said_for(&one, &[]),
            "One session reviews each PR, fixes what it finds and approves it, one at a time, oldest first. Then they stay here, done."
        );
        let none = BoardRail {
            processor: RailProcessor::None,
            ..fresh
        };
        assert_eq!(
            said_for(&none, &[]),
            "No session works them: each passes straight on, oldest first. Then they stay here, done."
        );
    }

    #[test]
    fn rail_188_pace_one_and_more() {
        for (pace, words) in [(1, "1 at a time"), (2, "2 at a time"), (8, "8 at a time")] {
            let r = BoardRail { pace, ..reviews() };
            assert!(
                said_for(&r, &[]).contains(&format!("approves it, {words}, oldest first.")),
                "{pace}"
            );
        }
        // One session takes them one at a time, whatever the pace.
        let one = BoardRail {
            processor: RailProcessor::Session,
            pace: 4,
            ..reviews()
        };
        assert!(said_for(&one, &[]).contains(", one at a time, "));
    }

    #[test]
    fn rail_188_with_and_without_a_brain() {
        let brain = BoardRail {
            mode: RailMode::Brain,
            ..reviews()
        };
        assert!(said_for(&brain, &[]).contains("1 at a time, as its brain plans them. Then"));
        assert!(said_for(&reviews(), &[]).contains("1 at a time, oldest first. Then"));
        let none = BoardRail {
            processor: RailProcessor::None,
            mode: RailMode::Brain,
            ..reviews()
        };
        assert!(
            said_for(&none, &[])
                .starts_with("No session works them: each passes straight on, as its brain plans them.")
        );
    }

    #[test]
    fn rail_188_what_it_does_with_a_does_a_job_or_neither() {
        // A full stop at the end of `does` isn't said twice.
        let dotted = BoardRail {
            does: Some(" approves it. ".into()),
            ..reviews()
        };
        assert!(said_for(&dotted, &[]).starts_with("A fresh session approves it, 1 at a time"));
        let job = BoardRail {
            does: None,
            ..reviews()
        };
        assert!(said_for(&job, &[]).starts_with("A fresh session works each ticket as its job says, 1 at a time"));
        let neither = BoardRail {
            does: None,
            job: None,
            ..reviews()
        };
        assert!(said_for(&neither, &[]).starts_with("A fresh session does each ticket as it’s written, 1 at a time"));
    }

    #[test]
    fn rail_188_no_arrows_one_arrow_several_arrows() {
        let r = reviews();
        assert!(said_for(&r, &[]).ends_with(" Then they stay here, done."));
        // One: it moves, or a copy goes.
        let moves = [link("a", "review", "release", 1.0, None)];
        assert!(said_for(&r, &moves).ends_with(" Then they move to Release."));
        let copies = [link("a", "review", "release", 1.0, Some(Transfer::Copy))];
        assert!(said_for(&r, &copies).ends_with(" Then a copy goes to Release."));
        // Several, oldest first: its session picks; a rail with none sends
        // each to them all.
        let several = [
            link("b", "review", "building", 2.0, None),
            link("a", "review", "fixer", 1.0, None),
            link("c", "review", "docs", 3.0, Some(Transfer::Copy)),
        ];
        assert!(
            said_for(&r, &several[..2]).ends_with(" Then each goes on to Fixer or Building, as its session picks.")
        );
        assert!(
            said_for(&r, &several).ends_with(" Then each goes on to Fixer, Building or Docs, as its session picks.")
        );
        let none = BoardRail {
            processor: RailProcessor::None,
            ..reviews()
        };
        assert!(said_for(&none, &several[..2]).ends_with(" Then each goes on to Fixer and Building."));
        // A second arrow to the same rail, or one to a shape, isn't said.
        let doubled = [
            link("a", "review", "release", 1.0, None),
            link("b", "review", "release", 2.0, Some(Transfer::Copy)),
            link("c", "review", "shape", 3.0, None),
        ];
        assert!(said_for(&r, &doubled).ends_with(" Then they move to Release."));
    }

    #[test]
    fn rail_188_where_tickets_come_from() {
        let r = reviews();
        let one = [link("a", "building", "review", 1.0, None)];
        assert!(said_for(&r, &one).starts_with("Tickets come from Building. A fresh session"));
        let three = [
            link("c", "docs", "review", 3.0, None),
            link("a", "building", "review", 1.0, None),
            link("b", "fixer", "review", 2.0, None),
            // A card's, and the same rail's again: left out.
            link("d", "card", "review", 4.0, None),
            link("e", "building", "review", 5.0, None),
        ];
        assert!(said_for(&r, &three[..2]).starts_with("Tickets come from Building and Docs. "));
        assert!(said_for(&r, &three).starts_with("Tickets come from Building, Fixer and Docs. A fresh session"));
    }

    #[test]
    fn rail_188_cards_and_notes_its_arrows_tell() {
        let r = reviews();
        let card = [link("a", "review", "card", 1.0, None)];
        assert!(said_for(&r, &card).ends_with("Then they stay here, done. “Release notes” hears when each is done."));
        let both = [
            link("a", "review", "card", 1.0, None),
            link("b", "review", "card2", 2.0, None),
            link("c", "review", "note", 3.0, None),
            link("d", "review", "release", 4.0, None),
        ];
        assert!(said_for(&r, &both).ends_with(
            "Then they move to Release. “Release notes” and “A very long title for a sessi…” hear when each is done. Each is listed on “Shipped”."
        ));
        let empty = [link("a", "review", "empty-note", 1.0, None)];
        assert!(said_for(&r, &empty).ends_with(" Each is listed on a sticky note."));
    }

    #[test]
    fn rail_189_each_part_says_its_menu() {
        let links = [
            link("in", "building", "review", 1.0, None),
            link("out", "review", "release", 2.0, None),
            link("tell", "review", "card", 3.0, None),
        ];
        let parts: Vec<(String, Part)> = sentence(&reviews(), &links, ends)
            .into_iter()
            .filter_map(|b| b.part.map(|p| (b.text, p)))
            .collect();
        let rail_link = |id: &str| Part::Rail { link: id.into() };
        assert_eq!(
            parts,
            vec![
                ("Building".into(), rail_link("in")),
                ("A fresh session".into(), Part::Who),
                (
                    "reviews each PR, fixes what it finds and approves it".into(),
                    Part::Does
                ),
                ("1 at a time".into(), Part::Pace),
                ("oldest first".into(), Part::Order),
                ("Release".into(), rail_link("out")),
                ("“Release notes”".into(), Part::Told { link: "tell".into() }),
            ]
        );
        // A rail with no session has no job or pace to say.
        let none = BoardRail {
            processor: RailProcessor::None,
            ..reviews()
        };
        let kinds: Vec<Part> = sentence(&none, &[], ends).into_iter().filter_map(|b| b.part).collect();
        assert_eq!(kinds, vec![Part::Who, Part::Order]);
    }

    // ---- the checks in the sentence (28 CHECK-105) ----

    fn builds(list: Vec<RailCheck>, ci: bool) -> BoardRail {
        BoardRail {
            pace: 1,
            does: Some("builds each ticket".into()),
            checks: Some(RailChecks {
                list,
                ci,
                ..RailChecks::default()
            }),
            ..rail("building")
        }
    }

    fn command(id: &str, text: &str) -> RailCheck {
        RailCheck::new(id, CheckKind::Command, text)
    }

    #[test]
    fn check_105_the_specs_example() {
        let rail = builds(
            vec![
                command("00000001", "cargo fmt --all --check"),
                command("00000002", "cargo clippy --workspace --all-targets -- -D warnings"),
                command("00000003", "cargo test --workspace"),
            ],
            true,
        );
        let links = [link("out", "building", "release", 1.0, None)];
        assert_eq!(
            said_for(&rail, &links),
            "A fresh session builds each ticket, 1 at a time, oldest first. It’s done once cargo fmt, clippy and test pass in its worktree and CI is green. Then they move to Release."
        );
        // Each of the sentence's checks parts opens the checks menu.
        let parts: Vec<(String, Part)> = sentence(&rail, &links, ends)
            .into_iter()
            .filter_map(|b| b.part.map(|p| (b.text, p)))
            .filter(|(_, p)| *p == Part::Checks)
            .collect();
        assert_eq!(
            parts,
            vec![
                ("cargo fmt, clippy and test".into(), Part::Checks),
                ("CI".into(), Part::Checks)
            ]
        );
    }

    #[test]
    fn check_105_one_of_each_and_what_doesnt_run() {
        let mut agent = RailCheck::new("00000002", CheckKind::Agent, "The PR shows it in light and dark");
        let mut list = vec![command("00000001", "npm test"), agent.clone()];
        assert!(
            said_for(&builds(list.clone(), false), &[]).contains(
                "oldest first. It’s done once npm test passes in its worktree and Claude’s check passes. Then"
            )
        );
        agent.id = "00000003".into();
        agent.text = "The changelog says what changed".into();
        list.push(agent);
        assert!(
            said_for(&builds(list.clone(), true), &[])
                .contains("It’s done once npm test passes in its worktree, Claude’s 2 checks pass and CI is green.")
        );
        // Lines ticked off, and what only CI runs, aren't said.
        list[0].off = true;
        list[1].off = true;
        let mut e2e = command("00000004", "npm run e2e");
        e2e.ci_only = true;
        list.push(e2e);
        assert!(said_for(&builds(list.clone(), false), &[]).contains("It’s done once Claude’s check passes."));
        // A rail that checks nothing, or has no session, says nothing of them.
        list[2].off = true;
        assert!(!said_for(&builds(list.clone(), false), &[]).contains("done once"));
        let none = BoardRail {
            processor: RailProcessor::None,
            ..builds(vec![command("00000001", "npm test")], true)
        };
        assert!(!said_for(&none, &[]).contains("done once"));
        assert!(said_for(&builds(Vec::new(), true), &[]).contains("first. It’s done once CI is green. Then"));
    }

    #[test]
    fn check_105_labels_leave_out_what_the_one_before_starts_with() {
        let labels = |l: &[&str]| command_labels(&l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            labels(&["cargo fmt", "cargo clippy", "cargo test"]),
            "cargo fmt, clippy and test"
        );
        assert_eq!(labels(&["npm run lint", "npm run test"]), "npm run lint and test");
        assert_eq!(labels(&["npm run lint", "npm test"]), "npm run lint and test");
        // A word is always left.
        assert_eq!(labels(&["cargo test", "cargo test"]), "cargo test and test");
        assert_eq!(labels(&["make", "make"]), "make and make");
        assert_eq!(labels(&["pytest"]), "pytest");
        // After four, `and <n> more`.
        assert_eq!(
            labels(&["a x", "a y", "b z", "c", "d", "e"]),
            "a x, y, b z, c and 2 more"
        );
    }
}
