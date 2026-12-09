//! The shell's handle on the managed local daemon (WI-5412).
//!
//! [`LocalDaemon`] owns the [`DaemonSupervisor`](crate::daemon::DaemonSupervisor), turns its
//! status into a [`LocalPhase`] the UI can show, and tells the shell when to sign in
//! ([`LocalEvent::Ready`]). Every blocking supervisor call (`stop`, the password reset) runs on
//! the background executor, never on the UI thread.
//!
//! The Web UI section of Settings goes through [`plan_web_ui`], a pure function that says
//! whether a change needs the daemon restarted and with what bind address, port and password.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AsyncApp, Context, EventEmitter, Task, WeakEntity};
use rtbit_ui_core::OsKeychain;

use crate::daemon::{
    AdminPassword, DaemonNotice, DaemonStatus, DaemonSupervisor, IdentityCheck, Launcher,
    LocalDaemonSettings, StopOutcome, SupervisorConfig, remember_password, reset_password,
};

/// How often the UI reads the supervisor's status. Reading is a mutex lock, never a wait.
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Shortest admin password the Web UI section accepts.
pub const MIN_PASSWORD_CHARS: usize = 8;

/// Shown when remote access is turned on while only the generated password exists.
pub const PASSWORD_FIRST: &str = "Set an admin password first. The generated one is kept only in \
     this computer's keychain, so other devices could not sign in.";

/// The supervisor calls the shell needs. [`DaemonSupervisor`] in the app; a fake in tests.
pub trait Supervise: Send + 'static {
    fn status(&self) -> DaemonStatus;
    fn credentials(&self) -> Option<(String, AdminPassword)>;
    /// Run right before signing in with [`credentials`](Self::credentials), off the UI thread:
    /// `false` when the daemon is no longer the one the supervisor attached to or started.
    fn identity_check(&self) -> IdentityCheck;
    fn take_notices(&self) -> Vec<DaemonNotice>;
    /// Keep `password` under `keychain_key` and use it from now on: the user signed in with it
    /// after the stored one was refused.
    fn remember_password(&self, keychain_key: &str, password: AdminPassword) -> Result<(), String>;
    /// Blocks until the daemon is down. Background executor only.
    fn stop(self: Box<Self>) -> StopOutcome;
}

impl Supervise for DaemonSupervisor {
    fn status(&self) -> DaemonStatus {
        DaemonSupervisor::status(self)
    }

    fn credentials(&self) -> Option<(String, AdminPassword)> {
        DaemonSupervisor::credentials(self)
    }

    fn identity_check(&self) -> IdentityCheck {
        DaemonSupervisor::identity_check(self)
    }

    fn take_notices(&self) -> Vec<DaemonNotice> {
        DaemonSupervisor::take_notices(self)
    }

    fn remember_password(&self, keychain_key: &str, password: AdminPassword) -> Result<(), String> {
        remember_password(&OsKeychain, keychain_key, &password)?;
        self.set_password(password);
        Ok(())
    }

    fn stop(self: Box<Self>) -> StopOutcome {
        DaemonSupervisor::stop(*self)
    }
}

/// Starts a supervisor for a config.
pub type Starter = Arc<dyn Fn(SupervisorConfig) -> Box<dyn Supervise> + Send + Sync>;
/// Replaces the admin password while the daemon is stopped, and keeps it in the keychain:
/// `(launcher, username, keychain_key, password)`.
pub type PasswordReset =
    Arc<dyn Fn(&Launcher, &str, &str, &AdminPassword) -> Result<(), String> + Send + Sync>;

/// The real supervisor, with the OS keychain.
#[must_use]
pub fn os_starter() -> Starter {
    Arc::new(|config| Box::new(DaemonSupervisor::start(config, OsKeychain)))
}

/// `rtbit auth reset-password` with the OS keychain.
#[must_use]
pub fn os_password_reset() -> PasswordReset {
    Arc::new(|launcher, username, keychain_key, password| {
        reset_password(&OsKeychain, launcher, username, keychain_key, password)
    })
}

/// What the UI shows for the local daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalPhase {
    /// Not managed: remote mode, or before the first start.
    Off,
    Starting,
    Running {
        url: String,
        /// [`RunningDaemon::run`]: a re-attach to the same URL is still a new `Running`.
        run: u64,
    },
    Restarting {
        crashes: usize,
        retry_in_secs: u64,
        reason: String,
    },
    Failed {
        reason: String,
        log_dir: PathBuf,
    },
    /// Shut down outside the app (e.g. from the Web UI). Offer Start; never restart on our own.
    StoppedOutside,
    /// Stopped for a Web UI change; it starts again with the new settings.
    Applying,
    Stopping,
    Stopped,
}

impl LocalPhase {
    fn from_status(status: &DaemonStatus) -> Self {
        match status {
            DaemonStatus::Starting => Self::Starting,
            DaemonStatus::Running(daemon) => Self::Running {
                url: daemon.base_url(),
                run: daemon.run,
            },
            DaemonStatus::Restarting {
                crashes,
                retry_in,
                reason,
            } => Self::Restarting {
                crashes: *crashes,
                retry_in_secs: retry_in.as_secs(),
                reason: reason.clone(),
            },
            DaemonStatus::Failed { reason, log_dir } => Self::Failed {
                reason: reason.clone(),
                log_dir: log_dir.clone(),
            },
            DaemonStatus::StoppedOutside => Self::StoppedOutside,
            DaemonStatus::Stopping => Self::Stopping,
            DaemonStatus::Stopped(_) => Self::Stopped,
        }
    }

    /// One line for the status panel.
    #[must_use]
    pub fn headline(&self) -> String {
        match self {
            Self::Off => "The local engine is off.".to_owned(),
            Self::Starting => "Starting the torrent engine…".to_owned(),
            Self::Running { .. } => "Signing in to the torrent engine…".to_owned(),
            Self::Restarting {
                crashes,
                retry_in_secs,
                ..
            } => format!(
                "The torrent engine stopped unexpectedly ({crashes}×). Restarting in {retry_in_secs}s…"
            ),
            Self::Failed { reason, .. } => format!("The torrent engine could not start: {reason}"),
            Self::StoppedOutside => "The torrent engine was stopped.".to_owned(),
            Self::Applying => "Restarting the engine with the new settings…".to_owned(),
            Self::Stopping => "Stopping the torrent engine…".to_owned(),
            Self::Stopped => "The torrent engine is stopped.".to_owned(),
        }
    }

    /// Extra help for a failure the user can act on.
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        let Self::Failed { reason, .. } = self else {
            return None;
        };
        if reason.contains("keychain") {
            return Some(
                "rustTorrent keeps the engine's password in the OS keychain (Windows Credential \
                 Manager, or the Secret Service on Linux), and it is not available here. You can \
                 still connect to a daemon under Settings > Advanced.",
            );
        }
        Some(
            "The engine's log may say why. You can also connect to a daemon under Settings > Advanced.",
        )
    }
}

/// What the shell must act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalEvent {
    /// The daemon answers at `url`: sign in (again, after a restart).
    Ready { url: String },
    /// The phase changed; redraw.
    PhaseChanged,
    /// A one-off notice from the supervisor.
    Notice(DaemonNotice),
    /// A Web UI change could not be applied. The daemon was started again either way.
    ApplyFailed(String),
    /// The Web UI change is applied and the daemon is starting with it.
    Applied,
}

/// The current Web UI settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebUiState {
    pub remote_access: bool,
    pub port: u16,
    pub password_set: bool,
}

/// The Web UI section as the user left it. The passwords are empty unless being changed.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WebUiDraft {
    pub remote_access: bool,
    pub port: String,
    pub password: String,
    pub confirm: String,
}

impl std::fmt::Debug for WebUiDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |s: &str| if s.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("WebUiDraft")
            .field("remote_access", &self.remote_access)
            .field("port", &self.port)
            .field("password", &redact(&self.password))
            .field("confirm", &redact(&self.confirm))
            .finish()
    }
}

/// How to restart the daemon for a Web UI change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestartPlan {
    pub bind_ip: IpAddr,
    pub port: u16,
    pub remote_access: bool,
    /// Set when the user chose a new admin password.
    pub new_password: Option<AdminPassword>,
}

/// What applying the Web UI section does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebUiPlan {
    Unchanged,
    /// Every change here (bind, port, password) needs the engine restarted.
    Restart(RestartPlan),
}

/// The bind address for the remote-access switch: every interface, or loopback only.
#[must_use]
pub fn bind_ip(remote_access: bool) -> IpAddr {
    if remote_access {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }
}

/// Validate the Web UI section and say what applying it would do.
pub fn plan_web_ui(current: &WebUiState, draft: &WebUiDraft) -> Result<WebUiPlan, String> {
    let port = draft
        .port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or("Enter a port from 1 to 65535.")?;
    let new_password = if draft.password.is_empty() && draft.confirm.is_empty() {
        None
    } else if draft.password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(format!(
            "The password must be at least {MIN_PASSWORD_CHARS} characters."
        ));
    } else if draft.password != draft.confirm {
        return Err("The passwords do not match.".to_owned());
    } else {
        Some(AdminPassword::from_user(draft.password.clone()))
    };
    if draft.remote_access && !current.password_set && new_password.is_none() {
        return Err(PASSWORD_FIRST.to_owned());
    }
    if draft.remote_access == current.remote_access
        && port == current.port
        && new_password.is_none()
    {
        return Ok(WebUiPlan::Unchanged);
    }
    Ok(WebUiPlan::Restart(RestartPlan {
        bind_ip: bind_ip(draft.remote_access),
        port,
        remote_access: draft.remote_access,
        new_password,
    }))
}

/// The address to give Sonarr, Radarr or a browser. With remote access on, this computer's
/// LAN address (found without sending anything), else loopback.
#[must_use]
pub fn web_ui_url(remote_access: bool, port: u16) -> String {
    let host = if remote_access {
        lan_ip().map_or_else(
            || "<this computer's address>".to_owned(),
            |ip| ip.to_string(),
        )
    } else {
        Ipv4Addr::LOCALHOST.to_string()
    };
    format!("http://{host}:{port}")
}

/// The source address the OS would use to reach the internet. A UDP "connect" sends no packet.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

/// The managed local daemon, as a gpui entity. See the [module docs](self).
pub struct LocalDaemon {
    config: SupervisorConfig,
    starter: Starter,
    reset: PasswordReset,
    supervisor: Option<Box<dyn Supervise>>,
    phase: LocalPhase,
    poll_interval: Duration,
    poll: Option<Task<()>>,
    /// Quit (or a switch to remote) arrived while a Web UI apply was running: when the apply
    /// finishes, go to this phase instead of starting the engine again.
    stop_after_apply: Option<LocalPhase>,
}

impl EventEmitter<LocalEvent> for LocalDaemon {}

impl LocalDaemon {
    #[must_use]
    pub fn new(config: SupervisorConfig, starter: Starter, reset: PasswordReset) -> Self {
        Self {
            config,
            starter,
            reset,
            supervisor: None,
            phase: LocalPhase::Off,
            poll_interval: POLL_INTERVAL,
            poll: None,
            stop_after_apply: None,
        }
    }

    #[must_use]
    pub fn phase(&self) -> &LocalPhase {
        &self.phase
    }

    /// `true` while a supervisor runs (any phase but Off, Stopped and Applying).
    #[must_use]
    pub fn is_managing(&self) -> bool {
        self.supervisor.is_some()
    }

    /// The account and password to sign in with; `None` when the daemon's account was not made
    /// by the app, or before provisioning finished.
    #[must_use]
    pub fn credentials(&self) -> Option<(String, AdminPassword)> {
        self.supervisor.as_ref()?.credentials()
    }

    /// See [`Supervise::identity_check`]. `None` while no supervisor runs.
    #[must_use]
    pub fn identity_check(&self) -> Option<IdentityCheck> {
        Some(self.supervisor.as_ref()?.identity_check())
    }

    /// The user signed in to the local daemon through the form with `username` and `password`
    /// (the stored password was refused, e.g. after `rtbit auth reset-password`). When that is
    /// the app's account, keep the password under the config's keychain entry so later launches
    /// sign in on their own instead of hitting the same 401. Only when the form signed in to
    /// `url` is still this daemon's address: a password typed for another daemon (the URL
    /// edited in the form) is not the local one. Returns whether it was kept.
    pub fn remember_sign_in(&self, url: &str, username: &str, password: AdminPassword) -> bool {
        let same = |a: &str| a.trim().trim_end_matches('/') == url.trim().trim_end_matches('/');
        let ours = matches!(&self.phase, LocalPhase::Running { url, .. } if same(url));
        if !ours || username != self.config.username {
            return false;
        }
        self.supervisor.as_ref().is_some_and(|supervisor| {
            supervisor
                .remember_password(&self.config.keychain_key, password)
                .is_ok()
        })
    }

    /// The folder holding `rtbit.log`.
    #[must_use]
    pub fn log_dir(&self) -> PathBuf {
        self.config.launcher.paths.log_dir.clone()
    }

    #[must_use]
    pub fn config(&self) -> &SupervisorConfig {
        &self.config
    }

    /// The Web UI settings the daemon runs with now.
    #[must_use]
    pub fn web_ui(&self, password_set: bool) -> WebUiState {
        WebUiState {
            remote_access: self.config.launcher.bind_ip.is_unspecified(),
            port: LocalDaemonSettings::load(&self.config.launcher.paths.settings_file()).port,
            password_set,
        }
    }

    /// Bind the daemon to every interface (remote access) or loopback. Takes effect at the next
    /// start.
    pub fn set_remote_access(&mut self, on: bool) {
        self.config.launcher.bind_ip = bind_ip(on);
    }

    /// Start supervising: provision on first run, then attach or spawn. Does nothing while a
    /// supervisor runs.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.supervisor.is_some() {
            return;
        }
        self.supervisor = Some((self.starter)(self.config.clone()));
        self.set_phase(LocalPhase::Starting, cx);
        if self.poll.is_none() {
            let interval = self.poll_interval;
            self.poll = Some(
                cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                    loop {
                        cx.background_executor().timer(interval).await;
                        if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                            break;
                        }
                    }
                }),
            );
        }
    }

    /// Read the supervisor's status and notices once. The poll task calls this; tests too.
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        let Some(supervisor) = &self.supervisor else {
            return;
        };
        let notices = supervisor.take_notices();
        let next = LocalPhase::from_status(&supervisor.status());
        for notice in notices {
            cx.emit(LocalEvent::Notice(notice));
        }
        if next != self.phase {
            if let LocalPhase::Running { url, .. } = &next {
                cx.emit(LocalEvent::Ready { url: url.clone() });
            }
            self.set_phase(next, cx);
        }
    }

    fn set_phase(&mut self, phase: LocalPhase, cx: &mut Context<Self>) {
        self.phase = phase;
        cx.emit(LocalEvent::PhaseChanged);
        cx.notify();
    }

    /// Start again after the daemon was stopped outside the app: retire the finished
    /// supervisor off the UI thread, then start a new one.
    pub fn start_again(&mut self, cx: &mut Context<Self>) {
        let stop = self.shutdown(LocalPhase::Starting, cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            stop.await;
            let _ = this.update(cx, |this, cx| this.start(cx));
        })
        .detach();
    }

    /// Stop the daemon (Quit, or switching to a remote daemon). The task finishes when it is
    /// down; `next` is the phase afterwards.
    pub fn shutdown(&mut self, next: LocalPhase, cx: &mut Context<Self>) -> Task<StopOutcome> {
        if self.phase == LocalPhase::Applying {
            // The apply holds the supervisor; it stops the engine itself. Wait for it, and keep
            // it from starting the engine again.
            self.stop_after_apply = Some(next);
            return cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let applying = this
                        .read_with(cx, |this, _| this.phase == LocalPhase::Applying)
                        .unwrap_or(false);
                    if !applying {
                        return StopOutcome::Graceful;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
            });
        }
        let Some(supervisor) = self.supervisor.take() else {
            self.set_phase(next, cx);
            return Task::ready(StopOutcome::NotRunning);
        };
        self.set_phase(LocalPhase::Stopping, cx);
        let stop = cx
            .background_executor()
            .spawn(async move { supervisor.stop() });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let outcome = stop.await;
            let _ = this.update(cx, |this, cx| this.set_phase(next, cx));
            outcome
        })
    }

    /// Apply a Web UI change: stop the daemon, set the new password (if any) and port, then start
    /// it again with the new bind address. The daemon is started again even when a step fails,
    /// with whatever was applied.
    pub fn apply(&mut self, plan: RestartPlan, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let supervisor = self.supervisor.take();
        self.set_phase(LocalPhase::Applying, cx);
        let launcher = self.config.launcher.clone();
        let username = self.config.username.clone();
        let keychain_key = self.config.keychain_key.clone();
        let reset = Arc::clone(&self.reset);
        let password = plan.new_password.clone();
        let port = plan.port;
        let work = cx.background_executor().spawn(async move {
            if let Some(supervisor) = supervisor
                && supervisor.stop() == StopOutcome::LeftRunning
            {
                return Err(
                    "The engine was started outside rustTorrent, so the app cannot \
                     restart it. Stop it yourself, then apply again."
                        .to_owned(),
                );
            }
            if let Some(password) = &password {
                reset(&launcher, &username, &keychain_key, password)?;
            }
            let settings_file = launcher.paths.settings_file();
            let mut settings = LocalDaemonSettings::load(&settings_file);
            settings.port = port;
            settings
                .save(&settings_file)
                .map_err(|err| format!("could not save the port: {err}"))
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    this.set_remote_access(plan.remote_access);
                }
                if let Some(next) = this.stop_after_apply.take() {
                    this.set_phase(next, cx);
                    return;
                }
                this.start(cx);
                cx.emit(match &result {
                    Ok(()) => LocalEvent::Applied,
                    Err(message) => LocalEvent::ApplyFailed(message.clone()),
                });
            });
            result
        })
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A supervisor that does what the test says.

    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::daemon::{DaemonPaths, RunningDaemon};

    /// The fake daemon's keychain entry.
    pub const FAKE_KEYCHAIN_KEY: &str = "fake-daemon";

    #[derive(Default)]
    pub struct FakeState {
        pub status: Option<DaemonStatus>,
        pub notices: Vec<DaemonNotice>,
        pub password: Option<AdminPassword>,
        pub started: Vec<SupervisorConfig>,
        pub stops: usize,
        pub resets: Vec<AdminPassword>,
        pub reset_error: Option<String>,
        /// The keychain entry each reset was asked to write.
        pub reset_keys: Vec<String>,
        /// `(keychain_key, password)` for each password kept after a form sign-in.
        pub remembered: Vec<(String, AdminPassword)>,
        /// The daemon fails its identity check (a listener took its port).
        pub foreign: bool,
        /// Identity checks run so far.
        pub identity_checks: usize,
        /// Runs so far; each [`Fake::running`] is a new one.
        pub runs: u64,
    }

    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<FakeState>>);

    struct FakeSupervisor(Arc<Mutex<FakeState>>);

    impl Supervise for FakeSupervisor {
        fn status(&self) -> DaemonStatus {
            self.0
                .lock()
                .unwrap()
                .status
                .clone()
                .unwrap_or(DaemonStatus::Starting)
        }

        fn credentials(&self) -> Option<(String, AdminPassword)> {
            let password = self.0.lock().unwrap().password.clone()?;
            Some(("admin".to_owned(), password))
        }

        fn identity_check(&self) -> IdentityCheck {
            let state = Arc::clone(&self.0);
            Arc::new(move |_url: &str| {
                let mut state = state.lock().unwrap();
                state.identity_checks += 1;
                !state.foreign
            })
        }

        fn take_notices(&self) -> Vec<DaemonNotice> {
            std::mem::take(&mut self.0.lock().unwrap().notices)
        }

        fn remember_password(
            &self,
            keychain_key: &str,
            password: AdminPassword,
        ) -> Result<(), String> {
            let mut state = self.0.lock().unwrap();
            state
                .remembered
                .push((keychain_key.to_owned(), password.clone()));
            state.password = Some(password);
            Ok(())
        }

        fn stop(self: Box<Self>) -> StopOutcome {
            let mut state = self.0.lock().unwrap();
            state.stops += 1;
            state.status = Some(DaemonStatus::Stopped(StopOutcome::Graceful));
            StopOutcome::Graceful
        }
    }

    impl Fake {
        pub fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
            self.0.lock().unwrap()
        }

        pub fn running(&self, url_port: u16) {
            let mut state = self.state();
            state.runs += 1;
            let run = state.runs;
            state.status = Some(DaemonStatus::Running(RunningDaemon {
                http_addr: ([127, 0, 0, 1], url_port).into(),
                pid: 1,
                version: "test".into(),
                attached: false,
                run,
            }));
        }

        pub fn daemon(&self, root: &std::path::Path) -> LocalDaemon {
            let mut config =
                SupervisorConfig::new(Launcher::new(root.join("rtbit"), DaemonPaths::under(root)));
            // Not the app default, so a reset that ignores the config shows (WI-5424).
            config.keychain_key = FAKE_KEYCHAIN_KEY.to_owned();
            let starter_state = Arc::clone(&self.0);
            let starter: Starter = Arc::new(move |config| {
                let mut state = starter_state.lock().unwrap();
                state.started.push(config);
                state.status = Some(DaemonStatus::Starting);
                drop(state);
                Box::new(FakeSupervisor(Arc::clone(&starter_state)))
            });
            let reset_state = Arc::clone(&self.0);
            let reset: PasswordReset = Arc::new(move |_, _, keychain_key, password| {
                let mut state = reset_state.lock().unwrap();
                state.reset_keys.push(keychain_key.to_owned());
                if let Some(err) = state.reset_error.clone() {
                    return Err(err);
                }
                state.resets.push(password.clone());
                state.password = Some(password.clone());
                Ok(())
            });
            LocalDaemon::new(config, starter, reset)
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};

    use super::fake::{FAKE_KEYCHAIN_KEY, Fake};
    use super::*;

    fn current(remote_access: bool, password_set: bool) -> WebUiState {
        WebUiState {
            remote_access,
            port: 3030,
            password_set,
        }
    }

    #[test]
    fn draft_debug_hides_the_passwords() {
        let text = format!("{:?}", draft(true, "3030", "hunter22secret"));
        assert!(!text.contains("hunter22secret"), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }

    fn draft(remote_access: bool, port: &str, password: &str) -> WebUiDraft {
        WebUiDraft {
            remote_access,
            port: port.into(),
            password: password.into(),
            confirm: password.into(),
        }
    }

    #[test]
    fn untouched_section_needs_no_restart() {
        assert_eq!(
            plan_web_ui(&current(false, false), &draft(false, "3030", "")),
            Ok(WebUiPlan::Unchanged)
        );
    }

    #[test]
    fn remote_access_needs_a_password_first() {
        assert_eq!(
            plan_web_ui(&current(false, false), &draft(true, "3030", "")),
            Err(PASSWORD_FIRST.to_owned())
        );
        // With a password typed now, it binds every interface and resets the password.
        let Ok(WebUiPlan::Restart(plan)) =
            plan_web_ui(&current(false, false), &draft(true, "3030", "long enough"))
        else {
            panic!("expected a restart");
        };
        assert_eq!(plan.bind_ip, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(
            plan.new_password.as_ref().map(AdminPassword::expose),
            Some("long enough")
        );
        // A password set earlier is enough.
        assert!(matches!(
            plan_web_ui(&current(false, true), &draft(true, "3030", "")),
            Ok(WebUiPlan::Restart(RestartPlan {
                new_password: None,
                ..
            }))
        ));
    }

    #[test]
    fn port_and_password_changes_restart_and_bad_input_is_refused() {
        let Ok(WebUiPlan::Restart(plan)) =
            plan_web_ui(&current(false, false), &draft(false, " 8080 ", ""))
        else {
            panic!("expected a restart");
        };
        assert_eq!(plan.port, 8080);
        assert_eq!(plan.bind_ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
        for port in ["0", "70000", "x", ""] {
            assert!(plan_web_ui(&current(false, false), &draft(false, port, "")).is_err());
        }
        assert!(plan_web_ui(&current(false, false), &draft(false, "3030", "short")).is_err());
        let mismatch = WebUiDraft {
            confirm: "something else".into(),
            ..draft(false, "3030", "long enough")
        };
        assert_eq!(
            plan_web_ui(&current(false, false), &mismatch),
            Err("The passwords do not match.".to_owned())
        );
    }

    #[test]
    fn loopback_url_and_failure_hints() {
        assert_eq!(web_ui_url(false, 3030), "http://127.0.0.1:3030");
        assert!(web_ui_url(true, 3030).ends_with(":3030"));
        let keychain = LocalPhase::Failed {
            reason: "the OS keychain is not available to keep the daemon password".into(),
            log_dir: PathBuf::new(),
        };
        assert!(keychain.hint().unwrap().contains("Credential Manager"));
        assert_eq!(LocalPhase::Starting.hint(), None);
    }

    fn record(
        daemon: &gpui::Entity<LocalDaemon>,
        cx: &mut TestAppContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<LocalEvent>>> {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|cx| {
            cx.subscribe(daemon, move |_, event: &LocalEvent, _| {
                sink.borrow_mut().push(event.clone());
            })
            .detach();
        });
        events
    }

    /// WI-5455 item b: the supervisor ended a run and re-attached to the same URL between two
    /// polls. That is a new run, so Ready goes out again and the shell signs in again, rather
    /// than leaving "the local engine changed; reconnecting" on the Connect screen.
    #[gpui::test]
    fn a_re_attach_to_the_same_url_within_one_poll_is_ready_again(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        let events = record(&daemon, cx);
        daemon.update(cx, |d, cx| d.start(cx));
        fake.running(3030);
        daemon.update(cx, |d, cx| d.poll(cx));
        fake.running(3030);
        daemon.update(cx, |d, cx| d.poll(cx));
        daemon.update(cx, |d, cx| d.poll(cx));
        let ready = events
            .borrow()
            .iter()
            .filter(|e| matches!(e, LocalEvent::Ready { .. }))
            .count();
        assert_eq!(ready, 2);
    }

    #[gpui::test]
    fn running_emits_ready_once_and_notices_pass_through(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        let events = record(&daemon, cx);
        daemon.update(cx, |d, cx| d.start(cx));
        assert_eq!(fake.state().started.len(), 1);
        assert_eq!(
            daemon.read_with(cx, |d, _| d.phase().clone()),
            LocalPhase::Starting
        );

        fake.running(3030);
        fake.state().notices.push(DaemonNotice::PortChanged {
            from: 3030,
            to: 3031,
        });
        daemon.update(cx, |d, cx| d.poll(cx));
        daemon.update(cx, |d, cx| d.poll(cx));
        let ready: Vec<_> = events
            .borrow()
            .iter()
            .filter(|e| matches!(e, LocalEvent::Ready { .. } | LocalEvent::Notice(_)))
            .cloned()
            .collect();
        assert_eq!(
            ready,
            vec![
                LocalEvent::Notice(DaemonNotice::PortChanged {
                    from: 3030,
                    to: 3031
                }),
                LocalEvent::Ready {
                    url: "http://127.0.0.1:3030".into()
                },
            ]
        );
    }

    #[gpui::test]
    fn apply_stops_resets_saves_the_port_and_starts_with_the_new_bind(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        let events = record(&daemon, cx);
        daemon.update(cx, |d, cx| d.start(cx));
        fake.running(3030);
        daemon.update(cx, |d, cx| d.poll(cx));

        let Ok(WebUiPlan::Restart(plan)) = plan_web_ui(
            &daemon.read_with(cx, |d, _| d.web_ui(false)),
            &draft(true, "8080", "long enough"),
        ) else {
            panic!("expected a restart");
        };
        let task = daemon.update(cx, |d, cx| d.apply(plan, cx));
        cx.run_until_parked();
        assert_eq!(cx.foreground_executor().block_test(task), Ok(()));
        cx.run_until_parked();

        let state = fake.state();
        assert_eq!(state.stops, 1);
        assert_eq!(state.resets.len(), 1);
        assert_eq!(
            state.reset_keys,
            [FAKE_KEYCHAIN_KEY],
            "the config's keychain entry"
        );
        assert_eq!(state.started.len(), 2);
        assert!(state.started[1].launcher.bind_ip.is_unspecified());
        drop(state);
        let web_ui = daemon.read_with(cx, |d, _| d.web_ui(true));
        assert_eq!(
            web_ui,
            WebUiState {
                remote_access: true,
                port: 8080,
                password_set: true
            }
        );
        assert!(events.borrow().contains(&LocalEvent::Applied));
    }

    #[gpui::test]
    fn quit_during_apply_waits_for_it_and_does_not_restart(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        daemon.update(cx, |d, cx| d.start(cx));
        fake.running(3030);
        daemon.update(cx, |d, cx| d.poll(cx));
        let Ok(WebUiPlan::Restart(plan)) = plan_web_ui(
            &daemon.read_with(cx, |d, _| d.web_ui(false)),
            &draft(false, "8080", ""),
        ) else {
            panic!("expected a restart");
        };
        let apply = daemon.update(cx, |d, cx| d.apply(plan, cx));
        let stop = daemon.update(cx, |d, cx| d.shutdown(LocalPhase::Stopped, cx));
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        assert_eq!(cx.foreground_executor().block_test(apply), Ok(()));
        assert_eq!(
            cx.foreground_executor().block_test(stop),
            StopOutcome::Graceful
        );
        let state = fake.state();
        assert_eq!(state.stops, 1);
        assert_eq!(
            state.started.len(),
            1,
            "the apply must not start the engine again"
        );
        drop(state);
        assert_eq!(
            daemon.read_with(cx, |d, _| d.phase().clone()),
            LocalPhase::Stopped
        );
    }

    #[gpui::test]
    fn a_failed_reset_keeps_the_old_settings_and_restarts(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        fake.state().reset_error = Some("nope".into());
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        let events = record(&daemon, cx);
        daemon.update(cx, |d, cx| d.start(cx));
        let Ok(WebUiPlan::Restart(plan)) = plan_web_ui(
            &daemon.read_with(cx, |d, _| d.web_ui(false)),
            &draft(true, "8080", "long enough"),
        ) else {
            panic!("expected a restart");
        };
        let task = daemon.update(cx, |d, cx| d.apply(plan, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.foreground_executor().block_test(task),
            Err("nope".into())
        );
        cx.run_until_parked();
        assert_eq!(fake.state().started.len(), 2);
        assert!(!fake.state().started[1].launcher.bind_ip.is_unspecified());
        assert_eq!(daemon.read_with(cx, |d, _| d.web_ui(false)).port, 3030);
        assert!(
            events
                .borrow()
                .contains(&LocalEvent::ApplyFailed("nope".into()))
        );
    }

    #[gpui::test]
    fn a_daemon_stopped_outside_waits_for_start(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        daemon.update(cx, |d, cx| d.start(cx));
        fake.running(3030);
        daemon.update(cx, |d, cx| d.poll(cx));
        fake.state().status = Some(DaemonStatus::StoppedOutside);
        daemon.update(cx, |d, cx| d.poll(cx));
        assert_eq!(
            daemon.read_with(cx, |d, _| d.phase().clone()),
            LocalPhase::StoppedOutside
        );
        assert_eq!(fake.state().started.len(), 1);

        daemon.update(cx, |d, cx| d.start_again(cx));
        cx.run_until_parked();
        assert_eq!(fake.state().started.len(), 2);
        assert_eq!(
            daemon.read_with(cx, |d, _| d.phase().clone()),
            LocalPhase::Starting
        );
    }

    #[gpui::test]
    fn shutdown_stops_the_supervisor_off_the_ui_thread(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let daemon = cx.new(|_| fake.daemon(dir.path()));
        daemon.update(cx, |d, cx| d.start(cx));
        let task = daemon.update(cx, |d, cx| d.shutdown(LocalPhase::Off, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.foreground_executor().block_test(task),
            StopOutcome::Graceful
        );
        cx.run_until_parked();
        assert_eq!(fake.state().stops, 1);
        assert!(!daemon.read_with(cx, |d, _| d.is_managing()));
        assert_eq!(
            daemon.read_with(cx, |d, _| d.phase().clone()),
            LocalPhase::Off
        );
    }
}
