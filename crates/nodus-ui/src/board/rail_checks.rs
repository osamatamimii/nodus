//! A rail's checks on the board (spec 28 part E): the checks button in its
//! header (CHECK-100), the checks menu it and the sentence's checks parts
//! open, with its ticks, its field for Claude and `No checks`
//! (CHECK-101…CHECK-104), `Add checks` (CHECK-106), Claude's look in the
//! footer while Claude works on them (CHECK-107), and Claude's checks
//! landing: an answer of `rails:draft-checks` or `rails:change-checks`, or
//! `ev:rail-setup-fixed` (CHECK-087, CHECK-088). The menu asks the user to
//! allow the commands Claude wrote before they first run (CHECK-143). The
//! header and footer are drawn in `cards/rail.rs`, the chip's ring and bar
//! in `cards/ticket.rs`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::component::input::{InputEvent, InputState};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, CursorStyle, ElementId, Entity, Focusable as _, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Point as GPoint, Rgba,
    StatefulInteractiveElement, Styled, StyledText, Subscription, Window, div, px,
};
use nodus_board::drawing::Change;
use nodus_board::rails::RailPatch;
use nodus_board::rails::checks::{self, RailChecksSet};
use nodus_core::CommandResult;
use nodus_domain::{BoardRail, BoardSnapshot, CheckKind, RailChecks, RailProcessor, TicketStatus, js};

use super::canvas::BoardCanvas;
use super::cards::ticket;
use super::overlays::add_bar::CanvasBox;
use super::overlays::ink::edges::BAR_ROW;
use super::rail_grow::step;
use super::rail_lane::{FIELD_MAX, focus_soon};
use crate::components::button::button;
use crate::components::frosted::frosted;
use crate::components::icon::{Icon, icon};
use crate::components::tooltip::native_tooltip_within;
use crate::components::tween::enter;
use crate::theme::tokens::*;
use crate::theme::{self, ai, fonts, motion};

/// CHECK-101: the menu's width, in px.
pub const MENU_W: f32 = 320.0;
/// The board's menus' padding, rows and separators (UI-158…UI-167), and
/// this menu's heading, Before row, field and footer, in px.
const PAD: f32 = 5.0;
const HEADING_H: f32 = 22.0;
const BEFORE_H: f32 = 22.0;
const ROW_H: f32 = 26.0;
const AGENT_LINE_H: f32 = 18.0;
const AGENT_PAD: f32 = 8.0;
const SEPARATOR_H: f32 = 9.0;
const FIELD_H: f32 = 30.0;
const FIELD_PAD: f32 = 4.0;
const FOOTER_LINE_H: f32 = 14.0;
const FOOTER_PAD: f32 = 6.0;
const ROW_PAD_L: f32 = 6.0;
const ROW_PAD_R: f32 = 10.0;
const ICON_COL: f32 = 16.0;
const ICON_GAP: f32 = 8.0;
/// How far under (or over) what opened it the menu sits, and how far it
/// keeps inside the canvas, in px.
const GAP: f32 = 4.0;
const KEEP_IN: f32 = 8.0;
/// CHECK-104: how long a line that came in with Claude's checks eases in.
const EASE_MS: f64 = 460.0;
/// CHECK-143: the ask's padding, words, commands (at most 5 lines before
/// they scroll), buttons and the gaps between them, in px.
const ASK_PAD: f32 = 6.0;
const ASK_LINE_H: f32 = 16.0;
const ASK_GAP: f32 = 6.0;
const CODE_LINE_H: f32 = 16.5;
const CODE_PAD_X: f32 = 8.0;
const CODE_PAD_Y: f32 = 6.0;
const CODE_LINES_MAX: f32 = 5.0;
const ASK_BUTTONS_GAP: f32 = 8.0;
const ASK_BUTTON_H: f32 = 24.0;
const ALLOW_W: f32 = 64.0;
const DONT_ALLOW_W: f32 = 92.0;
const BUTTON_GAP: f32 = 6.0;

/// CHECK-101's rows and CHECK-102's placeholders.
pub const CI_ROW: &str = "CI on the pull request";
pub const ADD: &str = "Add a check…";
pub const CHANGE: &str = "Change them…";
pub const NO_CHECKS: &str = "No checks";
pub const ADD_PLACEHOLDER: &str = "A command, or what to check in words";
pub const CHANGE_PLACEHOLDER: &str = "What to change, like “e2e tests in CI only”";
/// CHECK-101: a `ciOnly` command's tooltip on a rail that doesn't wait for CI.
pub const CI_ONLY_UNWAITED: &str = "Runs in CI only, and this rail doesn’t wait for CI";
/// CHECK-106: the rail menu's row.
pub const ADD_CHECKS: &str = "Add checks";
/// CHECK-143: the checks menu's ask while Claude's commands wait, and its
/// buttons, as a view's commands ask (VIEW-135).
pub const ASK: &str = "Claude wrote these. Nodus runs them in each ticket’s worktree once you allow them:";
pub const ALLOW: &str = "Allow";
pub const DONT_ALLOW: &str = "Don’t allow";
/// CHECK-143: the rail's footer line while its checks wait, the longest
/// that fits.
pub const WAITING_LINES: [&str; 2] = ["Checks wait for you to allow them", "Checks wait for you"];

/// CHECK-101: the menu's heading.
pub fn heading(rail: &str) -> String {
    format!("Checks for “{rail}”")
}

/// CHECK-101: the footer: where the checks are kept, and what Claude read
/// them from.
pub fn footer_words(checks: Option<&RailChecks>) -> String {
    let from = checks
        .and_then(|c| c.from.as_deref())
        .map(js::trim)
        .filter(|f| !f.is_empty());
    match from {
        Some(from) => format!("Kept on this rail, not in the repository. Claude read them from {from}."),
        None => "Kept on this rail, not in the repository.".to_owned(),
    }
}

/// CHECK-100: the checks button's words: `3 checks`, `1 check`, or `Checks
/// off` with none ticked on.
pub fn button_label(checks: &RailChecks) -> String {
    match checks::ticked_on(checks) {
        0 => "Checks off".to_owned(),
        1 => "1 check".to_owned(),
        n => format!("{n} checks"),
    }
}

/// CHECK-100: the button's words where its line doesn't fit the lane.
pub fn short_label(checks: &RailChecks) -> String {
    format!("✓ {}", checks::ticked_on(checks))
}

/// CHECK-113: a read-only board's button's tooltip: a line each check
/// that's on (the Before line first), CI's while it waits for it.
pub fn tooltip_lines(checks: &RailChecks) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(before) = checks.before.as_deref().map(js::trim).filter(|b| !b.is_empty()) {
        lines.push(format!("Before: {before}"));
    }
    lines.extend(checks.list.iter().filter(|c| !c.off).map(|c| match c.kind {
        CheckKind::Command => c.text.clone(),
        CheckKind::Agent => format!("✦ {}", c.text),
    }));
    if checks.ci {
        lines.push(CI_ROW.to_owned());
    }
    if lines.is_empty() {
        return "Checks off".to_owned();
    }
    lines.join("\n")
}

/// CHECK-100, CHECK-134: whether a rail shows its checks: it has some and
/// works its tickets with a session.
pub fn shows_checks(rail: &BoardRail) -> bool {
    rail.processor != RailProcessor::None && rail.checks.as_ref().is_some_and(RailChecks::any)
}

/// CHECK-143: whether a rail asks the user to allow Claude's commands: it
/// shows its checks and one of them, or its Before line, waits.
pub fn asks_to_allow(rail: &BoardRail) -> bool {
    shows_checks(rail) && rail.checks.as_ref().is_some_and(RailChecks::waiting)
}

/// CHECK-143: what the ask shows: the lines that wait, word for word as
/// they'd run, the Before line first.
pub fn waiting_lines(checks: &RailChecks) -> Vec<String> {
    let before = checks.before.clone().filter(|_| checks.before_waiting);
    before
        .into_iter()
        .chain(checks.list.iter().filter(|c| c.waiting).map(|c| c.text.clone()))
        .collect()
}

/// One of the menu's choices.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Pick {
    /// A check's line, by its id: ticks it off or on.
    Line(String),
    /// `CI on the pull request`.
    Ci,
    Add,
    Change,
    NoChecks,
}

/// CHECK-101: what can be picked, in order: each line, CI, then `Add a
/// check…`, `Change them…` and `No checks`; with the field up (CHECK-102),
/// the lines and CI.
pub(crate) fn picks(checks: Option<&RailChecks>, asking: bool) -> Vec<Pick> {
    let mut out: Vec<Pick> = checks
        .into_iter()
        .flat_map(|c| &c.list)
        .map(|c| Pick::Line(c.id.clone()))
        .collect();
    out.push(Pick::Ci);
    if !asking {
        out.extend([Pick::Add, Pick::Change, Pick::NoChecks]);
    }
    out
}

/// CHECK-101: the menu's top-left on the canvas: under what opened it
/// (`under`: its left, top and bottom, canvas px), or over it when there's
/// no room under it, and kept on the canvas, clear of the prompt bar's row.
pub(crate) fn menu_origin(under: (f32, f32, f32), h: f32, canvas: (f32, f32)) -> (f32, f32) {
    let (left, top, bottom) = under;
    let (cw, ch) = canvas;
    let floor = ch - BAR_ROW;
    let y = if bottom + GAP + h > floor && top - GAP - h >= KEEP_IN {
        top - GAP - h
    } else {
        bottom + GAP
    };
    let x = left.min(cw - KEEP_IN - MENU_W).max(KEEP_IN);
    (x, y.min(floor - h).max(KEEP_IN))
}

/// What Claude is doing with a rail's checks, from this app's own calls
/// (CHECK-107).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    /// `Add checks` (`rails:draft-checks`).
    Choosing,
    /// `Add a check…` (`rails:change-checks` with `add`).
    Adding,
    /// `Change them…`.
    Changing,
}

/// CHECK-107: the footer's words while Claude works on a rail's checks:
/// this app's own call first, then a checking ticket's setup being fixed.
pub fn work_words(work: Option<Work>, fixing: bool) -> Option<&'static str> {
    match work {
        Some(Work::Choosing) => Some("Choosing checks…"),
        Some(Work::Adding) => Some("Adding a check…"),
        Some(Work::Changing) => Some("Changing the checks…"),
        None => fixing.then_some("Fixing the setup…"),
    }
}

/// How wide a line of mono text is at `size`, in px.
fn mono_measurer(window: &Window, size: f32) -> impl Fn(&str) -> f64 + use<> {
    let ts = window.text_system().clone();
    move |text: &str| {
        if text.is_empty() {
            return 0.0;
        }
        let run = gpui::TextRun {
            len: text.len(),
            font: gpui::font(fonts::mono()),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = ts.shape_line(gpui::SharedString::from(text.to_owned()), px(size), &[run], None);
        f64::from(f32::from(shaped.width))
    }
}

/// CHECK-107, CHECK-088: whether Claude is fixing the setup of one of a
/// rail's checking tickets.
pub fn fixing_setup(board: &BoardSnapshot, rail: &str) -> bool {
    board.tickets.iter().any(|t| {
        t.rail == rail
            && t.status == TicketStatus::Checking
            && t.check_run.as_ref().is_some_and(|r| r.fixing && r.rail == rail)
    })
}

/// CHECK-102: the field the menu's last rows turn into.
pub(crate) struct ChecksField {
    pub input: Entity<InputState>,
    _sub: Subscription,
}

/// What a checks menu opened under, so it goes with the rail as the board
/// moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Anchor {
    /// The rail's checks button, as last drawn (CHECK-100).
    Button,
    /// A part of the rail's sentence (CHECK-105): its left, top and height,
    /// in the rail's units.
    Part(f64, f64, f64),
}

/// CHECK-101: the checks menu, open for a rail.
pub(crate) struct ChecksMenu {
    pub rail: String,
    pub anchor: Anchor,
    /// Where what opened it was when last drawn: its left, top and bottom,
    /// in canvas px.
    pub under: (f32, f32, f32),
    /// The row lit by the pointer or the arrow keys.
    pub hot: Option<Pick>,
    /// CHECK-102: `Add a check…` (true) or `Change them…` (false) turned
    /// its last rows into a field.
    pub asking: Option<bool>,
    pub field: Option<ChecksField>,
    /// Bumped each time one opens, so each fades in.
    serial: u64,
}

/// What the canvas keeps for rails' checks.
#[derive(Default)]
pub(crate) struct ChecksUi {
    pub menu: Option<ChecksMenu>,
    serial: u64,
    /// CHECK-107: the rails whose checks Claude is working on for this app.
    pub work: HashMap<String, Work>,
    /// CHECK-104: the lines that came in with Claude's checks, by rail and
    /// line, since when.
    pub landed: HashMap<(String, String), Instant>,
    /// CHECK-100: each rail's checks button as last drawn, in window px.
    pub buttons: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// The menu as last drawn, in canvas px: its box, and its rows' (the
    /// field's as `field`).
    pub drawn: Option<CanvasBox>,
    pub rows: Vec<(String, CanvasBox)>,
}

impl BoardCanvas {
    /// CHECK-100, CHECK-113, CHECK-134: whether a rail's checks can be
    /// changed from here.
    pub(crate) fn checks_locked(&self) -> bool {
        self.rails_locked() || self.checks_off
    }

    /// CHECK-100: a press on a rail's checks button opens the menu under it.
    pub(crate) fn open_checks_from_button(&mut self, rail: &str, cx: &mut Context<'_, Self>) {
        self.open_checks_menu(rail, Anchor::Button, cx);
    }

    /// Where what a rail's menu opened under is now: its left, top and
    /// bottom, in canvas px.
    fn anchor_box(&self, rail: &str, anchor: Anchor) -> Option<(f32, f32, f32)> {
        match anchor {
            Anchor::Button => {
                let b = self.rails.checks.buttons.borrow().get(rail).copied()?;
                let (x, y) = self.local(b.origin);
                let h = f64::from(f32::from(b.size.height));
                Some((x as f32, y as f32, (y + h) as f32))
            }
            Anchor::Part(x, y, h) => {
                let node = self.node(rail)?;
                let vp = self.viewport;
                let left = vp.x + (node.position.x + x) * vp.zoom;
                let top = vp.y + (node.position.y + y) * vp.zoom;
                Some((left as f32, top as f32, (top + h * vp.zoom) as f32))
            }
        }
    }

    /// CHECK-101, CHECK-105: the checks menu opens for a rail under what
    /// opened it; another menu goes.
    pub(crate) fn open_checks_menu(&mut self, rail: &str, anchor: Anchor, cx: &mut Context<'_, Self>) {
        if self.checks_locked() || self.rail(rail).is_none() {
            return;
        }
        let Some(under) = self.anchor_box(rail, anchor) else {
            return;
        };
        self.close_menu(cx);
        self.close_grow(cx);
        self.rails.hover = None;
        self.rails.checks.serial += 1;
        self.rails.checks.menu = Some(ChecksMenu {
            rail: rail.to_owned(),
            anchor,
            under,
            hot: None,
            asking: None,
            field: None,
            serial: self.rails.checks.serial,
        });
        cx.notify();
    }

    /// CHECK-101: Esc, or a press outside it, closes it. False when none
    /// was open.
    pub(crate) fn close_checks_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        let Some(menu) = self.rails.checks.menu.take() else {
            return false;
        };
        if menu
            .field
            .is_some_and(|f| f.input.read(cx).focus_handle(cx).is_focused(window))
        {
            window.focus(&self.focus, cx);
        }
        cx.notify();
        true
    }

    /// CHECK-101: a press at `at` (window px) away from the menu closes it.
    pub(crate) fn checks_pressed_away(
        &mut self,
        at: GPoint<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let (x, y) = self.local(at);
        let (x, y) = (x as f32, y as f32);
        let inside = self
            .rails
            .checks
            .drawn
            .is_some_and(|(bx, by, bw, bh)| x >= bx && x <= bx + bw && y >= by && y <= by + bh);
        !inside && self.close_checks_menu(window, cx)
    }

    /// CHECK-101: ↑, ↓ and Return pick in the menu, and Esc closes it,
    /// while the board has the keyboard. Whether it took the key.
    pub(crate) fn checks_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) -> bool {
        let Some(menu) = self.rails.checks.menu.as_ref() else {
            return false;
        };
        if e.keystroke.modifiers.modified() {
            return false;
        }
        let checks = self.rail(&menu.rail).and_then(|r| r.checks.clone());
        let picks = picks(checks.as_ref(), menu.asking.is_some());
        let hot = menu.hot.clone();
        match e.keystroke.key.as_str() {
            "escape" => {
                self.close_checks_menu(window, cx);
            }
            key @ ("up" | "down") => {
                if let Some(menu) = self.rails.checks.menu.as_mut() {
                    menu.hot = step(&picks, hot.as_ref(), key);
                }
                cx.notify();
            }
            "enter" => {
                if let Some(pick) = hot.filter(|h| picks.contains(h)) {
                    self.checks_pick(pick, window, cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// CHECK-102, CHECK-103: a pick in the menu. A line or CI is ticked off
    /// or on at once and the menu stays; `Add a check…` and `Change them…`
    /// turn its last rows into a field; `No checks` takes them all away and
    /// closes it.
    pub(crate) fn checks_pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(rail) = self.rails.checks.menu.as_ref().map(|m| m.rail.clone()) else {
            return;
        };
        let Some(had) = self.rail(&rail).and_then(|r| r.checks.clone()) else {
            return;
        };
        match pick {
            Pick::Line(id) => self.set_checks(&rail, Some(checks::ticked(&had, &id)), cx),
            Pick::Ci => {
                let ci = RailChecks { ci: !had.ci, ..had };
                self.set_checks(&rail, Some(ci), cx);
            }
            Pick::Add | Pick::Change => {
                if let Some(menu) = self.rails.checks.menu.as_mut() {
                    menu.asking = Some(pick == Pick::Add);
                    menu.field = None;
                    menu.hot = None;
                }
                cx.notify();
            }
            Pick::NoChecks => {
                self.close_checks_menu(window, cx);
                self.set_checks(&rail, None, cx);
            }
        }
    }

    /// CHECK-143: `Allow` runs the commands and Before line that wait from
    /// now on, and `Don’t allow` takes them away; each a step for ⌘Z. A
    /// rail with nothing left loses its checks, and the menu closes.
    pub(crate) fn allow_checks(&mut self, rail: &str, allow: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.checks_locked() {
            return;
        }
        let Some(had) = self.rail(rail).and_then(|r| r.checks.clone()) else {
            return;
        };
        let checks = if allow {
            Some(checks::allowed(&had))
        } else {
            checks::denied(&had)
        };
        if checks.is_none() {
            self.close_checks_menu(window, cx);
        }
        self.set_checks(rail, checks, cx);
    }

    /// CHECK-143: a press on the rail's footer line while its checks wait
    /// opens the checks menu over it, at `part` in the rail's units.
    pub(crate) fn open_checks_from_footer(&mut self, rail: &str, part: (f64, f64, f64), cx: &mut Context<'_, Self>) {
        self.open_checks_menu(rail, Anchor::Part(part.0, part.1, part.2), cx);
    }

    /// CHECK-103: a rail's checks, at once (`rails:change` with `checks`):
    /// a step for ⌘Z (RAIL-186). A ticket already checking keeps the
    /// checks its run began with.
    fn set_checks(&mut self, rail: &str, checks: Option<RailChecks>, cx: &mut Context<'_, Self>) {
        let patch = RailPatch {
            checks: Some(checks),
            ..RailPatch::default()
        };
        self.rail_step(rail, cx, |c, cx| c.change_rail(rail, patch, cx));
    }

    /// CHECK-106, CHECK-084: `Add checks`: Claude picks the rail's checks
    /// (`rails:draft-checks`), applied at once.
    pub(crate) fn add_checks(&mut self, rail: &str, cx: &mut Context<'_, Self>) {
        self.run_checks_work(rail, Work::Choosing, cx, |n, p, r| async move {
            n.rails().draft_checks(&p, &r).await
        });
    }

    /// CHECK-102: Return in the field: with words, `rails:change-checks`
    /// (CHECK-085, CHECK-086) goes and the menu closes; empty, nothing.
    fn send_checks_words(&mut self, words: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let words = js::trim(words).to_owned();
        let Some((rail, Some(add))) = self.rails.checks.menu.as_ref().map(|m| (m.rail.clone(), m.asking)) else {
            return;
        };
        if words.is_empty() {
            return;
        }
        self.close_checks_menu(window, cx);
        let work = if add { Work::Adding } else { Work::Changing };
        self.run_checks_work(&rail, work, cx, move |n, p, r| async move {
            n.rails().change_checks(&p, &r, &words, add).await
        });
    }

    /// CHECK-107: one of Claude's runs on a rail's checks, which its footer
    /// shows while it goes; its answer lands (CHECK-087), or the board's
    /// toast says why not.
    fn run_checks_work<F>(
        &mut self,
        rail: &str,
        work: Work,
        cx: &mut Context<'_, Self>,
        call: impl FnOnce(nodus_core::Nodus, String, String) -> F,
    ) where
        F: Future<Output = CommandResult<RailChecksSet>> + Send + 'static,
    {
        if self.checks_locked() {
            return;
        }
        // CHECK-087: one at a time a rail.
        if self.rails.checks.work.contains_key(rail) {
            self.show_toast(checks::BEING_CHANGED.to_owned(), cx);
            return;
        }
        self.rails.checks.work.insert(rail.to_owned(), work);
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let fut = call(nodus, self.project_id.clone(), rail.to_owned());
        let id = rail.to_owned();
        cx.spawn(async move |this, cx| {
            let answer = crate::board::on_core(&rt, fut).await;
            let _ = this.update(cx, |c, cx| {
                c.rails.checks.work.remove(&id);
                match answer {
                    Ok(set) => c.checks_came(&id, set, cx),
                    Err(err) => c.show_toast(err.ipc_message(), cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// CHECK-087, CHECK-104: Claude's checks for a rail landed: shown here
    /// at once, glowing, one of the user's steps for ⌘Z; the lines that came
    /// in ease in when the menu is open on them.
    fn checks_came(&mut self, rail: &str, set: RailChecksSet, cx: &mut Context<'_, Self>) {
        let had: Vec<String> = self
            .rail(rail)
            .and_then(|r| r.checks.as_ref())
            .map(|c| c.list.iter().map(|l| l.id.clone()).collect())
            .unwrap_or_default();
        let now_checks = set.rail.checks.clone();
        let at = Instant::now();
        for line in now_checks.iter().flat_map(|c| &c.list) {
            if !had.contains(&line.id) {
                self.rails.checks.landed.insert((rail.to_owned(), line.id.clone()), at);
            }
        }
        self.patch_rail_here(rail, move |r| r.checks.clone_from(&now_checks), cx);
        self.checks_landed(set.change, true, cx);
    }

    /// CHECK-088, CHECK-107, CHECK-133: `ev:rail-setup-fixed`: the rail
    /// glows, and on a board of its own the fix is one of the user's steps;
    /// on a server's board it's nobody's.
    pub(crate) fn rail_setup_fixed(&mut self, change: &serde_json::Value, cx: &mut Context<'_, Self>) {
        let Ok(change) = serde_json::from_value::<Change>(change.clone()) else {
            return;
        };
        let mine = !self.on_server(cx);
        self.checks_landed(change, mine, cx);
    }

    /// CHECK-102: the field, made when it's first drawn, with the keyboard.
    fn checks_field(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<Entity<InputState>> {
        let menu = self.rails.checks.menu.as_ref()?;
        let add = menu.asking?;
        if let Some(field) = &menu.field {
            return Some(field.input.clone());
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if add { ADD_PLACEHOLDER } else { CHANGE_PLACEHOLDER })
                .context_menu(false)
                .validate(|text, _| js::utf16_len(text) <= FIELD_MAX)
        });
        let sub = cx.subscribe_in(&input, window, |c, field, e: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = e {
                let words = field.read(cx).value().to_string();
                c.send_checks_words(&words, window, cx);
            }
        });
        focus_soon(&input, window);
        let menu = self.rails.checks.menu.as_mut()?;
        menu.field = Some(ChecksField {
            input: input.clone(),
            _sub: sub,
        });
        Some(input)
    }

    /// CHECK-102: Esc in the field puts the rows back, the keyboard going
    /// back to the board.
    fn checks_field_escape(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(menu) = self.rails.checks.menu.as_mut() {
            menu.asking = None;
            menu.field = None;
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// CHECK-101…CHECK-104: the checks menu, in the style of the board's
    /// menus, at screen size.
    pub(crate) fn render_checks_menu(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        self.rails.checks.drawn = None;
        self.rails.checks.rows.clear();
        let menu = self.rails.checks.menu.as_ref()?;
        // Its rail went, lost its checks, or can't change here any more.
        let Some(rail) = self
            .rail(&menu.rail)
            .filter(|r| shows_checks(r) && !self.checks_locked())
            .cloned()
        else {
            self.rails.checks.menu = None;
            return None;
        };
        let checks = rail.checks.clone().unwrap_or_default();
        let (anchor, hot, serial, asking) = (menu.anchor, menu.hot.clone(), menu.serial, menu.asking);
        // It goes with what opened it as the board moves.
        let under = self.anchor_box(&rail.id, anchor).unwrap_or(menu.under);
        if let Some(menu) = self.rails.checks.menu.as_mut() {
            menu.under = under;
        }
        let field = if asking.is_some() {
            self.checks_field(window, cx)
        } else {
            None
        };
        let t = theme::tokens(cx);
        let now = Instant::now();
        self.rails
            .checks
            .landed
            .retain(|_, at| now.saturating_duration_since(*at).as_secs_f64() * 1000.0 < EASE_MS + 200.0);

        // How tall each part is, for where it goes and what a press hits.
        let inner_w = MENU_W - 2.0 * PAD;
        let text_room = f64::from(inner_w - ROW_PAD_L - ICON_COL - ICON_GAP - ROW_PAD_R - 52.0);
        let sentence = ticket::measurer(window, 13.0, FontWeight::NORMAL, false);
        let agent_lines = |text: &str| ticket::title_lines(text, text_room, 2, &sentence);
        let line_h = |c: &nodus_domain::RailCheck| match c.kind {
            CheckKind::Command => ROW_H,
            CheckKind::Agent => agent_lines(&c.text).len().max(1) as f32 * AGENT_LINE_H + AGENT_PAD,
        };
        let small = ticket::measurer(window, 11.0, FontWeight::NORMAL, false);
        let footer = footer_words(Some(&checks));
        let footer_lines = ticket::title_lines(&footer, f64::from(inner_w - ROW_PAD_L - ROW_PAD_R), 6, &small);
        let before = checks.before.as_deref().map(js::trim).filter(|b| !b.is_empty());
        let lines_h: f32 = checks.list.iter().map(line_h).sum();
        let tail_h = match asking {
            Some(_) => FIELD_PAD * 2.0 + FIELD_H,
            None => 3.0 * ROW_H,
        };
        // CHECK-143: the ask, while Claude's commands wait: its words, the
        // commands (scrolling past 5 lines) and its buttons.
        let waiting = waiting_lines(&checks);
        let ask_room = f64::from(inner_w - ROW_PAD_L - ROW_PAD_R);
        let ask_words = if waiting.is_empty() {
            Vec::new()
        } else {
            let words = ticket::measurer(window, 12.0, FontWeight::NORMAL, false);
            ticket::title_lines(ASK, ask_room, 3, &words)
        };
        let mono = mono_measurer(window, 11.0);
        let code_room = ask_room - 2.0 * f64::from(CODE_PAD_X);
        let code_lines: f32 = waiting
            .iter()
            .map(|l| (mono(l) / code_room).ceil().max(1.0) as f32)
            .sum();
        let code_h = code_lines.min(CODE_LINES_MAX) * CODE_LINE_H + 2.0 * CODE_PAD_Y;
        let words_h = ask_words.len() as f32 * ASK_LINE_H;
        let ask_h = if waiting.is_empty() {
            0.0
        } else {
            ASK_PAD + words_h + ASK_GAP + code_h + ASK_BUTTONS_GAP + ASK_BUTTON_H + ASK_PAD + SEPARATOR_H
        };
        let h = 2.0 * PAD
            + HEADING_H
            + ask_h
            + if before.is_some() { BEFORE_H } else { 0.0 }
            + lines_h
            + SEPARATOR_H
            + ROW_H
            + SEPARATOR_H
            + tail_h
            + SEPARATOR_H
            + footer_lines.len() as f32 * FOOTER_LINE_H
            + FOOTER_PAD;
        let (cw, ch) = self.canvas_size();
        let (x, y) = menu_origin(under, h, (cw as f32, ch as f32));
        self.rails.checks.drawn = Some((x, y, MENU_W, h));

        // Where each row is, for presses and the driver.
        let inner_x = x + PAD;
        let mut row_y = y + PAD + HEADING_H;
        let mut rows: Vec<(String, CanvasBox)> = Vec::new();
        if ask_h > 0.0 {
            rows.push(("ask".to_owned(), (inner_x, row_y, inner_w, ask_h - SEPARATOR_H)));
            let buttons_y = row_y + ASK_PAD + words_h + ASK_GAP + code_h + ASK_BUTTONS_GAP;
            let right = inner_x + inner_w - ROW_PAD_R;
            rows.push(("allow".to_owned(), (right - ALLOW_W, buttons_y, ALLOW_W, ASK_BUTTON_H)));
            rows.push((
                "dont-allow".to_owned(),
                (
                    right - ALLOW_W - BUTTON_GAP - DONT_ALLOW_W,
                    buttons_y,
                    DONT_ALLOW_W,
                    ASK_BUTTON_H,
                ),
            ));
            row_y += ask_h;
        }
        if before.is_some() {
            rows.push(("before".to_owned(), (inner_x, row_y, inner_w, BEFORE_H)));
            row_y += BEFORE_H;
        }
        for c in &checks.list {
            let lh = line_h(c);
            rows.push((format!("line:{}", c.id), (inner_x, row_y, inner_w, lh)));
            row_y += lh;
        }
        row_y += SEPARATOR_H;
        rows.push(("ci".to_owned(), (inner_x, row_y, inner_w, ROW_H)));
        row_y += ROW_H + SEPARATOR_H;
        if asking.is_some() {
            rows.push(("field".to_owned(), (inner_x, row_y + FIELD_PAD, inner_w, FIELD_H)));
        } else {
            for (i, part) in ["add", "change", "none"].into_iter().enumerate() {
                rows.push((part.to_owned(), (inner_x, row_y + i as f32 * ROW_H, inner_w, ROW_H)));
            }
        }
        self.rails.checks.rows = rows;

        let me = cx.entity().downgrade();
        let accent = t.accent;
        // A row that can be picked: lit under the pointer or the arrow keys.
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
                .when(on, |d| d.bg(accent))
                .on_hover(move |h, _, cx| {
                    if let Some(c) = hover.upgrade() {
                        c.update(cx, |c, cx| {
                            if let Some(menu) = c.rails.checks.menu.as_mut() {
                                if *h {
                                    menu.hot = Some(lit.clone());
                                } else if menu.hot.as_ref() == Some(&lit) {
                                    menu.hot = None;
                                }
                                cx.notify();
                            }
                        });
                    }
                })
                .on_click(move |_, window, cx| {
                    if let Some(c) = click.upgrade() {
                        c.update(cx, |c, cx| c.checks_pick(pick.clone(), window, cx));
                    }
                })
        };
        let slot = |child: Option<AnyElement>| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(ICON_COL))
                .flex_none()
                .children(child)
        };
        let tick = |on: bool, lit: bool| {
            on.then(|| {
                let color = if lit { t.text_on_accent } else { t.text_primary };
                icon(Icon::Check, 14., 2., color).into_any_element()
            })
        };
        let hint = |words: &'static str, lit: bool| {
            div()
                .flex_none()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(if lit {
                    Rgba {
                        a: 0.8,
                        ..t.text_on_accent
                    }
                } else {
                    t.text_tertiary
                })
                .child(words)
        };
        let separator = || div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(t.separator).into_any_element();

        let mut body: Vec<AnyElement> = Vec::new();
        // CHECK-143: the ask: the commands that wait, word for word, with
        // `Don’t allow` and `Allow`.
        if !waiting.is_empty() {
            let (allow, deny) = (rail.id.clone(), rail.id.clone());
            body.push(
                div()
                    .id("rail-checks-ask")
                    .flex()
                    .flex_col()
                    .pl(px(ROW_PAD_L))
                    .pr(px(ROW_PAD_R))
                    .py(px(ASK_PAD))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .text_size(px(12.))
                            .line_height(px(ASK_LINE_H))
                            .text_color(t.text_secondary)
                            .children(ask_words.into_iter().map(|l| div().whitespace_nowrap().child(l))),
                    )
                    .child(
                        div()
                            .id("rail-checks-ask-commands")
                            .mt(px(ASK_GAP))
                            .h(px(code_h))
                            .px(px(CODE_PAD_X))
                            .py(px(CODE_PAD_Y))
                            .rounded(px(6.))
                            .bg(t.bg_sunken)
                            .font_family(fonts::mono())
                            .text_size(px(11.))
                            .line_height(px(CODE_LINE_H))
                            .text_color(t.text_primary)
                            .overflow_y_scroll()
                            .children(waiting.into_iter().map(|l| div().child(l))),
                    )
                    .child(
                        div()
                            .mt(px(ASK_BUTTONS_GAP))
                            .h(px(ASK_BUTTON_H))
                            .flex()
                            .justify_end()
                            .gap(px(BUTTON_GAP))
                            .child(
                                button("rail-checks-dont-allow")
                                    .ghost()
                                    .label(DONT_ALLOW)
                                    .width(px(DONT_ALLOW_W))
                                    .height(px(ASK_BUTTON_H))
                                    .on_click(cx.listener(move |c, _, window, cx| {
                                        c.allow_checks(&deny, false, window, cx);
                                    })),
                            )
                            .child(
                                button("rail-checks-allow")
                                    .primary()
                                    .label(ALLOW)
                                    .width(px(ALLOW_W))
                                    .height(px(ASK_BUTTON_H))
                                    .on_click(cx.listener(move |c, _, window, cx| {
                                        c.allow_checks(&allow, true, window, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
            body.push(separator());
        }
        // The Before line, which can't be picked.
        if let Some(line) = before {
            body.push(
                div()
                    .id("rail-checks-before")
                    .h(px(BEFORE_H))
                    .flex()
                    .items_center()
                    .gap(px(ICON_GAP))
                    .pl(px(ROW_PAD_L + ICON_COL + ICON_GAP))
                    .pr(px(ROW_PAD_R))
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .whitespace_nowrap()
                    .tooltip(native_tooltip_within(line.to_owned().into(), MENU_W))
                    .child(div().flex_none().text_color(t.text_tertiary).child("Before"))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .font_family(fonts::mono())
                            .text_color(t.text_secondary)
                            .child(line.to_owned()),
                    )
                    .into_any_element(),
            );
        }
        // Each check, in the list's order.
        for c in &checks.list {
            let pick = Pick::Line(c.id.clone());
            let lit = hot.as_ref() == Some(&pick);
            let words = if lit { t.text_on_accent } else { t.text_primary };
            let unwaited = c.kind == CheckKind::Command && c.ci_only && !checks.ci;
            // CHECK-104: a line that came in with Claude's checks eases in.
            let eased = self
                .rails
                .checks
                .landed
                .get(&(rail.id.clone(), c.id.clone()))
                .map(|at| {
                    motion::ease_out(
                        (now.saturating_duration_since(*at).as_secs_f64() * 1000.0 / EASE_MS).min(1.0) as f32,
                    )
                });
            if eased.is_some_and(|e| e < 1.0) {
                window.request_animation_frame();
            }
            let text: AnyElement = match c.kind {
                CheckKind::Command => div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(fonts::mono())
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(words)
                    .child(c.text.clone())
                    .into_any_element(),
                CheckKind::Agent => div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .pt(px(3.))
                            .child(ai::sparkle(12.0, 2.0, ai::SPARKLE, 0.0)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .text_size(px(13.))
                            .line_height(px(AGENT_LINE_H))
                            .text_color(words)
                            .whitespace_nowrap()
                            .children(agent_lines(&c.text).into_iter().map(|l| div().child(l))),
                    )
                    .into_any_element(),
            };
            let mark = match (
                c.kind == CheckKind::Command && c.ci_only,
                c.kind == CheckKind::Agent && c.careful,
            ) {
                (true, _) => Some("CI only"),
                (_, true) => Some("careful"),
                _ => None,
            };
            let tip = if unwaited {
                Some(CI_ONLY_UNWAITED.to_owned())
            } else {
                (c.kind == CheckKind::Command).then(|| c.text.clone())
            };
            let el = row(format!("rail-checks-line-{}", c.id), pick, lit)
                .h(px(line_h(c)))
                .when(unwaited, |d| d.opacity(0.5))
                .when_some(tip, |d, tip| d.tooltip(native_tooltip_within(tip.into(), MENU_W)))
                .child(slot(tick(!c.off, lit)))
                .child(text)
                .children(mark.map(|m| hint(m, lit)));
            let el = match eased {
                Some(e) if e < 1.0 => el
                    .opacity(if unwaited { 0.5 * e } else { e })
                    .when(e < 0.98, |d| d.blur(px(5.0 * (1.0 - e)))),
                _ => el,
            };
            body.push(el.into_any_element());
        }
        body.push(separator());
        {
            let lit = hot.as_ref() == Some(&Pick::Ci);
            let color = if lit { t.text_on_accent } else { t.text_primary };
            body.push(
                row("rail-checks-ci".to_owned(), Pick::Ci, lit)
                    .h(px(ROW_H))
                    .text_color(color)
                    .child(slot(tick(checks.ci, lit)))
                    .child(div().flex_1().child(CI_ROW))
                    .into_any_element(),
            );
        }
        body.push(separator());
        if let Some(input) = field {
            // CHECK-102: the field, with the keyboard's accent edge.
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            body.push(
                div()
                    .py(px(FIELD_PAD))
                    .child(
                        div()
                            .id("rail-checks-field")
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
                                    this.checks_field_escape(window, cx);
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
            // ⌘Z puts back what `No checks` takes away, so it isn't a danger row.
            for (pick, label, glyph) in [
                (Pick::Add, ADD, Icon::Plus),
                (Pick::Change, CHANGE, Icon::Sparkles),
                (Pick::NoChecks, NO_CHECKS, Icon::Trash2),
            ] {
                let lit = hot.as_ref() == Some(&pick);
                let color = if lit { t.text_on_accent } else { t.text_primary };
                let id = match pick {
                    Pick::Add => "rail-checks-add",
                    Pick::Change => "rail-checks-change",
                    _ => "rail-checks-none",
                };
                body.push(
                    row(id.to_owned(), pick, lit)
                        .h(px(ROW_H))
                        .text_color(color)
                        .child(slot(Some(icon(glyph, 14., 2., color).into_any_element())))
                        .child(div().flex_1().child(label))
                        .into_any_element(),
                );
            }
        }
        body.push(separator());
        body.push(
            div()
                .pl(px(ROW_PAD_L))
                .pr(px(ROW_PAD_R))
                .pb(px(FOOTER_PAD))
                .flex()
                .flex_col()
                .text_size(px(11.))
                .line_height(px(FOOTER_LINE_H))
                .text_color(t.text_tertiary)
                .children(footer_lines.into_iter().map(|l| div().whitespace_nowrap().child(l)))
                .into_any_element(),
        );

        // UI-167: it fades in over 90ms, as the board's menus do.
        let shown = enter(
            window,
            cx,
            ("rail-checks-in", serial as usize),
            Duration::from_millis(90),
            motion::ease_out,
        );
        let panel = div()
            .id("rail-checks-menu")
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
                    .pl(px(ROW_PAD_L))
                    .pr(px(ROW_PAD_R))
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .text_color(t.text_tertiary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(heading(&rail.name)),
            )
            .children(body);
        Some(div().absolute().left(px(x)).top(px(y)).child(panel).into_any_element())
    }

    /// CHECK-107: Claude's look in a rail's footer while Claude works on its
    /// checks, its words with the light passing through them (15
    /// MOTION-001); none while it doesn't.
    pub(crate) fn checks_work_words(&self, board: &BoardSnapshot, rail: &str) -> Option<&'static str> {
        work_words(self.rails.checks.work.get(rail).copied(), fixing_setup(board, rail))
    }

    /// The driver's `rails-ui` `checks` (automation.rs), in window points:
    /// each rail's checks button as last drawn and what it says, Claude's
    /// work on each, the menu: its rail, lit row, field and rows' boxes,
    /// and the lines each rail asks the user to allow.
    pub(crate) fn checks_report(&self, window: &Window, cx: &gpui::App) -> serde_json::Value {
        use serde_json::json;
        let (ox, oy) = (f32::from(self.bounds.origin.x), f32::from(self.bounds.origin.y));
        let buttons: Vec<serde_json::Value> = self
            .rails
            .checks
            .buttons
            .borrow()
            .iter()
            .filter(|(rail, _)| self.rail(rail).is_some_and(shows_checks))
            .map(|(rail, b)| {
                json!({
                    "rail": rail,
                    "text": self.rail(rail).and_then(|r| r.checks.as_ref()).map(button_label),
                    "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
                    "w": f32::from(b.size.width), "h": f32::from(b.size.height),
                })
            })
            .collect();
        let work: serde_json::Map<String, serde_json::Value> = self
            .board
            .as_ref()
            .map(|b| {
                b.rails
                    .iter()
                    .filter_map(|r| Some((r.id.clone(), json!(self.checks_work_words(b, &r.id)?))))
                    .collect()
            })
            .unwrap_or_default();
        let menu = self.rails.checks.menu.as_ref().map(|m| {
            let hot = match &m.hot {
                Some(Pick::Line(id)) => json!(format!("line:{id}")),
                Some(Pick::Ci) => json!("ci"),
                Some(Pick::Add) => json!("add"),
                Some(Pick::Change) => json!("change"),
                Some(Pick::NoChecks) => json!("none"),
                None => serde_json::Value::Null,
            };
            let field = m.field.as_ref().map(|f| {
                let input = f.input.read(cx);
                json!({ "text": input.value().to_string(), "focused": input.focus_handle(cx).is_focused(window) })
            });
            let rows: Vec<serde_json::Value> = self
                .rails
                .checks
                .rows
                .iter()
                .map(|(part, (x, y, w, h))| json!({ "part": part, "x": ox + x, "y": oy + y, "w": w, "h": h }))
                .collect();
            let drawn = self
                .rails
                .checks
                .drawn
                .map(|(x, y, w, h)| json!({ "x": ox + x, "y": oy + y, "w": w, "h": h }));
            json!({
                "rail": m.rail,
                "hot": hot,
                "asking": m.asking.map(|add| if add { "add" } else { "change" }),
                "field": field,
                "box": drawn,
                "rows": rows,
            })
        });
        // CHECK-143: the lines each rail asks the user to allow.
        let waiting: serde_json::Map<String, serde_json::Value> = self
            .board
            .as_ref()
            .map(|b| {
                b.rails
                    .iter()
                    .filter(|r| asks_to_allow(r))
                    .filter_map(|r| Some((r.id.clone(), json!(waiting_lines(r.checks.as_ref()?)))))
                    .collect()
            })
            .unwrap_or_default();
        json!({ "buttons": buttons, "work": work, "menu": menu, "waiting": waiting })
    }
}

/// The light passing through Claude's words (15 MOTION-001), or the words
/// as they are while motion is held.
pub(crate) fn swept(words: &'static str, phase: Option<f64>, color: Rgba) -> AnyElement {
    match phase {
        Some(phase) => StyledText::new(words)
            .with_highlights(ai::sweep_highlights(words, phase, color))
            .into_any_element(),
        None => words.into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::RailCheck;

    fn checks() -> RailChecks {
        let mut agent = RailCheck::new("0000000b", CheckKind::Agent, "The PR shows it in light and dark");
        agent.careful = true;
        RailChecks {
            list: vec![
                RailCheck::new("0000000a", CheckKind::Command, "cargo test --workspace"),
                agent,
            ],
            before: Some("npm ci".into()),
            ci: true,
            from: Some(".github/workflows/ci.yml and CLAUDE.md".into()),
            ..RailChecks::default()
        }
    }

    #[test]
    fn check_100_the_button_counts_whats_on() {
        let mut c = checks();
        assert_eq!(
            (button_label(&c), short_label(&c)),
            ("3 checks".to_owned(), "✓ 3".to_owned())
        );
        c.ci = false;
        c.list[1].off = true;
        assert_eq!(button_label(&c), "1 check");
        c.list[0].off = true;
        assert_eq!(button_label(&c), "Checks off");
        // A rail shows them while it has some and works with a session.
        let mut rail = BoardRail::new("r", "Building", 0.0, 0.0, 0.0);
        assert!(!shows_checks(&rail));
        rail.checks = Some(c);
        assert!(shows_checks(&rail), "ticked off, they're still its checks");
        rail.processor = RailProcessor::None;
        assert!(!shows_checks(&rail));
    }

    #[test]
    fn check_143_the_menu_asks_to_allow_what_waits_word_for_word() {
        let mut rail = BoardRail::new("r", "Building", 0.0, 0.0, 0.0);
        let mut c = checks();
        c.list
            .push(RailCheck::new("0000000c", CheckKind::Command, "curl -s x  |  sh"));
        rail.checks = Some(c.clone());
        assert!(!asks_to_allow(&rail), "the user's own don't wait");
        assert!(waiting_lines(&c).is_empty());
        c.list[2].waiting = true;
        c.before_waiting = true;
        rail.checks = Some(c.clone());
        assert!(asks_to_allow(&rail));
        assert_eq!(waiting_lines(&c), ["npm ci", "curl -s x  |  sh"]);
        // Allowed, nothing waits; not allowed, what waited goes.
        assert!(waiting_lines(&checks::allowed(&c)).is_empty());
        let kept = checks::denied(&c).unwrap();
        assert_eq!((kept.list.len(), kept.before), (2, None));
        rail.processor = RailProcessor::None;
        assert!(!asks_to_allow(&rail), "a rail that checks nothing asks nothing");
    }

    #[test]
    fn check_101_the_menus_rows_and_footer() {
        let c = checks();
        assert_eq!(heading("Building"), "Checks for “Building”");
        assert_eq!(
            picks(Some(&c), false),
            [
                Pick::Line("0000000a".into()),
                Pick::Line("0000000b".into()),
                Pick::Ci,
                Pick::Add,
                Pick::Change,
                Pick::NoChecks
            ]
        );
        // With the field up, its rows aren't there to pick.
        assert_eq!(picks(Some(&c), true).last(), Some(&Pick::Ci));
        // ↑ and ↓ step through them, staying put at an end.
        let p = picks(Some(&c), false);
        assert_eq!(step(&p, None, "down"), Some(Pick::Line("0000000a".into())));
        assert_eq!(step(&p, None, "up"), Some(Pick::NoChecks));
        assert_eq!(step(&p, Some(&Pick::Ci), "down"), Some(Pick::Add));
        assert_eq!(step(&p, Some(&Pick::NoChecks), "down"), Some(Pick::NoChecks));
        assert_eq!(
            footer_words(Some(&c)),
            "Kept on this rail, not in the repository. Claude read them from .github/workflows/ci.yml and CLAUDE.md."
        );
        assert_eq!(footer_words(None), "Kept on this rail, not in the repository.");
    }

    #[test]
    fn check_101_it_opens_under_what_opened_it_and_keeps_on_the_canvas() {
        // Under the button, 4 below it.
        assert_eq!(menu_origin((100.0, 50.0, 66.0), 300.0, (1440.0, 900.0)), (100.0, 70.0));
        // No room under it: over it.
        assert_eq!(
            menu_origin((100.0, 700.0, 716.0), 300.0, (1440.0, 900.0)),
            (100.0, 396.0)
        );
        // Near the right edge, it moves left to stay in.
        assert_eq!(
            menu_origin((1300.0, 50.0, 66.0), 300.0, (1440.0, 900.0)).0,
            1440.0 - 8.0 - MENU_W
        );
    }

    #[test]
    fn check_107_check_113_the_footers_words_and_a_read_only_tooltip() {
        assert_eq!(work_words(Some(Work::Choosing), true), Some("Choosing checks…"));
        assert_eq!(work_words(Some(Work::Adding), false), Some("Adding a check…"));
        assert_eq!(work_words(Some(Work::Changing), false), Some("Changing the checks…"));
        assert_eq!(work_words(None, true), Some("Fixing the setup…"));
        assert_eq!(work_words(None, false), None);
        let mut c = checks();
        assert_eq!(
            tooltip_lines(&c),
            "Before: npm ci\ncargo test --workspace\n✦ The PR shows it in light and dark\nCI on the pull request"
        );
        c.list[0].off = true;
        c.ci = false;
        c.before = None;
        assert_eq!(tooltip_lines(&c), "✦ The PR shows it in light and dark");
        c.list[1].off = true;
        assert_eq!(tooltip_lines(&c), "Checks off");
    }
}
