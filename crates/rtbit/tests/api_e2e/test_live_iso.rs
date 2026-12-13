//! Real-world E2E tests against the public BitTorrent swarm, using the
//! official Debian netinst ISO torrent (small, legally redistributable, and
//! seeded by Debian's own seeders around the clock).
//!
//! These tests need internet access and are opt-in: they are `#[ignore]`d,
//! and even with `--run-ignored` they skip unless `RTBIT_E2E_LIVE_ISOS=1`.
//! The deterministic `api_e2e` suite never touches the network.
//!
//! Knobs (all optional):
//! - `RTBIT_E2E_LIVE_TORRENT_URL`: the `.torrent` to use. Default: the
//!   current Debian amd64 netinst, discovered from the `bt-cd` listing.
//! - `RTBIT_E2E_LIVE_SHA256SUMS_URL`: checksum list for the full-download
//!   check. Default: Debian's `iso-cd/SHA256SUMS`.
//! - `RTBIT_E2E_LIVE_FULL=1`: download the whole ISO (~800 MB) and check its
//!   SHA-256 against the published list. Without it the tests download a few
//!   MiB, which is enough to prove discovery, piece verification and control.
//! - `RTBIT_E2E_LIVE_TIMEOUT_SECS`: timeout for each network wait (default 300).

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use rtbit_client::{Client, HookActionConfig, OnCompleteConfig, RateLimits, TorrentState};
use tempfile::TempDir;

use crate::harness::{Daemon, provision_auth, sha256_file, wait_torrent_finished};

const DEBIAN_BT_CD: &str = "https://cdimage.debian.org/debian-cd/current/amd64/bt-cd/";
const DEBIAN_SHA256SUMS: &str =
    "https://cdimage.debian.org/debian-cd/current/amd64/iso-cd/SHA256SUMS";
const MIB: u64 = 1024 * 1024;

/// `None` (and a printed reason) unless the live suite is switched on.
fn live_enabled(test: &str) -> bool {
    if std::env::var("RTBIT_E2E_LIVE_ISOS").as_deref() == Ok("1") {
        true
    } else {
        eprintln!("[{test}] skipped: set RTBIT_E2E_LIVE_ISOS=1 to run live-network ISO tests");
        false
    }
}

fn full_download() -> bool {
    std::env::var("RTBIT_E2E_LIVE_FULL").as_deref() == Ok("1")
}

fn net_timeout() -> u64 {
    std::env::var("RTBIT_E2E_LIVE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

/// Fetch a URL with curl. The test crate has no HTTP client of its own, and
/// the daemon's URL fetcher is exercised by the magnet and RSS paths instead.
fn http_get(url: &str) -> Vec<u8> {
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "--max-time", "120", url])
        .output()
        .expect("run curl");
    assert!(
        out.status.success(),
        "fetch {url} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// The `.torrent` URL to use and the ISO file name it carries.
fn torrent_url() -> (String, String) {
    if let Ok(url) = std::env::var("RTBIT_E2E_LIVE_TORRENT_URL") {
        let iso = url
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_end_matches(".torrent")
            .to_string();
        return (url, iso);
    }
    let listing = String::from_utf8(http_get(DEBIAN_BT_CD)).unwrap();
    let name = listing
        .split("href=\"")
        .skip(1)
        .filter_map(|s| s.split('"').next())
        .find(|h| h.starts_with("debian-") && h.ends_with("-amd64-netinst.iso.torrent"))
        .unwrap_or_else(|| panic!("no netinst torrent in {DEBIAN_BT_CD}"))
        .to_string();
    let iso = name.trim_end_matches(".torrent").to_string();
    (format!("{DEBIAN_BT_CD}{name}"), iso)
}

async fn only_torrent(client: &mut Client) -> rtbit_client::Torrent {
    let list = client.torrents_with_stats().await.unwrap();
    assert_eq!(list.total, 1, "expected exactly one torrent");
    list.torrents.into_iter().next().unwrap()
}

async fn stats_progress(client: &mut Client, id: u64) -> (u64, Option<TorrentState>) {
    let list = client.torrents_with_stats().await.unwrap();
    let t = list
        .torrents
        .iter()
        .find(|t| t.id == Some(id))
        .unwrap_or_else(|| panic!("torrent {id} missing"));
    let s = t.stats.as_ref().expect("stats");
    (s.progress_bytes, s.state)
}

/// Re-evaluate `$cond` (an expression that may `.await`) once a second
/// until it holds; on timeout, fail with the daemon's log tail.
macro_rules! wait_for {
    ($what:expr, $daemon:expr, $timeout:expr, $cond:expr) => {{
        let timeout_secs: u64 = $timeout;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            let done: bool = $cond;
            if done {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out after {timeout_secs}s waiting for {}\nlog tail:\n{}",
                $what,
                $daemon.log_tail(40)
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }};
}

/// `POST /torrents` with a magnet, waiting up to `timeout_secs` for the
/// daemon to resolve its metadata. The bearer token goes in a 0600 header
/// file, never in argv.
async fn add_magnet_waiting(daemon: &Daemon, magnet: &str, timeout_secs: u64) {
    use std::os::unix::fs::PermissionsExt;
    let token = daemon.access_token().await;
    let header = daemon.home.join("auth-header");
    std::fs::write(&header, format!("Authorization: Bearer {token}\n")).unwrap();
    std::fs::set_permissions(&header, std::fs::Permissions::from_mode(0o600)).unwrap();
    let url = format!("{}/torrents?overwrite=true&is_url=true", daemon.base_url());
    let header_arg = format!("@{}", header.display());
    let max_time = timeout_secs.to_string();
    let magnet = magnet.to_string();
    let out = tokio::task::spawn_blocking(move || {
        Command::new("curl")
            .args([
                "-sS",
                "-w",
                "\n%{http_code}",
                "--max-time",
                &max_time,
                "-H",
                &header_arg,
                "--data-binary",
                "@-",
                &url,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(magnet.as_bytes())?;
                child.wait_with_output()
            })
            .expect("run curl")
    })
    .await
    .unwrap();
    let _ = std::fs::remove_file(&header);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let status = stdout.lines().last().unwrap_or_default();
    assert!(
        out.status.success() && status.starts_with('2'),
        "magnet add failed: HTTP {status}: {stdout}{}\nlog tail:\n{}",
        String::from_utf8_lossy(&out.stderr),
        daemon.log_tail(40)
    );
}

fn start_live_daemon(home: &Path) -> Daemon {
    std::fs::create_dir_all(home).unwrap();
    provision_auth(home);
    let port = crate::harness::free_port().to_string();
    // TCP and uTP both on, so either transport can carry the swarm.
    Daemon::start_live(
        home,
        &["--listen-port", &port, "--peer-transport", "both"],
        &[],
    )
}

fn marker_hook(dir: &Path, name: &str) -> HookActionConfig {
    // Write then rename, so the marker appears only once it is complete.
    let path = dir.join(name);
    HookActionConfig {
        command: Some(format!(
            "printf '%s %s' \"$RTBIT_EVENT\" \"$RTBIT_INFO_HASH\" > '{p}.tmp' && mv '{p}.tmp' '{p}'",
            p = path.display()
        )),
        ..Default::default()
    }
}

/// Add the Debian netinst `.torrent` through the API and drive it through the
/// full lifecycle against real peers: hooks, tracker + peer discovery, piece
/// download and SHA-1 verification (recheck), pause/resume, rate limits and
/// delete with files. With `RTBIT_E2E_LIVE_FULL=1` it also completes the ISO
/// and checks its SHA-256 against Debian's published list.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: opt-in with RTBIT_E2E_LIVE_ISOS=1"]
async fn live_iso_torrent_file_lifecycle() {
    if !live_enabled("live_iso_torrent_file_lifecycle") {
        return;
    }
    let timeout = net_timeout();
    let (url, iso_name) = torrent_url();
    eprintln!("[live] torrent: {url}");
    let torrent_bytes = http_get(&url);

    let root = TempDir::with_prefix("api_e2e_live_").unwrap();
    let hooks_dir = root.path().join("hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    let daemon = start_live_daemon(&root.path().join("home"));
    let mut client = daemon.client().await;

    client
        .set_on_complete(&OnCompleteConfig {
            command: marker_hook(&hooks_dir, "completed").command,
            on_added: marker_hook(&hooks_dir, "added"),
            on_removed: marker_hook(&hooks_dir, "removed"),
            ..Default::default()
        })
        .await
        .unwrap();

    // ── Add (file) ──
    client
        .add_torrent_file(&torrent_bytes, None, None, false)
        .await
        .unwrap();
    let t = only_torrent(&mut client).await;
    let id = t.id.unwrap();
    let info_hash = t.info_hash.clone();
    assert!(t.total_pieces > 0, "torrent has pieces");
    eprintln!(
        "[live] added id={id} info_hash={info_hash} pieces={}",
        t.total_pieces
    );

    let added = hooks_dir.join("added");
    wait_for!("on_added hook", daemon, 30, { added.exists() });
    let body = std::fs::read_to_string(&added).unwrap();
    assert!(
        body.contains(&info_hash),
        "on_added saw the info hash: {body}"
    );

    // ── Peer discovery: a working tracker and live peers ──
    // Debian torrents carry a single tracker, so peers may come from it or
    // from the DHT; require live peers, and report the tracker state.
    wait_for!("a live peer", daemon, timeout, {
        let c = &mut client;
        c.peers(id)
            .await
            .map(|p| !p.peers.is_empty())
            .unwrap_or(false)
    });

    if let Ok(list) = client.trackers(id).await {
        for t in &list.trackers {
            eprintln!(
                "[live] tracker {} state={:?} error={:?}",
                t.url, t.state, t.last_error
            );
        }
    }

    // ── Download some verified pieces ──
    wait_for!("4 MiB downloaded", daemon, timeout, {
        let c = &mut client;
        stats_progress(c, id).await.0 >= 4 * MIB
    });
    let haves = client.haves(id).await.unwrap();
    assert!(
        haves.have_count() > 0,
        "some pieces verified and marked have"
    );

    // ── Pause: progress stops ──
    client.pause_torrent(id).await.unwrap();
    wait_for!("paused state", daemon, 30, {
        let c = &mut client;
        stats_progress(c, id).await.1 == Some(TorrentState::Paused)
    });
    let paused_at = stats_progress(&mut client, id).await.0;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        stats_progress(&mut client, id).await.0,
        paused_at,
        "no progress while paused"
    );

    // ── Recheck: the pieces on disk hash-verify again ──
    client.recheck_torrent(id).await.unwrap();
    wait_for!("recheck to finish", daemon, timeout, {
        let c = &mut client;
        !matches!(
            stats_progress(c, id).await.1,
            Some(TorrentState::Initializing)
        )
    });
    let rechecked = stats_progress(&mut client, id).await.0;
    assert!(
        rechecked >= paused_at * 9 / 10,
        "recheck kept the verified pieces ({rechecked} of {paused_at} bytes)"
    );

    // ── Rate limit, then resume ──
    let limit: u32 = 256 * 1024;
    client
        .set_limits(&RateLimits {
            download_bps: Some(limit),
            ..Default::default()
        })
        .await
        .unwrap();
    client.start_torrent(id).await.unwrap();
    wait_for!("live state after resume", daemon, 60, {
        let c = &mut client;
        stats_progress(c, id).await.1 == Some(TorrentState::Live)
    });
    // Let the limiter's bucket drain before measuring.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let before = stats_progress(&mut client, id).await.0;
    let window = Duration::from_secs(20);
    tokio::time::sleep(window).await;
    let delta = stats_progress(&mut client, id).await.0 - before;
    let ceiling = u64::from(limit) * window.as_secs() * 2;
    eprintln!("[live] {delta} bytes in {window:?} under a {limit} B/s limit");
    assert!(
        delta <= ceiling,
        "rate limit not enforced: {delta} bytes in {window:?} (ceiling {ceiling})"
    );
    client
        .set_limits(&RateLimits {
            download_bps: None,
            upload_bps: None,
            ..Default::default()
        })
        .await
        .unwrap();

    // ── Optional: full download, SHA-256 against the published list ──
    if full_download() {
        wait_torrent_finished(&mut client, id, timeout.max(1800)).await;
        let sums = String::from_utf8(http_get(
            &std::env::var("RTBIT_E2E_LIVE_SHA256SUMS_URL")
                .unwrap_or_else(|_| DEBIAN_SHA256SUMS.to_string()),
        ))
        .unwrap();
        let expected = sums
            .lines()
            .find_map(|l| {
                let (h, f) = l.split_once(char::is_whitespace)?;
                (f.trim().trim_start_matches('*') == iso_name).then(|| h.to_lowercase())
            })
            .unwrap_or_else(|| panic!("{iso_name} not in SHA256SUMS"));
        let iso_path = daemon.download_dir.join(&iso_name);
        let actual: String = sha256_file(&iso_path)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(actual, expected, "ISO SHA-256 matches Debian's SHA256SUMS");
        let completed = hooks_dir.join("completed");
        wait_for!("on-complete hook", daemon, 30, { completed.exists() });
    }

    // ── Delete with files ──
    client.delete_torrent(id).await.unwrap();
    wait_for!("torrent removed", daemon, 30, {
        let c = &mut client;
        c.torrents().await.map(|l| l.total == 0).unwrap_or(false)
    });
    let removed = hooks_dir.join("removed");
    wait_for!("on_removed hook", daemon, 30, { removed.exists() });
    wait_for!("ISO data deleted", daemon, 30, {
        !daemon.download_dir.join(&iso_name).exists()
    });
}

/// Add the same ISO as a bare `magnet:` link with no trackers, so the daemon
/// has to find peers over the DHT and fetch the metadata from them (BEP 9)
/// before any piece can download.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "live network: opt-in with RTBIT_E2E_LIVE_ISOS=1"]
async fn live_iso_magnet_via_dht() {
    if !live_enabled("live_iso_magnet_via_dht") {
        return;
    }
    let timeout = net_timeout();
    let (url, _) = torrent_url();
    let torrent_bytes = http_get(&url);

    let root = TempDir::with_prefix("api_e2e_live_magnet_").unwrap();
    let daemon = start_live_daemon(&root.path().join("home"));
    let mut client = daemon.client().await;

    // Learn the info hash from the .torrent through the API, then forget it.
    client
        .add_torrent_file(&torrent_bytes, None, None, true)
        .await
        .unwrap();
    let t = only_torrent(&mut client).await;
    let info_hash = t.info_hash.clone();
    let expected_pieces = t.total_pieces;
    client.forget_torrent(t.id.unwrap()).await.unwrap();
    wait_for!("forget", daemon, 30, {
        let c = &mut client;
        c.torrents().await.map(|l| l.total == 0).unwrap_or(false)
    });

    // ── Add (magnet, DHT only) ──
    let magnet = format!("magnet:?xt=urn:btih:{info_hash}");
    // The daemon answers a magnet add only once it has the metadata from the
    // swarm, which takes longer than the client's 5 s magnet timeout, so post
    // it with curl and the add timeout the daemon itself allows.
    add_magnet_waiting(&daemon, &magnet, timeout).await;
    let id = only_torrent(&mut client).await.id.unwrap();

    wait_for!("metadata from the swarm", daemon, timeout, {
        let c = &mut client;
        c.torrent(id)
            .await
            .map(|t| t.total_pieces == expected_pieces)
            .unwrap_or(false)
    });
    wait_for!("1 MiB downloaded over DHT-found peers", daemon, timeout, {
        let c = &mut client;
        stats_progress(c, id).await.0 >= MIB
    });

    client.delete_torrent(id).await.unwrap();
    wait_for!("torrent removed", daemon, 30, {
        let c = &mut client;
        c.torrents().await.map(|l| l.total == 0).unwrap_or(false)
    });
}
