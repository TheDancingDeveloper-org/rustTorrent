//! Single-instance lock and state file for `rtbit server start`.
//!
//! A managing app (the desktop shell) needs to know whether a daemon already runs on a data
//! directory and where its HTTP API listens. The server holds an exclusive OS lock on
//! `<run_dir>/rtbit.lock` for as long as it runs, and writes `<run_dir>/daemon.json` once the
//! HTTP API is bound. The lock is released by the OS when the process dies, so a lock that can be
//! taken means any `daemon.json` left behind is stale (its process is gone) and is replaced.

use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde_derive::{Deserialize, Serialize};

pub const LOCK_FILE: &str = "rtbit.lock";
pub const STATE_FILE: &str = "daemon.json";

/// Process exit code when another rtbit server already holds the run-dir lock.
pub const EXIT_ALREADY_RUNNING: i32 = 3;

/// The contents of `daemon.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonState {
    pub pid: u32,
    pub http_addr: SocketAddr,
    pub version: String,
    /// RFC 3339, UTC.
    pub started_at: String,
    /// This process's random id, also returned by `GET /healthz` in the
    /// `x-rtbit-instance` header. A managing app compares the two before it attaches, so a
    /// stale file never leads it to some other listener on the same port. Not a secret.
    pub instance_id: String,
}

/// Another server owns the run directory.
#[derive(Debug)]
pub struct AlreadyRunning {
    pub run_dir: PathBuf,
    /// The owner's state, when its `daemon.json` could be read.
    pub state: Option<DaemonState>,
}

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another rtbit server is already running on {}",
            self.run_dir.display()
        )?;
        if let Some(s) = &self.state {
            write!(f, " (pid {}, HTTP API on {})", s.pid, s.http_addr)?;
        }
        write!(f, "; stop it first or use a different persistence location")
    }
}

impl std::error::Error for AlreadyRunning {}

/// Holds the run-dir lock. Dropping it removes `daemon.json` and releases the lock.
#[derive(Debug)]
pub struct RunDirLock {
    // Kept open for the lock; the OS releases it when the handle closes or the process dies.
    _lock: File,
    run_dir: PathBuf,
    state_written: bool,
}

pub fn read_state(run_dir: &Path) -> Option<DaemonState> {
    let contents = std::fs::read(run_dir.join(STATE_FILE)).ok()?;
    serde_json::from_slice(&contents).ok()
}

impl RunDirLock {
    /// Takes the lock on `run_dir`, creating the directory if needed. Fails with
    /// [`AlreadyRunning`] (inside the `anyhow::Error`) when another process holds it.
    pub fn acquire(run_dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(run_dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(run_dir.join(LOCK_FILE))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(AlreadyRunning {
                    run_dir: run_dir.to_owned(),
                    state: read_state(run_dir),
                }
                .into());
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        // We own the directory now, so a state file left here belongs to a dead process.
        match std::fs::remove_file(run_dir.join(STATE_FILE)) {
            Ok(()) => tracing::info!(
                "removed a stale {STATE_FILE} in {} left by an earlier run",
                run_dir.display()
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(Self {
            _lock: lock,
            run_dir: run_dir.to_owned(),
            state_written: false,
        })
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    /// Writes `daemon.json` (through a temporary file, so readers never see half of it).
    pub fn write_state(&mut self, http_addr: SocketAddr) -> io::Result<DaemonState> {
        let state = DaemonState {
            pid: std::process::id(),
            http_addr,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            started_at: jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
            instance_id: librtbit::http_api::instance_id().to_owned(),
        };
        let json = serde_json::to_vec_pretty(&state).map_err(io::Error::other)?;
        let tmp = self.run_dir.join("daemon.json.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&json)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, self.run_dir.join(STATE_FILE))?;
        self.state_written = true;
        Ok(state)
    }
}

impl Drop for RunDirLock {
    fn drop(&mut self) {
        if self.state_written
            && let Err(e) = std::fs::remove_file(self.run_dir.join(STATE_FILE))
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!("could not remove {STATE_FILE}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr() -> SocketAddr {
        "127.0.0.1:3030".parse().unwrap()
    }

    /// `started_at` is RFC 3339 UTC to whole seconds (`2026-12-09T20:51:33Z`),
    /// as `humantime::format_rfc3339_seconds` wrote it.
    #[test]
    fn started_at_is_rfc3339_seconds_utc() {
        let temp = tempfile::tempdir().unwrap();
        let mut lock = RunDirLock::acquire(temp.path()).unwrap();
        let state = lock.write_state(addr()).unwrap();
        let s = state.started_at.as_bytes();
        assert_eq!(s.len(), 20, "{}", state.started_at);
        assert_eq!(
            (s[4], s[7], s[10], s[13], s[16], s[19]),
            (b'-', b'-', b'T', b':', b':', b'Z')
        );
        state.started_at.parse::<jiff::Timestamp>().unwrap();
    }

    #[test]
    fn second_lock_on_the_same_dir_is_refused_with_the_owners_state() {
        let temp = tempfile::tempdir().unwrap();
        let mut first = RunDirLock::acquire(temp.path()).unwrap();
        first.write_state(addr()).unwrap();

        let err = RunDirLock::acquire(temp.path()).unwrap_err();
        let running = err
            .downcast_ref::<AlreadyRunning>()
            .expect("AlreadyRunning");
        let state = running.state.as_ref().expect("owner state");
        assert_eq!(state.pid, std::process::id());
        assert_eq!(state.http_addr, addr());
        assert!(err.to_string().contains("already running"));
        // The refused attempt must not touch the owner's state file.
        assert!(temp.path().join(STATE_FILE).exists());
    }

    #[test]
    fn state_file_is_written_and_removed_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let mut lock = RunDirLock::acquire(temp.path()).unwrap();
        let written = lock.write_state(addr()).unwrap();
        assert_eq!(read_state(temp.path()), Some(written.clone()));
        assert_eq!(written.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(written.instance_id, librtbit::http_api::instance_id());
        assert_eq!(written.instance_id.len(), 32);
        drop(lock);
        assert!(!temp.path().join(STATE_FILE).exists());
        // The lock is free again.
        RunDirLock::acquire(temp.path()).unwrap();
    }

    #[test]
    fn stale_state_file_with_a_free_lock_is_taken_over() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(STATE_FILE),
            r#"{"pid":999999,"http_addr":"127.0.0.1:1","version":"0","started_at":"x","instance_id":"00"}"#,
        )
        .unwrap();
        std::fs::write(temp.path().join(LOCK_FILE), "").unwrap();
        let mut lock = RunDirLock::acquire(temp.path()).unwrap();
        assert!(read_state(temp.path()).is_none(), "stale state removed");
        lock.write_state(addr()).unwrap();
        assert_eq!(read_state(temp.path()).unwrap().pid, std::process::id());
    }
}
