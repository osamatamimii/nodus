//! The consultations a session has going on now (CONS-060), for the board's
//! consultant cards and the lines to them, and those that just got an
//! answer, for the consultant's log and its owner's review (CONS-080). Each
//! session's transcript is read as its chat reads it ([`ChatLog`],
//! CONS-030…CONS-036), from where the last read left off, so the board
//! counts what the chat's blocks show.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use nodus_domain::{ChatEntry, Consult, ConsultState};

use crate::chat::ChatLog;

/// A session's chat as last read, and the answers already given out.
struct Read {
    log: ChatLog,
    /// Each block's answered rounds and whether it was settled, as last
    /// given out by [`Consulting::now`], by its id.
    told: HashMap<String, (usize, bool)>,
}

/// The sessions' chats as last read, by transcript.
#[derive(Default)]
pub struct Consulting {
    logs: Mutex<HashMap<PathBuf, Read>>,
    /// Whose transcripts are read: no one else's (18 SRV-254).
    owner: Option<u32>,
}

/// What a session's chat says of its consultations, as last read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Consults {
    /// The consultants it's consulting now, each once, in the order it
    /// first asked them (CONS-060).
    pub working: Vec<String>,
    /// Its blocks that got an answer since the last read, settled or not
    /// (CONS-080). After a reader starts, every answered block is new.
    pub answered: Vec<Answered>,
}

/// A consultation's block that got an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    /// The block's id: the call that started it (CONS-034).
    pub id: String,
    /// When that call was made, in ms.
    pub at: f64,
    pub consult: Consult,
}

impl Consulting {
    /// Reads only transcripts `owner` owns, when there's one.
    pub fn new(owner: Option<u32>) -> Self {
        Self {
            logs: Mutex::default(),
            owner,
        }
    }

    /// The consultations of the session with this transcript, read on from
    /// where the last read left off. Only asked of a session whose process
    /// is running: a copy never works on without it.
    pub fn now(&self, transcript: &Path) -> Consults {
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        let read = logs.entry(transcript.to_owned()).or_insert_with(|| Read {
            log: ChatLog::new(transcript.to_owned(), self.owner),
            told: HashMap::new(),
        });
        read.log.refresh();
        let entries = read.log.entries();
        let answered = answered(entries, &mut read.told);
        Consults {
            working: consulting(entries),
            answered,
        }
    }

    /// Lets go of a session's chat, once it stops.
    pub fn forget(&self, transcript: &Path) {
        self.logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(transcript);
    }
}

/// The consultants a chat's blocks are consulting now, each once (CONS-060).
pub fn consulting(entries: &[ChatEntry]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        if let ChatEntry::Consult { consult, .. } = entry
            && consult.state() == ConsultState::Working
            && !out.contains(&consult.consultant)
        {
            out.push(consult.consultant.clone());
        }
    }
    out
}

/// CONS-080: the blocks whose answers changed since `told` last saw them:
/// one answered for the first time, a round more answered, or settled
/// since. A block at work on a new round waits for its answer.
fn answered(entries: &[ChatEntry], told: &mut HashMap<String, (usize, bool)>) -> Vec<Answered> {
    let mut out = Vec::new();
    for entry in entries {
        let ChatEntry::Consult { id, at, consult } = entry else {
            continue;
        };
        let settled = match consult.state() {
            ConsultState::Settled => true,
            ConsultState::Unsettled => false,
            _ => continue,
        };
        let rounds = consult.rounds.iter().filter(|r| r.answer.is_some()).count();
        if told.get(id) == Some(&(rounds, settled)) {
            continue;
        }
        told.insert(id.clone(), (rounds, settled));
        out.push(Answered {
            id: id.clone(),
            at: *at,
            consult: consult.clone(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn line(value: &serde_json::Value) -> String {
        format!("{value}\n")
    }

    fn call(id: &str, agent: &str, prompt: &str) -> String {
        line(&serde_json::json!({
            "type": "assistant", "uuid": format!("u-{id}"), "timestamp": "2026-12-02T10:00:00Z",
            "message": { "id": format!("m-{id}"), "role": "assistant", "stop_reason": "tool_use", "content": [
                { "type": "tool_use", "id": id, "name": "Agent",
                  "input": { "subagent_type": agent, "description": "Ask", "prompt": prompt } }
            ] }
        }))
    }

    fn launched(id: &str, agent_id: &str) -> String {
        line(&serde_json::json!({
            "type": "user", "uuid": format!("r-{id}"), "timestamp": "2026-12-02T10:00:01Z",
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id,
                  "content": [{ "type": "text", "text": format!("Async agent launched successfully.\nagentId: {agent_id}") }] }
            ] },
            "toolUseResult": { "isAsync": true, "status": "async_launched", "agentId": agent_id }
        }))
    }

    fn append(path: &Path, text: &str) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn cons_060_counts_a_consultation_while_its_copy_works() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("s1.jsonl");
        let copy = dir.path().join("s1/subagents/agent-a1.jsonl");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        let consulting = Consulting::default();
        assert_eq!(consulting.now(&transcript), Consults::default(), "no transcript yet");

        append(&transcript, &call("c1", "nodus:consult-ux", "Button or text?"));
        append(&transcript, &call("c2", "general-purpose", "Look around"));
        append(&transcript, &call("c3", "nodus:consult-api-design", "REST or RPC?"));
        assert_eq!(consulting.now(&transcript).working, ["ux", "api-design"]);

        append(&transcript, &launched("c1", "a1"));
        append(
            &copy,
            &line(&serde_json::json!({ "type": "user", "message": { "role": "user", "content": "Button or text?" } })),
        );
        assert_eq!(
            consulting.now(&transcript).working,
            ["ux", "api-design"],
            "the copy is at work"
        );

        append(
            &copy,
            &line(&serde_json::json!({ "type": "assistant", "message": {
                "id": "x1", "role": "assistant", "stop_reason": "end_turn",
                "content": [{ "type": "text", "text": "A button (brain.md).\n\n<consultation>\nsettled: yes\n</consultation>" }]
            } })),
        );
        let read = consulting.now(&transcript);
        assert_eq!(read.working, ["api-design"], "answered");
        // CONS-080: and its answer is given out once.
        assert_eq!(read.answered.len(), 1);
        assert_eq!(read.answered[0].id, "c1");
        assert_eq!(read.answered[0].consult.state(), ConsultState::Settled);
        assert!(consulting.now(&transcript).answered.is_empty(), "once");

        // A failed call isn't consulting.
        append(
            &transcript,
            &line(&serde_json::json!({
                "type": "user", "uuid": "r-c3", "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "c3", "is_error": true,
                      "content": "Agent type 'nodus:consult-api-design' not found." }
                ] }
            })),
        );
        assert_eq!(consulting.now(&transcript), Consults::default());

        // Read afresh, as after the app starts again, the answer is new.
        consulting.forget(&transcript);
        assert!(consulting.logs.lock().unwrap().is_empty());
        assert_eq!(consulting.now(&transcript).answered.len(), 1);
        consulting.forget(&transcript);
        assert!(consulting.logs.lock().unwrap().is_empty());
    }
}
