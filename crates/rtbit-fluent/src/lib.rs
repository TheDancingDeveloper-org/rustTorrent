//! rustTorrent native client on the fluent-gpui (Fluent 2) design system.
//!
//! Opens the `FluentApp` window: a `Workspace` with the Fluent title bar, the
//! modal host, the menu bar, the shell (toolbar, sidebar and screen routing) and the status bar.

use fluent_app::{FluentApp, WindowTitle};
use gpui::{App, AppContext, Bounds, px, size};
use rtbit_ui_core::Connection;

use app_settings::{AppSettings, SettingsStore};
use window_state::{Rect, WindowState, clamp_to_displays};

pub mod app_settings;
pub mod associations;
pub mod autostart;
pub mod bridge;
pub mod daemon;
pub mod dpi;
pub mod instance;
pub mod lifecycle;
pub mod local;
pub mod notify;
pub mod screens;
pub mod shell;
pub mod table_prefs;
pub mod tray;
pub mod widgets;
pub mod window_state;

/// Window title shown in the title bar.
pub const WINDOW_TITLE: &str = "rustTorrent";
/// Initial window size in logical pixels.
pub const WINDOW_SIZE: (f32, f32) = (1280.0, 800.0);
/// Smallest window the layout (sidebar, toolbar, table) stays usable at.
pub const WINDOW_MIN_SIZE: (f32, f32) = (860.0, 560.0);
/// The app icon at the leading edge of the title bar.
pub const APP_ICON: &str = "icons/logo.svg";

/// `fluent_app::workspace` (title bar following `WindowTitle`, modal host) with the app
/// icon in the title bar.
pub fn workspace(cx: &mut gpui::Context<fluent_layout::Workspace>) -> fluent_layout::Workspace {
    let bar = cx.new(|cx| fluent_app::TitleBar::from_window_title(cx).icon(APP_ICON));
    fluent_app::workspace(cx).title_bar(bar.into())
}

/// Open the rustTorrent window: frameless `FluentApp` with the fluent title bar.
pub fn run() {
    if std::env::args().any(|arg| arg == "--version") {
        println!("rtbit-fluent {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // Must run before any window is created so Per-Monitor V2 DPI scaling applies.
    let _ = dpi::enable_per_monitor_v2();

    let minimized = std::env::args().any(|arg| arg == autostart::MINIMIZED_ARG);
    let cwd = std::env::current_dir().unwrap_or_default();
    let targets = instance::parse_targets(std::env::args().skip(1), &cwd);
    let instance = match instance::default_dir().map(|dir| instance::acquire(&dir, &targets)) {
        Some(instance::Acquired::HandedOver) => return,
        Some(instance::Acquired::Primary(instance)) => Some(instance),
        Some(instance::Acquired::Unavailable) | None => None,
    };
    let state_path = WindowState::default_path();
    let saved = state_path
        .as_deref()
        .map(WindowState::load)
        .unwrap_or_default();
    let restore_screen = saved.screen;
    let ((w, h), position) = launch_geometry(&saved);
    let close_path = state_path.clone();
    let save_window: lifecycle::SaveWindow = std::rc::Rc::new(move |window, _cx| {
        if let Some(path) = &close_path {
            let mut state = WindowState::load(path);
            state.maximized = window.is_maximized();
            // `window_bounds` gives the restore bounds when maximized, so the saved
            // size and position are always the windowed ones to come back to.
            let (x, y, w, h) = fluent_app::window_bounds(window);
            state.bounds = Some(Rect::new(x, y, w, h));
            let _ = state.save(path);
        }
    });
    let mut app = FluentApp::new(WINDOW_TITLE)
        .system_theme()
        .window_size(w, h)
        .window_min_size(WINDOW_MIN_SIZE.0, WINDOW_MIN_SIZE.1);
    if let Some((x, y)) = position {
        app = app.window_position(x, y);
    }
    app.on_window_should_close(lifecycle::on_close)
        .run(move |cx| {
            fit_window_to_displays(&saved, cx);
            screens::main_screen::bind_keys(cx);
            shell::bind_keys(cx);
            let store = SettingsStore::open(AppSettings::default_path());
            let settings = store.settings.clone();
            cx.set_global(store);
            let status = cx.new(|_| widgets::status_bar::StatusBar::new());
            let main = cx.new(|cx| screens::MainScreen::new(status.clone(), cx));
            let shell = cx.new(|cx| shell::Shell::new(status.clone(), main, cx));
            WindowTitle::set_status(cx, Connection::Disconnected.label());
            shell.update(cx, |shell, cx| {
                shell.remember_screen(state_path, restore_screen);
                match local_daemon(&settings) {
                    Some(local) => {
                        let local = cx.new(|_| local);
                        shell.attach_local(local, settings.remote_mode, cx);
                    }
                    // No rtbit beside the app: only a remote daemon can be managed.
                    None => shell.try_resume(cx),
                }
            });
            // `fluent_app::workspace` wires the frameless window's title bar (drag area,
            // caption buttons, connection status) and the `ModalHost` that renders
            // `ConfirmModal` and the other dialogs pushed on the `ModalStack`.
            let menu_bar = shell.read(cx).menu_bar();
            let root = cx.new(|cx| {
                workspace(cx)
                    .menu_bar(menu_bar)
                    .content(shell.clone().into())
                    .status_bar(status.into())
            });
            let tray = tray::Tray::spawn();
            if minimized && tray.is_some() {
                // Started at login: straight to the tray.
                cx.defer(|cx| {
                    for handle in cx.windows() {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                });
            }
            if !targets.is_empty() {
                let shell = shell.clone();
                cx.defer(move |cx| {
                    shell.update(cx, |shell, cx| shell.open_launch_targets(&targets, cx));
                });
            }
            if let Some(instance) = instance {
                watch_handovers(instance, shell.clone(), cx);
            }
            lifecycle::Lifecycle::install(shell, root.clone(), tray, save_window, cx);
            root
        });
}

/// How often a later launch's handover is looked for.
const HANDOVER_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Raise the window and open the Add dialog for each later launch (WI-5542).
fn watch_handovers(instance: instance::Instance, shell: gpui::Entity<shell::Shell>, cx: &mut App) {
    cx.spawn(async move |cx: &mut gpui::AsyncApp| {
        loop {
            cx.background_executor().timer(HANDOVER_POLL).await;
            while let Some(targets) = instance.poll() {
                cx.update(|cx| {
                    lifecycle::show_window(cx);
                    cx.activate(true);
                    shell.update(cx, |shell, cx| shell.open_launch_targets(&targets, cx));
                });
            }
        }
    })
    .detach();
}

/// The managed local daemon, bound per the saved Web UI setting. `None` when `rtbit` is not
/// installed beside the app.
fn local_daemon(settings: &AppSettings) -> Option<local::LocalDaemon> {
    let mut config = daemon::SupervisorConfig::for_current_user()?;
    config.launcher.bind_ip = local::bind_ip(settings.remote_access);
    Some(local::LocalDaemon::new(config, local::os_starter()))
}

/// The size and, when known, the origin to open the window at. `FluentApp` clamps the origin
/// to the displays itself and centres the window when it overlaps none.
fn launch_geometry(saved: &WindowState) -> ((f32, f32), Option<(f32, f32)>) {
    match saved
        .bounds
        .filter(|b| b.w >= window_state::MIN_EDGE && b.h >= window_state::MIN_EDGE)
    {
        Some(b) => ((b.w, b.h), Some((b.x, b.y))),
        None => (WINDOW_SIZE, None),
    }
}

fn rect_of(b: Bounds<gpui::Pixels>) -> Rect {
    Rect::new(
        f32::from(b.origin.x),
        f32::from(b.origin.y),
        f32::from(b.size.width),
        f32::from(b.size.height),
    )
}

/// Once the window exists, shrink it to the display it was saved on, drop saved bounds that
/// are off every current display, and re-maximize. The position is restored by `window_position` at launch.
fn fit_window_to_displays(saved: &WindowState, cx: &mut App) {
    let saved = saved.clone();
    cx.defer(move |cx| {
        let displays: Vec<Rect> = cx.displays().iter().map(|d| rect_of(d.bounds())).collect();
        let fitted = saved.bounds.and_then(|b| clamp_to_displays(b, &displays));
        let Some(handle) = cx.windows().into_iter().next() else {
            return;
        };
        let _ = handle.update(cx, |_, window, _| {
            match fitted {
                Some(b) => window.resize(size(px(b.w), px(b.h))),
                None => window.resize(size(px(WINDOW_SIZE.0), px(WINDOW_SIZE.1))),
            }
            if saved.maximized && !window.is_maximized() {
                window.zoom_window();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_position_is_restored_through_the_state_file() {
        let path =
            std::env::temp_dir().join(format!("rtbit-fluent-geom-{}.json", std::process::id()));
        let state = WindowState {
            bounds: Some(Rect::new(240.0, 130.0, 900.0, 650.0)),
            ..Default::default()
        };
        state.save(&path).unwrap();
        let loaded = WindowState::load(&path);
        assert_eq!(
            launch_geometry(&loaded),
            ((900.0, 650.0), Some((240.0, 130.0)))
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_or_tiny_bounds_open_at_the_default_size_unplaced() {
        assert_eq!(
            launch_geometry(&WindowState::default()),
            (WINDOW_SIZE, None)
        );
        let tiny = WindowState {
            bounds: Some(Rect::new(10.0, 10.0, 50.0, 50.0)),
            ..Default::default()
        };
        assert_eq!(launch_geometry(&tiny), (WINDOW_SIZE, None));
    }
}
