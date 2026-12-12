//! Consultants on the canvas (spec 25, part 3): New › Consultant…'s
//! requests, a card's menu (Ask, Edit brain, Delete consultant…), opening
//! its brain in the doc editor, a chat with a fresh copy, and moving cards.

use std::time::Duration;

use gpui::{Context, Task, WeakEntity};
use nodus_board::consult_review::ReviewDone;
use nodus_board::geometry::{Point, Size};
use nodus_domain::{BoardConsultant, BoardDoc, ConsultantCard, Review, consultant_title};

use super::canvas::BoardCanvas;
use super::moments::POP_MS;
use crate::components::context_menu::MenuItem;
use crate::components::icon::Icon;
use crate::usage::{Feature, Via};

/// CONS-052: the brain opens with the caret at the start of the line that
/// says what to write, its sixth (`brain_text`).
const BRAIN_CARET_LINE: usize = 5;

/// CONS-085: the menu's row that opens the review.
pub const REVIEW_ITEM: &str = "Review lessons…";

/// What a menu row does to the canvas.
type Command = Box<dyn Fn(&mut BoardCanvas, &mut Context<'_, BoardCanvas>)>;

/// CONS-058: what Delete consultant… asks.
pub fn delete_question(title: &str) -> (String, String) {
    (
        format!("Delete the {title} consultant?"),
        "Sessions stop consulting it once they start again. Its brain and lessons leave this project for Nodus’s consultants-deleted folder, where you can still find them.".to_owned(),
    )
}

impl BoardCanvas {
    /// CONS-051: the New consultant dialog.
    pub(crate) fn open_consultant_dialog(&mut self, cx: &mut Context<'_, Self>) {
        self.consultant_dialog = true;
        cx.notify();
    }

    pub(crate) fn close_consultant_dialog(&mut self, cx: &mut Context<'_, Self>) {
        self.consultant_dialog = false;
        cx.notify();
    }

    /// CONS-051, CONS-052: makes the consultant in the data folder with its
    /// card mid-view, then opens its brain to write in; from the New grid
    /// (29 USAGE-130).
    pub(crate) fn create_consultant(
        &mut self,
        name: String,
        owner: String,
        topics: String,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<(), String>> {
        let at = self.viewport_centre(Size {
            w: BoardConsultant::W,
            h: BoardConsultant::H,
        });
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let project_id = self.project_id.clone();
        cx.spawn(async move |this, cx| {
            let made = crate::board::on_core(&rt, async move {
                nodus
                    .consultants()
                    .create(&project_id, &name, &owner, &topics, at.x, at.y)
                    .await
            })
            .await;
            match made {
                Ok(made) => {
                    let _ = this.update(cx, |c, cx| {
                        c.upsert_consultant(made.card, cx);
                        c.show_brain(made.brain, true, cx);
                        c.used(Feature::ConsultantNew, Via::Grid, None, cx);
                    });
                    Ok(())
                }
                Err(err) => Err(err.message().to_owned()),
            }
        })
    }

    /// The card on the board at once, before the board's reload brings it.
    fn upsert_consultant(&mut self, card: ConsultantCard, cx: &mut Context<'_, Self>) {
        self.state.update(cx, |s, cx| {
            if let Some(board) = s.board.as_mut() {
                match board.consultants.iter_mut().find(|c| c.id == card.id) {
                    Some(existing) => *existing = card,
                    None => board.consultants.push(card),
                }
            }
            cx.notify();
        });
    }

    /// CONS-056: a brain's doc card on the board, brought into view and
    /// opened to write in; a new consultant's with the caret on the line
    /// that says what to write.
    fn show_brain(&mut self, brain: BoardDoc, new: bool, cx: &mut Context<'_, Self>) {
        let id = brain.id.clone();
        self.state.update(cx, |s, cx| s.upsert_doc(brain, cx));
        self.show_node(&id, cx);
        let pop = crate::theme::motion::duration(cx, Duration::from_millis(POP_MS as u64));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pop).await;
            let _ = this.update(cx, |c, cx| {
                if new {
                    crate::doc_editor::start_caret_on(&id, BRAIN_CARET_LINE, cx);
                }
                c.open_doc(&id, cx);
            });
        })
        .detach();
    }

    /// CONS-056: Edit brain, and a double-click on the card.
    pub(crate) fn edit_brain(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id) = (self.project_id.clone(), id.to_owned());
        cx.spawn(async move |this, cx| {
            let put =
                crate::board::on_core(&rt, async move { nodus.consultants().brain(&project_id, &id).await }).await;
            let _ = this.update(cx, |c, cx| match put {
                Ok(put) => c.show_brain(put.doc, false, cx),
                Err(err) => c.show_toast(err.message().to_owned(), cx),
            });
        })
        .detach();
    }

    /// CONS-070: Ask: a chat with a fresh copy of the consultant, beside its
    /// card, opened. Counted once it has started, `via` its caller (29
    /// USAGE-131).
    pub(crate) fn ask_consultant(&mut self, id: &str, via: Via, cx: &mut Context<'_, Self>) {
        if self.read_only() {
            return;
        }
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id) = (self.project_id.clone(), id.to_owned());
        cx.spawn(async move |this, cx| {
            let asked =
                crate::board::on_core(&rt, async move { nodus.consultants().ask(&project_id, &id).await }).await;
            let _ = this.update(cx, |c, cx| match asked {
                Ok(card) => {
                    let id = card.node.session_id.clone();
                    let at = Point {
                        x: card.node.x,
                        y: card.node.y,
                    };
                    let size = super::layout::card_size(&card);
                    c.state.update(cx, |s, cx| s.upsert_card(card, cx));
                    c.ensure_visible(at, size, cx);
                    c.state.update(cx, |s, cx| s.open_terminal(&id, cx));
                    c.used(Feature::ConsultantAsk, via, None, cx);
                }
                Err(err) => c.show_toast(err.message().to_owned(), cx),
            });
        })
        .detach();
    }

    /// CONS-059: the status line, pressed: the board moves to the first
    /// session consulting the consultant.
    pub(crate) fn show_consulting(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let first = self.board.as_ref().and_then(|b| {
            let name = &b.consultants.iter().find(|c| c.id == id)?.name;
            b.consults
                .iter()
                .find(|c| &c.consultant == name)
                .map(|c| c.session.clone())
        });
        if let Some(session) = first {
            self.jump_to_card(&session, None, cx);
        }
    }

    /// CONS-085: a consultant's review, opened from its `2 to review` or
    /// its menu.
    pub(crate) fn open_consultant_review(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        self.consultant_review = Some(id.to_owned());
        cx.notify();
    }

    pub(crate) fn close_consultant_review(&mut self, cx: &mut Context<'_, Self>) {
        self.consultant_review = None;
        cx.notify();
    }

    /// CONS-086…CONS-088: the owner's review of one line, sent to the core.
    /// The board's reload takes it off the list.
    pub(crate) fn review_consultant_line(
        &mut self,
        id: &str,
        line: &str,
        review: Review,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<ReviewDone, String>> {
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id, line) = (self.project_id.clone(), id.to_owned(), line.to_owned());
        cx.spawn(async move |this, cx| {
            let done = crate::board::on_core(&rt, async move {
                nodus.consultants().review(&project_id, &id, &line, &review).await
            })
            .await;
            match done {
                Ok(done) => {
                    let ticket = done.ticket.clone();
                    let _ = this.update(cx, |c, cx| {
                        // 29 USAGE-132: once the core has it.
                        c.used(Feature::ConsultantReview, Via::Card, None, cx);
                        // CONS-087: the ticket Correct made, on the board at once.
                        if let Some(ticket) = ticket {
                            c.state.update(cx, |s, cx| {
                                if let Some(board) = s.board.as_mut()
                                    && !board.tickets.iter().any(|t| t.id == ticket.id)
                                {
                                    board.tickets.push(ticket);
                                }
                                cx.notify();
                            });
                        }
                    });
                    Ok(done)
                }
                Err(err) => Err(err.message().to_owned()),
            }
        })
    }

    /// CONS-058: Delete consultant…, asked first.
    fn delete_consultant(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some(card) = self
            .board
            .as_ref()
            .and_then(|b| b.consultants.iter().find(|c| c.id == id).cloned())
        else {
            return;
        };
        let (title, message) = delete_question(&card.title());
        let ask = self.confirm(title, message, "Delete", true, cx);
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id) = (self.project_id.clone(), id.to_owned());
        cx.spawn(async move |this, cx| {
            if !ask.await.unwrap_or(false) {
                return;
            }
            let deleted =
                crate::board::on_core(&rt, async move { nodus.consultants().delete(&project_id, &id).await }).await;
            if let Err(err) = deleted {
                let _ = this.update(cx, |c, cx| c.show_toast(err.message().to_owned(), cx));
            }
        })
        .detach();
    }

    /// CONS-056…CONS-058: a consultant's menu. A read-only board's has none.
    pub(crate) fn consultant_menu(&self, card: &ConsultantCard, me: &WeakEntity<BoardCanvas>) -> Vec<MenuItem> {
        if self.read_only() {
            return Vec::new();
        }
        let item = |label: String, icon: Icon, run: Command| {
            let me = me.clone();
            MenuItem::item(label, icon, move |_, cx| {
                if let Some(canvas) = me.upgrade() {
                    canvas.update(cx, |c, cx| run(c, cx));
                }
            })
        };
        let id = card.id.clone();
        let (ask, edit, review, delete) = (id.clone(), id.clone(), id.clone(), id);
        vec![
            item(
                format!("Ask {}…", consultant_title(&card.name)),
                Icon::MessageSquare,
                Box::new(move |c, cx| c.ask_consultant(&ask, Via::Menu, cx)),
            ),
            item(
                "Edit brain".to_owned(),
                Icon::FileText,
                Box::new(move |c, cx| c.edit_brain(&edit, cx)),
            ),
            item(
                REVIEW_ITEM.to_owned(),
                Icon::SquareCheck,
                Box::new(move |c, cx| c.open_consultant_review(&review, cx)),
            ),
            MenuItem::Separator,
            item(
                "Delete consultant…".to_owned(),
                Icon::Trash2,
                Box::new(move |c, cx| c.delete_consultant(&delete, cx)),
            )
            .danger(),
        ]
    }

    /// CONS-054: consultants' cards dragged to new spots, there at once,
    /// then saved, rounded.
    pub(crate) fn move_consultants(&mut self, moved: &[(String, Point)], cx: &mut Context<'_, Self>) {
        if moved.is_empty() {
            return;
        }
        let moved: Vec<(String, f64, f64)> = moved
            .iter()
            .map(|(id, p)| (id.clone(), nodus_domain::js::round(p.x), nodus_domain::js::round(p.y)))
            .collect();
        self.state.update(cx, |s, cx| {
            if let Some(board) = s.board.as_mut() {
                for (id, x, y) in &moved {
                    if let Some(card) = board.consultants.iter_mut().find(|c| &c.id == id) {
                        (card.x, card.y) = (*x, *y);
                    }
                }
            }
            cx.notify();
        });
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let project_id = self.project_id.clone();
        cx.spawn(async move |_, _| {
            crate::board::on_core(&rt, async move {
                let _ = nodus.consultants().move_cards(&project_id, &moved).await;
            })
            .await;
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cons_058_delete_asks_first() {
        let (title, message) = delete_question("UX");
        assert_eq!(title, "Delete the UX consultant?");
        assert!(message.contains("consultants-deleted"));
    }
}
