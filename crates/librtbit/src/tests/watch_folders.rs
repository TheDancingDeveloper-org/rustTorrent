//! Runtime watch folders and download options (WI-5548): a folder added at
//! runtime picks up a dropped file with its options, and the settings survive
//! a restart.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::Context;
use tempfile::TempDir;

use crate::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, CreateTorrentOptions, Session,
    SessionOptions, create_torrent,
    session::{SessionPersistenceConfig, WatchFileAction, WatchFolder},
    spawn_utils::BlockingSpawner,
    tests::test_util::create_default_random_dir_with_torrents,
};

async fn torrent_bytes(files: usize) -> anyhow::Result<(TempDir, Vec<u8>)> {
    let payload = create_default_random_dir_with_torrents(files, 16 * 1024, Some("wf"));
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

async fn session(output: &Path, persist: &Path) -> anyhow::Result<Arc<Session>> {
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

#[tokio::test]
async fn watch_folder_added_at_runtime_applies_options_and_survives_restart() -> anyhow::Result<()>
{
    let dir = TempDir::new()?;
    let out = dir.path().join("out");
    let persist = dir.path().join("persist");
    let watch = dir.path().join("watch");
    std::fs::create_dir_all(&watch)?;
    let (_payload, bytes) = torrent_bytes(1).await?;

    let s = session(&out, &persist).await?;
    s.start_watch_folders(None).await;
    let stored = s
        .add_watch_folder(WatchFolder {
            path: watch.clone(),
            tags: vec!["auto".into()],
            start_paused: true,
            after_add: WatchFileAction::Rename,
            ..Default::default()
        })
        .await?;
    assert_eq!(stored.id, 1);
    // Let the watcher register before the file lands.
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(watch.join("a.torrent"), &bytes)?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let added = watch.join("a.torrent.added").exists();
        let handle = s.with_torrents(|it| it.next().map(|(_, h)| h.clone()));
        if added && let Some(h) = handle {
            assert!(h.is_paused(), "start_paused applies");
            assert_eq!(
                h.shared().tags.read().iter().cloned().collect::<Vec<_>>(),
                vec!["auto".to_owned()]
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "watch folder did not pick the file up"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!watch.join("a.torrent").exists());

    s.set_excluded_file_names(vec!["*.nfo".into()]);
    s.persist_session_settings().await?;
    s.stop().await;
    drop(s);

    let s = session(&out, &persist).await?;
    assert_eq!(s.watch_folders(), vec![stored.clone()]);
    assert_eq!(s.excluded_file_names(), vec!["*.nfo".to_owned()]);
    assert!(s.remove_watch_folder(stored.id).await?);
    assert!(s.watch_folders().is_empty());
    s.stop().await;
    Ok(())
}

#[tokio::test]
async fn excluded_names_unselect_matching_files() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let (_payload, bytes) = torrent_bytes(3).await?;
    let s = session(&dir.path().join("out"), &dir.path().join("persist")).await?;
    s.set_excluded_file_names(vec!["1.*".into()]);
    let res = s
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions {
                list_only: true,
                ..Default::default()
            }),
        )
        .await?;
    let AddTorrentResponse::ListOnly(list) = res else {
        panic!("expected list only");
    };
    let names: Vec<String> = list
        .info
        .iter_file_details()
        .map(|fd| fd.filename.to_pathbuf().to_string_lossy().into_owned())
        .collect();
    let selected = list.only_files.expect("exclusion produces a selection");
    for (idx, name) in names.iter().enumerate() {
        assert_eq!(selected.contains(&idx), !name.ends_with("1.data"), "{name}");
    }
    s.stop().await;
    Ok(())
}
