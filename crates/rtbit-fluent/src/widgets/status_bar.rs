//! Bottom status bar: a slim strip of flat segments (connection, torrent total, live
//! speeds, and the speed limits once connected) split by 1px hairlines.

use fluent_core::ThemeProvider as _;
use fluent_primitives::{
    Button, ButtonAppearance, ConnectionBadge, ConnectionBadgeState, Icon, IconSize, Label,
    LabelSize, TextInput,
};
use gpui::{
    Context, IntoElement, KeyDownEvent, Render, Task, Window, deferred, div, prelude::*, px,
};
use rtbit_client::{RateLimits, SettingsSnapshot};
use rtbit_ui_core::{Connection, Snapshot, format};

use crate::bridge::Bridge;
use crate::widgets::sidebar::muted;

/// Status bar state. The shell pushes values in; nothing here talks to the daemon.
pub struct StatusBar {
    connection: Connection,
    /// "Local engine" or "Remote: host:port" — set by the shell.
    daemon_label: String,
    torrents: u64,
    download: String,
    upload: String,
    limits: RateLimits,
    alt_enabled: bool,
    /// The daemon's network kill switch is holding traffic back.
    kill_switch: bool,
    popover: bool,
    download_input: Option<gpui::Entity<TextInput>>,
    upload_input: Option<gpui::Entity<TextInput>>,
    _limit_request: Option<Task<()>>,
}

impl StatusBar {
    #[must_use]
    pub fn new() -> Self {
        Self {
            connection: Connection::Disconnected,
            daemon_label: "Local engine".to_owned(),
            torrents: 0,
            download: format::speed(&Default::default()),
            upload: format::speed(&Default::default()),
            limits: RateLimits::default(),
            alt_enabled: false,
            kill_switch: false,
            popover: false,
            download_input: None,
            upload_input: None,
            _limit_request: None,
        }
    }

    /// The connection state the badge shows.
    #[must_use]
    pub fn connection(&self) -> Connection {
        self.connection
    }

    pub fn set_connection(&mut self, connection: Connection, cx: &mut Context<Self>) {
        self.connection = connection;
        cx.notify();
    }

    pub fn set_daemon_label(&mut self, label: String, cx: &mut Context<Self>) {
        self.daemon_label = label;
        cx.notify();
    }

    /// Take the torrent total and session speeds from a poll.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot, cx: &mut Context<Self>) {
        self.torrents = snapshot.torrents.total;
        self.download = format::speed(&snapshot.stats.download_speed);
        self.upload = format::speed(&snapshot.stats.upload_speed);
        self.kill_switch = snapshot.stats.kill_switch_engaged;
        cx.notify();
    }

    /// Whether the kill-switch warning is shown.
    #[must_use]
    pub fn kill_switch_shown(&self) -> bool {
        self.kill_switch
    }

    /// The torrent count, download and upload text shown, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn shown(&self) -> (u64, &str, &str) {
        (self.torrents, &self.download, &self.upload)
    }

    /// Update the limits displayed in the status bar after a settings poll.
    pub fn apply_settings(&mut self, settings: &SettingsSnapshot, cx: &mut Context<Self>) {
        self.limits = settings.limits.clone();
        self.alt_enabled = settings.alt.enabled;
        cx.notify();
    }

    /// Fetch the current session limits when a daemon connection becomes ready.
    pub fn load_settings(&mut self, cx: &mut Context<Self>) {
        if !cx.has_global::<Bridge>() {
            return;
        }
        let entity = cx.entity();
        self._limit_request = Some(cx.spawn(async move |_, cx| {
            let reply = cx.update(|cx| {
                cx.global::<Bridge>()
                    .call(|client| async move { client.lock().await.settings().await })
            });
            if let Ok(Ok(settings)) = reply.await {
                entity.update(cx, |bar, cx| bar.apply_settings(&settings, cx));
            }
        }));
    }

    /// The tray's view: formatted speeds and the alt-speed switch.
    #[must_use]
    pub fn tray_status(&self) -> crate::tray::TrayStatus {
        crate::tray::TrayStatus {
            download: self.download.clone(),
            upload: self.upload.clone(),
            alt_enabled: self.alt_enabled,
        }
    }

    /// A tray limit preset: change one direction, keep the other. `None` is unlimited.
    pub fn set_limit_preset(
        &mut self,
        download_bps: Option<Option<u32>>,
        upload_bps: Option<Option<u32>>,
        cx: &mut Context<Self>,
    ) {
        if !cx.has_global::<Bridge>() {
            return;
        }
        let next = RateLimits {
            download_bps: download_bps.unwrap_or(self.limits.download_bps),
            upload_bps: upload_bps.unwrap_or(self.limits.upload_bps),
            ..self.limits.clone()
        };
        self.send_limits(next, cx);
    }

    pub fn toggle_alt_external(&mut self, cx: &mut Context<Self>) {
        self.toggle_alt(cx);
    }

    fn toggle_alt(&mut self, cx: &mut Context<Self>) {
        let previous = self.alt_enabled;
        let next = !previous;
        self.alt_enabled = next;
        cx.notify();
        let entity = cx.entity();
        self._limit_request = Some(cx.spawn(async move |_, cx| {
            let result = cx.update(|cx| {
                cx.global::<Bridge>().call(move |client| async move {
                    client.lock().await.set_alt_enabled(next).await
                })
            });
            let ok = result.await.is_ok_and(|reply| reply.is_ok());
            if !ok {
                entity.update(cx, |bar, cx| {
                    bar.alt_enabled = previous;
                    cx.notify();
                });
            }
        }));
    }

    fn apply_limits(&mut self, cx: &mut Context<Self>) {
        let download_bps = self
            .download_input
            .as_ref()
            .and_then(|input| input.read(cx).text().trim().parse::<u32>().ok());
        let upload_bps = self
            .upload_input
            .as_ref()
            .and_then(|input| input.read(cx).text().trim().parse::<u32>().ok());
        let next = RateLimits {
            download_bps,
            upload_bps,
            ..self.limits.clone()
        };
        self.popover = false;
        self.send_limits(next, cx);
    }

    fn send_limits(&mut self, next: RateLimits, cx: &mut Context<Self>) {
        let previous = self.limits.clone();
        self.limits = next.clone();
        cx.notify();
        let entity = cx.entity();
        self._limit_request = Some(cx.spawn(async move |_, cx| {
            let result = cx.update(|cx| {
                cx.global::<Bridge>()
                    .call(move |client| async move { client.lock().await.set_limits(&next).await })
            });
            if !result.await.is_ok_and(|reply| reply.is_ok()) {
                entity.update(cx, |bar, cx| {
                    bar.limits = previous;
                    cx.notify();
                });
            }
        }));
    }
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

fn badge_state(connection: Connection) -> ConnectionBadgeState {
    match connection {
        Connection::Disconnected => ConnectionBadgeState::Disconnected,
        Connection::Connecting => ConnectionBadgeState::Pairing,
        Connection::Connected => ConnectionBadgeState::Paired,
        Connection::Error => ConnectionBadgeState::Error,
    }
}

/// Height of the status strip along the bottom of the window.
pub const STATUS_BAR_HEIGHT: f32 = 26.0;
const _: () = assert!(
    STATUS_BAR_HEIGHT <= 28.0,
    "WI-5478: keep the strip at most 28px"
);

/// A subtle 1px vertical rule between two status segments.
fn hairline(colors: &fluent_core::ColorScheme) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(1.0))
        .h(px(14.0))
        .bg(colors.stroke_neutral_subtle)
}

/// One flat status segment: an optional icon and caption text, no button chrome.
fn segment(
    id: &'static str,
    icon: Option<&'static str>,
    text: String,
    color: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_1()
        .h_full()
        .px_2()
        .children(icon.map(|path| Icon::new(path).size(IconSize::Sm).color(color)))
        .child(Label::new(text).size(LabelSize::Caption).color(color))
}

impl StatusBar {
    /// Whether the speed-limit and alternative-speed segments are shown: only with a
    /// daemon to apply them to.
    #[must_use]
    pub fn limits_visible(&self) -> bool {
        self.connection == Connection::Connected
    }

    /// A segment that opens or toggles something: flat, with a hover wash.
    fn clickable(
        id: &'static str,
        icon: Option<&'static str>,
        text: String,
        color: gpui::Hsla,
        hover: gpui::Hsla,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        segment(id, icon, text, color)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(on_click)
    }
}

impl Render for StatusBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.download_input.is_none() {
            self.download_input = Some(cx.new(|_| TextInput::new().placeholder("Unlimited")));
            self.upload_input = Some(cx.new(|_| TextInput::new().placeholder("Unlimited")));
        }
        let me = cx.entity();
        let toggle = me.clone();
        let limits_open = me.clone();
        let apply = me.clone();
        let limits_text = format!(
            "{} / {}",
            format::rate_bps(self.limits.download_bps),
            format::rate_bps(self.limits.upload_bps)
        );
        let popover = self.popover && self.limits_visible();
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let radius = px(theme.radii.lg);
        let text = colors.on_neutral;
        let dim = muted(&colors);
        let hover = colors.subtle_hover;
        let close = me.clone();
        let escape = me.clone();
        let mut bar = div()
            .id("status-bar")
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .px_1()
            .h(px(STATUS_BAR_HEIGHT))
            .bg(colors.surface_dim)
            .border_t_1()
            .border_color(colors.stroke_neutral_subtle)
            .child(
                div().px_2().child(
                    ConnectionBadge::new("status-connection", badge_state(self.connection))
                        .label(self.connection.label()),
                ),
            )
            .child(hairline(&colors))
            .child(segment(
                "status-daemon",
                None,
                self.daemon_label.clone(),
                dim,
            ))
            .child(hairline(&colors))
            .child(segment(
                "status-torrents",
                None,
                format!("{} torrents", self.torrents),
                dim,
            ))
            .when(self.kill_switch, |bar| {
                bar.child(hairline(&colors)).child(segment(
                    "status-kill-switch",
                    None,
                    "Bound interface down: peer traffic stopped".to_owned(),
                    colors.status_warning,
                ))
            })
            .child(div().flex_1())
            .child(segment(
                "status-download",
                Some("icons/download.svg"),
                self.download.clone(),
                text,
            ))
            .child(hairline(&colors))
            .child(segment(
                "status-upload",
                Some("icons/upload.svg"),
                self.upload.clone(),
                text,
            ));
        if self.limits_visible() {
            let alt_color = if self.alt_enabled { colors.accent } else { dim };
            bar = bar
                .child(hairline(&colors))
                .child(Self::clickable(
                    "status-speed-limits",
                    Some("icons/signal.svg"),
                    limits_text,
                    dim,
                    hover,
                    move |_, _, cx| {
                        limits_open.update(cx, |bar, cx| {
                            bar.popover = true;
                            cx.notify();
                        });
                    },
                ))
                .child(hairline(&colors))
                .child(Self::clickable(
                    "status-alt-speed",
                    None,
                    if self.alt_enabled {
                        "Alt speed on".to_owned()
                    } else {
                        "Alt speed off".to_owned()
                    },
                    alt_color,
                    hover,
                    move |_, _, cx| {
                        toggle.update(cx, |bar, cx| bar.toggle_alt(cx));
                    },
                ));
        }
        #[cfg(test)]
        let bar = bar.debug_selector(|| "status-bar".into());
        bar.when(popover, |element| {
            // A floating card anchored above the bar's right end; painted last so it
            // sits over the screen content instead of widening the status strip.
            element.child(deferred(
                div()
                    .id("speed-limit-popover")
                    .absolute()
                    .right(px(12.0))
                    .bottom(px(STATUS_BAR_HEIGHT + 6.0))
                    .w(px(320.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(radius)
                    .bg(colors.surface)
                    .border_1()
                    .border_color(colors.stroke_neutral_subtle)
                    .shadow_lg()
                    .occlude()
                    .on_key_down(move |event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            escape.update(cx, |bar, cx| {
                                bar.popover = false;
                                cx.notify();
                            });
                            cx.stop_propagation();
                        }
                    })
                    .child(Label::new("Speed limits").size(LabelSize::Subtitle))
                    .child(
                        Label::new("Bytes per second; leave blank for unlimited (∞).")
                            .size(LabelSize::Caption)
                            .color(muted(&colors)),
                    )
                    .child(
                        Label::new(format!(
                            "Download (current: {})",
                            format::rate_bps(self.limits.download_bps)
                        ))
                        .size(LabelSize::Caption),
                    )
                    .child(self.download_input.clone().expect("created above"))
                    .child(
                        Label::new(format!(
                            "Upload (current: {})",
                            format::rate_bps(self.limits.upload_bps)
                        ))
                        .size(LabelSize::Caption),
                    )
                    .child(self.upload_input.clone().expect("created above"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .pt_1()
                            .child(Button::new("status-limit-cancel").label("Cancel").on_click(
                                move |_, _, cx| {
                                    close.update(cx, |bar, cx| {
                                        bar.popover = false;
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(
                                Button::new("status-limit-apply")
                                    .label("Apply")
                                    .appearance(ButtonAppearance::Accent)
                                    .on_click(move |_, _, cx| {
                                        apply.update(cx, |bar, cx| bar.apply_limits(cx));
                                    }),
                            ),
                    ),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use rtbit_client::{SessionStats, TorrentList};

    use super::*;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rtbit-client/tests/fixtures"
    );

    fn snapshot() -> Snapshot {
        let read = |name: &str| std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap();
        Snapshot {
            torrents: serde_json::from_str::<TorrentList>(&read("torrents.json")).unwrap(),
            stats: serde_json::from_str::<SessionStats>(&read("stats.json")).unwrap(),
        }
    }

    #[test]
    fn badge_state_maps_every_connection() {
        assert_eq!(
            badge_state(Connection::Disconnected),
            ConnectionBadgeState::Disconnected
        );
        assert_eq!(
            badge_state(Connection::Connecting),
            ConnectionBadgeState::Pairing
        );
        assert_eq!(
            badge_state(Connection::Connected),
            ConnectionBadgeState::Paired
        );
        assert_eq!(badge_state(Connection::Error), ConnectionBadgeState::Error);
    }

    #[test]
    fn new_bar_is_disconnected_with_zero_speeds() {
        let bar = StatusBar::default();
        assert_eq!(bar.connection(), Connection::Disconnected);
        assert_eq!(bar.torrents, 0);
        assert_eq!(bar.download, "0 B/s");
        assert_eq!(bar.upload, "0 B/s");
    }

    #[gpui::test]
    fn snapshot_sets_count_and_formatted_speeds(cx: &mut TestAppContext) {
        let bar = cx.new(|_| StatusBar::new());
        let snap = snapshot();
        bar.update(cx, |bar, cx| bar.apply_snapshot(&snap, cx));
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.torrents, 1);
            assert_eq!(bar.download, format::speed(&snap.stats.download_speed));
            assert_eq!(bar.upload, format::speed(&snap.stats.upload_speed));
            assert_ne!(bar.download, "0 B/s");
            assert!(bar.download.ends_with("/s"));
        });
    }

    #[gpui::test]
    fn later_snapshot_replaces_earlier_values(cx: &mut TestAppContext) {
        let bar = cx.new(|_| StatusBar::new());
        let mut snap = snapshot();
        bar.update(cx, |bar, cx| bar.apply_snapshot(&snap, cx));
        snap.torrents.total = 7;
        snap.stats.download_speed.mbps = 0.0;
        bar.update(cx, |bar, cx| bar.apply_snapshot(&snap, cx));
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.torrents, 7);
            assert_eq!(bar.download, "0 B/s");
        });
    }

    #[gpui::test]
    fn limit_controls_show_only_while_connected(cx: &mut TestAppContext) {
        let bar = cx.new(|_| StatusBar::new());
        for (connection, want) in [
            (Connection::Disconnected, false),
            (Connection::Connecting, false),
            (Connection::Error, false),
            (Connection::Connected, true),
        ] {
            bar.update(cx, |bar, cx| bar.set_connection(connection, cx));
            assert_eq!(bar.read_with(cx, |bar, _| bar.limits_visible()), want);
        }
    }

    #[gpui::test]
    fn the_bar_paints_slim(cx: &mut TestAppContext) {
        cx.update(fluent_core::Theme::init);
        let (_bar, mut vcx) = cx.add_window_view(|_, _| {
            let mut bar = StatusBar::new();
            bar.connection = Connection::Connected;
            bar
        });
        vcx.run_until_parked();
        let bounds = vcx.debug_bounds("status-bar").expect("status bar painted");
        assert!(
            bounds.size.height <= px(28.0),
            "status bar is {:?} tall",
            bounds.size.height
        );
    }

    #[gpui::test]
    fn set_connection_updates_state_and_keeps_numbers(cx: &mut TestAppContext) {
        let bar = cx.new(|_| StatusBar::new());
        let snap = snapshot();
        bar.update(cx, |bar, cx| bar.apply_snapshot(&snap, cx));
        bar.update(cx, |bar, cx| bar.set_connection(Connection::Error, cx));
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.connection(), Connection::Error);
            assert_eq!(bar.torrents, 1);
        });
    }

    #[gpui::test]
    fn daemon_label_defaults_to_local_and_can_be_changed(cx: &mut TestAppContext) {
        let bar = cx.new(|_| StatusBar::new());
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.daemon_label, "Local engine");
        });
        bar.update(cx, |bar, cx| {
            bar.set_daemon_label("Remote daemon".to_owned(), cx)
        });
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.daemon_label, "Remote daemon");
        });
    }
}
