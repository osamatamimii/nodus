//! Rails (spec 23): work queues on the board that run tickets. A rail's
//! record and its tickets' sit on the board (`rails`, `tickets`); how a
//! session works for one is kept with the fields this version doesn't know
//! (`rail`, `ticket` in `extra`), as `inside` is (COORD-002).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::board::{BoardNode, Rect};
use crate::coordinator::ReportDay;
use crate::hosted::{read, write};

string_enum! {
    /// A rail that only follows its rules, or one with a brain (RAIL-001).
    pub enum RailMode {
        Simple = "simple",
        Brain = "brain",
    }
}

string_enum! {
    /// What works a rail's tickets (RAIL-060, RAIL-068, RAIL-069): a fresh
    /// session for each, one session taking them in turn, or none at all.
    pub enum RailProcessor {
        Fresh = "fresh",
        Session = "session",
        None = "none",
    }
}

string_enum! {
    /// Who paused a rail (RAIL-090, RAIL-094).
    pub enum PauseWhy {
        You = "you",
        Limit = "limit",
    }
}

string_enum! {
    /// What a brain hears about its rail's tickets (RAIL-124).
    pub enum RailEventKind {
        Arrived = "arrived",
        Done = "done",
        Failed = "failed",
        NeedsYou = "needsYou",
    }
}

string_enum! {
    /// Where a ticket stands on its rail (TICKET-001). `checking`: its
    /// session reported it done, and Nodus runs its rail's checks (28
    /// CHECK-005).
    pub enum TicketStatus {
        Waiting = "waiting",
        Working = "working",
        Done = "done",
        NeedsYou = "needsYou",
        Checking = "checking",
    }
}

string_enum! {
    /// Where a ticket came from (TICKET-001).
    pub enum TicketSourceKind {
        You = "you",
        Note = "note",
        Session = "session",
        Rail = "rail",
        /// Made in a view from its page (TICKET-051).
        View = "view",
    }
}

string_enum! {
    /// What a link from a rail to another rail does with a finished ticket
    /// (RAIL-004, RAIL-101).
    pub enum Transfer {
        Move = "move",
        Copy = "copy",
    }
}

/// Why a rail is paused, and till when (RAIL-001).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RailPause {
    pub why: PauseWhy,
    /// When the usage limit resets (ms); only for `limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<f64>,
}

/// Something a rail's brain hasn't been told yet (RAIL-124).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailEvent {
    pub at: f64,
    pub ticket_id: String,
    pub kind: RailEventKind,
    pub text: String,
}

/// A rail on the board (RAIL-001): a work queue that runs tickets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardRail {
    pub id: String,
    pub name: String,
    /// Its box, in board units. It's drawn taller when its stations need it
    /// (RAIL-029), and at least 220 wide (RAIL-028).
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub mode: RailMode,
    /// How many tickets run at once, 1…8.
    pub pace: u32,
    pub processor: RailProcessor,
    /// What it does with each ticket, in the user's words (RAIL-031).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// The job in a few words that read after `A fresh session` in its
    /// sentence (RAIL-172): one line, written only by a draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
    /// What Nodus runs before its tickets count as done (28 CHECK-001);
    /// none while it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<RailChecks>,
    /// The one session of a `session` rail (RAIL-068).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Its brain's session (RAIL-121).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<RailPause>,
    /// Brain events not yet reported, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<RailEvent>,
    /// How many reports went to its brain on a local day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today: Option<ReportDay>,
    /// Tickets that moved on whose places `Clear finished` took away
    /// (RAIL-033), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared: Vec<String>,
    pub created_at: f64,
    /// Fields this version doesn't know, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl BoardRail {
    /// RAIL-002: a new rail's size: its two stations, Up next and Working,
    /// side by side; one made with checks is as wide as three (`W_CHECKS`).
    pub const W: f64 = 424.0;
    pub const W_CHECKS: f64 = 628.0;
    pub const H: f64 = 470.0;
    /// RAIL-001: the bounds of its box.
    pub const MIN_W: f64 = 200.0;
    pub const MIN_H: f64 = 240.0;
    pub const MAX_SIDE: f64 = 4000.0;
    /// RAIL-002: a new rail's pace; RAIL-001: the most it can have.
    pub const PACE: u32 = 2;
    pub const MAX_PACE: u32 = 8;
    /// RAIL-001: what a rail keeps, at most.
    pub const NAME_MAX: usize = 60;
    pub const JOB_MAX: usize = 2000;
    pub const DOES_MAX: usize = 120;
    pub const MAX_PENDING: usize = 50;
    pub const MAX_CLEARED: usize = 2000;
    /// At most this many reports go to a brain on a day (RAIL-124).
    pub const MAX_A_DAY: u32 = 200;
    /// A board keeps at most this many rails.
    pub const MAX: usize = 50;
    /// RAIL-002: a new rail's name, and an empty name's.
    pub const NAME: &str = "Rail";

    /// RAIL-002: a new rail, simple, pace 2, a fresh session for each ticket.
    pub fn new(id: &str, name: &str, x: f64, y: f64, now: f64) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            x,
            y,
            w: Self::W,
            h: Self::H,
            mode: RailMode::Simple,
            pace: Self::PACE,
            processor: RailProcessor::Fresh,
            job: None,
            does: None,
            checks: None,
            session_id: None,
            brain_id: None,
            paused: None,
            pending: Vec::new(),
            today: None,
            cleared: Vec::new(),
            created_at: now,
            extra: Map::new(),
        }
    }

    /// The box it was given; it's drawn at least this tall (RAIL-029).
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }
}

/// RAIL-183: Claude's draft of a rail's setup, from one line, read leniently
/// and clipped to what a rail keeps: the rail being set up, the other rails
/// the line asks for in the order the work goes through them, and the
/// arrows between them, by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RailDraft {
    pub rail: DraftedRail,
    pub more: Vec<DraftedRail>,
    pub arrows: Vec<DraftedArrow>,
}

/// One rail of a [`RailDraft`]: its name, job, `does` (RAIL-172), who
/// works its tickets, pace, whether it has a brain, and its checks (28
/// CHECK-083), read leniently with no ids yet: the board gives them ids
/// as `rails:change` would.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftedRail {
    pub name: String,
    pub job: String,
    pub does: String,
    pub processor: RailProcessor,
    pub pace: u32,
    pub brain: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<RailChecks>,
}

/// An arrow of a [`RailDraft`]: from one rail to another, by the names
/// Claude wrote, moving or copying what's finished (RAIL-101).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftedArrow {
    pub from: String,
    pub to: String,
    pub transfer: Transfer,
}

/// Where a ticket came from (TICKET-001): a session's id and title, a
/// rail's id and name for a copy or a brain's split, or the view it was
/// made in and its title then (TICKET-050).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketSource {
    pub kind: TicketSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl TicketSource {
    /// A source with nothing but its kind: the user's, a sticky note's.
    pub fn of(kind: TicketSourceKind) -> Self {
        Self {
            kind,
            id: None,
            title: None,
        }
    }

    /// A session's or a rail's, with its id and title.
    pub fn from(kind: TicketSourceKind, id: &str, title: &str) -> Self {
        Self {
            kind,
            id: Some(id.to_owned()),
            title: Some(title.to_owned()),
        }
    }
}

/// How one of a ticket's checks went, as its session reported (RAIL-133).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketCheck {
    pub check: String,
    pub passed: bool,
}

/// What a ticket's session last reported with `finish_ticket` (RAIL-063).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TicketReport {
    pub at: f64,
    pub done: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<TicketCheck>,
    /// Its pull requests' URLs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<String>,
    /// The rails it goes on to, by id, when its session picked them
    /// (`send_to`, RAIL-148): only the arrows to these act, and none when
    /// it's empty. None, every arrow acts.
    #[serde(default, rename = "sendTo", skip_serializing_if = "Option::is_none")]
    pub send_to: Option<Vec<String>>,
}

/// What a ticket has come to so far, kept as it moves (TICKET-001).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TicketResults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Its pull requests' URLs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<String>,
}

impl TicketResults {
    pub fn is_empty(&self) -> bool {
        self.summary.is_none() && self.prs.is_empty()
    }
}

/// A ticket's own checkout (RAIL-071): `base` is the branch its pull
/// request goes into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketWorktree {
    pub path: String,
    pub branch: String,
    pub base: String,
}

string_enum! {
    /// What a rail's check is (28 CHECK-002): a shell line run in the
    /// ticket's worktree, or a sentence a small Claude run judges.
    pub enum CheckKind {
        Command = "command",
        Agent = "agent",
    }
}

/// One line of a rail's checks (CHECK-002).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailCheck {
    /// 8 lowercase hex digits, unique among the rail's checks, kept as
    /// long as the line is.
    pub id: String,
    pub kind: CheckKind,
    /// A command's shell line, or an agent check's sentence.
    pub text: String,
    /// A command's short name, which Claude gives it (CHECK-003).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A command that never runs here: CI's result counts for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ci_only: bool,
    /// An agent check judged by Sonnet instead of Haiku.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub careful: bool,
    /// Ticked off: it stays in the list and doesn't run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Only `true`, and only on a command: Claude wrote it, and it waits
    /// for the user to allow it before it first runs (CHECK-140).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    /// Fields this version doesn't know, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RailCheck {
    /// CHECK-002: what a line keeps, at most, in UTF-16 units.
    pub const COMMAND_MAX: usize = 1000;
    pub const AGENT_MAX: usize = 300;
    pub const NAME_MAX: usize = 40;

    /// A line with nothing but its id, kind and text.
    pub fn new(id: &str, kind: CheckKind, text: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            text: text.to_owned(),
            name: None,
            ci_only: false,
            careful: false,
            off: false,
            waiting: false,
            extra: Map::new(),
        }
    }

    /// CHECK-003: how the app names it.
    pub fn label(&self) -> String {
        match self.kind {
            CheckKind::Command => match self.name.as_deref().map(crate::js::trim).filter(|n| !n.is_empty()) {
                Some(name) => name.to_owned(),
                None => command_label(&self.text),
            },
            CheckKind::Agent => cut(&self.text, AGENT_LABEL_MAX),
        }
    }

    /// CHECK-004: a command that runs in the ticket's worktree: ticked on,
    /// and not CI's only.
    pub fn runs_here(&self) -> bool {
        self.kind == CheckKind::Command && !self.off && !self.ci_only
    }
}

/// CHECK-003: an agent check's label, at most.
const AGENT_LABEL_MAX: usize = 40;

/// `text` cut to `max` UTF-16 units, the last of them `…` when it's cut.
fn cut(text: &str, max: usize) -> String {
    if crate::js::utf16_len(text) <= max {
        return text.to_owned();
    }
    let kept = crate::js::slice_utf16(text, 0, max.saturating_sub(1));
    format!("{}…", crate::js::trim_end(&kept))
}

/// CHECK-003: a command's label without a name: its first two words that
/// aren't `NAME=value` assignments or `-flags`, or its first three when
/// the second is `run` or `exec` (`npm run lint`).
pub fn command_label(text: &str) -> String {
    let assignment = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|w| !w.starts_with('-') && !assignment(w))
        .collect();
    let count = match words.get(1) {
        Some(&"run" | &"exec") => 3,
        _ => 2,
    };
    words.into_iter().take(count).collect::<Vec<_>>().join(" ")
}

/// CHECK-003: CI's label: `CI on #93`, or `CI` with no pull request.
pub fn ci_label(number: Option<u32>) -> String {
    match number {
        Some(n) => format!("CI on #{n}"),
        None => "CI".to_owned(),
    }
}

/// A rail's checks (CHECK-001): what Nodus runs before a ticket on it
/// counts as done. Kept on the board, never in the repository.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailChecks {
    /// The checks, in the order they run.
    #[serde(default)]
    pub list: Vec<RailCheck>,
    /// The Before line: one shell line that sets the worktree up first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// It waits for CI on the ticket's pull request (part B).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ci: bool,
    /// What Claude read them from, in a few words (CHECK-101).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Only `true`, and only with a Before line: Claude wrote it, and it
    /// waits for the user to allow it before it first runs (CHECK-140).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub before_waiting: bool,
    /// Fields this version doesn't know, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl RailChecks {
    /// CHECK-001: a rail holds at most this many checks, and a Before line
    /// and `from` of at most these many UTF-16 units.
    pub const MAX: usize = 20;
    pub const BEFORE_MAX: usize = 2000;
    pub const FROM_MAX: usize = 200;

    /// CHECK-001: a rail has checks while its list has a line or it waits
    /// for CI.
    pub fn any(&self) -> bool {
        !self.list.is_empty() || self.ci
    }

    /// CHECK-140: whether a command or the Before line waits for the user
    /// to allow it.
    pub fn waiting(&self) -> bool {
        (self.before_waiting && self.before.is_some()) || self.list.iter().any(|c| c.waiting)
    }
}

string_enum! {
    /// What a step of a check run is (CHECK-006).
    pub enum CheckStepKind {
        Before = "before",
        Command = "command",
        Agent = "agent",
    }
}

string_enum! {
    /// How a step of a check run, or a CI job, stands (CHECK-006).
    pub enum CheckState {
        Pending = "pending",
        Running = "running",
        Passed = "passed",
        Failed = "failed",
        CouldntRun = "couldntRun",
        Skipped = "skipped",
    }
}

string_enum! {
    /// How a check run ended (CHECK-006, CHECK-020…CHECK-023, CHECK-046).
    pub enum CheckEnd {
        Passed = "passed",
        Failed = "failed",
        CouldntRun = "couldntRun",
        CiTooLong = "ciTooLong",
    }
}

string_enum! {
    /// How the wait for CI stands (CHECK-006, part B).
    pub enum CiState {
        Pending = "pending",
        Passed = "passed",
        Failed = "failed",
        Skipped = "skipped",
        TooLong = "tooLong",
        CouldntRun = "couldntRun",
    }
}

string_enum! {
    /// What passed on a commit (CHECK-006, CHECK-016).
    pub enum PassKind {
        Command = "command",
        Agent = "agent",
        Ci = "ci",
    }
}

/// A step of a check run (CHECK-006): the Before line, a command or an
/// agent check, and how it went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckStep {
    /// The rail's check's id; `before` for the Before line.
    pub id: String,
    pub kind: CheckStepKind,
    pub label: String,
    pub text: String,
    pub state: CheckState,
    /// How long it took, or has taken so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
    /// A command's exit code; none when it was stopped at its limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    /// A command's last lines once it didn't pass (CHECK-015).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// An agent check's one sentence (part C), why a step was skipped, or
    /// what Claude set the Before line up for when it fixed it (CHECK-088).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The name of the rail whose pass it reused (CHECK-016).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl CheckStep {
    /// The Before step's id.
    pub const BEFORE: &str = "before";

    /// A step not run yet.
    pub fn pending(id: &str, kind: CheckStepKind, label: &str, text: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            label: label.to_owned(),
            text: text.to_owned(),
            state: CheckState::Pending,
            ms: None,
            exit: None,
            tail: None,
            reason: None,
            from: None,
        }
    }
}

/// A ticket's latest run of a rail's checks (CHECK-006).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRun {
    /// The rail whose checks they are.
    pub rail: String,
    /// The worktree's `HEAD` they ran on; none outside a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// When it began (ms).
    pub at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<CheckStep>,
    /// The commands that run here, then the agent checks, in the rail's
    /// order.
    #[serde(default)]
    pub steps: Vec<CheckStep>,
    /// The wait for CI (part B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<CiWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<CheckEnd>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<f64>,
    /// Claude is fixing the rail's setup after its commands (CHECK-088):
    /// the card's `Checking · fixing the setup`, the rail's `Fixing the
    /// setup…` (CHECK-107, CHECK-111).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fixing: bool,
    /// Only `true`: nothing runs, since the rail's checks wait for the
    /// user to allow commands Claude wrote (CHECK-142).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waits_for_you: bool,
}

impl CheckRun {
    /// The step with this id: `before`, or one of `steps`.
    pub fn step_mut(&mut self, id: &str) -> Option<&mut CheckStep> {
        if id == CheckStep::BEFORE {
            return self.before.as_mut();
        }
        self.steps.iter_mut().find(|s| s.id == id)
    }
}

/// The wait for CI on a ticket's pull requests (CHECK-006, part B).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiWait {
    pub state: CiState,
    /// When the wait began (ms).
    pub since: f64,
    #[serde(default)]
    pub prs: Vec<CiPr>,
    /// Why CI passed or was skipped without its jobs (CHECK-040, CHECK-044),
    /// or why it couldn't be read (CHECK-048).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The name of the rail whose CI pass on this commit it reused
    /// (CHECK-016, CHECK-050).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

impl CiWait {
    /// A wait not begun yet, from `since`.
    pub fn pending(since: f64) -> Self {
        Self {
            state: CiState::Pending,
            since,
            prs: Vec::new(),
            note: None,
            from: None,
        }
    }
}

/// One of a ticket's pull requests, and its CI jobs (CHECK-006).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiPr {
    pub url: String,
    pub number: u32,
    /// The commit GitHub says its head is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub jobs: Vec<CiJob>,
}

impl CiPr {
    /// CHECK-003: `CI on #93`.
    pub fn label(&self) -> String {
        ci_label(Some(self.number))
    }
}

/// A CI job on a pull request's head (CHECK-006, CHECK-043): a check run
/// or a commit status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CiJob {
    pub name: String,
    pub state: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Its GitHub Actions workflow run, to rerun it (CHECK-045).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
    /// Its GitHub Actions job, to read its log (CHECK-047).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<u64>,
    /// It was rerun once (CHECK-045).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reran: bool,
    /// A failed job's last lines (CHECK-047).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
}

/// What passed on which commit (CHECK-006, CHECK-016): a check's text, or
/// CI (whose `text` is empty), on a rail, by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckPass {
    pub commit: String,
    pub kind: PassKind,
    pub text: String,
    pub rail: String,
}

/// A ticket on a rail (TICKET-001): the work, and how it has gone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardTicket {
    pub id: String,
    /// Its number on the board, shown `T-41` (TICKET-002).
    pub number: u32,
    pub title: String,
    /// The prompt.
    pub brief: String,
    /// The checks that say it's done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub done_when: Vec<String>,
    /// The tickets it waits for, by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// The needs a rail's brain set, each with its reason.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub brain_needs: IndexMap<String, String>,
    /// Spec IDs and file paths it's about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// TICKET-050: the page's own id for it, such as `ENG-123`, kept
    /// wherever it goes so the view that made it knows it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// TICKET-050: where it lives outside Nodus, such as its Linear issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub source: TicketSource,
    /// The rail it's on; empty while it's loose on the board (TICKET-030)
    /// or held by a view (TICKET-050).
    pub rail: String,
    /// TICKET-030: where a loose ticket's chip sits on the board, its
    /// top-left in board units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// TICKET-050: the view that holds it, on the same board: on no rail,
    /// and not loose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    pub status: TicketStatus,
    /// When it came onto its rail (ms).
    pub since: f64,
    /// On a rail with a brain, the brain has looked at it (RAIL-123).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looked: bool,
    /// Its tries on this rail, 0…2.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tries: u32,
    /// Why it needs the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<TicketReport>,
    #[serde(default, skip_serializing_if = "TicketResults::is_empty")]
    pub results: TicketResults,
    /// Every session that has worked on it, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<TicketWorktree>,
    /// The ticket it's a copy of (RAIL-104).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
    /// The rails it has been done on, in order, each once in a row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<String>,
    /// A dropped session's next step (TICKET-015).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// When it was last done (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<f64>,
    /// CHECK-017: the commit its worktree was at when its first try on
    /// this rail started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_commit: Option<String>,
    /// CHECK-006: its latest run of a rail's checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_run: Option<CheckRun>,
    /// CHECK-006, CHECK-016: what passed on which commit, oldest first, so
    /// later rails reuse it. Kept wherever it goes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passes: Vec<CheckPass>,
    pub created_at: f64,
    /// Fields this version doesn't know, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl BoardTicket {
    /// TICKET-001: what a ticket keeps, at most, in UTF-16 units.
    pub const TITLE_MAX: usize = 80;
    pub const BRIEF_MAX: usize = 8000;
    pub const CHECKS_MAX: usize = 20;
    pub const CHECK_MAX: usize = 300;
    pub const NEEDS_MAX: usize = 20;
    pub const BRAIN_REASON_MAX: usize = 200;
    pub const LINKS_MAX: usize = 20;
    pub const LINK_MAX: usize = 300;
    pub const REASON_MAX: usize = 300;
    pub const SUMMARY_MAX: usize = 2000;
    /// A board keeps at most this many tickets.
    pub const MAX: usize = 2000;
    /// TICKET-050: a key and a url, at most.
    pub const KEY_MAX: usize = 80;
    pub const URL_MAX: usize = 2000;
    /// TICKET-050: a view holds at most this many tickets.
    pub const IN_A_VIEW_MAX: usize = 200;
    /// CHECK-006: the passes it keeps, at most.
    pub const PASSES_MAX: usize = 100;

    /// TICKET-002: `T-41`; TICKET-052: its key while it has no number yet.
    pub fn label(&self) -> String {
        match (self.number, self.key.as_deref()) {
            (0, Some(key)) => key.to_owned(),
            _ => label(self.number),
        }
    }

    pub fn is_done(&self) -> bool {
        self.status == TicketStatus::Done
    }

    /// TICKET-030: off every rail, sitting loose on the board; one held by
    /// a view isn't (TICKET-050).
    pub fn is_loose(&self) -> bool {
        self.rail.is_empty() && self.view.is_none()
    }

    /// On a rail, which runs it in its turn: not loose, not in a view.
    pub fn on_rail(&self) -> bool {
        !self.rail.is_empty()
    }

    /// TICKET-050: the view that holds it.
    pub fn held_by(&self) -> Option<&str> {
        self.view.as_deref()
    }

    /// TICKET-054: whether it was made in this view.
    pub fn made_in(&self, view_id: &str) -> bool {
        self.source.kind == TicketSourceKind::View && self.source.id.as_deref() == Some(view_id)
    }

    /// TICKET-030: where a loose ticket's chip sits: its top-left.
    pub fn loose_at(&self) -> Option<(f64, f64)> {
        self.is_loose()
            .then(|| (self.x.unwrap_or_default(), self.y.unwrap_or_default()))
    }

    /// The session that worked on it last.
    pub fn latest_session(&self) -> Option<&str> {
        self.sessions.last().map(String::as_str)
    }

    /// RAIL-200: makes it `working`, from `now` (ms): its chip counts the
    /// time from there. Kept with the fields this version doesn't know
    /// (`workingSince`), so an older app keeps it too.
    pub fn set_working(&mut self, now: f64) {
        self.status = TicketStatus::Working;
        write(&mut self.extra, "workingSince", Some(&now));
    }

    /// RAIL-200: when it last became `working` (ms). One that became it
    /// before the app kept this counts from when it came onto its rail.
    pub fn working_since(&self) -> f64 {
        read(&self.extra, "workingSince").unwrap_or(self.since)
    }
}

/// TICKET-002: a ticket's number as it's shown everywhere: `T-41`.
pub fn label(number: u32) -> String {
    format!("T-{number}")
}

/// A ticket's number from `T-41` (any case, spaces at the ends aside).
pub fn parse_label(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text.strip_prefix("T-").or_else(|| text.strip_prefix("t-"))?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

impl BoardNode {
    /// RAIL-003: the rail it works for. Such a node isn't drawn.
    pub fn rail(&self) -> Option<String> {
        read::<String>(&self.extra, "rail").filter(|id| !id.is_empty())
    }

    pub fn set_rail(&mut self, rail: Option<&str>) {
        write(&mut self.extra, "rail", rail.map(str::to_owned).as_ref());
    }

    /// RAIL-003: the ticket it works on now.
    pub fn ticket(&self) -> Option<String> {
        read::<String>(&self.extra, "ticket").filter(|id| !id.is_empty())
    }

    pub fn set_ticket(&mut self, ticket: Option<&str>) {
        write(&mut self.extra, "ticket", ticket.map(str::to_owned).as_ref());
    }

    /// RAIL-140: kept in the board's cards but not drawn there: inside the
    /// coordinator (COORD-004), working for a rail, a doc's Claude
    /// (DOC-083), or behind an answer bubble (ASK-050).
    pub fn off_board(&self) -> bool {
        self.inside() || self.rail().is_some() || self.doc_of().is_some() || self.answer_bubble()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node() -> BoardNode {
        serde_json::from_value(json!({ "sessionId": "s", "x": 0, "y": 0, "archived": false, "createdAt": 0 })).unwrap()
    }

    /// As state.json has it, numbers written as JSON.stringify writes them.
    fn text(value: &impl Serialize) -> String {
        crate::json::to_string(value).unwrap()
    }

    #[test]
    fn rail_003_a_node_says_which_rail_and_ticket_it_works_for() {
        let mut node = node();
        assert!(node.rail().is_none() && node.ticket().is_none() && !node.off_board());
        node.set_rail(Some("r1"));
        node.set_ticket(Some("t1"));
        assert!(node.off_board());
        assert_eq!(
            crate::json::to_string(&node).unwrap(),
            r#"{"sessionId":"s","x":0,"y":0,"archived":false,"createdAt":0,"rail":"r1","ticket":"t1"}"#
        );
        node.set_rail(None);
        node.set_ticket(None);
        assert!(!node.off_board());
        assert_eq!(
            crate::json::to_string(&node).unwrap(),
            r#"{"sessionId":"s","x":0,"y":0,"archived":false,"createdAt":0}"#
        );
        // Inside the coordinator is off the board too.
        node.set_inside(true);
        assert!(node.off_board());
    }

    #[test]
    fn rail_001_writes_a_new_rail_with_only_what_it_has() {
        let rail = BoardRail::new("r1", "Rail", 10.0, 20.0, 5.0);
        assert_eq!(
            crate::json::to_string(&rail).unwrap(),
            r#"{"id":"r1","name":"Rail","x":10,"y":20,"w":424,"h":470,"mode":"simple","pace":2,"processor":"fresh","createdAt":5}"#
        );
    }

    #[test]
    fn rail_001_reads_a_rail_and_writes_it_back() {
        let raw = json!({
            "id": "r1", "name": "Review", "x": 0, "y": 0, "w": 300, "h": 500,
            "mode": "brain", "pace": 1, "processor": "none", "job": "Review the PR.",
            "sessionId": "s1", "brainId": "b1", "paused": { "why": "limit", "until": 9.0 },
            "pending": [{ "at": 1.0, "ticketId": "t1", "kind": "needsYou", "text": "needs the user: x" }],
            "today": { "day": 739000, "count": 2 }, "cleared": ["t0"], "createdAt": 1.0, "later": [1, 2]
        });
        let rail: BoardRail = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(
            (rail.mode, rail.processor, rail.pending[0].kind),
            (RailMode::Brain, RailProcessor::None, RailEventKind::NeedsYou)
        );
        assert_eq!(rail.paused.as_ref().unwrap().why, PauseWhy::Limit);
        assert_eq!(text(&rail), text(&raw));
    }

    #[test]
    fn ticket_001_reads_a_ticket_and_writes_it_back() {
        let raw = json!({
            "id": "t1", "number": 41, "title": "Export", "brief": "Add CSV export.",
            "doneWhen": ["the export test passes"], "needs": ["t0"], "brainNeeds": { "t0": "same file" },
            "links": ["RAIL-061"], "source": { "kind": "session", "id": "s1", "title": "Plan" },
            "rail": "r1", "status": "needsYou", "since": 2.0, "looked": true, "tries": 2,
            "reason": "Not done: tests fail",
            "report": { "at": 3.0, "done": false, "summary": "tests fail",
                        "checks": [{ "check": "the export test passes", "passed": false }],
                        "prs": ["https://github.com/a/b/pull/93"] },
            "results": { "summary": "Built it.", "prs": ["https://github.com/a/b/pull/93"] },
            "sessions": ["s2"], "worktree": { "path": "/r/.claude/worktrees/nodus-12345678", "branch": "nodus/t-41-export", "base": "main" },
            "copiedFrom": "t9", "passed": ["r0"], "step": "Finish it", "doneAt": 4.0, "createdAt": 1.0,
            "later": true
        });
        let ticket: BoardTicket = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(ticket.label(), "T-41");
        assert_eq!(ticket.status, TicketStatus::NeedsYou);
        assert_eq!(ticket.brain_needs["t0"], "same file");
        assert_eq!(text(&ticket), text(&raw));
    }

    #[test]
    fn ticket_001_leaves_out_what_a_ticket_doesnt_have() {
        let raw = json!({
            "id": "t1", "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
            "rail": "r1", "status": "waiting", "since": 2.0, "createdAt": 1.0
        });
        let ticket: BoardTicket = serde_json::from_value(raw.clone()).unwrap();
        assert!(!ticket.looked && ticket.tries == 0 && ticket.results.is_empty());
        assert_eq!(text(&ticket), text(&raw));
        // `looked: false` and `tries: 0` are the same as none.
        let mut zeros = raw.clone();
        zeros["looked"] = json!(false);
        zeros["tries"] = json!(0);
        zeros["results"] = json!({});
        let ticket: BoardTicket = serde_json::from_value(zeros).unwrap();
        assert_eq!(text(&ticket), text(&raw));
    }

    #[test]
    fn rail_200_a_ticket_keeps_when_it_last_became_working() {
        let raw = json!({
            "id": "t1", "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
            "rail": "r1", "status": "waiting", "since": 2.0, "createdAt": 1.0
        });
        let mut ticket: BoardTicket = serde_json::from_value(raw).unwrap();
        // One that became working before it was kept counts from its rail.
        assert_eq!(ticket.working_since(), 2.0);
        ticket.set_working(5.0);
        assert_eq!(ticket.status, TicketStatus::Working);
        assert_eq!(ticket.working_since(), 5.0);
        // Kept as a field an older app writes back as it was.
        let read: BoardTicket = serde_json::from_str(&text(&ticket)).unwrap();
        assert!(text(&ticket).contains("\"workingSince\":5"));
        assert_eq!(read.working_since(), 5.0);
    }

    #[test]
    fn ticket_030_a_loose_ticket_has_no_rail_and_a_spot_on_the_board() {
        let raw = json!({
            "id": "t1", "number": 41, "title": "T", "brief": "B", "source": { "kind": "you" },
            "rail": "", "x": 120, "y": -40, "status": "waiting", "since": 2.0, "createdAt": 1.0
        });
        let ticket: BoardTicket = serde_json::from_value(raw.clone()).unwrap();
        assert!(ticket.is_loose());
        assert_eq!(ticket.loose_at(), Some((120.0, -40.0)));
        // `rail` is still written, so a copy of Nodus from before keeps it.
        assert_eq!(text(&ticket), text(&raw));
        let on = BoardTicket {
            rail: "r1".into(),
            x: None,
            y: None,
            ..ticket
        };
        assert!(!on.is_loose() && on.loose_at().is_none());
        assert!(!text(&on).contains("\"x\""));
    }

    #[test]
    fn ticket_050_a_held_ticket_is_on_no_rail_and_not_loose() {
        let raw = json!({
            "id": "t1", "number": 0, "title": "Fix login", "brief": "Fix login",
            "links": ["ENG"], "key": "ENG-123", "url": "https://linear.app/a/issue/ENG-123",
            "source": { "kind": "view", "id": "v1", "title": "Linear" },
            "rail": "", "view": "v1", "status": "waiting", "since": 2.0, "createdAt": 1.0
        });
        let ticket: BoardTicket = serde_json::from_value(raw.clone()).unwrap();
        assert!(!ticket.is_loose() && !ticket.on_rail());
        assert_eq!(ticket.held_by(), Some("v1"));
        assert!(ticket.made_in("v1") && !ticket.made_in("v2"));
        assert_eq!(ticket.source.kind, TicketSourceKind::View);
        // `rail` is still written, and each new field only when it's there.
        assert_eq!(text(&ticket), text(&raw));
        // TICKET-052: its key stands for its number until it has one.
        assert_eq!(ticket.label(), "ENG-123");
        let numbered = BoardTicket {
            number: 52,
            view: None,
            ..ticket.clone()
        };
        assert_eq!(numbered.label(), "T-52");
        assert!(numbered.is_loose());
        let bare = BoardTicket {
            key: None,
            url: None,
            ..numbered
        };
        assert!(!text(&bare).contains("\"key\"") && !text(&bare).contains("\"url\""));
    }

    #[test]
    fn rail_004_a_links_transfer_is_a_field_of_its_own() {
        let raw = json!({
            "id": "l", "from": { "node": "r1", "x": 0, "y": 0 }, "to": { "node": "r2", "x": 0, "y": 0 },
            "color": "graphite", "createdAt": 1
        });
        let mut link: crate::BoardLink = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(link.transfer, None);
        assert_eq!(text(&link), text(&raw));
        link.transfer = Some(Transfer::Copy);
        link.by = Some("s".into());
        let text = crate::json::to_string(&link).unwrap();
        assert!(text.contains(r#""by":"s","transfer":"copy","createdAt":1"#), "{text}");
        let read: crate::BoardLink = serde_json::from_str(&text).unwrap();
        assert_eq!((read.transfer, read.label.as_str()), (Some(Transfer::Copy), ""));
    }

    #[test]
    fn rail_005_a_snapshot_leaves_out_rails_and_tickets_while_empty() {
        let project = json!({ "id": "p", "name": "p", "repoPath": "/r", "color": "blue", "createdAt": 1 });
        let raw = json!({
            "project": project, "cards": [], "archive": { "x": 0, "y": 0, "w": 1, "h": 1 },
            "sections": [], "notes": [], "views": [], "ink": []
        });
        let snapshot: crate::BoardSnapshot = serde_json::from_value(raw.clone()).unwrap();
        assert!(snapshot.rails.is_empty() && snapshot.tickets.is_empty());
        assert_eq!(text(&snapshot), text(&raw));
        // A rail this version can't read is left out, not the board.
        let mut with = raw;
        with["rails"] = json!([
            serde_json::to_value(BoardRail::new("r1", "Rail", 0.0, 0.0, 1.0)).unwrap(),
            { "id": "r2", "mode": "telepathy" }
        ]);
        let snapshot: crate::BoardSnapshot = serde_json::from_value(with).unwrap();
        assert_eq!(snapshot.rails.len(), 1);
    }

    #[test]
    fn check_001_a_rails_checks_are_read_and_written_back() {
        let raw = json!({
            "id": "r1", "name": "Building", "x": 0, "y": 0, "w": 286, "h": 470,
            "mode": "simple", "pace": 1, "processor": "fresh", "does": "builds each ticket",
            "checks": {
                "list": [
                    { "id": "0a1b2c3d", "kind": "command", "text": "cargo clippy --workspace -- -D warnings", "name": "cargo clippy" },
                    { "id": "1a1b2c3d", "kind": "command", "text": "npm run e2e", "ciOnly": true, "off": true },
                    { "id": "2a1b2c3d", "kind": "agent", "text": "The PR shows the change in light and dark", "careful": true, "later": 1 }
                ],
                "before": "npm ci", "ci": true, "from": ".github/workflows/ci.yml", "soon": "x"
            },
            "createdAt": 1.0
        });
        let rail: BoardRail = serde_json::from_value(raw.clone()).unwrap();
        let checks = rail.checks.as_ref().unwrap();
        assert!(checks.any() && checks.ci);
        assert_eq!(
            checks
                .list
                .iter()
                .map(|c| (c.kind, c.ci_only, c.careful, c.off))
                .collect::<Vec<_>>(),
            [
                (CheckKind::Command, false, false, false),
                (CheckKind::Command, true, false, true),
                (CheckKind::Agent, false, true, false)
            ]
        );
        assert_eq!(
            text(&rail),
            text(&raw),
            "written after does, fields it doesn't know kept"
        );
        // Left out while it has none; an empty list is no checks.
        let none = RailChecks::default();
        assert!(!none.any());
        assert!(!text(&BoardRail::new("r", "R", 0.0, 0.0, 1.0)).contains("checks"));
        assert_eq!(text(&none), r#"{"list":[]}"#);
    }

    #[test]
    fn check_003_labels_a_check() {
        let mut check = RailCheck::new(
            "0a1b2c3d",
            CheckKind::Command,
            "cargo clippy --workspace --all-targets -- -D warnings",
        );
        assert_eq!(check.label(), "cargo clippy");
        check.name = Some(" clippy ".into());
        assert_eq!(check.label(), "clippy");
        for (text, label) in [
            ("npm run lint", "npm run lint"),
            ("bun run test --watch=false", "bun run test"),
            ("cargo test", "cargo test"),
            ("RUST_LOG=debug CI=1 cargo test -p nodus-core", "cargo test"),
            ("pnpm exec playwright test", "pnpm exec playwright"),
            ("make", "make"),
            ("cat fixed.txt", "cat fixed.txt"),
        ] {
            assert_eq!(command_label(text), label, "{text}");
        }
        let agent = RailCheck::new(
            "1a1b2c3d",
            CheckKind::Agent,
            "The PR shows the change in light and dark, with pictures of both",
        );
        assert_eq!(agent.label(), "The PR shows the change in light and da…");
        assert_eq!(agent.label().encode_utf16().count(), 40);
        assert_eq!(
            (ci_label(Some(93)), ci_label(None)),
            ("CI on #93".to_owned(), "CI".to_owned())
        );
        // CHECK-004: a command runs here while it's on and not CI's only.
        let mut command = RailCheck::new("2a1b2c3d", CheckKind::Command, "cargo test");
        assert!(command.runs_here() && !agent.runs_here());
        command.ci_only = true;
        assert!(!command.runs_here());
    }

    #[test]
    fn check_005_check_006_a_checking_ticket_and_its_run_are_read_and_written_back() {
        let raw = json!({
            "id": "t1", "number": 41, "title": "Export", "brief": "Add CSV export.",
            "source": { "kind": "you" }, "rail": "r1", "status": "checking", "since": 2.0, "tries": 1,
            "report": { "at": 3.0, "done": true, "summary": "Built it." },
            "startCommit": "aaaaaaa",
            "checkRun": {
                "rail": "r1", "commit": "bbbbbbb", "at": 4.0,
                "before": { "id": "before", "kind": "before", "label": "Before", "text": "npm ci", "state": "passed", "ms": 900 },
                "steps": [
                    { "id": "0a1b2c3d", "kind": "command", "label": "cargo clippy", "text": "cargo clippy", "state": "failed",
                      "ms": 5000, "exit": 101, "tail": "error: unused import" },
                    { "id": "1a1b2c3d", "kind": "command", "label": "cargo fmt", "text": "cargo fmt --check", "state": "passed", "from": "Building" },
                    { "id": "2a1b2c3d", "kind": "agent", "label": "Its Done when", "text": "Its Done when", "state": "skipped", "reason": "no commits on this rail" }
                ],
                "ci": { "state": "pending", "since": 4.0, "prs": [{ "url": "https://github.com/a/b/pull/93", "number": 93, "commit": "bbbbbbb",
                        "jobs": [{ "name": "test", "state": "failed", "ms": 60000, "url": "https://x", "run": 7, "job": 8, "reran": true, "tail": "boom" }] }],
                        "note": "no CI ran on bbbbbbb" },
                "end": "failed", "endedAt": 9.0
            },
            "passes": [{ "commit": "aaaaaaa", "kind": "ci", "text": "", "rail": "r0" }],
            "createdAt": 1.0
        });
        let ticket: BoardTicket = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(ticket.status, TicketStatus::Checking);
        assert!(!ticket.is_done());
        let run = ticket.check_run.as_ref().unwrap();
        assert_eq!((run.end, run.steps[0].exit), (Some(CheckEnd::Failed), Some(101)));
        assert_eq!(run.ci.as_ref().unwrap().prs[0].jobs[0].state, CheckState::Failed);
        assert_eq!(ticket.passes[0].kind, PassKind::Ci);
        assert_eq!(text(&ticket), text(&raw));
        let mut run = run.clone();
        assert_eq!(run.step_mut("before").unwrap().text, "npm ci");
        assert_eq!(run.step_mut("1a1b2c3d").unwrap().from.as_deref(), Some("Building"));
        assert!(run.step_mut("nope").is_none());
    }

    #[test]
    fn ticket_002_labels_tickets() {
        assert_eq!(label(7), "T-7");
        assert_eq!(parse_label(" T-41 "), Some(41));
        assert_eq!(parse_label("t-3"), Some(3));
        for bad in ["T-", "T41", "T-4a", "41", "T--1"] {
            assert_eq!(parse_label(bad), None, "{bad}");
        }
    }
}
