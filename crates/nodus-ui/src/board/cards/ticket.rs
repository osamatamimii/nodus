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
use nodus_domain::{
    BoardTicket, CardPr, CheckState, CreatedBy, PrChecks, PrState, SessionStatus, SessionStep, TicketSourceKind,
    TicketStatus, js,
};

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
/// RAIL-200: a working chip's body under its title: 4, the live step, 2,
/// the PR line, each line 14 tall.
const LIVE_UNDER: f32 = 4.0 + 14.0 + 2.0 + 14.0;
/// RAIL-200: the live step's and the PR line's size, and the time's.
const LIVE_SIZE: f32 = 11.0;
const TIME_SIZE: f32 = 10.0;
/// RAIL-200: a PR line's mark, and the room between its pull requests.
const PR_MARK: f32 = 6.0;
const PR_GAP: f32 = 8.0;
/// RAIL-207: how far a new live step rises as it fades in.
pub const STEP_RISE: f32 = 3.0;
/// RAIL-202: the edge light: how much of the edge it covers, its alpha at
/// its middle, and one lap.
const LIGHT_SHARE: f32 = 0.25;
const LIGHT_ALPHA: f32 = 0.3;
pub const LIGHT_LAP: Duration = Duration::from_secs(5);
/// RAIL-202: under this zoom a working chip has no edge light.
pub const LIGHT_ZOOM: f32 = 0.5;
/// The chip's corners (RAIL-044).
const CHIP_RADIUS: f32 = 8.0;

/// RAIL-044: the title's room in a chip `w` wide: 8 in from the
/// perforation and the right edge.
fn title_w(w: f32) -> f32 {
    w - STUB_W - 16.0
}

/// How wide a text is drawn in the UI font, `size` units big: in board
/// units, the same at any zoom.
pub fn measurer(window: &Window, size: f32, weight: FontWeight, tabular: bool) -> impl Fn(&str) -> f64 + use<> {
    measurer_in(window, fonts::UI, size, weight, tabular)
}

/// How wide a text is drawn in `family`, `size` units big, in board units.
pub fn measurer_in(
    window: &Window,
    family: &'static str,
    size: f32,
    weight: FontWeight,
    tabular: bool,
) -> impl Fn(&str) -> f64 + use<> {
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
            ..gpui::font(family)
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

/// RAIL-200…RAIL-202: what a working chip, or one that needs the user,
/// shows besides its title, as drawn this frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Live {
    /// How long it has been working: `12m`, `1h 4m`.
    pub time: String,
    /// Its live step (RAIL-200), or its reason while it needs the user
    /// (RAIL-201); empty with none yet.
    pub step: String,
    /// The step is its reason, in `status_waiting` and the UI font.
    pub waiting: bool,
    /// RAIL-207: 0…1 through the step's fade in, eased; 1 at rest.
    pub step_in: f32,
    /// Its PR line's pull requests.
    pub prs: Vec<PrMark>,
    /// RAIL-202: where its edge light is round its lap (0…1); None for
    /// none.
    pub light: Option<f32>,
}

/// RAIL-200: a pull request on a working chip's PR line: `#211`, and how
/// its checks went while it's open (None: no mark).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrMark {
    pub label: String,
    pub checks: Option<PrChecks>,
}

/// RAIL-200: how long a ticket has been working, `ms` of it: `<1m`,
/// `12m`, `1h`, `1h 4m`, and over a day `2d 3h`.
pub fn working_time(ms: f64) -> String {
    let minutes = (ms.max(0.0) / 60_000.0).floor() as u64;
    let (days, hours, mins) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, minutes / 60, mins) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, _, _) if hours == 0 => format!("{d}d"),
        (d, _, _) => format!("{d}d {hours}h"),
    }
}

/// RAIL-207: how long until a working time says something new: the rest
/// of its minute.
pub fn next_minute(ms: f64) -> Duration {
    let into = ms.max(0.0) % 60_000.0;
    Duration::from_millis((60_000.0 - into).ceil() as u64)
}

/// RAIL-200: a session's step as a chip's live step says it, on one line:
/// the tool and what it acted on (`Read ticket.rs`), or what it said.
pub fn live_step(step: &SessionStep) -> String {
    let words = |s: &str| js::collapse_spaces(js::trim(s));
    let activity = step.activity.as_deref().map(words).filter(|a| !a.is_empty());
    match (step.tool.as_deref().map(words).filter(|t| !t.is_empty()), activity) {
        (Some(tool), Some(what)) => format!("{tool} {what}"),
        (Some(tool), None) => tool,
        (None, Some(what)) => what,
        (None, None) => String::new(),
    }
}

/// RAIL-200: a working chip's PR line: the pull requests its session's card
/// has (19 DRAWER-010), each with its checks while it's open, else the
/// ticket's own (`results.prs`), with no marks. Each once.
pub fn pr_marks(card: &[CardPr], results: &[String]) -> Vec<PrMark> {
    let mut marks: Vec<PrMark> = if card.is_empty() {
        results
            .iter()
            .map(|url| PrMark {
                label: pr_label(url),
                checks: None,
            })
            .collect()
    } else {
        card.iter()
            .map(|pr| PrMark {
                label: format!("#{}", pr.number),
                checks: pr.checks.filter(|_| pr.state == Some(PrState::Open)),
            })
            .collect()
    };
    let mut seen = std::collections::HashSet::new();
    marks.retain(|m| seen.insert(m.label.clone()));
    marks
}

/// RAIL-044: a ticket's chip, at the top-left of its slot.
pub fn chip(ticket: &BoardTicket, look: ChipLook, z: f32, t: &Tokens, window: &mut Window, cx: &mut App) -> Div {
    rail_chip(ticket, look, &[], None, z, t, window, cx)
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

/// RAIL-044, RAIL-198, RAIL-200…RAIL-202: a ticket's chip on its rail: a
/// waiting one with unmet needs has its title on one line over its
/// `after` tag; a working one (84 tall) has its time in its stub, and its
/// title, live step and PR line centred down its body, with its edge light
/// running round it.
#[allow(clippy::too_many_arguments)]
pub fn rail_chip(
    ticket: &BoardTicket,
    look: ChipLook,
    after: &[Need],
    live: Option<&Live>,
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
    // RAIL-200: a working one's title, live step and PR line, centred down
    // its body; the lines stay, empty, while there's nothing to say.
    let live = live.filter(|_| working);
    let (body_top, body_h) = if working {
        let h = 16.0 * title.len() as f32 + LIVE_UNDER;
        (((ch - h) / 2.0).max(0.0), h)
    } else {
        (0.0, ch)
    };
    let under = live.map(|l| (step_line(l, t), pr_line(&l.prs, room, t, window)));
    // RAIL-202: its edge light, while it isn't folding.
    let light = live.and_then(|l| l.light).filter(|_| e == 0.0);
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
        .children(light.map(|phase| edge_light(phase, (fw, fh), t.status_working, z)))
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
            // RAIL-200: how long it has been working, under its number.
            .children(live.map(|l| {
                div()
                    .absolute()
                    .left_0()
                    .top(fu(36.))
                    .w(fu(STUB_W))
                    .h(fu(12.))
                    .flex()
                    .justify_center()
                    .text_size(fu(TIME_SIZE))
                    .line_height(fu(12.))
                    .font_features(fonts::tabular())
                    .text_color(t.text_tertiary)
                    .whitespace_nowrap()
                    .opacity(rest)
                    .child(l.time.clone())
            }))
            .child(
                div()
                    .absolute()
                    .left(fu(STUB_W + 8.0))
                    .top(fu(body_top))
                    .w(fu(room))
                    .h(fu(body_h))
                    .flex()
                    .flex_col()
                    .when(!working, Styled::justify_center)
                    .when(!working, |d| d.gap(fu(2.)))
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
                    .children(tag)
                    .when_some(under, |d, (step, prs)| d.child(step.mt(fu(4.))).child(prs.mt(fu(2.)))),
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

/// RAIL-200, RAIL-201: a working chip's live step, one line: 11/14 mono
/// `text_secondary`, or its reason in `status_waiting` and the chip's own
/// font, cut with `…`. A new one fades in, rising (RAIL-207). One element,
/// cut as it's laid out: there are many of these on a busy board.
fn step_line(live: &Live, t: &Tokens) -> Div {
    let rise = STEP_RISE * (1.0 - live.step_in);
    div()
        .relative()
        .top(fu(rise))
        .w_full()
        .h(fu(14.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .font_family(if live.waiting { fonts::UI } else { fonts::mono() })
        .text_size(fu(LIVE_SIZE))
        .line_height(fu(14.))
        .font_weight(FontWeight::NORMAL)
        .text_color(if live.waiting {
            t.status_waiting
        } else {
            t.text_secondary
        })
        .when(live.step_in < 1.0, |d| d.opacity(live.step_in))
        .child(live.step.clone())
}

/// RAIL-200: a PR line's mark for a pull request's checks: a dot in
/// `text_tertiary` once they passed, in `status_waiting` once one failed,
/// and a hollow ring while they run.
fn pr_mark(checks: PrChecks, t: &Tokens) -> Div {
    let dot = div().flex_none().size(fu(PR_MARK)).rounded_full();
    match checks {
        PrChecks::Passed => dot.bg(t.text_tertiary),
        PrChecks::Failed => dot.bg(t.status_waiting),
        PrChecks::Pending => dot.border(fu(1.25)).border_color(t.text_tertiary),
    }
}

/// RAIL-200: how many of a PR line's pull requests fit `width`, the rest
/// cut with `…`: each its number, and its mark 3 after it, 8 apart.
fn prs_shown(prs: &[PrMark], width: f32, window: &Window) -> usize {
    // One always fits: the line clips what doesn't.
    if prs.len() < 2 {
        return prs.len();
    }
    let measure = measurer(window, LIVE_SIZE, FontWeight::NORMAL, true);
    let ellipsis = measure("…") as f32;
    let each = |pr: &PrMark| measure(&pr.label) as f32 + if pr.checks.is_some() { 3.0 + PR_MARK } else { 0.0 };
    let mut used = 0.0;
    let mut shown = 0;
    for (i, pr) in prs.iter().enumerate() {
        let gap = if i == 0 { 0.0 } else { PR_GAP };
        let room = if i + 1 == prs.len() {
            width
        } else {
            width - PR_GAP - ellipsis
        };
        if used + gap + each(pr) > room {
            break;
        }
        used += gap + each(pr);
        shown += 1;
    }
    shown
}

/// RAIL-200: a working chip's PR line, `width` wide: `#211 ● #212`, 11/14
/// tabular `text_tertiary`, as many as fit, then `…`.
fn pr_line(prs: &[PrMark], width: f32, t: &Tokens, window: &Window) -> Div {
    let shown = prs_shown(prs, width, window);
    let mut line = div()
        .w_full()
        .h(fu(14.))
        .flex()
        .items_center()
        .gap(fu(3.))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(fu(LIVE_SIZE))
        .line_height(fu(14.))
        .font_weight(FontWeight::NORMAL)
        .font_features(fonts::tabular())
        .text_color(t.text_tertiary);
    // Each number, then its mark; 8 between one pull request and the next.
    for (i, pr) in prs.iter().take(shown).enumerate() {
        line = if i == 0 {
            line.child(pr.label.clone())
        } else {
            line.child(div().ml(fu(PR_GAP - 3.0)).child(pr.label.clone()))
        };
        line = line.children(pr.checks.map(|c| pr_mark(c, t)));
    }
    line.when(shown < prs.len(), |d| d.child(div().ml(fu(PR_GAP - 3.0)).child("…")))
}

/// RAIL-202: the edge light over a working chip's frame, `w`×`h` units:
/// an arc a quarter of the way round its edge at `phase` of its lap, 1 unit
/// wide, in `color` at 30% at its middle, fading in to it and out again.
/// Two paths, each half filled with a gradient along it.
fn edge_light(phase: f32, (w, h): (f32, f32), color: Rgba, z: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // Points along each half, close enough to round a corner.
            const EACH: usize = 12;
            let width = z;
            let inset = px(width / 2.0);
            let mid = gpui::Bounds::from_corners(
                point(bounds.origin.x + inset, bounds.origin.y + inset),
                point(bounds.right() - inset, bounds.bottom() - inset),
            );
            let r = CHIP_RADIUS * z - width / 2.0;
            let at = |u: f32| crate::theme::ai::outline(mid, r, phase + LIGHT_SHARE * u);
            let (clear, peak) = (fade(color, 0.0), fade(color, LIGHT_ALPHA));
            for (u0, from, to) in [(0.0, clear, peak), (0.5, peak, clear)] {
                let mut path = PathBuilder::stroke(px(width));
                let start = at(u0);
                path.move_to(start);
                for k in 1..=EACH {
                    path.line_to(at(u0 + 0.5 * k as f32 / EACH as f32));
                }
                // The gradient runs from the half's start to its end, as a
                // CSS angle: clockwise from up.
                let end = at(u0 + 0.5);
                let (dx, dy) = (f32::from(end.x - start.x), f32::from(end.y - start.y));
                let angle = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
                if let Ok(path) = path.build() {
                    window.paint_path(
                        path,
                        gpui::linear_gradient(
                            angle,
                            gpui::linear_color_stop(from, 0.0),
                            gpui::linear_color_stop(to, 1.0),
                        ),
                    );
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w(fu(w))
    .h(fu(h))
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
    fn rail_200_says_how_long_a_ticket_has_been_working() {
        let min = 60_000.0;
        assert_eq!(working_time(0.0), "<1m");
        assert_eq!(working_time(59_999.0), "<1m");
        assert_eq!(working_time(-5.0), "<1m", "a clock behind its stamp");
        assert_eq!(working_time(min), "1m");
        assert_eq!(working_time(12.0 * min + 30_000.0), "12m");
        assert_eq!(working_time(60.0 * min), "1h");
        assert_eq!(working_time(64.0 * min), "1h 4m");
        assert_eq!(working_time(23.0 * 60.0 * min + 59.0 * min), "23h 59m");
        assert_eq!(working_time(24.0 * 60.0 * min), "1d");
        assert_eq!(working_time(51.0 * 60.0 * min + 20.0 * min), "2d 3h");
        // It ticks over at the next whole minute.
        assert_eq!(next_minute(0.0), Duration::from_secs(60));
        assert_eq!(next_minute(12.0 * min + 45_000.0), Duration::from_secs(15));
    }

    #[test]
    fn rail_200_a_live_step_is_the_tool_and_what_it_acted_on() {
        let step = |tool: Option<&str>, activity: Option<&str>| SessionStep {
            tool: tool.map(str::to_owned),
            activity: activity.map(str::to_owned),
        };
        assert_eq!(live_step(&step(Some("Read"), Some("ticket.rs"))), "Read ticket.rs");
        assert_eq!(
            live_step(&step(Some("Bash"), Some("cargo test \\\n  -p nodus-ui\n"))),
            "Bash cargo test \\ -p nodus-ui",
            "one line"
        );
        assert_eq!(live_step(&step(Some("TaskList"), None)), "TaskList");
        assert_eq!(live_step(&step(Some("Grep"), Some("  "))), "Grep");
        assert_eq!(live_step(&step(None, Some("The chip is alive."))), "The chip is alive.");
        assert_eq!(live_step(&step(None, None)), "");
    }

    #[test]
    fn rail_200_the_pr_line_has_the_cards_pull_requests_else_the_tickets() {
        let pr = |number: u64, state: Option<PrState>, checks: Option<PrChecks>| CardPr {
            checks,
            state,
            ..CardPr::found(&format!("https://github.com/acme/shop/pull/{number}")).unwrap()
        };
        let mark = |label: &str, checks: Option<PrChecks>| PrMark {
            label: label.into(),
            checks,
        };
        let results = ["https://github.com/acme/shop/pull/90".to_owned()];
        // Its session's card's, each with its checks while it's open.
        let card = [
            pr(211, Some(PrState::Open), Some(PrChecks::Passed)),
            pr(212, Some(PrState::Open), Some(PrChecks::Failed)),
            pr(213, Some(PrState::Draft), Some(PrChecks::Pending)),
            pr(214, Some(PrState::Merged), Some(PrChecks::Passed)),
            pr(215, None, None),
            pr(211, Some(PrState::Open), Some(PrChecks::Passed)),
        ];
        assert_eq!(
            pr_marks(&card, &results),
            [
                mark("#211", Some(PrChecks::Passed)),
                mark("#212", Some(PrChecks::Failed)),
                mark("#213", None),
                mark("#214", None),
                mark("#215", None),
            ]
        );
        assert_eq!(
            pr_marks(&[pr(7, Some(PrState::Open), Some(PrChecks::Pending))], &[]),
            [mark("#7", Some(PrChecks::Pending))],
            "running, a hollow ring"
        );
        // With none on the card, the ticket's own, with no marks.
        assert_eq!(pr_marks(&[], &results), [mark("#90", None)]);
        assert!(pr_marks(&[], &[]).is_empty(), "the line is empty");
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
