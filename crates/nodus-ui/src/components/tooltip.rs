//! Native-looking tooltips. 0.9.4's tooltips are HTML `title`s, which
//! Chromium shows as the OS's own tooltip after the OS's hover delay; GPUI
//! draws its tooltips itself, so this one is drawn to look like macOS's
//! (spec 08, Rust mapping risk 4): AppKit's tooltip font (11pt system),
//! as wide as its text up to a maximum before it wraps (the patched GPUI
//! lays tooltips out at max-content, PATCHES 15), below and right of the
//! pointer, after AppKit's delay ([`init`]).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString, Styled,
    Window, div, px,
};

use crate::theme::{self, fonts, tokens::*};

/// Tooltips show when AppKit's do (what Chromium's were on a Mac): 1.5 s
/// after the pointer settles, 0.5 s when one was on screen in the window
/// under 0.5 s before. Elsewhere GPUI's 500 ms, close to Windows' own
/// (the double-click time).
pub fn init(cx: &mut App) {
    if cfg!(target_os = "macos") {
        cx.set_tooltip_timing(Some(gpui::TooltipTiming::APPKIT));
    }
}

/// What a `.tooltip(…)` takes to show `text` (lines split on `\n`).
pub fn native_tooltip(text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        if menu_open(cx) {
            cx.new(|_| Nothing).into()
        } else {
            cx.new(|_| NativeTooltip {
                text: text.clone(),
                max_w: None,
            })
            .into()
        }
    }
}

/// [`native_tooltip`] at most `max_w` wide, its lines wrapping within it.
pub fn native_tooltip_within(text: SharedString, max_w: f32) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        if menu_open(cx) {
            cx.new(|_| Nothing).into()
        } else {
            cx.new(|_| NativeTooltip {
                text: text.clone(),
                max_w: Some(max_w),
            })
            .into()
        }
    }
}

/// A native tooltip that a press dismisses until the pointer leaves and
/// comes back, as the OS's does. See [`TooltipPress`].
pub fn pressable_tooltip(
    text: SharedString,
    press: Entity<TooltipPress>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| {
        if press.read(cx).pressed || menu_open(cx) {
            cx.new(|_| Nothing).into()
        } else {
            cx.new(|_| NativeTooltip {
                text: text.clone(),
                max_w: None,
            })
            .into()
        }
    }
}

fn menu_open(cx: &App) -> bool {
    cx.try_global::<crate::components::context_menu::MenuOpen>()
        .is_some_and(|m| m.0)
}

/// Whether an element's tooltip was pressed away: set on a press, cleared
/// once the pointer has left and then moves over it again (leaving alone
/// isn't enough: a menu opening over it makes it "unhovered" too).
#[derive(Debug, Default, Clone, Copy)]
pub struct TooltipPress {
    pub pressed: bool,
    left: bool,
}

impl TooltipPress {
    pub fn press(&mut self) {
        self.pressed = true;
        self.left = false;
    }

    pub fn hover(&mut self, hovered: bool) {
        if !hovered {
            self.left = true;
        }
    }

    /// The pointer moved over the element.
    pub fn moved(&mut self) {
        if self.left {
            self.pressed = false;
            self.left = false;
        }
    }
}

/// No tooltip.
struct Nothing;

impl Render for Nothing {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
    }
}

pub struct NativeTooltip {
    text: SharedString,
    max_w: Option<f32>,
}

impl Render for NativeTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Tooltips sit below and right of the pointer, as AppKit's do.
        div()
            .pl(px(10.))
            .pt(px(18.))
            .child(bubble(theme::tokens(cx).dark, &self.text).when_some(self.max_w, |d, w| d.max_w(px(w))))
    }
}

/// A tooltip's bubble with nothing in it yet, as a native one looks: its
/// fill, edge, corners, shadow and padding, and its text colour.
pub fn frame(dark: bool) -> gpui::Div {
    let (bg, fg, edge) = if dark {
        (
            rgba(43, 43, 45, 0.98),
            rgba(255, 255, 255, 0.88),
            rgba(255, 255, 255, 0.14),
        )
    } else {
        (rgba(246, 246, 246, 0.98), rgba(0, 0, 0, 0.85), rgba(0, 0, 0, 0.12))
    };
    div()
        .flex()
        .flex_col()
        .px(px(7.))
        .py(px(3.))
        .rounded(px(5.))
        .bg(bg)
        .border(px(0.5))
        .border_color(edge)
        .shadow(vec![shadow(0., 2., 8., 0., rgba(0, 0, 0, 0.18))])
        .text_color(fg)
}

/// A tooltip's bubble with its lines, as a native one looks: for a hint
/// the app shows itself in the tooltip style.
pub fn bubble(dark: bool, text: &str) -> gpui::Div {
    frame(dark)
        .font_family(fonts::UI)
        .text_size(TEXT_XS)
        .line_height(px(14.))
        .max_w(px(320.))
        .children(
            text.split('\n')
                .map(|line| div().child(SharedString::from(line.to_owned()))),
        )
}
