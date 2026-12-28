use std::{
    any::TypeId,
    collections::{BTreeSet, HashMap},
    path::PathBuf,
};

use crate::{
    api::TorrentIdOrHash,
    bitv::{BitV, DiskBackedBitV},
    bitv_factory::BitVFactory,
    category::TorrentCategory,
    session::TorrentId,
    spawn_utils::BlockingSpawner,
    storage::filesystem::FilesystemStorageFactory,
    torrent_state::ManagedTorrentHandle,
    type_aliases::BF,
};
use anyhow::{Context, bail};
use async_trait::async_trait;
use futures::{StreamExt, stream::BoxStream};
use itertools::Itertools;
use librtbit_core::Id20;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, trace, warn};

use super::runtime_fields;
use super::{SerializedTorrent, SessionPersistenceStore, SessionSettings};

#[derive(Serialize, Deserialize, Default)]
struct SerializedSessionDatabase {
    torrents: HashMap<usize, SerializedTorrent>,
    #[serde(default)]
    settings: SessionSettings,
}

pub struct JsonSessionPersistenceStore {
    output_folder: PathBuf,
    db_filename: PathBuf,
    db_content: tokio::sync::RwLock<SerializedSessionDatabase>,
    spawner: BlockingSpawner,
}

impl std::fmt::Debug for JsonSessionPersistenceStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JSON database: {:?}", self.output_folder)
    }
}

impl JsonSessionPersistenceStore {
    pub async fn new(output_folder: PathBuf, spawner: BlockingSpawner) -> anyhow::Result<Self> {
        let db_filename = output_folder.join("session.json");
        tokio::fs::create_dir_all(&output_folder)
            .await
            .with_context(|| {
                format!("couldn't create directory {output_folder:?} for session storage")
            })?;

        let db = match tokio::fs::File::open(&db_filename).await {
            Ok(f) => {
                let mut buf = Vec::new();
                let mut rdr = tokio::io::BufReader::new(f);
                rdr.read_to_end(&mut buf).await?;

                match serde_json::from_slice(&buf) {
                    Ok(db) => db,
                    Err(e) => {
                        quarantine_corrupt(&db_filename, &e)?;
                        Default::default()
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(e) => {
                return Err(e).context(format!("error opening session file {db_filename:?}"));
            }
        };

        Ok(Self {
            db_filename,
            output_folder,
            db_content: tokio::sync::RwLock::new(db),
            spawner,
        })
    }

    async fn to_hash(&self, id: TorrentIdOrHash) -> anyhow::Result<Id20> {
        match id {
            TorrentIdOrHash::Id(id) => self
                .db_content
                .read()
                .await
                .torrents
                .get(&id)
                .map(|v| *v.info_hash())
                .context("not found"),
            TorrentIdOrHash::Hash(h) => Ok(h),
        }
    }

    async fn flush(&self) -> anyhow::Result<()> {
        // we don't need the write lock technically, but we need to stop concurrent modifications
        let db_content = self.db_content.write().await;
        // A shared `session.json.tmp` loses the race: write_owner_only deletes
        // whatever is already there, so a second flush can unlink the file the
        // first flush is about to rename (ENOENT). Each flush owns its temp.
        static FLUSH_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let flush_id = FLUSH_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_filename = format!("{}.{flush_id}.tmp", self.db_filename.to_str().unwrap());
        let mut buf = Vec::new();
        serde_json::to_writer(&mut buf, &*db_content).context("error serializing")?;
        trace!(?tmp_filename, "serialized DB as JSON");
        // The database now holds the proxy URL, including its password, so the
        // file is owner-only the same way the other private config files are.
        atomic_write(
            std::path::Path::new(&tmp_filename),
            &self.db_filename,
            &buf,
            true,
        )
        .await
        .with_context(|| format!("error writing {:?}", self.db_filename))?;
        trace!(filename=?self.db_filename, "wrote persistence");
        Ok(())
    }

    fn torrent_bytes_filename(&self, info_hash: &Id20) -> PathBuf {
        self.output_folder.join(format!("{info_hash:?}.torrent"))
    }

    fn bitv_filename(&self, info_hash: &Id20) -> PathBuf {
        self.output_folder.join(format!("{info_hash:?}.bitv"))
    }

    fn tags_filename(&self) -> PathBuf {
        self.output_folder.join("tags.json")
    }

    fn categories_filename(&self) -> PathBuf {
        self.output_folder.join("categories.json")
    }

    async fn update_db(
        &self,
        id: TorrentId,
        torrent: &ManagedTorrentHandle,
        write_torrent_file: bool,
    ) -> anyhow::Result<()> {
        if !torrent
            .shared
            .storage_factory
            .is_type_id(TypeId::of::<FilesystemStorageFactory>())
        {
            bail!("storages other than FilesystemStorageFactory are not supported");
        }

        // Read the torrent and store it under one lock. Otherwise two updates can read
        // before they lock and store in the reverse order, and the older state wins.
        let mut db_content = self.db_content.write().await;
        // Only `store` adds a record. An update arriving after the torrent was
        // deleted must not write it back.
        if !write_torrent_file
            && db_content
                .torrents
                .get(&id)
                .is_none_or(|t| *t.info_hash() != torrent.info_hash())
        {
            return Ok(());
        }
        let (policy, share_limits, uploaded_bytes, part_files) = runtime_fields(torrent);
        let (output_folder, output_folder_root) = super::location_fields(torrent);
        let st = SerializedTorrent {
            web_seed_urls: Some(torrent.shared().web_seed_urls.read().clone()),
            trackers: torrent
                .shared()
                .trackers
                .read()
                .iter()
                .map(|u| u.to_string())
                .collect(),
            info_hash: torrent.info_hash(),
            // we don't serialize this here, but to a file instead.
            torrent_bytes: Default::default(),
            only_files: torrent.only_files().clone(),
            file_priority_levels: Some(torrent.file_priority_levels()),
            is_paused: torrent.is_paused(),
            queued: policy.queued,
            held_for_disk: policy.held_for_disk,
            share_paused: policy.share_paused,
            queue_position: Some(torrent.queue_position()),
            force_start: torrent.is_force_started(),
            sequential_download: torrent.is_sequential_download(),
            first_last_piece_priority: torrent.is_first_last_piece_priority(),
            share_limits,
            uploaded_bytes,
            part_files,
            rate_limits: super::TorrentRateLimits::of(torrent),
            output_folder,
            output_folder_root,
            file_renames: torrent.renamed_files().into_iter().collect(),
            category: torrent.shared().category.read().clone(),
            tags: torrent.shared().tags.read().clone(),
            comment: torrent.shared().comment_override.read().clone(),
            auto_management: torrent
                .shared()
                .auto_management
                .load(std::sync::atomic::Ordering::Relaxed),
            super_seeding: torrent
                .shared()
                .super_seeding
                .load(std::sync::atomic::Ordering::Relaxed),
            download_path: torrent.shared().download_path.read().clone(),
            pending_save_path: torrent.shared().pending_save_path.read().clone(),
            added_on: Some(torrent.shared().added_on),
            completion_on: match torrent
                .shared()
                .completion_on
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                0 => None,
                value => Some(value),
            },
        };

        let torrent_bytes = torrent
            .metadata
            .load()
            .as_ref()
            .map(|i| i.torrent_bytes.clone())
            .unwrap_or_default();

        if write_torrent_file && !torrent_bytes.is_empty() {
            let torrent_bytes_file = self.torrent_bytes_filename(&torrent.info_hash());
            match tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&torrent_bytes_file)
                .await
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(&torrent_bytes).await {
                        warn!(error=?e, file=?torrent_bytes_file, "error writing torrent bytes")
                    }
                }
                Err(e) => {
                    warn!(error=?e, file=?torrent_bytes_file, "error opening torrent bytes file")
                }
            }
        }

        db_content.torrents.insert(id, st);
        // flush() takes the same lock, so release it first.
        drop(db_content);
        self.flush().await?;

        Ok(())
    }
}

#[async_trait::async_trait]
impl BitVFactory for JsonSessionPersistenceStore {
    async fn load(&self, id: TorrentIdOrHash) -> anyhow::Result<Option<Box<dyn BitV>>> {
        let h = self.to_hash(id).await?;
        let filename = self.bitv_filename(&h);
        match DiskBackedBitV::new(filename.clone(), self.spawner.clone()).await {
            Ok(bitv) => Ok(Some(bitv.into_dyn())),
            Err(e) => {
                if let Some(e) = e.downcast_ref::<std::io::Error>()
                    && matches!(e.kind(), std::io::ErrorKind::NotFound)
                {
                    return Ok(None);
                }
                // CRC mismatch or other corruption: log warning and return None
                // to trigger a full integrity check instead of aborting
                if format!("{e:#}").contains("CRC32 mismatch") {
                    warn!(?filename, "bitv CRC32 mismatch, will do full check");
                    return Ok(None);
                }
                return Err(e);
            }
        }
    }

    async fn clear(&self, id: TorrentIdOrHash) -> anyhow::Result<()> {
        let h = self.to_hash(id).await?;
        let filename = self.bitv_filename(&h);
        tokio::fs::remove_file(&filename)
            .await
            .with_context(|| format!("error removing {filename:?}"))
    }

    async fn store_initial_check(
        &self,
        id: TorrentIdOrHash,
        b: BF,
    ) -> anyhow::Result<Box<dyn BitV>> {
        let h = self.to_hash(id).await?;
        let filename = self.bitv_filename(&h);
        // Use a distinct .init_tmp suffix from the DiskBackedBitV flusher (which uses .bitv.tmp)
        // to avoid a race where an old flusher's rename steals our temp file before we rename it.
        let tmp_filename = format!("{}.init_tmp", filename.to_str().context("bug")?);
        let data = crate::bitv::bitv_with_header(b.as_raw_slice());
        // Write under the db lock so a background delete of an older id for
        // this hash, which removes files under the same lock, cannot interleave
        // with the write. The record is always stored before the initial check
        // runs, so that delete's "added again" recheck keeps this file.
        let db_content = self.db_content.write().await;
        atomic_write(std::path::Path::new(&tmp_filename), &filename, &data, false)
            .await
            .with_context(|| format!("error writing {filename:?}"))?;
        drop(db_content);
        trace!(?filename, "stored initial check bitfield");
        Ok(DiskBackedBitV::new(filename.clone(), self.spawner.clone())
            .await
            .with_context(|| format!("error constructing MmapBitV from file {filename:?}"))?
            .into_dyn())
    }
}

#[async_trait]
impl SessionPersistenceStore for JsonSessionPersistenceStore {
    async fn next_id(&self) -> anyhow::Result<TorrentId> {
        Ok(self
            .db_content
            .read()
            .await
            .torrents
            .keys()
            .copied()
            .max()
            .map(|max| max + 1)
            .unwrap_or(0))
    }

    async fn delete(&self, id: TorrentId) -> anyhow::Result<()> {
        debug!(?id, "attempting to delete");
        // BIG NOTE: DO NOT inline this variable. Otherwise Rust doesn't drop the lock and it deadlocks
        // when calling flush - because let bindings prolong the duration.
        let removed = self.db_content.write().await.torrents.remove(&id);
        if let Some(t) = removed {
            debug!(?id, "deleted from in-memory db, flushing");
            self.flush().await?;
            // Delete runs in the background, so the same torrent may have been
            // added again under a new id by now. Its files share this name;
            // leave them. The write lock keeps a concurrent store out until
            // the files are gone.
            let db_content = self.db_content.write().await;
            if db_content
                .torrents
                .values()
                .any(|v| v.info_hash() == t.info_hash())
            {
                debug!(?id, "torrent was added again, keeping its files");
                return Ok(());
            }
            for tf in [
                self.torrent_bytes_filename(&t.info_hash),
                self.bitv_filename(&t.info_hash),
            ] {
                if let Err(e) = tokio::fs::remove_file(&tf).await {
                    warn!(error=?e, filename=?tf, "error removing");
                } else {
                    debug!(filename=?tf, "removed");
                }
            }
            drop(db_content);
        } else {
            bail!("error deleting: didn't find torrent id={id}")
        }

        Ok(())
    }

    async fn get(&self, id: TorrentId) -> anyhow::Result<SerializedTorrent> {
        let mut st = self
            .db_content
            .read()
            .await
            .torrents
            .get(&id)
            .cloned()
            .context("no torrent found")?;
        let mut buf = Vec::new();
        let torrent_bytes_filename = self.torrent_bytes_filename(&st.info_hash);
        let mut torrent_bytes_file = match tokio::fs::File::open(&torrent_bytes_filename).await {
            Ok(f) => f,
            Err(e) => {
                warn!(error=?e, filename=?torrent_bytes_filename, "error opening torrent bytes file");
                return Ok(st);
            }
        };
        if let Err(e) = torrent_bytes_file.read_to_end(&mut buf).await {
            warn!(error=?e, filename=?torrent_bytes_filename, "error reading torrent bytes file");
        } else {
            st.torrent_bytes = buf.into();
        }
        return Ok(st);
    }

    async fn stream_all(
        &self,
    ) -> anyhow::Result<BoxStream<'_, anyhow::Result<(TorrentId, SerializedTorrent)>>> {
        let all_ids = self
            .db_content
            .read()
            .await
            .torrents
            .keys()
            .copied()
            .collect_vec();
        Ok(futures::stream::iter(all_ids)
            .then(move |id| async move { self.get(id).await.map(move |st| (id, st)) })
            .boxed())
    }

    async fn store(&self, id: TorrentId, torrent: &ManagedTorrentHandle) -> anyhow::Result<()> {
        self.update_db(id, torrent, true).await
    }

    async fn update_metadata(
        &self,
        id: TorrentId,
        torrent: &ManagedTorrentHandle,
    ) -> anyhow::Result<()> {
        self.update_db(id, torrent, false).await
    }

    async fn load_session_settings(&self) -> anyhow::Result<SessionSettings> {
        Ok(self.db_content.read().await.settings.clone())
    }

    async fn store_session_settings(&self, settings: &SessionSettings) -> anyhow::Result<()> {
        self.db_content.write().await.settings = settings.clone();
        self.flush().await
    }

    async fn load_categories(&self) -> anyhow::Result<HashMap<String, TorrentCategory>> {
        let filename = self.categories_filename();
        match tokio::fs::File::open(&filename).await {
            Ok(f) => {
                let mut buf = Vec::new();
                let mut rdr = tokio::io::BufReader::new(f);
                rdr.read_to_end(&mut buf).await?;
                match serde_json::from_slice(&buf) {
                    Ok(categories) => Ok(categories),
                    Err(e) => {
                        quarantine_corrupt(&filename, &e)?;
                        Ok(HashMap::new())
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e).context(format!("error opening categories file {filename:?}")),
        }
    }

    async fn store_categories(
        &self,
        categories: &HashMap<String, TorrentCategory>,
    ) -> anyhow::Result<()> {
        let filename = self.categories_filename();
        let tmp_filename = filename.with_extension("json.tmp");
        let buf = serde_json::to_vec_pretty(categories).context("error serializing categories")?;
        atomic_write(&tmp_filename, &filename, &buf, false)
            .await
            .with_context(|| format!("error writing {filename:?}"))?;
        trace!(filename=?filename, "wrote categories");
        Ok(())
    }

    async fn load_tags(&self) -> anyhow::Result<BTreeSet<String>> {
        let filename = self.tags_filename();
        match tokio::fs::read(&filename).await {
            Ok(buf) => match serde_json::from_slice(&buf) {
                Ok(tags) => Ok(tags),
                Err(e) => {
                    quarantine_corrupt(&filename, &e)?;
                    Ok(BTreeSet::new())
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e).context(format!("error reading tags file {filename:?}")),
        }
    }

    async fn store_tags(&self, tags: &BTreeSet<String>) -> anyhow::Result<()> {
        let filename = self.tags_filename();
        let tmp_filename = filename.with_extension("json.tmp");
        let buf = serde_json::to_vec_pretty(tags).context("error serializing tags")?;
        atomic_write(&tmp_filename, &filename, &buf, false)
            .await
            .with_context(|| format!("error writing {filename:?}"))?;
        trace!(filename=?filename, "wrote tags");
        Ok(())
    }
}
/// Crash-safe replace of `dest`: write `tmp`, fsync it, rename over `dest`,
/// then fsync the parent directory so the rename itself is durable.
async fn atomic_write(
    tmp: &std::path::Path,
    dest: &std::path::Path,
    bytes: &[u8],
    owner_only: bool,
) -> anyhow::Result<()> {
    let (tmp, dest, bytes) = (tmp.to_owned(), dest.to_owned(), bytes.to_vec());
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        use std::io::Write;
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if owner_only {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let _ = owner_only;
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("error opening {tmp:?}"))?;
        file.write_all(&bytes)
            .with_context(|| format!("error writing {tmp:?}"))?;
        file.sync_all()
            .with_context(|| format!("error syncing {tmp:?}"))?;
        drop(file);
        std::fs::rename(&tmp, &dest)
            .with_context(|| format!("error renaming {tmp:?} to {dest:?}"))?;
        #[cfg(unix)]
        if let Some(parent) = dest.parent() {
            let parent = if parent.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                parent
            };
            std::fs::File::open(parent)
                .and_then(|d| d.sync_all())
                .with_context(|| format!("error syncing directory {parent:?}"))?;
        }
        Ok(())
    })
    .await
    .context("atomic write task failed")?
}

/// Move an unparseable state file aside under a unique name. Refusing to
/// continue when that fails prevents the next save from destroying the only
/// copy of the previous state.
fn quarantine_corrupt(
    path: &std::path::Path,
    err: &dyn std::fmt::Display,
) -> anyhow::Result<PathBuf> {
    static QUARANTINE_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut name = path.as_os_str().to_owned();
    let id = QUARANTINE_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    name.push(format!(".corrupt.{timestamp}.{id}"));
    let corrupt = PathBuf::from(name);
    std::fs::rename(path, &corrupt).with_context(|| {
        format!("corrupt state file ({err}); could not quarantine {path:?} as {corrupt:?}")
    })?;
    warn!(
        ?path,
        ?corrupt,
        "corrupt state file ({err}); quarantined, starting with empty state"
    );
    Ok(corrupt)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A late update (from a move that outlived the torrent, say) must not
    /// bring a deleted record back.
    #[tokio::test]
    async fn update_metadata_does_not_restore_a_deleted_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("payload.bin"), vec![0x11; 32 * 1024]).unwrap();
        let torrent = crate::create_torrent(&data, Default::default(), &BlockingSpawner::new(1))
            .await
            .unwrap()
            .as_bytes()
            .unwrap();
        let session = crate::Session::new(data.clone()).await.unwrap();
        let handle = session
            .add_torrent(
                crate::AddTorrent::from_bytes(torrent),
                Some(crate::AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();

        let store =
            JsonSessionPersistenceStore::new(dir.path().join("db"), BlockingSpawner::new(1))
                .await
                .unwrap();
        store.store(handle.id(), &handle).await.unwrap();
        store.delete(handle.id()).await.unwrap();
        store.update_metadata(handle.id(), &handle).await.unwrap();

        assert!(store.get(handle.id()).await.is_err());
    }

    #[tokio::test]
    async fn json_store_persists_session_settings() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = BlockingSpawner::new(1);
        let store = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner.clone())
            .await
            .unwrap();
        let settings = SessionSettings {
            output_folder: Some(dir.path().join("downloads/{category}")),
            completed_folder: Some(dir.path().join("completed/{category}")),
            max_active_downloads: Some(3),
            max_active_seeds: None,
            min_free_disk_space: Some(0),
            part_files: Some(true),
            seed_limits: None,
            proxy_url: None,
            network: Some(super::super::NetworkSettings {
                listen_ip: Some("127.0.0.1".parse().unwrap()),
                listen_port: Some(6881),
                dht_enabled: Some(false),
                lsd_enabled: None,
                upnp_port_forward: Some(true),
                encryption: Some(crate::EncryptionMode::Required),
                peer_transport: Some(crate::PeerTransport::Both),
                anonymous_mode: Some(true),
                mixed_mode: Some(crate::MixedModeAlgorithm::PeerProportional),
                announce_port: Some(51413),
                disable_upload: Some(true),
                disable_trackers: Some(false),
                tracker_interval_secs: Some(0),
                upnp_server_enabled: Some(true),
                upnp_server_friendly_name: Some("Attic".to_owned()),
            }),
            advanced: Some(super::super::AdvancedSettings {
                connect_timeout_secs: Some(15),
                upload_slots: Some(8),
                fastresume_validation_denom: Some(0),
                concurrent_recheck_limit: Some(3),
                recheck_read_mibps: Some(50),
                ..Default::default()
            }),
            on_complete: None,
            incomplete_folder: Some(dir.path().join("incomplete")),
            auto_tmm_default: Some(true),
            banned_peers: vec!["10.1.2.3".parse().unwrap(), "2001:db8::7".parse().unwrap()],
            bind: Some(super::super::BindSettings {
                device: Some("wg0".to_owned()),
                address: Some("10.8.0.2".parse().unwrap()),
            }),
            downloads: Some(crate::session::DownloadsSettings {
                excluded_file_names: vec!["*.nfo".to_owned()],
                auto_trackers: vec!["udp://tracker.example:80/announce".to_owned()],
                add_to_top_of_queue: true,
                watch_folders: vec![crate::session::WatchFolder {
                    id: 1,
                    path: dir.path().join("watch"),
                    category: Some("tv".to_owned()),
                    save_path: None,
                    tags: vec!["auto".to_owned()],
                    start_paused: true,
                    after_add: crate::session::WatchFileAction::Rename,
                }],
            }),
        };

        store.store_session_settings(&settings).await.unwrap();
        let reopened = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner)
            .await
            .unwrap();

        assert_eq!(reopened.load_session_settings().await.unwrap(), settings);
    }

    #[tokio::test]
    async fn json_store_round_trips_proxy_url_and_restricts_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = BlockingSpawner::new(1);
        let store = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner.clone())
            .await
            .unwrap();
        let secret = "socks5://user:secret@127.0.0.1:1080";
        let settings = SessionSettings {
            proxy_url: Some(secret.to_owned()),
            ..SessionSettings::default()
        };
        store.store_session_settings(&settings).await.unwrap();

        let reopened = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner)
            .await
            .unwrap();
        let loaded = reopened.load_session_settings().await.unwrap();
        // The password stays in the file so a restart can still connect. Masking
        // happens on the read that leaves the process, not here.
        assert_eq!(loaded.proxy_url.as_deref(), Some(secret));
        assert!(!loaded.proxy_url.as_deref().unwrap().contains("***"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("session.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "session database must be owner-only");
        }

        let cleared = SessionSettings::default();
        reopened.store_session_settings(&cleared).await.unwrap();
        let again =
            JsonSessionPersistenceStore::new(dir.path().to_path_buf(), BlockingSpawner::new(1))
                .await
                .unwrap();
        assert_eq!(again.load_session_settings().await.unwrap().proxy_url, None);
    }

    #[tokio::test]
    async fn truncated_state_files_are_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = BlockingSpawner::new(1);
        for name in ["tags.json", "categories.json", "session.json"] {
            std::fs::write(dir.path().join(name), b"{\"trunc").unwrap();
        }
        let store = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner)
            .await
            .unwrap();
        assert!(store.load_tags().await.unwrap().is_empty());
        assert!(store.load_categories().await.unwrap().is_empty());
        assert!(store.load_session_settings().await.is_ok());
        for name in ["tags.json", "categories.json", "session.json"] {
            assert!(!dir.path().join(name).exists(), "{name} should be moved");
            assert!(std::fs::read_dir(dir.path()).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{name}.corrupt."))
            }));
        }
        let tags: BTreeSet<String> = ["a".to_owned()].into();
        store.store_tags(&tags).await.unwrap();
        assert_eq!(store.load_tags().await.unwrap(), tags);
    }

    #[test]
    fn corrupt_quarantine_failure_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        let error = quarantine_corrupt(&missing, &"invalid JSON").unwrap_err();
        assert!(error.to_string().contains("could not quarantine"));
    }

    #[test]
    fn corrupt_quarantines_do_not_replace_earlier_copies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        std::fs::write(&path, "first").unwrap();
        let first = quarantine_corrupt(&path, &"invalid JSON").unwrap();
        std::fs::write(&path, "second").unwrap();
        let second = quarantine_corrupt(&path, &"invalid JSON").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(first).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "second");
    }

    #[tokio::test]
    async fn json_store_persists_tag_registry() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = BlockingSpawner::new(1);
        let store = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner.clone())
            .await
            .unwrap();
        assert!(store.load_tags().await.unwrap().is_empty());

        let tags: BTreeSet<String> = ["hd".to_owned(), "tv".to_owned()].into();
        store.store_tags(&tags).await.unwrap();
        let reopened = JsonSessionPersistenceStore::new(dir.path().to_path_buf(), spawner)
            .await
            .unwrap();

        assert_eq!(reopened.load_tags().await.unwrap(), tags);
    }

    #[test]
    fn serialized_torrent_tags_round_trip_and_default_empty() {
        let legacy = serde_json::json!({
            "info_hash": "0000000000000000000000000000000000000000",
            "trackers": [],
            "output_folder": "/tmp",
            "only_files": null,
            "is_paused": false,
        });
        let st: SerializedTorrent = serde_json::from_value(legacy.clone()).unwrap();
        let (_, opts) = st.into_add_torrent().unwrap();
        assert!(opts.tags.is_empty());

        let mut tagged = legacy;
        tagged["tags"] = serde_json::json!(["tv", "hd"]);
        let st: SerializedTorrent = serde_json::from_value(tagged).unwrap();
        let reserialized = serde_json::to_value(&st).unwrap();
        assert_eq!(reserialized["tags"], serde_json::json!(["hd", "tv"]));
        let (_, opts) = st.into_add_torrent().unwrap();
        assert_eq!(opts.tags, vec!["hd", "tv"]);
    }

    #[test]
    fn serialized_torrent_empty_web_seed_override_survives_restart() {
        let legacy = serde_json::json!({
            "info_hash": "0000000000000000000000000000000000000000",
            "trackers": [],
            "output_folder": "/tmp",
            "only_files": null,
            "is_paused": false,
        });
        let legacy_state: SerializedTorrent = serde_json::from_value(legacy.clone()).unwrap();
        assert!(legacy_state.restored_state().web_seed_urls.is_none());

        let mut removed_all = legacy;
        removed_all["web_seed_urls"] = serde_json::json!([]);
        let saved: SerializedTorrent = serde_json::from_value(removed_all).unwrap();
        let restarted: SerializedTorrent =
            serde_json::from_value(serde_json::to_value(saved).unwrap()).unwrap();
        assert_eq!(restarted.restored_state().web_seed_urls, Some(Vec::new()));
    }

    #[test]
    fn serialized_torrent_file_renames_round_trip_and_default_empty() {
        let legacy = serde_json::json!({
            "info_hash": "0000000000000000000000000000000000000000",
            "trackers": [],
            "output_folder": "/tmp",
            "only_files": null,
            "is_paused": false,
        });
        let st: SerializedTorrent = serde_json::from_value(legacy.clone()).unwrap();
        assert!(
            serde_json::to_value(&st)
                .unwrap()
                .get("file_renames")
                .is_none()
        );
        let (_, opts) = st.into_add_torrent().unwrap();
        assert!(opts.file_renames.is_empty());

        let mut renamed = legacy;
        renamed["file_renames"] = serde_json::json!({"2": "b/c.bin", "0": "a.bin"});
        let st: SerializedTorrent = serde_json::from_value(renamed).unwrap();
        let reserialized = serde_json::to_value(&st).unwrap();
        assert_eq!(
            reserialized["file_renames"],
            serde_json::json!({"0": "a.bin", "2": "b/c.bin"})
        );
        let (_, opts) = st.into_add_torrent().unwrap();
        assert_eq!(
            opts.file_renames,
            vec![(0, PathBuf::from("a.bin")), (2, PathBuf::from("b/c.bin"))]
        );
    }

    #[tokio::test]
    async fn json_store_persists_relocation_and_file_renames() {
        use crate::{AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, create_torrent};

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("payload.bin"), vec![0x42; 32 * 1024]).unwrap();
        let torrent = create_torrent(
            &data,
            CreateTorrentOptions {
                piece_length: Some(16_384),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap()
        .as_bytes()
        .unwrap()
        .to_vec();
        let session = Session::new(data.clone()).await.unwrap();
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder_root: Some(data.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();

        let store =
            JsonSessionPersistenceStore::new(dir.path().join("db"), BlockingSpawner::new(1))
                .await
                .unwrap();
        store.store(handle.id(), &handle).await.unwrap();
        let (_, opts) = store
            .get(handle.id())
            .await
            .unwrap()
            .into_add_torrent()
            .unwrap();
        assert!(
            opts.output_folder_root.is_some(),
            "unmoved torrent keeps its root"
        );

        let new_root = dir.path().join("moved");
        let new_rel = PathBuf::from("renamed/payload.bin");
        session
            .set_location(&handle, new_root.clone())
            .await
            .unwrap();
        session
            .rename_files(&handle, &[(0, new_rel.clone())])
            .await
            .unwrap();
        store.update_metadata(handle.id(), &handle).await.unwrap();

        let (_, opts) = store
            .get(handle.id())
            .await
            .unwrap()
            .into_add_torrent()
            .unwrap();
        assert_eq!(
            opts.output_folder,
            Some(new_root.to_string_lossy().into_owned())
        );
        assert_eq!(opts.output_folder_root, None);
        assert_eq!(opts.file_renames, vec![(0, new_rel.clone())]);
        assert!(new_root.join(&new_rel).exists());
    }
    /// A background delete of id 0 that runs after the same torrent was added
    /// again as id 1 must keep the files both ids share (WI-5341). Re-adding
    /// first and deleting second is the deterministic form of that race: the
    /// delete's recheck sees the re-add exactly as it would mid-flush.
    #[tokio::test]
    async fn delete_keeps_files_of_a_torrent_added_again() {
        use crate::{AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, create_torrent};

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("payload.bin"), vec![0x42; 32 * 1024]).unwrap();
        let torrent = create_torrent(
            &data,
            CreateTorrentOptions {
                piece_length: Some(16_384),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap()
        .as_bytes()
        .unwrap()
        .to_vec();
        let session = Session::new(data.clone()).await.unwrap();
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder_root: Some(data.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();

        let store =
            JsonSessionPersistenceStore::new(dir.path().join("db"), BlockingSpawner::new(1))
                .await
                .unwrap();
        let h = handle.info_hash();
        store.store(0, &handle).await.unwrap();
        std::fs::write(store.bitv_filename(&h), b"bitv").unwrap();
        // The re-add under a new id lands before the old id's delete gets to
        // its file cleanup.
        store.store(1, &handle).await.unwrap();
        store.delete(0).await.unwrap();

        assert!(
            store.torrent_bytes_filename(&h).exists(),
            "re-added torrent lost its .torrent"
        );
        assert!(
            store.bitv_filename(&h).exists(),
            "re-added torrent lost its .bitv"
        );
        assert!(store.get(0).await.is_err(), "id 0 is gone");
        assert_eq!(*store.get(1).await.unwrap().info_hash(), h);

        // Deleting the last id for the hash removes its files.
        store.delete(1).await.unwrap();
        assert!(!store.torrent_bytes_filename(&h).exists());
        assert!(!store.bitv_filename(&h).exists());
        session.stop().await;
    }

    /// Adds the torrent from the test payload to a fresh session and returns
    /// the temp dir, the session and its handle.
    async fn bitv_fixture() -> (
        tempfile::TempDir,
        std::sync::Arc<crate::Session>,
        ManagedTorrentHandle,
    ) {
        use crate::{AddTorrent, AddTorrentOptions, CreateTorrentOptions, Session, create_torrent};

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("payload.bin"), vec![0x42; 32 * 1024]).unwrap();
        let torrent = create_torrent(
            &data,
            CreateTorrentOptions {
                piece_length: Some(16_384),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap()
        .as_bytes()
        .unwrap()
        .to_vec();
        let session = Session::new(data.clone()).await.unwrap();
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder_root: Some(data.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        (dir, session, handle)
    }

    fn empty_bitfield() -> BF {
        crate::torrent_state::live::make_piece_bitfield(
            &librtbit_core::lengths::Lengths::new(32 * 1024, 16_384).unwrap(),
        )
    }

    /// Production order: `Session::add_torrent` stores the record, then the
    /// initial check writes the `.bitv` by hash. Deleting that torrent with no
    /// metadata update in between must remove its `.bitv` (WI-5352 review).
    #[tokio::test]
    async fn delete_after_initial_check_removes_bitv() {
        let (dir, session, handle) = bitv_fixture().await;
        let store =
            JsonSessionPersistenceStore::new(dir.path().join("db"), BlockingSpawner::new(1))
                .await
                .unwrap();
        let h = handle.info_hash();
        store.store(0, &handle).await.unwrap();
        drop(
            store
                .store_initial_check(TorrentIdOrHash::Hash(h), empty_bitfield())
                .await
                .unwrap(),
        );
        assert!(store.bitv_filename(&h).exists());
        store.delete(0).await.unwrap();
        assert!(
            !store.bitv_filename(&h).exists(),
            "the deleted torrent's .bitv was left behind"
        );
        session.stop().await;
    }

    /// A re-add stores its new record before its initial check runs, so a
    /// background delete of the old id that comes after the re-add's check
    /// keeps the `.bitv` through the "added again" recheck under the lock.
    #[tokio::test]
    async fn delete_of_old_id_keeps_bitv_of_the_re_added_torrent() {
        let (dir, session, handle) = bitv_fixture().await;
        let store =
            JsonSessionPersistenceStore::new(dir.path().join("db"), BlockingSpawner::new(1))
                .await
                .unwrap();
        let h = handle.info_hash();
        store.store(0, &handle).await.unwrap();
        store.store(1, &handle).await.unwrap();
        drop(
            store
                .store_initial_check(TorrentIdOrHash::Hash(h), empty_bitfield())
                .await
                .unwrap(),
        );
        store.delete(0).await.unwrap();
        assert!(
            store.bitv_filename(&h).exists(),
            "the re-added torrent's .bitv was removed by the old id's delete"
        );
        store.delete(1).await.unwrap();
        assert!(!store.bitv_filename(&h).exists());
        session.stop().await;
    }
}
