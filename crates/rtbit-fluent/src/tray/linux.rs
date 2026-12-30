//! Linux tray via `ksni` (StatusNotifierItem). The D-Bus service runs on ksni's own thread;
//! menu clicks are sent over a channel the UI polls.

use std::sync::mpsc::{Receiver, Sender, channel};

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem, Submenu};
use ksni::{Icon, MenuItem, ToolTip};

use super::{LIMIT_PRESETS, TOOLTIP, TrayCommand, TrayStatus, icon_rgba};

struct Item {
    tx: Sender<TrayCommand>,
    status: TrayStatus,
}

fn command(label: &str, command: TrayCommand) -> MenuItem<Item> {
    StandardItem {
        label: label.into(),
        activate: Box::new(move |item: &mut Item, _xdg_token| {
            let _ = item.tx.send(command);
        }),
        ..Default::default()
    }
    .into()
}

fn presets(label: &str, make: fn(Option<u32>) -> TrayCommand) -> MenuItem<Item> {
    Submenu {
        label: label.into(),
        submenu: LIMIT_PRESETS
            .iter()
            .map(|&(name, bps)| command(name, make(bps)))
            .collect(),
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "rusttorrent".into()
    }

    fn title(&self) -> String {
        TOOLTIP.into()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.status.tooltip(),
            ..Default::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        let (rgba, size) = icon_rgba();
        // StatusNotifierItem wants ARGB32 in network byte order.
        let (pixels, _) = rgba.as_chunks::<4>();
        let data = pixels
            .iter()
            .flat_map(|&[r, g, b, a]| [a, r, g, b])
            .collect();
        vec![Icon {
            width: size as i32,
            height: size as i32,
            data,
        }]
    }

    fn activate(&mut self, _x: i32, _y: i32, _xdg_token: Option<String>) {
        let _ = self.tx.send(TrayCommand::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            command("Show/Hide", TrayCommand::ToggleWindow),
            MenuItem::Separator,
            command("Add torrent file…", TrayCommand::AddFile),
            command("Add magnet…", TrayCommand::AddMagnet),
            MenuItem::Separator,
            command("Pause all", TrayCommand::PauseAll),
            command("Resume all", TrayCommand::ResumeAll),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Alternative speed limits".into(),
                checked: self.status.alt_enabled,
                activate: Box::new(|item: &mut Self, _xdg_token| {
                    let _ = item.tx.send(TrayCommand::ToggleAltSpeed);
                }),
                ..Default::default()
            }
            .into(),
            presets("Download limit", TrayCommand::DownloadLimit),
            presets("Upload limit", TrayCommand::UploadLimit),
            MenuItem::Separator,
            command("Quit", TrayCommand::Quit),
        ]
    }
}

pub struct LinuxTray {
    rx: Receiver<TrayCommand>,
    handle: Handle<Item>,
    status: TrayStatus,
}

impl LinuxTray {
    pub fn spawn() -> Option<Self> {
        let (tx, rx) = channel();
        let status = TrayStatus::default();
        let handle = Item {
            tx,
            status: status.clone(),
        }
        .spawn()
        .ok()?;
        Some(Self { rx, handle, status })
    }

    pub fn set_status(&mut self, status: TrayStatus) {
        if self.status == status {
            return;
        }
        self.status = status.clone();
        self.handle.update(move |item| item.status = status);
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        self.rx.try_recv().ok()
    }
}
