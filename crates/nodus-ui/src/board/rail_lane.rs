//! A rail's empty lane that asks what it does (spec 23 RAIL-174…RAIL-178),
//! the board's side of it: its field, Claude's guesses (RAIL-176,
//! `rails:suggest`), and the draft a guess or a typed line sends (RAIL-177,
//! `rails:draft-rail`), applied at once as one step ⌘Z takes back
//! (RAIL-186). The lane is drawn by `cards/rail.rs`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::component::input::{InputEvent, InputState};
use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Task, Window};
use nodus_board::drawing::Change;
use nodus_board::geometry::{Point, Size};
use nodus_board::rails::setup::{is_set_up, rail_at_work};
use nodus_core::{CommandResult, RailGuess, RailSetUp};
use nodus_domain::{BoardRail, BoardSnapshot, js};

use super::canvas::BoardCanvas;
use crate::usage::{Feature, Via};

/// RAIL-174: what a rail is, the lane's first line.
pub const EXPLANATION: &str = "A work queue: each ticket gets its own Claude session and ends in a pull request.";
/// RAIL-175: the field's placeholder.
pub const PLACEHOLDER: &str = "What does it do?";
/// RAIL-175: the most the field holds, in UTF-16 units.
pub const FIELD_MAX: usize = 300;
/// RAIL-176: what the guesses' place says while they come.
pub const THINKING: &str = "Thinking of guesses…";
/// RAIL-177: what it says while a draft runs.
pub const SETTING_UP: &str = "Setting it up…";
/// RAIL-181: a lane drawn again asks again this long after none came.
const ASK_AGAIN: Duration = Duration::from_secs(60);

/// RAIL-174 … RAIL-176: the lane's lengths, in board units: its top, 16
/// under the header on the panel, the explanation's line, the field, a
/// guess, and the gaps between them.
pub const TOP: f64 = nodus_board::rails::stations::HEADER_H + 16.0;
pub const LINE_H: f64 = 16.0;
pub const FIELD_H: f64 = 30.0;
pub const GUESS_H: f64 = 26.0;
pub const EXPLAIN_GAP: f64 = 10.0;
pub const ERROR_GAP: f64 = 6.0;
pub const GUESSES_GAP: f64 = 8.0;
pub const GUESS_GAP: f64 = 6.0;
/// RAIL-176: how long after the one before each guess starts easing in.
pub const GUESS_STAGGER_MS: f64 = 120.0;

/// RAIL-174: what of the lane fits `room` units under its top: whether
/// the explanation (`explain` tall) does, and how many of `guesses` rows.
/// The field and what it says under it (`field`) always stay; the guesses
/// go first, from the last up, then the explanation.
pub fn lane_fits(room: f64, explain: f64, field: f64, guesses: usize) -> (bool, usize) {
    let rows = |n: usize| {
        if n == 0 {
            0.0
        } else {
            GUESSES_GAP + n as f64 * GUESS_H + (n - 1) as f64 * GUESS_GAP
        }
    };
    (0..=guesses)
        .rev()
        .find(|&n| explain + EXPLAIN_GAP + field + rows(n) <= room)
        .map_or((false, 0), |n| (true, n))
}

/// RAIL-174: whether a rail's lane asks what it does: it has no tickets
/// and nothing moved on, no chips of tickets being prepared (`chips`),
/// and isn't set up (RAIL-173).
pub fn asks(board: &BoardSnapshot, rail: &BoardRail, chips: bool) -> bool {
    !chips && !is_set_up(rail) && !rail_at_work(board, rail)
}

/// A lane's part as last drawn, for the driver: its rail, `field` or
/// `guess`, and its box in window points (x, y, w, h).
pub(crate) type LaneBox = (String, &'static str, (f32, f32, f32, f32));

/// RAIL-175, RAIL-178: a lane's field, and why its last draft failed,
/// until its words change or another draft starts.
pub(crate) struct LaneField {
    pub input: Entity<InputState>,
    pub error: Option<String>,
    _sub: Subscription,
}

/// RAIL-176: a rail's guesses as its lane has them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Guesses {
    /// Asked for: Claude's look in their place.
    Coming,
    /// Here since `at`, when they started easing in.
    Here { guesses: Vec<RailGuess>, at: Instant },
    /// None came (a failure, none, or too long) at `at`: their place is
    /// empty and nothing is said.
    None { at: Instant },
}

/// RAIL-177: a draft of a rail under way, and the line it was given.
pub(crate) struct Draft {
    pub sentence: String,
    _task: Task<()>,
}

/// What the canvas keeps for the lanes that ask.
#[derive(Default)]
pub(crate) struct Lanes {
    pub fields: HashMap<String, LaneField>,
    pub guesses: HashMap<String, Guesses>,
    pub drafts: HashMap<String, Draft>,
    /// RAIL-012, RAIL-175: the rail whose field takes the keyboard when
    /// it's next drawn (the board may not have it yet).
    pub focus: Option<String>,
}

impl Lanes {
    /// RAIL-176: whether a rail's guesses should be asked for now: none
    /// asked yet, or none came over a minute ago (RAIL-181).
    pub fn guesses_due(&self, rail: &str, now: Instant) -> bool {
        match self.guesses.get(rail) {
            None => true,
            Some(Guesses::None { at }) => now.saturating_duration_since(*at) >= ASK_AGAIN,
            Some(_) => false,
        }
    }

    /// RAIL-176: the answer to an ask, kept only while it's still awaited;
    /// none, or a failure, leaves the place empty.
    pub fn guesses_came(&mut self, rail: &str, answer: Option<Vec<RailGuess>>, now: Instant) {
        let Some(slot) = self.guesses.get_mut(rail).filter(|g| **g == Guesses::Coming) else {
            return;
        };
        *slot = match answer.filter(|g| !g.is_empty()) {
            Some(guesses) => Guesses::Here { guesses, at: now },
            None => Guesses::None { at: now },
        };
    }
}

/// The box round a draft's rails, to pan to (RAIL-177).
fn rails_box(rails: &[&BoardRail]) -> Option<(Point, Size)> {
    let first = rails.first()?;
    let (mut x0, mut y0) = (first.x, first.y);
    let (mut x1, mut y1) = (first.x + first.w, first.y + first.h);
    for r in rails {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.x + r.w);
        y1 = y1.max(r.y + r.h);
    }
    Some((Point { x: x0, y: y0 }, Size { w: x1 - x0, h: y1 - y0 }))
}

impl BoardCanvas {
    /// RAIL-174: whether a rail's lane asks what it does now.
    pub(crate) fn lane_asks(&self, board: &BoardSnapshot, rail: &BoardRail) -> bool {
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        asks(board, rail, self.rails.chips_on(&rail.id, &on_board).next().is_some())
    }

    /// RAIL-175: a lane's field, made the first time it's drawn; it takes
    /// the keyboard when New › Rail or New rail here just made its rail.
    pub(crate) fn lane_field(
        &mut self,
        rail: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Entity<InputState> {
        let input = match self.rails.lanes.fields.get(rail) {
            Some(field) => field.input.clone(),
            None => {
                // RAIL-191: a rail the arrow out made is drafted before its
                // lane is first drawn; its field holds the line all the same.
                let line = self.rails.lanes.drafts.get(rail).map(|d| d.sentence.clone());
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx)
                        .placeholder(PLACEHOLDER)
                        .context_menu(false)
                        .validate(|text, _| js::utf16_len(text) <= FIELD_MAX);
                    if let Some(line) = line {
                        state.set_value(line, window, cx);
                    }
                    state
                });
                let id = rail.to_owned();
                let sub = cx.subscribe_in(&input, window, move |c, field, e: &InputEvent, window, cx| match e {
                    // Return sends the trimmed line; empty, it does nothing.
                    InputEvent::PressEnter { .. } => {
                        let line = field.read(cx).value().to_string();
                        c.set_rail_up(&id, &line, Via::Field, window, cx);
                    }
                    // RAIL-178: the failure stays until the words change.
                    InputEvent::Change => {
                        if let Some(f) = c.rails.lanes.fields.get_mut(&id)
                            && f.error.take().is_some()
                        {
                            cx.notify();
                        }
                    }
                    _ => {}
                });
                self.rails.lanes.fields.insert(
                    rail.to_owned(),
                    LaneField {
                        input: input.clone(),
                        error: None,
                        _sub: sub,
                    },
                );
                input
            }
        };
        if self.rails.lanes.focus.as_deref() == Some(rail) {
            self.rails.lanes.focus = None;
            focus_soon(&input, window);
        }
        input
    }

    /// RAIL-175: Esc in a lane's field empties it and gives the keyboard
    /// back to the board.
    pub(crate) fn lane_escape(&mut self, rail: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(field) = self.rails.lanes.fields.get_mut(rail) {
            field.error = None;
            field.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// RAIL-176, RAIL-179: asks the core for a rail's guesses in the
    /// background, unless they're here or on their way; the lane takes them
    /// when they come. The core's errors aren't shown.
    pub(crate) fn ask_guesses(&mut self, rail: &str, cx: &mut Context<'_, Self>) {
        if self.rails_locked() || !self.rails.lanes.guesses_due(rail, Instant::now()) {
            return;
        }
        // RAIL-191: while the arrow out makes a rail, its arrow isn't saved
        // yet: the rail's guesses wait for it, to know where its tickets
        // come from.
        if self.rails.grow.menu.as_ref().is_some_and(|g| g.making) {
            return;
        }
        self.rails.lanes.guesses.insert(rail.to_owned(), Guesses::Coming);
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail_id) = (self.project_id.clone(), rail.to_owned());
        let id = rail_id.clone();
        cx.spawn(async move |this, cx| {
            let answer =
                crate::board::on_core(
                    &rt,
                    async move { nodus.rails().suggest(&project_id, &rail_id, false).await },
                )
                .await;
            let _ = this.update(cx, |c, cx| {
                c.rails
                    .lanes
                    .guesses_came(&id, answer.ok().map(|a| a.guesses), Instant::now());
                cx.notify();
            });
        })
        .detach();
    }

    /// RAIL-176: a guess clicked: its sentence goes in the field and is
    /// sent, as Return would send it.
    pub(crate) fn pick_guess(&mut self, rail: &str, sentence: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.set_rail_up(rail, sentence, Via::Lane, window, cx);
    }

    /// RAIL-175…RAIL-177: Claude sets the rail up from one line
    /// (`rails:draft-rail`). The field holds the line and can't be written
    /// in, and the keyboard goes back to the board, while it runs; a rail
    /// has one draft at a time. Counted as it starts, `via` its caller (29
    /// USAGE-121).
    pub(crate) fn set_rail_up(
        &mut self,
        rail: &str,
        line: &str,
        via: Via,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let sentence = js::trim(line).to_owned();
        if sentence.is_empty() || self.rails_locked() || self.rails.lanes.drafts.contains_key(rail) {
            return;
        }
        self.used(Feature::RailDraft, via, None, cx);
        if let Some(field) = self.rails.lanes.fields.get_mut(rail) {
            field.error = None;
            let input = field.input.clone();
            if input.read(cx).value() != sentence.as_str() {
                input.update(cx, |s, cx| s.set_value(sentence.clone(), window, cx));
            }
            if input.read(cx).focus_handle(cx).is_focused(window) {
                window.focus(&self.focus, cx);
            }
        }
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail_id, text) = (self.project_id.clone(), rail.to_owned(), sentence.clone());
        let id = rail_id.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let drafted = crate::board::on_core(&rt, async move {
                nodus.rails().draft_rail(&project_id, &rail_id, &text).await
            })
            .await;
            let _ = this.update_in(cx, |c, window, cx| c.rail_drafted(&id, drafted, window, cx));
        });
        self.rails
            .lanes
            .drafts
            .insert(rail.to_owned(), Draft { sentence, _task: task });
        cx.notify();
    }

    /// RAIL-177, RAIL-178: a draft's answer. Applied, the rail is set up
    /// here at once, what it made glows and is one step for ⌘Z (RAIL-186),
    /// brains that couldn't start say so, and the board pans to the rails
    /// out of view. Failed, the field gets its line back with the keyboard,
    /// and why sits under it.
    fn rail_drafted(
        &mut self,
        rail: &str,
        drafted: CommandResult<RailSetUp>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.rails.lanes.drafts.remove(rail);
        match drafted {
            Ok(setup) => {
                self.rails.lanes.fields.remove(rail);
                self.rails.lanes.guesses.remove(rail);
                let now = setup.rail.clone();
                self.patch_rail_here(
                    rail,
                    move |r| {
                        r.name.clone_from(&now.name);
                        r.job.clone_from(&now.job);
                        r.does.clone_from(&now.does);
                        r.processor = now.processor;
                        r.pace = now.pace;
                        r.mode = now.mode;
                        r.brain_id.clone_from(&now.brain_id);
                    },
                    cx,
                );
                self.draft_landed(rail, setup.change, cx);
                // RAIL-177: the rail's sentence takes the lane's place, its
                // words easing in.
                self.rails.sentence.easing.insert(rail.to_owned(), Instant::now());
                for why in setup.failed {
                    self.show_toast(why, cx);
                }
                let rails: Vec<&BoardRail> = std::iter::once(&setup.rail).chain(&setup.made).collect();
                if let Some((at, size)) = rails_box(&rails) {
                    self.ensure_visible(at, size, cx);
                }
            }
            Err(err) => {
                // RAIL-192: the arrow out's step stays as it was made.
                self.join_grown_step(rail, None);
                let why = err.message().to_owned();
                if let Some(field) = self.rails.lanes.fields.get_mut(rail) {
                    field.error = Some(why);
                    focus_soon(&field.input, window);
                } else if self.rail(rail).is_some() {
                    // Its lane gave way meanwhile (a ticket came): the board says it.
                    self.show_toast(why, cx);
                }
            }
        }
        cx.notify();
    }

    /// RAIL-012, RAIL-186: a rail just made by New › Rail or New rail here:
    /// a step for ⌘Z, its guesses asked for, and its lane's field takes
    /// the keyboard when it's drawn.
    pub(crate) fn rail_made(&mut self, rail: &BoardRail, cx: &mut Context<'_, Self>) {
        self.history.commit(
            None,
            Change {
                rails: vec![(None, Some(rail.clone()))],
                ..Change::default()
            },
        );
        self.ask_guesses(&rail.id, cx);
        self.rails.lanes.focus = Some(rail.id.clone());
        cx.notify();
    }

    /// Lanes that no longer ask (their rail is gone, set up, or has
    /// tickets) let their field and guesses go, the keyboard going back to
    /// the board if their field had it.
    pub(crate) fn settle_lanes(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.rails.lane_boxes.clear();
        self.rails.sentence.boxes.clear();
        let Some(board) = self.board.clone() else {
            return;
        };
        let asking = |c: &Self, id: &str| {
            board
                .rails
                .iter()
                .find(|r| r.id == id)
                .is_some_and(|r| c.lane_asks(&board, r))
        };
        let fields: Vec<String> = self.rails.lanes.fields.keys().cloned().collect();
        let gone: Vec<String> = fields.into_iter().filter(|id| !asking(self, id)).collect();
        for id in gone {
            if let Some(field) = self.rails.lanes.fields.remove(&id)
                && field.input.read(cx).focus_handle(cx).is_focused(window)
            {
                window.focus(&self.focus, cx);
            }
        }
        let guessed: Vec<String> = self.rails.lanes.guesses.keys().cloned().collect();
        let stale: Vec<String> = guessed.into_iter().filter(|id| !asking(self, id)).collect();
        for id in stale {
            self.rails.lanes.guesses.remove(&id);
        }
    }

    /// The driver's `rails-ui` lanes (automation.rs): each lane that asks,
    /// its field's words and keyboard, its guesses, a draft under way, and
    /// the failure under it.
    pub(crate) fn lanes_report(&self, window: &Window, cx: &gpui::App) -> Vec<serde_json::Value> {
        use serde_json::json;
        let Some(board) = self.board.as_ref() else {
            return Vec::new();
        };
        board
            .rails
            .iter()
            .filter(|r| self.lane_asks(board, r))
            .map(|r| {
                let field = self.rails.lanes.fields.get(&r.id);
                let guesses = match self.rails.lanes.guesses.get(&r.id) {
                    Some(Guesses::Coming) => json!("coming"),
                    Some(Guesses::Here { guesses, .. }) => json!(guesses),
                    Some(Guesses::None { .. }) => json!([]),
                    None => serde_json::Value::Null,
                };
                let boxes: Vec<serde_json::Value> = self
                    .rails
                    .lane_boxes
                    .iter()
                    .filter(|(id, _, _)| id == &r.id)
                    .map(|(_, part, (x, y, w, h))| json!({ "part": part, "x": x, "y": y, "w": w, "h": h }))
                    .collect();
                json!({
                    "rail": r.id,
                    "name": r.name,
                    "text": field.map(|f| f.input.read(cx).value().to_string()),
                    "focused": field.is_some_and(|f| f.input.read(cx).focus_handle(cx).is_focused(window)),
                    "error": field.and_then(|f| f.error.clone()),
                    "drafting": self.rails.lanes.drafts.get(&r.id).map(|d| d.sentence.clone()),
                    "guesses": guesses,
                    "boxes": boxes,
                })
            })
            .collect()
    }
}

/// The field takes the keyboard once it has been drawn: a focus handle no
/// frame has drawn yet doesn't keep it.
pub(super) fn focus_soon(input: &Entity<InputState>, window: &mut Window) {
    let input = input.clone();
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, cx| {
            input.update(cx, |s, cx| s.focus(window, cx));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guess(label: &str) -> RailGuess {
        RailGuess {
            label: label.to_owned(),
            sentence: format!("{label}, please."),
        }
    }

    #[test]
    fn rail_174_guesses_go_first_from_the_last_up_then_the_explanation() {
        // Explanation 32 + 10, field 30, then 8 + rows of 26 six apart.
        let all = 32.0 + 10.0 + 30.0 + 8.0 + 3.0 * 26.0 + 2.0 * 6.0;
        assert_eq!(lane_fits(all, 32.0, 30.0, 3), (true, 3));
        assert_eq!(lane_fits(all - 1.0, 32.0, 30.0, 3), (true, 2));
        assert_eq!(lane_fits(32.0 + 10.0 + 30.0 + 8.0 + 26.0, 32.0, 30.0, 3), (true, 1));
        assert_eq!(lane_fits(32.0 + 10.0 + 30.0, 32.0, 30.0, 3), (true, 0));
        // Then the explanation; the field stays.
        assert_eq!(lane_fits(50.0, 32.0, 30.0, 3), (false, 0));
        // An error under the field counts with it.
        assert_eq!(lane_fits(all, 32.0, 30.0 + 6.0 + 16.0, 3), (true, 2));
    }

    #[test]
    fn rail_174_a_lane_asks_while_its_rail_is_empty_and_not_set_up() {
        let board: BoardSnapshot = serde_json::from_value(serde_json::json!({
            "project": { "id": "p", "name": "p", "repoPath": "/r", "color": "blue", "createdAt": 0 },
            "cards": [], "archive": { "x": 0, "y": 0, "w": 0, "h": 0 },
            "sections": [], "notes": [], "views": [], "ink": [],
        }))
        .unwrap();
        let rail = BoardRail::new("r", "Rail", 0.0, 0.0, 0.0);
        assert!(asks(&board, &rail, false));
        // Chips of tickets being prepared take its place.
        assert!(!asks(&board, &rail, true));
        // RAIL-173: set up, it doesn't ask.
        let set_up = BoardRail {
            does: Some("reviews each PR".into()),
            ..rail.clone()
        };
        assert!(!asks(&board, &set_up, false));
        let paced = BoardRail {
            pace: 1,
            ..rail.clone()
        };
        assert!(!asks(&board, &paced, false));
        // The first ticket takes its place.
        let mut with_ticket = board.clone();
        with_ticket.tickets.push(
            serde_json::from_value(serde_json::json!({
                "id": "t1", "number": 1, "title": "T", "brief": "B", "source": { "kind": "you" },
                "rail": "r", "status": "waiting", "since": 1, "createdAt": 1,
            }))
            .unwrap(),
        );
        assert!(!asks(&with_ticket, &rail, false));
    }

    #[test]
    fn rail_176_guesses_are_asked_once_and_again_a_minute_after_none_came() {
        let mut lanes = Lanes::default();
        let now = Instant::now();
        assert!(lanes.guesses_due("r", now));
        lanes.guesses.insert("r".into(), Guesses::Coming);
        assert!(!lanes.guesses_due("r", now));
        lanes.guesses_came("r", Some(vec![guess("Review the PRs")]), now);
        assert!(matches!(&lanes.guesses["r"], Guesses::Here { guesses, .. } if guesses.len() == 1));
        assert!(!lanes.guesses_due("r", now + Duration::from_secs(600)));
        // None, or a failure: the place is empty, and asked again after 60 s.
        lanes.guesses.insert("s".into(), Guesses::Coming);
        lanes.guesses_came("s", Some(Vec::new()), now);
        assert_eq!(lanes.guesses["s"], Guesses::None { at: now });
        assert!(!lanes.guesses_due("s", now + Duration::from_secs(59)));
        assert!(lanes.guesses_due("s", now + Duration::from_secs(60)));
        // An answer nobody waits for any more is dropped.
        lanes.guesses_came("gone", Some(vec![guess("Merge")]), now);
        assert!(!lanes.guesses.contains_key("gone"));
    }
}
