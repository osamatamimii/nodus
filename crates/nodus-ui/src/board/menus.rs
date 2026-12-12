//! The board's context menus (spec 09 § Context menus; BOARD-172…BOARD-177,
//! BOARD-128): pane, card, terminal card, frame, note, note pad, view and
//! shape, with 0.9.4's items, hints and enable rules, and the group and frame
//! items every thing has (spec 17).

use std::rc::Rc;

use gpui::{Context, IntoElement, Pixels, Point as GPoint, WeakEntity};
use nodus_domain::{FolderColor, SessionCard, SessionKind};

use super::canvas::BoardCanvas;
use super::layout::{card_size, is_expanded, is_terminal, section_at, section_views, split_notes};
use super::scene::NodeKind;
use crate::components::color_swatches::color_swatches;
use crate::components::context_menu::MenuItem;
use crate::components::icon::Icon;
use crate::platform::keys;
use crate::usage::Via;

/// An item that runs a board command; what it changes is one step ⌘Z
/// takes back (BOARD-191).
fn item(
    canvas: &WeakEntity<BoardCanvas>,
    label: impl Into<gpui::SharedString>,
    icon: Icon,
    run: impl Fn(&mut BoardCanvas, &mut Context<'_, BoardCanvas>) + 'static,
) -> MenuItem {
    let canvas = canvas.clone();
    MenuItem::item(label, icon, move |_, cx| {
        if let Some(canvas) = canvas.upgrade() {
            canvas.update(cx, |c, cx| c.recorded(cx, |c, cx| run(c, cx)));
        }
    })
}

/// CARD-054, CARD-058: `Started by <login>` and `Claude account: <label>`,
/// lines that do nothing, at the bottom of a server card's menu.
fn started_by(card: &SessionCard) -> Option<Vec<MenuItem>> {
    use crate::board::cards::present;
    let lines: Vec<MenuItem> = [present::started_by(card), present::claude_account(card)]
        .into_iter()
        .flatten()
        .map(|label| MenuItem::Item {
            label: label.into(),
            icon: None,
            hint: None,
            danger: false,
            disabled: true,
            on_select: Rc::new(|_, _| {}),
        })
        .collect();
    (!lines.is_empty()).then_some(lines)
}

/// CARD-056: Open preview, while something listens on the card's port.
fn open_preview(card: &SessionCard, server_host: Option<&str>) -> Option<MenuItem> {
    let url = crate::board::cards::present::preview_url(card, server_host)?;
    Some(MenuItem::item("Open preview", Icon::Globe, move |_, _| {
        nodus_platform::shell::open_external(&url);
    }))
}

fn disabled(mut item: MenuItem, off: bool) -> MenuItem {
    if let MenuItem::Item { disabled, .. } = &mut item {
        *disabled = off;
    }
    item
}

/// The colour swatches row (`ColorSwatches`): picking closes the menu, then recolours.
fn swatches(
    canvas: &WeakEntity<BoardCanvas>,
    value: FolderColor,
    pick: impl Fn(&mut BoardCanvas, FolderColor, &mut Context<'_, BoardCanvas>) + 'static,
) -> MenuItem {
    let canvas = canvas.clone();
    let pick = Rc::new(pick);
    MenuItem::Custom(Rc::new(move |window, cx| {
        let canvas = canvas.clone();
        let pick = pick.clone();
        let on_pick: crate::components::ColorHandler = Rc::new(move |color, _, cx| {
            if let Some(canvas) = canvas.upgrade() {
                canvas.update(cx, |c, cx| {
                    c.close_menu(cx);
                    c.recorded(cx, |c, cx| pick(c, color, cx));
                });
            }
        });
        color_swatches(value, &on_pick, window, cx).into_any_element()
    }))
}

impl BoardCanvas {
    /// BOARD-173: right-click on the pane (or inside a frame).
    pub(crate) fn pane_menu(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        if self.link_menu(at, cx) {
            return;
        }
        let p = self.to_flow(at);
        let in_archive = self.in_dock(p);
        let in_section = self.in_section(p);
        let on_server = self.on_server(cx);
        let me = cx.entity().downgrade();
        let mut items = vec![
            disabled(
                item(&me, "New session here", Icon::Plus, move |c, cx| {
                    c.create_session_centred(p, SessionKind::Claude, Via::Menu, cx);
                })
                .hint("N"),
                in_archive,
            ),
            disabled(
                item(&me, "New terminal here", Icon::SquareTerminal, move |c, cx| {
                    c.create_session_centred(p, SessionKind::Terminal, Via::Menu, cx);
                })
                .hint("T"),
                in_archive,
            ),
            disabled(
                item(&me, "New frame here", Icon::Frame, move |c, cx| {
                    c.create_section_at(p, Via::Menu, cx);
                }),
                in_archive || in_section,
            ),
            disabled(
                item(&me, "New note here", Icon::StickyNote, move |c, cx| {
                    c.create_note_at(p, Via::Menu, cx);
                }),
                in_archive,
            ),
            disabled(
                // BOARD-144: the New view dialog (spec 04), centred at p.
                item(&me, "New view here…", Icon::LayoutDashboard, move |c, cx| {
                    c.open_view_dialog(Some(p), Via::Menu, cx);
                }),
                in_archive,
            ),
            disabled(
                // SCHED-048: a new automation, its tile at p.
                item(&me, "New automation here…", Icon::Clock, move |c, cx| {
                    c.new_automation(Some(p), cx);
                }),
                in_archive || self.read_only(),
            ),
            disabled(
                // GOAL-013: a new goal, its tile at p.
                item(&me, "New goal here…", Icon::Target, move |c, cx| {
                    c.open_goal_dialog(Some(p), None, Via::Menu, cx);
                }),
                in_archive || self.read_only(),
            ),
            disabled(
                // RAIL-011, RAIL-161: a new rail, its top-left at p.
                item(&me, "New rail here", Icon::TrainTrack, move |c, cx| {
                    c.new_rail(Some(p), Via::Menu, cx);
                }),
                in_archive || self.rails_locked(),
            ),
        ];
        if !self.rails_off {
            // TICKET-035, RAIL-161: a ticket made here, loose, through its
            // card; on a server's board while it says it has rails.
            items.push(disabled(
                item(&me, "New ticket here…", Icon::Ticket, move |c, cx| {
                    c.new_ticket_here(p, cx);
                }),
                in_archive || self.read_only(),
            ));
        }
        if !on_server {
            // DOC-061: the New doc dialog, the card's top left at p. Docs
            // aren't on a server's board yet (DOC-006).
            items.push(disabled(
                item(&me, "New doc here…", Icon::FileText, move |c, cx| {
                    c.open_doc_dialog(Some(p), Via::Menu, cx);
                }),
                in_archive || self.read_only(),
            ));
        }
        items.extend([
            MenuItem::Separator,
            item(
                &me,
                "Select all active",
                Icon::SquareDashed,
                BoardCanvas::select_all_active,
            )
            .hint(keys("⌘A")),
            item(&me, "Zoom to fit", Icon::Maximize, |c, cx| c.fit_active(320.0, cx)).hint(keys("⇧1")),
            // BOARD-177: every drawn node, padding 0.12, up to zoom 2.
            item(&me, "Show everything", Icon::Maximize, |c, cx| {
                c.fit_nodes(None, 0.12, 2.0, 320.0, cx);
            }),
        ]);
        self.open_menu(at, items, cx);
    }

    /// BOARD-174: right-click on a node.
    pub(crate) fn node_menu(&mut self, id: &str, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        // Links run over the nodes, so one there takes the right-click.
        if self.link_menu(at, cx) {
            return;
        }
        let Some(node) = self.node(id).cloned() else { return };
        let Some(board) = self.board.clone() else { return };
        let me = cx.entity().downgrade();
        let host = self.server_host(cx);
        let host = host.as_deref();
        let items = match &node.kind {
            NodeKind::Pad | NodeKind::Note { index: None } => {
                vec![item(&me, "New note", Icon::StickyNote, |c, cx| {
                    c.note_beside_pad(Via::Menu, cx);
                })]
            }
            NodeKind::Note { index: Some(i) } => self.note_menu(&board.notes[*i], &me),
            NodeKind::View { index } => self.view_menu_items(&board.views[*index], &me),
            NodeKind::Section { index, .. } => self.section_menu(*index, &me),
            NodeKind::Card { index, stack, .. } => {
                let card = &board.cards[*index];
                if is_terminal(card) {
                    self.terminal_menu(card, &me, host)
                } else {
                    let stickers = split_notes(&board.notes, &board.cards)
                        .1
                        .into_iter()
                        .find(|(sid, _)| sid == id && !card.node.archived)
                        .map(|(_, notes)| notes.iter().map(|n| n.id.clone()).collect())
                        .unwrap_or_default();
                    let _ = stack;
                    self.card_menu(card, stickers, &me, host)
                }
            }
            NodeKind::Shape { index } => self.shape_menu(&board.shapes[*index], &me),
            NodeKind::Tile { index } => self.tile_menu(&board.tiles[*index], &me),
            NodeKind::Goal { index } => self.goal_menu(&board.goals[*index], &me),
            // CONS-056…CONS-058: a consultant's menu; a read-only board's has none.
            NodeKind::Consultant { index } => {
                let items = self.consultant_menu(&board.consultants[*index], &me);
                if items.is_empty() {
                    return;
                }
                items
            }
            NodeKind::Doc { index } => self.doc_menu(&board.docs[*index], &board.project.repo_path, &me),
            // RAIL-030: a rail's menu; a read-only board's has none.
            NodeKind::Rail { index } => {
                let items = self.rail_menu(&board.rails[*index], &me);
                if items.is_empty() {
                    return;
                }
                items
            }
            // TICKET-031: a loose ticket's menu is a ticket's (TICKET-022).
            NodeKind::Ticket { index } => {
                self.rails.hover = None;
                let items = self.ticket_menu(&board.tickets[*index], &me);
                if items.is_empty() {
                    return;
                }
                items
            }
            NodeKind::Archive { .. } => return,
        };
        self.open_menu(at, items, cx);
    }

    /// SHAPE-022: a shape's menu (the selection's, when it's in one).
    fn shape_menu(&self, shape: &nodus_domain::BoardShape, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let sel = self.selected_shapes();
        let ids = if sel.contains(&shape.id) && sel.len() > 1 {
            sel
        } else {
            vec![shape.id.clone()]
        };
        let delete_label = if ids.len() > 1 {
            format!("Delete {} shapes", ids.len())
        } else {
            "Delete".to_owned()
        };
        let mut items = Vec::new();
        if shape.kind.has_text() {
            let edit = shape.id.clone();
            items.push(
                item(me, "Edit text", Icon::PencilLine, move |c, cx| {
                    c.set_renaming(Some(edit.clone()), cx);
                })
                .hint(keys("↩")),
            );
            items.push(MenuItem::Separator);
        }
        items.extend(self.thing_items(&shape.id, me));
        items.push(MenuItem::Separator);
        items.push(
            item(me, delete_label, Icon::Trash2, move |c, cx| c.delete_shapes(&ids, cx))
                .hint(keys("⌫"))
                .danger(),
        );
        items
    }

    /// GROUP-020, FRAME-027: what every thing's menu offers for the
    /// selection it's in (or it and what's glued to it): glue it together,
    /// take its groups apart, put it in a frame.
    fn thing_items(&self, id: &str, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let sel = self.selected_things();
        let ids = if sel.iter().any(|s| s == id) && sel.len() > 1 {
            sel
        } else {
            self.with_groups(&[id.to_owned()])
        };
        let mut items = Vec::new();
        if ids.len() > 1 && self.exactly_one_group(&ids).is_none() {
            let group = ids.clone();
            items.push(
                item(me, "Group", Icon::Group, move |c, cx| {
                    c.group_things(&group, Via::Menu, cx);
                })
                .hint(keys("⌘G")),
            );
        }
        if self.any_grouped(&ids) {
            let ungroup = ids.clone();
            items.push(
                item(me, "Ungroup", Icon::Ungroup, move |c, cx| {
                    c.ungroup_things(&ungroup, Via::Menu, cx);
                })
                .hint(keys("⇧⌘G")),
            );
        }
        items.push(
            item(me, "Put in a frame", Icon::Frame, move |c, cx| {
                c.frame_things(&ids, Via::Menu, cx);
            })
            .hint(keys("⌥⌘G")),
        );
        items
    }

    /// LINK-022: a right-click on a link: its menu. False when none is there.
    pub(crate) fn link_menu(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) -> bool {
        let Some(id) = self.link_at(self.to_flow(at)) else {
            return false;
        };
        self.overlays.ink.link = Some(id.clone());
        self.overlays.ink.selected = None;
        self.clear_selection(cx);
        let me = cx.entity().downgrade();
        let (label, delete) = (id.clone(), id);
        let items = vec![
            item(&me, "Edit label", Icon::PencilLine, move |c, cx| {
                let id = label.clone();
                c.pending_link_label = Some(id);
                cx.notify();
            }),
            MenuItem::Separator,
            item(&me, "Delete link", Icon::Trash2, move |c, cx| {
                c.delete_link(&delete, cx);
            })
            .hint(keys("⌫"))
            .danger(),
        ];
        self.open_menu(at, items, cx);
        true
    }

    /// `cardOpenItems`.
    fn card_open_items(&self, card: &SessionCard, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let id = card.node.session_id.clone();
        let other = id.clone();
        if is_expanded(card) {
            vec![
                item(me, "Open in a window", Icon::AppWindowMac, move |c, cx| {
                    let id = id.clone();
                    c.state.update(cx, |s, cx| s.open_terminal(&id, cx));
                }),
                item(me, "Collapse", Icon::Minimize2, move |c, cx| {
                    c.expand_cards(std::slice::from_ref(&other), false, Via::Menu, cx);
                })
                .hint("E"),
            ]
        } else {
            vec![
                item(me, "Open", Icon::SquareTerminal, move |c, cx| {
                    let id = id.clone();
                    c.state.update(cx, |s, cx| s.open_terminal(&id, cx));
                })
                .hint(keys("↩")),
                item(me, "Expand on board", Icon::Maximize2, move |c, cx| {
                    c.expand_cards(std::slice::from_ref(&other), true, Via::Menu, cx);
                })
                .hint("E"),
            ]
        }
    }

    /// `cardSectionItems`: the group and frame items, and moving it out of
    /// the frame it's in (BOARD-094).
    fn card_section_items(&self, card: &SessionCard, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        if card.node.archived {
            return Vec::new();
        }
        let mut items = self.thing_items(&card.node.session_id, me);
        let at = nodus_board::geometry::Point {
            x: card.node.x,
            y: card.node.y,
        };
        if section_at(at, &self.groups(), card_size(card)).is_some() {
            let id = card.node.session_id.clone();
            items.push(item(me, "Move out of frame", Icon::SquareDashed, move |c, cx| {
                c.leave_section(&id, cx);
            }));
        }
        items
    }

    /// The terminal card's menu.
    fn terminal_menu(&self, card: &SessionCard, me: &WeakEntity<BoardCanvas>, host: Option<&str>) -> Vec<MenuItem> {
        let id = card.node.session_id.clone();
        let rename = id.clone();
        let mut items = self.card_open_items(card, me);
        items.extend(open_preview(card, host));
        items.push(item(me, "Rename", Icon::PencilLine, move |c, cx| {
            c.set_renaming(Some(rename.clone()), cx);
        }));
        items.extend(self.card_section_items(card, me));
        items.push(MenuItem::Separator);
        items.push(
            item(me, "Remove terminal", Icon::Trash2, move |c, cx| {
                c.remove_terminal(&id, cx);
            })
            .danger(),
        );
        if let Some(lines) = started_by(card) {
            items.push(MenuItem::Separator);
            items.extend(lines);
        }
        items
    }

    /// The card menu (BOARD-175: the whole selection minus terminals when
    /// the card is part of a multi-selection).
    fn card_menu(
        &self,
        card: &SessionCard,
        stickers: Vec<String>,
        me: &WeakEntity<BoardCanvas>,
        host: Option<&str>,
    ) -> Vec<MenuItem> {
        let Some(board) = &self.board else { return Vec::new() };
        let id = card.node.session_id.clone();
        let sel = self.selected_cards();
        let group: Vec<String> = if sel.contains(&id) && sel.len() > 1 {
            sel.into_iter()
                .filter(|s| {
                    board
                        .cards
                        .iter()
                        .find(|c| &c.node.session_id == s)
                        .is_none_or(|c| !is_terminal(c))
                })
                .collect()
        } else {
            vec![id.clone()]
        };
        let picked: Vec<SessionCard> = group
            .iter()
            .filter_map(|g| board.cards.iter().find(|c| &c.node.session_id == g).cloned())
            .collect();
        let running: Vec<String> = nodus_board::stoppable(&picked)
            .into_iter()
            .map(|c| c.node.session_id.clone())
            .collect();

        let mut items = Vec::new();
        if card.node.archived {
            let preview = id.clone();
            items.push(
                item(me, "Preview", Icon::Eye, move |c, cx| {
                    let id = preview.clone();
                    c.state.update(cx, |s, cx| s.open_preview(&id, cx));
                })
                .hint(keys("↩")),
            );
        } else {
            items.extend(self.card_open_items(card, me));
            items.extend(open_preview(card, host));
        }
        if let Some(count) = card.agent_count.filter(|n| *n > 0) {
            let agents = id.clone();
            items.push(item(me, format!("Agents ({count})"), Icon::Bot, move |c, cx| {
                let id = agents.clone();
                c.state.update(cx, |s, cx| s.open_agents(&id, None, Via::Menu, cx));
            }));
        }
        let rename = id.clone();
        items.push(item(me, "Rename", Icon::PencilLine, move |c, cx| {
            c.set_renaming(Some(rename.clone()), cx);
        }));
        // GOAL-012: a Claude session that isn't a goal's or a run can become one.
        let pursued = board.goals.iter().any(|g| g.session_id == id);
        if !card.node.archived && !pursued && card.node.run_of.is_none() && !self.read_only() {
            let (session, title) = (id.clone(), crate::board::cards::present::title(card));
            items.push(item(me, "Make this a goal…", Icon::Target, move |c, cx| {
                c.open_goal_dialog(None, Some((session.clone(), title.clone())), Via::Menu, cx);
            }));
        }
        // COORD-013, COORD-054
        items.extend(self.coordinator_card_items(card, me));
        if card.node.archived {
            let restore = id.clone();
            items.push(item(me, "Restore to board", Icon::ArchiveRestore, move |c, cx| {
                c.restore_card(&restore, cx);
            }));
        } else {
            let label = if group.len() > 1 {
                format!("Archive {} sessions", group.len())
            } else {
                "Archive".to_owned()
            };
            let ids = group.clone();
            items.push(
                item(me, label, Icon::Archive, move |c, cx| {
                    c.archive_cards(&ids, Via::Menu, cx);
                })
                .hint(keys("⌫")),
            );
        }
        if !running.is_empty() {
            let label = if running.len() > 1 {
                format!("Stop {} sessions", running.len())
            } else {
                "Stop session".to_owned()
            };
            items.push(item(me, label, Icon::Square, move |c, cx| c.stop_cards(&running, cx)));
        }
        let merge_label = if group.len() > 1 {
            format!("New session from {} contexts…", group.len())
        } else {
            "New session from context…".to_owned()
        };
        let merge = group.clone();
        items.push(item(me, merge_label, Icon::Sparkles, move |c, cx| {
            c.start_merge(&merge, None, cx);
        }));
        items.extend(self.card_section_items(card, me));
        if !stickers.is_empty() {
            let label = if stickers.len() > 1 {
                "Delete its notes"
            } else {
                "Delete its note"
            };
            items.push(item(me, label, Icon::StickyNote, move |c, cx| {
                c.remove_notes(stickers.clone(), cx);
            }));
        }
        items.push(MenuItem::Separator);
        items.push(
            item(me, "Remove from board", Icon::Trash2, move |c, cx| {
                c.remove_from_board(&id, cx);
            })
            .danger(),
        );
        if let Some(lines) = started_by(card) {
            items.push(MenuItem::Separator);
            items.extend(lines);
        }
        items
    }

    /// The server a server project's board is on, by host, for its cards'
    /// previews (CARD-056).
    fn server_host(&self, cx: &gpui::App) -> Option<String> {
        let state = self.state.read(cx);
        let board = self.board.as_ref()?;
        let server_id = state
            .projects
            .iter()
            .find(|p| p.id == board.project.id)?
            .server
            .clone()?;
        let url = state.servers.iter().find(|s| s.id == server_id)?.url.clone();
        let rest = url.trim_start_matches("http://").trim_end_matches('/').to_owned();
        Some(rest.rsplit_once(':').map_or(rest.clone(), |(host, _)| host.to_owned()))
    }

    /// The frame menu.
    fn section_menu(&self, index: usize, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let Some(board) = &self.board else { return Vec::new() };
        let Some(group) = section_views(&board.sections, &board.cards).into_iter().nth(index) else {
            return Vec::new();
        };
        let id = group.section.id.clone();
        let members: Vec<String> = self
            .frame_contents(&id)
            .into_iter()
            .filter(|m| self.node(m).is_some_and(|n| n.selectable))
            .collect();
        let sessions: Vec<String> = group
            .members
            .iter()
            .filter(|&&i| !is_terminal(&board.cards[i]))
            .map(|&i| board.cards[i].node.session_id.clone())
            .collect();
        let (rename, recolor, new_session, new_terminal, remove) =
            (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
        let archive_label = if sessions.len() > 1 {
            format!("Archive {} sessions", sessions.len())
        } else {
            "Archive session".to_owned()
        };
        let has_members = !members.is_empty();
        let has_sessions = !sessions.is_empty();
        vec![
            item(me, "Rename", Icon::PencilLine, move |c, cx| {
                c.set_renaming(Some(rename.clone()), cx);
            }),
            swatches(me, group.section.color, move |c, color, cx| {
                c.recolor_section(&recolor, color, cx);
            }),
            MenuItem::Separator,
            item(me, "New session in frame", Icon::Plus, move |c, cx| {
                c.create_in_section(&new_session, SessionKind::Claude, cx);
            }),
            item(me, "New terminal in frame", Icon::SquareTerminal, move |c, cx| {
                c.create_in_section(&new_terminal, SessionKind::Terminal, cx);
            }),
            disabled(
                item(me, "Select what’s in it", Icon::SquareDashed, move |c, cx| {
                    c.select_things(&members, cx);
                }),
                !has_members,
            ),
            disabled(
                item(me, archive_label, Icon::Archive, move |c, cx| {
                    c.archive_cards(&sessions, Via::Menu, cx);
                }),
                !has_sessions,
            ),
            MenuItem::Separator,
            item(me, "Delete frame", Icon::Trash2, move |c, cx| {
                c.remove_section(&remove, cx);
            }),
        ]
    }

    /// DOC-025: a doc's menu: `Open`, `Open in the session window`, `Its
    /// Claude`, then where its file is, then taking it off.
    /// Remove acts on the selected docs when this one is among them. A
    /// read-only board's has `Open` and `Copy path` only.
    fn doc_menu(&self, doc: &nodus_domain::BoardDoc, folder: &str, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let open_id = doc.id.clone();
        let open = item(me, "Open", Icon::FileText, move |c, cx| c.open_doc(&open_id, cx)).hint(keys("↩"));
        let window_id = doc.id.clone();
        let in_window = item(me, "Open in the session window", Icon::Maximize2, move |c, cx| {
            c.doc_to_window(&window_id, cx);
        });
        let claude_id = doc.id.clone();
        let its_claude = item(me, "Its Claude", Icon::Sparkles, move |c, cx| {
            c.toggle_doc_claude(&claude_id, cx);
        });
        let copy = doc.path.clone();
        let copy_path = MenuItem::Item {
            label: "Copy path".into(),
            icon: None,
            hint: None,
            danger: false,
            disabled: false,
            on_select: Rc::new(move |_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()))),
        };
        if self.read_only() {
            return vec![open, copy_path];
        }
        let file = std::path::Path::new(folder).join(&doc.path);
        // Off while the file isn't there (DOC-056).
        let there = file.is_file();
        let reveal = MenuItem::Item {
            label: if cfg!(target_os = "macos") {
                "Show in Finder"
            } else {
                "Show in Explorer"
            }
            .into(),
            icon: Some(Icon::FolderOpen),
            hint: None,
            danger: false,
            disabled: !there,
            on_select: Rc::new(move |_, _| nodus_platform::shell::show_item_in_folder(&file)),
        };
        let sel = self.selected_docs();
        let ids = if sel.contains(&doc.id) && sel.len() > 1 {
            sel
        } else {
            vec![doc.id.clone()]
        };
        [open, in_window, its_claude, MenuItem::Separator, reveal, copy_path]
            .into_iter()
            .chain(self.thing_items(&doc.id, me))
            .chain([
                MenuItem::Separator,
                item(me, "Remove from board", Icon::Trash2, move |c, cx| {
                    c.remove_docs_asking(ids.clone(), cx);
                })
                .hint(keys("⌫"))
                .danger(),
            ])
            .collect()
    }

    /// The note menu: acts on the selected notes when this one is among them.
    fn note_menu(&self, note: &nodus_domain::BoardNote, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let sel = self.selected_notes();
        let ids = if sel.contains(&note.id) && sel.len() > 1 {
            sel
        } else {
            vec![note.id.clone()]
        };
        let (edit, start) = (note.id.clone(), note.id.clone());
        let recolor = ids.clone();
        let blank = nodus_domain::js::trim(&note.text).is_empty();
        let delete_label = if ids.len() > 1 {
            format!("Delete {} notes", ids.len())
        } else {
            "Delete note".to_owned()
        };
        vec![
            item(me, "Edit", Icon::PencilLine, move |c, cx| {
                c.set_renaming(Some(edit.clone()), cx);
            })
            .hint(keys("↩")),
            disabled(
                item(me, "Start session", Icon::Play, move |c, cx| {
                    c.start_note(start.clone(), cx);
                }),
                blank,
            ),
            swatches(me, note.color, move |c, color, cx| c.recolor_notes(&recolor, color, cx)),
        ]
        .into_iter()
        .chain(self.thing_items(&note.id, me))
        .chain([
            MenuItem::Separator,
            item(me, delete_label, Icon::Trash2, move |c, cx| c.delete_notes(&ids, cx))
                .hint(keys("⌫"))
                .danger(),
        ])
        .collect()
    }

    /// The view menu (BOARD-128, VIEW-143): every action on a view, from a
    /// right-click anywhere on it, its page included.
    fn view_menu_items(&self, view: &nodus_domain::BoardView, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        let can_refresh = view.refresh.is_some()
            || view
                .commands
                .as_ref()
                .is_some_and(|cmds| cmds.iter().any(|c| c.approved.as_deref() == Some(c.run.as_str())));
        let id = || view.id.clone();
        let (refresh, change, large, open, rename, stop, delete) = (id(), id(), id(), id(), id(), id(), id());
        let mut items = vec![
            disabled(
                item(me, "Refresh", Icon::RefreshCw, move |c, cx| {
                    // On the view, as its ⟳ did (VIEW-129); a toast otherwise.
                    if !crate::views::card::refresh(&c.project_id, &refresh, cx) {
                        c.refresh_view(&refresh, cx);
                    }
                }),
                !can_refresh,
            ),
            disabled(
                MenuItem::item("Ask Claude to change it…", Icon::Sparkles, move |_, cx| {
                    crate::views::card::ask(&change, cx);
                }),
                self.project_id.is_empty(),
            ),
            disabled(
                MenuItem::item("Open large", Icon::Maximize2, move |window, cx| {
                    crate::views::large::open(&large, window, cx);
                }),
                view.version == 0,
            ),
            item(me, "Open its session", Icon::SquareTerminal, move |c, cx| {
                c.open_view_session(open.clone(), cx);
            }),
            MenuItem::Separator,
            item(me, "Rename", Icon::PencilLine, move |c, cx| {
                c.set_renaming(Some(rename.clone()), cx);
            }),
        ];
        if view.starts_sessions == Some(true) {
            items.push(item(me, "Stop it starting sessions", Icon::Ban, move |c, cx| {
                c.stop_view_starting(&stop, cx);
            }));
        }
        items.extend(self.thing_items(&view.id, me));
        items.push(MenuItem::Separator);
        items.push(
            item(me, "Delete view", Icon::Trash2, move |c, cx| {
                c.delete_views(std::slice::from_ref(&delete), cx);
            })
            .hint(keys("⌫"))
            .danger(),
        );
        items
    }
}
