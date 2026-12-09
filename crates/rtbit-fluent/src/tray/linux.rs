//! Linux tray via `ksni` (StatusNotifierItem). The D-Bus service runs on ksni's own thread;
//! menu clicks are sent over a channel the UI polls.

use std::sync::mpsc::{Receiver, Sender, channel};

use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem};

use super::{TOOLTIP, TrayCommand, icon_rgba};

struct Item {
    tx: Sender<TrayCommand>,
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "rusttorrent".into()
    }

    fn title(&self) -> String {
        TOOLTIP.into()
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

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::Show);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Show".into(),
                activate: Box::new(|item: &mut Self| {
                    let _ = item.tx.send(TrayCommand::Show);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|item: &mut Self| {
                    let _ = item.tx.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct LinuxTray {
    rx: Receiver<TrayCommand>,
    _handle: Handle<Item>,
}

impl LinuxTray {
    pub fn spawn() -> Option<Self> {
        let (tx, rx) = channel();
        let handle = Item { tx }.spawn().ok()?;
        Some(Self {
            rx,
            _handle: handle,
        })
    }

    pub fn poll(&self) -> Option<TrayCommand> {
        self.rx.try_recv().ok()
    }
}
