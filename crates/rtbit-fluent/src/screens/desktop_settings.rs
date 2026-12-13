//! The app-side Settings tabs (WI-5412): "Web UI / remote access", "Desktop", and the
//! "Connect to a remote daemon" entry at the bottom of Advanced.
//!
//! Web UI changes (bind address, port, admin password) need the managed daemon restarted. The
//! screen builds a [`RestartPlan`](crate::local::RestartPlan) with
//! [`plan_web_ui`](crate::local::plan_web_ui), asks the user to confirm, then hands the plan to
//! [`LocalDaemon::apply`](crate::local::LocalDaemon::apply).

use fluent_layout::{MessageBar, MessageIntent};
use fluent_primitives::{Button, ButtonAppearance, Field, Label, Switch, TextInput};
use gpui::{App, AsyncApp, ClickEvent, Context, Div, Entity, WeakEntity, Window, div, prelude::*};

use super::settings::{SettingsEvent, SettingsScreen};
use crate::app_settings::{AppSettings, SettingsStore};
use crate::local::{LocalDaemon, RestartPlan, WebUiDraft, WebUiPlan, plan_web_ui, web_ui_url};
use crate::{associations, autostart};

/// The app-side tabs' state.
pub struct DesktopForm {
    port: Entity<TextInput>,
    password: Entity<TextInput>,
    confirm: Entity<TextInput>,
    remote_access: bool,
    local: Option<Entity<LocalDaemon>>,
    /// A validated plan waiting for the user's "Restart engine".
    pending: Option<RestartPlan>,
    applying: bool,
    error: Option<String>,
    notice: Option<String>,
}

impl DesktopForm {
    pub fn new(cx: &mut Context<SettingsScreen>) -> Self {
        Self {
            port: cx.new(|_| TextInput::new()),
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
        let password_set = prefs(cx).password_set;
        if let Some(local) = &self.desktop.local {
            let current = local.read(cx).web_ui(password_set);
            self.desktop.remote_access = current.remote_access;
            let port = current.port.to_string();
            self.desktop
                .port
                .update(cx, |field, cx| field.set_value(&port, cx));
        }
        for field in [&self.desktop.password, &self.desktop.confirm] {
            field.update(cx, |field, cx| field.set_value("", cx));
        }
        self.desktop.pending = None;
        self.desktop.error = None;
        cx.notify();
    }

    /// The Web UI tab as the user left it.
    pub fn web_ui_draft(&self, cx: &App) -> WebUiDraft {
        WebUiDraft {
            remote_access: self.desktop.remote_access,
            port: self.desktop.port.read(cx).text().to_owned(),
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

    /// The plan waiting for confirmation, if any.
    #[must_use]
    pub fn pending_restart(&self) -> Option<&RestartPlan> {
        self.desktop.pending.as_ref()
    }

    /// The Web UI tab's error message.
    #[must_use]
    pub fn web_ui_error(&self) -> Option<&str> {
        self.desktop.error.as_deref()
    }

    /// "Apply": validate, then ask for confirmation before the restart.
    pub fn request_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        let Some(local) = &self.desktop.local else {
            return;
        };
        let current = local.read(cx).web_ui(prefs(cx).password_set);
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
            Ok(WebUiPlan::Restart(plan)) => {
                self.desktop.error = None;
                self.desktop.pending = Some(plan);
            }
        }
        cx.notify();
    }

    pub fn cancel_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        self.desktop.pending = None;
        cx.notify();
    }

    /// "Restart engine": apply the confirmed plan. Saved settings follow the outcome.
    pub fn confirm_web_ui_apply(&mut self, cx: &mut Context<Self>) {
        let (Some(local), Some(plan)) = (self.desktop.local.clone(), self.desktop.pending.take())
        else {
            return;
        };
        self.desktop.applying = true;
        let remote_access = plan.remote_access;
        let new_password = plan.new_password.is_some();
        let task = local.update(cx, |local, cx| local.apply(plan, cx));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.desktop.applying = false;
                match result {
                    Ok(()) => {
                        update_prefs(cx, |prefs| {
                            prefs.remote_access = remote_access;
                            prefs.password_set |= new_password;
                        });
                        this.reset_web_ui(cx);
                        this.desktop.notice =
                            Some("Applied. The engine is starting again.".to_owned());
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
                 it restarts the engine, and the admin account is then named \"admin\" (an \
                 account with another name is renamed).",
            ))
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
                        "Restarting…"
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

    use super::*;
    use crate::local::PASSWORD_FIRST;
    use crate::local::fake::Fake;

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

    #[gpui::test]
    fn confirmed_change_restarts_and_records_the_password(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let (screen, _local) = screen_with_local(cx, dir.path(), &fake);
        type_into(&screen, cx, "a long password");
        screen.update(cx, |s, cx| {
            s.set_remote_access(true, cx);
            s.request_web_ui_apply(cx);
        });
        // Nothing restarts until the user confirms.
        assert!(screen.read_with(cx, |s, _| s.pending_restart().is_some()));
        assert_eq!(fake.state().stops, 0);
        screen.update(cx, |s, cx| s.cancel_web_ui_apply(cx));
        assert!(screen.read_with(cx, |s, _| s.pending_restart().is_none()));

        screen.update(cx, |s, cx| s.request_web_ui_apply(cx));
        screen.update(cx, |s, cx| s.confirm_web_ui_apply(cx));
        cx.run_until_parked();
        let state = fake.state();
        assert_eq!(state.stops, 1);
        assert_eq!(state.resets.len(), 1);
        assert!(
            state
                .started
                .last()
                .unwrap()
                .launcher
                .bind_ip
                .is_unspecified()
        );
        drop(state);
        let prefs = cx.update(|cx| prefs(cx));
        assert!(prefs.remote_access && prefs.password_set);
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
        assert!(plan.new_password.is_none());
    }
}
