//! Window shell: navigation sidebar, screen routing and status bar, inside a `Workspace`.

use fluent_app::WindowTitle;
use gpui::{
    AnyElement, App, ClipboardItem, Context, DragMoveEvent, Entity, ExternalPaths, IntoElement,
    Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use rtbit_ui_core::{Connection, Screen, Snapshot, StatusFilter};

use fluent_core::ThemeProvider as _;
use fluent_layout::{
    ConfirmModal, ContextMenuItem, MenuBar, MenuItemDef, MessageBar, MessageIntent, Toast,
    ToastStack, Toolbar, ToolbarItem,
};
use fluent_primitives::{Button, ButtonAppearance, Divider, Label, LabelSize};

use crate::app_settings::SettingsStore;
use crate::bridge::Bridge;
use crate::daemon::DaemonNotice;
use crate::local::{LocalDaemon, LocalEvent, LocalPhase};
use crate::screens::MainScreen;
use crate::screens::autobrr::AutobrrScreen;
use crate::screens::connect::{ConnectEvent, ConnectScreen};
use crate::screens::main_screen::{MainCommand, MainEvent};
use crate::screens::rss::RssScreen;
use crate::screens::settings::{SettingsEvent, SettingsScreen};
use crate::widgets::app_toolbar::{self, Command, Entry, Slot};
use crate::widgets::command_palette::{CommandPalette, PaletteEvent, default_items};
use crate::widgets::sidebar::{
    SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, SIDEBAR_WIDTH, SideItem, muted, strip,
};
use crate::widgets::status_bar::StatusBar;
use crate::window_state::WindowState;

gpui::actions!(shell, [OpenCommandPalette]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("ctrl-k", OpenCommandPalette, None),
        gpui::KeyBinding::new("ctrl-shift-p", OpenCommandPalette, None),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropKind {
    TorrentFiles,
    Magnet,
    Other,
}

pub(crate) fn classify_drop(paths: Option<&ExternalPaths>, text: Option<&str>) -> DropKind {
    if paths.is_some_and(|paths| {
        !paths.paths().is_empty()
            && paths.paths().iter().all(|path| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"))
            })
    }) {
        return DropKind::TorrentFiles;
    }
    if text.is_some_and(|text| text.trim_start().starts_with("magnet:?")) {
        return DropKind::Magnet;
    }
    DropKind::Other
}

/// Screens reachable from the sidebar. Connect and Setup come before login and are not listed.
const NAV: [(&str, &str, Screen); 4] = [
    ("torrents", "Torrents", Screen::Main),
    ("rss", "RSS", Screen::Rss),
    ("autobrr", "Autobrr", Screen::Autobrr),
    ("settings", "Settings", Screen::Settings),
];

/// The Fluent icon for a sidebar destination.
fn nav_icon(id: &str) -> &'static str {
    match id {
        "torrents" => "icons/download.svg",
        "rss" => "icons/rss.svg",
        "autobrr" => "icons/signal.svg",
        _ => "icons/settings.svg",
    }
}

/// What the sidebar splitter carries while it is dragged. It draws nothing under the
/// pointer; the sidebar itself follows the drag.
#[derive(Clone, Copy)]
struct SidebarDrag;

impl Render for SidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A sidebar width the user may drag to, clamped to sensible bounds.
fn clamp_sidebar_width(width: f32) -> f32 {
    width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
}

/// Width of the filter box at the right end of the toolbar.
const FILTER_WIDTH: f32 = 280.0;

/// A click handler that runs `command` on the shell.
fn run_on(
    shell: &gpui::WeakEntity<Shell>,
    command: Command,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let shell = shell.clone();
    move |_, _, cx| {
        let _ = shell.update(cx, |shell, cx| shell.run_command(command, cx));
    }
}

/// The menu bar's items for `ctx`, one list per top-level menu.
fn menu_items(
    ctx: app_toolbar::Context,
    shell: &gpui::WeakEntity<Shell>,
) -> Vec<(&'static str, Vec<ContextMenuItem>)> {
    app_toolbar::MENUS
        .iter()
        .map(|(label, entries)| {
            let items = entries
                .iter()
                .map(|entry| match *entry {
                    Entry::Separator => MenuItemDef::separator(),
                    Entry::Item(command) => {
                        let item = MenuItemDef::action(command.label(), run_on(shell, command));
                        let item = match command.shortcut() {
                            Some(shortcut) => item.shortcut(shortcut),
                            None => item,
                        };
                        item.disabled(!command.enabled(ctx))
                    }
                    Entry::Radio(command) => MenuItemDef::radio(
                        command.label(),
                        command.screen() == Some(ctx.screen),
                        run_on(shell, command),
                    )
                    .disabled(!command.enabled(ctx)),
                })
                .collect();
            (*label, items)
        })
        .collect()
}

/// Width of the sign-in / engine card on the pre-login screens.
const CARD_WIDTH: f32 = 440.0;

/// Which daemon the shell talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The managed local daemon, signed in automatically. The default.
    Local,
    /// The local daemon has an account the app did not make: the user signs in to it.
    LocalSignIn,
    /// A remote daemon chosen under Settings > Advanced (or no local engine is installed).
    Remote,
}

/// Shown when the local daemon already had an account (a standalone install).
pub const EXISTING_ACCOUNT: &str = "This computer already runs a rustTorrent engine with its own \
     account. Sign in with that account.";

/// Shown when the local engine refused the password the app stored for it.
pub const STALE_PASSWORD: &str = "The rustTorrent engine on this computer refused the saved \
     password (it may have been reset). Sign in with the engine's current password.";

/// Routes the active screen and owns the sidebar state.
pub struct Shell {
    route: Route,
    local: Option<Entity<LocalDaemon>>,
    _local_events: Option<Subscription>,
    _settings_events: Subscription,
    /// The last notice from the local daemon, also shown as a toast.
    notice: Option<String>,
    screen: Screen,
    filter: StatusFilter,
    status: Entity<StatusBar>,
    connect: Entity<ConnectScreen>,
    rss: Entity<RssScreen>,
    autobrr: Entity<AutobrrScreen>,
    settings: Entity<SettingsScreen>,
    main: Entity<MainScreen>,
    /// Seconds until the next retry while the daemon is lost; `None` when reachable.
    lost_retry_secs: Option<u64>,
    _connect_events: Subscription,
    _main_events: Subscription,
    _main_observer: Subscription,
    menu_bar: Entity<MenuBar>,
    /// What the menu bar's items were last built for.
    menu_ctx: app_toolbar::Context,
    /// Screen to open on after the next successful sign-in, from the last session.
    restore_screen: Option<Screen>,
    /// Where the current screen is remembered; `None` keeps nothing (tests).
    state_path: Option<std::path::PathBuf>,
    /// Width of the left sidebar, set by dragging its splitter.
    sidebar_width: f32,
    /// The sidebar is folded away (View > Sidebar or the toolbar's first button).
    sidebar_collapsed: bool,
    /// The command palette overlay, while it is open.
    palette: Option<Entity<CommandPalette>>,
    _palette_events: Option<Subscription>,
}

impl Shell {
    #[must_use]
    pub fn new(
        status: Entity<StatusBar>,
        main: Entity<MainScreen>,
        cx: &mut Context<Self>,
    ) -> Self {
        let connect = cx.new(ConnectScreen::new);
        let settings = cx.new(SettingsScreen::new);
        let connect_events = cx.subscribe(
            &connect,
            |shell: &mut Self,
             _: Entity<ConnectScreen>,
             event: &ConnectEvent,
             cx: &mut Context<Self>| {
                shell.on_connect_event(*event, cx);
            },
        );
        let settings_events = cx.subscribe(
            &settings,
            |shell: &mut Self,
             _: Entity<SettingsScreen>,
             event: &SettingsEvent,
             cx: &mut Context<Self>| {
                match event {
                    SettingsEvent::UseRemoteDaemon => shell.use_remote_daemon(cx),
                    SettingsEvent::UseLocalDaemon => shell.use_local_daemon(cx),
                }
            },
        );
        let main_events = cx.subscribe(
            &main,
            |shell: &mut Self, _: Entity<MainScreen>, event: &MainEvent, cx: &mut Context<Self>| {
                shell.on_main_event(*event, cx);
            },
        );
        let main_observer = cx.observe(&main, |_, _, cx| cx.notify());
        let menu_ctx = app_toolbar::Context {
            screen: Screen::Connect,
            has_selection: false,
        };
        let weak = cx.weak_entity();
        let menu_bar = cx.new(|cx| {
            let mut bar = MenuBar::new(cx);
            for (label, items) in menu_items(menu_ctx, &weak) {
                bar = bar.menu(label, items);
            }
            bar
        });
        Self {
            route: Route::Remote,
            local: None,
            _local_events: None,
            _settings_events: settings_events,
            notice: None,
            screen: Screen::Connect,
            filter: StatusFilter::All,
            status,
            connect,
            rss: cx.new(RssScreen::new),
            autobrr: cx.new(AutobrrScreen::new),
            settings,
            main,
            lost_retry_secs: None,
            _connect_events: connect_events,
            _main_events: main_events,
            _main_observer: main_observer,
            menu_bar,
            menu_ctx,
            restore_screen: None,
            state_path: None,
            sidebar_width: SIDEBAR_WIDTH,
            sidebar_collapsed: false,
            palette: None,
            _palette_events: None,
        }
    }

    /// Remember the screen in `path`, and open on `restore` after the first sign-in.
    pub fn remember_screen(&mut self, path: Option<std::path::PathBuf>, restore: Option<Screen>) {
        self.state_path = path;
        self.restore_screen = restore;
    }

    /// Show a screen reached by navigation or restore, loading what it needs.
    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        if screen == Screen::Rss {
            self.rss.update(cx, |rss, cx| rss.load(cx));
        }
        if screen == Screen::Autobrr {
            self.autobrr.update(cx, |screen, cx| screen.load(cx));
        }
        if screen == Screen::Settings {
            self.settings.update(cx, |settings, cx| settings.load(cx));
        }
        if let Some(path) = &self.state_path {
            let mut state = WindowState::load(path);
            state.screen = Some(screen);
            let _ = state.save(path);
        }
    }

    /// Follow daemon reachability from the main screen's poll.
    fn on_main_event(&mut self, event: MainEvent, cx: &mut Context<Self>) {
        match event {
            MainEvent::DaemonLost { retry_in_secs } => {
                self.lost_retry_secs = Some(retry_in_secs);
                self.set_connection(Connection::Error, cx);
            }
            MainEvent::DaemonRecovered => {
                self.lost_retry_secs = None;
                self.set_connection(Connection::Connected, cx);
            }
            MainEvent::Unauthorised => {
                self.lost_retry_secs = None;
                self.screen = Screen::Connect;
                self.set_connection(Connection::Disconnected, cx);
                // The local daemon's session ended (a restart): sign in again on our own.
                if self.route == Route::Local
                    && let Some(local) = &self.local
                    && let LocalPhase::Running { url, .. } = local.read(cx).phase().clone()
                {
                    self.sign_in_local(&url, cx);
                }
            }
        }
        cx.notify();
    }

    /// Which daemon the shell talks to.
    #[must_use]
    pub fn route(&self) -> Route {
        self.route
    }

    /// The local daemon controller, when the local engine is installed.
    #[must_use]
    pub fn local(&self) -> Option<&Entity<LocalDaemon>> {
        self.local.as_ref()
    }

    /// The last local-daemon notice shown.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Hand the shell the local daemon. With `remote_mode` off it starts and is signed in to
    /// without the connect screen; on, the shell keeps the remote connect flow.
    pub fn attach_local(
        &mut self,
        local: Entity<LocalDaemon>,
        remote_mode: bool,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe(
            &local,
            |shell: &mut Self,
             _: Entity<LocalDaemon>,
             event: &LocalEvent,
             cx: &mut Context<Self>| {
                shell.on_local_event(event, cx);
            },
        );
        self._local_events = Some(events);
        self.settings.update(cx, |settings, cx| {
            settings.set_local(Some(local.clone()), cx)
        });
        self.local = Some(local);
        if remote_mode {
            self.route = Route::Remote;
            self.try_resume(cx);
        } else {
            self.start_local(cx);
        }
        cx.notify();
    }

    fn start_local(&mut self, cx: &mut Context<Self>) {
        let Some(local) = self.local.clone() else {
            return;
        };
        self.route = Route::Local;
        self.screen = Screen::Connect;
        self.set_connection(Connection::Connecting, cx);
        local.update(cx, |local, cx| local.start(cx));
    }

    fn sign_in_local(&mut self, url: &str, cx: &mut Context<Self>) {
        let credentials = self.local.as_ref().and_then(|local| {
            let local = local.read(cx);
            Some((local.credentials()?, local.identity_check()?))
        });
        match credentials {
            Some(((username, password), identity)) => {
                self.route = Route::Local;
                // The identity check runs in the sign-in call itself, right before the password
                // is sent: the daemon may have died and its port been taken since `Ready`.
                self.connect.update(cx, |connect, cx| {
                    connect.sign_in_local(url, username, password, identity, cx);
                });
            }
            None => {
                // The daemon's account was not made by the app: the normal connect form.
                self.route = Route::LocalSignIn;
                self.screen = Screen::Connect;
                self.connect
                    .update(cx, |connect, cx| connect.set_url(url, cx));
            }
        }
    }

    fn local_sign_in_refused(&mut self, cx: &mut Context<Self>) {
        self.route = Route::LocalSignIn;
        self.screen = Screen::Connect;
        if let Some(local) = &self.local
            && let LocalPhase::Running { url, .. } = local.read(cx).phase().clone()
        {
            self.connect
                .update(cx, |connect, cx| connect.set_url(&url, cx));
        }
        self.show_notice(STALE_PASSWORD.to_owned(), MessageIntent::Warning, cx);
    }

    fn on_local_event(&mut self, event: &LocalEvent, cx: &mut Context<Self>) {
        if self.route == Route::Remote {
            return;
        }
        match event {
            LocalEvent::Ready { url } => self.sign_in_local(url, cx),
            LocalEvent::PhaseChanged => {
                let stopped = self
                    .local
                    .as_ref()
                    .is_some_and(|local| *local.read(cx).phase() == LocalPhase::StoppedOutside);
                if stopped && self.route == Route::Local {
                    self.lost_retry_secs = None;
                    self.screen = Screen::Connect;
                    self.set_connection(Connection::Disconnected, cx);
                }
            }
            LocalEvent::Notice(DaemonNotice::PortChanged { from, to }) => self.show_notice(
                format!(
                    "Port {from} was in use by another program, so the engine now uses port {to}."
                ),
                MessageIntent::Warning,
                cx,
            ),
            LocalEvent::Notice(DaemonNotice::ExistingCredentials) => {
                self.route = Route::LocalSignIn;
                self.show_notice(EXISTING_ACCOUNT.to_owned(), MessageIntent::Info, cx);
            }
            LocalEvent::ApplyFailed(message) => {
                self.show_notice(message.clone(), MessageIntent::Error, cx);
            }
            LocalEvent::Applied => self.show_notice(
                "The engine restarted with the new Web UI settings.".to_owned(),
                MessageIntent::Success,
                cx,
            ),
        }
        cx.notify();
    }

    fn show_notice(&mut self, text: String, intent: MessageIntent, cx: &mut Context<Self>) {
        if cx.has_global::<ToastStack>() {
            ToastStack::push(Toast::new("local-daemon", text.clone()).intent(intent), cx);
        }
        self.notice = Some(text);
    }

    /// Settings > Advanced "Connect to a remote daemon": stop managing the local daemon and
    /// show the connect form. Saved, so the next launch stays remote.
    pub fn use_remote_daemon(&mut self, cx: &mut Context<Self>) {
        if cx.has_global::<SettingsStore>() {
            cx.global_mut::<SettingsStore>()
                .update(|s| s.remote_mode = true);
        }
        self.route = Route::Remote;
        self.lost_retry_secs = None;
        self.status.update(cx, |bar, cx| {
            bar.set_daemon_label("Remote daemon".to_owned(), cx)
        });
        self.connect.update(cx, |connect, cx| connect.sign_out(cx));
        if let Some(local) = self.local.clone() {
            local
                .update(cx, |local, cx| local.shutdown(LocalPhase::Off, cx))
                .detach();
        }
        cx.notify();
    }

    /// Back to the managed local daemon from remote mode.
    pub fn use_local_daemon(&mut self, cx: &mut Context<Self>) {
        if self.local.is_none() {
            return;
        }
        if cx.has_global::<SettingsStore>() {
            cx.global_mut::<SettingsStore>()
                .update(|s| s.remote_mode = false);
        }
        self.lost_retry_secs = None;
        self.status.update(cx, |bar, cx| {
            bar.set_daemon_label("Local engine".to_owned(), cx)
        });
        self.connect.update(cx, |connect, cx| connect.sign_out(cx));
        self.start_local(cx);
        cx.notify();
    }

    /// The local daemon's state while it is not running normally and the user is past sign-in.
    #[must_use]
    pub fn local_banner(&self, cx: &gpui::App) -> Option<String> {
        if self.route == Route::Remote || matches!(self.screen, Screen::Connect | Screen::Setup) {
            return None;
        }
        let phase = self.local.as_ref()?.read(cx).phase();
        match phase {
            LocalPhase::Running { .. } | LocalPhase::Off => None,
            other => Some(other.headline()),
        }
    }

    /// The local-engine panel shown instead of the connect form while the app signs in itself.
    fn local_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(local) = &self.local else {
            return div().into_any_element();
        };
        let phase = local.read(cx).phase().clone();
        let log_dir = local.read(cx).log_dir();
        let colors = cx.theme().colors.clone();
        let mut panel = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(Label::new("rustTorrent engine").size(LabelSize::Title))
                .child(Label::new("The torrent engine on this computer").color(muted(&colors))),
        );
        if let LocalPhase::Failed { .. } = &phase {
            panel = panel.child(MessageBar::new(phase.headline()).intent(MessageIntent::Error));
            if let Some(hint) = phase.hint() {
                panel = panel.child(fluent_primitives::Label::new(hint));
            }
            panel = panel.child(
                div().flex().child(
                    Button::new("local-open-logs")
                        .label("Open logs")
                        .on_click(move |_, _, cx| cx.open_with_system(&log_dir)),
                ),
            );
        } else {
            panel = panel.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(fluent_primitives::Spinner::new())
                    .child(Label::new(phase.headline())),
            );
        }
        if phase == LocalPhase::StoppedOutside {
            let local = local.clone();
            panel = panel.child(
                div().flex().child(
                    Button::new("local-start")
                        .label("Start")
                        .appearance(ButtonAppearance::Accent)
                        .on_click(move |_, _, cx| local.update(cx, |l, cx| l.start_again(cx))),
                ),
            );
        }
        if let Some(message) = self.connect.read(cx).error() {
            panel = panel.child(MessageBar::new(message.to_owned()).intent(MessageIntent::Error));
        }
        panel
            .child(
                div().flex().child(
                    Button::new("local-use-remote")
                        .label("Connect to a remote daemon…")
                        .appearance(ButtonAppearance::Hyperlink)
                        .on_click(cx.listener(|shell, _, _, cx| shell.use_remote_daemon(cx))),
                ),
            )
            .into_any_element()
    }

    /// The lost-connection banner text, while the daemon is unreachable.
    #[must_use]
    pub fn lost_banner(&self) -> Option<String> {
        self.lost_retry_secs
            .map(|secs| format!("Lost connection to daemon — retrying in {secs}s"))
    }

    /// Follow a sign-in attempt: badge and title always; the main screen on success.
    fn on_connect_event(&mut self, event: ConnectEvent, cx: &mut Context<Self>) {
        self.lost_retry_secs = None;
        match event {
            ConnectEvent::Connecting => self.set_connection(Connection::Connecting, cx),
            ConnectEvent::Connected => {
                let typed = self
                    .connect
                    .update(cx, |connect, _| connect.take_signed_in());
                // Signed in to the local engine through the form after its stored password was
                // refused: keep the password the user typed, so the next launch (and the next
                // session expiry) signs in on its own instead of hitting the same 401.
                if self.route == Route::LocalSignIn
                    && let Some((url, username, password)) = typed
                    && let Some(local) = &self.local
                    && local.read(cx).remember_sign_in(&url, &username, password)
                {
                    self.route = Route::Local;
                }
                let screen = self.restore_screen.take().unwrap_or(Screen::Main);
                self.show(screen, cx);
                self.set_connection(Connection::Connected, cx);
                // The main screen's render also starts it, but it is not rendered when the
                // app restores straight onto Settings or RSS.
                self.main.update(cx, |main, cx| main.ensure_polling(cx));
                self.status.update(cx, |bar, cx| bar.load_settings(cx));
            }
            ConnectEvent::SetupRequired => {
                self.screen = Screen::Setup;
                self.set_connection(Connection::Disconnected, cx);
            }
            ConnectEvent::Failed => {
                self.set_connection(Connection::Error, cx);
                // The stored local password is stale (reset outside the app, or the keychain
                // write failed): stop signing in on our own and let the user sign in.
                if self.route == Route::Local && self.connect.read(cx).was_refused() {
                    self.local_sign_in_refused(cx);
                }
            }
            ConnectEvent::SignedOut => {
                self.screen = Screen::Connect;
                self.set_connection(Connection::Disconnected, cx);
            }
        }
        cx.notify();
    }

    /// The menu bar, for `Workspace::menu_bar`.
    #[must_use]
    pub fn menu_bar(&self) -> Entity<MenuBar> {
        self.menu_bar.clone()
    }

    /// What decides which commands are enabled right now.
    fn command_context(&self, cx: &App) -> app_toolbar::Context {
        app_toolbar::Context {
            screen: self.screen,
            has_selection: self.screen == Screen::Main && self.main.read(cx).has_selection(),
        }
    }

    /// Run a menu or toolbar command. Each one goes to the handler its shortcut or context
    /// menu uses; a command that does not apply in the current context is ignored.
    pub fn run_command(&mut self, command: Command, cx: &mut Context<Self>) {
        if !command.enabled(self.command_context(cx)) {
            return;
        }
        match command {
            Command::AddFile | Command::AddMagnet => {
                // The dialog is mounted in the main screen, so go there first.
                if self.screen != Screen::Main {
                    self.show(Screen::Main, cx);
                }
                self.main.update(cx, |main, cx| {
                    if command == Command::AddMagnet {
                        main.add_magnet(cx);
                    } else {
                        main.run(MainCommand::Add, cx);
                    }
                });
            }
            Command::Start => self.main.update(cx, |m, cx| m.run(MainCommand::Start, cx)),
            Command::Pause => self.main.update(cx, |m, cx| m.run(MainCommand::Pause, cx)),
            Command::Delete => self.main.update(cx, |m, cx| m.run(MainCommand::Delete, cx)),
            Command::SelectAll => self
                .main
                .update(cx, |m, cx| m.run(MainCommand::SelectAll, cx)),
            Command::Refresh => self
                .main
                .update(cx, |m, cx| m.run(MainCommand::Refresh, cx)),
            Command::ToggleSidebar => self.toggle_sidebar(cx),
            Command::CommandPalette => self.open_palette(cx),
            Command::ShowTorrents => self.select_screen("torrents", cx),
            Command::ShowRss => self.select_screen("rss", cx),
            Command::ShowSettings | Command::OpenSettings => self.select_screen("settings", cx),
            Command::DesktopSettings => {
                self.select_screen("settings", cx);
                self.settings
                    .update(cx, |settings, cx| settings.select_tab("desktop", cx));
            }
            Command::About => {
                ConfirmModal::new(
                    "About rustTorrent",
                    format!(
                        "rustTorrent {}\n\nCopy scrubbed log redacts passwords, tokens, passkeys, auth headers, and home usernames before copying to the clipboard.",
                        env!("CARGO_PKG_VERSION")
                    ),
                )
                .confirm_label("Copy scrubbed log")
                .cancel_label("Close")
                .on_confirm(Self::copy_scrubbed_log)
                .show(cx);
            }
            // The same path as the tray's Quit: stop the managed engine, then exit. Deferred
            // because quit reads this shell, which is being updated now.
            Command::Exit => App::defer(cx, crate::lifecycle::request_quit),
        }
        cx.notify();
    }

    /// Fetch the scrubbed daemon log and copy it to the clipboard.
    fn copy_scrubbed_log(cx: &mut App) {
        let Some(bridge) = cx.try_global::<Bridge>() else {
            ToastStack::push(
                Toast::new("copy-log", "Not connected to a rustTorrent engine.")
                    .intent(MessageIntent::Warning),
                cx,
            );
            return;
        };
        let rx = bridge.call(|client| async move {
            let mut client = client.lock().await.clone();
            client.scrubbed_log().await
        });
        cx.spawn(async move |cx| {
            let reply = match rx.await {
                Ok(Ok(text)) => Ok(text),
                Ok(Err(err)) => Err(err.to_string()),
                Err(_) => Err("request cancelled".to_owned()),
            };
            let _ = cx.update(|cx| match reply {
                Ok(text) => {
                    cx.write_clipboard(
                        gpui::ClipboardKind::Standard,
                        ClipboardItem::new_string(text),
                    );
                    ToastStack::push(
                        Toast::new("copy-log", "Scrubbed log copied to clipboard.")
                            .intent(MessageIntent::Success),
                        cx,
                    );
                }
                Err(err) => {
                    ToastStack::push(
                        Toast::new("copy-log", format!("Could not copy log: {err}"))
                            .intent(MessageIntent::Error),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// Rebuild the menu bar's items when what they depend on changed.
    fn sync_menus(&mut self, ctx: app_toolbar::Context, cx: &mut Context<Self>) {
        if ctx == self.menu_ctx {
            return;
        }
        self.menu_ctx = ctx;
        let weak = cx.weak_entity();
        self.menu_bar.update(cx, |bar, cx| {
            for (def, (_, items)) in bar.menus.iter_mut().zip(menu_items(ctx, &weak)) {
                def.items = items;
            }
            cx.notify();
        });
    }

    /// The sidebar's current width and whether it is collapsed.
    #[must_use]
    pub fn sidebar_layout(&self) -> (f32, bool) {
        (self.sidebar_width, self.sidebar_collapsed)
    }

    /// Set the sidebar width, clamped between its minimum and maximum.
    pub fn set_sidebar_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let width = clamp_sidebar_width(width);
        if (width - self.sidebar_width).abs() > f32::EPSILON {
            self.sidebar_width = width;
            cx.notify();
        }
    }

    /// Collapse the sidebar, or expand it back to its last width.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        cx.notify();
    }

    fn open_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(cx);
            return;
        }
        let palette = cx.new(|cx| CommandPalette::new(default_items(), cx));
        let events = cx.subscribe(
            &palette,
            |shell: &mut Self, _: Entity<CommandPalette>, event: &PaletteEvent, cx| match event {
                PaletteEvent::Dismiss => shell.close_palette(cx),
                PaletteEvent::Select(id) => {
                    shell.close_palette(cx);
                    shell.run_palette_action(id, cx);
                }
            },
        );
        self.palette = Some(palette);
        self._palette_events = Some(events);
        cx.notify();
    }

    fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        self._palette_events = None;
        cx.notify();
    }

    fn run_palette_action(&mut self, id: &str, cx: &mut Context<Self>) {
        match id {
            "add-torrent" => self.run_command(Command::AddFile, cx),
            "add-magnet" => self.run_command(Command::AddMagnet, cx),
            "start" => self.run_command(Command::Start, cx),
            "pause" => self.run_command(Command::Pause, cx),
            "delete" => self.run_command(Command::Delete, cx),
            "select-all" => self.run_command(Command::SelectAll, cx),
            "refresh" => self.run_command(Command::Refresh, cx),
            "toggle-alt-speed" => {
                self.status
                    .update(cx, |bar, cx| bar.toggle_alt_external(cx));
            }
            "show-torrents" => self.run_command(Command::ShowTorrents, cx),
            "show-rss" => self.run_command(Command::ShowRss, cx),
            "show-settings" => self.run_command(Command::ShowSettings, cx),
            "toggle-sidebar" => self.run_command(Command::ToggleSidebar, cx),
            "filter-all" => self.select_filter("All", cx),
            "filter-live" => self.select_filter("live", cx),
            "filter-paused" => self.select_filter("paused", cx),
            "filter-stopped" => self.select_filter("stopped", cx),
            "filter-checking" => self.select_filter("initializing", cx),
            "switch-connection" => self.run_command(Command::OpenSettings, cx),
            "about" => self.run_command(Command::About, cx),
            id => {
                if let Some(command) = crate::screens::main_screen::palette_command(id) {
                    self.main
                        .update(cx, |main, cx| main.shortcut_command(command, cx));
                }
            }
        }
    }

    /// The app toolbar: command buttons on the left, the filter box on the right. `None`
    /// before sign-in, where none of its commands apply.
    fn app_toolbar(&self, ctx: app_toolbar::Context, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !app_toolbar::toolbar_visible(ctx) {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let weak = cx.weak_entity();
        let items = app_toolbar::TOOLBAR.iter().map(|slot| match *slot {
            Slot::Separator => ToolbarItem::separator(),
            Slot::Command(command) => ToolbarItem::action_with_icon(
                format!("toolbar-{}", command.toolbar_label().to_lowercase()),
                command.toolbar_label(),
                command.icon().unwrap_or_default(),
                run_on(&weak, command),
            )
            .disabled(!command.enabled(ctx)),
        });
        let strip = strip("app-toolbar", &colors).h(px(app_toolbar::TOOLBAR_HEIGHT));
        #[cfg(test)]
        let strip = strip.debug_selector(|| "app-toolbar".into());
        strip
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Toolbar::new().id("app-toolbar-items").items(items)),
            )
            .children(app_toolbar::filter_visible(ctx).then(|| {
                div()
                    .w(px(FILTER_WIDTH))
                    .flex_none()
                    .child(self.main.read(cx).filter_box())
            }))
            .into_any_element()
            .into()
    }

    /// Whether the RSS screen has received a snapshot from the daemon.
    #[must_use]
    pub fn rss_loaded(&self, cx: &App) -> bool {
        self.rss.read(cx).snapshot().is_some()
    }

    /// Number of RSS items in the loaded snapshot, or 0 if not yet loaded.
    #[must_use]
    pub fn rss_item_count(&self, cx: &App) -> usize {
        self.rss
            .read(cx)
            .snapshot()
            .map_or(0, |snapshot| snapshot.items.len())
    }

    /// Whether the Settings screen is idle after loading from the daemon.
    #[must_use]
    pub fn settings_ready(&self, cx: &App) -> bool {
        !self.settings.read(cx).is_busy()
    }

    /// The screen currently shown.
    #[must_use]
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// The torrent list screen.
    #[must_use]
    pub fn main_screen(&self) -> &Entity<MainScreen> {
        &self.main
    }

    /// The status bar, which owns the speed limits and the alt-speed switch.
    #[must_use]
    pub fn status_bar(&self) -> &Entity<StatusBar> {
        &self.status
    }

    /// Go to the torrent list with `row` selected and its detail open (a notification click).
    pub fn reveal_torrent(&mut self, row: &str, cx: &mut Context<Self>) {
        self.select_screen("torrents", cx);
        self.main
            .update(cx, |main, cx| main.select_and_open_detail(row, cx));
    }

    /// Switch screens by sidebar id. Unknown ids are ignored.
    pub fn select_screen(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some((_, _, screen)) = NAV.iter().find(|(nav_id, _, _)| *nav_id == id) {
            self.show(*screen, cx);
            cx.notify();
        }
    }

    /// Try once to continue from the stored refresh token. Silent when there is none.
    pub fn try_resume(&mut self, cx: &mut Context<Self>) {
        self.connect
            .update(cx, |connect, cx| connect.try_resume(cx));
    }

    /// Set the sidebar status filter by its label. Unknown labels are ignored.
    pub fn select_filter(&mut self, label: &str, cx: &mut Context<Self>) {
        if let Some(filter) = StatusFilter::ALL.iter().find(|f| f.label() == label) {
            self.filter = *filter;
            let filter = *filter;
            self.main.update(cx, |main, cx| main.set_filter(filter, cx));
            cx.notify();
        }
    }

    /// Show the daemon connection in the status bar and the window title.
    pub fn set_connection(&mut self, connection: Connection, cx: &mut Context<Self>) {
        self.status
            .update(cx, |bar, cx| bar.set_connection(connection, cx));
        WindowTitle::set_status(cx, connection.label());
    }

    /// Feed a poll's torrent total and session speeds to the status bar.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot, cx: &mut Context<Self>) {
        self.status
            .update(cx, |bar, cx| bar.apply_snapshot(snapshot, cx));
    }

    /// The pre-login content (local engine panel or sign-in form) as one centred card.
    fn sign_in_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let radius = px(cx.theme().radii.lg);
        let inner = if self.route == Route::Local {
            self.local_panel(cx)
        } else {
            let mut area = div().flex().flex_col().gap_3();
            if self.route == Route::LocalSignIn {
                let hint = if self.notice.as_deref() == Some(STALE_PASSWORD) {
                    STALE_PASSWORD
                } else {
                    EXISTING_ACCOUNT
                };
                area = area.child(Label::new(hint).color(muted(&colors)));
            }
            area = area.child(self.connect.clone());
            if self.route == Route::Remote && self.local.is_some() {
                area = area.child(
                    div().flex().child(
                        Button::new("remote-use-local")
                            .label("Use the rustTorrent engine on this computer")
                            .appearance(ButtonAppearance::Hyperlink)
                            .on_click(cx.listener(|shell, _, _, cx| shell.use_local_daemon(cx))),
                    ),
                );
            }
            area.into_any_element()
        };
        div()
            .id("sign-in-area")
            .flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .overflow_y_scroll()
            .p_6()
            .child(
                div()
                    .id("sign-in-card")
                    .w(px(CARD_WIDTH))
                    .max_w_full()
                    .p_6()
                    .rounded(radius)
                    .bg(colors.surface)
                    .border_1()
                    .border_color(colors.stroke_neutral_subtle)
                    .shadow_md()
                    .child(inner),
            )
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.screen {
            Screen::Connect | Screen::Setup => self.sign_in_card(cx),
            Screen::Main => self.main.clone().into_any_element(),
            Screen::Rss => div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .min_h_0()
                .child(self.rss.clone())
                .into_any_element(),
            Screen::Autobrr => div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .min_h_0()
                .child(self.autobrr.clone())
                .into_any_element(),
            Screen::Settings => div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .min_h_0()
                .child(self.settings.clone())
                .into_any_element(),
        }
    }

    /// The one left sidebar on the signed-in screens: navigation, then (on Torrents) the
    /// filter groups the main screen supplies.
    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity();
        let colors = cx.theme().colors.clone();
        let mut list = div()
            .id("sidebar-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(2.0))
            .py_2();
        for (id, title, screen) in NAV {
            let nav_me = me.clone();
            list = list.child(
                SideItem::new(SharedString::from(format!("nav-{id}")), title)
                    .icon(nav_icon(id))
                    .active(self.screen == screen)
                    .on_click(move |_, _, cx| {
                        nav_me.update(cx, |shell, cx| shell.select_screen(id, cx));
                    })
                    .render(cx),
            );
        }
        if self.screen == Screen::Main {
            let main = self.main.clone();
            let sections = main.read(cx).sidebar_sections(&main, cx);
            list = list
                .child(div().px_2().my_2().child(Divider::horizontal()))
                .children(sections);
        }
        let sidebar = div()
            .id("sidebar")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(colors.surface_dim)
            .child(list);
        #[cfg(test)]
        let sidebar = sidebar.debug_selector(|| "sidebar".into());
        sidebar.into_any_element()
    }

    /// The 1px rule between the sidebar and the content. A wider transparent grip over it
    /// takes the drag; the row it sits in resizes the sidebar on the drag move.
    fn sidebar_splitter(cx: &App) -> AnyElement {
        let colors = &cx.theme().colors;
        let line = colors.stroke_neutral_subtle;
        let hover = colors.accent;
        div()
            .id("sidebar-splitter")
            .relative()
            .flex_none()
            .w(px(1.0))
            .h_full()
            .bg(line)
            .child(
                div()
                    .id("sidebar-splitter-grip")
                    .absolute()
                    .top_0()
                    .left(px(-3.0))
                    .w(px(7.0))
                    .h_full()
                    .cursor_col_resize()
                    .hover(move |style| style.bg(hover.opacity(0.4)))
                    .on_drag(SidebarDrag, |drag, _, _, cx| cx.new(|_| *drag)),
            )
            .into_any_element()
    }

    fn banner(id: &'static str, text: String, cx: &App) -> impl IntoElement {
        let colors = &cx.theme().colors;
        div()
            .id(id)
            .flex_none()
            .px_3()
            .py_2()
            .bg(colors.status_warning_bg)
            .border_b_1()
            .border_color(colors.status_warning_border)
            .child(Label::new(text).color(colors.status_warning))
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let command_ctx = self.command_context(cx);
        self.sync_menus(command_ctx, cx);
        // Both local routes talk to the engine on this computer, whose folders exist here.
        let local = matches!(self.route, Route::Local | Route::LocalSignIn);
        if self.main.read(cx).local_mode() != local {
            self.main.update(cx, |main, _| main.set_local_mode(local));
        }
        let toolbar = self.app_toolbar(command_ctx, cx);
        let signed_in = !matches!(self.screen, Screen::Connect | Screen::Setup);
        let sidebar = (signed_in && !self.sidebar_collapsed)
            .then(|| [self.sidebar(cx), Self::sidebar_splitter(cx)]);
        let local_banner = self
            .local_banner(cx)
            .map(|text| Self::banner("local-daemon-banner", text, cx));
        let lost_banner = self
            .lost_banner()
            .map(|text| Self::banner("daemon-lost-banner", text, cx));
        let colors = cx.theme().colors.clone();
        div()
            .on_action(cx.listener(|shell, _: &OpenCommandPalette, _, cx| {
                shell.open_palette(cx);
            }))
            .on_drop(cx.listener(|shell, item: &ExternalPaths, window, cx| {
                if classify_drop(Some(item), None) == DropKind::TorrentFiles {
                    shell
                        .main
                        .update(cx, |main, cx| main.open_add_with_paths(item.paths(), cx));
                } else {
                    shell
                        .main
                        .update(cx, |main, cx| main.show_not_torrent_toast(cx));
                }
                window.refresh();
            }))
            .on_drop(cx.listener(|shell, item: &ClipboardItem, window, cx| {
                let text = item.text();
                match classify_drop(None, text.as_deref()) {
                    DropKind::Magnet => shell.main.update(cx, |main, cx| {
                        main.open_add_with_magnet(text.as_deref().unwrap_or_default(), cx);
                    }),
                    DropKind::Other | DropKind::TorrentFiles => shell
                        .main
                        .update(cx, |main, cx| main.show_not_torrent_toast(cx)),
                }
                window.refresh();
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(colors.surface)
            .text_color(colors.on_neutral)
            .children(toolbar)
            .child(
                div()
                    .id("shell-panes")
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .on_drag_move(cx.listener(
                        |shell, event: &DragMoveEvent<SidebarDrag>, _, cx| {
                            let width = event.event.position.x - event.bounds.left();
                            shell.set_sidebar_width(f32::from(width), cx);
                        },
                    ))
                    .children(sidebar.into_iter().flatten())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .children(local_banner)
                            .children(lost_banner)
                            .child(self.body(cx)),
                    )
                    .children(self.palette.clone()),
            )
    }
}

/// Targets from the command line or a later launch (WI-5542).
impl Shell {
    /// Open the Add dialog prefilled with `targets`: the `.torrent` files when there are any,
    /// else the first magnet. Nothing opens for an empty list.
    pub fn open_launch_targets(
        &mut self,
        targets: &[crate::instance::LaunchTarget],
        cx: &mut Context<Self>,
    ) {
        use crate::instance::LaunchTarget;
        let files: Vec<std::path::PathBuf> = targets
            .iter()
            .filter_map(|t| match t {
                LaunchTarget::File(path) => Some(path.clone()),
                LaunchTarget::Magnet(_) => None,
            })
            .collect();
        let magnet = targets.iter().find_map(|t| match t {
            LaunchTarget::Magnet(m) => Some(m.clone()),
            LaunchTarget::File(_) => None,
        });
        self.main.update(cx, |main, cx| {
            if !files.is_empty() {
                main.open_add_with_paths(&files, cx);
            } else if let Some(magnet) = magnet {
                main.open_add_with_magnet(&magnet, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::TestAppContext;

    use crate::widgets::app_toolbar::{self, Command, Entry};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn classifies_torrent_magnet_and_other_drops() {
        let paths = ExternalPaths(
            [std::path::PathBuf::from("one.TORRENT")]
                .into_iter()
                .collect(),
        );
        assert_eq!(classify_drop(Some(&paths), None), DropKind::TorrentFiles);
        assert_eq!(
            classify_drop(None, Some("  magnet:?xt=urn:btih:abc")),
            DropKind::Magnet
        );
        assert_eq!(classify_drop(None, Some("hello")), DropKind::Other);
    }

    /// A daemon whose `/auth/login` answers `login`, with the snapshot routes the main screen polls.
    fn daemon(runtime: &tokio::runtime::Runtime, login: u16) -> MockServer {
        const FIXTURES: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rtbit-client/tests/fixtures"
        );
        let json = |name: &str| {
            let body = std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap();
            ResponseTemplate::new(200).set_body_raw(body, "application/json")
        };
        runtime.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/auth/status"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    r#"{"auth_enabled":true,"setup_required":false}"#,
                    "application/json",
                ))
                .mount(&server)
                .await;
            let login = if login == 200 {
                json("login.json")
            } else {
                ResponseTemplate::new(login)
            };
            Mock::given(method("POST"))
                .and(path("/auth/login"))
                .respond_with(login)
                .mount(&server)
                .await;
            for (route, file) in [("/torrents", "torrents.json"), ("/stats", "stats.json")] {
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(json(file))
                    .mount(&server)
                    .await;
            }
            server
        })
    }

    fn drive(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("sign-in reply never arrived");
    }

    fn shell(cx: &mut TestAppContext) -> (Entity<Shell>, Entity<StatusBar>) {
        let status = cx.new(|_| StatusBar::new());
        let main = cx.new(|cx| MainScreen::new(status.clone(), cx));
        let shell = cx.new(|cx| Shell::new(status.clone(), main, cx));
        (shell, status)
    }

    fn sign_in(shell: &Entity<Shell>, cx: &mut TestAppContext, url: &str, pass: &str) {
        let connect = shell.read_with(cx, |s, _| s.connect.clone());
        connect.update(cx, |screen, cx| {
            screen.fill_for_test(cx, url, "admin", pass);
            screen.submit(cx);
        });
        drive(cx, |cx| connect.read_with(cx, |s, _| !s.is_pending()));
    }

    /// Sign in; the shell starts the main screen's poll on sign-in.
    fn signed_in(
        cx: &mut TestAppContext,
        runtime: &tokio::runtime::Runtime,
    ) -> (Entity<Shell>, Entity<StatusBar>, MockServer) {
        let server = daemon(runtime, 200);
        let (shell, status) = shell(cx);
        sign_in(&shell, cx, &server.uri(), "secret");
        (shell, status, server)
    }

    /// Step the fake clock a second at a time until `done`.
    fn tick_until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
        for _ in 0..1500 {
            cx.advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition never reached");
    }

    fn failing_routes(runtime: &tokio::runtime::Runtime, server: &MockServer, status: u16) {
        runtime.block_on(async {
            server.reset().await;
            for route in ["/torrents", "/stats"] {
                // A 401 triggers one refresh; the daemon refuses that too.
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(ResponseTemplate::new(status))
                    .mount(server)
                    .await;
            }
            Mock::given(method("POST"))
                .and(path("/auth/refresh"))
                .respond_with(ResponseTemplate::new(401))
                .mount(server)
                .await;
        });
    }

    #[gpui::test]
    fn lost_daemon_shows_banner_then_clears_on_recovery(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, status, server) = signed_in(cx, &runtime);
        let main = shell.read_with(cx, |s, _| s.main.clone());
        tick_until(cx, |cx| main.read_with(cx, |m, _| m.torrent_count() > 0));
        assert_eq!(shell.read_with(cx, |s, _| s.lost_banner()), None);

        failing_routes(&runtime, &server, 503);
        tick_until(cx, |cx| {
            shell.read_with(cx, |s, _| s.lost_banner().is_some())
        });
        let banner = shell.read_with(cx, |s, _| s.lost_banner()).unwrap();
        assert!(
            banner.starts_with("Lost connection to daemon — retrying in "),
            "{banner}"
        );
        assert!(main.read_with(cx, |m, _| m.daemon_lost()));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Main);

        // Actions that need the daemon are refused while it is lost.
        let before = runtime.block_on(server.received_requests()).unwrap().len();
        main.update(cx, |m, cx| m.open_add(cx));
        assert!(!main.read_with(cx, |m, _| m.add_open()));
        assert_eq!(
            runtime.block_on(server.received_requests()).unwrap().len(),
            before
        );

        // The first good poll clears the banner.
        runtime.block_on(async {
            server.reset().await;
            for (route, file) in [("/torrents", "torrents.json"), ("/stats", "stats.json")] {
                let body = std::fs::read_to_string(format!(
                    "{}/../rtbit-client/tests/fixtures/{file}",
                    env!("CARGO_MANIFEST_DIR")
                ))
                .unwrap();
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
                    .mount(&server)
                    .await;
            }
        });
        tick_until(cx, |cx| {
            shell.read_with(cx, |s, _| s.lost_banner().is_none())
        });
        assert!(!main.read_with(cx, |m, _| m.daemon_lost()));
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Connected
        );
    }

    #[gpui::test]
    fn unauthorised_poll_routes_back_to_connect(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, status, server) = signed_in(cx, &runtime);
        let main = shell.read_with(cx, |s, _| s.main.clone());
        tick_until(cx, |cx| main.read_with(cx, |m, _| m.torrent_count() > 0));
        failing_routes(&runtime, &server, 401);
        tick_until(cx, |cx| {
            shell.read_with(cx, |s, _| s.screen() == Screen::Connect)
        });
        assert_eq!(shell.read_with(cx, |s, _| s.lost_banner()), None);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Disconnected
        );
    }

    /// Screens that load on selection need a bridge; this one points nowhere.
    fn install_idle_bridge(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            crate::bridge::Bridge::new("http://127.0.0.1:1")
                .unwrap()
                .install(cx)
        });
    }

    #[gpui::test]
    fn no_banner_while_reachable(cx: &mut TestAppContext) {
        let (shell, _status) = shell(cx);
        assert_eq!(shell.read_with(cx, |s, _| s.lost_banner()), None);
    }

    #[gpui::test]
    fn daemon_lost_event_sets_banner_and_error_badge_then_recovers(cx: &mut TestAppContext) {
        let (shell, status) = shell(cx);
        shell.update(cx, |s, cx| {
            s.on_main_event(MainEvent::DaemonLost { retry_in_secs: 8 }, cx)
        });
        assert_eq!(
            shell.read_with(cx, |s, _| s.lost_banner()).as_deref(),
            Some("Lost connection to daemon — retrying in 8s")
        );
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Error
        );
        shell.update(cx, |s, cx| s.on_main_event(MainEvent::DaemonRecovered, cx));
        assert_eq!(shell.read_with(cx, |s, _| s.lost_banner()), None);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Connected
        );
    }

    #[gpui::test]
    fn unauthorised_event_returns_to_connect(cx: &mut TestAppContext) {
        install_idle_bridge(cx);
        let (shell, status) = shell(cx);
        shell.update(cx, |s, cx| {
            s.select_screen("settings", cx);
            s.on_main_event(MainEvent::Unauthorised, cx);
        });
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Disconnected
        );
    }

    #[gpui::test]
    fn connect_events_route_screens_and_badge(cx: &mut TestAppContext) {
        let (shell, status) = shell(cx);
        let badge = |cx: &mut TestAppContext| status.read_with(cx, |s, _| s.connection());
        shell.update(cx, |s, cx| s.on_connect_event(ConnectEvent::Connecting, cx));
        assert_eq!(badge(cx), Connection::Connecting);
        shell.update(cx, |s, cx| {
            s.on_connect_event(ConnectEvent::SetupRequired, cx)
        });
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Setup);
        assert_eq!(badge(cx), Connection::Disconnected);
        shell.update(cx, |s, cx| s.on_connect_event(ConnectEvent::Connected, cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Main);
        shell.update(cx, |s, cx| s.on_connect_event(ConnectEvent::SignedOut, cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
    }

    #[gpui::test]
    fn select_filter_keeps_screen_and_ignores_unknown_labels(cx: &mut TestAppContext) {
        install_idle_bridge(cx);
        let (shell, _status) = shell(cx);
        shell.update(cx, |s, cx| s.select_screen("rss", cx));
        let target = StatusFilter::ALL[1];
        shell.update(cx, |s, cx| s.select_filter(target.label(), cx));
        assert_eq!(shell.read_with(cx, |s, _| s.filter), target);
        shell.update(cx, |s, cx| s.select_filter("no such filter", cx));
        assert_eq!(shell.read_with(cx, |s, _| s.filter), target);
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Rss);
    }

    #[gpui::test]
    fn nav_ids_are_unique_and_unknown_id_keeps_screen(cx: &mut TestAppContext) {
        let ids: Vec<_> = NAV.iter().map(|(id, _, _)| *id).collect();
        let mut dedup = ids.clone();
        dedup.sort_unstable();
        dedup.dedup();
        assert_eq!(ids.len(), dedup.len());
        let (shell, _status) = shell(cx);
        shell.update(cx, |s, cx| s.select_screen("nope", cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
    }

    #[gpui::test]
    fn starts_on_connect_disconnected(cx: &mut TestAppContext) {
        let (shell, status) = shell(cx);
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Disconnected
        );
    }

    #[gpui::test]
    fn failed_login_stays_on_connect_with_an_error_badge(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 401);
        let (shell, status) = shell(cx);
        sign_in(&shell, cx, &server.uri(), "wrong");
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Error
        );
        let connect = shell.read_with(cx, |s, _| s.connect.clone());
        connect.read_with(cx, |s, _| {
            assert_eq!(s.error(), Some("Sign-in was refused."))
        });
    }

    #[gpui::test]
    fn good_login_opens_main_and_nav_switches_screens(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 200);
        let (shell, status) = shell(cx);
        sign_in(&shell, cx, &server.uri(), "secret");
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Main);
        assert_eq!(
            status.read_with(cx, |s, _| s.connection()),
            Connection::Connected
        );
        shell.update(cx, |s, cx| s.select_screen("nope", cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Main);
        shell.update(cx, |s, cx| s.select_screen("settings", cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Settings);
        shell.update(cx, |s, cx| s.select_screen("torrents", cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Main);
    }

    #[gpui::test]
    fn sign_in_restored_to_settings_still_polls_for_the_status_bar(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 200);
        let (shell, status) = shell(cx);
        shell.update(cx, |s, _| s.remember_screen(None, Some(Screen::Settings)));
        sign_in(&shell, cx, &server.uri(), "secret");
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Settings);
        let main = shell.read_with(cx, |s, _| s.main.clone());
        assert!(
            main.read_with(cx, |m, _| m._poller.is_some()),
            "the poll must run without the main screen ever rendering"
        );
        // No window is open, so MainScreen::render never runs: the poll alone must
        // carry the snapshot to the status bar while Settings is on screen.
        drive(cx, |cx| status.read_with(cx, |bar, _| bar.shown().0 > 0));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Settings);
        status.read_with(cx, |bar, _| {
            let (torrents, download, upload) = bar.shown();
            assert_eq!(torrents, 1, "torrent count from the polled /torrents");
            assert_ne!(download, "0 B/s", "download speed from the polled /stats");
            assert_ne!(upload, "0 B/s", "upload speed from the polled /stats");
        });
    }

    /// WI-5463, live capture: in the real window tree (workspace with title bar, modal
    /// host and status bar around the shell), a mouse click on a detail tab and then
    /// Escape must close the detail pane.
    #[gpui::test]
    fn escape_closes_detail_after_a_tab_click_in_the_full_window(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        cx.update(|app| {
            fluent_core::Theme::init(app);
            fluent_layout::ModalStack::init(app);
            fluent_layout::ToastStack::init(app);
            fluent_primitives::install_focus_keybindings(app);
            crate::screens::main_screen::bind_keys(app);
        });
        let (shell, status, server) = signed_in(cx, &runtime);
        mount_detail_routes(&runtime, &server, 3);
        let main = shell.read_with(cx, |s, _| s.main.clone());
        let (_root, ref mut vcx) = cx.add_window_view(|_, cx| {
            crate::workspace(cx)
                .content(shell.clone().into())
                .status_bar(status.into())
        });
        drive_window(vcx, |cx| main.read_with(cx, |m, _| m.torrent_count() > 0));
        main.update(vcx, |m, cx| m.open_detail_for_test("3", cx));
        let detail = main.read_with(vcx, |m, _| m.detail_pane());
        drive_window(vcx, |cx| {
            detail.read_with(cx, |d, _| d.snapshot().is_some())
        });
        vcx.run_until_parked_with_frame();
        for tab in ["tab-4", "tab-1", "tab-2", "tab-3", "tab-0"] {
            let at = vcx
                .debug_bounds(tab)
                .unwrap_or_else(|| panic!("detail tab {tab} was painted"))
                .center();
            vcx.simulate_mouse_down(at, gpui::MouseButton::Left, gpui::Modifiers::none());
            vcx.simulate_mouse_up(at, gpui::MouseButton::Left, gpui::Modifiers::none());
            vcx.run_until_parked_with_frame();
            assert!(main.read_with(vcx, |m, _| m.detail_open()));
            vcx.simulate_keystrokes("escape");
            vcx.run_until_parked_with_frame();
            assert!(
                !main.read_with(vcx, |m, _| m.detail_open()),
                "Escape after a click on {tab} must close the detail pane"
            );
            main.update(vcx, |m, cx| m.open_detail_for_test("3", cx));
            vcx.run_until_parked_with_frame();
        }
    }

    /// The detail routes for torrent `id`, so the detail pane fills every tab.
    fn mount_detail_routes(runtime: &tokio::runtime::Runtime, server: &MockServer, id: u64) {
        const FIXTURES: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rtbit-client/tests/fixtures"
        );
        let json = |name: &str| {
            let body = std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap();
            ResponseTemplate::new(200).set_body_raw(body, "application/json")
        };
        runtime.block_on(async {
            for (route, file) in [
                (format!("/torrents/{id}"), "torrent.json"),
                (format!("/torrents/{id}/trackers"), "trackers.json"),
                (format!("/torrents/{id}/peer_stats"), "peers.json"),
            ] {
                Mock::given(method("GET"))
                    .and(path(route))
                    .respond_with(json(file))
                    .mount(server)
                    .await;
            }
            Mock::given(method("GET"))
                .and(path(format!("/torrents/{id}/haves")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_bytes(vec![0b1000_0000u8])
                        .insert_header("x-bitfield-len", "10"),
                )
                .mount(server)
                .await;
        });
    }

    fn drive_window(
        cx: &mut gpui::VisualTestContext,
        mut done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("condition never reached");
    }

    fn local_shell(
        cx: &mut TestAppContext,
        fake: &crate::local::fake::Fake,
        root: &std::path::Path,
        remote_mode: bool,
    ) -> Entity<Shell> {
        let (shell, _status) = shell(cx);
        let local = cx.new(|_| fake.daemon(root));
        shell.update(cx, |s, cx| s.attach_local(local, remote_mode, cx));
        shell
    }

    fn port_of(server: &MockServer) -> u16 {
        server.address().port()
    }

    #[gpui::test]
    fn local_mode_starts_the_daemon_and_signs_in_without_the_connect_form(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        fake.state().password = Some(crate::daemon::AdminPassword::from_user("pw".into()));
        let shell = local_shell(cx, &fake, dir.path(), false);
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Local);
        assert_eq!(fake.state().started.len(), 1);

        fake.running(port_of(&server));
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.screen() == Screen::Main)
        });
        let logins = runtime
            .block_on(server.received_requests())
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/auth/login")
            .count();
        assert_eq!(logins, 1);
    }

    /// WI-5443: the re-sign-in after a session expiry re-checks the daemon's identity first. A
    /// listener that took a dead daemon's port before the supervisor noticed gets no password.
    #[gpui::test]
    fn re_sign_in_after_expiry_checks_identity_before_sending_the_password(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        fake.state().password = Some(crate::daemon::AdminPassword::from_user("pw".into()));
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.running(port_of(&server));
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.screen() == Screen::Main)
        });
        let logins = |runtime: &tokio::runtime::Runtime| {
            runtime
                .block_on(server.received_requests())
                .unwrap()
                .into_iter()
                .filter(|r| r.url.path() == "/auth/login")
                .count()
        };
        assert_eq!(logins(&runtime), 1);
        assert_eq!(fake.state().identity_checks, 1);

        fake.state().foreign = true;
        shell.update(cx, |s, cx| s.on_main_event(MainEvent::Unauthorised, cx));
        drive(cx, |_| fake.state().identity_checks == 2);
        let connect = shell.read_with(cx, |s, _| s.connect.clone());
        drive(cx, |cx| connect.read_with(cx, |c, _| !c.is_pending()));
        assert_eq!(
            logins(&runtime),
            1,
            "the password went to a daemon that failed the check"
        );
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
    }

    #[gpui::test]
    fn a_refused_local_password_shows_the_connect_form_without_retrying(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 401);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        fake.state().password = Some(crate::daemon::AdminPassword::from_user("stale".into()));
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.running(port_of(&server));
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.route() == Route::LocalSignIn)
        });
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(
            shell.read_with(cx, |s, _| s.notice().map(str::to_owned)),
            Some(STALE_PASSWORD.to_owned())
        );
        let connect = shell.read_with(cx, |s, _| s.connect.clone());
        let url = connect.read_with(cx, |c, cx| c.url_for_test(cx));
        assert!(url.contains(&port_of(&server).to_string()), "{url}");
        // A later session expiry does not sign in again with the stale password.
        shell.update(cx, |s, cx| s.on_main_event(MainEvent::Unauthorised, cx));
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
        let logins = runtime
            .block_on(server.received_requests())
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/auth/login")
            .count();
        assert_eq!(logins, 1);
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::LocalSignIn);
    }

    /// WI-5424 review note 3: after the stored password is refused and the user signs in through
    /// the form, the typed password is kept under the config's keychain entry and used from then
    /// on, so the next launch does not hit the same 401.
    #[gpui::test]
    fn a_form_sign_in_after_a_stale_password_keeps_the_new_password(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = daemon(&runtime, 200);
        // The first login (the stale stored password) is refused; the form's sign-in works.
        runtime.block_on(
            Mock::given(method("POST"))
                .and(path("/auth/login"))
                .respond_with(ResponseTemplate::new(401))
                .up_to_n_times(1)
                .with_priority(1)
                .mount(&server),
        );
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        fake.state().password = Some(crate::daemon::AdminPassword::from_user("stale".into()));
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.running(port_of(&server));
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.route() == Route::LocalSignIn)
        });
        assert!(fake.state().remembered.is_empty());

        sign_in(&shell, cx, &server.uri(), "typed-new");
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.screen() == Screen::Main)
        });
        {
            let state = fake.state();
            assert_eq!(state.remembered.len(), 1);
            let (key, password) = &state.remembered[0];
            assert_eq!(key, crate::local::fake::FAKE_KEYCHAIN_KEY);
            assert_eq!(password.expose(), "typed-new");
            assert_eq!(
                state.password.as_ref().map(|p| p.expose().to_owned()),
                Some("typed-new".to_owned())
            );
        }
        // Back on the managed route: a later expiry signs in with the kept password.
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Local);
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        let creds = local.read_with(cx, |l, _| l.credentials()).unwrap();
        assert_eq!(creds.1.expose(), "typed-new");
    }

    /// WI-5443 item 5: a form sign-in to another URL (the user edited it) while the local engine
    /// wants a password is not kept as the local engine's password.
    #[gpui::test]
    fn a_form_sign_in_to_another_url_is_not_kept(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let local_server = daemon(&runtime, 401);
        let other = daemon(&runtime, 200);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        fake.state().password = Some(crate::daemon::AdminPassword::from_user("stale".into()));
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.running(port_of(&local_server));
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.route() == Route::LocalSignIn)
        });

        sign_in(&shell, cx, &other.uri(), "for-the-other-one");
        drive(cx, |cx| {
            shell.read_with(cx, |s, _| s.screen() == Screen::Main)
        });
        assert!(fake.state().remembered.is_empty());
        assert_eq!(
            fake.state()
                .password
                .as_ref()
                .map(|p| p.expose().to_owned()),
            Some("stale".to_owned())
        );
    }

    /// A form sign-in as some other account (not the app's) is not stored as the app's password.
    #[test]
    fn a_form_sign_in_as_another_user_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        let daemon = fake.daemon(dir.path());
        let password = crate::daemon::AdminPassword::from_user("theirs".into());
        assert!(!daemon.remember_sign_in(
            "http://127.0.0.1:3030",
            "someone-else",
            password.clone()
        ));
        // No supervisor running yet: nothing to keep it in either.
        assert!(!daemon.remember_sign_in("http://127.0.0.1:3030", "admin", password));
        assert!(fake.state().remembered.is_empty());
    }

    #[gpui::test]
    fn an_account_the_app_did_not_make_shows_the_connect_form_for_the_local_url(
        cx: &mut TestAppContext,
    ) {
        install_idle_bridge(cx);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.state()
            .notices
            .push(crate::daemon::DaemonNotice::ExistingCredentials);
        fake.running(4040);
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        cx.run_until_parked();
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::LocalSignIn);
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(
            shell.read_with(cx, |s, _| s.notice().map(str::to_owned)),
            Some(EXISTING_ACCOUNT.to_owned())
        );
        let connect = shell.read_with(cx, |s, _| s.connect.clone());
        connect.read_with(cx, |c, cx| {
            assert_eq!(c.url_for_test(cx), "http://127.0.0.1:4040");
        });
    }

    #[gpui::test]
    fn remote_mode_leaves_the_local_daemon_alone_until_switched_back(cx: &mut TestAppContext) {
        install_idle_bridge(cx);
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        let shell = local_shell(cx, &fake, dir.path(), true);
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Remote);
        assert!(fake.state().started.is_empty());

        shell.update(cx, |s, cx| s.use_local_daemon(cx));
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Local);
        assert_eq!(fake.state().started.len(), 1);

        shell.update(cx, |s, cx| s.use_remote_daemon(cx));
        cx.run_until_parked();
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Remote);
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        assert_eq!(fake.state().stops, 1);
        // While remote, a local Ready does not sign in.
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        assert!(!local.read_with(cx, |l, _| l.is_managing()));
    }

    #[gpui::test]
    fn a_failed_local_engine_stays_on_the_local_panel_with_the_reason(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = crate::local::fake::Fake::default();
        let shell = local_shell(cx, &fake, dir.path(), false);
        fake.state().status = Some(crate::daemon::DaemonStatus::Failed {
            reason: "the OS keychain is not available to keep the daemon password".into(),
            log_dir: dir.path().into(),
        });
        let local = shell.read_with(cx, |s, _| s.local().cloned()).unwrap();
        local.update(cx, |l, cx| l.poll(cx));
        assert_eq!(shell.read_with(cx, |s, _| s.route()), Route::Local);
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        let phase = local.read_with(cx, |l, _| l.phase().clone());
        assert!(phase.hint().unwrap().contains("keychain"));
    }

    /// A window around the shell, as `run` builds it, with the menu bar mounted and
    /// the backing mock daemon returned so tests can assert HTTP requests.
    fn shell_window_with_server(
        cx: &mut TestAppContext,
        runtime: &tokio::runtime::Runtime,
    ) -> (Entity<Shell>, gpui::VisualTestContext, MockServer) {
        cx.update(|app| {
            fluent_core::Theme::init(app);
            fluent_layout::ModalStack::init(app);
            fluent_layout::ToastStack::init(app);
            fluent_primitives::install_focus_keybindings(app);
            crate::screens::main_screen::bind_keys(app);
        });
        let (shell, status, server) = signed_in(cx, runtime);
        let menu_bar = shell.read_with(cx, |s, _| s.menu_bar());
        let shell_view = shell.clone();
        let (_root, mut vcx) = cx.add_window_view(|_, cx| {
            crate::workspace(cx)
                .menu_bar(menu_bar)
                .content(shell_view.into())
                .status_bar(status.into())
        });
        let main = shell.read_with(&vcx, |s, _| s.main.clone());
        drive_window(&mut vcx, |cx| {
            main.read_with(cx, |m, _| m.torrent_count() > 0)
        });
        (shell, vcx, server)
    }

    /// A window around the shell, as `run` builds it, with the menu bar mounted.
    fn shell_window(
        cx: &mut TestAppContext,
        runtime: &tokio::runtime::Runtime,
    ) -> (Entity<Shell>, gpui::VisualTestContext) {
        let (shell, vcx, _server) = shell_window_with_server(cx, runtime);
        (shell, vcx)
    }

    /// Every command that opens or changes something, as a `(command, outcome)` probe.
    fn enabled_commands(shell: &Entity<Shell>, cx: &mut gpui::VisualTestContext) -> Vec<Command> {
        let ctx = shell.read_with(cx, |s, cx| s.command_context(cx));
        app_toolbar::MENUS
            .iter()
            .flat_map(|(_, entries)| entries.iter())
            .filter_map(|entry| match entry {
                Entry::Item(c) | Entry::Radio(c) => Some(*c),
                Entry::Separator => None,
            })
            .filter(|c| c.enabled(ctx))
            .collect()
    }

    #[gpui::test]
    fn the_connect_screen_enables_only_exit_and_about(cx: &mut TestAppContext) {
        cx.update(fluent_core::Theme::init);
        let (shell, _status) = shell(cx);
        let ctx = shell.read_with(cx, |s, cx| s.command_context(cx));
        assert_eq!(ctx.screen, Screen::Connect);
        for command in [
            Command::AddFile,
            Command::AddMagnet,
            Command::Start,
            Command::Pause,
            Command::Delete,
            Command::SelectAll,
            Command::Refresh,
            Command::OpenSettings,
            Command::DesktopSettings,
            Command::ShowTorrents,
            Command::ShowRss,
            Command::ShowSettings,
        ] {
            assert!(!command.enabled(ctx), "{command:?} while disconnected");
        }
        // A disabled command is ignored: nothing navigates and no dialog opens.
        shell.update(cx, |s, cx| s.run_command(Command::AddFile, cx));
        assert_eq!(shell.read_with(cx, |s, _| s.screen()), Screen::Connect);
        let main = shell.read_with(cx, |s, _| s.main.clone());
        assert!(!main.read_with(cx, |m, _| m.add_open()));
    }

    #[gpui::test]
    fn signed_in_enablement_follows_screen_and_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        let main = shell.read_with(vcx, |s, _| s.main.clone());
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        let rows = |c: &mut gpui::VisualTestContext| enabled_commands(&shell, c);
        // Torrents, nothing selected: no row commands.
        assert!(!rows(vcx).contains(&Command::Delete));
        assert!(rows(vcx).contains(&Command::SelectAll));
        // Select a row: the row commands turn on.
        main.update(vcx, |m, cx| m.open_detail_for_test("3", cx));
        for command in [Command::Start, Command::Pause, Command::Delete] {
            assert!(rows(vcx).contains(&command), "{command:?} with a selection");
        }
        // Off the Torrents screen the selection no longer counts.
        for id in ["rss", "settings"] {
            shell.update(vcx, |s, cx| s.select_screen(id, cx));
            let enabled = rows(vcx);
            for command in [
                Command::Start,
                Command::Pause,
                Command::Delete,
                Command::SelectAll,
                Command::Refresh,
            ] {
                assert!(!enabled.contains(&command), "{command:?} on {id}");
            }
            assert!(enabled.contains(&Command::AddFile));
        }
    }

    #[gpui::test]
    fn add_from_another_screen_switches_to_torrents_and_opens_the_dialog(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for command in [Command::AddFile, Command::AddMagnet] {
            let (shell, ref mut vcx) = shell_window(cx, &runtime);
            shell.update(vcx, |s, cx| s.select_screen("settings", cx));
            shell.update(vcx, |s, cx| s.run_command(command, cx));
            assert_eq!(shell.read_with(vcx, |s, _| s.screen()), Screen::Main);
            let main = shell.read_with(vcx, |s, _| s.main.clone());
            assert!(main.read_with(vcx, |m, _| m.add_open()), "{command:?}");
        }
    }

    #[gpui::test]
    fn view_and_tools_commands_switch_screens(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        for (command, screen) in [
            (Command::ShowRss, Screen::Rss),
            (Command::OpenSettings, Screen::Settings),
            (Command::ShowTorrents, Screen::Main),
            (Command::ShowSettings, Screen::Settings),
        ] {
            shell.update(vcx, |s, cx| s.run_command(command, cx));
            assert_eq!(
                shell.read_with(vcx, |s, _| s.screen()),
                screen,
                "{command:?}"
            );
        }
        shell.update(vcx, |s, cx| s.run_command(Command::ShowTorrents, cx));
        shell.update(vcx, |s, cx| s.run_command(Command::DesktopSettings, cx));
        assert_eq!(shell.read_with(vcx, |s, _| s.screen()), Screen::Settings);
        let tab = shell.read_with(vcx, |s, cx| s.settings.read(cx).tab());
        assert_eq!(tab, crate::screens::settings::SettingsTab::Desktop);
    }

    #[gpui::test]
    fn about_opens_a_modal_with_the_version(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        assert!(vcx.update(|_, cx| fluent_layout::ModalStack::is_empty(cx)));
        shell.update(vcx, |s, cx| s.run_command(Command::About, cx));
        assert!(!vcx.update(|_, cx| fluent_layout::ModalStack::is_empty(cx)));
    }

    #[gpui::test]
    fn the_menu_bar_follows_the_current_screen(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        let bar = shell.read_with(vcx, |s, _| s.menu_bar());
        let labels: Vec<_> = bar.read_with(vcx, |b, _| {
            b.menus.iter().map(|m| m.label.to_string()).collect()
        });
        assert_eq!(labels, ["&File", "&Edit", "&View", "&Tools", "&Help"]);
        for (id, selected) in [("rss", Screen::Rss), ("torrents", Screen::Main)] {
            shell.update(vcx, |s, cx| s.select_screen(id, cx));
            vcx.run_until_parked_with_frame();
            let ctx = shell.read_with(vcx, |s, cx| s.command_context(cx));
            assert_eq!(ctx.screen, selected);
            assert_eq!(
                shell.read_with(vcx, |s, _| s.menu_ctx.screen),
                selected,
                "menu items rebuilt for the new screen"
            );
        }
    }

    #[gpui::test]
    fn one_toolbar_along_the_top_and_none_in_the_main_screen(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        vcx.run_until_parked();
        let app_bar = vcx
            .debug_bounds("app-toolbar")
            .expect("the shell paints the app toolbar");
        let shell_table = vcx
            .debug_bounds("torrent-table-area")
            .expect("the main screen paints the torrent table area");
        // No second toolbar sits between the shell's app toolbar and the torrent table.
        let gap = (shell_table.origin.y - app_bar.bottom()).abs();
        assert!(
            gap <= px(1.0),
            "expected torrent table directly below app-toolbar (app_bar.bottom={:?}, table.top={:?})",
            app_bar.bottom(),
            shell_table.origin.y
        );

        // Standalone MainScreen paints its torrent table flush at the top (y = 0);
        // any toolbar strip added inside MainScreen pushes torrent-table-area down.
        let status = vcx.new(|_| StatusBar::new());
        let (_main, mut mvcx) = vcx.add_window_view(|_, cx| MainScreen::new(status, cx));
        mvcx.run_until_parked();
        assert!(mvcx.debug_bounds("app-toolbar").is_none());
        let standalone_table = mvcx
            .debug_bounds("torrent-table-area")
            .expect("standalone MainScreen paints torrent-table-area");
        assert_eq!(
            standalone_table.origin.y,
            px(0.0),
            "MainScreen must not paint a toolbar above torrent-table-area"
        );
    }

    #[gpui::test]
    fn add_magnet_command_and_ctrl_v_reach_the_same_dialog(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        vcx.update(|_, cx| {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string(magnet.into()),
            )
        });
        vcx.run_until_parked();
        shell.update(vcx, |s, cx| s.run_command(Command::AddMagnet, cx));
        let main = shell.read_with(vcx, |s, _| s.main.clone());
        let by_command = main.read_with(vcx, |m, cx| (m.add_open(), m.add_magnet_text(cx)));
        drop((main, shell, vcx));

        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        vcx.update(|_, cx| {
            cx.write_clipboard(
                gpui::ClipboardKind::Standard,
                gpui::ClipboardItem::new_string(magnet.into()),
            )
        });
        vcx.run_until_parked();
        // Focus the torrent table so the MainScreen keybinding context handles Ctrl+V.
        let table = vcx
            .debug_bounds("torrent-table-area")
            .expect("torrent table painted")
            .center();
        vcx.simulate_mouse_down(table, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(table, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_keystrokes("ctrl-v");
        let main = shell.read_with(vcx, |s, _| s.main.clone());
        let by_shortcut = main.read_with(vcx, |m, cx| (m.add_open(), m.add_magnet_text(cx)));

        assert_eq!(by_command, (true, Some(magnet.to_owned())));
        assert_eq!(by_command, by_shortcut);
    }

    fn request_count(
        runtime: &tokio::runtime::Runtime,
        server: &MockServer,
        verb: &str,
        route: &str,
    ) -> usize {
        std::thread::sleep(std::time::Duration::from_millis(60));
        runtime
            .block_on(server.received_requests())
            .unwrap()
            .iter()
            .filter(|req| req.method.as_str() == verb && req.url.path() == route)
            .count()
    }

    fn mount_action_routes(runtime: &tokio::runtime::Runtime, server: &MockServer) {
        for route in ["/torrents/3/start", "/torrents/3/pause"] {
            runtime.block_on(
                Mock::given(method("POST"))
                    .and(path(route))
                    .respond_with(ResponseTemplate::new(200))
                    .mount(server),
            );
        }
    }

    fn focus_torrents_table(vcx: &mut gpui::VisualTestContext) {
        vcx.run_until_parked();
        let at = vcx
            .debug_bounds("torrent-table-area")
            .expect("torrent table painted")
            .center();
        vcx.simulate_mouse_down(at, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(at, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();
    }

    /// Every command driven through `Shell::run_command` reaches the same outcome as its
    /// keyboard shortcut: Add, SelectAll, Delete, Start, Pause, and Refresh.
    #[gpui::test]
    fn shell_commands_match_shortcuts_for_add_select_delete_start_pause_and_refresh(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();

        // 1. State-only commands: AddFile (ctrl-o), SelectAll (ctrl-a), Delete (delete).
        for (keys, command, select) in [
            ("ctrl-o", Command::AddFile, false),
            ("ctrl-a", Command::SelectAll, false),
            ("delete", Command::Delete, true),
        ] {
            let (shell, ref mut vcx, _server) = shell_window_with_server(cx, &runtime);
            shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
            let main = shell.read_with(vcx, |s, _| s.main.clone());
            focus_torrents_table(vcx);
            if select {
                main.update(vcx, |m, cx| m.open_detail_for_test("3", cx));
            }
            vcx.simulate_keystrokes(keys);
            let by_shortcut = main.read_with(vcx, |m, _| {
                (m.add_open(), m.delete_pending(), m.marked_count())
            });
            drop((main, shell, vcx));

            let (shell, ref mut vcx, _server) = shell_window_with_server(cx, &runtime);
            shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
            let main = shell.read_with(vcx, |s, _| s.main.clone());
            if select {
                main.update(vcx, |m, cx| m.open_detail_for_test("3", cx));
            }
            shell.update(vcx, |s, cx| s.run_command(command, cx));
            let by_command = main.read_with(vcx, |m, _| {
                (m.add_open(), m.delete_pending(), m.marked_count())
            });
            assert_eq!(by_command, by_shortcut, "{keys} vs {command:?}");
            drop((main, shell, vcx));
        }

        // 2. Start (paused + space vs Command::Start) and Pause (live + space vs Command::Pause).
        for (initial_state, command, route) in [
            (
                rtbit_client::TorrentState::Paused,
                Command::Start,
                "/torrents/3/start",
            ),
            (
                rtbit_client::TorrentState::Live,
                Command::Pause,
                "/torrents/3/pause",
            ),
        ] {
            let (shell, ref mut vcx, server) = shell_window_with_server(cx, &runtime);
            mount_action_routes(&runtime, &server);
            shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
            let main = shell.read_with(vcx, |s, _| s.main.clone());
            focus_torrents_table(vcx);
            main.update(vcx, |m, cx| {
                m.set_first_torrent_state_for_test(initial_state);
                m.open_detail_for_test("3", cx);
            });
            vcx.simulate_keystrokes("space");
            vcx.run_until_parked();
            let shortcut_posts = request_count(&runtime, &server, "POST", route);
            drop((main, shell, vcx, server));

            let (shell, ref mut vcx, server) = shell_window_with_server(cx, &runtime);
            mount_action_routes(&runtime, &server);
            shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
            let main = shell.read_with(vcx, |s, _| s.main.clone());
            main.update(vcx, |m, cx| {
                m.set_first_torrent_state_for_test(initial_state);
                m.open_detail_for_test("3", cx);
            });
            shell.update(vcx, |s, cx| s.run_command(command, cx));
            vcx.run_until_parked();
            let command_posts = request_count(&runtime, &server, "POST", route);
            assert_eq!(shortcut_posts, 1, "space should POST {route}");
            assert_eq!(command_posts, 1, "{command:?} should POST {route}");
            drop((main, shell, vcx, server));
        }

        // 3. Refresh (f5 vs Command::Refresh) both trigger a GET /torrents fetch.
        let (shell, ref mut vcx, server) = shell_window_with_server(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        focus_torrents_table(vcx);
        let before = request_count(&runtime, &server, "GET", "/torrents");
        vcx.simulate_keystrokes("f5");
        vcx.run_until_parked();
        let after_f5 = request_count(&runtime, &server, "GET", "/torrents");
        assert!(after_f5 > before, "F5 should fetch /torrents");
        shell.update(vcx, |s, cx| s.run_command(Command::Refresh, cx));
        vcx.run_until_parked();
        let after_cmd = request_count(&runtime, &server, "GET", "/torrents");
        assert!(
            after_cmd > after_f5,
            "Command::Refresh should fetch /torrents"
        );
    }

    /// Visual geometry gate (in-process, WI-5464): title bar + menu bar sit above the
    /// app toolbar, the sidebar has non-zero width on signed-in screens, and the
    /// populated torrent table has non-zero rows and area.
    #[gpui::test]
    fn visual_geometry_gate_titlebar_sidebar_toolbar_and_rows_are_non_zero(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        vcx.run_until_parked();

        let app_bar = vcx
            .debug_bounds("app-toolbar")
            .expect("app-toolbar must be painted");
        // Title bar + menu bar sit above app-toolbar inside fluent_app::workspace.
        assert!(
            app_bar.origin.y >= px(32.0),
            "expected title bar + menu bar above app-toolbar, got y={:?}",
            app_bar.origin.y
        );
        assert!(
            app_bar.size.height > px(0.0) && app_bar.size.width > px(200.0),
            "app-toolbar must have non-zero size, got {:?}",
            app_bar.size
        );

        let sidebar = vcx
            .debug_bounds("sidebar")
            .expect("sidebar must be painted on signed-in screens");
        assert!(
            sidebar.size.width >= px(SIDEBAR_WIDTH - 1.0) && sidebar.size.height > px(100.0),
            "sidebar must be visible, got {:?}",
            sidebar.size
        );

        let table = vcx
            .debug_bounds("torrent-table-area")
            .expect("torrent-table-area must be painted");
        assert!(
            table.size.width > px(200.0) && table.size.height > px(100.0),
            "torrent table area must be non-zero, got {:?}",
            table.size
        );
        let main = shell.read_with(vcx, |s, _| s.main.clone());
        assert!(
            main.read_with(vcx, |m, _| m.torrent_count()) > 0,
            "populated fixture must have non-zero torrent rows"
        );
    }

    /// Ctrl+F reaches the filter box the shell's toolbar paints for the main screen.
    #[gpui::test]
    fn ctrl_f_focuses_the_toolbar_filter_box(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.select_screen("torrents", cx));
        vcx.run_until_parked();
        vcx.simulate_keystrokes("ctrl-f");
        let main = shell.read_with(vcx, |s, _| s.main.clone());
        let filter = main.read_with(vcx, |m, _| m.filter_box());
        let focused =
            vcx.update(|window, cx| gpui::Focusable::focus_handle(&filter, cx).is_focused(window));
        assert!(focused, "Ctrl+F must focus the filter box");
    }

    /// View > Settings (and the other screen commands) must not leave the Connect screen,
    /// whatever the menu's disabled flag says.
    #[gpui::test]
    fn view_commands_on_connect_leave_the_shell_on_connect(cx: &mut TestAppContext) {
        cx.update(fluent_core::Theme::init);
        let (shell, _status) = shell(cx);
        for command in [
            Command::ShowSettings,
            Command::ShowRss,
            Command::ShowTorrents,
            Command::OpenSettings,
            Command::DesktopSettings,
        ] {
            shell.update(cx, |s, cx| s.run_command(command, cx));
            assert_eq!(
                shell.read_with(cx, |s, _| s.screen()),
                Screen::Connect,
                "{command:?} must not leave Connect"
            );
        }
    }

    #[gpui::test]
    fn the_toolbar_is_compact_once_signed_in_and_absent_on_connect(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        let bar = vcx
            .debug_bounds("app-toolbar")
            .expect("signed in: the toolbar is painted");
        assert!(
            bar.size.height <= px(36.0),
            "toolbar is {:?} tall",
            bar.size.height
        );
        shell.update(vcx, |s, cx| {
            s.on_connect_event(ConnectEvent::SignedOut, cx);
        });
        vcx.run_until_parked_with_frame();
        assert_eq!(shell.read_with(vcx, |s, _| s.screen()), Screen::Connect);
        assert!(
            vcx.debug_bounds("app-toolbar").is_none(),
            "no toolbar on the Connect screen"
        );
    }

    #[gpui::test]
    fn the_status_bar_is_slim_in_the_window(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_shell, ref mut vcx) = shell_window(cx, &runtime);
        let bar = vcx.debug_bounds("status-bar").expect("status bar painted");
        assert!(bar.size.height <= px(28.0), "status bar {:?}", bar.size);
    }

    #[gpui::test]
    fn the_torrent_table_runs_to_the_status_bar_with_no_footer_or_inset(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_shell, ref mut vcx) = shell_window(cx, &runtime);
        let table = vcx.debug_bounds("torrent-table-area").unwrap();
        let sidebar = vcx.debug_bounds("sidebar").unwrap();
        let status = vcx.debug_bounds("status-bar").unwrap();
        // No shortcut strip between the table and the status bar.
        assert!(
            (status.origin.y - table.bottom()).abs() <= px(1.0),
            "table bottom {:?}, status top {:?}",
            table.bottom(),
            status.origin.y
        );
        // Flush against the 1px splitter: no inset padding around the table.
        assert!(
            (table.origin.x - (sidebar.right() + px(1.0))).abs() <= px(1.0),
            "table left {:?}, sidebar right {:?}",
            table.origin.x,
            sidebar.right()
        );
    }

    #[gpui::test]
    fn the_sidebar_resizes_within_bounds_and_collapses(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        shell.update(vcx, |s, cx| s.set_sidebar_width(300.0, cx));
        vcx.run_until_parked_with_frame();
        let sidebar = vcx.debug_bounds("sidebar").unwrap();
        assert_eq!(sidebar.size.width, px(300.0));
        shell.update(vcx, |s, cx| s.set_sidebar_width(10.0, cx));
        assert_eq!(
            shell.read_with(vcx, |s, _| s.sidebar_layout().0),
            SIDEBAR_MIN_WIDTH
        );
        shell.update(vcx, |s, cx| s.set_sidebar_width(5000.0, cx));
        assert_eq!(
            shell.read_with(vcx, |s, _| s.sidebar_layout().0),
            SIDEBAR_MAX_WIDTH
        );

        shell.update(vcx, |s, cx| s.run_command(Command::ToggleSidebar, cx));
        vcx.run_until_parked_with_frame();
        assert!(shell.read_with(vcx, |s, _| s.sidebar_layout().1));
        assert!(vcx.debug_bounds("sidebar").is_none(), "collapsed");
        let table = vcx.debug_bounds("torrent-table-area").unwrap();
        assert_eq!(
            table.origin.x,
            px(0.0),
            "table fills the window when collapsed"
        );

        shell.update(vcx, |s, cx| s.run_command(Command::ToggleSidebar, cx));
        vcx.run_until_parked_with_frame();
        let sidebar = vcx.debug_bounds("sidebar").expect("expanded again");
        assert_eq!(sidebar.size.width, px(SIDEBAR_MAX_WIDTH), "keeps its width");
    }

    #[gpui::test]
    fn dragging_the_splitter_resizes_the_sidebar(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (shell, ref mut vcx) = shell_window(cx, &runtime);
        let sidebar = vcx.debug_bounds("sidebar").unwrap();
        let y = sidebar.origin.y + px(200.0);
        let start = gpui::point(sidebar.right(), y);
        let end = gpui::point(sidebar.origin.x + px(320.0), y);
        vcx.simulate_mouse_down(start, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_move(
            gpui::point(start.x + px(20.0), y),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        vcx.simulate_mouse_move(end, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(end, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();
        let width = shell.read_with(vcx, |s, _| s.sidebar_layout().0);
        assert!((width - 320.0).abs() <= 2.0, "dragged to {width}");
    }

    /// Every icon the window chrome uses resolves to its own bundled glyph, not the
    /// generic fallback square.
    #[test]
    fn every_chrome_icon_is_a_specific_builtin() {
        use gpui::AssetSource as _;
        let assets = fluent_app::FluentAssets::new(None);
        let generic = assets.load("icons/not-a-real-icon.svg").unwrap().unwrap();
        let mut icons: Vec<&str> = NAV.iter().map(|(id, _, _)| nav_icon(id)).collect();
        icons.extend(app_toolbar::TOOLBAR.iter().filter_map(|slot| match slot {
            app_toolbar::Slot::Command(c) => c.icon(),
            app_toolbar::Slot::Separator => None,
        }));
        icons.extend(
            [
                StatusFilter::All,
                StatusFilter::Live,
                StatusFilter::Paused,
                StatusFilter::Error,
                StatusFilter::Initializing,
            ]
            .map(crate::screens::main_screen::status_icon),
        );
        icons.extend([
            crate::APP_ICON,
            "icons/download.svg",
            "icons/upload.svg",
            "icons/signal.svg",
        ]);
        for icon in &icons {
            let bytes = assets.load(icon).unwrap().unwrap();
            assert_ne!(bytes, generic, "{icon} is not bundled");
        }
        // Distinct glyphs where they used to clash.
        assert_eq!(nav_icon("rss"), "icons/rss.svg");
        assert_eq!(
            crate::screens::main_screen::status_icon(StatusFilter::Error),
            "icons/error.svg"
        );
        assert_eq!(
            crate::screens::main_screen::status_icon(StatusFilter::Initializing),
            "icons/sync.svg"
        );
        let rss = assets.load(nav_icon("rss")).unwrap().unwrap();
        let error = assets.load("icons/error.svg").unwrap().unwrap();
        assert_ne!(rss, error, "RSS and Error no longer share a glyph");
    }
}
