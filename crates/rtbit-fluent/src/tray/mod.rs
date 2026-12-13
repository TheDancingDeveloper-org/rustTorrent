//! The system tray icon (WI-5412, WI-5547): Show/Hide, Add torrent file / magnet, Pause all /
//! Resume all, alternative speed limits, download and upload limit presets, and Quit. The
//! tooltip carries the current speeds.
//!
//! gpui has no tray API, so this module wraps a small crate per platform and exposes only
//! [`Tray::spawn`] and [`Tray::poll`]:
//! - Linux: `ksni` 0.3.8 (StatusNotifierItem over D-Bus, no GTK). Desktops without a tray host
//!   still accept it; the icon simply does not show.
//! - Windows: `tray-icon` 0.28.0 (Shell_NotifyIcon), created on the UI thread, whose message
//!   loop gpui already runs.
//!
//! Other platforms get no tray, and closing the window quits.
//!
//! The shell polls [`Tray::poll`] from a gpui timer; no tray callback touches gpui state.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

/// What the user picked in the tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// A click on the icon: bring the window back.
    Show,
    /// Show/Hide: bring the window back, or hide it to the tray when it is showing.
    ToggleWindow,
    /// Add torrent file…: the window's add dialog.
    AddFile,
    /// Add magnet…
    AddMagnet,
    PauseAll,
    ResumeAll,
    /// The alternative speed limits checkbox.
    ToggleAltSpeed,
    /// A download limit preset, bytes per second; `None` is unlimited.
    DownloadLimit(Option<u32>),
    /// An upload limit preset, bytes per second; `None` is unlimited.
    UploadLimit(Option<u32>),
    /// Quit: stop the engine gracefully and exit.
    Quit,
}

/// Tooltip and menu title.
pub const TOOLTIP: &str = "rustTorrent";

const MIB: u32 = 1024 * 1024;

/// The limit presets in the tray, for download and upload alike: label and bytes per second.
pub const LIMIT_PRESETS: [(&str, Option<u32>); 5] = [
    ("Unlimited", None),
    ("512 KiB/s", Some(512 * 1024)),
    ("1 MiB/s", Some(MIB)),
    ("5 MiB/s", Some(5 * MIB)),
    ("10 MiB/s", Some(10 * MIB)),
];

/// What the tray shows besides its fixed items: the speeds and the alt-speed checkbox.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayStatus {
    /// Formatted download speed, e.g. "1.2 MiB/s".
    pub download: String,
    pub upload: String,
    pub alt_enabled: bool,
}

impl TrayStatus {
    /// The tooltip: the app name, then the speeds once known.
    #[must_use]
    pub fn tooltip(&self) -> String {
        if self.download.is_empty() && self.upload.is_empty() {
            return TOOLTIP.to_owned();
        }
        format!("{TOOLTIP}\n↓ {}  ↑ {}", self.download, self.upload)
    }
}

/// A live tray icon. Dropping it removes the icon.
pub struct Tray {
    #[cfg(target_os = "linux")]
    inner: linux::LinuxTray,
    #[cfg(windows)]
    inner: windows::WindowsTray,
}

impl Tray {
    /// Put the icon in the tray. `None` when the platform has no tray or it could not be made.
    #[must_use]
    pub fn spawn() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            linux::LinuxTray::spawn().map(|inner| Self { inner })
        }
        #[cfg(windows)]
        {
            windows::WindowsTray::spawn().map(|inner| Self { inner })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            None
        }
    }

    /// Update the tooltip and the alt-speed checkbox. Cheap when nothing changed.
    pub fn set_status(&mut self, status: TrayStatus) {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.inner.set_status(status);
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = status;
        }
    }

    /// The next command, if the user picked one since the last call.
    #[must_use]
    pub fn poll(&self) -> Option<TrayCommand> {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.inner.poll()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            None
        }
    }
}

/// A 32×32 RGBA icon: a filled circle in the app's accent colour with a down arrow, drawn in
/// code so the tray needs no asset files.
#[must_use]
pub fn icon_rgba() -> (Vec<u8>, u32) {
    const SIZE: u32 = 32;
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    let centre = (SIZE as f32 - 1.0) / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (dx, dy) = (x as f32 - centre, y as f32 - centre);
            let inside = dx * dx + dy * dy <= centre * centre;
            // A down arrow: a stem, then a triangle.
            let stem = dx.abs() <= 2.0 && (-10.0..=2.0).contains(&dy);
            let head = (2.0..=10.0).contains(&dy) && dx.abs() <= 10.0 - dy;
            let rgba = match (inside, stem || head) {
                (true, true) => [255, 255, 255, 255],
                (true, false) => [0x0f, 0x6c, 0xbd, 255],
                (false, _) => [0, 0, 0, 0],
            };
            pixels.extend_from_slice(&rgba);
        }
    }
    (pixels, SIZE)
}

#[cfg(test)]
mod tests {
    use super::{TOOLTIP, TrayStatus, icon_rgba};

    #[test]
    fn tooltip_shows_speeds_once_known() {
        assert_eq!(TrayStatus::default().tooltip(), TOOLTIP);
        let status = TrayStatus {
            download: "1 MiB/s".into(),
            upload: "2 KiB/s".into(),
            alt_enabled: false,
        };
        assert_eq!(status.tooltip(), "rustTorrent\n↓ 1 MiB/s  ↑ 2 KiB/s");
    }

    #[test]
    fn icon_is_square_rgba_with_transparent_corners() {
        let (pixels, size) = icon_rgba();
        assert_eq!(pixels.len(), (size * size * 4) as usize);
        assert_eq!(&pixels[..4], &[0, 0, 0, 0]);
        let centre = ((size / 2) * size + size / 2) as usize * 4;
        assert_eq!(pixels[centre + 3], 255);
    }
}
