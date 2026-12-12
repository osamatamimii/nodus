//! A project's board as the phone draws it (27 MOB-200…MOB-209), read from
//! its `board:load` answer by the Mac's own rules and geometry
//! (`nodus_board`), so Swift only draws what it's handed: each thing's box
//! in board units, in the order the Mac draws them, with the words, lines
//! and marks it shows there. Frames come first, then rails, then the cards,
//! views, tiles, loose tickets and shapes, then expanded cards and open
//! docs, then notes, then links, then ink (the Mac's z-order). What the
//! phone doesn't draw (MOB-204) isn't in it: the archive and its stack,
//! motion, glows and live pages.

use std::collections::HashMap;

use nodus_board::cards::{self, PreviewKind};
use nodus_board::frames::{SectionView, holds_centre, section_status, section_views};
use nodus_board::geometry::{Point, card_size, note_size, view_size};
use nodus_board::ink_draw::{self, LABEL_FONT, LABEL_LINE, PEN_WIDTH, Seg};
use nodus_board::notes::{STICKER_H, STICKER_W, split_notes, sticker_at};
use nodus_board::rails::order::Tickets;
use nodus_board::rails::{loose, stations};
use nodus_board::routes::{self, End, HeadMark, LINK_BAR_W, LINK_WIDTH};
use nodus_board::{shapes, viewport};
use nodus_domain::{
    BoardSnapshot, FolderColor, InkColor, InkKind, LinkHead, Rect, SessionCard, SessionStatus, ShapeEdge, ShapeFill,
    ShapeKind, TextSize,
};
use serde::Serialize;
use serde_json::Value;

/// What a board can't be drawn from: it isn't one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum BoardError {
    #[error("{message}")]
    Unreadable { message: String },
}

/// `board`, a `board:load` answer, as the phone draws it (MOB-202): a JSON
/// object `{ fit?, minZoom, maxZoom, items }`. `fit` is the box Fit shows
/// (BOARD-032), none on a board with nothing on it; `items` are in the
/// order they're drawn, each with its `kind`: `frame`, `rail`, `card`,
/// `view`, `tile`, `ticket`, `shape`, `note`, `link` or `ink`. Lengths are
/// board units. `now` (ms) says what a rail's tickets are doing (TICKET-020).
#[uniffi::export]
pub fn board_scene(board: &str, now: f64) -> Result<String, BoardError> {
    let board: BoardSnapshot = serde_json::from_str(board).map_err(|err| BoardError::Unreadable {
        message: format!("The board can’t be read: {err}"),
    })?;
    Ok(serde_json::to_string(&scene(board, now)).expect("a scene is always JSON"))
}

/// Where the board is scrolled to and how far it's zoomed: the screen point
/// of board point (x, y) is (x × zoom + `x`, y × zoom + `y`).
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct BoardViewport {
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
}

/// MOB-201, BOARD-032: the viewport that fits `fit` (a scene's) in a view
/// `width` × `height`, as the Mac's Zoom to fit does: room round it, no
/// closer than 100 %.
#[uniffi::export]
pub fn fit_board(x: f64, y: f64, w: f64, h: f64, width: f64, height: f64) -> BoardViewport {
    let fitted = viewport::for_bounds(
        Rect { x, y, w, h },
        width,
        height,
        viewport::MIN_ZOOM,
        viewport::FIT_MAX_ZOOM,
        viewport::FIT_PADDING,
    );
    BoardViewport {
        x: fitted.x,
        y: fitted.y,
        zoom: fitted.zoom,
    }
}

/// A point, `[x, y]`.
type P = [f64; 2];

fn p(point: Point) -> P {
    [point.x, point.y]
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Scene {
    fit: Option<Rect>,
    min_zoom: f64,
    max_zoom: f64,
    items: Vec<Item>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Item {
    Frame(Frame),
    Rail(Rail),
    Card(Card),
    View(View),
    Tile(Tile),
    Ticket(Chip),
    Shape(Shape),
    Note(Note),
    Link(Link),
    Ink(Ink),
}

/// FRAME-001: a frame, its name in its header, how many things are in it,
/// and whether a card in it waits or works (BOARD-083).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    id: String,
    rect: Rect,
    name: String,
    color: FolderColor,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<SessionStatus>,
    count: usize,
}

/// RAIL-020…RAIL-048: a rail's lane, its name, its tickets' chips where its
/// stations put them (RAIL-197), the beads of its Finished row as places,
/// and its footer, as the Rails tab says them (MOB-180, MOB-181). `arrows`
/// is always empty since need arrows went (RAIL-047), kept for the phone
/// apps that read it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Rail {
    id: String,
    rect: Rect,
    name: String,
    counts: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    footer: Option<Value>,
    chips: Vec<Chip>,
    places: Vec<Place>,
    arrows: Vec<Value>,
}

/// A ticket's chip (RAIL-044), on its rail or loose on the board
/// (TICKET-030): its ID, title and status, and what it says it's doing.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Chip {
    id: String,
    rect: Rect,
    label: String,
    title: String,
    status: String,
    state: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    needs_you: bool,
    /// The session a tap opens (MOB-207, MOB-182).
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
}

/// RAIL-048: where a ticket that moved on was, its ID in a pill.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    id: String,
    rect: Rect,
    label: String,
}

/// A session's card (CARD-001…): its status dot, title and preview
/// (CARD-026), and the coordinator's mark (COORD-004).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    id: String,
    rect: Rect,
    title: String,
    preview: String,
    preview_kind: &'static str,
    status: SessionStatus,
    live: bool,
    terminal: bool,
    expanded: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    coordinator: bool,
}

/// A view's tile (MOB-202): its title, and its brain's status.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    id: String,
    rect: Rect,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<SessionStatus>,
}

/// MOB-203: a doc, goal, scheduled action or consultant, as a plain tile
/// with its glyph (`tile`) and title, in its place.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Tile {
    id: String,
    tile: &'static str,
    rect: Rect,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// The session a goal's tile opens.
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
}

/// A shape (spec 14): its outline (and a cylinder's lid), its look, its
/// words' box, and a picture's file (`GET /api/files/<image>`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Shape {
    id: String,
    shape: ShapeKind,
    rect: Rect,
    color: InkColor,
    text: String,
    fill: ShapeFill,
    edge: ShapeEdge,
    text_size: TextSize,
    bold: bool,
    outline: Vec<P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lid: Option<Vec<P>>,
    words: Rect,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
}

/// A sticky note, or a sticker on its session's card (NOTEUI-033), turned
/// 3° there.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    rect: Rect,
    color: FolderColor,
    text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    by_claude: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    sticker: bool,
}

/// A link (LINK-001): the line it's stroked along, its ends' marks, and its
/// labels' middles.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    id: String,
    color: InkColor,
    dashed: bool,
    width: f64,
    line: Vec<P>,
    heads: Vec<Head>,
    labels: Vec<Label>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    /// `arrow` (filled), `open` and `bar` (stroked), or `dot` (filled, `r`).
    mark: &'static str,
    points: Vec<P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<f64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Label {
    text: String,
    at: P,
}

/// An ink mark (spec 10): its path, or a label's words at its top-left.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Ink {
    id: String,
    ink: InkKind,
    color: InkColor,
    width: f64,
    path: Vec<Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<P>,
    #[serde(skip_serializing_if = "Option::is_none")]
    font: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_height: Option<f64>,
}

/// One step of a path: `move`, `line`, or `quad` with its `control`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: &'static str,
    to: P,
    #[serde(skip_serializing_if = "Option::is_none")]
    control: Option<P>,
}

pub(crate) fn scene(mut board: BoardSnapshot, now: f64) -> Scene {
    // What rails' tickets say (their sessions are off the board), and the
    // views' brains' statuses, from every card.
    let glances: HashMap<String, Value> = crate::rails::glance(&board, now)
        .into_iter()
        .filter_map(|g| Some((g["id"].as_str()?.to_owned(), g)))
        .collect();
    let brains: Vec<(String, Option<String>, SessionStatus)> = board
        .cards
        .iter()
        .map(|c| (c.node.session_id.clone(), c.node.view_of.clone(), c.status))
        .collect();
    let brain_of = |view: &nodus_domain::BoardView| {
        brains
            .iter()
            .find(|(id, _, _)| view.session_id.as_deref() == Some(id.as_str()))
            .or_else(|| brains.iter().find(|(_, of, _)| of.as_deref() == Some(view.id.as_str())))
            .map(|(_, _, status)| *status)
    };
    // The cards on the board, as the Mac's canvas keeps them (ACT-032,
    // COORD-004, RAIL-140); the archived ones are in the archive, which
    // the phone doesn't draw (MOB-204).
    let tiles = std::mem::take(&mut board.tiles);
    board.cards.retain(|c| cards::on_board(c, &tiles));
    board.tiles = tiles;
    let tickets = Tickets::new(&board.tickets);

    let active: Vec<&SessionCard> = board.cards.iter().filter(|c| !c.node.archived).collect();
    let (free_notes, stuck) = split_notes(&board.notes, &board.cards);
    let rails: Vec<(&nodus_domain::BoardRail, Rect, stations::Layout)> = board
        .rails
        .iter()
        .map(|r| {
            let layout = stations::layout(r, &tickets);
            let rect = Rect {
                x: r.x,
                y: r.y,
                w: layout.width,
                h: layout.height,
            };
            (r, rect, layout)
        })
        .collect();
    let frames = section_views(&board.sections, &board.cards);

    // What links hold on to (LINK-001, RAIL-020, DOC-023), and what Fit
    // shows (BOARD-032), by id.
    let mut boxes: HashMap<String, Rect> = HashMap::new();
    let mut nodes: Vec<(i32, Item)> = Vec::new();

    for frame in &frames {
        boxes.insert(frame.section.id.clone(), frame.frame);
        nodes.push((-2, Item::Frame(frame_item(frame, &board, &free_notes, &rails))));
    }
    for (rail, rect, layout) in &rails {
        boxes.insert(rail.id.clone(), *rect);
        nodes.push((
            -1,
            Item::Rail(rail_item(rail, *rect, layout, &tickets, glances.get(&rail.id))),
        ));
    }
    for card in &active {
        let rect = card_rect(card);
        boxes.insert(card.node.session_id.clone(), rect);
        let coordinator = board
            .coordinator
            .as_ref()
            .is_some_and(|c| c.session_id == card.node.session_id);
        let expanded = nodus_board::geometry::is_expanded(Some(&card.node));
        nodes.push((
            i32::from(expanded),
            Item::Card(card_item(card, rect, &board, coordinator)),
        ));
    }
    for view in &board.views {
        let size = view_size(view);
        let rect = Rect {
            x: view.x,
            y: view.y,
            w: size.w,
            h: size.h,
        };
        boxes.insert(view.id.clone(), rect);
        nodes.push((
            0,
            Item::View(View {
                id: view.id.clone(),
                rect,
                title: view.title.clone(),
                session_id: view.session_id.clone(),
                status: brain_of(view),
            }),
        ));
    }
    for tile in &board.tiles {
        nodes.push((
            0,
            Item::Tile(Tile {
                id: tile.id.clone(),
                tile: "schedule",
                rect: tile.rect(),
                title: "Scheduled action".into(),
                detail: None,
                session_id: None,
            }),
        ));
    }
    for goal in &board.goals {
        nodes.push((
            0,
            Item::Tile(Tile {
                id: goal.id.clone(),
                tile: "goal",
                rect: goal.rect(),
                title: if goal.title.is_empty() {
                    "Goal".into()
                } else {
                    goal.title.clone()
                },
                detail: goal.percent().map(|p| format!("{}%", p.round())),
                session_id: Some(goal.session_id.clone()),
            }),
        ));
    }
    for consultant in &board.consultants {
        nodes.push((
            0,
            Item::Tile(Tile {
                id: consultant.id.clone(),
                tile: "consultant",
                rect: consultant.rect(),
                title: consultant.title(),
                detail: consultant.topics.clone(),
                session_id: None,
            }),
        ));
    }
    for doc in &board.docs {
        let open = doc.is_open();
        let rect = if open { doc.open_rect() } else { doc.rect() };
        boxes.insert(doc.id.clone(), rect);
        let face = nodus_domain::doc::DocFace::read(&doc.path, &nodus_domain::doc::DocFile::missing());
        nodes.push((
            i32::from(open),
            Item::Tile(Tile {
                id: doc.id.clone(),
                tile: "doc",
                rect,
                title: face.title,
                detail: Some(face.short_path),
                session_id: None,
            }),
        ));
    }
    for ticket in board.tickets.iter().filter(|t| t.is_loose()) {
        let Some(rect) = loose::chip_rect(ticket) else {
            continue;
        };
        boxes.insert(ticket.id.clone(), rect);
        let (state, tone) = nodus_board::rails::state::state_line(ticket, None, &tickets, false, now);
        nodes.push((
            0,
            Item::Ticket(Chip {
                id: ticket.id.clone(),
                rect,
                label: ticket.label(),
                title: ticket.title.clone(),
                status: ticket.status.as_str().to_owned(),
                state,
                needs_you: tone == nodus_board::rails::state::Tone::NeedsYou,
                session_id: ticket.latest_session().map(str::to_owned),
            }),
        ));
    }
    for shape in &board.shapes {
        let rect = shape.rect();
        boxes.insert(shape.id.clone(), rect);
        let (outline, lid) = shapes::outline(shape.kind, rect);
        nodes.push((
            0,
            Item::Shape(Shape {
                id: shape.id.clone(),
                shape: shape.kind,
                rect,
                color: shape.color,
                text: shape.text.clone(),
                fill: shape.style.fill(),
                edge: shape.style.edge(),
                text_size: shape.style.text_size(),
                bold: shape.style.bold(),
                outline: outline.into_iter().map(p).collect(),
                lid: lid.map(|l| l.into_iter().map(p).collect()),
                words: shapes::words_box(shape.kind, rect),
                image: shape.image.clone(),
            }),
        ));
    }
    for note in &free_notes {
        let size = note_size(note);
        let rect = Rect {
            x: note.x,
            y: note.y,
            w: size.w,
            h: size.h,
        };
        boxes.insert(note.id.clone(), rect);
        nodes.push((2, Item::Note(note_item(note, rect, false))));
    }
    // NOTEUI-033: stickers ride on their cards, over them.
    for (session, notes) in &stuck {
        let Some(card) = boxes.get(session).copied() else {
            continue;
        };
        for (index, note) in notes.iter().enumerate() {
            let (dx, dy) = sticker_at(card.w, index);
            let rect = Rect {
                x: card.x + dx,
                y: card.y + dy,
                w: STICKER_W,
                h: STICKER_H,
            };
            nodes.push((2, Item::Note(note_item(note, rect, true))));
        }
    }
    // The Mac's paint order: by z, then as they came.
    nodes.sort_by_key(|(z, _)| *z);

    let fit = fit_box(&board, &boxes);
    let mut items: Vec<Item> = nodes.into_iter().map(|(_, item)| item).collect();
    items.extend(
        board
            .links
            .iter()
            .filter_map(|link| link_item(link, &boxes))
            .map(Item::Link),
    );
    items.extend(board.ink.iter().map(|stroke| Item::Ink(ink_item(stroke))));
    Scene {
        fit,
        min_zoom: viewport::MIN_ZOOM,
        max_zoom: viewport::MAX_ZOOM,
        items,
    }
}

fn card_rect(card: &SessionCard) -> Rect {
    let size = card_size(Some(&card.node));
    Rect {
        x: card.node.x,
        y: card.node.y,
        w: size.w,
        h: size.h,
    }
}

fn card_item(card: &SessionCard, rect: Rect, board: &BoardSnapshot, coordinator: bool) -> Card {
    let preview = cards::preview(card, Some(&board.project.repo_path));
    Card {
        id: card.node.session_id.clone(),
        rect,
        title: cards::card_title(card),
        preview: preview.text,
        preview_kind: match preview.kind {
            PreviewKind::Reply => "reply",
            PreviewKind::Prompt => "prompt",
            PreviewKind::Empty => "empty",
            PreviewKind::Path => "path",
        },
        status: card.status,
        live: card.live,
        terminal: cards::is_terminal(card),
        expanded: nodus_board::geometry::is_expanded(Some(&card.node)),
        coordinator,
    }
}

/// FRAME-011: a frame's count is everything in it: cards, notes, views,
/// shapes, docs and rails.
fn frame_item(
    frame: &SectionView,
    board: &BoardSnapshot,
    free_notes: &[&nodus_domain::BoardNote],
    rails: &[(&nodus_domain::BoardRail, Rect, stations::Layout)],
) -> Frame {
    let inside = |r: Rect| holds_centre(frame.frame, r);
    let at = |x: f64, y: f64, w: f64, h: f64| Rect { x, y, w, h };
    let count = frame.members.len()
        + free_notes
            .iter()
            .filter(|n| {
                let s = note_size(n);
                inside(at(n.x, n.y, s.w, s.h))
            })
            .count()
        + board
            .views
            .iter()
            .filter(|v| {
                let s = view_size(v);
                inside(at(v.x, v.y, s.w, s.h))
            })
            .count()
        + board.shapes.iter().filter(|s| inside(s.rect())).count()
        + board.docs.iter().filter(|d| inside(d.rect())).count()
        + rails.iter().filter(|(_, r, _)| inside(*r)).count();
    Frame {
        id: frame.section.id.clone(),
        rect: frame.frame,
        name: frame.section.name.clone(),
        color: frame.section.color,
        status: section_status(frame.members.iter().map(|&i| &board.cards[i])),
        count,
    }
}

fn rail_item(
    rail: &nodus_domain::BoardRail,
    rect: Rect,
    layout: &stations::Layout,
    tickets: &Tickets<'_>,
    glance: Option<&Value>,
) -> Rail {
    let said = |id: &str| {
        glance
            .and_then(|g| g["tickets"].as_array())
            .and_then(|all| all.iter().find(|t| t["id"] == id))
    };
    let at = |r: Rect| Rect {
        x: rect.x + r.x,
        y: rect.y + r.y,
        ..r
    };
    let mut chips = Vec::new();
    for slot in &layout.slots {
        let Some(ticket) = tickets.get(&slot.id) else { continue };
        let told = said(&ticket.id);
        chips.push(Chip {
            id: ticket.id.clone(),
            rect: at(slot.rect),
            label: ticket.label(),
            title: ticket.title.clone(),
            status: ticket.status.as_str().to_owned(),
            state: told.and_then(|t| t["state"].as_str()).unwrap_or_default().to_owned(),
            needs_you: told.is_some_and(|t| t["needsYou"] == true),
            session_id: ticket.latest_session().map(str::to_owned),
        });
    }
    // RAIL-204, RAIL-048: the Finished row's beads, done here or moved on,
    // drawn as the phone draws a place.
    let places = layout
        .finished
        .iter()
        .flat_map(|f| &f.beads)
        .filter_map(|bead| {
            let ticket = tickets.get(&bead.id)?;
            Some(Place {
                id: ticket.id.clone(),
                rect: at(bead.rect),
                label: ticket.label(),
            })
        })
        .collect();
    Rail {
        id: rail.id.clone(),
        rect,
        name: rail.name.clone(),
        counts: glance.map_or(Value::Array(Vec::new()), |g| g["counts"].clone()),
        footer: glance.and_then(|g| g.get("footer").cloned()),
        chips,
        places,
        arrows: Vec::new(),
    }
}

fn note_item(note: &nodus_domain::BoardNote, rect: Rect, sticker: bool) -> Note {
    Note {
        id: note.id.clone(),
        rect,
        color: note.color,
        text: note.text.clone(),
        by_claude: note.from.is_some(),
        sticker,
    }
}

/// BOARD-032: the box round what Fit shows; none on an empty board.
fn fit_box(board: &BoardSnapshot, boxes: &HashMap<String, Rect>) -> Option<Rect> {
    let rects: Vec<Rect> = viewport::fit_ids(board)
        .iter()
        .filter_map(|id| boxes.get(id).copied())
        .collect();
    if rects.is_empty() {
        return None;
    }
    let x = rects.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
    let y = rects.iter().map(|r| r.y).fold(f64::INFINITY, f64::min);
    let right = rects.iter().map(|r| r.x + r.w).fold(f64::NEG_INFINITY, f64::max);
    let bottom = rects.iter().map(|r| r.y + r.h).fold(f64::NEG_INFINITY, f64::max);
    Some(Rect {
        x,
        y,
        w: right - x,
        h: bottom - y,
    })
}

/// LINK-001: a link runs while both its ends are drawn: held by a card,
/// note, view, shape, rail or doc on the board, or loose at a point.
fn link_item(link: &nodus_domain::BoardLink, boxes: &HashMap<String, Rect>) -> Option<Link> {
    let end = |end: &nodus_domain::LinkEnd| match end.node.as_deref() {
        Some(id) => boxes.get(id).copied().map(End::Node),
        None => Some(End::Point(Point { x: end.x, y: end.y })),
    };
    let line = routes::route_as(link.route(), end(&link.from)?, end(&link.to)?);
    if line.len() < 2 {
        return None;
    }
    let back = routes::reversed(&line);
    let heads = [(link.end_head(), &line), (link.start_head(), &back)]
        .into_iter()
        .filter_map(|(kind, run)| head_item(kind, run))
        .collect();
    let labels = link
        .labels()
        .into_iter()
        .map(|l| Label {
            at: p(routes::at(&line, l.at)),
            text: l.text,
        })
        .collect();
    Some(Link {
        id: link.id.clone(),
        color: link.color,
        dashed: link.style.dashed,
        width: LINK_WIDTH,
        line: routes::stroked_line(&line, link.start_head(), link.end_head())
            .into_iter()
            .map(p)
            .collect(),
        heads,
        labels,
    })
}

fn head_item(kind: LinkHead, line: &[Point]) -> Option<Head> {
    Some(match routes::head_mark(kind, line)? {
        HeadMark::Arrow(h) => Head {
            mark: "arrow",
            points: h.map(p).to_vec(),
            r: None,
            width: None,
        },
        HeadMark::Open(h) => Head {
            mark: "open",
            points: h.map(p).to_vec(),
            r: None,
            width: Some(LINK_WIDTH),
        },
        HeadMark::Dot { centre, r } => Head {
            mark: "dot",
            points: vec![p(centre)],
            r: Some(r),
            width: None,
        },
        HeadMark::Bar(across) => Head {
            mark: "bar",
            points: across.map(p).to_vec(),
            r: None,
            width: Some(LINK_BAR_W),
        },
    })
}

/// INK-…: a mark's path as the Mac strokes it ([`ink_draw::stroke_path`]),
/// [`PEN_WIDTH`] × its size thick; a label's words at its top-left, in the
/// display font, its size × [`LABEL_FONT`].
fn ink_item(stroke: &nodus_domain::InkStroke) -> Ink {
    let label = stroke.kind == InkKind::Text;
    let path = if label {
        Vec::new()
    } else {
        ink_draw::stroke_path(stroke)
            .into_iter()
            .map(|seg| match seg {
                Seg::Move(to) => Step {
                    op: "move",
                    to,
                    control: None,
                },
                Seg::Line(to) => Step {
                    op: "line",
                    to,
                    control: None,
                },
                Seg::Quad(control, to) => Step {
                    op: "quad",
                    to,
                    control: Some(control),
                },
            })
            .collect()
    };
    let at = (stroke.points.len() >= 2).then(|| [stroke.points[0], stroke.points[1]]);
    Ink {
        id: stroke.id.clone(),
        ink: stroke.kind,
        color: stroke.color,
        width: PEN_WIDTH * stroke.size,
        path,
        text: stroke.text.clone().filter(|_| label),
        at: at.filter(|_| label),
        font: label.then_some(LABEL_FONT * stroke.size),
        line_height: label.then_some(LABEL_LINE * stroke.size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn card(id: &str, x: f64, extra: Value) -> Value {
        let mut card = json!({
            "sessionId": id, "x": x, "y": 0, "archived": false, "createdAt": 0,
            "meta": { "sessionId": id, "title": format!("Card {id}"), "lastAssistantText": "**Done.** All good.",
                "messageCount": 2, "createdAt": 0, "updatedAt": 0, "transcriptPath": "/Users/example/t.jsonl" },
            "status": "working", "live": true,
        });
        let Value::Object(extra) = extra else { panic!("fields") };
        card.as_object_mut().unwrap().extend(extra);
        card
    }

    fn board(parts: Value) -> String {
        let mut board = json!({
            "project": { "id": "p", "name": "P", "repoPath": "/Users/example/p", "color": "blue", "createdAt": 0 },
            "cards": [], "archive": { "x": -400, "y": 0, "w": 240, "h": 160 },
            "sections": [], "notes": [], "views": [], "ink": [],
        });
        let Value::Object(parts) = parts else { panic!("fields") };
        board.as_object_mut().unwrap().extend(parts);
        board.to_string()
    }

    fn scene_of(parts: Value) -> Value {
        serde_json::from_str(&board_scene(&board(parts), 0.0).unwrap()).unwrap()
    }

    fn kinds(scene: &Value) -> Vec<(String, String)> {
        scene["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str().unwrap().to_owned(),
                    i["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// MOB-202, MOB-204, MOB-209: what's on the Mac's board, in the order it
    /// paints it: frames, rails, cards (an expanded one over the rest),
    /// then notes, links and ink. Cards kept off the board (a view's brain,
    /// a rail's session, an archived one) aren't drawn.
    #[test]
    fn mob_202_things_come_in_the_macs_order() {
        let scene = scene_of(json!({
            "cards": [
                card("big", 0.0, json!({ "expanded": true })),
                card("a", 800.0, json!({})),
                card("brain", 1200.0, json!({ "viewOf": "v" })),
                card("rail", 1600.0, json!({ "rail": "r" })),
                card("old", 2000.0, json!({ "archived": true })),
            ],
            "sections": [{ "id": "f", "name": "F", "color": "green", "x": 0, "y": 0, "w": 100, "h": 100, "createdAt": 0 }],
            "notes": [{ "id": "n", "text": "Hi", "color": "yellow", "x": 0, "y": 600, "createdAt": 0 }],
            "views": [{ "id": "v", "title": "V", "description": "", "x": 0, "y": 900, "version": 1, "createdAt": 0, "updatedAt": 0 }],
            "rails": [nodus_domain::BoardRail::new("r", "Code", 0.0, 1400.0, 0.0)],
            "links": [{ "id": "l", "from": { "node": "a" }, "to": { "node": "n" }, "color": "red", "createdAt": 0 }],
            "ink": [{ "id": "i", "kind": "pen", "color": "blue", "points": [0, 0, 10, 10], "size": 2 }],
        }));
        let order: Vec<(String, String)> = [
            ("frame", "f"),
            ("rail", "r"),
            ("card", "a"),
            ("view", "v"),
            ("card", "big"),
            ("note", "n"),
            ("link", "l"),
            ("ink", "i"),
        ]
        .iter()
        .map(|(k, i)| ((*k).to_owned(), (*i).to_owned()))
        .collect();
        assert_eq!(kinds(&scene), order);
        let items = scene["items"].as_array().unwrap();
        // CARD-026: the reply without its Markdown; an expanded card's box.
        assert_eq!(items[2]["preview"], "Done. All good.");
        assert_eq!(items[2]["previewKind"], "reply");
        assert_eq!(items[4]["rect"], json!({ "x": 0.0, "y": 0.0, "w": 720.0, "h": 480.0 }));
        // The view's tile has its brain's status.
        assert_eq!(items[3]["status"], "working");
        // Ink is 3 × its size thick.
        assert_eq!(items[7]["width"], 6.0);
    }

    /// LINK-001: a link is drawn while both its ends are, from side to
    /// side, its arrowhead over its tucked end and its label on it.
    #[test]
    fn mob_202_links_run_between_what_holds_them() {
        let scene = scene_of(json!({
            "cards": [card("a", 0.0, json!({})), card("b", 600.0, json!({})), card("gone", 1200.0, json!({ "archived": true }))],
            "links": [
                { "id": "ab", "from": { "node": "a" }, "to": { "node": "b" }, "color": "graphite",
                  "route": "straight", "label": "next", "createdAt": 0 },
                { "id": "lost", "from": { "node": "a" }, "to": { "node": "gone" }, "color": "graphite", "createdAt": 0 },
            ],
        }));
        let links: Vec<&Value> = scene["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "link")
            .collect();
        assert_eq!(links.len(), 1, "a link to an archived card isn't drawn");
        let link = links[0];
        // From a's right side to b's left, at their middles.
        assert_eq!(link["line"][0], json!([288.0, 108.0]));
        assert_eq!(link["heads"][0]["mark"], "arrow");
        assert_eq!(link["heads"][0]["points"][0], json!([600.0, 108.0]));
        // The line stops under the head, LINK_HEAD before its tip.
        assert_eq!(link["line"][1], json!([590.0, 108.0]));
        assert_eq!(link["labels"], json!([{ "text": "next", "at": [444.0, 108.0] }]));
    }

    /// MOB-201, BOARD-032: Fit shows the active cards, free notes, views,
    /// docs, loose tickets and frames that hold cards, as the Mac's Zoom to
    /// fit does; an empty board has nothing to fit.
    #[test]
    fn mob_201_it_fits_what_the_mac_fits() {
        let scene = scene_of(json!({
            "cards": [card("a", 0.0, json!({})), card("old", 5000.0, json!({ "archived": true }))],
            "notes": [{ "id": "n", "text": "Hi", "color": "yellow", "x": 400, "y": 300, "createdAt": 0 }],
            "shapes": [{ "id": "s", "kind": "rect", "x": 9000, "y": 0, "w": 10, "h": 10, "color": "red", "createdAt": 0 }],
        }));
        assert_eq!(scene["fit"], json!({ "x": 0.0, "y": 0.0, "w": 616.0, "h": 516.0 }));
        assert_eq!(scene["minZoom"], 0.1);
        assert_eq!(scene["maxZoom"], 2.0);
        assert_eq!(scene_of(json!({}))["fit"], Value::Null);
        // No closer than 100 %, with the Mac's room round it.
        let fitted = fit_board(0.0, 0.0, 100.0, 100.0, 1000.0, 800.0);
        assert_eq!(fitted.zoom, 1.0);
        let wide = fit_board(0.0, 0.0, 2000.0, 1000.0, 1000.0, 800.0);
        let mac = viewport::for_bounds(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 2000.0,
                h: 1000.0,
            },
            1000.0,
            800.0,
            viewport::MIN_ZOOM,
            1.0,
            0.2,
        );
        assert_eq!((wide.x, wide.y, wide.zoom), (mac.x, mac.y, mac.zoom));
    }

    /// RAIL-041, RAIL-198, MOB-180: a rail's chips sit where the Mac's
    /// stations put them, saying what the Rails tab says, with no arrows
    /// between them (RAIL-047); a sticker rides on its card (NOTEUI-033).
    #[test]
    fn mob_202_rails_are_lanes_with_their_tickets() {
        let ticket = |id: &str, number: u32, needs: Value| {
            json!({ "id": id, "number": number, "title": format!("Ticket {number}"), "brief": "",
                "source": { "kind": "you" }, "rail": "r", "status": "waiting", "needs": needs,
                "since": 0, "createdAt": 0 })
        };
        let scene = scene_of(json!({
            "cards": [card("a", 0.0, json!({}))],
            "notes": [{ "id": "st", "text": "Hi", "color": "pink", "x": 0, "y": 0, "sessionId": "a", "createdAt": 0 }],
            "rails": [nodus_domain::BoardRail::new("r", "Code", 100.0, 500.0, 0.0)],
            "tickets": [ticket("t-1", 1, json!([])), ticket("t-2", 2, json!(["t-1"]))],
        }));
        let items = scene["items"].as_array().unwrap();
        let rail = items.iter().find(|i| i["kind"] == "rail").unwrap();
        assert_eq!(
            rail["chips"][0]["rect"],
            json!({ "x": 120.0, "y": 568.0, "w": 180.0, "h": 44.0 })
        );
        assert_eq!(rail["chips"][1]["rect"]["y"], 622.0, "in Up next after what it needs");
        assert_eq!(rail["chips"][1]["state"], "Waiting for T-1");
        assert_eq!(rail["arrows"], json!([]));
        assert_eq!(rail["counts"], json!([{ "text": "2 waiting" }]));
        let sticker = items.iter().find(|i| i["id"] == "st").unwrap();
        assert_eq!(sticker["sticker"], true);
        assert_eq!(sticker["rect"], json!({ "x": 186.0, "y": -48.0, "w": 84.0, "h": 54.0 }));
    }

    /// A board this version can't read says so.
    #[test]
    fn an_unreadable_board_says_so() {
        assert!(matches!(board_scene("{}", 0.0), Err(BoardError::Unreadable { .. })));
    }
}
