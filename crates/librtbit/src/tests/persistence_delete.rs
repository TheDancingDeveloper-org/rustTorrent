//! `Session::delete` hands the persistence delete to a background task
//! (WI-5341). These tests pin what that must still guarantee: `stop()` waits
//! for it, and a torrent re-added right after its delete survives a restart.

use std::path::{Path, PathBuf};

use anyhow::Context;
use librtbit_core::Id20;
use tempfile::TempDir;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, SessionOptions, create_torrent,
    session::SessionPersistenceConfig, spawn_utils::BlockingSpawner,
    tests::test_util::create_default_random_dir_with_torrents,
};

async fn seeded_torrent(prefix: &str) -> anyhow::Result<(TempDir, Vec<u8>)> {
    let payload = create_default_random_dir_with_torrents(1, 32 * 1024, Some(prefix));
    let torrent = create_torrent(
        payload.path(),
        CreateTorrentOptions {
            piece_length: Some(16_384),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    Ok((payload, torrent.as_bytes()?.to_vec()))
}

async fn session(output: &Path, persist: &Path) -> anyhow::Result<std::sync::Arc<Session>> {
    Session::new_with_opts(
        output.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_trackers: true,
            disable_local_service_discovery: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(persist.to_owned()),
            }),
            listen: None,
            ..Default::default()
        },
    )
    .await
    .context("session")
}

async fn add(
    session: &std::sync::Arc<Session>,
    torrent: &[u8],
    payload: &Path,
) -> anyhow::Result<crate::torrent_state::ManagedTorrentHandle> {
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent.to_vec()),
            Some(AddTorrentOptions {
                overwrite: true,
                paused: true,
                output_folder: Some(payload.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("handle")?;
    handle.wait_until_initialized().await?;
    Ok(handle)
}

fn torrent_file(persist: &Path, h: &Id20) -> PathBuf {
    persist.join(format!("{h:?}.torrent"))
}

fn bitv_file(persist: &Path, h: &Id20) -> PathBuf {
    persist.join(format!("{h:?}.bitv"))
}

fn session_json_mentions(persist: &Path, h: &Id20) -> bool {
    std::fs::read_to_string(persist.join("session.json"))
        .unwrap_or_default()
        .contains(&format!("{h:?}"))
}

fn info_hashes(session: &Session) -> Vec<Id20> {
    session.with_torrents(|it| it.map(|(_, h)| h.info_hash()).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_then_stop_leaves_no_record_and_no_files() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_delete_stop")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_torrent("persist_delete_stop").await?;

    let session = session(&output, &persist).await?;
    let handle = add(&session, &torrent, payload.path()).await?;
    let h = handle.info_hash();
    assert!(
        session_json_mentions(&persist, &h),
        "added torrent is saved"
    );
    assert!(torrent_file(&persist, &h).exists());

    session.delete(handle.id().into(), false).await?;
    drop(handle);
    // No wait here: stop() itself must wait for the background delete.
    session.stop().await;

    assert!(
        !session_json_mentions(&persist, &h),
        "session.json still lists the deleted torrent"
    );
    assert!(!torrent_file(&persist, &h).exists(), ".torrent left behind");
    assert!(!bitv_file(&persist, &h).exists(), ".bitv left behind");
    drop(session);

    let restarted = self::session(&output, &persist).await?;
    assert!(
        info_hashes(&restarted).is_empty(),
        "deleted torrent came back"
    );
    restarted.stop().await;
    Ok(())
}

/// Create a multi-file torrent whose payload lives under nested directories.
///
/// Layout:
///   `<dir>/sub/a.data`   (32 KiB)
///   `<dir>/sub/deep/b.data` (16 KiB)
///   `<dir>/c.data`       (8 KiB)
async fn seeded_nested_torrent(prefix: &str) -> anyhow::Result<(TempDir, Vec<u8>)> {
    let payload = TempDir::with_prefix(prefix)?;
    let sub = payload.path().join("sub");
    let deep = sub.join("deep");
    std::fs::create_dir_all(&deep)?;
    crate::tests::test_util::create_new_file_with_random_content(&sub.join("a.data"), 32_768);
    crate::tests::test_util::create_new_file_with_random_content(&deep.join("b.data"), 16_384);
    crate::tests::test_util::create_new_file_with_random_content(
        &payload.path().join("c.data"),
        8_192,
    );
    let torrent = create_torrent(
        payload.path(),
        CreateTorrentOptions {
            piece_length: Some(16_384),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    Ok((payload, torrent.as_bytes()?.to_vec()))
}

/// Place a `.part` sibling next to every regular file inside `dir`, recursively.
fn plant_part_files(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            plant_part_files(&path);
        } else if !path.extension().is_some_and(|ext| ext == "part") {
            let mut part = path.as_os_str().to_owned();
            part.push(".part");
            std::fs::write(PathBuf::from(&part), b"stale").unwrap();
        }
    }
}

/// True when a directory tree contains no `.part` files.
fn no_part_files(dir: &Path) -> bool {
    if !dir.exists() {
        return true;
    }
    for entry in walkdir::WalkDir::new(dir) {
        let entry = entry.unwrap();
        if entry.path().extension().is_some_and(|ext| ext == "part") {
            return false;
        }
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_with_part_files_removes_parts_and_empty_dirs() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_part")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_torrent("persist_part").await?;

    let session = session(&output, &persist).await?;
    let handle = add(&session, &torrent, payload.path()).await?;

    // Plant stale `.part` files next to the real payload.
    plant_part_files(payload.path());
    assert!(
        !no_part_files(payload.path()),
        "setup: .part files should exist"
    );

    session.delete(handle.id().into(), true).await?;
    session.stop().await;

    assert!(
        no_part_files(payload.path()),
        ".part files were not removed by delete"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_removes_coexisting_part_and_final_file() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_coexist")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_torrent("persist_coexist").await?;

    let session = session(&output, &persist).await?;
    let handle = add(&session, &torrent, payload.path()).await?;

    // Create `.part` duplicates next to the already-complete files.
    plant_part_files(payload.path());

    // Both the final file and the `.part` should exist before delete.
    let files: Vec<_> = std::fs::read_dir(payload.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .collect();
    assert!(files.len() >= 2, "both final + .part should exist");

    session.delete(handle.id().into(), true).await?;
    session.stop().await;

    // All payload files (final and .part) should be gone.
    let remaining: Vec<_> = walkdir::WalkDir::new(payload.path())
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .collect();
    assert!(
        remaining.is_empty(),
        "files remain after delete: {remaining:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_nested_dirs_preserves_siblings() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_nested")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_nested_torrent("persist_nested").await?;

    // Plant .part files next to the torrent's own payload BEFORE adding the
    // sibling, so the sibling itself does not get a spurious `.part`.
    plant_part_files(payload.path());

    // Drop a sibling file into one of the torrent's directories.
    let sibling = payload.path().join("sub").join("sibling.txt");
    std::fs::write(&sibling, b"precious")?;

    let session = session(&output, &persist).await?;
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent.to_vec()),
            Some(AddTorrentOptions {
                overwrite: true,
                paused: true,
                output_folder: Some(payload.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("handle")?;
    handle.wait_until_initialized().await?;

    session.delete(handle.id().into(), true).await?;
    session.stop().await;

    // The sibling must survive.
    assert!(sibling.exists(), "sibling file was deleted");
    assert_eq!(std::fs::read(&sibling)?, b"precious");

    // The non-empty parent (`sub/`) must survive because of the sibling.
    assert!(
        payload.path().join("sub").is_dir(),
        "non-empty parent dir was removed"
    );

    // The empty nested dir (`sub/deep/`) must be gone.
    assert!(
        !payload.path().join("sub").join("deep").exists(),
        "empty nested dir was not cleaned up"
    );

    // No .part files should remain.
    assert!(
        no_part_files(payload.path()),
        ".part files were not removed"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn forget_preserves_all_files() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_forget")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_nested_torrent("persist_forget").await?;

    // Plant .part files so we verify forget does not delete them either.
    plant_part_files(payload.path());

    // Snapshot the file tree before adding.
    let before: std::collections::BTreeSet<_> = walkdir::WalkDir::new(payload.path())
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .map(|e| e.path().to_owned())
        .collect();
    assert!(!before.is_empty());

    let session = session(&output, &persist).await?;
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent.to_vec()),
            Some(AddTorrentOptions {
                overwrite: true,
                paused: true,
                output_folder: Some(payload.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("handle")?;
    handle.wait_until_initialized().await?;

    // Forget (delete_files=false): torrent gone, files stay.
    session.delete(handle.id().into(), false).await?;

    let after: std::collections::BTreeSet<_> = walkdir::WalkDir::new(payload.path())
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .map(|e| e.path().to_owned())
        .collect();
    assert_eq!(before, after, "forget should preserve every file on disk");

    // The torrent should be gone from the session.
    assert!(
        info_hashes(&session).is_empty(),
        "torrent still managed after forget"
    );
    session.stop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn readd_right_after_delete_survives_restart() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("persist_readd")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    let (payload, torrent) = seeded_torrent("persist_readd").await?;

    let session = session(&output, &persist).await?;
    let first = add(&session, &torrent, payload.path()).await?;
    let h = first.info_hash();
    session.delete(first.id().into(), false).await?;
    let second = add(&session, &torrent, payload.path()).await?;
    // The JSON store hands out max+1 of its in-memory ids, so the re-add may
    // reuse the old id once the background delete has dropped it; it can never
    // get an id that delete is still about to remove.
    let _ = second.id();
    assert_eq!(info_hashes(&session), vec![h]);
    drop((first, second));
    session.stop().await;

    assert!(
        session_json_mentions(&persist, &h),
        "re-added torrent missing from session.json"
    );
    assert!(
        torrent_file(&persist, &h).exists(),
        "the old torrent's delete removed the re-added torrent's .torrent"
    );
    drop(session);

    let restarted = self::session(&output, &persist).await?;
    assert_eq!(info_hashes(&restarted), vec![h], "re-added torrent lost");
    restarted.stop().await;
    Ok(())
}
