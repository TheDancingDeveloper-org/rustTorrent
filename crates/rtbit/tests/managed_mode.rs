//! Managed-mode support used by the desktop shell: the run-dir lock with `daemon.json`, and
//! `rtbit auth provision`. These run the real binary with an isolated home directory.
#![cfg(target_os = "linux")]

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const RTBIT: &str = env!("CARGO_BIN_EXE_rtbit");
const EXIT_ALREADY_RUNNING: i32 = 3;
const EXIT_ALREADY_PROVISIONED: i32 = 4;

/// A command whose user directories all point into `home`, so nothing touches the real ones.
fn rtbit(home: &Path) -> Command {
    let mut cmd = Command::new(RTBIT);
    cmd.env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_STATE_HOME", home.join("state"));
    cmd
}

fn provision(home: &Path, user: &str, password: &str) -> Output {
    let mut child = rtbit(home)
        .args(["auth", "provision", "-u", user])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rtbit");
    writeln!(child.stdin.take().unwrap(), "{password}").unwrap();
    child.wait_with_output().unwrap()
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}

#[test]
fn provision_creates_once_and_never_leaks_the_password() {
    let home = tempfile::tempdir().unwrap();
    let password = "pw-must-not-leak-7f3a9c";

    let first = provision(home.path(), "admin", password);
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    let second = provision(home.path(), "intruder", "other-password-1234");
    assert_eq!(
        second.status.code(),
        Some(EXIT_ALREADY_PROVISIONED),
        "{second:?}"
    );
    assert!(String::from_utf8_lossy(&second.stderr).contains("already exist"));

    let creds = find_file(home.path(), "credentials.json").expect("credentials.json");
    let on_disk = std::fs::read_to_string(&creds).unwrap();
    assert!(on_disk.contains("\"admin\""), "the first provision wins");
    assert!(!on_disk.contains("intruder"));

    for out in [&first, &second] {
        for stream in [&out.stdout, &out.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(password));
        }
    }
    assert!(!on_disk.contains(password));
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_server(home: &Path, run_dir: &Path, log: &Path) -> Command {
    let mut cmd = rtbit(home);
    cmd.args([
        "--disable-dht",
        "--disable-dht-persistence",
        "--disable-tcp-listen",
        "--disable-upnp-port-forward",
        "--disable-lsd",
        "--http-api-listen-addr",
        "127.0.0.1:0",
        "--log-file",
    ])
    .arg(log)
    .args(["server", "start", "--persistence-location"])
    .arg(run_dir)
    .arg(home.join("downloads"))
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    cmd
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn second_server_on_the_same_run_dir_is_refused_and_state_is_cleaned_up() {
    let home = tempfile::tempdir().unwrap();
    let run_dir = home.path().join("session");
    let state_path = run_dir.join("daemon.json");

    // A stale state file from a crashed run (free lock) must not block a start.
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(
        &state_path,
        r#"{"pid":999999,"http_addr":"127.0.0.1:1","version":"0","started_at":"x"}"#,
    )
    .unwrap();

    let first = Server(
        start_server(home.path(), &run_dir, &home.path().join("first.log"))
            .spawn()
            .unwrap(),
    );
    let pid = first.0.id();
    wait_for("daemon.json of the first server", || {
        std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .is_some_and(|v| v["pid"] == pid)
    });
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["version"], env!("CARGO_PKG_VERSION"));
    assert!(state["started_at"].as_str().is_some());
    let addr: std::net::SocketAddr = state["http_addr"].as_str().unwrap().parse().unwrap();
    assert_ne!(addr.port(), 0, "the bound port is recorded");
    // /healthz answers, without credentials, with the instance id from daemon.json.
    let instance_id = state["instance_id"].as_str().expect("instance_id");
    assert_eq!(instance_id.len(), 32, "{instance_id}");
    let healthz = {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        raw.to_ascii_lowercase()
    };
    assert!(healthz.starts_with("http/1.1 200"), "{healthz}");
    assert!(
        healthz.contains(&format!("x-rtbit-instance: {instance_id}\r\n")),
        "{healthz}"
    );

    let second = start_server(home.path(), &run_dir, &home.path().join("second.log"))
        .output()
        .unwrap();
    assert_eq!(
        second.status.code(),
        Some(EXIT_ALREADY_RUNNING),
        "{second:?}"
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("already running") && stderr.contains(&format!("pid {pid}")),
        "{stderr}"
    );
    // The refused start leaves the owner's state alone.
    assert!(state_path.exists());

    // A clean stop removes daemon.json.
    let mut first = first;
    // SAFETY: plain kill(2) on our own child.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    let status = first.0.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    assert!(!state_path.exists(), "daemon.json removed on clean exit");
}
