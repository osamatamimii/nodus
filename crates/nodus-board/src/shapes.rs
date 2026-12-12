//! Shapes and links on the board: boxes, ellipses, diamonds, words and
//! pictures, and the arrows between them and the cards, notes and views.
//! Added after 0.9.4. What the window or a session's board tools send is
//! checked here before it's kept.
//!
//! The functions work on a board in hand; whoever calls them holds the store
//! and saves it (`Store::update` does).

use nodus_domain::js;
use nodus_domain::{BoardLink, BoardShape, LinkEnd, LinkLabel, LinkStyle, Rect, ShapeKind};
use nodus_store::BoardState;
use serde_json::Map;

use crate::cards::set;
use crate::geometry::{GAP, Point, Size, card_size, dock_rect, find_free_spot, find_spot_beside, note_size, view_size};
use crate::notes::{obstacles, rightmost_card};
use crate::routes::{self, Side};

/// The smallest and largest a shape is, in board units.
pub const SHAPE_MIN: f64 = 16.0;
pub const SHAPE_MAX: f64 = 4000.0;
/// How round a rectangle's corners are, in board units (SHAPE-013).
pub const SHAPE_CORNER: f64 = 6.0;
/// How much text a shape keeps, in UTF-16 units.
pub const SHAPE_MAX_TEXT: usize = 2000;
/// How much text a link's label keeps.
pub const LINK_MAX_LABEL: usize = 200;
/// How many labels a link keeps.
pub const LINK_MAX_LABELS: usize = 12;
/// How near a label comes to a link's ends, as a share of its length.
pub const LABEL_END_ROOM: f64 = 0.05;
/// How many shapes and links a board keeps.
pub const MAX_SHAPES: usize = 2000;
pub const MAX_LINKS: usize = 2000;

/// The longest id kept, as ink's.
const MAX_ID: usize = 64;

fn id_ok(id: &str) -> bool {
    !id.is_empty() && js::utf16_len(id) <= MAX_ID
}

/// `Math.round(n * 10) / 10`.
fn r1(n: f64) -> f64 {
    js::round(n * 10.0) / 10.0
}

/// A picture's file name: a plain name in the images folder, never a path.
pub fn image_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The shape worth keeping, cleaned up; none when it's malformed.
pub fn clean_shape(shape: &BoardShape) -> Option<BoardShape> {
    if !id_ok(&shape.id) {
        return None;
    }
    let numbers = [shape.x, shape.y, shape.w, shape.h];
    if numbers.iter().any(|n| !n.is_finite()) {
        return None;
    }
    let text = match shape.kind {
        ShapeKind::Image => String::new(),
        _ => js::slice_utf16(js::trim_end(&shape.text), 0, SHAPE_MAX_TEXT),
    };
    let image = match shape.kind {
        ShapeKind::Image => Some(shape.image.clone().filter(|n| image_name_ok(n))?),
        _ => None,
    };
    Some(BoardShape {
        id: shape.id.clone(),
        kind: shape.kind,
        x: js::round(shape.x),
        y: js::round(shape.y),
        w: js::round(shape.w.clamp(SHAPE_MIN, SHAPE_MAX)),
        h: js::round(shape.h.clamp(SHAPE_MIN, SHAPE_MAX)),
        color: shape.color,
        text,
        image,
        by: shape.by.clone(),
        created_at: shape.created_at,
        style: shape.style.normalized(),
        extra: Map::new(),
    })
}

fn clean_end(end: &LinkEnd) -> Option<LinkEnd> {
    if !end.x.is_finite() || !end.y.is_finite() {
        return None;
    }
    let node = match end.node.as_deref() {
        Some(id) if !id_ok(id) => return None,
        node => node.map(str::to_owned),
    };
    Some(LinkEnd {
        node,
        x: r1(end.x),
        y: r1(end.y),
    })
}

/// The link worth keeping, cleaned up; none when it's malformed or both of
/// its ends hold the same thing.
pub fn clean_link(link: &BoardLink) -> Option<BoardLink> {
    if !id_ok(&link.id) {
        return None;
    }
    let (from, to) = (clean_end(&link.from)?, clean_end(&link.to)?);
    if from.node.is_some() && from.node == to.node {
        return None;
    }
    let labels = link
        .labels()
        .into_iter()
        .filter(|l| l.at.is_finite())
        .map(|l| LinkLabel {
            text: js::slice_utf16(js::trim(&l.text), 0, LINK_MAX_LABEL),
            at: (js::round(l.at * 1000.0) / 1000.0).clamp(LABEL_END_ROOM, 1.0 - LABEL_END_ROOM),
        })
        .filter(|l| !l.text.is_empty())
        .take(LINK_MAX_LABELS)
        .collect();
    let bare = BoardLink {
        id: link.id.clone(),
        from,
        to,
        color: link.color,
        label: String::new(),
        by: link.by.clone(),
        transfer: link.transfer,
        created_at: link.created_at,
        style: LinkStyle {
            route: link.style.route.filter(|r| *r != nodus_domain::LinkRoute::Curved),
            start_head: link.style.start_head.filter(|h| *h != nodus_domain::LinkHead::None),
            end_head: link.style.end_head.filter(|h| *h != nodus_domain::LinkHead::Arrow),
            dashed: link.style.dashed,
            label_at: None,
            more_labels: Vec::new(),
        },
        extra: Map::new(),
    };
    Some(bare.with_labels(labels))
}

/// Whether something with this id is on the board, archived cards included
/// (their links wait for them to come back). Rails hold links too
/// (RAIL-020), and docs (DOC-023).
pub fn holds(board: &BoardState, id: &str) -> bool {
    board.nodes.contains_key(id)
        || board.notes.contains_key(id)
        || board.views.contains_key(id)
        || board.shapes.contains_key(id)
        || board.rails.contains_key(id)
        || board.docs.contains_key(id)
}

/// Whether both of a link's ends are there to hold it.
pub fn ends_held(board: &BoardState, link: &BoardLink) -> bool {
    [&link.from, &link.to]
        .iter()
        .all(|end| end.node.as_deref().is_none_or(|id| holds(board, id)))
}

/// Drops the links whose ends lost what held them, and keeps the rest's
/// transfers right (RAIL-101).
pub fn prune_links(board: &mut BoardState) {
    let gone: Vec<String> = board
        .links
        .values()
        .filter(|l| !ends_held(board, l))
        .map(|l| l.id.clone())
        .collect();
    for id in gone {
        board.links.shift_remove(&id);
    }
    crate::rails::outputs::settle_transfers(board);
}

/// Keeps these shapes, new or changed: each is cleaned, and one already on
/// the board keeps when it was made and who drew it.
pub fn save_shapes(board: &mut BoardState, shapes: &[BoardShape], now: f64) {
    for shape in shapes {
        let Some(mut clean) = clean_shape(shape) else {
            continue;
        };
        match board.shapes.get(&clean.id) {
            Some(stored) => {
                clean.created_at = stored.created_at;
                clean.by.clone_from(&stored.by);
                clean.extra.clone_from(&stored.extra);
            }
            None => {
                if board.shapes.values().count() >= MAX_SHAPES {
                    continue;
                }
                if !clean.created_at.is_finite() || clean.created_at <= 0.0 {
                    clean.created_at = now;
                }
            }
        }
        board.shapes.insert(clean.id.clone(), clean);
    }
}

/// Takes shapes off the board, and the links they held.
pub fn remove_shapes(board: &mut BoardState, ids: &[String]) {
    for id in ids {
        board.shapes.shift_remove(id);
    }
    prune_links(board);
}

/// Keeps these links, new or changed. One whose ends aren't on the board is
/// left out. A link from a rail to a rail keeps its transfer unless it's
/// given one, settled with the others' (RAIL-101).
pub fn save_links(board: &mut BoardState, links: &[BoardLink], now: f64) {
    for link in links {
        let Some(mut clean) = clean_link(link) else {
            continue;
        };
        if !ends_held(board, &clean) {
            continue;
        }
        match board.links.get(&clean.id) {
            Some(stored) => {
                clean.created_at = stored.created_at;
                clean.by.clone_from(&stored.by);
                clean.transfer = clean.transfer.or(stored.transfer);
                clean.extra.clone_from(&stored.extra);
            }
            None => {
                if board.links.values().count() >= MAX_LINKS {
                    continue;
                }
                if !clean.created_at.is_finite() || clean.created_at <= 0.0 {
                    clean.created_at = now;
                }
            }
        }
        board.links.insert(clean.id.clone(), clean);
    }
    crate::rails::outputs::settle_transfers(board);
}

pub fn remove_links(board: &mut BoardState, ids: &[String]) {
    for id in ids {
        board.links.shift_remove(id);
    }
    crate::rails::outputs::settle_transfers(board);
}

/// Where something on the board is drawn: an active card, a free note, a
/// view, a shape, a rail or a doc. None for anything else (an archived card, a
/// run, a card off the board, a note stuck to a card).
pub fn item_rect(board: &BoardState, id: &str) -> Option<Rect> {
    let rect = |x: f64, y: f64, w: f64, h: f64| Rect { x, y, w, h };
    if let Some(n) = board.nodes.get(id) {
        if n.archived || set(n.run_of.as_deref()) || set(n.view_of.as_deref()) || n.off_board() {
            return None;
        }
        let size = card_size(Some(n));
        return Some(rect(n.x, n.y, size.w, size.h));
    }
    if let Some(n) = board.notes.get(id) {
        if set(n.session_id.as_deref()) {
            return None;
        }
        let size = note_size(n);
        return Some(rect(n.x, n.y, size.w, size.h));
    }
    if let Some(v) = board.views.get(id) {
        let size = view_size(v);
        return Some(rect(v.x, v.y, size.w, size.h));
    }
    if let Some(rail) = board.rails.get(id) {
        return Some(crate::rails::stations::drawn_rect(
            rail,
            &crate::rails::Tickets::new(board.tickets.values()),
        ));
    }
    if let Some(doc) = board.docs.get(id) {
        return Some(doc.rect());
    }
    board.shapes.get(id).map(BoardShape::rect)
}

/// How far a shape's words keep in from its box's edges, in board units.
pub const WORDS_INSET: f64 = 12.0;

/// How far an input/output's top runs right of its bottom.
fn slant(r: Rect) -> f64 {
    22.0_f64.min(r.w * 0.15)
}

/// How far a hexagon's points stand out from its top and bottom.
fn hex_point(r: Rect) -> f64 {
    (r.h * 0.45).min(r.w * 0.2).min(26.0)
}

/// How tall a database's lid is, half of it, in board units.
pub fn lid(r: Rect) -> f64 {
    11.0_f64.min(r.h * 0.14)
}

/// A shape's outline as a closed line, clockwise from the top left, and for
/// a database the front of its lid, a line of its own. The window and a
/// session's picture of the board draw the same outlines.
pub fn outline(kind: ShapeKind, r: Rect) -> (Vec<Point>, Option<Vec<Point>>) {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    let (x, y, w, h) = (r.x, r.y, r.w, r.h);
    let pt = |x: f64, y: f64| Point { x, y };
    let arc = |cx: f64, cy: f64, rx: f64, ry: f64, from: f64, to: f64, steps: usize| {
        (0..=steps).map(move |i| {
            let a = from + (to - from) * i as f64 / steps as f64;
            pt(cx + rx * a.cos(), cy + ry * a.sin())
        })
    };
    match kind {
        ShapeKind::Ellipse => (
            arc(
                x + w / 2.0,
                y + h / 2.0,
                w / 2.0,
                h / 2.0,
                -FRAC_PI_2,
                TAU - FRAC_PI_2,
                72,
            )
            .collect(),
            None,
        ),
        ShapeKind::Diamond => (
            vec![
                pt(x + w / 2.0, y),
                pt(x + w, y + h / 2.0),
                pt(x + w / 2.0, y + h),
                pt(x, y + h / 2.0),
                pt(x + w / 2.0, y),
            ],
            None,
        ),
        ShapeKind::Parallelogram => {
            let k = slant(r);
            (
                vec![
                    pt(x + k, y),
                    pt(x + w, y),
                    pt(x + w - k, y + h),
                    pt(x, y + h),
                    pt(x + k, y),
                ],
                None,
            )
        }
        ShapeKind::Hexagon => {
            let k = hex_point(r);
            (
                vec![
                    pt(x + k, y),
                    pt(x + w - k, y),
                    pt(x + w, y + h / 2.0),
                    pt(x + w - k, y + h),
                    pt(x + k, y + h),
                    pt(x, y + h / 2.0),
                    pt(x + k, y),
                ],
                None,
            )
        }
        ShapeKind::Cylinder => {
            let (ry, rx, cx) = (lid(r), w / 2.0, x + w / 2.0);
            // The back of the lid and its right side, the bottom, back up.
            let mut line: Vec<Point> = arc(cx, y + ry, rx, ry, PI, TAU, 24).collect();
            line.extend(arc(cx, y + h - ry, rx, ry, 0.0, PI, 24));
            line.push(pt(x, y + ry));
            let front = arc(cx, y + ry, rx, ry, PI, 0.0, 24).collect();
            (line, Some(front))
        }
        _ => {
            let rad = SHAPE_CORNER.min(w / 2.0).min(h / 2.0);
            let mut line = vec![pt(x + rad, y), pt(x + w - rad, y)];
            line.extend(arc(x + w - rad, y + rad, rad, rad, -FRAC_PI_2, 0.0, 8).skip(1));
            line.push(pt(x + w, y + h - rad));
            line.extend(arc(x + w - rad, y + h - rad, rad, rad, 0.0, FRAC_PI_2, 8).skip(1));
            line.push(pt(x + rad, y + h));
            line.extend(arc(x + rad, y + h - rad, rad, rad, FRAC_PI_2, PI, 8).skip(1));
            line.push(pt(x, y + rad));
            line.extend(arc(x + rad, y + rad, rad, rad, PI, PI + FRAC_PI_2, 8).skip(1));
            (line, None)
        }
    }
}

/// The box a shape's words fill: its middle, kept in from its edges, and a
/// diamond's middle half.
pub fn words_box(kind: ShapeKind, r: Rect) -> Rect {
    let inset = |l: f64, t: f64, rr: f64, b: f64| Rect {
        x: r.x + l,
        y: r.y + t,
        w: (r.w - l - rr).max(0.0),
        h: (r.h - t - b).max(0.0),
    };
    match kind {
        ShapeKind::Text => r,
        ShapeKind::Diamond => inset(r.w / 4.0, r.h / 4.0, r.w / 4.0, r.h / 4.0),
        ShapeKind::Ellipse => inset(r.w * 0.14, r.h * 0.12, r.w * 0.14, r.h * 0.12),
        ShapeKind::Parallelogram => {
            let k = slant(r) + WORDS_INSET;
            inset(k, WORDS_INSET, k, WORDS_INSET)
        }
        ShapeKind::Hexagon => {
            let k = hex_point(r) + 8.0;
            inset(k, WORDS_INSET, k, WORDS_INSET)
        }
        ShapeKind::Cylinder => {
            let ry = lid(r);
            inset(WORDS_INSET, 2.0 * ry + 6.0, WORDS_INSET, ry + 6.0)
        }
        _ => inset(WORDS_INSET, WORDS_INSET, WORDS_INSET, WORDS_INSET),
    }
}

/// How tall a shape must be for words `words_h` tall to fit in it: shapes
/// grow with their words, never below the height they were given.
pub fn fitted_height(kind: ShapeKind, h: f64, words_h: f64) -> f64 {
    let need = match kind {
        ShapeKind::Text => words_h,
        ShapeKind::Diamond => words_h * 2.0 + 28.0,
        ShapeKind::Ellipse => words_h * 1.45 + 22.0,
        ShapeKind::Cylinder => words_h + 52.0,
        _ => words_h + 2.0 * WORDS_INSET + 4.0,
    };
    h.max(js::round(need))
}

/// How far a shape made from another's edge sits from it, in board units.
pub const EDGE_GAP: f64 = 64.0;

/// Where a shape `w` × `h` made from a side of `from` goes (SHAPE-061):
/// `EDGE_GAP` out from that side and lined up on its middle, else slid
/// along the side, else further out, until it's clear of `obstacles` (16
/// units round each); the first spot when none is.
pub fn place_beside(from: Rect, side: Side, w: f64, h: f64, obstacles: &[Rect]) -> Rect {
    let base = match side {
        Side::Right => Point {
            x: from.x + from.w + EDGE_GAP,
            y: from.y + from.h / 2.0 - h / 2.0,
        },
        Side::Left => Point {
            x: from.x - EDGE_GAP - w,
            y: from.y + from.h / 2.0 - h / 2.0,
        },
        Side::Bottom => Point {
            x: from.x + from.w / 2.0 - w / 2.0,
            y: from.y + from.h + EDGE_GAP,
        },
        Side::Top => Point {
            x: from.x + from.w / 2.0 - w / 2.0,
            y: from.y - EDGE_GAP - h,
        },
    };
    let across = matches!(side, Side::Left | Side::Right);
    let (step, out) = if across {
        (h + 32.0, w + EDGE_GAP)
    } else {
        (w + 32.0, h + EDGE_GAP)
    };
    let (nx, ny) = side.normal();
    let clear = |r: &Rect| {
        !obstacles.iter().any(|o| {
            r.x < o.x + o.w + 16.0 && o.x - 16.0 < r.x + r.w && r.y < o.y + o.h + 16.0 && o.y - 16.0 < r.y + r.h
        })
    };
    for col in 0..4 {
        for k in [0.0, 1.0, -1.0, 2.0, -2.0] {
            let c = f64::from(col) * out;
            let r = Rect {
                x: js::round(base.x + nx * c + if across { 0.0 } else { k * step }),
                y: js::round(base.y + ny * c + if across { k * step } else { 0.0 }),
                w,
                h,
            };
            if clear(&r) {
                return r;
            }
        }
    }
    Rect {
        x: js::round(base.x),
        y: js::round(base.y),
        w,
        h,
    }
}

/// Where a shape `w` × `h` goes when a link from `from` is let go at `p`
/// (SHAPE-062): its side facing `from` at the point, middled on it.
pub fn place_at(from: Rect, p: Point, w: f64, h: f64) -> Rect {
    let (x, y) = match routes::facing(from, p) {
        Side::Right => (p.x, p.y - h / 2.0),
        Side::Left => (p.x - w, p.y - h / 2.0),
        Side::Bottom => (p.x - w / 2.0, p.y),
        Side::Top => (p.x - w / 2.0, p.y - h),
    };
    Rect {
        x: js::round(x),
        y: js::round(y),
        w,
        h,
    }
}

/// A new shape's or link's id.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A new shape's size when it's placed with a click, in board units at
/// zoom 1: the Mac's dock and the iPad's toolbar scale it by
/// [`crate::ink_draw::size_at`] to keep its size on screen.
pub fn default_size(kind: ShapeKind) -> (f64, f64) {
    match kind {
        ShapeKind::Rect | ShapeKind::Ellipse | ShapeKind::Parallelogram | ShapeKind::Hexagon => (180.0, 96.0),
        ShapeKind::Diamond => (160.0, 112.0),
        ShapeKind::Cylinder => (160.0, 104.0),
        ShapeKind::Text => (240.0, 40.0),
        ShapeKind::Image => (320.0, 240.0),
    }
}

/// How big a shape a session draws with its board tools is when it doesn't
/// say: room for a few words in a box, a line of words.
pub fn drawn_size(kind: ShapeKind) -> Size {
    let size = |w: f64, h: f64| Size { w, h };
    match kind {
        ShapeKind::Rect | ShapeKind::Ellipse | ShapeKind::Parallelogram | ShapeKind::Hexagon => size(180.0, 90.0),
        ShapeKind::Diamond => size(160.0, 110.0),
        ShapeKind::Cylinder => size(150.0, 100.0),
        ShapeKind::Text => size(220.0, 44.0),
        ShapeKind::Image => size(240.0, 180.0),
    }
}

/// What a drawing a session puts up keeps clear of: what its notes keep
/// clear of (cards, free notes, views), and the shapes already there.
pub fn drawing_obstacles(board: &BoardState) -> Vec<Rect> {
    let mut out = obstacles(board, None);
    out.extend(board.shapes.values().map(BoardShape::rect));
    out
}

/// Where the top left of a drawing of `size` goes when the session `by`
/// doesn't say: in the nearest free spot beside its card, or beside its view
/// for a view's brain, clear of the archive dock. A session without a card
/// here (a run, an archived card) draws beside the rightmost card instead.
pub fn place_drawing(board: &BoardState, by: &str, size: Size) -> Point {
    place_beside_session(board, by, size, &drawing_obstacles(board))
}

/// [`place_drawing`], clear of `obstacles`: a session's new frame keeps
/// clear of the frames there too (FRAME-041).
pub fn place_beside_session(board: &BoardState, by: &str, size: Size, obstacles: &[Rect]) -> Point {
    let dock = dock_rect(board.archive);
    let view = board
        .nodes
        .get(by)
        .and_then(|n| n.view_of.as_deref())
        .filter(|id| !id.is_empty())
        .and_then(|id| item_rect(board, id));
    let anchor = item_rect(board, by)
        .or(view)
        .or_else(|| rightmost_card(board).and_then(|n| item_rect(board, &n.session_id)));
    match anchor {
        Some(anchor) => find_spot_beside(anchor, size, obstacles, Some(dock), GAP),
        None => find_free_spot(
            Point {
                x: dock.x + dock.w + 80.0,
                y: dock.y,
            },
            obstacles,
            Some(dock),
            size,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::{BoardNote, FolderColor, InkColor};

    #[test]
    fn places_beside_an_edge_clear_of_what_is_there() {
        let from = Rect {
            x: 0.0,
            y: 0.0,
            w: 160.0,
            h: 72.0,
        };
        let r = place_beside(from, Side::Right, 160.0, 72.0, &[]);
        assert_eq!((r.x, r.y), (224.0, 0.0));
        let r = place_beside(from, Side::Bottom, 160.0, 72.0, &[]);
        assert_eq!((r.x, r.y), (0.0, 136.0));
        // Taken: slid down a row.
        let taken = Rect {
            x: 224.0,
            y: 0.0,
            w: 160.0,
            h: 72.0,
        };
        let r = place_beside(from, Side::Right, 160.0, 72.0, &[taken]);
        assert_eq!((r.x, r.y), (224.0, 104.0));
        // Let go to the right of it: its left side at the point.
        let r = place_at(from, Point { x: 400.0, y: 40.0 }, 160.0, 72.0);
        assert_eq!((r.x, r.y), (400.0, 4.0));
    }

    #[test]
    fn outlines_close_and_words_fit_inside() {
        let r = Rect {
            x: 10.0,
            y: 20.0,
            w: 180.0,
            h: 96.0,
        };
        for &kind in ShapeKind::BODIES {
            let (line, lid_front) = outline(kind, r);
            let (first, last) = (line[0], *line.last().unwrap());
            assert!(
                (first.x - last.x).abs() < 1e-6 && (first.y - last.y).abs() < 1e-6,
                "{kind} closes"
            );
            assert!(
                line.iter().all(|p| p.x >= r.x - 1e-6
                    && p.x <= r.x + r.w + 1e-6
                    && p.y >= r.y - 1e-6
                    && p.y <= r.y + r.h + 1e-6),
                "{kind} stays in its box"
            );
            assert_eq!(lid_front.is_some(), kind == ShapeKind::Cylinder);
            let words = words_box(kind, r);
            assert!(
                words.x >= r.x && words.x + words.w <= r.x + r.w && words.w > 40.0,
                "{kind} has room for words"
            );
        }
        // Shapes grow with their words, never below their own height.
        assert_eq!(fitted_height(ShapeKind::Rect, 96.0, 21.0), 96.0);
        assert_eq!(fitted_height(ShapeKind::Rect, 96.0, 105.0), 133.0);
        assert_eq!(fitted_height(ShapeKind::Diamond, 112.0, 63.0), 154.0);
    }

    pub(crate) fn shape(id: &str, kind: ShapeKind) -> BoardShape {
        BoardShape {
            id: id.into(),
            kind,
            x: 10.4,
            y: 20.6,
            w: 160.0,
            h: 100.0,
            color: InkColor::Blue,
            text: "Ship it".into(),
            image: None,
            by: None,
            created_at: 0.0,
            style: Default::default(),
            extra: Map::new(),
        }
    }

    fn link(id: &str, from: LinkEnd, to: LinkEnd) -> BoardLink {
        BoardLink {
            id: id.into(),
            from,
            to,
            color: InkColor::Graphite,
            label: String::new(),
            by: None,
            transfer: None,
            created_at: 0.0,
            style: Default::default(),
            extra: Map::new(),
        }
    }

    fn note(id: &str) -> BoardNote {
        BoardNote {
            id: id.into(),
            text: "n".into(),
            color: FolderColor::Yellow,
            x: 0.0,
            y: 0.0,
            w: None,
            h: None,
            session_id: None,
            from: None,
            from_project: None,
            from_title: None,
            created_at: 1.0,
            extra: Map::new(),
        }
    }

    #[test]
    fn cleans_shapes() {
        let s = clean_shape(&shape("a", ShapeKind::Rect)).unwrap();
        assert_eq!((s.x, s.y, s.w, s.h), (10.0, 21.0, 160.0, 100.0));
        let tiny = BoardShape {
            w: 2.0,
            h: 9000.0,
            ..shape("a", ShapeKind::Ellipse)
        };
        let s = clean_shape(&tiny).unwrap();
        assert_eq!((s.w, s.h), (SHAPE_MIN, SHAPE_MAX));
        // A picture needs its file, by a plain name.
        assert!(clean_shape(&shape("i", ShapeKind::Image)).is_none());
        for bad in ["../x.png", "a/b.png", ".hidden", ""] {
            let s = BoardShape {
                image: Some(bad.into()),
                ..shape("i", ShapeKind::Image)
            };
            assert!(clean_shape(&s).is_none(), "{bad}");
        }
        let pic = clean_shape(&BoardShape {
            image: Some("3f2a.png".into()),
            ..shape("i", ShapeKind::Image)
        })
        .unwrap();
        assert_eq!((pic.image.as_deref(), pic.text.as_str()), (Some("3f2a.png"), ""));
        assert!(
            clean_shape(&BoardShape {
                x: f64::NAN,
                ..shape("a", ShapeKind::Rect)
            })
            .is_none()
        );
    }

    #[test]
    fn saving_keeps_when_a_shape_was_made_and_who_drew_it() {
        let mut board = BoardState::default();
        let drawn = BoardShape {
            by: Some("sess".into()),
            ..shape("a", ShapeKind::Rect)
        };
        save_shapes(&mut board, &[drawn], 5.0);
        let moved = BoardShape {
            x: 300.0,
            by: None,
            created_at: 99.0,
            ..shape("a", ShapeKind::Rect)
        };
        save_shapes(&mut board, &[moved], 9.0);
        let kept = board.shapes.get("a").unwrap();
        assert_eq!(
            (kept.x, kept.created_at, kept.by.as_deref()),
            (300.0, 5.0, Some("sess"))
        );
    }

    #[test]
    fn shape_030_a_boards_old_stickers_are_kept_unread() {
        let sticker = serde_json::json!({
            "id": "s", "kind": "sticker", "x": 0, "y": 0, "w": 64, "h": 64,
            "color": "graphite", "text": "👍", "createdAt": 1
        });
        let mut board = BoardState {
            shapes: serde_json::from_value(serde_json::json!({ "s": sticker })).unwrap(),
            ..BoardState::default()
        };
        board.notes.insert("n".into(), note("n"));
        save_shapes(&mut board, &[shape("r", ShapeKind::Rect)], 2.0);
        save_links(&mut board, &[link("l", LinkEnd::on("n"), LinkEnd::on("s"))], 3.0);
        prune_links(&mut board);
        // Not a shape this version draws, but written back as it was, and a
        // link to it waits for it.
        let ids: Vec<&str> = board.shapes.values().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["r"]);
        assert_eq!(serde_json::to_value(&board.shapes).unwrap()["s"], sticker);
        assert!(board.links.get("l").is_some());
    }

    #[test]
    fn links_need_their_ends_on_the_board() {
        let mut board = BoardState::default();
        board.notes.insert("n".into(), note("n"));
        save_shapes(&mut board, &[shape("s", ShapeKind::Diamond)], 1.0);
        save_links(
            &mut board,
            &[
                link("ok", LinkEnd::on("n"), LinkEnd::on("s")),
                link("loose", LinkEnd::on("n"), LinkEnd::at(5.04, 6.0)),
                link("gone", LinkEnd::on("n"), LinkEnd::on("nothing")),
                link("self", LinkEnd::on("s"), LinkEnd::on("s")),
            ],
            2.0,
        );
        let ids: Vec<&str> = board.links.values().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["ok", "loose"]);
        assert_eq!(board.links.get("loose").unwrap().to.x, 5.0);
        // Taking a shape off takes its links with it.
        remove_shapes(&mut board, &["s".into()]);
        let ids: Vec<&str> = board.links.values().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["loose"]);
        board.notes.shift_remove("n");
        prune_links(&mut board);
        assert!(board.links.is_empty());
    }
}
