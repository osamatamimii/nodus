//! Dragging a ticket to another rail (spec 23, TICKET-026…TICKET-028): its
//! chip pressed and lifted, following the pointer over the board, the rail
//! under it lit (RAIL-034), and let go: moved there (`rails:move-ticket`),
//! loose on the board when it's let go over open board
//! (`rails:ticket-to-board`, TICKET-030), or back to its place with the
//! board's glide. A working ticket only gives a little, and says why it
//! can't go. A loose ticket is dragged as any thing on the board is, and
//! lands the same way (TICKET-034).
//!
//! A ticket a view holds is dragged out of its tray the same way, or out of
//! its page (VIEW-169, VIEW-170): the page hands it over as the user starts
//! dragging it, and since the page's webview has the mouse from the press
//! on, the board follows the pointer as the OS has it, at each frame it
//! draws, until the button is up (TICKET-055).
//!
//! A view that takes tickets lights up under a chip it would take, its page
//! hearing where the chip is (`ticketover`, VIEW-174), and a chip let go
//! there goes into it (`rails:ticket-to-view`, TICKET-060).

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Global, InteractiveElement, IntoElement, MouseDownEvent, ParentElement, Pixels,
    Point as GPoint, Styled, Task, Window, div, point, px,
};
use nodus_board::geometry::Point;
use nodus_board::rails::loose::{CHIP_H, CHIP_W};
use nodus_board::rails::stations;
use nodus_board::rails::{BEING_CHECKED, STILL_WORKING, held, outputs};
use nodus_domain::{BoardTicket, BoardView, Rect, TicketStatus};
use serde_json::{Value, json};

use super::canvas::{BoardCanvas, Gesture};
use super::cards::ticket::{self, ChipLook};
use super::scene::NodeKind;
use super::units::zoomed;
use crate::theme::{self, fonts, motion};

/// TICKET-028: how far a working ticket gives as it's pulled, at most, in
/// board units, and over how long a pull it gets there.
const HELD_GIVE: f64 = 14.0;
const HELD_PULL: f64 = 80.0;
/// TICKET-028: how long its hint stays once it's let go.
const HINT_MS: u64 = 1500;
/// TICKET-027, TICKET-028: the board's glide (a note's, a tile's).
const SETTLE_MS: u64 = 420;
/// TICKET-060: how long a chip let go into a view whose page draws its
/// tickets takes to fade out.
const FADE_MS: u64 = 120;
/// TICKET-026: a lifted chip's own place shows it at this.
pub const GHOST: f32 = 0.3;
/// VIEW-169: why a page's `dragTicket` doesn't lift anything.
pub const PRESS_FIRST: &str =
    "nodus.tickets.drag only works while the user is pressing in the page: call it from a pointerdown handler";
pub const DRAGGING_ALREADY: &str = "A ticket is being dragged already";

/// VIEW-169, VIEW-170: a ticket a page handed to the board as the user
/// started dragging it, followed by the OS's pointer until the button is up.
pub(crate) struct PageDrag {
    /// The frame of the page that holds the press, and its view.
    pub frame: u64,
    pub view: String,
    pub ticket: String,
    /// Where it was pressed, in the window; None until the first read when
    /// the page gave no place.
    pub start: Option<GPoint<Pixels>>,
    /// It lifted, and the page was told (`ticketlift`).
    pub lifted: bool,
    /// The page's request, answered when it's let go.
    pub reply: Option<tokio::sync::oneshot::Sender<Result<Value, String>>>,
}

/// The test driver's pointer, standing in for the OS's while it's set: it
/// never moves the user's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriverPointer {
    pub x: f32,
    pub y: f32,
    pub down: bool,
}

impl Global for DriverPointer {}

/// VIEW-170: where the pointer is in the window, and whether its primary
/// button is down, as the OS has them.
fn os_pointer(window: &Window, cx: &App) -> Option<(GPoint<Pixels>, bool)> {
    if let Some(p) = cx.try_global::<DriverPointer>() {
        return Some((point(px(p.x), px(p.y)), p.down));
    }
    os::pointer(window)
}

/// VIEW-169: whether the primary button is down now, as the OS has it.
fn os_button_down(cx: &App) -> bool {
    match cx.try_global::<DriverPointer>() {
        Some(p) => p.down,
        None => os::button_down(),
    }
}

/// The OS's pointer: macOS's `NSEvent`, Windows' cursor and button state.
mod os {
    use gpui::{Pixels, Point, Window};

    #[cfg(target_os = "macos")]
    pub fn pointer(window: &Window) -> Option<(Point<Pixels>, bool)> {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSPoint, NSRect};
        let view = crate::views::content_view(window)?;
        // SAFETY: NSEvent's class methods and the view's live window, on the
        // main thread; the window and its content view are checked for nil.
        let (at, height, buttons) = unsafe {
            let screen: NSPoint = msg_send![objc2::class!(NSEvent), mouseLocation];
            let buttons: usize = msg_send![objc2::class!(NSEvent), pressedMouseButtons];
            let w: *mut AnyObject = msg_send![&*view, window];
            if w.is_null() {
                return None;
            }
            let content: *mut AnyObject = msg_send![w, contentView];
            if content.is_null() {
                return None;
            }
            let frame: NSRect = msg_send![content, frame];
            let at: NSPoint = msg_send![w, convertPointFromScreen: screen];
            (at, frame.size.height, buttons)
        };
        // Points from the content's top-left, in GPUI's px.
        let zoom = f64::from(window.ui_zoom()).max(0.01);
        let (x, y) = (at.x / zoom, (height - at.y) / zoom);
        Some((gpui::point(gpui::px(x as f32), gpui::px(y as f32)), buttons & 1 != 0))
    }

    #[cfg(target_os = "macos")]
    pub fn button_down() -> bool {
        use objc2::msg_send;
        // SAFETY: a class method of NSEvent's.
        let buttons: usize = unsafe { msg_send![objc2::class!(NSEvent), pressedMouseButtons] };
        buttons & 1 != 0
    }

    #[cfg(windows)]
    pub fn pointer(window: &Window) -> Option<(Point<Pixels>, bool)> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Foundation::{HWND, POINT};
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return None;
        };
        let hwnd = h.hwnd.get() as HWND;
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: GPUI's live window handle, and a POINT on the stack.
        let ok = unsafe { GetCursorPos(&mut p) != 0 && ScreenToClient(hwnd, &mut p) != 0 };
        if !ok {
            return None;
        }
        let scale = (window.scale_factor() * window.ui_zoom()).max(0.01);
        let at = gpui::point(gpui::px(p.x as f32 / scale), gpui::px(p.y as f32 / scale));
        Some((at, button_down()))
    }

    #[cfg(windows)]
    pub fn button_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        // SAFETY: reads the button's state.
        let state = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) };
        (state as u16) & 0x8000 != 0
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn pointer(window: &Window) -> Option<(Point<Pixels>, bool)> {
        let _ = window;
        None
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub fn button_down() -> bool {
        false
    }
}

/// A chip gliding into its place once it's let go: back where it was, or
/// into the rail it moved to (wherever that place is drawn now).
#[derive(Debug, Clone)]
pub(crate) struct Settle {
    pub ticket: String,
    /// Going back to where it was lifted from: its place shows it as it
    /// did while it was lifted, until it's there.
    pub back: bool,
    pub from: Rect,
    pub start: Instant,
    pub duration: Duration,
}

impl Settle {
    /// How far it has come, 0…1, eased; None once it's there.
    fn progress(&self, now: Instant) -> Option<f32> {
        let t = now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32().max(1e-6);
        (t < 1.0).then(|| motion::ease_out(t))
    }
}

/// TICKET-028: the hint under a working ticket that was dragged: shown
/// while it's held, and until `until` once it's let go.
#[derive(Debug, Clone)]
pub(crate) struct HeldHint {
    pub ticket: String,
    pub until: Option<Instant>,
}

/// TICKET-028: how far a working ticket gives when the pointer has gone
/// (`dx`, `dy`) board units from where it was pressed: a little, ever
/// less, never more than [`HELD_GIVE`].
pub fn held_give(dx: f64, dy: f64) -> (f64, f64) {
    let d = dx.hypot(dy);
    if d < 1e-9 {
        return (0.0, 0.0);
    }
    let give = HELD_GIVE * (1.0 - (-d / HELD_PULL).exp());
    (dx / d * give, dy / d * give)
}

/// What lights up under a lifted chip: the rail it would go onto
/// (RAIL-034), or the view that would take it (VIEW-174).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Hot {
    pub rail: Option<String>,
    pub view: Option<String>,
}

/// VIEW-174: a lifted chip over a view that would take it: its centre in
/// the window, for the view's page.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Over {
    pub view: String,
    pub ticket: String,
    pub at: GPoint<Pixels>,
}

/// TICKET-060: a chip let go into a view whose page draws its tickets
/// fades out where it was let go.
#[derive(Debug, Clone)]
pub(crate) struct Fade {
    pub ticket: String,
    pub at: Rect,
    pub start: Instant,
    pub duration: Duration,
}

/// What a let-go chip's centre is over.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Under {
    /// A rail, the topmost thing there, by id.
    Rail(String),
    /// A view that doesn't take tickets, the topmost thing there, by id.
    View(String),
    /// A view that takes tickets (TICKET-060), the topmost thing there.
    Taker(String),
    /// The archive or the note pad, where nothing is put down.
    Away,
    /// Open board, or a thing on it that isn't a rail or a view.
    Board,
}

/// Where a ticket that's let go lands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Landing {
    /// Onto another rail, into its queue (TICKET-027, TICKET-034).
    Rail(String),
    /// Loose on the board, its chip's top-left here (TICKET-030).
    Board(Point),
    /// Into a view that takes tickets (TICKET-060), its chip's centre at
    /// `at`, for the page.
    View { view: String, at: Point },
    /// Back where it was (TICKET-028).
    Back,
}

/// TICKET-028, 28 CHECK-011: a working ticket, or one being checked,
/// stays on its rail: lifted, it gives only a little.
fn stays_put(status: TicketStatus) -> bool {
    matches!(status, TicketStatus::Working | TicketStatus::Checking)
}

/// RAIL-204: whether a ticket is drawn as a solid bead: done on a rail.
fn is_bead(ticket: &BoardTicket) -> bool {
    ticket.status == TicketStatus::Done && !ticket.is_loose() && ticket.held_by().is_none()
}

/// TICKET-028, CHECK-011: what a ticket that stays put says under its chip.
fn held_words(ticket: Option<&BoardTicket>) -> &'static str {
    match ticket.map(|t| t.status) {
        Some(TicketStatus::Checking) => BEING_CHECKED,
        _ => STILL_WORKING,
    }
}

/// TICKET-027, TICKET-028, TICKET-030, TICKET-034: where a ticket let go
/// with its chip at `chip`, its centre over `under`, lands: on another rail
/// (any rail, for a loose one), loose where it is over open board (rounded),
/// or back from its own rail, the archive or the pad. A working one goes
/// back, unless it's loose, working where it is: that one moves on the
/// board, and only onto a rail goes back (TICKET-038). TICKET-055: a view
/// is open board, as a card is, but a held ticket's own view sends it back.
/// TICKET-060, TICKET-061: a view that takes tickets takes one that isn't
/// working; to a loose one working where it is, it's open board.
pub(crate) fn landing(ticket: &BoardTicket, chip: Rect, under: Under) -> Landing {
    let working = stays_put(ticket.status);
    let open = matches!(under, Under::Board | Under::View(_) | Under::Taker(_));
    if working && !(ticket.is_loose() && open) {
        return Landing::Back;
    }
    let loose_here = Landing::Board(Point {
        x: nodus_domain::js::round(chip.x),
        y: nodus_domain::js::round(chip.y),
    });
    match under {
        Under::Rail(rail) if rail != ticket.rail => Landing::Rail(rail),
        Under::Rail(_) | Under::Away => Landing::Back,
        Under::View(view) | Under::Taker(view) if ticket.held_by() == Some(view.as_str()) => Landing::Back,
        Under::Taker(_) if working => loose_here,
        Under::Taker(view) => Landing::View {
            view,
            at: Point {
                x: chip.x + chip.w / 2.0,
                y: chip.y + chip.h / 2.0,
            },
        },
        Under::Board | Under::View(_) => loose_here,
    }
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    let t = f64::from(t);
    let mix = |x: f64, y: f64| x + (y - x) * t;
    Rect {
        x: mix(a.x, b.x),
        y: mix(a.y, b.y),
        w: mix(a.w, b.w),
        h: mix(a.h, b.h),
    }
}

impl BoardCanvas {
    /// TICKET-021, TICKET-026: a press on a ticket's chip: a click, or a
    /// drag once it moves.
    pub(crate) fn press_ticket(
        &mut self,
        id: &str,
        e: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(chip) = self.ticket_box(id) else { return };
        // TICKET-010: a press elsewhere closes a rail's add bar.
        self.add_bar_pressed_away(window, cx);
        window.focus(&self.focus, cx);
        let p = self.to_flow(e.position);
        self.pointer = Some(e.position);
        self.gesture = Gesture::TicketPress {
            ticket: id.to_owned(),
            start: e.position,
            grab: Point {
                x: p.x - chip.x,
                y: p.y - chip.y,
            },
            lift: !self.rails_locked(),
        };
    }

    /// The ticket lifted now, if any.
    pub(crate) fn lifted_ticket(&self) -> Option<&str> {
        match &self.gesture {
            Gesture::TicketDrag { ticket, .. } => Some(ticket),
            _ => None,
        }
    }

    /// A chip gliding into its place after it was let go: whether it's
    /// going back to where it was.
    pub(crate) fn settling(&self, ticket: &str, now: Instant) -> Option<bool> {
        self.rails
            .settle
            .as_ref()
            .filter(|s| s.ticket == ticket && s.progress(now).is_some())
            .map(|s| s.back)
    }

    /// Where a lifted chip is, in board units: under the pointer where it
    /// was grabbed, or, working, given a little from its place. One lifted
    /// off a rail is an Up next chip (RAIL-043), a bead too; a loose one,
    /// or one from a view's tray, is a loose one's (TICKET-031).
    fn lifted_box(&self, ticket: &str, start: GPoint<Pixels>, grab: Point, pointer: GPoint<Pixels>) -> Option<Rect> {
        let tk = self.ticket(ticket)?;
        let working = stays_put(tk.status);
        let (w, h) = if tk.is_loose() || tk.held_by().is_some() {
            (CHIP_W, CHIP_H)
        } else {
            (stations::CHIP_W, stations::CHIP_H)
        };
        if working {
            let home = self.ticket_box(ticket)?;
            let zoom = self.viewport.zoom.max(0.01);
            let dx = f64::from(f32::from(pointer.x - start.x)) / zoom;
            let dy = f64::from(f32::from(pointer.y - start.y)) / zoom;
            let (gx, gy) = held_give(dx, dy);
            return Some(Rect {
                x: home.x + gx,
                y: home.y + gy,
                ..home
            });
        }
        let p = self.to_flow(pointer);
        Some(Rect {
            x: p.x - grab.x.min(w),
            y: p.y - grab.y.min(h),
            w,
            h,
        })
    }

    /// What a ticket's chip at `chip` is over: the archive or the pad as a
    /// note is (BOARD-061), else the topmost thing under its centre, so a
    /// card over a rail isn't the rail. A loose one's own node isn't it,
    /// nor anything dragged along with it (as `rail_at` skips them). A view
    /// takes tickets only on a local board (RAIL-136).
    pub(crate) fn under(&self, ticket: &str, chip: Rect, dragged: &[(String, Point)], cx: &App) -> Under {
        let Some(board) = self.board.as_ref() else {
            return Under::Away;
        };
        let (at, size) = (
            Point { x: chip.x, y: chip.y },
            nodus_board::geometry::Size { w: chip.w, h: chip.h },
        );
        let pad = super::layout::note_pad_rect(board.archive);
        if super::layout::is_in_archive(at, self.zone(), size) || super::layout::is_on_pad(at, pad, size) {
            return Under::Away;
        }
        let c = Point {
            x: chip.x + chip.w / 2.0,
            y: chip.y + chip.h / 2.0,
        };
        let top = super::scene::paint_order(&self.nodes)
            .into_iter()
            .rev()
            .map(|i| &self.nodes[i])
            .filter(|n| !n.hidden && n.id != ticket && !dragged.iter().any(|(id, _)| id == &n.id))
            .find(|n| super::layout::contains_point(n.rect(), c));
        match top {
            Some(n) if matches!(n.kind, NodeKind::Rail { .. }) => Under::Rail(n.id.clone()),
            Some(n) => match n.kind {
                NodeKind::View { index } if board.views.get(index).is_some_and(BoardView::takes_tickets) => {
                    if self.on_server(cx) {
                        Under::View(n.id.clone())
                    } else {
                        Under::Taker(n.id.clone())
                    }
                }
                NodeKind::View { .. } => Under::View(n.id.clone()),
                _ => Under::Board,
            },
            None => Under::Board,
        }
    }

    /// TICKET-026: the rail a lifted chip's centre is over, if it's not the
    /// ticket's own; VIEW-174: or the view that takes tickets, if it doesn't
    /// hold it. None for a working one (TICKET-028, TICKET-061).
    pub(crate) fn hot_for_ticket(
        &self,
        ticket: &BoardTicket,
        chip: Rect,
        dragged: &[(String, Point)],
        cx: &App,
    ) -> Hot {
        if stays_put(ticket.status) {
            return Hot::default();
        }
        match self.under(&ticket.id, chip, dragged, cx) {
            Under::Rail(rail) if rail != ticket.rail => Hot {
                rail: Some(rail),
                view: None,
            },
            Under::Taker(view) if ticket.held_by() != Some(view.as_str()) => Hot {
                rail: None,
                view: Some(view),
            },
            _ => Hot::default(),
        }
    }

    /// The pointer moved while a chip is pressed or lifted.
    pub(crate) fn ticket_pointer_move(&mut self, at: GPoint<Pixels>, cx: &mut Context<'_, Self>) {
        let (ticket, start, grab) = match self.gesture.clone() {
            Gesture::TicketPress {
                ticket,
                start,
                grab,
                lift,
            } => {
                // BOARD-186: within 4px it's still a click.
                if !lift || super::input::distance(start, at) <= super::input::DRAG_THRESHOLD {
                    return;
                }
                self.close_menu(cx);
                self.rails.hover = None;
                if self.ticket(&ticket).is_some_and(|t| stays_put(t.status)) {
                    self.rails.held_hint = Some(HeldHint {
                        ticket: ticket.clone(),
                        until: None,
                    });
                    self.rails.hint_timer = None;
                }
                (ticket, start, grab)
            }
            Gesture::TicketDrag {
                ticket, start, grab, ..
            } => (ticket, start, grab),
            _ => return,
        };
        self.gesture = Gesture::TicketDrag {
            ticket: ticket.clone(),
            start,
            grab,
            pointer: at,
        };
        self.ticket_hot(cx);
        cx.notify();
    }

    /// RAIL-034: the rail a lifted chip would land on lights up, and
    /// VIEW-174 the view that would take it; none for a working one
    /// (TICKET-028, TICKET-061).
    pub(crate) fn ticket_hot(&mut self, cx: &mut Context<'_, Self>) {
        let Gesture::TicketDrag {
            ticket,
            start,
            grab,
            pointer,
        } = &self.gesture
        else {
            return;
        };
        let found = self.ticket(ticket).cloned().and_then(|tk| {
            let chip = self.lifted_box(&tk.id, *start, *grab, *pointer)?;
            Some((self.hot_for_ticket(&tk, chip, &[], cx), tk.id, chip))
        });
        match found {
            Some((hot, id, chip)) => self.set_ticket_hot(hot, &id, chip, cx),
            None => self.set_ticket_hot(Hot::default(), "", Rect::default(), cx),
        }
    }

    /// What lights up under a ticket's chip at `chip` (RAIL-034, VIEW-174),
    /// and, over a view that would take it, where its page hears the chip's
    /// centre is (`ticketover`, sent with the next frame).
    pub(crate) fn set_ticket_hot(&mut self, hot: Hot, ticket: &str, chip: Rect, cx: &mut Context<'_, Self>) {
        self.rails.over = hot.view.as_ref().map(|view| Over {
            view: view.clone(),
            ticket: ticket.to_owned(),
            at: self.to_window(Point {
                x: chip.x + chip.w / 2.0,
                y: chip.y + chip.h / 2.0,
            }),
        });
        if self.rails.hot != hot.rail || self.rails.hot_view != hot.view {
            self.rails.hot = hot.rail;
            self.rails.hot_view = hot.view;
            cx.notify();
        }
    }

    /// Nothing lights up any more: the chip was let go.
    pub(crate) fn clear_ticket_hot(&mut self, cx: &mut Context<'_, Self>) {
        self.set_ticket_hot(Hot::default(), "", Rect::default(), cx);
    }

    /// VIEW-174: at most once a frame, the page of the view a lifted chip
    /// would go into hears where its centre is, in its CSS pixels, when it
    /// moved; and `null` once the centre has left the page or the chip was
    /// let go.
    pub(crate) fn flush_ticket_over(&mut self, cx: &mut Context<'_, Self>) {
        let want = self.rails.over.as_ref().and_then(|o| {
            let (x, y, inside) = crate::views::relay::page_point(&o.view, o.at, cx)?;
            inside.then(|| (o.view.clone(), o.ticket.clone(), x, y))
        });
        let sent = self.rails.over_sent.clone();
        let same = match (&want, &sent) {
            (Some((v, t, x, y)), Some((sv, st, sx, sy))) => v == sv && t == st && x == sx && y == sy,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let left = sent
            .map(|(view, ..)| view)
            .filter(|view| want.as_ref().is_none_or(|(v, ..)| v != view));
        self.rails.over_sent.clone_from(&want);
        cx.defer(move |cx| {
            if let Some(view) = left {
                crate::views::relay::post_view(&view, "ticketover", Some(Value::Null), cx);
            }
            if let Some((view, id, x, y)) = want {
                crate::views::relay::post_view(&view, "ticketover", Some(json!({ "id": id, "x": x, "y": y })), cx);
            }
        });
    }

    /// Let go: a click on a chip that didn't move (TICKET-021); a lifted
    /// one moves to the rail under it (TICKET-027), sits loose over open
    /// board (TICKET-030), or goes back (TICKET-028).
    pub(crate) fn ticket_pointer_up(&mut self, gesture: Gesture, cx: &mut Context<'_, Self>) {
        match gesture {
            // RAIL-204: a click on a solid bead shows its card; on a chip it
            // opens its session (TICKET-021).
            Gesture::TicketPress { ticket, .. } if self.ticket(&ticket).is_some_and(is_bead) => {
                self.open_bead_card(&ticket, cx);
            }
            Gesture::TicketPress { ticket, .. } => self.open_ticket(&ticket, cx),
            Gesture::TicketDrag {
                ticket,
                start,
                grab,
                pointer,
            } => {
                if let Some((_, landed)) = self.drop_ticket(&ticket, start, grab, pointer, cx) {
                    landed.detach();
                }
            }
            _ => {}
        }
    }

    /// Lets a lifted chip go: where it lands, and the ticket as it is once
    /// it has (an error when it couldn't go there).
    fn drop_ticket(
        &mut self,
        id: &str,
        start: GPoint<Pixels>,
        grab: Point,
        pointer: GPoint<Pixels>,
        cx: &mut Context<'_, Self>,
    ) -> Option<(Landing, Task<Result<BoardTicket, String>>)> {
        self.clear_ticket_hot(cx);
        let Some(ticket) = self.ticket(id).cloned() else {
            cx.notify();
            return None;
        };
        let from = self.lifted_box(id, start, grab, pointer)?;
        let working = stays_put(ticket.status);
        if working {
            self.rails.held_hint = Some(HeldHint {
                ticket: id.to_owned(),
                until: Some(Instant::now() + Duration::from_millis(HINT_MS)),
            });
            self.rails.hint_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(HINT_MS + 20))
                    .await;
                let _ = this.update(cx, |c, cx| {
                    c.rails.held_hint = None;
                    cx.notify();
                });
            }));
        }
        let land = landing(&ticket, from, self.under(id, from, &[], cx));
        let landed = self.land_ticket(&ticket, &land, cx);
        self.after_landing(id, &land, from, cx);
        cx.notify();
        Some((land, landed))
    }

    /// TICKET-027, TICKET-028, TICKET-060: a let-go chip from `from` into
    /// its place: back where it was, in the rail it moved to or in its new
    /// view's tray, with the board's glide; it fades out where it is when
    /// the view's page draws its tickets; over open board it's where it
    /// was let go already.
    pub(crate) fn after_landing(&mut self, id: &str, land: &Landing, from: Rect, cx: &mut Context<'_, Self>) {
        match land {
            Landing::Board(_) => {}
            Landing::View { view, .. } if !self.has_tray(view) => self.fade_ticket(id, from, cx),
            _ => self.settle_ticket(id, from, *land == Landing::Back, cx),
        }
    }

    /// VIEW-168: whether the board draws a view's tickets in its tray.
    fn has_tray(&self, view_id: &str) -> bool {
        self.board
            .as_ref()
            .and_then(|b| b.views.iter().find(|v| v.id == view_id))
            .is_none_or(BoardView::has_ticket_tray)
    }

    /// TICKET-060: a chip fades out at `at` over 120 ms.
    fn fade_ticket(&mut self, id: &str, at: Rect, cx: &mut Context<'_, Self>) {
        self.rails.fade = Some(Fade {
            ticket: id.to_owned(),
            at,
            start: Instant::now(),
            duration: motion::duration(cx, Duration::from_millis(FADE_MS)),
        });
    }

    /// VIEW-169: a page's `dragTicket`: the ticket `r` its view holds, handed
    /// to the board while the user presses in the page (`focused`: its frame
    /// has the keyboard) at `at` in the window, or where the OS first says
    /// the pointer is. The answer comes once it's let go (VIEW-170).
    pub(crate) fn start_page_drag(
        &mut self,
        frame: u64,
        view_id: &str,
        r: &str,
        at: Option<GPoint<Pixels>>,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<Value, String>>, String> {
        let ticket = self
            .board
            .as_ref()
            .and_then(|b| held::find_held(&b.tickets, view_id, r))
            .map(|t| t.id.clone())
            .ok_or_else(|| held::not_held(r))?;
        if !focused || !os_button_down(cx) {
            return Err(PRESS_FIRST.into());
        }
        if self.rails.page_drag.is_some()
            || matches!(self.gesture, Gesture::TicketPress { .. } | Gesture::TicketDrag { .. })
        {
            return Err(DRAGGING_ALREADY.into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.rails.page_drag = Some(PageDrag {
            frame,
            view: view_id.to_owned(),
            ticket: ticket.clone(),
            start: at,
            lifted: false,
            reply: Some(tx),
        });
        if let Some(at) = at {
            self.press_from_page(ticket, at);
        }
        cx.notify();
        Ok(rx)
    }

    /// VIEW-170: the press a page handed over, its chip to be centred on
    /// the pointer once it lifts.
    fn press_from_page(&mut self, ticket: String, at: GPoint<Pixels>) {
        self.pointer = Some(at);
        self.gesture = Gesture::TicketPress {
            ticket,
            start: at,
            grab: Point {
                x: CHIP_W / 2.0,
                y: CHIP_H / 2.0,
            },
            lift: !self.read_only(),
        };
    }

    /// VIEW-170: at each frame while a page's ticket is held, the pointer as
    /// the OS has it: past 4 px the ticket lifts (`ticketlift` to the page),
    /// and once the button is up it lands as TICKET-055 says, and the page
    /// hears where.
    pub(crate) fn poll_page_drag(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(drag) = self.rails.page_drag.as_mut() else {
            return;
        };
        window.request_animation_frame();
        let read = os_pointer(window, cx);
        let (at, down) = read.unwrap_or((self.pointer.or(drag.start).unwrap_or_default(), false));
        let ticket = drag.ticket.clone();
        if drag.start.is_none() {
            drag.start = Some(at);
            self.press_from_page(ticket.clone(), at);
        }
        let ours = match &self.gesture {
            Gesture::TicketPress { ticket: t, .. } | Gesture::TicketDrag { ticket: t, .. } => *t == ticket,
            _ => false,
        };
        if !ours {
            // Something else took the board's pointer: nothing lifts.
            self.end_page_drag(json!({ "lifted": false }));
            return;
        }
        if self.pointer != Some(at) {
            self.pointer = Some(at);
            self.ticket_pointer_move(at, cx);
        }
        if let Some(drag) = self.rails.page_drag.as_mut()
            && !drag.lifted
            && matches!(self.gesture, Gesture::TicketDrag { .. })
        {
            drag.lifted = true;
            let (frame, id) = (drag.frame, ticket.clone());
            cx.defer(move |cx| {
                crate::views::relay::post(frame, "ticketlift", Some(json!({ "id": id })), cx);
            });
        }
        if down {
            return;
        }
        let gesture = std::mem::replace(&mut self.gesture, Gesture::Idle);
        let Gesture::TicketDrag {
            ticket,
            start,
            grab,
            pointer,
        } = gesture
        else {
            // VIEW-170: up before it lifted: the page's own click goes ahead.
            self.end_page_drag(json!({ "lifted": false }));
            cx.notify();
            return;
        };
        let Some(mut drag) = self.rails.page_drag.take() else {
            return;
        };
        let before = self.ticket(&ticket).cloned();
        let Some((land, landed)) = self.drop_ticket(&ticket, start, grab, pointer, cx) else {
            if let Some(reply) = drag.reply.take() {
                let _ = reply.send(Ok(json!({ "lifted": true, "to": "back" })));
            }
            return;
        };
        let reply = drag.reply.take();
        let view = drag.view;
        cx.spawn(async move |this, cx| {
            let after = landed.await;
            let _ = this.update(cx, |c, _| {
                let (to, ticket) = match (&land, after) {
                    (Landing::Rail(_), Ok(t)) => ("rail", Some(t)),
                    (Landing::Board(_), Ok(t)) => ("board", Some(t)),
                    (Landing::View { .. }, Ok(t)) => ("view", Some(t)),
                    (Landing::Back, Ok(t)) => ("back", Some(t)),
                    // A failure was the board's toast; the chip went back.
                    (_, Err(_)) => ("back", before),
                };
                let ticket = ticket.map(|t| c.page_ticket(&t, &view));
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(json!({ "lifted": true, "to": to, "ticket": ticket })));
                }
            });
        })
        .detach();
    }

    /// Answers the page's drag and lets it go.
    fn end_page_drag(&mut self, answer: Value) {
        if let Some(mut drag) = self.rails.page_drag.take()
            && let Some(reply) = drag.reply.take()
        {
            let _ = reply.send(Ok(answer));
        }
    }

    /// VIEW-164: a ticket as `view_id`'s page sees it, with the board's names.
    pub(crate) fn page_ticket(&self, ticket: &BoardTicket, view_id: &str) -> Value {
        let board = self.board.as_ref();
        let rail_name = |id: &str| {
            board
                .and_then(|b| b.rails.iter().find(|r| r.id == id))
                .map(|r| r.name.clone())
        };
        let view_name = |id: &str| {
            board
                .and_then(|b| b.views.iter().find(|v| v.id == id))
                .map(|v| v.title.clone())
        };
        serde_json::to_value(held::page_ticket(ticket, view_id, &rail_name, &view_name)).unwrap_or(Value::Null)
    }

    /// TICKET-027, TICKET-028: a let-go chip glides from `from` into its
    /// place: back where it was, or in the rail it moved to.
    pub(crate) fn settle_ticket(&mut self, id: &str, from: Rect, back: bool, cx: &mut Context<'_, Self>) {
        self.rails.settle = Some(Settle {
            ticket: id.to_owned(),
            back,
            from,
            start: Instant::now(),
            duration: motion::duration(cx, Duration::from_millis(SETTLE_MS)),
        });
    }

    /// TICKET-027, TICKET-030, TICKET-034, TICKET-055, TICKET-060: the
    /// ticket on another rail (`rails:move-ticket`), loose on the board
    /// (`rails:ticket-to-board`) or into a view that takes tickets
    /// (`rails:ticket-to-view`), out of its view if one held it, here at
    /// once and then in the core; a failure says why and the board as the
    /// core has it comes back. The ticket as the core has it after.
    pub(crate) fn land_ticket(
        &mut self,
        ticket: &BoardTicket,
        land: &Landing,
        cx: &mut Context<'_, Self>,
    ) -> Task<Result<BoardTicket, String>> {
        let now = crate::parity::now_ms(cx);
        if matches!(land, Landing::Back) {
            return Task::ready(Ok(ticket.clone()));
        }
        // The rail it goes to, if it goes onto one: it rides no arrow, it
        // glides there itself (RAIL-110).
        let to = match land {
            Landing::Rail(rail) => rail.clone(),
            _ => String::new(),
        };
        self.moments.carried(&ticket.id, &to);
        let here = land.clone();
        self.patch_ticket_here(
            &ticket.id,
            move |t| {
                // Its number comes from the core (TICKET-052).
                t.view = None;
                match &here {
                    Landing::Board(at) => outputs::went_loose(t, at.x, at.y),
                    Landing::Rail(rail) => outputs::moved_on(t, rail, now),
                    Landing::View { view, .. } => {
                        t.view = Some(view.clone());
                        t.rail = String::new();
                        t.x = None;
                        t.y = None;
                        t.since = now;
                    }
                    Landing::Back => {}
                }
            },
            cx,
        );
        let (nodus, rt) = (self.nodus(cx), crate::board::core_rt(cx));
        let (project_id, id, back) = (self.project_id.clone(), ticket.id.clone(), ticket.rail.clone());
        let land = land.clone();
        cx.spawn(async move |this, cx| {
            let pid = project_id.clone();
            let ticket_id = id.clone();
            let done = crate::board::on_core(&rt, async move {
                let rails = nodus.rails();
                match land {
                    Landing::Board(at) => rails.ticket_to_board(&pid, &ticket_id, at).await,
                    Landing::View { view, at } => rails.ticket_to_view(&pid, &ticket_id, &view, Some(at)).await,
                    _ => rails.move_ticket(&pid, &ticket_id, &to).await,
                }
            })
            .await;
            done.map_err(|err| {
                let message = err.ipc_message();
                let _ = this.update(cx, |c, cx| {
                    c.show_toast(message.clone(), cx);
                    c.moments.carried(&id, &back);
                    c.state.update(cx, |s, cx| s.load_board(&project_id, cx));
                });
                message
            })
        })
    }

    /// TICKET-026…TICKET-028: the lifted chip over the board, or the one
    /// gliding into its place, and the hint under a working one.
    pub(crate) fn render_lifted_ticket(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> Vec<AnyElement> {
        let now = Instant::now();
        let lifted = match &self.gesture {
            Gesture::TicketDrag {
                ticket,
                start,
                grab,
                pointer,
            } => self
                .lifted_box(ticket, *start, *grab, *pointer)
                .map(|r| (ticket.clone(), r, true)),
            _ => None,
        };
        let drawn = lifted.or_else(|| {
            let settle = self.rails.settle.clone()?;
            let Some(p) = settle.progress(now) else {
                self.rails.settle = None;
                return None;
            };
            let home = self.ticket_box(&settle.ticket)?;
            window.request_animation_frame();
            Some((settle.ticket, lerp_rect(settle.from, home, p), false))
        });
        let t = theme::tokens(cx);
        let vp = self.viewport;
        let z = vp.zoom as f32;
        let mut out: Vec<AnyElement> = Vec::new();
        if let Some((id, r, lifted)) = &drawn
            && let Some(tk) = self.ticket(id).cloned()
        {
            let look = ChipLook {
                lifted: *lifted || self.rails.settle.is_some(),
                size: Some((r.w as f32, r.h as f32)),
                ..ChipLook::default()
            };
            let chip = ticket::chip(&tk, look, z, &t, window, cx);
            out.push(
                div()
                    .id("lifted-ticket")
                    // VIEW-171: a live page under it is cut away there.
                    .occlude()
                    .absolute()
                    .left(px((vp.x + r.x * vp.zoom) as f32))
                    .top(px((vp.y + r.y * vp.zoom) as f32))
                    .w(px((r.w * vp.zoom) as f32))
                    .h(px((r.h * vp.zoom) as f32))
                    .font_family(fonts::UI)
                    .child(zoomed(z, div().relative().size_full().child(chip)))
                    .into_any_element(),
            );
        }
        // TICKET-060: one let go into a view whose page draws its tickets
        // fades out where it was let go.
        let fading = self.rails.fade.clone().and_then(|f| {
            let t = now.saturating_duration_since(f.start).as_secs_f32() / f.duration.as_secs_f32().max(1e-6);
            if t >= 1.0 {
                self.rails.fade = None;
                return None;
            }
            window.request_animation_frame();
            Some((f, 1.0 - motion::ease_out(t)))
        });
        if let Some((f, opacity)) = fading
            && let Some(tk) = self.ticket(&f.ticket).cloned()
        {
            let r = f.at;
            let look = ChipLook {
                lifted: true,
                size: Some((r.w as f32, r.h as f32)),
                ..ChipLook::default()
            };
            let chip = ticket::chip(&tk, look, z, &t, window, cx);
            out.push(
                div()
                    .id("fading-ticket")
                    // Over the live page it went into, as the lifted chip is.
                    .occlude()
                    .absolute()
                    .left(px((vp.x + r.x * vp.zoom) as f32))
                    .top(px((vp.y + r.y * vp.zoom) as f32))
                    .w(px((r.w * vp.zoom) as f32))
                    .h(px((r.h * vp.zoom) as f32))
                    .opacity(opacity)
                    .font_family(fonts::UI)
                    .child(zoomed(z, div().relative().size_full().child(chip)))
                    .into_any_element(),
            );
        }
        // TICKET-028: under the chip, wherever it's drawn.
        let hint = self
            .rails
            .held_hint
            .clone()
            .filter(|h| h.until.is_none_or(|until| now < until));
        if let Some(hint) = hint {
            let r = drawn
                .as_ref()
                .filter(|(id, ..)| id == &hint.ticket)
                .map(|(_, r, _)| *r)
                .or_else(|| self.ticket_box(&hint.ticket));
            if let Some(r) = r {
                let (cx_, below) = (vp.x + (r.x + r.w / 2.0) * vp.zoom, vp.y + (r.y + r.h) * vp.zoom + 6.0);
                out.push(
                    div()
                        .absolute()
                        .left(px((cx_ - 160.0) as f32))
                        .top(px(below as f32))
                        .w(px(320.))
                        .flex()
                        .justify_center()
                        .child(crate::components::tooltip::bubble(
                            t.dark,
                            held_words(self.ticket(&hint.ticket)),
                        ))
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// A ticket changed here at once, before the core has it: in what the
    /// board draws, and in the store's board it follows.
    fn patch_ticket_here(&mut self, id: &str, f: impl Fn(&mut BoardTicket), cx: &mut Context<'_, Self>) {
        for board in [self.board.as_mut(), self.source.as_mut()].into_iter().flatten() {
            if let Some(t) = board.tickets.iter_mut().find(|t| t.id == id) {
                f(t);
            }
        }
        self.rebuild(cx);
        self.state.update(cx, |s, cx| {
            if let Some(t) = s.board.as_mut().and_then(|b| b.tickets.iter_mut().find(|t| t.id == id)) {
                f(t);
                cx.notify();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_028_a_working_ticket_gives_only_a_little() {
        assert_eq!(held_give(0.0, 0.0), (0.0, 0.0));
        let (x, y) = held_give(30.0, 0.0);
        assert!(x > 0.0 && x < 30.0 && y == 0.0, "{x}");
        let (far, _) = held_give(10_000.0, 0.0);
        assert!(far <= HELD_GIVE && far > HELD_GIVE - 0.01);
        let (x, y) = held_give(-300.0, 400.0);
        assert!(x < 0.0 && y > 0.0 && x.hypot(y) < HELD_GIVE);
        // Pulled further, it gives more, never less.
        assert!(held_give(60.0, 0.0).0 > held_give(30.0, 0.0).0);
    }

    fn ticket(rail: &str, status: &str) -> BoardTicket {
        serde_json::from_value(serde_json::json!({
            "id": "t", "number": 41, "title": "Export", "brief": "Export it.", "source": { "kind": "you" },
            "rail": rail, "status": status, "since": 0, "createdAt": 0,
        }))
        .unwrap()
    }

    const CHIP: Rect = Rect {
        x: 612.4,
        y: -40.6,
        w: CHIP_W,
        h: CHIP_H,
    };

    #[test]
    fn ticket_030_let_go_over_open_board_it_lands_loose_where_it_is() {
        let t = ticket("code", "waiting");
        assert_eq!(
            landing(&t, CHIP, Under::Board),
            Landing::Board(Point { x: 612.0, y: -41.0 })
        );
        // Done or needing the user, it goes too: the same ticket, as it is.
        for status in ["done", "needsYou"] {
            assert!(matches!(
                landing(&ticket("code", status), CHIP, Under::Board),
                Landing::Board(_)
            ));
        }
        // Its own rail, the archive and the pad send it back (TICKET-028).
        assert_eq!(landing(&t, CHIP, Under::Rail("code".into())), Landing::Back);
        assert_eq!(landing(&t, CHIP, Under::Away), Landing::Back);
        // Another rail takes it (TICKET-027).
        assert_eq!(
            landing(&t, CHIP, Under::Rail("review".into())),
            Landing::Rail("review".into())
        );
    }

    #[test]
    fn ticket_028_a_working_ticket_always_goes_back() {
        let t = ticket("code", "working");
        for under in [Under::Board, Under::Away, Under::Rail("review".into())] {
            assert_eq!(landing(&t, CHIP, under), Landing::Back);
        }
    }

    #[test]
    fn ticket_038_a_loose_ticket_working_where_it_is_moves_only_on_the_board() {
        let t = ticket("", "working");
        assert_eq!(
            landing(&t, CHIP, Under::Board),
            Landing::Board(Point { x: 612.0, y: -41.0 })
        );
        for under in [Under::Away, Under::Rail("code".into())] {
            assert_eq!(landing(&t, CHIP, under), Landing::Back);
        }
    }

    #[test]
    fn ticket_055_a_held_ticket_lands_on_a_rail_on_the_board_or_back_in_its_view() {
        let mut t = ticket("", "waiting");
        t.view = Some("linear".into());
        // Any rail takes it into its queue.
        assert_eq!(
            landing(&t, CHIP, Under::Rail("code".into())),
            Landing::Rail("code".into())
        );
        // Open board, and a view other than its own, as a card is: loose there.
        for under in [Under::Board, Under::View("notes".into())] {
            assert_eq!(landing(&t, CHIP, under), Landing::Board(Point { x: 612.0, y: -41.0 }));
        }
        // Its own view, the archive and the pad send it back.
        for under in [Under::View("linear".into()), Under::Away] {
            assert_eq!(landing(&t, CHIP, under), Landing::Back);
        }
        // A done one dropped in a view stays done, and goes out the same way.
        let mut done = ticket("", "done");
        done.view = Some("linear".into());
        assert_eq!(
            landing(&done, CHIP, Under::Rail("review".into())),
            Landing::Rail("review".into())
        );
    }

    #[test]
    fn ticket_030_a_ticket_off_a_rail_over_a_view_lands_loose_there() {
        let t = ticket("code", "waiting");
        assert_eq!(
            landing(&t, CHIP, Under::View("linear".into())),
            Landing::Board(Point { x: 612.0, y: -41.0 })
        );
        // A loose one working where it is moves over a view too (TICKET-038).
        assert!(matches!(
            landing(&ticket("", "working"), CHIP, Under::View("linear".into())),
            Landing::Board(_)
        ));
    }

    #[test]
    fn ticket_060_ticket_061_a_view_that_takes_tickets_takes_one_that_isnt_working() {
        let into = Landing::View {
            view: "outbox".into(),
            at: Point {
                x: CHIP.x + CHIP_W / 2.0,
                y: CHIP.y + CHIP_H / 2.0,
            },
        };
        // Off a rail, loose, done or needing the user: into it, its chip's
        // centre for the page.
        for (rail, status) in [("code", "waiting"), ("", "waiting"), ("code", "done"), ("", "needsYou")] {
            assert_eq!(
                landing(&ticket(rail, status), CHIP, Under::Taker("outbox".into())),
                into
            );
        }
        // Out of another view too; its own view sends it back.
        let mut held = ticket("", "waiting");
        held.view = Some("linear".into());
        assert_eq!(landing(&held, CHIP, Under::Taker("outbox".into())), into);
        held.view = Some("outbox".into());
        assert_eq!(landing(&held, CHIP, Under::Taker("outbox".into())), Landing::Back);
        // TICKET-061: a working one on a rail goes back; one working where
        // it is moves on the board, as over any view.
        assert_eq!(
            landing(&ticket("code", "working"), CHIP, Under::Taker("outbox".into())),
            Landing::Back
        );
        assert_eq!(
            landing(&ticket("", "working"), CHIP, Under::Taker("outbox".into())),
            Landing::Board(Point { x: 612.0, y: -41.0 })
        );
        // A view that doesn't take tickets is open board (TICKET-055).
        assert!(matches!(
            landing(&ticket("code", "waiting"), CHIP, Under::View("notes".into())),
            Landing::Board(_)
        ));
    }

    #[test]
    fn ticket_034_a_loose_ticket_goes_onto_any_rail() {
        let t = ticket("", "waiting");
        // Into the queue of the rail it came from, or another.
        for rail in ["code", "review"] {
            assert_eq!(landing(&t, CHIP, Under::Rail(rail.into())), Landing::Rail(rail.into()));
        }
        // Moved on the board, it stays loose where it's let go.
        assert_eq!(
            landing(&t, CHIP, Under::Board),
            Landing::Board(Point { x: 612.0, y: -41.0 })
        );
        assert_eq!(landing(&t, CHIP, Under::Away), Landing::Back);
    }

    #[test]
    fn ticket_027_a_settling_chip_eases_into_its_place() {
        let now = Instant::now();
        let s = Settle {
            ticket: "t".into(),
            back: true,
            from: Rect {
                x: 0.0,
                y: 0.0,
                w: CHIP_W,
                h: CHIP_H,
            },
            start: now,
            duration: Duration::from_millis(SETTLE_MS),
        };
        assert_eq!(s.progress(now), Some(0.0));
        let half = s.progress(now + Duration::from_millis(SETTLE_MS / 2)).unwrap();
        assert!(half > 0.5, "ease out: past halfway at half the time ({half})");
        assert_eq!(s.progress(now + Duration::from_millis(SETTLE_MS)), None);
        let to = Rect {
            x: 100.0,
            y: 50.0,
            w: CHIP_W,
            h: CHIP_H,
        };
        assert_eq!(lerp_rect(s.from, to, 1.0), to);
    }
}
