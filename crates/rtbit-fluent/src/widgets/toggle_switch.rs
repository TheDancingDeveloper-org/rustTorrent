//! A Fluent 2-styled toggle switch that renders immediately in its current state
//! without playing a spurious slide animation on mount / settings page switch.

use fluent_core::ThemeProvider as _;
use gpui::{
    App, ClickEvent, ElementId, IntoElement, RenderOnce, Role, SharedString, Window, div,
    prelude::*, px,
};

/// A Fluent 2 toggle switch with immediate state rendering (no mount-time slide glitch).
#[allow(clippy::type_complexity)]
#[derive(IntoElement)]
pub struct ToggleSwitch {
    id: ElementId,
    on: bool,
    label: Option<SharedString>,
    disabled: bool,
    on_click: Option<Box<dyn Fn(bool, &ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl ToggleSwitch {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            on: false,
            label: None,
            disabled: false,
            on_click: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(bool, &ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ToggleSwitch {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = &cx.theme().colors;
        let track_bg = if self.on {
            if self.disabled {
                colors.accent_disabled
            } else {
                colors.accent
            }
        } else {
            colors.neutral
        };
        let track_border = if self.on {
            colors.accent
        } else {
            colors.stroke_neutral
        };
        let (track_hover, track_pressed) = if self.on {
            (colors.accent_hover, colors.accent_selected)
        } else {
            (colors.neutral_hover, colors.neutral_selected)
        };
        let thumb_color = if self.on {
            colors.on_accent
        } else {
            colors.on_neutral
        };

        let disabled = self.disabled;
        let new_state = !self.on;
        let on_click = self.on_click;
        let thumb_ml = if self.on { px(23.0) } else { px(3.0) };

        let mut el = div()
            .id(self.id)
            .role(Role::Switch)
            .aria_selected(self.on)
            .flex()
            .items_center()
            .w(px(40.0))
            .h(px(20.0))
            .rounded_full()
            .border_1()
            .border_color(track_border)
            .bg(track_bg)
            .child(
                div()
                    .ml(thumb_ml)
                    .size(px(12.0))
                    .rounded_full()
                    .bg(thumb_color),
            );

        if let Some(label) = self.label {
            el = el.aria_label(label);
        }

        if disabled {
            el = el.opacity(0.5);
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(track_hover))
                .active(move |s| s.bg(track_pressed));
            if let Some(handler) = on_click {
                el = el.on_click(move |event, window, cx| {
                    handler(new_state, event, window, cx);
                });
            }
        }

        el
    }
}
