//! A rail on the board (spec 23): a tinted lane with no edge or shadow
//! (RAIL-020, RAIL-021), its header with the name, mode and pace
//! (RAIL-022, RAIL-023), its tickets drawn as a diagram with the arrows
//! between them and the places of those that moved on (RAIL-040…RAIL-048),
//! the dashed chips of tickets Claude is preparing for it and of those it
//! couldn't (TICKET-066, TICKET-067), the footer with its progress
//! (RAIL-025), what an empty one says (RAIL-026), asks while it isn't set
//! up (RAIL-174…RAIL-178) and explains once it is (its sentence,
//! RAIL-187…RAIL-189, also its header's tooltip), its ports (RAIL-024),
//! its ring while it's selected (RAIL-020) and its hot style while a note
//! is dragged over it (RAIL-034). Inside the lane, lengths are board units
//! ([`fu`]). The ticket's card, which floats over the board in screen
//! pixels, is here too (TICKET-020).

use std::time::{Duration, Instant};

use gpui::component::input::{Redo, Undo};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, CursorStyle, ElementId, Focusable as _, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, PathBuilder, PathStyle, Rgba, StatefulInteractiveElement,
    Styled, StyledText, Window, canvas, div, fill, point, px,
};
use lyon::tessellation::{LineCap, LineJoin, StrokeOptions};
use nodus_board::geometry::Point;
use nodus_board::rails::checks;
use nodus_board::rails::diagram::{self, ARROW_HEAD, ARROW_W, CHIP_H, CHIP_W, FOOTER_GAP, FOOTER_H, INSET, arrow_line};
use nodus_board::rails::order::{self, Tickets};
use nodus_board::rails::outputs::{self, FooterCounts};
use nodus_board::rails::state;
use nodus_board::rails::text::{self, Bit, Part};
use nodus_board::routes;
use nodus_domain::{
    BoardRail, BoardSnapshot, BoardTicket, CheckState, CheckStep, CheckStepKind, InkColor, RailMode, TicketStatus, js,
};

use super::ticket::{self, ChipLook, Tone};
use crate::board::canvas::BoardCanvas;
use crate::board::moments::Leg;
use crate::board::overlays::ink::{link_rgba, shape_tone};
use crate::board::rail_checks;
use crate::board::rail_lane::{self as lane, Guesses};
use crate::board::rail_sentence as sentence;
use crate::board::rails::Prep;
use crate::board::units::fu;
use crate::components::icon::{Icon, icon};
use crate::components::tooltip::{native_tooltip, native_tooltip_within};
use crate::theme::{self, ai, fonts, motion, tokens::Tokens};
use crate::usage::Via;

/// RAIL-021: the lane's corners.
const RADIUS: f32 = 16.0;
/// RAIL-020: the ring round a selected rail.
const RING: f32 = 2.0;
/// RAIL-024: a port's size and edge.
const PORT: f32 = 10.0;
const PORT_EDGE: f32 = 1.5;
/// TICKET-020: the ticket's card.
pub const CARD_W: f32 = 320.0;
/// RAIL-025: the footer line's font size.
const FOOTER_SIZE: f32 = 11.0;
/// RAIL-025, SRV-227: how wide the restart wait's tooltip wraps.
const HOST_TIP_W: f32 = 300.0;
/// TICKET-066: a preparing chip's corners, and its entrance.
const PREP_RADIUS: f32 = 8.0;
const PREP_IN_MS: u64 = 300;
const CARD_MAX_H: f32 = 420.0;
/// RAIL-187: the pointer rests this long on the header before its tooltip
/// says the sentence.
const TIP_DELAY: Duration = Duration::from_millis(500);

/// The purple of what a rail's brain set (SHAPE-013's words and edge tones).
fn brain_tone(t: &Tokens) -> (Rgba, Rgba) {
    let (_, edge, words) = shape_tone(t, InkColor::Purple);
    (edge, words)
}

/// A port on a rail's edge (RAIL-024): where, in the rail's units; its edge
/// (a link's colour where one meets it); whether a drag from it draws a
/// link into the rail.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Port {
    pub at: Point,
    pub edge: Option<Rgba>,
    pub into: bool,
}

/// RAIL-024: a rail's ports: one where each of its links meets its box, and
/// at the middle of a side no link meets. A port on the left side takes
/// links in.
pub fn ports(w: f64, h: f64, ends: &[(Point, Rgba)]) -> Vec<Port> {
    let left = |p: &Point| p.x <= 0.5;
    let right = |p: &Point| p.x >= w - 0.5;
    let mut out: Vec<Port> = ends
        .iter()
        .map(|(at, color)| Port {
            at: *at,
            edge: Some(*color),
            into: left(at),
        })
        .collect();
    if !ends.iter().any(|(p, _)| left(p)) {
        out.push(Port {
            at: Point { x: 0.0, y: h / 2.0 },
            edge: None,
            into: true,
        });
    }
    if !ends.iter().any(|(p, _)| right(p)) {
        out.push(Port {
            at: Point { x: w, y: h / 2.0 },
            edge: None,
            into: false,
        });
    }
    out
}

impl BoardCanvas {
    /// A rail's lane and everything in it, `w`×`h` board units as drawn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_rail(
        &mut self,
        board: &BoardSnapshot,
        index: usize,
        w: f64,
        h: f64,
        zoom: f32,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let t = theme::tokens(cx);
        let rail = &board.rails[index];
        let tickets = Tickets::new(&board.tickets);
        // TICKET-066, TICKET-067: the tickets Claude is preparing for it,
        // and those it couldn't, after its tickets.
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        let prepping: Vec<(u64, String, bool)> = self
            .rails
            .chips_on(&rail.id, &on_board)
            .map(|d| (d.key, d.sentence.clone(), matches!(d.state, Prep::Failed { .. })))
            .collect();
        let layout = Self::rail_layout_with(board, rail, w, prepping.len());
        let counts = outputs::footer_counts(rail, &tickets);
        let is_rail = |id: &str| board.rails.iter().any(|r| r.id == id);
        let moves_on = outputs::leads_to_a_rail(&board.links, &rail.id, is_rail);
        let rail_name = |id: &str| board.rails.iter().find(|r| r.id == id).map(|r| r.name.clone());
        let interactive = !self.rails_locked();
        let hot = self.rails.hot.as_deref() == Some(rail.id.as_str());
        let now = Instant::now();
        let rid = rail.id.clone();

        // RAIL-021, RAIL-034: the lane, and its hot style.
        let lane = div()
            .absolute()
            .inset_0()
            .rounded(fu(RADIUS))
            .bg(t.bg_sunken)
            .when(hot, |d| {
                let accent = t.accent;
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(fu(RADIUS))
                        .bg(Rgba { a: 0.06, ..accent })
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, _, window, _| {
                                    ticket::dashed_rect(
                                        bounds.origin,
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.size.height),
                                        RADIUS * zoom,
                                        1.5 * zoom,
                                        (6.0 * zoom, 4.0 * zoom),
                                        accent,
                                        window,
                                    );
                                },
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        ),
                )
            });

        // RAIL-047: the needs' arrows, under the chips.
        let (brain_edge, brain_words) = brain_tone(&t);
        let plain = Rgba {
            a: t.text_tertiary.a * 0.7,
            ..t.text_tertiary
        };
        let arrows: Vec<(Vec<Point>, bool)> = layout
            .arrows
            .iter()
            .map(|a| (arrow_line(&a.corners), a.brain))
            .collect();
        let arrows_layer = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let z = f64::from(zoom);
                let at = |p: Point| {
                    point(
                        bounds.origin.x + px((p.x * z) as f32),
                        bounds.origin.y + px((p.y * z) as f32),
                    )
                };
                for (line, brain) in &arrows {
                    let color = if *brain { brain_edge } else { plain };
                    paint_arrow(line, *brain, color, zoom, &at, window);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        // RAIL-044…RAIL-048: the chips and places.
        let mut chips: Vec<AnyElement> = Vec::new();
        for slot in &layout.slots {
            let Some(tk) = tickets.get(&slot.id) else { continue };
            let transit = self.moments.transit(&slot.id).cloned();
            let (x, y) = (slot.rect.x as f32, slot.rect.y as f32);
            let at = |el: gpui::Stateful<gpui::Div>| {
                el.absolute()
                    .left(fu(x))
                    .top(fu(y))
                    .w(fu(CHIP_W as f32))
                    .h(fu(CHIP_H as f32))
            };
            if let Some(to) = &slot.moved_to {
                // RAIL-111: the chip folds where it was, and its place fades
                // in as the fold ends.
                let leaving = transit.as_ref().filter(|tr| !tr.copy && tr.from_rail == rail.id);
                let (fold, place_opacity) = match leaving.and_then(|tr| tr.leg(now).map(|l| (tr, l))) {
                    Some((_, Leg::Fold(p))) => (Some(motion::ease_in_out(p)), 0.0),
                    Some((tr, _)) => (None, (tr.since_fold(now) / 160.0).clamp(0.0, 1.0) as f32),
                    None => (None, 1.0),
                };
                let key = ElementId::Name(format!("rail-place-{}", tk.id).into());
                let el = match fold {
                    Some(e) => at(div().id(key)).child(ticket::chip(
                        tk,
                        ChipLook {
                            fold: e,
                            ..ChipLook::default()
                        },
                        zoom,
                        &t,
                        window,
                        cx,
                    )),
                    // The pill it folded to, in the middle of its slot; where
                    // it went when the pointer rests on it.
                    None => {
                        // TICKET-060: one that went into a view names it.
                        let to = match tk.held_by().filter(|_| to.is_empty()) {
                            Some(view) => board
                                .views
                                .iter()
                                .find(|v| v.id == view)
                                .map(|v| format!("“{}”", v.title))
                                .unwrap_or_default(),
                            None => rail_name(to).unwrap_or_default(),
                        };
                        let pill = slot.drawn();
                        div()
                            .id(key)
                            .absolute()
                            .left(fu(pill.x as f32))
                            .top(fu(pill.y as f32))
                            .w(fu(pill.w as f32))
                            .h(fu(pill.h as f32))
                            .tooltip(native_tooltip(ticket::place_text(tk, &to).into()))
                            .child(ticket::place(tk.label(), place_opacity, zoom, &t))
                    }
                };
                let id = tk.id.clone();
                let el = el
                    .cursor(CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| this.show_ticket(&id, cx)));
                chips.push(el.into_any_element());
                continue;
            }
            // TICKET-026…TICKET-028: a lifted chip's place shows it faintly,
            // also while it glides back; one gliding into a new rail is drawn
            // over the board until it's there, and a working one held is
            // drawn where it gives.
            let settling = self.settling(&tk.id, now);
            let lifted = self.lifted_ticket() == Some(tk.id.as_str());
            if settling == Some(false) || (lifted && tk.status == TicketStatus::Working) {
                continue;
            }
            let lifted = lifted || settling == Some(true);
            // RAIL-111: an arriving ticket isn't drawn until it unfolds.
            let arriving = transit
                .as_ref()
                .filter(|tr| tr.to_rail == rail.id && tr.ticket == tk.id);
            let fold = match arriving.and_then(|tr| tr.leg(now)) {
                Some(Leg::Fold(_) | Leg::Ride(_)) => continue,
                Some(Leg::Unfold(p)) => 1.0 - motion::ease_out(p),
                None => 0.0,
            };
            let look = ChipLook {
                faded: tk.status == TicketStatus::Waiting && !order::needs_met(&tickets, tk),
                ring: self.rails.ring(&tk.id, now),
                fold,
                ..ChipLook::default()
            };
            if look.ring.is_some() {
                window.request_animation_frame();
            }
            let ghost = lifted;
            let el = at(div().id(ElementId::Name(format!("rail-ticket-{}", tk.id).into())))
                // A faded chip hides what runs under it, as a whole one does.
                .when(look.faded || ghost, |d| d.child(ticket::underlay(&t)))
                .child(
                    ticket::chip(tk, look, zoom, &t, window, cx)
                        .when(ghost, |d| d.opacity(crate::board::ticket_drag::GHOST)),
                );
            let (press, menu, hover) = (tk.id.clone(), tk.id.clone(), tk.id.clone());
            // TICKET-021, TICKET-026: a press is a click, or lifts it.
            let el = el
                .cursor(CursorStyle::PointingHand)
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
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.ticket_hover(&hover, *hovered, cx)));
            chips.push(el.into_any_element());
        }

        // RAIL-187: the rail's sentence, in its empty lane once it's set up,
        // or as the header's tooltip once it has tickets or places.
        let bits = sentence::rail_sentence(board, rail, !self.checks_off);
        let nothing_in_it = layout.slots.is_empty() && layout.preparing.is_empty();
        let tip = (!nothing_in_it).then(|| text::plain(&bits));
        let tipped = |el: gpui::Stateful<gpui::Div>| {
            el.when_some(tip.clone(), |d, tip| {
                d.tooltip(native_tooltip_within(tip.into(), sentence::TOOLTIP_W))
                    .tooltip_show_delay(TIP_DELAY)
            })
        };

        // RAIL-022: the header: the name, then the mode and the pace.
        let renaming = self.renaming.as_deref() == Some(rail.id.as_str()) && !self.rails_locked();
        let name: AnyElement = if renaming {
            let field = self.rail_name_field(rail, window, cx);
            div()
                .flex_1()
                .min_w_0()
                .h(fu(24.))
                .my(fu(-2.))
                .mx(fu(-6.))
                .px(fu(6.))
                .rounded(fu(6.))
                .bg(t.bg_window)
                .shadow(vec![theme::tokens::ring(2. * zoom, t.accent)])
                .text_color(t.text_primary)
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    window.prevent_default();
                    if e.keystroke.key == "escape" {
                        this.cancel_rail_rename(window, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(crate::components::text_field::input(&field, px(24. * zoom), false))
                .into_any_element()
        } else {
            let pressed = self.title_pressed.clone();
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                // RAIL-013: a double-click on the name writes it again.
                .on_mouse_down(MouseButton::Left, move |_, _, _| pressed.set(true))
                .child(rail.name.clone())
                .into_any_element()
        };
        let mode: AnyElement = match rail.mode {
            RailMode::Simple => div().text_color(t.text_tertiary).child("simple").into_any_element(),
            // RAIL-120: at 50% while its brain starts. RAIL-127: a click
            // opens its session.
            RailMode::Brain => {
                let starting = rail.brain_id.is_none();
                let id = rid.clone();
                div()
                    .id(ElementId::Name(format!("rail-brain-{rid}").into()))
                    .text_color(brain_words)
                    .when(starting, |d| d.opacity(0.5))
                    .child("✦ brain")
                    .when(interactive && !starting, |d| {
                        d.cursor(CursorStyle::PointingHand)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| this.open_rail_brain(&id, cx)))
                    })
                    .into_any_element()
            }
        };
        let pace_text = crate::board::rails::pace_label(rail);
        let pace = div()
            .id(ElementId::Name(format!("rail-pace-{rid}").into()))
            .flex()
            .items_center()
            .gap(fu(3.))
            .text_color(t.text_secondary)
            .child(pace_text.clone())
            .child(icon(Icon::ChevronDown, 10.0 * zoom, 2.0, t.text_secondary))
            .when(interactive, |d| {
                let id = rid.clone();
                d.cursor(CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                        let at = e.position();
                        this.open_pace_menu(&id, point(at.x, at.y + px(10. * zoom)), cx);
                    }))
            });
        // 28 CHECK-100, CHECK-113: the checks button after the pace button,
        // `✓ <n>` where its line doesn't fit the lane; on a read-only board
        // plain words, the checks its tooltip.
        let checks_button: Option<AnyElement> = match rail.checks.as_ref() {
            Some(checks) if !self.checks_off && rail_checks::shows_checks(rail) => {
                let measure = ticket::measurer(window, 12.0, FontWeight::NORMAL, false);
                let chevron = if interactive { 3.0 + 10.0 } else { 0.0 };
                let mode_w = measure(match rail.mode {
                    RailMode::Simple => "simple",
                    RailMode::Brain => "✦ brain",
                });
                let dots = 2.0 * measure("\u{a0}·\u{a0}");
                let pace_w = measure(&pace_text) + 13.0;
                let full = rail_checks::button_label(checks);
                let fits = mode_w + dots + pace_w + measure(&full) + chevron <= w - 2.0 * INSET - 1.0;
                let words = if fits { full } else { rail_checks::short_label(checks) };
                let hovered = window.use_keyed_state(
                    ElementId::Name(format!("rail-checks-hover-{rid}").into()),
                    cx,
                    |_, _| false,
                );
                let lit = interactive && *hovered.read(cx);
                let color = if lit { t.text_primary } else { t.text_secondary };
                let (buttons, key) = (self.rails.checks.buttons.clone(), rid.clone());
                let el = div()
                    .id(ElementId::Name(format!("rail-checks-{rid}").into()))
                    .relative()
                    .flex()
                    .items_center()
                    .gap(fu(3.))
                    .text_color(color)
                    .child(words)
                    .child(
                        canvas(
                            move |b, _, _| {
                                buttons.borrow_mut().insert(key.clone(), b);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    );
                Some(if interactive {
                    let id = rid.clone();
                    el.child(icon(Icon::ChevronDown, 10.0 * zoom, 2.0, color))
                        .cursor(CursorStyle::PointingHand)
                        .on_hover(move |on, window, cx| {
                            hovered.update(cx, |h, _| *h = *on);
                            window.refresh();
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| this.open_checks_from_button(&id, cx)))
                        .into_any_element()
                } else {
                    el.tooltip(native_tooltip_within(
                        rail_checks::tooltip_lines(checks).into(),
                        sentence::TOOLTIP_W,
                    ))
                    .into_any_element()
                })
            }
            _ => {
                self.rails.checks.buttons.borrow_mut().remove(&rail.id);
                None
            }
        };
        // RAIL-187: the sentence is the tooltip of the name and of its line
        // outside the mode chip, the pace button and the checks button.
        let name_row = div()
            .id(ElementId::Name(format!("rail-name-{rid}").into()))
            .h(fu(20.))
            .flex()
            .items_center()
            .text_size(fu(14.))
            .line_height(fu(20.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_primary)
            .child(name);
        let name_row = if renaming { name_row } else { tipped(name_row) };
        let header = div()
            .absolute()
            .left(fu(INSET as f32))
            .right(fu(INSET as f32))
            .top(fu(12.))
            .flex()
            .flex_col()
            .child(name_row)
            .child(
                div()
                    .h(fu(16.))
                    .flex()
                    .items_center()
                    .text_size(fu(12.))
                    .line_height(fu(16.))
                    .whitespace_nowrap()
                    .child(mode)
                    .child(tipped(
                        div()
                            .id(ElementId::Name(format!("rail-dot-{rid}").into()))
                            .text_color(t.text_tertiary)
                            .child("\u{a0}·\u{a0}"),
                    ))
                    .child(pace)
                    .when_some(checks_button, |d, button| {
                        d.child(tipped(
                            div()
                                .id(ElementId::Name(format!("rail-dot2-{rid}").into()))
                                .text_color(t.text_tertiary)
                                .child("\u{a0}·\u{a0}"),
                        ))
                        .child(button)
                    })
                    .child(tipped(
                        div()
                            .id(ElementId::Name(format!("rail-line-{rid}").into()))
                            .flex_1()
                            .h_full(),
                    )),
            );

        // TICKET-066, TICKET-067: their chips, where they'll land.
        let prep_chips: Vec<AnyElement> = prepping
            .into_iter()
            .zip(&layout.preparing)
            .map(|((key, sentence, failed), at)| {
                let el = self.prep_chip(key, &sentence, failed, zoom, interactive, &t, window, cx);
                div()
                    .absolute()
                    .left(fu(at.x as f32))
                    .top(fu(at.y as f32))
                    .w(fu(CHIP_W as f32))
                    .h(fu(CHIP_H as f32))
                    .child(el)
                    .into_any_element()
            })
            .collect();

        // RAIL-026: what an empty rail says, the one place the app does:
        // while it isn't set up, what a rail is and what it does (RAIL-174);
        // once it is, its sentence (RAIL-187).
        let asks = nothing_in_it && self.lane_asks(board, rail);
        let asking = asks.then(|| self.render_lane(rail, w, h, zoom, interactive, &t, window, cx));
        let empty = (nothing_in_it && !asks)
            .then(|| self.render_sentence(rail, &bits, w, h, zoom, interactive, &t, window, cx));

        // 28 CHECK-107: Claude's look while Claude works on its checks.
        let claude = self.checks_work_words(board, &rail.id).map(|words| {
            let moving = !crate::parity::frozen(cx) && !cx.reduce_motion();
            let id = |part: &str| ElementId::Name(format!("rail-checks-{part}-{rid}").into());
            let ms = |ms: f64| Duration::from_millis(ms as u64);
            let (sweep, tw) = if moving {
                let sweep = crate::components::ambient::cycle(window, cx, id("sweep"), ms(ai::SWEEP_MS));
                let twinkle = crate::components::ambient::cycle(window, cx, id("twinkle"), ms(ai::TWINKLE_MS));
                (Some(f64::from(sweep)), ai::twinkle(f64::from(twinkle)))
            } else {
                (None, 0.0)
            };
            div()
                .flex()
                .items_center()
                .gap(fu(5.))
                .text_color(t.text_secondary)
                .child(ai::sparkle(12.0 * zoom, 2.0, ai::SPARKLE, tw))
                .child(rail_checks::swept(words, sweep, t.text_primary))
                .into_any_element()
        });
        let measure = ticket::measurer(window, FOOTER_SIZE, FontWeight::NORMAL, true);
        // 28 CHECK-143: while Claude's commands wait for the user, the line
        // says so; a press opens the checks menu over it, which asks.
        let ask = (claude.is_none() && !self.checks_off && rail_checks::asks_to_allow(rail)).then(|| {
            let said = rail_checks::WAITING_LINES;
            let words = said
                .iter()
                .find(|s| measure(s) <= w - 2.0 * INSET - 1.0)
                .unwrap_or(&said[said.len() - 1]);
            let el = div()
                .id(ElementId::Name(format!("rail-checks-ask-{rid}").into()))
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(t.status_waiting)
                .child(*words);
            if interactive && !self.checks_locked() {
                let id = rid.clone();
                // The footer line's box, in the rail's units.
                let part = (INSET, h - 12.0 - 14.0, 14.0);
                el.cursor(CursorStyle::PointingHand)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| this.open_checks_from_footer(&id, part, cx)))
                    .into_any_element()
            } else {
                el.into_any_element()
            }
        });
        let footer = footer(
            rail,
            counts,
            moves_on,
            w - 2.0 * INSET,
            &measure,
            crate::parity::now_ms(cx),
            claude,
            ask,
            &t,
        );

        // RAIL-024: the ports, where links meet it and mid-side.
        let ends: Vec<(Point, Rgba)> = self
            .rail_link_ends(&board.links, &rail.id)
            .into_iter()
            .map(|(at, color)| (at, link_rgba(&t, color)))
            .collect();
        let port_els: Vec<AnyElement> = ports(w, h, &ends)
            .into_iter()
            .enumerate()
            .map(|(i, port)| {
                let (x, y) = (port.at.x as f32, port.at.y as f32);
                let el = div()
                    .id(ElementId::Name(format!("rail-port-{rid}-{i}").into()))
                    .absolute()
                    .left(fu(x - PORT / 2.0))
                    .top(fu(y - PORT / 2.0))
                    .size(fu(PORT))
                    .rounded_full()
                    .bg(t.bg_elevated)
                    .border(fu(PORT_EDGE))
                    .border_color(port.edge.unwrap_or(t.border_strong));
                if interactive {
                    let id = rid.clone();
                    // RAIL-190: a link from its right port can grow the next rail.
                    let grows = !port.into && port.at.x >= w - 0.5;
                    el.cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.ink_link_from_port(&id, port.into, grows, e.position, window, cx);
                            }),
                        )
                        .into_any_element()
                } else {
                    el.into_any_element()
                }
            })
            .collect();

        // RAIL-020: selected, an accent ring just outside the lane, as round.
        // (A spread shadow would show through the lane's translucent fill.)
        let ring = selected.then(|| {
            div()
                .absolute()
                .top(fu(-RING))
                .left(fu(-RING))
                .right(fu(-RING))
                .bottom(fu(-RING))
                .rounded(fu(RADIUS + RING))
                .border(fu(RING))
                .border_color(t.accent)
        });

        div()
            .relative()
            .size_full()
            .font_family(fonts::UI)
            .child(lane)
            .children(ring)
            .child(arrows_layer)
            .children(chips)
            .children(prep_chips)
            .child(header)
            .children(empty)
            .children(asking)
            .child(footer)
            .children(port_els)
            .into_any_element()
    }

    /// RAIL-174…RAIL-178: an empty lane that asks what its rail does, at
    /// the board's zoom: what a rail is, the field `What does it do?`, and
    /// Claude's guesses, or Claude's look while they come or a draft runs.
    /// A draft's failure sits under the field. A read-only board says what
    /// a rail is, and no more.
    #[allow(clippy::too_many_arguments)]
    fn render_lane(
        &mut self,
        rail: &BoardRail,
        w: f64,
        h: f64,
        zoom: f32,
        interactive: bool,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rid = rail.id.clone();
        let room_w = (w - 2.0 * INSET).max(0.0);
        let measure = ticket::measurer(window, 12.0, FontWeight::NORMAL, false);
        let explain = ticket::title_lines(lane::EXPLANATION, room_w, 8, &measure);
        let explain_h = explain.len() as f64 * lane::LINE_H;
        let lines = |text: Vec<String>, color: Rgba| {
            div()
                .flex()
                .flex_col()
                .text_size(fu(12.))
                .line_height(fu(lane::LINE_H as f32))
                .text_color(color)
                .children(text.into_iter().map(|l| div().whitespace_nowrap().child(l)))
        };
        let column = div()
            .absolute()
            .left(fu(INSET as f32))
            .right(fu(INSET as f32))
            .top(fu(lane::TOP as f32))
            .flex()
            .flex_col();
        if !interactive {
            return column.child(lines(explain, t.text_secondary)).into_any_element();
        }
        self.ask_guesses(&rid, cx);
        let input = self.lane_field(&rid, window, cx);
        let drafting = self.rails.lanes.drafts.get(&rid).map(|d| d.sentence.clone());
        let error = self.rails.lanes.fields.get(&rid).and_then(|f| f.error.clone());
        let error = error.map_or_else(Vec::new, |e| ticket::title_lines(&e, room_w, 6, &measure));
        let field_h = if error.is_empty() {
            lane::FIELD_H
        } else {
            lane::FIELD_H + lane::ERROR_GAP + error.len() as f64 * lane::LINE_H
        };
        // RAIL-176, RAIL-177: what's in the guesses' place: each guess as a
        // pill as wide as its label (cut with `…`), with its sentence.
        enum Place {
            Look(&'static str),
            Guesses(Vec<(String, String, f64)>, Instant),
            Empty,
        }
        let medium = ticket::measurer(window, 12.0, FontWeight::MEDIUM, false);
        let pill = |guess: &nodus_core::RailGuess| {
            let label = ticket::ellipsized(&guess.label, (room_w - 21.0).max(0.0), &medium);
            let w = (medium(&label) + 21.0).min(room_w);
            (label, guess.sentence.clone(), w)
        };
        let place = match (&drafting, self.rails.lanes.guesses.get(&rid)) {
            (Some(_), _) => Place::Look(lane::SETTING_UP),
            (None, Some(Guesses::Here { guesses, at })) => Place::Guesses(guesses.iter().map(pill).collect(), *at),
            (None, Some(Guesses::Coming) | None) => Place::Look(lane::THINKING),
            (None, Some(Guesses::None { .. })) => Place::Empty,
        };
        let rows = match &place {
            Place::Look(_) => 1,
            Place::Guesses(g, _) => g.len().min(3),
            Place::Empty => 0,
        };
        let room = h - FOOTER_H - FOOTER_GAP - lane::TOP;
        let (explained, rows) = lane::lane_fits(room, explain_h, field_h, rows);

        // RAIL-175: the field, with the keyboard's accent edge; while a draft
        // runs, the line it was given, which can't be written in.
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let field = div()
            .id(ElementId::Name(format!("rail-lane-field-{rid}").into()))
            .flex_none()
            .h(fu(lane::FIELD_H as f32))
            .px(fu(10.))
            .flex()
            .items_center()
            .rounded(fu(8.))
            .bg(t.bg_elevated)
            .border(fu(1.))
            .border_color(if focused { t.accent } else { t.border })
            .text_size(fu(13.))
            .line_height(fu(18.))
            .text_color(t.text_primary)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let field = match drafting {
            Some(sentence) => field.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(t.text_secondary)
                    .child(sentence),
            ),
            None => {
                let (press, esc) = (input.clone(), rid.clone());
                let (undo, redo) = (input.clone(), input.clone());
                field
                    .cursor(CursorStyle::IBeam)
                    // A press gives it the keyboard.
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        if !press.read(cx).focus_handle(cx).is_focused(window) {
                            press.update(cx, |s, cx| s.focus(window, cx));
                        }
                    })
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.lane_escape(&esc, window, cx);
                        }
                    }))
                    // The field's own ⌘Z and ⇧⌘Z run first: empty, they're
                    // the board's.
                    .capture_action(cx.listener(move |this, _: &Undo, _, cx| {
                        if js::trim(&undo.read(cx).value()).is_empty() && this.undo(Via::Shortcut, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(move |this, _: &Redo, _, cx| {
                        if js::trim(&redo.read(cx).value()).is_empty() && this.redo(Via::Shortcut, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(crate::components::text_field::paste_within(&input, lane::FIELD_MAX))
                    .child(div().flex_1().min_w_0().child(crate::components::text_field::input(
                        &input,
                        px(18. * zoom),
                        false,
                    )))
            }
        };

        // Where the field and the guesses are, for the driver.
        if let Some(node) = self.node(&rid) {
            let (ox, oy) = (f32::from(self.bounds.origin.x), f32::from(self.bounds.origin.y));
            let vp = self.viewport;
            let at = |x: f64, y: f64, w: f64, h: f64| {
                (
                    ox + (vp.x + (node.position.x + x) * vp.zoom) as f32,
                    oy + (vp.y + (node.position.y + y) * vp.zoom) as f32,
                    (w * vp.zoom) as f32,
                    (h * vp.zoom) as f32,
                )
            };
            let mut y = lane::TOP + if explained { explain_h + lane::EXPLAIN_GAP } else { 0.0 };
            let mut boxes = vec![(rid.clone(), "field", at(INSET, y, room_w, lane::FIELD_H))];
            y += field_h + lane::GUESSES_GAP;
            if let Place::Guesses(guesses, _) = &place {
                for (_, _, pill_w) in guesses.iter().take(rows) {
                    boxes.push((rid.clone(), "guess", at(INSET, y, *pill_w, lane::GUESS_H)));
                    y += lane::GUESS_H + lane::GUESS_GAP;
                }
            }
            self.rails.lane_boxes.extend(boxes);
        }

        // RAIL-176: the guesses, each as wide as its words, easing in one
        // after another; RAIL-176, RAIL-177: Claude's look while they come
        // or a draft runs.
        let moving = !crate::parity::frozen(cx) && !cx.reduce_motion();
        let place_el: Option<AnyElement> = match place {
            _ if rows == 0 => None,
            Place::Look(words) => {
                let id = |part: &str| ElementId::Name(format!("rail-lane-{part}-{rid}").into());
                let ms = |ms: f64| Duration::from_millis(ms as u64);
                let (sweep, tw) = if moving {
                    let sweep = crate::components::ambient::cycle(window, cx, id("sweep"), ms(ai::SWEEP_MS));
                    let twinkle = crate::components::ambient::cycle(window, cx, id("twinkle"), ms(ai::TWINKLE_MS));
                    (Some(f64::from(sweep)), ai::twinkle(f64::from(twinkle)))
                } else {
                    (None, 0.0)
                };
                let text = match sweep {
                    Some(phase) => StyledText::new(words)
                        .with_highlights(ai::sweep_highlights(words, phase, t.text_primary))
                        .into_any_element(),
                    None => words.into_any_element(),
                };
                Some(
                    div()
                        .h(fu(lane::GUESS_H as f32))
                        .flex()
                        .items_center()
                        .gap(fu(6.))
                        .text_size(fu(12.))
                        .line_height(fu(16.))
                        .text_color(t.text_secondary)
                        .whitespace_nowrap()
                        .child(ai::sparkle(12.0 * zoom, 2.0, ai::SPARKLE, tw))
                        .child(text)
                        .into_any_element(),
                )
            }
            Place::Guesses(guesses, since) => {
                let since = if moving {
                    since.elapsed().as_secs_f64() * 1000.0
                } else {
                    f64::from(u32::MAX)
                };
                let accent = t.accent;
                let pills: Vec<AnyElement> = guesses
                    .iter()
                    .take(rows)
                    .enumerate()
                    .map(|(i, (label, sentence, pill_w))| {
                        let elapsed = since - i as f64 * lane::GUESS_STAGGER_MS;
                        let shell = motion::ease_out((elapsed / 200.0).clamp(0.0, 1.0) as f32);
                        let (id, picked) = (rid.clone(), sentence.clone());
                        div()
                            .id(ElementId::Name(format!("rail-lane-guess-{rid}-{i}").into()))
                            .flex_none()
                            .h(fu(lane::GUESS_H as f32))
                            .w(fu(*pill_w as f32))
                            .px(fu(10.))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .rounded_full()
                            .bg(t.bg_elevated)
                            .border(fu(1.))
                            .border_color(t.border)
                            .opacity(shell)
                            .text_size(fu(12.))
                            .line_height(fu(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_primary)
                            .whitespace_nowrap()
                            .cursor(CursorStyle::PointingHand)
                            .hover(move |d| d.border_color(accent))
                            .tooltip(native_tooltip(sentence.clone().into()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_guess(&id, &picked, window, cx);
                            }))
                            .child(div().flex().children(ai::letters_at(elapsed, label, zoom, window, cx)))
                            .into_any_element()
                    })
                    .collect();
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(fu(lane::GUESS_GAP as f32))
                        .children(pills)
                        .into_any_element(),
                )
            }
            Place::Empty => None,
        };

        column
            .when(explained, |d| {
                d.child(lines(explain, t.text_secondary))
                    .child(div().flex_none().h(fu(lane::EXPLAIN_GAP as f32)))
            })
            .child(field)
            .when(!error.is_empty(), |d| {
                d.child(div().flex_none().h(fu(lane::ERROR_GAP as f32)))
                    .child(lines(error, t.status_waiting))
            })
            .when_some(place_el, |d, el| {
                d.child(div().flex_none().h(fu(lane::GUESSES_GAP as f32))).child(el)
            })
            .into_any_element()
    }

    /// RAIL-187…RAIL-189: a set-up rail's sentence in its empty lane, at
    /// the board's zoom, where the explanation would start: 13/18, wrapping
    /// between words, its plain words in `text_secondary` and its parts in
    /// `text_primary` over a dotted underline, each a menu; hovered, the
    /// part and its underline take the accent. The order is at 50% while
    /// the brain starts. Lines that don't fit above the footer are cut, the
    /// last with `…`. Once a draft set the rail up, its words ease in out of
    /// a blur (RAIL-177). A read-only board's has no underlines or menus
    /// (RAIL-194).
    #[allow(clippy::too_many_arguments)]
    fn render_sentence(
        &mut self,
        rail: &BoardRail,
        bits: &[Bit],
        w: f64,
        h: f64,
        zoom: f32,
        interactive: bool,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rid = rail.id.clone();
        let room_w = (w - 2.0 * INSET).max(0.0);
        let room = h - FOOTER_H - FOOTER_GAP - lane::TOP;
        let max = (room / sentence::LINE_H).floor().max(0.0) as usize;
        let measure = ticket::measurer(window, sentence::SIZE, FontWeight::NORMAL, false);
        let lines = sentence::lines(bits, room_w, max, &measure);
        let baseline = sentence_baseline(window);
        let hovered = self.rails.sentence.hover.as_ref().filter(|h| h.0 == rid).map(|h| h.1);
        let starting = rail.mode == RailMode::Brain && rail.brain_id.is_none();
        let runs: usize = lines.iter().map(Vec::len).sum();
        let easing = if !crate::parity::frozen(cx) && !cx.reduce_motion() {
            self.rails.sentence.easing(&rid, runs, Instant::now())
        } else {
            self.rails.sentence.easing.remove(&rid);
            None
        };
        // Where each part is, in window points, for the driver.
        let (ox, oy) = (f32::from(self.bounds.origin.x), f32::from(self.bounds.origin.y));
        let vp = self.viewport;
        let origin = self.node(&rid).map(|n| (n.position.x, n.position.y));

        let mut els: Vec<AnyElement> = Vec::new();
        let mut boxes: Vec<sentence::PartBox> = Vec::new();
        let mut k = 0;
        for (li, line) in lines.iter().enumerate() {
            let top = li as f64 * sentence::LINE_H;
            for run in line {
                let part = bits[run.bit].part.clone();
                let lit = part.is_some() && hovered == Some(run.bit);
                let color = match (&part, lit) {
                    (None, _) => t.text_secondary,
                    (Some(_), true) => t.accent,
                    (Some(_), false) => t.text_primary,
                };
                let words: AnyElement = match easing {
                    Some(ms) => div()
                        .flex()
                        .children(ai::letters_at(
                            ms - k as f64 * sentence::EASE_STAGGER_MS,
                            &run.text,
                            zoom,
                            window,
                            cx,
                        ))
                        .into_any_element(),
                    None => run.text.clone().into_any_element(),
                };
                k += 1;
                let el = div()
                    .id(ElementId::Name(format!("rail-sentence-{rid}-{li}-{}", run.bit).into()))
                    .absolute()
                    .left(fu(run.x as f32))
                    .top(fu(top as f32))
                    .whitespace_nowrap()
                    .text_color(color)
                    .when(starting && part == Some(Part::Order), |d| d.opacity(0.5))
                    .child(words);
                let Some(part) = part.filter(|_| interactive) else {
                    els.push(el.into_any_element());
                    continue;
                };
                // RAIL-189: a 1-unit dotted underline, 2 under its baseline.
                let dots = if lit { t.accent } else { t.text_tertiary };
                let underline = canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let dot = zoom.max(0.5);
                        let y = bounds.origin.y + px((baseline + sentence::UNDERLINE_GAP) * zoom);
                        let mut x = f32::from(bounds.origin.x);
                        let end = x + f32::from(bounds.size.width);
                        while x + dot <= end + 0.01 {
                            window.paint_quad(fill(
                                gpui::Bounds::new(point(px(x), y), gpui::size(px(dot), px(dot))),
                                dots,
                            ));
                            x += dot * 2.0;
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full();
                let at = (INSET + run.x, lane::TOP + top, run.w, sentence::LINE_H);
                if let Some((nx, ny)) = origin {
                    boxes.push(sentence::PartBox {
                        rail: rid.clone(),
                        bit: run.bit,
                        text: run.text.clone(),
                        part: part.clone(),
                        at: (
                            ox + (vp.x + (nx + at.0) * vp.zoom) as f32,
                            oy + (vp.y + (ny + at.1) * vp.zoom) as f32,
                            (at.2 * vp.zoom) as f32,
                            (at.3 * vp.zoom) as f32,
                        ),
                    });
                }
                let (hover, press, bit) = (rid.clone(), rid.clone(), run.bit);
                els.push(
                    el.cursor(CursorStyle::PointingHand)
                        .child(underline)
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                            this.sentence_hovered(&hover, bit, li, *on, cx);
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_sentence_menu(&press, &part, at, window, cx);
                        }))
                        .into_any_element(),
                );
            }
        }
        if easing.is_some() {
            window.request_animation_frame();
        }
        self.rails.sentence.boxes.extend(boxes);
        div()
            .absolute()
            .left(fu(INSET as f32))
            .right(fu(INSET as f32))
            .top(fu(lane::TOP as f32))
            .h(fu((lines.len() as f64 * sentence::LINE_H) as f32))
            .text_size(fu(sentence::SIZE))
            .line_height(fu(sentence::LINE_H as f32))
            .children(els)
            .into_any_element()
    }

    /// TICKET-066: a ticket Claude is preparing: a dashed chip with the
    /// sparkle and `Preparing…` in Claude's light (15 MOTION-001), then the
    /// start of the sentence. TICKET-067: one it couldn't prepare stays
    /// dashed, with a red dot and `Couldn’t prepare`, and a click opens the
    /// ticket card to finish it.
    #[allow(clippy::too_many_arguments)]
    fn prep_chip(
        &mut self,
        key: u64,
        sentence: &str,
        failed: bool,
        zoom: f32,
        interactive: bool,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let moving = !crate::parity::frozen(cx) && !cx.reduce_motion();
        let id = |part: &str| ElementId::Name(format!("rail-prep-{part}-{key}").into());
        let ms = |ms: f64| Duration::from_millis(ms as u64);
        let edge = t.border_strong;
        let dashes = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                ticket::dashed_rect(
                    bounds.origin,
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                    PREP_RADIUS * zoom,
                    zoom,
                    (4.0 * zoom, 3.0 * zoom),
                    edge,
                    window,
                );
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let first: AnyElement = if failed {
            div()
                .flex()
                .items_center()
                .gap(fu(6.))
                .child(div().flex_none().size(fu(7.)).rounded_full().bg(t.status_waiting))
                .child(div().text_color(t.text_primary).child("Couldn’t prepare"))
                .into_any_element()
        } else {
            let (sweep, tw) = if moving {
                let sweep = crate::components::ambient::cycle(window, cx, id("sweep"), ms(ai::SWEEP_MS));
                let twinkle = crate::components::ambient::cycle(window, cx, id("twinkle"), ms(ai::TWINKLE_MS));
                (Some(f64::from(sweep)), ai::twinkle(f64::from(twinkle)))
            } else {
                (None, 0.0)
            };
            const WORDS: &str = "Preparing…";
            let words = match sweep {
                Some(phase) => StyledText::new(WORDS)
                    .with_highlights(ai::sweep_highlights(WORDS, phase, t.text_primary))
                    .into_any_element(),
                None => WORDS.into_any_element(),
            };
            div()
                .flex()
                .items_center()
                .gap(fu(6.))
                .text_color(t.text_secondary)
                .child(ai::sparkle(12.0 * zoom, 2.0, ai::SPARKLE, tw))
                .child(words)
                .into_any_element()
        };
        let second = if failed {
            "Click to finish it".to_owned()
        } else {
            nodus_board::rails::first_line(sentence)
        };
        // It rises in as the mock's chips do; a failed one is already there.
        let rise = if failed {
            1.0
        } else {
            crate::components::tween::enter(window, cx, id("in"), ms(PREP_IN_MS as f64), motion::ease_out)
        };
        let chip = div()
            .id(id("chip"))
            .relative()
            .size_full()
            .px(fu(8.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(fu(2.))
            .rounded(fu(PREP_RADIUS))
            .opacity(rise)
            .translate(px(0.), px(6.0 * zoom * (1.0 - rise)))
            .tooltip(native_tooltip(sentence.to_owned().into()))
            .child(dashes)
            .child(
                div()
                    .h(fu(16.))
                    .text_size(fu(12.))
                    .line_height(fu(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .child(first),
            )
            .child(
                div()
                    .text_size(fu(11.))
                    .line_height(fu(14.))
                    .text_color(t.text_tertiary)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(second),
            );
        if failed && interactive {
            let hover = t.bg_hover;
            chip.cursor(CursorStyle::PointingHand)
                .hover(move |d| d.bg(hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| this.open_failed_chip(key, cx)))
                .into_any_element()
        } else {
            chip.into_any_element()
        }
    }

    /// TICKET-020: the card of the ticket the pointer rests on, beside its
    /// chip, in screen pixels over the board.
    pub(crate) fn render_ticket_card(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let hover = self.rails.hover.clone().filter(|h| h.shown)?;
        let board = self.board.as_ref()?;
        let tk = board.tickets.iter().find(|t| t.id == hover.ticket)?.clone();
        let chip = self.ticket_box(&tk.id)?;
        let t = theme::tokens(cx);
        let board = self.board.as_ref()?;
        let tickets = Tickets::new(&board.tickets);
        let rail = board.rails.iter().find(|r| r.id == tk.rail);
        let rail_name = |id: &str| board.rails.iter().find(|r| r.id == id).map(|r| r.name.clone());
        let brain_on_board = rail.is_some_and(|r| {
            self.source
                .as_ref()
                .is_some_and(|s| state::brain_on_board(r, s.cards.iter().map(|c| &c.node)))
        });
        let now_ms = crate::parity::now_ms(cx);
        let view_name = |id: &str| board.views.iter().find(|v| v.id == id).map(|v| v.title.clone());
        // RAIL-163, RAIL-166: a working ticket's server session, setting up
        // or waiting for a Claude account.
        let session = tk
            .latest_session()
            .filter(|_| tk.status == TicketStatus::Working)
            .and_then(|s| self.source.as_ref()?.cards.iter().find(|c| c.node.session_id == s))
            .and_then(|c| ticket::session_line(&c.node));
        let (state, tone) = match (tk.held_by(), session) {
            // TICKET-056: a held ticket says where it is.
            (Some(v), _) => (ticket::in_view_line(&view_name(v).unwrap_or_default()), Tone::Plain),
            (None, Some(line)) => (line, Tone::Plain),
            (None, None) => ticket::state_line(&tk, rail, &tickets, brain_on_board, now_ms),
        };
        // SRV-228: this person's login on a server's board.
        let me = {
            let s = self.state.read(cx);
            s.projects
                .iter()
                .find(|p| p.id == self.project_id)
                .and_then(|p| s.server_of(p))
                .and_then(|server| server.login.clone())
        };
        let source = ticket::source_line(&tk, &tickets, &rail_name, &view_name, me.as_deref(), now_ms);
        let been = ticket::been_through(&tk, &rail_name);
        let (_, brain_words) = brain_tone(&t);

        // Beside the chip, on the right where there's room.
        let vp = self.viewport;
        let (cw, ch) = self.canvas_size();
        let left = vp.x + chip.x * vp.zoom;
        let right = vp.x + (chip.x + chip.w) * vp.zoom;
        let top = vp.y + chip.y * vp.zoom;
        // A chip that moved away from under the pointer (to another rail, or
        // as the diagram reflowed) sends no leave: the card goes with it.
        let bottom = vp.y + (chip.y + chip.h) * vp.zoom;
        let over_chip = self.pointer.is_some_and(|p| {
            let (px_, py_) = self.local(p);
            px_ >= left - 1.0 && px_ <= right + 1.0 && py_ >= top - 1.0 && py_ <= bottom + 1.0
        });
        if !hover.over_card && !over_chip {
            return None;
        }
        let x = if right + 8.0 + f64::from(CARD_W) <= cw - 8.0 {
            right + 8.0
        } else {
            (left - 8.0 - f64::from(CARD_W)).max(8.0)
        };
        let y = top.min(ch - f64::from(CARD_MAX_H) - 8.0).max(8.0);

        let section = |title: &'static str| {
            div()
                .mt(px(10.))
                .text_size(px(11.))
                .line_height(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_tertiary)
                .child(title)
        };
        let small_chip = |text: String, color: Rgba| {
            div()
                .h(px(20.))
                .px(px(7.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .bg(t.bg_sunken)
                .border(px(1.))
                .border_color(t.border)
                .text_size(px(11.))
                .line_height(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(fonts::tabular())
                .text_color(color)
                .child(text)
        };

        let mark = ticket::status_mark(&format!("card-{}", tk.id), tk.status, 1.0, &t, window, cx);
        let checks: Vec<AnyElement> = tk
            .done_when
            .iter()
            .map(|check| {
                let passed = tk
                    .report
                    .as_ref()
                    .and_then(|r| r.checks.iter().find(|c| &c.check == check))
                    .map(|c| c.passed);
                let (sign, color) = match passed {
                    Some(true) => ("✓", t.status_done),
                    Some(false) => ("✗", t.status_waiting),
                    None => ("○", t.text_tertiary),
                };
                div()
                    .flex()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .child(div().flex_none().w(px(10.)).text_color(color).child(sign))
                    .child(div().text_color(t.text_secondary).child(check.clone()))
                    .into_any_element()
            })
            .collect();
        // 28 CHECK-110: its run of its rail's checks.
        let check_rows = check_rows(&tk, now_ms, &t, window, cx);
        let mut brain_reasons: Vec<String> = Vec::new();
        let needs: Vec<AnyElement> = tk
            .needs
            .iter()
            .filter_map(|n| tickets.get(n))
            .enumerate()
            .map(|(i, need)| {
                let reason = tk.brain_needs.get(&need.id);
                if let Some(r) = reason {
                    brain_reasons.push(format!("“{r}”"));
                }
                div()
                    .id(ElementId::Name(format!("card-need-{i}").into()))
                    .tooltip(native_tooltip(need.title.clone().into()))
                    .child(small_chip(
                        need.label(),
                        if reason.is_some() {
                            brain_words
                        } else {
                            t.text_secondary
                        },
                    ))
                    .into_any_element()
            })
            .collect();
        // TICKET-057: its url first, reading its key or the url's host.
        let url_chip = tk.url.clone().map(|url| {
            div()
                .id("card-url")
                .cursor(CursorStyle::PointingHand)
                .tooltip(native_tooltip(url.clone().into()))
                .child(small_chip(ticket::url_label(&tk), t.accent))
                .on_click(move |_, _, cx| crate::servers::open_url(&url, cx))
                .into_any_element()
        });
        let links: Vec<AnyElement> = url_chip
            .into_iter()
            .chain(
                tk.links
                    .iter()
                    .map(|l| small_chip(l.clone(), t.text_secondary).into_any_element()),
            )
            .collect();
        let prs: Vec<AnyElement> = tk
            .results
            .prs
            .iter()
            .enumerate()
            .map(|(i, url)| {
                let url = url.clone();
                div()
                    .id(ElementId::Name(format!("card-pr-{i}").into()))
                    .cursor(CursorStyle::PointingHand)
                    .child(small_chip(ticket::pr_label(&url), t.accent))
                    .on_click(move |_, _, cx| crate::servers::open_url(&url, cx))
                    .into_any_element()
            })
            .collect();
        let summary = tk.results.summary.clone().filter(|s| !s.trim().is_empty());

        let card = div()
            .id("rail-ticket-card")
            .absolute()
            .left(px(x as f32))
            .top(px(y as f32))
            .w(px(CARD_W))
            .max_h(px(CARD_MAX_H))
            .overflow_y_scroll()
            .p(px(14.))
            .rounded(px(12.))
            .bg(t.bg_elevated)
            .border(px(0.5))
            .border_color(t.border)
            .shadow(t.lg())
            .font_family(fonts::UI)
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.ticket_card_hover(*hovered, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(fonts::tabular())
                            .text_color(t.text_secondary)
                            .child(tk.label()),
                    )
                    // TICKET-057: its key after its number (`T-52  ENG-123`).
                    .when_some(tk.key.clone().filter(|_| tk.number > 0), |d, key| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text_tertiary)
                                .child(key),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(14.))
                            .line_height(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(tk.title.clone()),
                    ),
            )
            .child(
                div()
                    .mt(px(2.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(t.text_tertiary)
                    .child(source),
            )
            .child(
                div()
                    .mt(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(match tone {
                        Tone::NeedsYou => t.status_waiting,
                        Tone::Plain => t.text_secondary,
                    })
                    .child(
                        div()
                            .flex_none()
                            .size(px(10.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(mark),
                    )
                    .child(div().min_w_0().child(state)),
            )
            .when(!tk.brief.trim().is_empty(), |d| {
                d.child(
                    div()
                        .mt(px(10.))
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(t.text_primary)
                        .line_clamp(6)
                        .text_ellipsis()
                        .child(tk.brief.clone()),
                )
            })
            .when(!checks.is_empty(), |d| {
                d.child(section("Done when"))
                    .child(div().mt(px(4.)).flex().flex_col().gap(px(3.)).children(checks))
            })
            .when(!check_rows.is_empty(), |d| {
                d.child(section("Checks"))
                    .child(div().mt(px(4.)).flex().flex_col().gap(px(3.)).children(check_rows))
            })
            .when(!needs.is_empty(), |d| {
                d.child(section("Needs"))
                    .child(div().mt(px(4.)).flex().flex_wrap().gap(px(4.)).children(needs))
                    .children(brain_reasons.into_iter().map(|r| {
                        div()
                            .mt(px(3.))
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(t.text_tertiary)
                            .child(r)
                    }))
            })
            .when(!links.is_empty(), |d| {
                d.child(section("Links"))
                    .child(div().mt(px(4.)).flex().flex_wrap().gap(px(4.)).children(links))
            })
            .when(summary.is_some() || !prs.is_empty(), |d| {
                d.child(section("Result"))
                    .children(summary.map(|s| {
                        div()
                            .mt(px(4.))
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(t.text_secondary)
                            .line_clamp(3)
                            .text_ellipsis()
                            .child(s)
                    }))
                    .when(!prs.is_empty(), |d| {
                        d.child(div().mt(px(4.)).flex().flex_wrap().gap(px(4.)).children(prs))
                    })
            })
            .when_some(been, |d, been| {
                d.child(section("Been through")).child(
                    div()
                        .mt(px(4.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(t.text_secondary)
                        .child(been),
                )
            });
        Some(card.into_any_element())
    }
}

/// RAIL-025: the progress bar and the line under it, said the longest way
/// that fits the lane (`room` wide), so `need you` is the last to go. 28
/// CHECK-107: `claude`, Claude's look while Claude works on the rail's
/// checks, takes the line's place, the counts its tooltip; so does `ask`
/// while Claude's commands wait for the user (CHECK-143).
#[allow(clippy::too_many_arguments)]
fn footer(
    rail: &BoardRail,
    counts: FooterCounts,
    moves_on: bool,
    room: f64,
    measure: &dyn Fn(&str) -> f64,
    now_ms: f64,
    claude: Option<AnyElement>,
    ask: Option<AnyElement>,
    t: &Tokens,
) -> AnyElement {
    let id = &rail.id;
    let share = counts.share() as f32;
    let bar = div()
        .absolute()
        .left(fu(INSET as f32))
        .right(fu(INSET as f32))
        .bottom(fu(32.))
        .h(fu(4.))
        .rounded_full()
        .bg(t.separator)
        .child(div().h_full().w(gpui::relative(share)).rounded_full().bg(t.accent));
    let line = div()
        .id(ElementId::Name(format!("rail-footer-{id}").into()))
        .absolute()
        .left(fu(INSET as f32))
        .right(fu(INSET as f32))
        .bottom(fu(12.))
        .h(fu(14.))
        .flex()
        .text_size(fu(FOOTER_SIZE))
        .line_height(fu(14.))
        .font_features(fonts::tabular())
        .text_color(t.text_tertiary)
        .whitespace_nowrap()
        .overflow_hidden();
    // A hair to spare, for the text drawn from stepped glyph sizes.
    let fits = |text: &str| measure(text) <= room - 1.0;
    let cut = |text: String| {
        div()
            .flex_shrink(1.)
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .child(text)
    };
    let line = match &rail.paused {
        _ if claude.is_some() => line
            .children(claude)
            .tooltip(native_tooltip(outputs::footer_text(&counts, moves_on).into())),
        _ if ask.is_some() => line
            .children(ask)
            .tooltip(native_tooltip(outputs::footer_text(&counts, moves_on).into())),
        // RAIL-091: the counts are its tooltip.
        Some(pause) => {
            let counts_text = outputs::footer_text(&counts, moves_on);
            let said = outputs::paused_lines(pause, now_ms);
            let pick = said.iter().position(|s| fits(s)).unwrap_or(said.len() - 1);
            let text = said.into_iter().nth(pick).unwrap_or_default();
            line.child(cut(text)).tooltip(native_tooltip(counts_text.into()))
        }
        // SRV-227: its ready tickets wait only for a host of another
        // protocol to go; the tooltip says what to do, then the counts.
        None if !rail.waits_for_host().is_empty() => {
            let said = outputs::WAITING_FOR_HOST_LINES;
            let text = said.iter().find(|s| fits(s)).unwrap_or(&said[said.len() - 1]);
            let tip = outputs::waiting_for_host_tip(&outputs::footer_text(&counts, moves_on));
            line.text_color(t.status_waiting)
                .child(cut((*text).to_owned()))
                .tooltip(native_tooltip_within(tip.into(), HOST_TIP_W))
        }
        None => {
            let said = outputs::footer_lines(&counts, moves_on);
            let pick = said
                .iter()
                .position(|(base, need)| fits(&format!("{base}{need}")))
                .unwrap_or(said.len() - 1);
            let (base, need) = said.into_iter().nth(pick).unwrap_or_default();
            // Cut where even the shortest doesn't fit, keeping the part in
            // the waiting colour.
            line.when(!base.is_empty(), |d| d.child(cut(base)))
                .when(!need.is_empty(), |d| {
                    d.child(div().flex_none().text_color(t.status_waiting).child(need))
                })
        }
    };
    div().absolute().inset_0().child(bar).child(line).into_any_element()
}

/// 28 CHECK-110: how many of a pull request's jobs the card lists, and how
/// many of a failed command's last lines it shows.
const CARD_JOBS: usize = 6;
const CARD_TAIL: usize = 8;

/// CHECK-110: a row's mark: `○` pending, the ring (CHECK-108) while it
/// runs, `✓` passed, `✗` failed, `⊘` when it couldn't run, `–` skipped.
fn step_mark(key: String, state: CheckState, t: &Tokens, window: &mut Window, cx: &mut gpui::App) -> AnyElement {
    let glyph = |sign: &'static str, color: Rgba| div().text_color(color).child(sign).into_any_element();
    match state {
        CheckState::Pending => glyph("○", t.text_tertiary),
        CheckState::Running => {
            ticket::checking_ring(ElementId::Name(key.into()), t.status_working, 1.0, window, cx).into_any_element()
        }
        CheckState::Passed => glyph("✓", t.status_done),
        CheckState::Failed => glyph("✗", t.status_waiting),
        CheckState::CouldntRun => glyph("⊘", t.status_waiting),
        CheckState::Skipped => glyph("–", t.text_tertiary),
    }
}

/// CHECK-110: a row: its mark, its label, and at its right its time or
/// where it was reused from (11/14, tabular figures, `text_tertiary`).
fn check_row(mark: AnyElement, label: AnyElement, right: Option<String>, t: &Tokens) -> gpui::Div {
    div()
        .flex()
        .items_start()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(16.))
        .child(
            div()
                .flex_none()
                .w(px(10.))
                .h(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(div().flex_1().min_w_0().child(label))
        .children(right.map(|r| {
            div()
                .flex_none()
                .text_size(px(11.))
                .line_height(px(16.))
                .font_features(fonts::tabular())
                .text_color(t.text_tertiary)
                .child(r)
        }))
}

/// CHECK-110: a command's or a job's last 8 lines under its row (10/13
/// mono on `bg_sunken`, each cut with `…`), the 40 kept as its tooltip.
fn tail_block(id: String, tail: &str, t: &Tokens) -> AnyElement {
    let lines: Vec<&str> = tail.lines().collect();
    let shown = &lines[lines.len().saturating_sub(CARD_TAIL)..];
    div()
        .id(ElementId::Name(id.into()))
        .ml(px(16.))
        .mt(px(2.))
        .p(px(6.))
        .rounded(px(6.))
        .bg(t.bg_sunken)
        .font_family(fonts::mono())
        .text_size(px(10.))
        .line_height(px(13.))
        .text_color(t.text_secondary)
        .tooltip(native_tooltip_within(tail.to_owned().into(), CARD_W))
        .children(shown.iter().map(|l| {
            div()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(if l.is_empty() {
                    "\u{a0}".to_owned()
                } else {
                    (*l).to_owned()
                })
        }))
        .into_any_element()
}

/// CHECK-110: words under a row (an agent check's reason, CI's note).
fn under_row(words: String, color: Rgba) -> AnyElement {
    div()
        .ml(px(16.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(color)
        .child(words)
        .into_any_element()
}

/// 28 CHECK-110: the ticket card's `Checks` rows, while the ticket has a
/// run of its rail's checks: `Before`, a row a step, then `CI on #93` with
/// its jobs; under a command that didn't pass its last lines, under an
/// agent check that's done its reason; steps skipped together one line.
fn check_rows(tk: &BoardTicket, now: f64, t: &Tokens, window: &mut Window, cx: &mut gpui::App) -> Vec<AnyElement> {
    let Some(run) = tk.check_run.as_ref().filter(|r| r.rail == tk.rail) else {
        return Vec::new();
    };
    let mut out: Vec<AnyElement> = Vec::new();
    let mut skipped_said: Vec<String> = Vec::new();
    let right = |step: &CheckStep| match (&step.from, step.ms, step.state) {
        (Some(from), _, _) => Some(format!("on “{from}”")),
        (None, Some(ms), _) => Some(text::took(ms)),
        (None, None, CheckState::Running) => Some(text::took(0.0)),
        _ => None,
    };
    for (i, step) in run.before.iter().chain(&run.steps).enumerate() {
        // Skipped together: one line a reason.
        if step.state == CheckState::Skipped
            && let Some(reason) = step.reason.as_deref()
        {
            if !skipped_said.iter().any(|r| r == reason) {
                skipped_said.push(reason.to_owned());
                let words = div()
                    .text_color(t.text_tertiary)
                    .child(format!("Skipped: {reason}"))
                    .into_any_element();
                let mark = step_mark(String::new(), CheckState::Skipped, t, window, cx);
                out.push(check_row(mark, words, None, t).into_any_element());
            }
            continue;
        }
        let key = format!("card-check-{}-{i}", tk.id);
        let label: AnyElement = match step.kind {
            CheckStepKind::Before => div()
                .id(ElementId::Name(format!("{key}-label").into()))
                .text_color(t.text_secondary)
                .tooltip(native_tooltip_within(step.text.clone().into(), CARD_W))
                .child("Before")
                .into_any_element(),
            CheckStepKind::Command => div()
                .id(ElementId::Name(format!("{key}-label").into()))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(fonts::mono())
                .text_color(t.text_secondary)
                .tooltip(native_tooltip_within(step.text.clone().into(), CARD_W))
                .child(step.text.clone())
                .into_any_element(),
            CheckStepKind::Agent => div()
                .flex()
                .items_start()
                .gap(px(4.))
                .child(div().flex_none().text_color(ai::SPARKLE).child("✦"))
                .child(
                    div()
                        .min_w_0()
                        .text_color(t.text_secondary)
                        .line_clamp(2)
                        .text_ellipsis()
                        .child(step.text.clone()),
                )
                .into_any_element(),
        };
        let mark = step_mark(key.clone(), step.state, t, window, cx);
        out.push(check_row(mark, label, right(step), t).into_any_element());
        let didnt_pass = matches!(step.state, CheckState::Failed | CheckState::CouldntRun);
        match step.kind {
            CheckStepKind::Command | CheckStepKind::Before if didnt_pass => {
                if let Some(tail) = step.tail.as_deref().filter(|t| !js::trim(t).is_empty()) {
                    out.push(tail_block(format!("{key}-tail"), tail, t));
                }
            }
            _ => {}
        }
        // An agent check's reason once it's done; why Claude changed the
        // Before line (CHECK-088).
        let done = !matches!(step.state, CheckState::Pending | CheckState::Running);
        if let Some(reason) = step.reason.clone().filter(|r| !r.is_empty())
            && (step.kind == CheckStepKind::Before || (step.kind == CheckStepKind::Agent && done))
        {
            out.push(under_row(reason, t.text_secondary));
        }
    }
    let Some(ci) = run.ci.as_ref() else {
        return out;
    };
    // CI: a row a pull request (`CI` with none), its time since the run
    // began, or the rail whose pass it reused.
    let since = match &ci.from {
        Some(from) => format!("on “{from}”"),
        None => text::took(run.ended_at.unwrap_or(now) - run.at),
    };
    if ci.prs.is_empty() {
        let mark = step_mark(format!("card-ci-{}", tk.id), checks::ci_state(ci), t, window, cx);
        let label = div()
            .text_color(t.text_secondary)
            .child(nodus_domain::ci_label(None))
            .into_any_element();
        out.push(check_row(mark, label, Some(since.clone()), t).into_any_element());
    }
    for pr in &ci.prs {
        let key = format!("card-ci-{}-{}", tk.id, pr.number);
        let mark = step_mark(key.clone(), checks::pr_state(ci, pr), t, window, cx);
        let url = format!("{}/checks", pr.url.trim_end_matches('/'));
        let label = div()
            .id(ElementId::Name(format!("{key}-label").into()))
            .text_color(t.accent)
            .cursor(CursorStyle::PointingHand)
            .tooltip(native_tooltip(url.clone().into()))
            .on_click(move |_, _, cx| crate::servers::open_url(&url, cx))
            .child(pr.label())
            .into_any_element();
        out.push(check_row(mark, label, Some(since.clone()), t).into_any_element());
        let jobs = checks::jobs_in_order(pr);
        for (j, job) in jobs.iter().take(CARD_JOBS).enumerate() {
            let rerunning = job.reran && job.state == CheckState::Pending;
            let mark = step_mark(format!("{key}-job-{j}"), job.state, t, window, cx);
            let label = div()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(t.text_secondary)
                .child(job.name.clone())
                .into_any_element();
            let right = if rerunning {
                Some("rerunning".to_owned())
            } else {
                job.ms.map(text::took)
            };
            out.push(check_row(mark, label, right, t).ml(px(16.)).into_any_element());
            if job.state == CheckState::Failed
                && let Some(tail) = job.tail.as_deref().filter(|t| !js::trim(t).is_empty())
            {
                out.push(
                    div()
                        .ml(px(16.))
                        .child(tail_block(format!("{key}-job-{j}-tail"), tail, t))
                        .into_any_element(),
                );
            }
        }
        if jobs.len() > CARD_JOBS {
            out.push(under_row(format!("+{} more", jobs.len() - CARD_JOBS), t.text_tertiary));
        }
    }
    if let Some(note) = ci.note.clone().filter(|n| !n.is_empty()) {
        out.push(under_row(note, t.text_tertiary));
    }
    out
}

/// RAIL-047: a need's arrow along `line` (the rail's units), its filled
/// head at the end; dashed when the brain set it.
fn paint_arrow(
    line: &[Point],
    dashed: bool,
    color: Rgba,
    zoom: f32,
    at: &dyn Fn(Point) -> gpui::Point<gpui::Pixels>,
    window: &mut Window,
) {
    if line.len() < 2 {
        return;
    }
    let head = routes::head(line, ARROW_HEAD);
    let base = Point {
        x: (head[1].x + head[2].x) / 2.0,
        y: (head[1].y + head[2].y) / 2.0,
    };
    let width = ARROW_W as f32 * zoom;
    let options = StrokeOptions::default()
        .with_line_width(width)
        .with_line_cap(LineCap::Butt)
        .with_line_join(LineJoin::Round);
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(options));
    if dashed {
        path = path.dash_array(&[px(4.0 * zoom), px(3.0 * zoom)]);
    }
    path.move_to(at(line[0]));
    for (i, &q) in line.iter().enumerate().skip(1) {
        path.line_to(at(if i == line.len() - 1 { base } else { q }));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
    let mut tri = PathBuilder::fill();
    tri.move_to(at(head[0]));
    tri.line_to(at(head[1]));
    tri.line_to(at(head[2]));
    tri.close();
    if let Ok(tri) = tri.build() {
        window.paint_path(tri, color);
    }
}

/// RAIL-189: where the sentence's baseline sits in its line, in board
/// units, as GPUI centres a line's text in its height.
fn sentence_baseline(window: &Window) -> f32 {
    let run = gpui::TextRun {
        len: 2,
        font: gpui::font(fonts::UI),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line("Ag".into(), px(sentence::SIZE), &[run], None);
    let (ascent, descent) = (f32::from(shaped.ascent), f32::from(shaped.descent));
    (sentence::LINE_H as f32 - ascent - descent) / 2.0 + ascent
}

/// The rails' box for a rail's diagram, reflowed at a width (tests).
pub fn drawn_height_at(rail: &BoardRail, tickets: &Tickets<'_>, w: f64) -> f64 {
    let shown = BoardRail { w, ..rail.clone() };
    diagram::drawn_height(&shown, &diagram::layout(&shown, tickets))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_024_ports_sit_mid_side_unless_a_link_meets_it() {
        let red = Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let p = ports(286.0, 470.0, &[]);
        assert_eq!(p.len(), 2);
        assert!(p.iter().any(|p| p.at == Point { x: 0.0, y: 235.0 } && p.into));
        assert!(p.iter().any(|p| p.at == Point { x: 286.0, y: 235.0 } && !p.into));
        // A link leaving the right side at its own height takes that side's port.
        let p = ports(286.0, 470.0, &[(Point { x: 286.0, y: 120.0 }, red)]);
        assert_eq!(p.len(), 2);
        assert!(p.iter().any(|p| p.at.y == 120.0 && p.edge == Some(red) && !p.into));
        assert!(!p.iter().any(|p| p.at == Point { x: 286.0, y: 235.0 }));
    }

    #[test]
    fn rail_042_reflows_as_its_width_changes() {
        let rail = BoardRail::new("r", "Code", 0.0, 0.0, 0.0);
        let made: Vec<BoardTicket> = (1..=12)
            .map(|n| {
                serde_json::from_value(serde_json::json!({
                    "id": format!("t{n}"), "number": n, "title": "T", "brief": "B",
                    "source": { "kind": "you" }, "rail": "r", "status": "waiting",
                    "since": n, "createdAt": n,
                }))
                .unwrap()
            })
            .collect();
        let tickets = Tickets::new(&made);
        // Twelve loners: 12 rows at 200 wide, 6 at 286, 4 at 426.
        assert_eq!(drawn_height_at(&rail, &tickets, 200.0), 76.0 + 84.0 * 12.0);
        assert_eq!(drawn_height_at(&rail, &tickets, 286.0), 76.0 + 84.0 * 6.0);
        assert_eq!(drawn_height_at(&rail, &tickets, 426.0), 470.0);
    }
}
