//! Building and spawning the `rtbit` command lines.

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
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

    /// `--log-file <logs>/rtbit.log --http-api-listen-addr <bind>:<port> [extra]
    /// server start --persistence-location <data>/session <downloads>`.
    pub fn server_args(&self, port: u16) -> Vec<OsString> {
        let listen = std::net::SocketAddr::new(self.bind_ip, port).to_string();
        let mut args: Vec<OsString> = vec![
            "--log-file".into(),
            self.paths.log_file().into(),
            "--http-api-listen-addr".into(),
            listen.into(),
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

    /// Start the daemon on `port`. Output goes to the log file, not to pipes nobody reads.
    pub fn spawn(&self, port: u16) -> std::io::Result<SpawnedDaemon> {
        self.paths.create_all()?;
        let child = self
            .base_command()
            .args(self.server_args(port))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        #[cfg(windows)]
        let job = windows_job::assign(&child, self.kill_with_app);
        Ok(SpawnedDaemon {
            child,
            #[cfg(windows)]
            _job: job,
        })
    }
}

/// A daemon this app started.
#[derive(Debug)]
pub struct SpawnedDaemon {
    pub child: Child,
    #[cfg(windows)]
    _job: Option<windows_job::Job>,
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
    use super::Launcher;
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
}
