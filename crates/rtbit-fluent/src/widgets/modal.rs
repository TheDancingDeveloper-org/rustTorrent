//! Modal overlay and dialog card shared by the app's dialogs.
//!
//! The dialogs stay children of the screen that owns them (so their key handling and focus
//! follow the screen), but they paint through `deferred(anchored())` at the window origin,
//! sized to the whole viewport. The backdrop then dims the sidebar, toolbar and status bar
//! too, instead of only the screen body the dialog happens to be mounted in.

use fluent_core::ThemeProvider as _;
use fluent_primitives::{Label, LabelSize};
use gpui::{
    AnyElement, App, Div, IntoElement, Stateful, Window, anchored, deferred, div, point,
    prelude::*, px,
};

use crate::widgets::sidebar::muted;

/// Wrap `card` in a full-window dimmed backdrop, centred. `overlay` is the element that
/// carries the dialog's key handlers; it is given the backdrop styles here.
pub fn overlay(overlay: Stateful<Div>, card: impl IntoElement, window: &Window) -> AnyElement {
    let size = window.viewport_size();
    deferred(
        anchored().position(point(px(0.0), px(0.0))).child(
            overlay
                .w(size.width)
                .h(size.height)
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .bg(gpui::black().opacity(0.45))
                .child(card),
        ),
    )
    .with_priority(1)
    .into_any_element()
}

/// The dialog surface: title, optional subtitle, then the body the caller adds.
pub fn card(title: impl Into<String>, subtitle: Option<String>, width: f32, cx: &App) -> Div {
    let theme = cx.theme();
    let colors = &theme.colors;
    div()
        .flex()
        .flex_col()
        .gap_3()
        .w(px(width))
        .max_w(px(width))
        .p_6()
        .rounded(px(theme.radii.lg))
        .bg(colors.surface)
        .border_1()
        .border_color(colors.stroke_neutral_subtle)
        .shadow_lg()
        .text_color(colors.on_neutral)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pb_1()
                .child(Label::new(title.into()).size(LabelSize::Subtitle))
                .children(subtitle.map(|text| {
                    Label::new(text)
                        .size(LabelSize::Caption)
                        .color(muted(colors))
                })),
        )
}

/// The right-aligned action row at the foot of a dialog.
#[must_use]
pub fn actions() -> Div {
    div().flex().flex_row().gap_2().justify_end().pt_2()
}
