//! `window.api.sessions`: starting, opening, typing into, resizing and
//! stopping sessions, and reading what was said in them (`session:*` in
//! `src/main/ipc.ts`).

use nodus_domain::{
    AgentInfo, CaptureAttachment, ChatChunk, CreateSessionOptions, FileAttachment, ImageAttachment, ModelSwitch,
    OpenSessionResult, QueuedPrompt, SessionCard, SessionSearchHit, SessionStatus, SummaryResult, TranscriptMessage,
};
use nodus_remote::{NOT_AVAILABLE, Request};
use nodus_sessions::launch;
use nodus_transcripts::chat::{CHAT_CHUNK_BYTES, read_chunk};

use crate::error::OnChannel;
use crate::projects::now_ms;
use crate::routing::Route;
use crate::wiring::CoreLauncher;
use crate::{CommandError, CommandResult, Nodus};

/// A session that isn't running has no turn to queue behind (QUEUE-013).
const QUEUE_NOT_RUNNING: &str = "That session isn’t running";
/// A prompt of nothing but spaces (QUEUE-013).
const QUEUE_NOTHING: &str = "There’s nothing to queue";
/// A restart while Claude asks something would lose the question (MODEL-011).
const SWITCH_WAITING: &str = "Claude is asking you something. Answer it, then switch.";

/// Where the chat view reads a session from (CHAT-001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatSource {
    /// Its transcript on this computer, followed with `ChatLog::refresh`,
    /// and who owns the transcripts (18 SRV-254).
    File(std::path::PathBuf, Option<u32>),
    /// Its server, asked with [`SessionsApi::chat`] (SRV-166).
    Server,
}

/// What [`SessionsApi::deliver`] did with a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Waiting in the session's queue for its turn to end.
    Queued,
    /// Typed in, or the session resumed with it.
    Sent,
}

impl crate::nodus::Inner {
    /// ASK-051: an answer bubble's note, after `--append-system-prompt`
    /// every time its session starts, while it's kept off the board, or
    /// ASK-083 a change's; nothing for any other session.
    pub(crate) fn answer_note(&self, project_id: &str, session_id: &str) -> Option<String> {
        self.store.read(|state| {
            let node = state.board(project_id)?.nodes.get(session_id)?;
            let note = if node.ask_change() {
                nodus_domain::CHANGE_NOTE
            } else {
                nodus_domain::ANSWER_NOTE
            };
            node.answer_bubble().then(|| note.to_owned())
        })
    }
}

/// `window.api.sessions`.
pub struct SessionsApi<'a> {
    pub(crate) nodus: &'a Nodus,
    /// The member a server makes these calls for: the cards they start are
    /// theirs (SRV-183, [`Nodus::by`]).
    pub(crate) by: Option<&'a str>,
}

impl SessionsApi<'_> {
    /// `session:create` (SESS-114…120, SESS-146): a new card on the board and
    /// its process started, once the login shell's environment is in. Fails
    /// with `That action no longer exists`, the `claude` not found message,
    /// or the session host's error; the card is taken off again then.
    pub async fn create(&self, project_id: &str, opts: &CreateSessionOptions) -> CommandResult<SessionCard> {
        if let Some(route) = self.nodus.route_project(project_id) {
            return route.create_session(opts).await;
        }
        self.nodus
            .on_core(async {
                const CHANNEL: &str = "session:create";
                self.nodus.env().await;
                let launcher = CoreLauncher(std::sync::Arc::downgrade(&self.nodus.inner));
                let board = &self.nodus.inner.board;
                let card = board
                    .create_session(project_id, opts, self.by, &launcher)
                    .await
                    .on(CHANNEL)?;
                // SCHED-023: a press of a scheduled action's button shows on its tile too.
                if let Some(action_id) = card.node.run_of.as_deref() {
                    let run = nodus_domain::TileRun {
                        session_id: card.node.session_id.clone(),
                        at: board.now(),
                        due: None,
                        late: None,
                        done_at: None,
                        message: None,
                        seen: None,
                    };
                    board.tile_started(project_id, action_id, run);
                }
                Ok(card)
            })
            .await
    }

    /// `session:answer` (ASK-050): the session behind an answer bubble, kept
    /// off the board, on `opts.initial_prompt` and `opts.model`, its spot
    /// `opts.x`, `opts.y` for when it's shown; with `change`, the session
    /// that changes the board for an ask (ASK-082). Not on a server board
    /// yet (ASK-069): it fails with `Not available on a server` there.
    pub async fn create_answer(
        &self,
        project_id: &str,
        opts: &CreateSessionOptions,
        change: bool,
    ) -> CommandResult<SessionCard> {
        const CHANNEL: &str = "session:answer";
        if self.nodus.route_project(project_id).is_some() {
            return Err(CommandError::new(CHANNEL, NOT_AVAILABLE));
        }
        self.nodus
            .on_core(async {
                self.nodus.env().await;
                let launcher = CoreLauncher(std::sync::Arc::downgrade(&self.nodus.inner));
                self.nodus
                    .inner
                    .board
                    .start_answer(project_id, opts, change, &launcher)
                    .await
                    .on(CHANNEL)
            })
            .await
    }

    /// `session:show-answer` (ASK-061): `Open as session`: an answer
    /// bubble's session onto the board, its top left at `at`.
    pub fn show_answer(
        &self,
        project_id: &str,
        session_id: &str,
        at: nodus_board::geometry::Point,
    ) -> CommandResult<()> {
        const CHANNEL: &str = "session:show-answer";
        if self.nodus.route_project(project_id).is_some() {
            return Err(CommandError::new(CHANNEL, NOT_AVAILABLE));
        }
        self.nodus
            .inner
            .board
            .show_answer(project_id, session_id, at)
            .on(CHANNEL)
    }

    /// `session:open` (HOST-222, SESS-135, SESS-136): a live session is
    /// resized and gives its buffered output to replay; any other is started
    /// (resumed when it has a transcript) at this size, once the login
    /// shell's environment is in, with nothing to replay.
    ///
    /// On a server board, its output arrives as `Event::PtyData` from now
    /// on, until [`SessionsApi::close`] (SRV-026). After the server comes
    /// back from being unreachable, open it again for its replay.
    pub async fn open(
        &self,
        project_id: &str,
        session_id: &str,
        cols: f64,
        rows: f64,
    ) -> CommandResult<OpenSessionResult> {
        if let Some(route) = self.nodus.route_project(project_id) {
            route.remember(session_id);
            let (project_id, session_id) = (project_id.to_owned(), session_id.to_owned());
            return route
                .call(Request::SessionOpen {
                    project_id,
                    session_id,
                    cols: Some(cols),
                    rows: Some(rows),
                })
                .await;
        }
        self.nodus
            .on_core(async {
                const CHANNEL: &str = "session:open";
                let inner = &self.nodus.inner;
                // SESS-135: no project lookup for a live one.
                if inner.host.is_live(session_id) {
                    inner.host.resize(session_id, cols, rows);
                    return Ok(OpenSessionResult {
                        replay: inner.host.snapshot(session_id),
                        live: true,
                    });
                }
                self.nodus.env().await;
                let project = inner
                    .store
                    .read(|state| state.project(project_id).cloned())
                    .on(CHANNEL)?;
                let node = inner
                    .store
                    .read(|state| state.board(project_id).and_then(|b| b.nodes.get(session_id).cloned()));
                let brain_args = node.as_ref().and_then(|node| inner.brain_args(project_id, node));
                let opts = launch::for_open(
                    project_id,
                    &project.repo_path,
                    session_id,
                    node.as_ref(),
                    inner.board.has_transcript(&project, session_id),
                    brain_args,
                    (cols, rows),
                );
                inner.spawn_session(opts).await.on(CHANNEL)?;
                Ok(OpenSessionResult {
                    replay: String::new(),
                    live: true,
                })
            })
            .await
    }

    /// `session:open` with no size (27 MOB-075), for a phone: a live
    /// session keeps its terminal's size and gives its buffered output to
    /// replay, at once; one that isn't running isn't started, and gives
    /// nothing (`live` false).
    pub async fn open_as_it_is(&self, project_id: &str, session_id: &str) -> CommandResult<OpenSessionResult> {
        if let Some(route) = self.nodus.route_project(project_id) {
            let (project_id, session_id) = (project_id.to_owned(), session_id.to_owned());
            return route
                .call(Request::SessionOpen {
                    project_id,
                    session_id,
                    cols: None,
                    rows: None,
                })
                .await;
        }
        let host = &self.nodus.inner.host;
        let live = host.is_live(session_id);
        Ok(OpenSessionResult {
            replay: if live { host.snapshot(session_id) } else { String::new() },
            live,
        })
    }

    /// The size a running session's terminal has here, as it was last
    /// started or resized (27 MOB-075); none for one that isn't running.
    pub fn size(&self, session_id: &str) -> Option<(f64, f64)> {
        let host = &self.nodus.inner.host;
        if !host.is_live(session_id) {
            return None;
        }
        host.size(session_id)
    }

    /// `session:write` (HOST-223, SESS-138), fire and forget: an action run
    /// the user steps into becomes theirs first (SESS-139), a view's brain
    /// they type into isn't idle (VIEW-098), then the keys go to the process
    /// (nothing when it isn't live).
    pub fn write(&self, session_id: &str, data: &str) {
        if let Some(route) = self.nodus.route_session(session_id) {
            let (session_id, data) = (session_id.to_owned(), data.to_owned());
            return route.send(&Request::SessionWrite { session_id, data });
        }
        let inner = &self.nodus.inner;
        self.wrote(session_id);
        // Before the write: an interrupt would otherwise end the run's turn and remove it.
        if launch::is_takeover(data, inner.status.status(session_id)) {
            inner.board.claim_run(session_id);
        }
        inner.views.brain_input(session_id);
        inner.doc_claude_input(session_id);
        inner.host.write(session_id, data);
    }

    /// `session:send` (SESS-141…145, SESS-146): a prompt sent as if typed at
    /// the session's prompt, resuming it first when it isn't running.
    /// Rejects `That session is no longer on the board`, and `It’s waiting
    /// for your answer. Open it to reply.` while it waits on a question.
    /// It takes the place of a `Continue.` the session waits for (16
    /// QUEUE-017). Counted in the day's prompts (29 USAGE-032).
    pub async fn send(&self, project_id: &str, session_id: &str, text: &str) -> CommandResult<()> {
        self.send_from_app(project_id, session_id, text).await?;
        self.nodus.usage().prompted();
        Ok(())
    }

    /// [`SessionsApi::send`] for the app's own message (`Continue.`, a
    /// rail's or coordinator's prompt), which isn't the user's prompt
    /// (USAGE-032).
    pub(crate) async fn send_from_app(&self, project_id: &str, session_id: &str, text: &str) -> CommandResult<()> {
        if let Some(route) = self.nodus.route_project(project_id) {
            let (project_id, session_id, text) = (project_id.to_owned(), session_id.to_owned(), text.to_owned());
            return route
                .call(Request::SessionSend {
                    project_id,
                    session_id,
                    text,
                })
                .await;
        }
        self.nodus.inner.stop_continuing(session_id);
        self.wrote(session_id);
        self.nodus
            .on_core(async {
                let launcher = CoreLauncher(std::sync::Arc::downgrade(&self.nodus.inner));
                self.nodus
                    .inner
                    .board
                    .send_to_session(project_id, session_id, text, &launcher)
                    .await
                    .on("session:send")
            })
            .await
    }

    /// `session:set-model` (MODEL-010, MODEL-011): a Claude card's model or
    /// effort, saved so it starts and resumes on it. A running Claude here
    /// is started again on it, resuming its conversation, once it's out of
    /// its turn: at once when idle, else when the turn ends. `--model` and
    /// `--effort` are that process's alone, where `/model` and `/effort` at
    /// its prompt would make them the user's default for every session. A
    /// session on a server takes it when it next starts. Rejects `Claude is
    /// asking you something. Answer it, then switch.` while it waits on the
    /// user, whose answer the restart would lose.
    pub async fn set_model(&self, project_id: &str, session_id: &str, switch: ModelSwitch) -> CommandResult<()> {
        const CHANNEL: &str = "session:set-model";
        let inner = &self.nodus.inner;
        let live = self.nodus.route_session(session_id).is_none() && inner.host.is_live(session_id);
        let status = inner.status.status(session_id);
        if live && status == SessionStatus::Waiting {
            return Err(CommandError::new(CHANNEL, SWITCH_WAITING));
        }
        self.nodus
            .board()
            .save_nodes(project_id, &[switch.patch(session_id)])
            .await?;
        if !live {
            return Ok(());
        }
        if status == SessionStatus::Working {
            inner.restart_when_done(project_id, session_id);
            return Ok(());
        }
        self.nodus
            .on_core(inner.restart_on_model(project_id, session_id))
            .await
            .map_err(|err| CommandError::new(CHANNEL, err))
    }

    /// The prompts waiting for a running session's turn to end, first to go
    /// first (QUEUE-013). When the turn ends the first goes to Claude as the
    /// user's next message; `Event::Queue` says whenever they change. None
    /// for a session that isn't running. A server session's are kept here
    /// from its server, asked for the first time they're looked at
    /// (SRV-167): empty until the answer comes as `Event::Queue`.
    pub fn queue(&self, session_id: &str) -> Vec<QueuedPrompt> {
        if let Some(route) = self.nodus.route_session(session_id) {
            return route.queue(session_id);
        }
        self.nodus.inner.host.queue(session_id)
    }

    /// Replaces a running session's queued prompts, to edit, reorder or
    /// remove them (QUEUE-013); `Event::Queue` follows when they changed. A
    /// prompt already on its way to Claude stays gone, whatever `items`
    /// says (QUEUE-003). Fails with `That session isn’t running`. A server
    /// session's queue is its server's (`session:set-queue`, SRV-167).
    pub async fn set_queue(&self, session_id: &str, items: Vec<QueuedPrompt>) -> CommandResult<()> {
        const CHANNEL: &str = "session:set-queue";
        if let Some(route) = self.nodus.route_session(session_id) {
            let session_id = session_id.to_owned();
            return route.call(Request::SessionSetQueue { session_id, items }).await;
        }
        if !self.nodus.inner.host.set_queue(session_id, items) {
            return Err(CommandError::new(CHANNEL, QUEUE_NOT_RUNNING));
        }
        Ok(())
    }

    /// Queues a prompt after a running session's others, trimmed as a
    /// prompt sent from the board is (SESS-141), with a new id and now as
    /// its time, and gives it back (QUEUE-013); `Event::Queue` follows.
    /// Fails with `There’s nothing to queue` for a prompt of only spaces,
    /// and as [`SessionsApi::set_queue`] does. A server session's server
    /// queues it (`session:enqueue`, SRV-167), the member as its writer
    /// (SRV-142).
    pub async fn enqueue(&self, session_id: &str, text: &str) -> CommandResult<QueuedPrompt> {
        const CHANNEL: &str = "session:enqueue";
        let text = nodus_domain::js::trim(text);
        if text.is_empty() {
            return Err(CommandError::new(CHANNEL, QUEUE_NOTHING));
        }
        if let Some(route) = self.nodus.route_session(session_id) {
            let (session_id, text) = (session_id.to_owned(), text.to_owned());
            return route.call(Request::SessionEnqueue { session_id, text }).await;
        }
        let item = QueuedPrompt {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.to_owned(),
            at: now_ms(),
        };
        if !self.nodus.inner.host.enqueue(session_id, item.clone()) {
            return Err(CommandError::new(CHANNEL, QUEUE_NOT_RUNNING));
        }
        self.wrote(session_id);
        Ok(item)
    }

    /// `session:cancel-continue` (16 QUEUE-017): Cancel on a failed turn's
    /// row. The `Continue.` the session waits to be sent isn't sent; its
    /// error row offers Continue as before (CHAT-053). Nothing happens for
    /// a session that doesn't wait. A server session's wait is its
    /// server's (QUEUE-018). A rail ticket's turn that waited is judged
    /// now, as it ended (23 RAIL-064).
    pub async fn cancel_continue(&self, session_id: &str) -> CommandResult<()> {
        if let Some(route) = self.nodus.route_session(session_id) {
            let session_id = session_id.to_owned();
            return route.call(Request::SessionCancelContinue { session_id }).await;
        }
        self.nodus.inner.stop_continuing(session_id);
        self.nodus.inner.goes_on_no_more(session_id);
        Ok(())
    }

    /// SRV-142: on a server, the member writing is the session's last writer,
    /// whom its next prompt is recorded as sent by.
    fn wrote(&self, session_id: &str) {
        if let (Some(by), Some(hosted)) = (self.by, self.nodus.inner.hosted()) {
            hosted.writers.wrote(session_id, by);
        }
    }

    /// DRAWER-024: asks a server the session started to stop, by its port.
    /// Only a server its drawer shows, and only one on this machine.
    pub fn stop_server(&self, session_id: &str, port: u16) -> CommandResult<()> {
        const CHANNEL: &str = "drawer:stop-server";
        let pid = self
            .nodus
            .inner
            .drawers
            .servers(session_id)
            .into_iter()
            .find(|s| s.port == port)
            .and_then(|s| s.pid)
            .ok_or_else(|| CommandError::new(CHANNEL, "That server has stopped already"))?;
        nodus_platform::listeners::stop(pid).map_err(|err| CommandError::new(CHANNEL, err.to_string()))
    }

    /// Whether a session runs on a server, so files dropped on its terminal
    /// go there first (SRV-163).
    pub fn on_server(&self, session_id: &str) -> bool {
        self.nodus.route_session(session_id).is_some()
    }

    /// Files dropped on a server session's terminal, uploaded to its server:
    /// their paths there, in order, to type in place of the local ones
    /// (SRV-163). A folder, or a file that can't be read, is left out; a
    /// local session's paths come back as they are.
    pub async fn upload_paths(&self, session_id: &str, paths: &[std::path::PathBuf]) -> CommandResult<Vec<String>> {
        const CHANNEL: &str = "files:upload";
        let Some(route) = self.nodus.route_session(session_id) else {
            return Ok(paths.iter().map(|p| p.to_string_lossy().into_owned()).collect());
        };
        let mut uploaded = Vec::new();
        for path in paths {
            let Ok(bytes) = tokio::fs::read(path).await else {
                continue;
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            uploaded.push(route.upload(CHANNEL, bytes, &name).await?.path);
        }
        Ok(uploaded)
    }

    /// A message's pictures and files for a session on `project_id`'s board,
    /// ready to write into it (16 CHAT-067, 18 SRV-253): a local project's
    /// as they are; a server project's uploaded to its server, in order,
    /// with its paths in place of the ones here. A picture goes from its
    /// copy in `captures/`, a file from its path, each read here; one with
    /// the form of a path on a server (given back from its queue) is there
    /// already. The first that fails stops it, and nothing's sent: one over
    /// 50 MB isn't even read, and to a server that doesn't take attachments
    /// (`NO_ATTACHMENTS`) no upload is tried.
    pub async fn upload_attachments(
        &self,
        project_id: &str,
        attachments: Vec<CaptureAttachment>,
    ) -> CommandResult<Vec<CaptureAttachment>> {
        const CHANNEL: &str = "files:attach";
        let Some(route) = self.nodus.route_project(project_id) else {
            return Ok(attachments);
        };
        let nodus = self.nodus.clone();
        self.nodus
            .on_core(async move {
                let mut ready = Vec::with_capacity(attachments.len());
                for attachment in attachments {
                    let here = match &attachment {
                        CaptureAttachment::Image(image) => image.path.clone(),
                        CaptureAttachment::File(file) => file.path.clone(),
                        CaptureAttachment::Tab(_) | CaptureAttachment::Text(_) => {
                            ready.push(attachment);
                            continue;
                        }
                    };
                    if nodus_remote::wire::files::is_attachment_path(&here) {
                        ready.push(attachment);
                        continue;
                    }
                    let path = std::path::Path::new(&here);
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let unread =
                        |err: std::io::Error| CommandError::new(CHANNEL, format!("Couldn’t read {name}: {err}"));
                    if tokio::fs::metadata(path).await.map_err(unread)?.len() > nodus_remote::MAX_UPLOAD {
                        return Err(CommandError::new(CHANNEL, nodus_remote::TOO_BIG));
                    }
                    let bytes = tokio::fs::read(path).await.map_err(unread)?;
                    let there = route.attach(CHANNEL, bytes, &name).await?;
                    ready.push(match attachment {
                        CaptureAttachment::Image(image) => {
                            nodus.inner.remotes.remember_attached(&there.path, &here);
                            CaptureAttachment::Image(ImageAttachment {
                                path: there.path,
                                ..image
                            })
                        }
                        _ => CaptureAttachment::File(FileAttachment {
                            path: there.path,
                            name: there.name,
                            size: there.size,
                        }),
                    });
                }
                Ok(ready)
            })
            .await
    }

    /// The copy here of a picture a message sent to a server carried, by
    /// its path there (SRV-253): for its chip, while the app runs.
    pub fn attached_here(&self, there: &str) -> Option<String> {
        self.nodus.inner.remotes.attached_here(there)
    }

    /// `session:resize` (HOST-224, SESS-147), fire and forget: ignored unless
    /// live and both are finite; floored, at least 20 × 5.
    pub fn resize(&self, session_id: &str, cols: f64, rows: f64) {
        if let Some(route) = self.nodus.route_session(session_id) {
            let session_id = session_id.to_owned();
            return route.send(&Request::SessionResize { session_id, cols, rows });
        }
        self.nodus.inner.host.resize(session_id, cols, rows);
    }

    /// No more of a server session's output here, until it's opened again
    /// (`session:close`, SRV-026): for when its terminal closes. A local
    /// session's output always comes, so for one this does nothing.
    pub fn close(&self, session_id: &str) {
        if let Some(route) = self.nodus.route_session(session_id) {
            let session_id = session_id.to_owned();
            route.send(&Request::SessionClose { session_id });
        }
    }

    /// `session:kill` (HOST-224, SESS-148): asks the host to stop the
    /// process; done when it has exited or after 4 s, at once when it isn't
    /// live. The card stays, and opening it resumes the session.
    pub async fn kill(&self, session_id: &str) {
        if let Some(route) = self.nodus.route_session(session_id) {
            let session_id = session_id.to_owned();
            return route.run(Request::SessionKill { session_id }).await;
        }
        self.nodus
            .on_core(async {
                self.nodus.inner.host.kill(session_id).await;
            })
            .await;
    }

    /// Stopping sessions from the board or the terminal modal (SESS-153):
    /// every one killed at once, done once all have exited or timed out. The
    /// window picks them with `nodus_board::stoppable` and asks first with
    /// `nodus_board::stop_confirmation`.
    /// Sessions on server boards are stopped by their servers, at the same
    /// time.
    pub async fn stop(&self, session_ids: &[String]) {
        let mut local = Vec::new();
        let mut remote: Vec<(Route, Vec<String>)> = Vec::new();
        for id in session_ids {
            match self.nodus.route_session(id) {
                Some(route) => match remote.iter_mut().find(|(r, _)| r.server_id() == route.server_id()) {
                    Some((_, ids)) => ids.push(id.clone()),
                    None => remote.push((route, vec![id.clone()])),
                },
                None => local.push(id),
            }
        }
        self.nodus
            .on_core(async {
                let host = &self.nodus.inner.host;
                let kills: Vec<_> = local.iter().map(|id| host.kill(id)).collect();
                let stops: Vec<_> = remote
                    .into_iter()
                    .map(|(route, session_ids)| async move { route.run(Request::SessionStop { session_ids }).await })
                    .collect();
                for stopped in stops {
                    stopped.await;
                }
                for killed in kills {
                    killed.await;
                }
            })
            .await;
    }

    /// `session:transcript` (SESS-162): the conversation, for the preview.
    pub async fn transcript(&self, project_id: &str, session_id: &str) -> CommandResult<Vec<TranscriptMessage>> {
        if let Some(route) = self.nodus.route_project(project_id) {
            let (project_id, session_id) = (project_id.to_owned(), session_id.to_owned());
            return route.call(Request::SessionTranscript { project_id, session_id }).await;
        }
        self.nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let mut messages = inner
                    .board
                    .transcript(project_id, session_id)
                    .on("session:transcript")?;
                inner.attribute_transcript(project_id, session_id, &mut messages);
                Ok(messages)
            })
            .await
    }

    /// CHAT-021, CHAT-022, CHAT-031: `text` to a session as the user's next
    /// message. Queued while a running session works or waits on the user,
    /// so it goes when the turn ends (QUEUE-005); otherwise sent as
    /// [`SessionsApi::send`] does: typed in, or resuming the session with it.
    /// A server session is busy as its card last was (QUEUE-013), and its
    /// server queues the text. Counted in the day's prompts, as it's queued
    /// or sent (29 USAGE-032).
    pub async fn deliver(&self, project_id: &str, session_id: &str, text: &str) -> CommandResult<Delivery> {
        let delivery = self.deliver_from_app(project_id, session_id, text).await?;
        self.nodus.usage().prompted();
        Ok(delivery)
    }

    /// [`SessionsApi::deliver`] for the app's own message, which isn't the
    /// user's prompt (USAGE-032).
    pub(crate) async fn deliver_from_app(
        &self,
        project_id: &str,
        session_id: &str,
        text: &str,
    ) -> CommandResult<Delivery> {
        if self.busy(session_id) {
            self.enqueue(session_id, text).await?;
            return Ok(Delivery::Queued);
        }
        self.send_from_app(project_id, session_id, text).await?;
        Ok(Delivery::Sent)
    }

    /// Whether [`SessionsApi::deliver`] queues for a session: a running one
    /// that works or waits on the user, or a server's whose card last did.
    pub(crate) fn busy(&self, session_id: &str) -> bool {
        let inner = &self.nodus.inner;
        match self.nodus.route_session(session_id) {
            Some(_) => inner.remotes.busy(session_id),
            None => {
                inner.host.is_live(session_id)
                    && matches!(
                        inner.status.status(session_id),
                        SessionStatus::Working | SessionStatus::Waiting
                    )
            }
        }
    }

    /// Where the chat view reads a session from (CHAT-001): its transcript
    /// here, or its server for a session on a server board (SRV-166). None
    /// for one this board doesn't have.
    pub fn chat_source(&self, project_id: &str, session_id: &str) -> Option<ChatSource> {
        if self.nodus.route_project(project_id).is_some() {
            return Some(ChatSource::Server);
        }
        let board = &self.nodus.inner.board;
        let file = board.transcript_file(project_id, session_id).ok()?;
        Some(ChatSource::File(file, board.transcripts().owner()))
    }

    /// CHAT-029: whether a project's Claude cards can show their chat: a
    /// local project's can, and a server project's unless its server is
    /// known to be older than `session:chat` (SRV-166), whose cards keep
    /// their terminals.
    pub fn has_chat(&self, project_id: &str) -> bool {
        self.nodus
            .route_project(project_id)
            .is_none_or(|route| !self.nodus.inner.remotes.lacks_chat(route.server_id()))
    }

    /// `session:chat` (SRV-166): what a session's transcript gained since
    /// `offset` in `file` (the last chunk's; `""` and 0 at first), as whole
    /// JSON lines, at most 512 KiB of them, for `ChatLog::feed`. Fails with
    /// the project unknown; a server older than the call fails with `Not
    /// available on a server`, after which [`SessionsApi::has_chat`] says no
    /// for its projects.
    pub async fn chat(&self, project_id: &str, session_id: &str, file: &str, offset: u64) -> CommandResult<ChatChunk> {
        const CHANNEL: &str = "session:chat";
        if let Some(route) = self.nodus.route_project(project_id) {
            let answer = route
                .call(Request::SessionChat {
                    project_id: project_id.to_owned(),
                    session_id: session_id.to_owned(),
                    file: file.to_owned(),
                    offset,
                })
                .await;
            if answer.as_ref().is_err_and(|err| err.message == NOT_AVAILABLE) {
                self.nodus.inner.remotes.chat_unavailable(route.server_id());
            }
            return answer;
        }
        let path = self
            .nodus
            .inner
            .board
            .transcript_file(project_id, session_id)
            .on(CHANNEL)?;
        let (file, owner) = (file.to_owned(), self.nodus.inner.board.transcripts().owner());
        Ok(self
            .nodus
            .on_core(async move { read_chunk(&path, owner, &file, offset, CHAT_CHUNK_BYTES) })
            .await)
    }

    /// The home folder and the session's folder its slash commands are read
    /// from (CHAT-043). None for a session on a server board, whose folder
    /// isn't on this computer.
    pub fn command_places(
        &self,
        project_id: &str,
        session_id: &str,
    ) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        if self.nodus.route_project(project_id).is_some() {
            return None;
        }
        self.nodus.inner.board.command_places(project_id, session_id).ok()
    }

    /// `session:summarize` (SESS-165…174): handoff summaries, one per id
    /// asked for in that order, once the login shell's environment is in.
    /// Progress arrives as `Event::SummarizeProgress`.
    pub async fn summarize(
        &self,
        project_id: &str,
        session_ids: &[String],
        request_id: &str,
        focus: Option<&str>,
    ) -> CommandResult<Vec<SummaryResult>> {
        if let Some(route) = self.nodus.route_project(project_id) {
            return route
                .call(Request::SessionSummarize {
                    project_id: project_id.to_owned(),
                    session_ids: session_ids.to_vec(),
                    request_id: request_id.to_owned(),
                    focus: focus.map(str::to_owned),
                })
                .await;
        }
        self.nodus
            .on_core(async {
                let env = self.nodus.env().await;
                self.nodus
                    .inner
                    .board
                    .summarize(
                        project_id,
                        session_ids,
                        request_id,
                        focus,
                        &env,
                        &*self.nodus.inner.runner,
                    )
                    .await
                    .on("session:summarize")
            })
            .await
    }

    /// `session:search` (SESS-175): the board's sessions whose transcripts
    /// hold every word of the query, best first.
    pub async fn search(&self, project_id: &str, query: &str) -> CommandResult<Vec<SessionSearchHit>> {
        if let Some(route) = self.nodus.route_project(project_id) {
            let (project_id, query) = (project_id.to_owned(), query.to_owned());
            return route.call(Request::SessionSearch { project_id, query }).await;
        }
        self.nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .search(project_id, query)
                    .await
                    .on("session:search")
            })
            .await
    }

    /// `session:agents` (SESS-164, HOST-198): every subagent the session has
    /// started, oldest first. None for an id that isn't safe in a path
    /// (SESS-008).
    pub async fn agents(&self, project_id: &str, session_id: &str) -> CommandResult<Vec<AgentInfo>> {
        if let Some(route) = self.nodus.route_project(project_id) {
            let (project_id, session_id) = (project_id.to_owned(), session_id.to_owned());
            return route.call(Request::SessionAgents { project_id, session_id }).await;
        }
        self.nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let project = inner
                    .store
                    .read(|state| state.project(project_id).cloned())
                    .on("session:agents")?;
                if !nodus_transcripts::is_agent_id(session_id) {
                    return Ok(Vec::new());
                }
                // SRV-125: a card in a worktree keeps its agents there.
                let folder = inner.board.session_folder(&project, session_id);
                let files = inner.board.transcripts().list_agent_files(&folder, session_id);
                Ok(inner.agents.read_agents(&inner.status, session_id, &files))
            })
            .await
    }

    /// `session:agent-transcript` (SESS-163, HOST-200): a subagent's steps.
    /// `Not an agent of this session` for ids that aren't safe in a path.
    pub async fn agent_transcript(
        &self,
        project_id: &str,
        session_id: &str,
        agent_id: &str,
    ) -> CommandResult<Vec<TranscriptMessage>> {
        if let Some(route) = self.nodus.route_project(project_id) {
            return route
                .call(Request::SessionAgentTranscript {
                    project_id: project_id.to_owned(),
                    session_id: session_id.to_owned(),
                    agent_id: agent_id.to_owned(),
                })
                .await;
        }
        self.nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .agent_transcript(project_id, session_id, agent_id)
                    .on("session:agent-transcript")
            })
            .await
    }
}
