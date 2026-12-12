//! A rail's pill and its add bar (spec 23 TICKET-010): `+ Add ticket` under
//! a rail while the pointer is on it, it's selected or it's empty, and the
//! bar a click on it opens in its place, in the selection bar's look (spec
//! 11 § Selection bar, 26 ASK-022): ✦, the field, the mic and the send
//! button. Both are drawn at screen size over the board, following pan and
//! zoom, and neither is on a read-only board.

use std::time::{Duration, Instant};

use gpui::component::input::Input;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, CursorStyle, ElementId, FontWeight, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, px,
};
use nodus_board::rails::order::Tickets;
use nodus_board::rails::stations;

use super::icons::{OvIcon, ov_icon};
use super::ink::edges::BAR_ROW;
use super::selection::{label_width, under_origin};
use crate::board::canvas::BoardCanvas;
use crate::board::hud::rgba_mix;
use crate::board::rails::PillState;
use crate::board::scene::{FlowNode, NodeKind};
use crate::components::frosted::frosted;
use crate::components::icon::{Icon, icon};
use crate::components::presence::{self, inert};
use crate::components::tooltip::native_tooltip;
use crate::components::tween::{enter, transition};
use crate::theme::tokens::DUR_MED;
use crate::theme::{self, ai, fonts, motion};

/// TICKET-010: the pill: 28px tall and fully round, its 12px `Plus` and
/// words 5px apart, 10px in on the left and 12px on the right.
pub(crate) const PILL_H: f32 = 28.0;
const PILL_PAD_LEFT: f32 = 10.0;
const PILL_PAD_RIGHT: f32 = 12.0;
const PILL_GAP: f32 = 5.0;
const PILL_ICON: f32 = 12.0;
const PILL_TEXT: f32 = 12.0;
const PILL_WORDS: &str = "Add ticket";
/// It fades and rises in over 180ms, and goes as an overlay does
/// (MOTION-011).
const PILL_IN: Duration = Duration::from_millis(180);
/// The add bar: the selection bar's height, padding and gap, 380px wide.
pub(crate) const BAR_W: f32 = 380.0;
pub(crate) const BAR_H: f32 = 40.0;
const PAD_LEFT: f32 = 12.0;
const PAD_RIGHT: f32 = 6.0;
const GAP: f32 = 4.0;
const SPARK: f32 = 16.0;
const SEND: f32 = 28.0;
const PLACEHOLDER: &str = "What needs doing? One sentence.";

/// A box on the canvas, in px: x, y, w, h.
pub(crate) type CanvasBox = (f32, f32, f32, f32);

/// TICKET-010: the pill's width round words `words` px wide.
pub(crate) fn pill_width(words: f32) -> f32 {
    (PILL_PAD_LEFT + PILL_ICON + PILL_GAP + words + PILL_PAD_RIGHT).ceil()
}

/// TICKET-010: where a pill at `at` (`w` wide) goes so it's clear of the
/// selection bar (`bar`), which sits under the rail too when there's no
/// room above it: just under the bar, else just over it.
pub(crate) fn clear_of(at: (f32, f32), w: f32, bar: Option<CanvasBox>, canvas: (f32, f32)) -> (f32, f32) {
    let Some((bx, by, bw, bh)) = bar else { return at };
    let (x, y) = at;
    let apart = x + w <= bx || bx + bw <= x || y + PILL_H <= by || by + bh <= y;
    if apart {
        return at;
    }
    let lowest = canvas.1 - BAR_ROW - PILL_H;
    let under = by + bh + 8.0;
    let over = (by - 8.0 - PILL_H).max(8.0);
    (x, if under <= lowest { under } else { over })
}

/// Whether a box is on a canvas `canvas` big.
pub(crate) fn on_canvas(b: CanvasBox, canvas: (f32, f32)) -> bool {
    b.0 < canvas.0 && b.1 < canvas.1 && b.0 + b.2 > 0.0 && b.1 + b.3 > 0.0
}

/// What the add bar showed, kept while it sinks away (MOTION-011): its
/// rail, its words and where it was.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BarLook {
    pub rail: String,
    pub text: String,
    pub at: (f32, f32),
}

impl BoardCanvas {
    /// A node's box on the canvas.
    pub(crate) fn screen_box(&self, node: &FlowNode) -> CanvasBox {
        let vp = self.viewport;
        (
            (vp.x + node.position.x * vp.zoom) as f32,
            (vp.y + node.position.y * vp.zoom) as f32,
            (node.size.w * vp.zoom) as f32,
            (node.size.h * vp.zoom) as f32,
        )
    }

    /// TICKET-010: each rail's pill, while it shows (`PillState`), and as
    /// it goes.
    pub(crate) fn render_rail_pills(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        self.rails.pill_boxes.clear();
        let Some(board) = self.board.clone() else {
            return Vec::new();
        };
        let t = theme::tokens(cx);
        let now = Instant::now();
        let locked = self.rails_locked();
        let busy = self.gesture_under_way() || self.rails.page_drag.is_some();
        let open_on = self
            .rails
            .add
            .as_ref()
            .map(|b| b.rail.clone())
            .or_else(|| self.rails.pending_add.clone());
        let tickets = Tickets::new(&board.tickets);
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        let w = pill_width(label_width(window, PILL_WORDS, px(PILL_TEXT)));
        let (cw, ch) = self.canvas_size();
        let canvas = (cw as f32, ch as f32);
        let pointer = self.pointer.map(|p| self.local(p));
        let selection_bar = self.overlays.ask.drawn;
        let rails: Vec<(String, CanvasBox, PillState)> = self
            .nodes
            .iter()
            .filter_map(|n| {
                let NodeKind::Rail { index } = n.kind else { return None };
                let rail = board.rails.get(index)?;
                let empty = tickets.on_rail(&rail.id).is_empty()
                    && stations::places(rail, &tickets).is_empty()
                    && self.rails.chips_on(&rail.id, &on_board).next().is_none();
                let state = PillState {
                    hovered: self.rails.pill.as_ref().is_some_and(|h| h.holds(&rail.id, now)),
                    selected: n.selected,
                    empty,
                    locked,
                    bar_open: open_on.as_deref() == Some(rail.id.as_str()),
                    busy,
                };
                Some((rail.id.clone(), self.screen_box(n), state))
            })
            .collect();
        let mut out = Vec::new();
        for (id, rail_box, state) in rails {
            // Not for a rail off the canvas, which would pin it to an edge.
            let shows = state.shows() && on_canvas(rail_box, canvas);
            let (dur, ease): (Duration, fn(f32) -> f32) = if shows {
                (PILL_IN, motion::ease_out)
            } else {
                (presence::EXIT, presence::ease_in)
            };
            let key = ElementId::Name(format!("rail-pill-shown-{id}").into());
            let shown = transition(window, cx, key, if shows { 1.0 } else { 0.0 }, dur, ease);
            if shown <= 0.0 {
                continue;
            }
            let (x, y) = clear_of(under_origin(rail_box, w, PILL_H, canvas), w, selection_bar, canvas);
            if shows {
                self.rails.pill_boxes.push((id.clone(), (x, y, w, PILL_H)));
            }
            let hovered = pointer.is_some_and(|(px_, py)| {
                let (px_, py) = (px_ as f32, py as f32);
                shows && px_ >= x && px_ <= x + w && py >= y && py <= y + PILL_H
            });
            let color = if hovered { t.text_primary } else { t.text_secondary };
            let pill = div()
                .id(ElementId::Name(format!("rail-pill-{id}").into()))
                .occlude()
                .h(px(PILL_H))
                .pl(px(PILL_PAD_LEFT))
                .pr(px(PILL_PAD_RIGHT))
                .flex()
                .items_center()
                .gap(px(PILL_GAP))
                .rounded_full()
                .map(|d| frosted(d, rgba_mix(t.bg_elevated, 0.86), 24., 1.8))
                .shadow(t.lg())
                .font_family(fonts::UI)
                .text_size(px(PILL_TEXT))
                .line_height(px(16.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .whitespace_nowrap()
                .group_opacity(shown)
                .translate(px(0.), px(4. * (1. - shown)))
                .cursor(CursorStyle::Arrow)
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    cx.stop_propagation();
                    window.prevent_default();
                })
                .on_click(cx.listener({
                    let id = id.clone();
                    move |this, _, _, cx| this.open_add_bar(&id, cx)
                }))
                .child(icon(Icon::Plus, PILL_ICON, 2., color))
                .child(PILL_WORDS);
            let pill = div().absolute().left(px(x)).top(px(y)).child(pill);
            out.push(if shows {
                pill.into_any_element()
            } else {
                inert(pill).into_any_element()
            });
        }
        out
    }

    /// TICKET-010: the add bar, in its rail's pill's place: ✦ (twinkling
    /// while any of the rail's tickets are being prepared), the field with
    /// the keyboard, the mic (TICKET-018) and the send button. It rises in
    /// as the selection bar does and sinks away as it goes (ASK-029).
    pub(crate) fn render_add_bar(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let open = self.add_bar_field(window, cx);
        let (cw, ch) = self.canvas_size();
        let look = open.as_ref().and_then(|(rail, field)| {
            let node = self.node(rail)?;
            let at = under_origin(self.screen_box(node), BAR_W, BAR_H, (cw as f32, ch as f32));
            Some(BarLook {
                rail: rail.clone(),
                text: field.read(cx).value().to_string(),
                at,
            })
        });
        let (look, leaving) = self.overlays.add_bar.frame("rail-add-bar-drawn", look, window, cx)?;
        let field = open.map(|(_, f)| f).filter(|_| leaving.is_none());
        let t = theme::tokens(cx);
        let rise = leaving.unwrap_or_else(|| {
            let key = ElementId::Name(format!("rail-add-bar-rise-{}", look.rail).into());
            enter(window, cx, key, DUR_MED, motion::ease_out)
        });
        let preparing = self.rails.preparing_on(&look.rail) > 0;
        let tw = if preparing && !crate::parity::frozen(cx) && !cx.reduce_motion() {
            let phase = crate::components::ambient::cycle(
                window,
                cx,
                "rail-add-bar-twinkle",
                Duration::from_millis(ai::TWINKLE_MS as u64),
            );
            ai::twinkle(f64::from(phase))
        } else {
            0.0
        };
        let can_send = field.is_some() && !super::trimmed_empty(&look.text);
        let mic = field.as_ref().and_then(|_| self.add_bar_mic(window, cx));
        // While it sinks away its field has gone: its words stay as text.
        let words: AnyElement = match &field {
            Some(field) => Input::new(field)
                .appearance(false)
                .px(px(0.))
                .py(px(0.))
                .text_size(px(14.))
                .into_any_element(),
            None if look.text.is_empty() => div()
                .text_size(px(14.))
                .text_color(t.text_tertiary)
                .child(PLACEHOLDER)
                .into_any_element(),
            None => div()
                .text_size(px(14.))
                .text_color(t.text_primary)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(look.text.clone())
                .into_any_element(),
        };
        let send = div()
            .id("rail-add-send")
            .flex_none()
            .size(px(SEND))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(if can_send { t.accent } else { t.bg_pressed })
            .cursor(CursorStyle::Arrow)
            .tooltip(native_tooltip("Prepare the ticket (Return)".into()))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
            })
            .when(can_send, |d| {
                d.on_click(cx.listener(|this, _, window, cx| this.submit_add_bar(window, cx)))
            })
            .child(ov_icon(
                OvIcon::ArrowUp,
                14.,
                2.4,
                if can_send { t.text_on_accent } else { t.text_tertiary },
            ));
        let bar = div()
            .id(if leaving.is_none() {
                "rail-add-bar"
            } else {
                "rail-add-bar-leaving"
            })
            .occlude()
            .w(px(BAR_W))
            .h(px(BAR_H))
            .flex()
            .items_center()
            .gap(px(GAP))
            .pl(px(PAD_LEFT))
            .pr(px(PAD_RIGHT))
            .rounded(px(14.))
            .map(|d| frosted(d, rgba_mix(t.bg_elevated, 0.86), 24., 1.8))
            .shadow(t.lg())
            .font_family(fonts::UI)
            .text_color(t.text_primary)
            .group_opacity(rise)
            .translate(px(0.), px(6. * (1. - rise)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // Esc closes it, the keyboard going back to the board; the mic
            // takes an Esc first while it records (VOICE-033).
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.close_add_bar(true, window, cx);
                }
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(SPARK))
                    .flex()
                    .justify_center()
                    .child(ai::sparkle(15., 2., ai::SPARKLE, tw)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .mx(px(4.))
                    .flex()
                    .items_center()
                    .child(words),
            )
            .children(mic.map(|m| div().flex_none().child(m)))
            .child(send);
        let bar = div().absolute().left(px(look.at.0)).top(px(look.at.1)).child(bar);
        Some(if leaving.is_some() {
            inert(bar).into_any_element()
        } else {
            bar.into_any_element()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANVAS: (f32, f32) = (1200.0, 800.0);

    /// A rail's box on the canvas at `zoom`, its board box (60, 100,
    /// 286×470) with the view at (40, 20).
    fn rail_at(zoom: f32) -> CanvasBox {
        (40.0 + 60.0 * zoom, 20.0 + 100.0 * zoom, 286.0 * zoom, 470.0 * zoom)
    }

    #[test]
    fn ticket_010_the_pill_and_the_bar_sit_12px_under_the_rail_centred_on_it() {
        let rail = rail_at(1.0);
        let w = pill_width(60.0);
        let (x, y) = under_origin(rail, w, PILL_H, CANVAS);
        assert_eq!((x + w / 2.0, y), (100.0 + 143.0, 120.0 + 470.0 + 12.0));
        let (x, y) = under_origin(rail, BAR_W, BAR_H, CANVAS);
        assert_eq!((x + BAR_W / 2.0, y), (243.0, 602.0));
    }

    #[test]
    fn ticket_010_the_same_size_at_any_zoom_following_the_rail() {
        // The pill's width doesn't change with the zoom: only where it goes.
        assert_eq!(pill_width(60.0), 10.0 + 12.0 + 5.0 + 60.0 + 12.0);
        for zoom in [0.5_f32, 1.0, 1.6] {
            // The view moved right, so the bar isn't kept in at the left.
            let (x0, y0, w0, h0) = rail_at(zoom);
            let rail = (x0 + 400.0, y0, w0, h0);
            for w in [pill_width(60.0), BAR_W] {
                let (x, y) = under_origin(rail, w, PILL_H, (4000.0, 4000.0));
                assert!(
                    (x + w / 2.0 - (rail.0 + rail.2 / 2.0)).abs() < 1e-3,
                    "centred at {zoom}"
                );
                assert_eq!(y, rail.1 + rail.3 + 12.0, "12px under at {zoom}");
            }
        }
    }

    #[test]
    fn ticket_010_kept_8px_inside_the_canvas_and_clear_of_the_prompt_bars_row() {
        let lowest = 800.0 - BAR_ROW - BAR_H;
        // Under it would reach into the prompt bar's row: above, then.
        let rail = (400.0, 300.0, 286.0, 420.0);
        assert_eq!(under_origin(rail, BAR_W, BAR_H, CANVAS).1, 300.0 - 12.0 - BAR_H);
        // Neither under nor above fits: as near under it as fits.
        let tall = (400.0, 20.0, 286.0, 900.0);
        assert_eq!(under_origin(tall, BAR_W, BAR_H, CANVAS).1, lowest);
        // Off the canvas's sides, or wider than it: 8px in.
        let left = (-600.0, 100.0, 286.0, 300.0);
        assert_eq!(under_origin(left, BAR_W, BAR_H, CANVAS).0, 8.0);
        let right = (1100.0, 100.0, 286.0, 300.0);
        assert_eq!(under_origin(right, BAR_W, BAR_H, CANVAS).0, 1200.0 - BAR_W - 8.0);
        assert_eq!(under_origin(rail, 1300.0, BAR_H, CANVAS).0, 8.0);
        // A rail above the canvas: at its top.
        let above = (400.0, -900.0, 286.0, 300.0);
        assert_eq!(under_origin(above, BAR_W, BAR_H, CANVAS).1, 8.0);
    }

    #[test]
    fn ticket_010_the_pill_keeps_clear_of_the_selection_bar() {
        let w = pill_width(60.0);
        // Over the rail, the selection bar is apart from it.
        let at = (494.0, 584.0);
        assert_eq!(clear_of(at, w, Some((300.0, 40.0, 500.0, 40.0)), CANVAS), at);
        assert_eq!(clear_of(at, w, None, CANVAS), at);
        // Under it, in the pill's place: the pill goes 8px under the bar.
        assert_eq!(
            clear_of(at, w, Some((300.0, 584.0, 500.0, 40.0)), CANVAS),
            (494.0, 632.0)
        );
        // No room under the bar: 8px over it.
        let low = (494.0, 650.0);
        assert_eq!(
            clear_of(low, w, Some((300.0, 650.0, 500.0, 40.0)), CANVAS),
            (494.0, 650.0 - 8.0 - PILL_H)
        );
    }

    #[test]
    fn ticket_010_no_pill_for_a_rail_off_the_canvas() {
        assert!(on_canvas((100.0, 100.0, 286.0, 470.0), CANVAS));
        assert!(on_canvas((-200.0, 700.0, 286.0, 470.0), CANVAS), "partly on it");
        assert!(!on_canvas((-300.0, 100.0, 286.0, 470.0), CANVAS));
        assert!(!on_canvas((100.0, 800.0, 286.0, 470.0), CANVAS));
    }
}
