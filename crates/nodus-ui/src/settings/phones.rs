//! Settings → Phones, on a Mac (27 MOB-050…MOB-058): **Pair a Phone…**
//! puts up one QR that pairs a phone with this Mac and with every server
//! it's signed in to. Below it are the phones paired with this Mac, each
//! with when it was last seen and **Remove**. While Tailscale isn't running
//! here, the section says so, and the QR carries the servers only.

mod qr;

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AsyncApp, Context, Entity, FocusHandle, FontWeight, ImageSource, IntoElement, ParentElement, Render,
    RenderImage, SharedString, Styled, Task, Window, div, img, px,
};
use nodus_core::hosted::{PAIR_LINK_VERSION, PairLink, PairMachine, Platform};
use nodus_core::{Nodus, ServerPairing};
use nodus_server::phones::{Phone, Phones};
use serde_json::{Value, json};

use super::{group, plain_row, row_text};
use crate::components::button::{Kind, button};
use crate::components::icon::{Icon, icon};
use crate::phones::PairingShown;
use crate::state::AppState;
use crate::theme::tokens::*;

/// The QR's white tile, quiet zone and all, in points (MOB-058).
const QR_SIDE: f32 = 200.;

/// How often the section asks after Tailscale, and redraws `Last seen`.
const EVERY: Duration = Duration::from_secs(5);

/// How long the QR waits for the Mac to start listening.
const LISTEN_WAIT: Duration = Duration::from_secs(10);

/// MOB-057.
pub const NO_TAILSCALE: &str = "Tailscale isn’t running on this Mac. Your phone can still reach your servers.";

/// The section's insides, while it's on show.
pub struct PhonesPane {
    state: Entity<AppState>,
    phones: Arc<Phones>,
    /// This Mac's phones, oldest first, as last read (MOB-055).
    paired: Vec<Phone>,
    /// Whether Tailscale is up here; none until it's been asked.
    tailscale: Option<bool>,
    /// The pairing QR, while it's up.
    pairing: Option<Pairing>,
    /// The phone whose Remove asks first, in its row (MOB-056).
    confirm: Option<String>,
    /// Counts the QRs asked for, so only the latest one's codes show.
    asked: u64,
    /// Pair a Phone… (or the QR's own next step), and Done.
    pair_stop: FocusHandle,
    done_stop: FocusHandle,
    /// Each phone's Remove, by its id.
    remove_stops: Vec<(String, FocusHandle)>,
    _follow: Task<()>,
    _poll: Task<()>,
}

/// The pairing QR, while it's up.
struct Pairing {
    /// The phones paired before it went up: any other pairs from it (MOB-054).
    known: Vec<String>,
    shown: Shown,
    /// The picture, for the link at a size in device pixels.
    picture: Option<(String, u32, Arc<RenderImage>)>,
    /// Redraws the section once its codes die (MOB-053).
    _expiry: Option<Task<()>>,
}

enum Shown {
    /// Its codes are being made.
    Making,
    Code(Code),
    /// A phone paired with the Mac's code (MOB-054)…
    Paired {
        id: String,
        name: String,
    },
    /// …and was removed from here at once.
    Removed {
        name: String,
    },
}

/// A QR's link and words (MOB-011, MOB-051, MOB-052).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Code {
    /// None when no machine gave a code.
    link: Option<String>,
    caption: String,
    /// `<name> isn’t in this code: <why>`, for each server left out.
    left_out: Vec<String>,
    /// When its first code dies, in milliseconds since the epoch.
    expires_at: f64,
}

impl PhonesPane {
    pub fn new(state: Entity<AppState>, phones: Arc<Phones>, cx: &mut Context<'_, Self>) -> Self {
        let mut changes = phones.changes();
        let follow = cx.spawn(async move |this, cx| {
            while changes.changed().await.is_ok() {
                if this.update(cx, Self::refresh).is_err() {
                    return;
                }
            }
        });
        let asking = Arc::clone(&phones);
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let up = crate::phones::tailscale_up(&asking, cx).await;
                let asked = this.update(cx, |pane, cx| {
                    pane.tailscale = Some(up);
                    cx.notify();
                });
                if asked.is_err() {
                    return;
                }
                cx.background_executor().timer(EVERY).await;
            }
        });
        Self {
            state,
            paired: phones.phones(),
            phones,
            tailscale: None,
            pairing: None,
            confirm: None,
            asked: 0,
            pair_stop: cx.focus_handle(),
            done_stop: cx.focus_handle(),
            remove_stops: Vec::new(),
            _follow: follow,
            _poll: poll,
        }
    }

    /// The section's tab stops, in order (UI-123).
    pub fn stops(&self) -> Vec<FocusHandle> {
        let mut stops = Vec::new();
        match self.pairing.as_ref().map(|p| &p.shown) {
            None => stops.push(self.pair_stop.clone()),
            Some(Shown::Making) => stops.push(self.done_stop.clone()),
            Some(Shown::Code(code)) if code.link.is_some() && !expired(code) => stops.push(self.done_stop.clone()),
            Some(_) => stops.extend([self.pair_stop.clone(), self.done_stop.clone()]),
        }
        stops.extend(
            self.remove_stops
                .iter()
                .filter(|(id, _)| self.confirm.as_ref() != Some(id))
                .map(|(_, stop)| stop.clone()),
        );
        stops
    }

    /// A phone paired, went, connected or disconnected (MOB-054, MOB-055).
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let paired = self.phones.phones();
        if let Some(pairing) = &mut self.pairing
            && matches!(pairing.shown, Shown::Code(_))
            && let Some(new) = paired.iter().find(|phone| !pairing.known.contains(&phone.id))
        {
            pairing.shown = Shown::Paired {
                id: new.id.clone(),
                name: new.name.clone(),
            };
            pairing._expiry = None;
            // 29 USAGE-158: once a phone has paired.
            let (feature, via) = (crate::usage::Feature::PhonePair, crate::usage::Via::Panel);
            crate::usage::used(&self.state.read(cx).nodus, None, feature, via, None);
        }
        if let Some(id) = &self.confirm
            && !paired.iter().any(|phone| phone.id == *id)
        {
            self.confirm = None;
        }
        self.paired = paired;
        cx.notify();
    }

    /// MOB-051: makes the Mac's code, starting the listener, and asks each
    /// server for one, all at once. Again for a new code (MOB-053).
    fn pair(&mut self, cx: &mut Context<'_, Self>) {
        self.asked += 1;
        let asked = self.asked;
        self.confirm = None;
        self.pairing = Some(Pairing {
            known: self.paired.iter().map(|phone| phone.id.clone()).collect(),
            shown: Shown::Making,
            picture: None,
            _expiry: None,
        });
        cx.notify();
        let phones = Arc::clone(&self.phones);
        let nodus = self.state.read(cx).nodus.clone();
        let runtime = cx.global::<crate::board::CoreRuntime>().0.clone();
        cx.spawn(async move |this, cx| {
            let asking = nodus.clone();
            let servers = runtime.spawn(async move { asking.servers().pair_codes().await });
            let mac = mac_part(&phones, &nodus, &runtime, cx).await;
            let servers = servers.await.unwrap_or_default();
            let code = code(mac, &servers);
            let shown = this.update(cx, |pane, cx| pane.show_code(asked, code, cx));
            // Done came first, or Settings closed: the QR is down.
            if !shown.unwrap_or(false) {
                phones.hide_code();
            }
        })
        .detach();
    }

    /// The codes are made: shown, unless a newer QR was asked for, or the
    /// QR is down. False when nothing is up any more.
    fn show_code(&mut self, asked: u64, code: Code, cx: &mut Context<'_, Self>) -> bool {
        let Some(pairing) = self.pairing.as_mut() else {
            return false;
        };
        if asked != self.asked {
            return true;
        }
        let left = code.expires_at - real_now();
        pairing._expiry = (code.link.is_some() && left.is_finite()).then(|| {
            let wait = Duration::from_millis(left.max(0.0) as u64 + 50);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        pairing.shown = Shown::Code(code);
        cx.notify();
        true
    }

    /// Done: the QR is down, and the Mac stops listening unless a phone is
    /// paired (MOB-032).
    fn done(&mut self, cx: &mut Context<'_, Self>) {
        self.asked += 1;
        self.pairing = None;
        self.phones.hide_code();
        cx.notify();
    }

    /// Forgets a phone, closing its sockets (MOB-046, MOB-054, MOB-056).
    fn remove(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        self.confirm = None;
        if let Some(pairing) = &mut self.pairing
            && let Shown::Paired { id: just, name } = &pairing.shown
            && just == id
        {
            pairing.shown = Shown::Removed { name: name.clone() };
        }
        self.phones.remove(id);
        cx.notify();
    }

    /// A Remove stop for each phone, in order.
    fn sync_stops(&mut self, cx: &mut Context<'_, Self>) {
        let mut stops = std::mem::take(&mut self.remove_stops);
        self.remove_stops = self
            .paired
            .iter()
            .map(|phone| match stops.iter().position(|(id, _)| *id == phone.id) {
                Some(at) => stops.swap_remove(at),
                None => (phone.id.clone(), cx.focus_handle()),
            })
            .collect();
    }

    /// What the driver reads of the QR (`{"cmd":"phones"}`).
    fn report(&self) -> Value {
        let (state, code) = match self.pairing.as_ref().map(|p| &p.shown) {
            None => ("none", None),
            Some(Shown::Making) => ("making", None),
            Some(Shown::Code(code)) if code.link.is_none() => ("nothing", Some(code)),
            Some(Shown::Code(code)) if expired(code) => ("expired", Some(code)),
            Some(Shown::Code(code)) => ("code", Some(code)),
            Some(Shown::Paired { .. }) => ("paired", None),
            Some(Shown::Removed { .. }) => ("removed", None),
        };
        json!({
            "state": state,
            "link": code.and_then(|c| c.link.clone()),
            "caption": code.map(|c| c.caption.clone()),
            "leftOut": code.map(|c| c.left_out.clone()),
            "tailscale": self.tailscale,
        })
    }
}

impl Drop for PhonesPane {
    /// Leaving the section, or closing Settings, takes the QR down.
    fn drop(&mut self) {
        if self.pairing.is_some() {
            self.phones.hide_code();
        }
    }
}

/// The Mac's part of the QR (MOB-011): its address and name, and a code
/// of its own, once it listens; none while Tailscale isn't running
/// (MOB-057), or it can't listen.
async fn mac_part(
    phones: &Arc<Phones>,
    nodus: &Nodus,
    runtime: &tokio::runtime::Handle,
    cx: &mut AsyncApp,
) -> Option<(PairMachine, f64)> {
    if !crate::phones::tailscale_up(phones, cx).await {
        return None;
    }
    let made = phones.show_code();
    let waiting = Arc::clone(phones);
    let listening = runtime.spawn(async move { waiting.listening(LISTEN_WAIT).await });
    let address = listening.await.ok().flatten()?;
    let name = nodus.servers().device_name().await;
    let machine = PairMachine {
        url: format!("http://{address}"),
        name,
        code: made.code,
    };
    Some((machine, made.expires_at))
}

/// The QR's link and words, from the Mac's part and each server's
/// (MOB-011, MOB-051, MOB-052).
pub(super) fn code(mac: Option<(PairMachine, f64)>, servers: &[ServerPairing]) -> Code {
    let mut expires_at = mac.as_ref().map_or(f64::INFINITY, |(_, at)| *at);
    let mut left_out = Vec::new();
    let mut machines = Vec::new();
    for server in servers {
        match &server.code {
            Ok(made) => {
                expires_at = expires_at.min(made.expires_at);
                machines.push(PairMachine {
                    url: server.url.clone(),
                    name: server.name.clone(),
                    code: made.code.clone(),
                });
            }
            Err(why) => left_out.push(format!("{} isn’t in this code: {why}", server.name)),
        }
    }
    let caption = caption(mac.is_some(), machines.len());
    let link = (mac.is_some() || !machines.is_empty()).then(|| {
        PairLink {
            v: PAIR_LINK_VERSION,
            mac: mac.map(|(machine, _)| machine),
            servers: machines,
        }
        .to_link()
    });
    Code {
        link,
        caption,
        left_out,
        expires_at,
    }
}

/// What the QR pairs with, over it (MOB-051).
pub(super) fn caption(mac: bool, servers: usize) -> String {
    let with = match (mac, servers) {
        (false, 0) => return "There’s nothing to pair with yet.".to_owned(),
        (true, 0) => "this Mac".to_owned(),
        (true, 1) => "this Mac and your server".to_owned(),
        (true, n) => format!("this Mac and your {n} servers"),
        (false, 1) => "your server".to_owned(),
        (false, n) => format!("your {n} servers"),
    };
    format!("Scan it with your phone’s camera. It pairs with {with}.")
}

/// MOB-055: `Connected now`, or when it was last seen (CARD-041's words).
pub(super) fn seen(phone: &Phone, now: f64) -> String {
    if phone.connected {
        return "Connected now".to_owned();
    }
    format!(
        "Last seen {}",
        crate::board::cards::present::time_ago(phone.last_seen_at, now)
    )
}

fn platform(platform: Platform) -> &'static str {
    match platform {
        Platform::Iphone => "iPhone",
        Platform::Ipad => "iPad",
    }
}

/// The codes last 10 minutes from when they were made, by this Mac's clock,
/// whatever "now" the screen is drawn for (MOB-053).
fn expired(code: &Code) -> bool {
    real_now() >= code.expires_at
}

fn real_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

impl Render for PhonesPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let t = crate::theme::tokens(cx);
        self.sync_stops(cx);
        cx.set_global(PairingShown(self.report()));
        let pair = match self.pairing.is_some() {
            true => self.qr_panel(window.scale_factor(), cx, t),
            false => plain_row(
                row_text(
                    "Pair a phone".into(),
                    Some("Use your phone’s camera. Nodus on your phone opens with the code.".into()),
                    t,
                ),
                Some(
                    button("phones-pair")
                        .label("Pair a Phone…")
                        .focus(&self.pair_stop)
                        .on_click(cx.listener(|pane, _, _, cx| pane.pair(cx)))
                        .into_any_element(),
                ),
            )
            .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .when(self.tailscale == Some(false), |d| d.child(tailscale_note(t)))
            .child(group(None, vec![pair], true, t))
            .child(group(Some("Paired phones"), self.phone_rows(cx, t), false, t))
    }
}

impl PhonesPane {
    /// The QR, with what it pairs with over it and who's left out under it
    /// (MOB-051…MOB-054, MOB-058).
    fn qr_panel(&mut self, scale: f32, cx: &mut Context<'_, Self>, t: Tokens) -> AnyElement {
        let side = (QR_SIDE * scale).round() as u32;
        let Some(pairing) = self.pairing.as_mut() else {
            return div().into_any_element();
        };
        let mut caption = None;
        let mut left_out = Vec::new();
        // What took the QR's place, in a line, once a phone has paired.
        let mut message = None;
        // MOB-054's Remove, and the next step's button, beside Done.
        let mut remove = None;
        let mut next = None;
        let tile = match &pairing.shown {
            Shown::Making => Some(placeholder(div().child("Making a code…"), t)),
            Shown::Code(code) => {
                left_out.clone_from(&code.left_out);
                match &code.link {
                    None => {
                        caption = Some(code.caption.clone());
                        next = Some("Try Again");
                        None
                    }
                    Some(_) if expired(code) => {
                        next = Some("Show a New Code");
                        Some(placeholder(div().child("This code has expired."), t))
                    }
                    Some(link) => {
                        caption = Some(code.caption.clone());
                        if pairing.picture.as_ref().is_none_or(|(l, s, _)| l != link || *s != side) {
                            pairing.picture = qr::image(link, side).map(|image| (link.clone(), side, image));
                        }
                        let picture = pairing.picture.as_ref().map(|(_, _, image)| image.clone());
                        Some(qr_tile(picture))
                    }
                }
            }
            Shown::Paired { id, name } => {
                next = Some("Pair Another Phone");
                let id = id.clone();
                remove = Some(
                    button("phones-remove-just-paired")
                        .label("Remove")
                        .on_click(cx.listener(move |pane, _, _, cx| pane.remove(&id, cx))),
                );
                message = Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .text_color(t.text_primary)
                        .child(icon(Icon::Check, 15., 2.2, t.status_done))
                        .child(format!("{name} just paired.")),
                );
                None
            }
            Shown::Removed { name } => {
                next = Some("Pair Another Phone");
                message = Some(div().text_color(t.text_secondary).child(format!("{name} was removed.")));
                None
            }
        };
        let buttons = div()
            .flex()
            .gap(px(8.))
            .children(remove)
            .when_some(next, |d, label| {
                d.child(
                    button("phones-pair-again")
                        .label(label)
                        .focus(&self.pair_stop)
                        .on_click(cx.listener(|pane, _, _, cx| pane.pair(cx))),
                )
            })
            .child(
                button("phones-done")
                    .primary()
                    .label("Done")
                    .focus(&self.done_stop)
                    .on_click(cx.listener(|pane, _, _, cx| pane.done(cx))),
            );
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(14.))
            .px(px(20.))
            .pt(px(18.))
            .pb(px(16.))
            // A sentence a line: what to do, then what it pairs with.
            .when_some(caption, |d, caption| {
                let (first, rest) = match caption.split_once(". ") {
                    Some((first, rest)) => (format!("{first}."), Some(rest.to_owned())),
                    None => (caption, None),
                };
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(2.))
                        .max_w(px(380.))
                        .text_center()
                        .line_height(px(18.))
                        .text_color(t.text_primary)
                        .child(first)
                        .children(rest),
                )
            })
            .children(message)
            .children(tile)
            .when(!left_out.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(2.))
                        .max_w(px(360.))
                        .text_size(TEXT_SM)
                        .line_height(px(16.8))
                        .text_center()
                        .text_color(t.text_secondary)
                        .children(left_out),
                )
            })
            .child(buttons)
            .into_any_element()
    }

    /// MOB-055, MOB-056: each phone over when it was last seen, with
    /// Remove, which asks in its row.
    fn phone_rows(&self, cx: &mut Context<'_, Self>, t: Tokens) -> Vec<AnyElement> {
        if self.paired.is_empty() {
            return vec![
                div()
                    .px(px(14.))
                    .py(px(11.))
                    .text_color(t.text_secondary)
                    .child("No phones yet.")
                    .into_any_element(),
            ];
        }
        let now = crate::parity::now_ms(cx);
        self.paired
            .iter()
            .map(|phone| {
                if self.confirm.as_ref() == Some(&phone.id) {
                    return self.confirm_row(phone, cx, t);
                }
                let stop = self.remove_stops.iter().find(|(id, _)| *id == phone.id);
                let id = phone.id.clone();
                let ask = button(SharedString::from(format!("phones-remove-{}", phone.id)))
                    .label("Remove")
                    .when_some(stop, |b, (_, stop)| b.focus(stop))
                    .on_click(cx.listener(move |pane, _, _, cx| {
                        pane.confirm = Some(id.clone());
                        cx.notify();
                    }));
                let title = div()
                    .flex()
                    .items_baseline()
                    .gap(px(6.))
                    .min_w_0()
                    .child(div().font_weight(FontWeight::MEDIUM).child(phone.name.clone()))
                    .child(
                        div()
                            .text_size(TEXT_SM)
                            .text_color(t.text_secondary)
                            .child(platform(phone.platform)),
                    );
                let text = div().flex().flex_col().gap(px(3.)).min_w_0().child(title).child(
                    div()
                        .text_size(TEXT_SM)
                        .line_height(px(16.8))
                        .text_color(t.text_secondary)
                        .child(seen(phone, now)),
                );
                plain_row(text, Some(ask.into_any_element())).into_any_element()
            })
            .collect()
    }

    /// MOB-056: `Remove <name>? It can’t reach this Mac any more.`
    fn confirm_row(&self, phone: &Phone, cx: &mut Context<'_, Self>, t: Tokens) -> AnyElement {
        let id = phone.id.clone();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(14.))
            .py(px(9.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(TEXT_SM)
                    .text_color(t.text_primary)
                    .child(format!("Remove {}? It can’t reach this Mac any more.", phone.name)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(
                        button("phones-confirm-cancel")
                            .label("Cancel")
                            .on_click(cx.listener(|pane, _, _, cx| {
                                pane.confirm = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("phones-confirm")
                            .kind(Kind::Danger)
                            .label("Remove")
                            .on_click(cx.listener(move |pane, _, _, cx| pane.remove(&id, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// MOB-058: black on white whatever the theme, 200 points square with its
/// quiet zone, corners of 12.
fn qr_tile(picture: Option<Arc<RenderImage>>) -> AnyElement {
    div()
        .size(px(QR_SIDE))
        .flex_none()
        .rounded(px(12.))
        .bg(gpui::white())
        .border(px(0.5))
        .border_color(gpui::rgba(0x0000_001a))
        // The picture rounds its own corners: a clip is square.
        .when_some(picture, |d, picture| {
            d.child(img(ImageSource::Render(picture)).size(px(QR_SIDE)).rounded(px(12.)))
        })
        .into_any_element()
}

/// What takes the QR's place while it's made, and once it's expired.
fn placeholder(content: gpui::Div, t: Tokens) -> AnyElement {
    div()
        .size(px(QR_SIDE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .rounded(px(12.))
        .border(px(0.5))
        .border_color(t.border)
        .bg(t.bg_elevated)
        .text_center()
        .text_color(t.text_secondary)
        .child(content)
        .into_any_element()
}

/// MOB-057, over the rest of the section.
fn tailscale_note(t: Tokens) -> AnyElement {
    div()
        .mb(px(16.))
        .flex()
        .gap(px(10.))
        .px(px(14.))
        .py(px(11.))
        .rounded(RADIUS_MD)
        .border(px(0.5))
        .border_color(t.border)
        .bg(t.bg_sunken)
        .child(
            div()
                .pt(px(1.))
                .child(icon(Icon::CircleAlert, 14., 2., t.text_secondary)),
        )
        .child(
            div()
                .text_size(TEXT_SM)
                .line_height(px(16.8))
                .text_color(t.text_secondary)
                .child(NO_TAILSCALE),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use nodus_core::hosted::PairCode;

    use super::*;

    fn server(name: &str, code: Result<&str, &str>) -> ServerPairing {
        ServerPairing {
            id: name.to_lowercase(),
            url: format!("http://{}:7420", name.to_lowercase()),
            name: name.into(),
            code: code
                .map(|code| PairCode {
                    code: code.into(),
                    expires_at: 2_000.0,
                })
                .map_err(str::to_owned),
        }
    }

    /// MOB-011, MOB-051, MOB-052: the link holds the Mac and each server
    /// that gave a code, in order; the rest are named under the QR.
    #[test]
    fn the_qr_holds_the_mac_and_the_servers_that_gave_codes() {
        let mac = PairMachine {
            url: "http://100.64.0.1:7421".into(),
            name: "Studio Mac".into(),
            code: "mac-code".into(),
        };
        let servers = [
            server("Box", Ok("box-code")),
            server("Attic", Err("it’s offline")),
            server("Lab", Ok("lab-code")),
            server("Old", Err("it needs an update")),
        ];
        let made = code(Some((mac.clone(), 1_000.0)), &servers);
        assert_eq!(
            made.caption,
            "Scan it with your phone’s camera. It pairs with this Mac and your 2 servers."
        );
        assert_eq!(
            made.left_out,
            [
                "Attic isn’t in this code: it’s offline",
                "Old isn’t in this code: it needs an update"
            ]
        );
        assert_eq!(made.expires_at, 1_000.0);
        let link = PairLink::from_link(made.link.as_deref().unwrap()).unwrap();
        assert_eq!(link.mac, Some(mac));
        let named: Vec<(&str, &str, &str)> = link
            .servers
            .iter()
            .map(|s| (s.url.as_str(), s.name.as_str(), s.code.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("http://box:7420", "Box", "box-code"),
                ("http://lab:7420", "Lab", "lab-code")
            ]
        );

        // MOB-057: without Tailscale, the servers only.
        let made = code(None, &servers[..1]);
        assert_eq!(
            made.caption,
            "Scan it with your phone’s camera. It pairs with your server."
        );
        assert_eq!(PairLink::from_link(made.link.as_deref().unwrap()).unwrap().mac, None);
        assert_eq!(made.expires_at, 2_000.0);
        // Nothing gave a code: no QR.
        let made = code(None, &servers[1..2]);
        assert_eq!(
            (made.link, made.caption.as_str()),
            (None, "There’s nothing to pair with yet.")
        );
    }

    #[test]
    fn words_what_the_qr_pairs_with() {
        let says = |mac, n| caption(mac, n).replace("Scan it with your phone’s camera. ", "");
        assert_eq!(says(true, 0), "It pairs with this Mac.");
        assert_eq!(says(true, 1), "It pairs with this Mac and your server.");
        assert_eq!(says(true, 3), "It pairs with this Mac and your 3 servers.");
        assert_eq!(says(false, 2), "It pairs with your 2 servers.");
    }

    /// MOB-055, CARD-041.
    #[test]
    fn says_when_a_phone_was_last_seen() {
        let mut phone = Phone {
            id: "p1".into(),
            name: "Saleem’s iPhone".into(),
            platform: Platform::Iphone,
            tailscale: None,
            paired_at: 0.0,
            last_seen_at: 1_000_000.0,
            connected: true,
        };
        assert_eq!(seen(&phone, 1_000_000.0 + 3_600_000.0), "Connected now");
        phone.connected = false;
        assert_eq!(seen(&phone, 1_000_000.0 + 30_000.0), "Last seen just now");
        assert_eq!(seen(&phone, 1_000_000.0 + 5.0 * 60_000.0), "Last seen 5m ago");
        assert_eq!(seen(&phone, 1_000_000.0 + 2.0 * 3_600_000.0), "Last seen 2h ago");
    }
}
