//! Setting a rail up from one line (spec 23, RAIL-172…RAIL-186), added
//! after 1.0.54: what the guessing and drafting runs are told about the
//! board (RAIL-180's listing of its rails), the key a rail's guesses are
//! kept by (RAIL-181), and Claude's draft applied (RAIL-184): this
//! rail's settings and checks (28 CHECK-083), the other rails the line
//! asks for in a row beside it, with theirs, the arrows between them, and
//! brains for the core to start, as one step of the board's history that
//! ⌘Z takes back (RAIL-186). `rails:restore` puts a rail the step took
//! away back, for ⇧⌘Z.
//!
//! As `create_rail` does (RAIL-151), applying checks everything before it
//! changes anything: it works on a copy of the board, kept only when the
//! whole draft fits, so a draft that's refused leaves the board as it was.

use std::collections::HashSet;

use nodus_domain::js::{self, slice_utf16, trim, utf16_len};
use nodus_domain::{
    BoardLink, BoardRail, BoardSnapshot, DraftedRail, InkColor, RailChecks, RailDraft, RailMode, RailProcessor, Rect,
    Transfer,
};
use nodus_store::BoardState;
use serde::{Deserialize, Serialize};
use serde_json::Map;

use super::create_rail::end_on;
use super::order::Tickets;
use super::outputs::outputs_of;
use super::{RAIL_GONE, RailPatch, SIZE, diagram, rail_name, rail_obstacles, rail_rects, room_for_a_rail};
use crate::archive::archive_node;
use crate::board::Board;
use crate::drawing::Change;
use crate::frames::{board_frames, frame_holding, grow_frame, slot_in_frame};
use crate::geometry::{Point, dock_rect, find_free_spot};
use crate::shapes::{MAX_LINKS, new_id, save_links};
use crate::{BoardError, Effects};

/// RAIL-184: how far right of the rail before it each other rail goes.
pub const ROW_GAP: f64 = 64.0;
/// RAIL-180: how much of a rail's job its line says.
const JOB_IN_LINE: usize = 300;
/// RAIL-183: a draft keeps at most this many arrows.
const ARROWS_MAX: usize = 12;

/// RAIL-185's errors besides the run's.
pub const BEING_SET_UP: &str = "It’s being set up already";
pub const NO_ROOM_FOR_ARROWS: &str = "This board holds as many links as it can, so its rails can’t have arrows";
pub const FRAME_FULL: &str = "Its frame has no room left for more rails";
/// RAIL-186: `rails:restore` with a rail that's there.
pub const ON_THE_BOARD: &str = "That rail is on the board already";
/// RAIL-193: what an app says of setting a rail up on the board of a server
/// whose hello says `rails` but not `rail-setup`.
pub const UPDATE_FOR_SETUP: &str = "This server can’t set rails up yet. Update the server in Settings → Servers.";

/// RAIL-182: what `rails:draft-rail` answers: the rail as it's now set up,
/// the rails the draft made, and the step it was (RAIL-186), for the canvas
/// to put in the history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RailSetUp {
    pub rail: BoardRail,
    pub made: Vec<BoardRail>,
    pub change: Change,
    /// RAIL-184: the board's toast for each brain that couldn't start,
    /// `Couldn’t start the brain of “<name>”: <why>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}

/// What a rail's draft is asked with (RAIL-182): the rail as it is when
/// the draft starts, which the answer is compared with (RAIL-184), the
/// board's other rails as RAIL-180 lists them, and the rails its arrows
/// already come from and lead to.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupContext {
    pub rail: BoardRail,
    pub rails: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

/// What a rail's guesses are asked with (RAIL-180): its name, the board's
/// rails as RAIL-180 lists them, the rails whose arrows lead into it (for
/// its own guesses only), and the key its answer is kept by (RAIL-181).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuessContext {
    pub name: String,
    pub rails: Vec<String>,
    pub from: Vec<String>,
    pub key: u64,
}

/// RAIL-180: what a rail's guesses are asked with. For its own (`next`
/// false), the board's other rails and the rails whose arrows lead into
/// it, as its draft is asked (RAIL-182); for the rail after it, every
/// rail, this one too, since what it does says what comes next. None when
/// the rail isn't on the board.
pub fn guess_context(board: &BoardState, rail_id: &str, next: bool) -> Option<GuessContext> {
    let rail = board.rails.get(rail_id)?;
    Some(GuessContext {
        name: rail.name.clone(),
        rails: rail_lines(board, (!next).then_some(rail_id)),
        from: if next { Vec::new() } else { names_into(board, rail_id) },
        key: guess_key(board),
    })
}

/// RAIL-181: what the guesses' prompts are made from, as one number: the
/// board's rails' names, jobs, processors, paces and modes, oldest first,
/// and the links between rails. Tickets, places and where things sit
/// don't count, nor does the repository.
pub fn guess_key(board: &BoardState) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    let mut rails: Vec<&BoardRail> = board.rails.values().collect();
    rails.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    rails.len().hash(&mut hasher);
    for rail in rails {
        (&rail.id, &rail.name, &rail.job, rail.processor, rail.pace, rail.mode).hash(&mut hasher);
    }
    let mut links: Vec<&BoardLink> = board
        .links
        .values()
        .filter(|l| {
            let on_a_rail = |node: Option<&str>| node.is_some_and(|id| board.rails.get(id).is_some());
            on_a_rail(l.from.node.as_deref()) && on_a_rail(l.to.node.as_deref())
        })
        .collect();
    links.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    for link in links {
        (&link.from.node, &link.to.node).hash(&mut hasher);
    }
    hasher.finish()
}

/// The names of the rails a rail's links lead to, oldest first.
pub fn names_out_of(board: &BoardState, rail_id: &str) -> Vec<String> {
    outputs_of(board.links.values(), rail_id)
        .into_iter()
        .filter_map(|l| board.rails.get(l.to.node.as_deref()?))
        .map(|r| r.name.clone())
        .collect()
}

/// The names of the rails whose links lead into a rail, oldest first.
pub fn names_into(board: &BoardState, rail_id: &str) -> Vec<String> {
    let mut links: Vec<&BoardLink> = board
        .links
        .values()
        .filter(|l| l.to.node.as_deref() == Some(rail_id))
        .collect();
    links.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    links
        .into_iter()
        .filter_map(|l| board.rails.get(l.from.node.as_deref()?))
        .map(|r| r.name.clone())
        .collect()
}

/// RAIL-180: a rail as the guesses' and the draft's prompts list it:
/// `- <name>: <who>, <pace> at a time, <simple or with a brain>. Job:
/// <job>. Arrows to: <names>.`, with no `Job:` or `Arrows to:` when it has
/// none.
pub fn rail_line(board: &BoardState, rail: &BoardRail) -> String {
    let who = match rail.processor {
        RailProcessor::Fresh => "a fresh session for each ticket",
        RailProcessor::Session => "one session takes them in turn",
        RailProcessor::None => "no session",
    };
    let how = match rail.mode {
        RailMode::Brain => "with a brain",
        RailMode::Simple => "simple",
    };
    let mut line = format!("- {}: {who}, {} at a time, {how}.", rail.name, rail.pace);
    if let Some(job) = rail.job.as_deref().map(trim).filter(|j| !j.is_empty()) {
        let job = slice_utf16(job, 0, JOB_IN_LINE);
        line.push_str(&format!(" Job: {}.", job.strip_suffix('.').unwrap_or(&job)));
    }
    let to = names_out_of(board, &rail.id);
    if !to.is_empty() {
        line.push_str(&format!(" Arrows to: {}.", to.join(", ")));
    }
    line
}

/// RAIL-180: the board's rails, oldest first, each as [`rail_line`] has
/// it, but for `except`.
pub fn rail_lines(board: &BoardState, except: Option<&str>) -> Vec<String> {
    rail_rects(board)
        .into_iter()
        .map(|(r, _)| r)
        .filter(|r| Some(r.id.as_str()) != except)
        .map(|r| rail_line(board, r))
        .collect()
}

/// RAIL-002: whether a name is a new rail's, `Rail` or `Rail <n>`, which
/// a draft may replace (RAIL-184).
pub fn is_new_rail_name(name: &str) -> bool {
    let name = trim(name);
    name == BoardRail::NAME
        || name
            .strip_prefix(BoardRail::NAME)
            .and_then(|rest| rest.strip_prefix(' '))
            .is_some_and(|n| !n.starts_with('0') && n.parse::<u32>().is_ok_and(|n| n >= 2))
}

/// RAIL-173: whether a rail is set up: it has a job or `does`, or its
/// processor, pace or mode isn't a new rail's. Its name, box and arrows
/// don't count.
pub fn is_set_up(rail: &BoardRail) -> bool {
    rail.job.is_some()
        || rail.does.is_some()
        || rail.processor != RailProcessor::Fresh
        || rail.pace != BoardRail::PACE
        || rail.mode != RailMode::Simple
}

/// RAIL-174, RAIL-186: whether a rail has tickets, or places of tickets
/// that moved on: ⌘Z doesn't take such a rail away.
pub fn rail_at_work(board: &BoardSnapshot, rail: &BoardRail) -> bool {
    let tickets = Tickets::new(board.tickets.iter());
    board.tickets.iter().any(|t| t.rail == rail.id) || !diagram::places(rail, &tickets).is_empty()
}

/// RAIL-186: a step settled on the board (`Change::onto`), less the rails
/// it would take away that have tickets or places by now, and the links
/// that hold them: those stay, and the rest goes back.
pub fn keep_rails_at_work(change: &mut Change, board: &BoardSnapshot) {
    let kept: Vec<String> = change
        .rails
        .iter()
        .filter_map(|edit| match edit {
            (Some(rail), None) => board
                .rails
                .iter()
                .find(|r| r.id == rail.id)
                .filter(|r| rail_at_work(board, r))
                .map(|r| r.id.clone()),
            _ => None,
        })
        .collect();
    if kept.is_empty() {
        return;
    }
    let goes = |id: Option<&String>, after_none: bool| after_none && id.is_some_and(|id| kept.contains(id));
    change
        .rails
        .retain(|(before, after)| !goes(before.as_ref().map(|r| &r.id), after.is_none()));
    let holds = |l: &BoardLink| {
        [&l.from.node, &l.to.node]
            .into_iter()
            .flatten()
            .any(|id| kept.contains(id))
    };
    change
        .links
        .retain(|(before, after)| !(after.is_none() && before.as_ref().is_some_and(holds)));
}

/// BOARD-193, RAIL-186: a step of the board's history put onto the board
/// as it is now ([`Change::onto`]), with rails as RAIL-186 has them: a
/// rail's name or setting changed since the step stays, and a rail with
/// tickets or places by now isn't taken away, nor the links that hold it
/// ([`keep_rails_at_work`]).
pub fn settle_step(change: &Change, board: &BoardSnapshot) -> Change {
    let mut change = change.clone();
    for (from, to) in &mut change.rails {
        let (Some(from), Some(to)) = (from.as_ref(), to.as_mut()) else {
            continue;
        };
        let Some(now) = board.rails.iter().find(|r| r.id == to.id) else {
            continue;
        };
        if now.name != from.name {
            to.name.clone_from(&now.name);
        }
        if now.job != from.job {
            to.job.clone_from(&now.job);
        }
        if now.does != from.does {
            to.does.clone_from(&now.does);
        }
        if now.processor != from.processor {
            to.processor = now.processor;
        }
        if now.pace != from.pace {
            to.pace = now.pace;
        }
        if now.mode != from.mode {
            to.mode = now.mode;
        }
        // 28 CHECK-007: checks changed since stay too.
        if now.checks != from.checks {
            to.checks.clone_from(&now.checks);
        }
    }
    let mut settled = change.onto(board);
    keep_rails_at_work(&mut settled, board);
    settled
}

/// BOARD-194, RAIL-186: a rail from how it is to how a step leaves it, as
/// one `rails:change`: its name, box, pace, processor, job, `does`, mode
/// and checks (28 CHECK-007), each only when it differs. A job or `does`
/// taken away is `""`, and checks taken away `null`.
pub fn rail_patch(now: &BoardRail, next: &BoardRail) -> RailPatch {
    fn differs<T: PartialEq + Clone>(now: &T, next: &T) -> Option<T> {
        (now != next).then(|| next.clone())
    }
    RailPatch {
        name: differs(&now.name, &next.name),
        x: differs(&now.x, &next.x),
        y: differs(&now.y, &next.y),
        w: differs(&now.w, &next.w),
        h: differs(&now.h, &next.h),
        pace: differs(&now.pace, &next.pace).map(f64::from),
        processor: differs(&now.processor, &next.processor),
        job: differs(&now.job, &next.job).map(Option::unwrap_or_default),
        does: differs(&now.does, &next.does).map(Option::unwrap_or_default),
        mode: differs(&now.mode, &next.mode),
        paused: None,
        checks: differs(&now.checks, &next.checks),
    }
}

/// RAIL-172: `does` as a rail keeps it: the first line with words,
/// trimmed, at most 120 units; none when empty.
pub(super) fn does_line(does: &str) -> Option<String> {
    let line = does.lines().map(trim).find(|l| !l.is_empty()).unwrap_or_default();
    Some(slice_utf16(line, 0, BoardRail::DOES_MAX)).filter(|d| !d.is_empty())
}

/// A name as names are compared: trimmed, case aside.
fn key(name: &str) -> String {
    trim(name).to_lowercase()
}

/// RAIL-184: `name`, or with the next free number when it's taken, as
/// RAIL-002 numbers `Rail`: `Review 2`, then `Review 3`. The number is
/// kept within a name's 60 units.
fn numbered(name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(&key(name)) {
        return name.to_owned();
    }
    (2..)
        .map(|n| {
            let suffix = format!(" {n}");
            let base = slice_utf16(name, 0, BoardRail::NAME_MAX - utf16_len(&suffix));
            format!("{}{suffix}", trim(&base))
        })
        .find(|name| !taken.contains(&key(name)))
        .expect("a free name")
}

/// A drafted rail's job and `does` as a rail keeps them (RAIL-001, RAIL-172).
fn job_of(drafted: &DraftedRail) -> (Option<String>, Option<String>) {
    let job = Some(slice_utf16(trim(&drafted.job), 0, BoardRail::JOB_MAX)).filter(|j| !j.is_empty());
    let does = job.as_ref().and_then(|_| does_line(&drafted.does));
    (job, does)
}

/// 28 CHECK-083: a drafted rail's checks as `rails:change` keeps them, with
/// new ids; none when it has none. CHECK-141: they're Claude's, so each
/// command and the Before line wait for the user to allow them.
fn checks_of(drafted: &DraftedRail) -> Option<RailChecks> {
    let checks = drafted.checks.as_ref()?;
    super::checks::cleaned(&super::checks::from_claude(checks), None)
        .ok()
        .flatten()
}

/// A rail's mode as a draft sets it: given a brain, it's `brain` with no
/// `brainId` until the core starts one (RAIL-120); made simple, its brain
/// goes to the archive (RAIL-129).
fn set_mode(board: &mut BoardState, rail_id: &str, brain: bool, now: f64, effects: &mut Effects) {
    let Some(rail) = board.rails.get_mut(rail_id) else {
        return;
    };
    let mode = if brain { RailMode::Brain } else { RailMode::Simple };
    if rail.mode == mode {
        return;
    }
    rail.mode = mode;
    let goes = match mode {
        RailMode::Brain => {
            rail.brain_id = None;
            None
        }
        RailMode::Simple => {
            rail.pending.clear();
            rail.brain_id.take()
        }
    };
    if let Some(brain) = goes {
        archive_node(board, &brain, now, effects);
    }
}

/// RAIL-183, RAIL-184: the draft's arrows as rail ids, each with its
/// transfer. A name is found among the draft's rails first, by the names
/// Claude gave them, then among the board's. The first 12 whose ends both
/// name a rail are kept, less one with the same rail at both ends or the
/// same ends as one before it.
fn arrows(board: &BoardState, drafted: &[(String, String)], draft: &RailDraft) -> Vec<(String, String, Transfer)> {
    let mut rails: Vec<&BoardRail> = board.rails.values().collect();
    rails.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    let find = |name: &str| {
        let name = key(name);
        drafted
            .iter()
            .find(|(n, _)| key(n) == name)
            .map(|(_, id)| id.clone())
            .or_else(|| rails.iter().find(|r| key(&r.name) == name).map(|r| r.id.clone()))
    };
    let mut out: Vec<(String, String, Transfer)> = Vec::new();
    for arrow in &draft.arrows {
        let (Some(from), Some(to)) = (find(&arrow.from), find(&arrow.to)) else {
            continue;
        };
        if from == to || out.iter().any(|(f, t, _)| *f == from && *t == to) {
            continue;
        }
        out.push((from, to, arrow.transfer));
        if out.len() == ARROWS_MAX {
            break;
        }
    }
    out
}

/// RAIL-184 on a board: the draft applied to the rail `rail_id`, which was
/// `was` when the draft started. The board is changed only when the whole
/// draft fits. Gives this rail and the rails made; brains are the core's to
/// start, for the rails left `brain` with no `brainId`.
fn apply(
    board: &mut BoardState,
    rail_id: &str,
    was: &BoardRail,
    draft: &RailDraft,
    now: f64,
    effects: &mut Effects,
) -> Result<(BoardRail, Vec<BoardRail>), BoardError> {
    let Some(rail) = board.rails.get(rail_id).cloned() else {
        return Err(BoardError::Invalid(RAIL_GONE.into()));
    };
    // RAIL-001: this rail is there already; the others need room.
    if board.rails.values().count() + draft.more.len() > BoardRail::MAX {
        return Err(BoardError::Invalid(format!(
            "A board holds at most {} rails",
            BoardRail::MAX
        )));
    }

    // Names: this rail takes the draft's while it has a new rail's name
    // the user didn't change meanwhile; the others are numbered when taken.
    let mut taken: HashSet<String> = board
        .rails
        .values()
        .filter(|r| r.id != rail_id)
        .map(|r| key(&r.name))
        .collect();
    let name = if rail.name == was.name && is_new_rail_name(&rail.name) {
        numbered(&draft.rail.name, &taken)
    } else {
        rail.name.clone()
    };
    taken.insert(key(&name));
    let more: Vec<(String, &DraftedRail)> = draft
        .more
        .iter()
        .map(|d| {
            let name = numbered(&d.name, &taken);
            taken.insert(key(&name));
            (name, d)
        })
        .collect();
    let ids: Vec<String> = more.iter().map(|_| uuid::Uuid::new_v4().to_string()).collect();

    // Arrows, by the names Claude gave the draft's rails.
    let mut drafted: Vec<(String, String)> = vec![(draft.rail.name.clone(), rail_id.to_owned())];
    drafted.extend(draft.more.iter().zip(&ids).map(|(d, id)| (d.name.clone(), id.clone())));
    let arrows = arrows(board, &drafted, draft);
    let existing = |from: &str, to: &str| {
        board
            .links
            .values()
            .find(|l| l.from.node.as_deref() == Some(from) && l.to.node.as_deref() == Some(to))
            .cloned()
    };
    let new_links = arrows.iter().filter(|(f, t, _)| existing(f, t).is_none()).count();
    if board.links.values().count() + new_links > MAX_LINKS {
        return Err(BoardError::Invalid(NO_ROOM_FOR_ARROWS.into()));
    }

    let mut next = board.clone();
    // This rail: what the user changed while the draft ran stays.
    let (job, does) = job_of(&draft.rail);
    let r = next.rails.get_mut(rail_id).expect("checked above");
    r.name = rail_name(&name);
    if r.job == was.job {
        r.job = job;
        if r.does == was.does {
            r.does = does;
        }
    }
    if r.processor == was.processor {
        r.processor = draft.rail.processor;
    }
    if r.pace == was.pace {
        r.pace = draft.rail.pace;
    }
    // 28 CHECK-083: a rail with no checks takes the draft's; one that has
    // checks, or got them meanwhile, keeps its own.
    if r.checks.is_none() && was.checks.is_none() {
        r.checks = checks_of(&draft.rail);
    }
    if r.mode == was.mode {
        set_mode(&mut next, rail_id, draft.rail.brain, now, effects);
    }

    // The other rails, in a row to its right, or in its frame.
    let frame = {
        let frames = board_frames(&next);
        let at = rail_rects(&next)
            .into_iter()
            .find(|(r, _)| r.id == rail_id)
            .map_or(rail.rect(), |(_, rect)| rect);
        frame_holding(&frames, at).map(|s| s.id.clone())
    };
    let mut before: Rect = rail_rects(&next)
        .into_iter()
        .find(|(r, _)| r.id == rail_id)
        .map_or(rail.rect(), |(_, rect)| rect);
    let mut made = Vec::new();
    for ((name, d), id) in more.iter().zip(&ids) {
        let spot = match &frame {
            Some(frame) => {
                let (spot, grown) =
                    slot_in_frame(&next, frame, SIZE, "a rail").map_err(|_| BoardError::Invalid(FRAME_FULL.into()))?;
                if let Some(grown) = grown {
                    grow_frame(&mut next, frame, grown);
                }
                spot
            }
            None => find_free_spot(
                Point {
                    x: js::round(before.x + before.w + ROW_GAP),
                    y: before.y,
                },
                &rail_obstacles(&next),
                Some(dock_rect(next.archive)),
                SIZE,
            ),
        };
        let mut new = BoardRail::new(id, &rail_name(name), js::round(spot.x), js::round(spot.y), now);
        (new.job, new.does) = job_of(d);
        new.processor = d.processor;
        new.pace = d.pace;
        new.checks = checks_of(d);
        if d.brain {
            new.mode = RailMode::Brain;
        }
        before = new.rect();
        next.rails.insert(new.id.clone(), new.clone());
        made.push(new);
    }

    // RAIL-101: arrows held at both ends; one already there takes the
    // draft's transfer. Settled as any rail's links are.
    let rects: Vec<(String, Rect)> = rail_rects(&next)
        .into_iter()
        .map(|(r, rect)| (r.id.clone(), rect))
        .collect();
    let rect_of = |id: &str| rects.iter().find(|(r, _)| r == id).map(|(_, rect)| *rect);
    let links: Vec<BoardLink> = arrows
        .iter()
        .filter_map(|(from, to, transfer)| match existing(from, to) {
            Some(link) => Some(BoardLink {
                transfer: Some(*transfer),
                ..link
            }),
            None => Some(BoardLink {
                id: new_id(),
                from: end_on(from, rect_of(from)?),
                to: end_on(to, rect_of(to)?),
                color: InkColor::Graphite,
                label: String::new(),
                by: None,
                transfer: Some(*transfer),
                created_at: now,
                style: Default::default(),
                extra: Map::new(),
            }),
        })
        .collect();
    save_links(&mut next, &links, now);

    let rail = next.rails.get(rail_id).cloned().expect("checked above");
    let made = made.iter().filter_map(|m| next.rails.get(&m.id).cloned()).collect();
    *board = next;
    Ok((rail, made))
}

/// RAIL-186: a rail as `rails:restore` puts it back: as the step kept it
/// (its id, box, settings and `createdAt`), with nothing at work on it,
/// its brain to start again when it had one.
fn restored(rail: &BoardRail) -> BoardRail {
    let mut back = rail.clone();
    back.name = rail_name(&back.name);
    back.w = js::round(back.w.clamp(BoardRail::MIN_W, BoardRail::MAX_SIDE));
    back.h = js::round(back.h.clamp(BoardRail::MIN_H, BoardRail::MAX_SIDE));
    back.pace = back.pace.clamp(1, BoardRail::MAX_PACE);
    back.session_id = None;
    back.brain_id = None;
    back.paused = None;
    back.pending.clear();
    back.today = None;
    back.cleared.clear();
    back
}

impl Board {
    /// RAIL-182: what a rail's draft is asked with, while the rail is on
    /// the board.
    pub fn setup_context(&self, project_id: &str, rail_id: &str) -> Option<SetupContext> {
        self.read_board(project_id, |_, board| {
            let rail = board.rails.get(rail_id)?.clone();
            Some(SetupContext {
                rails: rail_lines(board, Some(rail_id)),
                from: names_into(board, rail_id),
                to: names_out_of(board, rail_id),
                rail,
            })
        })
    }

    /// RAIL-180: what the rail's guesses are asked with, for its own or
    /// (`next`) for the rail after it, while the rail is on the board.
    pub fn guess_context(&self, project_id: &str, rail_id: &str, next: bool) -> Option<GuessContext> {
        self.read_board(project_id, |_, board| guess_context(board, rail_id, next))
    }

    /// RAIL-184 `rails:draft-rail`'s answer applied to the rail, which was
    /// `was` when the draft started, and saved once. The step (RAIL-186)
    /// holds this rail as it was and is, the rails and links the draft made
    /// or changed, and the frame it grew. The core starts the brains.
    pub fn apply_rail_draft(
        &self,
        project_id: &str,
        rail_id: &str,
        was: &BoardRail,
        draft: &RailDraft,
    ) -> Result<RailSetUp, BoardError> {
        let now = self.now();
        let mut effects = Effects::default();
        let setup = self.store.update(|state| {
            let board = state.board_mut(project_id);
            let before = board.clone();
            let (rail, made) = apply(board, rail_id, was, draft, now, &mut effects)?;
            Ok::<_, BoardError>(RailSetUp {
                rail,
                made,
                change: Change::rails_between(&before, board),
                failed: Vec::new(),
            })
        })?;
        self.apply(effects);
        self.rails_changed(project_id);
        Ok(setup)
    }

    /// RAIL-186 `rails:restore`: a rail a step took away, back as the step
    /// kept it. The core then starts its brain when it had one (RAIL-120).
    pub fn restore_rail(&self, project_id: &str, rail: &BoardRail) -> Result<BoardRail, BoardError> {
        if trim(&rail.id).is_empty() {
            return Err(BoardError::Invalid(RAIL_GONE.into()));
        }
        let back = self.store.update(|state| {
            let board = state.board_mut(project_id);
            if board.rails.contains_key(&rail.id) {
                return Err(BoardError::Invalid(ON_THE_BOARD.into()));
            }
            room_for_a_rail(board)?;
            let back = restored(rail);
            board.rails.insert(back.id.clone(), back.clone());
            Ok(back)
        })?;
        self.rails_changed(project_id);
        Ok(back)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rails::tests::{rail, ticket};

    #[test]
    fn rail_184_knows_a_new_rails_name() {
        for name in ["Rail", " Rail ", "Rail 2", "Rail 17"] {
            assert!(is_new_rail_name(name), "{name}");
        }
        for name in ["Review", "Rail 1", "Rail 02", "Rail two", "Rails", "rail", "Rail 2b"] {
            assert!(!is_new_rail_name(name), "{name}");
        }
    }

    #[test]
    fn rail_184_numbers_a_name_thats_taken() {
        let taken: HashSet<String> = ["review", "review 2", "build"].into_iter().map(String::from).collect();
        assert_eq!(numbered("Review", &taken), "Review 3");
        assert_eq!(numbered(" BUILD", &taken), "BUILD 2");
        assert_eq!(numbered("Merge", &taken), "Merge");
        let long = "x".repeat(60);
        let taken: HashSet<String> = [long.clone()].into_iter().collect();
        assert_eq!(numbered(&long, &taken), format!("{} 2", "x".repeat(58)));
    }

    #[test]
    fn rail_173_says_when_a_rail_is_set_up() {
        let mut r = rail("r");
        assert!(!is_set_up(&r));
        r.name = "Review".into();
        r.x = 900.0;
        assert!(!is_set_up(&r), "its name and box don't count");
        for set in [
            |r: &mut BoardRail| r.job = Some("Review it.".into()),
            |r: &mut BoardRail| r.does = Some("reviews it".into()),
            |r: &mut BoardRail| r.pace = 1,
            |r: &mut BoardRail| r.processor = RailProcessor::None,
            |r: &mut BoardRail| r.mode = RailMode::Brain,
        ] {
            let mut r = rail("r");
            set(&mut r);
            assert!(is_set_up(&r));
        }
    }

    #[test]
    fn rail_180_lists_the_boards_rails() {
        let mut board = BoardState::default();
        let mut build = rail("b");
        build.name = "Building".into();
        build.job = Some("Build what the ticket says.".into());
        let mut release = rail("r");
        release.name = "Release".into();
        release.processor = RailProcessor::None;
        release.pace = 1;
        release.mode = RailMode::Brain;
        release.created_at = 2.0;
        board.rails.insert(build.id.clone(), build.clone());
        board.rails.insert(release.id.clone(), release.clone());
        let link = BoardLink {
            id: "l".into(),
            from: nodus_domain::LinkEnd::on("b"),
            to: nodus_domain::LinkEnd::on("r"),
            color: InkColor::Graphite,
            label: String::new(),
            by: None,
            transfer: Some(Transfer::Move),
            created_at: 1.0,
            style: Default::default(),
            extra: Map::new(),
        };
        board.links.insert(link.id.clone(), link);
        assert_eq!(
            rail_lines(&board, None),
            [
                "- Building: a fresh session for each ticket, 2 at a time, simple. Job: Build what the ticket says. Arrows to: Release.",
                "- Release: no session, 1 at a time, with a brain.",
            ]
        );
        assert_eq!(rail_lines(&board, Some("b")).len(), 1);
        assert_eq!(names_into(&board, "r"), ["Building"]);
        assert_eq!(names_out_of(&board, "b"), ["Release"]);
        assert!(names_into(&board, "b").is_empty());
    }

    fn link(id: &str, from: nodus_domain::LinkEnd, to: nodus_domain::LinkEnd, created_at: f64) -> BoardLink {
        BoardLink {
            id: id.into(),
            from,
            to,
            color: InkColor::Graphite,
            label: String::new(),
            by: None,
            transfer: Some(Transfer::Move),
            created_at,
            style: Default::default(),
            extra: Map::new(),
        }
    }

    /// Building → Rail 2, a new rail, and Release on its own.
    fn guessing_board() -> BoardState {
        use nodus_domain::LinkEnd;
        let mut board = BoardState::default();
        let mut build = rail("b");
        build.name = "Building".into();
        build.job = Some("Build what the ticket says.".into());
        let mut new = rail("n");
        new.name = "Rail 2".into();
        new.created_at = 2.0;
        let mut release = rail("r");
        release.name = "Release".into();
        release.processor = RailProcessor::None;
        release.pace = 1;
        release.created_at = 3.0;
        for r in [build, new, release] {
            board.rails.insert(r.id.clone(), r);
        }
        let to_new = link("l1", LinkEnd::on("b"), LinkEnd::on("n"), 1.0);
        board.links.insert(to_new.id.clone(), to_new);
        board
    }

    #[test]
    fn rail_180_asks_for_a_rails_own_guesses_with_the_other_rails() {
        let board = guessing_board();
        let own = guess_context(&board, "n", false).unwrap();
        assert_eq!(own.name, "Rail 2");
        assert_eq!(
            own.rails,
            [
                "- Building: a fresh session for each ticket, 2 at a time, simple. Job: Build what the ticket says. Arrows to: Rail 2.",
                "- Release: no session, 1 at a time, simple.",
            ]
        );
        assert_eq!(own.from, ["Building"]);
        assert!(guess_context(&board, "gone", false).is_none());
        // The board's only rail: no other rails.
        let mut alone = BoardState::default();
        alone.rails.insert("a".into(), rail("a"));
        let own = guess_context(&alone, "a", false).unwrap();
        assert!(own.rails.is_empty() && own.from.is_empty());
    }

    #[test]
    fn rail_180_asks_for_the_next_rail_with_every_rail() {
        let board = guessing_board();
        let next = guess_context(&board, "b", true).unwrap();
        assert_eq!(next.name, "Building");
        assert_eq!(next.rails, rail_lines(&board, None));
        assert_eq!(next.rails.len(), 3);
        assert!(
            next.from.is_empty(),
            "only a rail's own guesses say where its tickets come from"
        );
        // What it's made from is the same either way.
        assert_eq!(next.key, guess_context(&board, "n", false).unwrap().key);
    }

    #[test]
    fn rail_181_keys_guesses_by_what_the_prompt_is_made_from() {
        use nodus_domain::LinkEnd;
        let board = guessing_board();
        let key = guess_key(&board);
        assert_eq!(guess_key(&board.clone()), key);
        // Tickets, places and where things sit don't count; nor do links
        // that don't join two rails, or what a link carries.
        let mut same = board.clone();
        let b = same.rails.get_mut("b").unwrap();
        (b.x, b.y, b.w, b.h) = (500.0, 400.0, 600.0, 700.0);
        b.does = Some("builds it".into());
        b.cleared = vec!["t1".into()];
        let t = ticket("t1", 1, "b");
        same.tickets.insert(t.id.clone(), t);
        let loose = link("l2", LinkEnd::on("b"), LinkEnd::at(5.0, 5.0), 2.0);
        same.links.insert(loose.id.clone(), loose);
        same.links.get_mut("l1").unwrap().transfer = Some(Transfer::Copy);
        assert_eq!(guess_key(&same), key);
        // The rails' names, jobs, processors, paces and modes do, and the
        // links between rails.
        let changes: [fn(&mut BoardState); 7] = [
            |b| b.rails.get_mut("r").unwrap().name = "Ship".into(),
            |b| b.rails.get_mut("r").unwrap().job = Some("Ship it.".into()),
            |b| b.rails.get_mut("r").unwrap().processor = RailProcessor::Fresh,
            |b| b.rails.get_mut("r").unwrap().pace = 3,
            |b| b.rails.get_mut("r").unwrap().mode = RailMode::Brain,
            |b| {
                let l = link("l3", LinkEnd::on("n"), LinkEnd::on("r"), 4.0);
                b.links.insert(l.id.clone(), l);
            },
            |b| {
                b.links.shift_remove("l1");
            },
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let mut changed = board.clone();
            change(&mut changed);
            assert_ne!(guess_key(&changed), key, "change {i}");
        }
        let mut more = board.clone();
        let extra = rail("x");
        more.rails.insert(extra.id.clone(), extra);
        assert_ne!(guess_key(&more), key);
    }

    #[test]
    fn rail_186_patches_a_rail_back_field_by_field() {
        let was = rail("r");
        let mut set = was.clone();
        set.name = "Review".into();
        set.job = Some("Review it.".into());
        set.does = Some("reviews it".into());
        set.pace = 1;
        set.mode = RailMode::Brain;
        set.brain_id = Some("brain".into());
        let back = rail_patch(&set, &was);
        assert_eq!(
            back,
            RailPatch {
                name: Some("r".into()),
                pace: Some(2.0),
                job: Some(String::new()),
                does: Some(String::new()),
                mode: Some(RailMode::Simple),
                ..RailPatch::default()
            }
        );
        assert_eq!(rail_patch(&was, &was), RailPatch::default());
    }

    #[test]
    fn rail_186_keeps_a_rail_at_work_with_its_links() {
        let snapshot = |tickets: Vec<nodus_domain::BoardTicket>| -> BoardSnapshot {
            let mut board: BoardSnapshot = serde_json::from_value(serde_json::json!({
                "project": { "id": "p", "name": "p", "repoPath": "/r", "color": "blue", "createdAt": 0 },
                "cards": [], "archive": { "x": 0, "y": 0, "w": 0, "h": 0 },
                "sections": [], "notes": [], "views": [], "ink": [],
            }))
            .unwrap();
            board.rails = vec![rail("busy"), rail("idle")];
            board.tickets = tickets;
            board
        };
        let link = |id: &str, from: &str, to: &str| BoardLink {
            id: id.into(),
            from: nodus_domain::LinkEnd::on(from),
            to: nodus_domain::LinkEnd::on(to),
            color: InkColor::Graphite,
            label: String::new(),
            by: None,
            transfer: Some(Transfer::Move),
            created_at: 1.0,
            style: Default::default(),
            extra: Map::new(),
        };
        let undo = || Change {
            rails: vec![(Some(rail("busy")), None), (Some(rail("idle")), None)],
            links: vec![
                (Some(link("a", "busy", "idle")), None),
                (Some(link("b", "x", "idle")), None),
            ],
            ..Change::default()
        };
        // A ticket on it keeps it, and the links that hold it.
        let mut change = undo();
        keep_rails_at_work(&mut change, &snapshot(vec![ticket("t", 1, "busy")]));
        assert_eq!(change.rails, vec![(Some(rail("idle")), None)]);
        assert_eq!(change.links, vec![(Some(link("b", "x", "idle")), None)]);
        // So does a place: a ticket that moved on from it.
        let mut moved = ticket("t", 1, "elsewhere");
        moved.passed = vec!["busy".into()];
        let mut change = undo();
        keep_rails_at_work(&mut change, &snapshot(vec![moved]));
        assert_eq!(change.rails.len(), 1);
        // With nothing at work, everything goes back.
        let mut change = undo();
        keep_rails_at_work(&mut change, &snapshot(Vec::new()));
        assert_eq!(change, undo());
    }

    #[test]
    fn rail_186_a_restored_rail_has_nothing_at_work() {
        let mut gone = rail("r");
        gone.mode = RailMode::Brain;
        gone.brain_id = Some("old brain".into());
        gone.session_id = Some("one".into());
        gone.pace = 40;
        gone.paused = Some(nodus_domain::RailPause {
            why: nodus_domain::PauseWhy::You,
            until: None,
        });
        let back = restored(&gone);
        assert_eq!(
            (back.mode, back.brain_id, back.session_id, back.pace, back.paused),
            (RailMode::Brain, None, None, 8, None)
        );
        assert_eq!((back.id.as_str(), back.created_at), ("r", gone.created_at));
    }
}
