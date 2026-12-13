//! Rails on a server's board (18 SRV-220…SRV-234, 23 RAIL-160…RAIL-170), as
//! members use them: the real binary on loopback, its session host on a
//! socket of its own as `nodus-host.service` runs it (SRV-004), and a fake
//! GitHub in this process, as tests/github.rs has them. The fake answers the
//! App's calls, mints installation tokens, serves the repositories over
//! git's smart HTTP, and answers GraphQL questions about pull requests
//! (SRV-224). Alice and Bob are signed in, each on a device.
//!
//! The stand-in `claude` does a ticket's work as Claude Code does with
//! Nodus's hooks: it says its turn started, commits in its folder, puts a
//! `gh pr create` in its transcript when the test gave its branch a pull
//! request (`$LOG/pr.<branch>`), reports with `finish_ticket` through the
//! board tools with its own token, and says its turn stopped. `$LOG/mode`
//! changes that: `limit` ends its turn on `rate_limit`, after a status line
//! saying when its account's five hours reset; `limit-once` does that the
//! first time and holds after; `hold` waits for `$LOG/go`, then finishes;
//! `push` pushes its branch through the App's credential helper and opens a
//! pull request on the fake GitHub with `gh pr create` through the shim
//! (SRV-083), after `$LOG/delay` seconds. Its `claude -p` drafts every
//! ticket as the same one, sets every rail up as Review then Merge, and
//! guesses Review, Release and Fix CI for any rail, writing each guessing
//! prompt to `$LOG/guessed` (RAIL-193). The real claude is never run.
//!
//! `live_server_for_apps` (ignored) is the live recipe: the same world on a
//! fixed port, for the app to connect to (see its comment).
#![cfg(unix)]

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Request as HttpRequest, Response};
use hyper_util::rt::TokioIo;
use nodus_core::{EnvSource, HostLauncher, Nodus, NodusConfig, SafeStorage};
use nodus_domain::{
    BoardRail, BoardSnapshot, BoardTicket, CreatedBy, Event, PauseWhy, PrState, Project, ServerInfo, ServerState,
    SessionCard, TicketStatus,
};
use nodus_host_proto::HostPaths;
use nodus_wire::client::{Client, Events};
use nodus_wire::{ClaudeAccount, Member, Request, Spot};
use serde_json::{Map, Value, json};

const WAIT: Duration = Duration::from_secs(60);
const APP_ID: u64 = 4242;
const INSTALLATION: u64 = 77;
const BOT_ID: u64 = 9999;
/// GitHub's path for the App's bot user, in two pieces so the pre-push check
/// doesn't take it for a personal macOS path.
const BOT_PATH: &str = concat!("/users", "/nodus-box[bot]");
const BOT: &str = "nodus-box[bot]";
const BOT_EMAIL: &str = "9999+nodus-box[bot]@users.noreply.github.com";
const BOB_NAME: &str = "Bob";
const BOB_EMAIL: &str = "200+bob@users.noreply.github.com";
const ALICE_TOKEN: &str = "alice-device-token";
const BOB_TOKEN: &str = "bob-device-token";

// ---------------------------------------------------------------------------
// A fake GitHub, with git over HTTP and pull requests over GraphQL.

#[derive(Clone)]
struct GitHub {
    url: String,
    fake: Arc<Mutex<Fake>>,
}

struct Fake {
    url: String,
    /// The App's key's public half.
    key: Vec<u8>,
    /// Where the bare repositories are: `<owner>/<name>.git`.
    repos: PathBuf,
    /// Every token minted, in order.
    minted: Vec<Minted>,
    /// The pull requests it knows: number, branch, state.
    prs: Vec<(u64, String, &'static str)>,
    /// The descriptions and assignees of those opened through it, by number.
    bodies: HashMap<u64, String>,
    assignees: HashMap<u64, Vec<String>>,
    /// The GraphQL questions it was asked, with the token's permissions.
    asked: Vec<Value>,
}

#[derive(Debug, Clone)]
struct Minted {
    token: String,
    repositories: Option<Vec<String>>,
    permissions: Value,
}

impl GitHub {
    async fn start(repos: PathBuf, pem: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let fake = Arc::new(Mutex::new(Fake {
            url: url.clone(),
            key: public_key(pem),
            repos,
            minted: Vec::new(),
            prs: Vec::new(),
            bodies: HashMap::new(),
            assignees: HashMap::new(),
            asked: Vec::new(),
        }));
        let serving = Arc::clone(&fake);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let fake = Arc::clone(&serving);
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| answer(Arc::clone(&fake), req));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self { url, fake }
    }

    fn fake(&self) -> MutexGuard<'_, Fake> {
        self.fake.lock().unwrap()
    }

    fn pr_url(&self, number: u64) -> String {
        format!("{}/acme/shop/pull/{number}", self.url)
    }
}

async fn answer(fake: Arc<Mutex<Fake>>, req: HttpRequest<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let query = req.uri().query().unwrap_or("").to_owned();
    let headers: HashMap<String, String> = req
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_ascii_lowercase(), v.to_str().unwrap_or("").to_owned()))
        .collect();
    let body = req.into_body().collect().await.unwrap().to_bytes();
    if let Some((repo, rest)) = git_path(&path) {
        return Ok(git(&fake, &method, &repo, &rest, &query, &headers, body.to_vec()).await);
    }
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("token ")))
        .map(str::to_owned);
    let (status, reply) = fake.lock().unwrap().api(&method, &path, bearer.as_deref(), &body);
    let mut response = Response::new(Full::new(Bytes::from(reply.to_string())));
    *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
    Ok(response)
}

impl Fake {
    fn api(&mut self, method: &str, path: &str, bearer: Option<&str>, body: &[u8]) -> (u16, Value) {
        let app = self.app_jwt(bearer);
        match (method, path) {
            ("GET", "/app/installations") if app => (
                200,
                json!([{
                    "id": INSTALLATION,
                    "account": { "login": "acme", "type": "Organization" },
                    "repository_selection": "selected",
                    "html_url": "https://github.com/organizations/acme/settings/installations/77"
                }]),
            ),
            ("POST", "/app/installations/77/access_tokens") if app => {
                let asked: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                let token = format!("ghs_fake{}", self.minted.len() + 1);
                self.minted.push(Minted {
                    token: token.clone(),
                    repositories: asked["repositories"]
                        .as_array()
                        .map(|names| names.iter().map(|n| n.as_str().unwrap_or("").to_owned()).collect()),
                    permissions: asked["permissions"].clone(),
                });
                (201, json!({ "token": token, "expires_at": "2099-01-01T00:00:00Z" }))
            }
            ("GET", "/installation/repositories") => {
                if !bearer.is_some_and(|b| self.minted.iter().any(|m| m.token == b)) {
                    return (401, json!({ "message": "Bad credentials" }));
                }
                (
                    200,
                    json!({
                        "total_count": 1,
                        "repositories": [
                            { "full_name": "acme/shop", "name": "shop", "private": true, "default_branch": "main" }
                        ]
                    }),
                )
            }
            ("POST", "/graphql") => self.graphql(bearer, body),
            ("POST", "/repos/acme/shop/pulls") => {
                if !bearer.is_some_and(|b| self.minted.iter().any(|m| m.token == b)) {
                    return (401, json!({ "message": "Bad credentials" }));
                }
                let asked: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
                let number = 1 + self.prs.iter().map(|p| p.0).max().unwrap_or(0);
                let head = asked["head"].as_str().unwrap_or("").to_owned();
                self.prs.push((number, head, "OPEN"));
                let text = asked["body"].as_str().unwrap_or("").to_owned();
                self.bodies.insert(number, text);
                let url = format!("{}/acme/shop/pull/{number}", self.url);
                (201, json!({ "number": number, "html_url": url }))
            }
            (_, path) if path.starts_with("/repos/acme/shop/") => self.named(method, path, bearer, body),
            ("GET", path) if path == BOT_PATH => (200, json!({ "id": BOT_ID, "login": BOT })),
            _ => (404, json!({ "message": "Not Found" })),
        }
    }

    /// SRV-083: a pull request's description, read and changed, and its
    /// assignees added to, with a token that may write pull requests.
    fn named(&mut self, method: &str, path: &str, bearer: Option<&str>, body: &[u8]) -> (u16, Value) {
        let writes = bearer.is_some_and(|b| {
            self.minted
                .iter()
                .any(|m| m.token == b && m.permissions["pull_requests"] == "write")
        });
        if !writes {
            return (401, json!({ "message": "Bad credentials" }));
        }
        let asked: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let rest = path.trim_start_matches("/repos/acme/shop/");
        let pull = rest.strip_prefix("pulls/").and_then(|n| n.parse::<u64>().ok());
        let assign = rest
            .strip_prefix("issues/")
            .and_then(|r| r.strip_suffix("/assignees"))
            .and_then(|n| n.parse::<u64>().ok());
        match (method, pull, assign) {
            ("GET", Some(number), _) if self.bodies.contains_key(&number) => {
                (200, json!({ "number": number, "body": self.bodies[&number] }))
            }
            ("PATCH", Some(number), _) if self.bodies.contains_key(&number) => {
                let text = asked["body"].as_str().unwrap_or("").to_owned();
                self.bodies.insert(number, text);
                (200, json!({ "number": number, "body": self.bodies[&number] }))
            }
            ("POST", _, Some(number)) if self.bodies.contains_key(&number) => {
                let logins = asked["assignees"].as_array().cloned().unwrap_or_default();
                self.assignees
                    .entry(number)
                    .or_default()
                    .extend(logins.iter().filter_map(Value::as_str).map(str::to_owned));
                (201, json!({ "number": number }))
            }
            _ => (404, json!({ "message": "Not Found" })),
        }
    }

    /// SRV-224: what GitHub answers DRAWER-014's question: each pull
    /// request asked for by number, and the open one on each branch.
    fn graphql(&mut self, bearer: Option<&str>, body: &[u8]) -> (u16, Value) {
        let Some(minted) = bearer.and_then(|b| self.minted.iter().find(|m| m.token == b)) else {
            return (401, json!({ "message": "Bad credentials" }));
        };
        let permissions = minted.permissions.clone();
        let asked: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let query = asked["query"].as_str().unwrap_or("").to_owned();
        let variables = asked["variables"].clone();
        self.asked
            .push(json!({ "permissions": permissions, "variables": variables }));
        let pr = |(number, _, state): &(u64, String, &str)| {
            json!({
                "number": number, "title": format!("Pull request {number}"), "url": format!("{}/acme/shop/pull/{number}", self.url),
                "state": state, "isDraft": false, "commits": { "nodes": [] }
            })
        };
        let mut repo = Map::new();
        repo.insert("defaultBranchRef".into(), json!({ "name": "main" }));
        for part in query.split("pullRequest(number: ").skip(1) {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            let number: u64 = digits.parse().unwrap();
            let found = self.prs.iter().find(|p| p.0 == number).map_or(Value::Null, pr);
            repo.insert(format!("p{number}"), found);
        }
        for part in query.split("pullRequests(headRefName: $").skip(1) {
            let var: String = part.chars().take_while(char::is_ascii_alphanumeric).collect();
            let branch = variables[&var].as_str().unwrap_or("");
            let nodes: Vec<Value> = self
                .prs
                .iter()
                .filter(|p| p.1 == branch && p.2 == "OPEN")
                .map(pr)
                .collect();
            repo.insert(var, json!({ "nodes": nodes }));
        }
        (200, json!({ "data": { "repository": repo } }))
    }

    /// Whether `bearer` is a JWT for the App, in date and signed by its key.
    fn app_jwt(&self, bearer: Option<&str>) -> bool {
        let Some(jwt) = bearer else { return false };
        let parts: Vec<&str> = jwt.split('.').collect();
        let [_, claims, signature] = parts[..] else {
            return false;
        };
        let Ok(claims) = URL_SAFE_NO_PAD.decode(claims) else {
            return false;
        };
        let claims: Value = serde_json::from_slice(&claims).unwrap_or(Value::Null);
        if claims["iss"].as_str().and_then(|iss| iss.parse().ok()) != Some(APP_ID) {
            return false;
        }
        let signed = format!("{}.{}", parts[0], parts[1]);
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap_or_default();
        ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, &self.key)
            .verify(signed.as_bytes(), &signature)
            .is_ok()
    }

    /// Whether a git request carries a token minted for `repo` with
    /// `contents: write`.
    fn git_token(&self, repo: &str, headers: &HashMap<String, String>) -> bool {
        let Some(basic) = headers.get("authorization").and_then(|a| a.strip_prefix("Basic ")) else {
            return false;
        };
        let Some(decoded) = STANDARD.decode(basic).ok().and_then(|d| String::from_utf8(d).ok()) else {
            return false;
        };
        let Some((user, token)) = decoded.split_once(':') else {
            return false;
        };
        let name = repo.rsplit('/').next().unwrap_or("");
        self.minted.iter().any(|m| {
            m.token == token
                && m.repositories
                    .as_ref()
                    .is_some_and(|names| names.iter().any(|n| n == name))
                && m.permissions["contents"] == "write"
        }) && user == "x-access-token"
    }
}

/// `/<owner>/<name>.git/<rest>`: the repository and the rest.
fn git_path(path: &str) -> Option<(String, String)> {
    let at = path.find(".git/")?;
    let repo = path[1..at].to_owned();
    (repo.matches('/').count() == 1).then(|| (repo, path[at + ".git".len()..].to_owned()))
}

/// git's smart HTTP, through `git http-backend`, for a token minted for the
/// repository; anything else gets a 401, as GitHub asks for one.
async fn git(
    fake: &Arc<Mutex<Fake>>,
    method: &str,
    repo: &str,
    rest: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: Vec<u8>,
) -> Response<Full<Bytes>> {
    let (allowed, root) = {
        let fake = fake.lock().unwrap();
        (fake.git_token(repo, headers), fake.repos.clone())
    };
    if !allowed {
        let mut response = Response::new(Full::new(Bytes::from("Authentication required")));
        *response.status_mut() = hyper::StatusCode::UNAUTHORIZED;
        response
            .headers_mut()
            .insert("WWW-Authenticate", "Basic realm=\"GitHub\"".parse().unwrap());
        return response;
    }
    let mut command = Command::new(real_git());
    command
        .arg("http-backend")
        .env_clear()
        .env("GIT_PROJECT_ROOT", &root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", format!("/{repo}.git{rest}"))
        .env("QUERY_STRING", query)
        .env("REQUEST_METHOD", method)
        .env("REMOTE_USER", "x-access-token")
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (header, var) in [
        ("content-type", "CONTENT_TYPE"),
        ("content-encoding", "HTTP_CONTENT_ENCODING"),
        ("git-protocol", "GIT_PROTOCOL"),
    ] {
        if let Some(value) = headers.get(header) {
            command.env(var, value);
        }
    }
    let output = tokio::task::spawn_blocking(move || {
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(&body).unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    // A CGI answer: headers, a blank line, the body.
    let out = output.stdout;
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| out.windows(2).position(|w| w == b"\n\n").map(|at| (at, 2)))
        .unwrap_or((out.len(), 0));
    let head = String::from_utf8_lossy(&out[..split.0]).into_owned();
    let mut response = Response::new(Full::new(Bytes::from(out[split.0 + split.1..].to_vec())));
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code = value.split(' ').next().and_then(|c| c.parse().ok()).unwrap_or(200);
            *response.status_mut() = hyper::StatusCode::from_u16(code).unwrap();
        } else if let (Ok(name), Ok(value)) = (
            hyper::header::HeaderName::from_bytes(name.as_bytes()),
            hyper::header::HeaderValue::from_str(value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// The git this machine has.
fn real_git() -> &'static str {
    ["/usr/bin/git", "/usr/local/bin/git", "/opt/homebrew/bin/git"]
        .into_iter()
        .find(|git| Path::new(git).exists())
        .expect("git is installed")
}

/// A fresh App key, as GitHub hands one out.
fn new_key() -> String {
    let out = Command::new("openssl")
        .args(["genrsa", "2048"])
        .stderr(Stdio::null())
        .output()
        .expect("openssl is installed");
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

/// A PEM key's public half, as GitHub keeps it.
fn public_key(pem: &str) -> Vec<u8> {
    let begin = pem.find("-----BEGIN ").unwrap();
    let rest = &pem[begin + "-----BEGIN ".len()..];
    let (label, rest) = rest.split_once("-----").unwrap();
    let (body, _) = rest.split_once("-----END").unwrap();
    let body: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = STANDARD.decode(body).unwrap();
    let pair = match label {
        "RSA PRIVATE KEY" => ring::signature::RsaKeyPair::from_der(&der),
        _ => ring::signature::RsaKeyPair::from_pkcs8(&der),
    };
    pair.unwrap().public().as_ref().to_vec()
}

// ---------------------------------------------------------------------------
// The world a test runs in.

struct World {
    dir: tempfile::TempDir,
    github: GitHub,
}

impl World {
    /// The server as the wizard leaves it, with these Claude accounts in
    /// its pool, by label and token.
    async fn new(accounts: &[(&str, &str)]) -> Self {
        // Short, so the host's socket path fits macOS's 104 bytes.
        let dir = tempfile::Builder::new().prefix("nodus-rl-").tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in [
            "home",
            "bin",
            "log",
            "data",
            "run",
            "sock",
            "github/acme",
            "shims",
            "app",
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let pem = new_key();
        let github = GitHub::start(root.join("github"), &pem).await;
        let world = Self { dir, github };
        world.stand_in(accounts);
        world.set_up(&pem);
        world.repository();
        world
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn data(&self) -> PathBuf {
        self.root().join("data")
    }

    fn log(&self) -> PathBuf {
        self.root().join("log")
    }

    /// What the stand-in does next (see the top of this file).
    fn mode(&self, mode: &str) {
        std::fs::write(self.log().join("mode"), mode).unwrap();
    }

    /// Lets a stand-in that holds finish.
    fn go(&self) {
        std::fs::write(self.log().join("go"), "").unwrap();
    }

    /// The stand-in `claude`, the sessions' environment, and the pool.
    fn stand_in(&self, accounts: &[(&str, &str)]) {
        let script = r#"#!/bin/sh
LOG="@LOG@"
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
if [ "$1" = "-p" ]; then
  case "$*" in
    *"You guess what a rail"*)
      for a in "$@"; do last="$a"; done
      printf '%s\n--\n' "$last" >> "$LOG/guessed"
      echo '{"type":"result","is_error":false,"result":"","structured_output":{"guesses":[{"label":"Review the PRs","sentence":"Review each pull request, fix what you find and approve it."},{"label":"Release","sentence":"Tag a release once a week."},{"label":"Fix CI","sentence":"Fix what breaks the build."}]}}' ;;
    *doneWhen*) echo '{"type":"result","is_error":false,"result":"","structured_output":{"title":"Add a CSV export","brief":"Let people export their orders as a CSV file from the orders page.","doneWhen":["The export button downloads every order"],"links":[]}}' ;;
    *"Choose the checks for the rail"*) echo '{"type":"result","is_error":false,"result":"","structured_output":{"before":"npm ci","checks":[{"kind":"command","name":"npm test","text":"npm test","ciOnly":false,"careful":false}],"ci":true,"from":"package.json"}}' ;;
    *"Change the checks of the rail"*) echo '{"type":"result","is_error":false,"result":"","structured_output":{"before":"npm ci","checks":[{"kind":"command","name":"npm test","text":"npm test","ciOnly":false,"careful":false},{"kind":"command","name":"npm lint","text":"npm run lint","ciOnly":false,"careful":false}],"ci":true,"from":"package.json"}}' ;;
    *"Set up the rail"*) echo '{"type":"result","is_error":false,"result":"","structured_output":{"rail":{"name":"Review","job":"Review the PR and approve it.","does":"reviews each PR","processor":"fresh","pace":1,"brain":false,"checks":{"before":"","checks":[{"kind":"command","name":"npm test","text":"npm test","ciOnly":false,"careful":false}],"ci":true,"from":"package.json"}},"more":[{"name":"Merge","job":"Merge the PR.","does":"merges each PR","processor":"session","pace":1,"brain":false}],"arrows":[{"from":"Review","to":"Merge","transfer":"move"}]}}' ;;
    *) echo '{"type":"result","is_error":false,"result":"OK"}' ;;
  esac
  exit 0
fi

n=1
while [ -e "$LOG/args.$NODUS_SESSION.$n" ]; do n=$((n+1)); done
env > "$LOG/env.$NODUS_SESSION.$n"
printf '%s\n' "$@" > "$LOG/args.$NODUS_SESSION.$n"
{ pwd -P; [ -f .nodus/ran ] && echo setup-ran; } > "$LOG/cwd.$NODUS_SESSION.$n"

dir="$HOME/.claude/projects/$(pwd -P | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$dir"
T="$dir/$NODUS_SESSION.jsonl"
line() { # type, uuid, message
  echo "{\"type\":\"$1\",\"sessionId\":\"$NODUS_SESSION\",\"cwd\":\"$(pwd -P)\",\"timestamp\":\"2026-12-02T10:00:00.000Z\",\"uuid\":\"$2\",\"message\":$3}" >> "$T"
}
post() { # event, body
  printf '%s' "$2" | curl -s -m 5 -X POST -H 'Content-Type: application/json' --data-binary @- -K "$NODUS_HOOK_CONFIG" "http://127.0.0.1:$NODUS_PORT/hook?evt=$1&sid=$NODUS_SESSION" >/dev/null 2>&1
}
mcp() { # tool, arguments
  printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"%s","arguments":%s}}' "$1" "$2" \
    | curl -s -m 10 -X POST -H 'Content-Type: application/json' -H "Authorization: Bearer $NODUS_TOKEN" -H "X-Nodus-Session: $NODUS_SESSION" --data-binary @- "http://127.0.0.1:$NODUS_PORT/mcp" >> "$LOG/mcp.$NODUS_SESSION" 2>&1
  echo >> "$LOG/mcp.$NODUS_SESSION"
}
now=$(date +%s)
case "$CLAUDE_CODE_OAUTH_TOKEN" in
  tok-alpha) reset=$((now + 600)) ;;
  *) reset=$((now + 900)) ;;
esac
limit() {
  post StatusLine "{\"model\":{\"display_name\":\"Stand-in\"},\"rate_limits\":{\"five_hour\":{\"used_percentage\":100,\"resets_at\":$reset}}}"
  post StopFailure '{"hook_event_name":"StopFailure","error":"rate_limit"}'
  echo "hit the limit"
}
open_pr() {
  git push -q origin HEAD >/dev/null 2>&1 || return
  gh pr create --fill > "$LOG/pr.$(git branch --show-current | tr / -)" 2>> "$LOG/gh.$NODUS_SESSION"
}
finish() {
  [ -f "$LOG/delay" ] && sleep "$(cat "$LOG/delay")"
  echo "$NODUS_SESSION $n" > "work-$NODUS_SESSION-$n.txt"
  git add -A >/dev/null 2>&1
  git commit -qm "Work of $NODUS_SESSION" >/dev/null 2>&1
  [ "$(cat "$LOG/mode" 2>/dev/null)" = "push" ] && open_pr
  branch=$(git branch --show-current | tr / -)
  prs=""
  if [ -s "$LOG/pr.$branch" ]; then
    url=$(cat "$LOG/pr.$branch")
    prs=",\"pull_requests\":[\"$url\"]"
    line user "p$n" "{\"role\":\"user\",\"content\":\"Open its pull request\"}"
    line assistant "a$n" "{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"tu$n\",\"name\":\"Bash\",\"input\":{\"command\":\"gh pr create --fill\"}}]}"
    line user "r$n" "{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tu$n\",\"content\":\"$url\"}]}"
  fi
  mcp finish_ticket "{\"summary\":\"Did it\",\"done\":true$prs}"
  post Stop '{"hook_event_name":"Stop"}'
  echo "finished"
}
hold() {
  while [ ! -e "$LOG/go" ]; do sleep 0.2; done
  finish
}
turn() {
  line user "u$n" '{"role":"user","content":"look"}'
  post UserPromptSubmit '{"hook_event_name":"UserPromptSubmit","prompt":"go"}'
  mode=$(cat "$LOG/mode" 2>/dev/null)
  case "$mode" in
    limit) limit ;;
    limit-once)
      if [ -e "$LOG/limited" ]; then hold; else touch "$LOG/limited"; limit; fi ;;
    hold) hold ;;
    *) finish ;;
  esac
}

printf '\033[?2004h'
echo "stand-in ready"
prompt=""
seen=""
for arg in "$@"; do
  if [ "$seen" = "--" ]; then prompt="$arg"; fi
  [ "$arg" = "--" ] && seen="--"
done
[ -n "$prompt" ] && turn
while IFS= read -r typed; do turn; done
"#
        .replace("@LOG@", &self.log().to_string_lossy());
        stand_in(&self.root().join("bin/claude"), &script);
        // SRV-083: `gh` is the shim, in front of a stand-in for the real one
        // whose `gh pr create` opens a pull request on the fake GitHub with
        // `GH_TOKEN` and prints its address, as gh does without a terminal.
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_nodus-server"), self.root().join("shims/gh")).unwrap();
        let gh = r#"#!/bin/sh
case "$1 $2" in "pr create"|"pr new") ;; *) echo "stand-in gh can't $*" >&2; exit 1 ;; esac
head=$(git branch --show-current)
curl -s -m 10 -X POST -H "Authorization: token $GH_TOKEN" -H 'Content-Type: application/json' \
  --data "{\"head\":\"$head\",\"base\":\"main\",\"title\":\"$head\",\"body\":\"Did it.\"}" "@GITHUB@/repos/acme/shop/pulls" \
  | sed -n 's/.*"html_url":"\([^"]*\)".*/\1/p'
"#
        .replace("@GITHUB@", &self.github.url);
        stand_in(&self.root().join("bin/gh"), &gh);
        // SRV-141: the sessions' environment.
        std::fs::write(
            self.data().join("env"),
            format!(
                "PATH={}/bin:/usr/bin:/bin\nSHELL=/bin/sh\nLANG=en_US.UTF-8\n",
                self.root().display()
            ),
        )
        .unwrap();
        // SRV-101: the pool.
        let accounts: Vec<Value> = accounts
            .iter()
            .map(|(label, token)| json!({ "id": label.to_lowercase(), "label": label, "token": token, "addedAt": 1, "state": "ok" }))
            .collect();
        std::fs::write(
            self.data().join("claude-accounts.json"),
            Value::Array(accounts).to_string(),
        )
        .unwrap();
    }

    /// The server as the wizard leaves it: the App and its key, and Alice
    /// and Bob signed in, each on a device.
    fn set_up(&self, pem: &str) {
        let data = self.data();
        let private = |name: &str, text: &str| {
            std::fs::write(data.join(name), text).unwrap();
            std::fs::set_permissions(data.join(name), std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        private(
            "server.json",
            &json!({
                "name": "Box",
                "setup": [],
                "github": {
                    "appId": APP_ID, "slug": "nodus-box", "name": "Nodus · Box", "owner": "acme",
                    "htmlUrl": format!("{}/apps/nodus-box", self.github.url), "clientId": "Iv1.fake",
                    "clientSecret": "secret", "workflows": false, "createdAt": 1, "installations": [INSTALLATION]
                }
            })
            .to_string(),
        );
        private("github-app.pem", pem);
        let members = [(100, "alice", "Alice Liddell"), (200, "bob", "Bob")].map(|(github_id, login, name)| Member {
            github_id,
            login: login.into(),
            name: Some(name.into()),
            avatar_url: None,
            added_by: None,
            added_at: 1.0,
        });
        private("members.json", &serde_json::to_string(&members).unwrap());
        let device = |id: &str, token: &str, github_id: u64| {
            json!({
                "id": id, "tokenHash": sha256_hex(token), "githubId": github_id, "name": id,
                "createdAt": 1, "lastSeenAt": 1
            })
        };
        private(
            "devices.json",
            &json!([device("d-alice", ALICE_TOKEN, 100), device("d-bob", BOB_TOKEN, 200)]).to_string(),
        );
    }

    /// `acme/shop`, with a `.nodus/setup` that leaves a mark.
    fn repository(&self) {
        let work = self.root().join("shop-work");
        std::fs::create_dir_all(work.join(".nodus")).unwrap();
        std::fs::write(work.join("README.md"), "# Shop\n").unwrap();
        std::fs::write(work.join(".gitignore"), ".nodus/ran\n").unwrap();
        stand_in(
            &work.join(".nodus/setup"),
            "#!/bin/sh\necho installing\ntouch .nodus/ran\necho \"set up on port $PORT\"\n",
        );
        plain_git(&work, &["init", "-q", "-b", "main"]);
        plain_git(&work, &["add", "-A"]);
        plain_git(
            &work,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "First",
            ],
        );
        let bare = self.root().join("github/acme/shop.git");
        plain_git(
            &self.root(),
            &[
                "clone",
                "-q",
                "--bare",
                &work.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nodus-server"));
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", self.root().join("home"))
            .env("NODUS_USER_DATA", self.data())
            .env("NODUS_GITHUB_API_URL", &self.github.url)
            .env("NODUS_GITHUB_URL", &self.github.url)
            .env("NODUS_SHIMS", self.root().join("shims"));
        command
    }

    fn socket(&self) -> String {
        self.root().join("sock/host.sock").to_string_lossy().into_owned()
    }

    /// The session host, on its own, as `nodus-host.service` runs it.
    fn host(&self) -> Host {
        Host(
            self.command(&["host", "--socket", &self.socket()])
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    /// Where `serve` meets the host through a [`HostProxy`].
    fn proxy_socket(&self) -> String {
        self.root().join("sock/proxy.sock").to_string_lossy().into_owned()
    }

    /// `serve`, connected to that host, once it's listening; on `bind`.
    fn serve_on(&self, bind: &str) -> Server {
        self.serve_with(bind, &self.socket())
    }

    /// `serve`, connected to the host at `socket`, once it's listening.
    fn serve_with(&self, bind: &str, socket: &str) -> Server {
        let run = self.root().join("run");
        let run = run.to_string_lossy();
        let args = ["serve", "--bind", bind, "--run-home", &run, "--host-socket", socket];
        let mut child = self
            .command(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let output = Arc::new(Mutex::new(String::new()));
        let (listening, url) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        let kept = Arc::clone(&output);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(at) = line.find("listening http://") {
                    let _ = listening.send(line[at + "listening ".len()..].to_owned());
                }
                kept.lock().unwrap().push_str(&line);
                kept.lock().unwrap().push('\n');
            }
        });
        let url = url
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("the server didn't listen: {}", output.lock().unwrap()));
        Server { child, url }
    }

    fn serve(&self) -> Server {
        self.serve_on("127.0.0.1:0")
    }

    /// Adds `acme/shop`.
    async fn shop(&self, client: &Client) -> Project {
        call(
            client,
            Request::ProjectsAddGithub {
                full_name: "acme/shop".into(),
                name: None,
                color: None,
            },
        )
        .await
    }

    /// The `n`th start of a session: its environment, its folder and its
    /// arguments, once it has started.
    async fn started(&self, session_id: &str, n: u32) -> Start {
        let log = self.log();
        let read = |what: &str| std::fs::read_to_string(log.join(format!("{what}.{session_id}.{n}"))).ok();
        let (env, cwd, args) =
            eventually(|| Some((read("env")?, read("cwd").filter(|c| !c.is_empty())?, read("args")?))).await;
        Start {
            env: env
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
            cwd,
            args: args.lines().map(str::to_owned).collect(),
        }
    }

    fn starts(&self, session_id: &str) -> usize {
        std::fs::read_dir(self.log())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("args.{session_id}."))
            })
            .count()
    }

    /// The app's core, headless, as the app starts it, with a data folder
    /// of its own: it runs no sessions of its own.
    async fn app(&self, name: &str) -> Nodus {
        let home = self.root().join(format!("app/{name}-home"));
        std::fs::create_dir_all(&home).unwrap();
        let vars: BTreeMap<String, String> = [
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", home.display().to_string()),
            ("SHELL", "/bin/sh".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let env = nodus_platform::Env::with_vars(vars, Some(&home)).await;
        let nodus = Nodus::start(NodusConfig {
            env: EnvSource::Given(env),
            home,
            host_launcher: Some(Arc::new(NoHost)),
            secrets: Some(Arc::new(SafeStorage::with_mac_password(b"a test password"))),
            ..NodusConfig::new(
                self.root().join(format!("app/{name}")),
                tokio::runtime::Handle::current(),
            )
        })
        .unwrap();
        nodus.launch().await.unwrap();
        nodus
    }
}

impl Drop for World {
    /// The session host outlives its server, as it should; here it goes too.
    fn drop(&mut self) {
        let _ = Command::new("pkill")
            .args(["-f", &self.root().to_string_lossy()])
            .status();
    }
}

/// What a session's process started with.
struct Start {
    env: BTreeMap<String, String>,
    cwd: String,
    args: Vec<String>,
}

/// The app runs no sessions of its own here: its host is never started.
struct NoHost;

impl HostLauncher for NoHost {
    fn start(&self, _paths: &HostPaths) -> std::io::Result<()> {
        Err(std::io::Error::other("no local sessions in this test"))
    }
}

fn stand_in(file: &Path, script: &str) {
    std::fs::write(file, script).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn plain_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(real_git()).args(args).current_dir(dir).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The session host, stopped when the test ends.
struct Host(Child);

impl Host {
    /// Waits for it to go by itself, as a host asked to stop does.
    fn gone(&mut self) {
        let deadline = std::time::Instant::now() + WAIT;
        while self.0.try_wait().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "the host didn't go");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the host behind a [`HostProxy`] says it is.
#[derive(Clone, Copy, PartialEq)]
enum Posing {
    /// Just what it is.
    Itself,
    /// The host an update left on the older version: its welcome says so.
    OlderVersion,
    /// A host of another protocol, which isn't the real one at all: it
    /// welcomes with protocol 1 and, asked to stop, stays until let go.
    OtherProtocol,
}

/// A socket in front of the real session host, where `serve` connects:
/// each connection goes through to the host, but its welcome says what the
/// test has it pose as. It keeps the type of each message `serve` sends.
struct HostProxy {
    posing: Arc<Mutex<Posing>>,
    heard: Arc<Mutex<Vec<String>>>,
    cut: tokio::sync::watch::Sender<u32>,
    let_go: tokio::sync::watch::Sender<bool>,
}

impl HostProxy {
    fn start(at: &str, host: &str, posing: Posing) -> Self {
        let listener = tokio::net::UnixListener::bind(at).unwrap();
        let proxy = Self {
            posing: Arc::new(Mutex::new(posing)),
            heard: Arc::default(),
            cut: tokio::sync::watch::channel(0).0,
            let_go: tokio::sync::watch::channel(false).0,
        };
        let (posing, heard, cut, let_go) = (
            Arc::clone(&proxy.posing),
            Arc::clone(&proxy.heard),
            proxy.cut.clone(),
            proxy.let_go.clone(),
        );
        let host = PathBuf::from(host);
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let posing = *posing.lock().unwrap();
                let heard = Arc::clone(&heard);
                let mut cut = cut.subscribe();
                let mut let_go = let_go.subscribe();
                let host = host.clone();
                tokio::spawn(async move {
                    if posing == Posing::OtherProtocol {
                        tokio::select! {
                            () = another_protocol(client, &heard, &mut let_go) => {}
                            _ = cut.changed() => {}
                        }
                    } else if let Ok(stream) = tokio::net::UnixStream::connect(&host).await {
                        tokio::select! {
                            () = pass(client, stream, posing == Posing::OlderVersion, &heard) => {}
                            _ = cut.changed() => {}
                        }
                    }
                });
            }
        });
        proxy
    }

    /// What the next connection poses as.
    fn pose(&self, posing: Posing) {
        *self.posing.lock().unwrap() = posing;
    }

    /// Drops the connection under way, as a host that went would.
    fn cut(&self) {
        self.cut.send_modify(|n| *n += 1);
    }

    /// Lets a host of another protocol that was asked to stop go.
    fn let_go(&self) {
        self.let_go.send_replace(true);
    }

    /// Whether `serve` has sent a message of this type.
    fn heard(&self, kind: &str) -> bool {
        self.heard.lock().unwrap().iter().any(|k| k == kind)
    }
}

/// `serve`'s connection, through to the host's, the welcome saying an
/// older version when `older`.
async fn pass(client: tokio::net::UnixStream, host: tokio::net::UnixStream, older: bool, heard: &Mutex<Vec<String>>) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let (mut from_serve, mut to_serve) = client.into_split();
    let (from_host, mut to_host) = host.into_split();
    let up = async {
        let mut reader = nodus_host_proto::MessageReader::new();
        let mut buffer = vec![0u8; 65536];
        loop {
            let n = from_serve.read(&mut buffer).await.unwrap_or(0);
            if n == 0 {
                return;
            }
            for msg in reader.feed(&buffer[..n]) {
                heard
                    .lock()
                    .unwrap()
                    .push(msg["type"].as_str().unwrap_or_default().to_owned());
            }
            if to_host.write_all(&buffer[..n]).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        let mut lines = tokio::io::BufReader::new(from_host).lines();
        let mut first = true;
        while let Ok(Some(mut line)) = lines.next_line().await {
            if std::mem::take(&mut first) && older {
                let mut welcome: Value = serde_json::from_str(&line).unwrap();
                welcome["version"] = json!("1.0.0");
                line = welcome.to_string();
            }
            line.push('\n');
            if to_serve.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// A host of another protocol: it welcomes with protocol 1 and, asked to
/// stop, stays until let go.
async fn another_protocol(
    client: tokio::net::UnixStream,
    heard: &Mutex<Vec<String>>,
    let_go: &mut tokio::sync::watch::Receiver<bool>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut from_serve, mut to_serve) = client.into_split();
    let mut reader = nodus_host_proto::MessageReader::new();
    let mut buffer = vec![0u8; 4096];
    loop {
        let n = from_serve.read(&mut buffer).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        for msg in reader.feed(&buffer[..n]) {
            let kind = msg["type"].as_str().unwrap_or_default().to_owned();
            heard.lock().unwrap().push(kind.clone());
            match kind.as_str() {
                "hello" => {
                    let welcome =
                        json!({"type": "welcome", "protocol": 1, "hookPort": 1, "hookToken": "t", "sessions": []});
                    let _ = to_serve.write_all((welcome.to_string() + "\n").as_bytes()).await;
                }
                "shutdown" => {
                    let _ = let_go.wait_for(|go| *go).await;
                    return;
                }
                _ => {}
            }
        }
    }
}

struct Server {
    child: Child,
    url: String,
}

impl Server {
    async fn connect(&self, token: &str) -> (Client, Events) {
        Client::connect(&self.url, token).await.unwrap()
    }

    /// Stops it as systemd does, with SIGTERM, and waits for it to go.
    fn stop(mut self) {
        let pid = self.child.id().to_string();
        assert!(Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
        let deadline = std::time::Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "serve didn't stop");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn call<T: serde::de::DeserializeOwned>(client: &Client, request: Request) -> T {
    let name = request.name();
    client
        .call_as(&request)
        .await
        .unwrap_or_else(|err| panic!("{name}: {}", err.message))
}

/// Waits for `check` to give something, a few times a second.
async fn eventually<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(tokio::time::Instant::now() < deadline, "waited too long");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn board(client: &Client, project: &Project) -> BoardSnapshot {
    call(
        client,
        Request::BoardLoad {
            project_id: project.id.clone(),
        },
    )
    .await
}

/// Loads the board until `check` finds what it waits for in it.
async fn board_until<T>(client: &Client, project: &Project, mut check: impl FnMut(&BoardSnapshot) -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let snapshot = board(client, project).await;
        if let Some(found) = check(&snapshot) {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "waited too long; rails {:?}, tickets {:?}",
            snapshot.rails,
            snapshot.tickets
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn ticket(snapshot: &BoardSnapshot, id: &str) -> Option<BoardTicket> {
    snapshot.tickets.iter().find(|t| t.id == id).cloned()
}

fn rail(snapshot: &BoardSnapshot, id: &str) -> Option<BoardRail> {
    snapshot.rails.iter().find(|r| r.id == id).cloned()
}

async fn new_rail(client: &Client, project: &Project, x: f64) -> BoardRail {
    call(
        client,
        Request::RailsCreate {
            project_id: project.id.clone(),
            at: Some(Spot { x, y: 0.0 }),
            middle: None,
        },
    )
    .await
}

async fn add_ticket(client: &Client, project: &Project, rail: &BoardRail, title: &str, needs: &[&str]) -> BoardTicket {
    call(
        client,
        Request::RailsAddTicket {
            project_id: project.id.clone(),
            rail_id: rail.id.clone(),
            ticket: json!({ "title": title, "brief": format!("Do “{title}”."), "needs": needs }),
        },
    )
    .await
}

/// A ticket's latest session, once it has one.
async fn session_of(client: &Client, project: &Project, ticket_id: &str) -> String {
    board_until(client, project, |b| {
        ticket(b, ticket_id)?.latest_session().map(str::to_owned)
    })
    .await
}

/// POSTs to the session host's hook port.
async fn post(port: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(format!("http://127.0.0.1:{port}{path}"))
        .header("Content-Type", "application/json")
        .body(body.to_owned());
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.text().await.unwrap_or_default())
}

/// A board tool call as `session_id`, with `token`.
async fn tool_as(port: &str, token: &str, session_id: &str, name: &str, arguments: &Value) -> (u16, String) {
    let bearer = format!("Bearer {token}");
    let body = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
        "params": { "name": name, "arguments": arguments } });
    post(
        port,
        "/mcp",
        &[("Authorization", &bearer), ("X-Nodus-Session", session_id)],
        &body.to_string(),
    )
    .await
}

/// A tool call's answer: whether it's an error, and its text.
fn tool_text(said: &str) -> (bool, String) {
    let reply: Value = serde_json::from_str(said).unwrap_or_else(|_| panic!("{said}"));
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_default().to_owned();
    (result["isError"] == true, text)
}

/// Whom a session's commits are authored and committed as: name and email
/// each (SRV-082).
fn author_and_committer(start: &Start) -> [&str; 4] {
    [
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ]
    .map(|key| start.env.get(key).map_or("", String::as_str))
}

/// A finish_ticket call as `session_id`, with `token`.
async fn finish_ticket_as(port: &str, token: &str, session_id: &str) -> (u16, String) {
    let report = json!({ "summary": "Not mine", "done": true });
    tool_as(port, token, session_id, "finish_ticket", &report).await
}

/// Waits for a `board-changed` about the project among `events`.
async fn heard_board_changed(events: &mut Events, project: &Project) {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, events.next()).await {
            Ok(Some(Event::BoardChanged { project_id })) if project_id == project.id => return,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => panic!("no board-changed came"),
        }
    }
}

// ---------------------------------------------------------------------------

/// SRV-222, SRV-221, SRV-223, SRV-225, SRV-226, SRV-228, RAIL-163, RAIL-164
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ticket_runs_in_its_own_server_worktree_and_moves_along_an_arrow() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();

    // SRV-222: the hello says it has rails.
    let hello = nodus_wire::client::hello(&server.url).await.unwrap();
    assert!(hello.features.iter().any(|f| f == "rails"), "{:?}", hello.features);

    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let (bob, mut bob_events) = server.connect(BOB_TOKEN).await;
    let project = world.shop(&alice).await;
    let _: Value = call(
        &bob,
        Request::Watch {
            projects: vec![project.id.clone()],
        },
    )
    .await;

    // SRV-221: a rail Alice makes reaches Bob's app as board-changed, and
    // records her (SRV-228).
    let build = new_rail(&alice, &project, 0.0).await;
    heard_board_changed(&mut bob_events, &project).await;
    let seen = board(&bob, &project).await;
    let built = rail(&seen, &build.id).expect("Bob sees the rail");
    assert_eq!(built.created_by(), Some("alice"));
    let review = new_rail(&alice, &project, 700.0).await;
    // Review waits, so a ticket moved onto it stays to be looked at.
    let paused: BoardRail = call(
        &alice,
        Request::RailsChange {
            project_id: project.id.clone(),
            rail_id: review.id.clone(),
            patch: json!({ "paused": true }),
        },
    )
    .await;
    assert!(paused.paused.is_some());
    let link: nodus_domain::BoardLink = serde_json::from_value(json!({
        "id": "l1", "from": { "node": build.id }, "to": { "node": review.id },
        "color": "graphite", "createdAt": 1
    }))
    .unwrap();
    let _: Value = call(
        &alice,
        Request::BoardSaveLinks {
            project_id: project.id.clone(),
            links: vec![link],
        },
    )
    .await;

    // A card of Alice's, to try another session's token with.
    let card: SessionCard = call(
        &alice,
        Request::SessionCreate {
            project_id: project.id.clone(),
            opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Mine" })).unwrap(),
        },
    )
    .await;
    let mine = world.started(&card.node.session_id, 1).await;

    // Bob adds a ticket; its session holds until the test lets it go.
    world.mode("hold");
    let added = add_ticket(&bob, &project, &build, "First step", &[]).await;
    assert_eq!(added.created_by(), Some("bob"));
    let session = session_of(&alice, &project, &added.id).await;
    let start = world.started(&session, 1).await;

    // SRV-223: in a server card's place, on the ticket's own branch, set up
    // before its session started.
    let worktrees = world.root().join("run/projects/shop/worktrees");
    let short: String = session.chars().filter(char::is_ascii_alphanumeric).take(8).collect();
    let mut lines = start.cwd.lines();
    assert_eq!(Path::new(lines.next().unwrap()), worktrees.join(&short));
    assert_eq!(lines.next(), Some("setup-ran"));
    let working = board_until(&alice, &project, |b| {
        ticket(b, &added.id).filter(|t| t.worktree.is_some())
    })
    .await;
    let worktree = working.worktree.clone().unwrap();
    assert_eq!(worktree.branch, "nodus/t-1-first-step");
    assert_eq!(worktree.base, "main");
    assert_eq!(working.status, TicketStatus::Working);
    // SRV-225, SRV-228, SRV-249: a server session nobody started, driven
    // for the ticket's maker, so Bob authors its commits and the App's bot
    // commits them, with its own token and an account from the pool.
    assert_eq!(author_and_committer(&start), [BOB_NAME, BOB_EMAIL, BOT, BOT_EMAIL]);
    assert_eq!(
        start.env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some("tok-alpha")
    );
    assert!(!start.args.iter().any(|a| a == "--worktree"), "{:?}", start.args);
    let cards = board(&alice, &project).await.cards;
    let ticket_card = cards.iter().find(|c| c.node.session_id == session).unwrap();
    assert_eq!(ticket_card.node.created_by(), None);
    assert_eq!(ticket_card.node.driven_by(), Some("bob"));

    // SRV-226: finish_ticket is taken only with the ticket's session's own
    // token, and only from it.
    let port = start.env["NODUS_PORT"].clone();
    let (status, _) = finish_ticket_as(&port, &mine.env["NODUS_TOKEN"], &session).await;
    assert_eq!(status, 401);
    let (status, said) = finish_ticket_as(&port, &mine.env["NODUS_TOKEN"], &card.node.session_id).await;
    assert_eq!(status, 200);
    assert!(said.contains("isError") || said.contains("error"), "{said}");
    assert!(
        ticket(&board(&alice, &project).await, &added.id)
            .unwrap()
            .report
            .is_none()
    );

    // SRV-228, SRV-249: a ticket nobody made (the ticket's own session
    // made it) runs with its commits the bot's alone, ▶'s session too.
    let (status, said) = tool_as(
        &port,
        &start.env["NODUS_TOKEN"],
        &session,
        "create_ticket",
        &json!({ "title": "Loose end", "brief": "Tie the loose end.", "at": { "x": 0, "y": 1400 } }),
    )
    .await;
    assert_eq!(status, 200);
    let (failed, text) = tool_text(&said);
    assert!(!failed, "{said}");
    let loose_id = serde_json::from_str::<Value>(&text).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let loose = ticket(&board(&alice, &project).await, &loose_id).unwrap();
    assert_eq!(loose.created_by(), None);
    let _: Value = call(
        &alice,
        Request::RailsStartHere {
            project_id: project.id.clone(),
            ticket_id: loose_id.clone(),
        },
    )
    .await;
    let played = session_of(&alice, &project, &loose_id).await;
    let played_start = world.started(&played, 1).await;
    assert_eq!(author_and_committer(&played_start), [BOT, BOT_EMAIL, BOT, BOT_EMAIL]);
    let played_node = board(&alice, &project)
        .await
        .cards
        .into_iter()
        .find(|c| c.node.session_id == played)
        .unwrap()
        .node;
    assert_eq!((played_node.created_by(), played_node.driven_by()), (None, None));

    // It finishes, pushing and opening its pull request with `gh pr
    // create`, and moves along the arrow to Review. ▶'s session does too.
    world.mode("push");
    world.go();
    let moved = board_until(&bob, &project, |b| ticket(b, &added.id).filter(|t| t.rail == review.id)).await;
    assert_eq!(moved.passed, vec![build.id.clone()]);
    assert_eq!(moved.results.summary.as_deref(), Some("Did it"));
    assert_eq!(
        moved.worktree.as_ref().map(|w| w.branch.as_str()),
        Some("nodus/t-1-first-step")
    );
    // Its commit is Bob's, committed by the bot; the loose ticket's is the
    // bot's alone.
    let author = plain_git(&worktrees.join(&short), &["log", "-1", "--format=%an|%ae|%cn|%ce|%s"]);
    assert_eq!(
        author.trim(),
        format!("{BOB_NAME}|{BOB_EMAIL}|{BOT}|{BOT_EMAIL}|Work of {session}")
    );
    let done = board_until(&alice, &project, |b| {
        ticket(b, &loose_id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
    let played_worktree = done.worktree.unwrap();
    let played_tree = Path::new(&played_worktree.path).to_owned();
    let author = plain_git(&played_tree, &["log", "-1", "--format=%an|%cn|%s"]);
    assert_eq!(author.trim(), format!("{BOT}|{BOT}|Work of {played}"));

    // SRV-083, SRV-249: Bob's ticket's pull request names him, its driver:
    // he's its assignee, and its description ends with the line. The loose
    // ticket's, which nobody drives, is left as gh opened it.
    let opened = |branch: &str| {
        let fake = world.github.fake();
        let number = fake.prs.iter().find(|p| p.1 == branch).map(|p| p.0)?;
        Some((fake.bodies[&number].clone(), fake.assignees.get(&number).cloned()))
    };
    assert_eq!(
        opened("nodus/t-1-first-step"),
        Some((
            "Did it.\n\nDriven by @bob on Nodus".to_owned(),
            Some(vec!["bob".to_owned()])
        ))
    );
    assert_eq!(opened(&played_worktree.branch), Some(("Did it.".to_owned(), None)));
}

/// RAIL-171, RAIL-136: mark_ticket_done on a server's board, as on a Mac's:
/// another session marks a working ticket done over the wire with its own
/// token, the ticket's session is stopped, and the rail's arrow moves it
/// on with the call's summary; the ticket's own session is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_session_marks_a_ticket_done_over_the_wire() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;
    let review = new_rail(&alice, &project, 700.0).await;
    // Review waits, so the ticket stays there to be looked at.
    let _: BoardRail = call(
        &alice,
        Request::RailsChange {
            project_id: project.id.clone(),
            rail_id: review.id.clone(),
            patch: json!({ "paused": true }),
        },
    )
    .await;
    let link: nodus_domain::BoardLink = serde_json::from_value(json!({
        "id": "l1", "from": { "node": build.id }, "to": { "node": review.id },
        "color": "graphite", "createdAt": 1
    }))
    .unwrap();
    let _: Value = call(
        &alice,
        Request::BoardSaveLinks {
            project_id: project.id.clone(),
            links: vec![link],
        },
    )
    .await;
    // A card of Alice's: the other session.
    let card: SessionCard = call(
        &alice,
        Request::SessionCreate {
            project_id: project.id.clone(),
            opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Mine" })).unwrap(),
        },
    )
    .await;
    let mine = world.started(&card.node.session_id, 1).await;

    // A ticket whose session holds, working.
    world.mode("hold");
    let added = add_ticket(&alice, &project, &build, "First step", &[]).await;
    let session = session_of(&alice, &project, &added.id).await;
    let start = world.started(&session, 1).await;
    let port = start.env["NODUS_PORT"].clone();
    let args = json!({
        "rail": build.name,
        "ticket": "T-1",
        "summary": "Merged by hand.",
        "pull_requests": ["https://github.com/acme/shop/pull/12"],
        "send_to": [review.name]
    });

    // Its own session, mid-try, is sent to finish_ticket.
    let (status, said) = tool_as(&port, &start.env["NODUS_TOKEN"], &session, "mark_ticket_done", &args).await;
    assert_eq!(status, 200);
    assert_eq!(
        tool_text(&said),
        (
            true,
            "That’s the ticket you’re working on: use finish_ticket".to_owned()
        )
    );
    let still = ticket(&board(&alice, &project).await, &added.id).unwrap();
    assert_eq!(still.status, TicketStatus::Working);

    // Another session marks it done, with its own token.
    let (status, said) = tool_as(
        &port,
        &mine.env["NODUS_TOKEN"],
        &card.node.session_id,
        "mark_ticket_done",
        &args,
    )
    .await;
    assert_eq!(status, 200);
    let (failed, text) = tool_text(&said);
    assert!(!failed, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({ "ok": true, "ticket": "T-1" })
    );
    let moved = board_until(&alice, &project, |b| {
        ticket(b, &added.id).filter(|t| t.rail == review.id)
    })
    .await;
    assert_eq!(moved.status, TicketStatus::Waiting);
    assert_eq!(moved.passed, vec![build.id.clone()]);
    assert_eq!(moved.results.summary.as_deref(), Some("Merged by hand."));
    assert!(
        moved
            .results
            .prs
            .contains(&"https://github.com/acme/shop/pull/12".to_owned()),
        "{:?}",
        moved.results.prs
    );
    // Once more, it isn't on Build any longer.
    let (_, said) = tool_as(
        &port,
        &mine.env["NODUS_TOKEN"],
        &card.node.session_id,
        "mark_ticket_done",
        &args,
    )
    .await;
    assert_eq!(
        tool_text(&said),
        (
            true,
            format!("T-1 isn’t on “{}”. It’s on “{}”.", build.name, review.name)
        )
    );
}

/// SRV-224, SRV-223 (RAIL-072): a need's pull request, which the server
/// asks GitHub about with a token that may only read it, is stacked on
/// until GitHub says it's merged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_need_whose_pull_request_is_merged_isnt_stacked_on() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    // Its session opens #7 on its branch, which GitHub says is merged.
    std::fs::write(world.log().join("pr.nodus-t-1-first-step"), world.github.pr_url(7)).unwrap();
    world
        .github
        .fake()
        .prs
        .push((7, "nodus/t-1-first-step".into(), "MERGED"));

    let build = new_rail(&alice, &project, 0.0).await;
    let first = add_ticket(&alice, &project, &build, "First step", &[]).await;
    // Needed before anything was merged: it stacks on the need's branch.
    let second = add_ticket(&alice, &project, &build, "Second step", &[&first.id]).await;
    let stacked = board_until(&alice, &project, |b| ticket(b, &second.id).and_then(|t| t.worktree)).await;
    assert_eq!(stacked.base, "nodus/t-1-first-step");

    // The first ticket's card learns its pull request is merged.
    let session = session_of(&alice, &project, &first.id).await;
    board_until(&alice, &project, |b| {
        let card = b.cards.iter().find(|c| c.node.session_id == session)?;
        card.node
            .prs()
            .iter()
            .any(|pr| pr.number == 7 && pr.state == Some(PrState::Merged))
            .then_some(())
    })
    .await;
    // 23 RAIL-200, 03 SESS-224: its session's latest step reaches the app
    // with its card, for the rail's working chip, as its pull request does.
    board_until(&alice, &project, |b| {
        let card = b.cards.iter().find(|c| c.node.session_id == session)?;
        let step = card.meta.as_ref()?.steps.last()?;
        (step.tool.as_deref() == Some("Bash") && step.activity.as_deref() == Some("gh pr create --fill")).then_some(())
    })
    .await;
    {
        let fake = world.github.fake();
        let asked = fake.asked.first().expect("GitHub was asked");
        assert_eq!(
            asked["permissions"],
            json!({ "pull_requests": "read", "checks": "read" })
        );
        assert_eq!(asked["variables"]["owner"], "acme");
        assert_eq!(asked["variables"]["name"], "shop");
    }

    // Needed once it's merged: it starts from the default branch.
    let third = add_ticket(&alice, &project, &build, "Third step", &[&first.id]).await;
    let fresh = board_until(&alice, &project, |b| ticket(b, &third.id).and_then(|t| t.worktree)).await;
    assert_eq!(fresh.base, "main");
    assert_eq!(fresh.branch, "nodus/t-3-third-step");
}

/// SRV-230, RAIL-166: a ticket whose account hits its limit moves to
/// another with the pool and keeps working, and nothing pauses; with every
/// account at its limit, every rail pauses until the soonest reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pool_moves_a_limited_ticket_and_pauses_the_rails_when_its_empty() {
    let world = World::new(&[("Alpha", "tok-alpha"), ("Bravo", "tok-bravo")]).await;
    let _host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;

    world.mode("limit-once");
    let first = add_ticket(&alice, &project, &build, "First step", &[]).await;
    let session = session_of(&alice, &project, &first.id).await;
    let before = world.started(&session, 1).await;
    // The pool resumes it on the other account, mid-turn.
    let after = world.started(&session, 2).await;
    assert_ne!(
        before.env["CLAUDE_CODE_OAUTH_TOKEN"],
        after.env["CLAUDE_CODE_OAUTH_TOKEN"]
    );
    assert_eq!(after.args.last().map(String::as_str), Some("Continue."));
    let snapshot = board(&alice, &project).await;
    let moved = ticket(&snapshot, &first.id).unwrap();
    assert_eq!(moved.status, TicketStatus::Working);
    assert_eq!(moved.tries, 1);
    assert!(moved.reason.is_none());
    assert!(rail(&snapshot, &build.id).unwrap().paused.is_none());
    world.go();
    let done = board_until(&alice, &project, |b| {
        ticket(b, &first.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
    assert_eq!(done.tries, 0);
    // The rails sent no `Continue.` of their own: the session started twice.
    assert_eq!(world.starts(&session), 2);

    // The other account hits its limit too: none is free.
    world.mode("limit");
    let second = add_ticket(&alice, &project, &build, "Second step", &[]).await;
    let other = session_of(&alice, &project, &second.id).await;
    let paused = board_until(&alice, &project, |b| {
        rail(b, &build.id)?.paused.filter(|p| p.why == PauseWhy::Limit)
    })
    .await;
    let accounts: Vec<ClaudeAccount> = call(&alice, Request::AccountsList {}).await;
    let soonest = accounts.iter().filter_map(|a| a.resets_at).reduce(f64::min).unwrap();
    assert_eq!(paused.until, Some(soonest));
    let snapshot = board_until(&alice, &project, |b| {
        let card = b.cards.iter().find(|c| c.node.session_id == other)?;
        card.node
            .account_note()
            .filter(|n| n.starts_with("Waiting for a Claude account"))
            .map(|_| b.clone())
    })
    .await;
    let waiting = ticket(&snapshot, &second.id).unwrap();
    assert_eq!(waiting.status, TicketStatus::Working);
    assert!(waiting.reason.is_none());
}

/// SRV-227: restarting `serve` leaves a working ticket working, its session
/// going on in the host, and the new `serve` reads how its turn ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_restarted_mid_ticket_picks_the_ticket_up() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    // A port of its own, so the server comes back where its clients expect.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let bind = format!("127.0.0.1:{port}");
    let server = world.serve_on(&bind);
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;
    world.mode("hold");
    let added = add_ticket(&alice, &project, &build, "First step", &[]).await;
    let session = session_of(&alice, &project, &added.id).await;
    world.started(&session, 1).await;
    alice.close();
    server.stop();

    let server = world.serve_on(&bind);
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    // A few steps go by: it's still working, on its first try.
    tokio::time::sleep(Duration::from_secs(7)).await;
    let still = ticket(&board(&alice, &project).await, &added.id).unwrap();
    assert_eq!((still.status, still.tries), (TicketStatus::Working, 1));
    world.go();
    let done = board_until(&alice, &project, |b| {
        ticket(b, &added.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
    assert_eq!(done.results.summary.as_deref(), Some("Did it"));
    assert_eq!(world.starts(&session), 1);
}

/// SRV-227, SRV-004: Update Server leaves the host on the older version,
/// busy with a member's card that stays open. It speaks this protocol, so
/// the rails' next ticket starts in it all the same. Once it runs nothing
/// it's asked to stop, as before, and the next ticket runs in the new
/// binary's host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_host_of_this_protocol_takes_tickets_and_goes_once_idle() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let mut old_host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;
    // A card of Alice's, open at its prompt, as cards stay.
    let card: SessionCard = call(
        &alice,
        Request::SessionCreate {
            project_id: project.id.clone(),
            opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Mine" })).unwrap(),
        },
    )
    .await;
    let mine = card.node.session_id;
    world.started(&mine, 1).await;
    alice.close();
    server.stop();

    // The updated `serve` meets the host on the older version.
    let proxy = HostProxy::start(&world.proxy_socket(), &world.socket(), Posing::OlderVersion);
    let server = world.serve_with("127.0.0.1:0", &world.proxy_socket());
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let first = add_ticket(&alice, &project, &build, "First step", &[]).await;
    let session = session_of(&alice, &project, &first.id).await;
    world.started(&session, 1).await;
    board_until(&alice, &project, |b| {
        ticket(b, &first.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
    // Alice's card keeps it busy: it isn't asked to stop. Nothing waits
    // for it, so the rail never says it does (RAIL-025).
    assert!(!proxy.heard("shutdown"));
    assert_eq!(
        rail(&board(&alice, &project).await, &build.id)
            .unwrap()
            .waits_for_host(),
        Vec::<String>::new()
    );

    // Its last session ends: it's asked to stop, and goes.
    let _: Value = call(&alice, Request::SessionKill { session_id: mine }).await;
    eventually(|| proxy.heard("shutdown").then_some(())).await;
    old_host.gone();
    // systemd starts the new binary's, which the next ticket runs in.
    proxy.pose(Posing::Itself);
    let _new_host = world.host();
    let second = add_ticket(&alice, &project, &build, "Second step", &[]).await;
    let session = session_of(&alice, &project, &second.id).await;
    world.started(&session, 1).await;
    board_until(&alice, &project, |b| {
        ticket(b, &second.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
}

/// SRV-227: while a host of another protocol is in the way, asked to stop
/// and not gone yet, the rails start nothing: the next ticket waits on its
/// rail, and starts once the new host is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rails_wait_while_a_host_of_another_protocol_is_in_the_way() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let proxy = HostProxy::start(&world.proxy_socket(), &world.socket(), Posing::Itself);
    let server = world.serve_with("127.0.0.1:0", &world.proxy_socket());
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let (bob, _b) = server.connect(BOB_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;

    // The host goes, and one of another protocol is up in its place. Bob
    // opens a card, so `serve` meets it and asks it to stop; it stays.
    proxy.pose(Posing::OtherProtocol);
    proxy.cut();
    let opening = tokio::spawn({
        let project_id = project.id.clone();
        async move {
            let card: SessionCard = call(
                &bob,
                Request::SessionCreate {
                    project_id,
                    opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Bob's" })).unwrap(),
                },
            )
            .await;
            card
        }
    });
    eventually(|| proxy.heard("shutdown").then_some(())).await;

    // A step or two go by: the next ticket waits on its rail.
    let next = add_ticket(&alice, &project, &build, "First step", &[]).await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    let waiting = ticket(&board(&alice, &project).await, &next.id).unwrap();
    assert_eq!(waiting.status, TicketStatus::Waiting);
    assert_eq!(waiting.latest_session(), None);

    // It goes, and the new host is up: the ticket starts there, and so
    // does Bob's card.
    proxy.pose(Posing::Itself);
    proxy.let_go();
    let session = session_of(&alice, &project, &next.id).await;
    world.started(&session, 1).await;
    board_until(&alice, &project, |b| {
        ticket(b, &next.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;
    let card = tokio::time::timeout(WAIT, opening).await.unwrap().unwrap();
    world.started(&card.node.session_id, 1).await;
}

/// SRV-227, RAIL-025, TICKET-020: while a host of another protocol is in
/// the way, a rail records the ready tickets held only by it, so its footer
/// and their cards say they wait for `nodus-host` to restart. Not a ticket
/// that waits for a need, nor one on a paused rail, nor any while the host
/// speaks this protocol. Once it's gone, the record goes and the ticket
/// starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rail_says_when_its_tickets_wait_for_the_host_to_restart() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let proxy = HostProxy::start(&world.proxy_socket(), &world.socket(), Posing::Itself);
    let server = world.serve_with("127.0.0.1:0", &world.proxy_socket());
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let (bob, _b) = server.connect(BOB_TOKEN).await;
    let project = world.shop(&alice).await;
    let build = new_rail(&alice, &project, 0.0).await;
    let review = new_rail(&alice, &project, 700.0).await;
    let _: BoardRail = call(
        &alice,
        Request::RailsChange {
            project_id: project.id.clone(),
            rail_id: review.id.clone(),
            patch: json!({ "paused": true }),
        },
    )
    .await;
    let waits = |b: &BoardSnapshot, r: &BoardRail| rail(b, &r.id).unwrap().waits_for_host();

    // The host speaks this protocol: a ticket starts, and nothing's said.
    let first = add_ticket(&alice, &project, &build, "First step", &[]).await;
    let session = session_of(&alice, &project, &first.id).await;
    world.started(&session, 1).await;
    let done = board_until(&alice, &project, |b| {
        ticket(b, &first.id)
            .filter(|t| t.status == TicketStatus::Done)
            .map(|_| b.clone())
    })
    .await;
    assert!(waits(&done, &build).is_empty());

    // One of another protocol takes its place, and stays when asked to stop.
    proxy.pose(Posing::OtherProtocol);
    proxy.cut();
    let opening = tokio::spawn({
        let project_id = project.id.clone();
        async move {
            let card: SessionCard = call(
                &bob,
                Request::SessionCreate {
                    project_id,
                    opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Bob's" })).unwrap(),
                },
            )
            .await;
            card
        }
    });
    eventually(|| proxy.heard("shutdown").then_some(())).await;

    // The ready ticket is recorded; the one after it, and the paused
    // rail's, wait for more than the host.
    let next = add_ticket(&alice, &project, &build, "Second step", &[]).await;
    let after = add_ticket(&alice, &project, &build, "Third step", &[&next.id]).await;
    let _paused = add_ticket(&alice, &project, &review, "Look at it", &[]).await;
    let held = board_until(&alice, &project, |b| (!waits(b, &build).is_empty()).then(|| b.clone())).await;
    // A step or two more go by, and it's still just that one.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let held_on = board(&alice, &project).await;
    for b in [&held, &held_on] {
        assert_eq!(waits(b, &build), std::slice::from_ref(&next.id));
        assert!(waits(b, &review).is_empty());
        assert_eq!(ticket(b, &next.id).unwrap().status, TicketStatus::Waiting);
        assert_eq!(ticket(b, &next.id).unwrap().latest_session(), None);
    }
    assert_eq!(ticket(&held_on, &after.id).unwrap().status, TicketStatus::Waiting);

    // It goes, and the new host is up: the record goes, the ticket starts.
    proxy.pose(Posing::Itself);
    proxy.let_go();
    let session = session_of(&alice, &project, &next.id).await;
    world.started(&session, 1).await;
    board_until(&alice, &project, |b| waits(b, &build).is_empty().then_some(())).await;
    let card = tokio::time::timeout(WAIT, opening).await.unwrap().unwrap();
    world.started(&card.node.session_id, 1).await;
}

/// SRV-222, RAIL-160: an app sends a server board's rail commands to its
/// server, which records who made what (SRV-228); for a server whose hello
/// doesn't say `rails`, it refuses them itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_refuses_rail_commands_for_a_server_without_rails() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let at = nodus_core::Point { x: 0.0, y: 0.0 };

    // Through the server itself: the call goes there.
    let app = world.app("direct").await;
    let added = app.servers().add(&server.url, ALICE_TOKEN).await.unwrap();
    let info = connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    assert!(info.features.contains(&"rails".to_owned()), "{:?}", info.features);
    let made = app.rails().create(&project.id, Some(at), None).await.unwrap();
    let ticket = app
        .rails()
        .add_ticket(
            &project.id,
            &made.id,
            &nodus_core::NewTicket::from_you("Add the export"),
        )
        .await
        .unwrap();
    let seen = board(&alice, &project).await;
    assert_eq!(rail(&seen, &made.id).unwrap().created_by(), Some("alice"));
    assert_eq!(self::ticket(&seen, &ticket.id).unwrap().created_by(), Some("alice"));

    // Through a front that answers an older server's hello.
    let old = old_hello(&server.url, &[]).await;
    let app = world.app("old").await;
    let added = app.servers().add(&old, ALICE_TOKEN).await.unwrap();
    assert!(connected(&app, &added.id).await.features.is_empty());
    app.servers().link(&added.id, &project.id).await.unwrap();
    let refused = app.rails().create(&project.id, Some(at), None).await.unwrap_err();
    assert_eq!(
        refused.message(),
        "Rails aren’t on server boards yet. Update the server in Settings → Servers."
    );
    let refused = app.rails().remove(&project.id, &made.id).await.unwrap_err();
    assert_eq!(refused.channel, "rails:remove");
    assert!(rail(&board(&alice, &project).await, &made.id).is_some());
}

/// RAIL-193: an app's `rails:draft-rail` on a server's board is drafted
/// and applied on the server, with what it makes recording the member who
/// asked (SRV-228), and its step comes back for the app's history;
/// `rails:restore` puts a rail back there. A server whose hello says
/// `rails` but not `rail-setup` is refused without asking it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_sets_a_rail_up_on_the_server() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let hello = nodus_wire::client::hello(&server.url).await.unwrap();
    assert!(hello.features.iter().any(|f| f == "rail-setup"), "{:?}", hello.features);
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let at = nodus_core::Point { x: 0.0, y: 0.0 };

    let app = world.app("direct").await;
    let added = app.servers().add(&server.url, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let made = app.rails().create(&project.id, Some(at), None).await.unwrap();
    let setup = app
        .rails()
        .draft_rail(&project.id, &made.id, "review each PR, then merge it")
        .await
        .unwrap();
    assert_eq!(setup.rail.id, made.id);
    assert_eq!(
        (setup.rail.name.as_str(), setup.rail.does.as_deref(), setup.rail.pace),
        ("Review", Some("reviews each PR"), 1)
    );
    // 28 CHECK-134: a server that doesn't say `checks` leaves the draft's
    // checks out, so its tickets are done as before.
    assert_eq!(setup.rail.checks, None);
    let merge = setup.made.first().cloned().expect("Merge");
    assert_eq!(merge.name, "Merge");
    assert_eq!(setup.change.rails.len(), 2);
    assert_eq!(setup.change.links.len(), 1);
    let seen = board(&alice, &project).await;
    assert_eq!(rail(&seen, &merge.id).unwrap().created_by(), Some("alice"));
    let link = &seen.links[0];
    assert_eq!(
        (link.from.node.as_deref(), link.to.node.as_deref()),
        (Some(made.id.as_str()), Some(merge.id.as_str()))
    );

    // ⌘Z takes Merge away (`rails:remove`), ⇧⌘Z brings it back.
    app.rails().remove(&project.id, &merge.id).await.unwrap();
    let back = app.rails().restore(&project.id, &merge).await.unwrap();
    assert_eq!((back.id.as_str(), back.name.as_str()), (merge.id.as_str(), "Merge"));
    assert!(rail(&board(&alice, &project).await, &merge.id).is_some());

    // A server that has rails but doesn't set them up.
    let old = old_hello(&server.url, &["rails", "coordinators"]).await;
    let app = world.app("old").await;
    let added = app.servers().add(&old, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let refused = app
        .rails()
        .draft_rail(&project.id, &made.id, "merge them")
        .await
        .unwrap_err();
    assert_eq!(
        (refused.channel, refused.message()),
        (
            "rails:draft-rail",
            "This server can’t set rails up yet. Update the server in Settings → Servers."
        )
    );
    let refused = app.rails().restore(&project.id, &merge).await.unwrap_err();
    assert_eq!(refused.channel, "rails:restore");
}

/// 28 CHECK-131, CHECK-133, CHECK-134: `Add checks` and `Change them…` on
/// a server's board go to the server once its hello says `checks`: Claude
/// runs there and the checks land on its board, the step coming back for
/// the member's history. A server whose hello says `rails` but not
/// `checks` is refused without asking it, as is every server today.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_asks_claude_for_a_rails_checks_on_the_server() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let hello = nodus_wire::client::hello(&server.url).await.unwrap();
    assert!(!hello.features.iter().any(|f| f == "checks"), "{:?}", hello.features);
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let at = nodus_core::Point { x: 0.0, y: 0.0 };

    // Today's server: refused, without asking it.
    let app = world.app("today").await;
    let added = app.servers().add(&server.url, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let made = app.rails().create(&project.id, Some(at), None).await.unwrap();
    let refused = app.rails().draft_checks(&project.id, &made.id).await.unwrap_err();
    let words = "This server can’t run checks yet. Update the server in Settings → Servers.";
    assert_eq!((refused.channel, refused.message()), ("rails:draft-checks", words));
    let refused = app
        .rails()
        .change_checks(&project.id, &made.id, "lint too", true)
        .await
        .unwrap_err();
    assert_eq!((refused.channel, refused.message()), ("rails:change-checks", words));
    assert_eq!(rail(&board(&alice, &project).await, &made.id).unwrap().checks, None);

    // A server that says `checks`: chosen and applied there.
    let front = old_hello(&server.url, &["rails", "coordinators", "rail-setup", "checks"]).await;
    let app = world.app("later").await;
    let added = app.servers().add(&front, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let set = app.rails().draft_checks(&project.id, &made.id).await.unwrap();
    let checks = set.rail.checks.clone().expect("its checks");
    assert_eq!(
        (checks.list[0].text.as_str(), checks.before.as_deref(), checks.ci),
        ("npm test", Some("npm ci"), true)
    );
    assert_eq!(set.change.rails.len(), 1, "the step, for Alice's history");
    let seen = rail(&board(&alice, &project).await, &made.id).unwrap();
    assert_eq!(seen.checks, set.rail.checks);
    let set = app
        .rails()
        .change_checks(&project.id, &made.id, "lint too", false)
        .await
        .unwrap();
    let lines: Vec<&str> = set
        .rail
        .checks
        .as_ref()
        .unwrap()
        .list
        .iter()
        .map(|c| c.text.as_str())
        .collect();
    assert_eq!(lines, ["npm test", "npm run lint"]);
    assert_eq!(set.rail.checks.as_ref().unwrap().list[0].id, checks.list[0].id);
    let refused = app
        .rails()
        .change_checks(&project.id, &made.id, " ", true)
        .await
        .unwrap_err();
    assert_eq!(refused.message(), "Say what to check");
}

/// The prompts of the guessing runs the stand-in saw on the server
/// (RAIL-180), oldest first.
fn guessed(world: &World) -> Vec<String> {
    let all = std::fs::read_to_string(world.log().join("guessed")).unwrap_or_default();
    all.split("\n--\n")
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// RAIL-193: an app's `rails:suggest` on a server's board is guessed on
/// the server and kept in its memory, so every member's app gets the same
/// guesses from one run (RAIL-181), for a rail's own lane and for the rail
/// after it. A server whose hello says `rails` but not `rail-setup` is
/// refused without asking it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn members_get_the_servers_guesses_for_a_rail() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let server = world.serve();
    let (alice, _a) = server.connect(ALICE_TOKEN).await;
    let project = world.shop(&alice).await;
    let at = nodus_core::Point { x: 0.0, y: 0.0 };

    let app = world.app("alice").await;
    let added = app.servers().add(&server.url, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let made = app.rails().create(&project.id, Some(at), None).await.unwrap();
    let own = app.rails().suggest(&project.id, &made.id, false).await.unwrap();
    let labels: Vec<&str> = own.guesses.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, ["Review the PRs", "Release", "Fix CI"]);
    assert_eq!(own.guesses[1].sentence, "Tag a release once a week.");
    let next = app.rails().suggest(&project.id, &made.id, true).await.unwrap();
    assert_eq!(next, own);
    let prompts = guessed(&world);
    assert_eq!(prompts.len(), 2);
    assert_eq!(
        prompts[0],
        "Guess what the new rail “Rail” could do.\n\nThe board has no other rails."
    );
    assert_eq!(
        prompts[1],
        "Guess the rail that comes after “Rail”: its finished tickets go on to it.\n\nThe board’s rails:\n- Rail: a fresh session for each ticket, 2 at a time, simple."
    );

    // Bob's app gets them from the server's memory, with no run.
    let bobs = world.app("bob").await;
    let added = bobs.servers().add(&server.url, BOB_TOKEN).await.unwrap();
    connected(&bobs, &added.id).await;
    bobs.servers().link(&added.id, &project.id).await.unwrap();
    assert_eq!(bobs.rails().suggest(&project.id, &made.id, false).await.unwrap(), own);
    assert_eq!(bobs.rails().suggest(&project.id, &made.id, true).await.unwrap(), next);
    assert_eq!(guessed(&world).len(), 2);
    let gone = bobs.rails().suggest(&project.id, "gone", false).await.unwrap_err();
    assert_eq!((gone.channel, gone.message()), ("rails:suggest", "That rail is gone"));

    // A server that has rails but doesn't set them up.
    let old = old_hello(&server.url, &["rails", "coordinators"]).await;
    let app = world.app("old").await;
    let added = app.servers().add(&old, ALICE_TOKEN).await.unwrap();
    connected(&app, &added.id).await;
    app.servers().link(&added.id, &project.id).await.unwrap();
    let refused = app.rails().suggest(&project.id, &made.id, false).await.unwrap_err();
    assert_eq!(
        (refused.channel, refused.message()),
        (
            "rails:suggest",
            "This server can’t set rails up yet. Update the server in Settings → Servers."
        )
    );
    assert_eq!(guessed(&world).len(), 2);
}

/// The server as the app shows it, once the app is connected to it.
async fn connected(app: &Nodus, server_id: &str) -> ServerInfo {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let info = app.servers().status(server_id).unwrap();
        if info.state == ServerState::Connected {
            return info;
        }
        assert!(tokio::time::Instant::now() < deadline, "never connected: {info:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A front for `upstream` that answers `GET /api/hello` as a server from
/// before would, saying only `features` (none: from before rails), and
/// passes everything else on.
async fn old_hello(upstream: &str, features: &[&str]) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = upstream.trim_start_matches("http://").to_owned();
    let hello = nodus_wire::client::hello(&format!("http://{upstream}")).await.unwrap();
    let mut body = json!({
        "name": hello.name, "version": hello.version, "protocol": hello.protocol, "needsSetup": false
    });
    if !features.is_empty() {
        body["features"] = json!(features);
    }
    let body = body.to_string();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                continue;
            };
            let (upstream, body) = (upstream.clone(), body.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                if head.starts_with(b"GET /api/hello") {
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                    return;
                }
                let Ok(mut there) = tokio::net::TcpStream::connect(&upstream).await else {
                    return;
                };
                if there.write_all(&head).await.is_ok() {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut there).await;
                }
            });
        }
    });
    url
}

/// The live recipe (T-64), run by hand: `cargo test -p nodus-server --test
/// rails live_server_for_apps -- --ignored --nocapture`. The world above
/// on `127.0.0.1:$NODUS_LIVE_PORT` (7461 by default), with `acme/shop`
/// added and the stand-in in `push` mode, taking 8 s a ticket. It prints
/// the server's address and Alice's and Bob's device tokens for the app
/// (the driver's `connect`). Once a rail is on the board, Bob adds a
/// paused `Review` rail beside it with an arrow from it, so a ticket done
/// there moves on. It stops when `<world>/stop` appears, or after 30
/// minutes, and says which pull requests the fake GitHub got.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the live recipe: run by hand, for the app to connect to"]
async fn live_server_for_apps() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    world.mode("push");
    std::fs::write(world.log().join("delay"), "8").unwrap();
    let _host = world.host();
    let port = std::env::var("NODUS_LIVE_PORT").unwrap_or_else(|_| "7461".into());
    let server = world.serve_on(&format!("127.0.0.1:{port}"));
    let (bob, _b) = server.connect(BOB_TOKEN).await;
    let project = world.shop(&bob).await;
    say(&format!(
        "LIVE url={} alice={ALICE_TOKEN} bob={BOB_TOKEN} project={} world={}",
        server.url,
        project.name,
        world.root().display()
    ));
    let stop = world.root().join("stop");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30 * 60);
    let mut review: Option<BoardRail> = None;
    while !stop.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if review.is_some() {
            continue;
        }
        let snapshot = board(&bob, &project).await;
        let Some(first) = snapshot.rails.first().cloned() else {
            continue;
        };
        tokio::time::sleep(Duration::from_secs(3)).await;
        let made = new_rail(&bob, &project, first.x + first.w + 160.0).await;
        let _: Value = call(
            &bob,
            Request::RailsChange {
                project_id: project.id.clone(),
                rail_id: made.id.clone(),
                patch: json!({ "name": "Review", "paused": true, "y": first.y }),
            },
        )
        .await;
        let link: nodus_domain::BoardLink = serde_json::from_value(json!({
            "id": "live-arrow", "from": { "node": first.id }, "to": { "node": made.id },
            "color": "graphite", "createdAt": 1
        }))
        .unwrap();
        let _: Value = call(
            &bob,
            Request::BoardSaveLinks {
                project_id: project.id.clone(),
                links: vec![link],
            },
        )
        .await;
        say(&format!("LIVE review={}", made.id));
        review = Some(made);
    }
    let prs = format!("LIVE prs={:?}", world.github.fake().prs);
    say(&prs);
}

/// SRV-227's wait, live (T-171), run by hand: `cargo test -p nodus-server
/// --test rails live_server_with_a_host_in_the_way -- --ignored
/// --nocapture`. A server on `127.0.0.1:$NODUS_LIVE_PORT` (7462 by
/// default) that meets its host through a [`HostProxy`], with `acme/shop`
/// and a `Building` rail whose first ticket is done. Then a host of another
/// protocol takes the host's place and stays when asked to stop, and two
/// tickets wait: one held only by it, the next for that one. It prints what
/// `live_server_for_apps` prints. Once `<world>/let-go` appears, that host
/// goes and the new one is up; it stops when `<world>/stop` appears, or
/// after 30 minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "the live recipe: run by hand, for the app to connect to"]
async fn live_server_with_a_host_in_the_way() {
    let world = World::new(&[("Alpha", "tok-alpha")]).await;
    let _host = world.host();
    let proxy = HostProxy::start(&world.proxy_socket(), &world.socket(), Posing::Itself);
    let port = std::env::var("NODUS_LIVE_PORT").unwrap_or_else(|_| "7462".into());
    let server = world.serve_with(&format!("127.0.0.1:{port}"), &world.proxy_socket());
    let (bob, _b) = server.connect(BOB_TOKEN).await;
    let (opener, _o) = server.connect(BOB_TOKEN).await;
    let project = world.shop(&bob).await;
    let build = new_rail(&bob, &project, 0.0).await;
    let _: Value = call(
        &bob,
        Request::RailsChange {
            project_id: project.id.clone(),
            rail_id: build.id.clone(),
            patch: json!({ "name": "Building" }),
        },
    )
    .await;
    let first = add_ticket(&bob, &project, &build, "Add the orders page", &[]).await;
    board_until(&bob, &project, |b| {
        ticket(b, &first.id).filter(|t| t.status == TicketStatus::Done)
    })
    .await;

    proxy.pose(Posing::OtherProtocol);
    proxy.cut();
    let _opening = tokio::spawn({
        let project_id = project.id.clone();
        async move {
            let _: SessionCard = call(
                &opener,
                Request::SessionCreate {
                    project_id,
                    opts: serde_json::from_value(json!({ "x": 0, "y": 900, "name": "Bob's" })).unwrap(),
                },
            )
            .await;
        }
    });
    eventually(|| proxy.heard("shutdown").then_some(())).await;
    let next = add_ticket(&bob, &project, &build, "Export orders as CSV", &[]).await;
    let _after = add_ticket(&bob, &project, &build, "Email the export nightly", &[&next.id]).await;
    board_until(&bob, &project, |b| {
        (!rail(b, &build.id)?.waits_for_host().is_empty()).then_some(())
    })
    .await;
    say(&format!(
        "LIVE url={} alice={ALICE_TOKEN} bob={BOB_TOKEN} project={} world={}",
        server.url,
        project.name,
        world.root().display()
    ));
    let stop = world.root().join("stop");
    let let_go = world.root().join("let-go");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30 * 60);
    let mut gone = false;
    while !stop.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !gone && let_go.exists() {
            proxy.pose(Posing::Itself);
            proxy.let_go();
            say("LIVE let go");
            gone = true;
        }
    }
}

/// A line for whoever runs the live recipe.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}
