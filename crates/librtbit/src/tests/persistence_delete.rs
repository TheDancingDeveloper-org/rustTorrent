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
