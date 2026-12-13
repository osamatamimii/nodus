//! Targets, recents and the default project, over synthetic state.

use std::collections::HashMap;

use nodus_domain::CaptureReceipt;
use serde_json::{Value, json};

use super::*;

/// Sessions as the test says they are.
#[derive(Default)]
pub(crate) struct FakeSessions {
    pub live: HashSet<String>,
    pub status: HashMap<String, SessionStatus>,
    /// Transcript title and last activity, by session id.
    pub meta: HashMap<String, (String, f64)>,
    /// Server boards' last snapshots, by project id.
    pub server_boards: HashMap<String, ServerBoard>,
    /// Servers as their connections have them, by id.
    pub servers: HashMap<String, ServerInfo>,
}

impl CaptureSessions for FakeSessions {
    fn is_live(&self, session_id: &str) -> bool {
        self.live.contains(session_id)
    }

    fn status(&self, session_id: &str) -> SessionStatus {
        self.status.get(session_id).copied().unwrap_or(SessionStatus::Done)
    }

    fn meta(&self, repo_path: &str, session_id: &str) -> Option<SessionMeta> {
        let (title, updated_at) = self.meta.get(session_id)?;
        Some(SessionMeta {
            session_id: session_id.into(),
            title: title.clone(),
            first_prompt: None,
            last_prompt: None,
            last_assistant_text: None,
            git_branch: None,
            message_count: 1,
            created_at: 0.0,
            updated_at: *updated_at,
            transcript_path: format!("{repo_path}/{session_id}.jsonl"),
            steps: Vec::new(),
        })
    }

    fn server_board(&self, project_id: &str) -> Option<ServerBoard> {
        self.server_boards.get(project_id).cloned()
    }

    fn server(&self, record: &ServerRecord) -> Option<ServerInfo> {
        self.servers.get(&record.id).cloned()
    }
}

fn into_map(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

pub(crate) fn project(id: &str, name: &str, extra: Value) -> Value {
    let mut p =
        json!({ "id": id, "name": name, "repoPath": format!("~/code/{name}"), "color": "blue", "createdAt": 1 });
    p.as_object_mut().unwrap().extend(into_map(extra));
    p
}

pub(crate) fn node(id: &str, extra: Value) -> Value {
    let mut n = json!({ "sessionId": id, "x": 0, "y": 0, "archived": false, "createdAt": 100 });
    n.as_object_mut().unwrap().extend(into_map(extra));
    n
}

/// A server board's card, as its server gives it.
pub(crate) fn card(id: &str, extra: Value) -> SessionCard {
    let mut c = node(id, json!({ "status": "done", "live": false }));
    c.as_object_mut().unwrap().extend(into_map(extra));
    serde_json::from_value(c).unwrap()
}

pub(crate) fn board(nodes: &[Value], extra: Value) -> Value {
    let mut b = json!({
        "nodes": nodes.iter().map(|n| (n["sessionId"].as_str().unwrap().to_owned(), n.clone())).collect::<serde_json::Map<_, _>>(),
        "archive": { "x": 0, "y": 0, "w": 1928, "h": 320 },
    });
    b.as_object_mut().unwrap().extend(into_map(extra));
    b
}

pub(crate) fn state(raw: Value) -> State {
    State::from_json(raw).unwrap()
}

fn record(kind: &str, project: &str, title: &str, at: f64, id_field: Option<(&str, &str)>) -> Value {
    let mut r =
        json!({ "id": format!("r-{title}"), "kind": kind, "projectId": project, "title": title, "createdAt": at });
    if let Some((field, id)) = id_field {
        r[field] = json!(id);
    }
    r
}

/// CAP-148: what passes the session check, and the titles it goes by.
#[test]
fn checks_sessions_and_names_them() {
    let s = state(json!({
        "projects": [project("p", "store", json!({}))],
        "boards": { "p": board(&[
            node("named", json!({ "title": "Mine" })),
            node("meta", json!({ "title": "" })),
            node("captured", json!({})),
            node("bare", json!({})),
            node("archived", json!({ "archived": true })),
            node("terminal", json!({ "kind": "terminal" })),
            node("run", json!({ "runOf": "a1" })),
            node("brain", json!({ "viewOf": "v1" })),
            node("emptyrun", json!({ "runOf": "" })),
            node("inside", json!({ "inside": true })),
            node("ticket", json!({ "rail": "r1", "ticket": "t1" })),
        ], json!({})) },
        "captures": [
            record("note", "p", "Not a session", 1.0, Some(("sessionId", "captured"))),
            record("session", "p", "From the panel", 1.0, Some(("sessionId", "captured"))),
        ],
    }));
    let mut sessions = FakeSessions::default();
    sessions
        .meta
        .insert("meta".into(), ("From the transcript".into(), 500.0));
    sessions.meta.insert("named".into(), ("Ignored".into(), 700.0));
    sessions.live.insert("named".into());
    sessions.status.insert("named".into(), SessionStatus::Working);
    let info = |id: &str| session_info(&s, "p", id, &sessions);

    let named = info("named").unwrap();
    assert_eq!(
        (named.title.as_str(), named.status, named.live, named.updated_at),
        ("Mine", SessionStatus::Working, true, 700.0)
    );
    assert_eq!(info("meta").unwrap().title, "From the transcript");
    assert_eq!(info("captured").unwrap().title, "From the panel");
    let bare = info("bare").unwrap();
    assert_eq!(
        (bare.title.as_str(), bare.updated_at, bare.live),
        ("Untitled session", 100.0, false)
    );
    // An empty runOf isn't a run.
    assert!(info("emptyrun").is_some());
    // COORD-004, RAIL-140: off the board, a session isn't a target.
    for gone in ["archived", "terminal", "run", "brain", "inside", "ticket", "missing"] {
        assert_eq!(info(gone), None, "{gone}");
    }
    assert_eq!(session_info(&s, "nope", "named", &sessions), None);
}

/// CAP-149: projects in order without the archived ones, sessions by last
/// activity (stable), recents, default.
#[test]
fn lists_the_targets() {
    let s = state(json!({
        "projects": [
            project("p1", "one", json!({ "color": "green" })),
            project("old", "old", json!({ "archived": true })),
            project("p2", "two", json!({})),
            project("p3", "three", json!({})),
        ],
        "boards": {
            "p1": board(&[node("a", json!({ "createdAt": 5 })), node("b", json!({ "createdAt": 9 }))], json!({})),
            "old": board(&[node("z", json!({ "createdAt": 99 }))], json!({})),
            "p2": board(&[node("c", json!({ "createdAt": 5 }))], json!({})),
        },
    }));
    let sessions = FakeSessions::default();
    let t = targets(&s, None, &sessions);
    assert_eq!(
        t.projects,
        vec![
            CaptureProject {
                id: "p1".into(),
                name: "one".into(),
                color: nodus_domain::FolderColor::Green,
                server: None,
            },
            CaptureProject {
                id: "p2".into(),
                name: "two".into(),
                color: nodus_domain::FolderColor::Blue,
                server: None,
            },
            CaptureProject {
                id: "p3".into(),
                name: "three".into(),
                color: nodus_domain::FolderColor::Blue,
                server: None,
            },
        ]
    );
    let ids: Vec<&str> = t.sessions.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(ids, ["b", "a", "c"]);
    assert_eq!(t.default_project_id.as_deref(), Some("p1"));
    assert_eq!(missing_boards(&s), ["p3"]);
    // The JSON the window reads.
    let json = nodus_domain::json::to_string(&t).unwrap();
    assert!(json.starts_with(r#"{"projects":[{"id":"p1","name":"one","color":"green"}"#));
    assert!(json.ends_with(r#""recents":[],"defaultProjectId":"p1"}"#));
}

/// CAP-150, CAP-169: what each record resolves to, if anything.
#[test]
fn resolves_records_to_recents() {
    let s = state(json!({
        "projects": [project("p", "store", json!({})), project("old", "old", json!({ "archived": true }))],
        "boards": {
            "p": board(&[node("s1", json!({}))], json!({
                "notes": { "n1": { "id": "n1", "text": "x", "color": "yellow", "x": 0, "y": 0, "createdAt": 1 } },
                "views": {
                    "v1": { "id": "v1", "title": "New view", "description": "d", "x": 0, "y": 0, "version": 0, "createdAt": 1, "updatedAt": 1 },
                    "v2": { "id": "v2", "title": "Orders", "description": "d", "x": 0, "y": 0, "version": 0, "createdAt": 1, "updatedAt": 1 },
                },
            })),
            "old": board(&[node("s2", json!({}))], json!({})),
            "noproject": board(&[], json!({})),
        },
        "captures": [
            record("session", "p", "Typed", 10.0, Some(("sessionId", "s1"))),
            record("into", "p", "Into it", 9.0, Some(("sessionId", "s1"))),
            record("session", "p", "Gone", 8.0, Some(("sessionId", "gone"))),
            record("note", "p", "A note", 7.0, Some(("noteId", "n1"))),
            record("note", "p", "Removed note", 6.0, Some(("noteId", "n9"))),
            record("view", "p", "Asked for a view", 5.0, Some(("viewId", "v1"))),
            record("view", "p", "Asked for orders", 4.0, Some(("viewId", "v2"))),
            record("session", "old", "Archived project", 3.0, Some(("sessionId", "s2"))),
            record("note", "noproject", "Orphan", 2.0, Some(("noteId", "n1"))),
            record("note", "nowhere", "No board", 1.0, Some(("noteId", "n1"))),
            record("session", "p", "No id", 0.0, None),
        ],
    }));
    let mut sessions = FakeSessions::default();
    sessions.meta.insert("s1".into(), ("Claude's title".into(), 50.0));
    sessions.status.insert("s1".into(), SessionStatus::Waiting);
    let recents = targets(&s, None, &sessions).recents;
    let seen: Vec<(&str, &str)> = recents.iter().map(|r| (r.id.as_str(), r.title.as_str())).collect();
    assert_eq!(
        seen,
        [
            ("r-Typed", "Claude's title"),
            ("r-Into it", "Claude's title"),
            ("r-A note", "A note"),
            ("r-Asked for a view", "Asked for a view"),
            ("r-Asked for orders", "Orders"),
            // Untitled, so it goes by what was captured.
            ("r-Archived project", "Archived project"),
        ]
    );
    assert_eq!(recents[0].status, Some(SessionStatus::Waiting));
    assert_eq!(recents[0].session_id.as_deref(), Some("s1"));
    assert_eq!((recents[2].note_id.as_deref(), recents[2].status), (Some("n1"), None));
    assert_eq!(recents[4].view_id.as_deref(), Some("v2"));
    // Records that don't resolve stay in the file (CAP-156).
    assert_eq!(s.captures.as_ref().unwrap().len(), 11);
}

fn default_of(raw: Value, last_board: Option<&str>) -> Option<String> {
    let s = state(raw);
    let ids: HashSet<&str> = s
        .projects
        .iter()
        .filter(|p| p.archived != Some(true))
        .map(|p| p.id.as_str())
        .collect();
    default_project(&s, &ids, last_board)
}

/// CAP-151
#[test]
fn picks_the_default_project() {
    let projects = json!([
        project("a", "a", json!({ "openedAt": 100 })),
        project("b", "b", json!({ "openedAt": 300 })),
        project("c", "c", json!({ "openedAt": 300 })),
        project("x", "x", json!({ "archived": true, "openedAt": 900 })),
    ]);
    // Opened most recently; ties keep state.json's order.
    assert_eq!(default_of(json!({ "projects": projects }), None).as_deref(), Some("b"));
    // A capture after the last opening wins.
    let captured = |at: f64, project: &str| json!({ "projects": projects, "captures": [record("note", "x", "archived", 999.0, None), record("note", project, "t", at, None)] });
    assert_eq!(default_of(captured(301.0, "a"), None).as_deref(), Some("a"));
    // One before it doesn't; then the board opened this run, unless archived.
    assert_eq!(default_of(captured(300.0, "a"), None).as_deref(), Some("b"));
    assert_eq!(default_of(captured(300.0, "a"), Some("c")).as_deref(), Some("c"));
    assert_eq!(default_of(captured(300.0, "a"), Some("x")).as_deref(), Some("b"));
    // With no openedAt anywhere, the capture's project, else the first project.
    let plain = json!([project("a", "a", json!({})), project("b", "b", json!({}))]);
    assert_eq!(
        default_of(
            json!({ "projects": plain, "captures": [record("note", "b", "t", 1.0, None)] }),
            None
        )
        .as_deref(),
        Some("b")
    );
    assert_eq!(default_of(json!({ "projects": plain }), None).as_deref(), Some("a"));
    assert_eq!(
        default_of(json!({ "projects": plain }), Some("b")).as_deref(),
        Some("b")
    );
    assert_eq!(default_of(json!({}), Some("b")), None);
}

/// CAP-155: newest first, 20 at most, written in 0.9.4's field order.
#[test]
fn remembers_captures() {
    let mut s = state(json!({}));
    for i in 0..22 {
        let receipt = CaptureReceipt {
            kind: CaptureKind::Note,
            project_id: "p".into(),
            project_name: "store".into(),
            title: format!("t{i}"),
            session_id: None,
            note_id: Some(format!("n{i}")),
            view_id: None,
        };
        remember(&mut s, &receipt, format!("id{i}"), 1_800_000_000_000.0 + f64::from(i));
    }
    let records = s.captures.as_ref().unwrap();
    assert_eq!(records.len(), 20);
    assert_eq!(records[0].title, "t21");
    assert_eq!(records[19].title, "t2");
    assert_eq!(
        nodus_domain::json::to_string(&records[0]).unwrap(),
        r#"{"id":"id21","kind":"note","projectId":"p","title":"t21","createdAt":1800000000021,"noteId":"n21"}"#
    );
}

/// A server as its connection has it: `state`, and its hello's features.
pub(crate) fn server_info(id: &str, name: &str, state: &str, features: &[&str]) -> ServerInfo {
    serde_json::from_value(json!({
        "id": id, "url": "http://127.0.0.1:7465", "name": name, "state": state,
        "version": (state == "connected").then_some("1.0.58"), "features": features,
    }))
    .unwrap()
}

/// CAP-178: server projects are listed with the local ones, in state.json's
/// order, each with its server marked: connected or not, taking attachments
/// or not; their sessions are their boards' last snapshots', through the
/// session check.
#[test]
fn cap_178_lists_server_projects_with_their_servers_marked() {
    let s = state(json!({
        "projects": [
            project("p1", "one", json!({})),
            project("s1", "shop", json!({ "server": "srv1", "repoPath": "" })),
            project("s2", "docs", json!({ "server": "srv2", "repoPath": "" })),
            project("s3", "ops", json!({ "server": "srv3", "repoPath": "" })),
            project("s4", "old", json!({ "server": "removed", "repoPath": "" })),
            project("s5", "shelved", json!({ "server": "srv1", "repoPath": "", "archived": true })),
        ],
        "servers": [
            { "id": "srv1", "url": "http://127.0.0.1:7465", "name": "Team" },
            { "id": "srv2", "url": "http://127.0.0.1:7466", "name": "Before" },
            { "id": "srv3", "url": "http://127.0.0.1:7467", "name": "Away" },
        ],
        "boards": { "p1": board(&[node("a", json!({ "createdAt": 5 }))], json!({})) },
        "captures": [record("session", "s1", "From the panel", 1.0, Some(("sessionId", "fresh")))],
    }));
    let mut sessions = FakeSessions::default();
    sessions.servers.insert(
        "srv1".into(),
        server_info("srv1", "Team", "connected", &["rails", "attachments"]),
    );
    sessions
        .servers
        .insert("srv2".into(), server_info("srv2", "Before", "connected", &["rails"]));
    sessions
        .servers
        .insert("srv3".into(), server_info("srv3", "Away", "offline", &["attachments"]));
    sessions.server_boards.insert(
        "s1".into(),
        ServerBoard {
            cards: vec![
                card(
                    "t1",
                    json!({ "title": "Cart totals", "createdAt": 9, "status": "working", "live": true }),
                ),
                card("fresh", json!({ "createdAt": 7 })),
                card("shell", json!({ "kind": "terminal", "createdAt": 8 })),
                card("old", json!({ "archived": true, "createdAt": 8 })),
                card("brain", json!({ "viewOf": "v1", "createdAt": 8 })),
            ],
            ..ServerBoard::default()
        },
    );
    let t = targets(&s, Some("s1"), &sessions);
    let marks: Vec<(&str, Option<&CaptureServer>)> =
        t.projects.iter().map(|p| (p.id.as_str(), p.server.as_ref())).collect();
    let server = |name: &str, online: bool, attachments: bool| CaptureServer {
        name: name.into(),
        online,
        attachments,
    };
    assert_eq!(
        marks,
        [
            ("p1", None),
            ("s1", Some(&server("Team", true, true))),
            ("s2", Some(&server("Before", true, false))),
            ("s3", Some(&server("Away", false, true))),
            ("s4", Some(&server("", false, false))),
        ]
    );
    let listed: Vec<(&str, &str, &str, SessionStatus, bool)> = t
        .sessions
        .iter()
        .map(|s| {
            (
                s.project_id.as_str(),
                s.session_id.as_str(),
                s.title.as_str(),
                s.status,
                s.live,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("s1", "t1", "Cart totals", SessionStatus::Working, true),
            ("s1", "fresh", "From the panel", SessionStatus::Done, false),
            ("p1", "a", "Untitled session", SessionStatus::Done, false),
        ]
    );
    // CAP-148 on a server card, for into.
    assert_eq!(session_info(&s, "s1", "t1", &sessions).unwrap().title, "Cart totals");
    assert!(session_info(&s, "s1", "shell", &sessions).is_none());
    assert!(session_info(&s, "s1", "nope", &sessions).is_none());
    // The last board opened can be a server project's (CAP-151).
    assert_eq!(t.default_project_id.as_deref(), Some("s1"));
    // No board is made here for a server project.
    assert!(missing_boards(&s).is_empty());
    let json = nodus_domain::json::to_string(&t).unwrap();
    assert!(
        json.contains(
            r#"{"id":"s1","name":"shop","color":"blue","server":{"name":"Team","online":true,"attachments":true}}"#
        ),
        "{json}"
    );
}

/// A note on a server board's snapshot.
fn note(id: &str) -> BoardNote {
    serde_json::from_value(json!({ "id": id, "text": "x", "color": "yellow", "x": 0, "y": 0, "createdAt": 1 })).unwrap()
}

/// A view on a server board's snapshot.
fn view(id: &str, title: &str) -> BoardView {
    serde_json::from_value(json!({
        "id": id, "title": title, "description": "d", "x": 0, "y": 0, "version": 0, "createdAt": 1, "updatedAt": 1,
    }))
    .unwrap()
}

/// The panel's recents, as (record id, title).
fn recents(s: &State, sessions: &FakeSessions) -> Vec<(String, String)> {
    targets(s, None, sessions)
        .recents
        .into_iter()
        .map(|r| (r.id, r.title))
        .collect()
}

/// CAP-150 on server projects: a capture sent to one resolves on its
/// board's last snapshot while the project is linked, archived included,
/// with its session's status as the server last said; one on a board not
/// read yet waits for it, and an unlinked project's are dropped.
#[test]
fn cap_150_a_server_projects_captures_resolve_while_it_is_linked() {
    let raw = json!({
        "projects": [
            project("p", "store", json!({})),
            project("s", "shop", json!({ "server": "srv1", "repoPath": "" })),
            project("old", "shelf", json!({ "server": "srv1", "repoPath": "", "archived": true })),
            project("new", "docs", json!({ "server": "srv1", "repoPath": "" })),
        ],
        "servers": [{ "id": "srv1", "url": "http://127.0.0.1:7465", "name": "Team" }],
        "boards": { "p": board(&[node("l1", json!({}))], json!({})) },
        "captures": [
            record("session", "s", "Fix the cart", 10.0, Some(("sessionId", "t1"))),
            record("into", "s", "And its tests", 9.0, Some(("sessionId", "t1"))),
            record("session", "s", "Stopped since", 8.0, Some(("sessionId", "gone"))),
            record("note", "s", "Ask about VAT", 7.0, Some(("noteId", "n1"))),
            record("note", "s", "Taken off", 6.0, Some(("noteId", "n9"))),
            record("view", "s", "Orders today", 5.0, Some(("viewId", "v1"))),
            record("view", "s", "Stock", 4.0, Some(("viewId", "v2"))),
            record("session", "old", "On the shelf", 3.0, Some(("sessionId", "o1"))),
            record("session", "new", "Not read yet", 2.0, Some(("sessionId", "d1"))),
            record("session", "p", "Here", 1.0, Some(("sessionId", "l1"))),
        ],
    });
    let mut sessions = FakeSessions::default();
    sessions.server_boards.insert(
        "s".into(),
        ServerBoard {
            cards: vec![card(
                "t1",
                json!({ "title": "Cart totals", "status": "working", "live": true }),
            )],
            notes: vec![note("n1")],
            views: vec![view("v1", "New view"), view("v2", "Stock levels")],
        },
    );
    sessions.server_boards.insert(
        "old".into(),
        ServerBoard {
            cards: vec![card("o1", json!({}))],
            ..ServerBoard::default()
        },
    );
    let s = state(raw.clone());
    let t = targets(&s, None, &sessions);
    let seen: Vec<(&str, &str, &str)> = t
        .recents
        .iter()
        .map(|r| (r.id.as_str(), r.project_id.as_str(), r.title.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("r-Fix the cart", "s", "Cart totals"),
            ("r-And its tests", "s", "Cart totals"),
            ("r-Ask about VAT", "s", "Ask about VAT"),
            ("r-Orders today", "s", "Orders today"),
            ("r-Stock", "s", "Stock levels"),
            // Untitled, so it goes by what was captured.
            ("r-On the shelf", "old", "On the shelf"),
            ("r-Here", "p", "Here"),
        ]
    );
    assert_eq!(
        (t.recents[0].session_id.as_deref(), t.recents[0].status),
        (Some("t1"), Some(SessionStatus::Working))
    );
    assert_eq!(t.recents[2].note_id.as_deref(), Some("n1"));
    assert_eq!(t.recents[4].view_id.as_deref(), Some("v2"));

    // Once its board is read, `docs`'s capture resolves too.
    sessions.server_boards.insert(
        "new".into(),
        ServerBoard {
            cards: vec![card("d1", json!({ "title": "Docs search" }))],
            ..ServerBoard::default()
        },
    );
    assert!(recents(&s, &sessions).contains(&("r-Not read yet".into(), "Docs search".into())));

    // `shop` unlinked (servers:unlink): out of the grid, so its captures
    // drop, even before its snapshot is forgotten. The records stay in the
    // file (CAP-156).
    let mut unlinked = raw.clone();
    unlinked["projects"].as_array_mut().unwrap().remove(1);
    let u = state(unlinked);
    let ids: Vec<String> = recents(&u, &sessions).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["r-On the shelf", "r-Not read yet", "r-Here"]);
    assert_eq!(u.captures.as_ref().unwrap().len(), 10);

    // Its server removed (servers:remove): every one of its projects goes,
    // and their snapshots with them.
    let mut removed = raw;
    removed["servers"] = json!([]);
    removed["projects"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["server"].is_null());
    sessions.server_boards.clear();
    let ids: Vec<String> = recents(&state(removed), &sessions)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(ids, ["r-Here"]);
}
