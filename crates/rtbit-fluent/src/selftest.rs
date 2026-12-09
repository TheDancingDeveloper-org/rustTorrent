//! `rtbit-fluent --selftest-daemon [--root <dir>]`: the managed daemon without the window.
//!
//! The release dry run (Windows runner) and CI use it to prove the supervisor works end to end
//! against the `rtbit` staged beside the app: it starts the daemon with the real OS keychain,
//! waits for `Running`, probes `/healthz`, signs in with the provisioned password, then stops it
//! the way Quit does and checks what is left behind. The keychain entry it creates is deleted at
//! the end, pass or fail. The password is never printed.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rtbit_fluent::daemon::{
    DaemonPaths, DaemonStatus, DaemonSupervisor, KEYCHAIN_KEY, Launcher, StopOutcome,
    SupervisorConfig, locate_rtbit,
};
use rtbit_ui_core::{OsKeychain, TokenStore};

/// The flag that selects this mode.
pub const FLAG: &str = "--selftest-daemon";

const WAIT: Duration = Duration::from_secs(120);

/// Run the self-test and return the process exit code.
pub fn run(args: &[String]) -> i32 {
    let root = args
        .iter()
        .position(|arg| arg == "--root")
        .and_then(|at| args.get(at + 1))
        .map(PathBuf::from);
    let outcome = check(root.as_deref());
    // The keychain is machine state: leave nothing behind whatever happened above.
    if OsKeychain.clear(KEYCHAIN_KEY).is_none() {
        println!("selftest: warning: could not clear the keychain entry");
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

fn check(root: Option<&Path>) -> Result<(), String> {
    let config = match root {
        Some(root) => {
            let rtbit = locate_rtbit().ok_or("rtbit was not found beside rtbit-fluent")?;
            SupervisorConfig::new(Launcher::new(rtbit, DaemonPaths::under(root)))
        }
        None => SupervisorConfig::for_current_user().ok_or("rtbit was not found")?,
    };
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
    let persisted = std::fs::read_dir(&run_dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    if !persisted {
        return Err(format!("no session persisted in {}", run_dir.display()));
    }
    println!("selftest: session persisted in {}", run_dir.display());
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
