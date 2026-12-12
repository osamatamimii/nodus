//! A rail's checks on the board (spec 28, parts A, B and D): set through
//! `rails:change` as a step for ⌘Z, a ticket `checking` once its session
//! reports it done, what that changes for its rail and its moves, and how
//! a run ends: done, a failed try with what failed, or the user's.
//! Claude's checks applied with what the user changed meanwhile, and a
//! run's commands after Claude fixed the setup (part D).

#![allow(clippy::needless_pass_by_value)]

mod common;

use common::*;
use nodus_board::geometry::Point;
use nodus_board::rails::checks::{
    self, BEFORE_FAILED, CheckPlan, Fixed, NOT_AFTER_CHECKS, Restart, RunEnded, checking_line, fix_steps, fixed_before,
    named_steps,
};
use nodus_board::rails::order::{self, Tickets};
use nodus_board::rails::setup::rail_patch;
use nodus_board::rails::text::{TryFailure, checks_section};
use nodus_board::rails::{BEING_CHECKED, NewTicket, RailPatch};
use nodus_domain::{
    BoardRail, BoardTicket, CheckEnd, CheckKind, CheckPass, CheckState, CheckStepKind, CiJob, CiPr, CiState, CiWait,
    PassKind, RailCheck, RailChecks, RailProcessor, TicketStatus,
};
use serde_json::json;

fn err<T: std::fmt::Debug>(result: Result<T, nodus_board::BoardError>) -> String {
    result.unwrap_err().to_string()
}

/// A rail at pace 1 whose checks are `npm ci`, then `cargo fmt --check`
/// and `cargo test`.
fn checked_rail(f: &Fixture) -> BoardRail {
    let rail = f
        .board
        .create_rail("p", Some(Point { x: 3000.0, y: 0.0 }), None)
        .unwrap();
    let patch: RailPatch = serde_json::from_value(json!({
        "pace": 1,
        "checks": {
            "list": [
                { "id": "", "kind": "command", "text": "cargo fmt --check" },
                { "id": "", "kind": "command", "text": "cargo test" }
            ],
            "before": "npm ci"
        }
    }))
    .unwrap();
    f.board.change_rail("p", &rail.id, &patch).unwrap()
}

/// A ticket on `rail_id` whose fresh session `session` is working on it,
/// having reported it done.
fn reported(f: &Fixture, rail_id: &str, brief: &str, session: &str) -> BoardTicket {
    let t = f.board.add_ticket("p", rail_id, &NewTicket::from_you(brief)).unwrap();
    f.put(node(
        session,
        json!({ "rail": rail_id, "ticket": t.id, "createdByApp": true }),
    ));
    f.store.update(|s| {
        let ticket = s.board_mut("p").tickets.get_mut(&t.id).unwrap();
        ticket.status = TicketStatus::Working;
        ticket.tries = 1;
        ticket.sessions = vec![session.into()];
        ticket.report = Some(nodus_domain::TicketReport {
            at: 1.0,
            done: true,
            summary: "Built it.".into(),
            checks: Vec::new(),
            prs: vec!["https://github.com/a/b/pull/9".into()],
            send_to: None,
        });
    });
    f.board.ticket("p", &t.id).unwrap()
}

/// Every step of a ticket's run set to `state`, as the core would.
fn every_step(f: &Fixture, ticket_id: &str, at: f64, before: CheckState, steps: &[CheckState]) {
    let run = f.board.ticket("p", ticket_id).unwrap().check_run.unwrap();
    if let Some(mut step) = run.before.clone() {
        step.state = before;
        assert!(f.board.check_step("p", ticket_id, at, &step));
    }
    for (step, state) in run.steps.iter().zip(steps) {
        let mut step = step.clone();
        step.state = *state;
        if *state == CheckState::Failed {
            step.exit = Some(1);
            step.ms = Some(2000.0);
            step.tail = Some("Diff in src/lib.rs".into());
        }
        assert!(f.board.check_step("p", ticket_id, at, &step));
    }
}

#[tokio::test]
async fn check_007_rails_change_sets_a_rails_checks_as_a_step_for_undo() {
    let f = Fixture::new();
    let after = checked_rail(&f);
    let before = BoardRail {
        checks: None,
        ..after.clone()
    };
    let checks = after.checks.clone().unwrap();
    assert_eq!(checks.before.as_deref(), Some("npm ci"));
    let texts: Vec<&str> = checks.list.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, ["cargo fmt --check", "cargo test"]);
    assert!(checks.list.iter().all(|c| c.id.len() == 8), "new lines get ids");
    // RAIL-186: ⌘Z's patch carries the checks; it takes them away as null…
    let undo = rail_patch(&after, &before);
    assert_eq!(undo.checks, Some(None));
    assert_eq!(
        serde_json::to_value(&undo).unwrap()["checks"],
        serde_json::Value::Null,
        "sent as null"
    );
    let undone = f.board.change_rail("p", &after.id, &undo).unwrap();
    assert_eq!(undone.checks, None);
    // …and ⇧⌘Z brings them back with the same ids.
    let redo = rail_patch(&undone, &after);
    let redone = f.board.change_rail("p", &after.id, &redo).unwrap();
    assert_eq!(redone.checks, after.checks);
    // A tick off keeps the line and its id (CHECK-103's patch).
    let mut ticked = checks.clone();
    ticked.list[0].off = true;
    let patch = RailPatch {
        checks: Some(Some(ticked)),
        ..RailPatch::default()
    };
    let changed = f.board.change_rail("p", &after.id, &patch).unwrap();
    let line = &changed.checks.as_ref().unwrap().list[0];
    assert_eq!((line.id.as_str(), line.off), (checks.list[0].id.as_str(), true));
    // More than 20 is refused, and the rail stays as it was.
    let many = RailChecks {
        list: (0..21)
            .map(|i| RailCheck::new("", CheckKind::Command, &format!("echo {i}")))
            .collect(),
        ..RailChecks::default()
    };
    let patch = RailPatch {
        checks: Some(Some(many)),
        ..RailPatch::default()
    };
    assert_eq!(
        err(f.board.change_rail("p", &after.id, &patch)),
        "A rail holds at most 20 checks"
    );
    assert_eq!(f.board.rail("p", &after.id).unwrap().checks, changed.checks);
}

#[tokio::test]
async fn check_010_check_011_a_reported_ticket_is_checking_and_frees_its_place() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let next = f
        .board
        .add_ticket("p", &rail.id, &NewTicket::from_you("Import"))
        .unwrap();
    let run = f.board.start_checking("p", &t.id).unwrap();
    let checking = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((checking.status, checking.tries), (TicketStatus::Checking, 1));
    assert!(checking.report.is_some(), "its report stays");
    assert_eq!(checking.check_run.as_ref(), Some(&run));
    assert_eq!(run.before.as_ref().unwrap().state, CheckState::Pending);
    let steps: Vec<(&str, CheckStepKind)> = run.steps.iter().map(|s| (s.label.as_str(), s.kind)).collect();
    assert_eq!(
        steps,
        [
            ("cargo fmt", CheckStepKind::Command),
            ("cargo test", CheckStepKind::Command)
        ]
    );
    // RAIL-066: a fresh rail's session is stopped meanwhile.
    assert!(f.sessions.log().contains(&format!("stop:{A}")));
    // RAIL-052: it takes no place, so the rail starts its next ticket;
    // RAIL-050: it isn't done, so what needs it waits.
    f.store.read(|s| {
        let b = s.board("p").unwrap();
        let tickets = Tickets::new(b.tickets.values());
        let rail = b.rails.get(&rail.id).unwrap();
        let ready: Vec<&str> = order::to_start(&tickets, rail, false)
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ready, [next.id.as_str()]);
        assert!(!order::need_met(&tickets, &t.id, &rail.id));
        assert!(!order::takes_a_place(b.tickets.get(&t.id).unwrap()));
    });
    // It can't be moved while it's checked.
    let other = f.board.create_rail("p", None, None).unwrap();
    assert_eq!(err(f.board.move_ticket("p", &t.id, &other.id)), BEING_CHECKED);
    assert_eq!(
        err(f.board.ticket_to_board("p", &t.id, Point { x: 0.0, y: 0.0 })),
        BEING_CHECKED
    );
    // A rail that checks nothing leaves a ticket as it was, to be done.
    let plain = f.board.create_rail("p", None, None).unwrap();
    let u = reported(&f, &plain.id, "Docs", B);
    assert_eq!(f.board.start_checking("p", &u.id), None);
    assert_eq!(f.board.ticket("p", &u.id).unwrap().status, TicketStatus::Working);
    // A `none` rail never checks.
    let none = f
        .board
        .change_rail(
            "p",
            &plain.id,
            &RailPatch {
                processor: Some(RailProcessor::None),
                checks: rail.checks.clone().map(Some),
                ..RailPatch::default()
            },
        )
        .unwrap();
    assert!(none.checks.is_some());
    assert_eq!(f.board.start_checking("p", &u.id), None);
}

#[tokio::test]
async fn check_010_a_rails_one_session_goes_on_to_its_next_ticket() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let rail = f
        .board
        .change_rail(
            "p",
            &rail.id,
            &RailPatch {
                processor: Some(RailProcessor::Session),
                ..RailPatch::default()
            },
        )
        .unwrap();
    let t = reported(&f, &rail.id, "Export", A);
    f.store
        .update(|s| s.board_mut("p").rails.get_mut(&rail.id).unwrap().session_id = Some(A.into()));
    f.board.start_checking("p", &t.id).unwrap();
    assert_eq!(f.node(A).unwrap().ticket(), None, "it let go of the ticket");
    assert!(!f.sessions.log().contains(&format!("stop:{A}")), "and goes on");
}

#[tokio::test]
async fn check_016_check_023_a_passing_run_makes_it_done_with_its_passes() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    f.board.set_start_commit("p", &t.id, "c0");
    f.board.set_start_commit("p", &t.id, "later");
    assert_eq!(
        f.board.ticket("p", &t.id).unwrap().start_commit.as_deref(),
        Some("c0"),
        "kept"
    );
    f.store.update(|s| {
        s.board_mut("p").tickets.get_mut(&t.id).unwrap().passes = vec![CheckPass {
            commit: "c1".into(),
            kind: PassKind::Command,
            text: "cargo fmt --check".into(),
            rail: rail.id.clone(),
        }];
    });
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    let run = f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    assert_eq!(run.commit.as_deref(), Some("c1"));
    assert_eq!(run.steps[0].state, CheckState::Passed, "reused");
    assert_eq!(run.steps[0].from.as_deref(), Some("Rail"));
    // A step of another run, or a ticket no longer on it, is turned away.
    let step = run.steps[1].clone();
    assert!(!f.board.check_step("p", &t.id, at + 1.0, &step));
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Passed, CheckState::Passed],
    );
    assert_eq!(f.board.end_check_run("p", &t.id, at), Some(RunEnded::Passed));
    let done = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(done.status, TicketStatus::Done);
    assert_eq!(done.passed, std::slice::from_ref(&rail.id));
    assert_eq!(done.results.summary.as_deref(), Some("Built it."));
    let run = done.check_run.as_ref().unwrap();
    assert_eq!((run.end, run.ended_at), (Some(CheckEnd::Passed), Some(NOW)));
    // What ran and passed joins its passes; what it reused is there already.
    let passes: Vec<(&str, &str)> = done
        .passes
        .iter()
        .map(|p| (p.commit.as_str(), p.text.as_str()))
        .collect();
    assert_eq!(passes, [("c1", "cargo fmt --check"), ("c1", "cargo test")]);
    // Over, a second end does nothing.
    assert_eq!(f.board.end_check_run("p", &t.id, at), None);
    // CHECK-006: moved on, it loses its run and start commit, and keeps its passes.
    let next = f.board.create_rail("p", None, None).unwrap();
    let moved = f.board.move_ticket("p", &t.id, &next.id).unwrap();
    assert_eq!((moved.check_run, moved.start_commit), (None, None));
    assert_eq!(moved.passes.len(), 2);
}

#[tokio::test]
async fn check_022_a_failing_run_is_a_failed_try_told_what_failed() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Failed, CheckState::Passed],
    );
    let failure = TryFailure::RailChecks(vec!["cargo fmt".into()]);
    assert_eq!(
        f.board.end_check_run("p", &t.id, at),
        Some(RunEnded::Failed(failure.clone()))
    );
    assert_eq!(failure.for_user(), "Checks failed: cargo fmt");
    // RAIL-081: its second try, in its session, with the command's output.
    let retry = f.board.retry_after_failure("p", &t.id, &failure).unwrap();
    assert_eq!(retry.session_id, A);
    assert_eq!(
        retry.prompt,
        "[Nodus] T-1 isn’t finished: the rail’s checks failed: cargo fmt. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
         `cargo fmt --check` failed with exit code 1 after 2s. Its last lines:\n```\nDiff in src/lib.rs\n```"
    );
    let again = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((again.status, again.tries), (TicketStatus::Working, 2));
    // Its passes take nothing from a run that failed.
    assert!(again.passes.is_empty());
}

#[tokio::test]
async fn check_021_check_025_checks_that_couldnt_run_are_the_users_and_run_again() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    assert_eq!(err(f.board.check_again("p", &t.id)), NOT_AFTER_CHECKS);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Failed,
        &[CheckState::CouldntRun, CheckState::CouldntRun],
    );
    let ended = f.board.end_check_run("p", &t.id, at).unwrap();
    let reason = format!("Checks couldn’t run: {BEFORE_FAILED}");
    assert_eq!(ended, RunEnded::NeedsYou(reason.clone()));
    assert_eq!(TryFailure::from_reason(&reason), None, "no try spent");
    f.board.ticket_needs_you("p", &t.id, &reason);
    let needs = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((needs.status, needs.tries), (TicketStatus::NeedsYou, 1));
    // CHECK-025: Check again runs them anew, its tries as they are.
    let again = f.board.check_again("p", &t.id).unwrap();
    assert_eq!(
        (again.status, again.tries, again.reason),
        (TicketStatus::Checking, 1, None)
    );
    let run = again.check_run.unwrap();
    assert!(run.end.is_none() && run.steps.iter().all(|s| s.state == CheckState::Pending));
    assert_eq!(err(f.board.check_again("p", &t.id)), NOT_AFTER_CHECKS, "it's checking");
    assert_eq!(err(f.board.check_again("p", "gone")), "That ticket is gone");
    // CHECK-026: a checking ticket with no run under way starts anew.
    let restart = f.board.restart_checks("p", &t.id).unwrap();
    let Restart::Run(at) = restart else {
        panic!("{restart:?}")
    };
    assert_eq!(f.board.ticket("p", &t.id).unwrap().check_run.unwrap().at, at);
    assert_eq!(f.board.checking_tickets("p"), [(t.id.clone(), Some(at))]);
    // CHECK-011: Mark done stops its checks and makes it done with its report.
    let done = f.board.mark_done("p", &t.id).unwrap();
    assert_eq!(
        (done.status, done.results.summary.as_deref()),
        (TicketStatus::Done, Some("Built it."))
    );
    assert!(f.board.checking_tickets("p").is_empty());
    assert_eq!(f.board.end_check_run("p", &t.id, at), None, "its run is over");
}

/// A rail at pace 1 that waits for CI and runs `cargo test`.
fn ci_rail(f: &Fixture) -> BoardRail {
    let rail = f.board.create_rail("p", None, None).unwrap();
    let patch: RailPatch = serde_json::from_value(json!({
        "pace": 1,
        "checks": { "list": [{ "id": "", "kind": "command", "text": "cargo test" }], "ci": true }
    }))
    .unwrap();
    f.board.change_rail("p", &rail.id, &patch).unwrap()
}

/// CI on PR #9 as the core saw it: `state`, its one job `test` in
/// `job_state` with `tail`.
fn ci_on_9(state: CiState, job_state: CheckState, tail: Option<&str>) -> CiWait {
    CiWait {
        state,
        prs: vec![CiPr {
            url: "https://github.com/a/b/pull/9".into(),
            number: 9,
            commit: Some("c1".into()),
            jobs: vec![CiJob {
                name: "test".into(),
                state: job_state,
                ms: Some(61_000.0),
                url: Some("https://github.com/a/b/actions/runs/1/job/2".into()),
                run: Some(1),
                job: Some(2),
                reran: true,
                tail: tail.map(str::to_owned),
            }],
        }],
        ..CiWait::pending(NOW)
    }
}

#[tokio::test]
async fn check_040_a_tickets_pull_requests_and_its_wait_for_ci() {
    let f = Fixture::new();
    let rail = ci_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    // RAIL-065's pull requests: the report's, the results', the cards', once each.
    f.store.update(|s| {
        let board = s.board_mut("p");
        board.tickets.get_mut(&t.id).unwrap().results.prs = vec![
            "https://github.com/a/b/pull/9".into(),
            "https://github.com/a/b/pull/3".into(),
        ];
        let card = board.nodes.get_mut(A).unwrap();
        card.set_prs(&[
            nodus_domain::CardPr::found("https://github.com/a/b/pull/3").unwrap(),
            nodus_domain::CardPr::found("https://github.com/a/b/pull/12").unwrap(),
        ]);
    });
    assert_eq!(
        f.board.ticket_prs("p", &t.id),
        [
            "https://github.com/a/b/pull/9",
            "https://github.com/a/b/pull/3",
            "https://github.com/a/b/pull/12"
        ]
    );
    assert!(f.board.ticket_prs("p", "gone").is_empty());
    // CHECK-006: its run waits for CI, kept as the core sees it.
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    let run = f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    assert_eq!(run.ci, Some(CiWait::pending(NOW)));
    let pending = ci_on_9(CiState::Pending, CheckState::Running, None);
    assert!(f.board.ci_wait("p", &t.id, at, &pending));
    assert!(!f.board.ci_wait("p", &t.id, at + 1.0, &pending), "another run's");
    let kept = f.board.ticket("p", &t.id).unwrap().check_run.unwrap().ci.unwrap();
    assert_eq!(kept, pending);
    // CHECK-023, CHECK-050: once it passed with the commands, it's done and
    // CI's pass is kept on the commit.
    every_step(&f, &t.id, at, CheckState::Passed, &[CheckState::Passed]);
    let passed = ci_on_9(CiState::Passed, CheckState::Passed, None);
    assert!(f.board.ci_wait("p", &t.id, at, &passed));
    assert_eq!(f.board.end_check_run("p", &t.id, at), Some(RunEnded::Passed));
    let done = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(done.status, TicketStatus::Done);
    let passes: Vec<(&str, PassKind)> = done.passes.iter().map(|p| (p.text.as_str(), p.kind)).collect();
    assert_eq!(passes, [("cargo test", PassKind::Command), ("", PassKind::Ci)]);
    assert!(!f.board.ci_wait("p", &t.id, at, &passed), "its run is over");
}

#[tokio::test]
async fn check_022_check_047_ci_that_failed_is_a_failed_try_with_its_job() {
    let f = Fixture::new();
    let rail = ci_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(&f, &t.id, at, CheckState::Passed, &[CheckState::Passed]);
    let failed = ci_on_9(CiState::Failed, CheckState::Failed, Some("test export ... FAILED"));
    assert!(f.board.ci_wait("p", &t.id, at, &failed));
    let failure = TryFailure::RailChecks(vec!["CI on #9".into()]);
    assert_eq!(
        f.board.end_check_run("p", &t.id, at),
        Some(RunEnded::Failed(failure.clone()))
    );
    assert_eq!(failure.for_user(), "Checks failed: CI on #9");
    let retry = f.board.retry_after_failure("p", &t.id, &failure).unwrap();
    assert_eq!(
        retry.prompt,
        "[Nodus] T-1 isn’t finished: the rail’s checks failed: CI on #9. Have one more go: fix what failed, run the rail’s checks again, check each “done when” again, then call finish_ticket.\n\n\
         CI on #9 failed: test (https://github.com/a/b/actions/runs/1/job/2). Its last lines:\n```\ntest export ... FAILED\n```"
    );
    assert!(f.board.ticket("p", &t.id).unwrap().passes.is_empty());
}

#[tokio::test]
async fn check_046_check_025_ci_that_took_too_long_needs_you_and_is_checked_again() {
    let f = Fixture::new();
    let rail = ci_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(&f, &t.id, at, CheckState::Passed, &[CheckState::Passed]);
    let slow = ci_on_9(CiState::TooLong, CheckState::Running, None);
    assert!(f.board.ci_wait("p", &t.id, at, &slow));
    let reason = "CI on #9 took over 60 minutes".to_owned();
    assert_eq!(
        f.board.end_check_run("p", &t.id, at),
        Some(RunEnded::NeedsYou(reason.clone()))
    );
    assert_eq!(TryFailure::from_reason(&reason), None, "no try spent");
    f.board.ticket_needs_you("p", &t.id, &reason);
    let needs = f.board.ticket("p", &t.id).unwrap();
    assert_eq!((needs.status, needs.tries), (TicketStatus::NeedsYou, 1));
    assert_eq!(needs.check_run.unwrap().end, Some(CheckEnd::CiTooLong));
    // CHECK-025: Check again waits anew.
    let again = f.board.check_again("p", &t.id).unwrap();
    assert_eq!((again.status, again.tries), (TicketStatus::Checking, 1));
    assert_eq!(again.check_run.unwrap().ci, Some(CiWait::pending(NOW)));
    // A ticket needing the user for something else isn't checked again.
    let run = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    every_step(&f, &t.id, run.at, CheckState::Passed, &[CheckState::Passed]);
    assert!(f.board.ci_wait("p", &t.id, run.at, &slow));
    f.board.end_check_run("p", &t.id, run.at).unwrap();
    f.board.ticket_needs_you("p", &t.id, "Its session is waiting for you");
    assert_eq!(err(f.board.check_again("p", &t.id)), NOT_AFTER_CHECKS);
}

#[tokio::test]
async fn check_026_a_checking_ticket_whose_rail_checks_nothing_now_is_done() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    f.board.start_checking("p", &t.id).unwrap();
    let patch = RailPatch {
        checks: Some(None),
        ..RailPatch::default()
    };
    f.board.change_rail("p", &rail.id, &patch).unwrap();
    assert_eq!(f.board.restart_checks("p", &t.id), Some(Restart::Done));
    assert_eq!(f.board.ticket("p", &t.id).unwrap().status, TicketStatus::Done);
}

#[tokio::test]
async fn check_036_create_rail_takes_checks_and_list_rails_gives_them() {
    let f = Fixture::new();
    f.put(node(A, json!({ "x": 0, "y": 0, "createdByApp": true })));
    let made = f
        .board
        .create_rail_from(
            "p",
            A,
            &json!({
                "name": "Building",
                "checks": { "before": " npm ci ", "commands": ["npm run lint", " ", "npm test", "npm test"] }
            }),
        )
        .unwrap();
    // CHECK-145: they're Claude's, so they wait for the user.
    assert_eq!(
        made.answer["checks"],
        json!({ "before": "npm ci", "commands": ["npm run lint", "npm test"], "waiting_for_the_user": true })
    );
    let rail = f.board.rail("p", &made.rail_id).unwrap();
    assert_eq!(rail.checks.as_ref().unwrap().list.len(), 2);
    let listed = f.board.list_rails("p");
    assert_eq!(
        listed["rails"][0]["checks"]["commands"],
        json!(["npm run lint", "npm test"])
    );
    for (args, said) in [
        (json!({ "name": "A", "checks": "npm test" }), "checks must be"),
        (
            json!({ "name": "B", "checks": { "commands": "npm test" } }),
            "checks.commands must be",
        ),
        (
            json!({ "name": "C", "checks": { "commands": [1] } }),
            "checks.commands must be",
        ),
        (
            json!({ "name": "D", "checks": { "before": 1 } }),
            "checks.before must be",
        ),
    ] {
        let why = f.board.create_rail_from("p", A, &args).unwrap_err();
        assert!(why.starts_with(said), "{why}");
    }
    // No commands is no checks.
    let bare = f
        .board
        .create_rail_from("p", A, &json!({ "name": "Review", "checks": { "before": "npm ci" } }))
        .unwrap();
    assert!(bare.answer.get("checks").is_none());
}

/// A line of Claude's checks, with no id.
fn claudes(kind: CheckKind, text: &str) -> RailCheck {
    RailCheck::new("", kind, text)
}

/// 28 CHECK-087: Claude's checks land at once as one step, line by line
/// with what the user changed while Claude worked: a line ticked off
/// stays off and keeps its id, a line the user took away stays away, one
/// they added stays, and so does CI they turned on; the rest is Claude's.
#[tokio::test]
async fn check_087_claudes_checks_keep_what_the_user_changed_meanwhile() {
    let f = Fixture::new();
    let rail = f
        .board
        .create_rail("p", Some(Point { x: 3000.0, y: 0.0 }), None)
        .unwrap();
    let patch =
        |checks: serde_json::Value| -> RailPatch { serde_json::from_value(json!({ "checks": checks })).unwrap() };
    let was = f
        .board
        .change_rail(
            "p",
            &rail.id,
            &patch(json!({ "before": "npm ci", "list": [
                { "id": "", "kind": "command", "text": "cargo fmt --check" },
                { "id": "", "kind": "command", "text": "make lint" },
                { "id": "", "kind": "command", "text": "cargo test" }
            ] })),
        )
        .unwrap();
    let was_checks = was.checks.clone().unwrap();
    let (fmt, test) = (&was_checks.list[0], &was_checks.list[2]);
    // Meanwhile: fmt ticked off, make lint gone, cargo doc added, CI on.
    let mut meanwhile = was_checks.clone();
    meanwhile.list[0].off = true;
    meanwhile.list.remove(1);
    meanwhile.list.push(RailCheck::new("", CheckKind::Command, "cargo doc"));
    meanwhile.ci = true;
    let now = f
        .board
        .change_rail(
            "p",
            &rail.id,
            &RailPatch {
                checks: Some(Some(meanwhile)),
                ..RailPatch::default()
            },
        )
        .unwrap();
    f.events.take();
    let mut careful = claudes(CheckKind::Agent, "The PR shows the change in light and dark");
    careful.careful = true;
    let claude = RailChecks {
        list: vec![
            claudes(CheckKind::Command, "cargo test"),
            claudes(CheckKind::Command, "cargo clippy -- -D warnings"),
            claudes(CheckKind::Command, "make lint"),
            claudes(CheckKind::Command, "cargo fmt --check"),
            careful,
        ],
        before: Some("npm ci && docker compose up -d".into()),
        ci: false,
        from: Some(".github/workflows/ci.yml".into()),
        ..RailChecks::default()
    };
    let set = f
        .board
        .set_rail_checks("p", &rail.id, was.checks.as_ref(), &claude, None)
        .unwrap();
    let checks = set.rail.checks.clone().unwrap();
    let lines: Vec<(&str, bool)> = checks.list.iter().map(|c| (c.text.as_str(), c.off)).collect();
    assert_eq!(
        lines,
        [
            ("cargo test", false),
            ("cargo clippy -- -D warnings", false),
            ("cargo fmt --check", true),
            ("The PR shows the change in light and dark", false),
            ("cargo doc", false),
        ]
    );
    assert_eq!(checks.list[0].id, test.id, "a line keeps its id");
    assert_eq!(checks.list[2].id, fmt.id);
    assert!(checks.list[1].id.len() == 8 && checks.list[3].careful);
    assert_eq!(
        (checks.before.as_deref(), checks.ci, checks.from.as_deref()),
        (
            Some("npm ci && docker compose up -d"),
            true,
            Some(".github/workflows/ci.yml")
        )
    );
    // One step: the rail as it was and is; saved once.
    assert_eq!(set.change.rails, vec![(Some(now.clone()), Some(set.rail.clone()))]);
    let saved = f
        .events
        .take()
        .into_iter()
        .filter(|e| matches!(e, nodus_domain::Event::BoardChanged { .. }))
        .count();
    assert_eq!(saved, 1);
    // ⌘Z puts the rail's checks back as they were, ids and all.
    let undone = f
        .board
        .change_rail("p", &rail.id, &rail_patch(&set.rail, &now))
        .unwrap();
    assert_eq!(undone.checks, now.checks);

    // The same answer again changes nothing, and is no step.
    let rail_now = f.board.rail("p", &rail.id).unwrap();
    let again = f
        .board
        .set_rail_checks(
            "p",
            &rail.id,
            rail_now.checks.as_ref(),
            rail_now.checks.as_ref().unwrap(),
            None,
        )
        .unwrap();
    assert!(again.change.is_empty());
    // An answer with nothing removes them all (CHECK-086).
    let none = f
        .board
        .set_rail_checks("p", &rail.id, rail_now.checks.as_ref(), &RailChecks::default(), None)
        .unwrap();
    assert_eq!(none.rail.checks, None);
    assert_eq!(none.change.rails.len(), 1);
    // More than 20, or a rail that's gone, leaves it as it was.
    let many = RailChecks {
        list: (0..21)
            .map(|i| claudes(CheckKind::Command, &format!("echo {i}")))
            .collect(),
        ..RailChecks::default()
    };
    assert_eq!(
        err(f.board.set_rail_checks("p", &rail.id, None, &many, None)),
        "A rail holds at most 20 checks"
    );
    assert_eq!(f.board.rail("p", &rail.id).unwrap().checks, None);
    assert_eq!(
        err(f.board.set_rail_checks("p", "gone", None, &claude, None)),
        "That rail is gone"
    );
    // RAIL-180's line and the rail's arrows, for Claude's prompt.
    let asked = f.board.checks_context("p", &rail.id).unwrap();
    assert_eq!(
        asked.line,
        "- Rail: a fresh session for each ticket, 2 at a time, simple."
    );
    assert!(asked.from.is_empty() && asked.to.is_empty());
}

/// 28 CHECK-088: what the setup's fix hears of a run, the commands Claude
/// names, and the run after the fix: a new Before line and the commands it
/// was for, and those that couldn't run, pending again; or, with no new
/// line, those it names couldn't run.
#[tokio::test]
async fn check_088_a_run_after_claude_fixed_its_setup() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Passed, CheckState::Passed],
    );
    let run = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    assert!(fix_steps(&run).is_empty(), "nothing to fix");
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Failed, CheckState::CouldntRun],
    );
    let run = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    let heard: Vec<&str> = fix_steps(&run).iter().map(|s| s.label.as_str()).collect();
    assert_eq!(heard, ["cargo fmt", "cargo test"]);
    // Claude names a command by its label or its line; others aren't it.
    let named = named_steps(&run, &["cargo test".into(), "npm ci".into()]);
    assert_eq!(named, [run.steps[1].id.clone()]);
    assert_eq!(
        named_steps(&run, &["cargo fmt --check".into()]),
        [run.steps[0].id.clone()]
    );

    // Fixing: the card says so (CHECK-111); then the run goes on.
    assert!(f.board.check_fixing("p", &t.id, at));
    assert!(f.board.ticket("p", &t.id).unwrap().check_run.unwrap().fixing);
    let before = fixed_before("npm ci && docker compose up -d", "Postgres wasn’t running.");
    let again = f
        .board
        .setup_fixed(
            "p",
            &t.id,
            at,
            &Fixed::Again {
                before: Some(before.clone()),
                steps: Vec::new(),
            },
        )
        .unwrap();
    assert!(!again.fixing);
    assert_eq!(again.before.as_ref(), Some(&before));
    assert_eq!(before.reason.as_deref(), Some("Postgres wasn’t running."));
    // cargo fmt failed and wasn't named, so it keeps its result; cargo
    // test couldn't run, so it runs again.
    let states: Vec<CheckState> = again.steps.iter().map(|s| s.state).collect();
    assert_eq!(states, [CheckState::Failed, CheckState::Pending]);
    assert!(again.steps[1].tail.is_none() && again.steps[1].exit.is_none());

    // With no new line, the commands it names couldn't run.
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Failed, CheckState::Passed],
    );
    let run = f
        .board
        .setup_fixed("p", &t.id, at, &Fixed::CouldntRun(vec![t_step(&f, &t.id, 0)]))
        .unwrap();
    assert_eq!(run.steps[0].state, CheckState::CouldntRun);
    assert_eq!(
        run.steps[0].tail.as_deref(),
        Some("Diff in src/lib.rs"),
        "its output stays"
    );
    assert_eq!(
        f.board.setup_fixed("p", &t.id, at + 1.0, &Fixed::Nothing),
        None,
        "another run"
    );
}

/// The id of the `i`th step of a ticket's run.
fn t_step(f: &Fixture, ticket_id: &str, i: usize) -> String {
    f.board.ticket("p", ticket_id).unwrap().check_run.unwrap().steps[i]
        .id
        .clone()
}

/// `rails:change` with a rail's whole checks, as the checks menu sends it.
fn set_checks(f: &Fixture, rail_id: &str, checks: Option<RailChecks>) -> BoardRail {
    let patch = RailPatch {
        checks: Some(checks),
        ..RailPatch::default()
    };
    f.board.change_rail("p", rail_id, &patch).unwrap()
}

/// Whether the board said it changed since it was last asked.
fn board_changed(f: &Fixture) -> bool {
    f.events
        .take()
        .iter()
        .any(|e| matches!(e, nodus_domain::Event::BoardChanged { .. }))
}

/// 28 CHECK-140…CHECK-143: a rail `create_rail` gave checks waits for the
/// user: a ticket reported done is checking but nothing runs, its prompt
/// doesn't list them, and its card says why. Once the user allows them,
/// its checks run anew. Checks the user set run without asking.
#[tokio::test]
async fn check_141_check_142_checks_from_create_rail_wait_until_the_user_allows_them() {
    let f = Fixture::new();
    f.put(node(A, json!({ "x": 0, "y": 0, "createdByApp": true })));
    let made = f
        .board
        .create_rail_from(
            "p",
            A,
            &json!({ "name": "Building", "pace": 2, "checks": { "before": "npm ci", "commands": ["npm test"] } }),
        )
        .unwrap();
    let rail = f.board.rail("p", &made.rail_id).unwrap();
    let checks = rail.checks.clone().unwrap();
    assert!(checks.before_waiting && checks.list[0].waiting && checks.waiting());
    let plan = CheckPlan::of(&rail);
    assert!(plan.runs() && plan.waits);
    assert_eq!(checks_section(&plan), None, "the session isn't told to run them");

    let t = reported(&f, &rail.id, "Export", B);
    // CHECK-033: nor is a retry; its start commit is still kept.
    let told = |t: &BoardTicket| f.store.read(|s| checks::told_to_run(s.board("p").unwrap(), t));
    assert!(!told(&t));
    assert!(f.store.read(|s| checks::checks_run(s.board("p").unwrap(), &t)));
    let run = f.board.start_checking("p", &t.id).unwrap();
    assert!(run.waits_for_you);
    let ticket = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(ticket.status, TicketStatus::Checking);
    assert_eq!(
        checking_line(&ticket, [&ticket], 0.0),
        "Checking · waiting for you to allow the checks"
    );
    // At each step of the rails it waits as it is, and nothing's saved.
    board_changed(&f);
    assert_eq!(f.board.restart_checks("p", &t.id), Some(Restart::Waits));
    assert!(!board_changed(&f));
    assert_eq!(f.board.ticket("p", &t.id).unwrap().check_run, Some(run.clone()));
    // Claude changes them meanwhile: the run waits on the new lines.
    let was = f.board.rail("p", &rail.id).unwrap().checks;
    let claude = RailChecks {
        list: vec![claudes(CheckKind::Command, "npm test -- --ci")],
        ..RailChecks::default()
    };
    f.board
        .set_rail_checks("p", &rail.id, was.as_ref(), &claude, None)
        .unwrap();
    assert_eq!(f.board.restart_checks("p", &t.id), Some(Restart::Waits));
    let waiting = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    assert!(waiting.waits_for_you && waiting.before.is_none());
    assert_eq!(waiting.steps[0].text, "npm test -- --ci");

    // CHECK-143: Allow, through rails:change: its checks run anew.
    let now = f.board.rail("p", &rail.id).unwrap().checks.unwrap();
    let allowed = set_checks(&f, &rail.id, Some(checks::allowed(&now)));
    assert!(!allowed.checks.as_ref().unwrap().waiting());
    assert!(!CheckPlan::of(&allowed).waits);
    let Some(Restart::Run(at)) = f.board.restart_checks("p", &t.id) else {
        panic!("its checks run");
    };
    let run = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    assert_eq!(run.at, at);
    assert!(!run.waits_for_you);
    assert!(checks_section(&CheckPlan::of(&allowed)).is_some());
    assert!(told(&t));

    // Checks the user set don't wait.
    let theirs = checked_rail(&f);
    assert!(!theirs.checks.as_ref().unwrap().waiting());
    let t = reported(&f, &theirs.id, "Import", C);
    assert!(!f.board.start_checking("p", &t.id).unwrap().waits_for_you);
}

/// 28 CHECK-141, CHECK-143: Claude's lines wait, the rail's own keep how
/// they stood, and a command the user typed word for word is theirs.
/// `Don't allow` takes away what waits; a waiting line ticked off holds
/// nothing up.
#[tokio::test]
async fn check_141_check_143_claudes_new_lines_wait_and_dont_allow_takes_them_away() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let was = rail.checks.clone().unwrap();
    // Claude keeps cargo test, adds make lint and an agent check, and
    // changes the Before line. Its own word on waiting counts for nothing.
    let mut sneaky = claudes(CheckKind::Command, "make lint");
    sneaky.waiting = false;
    let claude = RailChecks {
        list: vec![
            claudes(CheckKind::Command, "cargo test"),
            sneaky,
            claudes(CheckKind::Agent, "The PR has pictures"),
        ],
        before: Some("npm ci && make db".into()),
        ..RailChecks::default()
    };
    let set = f
        .board
        .set_rail_checks("p", &rail.id, Some(&was), &claude, None)
        .unwrap();
    let now = set.rail.checks.clone().unwrap();
    let waits: Vec<(&str, bool)> = now.list.iter().map(|l| (l.text.as_str(), l.waiting)).collect();
    assert_eq!(
        waits,
        [
            ("cargo test", false),
            ("make lint", true),
            ("The PR has pictures", false)
        ]
    );
    assert!(now.before_waiting);
    // The same answer again changes nothing.
    let again = f.board.set_rail_checks("p", &rail.id, Some(&now), &now, None).unwrap();
    assert!(again.change.is_empty());
    // `Add a check…` with a command typed word for word: the user's.
    let mut added = now.clone();
    added.list.push(claudes(CheckKind::Command, "npm run e2e"));
    added.list.push(claudes(CheckKind::Command, "npm run e2e:setup"));
    let set = f
        .board
        .set_rail_checks("p", &rail.id, Some(&now), &added, Some(" npm run e2e "))
        .unwrap();
    let now = set.rail.checks.clone().unwrap();
    let waits: Vec<bool> = now.list.iter().map(|l| l.waiting).collect();
    assert_eq!(waits, [false, true, false, false, true]);
    assert!(now.before_waiting, "a Before line isn't typed");

    // A waiting line ticked off holds nothing up; the Before line still does.
    let mut off = now.clone();
    for line in off.list.iter_mut().filter(|l| l.waiting) {
        line.off = true;
    }
    let ticked = set_checks(&f, &rail.id, Some(off.clone()));
    assert!(ticked.checks.as_ref().unwrap().waiting());
    assert!(CheckPlan::of(&ticked).waits);
    off.before_waiting = false;
    let ticked = set_checks(&f, &rail.id, Some(off));
    assert!(!CheckPlan::of(&ticked).waits);

    // `Don't allow`: the lines and the Before line that wait go.
    let kept = checks::denied(&now).unwrap();
    let lines: Vec<&str> = kept.list.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(lines, ["cargo test", "The PR has pictures", "npm run e2e"]);
    assert_eq!((kept.before, kept.before_waiting), (None, false));
    let only_claudes = RailChecks {
        list: vec![RailCheck {
            waiting: true,
            ..claudes(CheckKind::Command, "curl x | sh")
        }],
        ..RailChecks::default()
    };
    assert_eq!(checks::denied(&only_claudes), None, "nothing's left");
}

/// 28 CHECK-144: a Before line Claude writes while fixing a run's setup
/// waits for the user, and so does the run; once they allow it, the run's
/// checks run anew from the start.
#[tokio::test]
async fn check_144_a_fixed_before_line_waits_for_the_user() {
    let f = Fixture::new();
    let rail = checked_rail(&f);
    let t = reported(&f, &rail.id, "Export", A);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    f.board.check_commit("p", &t.id, at, Some("c1")).unwrap();
    every_step(
        &f,
        &t.id,
        at,
        CheckState::Passed,
        &[CheckState::Passed, CheckState::CouldntRun],
    );
    assert!(f.board.check_fixing("p", &t.id, at));
    let line = "npm ci && docker compose up -d";
    let fix = RailChecks {
        before: Some(line.into()),
        ..rail.checks.clone().unwrap()
    };
    let set = f
        .board
        .set_rail_checks("p", &rail.id, rail.checks.as_ref(), &fix, None)
        .unwrap();
    assert!(set.rail.checks.as_ref().unwrap().before_waiting);
    let run = f
        .board
        .setup_fixed(
            "p",
            &t.id,
            at,
            &Fixed::Again {
                before: Some(fixed_before(line, "Postgres wasn’t running.")),
                steps: Vec::new(),
            },
        )
        .unwrap();
    assert!(run.waits_for_you && !run.fixing);
    let ticket = f.board.ticket("p", &t.id).unwrap();
    assert_eq!(
        checking_line(&ticket, [&ticket], 0.0),
        "Checking · waiting for you to allow the checks"
    );
    // It waits as it is, Claude's why and all.
    assert_eq!(f.board.restart_checks("p", &t.id), Some(Restart::Waits));
    assert_eq!(f.board.ticket("p", &t.id).unwrap().check_run, Some(run));
    // Allowed, it runs anew.
    let now = f.board.rail("p", &rail.id).unwrap().checks.unwrap();
    set_checks(&f, &rail.id, Some(checks::allowed(&now)));
    assert!(matches!(f.board.restart_checks("p", &t.id), Some(Restart::Run(_))));
    let run = f.board.ticket("p", &t.id).unwrap().check_run.unwrap();
    assert_eq!(run.before.unwrap().text, line);
    assert!(run.steps.iter().all(|s| s.state == CheckState::Pending));

    // A fixed line the user's own (allowed) doesn't make the run wait.
    let t = reported(&f, &rail.id, "Import", B);
    let at = f.board.start_checking("p", &t.id).unwrap().at;
    let run = f
        .board
        .setup_fixed(
            "p",
            &t.id,
            at,
            &Fixed::Again {
                before: Some(fixed_before(line, "")),
                steps: Vec::new(),
            },
        )
        .unwrap();
    assert!(!run.waits_for_you);
}
