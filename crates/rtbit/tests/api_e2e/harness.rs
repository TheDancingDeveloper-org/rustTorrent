use std::{
    collections::HashMap,
    io::Write,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

const RTBIT: &str = env!("CARGO_BIN_EXE_rtbit");
const ADMIN_USER: &str = "e2eadmin";
const ADMIN_PASS: &str = "e2epass-test-only";

// ── Port allocation ──

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// ── Command helpers ──

fn rtbit_cmd(home: &Path) -> Command {
    let mut cmd = Command::new(RTBIT);
    cmd.env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_STATE_HOME", home.join("state"));
    cmd
}

pub fn provision_auth(home: &Path) {
    let out = {
        let mut child = rtbit_cmd(home)
            .args(["auth", "provision", "-u", ADMIN_USER])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rtbit auth provision");
        writeln!(child.stdin.take().unwrap(), "{ADMIN_PASS}").unwrap();
        child.wait_with_output().unwrap()
    };
    assert!(
        out.status.success(),
        "provision failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ── Daemon ──

pub struct Daemon {
    child: Option<Child>,
    pub addr: SocketAddr,
    pub home: PathBuf,
    pub download_dir: PathBuf,
    pub persistence_dir: PathBuf,
    global_args: Vec<String>,
    start_args: Vec<String>,
    live: bool,
}

impl Daemon {
    /// Start a daemon. `global_args` go before `server start` (e.g. --listen-port,
    /// --ratelimit-download, --tracker-refresh-interval). `start_args` go after
    /// `server start` (e.g. --completed-folder).
    pub fn start(home: &Path, global_args: &[&str], start_args: &[&str]) -> Self {
        Self::start_inner(home, global_args, start_args, false)
    }

    /// Start a daemon for the live-network suite: DHT, LSD and outbound
    /// fetches stay at their defaults (on), so the daemon can find real peers.
    /// UPnP stays off; tests must not touch the runner's router.
    pub fn start_live(home: &Path, global_args: &[&str], start_args: &[&str]) -> Self {
        Self::start_inner(home, global_args, start_args, true)
    }

    fn start_inner(home: &Path, global_args: &[&str], start_args: &[&str], live: bool) -> Self {
        let download_dir = home.join("downloads");
        let persistence_dir = home.join("session");
        std::fs::create_dir_all(&download_dir).unwrap();
        std::fs::create_dir_all(&persistence_dir).unwrap();

        let log_file = home.join("rtbit.log");
        let mut cmd = rtbit_cmd(home);
        if live {
            cmd.args(["--disable-upnp-port-forward"]);
        } else {
            cmd.args([
                "--disable-dht",
                "--disable-dht-persistence",
                "--disable-upnp-port-forward",
                "--disable-lsd",
                "--fetch-allowlist",
                "127.0.0.1,localhost",
            ]);
        }
        cmd.args(["--http-api-listen-addr", "127.0.0.1:0", "--log-file"]);
        cmd.arg(&log_file);
        for arg in global_args {
            cmd.arg(arg);
        }
        cmd.args(["server", "start", "--fastresume", "--persistence-location"]);
        cmd.arg(&persistence_dir);
        cmd.arg(&download_dir);
        for arg in start_args {
            cmd.arg(arg);
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let child = cmd.spawn().expect("spawn rtbit server");
        let mut daemon = Self {
            child: Some(child),
            addr: "127.0.0.1:0".parse().unwrap(),
            home: home.to_owned(),
            download_dir,
            persistence_dir,
            global_args: global_args.iter().map(|s| s.to_string()).collect(),
            start_args: start_args.iter().map(|s| s.to_string()).collect(),
            live,
        };
        // Read the actual listening addr from daemon.json once it appears.
        let state_path = daemon.persistence_dir.join("daemon.json");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if Instant::now() > deadline {
                if let Some(ref mut child) = daemon.child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                daemon.child = None;
                let log = std::fs::read_to_string(&log_file).unwrap_or_default();
                let tail: String = log.lines().rev().take(30).collect::<Vec<_>>().join("\n");
                panic!("daemon did not write daemon.json within 30s\nlog tail:\n{tail}");
            }
            if let Ok(bytes) = std::fs::read(&state_path) {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    if let Some(addr_str) = val["http_addr"].as_str() {
                        if let Ok(actual_addr) = addr_str.parse::<SocketAddr>() {
                            if actual_addr.port() != 0 {
                                daemon.addr = actual_addr;
                                break;
                            }
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        daemon.wait_healthy();
        daemon
    }

    fn wait_healthy(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if Instant::now() > deadline {
                panic!("daemon did not become healthy within 30s");
            }
            if let Ok(mut stream) =
                std::net::TcpStream::connect_timeout(&self.addr, Duration::from_millis(200))
            {
                use std::io::{Read, Write as IoWrite};
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.write_all(
                    b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                );
                let mut buf = String::new();
                let _ = stream.read_to_string(&mut buf);
                if buf.starts_with("HTTP/1.1 200") {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn client(&self) -> rtbit_client::Client {
        let mut client = rtbit_client::Client::new(&self.base_url()).unwrap();
        client.login(ADMIN_USER, ADMIN_PASS).await.unwrap();
        client
    }

    /// A fresh access token for raw HTTP calls the client does not cover.
    #[allow(dead_code)]
    pub async fn access_token(&self) -> String {
        let mut client = rtbit_client::Client::new(self.base_url()).unwrap();
        client
            .login(ADMIN_USER, ADMIN_PASS)
            .await
            .unwrap()
            .access_token
    }

    pub fn sigkill(&mut self) {
        if let Some(ref child) = self.child {
            unsafe {
                libc::kill(child.id() as i32, libc::SIGKILL);
            }
        }
        if let Some(ref mut child) = self.child {
            let _ = child.wait();
        }
        self.child = None;
    }

    /// Restart the daemon on the same dirs. The old process must already be stopped.
    pub fn restart(self) -> Self {
        assert!(self.child.is_none(), "stop the daemon before restarting");
        let global: Vec<String> = self.global_args.clone();
        let start: Vec<String> = self.start_args.clone();
        let home = self.home.clone();
        let live = self.live;
        // Remove stale daemon.json so the wait logic picks up the new one
        let _ = std::fs::remove_file(self.persistence_dir.join("daemon.json"));
        drop(self);

        let g: Vec<&str> = global.iter().map(|s| s.as_str()).collect();
        let s: Vec<&str> = start.iter().map(|s| s.as_str()).collect();
        Daemon::start_inner(&home, &g, &s, live)
    }

    /// The last `n` lines of the daemon log, for failure messages.
    #[allow(dead_code)]
    pub fn log_tail(&self, n: usize) -> String {
        let log = std::fs::read_to_string(self.home.join("rtbit.log")).unwrap_or_default();
        let mut lines: Vec<&str> = log.lines().rev().take(n).collect();
        lines.reverse();
        lines.join("\n")
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(ref child) = self.child {
            unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            }
        }
        if let Some(ref mut child) = self.child {
            let _ = child.wait();
        }
    }
}

// ── Stub HTTP tracker ──
// A minimal HTTP tracker that tracks peer registrations and returns peer lists.
// Peers announce with info_hash, port, event. The tracker returns compact peer
// responses.

pub struct StubTracker {
    addr: SocketAddr,
    _handle: std::thread::JoinHandle<()>,
}

impl StubTracker {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let peers: Arc<Mutex<HashMap<[u8; 20], Vec<(std::net::Ipv4Addr, u16)>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let handle = {
            let peers = peers.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    let peers = peers.clone();
                    std::thread::spawn(move || handle_tracker_request(stream, &peers));
                }
            })
        };

        Self {
            addr,
            _handle: handle,
        }
    }

    pub fn announce_url(&self) -> String {
        format!("http://{}/announce", self.addr)
    }
}

fn handle_tracker_request(
    mut stream: std::net::TcpStream,
    peers: &Mutex<HashMap<[u8; 20], Vec<(std::net::Ipv4Addr, u16)>>>,
) {
    use std::io::{BufRead, BufReader, Write as IoWrite};

    let reader = BufReader::new(&stream);
    let mut request_line = String::new();
    let mut reader = reader;
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    // Drain headers
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
    }

    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();

    if !path.starts_with("/announce") {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
        return;
    }

    let query = path.split('?').nth(1).unwrap_or("");
    let params = parse_query(query);

    let info_hash = match params.get("info_hash") {
        Some(ih) if ih.len() == 20 => {
            let mut arr = [0u8; 20];
            arr.copy_from_slice(ih);
            arr
        }
        _ => {
            let body = bencode_tracker_error("missing or invalid info_hash");
            send_tracker_response(&mut stream, &body);
            return;
        }
    };

    let port: u16 = params
        .get("port")
        .and_then(|p| std::str::from_utf8(p).ok()?.parse().ok())
        .unwrap_or(0);
    let peer_ip = stream
        .peer_addr()
        .map(|a| match a {
            SocketAddr::V4(v4) => *v4.ip(),
            _ => std::net::Ipv4Addr::LOCALHOST,
        })
        .unwrap_or(std::net::Ipv4Addr::LOCALHOST);

    let event = params
        .get("event")
        .and_then(|e| std::str::from_utf8(e).ok())
        .unwrap_or("");

    let mut map = peers.lock().unwrap();
    let peer_list = map.entry(info_hash).or_default();

    if event != "stopped" && port > 0 {
        let entry = (peer_ip, port);
        if !peer_list.contains(&entry) {
            peer_list.push(entry);
        }
    }

    // Build compact peer list (excluding the requester)
    let mut compact = Vec::new();
    for (ip, p) in peer_list.iter() {
        if *p == port && *ip == peer_ip {
            continue;
        }
        compact.extend_from_slice(&ip.octets());
        compact.extend_from_slice(&p.to_be_bytes());
    }

    // Bencode response: d8:completei1e10:incompletei0e8:intervali30e5:peers<compact>e
    let mut body = Vec::new();
    body.extend(b"d8:completei1e10:incompletei0e8:intervali30e5:peers");
    body.extend(compact.len().to_string().as_bytes());
    body.push(b':');
    body.extend(&compact);
    body.push(b'e');

    send_tracker_response(&mut stream, &body);
}

fn send_tracker_response(stream: &mut std::net::TcpStream, body: &[u8]) {
    use std::io::Write as IoWrite;
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
}

fn bencode_tracker_error(msg: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(b"d14:failure reason");
    body.extend(msg.len().to_string().as_bytes());
    body.push(b':');
    body.extend(msg.as_bytes());
    body.push(b'e');
    body
}

fn parse_query(query: &str) -> HashMap<String, Vec<u8>> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            map.insert(url_decode_str(key), url_decode(value));
        }
    }
    map
}

fn url_decode_str(s: &str) -> String {
    String::from_utf8_lossy(&url_decode(s)).to_string()
}

fn url_decode(s: &str) -> Vec<u8> {
    let mut result = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                result.push(byte);
                i += 3;
                continue;
            }
        }
        result.push(bytes[i]);
        i += 1;
    }
    result
}

// ── Static HTTP server ──

#[allow(dead_code)]
pub struct StaticHttpServer {
    addr: SocketAddr,
    _handle: std::thread::JoinHandle<()>,
}

impl StaticHttpServer {
    pub fn start_on_port(port: u16, routes: Vec<(String, String, Vec<u8>)>) -> Self {
        let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = Arc::new(routes);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let routes = routes.clone();
                std::thread::spawn(move || serve_static(stream, &routes));
            }
        });
        Self {
            addr,
            _handle: handle,
        }
    }

    #[allow(dead_code)]
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

fn serve_static(mut stream: std::net::TcpStream, routes: &[(String, String, Vec<u8>)]) {
    use std::io::{BufRead, BufReader, Write as IoWrite};
    let reader = BufReader::new(&stream);
    let mut request_line = String::new();
    let mut reader = reader;
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
    }
    if let Some((_, ct, body)) = routes.iter().find(|(p, _, _)| *p == path) {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(body);
    } else {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
    }
}

// ── Payload creation ──

pub fn create_test_payload(dir: &Path, files: &[(&str, usize)]) -> Vec<(String, [u8; 32])> {
    let mut results = Vec::new();
    for (name, size) in files {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let data = deterministic_data(*size, name);
        std::fs::write(&path, &data).unwrap();
        let hash: [u8; 32] = Sha256::digest(&data).into();
        results.push((name.to_string(), hash));
    }
    results
}

fn deterministic_data(size: usize, seed: &str) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let seed_hash: [u8; 32] = hasher.finalize().into();
    let mut data = Vec::with_capacity(size);
    let mut state = seed_hash;
    while data.len() < size {
        let mut h = Sha256::new();
        h.update(&state);
        h.update(&(data.len() as u64).to_le_bytes());
        state = h.finalize().into();
        let remaining = size - data.len();
        data.extend_from_slice(&state[..remaining.min(32)]);
    }
    data
}

// ── Torrent file creation ──

pub fn create_torrent_file(
    data_dir: &Path,
    torrent_path: &Path,
    piece_length: u32,
    tracker_url: Option<&str>,
) {
    use sha1::{Digest as Sha1Digest, Sha1};

    let mut files_meta: Vec<(Vec<String>, u64)> = Vec::new();
    collect_file_meta(data_dir, data_dir, &mut files_meta);
    files_meta.sort_by(|a, b| a.0.cmp(&b.0));

    // Read all data in sorted file order for piece hashing
    let mut all_data = Vec::new();
    for (components, _) in &files_meta {
        let mut path = data_dir.to_owned();
        for c in components {
            path = path.join(c);
        }
        all_data.extend(std::fs::read(&path).unwrap());
    }

    let mut pieces = Vec::new();
    for chunk in all_data.chunks(piece_length as usize) {
        pieces.extend_from_slice(&Sha1::digest(chunk));
    }

    let dir_name = data_dir.file_name().unwrap().to_string_lossy().to_string();

    let info = if files_meta.len() == 1 && files_meta[0].0.len() == 1 {
        benc_dict(&[
            ("length", BVal::Int(files_meta[0].1 as i64)),
            ("name", BVal::Str(files_meta[0].0[0].clone())),
            ("piece length", BVal::Int(piece_length as i64)),
            ("pieces", BVal::Bytes(pieces)),
        ])
    } else {
        let file_list: Vec<BVal> = files_meta
            .iter()
            .map(|(comps, len)| {
                benc_dict(&[
                    ("length", BVal::Int(*len as i64)),
                    (
                        "path",
                        BVal::List(comps.iter().map(|c| BVal::Str(c.clone())).collect()),
                    ),
                ])
            })
            .collect();
        benc_dict(&[
            ("files", BVal::List(file_list)),
            ("name", BVal::Str(dir_name)),
            ("piece length", BVal::Int(piece_length as i64)),
            ("pieces", BVal::Bytes(pieces)),
        ])
    };

    let mut top_entries: Vec<(&str, BVal)> = Vec::new();
    if let Some(url) = tracker_url {
        top_entries.push(("announce", BVal::Str(url.to_string())));
    }
    top_entries.push(("info", info));

    let torrent = benc_dict(&top_entries);
    std::fs::write(torrent_path, benc_encode(&torrent)).unwrap();
}

fn collect_file_meta(root: &Path, dir: &Path, files: &mut Vec<(Vec<String>, u64)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_file_meta(root, &path, files);
        } else {
            let rel = path.strip_prefix(root).unwrap();
            let components: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            let len = std::fs::metadata(&path).unwrap().len();
            files.push((components, len));
        }
    }
}

// Minimal bencode
#[derive(Clone)]
pub enum BVal {
    Int(i64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<BVal>),
    Dict(Vec<(String, BVal)>),
}

pub fn benc_dict(entries: &[(&str, BVal)]) -> BVal {
    let mut sorted: Vec<(String, BVal)> = entries
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    BVal::Dict(sorted)
}

pub fn benc_encode(val: &BVal) -> Vec<u8> {
    let mut out = Vec::new();
    benc_into(val, &mut out);
    out
}

fn benc_into(val: &BVal, out: &mut Vec<u8>) {
    match val {
        BVal::Int(n) => {
            out.push(b'i');
            out.extend(n.to_string().as_bytes());
            out.push(b'e');
        }
        BVal::Str(s) => {
            out.extend(s.len().to_string().as_bytes());
            out.push(b':');
            out.extend(s.as_bytes());
        }
        BVal::Bytes(b) => {
            out.extend(b.len().to_string().as_bytes());
            out.push(b':');
            out.extend(b);
        }
        BVal::List(items) => {
            out.push(b'l');
            for item in items {
                benc_into(item, out);
            }
            out.push(b'e');
        }
        BVal::Dict(entries) => {
            out.push(b'd');
            for (key, val) in entries {
                out.extend(key.len().to_string().as_bytes());
                out.push(b':');
                out.extend(key.as_bytes());
                benc_into(val, out);
            }
            out.push(b'e');
        }
    }
}

// ── File helpers ──

pub fn sha256_file(path: &Path) -> [u8; 32] {
    Sha256::digest(std::fs::read(path).unwrap()).into()
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

// ── Polling helpers ──

pub async fn wait_torrent_finished(client: &mut rtbit_client::Client, id: u64, timeout_secs: u64) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut last_print = Instant::now() - Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < deadline,
            "torrent {id} did not finish within {timeout_secs}s"
        );
        let list = client.torrents_with_stats().await.unwrap();
        if let Some(t) = list.torrents.iter().find(|t| t.id == Some(id)) {
            if let Some(stats) = &t.stats {
                if stats.finished {
                    return;
                }
                if last_print.elapsed() > Duration::from_secs(5) {
                    eprintln!(
                        "[wait] torrent {id}: state={:?} progress={}/{} finished={} error={:?}",
                        stats.state,
                        stats.progress_bytes,
                        stats.total_bytes,
                        stats.finished,
                        stats.error,
                    );
                    last_print = Instant::now();
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub async fn wait_torrent_partial(
    client: &mut rtbit_client::Client,
    id: u64,
    min_bytes: u64,
    timeout_secs: u64,
) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        assert!(
            Instant::now() < deadline,
            "torrent {id} did not reach {min_bytes} bytes within {timeout_secs}s"
        );
        let list = client.torrents_with_stats().await.unwrap();
        if let Some(t) = list.torrents.iter().find(|t| t.id == Some(id)) {
            if let Some(stats) = &t.stats {
                // Initialization reports bytes checked, which reset when downloading starts.
                if stats.state == Some(rtbit_client::TorrentState::Live)
                    && stats.progress_bytes >= min_bytes
                    && stats.progress_bytes < stats.total_bytes
                {
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub async fn wait_torrent_count(client: &mut rtbit_client::Client, count: u64, timeout_secs: u64) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        assert!(
            Instant::now() < deadline,
            "torrent count did not reach {count} within {timeout_secs}s"
        );
        let list = client.torrents().await.unwrap();
        if list.total >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
