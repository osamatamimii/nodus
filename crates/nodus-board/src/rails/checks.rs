//! A rail's checks, the board's side (spec 28, parts A to C): which of a
//! rail's checks run on its tickets (CHECK-004), a rail's checks as
//! `rails:change` keeps them (CHECK-001, CHECK-002, CHECK-007), and a
//! ticket's run of them: begun when its session reports it done
//! (CHECK-010), the steps it skips or reuses (CHECK-016), each step and the
//! wait for CI as they change (CHECK-015, CHECK-042), and its end: done, a
//! failed try, or the user's when a check couldn't run or CI took too long
//! (CHECK-020…CHECK-023, CHECK-046). `Check again` runs them anew
//! (CHECK-025). The core runs the commands and the agent checks and asks
//! GitHub about CI (`nodus-core` `rails/checks.rs`, `rails/agents.rs`,
//! `rails/ci.rs`).
//!
//! Part D: Claude's checks for a rail, merged with what the user changed
//! while Claude worked and applied as one step of the board's history
//! (CHECK-087), and a run's commands after Claude fixed the rail's Before
//! line (CHECK-088).

use nodus_domain::js::{slice_utf16, trim, utf16_len};
use nodus_domain::{
    BoardNode, BoardRail, BoardTicket, CheckEnd, CheckKind, CheckPass, CheckRun, CheckState, CheckStep, CheckStepKind,
    CiPr, CiState, CiWait, PassKind, RailCheck, RailChecks, RailProcessor, TicketStatus,
};
use nodus_store::BoardState;
use serde::{Deserialize, Serialize};

use super::setup::{names_into, names_out_of, rail_line};
use super::text::{CHECKS_COULDNT_RUN, CHECKS_FAILED, TryFailure};
use super::{RAIL_GONE, TICKET_GONE, finish_on, release_session};
use crate::board::Board;
use crate::drawing::Change;
use crate::{BoardError, Effects};

/// CHECK-007: a rail's checks past CHECK-001's 20.
pub const AT_MOST_20: &str = "A rail holds at most 20 checks";
/// CHECK-025: `Check again` on a ticket it isn't for.
pub const NOT_AFTER_CHECKS: &str = "Only a ticket that needs you after its checks can be checked again";
/// CHECK-016: why a step was skipped.
pub const NO_COMMITS: &str = "no commits on this rail";
/// CHECK-021: why a run couldn't run when its Before line failed.
pub const BEFORE_FAILED: &str = "the Before line failed";
/// CHECK-015: a command's output kept, at most: lines, units a line, and
/// units in all.
pub const TAIL_LINES: usize = 40;
const TAIL_LINE_MAX: usize = 300;
const TAIL_MAX: usize = 8000;
/// CHECK-040: why CI was skipped for a ticket with no pull request.
pub const NO_PR_NO_CHANGES: &str = "no pull request and no changes";
/// CHECK-040: what a session hears when it has changes and no pull request.
pub const NO_PR: &str = "There’s no pull request for CI to run on. Open one with gh pr create.";
/// CHECK-048: the start of why CI couldn't run.
pub const CI_UNREADABLE: &str = "CI couldn’t be read: ";
/// CHECK-087: a second run about a rail's checks while one goes.
pub const BEING_CHANGED: &str = "Its checks are being changed already";
/// CHECK-087: `Add a check…` or `Change them…` with no words.
pub const SAY_WHAT: &str = "Say what to check";
/// CHECK-085: `Add a check…` with a check the rail has.
pub const HAS_IT: &str = "It has that check already";
/// CHECK-142: a checking ticket's state while its rail's checks wait.
pub const WAITS_FOR_YOU: &str = "waiting for you to allow the checks";

/// CHECK-084: what `Add checks` says when Claude found none.
pub fn none_found(name: &str) -> String {
    format!("Claude found no checks for “{name}”")
}

/// A commit as people read it: its first 7 digits.
pub fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// CHECK-044: the note on CI that passed with no jobs on its commit.
pub fn no_ci_ran(commit: &str) -> String {
    format!("no CI ran on {}", short_commit(commit))
}

/// CHECK-041: a pull request whose head is a commit other than the one its
/// ticket's checks ran on.
pub fn ran_elsewhere(pr: &CiPr, commit: Option<&str>) -> bool {
    matches!((pr.commit.as_deref(), commit), (Some(head), Some(commit)) if head != commit)
}

/// CHECK-041: what a session hears of a pull request whose head isn't the
/// commit it checked.
pub fn push_it(pr: &CiPr, commit: &str) -> String {
    format!(
        "{} ran on {}, but your branch is at {}. Push it.",
        pr.label(),
        short_commit(pr.commit.as_deref().unwrap_or_default()),
        short_commit(commit)
    )
}

/// CHECK-004: which of a rail's checks run on its tickets: its commands
/// that aren't off or CI's only, run here, its agent checks that aren't
/// off, and CI when it waits for it. A `none` rail never checks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CheckPlan<'a> {
    /// The Before line, when it has one.
    pub before: Option<&'a str>,
    /// The commands that run here, in order.
    pub commands: Vec<&'a RailCheck>,
    /// The commands CI runs instead, listed while it waits for CI.
    pub ci_only: Vec<&'a RailCheck>,
    /// The agent checks, in order (part C).
    pub agents: Vec<&'a RailCheck>,
    /// It waits for CI (part B).
    pub ci: bool,
    /// CHECK-142: a command that runs here, or the Before line before
    /// them, waits for the user to allow it, so nothing runs yet.
    pub waits: bool,
}

impl<'a> CheckPlan<'a> {
    /// What runs on a rail's tickets.
    pub fn of(rail: &'a BoardRail) -> Self {
        let Some(checks) = rail.checks.as_ref().filter(|_| rail.processor != RailProcessor::None) else {
            return Self::default();
        };
        // CHECK-049: what only CI runs counts while the rail waits for CI.
        let ci_only = checks
            .list
            .iter()
            .filter(|c| checks.ci && c.kind == CheckKind::Command && c.ci_only && !c.off)
            .collect();
        let before = checks.before.as_deref().map(trim).filter(|b| !b.is_empty());
        let commands: Vec<&RailCheck> = checks.list.iter().filter(|c| c.runs_here()).collect();
        let waits =
            commands.iter().any(|c| c.waiting) || (!commands.is_empty() && before.is_some() && checks.before_waiting);
        Self {
            before,
            commands,
            ci_only,
            agents: checks
                .list
                .iter()
                .filter(|c| c.kind == CheckKind::Agent && !c.off)
                .collect(),
            ci: checks.ci,
            waits,
        }
    }

    /// CHECK-004: whether it checks anything; a rail that doesn't has its
    /// tickets done as their turns end.
    pub fn runs(&self) -> bool {
        !self.commands.is_empty() || !self.agents.is_empty() || self.ci
    }
}

/// CHECK-004: whether a ticket's rail's checks run.
pub fn checks_run(board: &BoardState, ticket: &BoardTicket) -> bool {
    board.rails.get(&ticket.rail).is_some_and(|r| CheckPlan::of(r).runs())
}

/// CHECK-033, CHECK-142: whether a retry tells a ticket's session to run
/// its rail's checks: they run, and don't wait for the user.
pub fn told_to_run(board: &BoardState, ticket: &BoardTicket) -> bool {
    board.rails.get(&ticket.rail).is_some_and(|r| {
        let plan = CheckPlan::of(r);
        plan.runs() && !plan.waits
    })
}

/// CHECK-025, CHECK-109: whether a ticket needs the user after a run of
/// its rail's checks that didn't pass: its run on the rail it's on ended
/// other than `passed`, and its reason is still its checks' (`Checks
/// failed: …`, `Checks couldn’t run: …`, or CHECK-046's after a run that
/// took too long).
pub fn needs_you_after_checks(ticket: &BoardTicket) -> bool {
    let Some(run) = ticket
        .check_run
        .as_ref()
        .filter(|r| r.rail == ticket.rail && r.end.is_some_and(|e| e != CheckEnd::Passed))
    else {
        return false;
    };
    let checks_reason = |r: &str| {
        r.starts_with(CHECKS_FAILED)
            || r.starts_with(CHECKS_COULDNT_RUN)
            || (run.end == Some(CheckEnd::CiTooLong) && r == too_long_reason(run))
    };
    ticket.status == TicketStatus::NeedsYou && ticket.reason.as_deref().is_some_and(checks_reason)
}

/// CHECK-025, CHECK-112: whether `Check again` is for a ticket: it needs
/// the user after its checks, on a rail (`rail`, its own) whose checks run.
pub fn can_check_again(ticket: &BoardTicket, rail: Option<&BoardRail>) -> bool {
    needs_you_after_checks(ticket) && rail.is_some_and(|r| r.id == ticket.rail && CheckPlan::of(r).runs())
}

/// CHECK-100: what the checks button counts: the lines ticked on, and CI
/// while it's on.
pub fn ticked_on(checks: &RailChecks) -> usize {
    checks.list.iter().filter(|c| !c.off).count() + usize::from(checks.ci)
}

/// CHECK-103: a rail's checks with the line `id` ticked off or on.
pub fn ticked(checks: &RailChecks, id: &str) -> RailChecks {
    let mut out = checks.clone();
    for line in out.list.iter_mut().filter(|l| l.id == id) {
        line.off = !line.off;
    }
    out
}

/// CHECK-109: a run's checks bar, a segment each, as each stands: the
/// commands that run here, then the agent checks (the run's steps), then
/// CI. CI waiting on jobs that run is running; CI that took too long
/// failed.
pub fn bar_states(run: &CheckRun) -> Vec<CheckState> {
    let mut out: Vec<CheckState> = run.steps.iter().map(|s| s.state).collect();
    out.extend(run.ci.as_ref().map(ci_state));
    out
}

/// CHECK-109, CHECK-110: how CI stands, as a step's state: running while
/// it waits on jobs that run, failed once it took too long.
pub fn ci_state(ci: &CiWait) -> CheckState {
    let jobs_run = ci
        .prs
        .iter()
        .flat_map(|p| &p.jobs)
        .any(|j| j.state == CheckState::Running);
    match ci.state {
        CiState::Pending if jobs_run => CheckState::Running,
        CiState::Pending => CheckState::Pending,
        CiState::Passed => CheckState::Passed,
        CiState::Failed | CiState::TooLong => CheckState::Failed,
        CiState::Skipped => CheckState::Skipped,
        CiState::CouldntRun => CheckState::CouldntRun,
    }
}

/// CHECK-110: how CI stands on one of a ticket's pull requests while it's
/// waited for: failed with a job that failed, running with one that runs;
/// once CI is over, as CI is.
pub fn pr_state(ci: &CiWait, pr: &CiPr) -> CheckState {
    let any = |state: CheckState| pr.jobs.iter().any(|j| j.state == state);
    match ci.state {
        CiState::Pending if any(CheckState::Failed) => CheckState::Failed,
        CiState::Pending if any(CheckState::Running) => CheckState::Running,
        CiState::Pending if !pr.jobs.is_empty() && pr.jobs.iter().all(|j| j.state == CheckState::Passed) => {
            CheckState::Passed
        }
        CiState::Pending => CheckState::Pending,
        _ => ci_state(ci),
    }
}

/// CHECK-110: a pull request's jobs in the card's order: failed, then
/// running, pending and passed.
pub fn jobs_in_order(pr: &CiPr) -> Vec<&nodus_domain::CiJob> {
    let rank = |s: CheckState| match s {
        CheckState::Failed | CheckState::CouldntRun => 0,
        CheckState::Running => 1,
        CheckState::Pending => 2,
        CheckState::Passed | CheckState::Skipped => 3,
    };
    let mut jobs: Vec<&nodus_domain::CiJob> = pr.jobs.iter().collect();
    jobs.sort_by_key(|j| rank(j.state));
    jobs
}

/// CHECK-109: whether a ticket's chip shows its checks bar: while it's
/// checking, and while it needs the user after a run that didn't pass.
pub fn shows_bar(ticket: &BoardTicket) -> bool {
    let run_here = ticket.check_run.as_ref().is_some_and(|r| r.rail == ticket.rail);
    (ticket.status == TicketStatus::Checking && run_here) || needs_you_after_checks(ticket)
}

/// CHECK-110: CI's label on the card and in the state line: `CI on #93`,
/// the first pull request whose jobs haven't all passed (else the first),
/// or `CI` with none.
pub fn ci_wait_label(ci: &CiWait) -> String {
    let open = |pr: &&CiPr| pr.jobs.is_empty() || pr.jobs.iter().any(|j| j.state != CheckState::Passed);
    ci.prs
        .iter()
        .find(open)
        .or(ci.prs.first())
        .map_or_else(|| nodus_domain::ci_label(None), CiPr::label)
}

/// CHECK-111: what a checking ticket's card says it's doing, `now` (ms),
/// among the board's `tickets`: `Checking · fixing the setup`, `Checking ·
/// waiting for you to allow the checks` (CHECK-142), `Checking · getting
/// ready` while the Before line runs (or before anything has),
/// `Checking · <label> · <i> of <n>` while a command or an agent check
/// runs (`n` those that run here), `Checking · waiting for T-40’s checks`
/// while another ticket's Before line or commands run (CHECK-014), and
/// `Checking · CI on #93 · 12m` while only CI is left.
pub fn checking_line<'a>(ticket: &BoardTicket, tickets: impl IntoIterator<Item = &'a BoardTicket>, now: f64) -> String {
    let Some(run) = ticket.check_run.as_ref().filter(|r| r.rail == ticket.rail) else {
        return "Checking".to_owned();
    };
    let what = |words: &str| format!("Checking · {words}");
    if run.fixing {
        return what("fixing the setup");
    }
    if run.waits_for_you {
        return what(WAITS_FOR_YOU);
    }
    if run.before.as_ref().is_some_and(|b| b.state == CheckState::Running) {
        return what("getting ready");
    }
    if let Some(i) = run.steps.iter().position(|s| s.state == CheckState::Running) {
        return what(&format!("{} · {} of {}", run.steps[i].label, i + 1, run.steps.len()));
    }
    let waiting = |s: &CheckStep| s.state == CheckState::Pending;
    let commands_left = run.before.as_ref().is_some_and(waiting)
        || run.steps.iter().any(|s| s.kind == CheckStepKind::Command && waiting(s));
    if commands_left {
        let commands_run = |t: &BoardTicket| {
            t.status == TicketStatus::Checking
                && t.check_run.as_ref().is_some_and(|r| {
                    r.before
                        .iter()
                        .chain(&r.steps)
                        .any(|s| s.kind != CheckStepKind::Agent && s.state == CheckState::Running)
                })
        };
        if let Some(other) = tickets.into_iter().find(|t| t.id != ticket.id && commands_run(t)) {
            return what(&format!("waiting for {}’s checks", other.label()));
        }
    }
    match &run.ci {
        Some(ci) if !run.steps.iter().any(waiting) && ci.state == CiState::Pending => {
            what(&format!("{} · {}", ci_wait_label(ci), super::text::took(now - run.at)))
        }
        _ => what("getting ready"),
    }
}

/// A text's first line with words, trimmed, cut to `max` units.
fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().map(trim).find(|l| !l.is_empty()).unwrap_or_default();
    slice_utf16(line, 0, max)
}

/// CHECK-002: whether an id is a check's: 8 lowercase hex digits.
fn is_check_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// CHECK-002: a new id no line in `taken` has.
fn new_check_id(taken: &[String]) -> String {
    loop {
        let id: String = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        if !taken.contains(&id) {
            return id;
        }
    }
}

/// CHECK-001, CHECK-002, CHECK-007: a rail's checks as `rails:change`
/// keeps them, from those given and those it `had`. Each line is its first
/// line, trimmed and cut; one with no text goes, and so does a second of
/// the same kind and text. A line keeps the id it came with when that's a
/// check's id no earlier line has; else the id of the line it `had` with
/// the same kind and text; else a new one. A name is a command's, `ciOnly`
/// only a command's and `careful` only an agent check's; a command that's
/// `ciOnly` and wasn't among those it `had` makes `ci` true, so CI ticked
/// off (CHECK-103) stays off. `waiting` is kept as given, only on a
/// command, and `beforeWaiting` only with a Before line (CHECK-140). None
/// when there's nothing left: no line and no CI. More than 20 lines is an
/// error.
pub fn cleaned(given: &RailChecks, had: Option<&RailChecks>) -> Result<Option<RailChecks>, String> {
    let mut list: Vec<RailCheck> = Vec::new();
    for line in &given.list {
        let max = match line.kind {
            CheckKind::Command => RailCheck::COMMAND_MAX,
            CheckKind::Agent => RailCheck::AGENT_MAX,
        };
        let text = first_line(&line.text, max);
        if text.is_empty() || list.iter().any(|l| l.kind == line.kind && l.text == text) {
            continue;
        }
        if list.len() == RailChecks::MAX {
            return Err(AT_MOST_20.into());
        }
        let taken: Vec<String> = list.iter().map(|l| l.id.clone()).collect();
        let theirs = had
            .into_iter()
            .flat_map(|h| &h.list)
            .find(|h| h.kind == line.kind && h.text == text)
            .map(|h| h.id.clone());
        let id = [Some(line.id.clone()), theirs]
            .into_iter()
            .flatten()
            .find(|id| is_check_id(id) && !taken.contains(id))
            .unwrap_or_else(|| new_check_id(&taken));
        let command = line.kind == CheckKind::Command;
        let name = line
            .name
            .as_deref()
            .filter(|_| command)
            .map(|n| first_line(n, RailCheck::NAME_MAX))
            .filter(|n| !n.is_empty());
        list.push(RailCheck {
            id,
            kind: line.kind,
            text,
            name,
            ci_only: command && line.ci_only,
            careful: !command && line.careful,
            off: line.off,
            waiting: command && line.waiting,
            extra: line.extra.clone(),
        });
    }
    let line = |text: Option<&str>, max: usize| text.map(|t| first_line(t, max)).filter(|t| !t.is_empty());
    let was_ci_only = |c: &RailCheck| {
        had.into_iter()
            .flat_map(|h| &h.list)
            .any(|h| h.ci_only && h.kind == c.kind && h.text == c.text)
    };
    let before = line(given.before.as_deref(), RailChecks::BEFORE_MAX);
    let checks = RailChecks {
        ci: given.ci || list.iter().any(|c| c.ci_only && !was_ci_only(c)),
        list,
        before_waiting: given.before_waiting && before.is_some(),
        before,
        from: line(given.from.as_deref(), RailChecks::FROM_MAX),
        extra: given.extra.clone(),
    };
    Ok(checks.any().then_some(checks))
}

/// CHECK-140: Claude's checks, every command and the Before line waiting
/// for the user, as `create_rail` and a rail's draft give them.
pub fn from_claude(checks: &RailChecks) -> RailChecks {
    let mut out = checks.clone();
    for line in &mut out.list {
        line.waiting = line.kind == CheckKind::Command;
    }
    out.before_waiting = out.before.is_some();
    out
}

/// CHECK-143 `Allow`: a rail's checks with nothing waiting.
pub fn allowed(checks: &RailChecks) -> RailChecks {
    let mut out = checks.clone();
    for line in &mut out.list {
        line.waiting = false;
    }
    out.before_waiting = false;
    out
}

/// CHECK-143 `Don't allow`: a rail's checks without the commands and the
/// Before line that wait; None when nothing's left.
pub fn denied(checks: &RailChecks) -> Option<RailChecks> {
    let mut out = checks.clone();
    out.list.retain(|line| !line.waiting);
    if out.before_waiting {
        out.before = None;
        out.before_waiting = false;
    }
    out.any().then_some(out)
}

/// CHECK-141: a command the user typed into `Add a check…` word for word
/// is theirs: it doesn't wait.
fn typed_by_the_user(checks: &mut RailChecks, typed: &str) {
    let typed = first_line(typed, RailCheck::COMMAND_MAX);
    for line in checks
        .list
        .iter_mut()
        .filter(|l| l.kind == CheckKind::Command && l.text == typed)
    {
        line.waiting = false;
    }
}

/// CHECK-010, CHECK-012: a ticket's new run of its rail's checks, begun
/// `now`, every step pending: the Before line when there is one and a
/// command runs, then the commands that run here, then the agent checks;
/// and CI, pending, when the rail waits for it. CHECK-142: it waits for
/// the user while a line of them is waiting.
fn new_run(rail: &BoardRail, now: f64) -> CheckRun {
    let plan = CheckPlan::of(rail);
    let step = |c: &RailCheck| {
        let kind = match c.kind {
            CheckKind::Command => CheckStepKind::Command,
            CheckKind::Agent => CheckStepKind::Agent,
        };
        CheckStep::pending(&c.id, kind, &c.label(), &c.text)
    };
    CheckRun {
        rail: rail.id.clone(),
        commit: None,
        at: now,
        before: plan
            .before
            .filter(|_| !plan.commands.is_empty())
            .map(|b| CheckStep::pending(CheckStep::BEFORE, CheckStepKind::Before, "Before", b)),
        steps: plan.commands.iter().chain(&plan.agents).map(|c| step(c)).collect(),
        ci: plan.ci.then(|| CiWait::pending(now)),
        end: None,
        ended_at: None,
        fixing: false,
        waits_for_you: plan.waits,
    }
}

/// CHECK-142: whether two runs would run the same lines: the same Before
/// line, the same steps (whatever their states) and CI or not.
fn same_lines(a: &CheckRun, b: &CheckRun) -> bool {
    let line = |s: &CheckStep| (s.id.clone(), s.kind, s.text.clone());
    a.before.as_ref().map(line) == b.before.as_ref().map(line)
        && a.steps.iter().map(line).eq(b.steps.iter().map(line))
        && a.ci.is_some() == b.ci.is_some()
}

/// CHECK-016: what a step is in a ticket's passes.
fn pass_kind(kind: CheckStepKind) -> Option<PassKind> {
    match kind {
        CheckStepKind::Command => Some(PassKind::Command),
        CheckStepKind::Agent => Some(PassKind::Agent),
        CheckStepKind::Before => None,
    }
}

/// CHECK-012, CHECK-016: a run told the commit it checks (none outside a
/// git repository). On the commit its ticket's first try on the rail
/// started from, it made no commits: its steps are skipped. Otherwise a
/// step whose text already passed on this commit, on any rail, has passed,
/// from that rail (`rail_name` names it). The Before line is skipped when
/// no command is left to run. CI that passed on this commit has passed
/// too (CHECK-050); with no commits it's still waited for.
pub fn mark_commit(run: &mut CheckRun, commit: Option<&str>, ticket: &BoardTicket, rail_name: impl Fn(&str) -> String) {
    run.commit = commit.map(str::to_owned);
    if let (Some(commit), Some(ci)) = (commit, run.ci.as_mut()) {
        let reused = ticket
            .passes
            .iter()
            .rev()
            .find(|p| p.commit == commit && p.kind == PassKind::Ci);
        if let Some(pass) = reused {
            ci.state = CiState::Passed;
            ci.from = Some(rail_name(&pass.rail));
        }
    }
    if let Some(commit) = commit {
        let unchanged = ticket.start_commit.as_deref() == Some(commit);
        for step in &mut run.steps {
            if unchanged {
                step.state = CheckState::Skipped;
                step.reason = Some(NO_COMMITS.to_owned());
                continue;
            }
            let reused = ticket
                .passes
                .iter()
                .rev()
                .find(|p| p.commit == commit && Some(p.kind) == pass_kind(step.kind) && p.text == step.text);
            if let Some(pass) = reused {
                step.state = CheckState::Passed;
                step.from = Some(rail_name(&pass.rail));
            }
        }
    }
    let command_left = run
        .steps
        .iter()
        .any(|s| s.kind == CheckStepKind::Command && s.state == CheckState::Pending);
    if let Some(before) = run.before.as_mut().filter(|_| !command_left) {
        before.state = CheckState::Skipped;
        if run.steps.iter().all(|s| s.state == CheckState::Skipped) {
            before.reason = Some(NO_COMMITS.to_owned());
        }
    }
}

/// CHECK-020…CHECK-023, CHECK-046: how a run whose steps and CI wait are
/// over ends: it couldn't run when its Before line failed, a step couldn't
/// run or CI couldn't be read, which outweighs a check that failed; failed
/// when a step or CI did; `ciTooLong` when CI took over 60 minutes; else
/// it passed.
pub fn run_end(run: &CheckRun) -> CheckEnd {
    let ci = run.ci.as_ref().map(|c| c.state);
    if before_failed(run)
        || run.steps.iter().any(|s| s.state == CheckState::CouldntRun)
        || ci == Some(CiState::CouldntRun)
    {
        CheckEnd::CouldntRun
    } else if run.steps.iter().any(|s| s.state == CheckState::Failed) || ci == Some(CiState::Failed) {
        CheckEnd::Failed
    } else if ci == Some(CiState::TooLong) {
        CheckEnd::CiTooLong
    } else {
        CheckEnd::Passed
    }
}

/// CHECK-012: whether a run's Before line and commands passed (or were
/// skipped or reused), so CI is waited for and the agent checks run.
pub fn commands_passed(run: &CheckRun) -> bool {
    !before_failed(run)
        && run
            .steps
            .iter()
            .filter(|s| s.kind == CheckStepKind::Command)
            .all(|s| matches!(s.state, CheckState::Passed | CheckState::Skipped))
}

/// CHECK-020: its Before line failed, so no command could run.
fn before_failed(run: &CheckRun) -> bool {
    run.before
        .as_ref()
        .is_some_and(|b| matches!(b.state, CheckState::Failed | CheckState::CouldntRun))
}

/// CHECK-021, CHECK-048: the user's words for a run that couldn't run.
pub fn couldnt_run_reason(run: &CheckRun) -> String {
    let couldnt = labels(run, CheckState::CouldntRun);
    let what = if before_failed(run) {
        BEFORE_FAILED.to_owned()
    } else if !couldnt.is_empty() {
        couldnt
    } else {
        let why = run.ci.as_ref().and_then(|c| c.note.as_deref()).unwrap_or_default();
        format!("{CI_UNREADABLE}{why}")
    };
    slice_utf16(&format!("{CHECKS_COULDNT_RUN}{what}"), 0, BoardTicket::REASON_MAX)
}

/// CHECK-022: the labels of what failed in a run: its steps, then CI on
/// each pull request whose jobs failed or that ran on another commit
/// (`CI` with none).
pub fn failed_labels(run: &CheckRun) -> Vec<String> {
    let mut out: Vec<String> = run
        .steps
        .iter()
        .filter(|s| s.state == CheckState::Failed)
        .map(|s| s.label.clone())
        .collect();
    if let Some(ci) = run.ci.as_ref().filter(|c| c.state == CiState::Failed) {
        let prs: Vec<String> = ci
            .prs
            .iter()
            .filter(|pr| {
                ran_elsewhere(pr, run.commit.as_deref()) || pr.jobs.iter().any(|j| j.state == CheckState::Failed)
            })
            .map(CiPr::label)
            .collect();
        if prs.is_empty() {
            out.push(nodus_domain::ci_label(None));
        } else {
            out.extend(prs);
        }
    }
    out
}

/// CHECK-046: the user's words for CI that took over 60 minutes, naming
/// the pull requests it hadn't passed on.
pub fn too_long_reason(run: &CheckRun) -> String {
    let waiting: Vec<String> = run
        .ci
        .iter()
        .flat_map(|c| &c.prs)
        .filter(|pr| pr.jobs.is_empty() || pr.jobs.iter().any(|j| j.state != CheckState::Passed))
        .map(CiPr::label)
        .collect();
    let what = if waiting.is_empty() {
        nodus_domain::ci_label(None)
    } else {
        waiting.join(", ")
    };
    slice_utf16(&format!("{what} took over 60 minutes"), 0, BoardTicket::REASON_MAX)
}

/// The labels of a run's steps in `state`, joined by ", ".
fn labels(run: &CheckRun, state: CheckState) -> String {
    let labels: Vec<&str> = run
        .steps
        .iter()
        .filter(|s| s.state == state)
        .map(|s| s.label.as_str())
        .collect();
    labels.join(", ")
}

/// CHECK-023, CHECK-050: the checks that ran and passed, CI among them,
/// joined to a ticket's passes on the run's commit and rail, each once,
/// the oldest going past 100.
fn add_passes(ticket: &mut BoardTicket, run: &CheckRun) {
    let Some(commit) = run.commit.as_deref() else {
        return;
    };
    let steps = run
        .steps
        .iter()
        .filter(|s| s.state == CheckState::Passed && s.from.is_none())
        .filter_map(|s| Some((pass_kind(s.kind)?, s.text.as_str())));
    let ci = run
        .ci
        .as_ref()
        .filter(|c| c.state == CiState::Passed && c.from.is_none())
        .map(|_| (PassKind::Ci, ""));
    for (kind, text) in steps.chain(ci) {
        ticket
            .passes
            .retain(|p| !(p.commit == commit && p.kind == kind && p.text == text));
        ticket.passes.push(CheckPass {
            commit: commit.to_owned(),
            kind,
            text: text.to_owned(),
            rail: run.rail.clone(),
        });
    }
    let over = ticket.passes.len().saturating_sub(BoardTicket::PASSES_MAX);
    ticket.passes.drain(..over);
}

/// CHECK-015: what's kept of a command's output: its last 40 lines, escape
/// codes taken out, a line rewritten with `\r` as it ended, each cut to
/// 300 units, at most 8000 units in all (the oldest lines going first).
pub fn tail(output: &str) -> String {
    let plain = without_escapes(output);
    let mut lines: Vec<String> = plain
        .split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let shown = line.rsplit('\r').next().unwrap_or_default();
            slice_utf16(shown.trim_end(), 0, TAIL_LINE_MAX)
        })
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let mut kept: Vec<String> = lines.split_off(lines.len().saturating_sub(TAIL_LINES));
    while kept.len() > 1 && utf16_len(&kept.join("\n")) > TAIL_MAX {
        kept.remove(0);
    }
    kept.join("\n")
}

/// Text without terminal escape codes: CSI (`ESC [ … final`), OSC (`ESC ]
/// … BEL` or `ESC \`) and two-character escapes.
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// How a ticket's run ended, for the core to act on.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnded {
    /// CHECK-023: it's done; its rail's arrows act.
    Passed,
    /// CHECK-022: a failed try, handled as any (RAIL-081, RAIL-126).
    Failed(TryFailure),
    /// CHECK-021, CHECK-046: the user's, with why, when a check couldn't
    /// run or CI took too long; no try spent.
    NeedsYou(String),
}

/// What a step of the rails finds a checking ticket to need (CHECK-026).
#[derive(Debug, Clone, PartialEq)]
pub enum Restart {
    /// Its checks run anew, the run begun at this time.
    Run(f64),
    /// Its rail checks nothing now: it's done, as before Checks.
    Done,
    /// Its rail's checks wait for the user: nothing runs (CHECK-142).
    Waits,
}

/// What a run about a rail's checks is asked with (CHECK-084…CHECK-086):
/// the rail as it is when the run starts, whose checks the answer is
/// merged against (CHECK-087), its line as RAIL-180 writes it, and the
/// names of the rails whose arrows lead into and out of it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChecksContext {
    pub rail: BoardRail,
    pub line: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

/// What `rails:draft-checks` and `rails:change-checks` answer (CHECK-007,
/// CHECK-087): the rail as it is now, and the step it was (RAIL-186), for
/// the canvas to put in the history and glow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailChecksSet {
    pub rail: BoardRail,
    pub change: Change,
}

/// Whether two lines are the same check: the same kind and text.
fn same(a: &RailCheck, b: &RailCheck) -> bool {
    a.kind == b.kind && a.text == b.text
}

/// CHECK-081, CHECK-087: Claude's checks for a rail, with what the user
/// changed while Claude worked kept, line by line: `was` is the rail's
/// checks when the run began, `now` the rail's now.
/// - Claude's lines, each keeping the id, `off` and (when Claude gave
///   none) the name of the rail's line with the same kind and text now,
///   less the lines the user took away meanwhile; then the lines the user
///   added meanwhile.
/// - The Before line and CI are the user's when they changed meanwhile,
///   else Claude's; `from` is Claude's.
/// - CHECK-141: a command of Claude's the rail has now waits as that line
///   does; any other waits for the user, and so does a Before line of
///   Claude's the rail doesn't have now.
///
/// It isn't clipped yet: [`cleaned`] does that, with `now`.
pub fn merged(was: Option<&RailChecks>, now: Option<&RailChecks>, claude: &RailChecks) -> RailChecks {
    let lines = |c: Option<&RailChecks>| c.map(|c| c.list.clone()).unwrap_or_default();
    let (was_lines, now_lines) = (lines(was), lines(now));
    let has = |list: &[RailCheck], line: &RailCheck| list.iter().find(|l| same(l, line)).cloned();
    let mut list: Vec<RailCheck> = Vec::new();
    for line in &claude.list {
        let taken_away = has(&was_lines, line).is_some() && has(&now_lines, line).is_none();
        if taken_away || list.iter().any(|l| same(l, line)) {
            continue;
        }
        let mut line = line.clone();
        line.waiting = line.kind == CheckKind::Command;
        if let Some(theirs) = has(&now_lines, &line) {
            line.id = theirs.id;
            line.off = theirs.off;
            line.waiting = theirs.waiting;
            if line.name.is_none() {
                line.name = theirs.name;
            }
        }
        list.push(line);
    }
    for line in &now_lines {
        let added = has(&was_lines, line).is_none();
        if added && !list.iter().any(|l| same(l, line)) {
            list.push(line.clone());
        }
    }
    let before = |c: Option<&RailChecks>| c.and_then(|c| c.before.clone());
    let ci = |c: Option<&RailChecks>| c.is_some_and(|c| c.ci);
    let before_now = before(now);
    let before = if before_now == before(was) {
        claude.before.clone()
    } else {
        before_now.clone()
    };
    let before_waiting = if before == before_now {
        now.is_some_and(|c| c.before_waiting)
    } else {
        before.is_some()
    };
    RailChecks {
        list,
        before,
        ci: if ci(now) == ci(was) { claude.ci } else { ci(now) },
        from: claude.from.clone(),
        before_waiting,
        extra: now.map(|c| c.extra.clone()).unwrap_or_default(),
    }
}

/// Whether a step is a command that failed or couldn't run.
fn didnt_pass(step: &CheckStep) -> bool {
    step.kind == CheckStepKind::Command && matches!(step.state, CheckState::Failed | CheckState::CouldntRun)
}

/// CHECK-088: the Before step when it failed, and each command that
/// failed or couldn't run: what the setup's fix hears of. Empty when every
/// command passed, or was skipped or reused.
pub fn fix_steps(run: &CheckRun) -> Vec<&CheckStep> {
    let before = run.before.as_ref().filter(|_| before_failed(run));
    before
        .into_iter()
        .chain(run.steps.iter().filter(|s| didnt_pass(s)))
        .collect()
}

/// CHECK-088: the ids of the commands Claude's `setup` names, by label or
/// by their line, among those that failed or couldn't run.
pub fn named_steps(run: &CheckRun, setup: &[String]) -> Vec<String> {
    run.steps
        .iter()
        .filter(|s| didnt_pass(s) && setup.iter().any(|n| *n == s.label || *n == s.text))
        .map(|s| s.id.clone())
        .collect()
}

/// CHECK-088: whether a run's Before line failed, so no command ran.
pub fn setup_failed(run: &CheckRun) -> bool {
    before_failed(run)
}

/// How the setup's fix ended for a ticket's run (CHECK-088).
#[derive(Debug, Clone, PartialEq)]
pub enum Fixed {
    /// Nothing changes: the run ends as it would have.
    Nothing,
    /// These commands couldn't run: Claude found what they lack, but no
    /// new Before line.
    CouldntRun(Vec<String>),
    /// The run goes on: this Before step (none when the new line is
    /// empty), then these commands, and those that couldn't run, again.
    Again {
        before: Option<CheckStep>,
        steps: Vec<String>,
    },
}

/// CHECK-088: a run's Before step for the line Claude fixed, with why.
pub fn fixed_before(line: &str, why: &str) -> CheckStep {
    let mut step = CheckStep::pending(CheckStep::BEFORE, CheckStepKind::Before, "Before", line);
    step.reason = Some(why.to_owned()).filter(|w| !w.is_empty());
    step
}

/// CHECK-088 on a run: Claude is done fixing its setup, as `fixed` says.
fn apply_fixed(run: &mut CheckRun, fixed: &Fixed) {
    run.fixing = false;
    match fixed {
        Fixed::Nothing => {}
        Fixed::CouldntRun(ids) => {
            for step in run.steps.iter_mut().filter(|s| ids.contains(&s.id)) {
                step.state = CheckState::CouldntRun;
            }
        }
        Fixed::Again { before, steps } => {
            run.before.clone_from(before);
            for step in run.steps.iter_mut().filter(|s| {
                s.kind == CheckStepKind::Command && (steps.contains(&s.id) || s.state == CheckState::CouldntRun)
            }) {
                *step = CheckStep::pending(&step.id, step.kind, &step.label, &step.text);
            }
        }
    }
}

/// A ticket's rail, when it's on one and checking.
fn checking<'a>(board: &'a BoardState, ticket_id: &str) -> Option<(&'a BoardTicket, &'a BoardRail)> {
    let ticket = board.tickets.get(ticket_id)?;
    if ticket.status != TicketStatus::Checking {
        return None;
    }
    Some((ticket, board.rails.get(&ticket.rail)?))
}

impl Board {
    /// CHECK-010: a ticket whose session's turn counts as done, on a rail
    /// whose checks run, is `checking` instead of done, with a new run of
    /// its rail's checks. Its report, tries and sessions stay. A fresh
    /// rail's session is stopped, and a rail's one session lets go of it;
    /// its rail's arrows don't act, and its brain hears nothing yet. When
    /// its rail checks nothing (or it's on none), nothing changes: the run
    /// begun, or None.
    pub fn start_checking(&self, project_id: &str, ticket_id: &str) -> Option<CheckRun> {
        let now = self.now();
        let mut effects = Effects::default();
        let run = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let ticket = board.tickets.get(ticket_id)?.clone();
            let rail = board.rails.get(&ticket.rail).filter(|r| CheckPlan::of(r).runs())?;
            let run = new_run(rail, now);
            release_session(board, &ticket, false, None, &mut effects);
            let t = board.tickets.get_mut(ticket_id)?;
            t.status = TicketStatus::Checking;
            t.reason = None;
            t.check_run = Some(run.clone());
            Some(run)
        });
        if run.is_some() {
            self.apply(effects);
            self.rails_changed(project_id);
        }
        run
    }

    /// CHECK-017: the commit a ticket's worktree was at as its first try
    /// on its rail starts; kept for its later tries there.
    pub fn set_start_commit(&self, project_id: &str, ticket_id: &str, commit: &str) {
        self.store.update(|state| {
            if let Some(t) = state.board_mut(project_id).tickets.get_mut(ticket_id)
                && t.start_commit.is_none()
            {
                t.start_commit = Some(commit.to_owned());
            }
        });
    }

    /// CHECK-012, CHECK-016: the commit a checking ticket's run (begun at
    /// `at`) checks, and the steps that skips or reuses. The run as it is
    /// then; None when the ticket isn't on that run any more.
    pub fn check_commit(&self, project_id: &str, ticket_id: &str, at: f64, commit: Option<&str>) -> Option<CheckRun> {
        let run = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let (ticket, _) = checking(board, ticket_id)?;
            let mut run = ticket.check_run.clone().filter(|r| r.at == at && r.end.is_none())?;
            let names = |id: &str| board.rails.get(id).map_or_else(|| id.to_owned(), |r| r.name.clone());
            mark_commit(&mut run, commit, ticket, names);
            board.tickets.get_mut(ticket_id)?.check_run = Some(run.clone());
            Some(run)
        });
        if run.is_some() {
            self.rails_changed(project_id);
        }
        run
    }

    /// CHECK-015: a step of a checking ticket's run (begun at `at`) as it
    /// changed, saved at once so the board shows the run as it goes.
    /// Whether the ticket is still on that run.
    pub fn check_step(&self, project_id: &str, ticket_id: &str, at: f64, step: &CheckStep) -> bool {
        let saved = self.store.update(|state| {
            let board = state.board_mut(project_id);
            checking(board, ticket_id)?;
            let run = board
                .tickets
                .get_mut(ticket_id)?
                .check_run
                .as_mut()
                .filter(|r| r.at == at && r.end.is_none())?;
            *run.step_mut(&step.id)? = step.clone();
            Some(())
        });
        if saved.is_some() {
            self.rails_changed(project_id);
        }
        saved.is_some()
    }

    /// CHECK-020…CHECK-023: a checking ticket's run (begun at `at`) is
    /// over. Passed, the ticket is done as RAIL-065 says, from its report,
    /// with what ran and passed joined to its passes. Otherwise the run
    /// keeps its end, and the core makes it a failed try or the user's.
    /// None when the ticket isn't on that run any more.
    pub fn end_check_run(&self, project_id: &str, ticket_id: &str, at: f64) -> Option<RunEnded> {
        let now = self.now();
        let mut effects = Effects::default();
        let ended = self.store.update(|state| {
            let board = state.board_mut(project_id);
            checking(board, ticket_id)?;
            let ticket = board.tickets.get_mut(ticket_id)?;
            let run = ticket.check_run.as_mut().filter(|r| r.at == at && r.end.is_none())?;
            let end = run_end(run);
            run.end = Some(end);
            run.ended_at = Some(now);
            let run = run.clone();
            Some(match end {
                CheckEnd::Passed => {
                    add_passes(ticket, &run);
                    finish_on(board, ticket_id, false, None, now, &mut effects).ok()?;
                    RunEnded::Passed
                }
                CheckEnd::CouldntRun => RunEnded::NeedsYou(couldnt_run_reason(&run)),
                CheckEnd::CiTooLong => RunEnded::NeedsYou(too_long_reason(&run)),
                CheckEnd::Failed => RunEnded::Failed(TryFailure::RailChecks(failed_labels(&run))),
            })
        });
        if ended.is_some() {
            self.apply(effects);
            self.rails_changed(project_id);
        }
        ended
    }

    /// CHECK-042: a checking ticket's wait for CI, in its run begun at
    /// `at`, as it changed, saved at once. Whether the ticket is still on
    /// that run.
    pub fn ci_wait(&self, project_id: &str, ticket_id: &str, at: f64, wait: &CiWait) -> bool {
        let saved = self.store.update(|state| {
            let board = state.board_mut(project_id);
            checking(board, ticket_id)?;
            let run = board
                .tickets
                .get_mut(ticket_id)?
                .check_run
                .as_mut()
                .filter(|r| r.at == at && r.end.is_none())?;
            if run.ci.as_ref() != Some(wait) {
                run.ci = Some(wait.clone());
                return Some(true);
            }
            Some(false)
        });
        if saved == Some(true) {
            self.rails_changed(project_id);
        }
        saved.is_some()
    }

    /// CHECK-040: a ticket's pull requests, as RAIL-065 gathers them: its
    /// report's, its results', then those its sessions' cards keep, each
    /// once.
    pub fn ticket_prs(&self, project_id: &str, ticket_id: &str) -> Vec<String> {
        self.read_board(project_id, |_, board| {
            let Some(ticket) = board.tickets.get(ticket_id) else {
                return Vec::new();
            };
            let report = ticket.report.iter().flat_map(|r| r.prs.iter().cloned());
            let cards = ticket
                .sessions
                .iter()
                .filter_map(|s| board.nodes.get(s))
                .flat_map(BoardNode::prs)
                .map(|pr| pr.url);
            let mut out: Vec<String> = Vec::new();
            for url in report.chain(ticket.results.prs.iter().cloned()).chain(cards) {
                if !out.contains(&url) {
                    out.push(url);
                }
            }
            out
        })
    }

    /// CHECK-025 `rails:check-again`: a ticket on a rail that needs the
    /// user after its checks (they couldn't run, CI took too long, or they
    /// failed on its second try) has them run anew from the start, no try
    /// spent and its tries as they are. It's `checking`, with a new run.
    pub fn check_again(&self, project_id: &str, ticket_id: &str) -> Result<BoardTicket, BoardError> {
        let now = self.now();
        let ticket = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(ticket) = board.tickets.get(ticket_id) else {
                return Err(BoardError::Invalid(TICKET_GONE.into()));
            };
            let rail = board.rails.get(&ticket.rail);
            let Some(rail) = rail.filter(|_| can_check_again(ticket, rail)) else {
                return Err(BoardError::Invalid(NOT_AFTER_CHECKS.into()));
            };
            let run = new_run(rail, now);
            let t = board.tickets.get_mut(ticket_id).expect("just found");
            t.status = TicketStatus::Checking;
            t.reason = None;
            t.check_run = Some(run);
            Ok(t.clone())
        })?;
        self.rails_changed(project_id);
        Ok(ticket)
    }

    /// CHECK-026: a checking ticket with no run under way (the app quit or
    /// crashed meanwhile) has its checks run anew from the start, no try
    /// spent: a new run of its rail's checks as they are now, or done at
    /// once when its rail checks nothing now. None when it isn't checking.
    /// CHECK-142: while its rail's checks wait for the user, its run waits
    /// too, as the rail's lines are; it's left as it is while it waits on
    /// them already. Once they're allowed (or taken away), they run anew.
    pub fn restart_checks(&self, project_id: &str, ticket_id: &str) -> Option<Restart> {
        let waits_as_it_is = self.read_board(project_id, |_, board| {
            let (ticket, rail) = checking(board, ticket_id)?;
            let run = ticket
                .check_run
                .as_ref()
                .filter(|r| r.rail == rail.id && r.waits_for_you);
            let plan = CheckPlan::of(rail);
            Some(plan.runs() && plan.waits && run.is_some_and(|r| same_lines(r, &new_run(rail, r.at))))
        })?;
        if waits_as_it_is {
            return Some(Restart::Waits);
        }
        let now = self.now();
        let restart = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let (_, rail) = checking(board, ticket_id)?;
            if !CheckPlan::of(rail).runs() {
                return Some(Restart::Done);
            }
            let run = new_run(rail, now);
            let waits = run.waits_for_you;
            board.tickets.get_mut(ticket_id)?.check_run = Some(run);
            Some(if waits { Restart::Waits } else { Restart::Run(now) })
        });
        if restart == Some(Restart::Done) {
            return self.finish(project_id, ticket_id, false).ok().map(|_| Restart::Done);
        }
        if restart.is_some() {
            self.rails_changed(project_id);
        }
        restart
    }

    /// CHECK-084…CHECK-086: what a run about a rail's checks is asked
    /// with, while the rail is on the board.
    pub fn checks_context(&self, project_id: &str, rail_id: &str) -> Option<ChecksContext> {
        self.read_board(project_id, |_, board| {
            let rail = board.rails.get(rail_id)?.clone();
            Some(ChecksContext {
                line: rail_line(board, &rail),
                from: names_into(board, rail_id),
                to: names_out_of(board, rail_id),
                rail,
            })
        })
    }

    /// CHECK-087: Claude's checks for a rail applied at once, merged with
    /// what the user changed since the run began (`was`), clipped as
    /// `rails:change` keeps them, and saved once. With no line and no CI
    /// left, the rail has none. The step holds the rail as it was and is,
    /// and is empty when nothing changed. CHECK-141: the commands and the
    /// Before line Claude brings wait for the user, but for a command that's
    /// word for word what the user `typed` into `Add a check…`.
    pub fn set_rail_checks(
        &self,
        project_id: &str,
        rail_id: &str,
        was: Option<&RailChecks>,
        claude: &RailChecks,
        typed: Option<&str>,
    ) -> Result<RailChecksSet, BoardError> {
        let set = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let Some(rail) = board.rails.get_mut(rail_id) else {
                return Err(BoardError::Invalid(RAIL_GONE.into()));
            };
            let mut checks = cleaned(&merged(was, rail.checks.as_ref(), claude), rail.checks.as_ref())
                .map_err(BoardError::Invalid)?;
            if let (Some(checks), Some(typed)) = (checks.as_mut(), typed) {
                typed_by_the_user(checks, typed);
            }
            let before = rail.clone();
            rail.checks = checks;
            let change = Change {
                rails: (before != *rail)
                    .then(|| (Some(before), Some(rail.clone())))
                    .into_iter()
                    .collect(),
                ..Change::default()
            };
            Ok(RailChecksSet {
                rail: rail.clone(),
                change,
            })
        })?;
        if !set.change.is_empty() {
            self.rails_changed(project_id);
        }
        Ok(set)
    }

    /// CHECK-088, CHECK-111: Claude is fixing the setup of a checking
    /// ticket's run (begun at `at`). Whether the ticket is still on that
    /// run.
    pub fn check_fixing(&self, project_id: &str, ticket_id: &str, at: f64) -> bool {
        let saved = self.store.update(|state| {
            let board = state.board_mut(project_id);
            checking(board, ticket_id)?;
            let run = board
                .tickets
                .get_mut(ticket_id)?
                .check_run
                .as_mut()
                .filter(|r| r.at == at && r.end.is_none())?;
            run.fixing = true;
            Some(())
        });
        if saved.is_some() {
            self.rails_changed(project_id);
        }
        saved.is_some()
    }

    /// CHECK-088: how the setup's fix of a checking ticket's run (begun at
    /// `at`) ended, saved: the run as it is then, for its commands to run
    /// again; None when the ticket isn't on that run any more. CHECK-144:
    /// a Before line to run that waits on the rail for the user makes the
    /// run wait too, and nothing more of it runs.
    pub fn setup_fixed(&self, project_id: &str, ticket_id: &str, at: f64, fixed: &Fixed) -> Option<CheckRun> {
        let run = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let (_, rail) = checking(board, ticket_id)?;
            let waits = match fixed {
                Fixed::Again { before: Some(step), .. } => rail
                    .checks
                    .as_ref()
                    .is_some_and(|c| c.before_waiting && c.before.as_deref() == Some(step.text.as_str())),
                _ => false,
            };
            let run = board
                .tickets
                .get_mut(ticket_id)?
                .check_run
                .as_mut()
                .filter(|r| r.at == at && r.end.is_none())?;
            apply_fixed(run, fixed);
            run.waits_for_you = waits;
            Some(run.clone())
        });
        if run.is_some() {
            self.rails_changed(project_id);
        }
        run
    }

    /// The board's checking tickets, by id, each with the time its run
    /// began (CHECK-026).
    pub fn checking_tickets(&self, project_id: &str) -> Vec<(String, Option<f64>)> {
        self.read_board(project_id, |_, board| {
            board
                .tickets
                .values()
                .filter(|t| t.status == TicketStatus::Checking)
                .map(|t| (t.id.clone(), t.check_run.as_ref().map(|r| r.at)))
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::{rail, ticket};

    fn command(id: &str, text: &str) -> RailCheck {
        RailCheck::new(id, CheckKind::Command, text)
    }

    fn checked_rail(list: Vec<RailCheck>, before: Option<&str>) -> BoardRail {
        BoardRail {
            checks: Some(RailChecks {
                list,
                before: before.map(str::to_owned),
                ..RailChecks::default()
            }),
            ..rail("code")
        }
    }

    #[test]
    fn check_004_which_checks_run() {
        let mut ci_only = command("0000000c", "npm run e2e");
        ci_only.ci_only = true;
        let mut off = command("0000000d", "cargo doc");
        off.off = true;
        let agent = RailCheck::new("0000000e", CheckKind::Agent, "Its Done when");
        let mut agent_off = RailCheck::new("0000000f", CheckKind::Agent, "The PR has pictures");
        agent_off.off = true;
        let r = checked_rail(
            vec![
                command("0000000a", "cargo fmt --check"),
                ci_only,
                off,
                agent,
                agent_off,
                command("0000000b", "cargo test"),
            ],
            Some(" npm ci "),
        );
        let plan = CheckPlan::of(&r);
        assert_eq!(plan.before, Some("npm ci"));
        let texts: Vec<&str> = plan.commands.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["cargo fmt --check", "cargo test"]);
        let agents: Vec<&str> = plan.agents.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(agents, ["Its Done when"]);
        // CHECK-049: on a rail that doesn't wait for CI, what only CI runs
        // doesn't count.
        assert!(plan.ci_only.is_empty() && !plan.ci);
        assert!(plan.runs());
        // CHECK-012: a run's steps are the commands, then the agent checks.
        let run = new_run(&r, 1.0);
        let steps: Vec<(CheckStepKind, &str)> = run.steps.iter().map(|s| (s.kind, s.label.as_str())).collect();
        assert_eq!(
            steps,
            [
                (CheckStepKind::Command, "cargo fmt"),
                (CheckStepKind::Command, "cargo test"),
                (CheckStepKind::Agent, "Its Done when"),
            ]
        );
        // Agent checks alone are checks, with no Before step.
        let agents_only = checked_rail(
            vec![RailCheck::new("0000000e", CheckKind::Agent, "Its Done when")],
            Some("npm ci"),
        );
        assert!(CheckPlan::of(&agents_only).runs());
        let run = new_run(&agents_only, 1.0);
        assert!(run.before.is_none() && run.ci.is_none());
        assert_eq!(run.steps.len(), 1);
        let mut waits = r.clone();
        waits.checks.as_mut().unwrap().ci = true;
        let plan = CheckPlan::of(&waits);
        assert!(plan.ci);
        assert_eq!(
            plan.ci_only.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["npm run e2e"]
        );
        // CI alone is checks.
        let ci_only = BoardRail {
            checks: Some(RailChecks {
                ci: true,
                ..RailChecks::default()
            }),
            ..rail("code")
        };
        assert!(CheckPlan::of(&ci_only).runs());
        let run = new_run(&ci_only, 7.0);
        assert!(run.steps.is_empty() && run.before.is_none());
        assert_eq!(run.ci, Some(CiWait::pending(7.0)));
        // A rail with no checks, or with only those that don't run here,
        // checks nothing; a `none` rail never checks.
        assert!(!CheckPlan::of(&rail("code")).runs());
        let mut only_off = checked_rail(vec![command("0000000a", "x")], None);
        only_off.checks.as_mut().unwrap().list[0].off = true;
        assert!(!CheckPlan::of(&only_off).runs());
        let none = BoardRail {
            processor: RailProcessor::None,
            ..r.clone()
        };
        assert!(!CheckPlan::of(&none).runs());
    }

    #[test]
    fn check_007_a_rails_checks_are_kept_clipped() {
        let had = RailChecks {
            list: vec![command("0000000a", "cargo test")],
            ..RailChecks::default()
        };
        let mut long = command("bad id", &format!("{}\nsecond line", "x".repeat(1200)));
        long.careful = true;
        long.name = Some("n".repeat(50));
        let mut ci_only = command("", "npm run e2e");
        ci_only.ci_only = true;
        let mut agent = RailCheck::new("0000000a", CheckKind::Agent, "  The PR shows it  ");
        agent.ci_only = true;
        agent.name = Some("dropped".into());
        agent.careful = true;
        let given = RailChecks {
            list: vec![
                command("", "  cargo test  "),
                command("0000000f", "cargo test"),
                command("", "   "),
                long,
                ci_only,
                agent,
            ],
            before: Some("\n  npm ci  \nnext".into()),
            from: Some("  ".into()),
            ..RailChecks::default()
        };
        let kept = cleaned(&given, Some(&had)).unwrap().unwrap();
        let units = |text: &str| text.encode_utf16().count();
        let [first, long, e2e, ..] = kept.list.as_slice() else {
            panic!("{kept:?}")
        };
        // The same text twice keeps the first, with the id the rail had for it.
        assert_eq!((first.id.as_str(), first.text.as_str()), ("0000000a", "cargo test"));
        assert!(first.name.is_none() && !first.ci_only && !first.careful);
        // First line, cut; a name cut; careful only for an agent.
        assert_eq!((units(&long.text), long.name.as_deref().map(units)), (1000, Some(40)));
        assert!(!long.careful);
        assert!(is_check_id(&long.id) && long.id != "0000000a");
        assert_eq!(
            (e2e.ci_only, kept.ci),
            (true, true),
            "a new ciOnly command makes ci true"
        );
        // CHECK-103: CI ticked off stays off with the ciOnly command it had.
        let off = RailChecks {
            ci: false,
            ..kept.clone()
        };
        assert!(!cleaned(&off, Some(&kept)).unwrap().unwrap().ci);
        // The agent's id was taken by the first line, so it gets a new one.
        assert_eq!(kept.list[3].text, "The PR shows it");
        assert!(kept.list[3].careful && !kept.list[3].ci_only && kept.list[3].name.is_none());
        assert_ne!(kept.list[3].id, "0000000a");
        assert_eq!((kept.before.as_deref(), kept.from), (Some("npm ci"), None));
        // Nothing left is no checks.
        assert_eq!(cleaned(&RailChecks::default(), None), Ok(None));
        let blank = RailChecks {
            list: vec![command("", " ")],
            before: Some("npm ci".into()),
            ..RailChecks::default()
        };
        assert_eq!(cleaned(&blank, None), Ok(None));
        // CI alone is checks.
        let ci = RailChecks {
            ci: true,
            ..RailChecks::default()
        };
        assert!(cleaned(&ci, None).unwrap().is_some());
        let many = RailChecks {
            list: (0..21).map(|i| command("", &format!("echo {i}"))).collect(),
            ..RailChecks::default()
        };
        assert_eq!(cleaned(&many, None), Err(AT_MOST_20.to_owned()));
    }

    fn passed_on(commit: &str, text: &str, rail: &str) -> CheckPass {
        CheckPass {
            commit: commit.into(),
            kind: PassKind::Command,
            text: text.into(),
            rail: rail.into(),
        }
    }

    #[test]
    fn check_012_a_run_has_the_before_line_then_the_commands() {
        let r = checked_rail(
            vec![
                command("0000000a", "cargo fmt --check"),
                command("0000000b", "cargo test"),
            ],
            Some("npm ci"),
        );
        let run = new_run(&r, 5.0);
        assert_eq!((run.rail.as_str(), run.at, run.end), ("code", 5.0, None));
        let before = run.before.as_ref().unwrap();
        assert_eq!(
            (before.id.as_str(), before.kind, before.label.as_str(), before.state),
            ("before", CheckStepKind::Before, "Before", CheckState::Pending)
        );
        let steps: Vec<(&str, &str, CheckState)> = run
            .steps
            .iter()
            .map(|s| (s.id.as_str(), s.label.as_str(), s.state))
            .collect();
        assert_eq!(
            steps,
            [
                ("0000000a", "cargo fmt", CheckState::Pending),
                ("0000000b", "cargo test", CheckState::Pending)
            ]
        );
    }

    #[test]
    fn check_016_a_run_skips_with_no_commits_and_reuses_what_passed() {
        let r = checked_rail(
            vec![
                command("0000000a", "cargo fmt --check"),
                command("0000000b", "cargo test"),
            ],
            Some("npm ci"),
        );
        let mut t = ticket("t", 41, "code");
        t.start_commit = Some("c0".into());
        t.passes = vec![
            passed_on("c1", "cargo fmt --check", "building"),
            passed_on("c0", "cargo test", "building"),
        ];
        let name = |id: &str| format!("Rail {id}");
        // No commits on this rail: every step skipped, the Before line too.
        let mut run = new_run(&r, 1.0);
        mark_commit(&mut run, Some("c0"), &t, name);
        assert_eq!(run.commit.as_deref(), Some("c0"));
        assert!(
            run.steps
                .iter()
                .all(|s| s.state == CheckState::Skipped && s.reason.as_deref() == Some(NO_COMMITS))
        );
        assert_eq!(run.before.as_ref().unwrap().state, CheckState::Skipped);
        assert_eq!(run_end(&run), CheckEnd::Passed);
        // A new commit: what passed on it is reused, the rest runs.
        let mut run = new_run(&r, 1.0);
        mark_commit(&mut run, Some("c1"), &t, name);
        assert_eq!(run.steps[0].state, CheckState::Passed);
        assert_eq!(run.steps[0].from.as_deref(), Some("Rail building"));
        assert_eq!(run.steps[1].state, CheckState::Pending, "it passed on another commit");
        assert_eq!(run.before.as_ref().unwrap().state, CheckState::Pending);
        // All reused: the Before line doesn't run.
        t.passes.push(passed_on("c1", "cargo test", "building"));
        let mut run = new_run(&r, 1.0);
        mark_commit(&mut run, Some("c1"), &t, name);
        assert!(run.steps.iter().all(|s| s.state == CheckState::Passed));
        let before = run.before.as_ref().unwrap();
        assert_eq!((before.state, before.reason.as_deref()), (CheckState::Skipped, None));
        // Outside a git repository nothing is skipped or reused.
        let mut run = new_run(&r, 1.0);
        mark_commit(&mut run, None, &t, name);
        assert!(run.steps.iter().all(|s| s.state == CheckState::Pending));
    }

    fn step_in(state: CheckState, label: &str) -> CheckStep {
        CheckStep {
            state,
            ..CheckStep::pending(label, CheckStepKind::Command, label, label)
        }
    }

    #[test]
    fn check_020_check_023_how_a_run_ends() {
        let mut run = new_run(&checked_rail(vec![command("0000000a", "x")], Some("npm ci")), 1.0);
        run.steps = vec![step_in(CheckState::Passed, "a"), step_in(CheckState::Skipped, "b")];
        assert_eq!(run_end(&run), CheckEnd::Passed);
        run.steps.push(step_in(CheckState::Failed, "cargo clippy"));
        run.steps.push(step_in(CheckState::Failed, "cargo test"));
        assert_eq!(run_end(&run), CheckEnd::Failed);
        assert_eq!(labels(&run, CheckState::Failed), "cargo clippy, cargo test");
        // A check that couldn't run outweighs one that failed.
        run.steps.push(step_in(CheckState::CouldntRun, "make e2e"));
        assert_eq!(run_end(&run), CheckEnd::CouldntRun);
        assert_eq!(couldnt_run_reason(&run), "Checks couldn’t run: make e2e");
        run.before.as_mut().unwrap().state = CheckState::Failed;
        assert_eq!(couldnt_run_reason(&run), "Checks couldn’t run: the Before line failed");
        run.steps.truncate(2);
        assert_eq!(run_end(&run), CheckEnd::CouldntRun, "a failed Before line");
    }

    fn ci_pr(number: u32, commit: &str, states: &[CheckState]) -> CiPr {
        let jobs = states
            .iter()
            .enumerate()
            .map(|(i, state)| nodus_domain::CiJob {
                name: format!("job {i}"),
                state: *state,
                ms: None,
                url: None,
                run: None,
                job: None,
                reran: false,
                tail: None,
            })
            .collect();
        CiPr {
            url: format!("https://github.com/o/r/pull/{number}"),
            number,
            commit: Some(commit.into()),
            jobs,
        }
    }

    #[test]
    fn check_040_check_046_check_048_how_a_run_with_ci_ends() {
        let mut run = new_run(&checked_rail(vec![command("0000000a", "x")], None), 1.0);
        run.commit = Some("c1".into());
        run.steps = vec![step_in(CheckState::Passed, "cargo test")];
        let mut ci = CiWait::pending(1.0);
        ci.state = CiState::Passed;
        run.ci = Some(ci);
        assert_eq!(run_end(&run), CheckEnd::Passed);
        assert!(commands_passed(&run));
        // CI that failed fails the run, named by its pull request.
        let ci = run.ci.as_mut().unwrap();
        ci.state = CiState::Failed;
        ci.prs = vec![
            ci_pr(93, "c1", &[CheckState::Passed, CheckState::Failed]),
            ci_pr(94, "c1", &[CheckState::Passed]),
        ];
        assert_eq!(run_end(&run), CheckEnd::Failed);
        assert_eq!(failed_labels(&run), ["CI on #93"]);
        run.steps.push(step_in(CheckState::Failed, "cargo clippy"));
        assert!(!commands_passed(&run));
        assert_eq!(failed_labels(&run), ["cargo clippy", "CI on #93"]);
        // CHECK-046: too long, the user's, naming what it waited for.
        run.steps.truncate(1);
        let ci = run.ci.as_mut().unwrap();
        ci.state = CiState::TooLong;
        ci.prs[0].jobs[1].state = CheckState::Running;
        assert_eq!(run_end(&run), CheckEnd::CiTooLong);
        assert_eq!(too_long_reason(&run), "CI on #93 took over 60 minutes");
        // CHECK-048: CI that couldn't be read outweighs a failure.
        run.steps.push(step_in(CheckState::Failed, "cargo clippy"));
        let ci = run.ci.as_mut().unwrap();
        ci.state = CiState::CouldntRun;
        ci.note = Some("gh isn’t installed".into());
        assert_eq!(run_end(&run), CheckEnd::CouldntRun);
        assert_eq!(
            couldnt_run_reason(&run),
            "Checks couldn’t run: CI couldn’t be read: gh isn’t installed"
        );
        // A command that couldn't run is named first.
        run.steps.push(step_in(CheckState::CouldntRun, "make e2e"));
        assert_eq!(couldnt_run_reason(&run), "Checks couldn’t run: make e2e");
        // Skipped (no pull request and no changes) passes.
        run.steps.clear();
        run.ci.as_mut().unwrap().state = CiState::Skipped;
        assert_eq!(run_end(&run), CheckEnd::Passed);
    }

    #[test]
    fn check_016_check_050_ci_that_passed_on_a_commit_is_reused() {
        let r = BoardRail {
            checks: Some(RailChecks {
                ci: true,
                ..RailChecks::default()
            }),
            ..rail("code")
        };
        let mut t = ticket("t", 41, "code");
        t.start_commit = Some("c1".into());
        let mut run = new_run(&r, 1.0);
        run.commit = Some("c1".into());
        run.ci.as_mut().unwrap().state = CiState::Passed;
        add_passes(&mut t, &run);
        assert_eq!(
            t.passes,
            [CheckPass {
                commit: "c1".into(),
                kind: PassKind::Ci,
                text: String::new(),
                rail: "code".into(),
            }]
        );
        // The next rail's run on the same commit passes CI at once, even
        // with no commits on it; on another commit it waits.
        let mut next = new_run(&r, 2.0);
        mark_commit(&mut next, Some("c1"), &t, |id| format!("Rail {id}"));
        let ci = next.ci.as_ref().unwrap();
        assert_eq!((ci.state, ci.from.as_deref()), (CiState::Passed, Some("Rail code")));
        // A reused pass isn't added again.
        add_passes(&mut t, &next);
        assert_eq!(t.passes.len(), 1);
        let mut other = new_run(&r, 2.0);
        mark_commit(&mut other, Some("c2"), &t, str::to_owned);
        assert_eq!(other.ci.as_ref().unwrap().state, CiState::Pending);
        // CI that was skipped isn't a pass.
        let mut skipped = new_run(&r, 3.0);
        skipped.commit = Some("c3".into());
        skipped.ci.as_mut().unwrap().state = CiState::Skipped;
        add_passes(&mut t, &skipped);
        assert_eq!(t.passes.len(), 1);
    }

    #[test]
    fn check_023_what_passed_joins_the_tickets_passes() {
        let mut t = ticket("t", 41, "code");
        t.passes = (0..100).map(|i| passed_on(&format!("old{i}"), "x", "r0")).collect();
        t.passes[99] = passed_on("c1", "cargo test", "r0");
        let mut run = new_run(&checked_rail(vec![], None), 1.0);
        run.commit = Some("c1".into());
        let mut reused = step_in(CheckState::Passed, "cargo fmt");
        reused.from = Some("Building".into());
        run.steps = vec![
            step_in(CheckState::Passed, "cargo test"),
            reused,
            step_in(CheckState::Skipped, "cargo doc"),
            step_in(CheckState::Passed, "cargo clippy"),
        ];
        add_passes(&mut t, &run);
        let last: Vec<(&str, &str, &str)> = t.passes[98..]
            .iter()
            .map(|p| (p.commit.as_str(), p.text.as_str(), p.rail.as_str()))
            .collect();
        assert_eq!(last, [("c1", "cargo test", "code"), ("c1", "cargo clippy", "code")]);
        assert_eq!(t.passes.len(), 100, "the oldest went");
        assert_eq!(t.passes[0].commit, "old1");
        // Outside a git repository there's no commit to keep them by.
        let before = t.passes.clone();
        run.commit = None;
        add_passes(&mut t, &run);
        assert_eq!(t.passes, before);
    }

    #[test]
    fn check_015_keeps_a_commands_last_lines() {
        assert_eq!(tail("one\ntwo\n\n"), "one\ntwo");
        assert_eq!(tail("\u{1b}[1;31merror\u{1b}[0m: boom\r\n"), "error: boom");
        assert_eq!(tail("\u{1b}]0;title\u{7}ok\u{1b}]8;;x\u{1b}\\link"), "oklink");
        assert_eq!(tail("Compiling 1/3\rCompiling 2/3\rDone   \nnext"), "Done\nnext");
        let many: String = (1..=50).map(|i| format!("line {i}\n")).collect();
        let kept = tail(&many);
        assert_eq!(kept.lines().count(), TAIL_LINES);
        assert!(kept.starts_with("line 11\n") && kept.ends_with("line 50"));
        let wide: String = (0..40).map(|i| format!("{i}{}\n", "x".repeat(400))).collect();
        let kept = tail(&wide);
        assert!(kept.lines().all(|l| l.encode_utf16().count() <= TAIL_LINE_MAX));
        assert!(utf16_len(&kept) <= TAIL_MAX);
        assert!(
            kept.ends_with(&format!("39{}", "x".repeat(298))),
            "the newest lines stay"
        );
        assert_eq!(tail(""), "");
    }

    // ---- part E's words and marks ----

    fn run_of(steps: Vec<CheckStep>) -> CheckRun {
        CheckRun {
            rail: "code".into(),
            commit: None,
            at: 0.0,
            before: None,
            steps,
            ci: None,
            end: None,
            ended_at: None,
            fixing: false,
            waits_for_you: false,
        }
    }

    fn checking_on(run: CheckRun, id: &str, number: u32) -> BoardTicket {
        BoardTicket {
            status: TicketStatus::Checking,
            check_run: Some(run),
            ..ticket(id, number, "code")
        }
    }

    #[test]
    fn check_025_check_112_check_again_is_for_a_ticket_that_needs_you_after_its_checks() {
        let r = checked_rail(vec![command("0000000a", "cargo test")], None);
        let mut run = run_of(vec![step_in(CheckState::Failed, "cargo test")]);
        run.end = Some(CheckEnd::Failed);
        let mut t = BoardTicket {
            status: TicketStatus::NeedsYou,
            reason: Some("Checks failed: cargo test".into()),
            check_run: Some(run.clone()),
            ..ticket("t", 41, "code")
        };
        assert!(needs_you_after_checks(&t) && can_check_again(&t, Some(&r)));
        assert!(shows_bar(&t), "the bar stays while it needs you after them");
        // Its own rail, whose checks run.
        assert!(!can_check_again(&t, Some(&rail("code"))));
        assert!(!can_check_again(&t, None));
        // CHECK-046's words after a run that took too long.
        run.end = Some(CheckEnd::CiTooLong);
        run.ci = Some(CiWait::pending(0.0));
        t.check_run = Some(run.clone());
        t.reason = Some("CI took over 60 minutes".into());
        assert!(can_check_again(&t, Some(&r)));
        // Another reason, a passed run, or a run on another rail: no.
        t.reason = Some("Not done: it isn’t".into());
        assert!(!needs_you_after_checks(&t) && !shows_bar(&t));
        t.reason = Some("Checks couldn’t run: cargo test".into());
        run.end = Some(CheckEnd::Passed);
        t.check_run = Some(run.clone());
        assert!(!needs_you_after_checks(&t));
        run.end = Some(CheckEnd::CouldntRun);
        run.rail = "review".into();
        t.check_run = Some(run);
        assert!(!needs_you_after_checks(&t));
    }

    #[test]
    fn check_100_check_103_counting_and_ticking_lines() {
        let mut agent = RailCheck::new("0000000b", CheckKind::Agent, "It shows");
        agent.off = true;
        let mut checks = RailChecks {
            list: vec![command("0000000a", "cargo test"), agent],
            ci: true,
            ..RailChecks::default()
        };
        assert_eq!(ticked_on(&checks), 2, "the line ticked on and CI");
        checks = ticked(&checks, "0000000b");
        assert_eq!(ticked_on(&checks), 3);
        checks = ticked(&ticked(&checks, "0000000a"), "0000000b");
        checks.ci = false;
        assert_eq!(ticked_on(&checks), 0, "Checks off");
        assert_eq!(ticked(&checks, "gone"), checks);
    }

    #[test]
    fn check_109_the_bar_has_a_segment_a_check_then_ci() {
        let mut run = run_of(vec![
            step_in(CheckState::Passed, "cargo fmt"),
            step_in(CheckState::Running, "cargo test"),
            CheckStep::pending("0000000e", CheckStepKind::Agent, "It shows", "It shows"),
        ]);
        run.before = Some(step_in(CheckState::Passed, "Before"));
        assert_eq!(
            bar_states(&run),
            [CheckState::Passed, CheckState::Running, CheckState::Pending],
            "no segment for the Before line"
        );
        let mut ci = CiWait::pending(0.0);
        ci.prs.push(CiPr {
            url: "https://github.com/o/r/pull/93".into(),
            number: 93,
            commit: None,
            jobs: Vec::new(),
        });
        run.ci = Some(ci.clone());
        assert_eq!(bar_states(&run).last(), Some(&CheckState::Pending));
        ci.prs[0].jobs.push(nodus_domain::CiJob {
            name: "test".into(),
            state: CheckState::Running,
            ms: None,
            url: None,
            run: None,
            job: None,
            reran: false,
            tail: None,
        });
        run.ci = Some(ci.clone());
        assert_eq!(bar_states(&run).last(), Some(&CheckState::Running));
        for (state, seg) in [
            (CiState::Passed, CheckState::Passed),
            (CiState::Failed, CheckState::Failed),
            (CiState::TooLong, CheckState::Failed),
            (CiState::Skipped, CheckState::Skipped),
            (CiState::CouldntRun, CheckState::CouldntRun),
        ] {
            ci.state = state;
            run.ci = Some(ci.clone());
            assert_eq!(bar_states(&run).last(), Some(&seg), "{state:?}");
        }
        assert!(shows_bar(&checking_on(run.clone(), "t", 41)));
        let working = BoardTicket {
            status: TicketStatus::Working,
            ..checking_on(run, "t", 41)
        };
        assert!(!shows_bar(&working), "it goes when the ticket works again");
    }

    #[test]
    fn check_111_a_checking_tickets_state_line() {
        let min = 60_000.0;
        let pending = |label: &str| CheckStep::pending(label, CheckStepKind::Command, label, label);
        let mut run = run_of(vec![pending("cargo fmt"), pending("cargo test")]);
        run.before = Some(fixed_before("npm ci", ""));
        let mine = checking_on(run.clone(), "me", 41);
        // Nothing has started yet, and nobody else's run.
        assert_eq!(checking_line(&mine, [&mine], 0.0), "Checking · getting ready");
        // Another ticket's commands run: it waits its turn (CHECK-014).
        let mut theirs_run = run_of(vec![step_in(CheckState::Running, "cargo test")]);
        theirs_run.rail = "code".into();
        let theirs = checking_on(theirs_run, "them", 40);
        assert_eq!(
            checking_line(&mine, [&mine, &theirs], 0.0),
            "Checking · waiting for T-40’s checks"
        );
        // Its own Before line runs.
        run.before.as_mut().unwrap().state = CheckState::Running;
        let mine = checking_on(run.clone(), "me", 41);
        assert_eq!(checking_line(&mine, [&mine, &theirs], 0.0), "Checking · getting ready");
        // A command runs: its label, and which of those that run here.
        run.before.as_mut().unwrap().state = CheckState::Passed;
        run.steps[0].state = CheckState::Passed;
        run.steps[1].state = CheckState::Running;
        let mine = checking_on(run.clone(), "me", 41);
        assert_eq!(checking_line(&mine, [&mine], 0.0), "Checking · cargo test · 2 of 2");
        // Claude fixes the setup.
        run.fixing = true;
        let mine = checking_on(run.clone(), "me", 41);
        assert_eq!(checking_line(&mine, [&mine], 0.0), "Checking · fixing the setup");
        // Only CI is left: its label and the time since the run began.
        run.fixing = false;
        run.steps[1].state = CheckState::Passed;
        let mut ci = CiWait::pending(0.0);
        ci.prs.push(CiPr {
            url: "https://github.com/o/r/pull/93".into(),
            number: 93,
            commit: None,
            jobs: Vec::new(),
        });
        run.ci = Some(ci);
        let mine = checking_on(run.clone(), "me", 41);
        assert_eq!(
            checking_line(&mine, [&mine, &theirs], 12.0 * min),
            "Checking · CI on #93 · 12m"
        );
        run.ci = Some(CiWait::pending(0.0));
        let mine = checking_on(run, "me", 41);
        assert_eq!(checking_line(&mine, [&mine], 65_000.0), "Checking · CI · 1m 5s");
        // With no run on its rail yet, it's checking.
        let bare = BoardTicket {
            status: TicketStatus::Checking,
            ..ticket("b", 42, "code")
        };
        assert_eq!(checking_line(&bare, [&bare], 0.0), "Checking");
    }
}
