//! Growing the next rail from an arrow (spec 23 RAIL-190…RAIL-192): a link
//! drawn out of a rail's right port and let go on nothing stays where it
//! ends, and `Next after <rail>` opens there, with Claude's guesses at the
//! next rail (`rails:suggest` with `next`), `Describe it…` and `Empty rail`.
//! A pick makes the rail at the arrow's end, held by the arrow, and drafts
//! it (`rails:draft-rail`), all one step ⌘Z takes back. The lane the new
//! rail asks with is `rail_lane.rs`'s.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::component::input::{InputEvent, InputState};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, CursorStyle, ElementId, Entity, Focusable as _, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Point as GPoint,
    StatefulInteractiveElement, Styled, StyledText, Subscription, Window, div, px,
};
use nodus_board::drawing::Change;
use nodus_board::geometry::{Point, Size};
use nodus_board::ink_draw::Pt;
use nodus_core::CommandResult;
use nodus_domain::{BoardLink, BoardRail, InkColor, LinkEnd, Transfer, js};

use super::canvas::BoardCanvas;
use super::cards::ticket;
use super::overlays::add_bar::CanvasBox;
use super::overlays::ink::edges::BAR_ROW;
use super::rail_lane::{FIELD_MAX, GUESS_STAGGER_MS, Guesses, focus_soon};
use crate::components::frosted::frosted;
use crate::components::icon::{Icon, icon};
use crate::components::tooltip::native_tooltip;
use crate::components::tween::enter;
use crate::theme::tokens::*;
use crate::theme::{self, ai, fonts, motion};
use crate::usage::Via;

/// RAIL-190: what the menu says while the guesses come, and its rows.
pub const THINKING: &str = "Thinking of next rails…";
pub const DESCRIBE: &str = "Describe it…";
pub const EMPTY: &str = "Empty rail";
/// RAIL-191: `Describe it…`'s field.
pub const PLACEHOLDER: &str = "What does the next rail do?";

/// RAIL-190: the menu's width, how far right of the arrow's end it opens,
/// and how far it keeps inside the canvas, in px.
pub const MENU_W: f32 = 260.0;
const OUT: f32 = 8.0;
const KEEP_IN: f32 = 8.0;
/// The board's menus' padding, rows and separators (UI-158…UI-167), and
/// this menu's heading, guess rows and field, in px.
const PAD: f32 = 5.0;
const HEADING_H: f32 = 22.0;
const GUESS_H: f32 = 40.0;
const ROW_H: f32 = 26.0;
const SEPARATOR_H: f32 = 9.0;
const FIELD_H: f32 = 30.0;
const FIELD_PAD: f32 = 4.0;
/// Where a row's words start: after the icon's column, as the board's
/// menus have it.
const ROW_PAD_L: f32 = 6.0;
const ROW_PAD_R: f32 = 10.0;
const ICON_COL: f32 = 16.0;
const ICON_GAP: f32 = 8.0;

/// RAIL-190: the menu's heading.
pub fn heading(rail: &str) -> String {
    format!("Next after {rail}")
}

/// One of the menu's choices.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Pick {
    /// A guess, by the sentence it stands for.
    Guess(String),
    Describe,
    Empty,
}

/// RAIL-190: what can be picked, in order: the guesses that came (up to
/// three), then `Describe it…` and `Empty rail`. Claude's look while they
/// come can't be.
pub(crate) fn picks(guesses: Option<&Guesses>) -> Vec<Pick> {
    let mut out: Vec<Pick> = match guesses {
        Some(Guesses::Here { guesses, .. }) => guesses
            .iter()
            .take(3)
            .map(|g| Pick::Guess(g.sentence.clone()))
            .collect(),
        _ => Vec::new(),
    };
    out.extend([Pick::Describe, Pick::Empty]);
    out
}

/// RAIL-190: where ↑ or ↓ moves the lit choice among `picks`: with none
/// lit, ↓ lights the first and ↑ the last; it stays put at an end, as the
/// board's other menus do (UI-342). The checks menu's rows step so too
/// (28 CHECK-101).
pub(crate) fn step<P: PartialEq + Clone>(picks: &[P], hot: Option<&P>, key: &str) -> Option<P> {
    let last = picks.len().checked_sub(1)?;
    let at = hot.and_then(|h| picks.iter().position(|p| p == h));
    let next = match (at, key) {
        (None, "up") => last,
        (None, _) => 0,
        (Some(i), "up") => i.saturating_sub(1),
        (Some(i), _) => (i + 1).min(last),
    };
    picks.get(next).cloned()
}

/// RAIL-190: the menu's top-left on the canvas: 8 px right of the arrow's
/// end (`end`, canvas px) and level with it, or left of it when there's no
/// room, and kept on the canvas, clear of the prompt bar's row.
pub(crate) fn menu_origin(end: (f32, f32), size: (f32, f32), canvas: (f32, f32)) -> (f32, f32) {
    let (w, h) = size;
    let (cw, ch) = canvas;
    let right = end.0 + OUT;
    let x = if right + w <= cw - KEEP_IN {
        right
    } else {
        end.0 - OUT - w
    };
    let x = x.min(cw - KEEP_IN - w).max(KEEP_IN);
    let y = end.1.min(ch - BAR_ROW - h).max(KEEP_IN);
    (x, y)
}

/// RAIL-191: the new rail's top-left, so the middle of its left side, its
/// left port, sits on the arrow's end, rounded.
pub(crate) fn rail_spot(end: Pt) -> Point {
    Point {
        x: js::round(end[0]),
        y: js::round(end[1] - BoardRail::H / 2.0),
    }
}

/// RAIL-192: the history's key for a rail the arrow out made, whose draft
/// joins its step when it lands (as a session's turn does, BOARD-197).
fn step_key(rail: &str) -> String {
    format!("rail-grow:{rail}")
}

/// `Describe it…`'s field (RAIL-191).
pub(crate) struct GrowField {
    pub input: Entity<InputState>,
    _sub: Subscription,
}

/// RAIL-190: the arrow let go on nothing, held where it ends while its
/// menu is up.
pub(crate) struct Grow {
    /// The rail it's drawn from, and where it ends, in board units.
    pub rail: String,
    pub end: Pt,
    /// The shapes' colour it was drawn in (LINK-010).
    pub color: InkColor,
    /// The choice lit by the pointer or the arrow keys.
    pub hot: Option<Pick>,
    /// RAIL-191: `Describe it…` turned the rows into a field.
    pub describe: bool,
    pub field: Option<GrowField>,
    /// A pick went to the core: the menu's gone, the arrow stays until
    /// the rail is made.
    pub making: bool,
    /// Bumped each time one opens, so each fades in.
    serial: u64,
}

/// What the canvas keeps for the arrow out.
#[derive(Default)]
pub(crate) struct Growing {
    pub menu: Option<Grow>,
    serial: u64,
    /// RAIL-179: the guesses at the next rail after each rail, and the
    /// rails they're being asked for now.
    pub next: HashMap<String, Guesses>,
    asking: HashSet<String>,
    /// RAIL-192: the step of each rail the arrow out made, by the rail,
    /// that its draft joins when it lands.
    pub steps: HashMap<String, String>,
    /// The menu as last drawn, in canvas px: its box, and its choices'
    /// (the field's as `field`).
    pub drawn: Option<CanvasBox>,
    pub rows: Vec<(String, CanvasBox)>,
}

impl Growing {
    /// RAIL-179: a run's answer to the next guesses for `rail`. Guesses
    /// that are the same as those up keep easing in as they were; none, or
    /// a failure, leaves no row.
    pub fn next_came(&mut self, rail: &str, answer: Option<Vec<nodus_core::RailGuess>>, now: Instant) {
        self.asking.remove(rail);
        let next = match answer.filter(|g| !g.is_empty()) {
            Some(guesses) => match self.next.get(rail) {
                Some(Guesses::Here { guesses: up, .. }) if *up == guesses => return,
                _ => Guesses::Here { guesses, at: now },
            },
            None => Guesses::None { at: now },
        };
        self.next.insert(rail.to_owned(), next);
    }
}

impl BoardCanvas {
    /// RAIL-179: a drag from a rail's right port started: the next rails'
    /// guesses are asked for at once, so they're often there when it's let
    /// go. Those already here stay up while the core answers again (its
    /// kept answer, unless the board's rails changed).
    pub(crate) fn ask_next_guesses(&mut self, rail: &str, cx: &mut Context<'_, Self>) {
        if self.rails_locked() || self.rail_setup_off || !self.rails.grow.asking.insert(rail.to_owned()) {
            return;
        }
        if !matches!(self.rails.grow.next.get(rail), Some(Guesses::Here { .. })) {
            self.rails.grow.next.insert(rail.to_owned(), Guesses::Coming);
        }
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, rail_id) = (self.project_id.clone(), rail.to_owned());
        let id = rail_id.clone();
        cx.spawn(async move |this, cx| {
            let answer = crate::board::on_core(
                &rt,
                async move { nodus.rails().suggest(&project_id, &rail_id, true).await },
            )
            .await;
            let _ = this.update(cx, |c, cx| {
                c.rails
                    .grow
                    .next_came(&id, answer.ok().map(|a| a.guesses), Instant::now());
                cx.notify();
            });
        })
        .detach();
    }

    /// RAIL-190: the arrow from `rail`'s right port let go on nothing at
    /// `end`: it stays drawn there, and its menu opens.
    pub(crate) fn open_grow(&mut self, rail: String, end: Pt, color: InkColor, cx: &mut Context<'_, Self>) {
        self.rails.grow.serial += 1;
        self.rails.grow.menu = Some(Grow {
            rail,
            end,
            color,
            hot: None,
            describe: false,
            field: None,
            making: false,
            serial: self.rails.grow.serial,
        });
        cx.notify();
    }

    /// RAIL-192: Esc, or a press anywhere outside the menu, closes it and
    /// takes the arrow away; nothing is made, and the history is as it was.
    /// False when no menu was up (or a pick is on its way).
    pub(crate) fn close_grow(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.rails.grow.menu.as_ref().is_none_or(|g| g.making) {
            return false;
        }
        self.rails.grow.menu = None;
        cx.notify();
        true
    }

    /// RAIL-192: a press at `at` (window px) away from the menu closes it.
    pub(crate) fn grow_pressed_away(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) -> bool {
        let (x, y) = self.local(at);
        let (x, y) = (x as f32, y as f32);
        let inside = self
            .rails
            .grow
            .drawn
            .is_some_and(|(bx, by, bw, bh)| x >= bx && x <= bx + bw && y >= by && y <= by + bh);
        !inside && self.close_grow(cx)
    }

    /// RAIL-190: ↑, ↓ and Return pick in the menu, and Esc closes it, while
    /// the board has the keyboard. Whether it took the key.
    pub(crate) fn grow_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        let Some(grow) = self.rails.grow.menu.as_ref().filter(|g| !g.making && !g.describe) else {
            return false;
        };
        if e.keystroke.modifiers.modified() {
            return false;
        }
        let picks = picks(self.rails.grow.next.get(&grow.rail));
        let hot = grow.hot.clone();
        match e.keystroke.key.as_str() {
            "escape" => {
                self.close_grow(cx);
            }
            key @ ("up" | "down") => {
                if let Some(grow) = self.rails.grow.menu.as_mut() {
                    grow.hot = step(&picks, hot.as_ref(), key);
                }
                cx.notify();
            }
            "enter" => {
                if let Some(pick) = hot.filter(|h| picks.contains(h)) {
                    self.grow_pick(pick, window, cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// RAIL-191: a pick in the menu. `Describe it…` turns its rows into a
    /// field; a guess or `Empty rail` makes the rail.
    pub(crate) fn grow_pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<'_, Self>) {
        match pick {
            Pick::Describe => {
                if let Some(grow) = self.rails.grow.menu.as_mut() {
                    grow.describe = true;
                    grow.hot = None;
                }
                cx.notify();
            }
            Pick::Guess(sentence) => self.grow_rail(Some(sentence), window, cx),
            Pick::Empty => self.grow_rail(None, window, cx),
        }
    }

    /// RAIL-191: Return in `Describe it…`'s field: with words, the rail is
    /// made and drafted from them, as a guess does. Empty, nothing happens.
    fn grow_described(&mut self, line: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let line = js::trim(line);
        if !line.is_empty() {
            self.grow_rail(Some(line.to_owned()), window, cx);
        }
    }

    /// RAIL-191: the next rail made at the arrow's end (`rails:create` with
    /// `at`), and the arrow saved holding it, in one go on the core, so the
    /// rail's draft (`sentence`) or its own guesses know where its tickets
    /// come from.
    fn grow_rail(&mut self, sentence: Option<String>, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(grow) = self.rails.grow.menu.as_mut().filter(|g| !g.making) else {
            return;
        };
        grow.making = true;
        // The keyboard goes back to the board from `Describe it…`'s field.
        let typed_in = grow
            .field
            .take()
            .is_some_and(|f| f.input.read(cx).focus_handle(cx).is_focused(window));
        let at = rail_spot(grow.end);
        let link = BoardLink {
            id: uuid::Uuid::new_v4().to_string(),
            from: LinkEnd::on(grow.rail.clone()),
            to: LinkEnd::on(String::new()),
            color: grow.color,
            label: String::new(),
            by: None,
            transfer: Some(Transfer::Move),
            created_at: crate::parity::now_ms(cx),
            style: Default::default(),
            extra: serde_json::Map::new(),
        };
        if typed_in {
            window.focus(&self.focus, cx);
        }
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let project_id = self.project_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let made = crate::board::on_core(&rt, async move {
                let rail = nodus.rails().create(&project_id, Some(at), None).await?;
                let link = BoardLink {
                    to: LinkEnd::on(rail.id.clone()),
                    ..link
                };
                nodus.board().save_links(&project_id, std::slice::from_ref(&link)).await;
                Ok((rail, link))
            })
            .await;
            let _ = this.update_in(cx, |c, window, cx| c.rail_grown(made, sentence, window, cx));
        })
        .detach();
        cx.notify();
    }

    /// RAIL-191, RAIL-192: the rail and its arrow are on the board: they're
    /// one step for ⌘Z, the board pans to show the rail, and a guess or a
    /// described line drafts it, its draft joining the step when it lands.
    /// `Empty rail`'s asks with guesses of its own, its field not taking
    /// the keyboard.
    fn rail_grown(
        &mut self,
        made: CommandResult<(BoardRail, BoardLink)>,
        sentence: Option<String>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.rails.grow.menu = None;
        let (rail, link) = match made {
            Ok(made) => made,
            Err(err) => {
                self.show_toast(err.ipc_message(), cx);
                cx.notify();
                return;
            }
        };
        self.link_here(&link, cx);
        let change = Change {
            rails: vec![(None, Some(rail.clone()))],
            links: vec![(None, Some(link))],
            ..Change::default()
        };
        self.ensure_visible(Point { x: rail.x, y: rail.y }, Size { w: rail.w, h: rail.h }, cx);
        match sentence {
            Some(sentence) => {
                let key = step_key(&rail.id);
                self.history.commit_turn(&key, change);
                self.rails.grow.steps.insert(rail.id.clone(), key);
                self.set_rail_up(&rail.id, &sentence, Via::Arrow, window, cx);
            }
            None => {
                self.history.commit(None, change);
                self.ask_guesses(&rail.id, cx);
            }
        }
        cx.notify();
    }

    /// The arrow, saved on the core already, drawn here at once, before the
    /// board's next snapshot has it.
    fn link_here(&mut self, link: &BoardLink, cx: &mut Context<'_, Self>) {
        let put = |links: &mut Vec<BoardLink>| match links.iter_mut().find(|l| l.id == link.id) {
            Some(existing) => existing.clone_from(link),
            None => links.push(link.clone()),
        };
        for board in [self.board.as_mut(), self.source.as_mut()].into_iter().flatten() {
            put(&mut board.links);
        }
        let project_id = self.project_id.clone();
        self.state.update(cx, |s, cx| {
            if let Some(board) = s.board.as_mut().filter(|b| b.project.id == project_id) {
                put(&mut board.links);
                cx.notify();
            }
        });
        self.rebuild(cx);
    }

    /// RAIL-192: a draft of `rail` landed (`Some`) or failed (`None`). For
    /// a rail the arrow out made, what it changed joins the rail's step,
    /// wherever it is in the history by then; any other rail's change comes
    /// back, to be a step of its own.
    pub(crate) fn join_grown_step(&mut self, rail: &str, change: Option<Change>) -> Option<Change> {
        let Some(key) = self.rails.grow.steps.remove(rail) else {
            return change;
        };
        if let Some(change) = change {
            self.history.commit_turn(&key, change);
        }
        self.history.end_turn(&key);
        None
    }

    /// RAIL-191: `Describe it…`'s field, made when it's first drawn, with
    /// the keyboard.
    fn grow_field(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<Entity<InputState>> {
        let grow = self.rails.grow.menu.as_ref()?;
        if let Some(field) = &grow.field {
            return Some(field.input.clone());
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(PLACEHOLDER)
                .context_menu(false)
                .validate(|text, _| js::utf16_len(text) <= FIELD_MAX)
        });
        let sub = cx.subscribe_in(&input, window, |c, field, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let line = field.read(cx).value().to_string();
                c.grow_described(&line, window, cx);
            }
        });
        focus_soon(&input, window);
        let grow = self.rails.grow.menu.as_mut()?;
        grow.field = Some(GrowField {
            input: input.clone(),
            _sub: sub,
        });
        Some(input)
    }

    /// RAIL-192: Esc in `Describe it…`'s field closes the menu and takes
    /// the arrow away, the keyboard going back to the board.
    fn grow_escape(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.close_grow(cx);
        window.focus(&self.focus, cx);
    }

    /// RAIL-190, RAIL-191: the menu at the arrow's end, in the style of the
    /// board's menus: `Next after <rail>`, the guesses (or Claude's look
    /// while they come), a separator, `Describe it…` and `Empty rail`; or,
    /// once `Describe it…` is picked, its field.
    pub(crate) fn render_grow_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        self.rails.grow.drawn = None;
        self.rails.grow.rows.clear();
        let grow = self.rails.grow.menu.as_ref()?;
        if grow.making {
            return None;
        }
        // Its rail went, or rails can't change here any more.
        let Some(name) = self
            .rail(&grow.rail)
            .map(|r| r.name.clone())
            .filter(|_| !self.rails_locked())
        else {
            self.rails.grow.menu = None;
            return None;
        };
        let (rail, end, hot, serial, describe) = (
            grow.rail.clone(),
            grow.end,
            grow.hot.clone(),
            grow.serial,
            grow.describe,
        );
        let field = if describe { self.grow_field(window, cx) } else { None };
        let t = theme::tokens(cx);
        let guesses = self.rails.grow.next.get(&rail).cloned();

        // What's in the guesses' place: the guesses, Claude's look, or none.
        enum Place {
            Look,
            Guesses(Vec<(String, String)>, Instant),
            Empty,
        }
        let place = match &guesses {
            _ if describe => Place::Empty,
            Some(Guesses::Here { guesses, at }) => Place::Guesses(
                guesses
                    .iter()
                    .take(3)
                    .map(|g| (g.label.clone(), g.sentence.clone()))
                    .collect(),
                *at,
            ),
            Some(Guesses::Coming) | None => Place::Look,
            Some(Guesses::None { .. }) => Place::Empty,
        };
        let place_h = match &place {
            Place::Look => ROW_H,
            Place::Guesses(g, _) => g.len() as f32 * GUESS_H,
            Place::Empty => 0.0,
        };
        let body_h = if describe {
            FIELD_PAD * 2.0 + FIELD_H
        } else {
            place_h + SEPARATOR_H + 2.0 * ROW_H
        };
        let h = 2.0 * PAD + HEADING_H + body_h;
        let vp = self.viewport;
        let end_px = ((vp.x + end[0] * vp.zoom) as f32, (vp.y + end[1] * vp.zoom) as f32);
        let (cw, ch) = self.canvas_size();
        let (x, y) = menu_origin(end_px, (MENU_W, h), (cw as f32, ch as f32));
        self.rails.grow.drawn = Some((x, y, MENU_W, h));

        // Where each choice is, for presses and the driver.
        let inner_x = x + PAD;
        let inner_w = MENU_W - 2.0 * PAD;
        let mut row_y = y + PAD + HEADING_H;
        let mut rows = Vec::new();
        if describe {
            rows.push(("field".to_owned(), (inner_x, row_y + FIELD_PAD, inner_w, FIELD_H)));
        } else {
            match &place {
                Place::Guesses(g, _) => {
                    for i in 0..g.len() {
                        rows.push((format!("guess:{i}"), (inner_x, row_y, inner_w, GUESS_H)));
                        row_y += GUESS_H;
                    }
                }
                Place::Look => {
                    rows.push(("thinking".to_owned(), (inner_x, row_y, inner_w, ROW_H)));
                    row_y += ROW_H;
                }
                Place::Empty => {}
            }
            row_y += SEPARATOR_H;
            rows.push(("describe".to_owned(), (inner_x, row_y, inner_w, ROW_H)));
            rows.push(("empty".to_owned(), (inner_x, row_y + ROW_H, inner_w, ROW_H)));
        }
        self.rails.grow.rows = rows;

        let me = cx.entity().downgrade();
        let moving = !crate::parity::frozen(cx) && !cx.reduce_motion();
        // A row that can be picked: lit under the pointer or the arrow
        // keys, as the board's menus' rows are.
        let row = |id: String, pick: Pick, on: bool| {
            let (hover, click) = (me.clone(), me.clone());
            let lit = pick.clone();
            div()
                .id(ElementId::Name(id.into()))
                .flex()
                .items_center()
                .gap(px(ICON_GAP))
                .w_full()
                .pl(px(ROW_PAD_L))
                .pr(px(ROW_PAD_R))
                .rounded(px(5.))
                .when(on, |d| d.bg(t.accent))
                .on_hover(move |h, _, cx| {
                    if let Some(c) = hover.upgrade() {
                        c.update(cx, |c, cx| {
                            if let Some(grow) = c.rails.grow.menu.as_mut() {
                                if *h {
                                    grow.hot = Some(lit.clone());
                                } else if grow.hot.as_ref() == Some(&lit) {
                                    grow.hot = None;
                                }
                                cx.notify();
                            }
                        });
                    }
                })
                .on_click(move |_, window, cx| {
                    if let Some(c) = click.upgrade() {
                        c.update(cx, |c, cx| c.grow_pick(pick.clone(), window, cx));
                    }
                })
        };
        let icon_col = |child: Option<AnyElement>| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(ICON_COL))
                .flex_none()
                .opacity(0.85)
                .children(child)
        };

        let mut body: Vec<AnyElement> = Vec::new();
        if let Some(input) = field {
            // RAIL-191: the field, with the keyboard's accent edge.
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            body.push(
                div()
                    .py(px(FIELD_PAD))
                    .child(
                        div()
                            .id("rail-grow-field")
                            .h(px(FIELD_H))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(8.))
                            .bg(t.bg_elevated)
                            .border(px(1.))
                            .border_color(if focused { t.accent } else { t.border })
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(t.text_primary)
                            .cursor(CursorStyle::IBeam)
                            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                                if e.keystroke.key == "escape" {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.grow_escape(window, cx);
                                }
                            }))
                            .capture_action(crate::components::text_field::paste_within(&input, FIELD_MAX))
                            .child(div().flex_1().min_w_0().child(crate::components::text_field::input(
                                &input,
                                px(18.),
                                false,
                            ))),
                    )
                    .into_any_element(),
            );
        } else {
            match place {
                // RAIL-190: Claude's look while the guesses come (MOTION-001).
                Place::Look => {
                    let ms = |ms: f64| Duration::from_millis(ms as u64);
                    let (sweep, tw) = if moving {
                        let sweep = crate::components::ambient::cycle(window, cx, "rail-grow-sweep", ms(ai::SWEEP_MS));
                        let twinkle =
                            crate::components::ambient::cycle(window, cx, "rail-grow-twinkle", ms(ai::TWINKLE_MS));
                        (Some(f64::from(sweep)), ai::twinkle(f64::from(twinkle)))
                    } else {
                        (None, 0.0)
                    };
                    let text = match sweep {
                        Some(phase) => StyledText::new(THINKING)
                            .with_highlights(ai::sweep_highlights(THINKING, phase, t.text_primary))
                            .into_any_element(),
                        None => THINKING.into_any_element(),
                    };
                    body.push(
                        div()
                            .id("rail-grow-thinking")
                            .flex()
                            .items_center()
                            .gap(px(ICON_GAP))
                            .h(px(ROW_H))
                            .pl(px(ROW_PAD_L))
                            .pr(px(ROW_PAD_R))
                            .text_color(t.text_secondary)
                            .whitespace_nowrap()
                            .child(icon_col(Some(
                                ai::sparkle(12.0, 2.0, ai::SPARKLE, tw).into_any_element(),
                            )))
                            .child(text)
                            .into_any_element(),
                    );
                }
                // RAIL-190: each guess's label, and its sentence under it,
                // easing in one after another as the lane's do (RAIL-176).
                Place::Guesses(guesses, since) => {
                    let since = if moving {
                        since.elapsed().as_secs_f64() * 1000.0
                    } else {
                        f64::from(u32::MAX)
                    };
                    let room = f64::from(inner_w - ROW_PAD_L - ICON_COL - ICON_GAP - ROW_PAD_R);
                    let measure = ticket::measurer(window, 13.0, FontWeight::NORMAL, false);
                    for (i, (label, sentence)) in guesses.into_iter().enumerate() {
                        let pick = Pick::Guess(sentence.clone());
                        let on = hot.as_ref() == Some(&pick);
                        let elapsed = since - i as f64 * GUESS_STAGGER_MS;
                        let shell = motion::ease_out((elapsed / 200.0).clamp(0.0, 1.0) as f32);
                        let label = ticket::ellipsized(&label, room, &measure);
                        let (words, faint) = if on {
                            (t.text_on_accent, with_alpha(t.text_on_accent, 0.8))
                        } else {
                            (t.text_primary, t.text_tertiary)
                        };
                        body.push(
                            row(format!("rail-grow-guess-{i}"), pick, on)
                                .h(px(GUESS_H))
                                .opacity(shell)
                                .tooltip(native_tooltip(sentence.clone().into()))
                                .child(icon_col(None))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex()
                                                .h(px(18.))
                                                .items_center()
                                                .text_size(px(13.))
                                                .line_height(px(18.))
                                                .text_color(words)
                                                .whitespace_nowrap()
                                                .children(ai::letters_at(elapsed, &label, 1.0, window, cx)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .line_height(px(14.))
                                                .text_color(faint)
                                                .truncate()
                                                .child(sentence),
                                        ),
                                )
                                .into_any_element(),
                        );
                    }
                }
                Place::Empty => {}
            }
            body.push(div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(t.separator).into_any_element());
            for (pick, label, glyph) in [
                (Pick::Describe, DESCRIBE, Icon::PencilLine),
                (Pick::Empty, EMPTY, Icon::TrainTrack),
            ] {
                let on = hot.as_ref() == Some(&pick);
                let color = if on { t.text_on_accent } else { t.text_primary };
                let id = format!(
                    "rail-grow-{}",
                    if pick == Pick::Describe { "describe" } else { "empty" }
                );
                body.push(
                    row(id, pick, on)
                        .h(px(ROW_H))
                        .text_color(color)
                        .child(icon_col(Some(icon(glyph, 14., 2., color).into_any_element())))
                        .child(div().flex_1().child(label))
                        .into_any_element(),
                );
            }
        }

        // UI-167: it fades in over 90ms, as the board's menus do.
        let shown = enter(
            window,
            cx,
            ("rail-grow-in", serial as usize),
            Duration::from_millis(90),
            motion::ease_out,
        );
        let panel = div()
            .id("rail-grow-menu")
            .occlude()
            .w(px(MENU_W))
            .p(px(PAD))
            .flex()
            .flex_col()
            .rounded(RADIUS_MD)
            .map(|d| frosted(d, t.menu_surface, 30., 1.8))
            .shadow(t.lg())
            .font_family(fonts::UI)
            .text_size(TEXT_MD)
            .font_weight(FontWeight::NORMAL)
            .text_color(t.text_primary)
            .scale(0.98 + 0.02 * shown)
            .group_opacity(shown)
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .h(px(HEADING_H))
                    .flex()
                    .items_center()
                    .pl(px(ROW_PAD_L + ICON_COL + ICON_GAP))
                    .pr(px(ROW_PAD_R))
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .text_color(t.text_tertiary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(heading(&name)),
            )
            .children(body);
        Some(div().absolute().left(px(x)).top(px(y)).child(panel).into_any_element())
    }

    /// The driver's `rails-ui` `grow` (automation.rs), in window points: the
    /// arrow's rail and end, the menu's guesses, lit choice and field, and
    /// its choices' boxes as last drawn.
    pub(crate) fn grow_report(&self, window: &Window, cx: &gpui::App) -> serde_json::Value {
        use serde_json::json;
        let Some(grow) = self.rails.grow.menu.as_ref() else {
            return serde_json::Value::Null;
        };
        let (ox, oy) = (f32::from(self.bounds.origin.x), f32::from(self.bounds.origin.y));
        let guesses = match self.rails.grow.next.get(&grow.rail) {
            Some(Guesses::Coming) | None => json!("coming"),
            Some(Guesses::Here { guesses, .. }) => json!(guesses),
            Some(Guesses::None { .. }) => json!([]),
        };
        let hot = match &grow.hot {
            Some(Pick::Guess(sentence)) => json!(sentence),
            Some(Pick::Describe) => json!(DESCRIBE),
            Some(Pick::Empty) => json!(EMPTY),
            None => serde_json::Value::Null,
        };
        let field = grow.field.as_ref().map(|f| {
            let input = f.input.read(cx);
            json!({ "text": input.value().to_string(), "focused": input.focus_handle(cx).is_focused(window) })
        });
        let rows: Vec<serde_json::Value> = self
            .rails
            .grow
            .rows
            .iter()
            .map(|(part, (x, y, w, h))| json!({ "part": part, "x": ox + x, "y": oy + y, "w": w, "h": h }))
            .collect();
        let menu = self
            .rails
            .grow
            .drawn
            .map(|(x, y, w, h)| json!({ "x": ox + x, "y": oy + y, "w": w, "h": h }));
        json!({
            "rail": grow.rail,
            "end": grow.end,
            "making": grow.making,
            "describe": grow.describe,
            "guesses": guesses,
            "hot": hot,
            "field": field,
            "menu": menu,
            "rows": rows,
        })
    }
}

fn with_alpha(c: gpui::Rgba, share: f32) -> gpui::Rgba {
    gpui::Rgba { a: c.a * share, ..c }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_core::RailGuess;

    fn here(n: usize) -> Guesses {
        Guesses::Here {
            guesses: (0..n)
                .map(|i| RailGuess {
                    label: format!("Guess {i}"),
                    sentence: format!("Do thing {i}."),
                })
                .collect(),
            at: Instant::now(),
        }
    }

    #[test]
    fn rail_190_up_to_three_guesses_then_describe_it_and_empty_rail() {
        assert_eq!(picks(None), [Pick::Describe, Pick::Empty]);
        assert_eq!(picks(Some(&Guesses::Coming)), [Pick::Describe, Pick::Empty]);
        let none = Guesses::None { at: Instant::now() };
        assert_eq!(picks(Some(&none)), [Pick::Describe, Pick::Empty]);
        let four = picks(Some(&here(4)));
        assert_eq!(four.len(), 5);
        assert_eq!(four[0], Pick::Guess("Do thing 0.".into()));
        assert_eq!(four[2], Pick::Guess("Do thing 2.".into()));
        assert_eq!(&four[3..], [Pick::Describe, Pick::Empty]);
        assert_eq!(heading("Building"), "Next after Building");
    }

    #[test]
    fn rail_190_up_and_down_pick_as_in_the_boards_other_menus() {
        let all = picks(Some(&here(2)));
        // None lit: ↓ lights the first, ↑ the last.
        assert_eq!(step(&all, None, "down"), Some(all[0].clone()));
        assert_eq!(step(&all, None, "up"), Some(Pick::Empty));
        assert_eq!(step(&all, Some(&all[0]), "down"), Some(all[1].clone()));
        assert_eq!(step(&all, Some(&all[1]), "down"), Some(Pick::Describe));
        assert_eq!(step(&all, Some(&Pick::Describe), "up"), Some(all[1].clone()));
        // It stays put at an end.
        assert_eq!(step(&all, Some(&all[0]), "up"), Some(all[0].clone()));
        assert_eq!(step(&all, Some(&Pick::Empty), "down"), Some(Pick::Empty));
        // A guess lit that's gone counts as none lit.
        let gone = Pick::Guess("Old.".into());
        assert_eq!(step(&all, Some(&gone), "down"), Some(all[0].clone()));
    }

    #[test]
    fn rail_190_the_menu_opens_8px_right_of_the_end_and_level_with_it() {
        let canvas = (1200.0, 800.0);
        assert_eq!(menu_origin((300.0, 200.0), (MENU_W, 180.0), canvas), (308.0, 200.0));
        // No room to the right: left of the end.
        let (x, _) = menu_origin((1000.0, 200.0), (MENU_W, 180.0), canvas);
        assert_eq!(x, 1000.0 - 8.0 - MENU_W);
        // Kept on the canvas, clear of the prompt bar's row.
        assert_eq!(
            menu_origin((300.0, 700.0), (MENU_W, 180.0), canvas).1,
            800.0 - BAR_ROW - 180.0
        );
        assert_eq!(menu_origin((300.0, -40.0), (MENU_W, 180.0), canvas).1, 8.0);
        assert_eq!(menu_origin((-50.0, 100.0), (MENU_W, 180.0), canvas).0, 8.0);
        // Narrower than the menu: 8 in from the left.
        assert_eq!(menu_origin((100.0, 100.0), (MENU_W, 180.0), (200.0, 800.0)).0, 8.0);
    }

    #[test]
    fn rail_191_the_new_rails_left_port_sits_on_the_arrows_end() {
        let at = rail_spot([700.4, 500.6]);
        assert_eq!((at.x, at.y), (700.0, js::round(500.6 - 235.0)));
        assert_eq!(BoardRail::H / 2.0, 235.0);
    }

    #[test]
    fn rail_179_next_guesses_that_came_again_keep_easing_in() {
        let mut g = Growing::default();
        let now = Instant::now();
        let one = vec![RailGuess {
            label: "Review".into(),
            sentence: "Review each PR.".into(),
        }];
        g.next.insert("r".into(), Guesses::Coming);
        g.next_came("r", Some(one.clone()), now);
        assert_eq!(
            g.next["r"],
            Guesses::Here {
                guesses: one.clone(),
                at: now
            }
        );
        // The same again keeps their `at`; others replace them.
        let later = now + Duration::from_secs(5);
        g.next_came("r", Some(one.clone()), later);
        assert!(matches!(&g.next["r"], Guesses::Here { at, .. } if *at == now));
        let other = vec![RailGuess {
            label: "Merge".into(),
            sentence: "Merge it.".into(),
        }];
        g.next_came("r", Some(other), later);
        assert!(matches!(&g.next["r"], Guesses::Here { at, .. } if *at == later));
        // None, or a failure: no row.
        g.next_came("r", None, later);
        assert_eq!(g.next["r"], Guesses::None { at: later });
        g.next_came("s", Some(Vec::new()), later);
        assert_eq!(g.next["s"], Guesses::None { at: later });
    }
}
