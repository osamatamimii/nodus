//! Rails and tickets on the board (spec 23): making and changing rails,
//! putting tickets on them, and keeping their sessions off the board.

#![allow(clippy::needless_pass_by_value)]

mod common;

use common::*;
use nodus_board::geometry::{Point, dock_rect, intersects};
use nodus_board::rails::{NewTicket, RailPatch, TicketPatch};
use nodus_domain::{
    BoardRail, BoardTicket, InkColor, LinkEnd, PauseWhy, Rect, SessionStatus, TicketReport, TicketSourceKind,
    TicketStatus, Transfer,
};
use serde_json::{Map, json};

fn err<T: std::fmt::Debug>(result: Result<T, nodus_board::BoardError>) -> String {
    result.unwrap_err().to_string()
}

fn rail(f: &Fixture) -> BoardRail {
    f.board
        .create_rail("p", Some(Point { x: 3000.0, y: 0.0 }), None)
        .unwrap()
}

fn add(f: &Fixture, rail_id: &str, brief: &str) -> BoardTicket {
    f.board.add_ticket("p", rail_id, &NewTicket::from_you(brief)).unwrap()
}

fn needing(f: &Fixture, rail_id: &str, brief: &str, needs: &[&str]) -> BoardTicket {
    let new = NewTicket {
        needs: needs.iter().map(|n| (*n).to_owned()).collect(),
        ..NewTicket::from_you(brief)
    };
    f.board.add_ticket("p", rail_id, &new).unwrap()
}

fn link(id: &str, from: &str, to: &str) -> nodus_domain::BoardLink {
    nodus_domain::BoardLink {
        id: id.into(),
        from: LinkEnd::on(from),
        to: LinkEnd::on(to),
        color: InkColor::Graphite,
        label: String::new(),
        by: None,
        transfer: None,
        created_at: 0.0,
        style: Default::default(),
        extra: Map::new(),
    }
}

#[tokio::test]
async fn rail_012_a_new_rail_goes_to_a_free_spot_with_the_next_name() {
    let f = Fixture::new();
    f.put(node(A, json!({ "x": 3000, "y": 0, "createdByApp": true })));
    let card = Rect {
        x: 3000.0,
        y: 0.0,
        w: 288.0,
        h: 216.0,
    };
    // RAIL-002
    let first = rail(&f);
    assert_eq!(
        (first.name.as_str(), first.w, first.h, first.pace),
        ("Rail", 424.0, 470.0, 2)
    );
    assert!(!intersects(first.rect(), card, 0.0), "clear of the card: {first:?}");
    let second = rail(&f);
    assert_eq!(second.name, "Rail 2");
    assert!(!intersects(second.rect(), first.rect(), 0.0), "clear of the first rail");
    // From the New menu: its middle at the view's, clear of the dock.
    let dock = f.store.read(|s| dock_rect(s.board("p").unwrap().archive));
    let middle = Point {
        x: dock.x + dock.w / 2.0,
        y: dock.y + dock.h / 2.0,
    };
    let third = f.board.create_rail("p", None, Some(middle)).unwrap();
    assert_eq!(third.name, "Rail 3");
    assert!(!intersects(third.rect(), dock, 0.0));
    // Renamed, a name comes free again.
    f.board
        .change_rail(
            "p",
            &first.id,
            &RailPatch {
                name: Some("Code".into()),
                ..RailPatch::default()
            },
        )
        .unwrap();
    assert_eq!(f.board.create_rail("p", None, None).unwrap().name, "Rail");
    assert!(
        f.events
            .events()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    );
}

#[tokio::test]
async fn rail_006_changes_a_rail_within_its_bounds() {
    let f = Fixture::new();
    let r = rail(&f);
    let changed = f
        .board
        .change_rail(
            "p",
            &r.id,
            &serde_json::from_value(json!({
                "name": "   ", "x": 10.4, "y": 20.6, "w": 50, "h": 99999, "pace": 3,
                "processor": "session", "job": "  Review the pull request.  ", "paused": true
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(changed.name, "Rail");
    assert_eq!(
        (changed.x, changed.y, changed.w, changed.h),
        (10.0, 21.0, 200.0, 4000.0)
    );
    assert_eq!(changed.pace, 3);
    assert_eq!(changed.processor, nodus_domain::RailProcessor::Session);
    assert_eq!(changed.job.as_deref(), Some("Review the pull request."));
    assert_eq!(changed.paused.as_ref().map(|p| p.why), Some(PauseWhy::You));
    for pace in [0.0, 9.0, 2.5] {
        let patch = RailPatch {
            pace: Some(pace),
            ..RailPatch::default()
        };
        assert_eq!(
            err(f.board.change_rail("p", &r.id, &patch)),
            "The pace is a whole number from 1 to 8"
        );
    }
    let go_on = RailPatch {
        paused: Some(false),
        job: Some(String::new()),
        ..RailPatch::default()
    };
    let changed = f.board.change_rail("p", &r.id, &go_on).unwrap();
    assert!(changed.paused.is_none() && changed.job.is_none());
    assert_eq!(
        err(f.board.change_rail("p", "gone", &RailPatch::default())),
        "That rail is gone"
    );
}

#[tokio::test]
async fn ticket_002_tickets_are_numbered_and_a_number_never_comes_back() {
    let f = Fixture::new();
    let r = rail(&f);
    let one = add(&f, &r.id, "Add the CSV export\n\nOn the orders page.");
    // TICKET-013, TICKET-017
    assert_eq!(
        (one.number, one.title.as_str(), one.brief.as_str()),
        (1, "Add the CSV export", "Add the CSV export\n\nOn the orders page.")
    );
    assert_eq!(
        (one.status, one.since, one.source.kind),
        (TicketStatus::Waiting, NOW, TicketSourceKind::You)
    );
    let two = add(&f, &r.id, "Second");
    f.board.remove_ticket("p", &two.id).unwrap();
    assert_eq!(add(&f, &r.id, "Third").number, 3);
    assert_eq!(f.board_json()["lastTicket"], json!(3));
    // TICKET-023
    let blank = NewTicket {
        title: Some("A title".into()),
        ..NewTicket::from_you("  ")
    };
    assert_eq!(
        err(f.board.add_ticket("p", &r.id, &blank)),
        "Give it a title and a brief"
    );
    assert_eq!(
        err(f.board.add_ticket("p", "gone", &NewTicket::from_you("x"))),
        "That rail is gone"
    );
    assert_eq!(err(f.board.remove_ticket("p", &two.id)), "That ticket is gone");
}

#[tokio::test]
async fn rail_132_tickets_added_together_may_need_each_other() {
    let f = Fixture::new();
    let r = rail(&f);
    let first = NewTicket {
        id: Some("k1".into()),
        title: Some("Orders API".into()),
        done_when: vec![" the API test passes ".into(), String::new()],
        links: vec!["RAIL-132".into(), "RAIL-132".into()],
        ..NewTicket::from_you("Add the orders API.")
    };
    let second = NewTicket {
        needs: vec!["k1".into()],
        ..NewTicket::from_you("Add the export on top.")
    };
    let added = f.board.add_tickets("p", &r.id, &[first, second]).unwrap();
    assert_eq!(added[0].done_when, ["the API test passes"]);
    assert_eq!(added[0].links, ["RAIL-132"]);
    assert_eq!((added[1].needs.clone(), added[1].number), (vec!["k1".to_owned()], 2));
    // A need that isn't there adds nothing at all.
    let bad = [
        NewTicket::from_you("Fine"),
        NewTicket {
            needs: vec!["nope".into()],
            ..NewTicket::from_you("Not fine")
        },
    ];
    assert_eq!(
        err(f.board.add_tickets("p", &r.id, &bad)),
        "There’s no ticket nope on this board"
    );
    assert_eq!(f.board.rails_and_tickets("p").1.len(), 2);
}

#[tokio::test]
async fn ticket_024_a_need_that_makes_a_loop_is_refused() {
    let f = Fixture::new();
    let r = rail(&f);
    let a = add(&f, &r.id, "A");
    let b = needing(&f, &r.id, "B", &[&a.id]);
    let c = needing(&f, &r.id, "C", &[&b.id]);
    let loop_back = TicketPatch {
        needs: Some(vec![c.id.clone()]),
        ..TicketPatch::default()
    };
    assert_eq!(
        err(f.board.change_ticket("p", &a.id, &loop_back)),
        "That would make a loop: T-3 already waits for T-1"
    );
    let itself = TicketPatch {
        needs: Some(vec![a.id.clone()]),
        ..TicketPatch::default()
    };
    assert_eq!(
        err(f.board.change_ticket("p", &a.id, &itself)),
        "A ticket can’t need itself"
    );
    // Other changes go through, trimmed, and a need the brain set goes with it.
    f.store.update(|s| {
        let t = s.board_mut("p").tickets.get_mut(&c.id).unwrap();
        t.brain_needs.insert(b.id.clone(), "same file".into());
    });
    let changed = f
        .board
        .change_ticket(
            "p",
            &c.id,
            &serde_json::from_value(json!({ "title": " Export ", "needs": [a.id], "doneWhen": ["a", " b "] })).unwrap(),
        )
        .unwrap();
    assert_eq!(changed.title, "Export");
    assert_eq!(changed.needs, std::slice::from_ref(&a.id));
    assert!(changed.brain_needs.is_empty());
    assert_eq!(changed.done_when, ["a", "b"]);
    let blank = TicketPatch {
        brief: Some(" ".into()),
        ..TicketPatch::default()
    };
    assert_eq!(
        err(f.board.change_ticket("p", &c.id, &blank)),
        "Give it a title and a brief"
    );
}

#[tokio::test]
async fn ticket_014_sticky_notes_become_tickets_in_the_order_of_their_tops() {
    let f = Fixture::new();
    let r = rail(&f);
    f.store.update(|s| {
        let board = s.board_mut("p");
        for (id, text, x, y) in [
            ("low", "Second\nmore words", 0, 500),
            ("high", "\n  First line  \nthe rest", 300, 100),
            ("empty", "   ", 0, 0),
        ] {
            let note = serde_json::from_value(
                json!({ "id": id, "text": text, "color": "yellow", "x": x, "y": y, "createdAt": 1 }),
            )
            .unwrap();
            board.notes.insert(id.into(), note);
        }
        board.links.insert("l".into(), link("l", "high", "low"));
    });
    let ids = ["low".to_owned(), "high".to_owned(), "empty".to_owned()];
    let made = f.board.notes_to_tickets("p", &r.id, &ids).unwrap();
    let titles: Vec<&str> = made.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["First line", "Second"]);
    assert_eq!(made[0].brief, "First line  \nthe rest");
    assert_eq!(made[0].source.kind, TicketSourceKind::Note);
    let left: Vec<String> = f.store.read(|s| {
        let board = s.board("p").unwrap();
        board.notes.keys().cloned().collect()
    });
    assert_eq!(left, ["empty"], "a note with no words stays");
    assert!(
        f.store.read(|s| s.board("p").unwrap().links.is_empty()),
        "their links went"
    );
}

#[tokio::test]
async fn ticket_025_a_deleted_ticket_archives_its_sessions_and_frees_what_needed_it() {
    let f = Fixture::new();
    let r = rail(&f);
    let a = add(&f, &r.id, "A");
    let b = needing(&f, &r.id, "B", &[&a.id]);
    f.put(node(
        B,
        json!({ "x": 0, "y": 0, "rail": r.id, "ticket": a.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let board = s.board_mut("p");
        let t = board.tickets.get_mut(&a.id).unwrap();
        t.sessions = vec![B.into()];
        t.status = TicketStatus::Working;
        board
            .tickets
            .get_mut(&b.id)
            .unwrap()
            .brain_needs
            .insert(a.id.clone(), "x".into());
    });
    f.sessions.set_live(B, SessionStatus::Working);
    f.board.remove_ticket("p", &a.id).unwrap();
    assert!(f.board.ticket("p", &a.id).is_none());
    // RAIL-142: stopped, archived, an ordinary card there.
    let node = f.node(B).unwrap();
    assert!(node.archived && node.rail().is_none() && node.ticket().is_none());
    assert!(f.sessions.log().contains(&format!("stop:{B}")));
    let b = f.board.ticket("p", &b.id).unwrap();
    assert!(b.needs.is_empty() && b.brain_needs.is_empty());
}

#[tokio::test]
async fn rail_032_a_deleted_rail_takes_its_tickets_sessions_and_links() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let t = add(&f, &code.id, "A");
    let elsewhere = add(&f, &review.id, "B");
    f.put(node(C, json!({ "rail": code.id, "createdByApp": true })));
    f.store.update(|s| {
        let board = s.board_mut("p");
        board.rails.get_mut(&code.id).unwrap().brain_id = Some(C.into());
        board.tickets.get_mut(&t.id).unwrap().sessions = vec![D.into()];
    });
    f.put(node(
        D,
        json!({ "rail": code.id, "ticket": t.id, "createdByApp": true }),
    ));
    f.board.save_links("p", &[link("l1", &code.id, &review.id)]);
    assert_eq!(
        f.store
            .read(|s| s.board("p").unwrap().links.get("l1").unwrap().transfer),
        Some(Transfer::Move)
    );
    f.board.remove_rail("p", &code.id).unwrap();
    assert!(f.board.rail("p", &code.id).is_none());
    assert!(f.board.ticket("p", &t.id).is_none());
    assert!(f.board.ticket("p", &elsewhere.id).is_some());
    for id in [C, D] {
        let n = f.node(id).unwrap();
        assert!(n.archived && n.rail().is_none(), "{id}: {n:?}");
    }
    assert!(f.store.read(|s| s.board("p").unwrap().links.is_empty()));
    assert_eq!(err(f.board.remove_rail("p", &code.id)), "That rail is gone");
}

#[tokio::test]
async fn rail_033_clear_finished_takes_the_done_tickets_and_the_places() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let done = add(&f, &code.id, "Done here");
    let moved = add(&f, &code.id, "Moved on");
    let waiting = add(&f, &code.id, "Still waiting");
    f.store.update(|s| {
        let board = s.board_mut("p");
        let d = board.tickets.get_mut(&done.id).unwrap();
        d.status = TicketStatus::Done;
        d.passed = vec![code.id.clone()];
        let m = board.tickets.get_mut(&moved.id).unwrap();
        m.rail = review.id.clone();
        m.passed = vec![code.id.clone()];
    });
    f.board.clear_rail("p", &code.id).unwrap();
    assert!(f.board.ticket("p", &done.id).is_none());
    assert!(f.board.ticket("p", &moved.id).is_some(), "it stays where it is");
    assert!(f.board.ticket("p", &waiting.id).is_some());
    let code = f.board.rail("p", &code.id).unwrap();
    assert_eq!(code.cleared, std::slice::from_ref(&moved.id));
    let tickets = f.board.rails_and_tickets("p").1;
    let layout = nodus_board::rails::stations::layout(&code, &nodus_board::rails::Tickets::new(&tickets));
    assert_eq!(layout.slots.len(), 1, "only the waiting one is drawn");
}

#[tokio::test]
async fn rail_101_a_link_from_a_rail_to_a_rail_moves_or_copies() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let docs = rail(&f);
    let transfer = |id: &str| {
        f.store
            .read(|s| s.board("p").unwrap().links.get(id).and_then(|l| l.transfer))
    };
    f.board.save_links("p", &[link("l1", &code.id, &review.id)]);
    assert_eq!(transfer("l1"), Some(Transfer::Move));
    // RAIL-102: switched, then saved again as the window has it, it stays.
    f.board.set_transfer("p", "l1", Transfer::Copy).unwrap();
    f.board.save_links("p", &[link("l1", &code.id, &review.id)]);
    assert_eq!(transfer("l1"), Some(Transfer::Copy));
    f.board.set_transfer("p", "l1", Transfer::Move).unwrap();
    // RAIL-149: a second rail after Code moves too, and the first is left
    // as it was; either switches, whatever the other is.
    f.board.save_links("p", &[link("l2", &code.id, &docs.id)]);
    assert_eq!(
        (transfer("l1"), transfer("l2")),
        (Some(Transfer::Move), Some(Transfer::Move))
    );
    f.board.set_transfer("p", "l2", Transfer::Copy).unwrap();
    assert_eq!(
        (transfer("l1"), transfer("l2")),
        (Some(Transfer::Move), Some(Transfer::Copy))
    );
    f.board.set_transfer("p", "l1", Transfer::Copy).unwrap();
    f.board.set_transfer("p", "l2", Transfer::Move).unwrap();
    assert_eq!(
        (transfer("l1"), transfer("l2")),
        (Some(Transfer::Copy), Some(Transfer::Move))
    );
    f.board.set_transfer("p", "l1", Transfer::Move).unwrap();
    assert_eq!(
        (transfer("l1"), transfer("l2")),
        (Some(Transfer::Move), Some(Transfer::Move))
    );
    f.board.set_transfer("p", "l1", Transfer::Copy).unwrap();
    f.board.remove_links("p", &["l2".into()]);
    assert_eq!(transfer("l1"), Some(Transfer::Copy), "the rest stay as they are");
    assert_eq!(
        err(f.board.set_transfer("p", "gone", Transfer::Move)),
        "That link is gone"
    );
    f.put(node(A, json!({ "createdByApp": true })));
    f.board.save_links("p", &[link("l3", &code.id, A)]);
    assert_eq!(transfer("l3"), None);
    assert!(f.board.set_transfer("p", "l3", Transfer::Copy).is_err());
}

#[tokio::test]
async fn rail_101_the_window_hears_when_settling_changes_a_transfer() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let docs = rail(&f);
    let changed = |f: &Fixture| {
        f.events
            .take()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    };
    changed(&f);
    // A new arrow between rails is sent with no transfer and settles to `move`.
    f.board.save_links("p", &[link("l1", &code.id, &review.id)]);
    assert!(changed(&f), "the window gets the settled `move`");
    // Saved again as the window now has it, nothing settles differently.
    let mut l1 = link("l1", &code.id, &review.id);
    l1.transfer = Some(Transfer::Move);
    f.board.save_links("p", &[l1]);
    assert!(!changed(&f));
    // A second arrow after Code settles to `move` too.
    f.board.save_links("p", &[link("l2", &code.id, &docs.id)]);
    assert!(changed(&f));
    // Taking one away leaves the other as it is: nothing to hear.
    f.board.remove_links("p", &["l2".into()]);
    assert!(!changed(&f));
    // A link that isn't between rails has none to settle.
    f.put(node(A, json!({ "createdByApp": true })));
    changed(&f);
    f.board.save_links("p", &[link("l3", &code.id, A)]);
    assert!(!changed(&f));
}

/// RAIL-148: a Router rail with arrows to Fixer and Building, with these
/// transfers, a Claude card and a sticky note.
fn router_board(f: &Fixture, to_fixer: Transfer, to_building: Transfer) -> (BoardRail, BoardRail, BoardRail) {
    let router = rail(f);
    let fixer = rail(f);
    let building = rail(f);
    f.put(node(A, json!({ "createdByApp": true })));
    f.store.update(|s| {
        let note = serde_json::from_value(
            json!({ "id": "log", "text": "Routed", "color": "yellow", "x": 0, "y": 900, "createdAt": 1 }),
        )
        .unwrap();
        s.board_mut("p").notes.insert("log".into(), note);
    });
    f.board.save_links(
        "p",
        &[
            link("to-fixer", &router.id, &fixer.id),
            link("to-building", &router.id, &building.id),
            link("to-card", &router.id, A),
            link("to-note", &router.id, "log"),
        ],
    );
    assert_eq!(transfers(f), (Some(Transfer::Move), Some(Transfer::Move)));
    f.board.set_transfer("p", "to-fixer", to_fixer).unwrap();
    f.board.set_transfer("p", "to-building", to_building).unwrap();
    (router, fixer, building)
}

/// The Router board's arrows to Fixer and Building, as they're kept.
fn transfers(f: &Fixture) -> (Option<Transfer>, Option<Transfer>) {
    f.store.read(|s| {
        let links = &s.board("p").unwrap().links;
        let transfer = |id: &str| links.get(id).and_then(|l| l.transfer);
        (transfer("to-fixer"), transfer("to-building"))
    })
}

/// A ticket on a rail, done there as its session reported, with `send_to`.
fn finished(f: &Fixture, rail_id: &str, send_to: Option<Vec<String>>) -> BoardTicket {
    let t = add(f, rail_id, "Fix the footer");
    let report = TicketReport {
        at: NOW,
        done: true,
        summary: "Fixed it.".into(),
        checks: Vec::new(),
        prs: Vec::new(),
        send_to,
    };
    assert!(f.board.set_ticket_report("p", &t.id, report));
    f.board.ticket_finished("p", &t.id).unwrap()
}

/// The tickets on a rail, as (number, copied from).
fn on_rail(f: &Fixture, rail_id: &str) -> Vec<(u32, Option<String>)> {
    let (_, tickets) = f.board.rails_and_tickets("p");
    tickets
        .into_iter()
        .filter(|t| t.rail == rail_id)
        .map(|t| (t.number, t.copied_from))
        .collect()
}

fn note_text(f: &Fixture) -> String {
    f.store
        .read(|s| s.board("p").unwrap().notes.get("log").unwrap().text.clone())
}

#[tokio::test]
async fn rail_148_send_to_one_of_two_copy_arrows_copies_only_there() {
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Copy, Transfer::Copy);
    let t = finished(&f, &router.id, Some(vec![building.id.clone()]));
    let messages = f.board.send_along("p", &t.id);
    assert_eq!(on_rail(&f, &building.id), [(2, Some(t.id.clone()))]);
    assert!(on_rail(&f, &fixer.id).is_empty(), "Fixer gets nothing");
    // RAIL-104: the original stays done on Router.
    let original = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (original.rail.as_str(), original.status),
        (router.id.as_str(), TicketStatus::Done)
    );
    // RAIL-105, RAIL-106: the card and the note hear of it as ever.
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].session_id, A);
    assert_eq!(note_text(&f), "Routed\n• Fix the footer");
}

#[tokio::test]
async fn rail_148_send_to_none_keeps_it_done_but_cards_and_notes_still_hear() {
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Move, Transfer::Move);
    let t = finished(&f, &router.id, Some(Vec::new()));
    let messages = f.board.send_along("p", &t.id);
    assert!(on_rail(&f, &fixer.id).is_empty() && on_rail(&f, &building.id).is_empty());
    assert_eq!(on_rail(&f, &router.id), [(1, None)]);
    let kept = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(kept.status, TicketStatus::Done);
    assert_eq!(messages.iter().map(|m| m.session_id.as_str()).collect::<Vec<_>>(), [A]);
    assert_eq!(note_text(&f), "Routed\n• Fix the footer");
    // A rail whose only arrow moves keeps it too: Fixer's "not a real bug".
    f.board.save_links("p", &[link("fixed", &fixer.id, &building.id)]);
    let not_a_bug = finished(&f, &fixer.id, Some(Vec::new()));
    f.board.send_along("p", &not_a_bug.id);
    let kept = f.board.ticket("p", &not_a_bug.id).unwrap();
    assert_eq!(
        (kept.rail.as_str(), kept.status),
        (fixer.id.as_str(), TicketStatus::Done)
    );
    assert!(on_rail(&f, &building.id).is_empty());
    // Picked, it moves on as the arrow says.
    let a_bug = finished(&f, &fixer.id, Some(vec![building.id.clone()]));
    f.board.send_along("p", &a_bug.id);
    let moved = f.board.ticket("p", &a_bug.id).unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status),
        (building.id.as_str(), TicketStatus::Waiting)
    );
}

#[tokio::test]
async fn rail_148_without_send_to_every_arrow_acts() {
    // RAIL-149: two that move act as two that copy.
    for both in [Transfer::Copy, Transfer::Move] {
        let f = Fixture::new();
        let (router, fixer, building) = router_board(&f, both, both);
        let t = finished(&f, &router.id, None);
        let messages = f.board.send_along("p", &t.id);
        // Copies to both, in the order of the arrows, with the next numbers.
        assert_eq!(on_rail(&f, &fixer.id), [(2, Some(t.id.clone()))], "{both:?}");
        assert_eq!(on_rail(&f, &building.id), [(3, Some(t.id.clone()))], "{both:?}");
        // RAIL-104: the original stays done on Router.
        let original = f.board.ticket("p", &t.id).unwrap();
        assert_eq!(
            (original.rail.as_str(), original.status),
            (router.id.as_str(), TicketStatus::Done),
            "{both:?}"
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(note_text(&f), "Routed\n• Fix the footer");
    }
}

#[tokio::test]
async fn rail_149_send_to_one_of_two_move_arrows_moves_it_there() {
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Move, Transfer::Move);
    let t = finished(&f, &router.id, Some(vec![building.id.clone()]));
    let messages = f.board.send_along("p", &t.id);
    let moved = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status),
        (building.id.as_str(), TicketStatus::Waiting)
    );
    assert_eq!(moved.passed, std::slice::from_ref(&router.id));
    assert_eq!(on_rail(&f, &building.id), [(1, None)], "the ticket itself, no copy");
    assert!(on_rail(&f, &router.id).is_empty(), "Router no longer holds it");
    assert!(on_rail(&f, &fixer.id).is_empty(), "Fixer gets nothing");
    // RAIL-105, RAIL-106: the card and the note hear of it as ever.
    assert_eq!(messages.iter().map(|m| m.session_id.as_str()).collect::<Vec<_>>(), [A]);
    assert_eq!(note_text(&f), "Routed\n• Fix the footer");
}

/// RAIL-148: a Router rail triages raw requests. A ticket's session there
/// is told the rail's job and where it can send the ticket, and its
/// verdict's send_to moves the ticket on: a fix to Fixer, a feature to
/// Building.
#[tokio::test]
async fn rail_148_a_router_session_sends_a_fix_to_fixer_and_a_feature_to_building() {
    let f = Fixture::new();
    let job = "Each ticket here is a raw request. Decide whether it’s a fix or a new feature, then call finish_ticket with send_to [\"Fixer\"] for a fix or [\"Building\"] for a feature.";
    let named = |name: &str, job: Option<&str>| {
        let made = rail(&f);
        let patch = RailPatch {
            name: Some(name.into()),
            job: job.map(Into::into),
            ..RailPatch::default()
        };
        f.board.change_rail("p", &made.id, &patch).unwrap()
    };
    let router = named("Router", Some(job));
    let fixer = named("Fixer", None);
    let building = named("Building", None);
    f.board.save_links(
        "p",
        &[
            link("to-fixer", &router.id, &fixer.id),
            link("to-building", &router.id, &building.id),
        ],
    );
    let launcher = FakeLauncher::new(&f.store, None);
    for (session, request, verdict, to) in [
        (B, "The footer overlaps the dock", "Fixer", &fixer),
        (C, "Add a dark mode to the footer", "building", &building),
    ] {
        let t = add(&f, &router.id, request);
        let claimed = f.board.claim_ticket("p", &t.id).unwrap();
        assert_eq!(claimed.working_since(), NOW, "RAIL-200: it counts from its claim");
        f.board
            .start_ticket("p", &t.id, session, None, &launcher)
            .await
            .unwrap();
        let prompt = launcher
            .starts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .initial_prompt
            .clone()
            .unwrap();
        assert!(prompt.contains(&format!("\n\nOn this rail: {job}\n\n")), "{prompt}");
        assert!(
            prompt.ends_with(
                "\n\nThis rail sends finished tickets on to Fixer and Building. Pick where this one goes with finish_ticket’s send_to: the names of the rails it should go to, or [] to keep it done here. Leave it out and it goes to all of them."
            ),
            "{prompt}"
        );
        let report = json!({ "done": true, "summary": format!("Routed to {verdict}."), "send_to": [verdict] });
        f.board.finish_ticket_from(session, &report).unwrap();
        f.board.ticket_finished("p", &t.id).unwrap();
        f.board.send_along("p", &t.id);
        // RAIL-103, RAIL-149: it moved along the one arrow it picked.
        let moved = f.board.ticket("p", &t.id).unwrap();
        assert_eq!(
            (moved.rail.as_str(), moved.status),
            (to.id.as_str(), TicketStatus::Waiting),
            "{request}"
        );
        assert_eq!(moved.passed, std::slice::from_ref(&router.id));
    }
    assert!(on_rail(&f, &router.id).is_empty(), "Router holds neither");
    assert_eq!(on_rail(&f, &fixer.id), [(1, None)]);
    assert_eq!(on_rail(&f, &building.id), [(2, None)]);
}

#[tokio::test]
async fn rail_149_one_move_and_one_copy_both_acting_copy_then_move() {
    // The arrow that moves is the older one, so it would act first.
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Move, Transfer::Copy);
    let t = finished(&f, &router.id, None);
    f.board.send_along("p", &t.id);
    let moved = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status),
        (fixer.id.as_str(), TicketStatus::Waiting)
    );
    assert!(on_rail(&f, &router.id).is_empty());
    // RAIL-104: the copy is of the original done on Router.
    assert_eq!(on_rail(&f, &building.id), [(2, Some(t.id.clone()))]);
    let (_, tickets) = f.board.rails_and_tickets("p");
    let copy = tickets.iter().find(|c| c.number == 2).unwrap();
    assert_eq!(
        (copy.source.kind, copy.source.id.as_deref()),
        (TicketSourceKind::Rail, Some(router.id.as_str()))
    );
    assert_eq!(copy.results.summary.as_deref(), Some("Fixed it."));
    assert_eq!(copy.status, TicketStatus::Waiting);
    // Routed to the one that copies alone, it copies there and stays done.
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Move, Transfer::Copy);
    let t = finished(&f, &router.id, Some(vec![building.id.clone()]));
    f.board.send_along("p", &t.id);
    assert_eq!(on_rail(&f, &building.id), [(2, Some(t.id.clone()))]);
    assert!(on_rail(&f, &fixer.id).is_empty());
    assert_eq!(f.board.ticket("p", &t.id).unwrap().status, TicketStatus::Done);
}

#[tokio::test]
async fn rail_149_a_board_saved_with_two_copy_arrows_keeps_them() {
    let f = Fixture::new();
    let router = rail(&f);
    let fixer = rail(&f);
    let building = rail(&f);
    // As an earlier version settled them: both `copy`.
    f.store.update(|s| {
        let board = s.board_mut("p");
        for (id, to) in [("to-fixer", &fixer.id), ("to-building", &building.id)] {
            let mut l = link(id, &router.id, to);
            l.transfer = Some(Transfer::Copy);
            l.created_at = 1.0;
            board.links.insert(id.into(), l);
        }
    });
    f.store.flush();
    let copies = (Some(Transfer::Copy), Some(Transfer::Copy));
    let read = nodus_store::Store::open(f._data.path()).unwrap();
    let saved = read.read(|s| {
        let links = &s.board("p").unwrap().links;
        let transfer = |id: &str| links.get(id).and_then(|l| l.transfer);
        (transfer("to-fixer"), transfer("to-building"))
    });
    assert_eq!(saved, copies);
    drop(read);
    // Loaded by the window and saved back as it has them, or with no
    // transfer, or with another arrow added, they stay.
    let loaded = f.board.load("p").unwrap().links;
    f.board.save_links("p", &loaded);
    assert_eq!(transfers(&f), copies);
    f.board.save_links("p", &[link("to-fixer", &router.id, &fixer.id)]);
    assert_eq!(transfers(&f), copies);
    f.board.save_links("p", &[link("fixed", &fixer.id, &building.id)]);
    assert_eq!(transfers(&f), copies);
}

#[tokio::test]
async fn ticket_027_a_ticket_dragged_to_another_rail_moves_there() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = brain_rail(&f);
    let waiting = add(&f, &code.id, "Export");
    let done = add(&f, &code.id, "Import");
    let stuck = add(&f, &code.id, "Sync");
    f.put(node(
        A,
        json!({ "rail": code.id, "ticket": stuck.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let board = s.board_mut("p");
        let d = board.tickets.get_mut(&done.id).unwrap();
        d.status = TicketStatus::Done;
        d.passed = vec![code.id.clone()];
        d.done_at = Some(NOW - 10.0);
        d.results.summary = Some("Imported.".into());
        let t = board.tickets.get_mut(&stuck.id).unwrap();
        t.status = TicketStatus::NeedsYou;
        t.tries = 2;
        t.looked = true;
        t.reason = Some("Checks failed: the sync test".into());
        t.sessions = vec![A.into()];
        t.done_when = vec!["the sync test passes".into()];
    });
    f.events.take();

    // RAIL-103's fields: waiting from now, its tries, report, reason and
    // `looked` gone; its work, results and sessions kept.
    let moved = f.board.move_ticket("p", &stuck.id, &review.id).unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status, moved.since),
        (review.id.as_str(), TicketStatus::Waiting, NOW)
    );
    assert_eq!((moved.tries, moved.looked, moved.reason.clone()), (0, false, None));
    assert_eq!(moved.done_when, ["the sync test passes"]);
    assert_eq!(moved.sessions, [A]);
    assert!(moved.passed.is_empty());
    // Its idle session is stopped, so two never share its worktree.
    assert!(f.sessions.log().contains(&format!("stop:{A}")));
    assert!(
        f.events
            .take()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    );
    // The brain of the rail it arrives on hears of it (RAIL-124).
    let pending = f.board.rail("p", &review.id).unwrap().pending;
    assert!(pending.iter().any(|e| e.ticket_id == stuck.id && e.text == "arrived"));

    // A done ticket leaves its place behind (RAIL-048); a waiting one doesn't.
    let done_moved = f.board.move_ticket("p", &done.id, &review.id).unwrap();
    assert_eq!(done_moved.status, TicketStatus::Waiting);
    assert_eq!(done_moved.results.summary.as_deref(), Some("Imported."));
    f.board.move_ticket("p", &waiting.id, &review.id).unwrap();
    let (rails, tickets) = f.board.rails_and_tickets("p");
    let code_now = rails.iter().find(|r| r.id == code.id).unwrap();
    let places: Vec<String> =
        nodus_board::rails::stations::places(code_now, &nodus_board::rails::Tickets::new(&tickets))
            .into_iter()
            .map(|t| t.id.clone())
            .collect();
    assert_eq!(places, std::slice::from_ref(&done.id));

    // Onto its own rail it stays as it is.
    f.events.take();
    let same = f.board.move_ticket("p", &waiting.id, &review.id).unwrap();
    assert_eq!(same.rail, review.id);
    assert!(f.events.take().is_empty(), "nothing changed");

    // TICKET-028: a working ticket stays where it is.
    f.store.update(|s| {
        s.board_mut("p").tickets.get_mut(&waiting.id).unwrap().status = TicketStatus::Working;
    });
    assert_eq!(
        err(f.board.move_ticket("p", &waiting.id, &code.id)),
        "It’s working. Wait for it, or use Mark done."
    );
    assert_eq!(f.board.ticket("p", &waiting.id).unwrap().rail, review.id);
    assert_eq!(err(f.board.move_ticket("p", &waiting.id, "gone")), "That rail is gone");
    assert_eq!(err(f.board.move_ticket("p", "gone", &code.id)), "That ticket is gone");
}

#[tokio::test]
async fn ticket_027_a_rails_one_session_lets_go_of_a_ticket_dragged_away() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let t = add(&f, &code.id, "Export");
    f.put(node(
        A,
        json!({ "rail": code.id, "ticket": t.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let board = s.board_mut("p");
        let r = board.rails.get_mut(&code.id).unwrap();
        r.processor = nodus_domain::RailProcessor::Session;
        r.session_id = Some(A.into());
        let t = board.tickets.get_mut(&t.id).unwrap();
        t.status = TicketStatus::NeedsYou;
        t.reason = Some(nodus_board::rails::order::WAITING_FOR_YOU.into());
        t.sessions = vec![A.into()];
    });
    f.board.move_ticket("p", &t.id, &review.id).unwrap();
    // Waiting for the user mid-turn, its turn is stopped; it stays the rail's.
    assert!(f.sessions.log().contains(&format!("stop:{A}")));
    let n = f.node(A).unwrap();
    assert_eq!((n.rail(), n.ticket()), (Some(code.id.clone()), None));
}

/// A rail's stations and what it starts now, as the board has them.
fn stations_and_starts(f: &Fixture, rail_id: &str) -> (nodus_board::rails::stations::Layout, Vec<String>) {
    let (rails, tickets) = f.board.rails_and_tickets("p");
    let rail = rails.iter().find(|r| r.id == rail_id).unwrap();
    let all = nodus_board::rails::Tickets::new(&tickets);
    let starts = nodus_board::rails::order::to_start(&all, rail, false)
        .into_iter()
        .map(|t| t.id.clone())
        .collect();
    (nodus_board::rails::stations::layout(rail, &all), starts)
}

#[tokio::test]
async fn ticket_030_a_ticket_dropped_on_open_board_leaves_the_rails() {
    let f = Fixture::new();
    let code = rail(&f);
    let a = add(&f, &code.id, "Import the old orders");
    let b = needing(&f, &code.id, "Show them", &[&a.id]);
    let done = add(&f, &code.id, "Export");
    let stuck = add(&f, &code.id, "Sync");
    f.put(node(
        A,
        json!({ "rail": code.id, "ticket": stuck.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let board = s.board_mut("p");
        let d = board.tickets.get_mut(&done.id).unwrap();
        d.status = TicketStatus::Done;
        d.passed = vec![code.id.clone()];
        let t = board.tickets.get_mut(&stuck.id).unwrap();
        t.status = TicketStatus::NeedsYou;
        t.tries = 2;
        t.reason = Some("Checks failed: the sync test".into());
        t.sessions = vec![A.into()];
    });
    let (before, _) = stations_and_starts(&f, &code.id);
    let index = |l: &nodus_board::rails::stations::Layout, id: &str| l.slot(id).map(|s| s.index);
    assert!(
        index(&before, &a.id) < index(&before, &b.id),
        "b after a, which it needs"
    );
    f.events.take();

    // TICKET-030: the same ticket, on no rail, its chip's top-left where it
    // was let go, rounded.
    let at = Point { x: 812.4, y: 300.6 };
    let loose = f.board.ticket_to_board("p", &a.id, at).unwrap();
    assert!(loose.is_loose());
    assert_eq!((loose.x, loose.y), (Some(812.0), Some(301.0)));
    assert_eq!(
        (&loose.id, loose.number, &loose.title, &loose.brief, loose.status),
        (&a.id, a.number, &a.title, &a.brief, TicketStatus::Waiting)
    );
    assert_eq!(f.board.ticket("p", &a.id).unwrap(), loose);
    assert!(
        f.events
            .take()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    );
    // The rail drops it cleanly: no chip, nothing to start.
    let (after, starts) = stations_and_starts(&f, &code.id);
    assert!(after.slot(&a.id).is_none());
    assert!(!starts.contains(&a.id));
    // TICKET-033: what needed it goes on without it, and keeps the need.
    assert!(starts.contains(&b.id));
    assert_eq!(f.board.ticket("p", &b.id).unwrap().needs, std::slice::from_ref(&a.id));
    // Notes and views placed from now on keep clear of its chip.
    let rects = f
        .store
        .read(|s| nodus_board::notes::obstacles(s.board("p").unwrap(), None));
    assert!(
        rects
            .iter()
            .any(|r| (r.x, r.y, r.w, r.h) == (812.0, 301.0, 124.0, 44.0))
    );

    // RAIL-048: one done there leaves its place behind; a waiting one doesn't.
    f.board.ticket_to_board("p", &done.id, at).unwrap();
    let (after, _) = stations_and_starts(&f, &code.id);
    assert_eq!(after.bead(&done.id).and_then(|b| b.moved_to.as_deref()), Some(""));

    // Its idle session is stopped, as on a move to another rail; it keeps
    // its state, and doesn't run: no retry, no Mark done (TICKET-032).
    let stuck_loose = f.board.ticket_to_board("p", &stuck.id, at).unwrap();
    assert!(f.sessions.log().contains(&format!("stop:{A}")));
    assert_eq!(stuck_loose.status, TicketStatus::NeedsYou);
    assert_eq!(
        err(f.board.retry_ticket("p", &stuck.id, None)),
        nodus_board::rails::NOT_ON_A_RAIL
    );
    assert_eq!(err(f.board.mark_done("p", &a.id)), nodus_board::rails::NOT_ON_A_RAIL);

    // A loose one moved on the board just moves.
    let moved = f
        .board
        .ticket_to_board("p", &a.id, Point { x: -40.0, y: 12.0 })
        .unwrap();
    assert_eq!((moved.rail.as_str(), moved.x, moved.y), ("", Some(-40.0), Some(12.0)));

    // TICKET-028: a working ticket stays on its rail.
    f.store.update(|s| {
        s.board_mut("p").tickets.get_mut(&b.id).unwrap().status = TicketStatus::Working;
    });
    assert_eq!(
        err(f.board.ticket_to_board("p", &b.id, at)),
        "It’s working. Wait for it, or use Mark done."
    );
    assert_eq!(f.board.ticket("p", &b.id).unwrap().rail, code.id);
    assert_eq!(err(f.board.ticket_to_board("p", "gone", at)), "That ticket is gone");
}

#[tokio::test]
async fn ticket_034_a_loose_ticket_dropped_on_a_rail_is_back_on_the_rails() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let a = add(&f, &code.id, "Import the old orders");
    let b = needing(&f, &code.id, "Show them", &[&a.id]);
    let queued = add(&f, &review.id, "Review the export");
    // It came onto Review a while ago (the fixture's clock stands still).
    f.store.update(|s| {
        s.board_mut("p").tickets.get_mut(&queued.id).unwrap().since = NOW - 60_000.0;
    });
    f.board
        .ticket_to_board("p", &a.id, Point { x: 900.0, y: 40.0 })
        .unwrap();
    f.events.take();

    // TICKET-034: onto a rail through the move path: in its queue, after
    // the ones there, waiting from now, with no spot on the board.
    let back = f.board.move_ticket("p", &a.id, &review.id).unwrap();
    assert_eq!(
        (back.rail.as_str(), back.status, back.since, back.x, back.y),
        (review.id.as_str(), TicketStatus::Waiting, NOW, None, None)
    );
    assert!(!back.is_loose());
    assert!(
        f.events
            .take()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    );
    let (layout, starts) = stations_and_starts(&f, &review.id);
    let order: Vec<&str> = layout.slots.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(order, [queued.id.as_str(), a.id.as_str()]);
    assert_eq!(starts, [queued.id.clone(), a.id.clone()]);
    // Back on a rail, it holds up what needs it again (RAIL-050).
    let (_, code_starts) = stations_and_starts(&f, &code.id);
    assert!(!code_starts.contains(&b.id));

    // Back onto the rail it came from, too: drawn there again, before what
    // needs it (RAIL-198).
    f.board
        .ticket_to_board("p", &a.id, Point { x: 900.0, y: 40.0 })
        .unwrap();
    f.board.move_ticket("p", &a.id, &code.id).unwrap();
    let (layout, _) = stations_and_starts(&f, &code.id);
    let index = |id: &str| layout.slot(id).map(|s| s.index);
    assert!(index(&a.id).is_some() && index(&a.id) < index(&b.id));
}

#[tokio::test]
async fn rail_140_a_rails_session_is_off_the_board() {
    let f = Fixture::new();
    let r = rail(&f);
    f.talk(A, "Websocket work", "Done", 1);
    f.talk(B, "Websocket ticket", "Done", 2);
    f.put(node(A, json!({ "createdByApp": true })));
    f.put(node(B, json!({ "rail": r.id, "ticket": "t", "createdByApp": true })));
    let drawn: Vec<String> = f.store.read(|s| {
        nodus_board::notes::active_cards(s.board("p").unwrap())
            .map(|n| n.session_id.clone())
            .collect()
    });
    assert_eq!(drawn, [A]);
    let hits = f.board.search("p", "websocket").await.unwrap();
    let ids: Vec<&str> = hits.iter().map(|h| h.session_id.as_str()).collect();
    assert_eq!(ids, [A]);
    // RAIL-020: notes keep clear of the rail.
    let rects = f
        .store
        .read(|s| nodus_board::notes::obstacles(s.board("p").unwrap(), None));
    assert!(rects.contains(&r.rect()));
    assert_eq!(
        f.store
            .read(|s| nodus_board::shapes::item_rect(s.board("p").unwrap(), B)),
        None
    );
    // RAIL-141: nor does it report to a coordinator.
    let coordinator = f
        .store
        .read(|s| nodus_board::coordinator::is_member(s.board("p").unwrap().nodes.get(B).unwrap(), "c"));
    assert!(!coordinator);
    // RAIL-142: archived by the user, it's an ordinary card.
    f.board
        .save_nodes(
            "p",
            &[nodus_domain::NodePatch {
                session_id: B.into(),
                archived: Some(true),
                ..Default::default()
            }],
        )
        .unwrap();
    let node = f.node(B).unwrap();
    assert!(node.archived && !node.off_board());
}

#[tokio::test]
async fn ticket_015_a_dropped_session_becomes_a_ticket() {
    let f = Fixture::new();
    let r = rail(&f);
    f.put(node(A, json!({ "title": "Fix the parser", "createdByApp": true })));
    f.put(node(B, json!({ "kind": "terminal", "createdByApp": true })));
    assert_eq!(
        err(f.board.take_session("p", &r.id, A, "  ", None)),
        "Say what it should do next"
    );
    assert_eq!(
        err(f.board.take_session("p", &r.id, B, "Go", None)),
        "That session can’t go on a rail"
    );
    let t = f
        .board
        .take_session("p", &r.id, A, " Finish the error messages ", None)
        .unwrap();
    assert_eq!(
        (t.title.as_str(), t.brief.as_str()),
        ("Fix the parser", "Finish the error messages")
    );
    assert_eq!(t.step.as_deref(), Some("Finish the error messages"));
    assert_eq!(t.sessions, [A]);
    assert_eq!(
        (t.source.kind, t.source.id.as_deref(), t.source.title.as_deref()),
        (TicketSourceKind::Session, Some(A), Some("Fix the parser"))
    );
    let node = f.node(A).unwrap();
    assert_eq!((node.rail(), node.ticket()), (Some(r.id.clone()), Some(t.id.clone())));
    // Working for a rail already, it can't be dropped again.
    assert!(f.board.take_session("p", &r.id, A, "Again", None).is_err());
    assert_eq!(f.board.ticket_of_session(A).map(|(_, t)| t.id), Some(t.id.clone()));
    assert_eq!(f.board.rail_of_session(A).map(|(_, r)| r.id), Some(r.id.clone()));
}

#[tokio::test]
async fn rail_084_retry_and_mark_done() {
    let f = Fixture::new();
    let r = rail(&f);
    let t = add(&f, &r.id, "Export");
    assert_eq!(
        err(f.board.retry_ticket("p", &t.id, None)),
        "That ticket doesn’t need you"
    );
    // With no session yet, it waits again.
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::NeedsYou;
        ticket.reason = Some("Couldn’t start its session: no claude".into());
    });
    assert_eq!(f.board.retry_ticket("p", &t.id, None).unwrap(), None);
    let again = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((again.status, again.reason.clone()), (TicketStatus::Waiting, None));
    // With one, it works there again on one try.
    f.put(node(A, json!({ "rail": r.id, "ticket": t.id, "createdByApp": true })));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::NeedsYou;
        ticket.tries = 2;
        ticket.sessions = vec![A.into()];
        ticket.reason = Some("Checks failed: the export test passes".into());
    });
    let retry = f
        .board
        .retry_ticket("p", &t.id, Some("Use the fixture."))
        .unwrap()
        .unwrap();
    assert_eq!(retry.session_id, A);
    assert_eq!(
        retry.prompt,
        "[Nodus] The user asked you to try T-1 again. Last time: Checks failed: the export test passes. Check each “done when” again, then call finish_ticket.\n\nThe user says: Use the fixture."
    );
    let working = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((working.status, working.tries), (TicketStatus::Working, 1));
    assert_eq!(working.working_since(), NOW, "RAIL-200: it counts from the retry");
    // Mark done: done on its rail, with its card's pull requests, its session stopped.
    f.store.update(|s| {
        let node = s.board_mut("p").nodes.get_mut(A).unwrap();
        node.set_prs(&[nodus_domain::CardPr::found("https://github.com/a/b/pull/7").unwrap()]);
    });
    let done = f.board.mark_done("p", &t.id).unwrap();
    assert_eq!((done.status, done.done_at), (TicketStatus::Done, Some(NOW)));
    assert_eq!(done.passed, std::slice::from_ref(&r.id));
    assert_eq!(done.results.prs, ["https://github.com/a/b/pull/7"]);
    assert!(f.sessions.log().contains(&format!("stop:{A}")));
    assert_eq!(
        f.node(A).unwrap().ticket(),
        Some(t.id.clone()),
        "RAIL-066: its node stays"
    );
}

/// A ticket on `rail_id` that needs the user after its fresh session's
/// failed tries, the session `session` still on it.
fn needing_you(f: &Fixture, rail_id: &str, brief: &str, session: &str) -> BoardTicket {
    let t = add(f, rail_id, brief);
    f.put(node(
        session,
        json!({ "rail": rail_id, "ticket": t.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::NeedsYou;
        ticket.tries = 2;
        ticket.sessions = vec![session.into()];
        ticket.reason = Some("Checks failed: the footer test passes".into());
    });
    f.board.ticket("p", &t.id).unwrap()
}

/// RAIL-196: a prompt into a ticket's latest session while it needs the
/// user makes it working again: once its try is over, on one more try
/// with its last report gone; while its session waits for them, on the
/// same try. Another session's prompt doesn't, nor one into the rail's
/// session of a ticket since dragged off the rail.
#[tokio::test]
async fn rail_196_a_prompt_into_its_session_brings_a_ticket_that_needs_you_back() {
    let f = Fixture::new();
    let code = rail(&f);
    let t = needing_you(&f, &code.id, "Fix the footer", A);
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.report = Some(serde_json::from_value(json!({ "at": 1, "done": false, "summary": "Stuck." })).unwrap());
    });
    f.board.ticket_prompted("p", &t.id, B);
    assert_eq!(f.board.ticket("p", &t.id).unwrap().status, TicketStatus::NeedsYou);
    f.board.ticket_prompted("p", &t.id, A);
    let back = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (back.status, back.tries, back.reason, back.report),
        (TicketStatus::Working, 1, None, None)
    );

    // Its session waiting for the user mid-turn (RAIL-062, RAIL-195).
    f.store
        .update(|s| s.board_mut("p").tickets.get_mut(&t.id).unwrap().tries = 2);
    f.board.ticket_session_waiting("p", &t.id, true);
    f.board.ticket_prompted("p", &t.id, A);
    let answered = f.board.ticket("p", &t.id).unwrap();
    // RAIL-200: each time it's working again, its chip counts from then.
    assert_eq!(answered.working_since(), NOW);
    assert_eq!(
        (answered.status, answered.tries, answered.reason),
        (TicketStatus::Working, 2, None)
    );

    // TICKET-032: the rails leave a loose ticket's old session alone.
    let loose = needing_you(&f, &code.id, "Sync", B);
    f.store
        .update(|s| s.board_mut("p").tickets.get_mut(&loose.id).unwrap().rail = String::new());
    f.board.ticket_prompted("p", &loose.id, B);
    assert_eq!(f.board.ticket("p", &loose.id).unwrap().status, TicketStatus::NeedsYou);
}

/// RAIL-171: another session marks a ticket that needs the user done, as
/// Mark done does, with the report it gives: its summary and pull requests
/// on the ticket's results, and its send_to picking the arrows that act.
#[tokio::test]
async fn rail_171_another_session_marks_a_ticket_that_needs_you_done_with_its_report() {
    let f = Fixture::new();
    let (router, fixer, building) = router_board(&f, Transfer::Move, Transfer::Move);
    let t = needing_you(&f, &router.id, "Fix the footer", B);
    f.store.update(|s| {
        let node = s.board_mut("p").nodes.get_mut(B).unwrap();
        node.set_prs(&[nodus_domain::CardPr::found("https://github.com/a/b/pull/7").unwrap()]);
    });
    f.put(node(C, json!({ "createdByApp": true })));
    let marked = f
        .board
        .mark_ticket_done_from(
            "p",
            C,
            &json!({
                "rail": "rail",
                "ticket": "T-1",
                "summary": "  The fix was merged by hand in #9.  ",
                "pull_requests": [
                    "https://github.com/a/b/pull/9",
                    "https://example.com/not-a-pr",
                    "https://github.com/a/b/pull/9"
                ],
                "send_to": ["Rail 3"]
            }),
        )
        .unwrap();
    assert_eq!(marked.answer, json!({ "ok": true, "ticket": "T-1" }));
    // RAIL-065: done on Router with the report's summary, its pull
    // requests and then its card's; RAIL-148: it moved along the one arrow
    // send_to picked.
    let moved = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (moved.rail.as_str(), moved.status),
        (building.id.as_str(), TicketStatus::Waiting)
    );
    assert_eq!(moved.passed, std::slice::from_ref(&router.id));
    assert_eq!(
        moved.results.summary.as_deref(),
        Some("The fix was merged by hand in #9.")
    );
    assert_eq!(
        moved.results.prs,
        ["https://github.com/a/b/pull/9", "https://github.com/a/b/pull/7"]
    );
    assert!(on_rail(&f, &fixer.id).is_empty(), "Fixer gets nothing");
    // RAIL-105, RAIL-106: the card and the note hear of it.
    assert_eq!(
        marked
            .messages
            .iter()
            .map(|m| m.session_id.as_str())
            .collect::<Vec<_>>(),
        [A]
    );
    assert_eq!(note_text(&f), "Routed\n• Fix the footer (#9, #7)");
    // RAIL-066: its fresh session is stopped; the caller isn't.
    assert_eq!(f.sessions.log(), [format!("stop:{B}")]);
    // RAIL-133: moved on, it isn't its old session's to report on, or to
    // mark done there.
    assert_eq!(
        f.board
            .finish_ticket_from(B, &json!({ "done": true, "summary": "Late." }))
            .unwrap_err(),
        nodus_board::rails::NOT_ON_A_TICKET
    );
}

/// RAIL-171: a ticket's own session whose try is over (it needs the user)
/// marks it done, and isn't stopped while it asks; finish_ticket points it
/// there (RAIL-133).
#[tokio::test]
async fn rail_171_a_tickets_own_session_marks_it_done_once_its_try_is_over() {
    let f = Fixture::new();
    let r = rail(&f);
    let t = needing_you(&f, &r.id, "Split the export", A);
    let report = json!({ "done": true, "summary": "Opened #1068, part 1 of 2." });
    assert_eq!(
        f.board.finish_ticket_from(A, &report).unwrap_err(),
        "T-1’s try is over, so finish_ticket can’t report on it. Use mark_ticket_done to mark it done."
    );
    assert_eq!(f.board.ticket("p", &t.id).unwrap().report, None);
    let marked = f
        .board
        .mark_ticket_done_from(
            "p",
            A,
            &json!({ "ticket": "Split the export", "summary": "Opened #1068, part 1 of 2.",
                     "pull_requests": ["https://github.com/a/b/pull/1068"] }),
        )
        .unwrap();
    assert_eq!(marked.answer, json!({ "ok": true, "ticket": "T-1" }));
    assert!(marked.messages.is_empty());
    let done = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((done.status, done.done_at), (TicketStatus::Done, Some(NOW)));
    assert_eq!(done.results.summary.as_deref(), Some("Opened #1068, part 1 of 2."));
    assert_eq!(done.results.prs, ["https://github.com/a/b/pull/1068"]);
    assert_eq!((done.reason, done.tries), (None, 0));
    assert!(f.sessions.log().is_empty(), "it's mid-turn, asking");
    assert_eq!(
        f.node(A).unwrap().ticket(),
        Some(t.id.clone()),
        "RAIL-066: its node stays"
    );
    // Done, both tools say so.
    assert_eq!(
        f.board.finish_ticket_from(A, &report).unwrap_err(),
        "T-1 is done already"
    );
    assert_eq!(
        f.board
            .mark_ticket_done_from("p", A, &json!({ "ticket": "T-1", "summary": "Again." }))
            .unwrap_err(),
        "T-1 is done already"
    );
}

/// RAIL-171: a working ticket's own session can't mark it done, which would
/// stop the turn asking; another session can, and its session is stopped
/// first, as Mark done stops it.
#[tokio::test]
async fn rail_171_another_session_marking_a_working_ticket_stops_its_session_first() {
    let f = Fixture::new();
    let r = rail(&f);
    let t = add(&f, &r.id, "Add the export");
    f.put(node(A, json!({ "rail": r.id, "ticket": t.id, "createdByApp": true })));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::Working;
        ticket.tries = 1;
        ticket.sessions = vec![A.into()];
    });
    let args = json!({ "ticket": "T-1", "summary": "Done by hand." });
    assert_eq!(
        f.board.mark_ticket_done_from("p", A, &args).unwrap_err(),
        nodus_board::rails::YOURS_AT_WORK
    );
    assert_eq!(f.board.ticket("p", &t.id).unwrap().status, TicketStatus::Working);
    assert!(f.sessions.log().is_empty());
    // Its finish_ticket is as it was.
    assert_eq!(
        f.board
            .finish_ticket_from(A, &json!({ "done": true, "summary": "Did it." }))
            .unwrap(),
        json!({ "ok": true, "ticket": "T-1" })
    );

    f.put(node(B, json!({ "createdByApp": true })));
    f.board.mark_ticket_done_from("p", B, &args).unwrap();
    let done = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(done.status, TicketStatus::Done);
    assert_eq!(done.results.summary.as_deref(), Some("Done by hand."));
    assert_eq!(f.sessions.log(), [format!("stop:{A}")]);
}

/// RAIL-171: what mark_ticket_done refuses, each leaving the board as it was.
#[tokio::test]
async fn rail_171_mark_ticket_done_refuses_what_it_cant_mark() {
    let f = Fixture::new();
    let code = rail(&f);
    let review = rail(&f);
    let t1 = add(&f, &code.id, "Same");
    add(&f, &code.id, "same");
    add(&f, &review.id, "On review");
    let done = add(&f, &code.id, "Finished");
    f.store
        .update(|s| s.board_mut("p").tickets.get_mut(&done.id).unwrap().status = TicketStatus::Done);
    let loose = f
        .board
        .add_loose_ticket("p", Point { x: 400.0, y: 120.0 }, &NewTicket::from_you("Loose"))
        .unwrap();
    let held = add(&f, &code.id, "Held");
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&held.id).unwrap();
        ticket.rail = String::new();
        ticket.view = Some("v1".into());
    });
    // A session dropped on the rail made its own ticket (RAIL-137): it has
    // no finish_ticket, so it's told to end its turn.
    let dropped = add(&f, &code.id, "Dropped");
    f.put(node(
        D,
        json!({ "rail": code.id, "ticket": dropped.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&dropped.id).unwrap();
        ticket.status = TicketStatus::Working;
        ticket.sessions = vec![D.into()];
        ticket.source = nodus_domain::TicketSource::from(TicketSourceKind::Session, D, "Dropped");
    });
    f.put(node(B, json!({ "createdByApp": true })));
    let before = f.board.rails_and_tickets("p").1;
    let summary = "Done.";
    let cases = [
        (
            B,
            json!({ "rail": "Rail", "summary": summary }),
            nodus_board::rails::SAY_WHICH_TICKET.to_owned(),
        ),
        (
            B,
            json!({ "ticket": "T-1", "summary": summary }),
            "Say which rail: Rail or Rail 2".to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "T-3", "summary": summary }),
            "T-3 isn’t on “Rail”. It’s on “Rail 2”.".to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "SAME", "summary": summary }),
            "More than one ticket on “Rail” is called “SAME”: T-1 and T-2. Name the one to mark done by its number."
                .to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "T-4", "summary": summary }),
            "T-4 is done already".to_owned(),
        ),
        (
            B,
            json!({ "ticket": loose.label(), "summary": summary }),
            nodus_board::rails::NOT_ON_A_RAIL.to_owned(),
        ),
        (
            B,
            json!({ "ticket": held.id, "summary": summary }),
            nodus_board::rails::IN_A_VIEW.to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "T-1", "summary": "  " }),
            "Say what was done in summary".to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "T-1", "summary": summary, "send_to": ["Rail 2"] }),
            "There’s no arrow from “Rail” to “Rail 2”. It sends to no other rail, so leave send_to out.".to_owned(),
        ),
        (
            B,
            json!({ "rail": "Rail", "ticket": "T-1", "summary": summary, "send_to": [3] }),
            "send_to lists rails by name, as list_rails gives them in after".to_owned(),
        ),
        (
            D,
            json!({ "rail": "Rail", "ticket": dropped.label(), "summary": summary }),
            "That’s the ticket you’re working on: end your turn with a short summary of what you did and checked"
                .to_owned(),
        ),
    ];
    for (by, args, said) in cases {
        assert_eq!(
            f.board.mark_ticket_done_from("p", by, &args).unwrap_err(),
            said,
            "{args}"
        );
    }
    assert_eq!(f.board.rails_and_tickets("p").1, before, "nothing changed");
    assert_eq!(f.board.ticket("p", &t1.id).unwrap().report, None);
    assert!(f.sessions.log().is_empty());
}

#[tokio::test]
async fn rail_068_a_rails_session_works_on_a_ticket_from_the_turn_its_prompt_starts() {
    let f = Fixture::new();
    let r = rail(&f);
    let one = add(&f, &r.id, "Merge it");
    let two = add(&f, &r.id, "Cut the release");
    f.put(node(A, json!({ "rail": r.id, "ticket": one.id, "createdByApp": true })));
    f.store.update(|s| {
        let board = s.board_mut("p");
        for id in [&one.id, &two.id] {
            let t = board.tickets.get_mut(id).unwrap();
            t.status = TicketStatus::Working;
            t.sessions = vec![A.into()];
        }
    });
    let works_on = |f: &Fixture| f.node(A).unwrap().ticket();
    // A prompt of no ticket, or of the one it works on, changes nothing.
    assert_eq!(f.board.turn_started(A, "go"), None);
    let retry = "[Nodus] T-1 isn’t finished: you said it isn’t done: x. Have one more go";
    assert_eq!(f.board.turn_started(A, retry), None);
    // T-2's prompt: the turn is T-2's, after T-1's.
    let prompt = "[Nodus] Ticket T-2 on the rail “Rail”: Cut the release\n\nCut the release";
    assert_eq!(
        f.board.turn_started(A, prompt),
        Some(("p".to_owned(), Some(one.id.clone())))
    );
    assert_eq!(works_on(&f), Some(two.id.clone()));
    // A ticket that no longer takes a place isn't taken up again.
    f.store
        .update(|s| s.board_mut("p").tickets.get_mut(&one.id).unwrap().status = TicketStatus::Done);
    let again = "[Nodus] The user asked you to try T-1 again. Check each “done when” again, then call finish_ticket.";
    assert_eq!(
        f.board.turn_started(A, again),
        Some(("p".to_owned(), Some(two.id.clone())))
    );
    assert_eq!(works_on(&f), Some(two.id.clone()));
    // Handed over between turns, it's the ticket at once; a session that
    // doesn't work for a rail takes none.
    f.board.hand_ticket_to("p", A, &one.id);
    assert_eq!(works_on(&f), Some(one.id.clone()));
    f.put(node(B, json!({ "createdByApp": true })));
    f.board.hand_ticket_to("p", B, &two.id);
    assert_eq!(f.board.turn_started(B, prompt), None);
    assert_eq!(f.node(B).unwrap().ticket(), None);
}

/// A rail with a brain: `B`, a session on the board working for it.
fn brain_rail(f: &Fixture) -> BoardRail {
    let r = rail(f);
    f.put(node(B, json!({ "rail": r.id, "createdByApp": true })));
    f.store.update(|s| {
        let rail = s.board_mut("p").rails.get_mut(&r.id).unwrap();
        rail.mode = nodus_domain::RailMode::Brain;
        rail.brain_id = Some(B.into());
    });
    f.board.rail("p", &r.id).unwrap()
}

fn brain_err(result: Result<serde_json::Value, String>) -> String {
    result.unwrap_err()
}

#[tokio::test]
async fn rail_124_a_brain_hears_what_happens_on_its_rail_in_one_report() {
    let f = Fixture::new();
    // A simple rail keeps nothing for a brain.
    let simple = rail(&f);
    add(&f, &simple.id, "Elsewhere");
    assert!(f.board.rail("p", &simple.id).unwrap().pending.is_empty());

    let r = brain_rail(&f);
    assert!(f.board.is_rail_brain(B));
    assert!(!f.board.is_rail_brain(A));
    let one = add(&f, &r.id, "Add a CSV export");
    let two = add(&f, &r.id, "Link it");
    f.board
        .ticket_try_failed("p", &one.id, "Checks failed: the export test passes", true);
    f.board.ticket_needs_you("p", &two.id, "Its session was archived");
    let pending = f.board.rail("p", &r.id).unwrap().pending;
    let said: Vec<(&str, &str)> = pending
        .iter()
        .map(|e| (e.ticket_id.as_str(), e.text.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (one.id.as_str(), "arrived"),
            (two.id.as_str(), "arrived"),
            (one.id.as_str(), "failed a try: Checks failed: the export test passes"),
            (two.id.as_str(), "needs the user: Its session was archived"),
        ]
    );
    // Not until the oldest is 3 s old.
    assert!(f.board.due_brain_reports("p", NOW + 2_999.0).is_empty());
    let due = f.board.due_brain_reports("p", NOW + 3_000.0);
    assert_eq!(due.len(), 1);
    let (brain, text) = &due[0];
    assert_eq!(brain, B);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "[Nodus] Rail report");
    assert!(lines[1].ends_with(" · T-2 · “Add a CSV export” arrived"), "{text}");
    assert!(lines[4].ends_with(" · T-3 · “Link it” needs the user: Its session was archived"));
    let after = f.board.rail("p", &r.id).unwrap();
    assert!(after.pending.is_empty());
    assert_eq!(after.today.map(|t| t.count), Some(1));
    // At most 200 reports a day.
    f.board.mark_done("p", &one.id).unwrap();
    f.store.update(|s| {
        let rail = s.board_mut("p").rails.get_mut(&r.id).unwrap();
        rail.today.as_mut().unwrap().count = 200;
    });
    assert!(f.board.due_brain_reports("p", NOW + 10_000.0).is_empty());
    let pending = f.board.rail("p", &r.id).unwrap().pending;
    assert_eq!(pending[0].text, "is done");
}

#[tokio::test]
async fn rail_134_set_needs_replaces_only_the_brains_own() {
    let f = Fixture::new();
    let r = brain_rail(&f);
    let other = rail(&f);
    let one = add(&f, &r.id, "Orders API");
    let two = add(&f, &r.id, "Export");
    let three = needing(&f, &r.id, "Export page", &[&one.id]);
    let away = add(&f, &other.id, "Elsewhere");
    assert_eq!(
        brain_err(f.board.set_needs_from(A, &json!({ "ticket": "T-3", "needs": [] }))),
        "set_needs is only for a rail’s brain"
    );
    assert_eq!(
        brain_err(f.board.set_needs_from(B, &json!({ "ticket": "T-4", "needs": [] }))),
        "T-4 isn’t on this rail"
    );
    assert_eq!(
        brain_err(f.board.set_needs_from(B, &json!({ "ticket": "T-9", "needs": [] }))),
        "There’s no ticket T-9 on this board"
    );
    assert_eq!(
        brain_err(f.board.set_needs_from(B, &json!({ "ticket": "T-3", "needs": ["T-2"] }))),
        "Say why it waits in reason"
    );
    let answer = f
        .board
        .set_needs_from(
            B,
            &json!({ "ticket": "T-3", "needs": ["t-2", "T-1"], "reason": " Both touch export.rs " }),
        )
        .unwrap();
    assert_eq!(answer, json!({ "ok": true, "ticket": "T-3", "needs": ["T-1", "T-2"] }));
    let t3 = f.board.ticket("p", &three.id).unwrap();
    assert!(t3.looked);
    // RAIL-128: T-1 was the user's, and stays theirs.
    assert_eq!(t3.brain_needs.keys().collect::<Vec<_>>(), [&two.id]);
    assert_eq!(t3.brain_needs[&two.id], "Both touch export.rs");
    // Again with none: the brain's go, the user's stay.
    f.board
        .set_needs_from(B, &json!({ "ticket": three.id, "needs": [], "reason": "" }))
        .unwrap();
    let t3 = f.board.ticket("p", &three.id).unwrap();
    assert_eq!(
        (t3.needs.clone(), t3.brain_needs.is_empty()),
        (vec![one.id.clone()], true)
    );
    // TICKET-024: a loop is refused.
    assert_eq!(
        brain_err(
            f.board
                .set_needs_from(B, &json!({ "ticket": "T-1", "needs": ["T-3"], "reason": "r" }))
        ),
        "That would make a loop: T-3 already waits for T-1"
    );
    // let_through marks them looked at; set_pace sets the pace.
    assert_eq!(
        f.board
            .let_through_from(B, &json!({ "tickets": ["T-1", two.id] }))
            .unwrap(),
        json!({ "ok": true })
    );
    assert!(f.board.ticket("p", &one.id).unwrap().looked && f.board.ticket("p", &two.id).unwrap().looked);
    assert!(!f.board.ticket("p", &away.id).unwrap().looked);
    assert_eq!(
        brain_err(f.board.set_pace_from(B, &json!({ "pace": 9 }))),
        "The pace is a whole number from 1 to 8"
    );
    assert_eq!(
        f.board.set_pace_from(B, &json!({ "pace": 3 })).unwrap(),
        json!({ "ok": true, "pace": 3 })
    );
    assert_eq!(f.board.rail("p", &r.id).unwrap().pace, 3);
}

#[tokio::test]
async fn rail_134_a_split_takes_the_place_of_a_waiting_ticket() {
    let f = Fixture::new();
    let r = brain_rail(&f);
    let base = add(&f, &r.id, "Orders API");
    let big = needing(&f, &r.id, "Export everything", &[&base.id]);
    let after = needing(&f, &r.id, "Announce it", &[&big.id]);
    f.store.update(|s| {
        let t = s.board_mut("p").tickets.get_mut(&after.id).unwrap();
        t.brain_needs.insert(big.id.clone(), "It announces the export".into());
    });
    assert_eq!(
        brain_err(
            f.board
                .split_ticket_from(B, &json!({ "ticket": "T-2", "into": [{ "title": "a", "brief": "b" }] }))
        ),
        "Split it into 2 to 8 parts"
    );
    f.store
        .update(|s| s.board_mut("p").tickets.get_mut(&base.id).unwrap().status = TicketStatus::Working);
    let parts = json!([{ "title": "x", "brief": "y" }, { "title": "x", "brief": "y" }]);
    assert_eq!(
        brain_err(f.board.split_ticket_from(B, &json!({ "ticket": "T-1", "into": parts }))),
        "Only a ticket that hasn’t started can be split"
    );
    let answer = f
        .board
        .split_ticket_from(
            B,
            &json!({ "ticket": "T-2", "into": [
                { "key": "csv", "title": "CSV export", "brief": "The CSV half.", "done_when": ["csv test"] },
                { "title": "PDF export", "brief": "The PDF half.", "needs": ["csv"] }
            ] }),
        )
        .unwrap();
    let made = answer["tickets"].as_array().unwrap();
    assert_eq!(made[0]["key"], "csv");
    assert_eq!(
        (made[0]["number"].as_str(), made[1]["number"].as_str()),
        (Some("T-4"), Some("T-5"))
    );
    assert!(made[1].get("key").is_none());
    let csv = f.board.ticket("p", made[0]["id"].as_str().unwrap()).unwrap();
    let pdf = f.board.ticket("p", made[1]["id"].as_str().unwrap()).unwrap();
    assert!(f.board.ticket("p", &big.id).is_none(), "the ticket itself goes");
    assert!(csv.looked && pdf.looked);
    assert_eq!((csv.since, pdf.since), (big.since, big.since));
    assert_eq!(csv.needs, std::slice::from_ref(&base.id));
    assert_eq!(pdf.needs, [base.id.clone(), csv.id.clone()]);
    assert_eq!(csv.done_when, ["csv test"]);
    assert_eq!(
        (csv.source.kind, csv.source.id.as_deref()),
        (TicketSourceKind::Rail, Some(r.id.as_str()))
    );
    // What needed it needs every part, with the brain's reason.
    let after = f.board.ticket("p", &after.id).unwrap();
    assert_eq!(after.needs, [csv.id.clone(), pdf.id.clone()]);
    assert_eq!(after.brain_needs[&pdf.id], "It announces the export");
    // RAIL-125: its own split makes no events.
    let pending = f.board.rail("p", &r.id).unwrap().pending;
    assert!(pending.iter().all(|e| e.ticket_id != csv.id && e.ticket_id != pdf.id));
}

#[tokio::test]
async fn rail_134_the_brain_retries_a_first_failed_try_only() {
    let f = Fixture::new();
    let r = brain_rail(&f);
    let t = add(&f, &r.id, "Export");
    assert_eq!(
        brain_err(
            f.board
                .brain_retry_from(B, &json!({ "ticket": "T-1", "note": "n" }))
                .map(|(v, _)| v)
        ),
        "T-1 hasn’t failed a try"
    );
    f.put(node(A, json!({ "rail": r.id, "ticket": t.id, "createdByApp": true })));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::Working;
        ticket.tries = 1;
        ticket.sessions = vec![A.into()];
    });
    f.board
        .ticket_try_failed("p", &t.id, "Ended its turn without saying it’s done", true);
    let (answer, retry) = f
        .board
        .brain_retry_from(B, &json!({ "ticket": "T-1", "note": "Run the tests first." }))
        .unwrap();
    assert_eq!(answer, json!({ "ok": true, "ticket": "T-1" }));
    let retry = retry.unwrap();
    assert_eq!(retry.session_id, A);
    assert_eq!(
        retry.prompt,
        "[Nodus] T-1 isn’t finished: you ended your turn without calling finish_ticket. Have one more go: fix what failed, check each “done when” again, then call finish_ticket.\n\nThe rail’s brain says: Run the tests first."
    );
    let working = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        (working.status, working.tries, working.reason),
        (TicketStatus::Working, 2, None)
    );
    // A second failure is the user's.
    f.board.ticket_try_failed("p", &t.id, "Its session stopped", false);
    assert_eq!(
        brain_err(
            f.board
                .brain_retry_from(B, &json!({ "ticket": "T-1", "note": "n" }))
                .map(|(v, _)| v)
        ),
        "T-1 has had its two tries; it’s the user’s now"
    );
    assert_eq!(
        f.board.rail("p", &r.id).unwrap().pending.last().unwrap().text,
        "needs the user: Its session stopped"
    );
}

#[tokio::test]
async fn rail_129_a_brain_goes_when_the_rail_is_made_simple_or_its_session_leaves() {
    let f = Fixture::new();
    let r = brain_rail(&f);
    let t = add(&f, &r.id, "Export");
    f.board
        .set_needs_from(B, &json!({ "ticket": "T-1", "needs": [], "reason": "" }))
        .unwrap();
    let simple = f
        .board
        .change_rail(
            "p",
            &r.id,
            &RailPatch {
                mode: Some(nodus_domain::RailMode::Simple),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        (simple.mode, simple.brain_id.clone()),
        (nodus_domain::RailMode::Simple, None)
    );
    assert!(simple.pending.is_empty());
    let brain = f.node(B).unwrap();
    assert!(brain.archived && brain.rail().is_none(), "RAIL-142");
    assert!(f.sessions.log().contains(&format!("stop:{B}")));
    assert!(f.board.ticket("p", &t.id).unwrap().looked);
    // A rail whose brain was archived elsewhere is simple at its next step.
    let r = brain_rail(&f);
    assert!(!f.board.wants_brain("p", &r.id));
    f.store
        .update(|s| s.board_mut("p").nodes.get_mut(B).unwrap().archived = true);
    assert!(f.board.wants_brain("p", &r.id));
    f.board.brains_gone("p");
    let rail = f.board.rail("p", &r.id).unwrap();
    assert_eq!((rail.mode, rail.brain_id), (nodus_domain::RailMode::Simple, None));
}

#[tokio::test]
async fn rail_090_rails_pause_at_the_usage_limit_and_go_on_when_it_resets() {
    let f = Fixture::new();
    let code = rail(&f);
    let held = rail(&f);
    f.board
        .change_rail(
            "p",
            &held.id,
            &RailPatch {
                paused: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let pause = |id: &str| f.board.rail("p", id).unwrap().paused;
    f.board.pause_at_limit("p", NOW + 60_000.0);
    let limited = |until: f64| {
        Some(nodus_domain::RailPause {
            why: PauseWhy::Limit,
            until: Some(until),
        })
    };
    assert_eq!(pause(&code.id), limited(NOW + 60_000.0));
    // RAIL-090: a rail the user paused stays theirs.
    assert_eq!(pause(&held.id).map(|p| p.why), Some(PauseWhy::You));
    // RAIL-092: only later, never sooner.
    f.board.pause_at_limit("p", NOW + 30_000.0);
    assert_eq!(pause(&code.id), limited(NOW + 60_000.0));
    f.board.pause_at_limit("p", NOW + 90_000.0);
    assert_eq!(pause(&code.id), limited(NOW + 90_000.0));
    // RAIL-093: it goes on once `until` has come, or at once with none.
    assert!(f.board.lift_limit("p", Some(NOW + 89_999.0)).is_empty());
    assert_eq!(
        f.board.lift_limit("p", Some(NOW + 90_000.0)),
        std::slice::from_ref(&code.id)
    );
    assert_eq!(pause(&code.id), None);
    f.board.pause_at_limit("p", NOW + 90_000.0);
    assert_eq!(f.board.lift_limit("p", None), std::slice::from_ref(&code.id));
    assert_eq!(pause(&held.id).map(|p| p.why), Some(PauseWhy::You));
}

#[tokio::test]
async fn ticket_035_a_ticket_made_on_the_board_sits_loose_where_it_was_made() {
    let f = Fixture::new();
    let code = rail(&f);
    let on = add(&f, &code.id, "Import the old orders");
    f.events.take();
    let new = NewTicket {
        title: Some("Add search".into()),
        done_when: vec!["the search test passes".into()],
        needs: vec![on.id.clone()],
        links: vec!["src/search.rs".into()],
        ..NewTicket::from_you("Add a search box to the orders page.")
    };
    let t = f
        .board
        .add_loose_ticket("p", Point { x: 400.4, y: 119.6 }, &new)
        .unwrap();
    // On no rail, its chip's top-left where it was made, rounded; waiting,
    // with the board's next number, from the user.
    assert!(t.is_loose());
    assert_eq!(
        (t.x, t.y, t.status, t.number, t.source.kind),
        (
            Some(400.0),
            Some(120.0),
            TicketStatus::Waiting,
            2,
            TicketSourceKind::You
        )
    );
    assert_eq!(
        (t.title.as_str(), t.brief.as_str()),
        ("Add search", "Add a search box to the orders page.")
    );
    assert_eq!(
        (&t.done_when, &t.needs, &t.links),
        (&new.done_when, &new.needs, &new.links)
    );
    assert_eq!(f.board.ticket("p", &t.id).unwrap(), t);
    assert!(
        f.events
            .take()
            .contains(&nodus_domain::Event::BoardChanged { project_id: "p".into() })
    );
    // TICKET-032: nothing starts it on its own.
    let (layout, starts) = stations_and_starts(&f, &code.id);
    assert!(layout.slot(&t.id).is_none() && !starts.contains(&t.id));
    // A title and a brief, and needs on the board, as any ticket's.
    let at = Point { x: 0.0, y: 0.0 };
    assert_eq!(
        err(f.board.add_loose_ticket("p", at, &NewTicket::from_you("  "))),
        "Give it a title and a brief"
    );
    let gone = NewTicket {
        needs: vec!["gone".into()],
        ..NewTicket::from_you("Go")
    };
    assert_eq!(
        err(f.board.add_loose_ticket("p", at, &gone)),
        "There’s no ticket gone on this board"
    );
}

#[tokio::test]
async fn ticket_036_its_play_starts_a_session_beside_it_that_reports_on_it() {
    use nodus_board::rails::loose;
    let f = Fixture::new();
    let code = rail(&f);
    let on = add(&f, &code.id, "Import the old orders");
    let new = NewTicket {
        title: Some("Add search".into()),
        done_when: vec!["the search test passes".into()],
        ..NewTicket::from_you("Add a search box to the orders page.")
    };
    let t = f
        .board
        .add_loose_ticket("p", Point { x: 400.0, y: 120.0 }, &new)
        .unwrap();
    // A ticket on a rail is its rail's to run.
    assert_eq!(err(f.board.claim_here("p", &on.id)), loose::ON_A_RAIL);
    assert_eq!(err(f.board.claim_here("p", "gone")), "That ticket is gone");

    // TICKET-036: working on its first try before its session starts, and
    // not started twice.
    let claimed = f.board.claim_here("p", &t.id).unwrap();
    assert_eq!((claimed.status, claimed.tries), (TicketStatus::Working, 1));
    assert_eq!(err(f.board.claim_here("p", &t.id)), loose::WORKING_ALREADY);
    let launcher = FakeLauncher::new(&f.store, None);
    let card = f.board.start_ticket("p", &t.id, A, None, &launcher).await.unwrap();
    // Its session is on the board beside it, working for no rail, on it,
    // in auto mode, on the ticket's prompt (RAIL-061, with no rail).
    let node = f.node(A).unwrap();
    assert_eq!((node.rail(), node.ticket()), (None, Some(t.id.clone())));
    assert!(!node.off_board() && node.auto_mode == Some(true));
    assert_eq!(node.title.as_deref(), Some("T-2 Add search"));
    assert_eq!(card.node.session_id, A);
    let chip = Rect {
        x: 400.0,
        y: 120.0,
        w: 124.0,
        h: 44.0,
    };
    let size = nodus_board::geometry::card_size(None);
    let spot = Rect {
        x: node.x,
        y: node.y,
        w: size.w,
        h: size.h,
    };
    assert!(!intersects(spot, chip, 0.0), "{spot:?}");
    assert!(
        (node.x - 524.0).abs() < 200.0 && (node.y - 120.0).abs() < 300.0,
        "{spot:?}"
    );
    let prompt = launcher.starts.lock().unwrap()[0].initial_prompt.clone().unwrap();
    assert!(
        prompt.starts_with(
            "[Nodus] Ticket T-2: Add search\n\nAdd a search box to the orders page.\n\nDone when:\n- the search test passes\n\nWork only on this ticket.\n\n"
        ),
        "{prompt}"
    );
    assert!(prompt.ends_with(nodus_board::rails::text::FINISH_RULES));
    let working = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(working.sessions, [A]);
    assert!(f.store.read(|s| loose::at_work(s.board("p").unwrap(), &working)));
    // It has finish_ticket, and its report is kept for its turn's end.
    assert!(f.board.is_ticket_session(A));
    let report = json!({ "done": true, "summary": "Added the search box and its test.",
        "checks": [{ "check": "the search test passes", "passed": true }] });
    assert_eq!(
        f.board.finish_ticket_from(A, &report).unwrap(),
        json!({ "ok": true, "ticket": "T-2" })
    );
    assert_eq!(f.board.ticket("p", &t.id).unwrap().status, TicketStatus::Working);

    // TICKET-037: done where it is, with no rail in `passed`; its session
    // is a card on the board like any, and isn't stopped.
    let done = f.board.ticket_finished("p", &t.id).unwrap();
    assert_eq!(
        (done.status, done.passed.len(), done.results.summary.as_deref()),
        (TicketStatus::Done, 0, Some("Added the search box and its test."))
    );
    assert!(done.is_loose());
    assert!(!f.sessions.log().contains(&format!("stop:{A}")));
    assert!(f.board.finish_ticket_from(A, &report).is_err(), "its turn is over");
    assert_eq!(err(f.board.claim_here("p", &t.id)), loose::DONE_ALREADY);
    // Mark done is still a rail's (TICKET-032).
    assert_eq!(err(f.board.mark_done("p", &t.id)), nodus_board::rails::NOT_ON_A_RAIL);
}

#[tokio::test]
async fn ticket_038_a_ticket_working_where_it_is_moves_on_the_board_and_lets_go_on_a_rail() {
    use nodus_board::rails::loose;
    let f = Fixture::new();
    let code = rail(&f);
    let stops = || f.sessions.log().iter().filter(|l| **l == format!("stop:{A}")).count();
    let t = f
        .board
        .add_loose_ticket("p", Point { x: 400.0, y: 120.0 }, &NewTicket::from_you("Add search"))
        .unwrap();
    f.board.claim_here("p", &t.id).unwrap();
    let launcher = FakeLauncher::new(&f.store, None);
    f.board.start_ticket("p", &t.id, A, None, &launcher).await.unwrap();
    // Working, it moves on the board and works on (TICKET-028 is a rail's).
    let moved = f
        .board
        .ticket_to_board("p", &t.id, Point { x: -80.0, y: 40.0 })
        .unwrap();
    assert_eq!(
        (moved.x, moved.y, moved.status),
        (Some(-80.0), Some(40.0), TicketStatus::Working)
    );
    assert_eq!(stops(), 0);
    // Onto a rail it can't go while it works.
    assert_eq!(
        err(f.board.move_ticket("p", &t.id, &code.id)),
        "It’s working. Wait for it, or use Mark done."
    );
    // Its tries spent, ▶ again stops the session it had and claims it anew.
    f.board
        .ticket_needs_you("p", &t.id, "Ended its turn without saying it’s done");
    let stuck = f.board.ticket("p", &t.id).unwrap();
    assert!(!f.store.read(|s| loose::at_work(s.board("p").unwrap(), &stuck)));
    assert!(f.store.read(|s| loose::runs_here(s.board("p").unwrap(), &stuck)));
    let again = f.board.claim_here("p", &t.id).unwrap();
    assert_eq!(
        (again.status, again.tries, again.reason),
        (TicketStatus::Working, 1, None)
    );
    assert_eq!(stops(), 1);
    // Dropped on a rail once it needs the user, its session is let go of.
    f.board.ticket_needs_you("p", &t.id, "Its session stopped");
    let queued = f.board.move_ticket("p", &t.id, &code.id).unwrap();
    assert_eq!(
        (queued.rail.as_str(), queued.status),
        (code.id.as_str(), TicketStatus::Waiting)
    );
    assert_eq!(stops(), 2);
    assert_eq!(err(f.board.claim_here("p", &t.id)), loose::ON_A_RAIL);
}
