//! The managed local daemon (WI-5406 design, WI-5411).
//!
//! The desktop app ships `rtbit` beside itself and runs it as its engine. This module finds the
//! binary, gives the daemon an admin password kept in the OS keychain, starts it (or attaches to
//! one already running on the same data directory), watches its health, restarts it after a
//! crash, and stops it on Quit.
//!
//! The shell's entry point is [`DaemonSupervisor`]:
//!
//! ```no_run
//! use rtbit_fluent::daemon::{DaemonSupervisor, SupervisorConfig};
//! use rtbit_ui_core::OsKeychain;
//!
//! let config = SupervisorConfig::for_current_user().expect("rtbit and user dirs");
//! let daemon = DaemonSupervisor::start(config, OsKeychain);
//! // ... wait for `DaemonStatus::Running`, then sign in with `daemon.base_url()` and
//! // `daemon.credentials()` through the existing login path ...
//! daemon.stop();
//! ```
//!
//! The admin password never goes into argv, the environment or a log line: it is piped to
//! `rtbit auth provision` on stdin and sent only in the login body.

mod credentials;
mod http;
mod launch;
mod locate;
mod paths;
mod port;
mod restart;
mod state;
mod supervisor;

pub use credentials::{
    ADMIN_USERNAME, AdminPassword, KEYCHAIN_KEY, ProvisionOutcome, remember_password,
    reset_password,
};
pub use launch::Launcher;
pub use locate::{locate_rtbit, locate_rtbit_in};
pub use paths::DaemonPaths;
pub use port::{DEFAULT_PORT, pick_port, port_is_free};
pub use restart::{CRASH_WINDOW, CrashTracker, MAX_CRASHES, RestartDecision};
pub use state::{DaemonState, LocalDaemonSettings};
pub use supervisor::{
    DaemonNotice, DaemonStatus, DaemonSupervisor, IdentityCheck, RunningDaemon, StopOutcome,
    SupervisorConfig,
};
