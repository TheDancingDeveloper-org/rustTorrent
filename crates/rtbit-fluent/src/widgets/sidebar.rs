//! Sidebar, toolbar and layout building blocks shared by the shell and the screens.
//!
//! These are small styled `div`s on the Fluent theme tokens: a navigation item with an
//! icon and an active pill, a filter row with a right-aligned count, a section caption,
//! and a muted text colour. They keep the sidebar, the settings sub-nav and the detail
//! tabs looking the same without each screen re-deriving paddings and colours.

use fluent_core::{ColorScheme as Colors, ThemeProvider as _};
use fluent_primitives::{Icon, IconSize, Label, LabelSize};
use gpui::{
    AnyElement, App, ClickEvent, ElementId, Hsla, IntoElement, MouseButton, MouseDownEvent, Pixels,
    Point, SharedString, Window, div, prelude::*, px,
};

/// Width of the shell's left sidebar.
pub const SIDEBAR_WIDTH: f32 = 220.0;
/// Narrowest the sidebar can be dragged to.
pub const SIDEBAR_MIN_WIDTH: f32 = 160.0;
/// Widest the sidebar can be dragged to.
pub const SIDEBAR_MAX_WIDTH: f32 = 420.0;
/// Width of a screen's own sub-navigation (Settings).
pub const SUBNAV_WIDTH: f32 = 200.0;

/// Secondary text: captions, column hints, counts.
#[must_use]
pub fn muted(colors: &Colors) -> Hsla {
    colors.on_neutral.opacity(0.62)
}

/// An uppercase section caption ("STATUS", "CATEGORIES").
#[must_use]
pub fn section_caption(title: &str, colors: &Colors) -> impl IntoElement {
    div().px_3().pt_3().pb_1().child(
        Label::new(title.to_uppercase())
            .size(LabelSize::Caption)
            .color(muted(colors)),
    )
}

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type OnRightClick = Box<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// One navigation row: optional icon, label, optional trailing count, active pill.
pub struct SideItem {
    id: ElementId,
    label: SharedString,
    icon: Option<SharedString>,
    count: Option<usize>,
    active: bool,
    on_click: Option<OnClick>,
    on_right_click: Option<OnRightClick>,
}

impl SideItem {
    #[must_use]
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            count: None,
            active: false,
            on_click: None,
            on_right_click: None,
        }
    }

    #[must_use]
    pub fn icon(mut self, path: impl Into<SharedString>) -> Self {
        self.icon = Some(path.into());
        self
    }

    #[must_use]
    pub fn count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }

    #[must_use]
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    #[must_use]
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_right_click(
        mut self,
        f: impl Fn(Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_right_click = Some(Box::new(f));
        self
    }

    /// Render against the active theme.
    pub fn render(self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let colors = &theme.colors;
        let radius = px(theme.radii.md);
        let text = if self.active {
            colors.on_neutral_selected
        } else {
            colors.on_subtle
        };
        let hover = colors.subtle_hover;
        let mut row = div()
            .id(self.id)
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .mx_1()
            .px_2()
            .h(px(32.0))
            .rounded(radius)
            .cursor_pointer()
            .hover(move |style| style.bg(hover));
        if self.active {
            row = row.bg(colors.neutral_selected).child(
                // The Fluent active indicator: a short accent pill on the leading edge.
                div()
                    .absolute()
                    .left_0()
                    .top(px(9.0))
                    .w(px(3.0))
                    .h(px(14.0))
                    .rounded(px(2.0))
                    .bg(colors.accent),
            );
        }
        if let Some(icon) = self.icon {
            row = row.child(Icon::new(icon).size(IconSize::Sm).color(text));
        }
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(Label::new(self.label).color(text).truncate()),
        );
        if let Some(count) = self.count {
            row = row.child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .rounded(px(theme.radii.pill))
                    .bg(if self.active {
                        colors.accent
                    } else {
                        colors.subtle_selected
                    })
                    .child(
                        Label::new(count.to_string())
                            .size(LabelSize::Caption)
                            .color(if self.active {
                                colors.on_accent
                            } else {
                                muted(colors)
                            }),
                    ),
            );
        }
        if let Some(on_click) = self.on_click {
            row = row.on_click(on_click);
        }
        if let Some(on_right_click) = self.on_right_click {
            row = row.on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    on_right_click(event.position, window, cx);
                },
            );
        }
        row.into_any_element()
    }
}

/// A screen heading with an optional one-line description under it.
#[must_use]
pub fn heading(title: &str, description: Option<&str>, colors: &Colors) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(Label::new(title.to_owned()).size(LabelSize::Title))
        .children(description.map(|text| {
            Label::new(text.to_owned())
                .size(LabelSize::Body)
                .color(muted(colors))
        }))
}

/// A horizontal strip with the dim surface and a bottom rule: toolbars and pane headers.
#[must_use]
pub fn strip(id: impl Into<ElementId>, colors: &Colors) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_1()
        .px_2()
        .h(px(44.0))
        .bg(colors.surface_dim)
        .border_b_1()
        .border_color(colors.stroke_neutral_subtle)
}
