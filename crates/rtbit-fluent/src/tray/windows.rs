//! Windows tray via `tray-icon`. Created on the UI thread, whose message loop (gpui's) delivers
//! the icon's messages; events arrive on tray-icon's global channels, which the UI polls.

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{TOOLTIP, TrayCommand, icon_rgba};

pub struct WindowsTray {
    _icon: TrayIcon,
    show: MenuId,
    quit: MenuId,
}

impl WindowsTray {
    pub fn spawn() -> Option<Self> {
        let show = MenuItem::new("Show", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&show, &PredefinedMenuItem::separator(), &quit])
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
            _icon: tray,
            show: show.id().clone(),
            quit: quit.id().clone(),
        })
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        if let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.quit {
                return Some(TrayCommand::Quit);
            }
            if event.id == self.show {
                return Some(TrayCommand::Show);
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
