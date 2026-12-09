//! `rtbit-fluent --selftest-daemon --root <dir>`: the managed daemon without the window.
//!
//! The release dry run (Windows runner) uses it to prove the supervisor works end to end against
//! the `rtbit` staged beside the app: it starts the daemon with the real OS keychain, waits for
//! `Running`, probes `/healthz`, signs in with the provisioned password, then stops it the way
//! Quit does and checks what is left behind. The password is never printed.
//!
//! It never touches a real install: `--root` is required and holds every daemon file, rtbit's
//! credentials included (`RTBIT_CREDENTIALS_DIR`), and the password lives under its own keychain
//! entry, [`KEYCHAIN_KEY`], which is the only entry it deletes.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rtbit_fluent::daemon::{
    DaemonPaths, DaemonStatus, DaemonSupervisor, Launcher, StopOutcome, SupervisorConfig,
    locate_rtbit,
};
use rtbit_ui_core::{OsKeychain, TokenStore};

/// The flag that selects this mode.
pub const FLAG: &str = "--selftest-daemon";

/// The self-test's own keychain entry, never the app's `local-daemon`.
const KEYCHAIN_KEY: &str = "selftest-daemon";

/// The file the JSON session persistence writes; its presence after stop is "session persisted".
const SESSION_FILE: &str = "session.json";

const WAIT: Duration = Duration::from_secs(120);

/// Run the self-test and return the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(root) = root_arg(args) else {
        eprintln!("selftest: {FLAG} needs --root <dir>; it never runs against a real install");
        return 2;
    };
    let outcome = check(&root);
    // Only the self-test's own entry, whatever happened above.
    if OsKeychain.clear(KEYCHAIN_KEY).is_none() {
        println!("selftest: warning: could not clear the {KEYCHAIN_KEY} keychain entry");
    }
    match outcome {
        Ok(()) => {
            println!("selftest: OK");
            0
        }
        Err(reason) => {
            eprintln!("selftest: FAILED: {reason}");
            1
        }
    }
}

/// The value after `--root`, when it is there and not empty.
fn root_arg(args: &[String]) -> Option<PathBuf> {
    args.iter()
        .position(|arg| arg == "--root")
        .and_then(|at| args.get(at + 1))
        .filter(|root| !root.is_empty() && !root.starts_with("--"))
        .map(PathBuf::from)
}

/// The supervisor config for a self-test under `root`: every file there, its own keychain key.
fn selftest_config(rtbit: PathBuf, root: &Path) -> SupervisorConfig {
    let mut launcher = Launcher::new(rtbit, DaemonPaths::under(root));
    launcher.env.push((
        "RTBIT_CREDENTIALS_DIR".into(),
        root.join("credentials").into_os_string(),
    ));
    let mut config = SupervisorConfig::new(launcher);
    config.keychain_key = KEYCHAIN_KEY.to_owned();
    config
}

fn check(root: &Path) -> Result<(), String> {
    let rtbit = locate_rtbit().ok_or("rtbit was not found beside rtbit-fluent")?;
    let config = selftest_config(rtbit, root);
    let run_dir = config.launcher.paths.run_dir();
    println!("selftest: rtbit {}", config.launcher.rtbit.display());

    let supervisor = DaemonSupervisor::start(config, OsKeychain);
    let status = supervisor.wait_for(WAIT, |s| {
        matches!(s, DaemonStatus::Running(_) | DaemonStatus::Failed { .. })
    });
    let daemon = match status {
        Some(DaemonStatus::Running(daemon)) => daemon,
        other => {
            supervisor.stop();
            return Err(format!("daemon did not reach Running: {other:?}"));
        }
    };
    println!(
        "selftest: running pid {} on {}",
        daemon.pid,
        daemon.connect_addr()
    );

    let probed = probe_healthz(daemon.connect_addr());
    let signed_in = probed.and_then(|()| {
        let (user, password) = supervisor
            .credentials()
            .ok_or("no credentials after Running")?;
        sign_in(&daemon.base_url(), &user, password.expose())
    });
    // Stop first, so a failed probe still leaves no daemon behind.
    let stopped = supervisor.stop();
    println!("selftest: stop outcome {stopped:?}");
    signed_in?;
    println!("selftest: /healthz reachable and sign-in works");

    if stopped != StopOutcome::Graceful {
        return Err(format!("expected a graceful stop, got {stopped:?}"));
    }
    if run_dir.join("daemon.json").exists() {
        return Err("daemon.json is still present after stop".into());
    }
    let session_file = run_dir.join(SESSION_FILE);
    if !session_file.is_file() {
        return Err(format!(
            "no session persisted: {} is missing",
            session_file.display()
        ));
    }
    println!("selftest: session persisted in {}", session_file.display());
    Ok(())
}

/// `GET /healthz` over a plain socket: the daemon answers 200 when it is serving.
fn probe_healthz(addr: std::net::SocketAddr) -> Result<(), String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut head = String::new();
    stream
        .take(256)
        .read_to_string(&mut head)
        .map_err(|e| e.to_string())?;
    match head.lines().next() {
        Some(line) if line.split_whitespace().nth(1) == Some("200") => Ok(()),
        other => Err(format!("/healthz answered {other:?}")),
    }
}

fn sign_in(base_url: &str, user: &str, password: &str) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let mut client = rtbit_client::Client::new(base_url).map_err(|e| e.to_string())?;
        client
            .login(user, password)
            .await
            .map(|_| ())
            .map_err(|e| format!("sign-in failed: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::{KEYCHAIN_KEY, root_arg, selftest_config};
    use rtbit_fluent::daemon::KEYCHAIN_KEY as APP_KEY;
    use std::path::{Path, PathBuf};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn root_is_required() {
        assert_eq!(root_arg(&args(&["app", "--selftest-daemon"])), None);
        assert_eq!(
            root_arg(&args(&["app", "--selftest-daemon", "--root"])),
            None
        );
        assert_eq!(root_arg(&args(&["app", "--root", ""])), None);
        assert_eq!(
            root_arg(&args(&["app", "--root", "--selftest-daemon"])),
            None
        );
        assert_eq!(
            root_arg(&args(&["app", "--selftest-daemon", "--root", "/t"])),
            Some(PathBuf::from("/t"))
        );
    }

    #[test]
    fn config_stays_under_root_with_its_own_key() {
        let config = selftest_config(PathBuf::from("rtbit"), Path::new("/t"));
        assert_eq!(config.keychain_key, KEYCHAIN_KEY);
        assert_ne!(config.keychain_key, APP_KEY);
        assert!(config.launcher.paths.run_dir().starts_with("/t"));
        assert!(config.launcher.paths.log_dir.starts_with("/t"));
        assert!(config.launcher.paths.downloads.starts_with("/t"));
        let creds = config
            .launcher
            .env
            .iter()
            .find(|(k, _)| k == "RTBIT_CREDENTIALS_DIR")
            .map(|(_, v)| PathBuf::from(v));
        assert_eq!(creds, Some(PathBuf::from("/t/credentials")));
        // The DHT routing table goes under the root too, never the platform cache dir.
        let args = config.launcher.server_args(1);
        let dht = args
            .iter()
            .position(|a| a == "--dht-persistence-filename")
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from);
        assert!(dht.is_some_and(|p| p.starts_with("/t")));
    }
}
