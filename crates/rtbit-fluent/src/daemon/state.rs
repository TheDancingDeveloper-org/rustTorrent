//! Files shared with the daemon (`daemon.json`, `rtbit.lock`) and the app's own settings.

use std::fs::{File, TryLockError};
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::port::DEFAULT_PORT;

/// Written by `rtbit server start` in its run dir (WI-5410).
pub const STATE_FILE: &str = "daemon.json";
/// Held exclusively by a running `rtbit server start`.
pub const LOCK_FILE: &str = "rtbit.lock";

/// The contents of `daemon.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonState {
    pub pid: u32,
    pub http_addr: SocketAddr,
    pub version: String,
    pub started_at: String,
}

/// Read `daemon.json` from `run_dir`. `None` when it is missing or unreadable.
pub fn read_state(run_dir: &Path) -> Option<DaemonState> {
    let bytes = std::fs::read(run_dir.join(STATE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether a daemon holds the run-dir lock right now. The lock is released by the OS when the
/// daemon dies, so `false` means any `daemon.json` left behind is stale.
pub fn lock_is_held(run_dir: &Path) -> bool {
    let Ok(file) = File::open(run_dir.join(LOCK_FILE)) else {
        return false;
    };
    match file.try_lock() {
        // Taken: nobody else holds it. Dropping `file` releases it at once.
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// The app's settings for the managed daemon, in `local-daemon.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalDaemonSettings {
    /// The HTTP API port. Moves on when something else holds the old one.
    pub port: u16,
}

impl Default for LocalDaemonSettings {
    fn default() -> Self {
        Self { port: DEFAULT_PORT }
    }
}

impl LocalDaemonSettings {
    /// Load the settings, or the defaults when the file is missing or unreadable.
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

#[cfg(test)]
mod tests {
    use super::{LOCK_FILE, LocalDaemonSettings, STATE_FILE, lock_is_held, read_state};
    use std::fs::File;

    #[test]
    fn reads_daemon_json() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_state(dir.path()), None);
        std::fs::write(
            dir.path().join(STATE_FILE),
            r#"{"pid":7,"http_addr":"127.0.0.1:3030","version":"0.2.0","started_at":"x"}"#,
        )
        .unwrap();
        let state = read_state(dir.path()).unwrap();
        assert_eq!(state.pid, 7);
        assert_eq!(state.http_addr.port(), 3030);
    }

    #[test]
    fn lock_probe_sees_a_holder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!lock_is_held(dir.path()), "no lock file");
        let holder = File::create(dir.path().join(LOCK_FILE)).unwrap();
        assert!(!lock_is_held(dir.path()), "file but no lock");
        holder.lock().unwrap();
        assert!(lock_is_held(dir.path()));
        drop(holder);
        assert!(!lock_is_held(dir.path()), "released on close");
    }

    #[test]
    fn settings_round_trip_with_default_port() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c").join("local-daemon.json");
        assert_eq!(LocalDaemonSettings::load(&path).port, 3030);
        LocalDaemonSettings { port: 3031 }.save(&path).unwrap();
        assert_eq!(LocalDaemonSettings::load(&path).port, 3031);
    }
}
