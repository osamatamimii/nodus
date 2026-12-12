//! Stepping a board's rails (RAIL-050…RAIL-069, RAIL-080…RAIL-085). A step
//! reads what tickets' sessions did since the last one, in order (their
//! waits and their turns' ends), lets rails whose brains have gone be
//! simple, checks the working tickets whose sessions are gone, then starts
//! what's ready, oldest rails first, and last sends brains their reports
//! (RAIL-124). Steps never run two at once, and `Retry`, `Mark done` and
//! `rails:change` wait for the one under way.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nodus_board::BoardError;
use nodus_board::rails::order::{self, Tickets};
use nodus_board::rails::text::{self, TryFailure};
use nodus_board::rails::{Retry, brain_on_board, checks, loose};
use nodus_domain::{
    BoardRail, BoardTicket, PauseWhy, RailMode, RailProcessor, SessionCard, SessionStatus, TicketReport, TicketWorktree,
};

use super::limits::RATE_LIMIT;
use super::{Signal, TurnError};
use crate::wiring::CoreLauncher;
use crate::{CommandResult, Delivery, Nodus, PoolState};

/// RAIL-083: the errors that say the account itself stopped working: the
/// ticket needs the user at once, and isn't retried.
const ACCOUNT_ERRORS: [&str; 3] = ["authentication_failed", "billing_error", "account_on_hold"];
/// RAIL-062: why a working ticket whose session left needs the user.
const SESSION_ARCHIVED: &str = "Its session was archived";
const SESSION_REMOVED: &str = "Its session was removed";

/// How a ticket's try went, once its turn ended.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    /// RAIL-064: its report says it's done, and no check failed.
    Done,
    /// RAIL-080: a failed try, retried once (RAIL-081).
    Failed(TryFailure),
    /// RAIL-083: the user's at once, with why.
    NeedsYou(String),
    /// RAIL-090: stopped at the usage limit: the rails pause, and it goes on
    /// working; that try doesn't count.
    Limit,
    /// SRV-230: on a server, stopped by its account while another is free:
    /// the pool moves its session there, and it goes on working; that try
    /// doesn't count, and nothing pauses.
    Moved,
    /// SRV-230: on a server, stopped by its account with none free till
    /// `until`: its session waits in the pool, and it goes on working; the
    /// rails pause till then.
    PoolLimit(f64),
}

impl TurnError {
    /// What Claude Code said of the error: its last message, else the error.
    fn said(&self) -> String {
        if self.message.trim().is_empty() {
            self.error.clone()
        } else {
            self.message.clone()
        }
    }
}

/// RAIL-064, RAIL-080, RAIL-083, RAIL-090, RAIL-137: how a ticket's turn went, from
/// the error it ended on (RAIL-085), whether its process still runs, and
/// its report from that turn. A dropped session's ticket, with no report
/// to give, is done by a turn that ended well. A loose ticket's session
/// works for no rail, so the usage limit pauses none: it needs the user,
/// as an account's error does (TICKET-037).
fn outcome(ticket: &BoardTicket, failure: Option<&TurnError>, live: bool) -> Outcome {
    match failure {
        Some(failure) if ACCOUNT_ERRORS.contains(&failure.error.as_str()) => Outcome::NeedsYou(failure.said()),
        Some(failure) if failure.error == RATE_LIMIT && !ticket.on_rail() => Outcome::NeedsYou(failure.said()),
        Some(failure) if failure.error == RATE_LIMIT => Outcome::Limit,
        Some(failure) => Outcome::Failed(TryFailure::Error(failure.said())),
        None if !live && ticket.report.is_none() => Outcome::Failed(TryFailure::Stopped),
        None if ticket.step.is_some() && ticket.report.is_none() => Outcome::Done,
        None => match text::verdict(ticket.report.as_ref()) {
            Ok(()) => Outcome::Done,
            Err(failure) => Outcome::Failed(failure),
        },
    }
}

/// RAIL-195: whether a ticket's turn that ended waits for the user's
/// answers rather than being judged: it asked them a form's questions, and
/// ended on no error with its process running and no report from it.
fn waits_for_answers(ticket: &BoardTicket, signal: &Signal) -> bool {
    signal.asked && signal.failure.is_none() && signal.live && ticket.report.is_none()
}

/// SRV-230: on a server, a turn its account ended (its limit, or one of
/// RAIL-083's errors) is the pool's: moved, waiting, or the user's when
/// every account has stopped, in the pool's words. None for any other end.
fn on_server(failure: &TurnError, pool: PoolState) -> Option<Outcome> {
    let account = failure.error == RATE_LIMIT || ACCOUNT_ERRORS.contains(&failure.error.as_str());
    if !account {
        return None;
    }
    Some(match pool {
        PoolState::Free => Outcome::Moved,
        PoolState::Limited { until } => Outcome::PoolLimit(until),
        PoolState::Failed(words) => Outcome::NeedsYou(words),
    })
}

impl Nodus {
    /// RAIL-053: one step of a board's rails, never two at once. An
    /// archived project's, or a server's in an app, isn't stepped.
    pub(crate) async fn step_rails(&self, project_id: &str) {
        let _step = self.inner.rails.step.lock().await;
        // A step that waited for one under way when the app began quitting.
        if self.inner.rails_closed() {
            return;
        }
        let signals = self.inner.take_signals(project_id);
        let local = self.inner.store.read(|state| {
            state.project(project_id).is_ok_and(|p| p.archived != Some(true))
                && state.project_server(project_id).is_none()
        });
        if !local {
            return;
        }
        for signal in signals {
            self.on_signal(project_id, &signal).await;
        }
        // RAIL-093: rails whose usage limit has reset go on.
        self.limit_over(project_id).await;
        // RAIL-129: a rail whose brain left the board is simple again.
        self.inner.board.brains_gone(project_id);
        self.check_working(project_id).await;
        // 28 CHECK-011, CHECK-026
        self.follow_checks(project_id).await;
        self.start_ready(project_id).await;
        // RAIL-124
        self.send_brain_reports(project_id).await;
        // VIEW-178
        self.inner.views.send_ticket_reports(project_id).await;
    }

    /// The ticket a session's turn worked on (RAIL-068), while the session
    /// still works on it: it's the ticket's latest session, and the ticket
    /// takes a place on its rail (working, or its session waiting for the
    /// user mid-turn), or, loose, its ▶ started that session and it's
    /// mid-try (TICKET-037).
    fn working_ticket(&self, project_id: &str, session_id: &str, ticket_id: &str) -> Option<BoardTicket> {
        let ticket = self.inner.board.ticket(project_id, ticket_id)?;
        let at_work = self
            .inner
            .store
            .read(|state| state.board(project_id).is_some_and(|b| loose::at_work(b, &ticket)));
        (ticket.latest_session() == Some(session_id) && at_work).then_some(ticket)
    }

    /// RAIL-062, RAIL-064, RAIL-195, RAIL-196: what a ticket's session did,
    /// for the ticket its turn worked on then.
    async fn on_signal(&self, project_id: &str, signal: &Signal) {
        let board = &self.inner.board;
        if signal.prompted {
            board.ticket_prompted(project_id, &signal.ticket, &signal.session_id);
            return;
        }
        let Some(ticket) = self.working_ticket(project_id, &signal.session_id, &signal.ticket) else {
            return;
        };
        match signal.status {
            SessionStatus::Working => board.ticket_session_waiting(project_id, &ticket.id, false),
            SessionStatus::Waiting => board.ticket_session_waiting(project_id, &ticket.id, true),
            SessionStatus::Done if waits_for_answers(&ticket, signal) => {
                self.inner.not_stopped_at_limit(&ticket.id);
                board.ticket_session_waiting(project_id, &ticket.id, true);
            }
            SessionStatus::Done => {
                let failure = signal.failure.clone();
                self.turn_ended(project_id, &ticket, &signal.session_id, signal.live, failure)
                    .await;
            }
        }
    }

    /// RAIL-064…RAIL-066, RAIL-080…RAIL-083, RAIL-137: a ticket's session
    /// ended its turn (`live` when its process still runs): the ticket is
    /// done, gets its second try, or needs the user.
    async fn turn_ended(
        &self,
        project_id: &str,
        ticket: &BoardTicket,
        session_id: &str,
        live: bool,
        failure: Option<TurnError>,
    ) {
        let board = &self.inner.board;
        let pool = self.inner.pool_state();
        // SRV-230: its process stopping as the pool moves it to another
        // account isn't RAIL-067's stop.
        if pool.is_some() && !live && failure.is_none() && self.inner.stopped_at_limit(&ticket.id) {
            return;
        }
        let outcome = match (pool, &failure) {
            (Some(pool), Some(failure)) => on_server(failure, pool),
            _ => None,
        }
        .unwrap_or_else(|| outcome(ticket, failure.as_ref(), live));
        if !matches!(outcome, Outcome::Limit | Outcome::Moved | Outcome::PoolLimit(_)) {
            self.inner.not_stopped_at_limit(&ticket.id);
        }
        match outcome {
            Outcome::Limit => self.inner.limit_reached(Some((&ticket.id, session_id))),
            Outcome::Moved => self.inner.waits_for_account(&ticket.id, session_id),
            Outcome::PoolLimit(until) => {
                self.inner.waits_for_account(&ticket.id, session_id);
                self.inner.pool_limited(until);
            }
            Outcome::Done => {
                // RAIL-137: a dropped session's summary is its last words.
                if ticket.step.is_some() && ticket.report.is_none() {
                    let report = TicketReport {
                        at: board.now(),
                        done: true,
                        summary: board.last_words(session_id).unwrap_or_default(),
                        checks: Vec::new(),
                        prs: Vec::new(),
                        send_to: None,
                    };
                    board.set_ticket_report(project_id, &ticket.id, report);
                }
                self.reported_done(project_id, &ticket.id).await;
            }
            Outcome::NeedsYou(reason) => board.ticket_needs_you(project_id, &ticket.id, &reason),
            Outcome::Failed(failure) => self.try_failed(project_id, ticket, &failure).await,
        }
    }

    /// RAIL-064, 28 CHECK-010: a ticket whose turn counts as done. On a rail
    /// whose checks run it's `checking`, its session let go of, and its run
    /// of them begins; otherwise it's done at once, as before. CHECK-142:
    /// while the rail's checks wait for the user, nothing runs yet.
    async fn reported_done(&self, project_id: &str, ticket_id: &str) {
        match self.inner.board.start_checking(project_id, ticket_id) {
            Some(run) if run.waits_for_you => {}
            Some(run) => self.begin_checks(project_id, ticket_id, run.at),
            None => self.ticket_done(project_id, ticket_id).await,
        }
    }

    /// RAIL-065, RAIL-066, RAIL-100: a ticket done on its rail, its fresh
    /// session's process stopped; then its rail's arrows act.
    async fn ticket_done(&self, project_id: &str, ticket_id: &str) {
        match self.inner.board.ticket_finished(project_id, ticket_id) {
            Ok(_) => self.act_on_outputs(project_id, ticket_id).await,
            Err(err) => tracing::warn!(%err, "[rails] couldn't finish {ticket_id}"),
        }
    }

    /// RAIL-081, RAIL-082, RAIL-126: a failed try. The first on a simple
    /// rail gets one more in the same session; a second leaves the ticket
    /// needing the user. On a rail whose brain is on the board, it needs
    /// the user at once and the brain hears of it: it may retry the first.
    /// 28 CHECK-022: so is a run of the rail's checks that failed.
    pub(super) async fn try_failed(&self, project_id: &str, ticket: &BoardTicket, failure: &TryFailure) {
        let board = &self.inner.board;
        let brain = self.inner.store.read(|state| {
            state.board(project_id).is_some_and(|b| {
                b.rails
                    .get(&ticket.rail)
                    .is_some_and(|rail| rail.mode == RailMode::Brain && brain_on_board(b, rail))
            })
        });
        if brain {
            let latest = board.ticket(project_id, &ticket.id).unwrap_or_else(|| ticket.clone());
            board.ticket_try_failed(project_id, &ticket.id, &failure.for_user(), latest.tries < 2);
            return;
        }
        if let Some(retry) = board.retry_after_failure(project_id, &ticket.id, failure) {
            if let Err(err) = self.hand_over(project_id, &retry).await {
                let why = format!("Couldn’t start its session: {}", err.message());
                board.ticket_needs_you(project_id, &ticket.id, &why);
            }
            return;
        }
        board.ticket_needs_you(project_id, &ticket.id, &failure.for_user());
    }

    /// RAIL-062, RAIL-067: working tickets whose sessions have gone. One
    /// archived or taken off the board needs the user; one whose process
    /// isn't running (the session host restarted, the app was closed while
    /// it worked) has its turn treated as ended, unless it waits for the
    /// usage limit to reset (its turn stopped there, or its rail is paused
    /// at it): going on resumes it (RAIL-093).
    async fn check_working(&self, project_id: &str) {
        let working: Vec<(BoardTicket, Option<bool>, bool)> = self.inner.store.read(|state| {
            let Some(b) = state.board(project_id) else {
                return Vec::new();
            };
            b.tickets
                .values()
                .filter(|t| loose::at_work(b, t))
                .filter_map(|t| {
                    let session = t.latest_session()?;
                    let limited = b
                        .rails
                        .get(&t.rail)
                        .and_then(|r| r.paused.as_ref())
                        .is_some_and(|p| p.why == PauseWhy::Limit);
                    Some((t.clone(), b.nodes.get(session).map(|n| n.archived), limited))
                })
                .collect()
        });
        let board = &self.inner.board;
        for (ticket, archived, limited) in working {
            let Some(session_id) = ticket.latest_session() else {
                continue;
            };
            let waits = limited || self.inner.stopped_at_limit(&ticket.id);
            // SRV-123: one on its way, after its worktree's setup, hasn't stopped.
            let starting = self.inner.session_starting(session_id);
            match archived {
                None => board.ticket_needs_you(project_id, &ticket.id, SESSION_REMOVED),
                Some(true) => board.ticket_needs_you(project_id, &ticket.id, SESSION_ARCHIVED),
                Some(false) if !waits && !starting && !self.inner.host.is_live(session_id) => {
                    let failure = self.inner.take_failure(session_id);
                    self.turn_ended(project_id, &ticket, session_id, false, failure).await;
                }
                Some(false) => {}
            }
        }
    }

    /// RAIL-052…RAIL-054, RAIL-060, RAIL-069: starts what's ready on the
    /// board's rails, oldest rails first, each rail's oldest first, while
    /// its pace leaves a place. A ticket is tried once a step.
    async fn start_ready(&self, project_id: &str) {
        // SRV-227: while a host of another protocol is in the way, nothing
        // starts: the next ticket waits on its rail for the new host, as
        // its rail's footer and its card say (RAIL-025, TICKET-020). A
        // stale host of this protocol takes them, and goes once it's idle.
        if self.inner.host.waits_for_other_protocol() {
            let held = self.held_for_host(project_id);
            self.inner.board.wait_for_host(project_id, &held);
            return;
        }
        self.inner.board.wait_for_host(project_id, &HashMap::new());
        let mut tried: HashSet<String> = HashSet::new();
        loop {
            // TICKET-065: a rail whose draft runs starts none of its tickets.
            let drafting = self.inner.rails_drafting();
            let next = self.inner.store.read(|state| {
                let b = state.board(project_id)?;
                let tickets = Tickets::new(b.tickets.values());
                let mut rails: Vec<&BoardRail> = b.rails.values().filter(|r| !drafting.contains(&r.id)).collect();
                rails.sort_by(|x, y| x.created_at.total_cmp(&y.created_at));
                rails.into_iter().find_map(|rail| {
                    order::to_start(&tickets, rail, brain_on_board(b, rail))
                        .into_iter()
                        .find(|t| !tried.contains(&t.id))
                        .map(|t| (rail.processor, t.clone()))
                })
            });
            let Some((processor, ticket)) = next else {
                return;
            };
            // SRV-230: on a server whose pool has no account free, a ticket
            // that would start waits in its place, and the rails pause.
            if processor != RailProcessor::None
                && let Some(PoolState::Limited { until }) = self.inner.pool_state()
            {
                self.inner.pool_limited(until);
                return;
            }
            tried.insert(ticket.id.clone());
            match processor {
                // RAIL-069: no session: done at once, and its rail's arrows
                // act straight away.
                RailProcessor::None => self.ticket_done(project_id, &ticket.id).await,
                RailProcessor::Session => self.start_in_one_session(project_id, &ticket).await,
                RailProcessor::Fresh => self.start_fresh(project_id, &ticket).await,
            }
        }
    }

    /// SRV-227: what each rail would start now but for a host of another
    /// protocol in the way, by rail id: what [`Self::start_ready`] would
    /// try. A rail whose draft runs (TICKET-065) holds its tickets itself,
    /// and while the pool has no account free (SRV-230) so does every rail
    /// whose tickets take a session, so theirs wait for more than the host.
    fn held_for_host(&self, project_id: &str) -> HashMap<String, Vec<String>> {
        let drafting = self.inner.rails_drafting();
        let no_account = matches!(self.inner.pool_state(), Some(PoolState::Limited { .. }));
        self.inner.store.read(|state| {
            let Some(b) = state.board(project_id) else {
                return HashMap::new();
            };
            let tickets = Tickets::new(b.tickets.values());
            b.rails
                .values()
                .filter(|rail| !drafting.contains(&rail.id))
                .filter(|rail| !no_account || rail.processor == RailProcessor::None)
                .filter_map(|rail| {
                    let ready: Vec<String> = order::to_start(&tickets, rail, brain_on_board(b, rail))
                        .into_iter()
                        .map(|t| t.id.clone())
                        .collect();
                    (!ready.is_empty()).then(|| (rail.id.clone(), ready))
                })
                .collect()
        })
    }

    /// RAIL-068: a ready ticket on a `session` rail, worked in the rail's
    /// one session, which takes them in turn (one at a time, whatever the
    /// pace): handed over to it, or a new one started on it when the rail
    /// has none on the board. It's `working` first, so it never starts
    /// twice.
    async fn start_in_one_session(&self, project_id: &str, ticket: &BoardTicket) {
        let board = &self.inner.board;
        let Some(ticket) = board.claim_ticket(project_id, &ticket.id) else {
            return;
        };
        // RAIL-137: a dropped session's ticket goes on in it, with its step.
        if let Some(step) = ticket.step.clone() {
            return self.deliver_step(project_id, &ticket, &step).await;
        }
        self.env().await;
        let launcher = CoreLauncher(Arc::downgrade(&self.inner));
        match board.start_in_one_session(project_id, &ticket.id, &launcher).await {
            Ok(Some(next)) => {
                self.keep_start_commit(project_id, &ticket.id).await;
                if let Err(err) = self.hand_over(project_id, &next).await {
                    let why = format!("Couldn’t start its session: {}", err.message());
                    board.ticket_needs_you(project_id, &ticket.id, &why);
                }
            }
            Ok(None) => self.keep_start_commit(project_id, &ticket.id).await,
            Err(err) => tracing::warn!(%err, "[rails] {} couldn't start", ticket.label()),
        }
    }

    /// CHECK-017: the commit a ticket's folder is at as its first try on a
    /// rail whose checks run starts, so its checks know whether it made
    /// any. Its later tries there keep it.
    async fn keep_start_commit(&self, project_id: &str, ticket_id: &str) {
        let wants = self.inner.store.read(|state| {
            state.board(project_id).is_some_and(|b| {
                b.tickets
                    .get(ticket_id)
                    .is_some_and(|t| t.start_commit.is_none() && checks::checks_run(b, t))
            })
        });
        let Some(dir) = wants.then(|| self.check_dir(project_id, ticket_id)).flatten() else {
            return;
        };
        if let Some(commit) = self.head_commit(&dir).await {
            self.inner.board.set_start_commit(project_id, ticket_id, &commit);
        }
    }

    /// RAIL-060, RAIL-070…RAIL-075: a ready ticket in a session of its own.
    /// It's `working` before anything else, so it never starts twice; then
    /// it gets its worktree (one it has already, from an earlier rail or
    /// try, it keeps), then its session on its first prompt.
    async fn start_fresh(&self, project_id: &str, ticket: &BoardTicket) {
        let board = &self.inner.board;
        let Some(ticket) = board.claim_ticket(project_id, &ticket.id) else {
            return;
        };
        // RAIL-137: a dropped session's ticket goes on in it, with its step.
        if let Some(step) = ticket.step.clone() {
            self.keep_start_commit(project_id, &ticket.id).await;
            return self.deliver_step(project_id, &ticket, &step).await;
        }
        if let Err(why) = self.work_fresh(project_id, &ticket).await {
            tracing::warn!("[rails] {} couldn't start: {why}", ticket.label());
        }
    }

    /// RAIL-060, RAIL-070…RAIL-075: a claimed ticket's own session: its
    /// worktree first (one it has already, from an earlier rail or try, it
    /// keeps), then the session on its first prompt. One that can't start
    /// leaves the ticket needing the user, with why.
    async fn work_fresh(&self, project_id: &str, ticket: &BoardTicket) -> Result<SessionCard, String> {
        let board = &self.inner.board;
        let project = self
            .inner
            .store
            .read(|state| state.project(project_id).cloned())
            .map_err(|err| err.to_string())?;
        let session_id = uuid::Uuid::new_v4().to_string();
        let mut start = None;
        if ticket.worktree.is_none() {
            match self.inner.ticket_worktree(&project, ticket, &session_id).await {
                Ok(Some((worktree, from))) => {
                    board.set_ticket_worktree(project_id, &ticket.id, &worktree);
                    start = Some(from);
                }
                Ok(None) => {}
                Err(why) => {
                    board.ticket_needs_you(project_id, &ticket.id, &why);
                    return Err(why);
                }
            }
        }
        self.keep_start_commit(project_id, &ticket.id).await;
        self.env().await;
        let launcher = CoreLauncher(Arc::downgrade(&self.inner));
        board
            .start_ticket(project_id, &ticket.id, &session_id, start.as_deref(), &launcher)
            .await
            .map_err(|err| format!("Couldn’t start its session: {err}"))
    }

    /// TICKET-036: a loose ticket's ▶: it works where it is, in a session
    /// of its own beside it, as a fresh rail would start it (RAIL-060,
    /// RAIL-070), told to report with `finish_ticket`. It waits for the
    /// step under way, and is `working` before its session starts. One
    /// that can't start needs the user, and says why.
    pub(crate) async fn start_here(&self, project_id: &str, ticket_id: &str) -> Result<SessionCard, BoardError> {
        let _step = self.inner.rails.step.lock().await;
        let ticket = self.inner.board.claim_here(project_id, ticket_id)?;
        self.work_fresh(project_id, &ticket).await.map_err(BoardError::Invalid)
    }

    /// RAIL-068: a ticket's prompt (its first, or a retry's) delivered into
    /// its session (16 QUEUE-013). A session between turns works on the
    /// ticket from now. One mid-turn has it queued, and works on it once
    /// the turn it starts begins (`Inner::rail_turn_started`), so the turn
    /// under way keeps reporting on its own ticket.
    pub(super) async fn hand_over(&self, project_id: &str, retry: &Retry) -> CommandResult<Delivery> {
        let sessions = self.sessions();
        if !sessions.busy(&retry.session_id) {
            self.inner
                .board
                .hand_ticket_to(project_id, &retry.session_id, &retry.ticket_id);
        }
        sessions.deliver(project_id, &retry.session_id, &retry.prompt).await
    }

    /// RAIL-137: a dropped session's step, delivered into it when its
    /// ticket's turn comes.
    async fn deliver_step(&self, project_id: &str, ticket: &BoardTicket, step: &str) {
        let board = &self.inner.board;
        let found = self.inner.store.read(|state| {
            let b = state.board(project_id)?;
            let rail = b.rails.get(&ticket.rail)?.clone();
            let session = ticket.latest_session()?;
            Some((rail, session.to_owned(), b.nodes.get(session).map(|n| n.archived)))
        });
        let (rail, session_id) = match found {
            Some((rail, session, Some(false))) => (rail, session),
            Some((_, _, Some(true))) => return board.ticket_needs_you(project_id, &ticket.id, SESSION_ARCHIVED),
            _ => return board.ticket_needs_you(project_id, &ticket.id, SESSION_REMOVED),
        };
        let prompt = text::step_prompt(ticket, &rail, step);
        if let Err(err) = self.sessions().deliver_from_app(project_id, &session_id, &prompt).await {
            let why = format!("Couldn’t start its session: {}", err.message());
            board.ticket_needs_you(project_id, &ticket.id, &why);
        }
    }

    /// TICKET-015: a Claude card dropped on a rail, as a ticket it works on.
    /// With no words, its first queued message is its step, taken out of
    /// its queue.
    pub(crate) async fn take_session(
        &self,
        project_id: &str,
        rail_id: &str,
        session_id: &str,
        step: Option<&str>,
    ) -> Result<BoardTicket, BoardError> {
        let mut step = nodus_domain::js::trim(step.unwrap_or_default()).to_owned();
        let mut rest = None;
        if step.is_empty() {
            let mut queue = self.sessions().queue(session_id);
            if !queue.is_empty() {
                step = queue.remove(0).text;
                rest = Some(queue);
            }
        }
        // RAIL-071: with the card's worktree, its pull request going into
        // the repository's base.
        let project = self.inner.store.read(|state| state.project(project_id).cloned())?;
        let worktree = match self
            .inner
            .board
            .read_node(project_id, session_id)
            .and_then(|n| n.worktree())
        {
            Some(own) => self.inner.base_branch(&project).await.map(|base| TicketWorktree {
                path: own.path,
                branch: own.branch,
                base,
            }),
            None => None,
        };
        let ticket = self
            .inner
            .board
            .take_session(project_id, rail_id, session_id, &step, worktree)?;
        if let Some(rest) = rest
            && let Err(err) = self.sessions().set_queue(session_id, rest).await
        {
            tracing::warn!("[rails] couldn't take the step out of the queue: {err}");
        }
        Ok(ticket)
    }

    /// RAIL-084 `Retry`: the ticket works again in its session, told why it
    /// failed last time; one that couldn't start waits to start again.
    pub(crate) async fn retry_ticket(
        &self,
        project_id: &str,
        ticket_id: &str,
        note: Option<&str>,
    ) -> Result<(), BoardError> {
        let _step = self.inner.rails.step.lock().await;
        let retry = self.inner.board.retry_ticket(project_id, ticket_id, note)?;
        if let Some(retry) = retry
            && let Err(err) = self.hand_over(project_id, &retry).await
        {
            let why = format!("Couldn’t start its session: {}", err.message());
            self.inner.board.ticket_needs_you(project_id, ticket_id, &why);
            return Err(BoardError::Start(err.message));
        }
        Ok(())
    }

    /// RAIL-084 `Mark done`: done as RAIL-065 has it, with what it has, a
    /// working one's session stopped first; then its rail's arrows act.
    pub(crate) async fn mark_ticket_done(&self, project_id: &str, ticket_id: &str) -> Result<BoardTicket, BoardError> {
        let _step = self.inner.rails.step.lock().await;
        let was_done = self
            .inner
            .board
            .ticket(project_id, ticket_id)
            .is_some_and(|t| t.is_done());
        let ticket = self.inner.board.mark_done(project_id, ticket_id)?;
        // RAIL-084: and its rail's arrows act.
        if !was_done {
            self.act_on_outputs(project_id, ticket_id).await;
        }
        Ok(ticket)
    }

    /// RAIL-171 `mark_ticket_done`: done as `Mark done` does it, waiting for
    /// the step under way, with the report the session's call gives; the
    /// board sends it along its rail's arrows, and what they send Claude
    /// cards is delivered.
    pub(crate) async fn mark_ticket_done_by(
        &self,
        project_id: &str,
        self_id: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let _step = self.inner.rails.step.lock().await;
        let marked = self.inner.board.mark_ticket_done_from(project_id, self_id, args)?;
        self.deliver_rail_messages(project_id, marked.messages).await;
        Ok(marked.answer)
    }
}

#[cfg(test)]
mod tests {
    use nodus_domain::TicketCheck;
    use serde_json::json;

    use super::*;

    fn ticket() -> BoardTicket {
        serde_json::from_value(json!({
            "id": "t", "number": 41, "title": "Export", "brief": "Do it.",
            "source": { "kind": "you" }, "rail": "r", "status": "working",
            "since": 1, "createdAt": 1, "tries": 1
        }))
        .unwrap()
    }

    fn report(done: bool, checks: &[(&str, bool)]) -> TicketReport {
        TicketReport {
            at: 2.0,
            done,
            summary: "Added the export.".into(),
            checks: checks
                .iter()
                .map(|(c, p)| TicketCheck {
                    check: (*c).into(),
                    passed: *p,
                })
                .collect(),
            prs: Vec::new(),
            send_to: None,
        }
    }

    fn error(error: &str, message: &str) -> TurnError {
        TurnError {
            error: error.into(),
            message: message.into(),
        }
    }

    #[test]
    fn rail_064_a_reported_done_turn_is_done() {
        let mut t = ticket();
        t.report = Some(report(true, &[("tests pass", true)]));
        assert_eq!(outcome(&t, None, true), Outcome::Done);
        // RAIL-067: one whose process stopped after it reported.
        assert_eq!(outcome(&t, None, false), Outcome::Done);
    }

    #[test]
    fn rail_080_why_a_try_failed() {
        let mut t = ticket();
        assert_eq!(outcome(&t, None, true), Outcome::Failed(TryFailure::NoReport));
        assert_eq!(outcome(&t, None, false), Outcome::Failed(TryFailure::Stopped));
        t.report = Some(report(false, &[]));
        assert_eq!(
            outcome(&t, None, true),
            Outcome::Failed(TryFailure::NotDone("Added the export.".into()))
        );
        t.report = Some(report(true, &[("tests pass", false), ("lint", true)]));
        assert_eq!(
            outcome(&t, None, true),
            Outcome::Failed(TryFailure::DoneWhen(vec!["tests pass".into()]))
        );
        let failed = error("server_error", "API Error: 500 Internal server error");
        assert_eq!(
            outcome(&t, Some(&failed), true),
            Outcome::Failed(TryFailure::Error("API Error: 500 Internal server error".into()))
        );
        assert_eq!(
            outcome(&t, Some(&error("server_error", "")), true),
            Outcome::Failed(TryFailure::Error("server_error".into()))
        );
    }

    #[test]
    fn rail_083_an_account_that_stopped_working_is_the_users_at_once() {
        for code in ACCOUNT_ERRORS {
            let failed = error(code, "Invalid API key · Please run /login");
            assert_eq!(
                outcome(&ticket(), Some(&failed), true),
                Outcome::NeedsYou("Invalid API key · Please run /login".into())
            );
        }
    }

    #[test]
    fn rail_090_a_turn_stopped_at_the_usage_limit_isnt_a_failed_try() {
        let mut t = ticket();
        let limit = error("rate_limit", "You've hit your limit · resets 2pm");
        assert_eq!(outcome(&t, Some(&limit), true), Outcome::Limit);
        t.report = Some(report(true, &[]));
        assert_eq!(outcome(&t, Some(&limit), false), Outcome::Limit);
        // TICKET-037: a loose ticket's pauses no rail: it needs the user.
        t.rail = String::new();
        assert_eq!(
            outcome(&t, Some(&limit), true),
            Outcome::NeedsYou("You've hit your limit · resets 2pm".into())
        );
    }

    #[test]
    fn srv_230_a_turn_its_account_ended_is_the_pools_on_a_server() {
        let limit = error("rate_limit", "You've hit your limit");
        assert_eq!(on_server(&limit, PoolState::Free), Some(Outcome::Moved));
        assert_eq!(
            on_server(&limit, PoolState::Limited { until: 5.0 }),
            Some(Outcome::PoolLimit(5.0))
        );
        let words = "Every Claude account has stopped working. Add one in Settings → Servers.";
        for code in ACCOUNT_ERRORS {
            let failed = error(code, "Invalid API key");
            assert_eq!(on_server(&failed, PoolState::Free), Some(Outcome::Moved));
            assert_eq!(
                on_server(&failed, PoolState::Failed(words.into())),
                Some(Outcome::NeedsYou(words.into()))
            );
        }
        // Any other error is a failed try, as on a Mac.
        assert_eq!(on_server(&error("server_error", "boom"), PoolState::Free), None);
    }

    #[test]
    fn rail_137_a_dropped_sessions_turn_that_ends_well_is_done() {
        let mut t = ticket();
        t.step = Some("Ship it.".into());
        assert_eq!(outcome(&t, None, true), Outcome::Done);
        assert_eq!(
            outcome(&t, Some(&error("server_error", "boom")), true),
            Outcome::Failed(TryFailure::Error("boom".into()))
        );
    }

    fn ended(asked: bool) -> Signal {
        Signal {
            project_id: "p".into(),
            session_id: "s".into(),
            ticket: "t".into(),
            status: SessionStatus::Done,
            live: true,
            failure: None,
            asked,
            prompted: false,
        }
    }

    #[test]
    fn rail_195_a_turn_that_asked_the_user_waits_for_their_answers() {
        let mut t = ticket();
        assert!(waits_for_answers(&t, &ended(true)));
        // One that didn't ask is judged (RAIL-064), and fails with no report.
        assert!(!waits_for_answers(&t, &ended(false)));
        // One that ended on an error, or whose process stopped, is judged.
        let failed = Signal {
            failure: Some(error("server_error", "boom")),
            ..ended(true)
        };
        assert!(!waits_for_answers(&t, &failed));
        let stopped = Signal {
            live: false,
            ..ended(true)
        };
        assert!(!waits_for_answers(&t, &stopped));
        // A report from that turn is judged as it says, asked or not.
        t.report = Some(report(false, &[]));
        assert!(!waits_for_answers(&t, &ended(true)));
    }

    #[test]
    fn rail_195_a_form_in_the_turns_last_words_asks() {
        use super::super::asks_in_words;
        assert!(asks_in_words(
            "Two things first:\n\n```questions\n{\"title\":\"Disk\",\"questions\":[]}\n```\n"
        ));
        assert!(!asks_in_words("Should I delete the simulators?"));
        // Another fence, or one never closed, isn't a form.
        assert!(!asks_in_words("```json\n{}\n```"));
        assert!(!asks_in_words("```questions\n{"));
    }
}
