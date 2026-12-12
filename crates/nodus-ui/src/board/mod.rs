//! The board (`views/BoardView.tsx`, spec 09): one project's infinite,
//! pannable, zoomable canvas of session cards, sections, notes, views and the
//! archive, and everything the board does with them.
//!
//! - [`canvas`]: the canvas itself (`BoardCanvas`).
//! - [`nodes`]: the plug-in interface node contents are drawn through
//!   (cards, notes, the archive and the pad from `board/cards/`, views).
//! - [`units`]: flow units on screen ([`units::fu`], [`units::Zoomed`]).
//! - [`layout`]: where things go (ports of `layout.ts`, `sections.ts`,
//!   `notes.ts`).

mod answer;
mod ask_change;
pub mod bar;
pub mod canvas;
pub mod cards;
mod clipboard;
mod commands;
pub(crate) mod consultant_dialog;
pub(crate) mod consultant_review;
mod consultants;
mod coordinator;
pub(crate) mod coordinator_dialog;
pub(crate) mod doc_dialog;
pub(crate) mod docs;
pub mod edges;
mod frames;
pub mod fuzzy;
pub(crate) mod goal_dialog;
mod goals;
mod history;
mod hud;
mod images;
mod input;
pub mod layout;
mod menus;
pub(crate) mod moments;
mod naming;
pub mod node_view;
pub mod nodes;
pub mod overlays;
mod pen;
pub mod presence;
mod rail_checks;
pub(crate) mod rail_dialogs;
mod rail_grow;
mod rail_lane;
mod rail_links;
mod rail_sentence;
pub(crate) mod rails;
mod render;
pub mod scene;
mod section;
pub(crate) mod shapes;
mod store;
pub(crate) mod ticket_drag;
pub(crate) mod tiles;
pub mod units;
pub mod viewport;

// The minimap's height, which the note about counting sits above (29 USAGE-190).
pub(crate) use hud::MINIMAP_H;

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Entity, IntoElement, ParentElement, Styled, Transformation, Window,
    div, percentage,
};
use nodus_domain::SessionKind;

use crate::components::context_menu::{MenuItem, MenuLayer, Tile};
use crate::components::icon::{Icon, icon};
use crate::components::split_button::SplitButton;
use crate::platform::keys;
use crate::theme;
use crate::usage::Via;

/// The tokio runtime the core runs on: core commands that spawn processes
/// or talk to the session host must run there, not on GPUI's executor.
#[derive(Clone)]
pub struct CoreRuntime(pub tokio::runtime::Handle);

impl gpui::Global for CoreRuntime {}

/// The core's runtime, once the app has set it.
pub(crate) fn core_rt(cx: &App) -> Option<tokio::runtime::Handle> {
    cx.try_global::<CoreRuntime>().map(|r| r.0.clone())
}

/// Runs a core command on the core's runtime and waits for it from the UI.
/// Never finishes when the runtime has gone (the app is quitting).
pub(crate) async fn on_core<T: Send + 'static>(
    rt: &Option<tokio::runtime::Handle>,
    fut: impl Future<Output = T> + Send + 'static,
) -> T {
    match rt {
        Some(handle) => match handle.spawn(fut).await {
            Ok(value) => value,
            Err(_) => std::future::pending().await,
        },
        None => fut.await,
    }
}

/// Sets the board up once at start-up: installs the node renderers.
pub fn init(cx: &mut App) {
    // board/cards/ installs its renderers here: `cards::install(cx)`.
    cards::install(cx);
    // Views draw their own nodes, whichever renderers are installed (spec 04).
    crate::views::install(cx);
    if cx.try_global::<nodes::Renderers>().is_none() {
        nodes::install(nodes::Placeholders, cx);
    }
}

/// BOARD-001: the surface shown until the board is in, with a spinner while
/// it loads (`Loader2`, 20px, a turn every 0.9s).
pub fn loading(spinning: bool, cx: &App) -> AnyElement {
    let t = theme::tokens(cx);
    let frozen = crate::parity::frozen(cx);
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(t.bg_canvas)
        .children(spinning.then(|| {
            let spinner = icon(Icon::Loader2, 20., 2., t.text_tertiary);
            if frozen {
                spinner.into_any_element()
            } else {
                spinner
                    .with_animation(
                        "board-spin",
                        Animation::new(Duration::from_millis(900)).repeat(),
                        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
                    )
                    .into_any_element()
            }
        }))
        .into_any_element()
}

/// BOARD-147: the title bar's `New session` (spec 09 § Title-bar actions),
/// a split button whose chevron drops the rest as tiles in three groups:
/// a terminal and the coordinator (COORD-010); a doc (DOC-060), a rail
/// (RAIL-146) and a goal (GOAL-014); a view and an automation (SCHED-045).
/// Under them, Add from GitHub on a server's board (SRV-120).
pub fn new_button(
    board: &Entity<canvas::BoardCanvas>,
    menus: &Entity<MenuLayer>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let session = board.downgrade();
    let canvas = board.read(cx);
    let on_server = canvas.read_only() || canvas.on_server(cx);
    let rails = !canvas.rails_locked();
    // COORD-010: one coordinator a board; once it has one, this opens it.
    let coordinator = coordinator_tile(
        canvas.coordinator_id().is_some(),
        !canvas.coordinators_off,
        canvas.read_only(),
    );
    let mut items = Vec::new();
    for group in new_grid(on_server, rails, coordinator) {
        if !items.is_empty() {
            items.push(MenuItem::Separator);
        }
        items.push(MenuItem::Tiles(
            group.into_iter().map(|make| make.tile(board)).collect(),
        ));
    }
    items.extend(add_from_github(board, cx).into_iter().flatten());
    SplitButton {
        id: "new-session".into(),
        label: "New session".into(),
        icon: Some((Icon::Plus, 15., 2.2)),
        title: Some(format!("New session ({})", keys("⌘N")).into()),
        on_click: Rc::new(move |_, cx| {
            if let Some(b) = session.upgrade() {
                b.update(cx, |b, cx| b.create_session(None, SessionKind::Claude, Via::Button, cx));
            }
        }),
        items,
        menu_label: "More to add".into(),
    }
    .render(menus, window, cx)
}

/// What a tile of the New grid makes (BOARD-147).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Make {
    Terminal,
    /// The New coordinator dialog (COORD-010).
    Coordinator,
    /// The board's coordinator, once it has one (COORD-010).
    OpenCoordinator,
    /// The New consultant dialog (CONS-051).
    Consultant,
    /// The New doc dialog (DOC-060).
    Doc,
    Rail,
    Goal,
    View,
    Automation,
}

/// COORD-010, COORD-061, SRV-241: the coordinator's tile, while the board
/// `offers` coordinators (a local board, or a server's that says it has
/// them): `Open coordinator` once it has one, else `Coordinator…`, which a
/// read-only board has none of.
fn coordinator_tile(has_coordinator: bool, offers: bool, read_only: bool) -> Option<Make> {
    match (offers, has_coordinator) {
        (false, _) => None,
        (true, true) => Some(Make::OpenCoordinator),
        (true, false) => (!read_only).then_some(Make::Coordinator),
    }
}

/// BOARD-147: the New grid's groups, Sessions, Work and Watch, with the
/// `coordinator`'s tile. A server's or read-only board has no doc
/// (DOC-006) or consultant (CONS-017). A rail (RAIL-010) is there while
/// `rails`: on a board that can change, a local one or a server's that says
/// it has rails (RAIL-161).
fn new_grid(on_server: bool, rails: bool, coordinator: Option<Make>) -> [Vec<Make>; 3] {
    [
        [
            Some(Make::Terminal),
            coordinator,
            (!on_server).then_some(Make::Consultant),
        ]
        .into_iter()
        .flatten()
        .collect(),
        [
            (!on_server).then_some(Make::Doc),
            rails.then_some(Make::Rail),
            Some(Make::Goal),
        ]
        .into_iter()
        .flatten()
        .collect(),
        vec![Make::View, Make::Automation],
    ]
}

impl Make {
    fn tile(self, board: &Entity<canvas::BoardCanvas>) -> Tile {
        let (label, icon, line) = match self {
            Make::Terminal => ("Terminal", Icon::SquareTerminal, "A shell in the project folder"),
            Make::Coordinator => ("Coordinator…", Icon::Network, "Runs other sessions for you"),
            Make::OpenCoordinator => ("Open coordinator", Icon::Network, "Runs other sessions for you"),
            Make::Consultant => ("Consultant…", Icon::GraduationCap, "An expert sessions consult"),
            Make::Doc => ("Doc…", Icon::FileText, "An intent or a blank page"),
            Make::Rail => ("Rail", Icon::TrainTrack, "A work queue that runs tickets"),
            Make::Goal => ("Goal…", Icon::Target, "Works until a number is met"),
            Make::View => ("View…", Icon::LayoutDashboard, "A live dashboard Claude builds"),
            Make::Automation => ("Automation…", Icon::Clock, "Runs a prompt on a schedule"),
        };
        let board = board.downgrade();
        let tile = Tile::new(label, icon, line, move |_, cx| {
            if let Some(b) = board.upgrade() {
                b.update(cx, |b, cx| self.make(b, cx));
            }
        });
        match self {
            Make::Terminal => tile.hint(keys("⌘T")),
            _ => tile,
        }
    }

    fn make(self, b: &mut canvas::BoardCanvas, cx: &mut gpui::Context<'_, canvas::BoardCanvas>) {
        match self {
            Make::Terminal => b.create_session(None, SessionKind::Terminal, Via::Grid, cx),
            Make::Coordinator => b.open_coordinator_dialog(cx),
            Make::OpenCoordinator => b.show_coordinator(cx),
            Make::Consultant => b.open_consultant_dialog(cx),
            // DOC-062: the New doc dialog, its card to go mid-view.
            Make::Doc => b.open_doc_dialog(None, Via::Grid, cx),
            Make::Rail => b.new_rail(None, Via::Grid, cx),
            Make::Goal => b.open_goal_dialog(None, None, Via::Grid, cx),
            // BOARD-144: the New view dialog (spec 04), centred in view.
            Make::View => b.open_view_dialog(None, Via::Grid, cx),
            Make::Automation => b.new_automation(None, cx),
        }
    }
}

/// SRV-120: `Add from GitHub on <server>…` on a server's board, for more
/// projects from its server, while that's connected (UI-329).
fn add_from_github(board: &Entity<canvas::BoardCanvas>, cx: &App) -> Option<[MenuItem; 2]> {
    let canvas = board.read(cx);
    let state = canvas.state.clone();
    let s = state.read(cx);
    let project = s.projects.iter().find(|p| p.id == canvas.project_id)?;
    let item = crate::servers::add_from_github(&state, s.server_of(project)?)?;
    Some([MenuItem::Separator, item])
}

#[cfg(test)]
mod tests {
    use super::Make::*;
    use super::*;

    // BOARD-147, DOC-060, RAIL-010, RAIL-161, COORD-010, CONS-051
    #[test]
    fn the_new_grid_hides_what_a_server_board_cannot_make() {
        assert_eq!(
            new_grid(false, true, Some(Coordinator)),
            [
                vec![Terminal, Coordinator, Consultant],
                vec![Doc, Rail, Goal],
                vec![View, Automation]
            ]
        );
        assert_eq!(
            new_grid(false, true, Some(OpenCoordinator))[0],
            [Terminal, OpenCoordinator, Consultant]
        );
        // A server that says it has rails and coordinators.
        assert_eq!(
            new_grid(true, true, Some(Coordinator)),
            [vec![Terminal, Coordinator], vec![Rail, Goal], vec![View, Automation]]
        );
        // One from before, or a read-only board.
        assert_eq!(
            new_grid(true, false, None),
            [vec![Terminal], vec![Goal], vec![View, Automation]]
        );
    }

    // COORD-010, COORD-061, SRV-241, SRV-245
    #[test]
    fn the_coordinators_tile_needs_a_board_that_offers_one() {
        // A local board, or a server's that says `coordinators`.
        assert_eq!(coordinator_tile(false, true, false), Some(Coordinator));
        assert_eq!(coordinator_tile(true, true, false), Some(OpenCoordinator));
        // Read-only: no dialog, but the board still moves to its card.
        assert_eq!(coordinator_tile(false, true, true), None);
        assert_eq!(coordinator_tile(true, true, true), Some(OpenCoordinator));
        // A server from before (b).
        assert_eq!(coordinator_tile(false, false, false), None);
        assert_eq!(coordinator_tile(true, false, false), None);
    }
}
