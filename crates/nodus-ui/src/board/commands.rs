//! What the board does (BoardView.tsx's callbacks): opening, expanding,
//! creating, archiving, stopping, restoring and removing cards; sections;
//! notes; views; selection; and what follows runs and notifications
//! (BOARD-032…BOARD-154). Each reads the board as it is now and goes
//! through the store and the core, with 0.9.4's placement and strings.

use std::time::Duration;

use gpui::Context;
use nodus_board::geometry::{CARD_SIZE, NOTE_H, NOTE_W, Point};
use nodus_domain::{
    ActionRunResult, BoardNote, BoardSection, CreateSessionOptions, FolderColor, ForkFrom, NodePatch, SessionCard,
    SessionKind, SessionStatus, ViewPatch, js,
};

use super::canvas::{BoardCanvas, NAME_LANDING_MS, TITLE_CLICK_MS};
use super::layout::{
    self, NEW_CARD_SIZE, NOTE_SIZE, VIEW_SIZE, card_obstacles, card_size, card_title, contains_point, find_free_spot,
    find_spot_beside, is_expanded, is_terminal, layout_frame, new_section_corner, note_obstacles, pad_sheet_spot,
    section_at, section_views, spot_for_new_session, spot_in_section, spot_right_of_archive, stack_top, view_obstacles,
};
use super::scene::FlowNode;
use crate::terminal::actions::PreviewFind;
use crate::usage::{Feature, Kind, Via};

/// 29 USAGE-060: a new session's kind, as it's counted.
pub(crate) fn session_kind(kind: SessionKind) -> Kind {
    match kind {
        SessionKind::Claude => Kind::Claude,
        SessionKind::Terminal => Kind::Terminal,
    }
}

/// A view can start a session at most this often.
const VIEW_START_GAP_MS: f64 = 3000.0;
/// What a fork's name ends with (CHAT-054).
const FORK_SUFFIX: &str = " (fork)";
/// How far from its view a session the view started goes.
const VIEW_SESSION_GAP: f64 = 3.0 * nodus_board::geometry::GAP;

/// `err.message` as 0.9.4 showed it: Electron's IPC prefix included.
fn message(err: &nodus_core::CommandError) -> String {
    err.ipc_message()
}

fn round(p: Point) -> Point {
    Point {
        x: js::round(p.x),
        y: js::round(p.y),
    }
}

/// How much of a note's first line a question quotes.
const NOTE_QUOTE_CHARS: usize = 60;

/// BOARD-121: the title and message deleting `notes` asks with, or none when
/// none of them has writing (blank notes go at once).
fn delete_notes_question(notes: &[BoardNote]) -> Option<(String, String)> {
    let written = notes.iter().find(|n| !js::trim(&n.text).is_empty())?;
    if notes.len() > 1 {
        return Some((
            format!("Delete {} notes?", notes.len()),
            "The notes and what’s written on them go for good.".to_owned(),
        ));
    }
    let line = written
        .text
        .lines()
        .map(js::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let quote = if line.chars().count() > NOTE_QUOTE_CHARS {
        format!(
            "{}…",
            js::trim_end(&line.chars().take(NOTE_QUOTE_CHARS - 1).collect::<String>())
        )
    } else {
        line.to_owned()
    };
    Some(("Delete note?".to_owned(), format!("“{quote}” goes for good.")))
}

/// VIEW-144, VIEW-172: what deleting `views` asks, saying the `held`
/// tickets they hold go with them (TICKET-058).
fn delete_views_question(views: &[nodus_domain::BoardView], held: usize) -> (String, String) {
    let tickets = |they: &str| match held {
        1 => format!(" and the 1 ticket {they} hold{}", if they == "it" { "s" } else { "" }),
        n => format!(
            " and the {n} tickets {they} hold{}",
            if they == "it" { "s" } else { "" }
        ),
    };
    if let [view] = views {
        let body = if held == 0 {
            format!(
                "“{}” and its page go, and the Claude session that keeps it up to date stops. Its transcript stays on disk.",
                view.title
            )
        } else {
            format!(
                "“{}”, its page{} go, and the Claude session that keeps it up to date stops. Its transcript stays on disk.",
                view.title,
                tickets("it")
            )
        };
        return ("Delete view?".to_owned(), body);
    }
    let pages = if held == 0 {
        "Their pages".to_owned()
    } else {
        format!("Their pages{}", tickets("they"))
    };
    (
        format!("Delete {} views?", views.len()),
        format!("{pages} go, and the Claude sessions that keep them up to date stop. Their transcripts stay on disk."),
    )
}

impl BoardCanvas {
    pub(crate) fn cards(&self) -> &[SessionCard] {
        self.board.as_ref().map_or(&[], |b| b.cards.as_slice())
    }

    fn card(&self, id: &str) -> Option<&SessionCard> {
        self.cards().iter().find(|c| c.node.session_id == id)
    }

    pub(crate) fn nodus(&self, cx: &gpui::App) -> nodus_core::Nodus {
        self.state.read(cx).nodus.clone()
    }

    /// 29 USAGE-050: one use of `feature` by you, on this board.
    pub(crate) fn used(&self, feature: Feature, via: Via, kind: Option<Kind>, cx: &gpui::App) {
        crate::usage::used(&self.state.read(cx).nodus, Some(&self.project_id), feature, via, kind);
    }

    /// Notes sit on top of cards, and views among them, so new cards (and
    /// notes) keep clear of both (`notesInTheWay`), and of docs (DOC-023).
    pub(crate) fn notes_in_the_way(&self) -> Vec<nodus_domain::Rect> {
        let Some(board) = &self.board else { return Vec::new() };
        let mut out = note_obstacles(&board.notes);
        out.extend(view_obstacles(&board.views));
        out.extend(board.docs.iter().map(nodus_domain::BoardDoc::rect));
        out
    }

    /// The frames, with their boxes.
    pub(crate) fn groups(&self) -> Vec<layout::SectionView> {
        self.board
            .as_ref()
            .map(|b| section_views(&b.sections, &b.cards))
            .unwrap_or_default()
    }

    // ---- selection --------------------------------------------------------------

    /// BOARD-153.
    pub fn clear_selection(&mut self, cx: &mut Context<'_, Self>) {
        for n in &mut self.nodes {
            n.selected = false;
        }
        self.selection_rect = false;
        self.sync_selection(cx);
        cx.notify();
    }

    /// BOARD-152.
    pub fn select_all_active(&mut self, cx: &mut Context<'_, Self>) {
        let archived: Vec<bool> = self
            .nodes
            .iter()
            .map(|n| n.card_index().is_some_and(|i| self.cards()[i].node.archived))
            .collect();
        for (n, archived) in self.nodes.iter_mut().zip(archived) {
            if n.is_card() {
                n.selected = !archived;
            }
        }
        self.sync_selection(cx);
        cx.notify();
    }

    /// BOARD-154, and a search jump: exactly these cards.
    pub fn select_cards(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        for n in &mut self.nodes {
            if n.is_card() {
                n.selected = ids.contains(&n.id);
            }
        }
        self.sync_selection(cx);
        cx.notify();
    }

    /// FRAME-026: exactly these things, of every kind, selected.
    pub fn select_things(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        for n in &mut self.nodes {
            n.selected = n.selectable && !n.hidden && ids.contains(&n.id);
        }
        self.selection_rect = false;
        self.sync_selection(cx);
        cx.notify();
    }

    // ---- opening and expanding ------------------------------------------------------

    /// BOARD-044.
    pub fn open_card(&mut self, session_id: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(session_id) else { return };
        let (archived, expanded) = (card.node.archived, is_expanded(card));
        let id = session_id.to_owned();
        if archived {
            self.state.update(cx, |s, cx| s.open_preview(&id, cx));
        } else if expanded {
            // An expanded card shows its session right there.
            let renderers = super::nodes::renderers(cx);
            renderers.wake(&id, cx);
        } else {
            self.state.update(cx, |s, cx| s.open_terminal(&id, cx));
        }
    }

    /// BOARD-150, counted `via` where it was asked when it expands (29
    /// USAGE-064).
    pub fn expand_cards(&mut self, ids: &[String], expanded: bool, via: Via, cx: &mut Context<'_, Self>) {
        let targets: Vec<SessionCard> = self
            .cards()
            .iter()
            .filter(|c| ids.contains(&c.node.session_id) && !c.node.archived && is_expanded(c) != expanded)
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        if expanded {
            self.used(Feature::CardExpand, via, None, cx);
        }
        // Expanding shows the session there, as opening it would in the modal.
        if expanded {
            let renderers = super::nodes::renderers(cx);
            for c in &targets {
                renderers.wake(&c.node.session_id, cx);
            }
        } else {
            self.collapsed.extend(targets.iter().map(|c| c.node.session_id.clone()));
        }
        self.patch_cards(
            targets
                .iter()
                .map(|c| NodePatch {
                    session_id: c.node.session_id.clone(),
                    expanded: Some(expanded),
                    ..NodePatch::default()
                })
                .collect(),
            cx,
        );
        if expanded && targets.len() == 1 {
            let mut card = targets[0].node.clone();
            card.expanded = Some(true);
            let size = nodus_board::geometry::card_size(Some(&card));
            self.ensure_visible(Point { x: card.x, y: card.y }, size, cx);
        }
    }

    /// BOARD-103: closing a session's window leaves its card expanded.
    pub(crate) fn expand_after_modal(&mut self, closed: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(closed).cloned() else { return };
        if card.node.archived || is_expanded(&card) {
            return;
        }
        let id = closed.to_owned();
        let state = self.state.clone();
        cx.defer(move |cx| {
            state.update(cx, |s, cx| {
                s.patch_cards(
                    vec![NodePatch {
                        session_id: id,
                        expanded: Some(true),
                        ..NodePatch::default()
                    }],
                    cx,
                );
            });
        });
        let mut node = card.node.clone();
        node.expanded = Some(true);
        let size = nodus_board::geometry::card_size(Some(&node));
        self.ensure_visible(Point { x: node.x, y: node.y }, size, cx);
    }

    /// The click on a card's title waits for a double-click (BOARD-043).
    pub(crate) fn open_after_title_click(&mut self, id: String, cx: &mut Context<'_, Self>) {
        self.title_click = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TITLE_CLICK_MS))
                .await;
            let _ = this.update(cx, |c, cx| c.open_card(&id, cx));
        }));
    }

    // ---- creating sessions ------------------------------------------------------------

    /// `createSession` (BOARD-099…BOARD-102), counted `via` where it was
    /// asked once it has started (29 USAGE-060).
    pub fn create_session(&mut self, at: Option<Point>, kind: SessionKind, via: Via, cx: &mut Context<'_, Self>) {
        if self.board.is_none() {
            return;
        }
        let dock = self.dock();
        let others = self.notes_in_the_way();
        let spot = match at {
            Some(at) => {
                let mut obstacles = card_obstacles(self.cards(), &[]);
                obstacles.extend(others);
                find_free_spot(at, &obstacles, Some(dock), NEW_CARD_SIZE)
            }
            None => spot_for_new_session(dock, self.cards(), NEW_CARD_SIZE, &others),
        };
        self.start_session(round(spot), kind, false, via, cx);
    }

    /// SPLIT-005: a new card on the board beside `next_to`'s card, shown in
    /// the session window in a pane of its own.
    pub fn create_session_beside(&mut self, next_to: &str, kind: SessionKind, via: Via, cx: &mut Context<'_, Self>) {
        if self.board.is_none() {
            return;
        }
        let spot = self.spot_beside(next_to, cx);
        self.start_session(spot, kind, true, via, cx);
    }

    /// Where a new card goes beside `next_to`'s (SPLIT-005, CHAT-054): clear
    /// of the cards as they'll be once the session window's panes close, or
    /// where a new session would go when that card isn't on the board.
    fn spot_beside(&self, next_to: &str, cx: &Context<'_, Self>) -> Point {
        let dock = self.dock();
        let others = self.notes_in_the_way();
        // The cards on show expand when their panes close (BOARD-103), so
        // they're taken at that size.
        let shown = self.state.read(cx).session_window.ids().to_vec();
        let as_closed: Vec<SessionCard> = self
            .cards()
            .iter()
            .map(|c| {
                let mut c = c.clone();
                if !c.node.archived && shown.contains(&c.node.session_id) {
                    c.node.expanded = Some(true);
                }
                c
            })
            .collect();
        // A doc's pane (DOC-035): beside the doc as it'll be, open, once
        // its pane closes.
        let doc = crate::terminal::panes::pane_doc(next_to)
            .and_then(|id| self.board.as_ref()?.docs.iter().find(|d| d.id == id))
            .map(nodus_domain::BoardDoc::open_rect);
        let card = as_closed.iter().find(|c| c.node.session_id == next_to).map(|card| {
            let size = card_size(card);
            nodus_domain::Rect {
                x: card.node.x,
                y: card.node.y,
                w: size.w,
                h: size.h,
            }
        });
        let spot = match card.or(doc) {
            Some(anchor) => {
                let mut obstacles = card_obstacles(&as_closed, &[]);
                obstacles.extend(others);
                find_spot_beside(
                    anchor,
                    NEW_CARD_SIZE,
                    &obstacles,
                    Some(dock),
                    nodus_board::geometry::GAP * 2.0,
                )
            }
            None => spot_for_new_session(dock, self.cards(), NEW_CARD_SIZE, &others),
        };
        round(spot)
    }

    /// Starts a session at `pos` (BOARD-101) and opens it: in the window on
    /// its own, or `beside` the cards on show (SPLIT-005). Counted `via`
    /// once it has started (29 USAGE-060).
    fn start_session(&mut self, pos: Point, kind: SessionKind, beside: bool, via: Via, cx: &mut Context<'_, Self>) {
        let opts = CreateSessionOptions {
            x: pos.x,
            y: pos.y,
            kind: Some(kind),
            auto_mode: Some(true),
            ..CreateSessionOptions::default()
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let created = crate::board::on_core(&rt, {
                let (nodus, project_id, opts) = (nodus.clone(), project_id.clone(), opts.clone());
                async move { nodus.sessions().create(&project_id, &opts).await }
            })
            .await;
            let _ = this.update(cx, |c, cx| match created {
                Ok(card) => {
                    c.used(Feature::SessionNew, via, Some(session_kind(kind)), cx);
                    let id = card.node.session_id.clone();
                    c.state.update(cx, |s, cx| {
                        s.upsert_card(card, cx);
                    });
                    if beside {
                        // The board pans to it when its pane closes (BOARD-103).
                        c.state.update(cx, |s, cx| s.open_beside(&id, cx));
                    } else {
                        c.ensure_visible(pos, NEW_CARD_SIZE, cx);
                        c.state.update(cx, |s, cx| s.open_terminal(&id, cx));
                    }
                }
                // BOARD-102.
                Err(err) => {
                    let what = if kind == SessionKind::Terminal {
                        "a terminal"
                    } else {
                        "a session"
                    };
                    c.show_toast(format!("Couldn't start {what}: {}", message(&err)), cx);
                }
            });
        })
        .detach();
    }

    /// CHAT-054: a fork of a session from one of its messages, beside its
    /// card, named after it. While the session window shows the source, the
    /// fork opens in a pane beside it (or on its own when the window is
    /// full); on the board it comes up expanded when the source is, and the
    /// board pans to it. One fork at a time per session.
    pub fn fork_session(&mut self, from: &ForkFrom, cx: &mut Context<'_, Self>) {
        let Some(source) = self.card(&from.session_id).cloned() else {
            return;
        };
        if self.board.is_none() || !self.forking.insert(from.session_id.clone()) {
            return;
        }
        let in_window = self.state.read(cx).session_window.contains(&from.session_id);
        let pos = self.spot_beside(&from.session_id, cx);
        let title = card_title(&source);
        let base = title.strip_suffix(FORK_SUFFIX).unwrap_or(&title);
        let base = js::trim(&js::slice_utf16(base, 0, 72)).to_owned();
        let opts = CreateSessionOptions {
            x: pos.x,
            y: pos.y,
            name: Some(format!("{base}{FORK_SUFFIX}")),
            expanded: (!in_window && is_expanded(&source)).then_some(true),
            fork: Some(from.clone()),
            ..CreateSessionOptions::default()
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        let source_id = from.session_id.clone();
        cx.spawn(async move |this, cx| {
            let created =
                crate::board::on_core(&rt, async move { nodus.sessions().create(&project_id, &opts).await }).await;
            let _ = this.update(cx, |c, cx| {
                c.forking.remove(&source_id);
                match created {
                    Ok(card) => {
                        let id = card.node.session_id.clone();
                        c.state.update(cx, |s, cx| s.upsert_card(card, cx));
                        if in_window {
                            c.state.update(cx, |s, cx| {
                                if s.session_window.has_room() {
                                    s.open_beside(&id, cx);
                                } else {
                                    s.open_terminal(&id, cx);
                                }
                            });
                        } else {
                            c.select_cards(std::slice::from_ref(&id), cx);
                            c.ensure_visible(pos, NEW_CARD_SIZE, cx);
                        }
                    }
                    Err(err) => c.show_toast(format!("Couldn’t fork the session: {}", err.message()), cx),
                }
            });
        })
        .detach();
    }

    /// A session centred on a flow point (BOARD-048, BOARD-176).
    pub fn create_session_centred(&mut self, p: Point, kind: SessionKind, via: Via, cx: &mut Context<'_, Self>) {
        let at = Point {
            x: p.x - CARD_SIZE.w / 2.0,
            y: p.y - CARD_SIZE.h / 2.0,
        };
        self.create_session(Some(at), kind, via, cx);
    }

    // ---- archiving, stopping, restoring ------------------------------------------------

    /// `confirmStopRunning` (archive-running confirm).
    fn confirm_archive_running(
        &mut self,
        running: &[SessionCard],
        cx: &mut Context<'_, Self>,
    ) -> tokio::sync::oneshot::Receiver<bool> {
        let (title, message) = if running.len() == 1 {
            let card = &running[0];
            let doing = if card.status == SessionStatus::Waiting {
                "waiting for you"
            } else {
                "working"
            };
            (
                "Archive a running session?".to_owned(),
                format!(
                    "“{}” is still {doing}. The Claude process will be stopped.",
                    card_title(card)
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

    /// BOARD-110, counted `via` where it was asked once they're archived (29
    /// USAGE-065).
    pub fn archive_cards(&mut self, ids: &[String], via: Via, cx: &mut Context<'_, Self>) {
        let targets: Vec<SessionCard> = self
            .cards()
            .iter()
            .filter(|c| ids.contains(&c.node.session_id) && !c.node.archived && !is_terminal(c))
            .cloned()
            .collect();
        if targets.is_empty() {
            return;
        }
        let running: Vec<SessionCard> = targets
            .iter()
            .filter(|c| c.live && c.status != SessionStatus::Done)
            .cloned()
            .collect();
        // BOARD-191: archiving is one step ⌘Z takes back, at once when
        // nothing asks, so it joins the rest of a ⌫'s.
        let archive = move |c: &mut Self, cx: &mut Context<'_, Self>| {
            c.used(Feature::SessionArchive, via, None, cx);
            c.recorded(cx, |c, cx| {
                let Some(board) = &c.board else { return };
                let top = stack_top(board.archive);
                let moving: Vec<String> = targets.iter().map(|t| t.node.session_id.clone()).collect();
                c.patch_cards(
                    moving
                        .iter()
                        .map(|id| NodePatch {
                            session_id: id.clone(),
                            x: Some(top.x),
                            y: Some(top.y),
                            archived: Some(true),
                            ..NodePatch::default()
                        })
                        .collect(),
                    cx,
                );
                for n in &mut c.nodes {
                    if moving.contains(&n.id) {
                        n.selected = false;
                    }
                }
                c.sync_selection(cx);
            });
        };
        if running.is_empty() {
            archive(self, cx);
            return;
        }
        let ask = self.confirm_archive_running(&running, cx);
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, archive);
        })
        .detach();
    }

    /// BOARD-112.
    pub fn stop_cards(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        let picked: Vec<SessionCard> = self
            .cards()
            .iter()
            .filter(|c| ids.contains(&c.node.session_id))
            .cloned()
            .collect();
        let targets: Vec<SessionCard> = nodus_board::stoppable(&picked).into_iter().cloned().collect();
        if targets.is_empty() {
            return;
        }
        let ask = nodus_board::stop_confirmation(&targets, card_title)
            .map(|q| self.confirm(q.title, q.message, &q.confirm_label, q.danger, cx));
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        cx.spawn(async move |_, _| {
            if let Some(ask) = ask
                && !ask.await.unwrap_or(false)
            {
                return;
            }
            let ids: Vec<String> = targets.iter().map(|c| c.node.session_id.clone()).collect();
            crate::board::on_core(&rt, {
                let (nodus, ids) = (nodus.clone(), ids.clone());
                async move { nodus.sessions().stop(&ids).await }
            })
            .await;
        })
        .detach();
    }

    /// BOARD-113: one step ⌘Z takes back (BOARD-191).
    pub fn restore_card(&mut self, session_id: &str, cx: &mut Context<'_, Self>) {
        self.begin_step(cx);
        let spot = spot_right_of_archive(
            self.dock(),
            self.cards(),
            &[session_id],
            CARD_SIZE,
            &self.notes_in_the_way(),
        );
        self.patch_cards(
            vec![NodePatch {
                session_id: session_id.to_owned(),
                x: Some(js::round(spot.x)),
                y: Some(js::round(spot.y)),
                archived: Some(false),
                ..NodePatch::default()
            }],
            cx,
        );
        self.end_step(cx);
        self.ensure_visible(spot, CARD_SIZE, cx);
    }

    /// BOARD-114: a live shell asks first.
    pub fn remove_terminal(&mut self, session_id: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(session_id).cloned() else {
            return;
        };
        let ask = card.live.then(|| {
            self.confirm(
                "Remove terminal?".into(),
                format!(
                    "“{}” will be removed from this board. Its shell and anything running in it will be stopped.",
                    card_title(&card)
                ),
                "Stop & Remove",
                true,
                cx,
            )
        });
        let id = session_id.to_owned();
        cx.spawn(async move |this, cx| {
            if let Some(ask) = ask
                && !ask.await.unwrap_or(false)
            {
                return;
            }
            let _ = this.update(cx, |c, cx| {
                c.state.update(cx, |s, cx| s.remove_card(&id, cx).detach());
            });
        })
        .detach();
    }

    /// BOARD-115: always asks; a live session is stopped first.
    pub fn remove_from_board(&mut self, session_id: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(session_id).cloned() else {
            return;
        };
        let ask = self.confirm(
            "Remove from board?".into(),
            format!(
                "“{}” will be removed from this board{}. The transcript stays on disk.",
                card_title(&card),
                if card.live { " and its process stopped" } else { "" }
            ),
            "Remove",
            true,
            cx,
        );
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let id = session_id.to_owned();
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            if card.live {
                crate::board::on_core(&rt, {
                    let (nodus, id) = (nodus.clone(), id.clone());
                    async move { nodus.sessions().kill(&id).await }
                })
                .await;
            }
            let _ = this.update(cx, |c, cx| {
                c.state.update(cx, |s, cx| s.remove_card(&id, cx).detach());
            });
        })
        .detach();
    }

    // ---- frames ----------------------------------------------------------------------

    /// `addSection` (BOARD-085, BOARD-086): a new frame at `frame`.
    fn add_section(&mut self, frame: nodus_domain::Rect, rename: bool, cx: &mut Context<'_, Self>) -> BoardSection {
        let used: Vec<FolderColor> = self
            .board
            .as_ref()
            .map(|b| b.sections.iter().map(|s| s.color).collect())
            .unwrap_or_default();
        let color = nodus_board::frames::next_frame_color(&used);
        let section = BoardSection {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            color,
            x: js::round(frame.x),
            y: js::round(frame.y),
            w: Some(js::round(frame.w)),
            h: Some(js::round(frame.h)),
            created_at: crate::parity::now_ms(cx),
            extra: serde_json::Map::new(),
        };
        let saved = section.clone();
        // BOARD-192: the frame and the name first written on it, one step.
        if rename {
            self.set_renaming(Some(section.id.clone()), cx);
        }
        self.recorded_as(&section.id, cx, |c, cx| {
            c.state.update(cx, |s, cx| s.save_section(saved, cx));
        });
        section
    }

    /// `nameSection` (BOARD-089, BOARD-090, FRAME-030): Claude names a new
    /// frame after the things in it, `ids`.
    fn name_section(&mut self, section_id: String, ids: Vec<String>, cx: &mut Context<'_, Self>) {
        self.naming.insert(section_id.clone(), None);
        cx.notify();
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let named = crate::board::on_core(&rt, {
                let (nodus, project_id, ids) = (nodus.clone(), project_id.clone(), ids.clone());
                async move { nodus.board().name_section(&project_id, &ids).await }
            })
            .await;
            let name = match named {
                Ok(name) => Some(name),
                Err(err) => {
                    tracing::warn!("[frames] naming failed: {}", err.ipc_message());
                    None
                }
            };
            let _ = this.update(cx, |c, cx| {
                // Read the store, not this board: the user may have left it.
                let section = {
                    let s = c.state.read(cx);
                    s.board
                        .as_ref()
                        .filter(|b| b.project.id == project_id)
                        .and_then(|b| b.sections.iter().find(|s| s.id == section_id).cloned())
                };
                let mut landed = String::new();
                if let (Some(name), Some(section)) = (name.filter(|n| !n.is_empty()), section)
                    && section.name.is_empty()
                    && c.renaming.as_deref() != Some(section_id.as_str())
                {
                    landed.clone_from(&name);
                    c.state
                        .update(cx, |s, cx| s.save_section(BoardSection { name, ..section }, cx));
                }
                c.naming.insert(section_id.clone(), Some(landed));
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_millis(NAME_LANDING_MS))
                .await;
            let _ = this.update(cx, |c, cx| {
                c.naming.remove(&section_id);
                cx.notify();
            });
        })
        .detach();
    }

    /// FRAME-020…FRAME-022: a frame round these things (and whatever is
    /// glued to them), tidied first when it would take in others; Claude
    /// names it when something in it says what it's about. Counted `via`
    /// where it was asked (29 USAGE-097).
    pub fn frame_things(&mut self, ids: &[String], via: Via, cx: &mut Context<'_, Self>) {
        let Some(board) = self.board.clone() else { return };
        let ids = self.with_groups(ids);
        let items: Vec<(String, nodus_domain::Rect)> = ids
            .iter()
            .filter_map(|id| self.node(id).filter(|n| super::frames::groupable(n)))
            .map(|n| (n.id.clone(), n.rect()))
            .collect();
        if items.is_empty() {
            return;
        }
        self.used(Feature::FrameNew, via, None, cx);
        let others: Vec<nodus_domain::Rect> = self
            .nodes
            .iter()
            .filter(|n| super::frames::groupable(n) && !ids.contains(&n.id))
            .map(FlowNode::rect)
            .collect();
        let mut zones = vec![self.dock()];
        zones.extend(self.groups().into_iter().map(|g| g.frame));
        let (frame, positions) = layout_frame(&items, &others, &zones);
        let nameable: Vec<String> = items
            .iter()
            .map(|(id, _)| id.clone())
            .filter(|id| super::frames::says_something(&board, id))
            .collect();
        // BOARD-192: the frame and the tidying, one step, however it was
        // asked for.
        self.begin_step(cx);
        let section = self.add_section(frame, nameable.is_empty(), cx);
        self.move_things(&positions, cx);
        self.end_step(cx);
        if !nameable.is_empty() {
            self.name_section(section.id, nameable, cx);
        }
        self.clear_selection(cx);
        // 0.9.4 passes the frame as the corner, with the default card size.
        self.ensure_visible(Point { x: frame.x, y: frame.y }, CARD_SIZE, cx);
    }

    /// `createSectionAt` (BOARD-092, FRAME-005): an empty frame one session
    /// fits in, by the click or at the nearest free spot, shown. Counted
    /// `via` where it was asked (29 USAGE-097).
    pub fn create_section_at(&mut self, p: Point, via: Via, cx: &mut Context<'_, Self>) {
        self.used(Feature::FrameNew, via, None, cx);
        let mut obstacles: Vec<nodus_domain::Rect> = self
            .nodes
            .iter()
            .filter(|n| super::frames::groupable(n))
            .map(FlowNode::rect)
            .collect();
        obstacles.push(self.dock());
        obstacles.extend(self.groups().into_iter().map(|g| g.frame));
        let size = super::frames::NEW_FRAME_SIZE;
        let corner = new_section_corner(p, &obstacles, size);
        self.add_section(
            nodus_domain::Rect {
                x: corner.x,
                y: corner.y,
                w: size.w,
                h: size.h,
            },
            true,
            cx,
        );
        self.ensure_visible(corner, size, cx);
    }

    /// `leaveSection` (BOARD-094): a card moved out of the frame it's in,
    /// to a free spot right of it.
    pub fn leave_section(&mut self, session_id: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(session_id).cloned() else {
            return;
        };
        let groups = self.groups();
        let Some(here) = section_at(
            Point {
                x: card.node.x,
                y: card.node.y,
            },
            &groups,
            card_size(&card),
        ) else {
            return;
        };
        let Some(group) = groups.iter().find(|g| g.section.id == here) else {
            return;
        };
        let size = card_size(&card);
        let mut obstacles = card_obstacles(self.cards().iter().filter(|c| !c.node.archived), &[session_id]);
        obstacles.extend(self.notes_in_the_way());
        obstacles.push(self.dock());
        obstacles.extend(
            groups
                .iter()
                .filter(|g| g.section.id != group.section.id)
                .map(|g| g.frame),
        );
        let spot = find_free_spot(
            Point {
                x: group.frame.x + group.frame.w + nodus_board::geometry::GAP,
                y: card.node.y,
            },
            &obstacles,
            Some(group.frame),
            size,
        );
        self.patch_cards(
            vec![NodePatch {
                session_id: session_id.to_owned(),
                x: Some(js::round(spot.x)),
                y: Some(js::round(spot.y)),
                ..NodePatch::default()
            }],
            cx,
        );
        self.ensure_visible(spot, size, cx);
    }

    /// `New session in frame` / `New terminal in frame` (BOARD-097): at a
    /// free slot inside it. A frame too small for the new card grows to
    /// hold it (FRAME-024).
    pub fn create_in_section(&mut self, section_id: &str, kind: SessionKind, cx: &mut Context<'_, Self>) {
        let Some(group) = self.groups().into_iter().find(|g| g.section.id == section_id) else {
            return;
        };
        // The obstacles a new session's spot keeps clear of (BOARD-099).
        let mut obstacles = card_obstacles(self.cards(), &[]);
        obstacles.extend(self.notes_in_the_way());
        let spot = spot_in_section(group.frame, &obstacles, Some(self.dock()), NEW_CARD_SIZE);
        let f = group.frame;
        let grown = nodus_board::frames::grown_to_hold(f, layout::rect_at(spot, NEW_CARD_SIZE));
        if grown.w > f.w || grown.h > f.h {
            let section = BoardSection {
                x: f.x,
                y: f.y,
                w: Some(js::round(grown.w)),
                h: Some(js::round(grown.h)),
                ..group.section.clone()
            };
            self.state.update(cx, |s, cx| s.save_section(section, cx));
        }
        self.create_session(Some(spot), kind, Via::Menu, cx);
    }

    /// BOARD-096.
    pub fn recolor_section(&mut self, section_id: &str, color: FolderColor, cx: &mut Context<'_, Self>) {
        let Some(section) = self
            .board
            .as_ref()
            .and_then(|b| b.sections.iter().find(|s| s.id == section_id).cloned())
        else {
            return;
        };
        self.state
            .update(cx, |s, cx| s.save_section(BoardSection { color, ..section }, cx));
    }

    /// BOARD-095, FRAME-025: the frame goes; what was in it stays.
    pub fn remove_section(&mut self, section_id: &str, cx: &mut Context<'_, Self>) {
        let id = section_id.to_owned();
        self.state.update(cx, |s, cx| s.remove_section(&id, cx));
    }

    // ---- notes ---------------------------------------------------------------------

    /// `addNote` (BOARD-116), counted `via` where it was asked (29
    /// USAGE-091).
    fn add_note(&mut self, p: Point, id: String, via: Via, cx: &mut Context<'_, Self>) {
        self.used(Feature::NoteNew, via, None, cx);
        let note = BoardNote {
            id,
            text: String::new(),
            color: FolderColor::Yellow,
            x: js::round(p.x),
            y: js::round(p.y),
            w: None,
            h: None,
            session_id: None,
            from: None,
            from_project: None,
            from_title: None,
            created_at: crate::parity::now_ms(cx),
            extra: serde_json::Map::new(),
        };
        // BOARD-192: the note and what's first written on it, one step.
        let id = note.id.clone();
        self.set_renaming(Some(id.clone()), cx);
        self.recorded_as(&id, cx, |c, cx| c.state.update(cx, |s, cx| s.save_note(note, cx)));
    }

    /// `peelNote` (BOARD-117).
    pub(crate) fn peel_note(&mut self, p: Point, via: Via, cx: &mut Context<'_, Self>) {
        let id = std::mem::replace(&mut self.draft_id, uuid::Uuid::new_v4().to_string());
        self.add_note(p, id, via, cx);
        self.rebuild(cx);
    }

    pub(crate) fn free_note_spot(&self, p: Point) -> Point {
        let mut obstacles = card_obstacles(self.cards(), &[]);
        obstacles.extend(self.notes_in_the_way());
        find_free_spot(p, &obstacles, Some(self.dock()), NOTE_SIZE)
    }

    /// BOARD-118: from the pad (`dock`) or its menu.
    pub fn note_beside_pad(&mut self, via: Via, cx: &mut Context<'_, Self>) {
        let Some(board) = &self.board else { return };
        let pad = layout::note_pad_rect(board.archive);
        let spot = self.free_note_spot(Point {
            x: pad.x + pad.w + nodus_board::geometry::GAP,
            y: pad_sheet_spot(pad).y,
        });
        self.peel_note(spot, via, cx);
        self.ensure_visible(spot, NOTE_SIZE, cx);
    }

    /// BOARD-119.
    pub fn create_note_at(&mut self, p: Point, via: Via, cx: &mut Context<'_, Self>) {
        let spot = self.free_note_spot(Point {
            x: p.x - NOTE_W / 2.0,
            y: p.y - NOTE_H / 2.0,
        });
        self.add_note(spot, uuid::Uuid::new_v4().to_string(), via, cx);
        self.ensure_visible(spot, NOTE_SIZE, cx);
    }

    /// BOARD-120.
    pub fn recolor_notes(&mut self, ids: &[String], color: FolderColor, cx: &mut Context<'_, Self>) {
        let notes: Vec<BoardNote> = self
            .board
            .as_ref()
            .map(|b| b.notes.iter().filter(|n| ids.contains(&n.id)).cloned().collect())
            .unwrap_or_default();
        self.state.update(cx, |s, cx| {
            for note in notes {
                s.save_note(BoardNote { color, ..note }, cx);
            }
        });
    }

    /// BOARD-121.
    pub fn delete_notes(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        self.delete_notes_then(ids, |_, _| {}, cx);
    }

    /// BOARD-121: deletes the notes, asking first when any has writing, then
    /// does `then`. A cancel leaves the notes and skips `then` too, so one ⌫
    /// asks one question at a time (the board holds a single confirm).
    pub fn delete_notes_then(
        &mut self,
        ids: &[String],
        then: impl FnOnce(&mut Self, &mut Context<'_, Self>) + 'static,
        cx: &mut Context<'_, Self>,
    ) {
        let targets: Vec<BoardNote> = self
            .board
            .as_ref()
            .map(|b| b.notes.iter().filter(|n| ids.contains(&n.id)).cloned().collect())
            .unwrap_or_default();
        let Some((title, body)) = delete_notes_question(&targets) else {
            if !targets.is_empty() {
                self.remove_notes(targets.into_iter().map(|n| n.id).collect(), cx);
            }
            then(self, cx);
            return;
        };
        let ask = self.confirm(title, body, "Delete", true, cx);
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |c, cx| {
                c.recorded(cx, |c, cx| {
                    c.remove_notes(targets.into_iter().map(|n| n.id).collect(), cx);
                    then(c, cx);
                });
            });
        })
        .detach();
    }

    /// BOARD-124: typing outlives a board closed mid-note.
    pub fn edit_note(&mut self, note: BoardNote, text: String, cx: &mut Context<'_, Self>) {
        let next = BoardNote { text, ..note };
        let open = self
            .state
            .read(cx)
            .board
            .as_ref()
            .is_some_and(|b| b.project.id == self.project_id);
        if open {
            // BOARD-192: what's typed while it's written in, one step.
            let id = next.id.clone();
            self.recorded_as(&id, cx, |c, cx| c.save_note(next, cx));
        } else {
            let nodus = self.nodus(cx);
            let rt = crate::board::core_rt(cx);
            let project_id = self.project_id.clone();
            cx.spawn(async move |_, _| {
                crate::board::on_core(&rt, {
                    let (nodus, project_id, next) = (nodus.clone(), project_id.clone(), next.clone());
                    async move { nodus.board().save_note(&project_id, &next).await }
                })
                .await;
            })
            .detach();
        }
    }

    /// BOARD-122, BOARD-123.
    pub fn start_note(&mut self, note_id: String, cx: &mut Context<'_, Self>) {
        let Some(board) = self.board.clone() else { return };
        let Some(note) = board.notes.iter().find(|n| n.id == note_id).cloned() else {
            return;
        };
        if note.session_id.is_some() || js::trim(&note.text).is_empty() || self.starting_notes.contains(&note_id) {
            return;
        }
        self.starting_notes.insert(note_id.clone());
        let others: Vec<BoardNote> = board.notes.iter().filter(|n| n.id != note_id).cloned().collect();
        let mut obstacles = card_obstacles(&board.cards, &[]);
        obstacles.extend(note_obstacles(&others));
        obstacles.extend(view_obstacles(&board.views));
        let spot = find_free_spot(
            Point { x: note.x, y: note.y },
            &obstacles,
            Some(self.dock()),
            NEW_CARD_SIZE,
        );
        let pos = round(spot);
        let opts = CreateSessionOptions {
            x: pos.x,
            y: pos.y,
            initial_prompt: Some(note.text.clone()),
            auto_mode: Some(true),
            ..CreateSessionOptions::default()
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let created = crate::board::on_core(&rt, {
                let (nodus, project_id, opts) = (nodus.clone(), project_id.clone(), opts.clone());
                async move { nodus.sessions().create(&project_id, &opts).await }
            })
            .await;
            let _ = this.update(cx, |c, cx| {
                match created {
                    Ok(card) => {
                        let id = card.node.session_id.clone();
                        let latest = c
                            .board
                            .as_ref()
                            .and_then(|b| b.notes.iter().find(|n| n.id == note_id).cloned());
                        c.state.update(cx, |s, cx| {
                            s.upsert_card(card, cx);
                            if let Some(latest) = latest {
                                s.save_note(
                                    BoardNote {
                                        session_id: Some(id),
                                        ..latest
                                    },
                                    cx,
                                );
                            }
                        });
                        c.ensure_visible(pos, CARD_SIZE, cx);
                    }
                    Err(err) => c.show_toast(format!("Couldn't start a session: {}", message(&err)), cx),
                }
                c.starting_notes.remove(&note_id);
            });
        })
        .detach();
    }

    // ---- views ------------------------------------------------------------------------

    /// BOARD-125: errors go back to the caller. Counted `via` where it was
    /// asked once it's made (29 USAGE-110).
    pub fn create_view(
        &mut self,
        description: String,
        at: Option<Point>,
        via: Via,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Task<Result<(), nodus_core::CommandError>> {
        let preferred = match at {
            Some(at) => Point {
                x: at.x - VIEW_SIZE.w / 2.0,
                y: at.y - VIEW_SIZE.h / 2.0,
            },
            None => self.viewport_centre(VIEW_SIZE),
        };
        let mut obstacles = card_obstacles(self.cards(), &[]);
        obstacles.extend(self.notes_in_the_way());
        let spot = find_free_spot(preferred, &obstacles, Some(self.dock()), VIEW_SIZE);
        self.place_view(description, spot, true, via, cx)
    }

    /// A view with its top left exactly at `at`, the board left where it is
    /// (BUBBLE-031). Errors go back to the caller.
    pub fn create_view_at(
        &mut self,
        description: String,
        at: Point,
        via: Via,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Task<Result<(), nodus_core::CommandError>> {
        self.place_view(description, at, false, via, cx)
    }

    /// A view at `spot`, brought into view when `follow`, counted `via`
    /// once it's made.
    fn place_view(
        &mut self,
        description: String,
        spot: Point,
        follow: bool,
        via: Via,
        cx: &mut Context<'_, Self>,
    ) -> gpui::Task<Result<(), nodus_core::CommandError>> {
        let opts = nodus_domain::CreateViewOptions {
            description,
            x: js::round(spot.x),
            y: js::round(spot.y),
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let view = crate::board::on_core(&rt, {
                let (nodus, project_id, opts) = (nodus.clone(), project_id.clone(), opts.clone());
                async move { nodus.views().create(&project_id, &opts).await }
            })
            .await?;
            let _ = this.update(cx, |c, cx| {
                c.used(Feature::ViewNew, via, None, cx);
                c.state.update(cx, |s, cx| s.upsert_view(view, cx));
                if follow {
                    c.ensure_visible(spot, VIEW_SIZE, cx);
                }
            });
            Ok(())
        })
    }

    /// BOARD-126.
    pub fn open_view_session(&mut self, view_id: String, cx: &mut Context<'_, Self>) {
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let brain = crate::board::on_core(&rt, {
                let (nodus, project_id, view_id) = (nodus.clone(), project_id.clone(), view_id.clone());
                async move { nodus.views().brain(&project_id, &view_id).await }
            })
            .await;
            let _ = this.update(cx, |c, cx| match brain {
                Ok(id) => c.state.update(cx, |s, cx| s.open_terminal(&id, cx)),
                Err(err) => c.show_toast(format!("Couldn't open its session: {}", message(&err)), cx),
            });
        })
        .detach();
    }

    /// BOARD-127, VIEW-144.
    pub fn delete_views(&mut self, ids: &[String], cx: &mut Context<'_, Self>) {
        let targets: Vec<nodus_domain::BoardView> = self
            .board
            .as_ref()
            .map(|b| b.views.iter().filter(|v| ids.contains(&v.id)).cloned().collect())
            .unwrap_or_default();
        if targets.is_empty() {
            return;
        }
        // VIEW-172, TICKET-058: and the tickets they hold, when they hold any.
        let held = self.board.as_ref().map_or(0, |b| {
            b.tickets
                .iter()
                .filter(|t| t.held_by().is_some_and(|v| ids.iter().any(|id| id == v)))
                .count()
        });
        let (title, body) = delete_views_question(&targets, held);
        let ask = self.confirm(title, body, "Delete", true, cx);
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            // BOARD-192: one step for them all.
            let _ = this.update(cx, |c, _| c.history.begin());
            for view in targets {
                let Ok(task) = this.update(cx, |c, cx| {
                    c.recorded(cx, |c, cx| c.state.update(cx, |s, cx| s.remove_view(&view.id, cx)))
                }) else {
                    return;
                };
                task.await;
            }
            let _ = this.update(cx, |c, _| c.history.end());
        })
        .detach();
    }

    /// BOARD-128: `Refresh`.
    pub fn refresh_view(&mut self, view_id: &str, cx: &mut Context<'_, Self>) {
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        let view_id = view_id.to_owned();
        cx.spawn(async move |this, cx| {
            if let Err(err) = crate::board::on_core(&rt, {
                let (nodus, project_id, view_id) = (nodus.clone(), project_id.clone(), view_id.clone());
                async move { nodus.views().refresh(&project_id, &view_id).await }
            })
            .await
            {
                let _ = this.update(cx, |c, cx| {
                    c.show_toast(format!("Couldn't refresh it: {}", message(&err)), cx);
                });
            }
        })
        .detach();
    }

    /// `Stop it starting sessions`.
    pub fn stop_view_starting(&mut self, view_id: &str, cx: &mut Context<'_, Self>) {
        self.patch_view(
            ViewPatch {
                id: view_id.to_owned(),
                x: None,
                y: None,
                w: None,
                h: None,
                title: None,
                starts_sessions: Some(false),
            },
            cx,
        );
    }

    /// The view relay's `startSession` (BOARD-129, VIEW-056…058): beside the
    /// view, expanded, in the view's permission mode (VIEW-155), with what it
    /// was asked stuck on it.
    pub fn start_view_session(
        &mut self,
        view_id: &str,
        prompt: String,
        title: Option<String>,
        cx: &mut Context<'_, Self>,
    ) -> Result<(), String> {
        let Some(view) = self
            .board
            .as_ref()
            .and_then(|b| b.views.iter().find(|v| v.id == view_id).cloned())
        else {
            return Err("This view isn’t allowed to start sessions. The user can ask its brain to let it.".into());
        };
        if view.starts_sessions != Some(true) {
            self.show_toast(
                format!(
                    "“{}” tried to start a session. Ask its brain if you want it to be able to.",
                    view.title
                ),
                cx,
            );
            return Err("This view isn’t allowed to start sessions. The user can ask its brain to let it.".into());
        }
        let now = crate::parity::now_ms(cx);
        let last = self.view_starts.get(view_id).copied().unwrap_or(0.0);
        if now - last < VIEW_START_GAP_MS {
            return Err("This view just started a session; wait a moment before starting another".into());
        }
        self.view_starts.insert(view_id.to_owned(), now);
        let size = nodus_board::geometry::view_size(&view);
        let anchor = nodus_domain::Rect {
            x: view.x,
            y: view.y,
            w: size.w,
            h: size.h,
        };
        let mut obstacles = card_obstacles(self.cards(), &[]);
        obstacles.extend(self.notes_in_the_way());
        let spot = find_spot_beside(anchor, NEW_CARD_SIZE, &obstacles, Some(self.dock()), VIEW_SESSION_GAP);
        let pos = round(spot);
        let opts = CreateSessionOptions {
            x: pos.x,
            y: pos.y,
            name: title.map(|t| js::slice_utf16(&t, 0, 80)).filter(|t| !t.is_empty()),
            initial_prompt: Some(prompt.clone()),
            expanded: Some(true),
            auto_mode: Some(view.runs_in_auto_mode()),
            from_view: Some(view.id.clone()),
            ..CreateSessionOptions::default()
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let Ok(card) = crate::board::on_core(&rt, {
                let (nodus, project_id, opts) = (nodus.clone(), project_id.clone(), opts.clone());
                async move { nodus.sessions().create(&project_id, &opts).await }
            })
            .await
            else {
                return;
            };
            let _ = this.update(cx, |c, cx| {
                let id = card.node.session_id.clone();
                let note = BoardNote {
                    id: uuid::Uuid::new_v4().to_string(),
                    text: prompt,
                    color: FolderColor::Yellow,
                    x: pos.x,
                    y: pos.y,
                    w: None,
                    h: None,
                    session_id: Some(id.clone()),
                    from: None,
                    from_project: None,
                    from_title: None,
                    created_at: crate::parity::now_ms(cx),
                    extra: serde_json::Map::new(),
                };
                c.state.update(cx, |s, cx| {
                    s.upsert_card(card, cx);
                    s.save_note(note, cx);
                });
                c.ensure_visible(pos, NEW_CARD_SIZE, cx);
            });
        })
        .detach();
        Ok(())
    }

    // ---- runs and notifications ----------------------------------------------------------

    /// BOARD-104: a run of an action, at the new-session spot for a card.
    /// An automation's run from its tile counts once it has started, `via`
    /// the tile's menu (29 USAGE-136); the actions rail's (`None`) counts as
    /// a new session where its button is pressed (USAGE-060).
    pub fn run_action(&mut self, action_id: String, action_name: String, via: Option<Via>, cx: &mut Context<'_, Self>) {
        let spot = spot_for_new_session(self.dock(), self.cards(), CARD_SIZE, &self.notes_in_the_way());
        let opts = CreateSessionOptions {
            x: js::round(spot.x),
            y: js::round(spot.y),
            action_id: Some(action_id),
            ..CreateSessionOptions::default()
        };
        let nodus = self.nodus(cx);
        let rt = crate::board::core_rt(cx);
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let created = crate::board::on_core(&rt, {
                let (nodus, project_id, opts) = (nodus.clone(), project_id.clone(), opts.clone());
                async move { nodus.sessions().create(&project_id, &opts).await }
            })
            .await;
            let _ = this.update(cx, |c, cx| match created {
                Ok(card) => {
                    c.state.update(cx, |s, cx| s.upsert_card(card, cx));
                    if let Some(via) = via {
                        c.used(Feature::AutomationRun, via, None, cx);
                    }
                }
                Err(err) => c.show_toast(format!("Couldn't run {action_name}: {}", message(&err)), cx),
            });
        })
        .detach();
    }

    /// BOARD-105: a run the user took over joins the board, moved clear.
    pub(crate) fn join_taken_over_runs(&mut self, cx: &mut Context<'_, Self>) {
        let Some(source) = &self.source else { return };
        let joined: Vec<SessionCard> = self
            .cards()
            .iter()
            // A scheduled action's run is on the board while it's still a run
            // (SCHED-026); it joins only once taken over.
            .filter(|c| c.node.run_of.is_none() && self.run_ids.contains(&c.node.session_id))
            .cloned()
            .collect();
        self.run_ids = source
            .cards
            .iter()
            .filter(|c| c.node.run_of.is_some())
            .map(|c| c.node.session_id.clone())
            .collect();
        let mut patches = Vec::new();
        for card in joined {
            let mut obstacles = card_obstacles(
                self.cards().iter().filter(|c| !c.node.archived),
                &[&card.node.session_id],
            );
            obstacles.extend(self.notes_in_the_way());
            let spot = find_free_spot(
                Point {
                    x: card.node.x,
                    y: card.node.y,
                },
                &obstacles,
                Some(self.dock()),
                card_size(&card),
            );
            let (x, y) = (js::round(spot.x), js::round(spot.y));
            if x != card.node.x || y != card.node.y {
                patches.push(NodePatch {
                    session_id: card.node.session_id.clone(),
                    x: Some(x),
                    y: Some(y),
                    ..NodePatch::default()
                });
            }
        }
        if !patches.is_empty() {
            let state = self.state.clone();
            cx.defer(move |cx| state.update(cx, |s, cx| s.patch_cards(patches, cx)));
        }
    }

    /// BOARD-106. MODAL-029: the run's terminal is disposed, and its window
    /// closes if it shows the run.
    pub fn run_finished(&mut self, run: &ActionRunResult, cx: &mut Context<'_, Self>) {
        if run.project_id != self.project_id {
            return;
        }
        let id = run.session_id.clone();
        crate::terminal::store::dispose(&id, cx);
        self.state.update(cx, |s, cx| s.drop_pane(&id, cx));
        let text = match run.message.as_deref() {
            Some(m) if !m.is_empty() => format!("{}: {}", run.action_name, layout::truncate(m, 180)),
            _ => format!("{} finished", run.action_name),
        };
        self.show_toast(text, cx);
    }

    /// BOARD-107: a card a notification asked to open.
    pub fn take_open_request(&mut self, cx: &mut Context<'_, Self>) {
        let request = self.state.read(cx).open_request.clone();
        let Some(request) = request else { return };
        let Some(session_id) = request.session_id.clone() else {
            return;
        };
        if request.project_id != self.project_id || self.board.is_none() {
            return;
        }
        self.state.update(cx, |s, _| s.open_request = None);
        if let Some(card) = self.card(&session_id).cloned() {
            self.ensure_visible(
                Point {
                    x: card.node.x,
                    y: card.node.y,
                },
                card_size(&card),
                cx,
            );
            self.open_card(&session_id, cx);
        } else if self.source.as_ref().is_some_and(|b| {
            b.cards
                .iter()
                .any(|c| c.node.session_id == session_id && c.node.run_of.is_some())
        }) {
            self.state.update(cx, |s, cx| s.open_terminal(&session_id, cx));
        }
    }

    /// `jumpToCard`: takes a search result to its session. BOARD-036: an
    /// active card is centred, selected and flashed. BOARD-037: an archived
    /// one's transcript opens at the match (`find`), the viewport untouched.
    /// An unknown id does nothing, and search stays open.
    pub fn jump_to_card(&mut self, session_id: &str, find: Option<PreviewFind>, cx: &mut Context<'_, Self>) {
        let Some(card) = self.card(session_id).cloned() else {
            return;
        };
        self.search_open = false;
        if card.node.archived {
            let id = session_id.to_owned();
            self.state.update(cx, |s, cx| s.open_preview_at(&id, find, cx));
            return;
        }
        self.select_cards(&[session_id.to_owned()], cx);
        let size = card_size(&card);
        self.fly_and_flash(session_id, card.node.x + size.w / 2.0, card.node.y + size.h / 2.0, cx);
    }

    /// DOC-071, DOC-130, DOC-132: a node on the board asked for again (a
    /// dropped file's doc card, or one a session asked for), centred,
    /// selected and flashed as BOARD-036's jump shows a card. One that
    /// isn't drawn does nothing.
    pub(crate) fn jump_to_node(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some(rect) = self.node(id).filter(|n| !n.hidden).map(FlowNode::rect) else {
            return;
        };
        self.select_things(&[id.to_owned()], cx);
        self.fly_and_flash(id, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, cx);
    }

    /// BOARD-036: the board flies to centre on (`x`, `y`), then the node
    /// flashes, twice over 800ms (drawn by the node, spec 10).
    fn fly_and_flash(&mut self, id: &str, x: f64, y: f64, cx: &mut Context<'_, Self>) {
        let zoom = self.viewport.zoom.max(0.8);
        let (w, h) = self.canvas_size();
        let to = super::viewport::centred_on(x, y, zoom, w, h);
        self.fly_to(to, 320.0, cx);
        let id = id.to_owned();
        let landing = crate::theme::motion::duration(cx, Duration::from_millis(320));
        self.flash_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(landing).await;
            let _ = this.update(cx, |c, cx| {
                c.flash = Some((id, std::time::Instant::now()));
                cx.notify();
            });
            cx.background_executor().timer(Duration::from_millis(2 * 800)).await;
            let _ = this.update(cx, |c, cx| {
                c.flash = None;
                cx.notify();
            });
        }));
    }

    /// Whether a flow point is in the dock (BOARD-048, BOARD-173).
    pub(crate) fn in_dock(&self, p: Point) -> bool {
        contains_point(self.dock(), p)
    }

    /// Whether a flow point is inside any section frame.
    pub(crate) fn in_section(&self, p: Point) -> bool {
        self.groups().iter().any(|g| contains_point(g.frame, p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(text: &str) -> BoardNote {
        serde_json::from_value(serde_json::json!({
            "id": "n", "text": text, "color": "yellow", "x": 0, "y": 0, "createdAt": 0,
        }))
        .unwrap()
    }

    #[test]
    fn blank_notes_go_without_asking() {
        assert_eq!(delete_notes_question(&[]), None);
        assert_eq!(delete_notes_question(&[note(""), note("  \n\t")]), None);
    }

    #[test]
    fn a_written_note_asks_with_its_first_line() {
        let (title, body) = delete_notes_question(&[note("\n  Buy milk  \nfor the team")]).unwrap();
        assert_eq!(title, "Delete note?");
        assert_eq!(body, "“Buy milk” goes for good.");
        let long = "a".repeat(80);
        let (_, body) = delete_notes_question(&[note(&long)]).unwrap();
        assert_eq!(body, format!("“{}…” goes for good.", "a".repeat(59)));
    }

    #[test]
    fn view_172_deleting_views_says_the_tickets_they_hold_go() {
        let view = |title: &str| -> nodus_domain::BoardView {
            serde_json::from_value(serde_json::json!({
                "id": title, "title": title, "description": "", "x": 0, "y": 0, "version": 1,
                "createdAt": 0, "updatedAt": 0,
            }))
            .unwrap()
        };
        let one = [view("Linear")];
        assert_eq!(
            delete_views_question(&one, 0).1,
            "“Linear” and its page go, and the Claude session that keeps it up to date stops. Its transcript stays on disk."
        );
        assert_eq!(
            delete_views_question(&one, 3).1,
            "“Linear”, its page and the 3 tickets it holds go, and the Claude session that keeps it up to date stops. Its transcript stays on disk."
        );
        assert!(
            delete_views_question(&one, 1)
                .1
                .contains("and the 1 ticket it holds go")
        );
        let two = [view("Linear"), view("Jira")];
        assert_eq!(delete_views_question(&two, 0).0, "Delete 2 views?");
        assert_eq!(
            delete_views_question(&two, 5).1,
            "Their pages and the 5 tickets they hold go, and the Claude sessions that keep them up to date stop. Their transcripts stay on disk."
        );
    }

    #[test]
    fn several_ask_once_if_any_is_written() {
        let (title, body) = delete_notes_question(&[note(""), note("Ship it"), note("")]).unwrap();
        assert_eq!(title, "Delete 3 notes?");
        assert_eq!(body, "The notes and what’s written on them go for good.");
    }
}
