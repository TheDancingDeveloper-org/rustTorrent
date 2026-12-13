//! Window and app lifecycle with the tray (WI-5412).
//!
//! The app runs with `QuitMode::Explicit`. Closing the window either hides it to the tray (the
//! window is closed; the shell, the supervisor and the daemon stay alive) or quits. Show opens a
//! new window over the same root view. Quit stops the managed daemon gracefully, then exits.

use std::rc::Rc;
use std::time::Duration;

use fluent_app::{WindowTitle, wrap_with_chrome};
use fluent_core::{TextRampExt as _, Theme, ThemeProvider as _};
use fluent_layout::{ConfirmModal, MessageIntent, Toast, ToastStack, Workspace};
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, Global, IntoElement, Render,
    SharedString, Task, TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowOptions,
    div, prelude::*, px, size,
};

use crate::local::LocalPhase;
use crate::notify::Notifier;
use crate::screens::desktop_settings::{prefs, update_prefs};
use crate::shell::Shell;
use crate::tray::{Tray, TrayCommand};

/// How often the tray's channel is read.
const TRAY_POLL: Duration = Duration::from_millis(200);
/// How long the first-close hint stays before the window goes to the tray.
const HINT_DELAY: Duration = Duration::from_secs(3);
/// The first-close hint.
pub const TRAY_HINT: &str = "rustTorrent keeps running in the system tray, and downloads go \
     on. Quit from the tray icon, or turn this off in Settings > Desktop.";

/// What closing the window does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    /// Close the window, keep running in the tray. `hint`: show the first-close hint first.
    HideToTray { hint: bool },
    /// Stop the engine and exit.
    Quit,
}

/// Decide what a close does, and record that the hint was shown.
pub fn decide_close(tray_available: bool, cx: &mut App) -> CloseAction {
    let settings = prefs(cx);
    if !(settings.close_to_tray && tray_available) {
        return CloseAction::Quit;
    }
    let hint = !settings.tray_hint_shown;
    if hint {
        update_prefs(cx, |prefs| prefs.tray_hint_shown = true);
    }
    CloseAction::HideToTray { hint }
}

/// Stop the managed daemon, if any. The task ends when it is down.
pub fn stop_engine(shell: &Entity<Shell>, cx: &mut App) -> Task<()> {
    let Some(local) = shell.read(cx).local().cloned() else {
        return Task::ready(());
    };
    let stop = local.update(cx, |local, cx| local.shutdown(LocalPhase::Stopped, cx));
    cx.spawn(async move |_| {
        stop.await;
    })
}

/// Saves the window's geometry before it closes.
pub type SaveWindow = Rc<dyn Fn(&mut Window, &mut App)>;

/// The app's long-lived parts, so a window can be reopened from the tray.
pub struct Lifecycle {
    pub shell: Entity<Shell>,
    pub root: Entity<Workspace>,
    pub tray: Option<Tray>,
    pub save_window: SaveWindow,
    quitting: bool,
    _tray_poll: Option<Task<()>>,
}

impl Global for Lifecycle {}

impl Lifecycle {
    /// Install the lifecycle, set `QuitMode::Explicit` and start polling the tray.
    pub fn install(
        shell: Entity<Shell>,
        root: Entity<Workspace>,
        tray: Option<Tray>,
        save_window: SaveWindow,
        cx: &mut App,
    ) {
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        cx.set_global(Notifier::default());
        // One loop for the tray and notification clicks; it runs without a tray too.
        let poll = Some(cx.spawn(async move |cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TRAY_POLL).await;
                cx.update(tick);
            }
        }));
        cx.set_global(Self {
            shell,
            root,
            tray,
            save_window,
            quitting: false,
            _tray_poll: poll,
        });
    }
}

/// One poll: run what the user picked in the tray or a notification, refresh the tray.
fn tick(cx: &mut App) {
    if let Some(row) = cx.try_global::<Notifier>().and_then(Notifier::poll_click) {
        show_window(cx);
        if let Some(shell) = cx.try_global::<Lifecycle>().map(|l| l.shell.clone()) {
            shell.update(cx, |shell, cx| shell.reveal_torrent(&row, cx));
        }
    }
    let Some(shell) = cx.try_global::<Lifecycle>().map(|l| l.shell.clone()) else {
        return;
    };
    let status = shell.read(cx).status_bar().read(cx).tray_status();
    let command = cx.global_mut::<Lifecycle>().tray.as_mut().and_then(|tray| {
        tray.set_status(status);
        tray.poll()
    });
    if let Some(command) = command {
        run_tray_command(command, &shell, cx);
    }
}

/// Carry out a tray pick.
pub fn run_tray_command(command: TrayCommand, shell: &Entity<Shell>, cx: &mut App) {
    use crate::widgets::app_toolbar::Command;
    let main = shell.read(cx).main_screen().clone();
    let status = shell.read(cx).status_bar().clone();
    match command {
        TrayCommand::Show => show_window(cx),
        TrayCommand::ToggleWindow => toggle_window(cx),
        TrayCommand::AddFile | TrayCommand::AddMagnet => {
            show_window(cx);
            let command = if command == TrayCommand::AddFile {
                Command::AddFile
            } else {
                Command::AddMagnet
            };
            shell.update(cx, |shell, cx| shell.run_command(command, cx));
        }
        TrayCommand::PauseAll => main.update(cx, |main, cx| main.pause_all(cx)),
        TrayCommand::ResumeAll => main.update(cx, |main, cx| main.resume_all(cx)),
        TrayCommand::ToggleAltSpeed => status.update(cx, |bar, cx| bar.toggle_alt_external(cx)),
        TrayCommand::DownloadLimit(bps) => {
            status.update(cx, |bar, cx| bar.set_limit_preset(Some(bps), None, cx));
        }
        TrayCommand::UploadLimit(bps) => {
            status.update(cx, |bar, cx| bar.set_limit_preset(None, Some(bps), cx));
        }
        TrayCommand::Quit => request_quit(cx),
    }
}

/// Show/Hide: hide the open window to the tray, or bring it back.
fn toggle_window(cx: &mut App) {
    let windows = cx.windows();
    if windows.is_empty() {
        show_window(cx);
        return;
    }
    let save_window = cx.try_global::<Lifecycle>().map(|l| l.save_window.clone());
    for handle in windows {
        let _ = handle.update(cx, |_, window, cx| {
            if let Some(save) = &save_window {
                save(window, cx);
            }
            window.remove_window();
        });
    }
}

/// Whether quitting now should ask first: the setting is on and something is downloading.
#[must_use]
pub fn quit_needs_confirm(cx: &App) -> bool {
    let Some(lifecycle) = cx.try_global::<Lifecycle>() else {
        return false;
    };
    if lifecycle.quitting || !prefs(cx).confirm_quit_active {
        return false;
    }
    lifecycle
        .shell
        .read(cx)
        .main_screen()
        .read(cx)
        .active_downloads()
        > 0
}

/// Quit, asking first when [`quit_needs_confirm`] says so. The tray's Quit, File > Exit and a
/// close without the tray come through here.
pub fn request_quit(cx: &mut App) {
    if !quit_needs_confirm(cx) {
        quit(cx);
        return;
    }
    show_window(cx);
    ConfirmModal::new(
        "Quit rustTorrent?",
        "Torrents are still downloading. Quitting stops them until rustTorrent runs again.",
    )
    .confirm_label("Quit")
    .cancel_label("Keep running")
    .on_confirm(quit)
    .show(cx);
}

/// The close handler for every main window. `true` lets the window close.
pub fn on_close(window: &mut Window, cx: &mut App) -> bool {
    let Some(lifecycle) = cx.try_global::<Lifecycle>() else {
        return true;
    };
    if lifecycle.quitting {
        return true;
    }
    let save_window = lifecycle.save_window.clone();
    let tray_available = lifecycle.tray.is_some();
    save_window(window, cx);
    match decide_close(tray_available, cx) {
        CloseAction::HideToTray { hint: false } => true,
        CloseAction::HideToTray { hint: true } => {
            if cx.has_global::<ToastStack>() {
                ToastStack::push(
                    Toast::new("tray-hint", TRAY_HINT).intent(MessageIntent::Info),
                    cx,
                );
            }
            let handle = window.window_handle();
            cx.spawn(async move |cx: &mut AsyncApp| {
                cx.background_executor().timer(HINT_DELAY).await;
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            })
            .detach();
            false
        }
        CloseAction::Quit => {
            request_quit(cx);
            false
        }
    }
}

/// Quit: stop the engine gracefully, then exit. A second Quit while stopping does nothing.
pub fn quit(cx: &mut App) {
    if !cx.has_global::<Lifecycle>() {
        cx.quit();
        return;
    }
    let lifecycle = cx.global_mut::<Lifecycle>();
    if lifecycle.quitting {
        return;
    }
    lifecycle.quitting = true;
    let shell = lifecycle.shell.clone();
    let stop = stop_engine(&shell, cx);
    cx.spawn(async move |cx: &mut AsyncApp| {
        stop.await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// Bring the window back: focus the open one, or open a new one over the same root view.
pub fn show_window(cx: &mut App) {
    if let Some(handle) = cx.windows().into_iter().next() {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let Some(root) = cx.try_global::<Lifecycle>().map(|l| l.root.clone()) else {
        return;
    };
    let title: SharedString = cx
        .try_global::<WindowTitle>()
        .map(|t| t.title().clone())
        .unwrap_or_else(|| crate::WINDOW_TITLE.into());
    let bounds = Bounds::centered(
        None,
        size(px(crate::WINDOW_SIZE.0), px(crate::WINDOW_SIZE.1)),
        cx,
    );
    let open_task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            window.on_window_should_close(cx, on_close);
            let chromed = wrap_with_chrome(root, cx);
            cx.new(|cx| ReopenedRoot::new(cx, chromed))
        },
    );
    cx.spawn(async move |cx| {
        if open_task.await.is_ok() {
            cx.update(|cx| cx.activate(true));
        }
    })
    .detach();
}

/// The root of a window opened from the tray: what fluent-app's own (private) root does —
/// follow the theme and the window title, and set the body text style.
struct ReopenedRoot<V: Render + 'static> {
    content: Entity<V>,
    last_title: SharedString,
}

impl<V: Render + 'static> ReopenedRoot<V> {
    fn new(cx: &mut Context<Self>, content: Entity<V>) -> Self {
        let themed = content.clone();
        cx.observe_global::<Theme>(move |_, cx| {
            themed.update(cx, |_, cx| cx.notify());
            cx.notify();
        })
        .detach();
        cx.observe_global::<WindowTitle>(|_, cx| cx.notify())
            .detach();
        Self {
            content,
            last_title: SharedString::default(),
        }
    }
}

impl<V: Render + 'static> Render for ReopenedRoot<V> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(title) = cx.try_global::<WindowTitle>() {
            let next = title.title().clone();
            if self.last_title != next {
                window.set_window_title(next.as_ref());
                self.last_title = next;
            }
        }
        let body = cx.theme().typography.body;
        div()
            .size_full()
            .text_ramp(&body)
            .child(self.content.clone())
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::app_settings::SettingsStore;
    use crate::local::fake::Fake;
    use crate::screens::MainScreen;
    use crate::widgets::status_bar::StatusBar;

    #[gpui::test]
    fn close_hides_to_tray_with_one_hint_and_leaves_the_engine_running(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(SettingsStore::default()));
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let status = cx.new(|_| StatusBar::new());
        let main = cx.new(|cx| MainScreen::new(status.clone(), cx));
        let shell = cx.new(|cx| Shell::new(status.clone(), main, cx));
        let local = cx.new(|_| fake.daemon(dir.path()));
        shell.update(cx, |s, cx| s.attach_local(local, false, cx));

        let first = cx.update(|cx| decide_close(true, cx));
        assert_eq!(first, CloseAction::HideToTray { hint: true });
        let second = cx.update(|cx| decide_close(true, cx));
        assert_eq!(second, CloseAction::HideToTray { hint: false });
        assert_eq!(fake.state().stops, 0);

        // No tray on this desktop: closing quits.
        assert_eq!(cx.update(|cx| decide_close(false, cx)), CloseAction::Quit);
        // The setting off: closing quits, and quitting stops the engine once.
        cx.update(|cx| update_prefs(cx, |p| p.close_to_tray = false));
        assert_eq!(cx.update(|cx| decide_close(true, cx)), CloseAction::Quit);
        let stop = cx.update(|cx| stop_engine(&shell, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(stop);
        assert_eq!(fake.state().stops, 1);
    }

    /// File > Exit goes through `lifecycle::quit`, like the tray's Quit: the engine is stopped
    /// once and a second Exit does nothing.
    #[gpui::test]
    fn the_exit_command_quits_through_the_lifecycle_and_stops_the_engine(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(SettingsStore::default()));
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let status = cx.new(|_| StatusBar::new());
        let main = cx.new(|cx| MainScreen::new(status.clone(), cx));
        let shell = cx.new(|cx| Shell::new(status.clone(), main, cx));
        let local = cx.new(|_| fake.daemon(dir.path()));
        shell.update(cx, |s, cx| s.attach_local(local, false, cx));
        let root = cx.new(fluent_layout::Workspace::new);
        cx.update(|cx| {
            cx.set_global(Lifecycle {
                shell: shell.clone(),
                root,
                tray: None,
                save_window: Rc::new(|_, _| {}),
                quitting: false,
                _tray_poll: None,
            });
        });
        assert_eq!(fake.state().stops, 0);

        shell.update(cx, |s, cx| {
            s.run_command(crate::widgets::app_toolbar::Command::Exit, cx)
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.global::<Lifecycle>().quitting));
        assert_eq!(fake.state().stops, 1, "Exit must stop the managed engine");

        shell.update(cx, |s, cx| {
            s.run_command(crate::widgets::app_toolbar::Command::Exit, cx)
        });
        cx.run_until_parked();
        assert_eq!(fake.state().stops, 1, "a second Exit does nothing");
    }
}
