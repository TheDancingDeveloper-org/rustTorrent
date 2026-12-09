//! Building and spawning the `rtbit` command lines.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::paths::DaemonPaths;

/// How the app runs `rtbit`. Nothing here is secret: the password only ever goes to stdin.
#[derive(Clone, Debug)]
pub struct Launcher {
    /// The `rtbit` binary.
    pub rtbit: PathBuf,
    pub paths: DaemonPaths,
    /// HTTP API bind address: loopback unless Web UI access is on (WI-5412).
    pub bind_ip: IpAddr,
    /// Extra global options placed before `server start` (tests disable DHT and friends).
    pub extra_args: Vec<OsString>,
    /// Extra environment for the child. Never a secret. Tests point HOME/XDG into a temp dir.
    pub env: Vec<(OsString, OsString)>,
    /// How long a graceful stop may take before the app kills the daemon. rtbit's default.
    pub shutdown_timeout: Duration,
    /// Windows: put the daemon in a Job Object that kills it when the app exits. Off while the
    /// tray keeps the daemon running after the window closes.
    pub kill_with_app: bool,
}

impl Launcher {
    pub fn new(rtbit: PathBuf, paths: DaemonPaths) -> Self {
        Self {
            rtbit,
            paths,
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            extra_args: Vec::new(),
            env: Vec::new(),
            shutdown_timeout: Duration::from_secs(20),
            kill_with_app: false,
        }
    }

    /// `--log-file <logs>/rtbit.log --http-api-listen-addr <bind>:<port>
    /// --dht-persistence-filename <data>/dht/dht.json [extra]
    /// server start --persistence-location <data>/session <downloads>`.
    pub fn server_args(&self, port: u16) -> Vec<OsString> {
        let listen = std::net::SocketAddr::new(self.bind_ip, port).to_string();
        let mut args: Vec<OsString> = vec![
            "--log-file".into(),
            self.paths.log_file().into(),
            "--http-api-listen-addr".into(),
            listen.into(),
            // Explicit, so the daemon never depends on the platform cache-dir lookup.
            "--dht-persistence-filename".into(),
            self.paths.data_dir.join("dht").join("dht.json").into(),
        ];
        args.extend(self.extra_args.iter().cloned());
        args.extend([
            "server".into(),
            "start".into(),
            "--persistence-location".into(),
            self.paths.run_dir().into(),
            self.paths.downloads.clone().into(),
        ]);
        args
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.rtbit);
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// `rtbit auth provision -u <username>`; the caller pipes the password to stdin.
    pub fn provision_command(&self, username: &str) -> Command {
        let mut cmd = self.base_command();
        cmd.args(["auth", "provision", "-u", username]);
        cmd
    }

    /// `rtbit auth reset-password -u <username>`; the caller pipes the password to stdin.
    /// A running daemon reads credentials at start, so run it while the daemon is stopped.
    pub fn reset_password_command(&self, username: &str) -> Command {
        let mut cmd = self.base_command();
        cmd.args(["auth", "reset-password", "-u", username]);
        cmd
    }

    /// Start the daemon on `port`. Its log goes to the log file; stderr is drained into a
    /// short tail so a start failure can say why (rtbit never prints the password).
    pub fn spawn(&self, port: u16) -> std::io::Result<SpawnedDaemon> {
        self.paths.create_all()?;
        let mut child = self
            .base_command()
            .args(self.server_args(port))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr = StderrTail::drain(child.stderr.take());
        #[cfg(windows)]
        let job = windows_job::assign(&child, self.kill_with_app);
        Ok(SpawnedDaemon {
            child,
            stderr,
            #[cfg(windows)]
            _job: job,
        })
    }
}

/// A daemon this app started.
#[derive(Debug)]
pub struct SpawnedDaemon {
    pub child: Child,
    /// The last bytes the daemon wrote to stderr.
    pub stderr: StderrTail,
    #[cfg(windows)]
    _job: Option<windows_job::Job>,
}

/// How much of a child's stderr is kept.
const STDERR_TAIL_BYTES: usize = 2048;

/// What `rtbit` prints before its first-time setup token when it serves without credentials
/// (`librtbit` `http_api`). Lines holding it never enter the tail: the tail reaches the UI's
/// Failed reason and CI output.
const SETUP_TOKEN_PREFIX: &[u8] = b"rtbit first-time setup token:";

/// The last [`STDERR_TAIL_BYTES`] a child wrote to stderr, filled by a background thread that
/// keeps the pipe drained so the child never blocks on it. Lines carrying the setup token
/// ([`SETUP_TOKEN_PREFIX`]) are dropped.
#[derive(Clone, Debug, Default)]
pub struct StderrTail(Arc<TailInner>);

#[derive(Debug, Default)]
struct TailInner {
    bytes: Mutex<Lines>,
    /// Set once the pipe is at end of file.
    closed: std::sync::atomic::AtomicBool,
}

/// The kept bytes, and the line still being written.
#[derive(Debug, Default)]
struct Lines {
    kept: VecDeque<u8>,
    /// The current line, held back until it ends so a setup-token line can be dropped whole.
    pending: Vec<u8>,
}

fn holds_setup_token(line: &[u8]) -> bool {
    line.windows(SETUP_TOKEN_PREFIX.len())
        .any(|w| w == SETUP_TOKEN_PREFIX)
}

impl Lines {
    fn keep(&mut self, bytes: &[u8]) {
        self.kept.extend(bytes);
        let excess = self.kept.len().saturating_sub(STDERR_TAIL_BYTES);
        self.kept.drain(..excess);
    }

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.pending.push(byte);
            if byte == b'\n' {
                let line = std::mem::take(&mut self.pending);
                if !holds_setup_token(&line) {
                    self.keep(&line);
                }
            }
        }
        // A line that never ends: keep its start (a token line is never this long), but hold
        // back enough to still recognise the prefix if it straddles the cut.
        if self.pending.len() > STDERR_TAIL_BYTES && !holds_setup_token(&self.pending) {
            let cut = self.pending.len() - SETUP_TOKEN_PREFIX.len();
            let head: Vec<u8> = self.pending.drain(..cut).collect();
            self.keep(&head);
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let (a, b) = self.kept.as_slices();
        let mut all = [a, b].concat();
        if !holds_setup_token(&self.pending) {
            all.extend_from_slice(&self.pending);
        }
        let excess = all.len().saturating_sub(STDERR_TAIL_BYTES);
        all.drain(..excess);
        all
    }
}

impl StderrTail {
    /// Read `stderr` to its end on a new thread. `None` gives an empty tail.
    pub fn drain(stderr: Option<ChildStderr>) -> Self {
        let tail = Self::default();
        if let Some(stderr) = stderr {
            let sink = tail.clone();
            let _ = std::thread::Builder::new()
                .name("rtbit-stderr".into())
                .spawn(move || sink.fill(stderr));
        }
        tail
    }

    /// Read `reader` to its end, keeping the last bytes.
    pub fn fill(&self, mut reader: impl Read) {
        let mut buf = [0u8; 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => self.push(&buf[..n]),
            }
        }
        self.0
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Wait up to `timeout` for the pipe to close, so a child that just exited has its last
    /// words in the tail.
    pub fn settle(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while !self.0.closed.load(std::sync::atomic::Ordering::Acquire)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn push(&self, bytes: &[u8]) {
        self.0
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(bytes);
    }

    /// The tail as trimmed text, `None` when the child wrote nothing.
    pub fn text(&self) -> Option<String> {
        let bytes = self
            .0
            .bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bytes();
        let text = String::from_utf8_lossy(&bytes).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// `reason` with the tail appended, for a Failed status.
    pub fn explain(&self, reason: String) -> String {
        match self.text() {
            Some(text) => format!("{reason}; stderr: {text}"),
            None => reason,
        }
    }
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// A Job Object handle. With kill-on-close, closing it (the app exiting) ends the daemon;
    /// without, the job only groups the process and the daemon outlives the app.
    #[derive(Debug)]
    pub struct Job(HANDLE);

    // SAFETY: a job handle is a kernel handle usable from any thread.
    unsafe impl Send for Job {}

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle came from CreateJobObjectW and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Put `child` in a new job. A failure leaves the daemon running outside any job.
    pub fn assign(child: &Child, kill_on_close: bool) -> Option<Job> {
        // SAFETY: null attributes and name create an anonymous job.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let job = Job(handle);
        if kill_on_close {
            // SAFETY: zeroed is a valid JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` lives for the call and the size matches its type.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    u32::try_from(std::mem::size_of_val(&info)).ok()?,
                )
            };
            if ok == 0 {
                return None;
            }
        }
        // SAFETY: both handles are valid for the call.
        let ok = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        (ok != 0).then_some(job)
    }
}

#[cfg(test)]
mod tests {
    use super::{Launcher, STDERR_TAIL_BYTES, StderrTail};
    use crate::daemon::DaemonPaths;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    #[test]
    fn server_argv_matches_the_design() {
        let mut launcher =
            Launcher::new(PathBuf::from("rtbit"), DaemonPaths::under(Path::new("/r")));
        launcher.extra_args = vec!["--disable-dht".into()];
        let args: Vec<OsString> = launcher.server_args(3031);
        let expect: Vec<OsString> = [
            "--log-file",
            "/r/logs/rtbit.log",
            "--http-api-listen-addr",
            "127.0.0.1:3031",
            "--dht-persistence-filename",
            "/r/data/dht/dht.json",
            "--disable-dht",
            "server",
            "start",
            "--persistence-location",
            "/r/data/session",
            "/r/downloads",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expect);
    }

    #[test]
    fn provision_argv_has_no_password() {
        let launcher = Launcher::new(PathBuf::from("rtbit"), DaemonPaths::under(Path::new("/r")));
        let cmd = launcher.provision_command("admin");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["auth", "provision", "-u", "admin"]);
        assert_eq!(cmd.get_envs().count(), 0);
    }

    #[test]
    fn stderr_tail_keeps_the_last_bytes() {
        let tail = StderrTail::default();
        assert_eq!(tail.text(), None);
        assert_eq!(tail.explain("boom".into()), "boom");
        let mut input = vec![b'a'; STDERR_TAIL_BYTES * 3];
        input.extend_from_slice(b"rtbit: error: cannot bind\n");
        tail.fill(input.as_slice());
        let text = tail.text().unwrap();
        assert!(text.len() <= STDERR_TAIL_BYTES);
        assert!(text.ends_with("rtbit: error: cannot bind"));
        assert!(
            tail.explain("exited".into())
                .starts_with("exited; stderr: aaa")
        );
    }

    #[test]
    fn stderr_tail_drops_the_setup_token_line() {
        let tail = StderrTail::default();
        let secret = "0123456789abcdef-secret";
        let input = format!(
            "starting\nrtbit first-time setup token: {secret}\n\
             Send it as \"setup_token\" to POST /auth/setup, or enter it on the setup page.\n\
             rtbit: error: cannot bind\n"
        );
        // Byte by byte, so the token line arrives split across reads.
        for byte in input.as_bytes() {
            tail.push(std::slice::from_ref(byte));
        }
        let text = tail.text().unwrap();
        assert!(!text.contains(secret), "{text}");
        assert!(!text.contains("setup token:"));
        assert!(text.starts_with("starting\n"));
        assert!(text.ends_with("rtbit: error: cannot bind"));

        // An unterminated token line (the child died mid-write) is dropped too.
        let tail = StderrTail::default();
        tail.fill(format!("ok\nrtbit first-time setup token: {secret}").as_bytes());
        assert_eq!(tail.text().as_deref(), Some("ok"));
    }

    #[cfg(unix)]
    #[test]
    fn spawned_stderr_is_drained_into_the_tail() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "echo oops >&2; exit 1"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let tail = StderrTail::drain(child.stderr.take());
        child.wait().unwrap();
        tail.settle(std::time::Duration::from_secs(5));
        assert_eq!(tail.text().as_deref(), Some("oops"));
    }
}
