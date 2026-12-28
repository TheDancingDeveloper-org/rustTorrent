//! A fastresume restart must not trust a piece whose data no longer matches its
//! hash, and must not throw the bitfield away because it was paused.

use std::{
    any::TypeId,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};

use anyhow::Context;
use tempfile::TempDir;
use tokio::time::{Duration, timeout};

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ManagedTorrentShared, Session,
    SessionOptions, TorrentMetadata,
    bitv::read_bitv_file,
    create_torrent,
    session::SessionPersistenceConfig,
    spawn_utils::BlockingSpawner,
    storage::{
        BoxStorageFactory, StorageFactory, TorrentStorage, filesystem::FilesystemStorageFactory,
    },
    tests::test_util::create_default_random_dir_with_torrents,
};

const PIECE_LENGTH: usize = 16_384;
const PIECES: usize = 4;

async fn session(
    output: &Path,
    persist: &Path,
    default_storage_factory: Option<BoxStorageFactory>,
) -> anyhow::Result<Arc<Session>> {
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
            default_storage_factory,
            ..Default::default()
        },
    )
    .await
    .context("session")
}

/// A completed torrent whose session has been stopped, leaving a fastresume
/// bitfield behind.
struct Seeded {
    _root: TempDir,
    payload: TempDir,
    persist: PathBuf,
    output: PathBuf,
    info_hash: librtbit_core::Id20,
}

impl Seeded {
    async fn new() -> anyhow::Result<Self> {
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

        let first = session(&output, &persist, None).await?;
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

        let seeded = Self {
            _root: root,
            payload,
            persist,
            output,
            info_hash,
        };
        assert_eq!(seeded.stored_bits()?, [0xf0], "all four pieces stored");
        Ok(seeded)
    }

    fn stored_bits(&self) -> anyhow::Result<Vec<u8>> {
        let path = self.persist.join(format!("{:?}.bitv", self.info_hash));
        let bytes = std::fs::read(&path).with_context(|| format!("error reading {path:?}"))?;
        Ok(read_bitv_file(&bytes).payload)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fastresume_does_not_accept_a_piece_with_a_hash_mismatch() -> anyhow::Result<()> {
    let seeded = Seeded::new().await?;

    // Flip the first byte of piece 0, keeping the file length.
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(seeded.payload.path().join("0.data"))?;
    let mut byte = [0u8];
    file.read_exact(&mut byte)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&[!byte[0]])?;
    file.sync_all()?;
    drop(file);

    let second = session(&seeded.output, &seeded.persist, None).await?;
    let handle = second
        .get(seeded.info_hash.into())
        .context("torrent not restored")?;
    timeout(Duration::from_secs(15), handle.wait_until_initialized()).await??;
    let have = handle.with_chunk_tracker(|tracker| {
        (0..PIECES)
            .map(|piece| tracker.get_have_pieces().as_slice()[piece])
            .collect::<Vec<_>>()
    })?;
    second.stop().await;
    // A stale write of the rejected bitfield would land in the background.
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(have, [false, true, true, true]);
    assert_eq!(seeded.stored_bits()?, [0x70], "piece 0 cleared on disk");
    Ok(())
}

/// Holds the first read until the test releases it.
struct Gate {
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
    /// Signalled when the gated storage is dropped, i.e. the check is over.
    dropped: tokio::sync::mpsc::UnboundedSender<()>,
}

#[derive(Clone)]
struct GatedFactory(Arc<Gate>);

struct GatedStorage {
    inner: Box<dyn TorrentStorage>,
    gate: Arc<Gate>,
}

impl Drop for GatedStorage {
    fn drop(&mut self) {
        let _ = self.gate.dropped.send(());
    }
}

impl StorageFactory for GatedFactory {
    type Storage = Box<dyn TorrentStorage>;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<Box<dyn TorrentStorage>> {
        Ok(Box::new(GatedStorage {
            inner: Box::new(FilesystemStorageFactory::default().create(shared, metadata)?),
            gate: self.0.clone(),
        }))
    }

    // JSON persistence only stores torrents on filesystem storage.
    fn is_type_id(&self, type_id: TypeId) -> bool {
        type_id == TypeId::of::<FilesystemStorageFactory>()
    }

    fn clone_box(&self) -> BoxStorageFactory {
        Box::new(self.clone())
    }
}

impl TorrentStorage for GatedStorage {
    fn init(
        &mut self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        self.inner.init(shared, metadata)
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        let release = self.gate.release.lock().ok().and_then(|mut r| r.take());
        if let Some(release) = release {
            self.gate.entered.send(())?;
            release.recv_timeout(Duration::from_secs(15))?;
        }
        self.inner.pread_exact(file_id, offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.inner.pwrite_all(file_id, offset, buf)
    }

    fn remove_file(&self, file_id: usize, filename: &Path) -> anyhow::Result<()> {
        self.inner.remove_file(file_id, filename)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> anyhow::Result<()> {
        self.inner.remove_directory_if_empty(path)
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        self.inner.ensure_file_length(file_id, length)
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        self.inner.take()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_during_fastresume_validation_keeps_the_bitfield() -> anyhow::Result<()> {
    let seeded = Seeded::new().await?;

    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = mpsc::channel();
    let (dropped_tx, mut dropped) = tokio::sync::mpsc::unbounded_channel();
    let factory = GatedFactory(Arc::new(Gate {
        entered: entered_tx,
        release: Mutex::new(Some(release_rx)),
        dropped: dropped_tx,
    }));

    let second = session(&seeded.output, &seeded.persist, Some(Box::new(factory))).await?;
    let handle = second
        .get(seeded.info_hash.into())
        .context("torrent not restored")?;
    timeout(Duration::from_secs(15), entered.recv()).await?;

    // Takes the files from under the read that is still in flight.
    second.pause(&handle).await?;
    release.send(())?;
    timeout(Duration::from_secs(15), dropped.recv()).await?;

    assert_eq!(seeded.stored_bits()?, [0xf0]);
    second.stop().await;
    Ok(())
}
