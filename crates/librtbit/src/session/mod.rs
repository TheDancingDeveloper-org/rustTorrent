mod downloads_opts;
mod helpers;
mod netwatch;
mod network;
mod on_complete;
mod peer_sources;
pub(crate) mod rebind;
pub(crate) mod scheduler;
mod types;

pub use downloads_opts::DownloadsSettings;
// Watch folders are configured over the HTTP API; the watcher also needs the
// after-add action.
#[cfg(any(feature = "watch", test))]
pub use downloads_opts::WatchFileAction;
#[cfg(any(feature = "http-api", feature = "watch", test))]
pub use downloads_opts::WatchFolder;
// The list validators back the HTTP API's settings endpoints.
#[cfg(feature = "http-api")]
pub use downloads_opts::{validate_auto_trackers, validate_excluded_names};
pub use on_complete::{CompletedTorrent, EventDetails, HookAction, OnCompleteHook, TorrentEvent};
pub use rebind::{BindLinkState, BindStatus, InterfaceInfo, list_interfaces};
pub(crate) use scheduler::PolicyFlags;
pub use scheduler::QueueMove;
use scheduler::encode_limit;
pub use scheduler::{ShareLimitAction, ShareLimits};

/// How often a running session saves torrent state when no interval is configured.
const PERSIST_INTERVAL: Duration = Duration::from_secs(60);
pub use types::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, EncryptionMode, ListOnlyResponse,
    SessionOptions, SessionPersistenceConfig,
};
// Public API: used by the CLI binary
pub(crate) use types::CheckedIncomingConnection;
#[expect(
    unused_imports,
    reason = "re-exported for external users of the crate; nothing inside the crate uses it"
)]
pub use types::read_local_file_including_stdin;

#[cfg(test)]
use types::torrent_file_from_info_bytes;
use types::torrent_from_bytes;

use std::{
    borrow::Cow,
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    num::NonZeroU16,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::{
    ManagedTorrent, ManagedTorrentShared,
    api::TorrentIdOrHash,
    bitv_factory::{BitVFactory, NonPersistentBitVFactory},
    category::CategoryManager,
    error::SessionRestoring,
    ip_ranges::IpRanges,
    limits::Limits,
    merge_streams::merge_streams,
    peer_connection::PeerConnectionOptions,
    session_persistence::{
        AdvancedSettings, NetworkSettings, RestoredState, SessionPersistenceStore, SessionSettings,
        json::JsonSessionPersistenceStore,
    },
    session_stats::SessionStats,
    spawn_utils::BlockingSpawner,
    storage::{
        BoxStorageFactory, StorageFactoryExt, TorrentStorage, filesystem::FilesystemStorageFactory,
    },
    stream_connect::ProxyConfig,
    stream_connect::{StreamConnector, StreamConnectorArgs},
    tag::TagManager,
    torrent_state::{
        ManagedTorrentHandle, ManagedTorrentLocked, ManagedTorrentOptions, ManagedTorrentState,
        TorrentMetadata, initializing::TorrentStateInitializing,
    },
};
use anyhow::{Context, bail};
use arc_swap::ArcSwapOption;
use buffers::ByteBufOwned;
use dht::{Dht, Id20};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use itertools::Itertools;
use librtbit_core::{
    AnnouncePort, crate_version, peer_id::generate_azereus_style, spawn_utils::spawn_with_cancel,
    torrent_metainfo::ValidatedTorrentMetaV1Info,
};
use librtbit_lsd::LocalServiceDiscovery;
use parking_lot::RwLock;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{Instrument, debug, debug_span, error, info, trace, warn};
use tracker_comms::UdpTrackerClient;

use helpers::{compute_only_files, remove_files_and_dirs};
use types::{InternalAddResult, SessionDatabase};

pub const SUPPORTED_SCHEMES: [&str; 4] = ["http:", "https:", "magnet:", "file:"];

pub type TorrentId = usize;

pub(crate) fn expand_folder_template(folder: &Path, category: Option<&str>) -> PathBuf {
    let folder = folder.to_string_lossy();
    if !folder.contains("{category}") {
        return PathBuf::from(folder.as_ref());
    }

    let category = category
        .map(str::trim)
        .filter(|category| !category.is_empty())
        .unwrap_or("uncategorized");
    let sanitized = category
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            _ => c,
        })
        .collect::<String>();

    PathBuf::from(folder.replace("{category}", &sanitized))
}

pub struct Session {
    // Core state and services
    pub(crate) db: RwLock<SessionDatabase>,
    next_id: AtomicUsize,
    pub(crate) bitv_factory: Arc<dyn BitVFactory>,
    pub(super) spawner: BlockingSpawner,

    // Network
    peer_id: Id20,
    announce_port: AnnouncePort,
    /// Where the peer listener is bound. Changes on a rebind; `None` while the
    /// kill switch holds the listener closed.
    listen_addr: parking_lot::RwLock<Option<SocketAddr>>,
    /// Whether a UPnP port forward was requested at startup. The forwarder
    /// itself is spawned once and there is no runtime switch.
    upnp_port_forward: bool,
    /// Interface/address binding, the kill switch and what to restart on a
    /// rebind (see [`rebind`]).
    pub(crate) net: rebind::NetBinding,
    /// Swapped on a rebind; empty while the kill switch is engaged.
    dht: ArcSwapOption<dht::DhtState>,
    pub(crate) connector: Arc<StreamConnector>,
    /// Rebuilt on a rebind, so it binds to the new interface.
    reqwest_client: parking_lot::RwLock<reqwest::Client>,
    udp_tracker_client: parking_lot::RwLock<Option<UdpTrackerClient>>,
    /// Tracker switch and forced interval, watched by every announce loop.
    tracker_policy: tokio::sync::watch::Sender<tracker_comms::TrackerPolicy>,
    /// Set once the HTTP server is up (see [`crate::upnp_media_server`]).
    #[cfg(all(feature = "http-api", feature = "upnp-serve-adapter"))]
    pub(crate) upnp_server: std::sync::OnceLock<Arc<crate::upnp_media_server::UpnpMediaServer>>,

    // Lifecycle management
    cancellation_token: CancellationToken,
    /// Child of `cancellation_token` that owns the TCP/uTP listeners.
    /// Cancelled in `stop` only after torrents have paused, so the uTP
    /// dispatcher is not torn down while the accept loop is still running.
    listener_cancellation_token: CancellationToken,
    _cancellation_token_drop_guard: DropGuard,

    // Runtime settings
    output_folder: RwLock<PathBuf>,
    /// Test seam: skip the same-filesystem relocation so the cross-device
    /// copy fallback runs.
    #[cfg(test)]
    pub(crate) force_copy_fallback: std::sync::atomic::AtomicBool,
    peer_opts: PeerConnectionOptions,
    /// Live overrides of the session peer timeouts, in seconds. 0 means unset
    /// (the startup value in `peer_opts` applies). Set from the Advanced tab.
    peer_connect_timeout_secs: AtomicU64,
    peer_read_write_timeout_secs: AtomicU64,
    peer_keep_alive_secs: AtomicU64,
    /// Upload slots given to each torrent started from now on. Live.
    upload_slots: AtomicUsize,
    /// Session default for resolving a magnet link, in seconds. A per-add
    /// value still wins. Never 0: the Advanced tab's minimum is 10 seconds. Live.
    magnet_resolution_timeout_secs: AtomicU64,
    /// Incoming handshakes allowed at once. Read when the listener starts.
    max_concurrent_handshakes: usize,
    /// Advanced knobs as saved (and as they will be written back). Absent
    /// fields are at their default.
    saved_advanced: parking_lot::RwLock<AdvancedSettings>,
    /// What the saved knobs were when this process started: the restart
    /// knobs in here are the ones actually running.
    startup_advanced: AdvancedSettings,
    default_storage_factory: Option<BoxStorageFactory>,
    persistence: Option<Arc<dyn SessionPersistenceStore>>,
    /// Persistence deletes still writing to disk. `delete` returns once the
    /// torrent is out of the session; the store's flush (fsync) finishes here,
    /// and `stop` waits for it.
    persistence_deletes: tokio_util::task::TaskTracker,
    /// Saved torrents are still being added back (see `SessionOptions::defer_restore`).
    restore_done: tokio::sync::watch::Sender<bool>,
    // Startup can finish with missing records. Destructive migrations need all of them.
    restore_complete: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    restore_gate: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    restore_step_gate: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    pub(crate) schedulers_started: std::sync::atomic::AtomicBool,
    trackers: HashSet<url::Url>,

    pub(crate) lsd: parking_lot::RwLock<Option<LocalServiceDiscovery>>,

    // Categories
    category_manager: CategoryManager,
    tag_manager: TagManager,

    // Limits and throttling
    pub(crate) concurrent_initialize_semaphore: Arc<tokio::sync::Semaphore>,
    pub ratelimits: Limits,
    pub(crate) mixed_mode: crate::limits::MixedModeLimits,
    pub(crate) peer_limit_atomic: AtomicUsize,
    pub(crate) concurrent_init_limit_atomic: AtomicUsize,
    pub(crate) recheck_throttle: Arc<crate::file_ops::ReadThrottle>,

    pub blocklist: parking_lot::RwLock<IpRanges>,
    /// Last text submitted to the IP filter. Not a secret.
    ip_filter_text: parking_lot::RwLock<String>,
    /// Full proxy URL, credentials included. Never log or return this.
    proxy_url: parking_lot::RwLock<Option<String>>,
    /// Network settings saved for the next start. Not applied to this process.
    pending_network: parking_lot::RwLock<Option<NetworkSettings>>,
    /// What this start did with the saved network settings.
    saved_network_status: Option<SavedNetworkStatus>,
    pub allowlist: Option<IpRanges>,
    /// Manually banned IPs, saved in the session settings.
    banned_peers: RwLock<HashSet<IpAddr>>,

    // Monitoring / tracing / logging
    pub(crate) stats: Arc<SessionStats>,
    root_span: Option<tracing::Span>,

    // Feature flags
    /// Shared with every torrent, so a change applies to running ones.
    upload_disabled: Arc<std::sync::atomic::AtomicBool>,
    pub ipv4_only: bool,
    pub peer_limit: Option<usize>,

    /// Configurable cap for probabilistic fastresume validation denominator.
    pub(crate) fastresume_validation_denom: Option<u32>,
    // Move-on-complete: destination folder for finished torrents
    completed_folder: RwLock<Option<PathBuf>>,
    // Keep incomplete torrents here; they move to their save path on completion.
    incomplete_folder: RwLock<Option<PathBuf>>,
    // Automatic torrent management default for new torrents.
    auto_tmm_default: std::sync::atomic::AtomicBool,

    // Run once per torrent when it finishes downloading.
    on_complete: RwLock<OnCompleteHook>,

    // Let's Encrypt short-lived IP address certificate settings.
    acme_ip_cert: RwLock<crate::session_persistence::AcmeIpCertSettings>,

    // Queue limits and the low-disk guard, enforced by the policy pass. 0 = off.
    max_active_downloads: AtomicUsize,
    max_active_seeds: AtomicUsize,
    min_free_disk_space: std::sync::atomic::AtomicU64,
    /// Test stand-in for free-space measurement. `None` means the OS.
    free_space_provider: RwLock<Option<scheduler::FreeSpaceFn>>,
    use_part_files: std::sync::atomic::AtomicBool,
    /// Global seed limits for torrents that have none of their own.
    seed_limits: RwLock<crate::session::ShareLimits>,

    // Alternative ("turtle mode") speed limits state.
    pub(crate) alt_speed: crate::alt_speed::AltSpeedState,

    /// Excluded names, auto trackers, add-to-top and the watch folder list.
    downloads_opts: RwLock<DownloadsSettings>,
    /// Running watchers by watch folder id; cancel to stop one.
    watch_cancels: parking_lot::Mutex<std::collections::HashMap<u32, CancellationToken>>,
}

/// Apply network settings saved from the web UI to the startup options. A
/// listen address or port only changes an enabled listener; it never turns
/// listening on.
fn apply_network_settings(opts: &mut SessionOptions, net: &NetworkSettings) {
    if let Some(listen) = opts.listen.as_mut() {
        if let Some(ip) = net.listen_ip {
            listen.listen_addr.set_ip(ip);
        }
        if let Some(port) = net.listen_port {
            listen.listen_addr.set_port(port);
        }
        if let Some(upnp) = net.upnp_port_forward {
            listen.enable_upnp_port_forwarding = upnp;
        }
        if let Some(port) = net.announce_port.filter(|p| *p != 0) {
            listen.announce_port = Some(port);
        }
    }
    if let Some(dht) = net.dht_enabled {
        opts.disable_dht = !dht;
    }
    if let Some(lsd) = net.lsd_enabled {
        opts.disable_local_service_discovery = !lsd;
    }
    if let Some(mode) = net.encryption {
        opts.encryption = mode;
    }
    if let Some(transport) = net.peer_transport {
        apply_peer_transport(opts, transport);
    }
    if let Some(mode) = net.mixed_mode {
        opts.mixed_mode = mode;
    }
    if let Some(anonymous) = net.anonymous_mode {
        opts.anonymous_mode = anonymous;
    }
    if let Some(disabled) = net.disable_upload {
        opts.disable_upload = disabled;
    }
    if let Some(disabled) = net.disable_trackers {
        opts.disable_trackers = disabled;
    }
    if let Some(interval) = net.tracker_interval() {
        opts.force_tracker_interval = interval;
    }
}

/// Set the listener mode and outgoing TCP switch for `transport`. A session
/// started without a listener stays without one; only outgoing TCP changes.
pub(crate) fn apply_peer_transport(opts: &mut SessionOptions, transport: crate::PeerTransport) {
    if let Some(listen) = opts.listen.as_mut() {
        listen.mode = transport.listener_mode();
    }
    opts.connect.get_or_insert_with(Default::default).enable_tcp = transport.tcp_enabled();
}

/// The transport the startup options ask for, as far as they say.
fn startup_peer_transport(opts: &SessionOptions) -> Option<crate::PeerTransport> {
    opts.listen
        .as_ref()
        .map(|l| crate::PeerTransport::from_listener_mode(l.mode))
}

/// uTP runs over UDP, and the SOCKS5 and HTTP CONNECT proxies only carry TCP.
/// With a proxy set, uTP would leak the real address, so it is turned off:
/// the listener drops to TCP only. Returns true when something changed.
fn disable_utp_for_proxy(opts: &mut SessionOptions) -> bool {
    match opts.listen.as_mut() {
        Some(listen) if listen.mode.utp_enabled() => {
            listen.mode = crate::ListenerMode::TcpOnly;
            true
        }
        _ => false,
    }
}

/// What a start did with the network settings saved from the web UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedNetworkStatus {
    /// The saved values are what this process runs with.
    Applied,
    /// `--ignore-saved-network` was given; the startup flags were used.
    Ignored,
    /// The peer listener could not start with the saved values, so it was
    /// started with the startup flags instead.
    FellBack,
}

/// The startup flags a saved value replaces, as `flag: old -> new` lines for
/// the startup log. Values equal to the startup ones are not listed.
fn network_overrides(opts: &SessionOptions, net: &NetworkSettings) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(listen) = opts.listen.as_ref() {
        if let Some(ip) = net.listen_ip.filter(|ip| *ip != listen.listen_addr.ip()) {
            out.push(format!("--listen-ip: {} -> {ip}", listen.listen_addr.ip()));
        }
        if let Some(port) = net.listen_port.filter(|p| *p != listen.listen_addr.port()) {
            out.push(format!(
                "--listen-port: {} -> {port}",
                listen.listen_addr.port()
            ));
        }
        if let Some(upnp) = net
            .upnp_port_forward
            .filter(|u| *u != listen.enable_upnp_port_forwarding)
        {
            out.push(format!(
                "--disable-upnp-port-forward: upnp {}",
                on_off(upnp)
            ));
        }
        if let Some(port) = net
            .announce_port
            .filter(|p| *p != 0 && Some(*p) != listen.announce_port)
        {
            let old = listen
                .announce_port
                .map_or_else(|| "unset".to_owned(), |p| p.to_string());
            out.push(format!("--announce-port: {old} -> {port}"));
        }
    }
    if let Some(dht) = net.dht_enabled.filter(|d| *d == opts.disable_dht) {
        out.push(format!("--disable-dht: dht {}", on_off(dht)));
    }
    if let Some(lsd) = net
        .lsd_enabled
        .filter(|l| *l == opts.disable_local_service_discovery)
    {
        out.push(format!("--disable-lsd: lsd {}", on_off(lsd)));
    }
    if let Some(mode) = net.encryption.filter(|m| *m != opts.encryption) {
        out.push(format!("--encryption: {} -> {mode}", opts.encryption));
    }
    if let (Some(old), Some(new)) = (startup_peer_transport(opts), net.peer_transport)
        && old != new
    {
        out.push(format!("--peer-transport: {old} -> {new}"));
    }
    if let Some(anonymous) = net.anonymous_mode.filter(|a| *a != opts.anonymous_mode) {
        out.push(format!("--anonymous-mode: {}", on_off(anonymous)));
    }
    if let Some(disabled) = net.disable_upload.filter(|d| *d != opts.disable_upload) {
        out.push(format!("--disable-upload: {}", on_off(disabled)));
    }
    if let Some(disabled) = net.disable_trackers.filter(|d| *d != opts.disable_trackers) {
        out.push(format!("--disable-trackers: {}", on_off(disabled)));
    }
    if let Some(interval) = net
        .tracker_interval()
        .filter(|i| *i != opts.force_tracker_interval)
    {
        out.push(format!(
            "--tracker-refresh-interval: {:?} -> {interval:?}",
            opts.force_tracker_interval
        ));
    }
    out
}

fn on_off(v: bool) -> &'static str {
    if v { "on" } else { "off" }
}

impl Session {
    /// Create a new session with default options.
    /// The passed in folder will be used as a default unless overridden per torrent.
    /// It will run a DHT server/client, a TCP listener and .
    #[inline(never)]
    pub fn new(default_output_folder: PathBuf) -> BoxFuture<'static, anyhow::Result<Arc<Self>>> {
        Self::new_with_opts(default_output_folder, SessionOptions::default())
    }

    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation_token
    }

    pub fn get_peer_limit(&self) -> usize {
        self.peer_limit_atomic
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_peer_limit(&self, limit: usize) {
        self.peer_limit_atomic
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn get_concurrent_init_limit(&self) -> usize {
        self.concurrent_init_limit_atomic
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Resize the concurrent init/recheck gate. Growing adds permits now;
    /// shrinking takes permits as running checks release them.
    pub fn set_concurrent_init_limit(&self, limit: usize) {
        let old = self
            .concurrent_init_limit_atomic
            .swap(limit, std::sync::atomic::Ordering::Relaxed);
        if limit > old {
            self.concurrent_initialize_semaphore
                .add_permits(limit - old);
        } else if limit < old {
            let sem = self.concurrent_initialize_semaphore.clone();
            let shrink = u32::try_from(old - limit).unwrap_or(u32::MAX);
            tokio::spawn(async move {
                if let Ok(p) = sem.acquire_many(shrink).await {
                    p.forget();
                }
            });
        }
    }

    /// Create a new session with options.
    #[inline(never)]
    pub fn new_with_opts(
        default_output_folder: PathBuf,
        mut opts: SessionOptions,
    ) -> BoxFuture<'static, anyhow::Result<Arc<Self>>> {
        async move {
            let peer_id = opts
                .peer_id
                .unwrap_or_else(|| generate_azereus_style(*b"rQ", crate_version!()));
            let token = opts.cancellation_token.take().unwrap_or_default();
            let persist_interval = opts.persist_interval.unwrap_or(PERSIST_INTERVAL);
            let defer_restore = opts.defer_restore;

            async fn persistence_factory(
                opts: &SessionOptions,
                spawner: BlockingSpawner,
            ) -> anyhow::Result<(
                Option<Arc<dyn SessionPersistenceStore>>,
                Arc<dyn BitVFactory>,
            )> {
                macro_rules! make_result {
                    ($store:expr) => {
                        if opts.fastresume {
                            Ok((Some($store.clone()), $store))
                        } else {
                            Ok((Some($store), Arc::new(NonPersistentBitVFactory {})))
                        }
                    };
                }

                match &opts.persistence {
                    Some(SessionPersistenceConfig::Json { folder }) => {
                        let folder = match folder.as_ref() {
                            Some(f) => f.clone(),
                            None => SessionPersistenceConfig::default_json_persistence_folder()?,
                        };

                        let s = Arc::new(
                            JsonSessionPersistenceStore::new(folder, spawner)
                                .await
                                .context("error initializing JsonSessionPersistenceStore")?,
                        );

                        make_result!(s)
                    }
                    #[cfg(feature = "postgres")]
                    Some(SessionPersistenceConfig::Postgres { connection_string }) => {
                        use crate::session_persistence::postgres::PostgresSessionStorage;
                        let p = Arc::new(PostgresSessionStorage::new(connection_string).await?);
                        make_result!(p)
                    }
                    None => Ok((None, Arc::new(NonPersistentBitVFactory {}))),
                }
            }

            const DEFAULT_BLOCKING_THREADS_IF_NOT_SET: usize = 8;
            let spawner = BlockingSpawner::new(
                opts.runtime_worker_threads
                    .unwrap_or(DEFAULT_BLOCKING_THREADS_IF_NOT_SET),
            );

            let (persistence, bitv_factory) = persistence_factory(&opts, spawner.clone())
                .await
                .context("error initializing session persistence store")?;

            let mut resolved_output_folder = default_output_folder;
            let mut resolved_completed_folder = opts.completed_folder.clone();
            let mut max_active_downloads = 0;
            let mut max_active_seeds = 0;
            let mut min_free_disk_space = scheduler::DEFAULT_MIN_FREE_DISK_SPACE;
            let mut use_part_files = false;
            let mut seed_limits = crate::session::ShareLimits::default();
            let mut persisted_proxy: Option<String> = None;
            let mut pending_network: Option<NetworkSettings> = None;
            let mut saved_advanced = AdvancedSettings::default();
            let mut saved_bind: Option<crate::session_persistence::BindSettings> = None;
            let mut restored_on_complete = OnCompleteHook::default();
            let mut restored_acme_ip_cert = crate::session_persistence::AcmeIpCertSettings::default();
            let mut incomplete_folder: Option<PathBuf> = None;
            let mut auto_tmm_default = false;
            let mut restored_bans: HashSet<IpAddr> = HashSet::new();
            let mut restored_downloads = DownloadsSettings::default();
            if let Some(p) = persistence.as_ref() {
                match p.load_session_settings().await {
                    Ok(settings) => {
                        if let Some(output_folder) = settings.output_folder {
                            resolved_output_folder = output_folder;
                        }
                        if let Some(limits) = settings.seed_limits {
                            seed_limits = limits;
                        }
                        if resolved_completed_folder.is_none() {
                            resolved_completed_folder = settings.completed_folder;
                        }
                        max_active_downloads = encode_limit(settings.max_active_downloads);
                        max_active_seeds = encode_limit(settings.max_active_seeds);
                        if let Some(bytes) = settings.min_free_disk_space {
                            min_free_disk_space = bytes;
                        }
                        use_part_files = settings.part_files.unwrap_or(false);
                        persisted_proxy = settings.proxy_url;
                        pending_network = settings.network;
                        saved_advanced = settings.advanced.unwrap_or_default().sanitized();
                        saved_bind = settings.bind;
                        if let Some(hook) = settings.on_complete {
                            restored_on_complete = hook;
                        }
                        if let Some(acme) = settings.acme_ip_cert {
                            restored_acme_ip_cert = acme;
                        }
                        incomplete_folder = settings.incomplete_folder;
                        auto_tmm_default = settings.auto_tmm_default.unwrap_or(false);
                        restored_bans = settings
                            .banned_peers
                            .iter()
                            .map(|ip| ip.to_canonical())
                            .collect();
                        if let Some(d) = settings.downloads {
                            restored_downloads = d.sanitized();
                        }
                    }
                    Err(e) => warn!("error loading session settings from persistence: {e:#}"),
                }
            }

            // Network settings saved from the web UI win over the startup
            // options. They exist to change what the next start does. The CLI
            // listener options are kept so a saved value that cannot bind falls
            // back to them instead of stopping the daemon.
            let mut cli_listen = opts.listen.clone();
            let mut saved_network_status = None;
            if let Some(net) = pending_network.as_ref() {
                if opts.ignore_saved_network {
                    warn!(
                        "ignoring saved network settings (--ignore-saved-network); using the startup flags"
                    );
                    saved_network_status = Some(SavedNetworkStatus::Ignored);
                } else {
                    for change in network_overrides(&opts, net) {
                        info!("saved network setting overrides the startup flag: {change}");
                    }
                    apply_network_settings(&mut opts, net);
                    saved_network_status = Some(SavedNetworkStatus::Applied);
                }
            }

            let startup_has_proxy = opts
                .connect
                .as_ref()
                .is_some_and(|c| c.proxy_url.is_some())
                || persisted_proxy.is_some();
            if startup_has_proxy
                && let Some(cli) = cli_listen.as_mut()
                && cli.mode.utp_enabled()
            {
                cli.mode = crate::ListenerMode::TcpOnly;
            }
            if startup_has_proxy && disable_utp_for_proxy(&mut opts) {
                warn!(
                    "uTP disabled: a proxy is configured and it only carries TCP; \
                     peer connections use TCP through the proxy"
                );
            }

            if opts.disable_upload {
                warn!("uploading disabled");
            }

            // The listener token is a child of the session token, but it is only
            // cancelled after torrents have been paused. Cancelling it here would
            // drop the uTP socket (and kill its dispatcher) while task_listener is
            // still in accept(), which logs "error accepting uTP: dispatcher dead".
            let listener_token = token.child_token();

            // A binding set at runtime wins over --bind-device, like the other
            // saved network values.
            let mut bind_address = None;
            let mut bind_explicit = false;
            if let Some(bind) = saved_bind.filter(|_| !opts.ignore_saved_network) {
                if bind.device != opts.bind_device_name {
                    info!(
                        "saved network interface overrides the startup flag: --bind-device: {:?} -> {:?}",
                        opts.bind_device_name, bind.device
                    );
                }
                opts.bind_device_name = bind.device;
                bind_explicit = true;
                bind_address = bind.address;
                if let (Some(ip), Some(listen)) = (bind_address, opts.listen.as_mut()) {
                    listen.listen_addr.set_ip(ip);
                }
            }
            let bind_device = rebind::make_bind_device(opts.bind_device_name.as_deref())?;
            // The first generation of network services. A rebind or the kill
            // switch cancels these and starts a new one.
            let net_services_token = token.child_token();
            let net_listener_token = listener_token.child_token();
            let mut started_listen_opts = None;
            let span_id = opts.root_span.as_ref().and_then(|s| s.id());
            let listen_result = match opts.listen.take() {
                None => None,
                Some(listen_opts) => {
                    let started = listen_opts
                        .clone()
                        .start(span_id.clone(), net_listener_token.clone(), bind_device.as_ref())
                        .await;
                    match (started, cli_listen) {
                        (Ok(listener), _) => {
                            started_listen_opts = Some(listen_opts);
                            Some(listener)
                        }
                        (Err(e), Some(cli))
                            if saved_network_status == Some(SavedNetworkStatus::Applied) =>
                        {
                            warn!(
                                "could not start the peer listener with the saved network settings ({e:#}); \
                                 falling back to the startup flags ({}). Fix or reset the saved values in \
                                 the web UI, or start with --ignore-saved-network",
                                cli.listen_addr
                            );
                            saved_network_status = Some(SavedNetworkStatus::FellBack);
                            started_listen_opts = Some(cli.clone());
                            Some(
                                cli.start(span_id, net_listener_token.clone(), bind_device.as_ref())
                                    .await
                                    .context("error starting listeners")?,
                            )
                        }
                        (Err(e), _) => return Err(e.context("error starting listeners")),
                    }
                }
            };

            let has_proxy = opts.connect.as_ref().and_then(|s| s.proxy_url.as_ref()).is_some();

            let dht_spec = if opts.disable_dht || has_proxy {
                if has_proxy && !opts.disable_dht {
                    warn!("DHT disabled: SOCKS proxy configured (DHT uses UDP which cannot be proxied)");
                }
                None
            } else {
                let mut pdht_config = opts.dht_config.take().unwrap_or_default();
                let persist_dht = !opts.disable_dht_persistence && {
                    let session_folder = match &opts.persistence {
                        Some(SessionPersistenceConfig::Json { folder }) => folder.as_deref(),
                        _ => None,
                    };
                    match resolve_dht_persistence_filename(
                        pdht_config.config_filename.take(),
                        dht::PersistentDht::default_persistence_filename,
                        session_folder,
                    ) {
                        Some(f) => {
                            pdht_config.config_filename = Some(f);
                            true
                        }
                        None => false,
                    }
                };
                Some(if persist_dht {
                    rebind::DhtSpec::Persistent(pdht_config)
                } else {
                    rebind::DhtSpec::Plain {
                        bootstrap_addrs: opts.dht_bootstrap_addrs.clone(),
                    }
                })
            };
            let dht = match dht_spec.as_ref() {
                Some(spec) => {
                    Some(rebind::start_dht(spec, &net_services_token, bind_device.as_ref()).await?)
                }
                None => None,
            };
            let peer_opts = opts
                .connect
                .as_ref()
                .and_then(|p| p.peer_opts)
                .unwrap_or_default();
            // Timeouts saved from the Advanced tab win over the startup options.
            let peer_opts = {
                let saved = |v: Option<u64>| v.map(Duration::from_secs);
                PeerConnectionOptions {
                    connect_timeout: saved(saved_advanced.connect_timeout_secs)
                        .or(peer_opts.connect_timeout),
                    read_write_timeout: saved(saved_advanced.read_write_timeout_secs)
                        .or(peer_opts.read_write_timeout),
                    keep_alive_interval: saved(saved_advanced.keep_alive_secs)
                        .or(peer_opts.keep_alive_interval),
                }
            };
            let fastresume_validation_denom = saved_advanced
                .fastresume_validation_denom
                .and_then(|v| u32::try_from(v).ok())
                .or(opts.fastresume_validation_denom);


            // A proxy saved in the session outlives a restart. An explicit
            // option still wins, so tests and one-shot starts are unchanged.
            let proxy_url = opts
                .connect
                .as_ref()
                .and_then(|s| s.proxy_url.clone())
                .or(persisted_proxy);
            let proxy_config = match proxy_url.as_deref() {
                Some(pu) => {
                    let parsed = ProxyConfig::parse(pu).context("error parsing proxy url")?;
                    info!(proxy = %parsed.redacted(), "outgoing proxy configured");
                    Some(parsed)
                }
                None => None,
            };

            let reqwest_client = rebind::build_http_client(
                proxy_url.as_deref(),
                opts.bind_device_name.as_deref(),
                bind_address,
            )?;

            let stream_connector = Arc::new(
                StreamConnector::new(StreamConnectorArgs {
                    enable_tcp: opts.connect.as_ref().map(|c| c.enable_tcp).unwrap_or(true),
                    proxy_config: proxy_config.clone(),
                    utp_socket: listen_result.as_ref().and_then(|l| l.utp_socket.clone()),
                    bind_device: bind_device.clone(),
                    ipv4_only: opts.ipv4_only,
                })
                .await
                .context("error creating stream connector")?,
            );
            stream_connector.mse().set_mode(opts.encryption);
            stream_connector
                .anonymous()
                .set_enabled(opts.anonymous_mode);
            if opts.anonymous_mode && !stream_connector.has_proxy() {
                warn!("anonymous mode is on but no proxy is set: outgoing peer connections will be refused");
            }

            crate::safe_fetch::set_allowlist(opts.fetch_allowlist.clone());
            let blocklist = if let Some(blocklist_url) = opts.blocklist_url {
                info!(url = blocklist_url, "loading p2p blocklist");
                let bl = IpRanges::load_from_url(&blocklist_url)
                    .await
                    .with_context(|| format!("error reading blocklist from {blocklist_url}"))?;
                info!(len = bl.len(), "loaded blocklist");
                bl
            } else {
                IpRanges::default()
            };

            let allowlist = if let Some(allowlist_url) = opts.allowlist_url {
                info!(url = allowlist_url, "loading p2p allowlist");
                let al = IpRanges::load_from_url(&allowlist_url)
                    .await
                    .with_context(|| format!("error reading allowlist from {allowlist_url}"))?;
                info!(len = al.len(), "loaded allowlist");
                Some(al)
            } else {
                None
            };

            let udp_tracker_client = if has_proxy {
                warn!("UDP trackers disabled: SOCKS proxy configured");
                None
            } else {
                Some(
                    UdpTrackerClient::new(net_services_token.clone(), bind_device.as_ref())
                        .await
                        .context("error creating UDP tracker client")?,
                )
            };

            let category_manager = if let Some(p) = persistence.as_ref() {
                match p.load_categories().await {
                    Ok(cats) => CategoryManager::from_categories(cats),
                    Err(e) => {
                        warn!("error loading categories from persistence: {e:#}");
                        CategoryManager::new()
                    }
                }
            } else {
                CategoryManager::new()
            };

            let tag_manager = if let Some(p) = persistence.as_ref() {
                match p.load_tags().await {
                    Ok(tags) => TagManager::from_tags(tags),
                    Err(e) => {
                        warn!("error loading tags from persistence: {e:#}");
                        TagManager::new()
                    }
                }
            } else {
                TagManager::new()
            };

            let lsd = {
                if opts.disable_local_service_discovery || has_proxy {
                    if has_proxy && !opts.disable_local_service_discovery {
                        warn!("Local service discovery disabled: SOCKS proxy configured (LSD uses multicast which cannot be proxied)");
                    }
                    None
                } else {
                    rebind::start_lsd(&net_services_token, bind_device.as_ref()).await
                }
            };

            let resolved_peer_limit = opts.peer_limit.unwrap_or(200);
            let resolved_concurrent_init_limit = saved_advanced
                .concurrent_recheck_limit
                .and_then(|v| usize::try_from(v).ok())
                .or(opts.concurrent_init_limit)
                .unwrap_or(crate::session_persistence::DEFAULT_CONCURRENT_RECHECK_LIMIT);
            let recheck_throttle = Arc::new(crate::file_ops::ReadThrottle::default());
            recheck_throttle.set_mibps(saved_advanced.recheck_read_mibps.or(opts.recheck_read_mibps));

            // Keep the port actually bound, so a restart announces the same one.
            if let (Some(lo), Some(l)) = (started_listen_opts.as_mut(), listen_result.as_ref()) {
                lo.listen_addr.set_port(l.addr.port());
            }
            let net_spec = rebind::NetSpec {
                dht: dht_spec,
                lsd: !(opts.disable_local_service_discovery || has_proxy),
                udp_trackers: !has_proxy,
                listen: started_listen_opts,
            };
            let net = rebind::NetBinding::new(
                net_spec,
                opts.bind_device_name.clone(),
                bind_address,
                net_services_token.clone(),
                net_listener_token.clone(),
            );
            net.set_explicit(bind_explicit);

            let session = Arc::new(Self {
                persistence,
                persistence_deletes: tokio_util::task::TaskTracker::new(),
                restore_done: tokio::sync::watch::channel(true).0,
                restore_complete: std::sync::atomic::AtomicBool::new(false),
                #[cfg(test)]
                restore_gate: opts.restore_gate.clone(),
                #[cfg(test)]
                restore_step_gate: opts.restore_step_gate.clone(),
                #[cfg(test)]
                schedulers_started: std::sync::atomic::AtomicBool::new(false),
                bitv_factory,
                peer_id,
                net,
                dht: ArcSwapOption::new(dht),
                peer_connect_timeout_secs: AtomicU64::new(
                    peer_opts.connect_timeout.map(|d| d.as_secs()).unwrap_or(0),
                ),
                peer_read_write_timeout_secs: AtomicU64::new(
                    peer_opts.read_write_timeout.map(|d| d.as_secs()).unwrap_or(0),
                ),
                peer_keep_alive_secs: AtomicU64::new(
                    peer_opts.keep_alive_interval.map(|d| d.as_secs()).unwrap_or(0),
                ),
                peer_opts,
                upload_slots: AtomicUsize::new(Self::advanced_usize(
                    saved_advanced.upload_slots,
                    crate::session_persistence::DEFAULT_UPLOAD_SLOTS,
                )),
                magnet_resolution_timeout_secs: AtomicU64::new(
                    saved_advanced
                        .magnet_resolution_timeout_secs
                        .unwrap_or(crate::session_persistence::DEFAULT_MAGNET_RESOLUTION_TIMEOUT_SECS),
                ),
                max_concurrent_handshakes: Self::advanced_usize(
                    saved_advanced.max_concurrent_handshakes,
                    crate::session_persistence::DEFAULT_MAX_CONCURRENT_HANDSHAKES,
                ),
                saved_advanced: parking_lot::RwLock::new(saved_advanced),
                startup_advanced: saved_advanced,
                spawner: spawner.clone(),
                output_folder: RwLock::new(resolved_output_folder),
                #[cfg(test)]
                force_copy_fallback: Default::default(),
                next_id: AtomicUsize::new(0),
                db: RwLock::new(Default::default()),
                _cancellation_token_drop_guard: token.clone().drop_guard(),
                cancellation_token: token,
                listener_cancellation_token: listener_token,
                announce_port: AnnouncePort::new(
                    listen_result
                        .as_ref()
                        .and_then(|l| l.announce_port)
                        .and_then(NonZeroU16::new),
                ),
                listen_addr: parking_lot::RwLock::new(listen_result.as_ref().map(|l| l.addr)),
                upnp_port_forward: listen_result
                    .as_ref()
                    .is_some_and(|l| l.enable_upnp_port_forwarding),
                default_storage_factory: opts.default_storage_factory,
                reqwest_client: parking_lot::RwLock::new(reqwest_client),
                connector: stream_connector,
                root_span: opts.root_span,
                stats: Arc::new(SessionStats::new()),
                concurrent_initialize_semaphore: Arc::new(tokio::sync::Semaphore::new(
                    resolved_concurrent_init_limit,
                )),
                udp_tracker_client: parking_lot::RwLock::new(udp_tracker_client),
                ratelimits: Limits::new(opts.ratelimits),
                mixed_mode: crate::limits::MixedModeLimits::new(opts.mixed_mode),
                peer_limit_atomic: AtomicUsize::new(resolved_peer_limit),
                concurrent_init_limit_atomic: AtomicUsize::new(resolved_concurrent_init_limit),
                recheck_throttle,
                ipv4_only: opts.ipv4_only,
                trackers: opts.trackers,
                tracker_policy: tokio::sync::watch::Sender::new(tracker_comms::TrackerPolicy {
                    disabled: opts.disable_trackers,
                    interval: opts.force_tracker_interval,
                }),
                #[cfg(all(feature = "http-api", feature = "upnp-serve-adapter"))]
                upnp_server: Default::default(),
                peer_limit: opts.peer_limit.or(Some(200)),

                upload_disabled: Arc::new(opts.disable_upload.into()),
                blocklist: parking_lot::RwLock::new(blocklist),
                ip_filter_text: parking_lot::RwLock::new(String::new()),
                proxy_url: parking_lot::RwLock::new(proxy_url),
                pending_network: parking_lot::RwLock::new(pending_network),
                saved_network_status,
                allowlist,
                banned_peers: RwLock::new(restored_bans),
                lsd: parking_lot::RwLock::new(lsd),
                fastresume_validation_denom,
                category_manager,
                tag_manager,
                completed_folder: RwLock::new(resolved_completed_folder),
                incomplete_folder: RwLock::new(incomplete_folder),
                auto_tmm_default: std::sync::atomic::AtomicBool::new(auto_tmm_default),
                on_complete: RwLock::new(restored_on_complete),
                acme_ip_cert: RwLock::new(restored_acme_ip_cert),
                max_active_downloads: AtomicUsize::new(max_active_downloads),
                max_active_seeds: AtomicUsize::new(max_active_seeds),
                min_free_disk_space: std::sync::atomic::AtomicU64::new(min_free_disk_space),
                free_space_provider: RwLock::new(None),
                use_part_files: std::sync::atomic::AtomicBool::new(use_part_files),
                seed_limits: RwLock::new(seed_limits),
                alt_speed: Default::default(),
                downloads_opts: RwLock::new(restored_downloads),
                watch_cancels: Default::default(),
            });

            if let Some(listen) = listen_result {
                session.spawn_listen_tasks(
                    listen,
                    bind_device.clone(),
                    &net_listener_token,
                    &net_services_token,
                );
            }
            session.start_bind_watch();

            session.start_speed_estimator_updater();
            session.spawn_alt_speed_scheduler();

            if defer_restore {
                // The caller wants the API up before the (slow) restore ends.
                // Adds from the API are refused until it ends (see `add_torrent`).
                session.restore_done.send_replace(false);
                let guard = RestoreGuard {
                    session: session.clone(),
                    persist_interval,
                };
                session.spawn(
                    debug_span!(parent: session.rs(), "restore_persisted"),
                    "restore_persisted",
                    async move {
                        // The guard finishes the startup even if the restore
                        // errors, panics or is cancelled: what did come back
                        // should still be managed.
                        let guard = guard;
                        let res = guard.session.restore_persisted_torrents().await;
                        if let Err(e) = &res {
                            error!(
                                "restoring the saved torrents failed: {e:#}. The session carries on WITHOUT the torrents not yet restored, and accepts adds: a torrent added now may duplicate a saved one. Restart to retry."
                            );
                        }
                        res
                    },
                );
            } else {
                session.restore_persisted_torrents().await?;
                session.start_policy_schedulers(persist_interval);
            }

            Ok(session)
        }
        .boxed()
    }

    /// Add back every torrent saved by the persistence store. Slow on a large
    /// library on a spinning disk: each torrent opens its files.
    async fn restore_persisted_torrents(self: &Arc<Self>) -> anyhow::Result<()> {
        let session = self;
        let mut complete = true;
        #[cfg(test)]
        if let Some(gate) = &session.restore_gate {
            gate.acquire().await?.forget();
        }
        if let Some(persistence) = session.persistence.as_ref() {
            info!("will use {persistence:?} for session persistence");

            let mut ps = persistence.stream_all().await?;
            let mut added_all = false;
            let mut futs = FuturesUnordered::new();

            while !added_all || !futs.is_empty() {
                // NOTE: this closure exists purely to workaround rustfmt screwing up when inlining it.
                let add_torrent_span = |info_hash: &Id20| -> tracing::Span {
                    debug_span!(parent: session.rs(), "add_torrent", info_hash=?info_hash)
                };
                tokio::select! {
                    Some(res) = futs.next(), if !futs.is_empty() => {
                        if let Err(e) = res {
                            complete = false;
                            error!("error adding torrent to session: {e:#}");
                        }
                    }
                    st = ps.next(), if !added_all => {
                        match st {
                            Some(st) => {
                                // One bad record must not stop the others coming back.
                                let (id, st) = match st {
                                    Ok(v) => v,
                                    Err(e) => {
                                        complete = false;
                                        error!("error reading a saved torrent, skipping it: {e:#}");
                                        continue;
                                    }
                                };
                                let span = add_torrent_span(st.info_hash());
                                let restored = st.restored_state();
                                let (add_torrent, mut opts) = match st.into_add_torrent() {
                                    Ok(v) => v,
                                    Err(e) => {
                                        complete = false;
                                        error!(id, "error restoring a saved torrent, skipping it: {e:#}");
                                        continue;
                                    }
                                };
                                opts.preferred_id = Some(id);
                                // The saved state goes in with the add, so the
                                // torrent is never visible (or saved) without it.
                                let fut =
                                    session.add_torrent_impl(add_torrent, Some(opts), Some(restored));
                                #[cfg(test)]
                                let fut = async move {
                                    if let Some(gate) = &session.restore_step_gate {
                                        gate.acquire().await?.forget();
                                    }
                                    fut.await
                                };
                                futs.push(fut.instrument(span));
                            },
                            None => added_all = true
                        };
                    }
                };
            }
        }
        self.restore_complete.store(complete, Ordering::Release);
        Ok(())
    }

    #[cfg(feature = "http-api")]
    pub(crate) fn restore_complete(&self) -> bool {
        self.restore_complete.load(Ordering::Acquire)
    }

    /// Start the schedulers that must not see a half-restored session: a
    /// restored torrent has its policy flags applied only after it is added.
    fn start_policy_schedulers(self: &Arc<Self>, persist_interval: Duration) {
        #[cfg(test)]
        self.schedulers_started
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.spawn_policy_scheduler();
        self.spawn_persist_scheduler(persist_interval);
    }

    /// True while the saved torrents are still being added back. Only ever
    /// true with [`SessionOptions::defer_restore`].
    pub fn is_restoring(&self) -> bool {
        !*self.restore_done.borrow()
    }

    /// Resolves to `true` once the saved torrents are all back (at once
    /// without [`SessionOptions::defer_restore`]), or to `false` if the
    /// session is cancelled before that.
    pub async fn wait_restored(&self) -> bool {
        let mut rx = self.restore_done.subscribe();
        tokio::select! {
            biased;
            _ = self.cancellation_token.cancelled() => false,
            res = rx.wait_for(|done| *done) => res.is_ok(),
        }
    }

    pub fn get_dht(&self) -> Option<Dht> {
        self.dht.load_full()
    }

    fn live_secs(secs: u64) -> Option<Duration> {
        if secs == 0 {
            None
        } else {
            Some(Duration::from_secs(secs))
        }
    }

    /// Session-wide peer connection timeouts, including live overrides.
    pub fn peer_opts(&self) -> PeerConnectionOptions {
        PeerConnectionOptions {
            connect_timeout: Self::live_secs(
                self.peer_connect_timeout_secs.load(Ordering::Relaxed),
            ),
            read_write_timeout: Self::live_secs(
                self.peer_read_write_timeout_secs.load(Ordering::Relaxed),
            ),
            keep_alive_interval: Self::live_secs(self.peer_keep_alive_secs.load(Ordering::Relaxed)),
        }
    }

    /// Replace the session-wide peer connection timeouts. `None` clears a timeout.
    /// Torrents added afterwards pick these up; running torrents keep theirs.
    pub fn set_peer_opts(&self, opts: PeerConnectionOptions) {
        let secs = |d: Option<Duration>| d.map(|d| d.as_secs()).unwrap_or(0);
        self.peer_connect_timeout_secs
            .store(secs(opts.connect_timeout), Ordering::Relaxed);
        self.peer_read_write_timeout_secs
            .store(secs(opts.read_write_timeout), Ordering::Relaxed);
        self.peer_keep_alive_secs
            .store(secs(opts.keep_alive_interval), Ordering::Relaxed);
    }

    fn advanced_usize(value: Option<u64>, default: usize) -> usize {
        value
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(default)
    }

    /// Upload slots each newly started torrent gets.
    pub fn upload_slots(&self) -> usize {
        self.upload_slots.load(Ordering::Relaxed)
    }

    /// Session default for resolving a magnet link, in seconds.
    pub fn magnet_resolution_timeout_secs(&self) -> u64 {
        self.magnet_resolution_timeout_secs.load(Ordering::Relaxed)
    }

    /// Incoming handshakes allowed at once, as of this start.
    pub fn max_concurrent_handshakes(&self) -> usize {
        self.max_concurrent_handshakes
    }

    /// The Advanced knobs as saved. Absent fields are at their default.
    pub fn saved_advanced(&self) -> AdvancedSettings {
        *self.saved_advanced.read()
    }

    /// The saved Advanced knobs as they were when this process started. The
    /// restart knobs in here are the ones running.
    pub fn startup_advanced(&self) -> AdvancedSettings {
        self.startup_advanced
    }

    /// Replace the Advanced knobs. The live ones (timeouts, upload slots,
    /// magnet timeout) apply to what starts next; the restart ones are only
    /// recorded. Call [`Self::persist_session_settings`] to keep them. The
    /// caller has already checked every value against its bounds.
    pub fn set_advanced(&self, settings: AdvancedSettings) {
        let secs = |v: Option<u64>| v.map(Duration::from_secs);
        self.set_peer_opts(PeerConnectionOptions {
            connect_timeout: secs(settings.connect_timeout_secs),
            read_write_timeout: secs(settings.read_write_timeout_secs),
            keep_alive_interval: secs(settings.keep_alive_secs),
        });
        self.upload_slots.store(
            Self::advanced_usize(
                settings.upload_slots,
                crate::session_persistence::DEFAULT_UPLOAD_SLOTS,
            ),
            Ordering::Relaxed,
        );
        if let Some(limit) = settings
            .concurrent_recheck_limit
            .and_then(|v| usize::try_from(v).ok())
        {
            self.set_concurrent_init_limit(limit);
        }
        self.recheck_throttle.set_mibps(settings.recheck_read_mibps);
        self.magnet_resolution_timeout_secs.store(
            settings
                .magnet_resolution_timeout_secs
                .unwrap_or(crate::session_persistence::DEFAULT_MAGNET_RESOLUTION_TIMEOUT_SECS),
            Ordering::Relaxed,
        );
        *self.saved_advanced.write() = settings;
    }

    pub(super) fn merge_peer_opts(
        &self,
        other: Option<PeerConnectionOptions>,
    ) -> PeerConnectionOptions {
        let base = self.peer_opts();
        let other = match other {
            Some(o) => o,
            None => return base,
        };
        PeerConnectionOptions {
            connect_timeout: other.connect_timeout.or(base.connect_timeout),
            read_write_timeout: other.read_write_timeout.or(base.read_write_timeout),
            keep_alive_interval: other.keep_alive_interval.or(base.keep_alive_interval),
        }
    }

    /// Redacted proxy URL (`user:***@host`) or none. Never the password.
    pub fn proxy_url_redacted(&self) -> Option<String> {
        let guard = self.proxy_url.read();
        let raw = guard.as_deref()?;
        ProxyConfig::parse(raw).ok().map(|p| p.redacted())
    }

    /// Replace the outgoing proxy. `None` clears it. The stored URL is not logged.
    pub fn set_proxy_url(&self, url: Option<String>) -> anyhow::Result<Option<String>> {
        let redacted = match url.as_deref() {
            Some(raw) => {
                let parsed = ProxyConfig::parse(raw)?;
                self.connector.set_proxy(Some(parsed.clone()));
                Some(parsed.redacted())
            }
            None => {
                self.connector.set_proxy(None);
                None
            }
        };
        *self.proxy_url.write() = url;
        Ok(redacted)
    }

    pub fn ip_filter_text(&self) -> String {
        self.ip_filter_text.read().clone()
    }

    /// Replace the live IP filter. Over-cap and invalid lines are refused.
    pub fn set_ip_filter(&self, text: &str) -> Result<(), crate::ip_ranges::IpFilterError> {
        let ranges = crate::ip_ranges::parse_ip_filter(text)?;
        *self.blocklist.write() = ranges;
        *self.ip_filter_text.write() = text.to_owned();
        Ok(())
    }

    pub fn spawn(
        &self,
        span: tracing::Span,
        name: impl Into<Cow<'static, str>>,
        fut: impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    ) {
        spawn_with_cancel(span, name, self.cancellation_token.clone(), fut);
    }

    pub(crate) fn rs(&self) -> Option<tracing::Id> {
        self.root_span.as_ref().and_then(|s| s.id())
    }

    /// Stop the session and all managed tasks.
    pub async fn stop(&self) {
        let torrents = self
            .db
            .read()
            .torrents
            .values()
            .cloned()
            .collect::<Vec<_>>();
        info!(
            torrents = torrents.len(),
            "stopping session, saving torrent state"
        );
        // Let deletes still flushing reach disk, so a deleted torrent isn't
        // brought back on the next start.
        self.persistence_deletes.close();
        self.persistence_deletes.wait().await;
        // Save before pausing, so the record keeps each torrent's running state and
        // this run's upload total. Pausing then only moves the total into the base.
        self.persist_all().await;
        info!("torrent state saved, pausing torrents");
        for torrent in torrents {
            if let Err(e) = torrent.pause() {
                debug!("error pausing torrent: {e:#}");
            }
        }
        // Torrents (and their bitfield flushers) are paused above. Only now
        // stop the listeners: this drops the uTP socket after the accept loop
        // observes cancellation, instead of the other way around.
        self.listener_cancellation_token.cancel();
        self.cancellation_token.cancel();
        // this sucks, but hopefully will be enough
        tokio::time::sleep(Duration::from_secs(1)).await;
        info!("session stopped");
    }

    /// Run a callback given the currently managed torrents.
    pub fn with_torrents<R>(
        &self,
        callback: impl Fn(&mut dyn Iterator<Item = (TorrentId, &ManagedTorrentHandle)>) -> R,
    ) -> R {
        callback(&mut self.db.read().torrents.iter().map(|(id, t)| (*id, t)))
    }

    /// Add a torrent to the session.
    #[inline(never)]
    pub fn add_torrent<'a>(
        self: &'a Arc<Self>,
        add: AddTorrent<'a>,
        opts: Option<AddTorrentOptions>,
    ) -> BoxFuture<'a, anyhow::Result<AddTorrentResponse>> {
        self.add_torrent_impl(add, opts, None)
    }

    /// [`Self::add_torrent`], with the saved state of a torrent being restored.
    fn add_torrent_impl<'a>(
        self: &'a Arc<Self>,
        add: AddTorrent<'a>,
        opts: Option<AddTorrentOptions>,
        restored: Option<RestoredState>,
    ) -> BoxFuture<'a, anyhow::Result<AddTorrentResponse>> {
        async move {
            let mut opts = opts.unwrap_or_default();
            // While saved torrents are still coming back, an add could duplicate
            // one that is not restored yet.
            if self.is_restoring() && restored.is_none() && !opts.list_only {
                return Err(SessionRestoring.into());
            }
            let add_res = match add {
                AddTorrent::Url(magnet)
                    if helpers::has_url_scheme(&magnet, "magnet:")
                        || (magnet.len() == 40
                            && magnet.bytes().all(|b| b.is_ascii_hexdigit())) =>
                {
                    let magnet = librtbit_core::magnet::Magnet::parse(&magnet)
                        .context("provided path is not a valid magnet URL")?;
                    let info_hash = magnet
                        .as_id20()
                        .context("magnet link didn't contain a BTv1 infohash")?;
                    if let Some(so) = magnet.get_select_only() {
                        // Only overwrite opts.only_files if user didn't specify
                        if opts.only_files.is_none() {
                            opts.only_files = Some(so);
                        }
                    }

                    InternalAddResult {
                        info_hash,
                        trackers: magnet
                            .trackers
                            .into_iter()
                            .filter_map(|t| url::Url::parse(&t).ok())
                            .collect(),
                        tracker_tiers: std::collections::HashMap::new(),
                        metadata: None,
                        name: magnet.name,
                        web_seed_urls: Vec::new(),
                    }
                }
                other => {
                    let torrent = match other {
                        AddTorrent::Url(url)
                            if helpers::has_url_scheme(&url, "http://")
                                || helpers::has_url_scheme(&url, "https://")
                                || helpers::has_url_scheme(&url, "file://") =>
                        {
                            helpers::torrent_from_url(&self.http_client(), &url).await?
                        }
                        AddTorrent::Url(url) => {
                            bail!(
                                "unsupported URL {url:?}. Supporting magnet:, http:, https:, and file://"
                            )
                        }
                        AddTorrent::TorrentFileBytes(bytes) => {
                            torrent_from_bytes(bytes).context("error decoding torrent")?
                        }
                    };

                    let mut trackers = torrent
                        .meta
                        .iter_announce()
                        .unique()
                        .filter_map(|tracker| match std::str::from_utf8(tracker.as_ref()) {
                            Ok(url) => Some(url.to_owned()),
                            Err(_) => {
                                warn!("cannot parse tracker url as utf-8, ignoring");
                                None
                            }
                        })
                        .collect::<Vec<_>>();
                    let tracker_tiers = torrent.meta.announce_list.iter().enumerate().fold(
                        std::collections::HashMap::new(),
                        |mut tiers, (tier, urls)| {
                            for url in urls {
                                if let Ok(url) = std::str::from_utf8(url.as_ref()) {
                                    tiers
                                        .entry(url.to_owned())
                                        .or_insert(u32::try_from(tier).unwrap_or(u32::MAX));
                                }
                            }
                            tiers
                        },
                    );
                    if let Some(custom_trackers) = opts.trackers.clone() {
                        trackers.extend(custom_trackers);
                    }

                    let web_seed_urls: Vec<String> = torrent
                        .meta
                        .url_list
                        .iter()
                        .flat_map(|ul| ul.iter())
                        .filter_map(|url| std::str::from_utf8(url.as_ref()).ok())
                        .map(|s| s.to_owned())
                        .collect();

                    InternalAddResult {
                        info_hash: torrent.meta.info_hash,
                        metadata: Some(TorrentMetadata::new(
                            torrent.meta.info.data.validate()?,
                            torrent.torrent_bytes,
                            torrent.meta.info.raw_bytes.0,
                        )?),
                        trackers: trackers
                            .iter()
                            .filter_map(|t| url::Url::parse(t).ok())
                            .collect(),
                        tracker_tiers,
                        name: None,
                        web_seed_urls,
                    }
                }
            };

            let to_top = opts.preferred_id.is_none() && !opts.list_only && self.add_to_top_of_queue();
            let res = self.add_torrent_internal(add_res, opts, restored).await?;
            if to_top && let AddTorrentResponse::Added(id, _) = &res {
                self.move_in_queue(&[*id], QueueMove::Top).await;
            }
            Ok(res)
        }
        .instrument(debug_span!(parent: self.rs(), "add_torrent"))
        .boxed()
    }

    fn get_default_subfolder_for_torrent(
        &self,
        info: &ValidatedTorrentMetaV1Info<ByteBufOwned>,
        magnet_name: Option<&str>,
    ) -> anyhow::Result<Option<PathBuf>> {
        if info.info().files.is_none() {
            return Ok(None);
        }

        let files = info
            .iter_file_details()
            .map(|fd| Ok((fd.filename.to_pathbuf(), fd.len)))
            .collect::<anyhow::Result<Vec<(PathBuf, u64)>>>()?;

        fn check_valid(pb: &Path) -> anyhow::Result<()> {
            if pb.components().any(|x| !matches!(x, Component::Normal(_))) {
                bail!("path traversal in torrent name detected")
            }
            Ok(())
        }

        if let Some(name) = info.name()
            && !name.is_empty()
        {
            let pb = PathBuf::from(name.as_ref());
            check_valid(&pb)?;
            return Ok(Some(pb));
        };
        if let Some(name) = magnet_name {
            let pb = PathBuf::from(name);
            check_valid(&pb)?;
            return Ok(Some(pb));
        }
        // Let the subfolder name be the longest filename
        let longest = files
            .iter()
            .max_by_key(|(_, l)| l)
            .unwrap()
            .0
            .file_stem()
            .context("can't determine longest filename")?;
        Ok::<_, anyhow::Error>(Some(PathBuf::from(longest)))
    }

    async fn add_torrent_internal(
        self: &Arc<Self>,
        add_res: InternalAddResult,
        mut opts: AddTorrentOptions,
        restored: Option<RestoredState>,
    ) -> anyhow::Result<AddTorrentResponse> {
        let InternalAddResult {
            info_hash,
            metadata,
            trackers,
            tracker_tiers,
            name,
            web_seed_urls,
        } = add_res;
        self.tag_manager
            .create(&crate::tag::normalize_tags(&opts.tags));

        let private = metadata.as_ref().is_some_and(|m| m.info.info().private);
        // New public torrents get the auto-tracker list. Restored torrents keep
        // the trackers they were saved with.
        let restoring = opts.preferred_id.is_some();
        let mut trackers = trackers;
        if !private && !restoring {
            for t in self.auto_trackers() {
                if let Ok(url) = url::Url::parse(&t)
                    && !trackers.contains(&url)
                {
                    trackers.push(url);
                }
            }
        }

        // Created ahead of the ManagedTorrent so magnet-resolution announces
        // are recorded too; moved into ManagedTorrentShared below.
        let tracker_status = Arc::new(tracker_comms::TrackerStatusRegistry::default());
        for t in &trackers {
            tracker_status.ensure_with_tier(
                t.as_str(),
                tracker_tiers.get(t.as_str()).copied().unwrap_or(0),
            );
        }

        let make_peer_rx = || {
            self.make_peer_rx(
                info_hash,
                trackers.clone(),
                !opts.paused && !opts.list_only,
                opts.force_tracker_interval,
                opts.initial_peers.clone().unwrap_or_default(),
                private,
                Some(tracker_status.clone()),
            )
        };

        let mut seen_peers = Vec::new();

        // A torrent restored from its saved metadata already has its record:
        // there is nothing to store. A magnet fallback has to save what it
        // resolved.
        let is_restore = restored.is_some();
        let already_saved = is_restore && metadata.is_some();

        let (metadata, peer_rx) = {
            match metadata {
                Some(metadata) => {
                    let mut peer_rx = None;
                    if !opts.paused && !opts.list_only {
                        peer_rx = make_peer_rx();
                    }
                    (metadata, peer_rx)
                }
                None => {
                    let peer_rx = make_peer_rx().context(
                        "no known way to resolve peers (no DHT, no trackers, no initial_peers)",
                    )?;

                    let timeout_secs = opts
                        .magnet_resolution_timeout_secs
                        .unwrap_or_else(|| self.magnet_resolution_timeout_secs());

                    let resolve_fut =
                        self.resolve_magnet(info_hash, peer_rx, &trackers, opts.peer_opts);

                    let resolved_magnet = if timeout_secs == 0 {
                        resolve_fut.await?
                    } else {
                        tokio::time::timeout(Duration::from_secs(timeout_secs), resolve_fut)
                            .await
                            .context(format!(
                                "magnet metadata resolution timed out after {timeout_secs}s"
                            ))??
                    };

                    // Add back seen_peers into the peer stream, as we consumed some peers
                    // while resolving the magnet.
                    seen_peers = resolved_magnet.seen_peers.clone();
                    let peer_rx = Some(
                        merge_streams(
                            resolved_magnet.peer_rx,
                            futures::stream::iter(resolved_magnet.seen_peers),
                        )
                        .boxed(),
                    );
                    (resolved_magnet.metadata, peer_rx)
                }
            }
        };

        trace!("Torrent metadata: {:#?}", &metadata.info.info());

        let explicit_selection = opts.only_files.is_some() || opts.only_files_regex.is_some();
        let mut only_files = compute_only_files(
            &metadata.info,
            opts.only_files,
            opts.only_files_regex,
            opts.list_only,
        )?;
        if !explicit_selection && !restoring {
            let patterns = self.excluded_file_names();
            if !patterns.is_empty() {
                let keep: Vec<usize> = metadata
                    .info
                    .iter_file_details()
                    .enumerate()
                    .filter(|(_, fd)| {
                        !downloads_opts::path_is_excluded(&fd.filename.to_pathbuf(), &patterns)
                    })
                    .map(|(idx, _)| idx)
                    .collect();
                let total = metadata.info.iter_file_lengths().count();
                if keep.is_empty() {
                    warn!("every file matches an excluded file name pattern; selecting all");
                } else if keep.len() < total {
                    only_files = Some(keep);
                }
            }
        }
        let file_count = metadata.info.iter_file_lengths().count();
        let mut file_priority_levels = opts
            .file_priority_levels
            .take()
            .unwrap_or_else(|| vec![1; file_count]);
        if file_priority_levels.len() != file_count {
            file_priority_levels.resize(file_count, 1);
        }
        if let Some(only_files) = &only_files {
            for (idx, priority) in file_priority_levels.iter_mut().enumerate() {
                if !only_files.contains(&idx) {
                    *priority = 0;
                }
            }
        }

        let defaults_placed = opts.output_folder.is_none()
            && opts.sub_folder.is_none()
            && opts.output_folder_root.is_none();
        let default_output_folder =
            expand_folder_template(&self.output_folder.read().clone(), opts.category.as_deref());
        let category_save_path = opts
            .category
            .as_deref()
            .and_then(|name| self.category_manager.get(name))
            .and_then(|cat| cat.save_path)
            .map(|p| expand_folder_template(&p, opts.category.as_deref()));
        let root_from_name = opts.output_folder_root_from_name && opts.output_folder.is_some();
        let mut output_folder_root = opts
            .output_folder_root
            .as_ref()
            .map(|root| expand_folder_template(&PathBuf::from(root), opts.category.as_deref()));
        let output_folder = match (
            opts.output_folder,
            opts.sub_folder,
            output_folder_root.as_ref(),
        ) {
            (None, None, None) => {
                let base = category_save_path.unwrap_or(default_output_folder);
                base.join(
                    self.get_default_subfolder_for_torrent(&metadata.info, name.as_deref())?
                        .unwrap_or_default(),
                )
            }
            (Some(o), None, None) => {
                expand_folder_template(&PathBuf::from(o), opts.category.as_deref())
            }
            (None, Some(s), None) => default_output_folder.join(expand_folder_template(
                &PathBuf::from(s),
                opts.category.as_deref(),
            )),
            (None, None, Some(root)) => root.join(
                self.get_default_subfolder_for_torrent(&metadata.info, name.as_deref())?
                    .unwrap_or_default(),
            ),
            _ => {
                bail!("output_folder, output_folder_root, and sub_folder are mutually exclusive")
            }
        };
        if root_from_name
            && let Some(name) =
                self.get_default_subfolder_for_torrent(&metadata.info, name.as_deref())?
            && output_folder.ends_with(&name)
        {
            output_folder_root = output_folder
                .ancestors()
                .nth(name.components().count())
                .map(Path::to_path_buf);
        }

        // Incomplete-download directory: an explicit one wins; otherwise, for
        // a torrent placed by the defaults, the category's, then the
        // session's. Data already at the save path stays there.
        let download_root = opts
            .download_path
            .as_deref()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                if !defaults_placed {
                    return None;
                }
                opts.category
                    .as_deref()
                    .and_then(|name| self.category_manager.get(name))
                    .and_then(|cat| cat.download_path)
                    .or_else(|| self.incomplete_folder())
            })
            .map(|p| expand_folder_template(&p, opts.category.as_deref()));
        let mut output_folder = output_folder;
        let mut pending_save_path = None;
        let download_path = download_root.clone();
        if let Some(root) = download_root {
            let has_data = metadata
                .file_infos
                .iter()
                .any(|fi| !fi.attrs.padding && output_folder.join(&fi.relative_filename).exists());
            if !has_data {
                let sub = self
                    .get_default_subfolder_for_torrent(&metadata.info, name.as_deref())?
                    .unwrap_or_default();
                let staged = root.join(sub);
                if staged != output_folder {
                    pending_save_path = Some(std::mem::replace(&mut output_folder, staged));
                }
            }
        }

        if opts.list_only {
            return Ok(AddTorrentResponse::ListOnly(ListOnlyResponse {
                info_hash,
                info: metadata.info,
                only_files,
                output_folder,
                seen_peers,
                torrent_bytes: metadata.torrent_bytes,
            }));
        }

        let storage_factory = opts
            .storage_factory
            .take()
            .or_else(|| self.default_storage_factory.as_ref().map(|f| f.clone_box()))
            .unwrap_or_else(|| FilesystemStorageFactory::default().boxed());

        let id = if let Some(id) = opts.preferred_id {
            id
        } else if let Some(p) = self.persistence.as_ref() {
            p.next_id().await?
        } else {
            self.next_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        };

        let _permit = self.spawner.semaphore().acquire_owned().await?;

        let (managed_torrent, metadata) = {
            let mut g = self.db.write();
            // Check for duplicate by ID or info_hash using the index
            let existing = g.torrents.get(&id).map(|t| (id, t.clone())).or_else(|| {
                g.get_by_info_hash(info_hash)
                    .map(|(eid, t)| (eid, t.clone()))
            });
            if let Some((id, handle)) = existing {
                return Ok(AddTorrentResponse::AlreadyManaged(id, handle));
            }

            let span = debug_span!(parent: self.rs(), "torrent", id);
            let peer_opts = self.merge_peer_opts(opts.peer_opts);
            let metadata = Arc::new(apply_file_renames(metadata, &opts.file_renames));
            let minfo = Arc::new(ManagedTorrentShared {
                id,
                span,
                info_hash,
                trackers: RwLock::new(trackers.into_iter().collect()),
                spawner: self.spawner.clone(),
                peer_id: self.peer_id,
                storage_factory,
                options: ManagedTorrentOptions {
                    force_tracker_interval: opts.force_tracker_interval,
                    peer_connect_timeout: peer_opts.connect_timeout,
                    peer_read_write_timeout: peer_opts.read_write_timeout,
                    allow_overwrite: opts.overwrite,
                    output_folder: output_folder.clone(),
                    output_folder_root,
                    initial_peers: opts.initial_peers.clone().unwrap_or_default(),
                    peer_limit: opts.peer_limit.or(self.peer_limit),
                    part_files: opts.part_files.unwrap_or_else(|| {
                        self.use_part_files
                            .load(std::sync::atomic::Ordering::Relaxed)
                    }),
                    upload_disabled: self.upload_disabled.clone(),
                },
                connector: self.connector.clone(),
                session: Arc::downgrade(self),
                magnet_name: name,
                web_seed_urls: web_seed_urls.into(),
                category: RwLock::new(opts.category.clone()),
                tags: RwLock::new(crate::tag::normalize_tags(&opts.tags)),
                ratelimit_override: RwLock::new(opts.ratelimits),
                name_override: RwLock::new(None),
                comment_override: RwLock::new(None),
                auto_management: std::sync::atomic::AtomicBool::new(
                    opts.auto_tmm.unwrap_or_else(|| self.auto_tmm_default()),
                ),
                super_seeding: std::sync::atomic::AtomicBool::new(false),
                output_folder_override: RwLock::new(output_folder),
                download_path: RwLock::new(download_path),
                pending_save_path: RwLock::new(pending_save_path),
                move_progress: parking_lot::Mutex::new(None),
                move_error: parking_lot::Mutex::new(None),
                tracker_status,
                added_on: opts.added_on.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                }),
                completion_on: std::sync::atomic::AtomicU64::new(
                    opts.completion_on.unwrap_or_default(),
                ),
                cancellation_token: parking_lot::Mutex::new(self.cancellation_token.child_token()),
                share_limits: RwLock::new(ShareLimits::default()),
                upload_activity: parking_lot::Mutex::new((0, 0)),
                queued: std::sync::atomic::AtomicBool::new(false),
                queue_position: std::sync::atomic::AtomicI64::new(id as i64),
                force_start: std::sync::atomic::AtomicBool::new(false),
                sequential_download: std::sync::atomic::AtomicBool::new(opts.sequential_download),
                first_last_piece_priority: std::sync::atomic::AtomicBool::new(
                    opts.first_last_piece_priority,
                ),
                held_for_disk: std::sync::atomic::AtomicBool::new(false),
                share_paused: std::sync::atomic::AtomicBool::new(false),
                uploaded_bytes_base: std::sync::atomic::AtomicU64::new(0),
                uploaded_bytes_at_load: std::sync::atomic::AtomicU64::new(0),
                session_fetched_bytes_base: std::sync::atomic::AtomicU64::new(0),
            });
            // Before the torrent is published: nothing may see or save it with
            // default flags, limits or totals.
            if let Some(restored) = restored {
                restored.apply(&minfo);
            }

            let initializing = Arc::new(TorrentStateInitializing::new(
                minfo.clone(),
                metadata.clone(),
                only_files.clone(),
                file_priority_levels.clone(),
                self.spawner
                    .block_in_place(|| minfo.storage_factory.create_and_init(&minfo, &metadata))?,
                false,
            ));
            if opts.skip_hash_check {
                initializing
                    .skip_check
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let handle = Arc::new(ManagedTorrent {
                locked: RwLock::new(ManagedTorrentLocked {
                    paused: opts.paused,
                    state: ManagedTorrentState::Initializing(initializing),
                    only_files,
                    file_priority_levels,
                }),
                state_change_notify: Notify::new(),
                shared: minfo,
                metadata: ArcSwapOption::new(Some(metadata.clone())),
            });

            g.add_torrent(handle.clone(), id);
            (handle, metadata)
        };

        if !already_saved
            && let Some(p) = self.persistence.as_ref()
            && let Err(e) = p.store(id, &managed_torrent).await
        {
            self.db.write().remove_torrent(&id);
            return Err(e);
        }

        let _e = managed_torrent.shared.span.clone().entered();

        if opts.paused && opts.defer_initial_check {
            managed_torrent.defer_initial_check();
        } else {
            managed_torrent
                .start(peer_rx, opts.paused)
                .context("error starting torrent")?;
        }

        if let Some(name) = metadata.info.name() {
            info!(?name, "added torrent");
        }

        // Track completion time for compatibility APIs; the same watcher also
        // moves completed files when a completed folder is configured.
        self.spawn_completion_watcher(id, managed_torrent.clone());
        // A restored torrent was added in an earlier run.
        if !is_restore {
            self.spawn_event_hook(TorrentEvent::ADDED, &managed_torrent, |h| &h.on_added);
        }

        Ok(AddTorrentResponse::Added(id, managed_torrent))
    }

    pub fn get(&self, id: TorrentIdOrHash) -> Option<ManagedTorrentHandle> {
        let db = self.db.read();
        match id {
            TorrentIdOrHash::Id(id) => db.torrents.get(&id).cloned(),
            TorrentIdOrHash::Hash(info_hash) => {
                db.get_by_info_hash(info_hash).map(|(_, v)| v.clone())
            }
        }
    }

    pub async fn delete(&self, id: TorrentIdOrHash, delete_files: bool) -> anyhow::Result<()> {
        let id = match id {
            TorrentIdOrHash::Id(id) => id,
            TorrentIdOrHash::Hash(h) => self
                .db
                .read()
                .get_by_info_hash(h)
                .map(|(id, _)| id)
                .context("no such torrent in db")?,
        };
        let removed = {
            // Checked and removed under one lock, which `begin_move` also takes.
            let mut db = self.db.write();
            if let Some(handle) = db.torrents.get(&id) {
                ensure_not_moving(handle)?;
            }
            db.remove_torrent(&id)
                .with_context(|| format!("torrent with id {id} did not exist"))?
        };

        self.spawn_event_hook(TorrentEvent::REMOVED, &removed, |h| &h.on_removed);

        // Cancel the per-torrent token to stop any running init/check tasks.
        // This must happen before pause() so initializing torrents are promptly cancelled.
        removed.shared.cancel_token();

        if let Err(e) = removed.pause() {
            debug!("error pausing torrent before deletion: {e:#}")
        }

        let metadata = removed
            .metadata
            .load_full()
            .context("torrent metadata was not loaded")?;

        let storage = removed
            .with_state_mut(|s| match s.take() {
                ManagedTorrentState::Initializing(p) => p.files.take().ok(),
                ManagedTorrentState::Paused(p) => Some(p.files),
                ManagedTorrentState::Live(l) => l
                    .pause()
                    // inspect_err not available in 1.75
                    .map_err(|e| {
                        warn!(?id, "error pausing torrent: {e:#}");
                        e
                    })
                    .ok()
                    .map(|p| p.files),
                _ => None,
            })
            .map(Ok)
            .unwrap_or_else(|| {
                removed
                    .shared
                    .storage_factory
                    .create(removed.shared(), &metadata)
            });

        // Removing the record ends in a flush with two fsyncs, which on a busy
        // disk can take seconds, and queues behind every other flush in flight.
        // The torrent is already out of the session, so don't make the caller
        // wait for the disk (WI-5341). `stop` waits for these tasks.
        if let Some(p) = self.persistence.clone() {
            let span = debug_span!(parent: self.rs(), "persistence_delete", id);
            self.persistence_deletes.spawn(
                async move {
                    if let Err(e) = p.delete(id).await {
                        error!(
                            ?id,
                            "error deleting torrent from persistence database: {e:#}"
                        );
                    } else {
                        debug!(?id, "deleted torrent from persistence database")
                    }
                }
                .instrument(span),
            );
        }

        match (storage, delete_files) {
            (Err(e), true) => return Err(e).context("torrent deleted, but could not delete files"),
            (Ok(storage), true) => {
                debug!("will delete files");
                remove_files_and_dirs(&metadata.file_infos, &storage);
                if removed.output_folder() != *self.output_folder.read()
                    && let Err(e) = storage.remove_directory_if_empty(Path::new(""))
                {
                    warn!(
                        ?id,
                        "error removing {:?}: {e:#}",
                        removed.shared().options.output_folder
                    )
                }
            }
            (_, false) => {
                debug!("not deleting files")
            }
        };

        info!(id, "deleted torrent");
        Ok(())
    }

    /// Save every torrent's state to the persistence store. Upload totals and share
    /// limits are current on disk afterwards.
    pub async fn persist_all(&self) {
        let torrents = self.with_torrents(|it| it.map(|(_, h)| h.clone()).collect::<Vec<_>>());
        for torrent in &torrents {
            self.try_update_persistence_metadata(torrent).await;
        }
        // A fresh session has no torrent metadata to trigger a persistence
        // flush. Still write the session database during graceful shutdown so
        // an empty, healthy state is durable and observable.
        if torrents.is_empty()
            && let Some(persistence) = self.persistence.as_ref()
            && let Ok(settings) = persistence.load_session_settings().await
            && let Err(error) = persistence.store_session_settings(&settings).await
        {
            warn!(?error, "error flushing empty session database");
        }
    }

    /// Save every torrent's state on a timer, so upload totals reach disk even if
    /// the process is killed without a clean stop.
    fn spawn_persist_scheduler(self: &Arc<Self>, interval: Duration) {
        if self.persistence.is_none() {
            return;
        }
        let weak = Arc::downgrade(self);
        self.spawn(
            debug_span!(parent: self.rs(), "persist_scheduler"),
            "persist_scheduler",
            async move {
                loop {
                    tokio::time::sleep(interval).await;
                    let session = match weak.upgrade() {
                        Some(s) => s,
                        None => return Ok(()),
                    };
                    session.persist_all().await;
                }
            },
        );
    }

    /// Whether this very handle is still a torrent of the session.
    fn contains(db: &SessionDatabase, handle: &ManagedTorrentHandle) -> bool {
        db.torrents
            .get(&handle.id())
            .is_some_and(|h| Arc::ptr_eq(h, handle))
    }

    pub(crate) async fn try_update_persistence_metadata(&self, handle: &ManagedTorrentHandle) {
        // A deleted torrent must not be written back.
        if !Self::contains(&self.db.read(), handle) {
            return;
        }
        if let Some(p) = self.persistence.as_ref()
            && let Err(e) = p.update_metadata(handle.id(), handle).await
        {
            warn!(storage=?p, error=?e, "error updating metadata")
        }
    }

    pub async fn pause(&self, handle: &ManagedTorrentHandle) -> anyhow::Result<()> {
        // Before anything is changed: a moving torrent keeps its queue flags.
        ensure_not_moving(handle)?;
        // A user pause takes the torrent out of the queue and off the disk guard's
        // hands; it stays paused until the user resumes it.
        PolicyFlags::default().store(handle.shared());
        handle
            .shared()
            .force_start
            .store(false, std::sync::atomic::Ordering::Relaxed);
        handle.pause()?;
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    pub async fn unpause(self: &Arc<Self>, handle: &ManagedTorrentHandle) -> anyhow::Result<()> {
        ensure_not_moving(handle)?;
        if handle
            .shared()
            .share_paused
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            // A user resuming past a share limit restarts the inactivity clock,
            // so the inactive-seeding limit doesn't trip again on the next pass.
            *handle.shared().upload_activity.lock() = (0, 0);
        }
        PolicyFlags::default().store(handle.shared());
        let peer_rx = self.make_peer_rx_managed_torrent(handle, true);
        handle.start(peer_rx, false)?;
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    /// Relocate a torrent's files under `new_root`. A live torrent is paused
    /// for the move (so no writes race it) and resumed afterwards; the new
    /// location is persisted.
    ///
    /// On one filesystem the files are renamed. Across filesystems they are
    /// copied, checked by size, the storage is re-opened at the new root and
    /// only then are the sources deleted, so no recheck is needed. Progress
    /// shows in the stats as `moving` while the move runs, and a failure as
    /// `move_error` until the next move.
    pub async fn set_location(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        new_root: PathBuf,
    ) -> anyhow::Result<()> {
        if handle.output_folder() == new_root {
            return Ok(());
        }
        let guard = self.begin_move(handle, &new_root)?;
        let session = self.clone();
        let moved = handle.clone();
        move_result(self.spawn_move(handle.id(), async move {
            session.run_move(&moved, new_root, guard).await
        }))
        .await
    }

    /// A move the user asked for. It turns automatic torrent management off,
    /// so a later category change doesn't move the torrent again. While an
    /// unfinished torrent waits in its download path only the save path is
    /// retargeted; otherwise the data moves now to `new_root`, and any
    /// pending completion move is dropped.
    ///
    /// Returns once the move has started when it has to copy across
    /// filesystems, else when the move is done. Either way the move runs in
    /// its own task, so dropping this future doesn't stop it.
    pub async fn move_torrent(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        new_root: PathBuf,
    ) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering::Relaxed;

        if handle.shared().move_progress.lock().is_some() {
            bail!("the torrent's storage is already being moved");
        }
        let waiting = handle.shared().pending_save_path.read().is_some();
        if waiting && !handle.stats().finished {
            *handle.shared().move_error.lock() = None;
            handle.shared().auto_management.store(false, Relaxed);
            return self.set_save_path(handle, new_root).await;
        }

        let current = handle.output_folder();
        if current == new_root {
            handle.shared().auto_management.store(false, Relaxed);
            *handle.shared().move_error.lock() = None;
            *handle.shared().pending_save_path.write() = None;
            self.try_update_persistence_metadata(handle).await;
            return Ok(());
        }

        let guard = self.begin_move(handle, &new_root)?;
        let was_auto = handle.shared().auto_management.swap(false, Relaxed);
        let background = self.forces_copy() || !same_filesystem(&current, &new_root);
        let session = self.clone();
        let handle = handle.clone();
        let id = handle.id();
        let finish = async move {
            let result = session.run_move(&handle, new_root, guard).await;
            match &result {
                Ok(()) => {
                    *handle.shared().pending_save_path.write() = None;
                }
                Err(_) => handle.shared().auto_management.store(was_auto, Relaxed),
            }
            session.try_update_persistence_metadata(&handle).await;
            result
        };
        let done = self.spawn_move(id, finish);
        if background {
            return Ok(());
        }
        move_result(done).await
    }

    /// Claim the torrent for one storage move.
    fn begin_move(
        &self,
        handle: &ManagedTorrentHandle,
        new_root: &Path,
    ) -> anyhow::Result<MoveGuard> {
        let total_bytes = handle
            .with_metadata(|m| m.info.lengths().total_length())
            .unwrap_or_default();
        // Held until the claim is made, so `delete` can't slip in between.
        let db = self.db.read();
        if !Self::contains(&db, handle) {
            bail!("the torrent is no longer in the session");
        }
        let mut progress = handle.shared().move_progress.lock();
        if progress.is_some() {
            bail!("the torrent's storage is already being moved");
        }
        *progress = Some(crate::torrent_state::stats::MoveProgress {
            destination: new_root.to_owned(),
            total_bytes,
            moved_bytes: 0,
        });
        *handle.shared().move_error.lock() = None;
        Ok(MoveGuard(handle.clone()))
    }

    /// Run a claimed move in a task of its own. A caller that goes away (a
    /// dropped HTTP request) must not stop a move half way: nothing would roll
    /// it back. The receiver gets the result.
    fn spawn_move(
        &self,
        id: TorrentId,
        work: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) -> oneshot::Receiver<anyhow::Result<()>> {
        let (tx, rx) = oneshot::channel();
        self.spawn(
            debug_span!(parent: self.rs(), "move_storage", id),
            "move_storage",
            async move {
                let result = work.await;
                if let Err(e) = &result {
                    error!(id, "error moving torrent storage: {e:#}");
                }
                // Nobody may be waiting.
                let _ = tx.send(result);
                Ok(())
            },
        );
        rx
    }

    /// The move itself, once [`Self::begin_move`] has claimed the torrent.
    async fn run_move(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        new_root: PathBuf,
        _guard: MoveGuard,
    ) -> anyhow::Result<()> {
        let was_live = handle.live().is_some();
        let result = async {
            if was_live {
                handle.pause()?;
            }
            // Anything but a stopped, checked torrent may still write to the
            // files: a running check goes live by itself when it ends.
            if !handle.with_state(|s| matches!(s, ManagedTorrentState::Paused(_))) {
                bail!("the torrent can only move once it has been checked and stopped");
            }
            self.relocate_stopped(handle, new_root).await
        }
        .await;
        if was_live {
            let peer_rx = self.make_peer_rx_managed_torrent(handle, true);
            if let Err(error) = handle.start(peer_rx, false) {
                warn!(?error, "error resuming torrent after moving its files");
            }
        }
        match &result {
            Ok(()) => self.try_update_persistence_metadata(handle).await,
            Err(e) => *handle.shared().move_error.lock() = Some(format!("{e:#}")),
        }
        result
    }

    /// Tests only: act as if every move crossed filesystems.
    fn forces_copy(&self) -> bool {
        #[cfg(test)]
        return self
            .force_copy_fallback
            .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        false
    }

    /// Move a stopped torrent's files to `new_root`: a rename when possible,
    /// else copy, verify, re-open and delete.
    async fn relocate_stopped(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        new_root: PathBuf,
    ) -> anyhow::Result<()> {
        ensure_move_target_free(handle, &new_root).await?;
        let skip_rename = self.forces_copy();
        if !skip_rename {
            match handle.set_location(new_root.clone()) {
                Ok(()) => return Ok(()),
                Err(e) if !is_cross_device(&e) => return Err(e),
                Err(e) => debug!("rename across filesystems failed ({e:#}), copying instead"),
            }
        }
        self.copy_relocate(handle, new_root).await
    }

    async fn copy_relocate(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        dest_base: PathBuf,
    ) -> anyhow::Result<()> {
        let id = handle.id();
        let current_output = handle.output_folder();
        let metadata = handle
            .metadata
            .load_full()
            .context("torrent metadata not loaded")?;

        // Directories this move creates, outermost first, so a rollback can
        // remove them (only if empty) without touching pre-existing ones.
        let mut created_dirs: Vec<PathBuf> = Vec::new();
        create_dir_all_tracked(&dest_base, &mut created_dirs)
            .await
            .with_context(|| format!("error creating directory {dest_base:?}"))?;

        // Resolve what is actually on disk for each file: an incomplete file
        // lives under `<name>.part`. Every non-padding file is moved, selected
        // or not, since a shared piece can put data in an unselected file.
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        // `.part` files left next to a finished file of the same name. The
        // final file wins; the stale `.part` is removed with the sources.
        let mut stale_parts: Vec<PathBuf> = Vec::new();
        for fi in metadata.file_infos.iter() {
            if fi.attrs.padding {
                continue;
            }
            let full = current_output.join(&fi.relative_filename);
            let part = crate::storage::filesystem::part_path(&full);
            let src = if tokio::fs::try_exists(&full).await.unwrap_or(false) {
                if tokio::fs::try_exists(&part).await.unwrap_or(false) {
                    warn!(
                        id,
                        ?part,
                        "both a file and a stale .part exist; moving the file, dropping the .part"
                    );
                    stale_parts.push(part);
                }
                full
            } else if tokio::fs::try_exists(&part).await.unwrap_or(false) {
                part
            } else {
                debug!(id, ?full, "file is not on disk, not moving it");
                continue;
            };
            let relative = src
                .strip_prefix(&current_output)
                .context("bug: file is outside the torrent's folder")?;
            let dst = dest_base.join(relative);
            moves.push((src, dst));
        }

        // Never overwrite a file already at the destination: the copy is
        // created exclusively, so a clash fails the move and the rollback only
        // removes files this move created.
        let mut copied: Vec<PathBuf> = Vec::new();
        let copy_result: anyhow::Result<()> = async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = vec![0u8; 1 << 20];
            for (src, dst) in moves.iter() {
                if let Some(parent) = dst.parent() {
                    create_dir_all_tracked(parent, &mut created_dirs)
                        .await
                        .with_context(|| format!("error creating directory {parent:?}"))?;
                }
                let mut reader = tokio::fs::File::open(src)
                    .await
                    .with_context(|| format!("error opening {src:?}"))?;
                let mut writer = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dst)
                    .await
                    .with_context(|| format!("error creating {dst:?} (does it already exist?)"))?;
                copied.push(dst.clone());
                loop {
                    let n = reader
                        .read(&mut buf)
                        .await
                        .with_context(|| format!("error reading {src:?}"))?;
                    if n == 0 {
                        break;
                    }
                    writer
                        .write_all(&buf[..n])
                        .await
                        .with_context(|| format!("error writing {dst:?}"))?;
                    if let Some(p) = handle.shared().move_progress.lock().as_mut() {
                        p.moved_bytes += n as u64;
                    }
                }
                writer
                    .flush()
                    .await
                    .with_context(|| format!("error flushing {dst:?}"))?;
                writer
                    .sync_all()
                    .await
                    .with_context(|| format!("error syncing {dst:?}"))?;
                // Verify: the copy must be as long as its source.
                let src_len = tokio::fs::metadata(src).await?.len();
                let dst_len = tokio::fs::metadata(dst).await?.len();
                if src_len != dst_len {
                    bail!("copy of {src:?} is {dst_len} bytes, expected {src_len}");
                }
            }
            Ok(())
        }
        .await;
        let reopen_result = match copy_result {
            Ok(()) => handle.reopen_storage_at(dest_base.clone()),
            Err(e) => Err(e),
        };
        if let Err(e) = reopen_result {
            for dst in &copied {
                let _ = tokio::fs::remove_file(dst).await;
            }
            // Deepest first; remove_dir only removes empty directories.
            for dir in created_dirs.iter().rev() {
                let _ = tokio::fs::remove_dir(dir).await;
            }
            return Err(e);
        }

        // The torrent now reads from `dest_base`; drop the old copies.
        for (src, _) in moves.iter() {
            if let Err(e) = tokio::fs::remove_file(src).await {
                warn!(id, ?src, "error removing source file after copy: {e}");
            }
        }
        for part in stale_parts.iter() {
            if let Err(e) = tokio::fs::remove_file(part).await {
                warn!(id, ?part, "error removing stale .part file: {e}");
            }
        }
        // Best-effort prune of emptied source subdirectories, deepest first.
        let mut dirs: std::collections::BTreeSet<PathBuf> = Default::default();
        for fi in metadata.file_infos.iter() {
            let mut dir = fi.relative_filename.parent();
            while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                dirs.insert(d.to_owned());
                dir = d.parent();
            }
        }
        let mut dirs: Vec<_> = dirs.into_iter().collect();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for d in dirs {
            let _ = tokio::fs::remove_dir(current_output.join(d)).await;
        }
        info!(id, ?dest_base, "torrent storage copied to its new location");
        Ok(())
    }

    /// Rename files within a torrent, as `(file_id, new_relative_path)`. Like
    /// [`Self::set_location`], a live torrent is paused for the move and
    /// resumed afterwards; the renames are persisted.
    pub async fn rename_files(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        renames: &[(usize, PathBuf)],
    ) -> anyhow::Result<()> {
        self.with_writes_paused(handle, |h| h.rename_files(renames))
            .await
    }

    async fn with_writes_paused(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        op: impl FnOnce(&ManagedTorrentHandle) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        ensure_not_moving(handle)?;
        let was_live = handle.live().is_some();
        if was_live {
            handle.pause()?;
        }
        let result = op(handle);
        if was_live {
            let peer_rx = self.make_peer_rx_managed_torrent(handle, true);
            if let Err(error) = handle.start(peer_rx, false) {
                warn!(?error, "error resuming torrent after moving its files");
            }
        }
        if result.is_ok() {
            self.try_update_persistence_metadata(handle).await;
        }
        result
    }

    pub async fn force_recheck(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
    ) -> anyhow::Result<()> {
        ensure_not_moving(handle)?;
        let resume_after_check = handle.prepare_force_recheck()?;
        let peer_rx = resume_after_check
            .then(|| self.make_peer_rx_managed_torrent(handle, true))
            .flatten();
        handle.start(peer_rx, !resume_after_check)?;
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    pub async fn add_web_seeds(
        &self,
        handle: &ManagedTorrentHandle,
        urls: Vec<String>,
    ) -> anyhow::Result<()> {
        let parsed = urls
            .into_iter()
            .map(|url| {
                url::Url::parse(&url)
                    .with_context(|| format!("invalid web seed URL {url:?}"))
                    .and_then(|parsed| {
                        if matches!(parsed.scheme(), "http" | "https") {
                            Ok(url)
                        } else {
                            bail!("unsupported web seed URL scheme {:?}", parsed.scheme())
                        }
                    })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        {
            let mut seeds = handle.shared().web_seed_urls.write();
            for url in parsed {
                if !seeds.contains(&url) {
                    seeds.push(url);
                }
            }
        }
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    pub async fn remove_web_seeds(
        &self,
        handle: &ManagedTorrentHandle,
        urls: &[String],
    ) -> anyhow::Result<usize> {
        let removed = {
            let mut seeds = handle.shared().web_seed_urls.write();
            let before = seeds.len();
            seeds.retain(|url| !urls.iter().any(|candidate| candidate == url));
            before - seeds.len()
        };
        if removed > 0 {
            self.try_update_persistence_metadata(handle).await;
        }
        Ok(removed)
    }

    pub async fn edit_web_seed(
        &self,
        handle: &ManagedTorrentHandle,
        orig: &str,
        new: &str,
    ) -> anyhow::Result<()> {
        url::Url::parse(new)
            .with_context(|| format!("invalid web seed URL {new:?}"))
            .and_then(|parsed| {
                if matches!(parsed.scheme(), "http" | "https") {
                    Ok(())
                } else {
                    bail!("unsupported web seed URL scheme {:?}", parsed.scheme())
                }
            })?;
        {
            let mut seeds = handle.shared().web_seed_urls.write();
            let Some(index) = seeds.iter().position(|url| url == orig) else {
                bail!("web seed {orig:?} is not configured")
            };
            if seeds.iter().any(|url| url == new) {
                bail!("web seed {new:?} is already configured")
            }
            seeds[index] = new.to_owned();
        }
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    pub async fn add_trackers(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        trackers: Vec<String>,
    ) -> anyhow::Result<()> {
        if trackers.is_empty() {
            bail!("at least one tracker URL is required");
        }
        let trackers = trackers
            .into_iter()
            .map(|tracker| {
                let url = url::Url::parse(&tracker)
                    .with_context(|| format!("invalid tracker URL {tracker:?}"))?;
                match url.scheme() {
                    "http" | "https" | "udp" => Ok(url),
                    scheme => bail!("unsupported tracker URL scheme {scheme:?}"),
                }
            })
            .collect::<anyhow::Result<Vec<_>>>()?;

        let added = {
            let mut configured = handle.shared().trackers.write();
            let mut added = Vec::new();
            for tracker in trackers {
                handle.shared().tracker_status.ensure(tracker.as_str());
                if configured.insert(tracker.clone()) {
                    added.push(tracker);
                }
            }
            added
        };

        self.try_update_persistence_metadata(handle).await;

        if !added.is_empty()
            && matches!(
                handle.stats().state,
                crate::torrent_state::TorrentStatsState::Live
            )
            && let Some(peer_rx) = self.make_peer_rx(
                handle.info_hash(),
                added,
                true,
                handle.shared().options.force_tracker_interval,
                Vec::new(),
                handle
                    .with_metadata(|metadata| metadata.info.info().private)
                    .unwrap_or(false),
                Some(handle.shared().tracker_status.clone()),
            )
        {
            handle.add_peer_stream(peer_rx)?;
        }
        Ok(())
    }

    /// Remove tracker URLs from a torrent's configured set. Returns the number
    /// of trackers actually removed. Any in-flight announce loop for a removed
    /// tracker continues until the next re-discovery; this only changes the set
    /// used for future announces (and persists the change).
    pub async fn remove_trackers(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        trackers: &[String],
    ) -> anyhow::Result<usize> {
        // Match on parsed URL where possible so callers can pass either the
        // exact stored string or an equivalent spelling; fall back to string.
        let removed = {
            let mut configured = handle.shared().trackers.write();
            let mut removed = 0;
            for tracker in trackers {
                let Ok(url) = url::Url::parse(tracker) else {
                    continue;
                };
                if configured.remove(&url) {
                    // Dropping the status entry stops the live announce loop.
                    handle.shared().tracker_status.remove(url.as_str());
                    removed += 1;
                }
            }
            removed
        };

        if removed > 0 {
            self.try_update_persistence_metadata(handle).await;
        }
        Ok(removed)
    }

    /// Replace `orig` with `new` in the torrent's tracker list. `new` is
    /// validated before `orig` is removed, so a bad URL leaves the list as is.
    pub async fn edit_tracker(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        orig: &str,
        new: &str,
    ) -> anyhow::Result<()> {
        let new_url =
            url::Url::parse(new).with_context(|| format!("invalid tracker URL {new:?}"))?;
        if !matches!(new_url.scheme(), "http" | "https" | "udp") {
            bail!("unsupported tracker URL scheme {:?}", new_url.scheme());
        }
        if handle.shared().trackers.read().contains(&new_url) {
            bail!("tracker {new:?} is already configured");
        }
        if self
            .remove_trackers(handle, std::slice::from_ref(&orig.to_owned()))
            .await?
            == 0
        {
            bail!("tracker {orig:?} is not configured");
        }
        self.add_trackers(handle, vec![new.to_owned()]).await
    }

    pub async fn update_only_files(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        only_files: &HashSet<usize>,
    ) -> anyhow::Result<()> {
        handle.update_only_files(only_files)?;
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    /// Get the configured completed folder.
    pub fn completed_folder(&self) -> Option<PathBuf> {
        self.completed_folder.read().clone()
    }

    /// Enable writing incomplete files under a `.part` name. Applies to torrents added after the call.
    pub fn set_use_part_files(&self, enabled: bool) {
        self.use_part_files
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether new torrents write incomplete files under a `.part` name.
    pub fn use_part_files(&self) -> bool {
        self.use_part_files
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The session-wide incomplete-download folder, if any.
    pub fn incomplete_folder(&self) -> Option<PathBuf> {
        self.incomplete_folder.read().clone()
    }

    /// Set the session-wide incomplete-download folder. Applies to torrents
    /// added after the call.
    pub fn set_incomplete_folder(&self, folder: Option<PathBuf>) {
        *self.incomplete_folder.write() = folder;
    }

    /// Whether new torrents start with automatic torrent management on.
    pub fn auto_tmm_default(&self) -> bool {
        self.auto_tmm_default
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_auto_tmm_default(&self, enabled: bool) {
        self.auto_tmm_default
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Set the completed folder (move-on-complete destination).
    pub fn set_completed_folder(&self, folder: Option<PathBuf>) {
        *self.completed_folder.write() = folder;
    }

    pub async fn persist_session_settings(&self) -> anyhow::Result<()> {
        let Some(persistence) = self.persistence.as_ref() else {
            return Ok(());
        };
        // Copy before the await. The proxy URL sits behind a non-Send lock.
        let proxy_url = self.proxy_url.read().clone();
        let network = self.pending_network.read().clone();
        let advanced = Some(*self.saved_advanced.read()).filter(|a| !a.is_empty());
        let hook = self.on_complete_hook();
        let on_complete = if hook.is_enabled() { Some(hook) } else { None };
        let acme = self.acme_ip_cert_settings();
        let acme_ip_cert = if acme.enabled || acme.ip_address.is_some() || acme.email.is_some() {
            Some(acme)
        } else {
            None
        };
        let downloads = Some(self.downloads_settings()).filter(|d| !d.is_empty());
        persistence
            .store_session_settings(&SessionSettings {
                output_folder: Some(self.output_folder()),
                completed_folder: self.completed_folder(),
                max_active_downloads: self.max_active_downloads(),
                max_active_seeds: self.max_active_seeds(),
                min_free_disk_space: Some(self.min_free_disk_space().unwrap_or(0))
                    .filter(|bytes| *bytes != scheduler::DEFAULT_MIN_FREE_DISK_SPACE),
                part_files: Some(self.use_part_files()),
                seed_limits: Some(self.seed_limits()),
                proxy_url,
                network,
                advanced,
                on_complete,
                incomplete_folder: self.incomplete_folder(),
                auto_tmm_default: Some(self.auto_tmm_default()),
                banned_peers: self.banned_peers(),
                downloads,
                bind: self.saved_bind(),
                acme_ip_cert,
            })
            .await
    }

    pub fn acme_ip_cert_settings(&self) -> crate::session_persistence::AcmeIpCertSettings {
        self.acme_ip_cert.read().clone()
    }

    pub fn set_acme_ip_cert_settings(
        &self,
        settings: crate::session_persistence::AcmeIpCertSettings,
    ) {
        *self.acme_ip_cert.write() = settings;
    }

    /// The binding to save: only one set at runtime (or restored from a
    /// save), so a session that only ever used `--bind-device` keeps following
    /// the flag. An explicit "any interface" is saved too, so it overrides the
    /// flag at the next start.
    fn saved_bind(&self) -> Option<crate::session_persistence::BindSettings> {
        if !self.net.is_explicit() {
            return None;
        }
        Some(crate::session_persistence::BindSettings {
            device: self.net.device(),
            address: self.net.address(),
        })
    }

    /// Network settings saved for the next start, if any.
    pub fn pending_network(&self) -> Option<NetworkSettings> {
        self.pending_network.read().clone()
    }

    /// Forget every saved network setting, so the next start uses the
    /// startup flags. Call [`Self::persist_session_settings`] to keep it.
    pub fn clear_pending_network(&self) {
        *self.pending_network.write() = None;
    }

    /// What this start did with the saved network settings; `None` when
    /// nothing was saved at startup.
    pub fn saved_network_status(&self) -> Option<SavedNetworkStatus> {
        self.saved_network_status
    }

    /// True when session settings are written to disk or a database.
    pub fn has_persistence(&self) -> bool {
        self.persistence.is_some()
    }

    /// Merge `update` into the saved network settings. Takes effect at the
    /// next start; call [`Self::persist_session_settings`] to keep it.
    pub fn set_pending_network(&self, update: NetworkSettings) -> NetworkSettings {
        let mut guard = self.pending_network.write();
        let mut merged = guard.take().unwrap_or_default();
        if update.listen_ip.is_some() {
            merged.listen_ip = update.listen_ip;
        }
        if update.listen_port.is_some() {
            merged.listen_port = update.listen_port;
        }
        if update.dht_enabled.is_some() {
            merged.dht_enabled = update.dht_enabled;
        }
        if update.lsd_enabled.is_some() {
            merged.lsd_enabled = update.lsd_enabled;
        }
        if update.upnp_port_forward.is_some() {
            merged.upnp_port_forward = update.upnp_port_forward;
        }
        if update.announce_port.is_some() {
            merged.announce_port = update.announce_port;
        }
        if update.encryption.is_some() {
            merged.encryption = update.encryption;
        }
        if update.peer_transport.is_some() {
            merged.peer_transport = update.peer_transport;
        }
        if update.mixed_mode.is_some() {
            merged.mixed_mode = update.mixed_mode;
        }
        if update.anonymous_mode.is_some() {
            merged.anonymous_mode = update.anonymous_mode;
        }
        if update.disable_upload.is_some() {
            merged.disable_upload = update.disable_upload;
        }
        if update.disable_trackers.is_some() {
            merged.disable_trackers = update.disable_trackers;
        }
        if update.tracker_interval_secs.is_some() {
            merged.tracker_interval_secs = update.tracker_interval_secs;
        }
        if update.upnp_server_enabled.is_some() {
            merged.upnp_server_enabled = update.upnp_server_enabled;
        }
        if update.upnp_server_friendly_name.is_some() {
            merged.upnp_server_friendly_name = update.upnp_server_friendly_name;
        }
        *guard = (!merged.is_empty()).then(|| merged.clone());
        merged
    }

    /// Get the default download/output folder.
    pub fn output_folder(&self) -> PathBuf {
        self.output_folder.read().clone()
    }

    /// Set the default download/output folder.
    pub fn set_output_folder(&self, folder: PathBuf) {
        *self.output_folder.write() = folder;
    }

    /// Spawn a task that watches for a torrent to complete and moves its files
    /// to the completed folder.
    fn spawn_completion_watcher(self: &Arc<Self>, id: TorrentId, handle: ManagedTorrentHandle) {
        let session = Arc::downgrade(self);
        let handle_weak = Arc::downgrade(&handle);
        let span = handle.shared.span.clone();
        self.spawn(
            debug_span!(parent: span, "completion_watcher", id),
            format!("[{id}]completion_watcher"),
            async move {
                // Wait for the torrent to finish downloading
                if let Err(e) = handle.wait_until_initialized().await {
                    debug!(id, "torrent errored while initializing: {e:#}");
                    return Ok(());
                }
                // A torrent that is already complete when it initializes (e.g. on
                // session restore) is not a completion event for the on-complete hook.
                let already_complete = handle.stats().finished;
                if let Err(e) = handle.wait_until_completed().await {
                    debug!(id, "torrent errored while waiting for completion: {e:#}");
                    return Ok(());
                }

                let completion_on = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                handle
                    .shared()
                    .completion_on
                    .compare_exchange(
                        0,
                        completion_on,
                        std::sync::atomic::Ordering::Relaxed,
                        std::sync::atomic::Ordering::Relaxed,
                    )
                    .ok();

                if let Some(live) = handle.live() {
                    live.finalize_all_files();
                }

                let session = match session.upgrade() {
                    Some(s) => s,
                    None => return Ok(()),
                };

                let handle = match handle_weak.upgrade() {
                    Some(h) => h,
                    None => return Ok(()),
                };
                session.try_update_persistence_metadata(&handle).await;

                // Kept in its download path: move to the save path now.
                let pending = handle.shared().pending_save_path.read().clone();
                let completed_folder = if let Some(save_path) = pending {
                    info!(id, ?save_path, "torrent completed, moving from its download path");
                    match session.set_location(&handle, save_path).await {
                        Ok(()) => {
                            *handle.shared().pending_save_path.write() = None;
                            session.try_update_persistence_metadata(&handle).await;
                        }
                        Err(e) => error!(id, "error moving completed torrent to its save path: {e:#}"),
                    }
                    None
                } else {
                    session.completed_folder.read().clone()
                };
                if let Some(completed_folder) = completed_folder {
                    let category = handle.shared().category.read().clone();
                    let completed_folder =
                        expand_folder_template(&completed_folder, category.as_deref());

                    info!(id, target_folder=?completed_folder, "torrent completed, moving to completed folder");

                    if let Err(e) = session
                        .move_completed_torrent(id, &handle, completed_folder)
                        .await
                    {
                        error!(id, "error moving completed torrent: {e:#}");
                    }
                }

                let hook = session.on_complete_hook();
                if !already_complete && hook.is_complete_enabled() {
                    let mut event = TorrentEvent::from_handle(TorrentEvent::EVENT, &handle);
                    event.completed_at = Some(completion_on);
                    let client = session.http_client();
                    // Detached so a slow command or webhook never delays the torrent's own tasks.
                    session.spawn(
                        debug_span!(parent: handle.shared.span.clone(), "on_complete", id),
                        format!("[{id}]on_complete"),
                        async move {
                            on_complete::run(hook, client, event).await;
                            Ok(())
                        },
                    );
                }
                Ok(())
            },
        );
    }

    /// Run the added/removed hook picked by `pick`, detached, if configured.
    fn spawn_event_hook(
        &self,
        event: &'static str,
        handle: &ManagedTorrentHandle,
        pick: impl FnOnce(&OnCompleteHook) -> &HookAction,
    ) {
        let action = pick(&self.on_complete.read()).clone();
        if !action.is_enabled() {
            return;
        }
        let event = TorrentEvent::from_handle(event, handle);
        let client = self.http_client();
        let id = handle.id();
        self.spawn(
            debug_span!(parent: handle.shared.span.clone(), "torrent_hook", id, event = event.event),
            format!("[{id}]{}", event.event),
            async move {
                on_complete::run_action(&action, &client, &event).await;
                Ok(())
            },
        );
    }

    /// Move all files of a completed torrent from its current output folder
    /// to the target folder.
    pub(crate) async fn move_completed_torrent(
        self: &Arc<Self>,
        id: TorrentId,
        handle: &ManagedTorrentHandle,
        target_folder: PathBuf,
    ) -> anyhow::Result<()> {
        // Use the torrent's current root so a relocated torrent moves from
        // where its files actually are, not the stale add-time folder.
        let current_output = handle.output_folder();
        let category = handle.shared().category.read().clone();
        let session_output =
            expand_folder_template(&self.output_folder.read().clone(), category.as_deref());

        // Only data that was downloaded into the download folder is moved. A
        // torrent created or shared from an existing path, or added onto data
        // elsewhere, seeds in place: moving it would take the user's files away
        // (and, with no subfolder to keep, flatten them into the target root).
        if !current_output.starts_with(&session_output) {
            info!(
                id,
                ?current_output,
                ?session_output,
                category = ?category,
                "not moving completed torrent: its data is outside the download folder \
                 computed now (it was added elsewhere, or the default folder or category \
                 template changed since)"
            );
            return Ok(());
        }

        // A restart restores the persisted post-move location, so skip torrents
        // already under the target, unless the download folder is nested in it.
        let in_download_folder = current_output.starts_with(&session_output)
            && session_output.starts_with(&target_folder)
            && session_output != target_folder;
        if current_output.starts_with(&target_folder) && !in_download_folder {
            debug!(
                id,
                "torrent is already in the completed folder, skipping move"
            );
            return Ok(());
        }

        let metadata = handle
            .metadata
            .load_full()
            .context("torrent metadata not loaded")?;

        // Determine the subfolder name: if the torrent's output_folder differs from
        // the session's default output_folder, it means there's a subfolder (e.g. for
        // multi-file torrents). We want to replicate the relative structure under the
        // completed folder.
        // Checked above: `current_output` is under `session_output`.
        let relative_path = current_output
            .strip_prefix(&session_output)
            .context("torrent data is outside the download folder")?;

        let dest_base = if relative_path == Path::new("") {
            target_folder.clone()
        } else {
            target_folder.join(relative_path)
        };

        // Never move onto a file that is already at the destination (e.g. a
        // file of another torrent with the same name): a same-filesystem
        // rename would silently replace it. Refuse the whole move up front so
        // the torrent keeps its old location and nothing is touched.
        for fi in metadata.file_infos.iter() {
            if fi.attrs.padding {
                continue;
            }
            let dest = dest_base.join(&fi.relative_filename);
            let dest_part = crate::storage::filesystem::part_path(&dest);
            for candidate in [&dest, &dest_part] {
                if let Err(e) = ensure_destination_absent(candidate).await {
                    warn!(id, ?candidate, "completed-folder move refused: {e:#}");
                    return Err(e.context(format!("cannot move torrent to {dest_base:?}")));
                }
            }
        }

        // Preferred path: relocate through the torrent's own location (same
        // filesystem). This re-anchors the storage root and the effective output
        // folder (so the WebUI API reports the new save_path/content_path) and
        // persists it, so a restart keeps seeding from the moved files. A failed
        // relocation is rolled back and leaves the old location in place.
        // A `<name>.part` left next to the finished `<name>` is stale. Note
        // them before the move, and drop them in the old folder only once the
        // relocation has fully succeeded (never on failure or rollback).
        let mut same_fs_stale_parts: Vec<PathBuf> = Vec::new();
        for fi in metadata.file_infos.iter() {
            if fi.attrs.padding {
                continue;
            }
            let full = current_output.join(&fi.relative_filename);
            let part = crate::storage::filesystem::part_path(&full);
            if tokio::fs::try_exists(&full).await.unwrap_or(false)
                && tokio::fs::try_exists(&part).await.unwrap_or(false)
            {
                same_fs_stale_parts.push(part);
            }
        }
        let relocated = self.set_location(handle, dest_base.clone()).await;
        match relocated {
            Ok(()) => {
                for part in same_fs_stale_parts.iter() {
                    match tokio::fs::remove_file(part).await {
                        Ok(()) => info!(
                            id,
                            ?part,
                            "removed stale .part left next to the finished file after the move"
                        ),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => warn!(id, ?part, "error removing stale .part file: {e}"),
                    }
                }
                if current_output != session_output
                    && let Err(e) = tokio::fs::remove_dir(&current_output).await
                {
                    debug!(
                        id,
                        ?current_output,
                        "could not remove source directory (may not be empty): {e}"
                    );
                }
                info!(id, ?dest_base, "completed torrent moved successfully");
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        *self.listen_addr.read()
    }

    /// True when the session runs local service discovery (even while the
    /// kill switch holds it closed).
    pub fn lsd_enabled(&self) -> bool {
        self.net.spec.lsd
    }

    /// True when the session runs the DHT (even while the kill switch holds
    /// it closed).
    pub fn dht_enabled(&self) -> bool {
        self.net.spec.dht.is_some()
    }

    pub(crate) fn http_client(&self) -> reqwest::Client {
        self.reqwest_client.read().clone()
    }

    /// True when startup asked the router to forward the peer port.
    pub fn upnp_port_forward(&self) -> bool {
        self.upnp_port_forward
    }

    pub fn announce_port(&self) -> Option<u16> {
        self.announce_port.get().map(NonZeroU16::get)
    }

    /// Update the port advertised by trackers, DHT, and LSD.
    ///
    /// This deliberately does not rebind the peer listener.
    pub fn set_announce_port(&self, port: NonZeroU16) {
        self.announce_port.set(port);
    }

    pub fn categories(&self) -> &CategoryManager {
        &self.category_manager
    }

    pub async fn set_torrent_category(
        self: &Arc<Self>,
        id: TorrentIdOrHash,
        category: Option<String>,
    ) -> anyhow::Result<()> {
        let handle = self.get(id).context("torrent not found")?;
        let old_category = handle.shared().category.read().clone();

        let target_dir = category
            .as_deref()
            .and_then(|name| self.category_manager.get(name))
            .and_then(|cat| cat.save_path)
            .map(|p| expand_folder_template(&p, category.as_deref()));

        *handle.shared().category.write() = category;

        // A category with a save path moves the torrent there; under
        // automatic management a category without one means the default folder.
        let auto = handle
            .shared()
            .auto_management
            .load(std::sync::atomic::Ordering::Relaxed);
        let dest = match target_dir {
            Some(target) => Some(target.join(self.torrent_subfolder(&handle))),
            None if auto => Some(self.auto_managed_save_path(&handle)),
            None => None,
        };
        if let Some(dest) = dest {
            let current = handle
                .shared()
                .pending_save_path
                .read()
                .clone()
                .unwrap_or_else(|| handle.output_folder());
            if current != dest
                && let Err(e) = self.set_save_path(&handle, dest).await
            {
                warn!(?e, "category relocation failed; reverting category");
                *handle.shared().category.write() = old_category;
                return Err(e.context("failed to relocate torrent to category save_path"));
            }
        }
        Ok(())
    }

    /// The torrent's folder name under a save path or download path: the
    /// default subfolder for a multi-file torrent, empty otherwise.
    fn torrent_subfolder(&self, handle: &ManagedTorrentHandle) -> PathBuf {
        handle
            .with_metadata(|m| self.get_default_subfolder_for_torrent(&m.info, None))
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .unwrap_or_default()
    }

    /// Set (or with `None`, clear) the torrent's incomplete-download
    /// directory. An unfinished torrent moves there now and on to its save
    /// path when it completes; clearing it moves the data back to the save
    /// path. A finished torrent only records the setting.
    pub async fn set_download_path(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        path: Option<PathBuf>,
    ) -> anyhow::Result<()> {
        let finished = handle.stats().finished;
        *handle.shared().download_path.write() = path.clone();
        if !finished {
            let pending = handle.shared().pending_save_path.read().clone();
            match path {
                Some(root) => {
                    let dest = root.join(self.torrent_subfolder(handle));
                    let save_path = pending.unwrap_or_else(|| handle.output_folder());
                    self.move_and_set_pending(handle, dest, Some(save_path))
                        .await?;
                }
                None => {
                    if let Some(save_path) = pending {
                        self.move_and_set_pending(handle, save_path, None).await?;
                    }
                }
            }
        }
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    /// Move to `dest`, then record where the torrent goes on completion. Both
    /// happen in the move's task, so a dropped caller can't lose the second.
    async fn move_and_set_pending(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        dest: PathBuf,
        pending: Option<PathBuf>,
    ) -> anyhow::Result<()> {
        if handle.output_folder() == dest {
            *handle.shared().pending_save_path.write() = pending;
            return Ok(());
        }
        let guard = self.begin_move(handle, &dest)?;
        let session = self.clone();
        let handle = handle.clone();
        move_result(self.spawn_move(handle.id(), async move {
            session.run_move(&handle, dest, guard).await?;
            *handle.shared().pending_save_path.write() = pending;
            session.try_update_persistence_metadata(&handle).await;
            Ok(())
        }))
        .await
    }

    /// Change the torrent's save path. While it waits in its download path
    /// this only retargets the move on completion; otherwise the data moves.
    pub async fn set_save_path(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        new_root: PathBuf,
    ) -> anyhow::Result<()> {
        let waiting = handle.shared().pending_save_path.read().is_some();
        if waiting && !handle.stats().finished {
            *handle.shared().pending_save_path.write() = Some(new_root);
            self.try_update_persistence_metadata(handle).await;
            return Ok(());
        }
        self.set_location(handle, new_root).await
    }

    /// Where this torrent's files go when the user picks `folder` to keep it
    /// in: a multi-file torrent keeps its own subfolder.
    pub fn folder_within(&self, handle: &ManagedTorrentHandle, folder: &Path) -> PathBuf {
        folder.join(self.torrent_subfolder(handle))
    }

    /// Where automatic torrent management puts this torrent: its category's
    /// save path (else the session's default folder) plus its subfolder.
    fn auto_managed_save_path(&self, handle: &ManagedTorrentHandle) -> PathBuf {
        let category = handle.shared().category.read().clone();
        let base = category
            .as_deref()
            .and_then(|name| self.category_manager.get(name))
            .and_then(|cat| cat.save_path)
            .unwrap_or_else(|| self.output_folder.read().clone());
        expand_folder_template(&base, category.as_deref()).join(self.torrent_subfolder(handle))
    }

    /// Turn automatic torrent management on or off. Turning it on moves the
    /// data to the path its category implies.
    pub async fn set_auto_management(
        self: &Arc<Self>,
        handle: &ManagedTorrentHandle,
        enabled: bool,
    ) -> anyhow::Result<()> {
        handle
            .shared()
            .auto_management
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        if enabled {
            let dest = self.auto_managed_save_path(handle);
            self.set_save_path(handle, dest).await?;
        }
        self.try_update_persistence_metadata(handle).await;
        Ok(())
    }

    /// After a category's save path changed: move every auto-managed torrent
    /// in it to the new path. Returns the first error after trying them all.
    pub async fn relocate_category_torrents(
        self: &Arc<Self>,
        category: &str,
    ) -> anyhow::Result<()> {
        let handles: Vec<ManagedTorrentHandle> = self.with_torrents(|torrents| {
            torrents
                .filter(|(_, h)| {
                    h.shared().category.read().as_deref() == Some(category)
                        && h.shared()
                            .auto_management
                            .load(std::sync::atomic::Ordering::Relaxed)
                })
                .map(|(_, h)| h.clone())
                .collect()
        });
        let mut first_error = None;
        for handle in handles {
            let dest = self.auto_managed_save_path(&handle);
            if let Err(e) = self.set_save_path(&handle, dest).await {
                warn!(id = handle.id(), "auto-managed relocation failed: {e:#}");
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub fn tags(&self) -> &TagManager {
        &self.tag_manager
    }

    /// Apply `f` to the tag set of the torrent `id`, registering any tags it
    /// gains. Returns true if the torrent's tag set changed.
    pub fn update_torrent_tags(
        &self,
        id: TorrentIdOrHash,
        f: impl FnOnce(&mut std::collections::BTreeSet<String>),
    ) -> anyhow::Result<bool> {
        let handle = self.get(id).context("torrent not found")?;
        let mut tags = handle.shared().tags.write();
        let before = tags.clone();
        f(&mut tags);
        self.tag_manager.create(tags.iter());
        Ok(*tags != before)
    }

    pub async fn persist_tags(&self) -> anyhow::Result<()> {
        if let Some(p) = self.persistence.as_ref() {
            p.store_tags(&self.tag_manager.snapshot()).await?;
        }
        Ok(())
    }

    pub async fn persist_categories(&self) -> anyhow::Result<()> {
        if let Some(p) = self.persistence.as_ref() {
            let snapshot = self.category_manager.snapshot();
            p.store_categories(&snapshot).await?;
        }
        Ok(())
    }
}

/// Ok only when nothing exists at `path`. An existing entry and any probe
/// failure other than NotFound (e.g. permission denied) both refuse the move,
/// each with its real cause.
/// Whether an error chain carries a cross-device (EXDEV) rename failure.
fn is_cross_device(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::CrossesDevices)
    })
}

/// Clears the torrent's move progress when the move ends, however it ends.
struct MoveGuard(ManagedTorrentHandle);

impl Drop for MoveGuard {
    fn drop(&mut self) {
        *self.0.shared().move_progress.lock() = None;
    }
}

/// The result of a move run by `spawn_move`.
async fn move_result(done: oneshot::Receiver<anyhow::Result<()>>) -> anyhow::Result<()> {
    done.await.context("the move was interrupted")?
}

/// Refuse anything that would write to or rename files a move is working on.
fn ensure_not_moving(handle: &ManagedTorrentHandle) -> anyhow::Result<()> {
    if handle.shared().move_progress.lock().is_some() {
        anyhow::bail!("the torrent's storage is being moved");
    }
    Ok(())
}

/// Refuse a move when the destination already holds one of the torrent's
/// files, finished or partial. Renaming or copying next to such a file would
/// let a later start adopt it and write over it.
async fn ensure_move_target_free(
    handle: &ManagedTorrentHandle,
    new_root: &Path,
) -> anyhow::Result<()> {
    let metadata = handle
        .metadata
        .load_full()
        .context("torrent metadata not loaded")?;
    for fi in metadata.file_infos.iter().filter(|fi| !fi.attrs.padding) {
        let dest = new_root.join(&fi.relative_filename);
        let part = crate::storage::filesystem::part_path(&dest);
        for candidate in [&dest, &part] {
            ensure_destination_absent(candidate)
                .await
                .with_context(|| format!("cannot move torrent to {new_root:?}"))?;
        }
    }
    Ok(())
}

/// Whether `a` and `b` (or their nearest existing ancestors) are on one
/// filesystem. Unknown counts as different.
fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &Path| {
            p.ancestors()
                .find_map(|a| std::fs::metadata(a).ok())
                .map(|m| m.dev())
        };
        matches!((dev(a), dev(b)), (Some(x), Some(y)) if x == y)
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

async fn ensure_destination_absent(path: &Path) -> anyhow::Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => anyhow::bail!("{path:?} already exists"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow::Error::new(e).context(format!("cannot check {path:?}"))),
    }
}

/// `create_dir_all` that records, outermost first, each directory it had to
/// create, so a rollback can remove exactly those.
async fn create_dir_all_tracked(dir: &Path, created: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(d) = cur.filter(|d| !d.as_os_str().is_empty()) {
        if tokio::fs::symlink_metadata(d).await.is_ok() {
            break;
        }
        missing.push(d.to_owned());
        cur = d.parent();
    }
    tokio::fs::create_dir_all(dir).await?;
    created.extend(missing.into_iter().rev());
    Ok(())
}

/// Apply restored file renames to freshly parsed metadata. Renames that no
/// longer validate are dropped with a warning rather than failing the add.
fn apply_file_renames(metadata: TorrentMetadata, renames: &[(usize, PathBuf)]) -> TorrentMetadata {
    if renames.is_empty() {
        return metadata;
    }
    match crate::torrent_state::validate_renames(&metadata.file_infos, renames) {
        Ok(()) => metadata.with_renamed_files(renames),
        Err(error) => {
            warn!(?error, "ignoring stored file renames");
            metadata
        }
    }
}

/// Finishes a deferred startup when the restore task ends, unless it ended
/// because the session is shutting down.
struct RestoreGuard {
    session: Arc<Session>,
    persist_interval: Duration,
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        // Stay "restoring": no schedulers, feeds or adds on a session that is
        // going away with only part of its torrents.
        if self.session.cancellation_token.is_cancelled() {
            return;
        }
        self.session.start_policy_schedulers(self.persist_interval);
        self.session.restore_done.send_replace(true);
    }
}

#[cfg(test)]
mod tests {
    /// A 40-character URL is a URL, not a bare info hash.
    #[tokio::test]
    async fn forty_char_url_is_not_treated_as_info_hash() {
        use crate::{AddTorrent, SessionOptions};

        let tempdir = tempfile::TempDir::new().unwrap();
        let session = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let url = format!("http://127.0.0.1/{}.torrent", "a".repeat(15));
        assert_eq!(url.len(), 40);
        // The loopback fetch fails; what matters is that a fetch was attempted.
        let err = session
            .add_torrent(AddTorrent::from_url(url.as_str()), None)
            .await
            .err()
            .expect("loopback fetch must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("error downloading torrent metadata"), "{msg}");
    }

    /// URL schemes are case-insensitive: `MAGNET:` and `HTTP://` take the same
    /// path as `magnet:` and `http://` instead of being refused as unsupported.
    #[tokio::test]
    async fn url_schemes_are_matched_in_any_case() {
        use crate::{AddTorrent, AddTorrentOptions, SessionOptions};

        let tempdir = tempfile::TempDir::new().unwrap();
        let session = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // With no way to find peers both magnets fail; they must fail the same way.
        let hash = "a621779b5e3d486e127c3efbca9b6f8d135f52e5";
        let mut errors = Vec::new();
        for scheme in ["magnet:", "MAGNET:"] {
            let url = format!("{scheme}?xt=urn:btih:{hash}");
            let err = session
                .add_torrent(
                    AddTorrent::from_url(url.as_str()),
                    Some(AddTorrentOptions {
                        magnet_resolution_timeout_secs: Some(1),
                        ..Default::default()
                    }),
                )
                .await
                .err()
                .expect("magnet without peers must fail");
            errors.push(format!("{err:#}"));
        }
        assert!(!errors[1].contains("unsupported URL"), "{}", errors[1]);
        assert_eq!(errors[1], errors[0]);

        // The loopback fetch fails; what matters is that a fetch was attempted.
        let err = session
            .add_torrent(AddTorrent::from_url("HTTP://127.0.0.1/a.torrent"), None)
            .await
            .err()
            .expect("loopback fetch must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("error downloading torrent metadata"), "{msg}");
    }

    #[tokio::test]
    async fn destination_precheck_reports_the_real_cause() {
        let dir = tempfile::TempDir::with_prefix("dest_precheck").unwrap();
        let free = dir.path().join("free.bin");
        assert!(super::ensure_destination_absent(&free).await.is_ok());

        // An existing entry is refused as "already exists".
        let taken = dir.path().join("taken.bin");
        std::fs::write(&taken, b"x").unwrap();
        let err = super::ensure_destination_absent(&taken).await.unwrap_err();
        assert!(format!("{err:#}").contains("already exists"), "{err:#}");

        // A probe failure that is not NotFound (ENOTDIR here: a file used as
        // a directory) is a failed move naming the I/O error, not "absent"
        // and not "already exists".
        let under_file = taken.join("child.bin");
        let err = super::ensure_destination_absent(&under_file)
            .await
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("cannot check"), "{msg}");
        assert!(!msg.contains("already exists"), "{msg}");
        let io = err.downcast_ref::<std::io::Error>().expect("io cause");
        assert_ne!(io.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn saved_network_settings_override_startup_options() {
        let mut opts = super::SessionOptions {
            listen: Some(crate::ListenerOptions::default()),
            ..Default::default()
        };
        super::apply_network_settings(
            &mut opts,
            &super::NetworkSettings {
                listen_ip: Some("127.0.0.1".parse().unwrap()),
                listen_port: Some(6881),
                dht_enabled: Some(false),
                lsd_enabled: Some(false),
                upnp_port_forward: Some(true),
                encryption: Some(crate::EncryptionMode::Required),
                peer_transport: None,
                anonymous_mode: Some(true),
                mixed_mode: Some(crate::MixedModeAlgorithm::PeerProportional),
                announce_port: Some(51413),
                disable_upload: Some(true),
                disable_trackers: Some(true),
                tracker_interval_secs: Some(90),
                upnp_server_enabled: None,
                upnp_server_friendly_name: None,
            },
        );
        assert!(opts.disable_upload);
        assert!(opts.disable_trackers);
        assert_eq!(
            opts.force_tracker_interval,
            Some(std::time::Duration::from_secs(90))
        );
        assert_eq!(opts.encryption, crate::EncryptionMode::Required);
        assert!(opts.anonymous_mode);
        assert_eq!(opts.mixed_mode, crate::MixedModeAlgorithm::PeerProportional);
        let listen = opts.listen.as_ref().unwrap();
        assert_eq!(listen.listen_addr, "127.0.0.1:6881".parse().unwrap());
        assert!(listen.enable_upnp_port_forwarding);
        assert_eq!(listen.announce_port, Some(51413));
        assert!(opts.disable_dht);
        assert!(opts.disable_local_service_discovery);

        // A port never turns a disabled listener on.
        let mut off = super::SessionOptions::default();
        super::apply_network_settings(
            &mut off,
            &super::NetworkSettings {
                listen_port: Some(6881),
                ..Default::default()
            },
        );
        assert!(off.listen.is_none());
    }

    #[test]
    fn saved_peer_transport_sets_listener_and_outgoing_tcp() {
        use crate::{ListenerMode, PeerTransport};
        for (t, utp, tcp) in [
            (PeerTransport::Tcp, false, true),
            (PeerTransport::Utp, true, false),
            (PeerTransport::Both, true, true),
        ] {
            let mut opts = super::SessionOptions {
                listen: Some(crate::ListenerOptions::default()),
                ..Default::default()
            };
            super::apply_network_settings(
                &mut opts,
                &super::NetworkSettings {
                    peer_transport: Some(t),
                    ..Default::default()
                },
            );
            let mode = opts.listen.as_ref().unwrap().mode;
            assert_eq!(mode.utp_enabled(), utp, "{t}");
            assert_eq!(mode.tcp_enabled(), tcp, "{t}");
            assert_eq!(opts.connect.as_ref().unwrap().enable_tcp, tcp, "{t}");
        }
        let mut opts = super::SessionOptions {
            listen: Some(crate::ListenerOptions {
                mode: ListenerMode::TcpAndUtp,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(super::disable_utp_for_proxy(&mut opts));
        assert!(!opts.listen.as_ref().unwrap().mode.utp_enabled());
        assert!(!super::disable_utp_for_proxy(&mut opts));
    }

    #[test]
    fn peer_transport_wire_names_round_trip() {
        use crate::PeerTransport;
        for t in PeerTransport::ALL {
            assert_eq!(t.as_str().parse::<PeerTransport>(), Ok(t));
            assert_eq!(PeerTransport::from_qbit(t.to_qbit().into()), Some(t));
            assert_eq!(PeerTransport::from_listener_mode(t.listener_mode()), t);
        }
        assert!("quic".parse::<PeerTransport>().is_err());
        assert_eq!(PeerTransport::from_qbit(3), None);
    }

    use buffers::ByteBuf;
    use itertools::Itertools;
    use librtbit_core::torrent_metainfo::{TorrentMetaV1, torrent_from_bytes};

    use super::torrent_file_from_info_bytes;

    #[test]
    fn expand_folder_template_replaces_and_sanitizes_category() {
        assert_eq!(
            super::expand_folder_template(
                std::path::Path::new("/downloads/{category}"),
                Some("tv/anime"),
            ),
            std::path::PathBuf::from("/downloads/tv_anime"),
        );
        assert_eq!(
            super::expand_folder_template(std::path::Path::new("/downloads/{category}"), None,),
            std::path::PathBuf::from("/downloads/uncategorized"),
        );
    }

    #[test]
    fn test_torrent_file_from_info_and_bytes() {
        fn get_trackers(info: &TorrentMetaV1<ByteBuf>) -> Vec<url::Url> {
            info.iter_announce()
                .filter_map(|t| std::str::from_utf8(t.as_ref()).ok().map(|t| t.to_owned()))
                .filter_map(|t| t.parse().ok())
                .collect_vec()
        }

        let orig_full_torrent =
            include_bytes!("../../resources/ubuntu-21.04-desktop-amd64.iso.torrent");
        let parsed = torrent_from_bytes(&orig_full_torrent[..]).unwrap();
        let parsed_trackers = get_trackers(&parsed);

        let generated_torrent =
            torrent_file_from_info_bytes(parsed.info.raw_bytes.as_ref(), &parsed_trackers).unwrap();
        let generated_parsed = torrent_from_bytes(generated_torrent.as_ref()).unwrap();
        assert_eq!(parsed.info_hash, generated_parsed.info_hash);
        assert_eq!(parsed.info, generated_parsed.info);
        assert_eq!(parsed_trackers, get_trackers(&generated_parsed));
    }

    /// Test that magnet resolution respects the configured timeout and returns
    /// an appropriate error when it expires. Uses a magnet with unreachable
    /// initial peers so resolution will hang until the timeout.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_magnet_resolution_timeout() {
        use std::net::SocketAddr;
        use std::time::Instant;

        use crate::{AddTorrent, AddTorrentOptions, SessionOptions};

        let tempdir = tempfile::TempDir::new().unwrap();
        let session = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // A random info hash with no real peers -- resolution will hang.
        let magnet = "magnet:?xt=urn:btih:0000000000000000000000000000000000000001";

        // A local peer that accepts connections and never answers, so the
        // handshake hangs until the resolution timeout on any host. (A
        // TEST-NET address is refused at once on some networks, which ends
        // resolution with "address stream exhausted" before the timeout.)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_peer: SocketAddr = listener.local_addr().unwrap();
        let acceptor = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });

        let start = Instant::now();
        let result = session
            .add_torrent(
                AddTorrent::from_url(magnet),
                Some(AddTorrentOptions {
                    // Set a short timeout so the test doesn't wait long.
                    magnet_resolution_timeout_secs: Some(2),
                    // Provide a peer that never answers so peer discovery
                    // doesn't immediately fail with "no known way to resolve
                    // peers".
                    initial_peers: Some(vec![silent_peer]),
                    ..Default::default()
                }),
            )
            .await;

        let elapsed = start.elapsed();
        acceptor.abort();
        assert!(result.is_err(), "expected a timeout error");
        let err_msg = format!("{:#}", result.err().unwrap());
        assert!(
            err_msg.contains("magnet metadata resolution timed out"),
            "error message should mention timeout, got: {err_msg}"
        );
        // Verify the timeout was roughly respected (within a generous margin).
        assert!(
            elapsed.as_secs() < 10,
            "should have timed out quickly, took {elapsed:?}"
        );
    }

    /// Test that the concurrent init limit is configurable: setting it to a
    /// custom value creates a semaphore with the correct number of permits.
    #[tokio::test]
    async fn test_concurrent_init_limit_configurable() {
        use crate::SessionOptions;

        let tempdir = tempfile::TempDir::new().unwrap();

        // Create session with a custom concurrent init limit.
        let session = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                concurrent_init_limit: Some(5),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // The semaphore should have 5 available permits.
        assert_eq!(
            session.concurrent_initialize_semaphore.available_permits(),
            5,
            "semaphore should have 5 permits"
        );

        // Default (no explicit limit) should give 2 permits.
        let session_default = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(
            session_default
                .concurrent_initialize_semaphore
                .available_permits(),
            2,
            "default semaphore should have 2 permits"
        );
    }

    /// Test that when the init semaphore is full and a permit is dropped
    /// (e.g. when a torrent finishes init or is deleted), the slot is freed
    /// so that a waiting task can proceed.
    #[tokio::test]
    async fn test_init_semaphore_doesnt_deadlock() {
        use std::sync::Arc;
        use std::time::Duration;

        // Create a semaphore with 1 permit (simulating concurrent_init_limit = 1).
        let sem = Arc::new(tokio::sync::Semaphore::new(1));

        // Acquire the only permit.
        let permit = sem.clone().acquire_owned().await.unwrap();

        // Spawn a task that tries to acquire the semaphore -- it should block.
        let sem2 = sem.clone();
        let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let acquired2 = acquired.clone();
        let handle = tokio::spawn(async move {
            let _p = sem2.acquire().await.unwrap();
            acquired2.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        // Give the spawned task a moment to start waiting.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !acquired.load(std::sync::atomic::Ordering::SeqCst),
            "second acquire should be blocked"
        );

        // Drop the permit (simulating torrent deletion freeing the slot).
        drop(permit);

        // The spawned task should now be able to acquire the permit.
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("task should complete after permit is freed")
            .unwrap();

        assert!(
            acquired.load(std::sync::atomic::Ordering::SeqCst),
            "second acquire should have succeeded after permit was dropped"
        );
    }

    /// Five checkers contending for the gate with a cap of 2 never run more
    /// than 2 at once; the limit can be resized live.
    #[tokio::test]
    async fn test_recheck_gate_caps_concurrency_and_resizes() {
        use crate::SessionOptions;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let tempdir = tempfile::TempDir::new().unwrap();
        let session = super::Session::new_with_opts(
            tempdir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(session.get_concurrent_init_limit(), 2);

        async fn run_five(session: &std::sync::Arc<super::Session>) -> usize {
            let running = std::sync::Arc::new(AtomicUsize::new(0));
            let peak = std::sync::Arc::new(AtomicUsize::new(0));
            let mut tasks = Vec::new();
            for _ in 0..5 {
                let sem = session.concurrent_initialize_semaphore.clone();
                let (running, peak) = (running.clone(), peak.clone());
                tasks.push(tokio::spawn(async move {
                    let _p = sem.acquire().await.unwrap();
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    running.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for t in tasks {
                t.await.unwrap();
            }
            peak.load(Ordering::SeqCst)
        }

        assert_eq!(run_five(&session).await, 2);
        session.set_concurrent_init_limit(1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(run_five(&session).await, 1);
        session.set_concurrent_init_limit(4);
        assert_eq!(run_five(&session).await, 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_torrent_uses_category_save_path_when_folder_opts_unset() {
        use crate::{
            AddTorrent, AddTorrentOptions, CreateTorrentOptions, SessionOptions, create_torrent,
            spawn_utils::BlockingSpawner,
        };

        let data_dir = tempfile::TempDir::with_prefix("cat_data").unwrap();
        std::fs::write(data_dir.path().join("file.bin"), b"hello").unwrap();
        let torrent = create_torrent(
            data_dir.path(),
            CreateTorrentOptions::default(),
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap();

        let download_dir = tempfile::TempDir::with_prefix("cat_dl").unwrap();
        let cat_path = download_dir.path().join("movies");
        let session = super::Session::new_with_opts(
            download_dir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        session
            .categories()
            .create(
                "movies".to_string(),
                Some(cat_path.clone()),
                Default::default(),
            )
            .unwrap();

        let resp = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(torrent.as_bytes().unwrap()),
                Some(AddTorrentOptions {
                    category: Some("movies".to_string()),
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let handle = resp.into_handle().unwrap();
        assert!(
            handle.output_folder().starts_with(&cat_path),
            "expected output under {cat_path:?}, got {:?}",
            handle.output_folder()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_torrent_ignores_category_save_path_when_output_folder_set() {
        use crate::{
            AddTorrent, AddTorrentOptions, CreateTorrentOptions, SessionOptions, create_torrent,
            spawn_utils::BlockingSpawner,
        };

        let data_dir = tempfile::TempDir::with_prefix("cat_data2").unwrap();
        std::fs::write(data_dir.path().join("file.bin"), b"hello").unwrap();
        let torrent = create_torrent(
            data_dir.path(),
            CreateTorrentOptions::default(),
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap();

        let download_dir = tempfile::TempDir::with_prefix("cat_dl2").unwrap();
        let explicit = download_dir.path().join("explicit");
        let session = super::Session::new_with_opts(
            download_dir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        session
            .categories()
            .create(
                "movies".to_string(),
                Some(download_dir.path().join("movies")),
                Default::default(),
            )
            .unwrap();

        let resp = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(torrent.as_bytes().unwrap()),
                Some(AddTorrentOptions {
                    category: Some("movies".to_string()),
                    output_folder: Some(explicit.to_str().unwrap().to_string()),
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let handle = resp.into_handle().unwrap();
        assert_eq!(
            handle.output_folder(),
            explicit,
            "explicit output_folder should win over category save_path"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_category_relocates_to_new_category_save_path() {
        use super::TorrentIdOrHash;
        use crate::{
            AddTorrent, AddTorrentOptions, CreateTorrentOptions, SessionOptions, create_torrent,
            spawn_utils::BlockingSpawner,
        };

        let data_dir = tempfile::TempDir::with_prefix("cat_reloc_data").unwrap();
        std::fs::write(data_dir.path().join("file.bin"), b"hello world").unwrap();
        let torrent = create_torrent(
            data_dir.path(),
            CreateTorrentOptions::default(),
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap();

        let download_dir = tempfile::TempDir::with_prefix("cat_reloc_dl").unwrap();
        let initial_path = download_dir.path().join("initial");
        let movies_path = download_dir.path().join("movies");
        let session = super::Session::new_with_opts(
            initial_path.clone(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        session
            .categories()
            .create(
                "movies".to_string(),
                Some(movies_path.clone()),
                Default::default(),
            )
            .unwrap();

        let resp = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(torrent.as_bytes().unwrap()),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let handle = resp.into_handle().unwrap();
        let id = handle.shared().id;
        assert!(handle.output_folder().starts_with(&initial_path));

        // Wait for async init to complete (Initializing -> Paused).
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let is_paused =
                    handle.with_state(|s| matches!(s, crate::ManagedTorrentState::Paused(_)));
                if is_paused {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("torrent did not reach Paused state");

        session
            .set_torrent_category(TorrentIdOrHash::Id(id), Some("movies".to_string()))
            .await
            .unwrap();

        assert!(
            handle.output_folder().starts_with(&movies_path),
            "expected relocation under {movies_path:?}, got {:?}",
            handle.output_folder()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_category_without_save_path_does_not_relocate() {
        use super::TorrentIdOrHash;
        use crate::{
            AddTorrent, AddTorrentOptions, CreateTorrentOptions, SessionOptions, create_torrent,
            spawn_utils::BlockingSpawner,
        };

        let data_dir = tempfile::TempDir::with_prefix("cat_noreloc_data").unwrap();
        std::fs::write(data_dir.path().join("file.bin"), b"hello world").unwrap();
        let torrent = create_torrent(
            data_dir.path(),
            CreateTorrentOptions::default(),
            &BlockingSpawner::new(1),
        )
        .await
        .unwrap();

        let download_dir = tempfile::TempDir::with_prefix("cat_noreloc_dl").unwrap();
        let session = super::Session::new_with_opts(
            download_dir.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        session
            .categories()
            .create("docs".to_string(), None, Default::default())
            .unwrap();

        let resp = session
            .add_torrent(
                AddTorrent::TorrentFileBytes(torrent.as_bytes().unwrap()),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let handle = resp.into_handle().unwrap();
        let id = handle.shared().id;
        let before = handle.output_folder();

        session
            .set_torrent_category(TorrentIdOrHash::Id(id), Some("docs".to_string()))
            .await
            .unwrap();

        assert_eq!(
            handle.output_folder(),
            before,
            "category without save_path should not relocate"
        );
    }
}

/// Where the persistent DHT state goes. An explicit filename wins; then the platform
/// directory; then `dht.json` beside the session's JSON persistence. `None` (run the DHT
/// without persistence) when none can be determined, e.g. a service account with no
/// profile, so start-up never fails on the lookup.
fn resolve_dht_persistence_filename(
    explicit: Option<PathBuf>,
    platform_default: impl FnOnce() -> anyhow::Result<PathBuf>,
    session_folder: Option<&std::path::Path>,
) -> Option<PathBuf> {
    if let Some(f) = explicit {
        return Some(f);
    }
    let error = match platform_default() {
        Ok(f) => return Some(f),
        Err(e) => e,
    };
    if let Some(folder) = session_folder {
        let f = folder.join("dht.json");
        warn!(error = %format!("{error:#}"), filename = ?f, "no platform cache directory; storing DHT state beside the session");
        return Some(f);
    }
    warn!(error = %format!("{error:#}"), "no platform cache directory; running DHT without persistence (pass --dht-persistence-filename to keep it)");
    None
}

#[cfg(test)]
mod dht_persistence_path_tests {
    use super::resolve_dht_persistence_filename;
    use std::path::{Path, PathBuf};

    fn no_dirs() -> anyhow::Result<PathBuf> {
        anyhow::bail!("cannot determine project directory for com.rtbit.dht")
    }

    #[test]
    fn explicit_filename_wins_without_a_lookup() {
        let got = resolve_dht_persistence_filename(
            Some(PathBuf::from("/x/dht.json")),
            || panic!("platform lookup must not run"),
            Some(Path::new("/s")),
        );
        assert_eq!(got, Some(PathBuf::from("/x/dht.json")));
    }

    #[test]
    fn platform_default_is_used_when_available() {
        let got = resolve_dht_persistence_filename(
            None,
            || Ok(PathBuf::from("/cache/dht.json")),
            Some(Path::new("/s")),
        );
        assert_eq!(got, Some(PathBuf::from("/cache/dht.json")));
    }

    #[test]
    fn falls_back_beside_the_session_when_lookup_fails() {
        let got = resolve_dht_persistence_filename(None, no_dirs, Some(Path::new("/s")));
        assert_eq!(got, Some(PathBuf::from("/s/dht.json")));
    }

    #[test]
    fn runs_without_persistence_when_nothing_is_known() {
        assert_eq!(resolve_dht_persistence_filename(None, no_dirs, None), None);
    }
}
