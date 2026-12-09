//! Per-user directories for the managed daemon.

use std::path::{Path, PathBuf};

use directories::{BaseDirs, UserDirs};

/// The app's folder name under the per-user base directories.
#[cfg(windows)]
const APP_DIR: &str = "rustTorrent";
#[cfg(not(windows))]
const APP_DIR: &str = "rusttorrent";

/// Where the managed daemon keeps its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonPaths {
    /// App settings (`local-daemon.json`). `%APPDATA%\rustTorrent`, `$XDG_CONFIG_HOME/rusttorrent`.
    pub config_dir: PathBuf,
    /// Session state. `%APPDATA%\rustTorrent`, `$XDG_DATA_HOME/rusttorrent`.
    pub data_dir: PathBuf,
    /// `rtbit.log`. `%LOCALAPPDATA%\rustTorrent\logs`, `$XDG_STATE_HOME/rusttorrent`.
    pub log_dir: PathBuf,
    /// Default download folder: the user's Downloads.
    pub downloads: PathBuf,
}

impl DaemonPaths {
    /// The directories for the signed-in user. `None` when no home directory is known.
    pub fn for_current_user() -> Option<Self> {
        let base = BaseDirs::new()?;
        let downloads = UserDirs::new()
            .and_then(|user| user.download_dir().map(Path::to_path_buf))
            .unwrap_or_else(|| base.home_dir().join("Downloads"));
        Some(Self::from_base(&base, downloads))
    }

    #[cfg(windows)]
    fn from_base(base: &BaseDirs, downloads: PathBuf) -> Self {
        let roaming = base.config_dir().join(APP_DIR);
        Self {
            config_dir: roaming.clone(),
            data_dir: roaming,
            log_dir: base.data_local_dir().join(APP_DIR).join("logs"),
            downloads,
        }
    }

    #[cfg(not(windows))]
    fn from_base(base: &BaseDirs, downloads: PathBuf) -> Self {
        let state = base
            .state_dir()
            .unwrap_or_else(|| base.data_local_dir())
            .join(APP_DIR);
        Self {
            config_dir: base.config_dir().join(APP_DIR),
            data_dir: base.data_dir().join(APP_DIR),
            log_dir: state,
            downloads,
        }
    }

    /// Every path under one root. Tests use it to stay out of the real user directories.
    pub fn under(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("logs"),
            downloads: root.join("downloads"),
        }
    }

    /// The daemon's persistence folder, which is also its run dir (`rtbit.lock`, `daemon.json`).
    pub fn run_dir(&self) -> PathBuf {
        self.data_dir.join("session")
    }

    /// The daemon's log file.
    pub fn log_file(&self) -> PathBuf {
        self.log_dir.join("rtbit.log")
    }

    /// The app's own settings for the managed daemon (its port).
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("local-daemon.json")
    }

    /// Create every directory the daemon writes to.
    pub fn create_all(&self) -> std::io::Result<()> {
        for dir in [
            &self.config_dir,
            &self.run_dir(),
            &self.log_dir,
            &self.downloads,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::DaemonPaths;
    use std::path::Path;

    #[test]
    fn derived_paths_sit_under_their_dirs() {
        let paths = DaemonPaths::under(Path::new("/r"));
        assert_eq!(paths.run_dir(), Path::new("/r/data/session"));
        assert_eq!(paths.log_file(), Path::new("/r/logs/rtbit.log"));
        assert_eq!(
            paths.settings_file(),
            Path::new("/r/config/local-daemon.json")
        );
    }
}
