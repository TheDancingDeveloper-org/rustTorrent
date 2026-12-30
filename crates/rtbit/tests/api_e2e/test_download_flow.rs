use tempfile::TempDir;

use crate::harness::{
    Daemon, StubTracker, copy_dir_recursive, create_test_payload, create_torrent_file,
    provision_auth, sha256_file, wait_torrent_finished,
};
use rtbit_client::{CategoryBody, OnCompleteConfig};

/// Full download → extract → move → forget/delete flow.
///
/// Two rtbit servers: a seeder and a downloader. A stub HTTP tracker connects
/// them. The downloader is driven exclusively via the HTTP API.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "e2e: boots real daemons, runs in merge queue"]
async fn download_extract_forget_delete() {
    let root = TempDir::with_prefix("api_e2e_flow_").unwrap();
    let payload_name = "test-payload";

    let payload_root = root.path().join(payload_name);
    std::fs::create_dir_all(&payload_root).unwrap();
    let digests = create_test_payload(&payload_root, &[("data.bin", 32768), ("extra.bin", 8192)]);

    let tracker = StubTracker::start();

    let torrent_dir = root.path().join("torrents");
    std::fs::create_dir_all(&torrent_dir).unwrap();
    let torrent_path = torrent_dir.join("test.torrent");
    create_torrent_file(
        &payload_root,
        &torrent_path,
        16384,
        Some(&tracker.announce_url()),
    );
    let torrent_bytes = std::fs::read(&torrent_path).unwrap();

    // ── Seeder ──
    let seeder_home = root.path().join("seeder");
    std::fs::create_dir_all(&seeder_home).unwrap();
    provision_auth(&seeder_home);

    let seeder_bt_port = crate::harness::free_port();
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

    // ── Downloader ──
    let dl_home = root.path().join("downloader");
    std::fs::create_dir_all(&dl_home).unwrap();
    provision_auth(&dl_home);

    let completed_dir = root.path().join("completed");
    std::fs::create_dir_all(&completed_dir).unwrap();

    let dl_bt_port = crate::harness::free_port();
    let dl_bt_str = dl_bt_port.to_string();
    let completed_str = completed_dir.to_str().unwrap().to_string();
    let dl = Daemon::start(
        &dl_home,
        &[
            "--listen-port",
            &dl_bt_str,
            "--announce-port",
            &dl_bt_str,
            "--listen-ip",
            "127.0.0.1",
        ],
        &["--completed-folder", &completed_str],
    );

    let mut dl_client = dl.client().await;

    dl_client
        .set_on_complete(&OnCompleteConfig {
            auto_extract: true,
            extract_to_subfolder: false,
            command: None,
            webhook_url: None,
            ..Default::default()
        })
        .await
        .unwrap();

    let cat_save = root.path().join("cat-downloads");
    std::fs::create_dir_all(&cat_save).unwrap();
    dl_client
        .save_category(&CategoryBody {
            name: "e2e-cat".to_string(),
            save_path: Some(cat_save.to_str().unwrap().to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    let cats = dl_client.list_categories().await.unwrap();
    assert!(cats.iter().any(|c| c.name == "e2e-cat"), "category created");

    dl_client
        .add_torrent_file(&torrent_bytes, None, None, false)
        .await
        .unwrap();

    let list = dl_client.torrents_with_stats().await.unwrap();
    assert_eq!(list.total, 1, "one torrent added");
    let dl_tid = list.torrents[0].id.unwrap();

    // ── Wait for download ──
    wait_torrent_finished(&mut dl_client, dl_tid, 120).await;

    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    // ── Verify downloaded files ──
    for (name, expected_hash) in &digests {
        let candidates = [
            completed_dir.join(name),
            completed_dir.join(payload_name).join(name),
            dl.download_dir.join(name),
            dl.download_dir.join(payload_name).join(name),
        ];
        let path = candidates.iter().find(|p| p.exists()).unwrap_or_else(|| {
            panic!(
                "downloaded file not found: {name} (checked {:?})",
                candidates
            )
        });
        assert_eq!(
            sha256_file(path),
            *expected_hash,
            "SHA256 mismatch for {name}"
        );
    }

    // ── Forget: torrent removed, files kept ──
    dl_client.forget_torrent(dl_tid).await.unwrap();
    let list = dl_client.torrents().await.unwrap();
    assert_eq!(list.total, 0, "torrent removed after forget");

    // ── Delete: re-add, then delete torrent + files ──
    dl_client
        .add_torrent_file(&torrent_bytes, None, None, false)
        .await
        .unwrap();
    let list = dl_client.torrents_with_stats().await.unwrap();
    let dl_tid2 = list.torrents[0].id.unwrap();
    wait_torrent_finished(&mut dl_client, dl_tid2, 30).await;

    dl_client.delete_torrent(dl_tid2).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    let list = dl_client.torrents().await.unwrap();
    assert_eq!(list.total, 0, "torrent removed after delete");
}

/// Exercise both removal modes against known paths, without relying on a peer
/// to re-download a file that should have survived a forget.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "e2e: boots a real daemon, runs in merge queue"]
async fn removal_only_deletes_requested_files() {
    let home = TempDir::new().unwrap();
    provision_auth(home.path());
    let daemon = Daemon::start(home.path(), &["--listen-ip", "127.0.0.1"], &[]);
    let mut client = daemon.client().await;
    let dir = &daemon.download_dir;
    let digests = create_test_payload(dir, &[("one.bin", 16384), ("nested/two.bin", 8192)]);
    let torrent = home.path().join("files.torrent");
    create_torrent_file(dir, &torrent, 16384, None);
    let bytes = std::fs::read(torrent).unwrap();

    // This file shares a directory with a payload but is absent from the metadata.
    let sibling = dir.join("nested/keep.txt");
    std::fs::write(&sibling, b"unrelated").unwrap();
    for delete_files in [false, true] {
        client
            .add_torrent_file(&bytes, Some(dir.to_str().unwrap()), None, false)
            .await
            .unwrap();
        let list = client.torrents().await.unwrap();
        assert_eq!(list.total, 1);
        let id = list.torrents[0].id.unwrap();
        wait_torrent_finished(&mut client, id, 30).await;

        if delete_files {
            client.delete_torrent(id).await.unwrap();
        } else {
            client.forget_torrent(id).await.unwrap();
        }
        assert_eq!(client.torrents().await.unwrap().total, 0);
        assert_eq!(std::fs::read(&sibling).unwrap(), b"unrelated");
        for (name, digest) in &digests {
            let file = dir.join(name);
            if delete_files {
                assert!(!file.try_exists().unwrap(), "delete left {name} on disk");
            } else {
                assert_eq!(sha256_file(&file), *digest, "forget changed {name}");
            }
        }
    }
}
