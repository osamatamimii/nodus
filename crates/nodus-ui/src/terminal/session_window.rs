//! A pane of the session window (`TerminalModal.tsx`, `.term-*` in
//! `terminal.css`; MODAL-001…MODAL-032, SPLIT-001…): a session's terminal or
//! chat, with its status, title, folder or branch, session id, usage, mic,
//! Resume/Restart, Stop, Archive/Remove; the window's Split and close in the
//! top right pane. [`super::pane_window`] holds the panes in the modal.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Task, Window, div, px, relative,
};
use nodus_core::StopConfirmation;
use nodus_domain::{SessionCard, SessionKind, SessionStatus};
use nodus_terminal::host::Phase;

use super::actions::{self, card};
use super::confirm::confirm_dialog;
use super::element::{TERM_BG, rgb};
use super::host::{HostConfig, HostEvent, TerminalHost};
use super::icons::{TermIcon, term_icon};
use super::overlays::{error_overlay, loading_pill};
use crate::board::docs::ReadDoc;
use crate::chat::ChatView;
use crate::components::context_menu::{Menu, MenuItem, below_right};
use crate::components::icon::Icon;
use crate::components::tooltip::native_tooltip;
use crate::components::usage_stats::usage_stats;
use crate::components::{button, icon, status_dot};
use crate::format::{card_title, tilde_path};
use crate::platform::{Platform, keys};
use crate::state::AppState;
use crate::theme::tokens::*;
use crate::theme::{self, fonts};
use crate::usage::{Feature, Via};

/// How long `Copied` shows (MODAL-017).
const COPIED_FOR: Duration = Duration::from_millis(1400);

/// MODAL-012: shell `Running`/`Exited`; Claude `Working`, `Needs you`, `Idle`, `Not running`.
pub fn status_label(card: Option<&SessionCard>) -> &'static str {
    let Some(card) = card else { return "" };
    if card.node.kind == Some(SessionKind::Terminal) {
        return if card.live { "Running" } else { "Exited" };
    }
    match card.status {
        SessionStatus::Working => "Working",
        SessionStatus::Waiting => "Needs you",
        SessionStatus::Done if card.live => "Idle",
        SessionStatus::Done => "Not running",
    }
}

/// MODAL-009, MODAL-010: the loading pill's text.
pub fn loading_label(shell: bool, started_live: bool) -> &'static str {
    if shell {
        "Starting shell…"
    } else if started_live {
        "Starting Claude…"
    } else {
        "Resuming session…"
    }
}

/// MODAL-027: the close button's tooltip.
pub fn close_tooltip(platform: Platform, shell: bool) -> String {
    let keys = if platform.is_mac() { "⌘W" } else { "Ctrl+Shift+W" };
    let what = if shell { "shell" } else { "session" };
    format!("Close ({keys}). The {what} keeps running.")
}

/// SPLIT-006: a pane's close button's tooltip.
pub fn close_pane_tooltip(platform: Platform) -> String {
    let keys = if platform.is_mac() { "⌘W" } else { "Ctrl+Shift+W" };
    format!("Close this pane ({keys}). Its card stays on the board, still running.")
}

/// MODAL-007: the window attaches the terminal with focus; of panes opened
/// together, the focused one's (SPLIT-021). A chat's composer has the
/// keyboard instead, so its terminal, docked or off screen (CHAT-034), never
/// takes it by attaching (CHAT-030).
fn host_config(focus: bool, shows_chat: bool) -> HostConfig {
    HostConfig {
        focus_on_attach: focus && !shows_chat,
        card: false,
    }
}

/// SPLIT-008: how far a pane the keyboard isn't in fades toward its background.
const UNFOCUSED_VEIL: f32 = 0.3;

/// SPLIT-003: at most this many cards from the board in the Split menu.
const SPLIT_MENU_CARDS: usize = 12;

/// The session window's content for one session.
pub struct SessionWindow {
    state: Entity<AppState>,
    pub session_id: String,
    project_id: String,
    kind: SessionKind,
    pub host: Entity<TerminalHost>,
    /// CHAT-029: a Claude session's chat, with the terminal docked in it.
    pub chat: Option<Entity<ChatView>>,
    /// MODAL-010: the loading label is decided when the window opens.
    started_live: bool,
    copied: bool,
    copied_timer: Option<Task<()>>,
    confirm: Option<StopConfirmation>,
    confirm_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl SessionWindow {
    pub fn new(
        state: Entity<AppState>,
        session_id: String,
        project_id: String,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let card = card(state.read(cx), &session_id);
        let kind = card.as_ref().and_then(|c| c.node.kind).unwrap_or(SessionKind::Claude);
        // CHAT-029: a Claude card shows its chat, and a shell card its terminal.
        let shows_chat = crate::chat::shows_chat(&state.read(cx).nodus, &project_id, kind);
        let host = cx.new(|cx| {
            let mut host = TerminalHost::new(
                session_id.clone(),
                project_id.clone(),
                kind,
                host_config(focus, shows_chat),
                window,
                cx,
            );
            host.set_enabled(true, cx);
            host
        });
        let subscriptions = vec![
            cx.subscribe(&host, |_, _, _: &HostEvent, cx| cx.notify()),
            cx.observe(&state, |_, _, cx| cx.notify()),
        ];
        let chat = shows_chat.then(|| {
            let (state, session_id, project_id, host) =
                (state.clone(), session_id.clone(), project_id.clone(), host.clone());
            cx.new(|cx| {
                let chat = ChatView::new(state, session_id, project_id, host, false, window, cx);
                if focus {
                    chat.focus_composer(window, cx);
                }
                chat
            })
        });
        Self {
            state,
            session_id,
            project_id,
            kind,
            host,
            chat,
            started_live: card.is_some_and(|c| c.live),
            copied: false,
            copied_timer: None,
            confirm: None,
            confirm_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Whether Stop's confirm is up (MODAL-022).
    pub fn asking(&self) -> bool {
        self.confirm.is_some()
    }

    fn shell(&self) -> bool {
        self.kind == SessionKind::Terminal
    }

    /// Resume / Restart / Try again: reattach, which resumes (MODAL-020).
    fn resume(&mut self, cx: &mut Context<'_, Self>) {
        self.started_live = false;
        self.host.update(cx, TerminalHost::reattach);
        // CHAT-029: the terminal attaches where it's drawn, so it docks.
        if let Some(chat) = &self.chat {
            chat.update(cx, |c, cx| c.set_dock(true, cx));
        }
        cx.notify();
    }

    /// MODAL-019: what's said waits at the prompt; a session that isn't
    /// running resumes to take it.
    pub fn type_in(&mut self, text: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        // CHAT-030: into the chat's composer.
        if let Some(chat) = &self.chat {
            chat.update(cx, |c, cx| c.insert_text(text, window, cx));
            return;
        }
        let card = card(self.state.read(cx), &self.session_id);
        let live = card.as_ref().is_some_and(|c| c.live);
        self.host.read(cx).type_in(text, !live);
        let loading = self.host.read(cx).is_loading();
        if !live && !loading {
            self.resume(cx);
        }
        self.host.update(cx, |h, cx| h.focus_terminal(window, cx));
    }

    fn copy_id(&mut self, cx: &mut Context<'_, Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.session_id.clone()));
        self.copied = true;
        self.copied_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// MODAL-022: between turns at once, else after asking.
    fn stop(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(card) = card(self.state.read(cx), &self.session_id) else {
            return;
        };
        match nodus_core::stop_confirmation(std::slice::from_ref(&card), |c| card_title(Some(c))) {
            None => actions::stop_sessions(&self.state, vec![self.session_id.clone()], cx),
            Some(ask) => {
                self.confirm = Some(ask);
                window.focus(&self.confirm_focus, cx);
                cx.notify();
            }
        }
    }

    fn resolve_stop(&mut self, ok: bool, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.confirm = None;
        if ok {
            actions::stop_sessions(&self.state, vec![self.session_id.clone()], cx);
        }
        // CHAT-030: back to a chat's composer, not its terminal off screen.
        match &self.chat {
            Some(chat) => chat.update(cx, |c, cx| c.focus_composer(window, cx)),
            None => self.host.update(cx, |h, cx| h.focus_terminal(window, cx)),
        }
        cx.notify();
    }

    /// MODAL-026: archived, and its pane closes (the window with its last, SPLIT-006).
    fn archive(&mut self, cx: &mut Context<'_, Self>) {
        // 29 USAGE-065.
        self.state.read(cx).used(Feature::SessionArchive, Via::Window, None);
        actions::patch_cards(
            &self.state,
            vec![nodus_domain::NodePatch {
                session_id: self.session_id.clone(),
                archived: Some(true),
                ..Default::default()
            }],
            cx,
        );
        actions::close_pane(&self.state, &self.session_id, cx);
    }

    /// MODAL-025: its pane closes and the card goes, stopping its shell.
    fn remove(&mut self, cx: &mut Context<'_, Self>) {
        actions::close_pane(&self.state, &self.session_id, cx);
        actions::remove_card(&self.state, &self.session_id, cx);
    }

    /// Which of the window's rounded corners this pane has.
    fn outer_corners(&self, cx: &App) -> [bool; 4] {
        let panes = &self.state.read(cx).session_window;
        let index = panes.ids().iter().position(|id| *id == self.session_id).unwrap_or(0);
        super::panes::outer_corners(panes.len().max(1), index)
    }

    fn header(&mut self, card: Option<&SessionCard>, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let t = theme::tokens(cx);
        let shell = self.shell();
        let status = card.map_or(SessionStatus::Done, |c| c.status);
        let label = status_label(card);
        let live = card.is_some_and(|c| c.live);
        let phase = self.host.read(cx).phase.phase.clone();
        let can_resume = !live && phase != Phase::Loading;
        let can_stop = card.is_some_and(|c| !nodus_core::stoppable(std::slice::from_ref(c)).is_empty());
        let repo_path = self.state.read(cx).board.as_ref().map(|b| b.project.repo_path.clone());
        let branch = card.and_then(|c| c.meta.as_ref()).and_then(|m| m.git_branch.clone());
        // A view's brain, or a doc's Claude (DOC-083), goes with what it's for.
        let view_of =
            card.is_some_and(|c| c.node.view_of.as_deref().is_some_and(|v| !v.is_empty()) || c.node.doc_of().is_some());
        // SPLIT-008: whether the keyboard is in this pane.
        let focused = !self.unfocused(cx);
        let rounded = self.outer_corners(cx);
        let label_color = match status {
            SessionStatus::Working if !shell => t.status_working,
            SessionStatus::Waiting if !shell => t.status_waiting,
            _ => t.text_secondary,
        };
        let this = cx.entity();

        let status_el = div()
            .id("term-status")
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_none()
            .tooltip(native_tooltip(label.into()))
            .map(|d| {
                if shell {
                    d.child(term_icon(
                        TermIcon::SquareTerminal,
                        14.,
                        2.,
                        if live { t.text_secondary } else { t.text_tertiary },
                    ))
                } else {
                    d.child(status_dot("term-status-dot", status))
                }
            })
            .child(
                div()
                    .text_size(TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(label_color)
                    .child(label),
            );

        let id_hover = window.use_keyed_state("term-id-hover", cx, |_, _| false);
        let id_hovered = *id_hover.read(cx);
        let sub = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .mt(px(1.))
            .text_size(TEXT_XS)
            .line_height(relative(1.4))
            .text_color(t.text_tertiary)
            .min_w_0()
            // A server project's folder is on its server: no path here (SRV-163).
            .when_some(repo_path.filter(|p| shell && !p.is_empty()), |d, path| {
                d.child(
                    div()
                        .id("term-cwd")
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .min_w_0()
                        .font_family(fonts::mono())
                        .cursor_text()
                        .tooltip(native_tooltip(path.clone().into()))
                        .child(term_icon(TermIcon::Folder, 12., 2., t.text_tertiary))
                        // `.term-cwd.selectable`.
                        .child(div().truncate().child(crate::components::selectable::selectable_text(
                            "term-cwd-text",
                            tilde_path(&path),
                        ))),
                )
            })
            .when_some(branch, |d, branch| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .max_w(px(280.))
                        .overflow_hidden()
                        .font_family(fonts::mono())
                        .child(term_icon(TermIcon::GitBranch, 12., 2., t.text_tertiary))
                        .child(div().truncate().child(branch)),
                )
            })
            .when(!shell, |d| {
                let copied = self.copied;
                let id_hover = id_hover.clone();
                d.child(
                    div()
                        .id("term-id")
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .px(px(4.))
                        .mx(px(-4.))
                        .rounded(px(4.))
                        .font_family(fonts::mono())
                        .text_size(TEXT_XS)
                        .when(id_hovered, |d| d.bg(t.bg_hover).text_color(t.text_secondary))
                        .on_hover(move |h, _, cx| {
                            id_hover.update(cx, |v, cx| {
                                *v = *h;
                                cx.notify();
                            });
                        })
                        .tooltip(native_tooltip("Copy session ID".into()))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_id(cx)))
                        .map(|d| {
                            if copied {
                                d.child(icon(
                                    Icon::Check,
                                    11.,
                                    2.,
                                    if id_hovered { t.text_secondary } else { t.text_tertiary },
                                ))
                                .child("Copied")
                            } else {
                                d.child(SharedString::from(self.session_id.chars().take(8).collect::<String>()))
                            }
                        }),
                )
            })
            .when(!shell && card.is_some(), |d| {
                d.child(usage_stats(
                    &format!("term-usage-{}", self.session_id),
                    card.and_then(|c| c.usage.as_ref()),
                    live,
                    window,
                    cx,
                ))
            });

        let heading = div()
            .flex()
            .flex_col()
            .justify_center()
            .min_w_0()
            .flex_1()
            .child(
                div()
                    .font_family(fonts::DISPLAY)
                    .text_size(TEXT_MD)
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(!focused, |d| d.text_color(t.text_secondary))
                    .truncate()
                    .child(card_title(card)),
            )
            .child(sub);

        let actions_el = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_none()
            .when(!shell && self.chat.is_none(), |d| {
                // MODAL-019, VOICE-041: the mic; what's said is typed in at
                // the session's prompt (resuming it if it's stopped), not sent.
                // A chat's mic is in its composer (CHAT-030).
                let typing_into = this.clone();
                let handle = window.window_handle();
                let on_text: crate::voice::OnText = Rc::new(move |text: String, cx: &mut App| {
                    let view = typing_into.clone();
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |w, cx| w.type_in(&text, window, cx));
                    });
                });
                d.child(crate::voice::session_mic(
                    SharedString::from(format!("term-mic-{}", self.session_id)),
                    crate::voice::SessionMicProps {
                        project_id: self.project_id.clone(),
                        variant: crate::voice::MicVariant::Window,
                        scale: 1.,
                        own_field: None,
                        on_text,
                    },
                    window,
                    cx,
                ))
            })
            .when(can_resume, |d| {
                let resume = this.clone();
                if shell {
                    d.child(
                        button("term-restart")
                            .tooltip("Start a new shell in the project folder")
                            .child(term_icon(TermIcon::RotateCcw, 13., 2., t.text_primary))
                            .child("Restart")
                            .on_click(move |_, _, cx| resume.update(cx, Self::resume)),
                    )
                } else {
                    d.child(
                        button("term-resume")
                            .child(term_icon(TermIcon::Play, 13., 2., t.text_primary))
                            .child("Resume")
                            .on_click(move |_, _, cx| resume.update(cx, Self::resume)),
                    )
                }
            })
            .when(can_stop, |d| {
                let stop = this.clone();
                d.child(
                    button("term-stop")
                        .tooltip("Stop the session. The card stays, and Resume picks it up.")
                        .child(term_icon(TermIcon::Square, 12., 2.4, t.text_primary))
                        .child("Stop")
                        .on_click(move |_, window, cx| stop.update(cx, |w, cx| w.stop(window, cx))),
                )
            })
            .map(|d| {
                if shell {
                    let remove = this.clone();
                    d.child(
                        button("term-remove")
                            .icon(Icon::Trash2, 13., 2.)
                            .label("Remove")
                            .tooltip("Stop the shell and remove this terminal from the board")
                            .on_click(move |_, _, cx| remove.update(cx, Self::remove)),
                    )
                } else if view_of {
                    // A view's brain goes with its view, never to the archive.
                    d
                } else {
                    let archive = this.clone();
                    d.child(
                        button("term-archive")
                            .icon(Icon::Archive, 13., 2.)
                            .label("Archive")
                            .tooltip("Stop and move to the archive")
                            .on_click(move |_, _, cx| archive.update(cx, Self::archive)),
                    )
                }
            })
            .children(pane_buttons(
                &self.state,
                &self.session_id,
                close_tooltip(Platform::CURRENT, shell),
                window,
                cx,
            ));

        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .flex_none()
            .h(px(48.))
            .pl(px(16.))
            .pr(px(10.))
            .bg(t.bg_elevated)
            // The panel clips square, so the window's corners are rounded here.
            .when(rounded[0], |d| d.rounded_tl(RADIUS_XL))
            .when(rounded[1], |d| d.rounded_tr(RADIUS_XL))
            .border_b(px(0.5))
            .border_color(t.separator)
            .child(status_el)
            .child(heading)
            .child(actions_el)
            .into_any_element()
    }

    /// SPLIT-008: another pane has the keyboard.
    fn unfocused(&self, cx: &App) -> bool {
        let panes = &self.state.read(cx).session_window;
        panes.len() > 1 && panes.focused() != Some(self.session_id.as_str())
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        // SPLIT-008: the panes the keyboard isn't in fade toward their
        // background, under a veil that takes no presses.
        let dim = self.unfocused(cx);
        let rounded = self.outer_corners(cx);
        let veil = move |bg: gpui::Rgba| {
            div()
                .absolute()
                .inset_0()
                .bg(gpui::Rgba {
                    a: UNFOCUSED_VEIL,
                    ..bg
                })
                .when(rounded[3], |d| d.rounded_bl(RADIUS_XL))
                .when(rounded[2], |d| d.rounded_br(RADIUS_XL))
        };
        if let Some(chat) = &self.chat {
            let t = theme::tokens(cx);
            return div()
                .id("chat-body")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(chat.clone())
                .when(dim, |d| d.child(veil(t.bg_elevated)))
                .into_any_element();
        }
        let shell = self.shell();
        let phase = self.host.read(cx).phase.clone();
        let this = cx.entity();
        let host = self.host.clone();
        div()
            .id("term-body")
            .relative()
            .flex_1()
            .min_h_0()
            .pt(px(12.))
            .pr(px(6.))
            .pb(px(10.))
            .pl(px(14.))
            .bg(rgb(TERM_BG))
            .when(rounded[3], |d| d.rounded_bl(RADIUS_XL))
            .when(rounded[2], |d| d.rounded_br(RADIUS_XL))
            // MODAL-008: a press anywhere in the body, padding too, focuses the terminal.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                host.update(cx, |h, cx| h.focus_terminal(window, cx));
            })
            .child(div().relative().size_full().child(self.host.clone()))
            .when(dim, |d| d.child(veil(gpui::Rgba::from(rgb(TERM_BG)))))
            .when(phase.phase == Phase::Loading, |d| {
                d.child(loading_pill(
                    ("term-loading", self.host.entity_id().as_u64() as usize),
                    loading_label(shell, self.started_live),
                    window,
                    cx,
                ))
            })
            .when(phase.phase == Phase::Error, |d| {
                let title = if shell {
                    "Couldn’t start the shell"
                } else {
                    "Couldn’t start Claude"
                };
                d.child(error_overlay(
                    "term-error",
                    title,
                    phase.error.as_deref(),
                    Rc::new(move |_, cx| this.update(cx, Self::resume)),
                ))
            })
            .into_any_element()
    }
}

/// When a card was last active, for the Split menu's order.
fn recency(card: &SessionCard) -> f64 {
    card.meta
        .as_ref()
        .map_or(card.node.created_at, |m| m.updated_at.max(card.node.created_at))
}

/// SPLIT-006, SPLIT-013: a pane's own buttons, for a session's pane and a
/// doc's (DOC-036): close this pane while there are others; and in the top
/// right pane, Split while there's room, and close the window (`alone`
/// the tooltip while it shows this pane only).
pub(crate) fn pane_buttons(
    state: &Entity<AppState>,
    pane_id: &str,
    alone: String,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let t = theme::tokens(cx);
    let (count, index, room) = {
        let panes = &state.read(cx).session_window;
        let index = panes.ids().iter().position(|id| id == pane_id).unwrap_or(0);
        (panes.len().max(1), index, panes.has_room())
    };
    let corner = index == super::panes::corner_pane(count);
    let mut out = Vec::new();
    if count > 1 {
        let (state, id) = (state.clone(), pane_id.to_owned());
        out.push(
            button("term-close-pane")
                .ghost()
                .square()
                .icon(Icon::Minimize2, 14., 2.)
                .tooltip(close_pane_tooltip(Platform::CURRENT))
                .on_click(move |_, _, cx| actions::close_pane(&state, &id, cx))
                .into_any_element(),
        );
    }
    if corner && room {
        let (state, beside) = (state.clone(), pane_id.to_owned());
        let bounds = window.use_keyed_state("term-split-bounds", cx, |_, _| gpui::Bounds::default());
        let measured = bounds.clone();
        out.push(
            div()
                .relative()
                .flex_none()
                .child(
                    button("term-split")
                        .ghost()
                        .square()
                        .icon(Icon::Columns2, 15., 2.)
                        .tooltip("Open something beside it")
                        .on_press(move |_, cx| {
                            let at = *bounds.read(cx);
                            split_menu(&state, &beside, at, cx);
                        }),
                )
                .child(
                    gpui::canvas(move |b, _, cx| measured.update(cx, |s, _| *s = b), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
                .into_any_element(),
        );
    }
    if corner {
        let state = state.clone();
        let tooltip = if count > 1 {
            "Close the window. Every session keeps running.".to_owned()
        } else {
            alone
        };
        out.push(div().w(px(1.)).h(px(18.)).mx(px(2.)).bg(t.separator).into_any_element());
        out.push(
            button("term-close")
                .ghost()
                .square()
                .icon(Icon::X, 16., 2.)
                .tooltip(tooltip)
                .on_click(move |_, _, cx| actions::close_terminal(&state, cx))
                .into_any_element(),
        );
    }
    out
}

/// What the Split menu offers from the board besides new sessions: a card
/// (not a run or a view's brain, which the board doesn't show) or a doc
/// (DOC-036), not on show already.
#[derive(Debug, Clone, PartialEq)]
pub enum SplitPick {
    Card { id: String, title: String, shell: bool },
    Doc { id: String, title: String },
}

/// SPLIT-003, DOC-036: what's on the board to show beside the panes, at
/// most [`SPLIT_MENU_CARDS`], most recent first: cards by when they were
/// last active, docs, titled by their titles, by when their files were
/// last edited.
pub fn split_picks(
    cards: &[SessionCard],
    docs: &[nodus_domain::BoardDoc],
    read: &HashMap<String, Rc<ReadDoc>>,
    shown: impl Fn(&str) -> bool,
) -> Vec<SplitPick> {
    let mut picks: Vec<(f64, SplitPick)> = cards
        .iter()
        .filter(|c| !c.node.archived && c.node.run_of.is_none() && c.node.view_of.is_none())
        // DOC-083: a doc's Claude opens from its doc.
        .filter(|c| c.node.doc_of().is_none())
        .filter(|c| !shown(&c.node.session_id))
        .map(|c| {
            let pick = SplitPick::Card {
                id: c.node.session_id.clone(),
                title: card_title(Some(c)),
                shell: c.node.kind == Some(SessionKind::Terminal),
            };
            (recency(c), pick)
        })
        .collect();
    for doc in docs {
        if shown(&super::panes::doc_pane(&doc.id)) {
            continue;
        }
        let read = read.get(&doc.id);
        let title = read.map_or_else(|| nodus_domain::file_stem(&doc.path), |r| r.face.title.clone());
        let at = read.map_or(doc.created_at, |r| r.file.mtime.max(doc.created_at));
        picks.push((
            at,
            SplitPick::Doc {
                id: doc.id.clone(),
                title,
            },
        ));
    }
    picks.sort_by(|a, b| b.0.total_cmp(&a.0));
    picks.into_iter().take(SPLIT_MENU_CARDS).map(|(_, p)| p).collect()
}

/// SPLIT-003: the Split menu: a new terminal or session, or a card or doc
/// on the board, to show beside the pane `beside`.
fn split_menu(state: &Entity<AppState>, beside: &str, at: gpui::Bounds<gpui::Pixels>, cx: &mut App) {
    let Some(shell) = crate::shell::window::main_shell(cx) else {
        return;
    };
    let (menus, board) = {
        let shell = shell.read(cx);
        (shell.menus.clone(), shell.board().cloned())
    };
    let mut items = Vec::new();
    if let Some(board) = board {
        for (label, icon, hint, kind) in [
            ("New terminal", Icon::SquareTerminal, "⌘T", SessionKind::Terminal),
            ("New session", Icon::Plus, "⌘N", SessionKind::Claude),
        ] {
            let (board, beside) = (board.downgrade(), beside.to_owned());
            items.push(
                MenuItem::item(label, icon, move |_, cx| {
                    if let Some(board) = board.upgrade() {
                        board.update(cx, |b, cx| b.create_session_beside(&beside, kind, Via::Menu, cx));
                    }
                })
                .hint(keys(hint)),
            );
        }
    }
    let picks = {
        let s = state.read(cx);
        s.board.as_ref().map_or_else(Vec::new, |b| {
            split_picks(&b.cards, &b.docs, &s.docs.read, |id| s.session_window.contains(id))
        })
    };
    if !picks.is_empty() && !items.is_empty() {
        items.push(MenuItem::Separator);
    }
    for pick in picks {
        let state = state.clone();
        items.push(match pick {
            SplitPick::Card { id, title, shell } => {
                let icon = if shell { Icon::SquareTerminal } else { Icon::Sparkles };
                MenuItem::item(title, icon, move |_, cx| {
                    state.update(cx, |s, cx| s.split(Via::Window, |s, cx| s.open_beside(&id, cx), cx));
                })
            }
            SplitPick::Doc { id, title } => MenuItem::item(title, Icon::FileText, move |_, cx| {
                state.update(cx, |s, cx| s.split(Via::Window, |s, cx| s.open_doc_window(&id, cx), cx));
            }),
        });
    }
    let mut menu = Menu::at(below_right(at), items);
    menu.align_right = true;
    menu.anchor = Some(at);
    menus.update(cx, |m, cx| m.open(menu, cx));
}

impl Render for SessionWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // CHAT-029: a server too old to read the chat out (SRV-166) turns
        // out so once its chat asks; the terminal is the body then.
        if self.chat.is_some() && !crate::chat::shows_chat(&self.state.read(cx).nodus, &self.project_id, self.kind) {
            self.chat = None;
            self.host.update(cx, |h, cx| h.set_enabled(true, cx));
        }
        let card = card(self.state.read(cx), &self.session_id);
        let header = self.header(card.as_ref(), window, cx);
        let body = self.body(window, cx);
        // The pane fills its place in the window (SPLIT-010).
        let content = div()
            .id(SharedString::from(format!("term-pane-{}", self.session_id)))
            .flex()
            .flex_col()
            .size_full()
            .line_height(relative(1.4))
            .child(header)
            .child(body);
        let mut out = vec![content.into_any_element()];
        if let Some(ask) = self.confirm.clone() {
            let this = cx.entity();
            let resolve: super::confirm::Resolve =
                Rc::new(move |ok, window, cx| this.update(cx, |w, cx| w.resolve_stop(ok, window, cx)));
            out.push(confirm_dialog(
                "term-stop-confirm",
                &ask,
                &self.confirm_focus,
                &resolve,
                window,
                cx,
            ));
        }
        let _ = &self.project_id;
        div().size_full().children(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, kind: Option<SessionKind>, updated: f64) -> SessionCard {
        let node = serde_json::json!({
            "sessionId": id, "x": 0, "y": 0, "archived": false, "createdAt": 1.0,
            "title": format!("Card {id}"), "kind": kind,
        });
        SessionCard {
            node: serde_json::from_value(node).unwrap(),
            meta: Some(nodus_domain::SessionMeta {
                session_id: id.into(),
                title: String::new(),
                first_prompt: None,
                last_prompt: None,
                last_assistant_text: None,
                git_branch: None,
                message_count: 1,
                created_at: 1.0,
                updated_at: updated,
                transcript_path: String::new(),
                steps: Vec::new(),
            }),
            status: SessionStatus::Done,
            live: false,
            agents: None,
            agent_count: None,
            edited_files: None,
            usage: None,
            servers: Vec::new(),
        }
    }

    #[test]
    fn split_003_doc_036_the_split_menu_lists_docs_among_the_cards() {
        let cards = vec![
            card("s1", None, 100.0),
            card("t1", Some(SessionKind::Terminal), 300.0),
            card("shown", None, 900.0),
        ];
        let doc = |id: &str, path: &str| -> nodus_domain::BoardDoc {
            serde_json::from_value(serde_json::json!({ "id": id, "path": path, "x": 0, "y": 0, "createdAt": 50.0 }))
                .unwrap()
        };
        let docs = vec![
            doc("d1", "docs/plan.md"),
            doc("d2", "docs/intent.md"),
            doc("d3", "x.md"),
        ];
        let file = nodus_domain::DocFile {
            text: "# Saved searches\n".into(),
            mtime: 200.0,
            exists: true,
            ..Default::default()
        };
        let read = HashMap::from([(
            "d1".to_owned(),
            Rc::new(ReadDoc {
                face: nodus_domain::DocFace::read("docs/plan.md", &file),
                file,
            }),
        )]);
        let picks = split_picks(&cards, &docs, &read, |id| id == "shown" || id == "doc:d3");
        assert_eq!(
            picks,
            vec![
                SplitPick::Card {
                    id: "t1".into(),
                    title: "Card t1".into(),
                    shell: true
                },
                SplitPick::Doc {
                    id: "d1".into(),
                    title: "Saved searches".into()
                },
                SplitPick::Card {
                    id: "s1".into(),
                    title: "Card s1".into(),
                    shell: false
                },
                SplitPick::Doc {
                    id: "d2".into(),
                    title: "intent".into()
                },
            ],
            "by when each was last active or edited; what's on show left out"
        );
    }

    #[test]
    fn modal_007_chat_030_only_a_terminal_on_show_takes_the_keyboard_as_it_attaches() {
        // A session shown as its terminal: the focused pane's takes it, the others' don't.
        assert!(host_config(true, false).focus_on_attach);
        assert!(!host_config(false, false).focus_on_attach);
        // A chat's composer keeps it while its terminal attaches off screen or docked.
        assert!(!host_config(true, true).focus_on_attach);
        assert!(!host_config(false, true).focus_on_attach);
        assert!(!host_config(true, true).card);
    }

    #[test]
    fn modal_009_modal_010_loading_labels() {
        assert_eq!(loading_label(true, true), "Starting shell…");
        assert_eq!(loading_label(false, true), "Starting Claude…");
        assert_eq!(loading_label(false, false), "Resuming session…");
    }

    #[test]
    fn modal_027_close_tooltips() {
        assert_eq!(
            close_tooltip(Platform::Mac, false),
            "Close (⌘W). The session keeps running."
        );
        assert_eq!(
            close_tooltip(Platform::Windows, true),
            "Close (Ctrl+Shift+W). The shell keeps running."
        );
    }
}
