//! A session's transcript read as a chat, for the chat view (CHAT-001…CHAT-020
//! in spec 16): the user's prompts, Claude's words as Markdown, each tool
//! call as a line, and the charts, forms and pages Claude shows, in the order
//! the transcript has them.
//!
//! [`ChatLog`] follows one transcript as Claude Code appends to it: each
//! [`ChatLog::refresh`] reads only the lines added since the last one (each
//! [`ChatLog::feed`], for a transcript read elsewhere, takes them), and a
//! tool's result, or the answers to a form, update the entry they belong to
//! in place.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use nodus_domain::{
    Answers, ChatChunk, ChatEntry, Consult, ConsultRound, LineChanges, consultant_of, is_passing_api_error, js,
    queued_text,
};
use nodus_visual::{Segment, split_fences};
use regex::Regex;
use serde_json::Value;

pub use crate::chunk::{CHAT_CHUNK_BYTES, CHAT_MAX_BYTES, read_chunk};
use crate::consult::{Copy, agent_file, in_background, launched, notified};
use crate::lines::Json;
use crate::parse::{describe_tool_use, message_text, prompt_full, task_notification, time_of, tool_name, user_text};
use crate::peers::bare;
use crate::slash::{SlashCommand, listed_skills};
use crate::value::{as_str, field, truthy};

/// How the user's words reached Claude.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Via {
    /// Typed at its prompt.
    Typed,
    /// Handed over by the Stop hook from the queue (CHAT-006).
    Queued,
    /// Sent while it worked, taken at its next step (CHAT-050).
    MidTurn,
}

/// The board tools' server, as its tools are named: `mcp__nodus__show_visual`.
const OUR_TOOLS: &str = "mcp__nodus__";

/// A call to one of the project's consultants: the chat entry that shows
/// its round, and for a SendMessage, the copy it went to (CONS-030,
/// CONS-034).
#[derive(Clone)]
struct ConsultCall {
    entry: usize,
    round: usize,
    copy: Option<String>,
}

/// A notice's text is cut to this many characters (CHAT-015).
const NOTICE_MAX_CHARS: usize = 2000;

/// A notice's words: its terminal colours taken out, trimmed and cut
/// (CHAT-015); none when nothing's left.
fn notice_text(text: &str) -> Option<String> {
    let text = ANSI.replace_all(text, "");
    let text = js::trim(&text);
    if text.is_empty() {
        return None;
    }
    Some(if text.chars().count() > NOTICE_MAX_CHARS {
        let cut: String = text.chars().take(NOTICE_MAX_CHARS).collect();
        format!("{}…", cut.trim_end())
    } else {
        text.to_owned()
    })
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("a valid pattern"));
static LOCAL_OUTPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<local-command-std(?:out|err)>(.*?)</local-command-std(?:out|err)>").expect("a valid pattern")
});

/// One session's transcript as a chat, kept up to date as the file grows.
pub struct ChatLog {
    /// The transcript on this computer; none for one read elsewhere and fed
    /// in (a session on a server, SRV-166).
    path: Option<PathBuf>,
    /// Whose transcripts are read: no one else's (18 SRV-254).
    owner: Option<u32>,
    /// The file the last read was from ([`ChatChunk::file`]).
    file: String,
    /// Where the next read starts.
    offset: u64,
    /// The start of a line too long for one read, until its newline comes.
    partial: String,
    entries: Vec<ChatEntry>,
    /// Entries a later line can change, by id: tool calls, forms and pages.
    by_id: HashMap<String, usize>,
    /// Page entries by the view they put up, for their answers.
    pages: HashMap<String, usize>,
    version: u64,
    snapshot: Option<(u64, Arc<[ChatEntry]>)>,
    /// The skills Claude Code last listed for the session (CHAT-043).
    skills: Arc<[SlashCommand]>,
    /// The consultants' copies this session asked, by agent id (CONS-032).
    copies: HashMap<String, Copy>,
    /// Calls to consultants, by their `tool_use` id.
    consult_calls: HashMap<String, ConsultCall>,
}

impl ChatLog {
    /// A chat of the transcript at `file`, read on the first [`Self::refresh`]
    /// when `owner` owns it, if there's one, and never through a link in its
    /// place (18 SRV-254).
    pub fn new(file: PathBuf, owner: Option<u32>) -> Self {
        Self::with(Some(file), owner)
    }

    /// A chat of a transcript read elsewhere, whose reads come to
    /// [`Self::feed`] (SRV-166).
    pub fn fed() -> Self {
        Self::with(None, None)
    }

    fn with(path: Option<PathBuf>, owner: Option<u32>) -> Self {
        Self {
            path,
            owner,
            file: String::new(),
            offset: 0,
            partial: String::new(),
            entries: Vec::new(),
            by_id: HashMap::new(),
            pages: HashMap::new(),
            version: 0,
            snapshot: None,
            skills: Arc::from(Vec::new()),
            copies: HashMap::new(),
            consult_calls: HashMap::new(),
        }
    }

    /// Reads what the transcript gained since the last call. True when the
    /// chat changed. A missing file is an empty chat (CHAT-001); a file that
    /// shrank or another in its place was replaced, so it's read again from
    /// the start (CHAT-003). The consultants' copies it asked are read too
    /// (CONS-032). Nothing for a chat that's fed.
    pub fn refresh(&mut self) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let chunk = read_chunk(path, self.owner, &self.file, self.offset, u64::MAX);
        let changed = self.feed(chunk);
        self.read_copies() || changed
    }

    /// The file and offset the next read starts from, to ask for what the
    /// transcript gained since ([`read_chunk`]).
    pub fn at(&self) -> (String, u64) {
        (self.file.clone(), self.offset)
    }

    /// Takes what a read of the transcript gave, from [`read_chunk`] here or
    /// `session:chat` on a server (SRV-166): a chunk that starts over clears
    /// the chat first (CHAT-003), and a line's start waits for its rest.
    /// True when the chat changed.
    pub fn feed(&mut self, chunk: ChatChunk) -> bool {
        let before = self.version;
        if chunk.restart {
            *self = Self {
                version: self.version + 1,
                ..Self::with(self.path.take(), self.owner)
            };
        }
        self.file = chunk.file;
        self.offset = chunk.offset;
        self.partial.push_str(&chunk.text);
        if let Some(nl) = self.partial.rfind('\n') {
            let whole: String = self.partial.drain(..=nl).collect();
            for raw in whole.split('\n').filter(|raw| !raw.is_empty()) {
                // Malformed lines, and lines that aren't objects, add nothing.
                if let Ok(Value::Object(line)) = nodus_domain::json::from_str::<Value>(raw) {
                    self.apply(&line);
                }
            }
        }
        self.version != before
    }

    /// Everything the chat shows, oldest first.
    pub fn entries(&self) -> &[ChatEntry] {
        &self.entries
    }

    /// The entries as one shared list, made again only after a change.
    pub fn snapshot(&mut self) -> Arc<[ChatEntry]> {
        match &self.snapshot {
            Some((version, entries)) if *version == self.version => Arc::clone(entries),
            _ => {
                let entries: Arc<[ChatEntry]> = self.entries.clone().into();
                self.snapshot = Some((self.version, Arc::clone(&entries)));
                entries
            }
        }
    }

    /// Goes up by one with every change.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// CHAT-043: the skills Claude Code listed in the transcript, made again
    /// only when a new listing comes.
    pub fn skills(&self) -> Arc<[SlashCommand]> {
        Arc::clone(&self.skills)
    }

    fn push(&mut self, entry: ChatEntry) {
        match &entry {
            ChatEntry::Tool { id, .. }
            | ChatEntry::Visual { id, .. }
            | ChatEntry::Questions { id, .. }
            | ChatEntry::Page { id, .. } => {
                self.by_id.insert(id.clone(), self.entries.len());
            }
            _ => {}
        }
        self.entries.push(entry);
        self.version += 1;
    }

    fn notice(&mut self, id: String, at: f64, text: &str) {
        if let Some(text) = notice_text(text) {
            self.push(ChatEntry::Notice { id, at, text });
        }
    }

    fn apply(&mut self, line: &Json) {
        // CHAT-004: a subagent's lines are its own.
        if truthy(line.get("isSidechain")) {
            return;
        }
        let at = time_of(line).unwrap_or(0.0);
        let uuid = as_str(line.get("uuid")).unwrap_or_default().to_owned();
        match as_str(line.get("type")) {
            Some("user") => self.user(line, uuid, at),
            Some("assistant") => self.assistant(line, &uuid, at),
            Some("system") => self.system(line, uuid, at),
            Some("attachment") => self.attachment(line, uuid, at),
            _ => {}
        }
    }

    fn attachment(&mut self, line: &Json, uuid: String, at: f64) {
        let attachment = line.get("attachment");
        match as_str(field(attachment, "type")) {
            Some("skill_listing") => self.skill_listing(attachment),
            Some("queued_command") => {
                // CONS-035: a copy's notification, taken in while Claude worked.
                if as_str(field(attachment, "commandMode")) == Some("task-notification") {
                    self.consult_notified(as_str(field(attachment, "prompt")).unwrap_or_default());
                }
                self.mid_turn(attachment, uuid, at);
            }
            _ => {}
        }
    }

    /// CHAT-050: what the user sent while Claude worked, which Claude Code
    /// hands it at its next step. Another session's message (`isMeta`, a
    /// `peer` origin) and a background task's notification aren't the
    /// user's.
    fn mid_turn(&mut self, attachment: Option<&Value>, uuid: String, at: f64) {
        if as_str(field(attachment, "commandMode")) != Some("prompt") || truthy(field(attachment, "isMeta")) {
            return;
        }
        let origin = field(field(attachment, "origin"), "kind");
        if truthy(origin) && origin.and_then(Value::as_str) != Some("human") {
            return;
        }
        let Some(prompt) = as_str(field(attachment, "prompt")) else {
            return;
        };
        let words = prompt_full(prompt);
        if !words.is_empty() {
            self.user_said(uuid, at, words, Via::MidTurn);
        }
    }

    /// CHAT-043: Claude Code lists the skills it offers when the session
    /// starts, and lists those added later as they come.
    fn skill_listing(&mut self, attachment: Option<&Value>) {
        let Some(Value::Array(names)) = field(attachment, "names") else {
            return;
        };
        let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
        let content = as_str(field(attachment, "content")).unwrap_or_default();
        let listed = listed_skills(&names, content);
        let skills: Vec<SlashCommand> = if truthy(field(attachment, "isInitial")) {
            listed
        } else {
            let mut skills = self.skills.to_vec();
            for skill in listed {
                if !skills.iter().any(|s| s.name == skill.name) {
                    skills.push(skill);
                }
            }
            skills
        };
        self.skills = skills.into();
    }

    fn user(&mut self, line: &Json, uuid: String, at: f64) {
        let content = field(line.get("message"), "content");
        // CHAT-008: a tool's result finishes its call's line.
        if let Some(Value::Array(blocks)) = content {
            let mut results = false;
            for block in blocks
                .iter()
                .filter(|b| as_str(field(Some(b), "type")) == Some("tool_result"))
            {
                results = true;
                let Some(id) = as_str(field(Some(block), "tool_use_id")) else {
                    continue;
                };
                let failed = truthy(field(Some(block), "is_error"));
                let text = result_text(field(Some(block), "content"));
                if !self.consult_result(line, id, failed, field(Some(block), "content")) {
                    self.finish_tool(id, failed, &text);
                }
            }
            if results {
                return;
            }
        }
        let text = message_text(line);
        let trimmed = js::trim(&text);
        // CHAT-006: a queued prompt, handed to Claude by the Stop hook.
        if let Some(words) = queued_text(trimmed) {
            let words = js::trim(words).to_owned();
            self.user_said(uuid, at, words, Via::Queued);
            return;
        }
        if truthy(line.get("isMeta")) || truthy(line.get("isCompactSummary")) {
            return;
        }
        // CHAT-012
        if trimmed.starts_with("[Request interrupted") {
            self.notice(uuid, at, "Interrupted");
            return;
        }
        // CHAT-013; CONS-035: a consultant's copy's isn't shown.
        if let Some(note) = task_notification(line) {
            if !self.consult_notified(&text) {
                self.notice(uuid, at, &note);
            }
            return;
        }
        // CHAT-014: what a slash command printed.
        if trimmed.contains("<local-command-std") {
            let out: Vec<String> = LOCAL_OUTPUT
                .captures_iter(trimmed)
                .map(|c| js::trim(&c[1]).to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            self.notice(uuid, at, &out.join("\n"));
            return;
        }
        // CHAT-005
        let Some(said) = user_text(line, false) else {
            return;
        };
        let mut words = prompt_full(&said.text);
        let images = match content {
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter(|b| as_str(field(Some(b), "type")) == Some("image"))
                .count(),
            _ => 0,
        };
        if images > 0 {
            let label = if images == 1 {
                "[1 image]".to_owned()
            } else {
                format!("[{images} images]")
            };
            words = if words.is_empty() {
                label
            } else {
                format!("{words}\n\n{label}")
            };
        }
        self.user_said(uuid, at, words, Via::Typed);
    }

    /// CHAT-007: a message that answers a form or a page marks it answered.
    fn user_said(&mut self, id: String, at: f64, text: String, via: Via) {
        let answers = Answers::from_message(&text);
        if let Some(answers) = &answers {
            self.mark_answered(&answers.to, &answers.answers);
        }
        self.push(ChatEntry::User {
            id,
            at,
            text,
            queued: via == Via::Queued,
            mid_turn: via == Via::MidTurn,
            answers,
        });
    }

    fn mark_answered(&mut self, to: &str, answers: &Value) {
        let index = self.by_id.get(to).or_else(|| self.pages.get(to)).copied();
        let Some(entry) = index.and_then(|i| self.entries.get_mut(i)) else {
            return;
        };
        match entry {
            ChatEntry::Questions { answered, .. } | ChatEntry::Page { answered, .. } => {
                *answered = Some(answers.clone());
                self.version += 1;
            }
            _ => {}
        }
    }

    fn assistant(&mut self, line: &Json, uuid: &str, at: f64) {
        // CHAT-016
        if truthy(line.get("isApiErrorMessage")) {
            if let Some(text) = notice_text(&message_text(line)) {
                let passing = as_str(line.get("error")).is_some_and(is_passing_api_error);
                self.push(ChatEntry::Error {
                    id: uuid.to_owned(),
                    at,
                    text,
                    passing,
                });
            }
            return;
        }
        let blocks = match field(line.get("message"), "content") {
            Some(Value::String(text)) => vec![serde_json::json!({ "type": "text", "text": text })],
            Some(Value::Array(blocks)) => blocks.clone(),
            _ => return,
        };
        for (i, block) in blocks.iter().enumerate() {
            match as_str(field(Some(block), "type")) {
                Some("text") => {
                    let text = as_str(field(Some(block), "text")).unwrap_or_default();
                    self.text(&format!("{uuid}:{i}"), at, text);
                }
                Some("tool_use") => self.tool_use(block, at),
                // CHAT-011: thinking isn't shown.
                _ => {}
            }
        }
    }

    /// CHAT-009: Claude's words, with fenced `visual` and `questions` blocks
    /// taken out and shown as what they describe.
    fn text(&mut self, id: &str, at: f64, text: &str) {
        for (j, segment) in split_fences(text).into_iter().enumerate() {
            let id = format!("{id}:{j}");
            match segment {
                Segment::Markdown(markdown) => {
                    let markdown = js::trim(&markdown).to_owned();
                    if !markdown.is_empty() {
                        self.push(ChatEntry::Text { id, at, markdown });
                    }
                }
                Segment::Visual(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(spec) => self.push(ChatEntry::Visual { id, at, spec }),
                    Err(err) => self.notice(id, at, &format!("A visual block isn’t valid JSON: {err}")),
                },
                Segment::Questions(raw) => match serde_json::from_str::<Value>(&raw) {
                    Ok(spec) => self.push(ChatEntry::Questions {
                        id,
                        at,
                        spec,
                        answered: None,
                    }),
                    Err(err) => self.notice(id, at, &format!("A questions block isn’t valid JSON: {err}")),
                },
            }
        }
    }

    /// CHAT-010: the board tools that show something become what they show;
    /// every other tool is a line.
    fn tool_use(&mut self, block: &Value, at: f64) {
        let Some(id) = as_str(field(Some(block), "id")).map(str::to_owned) else {
            return;
        };
        let name = as_str(field(Some(block), "name")).unwrap_or_default();
        let input = field(Some(block), "input").cloned().unwrap_or(Value::Null);
        // CONS-030: an Agent call to a consultant is a consultation.
        if matches!(name, "Agent" | "Task")
            && let Some(consultant) = as_str(input.get("subagent_type")).and_then(consultant_of)
        {
            let ask = as_str(input.get("prompt")).unwrap_or_default();
            self.consult_calls.insert(
                id.clone(),
                ConsultCall {
                    entry: self.entries.len(),
                    round: 0,
                    copy: None,
                },
            );
            self.push(ChatEntry::Consult {
                id,
                at,
                consult: Consult {
                    consultant: consultant.to_owned(),
                    rounds: vec![ConsultRound::asked(ask)],
                },
            });
            return;
        }
        // CONS-034: SendMessage to a copy is another round with it.
        if name == "SendMessage"
            && let Some(copy) = as_str(input.get("to"))
                .map(bare)
                .filter(|to| self.copies.contains_key(*to))
        {
            let ask = match input.get("message") {
                Some(Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            self.send_to_copy(id, at, copy.to_owned(), &ask);
            return;
        }
        let ours = name.starts_with(OUR_TOOLS);
        let entry = match (ours, tool_name(name)) {
            (true, "show_visual") => ChatEntry::Visual {
                id,
                at,
                spec: input.get("visual").cloned().unwrap_or(input),
            },
            (true, "ask") => ChatEntry::Questions {
                id,
                at,
                spec: input,
                answered: None,
            },
            (true, "show_page" | "create_view") => ChatEntry::Page {
                id,
                at,
                title: as_str(input.get("title")).unwrap_or("A page").to_owned(),
                view_id: None,
                answered: None,
            },
            _ => {
                let call = describe_tool_use(block);
                let changes = line_changes(&call.name, &input);
                ChatEntry::Tool {
                    id,
                    at,
                    name: call.name,
                    detail: call.detail.unwrap_or_default(),
                    failed: false,
                    done: false,
                    changes,
                }
            }
        };
        self.push(entry);
    }

    fn finish_tool(&mut self, id: &str, failed: bool, result: &str) {
        let Some(&index) = self.by_id.get(id) else {
            return;
        };
        let entry = &mut self.entries[index];
        match entry {
            ChatEntry::Tool { failed: f, done, .. } => {
                *f = failed;
                *done = true;
            }
            // CHAT-010: a show the board turned down is a failed call's line.
            ChatEntry::Visual { .. } | ChatEntry::Questions { .. } | ChatEntry::Page { .. } if failed => {
                let name = match entry {
                    ChatEntry::Visual { .. } => "show_visual",
                    ChatEntry::Questions { .. } => "ask",
                    _ => "show_page",
                };
                *entry = ChatEntry::Tool {
                    id: id.to_owned(),
                    at: entry.at(),
                    name: name.to_owned(),
                    detail: first_line(result),
                    failed: true,
                    done: true,
                    changes: None,
                };
            }
            ChatEntry::Page { view_id, .. } => {
                let view = serde_json::from_str::<Value>(js::trim(result))
                    .ok()
                    .and_then(|v| v.get("view_id").and_then(Value::as_str).map(str::to_owned));
                if let Some(view) = view {
                    self.pages.insert(view.clone(), index);
                    *view_id = Some(view);
                }
            }
            _ => return,
        }
        self.version += 1;
    }

    /// CONS-034: a round sent to a copy joins its block when that's the
    /// chat's last entry; after anything else, it starts a block of its own.
    fn send_to_copy(&mut self, id: String, at: f64, copy_id: String, ask: &str) {
        let Some(copy) = self.copies.get_mut(&copy_id) else {
            return;
        };
        let last = self.entries.len().checked_sub(1);
        let joins = copy.asks.last().is_some_and(|&(entry, _)| Some(entry) == last);
        let at_entry = match (joins, last, self.entries.last_mut()) {
            (true, Some(entry), Some(ChatEntry::Consult { consult, .. })) => {
                consult.rounds.push(ConsultRound::asked(ask));
                self.version += 1;
                Some((entry, consult.rounds.len() - 1))
            }
            _ => None,
        };
        let (entry, round) = at_entry.unwrap_or((self.entries.len(), 0));
        copy.asks.push((entry, round));
        copy.dirty = true;
        let consultant = copy.consultant.clone();
        self.consult_calls.insert(
            id.clone(),
            ConsultCall {
                entry,
                round,
                copy: Some(copy_id),
            },
        );
        if at_entry.is_none() {
            self.push(ChatEntry::Consult {
                id,
                at,
                consult: Consult {
                    consultant,
                    rounds: vec![ConsultRound::asked(ask)],
                },
            });
        }
    }

    /// CONS-032, CONS-036: a consultant call's result. The Agent call's
    /// names its copy, whose transcript the chat then follows (or, under
    /// `-p`, is the answer); a failed call's error is its round's.
    fn consult_result(&mut self, line: &Json, id: &str, failed: bool, content: Option<&Value>) -> bool {
        let Some(call) = self.consult_calls.get(id).cloned() else {
            return false;
        };
        let text = result_text(content);
        if failed {
            if let Some(copy) = call.copy.as_ref().and_then(|c| self.copies.get_mut(c)) {
                copy.asks.retain(|&ask| ask != (call.entry, call.round));
                copy.dirty = true;
            }
            if let Some(round) = self.round_mut(call.entry, call.round) {
                round.failed = Some(first_line(&text));
            }
        } else if call.copy.is_none() {
            let consultant = match self.entries.get(call.entry) {
                Some(ChatEntry::Consult { consult, .. }) => consult.consultant.clone(),
                _ => String::new(),
            };
            if let Some(agent) = launched(line, &text) {
                let path = self.path.as_deref().and_then(|p| agent_file(p, &agent));
                self.copies.insert(agent, Copy::new(path, call.entry, &consultant));
            }
            if !in_background(line, &text) {
                let answer = first_text(content);
                if let Some(round) = self.round_mut(call.entry, call.round) {
                    round.set_answer(&answer);
                }
            }
        }
        self.version += 1;
        true
    }

    /// CONS-035: a task notification from a consultant's copy folds into its
    /// block: the round it ended, unanswered, stopped. True when it was a
    /// copy's.
    fn consult_notified(&mut self, text: &str) -> bool {
        let (task, call) = notified(text);
        if let Some(call) = call.and_then(|c| self.consult_calls.get(&c).cloned()) {
            if let Some(round) = self.round_mut(call.entry, call.round)
                && round.answer.is_none()
                && !round.stopped
            {
                round.stopped = true;
                self.version += 1;
            }
            return true;
        }
        task.is_some_and(|task| self.copies.contains_key(&task))
    }

    fn round_mut(&mut self, entry: usize, round: usize) -> Option<&mut ConsultRound> {
        match self.entries.get_mut(entry) {
            Some(ChatEntry::Consult { consult, .. }) => consult.rounds.get_mut(round),
            _ => None,
        }
    }

    /// CONS-032, CONS-033: reads what the copies' transcripts gained and puts
    /// each round's answer in its block. True when the chat changed.
    fn read_copies(&mut self) -> bool {
        let before = self.version;
        let mut answers = Vec::new();
        for copy in self.copies.values_mut() {
            let read = copy.read(self.owner);
            if !(read || std::mem::take(&mut copy.dirty)) {
                continue;
            }
            for (k, &(entry, round)) in copy.asks.iter().enumerate() {
                if let Some(Some(answer)) = copy.answers.get(k) {
                    answers.push((entry, round, answer.clone()));
                }
            }
        }
        for (entry, round, answer) in answers {
            let Some(was) = self.round_mut(entry, round) else {
                continue;
            };
            let mut now = was.clone();
            now.set_answer(&answer);
            if now != *was {
                *was = now;
                self.version += 1;
            }
        }
        self.version != before
    }

    fn system(&mut self, line: &Json, uuid: String, at: f64) {
        match as_str(line.get("subtype")) {
            // CHAT-017
            Some("compact_boundary") => self.notice(uuid, at, "Earlier messages were summarized to free up context"),
            // CHAT-014
            Some("local_command") => {
                let content = as_str(line.get("content")).unwrap_or_default();
                let out: Vec<String> = LOCAL_OUTPUT
                    .captures_iter(content)
                    .map(|c| js::trim(&c[1]).to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
                self.notice(uuid, at, &out.join("\n"));
            }
            _ => {}
        }
    }
}

/// A tool result's text: its content when that's a string, else its text
/// blocks joined.
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| as_str(field(Some(b), "text")))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool result's first text: what an agent that ran in the foreground
/// answered, before the lines Claude Code adds.
fn first_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .find_map(|b| as_str(field(Some(b), "text")))
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

fn first_line(text: &str) -> String {
    let line = js::trim(text).lines().next().unwrap_or_default();
    crate::parse::truncate(line, 160)
}

/// CHAT-047: the lines an `Edit`, `MultiEdit` or `Write` adds and takes
/// away, from its input: each edit's old and new text compared line by line,
/// and every line of a write added.
fn line_changes(name: &str, input: &Value) -> Option<LineChanges> {
    let (added, removed) = match name {
        "Edit" => diff_lines(as_str(input.get("old_string"))?, as_str(input.get("new_string"))?),
        "MultiEdit" => input.get("edits")?.as_array()?.iter().fold((0, 0), |(a, r), edit| {
            let (added, removed) = diff_lines(
                as_str(edit.get("old_string")).unwrap_or_default(),
                as_str(edit.get("new_string")).unwrap_or_default(),
            );
            (a + added, r + removed)
        }),
        "Write" => (as_str(input.get("content"))?.lines().count() as u32, 0),
        _ => return None,
    };
    Some(LineChanges { added, removed })
}

/// How many lines `new` adds to `old` and takes from it: the lines left
/// once their common start and end are set aside, less those the two still
/// share in order (their longest common run, when that's quick to find).
fn diff_lines(old: &str, new: &str) -> (u32, u32) {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[start..], &new[start..]);
    let end = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (old, new) = (&old[..old.len() - end], &new[..new.len() - end]);
    let shared = if old.len() * new.len() <= 1_000_000 {
        common_lines(old, new)
    } else {
        0
    };
    ((new.len() - shared) as u32, (old.len() - shared) as u32)
}

/// The length of the longest run of lines `a` and `b` share in order.
fn common_lines(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y { diagonal + 1 } else { above.max(row[j]) };
            diagonal = above;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;

    use serde_json::json;

    use super::*;

    #[test]
    fn chat_047_counts_the_lines_an_edit_changes() {
        let edit = json!({"old_string": "a\nb\nc\nd", "new_string": "a\nB\nc\nd\ne"});
        assert_eq!(line_changes("Edit", &edit), Some(LineChanges { added: 2, removed: 1 }));
        let same = json!({"old_string": "x", "new_string": "x"});
        assert_eq!(line_changes("Edit", &same), Some(LineChanges { added: 0, removed: 0 }));
        let multi = json!({"edits": [
            {"old_string": "one", "new_string": "uno"},
            {"old_string": "two\nthree", "new_string": ""},
        ]});
        assert_eq!(
            line_changes("MultiEdit", &multi),
            Some(LineChanges { added: 1, removed: 3 })
        );
        let write = json!({"file_path": "/x", "content": "1\n2\n3\n"});
        assert_eq!(
            line_changes("Write", &write),
            Some(LineChanges { added: 3, removed: 0 })
        );
        assert_eq!(line_changes("Bash", &json!({"command": "ls"})), None);
        // Moved lines count once each way; shared lines in between don't.
        assert_eq!(diff_lines("a\nb\nc", "b\nc\na"), (1, 1));
    }

    struct Transcript {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Transcript {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join("s.jsonl");
            fs::write(&path, "").unwrap();
            Self { _dir: dir, path }
        }

        fn add(&self, lines: &[Value]) {
            let mut file = fs::OpenOptions::new().append(true).open(&self.path).unwrap();
            for line in lines {
                writeln!(file, "{line}").unwrap();
            }
        }

        /// Appends to a subagent's transcript, in the session's subagents
        /// folder (SESS-006).
        fn add_agent(&self, agent: &str, lines: &[Value]) {
            let dir = self.path.with_extension("").join("subagents");
            fs::create_dir_all(&dir).unwrap();
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(format!("agent-{agent}.jsonl")))
                .unwrap();
            for line in lines {
                writeln!(file, "{line}").unwrap();
            }
        }
    }

    fn user(uuid: &str, content: &Value) -> Value {
        json!({ "type": "user", "uuid": uuid, "timestamp": "2026-11-13T10:00:00Z", "message": { "role": "user", "content": content } })
    }

    fn assistant(uuid: &str, block: &Value) -> Value {
        json!({ "type": "assistant", "uuid": uuid, "timestamp": "2026-11-13T10:00:01Z", "message": { "role": "assistant", "content": [block] } })
    }

    fn result(uuid: &str, tool: &str, text: &str, error: bool) -> Value {
        user(
            uuid,
            &json!([{ "type": "tool_result", "tool_use_id": tool, "is_error": error, "content": [{ "type": "text", "text": text }] }]),
        )
    }

    fn kinds(log: &ChatLog) -> Vec<&'static str> {
        log.entries()
            .iter()
            .map(|e| match e {
                ChatEntry::User { .. } => "user",
                ChatEntry::Text { .. } => "text",
                ChatEntry::Tool { .. } => "tool",
                ChatEntry::Visual { .. } => "visual",
                ChatEntry::Questions { .. } => "questions",
                ChatEntry::Page { .. } => "page",
                ChatEntry::Consult { .. } => "consult",
                ChatEntry::Notice { .. } => "notice",
                ChatEntry::Error { .. } => "error",
            })
            .collect()
    }

    // A consultation as Claude Code 2.1.281 writes it (T-82, T-83): the
    // asker's Agent call goes to the background at once, its copy answers
    // with a hand-back (auto mode) or its last words (acceptEdits), and
    // each stop sends the asker a task notification.

    const COPY: &str = "a1b2c3d4e5f6a7b8c";

    fn agent_call(uuid: &str, tool: &str, kind: &str, prompt: &str) -> Value {
        assistant(
            uuid,
            &json!({ "type": "tool_use", "id": tool, "name": "Agent",
                     "input": { "subagent_type": kind, "description": "Ask UX about the empty state", "prompt": prompt } }),
        )
    }

    fn launched(uuid: &str, tool: &str, agent: &str) -> Value {
        let text = format!(
            "Async agent launched successfully.\nagentId: {agent} (internal ID - do not mention to user. Use SendMessage with to: '{agent}' to continue this agent.)"
        );
        let mut line = result(uuid, tool, &text, false);
        line["toolUseResult"] = json!({ "isAsync": true, "status": "async_launched", "agentId": agent });
        line
    }

    fn send(uuid: &str, tool: &str, to: &str, message: &str) -> Value {
        assistant(
            uuid,
            &json!({ "type": "tool_use", "id": tool, "name": "SendMessage",
                     "input": { "to": to, "summary": "Follow up", "message": message } }),
        )
    }

    fn resumed(uuid: &str, tool: &str, agent: &str) -> Value {
        let text =
            format!("{{\"success\":true,\"message\":\"Resuming agent {agent}\",\"resumedAgentId\":\"{agent}\"}}");
        result(uuid, tool, &text, false)
    }

    /// The hand-back as the asker takes it in, which the chat never shows.
    fn handed_back(uuid: &str, agent: &str, report: &str) -> Value {
        let mut line = user(
            uuid,
            &json!(format!(
                "Another Claude session sent a message:\n<agent-message from=\"{agent}\">\n[Subagent hand-back] The report follows:\n  {report}\n</agent-message>"
            )),
        );
        line["isMeta"] = json!(true);
        line["origin"] = json!({ "kind": "peer", "from": agent, "senderTaskId": agent });
        line
    }

    fn notification(agent: &str, tool: &str, status: &str) -> String {
        format!(
            "<task-notification>\n<task-id>{agent}</task-id>\n<tool-use-id>{tool}</tool-use-id>\n<status>{status}</status>\n<summary>Agent \"Ask UX about the empty state\" finished</summary>\n<result>This agent's report was delivered to you as a message.</result>\n</task-notification>"
        )
    }

    fn notified(uuid: &str, agent: &str, tool: &str, status: &str) -> Value {
        let mut line = user(uuid, &json!(notification(agent, tool, status)));
        line["origin"] = json!({ "kind": "task-notification" });
        line
    }

    fn notified_while_working(uuid: &str, agent: &str, tool: &str) -> Value {
        json!({ "type": "attachment", "uuid": uuid, "timestamp": "2026-11-13T10:00:02Z", "attachment": {
            "type": "queued_command", "commandMode": "task-notification", "prompt": notification(agent, tool, "completed") } })
    }

    /// The copy's own lines.
    fn copy_prompt(text: &str) -> Value {
        json!({ "type": "user", "isSidechain": true, "agentId": COPY, "message": { "role": "user", "content": text } })
    }

    fn copy_reminder() -> Value {
        json!({ "type": "user", "isSidechain": true, "isMeta": true, "agentId": COPY,
                "message": { "role": "user", "content": "<system-reminder>\nYour final report is delivered through SubagentHandback.\n</system-reminder>" } })
    }

    fn copy_asked(text: &str) -> Value {
        json!({ "type": "user", "isSidechain": true, "isMeta": true, "agentId": COPY, "origin": { "kind": "coordinator" },
                "message": { "role": "user", "content": format!("The coordinator sent a message while you were working:\n{text}\n\nAddress this before completing your current task.") } })
    }

    fn copy_says(message: &str, block: &Value, stop: Option<&str>) -> Value {
        json!({ "type": "assistant", "isSidechain": true, "agentId": COPY,
                "message": { "id": message, "role": "assistant", "content": [block], "stop_reason": stop } })
    }

    fn copy_reads(message: &str) -> [Value; 2] {
        [
            copy_says(
                message,
                &json!({ "type": "tool_use", "id": format!("r-{message}"), "name": "Read", "input": { "file_path": "/x/brain.md" } }),
                Some("tool_use"),
            ),
            json!({ "type": "user", "isSidechain": true, "agentId": COPY, "message": { "role": "user",
                    "content": [{ "type": "tool_result", "tool_use_id": format!("r-{message}"), "content": "Owner: Sam" }] } }),
        ]
    }

    fn copy_hands_back(message: &str, report: &str) -> Value {
        copy_says(
            message,
            &json!({ "type": "tool_use", "id": format!("h-{message}"), "name": "SubagentHandback", "input": { "message": report } }),
            Some("tool_use"),
        )
    }

    const FIRST: &str = "A button that makes the first profile (brain.md, Empty states).\n\n<consultation>\nsettled: yes\nlesson: Every empty state offers the next step.\n</consultation>";
    const SECOND: &str = "Then a link in the sentence: \u{201c}No profiles yet. Make one.\u{201d}\n\nAssumption: narrow sheets take links, not buttons.\n\n<consultation>\nsettled: yes\nassumption: Narrow sheets take links, not buttons.\n</consultation>";

    fn consult_of(log: &ChatLog, i: usize) -> &Consult {
        match &log.entries()[i] {
            ChatEntry::Consult { consult, .. } => consult,
            other => panic!("not a consultation: {other:?}"),
        }
    }

    #[test]
    fn cons_032_a_consultation_in_two_rounds_is_one_block() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            user("u1", &json!("Write the profiles sheet's empty state")),
            agent_call(
                "a1",
                "c1",
                "nodus:consult-ux",
                "Empty state: a button or a line of text?",
            ),
            launched("r1", "c1", COPY),
        ]);
        t.add_agent(
            COPY,
            &[copy_prompt("Empty state: a button or a line of text?"), copy_reminder()],
        );
        assert!(log.refresh());
        assert_eq!(kinds(&log), ["user", "consult"]);
        let consult = consult_of(&log, 1);
        assert_eq!(consult.consultant, "ux");
        assert_eq!(consult.state(), nodus_domain::ConsultState::Working);
        assert_eq!(consult.rounds[0].ask, "Empty state: a button or a line of text?");

        // Round 1 comes back as a hand-back; the copy's own last words after
        // it, and the asker's copies of both, aren't the answer.
        let [read, read_result] = copy_reads("m1");
        t.add_agent(
            COPY,
            &[
                read,
                read_result,
                copy_hands_back("m2", FIRST),
                copy_says(
                    "m3",
                    &json!({ "type": "text", "text": "I've sent my answer." }),
                    Some("end_turn"),
                ),
            ],
        );
        t.add(&[handed_back("h1", COPY, FIRST), notified("n1", COPY, "c1", "completed")]);
        assert!(log.refresh());
        assert_eq!(kinds(&log), ["user", "consult"]);
        let consult = consult_of(&log, 1);
        assert_eq!(
            consult.rounds[0].answer.as_deref(),
            Some("A button that makes the first profile (brain.md, Empty states).")
        );
        assert_eq!(consult.state(), nodus_domain::ConsultState::Settled);

        // Round 2: SendMessage to the same copy, straight after, joins the
        // block; this time the copy just ends with its answer.
        t.add(&[
            send("a2", "s1", COPY, "The sheet is 280 wide; the button wraps."),
            resumed("r2", "s1", COPY),
        ]);
        t.add_agent(COPY, &[copy_asked("The sheet is 280 wide; the button wraps.")]);
        log.refresh();
        let consult = consult_of(&log, 1);
        assert_eq!(consult.rounds.len(), 2);
        assert_eq!(consult.rounds[1].ask, "The sheet is 280 wide; the button wraps.");
        assert_eq!(consult.state(), nodus_domain::ConsultState::Working);

        t.add_agent(
            COPY,
            &[copy_says(
                "m4",
                &json!({ "type": "text", "text": SECOND }),
                Some("end_turn"),
            )],
        );
        t.add(&[
            notified_while_working("q1", COPY, "s1"),
            assistant("a3", &json!({ "type": "text", "text": "Going with the inline link." })),
        ]);
        log.refresh();
        assert_eq!(kinds(&log), ["user", "consult", "text"]);
        let consult = consult_of(&log, 1);
        assert_eq!(consult.rounds.len(), 2);
        assert_eq!(
            consult.rounds[1].answer.as_deref(),
            Some(
                "Then a link in the sentence: \u{201c}No profiles yet. Make one.\u{201d}\n\nAssumption: narrow sheets take links, not buttons."
            )
        );
        assert_eq!(consult.state(), nodus_domain::ConsultState::Settled);
        assert_eq!(consult.assumptions(), 1);
        assert!(consult.rounds.iter().all(|r| !r.stopped && r.failed.is_none()));

        // Read again from the start, it's the same chat.
        let mut again = ChatLog::new(t.path.clone(), None);
        again.refresh();
        assert_eq!(again.entries(), log.entries());
    }

    #[test]
    fn cons_034_a_round_after_other_rows_starts_its_own_block() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            agent_call("a1", "c1", "nodus:consult-ux", "Button or text?"),
            launched("r1", "c1", COPY),
            assistant("a2", &json!({ "type": "text", "text": "UX is on it." })),
            handed_back("h1", COPY, FIRST),
            assistant(
                "a3",
                &json!({ "type": "text", "text": "A button, then. One more thing." }),
            ),
            send("a4", "s1", &format!("{COPY} [2248e3]"), "It wraps at 280."),
            resumed("r2", "s1", COPY),
        ]);
        t.add_agent(
            COPY,
            &[
                copy_prompt("Button or text?"),
                copy_hands_back("m1", FIRST),
                copy_asked("It wraps at 280."),
                copy_hands_back("m2", SECOND),
            ],
        );
        log.refresh();
        assert_eq!(kinds(&log), ["consult", "text", "text", "consult"]);
        let first = consult_of(&log, 0);
        assert_eq!(first.rounds.len(), 1);
        assert_eq!(first.assumptions(), 0);
        let second = consult_of(&log, 3);
        assert_eq!(second.consultant, "ux");
        assert_eq!(second.rounds.len(), 1);
        assert_eq!(second.rounds[0].ask, "It wraps at 280.");
        assert!(second.rounds[0].answer.as_deref().unwrap().starts_with("Then a link"));
        assert_eq!(second.assumptions(), 1);
        assert_eq!(log.entries()[3].id(), "s1");
    }

    #[test]
    fn cons_030_other_agent_calls_stay_tool_lines() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            agent_call("a1", "c1", "Explore", "Find the toast"),
            launched("r1", "c1", COPY),
            agent_call("a2", "c2", "consult-ux", "Not Nodus's"),
            notified("n1", COPY, "c1", "completed"),
            send("a3", "s1", "someone-else", "hi"),
        ]);
        log.refresh();
        assert_eq!(kinds(&log), ["tool", "tool", "notice", "tool"]);
        assert!(matches!(
            &log.entries()[0],
            ChatEntry::Tool { name, detail, done: true, failed: false, .. } if name == "Agent" && detail == "Ask UX about the empty state"
        ));
        assert!(
            matches!(&log.entries()[2], ChatEntry::Notice { text, .. } if text == "Agent \"Ask UX about the empty state\" finished")
        );
        assert!(matches!(&log.entries()[3], ChatEntry::Tool { name, .. } if name == "SendMessage"));
    }

    #[test]
    fn cons_036_a_consultation_that_failed_or_stopped() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            agent_call("a1", "c1", "nodus:consult-ux", "Button or text?"),
            result(
                "r1",
                "c1",
                "Agent type 'nodus:consult-ux' not found.\nAvailable agents: Explore",
                true,
            ),
            agent_call("a2", "c2", "nodus:consult-api-design", "Which verb?"),
            launched("r2", "c2", COPY),
        ]);
        t.add_agent(COPY, &[copy_prompt("Which verb?")]);
        log.refresh();
        assert_eq!(kinds(&log), ["consult", "consult"]);
        assert_eq!(
            consult_of(&log, 0).state(),
            nodus_domain::ConsultState::Failed("Agent type 'nodus:consult-ux' not found.".into())
        );
        assert_eq!(consult_of(&log, 1).title(), "API design");
        assert_eq!(consult_of(&log, 1).state(), nodus_domain::ConsultState::Working);
        t.add(&[notified("n1", COPY, "c2", "killed")]);
        log.refresh();
        assert_eq!(kinds(&log), ["consult", "consult"]);
        assert_eq!(consult_of(&log, 1).state(), nodus_domain::ConsultState::Stopped);
    }

    #[test]
    fn cons_033_a_foreground_consultation_answers_in_its_result() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let mut answered = user(
            "r1",
            &json!([{ "type": "tool_result", "tool_use_id": "c1", "content": [
                { "type": "text", "text": FIRST },
                { "type": "text", "text": format!("agentId: {COPY} (for resuming)\n<usage>total_tokens: 9</usage>") }
            ] }]),
        );
        answered["toolUseResult"] = json!({ "status": "completed", "agentId": COPY });
        t.add(&[agent_call("a1", "c1", "nodus:consult-ux", "Button or text?"), answered]);
        log.refresh();
        let consult = consult_of(&log, 0);
        assert_eq!(consult.state(), nodus_domain::ConsultState::Settled);
        assert_eq!(
            consult.rounds[0].answer.as_deref(),
            Some("A button that makes the first profile (brain.md, Empty states).")
        );
    }

    #[test]
    fn chat_001_a_missing_transcript_is_an_empty_chat() {
        let mut log = ChatLog::new(PathBuf::from("/nonexistent/x.jsonl"), None);
        assert!(!log.refresh());
        assert!(log.entries().is_empty());
    }

    #[test]
    fn reads_prompts_words_and_tool_lines_as_they_arrive() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            user("u1", &json!("Why is the build slow?")),
            assistant("a1", &json!({ "type": "thinking", "thinking": "hm" })),
            assistant("a2", &json!({ "type": "text", "text": "Let me look." })),
            assistant(
                "a3",
                &json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "cargo build" } }),
            ),
        ]);
        assert!(log.refresh());
        assert_eq!(kinds(&log), ["user", "text", "tool"]);
        assert!(
            matches!(&log.entries()[2], ChatEntry::Tool { name, detail, done: false, .. } if name == "Bash" && detail == "cargo build")
        );
        let version = log.version();
        assert!(!log.refresh());
        t.add(&[result("u2", "t1", "ok", false)]);
        assert!(log.refresh());
        assert!(log.version() > version);
        assert!(matches!(
            &log.entries()[2],
            ChatEntry::Tool {
                done: true,
                failed: false,
                ..
            }
        ));
    }

    #[test]
    fn a_partly_written_line_waits_for_its_newline() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let line = user("u1", &json!("hello")).to_string();
        fs::write(&t.path, &line[..10]).unwrap();
        assert!(!log.refresh());
        fs::write(&t.path, format!("{line}\n")).unwrap();
        assert!(log.refresh());
        assert_eq!(kinds(&log), ["user"]);
    }

    #[test]
    fn fenced_visuals_and_questions_come_out_of_the_words() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let text = "Here it is:\n\n```visual\n{\"mark\": \"bar\"}\n```\n\nAnd a question:\n\n```questions\n{\"title\": \"Pick\", \"questions\": []}\n```\n";
        t.add(&[assistant("a1", &json!({ "type": "text", "text": text }))]);
        log.refresh();
        assert_eq!(kinds(&log), ["text", "visual", "text", "questions"]);
        assert!(matches!(&log.entries()[1], ChatEntry::Visual { spec, .. } if spec == &json!({"mark": "bar"})));
    }

    #[test]
    fn board_tools_show_what_they_show_and_answers_mark_them() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            assistant("a1", &json!({ "type": "tool_use", "id": "v1", "name": "mcp__nodus__show_visual", "input": { "visual": { "mark": "line" } } }),
            ),
            assistant("a2", &json!({ "type": "tool_use", "id": "q1", "name": "mcp__nodus__ask", "input": { "title": "Layout", "questions": [] } }),
            ),
            assistant("a3", &json!({ "type": "tool_use", "id": "p1", "name": "mcp__nodus__show_page", "input": { "title": "Mockups", "html": "<p>" } }),
            ),
            result("r3", "p1", "{\"view_id\": \"view-9\"}", false),
        ]);
        log.refresh();
        assert_eq!(kinds(&log), ["visual", "questions", "page"]);
        assert!(
            matches!(&log.entries()[2], ChatEntry::Page { view_id: Some(v), title, .. } if v == "view-9" && title == "Mockups")
        );

        let form = Answers {
            to: "q1".into(),
            title: "Layout".into(),
            answers: json!({ "Which?": "tabs" }),
        };
        let page = Answers {
            to: "view-9".into(),
            title: "Mockups".into(),
            answers: json!({ "seen": true }),
        };
        t.add(&[
            user("u1", &json!(form.to_message())),
            user("u2", &json!(page.to_message())),
        ]);
        log.refresh();
        assert!(
            matches!(&log.entries()[1], ChatEntry::Questions { answered: Some(a), .. } if a == &json!({ "Which?": "tabs" }))
        );
        assert!(matches!(&log.entries()[2], ChatEntry::Page { answered: Some(_), .. }));
        assert!(matches!(&log.entries()[3], ChatEntry::User { answers: Some(a), .. } if a.to == "q1"));
    }

    #[test]
    fn a_show_the_board_turned_down_is_a_failed_line() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[
            assistant("a1", &json!({ "type": "tool_use", "id": "v1", "name": "mcp__nodus__show_visual", "input": { "visual": {} } }),
            ),
            result("r1", "v1", "mark: missing\nmore", true),
        ]);
        log.refresh();
        assert!(
            matches!(&log.entries()[0], ChatEntry::Tool { failed: true, name, detail, .. } if name == "show_visual" && detail == "mark: missing")
        );
    }

    #[test]
    fn a_queued_prompt_is_the_users_and_meta_lines_are_not() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let mut queued = user(
            "u1",
            &json!(format!(
                "Stop hook feedback:\n{}",
                nodus_domain::queued_reason("run the tests")
            )),
        );
        queued["isMeta"] = json!(true);
        let mut meta = user("u2", &json!("Caveat: something"));
        meta["isMeta"] = json!(true);
        t.add(&[queued, meta, user("u3", &json!("[Request interrupted by user]"))]);
        log.refresh();
        assert_eq!(kinds(&log), ["user", "notice"]);
        assert!(matches!(&log.entries()[0], ChatEntry::User { queued: true, text, .. } if text == "run the tests"));
    }

    #[test]
    fn chat_016_the_api_error_a_turn_ended_on() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let failed = |uuid: &str, error: &str, text: &str| {
            let mut line = assistant(uuid, &json!({ "type": "text", "text": text }));
            line["isApiErrorMessage"] = json!(true);
            line["error"] = json!(error);
            line
        };
        t.add(&[
            user("u1", &json!("open the PR")),
            assistant(
                "a1",
                &json!({ "type": "text", "text": "Committing, then opening the PR." }),
            ),
            failed(
                "e1",
                "server_error",
                "API Error: Connection lost mid-response. The response above may be incomplete.",
            ),
            json!({ "type": "system", "subtype": "turn_duration", "uuid": "s1", "durationMs": 1000 }),
            user("u2", &json!("continue")),
            failed("e2", "rate_limit", "You've hit your session limit · resets 2pm"),
        ]);
        log.refresh();
        assert_eq!(kinds(&log), ["user", "text", "error", "user", "error"]);
        assert_eq!(
            log.entries()[2],
            ChatEntry::Error {
                id: "e1".into(),
                at: log.entries()[2].at(),
                text: "API Error: Connection lost mid-response. The response above may be incomplete.".into(),
                passing: true,
            }
        );
        // A limit doesn't pass with another request.
        assert!(matches!(&log.entries()[4], ChatEntry::Error { passing: false, .. }));
    }

    #[test]
    fn chat_050_what_the_user_sent_while_claude_worked_is_theirs() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let queued = |uuid: &str, attachment: Value| json!({ "type": "attachment", "uuid": uuid, "timestamp": "2026-11-14T10:00:02Z", "attachment": attachment });
        t.add(&[
            user("u1", &json!("fix the tests")),
            queued(
                "q1",
                json!({ "type": "queued_command", "commandMode": "prompt", "humanTurn": true,
                        "origin": { "kind": "human" }, "prompt": "and update the README" }),
            ),
            queued(
                "q2",
                json!({ "type": "queued_command", "commandMode": "prompt", "isMeta": true,
                        "origin": { "kind": "peer", "from": "x" }, "prompt": "a peer's words" }),
            ),
            queued(
                "q3",
                json!({ "type": "queued_command", "commandMode": "task-notification",
                        "prompt": "<task-notification>done</task-notification>" }),
            ),
            queued(
                "q4",
                json!({ "type": "queued_command", "commandMode": "prompt",
                        "prompt": "<pasted_content>long words</pasted_content>" }),
            ),
        ]);
        log.refresh();
        assert_eq!(kinds(&log), ["user", "user", "user"]);
        assert!(matches!(
            &log.entries()[1],
            ChatEntry::User { mid_turn: true, queued: false, text, id, .. } if text == "and update the README" && id == "q1"
        ));
        assert!(matches!(&log.entries()[2], ChatEntry::User { mid_turn: true, text, .. } if text == "long words"));
        assert!(matches!(&log.entries()[0], ChatEntry::User { mid_turn: false, .. }));
    }

    #[test]
    fn sidechain_lines_and_noise_stay_out() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let mut side = assistant("a1", &json!({ "type": "text", "text": "agent words" }));
        side["isSidechain"] = json!(true);
        t.add(&[side, user("u1", &json!("<system-reminder>x</system-reminder>"))]);
        log.refresh();
        assert!(log.entries().is_empty());
    }

    #[test]
    fn a_replaced_transcript_is_read_again() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        t.add(&[user("u1", &json!("one")), user("u2", &json!("two"))]);
        log.refresh();
        fs::write(&t.path, format!("{}\n", user("u3", &json!("three")))).unwrap();
        assert!(log.refresh());
        assert_eq!(log.entries().len(), 1);
    }

    /// SRV-166: a server's session, its transcript read there and fed in a
    /// chunk at a time, as `session:chat` gives them.
    fn follow(log: &mut ChatLog, path: &std::path::Path, limit: u64) -> bool {
        let mut changed = false;
        loop {
            let (file, offset) = log.at();
            let chunk = read_chunk(path, None, &file, offset, limit);
            let more = chunk.more;
            changed |= log.feed(chunk);
            if !more {
                return changed;
            }
        }
    }

    #[test]
    fn a_transcript_read_elsewhere_is_fed_in() {
        let t = Transcript::new();
        let mut log = ChatLog::fed();
        assert!(!log.refresh());
        assert_eq!(log.at(), (String::new(), 0));
        t.add(&[
            user("u1", &json!("Why is the build slow?")),
            assistant(
                "a1",
                &json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "cargo build" } }),
            ),
        ]);
        // Fed in pieces smaller than a line, it's the chat the file makes.
        assert!(follow(&mut log, &t.path, 64));
        assert_eq!(kinds(&log), ["user", "tool"]);
        assert!(!follow(&mut log, &t.path, 64));
        t.add(&[result("u2", "t1", "ok", false)]);
        assert!(follow(&mut log, &t.path, 64));
        assert!(matches!(&log.entries()[1], ChatEntry::Tool { done: true, .. }));
        let mut local = ChatLog::new(t.path.clone(), None);
        local.refresh();
        assert_eq!(local.entries(), log.entries());

        // CHAT-003: replaced, it starts over.
        let version = log.version();
        fs::write(&t.path, format!("{}\n", user("u3", &json!("three")))).unwrap();
        assert!(follow(&mut log, &t.path, 64));
        assert!(log.version() > version);
        assert_eq!(kinds(&log), ["user"]);
        // A start over that leaves nothing still clears the chat.
        fs::write(&t.path, "").unwrap();
        assert!(follow(&mut log, &t.path, 64));
        assert!(log.entries().is_empty());
    }

    #[test]
    fn chat_002_a_fed_chat_opens_at_the_last_16_mib() {
        let t = Transcript::new();
        // A first line that's left out, then filler past 16 MiB, then the end.
        let pad = "x".repeat(64 * 1024);
        let filler = json!({ "type": "progress", "pad": pad }).to_string();
        let mut text = format!("{}\n", user("u0", &json!("long ago")));
        while text.len() < CHAT_MAX_BYTES as usize + 1024 {
            text.push_str(&filler);
            text.push('\n');
        }
        text.push_str(&format!("{}\n", user("u1", &json!("lately"))));
        fs::write(&t.path, &text).unwrap();
        let mut log = ChatLog::fed();
        let mut reads = 0;
        loop {
            let (file, offset) = log.at();
            let chunk = read_chunk(&t.path, None, &file, offset, CHAT_CHUNK_BYTES);
            assert!(chunk.text.len() as u64 <= CHAT_CHUNK_BYTES);
            reads += 1;
            let more = chunk.more;
            log.feed(chunk);
            if !more {
                break;
            }
        }
        assert!(reads >= 32, "{reads}");
        assert_eq!(kinds(&log), ["user"]);
        assert!(matches!(&log.entries()[0], ChatEntry::User { text, .. } if text == "lately"));
        assert_eq!(log.at().1, text.len() as u64);
    }

    #[test]
    fn chat_043_the_skills_claude_code_lists_are_kept_and_added_to() {
        let t = Transcript::new();
        let mut log = ChatLog::new(t.path.clone(), None);
        let listing = |names: &[&str], content: &str, initial: bool| {
            json!({ "type": "attachment", "uuid": "x", "attachment": {
                "type": "skill_listing", "names": names, "content": content, "isInitial": initial,
            }})
        };
        t.add(&[listing(
            &["simplify", "loop"],
            "- simplify: Review the code\n- loop: Run on an interval\n",
            true,
        )]);
        log.refresh();
        assert!(log.entries().is_empty());
        let names = |log: &ChatLog| log.skills().iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&log), ["simplify", "loop"]);
        assert_eq!(log.skills()[0].description, "Review the code");
        t.add(&[listing(&["taco", "loop"], "- taco: Tasks\n", false)]);
        log.refresh();
        assert_eq!(names(&log), ["simplify", "loop", "taco"]);
        t.add(&[listing(&["init"], "- init: Start\n", true)]);
        log.refresh();
        assert_eq!(names(&log), ["init"]);
    }
}
