//! qBittorrent WebUI API v2 compatibility layer.
//!
//! This module implements a subset of the qBittorrent WebUI API v2 so that
//! *arr apps (Sonarr, Radarr, etc.) can use rtbit as a download client by
//! pretending to be qBittorrent.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    num::{NonZeroU16, NonZeroU32},
    path::Path,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    extract::{Multipart, Query, Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode, header::RETRY_AFTER, header::SET_COOKIE};
use network_interface::{NetworkInterface, NetworkInterfaceConfig};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, SessionPersistenceConfig,
    alt_speed::AltSpeedConfig,
    api::{Api, TorrentIdOrHash},
    create_torrent,
    limits::LimitsConfig,
    session::{QueueMove, ShareLimits},
    spawn_utils::BlockingSpawner,
    stream_connect::ConnectionKind,
    torrent_state::{peer::stats::snapshot::PeerStatsFilter, stats::TorrentStatsState},
};

use super::{ApiState, qbit_sync::SyncSnapshots};

mod app;
mod auth;
mod categories;
mod clientdata;
mod log;
mod sync;
mod tags;
#[cfg(test)]
mod tests;
mod torrent_actions;
mod torrent_limits;
mod torrentcreator;
mod torrents;
mod transfer;

use app::*;
use auth::*;
use categories::*;
use clientdata::*;
use log::*;
use sync::*;
use tags::*;
use torrent_actions::*;
pub(crate) use torrent_actions::{ContentLayout, single_file_torrent_name};
use torrent_limits::*;
use torrentcreator::*;
use torrents::*;
use transfer::*;

// ---------------------------------------------------------------------------
// Shared state for qBit compat layer
// ---------------------------------------------------------------------------

/// Idle time after which a compat session cookie stops being accepted. Every
/// authenticated request refreshes the timestamp (sliding expiry).
const SESSION_IDLE_TTL: Duration = Duration::from_hours(1);

/// In-memory session store for qBittorrent auth cookies.
struct QbitSessions {
    /// Session id -> time of last use.
    sessions: RwLock<HashMap<String, Instant>>,
    idle_ttl: Duration,
}

impl QbitSessions {
    fn new() -> Self {
        Self::with_idle_ttl(SESSION_IDLE_TTL)
    }

    fn with_idle_ttl(idle_ttl: Duration) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            idle_ttl,
        }
    }

    fn create_session(&self) -> String {
        let sid: String = (0..32)
            .map(|_| format!("{:02x}", rand::random::<u8>()))
            .collect();
        let mut sessions = self.sessions.write();
        // Drop idle entries here so abandoned sessions cannot accumulate.
        sessions.retain(|_, last_used| last_used.elapsed() < self.idle_ttl);
        sessions.insert(sid.clone(), Instant::now());
        sid
    }

    /// Returns true for a live session and, if so, slides its expiry forward.
    fn validate_session(&self, sid: &str) -> bool {
        let mut sessions = self.sessions.write();
        match sessions.get_mut(sid) {
            Some(last_used) if last_used.elapsed() < self.idle_ttl => {
                *last_used = Instant::now();
                true
            }
            Some(_) => {
                sessions.remove(sid);
                false
            }
            None => false,
        }
    }

    fn remove_session(&self, sid: &str) {
        self.sessions.write().remove(sid);
    }

    /// Drop every session idle longer than the TTL. Runs periodically so SIDs
    /// from clients that re-login without logging out cannot pile up.
    fn purge_expired(&self) -> usize {
        let mut sessions = self.sessions.write();
        let before = sessions.len();
        sessions.retain(|_, last_used| last_used.elapsed() < self.idle_ttl);
        before - sessions.len()
    }
}

/// Spawn a task that purges expired compat sessions every `idle_ttl / 4`. The
/// task holds a weak reference and exits once the compat state is dropped.
fn spawn_session_purge(state: &Arc<QbitState>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let period = (state.sessions.idle_ttl / 4).max(Duration::from_secs(1));
    let weak = Arc::downgrade(state);
    runtime.spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.tick().await;
        loop {
            interval.tick().await;
            let Some(state) = weak.upgrade() else { break };
            let purged = state.sessions.purge_expired();
            if purged > 0 {
                debug!(purged, "qbit compat: purged expired sessions");
            }
        }
    });
}

/// On-disk shape of the tag store the compat layer kept before tags moved
/// into the session (`qbit-tags.json`).
#[derive(Default, Deserialize)]
#[serde(default)]
struct LegacyTagStore {
    all: BTreeSet<String>,
    per_torrent: HashMap<String, BTreeSet<String>>,
}

/// Drop legacy tag names the native API now refuses (a comma, or more than
/// `MAX_TAG_NAME_CHARS` characters), with a warning each, so one bad name
/// cannot block the whole import.
fn importable_legacy_tags(tags: BTreeSet<String>) -> Vec<String> {
    tags.into_iter()
        .filter(
            |tag| match crate::api::validate_new_tags(std::slice::from_ref(tag)) {
                Ok(()) => true,
                Err(error) => {
                    warn!(%tag, %error, "qbit compat: skipping legacy tag");
                    false
                }
            },
        )
        .collect()
}

/// Import a legacy compat tag store into the session's tags, then rename it to
/// `*.migrated` so the import runs once. Tags for torrents that are no longer
/// in the session are dropped. A file that cannot be read or parsed is logged
/// and left in place.
async fn migrate_legacy_tag_store(api: &Api, path: &Path) {
    // Tags of torrents not restored yet would look unknown and be dropped. If
    // the session shuts down first, leave the file for the next start.
    if !api.session().wait_restored().await || !api.session().restore_complete() {
        return;
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            warn!(?path, %error, "qbit compat: cannot read legacy tag store");
            return;
        }
    };
    let legacy: LegacyTagStore = match serde_json::from_slice(&bytes) {
        Ok(legacy) => legacy,
        Err(error) => {
            warn!(?path, %error, "qbit compat: ignoring unreadable legacy tag store");
            return;
        }
    };
    let all = importable_legacy_tags(legacy.all);
    if let Err(error) = api.api_create_tags(&all).await {
        warn!(%error, "qbit compat: error importing legacy tags");
        return;
    }
    for (hash, tags) in legacy.per_torrent {
        let Ok(idx) = TorrentIdOrHash::parse(&hash) else {
            continue;
        };
        if api.mgr_handle(idx).is_err() {
            debug!(%hash, "qbit compat: legacy tags for unknown torrent dropped");
            continue;
        }
        let tags = importable_legacy_tags(tags);
        if tags.is_empty() {
            continue;
        }
        if let Err(error) = api.api_add_torrent_tags(idx, &tags).await {
            warn!(%hash, %error, "qbit compat: error importing legacy torrent tags");
        }
    }
    let migrated = path.with_extension("json.migrated");
    match tokio::fs::rename(path, &migrated).await {
        Ok(()) => info!(?path, "qbit compat: imported legacy tag store"),
        Err(error) => warn!(?path, %error, "qbit compat: cannot rename legacy tag store"),
    }
}

pub(crate) struct QbitState {
    api_state: ApiState,
    sessions: QbitSessions,
    creator: QbitTorrentCreator,
    sync: SyncSnapshots,
    clientdata: ClientDataStore,
}

// ---------------------------------------------------------------------------
// Serializable response types (avoids json! macro recursion limit issues)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct QbitTorrentInfo {
    added_on: u64,
    amount_left: u64,
    auto_tmm: bool,
    availability: i32,
    category: String,
    completed: u64,
    completion_on: i64,
    content_path: String,
    dl_limit: i32,
    dlspeed: u64,
    download_path: String,
    downloaded: u64,
    downloaded_session: u64,
    eta: i64,
    f_l_piece_prio: bool,
    force_start: bool,
    hash: String,
    inactive_seeding_time_limit: i32,
    infohash_v1: String,
    infohash_v2: String,
    last_activity: u64,
    magnet_uri: String,
    max_inactive_seeding_time: i32,
    max_ratio: f64,
    max_seeding_time: i32,
    name: String,
    num_complete: u32,
    num_incomplete: u32,
    num_leechs: u32,
    num_seeds: u32,
    priority: u32,
    progress: f64,
    ratio: f64,
    ratio_limit: f64,
    save_path: String,
    seeding_time: u64,
    seeding_time_limit: i32,
    seen_complete: i64,
    seq_dl: bool,
    size: u64,
    state: String,
    super_seeding: bool,
    tags: String,
    time_active: u64,
    total_size: u64,
    tracker: String,
    trackers_count: usize,
    up_limit: i32,
    uploaded: u64,
    uploaded_session: u64,
    upspeed: u64,
    private: bool,
    popularity: f64,
}

#[derive(Serialize)]
struct QbitTorrentProperties {
    save_path: String,
    creation_date: i64,
    piece_size: u64,
    comment: String,
    total_wasted: u64,
    total_uploaded: u64,
    total_uploaded_session: u64,
    total_downloaded: u64,
    total_downloaded_session: u64,
    up_limit: i32,
    dl_limit: i32,
    time_elapsed: u64,
    seeding_time: u64,
    nb_connections: u32,
    nb_connections_limit: i32,
    share_ratio: f64,
    addition_date: u64,
    completion_date: i64,
    created_by: String,
    dl_speed_avg: u64,
    dl_speed: u64,
    eta: i64,
    last_seen: u64,
    peers: u32,
    peers_total: u32,
    pieces_have: u32,
    pieces_num: u32,
    reannounce: u32,
    seeds: u32,
    seeds_total: u32,
    total_size: u64,
    up_speed_avg: u64,
    up_speed: u64,
}

#[derive(Serialize)]
struct QbitFileInfo {
    index: usize,
    name: String,
    size: u64,
    progress: f64,
    priority: u8,
    is_seed: bool,
    piece_range: [u32; 2],
    availability: f64,
}

fn qbit_save_path(handle: &crate::torrent_state::ManagedTorrentHandle) -> String {
    // The root above the torrent's own subfolder, following a completed-folder
    // move or relocation; otherwise the current output folder.
    handle
        .output_folder_root()
        .unwrap_or_else(|| handle.output_folder())
        .to_string_lossy()
        .into_owned()
}

fn qbit_content_path(handle: &crate::torrent_state::ManagedTorrentHandle, name: &str) -> String {
    Path::new(&qbit_save_path(handle))
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn qbit_file_name(
    torrent_name: Option<&str>,
    file_name: &str,
    is_multi_file: bool,
    has_save_path_root: bool,
) -> String {
    if is_multi_file && has_save_path_root {
        torrent_name
            .map(|root| {
                Path::new(root)
                    .join(file_name)
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|| file_name.to_owned())
    } else {
        file_name.to_owned()
    }
}

#[derive(Serialize)]
struct QbitBuildInfo {
    qt: &'static str,
    libtorrent: &'static str,
    boost: &'static str,
    openssl: &'static str,
    bitness: u32,
}

#[derive(Serialize)]
struct QbitTransferInfo {
    dl_info_speed: u64,
    dl_info_data: u64,
    up_info_speed: u64,
    up_info_data: u64,
    dl_rate_limit: u64,
    up_rate_limit: u64,
    dht_nodes: u64,
    connection_status: &'static str,
}

#[derive(Serialize)]
struct QbitPreferences {
    save_path: String,
    temp_path_enabled: bool,
    temp_path: String,
    auto_tmm_enabled: bool,
    max_connec: i32,
    max_connec_per_torrent: i32,
    max_uploads: i32,
    max_uploads_per_torrent: i32,
    dl_limit: i64,
    up_limit: i64,
    dht: bool,
    pex: bool,
    lsd: bool,
    encryption: u32,
    /// 0 = TCP and uTP, 1 = TCP, 2 = uTP. A saved value applies at the next start.
    bittorrent_protocol: u32,
    /// 0 = prefer TCP, 1 = peer proportional. Applies at once.
    utp_tcp_mixed_mode: u8,
    queueing_enabled: bool,
    max_active_downloads: i64,
    max_active_uploads: i64,
    max_active_torrents: i64,
    locale: &'static str,
    web_ui_port: u16,
    listen_port: u16,
    announce_port: u16,
    alt_dl_limit: i64,
    alt_up_limit: i64,
    scheduler_enabled: bool,
    // Seeding limits are reported disabled: rtbit does not enforce them
    // globally (per-torrent limits go through torrents/setShareLimits). The
    // values are qBittorrent's defaults, which *arr apps read back as-is.
    max_ratio_enabled: bool,
    max_ratio: f64,
    max_ratio_act: u8,
    max_seeding_time_enabled: bool,
    max_seeding_time: i64,
    max_inactive_seeding_time_enabled: bool,
    max_inactive_seeding_time: i64,
    /// Interface name sockets are bound to; empty means any.
    current_network_interface: String,
    /// Address the peer listener is bound to; empty means all addresses.
    current_interface_address: String,
    anonymous_mode: bool,
}

#[derive(Deserialize)]
struct SetPreferencesForm {
    json: String,
}

/// The preference fields rtbit can act on. Everything else a client sends
/// (read-modify-write clients post the whole preferences object back) is
/// ignored, so unknown or unsupported keys do not fail the request.
#[derive(Deserialize)]
struct SetPreferences {
    #[serde(default)]
    announce_port: Option<u16>,
    #[serde(default)]
    temp_path_enabled: Option<bool>,
    #[serde(default)]
    temp_path: Option<String>,
    #[serde(default)]
    auto_tmm_enabled: Option<bool>,
    #[serde(default)]
    queueing_enabled: Option<bool>,
    #[serde(default)]
    max_active_downloads: Option<i64>,
    #[serde(default)]
    max_active_uploads: Option<i64>,
    #[serde(default)]
    dl_limit: Option<i64>,
    #[serde(default)]
    up_limit: Option<i64>,
    #[serde(default)]
    alt_dl_limit: Option<i64>,
    #[serde(default)]
    alt_up_limit: Option<i64>,
    #[serde(default)]
    max_ratio_enabled: Option<bool>,
    /// 0 stop, 1 remove, 2 super-seed, 3 remove with files.
    #[serde(default)]
    max_ratio_act: Option<i64>,
    #[serde(default)]
    max_ratio: Option<f64>,
    #[serde(default)]
    max_seeding_time_enabled: Option<bool>,
    #[serde(default)]
    max_seeding_time: Option<i64>,
    #[serde(default)]
    max_inactive_seeding_time_enabled: Option<bool>,
    #[serde(default)]
    max_inactive_seeding_time: Option<i64>,
    #[serde(default)]
    dht: Option<bool>,
    #[serde(default)]
    lsd: Option<bool>,
    /// 0 = prefer, 1 = require, 2 = disable (WebUI API v2). Read as a plain
    /// number so a bad value is a 400 rather than silently ignored.
    #[serde(default)]
    encryption: Option<serde_json::Value>,
    /// 0 = TCP and uTP, 1 = TCP, 2 = uTP. Saved for the next start.
    #[serde(default)]
    bittorrent_protocol: Option<serde_json::Value>,
    /// 0 = prefer TCP, 1 = peer proportional. Applies at once and is saved.
    #[serde(default)]
    utp_tcp_mixed_mode: Option<serde_json::Value>,
    #[serde(default)]
    anonymous_mode: Option<bool>,
    /// Interface name to bind to, "" for any. Applied at once (WI-5566).
    #[serde(default)]
    current_network_interface: Option<String>,
    /// Address to bind the listener to, "" for any. Applied at once.
    #[serde(default)]
    current_interface_address: Option<String>,
}

/// A preferences byte-rate limit as rtbit stores it: 0 or negative means
/// unlimited.
fn pref_limit(limit: i64) -> Option<u64> {
    u64::try_from(limit).ok().filter(|&n| n != 0)
}

/// An rtbit byte-rate limit as preferences report it: 0 means unlimited.
fn pref_limit_to_qbit(limit: Option<u64>) -> i64 {
    limit.map_or_default(|n| i64::try_from(n).unwrap_or(i64::MAX))
}

/// The queue limit qBittorrent reports for an rtbit limit: -1 for unlimited.
fn limit_to_qbit(limit: Option<usize>) -> i64 {
    limit.map_or(-1, |n| i64::try_from(n).unwrap_or(i64::MAX))
}

/// The rtbit limit for a qBittorrent queue limit, where a negative value means
/// unlimited.
fn limit_from_qbit(limit: i64) -> Option<usize> {
    usize::try_from(limit).ok()
}

/// qBittorrent's default queue limit, used when queueing is switched on
/// without limits and none were set before.
const DEFAULT_QUEUE_LIMIT: usize = 3;

/// Work out the queue limits a preferences update asks for, or `None` if it
/// does not touch queueing. rtbit has no separate on/off switch: queueing is
/// on while either limit is set, so turning it off clears both limits.
fn queue_limits_update(
    prefs: &SetPreferences,
    current: (Option<usize>, Option<usize>),
) -> Option<(Option<usize>, Option<usize>)> {
    if prefs.queueing_enabled.is_none()
        && prefs.max_active_downloads.is_none()
        && prefs.max_active_uploads.is_none()
    {
        return None;
    }
    let currently_enabled = current.0.is_some() || current.1.is_some();
    if !prefs.queueing_enabled.unwrap_or(currently_enabled) {
        return Some((None, None));
    }
    let pick = |requested: Option<i64>, current: Option<usize>| match requested {
        Some(limit) => limit_from_qbit(limit),
        None if currently_enabled => current,
        None => Some(DEFAULT_QUEUE_LIMIT),
    };
    Some((
        pick(prefs.max_active_downloads, current.0),
        pick(prefs.max_active_uploads, current.1),
    ))
}

// ---------------------------------------------------------------------------
// Read endpoints: GET with a query string, or POST with a form body
// ---------------------------------------------------------------------------

/// Parameters of a read endpoint, taken from the query string and, on a POST,
/// from an `application/x-www-form-urlencoded` body as well.
///
/// The upstream WebUI API accepts POST on every endpoint, and some clients
/// (cross-seed, for one) send every call as a POST with the parameters in a
/// form body. On a GET this behaves exactly like `Query<T>`. On a POST the body
/// fields are merged over the query string (a key in the body wins) and then
/// deserialized the same way, so the handler sees the same value either way.
pub(super) struct QbitParams<T>(pub(super) T);

/// Cap on a read endpoint's POST body: its form fields are a few short
/// parameters, so anything near this size is not a real request.
const READ_PARAMS_BODY_LIMIT: usize = 1 << 20;

impl<T, S> axum::extract::FromRequest<S> for QbitParams<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        if request.method() != Method::POST {
            let (mut parts, _body) = request.into_parts();
            let Query(params) =
                <Query<T> as axum::extract::FromRequestParts<S>>::from_request_parts(
                    &mut parts, state,
                )
                .await
                .map_err(IntoResponse::into_response)?;
            return Ok(Self(params));
        }

        let mut pairs: Vec<(String, String)> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        if post_body_is_form(request.headers()) {
            let body = axum::body::to_bytes(request.into_body(), READ_PARAMS_BODY_LIMIT)
                .await
                .map_err(|_| qbit_error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"))?;
            let body_pairs: Vec<(String, String)> =
                url::form_urlencoded::parse(&body).into_owned().collect();
            let body_keys: HashSet<&str> = body_pairs.iter().map(|(key, _)| key.as_str()).collect();
            pairs.retain(|(key, _)| !body_keys.contains(key.as_str()));
            pairs.extend(body_pairs);
        }

        let merged = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&pairs)
            .finish();
        let uri: http::Uri = format!("/?{merged}")
            .parse()
            .map_err(|_| qbit_error(StatusCode::BAD_REQUEST, "invalid parameters"))?;
        let Query(params) = Query::<T>::try_from_uri(&uri).map_err(IntoResponse::into_response)?;
        Ok(Self(params))
    }
}

/// Whether a POST body carries urlencoded form fields. A body with no
/// content type is read as a form too, as the upstream server does; any other
/// type (multipart, JSON) is left alone and only the query string is used.
fn post_body_is_form(headers: &HeaderMap) -> bool {
    match headers.get(http::header::CONTENT_TYPE) {
        None => true,
        Some(value) => value.to_str().is_ok_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        }),
    }
}

/// 503 for a call that has to wait until the saved torrents are back.
fn restoring_response() -> Response {
    let mut response = qbit_error(
        StatusCode::SERVICE_UNAVAILABLE,
        crate::error::SessionRestoring.to_string(),
    );
    response.headers_mut().insert(
        http::header::RETRY_AFTER,
        http::HeaderValue::from(crate::error::RESTORING_RETRY_AFTER_SECS),
    );
    response
}

/// Refuse a call while the saved torrents are restoring: it acts on the whole
/// session (queue order, a tag or category wherever it is used).
async fn refuse_while_restoring(
    State(state): State<Arc<QbitState>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if state.api_state.api.session().is_restoring() {
        return restoring_response();
    }
    next.run(request).await
}

/// While restoring, refuse a change aimed at `all` torrents or at one that is
/// not there (it may be a saved one still to come), rather than report success
/// for something only partly done.
async fn refuse_unrestored_targets(
    State(state): State<Arc<QbitState>>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let api = &state.api_state.api;
    if !api.session().is_restoring() {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    // Same cap as axum's default for the handlers' own body extractor.
    let Ok(body) = axum::body::to_bytes(body, 2 << 20).await else {
        return qbit_error(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
    };
    let unrestored = url::form_urlencoded::parse(&body)
        .filter(|(key, _)| matches!(&**key, "hashes" | "hash" | "id"))
        .any(|(_, value)| {
            value
                .split('|')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .any(|h| {
                    h == "all"
                        || TorrentIdOrHash::parse(h).is_ok_and(|idx| api.mgr_handle(idx).is_err())
                })
        });
    if unrestored {
        return restoring_response();
    }
    next.run(Request::from_parts(parts, axum::body::Body::from(body)))
        .await
}

/// Route a read endpoint on both GET and POST, as the upstream API does.
fn read<H, T>(handler: H) -> axum::routing::MethodRouter<Arc<QbitState>>
where
    H: axum::handler::Handler<T, Arc<QbitState>>,
    T: 'static,
{
    get(handler.clone()).post(handler)
}

// ---------------------------------------------------------------------------
// Router construction
// ---------------------------------------------------------------------------

/// Import the pre-backend `qbit-tags.json` store, if one is left in the
/// session data directory, in the background.
fn spawn_legacy_tag_migration(api: Api) {
    // Tests build many routers; keep them off the user's real data directory.
    if cfg!(test) {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    match SessionPersistenceConfig::default_json_persistence_folder() {
        Ok(dir) => {
            runtime.spawn(async move {
                migrate_legacy_tag_store(&api, &dir.join("qbit-tags.json")).await;
            });
        }
        Err(error) => debug!(%error, "qbit compat: no data directory, skipping tag migration"),
    }
}

/// Build the qBittorrent v2 API router. Should be nested at `/api/v2`.
pub(crate) fn make_qbit_router(api_state: ApiState) -> Router {
    spawn_legacy_tag_migration(api_state.api.clone());
    let qbit_state = Arc::new(QbitState {
        api_state: api_state.clone(),
        sessions: QbitSessions::new(),
        creator: QbitTorrentCreator::default(),
        sync: SyncSnapshots::default(),
        clientdata: ClientDataStore::open(clientdata_path()),
    });
    spawn_session_purge(&qbit_state);

    // Auth endpoints (no auth required to reach these)
    let auth_router = Router::new()
        .route("/login", post(h_auth_login))
        .route("/logout", post(h_auth_logout));

    // App info endpoints
    let app_router = Router::new()
        .route("/version", read(h_app_version))
        .route("/webapiVersion", read(h_app_webapi_version))
        .route("/buildInfo", read(h_app_build_info))
        .route("/defaultSavePath", read(h_app_default_save_path))
        .route("/getFreeSpaceAtPath", read(h_app_get_free_space_at_path))
        .route("/networkInterfaceList", read(h_app_network_interface_list))
        .route(
            "/networkInterfaceAddressList",
            read(h_app_network_interface_address_list),
        )
        .route("/preferences", read(h_app_preferences))
        .route("/setPreferences", post(h_app_set_preferences))
        .route("/shutdown", post(h_app_shutdown));

    // Torrent endpoints. While the saved torrents are restoring, changes to
    // the whole session or to torrents not back yet are refused.
    let targeted_router = Router::new()
        .route("/pause", post(h_torrents_pause))
        .route("/resume", post(h_torrents_resume))
        .route("/stop", post(h_torrents_stop))
        .route("/start", post(h_torrents_start))
        .route("/setForceStart", post(h_torrents_set_force_start))
        .route(
            "/toggleSequentialDownload",
            post(h_torrents_toggle_sequential_download),
        )
        .route(
            "/toggleFirstLastPiecePrio",
            post(h_torrents_toggle_first_last_piece_prio),
        )
        .route("/recheck", post(h_torrents_recheck))
        .route("/reannounce", post(h_torrents_reannounce))
        .route("/rename", post(h_torrents_rename))
        .route("/renameFile", post(h_torrents_rename_file))
        .route("/renameFolder", post(h_torrents_rename_folder))
        .route("/delete", post(h_torrents_delete))
        .route("/addWebSeeds", post(h_torrents_add_web_seeds))
        .route("/removeWebSeeds", post(h_torrents_remove_web_seeds))
        .route("/editWebSeed", post(h_torrents_edit_web_seed))
        .route("/addTrackers", post(h_torrents_add_trackers))
        .route("/removeTrackers", post(h_torrents_remove_trackers))
        .route("/editTracker", post(h_torrents_edit_tracker))
        .route("/addPeers", post(h_torrents_add_peers))
        .route("/filePrio", post(h_torrents_file_prio))
        .route("/setDownloadLimit", post(h_torrents_set_download_limit))
        .route("/setUploadLimit", post(h_torrents_set_upload_limit))
        .route("/setShareLimits", post(h_torrents_set_share_limits))
        .route("/setLocation", post(h_torrents_set_location))
        .route("/setSavePath", post(h_torrents_set_save_path))
        .route("/setDownloadPath", post(h_torrents_set_download_path))
        .route("/setCategory", post(h_torrents_set_category))
        .route("/setComment", post(h_torrents_set_comment))
        .route("/setAutoManagement", post(h_torrents_set_auto_management))
        .route("/setSuperSeeding", post(h_torrents_set_super_seeding))
        .route("/addTags", post(h_torrents_add_tags))
        .route("/removeTags", post(h_torrents_remove_tags))
        .route("/setTags", post(h_torrents_set_tags))
        .route_layer(axum::middleware::from_fn_with_state(
            qbit_state.clone(),
            refuse_unrestored_targets,
        ));
    let session_wide_router = Router::new()
        .route("/topPrio", post(h_torrents_top_prio))
        .route("/bottomPrio", post(h_torrents_bottom_prio))
        .route("/increasePrio", post(h_torrents_increase_prio))
        .route("/decreasePrio", post(h_torrents_decrease_prio))
        .route("/deleteTags", post(h_torrents_delete_tags))
        .route("/renameTag", post(h_torrents_rename_tag))
        .route("/editCategory", post(h_edit_category))
        .route("/removeCategories", post(h_remove_categories))
        .route_layer(axum::middleware::from_fn_with_state(
            qbit_state.clone(),
            refuse_while_restoring,
        ));
    let torrents_router = Router::new()
        .route("/info", read(h_torrents_info))
        .route("/count", read(h_torrents_count))
        .route("/properties", read(h_torrents_properties))
        .route("/files", read(h_torrents_files))
        .route("/trackers", read(h_torrents_trackers))
        .route("/webseeds", read(h_torrents_webseeds))
        .route("/export", read(h_torrents_export))
        .route("/fetchMetadata", post(h_torrents_fetch_metadata))
        .route("/parseMetadata", post(h_torrents_parse_metadata))
        .route("/pieceAvailability", read(h_torrents_piece_availability))
        .route("/pieceStates", read(h_torrents_piece_states))
        .route("/pieceHashes", read(h_torrents_piece_hashes))
        .route("/add", post(h_torrents_add))
        .route("/downloadLimit", read(h_torrents_download_limit))
        .route("/uploadLimit", read(h_torrents_upload_limit))
        .route("/tags", read(h_torrents_tags))
        .route("/createTags", post(h_torrents_create_tags))
        .route("/categories", read(h_categories))
        .route("/createCategory", post(h_create_category))
        .merge(targeted_router)
        .merge(session_wide_router);

    // Transfer info + session speed limits
    let transfer_router = Router::new()
        .route("/info", read(h_transfer_info))
        .route("/downloadLimit", read(h_transfer_download_limit))
        .route("/uploadLimit", read(h_transfer_upload_limit))
        .route("/setDownloadLimit", post(h_transfer_set_download_limit))
        .route("/setUploadLimit", post(h_transfer_set_upload_limit))
        .route("/getSpeedLimits", read(h_transfer_get_speed_limits))
        .route("/setSpeedLimits", post(h_transfer_set_speed_limits))
        .route("/speedLimitsMode", read(h_transfer_speed_limits_mode))
        .route(
            "/toggleSpeedLimitsMode",
            post(h_transfer_toggle_speed_limits_mode),
        )
        .route(
            "/setSpeedLimitsMode",
            post(h_transfer_set_speed_limits_mode),
        )
        .route(
            "/pauseSession",
            post(h_transfer_pause_session).layer(axum::middleware::from_fn_with_state(
                qbit_state.clone(),
                refuse_while_restoring,
            )),
        )
        .route(
            "/resumeSession",
            post(h_transfer_resume_session).layer(axum::middleware::from_fn_with_state(
                qbit_state.clone(),
                refuse_while_restoring,
            )),
        )
        .route("/banPeers", post(h_transfer_ban_peers));

    let log_router = Router::new()
        .route("/main", read(h_log_main))
        .route("/peers", read(h_log_peers));

    // Sync (main polling endpoint). Must stay nested inside protected_router so
    // it runs behind the SID-cookie auth layer.
    let sync_router = Router::new()
        .route("/maindata", read(h_sync_maindata))
        .route("/torrentPeers", read(h_sync_torrent_peers));

    // Torrent creator task API (also behind the auth layer).
    let torrentcreator_router = Router::new()
        .route("/addTask", post(h_torrentcreator_add_task))
        .route("/status", read(h_torrentcreator_status))
        .route("/torrentFile", read(h_torrentcreator_torrent_file))
        .route("/deleteTask", post(h_torrentcreator_delete_task));

    // WebUI client-state key/value store.
    let clientdata_router = Router::new()
        .route("/load", read(h_clientdata_load))
        .route("/store", post(h_clientdata_store));

    let protected_router = Router::new()
        .nest("/app", app_router)
        .nest("/torrents", torrents_router)
        .nest("/transfer", transfer_router)
        .nest("/log", log_router)
        .nest("/sync", sync_router)
        .nest("/torrentcreator", torrentcreator_router)
        .nest("/clientdata", clientdata_router)
        .route_layer({
            let qbit_state_for_layer = qbit_state.clone();
            axum::middleware::from_fn(
                move |headers: HeaderMap,
                      request: axum::extract::Request,
                      next: axum::middleware::Next| {
                    let qbit_state = qbit_state_for_layer.clone();
                    async move {
                        let auth_configured = qbit_state.api_state.opts.basic_auth.is_some()
                            || qbit_state
                                .api_state
                                .opts
                                .credential_store
                                .as_ref()
                                .is_some_and(|store| store.has_credentials());
                        if !auth_configured {
                            // A credential store with no credentials means setup is pending.
                            if qbit_state.api_state.opts.credential_store.is_some() {
                                return Err((StatusCode::FORBIDDEN, "Setup required"));
                            }
                            return Ok(next.run(request).await);
                        }
                        let sid = extract_sid(&headers);
                        let valid = sid
                            .as_deref()
                            .is_some_and(|s| qbit_state.sessions.validate_session(s));
                        if valid {
                            Ok(next.run(request).await)
                        } else {
                            Err((StatusCode::FORBIDDEN, "Not authenticated"))
                        }
                    }
                },
            )
        });

    Router::new()
        .nest("/auth", auth_router)
        .merge(protected_router)
        .layer(axum::middleware::from_fn(reject_cross_origin_posts))
        .with_state(qbit_state)
}
