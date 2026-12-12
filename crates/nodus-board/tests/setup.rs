//! Setting a rail up from one line (spec 23, RAIL-182…RAIL-186): Claude's
//! draft applied to the board, refused whole when it doesn't fit, and taken
//! back and made again as one step of the board's history.

mod common;

use common::*;
use nodus_board::drawing::{BoardHistory, Change};
use nodus_board::geometry::Point;
use nodus_board::rails::setup::{rail_patch, settle_step};
use nodus_board::rails::{RailPatch, RailSetUp};
use nodus_domain::{
    BoardLink, BoardRail, BoardSnapshot, CheckKind, DraftedArrow, DraftedRail, InkColor, LinkEnd, RailCheck,
    RailChecks, RailDraft, RailMode, RailProcessor, Rect, Transfer,
};
use serde_json::{Map, json};

/// A new rail, `Rail` while it's the board's first, clear of the dock.
fn new_rail(f: &Fixture, x: f64) -> BoardRail {
    f.board.create_rail("p", Some(Point { x, y: 0.0 }), None).unwrap()
}

fn drafted(name: &str, job: &str, does: &str, processor: RailProcessor, pace: u32, brain: bool) -> DraftedRail {
    DraftedRail {
        name: name.into(),
        job: job.into(),
        does: does.into(),
        processor,
        pace,
        brain,
        checks: None,
    }
}

/// 28 CHECK-083: checks as Claude drafts them, with no ids yet.
fn drafted_checks(lines: &[&str], ci: bool) -> RailChecks {
    RailChecks {
        list: lines
            .iter()
            .map(|l| RailCheck::new("", CheckKind::Command, l))
            .collect(),
        before: Some("npm ci".into()),
        ci,
        from: Some("package.json".into()),
        before_waiting: false,
        extra: Map::new(),
    }
}

fn arrow(from: &str, to: &str, transfer: Transfer) -> DraftedArrow {
    DraftedArrow {
        from: from.into(),
        to: to.into(),
        transfer,
    }
}

/// `build, review, then merge`: a Build rail, Review and Merge after it.
fn three_rails() -> RailDraft {
    RailDraft {
        rail: drafted(
            "Build",
            "Build what the ticket says, with tests.",
            "builds each ticket with tests",
            RailProcessor::Fresh,
            3,
            false,
        ),
        more: vec![
            drafted(
                "Review",
                "Review the PR, fix what you find and approve it.",
                "reviews each PR",
                RailProcessor::Fresh,
                2,
                true,
            ),
            drafted(
                "Merge",
                "Merge the PR.",
                "merges each PR",
                RailProcessor::Session,
                1,
                false,
            ),
        ],
        arrows: vec![
            arrow("Build", "Review", Transfer::Move),
            arrow(" review ", "MERGE", Transfer::Copy),
            // Left out: an unknown rail, one rail at both ends, the same
            // ends again.
            arrow("Merge", "Ship", Transfer::Move),
            arrow("Merge", "Merge", Transfer::Move),
            arrow("Build", "Review", Transfer::Copy),
        ],
    }
}

fn link(id: &str, from: &str, to: &str) -> BoardLink {
    BoardLink {
        id: id.into(),
        from: LinkEnd::on(from),
        to: LinkEnd::on(to),
        color: InkColor::Graphite,
        label: String::new(),
        by: None,
        transfer: None,
        created_at: 1.0,
        style: Default::default(),
        extra: Map::new(),
    }
}

fn apply(f: &Fixture, rail: &BoardRail, draft: &RailDraft) -> Result<RailSetUp, String> {
    f.board
        .apply_rail_draft("p", &rail.id, rail, draft)
        .map_err(|err| err.to_string())
}

fn board(f: &Fixture) -> BoardSnapshot {
    f.board.load_board("p").unwrap()
}

/// A step settled on the board put onto it as the canvas puts one
/// (BOARD-194, RAIL-186): rails through `rails:change`, `rails:remove` and
/// `rails:restore`, links and frames saved or removed.
fn put(f: &Fixture, change: &Change) {
    for (now, next) in &change.rails {
        match (now, next) {
            (Some(now), Some(next)) => {
                f.board.change_rail("p", &next.id, &rail_patch(now, next)).unwrap();
            }
            (Some(now), None) => f.board.remove_rail("p", &now.id).unwrap(),
            (None, Some(rail)) => {
                f.board.restore_rail("p", rail).unwrap();
            }
            (None, None) => {}
        }
    }
    for (_, frame) in &change.frames {
        if let Some(frame) = frame {
            f.board.save_section("p", &serde_json::to_value(frame).unwrap());
        }
    }
    let out = change.outcome();
    f.board.remove_links("p", &out.remove_links);
    f.board.save_links("p", &out.save_links);
}

#[tokio::test]
async fn rail_184_sets_one_rail_up() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    assert_eq!(rail.name, "Rail");
    f.events.take();
    let draft = RailDraft {
        rail: drafted(
            "Review",
            "Review each PR, fix what you find and approve it.",
            "reviews each PR, fixes what it finds and approves it",
            RailProcessor::Session,
            1,
            true,
        ),
        more: Vec::new(),
        arrows: Vec::new(),
    };
    let setup = apply(&f, &rail, &draft).unwrap();
    // It takes the draft's name (it had a new rail's), job, `does`,
    // processor and pace; its brain is the core's to start (RAIL-120).
    let set = &setup.rail;
    assert_eq!(set.name, "Review");
    assert_eq!(
        set.job.as_deref(),
        Some("Review each PR, fix what you find and approve it.")
    );
    assert_eq!(
        set.does.as_deref(),
        Some("reviews each PR, fixes what it finds and approves it")
    );
    assert_eq!(
        (set.processor, set.pace, set.mode),
        (RailProcessor::Session, 1, RailMode::Brain)
    );
    assert_eq!(set.brain_id, None);
    assert!(f.board.wants_brain("p", &rail.id));
    assert_eq!((set.x, set.y), (rail.x, rail.y));
    assert!(setup.made.is_empty());
    assert_eq!(f.board.rail("p", &rail.id).as_ref(), Some(set));
    // The step: this rail as it was and as it is, and nothing else.
    assert_eq!(setup.change.rails, vec![(Some(rail.clone()), Some(set.clone()))]);
    assert!(setup.change.links.is_empty() && setup.change.frames.is_empty());
    let changed = f
        .events
        .take()
        .into_iter()
        .filter(|e| matches!(e, nodus_domain::Event::BoardChanged { .. }))
        .count();
    assert_eq!(changed, 1, "saved once");
    // RAIL-182: the step goes to the window as JSON.
    let json = serde_json::to_value(&setup).unwrap();
    assert_eq!(
        json["rail"]["does"],
        "reviews each PR, fixes what it finds and approves it"
    );
    assert!(json.get("failed").is_none());
    assert_eq!(serde_json::from_value::<RailSetUp>(json).unwrap(), setup);
}

#[tokio::test]
async fn rail_184_keeps_what_the_user_gave_or_changed_meanwhile() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let named = f
        .board
        .change_rail(
            "p",
            &rail.id,
            &RailPatch {
                name: Some("Checks".into()),
                ..RailPatch::default()
            },
        )
        .unwrap();
    // While the draft runs, the user sets the pace and a job.
    f.board
        .change_rail(
            "p",
            &rail.id,
            &RailPatch {
                pace: Some(4.0),
                job: Some("Run the checks.".into()),
                ..RailPatch::default()
            },
        )
        .unwrap();
    let draft = RailDraft {
        rail: drafted("Review", "Review it.", "reviews it", RailProcessor::None, 1, false),
        more: Vec::new(),
        arrows: Vec::new(),
    };
    let set = apply(&f, &named, &draft).unwrap().rail;
    assert_eq!(set.name, "Checks", "a name the user gave stays");
    assert_eq!((set.pace, set.job.as_deref()), (4, Some("Run the checks.")));
    assert_eq!(set.does, None, "never a `does` for a job it hasn't");
    assert_eq!(
        set.processor,
        RailProcessor::None,
        "what the user left takes the draft's"
    );
}

#[tokio::test]
async fn rail_184_sets_three_rails_up_with_arrows() {
    let f = Fixture::new();
    // The board has a Review already, and a Release a draft may name.
    let review = new_rail(&f, 0.0);
    f.board
        .change_rail(
            "p",
            &review.id,
            &RailPatch {
                name: Some("Review".into()),
                x: Some(-2000.0),
                ..RailPatch::default()
            },
        )
        .unwrap();
    let rail = new_rail(&f, 3000.0);
    assert_eq!(rail.name, "Rail");
    let setup = apply(&f, &rail, &three_rails()).unwrap();

    assert_eq!(setup.rail.name, "Build");
    let made: Vec<(&str, RailProcessor, u32, RailMode)> = setup
        .made
        .iter()
        .map(|r| (r.name.as_str(), r.processor, r.pace, r.mode))
        .collect();
    // A name that's taken gets the next number.
    assert_eq!(
        made,
        [
            ("Review 2", RailProcessor::Fresh, 2, RailMode::Brain),
            ("Merge", RailProcessor::Session, 1, RailMode::Simple),
        ]
    );
    let (second, third) = (&setup.made[0], &setup.made[1]);
    assert_eq!(second.does.as_deref(), Some("reviews each PR"));
    assert!(f.board.wants_brain("p", &second.id), "its brain is the core's to start");
    assert!(!f.board.wants_brain("p", &third.id));
    // In a row to its right, 64 apart, tops level, at a new rail's size.
    assert_eq!((second.x, second.y), (3000.0 + BoardRail::W + 64.0, 0.0));
    assert_eq!((third.x, third.y), (second.x + BoardRail::W + 64.0, 0.0));
    assert_eq!((third.w, third.h), (BoardRail::W, BoardRail::H));

    // Arrows by the names Claude gave the draft's rails: Build → Review 2
    // (its Review, not the board's), Review 2 → Merge as a copy.
    let snapshot = board(&f);
    let arrows: Vec<(String, String, Option<Transfer>)> = snapshot
        .links
        .iter()
        .map(|l| (l.from.node.clone().unwrap(), l.to.node.clone().unwrap(), l.transfer))
        .collect();
    assert_eq!(
        arrows,
        [
            (rail.id.clone(), second.id.clone(), Some(Transfer::Move)),
            (second.id.clone(), third.id.clone(), Some(Transfer::Copy)),
        ]
    );
    for l in &snapshot.links {
        assert_eq!((l.color, l.by.as_deref()), (InkColor::Graphite, None));
    }
    // The step: this rail changed, two rails and two links made.
    let change = &setup.change;
    assert_eq!(change.rails.len(), 3);
    assert!(change.rails.contains(&(Some(rail.clone()), Some(setup.rail.clone()))));
    assert!(change.rails.contains(&(None, Some(second.clone()))));
    assert_eq!(change.links.len(), 2);
    assert!(
        change
            .links
            .iter()
            .all(|(before, after)| before.is_none() && after.is_some())
    );
}

#[tokio::test]
async fn rail_184_names_the_boards_rails_in_arrows_and_doesnt_double_one() {
    let f = Fixture::new();
    let release = new_rail(&f, 0.0);
    f.board
        .change_rail(
            "p",
            &release.id,
            &RailPatch {
                name: Some("Release".into()),
                x: Some(-2000.0),
                ..RailPatch::default()
            },
        )
        .unwrap();
    let rail = new_rail(&f, 3000.0);
    f.board.save_links("p", &[link("old", &rail.id, &release.id)]);
    let draft = RailDraft {
        rail: drafted("Review", "Review it.", "reviews it", RailProcessor::Fresh, 2, false),
        more: Vec::new(),
        arrows: vec![arrow("Review", "release", Transfer::Copy)],
    };
    let setup = apply(&f, &rail, &draft).unwrap();
    let links = board(&f).links;
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!((links[0].id.as_str(), links[0].transfer), ("old", Some(Transfer::Copy)));
    assert_eq!(setup.change.links.len(), 1);
    assert_eq!(setup.change.links[0].1.as_ref().unwrap().transfer, Some(Transfer::Copy));
}

#[tokio::test]
async fn rail_184_puts_the_other_rails_in_its_frame() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    f.store.update(|s| {
        let frame = json!({ "id": "f", "name": "Ship", "color": "red", "x": 2960, "y": -40,
            "w": 400, "h": 560, "createdAt": 1 });
        s.board_mut("p")
            .sections
            .insert("f".into(), serde_json::from_value(frame).unwrap());
    });
    let setup = apply(&f, &rail, &three_rails()).unwrap();
    let frame = board(&f).sections.into_iter().find(|s| s.id == "f").unwrap();
    let outer = Rect {
        x: frame.x,
        y: frame.y,
        w: frame.w.unwrap(),
        h: frame.h.unwrap(),
    };
    assert!(outer.h > 560.0, "it grew to hold them: {outer:?}");
    for made in &setup.made {
        let r = made.rect();
        assert!(
            r.x >= outer.x && r.y >= outer.y && r.x + r.w <= outer.x + outer.w && r.y + r.h <= outer.y + outer.h,
            "{r:?} in {outer:?}"
        );
    }
    assert_eq!(setup.change.frames.len(), 1, "the grown frame is in the step");
}

#[tokio::test]
async fn rail_185_a_draft_that_doesnt_fit_leaves_the_board_as_it_was() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    // 49 rails, so a draft of three makes 51.
    for i in 1..49 {
        new_rail(&f, 3000.0 + f64::from(i) * 400.0);
    }
    let before = f.board_json();
    let err = apply(&f, &rail, &three_rails()).unwrap_err();
    assert_eq!(err, "A board holds at most 50 rails");
    assert_eq!(f.board_json(), before);

    // Too many links for its arrows.
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let other = new_rail(&f, 0.0);
    f.store.update(|s| {
        let board = s.board_mut("p");
        for i in 0..2000 {
            let id = format!("l{i}");
            board.links.insert(id.clone(), link(&id, &other.id, &rail.id));
        }
    });
    let before = f.board_json();
    let err = apply(&f, &rail, &three_rails()).unwrap_err();
    assert_eq!(
        err,
        "This board holds as many links as it can, so its rails can’t have arrows"
    );
    assert_eq!(f.board_json(), before);

    // The rail went while the draft ran.
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    f.board.remove_rail("p", &rail.id).unwrap();
    assert_eq!(apply(&f, &rail, &three_rails()).unwrap_err(), "That rail is gone");
}

#[tokio::test]
async fn rail_186_one_undo_takes_the_whole_draft_back_and_redo_makes_it_again() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let before = board(&f);
    let setup = apply(&f, &rail, &three_rails()).unwrap();
    // The core started the second rail's brain (RAIL-120): a session on
    // the board working for it, which the step holds.
    let second = setup.made[0].id.clone();
    f.put(node(B, json!({ "rail": second, "createdByApp": true })));
    f.store.update(|s| {
        s.board_mut("p").rails.get_mut(&second).unwrap().brain_id = Some(B.into());
    });
    let mut change = setup.change.clone();
    for (_, after) in &mut change.rails {
        if let Some(rail) = after.as_mut() {
            *rail = f.board.rail("p", &rail.id).unwrap();
        }
    }
    let mut history = BoardHistory::default();
    history.commit(None, change);

    // ⌘Z: the rail is as it was, the rails and arrows it made are gone,
    // and the brain went to the archive with its rail.
    let step = history.undo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    let after = board(&f);
    assert_eq!(after.rails, before.rails);
    assert!(after.links.is_empty());
    assert_eq!(f.board.rail("p", &rail.id).unwrap().name, "Rail");
    assert!(f.node(B).unwrap().archived);
    assert!(!history.can_undo());

    // ⇧⌘Z: made again, the same rails by id, with their arrows; the brain
    // is the core's to start again.
    let step = history.redo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    let again = board(&f);
    let names: Vec<&str> = again.rails.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Build", "Review", "Merge"]);
    let ids: Vec<&str> = again.rails.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, [rail.id.as_str(), second.as_str(), setup.made[1].id.as_str()]);
    assert_eq!(again.links.len(), 2);
    assert!(f.board.wants_brain("p", &second));
}

#[tokio::test]
async fn rail_186_undo_goes_field_by_field() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let setup = apply(&f, &rail, &three_rails()).unwrap();
    // Meanwhile the user renames the rail and moves it.
    f.board
        .change_rail(
            "p",
            &rail.id,
            &RailPatch {
                name: Some("Builders".into()),
                y: Some(300.0),
                ..RailPatch::default()
            },
        )
        .unwrap();
    let mut history = BoardHistory::default();
    history.commit(None, setup.change);
    let step = history.undo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    let back = f.board.rail("p", &rail.id).unwrap();
    assert_eq!(
        (back.name.as_str(), back.y),
        ("Builders", 300.0),
        "the user's changes stay"
    );
    assert_eq!((back.job, back.pace), (None, BoardRail::PACE), "the draft's go back");
}

#[tokio::test]
async fn rail_186_restore_puts_a_rail_back_once() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let err = f.board.restore_rail("p", &rail).unwrap_err().to_string();
    assert_eq!(err, "That rail is on the board already");
    f.board.remove_rail("p", &rail.id).unwrap();
    let back = f.board.restore_rail("p", &rail).unwrap();
    assert_eq!(back, rail);
    // A 51st is refused.
    let f = Fixture::new();
    for i in 0..50 {
        new_rail(&f, f64::from(i) * 400.0);
    }
    let err = f.board.restore_rail("p", &rail).unwrap_err().to_string();
    assert_eq!(err, "A board holds at most 50 rails");
}

#[tokio::test]
async fn rail_172_a_new_job_takes_does_away() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let patch = |job: Option<&str>, does: Option<&str>| RailPatch {
        job: job.map(str::to_owned),
        does: does.map(str::to_owned),
        ..RailPatch::default()
    };
    let set = f
        .board
        .change_rail(
            "p",
            &rail.id,
            &patch(Some("Review it."), Some(" reviews it \n and more")),
        )
        .unwrap();
    assert_eq!(set.does.as_deref(), Some("reviews it"));
    // Saving the same job keeps it; another takes it away (RAIL-031's dialog).
    let same = f
        .board
        .change_rail("p", &rail.id, &patch(Some("Review it."), None))
        .unwrap();
    assert_eq!(same.does.as_deref(), Some("reviews it"));
    let other = f
        .board
        .change_rail("p", &rail.id, &patch(Some("Merge it."), None))
        .unwrap();
    assert_eq!(other.does, None);
}

#[tokio::test]
async fn rail_186_a_rail_the_draft_made_stays_once_its_at_work() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let setup = apply(&f, &rail, &three_rails()).unwrap();
    let merge = setup.made[1].clone();
    f.board
        .add_ticket("p", &merge.id, &nodus_board::rails::NewTicket::from_you("Merge #12"))
        .unwrap();
    let mut history = BoardHistory::default();
    history.commit(None, setup.change);
    let step = history.undo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    let names: Vec<String> = board(&f).rails.into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["Rail", "Merge"], "Merge has a ticket, so it stays");
}

/// 28 CHECK-083: a draft gives the rail it sets up its checks when it has
/// none, and the rails it makes theirs, with new ids; a rail that has
/// checks, or got some meanwhile, keeps its own. ⌘Z takes them back with
/// the rest of the step, and ⇧⌘Z brings them again.
#[tokio::test]
async fn check_083_a_draft_gives_rails_their_checks() {
    let f = Fixture::new();
    let rail = new_rail(&f, 3000.0);
    let mut draft = three_rails();
    draft.rail.checks = Some(drafted_checks(&["npm run lint", "npm test", "npm test"], true));
    draft.more[1].checks = Some(drafted_checks(&["npm run release:check"], false));
    let setup = apply(&f, &rail, &draft).unwrap();
    let checks = setup.rail.checks.clone().expect("Build's checks");
    let lines: Vec<&str> = checks.list.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(lines, ["npm run lint", "npm test"]);
    assert!(checks.list.iter().all(|c| c.id.len() == 8), "{checks:?}");
    assert_ne!(checks.list[0].id, checks.list[1].id);
    assert_eq!(
        (checks.before.as_deref(), checks.ci, checks.from.as_deref()),
        (Some("npm ci"), true, Some("package.json"))
    );
    // CHECK-141: they're Claude's, so its commands and Before line wait.
    assert!(checks.before_waiting && checks.list.iter().all(|c| c.waiting));
    // Review has none; Merge has its own.
    assert_eq!(setup.made[0].checks, None);
    let merge = setup.made[1].checks.as_ref().unwrap();
    assert_eq!(merge.list[0].text, "npm run release:check");
    assert!(merge.list[0].waiting);
    assert!(
        setup
            .change
            .rails
            .contains(&(Some(rail.clone()), Some(setup.rail.clone())))
    );

    // ⌘Z: no checks; ⇧⌘Z: the same ones, ids and all.
    let mut history = BoardHistory::default();
    history.commit(None, setup.change.clone());
    let step = history.undo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    assert_eq!(f.board.rail("p", &rail.id).unwrap().checks, None);
    let step = history.redo(&[]).unwrap();
    put(&f, &settle_step(&step.change, &board(&f)));
    assert_eq!(f.board.rail("p", &rail.id).unwrap().checks, Some(checks.clone()));

    // A rail that has checks keeps them.
    let kept = f.board.rail("p", &rail.id).unwrap();
    let mut again = three_rails();
    again.more.clear();
    again.rail.checks = Some(drafted_checks(&["make test"], false));
    let setup = apply(&f, &kept, &again).unwrap();
    assert_eq!(setup.rail.checks, Some(checks));

    // So does one that got checks while the draft ran.
    let other = new_rail(&f, 6000.0);
    let patch: RailPatch = serde_json::from_value(json!({
        "checks": { "list": [{ "id": "", "kind": "command", "text": "cargo test" }] }
    }))
    .unwrap();
    f.board.change_rail("p", &other.id, &patch).unwrap();
    let setup = apply(&f, &other, &again).unwrap();
    let lines: Vec<String> = setup.rail.checks.unwrap().list.into_iter().map(|c| c.text).collect();
    assert_eq!(lines, ["cargo test"]);
}
