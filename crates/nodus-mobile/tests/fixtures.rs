//! The iOS app's fixtures in `apps/ios/Fixtures` (27 MOB-192, MOB-197),
//! written from real `nodus_domain` and `nodus_wire` values. The fake machine
//! serves them, and NodusKit's Swift tests decode them, so a change to the
//! domain's JSON that the app's Codable models don't follow fails there.
//!
//! The fixtures themselves are Studio, a Mac with a few things that need
//! you. `states/` holds the fake machine's other states (S10): `none`, with
//! nothing that needs you and nothing working; `many`, with more of both
//! than a phone's screen holds; `box`, a server of its own, with a call on
//! its API board (S19); `nokey`, whose Mac has no key to transcribe with
//! (S12); and `dialog`, where s-1's Claude asks in its terminal to run a
//! command (S14): `screens/s-1.ansi` is Claude Code's own output, recorded.
//! Each board's cards make its project's counts and its waiting rows, so
//! what the phone shows agrees with itself.
//!
//! Four sessions have transcripts, which `session:chat` reads: s-1, short;
//! s-3, long, with a row of each kind the chat draws (S11); s-5, which
//! ended on an error Claude can carry on past (S12); and s-2, with a visual,
//! a page and a form (S13). `files/` holds that page as a machine serves it,
//! for `GET /api/files/<id>`. `chat-entries.json` has one chat entry of each
//! kind.
//!
//! Shop's board has three rails (S16): Building, whose T-4 needs you,
//! Review and Release, paused. `rails-glance.json` is them as the phone's
//! Rails tab reads them (`nodus_mobile::rails_at_a_glance`).
//!
//! When they're out of date, this test writes them again and fails: commit
//! what it wrote.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use nodus_domain::{
    Answers, BoardLink, BoardNode, BoardPoint, BoardRail, BoardShape, BoardSnapshot, BoardTicket, CallPerson,
    CallRoster, ChatEntry, Consult, ConsultRound, Event, FolderColor, LineChanges, Need, NeedKind, PauseWhy, Presence,
    PresencePeer, Project, ProjectStats, QueuedPrompt, RailPause, Rect, SessionCard, SessionKind, SessionMeta,
    SessionStatus, TicketStatus, TranscribeResult, Transfer, presence_color,
};
use nodus_views::{ViewBoot, build_view_page};
use nodus_wire::{FEATURES, Hello, MachineKind, PROTOCOL};
use serde_json::{Map, Value, json};

/// When the fixtures happen, in ms since the epoch: 9 December 2025, 09:00
/// UTC, the fake machine's `FIXTURES_NOW`, which its live times move to now.
const DAY: f64 = 1_765_270_800_000.0;
const MINUTE: f64 = 60_000.0;
const HOUR: f64 = 60.0;

/// Claude's last words in s-3's transcript, which its card shows.
const S3_LAST: &str = "Picking up where I left off: running the tests again.";

fn hello(name: &str, kind: MachineKind) -> Hello {
    Hello {
        name: name.into(),
        kind,
        // Not this crate's version, so a release doesn't change the fixtures.
        version: "1.0.0".into(),
        protocol: PROTOCOL,
        needs_setup: false,
        features: FEATURES.iter().map(|&feature| feature.to_owned()).collect(),
        // A Mac's boards have no call (MOB-041).
        calls: kind == MachineKind::Server,
    }
}

fn project(id: &str, name: &str, color: FolderColor) -> Project {
    Project {
        id: id.into(),
        name: name.into(),
        repo_path: format!("/Users/example/Code/{}", name.to_lowercase().replace(' ', "-")),
        color,
        created_at: DAY - 30.0 * 24.0 * HOUR * MINUTE,
        opened_at: None,
        group_id: None,
        actions: None,
        focused: None,
        archived: None,
        server: None,
        worktrees: None,
        extra: Map::new(),
    }
}

/// A project last opened `minutes` before now: the Mac's grid lists the most
/// recently opened first.
fn opened(project: Project, minutes: f64) -> Project {
    Project {
        opened_at: Some(DAY - minutes * MINUTE),
        ..project
    }
}

/// A Claude card in `status` since `minutes` before now, its transcript
/// titled `title`, with Claude's last words `last`. A card that's done has no
/// process running; [`live`] gives it one.
fn card(id: &str, title: &str, status: SessionStatus, minutes: f64, last: &str) -> SessionCard {
    let at = DAY - minutes * MINUTE;
    SessionCard {
        node: BoardNode {
            session_id: id.into(),
            kind: None,
            x: 0.0,
            y: 0.0,
            archived: false,
            title: None,
            parents: None,
            created_by_app: Some(true),
            run_of: None,
            expanded: None,
            view_of: None,
            auto_mode: Some(true),
            from_view: None,
            created_at: at - 20.0 * MINUTE,
            w: None,
            h: None,
            archived_at: None,
            section_id: None,
            extra: Map::new(),
        },
        meta: Some(SessionMeta {
            session_id: id.into(),
            title: title.into(),
            first_prompt: None,
            last_prompt: None,
            last_assistant_text: (!last.is_empty()).then(|| last.into()),
            git_branch: None,
            message_count: 8,
            created_at: at - 20.0 * MINUTE,
            updated_at: at,
            transcript_path: format!("/Users/example/.claude/projects/{id}.jsonl"),
            steps: Vec::new(),
        }),
        status,
        live: status != SessionStatus::Done,
        agents: None,
        agent_count: None,
        edited_files: None,
        usage: None,
        servers: Vec::new(),
    }
}

/// A card whose turn is over, with its process still running.
fn live(mut card: SessionCard) -> SessionCard {
    card.live = true;
    card
}

/// A terminal card, with its shell running.
fn terminal(id: &str) -> SessionCard {
    let mut card = live(card(id, "", SessionStatus::Done, 90.0, ""));
    card.node.kind = Some(SessionKind::Terminal);
    card.meta = None;
    card
}

/// A view's brain, which isn't drawn: its view is (MOB-066).
fn brain(id: &str, view: &str, status: SessionStatus, minutes: f64) -> SessionCard {
    let mut card = card(id, "", status, minutes, "");
    card.node.view_of = Some(view.into());
    card
}

/// A session working on a rail's ticket, kept off the board (RAIL-140).
fn on_rail(mut card: SessionCard, rail: &str, ticket: &str) -> SessionCard {
    card.node.set_rail(Some(rail));
    card.node.set_ticket(Some(ticket));
    card
}

fn archived(mut card: SessionCard) -> SessionCard {
    card.node.archived = true;
    card.node.archived_at = Some(card.meta.as_ref().map_or(DAY, |meta| meta.updated_at));
    card
}

/// A project's board, its cards laid out three to a row.
fn board(project: &Project, cards: Vec<SessionCard>) -> BoardSnapshot {
    let cards = cards
        .into_iter()
        .enumerate()
        .map(|(at, mut card)| {
            card.node.x = (at % 3) as f64 * 320.0;
            card.node.y = (at / 3) as f64 * 220.0;
            card
        })
        .collect();
    BoardSnapshot {
        project: project.clone(),
        cards,
        archive: Rect {
            x: -320.0,
            y: 0.0,
            w: 240.0,
            h: 160.0,
        },
        sections: Vec::new(),
        notes: Vec::new(),
        views: Vec::new(),
        ink: Vec::new(),
        shapes: Vec::new(),
        links: Vec::new(),
        groups: Vec::new(),
        talks: Vec::new(),
        tiles: Vec::new(),
        goals: Vec::new(),
        coordinator: None,
        rails: Vec::new(),
        tickets: Vec::new(),
        docs: Vec::new(),
        consultants: Vec::new(),
        consults: Vec::new(),
        viewport: None,
        offline: false,
    }
}

/// A rail, made `days` before now, with its box in a row under the cards:
/// 286 wide, as rails were made before 1.0.60 (RAIL-002), so its stations
/// stack (RAIL-205).
fn rail(id: &str, name: &str, at: usize, pace: u32, days: f64) -> BoardRail {
    let mut rail = BoardRail::new(id, name, at as f64 * 320.0, 520.0, DAY - days * 24.0 * HOUR * MINUTE);
    rail.w = 286.0;
    rail.pace = pace;
    rail
}

/// An arrow from one rail to the next that moves its finished tickets on
/// (RAIL-100).
fn moves_to(id: &str, from: &str, to: &str) -> BoardLink {
    let mut link: BoardLink = serde_json::from_value(json!({
        "id": id,
        "from": { "node": from },
        "to": { "node": to },
        "color": "graphite",
        "createdAt": DAY - 3.0 * 24.0 * HOUR * MINUTE,
    }))
    .expect("a link");
    link.transfer = Some(Transfer::Move);
    link
}

/// A ticket from you, numbered `number`, made `minutes` before now and on
/// `rail` since then, with the sessions that worked on it.
fn rail_ticket(
    number: u32,
    title: &str,
    rail: &str,
    status: TicketStatus,
    minutes: f64,
    sessions: &[&str],
) -> BoardTicket {
    let mut ticket: BoardTicket = serde_json::from_value(json!({
        "id": format!("t-{number}"),
        "number": number,
        "title": title,
        "brief": title,
        "source": { "kind": "you" },
        "rail": rail,
        "status": status,
        "since": DAY - minutes * MINUTE,
        "createdAt": DAY - minutes * MINUTE,
    }))
    .expect("a ticket");
    ticket.sessions = sessions.iter().map(|s| (*s).to_owned()).collect();
    ticket
}

/// Shop's rails (27 S16): Building moves what it finishes on to Review,
/// and Review to Release, which is paused. Building's T-4 needs you, as
/// What needs you says, T-5 waits for it, and three tickets moved on from
/// it; Review checks T-2 while T-3 waits for it; Release has T-1 done.
fn shop_rails(board: &mut BoardSnapshot) {
    let (build, review, release) = ("r-build", "r-review", "r-release");
    board.rails = vec![
        rail(build, "Building", 0, 2, 3.0),
        rail(review, "Review", 1, 1, 3.0),
        BoardRail {
            paused: Some(RailPause {
                why: PauseWhy::You,
                until: None,
            }),
            ..rail(release, "Release", 2, 1, 3.0)
        },
    ];
    board.links = vec![moves_to("l-1", build, review), moves_to("l-2", review, release)];
    let day = 24.0 * HOUR;
    board.tickets = vec![
        BoardTicket {
            passed: vec![build.into(), review.into(), release.into()],
            done_at: Some(DAY - 20.0 * HOUR * MINUTE),
            ..rail_ticket(
                1,
                "Set up the price table",
                release,
                TicketStatus::Done,
                2.0 * day,
                &["s-21"],
            )
        },
        BoardTicket {
            passed: vec![build.into()],
            ..rail_ticket(
                2,
                "Round each line once",
                review,
                TicketStatus::Checking,
                day,
                &["s-22"],
            )
        },
        BoardTicket {
            passed: vec![build.into()],
            needs: vec!["t-2".into()],
            ..rail_ticket(
                3,
                "Show the total in the header",
                review,
                TicketStatus::Waiting,
                day - 60.0,
                &["s-23"],
            )
        },
        BoardTicket {
            reason: Some("Checks failed: the export test".into()),
            tries: 2,
            ..rail_ticket(4, "Add the CSV export", build, TicketStatus::NeedsYou, 90.0, &["s-4"])
        },
        BoardTicket {
            needs: vec!["t-4".into()],
            ..rail_ticket(5, "Email the CSV every Monday", build, TicketStatus::Waiting, 80.0, &[])
        },
        rail_ticket(
            6,
            "Cap coupons at one a customer",
            build,
            TicketStatus::Waiting,
            70.0,
            &[],
        ),
        rail_ticket(
            7,
            "Write the 2.4 release notes",
            release,
            TicketStatus::Waiting,
            30.0,
            &[],
        ),
    ];
}

/// A project's counts from its board's cards, as the core counts them
/// (`stats` in crates/nodus-board/src/board.rs).
fn stats(board: &BoardSnapshot) -> ProjectStats {
    let mut stats = ProjectStats::default();
    for card in &board.cards {
        let node = &card.node;
        let background = node.view_of.is_some() || node.run_of.is_some();
        if card.live {
            if background {
                stats.running.background += 1;
            } else if node.kind == Some(SessionKind::Terminal) {
                stats.running.terminals += 1;
            } else {
                stats.running.sessions += 1;
            }
        }
        if node.view_of.is_some() {
            continue;
        }
        stats.total += 1;
        if node.archived {
            continue;
        }
        stats.active += 1;
        if card.live {
            match card.status {
                SessionStatus::Working => stats.working += 1,
                SessionStatus::Waiting => stats.waiting += 1,
                SessionStatus::Done => {}
            }
        }
    }
    stats
}

fn need(kind: NeedKind, project: &Project, title: &str, minutes: f64) -> Need {
    Need {
        kind,
        project_id: project.id.clone(),
        project_name: project.name.clone(),
        session_id: None,
        ticket_id: None,
        view_id: None,
        title: title.into(),
        since: DAY - minutes * MINUTE,
    }
}

fn form(project: &Project, session: &str, title: &str, minutes: f64) -> Need {
    Need {
        session_id: Some(session.into()),
        ..need(NeedKind::Form, project, title, minutes)
    }
}

fn ticket(project: &Project, ticket: &str, title: &str, session: Option<&str>, minutes: f64) -> Need {
    Need {
        ticket_id: Some(ticket.into()),
        session_id: session.map(Into::into),
        ..need(NeedKind::Ticket, project, title, minutes)
    }
}

fn view(project: &Project, view: &str, brain: &str, title: &str, minutes: f64) -> Need {
    Need {
        view_id: Some(view.into()),
        session_id: Some(brain.into()),
        ..need(NeedKind::View, project, title, minutes)
    }
}

/// What one state of a fake machine answers.
struct Machine {
    /// Its hello, or None for the fixtures' own.
    hello: Option<Hello>,
    /// Its projects; a state that leaves them out has the fixtures' own.
    projects: Vec<Project>,
    write_projects: bool,
    /// Each project's board. A project with none counts nothing.
    boards: Vec<BoardSnapshot>,
    /// Forms, tickets and views that need you: the waiting cards are added.
    needs: Vec<Need>,
    /// The events a socket gets as it opens, or None for the list of needs
    /// alone.
    events: Option<Vec<Event>>,
}

impl Machine {
    /// Everything that needs you, oldest first, as `needs:list` gives it
    /// (MOB-060, MOB-068): the waiting Claude cards, titled as the board
    /// titles them (MOB-062), and the rest. A session on a rail's ticket is
    /// the ticket's.
    fn needs(&self) -> Vec<Need> {
        let mut needs = self.needs.clone();
        for board in &self.boards {
            for card in &board.cards {
                let node = &card.node;
                if card.status != SessionStatus::Waiting
                    || node.archived
                    || node.view_of.is_some()
                    || node.rail().is_some()
                {
                    continue;
                }
                let meta = card.meta.as_ref().expect("a Claude card has a transcript");
                needs.push(Need {
                    session_id: Some(node.session_id.clone()),
                    since: meta.updated_at,
                    ..need(NeedKind::Waiting, &board.project, &meta.title, 0.0)
                });
            }
        }
        needs.sort_by(|a, b| a.since.total_cmp(&b.since));
        needs
    }

    fn stats(&self) -> Value {
        let mut all = Map::new();
        for project in &self.projects {
            let counted = self
                .boards
                .iter()
                .find(|board| board.project.id == project.id)
                .map(stats)
                .unwrap_or_default();
            all.insert(project.id.clone(), json!(counted));
        }
        Value::Object(all)
    }

    fn write(&self, writer: &mut Writer, folder: &str) {
        if let Some(hello) = &self.hello {
            writer.json(&format!("{folder}hello.json"), hello);
        }
        let needs = self.needs();
        let events = self
            .events
            .clone()
            .unwrap_or_else(|| vec![Event::Needs { needs: needs.clone() }]);
        writer.json(&format!("{folder}events.json"), &events);
        if self.write_projects {
            writer.json(&format!("{folder}answers/projects/list.json"), &self.projects);
        }
        writer.json(&format!("{folder}answers/projects/stats.json"), &self.stats());
        writer.json(&format!("{folder}answers/needs/list.json"), &needs);
        for board in &self.boards {
            writer.json(&format!("{folder}answers/board/load/{}.json", board.project.id), board);
        }
    }
}

/// Shop's view (S17), with a page of its own: a lowercase UUID, as the board
/// names a view, so `GET /api/files/<id>` serves its page (MOB-194).
const BASKETS_VIEW: &str = "9b0c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e";
/// Shop's picture on the board (S17), as a server names an upload.
const PICTURE: &str = "3f1b6a2c-0d4e-4a51-9c7e-8b2f5d1e6a90.png";

/// A value of the domain's from its JSON, as a machine keeps it.
fn kept<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("the domain's JSON")
}

/// Everything else on Shop's board (27 S17), one of each kind the phone
/// draws (MOB-202, MOB-203) round the cards and rails: the Checkout frame
/// round s-1 and s-3, a note linked to s-3, a sticker on s-5, the Basket
/// sizes view, a small flow of shapes with links and a label, a picture,
/// ink round the flow, a doc, a goal, a scheduled action's tile and a loose
/// ticket. Below the rails, so a phone held upright fits it.
fn shop_things(board: &mut BoardSnapshot) {
    let at = DAY - 2.0 * 24.0 * HOUR * MINUTE;
    board.sections = vec![kept(json!({
        "id": "f-checkout", "name": "Checkout", "color": "orange",
        "x": -24, "y": -44, "w": 656, "h": 284, "createdAt": at,
    }))];
    board.notes = vec![
        kept(json!({
            "id": "n-coupons", "text": "Ask Sam about the coupon rules before Friday.",
            "color": "yellow", "x": 680, "y": 0, "createdAt": at,
        })),
        // NOTEUI-033: a sticker on the card it started.
        kept(json!({
            "id": "n-today", "text": "Ship today", "color": "pink",
            "x": 0, "y": 0, "sessionId": "s-5", "createdAt": at,
        })),
    ];
    board.views = vec![kept(json!({
        "id": BASKETS_VIEW, "title": "Basket sizes", "description": "How big baskets are this week",
        "x": 680, "y": 248, "w": 300, "h": 200, "version": 1, "createdAt": at, "updatedAt": at,
    }))];
    let shape = |id: &str, kind: &str, rect: [f64; 4], color: &str, text: &str| -> BoardShape {
        kept(json!({
            "id": id, "kind": kind, "x": rect[0], "y": rect[1], "w": rect[2], "h": rect[3],
            "color": color, "text": text, "createdAt": at,
        }))
    };
    board.shapes = vec![
        shape("sh-basket", "rect", [0.0, 1080.0, 180.0, 84.0], "graphite", "Basket"),
        shape("sh-paid", "diamond", [250.0, 1062.0, 150.0, 120.0], "blue", "Paid?"),
        shape(
            "sh-orders",
            "cylinder",
            [470.0, 1072.0, 160.0, 100.0],
            "green",
            "Orders",
        ),
        BoardShape {
            image: Some(PICTURE.into()),
            ..shape("sh-hero", "image", [700.0, 1040.0, 240.0, 160.0], "graphite", "")
        },
    ];
    let link = |id: &str, from: Value, to: Value, rest: Value| -> BoardLink {
        let mut link = json!({ "id": id, "from": from, "to": to, "color": "graphite", "createdAt": at });
        link.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
        kept(link)
    };
    board.links.extend([
        link(
            "l-3",
            json!({ "node": "sh-basket" }),
            json!({ "node": "sh-paid" }),
            json!({}),
        ),
        link(
            "l-4",
            json!({ "node": "sh-paid" }),
            json!({ "node": "sh-orders" }),
            json!({ "label": "yes", "route": "straight", "color": "green" }),
        ),
        link(
            "l-5",
            json!({ "node": "n-coupons" }),
            json!({ "node": "s-3" }),
            json!({ "dashed": true, "endHead": "dot" }),
        ),
    ]);
    // A ring round Paid?, an arrow at the picture and a word by it.
    let ring: Vec<f64> = (0..=24)
        .flat_map(|i| {
            let a = f64::from(i) / 24.0 * std::f64::consts::TAU;
            [(325.0 + 100.0 * a.cos()).round(), (1122.0 + 78.0 * a.sin()).round()]
        })
        .collect();
    board.ink = vec![
        kept(json!({ "id": "i-ring", "kind": "pen", "color": "red", "points": ring, "size": 1 })),
        kept(json!({ "id": "i-arrow", "kind": "arrow", "color": "blue", "points": [990, 1262, 920, 1196], "size": 1 })),
        kept(
            json!({ "id": "i-new", "kind": "text", "color": "purple", "points": [960, 1266], "size": 1.2, "text": "new!" }),
        ),
    ];
    board.docs = vec![kept(json!({
        "id": "d-pricing", "path": "/Users/example/Code/shop/docs/pricing.md", "x": 0, "y": 1290, "createdAt": at,
    }))];
    board.goals = vec![kept(json!({
        "id": "g-fast", "title": "Checkout under 2 s", "mission": "Get the checkout page under two seconds",
        "sessionId": "s-3", "x": 250, "y": 1290, "status": "active", "progress": 64,
        "every": 86_400_000, "maxCheckIns": 30, "createdAt": at,
    }))];
    board.tiles = vec![kept(json!({
        "id": "a-report", "x": 610, "y": 1290, "handled": at, "createdAt": at,
    }))];
    board.tickets.push(kept(json!({
        "id": "t-8", "number": 8, "title": "Try Apple Pay at checkout", "brief": "Try Apple Pay at checkout",
        "source": { "kind": "you" }, "rail": "", "x": 610, "y": 1450, "status": "waiting",
        "since": at, "createdAt": at,
    })));
}

/// Shop's board once s-1 has moved left out of its frame, as another
/// device would move it (S17's `moved` state).
fn moved(mut board: BoardSnapshot) -> BoardSnapshot {
    let card = board.cards.iter_mut().find(|c| c.node.session_id == "s-1").unwrap();
    card.node.x = -380.0;
    board
}

/// The Basket sizes view's page as a machine serves it (VIEW-022).
fn baskets_page() -> String {
    build_view_page(
        r#"<!doctype html><html><head><title>Basket sizes</title></head><body>
<main style="padding:24px;font:15px -apple-system,system-ui,sans-serif">
<h1 style="font-size:20px;margin:0 0 12px">Basket sizes</h1>
<p>1 item: 42%</p><p>2–3 items: 38%</p><p>4 or more: 20%</p>
</main></body></html>
"#,
        &ViewBoot {
            view_id: BASKETS_VIEW.into(),
            title: "Basket sizes".into(),
            ..ViewBoot::default()
        },
    )
}

/// Shop's picture: a hero image's sky, a sun and the ground, 240 × 160,
/// as a PNG.
fn picture() -> Vec<u8> {
    let image = image::RgbImage::from_fn(240, 160, |x, y| {
        let (fx, fy) = (f64::from(x), f64::from(y));
        if fy > 112.0 {
            image::Rgb([86, 160, 92])
        } else if (fx - 168.0).hypot(fy - 52.0) < 22.0 {
            image::Rgb([255, 196, 61])
        } else {
            let t = fy / 112.0;
            image::Rgb([(120.0 + 90.0 * t) as u8, (178.0 + 50.0 * t) as u8, 240])
        }
    });
    let mut bytes = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .expect("a PNG");
    bytes
}

fn shop() -> Project {
    Project {
        worktrees: Some(true),
        ..opened(project("p-shop", "Shop", FolderColor::Orange), 5.0)
    }
}

fn site() -> Project {
    Project {
        group_id: Some("g-web".into()),
        focused: Some(true),
        ..project("p-site", "Website", FolderColor::Blue)
    }
}

fn prototype() -> Project {
    Project {
        archived: Some(true),
        ..project("p-old", "Prototype", FolderColor::Graphite)
    }
}

/// The fixtures themselves: Studio, a Mac, with one of each kind of need.
fn studio() -> Machine {
    let (shop, site) = (shop(), site());
    let needs = vec![
        ticket(&shop, "t-4", "T-4 Add the CSV export", Some("s-4"), 42.0),
        form(&site, "s-2", "Pick the hero image", 6.0),
        view(&site, "v-sales", "s-6", "Sales this week", 1.0),
    ];
    let mut shop_board = board(
        &shop,
        vec![
            card(
                "s-1",
                "Fix the checkout total",
                SessionStatus::Waiting,
                12.0,
                "Each line is rounded before the lines are added up, so the cents drift. Shall I make the change?",
            ),
            card(
                "s-3",
                "Move the totals into one place",
                SessionStatus::Working,
                2.0,
                S3_LAST,
            ),
            on_rail(
                card("s-4", "T-4 Add the CSV export", SessionStatus::Waiting, 42.0, ""),
                "r-build",
                "t-4",
            ),
            card(
                "s-5",
                "Tidy the README",
                SessionStatus::Done,
                3.0 * HOUR,
                "The README now starts with how to run the shop on your Mac.",
            ),
            terminal("s-7"),
            archived(card(
                "s-8",
                "Try a one-page checkout",
                SessionStatus::Done,
                3.0 * 24.0 * HOUR,
                "",
            )),
            // The rails' sessions whose tries are over (S16).
            on_rail(
                card(
                    "s-21",
                    "T-1 Set up the price table",
                    SessionStatus::Done,
                    20.0 * HOUR,
                    "The price table is in, with a test for each tier.",
                ),
                "r-release",
                "t-1",
            ),
            on_rail(
                card(
                    "s-22",
                    "T-2 Round each line once",
                    SessionStatus::Done,
                    25.0,
                    "Each line is rounded once now, and the totals add up.",
                ),
                "r-review",
                "t-2",
            ),
            on_rail(
                card(
                    "s-23",
                    "T-3 Show the total in the header",
                    SessionStatus::Done,
                    3.0 * HOUR,
                    "The header shows the basket's total.",
                ),
                "r-build",
                "t-3",
            ),
        ],
    );
    shop_rails(&mut shop_board);
    shop_things(&mut shop_board);
    let site_board = board(
        &site,
        vec![
            live(card(
                "s-2",
                "Refresh the landing page",
                SessionStatus::Done,
                6.0,
                "I've put three hero images up for you to pick from.",
            )),
            card(
                "s-9",
                "Write the pricing page",
                SessionStatus::Working,
                4.0,
                "Drafting the copy for the three plans.",
            ),
            brain("s-6", "v-sales", SessionStatus::Waiting, 1.0),
            card(
                "s-10",
                "Fix the footer links",
                SessionStatus::Done,
                26.0 * HOUR,
                "All 14 footer links point at live pages now.",
            ),
            terminal("s-11"),
        ],
    );
    let mut machine = Machine {
        hello: Some(hello("Studio", MachineKind::Mac)),
        projects: vec![shop, site, prototype()],
        write_projects: true,
        boards: vec![shop_board, site_board],
        needs,
        events: None,
    };
    machine.events = Some(vec![
        Event::Status {
            session_id: "s-1".into(),
            status: SessionStatus::Waiting,
            live: true,
        },
        Event::Needs { needs: machine.needs() },
        Event::Queue {
            session_id: "s-1".into(),
            items: queue(),
        },
        Event::BoardChanged {
            project_id: "p-shop".into(),
        },
    ]);
    machine
}

/// `states/none`: Studio with nothing that needs you and nothing working.
fn none() -> Machine {
    let (shop, site) = (shop(), site());
    let shop_board = board(
        &shop,
        vec![
            live(card(
                "s-1",
                "Fix the checkout total",
                SessionStatus::Done,
                9.0,
                "The total is rounded once, at the end, and the tests pass.",
            )),
            card(
                "s-3",
                "Move the totals into one place",
                SessionStatus::Done,
                40.0,
                "Every total goes through total.ts now.",
            ),
            card(
                "s-5",
                "Tidy the README",
                SessionStatus::Done,
                3.0 * HOUR,
                "The README now starts with how to run the shop on your Mac.",
            ),
        ],
    );
    let site_board = board(
        &site,
        vec![card(
            "s-9",
            "Write the pricing page",
            SessionStatus::Done,
            2.0 * HOUR,
            "The pricing page is up at /pricing.",
        )],
    );
    // As a machine says it when the fixtures' Studio comes to this: nothing
    // needs you, the waiting and working sessions are done, and Shop's
    // board changed.
    let events = vec![
        Event::Needs { needs: Vec::new() },
        Event::Status {
            session_id: "s-1".into(),
            status: SessionStatus::Done,
            live: true,
        },
        Event::Status {
            session_id: "s-3".into(),
            status: SessionStatus::Done,
            live: false,
        },
        Event::BoardChanged {
            project_id: shop.id.clone(),
        },
    ];
    Machine {
        hello: None,
        projects: vec![shop, site, prototype()],
        write_projects: false,
        boards: vec![shop_board, site_board],
        needs: Vec::new(),
        events: Some(events),
    }
}

/// `states/many`: Studio with more than a phone's screen holds.
fn many() -> Machine {
    let shop = opened(shop(), 5.0);
    let site = opened(site(), 20.0);
    let billing = opened(project("p-billing", "Billing", FolderColor::Red), 45.0);
    let design = opened(project("p-design", "Design system", FolderColor::Purple), 3.0 * HOUR);
    let data = opened(project("p-data", "Data pipeline", FolderColor::Yellow), 5.0 * HOUR);
    let infra = opened(project("p-infra", "Infra", FolderColor::Graphite), 26.0 * HOUR);
    let mobile = opened(project("p-mobile", "Mobile app", FolderColor::Pink), 2.0 * 24.0 * HOUR);
    let needs = vec![
        ticket(&billing, "t-12", "T-12 Retry failed payments", None, 3.0 * 24.0 * HOUR),
        view(&data, "v-signups", "s-d9", "Daily signups", 26.0 * HOUR),
        form(&shop, "s-5", "Pick the shipping options", 3.0 * HOUR),
        ticket(&shop, "t-9", "T-9 Gift cards", Some("s-s9"), 2.0 * HOUR + 5.0),
        form(&design, "s-g1", "Name the new colour tokens", 41.0),
        ticket(&data, "t-31", "T-31 Backfill March", Some("s-d4"), 15.0),
        view(&billing, "v-refunds", "s-b9", "Refunds this month", 8.0),
        form(&site, "s-2", "Pick the hero image", 1.0),
    ];
    let boards = vec![
        board(
            &shop,
            vec![
                card(
                    "s-1",
                    "Fix the checkout total",
                    SessionStatus::Waiting,
                    3.0,
                    "Shall I round once, at the end?",
                ),
                card(
                    "s-3",
                    "Move the totals into one place",
                    SessionStatus::Working,
                    2.0,
                    S3_LAST,
                ),
                live(card(
                    "s-5",
                    "Shipping for Europe",
                    SessionStatus::Done,
                    3.0 * HOUR,
                    "Three ways to ship to Europe are up for you to pick from.",
                )),
                on_rail(
                    card("s-s9", "T-9 Gift cards", SessionStatus::Done, 2.0 * HOUR + 5.0, ""),
                    "r-build",
                    "t-9",
                ),
            ],
        ),
        board(
            &site,
            vec![
                live(card(
                    "s-2",
                    "Refresh the landing page",
                    SessionStatus::Done,
                    1.0,
                    "I've put three hero images up for you to pick from.",
                )),
                card(
                    "s-9",
                    "Write the pricing page",
                    SessionStatus::Working,
                    4.0,
                    "Drafting the copy for the three plans.",
                ),
                card(
                    "s-12",
                    "Rewrite the pricing FAQ",
                    SessionStatus::Waiting,
                    27.0,
                    "Can I drop the question about invoices?",
                ),
            ],
        ),
        board(
            &billing,
            vec![
                card(
                    "s-b1",
                    "Split invoices by currency",
                    SessionStatus::Working,
                    11.0,
                    "Adding a currency column to the invoices table.",
                ),
                brain("s-b9", "v-refunds", SessionStatus::Waiting, 8.0),
            ],
        ),
        board(
            &design,
            vec![live(card(
                "s-g1",
                "New colour tokens",
                SessionStatus::Done,
                41.0,
                "The tokens are up for you to name.",
            ))],
        ),
        board(
            &data,
            vec![
                card(
                    "s-d1",
                    "Load the March events",
                    SessionStatus::Working,
                    34.0,
                    "Loading day 18 of 31.",
                ),
                on_rail(
                    card("s-d4", "T-31 Backfill March", SessionStatus::Done, 15.0, ""),
                    "r-data",
                    "t-31",
                ),
                brain("s-d9", "v-signups", SessionStatus::Waiting, 26.0 * HOUR),
            ],
        ),
        board(
            &infra,
            vec![card(
                "s-i1",
                "Upgrade the Postgres cluster",
                SessionStatus::Waiting,
                5.0 * HOUR,
                "May I restart the replica now?",
            )],
        ),
        board(
            &mobile,
            vec![
                card(
                    "s-m1",
                    "Fix the login screen on small phones",
                    SessionStatus::Waiting,
                    65.0,
                    "Shall I shrink the logo, or move it up?",
                ),
                card(
                    "s-m2",
                    "Add dark mode to Settings",
                    SessionStatus::Working,
                    6.0,
                    "Going through the Settings screens one by one.",
                ),
            ],
        ),
    ];
    Machine {
        hello: None,
        projects: vec![shop, site, billing, design, data, infra, mobile, prototype()],
        write_projects: true,
        boards,
        needs,
        events: None,
    }
}

/// `states/box`: Box, a server of its own.
fn server() -> Machine {
    let api = opened(project("p-api", "API", FolderColor::Green), 30.0);
    let docs = opened(project("p-docs", "Docs", FolderColor::Purple), 4.0 * HOUR);
    let support = project("p-support", "Support bot", FolderColor::Blue);
    let needs = vec![
        ticket(&docs, "t-7", "T-7 Document the webhooks", Some("s-x4"), 50.0),
        form(&support, "s-x7", "Choose the escalation rules", 4.0),
    ];
    let boards = vec![
        board(
            &api,
            vec![
                card(
                    "s-x1",
                    "Rate-limit the export endpoint",
                    SessionStatus::Waiting,
                    18.0,
                    "Should the limit be per member or per server?",
                ),
                card(
                    "s-x2",
                    "Add pagination to /orders",
                    SessionStatus::Working,
                    7.0,
                    "Writing the tests for the next-page cursor.",
                ),
            ],
        ),
        board(
            &docs,
            vec![on_rail(
                card("s-x4", "T-7 Document the webhooks", SessionStatus::Done, 50.0, ""),
                "r-docs",
                "t-7",
            )],
        ),
        board(
            &support,
            vec![live(card(
                "s-x7",
                "Escalate angry customers",
                SessionStatus::Done,
                4.0,
                "Three ways to escalate are up for you to choose from.",
            ))],
        ),
    ];
    let mut machine = Machine {
        hello: Some(hello("Box", MachineKind::Server)),
        projects: vec![api, docs, support],
        write_projects: true,
        boards,
        needs,
        events: None,
    };
    // S17, MOB-205: Sam and Ana are on API's board, Sam's pointer on it.
    let peer = |login: &str, device: &str, cursor: Option<BoardPoint>| PresencePeer {
        login: login.into(),
        device: device.into(),
        color: presence_color(login).into(),
        cursor,
        viewport: None,
    };
    // S19, MOB-241: Sam and Ana are in API's call, Ana from Docs' board.
    let person = |login: &str, slot: u8, board: &str| CallPerson {
        login: login.into(),
        device: format!("d-{login}"),
        slot,
        board: Some(board.into()),
        prompting: false,
    };
    machine.events = Some(vec![
        Event::Needs { needs: machine.needs() },
        Event::Presence(Presence {
            project: "p-api".into(),
            peers: vec![
                peer("sam", "d-sam", Some(BoardPoint { x: 420.0, y: 150.0 })),
                peer("ana", "d-ana", None),
            ],
        }),
        Event::Call(CallRoster {
            project: "p-api".into(),
            people: vec![person("sam", 0, "p-api"), person("ana", 1, "p-docs")],
        }),
    ]);
    machine
}

fn queue() -> Vec<QueuedPrompt> {
    vec![QueuedPrompt {
        id: "q-1".into(),
        text: "Then add a test for it".into(),
        at: DAY - 2.0 * MINUTE,
    }]
}

/// A short session as Claude Code writes its transcript: a prompt, words,
/// a tool call and its result, and a question back.
fn transcript() -> Vec<Value> {
    let at = |second: u32| format!("2026-12-09T09:{:02}:{:02}Z", 50 + second / 60, second % 60);
    let user = |uuid: &str, second: u32, content: Value| json!({ "type": "user", "uuid": uuid, "timestamp": at(second), "message": { "role": "user", "content": content } });
    let assistant = |uuid: &str, second: u32, block: Value| json!({ "type": "assistant", "uuid": uuid, "timestamp": at(second), "message": { "role": "assistant", "content": [block] } });
    vec![
        user(
            "u-1",
            0,
            json!("The checkout total is a cent off sometimes. Can you find out why?"),
        ),
        assistant(
            "a-1",
            4,
            json!({ "type": "text", "text": "I'll look at how the total is rounded." }),
        ),
        assistant(
            "a-2",
            5,
            json!({ "type": "tool_use", "id": "toolu_01", "name": "Read", "input": { "file_path": "/Users/example/Code/shop/src/checkout/total.ts" } }),
        ),
        user(
            "u-2",
            6,
            json!([{ "type": "tool_result", "tool_use_id": "toolu_01", "is_error": false, "content": [{ "type": "text", "text": "export const total = (lines: Line[]) =>\n  lines.reduce((sum, line) => sum + round(line.price * line.qty), 0);" }] }]),
        ),
        assistant(
            "a-3",
            15,
            json!({ "type": "text", "text": "Each line is **rounded before** the lines are added up, so the cents drift. Rounding once, at the end, fixes it.\n\nShall I make the change?" }),
        ),
    ]
}

/// A transcript as Claude Code writes it, a line at a time, each line a few
/// seconds after the one before.
struct Lines {
    lines: Vec<Value>,
    /// Seconds since 09:00 on the transcripts' day.
    second: u32,
    count: u32,
}

#[allow(clippy::needless_pass_by_value)] // Helpers that build JSON lines read clearer taking values.
impl Lines {
    fn starting(minute: u32) -> Self {
        Self {
            lines: Vec::new(),
            second: minute * 60,
            count: 0,
        }
    }

    /// Adds a line `gap` seconds after the last, with its uuid and time.
    fn add(&mut self, gap: u32, mut line: Value) -> String {
        self.second += gap;
        self.count += 1;
        let uuid = format!("l-{}", self.count);
        let (hour, minute, second) = (9 + self.second / 3600, self.second / 60 % 60, self.second % 60);
        line["uuid"] = json!(uuid);
        line["timestamp"] = json!(format!("2026-12-09T{hour:02}:{minute:02}:{second:02}Z"));
        self.lines.push(line);
        uuid
    }

    /// The user comes back after a while.
    fn pause(&mut self, minutes: u32) {
        self.second += minutes * 60;
    }

    fn user(&mut self, text: &str) {
        self.add(
            20,
            json!({ "type": "user", "message": { "role": "user", "content": text } }),
        );
    }

    fn say(&mut self, text: &str) {
        self.add(
            4,
            json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } }),
        );
    }

    /// A tool call, with no result yet: still running.
    fn call(&mut self, name: &str, input: Value) -> String {
        let id = format!("toolu_{:02}", self.count + 1);
        self.add(
            2,
            json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } }),
        );
        id
    }

    fn result(&mut self, id: &str, failed: bool, text: &str) {
        self.add(
            1,
            json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": failed, "content": [{ "type": "text", "text": text }] }] } }),
        );
    }

    /// A tool call and its result.
    fn ran(&mut self, name: &str, input: Value, failed: bool, text: &str) -> String {
        let id = self.call(name, input);
        self.result(&id, failed, text);
        id
    }

    fn read(&mut self, path: &str) {
        let file = format!("/Users/example/Code/shop/{path}");
        self.ran("Read", json!({ "file_path": file }), false, "(the file)");
    }

    fn edit(&mut self, path: &str, old: &str, new: &str) {
        let file = format!("/Users/example/Code/shop/{path}");
        self.ran(
            "Edit",
            json!({ "file_path": file, "old_string": old, "new_string": new }),
            false,
            "The file was updated.",
        );
    }

    /// CHAT-017: Claude Code summed the conversation up.
    fn compacted(&mut self) {
        self.add(
            30,
            json!({ "type": "system", "subtype": "compact_boundary", "content": "Conversation compacted" }),
        );
        self.add(
            1,
            json!({ "type": "user", "isCompactSummary": true, "message": { "role": "user", "content": "This session is being continued from a previous conversation…" } }),
        );
    }

    /// CHAT-012
    fn interrupted(&mut self) {
        self.add(
            3,
            json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } }),
        );
    }

    /// CHAT-016: the API error Claude's turn ended on.
    fn api_error(&mut self, error: &str, text: &str) {
        self.add(
            40,
            json!({ "type": "assistant", "isApiErrorMessage": true, "error": error, "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } }),
        );
    }

    fn text(&self) -> String {
        self.lines.iter().map(|line| format!("{line}\n")).collect()
    }
}

/// s-3, a long session: six turns, one reading the whole checkout,
/// a summary of the conversation, an interrupted turn, a form and its
/// answers, a failed test, an API error and Continue, and a call still
/// running. More rows than the phone shows at first (MOB-122).
fn long_transcript() -> Lines {
    let mut t = Lines::starting(2);
    t.user("Get the shop running on my Mac first, and check its tests pass.");
    t.say("I'll see what it needs to build.");
    for path in ["package.json", "README.md", "tsconfig.json", ".nvmrc"] {
        t.read(path);
    }
    t.ran("Bash", json!({ "command": "node --version" }), false, "v22.11.0");
    t.ran(
        "Bash",
        json!({ "command": "npm install" }),
        false,
        "added 412 packages in 9s",
    );
    t.ran(
        "Bash",
        json!({ "command": "npm run build" }),
        true,
        "error TS5103: Invalid value for '--ignoreDeprecations'.",
    );
    t.edit("tsconfig.json", "\"ignoreDeprecations\": \"5.0\",\n", "");
    t.ran("Bash", json!({ "command": "npm run build" }), false, "Built in 2.1s");
    t.ran("Bash", json!({ "command": "npm test" }), false, "40 passing");
    for path in [
        "test/cart.test.ts",
        "test/total.test.ts",
        "test/tax.test.ts",
        "test/discounts.test.ts",
        "test/shipping.test.ts",
        "test/receipt.test.ts",
        "test/pdf.test.ts",
    ] {
        t.read(path);
    }
    t.say(
        "It builds and runs now. One line of `tsconfig.json` asked for an option the installed TypeScript no longer \
         takes, so I took it out.\n\n\
         - `npm run dev` serves the shop on port 3000\n\
         - `npm test` runs all 40 tests, which pass\n\n\
         No test covers a basket whose lines round differently from its total.",
    );

    t.pause(8);
    t.user("Read through the checkout and tell me how a total is worked out, start to finish.");
    t.say("I'll start from the cart and follow a total through to the receipt.");
    t.ran("Glob", json!({ "pattern": "src/**/*.ts" }), false, "(24 files)");
    for path in [
        "src/cart/cart.ts",
        "src/cart/line.ts",
        "src/cart/summary.ts",
        "src/cart/storage.ts",
        "src/checkout/total.ts",
        "src/checkout/tax.ts",
        "src/checkout/discounts.ts",
        "src/checkout/shipping.ts",
        "src/checkout/currency.ts",
        "src/money/round.ts",
        "src/money/format.ts",
        "src/invoices/pdf.ts",
        "src/invoices/lines.ts",
        "src/emails/receipt.ts",
        "src/emails/layout.ts",
    ] {
        t.read(path);
    }
    t.ran(
        "Grep",
        json!({ "pattern": "round\\(", "path": "src" }),
        false,
        "(7 matches)",
    );
    t.say(
        "## How a total is worked out\n\n\
         1. **The cart** keeps each line's `price` and `qty` (`src/cart/line.ts`).\n\
         2. **Discounts** come off each line before tax (`discounts.ts`).\n\
         3. **Tax** is added per line, at the line's own rate (`tax.ts`).\n\
         4. **The total** adds the lines up, then shipping (`total.ts`).\n\n\
         The receipt and the invoice PDF don't reuse that total. Each works it out again:\n\n\
         ```ts\nconst total = lines.reduce((sum, l) => sum + round(l.price * l.qty), 0);\n```\n\n\
         So there are three places that round on their own.",
    );

    t.pause(5);
    t.user("Which of those round, and when?");
    t.ran(
        "Grep",
        json!({ "pattern": "round\\(|toFixed", "path": "src" }),
        false,
        "(9 matches)",
    );
    for path in ["src/money/round.ts", "src/invoices/pdf.ts", "src/emails/receipt.ts"] {
        t.read(path);
    }
    t.say(
        "Four places round a price:\n\n\
         | Where | When |\n|---|---|\n\
         | `total.ts` | each line, before adding |\n\
         | `summary.ts` | each line, for display |\n\
         | `pdf.ts` | the total, after tax |\n\
         | `receipt.ts` | each line, after tax |\n\n\
         A cent goes missing when lines rounded one at a time add up to something other than the total rounded once.",
    );
    t.pause(4);
    t.compacted();

    t.pause(1);
    t.user("Write that down in NOTES.md so we don't lose it.");
    t.ran(
        "Write",
        json!({ "file_path": "/Users/example/Code/shop/NOTES.md", "content": "# Rounding\n\nFour places round a price:\n\n- total.ts: each line, before adding\n- summary.ts: each line, for display\n- pdf.ts: the total, after tax\n- receipt.ts: each line, after tax\n" }),
        false,
        "File created.",
    );
    t.say("Done: *NOTES.md* lists the four places and when each one rounds.");

    t.pause(3);
    t.user("Also check the refunds code");
    t.ran(
        "Grep",
        json!({ "pattern": "refund", "path": "src" }),
        false,
        "(3 matches)",
    );
    t.read("src/refunds/refund.ts");
    t.interrupted();

    t.pause(2);
    t.user("Move the rounding into one place, so every total goes through total.ts.");
    t.say("I'll find every caller first.");
    t.ran(
        "Grep",
        json!({ "pattern": "round\\(", "path": "src" }),
        false,
        "(7 matches)",
    );
    for path in [
        "src/checkout/total.ts",
        "src/cart/summary.ts",
        "src/invoices/pdf.ts",
        "src/emails/receipt.ts",
    ] {
        t.read(path);
    }
    t.say("Four places round a price on their own. One choice before I move them:");
    let form = t.ran(
        "mcp__nodus__ask",
        json!({ "title": "Where the rounding goes", "questions": [
            { "title": "Round where?", "choices": ["Once, on the order total", "On each line, as now"] },
            { "title": "Keep the old round() helper?", "choices": ["No, remove it", "Yes, for now"] },
        ] }),
        false,
        "The form is in the chat.",
    );
    let answers = Answers {
        to: form,
        title: "Where the rounding goes".into(),
        answers: json!({ "Round where?": "Once, on the order total", "Keep the old round() helper?": "No, remove it" }),
    };
    t.user(&answers.to_message());
    t.edit(
        "src/checkout/total.ts",
        "export const total = (lines: Line[]) =>\n  lines.reduce((sum, line) => sum + round(line.price * line.qty), 0);",
        "export const subtotal = (lines: Line[]) =>\n  lines.reduce((sum, line) => sum + line.price * line.qty, 0);\n\nexport const total = (lines: Line[], shipping = 0) =>\n  roundCents(subtotal(lines) + shipping);",
    );
    t.edit(
        "src/cart/summary.ts",
        "const shown = lines.map((l) => round(l.price * l.qty));\nconst sum = shown.reduce(add, 0);",
        "const sum = total(lines);",
    );
    t.edit(
        "src/invoices/pdf.ts",
        "const due = round(sumLines(lines) * (1 + rate));",
        "const due = total(lines);",
    );
    t.edit(
        "src/emails/receipt.ts",
        "row.amount = round(row.price * row.qty * (1 + row.rate));",
        "row.amount = row.price * row.qty * (1 + row.rate);",
    );
    t.ran(
        "Bash",
        json!({ "command": "npm test", "description": "Run the tests" }),
        true,
        "1 failing\n\n  total\n    ✗ rounds each line",
    );
    t.say("One test still expects each line to be rounded. It should round once now, so I'll change it.");
    t.edit(
        "test/total.test.ts",
        "it('rounds each line', () => {\n  expect(total(lines)).toBe(10.02);\n});",
        "it('rounds once, at the end', () => {\n  expect(total(lines)).toBe(10.01);\n});",
    );
    t.api_error(
        "overloaded",
        "API Error: 529 Overloaded. This is a server-side issue, usually temporary. Try again in a moment.",
    );

    t.pause(3);
    t.user("Continue.");
    t.say(S3_LAST);
    t.ran("Bash", json!({ "command": "npm test" }), false, "42 passing");
    t.call("Bash", json!({ "command": "npm run lint" }));
    t
}

/// s-5, a short session whose last turn ended on an API error another
/// request can get past, with Claude idle: the error row has `Continue`
/// (CHAT-053, MOB-131).
fn overloaded_transcript() -> Lines {
    let mut t = Lines::starting(30);
    t.user("Tidy the README: start with how to run the shop on a Mac.");
    t.say("I'll read it first.");
    t.read("README.md");
    t.edit(
        "README.md",
        "# Shop",
        "# Shop\n\nRun it on your Mac with `npm install`, then `npm run dev`.",
    );
    t.say("The README now starts with how to run the shop on your Mac.");
    t.pause(5);
    t.user("Add a line about running the tests too.");
    t.api_error(
        "overloaded",
        "API Error: 529 Overloaded. This is a server-side issue, usually temporary. Try again in a moment.",
    );
    t
}

/// The hero options page's view: a lowercase UUID, as the board names a
/// view, so `GET /api/files/<id>` serves its page (MOB-194).
const HERO_VIEW: &str = "6f1c2a9e-3b4d-4e8f-9a7c-2d5e8b1f0c34";

/// s-2, Refresh the landing page (S13): how the page did this week as a
/// visual (stats, a stacked bar chart and a table), three hero images on a
/// page beside the session, and a form to pick one, not answered yet
/// (MOB-140…MOB-143).
fn landing_transcript() -> Lines {
    let mut t = Lines::starting(48);
    t.user("Refresh the landing page. Show me how it did this week first, then put some hero images up.");
    t.say("Here's how the landing page did this week.");
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let visits = [
        ("Search", [820, 910, 870, 960, 1010, 640, 590]),
        ("Direct", [410, 450, 430, 470, 520, 300, 280]),
        ("Social", [150, 210, 180, 260, 340, 380, 360]),
    ];
    let values: Vec<Value> = visits
        .iter()
        .flat_map(|(source, counts)| {
            days.iter()
                .zip(counts)
                .map(move |(day, n)| json!({ "day": day, "source": source, "visits": n }))
        })
        .collect();
    t.ran(
        "mcp__nodus__show_visual",
        json!({ "visual": {
            "title": "Landing page this week",
            "rows": [
                { "stats": [
                    { "label": "Visits", "value": "12,560", "note": "+8% on last week", "tone": "good" },
                    { "label": "Sign-ups", "value": "312", "note": "+3%", "tone": "good" },
                    { "label": "Bounce rate", "value": "41%", "note": "+2 points", "tone": "bad" }
                ]},
                { "chart": {
                    "title": "Visits by day",
                    "mark": "bar",
                    "data": { "values": values },
                    "encoding": {
                        "x": { "field": "day", "type": "ordinal", "axis": { "title": null } },
                        "y": { "field": "visits", "type": "quantitative", "title": "Visits" },
                        "color": { "field": "source", "type": "nominal" }
                    }
                }},
                { "title": "Top pages", "table": {
                    "columns": ["Page", "Visits", "Sign-ups"],
                    "rows": [["Home", 7120, 204], ["Pricing", 3180, 81], ["About", 1460, 19], ["Blog", 800, 8]]
                }}
            ]
        }}),
        false,
        "{\"shown\": true}",
    );
    t.say("The hero is the weak spot: people leave before they scroll. I've made three new ones.");
    t.ran(
        "mcp__nodus__show_page",
        json!({ "title": "Hero options", "html": HERO_PAGE }),
        false,
        &json!({ "view_id": HERO_VIEW, "title": "Hero options" }).to_string(),
    );
    t.ran(
        "mcp__nodus__ask",
        json!({
            "title": "Pick the hero image",
            "questions": [
                { "tag": "Q1", "title": "Which hero image?", "name": "hero", "choices": [
                    { "label": "Dusk", "detail": "Warm light over the shop’s street", "recommended": true },
                    { "label": "Harbour", "detail": "Boats at first light" },
                    { "label": "Workshop", "detail": "Hands at the bench" }
                ]},
                { "tag": "Q2", "title": "Where should it go?", "name": "pages", "multiple": true,
                  "choices": ["Home", "Pricing", "About"] },
                { "title": "Anything to change in the headline?", "name": "headline", "type": "text",
                  "placeholder": "Say what you’d change" }
            ]
        }),
        false,
        "{\"shown\": true, \"questions\": 3}",
    );
    t
}

/// The hero options page Claude wrote (`show_page`'s `html`): three images,
/// each picked with `nodus.submit`, which says when it went (CHAT-031).
const HERO_PAGE: &str = r#"<!doctype html>
<html><head><title>Hero options</title>
<style>
body { padding: 16px; }
.options { display: grid; gap: 12px; margin-top: 12px; }
.option { border: 1px solid var(--nodus-border); border-radius: 12px; overflow: hidden; }
.art { aspect-ratio: 16 / 7; }
.dusk { background: linear-gradient(160deg, #f6b26b, #e06666 55%, #6d3f73); }
.harbour { background: linear-gradient(170deg, #cfe2f3, #6fa8dc 50%, #1c4587); }
.workshop { background: linear-gradient(150deg, #d9c8a9, #a67c52 55%, #4e342e); }
.row { display: flex; align-items: center; gap: 10px; padding: 10px 12px; }
.row div { flex: 1; }
.row h2 { margin: 0; }
.row p, .lead, #sent { margin: 0; color: var(--nodus-text-2); }
#sent { margin-top: 12px; min-height: 19px; }
</style></head>
<body>
<h1>Hero options</h1>
<p class="lead">Three images for the landing page. Pick one and Claude carries on with it.</p>
<div class="options">
<section class="option"><div class="art dusk" role="img" aria-label="Dusk"></div><div class="row"><div><h2>Dusk</h2><p>Warm light over the shop’s street</p></div><button class="nodus-primary" data-hero="Dusk">Pick Dusk</button></div></section>
<section class="option"><div class="art harbour" role="img" aria-label="Harbour"></div><div class="row"><div><h2>Harbour</h2><p>Boats at first light</p></div><button data-hero="Harbour">Pick Harbour</button></div></section>
<section class="option"><div class="art workshop" role="img" aria-label="Workshop"></div><div class="row"><div><h2>Workshop</h2><p>Hands at the bench</p></div><button data-hero="Workshop">Pick Workshop</button></div></section>
</div>
<p id="sent" role="status"></p>
<script>
var buttons = document.querySelectorAll('button[data-hero]');
buttons.forEach(function (button) {
  button.addEventListener('click', function () {
    var hero = button.dataset.hero;
    buttons.forEach(function (b) { b.disabled = true; });
    nodus.submit({ hero: hero }).then(function () {
      document.getElementById('sent').textContent = 'Sent to Claude: ' + hero;
    }, function (err) {
      document.getElementById('sent').textContent = err.message;
      buttons.forEach(function (b) { b.disabled = false; });
    });
  });
});
</script>
</body></html>
"#;

/// The hero options page as a machine serves it (VIEW-022): the board's
/// theme and the page's bridge in its head.
fn hero_page() -> String {
    build_view_page(
        HERO_PAGE,
        &ViewBoot {
            view_id: HERO_VIEW.into(),
            title: "Hero options".into(),
            ..ViewBoot::default()
        },
    )
}

/// Claude Code 2.1.281 asking to run `python3 -c "print(6*7)"`, at 100 ×
/// 30, as its terminal got it: nodus-terminal's recording (MOB-145).
fn permission_prompt() -> Vec<u8> {
    let recording =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../nodus-terminal/tests/fixtures/claude/permission.ansi");
    fs::read(recording).unwrap()
}

/// One of each kind of chat entry (`nodus_domain::ChatEntry`), as the domain
/// writes them, for NodusKit's models to read (MOB-120).
fn every_entry() -> Vec<ChatEntry> {
    let at = DAY;
    let answers = Answers {
        to: "toolu_ask".into(),
        title: "Where the rounding goes".into(),
        answers: json!({ "Round where?": "Once, on the order total" }),
    };
    vec![
        ChatEntry::User {
            id: "u-1".into(),
            at,
            text: "Move the rounding into one place".into(),
            queued: false,
            mid_turn: false,
            answers: None,
        },
        ChatEntry::User {
            id: "u-2".into(),
            at,
            text: "Then add a test for it".into(),
            queued: true,
            mid_turn: false,
            answers: None,
        },
        ChatEntry::User {
            id: "u-3".into(),
            at,
            text: "Use cents everywhere".into(),
            queued: false,
            mid_turn: true,
            answers: None,
        },
        ChatEntry::User {
            id: "u-4".into(),
            at,
            text: answers.to_message(),
            queued: false,
            mid_turn: false,
            answers: Some(answers),
        },
        ChatEntry::Text {
            id: "a-1:0:0".into(),
            at,
            markdown: "Each line is **rounded before** the lines are added up.".into(),
        },
        ChatEntry::Tool {
            id: "toolu_1".into(),
            at,
            name: "Edit".into(),
            detail: "total.ts".into(),
            failed: false,
            done: true,
            changes: Some(LineChanges { added: 5, removed: 2 }),
        },
        ChatEntry::Tool {
            id: "toolu_2".into(),
            at,
            name: "Bash".into(),
            detail: "npm test".into(),
            failed: true,
            done: true,
            changes: None,
        },
        ChatEntry::Tool {
            id: "toolu_3".into(),
            at,
            name: "Bash".into(),
            detail: "npm run lint".into(),
            failed: false,
            done: false,
            changes: None,
        },
        ChatEntry::Visual {
            id: "toolu_4".into(),
            at,
            spec: json!({ "title": "Orders a day", "mark": "bar" }),
        },
        ChatEntry::Questions {
            id: "toolu_ask".into(),
            at,
            spec: json!({ "title": "Where the rounding goes", "questions": [{ "title": "Round where?", "choices": ["Once, on the order total", "On each line, as now"] }] }),
            answered: Some(json!({ "Round where?": "Once, on the order total" })),
        },
        ChatEntry::Page {
            id: "toolu_5".into(),
            at,
            title: "Three checkouts".into(),
            view_id: Some("v-1".into()),
            answered: None,
        },
        ChatEntry::Consult {
            id: "toolu_6".into(),
            at,
            consult: Consult {
                consultant: "ux".into(),
                rounds: vec![ConsultRound {
                    answer: Some("Keep the total on one line.".into()),
                    ..ConsultRound::asked("How should the total read?")
                }],
            },
        },
        ChatEntry::Notice {
            id: "n-1".into(),
            at,
            text: "Interrupted".into(),
        },
        ChatEntry::Error {
            id: "e-1".into(),
            at,
            text: "API Error: 529 Overloaded".into(),
            passing: true,
        },
        ChatEntry::Error {
            id: "e-2".into(),
            at,
            text: "API Error: Your usage limit was reached".into(),
            passing: false,
        },
    ]
}

/// Writes the fixtures that differ from what's there, removes the ones it
/// no longer writes, and says which.
struct Writer {
    dir: PathBuf,
    written: BTreeSet<String>,
    changed: Vec<String>,
}

impl Writer {
    fn json<T: serde::Serialize>(&mut self, path: &str, value: &T) {
        let text = nodus_domain::json::to_string_pretty(value).unwrap();
        self.file(path, &format!("{text}\n"));
    }

    fn file(&mut self, path: &str, text: &str) {
        self.written.insert(path.to_owned());
        let file = self.dir.join(path);
        let was = fs::read_to_string(&file).unwrap_or_default().replace("\r\n", "\n");
        if was != text {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, text).unwrap();
            self.changed.push(path.to_owned());
        }
    }

    /// A file byte for byte, carriage returns and all: a terminal's output.
    fn raw(&mut self, path: &str, bytes: &[u8]) {
        self.written.insert(path.to_owned());
        let file = self.dir.join(path);
        if fs::read(&file).ok().as_deref() != Some(bytes) {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, bytes).unwrap();
            self.changed.push(path.to_owned());
        }
    }

    /// Removes every file under the folder it didn't write.
    fn remove_the_rest(&mut self) {
        let mut found = Vec::new();
        files(&self.dir, &self.dir, &mut found);
        for path in found {
            if !self.written.contains(&path) {
                fs::remove_file(self.dir.join(&path)).unwrap();
                self.changed.push(format!("{path} (removed)"));
            }
        }
    }
}

/// Every file under `dir`, as paths from `root` with `/` between folders.
fn files(root: &Path, dir: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(root, &path, found);
        } else {
            let relative = path.strip_prefix(root).unwrap();
            let parts: Vec<_> = relative.iter().map(|part| part.to_string_lossy()).collect();
            found.push(parts.join("/"));
        }
    }
}

#[test]
fn the_ios_fixtures_are_the_domains_own_values() {
    let mut writer = Writer {
        dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/ios/Fixtures"),
        written: BTreeSet::new(),
        changed: Vec::new(),
    };
    studio().write(&mut writer, "");
    none().write(&mut writer, "states/none/");
    many().write(&mut writer, "states/many/");
    server().write(&mut writer, "states/box/");
    writer.json(
        "answers/voice/transcribe.json",
        &TranscribeResult::Text {
            text: "Round the total once, at the end".into(),
        },
    );
    // `states/nokey`: a Mac with no xAI key, in VOICE-011's words.
    writer.json(
        "states/nokey/answers/voice/transcribe.json",
        &TranscribeResult::Failed {
            error: "Add an xAI API key in Settings to speak prompts.".into(),
            key_problem: Some(true),
        },
    );
    let lines: String = transcript().iter().map(|line| format!("{line}\n")).collect();
    writer.file("chats/s-1.jsonl", &lines);
    writer.file("chats/s-3.jsonl", &long_transcript().text());
    writer.file("chats/s-5.jsonl", &overloaded_transcript().text());
    writer.file("chats/s-2.jsonl", &landing_transcript().text());
    writer.file(&format!("files/{HERO_VIEW}.html"), &hero_page());
    // `states/dialog`: s-1's Claude asks to run a command (S14), in Claude
    // Code's own output, as nodus-terminal's tests read it.
    writer.raw("states/dialog/screens/s-1.ansi", &permission_prompt());
    writer.json("chat-entries.json", &every_entry());
    // S16: Shop's rails as the Rails tab reads them, for NodusKit's models.
    let shop = studio().boards.remove(0);
    let glance = nodus_mobile::rails_at_a_glance(&json!(shop).to_string(), DAY).expect("Shop's rails");
    writer.json(
        "rails-glance.json",
        &serde_json::from_str::<Value>(&glance).expect("the glance is JSON"),
    );
    // S17: Shop's board as the phone draws it, its view's page and its
    // picture; and `states/moved`, where another device has moved s-1 and
    // the machine says the board changed.
    let scene = nodus_mobile::board_scene(&json!(shop).to_string(), DAY).expect("Shop's board");
    writer.json(
        "board-scene.json",
        &serde_json::from_str::<Value>(&scene).expect("the scene is JSON"),
    );
    writer.file(&format!("files/{BASKETS_VIEW}.html"), &baskets_page());
    writer.raw(&format!("files/{PICTURE}"), &picture());
    writer.json("states/moved/answers/board/load/p-shop.json", &moved(shop));
    writer.json(
        "states/moved/events.json",
        &[Event::BoardChanged {
            project_id: "p-shop".into(),
        }],
    );
    writer.remove_the_rest();
    assert!(
        writer.changed.is_empty(),
        "The iOS fixtures were out of date, so they've been written again; commit them: {}",
        writer.changed.join(", ")
    );
}

/// What each state shows agrees with itself: its counts, its waiting rows
/// and its boards come from the same cards.
#[test]
fn each_state_agrees_with_itself() {
    for (name, machine) in [
        ("studio", studio()),
        ("none", none()),
        ("many", many()),
        ("box", server()),
    ] {
        let needs = machine.needs();
        let waiting = needs.iter().filter(|need| need.kind == NeedKind::Waiting).count() as u32;
        let stats = machine.stats();
        let counted: u32 = machine
            .projects
            .iter()
            .map(|project| stats[&project.id]["waiting"].as_u64().unwrap() as u32)
            .sum();
        let on_rails = machine
            .boards
            .iter()
            .flat_map(|board| &board.cards)
            .filter(|card| card.status == SessionStatus::Waiting && card.live && card.node.rail().is_some())
            .count() as u32;
        assert_eq!(counted, waiting + on_rails, "{name}: waiting counts");
        for need in &needs {
            assert!(
                machine.projects.iter().any(|project| project.id == need.project_id
                    && project.name == need.project_name
                    && project.archived != Some(true)),
                "{name}: {need:?} is for a project it doesn't list"
            );
        }
        assert!(
            needs.windows(2).all(|pair| pair[0].since <= pair[1].since),
            "{name}: order"
        );
        // A ticket that needs you is one of What needs you's (S16), with
        // its last session.
        for board in &machine.boards {
            for ticket in board.tickets.iter().filter(|t| t.status == TicketStatus::NeedsYou) {
                assert!(
                    needs.iter().any(|need| need.kind == NeedKind::Ticket
                        && need.ticket_id.as_deref() == Some(ticket.id.as_str())
                        && need.session_id.as_deref() == ticket.latest_session()
                        && need.title == format!("{} {}", ticket.label(), ticket.title)),
                    "{name}: {} needs you but isn't listed",
                    ticket.label()
                );
            }
        }
    }
    assert!(none().needs().is_empty());
    assert!(many().needs().len() >= 12, "more than a phone's screen holds");
}
