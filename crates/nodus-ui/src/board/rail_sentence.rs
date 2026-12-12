//! A rail's sentence (spec 23 RAIL-187…RAIL-189), the board's side of it:
//! the words the app writes from the rail's settings and links
//! (`rails::text::sentence`), wrapped between words in its empty lane, the
//! part the pointer is on, and the menu each part opens, which changes
//! that setting where it is. The lane draws it in `cards/rail.rs`; the
//! header's tooltip says it once the rail has tickets.

use std::collections::HashMap;
use std::time::Instant;

use gpui::{Context, WeakEntity, Window, point, px};
use nodus_board::rails::setup::{is_set_up, rail_at_work};
use nodus_board::rails::text::{self, Bit, End, Part};
use nodus_domain::{BoardRail, BoardSnapshot, SessionKind, Transfer};

use super::canvas::BoardCanvas;
use super::cards::ticket::ellipsized;
use crate::components::context_menu::{self, MenuItem};
use crate::components::icon::Icon;

/// RAIL-187: the sentence's words in the lane, 13/18.
pub const SIZE: f32 = 13.0;
pub const LINE_H: f64 = 18.0;
/// RAIL-189: a part's dotted underline, under its baseline.
pub const UNDERLINE_GAP: f32 = 2.0;
/// RAIL-177: how long after the run before it each run of the sentence
/// starts easing in, once a draft set the rail up.
pub const EASE_STAGGER_MS: f64 = 60.0;
/// RAIL-177: how long the words take to ease in, at most, after the last
/// run starts (`ai::letters_at`'s stagger and its 460 ms).
const EASE_MS: f64 = 1000.0;
/// RAIL-187: the header's tooltip, at most this wide.
pub const TOOLTIP_W: f32 = 300.0;

/// A part as last drawn, for the driver: its rail, the bit it's from,
/// what it says and what it is, and its box in window points.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PartBox {
    pub rail: String,
    pub bit: usize,
    pub text: String,
    pub part: Part,
    pub at: (f32, f32, f32, f32),
}

/// What the canvas keeps for the rails' sentences.
#[derive(Default)]
pub(crate) struct Sentences {
    /// RAIL-189: the part the pointer is on: its rail, its bit, and the
    /// line of the run it's over (a part may wrap onto two).
    pub hover: Option<(String, usize, usize)>,
    /// Each part as last drawn.
    pub boxes: Vec<PartBox>,
    /// RAIL-177: rails a draft just set up, whose words ease in, since when.
    pub easing: HashMap<String, Instant>,
}

impl Sentences {
    /// RAIL-177: how long ago a rail's words started easing in, while they
    /// still are (`runs` of them); none once they're all in.
    pub fn easing(&mut self, rail: &str, runs: usize, now: Instant) -> Option<f64> {
        let since = *self.easing.get(rail)?;
        let elapsed = now.saturating_duration_since(since).as_secs_f64() * 1000.0;
        if elapsed > runs as f64 * EASE_STAGGER_MS + EASE_MS {
            self.easing.remove(rail);
            return None;
        }
        Some(elapsed)
    }
}

/// RAIL-187: a run of the sentence's words on one line: the bit they're
/// from, the words, and where it starts across the line and how wide it
/// is, in board units.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub bit: usize,
    pub text: String,
    pub x: f64,
    pub w: f64,
}

/// Words of a bit, or of bits that meet with no space between them.
type Piece = (usize, String);

/// A sentence's words: each its pieces, and the bit of the space before
/// it (the bit the space was written in).
fn words(bits: &[Bit]) -> Vec<(Option<usize>, Vec<Piece>)> {
    let mut out: Vec<(Option<usize>, Vec<Piece>)> = Vec::new();
    let mut gap: Option<usize> = None;
    let mut open = false;
    for (i, bit) in bits.iter().enumerate() {
        let mut rest = bit.text.as_str();
        while let Some(first) = rest.chars().next() {
            let space = first.is_whitespace();
            let end = rest.find(|c: char| c.is_whitespace() != space).unwrap_or(rest.len());
            let (chunk, after) = rest.split_at(end);
            rest = after;
            if space {
                if !out.is_empty() {
                    gap = gap.or(Some(i));
                }
                open = false;
            } else if open {
                if let Some((_, pieces)) = out.last_mut() {
                    pieces.push((i, chunk.to_owned()));
                }
            } else {
                out.push((gap.take(), vec![(i, chunk.to_owned())]));
                open = true;
            }
        }
    }
    out
}

/// The pieces of a line cut as `cut` (their words cut with `…`) has them.
fn cut_to(pieces: &[Piece], cut: &str) -> Vec<Piece> {
    let kept = cut.strip_suffix('…').unwrap_or(cut);
    let mut left = kept.chars().count();
    let mut out: Vec<Piece> = Vec::new();
    for (bit, words) in pieces {
        if left == 0 {
            break;
        }
        let take: String = words.chars().take(left).collect();
        left -= take.chars().count();
        out.push((*bit, take));
    }
    match out.last_mut() {
        Some((_, last)) => last.push('…'),
        None => out.push((pieces.first().map_or(0, |p| p.0), "…".to_owned())),
    }
    out
}

/// A line's pieces as runs, one a bit, each placed after the last.
fn runs(pieces: Vec<Piece>, measure: &dyn Fn(&str) -> f64) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for (bit, words) in pieces {
        match out.last_mut() {
            Some(run) if run.bit == bit => run.text.push_str(&words),
            _ => out.push(Run {
                bit,
                text: words,
                x: 0.0,
                w: 0.0,
            }),
        }
    }
    let mut x = 0.0;
    for run in &mut out {
        run.x = x;
        run.w = measure(&run.text);
        x += run.w;
    }
    out
}

/// RAIL-187: a sentence's bits wrapped `width` wide between words, in at
/// most `max` lines, each line its runs. Lines that don't fit are cut, the
/// last kept one with `…`; a word wider than a line is cut with `…` too.
/// `measure` says how wide words are.
pub fn lines(bits: &[Bit], width: f64, max: usize, measure: &dyn Fn(&str) -> f64) -> Vec<Vec<Run>> {
    let words = words(bits);
    if max == 0 || words.is_empty() {
        return Vec::new();
    }
    let space = measure(" ");
    let wide = |pieces: &[Piece]| pieces.iter().map(|(_, w)| measure(w)).sum::<f64>();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0;
    for (k, (_, pieces)) in words.iter().enumerate() {
        let w = wide(pieces);
        match rows.last_mut() {
            Some(row) if used + space + w <= width => {
                row.push(k);
                used += space + w;
            }
            _ => {
                rows.push(vec![k]);
                used = w;
            }
        }
    }
    let cut = rows.len() > max;
    if cut {
        let rest: Vec<usize> = rows.drain(max..).flatten().collect();
        rows[max - 1].extend(rest);
    }
    let last = rows.len() - 1;
    rows.iter()
        .enumerate()
        .map(|(r, row)| {
            let mut pieces: Vec<Piece> = Vec::new();
            for (j, &k) in row.iter().enumerate() {
                let (gap, word) = &words[k];
                if j > 0 {
                    pieces.push((gap.unwrap_or(word[0].0), " ".to_owned()));
                }
                pieces.extend(word.iter().cloned());
            }
            let said: String = pieces.iter().map(|(_, w)| w.as_str()).collect();
            if (cut && r == last) || measure(&said) > width {
                pieces = cut_to(&pieces, &ellipsized(&said, width, measure));
            }
            runs(pieces, measure)
        })
        .collect()
}

/// RAIL-187, RAIL-188: a rail's sentence on this board: its links' other
/// ends are rails by name, Claude cards on the board by title (not a
/// terminal or an archived one, RAIL-105) and free notes by their words
/// (RAIL-106). 28 CHECK-134: without `checks`, a server's board says
/// nothing of a rail's checks.
pub(crate) fn rail_sentence(board: &BoardSnapshot, rail: &BoardRail, checks: bool) -> Vec<Bit> {
    let unchecked;
    let rail = if checks || rail.checks.is_none() {
        rail
    } else {
        unchecked = BoardRail {
            checks: None,
            ..rail.clone()
        };
        &unchecked
    };
    text::sentence(rail, &board.links, |id| {
        if let Some(r) = board.rails.iter().find(|r| r.id == id) {
            return Some(End::Rail(r.name.clone()));
        }
        if let Some(card) = board.cards.iter().find(|c| c.node.session_id == id) {
            return (!card.node.archived && card.node.kind != Some(SessionKind::Terminal))
                .then(|| End::Card(crate::format::card_title(Some(card))));
        }
        board
            .notes
            .iter()
            .find(|n| n.id == id && n.session_id.as_deref().is_none_or(str::is_empty))
            .map(|n| End::Note(n.text.clone()))
    })
}

/// RAIL-189: a part's kind, as the driver says it.
pub fn part_name(part: &Part) -> &'static str {
    match part {
        Part::Who => "who",
        Part::Pace => "pace",
        Part::Does => "does",
        Part::Order => "order",
        Part::Rail { .. } => "rail",
        Part::Told { .. } => "told",
        Part::Checks => "checks",
    }
}

impl BoardCanvas {
    /// RAIL-189: the pointer came onto a run of a part, or left it: the
    /// whole part takes the accent while it's on any of its runs.
    pub(crate) fn sentence_hovered(
        &mut self,
        rail: &str,
        bit: usize,
        line: usize,
        hovered: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let key = (rail.to_owned(), bit, line);
        let hover = &mut self.rails.sentence.hover;
        if hovered && hover.as_ref() != Some(&key) {
            *hover = Some(key);
            cx.notify();
        } else if !hovered && hover.as_ref() == Some(&key) {
            *hover = None;
            cx.notify();
        }
    }

    /// RAIL-189: a press on a part opens its menu under it (over it when
    /// there's no room under it), `at` being the run pressed, in the
    /// rail's units: who works the tickets and the pace RAIL-023's menu,
    /// the job RAIL-031's dialog, the order the brain's rows, an arrow to
    /// a rail `Moves`, `Copies` and `Remove arrow`, one to a card or a
    /// note `Remove arrow`; 28 CHECK-105: its checks the checks menu.
    pub(crate) fn open_sentence_menu(
        &mut self,
        rail_id: &str,
        part: &Part,
        at: (f64, f64, f64, f64),
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.rails_locked() {
            return;
        }
        let Some(rail) = self.rail(rail_id).cloned() else {
            return;
        };
        let me = cx.entity().downgrade();
        if *part == Part::Checks {
            let anchor = super::rail_checks::Anchor::Part(at.0, at.1, at.3);
            self.open_checks_menu(rail_id, anchor, cx);
            return;
        }
        let items = match part {
            Part::Who | Part::Pace => self.pace_items(rail_id, &me),
            Part::Does => {
                self.rails.job = Some(rail.id);
                cx.notify();
                return;
            }
            Part::Order => Self::brain_items(&rail, &me),
            Part::Rail { link } => self.arrow_items(link, true, &me),
            Part::Told { link } => self.arrow_items(link, false, &me),
            Part::Checks => Vec::new(),
        };
        let Some(node) = self.node(rail_id) else { return };
        if items.is_empty() {
            return;
        }
        let vp = self.viewport;
        let (ox, oy) = (f64::from(self.bounds.origin.x), f64::from(self.bounds.origin.y));
        let left = ox + vp.x + (node.position.x + at.0) * vp.zoom;
        let top = oy + vp.y + (node.position.y + at.1) * vp.zoom;
        let bottom = top + at.3 * vp.zoom;
        let tall = f64::from(context_menu::menu_height(&items));
        let room = f64::from(window.viewport_size().height) - 8.0;
        let y = if bottom + 4.0 + tall > room && top - 4.0 - tall >= 8.0 {
            top - 4.0 - tall
        } else {
            bottom + 4.0
        };
        self.open_menu(point(px(left as f32), px(y as f32)), items, cx);
    }

    /// RAIL-189: an arrow's menu from a rail's sentence: for one between
    /// rails, `Moves` and `Copies` with `✓` as the current one's hint (the
    /// chip's switch, RAIL-102) and a separator; then `Remove arrow`, which
    /// deletes the link as ⌫ on a selected link does (LINK-013).
    fn arrow_items(&self, link_id: &str, between_rails: bool, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let Some(link) = self
            .board
            .as_ref()
            .and_then(|b| b.links.iter().find(|l| l.id == link_id))
        else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if between_rails {
            let now = link.transfer.unwrap_or(Transfer::Move);
            for (transfer, label) in [(Transfer::Move, "Moves"), (Transfer::Copy, "Copies")] {
                let (me, id) = (me.clone(), link_id.to_owned());
                items.push(MenuItem::Item {
                    label: label.into(),
                    icon: None,
                    hint: (now == transfer).then(|| "✓".into()),
                    danger: false,
                    disabled: false,
                    on_select: std::rc::Rc::new(move |_, cx| {
                        if let Some(canvas) = me.upgrade() {
                            canvas.update(cx, |c, cx| c.set_transfer(&id, transfer, crate::usage::Via::Menu, cx));
                        }
                    }),
                });
            }
            items.push(MenuItem::Separator);
        }
        let (me, id) = (me.clone(), link_id.to_owned());
        items.push(MenuItem::item("Remove arrow", Icon::Trash2, move |_, cx| {
            if let Some(canvas) = me.upgrade() {
                canvas.update(cx, |c, cx| c.delete_link(&id, cx));
            }
        }));
        items
    }

    /// The driver's `rails-ui` sentences (automation.rs): each rail's
    /// sentence, where it shows (`lane`, `tooltip`, or `none` while its
    /// lane asks), and its parts as last drawn in the lane.
    pub(crate) fn sentences_report(&self) -> Vec<serde_json::Value> {
        use serde_json::json;
        let Some(board) = self.board.as_ref() else {
            return Vec::new();
        };
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        board
            .rails
            .iter()
            .map(|r| {
                let busy = rail_at_work(board, r) || self.rails.chips_on(&r.id, &on_board).next().is_some();
                let shows = match (busy, is_set_up(r)) {
                    (true, _) => "tooltip",
                    (false, true) => "lane",
                    (false, false) => "none",
                };
                let parts: Vec<serde_json::Value> = self
                    .rails
                    .sentence
                    .boxes
                    .iter()
                    .filter(|b| b.rail == r.id)
                    .map(|b| {
                        let link = match &b.part {
                            Part::Rail { link } | Part::Told { link } => Some(link.clone()),
                            _ => None,
                        };
                        let (x, y, w, h) = b.at;
                        json!({ "part": part_name(&b.part), "bit": b.bit, "text": b.text, "link": link, "x": x, "y": y, "w": w, "h": h })
                    })
                    .collect();
                let hovered = self
                    .rails
                    .sentence
                    .hover
                    .as_ref()
                    .filter(|h| h.0 == r.id)
                    .map(|h| h.1);
                json!({
                    "rail": r.id,
                    "name": r.name,
                    "text": text::plain(&rail_sentence(board, r, !self.checks_off)),
                    "shows": shows,
                    "hovered": hovered,
                    "parts": parts,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character 7 wide, a space 3.
    fn measure(text: &str) -> f64 {
        text.chars().map(|c| if c == ' ' { 3.0 } else { 7.0 }).sum()
    }

    fn bits(parts: &[(&str, bool)]) -> Vec<Bit> {
        parts
            .iter()
            .map(|(text, part)| Bit {
                text: (*text).to_owned(),
                part: part.then_some(Part::Who),
            })
            .collect()
    }

    fn said(lines: &[Vec<Run>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|r| r.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn rail_187_wraps_between_words_keeping_parts_whole_on_a_line() {
        let b = bits(&[
            ("Tickets come from ", false),
            ("Building", true),
            (". Then they stay.", false),
        ]);
        // "Tickets come from" is 15 letters and 2 spaces: 111 of the 120.
        let got = lines(&b, 120.0, 8, &measure);
        assert_eq!(said(&got), vec!["Tickets come from", "Building. Then", "they stay."]);
        // The part and the full stop after it touch: no break between them.
        assert_eq!(
            got[1][0],
            Run {
                bit: 1,
                text: "Building".into(),
                x: 0.0,
                w: 56.0
            }
        );
        assert_eq!(got[1][1].text, ". Then");
        assert_eq!(got[1][1].x, 56.0);
        // The space before a part is the plain words', so it isn't underlined.
        let wide = lines(&b, 1000.0, 8, &measure);
        assert_eq!(wide[0].iter().map(|r| r.bit).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(wide[0][0].text, "Tickets come from ");
    }

    #[test]
    fn rail_187_a_part_may_wrap_onto_the_next_line_in_runs() {
        let b = bits(&[("A fresh session", true), (" reviews it.", false)]);
        let got = lines(&b, 60.0, 8, &measure);
        assert_eq!(said(&got), vec!["A fresh", "session", "reviews", "it."]);
        assert_eq!((got[0][0].bit, got[1][0].bit), (0, 0));
        assert_eq!(got[2][0].bit, 1);
    }

    #[test]
    fn rail_187_lines_that_dont_fit_are_cut_the_last_with_an_ellipsis() {
        let b = bits(&[("one two three four five six", false)]);
        let got = lines(&b, 60.0, 2, &measure);
        assert_eq!(got.len(), 2);
        let last: String = got[1].iter().map(|r| r.text.as_str()).collect();
        assert!(last.ends_with('…'), "{last}");
        assert!(measure(&last) <= 60.0, "{last}");
        assert!(last.starts_with("three"), "{last}");
        // No room for a line: nothing.
        assert!(lines(&b, 60.0, 0, &measure).is_empty());
        // A word wider than the line is cut on its own line.
        let long = bits(&[("Averyveryverylongrailname goes", false)]);
        let cut = lines(&long, 70.0, 8, &measure);
        assert!(cut[0][0].text.ends_with('…'));
        assert!(measure(&cut[0][0].text) <= 70.0);
    }

    #[test]
    fn rail_187_the_cut_keeps_each_runs_part() {
        let b = bits(&[("Then they move to ", false), ("Release", true), (".", false)]);
        let got = lines(&b, 150.0, 1, &measure);
        assert_eq!(got.len(), 1);
        let line = &got[0];
        assert_eq!(line[0].bit, 0);
        assert!(line.last().unwrap().text.ends_with('…'));
    }
}
