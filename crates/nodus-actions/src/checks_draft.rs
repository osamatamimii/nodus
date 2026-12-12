//! Claude choosing, adding, changing and fixing a rail's checks (spec 28,
//! part D, CHECK-080…CHECK-088): quick headless `claude -p` runs on Sonnet
//! that may only read the repository, as a rail's draft is (RAIL-182:
//! ACT-021…ACT-024's arguments, environment and 2-minute timeout), each
//! with its own schema and prompts. Answers are read leniently and clipped
//! to what a rail keeps (CHECK-081), with no ids: the board gives each
//! line the id of the rail's line with the same kind and text, or a new one.

use std::path::Path;

use nodus_domain::js::{slice_utf16, trim};
use nodus_domain::markdown::fenced;
use nodus_domain::{CheckKind, CheckState, CheckStep, CheckStepKind, RailCheck, RailChecks};
use nodus_platform::process::{Signal, SpawnError};
use nodus_platform::runner::{RunRequest, Runner};
use nodus_platform::{ClaudeNotFound, Env};
use serde_json::{Map, Value};

use crate::draft::{DRAFT_TIMEOUT, failure_reason, headless_args, read_output};
use crate::rail_draft::{first_line, text};

/// CHECK-080: one check, `K`, as each schema writes it out.
pub const CHECK_SCHEMA: &str = r#"{"type":"object","properties":{"kind":{"type":"string","enum":["command","agent"]},"name":{"type":"string"},"text":{"type":"string"},"ciOnly":{"type":"boolean"},"careful":{"type":"boolean"}},"required":["kind","name","text","ciOnly","careful"],"additionalProperties":false}"#;

/// CHECK-080: a rail's checks, `C`, with `K` written out in it.
pub const CHECKS_SCHEMA: &str = r#"{"type":"object","properties":{"before":{"type":"string"},"checks":{"type":"array","items":{"type":"object","properties":{"kind":{"type":"string","enum":["command","agent"]},"name":{"type":"string"},"text":{"type":"string"},"ciOnly":{"type":"boolean"},"careful":{"type":"boolean"}},"required":["kind","name","text","ciOnly","careful"],"additionalProperties":false}},"ci":{"type":"boolean"},"from":{"type":"string"}},"required":["before","checks","ci","from"],"additionalProperties":false}"#;

/// CHECK-085: `Add a check…`'s answer: the check, and the whole Before line.
pub const ADD_SCHEMA: &str = r#"{"type":"object","properties":{"check":{"type":"object","properties":{"kind":{"type":"string","enum":["command","agent"]},"name":{"type":"string"},"text":{"type":"string"},"ciOnly":{"type":"boolean"},"careful":{"type":"boolean"}},"required":["kind","name","text","ciOnly","careful"],"additionalProperties":false},"before":{"type":"string"}},"required":["check","before"],"additionalProperties":false}"#;

/// CHECK-088: the setup's fix: the commands that didn't pass for want of
/// setup, the new Before line, and why.
pub const FIX_SCHEMA: &str = r#"{"type":"object","properties":{"setup":{"type":"array","items":{"type":"string"}},"before":{"type":"string"},"why":{"type":"string"}},"required":["setup","before","why"],"additionalProperties":false}"#;

/// CHECK-084: the first paragraph every run but the fix starts with.
const ABOUT_CHECKS: &str = "You choose the checks for a rail on Nodus, a board of Claude Code sessions for one project. A rail is a work queue: a Claude Code session does each ticket on it in its own worktree and opens a pull request. Before a ticket counts as done, Nodus runs the rail's checks itself.";

/// CHECK-084: what a check is, as every run but the fix says it.
const CHECKS_LINE: &str = "- checks: each a command (a shell line run in the ticket's worktree, as the project really runs it, never a watch mode or anything that waits for input) or an agent (a sentence a fresh Claude judges by reading the changes and the pull request, for what no command can check; never whether the work does what the ticket asked, which its session reports itself), with name a short name for a command, such as cargo clippy, ciOnly for a command that only runs in CI, and careful for an agent check that needs a closer look.";

/// CHECK-084: `Write:` and its lines, after the first paragraph.
const WRITE_CHECKS: &str = "Write:
- before: one shell line that sets a fresh worktree up on this machine before the commands, such as installing packages or starting a database. Empty when nothing's needed, and never what only CI's machines need, such as installing a toolchain.
- checks: each a command (a shell line run in the ticket's worktree, as the project really runs it, never a watch mode or anything that waits for input) or an agent (a sentence a fresh Claude judges by reading the changes and the pull request, for what no command can check; never whether the work does what the ticket asked, which its session reports itself), with name a short name for a command, such as cargo clippy, ciOnly for a command that only runs in CI, and careful for an agent check that needs a closer look.
- ci: true when the repository runs CI on pull requests and this rail should wait for it.
- from: the files you read them from, in a few words.";

/// CHECK-084: the last paragraph of choosing a rail's checks.
const CHOOSE_WHAT_FITS: &str = "Choose what fits the rail's job: a rail that builds or fixes code runs the project's format, lint, build and test commands; a rail that reviews might only wait for CI, or have one agent check. Take the commands from CLAUDE.md, AGENTS.md, the CI workflows and the package scripts. Be quick: read only what you need.";

/// CHECK-085: what adding a check asks, after the first paragraph.
const ADD_ONE: &str = "The user wrote a check to add, in words. Write it as one check, as it should run in this repository, and the Before line, as it is unless the new check needs more set up.";

/// CHECK-086: what changing the checks asks, after the first paragraph.
const CHANGE_THEM: &str = "The user wrote how to change the rail's checks. Write them all as they should be: change only what the user asks for, and keep every other line as it is.";

/// CHECK-084: `Add checks`'s system prompt.
pub fn choose_system_prompt() -> String {
    format!("{ABOUT_CHECKS}\n\n{WRITE_CHECKS}\n\n{CHOOSE_WHAT_FITS}")
}

/// CHECK-085: `Add a check…`'s system prompt.
pub fn add_system_prompt() -> String {
    format!("{ABOUT_CHECKS}\n\n{ADD_ONE}\n\n{CHECKS_LINE}")
}

/// CHECK-086: `Change them…`'s system prompt.
pub fn change_system_prompt() -> String {
    format!("{ABOUT_CHECKS}\n\n{CHANGE_THEM}\n\n{WRITE_CHECKS}\n\n{CHOOSE_WHAT_FITS}")
}

/// CHECK-088: the setup's fix's system prompt (verbatim).
pub const FIX_SYSTEM_PROMPT: &str = "You fix the setup a rail on Nodus runs before its checks. Nodus runs a rail's checks itself in a ticket's worktree: first its Before line, one shell line that sets things up, then its commands. Some of them didn't pass. Decide which didn't pass because something they need isn't there (a database or another service that isn't running, a .env file, packages that aren't installed, a tool that isn't on the PATH) rather than because of the code. For those, write the Before line that sets it up, as one shell line that keeps what the current one does that's still needed.

Write:
- setup: the names of the commands that didn't pass for want of setup, as they're given. Empty when they failed because of the code.
- before: the whole new Before line; the current one when setup is empty.
- why: one sentence on what was missing.

You can read the repository (its README, CLAUDE.md, AGENTS.md, CI workflows, docker compose files, package scripts and .env examples) to see how it's set up, but be quick about it.";

/// CHECK-102: the most of the user's words that's sent.
pub const WORDS_MAX: usize = 300;
/// CHECK-088: the most of `why` that's kept.
pub const WHY_MAX: usize = 300;

/// What `Add checks` is asked with (CHECK-084): the rail's name, its line
/// as RAIL-180 writes it, and the names of the rails whose arrows lead
/// into and out of it.
#[derive(Debug, Clone, Copy)]
pub struct ChecksAsk<'a> {
    pub name: &'a str,
    pub line: &'a str,
    pub from: &'a [String],
    pub to: &'a [String],
}

/// Which of part D's runs failed, for its words (CHECK-087).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksRun {
    /// `Add checks` (CHECK-084).
    Choose,
    /// `Add a check…` and `Change them…` (CHECK-085, CHECK-086).
    Change,
    /// The setup's fix (CHECK-088), which says nothing.
    Fix,
}

/// Why one of part D's runs failed (CHECK-087).
#[derive(Debug, thiserror::Error)]
pub enum ChecksError {
    /// ACT-020.
    #[error(transparent)]
    NoClaude(#[from] ClaudeNotFound),
    /// ACT-024.
    #[error("It took too long")]
    TookTooLong,
    /// ACT-025: `spawn <path> ENOENT` and the like.
    #[error(transparent)]
    Spawn(#[from] SpawnError),
    /// ACT-027: Claude's own reason, its last words on stderr, or its exit code.
    #[error("{0}")]
    Failed(String),
    /// CHECK-085: an answer with no check, or one with no text.
    #[error("Claude’s answer wasn’t a check")]
    NotACheck,
}

impl ChecksError {
    /// CHECK-087: what the board's toast says: Claude's failures after
    /// `Claude couldn’t choose checks: ` (`Claude couldn’t change the
    /// checks: `), a run that took too long as `Choosing checks took too
    /// long` (`Changing the checks took too long`), the rest as they are.
    pub fn message(&self, run: ChecksRun) -> String {
        let (couldnt, too_long) = match run {
            ChecksRun::Choose => ("Claude couldn’t choose checks", "Choosing checks took too long"),
            ChecksRun::Change => ("Claude couldn’t change the checks", "Changing the checks took too long"),
            ChecksRun::Fix => ("Claude couldn’t fix the setup", "Fixing the setup took too long"),
        };
        match self {
            Self::TookTooLong => too_long.to_owned(),
            Self::NotACheck => self.to_string(),
            Self::NoClaude(_) | Self::Spawn(_) | Self::Failed(_) => format!("{couldnt}: {self}"),
        }
    }
}

/// CHECK-084: `Add checks`'s prompt: the rail's name, its line, and where
/// its tickets come from and go.
pub fn choose_prompt(ask: &ChecksAsk<'_>) -> String {
    let mut prompt = format!("Choose the checks for the rail “{}”.\n\n{}", ask.name, ask.line);
    if !ask.from.is_empty() {
        prompt.push_str(&format!("\nIts tickets come from: {}.", ask.from.join(", ")));
    }
    if !ask.to.is_empty() {
        prompt.push_str(&format!("\nIts arrows lead to: {}.", ask.to.join(", ")));
    }
    prompt
}

/// CHECK-085: a rail's checks as `Add a check…` and `Change them…` tell
/// Claude about them: `Its checks now:` and a line each, `Before: <line>`
/// with one, and whether it waits for CI. `Its checks now: none.` with
/// none.
pub fn checks_now(checks: Option<&RailChecks>) -> String {
    let Some(checks) = checks.filter(|c| c.any() || c.before.is_some()) else {
        return "Its checks now: none.".to_owned();
    };
    let mut out = String::from("Its checks now:");
    for check in &checks.list {
        let kind = match (check.kind, check.ci_only, check.careful) {
            (CheckKind::Command, true, _) => "command, CI only",
            (CheckKind::Command, false, _) => "command",
            (CheckKind::Agent, _, true) => "agent, careful",
            (CheckKind::Agent, _, false) => "agent",
        };
        out.push_str(&format!("\n- {kind}: {}", check.text));
    }
    if let Some(before) = checks.before.as_deref().filter(|b| !b.is_empty()) {
        out.push_str(&format!("\nBefore: {before}"));
    }
    out.push_str(if checks.ci {
        "\nIt waits for CI on the pull request."
    } else {
        "\nIt doesn’t wait for CI."
    });
    out
}

/// CHECK-085, CHECK-086: the prompt of `Add a check…` (`add`) or `Change
/// them…`, with the user's words and the rail's checks as they are.
pub fn change_prompt(name: &str, words: &str, checks: Option<&RailChecks>, add: bool) -> String {
    let ask = if add {
        format!("Add a check to the rail “{name}”. The user wrote:")
    } else {
        format!("Change the checks of the rail “{name}”. The user wrote:")
    };
    format!("{ask}\n\n{words}\n\n{}", checks_now(checks))
}

/// CHECK-088: what the setup's fix hears of a step that didn't pass, as a
/// block: how it ended and its last lines. None for a command that never
/// ran because the Before line failed.
fn fix_block(step: &CheckStep) -> Option<String> {
    let ended = match (step.state, step.exit) {
        (CheckState::Failed, Some(exit)) => format!("failed with exit code {exit}"),
        (CheckState::Failed, None) => "was stopped after 20 minutes".to_owned(),
        (CheckState::CouldntRun, Some(exit)) => format!("couldn’t start (exit code {exit})"),
        (CheckState::CouldntRun, None) if step.tail.is_some() => "couldn’t start".to_owned(),
        _ => return None,
    };
    let what = match step.kind {
        CheckStepKind::Before => format!("The Before line {ended}."),
        _ => format!("{}: `{}` {ended}.", step.label, step.text),
    };
    Some(match step.tail.as_deref().filter(|t| !trim(t).is_empty()) {
        Some(tail) => format!("{what} Its last lines:\n{}", fenced(tail)),
        None => format!("{what} It printed nothing."),
    })
}

/// CHECK-088: the setup's fix's prompt: the rail's name and Before line,
/// then a block each for the Before step and the commands that didn't pass.
pub fn fix_prompt(name: &str, before: Option<&str>, steps: &[&CheckStep]) -> String {
    let mut prompt = match before.map(trim).filter(|b| !b.is_empty()) {
        Some(before) => format!("The rail “{name}”. Its Before line: {before}"),
        None => format!("The rail “{name}”. It has no Before line."),
    };
    for block in steps.iter().filter_map(|s| fix_block(s)) {
        prompt.push_str("\n\n");
        prompt.push_str(&block);
    }
    prompt
}

/// CHECK-084: `Add checks`'s `claude` arguments.
pub fn choose_args(ask: &ChecksAsk<'_>) -> Vec<String> {
    headless_args(CHECKS_SCHEMA, &choose_system_prompt(), &choose_prompt(ask))
}

/// CHECK-085, CHECK-086: `Add a check…`'s (`add`) or `Change them…`'s
/// `claude` arguments.
pub fn change_args(name: &str, words: &str, checks: Option<&RailChecks>, add: bool) -> Vec<String> {
    let prompt = change_prompt(name, words, checks, add);
    if add {
        headless_args(ADD_SCHEMA, &add_system_prompt(), &prompt)
    } else {
        headless_args(CHECKS_SCHEMA, &change_system_prompt(), &prompt)
    }
}

/// CHECK-088: the setup's fix's `claude` arguments.
pub fn fix_args(name: &str, before: Option<&str>, steps: &[&CheckStep]) -> Vec<String> {
    headless_args(FIX_SCHEMA, FIX_SYSTEM_PROMPT, &fix_prompt(name, before, steps))
}

/// CHECK-081: one check of an answer, read leniently: `agent` or else a
/// command; its text's first line, cut; a name for a command only;
/// `ciOnly` only on a command and `careful` only on an agent check, each
/// only when `true`. None when it isn't an object or has no text.
pub fn check_of(value: &Value) -> Option<RailCheck> {
    let fields = value.as_object()?;
    let kind = match text(fields, "kind") {
        "agent" => CheckKind::Agent,
        _ => CheckKind::Command,
    };
    let max = match kind {
        CheckKind::Command => RailCheck::COMMAND_MAX,
        CheckKind::Agent => RailCheck::AGENT_MAX,
    };
    let check_text = first_line(text(fields, "text"), max);
    if check_text.is_empty() {
        return None;
    }
    let command = kind == CheckKind::Command;
    let yes = |key: &str| fields.get(key) == Some(&Value::Bool(true));
    let mut check = RailCheck::new("", kind, &check_text);
    check.name = Some(first_line(text(fields, "name"), RailCheck::NAME_MAX)).filter(|n| command && !n.is_empty());
    check.ci_only = command && yes("ciOnly");
    check.careful = !command && yes("careful");
    Some(check)
}

/// A line's first line with words, or none.
fn line(fields: &Map<String, Value>, key: &str, max: usize) -> Option<String> {
    Some(first_line(text(fields, key), max)).filter(|l| !l.is_empty())
}

/// CHECK-081: a rail's checks from an answer (`C`), read leniently: each
/// check as [`check_of`] reads it, the same kind and text twice keeping the
/// first, the first 20; `before` and `from` their first lines; `ci` only
/// when `true`, and `true` when a command is CI's only.
pub fn checks_of(answer: &Map<String, Value>) -> RailChecks {
    let mut list: Vec<RailCheck> = Vec::new();
    for check in answer
        .get("checks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(check_of)
    {
        if list.len() == RailChecks::MAX {
            break;
        }
        if !list.iter().any(|l| l.kind == check.kind && l.text == check.text) {
            list.push(check);
        }
    }
    RailChecks {
        ci: answer.get("ci") == Some(&Value::Bool(true)) || list.iter().any(|c| c.ci_only),
        before: line(answer, "before", RailChecks::BEFORE_MAX),
        from: line(answer, "from", RailChecks::FROM_MAX),
        list,
        // CHECK-141: the board makes Claude's lines wait as it takes them.
        before_waiting: false,
        extra: Map::new(),
    }
}

/// CHECK-085: what `Add a check…` gave: the check, and the whole Before
/// line (none when empty).
#[derive(Debug, Clone, PartialEq)]
pub struct AddedCheck {
    pub check: RailCheck,
    pub before: Option<String>,
}

/// CHECK-088: what the setup's fix gave: the names of the commands that
/// didn't pass for want of setup, the whole new Before line (none when
/// empty), and what was missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFix {
    pub setup: Vec<String>,
    pub before: Option<String>,
    pub why: String,
}

/// ACT-026, ACT-027: the answer `claude -p --output-format json` printed,
/// or why there's none.
fn answer(stdout: &str, stderr: &str, code: Option<i32>) -> Result<Map<String, Value>, ChecksError> {
    let (object, answer) = read_output(stdout);
    answer.ok_or_else(|| ChecksError::Failed(failure_reason(object.as_ref(), stderr, code)))
}

/// CHECK-084, CHECK-086: a rail's checks from what Claude printed.
pub fn read_checks(stdout: &str, stderr: &str, code: Option<i32>) -> Result<RailChecks, ChecksError> {
    answer(stdout, stderr, code).map(|a| checks_of(&a))
}

/// CHECK-085: the check to add from what Claude printed; an answer with no
/// check, or one with no text, isn't a check.
pub fn read_added(stdout: &str, stderr: &str, code: Option<i32>) -> Result<AddedCheck, ChecksError> {
    let answer = answer(stdout, stderr, code)?;
    let check = answer.get("check").and_then(check_of).ok_or(ChecksError::NotACheck)?;
    Ok(AddedCheck {
        check,
        before: line(&answer, "before", RailChecks::BEFORE_MAX),
    })
}

/// CHECK-088: the setup's fix from what Claude printed: `setup`'s names
/// trimmed, those with none left out; `before` and `why` their first lines.
pub fn read_fix(stdout: &str, stderr: &str, code: Option<i32>) -> Result<SetupFix, ChecksError> {
    let answer = answer(stdout, stderr, code)?;
    let setup = answer
        .get("setup")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(SetupFix {
        setup,
        before: line(&answer, "before", RailChecks::BEFORE_MAX),
        why: slice_utf16(&first_line(text(&answer, "why"), WHY_MAX), 0, WHY_MAX),
    })
}

/// A run of part D in `dir` with the user's `claude`, run through `runner`
/// (on a server, its host's: 18 SRV-232): stdin closed, SIGKILL at the
/// 2-minute timeout (ACT-023, ACT-024). What it printed and how it ended.
async fn run(
    runner: &dyn Runner,
    env: &Env,
    dir: &Path,
    args: Vec<String>,
) -> Result<(String, String, Option<i32>), ChecksError> {
    let claude = runner.claude(env).map_err(|_| ClaudeNotFound)?;
    let request = RunRequest::new(claude)
        .args(args)
        .cwd(dir)
        .env(env.spawn_env())
        .timeout(DRAFT_TIMEOUT)
        .kill_signal(Signal::KILL);
    let output = runner.run(request).await?;
    if output.timed_out {
        return Err(ChecksError::TookTooLong);
    }
    Ok((output.stdout_text(), output.stderr_text(), output.code()))
}

/// `rails:draft-checks` (CHECK-084): Claude chooses a rail's checks in the
/// project's folder.
pub async fn choose_checks(
    runner: &dyn Runner,
    env: &Env,
    repo_path: &Path,
    ask: &ChecksAsk<'_>,
) -> Result<RailChecks, ChecksError> {
    let (stdout, stderr, code) = run(runner, env, repo_path, choose_args(ask)).await?;
    read_checks(&stdout, &stderr, code)
}

/// `rails:change-checks` with `add` (CHECK-085): the check the user's words
/// make, and the Before line it needs, in the project's folder.
pub async fn add_check(
    runner: &dyn Runner,
    env: &Env,
    repo_path: &Path,
    name: &str,
    words: &str,
    checks: Option<&RailChecks>,
) -> Result<AddedCheck, ChecksError> {
    let (stdout, stderr, code) = run(runner, env, repo_path, change_args(name, words, checks, true)).await?;
    read_added(&stdout, &stderr, code)
}

/// `rails:change-checks` (CHECK-086): the rail's checks as the user's words
/// change them, in the project's folder.
pub async fn change_checks(
    runner: &dyn Runner,
    env: &Env,
    repo_path: &Path,
    name: &str,
    words: &str,
    checks: Option<&RailChecks>,
) -> Result<RailChecks, ChecksError> {
    let (stdout, stderr, code) = run(runner, env, repo_path, change_args(name, words, checks, false)).await?;
    read_checks(&stdout, &stderr, code)
}

/// CHECK-088: Claude reads the steps that didn't pass and the repository,
/// in the ticket's worktree, and fixes the rail's Before line.
pub async fn fix_setup(
    runner: &dyn Runner,
    env: &Env,
    dir: &Path,
    name: &str,
    before: Option<&str>,
    steps: &[&CheckStep],
) -> Result<SetupFix, ChecksError> {
    let (stdout, stderr, code) = run(runner, env, dir, fix_args(name, before, steps)).await?;
    read_fix(&stdout, &stderr, code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn check_080_writes_each_schema_out_with_no_ref() {
        let one: Value = serde_json::from_str(CHECK_SCHEMA).unwrap();
        assert_eq!(nodus_domain::json::to_string(&one).unwrap(), CHECK_SCHEMA);
        assert_eq!(one["required"], json!(["kind", "name", "text", "ciOnly", "careful"]));
        assert_eq!(one["properties"]["kind"]["enum"], json!(["command", "agent"]));
        let all: Value = serde_json::from_str(CHECKS_SCHEMA).unwrap();
        assert_eq!(nodus_domain::json::to_string(&all).unwrap(), CHECKS_SCHEMA);
        assert_eq!(all["required"], json!(["before", "checks", "ci", "from"]));
        assert_eq!(all["properties"]["checks"], json!({ "type": "array", "items": one }));
        let add: Value = serde_json::from_str(ADD_SCHEMA).unwrap();
        assert_eq!(nodus_domain::json::to_string(&add).unwrap(), ADD_SCHEMA);
        assert_eq!(add["properties"]["check"], one);
        assert_eq!(add["required"], json!(["check", "before"]));
        let fix: Value = serde_json::from_str(FIX_SCHEMA).unwrap();
        assert_eq!(nodus_domain::json::to_string(&fix).unwrap(), FIX_SCHEMA);
        assert_eq!(fix["required"], json!(["setup", "before", "why"]));
        for schema in [CHECK_SCHEMA, CHECKS_SCHEMA, ADD_SCHEMA, FIX_SCHEMA] {
            assert!(!schema.contains("$ref"));
        }
    }

    #[test]
    fn check_084_check_086_tell_claude_what_checks_are() {
        let choose = choose_system_prompt();
        assert!(choose.starts_with(
            "You choose the checks for a rail on Nodus, a board of Claude Code sessions for one project. A rail is a work queue: a Claude Code session does each ticket on it in its own worktree and opens a pull request. Before a ticket counts as done, Nodus runs the rail's checks itself.\n\nWrite:\n- before: one shell line that sets a fresh worktree up on this machine before the commands,"
        ));
        assert!(choose.contains("\n- ci: true when the repository runs CI on pull requests and this rail should wait for it.\n- from: the files you read them from, in a few words.\n\nChoose what fits the rail's job:"));
        assert!(choose.ends_with("Take the commands from CLAUDE.md, AGENTS.md, the CI workflows and the package scripts. Be quick: read only what you need."));
        assert_eq!(choose.matches("\n\n").count(), 2);
        assert_eq!(choose.matches("\n- ").count(), 4);
        let add = add_system_prompt();
        assert!(add.starts_with(ABOUT_CHECKS));
        assert!(add.contains("\n\nThe user wrote a check to add, in words. Write it as one check, as it should run in this repository, and the Before line, as it is unless the new check needs more set up.\n\n- checks: each a command"));
        assert!(add.ends_with("careful for an agent check that needs a closer look."));
        let change = change_system_prompt();
        assert!(change.starts_with(&format!("{ABOUT_CHECKS}\n\nThe user wrote how to change the rail's checks. Write them all as they should be: change only what the user asks for, and keep every other line as it is.\n\nWrite:\n")));
        assert!(change.ends_with(CHOOSE_WHAT_FITS));
        assert!(WRITE_CHECKS.contains(CHECKS_LINE));
    }

    #[test]
    fn check_084_asks_about_the_rail_and_its_arrows() {
        let line = "- Building: a fresh session for each ticket, 2 at a time, simple. Job: Build it.";
        let alone = ChecksAsk {
            name: "Building",
            line,
            from: &[],
            to: &[],
        };
        assert_eq!(
            choose_prompt(&alone),
            format!("Choose the checks for the rail “Building”.\n\n{line}")
        );
        let beside = ChecksAsk {
            from: &["Ideas".to_owned()],
            to: &["Review".to_owned(), "Release".to_owned()],
            ..alone
        };
        assert_eq!(
            choose_prompt(&beside),
            format!(
                "Choose the checks for the rail “Building”.\n\n{line}\nIts tickets come from: Ideas.\nIts arrows lead to: Review, Release."
            )
        );
        // ACT-021: a rail draft's arguments, with the checks' schema and prompts.
        let args = choose_args(&alone);
        assert_eq!(&args[..3], ["-p", "--model", "sonnet"]);
        assert_eq!(args[14], CHECKS_SCHEMA);
        assert_eq!(args[18], choose_system_prompt());
        assert_eq!(args[19], choose_prompt(&alone));
        assert_eq!(args.len(), 20);
    }

    fn rail_checks() -> RailChecks {
        let mut ci_only = RailCheck::new("0000000c", CheckKind::Command, "npm run e2e");
        ci_only.ci_only = true;
        let mut careful = RailCheck::new(
            "0000000d",
            CheckKind::Agent,
            "The PR shows the change in light and dark",
        );
        careful.careful = true;
        RailChecks {
            list: vec![
                RailCheck::new("0000000a", CheckKind::Command, "npm test"),
                ci_only,
                RailCheck::new("0000000b", CheckKind::Agent, "The changelog says what changed"),
                careful,
            ],
            before: Some("npm ci".into()),
            ci: true,
            from: Some("package.json".into()),
            before_waiting: false,
            extra: Map::new(),
        }
    }

    #[test]
    fn check_085_check_086_ask_with_the_words_and_the_checks_now() {
        let checks = rail_checks();
        assert_eq!(
            change_prompt("Building", "lint it too", Some(&checks), true),
            "Add a check to the rail “Building”. The user wrote:\n\nlint it too\n\nIts checks now:\n\
             - command: npm test\n\
             - command, CI only: npm run e2e\n\
             - agent: The changelog says what changed\n\
             - agent, careful: The PR shows the change in light and dark\n\
             Before: npm ci\n\
             It waits for CI on the pull request."
        );
        assert_eq!(
            change_prompt("Building", "drop the agent checks", None, false),
            "Change the checks of the rail “Building”. The user wrote:\n\ndrop the agent checks\n\nIts checks now: none."
        );
        let mut no_ci = checks.clone();
        (no_ci.ci, no_ci.before, no_ci.list) = (false, None, no_ci.list[..1].to_vec());
        assert_eq!(
            checks_now(Some(&no_ci)),
            "Its checks now:\n- command: npm test\nIt doesn’t wait for CI."
        );
        let add = change_args("Building", "x", Some(&checks), true);
        assert_eq!((add[14].as_str(), &add[18]), (ADD_SCHEMA, &add_system_prompt()));
        let change = change_args("Building", "x", Some(&checks), false);
        assert_eq!(
            (change[14].as_str(), &change[18]),
            (CHECKS_SCHEMA, &change_system_prompt())
        );
    }

    fn step(
        kind: CheckStepKind,
        label: &str,
        text: &str,
        state: CheckState,
        exit: Option<i32>,
        tail: &str,
    ) -> CheckStep {
        CheckStep {
            state,
            exit,
            tail: Some(tail.to_owned()).filter(|t| !t.is_empty()),
            ..CheckStep::pending("0000000a", kind, label, text)
        }
    }

    #[test]
    fn check_088_tells_the_fix_what_didnt_pass() {
        let before = step(
            CheckStepKind::Before,
            "Before",
            "npm ci",
            CheckState::Failed,
            Some(1),
            "npm ERR! x",
        );
        let lint = step(
            CheckStepKind::Command,
            "npm run lint",
            "npm run lint",
            CheckState::CouldntRun,
            None,
            "",
        );
        assert_eq!(
            fix_prompt("Building", Some("npm ci"), &[&before, &lint]),
            "The rail “Building”. Its Before line: npm ci\n\nThe Before line failed with exit code 1. Its last lines:\n```\nnpm ERR! x\n```"
        );
        let test = step(
            CheckStepKind::Command,
            "npm test",
            "npm test",
            CheckState::Failed,
            Some(1),
            "Error: connect ECONNREFUSED 127.0.0.1:5432",
        );
        let missing = step(
            CheckStepKind::Command,
            "cargo nextest",
            "cargo nextest run",
            CheckState::CouldntRun,
            Some(127),
            "error: no such command: `nextest`",
        );
        let stopped = step(
            CheckStepKind::Command,
            "e2e",
            "npm run e2e",
            CheckState::Failed,
            None,
            "",
        );
        let unstarted = step(
            CheckStepKind::Command,
            "x",
            "x",
            CheckState::CouldntRun,
            None,
            "spawn /bin/sh ENOENT",
        );
        assert_eq!(
            fix_prompt("Building", None, &[&test, &missing, &stopped, &unstarted]),
            "The rail “Building”. It has no Before line.\n\n\
             npm test: `npm test` failed with exit code 1. Its last lines:\n```\nError: connect ECONNREFUSED 127.0.0.1:5432\n```\n\n\
             cargo nextest: `cargo nextest run` couldn’t start (exit code 127). Its last lines:\n```\nerror: no such command: `nextest`\n```\n\n\
             e2e: `npm run e2e` was stopped after 20 minutes. It printed nothing.\n\n\
             x: `x` couldn’t start. Its last lines:\n```\nspawn /bin/sh ENOENT\n```"
        );
        let args = fix_args("Building", None, &[&test]);
        assert_eq!((args[14].as_str(), args[18].as_str()), (FIX_SCHEMA, FIX_SYSTEM_PROMPT));
        assert!(
            FIX_SYSTEM_PROMPT
                .ends_with("package scripts and .env examples) to see how it's set up, but be quick about it.")
        );
        assert_eq!(FIX_SYSTEM_PROMPT.matches("\n\n").count(), 2);
    }

    #[allow(clippy::needless_pass_by_value)] // Called with `json!` values.
    fn answer_of(value: Value) -> String {
        json!({ "type": "result", "is_error": false, "result": "", "structured_output": value }).to_string()
    }

    #[test]
    fn check_081_reads_checks_leniently() {
        let checks = read_checks(
            &answer_of(json!({
                "before": " npm ci \n second",
                "checks": [
                    { "kind": "command", "name": " npm test ", "text": " npm test \n more", "ciOnly": false, "careful": true },
                    { "kind": "robot", "name": "", "text": "npm run e2e", "ciOnly": true, "careful": false },
                    { "kind": "agent", "name": "ignored", "text": "The PR has a picture", "ciOnly": true, "careful": true },
                    { "kind": "agent", "text": "   " },
                    { "kind": "command", "name": "again", "text": "npm test" },
                    "npm run lint",
                ],
                "ci": false,
                "from": "package.json and .github/workflows/ci.yml\nmore",
            })),
            "",
            Some(0),
        )
        .unwrap();
        let lines: Vec<(CheckKind, &str, Option<&str>, bool, bool)> = checks
            .list
            .iter()
            .map(|c| (c.kind, c.text.as_str(), c.name.as_deref(), c.ci_only, c.careful))
            .collect();
        assert_eq!(
            lines,
            [
                (CheckKind::Command, "npm test", Some("npm test"), false, false),
                (CheckKind::Command, "npm run e2e", None, true, false),
                (CheckKind::Agent, "The PR has a picture", None, false, true),
            ]
        );
        assert!(checks.list.iter().all(|c| c.id.is_empty()));
        // A command CI runs makes the rail wait for CI.
        assert!(checks.ci);
        assert_eq!(checks.before.as_deref(), Some("npm ci"));
        assert_eq!(
            checks.from.as_deref(),
            Some("package.json and .github/workflows/ci.yml")
        );
        // At most 20, and nothing at all is no checks.
        let many: Vec<Value> = (0..25)
            .map(|i| json!({ "kind": "command", "text": format!("c{i}") }))
            .collect();
        let checks = read_checks(&answer_of(json!({ "checks": many, "ci": "true" })), "", Some(0)).unwrap();
        assert_eq!((checks.list.len(), checks.ci), (20, false));
        let none = read_checks(&answer_of(json!({ "before": "", "from": " " })), "", Some(0)).unwrap();
        assert!(!none.any() && none.before.is_none() && none.from.is_none());
    }

    #[test]
    fn check_085_reads_the_check_to_add() {
        let added = read_added(
            &answer_of(json!({
                "check": { "kind": "agent", "name": "", "text": "The PR shows the change in light and dark", "ciOnly": false, "careful": true },
                "before": "npm ci",
            })),
            "",
            Some(0),
        )
        .unwrap();
        assert_eq!(
            (added.check.kind, added.check.careful, added.before.as_deref()),
            (CheckKind::Agent, true, Some("npm ci"))
        );
        for answer in [
            json!({ "before": "" }),
            json!({ "check": { "kind": "command", "text": " " }, "before": "" }),
            json!({ "check": "npm run lint", "before": "" }),
        ] {
            let err = read_added(&answer_of(answer.clone()), "", Some(0)).unwrap_err();
            assert_eq!(
                err.message(ChecksRun::Change),
                "Claude’s answer wasn’t a check",
                "{answer}"
            );
        }
    }

    #[test]
    fn check_088_reads_the_fix() {
        let fix = read_fix(
            &answer_of(json!({
                "setup": [" npm test ", "", 3, "e2e"],
                "before": "docker compose up -d postgres && npm ci\nmore",
                "why": "Postgres wasn't running.\nIt needs it.",
            })),
            "",
            Some(0),
        )
        .unwrap();
        assert_eq!(
            fix,
            SetupFix {
                setup: vec!["npm test".into(), "e2e".into()],
                before: Some("docker compose up -d postgres && npm ci".into()),
                why: "Postgres wasn't running.".into(),
            }
        );
        let fix = read_fix(&answer_of(json!({})), "", Some(0)).unwrap();
        assert!(fix.setup.is_empty() && fix.before.is_none() && fix.why.is_empty());
    }

    /// Runs here, as the app does, printing what each `claude -p` printed
    /// but its answer: its turns, time and cost.
    struct Printing;

    impl Runner for Printing {
        #[allow(clippy::print_stderr)] // A manual check says what it found.
        fn run(
            &self,
            request: RunRequest,
        ) -> nodus_platform::runner::BoxFuture<Result<nodus_platform::process::Output, SpawnError>> {
            let running = nodus_platform::runner::LocalRunner.run(request);
            Box::pin(async move {
                let out = running.await;
                if let Ok(out) = &out {
                    let printed: Value = serde_json::from_str(&out.stdout_text()).unwrap_or_default();
                    eprintln!(
                        "  ({} turns, {:.0}s, ${:.2})",
                        printed["num_turns"],
                        printed["duration_ms"].as_f64().unwrap_or_default() / 1000.0,
                        printed["total_cost_usd"].as_f64().unwrap_or_default()
                    );
                }
                out
            })
        }

        fn claude(&self, env: &Env) -> Result<nodus_platform::runner::Program, ClaudeNotFound> {
            nodus_platform::runner::LocalRunner.claude(env)
        }
    }

    /// The live recipe (CHECK-083, CHECK-084), run by hand: your `claude`
    /// drafts a rail that builds each ticket and one that reviews pull
    /// requests, on this repository (or `NODUS_DRAFT_DIR`), and chooses
    /// checks for a Building rail, printing the checks it gave each:
    ///
    /// `cargo test -p nodus-actions --lib a_real_claude_drafts_checks -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "runs your claude -p, with your account"]
    #[allow(clippy::print_stderr)] // A manual check says what it found.
    async fn a_real_claude_drafts_checks() {
        let dir = std::env::var("NODUS_DRAFT_DIR").map_or_else(
            |_| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .canonicalize()
                    .unwrap()
            },
            std::path::PathBuf::from,
        );
        let env = Env::init().await;
        let show = |checks: Option<&RailChecks>| match checks {
            None => "  no checks".to_owned(),
            Some(c) => {
                let mut out = format!(
                    "  before: {:?}, ci: {}, from: {:?}",
                    c.before.as_deref().unwrap_or_default(),
                    c.ci,
                    c.from.as_deref().unwrap_or_default()
                );
                for line in &c.list {
                    let marks = [(line.ci_only, " (CI only)"), (line.careful, " (careful)")];
                    let marks: String = marks.iter().filter(|(on, _)| *on).map(|(_, m)| *m).collect();
                    out.push_str(&format!("\n  - {}: {}{marks}", line.label(), line.text));
                }
                out
            }
        };
        for sentence in [
            "Build each ticket: write the code and its tests, then open a pull request.",
            "Review each pull request, and approve it or ask for changes.",
        ] {
            let ask = crate::RailAsk {
                name: "Rail",
                rails: &[],
                from: &[],
                to: &[],
            };
            eprintln!("rails:draft-rail “{sentence}”");
            match crate::draft_rail(&Printing, &env, &dir, &ask, sentence).await {
                Ok(draft) => {
                    for rail in std::iter::once(&draft.rail).chain(&draft.more) {
                        eprintln!("{}: {}\n{}", rail.name, rail.does, show(rail.checks.as_ref()));
                    }
                }
                Err(err) => eprintln!("  {}", err.message()),
            }
        }
        let line = "- Building: a fresh session for each ticket, 2 at a time, simple. Job: Build what the ticket says, with tests, and open a pull request.";
        let ask = ChecksAsk {
            name: "Building",
            line,
            from: &[],
            to: &[],
        };
        eprintln!("rails:draft-checks “Building”");
        match choose_checks(&Printing, &env, &dir, &ask).await {
            Ok(checks) => eprintln!("{}", show(Some(&checks))),
            Err(err) => eprintln!("  {}", err.message(ChecksRun::Choose)),
        }
    }

    #[test]
    fn check_087_says_why_a_run_failed() {
        let failed = read_checks(r#"{"is_error":true,"result":"Not logged in"}"#, "", Some(1)).unwrap_err();
        assert_eq!(
            failed.message(ChecksRun::Choose),
            "Claude couldn’t choose checks: Not logged in"
        );
        assert_eq!(
            failed.message(ChecksRun::Change),
            "Claude couldn’t change the checks: Not logged in"
        );
        let silent = read_checks("not json", "", Some(2)).unwrap_err();
        assert_eq!(
            silent.message(ChecksRun::Choose),
            "Claude couldn’t choose checks: claude exited with code 2"
        );
        assert_eq!(
            ChecksError::TookTooLong.message(ChecksRun::Choose),
            "Choosing checks took too long"
        );
        assert_eq!(
            ChecksError::TookTooLong.message(ChecksRun::Change),
            "Changing the checks took too long"
        );
        assert_eq!(
            ChecksError::NoClaude(ClaudeNotFound).message(ChecksRun::Choose),
            format!("Claude couldn’t choose checks: {ClaudeNotFound}")
        );
    }
}
