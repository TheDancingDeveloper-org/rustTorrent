//! Files shared with the daemon (`daemon.json`) and the app's own settings. The app never takes
//! the daemon's `rtbit.lock`, not even to probe it: a probe would make a concurrent
//! `rtbit server start` exit 3 (WI-5424).

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::port::DEFAULT_PORT;

/// Written by `rtbit server start` in its run dir (WI-5410).
pub const STATE_FILE: &str = "daemon.json";

/// The contents of `daemon.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonState {
    pub pid: u32,
    pub http_addr: SocketAddr,
    pub version: String,
    pub started_at: String,
    /// The daemon's random instance id, also returned by its `/healthz` (WI-5424). Missing from
    /// an older rtbit's file, which then never counts as ours.
    #[serde(default)]
    pub instance_id: String,
}

/// Read `daemon.json` from `run_dir`. `None` when it is missing or unreadable.
pub fn read_state(run_dir: &Path) -> Option<DaemonState> {
    let bytes = std::fs::read(run_dir.join(STATE_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether process `pid` exists. Part of the identity check before the app attaches to a daemon
/// named in `daemon.json`; the instance id is the real check, this rules out a file whose process
/// is plainly gone. Where the platform gives no cheap answer it says yes, and the instance id
/// alone decides.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(windows)]
    {
        windows_pid_alive(pid)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        true
    }
}

#[cfg(windows)]
fn windows_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess takes plain values and returns a handle or null. The handle is only
    // used for GetExitCodeProcess, with a valid out pointer, and closed exactly once.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // Gone, or another user's process we may not open: either way not one to attach to.
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

/// `pid` runs the executable `exe`. Unreadable (gone, or another user's process) is `false`.
/// An executable replaced on disk while it runs (an upgrade) still counts as `exe`. Platforms
/// with no lookup here (macOS) answer `true`; the other checks still apply.
pub fn pid_runs(pid: u32, exe: &Path) -> bool {
    #[cfg(any(target_os = "linux", windows))]
    {
        pid_exe(pid).is_some_and(|running| same_file_path(&running, exe))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (pid, exe);
        true
    }
}

#[cfg(target_os = "linux")]
fn pid_exe(pid: u32) -> Option<std::path::PathBuf> {
    let link = std::fs::read_link(Path::new("/proc").join(pid.to_string()).join("exe")).ok()?;
    // An executable replaced or removed while running reads back as "<path> (deleted)".
    let text = link.to_str()?;
    Some(text.strip_suffix(" (deleted)").unwrap_or(text).into())
}

#[cfg(windows)]
fn pid_exe(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is checked for null, used only for QueryFullProcessImageNameW with a
    // buffer of `len` u16s and a valid length pointer, and closed exactly once.
    let ok = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        ok != 0
    };
    ok.then(|| std::ffi::OsString::from_wide(&buf[..len as usize]).into())
}

/// Both name the same file: compared canonicalised where they resolve, as given otherwise
/// (case-insensitive on Windows).
#[cfg(any(target_os = "linux", windows))]
fn same_file_path(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    let (a, b) = (canon(a), canon(b));
    if cfg!(windows) {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    } else {
        a == b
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
    use super::{LocalDaemonSettings, STATE_FILE, pid_alive, read_state};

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
        assert_eq!(
            state.instance_id, "",
            "an older rtbit's file has no instance id"
        );
    }

    #[test]
    fn own_pid_is_alive_and_zero_is_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn exited_child_pid_is_not_alive() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        // Reaped; the pid could be reused, but not this quickly in practice.
        assert!(!pid_alive(pid));
    }

    #[test]
    fn settings_round_trip_with_default_port() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c").join("local-daemon.json");
        assert_eq!(LocalDaemonSettings::load(&path).port, 3030);
        LocalDaemonSettings { port: 3031 }.save(&path).unwrap();
        assert_eq!(LocalDaemonSettings::load(&path).port, 3031);
    }

    /// WI-5443 item 2: the pid's executable is compared with the launcher's rtbit, and an
    /// executable replaced on disk while it runs (an upgrade) still matches its path.
    #[cfg(target_os = "linux")]
    #[test]
    fn pid_runs_compares_the_executable_path() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("rtbit");
        std::fs::copy("/bin/sleep", &exe).unwrap();
        let mut child = std::process::Command::new(&exe).arg("30").spawn().unwrap();
        let pid = child.id();
        assert!(super::pid_runs(pid, &exe));
        assert!(!super::pid_runs(pid, std::path::Path::new("/bin/sleep")));
        std::fs::remove_file(&exe).unwrap();
        assert!(super::pid_runs(pid, &exe), "deleted while running");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!super::pid_runs(pid, &exe), "gone");
    }
}
