//! `SessionOptions::defer_restore`: the session comes back before the saved
//! torrents are added, so a server can bind its API first (#397).

use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
};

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
    hooked_session(output, persist, defer_restore, restore_gate, None).await
}

async fn hooked_session(
    output: &Path,
    persist: &Path,
    defer_restore: bool,
    restore_gate: Option<Arc<Semaphore>>,
    restore_step_gate: Option<Arc<Semaphore>>,
) -> anyhow::Result<Arc<Session>> {
    Session::new_with_opts(
        output.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_local_service_discovery: true,
            defer_restore,
            restore_gate,
            restore_step_gate,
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

/// The saved records as they are on disk now.
fn saved_records(persist: &Path) -> anyhow::Result<serde_json::Value> {
    let db: serde_json::Value =
        serde_json::from_slice(&std::fs::read(persist.join("session.json"))?)?;
    Ok(db["torrents"].clone())
}

/// A restore never leaves a saved torrent with default flags, limits or totals:
/// not on disk while it is running, and not after a stop in the middle of it.
#[tokio::test(flavor = "multi_thread")]
async fn stop_mid_restore_keeps_the_saved_state() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;

    let first = session(out.path(), persist.path(), false).await?;
    let ids = add_n(&first, out.path(), 2).await?;
    for (position, id) in ids.iter().enumerate() {
        let handle = first.get(TorrentIdOrHash::Id(*id)).context("torrent")?;
        let shared = handle.shared();
        shared.queued.store(true, Ordering::Relaxed);
        shared.share_limits.write().max_ratio = Some(1.5);
        shared.uploaded_bytes_base.store(12345, Ordering::Relaxed);
        shared
            .queue_position
            .store(7 - position as i64, Ordering::Relaxed);
    }
    first.stop().await;
    let before = saved_records(persist.path())?;
    assert_eq!(before[ids[0].to_string()]["uploaded_bytes"], 12345);
    assert_eq!(before[ids[0].to_string()]["queued"], true);

    // Let exactly one of the two torrents back.
    let step = Arc::new(Semaphore::new(1));
    let s = hooked_session(out.path(), persist.path(), true, None, Some(step)).await?;
    timeout(Duration::from_secs(30), async {
        while present(&s, &ids) < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    // Give a (wrong) write of the restored torrent time to land.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(present(&s, &ids), 1);
    assert!(s.is_restoring());
    assert_eq!(saved_records(persist.path())?, before, "during the restore");

    // Renumbering the partial queue would clobber the saved positions.
    let order = s.queue_order();
    let handle = s.get(TorrentIdOrHash::Id(order[0])).context("torrent")?;
    let position = handle.shared().queue_position.load(Ordering::Relaxed);
    s.move_in_queue(&order, crate::session::QueueMove::Top)
        .await;
    assert_eq!(
        handle.shared().queue_position.load(Ordering::Relaxed),
        position,
        "a queue move during the restore is ignored"
    );
    assert_eq!(saved_records(persist.path())?, before, "after a queue move");

    s.stop().await;
    assert_eq!(saved_records(persist.path())?, before, "after the stop");
    Ok(())
}

/// Shutting down mid-restore does not count as a finished restore.
#[tokio::test(flavor = "multi_thread")]
async fn cancelled_restore_stays_restoring() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    saved_library(out.path(), persist.path(), 1).await?;

    let gate = Arc::new(Semaphore::new(0));
    let s = gated_session(out.path(), persist.path(), true, Some(gate)).await?;
    s.stop().await;
    assert!(!timeout(Duration::from_secs(10), s.wait_restored()).await?);
    assert!(s.is_restoring());
    assert!(!s.schedulers_started.load(Ordering::Relaxed));
    Ok(())
}

/// The torrent-added hook is for new torrents: a restored one was added in an
/// earlier run.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn added_hook_fires_for_new_torrents_only() -> anyhow::Result<()> {
    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    let ids = saved_library(out.path(), persist.path(), 2).await?;

    let gate = Arc::new(Semaphore::new(0));
    let s = gated_session(out.path(), persist.path(), true, Some(gate.clone())).await?;
    let log = out.path().join("added.log");
    s.set_on_complete_hook(crate::session::OnCompleteHook {
        on_added: crate::session::HookAction {
            command: Some(format!("echo \"$RTBIT_INFO_HASH\" >> '{}'", log.display())),
            ..Default::default()
        },
        ..Default::default()
    });

    gate.add_permits(1);
    timeout(Duration::from_secs(30), s.wait_restored()).await?;
    assert_eq!(present(&s, &ids), ids.len());
    // Give a (wrong) hook time to run.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!log.exists(), "the hook ran for a restored torrent");

    let new = add_n(&s, out.path(), 1).await?[0];
    let hash = s
        .get(TorrentIdOrHash::Id(new))
        .context("new torrent")?
        .info_hash()
        .as_string();
    let expected = format!("{hash}\n");
    timeout(Duration::from_secs(10), async {
        while std::fs::read_to_string(&log).ok().as_ref() != Some(&expected) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the hook did not run for exactly the new torrent")?;
    s.stop().await;
    Ok(())
}

/// A watch folder leaves its files alone until the restore is over, then adds
/// them.
#[cfg(feature = "watch")]
#[tokio::test(flavor = "multi_thread")]
async fn watch_folder_waits_for_the_restore() -> anyhow::Result<()> {
    use crate::session::{WatchFileAction, WatchFolder};

    setup_test_logging();
    let out = TempDir::with_prefix("deferred_out")?;
    let persist = TempDir::with_prefix("deferred_state")?;
    let watch = TempDir::with_prefix("deferred_watch")?;
    let payload = create_default_random_dir_with_torrents(1, 32 * 1024, Some("watched"));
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
    let file = watch.path().join("a.torrent");
    std::fs::write(&file, torrent)?;

    let gate = Arc::new(Semaphore::new(0));
    let s = gated_session(out.path(), persist.path(), true, Some(gate.clone())).await?;
    s.add_watch_folder(WatchFolder {
        path: watch.path().to_owned(),
        start_paused: true,
        after_add: WatchFileAction::Rename,
        ..Default::default()
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(file.exists(), "the file was touched during the restore");
    assert_eq!(s.with_torrents(|it| it.count()), 0);

    gate.add_permits(1);
    timeout(Duration::from_secs(30), async {
        while !watch.path().join("a.torrent.added").exists()
            || s.with_torrents(|it| it.count()) != 1
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .context("the watch folder did not add the file after the restore")?;
    s.stop().await;
    Ok(())
}
