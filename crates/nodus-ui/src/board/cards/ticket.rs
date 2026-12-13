//! A ticket on a rail (spec 23): its chip in its station, with the stub,
//! status mark and perforated edge (RAIL-044…RAIL-046), a waiting one's
//! `after` tag (RAIL-198), a checking one's ring and checks bar (28
//! CHECK-108, CHECK-109), its bead in the Finished row once it's done or
//! moved on (RAIL-204, RAIL-048), the chip folding to its ID pill and back
//! (RAIL-110), and what its card says when the pointer rests on it
//! (TICKET-020, CHECK-111). Lengths are board units ([`fu`]) inside a rail,
//! and screen pixels on the card, which floats over the board.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, PathBuilder,
    PathStyle, Pixels, Rgba, StatefulInteractiveElement, Styled, Window, canvas, div, point, px,
};
use lyon::tessellation::StrokeOptions;
use nodus_board::rails::checks;
use nodus_board::rails::loose;
use nodus_board::rails::order::Tickets;
use nodus_domain::{BoardTicket, CheckState, CreatedBy, SessionStatus, TicketSourceKind, TicketStatus};

pub use nodus_board::rails::state::{NOT_ON_A_RAIL, Tone, in_view_line, place_text, session_line, state_line};

use super::status_dot::status_dot;
use super::{Shade, Shadow, Z, anim, fade};
use crate::board::units::fu;
use crate::components::icon::{Icon, icon};
use crate::components::status_dot::breathe_at;
use crate::theme::fonts;
use crate::theme::tokens::Tokens;

/// RAIL-044: the stub, and how far the perforation down it stays from the
/// chip's top and bottom.
pub const STUB_W: f32 = 44.0;
const PERF_INSET: f32 = 6.0;
/// RAIL-110: the ID pill a chip folds down to as it leaves (RAIL-111).
pub const PILL_W: f32 = 40.0;
pub const PILL_H: f32 = 20.0;
/// TICKET-031: a loose ticket's chip, and one in a view's tray (VIEW-168).
const LOOSE: (f32, f32) = (loose::CHIP_W as f32, loose::CHIP_H as f32);
/// RAIL-044: the title's font size, and how many lines it may take: one
/// over an `after` tag (RAIL-198).
const TITLE_SIZE: f32 = 12.0;
const TITLE_LINES: usize = 2;
/// RAIL-198: the `after` tag's size, and its dots'.
const TAG_SIZE: f32 = 11.0;
const TAG_DOT: f32 = 6.0;
/// RAIL-200: a working chip's body, top to bottom: the title's two lines,
/// then room for the live step and the PR line (a later ticket draws them).
const WORKING_BODY: f32 = 32.0 + 4.0 + 14.0 + 2.0 + 14.0;

/// RAIL-044: the title's room in a chip `w` wide: 8 in from the
/// perforation and the right edge.
fn title_w(w: f32) -> f32 {
    w - STUB_W - 16.0
}

/// How wide a text is drawn in the UI font, `size` units big: in board
/// units, the same at any zoom.
pub fn measurer(window: &Window, size: f32, weight: FontWeight, tabular: bool) -> impl Fn(&str) -> f64 + use<> {
    let ts: std::rc::Rc<gpui::WindowTextSystem> = window.text_system().clone();
    move |text: &str| {
        if text.is_empty() {
            return 0.0;
        }
        let font = gpui::Font {
            weight,
            features: if tabular {
                fonts::tabular()
            } else {
                gpui::FontFeatures::default()
            },
            ..gpui::font(fonts::UI)
        };
        let run = gpui::TextRun {
            len: text.len(),
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = ts.shape_line(gpui::SharedString::from(text.to_owned()), px(size), &[run], None);
        f64::from(f32::from(shaped.width))
    }
}

/// The longest start of `text`, cut at a character, that `fits`.
fn longest_start(text: &str, fits: &dyn Fn(&str) -> bool) -> usize {
    let ends: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .skip(1)
        .chain([text.len()])
        .collect();
    // Binary search over where it ends: the shortest never fits less.
    let (mut lo, mut hi) = (0usize, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&text[..ends[mid - 1]]) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 { 0 } else { ends[lo - 1] }
}

/// A text cut with `…` where it doesn't fit `width`.
pub fn ellipsized(text: &str, width: f64, measure: &dyn Fn(&str) -> f64) -> String {
    if measure(text) <= width {
        return text.to_owned();
    }
    let end = longest_start(text, &|s| measure(&format!("{}…", s.trim_end())) <= width);
    format!("{}…", text[..end].trim_end())
}

/// RAIL-044: a title as a chip draws it, `width` wide in at most `lines`
/// lines: words that fit on a line together; a word too long for a whole
/// line broken across it with a hyphen; and the last line cut with `…`
/// when the rest doesn't fit it. `measure` says how wide a text is.
pub fn title_lines(title: &str, width: f64, lines: usize, measure: &dyn Fn(&str) -> f64) -> Vec<String> {
    let mut words: std::collections::VecDeque<String> = title.split_whitespace().map(str::to_owned).collect();
    let mut out: Vec<String> = Vec::new();
    while !words.is_empty() && out.len() < lines {
        if out.len() + 1 == lines {
            let rest: Vec<String> = words.drain(..).collect();
            out.push(ellipsized(&rest.join(" "), width, measure));
            break;
        }
        let mut line = String::new();
        while let Some(word) = words.front() {
            let candidate = if line.is_empty() {
                word.clone()
            } else {
                format!("{line} {word}")
            };
            if measure(&candidate) <= width {
                line = candidate;
                words.pop_front();
                continue;
            }
            if line.is_empty() {
                // As much of it as fits with a hyphen, at least a letter,
                // leaving at least three for the next line where it can.
                let fit = longest_start(word, &|s| measure(&format!("{s}-")) <= width);
                let at: Vec<usize> = word.char_indices().map(|(i, _)| i).chain([word.len()]).collect();
                let chars = at.len() - 1;
                let taken = at.iter().position(|&i| i == fit).unwrap_or(0).max(1);
                let taken = if chars - taken < 3 && chars >= 6 {
                    taken.min(chars - 3).max(3)
                } else {
                    taken
                };
                let (head, tail) = word.split_at(at[taken.min(chars)]);
                line = if tail.is_empty() {
                    head.to_owned()
                } else {
                    format!("{head}-")
                };
                if tail.is_empty() {
                    words.pop_front();
                } else {
                    words[0] = tail.to_owned();
                }
            }
            break;
        }
        out.push(line);
    }
    out
}

thread_local! {
    /// Titles as they were laid out, so a chip isn't measured every frame.
    static TITLES: std::cell::RefCell<std::collections::HashMap<(String, u32, usize), Vec<String>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// RAIL-044: a chip's title lines, `width` wide in at most `lines`,
/// measured once.
fn chip_title(title: &str, width: f32, lines: usize, window: &Window) -> Vec<String> {
    let key = (title.to_owned(), width.to_bits(), lines);
    if let Some(cut) = TITLES.with(|t| t.borrow().get(&key).cloned()) {
        return cut;
    }
    let measure = measurer(window, TITLE_SIZE, FontWeight::MEDIUM, false);
    let cut = title_lines(title, f64::from(width), lines, &measure);
    TITLES.with(|t| {
        let mut t = t.borrow_mut();
        if t.len() > 4000 {
            t.clear();
        }
        t.insert(key, cut.clone());
    });
    cut
}

/// How long ago, as the card says it (TICKET-020): `just now`, `5m ago`,
/// `2h ago`, `3d ago`.
pub fn ago(now: f64, then: f64) -> String {
    let s = ((now - then) / 1000.0).max(0.0);
    if s < 60.0 {
        "just now".to_owned()
    } else if s < 3600.0 {
        format!("{}m ago", (s / 60.0).floor())
    } else if s < 86_400.0 {
        format!("{}h ago", (s / 3600.0).floor())
    } else {
        format!("{}d ago", (s / 86_400.0).floor())
    }
}

/// TICKET-020: where a ticket came from and how long ago: `From you · 5m
/// ago`, `From a sticky note`, `From “<session title>”`, `From
/// “<rail>”’s brain`, `From T-38` for a copy, `From “<view>”` (`From a
/// view` once it's gone, TICKET-056). SRV-228, RAIL-164: on a server's
/// board, `From @<login>` for one another member made; `me` is this
/// person's login there.
pub fn source_line(
    ticket: &BoardTicket,
    tickets: &Tickets<'_>,
    rail_name: &dyn Fn(&str) -> Option<String>,
    view_name: &dyn Fn(&str) -> Option<String>,
    me: Option<&str>,
    now: f64,
) -> String {
    let from = match ticket.source.kind {
        TicketSourceKind::You => match ticket.created_by().filter(|by| Some(*by) != me) {
            Some(by) => format!("From @{by}"),
            None => "From you".to_owned(),
        },
        TicketSourceKind::View => match ticket.source.id.as_deref().and_then(view_name) {
            Some(title) => format!("From “{title}”"),
            None => "From a view".to_owned(),
        },
        TicketSourceKind::Note => "From a sticky note".to_owned(),
        TicketSourceKind::Session => match ticket.source.title.as_deref().filter(|t| !t.trim().is_empty()) {
            Some(title) => format!("From “{title}”"),
            None => "From a session".to_owned(),
        },
        TicketSourceKind::Rail => {
            let original = ticket.copied_from.as_deref().and_then(|id| tickets.get(id));
            match (original, &ticket.copied_from) {
                (Some(o), _) => format!("From {}", o.label()),
                // A copy whose original was deleted, or a brain's split.
                (None, copied) => {
                    let name = ticket
                        .source
                        .id
                        .as_deref()
                        .and_then(rail_name)
                        .or_else(|| ticket.source.title.clone())
                        .unwrap_or_default();
                    if copied.is_some() {
                        format!("From “{name}”")
                    } else {
                        format!("From “{name}”’s brain")
                    }
                }
            }
        }
    };
    format!("{from} · {}", ago(now, ticket.created_at))
}

/// TICKET-057: what a ticket's url chip reads: its key, or else the url's
/// host (`linear.app`).
pub fn url_label(ticket: &BoardTicket) -> String {
    if let Some(key) = ticket.key.as_deref().filter(|k| !k.is_empty()) {
        return key.to_owned();
    }
    let url = ticket.url.as_deref().unwrap_or_default();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit_once('@').map_or(host, |(_, h)| h).to_owned()
}

/// TICKET-020: `Been through`: the rails it has been done on, then the one
/// it's on, joined by ` → `. None when it has been on no other.
pub fn been_through(ticket: &BoardTicket, rail_name: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut names: Vec<String> = ticket.passed.iter().filter_map(|id| rail_name(id)).collect();
    if ticket.passed.last() != Some(&ticket.rail)
        && let Some(here) = rail_name(&ticket.rail)
    {
        names.push(here);
    }
    (names.len() > 1).then(|| names.join(" → "))
}

/// A pull request's chip: `#93`, or the link's last part.
pub fn pr_label(url: &str) -> String {
    let last = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        format!("#{last}")
    } else {
        last.to_owned()
    }
}

/// RAIL-045: a ticket's status mark: a 7-unit dot, breathing while it
/// works and pulsing while it needs the user, a hollow ring while it's
/// checked (28 CHECK-108), or a 10-unit check once done.
pub fn status_mark(
    id: &str,
    status: TicketStatus,
    z: f32,
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let key = ElementId::Name(format!("ticket-mark-{id}").into());
    match status {
        TicketStatus::Done => icon(Icon::Check, 10.0 * z, 2.5, t.status_done).into_any_element(),
        TicketStatus::Waiting => div()
            .flex_none()
            .size(fu(7.))
            .rounded_full()
            .bg(t.text_tertiary)
            .into_any_element(),
        TicketStatus::Working => status_dot(key, SessionStatus::Working, true, Z(z), window, cx).into_any_element(),
        TicketStatus::Checking => checking_ring(key, t.status_working, z, window, cx).into_any_element(),
        TicketStatus::NeedsYou => status_dot(key, SessionStatus::Waiting, true, Z(z), window, cx).into_any_element(),
    }
}

/// 28 CHECK-108: a checking ticket's mark: a hollow 7-unit ring with a
/// 1.5-unit edge, breathing as a working dot does (CARD-012): its breath a
/// fainter ring round it. The card's row for a check that runs has it too
/// (CHECK-110).
pub fn checking_ring(key: ElementId, color: Rgba, z: f32, window: &mut Window, cx: &mut App) -> Div {
    let z = Z(z);
    let (spread, share) = breathe_at(anim::cycle(window, cx, key, Duration::from_millis(1600)), true);
    div()
        .flex_none()
        .relative()
        .size(z.px(7.))
        .when(spread > 0.0 && share > 0.0, |d| {
            d.child(
                div()
                    .absolute()
                    .left(z.px(-spread))
                    .top(z.px(-spread))
                    .size(z.px(7.0 + 2.0 * spread))
                    .rounded_full()
                    .border(z.px(spread))
                    .border_color(fade(color, share)),
            )
        })
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .border(z.px(1.5))
                .border_color(color),
        )
}

/// 28 CHECK-109: the checks bar: 2 units tall, 3 above the chip's bottom
/// edge, 8 in from either side, a segment each 2 apart.
const BAR_H: f32 = 2.0;
const BAR_ABOVE: f32 = 3.0;
const BAR_IN: f32 = 8.0;
const BAR_GAP: f32 = 2.0;

/// CHECK-109: a segment's colour: `border_strong` pending, `status_working`
/// while running (`breath` its share), as the ring is, `status_done` passed,
/// `status_waiting` failed, each at 45% when it couldn't run or was skipped.
pub fn segment_color(state: CheckState, breath: f32, t: &Tokens) -> Rgba {
    match state {
        CheckState::Pending => t.border_strong,
        CheckState::Running => fade(t.status_working, breath),
        CheckState::Passed => t.status_done,
        CheckState::Failed => t.status_waiting,
        CheckState::CouldntRun => fade(t.status_waiting, 0.45),
        CheckState::Skipped => fade(t.status_done, 0.45),
    }
}

/// CHECK-109: the checks bar along the bottom of a checking chip `cw`×`ch`,
/// a segment a check of its run, while it's checked and while it needs the
/// user after a run that didn't pass.
fn checks_bar(
    ticket: &BoardTicket,
    (cw, ch): (f32, f32),
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    if !checks::shows_bar(ticket) {
        return None;
    }
    let states = checks::bar_states(ticket.check_run.as_ref()?);
    if states.is_empty() {
        return None;
    }
    // Breathing as the ring does: down to 55% and back.
    let breath = if states.contains(&CheckState::Running) {
        let key = ElementId::Name(format!("ticket-bar-{}", ticket.id).into());
        let at = anim::cycle(window, cx, key, Duration::from_millis(1600));
        1.0 - 0.45 * anim::half_way(at, crate::theme::motion::ease_in_out)
    } else {
        1.0
    };
    let n = states.len() as f32;
    let width = cw - 2.0 * BAR_IN;
    let each = (width - BAR_GAP * (n - 1.0)) / n;
    Some(
        div()
            .absolute()
            .left(fu(BAR_IN))
            .top(fu(ch - BAR_ABOVE - BAR_H))
            .w(fu(width))
            .h(fu(BAR_H))
            .flex()
            .gap(fu(BAR_GAP))
            .children(states.into_iter().map(|s| {
                div()
                    .flex_none()
                    .w(fu(each))
                    .h_full()
                    .rounded_full()
                    .bg(segment_color(s, breath, t))
            })),
    )
}

/// How a chip is drawn this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChipLook {
    /// RAIL-046: waiting for needs not met yet: 55%.
    pub faded: bool,
    /// RAIL-048: 0…1 through the accent ring after a place was clicked.
    pub ring: Option<f32>,
    /// RAIL-110: 0 a chip, 1 its ID pill, eased.
    pub fold: f32,
    /// TICKET-026: lifted off its rail, with the large shadow.
    pub lifted: bool,
    /// TICKET-031: loose on the board, with the small shadow a thing on the
    /// board has.
    pub loose: bool,
    /// TICKET-031: a loose one selected, ringed in `accent`.
    pub selected: bool,
    /// RAIL-043, RAIL-200: its size in its station, 180 wide; None for a
    /// loose one's 124×44 (TICKET-031) or one in a view's tray.
    pub size: Option<(f32, f32)>,
    /// RAIL-207: its frame's size while it glides between stations, its
    /// insides already laid out for `size`, where it's going.
    pub frame: Option<(f32, f32)>,
    /// RAIL-207: what it folds down to, at its middle: its bead's size as
    /// it finishes; None for its ID pill (RAIL-110).
    pub fold_to: Option<(f32, f32)>,
    /// RAIL-207: how much of its mark, title and perforation shows while it
    /// folds; None for as the fold has it, gone halfway (RAIL-111).
    pub rest: Option<f32>,
}

/// RAIL-198: one of a waiting ticket's unmet needs, as its `after` tag
/// says it: its ID and its status, whose colour its dot takes.
#[derive(Debug, Clone, PartialEq)]
pub struct Need {
    pub label: String,
    pub status: TicketStatus,
}

/// RAIL-044: a ticket's chip, at the top-left of its slot.
pub fn chip(ticket: &BoardTicket, look: ChipLook, z: f32, t: &Tokens, window: &mut Window, cx: &mut App) -> Div {
    rail_chip(ticket, look, &[], z, t, window, cx)
}

/// RAIL-198: a dot of an `after` tag, still, in its need's status colour.
fn need_color(status: TicketStatus, t: &Tokens) -> Rgba {
    match status {
        TicketStatus::Waiting => t.text_tertiary,
        TicketStatus::Working | TicketStatus::Checking => t.status_working,
        TicketStatus::NeedsYou => t.status_waiting,
        TicketStatus::Done => t.status_done,
    }
}

/// RAIL-198: a waiting chip's `after ● T-43 ● T-42` tag, `width` wide:
/// as many of its needs as fit, then `…`.
fn after_tag(after: &[Need], width: f32, t: &Tokens, window: &Window) -> Div {
    let measure = measurer(window, TAG_SIZE, FontWeight::NORMAL, true);
    let ellipsis = measure("…") as f32;
    let mut used = measure("after") as f32;
    let mut shown = 0;
    for (i, need) in after.iter().enumerate() {
        let each = 5.0 + TAG_DOT + 3.0 + measure(&need.label) as f32;
        let room = if i + 1 == after.len() {
            width
        } else {
            width - 5.0 - ellipsis
        };
        if used + each > room {
            break;
        }
        used += each;
        shown += 1;
    }
    div()
        .flex()
        .items_center()
        .h(fu(14.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(fu(TAG_SIZE))
        .line_height(fu(14.))
        .font_weight(FontWeight::NORMAL)
        .font_features(fonts::tabular())
        .text_color(t.text_tertiary)
        .child("after")
        .children(after.iter().take(shown).map(|need| {
            div()
                .flex()
                .items_center()
                .ml(fu(5.))
                .gap(fu(3.))
                .child(
                    div()
                        .flex_none()
                        .size(fu(TAG_DOT))
                        .rounded_full()
                        .bg(need_color(need.status, t)),
                )
                .child(need.label.clone())
        }))
        .when(shown < after.len(), |d| d.child(div().ml(fu(5.)).child("…")))
}

/// RAIL-044, RAIL-198, RAIL-200: a ticket's chip on its rail: a waiting
/// one with unmet needs has its title on one line over its `after` tag;
/// a working one (84 tall) has its title at the top of its body, leaving
/// room under it for its live step and PR line.
pub fn rail_chip(
    ticket: &BoardTicket,
    look: ChipLook,
    after: &[Need],
    z: f32,
    t: &Tokens,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let e = look.fold.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    let (cw, ch) = look.size.unwrap_or(LOOSE);
    // RAIL-207: the frame glides between sizes; it folds to its pill or bead.
    let (fw, fh) = look.frame.unwrap_or((cw, ch));
    let (to_w, to_h) = look.fold_to.unwrap_or((PILL_W, PILL_H));
    let (w, h) = (lerp(fw, to_w), lerp(fh, to_h));
    let working = ch > LOOSE.1 + 0.5;
    let mark = status_mark(&ticket.id, ticket.status, z, t, window, cx);
    let bar = checks_bar(ticket, (cw, ch), t, window, cx);
    let room = title_w(cw);
    let title = chip_title(
        &ticket.title,
        room,
        if after.is_empty() { TITLE_LINES } else { 1 },
        window,
    );
    let tag = (!after.is_empty()).then(|| after_tag(after, room, t, window));
    // The stub's middle, sliding to the pill's as it folds.
    let label_cx = lerp(STUB_W / 2.0, fw / 2.0);
    let label_top = lerp(22.0, (fh - 14.0) / 2.0);
    let rest = look.rest.unwrap_or((1.0 - 2.0 * e).max(0.0));
    // RAIL-048's ring fades out over its second; a selected chip's stays.
    let ring_alpha = if look.selected {
        Some(1.0)
    } else {
        look.ring.map(|p| 1.0 - crate::theme::motion::ease_out(p))
    };
    let ring = ring_alpha.map(|a| {
        div()
            .absolute()
            .left(fu(-3.))
            .top(fu(-3.))
            .w(fu(fw + 6.))
            .h(fu(fh + 6.))
            .rounded(fu(11.))
            .border(fu(2.))
            .border_color(Rgba {
                a: t.accent.a * a,
                ..t.accent
            })
    });
    let perforation = (0..((fh - 2.0 * PERF_INSET) / 4.0) as usize).map(|i| {
        div()
            .absolute()
            .left(fu(STUB_W))
            .top(fu(PERF_INSET + 4.0 * i as f32))
            .w(fu(1.))
            .h(fu(2.))
            .bg(t.border_strong)
    });
    div()
        .absolute()
        .size(fu(0.))
        .left_0()
        .top_0()
        .when(look.faded, |d| d.opacity(0.55))
        .child(
            div()
                .absolute()
                .left(fu((fw - w) / 2.0))
                .top(fu((fh - h) / 2.0))
                .w(fu(w))
                .h(fu(h))
                .rounded(fu(lerp(8.0, to_h / 2.0)))
                .bg(t.bg_elevated)
                .border(fu(1.))
                .border_color(t.border)
                .when(look.loose && !look.lifted, |d| d.shadow(t.sm()))
                .when(look.lifted, |d| d.shadow(t.lg())),
        )
        .children(ring)
        .when(rest > 0.0, |d| {
            d.child(
                div()
                    .absolute()
                    .left(fu(STUB_W / 2.0 - 5.0))
                    .top(fu(10.))
                    .size(fu(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(rest)
                    .child(mark),
            )
            .children(perforation.map(|p| p.opacity(rest)))
            .children(bar.map(|b| b.opacity(rest)))
            .child(
                div()
                    .absolute()
                    .left(fu(STUB_W + 8.0))
                    .top(fu(if working { (ch - WORKING_BODY) / 2.0 } else { 0.0 }))
                    .w(fu(room))
                    .h(fu(if working { WORKING_BODY } else { ch }))
                    .flex()
                    .flex_col()
                    .when(!working, Styled::justify_center)
                    .gap(fu(2.))
                    .opacity(rest)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .text_size(fu(TITLE_SIZE))
                            .line_height(fu(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_primary)
                            .whitespace_nowrap()
                            .children(title.into_iter().map(|line| div().child(line))),
                    )
                    .children(tag),
            )
        })
        .child(
            div()
                .absolute()
                .left(fu(label_cx - 22.0))
                .top(fu(label_top))
                .w(fu(44.))
                .h(fu(14.))
                .flex()
                .justify_center()
                .text_size(fu(if ticket.number == 0 { 10. } else { 11. }))
                .line_height(fu(14.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(fonts::tabular())
                .text_color(t.text_secondary)
                .whitespace_nowrap()
                .child(stub_label(ticket, window)),
        )
}

/// RAIL-044: what a chip's stub reads: `T-41`, or, with no number yet, its
/// key at 10 units, cut with `…` to fit (VIEW-168).
fn stub_label(ticket: &BoardTicket, window: &Window) -> String {
    if ticket.number > 0 {
        return ticket.label();
    }
    let measure = measurer(window, 10.0, FontWeight::MEDIUM, true);
    ellipsized(&ticket.label(), STUB_W as f64 - 4.0, &measure)
}

/// RAIL-204: a ticket done on its rail, as a solid bead in the Finished
/// row, filling its box: `bg_elevated`, a 1-unit `border` edge, an 8-unit
/// `Check` in `status_done` and `T-41`, 3 apart and centred.
pub fn bead(text: String, opacity: f32, z: f32, t: &Tokens) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded_full()
        .bg(t.bg_elevated)
        .border(fu(1.))
        .border_color(t.border)
        .opacity(opacity)
        .flex()
        .items_center()
        .justify_center()
        .gap(fu(3.))
        .child(icon(Icon::Check, 8.0 * z, 2.5, t.status_done))
        .child(
            div()
                .text_size(fu(11.))
                .line_height(fu(14.))
                .font_features(fonts::tabular())
                .text_color(t.text_tertiary)
                .whitespace_nowrap()
                .child(text),
        )
}

/// RAIL-048: the accent ring round a solid bead after a click showed its
/// ticket, fading over its second (`p` 0…1).
pub fn bead_ring(p: f32, t: &Tokens) -> Div {
    let a = 1.0 - crate::theme::motion::ease_out(p);
    div()
        .absolute()
        .left(fu(-3.))
        .top(fu(-3.))
        .right(fu(-3.))
        .bottom(fu(-3.))
        .rounded_full()
        .border(fu(2.))
        .border_color(Rgba {
            a: t.accent.a * a,
            ..t.accent
        })
}

/// RAIL-048: where a ticket that moved on was: a dashed bead in the
/// Finished row (RAIL-204), filling its box, no fill, `T-41`.
pub fn place(text: String, opacity: f32, z: f32, t: &Tokens) -> Div {
    let color = t.border_strong;
    div()
        .absolute()
        .inset_0()
        .opacity(opacity)
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    dashed_rect(bounds.origin, w, h, h / 2.0, z, (4.0 * z, 3.0 * z), color, window);
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(fu(11.))
                .line_height(fu(14.))
                .font_features(fonts::tabular())
                .text_color(t.text_tertiary)
                .whitespace_nowrap()
                .child(text),
        )
}

/// A dashed rounded rectangle, its dashes `dash` on and off.
#[allow(clippy::too_many_arguments)]
pub fn dashed_rect(
    origin: gpui::Point<Pixels>,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    dash: (f32, f32),
    color: Rgba,
    window: &mut Window,
) {
    // Inset by half the line so it sits inside the box, as a border does.
    let half = width / 2.0;
    let (x, y, w, h) = (
        f32::from(origin.x) + half,
        f32::from(origin.y) + half,
        w - width,
        h - width,
    );
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let options = StrokeOptions::default().with_line_width(width);
    let mut path = PathBuilder::stroke(px(width))
        .with_style(PathStyle::Stroke(options))
        .dash_array(&[px(dash.0), px(dash.1)]);
    let p = |a: f32, b: f32| point(px(a), px(b));
    let k = 0.5523;
    path.move_to(p(x + r, y));
    path.line_to(p(x + w - r, y));
    path.cubic_bezier_to(p(x + w, y + r), p(x + w - r + k * r, y), p(x + w, y + r - k * r));
    path.line_to(p(x + w, y + h - r));
    path.cubic_bezier_to(
        p(x + w - r, y + h),
        p(x + w, y + h - r + k * r),
        p(x + w - r + k * r, y + h),
    );
    path.line_to(p(x + r, y + h));
    path.cubic_bezier_to(p(x, y + h - r), p(x + r - k * r, y + h), p(x, y + h - r + k * r));
    path.line_to(p(x, y + r));
    path.cubic_bezier_to(p(x + r, y), p(x, y + r - k * r), p(x + r - k * r, y));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

impl crate::board::canvas::BoardCanvas {
    /// TICKET-030, TICKET-031: a loose ticket's chip, as its node draws it:
    /// ringed while selected, with the large shadow while it's dragged, and
    /// its card when the pointer rests on it (TICKET-020). Its node takes
    /// presses, clicks and right-clicks as any thing on the board's does.
    pub(crate) fn render_loose_ticket(
        &mut self,
        ticket: &BoardTicket,
        selected: bool,
        dragging: bool,
        zoom: f32,
        window: &mut Window,
        cx: &mut gpui::Context<'_, Self>,
    ) -> AnyElement {
        let t = crate::theme::tokens(cx);
        let look = ChipLook {
            ring: self.rails.ring(&ticket.id, std::time::Instant::now()),
            lifted: dragging,
            loose: true,
            selected,
            ..ChipLook::default()
        };
        if look.ring.is_some() {
            window.request_animation_frame();
        }
        let id = ticket.id.clone();
        // TICKET-036: its ▶, while the pointer is over it.
        let over = window.use_keyed_state(anim::key(&ticket.id, "loose-over"), cx, |_, _| false);
        let play = self
            .can_start_here(ticket)
            .then(|| self.play(&ticket.id, *over.read(cx) && !dragging, zoom, &t, window, cx));
        div()
            .id(ElementId::Name(format!("loose-ticket-{}", ticket.id).into()))
            .relative()
            .size_full()
            .when(!dragging, |d| d.cursor(gpui::CursorStyle::PointingHand))
            .child(chip(ticket, look, zoom, &t, window, cx))
            .children(play)
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                over.update(cx, |s, _| *s = *hovered);
                window.refresh();
                this.ticket_hover(&id, *hovered, cx);
            }))
            .into_any_element()
    }

    /// TICKET-036: ▶ on a loose ticket's chip, as a note's (NOTEUI-022,
    /// NOTEUI-023): a 22-unit circle over the chip's right end, centred
    /// down it, in `text_primary` at 82% with a `bg_elevated` ▶; `accent`
    /// with `text_on_accent` on hover, 0.92 pressed. It shows while the
    /// pointer is over the chip (`shown`) and starts a session on it.
    fn play(
        &self,
        ticket: &str,
        shown: bool,
        z: f32,
        t: &Tokens,
        window: &mut Window,
        cx: &mut gpui::Context<'_, Self>,
    ) -> AnyElement {
        use crate::components::tween::transition;
        use crate::theme::motion;
        use std::time::Duration;
        let hover = window.use_keyed_state(anim::key(ticket, "play-hover"), cx, |_, _| false);
        let pressed = window.use_keyed_state(anim::key(ticket, "play-press"), cx, |_, _| false);
        let (on, down) = (*hover.read(cx), *pressed.read(cx));
        let ms = Duration::from_millis;
        let opacity = transition(
            window,
            cx,
            anim::key(ticket, "play-o"),
            if shown { 1.0 } else { 0.0 },
            ms(120),
            motion::ease,
        );
        let scale = transition(
            window,
            cx,
            anim::key(ticket, "play-s"),
            if down && on {
                0.92
            } else if shown {
                1.0
            } else {
                0.85
            },
            ms(220),
            motion::ease_spring,
        );
        let ink = Rgba {
            a: t.text_primary.a * 0.82,
            ..t.text_primary
        };
        let bg = transition(
            window,
            cx,
            anim::key(ticket, "play-bg"),
            if on { t.accent } else { ink },
            ms(120),
            motion::ease,
        );
        let mark = if on { t.text_on_accent } else { t.bg_elevated };
        let shadow = Shadow::of(&[Shade {
            y: 2.0,
            blur: 6.0,
            color: Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.18,
            },
            ..Shade::NONE
        }])
        .gpui(Z(z));
        let (h2, p_down, p_up) = (hover.clone(), pressed.clone(), pressed);
        let id = ticket.to_owned();
        div()
            .id(anim::key(ticket, "play"))
            .aria_label(START_HERE)
            .absolute()
            .right(fu(6.))
            .top(fu((LOOSE.1 - 22.0) / 2.0))
            .size(fu(22.))
            .pl(fu(2.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(bg)
            .shadow(shadow)
            .opacity(opacity)
            .when(scale != 1.0, |d| d.scale(scale))
            .cursor(gpui::CursorStyle::Arrow)
            .tooltip(crate::components::tooltip::native_tooltip(START_HERE.into()))
            .on_hover(move |h, window, cx| {
                h2.update(cx, |s, _| *s = *h);
                window.refresh();
            })
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                p_down.update(cx, |s, _| *s = true);
                window.refresh();
            })
            .on_mouse_up(gpui::MouseButton::Left, move |_, window, cx| {
                p_up.update(cx, |s, _| *s = false);
                window.refresh();
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.start_ticket_here(&id, crate::usage::Via::Card, cx);
            }))
            .child(super::icons::card_icon(
                super::icons::CardIcon::PlayFilled,
                10.0 * z,
                2.5,
                mark,
            ))
            .into_any_element()
    }
}

/// TICKET-036: ▶'s tooltip and accessible name.
pub const START_HERE: &str = "Start a Claude session on this ticket";

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::TicketSource;

    fn ticket(id: &str, number: u32, rail: &str) -> BoardTicket {
        serde_json::from_value(serde_json::json!({
            "id": id, "number": number, "title": format!("Ticket {number}"), "brief": "Do it",
            "source": { "kind": "you" }, "rail": rail, "status": "waiting", "since": 0, "createdAt": 0,
        }))
        .unwrap()
    }

    /// A stand-in for the font: 6 units a letter, 3 a space.
    fn measure(text: &str) -> f64 {
        text.chars().map(|c| if c == ' ' { 3.0 } else { 6.0 }).sum()
    }

    #[test]
    fn rail_044_a_title_wraps_at_words_in_two_lines() {
        // 64 wide holds 10 letters.
        assert_eq!(
            title_lines("Fix flaky login test", 64.0, 2, &measure),
            ["Fix flaky", "login test"]
        );
        assert_eq!(title_lines("Basket totals", 64.0, 2, &measure), ["Basket", "totals"]);
        assert_eq!(title_lines("Short", 64.0, 2, &measure), ["Short"]);
        assert!(title_lines("   ", 64.0, 2, &measure).is_empty());
        // Too long for two lines: the second ends in `…`, within the width.
        let lines = title_lines("Export orders as CSV for the finance team", 64.0, 2, &measure);
        assert_eq!(lines[0], "Export");
        assert!(lines[1].ends_with('…') && measure(&lines[1]) <= 64.0, "{lines:?}");
    }

    #[test]
    fn rail_044_a_word_too_long_for_a_line_breaks_with_a_hyphen() {
        // 11 letters: too long for the first line, so it breaks across it
        // and the rest goes on with the next word.
        // At least three letters go on, so it doesn't read `Onboardin-`, `gs`.
        let lines = title_lines("Onboardings tour", 64.0, 2, &measure);
        assert_eq!(lines, ["Onboardi-", "ngs tour"]);
        assert!(lines.iter().all(|l| measure(l) <= 64.0));
        // On the last line, it's cut with `…` instead.
        assert_eq!(title_lines("Internationalization", 64.0, 1, &measure), ["Internati…"]);
        let lines = title_lines("Internationalization support", 64.0, 2, &measure);
        assert_eq!(lines[0], "Internati-");
        assert!(lines[1].ends_with('…') && measure(&lines[1]) <= 64.0, "{lines:?}");
        assert_eq!(ellipsized("Fits", 64.0, &measure), "Fits");
    }

    #[test]
    fn ticket_020_says_how_long_ago() {
        let min = 60_000.0;
        assert_eq!(ago(10_000.0, 0.0), "just now");
        assert_eq!(ago(5.0 * min, 0.0), "5m ago");
        assert_eq!(ago(130.0 * min, 0.0), "2h ago");
        assert_eq!(ago(3.0 * 1440.0 * min + 5.0, 0.0), "3d ago");
        assert_eq!(ago(0.0, 1000.0), "just now", "a clock behind isn't the future");
    }

    #[test]
    fn ticket_056_ticket_057_a_view_s_ticket_says_where_it_came_from_and_is() {
        let tickets: Vec<BoardTicket> = Vec::new();
        let tickets = Tickets::new(&tickets);
        let mut t = ticket("t", 0, "");
        t.source = TicketSource::from(TicketSourceKind::View, "v1", "Linear then");
        t.view = Some("v1".into());
        t.key = Some("ENG-123".into());
        t.url = Some("https://linear.app/acme/issue/ENG-123/fix".into());
        let named = |id: &str| (id == "v1").then(|| "Linear".to_owned());
        let none = |_: &str| None;
        assert_eq!(
            source_line(&t, &tickets, &none, &named, None, 0.0),
            "From “Linear” · just now"
        );
        assert_eq!(
            source_line(&t, &tickets, &none, &none, None, 0.0),
            "From a view · just now"
        );
        assert_eq!(in_view_line("Linear"), "In “Linear”. Drag it onto a rail to queue it.");
        // The url chip reads its key, or else the url's host.
        assert_eq!(url_label(&t), "ENG-123");
        t.key = None;
        assert_eq!(url_label(&t), "linear.app");
        t.url = Some("http://me@example.com:8080?x".into());
        assert_eq!(url_label(&t), "example.com:8080");
    }

    #[test]
    fn ticket_020_says_where_it_came_from() {
        let original = ticket("o", 38, "code");
        let copy = BoardTicket {
            source: TicketSource::from(TicketSourceKind::Rail, "code", "Code"),
            copied_from: Some("o".into()),
            created_at: 0.0,
            ..ticket("c", 44, "review")
        };
        let all = [original.clone(), copy.clone()];
        let tickets = Tickets::new(&all);
        let names = |id: &str| (id == "code").then(|| "Code".to_owned());
        let two_hours = 2.0 * 3_600_000.0 + 1.0;
        assert_eq!(
            source_line(&copy, &tickets, &names, &|_| None, None, two_hours),
            "From T-38 · 2h ago"
        );
        assert_eq!(
            source_line(&original, &tickets, &names, &|_| None, None, 0.0),
            "From you · just now"
        );
        let split = BoardTicket {
            copied_from: None,
            ..copy.clone()
        };
        assert_eq!(
            source_line(&split, &tickets, &names, &|_| None, None, 0.0),
            "From “Code”’s brain · just now"
        );
        let from_session = BoardTicket {
            source: TicketSource::from(TicketSourceKind::Session, "s", "Fix the export"),
            ..ticket("s1", 2, "code")
        };
        assert_eq!(
            source_line(&from_session, &tickets, &names, &|_| None, None, 0.0),
            "From “Fix the export” · just now"
        );

        // SRV-228, RAIL-164: on a server's board, one another member made.
        let mut bobs = ticket("b1", 3, "code");
        bobs.set_created_by(Some("bob"));
        assert_eq!(
            source_line(&bobs, &tickets, &names, &|_| None, Some("alice"), 0.0),
            "From @bob · just now"
        );
        assert_eq!(
            source_line(&bobs, &tickets, &names, &|_| None, Some("bob"), 0.0),
            "From you · just now"
        );
    }

    /// 28 CHECK-109: a checking chip's bar colours.
    #[test]
    fn check_109_a_checking_tickets_bar() {
        let tk = Tokens::LIGHT;
        assert_eq!(segment_color(CheckState::Pending, 1.0, &tk), tk.border_strong);
        // Running is the ring's colour, not `status_done`'s blue.
        assert_eq!(segment_color(CheckState::Running, 1.0, &tk), tk.status_working);
        assert_ne!(segment_color(CheckState::Running, 1.0, &tk), tk.status_done);
        assert_eq!(segment_color(CheckState::Passed, 1.0, &tk), tk.status_done);
        assert_eq!(segment_color(CheckState::Failed, 1.0, &tk), tk.status_waiting);
        assert_eq!(
            segment_color(CheckState::CouldntRun, 1.0, &tk).a,
            tk.status_waiting.a * 0.45
        );
        assert_eq!(segment_color(CheckState::Skipped, 1.0, &tk).a, tk.status_done.a * 0.45);
    }

    #[test]
    fn ticket_020_names_the_rails_it_has_been_through() {
        let names = |id: &str| {
            Some(
                match id {
                    "c" => "Code",
                    "r" => "Review",
                    _ => "Release",
                }
                .to_owned(),
            )
        };
        let moved = BoardTicket {
            passed: vec!["c".into(), "r".into()],
            ..ticket("t", 1, "s")
        };
        assert_eq!(been_through(&moved, &names).as_deref(), Some("Code → Review → Release"));
        let done_here = BoardTicket {
            passed: vec!["c".into()],
            ..ticket("t", 1, "c")
        };
        assert_eq!(been_through(&done_here, &names), None);
        assert_eq!(pr_label("https://github.com/o/r/pull/93"), "#93");
    }
}
