//! A consultant's copy as the asker's chat follows it (CONS-032, CONS-033):
//! its transcript in the session's subagents folder, read as it grows into
//! one answer a round, and what the asker's own transcript says of it (the
//! Agent call's result, its task notifications).

use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::chunk::read_chunk;
use crate::lines::Json;
use crate::parse::HANDBACK_TOOL;
use crate::paths::is_agent_id;
use crate::value::{as_str, field, truthy};

static AGENT_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"agentId:\s*([\w-]+)").expect("a valid pattern"));
static TASK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<task-id>\s*([^<\s]+)\s*</task-id>").expect("a valid pattern"));
static TOOL_USE_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<tool-use-id>\s*([^<\s]+)\s*</tool-use-id>").expect("a valid pattern"));

/// A copy the chat follows.
pub(crate) struct Copy {
    /// Its transcript; none in a chat that's fed (a server's, SRV-166).
    path: Option<PathBuf>,
    file: String,
    offset: u64,
    partial: String,
    /// One for each round it was asked, with its answer once it gave one.
    pub answers: Vec<Option<String>>,
    /// The round being read has its hand-back: that's its answer.
    handed_back: bool,
    /// The assistant message being read, and its words so far.
    message: String,
    words: Vec<String>,
    /// Each ask that reached it, in order: the chat entry that shows it and
    /// its round there.
    pub asks: Vec<(usize, usize)>,
    /// Its consultant's name.
    pub consultant: String,
    /// Its asks changed since its answers were last put in the chat.
    pub dirty: bool,
}

impl Copy {
    pub fn new(path: Option<PathBuf>, entry: usize, consultant: &str) -> Self {
        Self {
            path,
            file: String::new(),
            offset: 0,
            partial: String::new(),
            answers: Vec::new(),
            handed_back: false,
            message: String::new(),
            words: Vec::new(),
            asks: vec![(entry, 0)],
            consultant: consultant.to_owned(),
            dirty: true,
        }
    }

    /// Reads what its transcript gained; true when that was anything. A
    /// transcript that was replaced is read again from the start (CHAT-003).
    /// Only one `owner` owns, when there's one (18 SRV-254).
    pub fn read(&mut self, owner: Option<u32>) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let chunk = read_chunk(path, owner, &self.file, self.offset, u64::MAX);
        if chunk.restart {
            self.partial.clear();
            self.answers.clear();
            self.handed_back = false;
            self.message.clear();
            self.words.clear();
        }
        self.file = chunk.file;
        self.offset = chunk.offset;
        if chunk.text.is_empty() {
            return chunk.restart;
        }
        self.partial.push_str(&chunk.text);
        if let Some(nl) = self.partial.rfind('\n') {
            let whole: String = self.partial.drain(..=nl).collect();
            for raw in whole.split('\n').filter(|raw| !raw.is_empty()) {
                if let Ok(Value::Object(line)) = nodus_domain::json::from_str::<Value>(raw) {
                    self.apply(&line);
                }
            }
        }
        true
    }

    /// CONS-033: a round starts with the copy's prompt (its first user line
    /// that isn't Claude Code's) or with what the asker sent it later, which
    /// Claude Code hands it as from "the coordinator".
    fn apply(&mut self, line: &Json) {
        match as_str(line.get("type")) {
            Some("user") if !has_results(line) => {
                let asked = if self.answers.is_empty() {
                    !truthy(line.get("isMeta"))
                } else {
                    from_asker(line.get("origin"))
                };
                if asked {
                    self.start_round();
                }
            }
            Some("attachment") => {
                let attachment = line.get("attachment");
                if as_str(field(attachment, "type")) == Some("queued_command")
                    && from_asker(field(attachment, "origin"))
                {
                    self.start_round();
                }
            }
            Some("assistant") if !truthy(line.get("isApiErrorMessage")) => self.assistant(line),
            _ => {}
        }
    }

    fn start_round(&mut self) {
        self.answers.push(None);
        self.handed_back = false;
        self.words.clear();
    }

    /// CONS-033: a round's answer is the copy's hand-back (`SubagentHandback`,
    /// what the asker got), else the words of its message that ended the
    /// round.
    fn assistant(&mut self, line: &Json) {
        if self.answers.is_empty() {
            self.start_round();
        }
        let message = line.get("message");
        let id = as_str(field(message, "id")).unwrap_or_default();
        if id != self.message {
            id.clone_into(&mut self.message);
            self.words.clear();
        }
        let blocks = match field(message, "content") {
            Some(Value::String(text)) => vec![serde_json::json!({ "type": "text", "text": text })],
            Some(Value::Array(blocks)) => blocks.clone(),
            _ => Vec::new(),
        };
        for block in &blocks {
            match as_str(field(Some(block), "type")) {
                Some("text") => {
                    let text = as_str(field(Some(block), "text")).unwrap_or_default().trim();
                    if !text.is_empty() {
                        self.words.push(text.to_owned());
                    }
                }
                Some("tool_use") if as_str(field(Some(block), "name")) == Some(HANDBACK_TOOL) => {
                    if let Some(handed) = as_str(field(field(Some(block), "input"), "message")) {
                        self.handed_back = true;
                        self.set_answer(handed.to_owned());
                    }
                }
                _ => {}
            }
        }
        let ended = as_str(field(message, "stop_reason")).is_some_and(|stop| stop != "tool_use");
        if ended && !self.handed_back && !self.words.is_empty() {
            self.set_answer(self.words.join("\n\n"));
        }
    }

    fn set_answer(&mut self, answer: String) {
        if let Some(last) = self.answers.last_mut() {
            *last = Some(answer);
        }
    }
}

/// Whether a user line carries tool results.
fn has_results(line: &Json) -> bool {
    matches!(field(line.get("message"), "content"), Some(Value::Array(blocks))
        if blocks.iter().any(|b| as_str(field(Some(b), "type")) == Some("tool_result")))
}

/// What the asking session sent the copy with SendMessage: Claude Code says
/// it's from "the coordinator".
fn from_asker(origin: Option<&Value>) -> bool {
    as_str(field(origin, "kind")) == Some("coordinator")
}

/// The copy an Agent call started, from its result: `toolUseResult.agentId`,
/// else the `agentId:` its words name.
pub(crate) fn launched(line: &Json, text: &str) -> Option<String> {
    as_str(field(line.get("toolUseResult"), "agentId"))
        .map(str::to_owned)
        .or_else(|| AGENT_ID.captures(text).map(|c| c[1].to_owned()))
        .filter(|id| is_agent_id(id))
}

/// Whether an Agent call's result says its copy went to the background, so
/// its answer comes later rather than in the result (`-p` waits for it).
pub(crate) fn in_background(line: &Json, text: &str) -> bool {
    as_str(field(line.get("toolUseResult"), "status")) == Some("async_launched")
        || truthy(field(line.get("toolUseResult"), "isAsync"))
        || text.starts_with("Async agent launched")
}

/// A task notification's task (a copy's agent id) and the call that started
/// what it ended.
pub(crate) fn notified(text: &str) -> (Option<String>, Option<String>) {
    let take = |re: &Regex| re.captures(text).map(|c| c[1].to_owned());
    (take(&TASK_ID), take(&TOOL_USE_ID))
}

/// The transcript of a session's subagent, beside the session's own
/// (SESS-006): `<session>/subagents/agent-<id>.jsonl`. None for an id that
/// isn't one (SESS-008).
pub(crate) fn agent_file(session_file: &std::path::Path, agent_id: &str) -> Option<PathBuf> {
    is_agent_id(agent_id).then(|| {
        session_file
            .with_extension("")
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl"))
    })
}
