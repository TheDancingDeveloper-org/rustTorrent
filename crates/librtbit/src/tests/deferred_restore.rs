//! `SessionOptions::defer_restore`: the session comes back before the saved
//! torrents are added, so a server can bind its API first (#397).

use std::{path::Path, sync::Arc};

use anyhow::Context;
use tempfile::TempDir;
use tokio::time::{Duration, Instant, sleep};

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, SessionOptions,
    api::TorrentIdOrHash,
    create_torrent,
    session::SessionPersistenceConfig,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
};

async fn session(
    output: &Path,
    persist: &Path,
    defer_restore: bool,
) -> anyhow::Result<Arc<Session>> {
    Session::new_with_opts(
        output.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_local_service_discovery: true,
            defer_restore,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(persist.to_owned()),
            }),
            ..Default::default()
        },
    )
    .await
    .context("error creating test session")
}

async fn add_n(session: &Arc<Session>, out: &Path, n: usize) -> anyhow::Result<Vec<usize>> {
    let mut ids = Vec::new();
    for i in 0..n {
        let payload = create_default_random_dir_with_torrents(1, 32 * 1024, Some("deferred"));
        let torrent = create_torrent(
            payload.path(),
            CreateTorrentOptions {
                piece_length: Some(16_384),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await?
        .as_bytes()?
        .to_vec();
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    overwrite: true,
                    paused: true,
                    output_folder: Some(out.join(format!("t{i}")).to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("expected a torrent handle")?;
        ids.push(handle.id());
    }
    Ok(ids)
}

/// A deferred session returns at once, reports `is_restoring` while the saved
/// torrents come back, and ends with every one of them restored. Without the
/// option a session is never in the restoring state.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_restore_returns_first_then_restores_everything() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;

    let first = session(out.path(), persist.path(), false).await?;
    let ids = add_n(&first, out.path(), 8).await?;
    first.stop().await;
    drop(first);

    // Default: the restore is finished when the constructor returns.
    let eager = session(out.path(), persist.path(), false).await?;
    assert!(!eager.is_restoring());
    for id in &ids {
        assert!(eager.get(TorrentIdOrHash::Id(*id)).is_some());
    }
    eager.stop().await;
    drop(eager);

    // Deferred: either still restoring, or (if it won the race) all there.
    let deferred = session(out.path(), persist.path(), true).await?;
    let all_present = |s: &Session| ids.iter().all(|id| s.get(TorrentIdOrHash::Id(*id)).is_some());
    assert!(
        deferred.is_restoring() || all_present(&deferred),
        "a deferred session is restoring until every saved torrent is back"
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    while deferred.is_restoring() {
        assert!(Instant::now() < deadline, "restore did not finish");
        sleep(Duration::from_millis(20)).await;
    }
    assert!(all_present(&deferred), "every saved torrent was restored");

    deferred.stop().await;
    Ok(())
}
