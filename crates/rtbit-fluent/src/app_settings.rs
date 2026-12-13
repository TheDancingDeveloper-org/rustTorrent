//! The desktop app's own settings (WI-5412): local or remote mode, tray, start at login and
//! Web UI access. Kept in `app.json` beside the managed daemon's `local-daemon.json`.
//!
//! The Web UI port is not here: the supervisor keeps it in `local-daemon.json`, because it can
//! move the daemon to another port when the saved one is taken.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::daemon::DaemonPaths;

/// The settings file name, in the app's config directory.
pub const FILE_NAME: &str = "app.json";

/// What the app remembers between launches. Unknown or missing fields take their defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// `true` while the user connects to a remote daemon (Settings > Advanced) instead of the
    /// managed local one.
    pub remote_mode: bool,
    /// Closing the window keeps the app and the daemon running in the tray.
    pub close_to_tray: bool,
    /// The first-close hint ("still running in the tray") has been shown.
    pub tray_hint_shown: bool,
    /// Start rustTorrent, in the tray, when the user signs in to the OS.
    pub start_at_login: bool,
    /// The Web UI is reachable from other devices (bind 0.0.0.0 instead of 127.0.0.1).
    pub remote_access: bool,
    /// The user has set an admin password of their own. The generated one lives only in the
    /// keychain, so remote access needs this first.
    pub password_set: bool,
    /// Open `.torrent` files and magnet links with rustTorrent (WI-5542).
    pub associate_torrents: bool,
    /// Ask before quitting while torrents are downloading (WI-5547).
    pub confirm_quit_active: bool,
    /// OS notification when a download finishes (WI-5547).
    pub notify_completed: bool,
    /// OS notification when a torrent goes into the error state.
    pub notify_errors: bool,
    /// OS notification when a torrent appears that this app did not add (RSS, Web UI).
    pub notify_added: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            remote_mode: false,
            close_to_tray: true,
            tray_hint_shown: false,
            start_at_login: false,
            remote_access: false,
            password_set: false,
            associate_torrents: false,
            confirm_quit_active: false,
            notify_completed: true,
            notify_errors: true,
            notify_added: false,
        }
    }
}

impl AppSettings {
    /// `<config>/app.json` for the signed-in user, or `None` without a home directory.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        DaemonPaths::for_current_user().map(|paths| paths.config_dir.join(FILE_NAME))
    }

    /// Load the settings, or the defaults when the file is missing or unreadable.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }
}

/// Where the settings live and what they are now. `path` is `None` in tests that keep nothing.
#[derive(Clone, Debug, Default)]
pub struct SettingsStore {
    pub path: Option<PathBuf>,
    pub settings: AppSettings,
}

impl gpui::Global for SettingsStore {}

impl SettingsStore {
    /// Load from `path`, or keep the defaults in memory only when there is none.
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let settings = path.as_deref().map(AppSettings::load).unwrap_or_default();
        Self { path, settings }
    }

    /// Change the settings and write them out. A write error keeps the change in memory.
    pub fn update(&mut self, change: impl FnOnce(&mut AppSettings)) {
        change(&mut self.settings);
        if let Some(path) = &self.path {
            let _ = self.settings.save(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_tray_on_and_everything_else_off() {
        let settings = AppSettings::default();
        assert!(settings.close_to_tray);
        assert!(!settings.remote_mode);
        assert!(!settings.start_at_login);
        assert!(!settings.remote_access);
        assert!(!settings.password_set);
    }

    #[test]
    fn round_trips_and_missing_fields_take_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(FILE_NAME);
        assert_eq!(AppSettings::load(&path), AppSettings::default());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"{"remote_mode":true}"#).unwrap();
        let loaded = AppSettings::load(&path);
        assert!(loaded.remote_mode);
        assert!(loaded.close_to_tray);

        let mut store = SettingsStore::open(Some(path.clone()));
        store.update(|s| s.remote_access = true);
        assert!(AppSettings::load(&path).remote_access);
    }
}
