//! Windows tray via `tray-icon`. Created on the UI thread, whose message loop (gpui's) delivers
//! the icon's messages; events arrive on tray-icon's global channels, which the UI polls.

use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{LIMIT_PRESETS, TOOLTIP, TrayCommand, TrayStatus, icon_rgba};

pub struct WindowsTray {
    icon: TrayIcon,
    alt: CheckMenuItem,
    commands: Vec<(MenuId, TrayCommand)>,
    status: TrayStatus,
}

impl WindowsTray {
    pub fn spawn() -> Option<Self> {
        let mut commands = Vec::new();
        let mut item = |label: &str, command: TrayCommand| {
            let item = MenuItem::new(label, true, None);
            commands.push((item.id().clone(), command));
            item
        };
        let show = item("Show/Hide", TrayCommand::ToggleWindow);
        let add_file = item("Add torrent file…", TrayCommand::AddFile);
        let add_magnet = item("Add magnet…", TrayCommand::AddMagnet);
        let pause = item("Pause all", TrayCommand::PauseAll);
        let resume = item("Resume all", TrayCommand::ResumeAll);
        let down: Vec<MenuItem> = LIMIT_PRESETS
            .iter()
            .map(|&(name, bps)| item(name, TrayCommand::DownloadLimit(bps)))
            .collect();
        let up: Vec<MenuItem> = LIMIT_PRESETS
            .iter()
            .map(|&(name, bps)| item(name, TrayCommand::UploadLimit(bps)))
            .collect();
        let quit = item("Quit", TrayCommand::Quit);
        let alt = CheckMenuItem::new("Alternative speed limits", true, false, None);
        commands.push((alt.id().clone(), TrayCommand::ToggleAltSpeed));

        let down_menu = Submenu::new("Download limit", true);
        for entry in &down {
            down_menu.append(entry).ok()?;
        }
        let up_menu = Submenu::new("Upload limit", true);
        for entry in &up {
            up_menu.append(entry).ok()?;
        }
        let menu = Menu::new();
        menu.append_items(&[
            &show,
            &PredefinedMenuItem::separator(),
            &add_file,
            &add_magnet,
            &PredefinedMenuItem::separator(),
            &pause,
            &resume,
            &PredefinedMenuItem::separator(),
            &alt,
            &down_menu,
            &up_menu,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .ok()?;
        let (rgba, size) = icon_rgba();
        let icon = Icon::from_rgba(rgba, size, size).ok()?;
        let tray = TrayIconBuilder::new()
            .with_tooltip(TOOLTIP)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Self {
            icon: tray,
            alt,
            commands,
            status: TrayStatus::default(),
        })
    }

    pub fn set_status(&mut self, status: TrayStatus) {
        if self.status == status {
            return;
        }
        let _ = self.icon.set_tooltip(Some(status.tooltip()));
        self.alt.set_checked(status.alt_enabled);
        self.status = status;
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        if let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some((_, command)) = self.commands.iter().find(|(id, _)| *id == event.id) {
                if *command == TrayCommand::ToggleAltSpeed {
                    // The menu flips its own check; the status poll sets it back to the truth.
                    self.alt.set_checked(self.status.alt_enabled);
                }
                return Some(*command);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                return Some(TrayCommand::Show);
            }
        }
        None
    }
}
