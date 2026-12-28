//! A fastresume restart must not trust a piece whose data no longer matches its
//! hash.

use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

use anyhow::Context;
use tempfile::TempDir;
use tokio::time::{Duration, timeout};

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, SessionOptions, create_torrent,
    session::SessionPersistenceConfig, spawn_utils::BlockingSpawner,
    tests::test_util::create_default_random_dir_with_torrents,
};

const PIECE_LENGTH: usize = 16_384;
const PIECES: usize = 4;

async fn session(output: &Path, persist: &Path) -> anyhow::Result<std::sync::Arc<Session>> {
    Session::new_with_opts(
        output.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            disable_trackers: true,
            disable_local_service_discovery: true,
            fastresume: true,
            // Only the mandatory first piece of each file is validated, so the
            // test doesn't depend on random sampling.
            fastresume_validation_denom: Some(0),
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(persist.to_owned()),
            }),
            ..Default::default()
        },
    )
    .await
    .context("session")
}

#[tokio::test(flavor = "multi_thread")]
async fn fastresume_does_not_accept_a_piece_with_a_hash_mismatch() -> anyhow::Result<()> {
    let root = TempDir::with_prefix("fastresume_corrupt")?;
    let persist = root.path().join("session");
    let output = root.path().join("out");
    std::fs::create_dir_all(&persist)?;
    std::fs::create_dir_all(&output)?;

    let payload = create_default_random_dir_with_torrents(
        1,
        PIECES * PIECE_LENGTH,
        Some("fastresume_corrupt_payload"),
    );
    let torrent = create_torrent(
        payload.path(),
        CreateTorrentOptions {
            piece_length: Some(PIECE_LENGTH.try_into()?),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?
    .as_bytes()?
    .to_vec();

    let first = session(&output, &persist).await?;
    let handle = first
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(payload.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .context("handle")?;
    timeout(Duration::from_secs(15), handle.wait_until_completed()).await??;
    let info_hash = handle.info_hash();
    first.stop().await;
    drop(handle);
    drop(first);
    assert!(
        persist.join(format!("{info_hash:?}.bitv")).exists(),
        "the restart must have a fastresume bitfield to load"
    );

    // Flip the first byte of piece 0, keeping the file length.
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(payload.path().join("0.data"))?;
    let mut byte = [0u8];
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&[!byte[0]])?;
    file.sync_all()?;
    drop(file);

    let second = session(&output, &persist).await?;
    let handle = second
        .get(info_hash.into())
        .context("torrent not restored")?;
    timeout(Duration::from_secs(15), handle.wait_until_initialized()).await??;
    let have = handle.with_chunk_tracker(|tracker| {
        (0..PIECES)
            .map(|piece| tracker.get_have_pieces().as_slice()[piece])
            .collect::<Vec<_>>()
    })?;
    second.stop().await;

    assert_eq!(have, [false, true, true, true]);
    Ok(())
}
