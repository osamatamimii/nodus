//! `window.api.edge`: edge builds (spec 30, part E). For the person
//! building Nodus: main, built on this Mac a few minutes after each change
//! reaches it, offered as an update (`Restart · 3 changes`).
//!
//! It's offered only to a packaged Mac copy with a Nodus checkout among its
//! projects and a Developer ID Application identity of its own team in the
//! keychain (EDGE-001). While `settings.edgeBuilds.on`, the checkout's
//! repository is fetched every 2 minutes, or sooner when told main moved
//! (`landed`); whenever `origin/<default>` is ahead of this copy's
//! commit, it's built in a detached worktree at `<userData>/edge/checkout`
//! with `bundle.sh` under `nice`, and the app it makes is staged through
//! the updater's `stage_local` (EDGE-004…EDGE-008). One build runs at a
//! time. The pass after each build finds main moved meanwhile and builds
//! its newest commit, once. A build that fails keeps whatever was staged
//! before, and its commit isn't built again until main moves or the user
//! asks (EDGE-010). The updater leaves releases alone meanwhile (EDGE-003).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use nodus_domain::{EDGE_SUBJECTS, EdgeBuild, EdgeBuilds, EdgeState, EdgeStatus, Event, Project};
use nodus_platform::env::EnvMap;
use nodus_platform::process::Capture;
use nodus_platform::runner::{RunOutput, RunRequest, Runner};
use nodus_updater::Platform;
use tokio::sync::{Notify, OnceCell, watch};

use crate::Nodus;
use crate::nodus::{Inner, lock};

/// EDGE-004: how often main is fetched while edge builds are on.
pub const FETCH_EVERY: Duration = Duration::from_secs(2 * 60);
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// A build that runs this long has hung: a cold one takes about 20 minutes.
const BUILD_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// EDGE-010: how much of the log a failed build shows.
const LOG_LINES: usize = 20;
/// EDGE-006: `bundle.sh <arch>`, under `nice`, into the log.
const BUILD_SCRIPT: &str = r#"exec /usr/bin/nice -n 10 /bin/bash packaging/macos/bundle.sh "$1" >>"$2" 2>&1"#;
/// EDGE-011: the build files go only while edge builds are off.
pub const STILL_ON: &str = "Turn edge builds off first.";

/// A boxed future, so [`EdgeHost`] works behind `Arc<dyn …>`.
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// This copy of Nodus, as edge builds need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThisCopy {
    /// A packaged copy, on a Mac (EDGE-001).
    pub(crate) packaged_mac: bool,
    pub(crate) version: String,
    /// `NodusBuildCommit` from its bundle (EDGE-007).
    pub(crate) commit: Option<String>,
    /// The team that signed it.
    pub(crate) team: Option<String>,
    /// `bundle.sh`'s name for this machine's build: `arm64` or `x64`.
    pub(crate) arch: &'static str,
}

/// What edge builds need from the app around them ([`CoreEdgeHost`]; tests
/// stand in).
pub(crate) trait EdgeHost: Send + Sync + 'static {
    /// `settings.edgeBuilds`.
    fn settings(&self) -> EdgeBuilds;
    /// The projects on this app's own boards.
    fn projects(&self) -> Vec<Project>;
    /// The user's environment, for git and the build.
    fn env(&self) -> BoxFuture<'_, EnvMap>;
    /// Asked once.
    fn this_copy(&self) -> BoxFuture<'_, ThisCopy>;
    /// The updater's `stage_local` (EDGE-008).
    fn stage(&self, app: PathBuf, build: EdgeBuild) -> BoxFuture<'_, Result<(), String>>;
    /// Every change of status, for the window.
    fn emit(&self, status: EdgeStatus);
}

/// A Nodus checkout builds come from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Checkout {
    id: String,
    repo: PathBuf,
}

/// EDGE-001: what's offered, when anything is.
#[derive(Debug, Clone)]
struct Offer {
    copy: ThisCopy,
    /// The identity builds are signed with, by its SHA-1.
    identity: String,
    /// The one picked, or the only one (EDGE-002).
    checkout: Option<Checkout>,
}

#[derive(Debug, Default)]
struct Shared {
    status: EdgeStatus,
    /// Whether it was offered when last looked; None before.
    offered: Option<bool>,
    /// The commit staged now.
    staged: Option<String>,
    /// EDGE-010: the commit whose build failed last, not built again until
    /// main moves on from it or the user asks.
    failed: Option<String>,
    /// Build now: main is built even when it's staged, failed, or this copy's.
    forced: bool,
}

/// The edge builder.
pub(crate) struct Edge {
    host: Arc<dyn EdgeHost>,
    runner: Arc<dyn Runner>,
    /// `<userData>/edge`.
    dir: PathBuf,
    copy: OnceCell<ThisCopy>,
    shared: Mutex<Shared>,
    /// A pass is due: settings changed, a ticket landed, or Build now.
    wake: Arc<Notify>,
    /// `settings.edgeBuilds.on`, which a running build stops on.
    on: watch::Sender<bool>,
    /// A pass, or removing the build files: one at a time.
    work: tokio::sync::Mutex<()>,
}

impl Edge {
    pub(crate) fn new(host: Arc<dyn EdgeHost>, runner: Arc<dyn Runner>, user_data: &Path) -> Arc<Self> {
        let on = host.settings().on;
        Arc::new(Self {
            host,
            runner,
            dir: user_data.join("edge"),
            copy: OnceCell::new(),
            shared: Mutex::new(Shared::default()),
            wake: Arc::new(Notify::new()),
            on: watch::channel(on).0,
            work: tokio::sync::Mutex::new(()),
        })
    }

    /// EDGE-003: whether the updater leaves releases alone: edge builds are
    /// on, and weren't found not to be offered.
    pub(crate) fn holds_releases(&self) -> bool {
        self.host.settings().on && lock(&self.shared).offered != Some(false)
    }

    /// `edgeBuilds` changed: turned off, a build under way stops; on, a
    /// pass starts now.
    pub(crate) fn settings_changed(&self) {
        self.on.send_replace(self.host.settings().on);
        self.wake.notify_one();
    }

    /// EDGE-004: main of `project_id` just moved.
    pub(crate) fn landed(&self, project_id: &str) {
        let settings = self.host.settings();
        let ours = lock(&self.shared).status.project.as_deref() == Some(project_id);
        if settings.on && ours {
            self.wake.notify_one();
        }
    }

    /// EDGE-010, EDGE-011: Build now and Build again: main, now, whatever
    /// was built before.
    pub(crate) fn build_now(&self) {
        {
            let mut shared = lock(&self.shared);
            shared.forced = true;
            shared.failed = None;
        }
        self.wake.notify_one();
    }

    /// The status, looked at afresh: whether it's offered, and which
    /// projects are checkouts.
    pub(crate) async fn status(&self) -> EdgeStatus {
        let env = self.host.env().await;
        if let Some(offer) = self.look(&env).await
            && let Some(checkout) = &offer.checkout
        {
            let git = Git::new(&*self.runner, env);
            self.own_commit(&git, &checkout.repo, &offer.copy).await;
        }
        lock(&self.shared).status.clone()
    }

    /// EDGE-011: how much `<userData>/edge` holds, in bytes.
    pub(crate) async fn size(&self) -> u64 {
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || folder_size(&dir))
            .await
            .unwrap_or(0)
    }

    /// EDGE-011: Remove build files: the checkout (which its repository
    /// forgets), the target folder and the log. Only while off.
    pub(crate) async fn remove_build_files(&self) -> Result<(), String> {
        if self.host.settings().on {
            return Err(STILL_ON.into());
        }
        let _work = self.work.lock().await;
        let env = self.host.env().await;
        let git = Git::new(&*self.runner, env);
        let tree = self.dir.join("checkout");
        let common = if tree.join(".git").exists() {
            git.ok(&tree, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .await
                .ok()
        } else {
            None
        };
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || remove_all(&dir))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| err.to_string())?;
        if let Some(common) = common {
            let git_dir = format!("--git-dir={common}");
            let _ = git
                .run(Path::new("/"), &[git_dir.as_str(), "worktree", "prune"], GIT_TIMEOUT)
                .await;
        }
        Ok(())
    }

    /// The state line changed: kept, and sent when it's new.
    fn set_state(&self, state: EdgeState) {
        let status = {
            let mut shared = lock(&self.shared);
            if shared.status.state == state {
                return;
            }
            shared.status.state = state;
            shared.status.clone()
        };
        self.host.emit(status);
    }

    /// The status's other fields changed: kept, and sent when they're new.
    fn set_status(&self, change: impl FnOnce(&mut EdgeStatus)) {
        let status = {
            let mut shared = lock(&self.shared);
            let before = shared.status.clone();
            change(&mut shared.status);
            if shared.status == before {
                return;
            }
            shared.status.clone()
        };
        self.host.emit(status);
    }

    async fn this_copy(&self) -> ThisCopy {
        self.copy.get_or_init(|| self.host.this_copy()).await.clone()
    }

    /// EDGE-001, EDGE-002: whether it's offered, and from which checkout.
    async fn look(&self, env: &EnvMap) -> Option<Offer> {
        let copy = self.this_copy().await;
        let git = Git::new(&*self.runner, env.clone());
        let mut checkouts = Vec::new();
        let mut identity = None;
        if copy.packaged_mac
            && let Some(team) = &copy.team
        {
            for project in self.host.projects() {
                let repo = PathBuf::from(&project.repo_path);
                if project.server.is_none() && is_nodus(&repo) && on_github(&git, &repo).await {
                    checkouts.push(Checkout { id: project.id, repo });
                }
            }
            if !checkouts.is_empty() {
                let listing = git
                    .runner
                    .run(
                        RunRequest::new("/usr/bin/security")
                            .args(["find-identity", "-v", "-p", "codesigning"])
                            .env(git.env.clone())
                            .timeout(GIT_TIMEOUT),
                    )
                    .await;
                identity = listing.ok().and_then(|out| developer_id(&out.stdout_text(), team));
            }
        }
        let offered = identity.is_some();
        let settings = self.host.settings();
        let checkout = offered.then(|| pick(settings.project.as_deref(), &checkouts)).flatten();
        lock(&self.shared).offered = Some(offered);
        self.set_status(|status| {
            status.offered = offered;
            status.projects = if offered {
                checkouts.iter().map(|c| c.id.clone()).collect()
            } else {
                Vec::new()
            };
            status.project = checkout.as_ref().map(|c| c.id.clone());
        });
        Some(Offer {
            copy,
            identity: identity?,
            checkout,
        })
    }

    /// EDGE-007: this copy's commit: its bundle's, or the one its tag
    /// `v<version>` points at. EDGE-012: a commit other than its tag's is a
    /// copy built from main.
    async fn own_commit(&self, git: &Git<'_>, repo: &Path, copy: &ThisCopy) -> Option<String> {
        let tag = format!("v{}^{{commit}}", copy.version);
        let tagged = git.ok(repo, &["rev-parse", "--verify", "-q", &tag]).await.ok();
        let edge = copy.commit.clone().filter(|commit| Some(commit) != tagged.as_ref());
        self.set_status(|status| status.edge_commit = edge);
        copy.commit.clone().or(tagged)
    }

    /// One look at main, and a build when it's ahead (EDGE-004). True when
    /// a build ran, so the next pass comes at once: main may have moved
    /// meanwhile.
    async fn pass(&self) -> bool {
        let _work = self.work.lock().await;
        let on = self.host.settings().on;
        self.on.send_replace(on);
        if !on {
            lock(&self.shared).forced = false;
            self.set_state(EdgeState::Off);
            return false;
        }
        let env = self.host.env().await;
        let Some(offer) = self.look(&env).await else {
            self.set_state(EdgeState::Off);
            return false;
        };
        let Some(checkout) = offer.checkout.clone() else {
            self.set_state(EdgeState::ChooseProject);
            return false;
        };
        if matches!(
            lock(&self.shared).status.state,
            EdgeState::Off | EdgeState::ChooseProject
        ) {
            self.set_state(EdgeState::Checking);
        }
        let git = Git::new(&*self.runner, env.clone());
        let repo = &checkout.repo;
        if let Err(why) = git.fetch(repo).await {
            tracing::warn!("[edge] fetch failed {why}");
        }
        let default = git.default_branch(repo).await;
        let Ok(main) = git
            .ok(
                repo,
                &["rev-parse", "--verify", "-q", &format!("origin/{default}^{{commit}}")],
            )
            .await
        else {
            tracing::warn!("[edge] no origin/{default} in {}", repo.display());
            return false;
        };
        let own = self.own_commit(&git, repo, &offer.copy).await;
        let (staged, failed, forced) = {
            let mut shared = lock(&self.shared);
            let forced = std::mem::take(&mut shared.forced);
            (shared.staged.clone(), shared.failed.clone(), forced)
        };
        let count = match &own {
            Some(own) => git
                .ok(repo, &["rev-list", "--count", &format!("{own}..{main}")])
                .await
                .ok()
                .and_then(|count| count.parse::<u32>().ok()),
            // No commit to count from: main counts as ahead.
            None => None,
        };
        if !forced {
            if staged.as_deref() == Some(main.as_str()) || failed.as_deref() == Some(main.as_str()) {
                return false;
            }
            if own.as_deref() == Some(main.as_str()) || count == Some(0) {
                self.set_state(EdgeState::UpToDate { commit: main });
                return false;
            }
        }
        self.build(&git, &checkout, &offer, &main, own.as_deref(), count.unwrap_or(0), &env)
            .await;
        true
    }

    /// EDGE-005…EDGE-010: builds `commit` and stages it, or says it failed.
    #[allow(clippy::too_many_arguments)]
    async fn build(
        &self,
        git: &Git<'_>,
        checkout: &Checkout,
        offer: &Offer,
        commit: &str,
        own: Option<&str>,
        count: u32,
        env: &EnvMap,
    ) {
        self.set_state(EdgeState::Building {
            commit: commit.to_owned(),
            since: crate::projects::now_ms(),
        });
        let log = self.dir.join("build.log");
        let mut on = self.on.subscribe();
        let made = tokio::select! {
            made = self.make(git, checkout, offer, commit, env, &log) => made,
            _ = on.wait_for(|on| !on) => {
                append(&log, "▸ Stopped: edge builds were turned off");
                self.set_state(EdgeState::Off);
                return;
            }
        };
        let app = match made {
            Ok(app) => app,
            Err(why) => return self.failed(commit, &log, &why),
        };
        let subjects = match own {
            Some(own) => git
                .ok(
                    &checkout.repo,
                    &[
                        "log",
                        "--format=%s",
                        "-n",
                        &EDGE_SUBJECTS.to_string(),
                        &format!("{own}..{commit}"),
                    ],
                )
                .await
                .map(|text| text.lines().map(str::to_owned).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let build = EdgeBuild {
            commit: commit.to_owned(),
            count,
            subjects,
        };
        match self.host.stage(app, build).await {
            Ok(()) => {
                append(&log, "✓ Staged: restart to use it");
                {
                    let mut shared = lock(&self.shared);
                    shared.staged = Some(commit.to_owned());
                    shared.failed = None;
                }
                self.set_state(EdgeState::Ready {
                    commit: commit.to_owned(),
                    count,
                });
            }
            Err(why) => self.failed(commit, &log, &format!("The build couldn’t be staged: {why}")),
        }
    }

    /// EDGE-005, EDGE-006: the checkout at `commit`, then `bundle.sh`. The
    /// app it made, or why not.
    async fn make(
        &self,
        git: &Git<'_>,
        checkout: &Checkout,
        offer: &Offer,
        commit: &str,
        env: &EnvMap,
        log: &Path,
    ) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.dir).map_err(|err| err.to_string())?;
        std::fs::write(log, format!("▸ Building {commit} of main\n")).map_err(|err| err.to_string())?;
        let tree = self.dir.join("checkout");
        self.check_out(git, &checkout.repo, &tree, commit).await?;
        let mut env = env.clone();
        // No notarizing (EDGE-006).
        env.retain(|key, _| !key.starts_with("APPLE_"));
        env.insert("NODUS_SIGN_IDENTITY".into(), offer.identity.clone());
        env.insert("NODUS_BUILD_COMMIT".into(), commit.to_owned());
        env.insert(
            "CARGO_TARGET_DIR".into(),
            self.dir.join("target").to_string_lossy().into_owned(),
        );
        cargo_on_path(&mut env);
        let arch = offer.copy.arch;
        let request = RunRequest::new("/bin/sh")
            .args(["-c", BUILD_SCRIPT, "nodus-edge", arch])
            .arg(log.to_string_lossy())
            .cwd(&tree)
            .env(env)
            .stdout(Capture::Ignore)
            .stderr(Capture::Ignore)
            .timeout(BUILD_TIMEOUT);
        let out = self.runner.run(request).await.map_err(|err| err.to_string())?;
        if out.timed_out {
            return Err("The build ran for 2 hours and was stopped.".into());
        }
        if !out.succeeded() {
            return Err(match out.code() {
                Some(code) => format!("bundle.sh exited with code {code}."),
                None => "bundle.sh was stopped.".into(),
            });
        }
        let app = tree.join("dist").join(format!("mac-{arch}")).join("Nodus.app");
        if !app.is_dir() {
            return Err(format!("bundle.sh made no {}.", app.display()));
        }
        Ok(app)
    }

    /// EDGE-005: the detached worktree at `tree`, made once and kept warm,
    /// moved to `commit`. One that's gone or another repository's is made again.
    async fn check_out(&self, git: &Git<'_>, repo: &Path, tree: &Path, commit: &str) -> Result<(), String> {
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let ours = tree.join(".git").exists() && {
            let (theirs, mine) = tokio::join!(git.ok(repo, &common), git.ok(tree, &common));
            matches!((theirs, mine), (Ok(a), Ok(b)) if a == b)
        };
        let tree_arg = tree.to_string_lossy();
        if !ours {
            remove_all(tree).map_err(|err| err.to_string())?;
            let _ = git.run(repo, &["worktree", "prune"], GIT_TIMEOUT).await;
            git.ok(repo, &["worktree", "add", "--detach", &tree_arg, commit])
                .await
                .map_err(|why| format!("Couldn’t make the edge checkout: {why}"))?;
        }
        git.ok(tree, &["checkout", "--detach", "--force", commit])
            .await
            .map_err(|why| format!("Couldn’t check out {commit}: {why}"))?;
        Ok(())
    }

    /// EDGE-010: the build of `commit` failed; whatever was staged stays.
    fn failed(&self, commit: &str, log: &Path, why: &str) {
        tracing::warn!("[edge] the build of {commit} failed: {why}");
        append(log, why);
        lock(&self.shared).failed = Some(commit.to_owned());
        self.set_state(EdgeState::Failed {
            commit: commit.to_owned(),
            log: last_lines(log, LOG_LINES),
        });
    }
}

/// EDGE-004: a pass at once, then one every 2 minutes or when woken while
/// on, and only when woken while off. Ends with the core.
pub(crate) async fn follow(edge: Weak<Edge>) {
    let Some(wake) = edge.upgrade().map(|edge| Arc::clone(&edge.wake)) else {
        return;
    };
    loop {
        let (built, on) = {
            let Some(this) = edge.upgrade() else { return };
            let built = this.pass().await;
            (built, this.host.settings().on)
        };
        if built {
            continue;
        }
        if on {
            tokio::select! {
                () = wake.notified() => {}
                () = tokio::time::sleep(FETCH_EVERY) => {}
            }
        } else {
            wake.notified().await;
        }
    }
}

/// Git as edge builds run it: the core's runner, the user's environment,
/// never asking for a password.
struct Git<'a> {
    runner: &'a dyn Runner,
    env: EnvMap,
}

impl<'a> Git<'a> {
    fn new(runner: &'a dyn Runner, mut env: EnvMap) -> Self {
        env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
        Self { runner, env }
    }

    async fn run(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<RunOutput, String> {
        let request = RunRequest::new("git")
            .args(args.iter().copied())
            .cwd(cwd)
            .env(self.env.clone())
            .timeout(timeout);
        self.runner.run(request).await.map_err(|err| err.to_string())
    }

    /// Its output, trimmed, or git's last line when it fails.
    async fn ok(&self, cwd: &Path, args: &[&str]) -> Result<String, String> {
        let out = self.run(cwd, args, GIT_TIMEOUT).await?;
        if out.succeeded() {
            return Ok(out.stdout_text().trim().to_owned());
        }
        let said = out.stderr_text();
        let last = said.lines().rev().map(str::trim).find(|line| !line.is_empty());
        Err(last.map_or_else(|| format!("git {} failed", args.join(" ")), str::to_owned))
    }

    async fn fetch(&self, repo: &Path) -> Result<(), String> {
        let out = self.run(repo, &["fetch", "--quiet", "origin"], FETCH_TIMEOUT).await?;
        if out.succeeded() {
            Ok(())
        } else {
            Err(out.stderr_text().trim().to_owned())
        }
    }

    /// The repository's default branch, from `origin/HEAD`; `main` without one.
    async fn default_branch(&self, repo: &Path) -> String {
        self.ok(repo, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .await
            .ok()
            .and_then(|head| head.strip_prefix("origin/").map(str::to_owned))
            .filter(|branch| !branch.is_empty())
            .unwrap_or_else(|| "main".into())
    }
}

/// EDGE-001: a Nodus checkout's folder has `packaging/macos/bundle.sh` and
/// `crates/nodus/Cargo.toml`.
fn is_nodus(repo: &Path) -> bool {
    repo.join("packaging/macos/bundle.sh").is_file() && repo.join("crates/nodus/Cargo.toml").is_file()
}

/// EDGE-001: its origin is on GitHub.
async fn on_github(git: &Git<'_>, repo: &Path) -> bool {
    git.ok(repo, &["remote", "get-url", "origin"])
        .await
        .is_ok_and(|url| url.contains("github.com"))
}

/// EDGE-002: the checkout picked, while it's still one; else the only one.
fn pick(picked: Option<&str>, checkouts: &[Checkout]) -> Option<Checkout> {
    if let Some(found) = picked.and_then(|id| checkouts.iter().find(|c| c.id == id)) {
        return Some(found.clone());
    }
    match checkouts {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// EDGE-001: the `Developer ID Application` identity of `team` in `security
/// find-identity -v -p codesigning`'s list, by its SHA-1, which names it
/// even when two have the same name.
fn developer_id(listing: &str, team: &str) -> Option<String> {
    let team = format!("({team})\"");
    listing.lines().find_map(|line| {
        let (_, rest) = line.trim().split_once(") ")?;
        let (hash, name) = rest.split_once(' ')?;
        (name.starts_with("\"Developer ID Application:") && name.ends_with(&team)).then(|| hash.to_owned())
    })
}

/// EDGE-006: rustup's `cargo` lives in `$CARGO_HOME/bin` (`~/.cargo/bin`),
/// which only the shell's startup files put on the PATH, and they may not.
/// It goes at the end, after any `cargo` the PATH already has.
fn cargo_on_path(env: &mut EnvMap) {
    let set = |name: &str| env.get(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let Some(bin) = set("CARGO_HOME").or_else(|| set("HOME").map(|home| home.join(".cargo"))) else {
        return;
    };
    let bin = bin.join("bin").to_string_lossy().into_owned();
    let path = env.get("PATH").map_or("", String::as_str);
    if path.split(':').any(|dir| dir == bin) {
        return;
    }
    let path = if path.is_empty() { bin } else { format!("{path}:{bin}") };
    env.insert("PATH".into(), path);
}

/// Adds a line to the log, as the build's own output goes there.
fn append(log: &Path, line: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{line}");
    }
}

/// The last `n` lines of a file that has any.
fn last_lines(path: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let text = text.unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|&line| line.to_owned())
        .collect()
}

/// How many bytes a folder holds, its symlinks not followed.
fn folder_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .map(|entry| folder_size(&entry.path()))
            .sum()
    })
}

/// Removes a folder and all it holds; one that isn't there is fine.
fn remove_all(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The app as edge builds need it.
pub(crate) struct CoreEdgeHost(pub(crate) Weak<Inner>);

impl EdgeHost for CoreEdgeHost {
    fn settings(&self) -> EdgeBuilds {
        self.0
            .upgrade()
            .map(|core| core.store.read(|state| state.settings.edge_builds.clone()))
            .unwrap_or_default()
    }

    fn projects(&self) -> Vec<Project> {
        self.0
            .upgrade()
            .map(|core| core.store.read(|state| state.projects.clone()))
            .unwrap_or_default()
    }

    fn env(&self) -> BoxFuture<'_, EnvMap> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(core) => core.env().await.spawn_env(),
                None => EnvMap::new(),
            }
        })
    }

    fn this_copy(&self) -> BoxFuture<'_, ThisCopy> {
        Box::pin(async move {
            let updater = self.0.upgrade().map(|core| Arc::clone(&core.updater));
            let packaged_mac = updater
                .as_ref()
                .is_some_and(|u| u.packaged() && u.platform() == Platform::Mac);
            let (commit, team) = match &updater {
                Some(updater) if packaged_mac => (updater.own_commit().await, updater.own_team().await),
                _ => (None, None),
            };
            ThisCopy {
                packaged_mac,
                version: crate::VERSION.into(),
                commit,
                team,
                arch: if updater.is_some_and(|u| u.arm64_machine()) {
                    "arm64"
                } else {
                    "x64"
                },
            }
        })
    }

    fn stage(&self, app: PathBuf, build: EdgeBuild) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let updater = self
                .0
                .upgrade()
                .map(|core| Arc::clone(&core.updater))
                .ok_or_else(|| nodus_updater::QUITTING.to_owned())?;
            updater.stage_local(&app, build).await
        })
    }

    fn emit(&self, status: EdgeStatus) {
        if let Some(core) = self.0.upgrade() {
            let _ = core.events.send(Event::EdgeStatus(status));
        }
    }
}

/// `window.api.edge`: edge builds, for Settings › Updates (EDGE-011). They
/// turn on and off, and their project is picked, with `settings.update`'s
/// `edgeBuilds`. Every change of status arrives as `Event::EdgeStatus`.
pub struct EdgeApi<'a> {
    pub(crate) nodus: &'a Nodus,
}

impl EdgeApi<'_> {
    /// Where edge builds stand, looked at afresh: whether Settings shows
    /// them at all (EDGE-001), the Nodus checkouts, and the state line.
    pub async fn status(&self) -> EdgeStatus {
        self.nodus.on_core(self.nodus.inner.edge.status()).await
    }

    /// `Build now`, and EDGE-010's `Build again`.
    pub fn build_now(&self) {
        self.nodus.inner.edge.build_now();
    }

    /// EDGE-011: how big `<userData>/edge` is, in bytes.
    pub async fn size(&self) -> u64 {
        self.nodus.on_core(self.nodus.inner.edge.size()).await
    }

    /// EDGE-011: `Remove build files`, only while edge builds are off
    /// ([`STILL_ON`] otherwise).
    pub async fn remove_build_files(&self) -> Result<(), String> {
        self.nodus.on_core(self.nodus.inner.edge.remove_build_files()).await
    }

    /// EDGE-004: something of `project_id` reached main, so main is
    /// fetched now rather than in up to 2 minutes.
    pub fn landed(&self, project_id: &str) {
        self.nodus.inner.edge.landed(project_id);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use nodus_platform::process::{Exit, Output, SpawnError};
    use nodus_platform::runner::{BoxFuture as RunFuture, Program};
    use nodus_platform::{ClaudeNotFound, Env};
    use serde_json::json;
    use tokio::sync::Semaphore;

    use super::*;

    const TEAM: &str = "LU7H7FK4V6";
    const IDENTITY: &str = "1A2B3C4D5E6F708192A3B4C5D6E7F8091A2B3C4D";

    /// A commit: its letter forty times.
    fn sha(letter: char) -> String {
        letter.to_string().repeat(40)
    }

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            exit: Exit::Code(code),
            timed_out: false,
            overflow: None,
            command: String::new(),
        }
    }

    /// `security find-identity -v -p codesigning`, with `team`'s Developer ID.
    fn identities(team: &str) -> String {
        format!(
            "  1) 0F0E0D0C0B0A09080706050403020100F0E0D0C0 \"Apple Development: Someone (AAAAA11111)\"\n  \
             2) {IDENTITY} \"Developer ID Application: Saleem Hadad ({team})\"\n     2 valid identities found\n"
        )
    }

    /// Git, `security` and the build, played against a line of commits:
    /// `history` oldest first, `origin/main` at `main`, and `v1.0.61` at
    /// the first. A build makes `dist/mac-<arch>/Nodus.app` in its folder,
    /// or fails for a commit in `failing`, and waits for a permit while
    /// there's a `gate`.
    struct Fake {
        history: Vec<String>,
        main: Mutex<String>,
        origin: String,
        security: String,
        failing: Mutex<Vec<String>>,
        gate: Option<Arc<Semaphore>>,
        /// `start <letter>` and `end <letter>` for each build, in order.
        builds: Mutex<Vec<String>>,
        /// Each command line, where it ran, and with what environment.
        asked: Mutex<Vec<(String, Option<PathBuf>, EnvMap)>>,
    }

    impl Fake {
        fn at(&self, commit: &str) -> Option<usize> {
            self.history.iter().position(|c| c == commit)
        }

        /// The commits after `from` up to `to`, newest first.
        fn range(&self, range: &str) -> Option<Vec<String>> {
            let (from, to) = range.split_once("..")?;
            let (from, to) = (self.at(from)?, self.at(to)?);
            Some(self.history[from + 1..=to.max(from)].iter().rev().cloned().collect())
        }

        fn git(&self, args: &[String], cwd: &Path) -> Output {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let main = lock(&self.main).clone();
            match args.as_slice() {
                ["remote", "get-url", "origin"] => output(0, &format!("{}\n", self.origin), ""),
                ["fetch", "--quiet", "origin"] | ["worktree", "prune"] => output(0, "", ""),
                ["--git-dir=/repos/nodus/.git", "worktree", "prune"] => output(0, "", ""),
                ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"] => output(0, "origin/main\n", ""),
                ["rev-parse", "--verify", "-q", name] => match *name {
                    "origin/main^{commit}" => output(0, &format!("{main}\n"), ""),
                    "v1.0.61^{commit}" => output(0, &format!("{}\n", self.history[0]), ""),
                    _ => output(1, "", ""),
                },
                ["rev-parse", "--path-format=absolute", "--git-common-dir"] => output(0, "/repos/nodus/.git\n", ""),
                ["rev-list", "--count", range] => match self.range(range) {
                    Some(commits) => output(0, &format!("{}\n", commits.len()), ""),
                    None => output(128, "", "fatal: bad revision"),
                },
                ["log", "--format=%s", "-n", n, range] => match self.range(range) {
                    Some(commits) => {
                        let n: usize = n.parse().unwrap();
                        let subjects: Vec<String> =
                            commits.iter().take(n).map(|c| format!("Change {}", &c[..7])).collect();
                        output(0, &format!("{}\n", subjects.join("\n")), "")
                    }
                    None => output(128, "", "fatal: bad revision"),
                },
                ["worktree", "add", "--detach", tree, _] => {
                    std::fs::create_dir_all(tree).unwrap();
                    std::fs::write(
                        Path::new(tree).join(".git"),
                        "gitdir: /repos/nodus/.git/worktrees/checkout",
                    )
                    .unwrap();
                    output(0, "", "")
                }
                ["checkout", "--detach", "--force", commit] if self.at(commit).is_some() && cwd.exists() => {
                    output(0, "", "")
                }
                _ => output(1, "", &format!("fatal: the fake doesn’t know git {}", args.join(" "))),
            }
        }
    }

    struct Runs(Arc<Fake>);

    impl Runner for Runs {
        fn run(&self, request: RunRequest) -> RunFuture<Result<Output, SpawnError>> {
            let fake = Arc::clone(&self.0);
            let line = format!("{} {}", request.program, request.args.join(" "));
            let env = request.env.clone().unwrap_or_default();
            lock(&fake.asked).push((line, request.cwd.clone(), env.clone()));
            let cwd = request.cwd.clone().unwrap_or_default();
            let program = request.program.to_string();
            if program == "git" {
                let out = fake.git(&request.args, &cwd);
                return Box::pin(async move { Ok(out) });
            }
            if program == "/usr/bin/security" {
                let out = output(0, &fake.security, "");
                return Box::pin(async move { Ok(out) });
            }
            assert_eq!(program, "/bin/sh", "the fake wasn’t asked {program}");
            let commit = env["NODUS_BUILD_COMMIT"].clone();
            lock(&fake.builds).push(format!("start {}", &commit[..1]));
            let (arch, log) = (request.args[3].clone(), PathBuf::from(&request.args[4]));
            Box::pin(async move {
                if let Some(gate) = &fake.gate {
                    gate.acquire().await.unwrap().forget();
                }
                let failing = lock(&fake.failing).contains(&commit);
                let out = if failing {
                    append(&log, "error[E0425]: cannot find value `edge` in this scope");
                    output(101, "", "")
                } else {
                    let app = cwd.join("dist").join(format!("mac-{arch}")).join("Nodus.app");
                    std::fs::create_dir_all(app.join("Contents")).unwrap();
                    append(&log, "✓ Nodus.app");
                    output(0, "", "")
                };
                lock(&fake.builds).push(format!("end {}", &commit[..1]));
                Ok(out)
            })
        }

        fn claude(&self, _env: &Env) -> Result<Program, ClaudeNotFound> {
            Ok(Program::Claude)
        }
    }

    struct Host {
        settings: Mutex<EdgeBuilds>,
        projects: Vec<Project>,
        copy: ThisCopy,
        stage_fails: AtomicBool,
        staged: Mutex<Vec<(PathBuf, EdgeBuild)>>,
        sent: Mutex<Vec<EdgeStatus>>,
    }

    impl EdgeHost for Host {
        fn settings(&self) -> EdgeBuilds {
            lock(&self.settings).clone()
        }
        fn projects(&self) -> Vec<Project> {
            self.projects.clone()
        }
        fn env(&self) -> BoxFuture<'_, EnvMap> {
            let env = EnvMap::from([
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("HOME".to_owned(), "/Users/example".to_owned()),
                ("APPLE_ID".to_owned(), "someone@example.com".to_owned()),
                ("APPLE_TEAM_ID".to_owned(), TEAM.to_owned()),
            ]);
            Box::pin(async move { env })
        }
        fn this_copy(&self) -> BoxFuture<'_, ThisCopy> {
            Box::pin(async move { self.copy.clone() })
        }
        fn stage(&self, app: PathBuf, build: EdgeBuild) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                if self.stage_fails.load(Ordering::SeqCst) {
                    return Err("The new version’s signature didn’t check out.".into());
                }
                assert!(app.is_dir(), "the app is there to stage");
                lock(&self.staged).push((app, build));
                Ok(())
            })
        }
        fn emit(&self, status: EdgeStatus) {
            lock(&self.sent).push(status);
        }
    }

    /// What differs between worlds.
    struct Setup {
        copy: ThisCopy,
        /// Projects' ids, and whether each one's folder is a Nodus checkout.
        projects: Vec<(&'static str, bool)>,
        origin: &'static str,
        security: String,
        gate: Option<Arc<Semaphore>>,
    }

    impl Default for Setup {
        fn default() -> Self {
            Self {
                copy: ThisCopy {
                    packaged_mac: true,
                    version: "1.0.61".into(),
                    commit: None,
                    team: Some(TEAM.into()),
                    arch: "arm64",
                },
                projects: vec![("p1", true)],
                origin: "git@github.com:saleem-hadad/nodus.git",
                security: identities(TEAM),
                gate: None,
            }
        }
    }

    struct World {
        dir: tempfile::TempDir,
        host: Arc<Host>,
        fake: Arc<Fake>,
        edge: Arc<Edge>,
    }

    /// `v1.0.61` is at o, and main at a, then b and c.
    fn world(setup: Setup) -> World {
        let dir = tempfile::tempdir().unwrap();
        let projects = setup
            .projects
            .iter()
            .map(|&(id, nodus)| {
                let repo = dir.path().join(id);
                std::fs::create_dir_all(repo.join("packaging/macos")).unwrap();
                std::fs::create_dir_all(repo.join("crates/nodus")).unwrap();
                if nodus {
                    std::fs::write(repo.join("packaging/macos/bundle.sh"), "#!/bin/bash").unwrap();
                    std::fs::write(repo.join("crates/nodus/Cargo.toml"), "[package]").unwrap();
                }
                serde_json::from_value(json!({
                    "id": id, "name": id, "repoPath": repo, "color": "blue", "createdAt": 0
                }))
                .unwrap()
            })
            .collect();
        let host = Arc::new(Host {
            settings: Mutex::new(EdgeBuilds::default()),
            projects,
            copy: setup.copy,
            stage_fails: AtomicBool::new(false),
            staged: Mutex::default(),
            sent: Mutex::default(),
        });
        let fake = Arc::new(Fake {
            history: ['o', 'a', 'b', 'c'].into_iter().map(sha).collect(),
            main: Mutex::new(sha('a')),
            origin: setup.origin.into(),
            security: setup.security,
            failing: Mutex::default(),
            gate: setup.gate,
            builds: Mutex::default(),
            asked: Mutex::default(),
        });
        let edge = Edge::new(
            Arc::clone(&host) as Arc<dyn EdgeHost>,
            Arc::new(Runs(Arc::clone(&fake))),
            &dir.path().join("userData"),
        );
        World { dir, host, fake, edge }
    }

    impl World {
        fn turn(&self, on: bool) {
            lock(&self.host.settings).on = on;
            self.edge.settings_changed();
        }

        fn main_at(&self, letter: char) {
            *lock(&self.fake.main) = sha(letter);
        }

        fn state(&self) -> EdgeState {
            lock(&self.edge.shared).status.state.clone()
        }

        fn builds(&self) -> Vec<String> {
            lock(&self.fake.builds).clone()
        }

        /// What was staged: each commit's letter, count and subjects.
        fn staged(&self) -> Vec<(String, u32, Vec<String>)> {
            lock(&self.host.staged)
                .iter()
                .map(|(_, b)| (b.commit[..1].to_owned(), b.count, b.subjects.clone()))
                .collect()
        }

        fn asked(&self, start: &str) -> Vec<(String, Option<PathBuf>, EnvMap)> {
            lock(&self.fake.asked)
                .iter()
                .filter(|(line, _, _)| line.starts_with(start))
                .cloned()
                .collect()
        }

        fn user_data(&self) -> PathBuf {
            self.dir.path().join("userData")
        }
    }

    fn change(letter: char) -> String {
        format!("Change {}", &sha(letter)[..7])
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..1000 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never {what}");
    }

    #[test]
    fn edge_001_finds_the_developer_id_of_this_copys_team() {
        assert_eq!(developer_id(&identities(TEAM), TEAM).as_deref(), Some(IDENTITY));
        assert_eq!(developer_id(&identities("ZZZZZ99999"), TEAM), None);
        let development = "  1) 0F0E0D \"Apple Development: Saleem Hadad (LU7H7FK4V6)\"\n";
        assert_eq!(developer_id(development, TEAM), None);
        assert_eq!(developer_id("     0 valid identities found\n", TEAM), None);
    }

    // Edge builds are made on a Mac, so this is a Unix PATH; Windows joins the
    // home folder with backslashes.
    #[cfg(unix)]
    #[test]
    fn edge_006_puts_rustups_cargo_on_the_path() {
        let path = |vars: &[(&str, &str)]| {
            let mut env: EnvMap = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            cargo_on_path(&mut env);
            env.get("PATH").cloned()
        };
        let home = ("HOME", "/Users/example");
        assert_eq!(
            path(&[home, ("PATH", "/usr/bin:/bin")]).as_deref(),
            Some("/usr/bin:/bin:/Users/example/.cargo/bin")
        );
        assert_eq!(path(&[home]).as_deref(), Some("/Users/example/.cargo/bin"));
        let cargo_home = ("CARGO_HOME", "/opt/cargo");
        assert_eq!(
            path(&[home, cargo_home, ("PATH", "/bin")]).as_deref(),
            Some("/bin:/opt/cargo/bin")
        );
        let already = ("PATH", "/Users/example/.cargo/bin:/bin");
        assert_eq!(path(&[home, already]).as_deref(), Some(already.1), "once");
        assert_eq!(path(&[("PATH", "/bin")]).as_deref(), Some("/bin"), "no home, no change");
    }

    #[tokio::test]
    async fn edge_001_offered_only_to_a_packaged_mac_with_a_checkout_and_the_identity() {
        let status = world(Setup::default()).edge.status().await;
        assert!(status.offered);
        assert_eq!(status.projects, ["p1"]);
        assert_eq!(status.project.as_deref(), Some("p1"));

        let not_offered = [
            Setup {
                copy: ThisCopy {
                    packaged_mac: false,
                    ..Setup::default().copy
                },
                ..Setup::default()
            },
            Setup {
                copy: ThisCopy {
                    team: None,
                    ..Setup::default().copy
                },
                ..Setup::default()
            },
            Setup {
                security: identities("ZZZZZ99999"),
                ..Setup::default()
            },
            Setup {
                projects: vec![("p1", false)],
                ..Setup::default()
            },
            Setup {
                origin: "https://gitlab.com/someone/nodus.git",
                ..Setup::default()
            },
        ];
        for setup in not_offered {
            let world = world(setup);
            let status = world.edge.status().await;
            assert!(!status.offered && status.projects.is_empty() && status.project.is_none());
            // Turned on all the same, it builds nothing and holds no releases back.
            world.turn(true);
            assert!(!world.edge.pass().await);
            assert_eq!(world.state(), EdgeState::Off);
            assert!(!world.edge.holds_releases());
            assert!(world.asked("/bin/sh").is_empty());
        }
    }

    #[tokio::test]
    async fn edge_002_asks_which_checkout_only_when_there_are_several() {
        let world = world(Setup {
            projects: vec![("p1", true), ("p2", true), ("p3", false)],
            ..Setup::default()
        });
        world.turn(true);
        assert!(!world.edge.pass().await);
        assert_eq!(world.state(), EdgeState::ChooseProject);
        assert_eq!(world.edge.status().await.projects, ["p1", "p2"]);

        lock(&world.host.settings).project = Some("p2".into());
        assert!(world.edge.pass().await);
        assert_eq!(world.edge.status().await.project.as_deref(), Some("p2"));
        let (_, cwd, _) = world.asked("git fetch").pop().unwrap();
        assert_eq!(cwd, Some(world.dir.path().join("p2")));
    }

    #[tokio::test]
    async fn edge_004_005_006_008_builds_main_when_its_ahead_and_stages_it() {
        let world = world(Setup::default());
        world.turn(true);
        assert!(world.edge.pass().await, "main (a) is ahead of v1.0.61 (o)");

        let edge = world.user_data().join("edge");
        let tree = edge.join("checkout");
        let repo = world.dir.path().join("p1");
        let add = format!("git worktree add --detach {} {}", tree.display(), sha('a'));
        let (_, cwd, _) = world.asked(&add).pop().expect("the detached worktree is made");
        assert_eq!(cwd.as_deref(), Some(repo.as_path()));
        let checkout = format!("git checkout --detach --force {}", sha('a'));
        let (_, cwd, _) = world.asked(&checkout).pop().unwrap();
        assert_eq!(cwd.as_deref(), Some(tree.as_path()));

        let (line, cwd, env) = world.asked("/bin/sh").pop().unwrap();
        let log = edge.join("build.log");
        assert_eq!(
            line,
            format!("/bin/sh -c {BUILD_SCRIPT} nodus-edge arm64 {}", log.display())
        );
        assert!(BUILD_SCRIPT.starts_with("exec /usr/bin/nice -n 10 /bin/bash packaging/macos/bundle.sh \"$1\""));
        assert_eq!(cwd.as_deref(), Some(tree.as_path()));
        assert_eq!(env["NODUS_SIGN_IDENTITY"], IDENTITY);
        assert_eq!(env["NODUS_BUILD_COMMIT"], sha('a'));
        assert_eq!(env["CARGO_TARGET_DIR"], edge.join("target").to_string_lossy());
        assert!(!env.keys().any(|key| key.starts_with("APPLE_")), "no notarizing");
        #[cfg(unix)]
        assert_eq!(env["PATH"], "/usr/bin:/bin:/Users/example/.cargo/bin");

        assert_eq!(world.staged(), [("a".to_owned(), 1, vec![change('a')])]);
        let (app, _) = lock(&world.host.staged)[0].clone();
        assert_eq!(app, tree.join("dist/mac-arm64/Nodus.app"));
        assert_eq!(
            world.state(),
            EdgeState::Ready {
                commit: sha('a'),
                count: 1
            }
        );
        let sent = lock(&world.host.sent).clone();
        assert!(
            matches!(&sent[sent.len() - 2].state, EdgeState::Building { commit, since } if *commit == sha('a') && *since > 0.0)
        );
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.starts_with(&format!("▸ Building {} of main\n", sha('a'))),
            "{text}"
        );

        // Staged already: nothing more until main moves.
        assert!(!world.edge.pass().await);
        assert_eq!(world.builds().len(), 2);

        // Then the checkout is kept warm, and moved on.
        world.main_at('c');
        assert!(world.edge.pass().await);
        assert_eq!(world.asked("git worktree add").len(), 1);
        assert_eq!(
            world.staged()[1],
            ("c".to_owned(), 3, vec![change('c'), change('b'), change('a')])
        );
    }

    #[tokio::test]
    async fn edge_004_builds_nothing_while_off_or_up_to_date() {
        let world = world(Setup::default());
        assert!(!world.edge.pass().await);
        assert_eq!(world.state(), EdgeState::Off);
        assert!(lock(&world.fake.asked).is_empty(), "nothing runs while off");

        world.turn(true);
        world.main_at('o');
        assert!(!world.edge.pass().await);
        assert_eq!(world.state(), EdgeState::UpToDate { commit: sha('o') });
        assert!(world.builds().is_empty());
        assert_eq!(world.edge.status().await.edge_commit, None, "a release");

        // EDGE-007, EDGE-012: a copy built from b knows it, and is ahead of a.
        let world = self::world(Setup {
            copy: ThisCopy {
                commit: Some(sha('b')),
                ..Setup::default().copy
            },
            ..Setup::default()
        });
        world.turn(true);
        assert!(!world.edge.pass().await);
        assert_eq!(world.state(), EdgeState::UpToDate { commit: sha('a') });
        assert_eq!(world.edge.status().await.edge_commit, Some(sha('b')));
        world.main_at('c');
        assert!(world.edge.pass().await);
        assert_eq!(world.staged(), [("c".to_owned(), 1, vec![change('c')])]);
    }

    #[tokio::test]
    async fn edge_004_one_build_at_a_time_then_one_for_the_newest_main() {
        let gate = Arc::new(Semaphore::new(0));
        let world = world(Setup {
            gate: Some(Arc::clone(&gate)),
            ..Setup::default()
        });
        lock(&world.host.settings).on = true;
        let follow = tokio::spawn(follow(Arc::downgrade(&world.edge)));
        until("starts building a", || world.builds() == ["start a"]).await;

        // Main moves twice during the build, and tickets land.
        world.main_at('b');
        world.edge.landed("p1");
        world.main_at('c');
        world.edge.landed("p1");
        world.edge.landed("p1");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(world.builds(), ["start a"], "one at a time");

        gate.add_permits(1);
        until("starts building c", || world.builds().len() == 3).await;
        gate.add_permits(1);
        until("stages c", || {
            world.state()
                == EdgeState::Ready {
                    commit: sha('c'),
                    count: 3,
                }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(world.builds(), ["start a", "end a", "start c", "end c"]);
        let staged: Vec<String> = world.staged().into_iter().map(|s| s.0).collect();
        assert_eq!(staged, ["a", "c"]);
        follow.abort();
    }

    #[tokio::test]
    async fn edge_010_a_failed_build_keeps_the_staged_one_until_main_moves() {
        let world = world(Setup::default());
        world.turn(true);
        assert!(world.edge.pass().await);
        assert_eq!(world.staged().len(), 1, "a is staged");

        world.main_at('b');
        lock(&world.fake.failing).push(sha('b'));
        assert!(world.edge.pass().await);
        let EdgeState::Failed { commit, log } = world.state() else {
            panic!("{:?}", world.state());
        };
        assert_eq!(commit, sha('b'));
        assert_eq!(
            log[log.len() - 2..],
            [
                "error[E0425]: cannot find value `edge` in this scope".to_owned(),
                "bundle.sh exited with code 101.".to_owned()
            ]
        );
        assert!(log.len() <= LOG_LINES);
        assert_eq!(world.staged().len(), 1, "nothing else is staged");
        assert_eq!(lock(&world.edge.shared).staged, Some(sha('a')), "a stays staged");

        // Not built again by itself while main stays there.
        assert!(!world.edge.pass().await);
        assert_eq!(world.builds().len(), 4);
        // Build again.
        world.edge.build_now();
        assert!(world.edge.pass().await);
        assert_eq!(world.builds().len(), 6);
        assert!(matches!(world.state(), EdgeState::Failed { .. }));

        // The next move of main builds again.
        world.main_at('c');
        assert!(world.edge.pass().await);
        assert_eq!(
            world.state(),
            EdgeState::Ready {
                commit: sha('c'),
                count: 3
            }
        );

        // A build that doesn't stage has failed too, and c stays.
        lock(&world.fake.failing).clear();
        world.host.stage_fails.store(true, Ordering::SeqCst);
        world.edge.build_now();
        assert!(world.edge.pass().await);
        let EdgeState::Failed { log, .. } = world.state() else {
            panic!("{:?}", world.state());
        };
        assert_eq!(
            log.last().map(String::as_str),
            Some("The build couldn’t be staged: The new version’s signature didn’t check out.")
        );
        assert_eq!(lock(&world.edge.shared).staged, Some(sha('c')));
    }

    #[tokio::test]
    async fn edge_006_turning_off_stops_a_build() {
        let gate = Arc::new(Semaphore::new(0));
        let world = world(Setup {
            gate: Some(Arc::clone(&gate)),
            ..Setup::default()
        });
        world.turn(true);
        let edge = Arc::clone(&world.edge);
        let pass = tokio::spawn(async move { edge.pass().await });
        until("starts building", || world.builds() == ["start a"]).await;
        world.turn(false);
        assert!(pass.await.unwrap());
        assert_eq!(world.state(), EdgeState::Off);
        assert!(world.staged().is_empty());
        let log = std::fs::read_to_string(world.user_data().join("edge/build.log")).unwrap();
        assert!(log.ends_with("▸ Stopped: edge builds were turned off\n"), "{log}");
    }

    /// Through the core: `settings.update` turns them on, and a development
    /// build is never offered them, so releases aren't held back.
    #[tokio::test]
    async fn edge_002_turn_on_in_settings_and_arent_offered_to_a_development_build() {
        let (_dir, nodus) = crate::tests::nodus();
        let on = EdgeBuilds {
            on: true,
            project: None,
        };
        let patch = nodus_domain::SettingsPatch {
            edge_builds: Some(on.clone()),
            ..nodus_domain::SettingsPatch::default()
        };
        assert_eq!(nodus.settings().update(patch).await.edge_builds, on);
        assert_eq!(nodus.settings().get().await.edge_builds, on);
        let status = nodus.edge().status().await;
        assert!(!status.offered);
        assert_eq!(status.state, EdgeState::Off);
        assert!(!nodus.inner.edge.holds_releases());
        assert_eq!(nodus.edge().remove_build_files().await, Err(STILL_ON.to_owned()));
    }

    #[tokio::test]
    async fn edge_003_holds_releases_back_only_while_on() {
        let world = world(Setup::default());
        assert!(!world.edge.holds_releases());
        world.turn(true);
        assert!(world.edge.holds_releases());
        world.turn(false);
        assert!(!world.edge.holds_releases());
    }

    #[tokio::test]
    async fn edge_011_removes_the_build_files_only_while_off() {
        let world = world(Setup::default());
        world.turn(true);
        assert!(world.edge.pass().await);
        let edge = world.user_data().join("edge");
        std::fs::create_dir_all(edge.join("target/release")).unwrap();
        std::fs::write(edge.join("target/release/nodus"), vec![0u8; 4096]).unwrap();
        assert!(world.edge.size().await >= 4096);
        assert_eq!(world.edge.remove_build_files().await, Err(STILL_ON.to_owned()));
        assert!(edge.exists());

        world.turn(false);
        world.edge.remove_build_files().await.unwrap();
        assert!(!edge.exists());
        assert_eq!(world.edge.size().await, 0);
        assert_eq!(world.asked("git --git-dir=/repos/nodus/.git worktree prune").len(), 1);
        // And again, with nothing there.
        world.edge.remove_build_files().await.unwrap();
    }
}
