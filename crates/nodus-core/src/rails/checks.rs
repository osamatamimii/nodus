//! Running a rail's checks (spec 28, parts A to C). A ticket whose session
//! reports it done on a rail whose checks run is `checking` (CHECK-010,
//! `engine.rs`); a run of its own then reads the commit it checks, runs the
//! rail's Before line and then each command in the ticket's worktree,
//! through the user's shell with their environment, one ticket at a time a
//! project, 20 minutes each (CHECK-012…CHECK-015), and saves each step as
//! it changes. On a rail that waits for CI, CI on the ticket's pull
//! requests is read meanwhile (`ci.rs`). Once the commands passed, the
//! agent checks are judged one after another (`agents.rs`) while CI is
//! waited for. Then it ends, under the rails' step: done and sent along the
//! rail's arrows, a failed try, or the user's when a check couldn't run or
//! CI took too long (CHECK-020…CHECK-023, CHECK-046). Each step of the
//! rails stops the runs of tickets that aren't checking on them any more
//! (`Mark done`, deleted) and starts again those that have none
//! (CHECK-026).
//!
//! When a command failed or couldn't run, Claude first reads their output
//! and the repository and may fix the rail's Before line; the commands
//! that wanted it then run again, no try spent (CHECK-088).

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nodus_board::rails::checks::{self, Fixed, Restart, RunEnded};
use nodus_domain::{CheckRun, CheckState, CheckStep, CheckStepKind, CiState, CiWait, Event, RailChecks, label};
use nodus_platform::Env;
use nodus_platform::process::{Exit, Output};
use nodus_platform::runner::{RunRequest, Runner};
use tokio::task::AbortHandle;

use super::ci::CiWatch;
use super::worktrees::GitIn;
use crate::Nodus;
use crate::nodus::{Inner, lock};

/// CHECK-013: each command, and the Before line, has this long.
pub(crate) const LIMIT: Duration = Duration::from_secs(20 * 60);
/// CHECK-015: how often a running step's time is saved.
const TICK: Duration = Duration::from_secs(5);
/// CHECK-134: a server board's checks, until servers run them.
pub(crate) const NOT_ON_THIS_SERVER: &str =
    "This server can’t run checks yet. Update the server in Settings → Servers.";

/// CHECK-134: whether this version's server says `checks` in its hello,
/// so its own drafts give rails checks.
pub(crate) fn server_runs_checks() -> bool {
    nodus_remote::wire::FEATURES.contains(&nodus_remote::wire::CHECKS)
}

/// A ticket's run under way, by the ticket's id.
pub(super) struct Running {
    project_id: String,
    /// When the run began: the ticket's `checkRun.at`.
    at: f64,
    abort: AbortHandle,
}

/// What the core keeps in memory for checks.
#[derive(Default)]
pub(super) struct Checks {
    /// The runs under way.
    running: std::sync::Mutex<HashMap<String, Running>>,
    /// CHECK-014: each project's turn at running commands, fair, so tickets
    /// take it in the order they became `checking`.
    turns: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// CHECK-088: each rail's turn at fixing its setup, so a second fix
    /// reads the Before line the first one wrote.
    fixes: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Checks {
    fn turn(&self, project_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.turns).entry(project_id.to_owned()).or_default())
    }

    fn fix_turn(&self, rail_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(lock(&self.fixes).entry(rail_id.to_owned()).or_default())
    }

    /// The app is quitting: every run stops, to start again next time
    /// (CHECK-026).
    pub(super) fn stop_all(&self) {
        for (_, run) in lock(&self.running).drain() {
            run.abort.abort();
        }
    }
}

/// A run's entry, taken out as the run ends, unless a newer run took its
/// place.
struct Leaving {
    core: Arc<Inner>,
    ticket_id: String,
    at: f64,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        let mut running = lock(&self.core.rails.checks.running);
        if running.get(&self.ticket_id).is_some_and(|r| r.at == self.at) {
            running.remove(&self.ticket_id);
        }
    }
}

/// How a line went.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ran {
    /// Its exit code; for one a signal stopped, 128 and the signal's
    /// number, as a shell says it. None when it never started or was
    /// stopped at its limit.
    pub(crate) exit: Option<i32>,
    pub(crate) timed_out: bool,
    /// What it printed, standard output and error together.
    pub(crate) output: String,
    /// Why it couldn't start.
    pub(crate) failed_to_start: Option<String>,
    pub(crate) ms: f64,
}

impl Ran {
    fn from_output(out: &Output, ms: f64) -> Self {
        let exit = match out.exit {
            _ if out.timed_out => None,
            Exit::Code(code) => Some(code),
            Exit::Signal(signal) => Some(128 + signal.number()),
        };
        // Unix merges the two as they came (`run_request`); elsewhere the
        // errors follow the output.
        let mut output = out.stdout_text();
        output.push_str(&out.stderr_text());
        Self {
            exit,
            timed_out: out.timed_out,
            output,
            failed_to_start: None,
            ms,
        }
    }
}

/// CHECK-015, CHECK-020: a step after its line ran. The Before line and a
/// command pass on 0. A command that exited 126 or 127, or never started,
/// couldn't run; any other code, or the 20-minute limit, failed. A step
/// that didn't pass keeps its exit code and last lines.
pub(crate) fn step_after(mut step: CheckStep, ran: &Ran) -> CheckStep {
    step.ms = Some(ran.ms);
    step.exit = ran.exit;
    step.state = match (ran.exit, &ran.failed_to_start) {
        (_, Some(_)) => CheckState::CouldntRun,
        (Some(0), _) if !ran.timed_out => CheckState::Passed,
        (Some(126 | 127), _) if step.kind == CheckStepKind::Command => CheckState::CouldntRun,
        _ => CheckState::Failed,
    };
    step.tail = (step.state != CheckState::Passed).then(|| match &ran.failed_to_start {
        Some(why) => why.clone(),
        None => checks::tail(&ran.output),
    });
    step
}

/// CHECK-013: a line as the checks run it: through the user's shell
/// (`$SHELL -c`, PowerShell on Windows), in `dir`, with the user's
/// environment and `NODUS_CHECK=1` and `NODUS_TICKET`, nothing on standard
/// input, stopped with all it started after `limit`. On a Mac or Linux a
/// `sh` in front puts its errors into its output as they come, then
/// becomes the user's shell.
pub(crate) fn run_request(env: &Env, dir: &Path, line: &str, ticket: &str, limit: Duration) -> RunRequest {
    let mut vars = env.spawn_env();
    vars.insert("NODUS_CHECK".into(), "1".into());
    vars.insert("NODUS_TICKET".into(), ticket.to_owned());
    let shell = env.shell_command(line);
    let request = if cfg!(windows) {
        RunRequest::new(shell.file).args(shell.args)
    } else {
        RunRequest::new("/bin/sh")
            .args(["-c", "exec 2>&1; exec \"$0\" \"$@\""])
            .arg(shell.file.to_string_lossy().into_owned())
            .args(shell.args)
    };
    request.cwd(dir).env(vars).timeout(limit)
}

/// Runs a line and says how it went.
pub(crate) async fn run_line(runner: &dyn Runner, request: RunRequest) -> Ran {
    let started = Instant::now();
    let ms = |started: Instant| started.elapsed().as_millis() as f64;
    match runner.run(request).await {
        Ok(out) => Ran::from_output(&out, ms(started)),
        Err(err) => Ran {
            exit: None,
            timed_out: false,
            output: String::new(),
            failed_to_start: Some(err.to_string()),
            ms: ms(started),
        },
    }
}

impl Nodus {
    /// CHECK-010: a ticket's run of its rail's checks, begun at `at`, runs
    /// apart from the step that began it.
    pub(super) fn begin_checks(&self, project_id: &str, ticket_id: &str, at: f64) {
        let core = Arc::clone(&self.inner);
        let (project, ticket) = (project_id.to_owned(), ticket_id.to_owned());
        let mut running = lock(&self.inner.rails.checks.running);
        if let Some(old) = running.remove(ticket_id) {
            old.abort.abort();
        }
        let task = self.inner.runtime.spawn(async move {
            let _leaving = Leaving {
                core: Arc::clone(&core),
                ticket_id: ticket.clone(),
                at,
            };
            let nodus = Nodus { inner: core };
            nodus.run_checks(&project, &ticket, at).await;
        });
        running.insert(
            ticket_id.to_owned(),
            Running {
                project_id: project_id.to_owned(),
                at,
                abort: task.abort_handle(),
            },
        );
    }

    /// CHECK-011, CHECK-026, at each step of a board's rails: runs whose
    /// ticket isn't checking on them any more (done, deleted, its run
    /// begun anew) stop, with what they started; a checking ticket with no
    /// run under way has its checks run again from the start, no try spent,
    /// or is done when its rail checks nothing now.
    pub(super) async fn follow_checks(&self, project_id: &str) {
        let checking = self.inner.board.checking_tickets(project_id);
        let orphans: Vec<String> = {
            let mut running = lock(&self.inner.rails.checks.running);
            running.retain(|ticket_id, run| {
                if run.project_id != project_id {
                    return true;
                }
                let keep = checking.iter().any(|(id, at)| id == ticket_id && *at == Some(run.at));
                if !keep {
                    run.abort.abort();
                }
                keep
            });
            checking
                .into_iter()
                .filter(|(id, _)| !running.contains_key(id))
                .map(|(id, _)| id)
                .collect()
        };
        for ticket_id in orphans {
            match self.inner.board.restart_checks(project_id, &ticket_id) {
                Some(Restart::Run(at)) => self.begin_checks(project_id, &ticket_id, at),
                Some(Restart::Done) => self.act_on_outputs(project_id, &ticket_id).await,
                // CHECK-142: it waits for the user to allow its rail's checks.
                Some(Restart::Waits) | None => {}
            }
        }
    }

    /// CHECK-013: where a ticket's checks run: its worktree, else where its
    /// session worked (a rail's one session's folder), else the project's.
    pub(super) fn check_dir(&self, project_id: &str, ticket_id: &str) -> Option<PathBuf> {
        self.inner.store.read(|state| {
            let project = state.project(project_id).ok()?;
            let board = state.board(project_id)?;
            let ticket = board.tickets.get(ticket_id)?;
            let path = match &ticket.worktree {
                Some(worktree) => worktree.path.clone(),
                None => ticket
                    .latest_session()
                    .and_then(|s| board.nodes.get(s))
                    .and_then(nodus_domain::BoardNode::worktree)
                    .map_or_else(|| project.repo_path.clone(), |w| w.path),
            };
            Some(PathBuf::from(path))
        })
    }

    /// CHECK-012: the commit a folder's checkout is at; None outside a git
    /// repository.
    pub(super) async fn head_commit(&self, dir: &Path) -> Option<String> {
        let env = self.env().await;
        GitIn::new(self.inner.runner.as_ref(), env.spawn_env()).head(dir).await
    }

    /// CHECK-012…CHECK-023: a ticket's run, begun at `at`: the commit it
    /// checks, then, in the project's turn, its Before line and each
    /// command, while CI is read (CHECK-042); once they passed, the wait for
    /// CI (part B); then its end. It stops as soon as the ticket isn't on
    /// this run any more. CHECK-142: a run that waits for the user to allow
    /// its rail's checks runs nothing.
    async fn run_checks(&self, project_id: &str, ticket_id: &str, at: f64) {
        let board = &self.inner.board;
        let waits = board
            .ticket(project_id, ticket_id)
            .and_then(|t| t.check_run)
            .is_none_or(|r| r.at != at || r.waits_for_you);
        if waits {
            return;
        }
        let Some(dir) = self.check_dir(project_id, ticket_id) else {
            return;
        };
        let commit = self.head_commit(&dir).await;
        let Some(run) = board.check_commit(project_id, ticket_id, at, commit.as_deref()) else {
            return;
        };
        // CHECK-016: CI that passed on this commit isn't waited for again.
        let mut ci = match run.ci.clone().filter(|c| c.state == CiState::Pending) {
            Some(wait) => Some(self.ci_watch(project_id, ticket_id, &dir, commit, wait).await),
            None => None,
        };
        let prs = || board.ticket_prs(project_id, ticket_id);
        let save = |wait: &CiWait| board.ci_wait(project_id, ticket_id, at, wait);
        let commands = run
            .steps
            .iter()
            .any(|s| s.kind == CheckStepKind::Command && s.state == CheckState::Pending);
        if commands {
            let ran = match ci.as_mut() {
                Some(ci) => {
                    let (done, finished) = tokio::sync::oneshot::channel::<()>();
                    let commands = async {
                        let ran = self.commands_and_setup(project_id, ticket_id, at, &run, &dir).await;
                        let _ = done.send(());
                        ran
                    };
                    let finished = async {
                        let _ = finished.await;
                    };
                    let (ran, followed) = tokio::join!(commands, ci.follow(prs, save, finished));
                    ran.filter(|()| followed)
                }
                None => self.commands_and_setup(project_id, ticket_id, at, &run, &dir).await,
            };
            if ran.is_none() {
                return;
            }
        }
        let Some(run) = board
            .ticket(project_id, ticket_id)
            .and_then(|t| t.check_run)
            .filter(|r| r.at == at)
        else {
            return;
        };
        // CHECK-012, CHECK-060: once the commands passed, the agent checks
        // run while CI is waited for. CHECK-022: after a command failed,
        // neither.
        if checks::commands_passed(&run) {
            let agents = self.run_agents(project_id, ticket_id, at, &run, &dir);
            let went_on = match ci.as_mut() {
                Some(ci) => {
                    self.agents_and_ci(project_id, ticket_id, at, agents, ci, prs, save)
                        .await
                }
                None => agents.await.is_some(),
            };
            if !went_on {
                return;
            }
        } else if let Some(ci) = ci.as_mut() {
            ci.give_up().await;
            if !save(&ci.wait) {
                return;
            }
        }
        let _step = self.inner.rails.step.lock().await;
        if self.inner.rails_closed() {
            return;
        }
        match board.end_check_run(project_id, ticket_id, at) {
            Some(RunEnded::Passed) => self.act_on_outputs(project_id, ticket_id).await,
            Some(RunEnded::Failed(failure)) => {
                if let Some(ticket) = board.ticket(project_id, ticket_id) {
                    self.try_failed(project_id, &ticket, &failure).await;
                }
            }
            Some(RunEnded::NeedsYou(reason)) => board.ticket_needs_you(project_id, ticket_id, &reason),
            None => {}
        }
        self.inner.poke_rails(project_id);
    }

    /// CHECK-022, CHECK-060: the agent checks, one after another, while CI
    /// is waited for, until both are over or one of them ends the run: an
    /// agent check that failed or couldn't run stops the wait (CI's failed
    /// jobs are kept, else it's skipped, as after a command), and CI over
    /// without passing stops the agent check under way, which is pending
    /// again. False once the ticket isn't on its run any more.
    #[allow(clippy::too_many_arguments)]
    async fn agents_and_ci(
        &self,
        project_id: &str,
        ticket_id: &str,
        at: f64,
        agents: impl Future<Output = Option<bool>>,
        ci: &mut CiWatch,
        prs: impl Fn() -> Vec<String>,
        save: impl Fn(&CiWait) -> bool,
    ) -> bool {
        enum First {
            AgentsEnded,
            CiOver,
        }
        let mut agents = Box::pin(agents);
        let first = {
            let waiting = ci.wait(&prs, &save);
            tokio::pin!(waiting);
            tokio::select! {
                passed = &mut agents => match passed {
                    None => return false,
                    Some(true) => return waiting.await,
                    Some(false) => First::AgentsEnded,
                },
                followed = &mut waiting => {
                    if !followed {
                        return false;
                    }
                    First::CiOver
                }
            }
        };
        match first {
            First::AgentsEnded => {
                ci.give_up().await;
                save(&ci.wait)
            }
            First::CiOver if matches!(ci.wait.state, CiState::Passed | CiState::Skipped) => agents.await.is_some(),
            First::CiOver => {
                drop(agents);
                self.agents_stopped(project_id, ticket_id, at)
            }
        }
    }

    /// CHECK-040…CHECK-048: a ticket's wait for CI, for its run on
    /// `commit` in `dir`: `gh` and `git` there, with the user's
    /// environment; its changes counted from its worktree's base, or the
    /// commit its first try on the rail started from.
    async fn ci_watch(
        &self,
        project_id: &str,
        ticket_id: &str,
        dir: &Path,
        commit: Option<String>,
        wait: CiWait,
    ) -> CiWatch {
        let env = self.env().await;
        let count_from = self
            .inner
            .board
            .ticket(project_id, ticket_id)
            .map(|t| match (t.worktree, t.start_commit) {
                (Some(w), _) => vec![format!("origin/{}", w.base), w.base],
                (None, Some(start)) => vec![start],
                (None, None) => Vec::new(),
            })
            .unwrap_or_default();
        CiWatch::new(
            Arc::clone(&self.inner.runner),
            env.spawn_env(),
            dir.to_owned(),
            commit,
            count_from,
            wait,
        )
    }

    /// CHECK-012…CHECK-014, CHECK-088: the run's commands, then the fix of
    /// its setup when one failed or couldn't run. None once the ticket
    /// isn't on this run any more.
    async fn commands_and_setup(
        &self,
        project_id: &str,
        ticket_id: &str,
        at: f64,
        run: &CheckRun,
        dir: &Path,
    ) -> Option<()> {
        self.run_commands(project_id, ticket_id, at, run, dir).await?;
        self.fix_setup(project_id, ticket_id, at, dir).await
    }

    /// CHECK-088: once a run's commands are done and one failed or
    /// couldn't run, Claude reads their output and the repository in the
    /// worktree, one fix at a time a rail. A new Before line it writes is
    /// the rail's at once, one step that glows (`ev:rail-setup-fixed`);
    /// then that line runs, and the commands it was for and those that
    /// couldn't run run again, no try spent. One it was for that still
    /// doesn't pass couldn't run. Claude's run failing changes nothing. At
    /// most once a run. None once the ticket isn't on this run any more, or
    /// once it waits for the user to allow the line Claude wrote
    /// (CHECK-144): it runs anew once they do.
    async fn fix_setup(&self, project_id: &str, ticket_id: &str, at: f64, dir: &Path) -> Option<()> {
        let board = &self.inner.board;
        let run = board
            .ticket(project_id, ticket_id)?
            .check_run
            .filter(|r| r.at == at && r.end.is_none())?;
        if checks::fix_steps(&run).is_empty() {
            return Some(());
        }
        board.check_fixing(project_id, ticket_id, at).then_some(())?;
        let fixed = {
            let turn = self.inner.rails.checks.fix_turn(&run.rail);
            let _turn = turn.lock().await;
            self.ask_for_setup(project_id, &run, dir).await
        };
        let again = board.setup_fixed(project_id, ticket_id, at, &fixed)?;
        if again.waits_for_you {
            return None;
        }
        let Fixed::Again { steps, .. } = fixed else {
            return Some(());
        };
        self.run_commands(project_id, ticket_id, at, &again, dir).await?;
        let run = board
            .ticket(project_id, ticket_id)?
            .check_run
            .filter(|r| r.at == at && r.end.is_none())?;
        for step in run
            .steps
            .iter()
            .filter(|s| steps.contains(&s.id) && s.state == CheckState::Failed)
        {
            let step = CheckStep {
                state: CheckState::CouldntRun,
                ..step.clone()
            };
            board.check_step(project_id, ticket_id, at, &step).then_some(())?;
        }
        Some(())
    }

    /// CHECK-088: Claude's fix of a run's setup, its Before line applied to
    /// the rail: how the run goes on. With no command named for want of
    /// setup (and a Before line that didn't fail), or no answer, nothing
    /// changes; with no new Before line, those named couldn't run.
    async fn ask_for_setup(&self, project_id: &str, run: &CheckRun, dir: &Path) -> Fixed {
        let board = &self.inner.board;
        let Some(rail) = board.rail(project_id, &run.rail) else {
            return Fixed::Nothing;
        };
        let was = rail.checks.clone();
        let before = was.as_ref().and_then(|c| c.before.clone());
        let env = self.env().await;
        let steps = checks::fix_steps(run);
        let asked = nodus_actions::fix_setup(
            self.inner.runner.as_ref(),
            &env,
            dir,
            &rail.name,
            before.as_deref(),
            &steps,
        );
        let Ok(fix) = asked.await else {
            return Fixed::Nothing;
        };
        let named = checks::named_steps(run, &fix.setup);
        if named.is_empty() && !checks::setup_failed(run) {
            return Fixed::Nothing;
        }
        if fix.before != before {
            let claude = RailChecks {
                before: fix.before.clone(),
                ..was.clone().unwrap_or_default()
            };
            if let Ok(set) = board.set_rail_checks(project_id, &run.rail, was.as_ref(), &claude, None)
                && !set.change.is_empty()
            {
                self.emit(Event::RailSetupFixed {
                    project_id: project_id.to_owned(),
                    rail_id: run.rail.clone(),
                    change: serde_json::to_value(&set.change).unwrap_or_default(),
                });
            }
        }
        // The rail's line now: Claude's, or the user's from meanwhile.
        let now = board
            .rail(project_id, &run.rail)
            .and_then(|r| r.checks)
            .and_then(|c| c.before);
        if now.as_deref() == run.before.as_ref().map(|b| b.text.as_str()) {
            return Fixed::CouldntRun(named);
        }
        Fixed::Again {
            before: now.map(|line| checks::fixed_before(&line, &fix.why)),
            steps: named,
        }
    }

    /// CHECK-012…CHECK-014: in the project's turn, the Before line, then
    /// every command in the rail's order, even after one fails. A Before
    /// line that fails means no command runs: each couldn't run. None once
    /// the ticket isn't on this run any more.
    async fn run_commands(&self, project_id: &str, ticket_id: &str, at: f64, run: &CheckRun, dir: &Path) -> Option<()> {
        let board = &self.inner.board;
        let turn = self.inner.rails.checks.turn(project_id);
        let _turn = turn.lock().await;
        let ticket = label(board.ticket(project_id, ticket_id)?.number);
        let env = self.env().await;
        let mut set_up = true;
        if let Some(before) = run.before.clone().filter(|b| b.state == CheckState::Pending) {
            let done = self
                .run_step(project_id, ticket_id, at, before, dir, &env, &ticket)
                .await?;
            set_up = done.state == CheckState::Passed;
        }
        let pending = run
            .steps
            .iter()
            .filter(|s| s.kind == CheckStepKind::Command && s.state == CheckState::Pending);
        for step in pending {
            if set_up {
                self.run_step(project_id, ticket_id, at, step.clone(), dir, &env, &ticket)
                    .await?;
            } else {
                let step = CheckStep {
                    state: CheckState::CouldntRun,
                    ..step.clone()
                };
                board.check_step(project_id, ticket_id, at, &step).then_some(())?;
            }
        }
        Some(())
    }

    /// CHECK-015: a step's line run, saved as running, its time saved
    /// every few seconds meanwhile, and then as it went. None, its process
    /// stopped, once the ticket isn't on this run any more.
    #[allow(clippy::too_many_arguments)]
    async fn run_step(
        &self,
        project_id: &str,
        ticket_id: &str,
        at: f64,
        step: CheckStep,
        dir: &Path,
        env: &Env,
        ticket: &str,
    ) -> Option<CheckStep> {
        let request = run_request(env, dir, &step.text, ticket, LIMIT);
        let line = run_line(self.inner.runner.as_ref(), request);
        let (ran, _) = self.timed(project_id, ticket_id, at, &step, line).await?;
        let done = step_after(step, &ran);
        self.inner
            .board
            .check_step(project_id, ticket_id, at, &done)
            .then_some(())?;
        Some(done)
    }

    /// CHECK-015: a step saved as running while `work` goes, its time saved
    /// every few seconds: what `work` gave, and how long it took (ms). None,
    /// `work` stopped, once the ticket isn't on this run any more.
    pub(super) async fn timed<T>(
        &self,
        project_id: &str,
        ticket_id: &str,
        at: f64,
        step: &CheckStep,
        work: impl Future<Output = T>,
    ) -> Option<(T, f64)> {
        let board = &self.inner.board;
        let mut running = CheckStep {
            state: CheckState::Running,
            ms: Some(0.0),
            ..step.clone()
        };
        board.check_step(project_id, ticket_id, at, &running).then_some(())?;
        let started = Instant::now();
        let ms = || started.elapsed().as_millis() as f64;
        tokio::pin!(work);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
        loop {
            tokio::select! {
                out = &mut work => return Some((out, ms())),
                _ = tick.tick() => {
                    running.ms = Some(ms());
                    board.check_step(project_id, ticket_id, at, &running).then_some(())?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str) -> CheckStep {
        CheckStep::pending("0000000a", CheckStepKind::Command, text, text)
    }

    fn ran(exit: Option<i32>, output: &str) -> Ran {
        Ran {
            exit,
            timed_out: false,
            output: output.into(),
            failed_to_start: None,
            ms: 1500.0,
        }
    }

    #[test]
    fn check_020_passed_failed_or_couldnt_run() {
        let passed = step_after(command("cargo test"), &ran(Some(0), "ok\n"));
        assert_eq!(
            (passed.state, passed.exit, passed.ms, passed.tail),
            (CheckState::Passed, Some(0), Some(1500.0), None)
        );
        let failed = step_after(command("cargo test"), &ran(Some(101), "boom\n"));
        assert_eq!(
            (failed.state, failed.exit, failed.tail.as_deref()),
            (CheckState::Failed, Some(101), Some("boom"))
        );
        for code in [126, 127] {
            let missing = step_after(command("nope"), &ran(Some(code), "sh: nope: not found\n"));
            assert_eq!(missing.state, CheckState::CouldntRun, "{code}");
            assert_eq!(missing.tail.as_deref(), Some("sh: nope: not found"));
        }
        // The Before line fails on any code; the run then couldn't run.
        let before = CheckStep::pending("before", CheckStepKind::Before, "Before", "npm ci");
        assert_eq!(step_after(before, &ran(Some(127), "")).state, CheckState::Failed);
        // At the limit: failed, with no exit code.
        let limit = Ran {
            timed_out: true,
            ..ran(None, "still going\n")
        };
        let stopped = step_after(command("sleep 9999"), &limit);
        assert_eq!((stopped.state, stopped.exit), (CheckState::Failed, None));
        // One that never started couldn't run, with why.
        let unstarted = Ran {
            failed_to_start: Some("spawn /bin/sh ENOENT".into()),
            ..ran(None, "")
        };
        let step = step_after(command("x"), &unstarted);
        assert_eq!(
            (step.state, step.tail.as_deref()),
            (CheckState::CouldntRun, Some("spawn /bin/sh ENOENT"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn check_013_runs_a_line_in_the_users_shell_with_its_errors_in_order() {
        use nodus_platform::runner::LocalRunner;

        let dir = tempfile::tempdir().unwrap();
        let env = Env::given(
            nodus_platform::env::EnvMap::from([
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("SHELL".to_owned(), "/bin/sh".to_owned()),
                ("WHO".to_owned(), "me".to_owned()),
            ]),
            None,
        );
        let line =
            "echo one; echo two >&2; echo \"$WHO $NODUS_CHECK $NODUS_TICKET\"; pwd; read x || echo no-input; exit 3";
        let request = run_request(&env, dir.path(), line, "T-41", LIMIT);
        let ran = run_line(&LocalRunner, request).await;
        let cwd = dir.path().canonicalize().unwrap();
        assert_eq!(ran.exit, Some(3));
        assert_eq!(
            ran.output,
            format!("one\ntwo\nme 1 T-41\n{}\nno-input\n", cwd.display())
        );
        // Not found: 127, so it couldn't run.
        let request = run_request(&env, dir.path(), "nodus-no-such-command --x", "T-41", LIMIT);
        let step = step_after(
            command("nodus-no-such-command --x"),
            &run_line(&LocalRunner, request).await,
        );
        assert_eq!((step.state, step.exit), (CheckState::CouldntRun, Some(127)));
        assert!(step.tail.unwrap().contains("nodus-no-such-command"));
        // At the limit it's stopped, with what it started.
        let request = run_request(
            &env,
            dir.path(),
            "echo started; sleep 30",
            "T-41",
            Duration::from_millis(300),
        );
        let ran = run_line(&LocalRunner, request).await;
        assert!(ran.timed_out && ran.ms < 10_000.0, "{ran:?}");
        let step = step_after(command("sleep"), &ran);
        assert_eq!(
            (step.state, step.exit, step.tail.as_deref()),
            (CheckState::Failed, None, Some("started"))
        );
    }
}
