//! The daemon supervisor against the real `rtbit` binary, each test in its own home directory.
#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use rtbit_fluent::daemon::{
    AdminPassword, DaemonNotice, DaemonPaths, DaemonStatus, DaemonSupervisor, KEYCHAIN_KEY,
    Launcher, LocalDaemonSettings, RunningDaemon, StopOutcome, SupervisorConfig,
};
use rtbit_ui_core::{MemoryStore, TokenStore};

const WAIT: Duration = Duration::from_secs(90);

/// The real `rtbit`, built here (a no-op when it is fresh). Cargo reports where it put it.
fn rtbit_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let output = Command::new(cargo)
            .args([
                "build",
                "-p",
                "rtbit",
                "--bin",
                "rtbit",
                "--message-format=json",
            ])
            .output()
            .expect("run cargo build");
        assert!(output.status.success(), "building rtbit failed");
        let bin = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|msg| msg["target"]["name"] == "rtbit")
            .find_map(|msg| msg["executable"].as_str().map(PathBuf::from))
            .expect("cargo reported the rtbit executable");
        assert!(bin.is_file(), "{} missing", bin.display());
        bin
    })
}

/// A config whose every directory, including rtbit's own credentials dir, is under `home`.
fn config(home: &Path) -> SupervisorConfig {
    let mut launcher = Launcher::new(
        rtbit_binary().to_path_buf(),
        DaemonPaths::under(&home.join("app")),
    );
    launcher.env = ["data", "config", "cache", "state"]
        .iter()
        .map(|d| {
            (
                OsString::from(format!("XDG_{}_HOME", d.to_uppercase())),
                home.join(d).into_os_string(),
            )
        })
        .chain([("HOME".into(), home.as_os_str().to_owned())])
        .collect();
    launcher.extra_args = [
        "--disable-dht",
        "--disable-dht-persistence",
        "--disable-tcp-listen",
        "--disable-upnp-port-forward",
        "--disable-lsd",
    ]
    .map(OsString::from)
    .to_vec();
    let mut config = SupervisorConfig::new(launcher);
    config.health_interval = Duration::from_millis(250);
    // A free port per test, so parallel tests and a real daemon on 3030 don't meet.
    let port = free_port();
    LocalDaemonSettings { port }
        .save(&config.launcher.paths.settings_file())
        .unwrap();
    config
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn wait_running(sup: &DaemonSupervisor) -> RunningDaemon {
    match sup.wait_for(WAIT, |s| {
        matches!(s, DaemonStatus::Running(_) | DaemonStatus::Failed { .. })
    }) {
        Some(DaemonStatus::Running(daemon)) => daemon,
        other => panic!("daemon not running: {other:?}"),
    }
}

fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn sign_in(base_url: &str, user: &str, password: &AdminPassword) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut client = rtbit_client::Client::new(base_url).unwrap();
        client
            .login(user, password.expose())
            .await
            .expect("login with the provisioned password");
    });
}

#[test]
fn provisions_once_spawns_signs_in_and_stops_gracefully() {
    let home = tempfile::tempdir().unwrap();
    let store = MemoryStore::default();
    let config = config(home.path());
    let run_dir = config.launcher.paths.run_dir();

    let sup = DaemonSupervisor::start(config.clone(), store.clone());
    let daemon = wait_running(&sup);
    assert!(!daemon.attached);
    let (user, password) = sup.credentials().expect("provisioned password");
    assert_eq!(
        store.load(KEYCHAIN_KEY).unwrap().as_deref(),
        Some(password.expose())
    );
    sign_in(&daemon.base_url(), &user, &password);

    // The secret is in no argv, env or log.
    let cmdline = std::fs::read(format!("/proc/{}/cmdline", daemon.pid)).unwrap();
    let environ = std::fs::read(format!("/proc/{}/environ", daemon.pid)).unwrap();
    for bytes in [&cmdline, &environ] {
        assert!(!String::from_utf8_lossy(bytes).contains(password.expose()));
    }

    assert_eq!(sup.stop(), StopOutcome::Graceful);
    assert!(!alive(daemon.pid), "no process left");
    assert!(!run_dir.join("daemon.json").exists(), "daemon.json removed");
    assert!(
        run_dir.join("session.json").is_file(),
        "the session persisted"
    );
    let log = std::fs::read_to_string(config.launcher.paths.log_file()).unwrap_or_default();
    assert!(!log.contains(password.expose()));

    // Second launch: the stored password is reused and still signs in.
    let sup = DaemonSupervisor::start(config, store.clone());
    let daemon = wait_running(&sup);
    let (_, again) = sup.credentials().unwrap();
    assert_eq!(again, password, "provisioned once");
    sign_in(&daemon.base_url(), &user, &again);
    assert_eq!(sup.stop(), StopOutcome::Graceful);
}

#[test]
fn a_second_supervisor_attaches_to_the_running_daemon() {
    let home = tempfile::tempdir().unwrap();
    let store = MemoryStore::default();
    let config = config(home.path());

    let first = DaemonSupervisor::start(config.clone(), store.clone());
    let owned = wait_running(&first);
    let second = DaemonSupervisor::start(config, store);
    let attached = wait_running(&second);
    assert!(attached.attached);
    assert_eq!(attached.pid, owned.pid);
    assert_eq!(attached.http_addr, owned.http_addr);

    second.detach();
    assert!(alive(owned.pid), "detach leaves the daemon running");
    assert_eq!(first.stop(), StopOutcome::Graceful);
    assert!(!alive(owned.pid));
}

#[test]
fn restarts_after_the_daemon_is_killed() {
    let home = tempfile::tempdir().unwrap();
    let sup = DaemonSupervisor::start(config(home.path()), MemoryStore::default());
    let before = wait_running(&sup);

    let killed = Command::new("kill")
        .args(["-9", &before.pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    sup.wait_for(WAIT, |s| matches!(s, DaemonStatus::Restarting { .. }))
        .expect("restart scheduled");
    let after = match sup.wait_for(
        WAIT,
        |s| matches!(s, DaemonStatus::Running(d) if d.pid != before.pid),
    ) {
        Some(DaemonStatus::Running(d)) => d,
        other => panic!("not restarted: {other:?}"),
    };
    assert!(!after.attached);
    assert_eq!(sup.stop(), StopOutcome::Graceful);
    assert!(!alive(after.pid));
}

#[test]
fn a_clean_exit_the_app_did_not_ask_for_is_not_restarted() {
    let home = tempfile::tempdir().unwrap();
    let sup = DaemonSupervisor::start(config(home.path()), MemoryStore::default());
    let before = wait_running(&sup);

    // SIGTERM is rtbit's graceful shutdown on Unix: it exits 0, like a Web UI shutdown.
    let stopped = Command::new("kill")
        .args(["-TERM", &before.pid.to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    sup.wait_for(WAIT, |s| matches!(s, DaemonStatus::StoppedOutside))
        .expect("reported as stopped outside the app");
    // Still not restarted a few health intervals later.
    assert_eq!(
        sup.wait_for(Duration::from_secs(5), |s| !matches!(
            s,
            DaemonStatus::StoppedOutside
        )),
        None
    );
    assert_eq!(sup.stop(), StopOutcome::NotRunning);
}

#[test]
fn a_port_held_by_another_program_moves_the_daemon_and_is_saved() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path());
    let settings_file = config.launcher.paths.settings_file();
    let foreign = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = foreign.local_addr().unwrap().port();
    LocalDaemonSettings { port: taken }
        .save(&settings_file)
        .unwrap();

    let sup = DaemonSupervisor::start(config, MemoryStore::default());
    let daemon = wait_running(&sup);
    assert_ne!(daemon.http_addr.port(), taken);
    assert_eq!(
        sup.take_notices(),
        [DaemonNotice::PortChanged {
            from: taken,
            to: daemon.http_addr.port()
        }]
    );
    assert_eq!(
        LocalDaemonSettings::load(&settings_file).port,
        daemon.http_addr.port()
    );
    assert_eq!(sup.stop(), StopOutcome::Graceful);
}

/// WI-5424: the daemon's password was reset outside the app (`rtbit auth reset-password`), so the
/// keychain's password no longer signs in. The supervisor checks it once and says so.
#[test]
fn a_stored_password_reset_outside_the_app_raises_existing_credentials() {
    use std::io::Write;
    use std::process::Stdio;

    let home = tempfile::tempdir().unwrap();
    let store = MemoryStore::default();
    let config = config(home.path());

    let sup = DaemonSupervisor::start(config.clone(), store.clone());
    wait_running(&sup);
    let (_, stored) = sup.credentials().expect("provisioned password");
    assert!(sup.take_notices().is_empty(), "a fresh password signs in");
    assert_eq!(sup.stop(), StopOutcome::Graceful);

    let mut reset = std::process::Command::new(&config.launcher.rtbit)
        .envs(config.launcher.env.iter().map(|(k, v)| (k, v)))
        .args(["auth", "reset-password", "-u", &config.username])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        reset.stdin.take().unwrap(),
        "{}",
        AdminPassword::generate().expose()
    )
    .unwrap();
    assert!(reset.wait().unwrap().success());

    let sup = DaemonSupervisor::start(config, store.clone());
    wait_running(&sup);
    assert_eq!(sup.take_notices(), [DaemonNotice::ExistingCredentials]);
    assert!(
        sup.credentials().is_none(),
        "the stale password is not offered"
    );
    assert_eq!(
        store.load(KEYCHAIN_KEY).unwrap().as_deref(),
        Some(stored.expose()),
        "the keychain is left alone"
    );
    // Without a working password the app cannot ask for a graceful shutdown.
    assert_eq!(sup.stop(), StopOutcome::Killed);
}
