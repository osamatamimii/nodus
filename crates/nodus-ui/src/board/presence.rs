//! Others on a server board (SRV-180…182): who's there, where their
//! pointers are, and following one of them.
//!
//! - [`Peers`] holds what the server last said of the board on show, each
//!   pointer gliding from where it was drawn to where it is now, the
//!   avatars of the people there, and whom this window follows.
//! - The canvas tells the server where this person is: at most every 50 ms,
//!   only when something changed, and the same again every 4 s so someone
//!   reading quietly stays on the board ([`BoardCanvas::share_presence`]).
//! - A pointer moving draws the canvas again each frame until it arrives,
//!   but only the canvas: what's notified is [`Peers`], which no node draws
//!   from, so the nodes keep their drawings (`node_view::partial_frame`).
//! - Following someone flies this viewport to theirs at each update, until
//!   this person pans, zooms or presses Esc.
//! - A server board's call (UI-343…UI-347): who's in each board's call, as
//!   its server last said (`ev:call`), and this app's own call from the
//!   core, levels and all, live here too, so a voice moving a ring redraws
//!   the title bar and not the board's nodes.
//! - The call's finishing touches: the pointer of someone talking glows
//!   under it with their voice (BOARD-198), someone's voice prompt marks
//!   their avatar (UI-348), and talking while muted says so under Mute
//!   (UI-349).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, BoxShadow, Context, Corners, Entity, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathBuilder, Rgba, StatefulInteractiveElement, Styled, Task, Window, canvas, deferred,
    div, point, px, size,
};
use nodus_core::PRESENCE_EVERY;
use nodus_core::{CallPhase, MICROPHONE_REFUSED, MyCall, Nodus};
use nodus_domain::{BoardPoint, CallPerson, CallRoster, Presence, ServerState, Viewport};

use super::canvas::BoardCanvas;
use super::hud::rgba_mix;
use super::viewport;
use crate::components::frosted::frosted;
use crate::components::icon::{Icon, icon};
use crate::components::tooltip::native_tooltip;
use crate::platform::Platform;
use crate::state::{AppState, Route};
use crate::theme::tokens::*;
use crate::theme::{self, fonts};

/// How long a pointer takes to glide to where the server last said it is:
/// a little over the 50 ms between updates, so a moving pointer never stops.
pub const GLIDE: Duration = Duration::from_millis(90);
/// How often an idle viewer says it's still there; the server drops a peer
/// after 10 s without a frame.
const KEEPALIVE: Duration = Duration::from_secs(4);
/// How long the members are trusted for avatars before an unknown login
/// asks for them again.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// How long following takes to catch up with each move.
const FOLLOW_MS: f64 = 120.0;
/// Avatars the title bar shows before `+N`.
const AVATARS_SHOWN: usize = 5;
/// How long the call socket reconnects before your avatar dims (UI-346).
const DIM_RECONNECTING_AFTER: Duration = Duration::from_secs(1);
/// How long a join's failure with no action to take stays (VOICE-034).
const NOTICE_FOR: Duration = Duration::from_millis(4200);
/// How far a ring swells at full voice, and how strong its swell's colour
/// is (UI-345).
const SWELL: f32 = 4.0;
const SWELL_ALPHA: f32 = 0.45;
/// What someone away from the board shows at (UI-345).
const AWAY_OPACITY: f32 = 0.45;
/// Below this, nobody is talking, so the chip shows no speaker (UI-346).
const TALKING: f32 = 0.05;
/// The glow under a talker's pointer (BOARD-198): a soft disc this wide at
/// 0.6 of it, growing to 1.4 of it at full voice, in their colour at this
/// strength, blurred this much, centred this far from the tip. Faint, as
/// the board's ambient motion is.
const GLOW: f32 = 30.0;
const GLOW_ALPHA: f32 = 0.24;
const GLOW_BLUR: f32 = 6.0;
const GLOW_AT: (f32, f32) = (3.0, 5.0);
/// The glow fades in up to this level, so it comes and goes with the voice.
const GLOW_FULL_FROM: f32 = 0.2;
/// How long `You’re muted` stays once you've stopped talking (UI-349).
const MUTED_HINT_FOR: Duration = Duration::from_secs(2);

/// A pointer on its way from where it was drawn to where it is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Glide {
    from: BoardPoint,
    to: BoardPoint,
    since: Instant,
}

impl Glide {
    /// Where it's drawn at `now`, and whether it's still on its way.
    fn at(&self, now: Instant) -> (BoardPoint, bool) {
        let t = now.saturating_duration_since(self.since).as_secs_f64() / GLIDE.as_secs_f64();
        if t >= 1.0 {
            return (self.to, false);
        }
        // Ease out: quick to start, settling at the end.
        let e = 1.0 - (1.0 - t).powi(3);
        let mix = |a: f64, b: f64| a + (b - a) * e;
        (
            BoardPoint {
                x: mix(self.from.x, self.to.x),
                y: mix(self.from.y, self.to.y),
            },
            true,
        )
    }
}

/// Someone else on the board.
#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub login: String,
    pub device: String,
    pub color: Hsla,
    /// What they look at: the flow point at the centre of their canvas, and
    /// their zoom.
    pub view: Option<Viewport>,
    cursor: Option<Glide>,
}

impl Peer {
    /// Their pointer at `now`, and whether it's still gliding there.
    fn cursor_at(&self, now: Instant) -> Option<(BoardPoint, bool)> {
        self.cursor.map(|glide| glide.at(now))
    }
}

/// Whom this window follows (SRV-182).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Following {
    pub project: String,
    pub login: String,
    pub device: String,
}

/// The driver's answer to the microphone check (D11): `false` stands in for
/// macOS refusing it, so Join's notice (UI-344) can be seen without
/// changing the Mac's privacy settings.
pub struct MicrophoneStub(pub bool);

impl gpui::Global for MicrophoneStub {}

/// What Join last said (UI-344), under the headphones button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallNotice {
    pub project: String,
    pub message: String,
    /// The microphone isn't allowed: VOICE-010's settings link goes with it,
    /// and it stays until it's dismissed.
    pub microphone: bool,
}

/// Who's on the board on show, as the server last said.
pub struct Peers {
    nodus: Nodus,
    boards: HashMap<String, Vec<Peer>>,
    /// Avatars by login: none for someone without one, or not found yet.
    avatars: HashMap<String, Option<PathBuf>>,
    /// When each server's members were last asked for, for their avatars.
    asked: HashMap<String, Instant>,
    following: Option<Following>,
    /// Each server board's call, as its server last said (SRV-192), by
    /// project.
    calls: HashMap<String, Vec<CallPerson>>,
    /// This app's call, from the core (UI-344).
    mine: Option<MyCall>,
    /// The board whose Join was just pressed, until the core answers: the
    /// spinner starts on the press.
    pressed: Option<String>,
    /// Since when the call socket has been getting back in.
    reconnecting_since: Option<Instant>,
    dim_later: Option<Task<()>>,
    /// Your login in the call, kept while its roster leaves you out to
    /// reconnect.
    my_login: Option<String>,
    notice: Option<CallNotice>,
    notice_timer: Option<Task<()>>,
    /// UI-349: `You’re muted` shows under Mute, and what takes it away once
    /// the talking stops.
    muted_hint: bool,
    muted_hint_timer: Option<Task<()>>,
}

impl Peers {
    pub fn new(nodus: Nodus) -> Self {
        Self {
            nodus,
            boards: HashMap::new(),
            avatars: HashMap::new(),
            asked: HashMap::new(),
            following: None,
            calls: HashMap::new(),
            mine: None,
            pressed: None,
            reconnecting_since: None,
            dim_later: None,
            my_login: None,
            notice: None,
            notice_timer: None,
            muted_hint: false,
            muted_hint_timer: None,
        }
    }

    /// Who's in a board's call, in the order they joined (SRV-192).
    pub fn call_people(&self, project: &str) -> &[CallPerson] {
        self.calls.get(project).map_or(&[], Vec::as_slice)
    }

    /// This app's call, or the one it's joining (UI-344).
    pub fn my_call(&self) -> Option<&MyCall> {
        self.mine.as_ref()
    }

    /// Whether this app is joining `project`'s call: Join pressed, and not
    /// in yet.
    pub fn joining(&self, project: &str) -> bool {
        self.pressed.as_deref() == Some(project)
            || self
                .mine
                .as_ref()
                .is_some_and(|c| c.project_id == project && c.phase == CallPhase::Joining)
    }

    /// What Join last said on `project`'s board.
    pub fn notice(&self, project: &str) -> Option<&CallNotice> {
        self.notice.as_ref().filter(|n| n.project == project)
    }

    /// SRV-192: who's in a board's call now.
    pub fn heard_call(&mut self, roster: CallRoster, server: Option<&str>, cx: &mut Context<'_, Self>) {
        if let Some(server) = server {
            self.want_avatars(server, roster.people.iter().map(|p| p.login.as_str()), cx);
        }
        self.calls.insert(roster.project, roster.people);
        self.learn_my_login();
        cx.notify();
    }

    /// Boards whose server went away: their calls aren't known until it's back.
    pub fn forget_calls(&mut self, projects: &[String], cx: &mut Context<'_, Self>) {
        let before = self.calls.len();
        self.calls.retain(|project, _| !projects.contains(project));
        if self.calls.len() != before {
            cx.notify();
        }
    }

    /// The core's word on this app's call (UI-344…UI-346).
    pub fn set_my_call(&mut self, call: Option<MyCall>, cx: &mut Context<'_, Self>) {
        if self.mine == call {
            return;
        }
        let reconnecting = call.as_ref().is_some_and(|c| c.phase == CallPhase::Reconnecting);
        if !reconnecting {
            self.reconnecting_since = None;
            self.dim_later = None;
        } else if self.reconnecting_since.is_none() {
            self.reconnecting_since = Some(Instant::now());
            self.dim_later = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(DIM_RECONNECTING_AFTER).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
        if call.as_ref().map(|c| &c.project_id) != self.mine.as_ref().map(|c| &c.project_id) {
            self.my_login = None;
        }
        self.mine = call;
        self.learn_my_login();
        self.hint_muted_talk(cx);
        cx.notify();
    }

    /// UI-349: whether `You’re muted` shows under Mute.
    pub fn muted_hint(&self) -> bool {
        self.muted_hint
    }

    /// UI-349: talking muted, as the voice unit hears it (VOICE-057), shows
    /// the hint at once; it goes [`MUTED_HINT_FOR`] after the talking
    /// stops, or at once on unmuting or leaving.
    fn hint_muted_talk(&mut self, cx: &mut Context<'_, Self>) {
        let call = self.mine.as_ref();
        let muted = call.is_some_and(|c| c.muted);
        if muted && call.is_some_and(|c| c.talking_while_muted == Some(true)) {
            self.muted_hint = true;
            self.muted_hint_timer = None;
        } else if !muted {
            self.muted_hint = false;
            self.muted_hint_timer = None;
        } else if self.muted_hint && self.muted_hint_timer.is_none() {
            self.muted_hint_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(MUTED_HINT_FOR).await;
                let _ = this.update(cx, |peers, cx| {
                    peers.muted_hint = false;
                    peers.muted_hint_timer = None;
                    cx.notify();
                });
            }));
        }
    }

    /// Your login, from the call's roster by your slot.
    fn learn_my_login(&mut self) {
        let Some(call) = &self.mine else {
            return;
        };
        let Some(slot) = call.slot else {
            return;
        };
        if let Some(person) = self.call_people(&call.project_id).iter().find(|p| p.slot == slot) {
            self.my_login = Some(person.login.clone());
        }
    }

    /// Whether your avatar shows as reconnecting: the call socket has been
    /// getting back in for a second (UI-346).
    fn reconnecting_long(&self) -> bool {
        self.reconnecting_since
            .is_some_and(|since| since.elapsed() >= DIM_RECONNECTING_AFTER)
    }

    /// UI-344: Join pressed on `project`'s board.
    pub fn join_call(&mut self, project: &str, cx: &mut Context<'_, Self>) {
        self.notice = None;
        self.notice_timer = None;
        // The driver's stand-in for macOS saying no (D11).
        if cx.try_global::<MicrophoneStub>().is_some_and(|stub| !stub.0) {
            self.show_notice(project.to_owned(), MICROPHONE_REFUSED.to_owned(), cx);
            cx.notify();
            return;
        }
        self.pressed = Some(project.to_owned());
        cx.notify();
        let (nodus, project) = (self.nodus.clone(), project.to_owned());
        cx.spawn(async move |this, cx| {
            let joined = nodus.calls().join(&project).await;
            let _ = this.update(cx, |peers, cx| {
                if peers.pressed.as_deref() == Some(project.as_str()) {
                    peers.pressed = None;
                }
                match joined {
                    // 29 USAGE-157: once it's joined.
                    Ok(_) => {
                        let (feature, via) = (crate::usage::Feature::CallJoin, crate::usage::Via::Button);
                        crate::usage::used(&peers.nodus, Some(&project), feature, via, None);
                    }
                    Err(err) => peers.show_notice(project, err.message, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Why Join didn't get in, under the button; gone after 4.2 s unless
    /// it's the microphone (VOICE-034).
    fn show_notice(&mut self, project: String, message: String, cx: &mut Context<'_, Self>) {
        let microphone = message == MICROPHONE_REFUSED;
        self.notice = Some(CallNotice {
            project,
            message,
            microphone,
        });
        self.notice_timer = (!microphone).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NOTICE_FOR).await;
                let _ = this.update(cx, |peers, cx| {
                    peers.notice = None;
                    cx.notify();
                });
            })
        });
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<'_, Self>) {
        if self.notice.take().is_some() {
            self.notice_timer = None;
            cx.notify();
        }
    }

    /// UI-345: Mute and Unmute.
    pub fn toggle_mute(&self) {
        if let Some(call) = &self.mine {
            self.nodus.calls().set_muted(!call.muted);
        }
    }

    /// UI-347: Leave.
    pub fn leave_call(&mut self, cx: &mut Context<'_, Self>) {
        self.nodus.calls().leave();
        self.pressed = None;
        cx.notify();
    }

    /// Everyone else on a board, each device once, in the order they came.
    pub fn on_board(&self, project: &str) -> &[Peer] {
        self.boards.get(project).map_or(&[], Vec::as_slice)
    }

    /// Everyone else on a board, each person once (their first device).
    pub fn people(&self, project: &str) -> Vec<&Peer> {
        let mut people: Vec<&Peer> = Vec::new();
        for peer in self.on_board(project) {
            if !people.iter().any(|p| p.login == peer.login) {
                people.push(peer);
            }
        }
        people
    }

    pub fn avatar(&self, login: &str) -> Option<PathBuf> {
        self.avatars.get(login).cloned().flatten()
    }

    /// Whom this window follows on `project`.
    pub fn following(&self, project: &str) -> Option<&Following> {
        self.following.as_ref().filter(|f| f.project == project)
    }

    /// Follows someone on `project`, or stops when it already did.
    pub fn toggle_follow(&mut self, project: &str, peer: &Peer, cx: &mut Context<'_, Self>) {
        let same = self
            .following(project)
            .is_some_and(|f| f.login == peer.login && f.device == peer.device);
        self.following = (!same).then(|| Following {
            project: project.to_owned(),
            login: peer.login.clone(),
            device: peer.device.clone(),
        });
        cx.notify();
    }

    /// Stops following; whether it was.
    pub fn unfollow(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let was = self.following.take().is_some();
        if was {
            cx.notify();
        }
        was
    }

    /// The server's `ev:presence` for a board on show, from `server`.
    pub fn heard(&mut self, presence: Presence, server: Option<&str>, cx: &mut Context<'_, Self>) {
        let now = Instant::now();
        let before = self.boards.remove(&presence.project).unwrap_or_default();
        let peers: Vec<Peer> = presence
            .peers
            .into_iter()
            .map(|peer| {
                let was = before.iter().find(|p| p.login == peer.login && p.device == peer.device);
                // From where it's drawn now, unless it has just come onto the board.
                let cursor = peer.cursor.map(|to| match was.and_then(|p| p.cursor) {
                    Some(glide) if glide.to == to => glide,
                    Some(glide) => Glide {
                        from: glide.at(now).0,
                        to,
                        since: now,
                    },
                    None => Glide {
                        from: to,
                        to,
                        since: now,
                    },
                });
                Peer {
                    color: color_of(&peer.color),
                    login: peer.login,
                    device: peer.device,
                    view: peer.viewport,
                    cursor,
                }
            })
            .collect();
        // The one followed left.
        if self
            .following(&presence.project)
            .is_some_and(|f| !peers.iter().any(|p| p.login == f.login && p.device == f.device))
        {
            self.following = None;
        }
        if let Some(server) = server {
            self.want_avatars(server, peers.iter().map(|p| p.login.as_str()), cx);
        }
        self.boards.insert(presence.project, peers);
        cx.notify();
    }

    /// The boards left, or whose server went away: nobody there any more.
    pub fn forget(&mut self, projects: &[String], cx: &mut Context<'_, Self>) {
        let mut changed = false;
        for project in projects {
            changed |= self.boards.remove(project).is_some();
        }
        if self.following.as_ref().is_some_and(|f| projects.contains(&f.project)) {
            self.following = None;
            changed = true;
        }
        // UI-344: Join's notice goes with its board.
        if self.notice.as_ref().is_some_and(|n| projects.contains(&n.project)) {
            self.notice = None;
            self.notice_timer = None;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Fetches the avatars of logins it hasn't seen, through the server's
    /// members and the core's avatar cache (SRV-045), as Settings → Servers
    /// shows them: for the people on a board, and the senders in a
    /// transcript (SRV-142).
    pub fn want_avatars<'a>(
        &mut self,
        server: &str,
        logins: impl IntoIterator<Item = &'a str>,
        cx: &mut Context<'_, Self>,
    ) {
        let unknown = logins.into_iter().any(|login| !self.avatars.contains_key(login));
        let recent = self.asked.get(server).is_some_and(|at| at.elapsed() < ASK_AGAIN);
        if !unknown || recent {
            return;
        }
        self.asked.insert(server.to_owned(), Instant::now());
        let (nodus, server) = (self.nodus.clone(), server.to_owned());
        cx.spawn(async move |this, cx| {
            let Ok(members) = nodus.servers().members(&server).await else {
                return;
            };
            for member in members {
                let file = match &member.avatar_url {
                    Some(url) => nodus.servers().avatar(url).await,
                    None => None,
                };
                let ok = this.update(cx, |peers, cx| {
                    peers.avatars.insert(member.login, file);
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

/// `#rrggbb` as a colour; grey when it isn't one.
fn color_of(hex: &str) -> Hsla {
    hex.strip_prefix('#')
        .filter(|h| h.len() == 6)
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .map_or_else(|| gpui::rgb(0x8b_8d_98).into(), |rgb| gpui::rgb(rgb).into())
}

/// What this window last told the server, and what keeps it told.
#[derive(Default)]
pub(crate) struct PresenceOut {
    last: Option<(Option<BoardPoint>, Option<Viewport>)>,
    sent_at: Option<Instant>,
    pending: Option<Task<()>>,
    keepalive: Option<Task<()>>,
    left: Option<Leave>,
    /// The view of the one followed this window last flew to.
    followed: Option<Viewport>,
    /// The viewport is moving because it follows someone, not because
    /// this person moved it.
    following_moves: bool,
}

/// Takes this window off the board when the board goes.
struct Leave {
    nodus: Nodus,
    project_id: String,
}

impl Drop for Leave {
    fn drop(&mut self) {
        self.nodus.board().leave(&self.project_id);
    }
}

impl BoardCanvas {
    /// The flow point at the centre of the canvas, and the zoom: what this
    /// person looks at, as followers see it.
    fn view_centre(&self) -> Option<Viewport> {
        let (w, h) = self.canvas_size();
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let (x, y) = viewport::to_flow(self.viewport, w / 2.0, h / 2.0);
        Some(Viewport {
            x,
            y,
            zoom: self.viewport.zoom,
        })
    }

    /// SRV-180: tells the server where this person is on a server board,
    /// when that changed: at once, or once 50 ms have passed since the last
    /// time.
    pub(crate) fn share_presence(&mut self, cx: &mut Context<'_, Self>) {
        if self.board.is_none() || self.read_only() || !self.on_server(cx) {
            return;
        }
        let cursor = self.pointer.filter(|p| self.bounds.contains(p)).map(|p| {
            let at = self.to_flow(p);
            BoardPoint { x: at.x, y: at.y }
        });
        let now = (cursor, self.view_centre());
        if self.presence.last == Some(now) {
            return;
        }
        if let Some(sent) = self.presence.sent_at.filter(|at| at.elapsed() < PRESENCE_EVERY) {
            if self.presence.pending.is_none() {
                let wait = PRESENCE_EVERY.saturating_sub(sent.elapsed());
                self.presence.pending = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |c, cx| {
                        c.presence.pending = None;
                        c.share_presence(cx);
                    });
                }));
            }
            return;
        }
        self.send_presence(now, cx);
    }

    fn send_presence(&mut self, (cursor, view): (Option<BoardPoint>, Option<Viewport>), cx: &mut Context<'_, Self>) {
        let nodus = self.state.read(cx).nodus.clone();
        nodus.board().presence(&self.project_id, cursor, view);
        self.presence.last = Some((cursor, view));
        self.presence.sent_at = Some(Instant::now());
        if self.presence.left.is_none() {
            self.presence.left = Some(Leave {
                nodus,
                project_id: self.project_id.clone(),
            });
        }
        if self.presence.keepalive.is_none() {
            self.presence.keepalive = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(KEEPALIVE).await;
                    let again = this.update(cx, |c, cx| {
                        if let Some(last) = c.presence.last {
                            c.send_presence(last, cx);
                        }
                    });
                    if again.is_err() {
                        return;
                    }
                }
            }));
        }
    }

    fn peers(&self, cx: &App) -> Entity<Peers> {
        self.state.read(cx).peers.clone()
    }

    /// SRV-182: flies to the view of the one followed when it moved.
    pub(crate) fn follow_step(&mut self, cx: &mut Context<'_, Self>) {
        let peers = self.peers(cx);
        let view = {
            let peers = peers.read(cx);
            let Some(following) = peers.following(&self.project_id) else {
                self.presence.followed = None;
                return;
            };
            peers
                .on_board(&self.project_id)
                .iter()
                .find(|p| p.login == following.login && p.device == following.device)
                .and_then(|p| p.view)
        };
        let Some(view) = view.filter(|v| self.presence.followed != Some(*v)) else {
            return;
        };
        self.presence.followed = Some(view);
        let (w, h) = self.canvas_size();
        let to = Viewport {
            x: w / 2.0 - view.x * view.zoom,
            y: h / 2.0 - view.y * view.zoom,
            zoom: view.zoom,
        };
        self.presence.following_moves = true;
        self.fly_to(to, FOLLOW_MS, cx);
        self.presence.following_moves = false;
    }

    /// SRV-182: this person moved the viewport themselves: following stops.
    /// Whether it was following.
    pub(crate) fn stop_following(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if self.presence.following_moves {
            return false;
        }
        let peers = self.peers(cx);
        if peers.read(cx).following(&self.project_id).is_none() {
            return false;
        }
        self.presence.followed = None;
        peers.update(cx, Peers::unfollow)
    }

    /// The others' pointers, each in its colour with its login, over the
    /// nodes and the ink, and a glow under the pointer of someone talking
    /// in this app's call (BOARD-198). A gliding one asks for the next
    /// frame for [`Peers`] alone; so do the call's levels.
    pub(crate) fn render_cursors(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let peers = self.peers(cx);
        let now = Instant::now();
        let (w, h) = self.canvas_size();
        let mut gliding = false;
        let read = peers.read(cx);
        let talking = talking_in(read.my_call(), read.call_people(&self.project_id), &self.project_id);
        let cursors: Vec<(f32, f32, Hsla, String, f32)> = read
            .on_board(&self.project_id)
            .iter()
            .filter_map(|peer| {
                let (at, moving) = peer.cursor_at(now)?;
                gliding |= moving;
                let (x, y) = viewport::to_screen(self.viewport, at.x, at.y);
                let shown = (-40.0..w + 40.0).contains(&x) && (-40.0..h + 40.0).contains(&y);
                let level = talking
                    .iter()
                    .find(|(login, device, _)| *login == peer.login && *device == peer.device)
                    .map_or(0.0, |(_, _, level)| *level);
                shown.then(|| (x as f32, y as f32, peer.color, peer.login.clone(), level))
            })
            .collect();
        if gliding {
            let id = peers.entity_id();
            window.on_next_frame(move |_, cx| cx.notify(id));
        }
        if cursors.is_empty() {
            return None;
        }
        let arrows = cursors
            .iter()
            .map(|(x, y, color, _, level)| (*x, *y, *color, *level))
            .collect::<Vec<_>>();
        let pointers = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                // Every glow under every pointer.
                for (x, y, color, level) in &arrows {
                    if *level > 0.0 {
                        paint_glow(window, bounds.origin + point(px(*x), px(*y)), *color, *level);
                    }
                }
                for (x, y, color, _) in &arrows {
                    paint_pointer(window, bounds.origin + point(px(*x), px(*y)), *color);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let labels = cursors.into_iter().map(|(x, y, color, login, _)| {
            div()
                .absolute()
                .left(px(x + 11.))
                .top(px(y + 17.))
                .h(px(18.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .bg(color)
                .font_family(fonts::UI)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(gpui::white())
                .whitespace_nowrap()
                .child(login)
        });
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(pointers)
                .children(labels)
                .into_any_element(),
        )
    }

    /// SRV-182: the board framed in the colour of the one followed, and
    /// `Following @login` at its top right; a click there stops.
    pub(crate) fn render_following(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        let peers = self.peers(cx);
        let (login, color) = {
            let read = peers.read(cx);
            let following = read.following(&self.project_id)?;
            let color = read
                .on_board(&self.project_id)
                .iter()
                .find(|p| p.login == following.login)
                .map(|p| p.color)?;
            (following.login.clone(), color)
        };
        let t = theme::tokens(cx);
        let me = cx.entity().downgrade();
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .border_2()
                .border_color(color)
                .child(
                    div()
                        .id("board-following")
                        .absolute()
                        .top(px(12.))
                        .right(px(14.))
                        .occlude()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .h(px(30.))
                        .pl(px(10.))
                        .pr(px(12.))
                        .rounded(px(10.))
                        .border_2()
                        .border_color(color)
                        .map(|d| frosted(d, rgba_mix(t.bg_elevated, 0.86), 20., 1.6))
                        .shadow(t.md())
                        .font_family(fonts::UI)
                        .text_size(TEXT_SM)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text_primary)
                        .cursor_pointer()
                        .tooltip(native_tooltip("Stop following (Esc)".into()))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            if let Some(c) = me.upgrade() {
                                c.update(cx, |c, cx| {
                                    c.stop_following(cx);
                                });
                            }
                        })
                        .child(div().size(px(8.)).rounded_full().bg(color))
                        .child(format!("Following @{login}")),
                )
                .into_any_element(),
        )
    }
}

/// BOARD-198: who's talking in `call`, this app's, on `project`'s board,
/// whose `people` are in it, each device once with their level: nobody
/// unless this app is in that call.
fn talking_in(call: Option<&MyCall>, people: &[CallPerson], project: &str) -> Vec<(String, String, f32)> {
    let Some(call) = call.filter(|c| c.project_id == project && c.phase != CallPhase::Joining) else {
        return Vec::new();
    };
    people
        .iter()
        .filter(|p| Some(p.slot) != call.slot)
        .map(|p| (p.login.clone(), p.device.clone(), call.level(p.slot)))
        .filter(|(_, _, level)| *level > TALKING)
        .collect()
}

/// BOARD-198: how wide a glow is at `level` (0–1), and how strong its
/// colour.
fn glow(level: f32) -> (f32, f32) {
    let level = level.clamp(0.0, 1.0);
    let across = GLOW * (0.6 + 0.8 * level);
    (across, GLOW_ALPHA * (level / GLOW_FULL_FROM).min(1.0))
}

/// BOARD-198: a soft disc in `color` under a pointer whose tip is at `tip`,
/// sized by `level` (0–1), and fading in with it.
fn paint_glow(window: &mut Window, tip: gpui::Point<gpui::Pixels>, color: Hsla, level: f32) {
    let (across, alpha) = glow(level);
    let centre = tip + point(px(GLOW_AT.0), px(GLOW_AT.1));
    window.paint_drop_shadows(
        Bounds::centered_at(centre, size(px(across), px(across))),
        Corners::all(px(across / 2.)),
        &[BoxShadow {
            color: color.opacity(alpha),
            offset: point(px(0.), px(0.)),
            blur_radius: px(GLOW_BLUR),
            spread_radius: px(0.),
            inset: false,
        }],
    );
}

/// An arrow pointer with its tip at `tip`: filled in `color`, edged white.
fn paint_pointer(window: &mut Window, tip: gpui::Point<gpui::Pixels>, color: Hsla) {
    const SHAPE: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.0, 16.0),
        (4.4, 12.2),
        (7.2, 18.4),
        (9.8, 17.2),
        (7.1, 11.2),
        (12.6, 11.2),
    ];
    let at = |(x, y): (f32, f32)| tip + point(px(x), px(y));
    let mut fill = PathBuilder::fill();
    let mut edge = PathBuilder::stroke(px(1.5));
    fill.move_to(at(SHAPE[0]));
    edge.move_to(at(SHAPE[0]));
    for corner in &SHAPE[1..] {
        fill.line_to(at(*corner));
        edge.line_to(at(*corner));
    }
    fill.close();
    edge.close();
    if let Ok(path) = edge.build() {
        window.paint_path(path, gpui::white());
    }
    if let Ok(path) = fill.build() {
        window.paint_path(path, color);
    }
}

/// UI-343: the headphones button as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JoinButton {
    /// How many are in the board's call; none shows no number.
    count: usize,
    tip: String,
    enabled: bool,
    /// Joining: a spinner in place of the headphones.
    spinning: bool,
}

/// UI-343: the headphones button on a server board whose server says
/// `calls` and is connected; none elsewhere.
fn join_button_state(
    server: Option<&nodus_domain::ServerInfo>,
    people: &[CallPerson],
    joining: bool,
    mac: bool,
) -> Option<JoinButton> {
    server.filter(|s| s.calls && s.state == ServerState::Connected)?;
    let count = people.len();
    let (tip, enabled, spinning) = if !mac {
        ("Calls are on the Mac for now".to_owned(), false, false)
    } else if joining {
        ("Joining the call…".to_owned(), false, true)
    } else if count >= nodus_core::CALL_LIMIT {
        (nodus_core::CALL_FULL.to_owned(), false, false)
    } else if count == 0 {
        ("Join the call · nobody’s in it yet".to_owned(), true, false)
    } else {
        let logins: Vec<&str> = people.iter().map(|p| p.login.as_str()).collect();
        (format!("Join the call · {}", logins.join(", ")), true, false)
    };
    Some(JoinButton {
        count,
        tip,
        enabled,
        spinning,
    })
}

/// UI-345: what an in-call avatar's tooltip says of someone who isn't on
/// the board: the board they're on, by its name here.
fn away_tip(person: &CallPerson, names: &HashMap<String, String>) -> String {
    match person.board.as_deref() {
        Some(board) => match names.get(board) {
            Some(name) => format!("@{} · in the call from {name}", person.login),
            None => format!("@{} · in the call from another board", person.login),
        },
        None => format!("@{} · in the call, not on a board", person.login),
    }
}

/// What clicking an avatar does.
type FaceClick = Box<dyn Fn(&mut App)>;

/// One avatar in the title bar (UI-334, UI-345).
struct Face {
    login: String,
    color: Hsla,
    tip: String,
    /// Away from the board, or your own while reconnecting.
    dim: bool,
    /// The one followed: its ring filled.
    filled: bool,
    /// Their voice, 0–1: the ring swells with it.
    level: f32,
    /// Their voice prompt is recording (UI-348): a mark instead of the swell.
    prompting: bool,
    /// Following them, for someone on the board.
    on_click: Option<FaceClick>,
}

impl Face {
    /// UI-348: talking to Claude: the mark, and the tooltip saying so.
    fn talking_to_claude(mut self) -> Self {
        self.prompting = true;
        self.tip.push_str(" · talking to Claude");
        self
    }
}

/// A ring `width` wide just outside a circle `size` across, in `color`: a
/// voice's swell. GPUI's shadows keep their box's corner radius as they
/// spread, which would square a round one off.
fn swell(size: f32, width: f32, color: Hsla) -> impl IntoElement {
    div()
        .absolute()
        .top(px(-width))
        .left(px(-width))
        .size(px(size + 2. * width))
        .rounded_full()
        .border(px(width))
        .border_color(color)
}

/// UI-348: a voice prompt recording: a speech bubble on the title bar's
/// surface, over the avatar's bottom right.
fn claude_mark(t: Tokens) -> impl IntoElement {
    div()
        .absolute()
        .right(px(-4.))
        .bottom(px(-4.))
        .flex()
        .items_center()
        .justify_center()
        .size(px(13.))
        .rounded_full()
        .bg(t.titlebar_surface)
        .child(icon(Icon::MessageSquare, 9., 2., t.text_secondary))
}

fn face(id: (&'static str, usize), first: bool, f: Face, file: Option<PathBuf>, t: Tokens) -> AnyElement {
    // The avatar, 1.5px in, and its 2px ring.
    const SIZE: f32 = 20. + 2. * (1.5 + 2.);
    let halo = (f.level > 0.0 && !f.prompting).then(|| swell(SIZE, f.level * SWELL, f.color.opacity(SWELL_ALPHA)));
    div()
        .id(id)
        .relative()
        .flex_none()
        .when(!first, |d| d.ml(px(-4.)))
        .when(f.dim, |d| d.opacity(AWAY_OPACITY))
        .tooltip(native_tooltip(f.tip.into()))
        .when_some(f.on_click, |d, click| {
            d.cursor_pointer().on_click(move |_, _, cx| click(cx))
        })
        .children(halo)
        .child(
            div()
                .p(px(1.5))
                .rounded_full()
                .border_2()
                .border_color(f.color)
                .when(f.filled, |d| d.bg(f.color))
                .child(crate::servers::avatar(&f.login, file, 20., t)),
        )
        .when(f.prompting, |d| d.child(claude_mark(t)))
        .into_any_element()
}

/// A presence avatar: tooltip and click follow them (UI-334).
fn follow_face(peers: &Entity<Peers>, project: &str, peer: &Peer, followed: Option<&str>, level: f32) -> Face {
    let following = followed == Some(peer.login.as_str());
    let tip = if following {
        format!("@{} · Stop following", peer.login)
    } else {
        format!("@{} · Follow", peer.login)
    };
    let (peers, project, them) = (peers.clone(), project.to_owned(), peer.clone());
    Face {
        login: peer.login.clone(),
        color: peer.color,
        tip,
        dim: false,
        filled: following,
        level,
        prompting: false,
        on_click: Some(Box::new(move |cx: &mut App| {
            peers.update(cx, |p, cx| p.toggle_follow(&project, &them, cx));
        })),
    }
}

/// A round icon button of the call's (UI-343, UI-345): `size` tall, with
/// room for a count after the icon.
fn call_button(
    id: &'static str,
    glyph: Icon,
    size: f32,
    color: Rgba,
    tip: String,
    t: Tokens,
) -> gpui::Stateful<gpui::Div> {
    let (hover, pressed) = (t.bg_hover, t.bg_pressed);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(3.))
        .h(px(size))
        .min_w(px(size))
        .px(px(3.))
        .rounded(px(5.))
        .font_family(fonts::UI)
        .text_size(TEXT_XS)
        .font_features(fonts::tabular())
        .text_color(color)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .tooltip(native_tooltip(tip.into()))
        .child(icon(glyph, 14., 2., color))
}

/// UI-345: Mute, a mic; red mic-off while muted.
fn mute_button(id: &'static str, size: f32, muted: bool, peers: &Entity<Peers>, t: Tokens) -> AnyElement {
    let (glyph, color, tip) = if muted {
        (Icon::MicOff, t.status_waiting, "Unmute")
    } else {
        (Icon::Mic, t.text_secondary, "Mute")
    };
    let peers = peers.clone();
    call_button(id, glyph, size, color, tip.to_owned(), t)
        .on_click(move |_, _, cx| peers.read(cx).toggle_mute())
        .into_any_element()
}

/// UI-349: `You’re muted` hanging 8px under a Mute button `size` tall,
/// centred under it, while `show`. It takes no clicks.
fn with_muted_hint(button: AnyElement, size: f32, show: bool, t: Tokens) -> AnyElement {
    if !show {
        return button;
    }
    let pill = div()
        .id("titlebar-call-muted")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(28.))
        .pl(px(9.))
        .pr(px(11.))
        .rounded(px(14.))
        .map(|d| frosted(d, rgba_mix(t.bg_elevated, 0.86), 20., 1.6))
        .shadow(t.md())
        .font_family(fonts::UI)
        .text_size(TEXT_SM)
        .text_color(t.text_primary)
        .whitespace_nowrap()
        .child(icon(Icon::MicOff, 13., 2., t.status_waiting))
        .child("You’re muted");
    // As wide as the button: the pill overflows it evenly on both sides.
    let hint = div()
        .absolute()
        .top(px(size + 8.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(pill);
    div()
        .relative()
        .flex_none()
        .child(button)
        .child(deferred(hint).with_priority(50))
        .into_any_element()
}

/// UI-345: Leave, a red phone.
fn leave_button(id: &'static str, size: f32, peers: &Entity<Peers>, t: Tokens) -> AnyElement {
    let peers = peers.clone();
    call_button(
        id,
        Icon::PhoneOff,
        size,
        t.status_waiting,
        "Leave the call".to_owned(),
        t,
    )
    .on_click(move |_, _, cx| peers.update(cx, Peers::leave_call))
    .into_any_element()
}

/// UI-343, UI-344: the headphones button, and Join's notice under it.
fn join_button(
    project: &str,
    button: JoinButton,
    notice: Option<CallNotice>,
    peers: &Entity<Peers>,
    cx: &App,
) -> AnyElement {
    let t = theme::tokens(cx);
    let glyph = if button.spinning {
        crate::board::overlays::spinner("titlebar-call-joining", 14., 2., t.text_secondary, cx)
    } else {
        icon(Icon::Headphones, 14., 2., t.text_secondary).into_any_element()
    };
    let (hover, pressed) = (t.bg_hover, t.bg_pressed);
    let join = {
        let (peers, project) = (peers.clone(), project.to_owned());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            peers.update(cx, |p, cx| p.join_call(&project, cx));
        }
    };
    div()
        .relative()
        .flex_none()
        .child(
            div()
                .id("titlebar-call-join")
                .flex()
                .items_center()
                .justify_center()
                .gap(px(3.))
                .h(px(22.))
                .min_w(px(22.))
                .px(px(3.))
                .rounded(px(5.))
                .font_family(fonts::UI)
                .text_size(TEXT_XS)
                .font_features(fonts::tabular())
                .text_color(t.text_secondary)
                .when(!button.enabled && !button.spinning, |d| d.opacity(0.45))
                .when(button.enabled, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .active(move |s| s.bg(pressed))
                        .on_click(join)
                })
                .tooltip(native_tooltip(button.tip.into()))
                .child(glyph)
                .when(button.count > 0, |d| d.child(button.count.to_string())),
        )
        .when_some(notice, |d, notice| {
            d.child(deferred(notice_row(notice, peers, t)).with_priority(50))
        })
        .into_any_element()
}

/// UI-344: why Join didn't get in, hanging 8px under the headphones, right
/// edges lined up, in VOICE-040's look: the microphone refused comes with
/// VOICE-010's settings link.
fn notice_row(notice: CallNotice, peers: &Entity<Peers>, t: Tokens) -> impl IntoElement {
    let (hover, pressed) = (t.bg_hover, t.bg_pressed);
    let settings = notice.microphone.then(|| {
        let peers = peers.clone();
        div()
            .id("titlebar-call-settings")
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .px(px(8.))
            .rounded(px(6.))
            .border(px(0.5))
            .border_color(t.border_strong)
            .bg(t.bg_elevated)
            .shadow(t.sm())
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .on_click(move |_, _, cx| {
                let nodus = peers.read(cx).nodus.clone();
                cx.spawn(async move |_| nodus.voice().open_microphone_settings().await)
                    .detach();
            })
            .child(nodus_voice::controller::MICROPHONE_SETTINGS_LABEL)
    });
    let dismiss = {
        let peers = peers.clone();
        div()
            .id("titlebar-call-dismiss")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded_full()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .tooltip(native_tooltip("Dismiss".into()))
            .on_click(move |_, _, cx| peers.update(cx, Peers::dismiss_notice))
            .child(icon(Icon::X, 13., 2., t.text_secondary))
    };
    div()
        .id("titlebar-call-notice")
        .occlude()
        .absolute()
        .top(px(30.))
        .right_0()
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(36.))
        .py(px(6.))
        .pr(px(6.))
        .pl(px(12.))
        .rounded(px(18.))
        .map(|d| frosted(d, rgba_mix(t.bg_elevated, 0.86), 20., 1.6))
        .shadow(t.md())
        .font_family(fonts::UI)
        .text_size(TEXT_SM)
        .text_color(t.text_primary)
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icon(Icon::CircleAlert, 14., 2., t.status_waiting))
        .child(notice.message)
        .children(settings)
        .child(dismiss)
}

/// UI-346: in a call away from its board (another board, or the grid):
/// `On call · <board>` with the loudest speaker's dot, Mute and Leave.
fn away_chip(
    call: &MyCall,
    board: &str,
    speaker: Option<(Hsla, f32)>,
    muted_hint: bool,
    peers: &Entity<Peers>,
    state: &Entity<AppState>,
    t: Tokens,
) -> AnyElement {
    let who = match speaker {
        Some((color, level)) => div()
            .relative()
            .size(px(8.))
            .flex_none()
            .rounded_full()
            .bg(color)
            .child(swell(8., level * 3., color.opacity(0.35)))
            .into_any_element(),
        None => icon(Icon::Headphones, 13., 2., t.text_secondary).into_any_element(),
    };
    let open = {
        let (state, project) = (state.clone(), call.project_id.clone());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            state.update(cx, |s, cx| s.navigate(Route::Board(project.clone()), cx));
        }
    };
    div()
        .id("titlebar-call-chip")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(px(22.))
        .pl(px(7.))
        .pr(px(2.))
        .rounded(px(11.))
        .border_1()
        .border_color(t.border_strong)
        .font_family(fonts::UI)
        .text_size(TEXT_XS)
        .text_color(t.text_primary)
        .whitespace_nowrap()
        .child(who)
        .child(
            div()
                .id("titlebar-call-board")
                .cursor_pointer()
                .tooltip(native_tooltip(format!("You’re in {board}’s call · Open it").into()))
                .on_click(open)
                .child(format!("On call · {board}")),
        )
        .child(with_muted_hint(
            mute_button("titlebar-call-chip-mute", 18., call.muted, peers, t),
            // 8px under the chip, which holds the 18px button 2px in.
            20.,
            muted_hint,
            t,
        ))
        .child(leave_button("titlebar-call-chip-leave", 18., peers, t))
        .into_any_element()
}

/// A login's colour as presence draws it (SRV-181), for someone in the
/// call who isn't on the board.
fn login_color(login: &str) -> Hsla {
    color_of(nodus_domain::presence_color(login))
}

/// SRV-181, UI-343…UI-346: the people on the server board on show and its
/// call, for the title bar. Each person's avatar (their initial without
/// one) is ringed in their colour, and clicking one on the board follows
/// them (SRV-182), or stops. A board whose server has calls gets the
/// headphones button; in its call, Mute and Leave, the call's people
/// first with rings that swell with their voices, a hairline, then the
/// others. In a call elsewhere, a chip for it shows on every board and the
/// grid.
pub fn title_bar_people(state: &Entity<AppState>, cx: &mut App) -> Option<AnyElement> {
    let t = theme::tokens(cx);
    let s = state.read(cx);
    let project = s.route.project_id().map(str::to_owned);
    let server = s.route_project().and_then(|p| s.server_of(p)).cloned();
    let names: HashMap<String, String> = s.projects.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
    let call_server_login = |server_id: &str| {
        s.servers
            .iter()
            .find(|server| server.id == server_id)
            .and_then(|server| server.login.clone())
    };
    let peers = s.peers.clone();
    let read = peers.read(cx);
    let mine = read.my_call().cloned();
    let my_login = mine
        .as_ref()
        .and_then(|call| read.my_login.clone().or_else(|| call_server_login(&call.server_id)));
    let on_its_board = mine
        .as_ref()
        .is_some_and(|call| Some(&call.project_id) == project.as_ref());
    let mut parts: Vec<AnyElement> = Vec::new();

    // UI-346: the call, from anywhere but its board.
    if let Some(call) = mine.as_ref().filter(|_| !on_its_board) {
        let board = names
            .get(&call.project_id)
            .cloned()
            .unwrap_or_else(|| "another board".to_owned());
        let speaker = call
            .levels
            .iter()
            .filter(|(_, level)| *level > TALKING)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .and_then(|(slot, level)| {
                let person = read.call_people(&call.project_id).iter().find(|p| p.slot == *slot)?;
                Some((login_color(&person.login), *level))
            });
        parts.push(away_chip(call, &board, speaker, read.muted_hint(), &peers, state, t));
    }

    if let Some(project) = project {
        let people: Vec<Peer> = read.people(&project).into_iter().cloned().collect();
        let followed = read.following(&project).map(|f| f.login.clone());
        let in_call = mine
            .as_ref()
            .filter(|call| on_its_board && call.phase != CallPhase::Joining);
        let mut call_faces: Vec<Face> = Vec::new();
        let mut in_the_call: Vec<String> = Vec::new();
        if let Some(call) = in_call {
            parts.push(with_muted_hint(
                mute_button("titlebar-call-mute", 22., call.muted, &peers, t),
                22.,
                read.muted_hint(),
                t,
            ));
            parts.push(leave_button("titlebar-call-leave", 22., &peers, t));
            // UI-345: you first, your ring on what you send.
            if let Some(login) = &my_login {
                let reconnecting = read.reconnecting_long();
                let me = Face {
                    login: login.clone(),
                    color: login_color(login),
                    tip: if reconnecting {
                        format!("@{login} · You · Reconnecting…")
                    } else {
                        format!("@{login} · You")
                    },
                    dim: reconnecting,
                    filled: false,
                    level: call.me,
                    prompting: false,
                    on_click: None,
                };
                // UI-348: yours as the voice unit says it, before the server.
                call_faces.push(if call.prompting { me.talking_to_claude() } else { me });
                in_the_call.push(login.clone());
            }
            for person in read.call_people(&project) {
                if Some(person.slot) == call.slot || my_login.as_deref() == Some(person.login.as_str()) {
                    continue;
                }
                let level = call.level(person.slot);
                let here = people.iter().find(|p| p.login == person.login);
                let f = match here {
                    Some(peer) => follow_face(&peers, &project, peer, followed.as_deref(), level),
                    None => Face {
                        login: person.login.clone(),
                        color: login_color(&person.login),
                        tip: away_tip(person, &names),
                        dim: true,
                        filled: false,
                        level,
                        prompting: false,
                        on_click: None,
                    },
                };
                // UI-348: `@login · talking to Claude` on the board, the
                // away tip and the same elsewhere.
                call_faces.push(match (person.prompting, here) {
                    (false, _) => f,
                    (true, Some(_)) => Face {
                        tip: format!("@{}", person.login),
                        ..f
                    }
                    .talking_to_claude(),
                    (true, None) => f.talking_to_claude(),
                });
                in_the_call.push(person.login.clone());
            }
        } else if mine.is_none() || on_its_board {
            let button = join_button_state(
                server.as_ref(),
                read.call_people(&project),
                read.joining(&project),
                Platform::CURRENT.is_mac(),
            );
            if let Some(button) = button {
                parts.push(join_button(
                    &project,
                    button,
                    read.notice(&project).cloned(),
                    &peers,
                    cx,
                ));
            }
        }
        let others: Vec<&Peer> = people.iter().filter(|p| !in_the_call.contains(&p.login)).collect();
        let more = others.len().saturating_sub(AVATARS_SHOWN);
        let hairline = !call_faces.is_empty() && !others.is_empty();
        let other_faces: Vec<Face> = others
            .into_iter()
            .take(AVATARS_SHOWN)
            .map(|peer| follow_face(&peers, &project, peer, followed.as_deref(), 0.0))
            .collect();
        let call_avatars: Vec<AnyElement> = call_faces
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let file = read.avatar(&f.login);
                face(("titlebar-call-peer", i), i == 0, f, file, t)
            })
            .collect();
        let other_avatars: Vec<AnyElement> = other_faces
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let file = read.avatar(&f.login);
                face(("titlebar-peer", i), i == 0, f, file, t)
            })
            .collect();
        if !call_avatars.is_empty() || !other_avatars.is_empty() {
            parts.push(
                div()
                    .id("titlebar-people")
                    .flex()
                    .items_center()
                    .ml(px(4.))
                    .children(call_avatars)
                    // UI-345: the call's people, then the board's others.
                    .when(hairline, |d| {
                        d.child(div().w(px(1.)).h(px(14.)).mx(px(4.)).bg(t.border_strong))
                    })
                    .children(other_avatars)
                    .when(more > 0, |d| {
                        d.child(
                            div()
                                .ml(px(4.))
                                .text_size(TEXT_SM)
                                .text_color(t.text_secondary)
                                .child(format!("+{more}")),
                        )
                    })
                    .into_any_element(),
            );
        }
    }
    (!parts.is_empty()).then(|| {
        div()
            .id("titlebar-call")
            .flex()
            .items_center()
            .gap(px(4.))
            .children(parts)
            .into_any_element()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_glides_to_where_it_is_and_stops() {
        let start = Instant::now();
        let glide = Glide {
            from: BoardPoint { x: 0.0, y: 0.0 },
            to: BoardPoint { x: 100.0, y: 50.0 },
            since: start,
        };
        let (at, moving) = glide.at(start);
        assert!(moving && at == BoardPoint { x: 0.0, y: 0.0 });
        let (halfway, moving) = glide.at(start + GLIDE / 2);
        assert!(moving && halfway.x > 50.0 && halfway.x < 100.0);
        assert_eq!(glide.at(start + GLIDE), (BoardPoint { x: 100.0, y: 50.0 }, false));
    }

    #[test]
    fn reads_a_peers_colour() {
        assert_eq!(color_of("#0090ff"), gpui::rgb(0x0090ff).into());
        assert_eq!(color_of("nope"), gpui::rgb(0x8b8d98).into());
    }

    fn person(login: &str, slot: u8, board: Option<&str>) -> CallPerson {
        CallPerson {
            login: login.into(),
            device: format!("d-{login}"),
            slot,
            board: board.map(Into::into),
            prompting: false,
        }
    }

    fn my_call(project: &str, phase: CallPhase, slot: u8, levels: Vec<(u8, f32)>) -> MyCall {
        MyCall {
            server_id: "s".into(),
            project_id: project.into(),
            phase,
            slot: Some(slot),
            muted: true,
            prompting: false,
            talking_while_muted: None,
            me: 0.9,
            levels,
            device_error: None,
        }
    }

    #[test]
    fn glows_under_whoever_talks_in_your_call_on_its_board() {
        let people = [
            person("me", 0, Some("p")),
            person("ana", 1, Some("p")),
            person("ben", 2, None),
            person("cy", 3, Some("p")),
        ];
        // Ana and Ben talk, Cy barely: never you, whatever you send.
        let call = my_call("p", CallPhase::In, 0, vec![(1, 0.6), (2, 0.3), (3, 0.02)]);
        assert_eq!(
            talking_in(Some(&call), &people, "p"),
            [("ana".into(), "d-ana".into(), 0.6), ("ben".into(), "d-ben".into(), 0.3)]
        );
        // Reconnecting keeps the levels it has.
        let reconnecting = MyCall {
            phase: CallPhase::Reconnecting,
            ..call.clone()
        };
        assert_eq!(talking_in(Some(&reconnecting), &people, "p").len(), 2);
        // Not your call's board, joining, or no call: no glow.
        assert!(talking_in(Some(&call), &people, "other").is_empty());
        let joining = MyCall {
            phase: CallPhase::Joining,
            ..call
        };
        assert!(talking_in(Some(&joining), &people, "p").is_empty());
        assert!(talking_in(None, &people, "p").is_empty());
    }

    #[test]
    fn a_glow_grows_and_fades_in_with_the_voice() {
        let (quiet, quiet_alpha) = glow(0.1);
        let (loud, loud_alpha) = glow(1.0);
        assert!((quiet - 20.4).abs() < 1e-4, "{quiet}");
        assert!((loud - 42.0).abs() < 1e-4, "{loud}");
        assert!((quiet_alpha - GLOW_ALPHA / 2.).abs() < 1e-4);
        assert_eq!(loud_alpha, GLOW_ALPHA);
        assert_eq!(glow(3.0), glow(1.0));
    }

    fn server(calls: bool, state: ServerState) -> nodus_domain::ServerInfo {
        nodus_domain::ServerInfo {
            id: "s".into(),
            url: "http://box:7420".into(),
            name: "box".into(),
            state,
            version: Some("1.0.46".into()),
            error: None,
            login: Some("ana".into()),
            github_id: None,
            features: Vec::new(),
            calls,
        }
    }

    /// UI-343
    #[test]
    fn the_headphones_show_only_where_the_server_has_calls() {
        let people = [person("ben", 0, Some("p1")), person("cy", 1, None)];
        let calls = server(true, ServerState::Connected);
        assert_eq!(join_button_state(None, &people, false, true), None);
        let before = server(false, ServerState::Connected);
        assert_eq!(join_button_state(Some(&before), &people, false, true), None);
        let away = server(true, ServerState::Offline);
        assert_eq!(join_button_state(Some(&away), &people, false, true), None);

        let button = join_button_state(Some(&calls), &people, false, true).unwrap();
        assert_eq!(
            button,
            JoinButton {
                count: 2,
                tip: "Join the call · ben, cy".into(),
                enabled: true,
                spinning: false,
            }
        );
        let empty = join_button_state(Some(&calls), &[], false, true).unwrap();
        assert_eq!(
            (empty.count, empty.tip.as_str()),
            (0, "Join the call · nobody’s in it yet")
        );
        let joining = join_button_state(Some(&calls), &people, true, true).unwrap();
        assert!(joining.spinning && !joining.enabled && joining.tip == "Joining the call…");
        let full: Vec<CallPerson> = (0..8).map(|i| person(&format!("p{i}"), i, None)).collect();
        let full = join_button_state(Some(&calls), &full, false, true).unwrap();
        assert!(!full.enabled && full.tip == "This call is full: 8 people are in it");
        // Windows counts, but doesn't join.
        let windows = join_button_state(Some(&calls), &people, false, false).unwrap();
        assert_eq!((windows.count, windows.enabled), (2, false));
        assert_eq!(windows.tip, "Calls are on the Mac for now");
    }

    /// UI-345
    #[test]
    fn says_where_someone_away_is_in_the_call_from() {
        let names: HashMap<String, String> = [("p2".to_owned(), "tbike-api".to_owned())].into();
        assert_eq!(
            away_tip(&person("cy", 2, Some("p2")), &names),
            "@cy · in the call from tbike-api"
        );
        assert_eq!(
            away_tip(&person("cy", 2, Some("p9")), &names),
            "@cy · in the call from another board"
        );
        assert_eq!(
            away_tip(&person("cy", 2, None), &names),
            "@cy · in the call, not on a board"
        );
    }
}
