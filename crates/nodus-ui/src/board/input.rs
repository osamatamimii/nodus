//! The pointer, the wheel and the keyboard on the board: React Flow's
//! d3-drag, d3-zoom and pane handlers, and BoardView.tsx's node and pane
//! handlers and key listener (spec 09, Canvas mechanics; BOARD-038…BOARD-066,
//! BOARD-074…BOARD-077, BOARD-156…BOARD-171).

use gpui::base::TextSelection;
use gpui::{
    Context, KeyDownEvent, KeyUpEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PinchEvent, Pixels, Point as GPoint, ScrollDelta, ScrollEvent, Window,
};
use nodus_board::geometry::Point;
use nodus_domain::{MenuCommand, NodePatch, Rect, SessionKind, js};

use super::canvas::{BoardCanvas, DragState, Gesture, SectionDrag};
use super::layout::{
    ARCHIVE_ID, NOTE_SIZE, NOTEPAD_ID, SECTION_HEADER_H, card_size, contains_point, is_expanded, is_in_archive,
    is_on_pad, is_terminal, pad_sheet_spot, section_at, section_views,
};
use super::nodes::StackPlace;
use super::scene::{FlowNode, NodeKind, paint_order};
use super::ticket_drag::{Landing, landing};
use super::viewport;
use crate::platform::Platform;
use crate::usage::{Feature, Via};

/// How far the pointer may wander in a click, screen px (BOARD-186): past
/// it a press on a node drags it and one on the pane draws a marquee.
pub(crate) const DRAG_THRESHOLD: f32 = 4.0;
/// The archive frame's drag handle (`.archive-header`).
pub(crate) const ARCHIVE_HEADER_H: f64 = 52.0;
/// A view's drag handle (`.view-head`): the caption above its page.
pub(crate) const VIEW_HEAD_H: f64 = crate::views::card::CAPTION_H as f64;

/// `multiSelectionKeyCode = ['Meta', 'Shift']`: one of them held alone.
pub(crate) fn multi_select(m: &Modifiers) -> bool {
    (m.shift ^ m.platform) && !m.control && !m.alt
}

pub(crate) fn distance(a: GPoint<Pixels>, b: GPoint<Pixels>) -> f32 {
    let dx = f32::from(a.x - b.x);
    let dy = f32::from(a.y - b.y);
    (dx * dx + dy * dy).sqrt()
}

/// What is over the board when a key or a menu command comes: the session
/// window (`modal`), the transcript preview, the agents viewer, the diff, one
/// of the board's overlays, or a field (a terminal too) with the keyboard.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cover {
    pub modal: bool,
    pub preview: bool,
    pub agents: bool,
    pub diff: bool,
    pub overlay: bool,
    pub typing: bool,
}

impl Cover {
    /// BOARD-157, MODAL-031: ⌘K opens search, from the preview too (it
    /// closes, TRANS-024), but not over the session window, the agents
    /// viewer, the diff or an overlay, nor from a field.
    pub(crate) fn search_key(self) -> bool {
        !(self.typing || self.modal || self.agents || self.diff || self.overlay)
    }

    /// BOARD-158, MODAL-031: the board's other shortcuts, with nothing over it.
    pub(crate) fn shortcuts(self) -> bool {
        !(self.modal || self.preview || self.agents || self.diff || self.overlay || self.typing)
    }

    /// BOARD-171, MODAL-031: the menu's board commands, but not under an
    /// overlay, the agents viewer or the diff; Search closes the session
    /// window and the preview.
    pub(crate) fn menu(self) -> bool {
        !(self.overlay || self.agents || self.diff)
    }
}

/// The DOM wheel delta (`deltaX`, `deltaY`, `deltaMode` 0) Chromium gave
/// for a GPUI scroll.
fn dom_delta(delta: ScrollDelta) -> (f64, f64) {
    match delta {
        ScrollDelta::Pixels(d) => (-f64::from(f32::from(d.x)), -f64::from(f32::from(d.y))),
        ScrollDelta::Lines(l) => {
            // Chromium: 40px a Cocoa tick on a Mac, 100px a notch (3 lines) on Windows.
            let per_line = if Platform::CURRENT.is_mac() { 40.0 } else { 100.0 / 3.0 };
            (-f64::from(l.x) * per_line, -f64::from(l.y) * per_line)
        }
    }
}

impl BoardCanvas {
    /// The node drawn on top at a flow point, by the canvas's pointer
    /// rules: sections only by their header, pile cards under the top one
    /// click-through, hidden nodes never, edges never.
    pub(crate) fn node_at(&self, p: Point) -> Option<&FlowNode> {
        paint_order(&self.nodes)
            .into_iter()
            .rev()
            .map(|i| &self.nodes[i])
            .find(|n| {
                let r = n.rect();
                match &n.kind {
                    NodeKind::Section { .. } => contains_point(
                        Rect {
                            h: SECTION_HEADER_H,
                            ..r
                        },
                        p,
                    ),
                    NodeKind::Card {
                        stack:
                            Some(super::nodes::StackStyle {
                                place: StackPlace::Pile { depth },
                                ..
                            }),
                        ..
                    } if *depth >= 1 => false,
                    _ => contains_point(r, p),
                }
            })
    }

    /// Whether a press on a node at a window point is on its drag handle.
    pub(crate) fn on_handle(&self, node: &FlowNode, at: GPoint<Pixels>) -> bool {
        let p = self.to_flow(at);
        match node.kind {
            NodeKind::Archive { .. } => p.y - node.position.y <= ARCHIVE_HEADER_H,
            NodeKind::Section { .. } => p.y - node.position.y <= SECTION_HEADER_H,
            NodeKind::View { .. } => p.y - node.position.y <= VIEW_HEAD_H,
            _ => true,
        }
    }

    /// A press on the board takes the keyboard, and closes a rail's add bar
    /// (TICKET-010).
    fn focus_board(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.add_bar_pressed_away(window, cx);
        window.focus(&self.focus, cx);
    }

    // ---- presses --------------------------------------------------------------------

    /// A press on a node's box (whatever the contents didn't take).
    pub(crate) fn node_mouse_down(
        &mut self,
        id: &str,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let title = self.title_pressed.replace(false);
        let chat = self.chat_pressed.replace(false);
        self.pointer = Some(e.position);
        match e.button {
            MouseButton::Middle => {
                // Middle-drag pans from anywhere, over nodes too.
                self.gesture = Gesture::Pan { last: e.position };
                self.move_started(cx);
            }
            MouseButton::Left => {
                // CHAT-009: a press in a chat, or on its text, selects; the
                // card stays put.
                if chat || TextSelection::is_selectable_at(e.position, window, cx) {
                    return;
                }
                self.focus_board(window, cx);
                let Some(node) = self.node(id) else { return };
                let handle = self.on_handle(node, e.position);
                // VIEW-142: only its caption selects a view; a press on its
                // panel (its page while that's a picture) is as one in the
                // page, which never shows the resize handles.
                if matches!(node.kind, NodeKind::View { .. }) && !handle {
                    self.close_menu(cx);
                    if self.nodes.iter().any(|n| n.selected) || self.selection_rect {
                        self.clear_selection(cx);
                    }
                    return;
                }
                let m = e.modifiers;
                let multi = multi_select(&m);
                // BOARD-187: an unselected node is selected as it's pressed;
                // a selected one waits for the click, so a drag takes the
                // whole selection along.
                let selected_by_press = node.selectable && !node.selected;
                if selected_by_press {
                    self.handle_node_click(id, multi, cx);
                }
                self.gesture = Gesture::Press {
                    node: Some(id.to_owned()),
                    start: e.position,
                    moved: false,
                    selected_by_press,
                    handle,
                    title,
                    click_count: e.click_count,
                    shift: m.shift,
                    meta: m.platform,
                    ctrl: m.control,
                    multi,
                };
            }
            _ => {}
        }
        cx.notify();
    }

    /// A press on the post-marquee selection rectangle.
    pub(crate) fn selection_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.pointer = Some(e.position);
        match e.button {
            MouseButton::Middle => {
                self.gesture = Gesture::Pan { last: e.position };
                self.move_started(cx);
            }
            MouseButton::Left => {
                self.focus_board(window, cx);
                let m = e.modifiers;
                self.gesture = Gesture::Press {
                    node: None,
                    start: e.position,
                    moved: false,
                    selected_by_press: false,
                    handle: true,
                    title: false,
                    click_count: e.click_count,
                    shift: m.shift,
                    meta: m.platform,
                    ctrl: m.control,
                    multi: multi_select(&m),
                };
            }
            _ => {}
        }
    }

    /// A press on the empty pane (or inside a section's frame).
    pub(crate) fn pane_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        // FRAME-013, RAIL-028: a frame's edge or a rail's corner under the
        // press took it first.
        if matches!(self.gesture, Gesture::FrameResize { .. } | Gesture::RailResize { .. }) {
            return;
        }
        self.pointer = Some(e.position);
        match e.button {
            MouseButton::Middle => {
                self.gesture = Gesture::Pan { last: e.position };
                self.move_started(cx);
            }
            MouseButton::Left => {
                self.focus_board(window, cx);
                if self.space {
                    self.gesture = Gesture::Pan { last: e.position };
                    self.move_started(cx);
                } else {
                    // BOARD-187: the selection goes as the pane is pressed,
                    // as the click or the marquee would take it anyway.
                    if self.nodes.iter().any(|n| n.selected) || self.selection_rect {
                        self.clear_selection(cx);
                    }
                    self.gesture = Gesture::PanePress {
                        start: e.position,
                        click_count: e.click_count,
                    };
                    // RING-001: held still, it opens the ring.
                    let plain = !e.modifiers.modified() && e.click_count == 1;
                    self.ring_arm(e.position, plain, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// BOARD-076: a press anywhere on the board but the archive and its
    /// cards folds the open stack (capture phase).
    pub(crate) fn capture_mouse_down(&mut self, e: &MouseDownEvent, cx: &mut Context<'_, Self>) {
        // RING-005: a press outside the open ring closes it.
        self.ring_press_outside(e.position, cx);
        if !self.stack_open() || !self.bounds.contains(&e.position) {
            return;
        }
        let p = self.to_flow(e.position);
        let keep = self.node_at(p).is_some_and(|n| {
            n.id == ARCHIVE_ID
                || n.card_index()
                    .and_then(|i| self.board.as_ref().map(|b| b.cards[i].node.archived))
                    .unwrap_or(false)
        });
        if !keep {
            self.close_stack(cx);
        }
    }

    // ---- moves ------------------------------------------------------------------------

    /// Every pointer move over the window.
    pub(crate) fn pointer_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<'_, Self>) {
        self.pointer = Some(e.position);
        // SRV-180: where the pointer is, for the others on a server board.
        self.share_presence(cx);
        // RING-004: the wedge pointed at, held or not.
        self.ring_move(e.position, cx);
        // BOARD-074: hovering the stack, with no button down.
        if e.pressed_button.is_none() {
            // TICKET-010: and a rail, whose pill shows.
            self.pill_hover_move(e.position, cx);
            if self.bounds.contains(&e.position) {
                let over = contains_point(self.zone(), self.to_flow(e.position));
                if over != self.stack_hover || (!over && self.stack_dismissed) {
                    self.stack_hover = over;
                    if !over {
                        self.stack_dismissed = false;
                    }
                    cx.notify();
                }
            } else if self.stack_hover || self.stack_dismissed {
                self.stack_hover = false;
                self.stack_dismissed = false;
                cx.notify();
            }
        }
        match self.gesture.clone() {
            Gesture::Idle => {}
            Gesture::MinimapPan { last } => {
                self.stop_following(cx);
                self.minimap_drag(last, e.position, cx);
                self.gesture = Gesture::MinimapPan { last: e.position };
            }
            Gesture::Pan { last } => {
                self.stop_following(cx);
                let dx = f64::from(f32::from(e.position.x - last.x));
                let dy = f64::from(f32::from(e.position.y - last.y));
                self.viewport.x += dx;
                self.viewport.y += dy;
                self.gesture = Gesture::Pan { last: e.position };
                cx.notify();
            }
            Gesture::PanePress { start, .. } => {
                if distance(start, e.position) > DRAG_THRESHOLD {
                    self.ring_disarm();
                    self.start_marquee(start, e.position, cx);
                }
            }
            Gesture::Ring | Gesture::Talk => {}
            Gesture::Marquee { from, .. } => {
                self.gesture = Gesture::Marquee {
                    from,
                    pointer: e.position,
                };
                self.update_marquee(cx);
            }
            Gesture::Press {
                node,
                start,
                moved,
                handle,
                multi,
                ..
            } => {
                let d = distance(start, e.position);
                if d > DRAG_THRESHOLD
                    && !moved
                    && let Gesture::Press { moved, .. } = &mut self.gesture
                {
                    *moved = true;
                }
                if d > DRAG_THRESHOLD && handle {
                    let draggable = node
                        .as_deref()
                        .is_none_or(|id| self.node(id).is_some_and(|n| n.draggable));
                    if draggable {
                        self.start_drag(node, multi, start, e.position, cx);
                    }
                }
            }
            Gesture::Drag(mut drag) => {
                drag.pointer = e.position;
                let p = self.to_flow(e.position);
                drag.last = p;
                self.gesture = Gesture::Drag(drag.clone());
                self.move_dragged(&drag, cx);
            }
            Gesture::FrameResize { id, edges, start, rect } => {
                self.frame_resize_move(&id, edges, start, rect, e.position, cx);
            }
            Gesture::RailResize { id, start, rect } => {
                self.rail_resize_move(&id, start, rect, e.position, cx);
            }
            Gesture::TicketPress { .. } | Gesture::TicketDrag { .. } => self.ticket_pointer_move(e.position, cx),
        }
    }

    /// The pointer let go anywhere.
    pub(crate) fn pointer_up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        let gesture = std::mem::replace(&mut self.gesture, Gesture::Idle);
        match gesture {
            Gesture::Idle => {}
            Gesture::Pan { .. } | Gesture::MinimapPan { .. } => self.move_ends_in(150, cx),
            Gesture::PanePress { click_count, .. } if e.button == MouseButton::Left => {
                self.ring_disarm();
                self.pane_click(e.position, click_count, cx);
            }
            // RING-004: over a wedge, that's made; in the middle, it stays.
            Gesture::Ring if e.button == MouseButton::Left => self.ring_let_go(cx),
            // RING-011: what was said is sent.
            Gesture::Talk if e.button == MouseButton::Left => self.voice_let_go(cx),
            Gesture::Marquee { .. } => {
                // React Flow swallows the click that ends a marquee.
                if self.nodes.iter().any(|n| n.selected) {
                    self.selection_rect = true;
                }
            }
            Gesture::Press {
                node,
                moved,
                selected_by_press,
                title,
                click_count,
                shift,
                meta,
                ctrl,
                multi,
                ..
            } if e.button == MouseButton::Left => {
                // BOARD-186: within 4px it's still a click.
                if !moved && let Some(id) = node {
                    let modifier = shift || meta || ctrl;
                    self.node_click(&id, click_count, title, modifier, multi, selected_by_press, window, cx);
                    if click_count == 2 {
                        self.node_double_click(&id, title, cx);
                    }
                }
            }
            // BOARD-192: what one drag or resize changed is one step.
            Gesture::Drag(drag) => self.recorded(cx, |c, cx| c.end_drag(&drag, cx)),
            Gesture::FrameResize { id, edges, start, rect } => {
                let at = e.position;
                self.recorded(cx, |c, cx| c.end_frame_resize(&id, edges, start, rect, at, cx));
            }
            Gesture::RailResize { id, start, rect } => {
                let at = e.position;
                self.recorded(cx, |c, cx| c.end_rail_resize(&id, start, rect, at, cx));
            }
            ticket @ (Gesture::TicketPress { .. } | Gesture::TicketDrag { .. }) if e.button == MouseButton::Left => {
                self.recorded(cx, |c, cx| c.ticket_pointer_up(ticket, cx));
            }
            other => self.gesture = other,
        }
        cx.notify();
    }

    // ---- clicks -----------------------------------------------------------------------

    /// `handleNodeClick`: select it (or add it), or with a multi-select key
    /// held deselect it; what's glued to it comes too (GROUP-010).
    fn handle_node_click(&mut self, id: &str, multi: bool, cx: &mut Context<'_, Self>) {
        self.selection_rect = false;
        let Some(selected) = self.node(id).map(|n| n.selected) else {
            return;
        };
        if !selected {
            let group = self.with_groups(&[id.to_owned()]);
            for n in &mut self.nodes {
                if group.contains(&n.id) {
                    n.selected = n.selectable || n.id == id;
                } else if !multi {
                    n.selected = false;
                }
            }
        } else if multi {
            self.deselect_group_of(id);
        }
        self.sync_selection(cx);
    }

    /// A click on a node: React Flow's selection (unless the press already
    /// made it, BOARD-187), then `onNodeClick` (BOARD-038…BOARD-044).
    #[allow(clippy::too_many_arguments)]
    fn node_click(
        &mut self,
        id: &str,
        click_count: usize,
        title: bool,
        modifier: bool,
        multi: bool,
        selected_by_press: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(node) = self.node(id).cloned() else { return };
        if node.selectable && !selected_by_press {
            self.handle_node_click(id, multi, cx);
        } else {
            self.selection_rect = false;
        }
        // RAIL-020: a click on a rail only selects it.
        if let NodeKind::Rail { .. } = node.kind {
            self.close_menu(cx);
            return;
        }
        // DOC-024: a click on a doc's card opens it; on an open doc's title
        // bar, it takes the keyboard (as BOARD-042 has a card's terminal).
        if let NodeKind::Doc { .. } = node.kind {
            if !modifier {
                self.open_doc(id, cx);
            }
            return;
        }
        // TICKET-031: a click on a loose ticket opens it as a chip's does
        // (TICKET-021); one that adds to the selection doesn't.
        if node.is_ticket() {
            if click_count == 1 && !modifier && !multi {
                self.open_ticket(id, cx);
            }
            return;
        }
        // BOARD-038.
        if node.is_draft() {
            if click_count == 1 {
                self.note_beside_pad(Via::Dock, cx);
            }
            return;
        }
        let NodeKind::Card { index, stack, .. } = &node.kind else {
            return;
        };
        let Some(card) = self.board.as_ref().map(|b| b.cards[*index].clone()) else {
            return;
        };
        // BOARD-039: the pile opens.
        if card.node.archived
            && !matches!(
                stack,
                Some(super::nodes::StackStyle {
                    place: StackPlace::Result { .. },
                    ..
                })
            )
        {
            self.open_stack(cx);
            return;
        }
        // BOARD-040, BOARD-041.
        if modifier || self.renaming.as_deref() == Some(id) {
            return;
        }
        self.title_click = None;
        // BOARD-042: a click on an expanded card focuses its terminal, like
        // clicking a window.
        if is_expanded(&card) {
            super::nodes::renderers(cx).focus_terminal(id, window, cx);
            return;
        }
        // BOARD-043.
        if title {
            self.open_after_title_click(id.to_owned(), cx);
        } else {
            self.open_card(id, cx);
        }
    }

    /// `onNodeDoubleClick` (BOARD-045…BOARD-047).
    fn node_double_click(&mut self, id: &str, title: bool, cx: &mut Context<'_, Self>) {
        let Some(node) = self.node(id).cloned() else { return };
        match &node.kind {
            NodeKind::Section { .. } => self.set_renaming(Some(id.to_owned()), cx),
            // RAIL-013: a double-click on a rail's name writes it again.
            NodeKind::Rail { .. } => {
                if title && !self.read_only() {
                    self.rails.rename = None;
                    self.set_renaming(Some(id.to_owned()), cx);
                }
            }
            // BOARD-046: a free note opens for writing; the top sheet doesn't.
            NodeKind::Note { index } => {
                if index.is_some() {
                    self.set_renaming(Some(id.to_owned()), cx);
                }
            }
            // SCHED-036: a double-click opens a tile's last run.
            NodeKind::Tile { .. } => self.open_tile(id, cx),
            // GOAL-034: a double-click opens a goal's session.
            NodeKind::Goal { .. } => self.open_goal(id, cx),
            // CONS-056: a double-click opens a consultant's brain.
            NodeKind::Consultant { .. } => {
                if !self.read_only() {
                    self.edit_brain(id, cx);
                }
            }
            // SHAPE-012: a double-click writes in a shape that holds words.
            NodeKind::Shape { index } => {
                if self.board.as_ref().is_some_and(|b| b.shapes[*index].kind.has_text()) {
                    self.set_renaming(Some(id.to_owned()), cx);
                }
            }
            NodeKind::Card { index, stack, .. } => {
                let archived = self.board.as_ref().is_some_and(|b| b.cards[*index].node.archived);
                let result = matches!(
                    stack,
                    Some(super::nodes::StackStyle {
                        place: StackPlace::Result { .. },
                        ..
                    })
                );
                if archived && !result {
                    return;
                }
                if title {
                    self.title_click = None;
                    self.set_renaming(Some(id.to_owned()), cx);
                }
            }
            _ => {}
        }
    }

    /// A click on the pane (BOARD-049): deselects everything, closes the menu;
    /// a double-click starts a session there (BOARD-048).
    fn pane_click(&mut self, at: GPoint<Pixels>, click_count: usize, cx: &mut Context<'_, Self>) {
        self.close_menu(cx);
        self.clear_selection(cx);
        if click_count == 2 {
            let p = self.to_flow(at);
            if !self.in_dock(p) {
                self.create_session_centred(p, SessionKind::Claude, Via::Shortcut, cx);
            }
        }
    }

    // ---- the marquee ----------------------------------------------------------------------

    fn start_marquee(&mut self, start: GPoint<Pixels>, pointer: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        // A marquee always replaces the selection.
        for n in &mut self.nodes {
            n.selected = false;
        }
        self.selection_rect = false;
        self.close_menu(cx);
        self.gesture = Gesture::Marquee {
            from: self.to_flow(start),
            pointer,
        };
        self.update_marquee(cx);
    }

    /// `SelectionMode.Partial`: every selectable node the marquee overlaps.
    pub(crate) fn update_marquee(&mut self, cx: &mut Context<'_, Self>) {
        let Gesture::Marquee { from, pointer } = self.gesture.clone() else {
            return;
        };
        let to = self.to_flow(pointer);
        let (x0, x1) = (from.x.min(to.x), from.x.max(to.x));
        let (y0, y1) = (from.y.min(to.y), from.y.max(to.y));
        for n in &mut self.nodes {
            if !n.selectable || n.hidden {
                continue;
            }
            let r = n.rect();
            let w = (x1.min(r.x + r.w) - x0.max(r.x)).max(0.0);
            let h = (y1.min(r.y + r.h) - y0.max(r.y)).max(0.0);
            n.selected = w * h > 0.0;
        }
        self.select_groups();
        self.sync_selection(cx);
        cx.notify();
    }

    /// The marquee's rect in canvas pixels.
    pub(crate) fn marquee_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let Gesture::Marquee { from, pointer } = &self.gesture else {
            return None;
        };
        let (ax, ay) = viewport::to_screen(self.viewport, from.x, from.y);
        let (bx, by) = self.local(*pointer);
        Some((ax.min(bx), ay.min(by), (ax - bx).abs(), (ay - by).abs()))
    }

    // ---- dragging ---------------------------------------------------------------------------

    /// XYDrag's `startDrag`: selection first, then what moves. Each node
    /// keeps its offset from where it was pressed (`from`), so it catches
    /// up the 4px the pointer went before the drag began (BOARD-186).
    fn start_drag(
        &mut self,
        node: Option<String>,
        multi: bool,
        from: GPoint<Pixels>,
        at: GPoint<Pixels>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(id) = &node {
            let Some(n) = self.node(id).cloned() else { return };
            if !n.selectable && !multi && !n.selected {
                for other in &mut self.nodes {
                    other.selected = false;
                }
            }
            if n.selectable && !n.selected {
                self.handle_node_click(id, multi, cx);
            }
        }
        let p = self.to_flow(from);
        let items: Vec<(String, Point)> = self
            .nodes
            .iter()
            .filter(|n| (n.selected || Some(&n.id) == node.as_ref()) && n.draggable && !n.hidden)
            .map(|n| {
                (
                    n.id.clone(),
                    Point {
                        x: p.x - n.position.x,
                        y: p.y - n.position.y,
                    },
                )
            })
            .collect();
        if items.is_empty() {
            self.gesture = Gesture::Idle;
            return;
        }
        for n in &mut self.nodes {
            if items.iter().any(|(id, _)| id == &n.id) {
                n.dragging = true;
            }
        }
        let lead = node.clone().unwrap_or_else(|| items[0].0.clone());
        let drag = DragState {
            node,
            items,
            last: self.to_flow(at),
            pointer: at,
        };
        self.gesture = Gesture::Drag(drag.clone());
        self.on_drag_start(&lead, &drag, cx);
        self.move_dragged(&drag, cx);
        cx.notify();
    }

    /// Positions the dragged nodes under the pointer (`updateNodes`), lined
    /// up with what's near them (BOARD-190).
    fn move_dragged(&mut self, drag: &DragState, cx: &mut Context<'_, Self>) {
        let mut changed = false;
        let snap = self.drag_snap(drag);
        if snap.lines != self.guides {
            self.guides = snap.lines.clone();
            changed = true;
        }
        for (id, offset) in &drag.items {
            let to = Point {
                x: drag.last.x - offset.x + snap.dx,
                y: drag.last.y - offset.y + snap.dy,
            };
            if let Some(n) = self.node_mut(id)
                && n.position != to
            {
                n.position = to;
                changed = true;
            }
        }
        if changed {
            let lead = drag.node.clone().unwrap_or_else(|| drag.items[0].0.clone());
            self.on_drag(&lead, drag, cx);
            cx.notify();
        }
    }

    /// BOARD-190: how the dragged things snap to the edges and middles of
    /// the things in view, within 6 screen px. The archive, the note pad and
    /// frames dragged by their header don't snap.
    fn drag_snap(&self, drag: &DragState) -> nodus_board::guides::Snap {
        let lead = drag.node.clone().unwrap_or_else(|| drag.items[0].0.clone());
        let frame = self
            .node(&lead)
            .is_some_and(|n| matches!(n.kind, NodeKind::Section { .. }));
        if lead == ARCHIVE_ID || lead == NOTEPAD_ID || frame {
            return nodus_board::guides::Snap::default();
        }
        let moving: Vec<Rect> = drag
            .items
            .iter()
            .filter_map(|(id, offset)| {
                let n = self.node(id)?;
                Some(Rect {
                    x: drag.last.x - offset.x,
                    y: drag.last.y - offset.y,
                    w: n.size.w,
                    h: n.size.h,
                })
            })
            .collect();
        if moving.is_empty() {
            return nodus_board::guides::Snap::default();
        }
        let view = self.visible_rect();
        let others: Vec<Rect> = self
            .nodes
            .iter()
            .filter(|n| {
                !n.hidden
                    && !n.dragging
                    && n.id != ARCHIVE_ID
                    && n.id != NOTEPAD_ID
                    && !drag.items.iter().any(|(id, _)| id == &n.id)
                    && !matches!(n.kind, NodeKind::Section { .. })
            })
            .map(FlowNode::rect)
            .filter(|r| r.x < view.x + view.w && view.x < r.x + r.w && r.y < view.y + view.h && view.y < r.y + r.h)
            .collect();
        let tol = 6.0 / self.viewport.zoom;
        nodus_board::guides::snap(super::layout::bounds_of(&moving), &others, tol)
    }

    /// The auto-pan near the edges while dragging nodes or a marquee
    /// (`calcAutoPan`, 15px a frame within 40px). True while it pans.
    pub(crate) fn auto_pan_step(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let pointer = match &self.gesture {
            Gesture::Drag(d) => d.pointer,
            Gesture::Marquee { pointer, .. } | Gesture::TicketDrag { pointer, .. } => *pointer,
            _ => return false,
        };
        let (x, y) = self.local(pointer);
        let (w, h) = self.canvas_size();
        let (dx, dy) = viewport::auto_pan(x, y, w, h);
        if dx == 0.0 && dy == 0.0 {
            return false;
        }
        self.stop_following(cx);
        self.viewport.x += dx;
        self.viewport.y += dy;
        match self.gesture.clone() {
            Gesture::Drag(mut drag) => {
                drag.last.x -= dx / self.viewport.zoom;
                drag.last.y -= dy / self.viewport.zoom;
                self.gesture = Gesture::Drag(drag.clone());
                self.move_dragged(&drag, cx);
            }
            Gesture::Marquee { .. } => self.update_marquee(cx),
            // TICKET-026: the chip stays under the pointer as the board pans.
            Gesture::TicketDrag { .. } => self.ticket_hot(cx),
            _ => {}
        }
        true
    }

    /// `onNodeDragStart` (BOARD-050, BOARD-051, BOARD-053, BOARD-055).
    fn on_drag_start(&mut self, lead: &str, drag: &DragState, cx: &mut Context<'_, Self>) {
        self.close_menu(cx);
        self.title_click = None;
        // TICKET-020: a loose ticket's card doesn't ride along with it.
        self.rails.hover = None;
        let Some(node) = self.node(lead).cloned() else { return };
        if lead == ARCHIVE_ID {
            self.archive_busy = true;
            self.moving_archive = true;
            self.last_archive_pos = Some(node.position);
            if let Some(board) = &self.board {
                for c in board.cards.iter().filter(|c| c.node.archived) {
                    self.busy.insert(c.node.session_id.clone());
                }
            }
            self.busy.insert(NOTEPAD_ID.to_owned());
            self.busy.insert(self.draft_id.clone());
            return;
        }
        // FRAME-012: a frame takes what’s in it along.
        if let NodeKind::Section { .. } = node.kind {
            let members = self.frame_contents(lead);
            self.busy.insert(lead.to_owned());
            for m in &members {
                self.busy.insert(m.clone());
            }
            self.section_drag = Some(SectionDrag {
                last: node.position,
                members,
            });
            self.moving_section = true;
            return;
        }
        self.drag_start.clear();
        for (id, _) in &drag.items {
            if let Some(n) = self.node(id)
                && matches!(
                    n.kind,
                    NodeKind::Card { .. }
                        | NodeKind::Note { .. }
                        | NodeKind::View { .. }
                        | NodeKind::Shape { .. }
                        | NodeKind::Tile { .. }
                        | NodeKind::Goal { .. }
                        | NodeKind::Rail { .. }
                        | NodeKind::Doc { .. }
                        | NodeKind::Ticket { .. }
                        | NodeKind::Consultant { .. }
                )
            {
                let pos = n.position;
                self.busy.insert(id.clone());
                self.drag_start.insert(id.clone(), pos);
            }
        }
    }

    /// `onNodeDrag` (BOARD-051, BOARD-053, BOARD-056, BOARD-057).
    fn on_drag(&mut self, lead: &str, drag: &DragState, cx: &mut Context<'_, Self>) {
        let Some(node) = self.node(lead).cloned() else { return };
        if lead == ARCHIVE_ID {
            let Some(last) = self.last_archive_pos else { return };
            let (dx, dy) = (node.position.x - last.x, node.position.y - last.y);
            if dx == 0.0 && dy == 0.0 {
                return;
            }
            self.last_archive_pos = Some(node.position);
            let archived: Vec<bool> = self
                .nodes
                .iter()
                .map(|n| {
                    n.card_index()
                        .is_some_and(|i| self.board.as_ref().is_some_and(|b| b.cards[i].node.archived))
                })
                .collect();
            for (n, archived) in self.nodes.iter_mut().zip(archived) {
                if archived || n.id == NOTEPAD_ID || n.is_draft() {
                    n.position.x += dx;
                    n.position.y += dy;
                }
            }
            return;
        }
        if let NodeKind::Section { .. } = node.kind {
            let Some(sd) = self.section_drag.as_mut() else { return };
            let (dx, dy) = (node.position.x - sd.last.x, node.position.y - sd.last.y);
            if dx == 0.0 && dy == 0.0 {
                return;
            }
            sd.last = node.position;
            let members = sd.members.clone();
            for n in &mut self.nodes {
                if members.contains(&n.id) {
                    n.position.x += dx;
                    n.position.y += dy;
                }
            }
            return;
        }
        let zone = self.zone();
        let Some(board) = &self.board else { return };
        let dragged_cards: Vec<&FlowNode> = drag
            .items
            .iter()
            .filter_map(|(id, _)| self.node(id))
            .filter(|n| n.is_card())
            .collect();
        let over_archive = dragged_cards.iter().any(|n| {
            let card = &board.cards[n.card_index().unwrap_or(0)];
            !is_terminal(card) && is_in_archive(n.position, zone, card_size(card))
        });
        // RAIL-034: a sticky note, or a Claude card that can go on a rail
        // (TICKET-015), with its centre over a rail lights it up; so does a
        // loose ticket over the rail it would go onto (TICKET-034), unless
        // it's working where it is (TICKET-038).
        let lights = match node.kind {
            NodeKind::Note { index: Some(_) } => true,
            _ => node.is_card() && nodus_board::rails::takes_card(board, &node.id),
        };
        // VIEW-174: and a loose ticket over a view that would take it lights
        // that up, its page hearing where it is.
        let ticket_hot = node
            .is_ticket()
            .then(|| board.tickets.iter().find(|t| t.id == node.id))
            .flatten()
            .map(|t| self.hot_for_ticket(t, node.rect(), &drag.items, cx))
            .unwrap_or_default();
        let rail = if node.is_ticket() {
            ticket_hot.rail.clone()
        } else if lights {
            self.rail_at(
                Point {
                    x: node.position.x + node.size.w / 2.0,
                    y: node.position.y + node.size.h / 2.0,
                },
                &drag.items,
            )
        } else {
            None
        };
        // FRAME-015: the frame the grabbed thing would land in lights up.
        let hot = if over_archive || rail.is_some() || ticket_hot.view.is_some() || !super::frames::frameable(&node) {
            None
        } else {
            section_at(node.position, &section_views(&board.sections, &board.cards), node.size)
        };
        if node.is_ticket() {
            self.set_ticket_hot(ticket_hot, &node.id, node.rect(), cx);
        }
        if self.archive_hot != over_archive || self.hot_section != hot || self.rails.hot != rail {
            self.archive_hot = over_archive;
            self.hot_section = hot;
            self.rails.hot = rail;
            cx.notify();
        }
    }

    /// d3-drag's end: `onNodeDragStop` (BOARD-052…BOARD-066).
    fn end_drag(&mut self, drag: &DragState, cx: &mut Context<'_, Self>) {
        for n in &mut self.nodes {
            n.dragging = false;
        }
        self.guides.clear();
        let lead = drag.node.clone().unwrap_or_else(|| drag.items[0].0.clone());
        // BOARD-058.
        self.archive_hot = false;
        self.hot_section = None;
        self.clear_ticket_hot(cx);
        let Some(node) = self.node(&lead).cloned() else { return };
        let Some(board) = self.board.clone() else { return };

        // BOARD-054, FRAME-014: the frame and what it took along are saved
        // where they landed; it keeps its size.
        if let NodeKind::Section { .. } = node.kind {
            let sd = self.section_drag.take();
            self.moving_section = false;
            let members = sd.map(|s| s.members).unwrap_or_default();
            let mut moved: Vec<(String, Point)> = vec![(lead.clone(), node.position)];
            moved.extend(
                members
                    .iter()
                    .filter_map(|id| self.node(id).map(|n| (id.clone(), n.position))),
            );
            self.move_things(&moved, cx);
            self.busy.remove(&lead);
            for id in &members {
                self.busy.remove(id);
            }
            self.rebuild(cx);
            return;
        }

        // BOARD-052.
        if lead == ARCHIVE_ID {
            let next = Rect {
                x: js::round(node.position.x),
                y: js::round(node.position.y),
                w: board.archive.w,
                h: board.archive.h,
            };
            self.archive_busy = false;
            self.moving_archive = false;
            self.last_archive_pos = None;
            self.busy.clear();
            self.state.update(cx, |s, cx| s.set_archive(next, cx));
            self.rebuild(cx);
            return;
        }

        let pad = super::layout::note_pad_rect(board.archive);
        // BOARD-059: the pad's top sheet.
        if node.is_draft() {
            self.busy.remove(&lead);
            self.drag_start.clear();
            if is_on_pad(node.position, pad, NOTE_SIZE) || is_in_archive(node.position, self.zone(), NOTE_SIZE) {
                let home = pad_sheet_spot(pad);
                if let Some(n) = self.node_mut(&lead) {
                    n.position = home;
                }
            } else {
                // MOTION-010: the sheet was in hand all the way.
                let id = self.draft_id.clone();
                self.peel_note(node.position, Via::Dock, cx);
                self.moments.hush(&id);
            }
            return;
        }

        let zone = self.zone();
        let moved: Vec<FlowNode> = drag.items.iter().filter_map(|(id, _)| self.node(id).cloned()).collect();
        let moved_cards: Vec<&FlowNode> = moved.iter().filter(|n| n.is_card()).collect();
        let moved_notes: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Note { index: Some(_) }))
            .collect();
        let moved_views: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::View { .. }))
            .collect();
        let moved_shapes: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Shape { .. }))
            .collect();
        let moved_tiles: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Tile { .. }))
            .collect();
        let moved_goals: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Goal { .. }))
            .collect();
        let moved_consultants: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Consultant { .. }))
            .collect();
        let moved_rails: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Rail { .. }))
            .collect();
        let moved_docs: Vec<&FlowNode> = moved
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Doc { .. }))
            .collect();
        // TICKET-031, TICKET-034: loose tickets land as a lifted chip does:
        // into a rail's queue, loose where they're let go, or back from the
        // archive and the pad.
        let mut tickets_landed: Vec<(nodus_domain::BoardTicket, Landing, Rect)> = Vec::new();
        let mut tickets_back: Vec<(String, Point)> = Vec::new();
        for n in moved.iter().filter(|n| n.is_ticket()) {
            let NodeKind::Ticket { index } = n.kind else { continue };
            let Some(ticket) = board.tickets.get(index) else {
                continue;
            };
            match landing(ticket, n.rect(), self.under(&n.id, n.rect(), &drag.items, cx)) {
                Landing::Back => tickets_back.push((
                    n.id.clone(),
                    Point {
                        x: ticket.x.unwrap_or_default(),
                        y: ticket.y.unwrap_or_default(),
                    },
                )),
                land => tickets_landed.push((ticket.clone(), land, n.rect())),
            }
        }
        // TICKET-060: several going into a view go in the order of their numbers.
        tickets_landed.sort_by_key(|(t, land, _)| match land {
            Landing::View { .. } => t.number,
            _ => 0,
        });
        // TICKET-014: free notes let go with their centre over a rail become
        // its tickets, each rail's in one go; one with no words goes back.
        let mut onto_rails: Vec<(String, Vec<String>)> = Vec::new();
        let mut blank_on_rail: Vec<String> = Vec::new();
        for n in &moved_notes {
            let NodeKind::Note { index: Some(i) } = n.kind else {
                continue;
            };
            let centre = Point {
                x: n.position.x + n.size.w / 2.0,
                y: n.position.y + n.size.h / 2.0,
            };
            let Some(rail) = self.rail_at(centre, &drag.items) else {
                continue;
            };
            if js::trim(&board.notes[i].text).is_empty() {
                blank_on_rail.push(n.id.clone());
                continue;
            }
            match onto_rails.iter_mut().find(|(r, _)| r == &rail) {
                Some((_, ids)) => ids.push(n.id.clone()),
                None => onto_rails.push((rail, vec![n.id.clone()])),
            }
        }
        let on_rail = |id: &str| onto_rails.iter().any(|(_, ids)| ids.iter().any(|n| n == id));
        let moved_notes: Vec<&FlowNode> = moved_notes.into_iter().filter(|n| !on_rail(&n.id)).collect();
        // TICKET-015: the Claude card grabbed, let go with its centre over a
        // rail, asks for its next step there, where it was let go. Any other
        // card let go over a rail (a terminal, the coordinator, a goal's,
        // one already working for a rail, or more than the one grabbed) goes
        // back where it was.
        let mut take: Option<(String, String, Point, Point)> = None;
        let mut off_rails: Vec<String> = Vec::new();
        for n in &moved_cards {
            let centre = Point {
                x: n.position.x + n.size.w / 2.0,
                y: n.position.y + n.size.h / 2.0,
            };
            let Some(rail) = self.rail_at(centre, &drag.items) else {
                continue;
            };
            if take.is_none() && n.id == lead && nodus_board::rails::takes_card(&board, &n.id) {
                let card = &board.cards[n.card_index().unwrap_or(0)];
                let back = self.drag_start.get(&n.id).copied().unwrap_or(Point {
                    x: card.node.x,
                    y: card.node.y,
                });
                take = Some((rail, n.id.clone(), centre, back));
            } else {
                off_rails.push(n.id.clone());
            }
        }
        let taking = |id: &str| take.as_ref().is_some_and(|(_, s, _, _)| s == id);
        let moved_cards: Vec<&FlowNode> = moved_cards.into_iter().filter(|n| !taking(&n.id)).collect();

        // BOARD-060, BOARD-061: bounces.
        let mut bounced: Vec<(String, Point)> = Vec::new();
        for n in &moved_cards {
            let card = &board.cards[n.card_index().unwrap_or(0)];
            if (is_terminal(card) && is_in_archive(n.position, zone, card_size(card))) || off_rails.contains(&n.id) {
                let back = self.drag_start.get(&n.id).copied().unwrap_or(Point {
                    x: card.node.x,
                    y: card.node.y,
                });
                bounced.push((n.id.clone(), back));
            }
        }
        for n in &moved_notes {
            let NodeKind::Note { index: Some(i) } = n.kind else {
                continue;
            };
            let note = &board.notes[i];
            let size = nodus_board::geometry::note_size(note);
            if is_in_archive(n.position, zone, size)
                || is_on_pad(n.position, pad, size)
                || blank_on_rail.contains(&n.id)
            {
                let back = self
                    .drag_start
                    .get(&n.id)
                    .copied()
                    .unwrap_or(Point { x: note.x, y: note.y });
                bounced.push((n.id.clone(), back));
            }
        }
        for n in &moved_views {
            let NodeKind::View { index } = n.kind else { continue };
            let view = &board.views[index];
            let size = nodus_board::geometry::view_size(view);
            if is_in_archive(n.position, zone, size) || is_on_pad(n.position, pad, size) {
                let back = self
                    .drag_start
                    .get(&n.id)
                    .copied()
                    .unwrap_or(Point { x: view.x, y: view.y });
                bounced.push((n.id.clone(), back));
            }
        }
        // SHAPE-010: a shape dropped on the archive or the pad goes back.
        for n in &moved_shapes {
            let Some(shape) = n.shape_index().map(|i| &board.shapes[i]) else {
                continue;
            };
            let size = nodus_board::geometry::Size { w: shape.w, h: shape.h };
            if is_in_archive(n.position, zone, size) || is_on_pad(n.position, pad, size) {
                bounced.push((n.id.clone(), Point { x: shape.x, y: shape.y }));
            }
        }
        // SCHED-033: a tile dropped on the archive or the pad goes back.
        for n in &moved_tiles {
            let NodeKind::Tile { index } = n.kind else { continue };
            let Some(tile) = board.tiles.get(index) else { continue };
            let size = nodus_board::geometry::Size {
                w: nodus_domain::BoardTile::W,
                h: nodus_domain::BoardTile::H,
            };
            if is_in_archive(n.position, zone, size) || is_on_pad(n.position, pad, size) {
                bounced.push((n.id.clone(), Point { x: tile.x, y: tile.y }));
            }
        }
        // GOAL-033: so does a goal.
        for n in &moved_goals {
            let NodeKind::Goal { index } = n.kind else { continue };
            let Some(goal) = board.goals.get(index) else { continue };
            let size = nodus_board::geometry::Size {
                w: nodus_domain::BoardGoal::W,
                h: nodus_domain::BoardGoal::H,
            };
            if is_in_archive(n.position, zone, size) || is_on_pad(n.position, pad, size) {
                bounced.push((n.id.clone(), Point { x: goal.x, y: goal.y }));
            }
        }
        // CONS-054: so does a consultant's card.
        for n in &moved_consultants {
            let NodeKind::Consultant { index } = n.kind else {
                continue;
            };
            let Some(consultant) = board.consultants.get(index) else {
                continue;
            };
            if is_in_archive(n.position, zone, n.size) || is_on_pad(n.position, pad, n.size) {
                bounced.push((
                    n.id.clone(),
                    Point {
                        x: consultant.x,
                        y: consultant.y,
                    },
                ));
            }
        }
        // RAIL-027: so does a rail.
        for n in &moved_rails {
            let NodeKind::Rail { index } = n.kind else { continue };
            let Some(rail) = board.rails.get(index) else { continue };
            if is_in_archive(n.position, zone, n.size) || is_on_pad(n.position, pad, n.size) {
                bounced.push((n.id.clone(), Point { x: rail.x, y: rail.y }));
            }
        }
        // DOC-023: so does a doc.
        for n in &moved_docs {
            let NodeKind::Doc { index } = n.kind else { continue };
            let Some(doc) = board.docs.get(index) else { continue };
            if is_in_archive(n.position, zone, n.size) || is_on_pad(n.position, pad, n.size) {
                bounced.push((n.id.clone(), Point { x: doc.x, y: doc.y }));
            }
        }
        bounced.extend(tickets_back);
        for (id, back) in &bounced {
            if let Some(n) = self.node_mut(id) {
                n.position = *back;
            }
        }
        let is_bounced = |id: &str| bounced.iter().any(|(b, _)| b == id);

        // BOARD-062, FRAME-010: what lands in a frame is in it; nothing to save but where.
        let patches: Vec<NodePatch> = moved_cards
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| {
                let card = &board.cards[n.card_index().unwrap_or(0)];
                // BOARD-063: a result dropped outside the stack is restored where it lands.
                let archived = !is_terminal(card) && is_in_archive(n.position, zone, card_size(card));
                NodePatch {
                    session_id: n.id.clone(),
                    x: Some(js::round(n.position.x)),
                    y: Some(js::round(n.position.y)),
                    archived: Some(archived),
                    ..NodePatch::default()
                }
            })
            .collect();
        let running: Vec<nodus_domain::SessionCard> = patches
            .iter()
            .filter_map(|p| {
                let card = board.cards.iter().find(|c| c.node.session_id == p.session_id)?;
                (p.archived == Some(true)
                    && !card.node.archived
                    && card.live
                    && card.status != nodus_domain::SessionStatus::Done)
                    .then(|| card.clone())
            })
            .collect();
        let notes: Vec<nodus_domain::BoardNote> = moved_notes
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .filter_map(|n| match n.kind {
                NodeKind::Note { index: Some(i) } => Some(nodus_domain::BoardNote {
                    x: js::round(n.position.x),
                    y: js::round(n.position.y),
                    ..board.notes[i].clone()
                }),
                _ => None,
            })
            .collect();
        let views: Vec<nodus_domain::ViewPatch> = moved_views
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| nodus_domain::ViewPatch {
                id: n.id.clone(),
                x: Some(js::round(n.position.x)),
                y: Some(js::round(n.position.y)),
                w: None,
                h: None,
                title: None,
                starts_sessions: None,
            })
            .collect();
        let shapes_moved: Vec<(String, Point)> = moved_shapes
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let tiles_moved: Vec<(String, Point)> = moved_tiles
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let goals_moved: Vec<(String, Point)> = moved_goals
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let rails_moved: Vec<(String, Point)> = moved_rails
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let consultants_moved: Vec<(String, Point)> = moved_consultants
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let docs_moved: Vec<(String, Point)> = moved_docs
            .iter()
            .filter(|n| !is_bounced(&n.id))
            .map(|n| (n.id.clone(), n.position))
            .collect();
        // FRAME-016: what's let go of in a frame partly past its edges grows
        // it, judged where it landed; not what goes onto a rail, back where
        // it was, or into the archive.
        let landed: Vec<(String, Rect, Rect)> = moved
            .iter()
            .filter(|n| !is_bounced(&n.id) && !on_rail(&n.id) && !taking(&n.id))
            .filter(|n| !patches.iter().any(|p| p.session_id == n.id && p.archived == Some(true)))
            .map(|n| (n.id.clone(), n.rect(), n.rect()))
            .collect();
        // TICKET-014, TICKET-015: notes going onto a rail stay where they
        // were let go until they're its tickets, and a card until it's put
        // on it or goes back.
        let released: Vec<String> = moved
            .iter()
            .map(|n| n.id.clone())
            .filter(|id| !on_rail(id) && !taking(id))
            .collect();
        if let Some((rail, session, at, back)) = take {
            self.ask_to_take(&rail, &session, at, back, cx);
        }

        // 29 USAGE-065: cards dropped on the archive, not moved within it.
        let archiving = patches.iter().any(|p| {
            p.archived == Some(true)
                && board
                    .cards
                    .iter()
                    .any(|c| c.node.session_id == p.session_id && !c.node.archived)
        });
        // BOARD-065: the cards in one patch, then each moved note and view.
        let apply = move |c: &mut BoardCanvas, cx: &mut Context<'_, BoardCanvas>| {
            if archiving {
                c.used(Feature::SessionArchive, Via::Drag, None, cx);
            }
            c.state.update(cx, |s, cx| {
                s.patch_cards(patches, cx);
                for note in notes {
                    s.save_note(note, cx);
                }
                for view in views {
                    s.patch_view(view, cx);
                }
                s.move_docs(&docs_moved, cx);
            });
            c.move_shapes(&shapes_moved, cx);
            c.move_tiles(&tiles_moved, cx);
            c.move_goals(&goals_moved, cx);
            c.move_rails(&rails_moved, cx);
            c.move_consultants(&consultants_moved, cx);
            for (rail, notes) in onto_rails {
                c.notes_to_rail(&rail, notes, cx);
            }
            // One going onto a rail glides into its place there, and one
            // going into a view into its tray (TICKET-060).
            for (ticket, land, from) in tickets_landed {
                c.land_ticket(&ticket, &land, cx).detach();
                c.after_landing(&ticket.id, &land, from, cx);
            }
            c.grow_frames_round(&landed, cx);
        };
        // BOARD-064: archiving a running session asks first.
        if !running.is_empty() {
            let ask = self.confirm_archive_drop(&running, cx);
            cx.spawn(async move |this, cx| {
                let ok = ask.await.unwrap_or(false);
                let _ = this.update(cx, |c, cx| {
                    if ok {
                        c.recorded(cx, apply);
                    } else {
                        let starts = c.drag_start.clone();
                        for n in &mut c.nodes {
                            if let Some(p) = starts.get(&n.id) {
                                n.position = *p;
                            }
                        }
                    }
                    for id in &released {
                        c.busy.remove(id);
                    }
                    c.drag_start.clear();
                    c.rebuild(cx);
                });
            })
            .detach();
            return;
        }
        self.recorded(cx, apply);
        for id in &released {
            self.busy.remove(id);
        }
        self.drag_start.clear();
        self.rebuild(cx);
    }

    fn confirm_archive_drop(
        &mut self,
        running: &[nodus_domain::SessionCard],
        cx: &mut Context<'_, Self>,
    ) -> tokio::sync::oneshot::Receiver<bool> {
        let (title, message) = if running.len() == 1 {
            let card = &running[0];
            let doing = if card.status == nodus_domain::SessionStatus::Waiting {
                "waiting for you"
            } else {
                "working"
            };
            (
                "Archive a running session?".to_owned(),
                format!(
                    "“{}” is still {doing}. The Claude process will be stopped.",
                    super::layout::card_title(card)
                ),
            )
        } else {
            (
                format!("Archive {} running sessions?", running.len()),
                "Some of these sessions are still working. Their Claude processes will be stopped.".to_owned(),
            )
        };
        self.confirm(title, message, "Stop & Archive", true, cx)
    }

    // ---- the wheel and pinch -------------------------------------------------------------

    /// A wheel event over the board (the pane or a node that didn't take
    /// it), or one a view's page didn't use (VIEW-047). A mouse's wheel pans
    /// as a trackpad does (BOARD-179).
    pub(crate) fn wheel(&mut self, e: &ScrollEvent, cx: &mut Context<'_, Self>) {
        let platform = Platform::CURRENT;
        let (dx, dy) = dom_delta(e.delta);
        let m = e.modifiers;
        let (px, py) = self.local(e.position);
        // BOARD-077: the open panel's results scroll.
        if self.stack_open() && !m.control {
            let max = super::layout::stack_scroll_max(self.stack_results().len());
            if max > 0.0 && contains_point(self.zone(), self.to_flow(e.position)) {
                let next = (self.stack_scroll.min(max) + dy / self.viewport.zoom).clamp(0.0, max);
                self.stack_scroll = next;
                self.stack_scrolling = true;
                self.stack_scroll_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(160))
                        .await;
                    let _ = this.update(cx, |c, cx| {
                        c.stack_scrolling = false;
                        cx.notify();
                    });
                }));
                self.rebuild(cx);
                return;
            }
        }
        let zoom_key = if platform.is_mac() { m.platform } else { m.control };
        let zoom = if m.control {
            // A pinch arrives as a ctrl-wheel (×10 on a Mac).
            Some(viewport::wheel_zoom_exponent(dy, 0, platform.is_mac()))
        } else if zoom_key && !self.space {
            Some(viewport::wheel_zoom_exponent(dy, 0, false))
        } else {
            None
        };
        if let Some(exp) = zoom {
            let vp = viewport::zoom_about(self.viewport, self.viewport.zoom * 2f64.powf(exp), px, py);
            self.set_viewport(vp, Some(300), cx);
        } else {
            let (dx, dy) = if !platform.is_mac() && m.shift && dy == 0.0 {
                // GPUI already turned Shift+wheel horizontal off a Mac.
                (0.0, dx)
            } else {
                (dx, dy)
            };
            let vp = viewport::wheel_pan(self.viewport, dx, dy, 0, m.shift, platform.is_mac());
            self.set_viewport(vp, Some(150), cx);
        }
    }

    /// A trackpad pinch: Chromium sent it as a ctrl-wheel of
    /// `deltaY = −100·ln(scale)`.
    pub(crate) fn pinch(&mut self, e: &PinchEvent, cx: &mut Context<'_, Self>) {
        let scale = 1.0 + f64::from(e.delta);
        if scale <= 0.0 {
            return;
        }
        let dy = -100.0 * scale.ln();
        let exp = viewport::wheel_zoom_exponent(dy, 0, Platform::CURRENT.is_mac());
        let (px, py) = self.local(e.position);
        let vp = viewport::zoom_about(self.viewport, self.viewport.zoom * 2f64.powf(exp), px, py);
        self.set_viewport(vp, Some(300), cx);
    }

    // ---- keys ---------------------------------------------------------------------------------

    /// The board's key listener (BOARD-156…BOARD-170). `typing`: focus is in
    /// a text field (or a terminal). True when the key was the board's.
    /// What a key changes on the board is one step ⌘Z takes back
    /// (BOARD-191), but for ⌘Z's and ⇧⌘Z's own changes.
    pub fn on_key_down(&mut self, e: &KeyDownEvent, typing: bool, cx: &mut Context<'_, Self>) -> bool {
        let undo = e.keystroke.key.eq_ignore_ascii_case("z") && Platform::CURRENT.mod_key(&e.keystroke.modifiers);
        if typing || undo {
            return self.board_key(e, typing, cx);
        }
        self.recorded(cx, |c, cx| c.board_key(e, typing, cx))
    }

    fn board_key(&mut self, e: &KeyDownEvent, typing: bool, cx: &mut Context<'_, Self>) -> bool {
        let platform = Platform::CURRENT;
        let m = e.keystroke.modifiers;
        let key = e.keystroke.key.to_lowercase();
        let ch = e
            .keystroke
            .key_char
            .as_deref()
            .map_or_else(|| key.clone(), str::to_lowercase);
        let modk = platform.mod_key(&m);
        let other = platform.other_mod_key(&m);
        // BOARD-141: the confirm's button has the keyboard: Enter or Space
        // confirms, Escape cancels.
        if self.confirm.is_some() {
            match key.as_str() {
                "escape" => self.resolve_confirm(false, cx),
                "enter" | "space" => self.resolve_confirm(true, cx),
                _ => return false,
            }
            return true;
        }
        let cover = self.cover(typing, cx);
        // Space held alone pans (React Flow's panActivationKeyCode).
        if key == "space" && !typing && !m.modified() {
            self.space = true;
        }
        // BOARD-157: ⌘K opens search (spec 11).
        if key == "k" && modk && !m.shift && !m.alt && !other {
            if !cover.search_key() {
                return false;
            }
            if cover.preview {
                self.state.update(cx, |s, cx| {
                    s.preview_session_id = None;
                    cx.notify();
                });
            }
            self.open_search(Via::Shortcut, cx);
            return true;
        }
        // BOARD-158.
        if !cover.shortcuts() {
            return false;
        }
        // BOARD-159: the board's undo, for everything on it.
        if key == "z" && modk && !m.alt && !other {
            return if m.shift {
                self.redo(Via::Shortcut, cx)
            } else {
                self.undo(Via::Shortcut, cx)
            };
        }
        let sel = self.selected_cards();
        let note_sel = self.selected_notes();
        let view_sel = self.selected_views();
        let shape_sel = self.selected_shapes();
        let doc_sel = self.selected_docs();
        let ticket_sel = self.selected_tickets();
        let rail_sel = self.selected_ids(|k| matches!(k, NodeKind::Rail { .. }));
        let any = !sel.is_empty()
            || !note_sel.is_empty()
            || !view_sel.is_empty()
            || !shape_sel.is_empty()
            || !doc_sel.is_empty()
            || !ticket_sel.is_empty()
            || !rail_sel.is_empty();
        let plain = !m.platform && !m.control && !m.alt;
        match key.as_str() {
            // BOARD-160.
            "escape" => {
                // RING-007: the ring closes first.
                if self.ring_close(cx) {
                    return true;
                }
                // SRV-182: Esc stops following first.
                if self.stop_following(cx) {
                    return true;
                }
                // ASK-063: then the answer bubble closes.
                if self.close_answer(cx) {
                    return true;
                }
                // INKUI-023: the ink puts its tool down or lets go of its stroke first.
                if self.ink_escape(cx) {
                    return false;
                }
                if self.stack_open() {
                    self.close_stack(cx);
                }
                if any {
                    self.clear_selection(cx);
                }
                false
            }
            // BOARD-161.
            "a" if modk && !m.shift && !m.alt => {
                self.select_all_active(cx);
                true
            }
            // GROUP-001, GROUP-003, FRAME-020: ⌘G glues the selection
            // together, ⇧⌘G takes it apart, ⌥⌘G frames it.
            "g" if modk && !other => {
                let things = self.selected_things();
                if things.is_empty() {
                    return false;
                }
                match (m.shift, m.alt) {
                    (false, false) => self.group_things(&things, Via::Shortcut, cx),
                    (true, false) => self.ungroup_things(&things, Via::Shortcut, cx),
                    (false, true) => self.frame_things(&things, Via::Shortcut, cx),
                    (true, true) => return false,
                }
                true
            }
            // BOARD-178: copy and paste notes.
            "c" if modk && !m.shift && !m.alt && !other => self.copy_notes(cx),
            "v" if modk && !m.shift && !m.alt && !other => self.paste_notes(cx),
            // BOARD-163.
            "backspace" | "delete" if !modk && !m.alt => {
                // INKUI-022: the selected stroke goes first.
                if self.ink_delete_selected(cx) {
                    return true;
                }
                if !any {
                    return false;
                }
                // BOARD-121: the rest waits for the notes' answer, if they ask,
                // then for the rails' (RAIL-032).
                self.delete_notes_then(
                    &note_sel,
                    move |c, cx| {
                        c.delete_rails_then(
                            &rail_sel,
                            move |c, cx| {
                                // SHAPE-020.
                                if !shape_sel.is_empty() {
                                    c.delete_shapes(&shape_sel, cx);
                                }
                                c.archive_cards(&sel, Via::Shortcut, cx);
                                c.delete_views(&view_sel, cx);
                                // DOC-027: the cards go; their files stay.
                                if !doc_sel.is_empty() {
                                    c.remove_docs_asking(doc_sel, cx);
                                }
                                // TICKET-031: as `Delete ticket` takes them.
                                if !ticket_sel.is_empty() {
                                    c.delete_tickets(&ticket_sel, cx);
                                }
                            },
                            cx,
                        );
                    },
                    cx,
                );
                true
            }
            // BOARD-164.
            "enter" if !modk && !m.shift => {
                if sel.len() == 1 {
                    self.open_card(&sel[0], cx);
                    true
                } else if sel.is_empty() && note_sel.len() == 1 {
                    self.set_renaming(Some(note_sel[0].clone()), cx);
                    true
                } else if sel.is_empty()
                    && note_sel.is_empty()
                    && let [one] = shape_sel.as_slice()
                    && self.shape(one).is_some_and(|s| s.kind.has_text())
                {
                    // SHAPE-012: Return writes in the one selected shape.
                    self.set_renaming(Some(one.clone()), cx);
                    true
                } else if let [one] = doc_sel.as_slice()
                    && sel.is_empty()
                    && note_sel.is_empty()
                    && shape_sel.is_empty()
                    && view_sel.is_empty()
                {
                    // DOC-024: Return opens the one thing selected, a doc.
                    let one = one.clone();
                    self.open_doc(&one, cx);
                    true
                } else {
                    false
                }
            }
            // SHAPE-064: ⌥ and an arrow key make from the one thing selected,
            // as a click on that side's dot does.
            "left" | "right" | "up" | "down" if m.alt && !modk && !m.shift && !other => {
                let things = self.selected_things();
                let Some(side) = super::overlays::ink::edges::side_for_key(&key) else {
                    return false;
                };
                match things.as_slice() {
                    [one] if self.attach_rect(one).is_some() => {
                        let one = one.clone();
                        self.edge_add(&one, side, cx);
                        true
                    }
                    _ => false,
                }
            }
            // BOARD-185: ⇧1 zooms to fit, as the pane menu's Zoom to fit does.
            "1" if plain && m.shift => {
                self.fit_active(320.0, cx);
                true
            }
            _ if plain => match ch.as_str() {
                // BOARD-165.
                "n" => {
                    self.create_session(None, SessionKind::Claude, Via::Shortcut, cx);
                    true
                }
                "t" => {
                    self.create_session(None, SessionKind::Terminal, Via::Shortcut, cx);
                    true
                }
                // BOARD-166, BOARD-167, BOARD-169: the prompt bar and ink (spec 11).
                // BAR-034: record, or stop and transcribe.
                "v" => {
                    if e.is_held {
                        return false;
                    }
                    self.bar_toggle_voice(cx);
                    true
                }
                // ASK-024: with something picked, the selection bar's field
                // takes the keyboard; BAR-033: else the prompt bar, with `/`
                // typed.
                "/" => {
                    if !self.ask_focus_from_board(cx) {
                        self.bar_focus_from_board(Some("/".to_owned()), cx);
                    }
                    true
                }
                "p" | "a" | "r" | "x" => {
                    if let Some(tool) = super::overlays::ink::tool_for_key(&ch) {
                        self.ink_set_tool(tool, None, cx);
                        self.overlays.ink.by_key = true;
                    }
                    true
                }
                // BOARD-168.
                "e" => {
                    let active: Vec<bool> = self
                        .board
                        .as_ref()
                        .map(|b| {
                            b.cards
                                .iter()
                                .filter(|c| sel.contains(&c.node.session_id) && !c.node.archived)
                                .map(is_expanded)
                                .collect()
                        })
                        .unwrap_or_default();
                    if active.is_empty() {
                        // DOC-024, DOC-034: or opens or folds the docs.
                        return self.toggle_docs(&doc_sel, cx);
                    }
                    let expand = active.iter().any(|e| !e);
                    self.expand_cards(&sel, expand, Via::Shortcut, cx);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn on_key_up(&mut self, e: &KeyUpEvent, cx: &mut Context<'_, Self>) {
        if e.keystroke.key == "space" && self.space {
            self.space = false;
            cx.notify();
        }
    }

    /// Window blur and any context menu let go of held keys.
    pub fn release_keys(&mut self, cx: &mut Context<'_, Self>) {
        self.space = false;
        // The press the ring was opened with is lost.
        self.ring_drop(cx);
        // INKUI-012, INKUI-020: a gesture the window lost goes.
        self.overlays.ink.drop_gesture();
    }

    /// What is over the board now (`typing`: a field has the keyboard).
    pub(crate) fn cover(&self, typing: bool, cx: &gpui::App) -> Cover {
        let s = self.state.read(cx);
        Cover {
            modal: s.session_window.is_open(),
            preview: s.preview_session_id.is_some(),
            agents: s.agent_view.is_some(),
            diff: s.diff_open,
            overlay: self.overlay_open(cx),
            typing,
        }
    }

    /// BOARD-171: the app menu's board commands.
    pub fn on_menu(&mut self, command: MenuCommand, cx: &mut Context<'_, Self>) {
        // RPT-002: nothing starts behind the report dialog.
        if !self.cover(false, cx).menu() || self.state.read(cx).report_open {
            return;
        }
        match command {
            // SPLIT-005: with room in the session window, beside what it shows.
            MenuCommand::NewSession | MenuCommand::NewTerminal => {
                let kind = if command == MenuCommand::NewSession {
                    SessionKind::Claude
                } else {
                    SessionKind::Terminal
                };
                let beside = {
                    let panes = &self.state.read(cx).session_window;
                    panes.has_room().then(|| panes.focused().map(str::to_owned)).flatten()
                };
                match beside {
                    Some(next_to) => self.create_session_beside(&next_to, kind, Via::Menu, cx),
                    None => self.create_session(None, kind, Via::Menu, cx),
                }
            }
            // MODAL-031: over the session window (and the preview), which close.
            MenuCommand::Search => {
                self.state.update(cx, |s, cx| {
                    s.session_window.clear();
                    s.preview_session_id = None;
                    cx.notify();
                });
                self.open_search(Via::Menu, cx);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_window_keeps_the_boards_keys_but_not_the_menus_search() {
        // MODAL-031: with the session window up, no shortcut and no ⌘K…
        let modal = Cover {
            modal: true,
            ..Cover::default()
        };
        assert!(!modal.search_key());
        assert!(!modal.shortcuts());
        // …but the menu's Search Sessions… still comes (and closes it).
        assert!(modal.menu());
        // A bare board takes all three.
        let bare = Cover::default();
        assert!(bare.search_key() && bare.shortcuts() && bare.menu());
        // TRANS-024: the preview gives way to ⌘K, not to the other shortcuts.
        let preview = Cover {
            preview: true,
            ..Cover::default()
        };
        assert!(preview.search_key());
        assert!(!preview.shortcuts());
        assert!(preview.menu());
        // An overlay, the agents viewer or the diff take the menu's too.
        for cover in [
            Cover {
                overlay: true,
                ..Cover::default()
            },
            Cover {
                agents: true,
                ..Cover::default()
            },
            Cover {
                diff: true,
                ..Cover::default()
            },
        ] {
            assert!(!cover.search_key() && !cover.shortcuts() && !cover.menu());
        }
        // A field (or a focused terminal) keeps its keys; the menu still works.
        let typing = Cover {
            typing: true,
            ..Cover::default()
        };
        assert!(!typing.search_key() && !typing.shortcuts() && typing.menu());
    }

    #[test]
    fn multi_selects_with_shift_or_meta_alone() {
        let m = |shift, platform, control| Modifiers {
            shift,
            platform,
            control,
            ..Modifiers::default()
        };
        assert!(multi_select(&m(true, false, false)));
        assert!(multi_select(&m(false, true, false)));
        assert!(!multi_select(&m(true, true, false)));
        // Ctrl never adds to the selection, on any platform.
        assert!(!multi_select(&m(false, false, true)));
    }

    #[test]
    fn reads_wheel_deltas_as_chromium_reports_them() {
        let (dx, dy) = dom_delta(ScrollDelta::Pixels(gpui::point(gpui::px(3.), gpui::px(-10.))));
        assert_eq!((dx, dy), (-3.0, 10.0));
    }
}
