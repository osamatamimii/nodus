//! The handlers ipc.ts gives the board tools, on a real store and board with
//! fake session processes (TOOL-026 to TOOL-039), and the drawing tools
//! added since (TOOL-101 to TOOL-116).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use nodus_board::geometry::{GAP, intersects};
use nodus_board::notes::NotePatch;
use nodus_board::{Board, BoardSessions, BoxFuture as BoardFuture};
use nodus_domain::{
    BoardLink, BoardNode, BoardNote, BoardSection, BoardShape, BoardView, Event, EventSink, FolderColor, InkColor,
    LinkEnd, LinkHead, LinkLabel, LinkRoute, Project, RecordingSink, Rect, SessionCard, SessionStatus, SessionUsage,
    ShapeEdge, ShapeFill, ShapeKind, ShapeStyle, TextSize,
};
use nodus_store::Store;
use nodus_tools::{
    BoardToolHandlers, BoxFuture, DocTools, McpServer, ProjectAdder, StoreHandlers, StoreHandlersConfig, ToolError,
    ViewTools, expand_home, find_project, is_absolute,
};
use nodus_transcripts::Transcripts;
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000_000.0;

#[derive(Default)]
struct FakeSessions {
    status: Mutex<HashMap<String, SessionStatus>>,
    log: Mutex<Vec<String>>,
}

impl BoardSessions for FakeSessions {
    fn is_live(&self, session_id: &str) -> bool {
        self.status.lock().unwrap().contains_key(session_id)
    }
    fn status(&self, session_id: &str) -> SessionStatus {
        self.status
            .lock()
            .unwrap()
            .get(session_id)
            .copied()
            .unwrap_or(SessionStatus::Done)
    }
    fn usage(&self, _session_id: &str) -> Option<SessionUsage> {
        None
    }
    fn attach_agents(&self, _card: &mut SessionCard, _repo_path: &str, _last_prompt_at: Option<f64>) {}
    fn stop(&self, session_id: &str) {
        self.log.lock().unwrap().push(format!("stop:{session_id}"));
    }
    fn stop_and_forget(&self, session_id: &str) {
        self.log.lock().unwrap().push(format!("stop+forget:{session_id}"));
    }
    fn kill(&self, _session_id: &str) -> BoardFuture<'_, ()> {
        Box::pin(async {})
    }
    fn forget_status(&self, _session_id: &str) {}
}

/// `addProject` as the core has it, for these tests: an existing project by
/// folder, or a new one called `name` or the folder's name.
struct Adder(Arc<Store>);

impl ProjectAdder for Adder {
    fn add_project(&self, folder: &Path, name: Option<&str>) -> Result<(Project, bool), String> {
        // As the core's real path does: rebuilt from its parts, so Windows
        // gets its own separators, as Node's realpath gave 0.9.4.
        let folder: std::path::PathBuf = folder.components().collect();
        let folder = folder.to_string_lossy().into_owned();
        if let Some(existing) = self
            .0
            .read(|s| s.projects.iter().find(|p| p.repo_path == folder).cloned())
        {
            return Ok((existing, false));
        }
        let name = name.map(str::trim).filter(|n| !n.is_empty()).map_or_else(
            || folder.rsplit(['/', '\\']).next().unwrap_or_default().to_owned(),
            str::to_owned,
        );
        let project = project("new", &name, &folder);
        self.0.update(|s| s.projects.push(project.clone()));
        Ok((project, true))
    }
}

struct NoViews;

impl ViewTools for NoViews {
    fn list_views(&self, _: &str, _: &str) -> Result<Value, String> {
        Ok(json!([]))
    }
    fn get_view(&self, _: &str, _: &str, _: Option<&Value>) -> Result<Value, String> {
        Err("There’s no view with that id on this board".into())
    }
    fn create_view<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Ok(json!({ "view_id": "v" })) })
    }
    fn update_view<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Err("A view needs a title".into()) })
    }
}

/// What follows docs' files in the core, for these tests: what it was
/// asked, and each doc's face read from its file now.
struct FakeDocs {
    board: Arc<Board>,
    log: Mutex<Vec<String>>,
}

impl DocTools for FakeDocs {
    fn follow(&self, project_id: &str) {
        self.log.lock().unwrap().push(format!("follow:{project_id}"));
    }
    fn written(&self, project_id: &str, doc_id: &str, by: &str) {
        self.log
            .lock()
            .unwrap()
            .push(format!("written:{project_id}:{doc_id}:{by}"));
    }
    fn removed(&self, project_id: &str, gone: &[nodus_domain::BoardDoc]) {
        let ids: Vec<&str> = gone.iter().map(|d| d.id.as_str()).collect();
        self.log
            .lock()
            .unwrap()
            .push(format!("removed:{project_id}:{}", ids.join(",")));
    }
    fn faces(&self, project_id: &str) -> HashMap<String, nodus_domain::DocFace> {
        let folder = self.board.doc_folder(project_id).unwrap();
        self.board
            .docs(project_id)
            .into_iter()
            .map(|doc| {
                let file = match std::fs::read_to_string(folder.join(&doc.path)) {
                    Ok(text) => nodus_domain::DocFile {
                        text,
                        mtime: 1.0,
                        exists: true,
                        ..Default::default()
                    },
                    Err(_) => nodus_domain::DocFile::missing(),
                };
                let face = nodus_domain::DocFace::read(&doc.path, &file);
                (doc.id, face)
            })
            .collect()
    }
}

fn project(id: &str, name: &str, repo: &str) -> Project {
    serde_json::from_value(json!({ "id": id, "name": name, "repoPath": repo, "color": "blue", "createdAt": 1 }))
        .unwrap()
}

fn node(id: &str, x: f64) -> BoardNode {
    serde_json::from_value(json!({ "sessionId": id, "x": x, "y": 0, "archived": false, "createdAt": 0 })).unwrap()
}

struct Fixture {
    _data: tempfile::TempDir,
    home: tempfile::TempDir,
    store: Arc<Store>,
    board: Arc<Board>,
    transcripts: Arc<Transcripts>,
    sessions: Arc<FakeSessions>,
    events: Arc<RecordingSink>,
    docs: Arc<FakeDocs>,
    handlers: StoreHandlers,
    repo: String,
}

impl Fixture {
    /// Project p1 (repo `<home>/repo`) with card s1 at (2000, 0), and project
    /// p2, "Docs", with card d1.
    fn new() -> Self {
        Self::made(false)
    }

    /// [`Fixture::new`], as the handlers run on a Nodus server (SRV-146).
    fn on_a_server() -> Self {
        Self::made(true)
    }

    fn made(on_server: bool) -> Self {
        let data = tempfile::TempDir::new().unwrap();
        let home = tempfile::TempDir::new().unwrap();
        let repo = home.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let repo = repo.to_string_lossy().into_owned();
        let store = Arc::new(Store::open(data.path()).unwrap());
        store.update(|s| {
            s.projects.push(project("p1", "Shop", &repo));
            s.projects.push(project("p2", "Docs", &repo));
            s.board_mut("p1").nodes.insert("s1".into(), node("s1", 2000.0));
            s.board_mut("p2").nodes.insert("d1".into(), node("d1", 0.0));
        });
        let transcripts = Arc::new(Transcripts::new(home.path().to_owned()));
        let sessions = Arc::new(FakeSessions::default());
        let events = Arc::new(RecordingSink::default());
        let board = Arc::new(
            Board::new(
                Arc::clone(&store),
                Arc::clone(&transcripts),
                Arc::clone(&sessions) as Arc<dyn BoardSessions>,
                Arc::clone(&events) as Arc<dyn EventSink>,
                tokio::runtime::Handle::current(),
            )
            .with_clock(Arc::new(|| NOW)),
        );
        let docs = Arc::new(FakeDocs {
            board: Arc::clone(&board),
            log: Mutex::default(),
        });
        let handlers = StoreHandlers::new(StoreHandlersConfig {
            store: Arc::clone(&store),
            board: Arc::clone(&board),
            sessions: Arc::clone(&sessions) as Arc<dyn BoardSessions>,
            events: Arc::clone(&events) as Arc<dyn EventSink>,
            projects: Arc::new(Adder(Arc::clone(&store))),
            coordinators: None,
            starter: None,
            rails: None,
            docs: Some(Arc::clone(&docs) as Arc<dyn DocTools>),
            views: Arc::new(NoViews),
            clock: Arc::new(|| NOW),
            home: Some(home.path().to_owned()),
            on_server,
            pictures: vec![data.path().join("board-images")],
        });
        Self {
            _data: data,
            home,
            store,
            board,
            transcripts,
            sessions,
            events,
            docs,
            handlers,
            repo,
        }
    }

    fn add(&self, project_id: &str, node: BoardNode) {
        self.store
            .update(|s| s.board_mut(project_id).nodes.insert(node.session_id.clone(), node));
    }

    /// A transcript with a prompt and a reply, so the session isn't empty.
    fn said_something(&self, session_id: &str) {
        self.said_something_in(&self.repo, session_id);
    }

    /// [`Fixture::said_something`], in a card's own folder (SESS-211).
    fn said_something_in(&self, folder: &str, session_id: &str) {
        let dir = self.transcripts.transcript_dir(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            json!({ "type": "user", "sessionId": session_id, "timestamp": "2026-01-01T00:00:00.000Z",
                    "message": { "role": "user", "content": "Fix the build" } }),
            json!({ "type": "assistant", "sessionId": session_id, "timestamp": "2026-01-01T00:00:01.000Z",
                    "message": { "role": "assistant", "content": [{ "type": "text", "text": "Fixed." }] } }),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.join(format!("{session_id}.jsonl")), text).unwrap();
    }

    fn node(&self, project_id: &str, id: &str) -> Option<BoardNode> {
        self.store
            .read(|s| s.board(project_id).and_then(|b| b.nodes.get(id).cloned()))
    }
}

fn err(result: Result<impl std::fmt::Debug, ToolError>) -> String {
    result.unwrap_err().0
}

#[test]
fn finds_a_project_by_id_or_by_name_in_any_case() {
    let projects = [
        project("p1", "Shop", "/a"),
        project("p2", "Docs", "/b"),
        project("p3", "docs", "/c"),
        project("Shop", "Other", "/d"),
    ];
    // TOOL-028: an exact id first.
    assert_eq!(find_project(&projects, Some(&json!("p1"))).unwrap(), "p1");
    assert_eq!(find_project(&projects, Some(&json!("  Shop "))).unwrap(), "Shop");
    assert_eq!(find_project(&projects, Some(&json!("OTHER"))).unwrap(), "Shop");
    assert_eq!(
        err(find_project(&projects, Some(&json!("DOCS")))),
        "More than one project is called “DOCS”; use its id from list_projects"
    );
    assert_eq!(
        err(find_project(&projects, Some(&json!("Nowhere")))),
        "There’s no project called “Nowhere”; list_projects lists them"
    );
    for bad in [json!(""), json!("   "), json!(null), json!(5)] {
        assert_eq!(
            err(find_project(&projects, Some(&bad))),
            "project must be a project’s id or name, from list_projects"
        );
    }
    assert!(find_project(&projects, None).is_err());
}

#[test]
fn expands_a_leading_tilde_and_knows_an_absolute_path() {
    let home = Path::new("/Users/example");
    assert_eq!(expand_home("~", Some(home)), "/Users/example");
    assert_eq!(expand_home("~/Code/app", Some(home)), "/Users/example/Code/app");
    assert_eq!(expand_home("~\\Code", Some(home)), "/Users/example\\Code");
    assert_eq!(expand_home("~other/Code", Some(home)), "~other/Code");
    assert_eq!(expand_home("/a/~", Some(home)), "/a/~");
    assert!(is_absolute("/a"));
    assert!(!is_absolute("a/b"));
    assert!(!is_absolute("~/a"));
    if cfg!(windows) {
        assert!(is_absolute("C:\\Code") && is_absolute("\\Code") && !is_absolute("C:Code"));
    }
}

#[tokio::test]
async fn knows_the_project_a_session_is_on_and_whether_it_is_a_run() {
    let f = Fixture::new();
    let mut run = node("run", 0.0);
    run.run_of = Some("a1".into());
    f.add("p1", run);
    assert_eq!(f.handlers.project_for_session("s1").as_deref(), Some("p1"));
    assert_eq!(f.handlers.project_for_session("nobody"), None);
    assert!(f.handlers.is_run("run"));
    assert!(!f.handlers.is_run("s1"));
    assert!(!f.handlers.is_run("nobody"));
}

#[tokio::test]
async fn lists_projects_saying_which_is_archived_and_which_is_this_sessions() {
    let f = Fixture::new();
    f.store.update(|s| s.projects[1].archived = Some(true));
    assert_eq!(
        f.handlers.list_projects("p1").unwrap(),
        json!([
            { "id": "p1", "name": "Shop", "folder": f.repo, "thisSessionsBoard": true },
            { "id": "p2", "name": "Docs", "folder": f.repo, "archived": true }
        ])
    );
}

#[tokio::test]
async fn adds_a_project_making_its_folder() {
    let f = Fixture::new();
    assert_eq!(err(f.handlers.create_project(None, None)), "path is required");
    assert_eq!(
        err(f.handlers.create_project(Some(&json!("  ")), None)),
        "path is required"
    );
    assert_eq!(
        err(f.handlers.create_project(Some(&json!("Code/app")), None)),
        "path must be absolute"
    );

    let made = f
        .handlers
        .create_project(Some(&json!(" ~/Code/new-app ")), Some(&json!("New app")))
        .unwrap();
    let folder = f.home.path().join("Code").join("new-app");
    assert!(folder.is_dir());
    assert_eq!(
        made,
        json!({ "projectId": "new", "name": "New app", "folder": folder.to_string_lossy(), "madeFolder": true })
    );
    assert_eq!(f.events.take(), [Event::ProjectsChanged]);

    // A folder that's already a project gives that project back.
    let again = f
        .handlers
        .create_project(Some(&json!(folder.to_string_lossy())), Some(&json!(5)))
        .unwrap();
    assert_eq!(again["alreadyAProject"], true);
    assert!(again.get("madeFolder").is_none());
}

#[tokio::test]
async fn a_server_makes_no_project_and_no_folder_for_a_session() {
    let f = Fixture::on_a_server();
    let folder = f.home.path().join("made-by-a-session");
    assert_eq!(
        err(f.handlers.create_project(Some(&json!(folder.to_string_lossy())), None)),
        nodus_tools::SERVER_PROJECTS
    );
    assert!(!folder.exists());
    assert!(f.events.take().is_empty());
}

#[tokio::test]
async fn lists_the_boards_sessions_for_an_action_run() {
    let f = Fixture::new();
    let listed = f.handlers.list_sessions("p1", "run", false).unwrap();
    assert_eq!(listed[0]["id"], "s1");
    assert_eq!(listed[0]["title"], "New session");
    assert_eq!(listed[0]["status"], "done");
    assert!(
        f.handlers
            .list_sessions("p1", "s1", false)
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn archives_sessions_skipping_what_it_shouldnt_and_removing_empty_ones() {
    let f = Fixture::new();
    let mut brain = node("brain", 0.0);
    brain.view_of = Some("v".into());
    let mut terminal = node("term", 0.0);
    terminal.kind = Some(nodus_domain::SessionKind::Terminal);
    let mut old = node("old", 0.0);
    old.archived = true;
    for n in [
        brain,
        terminal,
        old,
        node("busy", 0.0),
        node("asking", 0.0),
        node("full", 0.0),
        node("empty", 0.0),
    ] {
        f.add("p1", n);
    }
    f.said_something("full");
    f.said_something("busy");
    f.sessions.status.lock().unwrap().extend([
        ("busy".to_owned(), SessionStatus::Working),
        ("asking".to_owned(), SessionStatus::Waiting),
    ]);
    let ids: Vec<String> = [
        "__proto__",
        "run",
        "brain",
        "term",
        "old",
        "busy",
        "asking",
        "full",
        "empty",
    ]
    .map(str::to_owned)
    .to_vec();
    f.add("p1", node("run", 0.0));
    let answer = f.handlers.archive_sessions("p1", "run", &ids, false).unwrap();
    assert_eq!(
        answer,
        json!({
            "archived": ["full"],
            "removed": ["empty"],
            "skipped": [
                { "id": "__proto__", "reason": "not on the board" },
                { "id": "run", "reason": "it is the session running this action" },
                { "id": "brain", "reason": "it is a view’s brain, which goes with its view" },
                { "id": "term", "reason": "terminals can’t be archived" },
                { "id": "old", "reason": "already archived" },
                { "id": "busy", "reason": "it is working" },
                { "id": "asking", "reason": "it is waiting for the user" }
            ]
        })
    );
    assert!(f.node("p1", "full").unwrap().archived);
    assert_eq!(f.node("p1", "full").unwrap().archived_at, Some(NOW));
    assert!(f.node("p1", "empty").is_none());
    assert_eq!(*f.sessions.log.lock().unwrap(), ["stop:full", "stop+forget:empty"]);
    assert_eq!(
        f.events.take(),
        [Event::BoardChanged {
            project_id: "p1".into()
        }]
    );

    // Forced, a busy session goes too; with nothing changed, nothing is said.
    let forced = f
        .handlers
        .archive_sessions("p1", "run", &["busy".to_owned()], true)
        .unwrap();
    assert_eq!(forced["archived"], json!(["busy"]));
    f.events.take();
    let none = f
        .handlers
        .archive_sessions("p1", "run", &["nobody".to_owned()], true)
        .unwrap();
    assert_eq!(none["archived"], json!([]));
    assert!(f.events.take().is_empty());
    assert_eq!(
        err(f.handlers.archive_sessions("gone", "run", &[], false)),
        "Unknown project gone"
    );
}

/// A card in a worktree of its own is read there (SESS-211), and one whose
/// transcript can't be read is archived, never removed (SESS-091): removing
/// a server's card takes its worktree with it.
#[tokio::test]
async fn archives_a_worktree_card_by_its_own_transcript() {
    let f = Fixture::on_a_server();
    let mut ids = Vec::new();
    for id in ["full", "locked"] {
        let folder = f.home.path().join("worktrees").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.to_string_lossy().into_owned();
        let mut card = node(id, 0.0);
        card.set_worktree(Some(&nodus_domain::Worktree {
            path: folder.clone(),
            branch: format!("nodus/{id}"),
        }));
        f.add("p1", card);
        f.said_something_in(&folder, id);
        ids.push(id.to_owned());
    }
    // As a server's Claude Code leaves its folders, to `nodus serve`.
    #[cfg(unix)]
    let locked = {
        use std::os::unix::fs::PermissionsExt;
        let folder = f.home.path().join("worktrees/locked");
        let dir = f.transcripts.transcript_dir(&folder.to_string_lossy());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        move || std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap()
    };
    let answer = f.handlers.archive_sessions("p1", "run", &ids, false);
    #[cfg(unix)]
    locked();
    let answer = answer.unwrap();
    assert_eq!(answer["archived"], json!(["full", "locked"]));
    assert_eq!(answer["removed"], json!([]));
    assert!(f.node("p1", "full").unwrap().archived);
    assert!(f.node("p1", "locked").unwrap().archived);
}

#[tokio::test]
async fn archives_the_calling_session_once_its_turn_ends() {
    let f = Fixture::new();
    let mut brain = node("brain", 0.0);
    brain.view_of = Some("v".into());
    let mut run = node("run", 0.0);
    run.run_of = Some("a".into());
    let mut terminal = node("term", 0.0);
    terminal.kind = Some(nodus_domain::SessionKind::Terminal);
    let mut old = node("old", 0.0);
    old.archived = true;
    for n in [brain, run, terminal, old] {
        f.add("p1", n);
    }
    // TOOL-037, in order.
    assert_eq!(
        err(f.handlers.archive_self("p1", "nobody")),
        "This session is no longer on the board"
    );
    assert_eq!(
        err(f.handlers.archive_self("p1", "term")),
        "Terminals can’t be archived"
    );
    assert_eq!(
        err(f.handlers.archive_self("p1", "old")),
        "This session is already archived"
    );
    assert_eq!(
        err(f.handlers.archive_self("p1", "brain")),
        "A view’s brain stays with its view; deleting the view stops it"
    );
    assert_eq!(
        err(f.handlers.archive_self("p1", "run")),
        "An action run leaves the board by itself when its turn ends"
    );
    assert_eq!(
        f.handlers.archive_self("p1", "s1").unwrap(),
        json!({ "archiving": "This session moves to the archive when this turn ends." })
    );
    assert!(!f.node("p1", "s1").unwrap().archived);
    // TOOL-038: at its next `done`.
    f.board.on_done("s1");
    assert!(f.node("p1", "s1").unwrap().archived);
}

#[tokio::test]
async fn writes_notes_here_and_on_another_projects_board_signed_with_where_they_came_from() {
    let f = Fixture::new();
    let note = |text: &str| NotePatch {
        text: Some(text.into()),
        color: Some(FolderColor::Green),
    };
    let home = f.handlers.create_note("p1", "s1", &note("Findings")).unwrap();
    let id = home["noteId"].as_str().unwrap().to_owned();
    let stored = f.store.read(|s| s.board("p1").unwrap().notes[&id].clone());
    assert_eq!(
        (stored.x, stored.from_project.as_deref()),
        (2000.0 + 288.0 + 32.0, None)
    );
    assert_eq!(stored.created_at, NOW);
    assert_eq!(
        board_events(&f.events),
        [Event::BoardChanged {
            project_id: "p1".into()
        }]
    );

    // TOOL-029, TOOL-030: on Docs' board it's signed with this project and the card's title.
    f.store
        .update(|s| s.board_mut("p1").nodes["s1"].title = Some("Release checklist".into()));
    let away = f.handlers.create_note("p2", "s1", &note("For the docs")).unwrap();
    let id = away["noteId"].as_str().unwrap().to_owned();
    let stored = f.store.read(|s| s.board("p2").unwrap().notes[&id].clone());
    assert_eq!(stored.from_project.as_deref(), Some("p1"));
    assert_eq!(stored.from_title.as_deref(), Some("Release checklist"));
    assert_eq!(
        board_events(&f.events),
        [Event::BoardChanged {
            project_id: "p2".into()
        }]
    );

    assert_eq!(
        err(f.handlers.create_note("p1", "s1", &NotePatch::default())),
        "A note needs some text"
    );
    assert_eq!(
        f.handlers.list_notes("p2", "s1").unwrap(),
        json!([{ "id": id, "text": "For the docs", "color": "green", "writtenByYou": true }])
    );
    assert_eq!(f.handlers.list_notes("nowhere", "s1").unwrap(), json!([]));
}

#[tokio::test]
async fn changes_a_note_by_id() {
    let f = Fixture::new();
    let created = f
        .handlers
        .create_note(
            "p1",
            "s1",
            &NotePatch {
                text: Some("One".into()),
                color: None,
            },
        )
        .unwrap();
    let id = created["noteId"].as_str().unwrap().to_owned();
    f.events.take();
    let patch = NotePatch {
        text: Some("Two".into()),
        color: Some(FolderColor::Red),
    };
    assert_eq!(
        f.handlers.update_note("p1", "s1", &id, &patch).unwrap(),
        json!({ "noteId": id })
    );
    assert_eq!(
        board_events(&f.events),
        [Event::BoardChanged {
            project_id: "p1".into()
        }]
    );
    assert_eq!(
        err(f.handlers.update_note("p1", "s1", "__proto__", &patch)),
        "There’s no note with that id on this board"
    );
}

#[tokio::test]
async fn answers_through_the_server_end_to_end() {
    let f = Fixture::new();
    let server = McpServer::new("0.9.4", Some(f.handlers));
    let reply = server
        .answer(
            "s1",
            &json!({ "id": 1, "method": "tools/call", "params": { "name": "create_note", "arguments": { "text": "Hi", "project": "docs" } } }),
        )
        .await;
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("{\n  \"noteId\": \""), "{text}");
    let views = server
        .answer(
            "s1",
            &json!({ "id": 2, "method": "tools/call", "params": { "name": "update_view", "arguments": {} } }),
        )
        .await;
    assert_eq!(views["result"]["content"][0]["text"], "A view needs a title");
    assert_eq!(views["result"]["isError"], true);
}

// ---------------------------------------------------------------------------
// The drawing tools, added after 0.9.4 (TOOL-101 to TOOL-110)

impl Fixture {
    /// Card s2, "Fix cart rounding", at (600, 0); a free note; an archived
    /// card; and a view, all on p1.
    fn furnish(&self) {
        let mut s2 = node("s2", 600.0);
        s2.title = Some("Fix cart rounding".into());
        let mut old = node("old", 1000.0);
        old.archived = true;
        self.add("p1", s2);
        self.add("p1", old);
        self.store.update(|s| {
            let board = s.board_mut("p1");
            let note: BoardNote = serde_json::from_value(json!({
                "id": "n1", "text": "Release checklist\n- tag\n- notes", "color": "green",
                "x": 600, "y": 600, "createdAt": 1
            }))
            .unwrap();
            board.notes.insert("n1".into(), note);
            let view: BoardView = serde_json::from_value(json!({
                "id": "v1", "title": "Deploys", "description": "", "x": 1200, "y": 600,
                "version": 1, "createdAt": 1, "updatedAt": 1
            }))
            .unwrap();
            board.views.insert("v1".into(), view);
        });
    }

    fn shape(&self, id: &str) -> Option<BoardShape> {
        self.store
            .read(|s| s.board("p1").and_then(|b| b.shapes.get(id).cloned()))
    }

    fn link(&self, id: &str) -> Option<BoardLink> {
        self.store
            .read(|s| s.board("p1").and_then(|b| b.links.get(id).cloned()))
    }

    fn counts(&self) -> (usize, usize) {
        self.store.read(|s| {
            let board = s.board("p1").unwrap();
            (board.shapes.values().count(), board.links.values().count())
        })
    }
}

fn ids(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

fn changed(project_id: &str) -> Vec<Event> {
    vec![Event::BoardChanged {
        project_id: project_id.into(),
    }]
}

/// What the window heard, but for what a tool changed, which goes into the
/// user's ⌘Z (BOARD-196) and has tests of its own.
fn board_events(events: &RecordingSink) -> Vec<Event> {
    events
        .take()
        .into_iter()
        .filter(|e| !matches!(e, Event::BoardToolChange { .. }))
        .collect()
}

#[tokio::test]
async fn draws_shapes_in_a_row_beside_the_sessions_card_and_links_them() {
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [
                    { "key": "api", "kind": "rect", "text": "API" },
                    { "key": "db", "kind": "ellipse", "text": "DB", "color": "blue" },
                    { "kind": "text", "text": "Ship it" }
                ],
                "links": [
                    { "from": "api", "to": "db", "label": "reads" },
                    { "from": "self", "to": "api" },
                    { "from": "s2", "to": "self", "label": "blocks" }
                ]
            }),
        )
        .unwrap();
    assert_eq!(board_events(&f.events), changed("p1"));
    let names: Vec<&String> = drawn["shapes"].as_object().unwrap().keys().collect();
    assert_eq!(names, ["api", "db", "2"]);
    let shape = |name: &str| f.shape(drawn["shapes"][name].as_str().unwrap()).unwrap();
    // TOOL-104: right of s1's card at (2000, 0), lined up with its top; in a
    // row 64 apart, on their middles.
    let (api, db, words) = (shape("api"), shape("db"), shape("2"));
    assert_eq!(
        (api.kind, api.x, api.y, api.w, api.h),
        (ShapeKind::Rect, 2320.0, 0.0, 180.0, 90.0)
    );
    assert_eq!((db.kind, db.x, db.color), (ShapeKind::Ellipse, 2564.0, InkColor::Blue));
    assert_eq!(
        (words.kind, words.x, words.y, words.w, words.text.as_str()),
        (ShapeKind::Text, 2808.0, 23.0, 220.0, "Ship it")
    );
    assert_eq!(
        (api.color, api.by.as_deref(), api.created_at),
        (InkColor::Graphite, Some("s1"), NOW)
    );
    assert_eq!(drawn["area"], json!({ "x": 2320.0, "y": 0.0, "w": 708.0, "h": 90.0 }));

    let links = ids(&drawn["links"]);
    assert_eq!(links.len(), 3);
    let reads = f.link(&links[0]).unwrap();
    assert_eq!(
        reads.from,
        LinkEnd {
            node: Some(api.id.clone()),
            x: 2410.0,
            y: 45.0
        }
    );
    assert_eq!(
        (reads.to.node.as_deref(), reads.label.as_str()),
        (Some(db.id.as_str()), "reads")
    );
    let mine = f.link(&links[1]).unwrap();
    assert_eq!(
        (mine.from.node.as_deref(), mine.by.as_deref()),
        (Some("s1"), Some("s1"))
    );
    let blocks = f.link(&links[2]).unwrap();
    assert_eq!(
        (blocks.from.node.as_deref(), blocks.to.node.as_deref()),
        (Some("s2"), Some("s1"))
    );
}

#[tokio::test]
async fn draws_at_the_point_given_keeping_the_shapes_places() {
    let f = Fixture::new();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "at": { "x": 100, "y": -50 },
                "shapes": [
                    { "kind": "diamond", "x": 0, "y": 0 },
                    { "kind": "text", "text": "Ship it", "x": 200.4, "y": 20, "w": 5, "h": 9000 }
                ]
            }),
        )
        .unwrap();
    let diamond = f.shape(drawn["shapes"]["0"].as_str().unwrap()).unwrap();
    let words = f.shape(drawn["shapes"]["1"].as_str().unwrap()).unwrap();
    assert_eq!(
        (diamond.x, diamond.y, diamond.w, diamond.h),
        (100.0, -50.0, 160.0, 110.0)
    );
    // Sizes stay within what the board keeps.
    assert_eq!((words.x, words.y, words.w, words.h), (300.0, -30.0, 16.0, 4000.0));
}

#[tokio::test]
async fn keeps_a_drawing_clear_of_what_is_on_the_board() {
    let f = Fixture::new();
    f.furnish();
    let row = json!({ "shapes": [{ "kind": "rect" }, { "kind": "rect" }, { "kind": "rect" }] });
    let first = f.handlers.draw_on_board("p1", "s1", &row).unwrap();
    let second = f.handlers.draw_on_board("p1", "s1", &row).unwrap();
    let area = |drawn: &Value| Rect {
        x: drawn["area"]["x"].as_f64().unwrap(),
        y: drawn["area"]["y"].as_f64().unwrap(),
        w: drawn["area"]["w"].as_f64().unwrap(),
        h: drawn["area"]["h"].as_f64().unwrap(),
    };
    let (a, b) = (area(&first), area(&second));
    assert!(!intersects(a, b, GAP / 2.0), "{a:?} {b:?}");
    let card = Rect {
        x: 2000.0,
        y: 0.0,
        w: 288.0,
        h: 216.0,
    };
    assert!(!intersects(b, card, GAP / 2.0));
    // Still beside the card, not a whole card's step away.
    assert!(b.x <= 2000.0 + 288.0 + GAP && b.y <= 216.0 + GAP, "{b:?}");

    // A run has no card on the board, so it draws beside the rightmost one.
    let mut run = node("run", 0.0);
    run.run_of = Some("a1".into());
    f.add("p1", run);
    let drawn = f
        .handlers
        .draw_on_board("p1", "run", &json!({ "shapes": [{ "kind": "text", "text": "Done" }] }))
        .unwrap();
    let c = area(&drawn);
    assert!(
        c.x >= 2000.0 - GAP - 220.0 && c.x <= 2000.0 + 288.0 + GAP + 600.0,
        "{c:?}"
    );

    // A view's brain draws beside its view, at (1200, 600) and 480 wide.
    let mut brain = node("brain", 0.0);
    brain.view_of = Some("v1".into());
    f.add("p1", brain);
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "brain",
            &json!({ "shapes": [{ "kind": "text", "text": "Revenue" }] }),
        )
        .unwrap();
    assert_eq!(
        (drawn["area"]["x"].as_f64(), drawn["area"]["y"].as_f64()),
        (Some(1712.0), Some(600.0))
    );
}

#[tokio::test]
async fn refuses_a_drawing_it_cant_make_and_draws_none_of_it() {
    let f = Fixture::new();
    f.furnish();
    let mut run = node("run", 0.0);
    run.run_of = Some("a1".into());
    f.add("p1", run);
    let cases = [
        (json!({}), "Nothing to draw: give shapes, links or ink"),
        (json!({ "shapes": "box" }), "shapes must be a list"),
        (
            json!({ "shapes": [{ "kind": "star" }] }),
            "shapes[0]: kind must be rect, ellipse, diamond, cylinder, parallelogram, hexagon, text or image",
        ),
        (
            json!({ "shapes": [{ "kind": "rect" }, { "kind": "image" }] }),
            "shapes[1]: a picture needs path, its file’s absolute path",
        ),
        (
            json!({ "shapes": [{ "kind": "image", "path": "pic.png" }] }),
            "shapes[0]: path must be absolute",
        ),
        (
            json!({ "ink": [{ "kind": "squiggle" }] }),
            "ink[0]: kind must be pen, arrow, rect, text, circle, underline",
        ),
        (
            json!({ "ink": [{ "kind": "circle", "around": "nope" }] }),
            "ink[0]: “nope” isn’t a key from shapes or the id of anything drawn on this board; list_board lists what’s there",
        ),
        (
            json!({ "ink": [{ "kind": "underline" }] }),
            "ink[0]: under must be what it marks: an id from list_board, a key from shapes, \"self\", or a list of them",
        ),
        (
            json!({ "ink": [{ "kind": "pen", "points": [[0, 0]] }] }),
            "ink[0]: a pen stroke needs points, 2 to 2000 of them, each [x, y] in board coordinates",
        ),
        (
            json!({ "ink": [{ "kind": "arrow", "from": "s1" }] }),
            "ink[0]: an arrow needs from and to",
        ),
        (
            json!({ "ink": [{ "kind": "arrow", "from": { "x": 0, "y": 0 }, "to": [3, 4] }] }),
            "ink[0]: the arrow’s ends are too close together to draw",
        ),
        (
            json!({ "ink": [{ "kind": "text", "text": "hi" }] }),
            "ink[0]: a text mark needs x and y, or beside",
        ),
        (
            json!({ "ink": [{ "kind": "text", "x": 0, "y": 0 }] }),
            "ink[0]: a text mark needs some text",
        ),
        (
            json!({ "ink": [{ "kind": "circle", "around": "self", "size": 9 }] }),
            "ink[0]: size must be between 0.5 and 4",
        ),
        (
            json!({ "shapes": [{ "kind": "text", "text": "  " }] }),
            "shapes[0]: a text shape needs some text",
        ),
        // Emoji stickers were taken out (SHAPE-005).
        (
            json!({ "shapes": [{ "kind": "sticker", "text": "👍" }] }),
            "shapes[0]: kind must be rect, ellipse, diamond, cylinder, parallelogram, hexagon, text or image",
        ),
        // TOOL-115: styles, and what a shape of each kind takes.
        (
            json!({ "shapes": [{ "kind": "rect", "fill": "solid" }] }),
            "shapes[0]: fill must be soft or none",
        ),
        (
            json!({ "shapes": [{ "kind": "hexagon", "edge": "dotted" }] }),
            "shapes[0]: edge must be solid, dashed or none",
        ),
        (
            json!({ "shapes": [{ "kind": "cylinder", "text_size": "xl" }] }),
            "shapes[0]: text_size must be s, m or l",
        ),
        (
            json!({ "shapes": [{ "kind": "parallelogram", "bold": "yes" }] }),
            "shapes[0]: bold must be true or false",
        ),
        (
            json!({ "shapes": [{ "kind": "text", "text": "Hi", "text_size": "l", "edge": "none" }] }),
            "shapes[0]: a text shape takes no edge",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "route": "zigzag" }] }),
            "links[0]: route must be curved, elbow or straight",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "end": "diamond" }] }),
            "links[0]: end must be none, arrow, open, dot or bar",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "dashed": 1 }] }),
            "links[0]: dashed must be true or false",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "labels": "reads" }] }),
            "links[0]: labels must be a list of {\"text\": …, \"at\": …}",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "labels": ["reads"] }] }),
            "links[0]: labels[0] must be an object",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "labels": [{ "text": "a" }, { "text": " ", "at": 0.5 }] }] }),
            "links[0]: labels[1] needs some text",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "labels": [{ "text": "a", "at": 1.5 }] }] }),
            "links[0]: labels[0]: at must be between 0 and 1",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "s2", "label": "x", "labels": vec![json!({ "text": "a" }); 12] }] }),
            "links[0]: a link holds at most 12 labels",
        ),
        (
            json!({ "shapes": [{ "kind": "rect", "color": "yellow" }] }),
            "shapes[0]: color must be graphite, red, orange, green, blue or purple",
        ),
        (
            json!({ "shapes": [{ "kind": "rect", "x": 5 }] }),
            "shapes[0]: give both x and y, or neither to put it in the row",
        ),
        (
            json!({ "shapes": [{ "kind": "rect", "w": "big" }] }),
            "shapes[0]: w must be a number",
        ),
        (
            json!({ "shapes": [{ "key": "a", "kind": "rect" }, { "key": "a", "kind": "rect" }] }),
            "shapes[1]: another shape goes by “a”; give each shape its own key",
        ),
        (
            json!({ "shapes": [{ "key": "self", "kind": "rect" }] }),
            "shapes[0]: “self” means this session’s card; give the shape another key",
        ),
        (
            json!({ "shapes": [{ "kind": "rect" }], "at": { "x": 1 } }),
            "at must be {\"x\": …, \"y\": …}, in board coordinates as list_board gives them",
        ),
        (
            json!({ "shapes": [{ "key": "a", "kind": "rect" }], "links": [{ "from": "a", "to": "nope" }] }),
            "links[0]: “nope” isn’t a key from shapes or the id of anything on this board; list_board lists what’s there",
        ),
        (
            json!({ "links": [{ "from": "self", "to": "old" }] }),
            "links[0]: “old” isn’t drawn on the board right now (an archived card, an action run or a note stuck to a card can’t be linked)",
        ),
        (
            json!({ "links": [{ "from": "s1", "to": "self" }] }),
            "links[0]: a link needs two different ends",
        ),
        (
            json!({ "links": [{ "to": "s2" }] }),
            "links[0]: from must be a key from shapes, the id of something on the board, or “self”",
        ),
    ];
    for (args, message) in cases {
        assert_eq!(err(f.handlers.draw_on_board("p1", "s1", &args)), message, "{args}");
    }
    assert_eq!(
        err(f
            .handlers
            .draw_on_board("p1", "run", &json!({ "links": [{ "from": "self", "to": "s2" }] }))),
        "links[0]: this session has no card on the board to link"
    );
    assert_eq!(
        err(f
            .handlers
            .draw_on_board("gone", "s1", &json!({ "shapes": [{ "kind": "rect" }] }))),
        "Unknown project gone"
    );
    assert_eq!(f.counts(), (0, 0));
    assert!(f.events.take().is_empty());
}

#[tokio::test]
async fn lists_the_board_and_says_in_words_what_this_sessions_card_is_linked_to() {
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [{ "key": "api", "kind": "rect", "text": "API" }],
                "links": [
                    { "from": "self", "to": "api" },
                    { "from": "s2", "to": "self", "label": "blocks" },
                    { "from": "n1", "to": "self" },
                    { "from": "v1", "to": "s2" }
                ]
            }),
        )
        .unwrap();
    let api = drawn["shapes"]["api"].as_str().unwrap().to_owned();
    let links = ids(&drawn["links"]);
    // The user drew one to the archived card, which isn't shown while it's archived.
    f.store.update(|s| {
        let board = s.board_mut("p1");
        let hidden = BoardLink {
            id: "hidden".into(),
            from: LinkEnd::on("s1"),
            to: LinkEnd::on("old"),
            color: InkColor::Red,
            label: String::new(),
            by: None,
            transfer: None,
            created_at: 1.0,
            style: Default::default(),
            extra: Default::default(),
        };
        board.links.insert("hidden".into(), hidden);
    });

    let listed = f.handlers.list_board("p1", "s1").unwrap();
    assert_eq!(
        listed["linked_to_this_session"],
        json!([
            "→ shape “API”",
            "← card “Fix cart rounding” (label: blocks)",
            "← note “Release checklist”"
        ])
    );
    assert_eq!(
        listed["cards"],
        json!([
            { "id": "s1", "title": "New session", "status": "done", "x": 2000.0, "y": 0.0, "w": 288.0, "h": 216.0, "this_session": true },
            { "id": "s2", "title": "Fix cart rounding", "status": "done", "x": 600.0, "y": 0.0, "w": 288.0, "h": 216.0 }
        ])
    );
    assert_eq!(
        listed["notes"],
        json!([{ "id": "n1", "text": "Release checklist\n- tag\n- notes", "color": "green", "x": 600.0, "y": 600.0, "w": 216.0, "h": 216.0 }])
    );
    assert_eq!(
        listed["views"],
        json!([{ "id": "v1", "title": "Deploys", "x": 1200.0, "y": 600.0, "w": 480.0, "h": 360.0 }])
    );
    assert_eq!(
        listed["shapes"],
        json!([{ "id": api, "kind": "rect", "text": "API", "color": "graphite", "x": 2320.0, "y": 0.0, "w": 180.0, "h": 90.0, "yours": true }])
    );
    let shown: Vec<&str> = listed["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(shown, links.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        listed["links"][1],
        json!({
            "id": links[1],
            "from": { "id": "s2", "kind": "card", "name": "Fix cart rounding" },
            "to": { "id": "s1", "kind": "card", "name": "New session" },
            "label": "blocks",
            "color": "graphite",
            "yours": true
        })
    );
    assert_eq!(
        listed["links"][3]["from"],
        json!({ "id": "v1", "kind": "view", "name": "Deploys" })
    );

    // Another session sees the same links from its own side, and none of them as its own.
    let theirs = f.handlers.list_board("p1", "s2").unwrap();
    assert_eq!(
        theirs["linked_to_this_session"],
        json!(["→ card “New session” (label: blocks)", "← view “Deploys”"])
    );
    assert!(theirs["links"][0].get("yours").is_none());
    assert!(theirs["cards"][0].get("this_session").is_none());
    assert!(f.handlers.list_board("gone", "s1").is_err());
}

#[tokio::test]
async fn changes_shapes_and_links_and_moves_cards_notes_and_views_as_dragging_would() {
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [{ "key": "a", "kind": "rect", "text": "API" }, { "key": "s", "kind": "text", "text": "Ship it" }],
                "links": [{ "from": "a", "to": "self" }]
            }),
        )
        .unwrap();
    let (a, words) = (
        drawn["shapes"]["a"].as_str().unwrap().to_owned(),
        drawn["shapes"]["s"].as_str().unwrap().to_owned(),
    );
    let link = ids(&drawn["links"])[0].clone();
    f.events.take();
    let before = f.node("p1", "s2").unwrap();

    let updated = f
        .handlers
        .update_drawing(
            "p1",
            "s1",
            &json!({
                "items": [
                    { "id": a, "x": 10.4, "y": 20, "w": 300, "text": "Gateway", "color": "blue" },
                    { "id": "s2", "x": 500.5, "y": 600 },
                    { "id": "n1", "x": 7.6 },
                    { "id": "v1", "y": -40.2 },
                    { "id": a, "h": 120 }
                ],
                "links": [{ "id": link, "label": " calls ", "color": "red", "to": "s2" }]
            }),
        )
        .unwrap();
    assert_eq!(updated, json!({ "updated": [a, "s2", "n1", "v1", link] }));
    assert_eq!(board_events(&f.events), changed("p1"));
    let shape = f.shape(&a).unwrap();
    assert_eq!(
        (shape.x, shape.y, shape.w, shape.h, shape.text.as_str(), shape.color),
        (10.0, 20.0, 300.0, 120.0, "Gateway", InkColor::Blue)
    );
    // Who drew it and when stay.
    assert_eq!((shape.by.as_deref(), shape.created_at), (Some("s1"), NOW));
    // A card moves as a card dragged on the board does, and nothing else changes.
    let moved = f.node("p1", "s2").unwrap();
    assert_eq!((moved.x, moved.y), (500.5, 600.0));
    assert_eq!(
        BoardNode {
            x: before.x,
            y: before.y,
            ..moved
        },
        before
    );
    let (note, view) = f.store.read(|s| {
        let board = s.board("p1").unwrap();
        (board.notes["n1"].clone(), board.views["v1"].clone())
    });
    assert_eq!((note.x, note.y, view.x, view.y), (8.0, 600.0, 1200.0, -40.0));
    let changed_link = f.link(&link).unwrap();
    assert_eq!(
        (
            changed_link.label.as_str(),
            changed_link.color,
            changed_link.to.node.as_deref()
        ),
        ("calls", InkColor::Red, Some("s2"))
    );
    assert_eq!(changed_link.from.node.as_deref(), Some(a.as_str()));

    // What it can't do, it says, and it changes nothing of the call.
    let cases = [
        (json!({}), "Nothing to change: give items, links or both".to_owned()),
        (
            json!({ "items": [{ "id": a, "x": 0 }, { "id": "s2", "w": 400 }] }),
            "items[1]: “s2” is a card, which update_drawing only moves, so it takes x and y but not w".to_owned(),
        ),
        (
            json!({ "items": [{ "id": "n1", "text": "New" }] }),
            "items[0]: “n1” is a note, which update_drawing only moves, so it takes x and y but not text; update_note changes its text and colour".to_owned(),
        ),
        (
            json!({ "items": [{ "id": "old", "x": 0 }] }),
            "items[0]: “old” isn’t drawn on the board right now, so it can’t be moved".to_owned(),
        ),
        (
            json!({ "items": [{ "id": link, "x": 0 }] }),
            format!("items[0]: “{link}” is a link; change it under links"),
        ),
        (
            json!({ "items": [{ "id": "nope", "x": 0 }] }),
            "items[0]: there’s nothing with the id “nope” on this board; list_board lists what’s there".to_owned(),
        ),
        (
            json!({ "items": [{ "id": a }] }),
            "items[0]: nothing to change; give x, y, w, h, text, color, kind, fill, edge, text_size or bold".to_owned(),
        ),
        (json!({ "items": [{ "x": 1 }] }), "items[0]: id is required".to_owned()),
        (
            json!({ "items": [{ "id": words, "text": "" }] }),
            "items[0]: a text shape needs some text".to_owned(),
        ),
        (
            json!({ "links": [{ "id": link, "from": "s2" }] }),
            "links[0]: a link needs two different ends".to_owned(),
        ),
        (
            json!({ "links": [{ "id": "nope", "label": "x" }] }),
            "links[0]: there’s no link with the id “nope” on this board; list_board lists them".to_owned(),
        ),
        (
            json!({ "links": [{ "id": link, "to": "old" }] }),
            "links[0]: “old” isn’t drawn on the board right now (an archived card, an action run or a note stuck to a card can’t be linked)".to_owned(),
        ),
    ];
    for (args, message) in cases {
        assert_eq!(err(f.handlers.update_drawing("p1", "s1", &args)), message, "{args}");
    }
    assert_eq!(f.shape(&a).unwrap().x, 10.0);
    assert!(f.events.take().is_empty());
}

fn label(text: &str, at: f64) -> LinkLabel {
    LinkLabel { text: text.into(), at }
}

#[tokio::test]
async fn draws_databases_inputs_and_hexagons_in_their_styles_and_links_with_routes_heads_and_labels() {
    // TOOL-115
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [
                    { "key": "db", "kind": "cylinder", "text": "Orders", "fill": "none", "edge": "dashed", "text_size": "l", "bold": false },
                    { "key": "io", "kind": "parallelogram", "text": "CSV in", "fill": "soft", "edge": "solid", "text_size": "m", "bold": true },
                    { "key": "hex", "kind": "hexagon", "text": "Prepare" },
                    { "key": "note", "kind": "text", "text": "Nightly", "text_size": "s", "bold": false }
                ],
                "links": [
                    {
                        "from": "io", "to": "db", "route": "elbow", "start": "dot", "end": "open", "dashed": true,
                        "label": "writes", "labels": [{ "text": "1", "at": 0.1 }, { "text": " n " }]
                    },
                    { "from": "hex", "to": "io", "labels": [{ "text": "a" }, { "text": "b" }] },
                    { "from": "self", "to": "db", "route": "straight", "start": "bar", "end": "none", "label": "reads" },
                    { "from": "db", "to": "hex" }
                ]
            }),
        )
        .unwrap();
    let shape = |name: &str| f.shape(drawn["shapes"][name].as_str().unwrap()).unwrap();
    let (db, io, hex, note) = (shape("db"), shape("io"), shape("hex"), shape("note"));
    // TOOL-104: each kind's own size.
    assert_eq!((db.kind, db.w, db.h), (ShapeKind::Cylinder, 150.0, 100.0));
    assert_eq!((io.kind, io.w, io.h), (ShapeKind::Parallelogram, 180.0, 90.0));
    assert_eq!((hex.kind, hex.w, hex.h), (ShapeKind::Hexagon, 180.0, 90.0));
    assert_eq!(
        db.style,
        ShapeStyle {
            fill: Some(ShapeFill::None),
            edge: Some(ShapeEdge::Dashed),
            text_size: Some(TextSize::Large),
            bold: Some(false)
        }
    );
    // The usual values aren't kept.
    assert_eq!(io.style, ShapeStyle::default());
    assert_eq!(
        note.style,
        ShapeStyle {
            text_size: Some(TextSize::Small),
            bold: Some(false),
            ..ShapeStyle::default()
        }
    );

    let links: Vec<BoardLink> = ids(&drawn["links"]).iter().map(|id| f.link(id).unwrap()).collect();
    let writes = &links[0];
    assert_eq!(
        (
            writes.route(),
            writes.start_head(),
            writes.end_head(),
            writes.style.dashed
        ),
        (LinkRoute::Elbow, LinkHead::Dot, LinkHead::Open, true)
    );
    // label goes first; the labels without at are spread evenly along it.
    assert_eq!(
        writes.labels(),
        [label("writes", 0.25), label("1", 0.1), label("n", 0.75)]
    );
    assert_eq!(writes.label, "writes");
    assert_eq!(links[1].labels(), [label("a", 0.333), label("b", 0.667)]);
    // Curved, with an arrow at its end, unless it says otherwise.
    let plain = &links[3];
    assert_eq!(
        (plain.route(), plain.start_head(), plain.end_head(), plain.style.dashed),
        (LinkRoute::Curved, LinkHead::None, LinkHead::Arrow, false)
    );
    assert_eq!(plain.style, Default::default());

    // list_board says what isn't the usual.
    let listed = f.handlers.list_board("p1", "s1").unwrap();
    let listed_shape = |id: &str| {
        listed["shapes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(
        listed_shape(&db.id),
        json!({
            "id": db.id, "kind": "cylinder", "text": "Orders", "color": "graphite",
            "fill": "none", "edge": "dashed", "text_size": "l", "bold": false,
            "x": db.x, "y": db.y, "w": 150.0, "h": 100.0, "yours": true
        })
    );
    assert_eq!(
        listed_shape(&io.id),
        json!({
            "id": io.id, "kind": "parallelogram", "text": "CSV in", "color": "graphite",
            "x": io.x, "y": io.y, "w": 180.0, "h": 90.0, "yours": true
        })
    );
    assert_eq!(listed_shape(&note.id)["text_size"], "s");
    let listed_links = listed["links"].as_array().unwrap();
    assert_eq!(
        listed_links[0],
        json!({
            "id": writes.id,
            "from": { "id": io.id, "kind": "shape", "name": "CSV in" },
            "to": { "id": db.id, "kind": "shape", "name": "Orders" },
            "label": "writes",
            "labels": [{ "text": "writes", "at": 0.25 }, { "text": "1", "at": 0.1 }, { "text": "n", "at": 0.75 }],
            "color": "graphite",
            "route": "elbow",
            "start": "dot",
            "end": "open",
            "dashed": true,
            "yours": true
        })
    );
    assert_eq!(
        listed_links[2],
        json!({
            "id": links[2].id,
            "from": { "id": "s1", "kind": "card", "name": "New session" },
            "to": { "id": db.id, "kind": "shape", "name": "Orders" },
            "label": "reads",
            "color": "graphite",
            "route": "straight",
            "start": "bar",
            "end": "none",
            "yours": true
        })
    );
    assert_eq!(
        listed_links[3],
        json!({
            "id": plain.id,
            "from": { "id": db.id, "kind": "shape", "name": "Orders" },
            "to": { "id": hex.id, "kind": "shape", "name": "Prepare" },
            "color": "graphite",
            "yours": true
        })
    );
    assert_eq!(
        listed["linked_to_this_session"],
        json!(["→ shape “Orders” (label: reads)"])
    );
}

#[tokio::test]
async fn changes_a_shapes_kind_and_style_and_a_links_route_heads_and_labels() {
    // TOOL-115
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [{ "key": "a", "kind": "rect", "text": "API" }, { "key": "s", "kind": "text", "text": "Ship it" }],
                "links": [{ "from": "a", "to": "self", "labels": [{ "text": "calls", "at": 0.2 }, { "text": "async", "at": 0.8 }] }]
            }),
        )
        .unwrap();
    let (a, words) = (
        drawn["shapes"]["a"].as_str().unwrap().to_owned(),
        drawn["shapes"]["s"].as_str().unwrap().to_owned(),
    );
    let link = ids(&drawn["links"])[0].clone();
    let update = |args: Value| f.handlers.update_drawing("p1", "s1", &args);

    let updated = update(json!({
        "items": [
            { "id": a, "kind": "cylinder", "fill": "none", "bold": false },
            { "id": a, "edge": "dashed", "text_size": "l" },
            { "id": words, "kind": "text", "text_size": "l" }
        ],
        "links": [{ "id": link, "label": "invokes", "route": "elbow", "start": "arrow", "end": "dot", "dashed": true }]
    }))
    .unwrap();
    assert_eq!(updated, json!({ "updated": [a, words, link] }));
    let shape = f.shape(&a).unwrap();
    assert_eq!(
        (shape.kind, shape.style),
        (
            ShapeKind::Cylinder,
            ShapeStyle {
                fill: Some(ShapeFill::None),
                edge: Some(ShapeEdge::Dashed),
                text_size: Some(TextSize::Large),
                bold: Some(false)
            }
        )
    );
    // Its box and words stay.
    assert_eq!((shape.w, shape.h, shape.text.as_str()), (180.0, 90.0, "API"));
    assert_eq!(f.shape(&words).unwrap().style.text_size, Some(TextSize::Large));
    let changed = f.link(&link).unwrap();
    // label changes the first label only, where it is.
    assert_eq!(changed.labels(), [label("invokes", 0.2), label("async", 0.8)]);
    assert_eq!(
        (
            changed.route(),
            changed.start_head(),
            changed.end_head(),
            changed.style.dashed
        ),
        (LinkRoute::Elbow, LinkHead::Arrow, LinkHead::Dot, true)
    );

    // Back to the usual, which isn't kept; an empty label takes the first
    // one off and leaves the rest.
    update(json!({
        "items": [{ "id": a, "fill": "soft", "edge": "solid", "text_size": "m", "bold": true }],
        "links": [{ "id": link, "route": "curved", "start": "none", "end": "arrow", "dashed": false, "label": "" }]
    }))
    .unwrap();
    assert_eq!(f.shape(&a).unwrap().style, ShapeStyle::default());
    let changed = f.link(&link).unwrap();
    assert_eq!(changed.labels(), [label("async", 0.8)]);
    assert_eq!(
        (
            changed.style.route,
            changed.style.start_head,
            changed.style.end_head,
            changed.style.dashed
        ),
        (None, None, None, false)
    );
    // labels replace them all, label first; an empty list takes them off.
    update(json!({ "links": [{ "id": link, "label": "first", "labels": [{ "text": "second" }] }] })).unwrap();
    assert_eq!(
        f.link(&link).unwrap().labels(),
        [label("first", 0.333), label("second", 0.667)]
    );
    update(json!({ "links": [{ "id": link, "labels": [] }] })).unwrap();
    let cleared = f.link(&link).unwrap();
    assert!(cleared.labels().is_empty() && cleared.label.is_empty());
    // A label on a link with none goes at its middle.
    update(json!({ "links": [{ "id": link, "label": "again" }] })).unwrap();
    assert_eq!(f.link(&link).unwrap().labels(), [label("again", 0.5)]);
    f.events.take();

    let body_kinds = "kind must be rect, ellipse, diamond, cylinder, parallelogram or hexagon";
    let cases = [
        (
            json!({ "items": [{ "id": words, "kind": "rect" }] }),
            "items[0]: a text shape’s kind can’t change; erase it and draw another".to_owned(),
        ),
        (json!({ "items": [{ "id": a, "kind": "text" }] }), format!("items[0]: {body_kinds}")),
        (json!({ "items": [{ "id": a, "kind": "star" }] }), format!("items[0]: {body_kinds}")),
        (
            json!({ "items": [{ "id": words, "fill": "none" }] }),
            "items[0]: a text shape takes no fill".to_owned(),
        ),
        (
            json!({ "items": [{ "id": a, "edge": "thick" }] }),
            "items[0]: edge must be solid, dashed or none".to_owned(),
        ),
        (
            json!({ "items": [{ "id": "s2", "fill": "none" }] }),
            "items[0]: “s2” is a card, which update_drawing only moves, so it takes x and y but not fill".to_owned(),
        ),
        (
            json!({ "items": [{ "id": "n1", "kind": "rect" }] }),
            "items[0]: “n1” is a note, which update_drawing only moves, so it takes x and y but not kind; update_note changes its text and colour".to_owned(),
        ),
        (
            json!({ "links": [{ "id": link }] }),
            "links[0]: nothing to change; give label, labels, color, from, to, route, start, end or dashed".to_owned(),
        ),
        (
            json!({ "links": [{ "id": link, "start": "circle" }] }),
            "links[0]: start must be none, arrow, open, dot or bar".to_owned(),
        ),
        (
            json!({ "links": [{ "id": link, "labels": [{ "text": "x", "at": -1 }] }] }),
            "links[0]: labels[0]: at must be between 0 and 1".to_owned(),
        ),
    ];
    for (args, message) in cases {
        assert_eq!(err(update(args.clone())), message, "{args}");
    }
    assert_eq!(f.shape(&a).unwrap().kind, ShapeKind::Cylinder);
    assert!(f.events.take().is_empty());
}

#[tokio::test]
async fn erases_shapes_with_their_links_but_never_cards_notes_or_views() {
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [{ "key": "a", "kind": "rect" }, { "key": "b", "kind": "ellipse" }],
                "links": [{ "from": "a", "to": "b" }, { "from": "self", "to": "a" }, { "from": "s2", "to": "self" }]
            }),
        )
        .unwrap();
    let (a, b) = (
        drawn["shapes"]["a"].as_str().unwrap().to_owned(),
        drawn["shapes"]["b"].as_str().unwrap().to_owned(),
    );
    let links = ids(&drawn["links"]);
    f.events.take();
    let erased = f
        .handlers
        .erase_from_board(
            "p1",
            "s1",
            &json!({ "ids": [a, "s1", "n1", "v1", "nope", 5, links[2], a] }),
        )
        .unwrap();
    assert_eq!(
        erased,
        json!({
            "erased": [a, links[2], links[0], links[1]],
            "skipped": [
                { "id": "s1", "reason": "it is a card; only shapes, links and ink can be erased" },
                { "id": "n1", "reason": "it is a note; only shapes, links and ink can be erased" },
                { "id": "v1", "reason": "it is a view; only shapes, links and ink can be erased" },
                { "id": "nope", "reason": "not on the board" }
            ]
        })
    );
    assert_eq!(board_events(&f.events), changed("p1"));
    assert!(f.shape(&b).is_some());
    assert_eq!(f.counts(), (1, 0));
    assert!(f.node("p1", "s1").is_some());

    // Nothing erased, nothing said.
    let none = f
        .handlers
        .erase_from_board("p1", "s1", &json!({ "ids": ["s2"] }))
        .unwrap();
    assert_eq!(none["erased"], json!([]));
    assert!(f.events.take().is_empty());
    assert_eq!(
        err(f.handlers.erase_from_board("p1", "s1", &json!({ "ids": "all" }))),
        "ids must be a list of the ids of shapes, links and ink, from list_board"
    );
    assert_eq!(
        err(f.handlers.erase_from_board("p1", "s1", &json!({ "ids": [] }))),
        "Nothing to erase: give the ids of shapes, links and ink, from list_board"
    );
}

#[tokio::test]
async fn draws_and_lists_through_the_server_end_to_end() {
    let f = Fixture::new();
    let server = McpServer::new("1.0.8", Some(f.handlers));
    let call = |id: i64, name: &str, args: Value| json!({ "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let drawn = server
        .answer(
            "s1",
            &call(
                1,
                "draw_on_board",
                json!({ "shapes": [{ "kind": "text", "text": "Plan" }] }),
            ),
        )
        .await;
    assert!(drawn["result"].get("isError").is_none(), "{drawn}");
    let listed = server.answer("s1", &call(2, "list_board", json!({}))).await;
    let text = listed["result"]["content"][0]["text"].as_str().unwrap();
    let listed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(listed["shapes"][0]["text"], "Plan");
    let bad = server
        .answer(
            "s1",
            &call(3, "draw_on_board", json!({ "shapes": [{ "kind": "image" }] })),
        )
        .await;
    assert_eq!(bad["result"]["isError"], true);
}

// ---------------------------------------------------------------------------
// Frames a session makes (TOOL-116, FRAME-041)

/// A free note `id` with its top left at (`x`, `y`), 216 square.
fn put_note(f: &Fixture, id: &str, x: f64, y: f64) {
    let note: BoardNote =
        serde_json::from_value(json!({ "id": id, "text": id, "color": "yellow", "x": x, "y": y, "createdAt": 1 }))
            .unwrap();
    f.store.update(|s| {
        s.board_mut("p1").notes.insert(id.into(), note);
    });
}

fn note_at(f: &Fixture, id: &str) -> (f64, f64) {
    f.store.read(|s| {
        let note = &s.board("p1").unwrap().notes[id];
        (note.x, note.y)
    })
}

fn frame(f: &Fixture, id: &str) -> Option<BoardSection> {
    f.store
        .read(|s| s.board("p1").and_then(|b| b.sections.get(id).cloned()))
}

fn frame_count(f: &Fixture) -> usize {
    f.store.read(|s| s.board("p1").unwrap().sections.len())
}

/// A frame's box, as create_frame answered it.
fn boxed(made: &Value) -> Rect {
    let n = |key: &str| made[key].as_f64().unwrap();
    Rect {
        x: n("x"),
        y: n("y"),
        w: n("w"),
        h: n("h"),
    }
}

fn centre_in(frame: Rect, (x, y): (f64, f64)) -> bool {
    let (cx, cy) = (x + 108.0, y + 108.0);
    cx >= frame.x && cx <= frame.x + frame.w && cy >= frame.y && cy <= frame.y + frame.h
}

#[tokio::test]
async fn frames_things_where_they_are_and_list_board_lists_the_frame() {
    let f = Fixture::new();
    f.furnish();
    put_note(&f, "n2", 900.0, 600.0);
    let made = f
        .handlers
        .create_frame(
            "p1",
            "s1",
            &json!({ "name": "  Release ideas ", "around": ["n1", "n2", "n1"] }),
        )
        .unwrap();
    assert_eq!(board_events(&f.events), changed("p1"));
    // FRAME-020: 24 at the sides and bottom, the 44-unit header on top, and
    // nothing moved: the box takes in nothing else.
    let id = made["frame_id"].as_str().unwrap().to_owned();
    assert_eq!(
        made,
        json!({ "frame_id": id, "x": 576.0, "y": 556.0, "w": 564.0, "h": 284.0, "holds": ["n1", "n2"] })
    );
    let saved = frame(&f, &id).unwrap();
    assert_eq!(
        (
            saved.name.as_str(),
            saved.color,
            saved.x,
            saved.y,
            saved.w,
            saved.h,
            saved.created_at
        ),
        (
            "Release ideas",
            FolderColor::Blue,
            576.0,
            556.0,
            Some(564.0),
            Some(284.0),
            NOW
        )
    );
    assert_eq!((note_at(&f, "n1"), note_at(&f, "n2")), ((600.0, 600.0), (900.0, 600.0)));

    // FRAME-040: list_board lists it, so its id works in the other tools.
    let listed = f.handlers.list_board("p1", "s1").unwrap();
    assert_eq!(
        listed["frames"],
        json!([{ "id": id, "name": "Release ideas", "x": 576.0, "y": 556.0, "w": 564.0, "h": 284.0 }])
    );

    // FRAME-021: the next frame takes the next colour, unless it's given one;
    // "self" frames this session's card.
    let mine = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Me", "around": ["self"] }))
        .unwrap();
    assert_eq!(
        boxed(&mine),
        Rect {
            x: 1976.0,
            y: -44.0,
            w: 336.0,
            h: 284.0
        }
    );
    assert_eq!(
        frame(&f, mine["frame_id"].as_str().unwrap()).unwrap().color,
        FolderColor::Purple
    );
    let green = f
        .handlers
        .create_frame(
            "p1",
            "s1",
            &json!({ "name": "Deploys", "around": ["v1"], "color": "green" }),
        )
        .unwrap();
    assert_eq!(
        frame(&f, green["frame_id"].as_str().unwrap()).unwrap().color,
        FolderColor::Green
    );
}

#[tokio::test]
async fn moves_things_together_first_when_the_frame_round_them_would_take_in_others() {
    let f = Fixture::new();
    put_note(&f, "n1", 600.0, 1200.0);
    put_note(&f, "between", 900.0, 1200.0);
    put_note(&f, "n2", 1200.0, 1200.0);
    let made = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Ideas", "around": ["n1", "n2"] }))
        .unwrap();
    assert_eq!(made["moved"], json!(["n1", "n2"]));
    let frame = boxed(&made);
    // Packed in a row, 32 apart, in a frame that fits them.
    assert_eq!((frame.w, frame.h), (512.0, 284.0));
    let (n1, n2) = (note_at(&f, "n1"), note_at(&f, "n2"));
    assert_eq!((n1.0 + 248.0, n1.1), n2);
    assert!(centre_in(frame, n1) && centre_in(frame, n2), "{frame:?} {n1:?} {n2:?}");
    // What was between them stays where it was, out of the frame.
    assert_eq!(note_at(&f, "between"), (900.0, 1200.0));
    let between = Rect {
        x: 900.0,
        y: 1200.0,
        w: 216.0,
        h: 216.0,
    };
    assert!(!intersects(frame, between, 0.0), "{frame:?}");
}

#[tokio::test]
async fn frames_what_is_glued_to_them_and_frames_with_what_is_in_them() {
    let f = Fixture::new();
    put_note(&f, "n1", 600.0, 1200.0);
    put_note(&f, "n2", 1200.0, 1200.0);
    put_note(&f, "in", 2100.0, 1300.0);
    put_note(&f, "between", 900.0, 1200.0);
    f.store.update(|s| {
        let board = s.board_mut("p1");
        let group: nodus_domain::BoardGroup =
            serde_json::from_value(json!({ "id": "g1", "members": ["n1", "n2"], "createdAt": 1 })).unwrap();
        board.groups.insert("g1".into(), group);
        let inner: BoardSection = serde_json::from_value(json!({
            "id": "f0", "name": "Inner", "color": "blue", "x": 2000, "y": 1200, "w": 600, "h": 400, "createdAt": 1
        }))
        .unwrap();
        board.sections.insert("f0".into(), inner);
    });
    // n2 is glued to n1; the frame f0 takes "in" along (FRAME-012). The box
    // round them all would take in "between", so they're moved first.
    let made = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Outer", "around": ["n1", "f0"] }))
        .unwrap();
    assert_eq!(made["holds"], json!(["n1", "f0", "n2"]));
    let moved = ids(&made["moved"]);
    assert_eq!(moved.len(), 4, "{moved:?}");
    assert!(
        ["n1", "n2", "f0", "in"]
            .iter()
            .all(|id| moved.contains(&(*id).to_owned()))
    );
    let outer = boxed(&made);
    let inner = frame(&f, "f0").unwrap();
    // The inner frame keeps its size and what it holds, and sits wholly in the new one.
    let (dx, dy) = (inner.x - 2000.0, inner.y - 1200.0);
    assert_eq!(note_at(&f, "in"), (2100.0 + dx, 1300.0 + dy));
    assert_eq!((inner.w, inner.h), (Some(600.0), Some(400.0)));
    assert!(
        inner.x >= outer.x
            && inner.y >= outer.y
            && inner.x + 600.0 <= outer.x + outer.w
            && inner.y + 400.0 <= outer.y + outer.h,
        "{outer:?} {inner:?}"
    );
    assert!(centre_in(outer, note_at(&f, "n1")) && centre_in(outer, note_at(&f, "n2")));
    assert!(!centre_in(outer, note_at(&f, "between")));
}

#[tokio::test]
async fn puts_an_empty_frame_beside_the_sessions_card_at_a_point_or_inside_a_frame() {
    let f = Fixture::new();
    // FRAME-005's size, beside s1's card at (2000, 0), as a drawing goes.
    let first = f.handlers.create_frame("p1", "s1", &json!({ "name": "Q1" })).unwrap();
    assert_eq!(
        boxed(&first),
        Rect {
            x: 2320.0,
            y: 0.0,
            w: 768.0,
            h: 818.0
        }
    );
    assert!(first.get("holds").is_none() && first.get("moved").is_none());
    // The next keeps clear of it, still beside the card.
    let second = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Q2", "w": 400, "h": 300 }))
        .unwrap();
    let b = boxed(&second);
    assert_eq!((b.w, b.h), (400.0, 300.0));
    assert!(!intersects(b, boxed(&first), GAP / 2.0), "{b:?}");
    assert!(!intersects(
        b,
        Rect {
            x: 2000.0,
            y: 0.0,
            w: 288.0,
            h: 216.0
        },
        GAP / 2.0
    ));
    // At a point, as given; sizes stay within FRAME-002's.
    let at = f
        .handlers
        .create_frame(
            "p1",
            "s1",
            &json!({ "name": "Here", "at": { "x": 100.4, "y": -500 }, "w": 10, "h": 90000 }),
        )
        .unwrap();
    assert_eq!(
        boxed(&at),
        Rect {
            x: 100.0,
            y: -500.0,
            w: 200.0,
            h: 40000.0
        }
    );
    // Inside a frame: its first free slot (FRAME-024), which it grows to hold.
    let q1 = first["frame_id"].as_str().unwrap();
    let small = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Idea A", "at": q1, "w": 300, "h": 200 }))
        .unwrap();
    assert_eq!(
        boxed(&small),
        Rect {
            x: 2344.0,
            y: 44.0,
            w: 300.0,
            h: 200.0
        }
    );
    assert!(small.get("grew").is_none());
    let big = f
        .handlers
        .create_frame("p1", "s1", &json!({ "name": "Idea B", "at": q1 }))
        .unwrap();
    let inner = boxed(&big);
    assert_eq!(big["grew"], q1);
    let grown = frame(&f, q1).unwrap();
    assert_eq!((grown.x, grown.y), (2320.0, 0.0));
    let (w, h) = (grown.w.unwrap(), grown.h.unwrap());
    assert!(
        inner.x >= 2320.0 && inner.y >= 0.0 && inner.x + inner.w + 24.0 <= 2320.0 + w && inner.y + inner.h + 24.0 <= h,
        "{inner:?} in {w}×{h}"
    );
    assert!(!intersects(inner, boxed(&small), 0.0), "{inner:?}");
    assert_eq!(frame_count(&f), 5);
}

#[tokio::test]
async fn refuses_a_frame_it_cant_make_and_changes_nothing() {
    let f = Fixture::new();
    f.furnish();
    put_rail(&f, "code", "Code", 1.0);
    f.store.update(|s| {
        let link: BoardLink = serde_json::from_value(json!({
            "id": "l1", "from": { "node": "s1", "x": 0, "y": 0 }, "to": { "node": "n1", "x": 0, "y": 0 },
            "color": "graphite", "label": "", "createdAt": 1
        }))
        .unwrap();
        s.board_mut("p1").links.insert("l1".into(), link);
    });
    f.handlers
        .draw_on_board("p1", "s1", &json!({ "ink": [{ "kind": "circle", "around": "n1" }] }))
        .unwrap();
    let ink = f
        .store
        .read(|s| s.board("p1").unwrap().ink.as_ref().unwrap()[0].id.clone());
    f.events.take();
    let tries = [
        (json!({}), "name is required: a few words for what the frame holds".to_owned()),
        (json!({ "name": "  " }), "name is required: a few words for what the frame holds".to_owned()),
        (json!({ "name": 4 }), "name must be a string".to_owned()),
        (json!({ "name": "x".repeat(81) }), "name is too long: at most 80 characters".to_owned()),
        (
            json!({ "name": "A", "color": "teal" }),
            "color must be blue, purple, pink, red, orange, yellow, green or graphite".to_owned(),
        ),
        (json!({ "name": "A", "around": "n1" }), "around must be a list of ids from list_board".to_owned()),
        (
            json!({ "name": "A", "around": ["nope"] }),
            "around[0]: there’s nothing with the id “nope” on this board; list_board lists what’s there".to_owned(),
        ),
        // The first problem, before anything moves or is made.
        (
            json!({ "name": "A", "around": ["n1", "s2", "gone"] }),
            "around[2]: there’s nothing with the id “gone” on this board; list_board lists what’s there".to_owned(),
        ),
        (
            json!({ "name": "A", "around": ["n1", 5] }),
            "around[1] must be an id from list_board, or “self”".to_owned(),
        ),
        (
            json!({ "name": "A", "around": ["code"] }),
            "around[0]: “code” is a rail, which can’t go in a frame".to_owned(),
        ),
        (
            json!({ "name": "A", "around": ["l1"] }),
            "around[0]: “l1” is a link, which can’t go in a frame; frame what it joins".to_owned(),
        ),
        (json!({ "name": "A", "around": [ink] }), format!("around[0]: “{ink}” is ink, which can’t go in a frame")),
        (
            json!({ "name": "A", "around": ["old"] }),
            "around[0]: “old” isn’t drawn on the board right now (an archived card, an action run or a note stuck to a card can’t go in a frame)".to_owned(),
        ),
        (
            json!({ "name": "A", "around": ["n1"], "at": { "x": 0, "y": 0 } }),
            "A frame round things fits them where they are, so it takes no at, w or h; leave around out for an empty frame".to_owned(),
        ),
        (
            json!({ "name": "A", "around": ["n1"], "w": 900 }),
            "A frame round things fits them where they are, so it takes no at, w or h; leave around out for an empty frame".to_owned(),
        ),
        (
            json!({ "name": "A", "at": "nope" }),
            "at: there’s no frame with the id “nope” on this board; list_board lists the frames".to_owned(),
        ),
        (
            json!({ "name": "A", "at": "n1" }),
            "at: “n1” isn’t a frame; at takes a frame’s id from list_board, or {\"x\": …, \"y\": …}".to_owned(),
        ),
        (
            json!({ "name": "A", "at": { "x": 1 } }),
            "at must be {\"x\": …, \"y\": …} in board coordinates as list_board gives them, or a frame’s id from list_board".to_owned(),
        ),
        (json!({ "name": "A", "w": "big" }), "w must be a number".to_owned()),
    ];
    for (args, expected) in tries {
        assert_eq!(err(f.handlers.create_frame("p1", "s1", &args)), expected, "{args}");
    }
    // A session with no card on the board has no "self" to frame.
    assert_eq!(
        err(f
            .handlers
            .create_frame("p1", "nobody", &json!({ "name": "A", "around": ["self"] }))),
        "around[0]: this session has no card on the board to frame"
    );
    assert_eq!(frame_count(&f), 0);
    assert_eq!(note_at(&f, "n1"), (600.0, 600.0));
    assert_eq!(f.node("p1", "s2").map(|n| (n.x, n.y)), Some((600.0, 0.0)));
    assert!(f.events.take().is_empty());
}

#[tokio::test]
async fn frames_two_notes_through_the_server_end_to_end() {
    let f = Fixture::new();
    put_note(&f, "n1", 600.0, 600.0);
    put_note(&f, "n2", 900.0, 600.0);
    let server = McpServer::new("1.0.41", Some(f.handlers));
    let call = |id: i64, name: &str, args: Value| json!({ "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let made = server
        .answer(
            "s1",
            &call(1, "create_frame", json!({ "name": "Ideas", "around": ["n1", "n2"] })),
        )
        .await;
    assert!(made["result"].get("isError").is_none(), "{made}");
    let made: Value = serde_json::from_str(made["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let listed = server.answer("s1", &call(2, "list_board", json!({}))).await;
    let listed: Value = serde_json::from_str(listed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed["frames"][0]["id"], made["frame_id"]);
    assert_eq!(listed["frames"][0]["name"], "Ideas");
    let bad = server
        .answer(
            "s1",
            &call(3, "create_frame", json!({ "name": "X", "around": ["nope"] })),
        )
        .await;
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(
        bad["result"]["content"][0]["text"],
        "around[0]: there’s nothing with the id “nope” on this board; list_board lists what’s there"
    );
}

// ---------------------------------------------------------------------------
// Pictures, ink and the board as a picture (TOOL-111 to TOOL-113)

/// A PNG's first bytes, enough for its kind and size.
fn png_header(w: u32, h: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&w.to_be_bytes());
    png.extend_from_slice(&h.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png
}

/// A whole 1×1 PNG.
const DOT_PNG: [u8; 69] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, 0x49,
    0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

impl Fixture {
    fn pictures(&self) -> std::path::PathBuf {
        self._data.path().join("board-images")
    }

    fn pictures_kept(&self) -> usize {
        std::fs::read_dir(self.pictures()).map_or(0, Iterator::count)
    }

    /// A file in the home folder, by name.
    fn file(&self, name: &str, bytes: &[u8]) -> String {
        let path = self.home.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }
}

#[tokio::test]
async fn puts_up_a_picture_from_a_file_at_its_own_proportions() {
    // TOOL-112
    let f = Fixture::new();
    let wide = f.file("wide.png", &png_header(1200, 600));
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({ "shapes": [
                { "key": "shot", "kind": "image", "path": wide },
                { "kind": "image", "path": wide, "w": 200 }
            ] }),
        )
        .unwrap();
    let shapes: Vec<BoardShape> = f
        .store
        .read(|s| s.board("p1").unwrap().shapes.values().cloned().collect());
    assert_eq!(shapes.len(), 2);
    assert_eq!(shapes[0].id, drawn["shapes"]["shot"].as_str().unwrap());
    assert_eq!(
        (shapes[0].kind, shapes[0].w, shapes[0].h),
        (ShapeKind::Image, 480.0, 240.0)
    );
    assert_eq!((shapes[1].w, shapes[1].h), (200.0, 100.0));
    // Each a copy, under a name of its own, kept with the board's pictures.
    let name = shapes[0].image.clone().unwrap();
    assert!(name.ends_with(".png") && name != shapes[1].image.clone().unwrap());
    assert_eq!(std::fs::read(f.pictures().join(&name)).unwrap(), png_header(1200, 600));
    assert_eq!(shapes[0].by.as_deref(), Some("s1"));

    // What isn't a picture, or isn't there, isn't put up.
    let text = f.file("notes.txt", b"just words");
    assert_eq!(
        err(f
            .handlers
            .draw_on_board("p1", "s1", &json!({ "shapes": [{ "kind": "image", "path": text }] }))),
        format!("shapes[0]: “{text}” isn’t a PNG, JPEG, GIF or WebP picture")
    );
    let missing = f.home.path().join("gone.png").to_string_lossy().into_owned();
    assert_eq!(
        err(f
            .handlers
            .draw_on_board("p1", "s1", &json!({ "shapes": [{ "kind": "image", "path": missing }] }))),
        format!("shapes[0]: there’s no file at “{missing}”")
    );
    // A drawing that fails leaves no copy behind.
    assert_eq!(f.pictures_kept(), 2);
    let failed = f.handlers.draw_on_board(
        "p1",
        "s1",
        &json!({ "shapes": [{ "kind": "image", "path": wide }], "links": [{ "from": "0", "to": "nope" }] }),
    );
    assert!(failed.is_err());
    assert_eq!(f.pictures_kept(), 2);

    // TOOL-115: a picture has no style, and keeps its kind.
    assert_eq!(
        err(f.handlers.draw_on_board(
            "p1",
            "s1",
            &json!({ "shapes": [{ "kind": "image", "path": wide, "edge": "none" }] })
        )),
        "shapes[0]: a picture takes no edge"
    );
    assert_eq!(f.pictures_kept(), 2);
    let shot = drawn["shapes"]["shot"].as_str().unwrap();
    assert_eq!(
        err(f
            .handlers
            .update_drawing("p1", "s1", &json!({ "items": [{ "id": shot, "kind": "rect" }] }))),
        "items[0]: a picture’s kind can’t change; erase it and draw another"
    );
}

#[tokio::test]
async fn a_server_puts_up_no_picture_from_a_sessions_file() {
    // TOOL-112: the session's files aren't the server's to read.
    let f = Fixture::on_a_server();
    let wide = f.file("wide.png", &png_header(1200, 600));
    assert_eq!(
        err(f
            .handlers
            .draw_on_board("p1", "s1", &json!({ "shapes": [{ "kind": "image", "path": wide }] }))),
        "Pictures can’t be put up from a file on a Nodus server’s board yet"
    );
    assert_eq!(f.pictures_kept(), 0);
}

#[tokio::test]
async fn draws_ink_marks_on_and_around_what_is_on_the_board() {
    // TOOL-113: s1's card is at (2000, 0), 288 × 216.
    let f = Fixture::new();
    f.furnish();
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "shapes": [{ "key": "api", "kind": "rect", "text": "API", "x": 0, "y": 0 }],
                "at": { "x": 2600, "y": 0 },
                "ink": [
                    { "kind": "circle", "around": "self", "color": "red" },
                    { "kind": "underline", "under": "n1" },
                    { "kind": "arrow", "from": "self", "to": "api", "color": "blue", "size": 2 },
                    { "kind": "text", "text": "start here", "beside": "api" },
                    { "kind": "pen", "points": [[0, 0], { "x": 10, "y": 5 }, [20, 0]] },
                    { "kind": "rect", "around": ["s1", "s2"] }
                ]
            }),
        )
        .unwrap();
    let ids = ids(&drawn["ink"]);
    assert_eq!(ids.len(), 6);
    let ink = f.store.read(|s| s.board("p1").unwrap().ink.clone().unwrap());
    let kinds: Vec<&str> = ink.iter().map(|s| s.kind.as_str()).collect();
    assert_eq!(kinds, ["pen", "pen", "arrow", "text", "pen", "rect"]);
    assert!(ink.iter().all(|s| s.by() == Some("s1")));
    // The circle goes round the card; the arrow leaves its right edge for the box.
    let circle = &ink[0];
    let xs: Vec<f64> = circle.points.iter().step_by(2).copied().collect();
    assert!(xs.iter().copied().fold(f64::INFINITY, f64::min) < 2000.0);
    assert!(xs.iter().copied().fold(f64::NEG_INFINITY, f64::max) > 2288.0);
    assert_eq!(circle.color, InkColor::Red);
    let arrow = &ink[2];
    assert!(
        arrow.points[0] > 2288.0 && arrow.points[2] < 2600.0,
        "{:?}",
        arrow.points
    );
    assert_eq!(arrow.size, 2.0);
    assert_eq!(ink[3].text.as_deref(), Some("start here"));
    assert_eq!(ink[4].points, [0.0, 0.0, 10.0, 5.0, 20.0, 0.0]);
    // The box spans both cards, s2 at (600, 0).
    assert!(ink[5].points[0] < 600.0 && ink[5].points[2] > 2288.0);

    // list_board says what each points at and goes around, and whose it is.
    let listed = f.handlers.list_board("p1", "s1").unwrap();
    let listed_ink = listed["ink"].as_array().unwrap();
    assert_eq!(listed_ink.len(), 6);
    assert_eq!(
        listed_ink[0]["around"],
        json!([{ "id": "s1", "kind": "card", "name": "New session" }])
    );
    assert_eq!(listed_ink[2]["from"]["id"], "s1");
    assert_eq!(listed_ink[2]["to"]["name"], "API");
    assert_eq!(listed_ink[3]["text"], "start here");
    assert!(listed_ink.iter().all(|s| s["yours"] == true));
    let theirs = f.handlers.list_board("p1", "s2").unwrap();
    assert!(
        theirs["ink"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s.get("yours").is_none())
    );

    // Ink isn't changed in place, but it's erased by id.
    assert_eq!(
        err(f
            .handlers
            .update_drawing("p1", "s1", &json!({ "items": [{ "id": ids[0], "x": 5 }] }))),
        format!(
            "items[0]: “{}” is ink, which update_drawing doesn’t change; erase it and draw it again",
            ids[0]
        )
    );
    let erased = f
        .handlers
        .erase_from_board("p1", "s1", &json!({ "ids": [ids[0], ids[1]] }))
        .unwrap();
    assert_eq!(erased["erased"], json!([ids[0], ids[1]]));
    assert_eq!(f.store.read(|s| s.board("p1").unwrap().ink.as_ref().unwrap().len()), 4);
}

#[tokio::test]
async fn looks_at_the_board_as_a_picture_tagging_what_is_on_it() {
    // TOOL-111
    let f = Fixture::new();
    f.furnish();
    std::fs::create_dir_all(f.pictures()).unwrap();
    std::fs::write(f.pictures().join("dot.png"), DOT_PNG).unwrap();
    f.store.update(|s| {
        let board = s.board_mut("p1");
        let picture: BoardShape = serde_json::from_value(json!({
            "id": "pic", "kind": "image", "x": 2000, "y": 400, "w": 200, "h": 200,
            "color": "graphite", "image": "dot.png", "createdAt": 1
        }))
        .unwrap();
        board.shapes.insert("pic".into(), picture);
    });
    f.handlers
        .draw_on_board("p1", "s1", &json!({ "ink": [{ "kind": "circle", "around": "pic" }] }))
        .unwrap();

    let whole = f.handlers.look_at_board("p1", "s1", &json!({})).unwrap();
    assert!(whole.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let (w, h) = nodus_board::pictures::picture_size(&whole.png).unwrap();
    assert!(w.max(h) <= 1568 && w.max(h) >= 1500, "{w} × {h}");
    let tags = whole.key["tags"].as_object().unwrap();
    let tagged = |id: &str| {
        tags.iter()
            .find(|(_, t)| t["id"] == id)
            .map(|(tag, t)| (tag.clone(), t.clone()))
    };
    let (tag, own) = tagged("s1").unwrap();
    assert!(tag.starts_with('c') && own["this_session"] == true, "{own}");
    assert_eq!(tagged("s2").unwrap().1["kind"], "card");
    assert!(tagged("n1").unwrap().0.starts_with('n'));
    assert!(tagged("v1").unwrap().0.starts_with('v'));
    assert_eq!(tagged("pic").unwrap().0, "p1");
    assert_eq!(tagged("pic").unwrap().1["kind"], "picture");
    assert!(tags.iter().any(|(tag, t)| tag.starts_with('i') && t["kind"] == "ink"));

    // Around something: its box and the margin, and only what's in it.
    let near = f
        .handlers
        .look_at_board("p1", "s1", &json!({ "around": "pic", "margin": 50 }))
        .unwrap();
    assert_eq!(
        near.key["area"],
        json!({ "x": 1950.0, "y": 350.0, "w": 300.0, "h": 300.0 })
    );
    assert_eq!(near.key["scale"], 2.0);
    assert!(near.key["tags"].as_object().unwrap().values().all(|t| t["id"] != "s2"));
    let area = f
        .handlers
        .look_at_board("p1", "s1", &json!({ "area": { "x": 0, "y": 0, "w": 3136, "h": 100 } }))
        .unwrap();
    assert_eq!(area.key["scale"], 0.5);
    assert_eq!(nodus_board::pictures::picture_size(&area.png), Some((1568, 50)));

    let cases = [
        (
            json!({ "area": { "x": 0, "y": 0, "w": 10, "h": 10 }, "around": "s1" }),
            "give area or around, not both",
        ),
        (
            json!({ "area": { "x": 0, "y": 0, "w": 0, "h": 10 } }),
            "area must be {\"x\": …, \"y\": …, \"w\": …, \"h\": …} in board coordinates as list_board gives them, w and h above 0",
        ),
        (
            json!({ "around": "nope" }),
            "“nope” isn’t drawn on this board; list_board lists what’s there",
        ),
        (
            json!({ "around": 5 }),
            "around must be an id from list_board, a list of them, or \"self\"",
        ),
        (
            json!({ "margin": -1 }),
            "margin must be a number of board units, 0 or more",
        ),
    ];
    for (args, message) in cases {
        assert_eq!(err(f.handlers.look_at_board("p1", "s1", &args)), message, "{args}");
    }
}

#[tokio::test]
async fn looks_at_shapes_of_every_kind_and_style_and_links_with_their_heads_and_labels() {
    // TOOL-115
    let f = Fixture::new();
    let mut shapes = Vec::new();
    for (i, kind) in ["rect", "ellipse", "diamond", "cylinder", "parallelogram", "hexagon"]
        .into_iter()
        .enumerate()
    {
        let x = i * 220;
        shapes.push(json!({ "key": kind, "kind": kind, "text": kind, "x": x, "y": 0 }));
        shapes.push(json!({
            "kind": kind, "text": "light", "x": x, "y": 160,
            "fill": "none", "edge": "dashed", "text_size": "s", "bold": false
        }));
        shapes.push(json!({ "kind": kind, "text": "big", "x": x, "y": 320, "edge": "none", "text_size": "l" }));
    }
    shapes.push(json!({ "kind": "text", "text": "Big words", "text_size": "l", "x": 0, "y": 480 }));
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({
                "at": { "x": 0, "y": 600 },
                "shapes": shapes,
                "links": [
                    { "from": "rect", "to": "ellipse", "labels": [{ "text": "one" }, { "text": "two" }] },
                    { "from": "ellipse", "to": "diamond", "route": "elbow", "start": "open", "end": "dot", "dashed": true },
                    { "from": "diamond", "to": "cylinder", "route": "straight", "start": "bar", "end": "none", "label": "reads" },
                    { "from": "cylinder", "to": "parallelogram", "start": "arrow" }
                ]
            }),
        )
        .unwrap();
    let look = f
        .handlers
        .look_at_board("p1", "s1", &json!({ "area": drawn["area"] }))
        .unwrap();
    assert!(look.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let tags = look.key["tags"].as_object().unwrap();
    assert_eq!(tags.keys().filter(|t| t.starts_with('s')).count(), 19);
    // A link's tag is named by its first label.
    let links = ids(&drawn["links"]);
    let named = |id: &str| tags.values().find(|t| t["id"] == id).map(|t| t.get("name").cloned());
    assert_eq!(named(&links[0]), Some(Some(json!("one"))));
    assert_eq!(named(&links[1]), Some(None));
    assert_eq!(named(&links[2]), Some(Some(json!("reads"))));
    assert!(named(&links[3]).is_some());
}

/// RAIL-135, RAIL-140: list_board lists the rails, with their links, and
/// neither tool lists a session working for one.
#[tokio::test]
async fn lists_rails_and_leaves_their_sessions_out() {
    use nodus_domain::{BoardRail, Transfer};
    let f = Fixture::new();
    f.furnish();
    let mut worker = node("worker", 0.0);
    worker.set_rail(Some("code"));
    worker.set_ticket(Some("t1"));
    f.add("p1", worker);
    let code = BoardRail::new("code", "Code", 0.0, 1000.0, 1.0);
    let review = BoardRail::new("review", "Review", 400.0, 1000.0, 2.0);
    f.store.update(|s| {
        let board = s.board_mut("p1");
        board.rails.insert("code".into(), code);
        board.rails.insert("review".into(), review);
    });
    let ticket = f
        .board
        .add_ticket(
            "p1",
            "code",
            &nodus_board::rails::NewTicket::from_you("Add the CSV export"),
        )
        .unwrap();
    assert_eq!(ticket.number, 1);
    let drawn = f
        .handlers
        .draw_on_board(
            "p1",
            "s1",
            &json!({ "links": [{ "from": "code", "to": "review" }, { "from": "code", "to": "n1" }] }),
        )
        .unwrap();
    let links = ids(&drawn["links"]);
    assert_eq!(f.link(&links[0]).unwrap().transfer, Some(Transfer::Move));
    assert_eq!(f.link(&links[1]).unwrap().transfer, None);

    let listed = f.handlers.list_board("p1", "s1").unwrap();
    assert_eq!(
        listed["rails"],
        json!([
            { "id": "code", "name": "Code", "x": 0.0, "y": 1000.0, "w": 424.0, "h": 470.0, "tickets": 1 },
            { "id": "review", "name": "Review", "x": 400.0, "y": 1000.0, "w": 424.0, "h": 470.0, "tickets": 0 }
        ])
    );
    assert_eq!(
        listed["links"][0]["to"],
        json!({ "id": "review", "kind": "rail", "name": "Review" })
    );
    let cards: Vec<&str> = listed["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert!(!cards.contains(&"worker"), "{cards:?}");
    let sessions = f.handlers.list_sessions("p1", "s1", true).unwrap();
    assert!(sessions.as_array().unwrap().iter().all(|s| s["id"] != "worker"));
    // A board without rails lists none.
    assert!(f.handlers.list_board("p2", "d1").unwrap().get("rails").is_none());
}

/// The core's side of create_session (TOOL-117): the board starts the
/// session, with a launcher that only records what it started.
#[derive(Default)]
struct FakeLaunches(Mutex<Vec<String>>);

impl nodus_board::Launcher for FakeLaunches {
    fn start_new(&self, start: nodus_board::StartNew) -> BoardFuture<'_, Result<(), String>> {
        let prompt = start.initial_prompt.unwrap_or_default();
        self.0
            .lock()
            .unwrap()
            .push(format!("{}:{prompt}", start.node.session_id));
        Box::pin(async { Ok(()) })
    }
    fn resume_with_prompt(&self, _resume: nodus_board::Resume) -> BoardFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn type_prompt(&self, _session_id: &str, _text: &str) {}
}

struct FakeStarter {
    board: Arc<Board>,
    launches: FakeLaunches,
}

impl nodus_tools::SessionStarter for FakeStarter {
    fn start_session<'a>(
        &'a self,
        project_id: &'a str,
        by: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            self.board
                .start_from_session(project_id, by, args, &self.launches)
                .await
        })
    }
}

impl Fixture {
    /// The handlers on this fixture's store and board, with `starter` as
    /// the core's side of create_session.
    fn handlers_with_starter(&self, starter: Option<Arc<FakeStarter>>, on_server: bool) -> StoreHandlers {
        StoreHandlers::new(StoreHandlersConfig {
            store: Arc::clone(&self.store),
            board: Arc::clone(&self.board),
            sessions: Arc::clone(&self.sessions) as Arc<dyn BoardSessions>,
            events: Arc::clone(&self.events) as Arc<dyn EventSink>,
            projects: Arc::new(Adder(Arc::clone(&self.store))),
            coordinators: None,
            starter: starter.map(|s| s as Arc<dyn nodus_tools::SessionStarter>),
            rails: None,
            docs: None,
            views: Arc::new(NoViews),
            clock: Arc::new(|| NOW),
            home: Some(self.home.path().to_owned()),
            on_server,
            pictures: Vec::new(),
        })
    }
}

/// TOOL-117: create_session starts a session beside the caller's card that
/// says who started it, and one started that way starts only a few more.
#[tokio::test]
async fn create_session_starts_a_session_beside_the_caller_that_says_who_started_it() {
    let f = Fixture::new();
    let starter = Arc::new(FakeStarter {
        board: Arc::clone(&f.board),
        launches: FakeLaunches::default(),
    });
    let handlers = f.handlers_with_starter(Some(Arc::clone(&starter)), false);
    let made = handlers
        .create_session("p1", "s1", &json!({ "prompt": "Check the build.", "title": "Build" }))
        .await
        .unwrap();
    let id = made["session_id"].as_str().unwrap().to_owned();
    let node = f.node("p1", &id).unwrap();
    assert_eq!(node.started_by().as_deref(), Some("s1"));
    assert_eq!(node.title.as_deref(), Some("Build"));
    assert!(
        node.x > 2000.0 || node.y != 0.0,
        "beside s1, not on it: {}, {}",
        node.x,
        node.y
    );
    assert_eq!(*starter.launches.0.lock().unwrap(), [format!("{id}:Check the build.")]);
    // Its errors are Claude's to read.
    let err = handlers
        .create_session("p1", "s1", &json!({ "title": "X" }))
        .await
        .unwrap_err();
    assert_eq!(
        err.0,
        "prompt is required: the new session’s first message, its whole brief"
    );
    // The started session may start two, and then no more.
    for _ in 0..nodus_board::started::STARTS_MAX {
        handlers
            .create_session("p1", &id, &json!({ "prompt": "Go." }))
            .await
            .unwrap();
    }
    let err = handlers
        .create_session("p1", &id, &json!({ "prompt": "Go." }))
        .await
        .unwrap_err();
    assert!(
        err.0
            .starts_with("You were started by another session, so you can start at most 2"),
        "{}",
        err.0
    );

    // Not on a Nodus server, and not where nothing starts sessions.
    for handlers in [
        f.handlers_with_starter(Some(Arc::clone(&starter)), true),
        f.handlers_with_starter(None, false),
    ] {
        let err = handlers
            .create_session("p1", "s1", &json!({ "prompt": "Go." }))
            .await
            .unwrap_err();
        assert_eq!(err.0, nodus_tools::NO_SESSIONS_STARTED);
    }

    // SRV-243, COORD-064: on a server, the board's coordinator may, and
    // no other session: not even one it started.
    f.store.update(|s| {
        s.board_mut("p1")
            .coordinators
            .insert("s1".into(), nodus_domain::BoardCoordinator::new("s1", NOW));
    });
    let on_server = f.handlers_with_starter(Some(Arc::clone(&starter)), true);
    let made = on_server
        .create_session("p1", "s1", &json!({ "prompt": "Check the deploy." }))
        .await
        .unwrap();
    let helper = made["session_id"].as_str().unwrap().to_owned();
    assert_eq!(f.node("p1", &helper).unwrap().started_by().as_deref(), Some("s1"));
    let err = on_server
        .create_session("p1", &helper, &json!({ "prompt": "Go." }))
        .await
        .unwrap_err();
    assert_eq!(err.0, nodus_tools::NO_SESSIONS_STARTED);
    assert_eq!(
        starter.launches.0.lock().unwrap().len(),
        2 + nodus_board::started::STARTS_MAX
    );
}

/// A rail on p1, named after its id, made at `at`.
fn put_rail(f: &Fixture, id: &str, name: &str, at: f64) {
    let rail = nodus_domain::BoardRail::new(id, name, 0.0, 1000.0, at);
    f.store.update(|s| {
        s.board_mut("p1").rails.insert(id.into(), rail);
    });
}

/// What the core's side of the rails was asked: the rails to give a brain,
/// by id, and the boards whose rails to step. Giving a brain fails with
/// `fail` when it's set.
#[derive(Default)]
struct FakeRails {
    brains: Mutex<Vec<String>>,
    stepped: Mutex<Vec<String>>,
    fail: Option<String>,
}

impl nodus_tools::RailTools for FakeRails {
    fn tickets_changed(&self, project_id: &str) {
        self.stepped.lock().unwrap().push(project_id.to_owned());
    }
    fn brain_tool<'a>(
        &'a self,
        _brain: &'a str,
        tool: &'a str,
        _args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Err(format!("{tool} isn’t faked here")) })
    }
    fn mark_done<'a>(
        &'a self,
        _project_id: &'a str,
        _self_id: &'a str,
        _args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async { Err("mark_ticket_done isn’t faked here".to_owned()) })
    }
    fn give_brain<'a>(&'a self, _project_id: &'a str, rail_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.brains.lock().unwrap().push(rail_id.to_owned());
        let fail = self.fail.clone();
        Box::pin(async move { fail.map_or(Ok(()), Err) })
    }
}

impl Fixture {
    /// The handlers on this fixture's store and board, with `rails` as the
    /// core's side of the rails.
    fn handlers_with_rails(&self, rails: Arc<FakeRails>) -> StoreHandlers {
        StoreHandlers::new(StoreHandlersConfig {
            store: Arc::clone(&self.store),
            board: Arc::clone(&self.board),
            sessions: Arc::clone(&self.sessions) as Arc<dyn BoardSessions>,
            events: Arc::clone(&self.events) as Arc<dyn EventSink>,
            projects: Arc::new(Adder(Arc::clone(&self.store))),
            coordinators: None,
            starter: None,
            rails: Some(rails as Arc<dyn nodus_tools::RailTools>),
            docs: None,
            views: Arc::new(NoViews),
            clock: Arc::new(|| NOW),
            home: Some(self.home.path().to_owned()),
            on_server: false,
            pictures: Vec::new(),
        })
    }

    /// p1's links, oldest first.
    fn links(&self) -> Vec<BoardLink> {
        self.store
            .read(|s| s.board("p1").unwrap().links.values().cloned().collect())
    }
}

/// The id create_rail answered with.
fn rail_id(made: &Value) -> String {
    made["id"].as_str().unwrap().to_owned()
}

/// RAIL-151: create_rail makes a rail as New › Rail does, with the name,
/// job, processor and pace it's given and an arrow to a rail already
/// there, and answers the rail as list_rails gives it.
#[tokio::test]
async fn create_rail_makes_a_rail_with_its_job_and_an_arrow_to_a_rail_there() {
    let f = Fixture::new();
    put_rail(&f, "release", "Release", 1.0);
    let job = "Review the pull request, fix what you find, and approve it.";
    let made = f
        .handlers
        .create_rail(
            "p1",
            "s1",
            &json!({
                "name": " Review ",
                "job": format!(" {job} "),
                "processor": "session",
                "pace": 1,
                "after": [{ "rail": "release", "transfer": "copy" }]
            }),
        )
        .await
        .unwrap();
    let id = rail_id(&made);
    assert_eq!(
        made,
        json!({ "id": id, "name": "Review", "mode": "simple", "pace": 1, "processor": "session", "job": job,
                "after": [{ "rail": "Release", "transfer": "copy" }] })
    );
    let rail = f.board.rail("p1", &id).unwrap();
    assert_eq!((rail.w, rail.h, rail.created_at), (424.0, 470.0, NOW));
    assert_eq!(rail.brain_id, None);
    // Its arrow runs from it to Release, drawn by the session.
    let links = f.links();
    assert_eq!(links.len(), 1);
    assert_eq!(
        (links[0].from.node.as_deref(), links[0].to.node.as_deref()),
        (Some(id.as_str()), Some("release"))
    );
    assert_eq!(links[0].transfer, Some(nodus_domain::Transfer::Copy));
    assert_eq!((links[0].by.as_deref(), links[0].created_at), (Some("s1"), NOW));
    assert_eq!(f.events.take(), changed("p1"));
    // list_rails lists it as it answered, with no tickets yet.
    let listed = f.handlers.list_rails("p1").unwrap();
    let mut review = listed["rails"][1].clone();
    assert_eq!(review["tickets"], json!([]));
    review.as_object_mut().unwrap().remove("tickets");
    assert_eq!(review, made);
}

/// RAIL-151: given only a name, it's New › Rail's rail (simple, 2 at a
/// time, a fresh session for each ticket), beside the caller's card, and
/// an arrow given no transfer moves (RAIL-101).
#[tokio::test]
async fn create_rail_defaults_to_new_rails_rail_beside_the_callers_card() {
    let f = Fixture::new();
    let made = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Code" }))
        .await
        .unwrap();
    let code = rail_id(&made);
    assert_eq!(
        made,
        json!({ "id": code, "name": "Code", "mode": "simple", "pace": 2, "processor": "fresh", "after": [] })
    );
    let rail = f.board.rail("p1", &code).unwrap();
    assert_eq!((rail.job.as_deref(), rail.paused.as_ref()), (None, None));
    let card = f.card_rect("s1");
    assert_eq!((rail.x, rail.y), (card.x + card.w + GAP, card.y), "beside its card");

    // The next one, its arrow named by a lone name, goes clear of it.
    let next = f
        .handlers
        .create_rail(
            "p1",
            "s1",
            &json!({ "name": "Review", "after": ["code"], "brain": false }),
        )
        .await
        .unwrap();
    assert_eq!(next["after"], json!([{ "rail": "Code", "transfer": "move" }]));
    let review = f.board.rail("p1", &rail_id(&next)).unwrap();
    assert!(!intersects(rail.rect(), review.rect(), 0.0), "{review:?}");
    assert_eq!(f.links()[0].transfer, Some(nodus_domain::Transfer::Move));
    // A transfer may be named as its chip says it, and a rail named twice
    // gets one arrow.
    let ship = f
        .handlers
        .create_rail(
            "p1",
            "s1",
            &json!({ "name": "Ship", "after": [{ "rail": "Review", "transfer": "copies" }, "review"] }),
        )
        .await
        .unwrap();
    assert_eq!(ship["after"], json!([{ "rail": "Review", "transfer": "copy" }]));
    assert_eq!(f.links().len(), 2);
}

/// RAIL-151, RAIL-120: asked for a brain, the core gives it one as Give it
/// a brain does; one that can't start leaves it simple, and says why.
#[tokio::test]
async fn create_rail_gives_it_a_brain_when_asked() {
    let f = Fixture::new();
    let rails = Arc::new(FakeRails::default());
    let handlers = f.handlers_with_rails(Arc::clone(&rails));
    let made = handlers
        .create_rail("p1", "s1", &json!({ "name": "Review", "brain": true }))
        .await
        .unwrap();
    assert_eq!(made["mode"], "brain");
    assert!(made.get("brain").is_none());
    assert_eq!(*rails.brains.lock().unwrap(), [rail_id(&made)]);
    // Not asked, it has none.
    handlers
        .create_rail("p1", "s1", &json!({ "name": "Code" }))
        .await
        .unwrap();
    assert_eq!(rails.brains.lock().unwrap().len(), 1);
    // One that can't start.
    let failing = Arc::new(FakeRails {
        fail: Some("Couldn’t start its brain: claude isn’t installed.".into()),
        ..FakeRails::default()
    });
    let made = f
        .handlers_with_rails(failing)
        .create_rail("p1", "s1", &json!({ "name": "Plan", "brain": true }))
        .await
        .unwrap();
    assert_eq!(made["mode"], "simple");
    assert_eq!(
        made["brain"],
        "Couldn’t start its brain: claude isn’t installed. It’s a simple rail; the user can give it a brain from its menu."
    );
    assert!(f.board.rail("p1", &rail_id(&made)).is_some(), "the rail stays");
}

/// RAIL-151: a name another rail on the board has (case and spaces at the
/// ends aside) is refused, as are arrows to rails that aren't there; and
/// nothing is made.
#[tokio::test]
async fn create_rail_refuses_a_name_in_use_and_arrows_to_rails_not_there() {
    let f = Fixture::new();
    assert_eq!(
        err(f
            .handlers
            .create_rail("p1", "s1", &json!({ "name": "Code", "after": ["Ship"] }))
            .await),
        "after[0]: there’s no rail called “Ship”. This board has no other rails yet, so leave after out."
    );
    put_rail(&f, "code", "Code", 1.0);
    put_rail(&f, "review", "Review", 2.0);
    for name in ["Review", "  review ", "REVIEW"] {
        assert_eq!(
            err(f.handlers.create_rail("p1", "s1", &json!({ "name": name })).await),
            "There’s a rail called “Review” on this board already. Give this one another name, or use that one."
        );
    }
    assert_eq!(
        err(f
            .handlers
            .create_rail(
                "p1",
                "s1",
                &json!({ "name": "Release", "after": [{ "rail": "code" }, { "rail": "Ship", "transfer": "move" }] }),
            )
            .await),
        "after[1]: there’s no rail called “Ship”. Its rails: Code, Review."
    );
    assert_eq!(f.board.rails_and_tickets("p1").0.len(), 2);
    assert!(f.links().is_empty());
    assert!(f.events.take().is_empty());
}

/// RAIL-151: what it can't take is refused, saying why, and nothing is
/// made; a full board, and a server's, make none.
#[tokio::test]
async fn create_rail_says_what_is_wrong_with_what_it_was_given() {
    let f = Fixture::new();
    put_rail(&f, "code", "Code", 1.0);
    let pace = "The pace is a whole number from 1 to 8";
    let after = "after must be a list of the rails its arrows lead to, each a rail’s name from list_rails or {\"rail\": …, \"transfer\": \"move\" or \"copy\"}";
    let at = "at must be {\"x\": …, \"y\": …} in board coordinates as list_board gives them, or a frame’s id from list_board";
    for (args, said) in [
        (
            json!({}),
            "name is required: a word or two for what the rail does, such as Review",
        ),
        (
            json!({ "name": "  " }),
            "name is required: a word or two for what the rail does, such as Review",
        ),
        (json!({ "name": 5 }), "name must be a string"),
        (
            json!({ "name": "x".repeat(61) }),
            "name is too long: at most 60 characters",
        ),
        (
            json!({ "name": "R", "job": 5 }),
            "job must be a string: what the rail does with each ticket",
        ),
        (
            json!({ "name": "R", "job": "x".repeat(2001) }),
            "job is too long: at most 2000 characters",
        ),
        (
            json!({ "name": "R", "processor": "many" }),
            "processor must be fresh (a fresh session for each ticket), session (one session takes them in turn) or none (no session: tickets pass straight on)",
        ),
        (json!({ "name": "R", "pace": 0 }), pace),
        (json!({ "name": "R", "pace": 2.5 }), pace),
        (json!({ "name": "R", "pace": 9 }), pace),
        (json!({ "name": "R", "pace": "2" }), pace),
        (json!({ "name": "R", "brain": "yes" }), "brain must be true or false"),
        (json!({ "name": "R", "after": "Code" }), after),
        (json!({ "name": "R", "after": [5] }), after),
        (
            json!({ "name": "R", "after": [{ "transfer": "move" }] }),
            "after[0]: rail is required: a rail’s name from list_rails",
        ),
        (
            json!({ "name": "R", "after": [{ "rail": "Code", "transfer": "send" }] }),
            "after[0]: transfer must be move or copy",
        ),
        (json!({ "name": "R", "at": { "x": 1 } }), at),
        (json!({ "name": "R", "at": 5 }), at),
        (
            json!({ "name": "R", "at": "code" }),
            "at: “code” isn’t a frame; at takes a frame’s id from list_board, or {\"x\": …, \"y\": …}",
        ),
        (
            json!({ "name": "R", "at": "f9" }),
            "at: there’s no frame with the id “f9” on this board; list_board lists the frames",
        ),
    ] {
        assert_eq!(err(f.handlers.create_rail("p1", "s1", &args).await), said, "{args}");
    }
    assert_eq!(f.board.rails_and_tickets("p1").0.len(), 1);

    // RAIL-001: a board keeps at most 50 rails.
    f.store.update(|s| {
        for i in 1..50 {
            let rail = nodus_domain::BoardRail::new(&format!("r{i}"), &format!("Rail {i}"), 0.0, 0.0, 2.0);
            s.board_mut("p1").rails.insert(rail.id.clone(), rail);
        }
    });
    assert_eq!(
        err(f.handlers.create_rail("p1", "s1", &json!({ "name": "One more" })).await),
        "A board holds at most 50 rails"
    );
}

/// RAIL-151: at puts it in the nearest free spot to a point, as New rail
/// here does (RAIL-012), or inside a frame, in its first free slot, the
/// frame growing to hold it (FRAME-024).
#[tokio::test]
async fn create_rail_goes_near_a_point_or_inside_a_frame() {
    let f = Fixture::new();
    let near = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Code", "at": { "x": 4000.4, "y": 3000 } }))
        .await
        .unwrap();
    let code = f.board.rail("p1", &rail_id(&near)).unwrap();
    assert_eq!((code.x, code.y), (4000.0, 3000.0));
    // A point taken goes to the nearest free spot instead.
    let moved = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Review", "at": { "x": 4000, "y": 3000 } }))
        .await
        .unwrap();
    let review = f.board.rail("p1", &rail_id(&moved)).unwrap();
    assert!(!intersects(code.rect(), review.rect(), 0.0), "{review:?}");

    let framed = f
        .handlers
        .create_frame(
            "p1",
            "s1",
            &json!({ "name": "Idea", "at": { "x": -3000, "y": 2000 }, "w": 300, "h": 200 }),
        )
        .unwrap();
    let id = framed["frame_id"].as_str().unwrap().to_owned();
    let made = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Idea", "at": id }))
        .await
        .unwrap();
    let rail = f.board.rail("p1", &rail_id(&made)).unwrap();
    assert_eq!((rail.x, rail.y), (-3000.0 + 24.0, 2000.0 + 44.0));
    let grown = frame(&f, &id).unwrap();
    assert_eq!(
        (grown.x, grown.y, grown.w, grown.h),
        (-3000.0, 2000.0, Some(24.0 + 424.0 + 24.0), Some(538.0))
    );
    // The next goes under it, and the frame grows again.
    let next = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Idea review", "at": id }))
        .await
        .unwrap();
    let under = f.board.rail("p1", &rail_id(&next)).unwrap();
    assert_eq!((under.x, under.y), (rail.x, rail.y + 470.0 + GAP));
    assert_eq!(frame(&f, &id).unwrap().h, Some(44.0 + 470.0 + GAP + 470.0 + 24.0));
}

/// RAIL-131, RAIL-132: add_tickets puts tickets on a rail, needing ones on
/// the board and earlier ones in the call; list_rails lists them.
#[tokio::test]
async fn adds_tickets_to_a_rail_and_lists_them() {
    let f = Fixture::new();
    // No rails yet.
    let ticket = json!({ "title": "Export", "brief": "Add the export." });
    assert_eq!(
        err(f.handlers.add_tickets("p1", "s1", &json!({ "tickets": [ticket] }))),
        "This board has no rails yet. The user can add one from New › New rail."
    );
    put_rail(&f, "code", "Code", 1.0);
    // The only rail needs no naming.
    let first = f
        .handlers
        .add_tickets("p1", "s1", &json!({ "tickets": [ticket] }))
        .unwrap();
    assert_eq!(first["rail"], "Code");
    assert_eq!(first["tickets"][0]["number"], "T-1");
    put_rail(&f, "review", "Review", 2.0);
    put_rail(&f, "release", "Release", 3.0);
    assert_eq!(
        err(f.handlers.add_tickets("p1", "s1", &json!({ "tickets": [ticket] }))),
        "Say which rail: Code, Review or Release"
    );
    assert_eq!(
        err(f
            .handlers
            .add_tickets("p1", "s1", &json!({ "rail": "Ship", "tickets": [ticket] }))),
        "There’s no rail called “Ship”. Its rails: Code, Review, Release."
    );
    // Needs: T-1 on the board, and a key earlier in the call.
    let added = f
        .handlers
        .add_tickets(
            "p1",
            "s1",
            &json!({ "rail": " review ", "tickets": [
                { "key": "api", "title": "The API", "brief": "Add the API.", "done_when": ["cargo test passes"], "needs": ["T-1"] },
                { "key": "ui", "title": "The UI", "brief": "Add the UI.", "needs": ["api"], "links": ["RAIL-061"] }
            ] }),
        )
        .unwrap();
    assert_eq!(added["rail"], "Review");
    assert_eq!(added["tickets"][0]["key"], "api");
    assert_eq!(added["tickets"][1]["number"], "T-3");
    let api = added["tickets"][0]["id"].as_str().unwrap().to_owned();
    let ui = f
        .board
        .ticket("p1", added["tickets"][1]["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(ui.needs, vec![api.clone()]);
    assert_eq!(ui.source.kind, nodus_domain::TicketSourceKind::Session);
    assert_eq!(ui.source.id.as_deref(), Some("s1"));
    // The errors, with nothing added.
    for (args, said) in [
        (
            json!({ "rail": "code", "tickets": [{ "title": "x" }] }),
            "Each ticket needs a title and a brief",
        ),
        (
            json!({ "rail": "code", "tickets": [{ "title": "x", "brief": "y", "needs": ["T-99"] }] }),
            "There’s no ticket T-99 on this board",
        ),
        (
            json!({ "rail": "code", "tickets": vec![ticket.clone(); 51] }),
            "At most 50 tickets at once",
        ),
    ] {
        assert_eq!(err(f.handlers.add_tickets("p1", "s1", &args)), said);
    }
    assert_eq!(f.board.rails_and_tickets("p1").1.len(), 3);

    // RAIL-131: the rails oldest first, each with its tickets in its order.
    let listed = f.handlers.list_rails("p1").unwrap();
    let rails = listed["rails"].as_array().unwrap();
    assert_eq!(rails.len(), 3);
    assert_eq!(rails[1]["name"], "Review");
    assert_eq!(rails[1]["mode"], "simple");
    assert_eq!(rails[1]["processor"], "fresh");
    assert_eq!(rails[1]["pace"], 2);
    assert_eq!(
        rails[1]["tickets"][0],
        json!({ "id": api, "number": "T-2", "title": "The API", "status": "waiting", "needs": ["T-1"],
                "brief": "Add the API.", "done_when": ["cargo test passes"] })
    );
    assert_eq!(rails[1]["tickets"][1]["links"], json!(["RAIL-061"]));
}

/// RAIL-133: finish_ticket keeps the report on the ticket the session works
/// on, leaving out links that aren't pull requests.
#[tokio::test]
async fn finish_ticket_keeps_the_report_of_a_ticket_session() {
    let f = Fixture::new();
    put_rail(&f, "code", "Code", 1.0);
    let ticket = f
        .board
        .add_ticket("p1", "code", &nodus_board::rails::NewTicket::from_you("Add the export"))
        .unwrap();
    assert!(!f.handlers.is_ticket_session("s1"));
    assert_eq!(
        err(f.handlers.finish_ticket("s1", &json!({ "done": true, "summary": "x" }))),
        "finish_ticket is only for a session working on a ticket"
    );
    let mut worker = node("worker", 0.0);
    worker.set_rail(Some("code"));
    worker.set_ticket(Some(&ticket.id));
    f.add("p1", worker);
    f.store.update(|s| {
        let t = s.board_mut("p1").tickets.get_mut(&ticket.id).unwrap();
        t.status = nodus_domain::TicketStatus::Working;
        t.sessions = vec!["worker".into()];
    });
    assert!(f.handlers.is_ticket_session("worker"));
    assert_eq!(
        err(f
            .handlers
            .finish_ticket("worker", &json!({ "done": true, "summary": "  " }))),
        "Say what you did in summary"
    );
    let reply = f
        .handlers
        .finish_ticket(
            "worker",
            &json!({
                "done": true,
                "summary": "Added the export and its test.",
                "pull_requests": ["https://github.com/o/shop/pull/93", "https://example.com/not-a-pr"],
                "checks": [{ "check": "the export test passes", "passed": true }]
            }),
        )
        .unwrap();
    assert_eq!(reply, json!({ "ok": true, "ticket": "T-1" }));
    let report = f.board.ticket("p1", &ticket.id).unwrap().report.unwrap();
    assert!(report.done);
    assert_eq!(report.prs, vec!["https://github.com/o/shop/pull/93"]);
    assert_eq!(report.checks.len(), 1);
    assert_eq!(report.send_to, None, "left out, every arrow acts");
}

/// RAIL-148: finish_ticket's send_to names rails its ticket's rail leads
/// to, kept on the report as their ids; any other rail is refused, naming
/// the ones it can send to.
#[tokio::test]
async fn finish_ticket_sends_a_ticket_only_to_rails_its_rail_leads_to() {
    let f = Fixture::new();
    put_rail(&f, "router", "Router", 1.0);
    put_rail(&f, "fixer", "Fixer", 2.0);
    put_rail(&f, "building", "Building", 3.0);
    put_rail(&f, "release", "Release", 4.0);
    let arrow = |id: &str, from: &str, to: &str, at: f64| BoardLink {
        id: id.into(),
        from: LinkEnd::on(from),
        to: LinkEnd::on(to),
        color: InkColor::Graphite,
        label: String::new(),
        by: None,
        transfer: None,
        created_at: at,
        style: Default::default(),
        extra: Default::default(),
    };
    f.board.save_links(
        "p1",
        &[
            arrow("to-fixer", "router", "fixer", 1.0),
            arrow("to-building", "router", "building", 2.0),
            arrow("on", "building", "release", 3.0),
        ],
    );
    let ticket = f
        .board
        .add_ticket(
            "p1",
            "router",
            &nodus_board::rails::NewTicket::from_you("Fix the footer"),
        )
        .unwrap();
    let mut worker = node("worker", 0.0);
    worker.set_rail(Some("router"));
    worker.set_ticket(Some(&ticket.id));
    f.add("p1", worker);
    f.store.update(|s| {
        let t = s.board_mut("p1").tickets.get_mut(&ticket.id).unwrap();
        t.status = nodus_domain::TicketStatus::Working;
        t.sessions = vec!["worker".into()];
    });
    let finish = |send_to: Value| {
        f.handlers.finish_ticket(
            "worker",
            &json!({ "done": true, "summary": "It’s a fix.", "send_to": send_to }),
        )
    };
    let sent_to = || f.board.ticket("p1", &ticket.id).unwrap().report.unwrap().send_to;
    // By name (case aside) or id, each once, in the order given.
    assert_eq!(
        finish(json!(["fixer", "building", "Fixer"])).unwrap(),
        json!({ "ok": true, "ticket": "T-1" })
    );
    assert_eq!(sent_to(), Some(vec!["fixer".to_owned(), "building".to_owned()]));
    finish(json!(["Building"])).unwrap();
    assert_eq!(sent_to(), Some(vec!["building".to_owned()]));
    // None of them: it stays done on Router.
    finish(json!([])).unwrap();
    assert_eq!(sent_to(), Some(Vec::new()));
    // A rail Router has no arrow to, on the board or not, is refused.
    for asked in ["Release", "Router", "Ship"] {
        assert_eq!(
            err(finish(json!(["Fixer", asked]))),
            format!("There’s no arrow from “Router” to “{asked}”. It can send to: Fixer, Building.")
        );
    }
    assert_eq!(
        err(finish(json!(3))),
        "send_to lists rails by name, as list_rails gives them in after"
    );
    assert_eq!(
        err(finish(json!([3]))),
        "send_to lists rails by name, as list_rails gives them in after"
    );
    assert_eq!(
        sent_to(),
        Some(Vec::new()),
        "a refused call leaves the last report as it was"
    );
    // A lone name is a list of one; null is left out.
    finish(json!("Fixer")).unwrap();
    assert_eq!(sent_to(), Some(vec!["fixer".to_owned()]));
    finish(Value::Null).unwrap();
    assert_eq!(sent_to(), None);
    // A rail with no arrows to other rails can send it nowhere.
    f.board
        .remove_links("p1", &["to-fixer".to_owned(), "to-building".to_owned()]);
    assert_eq!(
        err(finish(json!(["Fixer"]))),
        "There’s no arrow from “Router” to “Fixer”. It sends to no other rail, so leave send_to out."
    );
    finish(json!([])).unwrap();
    assert_eq!(sent_to(), Some(Vec::new()));
}

/// RAIL-150: delete_ticket, called through the server as a session calls
/// it, takes a ticket off its rail as Delete ticket does; one that isn't
/// there, or is on another rail, is a tool error and stays.
#[tokio::test]
async fn delete_ticket_takes_a_ticket_off_its_rail_through_the_server() {
    let f = Fixture::new();
    put_rail(&f, "code", "Code", 1.0);
    put_rail(&f, "review", "Review", 2.0);
    let new = |title: &str, needs: Vec<String>| nodus_board::rails::NewTicket {
        title: Some(title.into()),
        needs,
        ..nodus_board::rails::NewTicket::from_you("Do it.")
    };
    let export = f
        .board
        .add_ticket("p1", "code", &new("Add the export", vec![]))
        .unwrap();
    let docs = f
        .board
        .add_ticket("p1", "code", &new("Document the export", vec![export.id.clone()]))
        .unwrap();
    let footer = f
        .board
        .add_ticket("p1", "review", &new("Fix the footer", vec![]))
        .unwrap();
    let mut worker = node("worker", 0.0);
    worker.set_rail(Some("code"));
    worker.set_ticket(Some(&export.id));
    f.add("p1", worker);
    f.store.update(|s| {
        let t = s.board_mut("p1").tickets.get_mut(&export.id).unwrap();
        t.status = nodus_domain::TicketStatus::Working;
        t.sessions = vec!["worker".into()];
    });
    f.events.take();
    let server = McpServer::new("1.0.41", Some(f.handlers));
    let delete = |session: &'static str, args: Value| {
        let server = &server;
        async move {
            server
                .answer(
                    session,
                    &json!({ "id": 1, "method": "tools/call", "params": { "name": "delete_ticket", "arguments": args } }),
                )
                .await
        }
    };

    // Not there, or on another rail: refused, and nothing goes.
    for (args, said) in [
        (
            json!({ "rail": "Code", "ticket": "T-99" }),
            "There’s no ticket T-99 on this board",
        ),
        (
            json!({ "rail": "Code", "ticket": "T-3" }),
            "T-3 isn’t on “Code”. It’s on “Review”.",
        ),
        (
            json!({ "rail": "Code", "ticket": "Fix the footer" }),
            "There’s no ticket “Fix the footer” on “Code”. Name it as list_rails gives it: T-41, its id or its title.",
        ),
        (json!({ "rail": "Code" }), nodus_board::rails::SAY_WHICH_TICKET),
    ] {
        let reply = delete("s1", args).await;
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["content"][0]["text"], said);
    }
    // Its own ticket's session can't delete the ticket under it.
    let reply = delete("worker", json!({ "rail": "code", "ticket": "T-1" })).await;
    assert_eq!(
        reply["result"]["content"][0]["text"],
        "T-1 is the ticket you’re working on. Report on it instead of deleting it."
    );
    assert_eq!(f.board.rails_and_tickets("p1").1.len(), 3);
    assert!(f.sessions.log.lock().unwrap().is_empty());
    assert!(f.events.take().is_empty());

    // Another session takes T-1 off: its session stops and goes to the
    // archive, and T-2 no longer waits for it.
    let reply = delete("s1", json!({ "rail": "code", "ticket": "T-1" })).await;
    assert!(reply["result"].get("isError").is_none(), "{reply}");
    let answer: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        answer,
        json!({ "ok": true, "rail": "Code", "ticket": "T-1", "title": "Add the export" })
    );
    assert!(f.board.ticket("p1", &export.id).is_none());
    assert!(f.board.ticket("p1", &docs.id).unwrap().needs.is_empty());
    let archived = f
        .store
        .read(|s| s.board("p1").unwrap().nodes.get("worker").unwrap().archived);
    assert!(archived);
    assert_eq!(*f.sessions.log.lock().unwrap(), ["stop:worker"]);
    assert_eq!(
        f.events.take(),
        [Event::BoardChanged {
            project_id: "p1".into()
        }]
    );
    // The other rail's, by its title.
    delete("s1", json!({ "rail": "Review", "ticket": "fix the footer" })).await;
    assert!(f.board.ticket("p1", &footer.id).is_none());
}

/// RAIL-171: mark_ticket_done's handler, which marks a ticket on a rail done
/// as Mark done does, from any session, with the report the call gives.
mod mark_ticket_done_handlers {
    use nodus_domain::TicketStatus;

    use super::*;

    /// Code, whose arrow moves its tickets to Review, and Release, which
    /// gets none; T-1 "Add the export" on Code.
    fn code_and_review(f: &Fixture) -> nodus_domain::BoardTicket {
        put_rail(f, "code", "Code", 1.0);
        put_rail(f, "review", "Review", 2.0);
        put_rail(f, "release", "Release", 3.0);
        f.board.save_links(
            "p1",
            &[BoardLink {
                id: "on".into(),
                from: LinkEnd::on("code"),
                to: LinkEnd::on("review"),
                color: InkColor::Graphite,
                label: String::new(),
                by: None,
                transfer: None,
                created_at: 1.0,
                style: Default::default(),
                extra: Default::default(),
            }],
        );
        f.board
            .add_ticket("p1", "code", &nodus_board::rails::NewTicket::from_you("Add the export"))
            .unwrap()
    }

    /// The ticket worked on by `worker`, its fresh session, now `status`.
    fn worked_by(f: &Fixture, ticket_id: &str, status: TicketStatus) {
        let mut worker = node("worker", 0.0);
        worker.set_rail(Some("code"));
        worker.set_ticket(Some(ticket_id));
        f.add("p1", worker);
        f.store.update(|s| {
            let t = s.board_mut("p1").tickets.get_mut(ticket_id).unwrap();
            t.status = status;
            t.tries = 2;
            t.sessions = vec!["worker".into()];
            if status == TicketStatus::NeedsYou {
                t.reason = Some("Checks failed: the export test passes".into());
            }
        });
    }

    /// Another session, through the server as a session calls it, marks a
    /// ticket that needs the user done: the call's summary and pull
    /// requests are its results, and send_to picks the arrow that moves it.
    #[tokio::test]
    async fn another_session_marks_a_ticket_that_needs_you_done_through_the_server() {
        let f = Fixture::new();
        let ticket = code_and_review(&f);
        worked_by(&f, &ticket.id, TicketStatus::NeedsYou);
        let server = McpServer::new("1.0.53", Some(f.handlers));
        let mark = |args: Value| {
            let server = &server;
            async move {
                server
                    .answer(
                        "s1",
                        &json!({ "id": 1, "method": "tools/call", "params": { "name": "mark_ticket_done", "arguments": args } }),
                    )
                    .await
            }
        };
        // A rail Code doesn't lead to is refused, and nothing changes.
        let refused =
            mark(json!({ "ticket": "T-1", "rail": "Code", "summary": "Merged.", "send_to": ["Release"] })).await;
        assert_eq!(refused["result"]["isError"], true);
        assert_eq!(
            refused["result"]["content"][0]["text"],
            "There’s no arrow from “Code” to “Release”. It can send to: Review."
        );
        assert_eq!(f.board.ticket("p1", &ticket.id).unwrap().status, TicketStatus::NeedsYou);

        let reply = mark(json!({
            "ticket": "add the export",
            "rail": "code",
            "summary": "The export was merged by hand in #93.",
            "pull_requests": ["https://github.com/o/shop/pull/93", "https://example.com/not-a-pr"],
            "send_to": ["Review"]
        }))
        .await;
        assert!(reply["result"].get("isError").is_none(), "{reply}");
        let answer: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(answer, json!({ "ok": true, "ticket": "T-1" }));
        // Done on Code, then moved along its arrow to Review.
        let moved = f.board.ticket("p1", &ticket.id).unwrap();
        assert_eq!((moved.rail.as_str(), moved.status), ("review", TicketStatus::Waiting));
        assert_eq!(moved.passed, ["code"]);
        assert_eq!(
            moved.results.summary.as_deref(),
            Some("The export was merged by hand in #93.")
        );
        assert_eq!(moved.results.prs, ["https://github.com/o/shop/pull/93"]);
        // RAIL-066: its fresh session is stopped.
        assert_eq!(*f.sessions.log.lock().unwrap(), ["stop:worker"]);
    }

    /// A ticket's own session whose try is over marks it done, and isn't
    /// stopped while it asks; finish_ticket points it there. A working
    /// ticket's own session can't, and another's call stops its session
    /// first. A done or loose ticket is refused.
    #[tokio::test]
    async fn a_tickets_own_session_marks_it_done_once_its_try_is_over() {
        let f = Fixture::new();
        let ticket = code_and_review(&f);
        worked_by(&f, &ticket.id, TicketStatus::NeedsYou);
        let summary = json!({ "done": true, "summary": "Opened #1068, part 1 of 2." });
        assert_eq!(
            err(f.handlers.finish_ticket("worker", &summary)),
            "T-1’s try is over, so finish_ticket can’t report on it. Use mark_ticket_done to mark it done."
        );
        let args = json!({ "ticket": "T-1", "rail": "Code", "summary": "Opened #1068, part 1 of 2.", "send_to": [] });
        assert_eq!(
            f.handlers.mark_ticket_done("p1", "worker", &args).await.unwrap(),
            json!({ "ok": true, "ticket": "T-1" })
        );
        let done = f.board.ticket("p1", &ticket.id).unwrap();
        assert_eq!((done.rail.as_str(), done.status), ("code", TicketStatus::Done));
        assert_eq!(done.results.summary.as_deref(), Some("Opened #1068, part 1 of 2."));
        assert!(f.sessions.log.lock().unwrap().is_empty(), "it's mid-turn, asking");
        for by in ["worker", "s1"] {
            assert_eq!(
                err(f.handlers.mark_ticket_done("p1", by, &args).await),
                "T-1 is done already"
            );
        }
        assert_eq!(err(f.handlers.finish_ticket("worker", &summary)), "T-1 is done already");

        // A working one: its own session is sent to finish_ticket, which
        // works as it did; another's call stops it first.
        let second = f
            .board
            .add_ticket("p1", "code", &nodus_board::rails::NewTicket::from_you("Add the import"))
            .unwrap();
        f.store.update(|s| s.board_mut("p1").nodes.shift_remove("worker"));
        worked_by(&f, &second.id, TicketStatus::Working);
        let args = json!({ "ticket": "T-2", "rail": "Code", "summary": "Merged by hand." });
        assert_eq!(
            err(f.handlers.mark_ticket_done("p1", "worker", &args).await),
            "That’s the ticket you’re working on: use finish_ticket"
        );
        assert_eq!(
            f.handlers.finish_ticket("worker", &summary).unwrap(),
            json!({ "ok": true, "ticket": "T-2" })
        );
        f.handlers.mark_ticket_done("p1", "s1", &args).await.unwrap();
        let done = f.board.ticket("p1", &second.id).unwrap();
        assert_eq!(done.rail, "review", "every arrow acts without send_to");
        assert_eq!(done.results.summary.as_deref(), Some("Merged by hand."));
        assert_eq!(*f.sessions.log.lock().unwrap(), ["stop:worker"]);

        // A loose one is done on no rail: Mark done's words.
        let loose = f
            .board
            .add_loose_ticket(
                "p1",
                nodus_board::geometry::Point { x: 0.0, y: 0.0 },
                &nodus_board::rails::NewTicket::from_you("Loose"),
            )
            .unwrap();
        assert_eq!(
            err(f
                .handlers
                .mark_ticket_done("p1", "s1", &json!({ "ticket": loose.label(), "summary": "x" }))
                .await),
            nodus_board::rails::NOT_ON_A_RAIL
        );
    }
}

/// RAIL-152: create_ticket's handler, which puts one ticket on a rail or
/// loose on the board.
mod ticket_handlers {
    use nodus_domain::{TicketSourceKind, TicketStatus};

    use super::*;

    /// How many tickets p1 has, on rails or not.
    fn tickets(f: &Fixture) -> usize {
        f.store
            .read(|s| s.board("p1").map_or(0, |b| b.tickets.values().count()))
    }

    /// A loose ticket's chip, as create_ticket answered it.
    fn chip(made: &Value) -> Rect {
        let n = |key: &str| made[key].as_f64().unwrap();
        Rect {
            x: n("x"),
            y: n("y"),
            w: n("w"),
            h: n("h"),
        }
    }

    /// Without a rail it's loose (TICKET-030), waiting, from the session:
    /// beside the caller's card, near a point, or inside a frame, which
    /// grows to hold it; it holds nothing up, and the rails step.
    #[tokio::test]
    async fn a_session_puts_a_loose_ticket_beside_its_card_near_a_point_or_in_a_frame() {
        let f = Fixture::new();
        put_rail(&f, "code", "Code", 1.0);
        let rails = Arc::new(FakeRails::default());
        let handlers = f.handlers_with_rails(Arc::clone(&rails));
        let made = handlers
            .create_ticket(
                "p1",
                "s1",
                &json!({
                    "title": " Fix the footer ",
                    "brief": "The footer overlaps the dock on small windows.",
                    "done_when": ["the footer test passes"],
                    "links": ["docs/specs/09-board.md"]
                }),
            )
            .unwrap();
        let id = made["id"].as_str().unwrap().to_owned();
        let card = f.card_rect("s1");
        assert_eq!(
            made,
            json!({ "id": id, "number": "T-1", "title": "Fix the footer",
                    "x": card.x + card.w + GAP, "y": card.y, "w": 124.0, "h": 44.0 })
        );
        let ticket = f.board.ticket("p1", &id).unwrap();
        // Loose even on a board with a rail: it's put on one only when named.
        assert!(ticket.is_loose());
        assert_eq!(
            (ticket.rail.as_str(), ticket.x, ticket.y, ticket.status),
            ("", Some(card.x + card.w + GAP), Some(card.y), TicketStatus::Waiting)
        );
        assert_eq!(ticket.brief, "The footer overlaps the dock on small windows.");
        assert_eq!(ticket.done_when, ["the footer test passes"]);
        assert_eq!(ticket.links, ["docs/specs/09-board.md"]);
        assert_eq!(
            (ticket.source.kind, ticket.source.id.as_deref()),
            (TicketSourceKind::Session, Some("s1"))
        );
        assert_eq!(f.events.take(), changed("p1"));
        assert_eq!(*rails.stepped.lock().unwrap(), ["p1"]);
        // list_rails lists only what's on rails.
        assert_eq!(f.handlers.list_rails("p1").unwrap()["rails"][0]["tickets"], json!([]));

        // At a point: the nearest free spot to it, its corner there when
        // it's free, and clear of the last one when it isn't.
        let at = json!({ "x": 4000.4, "y": 3000 });
        let near = handlers
            .create_ticket("p1", "s1", &json!({ "title": "Two", "brief": "Do two.", "at": at }))
            .unwrap();
        assert_eq!(
            (&near["number"], &near["x"], &near["y"]),
            (&json!("T-2"), &json!(4000.0), &json!(3000.0))
        );
        let moved = handlers
            .create_ticket("p1", "s1", &json!({ "title": "Three", "brief": "Do three.", "at": at }))
            .unwrap();
        assert!(!intersects(chip(&near), chip(&moved), 0.0), "{moved}");

        // In a frame: its first free slot, the answer naming the frame.
        let framed = handlers
            .create_frame(
                "p1",
                "s1",
                &json!({ "name": "Ideas", "at": { "x": -3000, "y": 2000 }, "w": 300, "h": 200 }),
            )
            .unwrap();
        let frame_id = framed["frame_id"].as_str().unwrap().to_owned();
        let inside = handlers
            .create_ticket(
                "p1",
                "s1",
                &json!({ "title": "Four", "brief": "Do four.", "at": frame_id }),
            )
            .unwrap();
        assert_eq!(inside["frame"], frame_id);
        assert_eq!(
            (&inside["x"], &inside["y"]),
            (&json!(-3000.0 + 24.0), &json!(2000.0 + 44.0))
        );
        let held = frame(&f, &frame_id).unwrap();
        let held = Rect {
            x: held.x,
            y: held.y,
            w: held.w.unwrap(),
            h: held.h.unwrap(),
        };
        let c = chip(&inside);
        assert!(
            c.x >= held.x && c.y >= held.y && c.x + c.w <= held.x + held.w && c.y + c.h <= held.y + held.h,
            "{held:?}"
        );
        assert_eq!(tickets(&f), 4);
    }

    /// Named a rail, it goes into that rail's queue, after what's there, as
    /// add_tickets puts one, needing tickets on the board.
    #[tokio::test]
    async fn a_session_puts_a_ticket_on_a_named_rail() {
        let f = Fixture::new();
        put_rail(&f, "code", "Code", 1.0);
        put_rail(&f, "review", "Review", 2.0);
        let rails = Arc::new(FakeRails::default());
        let handlers = f.handlers_with_rails(Arc::clone(&rails));
        let first = handlers
            .create_ticket(
                "p1",
                "s1",
                &json!({ "title": "Export", "brief": "Add the export.", "rail": "code" }),
            )
            .unwrap();
        assert_eq!(first["rail"], "Code");
        let made = handlers
            .create_ticket(
                "p1",
                "s1",
                &json!({ "title": "Review the export", "brief": "Review it.", "rail": " review ", "needs": ["T-1"] }),
            )
            .unwrap();
        let id = made["id"].as_str().unwrap().to_owned();
        assert_eq!(
            made,
            json!({ "id": id, "number": "T-2", "title": "Review the export", "rail": "Review" })
        );
        let ticket = f.board.ticket("p1", &id).unwrap();
        assert_eq!((ticket.rail.as_str(), ticket.x, ticket.y), ("review", None, None));
        assert!(!ticket.is_loose());
        assert_eq!(ticket.needs, [first["id"].as_str().unwrap()]);
        assert_eq!(ticket.source.id.as_deref(), Some("s1"));
        assert_eq!(*rails.stepped.lock().unwrap(), ["p1", "p1"]);
        // list_rails lists it on its rail, waiting for T-1.
        let listed = f.handlers.list_rails("p1").unwrap();
        let review = &listed["rails"][1]["tickets"];
        assert_eq!(review.as_array().unwrap().len(), 1);
        assert_eq!(
            (&review[0]["number"], &review[0]["needs"]),
            (&json!("T-2"), &json!(["T-1"]))
        );
    }

    /// Everything is checked before anything changes, and the errors say
    /// what to give instead.
    #[tokio::test]
    async fn create_ticket_says_what_is_wrong_and_changes_nothing() {
        let f = Fixture::new();
        // A board with no rails can take only a loose ticket.
        assert_eq!(
            err(f
                .handlers
                .create_ticket("p1", "s1", &json!({ "title": "X", "brief": "Y", "rail": "Code" }))),
            "There’s no rail called “Code”: this board has no rails yet. Leave rail out for a loose ticket."
        );
        put_rail(&f, "code", "Code", 1.0);
        let cases = [
            (
                json!({ "brief": "Y" }),
                "title is required: 3 to 8 words that say what gets done",
            ),
            (
                json!({ "title": "  ", "brief": "Y" }),
                "title is required: 3 to 8 words that say what gets done",
            ),
            (json!({ "title": 5, "brief": "Y" }), "title must be a string"),
            (
                json!({ "title": "X" }),
                "brief is required: what to do and why. The session that does it reads only this.",
            ),
            (json!({ "title": "X", "brief": ["Y"] }), "brief must be a string"),
            (
                json!({ "title": "X", "brief": "Y", "rail": "Ship" }),
                "There’s no rail called “Ship”. Its rails: Code.",
            ),
            (
                json!({ "title": "X", "brief": "Y", "rail": 3 }),
                "rail must be a rail’s name or id from list_rails; leave it out for a loose ticket",
            ),
            (
                json!({ "title": "X", "brief": "Y", "rail": "code", "at": { "x": 0, "y": 0 } }),
                "at is for a loose ticket. One on “Code” goes into its queue, so leave at out.",
            ),
            (
                json!({ "title": "X", "brief": "Y", "at": "nope" }),
                "at: there’s no frame with the id “nope” on this board; list_board lists the frames",
            ),
            (
                json!({ "title": "X", "brief": "Y", "at": { "x": 1 } }),
                "at must be {\"x\": …, \"y\": …} in board coordinates as list_board gives them, or a frame’s id from list_board",
            ),
            (
                json!({ "title": "X", "brief": "Y", "needs": ["T-99"] }),
                "There’s no ticket T-99 on this board",
            ),
        ];
        for (args, said) in cases {
            assert_eq!(err(f.handlers.create_ticket("p1", "s1", &args)), said, "{args}");
        }
        assert_eq!(tickets(&f), 0);
        assert!(f.events.take().is_empty(), "nothing changed");
    }
}

/// RAIL-168, SRV-226: a server board's sessions use the rail tools as a
/// Mac's do, and what a session makes records its starter (SRV-228).
#[tokio::test]
async fn a_servers_sessions_use_the_rail_tools_and_record_their_starter() {
    use nodus_domain::CreatedBy;

    let f = Fixture::on_a_server();
    put_rail(&f, "code", "Code", 1.0);
    // Alice started s1.
    f.store.update(|state| {
        let node = state.board_mut("p1").nodes.get_mut("s1").unwrap();
        node.set_created_by(Some("alice"));
    });
    let listed = f.handlers.list_rails("p1").unwrap();
    assert_eq!(listed["rails"][0]["name"], "Code");
    let args = json!({ "tickets": [{ "title": "Add the export", "brief": "y" }] });
    let added = f.handlers.add_tickets("p1", "s1", &args).unwrap();
    assert_eq!(added["tickets"][0]["number"], "T-1");
    let id = added["tickets"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(f.board.ticket("p1", &id).unwrap().created_by(), Some("alice"));

    let rail = f
        .handlers
        .create_rail("p1", "s1", &json!({ "name": "Review" }))
        .await
        .unwrap();
    let rail = rail["id"].as_str().unwrap();
    assert_eq!(f.board.rail("p1", rail).unwrap().created_by(), Some("alice"));

    let made = f
        .handlers
        .create_ticket("p1", "s1", &json!({ "title": "Loose one", "brief": "z" }))
        .unwrap();
    let loose = made["id"].as_str().unwrap();
    assert_eq!(f.board.ticket("p1", loose).unwrap().created_by(), Some("alice"));

    f.handlers
        .delete_ticket("p1", "s1", &json!({ "ticket": "T-1", "rail": "Code" }))
        .unwrap();
    assert!(f.board.ticket("p1", &id).is_none());
}

/// DOC-115: reply_to_comment adds the doc's Claude's reply to one of its
/// doc's threads, as docs:reply adds the user's, and nothing for anyone else.
#[tokio::test]
async fn reply_to_comment_answers_in_a_thread_of_its_own_doc() {
    let f = Fixture::new();
    let doc = f
        .board
        .put_doc(
            "p1",
            "docs/spec.md",
            nodus_board::geometry::Point { x: 0.0, y: 0.0 },
            None,
        )
        .unwrap()
        .doc;
    let anchor = nodus_domain::DocAnchor {
        text: "seat".into(),
        before: "by ".into(),
        after: ".".into(),
        line: 3,
    };
    let comment = f
        .board
        .add_comment("p1", &doc.id, &anchor, "@Claude per seat or per team?")
        .unwrap();
    let args = json!({ "comment_id": comment.id, "text": "Per seat, as the pricing page says." });
    assert!(!f.handlers.is_doc_claude("s1"));
    assert_eq!(
        err(f.handlers.reply_to_comment("s1", &args)),
        "reply_to_comment is only for a doc’s Claude"
    );
    f.store
        .update(|s| nodus_board::docs::give_claude(s.board_mut("p1"), &doc.id, "claude-1", NOW));
    assert!(f.handlers.is_doc_claude("claude-1"));
    f.events.take();
    assert_eq!(
        f.handlers.reply_to_comment("claude-1", &args).unwrap(),
        json!({ "ok": true })
    );
    let thread = f.board.doc("p1", &doc.id).unwrap().comments[0].clone();
    assert_eq!(thread.replies.len(), 1);
    assert_eq!(thread.replies[0].by, nodus_domain::DocBy::Claude);
    assert_eq!(thread.replies[0].text, "Per seat, as the pricing page says.");
    assert_eq!(f.events.take(), changed("p1"), "the window hears of it");
    assert_eq!(
        err(f
            .handlers
            .reply_to_comment("claude-1", &json!({ "comment_id": "nope", "text": "x" }))),
        "There’s no comment nope on this doc"
    );
    assert_eq!(
        err(f
            .handlers
            .reply_to_comment("claude-1", &json!({ "comment_id": comment.id, "text": "  " }))),
        "Say something in text"
    );
    // A server's board has no docs (DOC-006).
    let s = Fixture::on_a_server();
    assert!(!s.handlers.is_doc_claude("claude-1"));
}

/// VIEW-176, SRV-233: nor does a view there hold tickets a session gives it,
/// which is refused before anything changes; without them the tools go on.
#[tokio::test]
async fn a_server_gives_views_no_tickets() {
    let f = Fixture::on_a_server();
    let tickets = json!({ "title": "Linear", "tickets": [{ "key": "ENG-1", "title": "x" }] });
    assert_eq!(
        err(f.handlers.create_view("p1", "s1", &tickets).await),
        "Rails aren’t on server boards yet"
    );
    assert_eq!(
        err(f.handlers.update_view("p1", "s1", &tickets).await),
        "Rails aren’t on server boards yet"
    );
    let none = json!({ "title": "Linear", "tickets": null });
    assert_eq!(
        f.handlers.create_view("p1", "s1", &none).await.unwrap(),
        json!({ "view_id": "v" })
    );
    // A local board passes them on.
    let local = Fixture::new();
    assert_eq!(
        local.handlers.create_view("p1", "s1", &tickets).await.unwrap(),
        json!({ "view_id": "v" })
    );
}

// ---------------------------------------------------------------------------
// Docs (spec 24, part 4)

impl Fixture {
    fn doc(&self, project_id: &str, id: &str) -> Option<nodus_domain::BoardDoc> {
        self.board.doc(project_id, id)
    }

    /// What the core was asked to do with docs' files, since last asked.
    fn docs_log(&self) -> Vec<String> {
        std::mem::take(&mut *self.docs.log.lock().unwrap())
    }

    /// Where a card is drawn on p1.
    fn card_rect(&self, id: &str) -> Rect {
        self.store
            .read(|s| nodus_board::shapes::item_rect(s.board("p1").unwrap(), id))
            .unwrap()
    }

    fn in_repo(&self, path: &str) -> std::path::PathBuf {
        Path::new(&self.repo).join(path)
    }
}

/// DOC-130, DOC-131, DOC-133: create_doc writes the file, making its
/// folders, and puts its card beside the caller's; the next goes under it.
#[tokio::test]
async fn create_doc_writes_the_file_and_puts_its_card_beside_the_callers() {
    let f = Fixture::new();
    let made = f
        .handlers
        .create_doc(
            "p1",
            "s1",
            &json!({ "path": " docs/work/billing/spec.md ", "markdown": "# Billing spec\n\nWhat it does." }),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(f.in_repo("docs/work/billing/spec.md")).unwrap(),
        "# Billing spec\n\nWhat it does.\n",
        "with a final newline added"
    );
    let id = made["doc_id"].as_str().unwrap().to_owned();
    assert_eq!(
        made,
        json!({ "doc_id": id, "path": "docs/work/billing/spec.md", "card": "new" })
    );
    let doc = f.doc("p1", &id).unwrap();
    let card = f.card_rect("s1");
    assert_eq!((doc.x, doc.y), (card.x + card.w + GAP, card.y), "beside its card");
    assert_eq!((doc.from.as_deref(), doc.created_at), (Some("s1"), NOW));
    assert_eq!(f.docs_log(), ["follow:p1"]);
    assert_eq!(
        f.events.take(),
        [Event::BoardChanged {
            project_id: "p1".into()
        }]
    );

    // The next goes under it, its text written as given.
    let plan = f
        .handlers
        .create_doc(
            "p1",
            "s1",
            &json!({ "path": "docs/work/billing/plan.md", "markdown": "# Plan\n\n1. One\n" }),
        )
        .unwrap();
    let plan = f.doc("p1", plan["doc_id"].as_str().unwrap()).unwrap();
    assert_eq!((plan.x, plan.y), (doc.x, doc.y + nodus_domain::BoardDoc::H + GAP));
    assert_eq!(
        std::fs::read_to_string(f.in_repo("docs/work/billing/plan.md")).unwrap(),
        "# Plan\n\n1. One\n"
    );
}

/// DOC-130: a file that's there is written only with replace: true; a file
/// whose card is on the board already gets no other, the board moves to its
/// card, and the change is the session's (DOC-053).
#[tokio::test]
async fn create_doc_replaces_only_when_asked_and_shows_the_card_the_file_has() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.in_repo("docs")).unwrap();
    std::fs::write(f.in_repo("docs/intent.md"), "# Saved searches\n").unwrap();
    let args = json!({ "path": "docs/intent.md", "markdown": "# Something else" });
    assert_eq!(
        err(f.handlers.create_doc("p1", "s1", &args)),
        "docs/intent.md already exists. Pass replace: true to write it anew, or use open_doc to put it on the board as it is"
    );
    assert_eq!(
        std::fs::read_to_string(f.in_repo("docs/intent.md")).unwrap(),
        "# Saved searches\n"
    );
    assert!(f.board.docs("p1").is_empty());

    let first = f
        .handlers
        .open_doc("p1", "s1", &json!({ "path": "docs/intent.md" }))
        .unwrap();
    assert_eq!(first["card"], "new");
    let id = first["doc_id"].as_str().unwrap().to_owned();
    let at = f.doc("p1", &id).map(|d| (d.x, d.y));
    f.docs_log();
    f.events.take();

    let args =
        json!({ "path": "docs/intent.md", "markdown": "# Saved searches\n\n## Desired outcome", "replace": true });
    let again = f.handlers.create_doc("p1", "s1", &args).unwrap();
    assert_eq!(
        again,
        json!({ "doc_id": id, "path": "docs/intent.md", "card": "existing" })
    );
    assert_eq!(
        std::fs::read_to_string(f.in_repo("docs/intent.md")).unwrap(),
        "# Saved searches\n\n## Desired outcome\n"
    );
    assert_eq!(f.board.docs("p1").len(), 1);
    assert_eq!(f.doc("p1", &id).map(|d| (d.x, d.y)), at, "its card stays where it was");
    assert_eq!(f.docs_log(), [format!("written:p1:{id}:s1")]);
    assert_eq!(
        f.events.take(),
        [Event::DocShown {
            project_id: "p1".into(),
            doc_id: id
        }]
    );
}

/// DOC-130, DOC-131, DOC-005: what create_doc says when it can't.
#[tokio::test]
async fn create_doc_says_what_is_wrong_and_writes_nothing() {
    let f = Fixture::new();
    let create = |args: Value| err(f.handlers.create_doc("p1", "s1", &args));
    let needs_path = "path is required: a markdown file in this project, such as docs/work/billing/spec.md";
    assert_eq!(create(json!({ "markdown": "# A" })), needs_path);
    assert_eq!(create(json!({ "path": "  ", "markdown": "# A" })), needs_path);
    assert_eq!(create(json!({ "path": 5, "markdown": "# A" })), needs_path);
    assert_eq!(
        create(json!({ "path": "docs/a.txt", "markdown": "# A" })),
        "docs/a.txt isn’t a markdown file (.md)"
    );
    assert_eq!(
        create(json!({ "path": "../elsewhere.md", "markdown": "# A" })),
        "../elsewhere.md is outside this project"
    );
    assert_eq!(create(json!({ "path": "docs/a.md" })), "markdown is required");
    assert_eq!(
        create(json!({ "path": "docs/a.md", "markdown": ["# A"] })),
        "markdown is required"
    );
    let long = "a".repeat(1_000_001);
    assert_eq!(
        create(json!({ "path": "docs/a.md", "markdown": long })),
        "markdown is too long: at most 1,000,000 characters"
    );
    // A file where a folder should be.
    std::fs::write(f.in_repo("notes"), "").unwrap();
    let blocked = create(json!({ "path": "notes/a.md", "markdown": "# A" }));
    assert!(blocked.starts_with("Couldn’t write notes/a.md: "), "{blocked}");
    assert!(!f.in_repo("docs").exists());
    assert!(f.board.docs("p1").is_empty());
    assert!(f.events.take().is_empty());
}

/// DOC-001: a board keeps 200 docs; a file that would be the 201st isn't
/// written.
#[tokio::test]
async fn create_doc_writes_nothing_on_a_full_board() {
    let f = Fixture::new();
    f.store.update(|s| {
        let board = s.board_mut("p1");
        for i in 0..200 {
            let at = nodus_board::geometry::Point { x: 0.0, y: 0.0 };
            nodus_board::docs::put_doc(board, &format!("d{i}.md"), at, None, 1.0).unwrap();
        }
    });
    let args = json!({ "path": "docs/new.md", "markdown": "# New" });
    assert_eq!(
        err(f.handlers.create_doc("p1", "s1", &args)),
        "This board already has 200 docs"
    );
    assert!(!f.in_repo("docs/new.md").exists());
    // One already on the board is still written.
    let args = json!({ "path": "d7.md", "markdown": "# Seven" });
    assert_eq!(f.handlers.create_doc("p1", "s1", &args).unwrap()["card"], "existing");
    assert_eq!(std::fs::read_to_string(f.in_repo("d7.md")).unwrap(), "# Seven\n");
    assert_eq!(
        err(f.handlers.open_doc("p1", "s1", &json!({ "path": "docs/new.md" }))),
        "There’s no file docs/new.md in this project"
    );
    std::fs::create_dir_all(f.in_repo("docs")).unwrap();
    std::fs::write(f.in_repo("docs/new.md"), "# New\n").unwrap();
    assert_eq!(
        err(f.handlers.open_doc("p1", "s1", &json!({ "path": "docs/new.md" }))),
        "This board already has 200 docs"
    );
}

/// DOC-132: open_doc puts an existing file up beside the caller's card, or
/// shows the card it has, and never writes it.
#[tokio::test]
async fn open_doc_puts_a_file_up_or_shows_its_card() {
    let f = Fixture::new();
    let open = |path: Value| f.handlers.open_doc("p1", "s1", &json!({ "path": path }));
    assert_eq!(err(f.handlers.open_doc("p1", "s1", &json!({}))), "path is required");
    assert_eq!(
        err(open(json!("CLAUDE.md"))),
        "There’s no file CLAUDE.md in this project"
    );
    std::fs::create_dir(f.in_repo("CLAUDE.md")).unwrap();
    assert_eq!(
        err(open(json!("CLAUDE.md"))),
        "There’s no file CLAUDE.md in this project",
        "a folder isn't a file"
    );
    std::fs::write(f.in_repo("README.md"), "# Shop\n\nSells things.\n").unwrap();
    let opened = open(json!(f.in_repo("README.md").to_string_lossy())).unwrap();
    let id = opened["doc_id"].as_str().unwrap().to_owned();
    assert_eq!(opened, json!({ "doc_id": id, "path": "README.md", "card": "new" }));
    let doc = f.doc("p1", &id).unwrap();
    assert_eq!(doc.from.as_deref(), Some("s1"));
    let card = f.card_rect("s1");
    assert_eq!((doc.x, doc.y), (card.x + card.w + GAP, card.y));
    assert_eq!(f.docs_log(), ["follow:p1"]);
    f.events.take();
    let again = open(json!("README.md")).unwrap();
    assert_eq!(again["card"], "existing");
    assert!(f.docs_log().is_empty(), "nothing was written");
    assert_eq!(
        f.events.take(),
        [Event::DocShown {
            project_id: "p1".into(),
            doc_id: id
        }]
    );
    assert_eq!(
        std::fs::read_to_string(f.in_repo("README.md")).unwrap(),
        "# Shop\n\nSells things.\n"
    );
}

/// DOC-005: a session in a worktree writes and opens docs in the user's
/// checkout, from paths in its worktree.
#[tokio::test]
async fn a_session_in_a_worktree_writes_docs_in_the_users_checkout() {
    let f = Fixture::new();
    let worktree = f.in_repo(".claude/worktrees/nodus-s2");
    std::fs::create_dir_all(&worktree).unwrap();
    let mut s2 = node("s2", 0.0);
    s2.set_worktree(Some(&nodus_domain::Worktree {
        path: worktree.to_string_lossy().into_owned(),
        branch: "worktree-nodus-s2".into(),
    }));
    f.add("p1", s2);
    let in_worktree = worktree.join("docs/spec.md");
    let made = f
        .handlers
        .create_doc(
            "p1",
            "s2",
            &json!({ "path": in_worktree.to_string_lossy(), "markdown": "# Spec" }),
        )
        .unwrap();
    assert_eq!(made["path"], "docs/spec.md");
    assert!(f.in_repo("docs/spec.md").is_file());
    assert!(!in_worktree.exists());
    let opened = f
        .handlers
        .open_doc("p1", "s2", &json!({ "path": in_worktree.to_string_lossy() }))
        .unwrap();
    assert_eq!(
        (opened["path"].as_str(), opened["card"].as_str()),
        (Some("docs/spec.md"), Some("existing"))
    );
}

/// DOC-134: list_board lists docs with their titles, roles, boxes and
/// comments, links name them, update_drawing moves them, and
/// erase_from_board leaves them.
#[tokio::test]
async fn list_board_lists_docs_and_the_drawing_tools_take_them() {
    let f = Fixture::new();
    let made = f
        .handlers
        .create_doc(
            "p1",
            "s1",
            &json!({ "path": "docs/work/search/intent.md", "markdown": "# Saved searches\n\n## Desired outcome\n" }),
        )
        .unwrap();
    let intent = made["doc_id"].as_str().unwrap().to_owned();
    std::fs::write(f.in_repo("plan.md"), "# Search plan\n\n1. Store\n2. List\n").unwrap();
    f.handlers.open_doc("p2", "d1", &json!({ "path": "plan.md" })).unwrap();
    // A doc's comments (part 3), as the board keeps them.
    let anchor = nodus_domain::DocAnchor {
        text: "Desired".into(),
        before: "## ".into(),
        after: " outcome".into(),
        line: 3,
    };
    for said in ["Whose searches?", "@Claude how many?"] {
        f.board.add_comment("p1", &intent, &anchor, said).unwrap();
    }
    let drawn = f
        .handlers
        .draw_on_board("p1", "s1", &json!({ "links": [{ "from": "self", "to": intent }] }))
        .unwrap();
    assert_eq!(ids(&drawn["links"]).len(), 1);

    let doc = f.doc("p1", &intent).unwrap();
    let listed = f.handlers.list_board("p1", "s1").unwrap();
    assert_eq!(
        listed["docs"],
        json!([{
            "id": intent, "path": "docs/work/search/intent.md", "title": "Saved searches", "role": "intent",
            "x": doc.x, "y": doc.y, "w": 214.0, "h": 160.0, "comments": 2, "yours": true
        }])
    );
    assert_eq!(
        listed["links"][0]["to"],
        json!({ "id": intent, "kind": "doc", "name": "Saved searches" })
    );
    assert_eq!(listed["linked_to_this_session"], json!(["→ doc “Saved searches”"]));
    // Someone else's isn't theirs.
    let other = f.handlers.list_board("p2", "s9").unwrap();
    assert_eq!(other["docs"][0]["title"], "Search plan");
    assert_eq!(other["docs"][0]["role"], "plan");
    assert_eq!(other["docs"][0]["comments"], 0);
    assert!(other["docs"][0].get("yours").is_none());
    // A board without docs lists none.
    f.store.update(|s| s.board_mut("p2").docs.retain(|_| false));
    assert!(f.handlers.list_board("p2", "d1").unwrap().get("docs").is_none());

    // update_drawing only moves a doc.
    assert_eq!(
        err(f
            .handlers
            .update_drawing("p1", "s1", &json!({ "items": [{ "id": intent, "text": "x" }] }))),
        format!("items[0]: “{intent}” is a doc, which update_drawing only moves, so it takes x and y but not text")
    );
    f.handlers
        .update_drawing(
            "p1",
            "s1",
            &json!({ "items": [{ "id": intent, "x": 100.4, "y": -50.6 }] }),
        )
        .unwrap();
    let moved = f.doc("p1", &intent).unwrap();
    assert_eq!((moved.x, moved.y), (100.0, -51.0));
    let erased = f
        .handlers
        .erase_from_board("p1", "s1", &json!({ "ids": [intent] }))
        .unwrap();
    assert_eq!(
        erased["skipped"],
        json!([{ "id": intent, "reason": "it is a doc; only shapes, links and ink can be erased" }])
    );
    assert!(f.doc("p1", &intent).is_some());
}

/// DOC-135: docs aren't on a server's board yet.
#[tokio::test]
async fn a_server_puts_up_no_docs() {
    let f = Fixture::on_a_server();
    let args = json!({ "path": "docs/spec.md", "markdown": "# Spec" });
    assert_eq!(
        err(f.handlers.create_doc("p1", "s1", &args)),
        "Docs aren’t on server boards yet"
    );
    std::fs::write(f.in_repo("README.md"), "# Shop\n").unwrap();
    assert_eq!(
        err(f.handlers.open_doc("p1", "s1", &json!({ "path": "README.md" }))),
        "Docs aren’t on server boards yet"
    );
    assert!(!f.in_repo("docs").exists());
    assert!(f.handlers.list_board("p1", "s1").unwrap().get("docs").is_none());
}

/// TOOL-122 to TOOL-126: change_board, and BOARD-196 and BOARD-197: what
/// a session's board tools change goes to the window, as one ⌘Z step a
/// turn.
mod change_board {
    use nodus_board::drawing::{BoardHistory, Change};
    use nodus_domain::{BoardGroup, CreatedBy as _};
    use nodus_store::BoardState;

    use super::*;

    /// change_board's arguments: `{"changes": changes}`.
    fn asked(changes: Value) -> Value {
        Value::Object([("changes".to_owned(), changes)].into_iter().collect())
    }

    fn change(f: &Fixture, changes: Value) -> Value {
        f.handlers.change_board("p1", "s1", &asked(changes)).unwrap()
    }

    fn refused(f: &Fixture, changes: Value) -> String {
        err(f.handlers.change_board("p1", "s1", &asked(changes)))
    }

    fn board(f: &Fixture) -> BoardState {
        f.store.read(|s| s.board("p1").unwrap().clone())
    }

    fn put_shape(f: &Fixture, id: &str, kind: &str, x: f64, y: f64) {
        let shape: BoardShape = serde_json::from_value(json!({
            "id": id, "kind": kind, "x": x, "y": y, "w": 100, "h": 60, "color": "graphite",
            "text": "Words", "createdAt": 1
        }))
        .unwrap();
        f.store.update(|s| s.board_mut("p1").shapes.insert(id.into(), shape));
    }

    fn put_frame(f: &Fixture, id: &str, rect: Rect) {
        let frame: BoardSection = serde_json::from_value(json!({
            "id": id, "name": id, "color": "blue", "x": rect.x, "y": rect.y, "w": rect.w, "h": rect.h,
            "createdAt": 1
        }))
        .unwrap();
        f.store.update(|s| {
            s.board_mut("p1").sections.insert(id.into(), frame);
        });
    }

    fn glue(f: &Fixture, id: &str, members: &[&str]) {
        let group = BoardGroup {
            id: id.into(),
            members: members.iter().map(|m| (*m).to_owned()).collect(),
            created_at: 1.0,
            extra: Default::default(),
        };
        f.store.update(|s| s.board_mut("p1").groups.insert(id.into(), group));
    }

    fn groups(f: &Fixture) -> Vec<Vec<String>> {
        board(f).groups.values().map(|g| g.members.clone()).collect()
    }

    fn note(f: &Fixture, id: &str) -> BoardNote {
        board(f).notes[id].clone()
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    /// What the board tools told the window they changed, by session.
    fn tool_changes(f: &Fixture) -> Vec<(String, Change)> {
        f.events
            .take()
            .into_iter()
            .filter_map(|e| match e {
                Event::BoardToolChange {
                    project_id,
                    session_id,
                    change,
                } => {
                    assert_eq!(project_id, "p1");
                    Some((session_id, serde_json::from_value(change).unwrap()))
                }
                _ => None,
            })
            .collect()
    }

    /// A settled change made on the stored board, as the window's
    /// `put_change` makes it (BOARD-194).
    fn put(f: &Fixture, change: &Change) {
        f.store.update(|s| {
            let b = s.board_mut("p1");
            for (now, next) in &change.notes {
                match (now, next) {
                    (_, Some(n)) => {
                        b.notes.insert(n.id.clone(), n.clone());
                    }
                    (Some(n), None) => {
                        b.notes.shift_remove(&n.id);
                    }
                    _ => {}
                }
            }
            for (now, next) in &change.shapes {
                match (now, next) {
                    (_, Some(n)) => b.shapes.insert(n.id.clone(), n.clone()),
                    (Some(n), None) => {
                        b.shapes.shift_remove(&n.id);
                    }
                    _ => {}
                }
            }
            for (now, next) in &change.links {
                match (now, next) {
                    (_, Some(n)) => b.links.insert(n.id.clone(), n.clone()),
                    (Some(n), None) => {
                        b.links.shift_remove(&n.id);
                    }
                    _ => {}
                }
            }
            for (now, next) in &change.groups {
                match (now, next) {
                    (_, Some(n)) => b.groups.insert(n.id.clone(), n.clone()),
                    (Some(n), None) => {
                        b.groups.shift_remove(&n.id);
                    }
                    _ => {}
                }
            }
        });
    }

    /// Three notes about the board, and the change answers' ids.
    fn three_notes(f: &Fixture) {
        put_note(f, "a", 0.0, 0.0);
        put_note(f, "b", 500.0, 300.0);
        put_note(f, "c", 100.0, 900.0);
    }

    #[tokio::test]
    async fn moves_things_to_a_point_or_by_an_offset_with_what_goes_along() {
        let f = Fixture::new();
        put_note(&f, "a", 0.0, 0.0);
        put_note(&f, "b", 300.0, 100.0);
        put_note(&f, "c", 600.0, 0.0);
        glue(&f, "g", &["b", "c"]);
        // To a point: the box round them goes there; what's glued to them comes too.
        let moved = change(&f, json!([{ "do": "move", "ids": ["a", "b"], "x": 1000, "y": 500 }]));
        assert_eq!(moved, json!({ "changed": ["a", "b", "c"] }));
        assert_eq!(note_at(&f, "a"), (1000.0, 500.0));
        assert_eq!(note_at(&f, "b"), (1300.0, 600.0));
        assert_eq!(note_at(&f, "c"), (1600.0, 500.0));
        // By an offset, rounded; x or y alone moves it one way.
        change(
            &f,
            json!([
                { "do": "move", "ids": ["a"], "dx": -10, "dy": 20.4 },
                { "do": "move", "ids": ["a"], "y": 0 }
            ]),
        );
        assert_eq!(note_at(&f, "a"), (990.0, 0.0));
        // A frame takes what it holds along (FRAME-012).
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        put_note(&f, "d", 3100.0, 100.0);
        change(&f, json!([{ "do": "move", "ids": ["f"], "dx": 100, "dy": 0 }]));
        assert_eq!(frame(&f, "f").map(|s| (s.x, s.y)), Some((3100.0, 0.0)));
        assert_eq!(note_at(&f, "d"), (3200.0, 100.0));
        // Cards ("self" too) and shapes move as dragging them would.
        put_shape(&f, "sh", "rect", 0.0, 2000.0);
        change(&f, json!([{ "do": "move", "ids": ["self", "sh"], "dx": 0, "dy": 50 }]));
        let card = f.node("p1", "s1").unwrap();
        assert_eq!((card.x, card.y), (2000.0, 50.0));
        assert_eq!(f.shape("sh").map(|s| (s.x, s.y)), Some((0.0, 2050.0)));
        assert_eq!(
            refused(&f, json!([{ "do": "move", "ids": ["a"], "x": 1, "dx": 1 }])),
            "changes[0]: give x and y to move to a point, or dx and dy to move by an offset, not both"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "move", "ids": ["a"] }])),
            "changes[0]: give x and y (where their top left goes) or dx and dy (how far to move them)"
        );
    }

    #[tokio::test]
    async fn resizes_each_kind_within_its_bounds() {
        let f = Fixture::new();
        f.furnish();
        put_note(&f, "a", 0.0, 0.0);
        put_shape(&f, "sh", "rect", 0.0, 2000.0);
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        f.store.update(|s| s.board_mut("p1").nodes["s2"].expanded = Some(true));
        let resized = change(
            &f,
            json!([
                { "do": "resize", "ids": ["sh"], "w": 300, "h": 5 },
                { "do": "resize", "ids": ["a"], "w": 50, "h": 400.4 },
                { "do": "resize", "ids": ["v1"], "w": 100 },
                { "do": "resize", "ids": ["f"], "w": 100, "h": 100 },
                { "do": "resize", "ids": ["s2"], "w": 1000, "h": 700 }
            ]),
        );
        assert_eq!(resized["changed"].as_array().unwrap().len(), 5);
        assert_eq!(f.shape("sh").map(|s| (s.w, s.h)), Some((300.0, 16.0)));
        assert_eq!((note(&f, "a").w, note(&f, "a").h), (Some(120.0), Some(400.0)));
        let view = board(&f).views["v1"].clone();
        assert_eq!((view.w, view.h), (Some(240.0), None));
        assert_eq!(frame(&f, "f").map(|s| (s.w, s.h)), Some((Some(200.0), Some(120.0))));
        let card = f.node("p1", "s2").unwrap();
        assert_eq!((card.w, card.h), (Some(1000.0), Some(700.0)));
        assert_eq!(
            refused(&f, json!([{ "do": "resize", "ids": ["s1"], "w": 900 }])),
            "changes[0]: “s1” is a folded card, which is always the same size; a card is resized only while it’s opened out on the board"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "resize", "ids": ["a"] }])),
            "changes[0]: give w, h or both"
        );
    }

    #[tokio::test]
    async fn lines_things_up_in_a_row_a_column_or_a_grid() {
        let f = Fixture::new();
        three_notes(&f);
        // A row from the top left of the box round them, 32 apart, tops lined up.
        change(&f, json!([{ "do": "line_up", "ids": ["a", "b", "c"] }]));
        let at = |f: &Fixture| ["a", "b", "c"].map(|id| note_at(f, id));
        assert_eq!(at(&f), [(0.0, 0.0), (248.0, 0.0), (496.0, 0.0)]);
        // A column from a point, its gap given; the order given is kept.
        change(
            &f,
            json!([{ "do": "line_up", "ids": ["c", "a", "b"], "as": "column", "gap": 10, "x": 100, "y": 100 }]),
        );
        assert_eq!(at(&f), [(100.0, 326.0), (100.0, 552.0), (100.0, 100.0)]);
        // A grid: rows of the square root, rounded up, each column as wide
        // as its widest and each row as tall as its tallest.
        put_shape(&f, "sh", "rect", 50.0, 50.0);
        put_shape(&f, "sh2", "rect", 900.0, 900.0);
        change(
            &f,
            json!([{ "do": "line_up", "ids": ["sh", "a", "sh2", "b"], "as": "grid", "gap": 0, "x": 0, "y": 0 }]),
        );
        assert_eq!(f.shape("sh").map(|s| (s.x, s.y)), Some((0.0, 0.0)));
        assert_eq!(note_at(&f, "a"), (100.0, 0.0));
        assert_eq!(f.shape("sh2").map(|s| (s.x, s.y)), Some((0.0, 216.0)));
        assert_eq!(note_at(&f, "b"), (100.0, 216.0));
        change(
            &f,
            json!([{ "do": "line_up", "ids": ["a", "b", "c"], "as": "grid", "columns": 1, "gap": 0, "x": 0, "y": 0 }]),
        );
        assert_eq!(at(&f), [(0.0, 0.0), (0.0, 216.0), (0.0, 432.0)]);
        assert_eq!(
            refused(&f, json!([{ "do": "line_up", "ids": ["a", "a"] }])),
            "changes[0]: this needs at least 2 different things in ids"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "line_up", "ids": ["a", "b"], "as": "circle" }])),
            "changes[0]: as must be row, column or grid"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "line_up", "ids": ["a", "b"], "gap": -1 }])),
            "changes[0]: gap must be between 0 and 2000"
        );
    }

    #[tokio::test]
    async fn recolours_notes_frames_shapes_and_links_and_restyles_shapes() {
        let f = Fixture::new();
        put_note(&f, "a", 0.0, 0.0);
        put_shape(&f, "sh", "rect", 0.0, 2000.0);
        put_shape(&f, "words", "text", 500.0, 2000.0);
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        let linked = change(&f, json!([{ "do": "link", "from": "a", "to": "sh" }]));
        let link = linked["changed"][0].as_str().unwrap().to_owned();
        change(
            &f,
            json!([
                { "do": "color", "ids": ["a", "sh", link], "color": "green" },
                { "do": "color", "ids": ["f"], "color": "pink" }
            ]),
        );
        assert_eq!(note(&f, "a").color, FolderColor::Green);
        assert_eq!(f.shape("sh").unwrap().color, InkColor::Green);
        assert_eq!(f.link(&link).unwrap().color, InkColor::Green);
        assert_eq!(frame(&f, "f").unwrap().color, FolderColor::Pink);
        assert_eq!(
            refused(&f, json!([{ "do": "color", "ids": ["sh"], "color": "pink" }])),
            "changes[0]: “sh” is a shape, whose colours are graphite, red, orange, green, blue or purple (pink and yellow are for notes and frames)"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "color", "ids": ["s1"], "color": "red" }])),
            "changes[0]: “s1” is a card, which has no colour of its own; color takes notes, shapes, links and frames"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "color", "ids": ["a"], "color": "teal" }])),
            "changes[0]: color must be blue, purple, pink, red, orange, yellow, green or graphite"
        );
        // Restyled as update_drawing restyles them (TOOL-115).
        change(
            &f,
            json!([{ "do": "restyle", "ids": ["sh"], "kind": "ellipse", "fill": "none", "edge": "dashed",
                     "text_size": "l", "bold": false }]),
        );
        let shape = f.shape("sh").unwrap();
        assert_eq!(shape.kind, ShapeKind::Ellipse);
        assert_eq!(
            (
                shape.style.fill,
                shape.style.edge,
                shape.style.text_size,
                shape.style.bold
            ),
            (
                Some(ShapeFill::None),
                Some(ShapeEdge::Dashed),
                Some(TextSize::Large),
                Some(false)
            )
        );
        assert_eq!(
            refused(&f, json!([{ "do": "restyle", "ids": ["a"], "fill": "none" }])),
            "changes[0]: “a” is a note; restyle takes shapes"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "restyle", "ids": ["sh"] }])),
            "changes[0]: nothing to change; give kind, fill, edge, text_size or bold"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "restyle", "ids": ["words"], "kind": "rect" }])),
            "changes[0]: a text shape’s kind can’t change; erase it and draw another"
        );
    }

    #[tokio::test]
    async fn links_and_unlinks_two_things() {
        let f = Fixture::new();
        three_notes(&f);
        let linked = change(
            &f,
            json!([{ "do": "link", "from": "a", "to": "self", "label": " blocks " }]),
        );
        let id = linked["changed"][0].as_str().unwrap().to_owned();
        let link = f.link(&id).unwrap();
        assert_eq!(
            (
                link.from.node.as_deref(),
                link.to.node.as_deref(),
                link.labels()[0].text.as_str()
            ),
            (Some("a"), Some("s1"), "blocks")
        );
        assert_eq!(link.by.as_deref(), Some("s1"));
        // Unlinked by its ends, either way round, or by its id.
        let other = change(&f, json!([{ "do": "link", "from": "b", "to": "c", "color": "red" }]));
        let other = other["changed"][0].as_str().unwrap().to_owned();
        assert_eq!(f.link(&other).unwrap().color, InkColor::Red);
        let gone = change(&f, json!([{ "do": "unlink", "from": "c", "to": "b" }]));
        assert_eq!(gone, json!({ "changed": [], "deleted": [other] }));
        change(&f, json!([{ "do": "unlink", "ids": [id] }]));
        assert_eq!(f.counts().1, 0);
        assert_eq!(
            refused(&f, json!([{ "do": "unlink", "from": "a", "to": "c" }])),
            "changes[0]: there’s no link between “a” and “c”"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "unlink", "ids": ["a"] }])),
            "changes[0]: “a” is a note; unlink takes links’ ids, or from and to"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "link", "from": "a", "to": "a" }])),
            "changes[0]: a link needs two different ends"
        );
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        assert_eq!(
            refused(&f, json!([{ "do": "link", "from": "a", "to": "f" }])),
            "changes[0]: “f” is a frame, which links can’t join"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "link", "from": "a" }])),
            "changes[0]: to is required: the id from list_board of what the arrow joins, or “self”"
        );
    }

    #[tokio::test]
    async fn groups_and_ungroups_as_the_board_does() {
        let f = Fixture::new();
        three_notes(&f);
        let grouped = change(&f, json!([{ "do": "group", "ids": ["a", "b"] }]));
        assert_eq!(grouped["groups"], json!([["a", "b"]]));
        // What's glued to them comes into the new group, which takes the old one in (GROUP-001).
        change(&f, json!([{ "do": "group", "ids": ["b", "c"] }]));
        assert_eq!(groups(&f), [["b", "c", "a"]]);
        // Already one group: nothing changes.
        assert_eq!(
            change(&f, json!([{ "do": "group", "ids": ["a", "c", "b"] }])),
            json!({ "changed": [] })
        );
        change(&f, json!([{ "do": "ungroup", "ids": ["a"] }]));
        assert!(groups(&f).is_empty());
        assert_eq!(
            refused(&f, json!([{ "do": "ungroup", "ids": ["a"] }])),
            "changes[0]: none of them is glued in a group"
        );
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        assert_eq!(
            refused(&f, json!([{ "do": "group", "ids": ["a", "f"] }])),
            "changes[0]: “f” is a frame, which can’t be glued in a group"
        );
    }

    #[tokio::test]
    async fn puts_things_in_a_frame_which_grows_to_hold_them() {
        let f = Fixture::new();
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        put_note(&f, "a", 0.0, 0.0);
        put_note(&f, "in", 3100.0, 100.0);
        change(&f, json!([{ "do": "frame", "ids": ["a", "in"], "frame": "f" }]));
        // At its first free slot (FRAME-024); the one already in it stays.
        assert_eq!(note_at(&f, "in"), (3100.0, 100.0));
        let a = note_at(&f, "a");
        assert!(centre_in(rect(3000.0, 0.0, 800.0, 600.0), a), "{a:?}");
        // A frame too small for it grows, keeping its corner.
        put_frame(&f, "small", rect(5000.0, 0.0, 250.0, 300.0));
        change(&f, json!([{ "do": "frame", "ids": ["a"], "frame": "small" }]));
        assert_eq!(note_at(&f, "a"), (5024.0, 44.0));
        let small = frame(&f, "small").unwrap();
        assert_eq!(
            (small.x, small.y, small.w, small.h),
            (5000.0, 0.0, Some(264.0), Some(300.0))
        );
        assert_eq!(
            refused(&f, json!([{ "do": "frame", "ids": ["a"], "frame": "in" }])),
            "changes[0]: “in” is a note; frame takes a frame’s id"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "frame", "ids": ["a"] }])),
            "changes[0]: frame is required: the id from list_board of the frame to put them in"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "frame", "ids": ["f"], "frame": "f" }])),
            "changes[0]: “f” can’t go in itself"
        );
    }

    #[tokio::test]
    async fn removes_things_archiving_cards_and_deleting_the_rest() {
        let f = Fixture::new();
        f.furnish();
        put_shape(&f, "sh", "rect", 0.0, 2000.0);
        put_frame(&f, "f", rect(3000.0, 0.0, 800.0, 600.0));
        let doc = f
            .board
            .put_doc(
                "p1",
                "docs/spec.md",
                nodus_board::geometry::Point { x: 0.0, y: 3000.0 },
                None,
            )
            .unwrap()
            .doc
            .id;
        let linked = change(&f, json!([{ "do": "link", "from": "n1", "to": "sh" }]));
        let link = linked["changed"][0].as_str().unwrap().to_owned();
        let removed = change(
            &f,
            json!([{ "do": "remove", "ids": ["s2", "n1", "sh", "f", "v1", doc] }]),
        );
        assert_eq!(
            removed,
            json!({
                "changed": [],
                "archived": ["s2"],
                "deleted": ["n1", "sh", link, "f", doc],
                "not_deleted": [{ "id": "v1", "reason": "Views can’t be deleted here" }]
            })
        );
        // The card is archived as the board's Archive does it, and stops.
        let card = f.node("p1", "s2").unwrap();
        assert!(card.archived);
        assert_eq!(card.archived_at, Some(NOW));
        assert!(f.sessions.log.lock().unwrap().contains(&"stop:s2".to_owned()));
        let b = board(&f);
        assert!(!b.notes.contains_key("n1") && !b.sections.contains_key("f") && !b.docs.contains_key(&doc));
        assert_eq!(f.counts(), (0, 0));
        // The doc's file stays, and its Claude stops (DOC-027).
        assert!(f.docs_log().contains(&format!("removed:p1:{doc}")));
        // Views go through the views, which say why one couldn't.
        assert!(b.views.contains_key("v1"));
        // A running card, this session's own and a rail are the user's.
        f.add("p1", node("s3", 5000.0));
        f.sessions
            .status
            .lock()
            .unwrap()
            .insert("s3".into(), SessionStatus::Working);
        assert_eq!(
            refused(&f, json!([{ "do": "remove", "ids": ["s3"] }])),
            "changes[0]: “s3” is working; only the user archives a running session"
        );
        assert_eq!(
            refused(&f, json!([{ "do": "remove", "ids": ["self"] }])),
            "changes[0]: to archive this session, call archive_self"
        );
        put_rail(&f, "r1", "Code", 0.0);
        assert_eq!(
            refused(&f, json!([{ "do": "remove", "ids": ["r1"] }])),
            "changes[0]: “r1” is a rail, which only the user deletes, from its menu"
        );
    }

    #[tokio::test]
    async fn bad_ids_and_changes_change_nothing() {
        let f = Fixture::new();
        f.furnish();
        three_notes(&f);
        f.store.update(|s| {
            s.board_mut("p1").ink = Some(vec![
                serde_json::from_value(
                    json!({ "id": "ink1", "kind": "pen", "color": "red", "points": [0, 0, 5, 5], "size": 1 }),
                )
                .unwrap(),
            ]);
        });
        f.events.take();
        let before = board(&f);
        let args = |v: Value| err(f.handlers.change_board("p1", "s1", &v));
        assert_eq!(args(json!({ "changes": "move" })), "changes must be a list");
        assert_eq!(
            args(json!({})),
            "Nothing to change: give changes, a list of what to do to which ids from list_board"
        );
        let cases = [
            (
                json!([{ "ids": ["a"] }]),
                "changes[0]: do is required: move, resize, line_up, color, restyle, link, unlink, group, ungroup, frame or remove",
            ),
            (
                json!([{ "do": "spin", "ids": ["a"] }]),
                "changes[0]: do must be move, resize, line_up, color, restyle, link, unlink, group, ungroup, frame or remove",
            ),
            (
                json!([{ "do": "move", "dx": 1 }]),
                "changes[0]: ids is required: the ids from list_board of what to change",
            ),
            (
                json!([{ "do": "move", "ids": "a", "dx": 1 }]),
                "changes[0]: ids must be a list of ids from list_board",
            ),
            (
                json!([{ "do": "move", "ids": ["a", 3], "dx": 1 }]),
                "changes[0]: ids[1] must be an id from list_board, or “self”",
            ),
            (
                json!([{ "do": "move", "ids": ["nope"], "dx": 1 }]),
                "changes[0]: there’s nothing with the id “nope” on this board; list_board lists what’s there",
            ),
            (
                json!([{ "do": "move", "ids": ["old"], "dx": 1 }]),
                "changes[0]: “old” isn’t drawn on the board right now (an archived card, an action run or a note stuck to a card can’t be changed)",
            ),
            (
                json!([{ "do": "color", "ids": ["ink1"], "color": "red" }]),
                "changes[0]: “ink1” is ink, which change_board doesn’t change; erase_from_board takes it off",
            ),
            // A later change that can't be made undoes the ones before it.
            (
                json!([
                    { "do": "move", "ids": ["a"], "dx": 5 },
                    { "do": "remove", "ids": ["n1"] },
                    { "do": "color", "ids": ["zzz"], "color": "green" }
                ]),
                "changes[2]: there’s nothing with the id “zzz” on this board; list_board lists what’s there",
            ),
        ];
        for (changes, why) in cases {
            assert_eq!(refused(&f, changes), why);
        }
        assert_eq!(board(&f), before, "nothing changed");
        assert!(f.events.take().is_empty(), "and the window heard nothing");
        assert!(f.sessions.log.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn every_board_tool_tells_the_window_what_it_changed() {
        let f = Fixture::new();
        f.furnish();
        f.events.take();
        let hi = NotePatch {
            text: Some("Hi".into()),
            color: None,
        };
        let made = f.handlers.create_note("p1", "s1", &hi).unwrap();
        let id = made["noteId"].as_str().unwrap().to_owned();
        let told = tool_changes(&f);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].0, "s1");
        assert_eq!(told[0].1.touched(), std::slice::from_ref(&id));
        assert!(told[0].1.notes[0].0.is_none(), "it came onto the board");
        let patch = NotePatch {
            text: Some("Hello".into()),
            color: None,
        };
        f.handlers.update_note("p1", "s1", &id, &patch).unwrap();
        let drawn = f
            .handlers
            .draw_on_board("p1", "s1", &json!({ "shapes": [{ "kind": "rect", "text": "API" }] }))
            .unwrap();
        let shape = drawn["shapes"]["0"].as_str().unwrap().to_owned();
        f.handlers
            .update_drawing("p1", "s1", &json!({ "items": [{ "id": shape, "x": 5 }] }))
            .unwrap();
        f.handlers
            .erase_from_board("p1", "s1", &json!({ "ids": [shape] }))
            .unwrap();
        let framed = f
            .handlers
            .create_frame("p1", "s1", &json!({ "name": "Ideas" }))
            .unwrap();
        change(&f, json!([{ "do": "move", "ids": ["n1"], "dx": 10 }]));
        let told: Vec<Vec<String>> = tool_changes(&f).into_iter().map(|(_, c)| c.touched()).collect();
        assert_eq!(
            told,
            [
                vec![id.clone()],
                vec![shape.clone()],
                vec![shape.clone()],
                vec![],
                vec![framed["frame_id"].as_str().unwrap().to_owned()],
                vec!["n1".to_owned()],
            ]
        );
        // A call that fails, or changes nothing, tells nothing.
        f.handlers.update_note("p1", "s1", "nope", &patch).unwrap_err();
        change(&f, json!([{ "do": "move", "ids": ["n1"], "dx": 0 }]));
        assert!(tool_changes(&f).is_empty());
    }

    #[tokio::test]
    async fn one_turns_changes_are_one_undo_step() {
        let f = Fixture::new();
        three_notes(&f);
        put_note(&f, "mine", 2000.0, 2000.0);
        f.events.take();
        let start = board(&f);
        // A selection ask's turn: three notes in a row, made green, one renamed.
        change(&f, json!([{ "do": "line_up", "ids": ["a", "b", "c"], "as": "row" }]));
        change(&f, json!([{ "do": "color", "ids": ["a", "b", "c"], "color": "green" }]));
        let patch = NotePatch {
            text: Some("B!".into()),
            color: None,
        };
        f.handlers.update_note("p1", "s1", "b", &patch).unwrap();
        let mut history = BoardHistory::default();
        let mut told = tool_changes(&f).into_iter();
        let (session, first) = told.next().unwrap();
        history.commit_turn(&session, first);
        // The user moves their own note meanwhile: a step of its own.
        let before = board(&f);
        f.store.update(|s| s.board_mut("p1").notes["mine"].x = 2500.0);
        history.commit(None, Change::between_states(&before, &board(&f)));
        for (session, change) in told {
            history.commit_turn(&session, change);
        }
        history.end_turn("s1");
        let done = board(&f);
        assert_eq!(note(&f, "b").text, "B!");
        assert_eq!(note(&f, "c").color, FolderColor::Green);
        // ⌘Z: the turn's step sits where its first change came, so the
        // user's move after it goes back first, alone.
        let undo = |history: &mut BoardHistory| {
            let step = history.undo(&[]).expect("a step");
            put(&f, &step.change.onto(&f.board.load_board("p1").unwrap()));
        };
        undo(&mut history);
        assert_eq!(note(&f, "mine").x, 2000.0);
        for id in ["a", "b", "c"] {
            assert_eq!(note(&f, id), done.notes[id], "{id}");
        }
        // The next ⌘Z takes all of the turn back at once; then there's nothing.
        undo(&mut history);
        for id in ["a", "b", "c", "mine"] {
            assert_eq!(note(&f, id), start.notes[id], "{id}");
        }
        assert!(!history.can_undo());
        // ⇧⌘Z makes them again.
        let step = history.redo(&[]).unwrap();
        put(&f, &step.change.onto(&f.board.load_board("p1").unwrap()));
        let step = history.redo(&[]).unwrap();
        put(&f, &step.change.onto(&f.board.load_board("p1").unwrap()));
        for id in ["a", "b", "c", "mine"] {
            assert_eq!(note(&f, id), done.notes[id], "{id}");
        }
        // The next turn is a step of its own.
        change(&f, json!([{ "do": "move", "ids": ["a"], "dx": 1 }]));
        for (session, change) in tool_changes(&f) {
            history.commit_turn(&session, change);
        }
        let step = history.undo(&[]).unwrap();
        assert_eq!(step.change.notes.len(), 1);
    }

    /// On a server board the tool works as the other board tools do there,
    /// and what it adds is the session's starter's (SRV-183).
    #[tokio::test]
    async fn a_servers_sessions_change_its_board_the_same_way() {
        let f = Fixture::on_a_server();
        three_notes(&f);
        f.store
            .update(|s| s.board_mut("p1").nodes["s1"].set_created_by(Some("alice")));
        f.events.take();
        let linked = change(
            &f,
            json!([
                { "do": "line_up", "ids": ["a", "b"] },
                { "do": "link", "from": "a", "to": "b" }
            ]),
        );
        // Links come first among what changed, then notes.
        let link = linked["changed"][0].as_str().unwrap().to_owned();
        assert_eq!(linked["changed"][1], "b");
        assert_eq!(f.link(&link).unwrap().created_by(), Some("alice"));
        assert_eq!(note_at(&f, "b"), (248.0, 0.0));
        let told = tool_changes(&f);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].0, "s1");
    }
}
