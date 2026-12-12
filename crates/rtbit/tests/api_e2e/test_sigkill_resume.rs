use tempfile::TempDir;

use crate::harness::{
    self, Daemon, StubTracker, copy_dir_recursive, create_test_payload, create_torrent_file,
    sha256_file, wait_torrent_finished, wait_torrent_partial,
};

/// SIGKILL mid-download and resume.
///
/// 1. Start a throttled download so it takes long enough to kill mid-flight
/// 2. Wait until some bytes are persisted
/// 3. SIGKILL the daemon
/// 4. Restart against the same persistence and data dirs
/// 5. Verify fastresume kicks in and download completes to 100% with correct SHA256
#[tokio::test(flavor = "multi_thread")]
#[ignore = "e2e: boots real daemons, runs in merge queue"]
async fn sigkill_mid_download_resumes() {
    let root = TempDir::with_prefix("api_e2e_sigkill_").unwrap();
    let payload_name = "sigkill-payload";

    // Large enough payload so SIGKILL can land mid-download (256 KiB, small piece size)
    let payload_root = root.path().join(payload_name);
    std::fs::create_dir_all(&payload_root).unwrap();
    let digests = create_test_payload(&payload_root, &[("big.bin", 262144)]);

    let tracker = StubTracker::start();

    let torrent_dir = root.path().join("torrents");
    std::fs::create_dir_all(&torrent_dir).unwrap();
    let torrent_path = torrent_dir.join("sigkill.torrent");
    // 8 KiB pieces → 32 pieces for 256 KiB
    create_torrent_file(
        &payload_root,
        &torrent_path,
        8192,
        Some(&tracker.announce_url()),
    );
    let torrent_bytes = std::fs::read(&torrent_path).unwrap();

    // ── Seeder ──
    let seeder_home = root.path().join("seeder");
    std::fs::create_dir_all(&seeder_home).unwrap();
    harness::provision_auth(&seeder_home);

    let seeder_bt_port = harness::free_port();
    let seeder_bt_str = seeder_bt_port.to_string();
    let seeder = Daemon::start(
        &seeder_home,
        &[
            "--listen-port",
            &seeder_bt_str,
            "--announce-port",
            &seeder_bt_str,
            "--listen-ip",
            "127.0.0.1",
        ],
        &[],
    );
    copy_dir_recursive(&payload_root, &seeder.download_dir);

    let mut seeder_client = seeder.client().await;
    seeder_client
        .add_torrent_file(
            &torrent_bytes,
            Some(seeder.download_dir.to_str().unwrap()),
            None,
            false,
        )
        .await
        .unwrap();

    let seeder_list = seeder_client.torrents_with_stats().await.unwrap();
    let seeder_tid = seeder_list.torrents[0].id.unwrap();
    wait_torrent_finished(&mut seeder_client, seeder_tid, 60).await;

    // ── Downloader (throttled) ──
    let dl_home = root.path().join("downloader");
    std::fs::create_dir_all(&dl_home).unwrap();
    harness::provision_auth(&dl_home);

    let dl_bt_port = harness::free_port();
    let dl_bt_str = dl_bt_port.to_string();
    let mut dl = Daemon::start(
        &dl_home,
        &[
            "--listen-port",
            &dl_bt_str,
            "--announce-port",
            &dl_bt_str,
            "--listen-ip",
            "127.0.0.1",
            "--ratelimit-download",
            "32768",
        ],
        &[],
    );

    let mut dl_client = dl.client().await;
    dl_client
        .add_torrent_file(&torrent_bytes, None, None, false)
        .await
        .unwrap();

    let list = dl_client.torrents_with_stats().await.unwrap();
    let dl_tid = list.torrents[0].id.unwrap();

    // Wait until at least 16 KiB (2 pieces) are downloaded
    wait_torrent_partial(&mut dl_client, dl_tid, 16384, 30).await;

    // Verify some progress
    let list = dl_client.torrents_with_stats().await.unwrap();
    let progress_before = list.torrents[0].stats.as_ref().unwrap().progress_bytes;
    assert!(
        progress_before >= 16384,
        "expected partial download, got {progress_before}"
    );

    // ── SIGKILL ──
    dl.sigkill();

    // Brief pause to ensure the process is dead
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    // ── Restart ──
    let dl = dl.restart();
    let mut dl_client = dl.client().await;

    // The torrent should be restored from persistence with fastresume
    let list = dl_client.torrents_with_stats().await.unwrap();
    assert_eq!(list.total, 1, "torrent restored after restart");
    let dl_tid = list.torrents[0].id.unwrap();

    // Wait for completion — fastresume should skip already-verified pieces
    wait_torrent_finished(&mut dl_client, dl_tid, 120).await;

    // ── Verify SHA256 ──
    let check_root = dl.download_dir.join(payload_name);
    // The file may be a single-file torrent (just "big.bin" in download_dir)
    // or in a subdirectory
    let big_path = if check_root.join("big.bin").exists() {
        check_root.join("big.bin")
    } else {
        dl.download_dir.join("big.bin")
    };
    assert!(big_path.exists(), "downloaded file: {}", big_path.display());
    assert_eq!(
        sha256_file(&big_path),
        digests[0].1,
        "SHA256 matches after resume"
    );
}
