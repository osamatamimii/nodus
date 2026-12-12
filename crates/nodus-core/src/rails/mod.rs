//! `window.api.rails` (spec 23) and what the core does for a board's rails:
//! it steps them every few seconds and after every change (RAIL-053),
//! starting the tickets that are ready in sessions of their own
//! (`engine.rs`), each in a worktree of its own (`worktrees.rs`); it reads
//! how their turns end, and has a rail's arrows act on what's finished
//! (`outputs.rs`). A rail with a brain has a session planning its tickets,
//! told what happens to them (`brain.rs`). Rails pause at the account's
//! usage limit, and go on when it resets (`limits.rs`). The board tools'
//! rail tools poke it (`tools.rs`). Claude guesses what a rail could do
//! (`rails:suggest`, RAIL-179…RAIL-181), its answers kept in memory
//! (`guesses.rs`), and sets a rail up from one line (`rails:draft-rail`,
//! RAIL-182…RAIL-186): a rail has one draft at a time, and its tickets
//! wait while it runs (RAIL-177). A rail's checks (spec 28) run in
//! `checks.rs`, `agents.rs` and `ci.rs`; Claude chooses and changes them
//! (`rails:draft-checks`, `rails:change-checks`, CHECK-084…CHECK-087), one
//! run at a time a rail.
//!
//! On a Nodus server (18 SRV-220…SRV-234) its own core steps its boards'
//! rails, whether or not anyone's app is open; a member's app sends a
//! server board's commands to its server (`rails:*`, SRV-221) and steps
//! none of them. The usage limit there is the pool's (`limits.rs`).

mod agents;
mod brain;
mod checks;
mod ci;
mod engine;
mod guesses;
mod limits;
mod outputs;
mod tools;
mod worktrees;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use nodus_board::geometry::Point;
use nodus_board::rails::checks::{BEING_CHANGED, HAS_IT, RailChecksSet, SAY_WHAT, none_found};
use nodus_board::rails::setup::{BEING_SET_UP, UPDATE_FOR_SETUP};
use nodus_board::rails::{NOT_ON_SERVERS, NewTicket, RAIL_GONE, RailPatch, RailSetUp, TicketPatch, UPDATE_THE_SERVER};
use nodus_domain::{BoardRail, BoardTicket, Event, SessionCard, SessionStatus, Transfer, ViewEvent};
use nodus_remote::Request;
use nodus_remote::wire::Spot;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::error::OnChannel;
use crate::nodus::{Inner, Nodus, lock};
use crate::routing::Route;
use crate::{CommandError, CommandResult};

pub(crate) use tools::CoreRailTools;

/// How often every board's rails are stepped (RAIL-053).
const TICK: Duration = Duration::from_secs(5);

/// TICKET-011: what Claude drafted from the user's sentence, for the ticket
/// card to check.
pub use nodus_actions::TicketDraft;

/// RAIL-179: Claude's guesses at what a rail could do, as `rails:suggest`
/// answers them.
pub use nodus_actions::{RailGuess, RailGuesses};

/// How a session's turn ended on an API error (RAIL-085): its
/// `StopFailure`'s `error` and `last_assistant_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnError {
    pub(crate) error: String,
    pub(crate) message: String,
}

/// RAIL-085: a session's last `StopFailure`, kept for its turn's end.
#[derive(Debug)]
struct KeptFailure {
    error: TurnError,
    /// 16 QUEUE-015: the session is to be sent `Continue.` after it, so a
    /// ticket's turn isn't judged when it ends (RAIL-064).
    goes_on: bool,
    /// Its turn's `done` came while it went on, and was let by.
    held: bool,
}

/// A status change of a session working on a ticket, for its board's next
/// step, in the order they came, with the ticket its turn worked on then
/// (RAIL-068).
#[derive(Debug, Clone)]
struct Signal {
    project_id: String,
    session_id: String,
    ticket: String,
    status: SessionStatus,
    live: bool,
    /// RAIL-085: how a turn that ended (`done`) failed, taken as it ended,
    /// so a prompt that comes before the step (a session the pool resumed
    /// at once, SRV-230) can't take it away.
    failure: Option<TurnError>,
    /// RAIL-195: whether a turn that ended (`done`) asked the user a form's
    /// questions, taken as it ended, as `failure` is.
    asked: bool,
    /// RAIL-196: a live prompt that started a turn, rather than a status:
    /// the ticket the session works on, needing the user, works again.
    prompted: bool,
}

/// RAIL-195: the board tool whose form asks the user, as Claude Code names
/// it in hooks.
const ASK_TOOL: &str = "mcp__nodus__ask";

/// RAIL-195: whether a turn's last words hold a form (a `questions` fence).
fn asks_in_words(words: &str) -> bool {
    nodus_visual::split_fences(words)
        .iter()
        .any(|s| matches!(s, nodus_visual::Segment::Questions(_)))
}

/// What the core keeps in memory for rails.
#[derive(Default)]
pub(crate) struct Rails {
    /// RAIL-053: steps never run two at once.
    step: tokio::sync::Mutex<()>,
    /// Whether the sessions a running host has were adopted (PLAT-010 step
    /// 8): until then, a ticket's session isn't live because it isn't known
    /// yet (RAIL-067), so nothing is stepped.
    launched: AtomicBool,
    /// Whether the app is quitting (PLAT-034): from then on nothing is
    /// stepped, so sessions stopped on the way out aren't taken for failed
    /// tries and started again.
    closed: AtomicBool,
    /// Boards waiting for a step, and whether a stepper is taking them.
    wanted: Mutex<(HashSet<String>, bool)>,
    /// What tickets' sessions did since their boards' last step.
    signals: Mutex<Vec<Signal>>,
    /// RAIL-073: when each project's repository was last fetched.
    fetched: Mutex<HashMap<String, Instant>>,
    /// RAIL-085: each session's last `StopFailure`, until its next `Stop`
    /// or prompt.
    failures: Mutex<HashMap<String, KeptFailure>>,
    /// RAIL-195: the sessions whose turn under way asked the user a form's
    /// questions, until it ends or their next prompt.
    asked: Mutex<HashSet<String>>,
    /// RAIL-090…RAIL-093: the account's usage limit.
    limits: limits::Limits,
    /// Sessions whose process is on its way: waiting for their worktree's
    /// setup (SRV-123), or being started. None of them has stopped.
    starting: Mutex<HashSet<String>>,
    /// RAIL-177: the rails whose draft runs, by id: one at a time each, and
    /// their tickets don't start meanwhile (TICKET-065).
    drafting: Mutex<HashSet<String>>,
    /// RAIL-181: each board's guesses, kept until the app quits.
    guesses: Arc<guesses::Guesses>,
    /// 28 CHECK-087: the rails Claude is choosing or changing the checks
    /// of, by id: one run at a time each.
    changing_checks: Mutex<HashSet<String>>,
    /// 28 CHECK-012…CHECK-014: tickets' runs of their rails' checks.
    checks: checks::Checks,
}

/// RAIL-177: a rail's draft under way, until dropped.
pub(crate) struct Drafting<'a> {
    rails: &'a Rails,
    rail_id: String,
}

impl Drop for Drafting<'_> {
    fn drop(&mut self) {
        lock(&self.rails.drafting).remove(&self.rail_id);
    }
}

/// CHECK-087: Claude choosing or changing a rail's checks, until dropped.
pub(crate) struct ChangingChecks<'a> {
    rails: &'a Rails,
    rail_id: String,
}

impl Drop for ChangingChecks<'_> {
    fn drop(&mut self) {
        lock(&self.rails.changing_checks).remove(&self.rail_id);
    }
}

/// A session whose process is on its way, until dropped.
pub(crate) struct Starting<'a> {
    rails: &'a Rails,
    session_id: String,
}

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        lock(&self.rails.starting).remove(&self.session_id);
    }
}

/// RAIL-053: every board's rails, stepped every 5 s while the app is open.
pub(crate) async fn follow_rails(core: Weak<Inner>) {
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let Some(inner) = core.upgrade() else {
            return;
        };
        for project_id in inner.boards_with_rails() {
            inner.poke_rails(&project_id);
        }
    }
}

impl Inner {
    /// The local, unarchived projects whose boards have rails, or tickets
    /// (a loose one may be working where it is, TICKET-037), or views with
    /// news for their brains (VIEW-178). On a server, all of its own
    /// (SRV-220); in an app, never a server's.
    pub(crate) fn boards_with_rails(&self) -> Vec<String> {
        self.store.read(|state| {
            state
                .projects
                .iter()
                .filter(|p| p.archived != Some(true) && state.project_server(&p.id).is_none())
                .filter(|p| {
                    state.board(&p.id).is_some_and(|b| {
                        !b.rails.is_empty() || !b.tickets.is_empty() || b.views.values().any(|v| !v.pending.is_empty())
                    })
                })
                .map(|p| p.id.clone())
                .collect()
        })
    }

    /// The launch has adopted the host's sessions: rails are stepped from
    /// now on.
    pub(crate) fn rails_launched(self: &Arc<Self>) {
        self.rails.launched.store(true, Ordering::SeqCst);
        for project_id in self.boards_with_rails() {
            self.poke_rails(&project_id);
        }
    }

    /// A session's process is on its way until the guard is dropped: a
    /// step doesn't take its ticket's turn for ended meanwhile.
    pub(crate) fn starting_session(&self, session_id: &str) -> Starting<'_> {
        lock(&self.rails.starting).insert(session_id.to_owned());
        Starting {
            rails: &self.rails,
            session_id: session_id.to_owned(),
        }
    }

    /// RAIL-177: a draft of the rail starts, until the guard is dropped;
    /// none while one runs already.
    pub(crate) fn drafting_rail(&self, rail_id: &str) -> Option<Drafting<'_>> {
        lock(&self.rails.drafting).insert(rail_id.to_owned()).then(|| Drafting {
            rails: &self.rails,
            rail_id: rail_id.to_owned(),
        })
    }

    /// CHECK-087: Claude chooses or changes a rail's checks until the
    /// guard is dropped; none while a run of that rail goes already.
    pub(crate) fn changing_checks(&self, rail_id: &str) -> Option<ChangingChecks<'_>> {
        lock(&self.rails.changing_checks)
            .insert(rail_id.to_owned())
            .then(|| ChangingChecks {
                rails: &self.rails,
                rail_id: rail_id.to_owned(),
            })
    }

    /// TICKET-065: the rails whose draft runs, whose tickets don't start.
    pub(crate) fn rails_drafting(&self) -> HashSet<String> {
        lock(&self.rails.drafting).clone()
    }

    /// Whether a session's process is on its way: being started, or
    /// waiting for its worktree's setup (SRV-123).
    pub(crate) fn session_starting(&self, session_id: &str) -> bool {
        self.is_setting_up(session_id) || lock(&self.rails.starting).contains(session_id)
    }

    /// The app is quitting: rails are stepped no more.
    pub(crate) fn close_rails(&self) {
        self.rails.closed.store(true, Ordering::SeqCst);
        // CHECK-026: they run again from the start next time.
        self.rails.checks.stop_all();
    }

    /// Whether the app is quitting, so rails are stepped no more.
    pub(crate) fn rails_closed(&self) -> bool {
        self.rails.closed.load(Ordering::SeqCst)
    }

    /// RAIL-053: a step of a board's rails, soon: after the one under way.
    /// Pokes that come meanwhile are one step.
    pub(crate) fn poke_rails(self: &Arc<Self>, project_id: &str) {
        if !self.rails.launched.load(Ordering::SeqCst) || self.rails_closed() {
            return;
        }
        let start = {
            let mut wanted = lock(&self.rails.wanted);
            wanted.0.insert(project_id.to_owned());
            !std::mem::replace(&mut wanted.1, true)
        };
        if start {
            let core = Arc::clone(self);
            self.runtime.spawn(async move {
                let nodus = Nodus { inner: core };
                loop {
                    let projects: Vec<String> = {
                        let mut wanted = lock(&nodus.inner.rails.wanted);
                        if wanted.0.is_empty() {
                            wanted.1 = false;
                            return;
                        }
                        wanted.0.drain().collect()
                    };
                    for project_id in projects {
                        nodus.step_rails(&project_id).await;
                    }
                }
            });
        }
    }

    /// RAIL-053, RAIL-062, RAIL-064: a session working on a ticket changed
    /// status: a rail's, or the one a loose ticket's ▶ started on the board
    /// (TICKET-037). Its board's next step reads it, in order, for the
    /// ticket it works on now (RAIL-068). RAIL-090: a rail's session with no
    /// ticket (its brain, or its one session between tickets) whose turn
    /// stopped at the usage limit pauses the rails.
    pub(crate) fn rail_status(self: &Arc<Self>, session_id: &str, status: SessionStatus, live: bool) {
        // RAIL-195: taken as the turn ends, for any session.
        let asked = status == SessionStatus::Done && lock(&self.rails.asked).remove(session_id);
        let found = self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let node = state.board(project_id)?.nodes.get(session_id)?;
            (node.rail().is_some() || node.ticket().is_some()).then(|| (project_id.to_owned(), node.ticket()))
        });
        let Some((project_id, ticket)) = found else {
            return;
        };
        let Some(ticket) = ticket else {
            let limited = status == SessionStatus::Done
                && self
                    .take_failure(session_id)
                    .is_some_and(|f| f.error == limits::RATE_LIMIT);
            // SRV-230: on a server the pool moves it, and the rails pause
            // only while the pool has no account free.
            if limited && self.hosted().is_none() {
                self.limit_reached(None);
            }
            return;
        };
        // 16 QUEUE-015: a turn a dropped connection ended, which its session
        // goes on from by itself, isn't over for its ticket: the turn after
        // it is judged (RAIL-064).
        if status == SessionStatus::Done && live && self.lets_turn_by(session_id) {
            return;
        }
        let failure = if status == SessionStatus::Done {
            self.take_failure(session_id)
        } else {
            None
        };
        lock(&self.rails.signals).push(Signal {
            project_id: project_id.clone(),
            session_id: session_id.to_owned(),
            ticket,
            status,
            live,
            failure,
            asked,
            prompted: false,
        });
        self.poke_rails(&project_id);
    }

    /// RAIL-196: a live prompt started a turn of a session working on a
    /// ticket: the user's, typed into its chat or terminal, or anything
    /// else delivered to it. Its board's next step reads it, in order, for
    /// the ticket the session works on.
    fn rail_prompted(self: &Arc<Self>, session_id: &str) {
        let found = self.store.read(|state| {
            let project_id = state.project_id_for_session(session_id)?;
            let ticket = state.board(project_id)?.nodes.get(session_id)?.ticket()?;
            Some((project_id.to_owned(), ticket))
        });
        let Some((project_id, ticket)) = found else {
            return;
        };
        lock(&self.rails.signals).push(Signal {
            project_id: project_id.clone(),
            session_id: session_id.to_owned(),
            ticket,
            status: SessionStatus::Working,
            live: true,
            failure: None,
            asked: false,
            prompted: true,
        });
        self.poke_rails(&project_id);
    }

    /// RAIL-068: a session working for a rail started a turn on a prompt
    /// of its own, `live` or replayed from a welcome. A ticket's prompt
    /// makes the turn that ticket's (`Board::turn_started`). A live one the
    /// Stop hook handed over (16 QUEUE-006) came with no `done` before it,
    /// so the turn it follows is read as ended then, for the ticket that
    /// turn worked on (RAIL-064). Any other live prompt is read for the
    /// ticket the session works on (RAIL-196).
    pub(crate) fn rail_turn_started(self: &Arc<Self>, session_id: &str, payload: &Value, live: bool) {
        let prompt = payload.get("prompt").and_then(Value::as_str).unwrap_or_default();
        let Some((project_id, before)) = self.board.turn_started(session_id, prompt) else {
            if live {
                self.rail_prompted(session_id);
            }
            return;
        };
        let handed_over = payload.get("nodusQueued").and_then(Value::as_bool) == Some(true);
        if live
            && handed_over
            && let Some(ticket) = before
        {
            lock(&self.rails.signals).push(Signal {
                project_id: project_id.clone(),
                session_id: session_id.to_owned(),
                ticket,
                status: SessionStatus::Done,
                live: true,
                failure: None,
                asked: false,
                prompted: false,
            });
        }
        self.poke_rails(&project_id);
    }

    /// RAIL-085: a hook from a session's own thread (not an agent's), before
    /// the status machine takes it: a `StopFailure` is kept for its turn's
    /// end, with whether the session goes on by itself after it (16
    /// QUEUE-015); a `Stop` or a prompt forgets the last one. RAIL-195: a
    /// turn that calls `ask`, or whose `Stop` ends on a `questions` fence,
    /// asked the user, until its end; a prompt starts a turn that hasn't.
    /// RAIL-091: a status line's usage limits are kept.
    pub(crate) fn turn_hook(&self, event: &str, session_id: &str, payload: &Value, goes_on: bool) {
        let text = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        match event {
            nodus_sessions::hooks::STATUS_LINE_EVENT => self.keep_rate_limits(payload),
            "StopFailure" => {
                let error = TurnError {
                    error: text("error"),
                    message: text("last_assistant_message"),
                };
                let kept = KeptFailure {
                    error,
                    goes_on,
                    held: false,
                };
                lock(&self.rails.failures).insert(session_id.to_owned(), kept);
            }
            "PreToolUse" if text("tool_name") == ASK_TOOL => {
                lock(&self.rails.asked).insert(session_id.to_owned());
            }
            "Stop" => {
                lock(&self.rails.failures).remove(session_id);
                if asks_in_words(&text("last_assistant_message")) {
                    lock(&self.rails.asked).insert(session_id.to_owned());
                }
            }
            "UserPromptSubmit" => {
                lock(&self.rails.failures).remove(session_id);
                lock(&self.rails.asked).remove(session_id);
            }
            _ => {}
        }
    }

    /// RAIL-085: how a session's last turn ended on an error, taken.
    fn take_failure(&self, session_id: &str) -> Option<TurnError> {
        lock(&self.rails.failures).remove(session_id).map(|kept| kept.error)
    }

    /// 16 QUEUE-015, RAIL-064: whether a session's turn that just ended
    /// failed and goes on by itself, so its `done` is let by: its ticket
    /// keeps working, and its next turn starts (`Continue.`, or anything
    /// sent in its place) with the try's report still to come.
    fn lets_turn_by(&self, session_id: &str) -> bool {
        let mut failures = lock(&self.rails.failures);
        let Some(kept) = failures.get_mut(session_id).filter(|kept| kept.goes_on) else {
            return false;
        };
        kept.held = true;
        true
    }

    /// 16 QUEUE-017, RAIL-064: a session that was to go on by itself after
    /// a dropped connection won't (the user's Cancel, or `Continue.`
    /// couldn't be sent): its ticket's turn is judged as it ended, at once
    /// when its `done` was let by, else when that comes.
    pub(crate) fn goes_on_no_more(self: &Arc<Self>, session_id: &str) {
        let held = lock(&self.rails.failures).get_mut(session_id).is_some_and(|kept| {
            kept.goes_on = false;
            std::mem::take(&mut kept.held)
        });
        if held {
            self.rail_status(session_id, SessionStatus::Done, self.host.is_live(session_id));
        }
    }

    /// Whether a session did something its board's next step is still to
    /// read.
    fn has_signal(&self, session_id: &str) -> bool {
        lock(&self.rails.signals).iter().any(|s| s.session_id == session_id)
    }

    /// The signals for a board's step, in order, taken.
    fn take_signals(&self, project_id: &str) -> Vec<Signal> {
        let mut signals = lock(&self.rails.signals);
        let (mine, rest) = std::mem::take(&mut *signals)
            .into_iter()
            .partition(|s| s.project_id == project_id);
        *signals = rest;
        mine
    }
}

impl Nodus {
    /// `window.api.rails` (spec 23).
    pub fn rails(&self) -> RailsApi<'_> {
        RailsApi { nodus: self, by: None }
    }

    /// SRV-222: whether a server's hello says it does `feature`. None
    /// while it hasn't said hello since the app started.
    pub(crate) fn server_says(&self, server_id: &str, feature: &str) -> Option<bool> {
        let hello = self.inner.remotes.get(server_id)?.status().hello?;
        Some(hello.features.iter().any(|f| f == feature))
    }
}

/// A spot as the wire carries it.
fn spot(p: Point) -> Spot {
    Spot { x: p.x, y: p.y }
}

/// A patch or a new ticket as the wire carries it.
fn as_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// What the wire carried, as the command takes it: `null` is `{}`, and one
/// that doesn't fit fails on the command's channel.
pub fn from_value<T: DeserializeOwned>(channel: &'static str, value: Value) -> CommandResult<T> {
    let value = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(value).map_err(|err| CommandError::new(channel, err.to_string()))
}

/// `window.api.rails`. Each command takes the project first; a failure's
/// text is shown as ACT-083 has it, with the command's channel.
pub struct RailsApi<'a> {
    pub(crate) nodus: &'a Nodus,
    /// The member making the call, on a server: what they make records
    /// them (SRV-228).
    pub(crate) by: Option<&'a str>,
}

impl RailsApi<'_> {
    /// RAIL-160, SRV-222: a server board's commands go to its server, while
    /// its hello says `rails`; one that doesn't is refused here, without
    /// asking it. None for a local board.
    fn server(&self, channel: &'static str, project_id: &str) -> CommandResult<Option<Route>> {
        let Some(route) = self.nodus.route_project(project_id) else {
            return Ok(None);
        };
        match self.nodus.server_says(route.server_id(), nodus_remote::wire::RAILS) {
            Some(false) => Err(CommandError::new(channel, UPDATE_THE_SERVER)),
            // Not heard from yet: the call says it isn't connected.
            Some(true) | None => Ok(Some(route)),
        }
    }

    /// RAIL-193: setting a rail up goes to a server whose hello says
    /// `rail-setup` as well as `rails`; one that doesn't is refused here.
    fn setup_server(&self, channel: &'static str, project_id: &str) -> CommandResult<Option<Route>> {
        let Some(route) = self.server(channel, project_id)? else {
            return Ok(None);
        };
        match self
            .nodus
            .server_says(route.server_id(), nodus_remote::wire::RAIL_SETUP)
        {
            Some(false) => Err(CommandError::new(channel, UPDATE_FOR_SETUP)),
            Some(true) | None => Ok(Some(route)),
        }
    }

    /// 28 CHECK-134: Claude's runs about a rail's checks go to a server
    /// whose hello says `checks` as well as `rails`; one that doesn't is
    /// refused here, without asking it.
    fn checks_server(&self, channel: &'static str, project_id: &str) -> CommandResult<Option<Route>> {
        let Some(route) = self.server(channel, project_id)? else {
            return Ok(None);
        };
        match self.nodus.server_says(route.server_id(), nodus_remote::wire::CHECKS) {
            Some(false) => Err(CommandError::new(channel, checks::NOT_ON_THIS_SERVER)),
            Some(true) | None => Ok(Some(route)),
        }
    }

    /// The project's folder, where Claude reads the repository.
    fn repo(&self, channel: &'static str, project_id: &str) -> CommandResult<PathBuf> {
        self.nodus
            .inner
            .store
            .read(|state| state.project(project_id).map(|p| PathBuf::from(&p.repo_path)))
            .on(channel)
    }

    /// SRV-228: rails and tickets a member made on a server's board record
    /// them.
    fn made(&self, project_id: &str, rails: &[&str], tickets: &[&str]) {
        self.nodus.inner.board.record_maker(project_id, rails, tickets, self.by);
    }

    /// SRV-229: on a server, a change waits for the step under way, so
    /// members' changes land in the order they reach it, each on the board
    /// as the one before left it. None in an app, where only the calls that
    /// say so wait (RAIL-053).
    async fn server_step(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        match self.nodus.inner.hosted() {
            Some(_) => Some(self.nodus.inner.rails.step.lock().await),
            None => None,
        }
    }

    /// Steps the board's rails after a change (RAIL-053).
    fn changed(&self, project_id: &str) {
        self.nodus.inner.poke_rails(project_id);
    }

    /// `rails:create` (RAIL-012): a new rail with its top-left corner `at`
    /// (the board menu's spot), or its middle at `middle` (the middle of the
    /// view, from the `New` menu), in the nearest free spot.
    pub async fn create(&self, project_id: &str, at: Option<Point>, middle: Option<Point>) -> CommandResult<BoardRail> {
        const CHANNEL: &str = "rails:create";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (at, middle) = (at.map(spot), middle.map(spot));
            let project_id = project_id.to_owned();
            return route.call(Request::RailsCreate { project_id, at, middle }).await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let rail = self
            .nodus
            .on_core(async { self.nodus.inner.board.create_rail(project_id, at, middle).on(CHANNEL) })
            .await?;
        self.made(project_id, &[&rail.id], &[]);
        Ok(self.nodus.inner.board.rail(project_id, &rail.id).unwrap_or(rail))
    }

    /// `rails:change`: its name, box, pace, processor, job, mode or pause.
    /// `mode: brain` starts its brain, and `mode: simple` archives it
    /// (RAIL-120, RAIL-129). `paused: false` also goes on from the usage
    /// limit (RAIL-093). It waits for the step under way, and no step runs
    /// while a brain starts, so no ticket slips past it.
    pub async fn change(&self, project_id: &str, rail_id: &str, patch: &RailPatch) -> CommandResult<BoardRail> {
        const CHANNEL: &str = "rails:change";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id, patch) = (project_id.to_owned(), rail_id.to_owned(), as_value(patch));
            return route
                .call(Request::RailsChange {
                    project_id,
                    rail_id,
                    patch,
                })
                .await;
        }
        let board = &self.nodus.inner.board;
        let rail = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                let was = board.rail(project_id, rail_id).and_then(|r| r.paused);
                let rail = board.change_rail(project_id, rail_id, patch).on(CHANNEL)?;
                // RAIL-093, RAIL-094: `Go on`, and `Go on now` at the limit.
                if patch.paused == Some(false)
                    && let Some(was) = was
                {
                    self.nodus.rail_went_on(project_id, rail_id, was.why).await;
                }
                // RAIL-120: while it starts, the rail is `brain` with no
                // `brainId`; one that can't start leaves it simple.
                if board.wants_brain(project_id, rail_id)
                    && let Err(err) = self.nodus.start_brain(project_id, rail_id).await
                {
                    return Err(CommandError::new(CHANNEL, format!("Couldn’t start its brain: {err}")));
                }
                Ok(board.rail(project_id, rail_id).unwrap_or(rail))
            })
            .await?;
        self.changed(project_id);
        Ok(rail)
    }

    /// `rails:remove` (RAIL-032): the rail, its tickets, its sessions and
    /// links.
    pub async fn remove(&self, project_id: &str, rail_id: &str) -> CommandResult<()> {
        const CHANNEL: &str = "rails:remove";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id) = (project_id.to_owned(), rail_id.to_owned());
            return route.call(Request::RailsRemove { project_id, rail_id }).await;
        }
        // SRV-229
        let _step = self.server_step().await;
        self.nodus
            .on_core(async { self.nodus.inner.board.remove_rail(project_id, rail_id).on(CHANNEL) })
            .await?;
        self.changed(project_id);
        Ok(())
    }

    /// `rails:clear` (RAIL-033): `Clear finished`.
    pub async fn clear(&self, project_id: &str, rail_id: &str) -> CommandResult<()> {
        const CHANNEL: &str = "rails:clear";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id) = (project_id.to_owned(), rail_id.to_owned());
            return route.call(Request::RailsClear { project_id, rail_id }).await;
        }
        // SRV-229
        let _step = self.server_step().await;
        self.nodus
            .on_core(async { self.nodus.inner.board.clear_rail(project_id, rail_id).on(CHANNEL) })
            .await?;
        self.changed(project_id);
        Ok(())
    }

    /// `rails:add-ticket` (TICKET-013, TICKET-017): a ticket on a rail, from
    /// the user, waiting after the ones there. It starts once it's ready.
    pub async fn add_ticket(&self, project_id: &str, rail_id: &str, ticket: &NewTicket) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:add-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id, ticket) = (project_id.to_owned(), rail_id.to_owned(), as_value(ticket));
            return route
                .call(Request::RailsAddTicket {
                    project_id,
                    rail_id,
                    ticket,
                })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let ticket = self
            .nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .add_ticket(project_id, rail_id, ticket)
                    .on(CHANNEL)
            })
            .await?;
        self.made(project_id, &[], &[&ticket.id]);
        self.changed(project_id);
        Ok(self.nodus.inner.board.ticket(project_id, &ticket.id).unwrap_or(ticket))
    }

    /// `rails:add-loose-ticket` (TICKET-035): a ticket made on the board,
    /// on no rail, loose with its chip's top-left at `at`. It doesn't run
    /// until its ▶ starts it, or it's dropped on a rail.
    pub async fn add_loose_ticket(
        &self,
        project_id: &str,
        at: Point,
        ticket: &NewTicket,
    ) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:add-loose-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, at, ticket) = (project_id.to_owned(), spot(at), as_value(ticket));
            return route
                .call(Request::RailsAddLooseTicket { project_id, at, ticket })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let ticket = self
            .nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .add_loose_ticket(project_id, at, ticket)
                    .on(CHANNEL)
            })
            .await?;
        self.made(project_id, &[], &[&ticket.id]);
        Ok(self.nodus.inner.board.ticket(project_id, &ticket.id).unwrap_or(ticket))
    }

    /// `rails:start-here` (TICKET-036): a loose ticket's ▶: a Claude session
    /// on it beside it, as a fresh rail starts one, in a worktree of its own
    /// when the rail would give one. The session started; one that can't
    /// start leaves the ticket needing the user, and fails with why.
    pub async fn start_here(&self, project_id: &str, ticket_id: &str) -> CommandResult<SessionCard> {
        const CHANNEL: &str = "rails:start-here";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id) = (project_id.to_owned(), ticket_id.to_owned());
            let card: SessionCard = route.call(Request::RailsStartHere { project_id, ticket_id }).await?;
            route.remember(&card.node.session_id);
            return Ok(card);
        }
        let card = self
            .nodus
            .on_core(self.nodus.start_here(project_id, ticket_id))
            .await
            .on(CHANNEL)?;
        self.changed(project_id);
        Ok(card)
    }

    /// `rails:draft-ticket` (TICKET-011): Claude's draft of a ticket from the
    /// user's sentence, a quick headless `claude -p` in the project's folder
    /// once the login shell's environment is in, as an action's draft. A
    /// failure says `Claude couldn’t draft it: <why>`.
    pub async fn draft_ticket(&self, project_id: &str, rail_id: &str, sentence: &str) -> CommandResult<TicketDraft> {
        const CHANNEL: &str = "rails:draft-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id, sentence) = (project_id.to_owned(), rail_id.to_owned(), sentence.to_owned());
            return route
                .call(Request::RailsDraftTicket {
                    project_id,
                    rail_id,
                    sentence,
                })
                .await;
        }
        self.nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let repo = inner
                    .store
                    .read(|state| state.project(project_id).map(|p| PathBuf::from(&p.repo_path)))
                    .on(CHANNEL)?;
                let rail = inner
                    .board
                    .rail(project_id, rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, RAIL_GONE))?;
                let env = self.nodus.env().await;
                nodus_actions::draft_ticket(&*inner.runner, &env, &repo, &rail.name, rail.job.as_deref(), sentence)
                    .await
                    .map_err(|err| CommandError::new(CHANNEL, format!("Claude couldn’t draft it: {err}")))
            })
            .await
    }

    /// `rails:suggest` (RAIL-179…RAIL-181): up to three guesses at what a
    /// rail could do, or (`next`) at the rail after it, each a label and the
    /// line it stands for, from a quick headless `claude -p` on Haiku
    /// (RAIL-180). Answers are kept in memory for each board, by the rail,
    /// `next` and what the prompt is made from, so they aren't asked for
    /// twice, and an ask while its run is under way waits for that run; a
    /// failure is kept for 60 s (RAIL-181). The run goes on when nobody
    /// waits for it, and its answer is kept all the same. Its errors are
    /// `That rail is gone` and the run's, which the canvas doesn't show.
    pub async fn suggest(&self, project_id: &str, rail_id: &str, next: bool) -> CommandResult<RailGuesses> {
        const CHANNEL: &str = "rails:suggest";
        if let Some(route) = self.setup_server(CHANNEL, project_id)? {
            let (project_id, rail_id) = (project_id.to_owned(), rail_id.to_owned());
            return route
                .call(Request::RailsSuggest {
                    project_id,
                    rail_id,
                    next,
                })
                .await;
        }
        let inner = &self.nodus.inner;
        self.nodus
            .on_core(async {
                let asked = inner
                    .board
                    .guess_context(project_id, rail_id, next)
                    .ok_or_else(|| CommandError::new(CHANNEL, RAIL_GONE))?;
                let repo = inner
                    .store
                    .read(|state| state.project(project_id).map(|p| PathBuf::from(&p.repo_path)))
                    .on(CHANNEL)?;
                let key = guesses::GuessKey {
                    rail_id: rail_id.to_owned(),
                    next,
                    board: asked.key,
                };
                // Run apart from this ask, so its answer is kept when
                // nobody waits for it any more (RAIL-179).
                let core = Arc::downgrade(inner);
                let run = async move {
                    let Some(core) = core.upgrade() else {
                        return Err(guesses::STOPPED.to_owned());
                    };
                    let env = core.env().await;
                    let runner = Arc::clone(&core.runner);
                    drop(core);
                    let ask = nodus_actions::GuessAsk {
                        name: &asked.name,
                        next,
                        rails: &asked.rails,
                        from: &asked.from,
                    };
                    nodus_actions::guess_rails(&*runner, &env, &repo, &ask)
                        .await
                        .map_err(|err| err.to_string())
                };
                let answer = inner.rails.guesses.ask(&inner.runtime, project_id, key, run).await;
                answer
                    .map(|guesses| RailGuesses { guesses })
                    .map_err(|why| CommandError::new(CHANNEL, why))
            })
            .await
    }

    /// `rails:draft-rail` (RAIL-182…RAIL-185): Claude sets the rail up from
    /// one line, with any other rails the line asks for, in a quick headless
    /// `claude -p` as ticket drafting's (TICKET-011), and the answer is
    /// applied at once (RAIL-184): this rail's settings, the rails beside it
    /// and their arrows, saved once, then their brains started. Its answer
    /// carries the step for ⌘Z (RAIL-186). A rail has one draft at a time,
    /// and its tickets wait while it runs (RAIL-177); the board is stepped
    /// once it's done, whether it was applied or failed. Each failure leaves
    /// the board as it was (RAIL-185).
    pub async fn draft_rail(&self, project_id: &str, rail_id: &str, sentence: &str) -> CommandResult<RailSetUp> {
        const CHANNEL: &str = "rails:draft-rail";
        if let Some(route) = self.setup_server(CHANNEL, project_id)? {
            let (project_id, rail_id, sentence) = (project_id.to_owned(), rail_id.to_owned(), sentence.to_owned());
            return route
                .call(Request::RailsDraftRail {
                    project_id,
                    rail_id,
                    sentence,
                })
                .await;
        }
        if nodus_domain::js::trim(sentence).is_empty() {
            return Err(CommandError::new(
                CHANNEL,
                nodus_actions::RailDraftError::NoSentence.message(),
            ));
        }
        let drafted = self
            .nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let board = &inner.board;
                let _drafting = inner
                    .drafting_rail(rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, BEING_SET_UP))?;
                let asked = board
                    .setup_context(project_id, rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, RAIL_GONE))?;
                let repo = inner
                    .store
                    .read(|state| state.project(project_id).map(|p| PathBuf::from(&p.repo_path)))
                    .on(CHANNEL)?;
                let env = self.nodus.env().await;
                let ask = nodus_actions::RailAsk {
                    name: &asked.rail.name,
                    rails: &asked.rails,
                    from: &asked.from,
                    to: &asked.to,
                };
                let mut draft = nodus_actions::draft_rail(&*inner.runner, &env, &repo, &ask, sentence)
                    .await
                    .map_err(|err| CommandError::new(CHANNEL, err.message()))?;
                // 28 CHECK-134: a server that doesn't say `checks` leaves
                // them out, so its tickets are done as before.
                if inner.hosted().is_some() && !checks::server_runs_checks() {
                    for rail in std::iter::once(&mut draft.rail).chain(&mut draft.more) {
                        rail.checks = None;
                    }
                }
                // RAIL-184: applied with no step under way, and no ticket
                // starts while its brains do.
                let _step = inner.rails.step.lock().await;
                let mut setup = board
                    .apply_rail_draft(project_id, rail_id, &asked.rail, &draft)
                    .on(CHANNEL)?;
                let made: Vec<String> = setup.made.iter().map(|r| r.id.clone()).collect();
                self.made(project_id, &made.iter().map(String::as_str).collect::<Vec<_>>(), &[]);
                for id in std::iter::once(rail_id).chain(made.iter().map(String::as_str)) {
                    if board.wants_brain(project_id, id)
                        && let Err(err) = self.nodus.start_brain(project_id, id).await
                    {
                        let name = board.rail(project_id, id).map(|r| r.name).unwrap_or_default();
                        setup
                            .failed
                            .push(format!("Couldn’t start the brain of “{name}”: {err}"));
                    }
                }
                // The step and the answer hold the rails as they are now,
                // with their brains and who made them.
                for (_, after) in &mut setup.change.rails {
                    if let Some(rail) = after.as_mut()
                        && let Some(now) = board.rail(project_id, &rail.id)
                    {
                        *rail = now;
                    }
                }
                setup.rail = board.rail(project_id, rail_id).unwrap_or(setup.rail);
                setup.made = setup
                    .made
                    .into_iter()
                    .map(|r| board.rail(project_id, &r.id).unwrap_or(r))
                    .collect();
                Ok(setup)
            })
            .await;
        // RAIL-184, TICKET-065: tickets that waited for the draft go on.
        self.changed(project_id);
        drafted
    }

    /// `rails:restore` (RAIL-186): a rail a step took away (⇧⌘Z of a draft,
    /// or of making a rail), back as the step kept it, its brain started
    /// again when it had one (RAIL-120). An id on the board is refused, as
    /// is a 51st rail.
    pub async fn restore(&self, project_id: &str, rail: &BoardRail) -> CommandResult<BoardRail> {
        const CHANNEL: &str = "rails:restore";
        if let Some(route) = self.setup_server(CHANNEL, project_id)? {
            let (project_id, rail) = (project_id.to_owned(), as_value(rail));
            return route.call(Request::RailsRestore { project_id, rail }).await;
        }
        let board = &self.nodus.inner.board;
        let back = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                let back = board.restore_rail(project_id, rail).on(CHANNEL)?;
                if board.wants_brain(project_id, &back.id)
                    && let Err(err) = self.nodus.start_brain(project_id, &back.id).await
                {
                    return Err(CommandError::new(CHANNEL, format!("Couldn’t start its brain: {err}")));
                }
                Ok(board.rail(project_id, &back.id).unwrap_or(back))
            })
            .await?;
        self.changed(project_id);
        Ok(back)
    }

    /// `rails:draft-checks` (28 CHECK-084): `Add checks`. Claude chooses
    /// the rail's checks in a quick headless `claude -p` in the project's
    /// folder that may only read it, told the rail's line and its arrows,
    /// and they're applied at once as one step (CHECK-087): merged with
    /// what the user changed meanwhile, saved once, the rails stepped. A
    /// rail has one such run at a time. An answer with no check and no CI
    /// fails, as each failure does, leaving the rail as it was.
    pub async fn draft_checks(&self, project_id: &str, rail_id: &str) -> CommandResult<RailChecksSet> {
        const CHANNEL: &str = "rails:draft-checks";
        if let Some(route) = self.checks_server(CHANNEL, project_id)? {
            let (project_id, rail_id) = (project_id.to_owned(), rail_id.to_owned());
            return route.call(Request::RailsDraftChecks { project_id, rail_id }).await;
        }
        let set = self
            .nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let _changing = inner
                    .changing_checks(rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, BEING_CHANGED))?;
                let asked = inner
                    .board
                    .checks_context(project_id, rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, RAIL_GONE))?;
                let repo = self.repo(CHANNEL, project_id)?;
                let env = self.nodus.env().await;
                let ask = nodus_actions::ChecksAsk {
                    name: &asked.rail.name,
                    line: &asked.line,
                    from: &asked.from,
                    to: &asked.to,
                };
                let checks = nodus_actions::choose_checks(&*inner.runner, &env, &repo, &ask)
                    .await
                    .map_err(|err| CommandError::new(CHANNEL, err.message(nodus_actions::ChecksRun::Choose)))?;
                if !checks.any() {
                    return Err(CommandError::new(CHANNEL, none_found(&asked.rail.name)));
                }
                let _step = inner.rails.step.lock().await;
                inner
                    .board
                    .set_rail_checks(project_id, rail_id, asked.rail.checks.as_ref(), &checks, None)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(set)
    }

    /// `rails:change-checks` (CHECK-085, CHECK-086): `Add a check…` (`add`)
    /// or `Change them…`, from the user's words (at most 300 units). Claude
    /// makes the words one check, a command or an agent check, careful or
    /// CI's only, put at the end of the list with the Before line it needs;
    /// or writes the whole list as the words change it, none at all
    /// removing them. Applied as `rails:draft-checks`'s are (CHECK-087).
    pub async fn change_checks(
        &self,
        project_id: &str,
        rail_id: &str,
        words: &str,
        add: bool,
    ) -> CommandResult<RailChecksSet> {
        const CHANNEL: &str = "rails:change-checks";
        if let Some(route) = self.checks_server(CHANNEL, project_id)? {
            let (project_id, rail_id, words) = (project_id.to_owned(), rail_id.to_owned(), words.to_owned());
            return route
                .call(Request::RailsChangeChecks {
                    project_id,
                    rail_id,
                    words,
                    add,
                })
                .await;
        }
        let words = nodus_domain::js::slice_utf16(nodus_domain::js::trim(words), 0, nodus_actions::WORDS_MAX);
        if words.is_empty() {
            return Err(CommandError::new(CHANNEL, SAY_WHAT));
        }
        let set = self
            .nodus
            .on_core(async {
                let inner = &self.nodus.inner;
                let _changing = inner
                    .changing_checks(rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, BEING_CHANGED))?;
                let asked = inner
                    .board
                    .rail(project_id, rail_id)
                    .ok_or_else(|| CommandError::new(CHANNEL, RAIL_GONE))?;
                let repo = self.repo(CHANNEL, project_id)?;
                let env = self.nodus.env().await;
                let (name, was) = (asked.name.as_str(), asked.checks.as_ref());
                let failed = |err: nodus_actions::ChecksError| {
                    CommandError::new(CHANNEL, err.message(nodus_actions::ChecksRun::Change))
                };
                let checks = if add {
                    let added = nodus_actions::add_check(&*inner.runner, &env, &repo, name, &words, was)
                        .await
                        .map_err(failed)?;
                    let mut checks = was.cloned().unwrap_or_default();
                    let same = |c: &nodus_domain::RailCheck| c.kind == added.check.kind && c.text == added.check.text;
                    if checks.list.iter().any(same) {
                        return Err(CommandError::new(CHANNEL, HAS_IT));
                    }
                    checks.list.push(added.check);
                    // An empty Before line keeps the rail's.
                    if added.before.is_some() {
                        checks.before = added.before;
                    }
                    checks
                } else {
                    nodus_actions::change_checks(&*inner.runner, &env, &repo, name, &words, was)
                        .await
                        .map_err(failed)?
                };
                let _step = inner.rails.step.lock().await;
                // CHECK-141: a command the user typed word for word is theirs.
                let typed = add.then_some(words.as_str());
                inner
                    .board
                    .set_rail_checks(project_id, rail_id, was, &checks, typed)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(set)
    }

    /// `rails:change-ticket` (TICKET-023, TICKET-024): its title, brief,
    /// checks, needs or links. A working ticket's changes reach its next try.
    pub async fn change_ticket(
        &self,
        project_id: &str,
        ticket_id: &str,
        patch: &TicketPatch,
    ) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:change-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id, patch) = (project_id.to_owned(), ticket_id.to_owned(), as_value(patch));
            return route
                .call(Request::RailsChangeTicket {
                    project_id,
                    ticket_id,
                    patch,
                })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let ticket = self
            .nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .change_ticket(project_id, ticket_id, patch)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(ticket)
    }

    /// `rails:remove-ticket` (TICKET-025): off the board at once, its
    /// sessions stopped and archived.
    pub async fn remove_ticket(&self, project_id: &str, ticket_id: &str) -> CommandResult<()> {
        const CHANNEL: &str = "rails:remove-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id) = (project_id.to_owned(), ticket_id.to_owned());
            return route.call(Request::RailsRemoveTicket { project_id, ticket_id }).await;
        }
        // SRV-229
        let _step = self.server_step().await;
        self.nodus
            .on_core(async { self.nodus.inner.board.remove_ticket(project_id, ticket_id).on(CHANNEL) })
            .await?;
        self.changed(project_id);
        Ok(())
    }

    /// `rails:note-to-ticket` (TICKET-014): free sticky notes dropped on a
    /// rail become tickets on it, in the order of their tops, then lefts;
    /// the notes go. A note with no words isn't among them, and stays.
    pub async fn note_to_ticket(
        &self,
        project_id: &str,
        rail_id: &str,
        note_ids: &[String],
    ) -> CommandResult<Vec<BoardTicket>> {
        const CHANNEL: &str = "rails:note-to-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id, note_ids) = (project_id.to_owned(), rail_id.to_owned(), note_ids.to_vec());
            return route
                .call(Request::RailsNoteToTicket {
                    project_id,
                    rail_id,
                    note_ids,
                })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let tickets = self
            .nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .notes_to_tickets(project_id, rail_id, note_ids)
                    .on(CHANNEL)
            })
            .await?;
        let ids: Vec<&str> = tickets.iter().map(|t| t.id.as_str()).collect();
        self.made(project_id, &[], &ids);
        self.changed(project_id);
        let board = &self.nodus.inner.board;
        Ok(tickets
            .into_iter()
            .map(|t| board.ticket(project_id, &t.id).unwrap_or(t))
            .collect())
    }

    /// `rails:take-session` (TICKET-015): a Claude card dropped on a rail
    /// becomes a ticket worked in it, its next step `step`, or its first
    /// queued message (taken out of the queue) when `step` is empty.
    pub async fn take_session(
        &self,
        project_id: &str,
        rail_id: &str,
        session_id: &str,
        step: Option<&str>,
    ) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:take-session";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, rail_id) = (project_id.to_owned(), rail_id.to_owned());
            let (session_id, step) = (session_id.to_owned(), step.map(str::to_owned));
            return route
                .call(Request::RailsTakeSession {
                    project_id,
                    rail_id,
                    session_id,
                    step,
                })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        let ticket = self
            .nodus
            .on_core(self.nodus.take_session(project_id, rail_id, session_id, step))
            .await
            .on(CHANNEL)?;
        self.made(project_id, &[], &[&ticket.id]);
        self.changed(project_id);
        Ok(self.nodus.inner.board.ticket(project_id, &ticket.id).unwrap_or(ticket))
    }

    /// `rails:retry` (RAIL-084): `Retry`, or `Retry with a note…`, on a
    /// ticket that needs the user.
    pub async fn retry(&self, project_id: &str, ticket_id: &str, note: Option<&str>) -> CommandResult<()> {
        const CHANNEL: &str = "rails:retry";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id, note) = (project_id.to_owned(), ticket_id.to_owned(), note.map(str::to_owned));
            return route
                .call(Request::RailsRetry {
                    project_id,
                    ticket_id,
                    note,
                })
                .await;
        }
        self.nodus
            .on_core(self.nodus.retry_ticket(project_id, ticket_id, note))
            .await
            .on(CHANNEL)?;
        self.changed(project_id);
        Ok(())
    }

    /// `rails:mark-done` (RAIL-084): done with what it has, a working one's
    /// session stopped first; then its rail's arrows act.
    pub async fn mark_done(&self, project_id: &str, ticket_id: &str) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:mark-done";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id) = (project_id.to_owned(), ticket_id.to_owned());
            return route.call(Request::RailsMarkDone { project_id, ticket_id }).await;
        }
        let ticket = self
            .nodus
            .on_core(self.nodus.mark_ticket_done(project_id, ticket_id))
            .await
            .on(CHANNEL)?;
        self.changed(project_id);
        Ok(ticket)
    }

    /// `rails:check-again` (28 CHECK-025): a ticket that needs the user
    /// after its rail's checks has them run anew from the start, no try
    /// spent. It waits for the step under way. A server's board refuses
    /// it, without asking the server, until servers run checks (CHECK-134).
    pub async fn check_again(&self, project_id: &str, ticket_id: &str) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:check-again";
        if self.nodus.route_project(project_id).is_some() {
            return Err(CommandError::new(CHANNEL, checks::NOT_ON_THIS_SERVER));
        }
        let ticket = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                let ticket = self.nodus.inner.board.check_again(project_id, ticket_id).on(CHANNEL)?;
                // CHECK-142: not while the rail's checks wait for the user.
                if let Some(run) = ticket.check_run.as_ref().filter(|r| !r.waits_for_you) {
                    self.nodus.begin_checks(project_id, ticket_id, run.at);
                }
                Ok::<_, CommandError>(ticket)
            })
            .await?;
        self.changed(project_id);
        Ok(ticket)
    }

    /// `rails:move-ticket` (TICKET-027): a ticket dragged onto another rail,
    /// moved there as an arrow moves it; a working one is refused
    /// (TICKET-028). It waits for the step under way, so a ticket isn't
    /// started on the rail it's leaving; then the board is stepped, and the
    /// new rail starts it once it's ready.
    pub async fn move_ticket(&self, project_id: &str, ticket_id: &str, rail_id: &str) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:move-ticket";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id, rail_id) = (project_id.to_owned(), ticket_id.to_owned(), rail_id.to_owned());
            return route
                .call(Request::RailsMoveTicket {
                    project_id,
                    ticket_id,
                    rail_id,
                })
                .await;
        }
        let ticket = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                self.nodus
                    .inner
                    .board
                    .move_ticket(project_id, ticket_id, rail_id)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(ticket)
    }

    /// `rails:ticket-to-board` (TICKET-030): a ticket dragged off its rail
    /// and let go over open board, loose there with its chip's top-left at
    /// `at`; or a loose one moved there. A working one is refused
    /// (TICKET-028). It waits for the step under way, so a ticket isn't
    /// started on the rail it's leaving.
    pub async fn ticket_to_board(&self, project_id: &str, ticket_id: &str, at: Point) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:ticket-to-board";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, ticket_id, at) = (project_id.to_owned(), ticket_id.to_owned(), spot(at));
            return route
                .call(Request::RailsTicketToBoard {
                    project_id,
                    ticket_id,
                    at,
                })
                .await;
        }
        let ticket = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                self.nodus
                    .inner
                    .board
                    .ticket_to_board(project_id, ticket_id, at)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(ticket)
    }

    /// `rails:ticket-to-view` (TICKET-060…TICKET-062): a ticket let go over
    /// a view that takes tickets, moved into it, waiting for the step under
    /// way as a move to a rail does. Its page hears it (`ticketdrop`,
    /// VIEW-175) with `at`, the chip's centre in board units, which the
    /// window maps onto the page; its brain hears it in its next report
    /// (VIEW-178). The view that holds it already changes nothing.
    pub async fn ticket_to_view(
        &self,
        project_id: &str,
        ticket_id: &str,
        view_id: &str,
        at: Option<Point>,
    ) -> CommandResult<BoardTicket> {
        const CHANNEL: &str = "rails:ticket-to-view";
        // SRV-233: tickets held in views aren't on server boards yet.
        if self.nodus.route_project(project_id).is_some() || self.nodus.inner.hosted().is_some() {
            return Err(CommandError::new(CHANNEL, NOT_ON_SERVERS));
        }
        let (ticket, moved) = self
            .nodus
            .on_core(async {
                let _step = self.nodus.inner.rails.step.lock().await;
                self.nodus
                    .inner
                    .board
                    .ticket_to_view(project_id, ticket_id, view_id)
                    .on(CHANNEL)
            })
            .await?;
        if moved {
            let page = self.nodus.inner.board.page_ticket(project_id, ticket_id, view_id);
            self.nodus.emit(Event::View {
                project_id: project_id.to_owned(),
                view_id: view_id.to_owned(),
                event: ViewEvent::TicketDrop,
                payload: json!({ "ticket": page, "at": at.map(|p| json!({ "x": p.x, "y": p.y })) }),
            });
            self.changed(project_id);
        }
        Ok(ticket)
    }

    /// `rails:set-transfer` (RAIL-102): whether an arrow from a rail to a
    /// rail moves its tickets or copies them. `move` is refused while its
    /// rail has other rails after it.
    pub async fn set_transfer(&self, project_id: &str, link_id: &str, transfer: Transfer) -> CommandResult<()> {
        const CHANNEL: &str = "rails:set-transfer";
        if let Some(route) = self.server(CHANNEL, project_id)? {
            let (project_id, link_id) = (project_id.to_owned(), link_id.to_owned());
            return route
                .call(Request::RailsSetTransfer {
                    project_id,
                    link_id,
                    transfer,
                })
                .await;
        }
        // SRV-229
        let _step = self.server_step().await;
        self.nodus
            .on_core(async {
                self.nodus
                    .inner
                    .board
                    .set_transfer(project_id, link_id, transfer)
                    .on(CHANNEL)
            })
            .await?;
        self.changed(project_id);
        Ok(())
    }
}
