//! Changing a project's board from an iPad (27 MOB-220…MOB-235), by the
//! Mac's own rules: what a frame carries, how small a thing gets, what a new
//! note, shape or link is, and how a pen stroke is kept (`nodus_board`).
//! Swift says what the finger or the Pencil did; each change comes back as
//! the board with it made, so the iPad shows it at once, the calls that make
//! it on the board's machine, a patch per thing (MOB-228), and the calls
//! that take it back (MOB-233), worked out from the board as it was.
//!
//! The board is changed by its calls, the way the core applies them
//! (`nodus_board::handlers`, `shapes`, `ink`), so what the iPad shows is
//! what its machine will keep, and an undo is a change like any other.

use std::collections::HashSet;

use nodus_board::cards;
use nodus_board::frames::{FRAME_MAX, FRAME_MIN_H, FRAME_MIN_W, grow_frames, holds_centre, section_views};
use nodus_board::geometry::{
    ARCHIVE_HEADER_H, ARCHIVE_PAD, EXPANDED_MIN_H, EXPANDED_MIN_W, NOTE_MIN, card_size, note_size, view_size,
};
use nodus_board::ink_draw::{self, HIT_PX, Pt};
use nodus_board::notes::split_notes;
use nodus_board::rails::order::Tickets;
use nodus_board::rails::stations;
use nodus_board::shapes::{self, SHAPE_MAX, SHAPE_MIN};
use nodus_board::{NOTE_MAX_CHARS, clamp_note_size, clamp_size};
use nodus_domain::{
    BoardLink, BoardNote, BoardSection, BoardShape, BoardSnapshot, FolderColor, InkColor, InkKind, InkStroke, LinkEnd,
    LinkStyle, NodePatch, Rect, ShapeKind, ShapeStyle, ViewPatch, js,
};
use nodus_wire::Request;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::board::BoardError;

/// One call to the board's machine: its name and its arguments as JSON.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct BoardCall {
    pub name: String,
    pub args: String,
}

/// A change made on a board (MOB-228, MOB-233).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct BoardChange {
    /// The board with the change made, as `board:load` would answer it.
    pub board: String,
    /// That board as the phone draws it ([`crate::board_scene`]).
    pub scene: String,
    /// The calls that make it on the board's machine, in order. None for a
    /// change that changed nothing, such as the eraser over no ink.
    pub calls: Vec<BoardCall>,
    /// The calls that take it back, in order.
    pub undo: Vec<BoardCall>,
    /// What it made: a new note's, shape's, link's or stroke's id.
    pub made: Option<String>,
}

/// MOB-220…MOB-232: `change` made on `board`, a `board:load` answer. The
/// change is JSON with its `kind`:
///
/// ```text
/// move      { ids, dx, dy }               things dragged; a frame carries what's in it (MOB-222)
/// resize    { id, corner, dx, dy }        a corner (topLeft, topRight, bottomLeft, bottomRight) dragged (MOB-223)
/// remove    { id }                        deleted, a card archived (MOB-224)
/// addNote   { x, y }                      a new note centred there (MOB-226)
/// addShape  { shape, x, y, zoom }         a new shape centred there, at the Mac's size for the zoom (MOB-226)
/// link      { from, to }                  a link between two things (MOB-225)
/// text      { id, text }                  a note's or shape's words (MOB-227)
/// ink       { points, color, zoom }       a pen stroke, flat x, y in board units, drawn at the zoom (MOB-232)
/// erase     { points, zoom }              the eraser along a path: the strokes it touches go (MOB-231)
/// ```
///
/// Lengths are board units; `now` (ms) is when it's made.
#[uniffi::export]
pub fn change_board(board: &str, change: &str, now: f64) -> Result<BoardChange, BoardError> {
    let mut board = read(board)?;
    let change: Change = serde_json::from_str(change).map_err(|err| BoardError::Unreadable {
        message: format!("The change can’t be read: {err}"),
    })?;
    let (requests, made) = requests(&board, change, now)?;
    Ok(made_on(&mut board, &requests, made, now))
}

/// MOB-233: `calls` made on `board` as they are: an undo's. Its `undo`
/// would put them back.
#[uniffi::export]
#[allow(clippy::needless_pass_by_value, reason = "UniFFI hands Swift's array over as a Vec")]
pub fn make_board_calls(board: &str, calls: Vec<BoardCall>, now: f64) -> Result<BoardChange, BoardError> {
    let mut board = read(board)?;
    let requests = calls
        .iter()
        .map(|call| {
            let args = serde_json::from_str(&call.args).unwrap_or(Value::Null);
            Request::from_call(&call.name, args).map_err(|err| BoardError::Unreadable {
                message: format!("{} can’t be read: {err}", call.name),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(made_on(&mut board, &requests, None, now))
}

fn read(board: &str) -> Result<BoardSnapshot, BoardError> {
    serde_json::from_str(board).map_err(|err| BoardError::Unreadable {
        message: format!("The board can’t be read: {err}"),
    })
}

fn made_on(board: &mut BoardSnapshot, requests: &[Request], made: Option<String>, now: f64) -> BoardChange {
    let mut undo: Vec<Vec<Request>> = Vec::new();
    for request in requests {
        undo.push(apply(board, request, now));
    }
    let call = |r: &Request| BoardCall {
        name: r.name().to_owned(),
        args: r.args().to_string(),
    };
    let json = serde_json::to_string(&*board).expect("a board is always JSON");
    BoardChange {
        scene: serde_json::to_string(&crate::board::scene(board.clone(), now)).expect("a scene is always JSON"),
        board: json,
        calls: requests.iter().map(call).collect(),
        undo: undo.iter().rev().flatten().map(call).collect(),
        made,
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum Change {
    Move {
        ids: Vec<String>,
        dx: f64,
        dy: f64,
    },
    Resize {
        id: String,
        corner: Corner,
        dx: f64,
        dy: f64,
    },
    Remove {
        id: String,
    },
    AddNote {
        x: f64,
        y: f64,
    },
    AddShape {
        shape: ShapeKind,
        x: f64,
        y: f64,
        zoom: f64,
    },
    Link {
        from: String,
        to: String,
    },
    Text {
        id: String,
        text: String,
    },
    Ink {
        points: Vec<f64>,
        color: InkColor,
        zoom: f64,
    },
    Erase {
        points: Vec<f64>,
        zoom: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

fn refused(message: &str) -> BoardError {
    BoardError::Unreadable {
        message: message.to_owned(),
    }
}

// ---- What's on the board, as it's drawn

/// What a thing on the board is, for changing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Card,
    Note,
    Shape,
    View,
    Frame,
    Rail,
}

/// The things a finger moves, resizes or links, each with its box as the
/// Mac draws it (`board::scene`'s rules): the active cards on the board,
/// the free notes (a sticker rides on its card), the shapes and pictures,
/// the views, the frames and the rails.
struct Things {
    all: Vec<(String, Kind, Rect)>,
}

impl Things {
    fn of(board: &BoardSnapshot) -> Self {
        let shown: Vec<nodus_domain::SessionCard> = board
            .cards
            .iter()
            .filter(|c| cards::on_board(c, &board.tiles))
            .cloned()
            .collect();
        let mut all = Vec::new();
        for frame in section_views(&board.sections, &shown) {
            all.push((frame.section.id.clone(), Kind::Frame, frame.frame));
        }
        let tickets = Tickets::new(&board.tickets);
        for rail in &board.rails {
            all.push((rail.id.clone(), Kind::Rail, stations::drawn_rect(rail, &tickets)));
        }
        for card in shown.iter().filter(|c| !c.node.archived) {
            let size = card_size(Some(&card.node));
            let rect = at(card.node.x, card.node.y, size.w, size.h);
            all.push((card.node.session_id.clone(), Kind::Card, rect));
        }
        for view in &board.views {
            let size = view_size(view);
            all.push((view.id.clone(), Kind::View, at(view.x, view.y, size.w, size.h)));
        }
        for shape in &board.shapes {
            all.push((shape.id.clone(), Kind::Shape, shape.rect()));
        }
        let (free, _) = split_notes(&board.notes, &shown);
        for note in free {
            let size = note_size(note);
            all.push((note.id.clone(), Kind::Note, at(note.x, note.y, size.w, size.h)));
        }
        Self { all }
    }

    fn get(&self, id: &str) -> Option<(Kind, Rect)> {
        self.all.iter().find(|(i, _, _)| i == id).map(|(_, k, r)| (*k, *r))
    }

    /// FRAME-010: what a frame carries as it moves: what's drawn with its
    /// centre in it, and the frames wholly in it.
    fn in_frame(&self, frame: &str) -> Vec<String> {
        let Some((_, outer)) = self.get(frame) else {
            return Vec::new();
        };
        self.all
            .iter()
            .filter(|(id, kind, r)| {
                id != frame
                    && match kind {
                        Kind::Frame => wholly_in(outer, *r),
                        _ => holds_centre(outer, *r),
                    }
            })
            .map(|(id, _, _)| id.clone())
            .collect()
    }
}

fn at(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

fn wholly_in(outer: Rect, r: Rect) -> bool {
    r.x >= outer.x && r.y >= outer.y && r.x + r.w <= outer.x + outer.w && r.y + r.h <= outer.y + outer.h
}

fn moved(r: Rect, dx: f64, dy: f64) -> Rect {
    Rect {
        x: r.x + dx,
        y: r.y + dy,
        ..r
    }
}

/// Whether a link's end can be held by `id` on the iPad (MOB-225): an active
/// card, a free note, a view or a shape. Rails aren't linked from an iPad
/// (MOB-234).
fn linkable(things: &Things, id: &str) -> bool {
    things
        .get(id)
        .is_some_and(|(kind, _)| matches!(kind, Kind::Card | Kind::Note | Kind::View | Kind::Shape))
}

// ---- Changes as calls

fn requests(board: &BoardSnapshot, change: Change, now: f64) -> Result<(Vec<Request>, Option<String>), BoardError> {
    let project_id = board.project.id.clone();
    let things = Things::of(board);
    Ok(match change {
        Change::Move { ids, dx, dy } => (moves(board, &things, &ids, dx, dy), None),
        Change::Resize { id, corner, dx, dy } => (resize(board, &things, &id, corner, dx, dy)?, None),
        Change::Remove { id } => (remove(board, &id)?, None),
        Change::AddNote { x, y } => {
            let note = BoardNote {
                id: shapes::new_id(),
                text: String::new(),
                color: FolderColor::Yellow,
                x: js::round(x - nodus_board::geometry::NOTE_W / 2.0),
                y: js::round(y - nodus_board::geometry::NOTE_H / 2.0),
                w: None,
                h: None,
                session_id: None,
                from: None,
                from_project: None,
                from_title: None,
                created_at: now,
                extra: Map::new(),
            };
            let made = note.id.clone();
            (vec![Request::BoardSaveNote { project_id, note }], Some(made))
        }
        Change::AddShape {
            shape: kind,
            x,
            y,
            zoom,
        } => {
            if kind == ShapeKind::Image {
                return Err(refused("A picture comes from the Mac."));
            }
            let (w, h) = shapes::default_size(kind);
            let scale = ink_draw::size_at(zoom);
            let (w, h) = (
                js::round((w * scale).max(SHAPE_MIN)),
                js::round((h * scale).max(SHAPE_MIN)),
            );
            let shape = BoardShape {
                id: shapes::new_id(),
                kind,
                x: js::round(x - w / 2.0),
                y: js::round(y - h / 2.0),
                w,
                h,
                color: InkColor::Graphite,
                text: String::new(),
                image: None,
                by: None,
                created_at: now,
                style: ShapeStyle::default(),
                extra: Map::new(),
            };
            let made = shape.id.clone();
            (
                vec![Request::BoardSaveShapes {
                    project_id,
                    shapes: vec![shape],
                }],
                Some(made),
            )
        }
        Change::Link { from, to } => {
            if from == to || !linkable(&things, &from) || !linkable(&things, &to) {
                return Err(refused("A link joins two things on the board."));
            }
            let link = BoardLink {
                id: shapes::new_id(),
                from: LinkEnd::on(from),
                to: LinkEnd::on(to),
                color: InkColor::Graphite,
                label: String::new(),
                by: None,
                transfer: None,
                created_at: now,
                style: LinkStyle::default(),
                extra: Map::new(),
            };
            let made = link.id.clone();
            (
                vec![Request::BoardSaveLinks {
                    project_id,
                    links: vec![link],
                }],
                Some(made),
            )
        }
        Change::Text { id, text } => (words(board, &id, text)?, None),
        Change::Ink { points, color, zoom } => {
            let pts: Vec<Pt> = points.as_chunks::<2>().0.iter().map(|p| [p[0], p[1]]).collect();
            if pts.is_empty() || zoom.is_nan() || zoom <= 0.0 {
                return Ok((Vec::new(), None));
            }
            let mut kept = ink_draw::simplify(&pts, 0.5 / zoom);
            kept.truncate(nodus_board::ink::INK_MAX_POINTS);
            let stroke = InkStroke {
                id: shapes::new_id(),
                kind: InkKind::Pen,
                color,
                points: ink_draw::flatten(&kept),
                size: ink_draw::size_at(zoom),
                text: None,
                extra: Map::new(),
            };
            let made = stroke.id.clone();
            (
                vec![Request::BoardAddInk {
                    project_id,
                    strokes: vec![stroke],
                }],
                Some(made),
            )
        }
        Change::Erase { points, zoom } => {
            let ids = erased(board, &points, zoom);
            if ids.is_empty() {
                (Vec::new(), None)
            } else {
                (vec![Request::BoardRemoveInk { project_id, ids }], None)
            }
        }
    })
}

/// MOB-222: the things dragged, with what they carry: a frame what's in it
/// (FRAME-010), and a thing in a group the rest of its group (GROUP-…).
/// Each kind goes as the Mac saves it after a drag (`move_things`): cards
/// in one `board:save-nodes`, a `board:save-note` per note, `views:save`
/// per view, `board:save-section` per frame, the shapes in one
/// `board:save-shapes`, and `rails:change` per rail. A frame something
/// lands in grows round it (FRAME-016).
fn moves(board: &BoardSnapshot, things: &Things, ids: &[String], dx: f64, dy: f64) -> Vec<Request> {
    let project_id = board.project.id.clone();
    let glued = |set: &mut Vec<String>| {
        for group in &board.groups {
            if group.members.iter().any(|m| set.contains(m)) {
                for member in &group.members {
                    if !set.contains(member) {
                        set.push(member.clone());
                    }
                }
            }
        }
    };
    let mut set: Vec<String> = ids.iter().filter(|id| things.get(id).is_some()).cloned().collect();
    glued(&mut set);
    let frames: Vec<String> = set
        .iter()
        .filter(|id| things.get(id).is_some_and(|(k, _)| k == Kind::Frame))
        .cloned()
        .collect();
    for frame in frames {
        for inside in things.in_frame(&frame) {
            if !set.contains(&inside) {
                set.push(inside);
            }
        }
    }
    glued(&mut set);
    if set.is_empty() || (dx == 0.0 && dy == 0.0) {
        return Vec::new();
    }
    let to = |r: Rect| (js::round(r.x + dx), js::round(r.y + dy));

    let mut patches = Vec::new();
    let mut notes = Vec::new();
    let mut views = Vec::new();
    let mut frames = Vec::new();
    let mut shapes_moved = Vec::new();
    let mut rails = Vec::new();
    let mut landed = Vec::new();
    for id in &set {
        let Some((kind, rect)) = things.get(id) else { continue };
        let (x, y) = to(rect);
        match kind {
            Kind::Card => patches.push(NodePatch {
                session_id: id.clone(),
                x: Some(x),
                y: Some(y),
                ..NodePatch::default()
            }),
            Kind::Note => {
                if let Some(note) = board.notes.iter().find(|n| &n.id == id) {
                    notes.push(Request::BoardSaveNote {
                        project_id: project_id.clone(),
                        note: BoardNote { x, y, ..note.clone() },
                    });
                }
            }
            Kind::View => views.push(Request::ViewsSave {
                project_id: project_id.clone(),
                patch: ViewPatch {
                    id: id.clone(),
                    x: Some(x),
                    y: Some(y),
                    w: None,
                    h: None,
                    title: None,
                    starts_sessions: None,
                },
            }),
            Kind::Frame => {
                if let Some(section) = board.sections.iter().find(|s| &s.id == id) {
                    frames.push(Request::BoardSaveSection {
                        project_id: project_id.clone(),
                        section: BoardSection {
                            x,
                            y,
                            w: Some(js::round(rect.w)),
                            h: Some(js::round(rect.h)),
                            ..section.clone()
                        },
                    });
                }
            }
            Kind::Shape => {
                if let Some(shape) = board.shapes.iter().find(|s| &s.id == id) {
                    shapes_moved.push(BoardShape { x, y, ..shape.clone() });
                }
            }
            Kind::Rail => rails.push(Request::RailsChange {
                project_id: project_id.clone(),
                rail_id: id.clone(),
                patch: json!({ "x": x, "y": y }),
            }),
        }
        if kind != Kind::Frame {
            landed.push((id.clone(), moved(rect, dx, dy)));
        }
    }
    let mut requests = Vec::new();
    if !patches.is_empty() {
        requests.push(Request::BoardSaveNodes {
            project_id: project_id.clone(),
            patches,
        });
    }
    requests.extend(notes);
    requests.extend(views);
    requests.extend(frames);
    if !shapes_moved.is_empty() {
        requests.push(Request::BoardSaveShapes {
            project_id: project_id.clone(),
            shapes: shapes_moved,
        });
    }
    requests.extend(rails);
    // FRAME-016: a frame that didn't move grows round what landed in it.
    let still: Vec<(String, Rect)> = things
        .all
        .iter()
        .filter(|(id, kind, _)| *kind == Kind::Frame && !set.contains(id))
        .map(|(id, _, r)| (id.clone(), *r))
        .collect();
    let landed: Vec<(Rect, Rect)> = landed.into_iter().map(|(_, r)| (r, r)).collect();
    requests.extend(grown(board, &still, &landed));
    requests
}

/// FRAME-016: `board:save-section` for each frame in `frames` that grows
/// round `things` (each `(judged, rect)`).
fn grown(board: &BoardSnapshot, frames: &[(String, Rect)], things: &[(Rect, Rect)]) -> Vec<Request> {
    grow_frames(frames, things)
        .into_iter()
        .filter_map(|(id, r)| {
            let section = board.sections.iter().find(|s| s.id == id)?;
            Some(Request::BoardSaveSection {
                project_id: board.project.id.clone(),
                section: BoardSection {
                    x: r.x,
                    y: r.y,
                    w: Some(r.w),
                    h: Some(r.h),
                    ..section.clone()
                },
            })
        })
        .collect()
}

/// MOB-223: a corner dragged, the opposite corner kept, no smaller than
/// the Mac lets each be: a note 120 square (to the core's 1200), a shape
/// or picture 16 (to 4000), a frame 200 × 120, an expanded card 360 × 240
/// (to 4000), a view 240 × 160 (to 2400 × 1800). What's resized goes as
/// the Mac saves it, and a frame it's in grows round it (FRAME-016).
fn resize(
    board: &BoardSnapshot,
    things: &Things,
    id: &str,
    corner: Corner,
    dx: f64,
    dy: f64,
) -> Result<Vec<Request>, BoardError> {
    let project_id = board.project.id.clone();
    let Some((kind, was)) = things.get(id) else {
        return Err(refused("That isn’t on the board any more."));
    };
    let expanded = |id: &str| {
        board
            .cards
            .iter()
            .any(|c| c.node.session_id == id && nodus_board::geometry::is_expanded(Some(&c.node)))
    };
    let ((min_w, min_h), (max_w, max_h)) = match kind {
        Kind::Note => ((NOTE_MIN, NOTE_MIN), (1200.0, 1200.0)),
        Kind::Shape => ((SHAPE_MIN, SHAPE_MIN), (SHAPE_MAX, SHAPE_MAX)),
        Kind::Frame => ((FRAME_MIN_W, FRAME_MIN_H), (FRAME_MAX, FRAME_MAX)),
        Kind::Card if expanded(id) => ((EXPANDED_MIN_W, EXPANDED_MIN_H), (4000.0, 4000.0)),
        Kind::View => (
            (nodus_board::geometry::VIEW_MIN_W, nodus_board::geometry::VIEW_MIN_H),
            (nodus_board::geometry::VIEW_MAX_W, nodus_board::geometry::VIEW_MAX_H),
        ),
        _ => return Err(refused("That can’t be resized.")),
    };
    let left = matches!(corner, Corner::TopLeft | Corner::BottomLeft);
    let top = matches!(corner, Corner::TopLeft | Corner::TopRight);
    let w = js::round((if left { was.w - dx } else { was.w + dx }).clamp(min_w, max_w));
    let h = js::round((if top { was.h - dy } else { was.h + dy }).clamp(min_h, max_h));
    let r = Rect {
        x: js::round(if left { was.x + was.w - w } else { was.x }),
        y: js::round(if top { was.y + was.h - h } else { was.y }),
        w,
        h,
    };
    let mut requests = vec![match kind {
        Kind::Note => {
            let note = board.notes.iter().find(|n| n.id == id).expect("a free note is a note");
            Request::BoardSaveNote {
                project_id,
                note: BoardNote {
                    x: r.x,
                    y: r.y,
                    w: Some(r.w),
                    h: Some(r.h),
                    ..note.clone()
                },
            }
        }
        Kind::Shape => {
            let shape = board.shapes.iter().find(|s| s.id == id).expect("a shape is a shape");
            Request::BoardSaveShapes {
                project_id,
                shapes: vec![BoardShape {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    ..shape.clone()
                }],
            }
        }
        Kind::Frame => {
            let section = board
                .sections
                .iter()
                .find(|s| s.id == id)
                .expect("a frame is a section");
            Request::BoardSaveSection {
                project_id,
                section: BoardSection {
                    x: r.x,
                    y: r.y,
                    w: Some(r.w),
                    h: Some(r.h),
                    ..section.clone()
                },
            }
        }
        Kind::Card => Request::BoardSaveNodes {
            project_id,
            patches: vec![NodePatch {
                session_id: id.to_owned(),
                x: Some(r.x),
                y: Some(r.y),
                w: Some(r.w),
                h: Some(r.h),
                ..NodePatch::default()
            }],
        },
        Kind::View => Request::ViewsSave {
            project_id,
            patch: ViewPatch {
                id: id.to_owned(),
                x: Some(r.x),
                y: Some(r.y),
                w: Some(r.w),
                h: Some(r.h),
                title: None,
                starts_sessions: None,
            },
        },
        Kind::Rail => unreachable!("rails aren't resized"),
    }];
    if kind != Kind::Frame {
        let frames: Vec<(String, Rect)> = things
            .all
            .iter()
            .filter(|(_, k, _)| *k == Kind::Frame)
            .map(|(id, _, r)| (id.clone(), *r))
            .collect();
        requests.extend(grown(board, &frames, &[(was, r)]));
    }
    Ok(requests)
}

/// MOB-224: Delete, as the Mac's does it. A note goes (its links with it,
/// as the core prunes them), a shape or picture with its links, a link, a
/// frame (what's in it stays), an ink stroke; a card is archived, to the
/// top of the archive's stack. A terminal, a view, a rail or a ticket
/// isn't deleted from an iPad.
fn remove(board: &BoardSnapshot, id: &str) -> Result<Vec<Request>, BoardError> {
    let project_id = board.project.id.clone();
    let ids = vec![id.to_owned()];
    if board.notes.iter().any(|n| n.id == id) {
        return Ok(vec![Request::BoardRemoveNotes {
            project_id,
            note_ids: ids,
        }]);
    }
    if board.shapes.iter().any(|s| s.id == id) {
        let links: Vec<String> = board
            .links
            .iter()
            .filter(|l| l.touches(id))
            .map(|l| l.id.clone())
            .collect();
        let mut requests = Vec::new();
        if !links.is_empty() {
            requests.push(Request::BoardRemoveLinks {
                project_id: project_id.clone(),
                ids: links,
            });
        }
        requests.push(Request::BoardRemoveShapes { project_id, ids });
        return Ok(requests);
    }
    if board.links.iter().any(|l| l.id == id) {
        return Ok(vec![Request::BoardRemoveLinks { project_id, ids }]);
    }
    if board.sections.iter().any(|s| s.id == id) {
        return Ok(vec![Request::BoardRemoveSection {
            project_id,
            section_id: id.to_owned(),
        }]);
    }
    if board.ink.iter().any(|s| s.id == id) {
        return Ok(vec![Request::BoardRemoveInk { project_id, ids }]);
    }
    if let Some(card) = board.cards.iter().find(|c| c.node.session_id == id && !c.node.archived) {
        if cards::is_terminal(card) {
            return Err(refused("A terminal is closed on the Mac."));
        }
        return Ok(vec![Request::BoardSaveNodes {
            project_id,
            patches: vec![NodePatch {
                session_id: id.to_owned(),
                x: Some(board.archive.x + ARCHIVE_PAD),
                y: Some(board.archive.y + ARCHIVE_HEADER_H),
                archived: Some(true),
                ..NodePatch::default()
            }],
        }]);
    }
    Err(refused("That can’t be deleted here."))
}

/// MOB-227: a note's or shape's words.
fn words(board: &BoardSnapshot, id: &str, text: String) -> Result<Vec<Request>, BoardError> {
    let project_id = board.project.id.clone();
    if let Some(note) = board.notes.iter().find(|n| n.id == id) {
        return Ok(vec![Request::BoardSaveNote {
            project_id,
            note: BoardNote {
                text: js::slice_utf16(&text, 0, NOTE_MAX_CHARS),
                ..note.clone()
            },
        }]);
    }
    if let Some(shape) = board.shapes.iter().find(|s| s.id == id && s.kind.has_text()) {
        return Ok(vec![Request::BoardSaveShapes {
            project_id,
            shapes: vec![BoardShape { text, ..shape.clone() }],
        }]);
    }
    Err(refused("Only a note or a shape has words."))
}

/// MOB-231: the strokes the eraser's path touches, by the Mac's eraser: 6
/// screen points round it, its path tried every half of that, a stroke hit
/// as the Mac hits it (`hit_stroke`).
fn erased(board: &BoardSnapshot, points: &[f64], zoom: f64) -> Vec<String> {
    if zoom.is_nan() || zoom <= 0.0 {
        return Vec::new();
    }
    let tolerance = HIT_PX / zoom;
    let step = (tolerance / 2.0).max(0.5);
    let pts: Vec<Pt> = points.as_chunks::<2>().0.iter().map(|p| [p[0], p[1]]).collect();
    let mut tried: Vec<Pt> = pts.first().copied().into_iter().collect();
    for pair in pts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let steps = (ink_draw::distance(a, b) / step).ceil().max(1.0) as usize;
        tried.extend((1..=steps).map(|i| {
            let t = i as f64 / steps as f64;
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
        }));
    }
    board
        .ink
        .iter()
        .filter(|s| {
            tried
                .iter()
                .any(|&p| ink_draw::hit_stroke(s, p, tolerance, &ink_draw::fallback_width))
        })
        .map(|s| s.id.clone())
        .collect()
}

// ---- Calls made on the board, as the core makes them

/// Makes `request` on `board`, as the core applies it, and gives the calls
/// that take it back, worked out from the board before.
fn apply(board: &mut BoardSnapshot, request: &Request, now: f64) -> Vec<Request> {
    let project_id = board.project.id.clone();
    match request {
        Request::BoardSaveNodes { patches, .. } => {
            let mut back = Vec::new();
            for patch in patches {
                let Some(card) = board.cards.iter_mut().find(|c| c.node.session_id == patch.session_id) else {
                    continue;
                };
                let node = &mut card.node;
                let mut was = NodePatch {
                    session_id: patch.session_id.clone(),
                    ..NodePatch::default()
                };
                if let Some(x) = patch.x.filter(|x| x.is_finite()) {
                    was.x = Some(node.x);
                    node.x = x;
                }
                if let Some(y) = patch.y.filter(|y| y.is_finite()) {
                    was.y = Some(node.y);
                    node.y = y;
                }
                if patch.w.is_some() || patch.h.is_some() {
                    let size = card_size(Some(node));
                    if let Some(w) = patch.w {
                        was.w = Some(size.w);
                        node.w = Some(clamp_size(w));
                    }
                    if let Some(h) = patch.h {
                        was.h = Some(size.h);
                        node.h = Some(clamp_size(h));
                    }
                }
                if let Some(section) = &patch.section_id {
                    was.section_id = Some(node.section_id.clone());
                    node.section_id = section.clone();
                }
                if let Some(expanded) = patch.expanded {
                    was.expanded = Some(node.expanded.unwrap_or(false));
                    node.expanded = expanded.then_some(true);
                }
                if let Some(archived) = patch.archived.filter(|a| *a != node.archived) {
                    was.archived = Some(node.archived);
                    if archived {
                        // The core takes an archived card out of its frame,
                        // and folds it (`save_nodes`).
                        was.section_id.get_or_insert(node.section_id.clone());
                        was.expanded.get_or_insert(node.expanded.unwrap_or(false));
                        node.section_id = None;
                        node.expanded = None;
                        node.archived_at = Some(now);
                    }
                    node.archived = archived;
                }
                back.push(was);
            }
            if back.is_empty() {
                return Vec::new();
            }
            vec![Request::BoardSaveNodes {
                project_id,
                patches: back,
            }]
        }
        Request::BoardSaveNote { note, .. } => {
            let mut kept = note.clone();
            kept.x = js::round(kept.x);
            kept.y = js::round(kept.y);
            kept.w = kept.w.map(clamp_note_size);
            kept.h = kept.h.map(clamp_note_size);
            match board.notes.iter_mut().find(|n| n.id == note.id) {
                Some(old) => {
                    kept.created_at = old.created_at;
                    let was = std::mem::replace(old, kept);
                    vec![Request::BoardSaveNote { project_id, note: was }]
                }
                None => {
                    board.notes.push(kept);
                    vec![Request::BoardRemoveNotes {
                        project_id,
                        note_ids: vec![note.id.clone()],
                    }]
                }
            }
        }
        Request::BoardRemoveNotes { note_ids, .. } => {
            let gone = take(&mut board.notes, |n| note_ids.contains(&n.id));
            let mut back: Vec<Request> = gone
                .into_iter()
                .map(|note| Request::BoardSaveNote {
                    project_id: project_id.clone(),
                    note,
                })
                .collect();
            back.extend(relinked(board));
            back
        }
        Request::BoardSaveShapes { shapes: saved, .. } => {
            let mut olds = Vec::new();
            let mut new = Vec::new();
            for shape in saved.iter().filter_map(shapes::clean_shape) {
                match board.shapes.iter_mut().find(|s| s.id == shape.id) {
                    Some(old) => {
                        let kept = BoardShape {
                            created_at: old.created_at,
                            by: old.by.clone(),
                            extra: old.extra.clone(),
                            ..shape
                        };
                        olds.push(std::mem::replace(old, kept));
                    }
                    None => {
                        new.push(shape.id.clone());
                        board.shapes.push(shape);
                    }
                }
            }
            let mut back = Vec::new();
            if !new.is_empty() {
                back.push(Request::BoardRemoveShapes {
                    project_id: project_id.clone(),
                    ids: new,
                });
            }
            if !olds.is_empty() {
                back.push(Request::BoardSaveShapes {
                    project_id,
                    shapes: olds,
                });
            }
            back
        }
        Request::BoardRemoveShapes { ids, .. } => {
            let gone = take(&mut board.shapes, |s| ids.contains(&s.id));
            let mut back = Vec::new();
            if !gone.is_empty() {
                back.push(Request::BoardSaveShapes {
                    project_id,
                    shapes: gone,
                });
            }
            back.extend(relinked(board));
            back
        }
        Request::BoardSaveLinks { links, .. } => {
            let mut olds = Vec::new();
            let mut new = Vec::new();
            for link in links.iter().filter_map(shapes::clean_link) {
                match board.links.iter_mut().find(|l| l.id == link.id) {
                    Some(old) => {
                        let kept = BoardLink {
                            created_at: old.created_at,
                            by: old.by.clone(),
                            transfer: old.transfer,
                            extra: old.extra.clone(),
                            ..link
                        };
                        olds.push(std::mem::replace(old, kept));
                    }
                    None => {
                        new.push(link.id.clone());
                        board.links.push(link);
                    }
                }
            }
            let mut back = Vec::new();
            if !new.is_empty() {
                back.push(Request::BoardRemoveLinks {
                    project_id: project_id.clone(),
                    ids: new,
                });
            }
            if !olds.is_empty() {
                back.push(Request::BoardSaveLinks {
                    project_id,
                    links: olds,
                });
            }
            back
        }
        Request::BoardRemoveLinks { ids, .. } => {
            let gone = take(&mut board.links, |l| ids.contains(&l.id));
            if gone.is_empty() {
                return Vec::new();
            }
            vec![Request::BoardSaveLinks {
                project_id,
                links: gone,
            }]
        }
        Request::BoardSaveSection { section, .. } => {
            let mut kept = section.clone();
            if let (Some(w), Some(h)) = (kept.w, kept.h) {
                let (w, h) = nodus_board::frames::clamp_frame(w, h).unwrap_or((w, h));
                (kept.w, kept.h) = (Some(w), Some(h));
            }
            match board.sections.iter_mut().find(|s| s.id == section.id) {
                Some(old) => {
                    kept.created_at = old.created_at;
                    let was = std::mem::replace(old, kept);
                    vec![Request::BoardSaveSection {
                        project_id,
                        section: was,
                    }]
                }
                None => {
                    board.sections.push(kept);
                    vec![Request::BoardRemoveSection {
                        project_id,
                        section_id: section.id.clone(),
                    }]
                }
            }
        }
        Request::BoardRemoveSection { section_id, .. } => {
            let gone = take(&mut board.sections, |s| &s.id == section_id);
            let mut back: Vec<Request> = gone
                .into_iter()
                .map(|section| Request::BoardSaveSection {
                    project_id: project_id.clone(),
                    section,
                })
                .collect();
            let mut named = Vec::new();
            for card in &mut board.cards {
                if card.node.section_id.as_deref() == Some(section_id) {
                    card.node.section_id = None;
                    named.push(NodePatch {
                        session_id: card.node.session_id.clone(),
                        section_id: Some(Some(section_id.clone())),
                        ..NodePatch::default()
                    });
                }
            }
            if !named.is_empty() {
                back.push(Request::BoardSaveNodes {
                    project_id,
                    patches: named,
                });
            }
            back
        }
        Request::BoardAddInk { strokes, .. } => {
            let mut olds = Vec::new();
            let mut new = Vec::new();
            for stroke in strokes {
                match board.ink.iter_mut().find(|s| s.id == stroke.id) {
                    Some(old) => olds.push(std::mem::replace(old, stroke.clone())),
                    None => {
                        new.push(stroke.id.clone());
                        board.ink.push(stroke.clone());
                    }
                }
            }
            let mut back = Vec::new();
            if !new.is_empty() {
                back.push(Request::BoardRemoveInk {
                    project_id: project_id.clone(),
                    ids: new,
                });
            }
            if !olds.is_empty() {
                back.push(Request::BoardAddInk {
                    project_id,
                    strokes: olds,
                });
            }
            back
        }
        Request::BoardRemoveInk { ids, .. } => {
            let gone = take(&mut board.ink, |s| ids.contains(&s.id));
            if gone.is_empty() {
                return Vec::new();
            }
            vec![Request::BoardAddInk {
                project_id,
                strokes: gone,
            }]
        }
        Request::ViewsSave { patch, .. } => {
            let Some(view) = board.views.iter_mut().find(|v| v.id == patch.id) else {
                return Vec::new();
            };
            let size = view_size(view);
            let was = ViewPatch {
                id: patch.id.clone(),
                x: patch.x.map(|_| view.x),
                y: patch.y.map(|_| view.y),
                w: patch.w.map(|_| size.w),
                h: patch.h.map(|_| size.h),
                title: patch.title.as_ref().map(|_| view.title.clone()),
                starts_sessions: None,
            };
            if let Some(x) = patch.x {
                view.x = js::round(x);
            }
            if let Some(y) = patch.y {
                view.y = js::round(y);
            }
            if let Some(w) = patch.w {
                view.w = Some(js::round(
                    w.clamp(nodus_board::geometry::VIEW_MIN_W, nodus_board::geometry::VIEW_MAX_W),
                ));
            }
            if let Some(h) = patch.h {
                view.h = Some(js::round(
                    h.clamp(nodus_board::geometry::VIEW_MIN_H, nodus_board::geometry::VIEW_MAX_H),
                ));
            }
            if let Some(title) = &patch.title {
                view.title.clone_from(title);
            }
            vec![Request::ViewsSave { project_id, patch: was }]
        }
        Request::RailsChange { rail_id, patch, .. } => {
            let Some(rail) = board.rails.iter_mut().find(|r| &r.id == rail_id) else {
                return Vec::new();
            };
            let mut was = Map::new();
            if let Some(x) = patch.get("x").and_then(Value::as_f64) {
                was.insert("x".into(), json!(rail.x));
                rail.x = x;
            }
            if let Some(y) = patch.get("y").and_then(Value::as_f64) {
                was.insert("y".into(), json!(rail.y));
                rail.y = y;
            }
            vec![Request::RailsChange {
                project_id,
                rail_id: rail_id.clone(),
                patch: Value::Object(was),
            }]
        }
        _ => Vec::new(),
    }
}

/// Takes the items `gone` picks out of `list`, in their order.
fn take<T>(list: &mut Vec<T>, gone: impl Fn(&T) -> bool) -> Vec<T> {
    let mut taken = Vec::new();
    let mut kept = Vec::new();
    for item in list.drain(..) {
        if gone(&item) {
            taken.push(item);
        } else {
            kept.push(item);
        }
    }
    *list = kept;
    taken
}

/// The core drops the links whose ends nothing holds any more
/// (`shapes::prune_links`): they go here too, and come back with what held
/// them.
fn relinked(board: &mut BoardSnapshot) -> Vec<Request> {
    let held: HashSet<String> = board
        .cards
        .iter()
        .map(|c| c.node.session_id.clone())
        .chain(board.notes.iter().map(|n| n.id.clone()))
        .chain(board.views.iter().map(|v| v.id.clone()))
        .chain(board.shapes.iter().map(|s| s.id.clone()))
        .chain(board.rails.iter().map(|r| r.id.clone()))
        .chain(board.docs.iter().map(|d| d.id.clone()))
        .collect();
    let end_held = |end: &LinkEnd| end.node.as_ref().is_none_or(|id| held.contains(id));
    let gone = take(&mut board.links, |l| !(end_held(&l.from) && end_held(&l.to)));
    if gone.is_empty() {
        return Vec::new();
    }
    vec![Request::BoardSaveLinks {
        project_id: board.project.id.clone(),
        links: gone,
    }]
}

#[cfg(test)]
mod tests;
