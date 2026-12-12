//! Selection asks, part 3 (spec 26 ASK-040…ASK-069): Claude's pick for an
//! ask from the selection bar, Answer, Change (part 6, `ask_change.rs`) or
//! Session; the chip in the bar that shows it and runs the ask again
//! another way; and the answer bubble, a Claude session kept off the board
//! whose replies show beside what was picked, with a reply line, `Keep as
//! note` and `Open as session`. This file holds the state and what it does;
//! `overlays/answer.rs` draws the bubble and `overlays/selection.rs` the
//! chip.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, ScrollHandle, Task, Window};
use nodus_board::compose::{ContextItem, Kind, with_context};
use nodus_board::geometry::Point;
use nodus_core::ChatSource;
use nodus_domain::markdown::strip_markdown;
use nodus_domain::{
    AskKind, AskPick, BoardNote, CreateSessionOptions, FolderColor, NodePatch, Rect, SessionCard, SessionEffort,
    SessionModel, SessionStatus, js, turn_answers,
};
use nodus_transcripts::chat::ChatLog;

use super::bar::{Place, ask_kind};
use super::canvas::BoardCanvas;
use super::layout::{stack_top, truncate};
use crate::usage::{Feature, Via};

/// How often the bubble reads what its session's transcript gained.
const POLL: Duration = Duration::from_millis(400);
/// ASK-057: how long after a question Claude may go unseen at work before
/// the bubble says it hasn't started.
const NOT_STARTED: Duration = Duration::from_secs(15);
/// ASK-060: a note kept from an answer: as wide as this, and as tall as its
/// words need between a note's height and this, in board units.
const NOTE_W: f64 = 320.0;
const NOTE_MAX_H: f64 = 640.0;

/// ASK-043: an ask that went to Claude's pick, while its chip is live: until
/// the next ask, or the selection changes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AskRun {
    pub id: u64,
    pub text: String,
    /// What was picked as it was asked: the selection's key, the box round
    /// it (board units), where a card goes beside it, and the context a
    /// session reads first (ASK-003), with the sessions picked.
    pub key: Vec<String>,
    pub bounds: Rect,
    pub at: Point,
    pub sources: Vec<SessionCard>,
    pub context: Vec<ContextItem>,
    /// What goes to Claude, counted (ASK-015), and its kind when it's one.
    pub count: usize,
    pub one: Option<Kind>,
    /// ASK-041: Claude's pick hasn't come back yet.
    pub picking: bool,
    /// What the ask ran as: the chip's lit segment, none while Claude picks.
    pub kind: Option<AskKind>,
    /// What it runs on: Claude's pick's model, or Settings' model and effort.
    pub model: Option<SessionModel>,
    pub effort: Option<SessionEffort>,
    /// Claude's line on why, for the lit segment's tooltip.
    pub reason: String,
    /// ASK-045: the session card the ask started as a Session, archived if
    /// it's switched away.
    pub card: Option<String>,
}

/// ASK-042: what an ask runs as, from Claude's pick: its kind and model, or
/// with no pick (the call failed, or took too long), a session on the model
/// and effort Settings give new sessions (`settings`), as ASK-031 starts one.
pub(crate) fn resolve_pick(
    pick: Option<&AskPick>,
    settings: (Option<SessionModel>, Option<SessionEffort>),
) -> (AskKind, Option<SessionModel>, Option<SessionEffort>) {
    match pick {
        Some(p) => (p.kind, Some(p.model), None),
        None => (AskKind::Session, settings.0, settings.1),
    }
}

/// ASK-045, ASK-088: what a click on the chip's `to` does with the ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Switch {
    /// It's lit already: nothing.
    Stay,
    /// Again as `to`, once what it did as it ran is undone: the change it
    /// made taken back (`take_back`: its step out of the history, its
    /// session stopped), the card it started archived, its bubble closed
    /// (its session archived).
    Again {
        to: AskKind,
        take_back: bool,
        archive: Option<String>,
        close_bubble: bool,
    },
}

/// ASK-045, ASK-088: the chip's `to` clicked, for `run`, whose bubble is up
/// when `bubble_up`. While Claude still picks, any segment runs it.
pub(crate) fn switch(run: &AskRun, to: AskKind, bubble_up: bool) -> Switch {
    if run.kind == Some(to) {
        return Switch::Stay;
    }
    Switch::Again {
        to,
        take_back: run.kind == Some(AskKind::Change),
        archive: run.card.clone(),
        close_bubble: bubble_up,
    }
}

/// ASK-041: what's picked in a few words, for Claude's pick: `3 notes, 1
/// session`, each kind once, in the order they come.
pub(crate) fn picked_words(kinds: &[Kind]) -> String {
    let mut counts: Vec<(Kind, usize)> = Vec::new();
    for kind in kinds {
        match counts.iter_mut().find(|(k, _)| k == kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((*kind, 1)),
        }
    }
    counts
        .iter()
        .map(|(k, n)| format!("{n} {}{}", k.word(), if *n == 1 { "" } else { "s" }))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The kinds of what goes to Claude, a shape, picture or ink mark each.
fn context_kinds(items: &[ContextItem]) -> Vec<Kind> {
    items
        .iter()
        .flat_map(|i| match i {
            ContextItem::Area { things, .. } => things.iter().map(|t| t.kind).collect(),
            other if other.count() > 0 => other.kind().into_iter().collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// ASK-056: what the bubble says while Claude works on its first answer:
/// `Reading the 3 you picked…`, `Reading the note you picked…`; then
/// `Thinking…` for each reply.
pub(crate) fn thinking_words(first: bool, count: usize, one: Option<Kind>) -> String {
    match (first, count, one) {
        (false, ..) | (true, 0, _) => "Thinking…".into(),
        (true, 1, Some(kind)) => format!("Reading the {} you picked…", kind.word()),
        (true, n, _) => format!("Reading the {n} you picked…"),
    }
}

/// What the bubble shows under a question (ASK-055, ASK-057).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Said<'a> {
    /// Claude is at work on it: the board's thinking look.
    Thinking,
    /// Its answer, as Markdown.
    Answer(&'a str),
    /// Claude asks something only its session can show.
    NeedsYou,
    /// Its turn ended with no words.
    Nothing,
}

/// The session behind the bubble, as the board has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Behind {
    pub status: SessionStatus,
    pub live: bool,
    /// It was seen at work since the last question went.
    pub worked: bool,
}

/// ASK-055, ASK-057: each question and what's said under it. Earlier ones
/// have their answers from the transcript (`answers`, a turn each). The
/// last is thought about while its session works, or hasn't been seen at
/// work since it was asked while it runs; then it has its answer, or none.
/// A session waiting on the user needs them.
pub(crate) fn bubble_turns<'a>(
    questions: &'a [String],
    answers: &'a [Option<String>],
    behind: Behind,
) -> Vec<(&'a str, Said<'a>)> {
    let said = |i: usize| answers.get(i).and_then(Option::as_deref);
    let last = questions.len().saturating_sub(1);
    questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let s = if i < last {
                said(i).map_or(Said::Nothing, Said::Answer)
            } else if behind.live && behind.status == SessionStatus::Waiting {
                Said::NeedsYou
            } else if behind.status == SessionStatus::Working || (!behind.worked && behind.live) {
                Said::Thinking
            } else {
                said(i).map_or(Said::Nothing, Said::Answer)
            };
            (q.as_str(), s)
        })
        .collect()
}

/// ASK-060: a note's size for `text`, kept from an answer: 320 wide, and as
/// tall as its lines need (about 34 letters to a 21-unit line, and its
/// padding), a note's height at least and 640 at most, in board units.
pub(crate) fn note_size_for(text: &str) -> (f64, f64) {
    let lines: usize = text.lines().map(|l| l.chars().count() / 34 + 1).sum();
    let h = 48.0 + lines as f64 * 21.0;
    (NOTE_W, h.clamp(nodus_board::geometry::NOTE_H, NOTE_MAX_H))
}

/// ASK-050…ASK-063: the bubble beside what was picked, and the session
/// behind it.
pub(crate) struct AnswerBubble {
    /// The ask it answers (`AskRun::id`).
    pub id: u64,
    /// The box round what was picked (board units): the bubble sits beside
    /// it, and its session's card goes beside it when opened (ASK-061).
    pub anchor: Rect,
    /// What was asked, the first question then each reply.
    pub questions: Vec<String>,
    /// What the first answer's thinking says (ASK-056).
    pub first_words: String,
    /// Its session, once started; why it couldn't start.
    pub session_id: Option<String>,
    pub error: Option<String>,
    /// Claude's answers in the transcript, a turn each (ASK-055).
    pub answers: Vec<Option<String>>,
    /// Its session was seen at work since the last question went, which
    /// went `asked_at`; ASK-057: it wasn't, [`NOT_STARTED`] after.
    pub worked: bool,
    pub asked_at: Instant,
    pub slow: bool,
    /// Its top left on the board as last drawn, and its height in px.
    pub drawn_at: Option<Point>,
    pub height: Rc<Cell<f32>>,
    pub scroll: ScrollHandle,
    /// How many turns it showed last, to follow the newest.
    pub shown: usize,
    _poll: Option<Task<()>>,
}

impl AnswerBubble {
    fn new(run: &AskRun) -> Self {
        Self::asked(
            run.id,
            run.bounds,
            run.text.clone(),
            thinking_words(true, run.count, run.one),
        )
    }

    /// The bubble for the ask `id` about what's in `anchor`, asked `text`.
    pub(super) fn asked(id: u64, anchor: Rect, text: String, first_words: String) -> Self {
        Self {
            id,
            anchor,
            questions: vec![text],
            first_words,
            session_id: None,
            error: None,
            answers: Vec::new(),
            worked: false,
            asked_at: Instant::now(),
            slow: false,
            drawn_at: None,
            height: Rc::new(Cell::new(0.0)),
            scroll: ScrollHandle::new(),
            shown: 0,
            _poll: None,
        }
    }

    /// Its last answer, for `Keep as note` (ASK-060).
    pub fn last_answer(&self) -> Option<&str> {
        self.answers
            .get(self.questions.len().saturating_sub(1))
            .and_then(Option::as_deref)
            .filter(|a| !js::trim(a).is_empty())
    }
}

impl BoardCanvas {
    /// ASK-043: the ask whose chip is live: while what's picked is what was
    /// picked when it was asked. Another selection ends it.
    pub(crate) fn live_ask(&mut self) -> Option<&AskRun> {
        let key = self.selection_key();
        if self.overlays.ask_run.as_ref().is_some_and(|r| r.key != key) {
            self.overlays.ask_run = None;
        }
        self.overlays.ask_run.as_ref()
    }

    /// The session behind the bubble, as the board has it now.
    pub(crate) fn behind_bubble(&self) -> Option<Behind> {
        let b = self.overlays.answer.as_ref()?;
        let card = b.session_id.as_deref().and_then(|id| self.any_card(id));
        Some(match card {
            Some(card) => Behind {
                status: card.status,
                live: card.live,
                worked: b.worked || card.status == SessionStatus::Working,
            },
            // Starting: it's thought about.
            None if b.error.is_none() => Behind {
                status: SessionStatus::Working,
                live: true,
                worked: false,
            },
            None => Behind {
                status: SessionStatus::Done,
                live: false,
                worked: true,
            },
        })
    }

    /// ASK-040, ASK-041: an ask that goes to Claude's pick: the chip shows,
    /// unlit, while Haiku picks, then lights what it picked and the ask
    /// runs so (ASK-042). A bubble up from an earlier ask goes (ASK-063).
    pub(crate) fn pick_ask(&mut self, text: String, bounds: Rect, at: Point, cx: &mut Context<'_, Self>) {
        self.close_answer(cx);
        self.overlays.ask_seq += 1;
        let id = self.overlays.ask_seq;
        let (sources, context) = self.bar_context(Some(&self.state.read(cx).docs));
        let (count, one) = self.ask_context_count();
        let words = picked_words(&context_kinds(&context));
        self.overlays.ask_run = Some(AskRun {
            id,
            text: text.clone(),
            key: self.selection_key(),
            bounds,
            at,
            sources,
            context,
            count,
            one,
            picking: true,
            kind: None,
            model: None,
            effort: None,
            reason: String::new(),
            card: None,
        });
        let project = self.board.as_ref().map(|b| b.project.name.clone()).unwrap_or_default();
        let nodus = self.state.read(cx).nodus.clone();
        cx.spawn(async move |this, cx| {
            let pick = nodus.capture().pick_ask(&text, &project, &words).await.ok().flatten();
            let _ = this.update(cx, |c, cx| c.picked_ask(id, pick, cx));
        })
        .detach();
        cx.notify();
    }

    /// ASK-042: Claude's pick came back: the ask runs as it says, unless
    /// the chip was clicked meanwhile or another ask took its place. The
    /// ask is counted as it runs (29 USAGE-101).
    fn picked_ask(&mut self, id: u64, pick: Option<AskPick>, cx: &mut Context<'_, Self>) {
        let settings = self.settings_model(cx);
        let Some(run) = self.overlays.ask_run.as_mut().filter(|r| r.id == id && r.picking) else {
            return;
        };
        let (kind, model, effort) = resolve_pick(pick.as_ref(), settings);
        run.picking = false;
        run.model = model;
        run.effort = effort;
        run.reason = pick.map(|p| p.reason).unwrap_or_default();
        self.used(Feature::SelectionAsk, Via::Selection, Some(ask_kind(kind)), cx);
        self.run_ask_as(kind, cx);
    }

    /// ASK-045: a click on the chip's `to`: the ask runs again that way.
    /// Clicked while Claude still picks, it runs so, on Settings' model,
    /// and the pick is dropped: the ask is counted then, as it runs (29
    /// USAGE-101).
    pub(crate) fn ask_switch(&mut self, to: AskKind, cx: &mut Context<'_, Self>) {
        let settings = self.settings_model(cx);
        if self.live_ask().is_none() {
            return;
        }
        if let Some(run) = self.overlays.ask_run.as_mut().filter(|r| r.picking) {
            run.picking = false;
            (run.model, run.effort) = settings;
            self.used(Feature::SelectionAsk, Via::Selection, Some(ask_kind(to)), cx);
        }
        self.run_ask_as(to, cx);
    }

    /// Runs the live ask as `to` (ASK-045, ASK-046, ASK-088).
    fn run_ask_as(&mut self, to: AskKind, cx: &mut Context<'_, Self>) {
        let Some(run) = self.overlays.ask_run.clone() else {
            return;
        };
        let bubble_up = self.overlays.answer.as_ref().is_some_and(|b| b.id == run.id);
        let Switch::Again {
            to,
            take_back,
            archive,
            close_bubble,
        } = switch(&run, to, bubble_up)
        else {
            return;
        };
        // ASK-088: what the ask did as it ran is undone first.
        if take_back {
            self.take_back_change(run.id, cx);
        }
        if let Some(card) = archive {
            self.archive_quietly(&[card], cx);
        }
        if close_bubble {
            self.close_answer(cx);
        }
        if let Some(r) = self.overlays.ask_run.as_mut() {
            r.kind = Some(to);
            r.card = None;
        }
        match to {
            AskKind::Answer => self.open_answer(&run, cx),
            AskKind::Change => self.run_change(&run, cx),
            AskKind::Session => {
                // ASK-046: as part 2 starts it, the selection kept for the chip.
                let given = (run.sources.clone(), run.context.clone());
                let started = self.start_bar_card(
                    &run.text,
                    &[],
                    &[],
                    Place::Beside { at: run.at, keep: true },
                    run.model,
                    run.effort,
                    Some(given),
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    let card = started.await;
                    let _ = this.update(cx, |c, cx| {
                        match c.overlays.ask_run.as_mut().filter(|r| r.id == run.id) {
                            Some(r) if r.kind == Some(AskKind::Session) => r.card = card,
                            // Switched away while it started: it goes.
                            Some(_) => {
                                if let Some(card) = card {
                                    c.archive_quietly(&[card], cx);
                                }
                            }
                            // The chip went (another ask, another selection): it stays.
                            None => {}
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// ASK-052, ASK-082: how the session behind an ask's bubble or change
    /// starts: on the context as it was when asked and the text, named for
    /// the text's first line, beside what was picked, on the pick's model.
    pub(super) fn ask_session(run: &AskRun) -> CreateSessionOptions {
        CreateSessionOptions {
            x: js::round(run.at.x),
            y: js::round(run.at.y),
            name: Some(truncate(run.text.split('\n').next().unwrap_or_default(), 64)),
            initial_prompt: Some(with_context(&run.context, &run.text)),
            parents: (!run.sources.is_empty()).then(|| run.sources.iter().map(|c| c.node.session_id.clone()).collect()),
            model: run.model.map(|m| m.as_str().to_owned()),
            effort: run.effort.map(|e| e.as_str().to_owned()),
            ..CreateSessionOptions::default()
        }
    }

    /// ASK-050, ASK-052: the bubble for `run`, and its session started off
    /// the board on the selection's context and the text, on the model the
    /// pick gave (ASK-042).
    fn open_answer(&mut self, run: &AskRun, cx: &mut Context<'_, Self>) {
        self.close_answer(cx);
        self.overlays.answer = Some(AnswerBubble::new(run));
        let opts = Self::ask_session(run);
        let nodus = self.state.read(cx).nodus.clone();
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        let bubble = run.id;
        cx.spawn(async move |this, cx| {
            let created = crate::board::on_core(&rt, async move {
                nodus.sessions().create_answer(&project_id, &opts, false).await
            })
            .await;
            let _ = this.update(cx, |c, cx| {
                let open = c.overlays.answer.as_ref().is_some_and(|b| b.id == bubble);
                match created {
                    Ok(card) => {
                        let id = card.node.session_id.clone();
                        c.state.update(cx, |s, cx| s.upsert_card(card, cx));
                        if open {
                            if let Some(b) = c.overlays.answer.as_mut() {
                                b.session_id = Some(id);
                            }
                            c.poll_answer(cx);
                        } else {
                            // ASK-063: closed while it started.
                            c.archive_quietly(&[id], cx);
                        }
                    }
                    Err(err) if open => {
                        if let Some(b) = c.overlays.answer.as_mut() {
                            b.error = Some(format!("Couldn’t start Claude: {}", err.ipc_message()));
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// ASK-055: reads what the bubble's session's transcript gained, off
    /// the main thread, every [`POLL`] while the bubble is up.
    pub(super) fn poll_answer(&mut self, cx: &mut Context<'_, Self>) {
        let Some(b) = self.overlays.answer.as_ref() else {
            return;
        };
        let (bubble, Some(session)) = (b.id, b.session_id.clone()) else {
            return;
        };
        let nodus = self.state.read(cx).nodus.clone();
        let Some(ChatSource::File(file, owner)) = nodus.sessions().chat_source(&self.project_id, &session) else {
            return;
        };
        let log = Arc::new(Mutex::new(ChatLog::new(file, owner)));
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let reading = Arc::clone(&log);
                let (changed, entries) = cx
                    .background_spawn(async move {
                        let mut log = reading.lock().unwrap_or_else(PoisonError::into_inner);
                        let changed = log.refresh();
                        (changed, log.snapshot())
                    })
                    .await;
                let up = this
                    .update(cx, |c, cx| {
                        let working = c.any_card(&session).is_some_and(|k| k.status == SessionStatus::Working);
                        let Some(b) = c.overlays.answer.as_mut().filter(|b| b.id == bubble) else {
                            return false;
                        };
                        b.worked |= working;
                        if changed {
                            b.answers = turn_answers(&entries);
                            cx.notify();
                        }
                        // ASK-057: not seen at work a while after it was asked.
                        let slow = !b.worked && b.asked_at.elapsed() >= NOT_STARTED;
                        if slow != b.slow {
                            b.slow = slow;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !up {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        });
        if let Some(b) = self.overlays.answer.as_mut() {
            b._poll = Some(poll);
        }
    }

    /// ASK-058: the reply line's text, sent into the bubble's session as
    /// the next question; nothing while Claude is at work on the last.
    pub(crate) fn answer_reply(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let busy = self.answer_busy();
        let Some(b) = self.overlays.answer.as_mut() else {
            return;
        };
        let (Some(field), Some(session)) = (self.overlays.answer_field.clone(), b.session_id.clone()) else {
            return;
        };
        let text = js::trim(&field.read(cx).value()).to_owned();
        if text.is_empty() || busy {
            return;
        }
        b.questions.push(text.clone());
        b.worked = false;
        b.asked_at = Instant::now();
        b.slow = false;
        field.update(cx, |s, cx| s.set_value("", window, cx));
        let nodus = self.state.read(cx).nodus.clone();
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        let bubble = b.id;
        cx.spawn(async move |this, cx| {
            let sent = crate::board::on_core(
                &rt,
                async move { nodus.sessions().send(&project_id, &session, &text).await },
            )
            .await;
            if let Err(err) = sent {
                let _ = this.update(cx, |c, cx| {
                    if let Some(b) = c.overlays.answer.as_mut().filter(|b| b.id == bubble) {
                        b.questions.pop();
                        b.worked = true;
                    }
                    c.show_toast(format!("Couldn’t send it: {}", err.ipc_message()), cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Whether Claude is at work on the bubble's last question, or it
    /// can't take another (ASK-058).
    pub(crate) fn answer_busy(&self) -> bool {
        let (Some(b), Some(behind)) = (self.overlays.answer.as_ref(), self.behind_bubble()) else {
            return true;
        };
        b.session_id.is_none()
            || matches!(
                bubble_turns(&b.questions, &b.answers, behind).last(),
                Some((_, Said::Thinking | Said::NeedsYou))
            )
    }

    /// ASK-060: `Keep as note`: the bubble's last answer as a yellow note in
    /// its place, sized for its words; the bubble then closes (ASK-062).
    pub(crate) fn keep_answer(&mut self, cx: &mut Context<'_, Self>) {
        // Not while Claude is at work: its words so far aren't the answer.
        if self.answer_busy() {
            return;
        }
        let Some(b) = self.overlays.answer.as_ref() else {
            return;
        };
        // A note's words are plain: the answer's Markdown marks go (CARD-027).
        let Some(text) = b.last_answer().map(|a| js::trim(&strip_markdown(a)).to_owned()) else {
            return;
        };
        let at = b.drawn_at.unwrap_or(Point {
            x: b.anchor.x + b.anchor.w + 32.0,
            y: b.anchor.y,
        });
        let (w, h) = note_size_for(&text);
        let note = BoardNote {
            id: uuid::Uuid::new_v4().to_string(),
            text,
            color: FolderColor::Yellow,
            x: js::round(at.x),
            y: js::round(at.y),
            w: Some(w),
            h: Some(js::round(h)),
            session_id: None,
            from: None,
            from_project: None,
            from_title: None,
            created_at: crate::parity::now_ms(cx),
            extra: serde_json::Map::new(),
        };
        self.state.update(cx, |s, cx| s.save_note(note, cx));
        self.close_answer(cx);
    }

    /// ASK-061: `Open as session`: the bubble's session comes onto the
    /// board beside what was picked, as the coordinator's `Show on board`
    /// does (COORD-051), and the board moves to it; the bubble closes, its
    /// session kept.
    pub(crate) fn open_answer_as_session(&mut self, cx: &mut Context<'_, Self>) {
        let Some(session) = self.overlays.answer.as_ref().and_then(|b| b.session_id.clone()) else {
            return;
        };
        let Some(b) = self.overlays.answer.take() else {
            return;
        };
        let at = self.picked(b.anchor, cx).beside;
        let nodus = self.state.read(cx).nodus.clone();
        match nodus.sessions().show_answer(&self.project_id, &session, at) {
            Ok(()) => self.state.update(cx, |s, cx| s.show_node(session, cx)),
            Err(err) => {
                self.overlays.answer = Some(b);
                self.show_toast(format!("Couldn’t open it: {}", err.ipc_message()), cx);
            }
        }
        cx.notify();
    }

    /// ASK-062, ASK-063: the bubble closes (✕, Esc, a new ask), and its
    /// session is archived, where it stays. False when none was up.
    pub(crate) fn close_answer(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(b) = self.overlays.answer.take() else {
            return false;
        };
        if let Some(id) = b.session_id {
            self.archive_quietly(&[id], cx);
        }
        cx.notify();
        true
    }

    /// ASK-064: answer bubbles' sessions left off the board (the app quit,
    /// or the board went, while a bubble was up) go to the archive as the
    /// board opens, when no bubble is up yet.
    pub(crate) fn archive_left_answers(&mut self, cx: &mut Context<'_, Self>) {
        let up = self.overlays.answer.as_ref().and_then(|b| b.session_id.as_deref());
        let left: Vec<String> = self
            .source
            .iter()
            .flat_map(|b| &b.cards)
            .filter(|c| c.node.answer_bubble() && !c.node.archived && Some(c.node.session_id.as_str()) != up)
            .map(|c| c.node.session_id.clone())
            .collect();
        if !left.is_empty() {
            self.archive_quietly(&left, cx);
        }
    }

    /// Cards archived without asking first, running or not: those an ask
    /// started and the user switched away from, or a bubble's or change's
    /// session.
    pub(super) fn archive_quietly(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        let Some(top) = self.board.as_ref().map(|b| stack_top(b.archive)) else {
            return;
        };
        let patches = ids
            .iter()
            .map(|id| NodePatch {
                session_id: id.clone(),
                x: Some(top.x),
                y: Some(top.y),
                archived: Some(true),
                ..NodePatch::default()
            })
            .collect();
        self.patch_cards(patches, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: Option<AskKind>, card: Option<&str>) -> AskRun {
        AskRun {
            id: 1,
            text: "what do these have in common?".into(),
            key: vec!["a".into()],
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 100.0,
            },
            at: Point { x: 132.0, y: 0.0 },
            sources: Vec::new(),
            context: Vec::new(),
            count: 3,
            one: None,
            picking: kind.is_none(),
            kind,
            model: Some(SessionModel::Haiku),
            effort: None,
            reason: String::new(),
            card: card.map(str::to_owned),
        }
    }

    #[test]
    fn ask_042_the_pick_runs_on_its_model_and_with_none_a_session_on_the_settings_model() {
        let pick = AskPick {
            kind: AskKind::Answer,
            model: SessionModel::Haiku,
            reason: "A question.".into(),
        };
        let settings = (Some(SessionModel::Opus), Some(SessionEffort::High));
        assert_eq!(
            resolve_pick(Some(&pick), settings),
            (AskKind::Answer, Some(SessionModel::Haiku), None)
        );
        assert_eq!(
            resolve_pick(None, settings),
            (AskKind::Session, Some(SessionModel::Opus), Some(SessionEffort::High))
        );
        assert_eq!(resolve_pick(None, (None, None)), (AskKind::Session, None, None));
    }

    fn again(to: AskKind, take_back: bool, archive: Option<&str>, close_bubble: bool) -> Switch {
        Switch::Again {
            to,
            take_back,
            archive: archive.map(str::to_owned),
            close_bubble,
        }
    }

    #[test]
    fn ask_045_switching_answer_to_session_closes_the_bubble() {
        let r = run(Some(AskKind::Answer), None);
        assert_eq!(
            switch(&r, AskKind::Session, true),
            again(AskKind::Session, false, None, true)
        );
        // The bubble was closed already (✕, Keep as note): just the card.
        assert_eq!(
            switch(&r, AskKind::Session, false),
            again(AskKind::Session, false, None, false)
        );
        assert_eq!(switch(&r, AskKind::Answer, true), Switch::Stay, "lit already");
    }

    #[test]
    fn ask_045_switching_session_to_answer_archives_the_card_it_started() {
        let r = run(Some(AskKind::Session), Some("card-1"));
        assert_eq!(
            switch(&r, AskKind::Answer, false),
            again(AskKind::Answer, false, Some("card-1"), false)
        );
        assert_eq!(switch(&r, AskKind::Session, false), Switch::Stay);
        // Its card couldn't start: nothing to archive.
        let r = run(Some(AskKind::Session), None);
        assert_eq!(
            switch(&r, AskKind::Answer, false),
            again(AskKind::Answer, false, None, false)
        );
    }

    #[test]
    fn ask_045_while_claude_picks_any_segment_runs_it() {
        let r = run(None, None);
        for to in AskKind::ALL {
            assert_eq!(switch(&r, to, false), again(to, false, None, false));
        }
    }

    #[test]
    fn ask_088_switching_away_from_change_takes_it_back_first() {
        let r = run(Some(AskKind::Change), None);
        assert_eq!(
            switch(&r, AskKind::Answer, false),
            again(AskKind::Answer, true, None, false)
        );
        assert_eq!(
            switch(&r, AskKind::Session, false),
            again(AskKind::Session, true, None, false)
        );
        // It answered in words instead: its bubble closes too.
        assert_eq!(
            switch(&r, AskKind::Session, true),
            again(AskKind::Session, true, None, true)
        );
        assert_eq!(switch(&r, AskKind::Change, false), Switch::Stay, "lit already");
    }

    #[test]
    fn ask_088_switching_to_change_closes_the_bubble_or_archives_the_card() {
        let answer = run(Some(AskKind::Answer), None);
        assert_eq!(
            switch(&answer, AskKind::Change, true),
            again(AskKind::Change, false, None, true)
        );
        let session = run(Some(AskKind::Session), Some("card-1"));
        assert_eq!(
            switch(&session, AskKind::Change, false),
            again(AskKind::Change, false, Some("card-1"), false)
        );
    }

    #[test]
    fn ask_041_what_is_picked_in_a_few_words() {
        assert_eq!(
            picked_words(&[Kind::Note, Kind::Session, Kind::Note, Kind::Note]),
            "3 notes, 1 session"
        );
        assert_eq!(picked_words(&[Kind::Ink]), "1 ink mark");
        assert_eq!(picked_words(&[]), "");
    }

    #[test]
    fn ask_056_the_thinking_words() {
        assert_eq!(thinking_words(true, 3, None), "Reading the 3 you picked…");
        assert_eq!(
            thinking_words(true, 1, Some(Kind::Note)),
            "Reading the note you picked…"
        );
        assert_eq!(thinking_words(true, 0, None), "Thinking…");
        assert_eq!(thinking_words(false, 3, None), "Thinking…");
    }

    fn behind(status: SessionStatus, worked: bool) -> Behind {
        Behind {
            status,
            live: true,
            worked,
        }
    }

    #[test]
    fn ask_057_the_last_question_is_thought_about_until_its_turn_ends() {
        let qs = vec!["what?".to_owned(), "and then?".to_owned()];
        let answers = vec![Some("This.".to_owned())];
        // Sent, not yet seen at work: thinking, the first answer shown.
        let turns = bubble_turns(&qs, &answers, behind(SessionStatus::Done, false));
        assert_eq!(
            turns,
            vec![("what?", Said::Answer("This.")), ("and then?", Said::Thinking)]
        );
        // At work, with words on the way: still thinking.
        let partial = vec![Some("This.".to_owned()), Some("Let me look".to_owned())];
        let turns = bubble_turns(&qs, &partial, behind(SessionStatus::Working, true));
        assert_eq!(turns[1], ("and then?", Said::Thinking));
        // Its turn ended: its answer.
        let done = vec![Some("This.".to_owned()), Some("That.".to_owned())];
        let turns = bubble_turns(&qs, &done, behind(SessionStatus::Done, true));
        assert_eq!(turns[1], ("and then?", Said::Answer("That.")));
        // Ended with no words.
        let turns = bubble_turns(&qs, &answers, behind(SessionStatus::Done, true));
        assert_eq!(turns[1], ("and then?", Said::Nothing));
    }

    #[test]
    fn ask_057_a_waiting_or_stopped_session() {
        let qs = vec!["what?".to_owned()];
        let turns = bubble_turns(&qs, &[], behind(SessionStatus::Waiting, true));
        assert_eq!(turns, vec![("what?", Said::NeedsYou)]);
        // Its process went before it answered.
        let stopped = Behind {
            status: SessionStatus::Done,
            live: false,
            worked: false,
        };
        assert_eq!(bubble_turns(&qs, &[], stopped), vec![("what?", Said::Nothing)]);
    }

    #[test]
    fn ask_063_a_kept_note_is_as_tall_as_its_words_need() {
        assert_eq!(note_size_for("Short."), (320.0, nodus_board::geometry::NOTE_H));
        let long = "word ".repeat(400);
        assert_eq!(note_size_for(&long).1, 640.0);
        let lines = "a\n".repeat(14);
        let (_, h) = note_size_for(&lines);
        assert!(h > nodus_board::geometry::NOTE_H && h < 640.0, "{h}");
    }
}
