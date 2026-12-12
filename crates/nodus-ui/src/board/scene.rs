//! The board's scene: which nodes React Flow drew, where, how big, in which
//! order and with which flags. A port of `buildNodes` (BoardView.tsx) with
//! `buildSectionNodes`, `buildPadNodes`, `buildNoteNodes` and
//! `buildViewNodes` (BOARD-007…BOARD-024): rebuilt from each board snapshot,
//! keeping each node's local state (selection) and, for nodes being dragged,
//! resized or held busy, their live position.

use std::collections::{HashMap, HashSet};

use nodus_board::geometry::{CARD_H, NOTE_H, NOTE_W, Point, Size, note_pad_rect, note_size, view_size};
use nodus_board::rails::order::Tickets;
use nodus_board::rails::{loose, stations};
use nodus_domain::{BoardRail, BoardSnapshot, Rect, SessionStatus};

use super::layout::{
    ARCHIVE_ID, NOTEPAD_ID, STACK_DEPTH, card_size, is_expanded, pad_sheet_spot, section_status, section_views,
    split_notes, stack_result_spot, stack_results_band, stack_top,
};
use super::nodes::{StackPlace, StackStyle};

/// How long a card keeps flying after the stack deals it out or takes it back.
pub const FLIGHT_MS: f64 = 700.0;
/// Z-order of the open archive panel, above every card on the board.
pub const RAISED_Z: i32 = 1500;
/// How far a result cut off at the panel's edge still shows its shadow.
pub const CLIP_BLEED: f64 = 24.0;
/// What a selected node's z-index gains (`elevateNodesOnSelect`).
pub const SELECTED_Z: i32 = 1000;

/// What a node is.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeKind {
    Archive {
        count: usize,
    },
    Pad,
    /// Index into the board's sections (frames), how many things are in it
    /// and the status of the sessions among them.
    Section {
        index: usize,
        count: usize,
        status: Option<SessionStatus>,
    },
    /// Index into the board's cards.
    Card {
        index: usize,
        stack: Option<StackStyle>,
        matched: Option<Vec<usize>>,
    },
    /// Index into the board's views.
    View {
        index: usize,
    },
    /// Index into the board's notes; the pad's top sheet has none.
    Note {
        index: Option<usize>,
    },
    /// Index into the board's shapes (SHAPE-001).
    Shape {
        index: usize,
    },
    /// Index into the board's scheduled actions' tiles (SCHED-030).
    Tile {
        index: usize,
    },
    /// Index into the board's goals (GOAL-030).
    Goal {
        index: usize,
    },
    /// Index into the board's docs (DOC-020).
    Doc {
        index: usize,
    },
    /// Index into the board's rails (RAIL-020): an area under the cards,
    /// drawn as tall as its stations need (RAIL-029).
    Rail {
        index: usize,
    },
    /// Index into the board's tickets, for one loose on the board, on no
    /// rail (TICKET-030): its chip.
    Ticket {
        index: usize,
    },
    /// Index into the board's consultants (CONS-055): its card.
    Consultant {
        index: usize,
    },
}

/// One node as React Flow held it.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowNode {
    pub id: String,
    pub kind: NodeKind,
    /// Top-left, flow units.
    pub position: Point,
    pub size: Size,
    pub hidden: bool,
    /// The node's own z-index (selection adds [`SELECTED_Z`]).
    pub z: i32,
    pub draggable: bool,
    pub selectable: bool,
    pub selected: bool,
    /// Being dragged right now.
    pub dragging: bool,
    /// A result cut off at the panel's edges: (top, bottom) insets in flow
    /// units, negative to let the shadow bleed (`clip-path: inset(…)`).
    pub clip: Option<(f64, f64)>,
}

impl FlowNode {
    /// z-index as drawn. RAIL-020: a selected rail stays under the things
    /// on the board.
    pub fn z_drawn(&self) -> i32 {
        let raised = self.selected && !matches!(self.kind, NodeKind::Rail { .. });
        self.z + if raised { SELECTED_Z } else { 0 }
    }

    pub fn rect(&self) -> Rect {
        Rect {
            x: self.position.x,
            y: self.position.y,
            w: self.size.w,
            h: self.size.h,
        }
    }

    pub fn is_card(&self) -> bool {
        matches!(self.kind, NodeKind::Card { .. })
    }

    pub fn card_index(&self) -> Option<usize> {
        match self.kind {
            NodeKind::Card { index, .. } => Some(index),
            _ => None,
        }
    }

    pub fn is_draft(&self) -> bool {
        matches!(self.kind, NodeKind::Note { index: None })
    }

    pub fn shape_index(&self) -> Option<usize> {
        match self.kind {
            NodeKind::Shape { index } => Some(index),
            _ => None,
        }
    }

    pub fn rail_index(&self) -> Option<usize> {
        match self.kind {
            NodeKind::Rail { index } => Some(index),
            _ => None,
        }
    }

    pub fn is_ticket(&self) -> bool {
        matches!(self.kind, NodeKind::Ticket { .. })
    }
}

/// The archive stack as laid out for one build.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StackView {
    /// Cards fanned out of the stack, in slot order, with the title
    /// characters the search matched.
    pub results: Vec<(String, Option<Vec<usize>>)>,
    /// Archived cards left in the stack, top first.
    pub pile: Vec<String>,
    pub open: bool,
    /// The panel floats above the board (while open, and while closing).
    pub raised: bool,
    /// The stack (or the open panel) as drawn.
    pub zone: Rect,
    pub scroll: f64,
    pub scrollable: bool,
}

/// A card mid-animation (`Flight` in BoardView.tsx).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Flight {
    /// Keep drawing a card that has gone under the stack until it lands.
    Sink { until: f64 },
    /// A card that was hidden in the stack plays its fly-out from the stack top.
    Rise { until: f64, from: Point },
}

impl Flight {
    pub fn until(&self) -> f64 {
        match *self {
            Self::Sink { until } | Self::Rise { until, .. } => until,
        }
    }
}

/// What the canvas holds besides the snapshot.
pub struct BuildInput<'a> {
    pub board: &'a BoardSnapshot,
    /// The scene as last built, with its live positions and selection.
    pub prev: &'a [FlowNode],
    /// Nodes that keep their live position while the store changes under them.
    pub busy: &'a HashSet<String>,
    pub archive_busy: bool,
    /// Live boxes of nodes being resized.
    pub held: &'a HashMap<String, Rect>,
    pub stack: &'a StackView,
    pub flights: &'a mut HashMap<String, Flight>,
    /// Milliseconds, on the canvas's monotonic clock.
    pub now: f64,
    pub draft_id: &'a str,
    /// What the session window shows: a doc there is drawn compact (DOC-035).
    pub in_window: &'a [String],
    /// The docs whose Claude shows beside them, wider open (DOC-031).
    pub with_claude: &'a HashSet<String>,
    /// The docs with a comment being written, whose margin shows (DOC-111).
    pub drafting: &'a HashSet<String>,
    /// TICKET-066, RAIL-025: what each rail shows besides its tickets: the
    /// chips of tickets Claude is preparing for it, and an exception's line
    /// the board doesn't keep, by its id; its stations make room for them.
    pub extras: &'a HashMap<String, stations::Extras>,
}

/// `buildNodes` (BOARD-007): archive, pad, sections, cards, views, shapes
/// (SHAPE-001), free notes, the pad's top sheet.
pub fn build_nodes(input: BuildInput<'_>) -> Vec<FlowNode> {
    let BuildInput {
        board,
        prev,
        busy,
        archive_busy,
        held,
        stack,
        flights,
        now,
        draft_id,
        in_window,
        with_claude,
        drafting,
        extras,
    } = input;
    let prev_by_id: HashMap<&str, &FlowNode> = prev.iter().map(|n| (n.id.as_str(), n)).collect();
    let archived_count = board.cards.iter().filter(|c| c.node.archived).count();
    let selected_of = |id: &str| prev_by_id.get(id).is_some_and(|p| p.selected);
    let dragging_of = |id: &str| prev_by_id.get(id).is_some_and(|p| p.dragging);

    let mut out = Vec::new();

    // BOARD-008: the archive frame.
    let pa = prev_by_id.get(ARCHIVE_ID);
    let keep_archive = pa.is_some_and(|p| archive_busy || p.dragging);
    out.push(FlowNode {
        id: ARCHIVE_ID.into(),
        kind: NodeKind::Archive { count: archived_count },
        position: match pa {
            Some(p) if keep_archive => p.position,
            _ => Point {
                x: stack.zone.x,
                y: stack.zone.y,
            },
        },
        size: Size {
            w: stack.zone.w,
            h: stack.zone.h,
        },
        hidden: false,
        z: if stack.raised { RAISED_Z } else { -1 },
        draggable: true,
        selectable: false,
        selected: false,
        dragging: dragging_of(ARCHIVE_ID),
        clip: None,
    });

    // BOARD-021: the pad.
    let pad = note_pad_rect(board.archive);
    let pp = prev_by_id.get(NOTEPAD_ID);
    out.push(FlowNode {
        id: NOTEPAD_ID.into(),
        kind: NodeKind::Pad,
        position: match pp {
            Some(p) if busy.contains(NOTEPAD_ID) => p.position,
            _ => Point { x: pad.x, y: pad.y },
        },
        size: Size { w: pad.w, h: pad.h },
        hidden: false,
        z: -1,
        draggable: false,
        selectable: false,
        selected: false,
        dragging: false,
        clip: None,
    });

    // BOARD-020, FRAME-001: frames, oldest first.
    let (free_notes, _) = split_notes(&board.notes, &board.cards);
    let tickets = Tickets::new(&board.tickets);
    let extras_of = |id: &str| extras.get(id).copied().unwrap_or_default();
    let drawn = |r: &BoardRail| {
        let l = stations::layout_with(r, &tickets, extras_of(&r.id));
        Size {
            w: l.width,
            h: l.height,
        }
    };
    let rails: Vec<Rect> = board
        .rails
        .iter()
        .map(|r| {
            let size = drawn(r);
            Rect {
                x: r.x,
                y: r.y,
                w: size.w,
                h: size.h,
            }
        })
        .collect();
    for (index, view) in section_views(&board.sections, &board.cards).into_iter().enumerate() {
        let id = view.section.id.clone();
        let p = prev_by_id.get(id.as_str());
        let live = held.get(&id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&id));
        let status = section_status(view.members.iter().map(|&i| &board.cards[i]));
        // FRAME-011: everything in it, cards with notes, views, shapes,
        // docs and rails.
        let inside = |r: Rect| super::layout::holds_centre(view.frame, r);
        let count = view.members.len()
            + free_notes
                .iter()
                .filter(|n| inside(super::layout::rect_at(Point { x: n.x, y: n.y }, note_size(n))))
                .count()
            + board
                .views
                .iter()
                .filter(|v| inside(super::layout::rect_at(Point { x: v.x, y: v.y }, view_size(v))))
                .count()
            + board.shapes.iter().filter(|s| inside(s.rect())).count()
            + board.docs.iter().filter(|d| inside(d.rect())).count()
            + rails.iter().filter(|r| inside(**r)).count();
        out.push(FlowNode {
            kind: NodeKind::Section { index, count, status },
            position: match (live, p) {
                (Some(r), _) => Point { x: r.x, y: r.y },
                (None, Some(p)) if held_here => p.position,
                _ => Point {
                    x: view.frame.x,
                    y: view.frame.y,
                },
            },
            size: live.map_or(
                Size {
                    w: view.frame.w,
                    h: view.frame.h,
                },
                |r| Size { w: r.w, h: r.h },
            ),
            hidden: false,
            z: -2,
            draggable: true,
            selectable: false,
            selected: false,
            dragging: dragging_of(&id),
            clip: None,
            id,
        });
    }

    // RAIL-020, RAIL-029: rails, areas over the frames and under the cards,
    // each as tall as its stations need at the width it's drawn (live while
    // it's resized, RAIL-028), and at least 220 wide.
    for (index, rail) in board.rails.iter().enumerate() {
        let p = prev_by_id.get(rail.id.as_str());
        let live = held.get(&rail.id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&rail.id));
        let shown = live.map(|r| BoardRail {
            w: r.w,
            h: r.h,
            ..rail.clone()
        });
        let size = match &shown {
            Some(shown) => drawn(shown),
            None => Size {
                w: rails[index].w,
                h: rails[index].h,
            },
        };
        out.push(FlowNode {
            id: rail.id.clone(),
            kind: NodeKind::Rail { index },
            position: match (live, p) {
                (Some(r), _) => Point { x: r.x, y: r.y },
                (None, Some(p)) if held_here => p.position,
                _ => Point { x: rail.x, y: rail.y },
            },
            size,
            hidden: false,
            z: -1,
            draggable: true,
            selectable: true,
            selected: selected_of(&rail.id),
            dragging: dragging_of(&rail.id),
            clip: None,
        });
    }

    // BOARD-009…BOARD-019: cards.
    let top = stack_top(board.archive);
    let (band_top, band_bottom) = stack_results_band(board.archive);
    let base = if stack.raised { RAISED_Z } else { 0 };
    for (index, card) in board.cards.iter().enumerate() {
        let id = card.node.session_id.as_str();
        let p = prev_by_id.get(id).copied();
        let folded = card.node.archived;
        let result = if folded {
            stack.results.iter().position(|(rid, _)| rid == id)
        } else {
            None
        };
        let matched = result.and_then(|slot| stack.results[slot].1.clone());
        // BOARD-011: depth is the place in the pile (results left out).
        let depth = stack.pile.iter().position(|pid| pid == id).unwrap_or(0);
        let live = held.get(id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(id)) || live.is_some();
        let size = live.map_or_else(|| card_size(card), |r| Size { w: r.w, h: r.h });

        let mut position = Point {
            x: card.node.x,
            y: card.node.y,
        };
        // BOARD-010: the pile sits at the stack top whatever was stored;
        // results at their slots; a dragged, resized or busy card stays put.
        if let Some(slot) = result {
            position = stack_result_spot(board.archive, slot, stack.scroll);
        } else if folded {
            position = top;
        }
        if held_here {
            position = live.map_or_else(|| p.map_or(position, |p| p.position), |r| Point { x: r.x, y: r.y });
        }

        // BOARD-014: results past the band aren't drawn, ones across its edges are cut.
        let mut offscreen = false;
        let mut clip = None;
        if result.is_some() && !held_here {
            let cut_top = band_top - position.y;
            let cut_bottom = position.y + CARD_H - band_bottom;
            if cut_top >= CARD_H || cut_bottom >= CARD_H {
                offscreen = true;
            } else if cut_top > 0.0 || cut_bottom > 0.0 {
                clip = Some((cut_top.max(-CLIP_BLEED), cut_bottom.max(-CLIP_BLEED)));
            }
        }

        // BOARD-012, BOARD-013: deep pile cards hide, sinking first; cards
        // leaving the depths rise out of the stack.
        let flying = |flights: &mut HashMap<String, Flight>, sink: bool| {
            let f = flights.get(id).copied();
            let kind_ok = |f: &Flight| matches!((f, sink), (Flight::Sink { .. }, true) | (Flight::Rise { .. }, false));
            if let Some(f) = f
                && kind_ok(&f)
                && f.until() <= now
            {
                flights.remove(id);
            }
            f.is_some_and(|f| kind_ok(&f) && f.until() > now)
        };
        let hidden;
        if folded && result.is_none() && depth >= STACK_DEPTH {
            if matches!(flights.get(id), Some(Flight::Sink { .. })) {
                hidden = !flying(flights, true);
            } else if p.is_some_and(|p| !p.hidden) {
                flights.insert(id.to_owned(), Flight::Sink { until: now + FLIGHT_MS });
                hidden = false;
            } else {
                hidden = true;
            }
        } else {
            if matches!(flights.get(id), Some(Flight::Sink { .. })) {
                flights.remove(id);
            }
            hidden = offscreen;
            let was_result = p.is_some_and(|p| {
                matches!(
                    p.kind,
                    NodeKind::Card {
                        stack: Some(StackStyle {
                            place: StackPlace::Result { .. },
                            ..
                        }),
                        ..
                    }
                )
            });
            if p.is_some_and(|p| p.hidden) && !offscreen && !was_result {
                flights.insert(
                    id.to_owned(),
                    Flight::Rise {
                        until: now + FLIGHT_MS,
                        from: Point {
                            x: top.x - position.x,
                            y: top.y - position.y,
                        },
                    },
                );
            }
        }
        let rise = if flying(flights, false) {
            match flights.get(id) {
                Some(Flight::Rise { from, .. }) => Some(*from),
                _ => None,
            }
        } else {
            None
        };

        let stack_style = folded.then(|| StackStyle {
            place: match result {
                Some(slot) => StackPlace::Result { slot },
                None => StackPlace::Pile { depth },
            },
            rise: rise.map(|r| gpui::point(r.x as f32, r.y as f32)),
            nowheel: result.is_some() && stack.scrollable,
        });

        // BOARD-016.
        let z = if !folded {
            i32::from(is_expanded(card))
        } else if result.is_some() {
            base + 10
        } else {
            base + (STACK_DEPTH as i32 - depth as i32).max(0)
        };
        // BOARD-017: only the top card and the results can be grabbed.
        let draggable = !folded || result.is_some() || depth == 0;
        let selectable = !folded || result.is_some();
        out.push(FlowNode {
            id: id.to_owned(),
            kind: NodeKind::Card {
                index,
                stack: stack_style,
                matched,
            },
            position,
            size,
            hidden,
            z,
            draggable,
            selectable,
            selected: selectable && selected_of(id),
            dragging: dragging_of(id),
            clip,
        });
    }

    // BOARD-023: views, then free notes.
    for (index, view) in board.views.iter().enumerate() {
        let p = prev_by_id.get(view.id.as_str());
        let live = held.get(&view.id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&view.id));
        let size = live.map_or_else(|| view_size(view), |r| Size { w: r.w, h: r.h });
        out.push(FlowNode {
            id: view.id.clone(),
            kind: NodeKind::View { index },
            position: match (live, p) {
                (Some(r), _) => Point { x: r.x, y: r.y },
                (None, Some(p)) if held_here => p.position,
                _ => Point { x: view.x, y: view.y },
            },
            size,
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&view.id),
            dragging: dragging_of(&view.id),
            clip: None,
        });
    }
    // SCHED-030: scheduled actions' tiles, with the views.
    for (index, tile) in board.tiles.iter().enumerate() {
        let p = prev_by_id.get(tile.id.as_str());
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&tile.id));
        out.push(FlowNode {
            id: tile.id.clone(),
            kind: NodeKind::Tile { index },
            position: match p {
                Some(p) if held_here => p.position,
                _ => Point { x: tile.x, y: tile.y },
            },
            size: Size {
                w: nodus_domain::BoardTile::W,
                h: nodus_domain::BoardTile::H,
            },
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&tile.id),
            dragging: dragging_of(&tile.id),
            clip: None,
        });
    }
    // GOAL-030: goals' tiles, with the views.
    for (index, goal) in board.goals.iter().enumerate() {
        let p = prev_by_id.get(goal.id.as_str());
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&goal.id));
        out.push(FlowNode {
            id: goal.id.clone(),
            kind: NodeKind::Goal { index },
            position: match p {
                Some(p) if held_here => p.position,
                _ => Point { x: goal.x, y: goal.y },
            },
            size: Size {
                w: nodus_domain::BoardGoal::W,
                h: nodus_domain::BoardGoal::H,
            },
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&goal.id),
            dragging: dragging_of(&goal.id),
            clip: None,
        });
    }
    // CONS-055: consultants' cards, with the goals.
    for (index, consultant) in board.consultants.iter().enumerate() {
        let p = prev_by_id.get(consultant.id.as_str());
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&consultant.id));
        out.push(FlowNode {
            id: consultant.id.clone(),
            kind: NodeKind::Consultant { index },
            position: match p {
                Some(p) if held_here => p.position,
                _ => Point {
                    x: consultant.x,
                    y: consultant.y,
                },
            },
            size: Size {
                w: nodus_domain::BoardConsultant::W,
                h: nodus_domain::BoardConsultant::H,
            },
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&consultant.id),
            dragging: dragging_of(&consultant.id),
            clip: None,
        });
    }
    // DOC-020: doc cards, with cards, notes and views at z 0. DOC-030,
    // DOC-031: an open one is its open size and stacks above compact cards
    // (XCARD-032), unless it's in the session window (DOC-035).
    for (index, doc) in board.docs.iter().enumerate() {
        let p = prev_by_id.get(doc.id.as_str());
        let live = held.get(&doc.id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&doc.id));
        let open = doc.is_open() && !in_window.contains(&crate::terminal::panes::doc_pane(&doc.id));
        let (w, h) = if open {
            let (w, h) = doc.open_size();
            let claude = if with_claude.contains(&doc.id) {
                nodus_domain::BoardDoc::CLAUDE_W
            } else {
                0.0
            };
            // DOC-111: its comment margin, while it has a thread or one is
            // being written.
            let margin = if !doc.comments.is_empty() || drafting.contains(&doc.id) {
                nodus_domain::MARGIN_W
            } else {
                0.0
            };
            (w + margin + claude, h)
        } else {
            (nodus_domain::BoardDoc::W, nodus_domain::BoardDoc::H)
        };
        out.push(FlowNode {
            id: doc.id.clone(),
            kind: NodeKind::Doc { index },
            position: match (live, p) {
                (Some(r), _) if open => Point { x: r.x, y: r.y },
                (_, Some(p)) if held_here => p.position,
                _ => Point { x: doc.x, y: doc.y },
            },
            size: match live {
                Some(r) if open => Size { w: r.w, h: r.h },
                _ => Size { w, h },
            },
            hidden: false,
            z: i32::from(open),
            draggable: true,
            selectable: true,
            selected: selected_of(&doc.id),
            dragging: dragging_of(&doc.id),
            clip: None,
        });
    }
    // TICKET-030: loose tickets' chips, with the cards, views and docs.
    for (index, ticket) in board.tickets.iter().enumerate() {
        let Some(chip) = loose::chip_rect(ticket) else {
            continue;
        };
        let p = prev_by_id.get(ticket.id.as_str());
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&ticket.id));
        out.push(FlowNode {
            id: ticket.id.clone(),
            kind: NodeKind::Ticket { index },
            position: match p {
                Some(p) if held_here => p.position,
                _ => Point { x: chip.x, y: chip.y },
            },
            size: Size { w: chip.w, h: chip.h },
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&ticket.id),
            dragging: dragging_of(&ticket.id),
            clip: None,
        });
    }
    // SHAPE-001: shapes, oldest first, over the views and under the notes;
    // stickers with the notes, so one stuck on a card shows over it.
    for (index, shape) in board.shapes.iter().enumerate() {
        let p = prev_by_id.get(shape.id.as_str());
        let live = held.get(&shape.id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&shape.id));
        out.push(FlowNode {
            id: shape.id.clone(),
            kind: NodeKind::Shape { index },
            position: match (live, p) {
                (Some(r), _) => Point { x: r.x, y: r.y },
                (None, Some(p)) if held_here => p.position,
                _ => Point { x: shape.x, y: shape.y },
            },
            size: live.map_or(Size { w: shape.w, h: shape.h }, |r| Size { w: r.w, h: r.h }),
            hidden: false,
            z: 0,
            draggable: true,
            selectable: true,
            selected: selected_of(&shape.id),
            dragging: dragging_of(&shape.id),
            clip: None,
        });
    }
    for note in free_notes {
        let index = board.notes.iter().position(|n| std::ptr::eq(n, note));
        let p = prev_by_id.get(note.id.as_str());
        let live = held.get(&note.id);
        let held_here = p.is_some_and(|p| p.dragging || busy.contains(&note.id));
        let size = live.map_or_else(|| note_size(note), |r| Size { w: r.w, h: r.h });
        out.push(FlowNode {
            id: note.id.clone(),
            kind: NodeKind::Note { index },
            position: match (live, p) {
                (Some(r), _) => Point { x: r.x, y: r.y },
                (None, Some(p)) if held_here => p.position,
                _ => Point { x: note.x, y: note.y },
            },
            size,
            hidden: false,
            z: 2,
            draggable: true,
            selectable: true,
            selected: selected_of(&note.id),
            dragging: dragging_of(&note.id),
            clip: None,
        });
    }

    // BOARD-022: the pad's top sheet.
    let dp = prev_by_id.get(draft_id);
    let spot = pad_sheet_spot(pad);
    out.push(FlowNode {
        id: draft_id.to_owned(),
        kind: NodeKind::Note { index: None },
        position: match dp {
            Some(p) if p.dragging || busy.contains(draft_id) => p.position,
            _ => spot,
        },
        size: Size { w: NOTE_W, h: NOTE_H },
        hidden: false,
        z: 2,
        draggable: true,
        selectable: false,
        selected: false,
        dragging: dragging_of(draft_id),
        clip: None,
    });
    out
}

/// When the next flight lands, if any (BOARD-024): rebuild then (+20ms).
pub fn next_landing(flights: &HashMap<String, Flight>) -> Option<f64> {
    flights.values().map(Flight::until).reduce(f64::min)
}

/// The order nodes are drawn in: by z-index (selection included), then
/// document order. Returns indices into `nodes`, hidden ones left out.
pub fn paint_order(nodes: &[FlowNode]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..nodes.len()).filter(|&i| !nodes[i].hidden).collect();
    order.sort_by_key(|&i| nodes[i].z_drawn());
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::layout::{stack_rank, stack_zone};
    use nodus_domain::{BoardNode, BoardSection, FolderColor, Project, SessionCard};
    use serde_json::Map;

    fn card(id: &str, x: f64, y: f64, archived: bool, created: f64) -> SessionCard {
        SessionCard {
            node: BoardNode {
                session_id: id.into(),
                kind: None,
                x,
                y,
                archived,
                title: None,
                parents: None,
                created_by_app: None,
                run_of: None,
                expanded: None,
                view_of: None,
                auto_mode: None,
                from_view: None,
                created_at: created,
                w: None,
                h: None,
                archived_at: None,
                section_id: None,
                extra: Map::new(),
            },
            meta: None,
            status: SessionStatus::Done,
            live: false,
            agents: None,
            agent_count: None,
            edited_files: None,
            usage: None,
            servers: Vec::new(),
        }
    }

    fn board(cards: Vec<SessionCard>) -> BoardSnapshot {
        BoardSnapshot {
            project: Project {
                id: "p".into(),
                name: "p".into(),
                repo_path: "/r".into(),
                color: FolderColor::Blue,
                created_at: 0.0,
                opened_at: None,
                group_id: None,
                actions: None,
                focused: None,
                archived: None,
                server: None,
                worktrees: None,
                extra: Map::new(),
            },
            cards,
            archive: Rect {
                x: 0.0,
                y: 0.0,
                w: 344.0,
                h: 362.0,
            },
            sections: vec![],
            notes: vec![],
            views: vec![],
            ink: vec![],
            shapes: vec![],
            links: vec![],
            groups: vec![],
            talks: vec![],
            tiles: vec![],
            goals: vec![],
            coordinator: None,
            rails: vec![],
            tickets: vec![],
            docs: vec![],
            consultants: vec![],
            consults: vec![],
            viewport: None,
            offline: false,
        }
    }

    fn closed_stack(b: &BoardSnapshot) -> StackView {
        let mut archived: Vec<&SessionCard> = b.cards.iter().filter(|c| c.node.archived).collect();
        archived.sort_by(|a, b| stack_rank(b).partial_cmp(&stack_rank(a)).unwrap());
        StackView {
            results: vec![],
            pile: archived.iter().map(|c| c.node.session_id.clone()).collect(),
            open: false,
            raised: false,
            zone: stack_zone(b.archive, None),
            scroll: 0.0,
            scrollable: false,
        }
    }

    fn build(
        b: &BoardSnapshot,
        prev: &[FlowNode],
        stack: &StackView,
        flights: &mut HashMap<String, Flight>,
        now: f64,
    ) -> Vec<FlowNode> {
        build_nodes(BuildInput {
            board: b,
            prev,
            busy: &HashSet::new(),
            archive_busy: false,
            held: &HashMap::new(),
            stack,
            flights,
            now,
            draft_id: "draft",
            in_window: &[],
            with_claude: &HashSet::new(),
            drafting: &HashSet::new(),
            extras: &HashMap::new(),
        })
    }

    fn get<'a>(nodes: &'a [FlowNode], id: &str) -> &'a FlowNode {
        nodes.iter().find(|n| n.id == id).unwrap()
    }

    #[test]
    fn orders_the_scene_as_0_9_4_does() {
        let mut b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        b.sections.push(BoardSection {
            id: "s".into(),
            name: String::new(),
            color: FolderColor::Blue,
            x: 900.0,
            y: 0.0,
            w: None,
            h: None,
            created_at: 0.0,
            extra: Map::new(),
        });
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, [ARCHIVE_ID, NOTEPAD_ID, "s", "a", "draft"]);
        assert_eq!(get(&nodes, NOTEPAD_ID).position, Point { x: 0.0, y: 386.0 });
        assert_eq!(get(&nodes, "draft").position, Point { x: 64.0, y: 438.0 });
        assert_eq!(get(&nodes, "s").z, -2);
    }

    #[test]
    fn doc_020_doc_023_a_doc_is_a_thing_on_the_board_at_z_0() {
        let mut b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        b.docs.push(nodus_domain::BoardDoc {
            id: "d".into(),
            path: "docs/intent.md".into(),
            x: 900.0,
            y: 40.0,
            expanded: None,
            w: None,
            h: None,
            session_id: None,
            from: None,
            comments: Vec::new(),
            created_at: 1.0,
            extra: Map::new(),
        });
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let d = get(&nodes, "d");
        assert_eq!(d.kind, NodeKind::Doc { index: 0 });
        assert_eq!(d.position, Point { x: 900.0, y: 40.0 });
        assert_eq!(d.size, Size { w: 214.0, h: 160.0 });
        assert_eq!(d.z, 0);
        assert!(d.draggable && d.selectable);
        // Frames and groups take it, and links hold it (DOC-023).
        assert!(crate::board::frames::groupable(d));
        assert!(crate::board::shapes::attachable(d));
    }

    #[test]
    fn ticket_030_a_loose_ticket_is_its_chip_on_the_board() {
        let mut b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        let ticket = |id: &str, rail: &str, at: Option<(f64, f64)>| -> nodus_domain::BoardTicket {
            let mut t = serde_json::json!({
                "id": id, "number": 41, "title": "Export", "brief": "Export it.",
                "source": { "kind": "you" }, "rail": rail, "status": "waiting", "since": 0, "createdAt": 0,
            });
            if let Some((x, y)) = at {
                t["x"] = x.into();
                t["y"] = y.into();
            }
            serde_json::from_value(t).unwrap()
        };
        b.tickets = vec![ticket("on", "code", None), ticket("t", "", Some((900.0, 40.0)))];
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        assert!(nodes.iter().all(|n| n.id != "on"), "a rail draws its own tickets");
        let t = get(&nodes, "t");
        assert_eq!(t.kind, NodeKind::Ticket { index: 1 });
        assert_eq!(t.position, Point { x: 900.0, y: 40.0 });
        assert_eq!(t.size, Size { w: 124.0, h: 44.0 });
        assert_eq!(t.z, 0);
        assert!(t.draggable && t.selectable && t.is_ticket());
        // Not in frames or groups, and links don't hold it, for now.
        assert!(!crate::board::frames::groupable(t));
        assert!(!crate::board::shapes::attachable(t));
    }

    #[test]
    fn doc_030_doc_035_an_open_doc_is_its_open_size_above_cards_unless_in_a_pane() {
        let mut b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        b.docs.push(nodus_domain::BoardDoc {
            id: "d".into(),
            path: "docs/intent.md".into(),
            x: 900.0,
            y: 40.0,
            expanded: Some(true),
            w: None,
            h: None,
            session_id: None,
            from: None,
            comments: Vec::new(),
            created_at: 1.0,
            extra: Map::new(),
        });
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let d = get(&nodes, "d");
        assert_eq!(
            (d.position, d.size),
            (Point { x: 900.0, y: 40.0 }, Size { w: 620.0, h: 560.0 })
        );
        assert_eq!(d.z, 1, "above compact cards (XCARD-032)");
        // Resized (DOC-031), and while it's being resized.
        b.docs[0].w = Some(700.0);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        assert_eq!(get(&nodes, "d").size, Size { w: 700.0, h: 560.0 });
        let held = HashMap::from([(
            "d".to_owned(),
            Rect {
                x: 880.0,
                y: 40.0,
                w: 720.0,
                h: 500.0,
            },
        )]);
        let nodes = build_nodes(BuildInput {
            board: &b,
            prev: &[],
            busy: &HashSet::new(),
            archive_busy: false,
            held: &held,
            stack: &stack,
            flights: &mut HashMap::new(),
            now: 0.0,
            draft_id: "draft",
            in_window: &[],
            with_claude: &HashSet::new(),
            drafting: &HashSet::new(),
            extras: &HashMap::new(),
        });
        let d = get(&nodes, "d");
        assert_eq!((d.position.x, d.size.w, d.size.h), (880.0, 720.0, 500.0));
        // In a pane of the session window, its card is compact.
        let in_window = ["s1".to_owned(), "doc:d".to_owned()];
        let nodes = build_nodes(BuildInput {
            board: &b,
            prev: &[],
            busy: &HashSet::new(),
            archive_busy: false,
            held: &HashMap::new(),
            stack: &stack,
            flights: &mut HashMap::new(),
            now: 0.0,
            draft_id: "draft",
            in_window: &in_window,
            with_claude: &HashSet::new(),
            drafting: &HashSet::new(),
            extras: &HashMap::new(),
        });
        let d = get(&nodes, "d");
        assert_eq!((d.size, d.z), (Size { w: 214.0, h: 160.0 }, 0));
        // DOC-031: 300 wider than its text while its Claude shows beside it.
        let with_claude: HashSet<String> = ["d".to_owned()].into();
        let nodes = build_nodes(BuildInput {
            board: &b,
            prev: &[],
            busy: &HashSet::new(),
            archive_busy: false,
            held: &HashMap::new(),
            stack: &stack,
            flights: &mut HashMap::new(),
            now: 0.0,
            draft_id: "draft",
            in_window: &[],
            with_claude: &with_claude,
            drafting: &HashSet::new(),
            extras: &HashMap::new(),
        });
        assert_eq!(
            get(&nodes, "d").size,
            Size {
                w: 700.0 + 300.0,
                h: 560.0
            }
        );
        // DOC-031, DOC-111: 250 wider still while its comment margin shows:
        // a comment being written, or a thread.
        let drafting: HashSet<String> = ["d".to_owned()].into();
        let build = |b: &BoardSnapshot, drafting: &HashSet<String>| {
            build_nodes(BuildInput {
                board: b,
                prev: &[],
                busy: &HashSet::new(),
                archive_busy: false,
                held: &HashMap::new(),
                stack: &stack,
                flights: &mut HashMap::new(),
                now: 0.0,
                draft_id: "draft",
                in_window: &[],
                with_claude: &with_claude,
                drafting,
                extras: &HashMap::new(),
            })
        };
        let wide = Size {
            w: 700.0 + 250.0 + 300.0,
            h: 560.0,
        };
        assert_eq!(get(&build(&b, &drafting), "d").size, wide);
        let mut threaded = b.clone();
        threaded.docs[0].comments = vec![nodus_domain::DocComment {
            id: "c1".into(),
            anchor: nodus_domain::DocAnchor {
                text: "x".into(),
                before: String::new(),
                after: String::new(),
                line: 1,
            },
            text: "y".into(),
            at: 1.0,
            replies: vec![],
        }];
        assert_eq!(get(&build(&threaded, &HashSet::new()), "d").size, wide);
    }

    #[test]
    fn piles_archived_cards_at_the_stack_top_and_hides_the_deep_ones() {
        let cards: Vec<SessionCard> = (0..5)
            .map(|i| card(&format!("c{i}"), 900.0, 900.0, true, f64::from(i)))
            .collect();
        let b = board(cards);
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        // Newest first: c4 is the top card.
        let top = get(&nodes, "c4");
        assert_eq!(top.position, Point { x: 28.0, y: 52.0 });
        assert_eq!(
            (top.z, top.draggable, top.selectable, top.hidden),
            (3, true, false, false)
        );
        let second = get(&nodes, "c3");
        assert_eq!((second.z, second.draggable, second.hidden), (2, false, false));
        assert!(get(&nodes, "c1").hidden && get(&nodes, "c0").hidden);
    }

    #[test]
    fn sinks_a_card_pushed_deep_before_hiding_it() {
        let cards: Vec<SessionCard> = (0..3)
            .map(|i| card(&format!("c{i}"), 0.0, 0.0, true, f64::from(i)))
            .collect();
        let mut b = board(cards);
        let stack = closed_stack(&b);
        let mut flights = HashMap::new();
        let first = build(&b, &[], &stack, &mut flights, 0.0);
        assert!(!get(&first, "c0").hidden);
        // A newer archived card pushes c0 to depth 3.
        b.cards.push(card("c3", 0.0, 0.0, true, 10.0));
        let stack = closed_stack(&b);
        let second = build(&b, &first, &stack, &mut flights, 100.0);
        assert!(!get(&second, "c0").hidden);
        assert_eq!(next_landing(&flights), Some(800.0));
        let third = build(&b, &second, &stack, &mut flights, 820.0);
        assert!(get(&third, "c0").hidden);
        assert!(flights.is_empty());
    }

    #[test]
    fn deals_results_out_and_clips_them_at_the_band() {
        let cards: Vec<SessionCard> = (0..6)
            .map(|i| card(&format!("c{i}"), 0.0, 0.0, true, f64::from(i)))
            .collect();
        let b = board(cards);
        let mut stack = closed_stack(&b);
        stack.results = stack.pile.drain(..).map(|id| (id, None)).collect();
        stack.open = true;
        stack.raised = true;
        stack.zone = stack_zone(b.archive, Some(6));
        stack.scroll = 100.0;
        stack.scrollable = true;
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let first = get(&nodes, "c5");
        assert_eq!(first.position, Point { x: 356.0, y: -48.0 });
        assert_eq!(first.clip, Some((100.0, -24.0)));
        assert_eq!((first.z, first.selectable), (RAISED_Z + 10, true));
        assert!(matches!(
            first.kind,
            NodeKind::Card {
                stack: Some(StackStyle {
                    place: StackPlace::Result { slot: 0 },
                    nowheel: true,
                    ..
                }),
                ..
            }
        ));
        assert_eq!(get(&nodes, ARCHIVE_ID).z, RAISED_Z);
    }

    #[test]
    fn keeps_selection_and_live_positions() {
        let b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        let stack = closed_stack(&b);
        let mut prev = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let a = prev.iter_mut().find(|n| n.id == "a").unwrap();
        a.selected = true;
        a.dragging = true;
        a.position = Point { x: 10.0, y: 20.0 };
        let next = build(&b, &prev, &stack, &mut HashMap::new(), 0.0);
        let a = get(&next, "a");
        assert!(a.selected && a.dragging);
        assert_eq!(a.position, Point { x: 10.0, y: 20.0 });
        assert_eq!(a.z_drawn(), SELECTED_Z);
    }

    #[test]
    fn a_selected_rail_stays_selected_and_under_the_cards() {
        let mut b = board(vec![card("a", 500.0, 0.0, false, 0.0)]);
        b.rails.push(BoardRail::new("r", "Build", 400.0, 0.0, 0.0));
        let stack = closed_stack(&b);
        let mut prev = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        let r = prev.iter_mut().find(|n| n.id == "r").unwrap();
        assert!(r.selectable && !r.selected);
        r.selected = true;
        let next = build(&b, &prev, &stack, &mut HashMap::new(), 0.0);
        let (r, a) = (get(&next, "r"), get(&next, "a"));
        assert!(r.selected);
        assert_eq!(r.z_drawn(), -1);
        let order = paint_order(&next);
        let at = |id: &str| order.iter().position(|&i| next[i].id == id).unwrap();
        assert!(at("r") < at("a"), "{} under {}", r.id, a.id);
    }

    #[test]
    fn frame_011_frames_count_the_rails_in_them() {
        let mut b = board(vec![card("a", 1300.0, 100.0, false, 0.0)]);
        b.sections.push(BoardSection {
            id: "s".into(),
            name: String::new(),
            color: FolderColor::Blue,
            x: 1000.0,
            y: 0.0,
            w: Some(800.0),
            h: Some(900.0),
            created_at: 0.0,
            extra: Map::new(),
        });
        b.rails.push(BoardRail::new("in", "Build", 1050.0, 300.0, 0.0));
        b.rails.push(BoardRail::new("out", "Ship", 2000.0, 300.0, 0.0));
        let stack = closed_stack(&b);
        let nodes = build(&b, &[], &stack, &mut HashMap::new(), 0.0);
        assert!(matches!(get(&nodes, "s").kind, NodeKind::Section { count: 2, .. }));
    }

    #[test]
    fn raises_expanded_cards() {
        let mut c = card("a", 500.0, 0.0, false, 0.0);
        c.node.expanded = Some(true);
        let b = board(vec![c]);
        let nodes = build(&b, &[], &closed_stack(&b), &mut HashMap::new(), 0.0);
        let a = get(&nodes, "a");
        assert_eq!((a.z, a.size), (1, Size { w: 720.0, h: 480.0 }));
    }

    #[test]
    fn paints_by_z_then_document_order() {
        let b = board(vec![
            card("a", 500.0, 0.0, false, 0.0),
            card("b", 900.0, 0.0, false, 0.0),
        ]);
        let mut nodes = build(&b, &[], &closed_stack(&b), &mut HashMap::new(), 0.0);
        nodes.iter_mut().find(|n| n.id == "a").unwrap().selected = true;
        let order: Vec<&str> = paint_order(&nodes).into_iter().map(|i| nodes[i].id.as_str()).collect();
        assert_eq!(order, [ARCHIVE_ID, NOTEPAD_ID, "b", "draft", "a"]);
    }
}
