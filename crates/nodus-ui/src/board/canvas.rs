//! The board canvas (`BoardCanvas` in `BoardView.tsx`): one project's
//! pannable, zoomable board, with React Flow's mechanics re-implemented
//! (spec 09, Canvas mechanics). This file holds its state, the scene
//! rebuild, the viewport and its persistence, toasts, confirms and the
//! archive stack's state; `input.rs` routes the pointer and keys,
//! `render.rs` draws it, `commands.rs` and `menus.rs` are what the board
//! does.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Bounds, Context, Entity, FocusHandle, Pixels, Point as GPoint, Subscription, Task};
use nodus_board::geometry::{Point, Size};
use nodus_domain::{BoardNote, BoardSnapshot, NodePatch, Rect, ViewPatch, Viewport};
use tokio::sync::oneshot;

use super::edges::{self, Edge};
use super::fuzzy::fuzzy_match;
use super::layout::{self, card_title, stack_rank, stack_zone};
use super::nodes::{ArchiveStack, BoardActions, BoardCx, BoardPointer};
use super::scene::{self, BuildInput, FlowNode, NodeKind, StackView};
use super::viewport::{self, Flight as VpFlight};
use crate::components::context_menu::{Menu, MenuItem, MenuLayer};
use crate::state::{AppState, StateEvent};

/// How long the viewport waits after a move ends before it's saved (BOARD-…).
pub const SAVE_VIEWPORT_MS: u64 = 400;
/// How long a toast stays (BOARD-139).
pub const TOAST_MS: u64 = 4200;
/// ASK-087: how long an ask's pill stays, its shortcut hint to act on.
pub const PILL_MS: u64 = 8000;
/// How long a name from Claude takes to land in a section's header.
pub const NAME_LANDING_MS: u64 = 1200;
/// A title click waits this long for a double-click (BOARD-043).
pub const TITLE_CLICK_MS: u64 = 240;
/// `HOME_FREE_SPACE` and `HOME_ARCHIVE_ROWS_H` (BOARD-032).
const HOME_FREE_SPACE: f64 = 760.0;
const HOME_ARCHIVE_ROWS_H: f64 = 64.0 + 3.0 * 240.0;
/// The prompt bar's band at the canvas's foot (its row, 48 tall, 20 above
/// the edge, and some air), which an empty board's fit keeps clear of.
const HOME_BAR_BAND: f64 = 80.0;

/// BOARD-139: the board's toast, one at a time (BAR-032). An ask's pill is
/// one too (ASK-087).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Toast {
    pub message: String,
    pub seq: u64,
    /// ASK-087: an ask's pill: the shortcut hint after its line, never cut,
    /// and the board's history as it was when it showed (it goes once
    /// anything else goes into the history, when the hint would be wrong).
    pub pill: Option<(String, u64)>,
}

/// A question the board is waiting on (`ConfirmRequest`).
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub danger: bool,
    pub serial: u64,
    reply: Option<oneshot::Sender<bool>>,
}

/// An animated viewport move under way.
pub(crate) struct ViewportAnim {
    pub flight: VpFlight,
    pub start: Instant,
    pub duration: Duration,
}

/// What the pointer is doing (React Flow's d3-drag, d3-zoom and pane
/// handlers, merged into one state machine).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Gesture {
    Idle,
    /// Left pressed on a node (or on the selection rectangle, `node: None`);
    /// a drag starts past 4px (BOARD-186).
    Press {
        node: Option<String>,
        start: GPoint<Pixels>,
        /// The pointer has gone past 4px: no click (BOARD-186).
        moved: bool,
        /// The press selected the node (BOARD-187): its click leaves the
        /// selection as it is.
        selected_by_press: bool,
        /// On the node's drag handle (section header, archive header, view head).
        handle: bool,
        /// On a card's title text (`.card-title`).
        title: bool,
        click_count: usize,
        shift: bool,
        meta: bool,
        ctrl: bool,
        multi: bool,
    },
    /// Nodes being dragged.
    Drag(DragState),
    /// Left pressed on the pane; a marquee starts past 4px (BOARD-186).
    PanePress {
        start: GPoint<Pixels>,
        click_count: usize,
    },
    /// The press that opened the ring, still down (RING-004).
    Ring,
    /// Held still in the ring's middle: the board listens until it's let go
    /// (RING-010).
    Talk,
    /// The marquee, from a flow point to the pointer.
    Marquee {
        from: Point,
        pointer: GPoint<Pixels>,
    },
    /// Middle-drag or Space-drag pan.
    Pan {
        last: GPoint<Pixels>,
    },
    /// Dragging in the minimap.
    MinimapPan {
        last: GPoint<Pixels>,
    },
    /// A frame's edge or corner pressed: it's resized from `rect` as the
    /// pointer moves from `start` (FRAME-013).
    FrameResize {
        id: String,
        edges: super::cards::present::ResizeEdges,
        start: GPoint<Pixels>,
        rect: Rect,
    },
    /// A rail's bottom-right corner pressed: it's resized from `rect` as
    /// the pointer moves from `start`, its top-left kept (RAIL-028).
    RailResize {
        id: String,
        start: GPoint<Pixels>,
        rect: Rect,
    },
    /// A ticket's chip pressed: past 4px it's lifted (TICKET-026), else it's
    /// a click (TICKET-021). `grab` is where it was pressed, from the chip's
    /// top-left, in board units; `lift` is off on a read-only board.
    TicketPress {
        ticket: String,
        start: GPoint<Pixels>,
        grab: Point,
        lift: bool,
    },
    /// A ticket's chip lifted, following the pointer (TICKET-026).
    TicketDrag {
        ticket: String,
        start: GPoint<Pixels>,
        grab: Point,
        pointer: GPoint<Pixels>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DragState {
    /// The grabbed node; None when the selection rectangle is dragged.
    pub node: Option<String>,
    /// Dragged nodes in document order, each with the pointer's offset from
    /// its corner (flow units).
    pub items: Vec<(String, Point)>,
    /// The pointer, flow units (`lastPos`).
    pub last: Point,
    /// The pointer, window coordinates, for the auto-pan.
    pub pointer: GPoint<Pixels>,
}

/// The frame being dragged by its header, and what travels with it: what's
/// in it, and what's glued to that (FRAME-014).
#[derive(Debug, Clone)]
pub(crate) struct SectionDrag {
    pub last: Point,
    pub members: Vec<String>,
}

/// A node's drawn box gliding to where it should be.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Glide {
    pub from: Rect,
    pub to: Rect,
    pub start: Instant,
    pub delay: Duration,
    pub duration: Duration,
    pub ease: fn(f32) -> f32,
}

impl Glide {
    pub fn at(&self, now: Instant) -> Rect {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed < self.delay {
            return self.from;
        }
        let t = (elapsed - self.delay).as_secs_f64() / self.duration.as_secs_f64().max(1e-9);
        if t >= 1.0 {
            return self.to;
        }
        let e = f64::from((self.ease)(t as f32));
        let mix = |a: f64, b: f64| a + (b - a) * e;
        Rect {
            x: mix(self.from.x, self.to.x),
            y: mix(self.from.y, self.to.y),
            w: mix(self.from.w, self.to.w),
            h: mix(self.from.h, self.to.h),
        }
    }

    pub fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= self.delay + self.duration
    }
}

/// One project's board. BOARD-004: the shell drops it when the project
/// changes, and with it every timer it holds (title click, stack scroll, the
/// viewport save: a move in its last 400ms is lost, as in 0.9.4) and its
/// subscriptions to the store and the menu; the keys reach it only while the
/// shell holds it.
pub struct BoardCanvas {
    pub state: Entity<AppState>,
    pub menus: Entity<MenuLayer>,
    pub project_id: String,
    pub(crate) focus: FocusHandle,
    /// The snapshot as the store has it, and as the board draws it (runs and
    /// view brains removed, BOARD-003).
    pub(crate) source: Option<BoardSnapshot>,
    pub(crate) board: Option<BoardSnapshot>,
    pub(crate) nodes: Vec<FlowNode>,
    pub(crate) edges: Vec<Edge>,

    pub(crate) viewport: Viewport,
    pub(crate) anim: Option<ViewportAnim>,
    /// The canvas element, in window coordinates.
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) initialized: bool,
    pub(crate) moving: bool,
    /// The zoom changed during this move: node text paints from stepped
    /// glyph sizes until it ends (`units::Zoomed`).
    pub(crate) zooming: bool,
    pub(crate) move_end: Option<Task<()>>,
    pub(crate) save_timer: Option<Task<()>>,

    pub(crate) gesture: Gesture,
    pub(crate) space: bool,
    pub(crate) pointer: Option<GPoint<Pixels>>,
    /// The post-marquee selection rectangle (`nodesSelectionActive`).
    pub(crate) selection_rect: bool,
    pub(crate) title_pressed: Rc<Cell<bool>>,
    pub(crate) chat_pressed: Rc<Cell<bool>>,
    pub(crate) title_click: Option<Task<()>>,

    // Nodes that keep their live position while the store changes.
    pub(crate) busy: HashSet<String>,
    pub(crate) drag_start: HashMap<String, Point>,
    pub(crate) archive_busy: bool,
    pub(crate) last_archive_pos: Option<Point>,
    pub(crate) section_drag: Option<SectionDrag>,
    pub(crate) held: HashMap<String, Rect>,
    /// Where each thing a resize holds was before it, which says the frame
    /// it's in when it's let go of (FRAME-016).
    pub(crate) resize_from: HashMap<String, Rect>,
    /// Shapes held at the height their words need while they're written in
    /// (SHAPE-050), apart from ones held by a resize.
    pub(crate) fitting: HashSet<String>,
    /// BOARD-190: the guides what's dragged snapped to, in board units.
    pub(crate) guides: Vec<(Point, Point)>,
    pub(crate) raised: HashSet<String>,
    pub(crate) glides: HashMap<String, Glide>,
    /// What just happened that motion marks: arrivals, Claude drawing, runs
    /// finishing (spec 15).
    pub(crate) moments: super::moments::Moments,
    /// Cards and notes, each its own cached view (`node_view`).
    pub(crate) node_views: HashMap<String, Entity<super::node_view::NodeView>>,

    pub(crate) renaming: Option<String>,
    pub(crate) archive_hot: bool,
    pub(crate) hot_section: Option<String>,
    pub(crate) naming: HashMap<String, Option<String>>,
    /// Frames from before frames had a size, given theirs (FRAME-003): each
    /// once, so a server that doesn't keep sizes isn't asked again and again.
    pub(crate) settled_frames: HashSet<String>,
    pub(crate) moving_section: bool,
    pub(crate) moving_archive: bool,

    /// The merge dialog's sources and the focus a search gave it (spec 11).
    pub merge: Option<Vec<super::bar::MergeSource>>,
    pub merge_focus: Option<String>,
    /// ⌘K search is up, and its query, kept between openings (spec 11).
    pub search_open: bool,
    pub search_query: String,
    /// The New view dialog is up, for a view centred on this point or in
    /// view (spec 04).
    pub view_dialog: Option<(Option<Point>, crate::usage::Via)>,
    /// GOAL-010: the New goal dialog, while it's up.
    pub goal_dialog: Option<super::goals::GoalAsk>,
    /// DOC-062: the New doc dialog, while it's up.
    pub doc_dialog: Option<super::docs::NewDocAsk>,
    /// The New coordinator dialog is up (spec 22).
    pub coordinator_dialog: bool,
    /// The New consultant dialog is up (CONS-051).
    pub consultant_dialog: bool,
    /// The consultant whose review is up, by its card's id (CONS-085).
    pub consultant_review: Option<String>,
    /// Rails' fields, cards and dialogs (spec 23).
    pub(crate) rails: super::rails::RailsUi,

    /// The card a search jump flashes, since when (BOARD-036).
    pub(crate) flash: Option<(String, Instant)>,
    pub(crate) flash_timer: Option<Task<()>>,

    pub(crate) toast: Option<Toast>,
    toast_seq: u64,
    toast_timer: Option<Task<()>>,
    pub(crate) confirm: Option<Confirm>,
    confirm_serial: u64,

    // The archive stack.
    pub(crate) stack_open_flag: bool,
    pub(crate) stack_query: String,
    pub(crate) stack_hover: bool,
    pub(crate) stack_dismissed: bool,
    pub(crate) stack_raised: bool,
    raise_timer: Option<Task<()>>,
    pub(crate) stack_scroll: f64,
    pub(crate) stack_scrolling: bool,
    pub(crate) stack_scroll_timer: Option<Task<()>>,
    pub(crate) flights: HashMap<String, scene::Flight>,
    flight_timer: Option<Task<()>>,
    /// SCHED-032: redraws the board now and then while it has tiles, so their
    /// rings and `Next in …` keep up with the clock.
    pub(crate) tile_tick: Option<Task<()>>,
    /// SCHED-048: a node to show once it's on the board, and when that was asked.
    show_when_there: Option<(String, Instant)>,
    /// CHAT-054: the sessions a fork is being started from.
    pub(crate) forking: HashSet<String>,

    pub(crate) draft_id: String,
    pub(crate) starting_notes: HashSet<String>,
    pub(crate) last_in_modal: Vec<String>,
    /// The docs whose Claude shows beside them, as last built (DOC-031).
    pub(crate) last_with_claude: HashSet<String>,
    /// The docs with a comment being written, as last built (DOC-111).
    pub(crate) last_drafting: HashSet<String>,
    /// SRV-222: the board is a server's whose hello doesn't say `rails`, so
    /// its rails can't be changed from here.
    pub(crate) rails_off: bool,
    /// RAIL-193: the board is a server's whose hello says `rails` but not
    /// `rail-setup`, so a link from a rail's right port ends loose there.
    pub(crate) rail_setup_off: bool,
    /// 28 CHECK-134: the board is a server's whose hello doesn't say
    /// `checks`, so its rails show no checks and none can be changed.
    pub(crate) checks_off: bool,
    /// SRV-241: the board is a server's whose hello doesn't say
    /// `coordinators`, so it can't start or change a coordinator from here.
    pub(crate) coordinators_off: bool,
    /// The pane the keyboard was last in (SPLIT-022).
    pub(crate) last_focused: Option<String>,
    pub(crate) run_ids: HashSet<String>,
    pub(crate) view_starts: HashMap<String, f64>,
    pub(crate) section_field: Option<(String, Entity<gpui::component::input::InputState>)>,
    pub(crate) section_field_sub: Option<Subscription>,
    pub(crate) clock: Instant,
    /// The prompt bar, search, the merge dialog and the ink (spec 11).
    pub(crate) overlays: super::overlays::Overlays,
    /// ⌘Z's history (BOARD-159, BOARD-191), and the board as it was when
    /// each step being recorded began (BOARD-192).
    pub(crate) history: nodus_board::drawing::BoardHistory,
    pub(crate) recording: Vec<Option<BoardSnapshot>>,
    /// BOARD-196: what sessions' board tools just changed, by id, glowing
    /// since then; and the timer that lets the glow go.
    pub(crate) glows: HashMap<String, Instant>,
    pub(crate) glow_timer: Option<Task<()>>,
    /// A link whose label the menu asked to write, opened when next drawn.
    pub(crate) pending_link_label: Option<String>,
    /// The board was read-only when last drawn (SRV-028).
    pub(crate) read_only_seen: bool,
    /// Cards just collapsed: the board takes the keyboard from any that had
    /// it when next drawn (XCARD-026).
    pub(crate) collapsed: Vec<String>,
    /// What this window last told the server of where it is (SRV-180).
    pub(crate) presence: super::presence::PresenceOut,
    _subscriptions: Vec<Subscription>,
}

impl BoardCanvas {
    pub fn new(
        state: Entity<AppState>,
        menus: Entity<MenuLayer>,
        project_id: String,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&state, |this, _, cx| this.sync(cx)),
            cx.subscribe(&state, |this, _, e: &StateEvent, cx| match e {
                StateEvent::BoardMenu(command) => this.on_menu(*command, cx),
                StateEvent::RunFinished(run) => this.run_finished(run, cx),
                StateEvent::Toast(message) => this.show_toast(message.clone(), cx),
                StateEvent::SettingsChanged => {}
                StateEvent::ShowNode(id) => this.show_node(id, cx),
                StateEvent::JumpToNode(id) => this.jump_to_node(id, cx),
                StateEvent::Fork(from) => this.fork_session(from, cx),
                StateEvent::ToolChange { session_id, change } => this.tool_changed(session_id, change, cx),
                StateEvent::TurnEnded(session_id) => this.history.end_turn(session_id),
                StateEvent::RailSetupFixed(change) => this.rail_setup_fixed(change, cx),
            }),
        ];
        let mut canvas = Self {
            state,
            menus,
            project_id,
            focus: cx.focus_handle(),
            source: None,
            board: None,
            nodes: Vec::new(),
            edges: Vec::new(),
            viewport: viewport::initial(None),
            anim: None,
            bounds: Bounds::default(),
            initialized: false,
            moving: false,
            zooming: false,
            move_end: None,
            save_timer: None,
            gesture: Gesture::Idle,
            space: false,
            pointer: None,
            selection_rect: false,
            title_pressed: Rc::new(Cell::new(false)),
            chat_pressed: Rc::new(Cell::new(false)),
            title_click: None,
            busy: HashSet::new(),
            drag_start: HashMap::new(),
            archive_busy: false,
            last_archive_pos: None,
            section_drag: None,
            held: HashMap::new(),
            resize_from: HashMap::new(),
            fitting: HashSet::new(),
            guides: Vec::new(),
            raised: HashSet::new(),
            glides: HashMap::new(),
            moments: super::moments::Moments::default(),
            node_views: HashMap::new(),
            renaming: None,
            archive_hot: false,
            hot_section: None,
            naming: HashMap::new(),
            settled_frames: HashSet::new(),
            moving_section: false,
            moving_archive: false,
            merge: None,
            merge_focus: None,
            search_open: false,
            search_query: String::new(),
            view_dialog: None,
            goal_dialog: None,
            doc_dialog: None,
            coordinator_dialog: false,
            consultant_dialog: false,
            consultant_review: None,
            rails: super::rails::RailsUi::default(),
            flash: None,
            flash_timer: None,
            toast: None,
            toast_seq: 0,
            toast_timer: None,
            confirm: None,
            confirm_serial: 0,
            stack_open_flag: false,
            stack_query: String::new(),
            stack_hover: false,
            stack_dismissed: false,
            stack_raised: false,
            raise_timer: None,
            stack_scroll: 0.0,
            stack_scrolling: false,
            stack_scroll_timer: None,
            flights: HashMap::new(),
            flight_timer: None,
            tile_tick: None,
            show_when_there: None,
            forking: HashSet::new(),
            draft_id: uuid::Uuid::new_v4().to_string(),
            starting_notes: HashSet::new(),
            last_in_modal: Vec::new(),
            last_with_claude: HashSet::new(),
            last_drafting: HashSet::new(),
            rails_off: false,
            rail_setup_off: false,
            checks_off: false,
            coordinators_off: false,
            last_focused: None,
            run_ids: HashSet::new(),
            view_starts: HashMap::new(),
            section_field: None,
            section_field_sub: None,
            clock: Instant::now(),
            overlays: super::overlays::Overlays::default(),
            history: nodus_board::drawing::BoardHistory::default(),
            recording: Vec::new(),
            glows: HashMap::new(),
            glow_timer: None,
            pending_link_label: None,
            read_only_seen: false,
            collapsed: Vec::new(),
            presence: super::presence::PresenceOut::default(),
            _subscriptions: subscriptions,
        };
        canvas.sync(cx);
        canvas
    }

    /// Milliseconds on the canvas's monotonic clock (`performance.now()`).
    pub(crate) fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64() * 1000.0
    }

    /// The board as drawn.
    pub fn board(&self) -> Option<&BoardSnapshot> {
        self.board.as_ref()
    }

    /// A server board loaded while its server was away: read-only until
    /// the server is back and the board reloads (SRV-028).
    pub fn read_only(&self) -> bool {
        self.board.as_ref().is_some_and(|b| b.offline)
    }

    /// RAIL-161, SRV-222, RAIL-170: whether the board's rails and tickets
    /// can't be changed from here: it's read-only, or a server's whose hello
    /// doesn't say `rails`.
    pub(crate) fn rails_locked(&self) -> bool {
        self.read_only() || self.rails_off
    }

    /// COORD-061, SRV-241, SRV-245: whether the board's coordinator can't
    /// be started or changed from here: it's read-only, or a server's
    /// whose hello doesn't say `coordinators`.
    pub(crate) fn coordinators_locked(&self) -> bool {
        self.read_only() || self.coordinators_off
    }

    /// The board is a server project's (SRV-160): others may be on it.
    pub(crate) fn on_server(&self, cx: &App) -> bool {
        self.state
            .read(cx)
            .projects
            .iter()
            .any(|p| p.id == self.project_id && p.server.is_some())
    }

    /// Takes in a new snapshot from the store (BOARD-005, BOARD-003), and what
    /// follows the store: the terminal modal closing on a card (BOARD-103)
    /// and runs taken over (BOARD-105).
    pub(crate) fn sync(&mut self, cx: &mut Context<'_, Self>) {
        let (snapshot, in_modal, with_claude, drafting) = {
            let s = self.state.read(cx);
            let snapshot = s.board.clone().filter(|b| b.project.id == self.project_id);
            // SRV-222: a server board has rails while its server says so,
            // and SRV-241 coordinators.
            let server = s
                .projects
                .iter()
                .find(|p| p.id == self.project_id)
                .and_then(|p| p.server.is_some().then(|| s.server_of(p)));
            let lacks = |feature: &str| server.is_some_and(|server| !server.is_some_and(|server| server.has(feature)));
            self.rails_off = lacks(nodus_domain::FEATURE_RAILS);
            self.rail_setup_off = lacks(nodus_domain::FEATURE_RAIL_SETUP);
            self.checks_off = lacks(nodus_domain::FEATURE_CHECKS);
            self.coordinators_off = lacks(nodus_domain::FEATURE_COORDINATORS);
            (
                snapshot,
                (
                    s.session_window.ids().to_vec(),
                    s.session_window.focused().map(str::to_owned),
                ),
                s.docs.claude_shown.clone(),
                s.docs.drafting.clone(),
            )
        };
        // DOC-031: an open doc is wider while its Claude shows, and while
        // a comment is written in its margin (DOC-111).
        if with_claude != self.last_with_claude || drafting != self.last_drafting {
            let opened: Vec<String> = drafting.difference(&self.last_drafting).cloned().collect();
            self.last_with_claude = with_claude;
            self.last_drafting = drafting;
            self.rebuild(cx);
            // DOC-111: a margin opening beside an open doc: the board pans
            // just enough to show it whole, as opening it does (DOC-030).
            for id in opened {
                if let Some(node) = self.nodes.iter().find(|n| n.id == id && n.z > 0) {
                    let (p, size) = (node.position, node.size);
                    self.ensure_visible(p, size, cx);
                }
            }
        }
        if snapshot != self.source {
            let first = self.source.is_none();
            self.source = snapshot.clone();
            self.board = snapshot.map(|mut b| {
                // ACT-032: runs aren't on the board, but for a scheduled
                // action's, which comes out beside its tile (SCHED-026); nor
                // are the sessions inside the coordinator (COORD-004) or
                // working for a rail (RAIL-140).
                let tiles = std::mem::take(&mut b.tiles);
                b.cards.retain(|c| nodus_board::cards::on_board(c, &tiles));
                b.tiles = tiles;
                b
            });
            if first && let Some(board) = &self.board {
                self.viewport = viewport::initial(board.viewport);
            }
            // ASK-064: an answer bubble's session left off the board goes.
            if first {
                self.archive_left_answers(cx);
            }
            self.rebuild(cx);
            self.settle_frames(cx);
            self.join_taken_over_runs(cx);
            self.keep_tiles_ticking(cx);
            if let Some((id, asked)) = self.show_when_there.take()
                && asked.elapsed() < Duration::from_secs(10)
            {
                self.show_node(&id, cx);
            }
        }
        let (in_modal, focused) = in_modal;
        if in_modal != self.last_in_modal {
            let before = std::mem::replace(&mut self.last_in_modal, in_modal);
            let mut closed: Vec<String> = before
                .into_iter()
                .filter(|id| !self.last_in_modal.contains(id))
                .collect();
            // SPLIT-022: the board pans to the card the keyboard was in, so to it last.
            closed.sort_by_key(|id| self.last_focused.as_ref() == Some(id));
            for id in closed {
                if crate::terminal::panes::pane_doc(&id).is_some() {
                    self.open_after_pane(&id, cx);
                } else {
                    self.expand_after_modal(&id, cx);
                }
            }
            // DOC-035: a doc in a pane is drawn compact on the board.
            self.rebuild(cx);
        }
        self.last_focused = focused;
        cx.notify();
    }

    /// The stack's results (BOARD-068): every archived card in pile order,
    /// or the fuzzy matches of the query, best first, the weak ones dropped.
    pub(crate) fn archived_sorted(&self) -> Vec<usize> {
        let Some(board) = &self.board else { return Vec::new() };
        let mut archived: Vec<usize> = (0..board.cards.len())
            .filter(|&i| board.cards[i].node.archived)
            .collect();
        archived.sort_by(|&a, &b| {
            stack_rank(&board.cards[b])
                .partial_cmp(&stack_rank(&board.cards[a]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        archived
    }

    /// BOARD-067: open only with something archived.
    pub fn stack_open(&self) -> bool {
        self.stack_open_flag && !self.archived_sorted().is_empty()
    }

    pub(crate) fn stack_results(&self) -> Vec<(String, Option<Vec<usize>>)> {
        if !self.stack_open() {
            return Vec::new();
        }
        let Some(board) = &self.board else { return Vec::new() };
        let sorted = self.archived_sorted();
        let q = nodus_domain::js::trim(&self.stack_query);
        if q.is_empty() {
            return sorted
                .into_iter()
                .map(|i| (board.cards[i].node.session_id.clone(), None))
                .collect();
        }
        let mut hits: Vec<(usize, usize, super::fuzzy::FuzzyMatch)> = sorted
            .iter()
            .enumerate()
            .filter_map(|(rank, &i)| fuzzy_match(q, &card_title(&board.cards[i])).map(|m| (i, rank, m)))
            .collect();
        hits.sort_by(|a, b| {
            b.2.score
                .partial_cmp(&a.2.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        let floor = hits.first().map_or(0.0, |h| h.2.score * 0.5);
        hits.into_iter()
            .filter(|h| h.2.score >= floor)
            .map(|(i, _, m)| (board.cards[i].node.session_id.clone(), Some(m.indices)))
            .collect()
    }

    /// The stack as laid out now.
    pub(crate) fn stack_view(&self) -> StackView {
        let Some(board) = &self.board else {
            return StackView::default();
        };
        let open = self.stack_open();
        let results = self.stack_results();
        let scroll_max = layout::stack_scroll_max(results.len());
        let pile = self
            .archived_sorted()
            .into_iter()
            .map(|i| board.cards[i].node.session_id.clone())
            .filter(|id| !results.iter().any(|(r, _)| r == id))
            .collect();
        StackView {
            zone: stack_zone(board.archive, open.then_some(results.len())),
            pile,
            open,
            raised: open || self.stack_raised,
            // BOARD-078: the scroll as far as these results go.
            scroll: self.stack_scroll.min(scroll_max),
            scrollable: scroll_max > 0.0,
            results,
        }
    }

    /// The archive as drawn, and the dock: it and the pad (BOARD-069).
    pub(crate) fn zone(&self) -> Rect {
        self.stack_view().zone
    }

    pub(crate) fn dock(&self) -> Rect {
        let Some(board) = &self.board else {
            return Rect::default();
        };
        layout::bounds_of(&[self.zone(), layout::note_pad_rect(board.archive)])
    }

    /// `buildNodes` again from the snapshot, keeping local state; schedules
    /// the next rebuild while cards fly (BOARD-024).
    pub(crate) fn rebuild(&mut self, cx: &mut Context<'_, Self>) {
        let Some(board) = self.board.clone() else {
            self.nodes.clear();
            self.edges.clear();
            self.moments.reset();
            return;
        };
        // TICKET-066: chips whose tickets landed give them their places, and
        // each rail makes room for the rest.
        let on_board = |id: &str| board.tickets.iter().any(|t| t.id == id);
        let rail_here = |id: &str| board.rails.iter().any(|r| r.id == id);
        self.rails.settle_chips(&on_board, &rail_here);
        let extras: HashMap<String, nodus_board::rails::stations::Extras> = board
            .rails
            .iter()
            .map(|r| (r.id.clone(), self.rail_extras(&board, r)))
            .collect();
        let stack = self.stack_view();
        let now = self.now();
        let prev = std::mem::take(&mut self.nodes);
        self.nodes = scene::build_nodes(BuildInput {
            board: &board,
            prev: &prev,
            busy: &self.busy,
            archive_busy: self.archive_busy,
            held: &self.held,
            stack: &stack,
            flights: &mut self.flights,
            now,
            draft_id: &self.draft_id,
            in_window: &self.last_in_modal,
            with_claude: &self.last_with_claude,
            drafting: &self.last_drafting,
            extras: &extras,
        });
        for node in &mut self.nodes {
            if self.raised.contains(&node.id) {
                node.z = 1400;
            }
        }
        self.edges = edges::edges(&board);
        // Spec 15: what's new, and how runs went, since the last rebuild.
        let still = crate::parity::frozen(cx) || cx.reduce_motion();
        let now_ms = crate::parity::now_ms(cx);
        let nodes = &self.nodes;
        let rect_of = |id: &str| nodes.iter().find(|n| n.id == id).map(FlowNode::rect);
        self.moments.observe(&board, Instant::now(), now_ms, still, &rect_of);
        // RAIL-110: tickets that left a rail along an arrow ride it.
        let is_rail = |id: Option<&str>| id.is_some_and(|id| board.rails.iter().any(|r| r.id == id));
        let lengths: HashMap<String, f64> = board
            .links
            .iter()
            .filter(|l| is_rail(l.from.node.as_deref()) && is_rail(l.to.node.as_deref()))
            .filter_map(|l| {
                let line = self.link_line(l)?;
                let len: f64 = line.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum();
                Some((l.id.clone(), len))
            })
            .collect();
        self.moments
            .observe_transits(&board, Instant::now(), still, &|id| lengths.get(id).copied());
        // RAIL-207: tickets moving between stations, into beads and onto
        // rails, and status bars changing.
        let tickets = nodus_board::rails::order::Tickets::new(&board.tickets);
        let spots: HashMap<String, super::moments::RailSpots> = board
            .rails
            .iter()
            .filter_map(|rail| {
                let w = self.node(&rail.id)?.size.w;
                let laid = nodus_board::rails::stations::layout_with(
                    &nodus_domain::BoardRail { w, ..rail.clone() },
                    &tickets,
                    extras.get(&rail.id).copied().unwrap_or_default(),
                );
                Some((rail.id.clone(), super::moments::RailSpots::of(&laid, rail, &tickets)))
            })
            .collect();
        self.moments.observe_rails(spots, Instant::now(), still);
        // RAIL-206: old rails narrower than their stations widen to fit.
        self.fit_rails(&board, cx);
        self.sync_selection(cx);
        self.flight_timer = scene::next_landing(&self.flights).map(|until| {
            let wait = (until - now).max(0.0) + 20.0;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(wait as u64)).await;
                let _ = this.update(cx, |c, cx| {
                    c.rebuild(cx);
                    cx.notify();
                });
            })
        });
        cx.notify();
    }

    /// The store's selection = the selected session cards (store sync).
    pub(crate) fn sync_selection(&mut self, cx: &mut Context<'_, Self>) {
        let ids: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.is_card() && n.selected)
            .map(|n| n.id.clone())
            .collect();
        let state = self.state.clone();
        if state.read(cx).selection != ids {
            cx.defer(move |cx| state.update(cx, |s, cx| s.set_selection(ids, cx)));
        }
    }

    /// CHAT-028: only this node selected, panned into view. SCHED-048: one
    /// that isn't on the board yet (a new automation's tile, on its way from
    /// the core) is shown when it comes, within a few seconds.
    pub(crate) fn show_node(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some((position, size)) = self.node(id).map(|n| (n.position, n.size)) else {
            self.show_when_there = Some((id.to_owned(), Instant::now()));
            return;
        };
        self.show_when_there = None;
        for node in &mut self.nodes {
            node.selected = node.id == id;
        }
        self.ensure_visible(position, size, cx);
        cx.notify();
    }

    pub(crate) fn node(&self, id: &str) -> Option<&FlowNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub(crate) fn node_mut(&mut self, id: &str) -> Option<&mut FlowNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// Something is being dragged, a marquee drawn, the board panned,
    /// something resized, or the ring is up: not a press that may still
    /// be a click (ASK-020).
    pub(crate) fn gesture_under_way(&self) -> bool {
        !matches!(
            self.gesture,
            Gesture::Idle | Gesture::Press { .. } | Gesture::PanePress { .. } | Gesture::TicketPress { .. }
        )
    }

    pub(crate) fn selected_ids(&self, kind: fn(&NodeKind) -> bool) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|n| n.selected && kind(&n.kind))
            .map(|n| n.id.clone())
            .collect()
    }

    pub(crate) fn selected_cards(&self) -> Vec<String> {
        self.selected_ids(|k| matches!(k, NodeKind::Card { .. }))
    }

    pub(crate) fn selected_notes(&self) -> Vec<String> {
        self.selected_ids(|k| matches!(k, NodeKind::Note { index: Some(_) }))
    }

    pub(crate) fn selected_views(&self) -> Vec<String> {
        self.selected_ids(|k| matches!(k, NodeKind::View { .. }))
    }

    // ---- viewport -----------------------------------------------------------

    /// The canvas's size in pixels.
    pub(crate) fn canvas_size(&self) -> (f64, f64) {
        (
            f64::from(f32::from(self.bounds.size.width)),
            f64::from(f32::from(self.bounds.size.height)),
        )
    }

    /// A window point in canvas pixels.
    pub(crate) fn local(&self, p: GPoint<Pixels>) -> (f64, f64) {
        (
            f64::from(f32::from(p.x - self.bounds.origin.x)),
            f64::from(f32::from(p.y - self.bounds.origin.y)),
        )
    }

    /// A point on the board, in the window: `to_flow`'s other way.
    pub(crate) fn to_window(&self, p: Point) -> GPoint<Pixels> {
        let (x, y) = viewport::to_screen(self.viewport, p.x, p.y);
        gpui::point(
            self.bounds.origin.x + gpui::px(x as f32),
            self.bounds.origin.y + gpui::px(y as f32),
        )
    }

    /// `screenToFlowPosition`.
    /// A node's box in the window as it's placed now (the test driver's
    /// `node`): x, y, w, h in points, and its z as drawn.
    pub fn node_on_screen(&self, id: &str) -> Option<(f64, f64, f64, f64, i32)> {
        let n = self.node(id)?;
        let (x, y) = viewport::to_screen(self.viewport, n.position.x, n.position.y);
        let (ox, oy) = (
            f64::from(f32::from(self.bounds.origin.x)),
            f64::from(f32::from(self.bounds.origin.y)),
        );
        let zoom = self.viewport.zoom;
        Some((ox + x, oy + y, n.size.w * zoom, n.size.h * zoom, n.z_drawn()))
    }

    pub(crate) fn to_flow(&self, p: GPoint<Pixels>) -> Point {
        let (x, y) = self.local(p);
        let (fx, fy) = viewport::to_flow(self.viewport, x, y);
        Point { x: fx, y: fy }
    }

    /// Sets the viewport at once; a move starts and ends (`onMoveStart`,
    /// `onMoveEnd` after `end_delay`).
    pub(crate) fn set_viewport(&mut self, vp: Viewport, end_delay: Option<u64>, cx: &mut Context<'_, Self>) {
        self.stop_following(cx);
        self.anim = None;
        self.zooming |= vp.zoom != self.viewport.zoom;
        self.viewport = vp;
        self.move_started(cx);
        if let Some(delay) = end_delay {
            self.move_ends_in(delay, cx);
        }
        cx.notify();
    }

    /// Animates the viewport to `to` over `duration_ms`, as d3-zoom's
    /// transition does; 0 is instant.
    pub(crate) fn fly_to(&mut self, to: Viewport, duration_ms: f64, cx: &mut Context<'_, Self>) {
        self.stop_following(cx);
        if duration_ms <= 0.0 || !duration_ms.is_finite() {
            self.set_viewport(to, Some(0), cx);
            return;
        }
        let (w, h) = self.canvas_size();
        self.anim = Some(ViewportAnim {
            flight: VpFlight::new(self.viewport, to, w, h),
            start: Instant::now(),
            duration: crate::theme::motion::duration(cx, Duration::from_millis(duration_ms as u64)),
        });
        self.move_started(cx);
        cx.notify();
    }

    /// Advances an animated move; called every frame while one runs.
    pub(crate) fn step_animation(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some(anim) = &self.anim else { return false };
        let t = anim.start.elapsed().as_secs_f64() / anim.duration.as_secs_f64().max(1e-9);
        let vp = anim.flight.at(t);
        self.zooming |= vp.zoom != self.viewport.zoom;
        self.viewport = vp;
        if t >= 1.0 {
            self.anim = None;
            self.move_ends_in(0, cx);
            return false;
        }
        true
    }

    /// `onMoveStart`: closes the context menu.
    pub(crate) fn move_started(&mut self, cx: &mut Context<'_, Self>) {
        if !self.moving {
            self.moving = true;
            self.close_menu(cx);
        }
        self.move_end = None;
    }

    /// `onMoveEnd` after `delay` ms: the viewport is saved 400ms after the
    /// last one (BOARD-…, persistence).
    pub(crate) fn move_ends_in(&mut self, delay: u64, cx: &mut Context<'_, Self>) {
        self.move_end = Some(cx.spawn(async move |this, cx| {
            if delay > 0 {
                cx.background_executor().timer(Duration::from_millis(delay)).await;
            }
            let _ = this.update(cx, |c, cx| {
                c.moving = false;
                // Drawn again, even after a pan with no zoom: views' pages
                // let the pointer through to the board while it moves, and
                // only take it back in the next frame. The text is drawn
                // crisp again at the zoom it stopped at.
                c.zooming = false;
                cx.notify();
                c.schedule_viewport_save(cx);
            });
        }));
    }

    fn schedule_viewport_save(&mut self, cx: &mut Context<'_, Self>) {
        let vp = self.viewport;
        let project_id = self.project_id.clone();
        let nodus = self.state.read(cx).nodus.clone();
        let rt = crate::board::core_rt(cx);
        self.save_timer = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SAVE_VIEWPORT_MS))
                .await;
            crate::board::on_core(&rt, {
                let (nodus, project_id, vp) = (nodus.clone(), project_id.clone(), vp);
                async move { nodus.board().save_viewport(&project_id, vp).await }
            })
            .await;
        }));
    }

    /// `zoomIn` / `zoomOut` / `zoomTo` about the canvas centre.
    pub fn zoom_by(&mut self, factor: f64, duration_ms: f64, cx: &mut Context<'_, Self>) {
        let (w, h) = self.canvas_size();
        let to = viewport::zoom_about(self.viewport, self.target_zoom() * factor, w / 2.0, h / 2.0);
        self.fly_to(to, duration_ms, cx);
    }

    pub fn zoom_to(&mut self, zoom: f64, duration_ms: f64, cx: &mut Context<'_, Self>) {
        let (w, h) = self.canvas_size();
        let to = viewport::zoom_about(self.viewport, zoom, w / 2.0, h / 2.0);
        self.fly_to(to, duration_ms, cx);
    }

    fn target_zoom(&self) -> f64 {
        self.viewport.zoom
    }

    /// `fitView` over these nodes (or all drawn ones), as React Flow does.
    pub(crate) fn fit_nodes(
        &mut self,
        ids: Option<&[String]>,
        padding: f64,
        max_zoom: f64,
        duration_ms: f64,
        cx: &mut Context<'_, Self>,
    ) {
        let rects: Vec<Rect> = self
            .nodes
            .iter()
            .filter(|n| !n.hidden && ids.is_none_or(|ids| ids.contains(&n.id)))
            .map(FlowNode::rect)
            .collect();
        if rects.is_empty() {
            return;
        }
        self.fit_bounds(layout::bounds_of(&rects), padding, max_zoom, duration_ms, cx);
    }

    pub(crate) fn fit_bounds(
        &mut self,
        bounds: Rect,
        padding: f64,
        max_zoom: f64,
        duration_ms: f64,
        cx: &mut Context<'_, Self>,
    ) {
        let (w, h) = self.canvas_size();
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let to = viewport::for_bounds(bounds, w, h, viewport::MIN_ZOOM, max_zoom, padding);
        self.fly_to(to, duration_ms, cx);
    }

    /// `fitActive` (BOARD-032): the active cards, free notes, views, docs,
    /// loose tickets and the sections holding cards; or with none, the
    /// archive and room right of it.
    pub fn fit_active(&mut self, duration_ms: f64, cx: &mut Context<'_, Self>) {
        let Some(board) = &self.board else { return };
        // The phone's board fits to the same (27 MOB-201).
        let ids = viewport::fit_ids(board);
        if !ids.is_empty() {
            self.fit_nodes(
                Some(&ids),
                viewport::FIT_PADDING,
                viewport::FIT_MAX_ZOOM,
                duration_ms,
                cx,
            );
            return;
        }
        let a = self.dock();
        let bounds = Rect {
            x: a.x,
            y: a.y,
            w: a.w + HOME_FREE_SPACE,
            h: a.h.min(HOME_ARCHIVE_ROWS_H),
        };
        // In the room above the prompt bar, so the pad's foot isn't left
        // under the bar.
        let (w, h) = self.canvas_size();
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let room = (h - HOME_BAR_BAND).max(h / 2.0);
        let to = viewport::for_bounds(bounds, w, room, viewport::MIN_ZOOM, viewport::MAX_ZOOM, 0.06);
        self.fly_to(to, duration_ms, cx);
    }

    /// `ensureVisible` (BOARD-034): pans (zoom kept) so a rect at `p` of
    /// `size` is on screen, centred; a side longer than the view lines up
    /// 24px from its start.
    pub fn ensure_visible(&mut self, p: Point, size: Size, cx: &mut Context<'_, Self>) {
        let (w, h) = self.canvas_size();
        if w <= 0.0 {
            return;
        }
        let Viewport { x, y, zoom } = self.viewport;
        let view = Rect {
            x: -x / zoom,
            y: -y / zoom,
            w: w / zoom,
            h: h / zoom,
        };
        let inside =
            p.x >= view.x && p.y >= view.y && p.x + size.w <= view.x + view.w && p.y + size.h <= view.y + view.h;
        if inside {
            return;
        }
        let margin = 24.0 / zoom;
        let mid = |start: f64, len: f64, view_len: f64| {
            if len <= view_len {
                start + len / 2.0
            } else {
                start + view_len / 2.0 - margin
            }
        };
        let to = viewport::centred_on(mid(p.x, size.w, view.w), mid(p.y, size.h, view.h), zoom, w, h);
        self.fly_to(to, 320.0, cx);
    }

    /// `viewportCentre` (BOARD-035).
    pub fn viewport_centre(&self, size: Size) -> Point {
        let (w, h) = self.canvas_size();
        if w <= 0.0 {
            return Point { x: 0.0, y: 0.0 };
        }
        let Viewport { x, y, zoom } = self.viewport;
        Point {
            x: (w / 2.0 - x) / zoom - size.w / 2.0,
            y: (h / 2.0 - y) / zoom - size.h / 2.0,
        }
    }

    /// `onInit`: a board with no saved viewport fits its active cards, at once.
    pub(crate) fn init_viewport(&mut self, cx: &mut Context<'_, Self>) {
        if self.initialized || self.bounds.size.width <= gpui::px(0.) || self.board.is_none() {
            return;
        }
        self.initialized = true;
        if self.board.as_ref().is_some_and(|b| b.viewport.is_none()) {
            // React Flow's fitView is instant here and doesn't count as a move.
            self.fit_active(0.0, cx);
        }
    }

    /// The minimap's flow units per pixel (`viewScale`).
    pub(crate) fn minimap_view_scale(&self) -> f64 {
        let (w, h) = self.canvas_size();
        let vp = self.viewport;
        let view = Rect {
            x: -vp.x / vp.zoom,
            y: -vp.y / vp.zoom,
            w: w / vp.zoom,
            h: h / vp.zoom,
        };
        let mut rects: Vec<Rect> = self.nodes.iter().filter(|n| !n.hidden).map(FlowNode::rect).collect();
        rects.push(view);
        let b = layout::bounds_of(&rects);
        (b.w / 176.0).max(b.h / 118.0)
    }

    /// A press in the minimap starts a pan (`XYMinimap`, pannable).
    pub(crate) fn minimap_press(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        self.gesture = Gesture::MinimapPan { last: at };
        self.move_started(cx);
    }

    /// Dragging in the minimap moves the view, relative, never jumping.
    pub(crate) fn minimap_drag(&mut self, last: GPoint<Pixels>, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        let dx = f64::from(f32::from(at.x - last.x));
        let dy = f64::from(f32::from(at.y - last.y));
        let zoom = self.viewport.zoom;
        let scale = self.minimap_view_scale() * zoom.max(zoom.ln());
        self.viewport.x -= dx * scale;
        self.viewport.y -= dy * scale;
        cx.notify();
    }

    /// The wheel over the minimap zooms about the canvas centre.
    pub(crate) fn minimap_wheel(&mut self, e: &gpui::ScrollEvent, cx: &mut Context<'_, Self>) {
        let dy = match e.delta {
            gpui::ScrollDelta::Pixels(d) => -f64::from(f32::from(d.y)),
            gpui::ScrollDelta::Lines(l) => -f64::from(l.y) * 40.0,
        };
        let mac = crate::platform::Platform::CURRENT.is_mac();
        let exp = viewport::wheel_zoom_exponent(dy, 0, e.modifiers.control && mac);
        let (w, h) = self.canvas_size();
        let vp = viewport::zoom_about(self.viewport, self.viewport.zoom * 2f64.powf(exp), w / 2.0, h / 2.0);
        self.set_viewport(vp, Some(150), cx);
    }

    // ---- toasts, confirms, menus --------------------------------------------

    /// BOARD-139: one at a time; each clears itself after 4200ms unless
    /// replaced.
    pub fn show_toast(&mut self, message: String, cx: &mut Context<'_, Self>) {
        self.show_toast_as(message, None, TOAST_MS, cx);
    }

    /// ASK-087: an ask's pill, `message` then ` · ` and `hint`, in the
    /// toast's place, for [`PILL_MS`] or until anything else goes into the
    /// board's history.
    pub(crate) fn show_pill(&mut self, message: String, hint: String, cx: &mut Context<'_, Self>) {
        let at = self.history.version();
        self.show_toast_as(message, Some((hint, at)), PILL_MS, cx);
    }

    fn show_toast_as(&mut self, message: String, pill: Option<(String, u64)>, ms: u64, cx: &mut Context<'_, Self>) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        self.toast = Some(Toast { message, seq, pill });
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(ms)).await;
            let _ = this.update(cx, |c, cx| {
                if c.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    c.toast = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// BOARD-140: asks, and answers through the receiver (true = confirmed).
    pub fn confirm(
        &mut self,
        title: String,
        message: String,
        confirm_label: &str,
        danger: bool,
        cx: &mut Context<'_, Self>,
    ) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        self.confirm_serial += 1;
        self.confirm = Some(Confirm {
            title,
            message,
            confirm_label: confirm_label.to_owned(),
            danger,
            serial: self.confirm_serial,
            reply: Some(tx),
        });
        cx.notify();
        rx
    }

    /// Answers the open confirm.
    pub fn resolve_confirm(&mut self, ok: bool, cx: &mut Context<'_, Self>) {
        if let Some(mut confirm) = self.confirm.take()
            && let Some(reply) = confirm.reply.take()
        {
            let _ = reply.send(ok);
        }
        cx.notify();
    }

    /// Opens a context menu at a window point, replacing any open one (BOARD-172).
    pub(crate) fn open_menu(&mut self, at: GPoint<Pixels>, items: Vec<MenuItem>, cx: &mut Context<'_, Self>) {
        self.menus.update(cx, |m, cx| m.open(Menu::at(at, items), cx));
    }

    pub(crate) fn close_menu(&mut self, cx: &mut Context<'_, Self>) {
        let menus = self.menus.clone();
        if menus.read(cx).is_open() {
            cx.defer(move |cx| {
                let windows = cx.windows();
                if let Some(window) = windows.first() {
                    let _ = window.update(cx, |_, window, cx| menus.update(cx, |m, cx| m.close(window, cx)));
                }
            });
        }
    }

    /// BOARD-142: an overlay that blocks board shortcuts and menu commands:
    /// a context menu, the confirm, the merge dialog, the New view dialog or
    /// search (the actions rail's dialogs and menu join with spec 05's UI).
    pub fn overlay_open(&self, cx: &App) -> bool {
        self.menus.read(cx).is_open()
            || self.confirm.is_some()
            || self.merge.is_some()
            || self.view_dialog.is_some()
            || self.goal_dialog.is_some()
            || self.doc_dialog.is_some()
            || self.coordinator_dialog
            || self.consultant_dialog
            || self.consultant_review.is_some()
            || self.rails.dialog_open()
            || self.search_open
            // ACT-053: the actions rail's dialog, menu or delete confirmation.
            || crate::actions::overlay_open(cx)
            // SRV-028: a read-only board takes no shortcut or menu command.
            || self.read_only()
    }

    // ---- the archive stack ----------------------------------------------------

    /// BOARD-071.
    pub fn open_stack(&mut self, cx: &mut Context<'_, Self>) {
        self.stack_dismissed = false;
        self.set_stack_open(true, cx);
    }

    /// BOARD-071.
    pub fn close_stack(&mut self, cx: &mut Context<'_, Self>) {
        self.stack_query.clear();
        self.stack_scroll = 0.0;
        self.stack_dismissed = true;
        self.set_stack_open(false, cx);
    }

    /// BOARD-070: raised while open and 700ms after.
    fn set_stack_open(&mut self, open: bool, cx: &mut Context<'_, Self>) {
        let was = self.stack_open();
        self.stack_open_flag = open;
        let now_open = self.stack_open();
        if now_open {
            self.stack_raised = true;
            self.raise_timer = None;
        } else if was {
            self.raise_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(scene::FLIGHT_MS as u64))
                    .await;
                let _ = this.update(cx, |c, cx| {
                    c.stack_raised = false;
                    c.rebuild(cx);
                });
            }));
        }
        self.rebuild(cx);
    }

    /// BOARD-072.
    pub fn set_stack_query(&mut self, query: String, cx: &mut Context<'_, Self>) {
        let open = !nodus_domain::js::trim(&query).is_empty();
        self.stack_query = query;
        self.stack_scroll = 0.0;
        if open {
            self.set_stack_open(true, cx);
        } else {
            self.rebuild(cx);
        }
    }

    /// BOARD-073: the first result's transcript.
    pub fn submit_stack(&mut self, cx: &mut Context<'_, Self>) {
        if let Some((id, _)) = self.stack_results().into_iter().next() {
            self.state.update(cx, |s, cx| s.open_preview(&id, cx));
        }
    }

    /// The archive context for its node (BOARD-079).
    pub(crate) fn archive_stack(&self) -> ArchiveStack {
        let results = self.stack_results().len();
        let scroll_max = layout::stack_scroll_max(results);
        ArchiveStack {
            open: self.stack_open(),
            hover: self.stack_hover && !self.stack_dismissed,
            query: self.stack_query.clone().into(),
            result_count: results,
            scroll: self.stack_scroll.min(scroll_max) as f32,
            scroll_max: scroll_max as f32,
        }
    }

    /// What the board tells its nodes this frame.
    pub(crate) fn board_cx(&self, cx: &Context<'_, Self>) -> BoardCx {
        let stack = self.archive_stack();
        BoardCx {
            project_id: self.project_id.clone().into(),
            zoom: self.viewport.zoom as f32,
            renaming: self.renaming.clone().map(Into::into),
            archive_hot: self.archive_hot,
            section_hot: self.hot_section.clone().map(Into::into),
            naming: Rc::new(self.naming.clone()),
            // BOARD-075.
            stack_lift: !stack.open && (stack.hover || self.archive_hot),
            flash: self.flash.clone().map(|(id, at)| (id.into(), at)),
            stack,
            moving_archive: self.moving_archive,
            moving_section: self.moving_section,
            scrolling_stack: self.stack_scrolling,
            ink_tool: self.overlays.ink.tool != super::overlays::ink::InkTool::Select,
            actions: BoardActions {
                canvas: cx.entity().downgrade(),
                title_pressed: self.title_pressed.clone(),
                chat_pressed: self.chat_pressed.clone(),
            },
            pointer: BoardPointer {
                dragging: matches!(self.gesture, Gesture::Drag(_)) || self.section_drag.is_some(),
                marquee: self.marquee_rect(),
                selection_rect: self.selection_rect,
                moving: self.moving
                    || self.anim.is_some()
                    || matches!(self.gesture, Gesture::Pan { .. } | Gesture::MinimapPan { .. }),
            },
        }
    }

    // ---- what nodes ask for (nodes.rs) ------------------------------------------

    /// BOARD-148. BOARD-192: what's written in a thing, from opening it
    /// to leaving it, is one step ⌘Z takes back.
    pub fn set_renaming(&mut self, id: Option<String>, cx: &mut Context<'_, Self>) {
        if self.renaming != id {
            self.history.seal();
        }
        self.renaming = id;
        cx.notify();
    }

    /// BOARD-149. Renames are steps ⌘Z takes back (BOARD-191).
    pub fn rename_card(&mut self, session_id: &str, title: &str, cx: &mut Context<'_, Self>) {
        let patch = NodePatch {
            session_id: session_id.to_owned(),
            title: Some(title.to_owned()),
            ..NodePatch::default()
        };
        self.recorded(cx, |c, cx| c.patch_cards(vec![patch], cx));
    }

    pub fn rename_section(&mut self, section_id: &str, name: &str, cx: &mut Context<'_, Self>) {
        let Some(section) = self
            .board
            .as_ref()
            .and_then(|b| b.sections.iter().find(|s| s.id == section_id).cloned())
        else {
            return;
        };
        let name = name.to_owned();
        self.recorded_as(section_id, cx, |c, cx| {
            c.state.update(cx, |s, cx| {
                s.save_section(nodus_domain::BoardSection { name, ..section }, cx);
            });
        });
    }

    pub fn rename_view(&mut self, view_id: &str, title: &str, cx: &mut Context<'_, Self>) {
        let patch = ViewPatch {
            id: view_id.to_owned(),
            x: None,
            y: None,
            w: None,
            h: None,
            title: Some(title.to_owned()),
            starts_sessions: None,
        };
        self.recorded(cx, |c, cx| c.patch_view(patch, cx));
    }

    pub fn patch_cards(&mut self, patches: Vec<NodePatch>, cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| s.patch_cards(patches, cx));
    }

    pub fn save_note(&mut self, note: BoardNote, cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| s.save_note(note, cx));
    }

    pub fn remove_notes(&mut self, ids: Vec<String>, cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| s.remove_notes(ids, cx));
    }

    pub fn patch_view(&mut self, patch: ViewPatch, cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| s.patch_view(patch, cx));
    }

    /// A click inside a node that its contents took (a view's tools and
    /// buttons): React Flow's `handleNodeClick` still selected the node, or
    /// with a multi-select key toggled it.
    pub fn click_select(&mut self, id: &str, multi: bool, cx: &mut Context<'_, Self>) {
        self.selection_rect = false;
        let Some(selected) = self.node(id).filter(|n| n.selectable).map(|n| n.selected) else {
            return;
        };
        if !selected {
            for n in &mut self.nodes {
                if n.id == id {
                    n.selected = true;
                } else if !multi {
                    n.selected = false;
                }
            }
        } else if multi && let Some(n) = self.node_mut(id) {
            n.selected = false;
        }
        self.sync_selection(cx);
        cx.notify();
    }

    /// A node's live box while it's resized.
    pub fn hold_rect(&mut self, id: String, rect: Option<Rect>, cx: &mut Context<'_, Self>) {
        match rect {
            Some(rect) => {
                if !self.held.contains_key(&id)
                    && let Some(was) = self.node(&id).map(FlowNode::rect)
                {
                    self.resize_from.insert(id.clone(), was);
                }
                self.held.insert(id, rect);
            }
            None => {
                self.held.remove(&id);
                self.resize_from.remove(&id);
            }
        }
        self.rebuild(cx);
    }

    /// z 1400 while a card's agent fan is out.
    pub fn raise(&mut self, id: String, raised: bool, cx: &mut Context<'_, Self>) {
        if raised {
            self.raised.insert(id);
        } else {
            self.raised.remove(&id);
        }
        self.rebuild(cx);
    }
}

/// A new canvas for a project's board.
pub fn new_canvas(
    state: Entity<AppState>,
    menus: Entity<MenuLayer>,
    project_id: String,
    cx: &mut App,
) -> Entity<BoardCanvas> {
    cx.new(|cx| BoardCanvas::new(state, menus, project_id, cx))
}
