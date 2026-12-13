//! Frameless window title bar with native `WindowControlArea` hit-testing so
//! minimize, maximize/restore (including Windows 11 Snap Layouts), close, and
//! drag/double-click work reliably across Windows, Linux, and macOS.

use fluent_app::WindowTitle;
use fluent_core::ThemeProvider as _;
use gpui::{
    ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, Render, Role, Window,
    WindowControlArea, div, prelude::*, px, svg,
};

/// Window title bar wired to [`WindowTitle`] and native [`WindowControlArea`]s.
pub struct AppTitleBar {
    icon: &'static str,
    last_press_ms: u64,
}

const DOUBLE_CLICK_WINDOW_MS: u64 = 500;

impl AppTitleBar {
    pub fn new(icon: &'static str) -> Self {
        Self {
            icon,
            last_press_ms: 0,
        }
    }
}

impl Render for AppTitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let components = theme.components;
        let spacing = theme.spacing;

        let (title, status) = cx
            .try_global::<WindowTitle>()
            .map(|wt| (wt.title().clone(), wt.status().cloned()))
            .unwrap_or_else(|| (crate::WINDOW_TITLE.into(), None));

        let bar_bg = colors.surface_dim;
        let fg = colors.on_neutral;
        let ctrl_hover = colors.neutral_hover;
        let ctrl_pressed = colors.neutral_selected;
        let close_hover = colors.status_error;
        let close_fg_hover = colors.on_accent;

        let drag_handler = cx.listener(
            |this: &mut Self, _: &MouseDownEvent, window: &mut Window, _| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                if now.saturating_sub(this.last_press_ms) < DOUBLE_CLICK_WINDOW_MS {
                    this.last_press_ms = 0;
                    window.zoom_window();
                    return;
                }
                this.last_press_ms = now;
                window.start_window_move();
            },
        );

        let min_handler = cx.listener(|_: &mut Self, _: &ClickEvent, window: &mut Window, _| {
            window.minimize_window();
        });
        let max_handler = cx.listener(|_: &mut Self, _: &ClickEvent, window: &mut Window, _| {
            window.zoom_window();
        });
        let close_handler = cx.listener(|_: &mut Self, _: &ClickEvent, window: &mut Window, _| {
            window.remove_window();
        });

        let mut title_area = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(px(spacing.sm))
            .pl(px(spacing.md))
            .text_xs()
            .text_color(fg)
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, drag_handler)
            .child(
                svg()
                    .path(self.icon)
                    .size(px(components.title_bar_icon_size))
                    .text_color(colors.on_neutral_accent),
            )
            .child(div().overflow_hidden().whitespace_nowrap().child(title));

        if let Some(status) = status {
            title_area =
                title_area.child(div().text_xs().text_color(colors.on_subtle).child(status));
        }

        let btn_w = px(components.title_bar_button_width);
        let glyph = px(components.title_bar_glyph_size);

        div()
            .flex()
            .flex_row()
            .h(px(components.title_bar_height))
            .bg(bar_bg)
            .child(title_area)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .h_full()
                    .child(
                        div()
                            .id("titlebar-min")
                            .role(Role::Button)
                            .aria_label("Minimize")
                            .window_control_area(WindowControlArea::Min)
                            .w(btn_w)
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(ctrl_hover))
                            .active(move |s| s.bg(ctrl_pressed))
                            .on_click(min_handler)
                            .child(svg().path("icons/minimize.svg").size(glyph).text_color(fg)),
                    )
                    .child(
                        div()
                            .id("titlebar-max")
                            .role(Role::Button)
                            .aria_label(if window.is_maximized() {
                                "Restore"
                            } else {
                                "Maximize"
                            })
                            .window_control_area(WindowControlArea::Max)
                            .w(btn_w)
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(ctrl_hover))
                            .active(move |s| s.bg(ctrl_pressed))
                            .on_click(max_handler)
                            .child(svg().path("icons/maximize.svg").size(glyph).text_color(fg)),
                    )
                    .child(
                        div()
                            .id("titlebar-close")
                            .role(Role::Button)
                            .aria_label("Close")
                            .window_control_area(WindowControlArea::Close)
                            .w(btn_w)
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(close_hover).text_color(close_fg_hover))
                            .active(move |s| s.bg(close_hover).text_color(close_fg_hover))
                            .on_click(close_handler)
                            .child(svg().path("icons/dismiss.svg").size(glyph).text_color(fg)),
                    ),
            )
    }
}
