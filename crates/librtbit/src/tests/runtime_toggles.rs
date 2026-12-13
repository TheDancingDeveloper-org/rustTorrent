//! The upload switch reaches torrents and peers that are already running.

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use tempfile::TempDir;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, ListenerOptions,
    ManagedTorrent, Session, SessionOptions, create_torrent,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_new_file_with_random_content, wait_until},
};

async fn session(dir: &TempDir, disable_upload: bool) -> Arc<Session> {
    Session::new_with_opts(
        dir.path().to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            disable_upload,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn add(
    session: &Arc<Session>,
    torrent: &bytes::Bytes,
    peers: Vec<std::net::SocketAddr>,
) -> Arc<ManagedTorrent> {
    session
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                initial_peers: Some(peers),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_switched_on_serves_peers_that_connected_while_it_was_off() {
    let seed_dir = TempDir::new().unwrap();
    let source = seed_dir.path().join("payload.bin");
    create_new_file_with_random_content(&source, 256 * 1024);
    let torrent = create_torrent(
        &source,
        CreateTorrentOptions {
            piece_length: Some(16 * 1024),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await
    .unwrap()
    .as_bytes()
    .unwrap();

    let seed = session(&seed_dir, true).await;
    let seeding = add(&seed, &torrent, vec![]).await;
    tokio::time::timeout(Duration::from_secs(10), seeding.wait_until_completed())
        .await
        .expect("the seed did not check its files")
        .unwrap();

    let leech_dir = TempDir::new().unwrap();
    let leech = session(&leech_dir, false).await;
    let leeching = add(&leech, &torrent, vec![seed.listen_addr().unwrap()]).await;
    wait_until(
        || {
            let live = leeching.stats().live.map(|l| l.snapshot.peer_stats.live);
            anyhow::ensure!(live == Some(1), "not connected: {live:?}");
            Ok(())
        },
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(leeching.stats().progress_bytes, 0, "upload is off");

    seed.set_upload_disabled(false);
    tokio::time::timeout(Duration::from_secs(20), leeching.wait_until_completed())
        .await
        .expect("the connected peer was not served after the switch")
        .unwrap();
    assert_eq!(
        std::fs::read(&source).unwrap(),
        std::fs::read(leech_dir.path().join("payload.bin")).unwrap()
    );
    leech.stop().await;
    seed.stop().await;
}
