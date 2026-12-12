//! A view's parts (`ViewNode.tsx`, `views.css`): the status dot, refresh
//! (VIEW-129), the approvals strip (VIEW-135), the empty state (VIEW-137,
//! VIEW-138), the error line (VIEW-139), the view's buttons and the tray of
//! tickets it holds (VIEW-168), all in flow units.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, CursorStyle, ElementId, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Rgba, ScrollEvent, StatefulInteractiveElement, Styled, Window, div,
    linear_color_stop, linear_gradient, px, relative,
};
use nodus_board::rails::held;
use nodus_board::rails::loose::{CHIP_H, CHIP_W};
use nodus_domain::{BoardSnapshot, BoardTicket, BoardView, Rect, SessionStatus, ViewCommand};

use super::card::{CardUi, shadows, tip_over_page};
use super::icons::{ViewIcon, view_icon};
use crate::board::canvas::BoardCanvas;
use crate::board::cards::ticket::{self, ChipLook};
use crate::board::nodes::BoardCx;
use crate::board::ticket_drag::GHOST;
use crate::board::units::fu;
use crate::components::tooltip::TooltipPress;
use crate::theme::{self, Tokens, fonts};

pub use super::inputs::{AskBar, TitleEditor, ask_bar, title_editor};

/// `color-mix(in srgb, a p, b)`, premultiplied as Chromium mixes.
pub fn mix(a: Rgba, p: f32, b: Rgba) -> Rgba {
    let alpha = p * a.a + (1.0 - p) * b.a;
    if alpha <= 0.0 {
        return Rgba {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        };
    }
    let ch = |x: f32, y: f32| (p * a.a * x + (1.0 - p) * b.a * y) / alpha;
    Rgba {
        r: ch(a.r, b.r),
        g: ch(a.g, b.g),
        b: ch(a.b, b.b),
        a: alpha,
    }
}

/// `c` at `p` of its alpha.
pub fn fade(c: Rgba, p: f32) -> Rgba {
    Rgba { a: c.a * p, ..c }
}

/// A command is waiting for the user (VIEW-017).
pub fn is_waiting(c: &ViewCommand) -> bool {
    c.approved.as_deref() != Some(c.run.as_str()) && c.denied.as_deref() != Some(c.run.as_str())
}

/// Runs a core command and hands its result back on the UI thread.
pub fn on_core<T: Send + 'static>(
    cx: &mut App,
    fut: impl Future<Output = T> + Send + 'static,
    done: impl FnOnce(T, &mut App) + 'static,
) {
    let rt = crate::board::core_rt(cx);
    cx.spawn(async move |cx| {
        let value = crate::board::on_core(&rt, fut).await;
        cx.update(|cx| done(value, cx));
    })
    .detach();
}

/// The core.
pub fn nodus(cx: &App) -> nodus_core::Nodus {
    cx.global::<crate::shell::window::Core>().0.clone()
}

/// The 7px status dot (`.status-dot.is-small`): working breathes, waiting
/// pulses (held at their first keyframe in parity shots).
pub fn status_dot(
    view_id: &str,
    status: SessionStatus,
    z: f32,
    tip: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = theme::tokens(cx);
    let frozen = crate::parity::frozen(cx);
    let working = status == SessionStatus::Working;
    let fill = if working { t.status_working } else { t.status_waiting };
    let ring_at = move |delta: f32| -> gpui::BoxShadow {
        if working {
            // status-breathe-small, 1.6s ease-in-out: 2px at 22% ⇄ 3.5px at 10%.
            let e = (1.0 - (delta * std::f32::consts::TAU).cos()) / 2.0;
            let spread = 2.0 + 1.5 * e;
            let a = 0.22 - 0.12 * e;
            theme::tokens::shadow(0.0, 0.0, 0.0, spread * z, fade(fill, a))
        } else {
            // status-pulse, 1.1s ease-out: 0 at 55% → 8px transparent.
            let e = 1.0 - (1.0 - delta).powi(3);
            theme::tokens::shadow(0.0, 0.0, 0.0, 8.0 * e * z, fade(fill, 0.55 * (1.0 - e)))
        }
    };
    let id = ElementId::Name(format!("view-dot-{view_id}").into());
    let press = window.use_keyed_state((id.clone(), "tip"), cx, |_, _| TooltipPress::default());
    let leave = view_id.to_owned();
    let dot = div()
        .id(id.clone())
        .flex_none()
        .size(fu(7.))
        .rounded_full()
        .bg(fill)
        .shadow(vec![ring_at(0.0)])
        .on_hover(move |h, _, cx| {
            if !*h {
                super::swap::set_tooltip(&leave, false, cx);
            }
        })
        .tooltip(tip_over_page(view_id, tip.into(), press));
    if frozen {
        return dot.into_any_element();
    }
    let period = if working { 1600 } else { 1100 };
    let delta = crate::components::ambient::cycle(window, cx, (id, "breathe"), Duration::from_millis(period));
    dot.shadow(vec![ring_at(delta)]).into_any_element()
}

/// VIEW-129: runs the view's commands (and asks its brain, with a refresh);
/// the first that failed shows on the view.
pub fn refresh(ui: &Entity<CardUi>, project_id: &str, view_id: &str, cx: &mut App) {
    if project_id.is_empty() || ui.read(cx).refreshing {
        return;
    }
    ui.update(cx, |u, cx| {
        u.refreshing = true;
        cx.notify();
    });
    let nodus = nodus(cx);
    let (p, v) = (project_id.to_owned(), view_id.to_owned());
    let ui = ui.clone();
    on_core(
        cx,
        async move {
            nodus
                .views()
                .refresh(&p, &v)
                .await
                .map_err(|e| super::reason(&e.ipc_message()))
        },
        move |results, cx| {
            ui.update(cx, |u, cx| {
                u.refreshing = false;
                cx.notify();
            });
            let message = match results {
                Ok(results) => results
                    .iter()
                    .find(|r| r.error.is_some() || r.code != Some(0))
                    .map(|r| match &r.error {
                        Some(error) => format!("“{}” failed: {error}", r.name),
                        None => format!(
                            "“{}” exited with code {}",
                            r.name,
                            r.code.map_or_else(|| "null".to_owned(), |c| c.to_string())
                        ),
                    }),
                Err(reason) => Some(reason),
            };
            if let Some(message) = message {
                CardUi::set_error(&ui, message, cx);
            }
        },
    );
}

/// A `.btn` in flow units: `.btn`, `.btn-primary` or `.btn-ghost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    Default,
    Primary,
    Ghost,
}

/// A card button (`nodrag`), `children` before `label`.
#[allow(clippy::too_many_arguments)]
pub fn card_btn(
    select: Option<(&BoardCx, &str)>,
    key: String,
    kind: Btn,
    label: Option<&'static str>,
    lead: Option<AnyElement>,
    disabled: bool,
    z: f32,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = theme::tokens(cx);
    let hovered = window.use_keyed_state(ElementId::Name(format!("{key}-hover").into()), cx, |_, _| false);
    let hot = *hovered.read(cx) && !disabled;
    let select = select.map(|(b, id)| (b.actions.clone(), id.to_owned()));
    let (rest, hover, border, text, shadow) = match kind {
        Btn::Default => (t.bg_elevated, t.bg_hover, t.border_strong, t.text_primary, true),
        Btn::Primary => (t.accent, t.accent_hover, fade(t.accent, 0.0), t.text_on_accent, true),
        Btn::Ghost => (
            fade(t.bg_elevated, 0.0),
            t.bg_hover,
            fade(t.bg_elevated, 0.0),
            t.text_primary,
            false,
        ),
    };
    div()
        .id(ElementId::Name(key.into()))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(fu(6.))
        .h(fu(28.))
        .px(fu(12.))
        .rounded(fu(6.))
        .border(fu(0.5))
        .border_color(border)
        .bg(if hot { hover } else { rest })
        .when(shadow, |d| d.shadow(shadows(&t.shadow_sm, z)))
        .text_size(fu(13.))
        .line_height(fu(18.2))
        .font_family(fonts::UI)
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .text_color(text)
        .when(disabled, |d| d.opacity(0.45))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!disabled, |d| {
            let h = hovered.clone();
            d.on_hover(move |v, _, cx| {
                h.update(cx, |s, cx| {
                    *s = *v;
                    cx.notify();
                });
            })
            .when(kind != Btn::Primary, |d| d.active(move |s| s.bg(t.bg_pressed)))
            .on_click(move |e, window, cx| {
                if let Some((actions, id)) = &select {
                    actions.click_select(id, &e.modifiers(), cx);
                }
                on_click(window, cx);
            })
        })
        .children(lead)
        .children(label)
        .into_any_element()
}

/// The error line (`.view-error`, `role="status"`).
pub fn error_line(message: String, _z: f32, t: &Tokens) -> AnyElement {
    div()
        .flex_none()
        .px(fu(12.))
        .py(fu(7.))
        .border_t(fu(0.5))
        .border_color(t.separator)
        .text_size(fu(12.))
        .line_height(fu(16.8))
        .text_color(t.status_waiting)
        .child(message)
        .into_any_element()
}

/// Commands waiting for the user (VIEW-135), drawn by the board outside the
/// page so the page can't draw over them.
pub fn approvals(
    view: &BoardView,
    board: &BoardCx,
    ui: &Entity<CardUi>,
    z: f32,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let waiting: Vec<ViewCommand> = view
        .commands
        .iter()
        .flatten()
        .filter(|c| is_waiting(c))
        .cloned()
        .collect();
    if waiting.is_empty() {
        return None;
    }
    let t = theme::tokens(cx);
    let mut items = Vec::new();
    for (i, c) in waiting.iter().enumerate() {
        // SCHED-064: one the user turned off runs only when asked.
        let every = c
            .every
            .filter(|_| c.paused != Some(true))
            .map(|e| format!(" {}", super::every_label(e)))
            .unwrap_or_default();
        let actions: Vec<AnyElement> = [(false, Btn::Ghost, "Don’t allow"), (true, Btn::Primary, "Allow")]
            .into_iter()
            .map(|(allow, kind, label)| {
                let (ui, project, view_id, name) = (
                    ui.clone(),
                    board.project_id.to_string(),
                    view.id.clone(),
                    c.name.clone(),
                );
                card_btn(
                    Some((board, &view.id)),
                    format!("view-approve-{allow}-{i}-{}", view.id),
                    kind,
                    Some(label),
                    None,
                    false,
                    z,
                    move |_, cx| approve(&ui, &project, &view_id, &name, allow, cx),
                    window,
                    cx,
                )
            })
            .collect();
        items.push(
            div()
                .flex()
                .flex_col()
                .gap(fu(8.))
                .child(
                    div()
                        .text_size(fu(12.))
                        .line_height(fu(16.8))
                        .text_color(t.text_secondary)
                        .child(format!("This view wants to run{every}:"))
                        .child(
                            div()
                                .id(ElementId::Name(format!("view-approve-cmd-{i}-{}", view.id).into()))
                                .mt(fu(5.))
                                .max_h(fu(72.))
                                .px(fu(8.))
                                .py(fu(6.))
                                .rounded(fu(6.))
                                .bg(t.bg_sunken)
                                .font_family(fonts::mono())
                                .text_size(fu(11.))
                                .line_height(fu(16.5))
                                .text_color(t.text_primary)
                                .overflow_y_scroll()
                                .child(c.run.clone()),
                        ),
                )
                .child(div().flex().justify_end().gap(fu(6.)).children(actions))
                .into_any_element(),
        );
    }
    Some(
        div()
            .id(ElementId::Name(format!("view-approvals-{}", view.id).into()))
            .flex()
            .flex_col()
            .gap(fu(8.))
            .flex_none()
            .max_h(relative(0.45))
            .px(fu(12.))
            .py(fu(10.))
            // The panel's top corners: GPUI's overflow clip is square.
            .rounded_t(fu(14.))
            .border_b(fu(0.5))
            .border_color(t.separator)
            .bg(mix(t.accent, 0.07, t.bg_elevated))
            .overflow_y_scroll()
            .children(items)
            .into_any_element(),
    )
}

fn approve(ui: &Entity<CardUi>, project_id: &str, view_id: &str, name: &str, allow: bool, cx: &mut App) {
    if project_id.is_empty() {
        return;
    }
    let nodus = nodus(cx);
    let (p, v, n) = (project_id.to_owned(), view_id.to_owned(), name.to_owned());
    let ui = ui.clone();
    on_core(
        cx,
        async move {
            nodus
                .views()
                .approve(&p, &v, &n, allow)
                .await
                .map_err(|e| super::reason(&e.ipc_message()))
        },
        move |result, cx| {
            if let Err(reason) = result {
                CardUi::set_error(&ui, reason, cx);
            }
        },
    );
}

/// Before there's a page (VIEW-137): building, waiting on the user, or
/// nothing yet; then the description.
#[allow(clippy::too_many_arguments)]
pub fn empty_state(
    view: &BoardView,
    board: &BoardCx,
    ui: &Entity<CardUi>,
    working: bool,
    waiting: bool,
    z: f32,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = theme::tokens(cx);
    let id = view.id.clone();
    let title = |text: &'static str| {
        div()
            .text_size(fu(13.))
            .line_height(fu(18.2))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_primary)
            .child(text)
    };
    let open = {
        let (actions, id) = (board.actions.clone(), id.clone());
        move |_: &mut Window, cx: &mut App| actions.open_view_session(&id, cx)
    };
    let mut children: Vec<AnyElement> = Vec::new();
    if working {
        // MOTION-032: the page being built, where 0.9.4 spun a loader.
        children.push(super::building::skeleton(&id, z, window, cx));
        children.push(super::building::title(&id, z, window, cx));
        children.push(card_btn(
            Some((board, &id)),
            format!("view-watch-{id}"),
            Btn::Ghost,
            Some("Watch it work"),
            None,
            false,
            z,
            open,
            window,
            cx,
        ));
    } else if waiting {
        children.push(title("Claude needs you to carry on").into_any_element());
        children.push(card_btn(
            Some((board, &id)),
            format!("view-open-{id}"),
            Btn::Default,
            Some("Open its session"),
            None,
            false,
            z,
            open,
            window,
            cx,
        ));
    } else {
        children.push(title("No page yet").into_any_element());
        let (ui, project, view_id) = (ui.clone(), board.project_id.to_string(), id.clone());
        children.push(card_btn(
            Some((board, &id)),
            format!("view-build-{id}"),
            Btn::Default,
            Some("Build it"),
            Some(view_icon(ViewIcon::WandSparkles, 14.0 * z, 2.0, t.text_primary).into_any_element()),
            false,
            z,
            move |_, cx| build(&ui, &project, &view_id, cx),
            window,
            cx,
        ));
    }
    children.push(
        div()
            .max_w(fu(44.0 * 7.2))
            .text_size(fu(12.))
            .line_height(fu(17.4))
            .text_color(t.text_tertiary)
            .line_clamp(4)
            .child(view.description.clone())
            .into_any_element(),
    );
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(fu(10.))
        .px(fu(28.))
        .py(fu(20.))
        .text_center()
        .text_color(t.text_secondary)
        .children(children)
        .into_any_element()
}

/// VIEW-138: `Build it` asks the brain to build the view.
fn build(ui: &Entity<CardUi>, project_id: &str, view_id: &str, cx: &mut App) {
    if project_id.is_empty() {
        return;
    }
    let nodus = nodus(cx);
    let (p, v) = (project_id.to_owned(), view_id.to_owned());
    let ui = ui.clone();
    on_core(
        cx,
        async move {
            nodus
                .views()
                .ask(&p, &v, "Build this view.")
                .await
                .map_err(|e| super::reason(&e.ipc_message()))
        },
        move |result, cx| {
            if let Err(reason) = result {
                CardUi::set_error(&ui, reason, cx);
            }
        },
    );
}

// ---- the tray (VIEW-168) ---------------------------------------------------------------

/// VIEW-168: the tray's height; its chips' inset from the panel's left, the
/// gap between them, and how far under the tray's top they sit (its
/// hairline, then 10); the fade at an edge with chips past it.
pub const TRAY_H: f64 = 64.0;
const TRAY_LEFT: f64 = 12.0;
const TRAY_GAP: f64 = 8.0;
const TRAY_TOP: f64 = 11.0;
const TRAY_FADE: f32 = 16.0;

/// VIEW-168: the `i`th chip's left along the row, before it's scrolled.
pub fn tray_x(i: usize) -> f64 {
    TRAY_LEFT + i as f64 * (CHIP_W + TRAY_GAP)
}

/// VIEW-168: how far a row of `n` chips scrolls sideways in a panel `w` wide.
pub fn tray_room(n: usize, w: f64) -> f64 {
    match n {
        0 => 0.0,
        n => (tray_x(n - 1) + CHIP_W + TRAY_LEFT - w).max(0.0),
    }
}

impl BoardCanvas {
    /// VIEW-168: the tickets a view's tray shows: those it holds, in its
    /// order, unless its page draws them.
    pub(crate) fn tray_tickets<'a>(board: &'a BoardSnapshot, view: &BoardView) -> Vec<&'a BoardTicket> {
        if !view.has_ticket_tray() {
            return Vec::new();
        }
        held::held(&board.tickets, &view.id)
    }

    /// How far a view's tray has scrolled, within what it can.
    fn tray_scrolled(&self, view_id: &str, n: usize, w: f64) -> f64 {
        let at = self.rails.tray_scroll.get(view_id).copied().unwrap_or(0.0);
        at.clamp(0.0, tray_room(n, w))
    }

    /// VIEW-168: a held ticket's chip in its view's tray, in board units:
    /// the tray is the bottom of the view's panel.
    pub(crate) fn tray_chip(&self, view_id: &str, ticket_id: &str) -> Option<Rect> {
        let board = self.board.as_ref()?;
        let view = board.views.iter().find(|v| v.id == view_id)?;
        let held = Self::tray_tickets(board, view);
        let i = held.iter().position(|t| t.id == ticket_id)?;
        let node = self.node(view_id)?;
        let scroll = self.tray_scrolled(view_id, held.len(), node.size.w);
        Some(Rect {
            x: node.position.x + tray_x(i) - scroll,
            y: node.position.y + node.size.h - TRAY_H + TRAY_TOP,
            w: CHIP_W,
            h: CHIP_H,
        })
    }

    /// VIEW-168: the tray at the bottom of a view's panel, `w` wide: a
    /// hairline, then the tickets it holds as chips in a row that scrolls
    /// sideways, faded at an edge with chips past it. Its chips have the
    /// board's pointer: their card, click, menu and lift are a rail's
    /// chips' (TICKET-020…TICKET-026). None while it holds none.
    pub(crate) fn render_ticket_tray(
        &mut self,
        board: &BoardSnapshot,
        view: &BoardView,
        w: f64,
        z: f32,
        window: &mut Window,
        cx: &mut gpui::Context<'_, Self>,
    ) -> Option<AnyElement> {
        let held: Vec<BoardTicket> = Self::tray_tickets(board, view).into_iter().cloned().collect();
        if held.is_empty() {
            return None;
        }
        let t = theme::tokens(cx);
        let now = Instant::now();
        let n = held.len();
        let scroll = self.tray_scrolled(&view.id, n, w);
        let room = tray_room(n, w);
        let mut chips: Vec<AnyElement> = Vec::new();
        for (i, tk) in held.iter().enumerate() {
            // TICKET-026: a lifted chip's place shows it faintly, also while
            // it glides back.
            let ghost = self.lifted_ticket() == Some(tk.id.as_str()) || self.settling(&tk.id, now) == Some(true);
            let look = ChipLook {
                ring: self.rails.ring(&tk.id, now),
                ..ChipLook::default()
            };
            if look.ring.is_some() {
                window.request_animation_frame();
            }
            let (press, menu, hover) = (tk.id.clone(), tk.id.clone(), tk.id.clone());
            chips.push(
                div()
                    .id(ElementId::Name(format!("tray-ticket-{}", tk.id).into()))
                    .absolute()
                    .left(fu((tray_x(i) - scroll) as f32))
                    .top(fu(TRAY_TOP as f32))
                    .w(fu(CHIP_W as f32))
                    .h(fu(CHIP_H as f32))
                    .cursor(CursorStyle::PointingHand)
                    .child(ticket::chip(tk, look, z, &t, window, cx).when(ghost, |d| d.opacity(GHOST)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.press_ticket(&press, e, window, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_ticket_menu(&menu, e.position, cx);
                        }),
                    )
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.ticket_hover(&hover, *hovered, cx)))
                    .into_any_element(),
            );
        }
        let clear = Rgba {
            a: 0.0,
            ..t.bg_elevated
        };
        let fade = |left: bool| {
            div()
                .absolute()
                .top(fu(1.))
                .bottom_0()
                .w(fu(TRAY_FADE))
                .map(|d| if left { d.left_0() } else { d.right_0() })
                .bg(linear_gradient(
                    if left { 90. } else { 270. },
                    linear_color_stop(t.bg_elevated, 0.),
                    linear_color_stop(clear, 1.),
                ))
        };
        let view_id = view.id.clone();
        Some(
            div()
                .id(ElementId::Name(format!("view-tray-{}", view.id).into()))
                .relative()
                .flex_none()
                .w_full()
                .h(fu(TRAY_H as f32))
                .overflow_hidden()
                .child(div().absolute().left_0().top_0().w_full().h(fu(1.)).bg(t.separator))
                .children(chips)
                .when(scroll > 0.5, |d| d.child(fade(true)))
                .when(scroll < room - 0.5, |d| d.child(fade(false)))
                // A press on the tray never selects the view (VIEW-142).
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll(cx.listener(move |this, e: &ScrollEvent, _, cx| this.tray_wheel(&view_id, n, w, e, cx)))
                .into_any_element(),
        )
    }

    /// VIEW-168: a wheel over the tray scrolls its row sideways, a vertical
    /// one too; one the row can't use pans the board (VIEW-041).
    fn tray_wheel(&mut self, view_id: &str, n: usize, w: f64, e: &ScrollEvent, cx: &mut gpui::Context<'_, Self>) {
        let d = e.delta.pixel_delta(px(16.));
        let (dx, dy) = (f64::from(f32::from(d.x)), f64::from(f32::from(d.y)));
        let along = if dx.abs() >= dy.abs() { dx } else { dy };
        let was = self.tray_scrolled(view_id, n, w);
        let next = (was - along / self.viewport.zoom.max(0.01)).clamp(0.0, tray_room(n, w));
        if (next - was).abs() < 0.01 {
            return;
        }
        cx.stop_propagation();
        self.rails.tray_scroll.insert(view_id.to_owned(), next);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_168_the_tray_lays_its_chips_out_in_a_row_that_scrolls() {
        // 12 in from the panel's left, 8 apart.
        assert_eq!((tray_x(0), tray_x(1), tray_x(2)), (12.0, 144.0, 276.0));
        // Three chips fit a 480-wide panel; five scroll by what's past it,
        // with 12 to spare at the right.
        assert_eq!(tray_room(0, 480.0), 0.0);
        assert_eq!(tray_room(3, 480.0), 0.0);
        assert_eq!(tray_room(5, 480.0), 540.0 + CHIP_W + 12.0 - 480.0);
        // The tray is the panel's bottom 64; its chips sit 10 under its hairline.
        assert_eq!(TRAY_H - TRAY_TOP - CHIP_H, 9.0);
    }
}
