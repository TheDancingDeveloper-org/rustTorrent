//! The supervisor thread: attach or spawn, watch health, restart after crashes, stop on Quit.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtbit_ui_core::TokenStore;

use super::credentials::{
    ADMIN_USERNAME, AdminPassword, KEYCHAIN_KEY, ProvisionOutcome, ensure_provisioned,
};
use super::http;
use super::launch::{Launcher, SpawnedDaemon};
use super::locate::locate_rtbit;
use super::paths::DaemonPaths;
use super::port::{pick_port, port_is_free};
use super::restart::{CRASH_WINDOW, CrashTracker, MAX_CRASHES, RestartDecision};
use super::state::{DaemonState, LocalDaemonSettings, pid_alive, pid_runs, read_state};

/// `rtbit server start` exit code when another server holds the run-dir lock (WI-5410).
const EXIT_ALREADY_RUNNING: i32 = 3;
/// How often start-up and stop poll for progress.
const STEP: Duration = Duration::from_millis(100);

/// How the supervisor runs.
#[derive(Clone, Debug)]
pub struct SupervisorConfig {
    pub launcher: Launcher,
    /// The admin account to provision and sign in as.
    pub username: String,
    /// The OS keychain entry that holds the admin password. [`KEYCHAIN_KEY`] for the app; the
    /// self-test uses its own so it never touches a real install's entry.
    pub keychain_key: String,
    /// `/healthz` poll interval.
    pub health_interval: Duration,
    /// How long a daemon may take to answer `/healthz` after it starts.
    pub start_timeout: Duration,
    /// Failed `/healthz` polls in a row after which a daemon counts as crashed.
    pub unhealthy_limit: u32,
}

impl SupervisorConfig {
    pub fn new(launcher: Launcher) -> Self {
        Self {
            launcher,
            username: ADMIN_USERNAME.to_owned(),
            keychain_key: KEYCHAIN_KEY.to_owned(),
            health_interval: Duration::from_secs(2),
            start_timeout: Duration::from_secs(30),
            unhealthy_limit: 5,
        }
    }

    /// The installed `rtbit` and the signed-in user's directories. `None` when `rtbit` is not
    /// found or the user has no home directory.
    pub fn for_current_user() -> Option<Self> {
        Some(Self::new(Launcher::new(
            locate_rtbit()?,
            DaemonPaths::for_current_user()?,
        )))
    }
}

/// A running daemon the supervisor is connected to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningDaemon {
    /// The bound address from `daemon.json`.
    pub http_addr: SocketAddr,
    pub pid: u32,
    pub version: String,
    /// `true` when the daemon was already running (a standalone or earlier app instance's).
    pub attached: bool,
    /// Counts the supervisor's runs: a new run (a re-attach to the same address included)
    /// differs from the last, so the shell signs in again.
    pub run: u64,
}

impl RunningDaemon {
    /// The address to connect to: a wildcard bind is reached over loopback.
    pub fn connect_addr(&self) -> SocketAddr {
        connect_addr(self.http_addr)
    }

    /// The daemon origin for `rtbit_client::Client::new`.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.connect_addr())
    }
}

/// Runs [`is_our_daemon`] on the running daemon and checks that the sign-in URL it is given
/// points at that daemon; see [`DaemonSupervisor::identity_check`].
pub type IdentityCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The `host:port` of a sign-in URL such as `http://127.0.0.1:3030/`. `None` for anything that
/// is not `http://` to a literal socket address: such a URL never matches a daemon.
fn url_addr(url: &str) -> Option<SocketAddr> {
    let rest = url.trim().strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    authority.parse().ok()
}

/// The daemon serving `run_dir`, if one is up and is ours: see [`is_our_daemon`].
///
/// This never touches `rtbit.lock`. Probing the lock means briefly taking it, and a concurrent
/// `rtbit server start` that tried its own lock in that instant would exit 3 (WI-5424). A daemon
/// that holds the lock but is not healthy yet is not reported; spawning ours then exits 3, and
/// [`Worker::await_attach`] waits for the other one.
fn live_state(run_dir: &std::path::Path, rtbit: &std::path::Path) -> Option<DaemonState> {
    read_state(run_dir).filter(|state| is_our_daemon(state, rtbit))
}

/// The rtbit that wrote `state` is still running and is what answers on its address: the pid is
/// alive, runs the `rtbit` executable the app launches, and `/healthz` returns the instance id
/// from `daemon.json`.
///
/// A healthy reply alone is not enough. `daemon.json` stays behind when rtbit dies uncleanly
/// (crash, the Windows job-object kill, power loss), and whatever later listens on that port (a
/// user's own rtbit, any web server, another user's listener) would otherwise be taken for our
/// daemon and sent the admin password. Nothing that fails this check is ever signed in to or
/// asked to shut down. The id is an identity check, not a secret. The executable check is
/// defence in depth: a reused pid or a copied `daemon.json` does not point at our binary
/// ([`pid_runs`]).
fn is_our_daemon(state: &DaemonState, rtbit: &std::path::Path) -> bool {
    !state.instance_id.is_empty()
        && pid_alive(state.pid)
        && pid_runs(state.pid, rtbit)
        && http::healthz_instance(connect_addr(state.http_addr)).as_deref()
            == Some(state.instance_id.as_str())
}

/// What a sign-in identity check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    Ours,
    /// Positively not the daemon the supervisor runs: no instance id, a dead pid, another
    /// executable, or another id (or none) on the address.
    NotOurs,
    /// `/healthz` could not be asked (a timeout under load, a refused connection, a connection
    /// closed without a reply or before a complete HTTP head). No password
    /// goes out, but the run is left to the health poll's `unhealthy_limit`.
    Unknown,
}

/// [`is_our_daemon`], telling a failed probe apart from a positive mismatch.
fn identify(state: &DaemonState, rtbit: &std::path::Path) -> Identity {
    if state.instance_id.is_empty() || !pid_alive(state.pid) || !pid_runs(state.pid, rtbit) {
        return Identity::NotOurs;
    }
    match http::healthz_probe(connect_addr(state.http_addr)) {
        Ok(Some(id)) if id == state.instance_id => Identity::Ours,
        Ok(_) => Identity::NotOurs,
        Err(_) => Identity::Unknown,
    }
}

/// Why the daemon holding the run-dir lock could not be attached to. An rtbit from before
/// instance ids (WI-5424) writes no id, and one from before WI-5410 writes no `daemon.json`:
/// either is an older rtbit the app cannot manage, and the user has to stop it. A daemon with an
/// id whose pid runs another executable than the launcher's `rtbit` (another install, a reused
/// pid) is named as such (WI-5455).
fn not_attached_reason(state: Option<DaemonState>, rtbit: &std::path::Path) -> String {
    match state {
        Some(state) if state.instance_id.is_empty() && pid_alive(state.pid) => format!(
            "an older rtbit ({}, pid {}) is running; stop it, then start the engine again",
            state.version, state.pid
        ),
        Some(state) if pid_alive(state.pid) && !pid_runs(state.pid, rtbit) => format!(
            "another rtbit ({}, pid {}) is running from a different executable than {}; stop \
             it, then start the engine again",
            state.version,
            state.pid,
            rtbit.display()
        ),
        None => "another rtbit is running (probably an older version); stop it, then start the \
                 engine again"
            .into(),
        Some(_) => "the running daemon did not answer /healthz".into(),
    }
}

fn connect_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        _ => addr,
    }
}

/// How a stop ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopOutcome {
    /// The daemon exited after the shutdown request.
    Graceful,
    /// It did not exit within the shutdown timeout and was killed.
    Killed,
    /// It is still running: detached on purpose, or an attached daemon the app cannot kill.
    LeftRunning,
    /// No daemon was running.
    NotRunning,
}

/// What the shell shows for the local daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonStatus {
    /// Provisioning, then attaching or spawning.
    Starting,
    Running(RunningDaemon),
    /// The daemon exited unexpectedly; the next start is in `retry_in`.
    Restarting {
        crashes: usize,
        retry_in: Duration,
        reason: String,
    },
    /// Given up (too many crashes, no keychain, provisioning failed). Show the banner with
    /// "Open logs" pointing at `log_dir`.
    Failed {
        reason: String,
        log_dir: PathBuf,
    },
    /// An owned daemon exited cleanly (exit 0) without the app asking, e.g. shut down from the
    /// Web UI. Not restarted: the shell offers a Start button.
    StoppedOutside,
    /// Quit is in progress.
    Stopping,
    Stopped(StopOutcome),
}

/// One-off events the shell should tell the user about. Read them with
/// [`DaemonSupervisor::take_notices`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DaemonNotice {
    /// The saved port was taken by another program; the daemon moved and the new port is saved.
    PortChanged { from: u16, to: u16 },
    /// The daemon already had an admin account the app did not create (a standalone install).
    /// The app has no password for it: the user signs in with their own.
    ExistingCredentials,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Stop,
    Detach,
}

struct Inner {
    status: DaemonStatus,
    notices: Vec<DaemonNotice>,
    password: Option<AdminPassword>,
    request: Option<Request>,
    /// The daemon `Running` refers to; `None` in every other status.
    live: Option<DaemonState>,
    /// Runs so far; see [`RunningDaemon::run`].
    runs: u64,
    /// A sign-in's identity check failed: the monitor ends the run at once rather than after
    /// `unhealthy_limit` health polls.
    identity_failed: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// The executable a daemon of ours runs: the launcher's `rtbit`.
    rtbit: PathBuf,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn set_status(&self, status: DaemonStatus) {
        let mut inner = self.lock();
        inner.status = status;
        inner.live = None;
        inner.identity_failed = false;
        drop(inner);
        self.changed.notify_all();
    }

    fn notice(&self, notice: DaemonNotice) {
        self.lock().notices.push(notice);
        self.changed.notify_all();
    }

    /// Wait up to `timeout` for a stop or detach request.
    fn wait_request(&self, timeout: Duration) -> Option<Request> {
        let deadline = Instant::now() + timeout;
        let mut inner = self.lock();
        loop {
            if inner.request.is_some() || inner.identity_failed {
                return inner.request;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            inner = self
                .changed
                .wait_timeout(inner, left)
                .unwrap_or_else(|err| err.into_inner())
                .0;
        }
    }

    /// See [`DaemonSupervisor::identity_check`]. `url` is where the password is about to go: it
    /// must be the live daemon's address, so a sign-in aimed at a daemon the supervisor has
    /// since left (A, while B now runs) fails closed. That mismatch says nothing against the
    /// live daemon (B is ours and healthy), so it sends no password but leaves the run alone.
    fn check_identity(&self, url: &str) -> bool {
        let Some(state) = self.lock().live.clone() else {
            return false;
        };
        if url_addr(url) != Some(connect_addr(state.http_addr)) {
            return false;
        }
        match identify(&state, &self.rtbit) {
            Identity::Ours => return true,
            // Fail closed, but one transient probe failure does not end the run (on Windows,
            // ending an owned run kills the engine): repeated ones reach `unhealthy_limit`.
            Identity::Unknown => return false,
            Identity::NotOurs => {}
        }
        let mut inner = self.lock();
        if inner.live.as_ref() == Some(&state) {
            inner.live = None;
            inner.identity_failed = true;
        }
        drop(inner);
        self.changed.notify_all();
        false
    }

    fn set_running(&self, live: &Live) {
        let mut inner = self.lock();
        inner.runs += 1;
        inner.status = DaemonStatus::Running(running(live, inner.runs));
        inner.live = Some(live.state().clone());
        inner.identity_failed = false;
        drop(inner);
        self.changed.notify_all();
    }

    fn request(&self, request: Request) {
        self.lock().request.get_or_insert(request);
        self.changed.notify_all();
    }
}

/// Runs the managed daemon on a background thread. See the [module docs](super).
///
/// Dropping the supervisor detaches: the daemon keeps running (tray behaviour). Call
/// [`stop`](Self::stop) for Quit.
pub struct DaemonSupervisor {
    shared: Arc<Shared>,
    username: String,
    log_dir: PathBuf,
    thread: Option<JoinHandle<()>>,
}

impl DaemonSupervisor {
    /// Provision (first run), then attach or spawn, on a new thread. Returns at once; watch
    /// [`status`](Self::status) or [`wait_for`](Self::wait_for).
    pub fn start(config: SupervisorConfig, store: impl TokenStore) -> Self {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                status: DaemonStatus::Starting,
                notices: Vec::new(),
                password: None,
                request: None,
                live: None,
                identity_failed: false,
                runs: 0,
            }),
            changed: Condvar::new(),
            rtbit: config.launcher.rtbit.clone(),
        });
        let username = config.username.clone();
        let log_dir = config.launcher.paths.log_dir.clone();
        let worker = Worker {
            shared: Arc::clone(&shared),
            config,
        };
        let thread = std::thread::Builder::new()
            .name("rtbit-supervisor".into())
            .spawn(move || worker.run(&store))
            .ok();
        if thread.is_none() {
            shared.set_status(DaemonStatus::Failed {
                reason: "could not start the supervisor thread".into(),
                log_dir: log_dir.clone(),
            });
        }
        Self {
            shared,
            username,
            log_dir,
            thread,
        }
    }

    pub fn status(&self) -> DaemonStatus {
        self.shared.lock().status.clone()
    }

    /// The daemon origin while it runs.
    pub fn base_url(&self) -> Option<String> {
        match &self.shared.lock().status {
            DaemonStatus::Running(daemon) => Some(daemon.base_url()),
            _ => None,
        }
    }

    /// Username and password for the existing login path (`Client::login`). `None` until
    /// provisioning is done, or when the account was not made by the app
    /// ([`DaemonNotice::ExistingCredentials`]).
    pub fn credentials(&self) -> Option<(String, AdminPassword)> {
        let password = self.shared.lock().password.clone()?;
        Some((self.username.clone(), password))
    }

    /// A check to run right before the app signs in with [`credentials`](Self::credentials),
    /// given the URL the password will be sent to: `true` only while the running daemon still
    /// passes [`is_our_daemon`] and that URL's `host:port` is its address. The supervisor's
    /// health poll notices a dead attached daemon only after a few intervals; in that window a
    /// listener that took its port must not get the password. A failed check also ends the run at
    /// once (the supervisor restarts or re-attaches). It blocks on a loopback request: call it off
    /// the UI thread.
    pub fn identity_check(&self) -> IdentityCheck {
        let shared = Arc::clone(&self.shared);
        Arc::new(move |url: &str| shared.check_identity(url))
    }

    /// Use `password` from now on (sign-in, shutdown): the user signed in with it after the stored
    /// one was refused. Clears an [`DaemonNotice::ExistingCredentials`] state's missing password.
    pub fn set_password(&self, password: AdminPassword) {
        self.shared.lock().password = Some(password);
    }

    /// The folder holding `rtbit.log`, for the "Open logs" button.
    pub fn log_dir(&self) -> &std::path::Path {
        &self.log_dir
    }

    /// Notices since the last call.
    pub fn take_notices(&self) -> Vec<DaemonNotice> {
        std::mem::take(&mut self.shared.lock().notices)
    }

    /// Block until `pred` accepts the status, up to `timeout`. Returns the accepted status.
    /// For tests and the shell's background tasks; never call it on the UI thread.
    pub fn wait_for(
        &self,
        timeout: Duration,
        mut pred: impl FnMut(&DaemonStatus) -> bool,
    ) -> Option<DaemonStatus> {
        let deadline = Instant::now() + timeout;
        let mut inner = self.shared.lock();
        loop {
            if pred(&inner.status) {
                return Some(inner.status.clone());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            inner = self
                .shared
                .changed
                .wait_timeout(inner, left)
                .unwrap_or_else(|err| err.into_inner())
                .0;
        }
    }

    /// Quit: ask the daemon to shut down, wait up to the shutdown timeout, then kill it.
    /// Blocks until done.
    pub fn stop(mut self) -> StopOutcome {
        self.finish(Request::Stop)
    }

    /// Stop supervising and leave the daemon running.
    pub fn detach(mut self) {
        self.finish(Request::Detach);
    }

    fn finish(&mut self, request: Request) -> StopOutcome {
        self.shared.request(request);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        match self.status() {
            DaemonStatus::Stopped(outcome) => outcome,
            _ => StopOutcome::NotRunning,
        }
    }
}

impl Drop for DaemonSupervisor {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.finish(Request::Detach);
        }
    }
}

enum Live {
    Owned(SpawnedDaemon, DaemonState),
    Attached(DaemonState),
}

impl Live {
    fn state(&self) -> &DaemonState {
        match self {
            Self::Owned(_, state) | Self::Attached(state) => state,
        }
    }
}

enum Ended {
    Request(Request, Live),
    Crashed(String),
    /// An owned daemon exited 0 on its own: someone shut it down on purpose.
    ExitedCleanly,
}

struct Worker {
    shared: Arc<Shared>,
    config: SupervisorConfig,
}

impl Worker {
    fn run(self, store: &impl TokenStore) {
        let launcher = &self.config.launcher;
        let mut verify_login;
        match ensure_provisioned(
            store,
            launcher,
            &self.config.username,
            &self.config.keychain_key,
        ) {
            Ok(provisioned) => {
                if provisioned.password.is_none()
                    && provisioned.outcome == ProvisionOutcome::AlreadyProvisioned
                {
                    self.shared.notice(DaemonNotice::ExistingCredentials);
                }
                // A stored password the daemon already had credentials for: it may have been
                // changed since (`rtbit auth reset-password`), so check it once it is up.
                verify_login = provisioned.password.is_some()
                    && provisioned.outcome == ProvisionOutcome::AlreadyProvisioned;
                self.shared.lock().password = provisioned.password;
            }
            Err(reason) => return self.fail_and_wait(reason),
        }

        let mut crashes = CrashTracker::new();
        loop {
            if let Some(request) = self.shared.wait_request(Duration::ZERO) {
                return self.finish(request, None);
            }
            let reason = match self.bring_up() {
                Ok(live) => {
                    if verify_login {
                        verify_login = false;
                        self.check_stored_login(&live);
                    }
                    self.shared.set_running(&live);
                    match self.monitor(live) {
                        Ended::Request(request, live) => return self.finish(request, Some(live)),
                        Ended::Crashed(reason) => reason,
                        Ended::ExitedCleanly => return self.stopped_outside_and_wait(),
                    }
                }
                Err(reason) => reason,
            };
            match crashes.record(Instant::now()) {
                RestartDecision::GiveUp => {
                    return self.fail_and_wait(format!(
                        "rtbit stopped {MAX_CRASHES} times in {} minutes: {reason}",
                        CRASH_WINDOW.as_secs() / 60
                    ));
                }
                RestartDecision::Retry { crashes, delay } => {
                    self.shared.set_status(DaemonStatus::Restarting {
                        crashes,
                        retry_in: delay,
                        reason,
                    });
                    if let Some(request) = self.shared.wait_request(delay) {
                        return self.finish(request, None);
                    }
                }
            }
        }
    }

    /// The daemon was shut down outside the app: report it and wait for stop or detach.
    fn stopped_outside_and_wait(&self) {
        self.shared.set_status(DaemonStatus::StoppedOutside);
        let request = loop {
            if let Some(request) = self.shared.wait_request(Duration::from_secs(3600)) {
                break request;
            }
        };
        self.finish(request, None);
    }

    fn fail_and_wait(&self, reason: String) {
        self.shared.set_status(DaemonStatus::Failed {
            reason,
            log_dir: self.config.launcher.paths.log_dir.clone(),
        });
        let request = loop {
            if let Some(request) = self.shared.wait_request(Duration::from_secs(3600)) {
                break request;
            }
        };
        self.finish(request, None);
    }

    fn finish(&self, request: Request, live: Option<Live>) {
        let outcome = match (request, live) {
            (_, None) => StopOutcome::NotRunning,
            (Request::Detach, Some(_)) => StopOutcome::LeftRunning,
            (Request::Stop, Some(live)) => {
                self.shared.set_status(DaemonStatus::Stopping);
                self.graceful_stop(live)
            }
        };
        self.shared.set_status(DaemonStatus::Stopped(outcome));
    }

    /// Sign in once with the stored password. When the daemon refuses it, the app has no working
    /// password: drop it and tell the user to sign in themselves
    /// ([`DaemonNotice::ExistingCredentials`]). A daemon that cannot be asked keeps the password.
    fn check_stored_login(&self, live: &Live) {
        let Some(password) = self.shared.lock().password.clone() else {
            return;
        };
        if !is_our_daemon(live.state(), &self.shared.rtbit) {
            return;
        }
        let addr = connect_addr(live.state().http_addr);
        if let Ok(http::Login::Refused(_)) = http::login(addr, &self.config.username, &password) {
            self.shared.lock().password = None;
            self.shared.notice(DaemonNotice::ExistingCredentials);
        }
    }

    /// Attach to the daemon on our run dir, or start one.
    fn bring_up(&self) -> Result<Live, String> {
        let launcher = &self.config.launcher;
        let run_dir = launcher.paths.run_dir();
        if let Some(state) = live_state(&run_dir, &self.shared.rtbit) {
            return Ok(Live::Attached(state));
        }

        let settings_file = launcher.paths.settings_file();
        let mut settings = LocalDaemonSettings::load(&settings_file);
        let ip = launcher.bind_ip;
        let port = if port_is_free(ip, settings.port) {
            settings.port
        } else {
            let from = settings.port;
            let to = pick_port(from.saturating_add(1), |p| port_is_free(ip, p))
                .ok_or_else(|| format!("no free port near {from}"))?;
            settings.port = to;
            // The new port still works for this run if saving fails.
            let _ = settings.save(&settings_file);
            self.shared.notice(DaemonNotice::PortChanged { from, to });
            to
        };

        let mut spawned = launcher
            .spawn(port)
            .map_err(|err| format!("could not start {}: {err}", launcher.rtbit.display()))?;
        let pid = spawned.child.id();
        let deadline = Instant::now() + self.config.start_timeout;
        while Instant::now() < deadline {
            match spawned.child.try_wait() {
                Ok(Some(status)) if status.code() == Some(EXIT_ALREADY_RUNNING) => {
                    // Another daemon took the run dir between our probe and its start.
                    return self.await_attach().map(Live::Attached);
                }
                Ok(Some(status)) => {
                    spawned.stderr.settle(Duration::from_millis(500));
                    return Err(spawned
                        .stderr
                        .explain(format!("rtbit exited during start ({status})")));
                }
                Ok(None) | Err(_) => {}
            }
            if let Some(state) = read_state(&run_dir)
                && state.pid == pid
                && is_our_daemon(&state, &self.shared.rtbit)
            {
                return Ok(Live::Owned(spawned, state));
            }
            std::thread::sleep(STEP);
        }
        let _ = spawned.child.kill();
        let _ = spawned.child.wait();
        Err(spawned
            .stderr
            .explain("rtbit did not answer /healthz in time".into()))
    }

    /// Wait for the daemon holding the run-dir lock to publish a healthy `daemon.json`.
    fn await_attach(&self) -> Result<DaemonState, String> {
        let run_dir = self.config.launcher.paths.run_dir();
        let deadline = Instant::now() + self.config.start_timeout;
        while Instant::now() < deadline {
            if let Some(state) = live_state(&run_dir, &self.shared.rtbit) {
                return Ok(state);
            }
            std::thread::sleep(STEP);
        }
        Err(not_attached_reason(
            read_state(&run_dir),
            &self.shared.rtbit,
        ))
    }

    fn monitor(&self, mut live: Live) -> Ended {
        let run_dir = self.config.launcher.paths.run_dir();
        let mut unhealthy = 0;
        loop {
            if let Some(request) = self.shared.wait_request(self.config.health_interval) {
                return Ended::Request(request, live);
            }
            // Consume the flag: left set, it would wake every later `wait_request` at once.
            if std::mem::take(&mut self.shared.lock().identity_failed) {
                return Ended::Crashed("the daemon failed its identity check".into());
            }
            match &mut live {
                Live::Owned(spawned, _) => {
                    if let Ok(Some(status)) = spawned.child.try_wait() {
                        if status.success() {
                            return Ended::ExitedCleanly;
                        }
                        return Ended::Crashed(format!("rtbit exited ({status})"));
                    }
                }
                Live::Attached(state) => {
                    // Another daemon took the run dir (the old one exited and something
                    // started a new one): attach again rather than watch a stale address.
                    if read_state(&run_dir).is_some_and(|now| {
                        now.pid != state.pid || now.instance_id != state.instance_id
                    }) {
                        return Ended::Crashed("the attached daemon was replaced".into());
                    }
                }
            }
            if is_our_daemon(live.state(), &self.shared.rtbit) {
                unhealthy = 0;
                continue;
            }
            unhealthy += 1;
            if unhealthy >= self.config.unhealthy_limit {
                if let Live::Owned(spawned, _) = &mut live {
                    // A daemon shutting down on purpose (Web UI, a signal) stops answering
                    // while it saves its state. Give it the shutdown timeout to finish: a
                    // clean exit then is not a crash.
                    let grace = Instant::now()
                        + self.config.launcher.shutdown_timeout
                        + Duration::from_secs(2);
                    while Instant::now() < grace {
                        match spawned.child.try_wait() {
                            Ok(Some(status)) if status.success() => return Ended::ExitedCleanly,
                            Ok(Some(status)) => {
                                return Ended::Crashed(format!("rtbit exited ({status})"));
                            }
                            _ => std::thread::sleep(STEP),
                        }
                    }
                    let _ = spawned.child.kill();
                    let _ = spawned.child.wait();
                }
                return Ended::Crashed("rtbit stopped answering /healthz".into());
            }
        }
    }

    /// `POST /api/v2/app/shutdown`, wait up to the shutdown timeout, then kill.
    fn graceful_stop(&self, mut live: Live) -> StopOutcome {
        // Re-check right before sending the password: the daemon may have gone and something
        // else taken its port since the last health poll.
        let password = self
            .shared
            .lock()
            .password
            .clone()
            .filter(|_| is_our_daemon(live.state(), &self.shared.rtbit));
        let asked = password.is_some_and(|password| {
            http::shutdown(
                connect_addr(live.state().http_addr),
                &self.config.username,
                &password,
            )
            .is_ok()
        });
        if asked {
            // A little over rtbit's own watchdog, so its timeout fires first.
            let deadline =
                Instant::now() + self.config.launcher.shutdown_timeout + Duration::from_secs(2);
            while Instant::now() < deadline {
                let exited = match &mut live {
                    Live::Owned(spawned, _) => matches!(spawned.child.try_wait(), Ok(Some(_))),
                    Live::Attached(state) => !is_our_daemon(state, &self.shared.rtbit),
                };
                if exited {
                    return StopOutcome::Graceful;
                }
                std::thread::sleep(STEP);
            }
        }
        match &mut live {
            Live::Owned(spawned, _) => {
                let _ = spawned.child.kill();
                let _ = spawned.child.wait();
                StopOutcome::Killed
            }
            Live::Attached(_) => StopOutcome::LeftRunning,
        }
    }
}

fn running(live: &Live, run: u64) -> RunningDaemon {
    let state = live.state();
    RunningDaemon {
        http_addr: state.http_addr,
        pid: state.pid,
        version: state.version.clone(),
        attached: matches!(live, Live::Attached(_)),
        run,
    }
}

#[cfg(test)]
mod tests {
    use super::{Shared, SupervisorConfig, Worker, connect_addr, live_state};
    use crate::daemon::credentials::AdminPassword;
    use crate::daemon::launch::Launcher;
    use crate::daemon::paths::DaemonPaths;
    use crate::daemon::state::STATE_FILE;
    use std::fs::{File, TryLockError};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    /// Held by a running `rtbit server start`.
    const LOCK_FILE: &str = "rtbit.lock";

    const ID: &str = "0123456789abcdef0123456789abcdef";

    /// A loopback listener that answers every request with `200 OK`, like rtbit's `/healthz`,
    /// carrying `instance` in the instance-id header when given. Counts requests to the sign-in
    /// path, so a test can assert no credentials were sent.
    fn healthy_server_with(instance: Option<&str>) -> (std::net::SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let logins = Arc::new(AtomicUsize::new(0));
        let header = instance
            .map(|id| format!("x-rtbit-instance: {id}\r\n"))
            .unwrap_or_default();
        let counter = Arc::clone(&logins);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                if String::from_utf8_lossy(&buf[..n]).contains("/auth/login") {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\n{header}Content-Length: 2\r\nConnection: close\r\n\r\nok"
                    )
                    .as_bytes(),
                );
            }
        });
        (addr, logins)
    }

    /// An rtbit-like `/healthz` with instance id [`ID`].
    fn healthy_server() -> std::net::SocketAddr {
        healthy_server_with(Some(ID)).0
    }

    /// A pid that is certainly not running: a child that has exited and been reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    /// `daemon.json` naming this test process (alive) with instance id [`ID`].
    fn write_state(dir: &std::path::Path, addr: std::net::SocketAddr) {
        write_state_with(dir, addr, std::process::id(), ID);
    }

    fn write_state_with(dir: &std::path::Path, addr: std::net::SocketAddr, pid: u32, id: &str) {
        std::fs::write(
            dir.join(STATE_FILE),
            format!(
                r#"{{"pid":{pid},"http_addr":"{addr}","version":"0.2.0","started_at":"x","instance_id":"{id}"}}"#
            ),
        )
        .unwrap();
    }

    /// WI-5443 item 4: an older rtbit holding the lock is named as such, not as a daemon that
    /// "did not answer /healthz".
    #[test]
    fn an_older_rtbit_holding_the_lock_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let addr = healthy_server();
        write_state_with(dir.path(), addr, std::process::id(), "");
        let state = crate::daemon::state::read_state(dir.path());
        let reason = super::not_attached_reason(state, &me());
        assert!(reason.contains("older rtbit (0.2.0"), "{reason}");
        assert!(reason.contains("stop it"), "{reason}");
        let reason = super::not_attached_reason(None, &me());
        assert!(reason.contains("older version"), "{reason}");
        write_state_with(dir.path(), addr, std::process::id(), ID);
        let state = crate::daemon::state::read_state(dir.path());
        assert!(super::not_attached_reason(state, &me()).contains("/healthz"));
    }

    /// WI-5455 item c: a daemon with an instance id that runs another executable (rejected by
    /// the executable check) is named, not reported as not answering /healthz.
    #[test]
    fn a_daemon_running_another_executable_is_named() {
        let dir = tempfile::tempdir().unwrap();
        write_state_with(dir.path(), healthy_server(), std::process::id(), ID);
        let other = dir.path().join("rtbit");
        std::fs::write(&other, b"").unwrap();
        let state = crate::daemon::state::read_state(dir.path());
        let reason = super::not_attached_reason(state, &other);
        assert!(reason.contains("different executable"), "{reason}");
        assert!(!reason.contains("/healthz"), "{reason}");
    }

    /// The executable of this process, which plays the daemon in these tests.
    fn me() -> std::path::PathBuf {
        std::env::current_exe().unwrap()
    }

    /// WI-5443 item 2: the right pid, address and instance id are still not ours when the pid
    /// runs another executable than the launcher's rtbit (a reused pid, a copied daemon.json).
    #[test]
    fn a_daemon_running_another_executable_is_not_ours() {
        let dir = tempfile::tempdir().unwrap();
        write_state(dir.path(), healthy_server());
        assert!(live_state(dir.path(), &me()).is_some());
        let other = dir.path().join("rtbit");
        std::fs::write(&other, b"").unwrap();
        assert_eq!(live_state(dir.path(), &other), None, "another executable");
    }

    /// A worker whose rtbit binary does not exist, so any spawn fails at once, with a stored
    /// password ready to be (wrongly) sent.
    fn worker(home: &std::path::Path) -> Worker {
        let launcher = Launcher::new(
            home.join("no-such-rtbit"),
            DaemonPaths::under(&home.join("app")),
        );
        let mut config = SupervisorConfig::new(launcher);
        config.start_timeout = Duration::from_millis(500);
        Worker {
            shared: Arc::new(Shared {
                inner: Mutex::new(super::Inner {
                    status: super::DaemonStatus::Starting,
                    notices: Vec::new(),
                    password: Some(AdminPassword::generate()),
                    request: None,
                    live: None,
                    identity_failed: false,
                    runs: 0,
                }),
                changed: Condvar::new(),
                // The test process plays the attached daemon (its pid is in daemon.json).
                rtbit: me(),
            }),
            config,
        }
    }

    #[test]
    fn live_state_needs_a_healthy_daemon_json() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(live_state(dir.path(), &me()), None, "no daemon.json");
        let dead = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        write_state(dir.path(), dead);
        assert_eq!(live_state(dir.path(), &me()), None, "stale daemon.json");
        let addr = healthy_server();
        write_state(dir.path(), addr);
        assert_eq!(live_state(dir.path(), &me()).unwrap().http_addr, addr);
    }

    /// WI-5424 review: a stale daemon.json whose port is now served by something else must
    /// never be attached to, whatever that listener answers.
    #[test]
    fn a_stale_daemon_json_is_never_matched_to_a_foreign_listener() {
        let dir = tempfile::tempdir().unwrap();
        // Any web server: 200 for every path, no instance id.
        let (plain, _) = healthy_server_with(None);
        write_state(dir.path(), plain);
        assert_eq!(
            live_state(dir.path(), &me()),
            None,
            "200 without an instance id"
        );
        // Another rtbit (or a copycat): a different instance id.
        let (other, _) = healthy_server_with(Some("ffffffffffffffffffffffffffffffff"));
        write_state(dir.path(), other);
        assert_eq!(live_state(dir.path(), &me()), None, "another instance id");
        // The right id, but the pid in daemon.json is gone.
        let addr = healthy_server();
        write_state_with(dir.path(), addr, dead_pid(), ID);
        assert_eq!(live_state(dir.path(), &me()), None, "dead pid");
        // An older rtbit's file has no id at all.
        write_state_with(dir.path(), addr, std::process::id(), "");
        assert_eq!(
            live_state(dir.path(), &me()),
            None,
            "no instance id in daemon.json"
        );
    }

    /// The same, end to end through `bring_up`: the app does not attach, and never posts the
    /// stored password to the foreign listener.
    #[test]
    fn bring_up_does_not_attach_or_sign_in_to_a_foreign_listener() {
        let home = tempfile::tempdir().unwrap();
        let worker = worker(home.path());
        let run_dir = worker.config.launcher.paths.run_dir();
        std::fs::create_dir_all(&run_dir).unwrap();
        let (foreign, logins) = healthy_server_with(None);
        write_state_with(&run_dir, foreign, dead_pid(), ID);

        let err = match worker.bring_up() {
            Ok(_) => panic!("attached to a foreign listener"),
            Err(err) => err,
        };
        assert!(err.contains("could not start"), "{err}");
        assert_eq!(logins.load(Ordering::SeqCst), 0, "credentials were sent");
    }

    #[test]
    fn bring_up_attaches_when_the_instance_id_matches() {
        let home = tempfile::tempdir().unwrap();
        let worker = worker(home.path());
        let run_dir = worker.config.launcher.paths.run_dir();
        std::fs::create_dir_all(&run_dir).unwrap();
        let (addr, _) = healthy_server_with(Some(ID));
        write_state_with(&run_dir, addr, std::process::id(), ID);

        match worker.bring_up() {
            Ok(super::Live::Attached(state)) => assert_eq!(state.http_addr, addr),
            Ok(_) => panic!("expected to attach, not own"),
            Err(err) => panic!("did not attach: {err}"),
        }
    }

    /// WI-5443: a sign-in identity check that fails drops the running daemon at once: no
    /// password is handed out after it, and the monitor ends the run without waiting for
    /// `unhealthy_limit` health polls.
    #[test]
    fn a_failed_identity_check_ends_the_run() {
        let home = tempfile::tempdir().unwrap();
        let mut worker = worker(home.path());
        worker.config.health_interval = Duration::from_secs(1);
        worker.config.unhealthy_limit = u32::MAX;
        let (addr, logins) = healthy_server_with(Some(ID));
        let ours = super::DaemonState {
            pid: std::process::id(),
            http_addr: addr,
            version: "0.2.0".into(),
            started_at: "x".into(),
            instance_id: ID.into(),
        };
        worker
            .shared
            .set_running(&super::Live::Attached(ours.clone()));
        assert!(worker.shared.check_identity(&format!("http://{addr}")));

        // The listener now answers with another instance id: not ours any more.
        let other = super::DaemonState {
            instance_id: "ffffffffffffffffffffffffffffffff".into(),
            ..ours
        };
        worker
            .shared
            .set_running(&super::Live::Attached(other.clone()));
        assert!(!worker.shared.check_identity(&format!("http://{addr}")));
        assert!(worker.shared.lock().live.is_none());
        assert!(
            !worker.shared.check_identity(&format!("http://{addr}")),
            "stays failed until re-attached"
        );
        match worker.monitor(super::Live::Attached(other)) {
            super::Ended::Crashed(reason) => assert!(reason.contains("identity"), "{reason}"),
            _ => panic!("expected the run to end"),
        }
        assert_eq!(logins.load(Ordering::SeqCst), 0);
    }

    /// WI-5455 item a: the check compares the sign-in URL with the live daemon's address. A
    /// sign-in still aimed at another address (the daemon moved within one UI poll) fails
    /// closed although the live daemon itself is ours. WI-5457: the stale URL does not end
    /// the healthy run (no crash counted, no owned engine killed).
    #[test]
    fn the_identity_check_fails_for_a_sign_in_url_that_is_not_the_live_daemon() {
        let home = tempfile::tempdir().unwrap();
        let worker = worker(home.path());
        let (addr, logins) = healthy_server_with(Some(ID));
        let ours = super::DaemonState {
            pid: std::process::id(),
            http_addr: addr,
            version: "0.2.0".into(),
            started_at: "x".into(),
            instance_id: ID.into(),
        };
        worker
            .shared
            .set_running(&super::Live::Attached(ours.clone()));
        let elsewhere = std::net::SocketAddr::new(addr.ip(), addr.port().wrapping_add(1));
        assert!(!worker.shared.check_identity(&format!("http://{elsewhere}")));
        assert!(!worker.shared.check_identity("http://localhost:1/"));
        assert_eq!(worker.shared.lock().live.as_ref(), Some(&ours));
        assert!(!worker.shared.lock().identity_failed);
        assert!(
            worker.shared.check_identity(&format!("http://{addr}")),
            "the live daemon still passes for its own URL"
        );
        assert_eq!(logins.load(Ordering::SeqCst), 0);
    }

    /// WI-5455 item b: a check whose `/healthz` probe cannot be made (here a refused
    /// connection, standing in for a timeout under load) sends no password but does not end
    /// the run; repeated failures are left to the health poll's `unhealthy_limit`.
    #[test]
    fn an_identity_check_that_cannot_probe_fails_closed_without_ending_the_run() {
        let home = tempfile::tempdir().unwrap();
        let mut worker = worker(home.path());
        worker.config.unhealthy_limit = 2;
        worker.config.health_interval = Duration::from_millis(10);
        // Nothing can listen on port 0, so a connection to it fails at once on every run
        // (refused on Linux, WSAEADDRNOTAVAIL on Windows; no bind-and-drop port another test
        // could take).
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let ours = super::DaemonState {
            pid: std::process::id(),
            http_addr: addr,
            version: "0.2.0".into(),
            started_at: "x".into(),
            instance_id: ID.into(),
        };
        worker
            .shared
            .set_running(&super::Live::Attached(ours.clone()));
        assert!(!worker.shared.check_identity(&format!("http://{addr}")));
        assert_eq!(worker.shared.lock().live.as_ref(), Some(&ours));
        assert!(!worker.shared.lock().identity_failed);
        match worker.monitor(super::Live::Attached(ours)) {
            super::Ended::Crashed(reason) => assert!(reason.contains("/healthz"), "{reason}"),
            _ => panic!("expected the health poll to end the run"),
        }
    }

    /// WI-5457 note 2: something answering garbage on the daemon's address is a definite
    /// mismatch, not a failed probe: no password, and the run ends at once.
    #[test]
    fn a_malformed_healthz_reply_is_not_ours() {
        let home = tempfile::tempdir().unwrap();
        let worker = worker(home.path());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"SSH-2.0-not-http\r\n");
            }
        });
        let ours = super::DaemonState {
            pid: std::process::id(),
            http_addr: addr,
            version: "0.2.0".into(),
            started_at: "x".into(),
            instance_id: ID.into(),
        };
        worker.shared.set_running(&super::Live::Attached(ours));
        assert!(!worker.shared.check_identity(&format!("http://{addr}")));
        assert!(worker.shared.lock().live.is_none());
        assert!(worker.shared.lock().identity_failed);
    }

    /// WI-5457 review blocker: a reply that ends before a complete HTTP head (a clean close
    /// with zero bytes, as our own rtbit gives while it shuts down, or a head cut short) is a
    /// failed probe, not a mismatch: no password, and the run is left to the health poll.
    #[test]
    fn a_healthz_reply_cut_short_fails_closed_without_ending_the_run() {
        for reply in [&b""[..], &b"HTTP/1.1 200 OK\r\nX-Rtbit-Inst"[..]] {
            let home = tempfile::tempdir().unwrap();
            let worker = worker(home.path());
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(reply);
                }
            });
            let ours = super::DaemonState {
                pid: std::process::id(),
                http_addr: addr,
                version: "0.2.0".into(),
                started_at: "x".into(),
                instance_id: ID.into(),
            };
            worker
                .shared
                .set_running(&super::Live::Attached(ours.clone()));
            assert!(!worker.shared.check_identity(&format!("http://{addr}")));
            assert_eq!(worker.shared.lock().live.as_ref(), Some(&ours), "{reply:?}");
            assert!(!worker.shared.lock().identity_failed, "{reply:?}");
        }
    }

    #[test]
    fn sign_in_urls_are_read_as_socket_addresses() {
        let addr: std::net::SocketAddr = "127.0.0.1:3030".parse().unwrap();
        assert_eq!(super::url_addr("http://127.0.0.1:3030"), Some(addr));
        assert_eq!(super::url_addr("http://127.0.0.1:3030/"), Some(addr));
        assert_eq!(
            super::url_addr("http://[::1]:3030"),
            Some("[::1]:3030".parse().unwrap())
        );
        assert_eq!(super::url_addr("https://127.0.0.1:3030"), None);
        assert_eq!(super::url_addr("http://localhost:3030"), None);
    }

    /// WI-5443 review: the monitor consumes a failed identity check when it ends the run, so
    /// later waits (the restart backoff, the wait after giving up) block normally instead of
    /// returning at once and spinning.
    #[test]
    fn a_failed_identity_check_is_consumed_when_the_run_ends() {
        let home = tempfile::tempdir().unwrap();
        let mut worker = worker(home.path());
        worker.config.unhealthy_limit = u32::MAX;
        let (addr, _) = healthy_server_with(Some(ID));
        let other = super::DaemonState {
            pid: std::process::id(),
            http_addr: addr,
            version: "0.2.0".into(),
            started_at: "x".into(),
            instance_id: "ffffffffffffffffffffffffffffffff".into(),
        };
        worker
            .shared
            .set_running(&super::Live::Attached(other.clone()));
        assert!(!worker.shared.check_identity(&format!("http://{addr}")));
        match worker.monitor(super::Live::Attached(other)) {
            super::Ended::Crashed(reason) => assert!(reason.contains("identity"), "{reason}"),
            _ => panic!("expected the run to end"),
        }
        assert!(
            !worker.shared.lock().identity_failed,
            "the failed check must not wake every later wait"
        );
        worker.shared.set_status(super::DaemonStatus::Restarting {
            crashes: 1,
            retry_in: Duration::from_secs(1),
            reason: "x".into(),
        });
        // A wait with nothing requested ends without a request; one sent while waiting is
        // what wakes it.
        let shared = worker.shared.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            shared.request(super::Request::Stop);
        });
        assert_eq!(
            worker.shared.wait_request(Duration::from_secs(30)),
            Some(super::Request::Stop)
        );
        sender.join().unwrap();
    }

    /// WI-5424: the probe used to take `rtbit.lock` for an instant, so a daemon starting at that
    /// moment found it held and exited 3. Probing must never make a lock attempt fail.
    #[test]
    fn probing_never_blocks_a_starting_daemon_from_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        File::create(dir.path().join(LOCK_FILE)).unwrap();
        write_state(dir.path(), healthy_server());
        let stop = Arc::new(AtomicBool::new(false));
        let prober = {
            let dir = dir.path().to_owned();
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = live_state(&dir, &me());
                }
            })
        };
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut blocked = 0;
        while Instant::now() < deadline {
            let file = File::open(dir.path().join(LOCK_FILE)).unwrap();
            match file.try_lock() {
                // Parallel tests can spawn processes that briefly inherit the
                // descriptor before exec. Release our lock explicitly so the
                // next attempt only detects contention from another opener.
                Ok(()) => file.unlock().unwrap(),
                Err(TryLockError::WouldBlock) => blocked += 1,
                Err(TryLockError::Error(err)) => panic!("{err}"),
            }
        }
        stop.store(true, Ordering::Relaxed);
        prober.join().unwrap();
        assert_eq!(blocked, 0, "a probe held the run-dir lock");
    }

    #[test]
    fn wildcard_binds_are_reached_over_loopback() {
        assert_eq!(
            connect_addr("0.0.0.0:3030".parse().unwrap()),
            "127.0.0.1:3030".parse().unwrap()
        );
        assert_eq!(
            connect_addr("[::]:3030".parse().unwrap()),
            "[::1]:3030".parse().unwrap()
        );
        assert_eq!(
            connect_addr("192.168.1.5:3030".parse().unwrap()),
            "192.168.1.5:3030".parse().unwrap()
        );
    }
}
