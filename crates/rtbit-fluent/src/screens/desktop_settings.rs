//! The app-side Settings tabs (WI-5412): "Web UI / remote access", "Desktop", and the
//! "Connect to a remote daemon" entry at the bottom of Advanced.
//!
//! The screen builds a [`WebUiChange`](crate::local::WebUiChange) with
//! [`plan_web_ui`](crate::local::plan_web_ui). A new admin password goes to the running daemon
//! ([`LocalDaemon::change_password`](crate::local::LocalDaemon::change_password)) at once. A new
//! bind address or port needs the daemon restarted, so the screen asks the user to confirm, then
//! calls [`LocalDaemon::apply`](crate::local::LocalDaemon::apply).

use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Field, Label, Switch, TextInput};
use gpui::{App, AsyncApp, ClickEvent, Context, Div, Entity, WeakEntity, Window, div, prelude::*};

use super::settings::{SettingsEvent, SettingsScreen};
use crate::app_settings::{AppSettings, SettingsStore};
use crate::local::{
    LocalDaemon, RestartPlan, WebUiChange, WebUiDraft, WebUiPlan, plan_web_ui, web_ui_url,
};
use crate::{associations, autostart};

/// The app-side tabs' state.
pub struct DesktopForm {
    port: Entity<TextInput>,
    current: Entity<TextInput>,
    password: Entity<TextInput>,
    confirm: Entity<TextInput>,
    remote_access: bool,
    local: Option<Entity<LocalDaemon>>,
    /// A validated change waiting for the user's "Restart engine".
    pending: Option<WebUiChange>,
    applying: bool,
    error: Option<String>,
    notice: Option<String>,
}

impl DesktopForm {
    pub fn new(cx: &mut Context<SettingsScreen>) -> Self {
        Self {
            port: cx.new(|_| TextInput::new()),
            current: cx.new(|_| {
                TextInput::new()
                    .placeholder("Current admin password")
                    .masked(true)
            }),
            password: cx.new(|_| {
                TextInput::new()
                    .placeholder("New admin password")
                    .masked(true)
            }),
            confirm: cx.new(|_| {
                TextInput::new()
                    .placeholder("Confirm password")
                    .masked(true)
            }),
            remote_access: false,
            local: None,
            pending: None,
            applying: false,
            error: None,
            notice: None,
        }
    }
}

/// The app settings, or the defaults when none are installed (tests).
#[must_use]
pub fn prefs(cx: &App) -> AppSettings {
    cx.try_global::<SettingsStore>()
        .map(|store| store.settings.clone())
        .unwrap_or_default()
}

/// Change and save the app settings.
pub fn update_prefs(cx: &mut App, change: impl FnOnce(&mut AppSettings)) {
    if !cx.has_global::<SettingsStore>() {
        cx.set_global(SettingsStore::default());
    }
    cx.global_mut::<SettingsStore>().update(change);
}

impl SettingsScreen {
    /// The managed daemon the Web UI tab configures; `None` when no local engine is installed.
    pub fn set_local(&mut self, local: Option<Entity<LocalDaemon>>, cx: &mut Context<Self>) {
        self.desktop.local = local;
        self.reset_web_ui(cx);
    }

    /// Refill the Web UI tab from the running settings and clear the password fields.
    pub fn reset_web_ui(&mut self, cx: &mut Context<Self>) {
        if let Some(local) = &self.desktop.local {
            let current = local.read(cx).web_ui();
            self.desktop.remote_access = current.remote_access;
            let port = current.port.to_string();
            self.desktop
                .port
                .update(cx, |field, cx| field.set_value(&port, cx));
        }
        self.clear_passwords(cx);
        self.desktop.pending = None;
        self.desktop.error = None;
        cx.notify();
    }

    fn clear_passwords(&mut self, cx: &mut Context<Self>) {
        let form = &self.desktop;
        for field in [&form.current, &form.password, &form.confirm] {
            field.update(cx, |field, cx| field.set_value("", cx));
        }
    }

    /// The Web UI tab as the user left it.
    pub fn web_ui_draft(&self, cx: &App) -> WebUiDraft {
        WebUiDraft {
            remote_access: self.desktop.remote_access,
            port: self.desktop.port.read(cx).text().to_owned(),
            current: self.desktop.current.read(cx).text().to_owned(),
            password: self.desktop.password.read(cx).text().to_owned(),
            confirm: self.desktop.confirm.read(cx).text().to_owned(),
        }
    }

    /// Flip the remote-access switch (applied with the rest of the tab).
    pub fn set_remote_access(&mut self, on: bool, cx: &mut Context<Self>) {
        self.desktop.remote_access = on;
        self.desktop.pending = None;
        cx.notify();
    }

    /// The restart waiting for confirmation, if any.
    #[must_use]
    pub fn pending_restart(&self) -> Option<&RestartPlan> {
        self.desktop.pending.as_ref()?.restart.as_ref()
    }

    /// The Web UI tab's error message.
    #[must_use]
    pub fn web_ui_error(&self) -> Option<&str> {
        self.desktop.error.as_deref()
    }

    /// "Apply": validate, then ask for confirmation when the engine must restart. A password
    /// change alone applies at once.
    pub fn request_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        let Some(local) = &self.desktop.local else {
            return;
        };
        let current = local.read(cx).web_ui();
        self.desktop.notice = None;
        match plan_web_ui(&current, &self.web_ui_draft(cx)) {
            Err(message) => {
                self.desktop.error = Some(message);
                self.desktop.pending = None;
            }
            Ok(WebUiPlan::Unchanged) => {
                self.desktop.error = None;
                self.desktop.notice = Some("Nothing to change.".to_owned());
            }
            Ok(WebUiPlan::Apply(change)) => {
                self.desktop.error = None;
                if change.restart.is_none() {
                    self.apply_web_ui(change, cx);
                } else {
                    self.desktop.pending = Some(change);
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        self.desktop.pending = None;
        cx.notify();
    }

    /// "Restart engine": apply the confirmed change.
    pub fn confirm_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.desktop.pending.take() {
            self.apply_web_ui(change, cx);
        }
    }

    /// Change the password on the running engine, then restart it if the change needs that. A
    /// failed password change leaves the engine as it is. Saved settings follow the outcome.
    fn apply_web_ui(&mut self, change: WebUiChange, cx: &mut Context<Self>) {
        let Some(local) = self.desktop.local.clone() else {
            return;
        };
        if self.desktop.applying {
            return;
        }
        self.desktop.applying = true;
        let WebUiChange { password, restart } = change;
        let password =
            password.map(|password| local.update(cx, |l, cx| l.change_password(password, cx)));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = async {
                if let Some(task) = password {
                    task.await?;
                    // Typed passwords are done with, even if the restart below fails.
                    let _ = this.update(cx, |this, cx| this.clear_passwords(cx));
                }
                let Some(plan) = restart else {
                    return Ok("The admin password is changed.");
                };
                let remote_access = plan.remote_access;
                local.update(cx, |l, cx| l.apply(plan, cx)).await?;
                cx.update(|cx| update_prefs(cx, |prefs| prefs.remote_access = remote_access));
                Ok::<_, String>("Applied. The engine is starting again.")
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.desktop.applying = false;
                match result {
                    Ok(message) => {
                        this.reset_web_ui(cx);
                        this.desktop.notice = Some(message.to_owned());
                    }
                    Err(message) => this.desktop.error = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Closing the window keeps rustTorrent in the tray.
    pub fn set_close_to_tray(&mut self, on: bool, cx: &mut Context<Self>) {
        update_prefs(cx, |prefs| prefs.close_to_tray = on);
        cx.notify();
    }

    /// Start at login: write or remove the OS entry, then save.
    pub fn set_start_at_login(&mut self, on: bool, cx: &mut Context<Self>) {
        match autostart::set_enabled(on) {
            Ok(()) => {
                update_prefs(cx, |prefs| prefs.start_at_login = on);
                self.desktop.error = None;
            }
            Err(err) => {
                self.desktop.error = Some(format!("Could not change start at login: {err}"));
            }
        }
        cx.notify();
    }

    /// Associate with `.torrent` files and magnet links: write or remove the OS entries,
    /// then save.
    pub fn set_associate_torrents(&mut self, on: bool, cx: &mut Context<Self>) {
        match associations::set_enabled(on) {
            Ok(()) => {
                update_prefs(cx, |prefs| prefs.associate_torrents = on);
                self.desktop.error = None;
            }
            Err(err) => {
                self.desktop.error = Some(format!("Could not change the associations: {err}"));
            }
        }
        cx.notify();
    }

    pub(super) fn web_ui_body(&self, me: &Entity<Self>, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap_3();
        if self.desktop.local.is_none() || prefs(cx).remote_mode {
            return body.child(Label::new(
                "These settings are for the rustTorrent engine on this computer. You are \
                 connected to another daemon (Settings > Advanced).",
            ));
        }
        let port = self
            .desktop
            .port
            .read(cx)
            .text()
            .trim()
            .parse::<u16>()
            .unwrap_or_default();
        let needs_current = self
            .desktop
            .local
            .as_ref()
            .is_some_and(|local| local.read(cx).web_ui().needs_current);
        let switch_me = me.clone();
        body = body
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("web-ui-remote")
                            .on(self.desktop.remote_access)
                            .on_click(move |next, _, _, cx| {
                                switch_me.update(cx, |s, cx| s.set_remote_access(next, cx));
                            }),
                    )
                    .child(Label::new(
                        "Allow access from other devices (restarts the engine)",
                    )),
            )
            .children(
                firewall_note(self.desktop.remote_access, cfg!(windows))
                    .map(|note| MessageBar::new(note).intent(MessageIntent::Warning)),
            )
            .child(Field::new(self.desktop.port.clone()).label("Port (restarts the engine)"))
            .child(Label::new(
                "Admin password: set one to sign in from a browser, Sonarr or Radarr. Changing \
                 it signs out every other device.",
            ))
            .children(needs_current.then(|| {
                Label::new(
                    "This account was set up outside the app, so enter its current password \
                     too. It is then named \"admin\". If you forgot the password, run \
                     \"rtbit auth reset-password\".",
                )
            }))
            .children(
                needs_current
                    .then(|| Field::new(self.desktop.current.clone()).label("Current password")),
            )
            .child(Field::new(self.desktop.password.clone()).label("New password"))
            .child(Field::new(self.desktop.confirm.clone()).label("Confirm password"))
            .child(Label::new(format!(
                "Web UI and API address (Sonarr/Radarr: qBittorrent client, username admin): {}",
                web_ui_url(self.desktop.remote_access, port)
            )));
        if let Some(message) = &self.desktop.error {
            body = body.child(MessageBar::new(message.clone()).intent(MessageIntent::Error));
        }
        if let Some(message) = &self.desktop.notice {
            body = body.child(Label::new(message.clone()));
        }
        if self.desktop.pending.is_some() {
            return body
                .child(MessageBar::new(
                    "Applying restarts the engine. Downloads pause for a few seconds.",
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("web-ui-confirm")
                                .label("Restart engine")
                                .appearance(ButtonAppearance::Accent)
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    s.confirm_web_ui_apply(cx);
                                })),
                        )
                        .child(
                            Button::new("web-ui-cancel")
                                .label("Cancel")
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    s.cancel_web_ui_apply(cx);
                                })),
                        ),
                );
        }
        body.child(
            div().flex().child(
                Button::new("web-ui-apply")
                    .label(if self.desktop.applying {
                        "Applying…"
                    } else {
                        "Apply"
                    })
                    .appearance(ButtonAppearance::Accent)
                    .disabled(self.desktop.applying)
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.request_web_ui_apply(cx))),
            ),
        )
    }

    pub(super) fn desktop_body(&self, me: &Entity<Self>, cx: &mut Context<Self>) -> Div {
        let prefs = prefs(cx);
        let tray_me = me.clone();
        let login_me = me.clone();
        let assoc_me = me.clone();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("desktop-tray")
                            .on(prefs.close_to_tray)
                            .on_click(move |next, _, _, cx| {
                                tray_me.update(cx, |s, cx| s.set_close_to_tray(next, cx));
                            }),
                    )
                    .child(Label::new(
                        "Closing the window keeps rustTorrent running in the tray",
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("desktop-login")
                            .on(prefs.start_at_login)
                            .on_click(move |next, _, _, cx| {
                                login_me.update(cx, |s, cx| s.set_start_at_login(next, cx));
                            }),
                    )
                    .child(Label::new("Start rustTorrent when I sign in")),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Switch::new("desktop-associate")
                            .on(prefs.associate_torrents)
                            .on_click(move |next, _, _, cx| {
                                assoc_me.update(cx, |s, cx| s.set_associate_torrents(next, cx));
                            }),
                    )
                    .child(Label::new("Associate with .torrent files and magnet links")),
            );
        body = body
            .child(pref_switch(
                "desktop-confirm-quit",
                prefs.confirm_quit_active,
                "Ask before quitting while torrents are downloading",
                |p, on| p.confirm_quit_active = on,
            ))
            .child(Label::new("Notifications"))
            .child(pref_switch(
                "desktop-notify-completed",
                prefs.notify_completed,
                "Notify when a download finishes",
                |p, on| p.notify_completed = on,
            ))
            .child(pref_switch(
                "desktop-notify-errors",
                prefs.notify_errors,
                "Notify when a torrent has an error",
                |p, on| p.notify_errors = on,
            ))
            .child(pref_switch(
                "desktop-notify-added",
                prefs.notify_added,
                "Notify when a torrent is added elsewhere (RSS, Web UI)",
                |p, on| p.notify_added = on,
            ));
        if let Some(message) = &self.desktop.error {
            body = body.child(MessageBar::new(message.clone()).intent(MessageIntent::Error));
        }
        body
    }

    /// The bottom of Advanced: switch between the local engine and a remote daemon.
    pub(super) fn remote_section(&self, cx: &mut Context<Self>) -> Div {
        let remote = prefs(cx).remote_mode;
        let mut section = div().flex().flex_col().items_start().gap_2().pt_4();
        if remote {
            section = section
                .child(Label::new("Connected to a remote daemon."))
                .children(self.desktop.local.is_some().then(|| {
                    Button::new("settings-use-local")
                        .label("Use the rustTorrent engine on this computer")
                        .on_click(cx.listener(|_, _: &ClickEvent, _: &mut Window, cx| {
                            cx.emit(SettingsEvent::UseLocalDaemon);
                        }))
                }));
        } else {
            section = section
                .child(Label::new(
                    "rustTorrent runs its own engine on this computer. You can manage another \
                     rtbit daemon instead; the local engine stops while you do.",
                ))
                .child(
                    Button::new("settings-use-remote")
                        .label("Connect to a remote daemon…")
                        .on_click(cx.listener(|_, _: &ClickEvent, _: &mut Window, cx| {
                            cx.emit(SettingsEvent::UseRemoteDaemon);
                        })),
                );
        }
        section
    }
}

/// Shown on Windows while remote access is on. The installer's firewall rule lets the engine
/// in on Domain and Private networks only, so on a Public network other devices cannot reach
/// the Web UI. The app does not add a rule itself: that needs elevation (WI-5443).
const FIREWALL_NOTE: &str = "Windows Firewall lets other devices reach the engine on Domain and \
     Private networks only. On a network marked Public, set it to Private in Windows Settings, \
     or allow rtbit.exe in Windows Firewall.";

fn firewall_note(remote_access: bool, windows: bool) -> Option<&'static str> {
    (remote_access && windows).then_some(FIREWALL_NOTE)
}

/// A Settings > Desktop switch that writes one app setting (WI-5547).
fn pref_switch(
    id: &'static str,
    on: bool,
    label: &'static str,
    set: fn(&mut crate::app_settings::AppSettings, bool),
) -> Div {
    div()
        .flex()
        .gap_2()
        .items_center()
        .child(Switch::new(id).on(on).on_click(move |next, _, _, cx| {
            update_prefs(cx, |prefs| set(prefs, next));
            cx.refresh_windows();
        }))
        .child(Label::new(label))
}

#[cfg(test)]
mod tests {
    /// WI-5443 item 6: turning remote access on in Windows says where the firewall lets
    /// other devices in.
    #[test]
    fn remote_access_on_windows_shows_the_firewall_note() {
        assert_eq!(super::firewall_note(true, true), Some(super::FIREWALL_NOTE));
        assert_eq!(super::firewall_note(false, true), None);
        assert_eq!(super::firewall_note(true, false), None);
    }

    use gpui::TestAppContext;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::bridge::Bridge;
    use crate::daemon::AdminPassword;
    use crate::local::PASSWORD_FIRST;
    use crate::local::fake::{FAKE_KEYCHAIN_KEY, Fake};

    fn screen_with_local(
        cx: &mut TestAppContext,
        root: &std::path::Path,
        fake: &Fake,
    ) -> (Entity<SettingsScreen>, Entity<LocalDaemon>) {
        let local = cx.new(|_| fake.daemon(root));
        local.update(cx, |l, cx| l.start(cx));
        fake.running(3030);
        local.update(cx, |l, cx| l.poll(cx));
        let screen = cx.new(SettingsScreen::new);
        screen.update(cx, |s, cx| s.set_local(Some(local.clone()), cx));
        (screen, local)
    }

    fn type_into(screen: &Entity<SettingsScreen>, cx: &mut TestAppContext, password: &str) {
        screen.update(cx, |s, cx| {
            for field in [&s.desktop.password, &s.desktop.confirm] {
                field.update(cx, |f, cx| f.set_value(password, cx));
            }
        });
    }

    #[gpui::test]
    fn remote_access_without_a_password_is_refused_before_any_restart(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        fake.state().password = Some(AdminPassword::generate());
        let (screen, _local) = screen_with_local(cx, dir.path(), &fake);
        screen.update(cx, |s, cx| {
            s.set_remote_access(true, cx);
            s.request_web_ui_apply(cx);
        });
        screen.read_with(cx, |s, _| {
            assert_eq!(s.web_ui_error(), Some(PASSWORD_FIRST));
            assert!(s.pending_restart().is_none());
        });
        assert_eq!(fake.state().stops, 0);
    }

    /// A daemon that signs in with `new_password` and answers a password change with `status`,
    /// and a bridge signed in to it.
    fn serve_password_change(
        cx: &mut TestAppContext,
        status: u16,
    ) -> (tokio::runtime::Runtime, MockServer) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let tokens = r#"{"access_token":"a","refresh_token":"r","role":"admin"}"#;
        let ok = ResponseTemplate::new(200).set_body_raw(tokens, "application/json");
        let server = runtime.block_on(async {
            let server = MockServer::start().await;
            for route in ["/auth/login", "/auth/refresh"] {
                Mock::given(method("POST"))
                    .and(path(route))
                    .respond_with(ok.clone())
                    .mount(&server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path("/auth/change_credentials"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            server
        });
        let bridge = Bridge::new(&server.uri()).unwrap();
        let login =
            bridge.call(|client| async move { client.lock().await.login("admin", "old").await });
        runtime.block_on(login).unwrap().unwrap();
        cx.update(|cx| bridge.install(cx));
        (runtime, server)
    }

    /// The JSON bodies posted to `route`, in order.
    fn posted(
        runtime: &tokio::runtime::Runtime,
        server: &MockServer,
        route: &str,
    ) -> Vec<serde_json::Value> {
        let requests = runtime.block_on(server.received_requests()).unwrap();
        requests
            .iter()
            .filter(|r| r.url.path() == route)
            .map(|r| r.body_json().unwrap())
            .collect()
    }

    fn settle(screen: &Entity<SettingsScreen>, cx: &mut TestAppContext) {
        for _ in 0..500 {
            cx.run_until_parked();
            if screen.read_with(cx, |s, _| !s.desktop.applying) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the change never finished");
    }

    /// WI-5577: the password goes to the running daemon; nothing restarts.
    #[gpui::test]
    fn a_password_change_uses_the_api_without_a_restart(cx: &mut TestAppContext) {
        let (runtime, server) = serve_password_change(cx, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let old = AdminPassword::generate();
        fake.state().password = Some(old.clone());
        let (screen, local) = screen_with_local(cx, dir.path(), &fake);
        fake.running(server.address().port());
        local.update(cx, |l, cx| l.poll(cx));

        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| s.request_web_ui_apply(cx));
        settle(&screen, cx);

        screen.read_with(cx, |s, cx| {
            assert_eq!(s.web_ui_error(), None);
            assert!(s.pending_restart().is_none());
            assert_eq!(s.web_ui_draft(cx).password, "");
        });
        assert_eq!(
            posted(&runtime, &server, "/auth/change_credentials"),
            [serde_json::json!({
                "current_password": old.expose(),
                "new_username": null,
                "new_password": "a long password",
            })]
        );
        // The change ended the session, so the app signed in again with the new password.
        let logins = posted(&runtime, &server, "/auth/login");
        assert_eq!(logins.last().unwrap()["password"], "a long password");
        let state = fake.state();
        assert_eq!((state.stops, state.started.len()), (0, 1));
        assert!(state.identity_checks > 0);
        let chosen = AdminPassword::from_user("a long password".into());
        assert_eq!(state.remembered, [(FAKE_KEYCHAIN_KEY.to_owned(), chosen)]);
        drop(state);
        assert!(local.read_with(cx, |l, _| l.web_ui().password_set));
    }

    /// An account made outside the app: its typed password is sent, and it is renamed.
    #[gpui::test]
    fn an_outside_account_needs_its_current_password(cx: &mut TestAppContext) {
        let (runtime, server) = serve_password_change(cx, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let (screen, local) = screen_with_local(cx, dir.path(), &fake);
        fake.running(server.address().port());
        local.update(cx, |l, cx| l.poll(cx));

        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| s.request_web_ui_apply(cx));
        assert!(screen.read_with(cx, |s, _| s.web_ui_error().is_some()));
        screen.update(cx, |s, cx| {
            s.desktop
                .current
                .update(cx, |f, cx| f.set_value("theirs", cx));
            s.request_web_ui_apply(cx);
        });
        settle(&screen, cx);
        assert!(screen.read_with(cx, |s, _| s.web_ui_error().is_none()));
        let sent = posted(&runtime, &server, "/auth/change_credentials");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["current_password"], "theirs");
        assert_eq!(sent[0]["new_username"], "admin");
    }

    /// A refused password stops there: no restart, nothing kept, remote access stays off.
    #[gpui::test]
    fn a_refused_password_change_does_not_restart(cx: &mut TestAppContext) {
        let (_runtime, server) = serve_password_change(cx, 401);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        fake.state().password = Some(AdminPassword::generate());
        let (screen, local) = screen_with_local(cx, dir.path(), &fake);
        fake.running(server.address().port());
        local.update(cx, |l, cx| l.poll(cx));
        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| {
            s.set_remote_access(true, cx);
            s.request_web_ui_apply(cx);
            s.confirm_web_ui_apply(cx);
        });
        settle(&screen, cx);
        let error = screen.read_with(cx, |s, _| s.web_ui_error().map(str::to_owned));
        assert_eq!(
            error.as_deref(),
            Some("The current admin password is wrong.")
        );
        assert_eq!(fake.state().stops, 0);
        assert!(fake.state().remembered.is_empty());
        assert!(!cx.update(|cx| prefs(cx)).remote_access);
    }

    /// The bridge is signed in to some other daemon: the password must not go there.
    #[gpui::test]
    fn a_password_change_is_not_sent_to_another_daemon(cx: &mut TestAppContext) {
        let (runtime, server) = serve_password_change(cx, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        fake.state().password = Some(AdminPassword::generate());
        let (screen, _local) = screen_with_local(cx, dir.path(), &fake);
        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| s.request_web_ui_apply(cx));
        settle(&screen, cx);
        assert!(screen.read_with(cx, |s, _| s.web_ui_error().is_some()));
        assert!(posted(&runtime, &server, "/auth/change_credentials").is_empty());
    }

    #[gpui::test]
    fn confirmed_change_sets_the_password_then_restarts(cx: &mut TestAppContext) {
        let (runtime, server) = serve_password_change(cx, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        fake.state().password = Some(AdminPassword::generate());
        let (screen, local) = screen_with_local(cx, dir.path(), &fake);
        fake.running(server.address().port());
        local.update(cx, |l, cx| l.poll(cx));
        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| {
            s.set_remote_access(true, cx);
            s.request_web_ui_apply(cx);
        });
        // Nothing changes until the user confirms.
        assert!(screen.read_with(cx, |s, _| s.pending_restart().is_some()));
        screen.update(cx, |s, cx| s.cancel_web_ui_apply(cx));
        assert!(screen.read_with(cx, |s, _| s.pending_restart().is_none()));
        assert_eq!(fake.state().stops, 0);
        assert!(posted(&runtime, &server, "/auth/change_credentials").is_empty());

        screen.update(cx, |s, cx| s.request_web_ui_apply(cx));
        screen.update(cx, |s, cx| s.confirm_web_ui_apply(cx));
        settle(&screen, cx);
        let state = fake.state();
        assert_eq!((state.stops, state.remembered.len()), (1, 1));
        let last = state.started.last().unwrap();
        assert!(last.launcher.bind_ip.is_unspecified());
        drop(state);
        assert!(cx.update(|cx| prefs(cx)).remote_access);
        // The password fields are cleared after the apply.
        screen.read_with(cx, |s, cx| assert_eq!(s.web_ui_draft(cx).password, ""));
    }

    #[gpui::test]
    fn port_only_change_plans_a_restart_on_loopback(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let (screen, _local) = screen_with_local(cx, dir.path(), &fake);
        screen.update(cx, |s, cx| {
            s.desktop.port.update(cx, |f, cx| f.set_value("9090", cx));
            s.request_web_ui_apply(cx);
        });
        let plan = screen
            .read_with(cx, |s, _| s.pending_restart().cloned())
            .unwrap();
        assert_eq!(plan.port, 9090);
        assert!(plan.bind_ip.is_loopback());
        assert!(screen.read_with(cx, |s, _| {
            s.desktop.pending.as_ref().unwrap().password.is_none()
        }));
    }
}
