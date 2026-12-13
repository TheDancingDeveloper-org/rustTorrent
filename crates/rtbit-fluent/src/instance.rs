//! Command-line add and single-instance handover (WI-5542).
//!
//! `rtbit-fluent <file.torrent|magnet:…>…` opens the Add dialog prefilled. Only one instance
//! runs per user: a later launch sends its targets to the running one over a local socket,
//! which raises its window, and exits.
//!
//! The transport is a Unix socket in the user's runtime directory on Unix, and a loopback TCP
//! port on Windows, guarded by a random token kept in a file only the user can read. One
//! line goes each way: the client's JSON [`Handover`], then `ok`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Something to add, taken from the command line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchTarget {
    Magnet(String),
    /// An absolute path to a `.torrent` file.
    File(PathBuf),
}

/// The positional arguments as targets. Flags (`--…`) are skipped; relative paths are made
/// absolute against `cwd`, since the running instance may have another working directory.
#[must_use]
pub fn parse_targets<I, S>(args: I, cwd: &Path) -> Vec<LaunchTarget>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .filter_map(|arg| {
            let arg = arg.as_ref().trim();
            if arg.is_empty() || arg.starts_with("--") {
                None
            } else if arg
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"))
            {
                Some(LaunchTarget::Magnet(arg.to_owned()))
            } else {
                let path = arg.strip_prefix("file://").unwrap_or(arg);
                Some(LaunchTarget::File(cwd.join(path)))
            }
        })
        .collect()
}

/// What a second instance sends.
#[derive(Debug, Serialize, Deserialize)]
struct Handover {
    token: String,
    targets: Vec<LaunchTarget>,
}

const ACK: &str = "ok";
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// A handover line larger than this is refused.
const MAX_LINE: u64 = 1 << 20;

/// Read one handover from `stream`, check its token, acknowledge it.
fn serve_one<S: Read + Write>(stream: S, token: &str) -> Option<Vec<LaunchTarget>> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    (&mut reader).take(MAX_LINE).read_line(&mut line).ok()?;
    let handover: Handover = serde_json::from_str(line.trim()).ok()?;
    if handover.token != token {
        return None;
    }
    let mut stream = reader.into_inner();
    let _ = writeln!(stream, "{ACK}");
    Some(handover.targets)
}

/// Send `targets` over `stream` and wait for the acknowledgement.
fn send_one<S: Read + Write>(mut stream: S, token: &str, targets: &[LaunchTarget]) -> bool {
    let handover = Handover {
        token: token.to_owned(),
        targets: targets.to_vec(),
    };
    let Ok(json) = serde_json::to_string(&handover) else {
        return false;
    };
    if writeln!(stream, "{json}")
        .and_then(|()| stream.flush())
        .is_err()
    {
        return false;
    }
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).is_ok() && reply.trim() == ACK
}

/// The first instance's end: handovers arrive on [`Instance::poll`].
pub struct Instance {
    rx: mpsc::Receiver<Vec<LaunchTarget>>,
}

impl Instance {
    /// The next handover, if one arrived. Each one asks for the window to be raised; its
    /// targets (possibly none) go to the Add dialog.
    #[must_use]
    pub fn poll(&self) -> Option<Vec<LaunchTarget>> {
        self.rx.try_recv().ok()
    }
}

/// The outcome of [`acquire`].
pub enum Acquired {
    /// This process is the instance; it listens for later launches.
    Primary(Instance),
    /// Another instance took the targets; this process should exit.
    HandedOver,
    /// No socket could be used: run on without single-instance handover.
    Unavailable,
}

/// Hand `targets` to a running instance, or become the instance, using `dir` for the socket
/// (Unix) or the port file (Windows).
pub fn acquire(dir: &Path, targets: &[LaunchTarget]) -> Acquired {
    if std::fs::create_dir_all(dir).is_err() {
        return Acquired::Unavailable;
    }
    transport::acquire(dir, targets)
}

/// The per-user directory for the socket: `$XDG_RUNTIME_DIR` when set, else the app's
/// config directory.
#[must_use]
pub fn default_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join("rustTorrent"));
    }
    crate::daemon::DaemonPaths::for_current_user().map(|p| p.config_dir)
}

fn spawn_server<L, S>(listener: L, token: String) -> Instance
where
    L: IntoIterator<Item = std::io::Result<S>> + Send + 'static,
    S: Read + Write + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("rtbit-instance".to_owned())
        .spawn(move || {
            for stream in listener.into_iter().flatten() {
                if let Some(targets) = serve_one(stream, &token)
                    && tx.send(targets).is_err()
                {
                    return;
                }
            }
        })
        .ok();
    Instance { rx }
}

#[cfg(unix)]
mod transport {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    use super::{Acquired, IO_TIMEOUT, LaunchTarget, send_one, spawn_server};

    const SOCKET: &str = "rtbit-fluent.sock";

    pub fn acquire(dir: &Path, targets: &[LaunchTarget]) -> Acquired {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let path = dir.join(SOCKET);
        if let Ok(stream) = UnixStream::connect(&path) {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            if send_one(stream, "", targets) {
                return Acquired::HandedOver;
            }
        }
        // Nobody answered: the socket is stale (or absent). Take it over.
        let _ = std::fs::remove_file(&path);
        match UnixListener::bind(&path) {
            Ok(listener) => {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                let streams = std::iter::from_fn(move || {
                    Some(listener.accept().map(|(s, _)| {
                        let _ = s.set_read_timeout(Some(IO_TIMEOUT));
                        s
                    }))
                });
                Acquired::Primary(spawn_server(streams, String::new()))
            }
            Err(_) => Acquired::Unavailable,
        }
    }
}

#[cfg(not(unix))]
mod transport {
    pub use super::tcp::acquire;
}

/// Loopback TCP with a token file, the Windows transport. Built on every platform so the
/// tests cover it.
#[cfg_attr(unix, allow(dead_code))]
mod tcp {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::path::Path;

    use super::{Acquired, IO_TIMEOUT, LaunchTarget, send_one, spawn_server};

    const PORT_FILE: &str = "rtbit-fluent.instance";

    pub fn acquire(dir: &Path, targets: &[LaunchTarget]) -> Acquired {
        let file = dir.join(PORT_FILE);
        if let Some((port, token)) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| parse(&text))
            && let Ok(stream) =
                TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), IO_TIMEOUT)
        {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            if send_one(stream, &token, targets) {
                return Acquired::HandedOver;
            }
        }
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
            return Acquired::Unavailable;
        };
        let Ok(addr) = listener.local_addr() else {
            return Acquired::Unavailable;
        };
        let token = new_token();
        if std::fs::write(&file, format!("{} {token}\n", addr.port())).is_err() {
            return Acquired::Unavailable;
        }
        let streams = std::iter::from_fn(move || {
            Some(listener.accept().map(|(s, _)| {
                let _ = s.set_read_timeout(Some(IO_TIMEOUT));
                s
            }))
        });
        Acquired::Primary(spawn_server(streams, token))
    }

    fn parse(text: &str) -> Option<(u16, String)> {
        let mut parts = text.split_whitespace();
        let port = parts.next()?.parse().ok()?;
        let token = parts.next()?.to_owned();
        Some((port, token))
    }

    fn new_token() -> String {
        use rand::RngExt as _;
        let mut rng = rand::rng();
        (0..32)
            .map(|_| char::from(b"0123456789abcdef"[rng.random_range(0..16)]))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(instance: &Instance) -> Vec<LaunchTarget> {
        for _ in 0..200 {
            if let Some(targets) = instance.poll() {
                return targets;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no handover arrived");
    }

    #[test]
    fn parses_magnets_files_and_skips_flags() {
        let targets = parse_targets(
            [
                "--minimized",
                "MAGNET:?xt=urn:btih:abc",
                "a.torrent",
                "/x/b.torrent",
                "",
            ],
            Path::new("/home/u"),
        );
        assert_eq!(
            targets,
            vec![
                LaunchTarget::Magnet("MAGNET:?xt=urn:btih:abc".to_owned()),
                LaunchTarget::File(PathBuf::from("/home/u/a.torrent")),
                LaunchTarget::File(PathBuf::from("/x/b.torrent")),
            ]
        );
    }

    fn check_handover(acquire: fn(&Path, &[LaunchTarget]) -> Acquired) {
        let dir = tempfile::tempdir().unwrap();
        let Acquired::Primary(first) = acquire(dir.path(), &[]) else {
            panic!("the first launch must become the instance");
        };
        let sent = vec![
            LaunchTarget::Magnet("magnet:?xt=urn:btih:abc".to_owned()),
            LaunchTarget::File(PathBuf::from("/x/a.torrent")),
        ];
        assert!(matches!(acquire(dir.path(), &sent), Acquired::HandedOver));
        assert_eq!(wait_for(&first), sent);
        // A bare second launch still reaches the first, to raise its window.
        assert!(matches!(acquire(dir.path(), &[]), Acquired::HandedOver));
        assert_eq!(wait_for(&first), vec![]);
    }

    #[test]
    fn a_second_launch_hands_its_targets_to_the_first() {
        check_handover(super::acquire);
    }

    #[cfg(unix)]
    #[test]
    fn the_tcp_transport_hands_over_and_checks_the_token() {
        check_handover(tcp::acquire);
        // A wrong token is not acknowledged.
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || serve_one(a, "secret"));
        assert!(!send_one(b, "guess", &[]));
        assert_eq!(server.join().unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_socket_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rtbit-fluent.sock");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert!(matches!(acquire(dir.path(), &[]), Acquired::Primary(_)));
    }
}
