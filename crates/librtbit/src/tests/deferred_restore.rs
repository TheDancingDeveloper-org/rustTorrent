//! `SessionOptions::defer_restore`: the session comes back before the saved
//! torrents are added, so a server can bind its API first (#397).

use std::{path::Path, sync::Arc};

use anyhow::Context;
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio::time::{Duration, timeout};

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
    gated_session(output, persist, defer_restore, None).await
}

async fn gated_session(
    output: &Path,
    persist: &Path,
    defer_restore: bool,
    restore_gate: Option<Arc<Semaphore>>,
) -> anyhow::Result<Arc<Session>> {
    Session::new_with_opts(
        output.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_local_service_discovery: true,
            defer_restore,
            restore_gate,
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

fn present(s: &Session, ids: &[usize]) -> usize {
    ids.iter()
        .filter(|id| s.get(TorrentIdOrHash::Id(**id)).is_some())
        .count()
}

async fn saved_library(out: &Path, persist: &Path, n: usize) -> anyhow::Result<Vec<usize>> {
    let first = session(out, persist, false).await?;
    let ids = add_n(&first, out, n).await?;
    first.stop().await;
    Ok(ids)
}

/// Without the option the restore is done when the constructor returns.
#[tokio::test(flavor = "multi_thread")]
async fn eager_restore_is_finished_on_return() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    let ids = saved_library(out.path(), persist.path(), 4).await?;

    let eager = session(out.path(), persist.path(), false).await?;
    assert!(!eager.is_restoring());
    assert_eq!(present(&eager, &ids), ids.len());
    eager.stop().await;
    Ok(())
}

/// The constructor returns while the restore is held back: nothing is restored
/// yet, the schedulers have not started, and an API add is refused (it could
/// duplicate a saved torrent that is not back yet). Releasing the restore brings
/// every torrent back and starts the schedulers.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_restore_returns_first_then_restores_everything() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    let ids = saved_library(out.path(), persist.path(), 4).await?;

    let gate = Arc::new(Semaphore::new(0));
    let s = timeout(
        Duration::from_secs(10),
        gated_session(out.path(), persist.path(), true, Some(gate.clone())),
    )
    .await
    .context("session creation must not wait for the restore")??;
    assert!(s.is_restoring());
    assert_eq!(
        present(&s, &ids),
        0,
        "nothing is restored before the gate opens"
    );
    assert!(
        !s.schedulers_started
            .load(std::sync::atomic::Ordering::Relaxed)
    );

    let err = add_n(&s, out.path(), 1).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("still restoring"),
        "unexpected error: {err:#}"
    );
    assert_eq!(
        s.with_torrents(|it| it.count()),
        0,
        "the refused add left nothing"
    );

    gate.add_permits(1);
    timeout(Duration::from_secs(30), s.wait_restored()).await?;
    assert!(!s.is_restoring());
    assert_eq!(
        present(&s, &ids),
        ids.len(),
        "every saved torrent came back"
    );
    assert_eq!(s.with_torrents(|it| it.count()), ids.len(), "no duplicates");
    assert!(
        s.schedulers_started
            .load(std::sync::atomic::Ordering::Relaxed)
    );

    // Adds work again once the restore is over.
    add_n(&s, out.path(), 1).await?;
    s.stop().await;
    Ok(())
}

/// A restore that ends in an error still finishes the startup: the schedulers
/// start and adds are accepted again.
#[tokio::test(flavor = "multi_thread")]
async fn failed_restore_still_finishes_startup() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    saved_library(out.path(), persist.path(), 2).await?;

    let gate = Arc::new(Semaphore::new(0));
    let s = timeout(
        Duration::from_secs(10),
        gated_session(out.path(), persist.path(), true, Some(gate.clone())),
    )
    .await
    .context("session creation must not wait for the restore")??;
    assert!(s.is_restoring());
    gate.close(); // the restore task's acquire now fails
    timeout(Duration::from_secs(30), s.wait_restored()).await?;
    assert!(
        s.schedulers_started
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    s.stop().await;
    Ok(())
}
