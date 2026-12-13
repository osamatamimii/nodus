//! Claude sessions and terminals: their cards, status, subagents, usage and transcripts.

use serde::{Deserialize, Serialize};

use crate::board::BoardNode;
use crate::drawer::CardServer;

string_enum! {
    /// Live state of a Claude session, driven by Claude Code hooks.
    pub enum SessionStatus {
        /// Claude is processing a turn (orange).
        Working = "working",
        /// Claude is blocked on the user, e.g. a permission prompt or a question (pulsing red).
        Waiting = "waiting",
        /// The last turn finished, the process is gone, or the card is archived (blue).
        Done = "done",
    }
}

string_enum! {
    /// What a card runs.
    pub enum SessionKind {
        /// A Claude Code session (the default).
        Claude = "claude",
        /// A plain login shell in the project folder; never archived, no transcript.
        Terminal = "terminal",
    }
}

/// Metadata read from a Claude Code transcript (~/.claude/projects/<encoded-path>/<id>.jsonl).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub session_id: String,
    /// custom-title > ai-title > first prompt (truncated).
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    /// Last plain-text reply from Claude, truncated; shown as the card preview.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_assistant_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Number of user + assistant messages (tool noise excluded).
    pub message_count: u32,
    pub created_at: f64,
    pub updated_at: f64,
    pub transcript_path: String,
    /// Its latest steps, oldest first: at most [`SessionStep::KEPT`]
    /// (23 RAIL-200, RAIL-203).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<SessionStep>,
}

/// One step of a session's: a tool call, or what it said (read as HOST-197
/// reads an agent's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStep {
    /// The tool it ran, when the step was a tool call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// One line on it: what the tool acted on, or what it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
}

impl SessionStep {
    /// How many of a session's latest steps its meta keeps.
    pub const KEPT: usize = 3;
}

/// A subagent a session started with Claude's Agent tool. Claude Code keeps its
/// transcript beside the session's, in <session id>/subagents/agent-<id>.jsonl.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub agent_id: String,
    /// e.g. general-purpose, Explore, fork, or a custom agent's name.
    pub agent_type: String,
    /// The short task description Claude gave the agent.
    pub description: String,
    /// Driven by the hooks Claude runs inside the agent; done once the session's process is gone.
    pub status: SessionStatus,
    /// Set when the agent was started by another agent rather than by the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<String>,
    /// The user stopped it before it finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<bool>,
    /// The tool it is running (or last ran), when its latest step was a tool call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// One line on its latest step: what the tool acted on, or what it said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// Background commands it is waiting on, having ended its turn. Each wakes it
    /// when it finishes, so it reads as working meanwhile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<u32>,
    pub tool_count: u32,
    pub started_at: f64,
    pub updated_at: f64,
}

/// Everything the UI needs to draw a card: the board node, and what's known
/// about its session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCard {
    #[serde(flatten)]
    pub node: BoardNode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<SessionMeta>,
    pub status: SessionStatus,
    /// Whether a claude process is currently running for this session.
    pub live: bool,
    /// Subagents of the current run, oldest first: those still running, and those
    /// that finished since the last prompt. Active Claude cards only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<AgentInfo>>,
    /// How many subagents the session has started in all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_count: Option<u32>,
    /// The files the session and its agents changed with Claude's file
    /// tools, relative to the repository's root, first changed first. Active
    /// Claude cards that changed any only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_files: Option<Vec<String>>,
    /// What Claude last reported about the session's model, context and cost. Claude cards only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<SessionUsage>,
    /// What the session started that listens on a port, for its drawer (DRAWER-020).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<CardServer>,
}

/// What Claude Code reports to its status line, which sessions started from
/// the app send to us instead of drawing in the terminal. Numbers are passed
/// on as Claude reports them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUsage {
    /// e.g. Opus 5.5
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The effort level it thinks at, e.g. `high`; none for a model that
    /// takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Share of the context window in use, 0–100. Unknown before the first reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_percent: Option<f64>,
    /// Tokens in the context window, and its size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_size: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Time the session has been running as of `at`, carried across resumes.
    /// It keeps counting while the process is live.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    pub at: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionOptions {
    pub x: f64,
    pub y: f64,
    /// Defaults to claude. Terminals ignore name, initial_prompt and parents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<SessionKind>,
    /// Display name passed to `claude --name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// First message sent to the new session (used by the merge feature).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parents: Option<Vec<String>>,
    /// Runs this project action: its prompt, auto mode and board tools. Claude sessions only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    /// The card starts expanded on the board, showing its terminal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// Runs in auto mode: Claude Code approves routine steps by itself and blocks risky ones. Claude sessions only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_mode: Option<bool>,
    /// The view on this board whose page started it. Claude sessions only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_view: Option<String>,
    /// The model it runs on, a [`SessionModel`] alias; Claude Code's default
    /// when none. Claude sessions only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard it thinks, a [`SessionEffort`] level; Claude Code's default
    /// for the model when none. Claude sessions only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Starts it as a fork of another session's conversation, up to one of
    /// its messages (SESS-222). Claude sessions only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkFrom>,
}

/// Where a forked session's conversation comes from (SESS-222).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkFrom {
    pub session_id: String,
    /// The transcript `uuid` of the last message it keeps.
    pub message_id: String,
}

string_enum! {
    /// The models a session can be started on, as `claude --model` aliases,
    /// the most capable first.
    pub enum SessionModel {
        Fable = "fable",
        Opus = "opus",
        Sonnet = "sonnet",
        Haiku = "haiku",
    }
}

impl SessionModel {
    /// How it's named to the user.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fable => "Fable",
            Self::Opus => "Opus",
            Self::Sonnet => "Sonnet",
            Self::Haiku => "Haiku",
        }
    }

    /// What it's for, in a few words (MODEL-003).
    pub const fn blurb(self) -> &'static str {
        match self {
            Self::Fable => "Most capable, hardest work",
            Self::Opus => "Complex, long-running work",
            Self::Sonnet => "Everyday work",
            Self::Haiku => "Fastest, for quick tasks",
        }
    }

    /// Whether Claude Code lets it think with an effort level: Haiku has none.
    pub const fn takes_effort(self) -> bool {
        !matches!(self, Self::Haiku)
    }

    /// The model a status line names (`Opus 5.5`, `claude-opus-5-5`), by
    /// its family.
    pub fn of_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        Self::ALL.iter().copied().find(|m| name.contains(m.as_str()))
    }
}

/// A change to a Claude card's model or its effort (MODEL-010).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSwitch {
    /// None is Claude Code's own default.
    Model(Option<SessionModel>),
    /// None is the model's own default, Claude Code's `auto`.
    Effort(Option<SessionEffort>),
}

impl ModelSwitch {
    /// The card's change, to save.
    pub fn patch(self, session_id: &str) -> crate::NodePatch {
        let (model, effort) = match self {
            Self::Model(model) => (Some(model.map(|m| m.as_str().to_owned())), None),
            Self::Effort(effort) => (None, Some(effort.map(|e| e.as_str().to_owned()))),
        };
        crate::NodePatch {
            session_id: session_id.to_owned(),
            model,
            effort,
            ..crate::NodePatch::default()
        }
    }
}

string_enum! {
    /// How hard Claude thinks, as `claude --effort` levels, least first.
    pub enum SessionEffort {
        Low = "low",
        Medium = "medium",
        High = "high",
        XHigh = "xhigh",
        Max = "max",
    }
}

impl SessionEffort {
    /// How it's named to the user.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::XHigh => "Extra high",
            Self::Max => "Max",
        }
    }

    /// Its name where there's little room.
    pub const fn short(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Med",
            Self::High => "High",
            Self::XHigh => "XHigh",
            Self::Max => "Max",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryResult {
    pub session_id: String,
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

string_enum! {
    /// Where a session's summary has got to.
    pub enum SummarizePhase {
        Queued = "queued",
        Running = "running",
        Done = "done",
        Error = "error",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummarizeProgress {
    pub request_id: String,
    pub session_id: String,
    pub phase: SummarizePhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub name: String,
    /// What the call acted on, in one line: a command, a file name, a pattern.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

string_enum! {
    /// Who said a transcript message.
    pub enum MessageRole {
        User = "user",
        Assistant = "assistant",
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptMessage {
    pub role: MessageRole,
    pub text: String,
    pub timestamp: f64,
    /// Names of tools Claude called in this message, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// The same calls with what each acted on; agent transcripts only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<Vec<ToolCall>>,
    /// A note from Claude Code rather than a message, such as a background task finishing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<bool>,
    /// On a server session, the member who sent this user turn, by GitHub
    /// login (SRV-142).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionResult {
    /// Buffered terminal output to replay into a fresh terminal.
    pub replay: String,
    pub live: bool,
}
