use std::{num::NonZeroU16, path::PathBuf, time::Duration};

use axum::{Json, extract::Query, extract::State, response::IntoResponse};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::ApiState;
use crate::{
    ApiError, WithStatusError,
    api::{EmptyJsonResponse, Result},
    limits::LimitsConfig,
    session::OnCompleteHook,
    session_persistence::AdvancedSettings,
};

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/limits",
    request_body(content = LimitsConfig, description = "Rate limits configuration"),
    responses(
        (status = 200, description = "Rate limits updated", body = EmptyJsonResponse)
    )
))]
pub async fn h_update_session_ratelimits(
    State(state): State<ApiState>,
    Json(limits): Json<LimitsConfig>,
) -> axum::response::Response {
    // Validate before applying anything, so a refused body changes nothing.
    // A zero would stall the session; a huge value would exhaust descriptors.
    if let Err(err) = bounded(
        "peer_limit",
        limits.peer_limit.map(|v| v as u64),
        MIN_PEER_LIMIT,
        MAX_PEER_LIMIT,
    )
    .and_then(|_| {
        bounded(
            "concurrent_init_limit",
            limits.concurrent_init_limit.map(|v| v as u64),
            MIN_CONCURRENT_INIT_LIMIT,
            MAX_CONCURRENT_INIT_LIMIT,
        )
    }) {
        return err.into_response();
    }
    // Goes through the alt-speed-aware setter: while alternative limits are
    // active this updates the saved normal limits instead of the live limiter.
    state
        .api
        .session()
        .set_normal_rate_limits(limits.download_bps, limits.upload_bps);
    if let Some(peer_limit) = limits.peer_limit {
        state.api.session().set_peer_limit(peer_limit);
    }
    if let Some(init_limit) = limits.concurrent_init_limit {
        state.api.session().set_concurrent_init_limit(init_limit);
    }
    Json(EmptyJsonResponse {}).into_response()
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/limits",
    responses(
        (status = 200, description = "Current rate limits", body = LimitsConfig)
    )
))]
pub async fn h_get_session_ratelimits(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let mut config = state.api.session().ratelimits.get_config();
    config.peer_limit = Some(state.api.session().get_peer_limit());
    config.concurrent_init_limit = Some(state.api.session().get_concurrent_init_limit());
    Ok(Json(config))
}

// --- Folder management ---

#[derive(Serialize, Deserialize)]
pub struct FoldersConfig {
    pub download_folder: String,
    pub completed_folder: Option<String>,
    /// Keep incomplete torrents here; they move to their save path when done.
    #[serde(default)]
    pub incomplete_folder: Option<String>,
    /// Automatic torrent management default for new torrents. Absent on a
    /// write leaves it unchanged.
    #[serde(default)]
    pub auto_tmm_default: Option<bool>,
}

pub async fn h_get_folders(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(FoldersConfig {
        download_folder: state.api.api_output_folder(),
        completed_folder: state.api.api_completed_folder(),
        incomplete_folder: state
            .api
            .session()
            .incomplete_folder()
            .map(|p| p.to_string_lossy().into_owned()),
        auto_tmm_default: Some(state.api.session().auto_tmm_default()),
    }))
}

pub async fn h_set_folders(
    State(state): State<ApiState>,
    Json(config): Json<FoldersConfig>,
) -> axum::response::Response {
    match state
        .api
        .api_set_folders(
            config.download_folder,
            config.completed_folder,
            config.incomplete_folder,
            config.auto_tmm_default,
        )
        .await
    {
        Ok(()) => Json(EmptyJsonResponse {}).into_response(),
        Err(err) => err.into_response(),
    }
}

// --- Downloads settings ---

/// Session-wide download behaviour shown on the settings Downloads tab.
///
/// On `POST` every field but `incomplete_file_suffix` is optional: an absent
/// one is left as it is, so older clients that only send the suffix keep
/// working. `GET` returns all of them.
#[derive(Serialize, Deserialize)]
pub struct DownloadsConfig {
    /// Write incomplete files under a `.part` name; applies to torrents added afterwards.
    pub incomplete_file_suffix: bool,
    /// Glob patterns (`*`, `?`) for file or folder names left unselected at add time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_file_names: Option<Vec<String>>,
    /// Tracker URLs added to every new public torrent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trackers: Option<Vec<String>>,
    /// Put new torrents at the front of the queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_to_top_of_queue: Option<bool>,
}

pub async fn h_get_downloads(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let session = state.api.session();
    Ok(Json(DownloadsConfig {
        incomplete_file_suffix: session.use_part_files(),
        excluded_file_names: Some(session.excluded_file_names()),
        auto_trackers: Some(session.auto_trackers()),
        add_to_top_of_queue: Some(session.add_to_top_of_queue()),
    }))
}

pub async fn h_set_downloads(
    State(state): State<ApiState>,
    Json(config): Json<DownloadsConfig>,
) -> axum::response::Response {
    let session = state.api.session();
    // Validate everything before changing anything.
    let excluded = match config
        .excluded_file_names
        .map(crate::session::validate_excluded_names)
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return bad_request(e),
    };
    let trackers = match config
        .auto_trackers
        .map(crate::session::validate_auto_trackers)
        .transpose()
    {
        Ok(v) => v,
        Err(e) => return bad_request(e),
    };
    session.set_use_part_files(config.incomplete_file_suffix);
    if let Some(v) = excluded {
        session.set_excluded_file_names(v);
    }
    if let Some(v) = trackers {
        session.set_auto_trackers(v);
    }
    if let Some(v) = config.add_to_top_of_queue {
        session.set_add_to_top_of_queue(v);
    }
    if let Err(err) = session.persist_session_settings().await {
        return ApiError::from(err).into_response();
    }
    Json(EmptyJsonResponse {}).into_response()
}

fn bad_request(e: anyhow::Error) -> axum::response::Response {
    ApiError::from((StatusCode::BAD_REQUEST, e)).into_response()
}

// --- Queueing ---

/// Queue limits and the low-disk guard. For the limits, `None` (or absent)
/// means unlimited.
#[derive(Serialize, Deserialize, Default)]
pub struct QueueConfig {
    #[serde(default)]
    pub max_active_downloads: Option<usize>,
    #[serde(default)]
    pub max_active_seeds: Option<usize>,
    /// Free-space threshold in bytes below which downloads are held. The GET
    /// always sends it; null means the guard is off. In a POST, null or 0 turns
    /// the guard off and an absent field leaves it as it is, so a client that
    /// only knows the queue limits cannot turn it off by accident.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_or_null"
    )]
    pub min_free_disk_space: Option<Option<u64>>,
}

/// Tell a field sent as null (`Some(None)`) from an absent one (`None`).
fn present_or_null<'de, D>(deserializer: D) -> std::result::Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer).map(Some)
}

/// Largest queue limit accepted.
pub const MAX_QUEUE_LIMIT: usize = 10_000;

pub async fn h_get_queue(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let session = state.api.session();
    Ok(Json(QueueConfig {
        max_active_downloads: session.max_active_downloads(),
        max_active_seeds: session.max_active_seeds(),
        min_free_disk_space: Some(session.min_free_disk_space()),
    }))
}

pub async fn h_set_queue(
    State(state): State<ApiState>,
    Json(config): Json<QueueConfig>,
) -> axum::response::Response {
    for (name, v) in [
        ("max_active_downloads", config.max_active_downloads),
        ("max_active_seeds", config.max_active_seeds),
    ] {
        if let Some(v) = v
            && (v == 0 || v > MAX_QUEUE_LIMIT)
        {
            return bad_request(anyhow::anyhow!(
                "{name} must be 1-{MAX_QUEUE_LIMIT}, or null for unlimited"
            ));
        }
    }
    let session = state.api.session();
    // Set before the limits: saving those writes every session setting.
    if let Some(bytes) = config.min_free_disk_space {
        session.set_min_free_disk_space(bytes);
    }
    match session
        .set_queue_limits(config.max_active_downloads, config.max_active_seeds)
        .await
    {
        Ok(()) => Json(EmptyJsonResponse {}).into_response(),
        Err(err) => ApiError::from(err).into_response(),
    }
}

// --- Watch folders ---

pub async fn h_list_watch_folders(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(state.api.session().watch_folders()))
}

pub async fn h_create_watch_folder(
    State(state): State<ApiState>,
    Json(folder): Json<crate::session::WatchFolder>,
) -> axum::response::Response {
    match state.api.session().add_watch_folder(folder).await {
        Ok(stored) => (StatusCode::CREATED, Json(stored)).into_response(),
        Err(e) => bad_request(e),
    }
}

pub async fn h_update_watch_folder(
    State(state): State<ApiState>,
    axum::extract::Path(id): axum::extract::Path<u32>,
    Json(folder): Json<crate::session::WatchFolder>,
) -> axum::response::Response {
    match state.api.session().update_watch_folder(id, folder).await {
        Ok(Some(stored)) => Json(stored).into_response(),
        Ok(None) => watch_folder_not_found(id),
        Err(e) => bad_request(e),
    }
}

pub async fn h_delete_watch_folder(
    State(state): State<ApiState>,
    axum::extract::Path(id): axum::extract::Path<u32>,
) -> axum::response::Response {
    match state.api.session().remove_watch_folder(id).await {
        Ok(true) => Json(EmptyJsonResponse {}).into_response(),
        Ok(false) => watch_folder_not_found(id),
        Err(e) => ApiError::from(e).into_response(),
    }
}

fn watch_folder_not_found(id: u32) -> axum::response::Response {
    ApiError::from((
        StatusCode::NOT_FOUND,
        anyhow::anyhow!("no watch folder {id}"),
    ))
    .into_response()
}

// --- Advanced library knobs ---

/// Bounds for the Advanced tab. A value outside its bounds is refused with a
/// 400 that names the field. The caps are defined beside the settings store so
/// a hand-edited settings file is held to the same limits.
pub const MIN_CONNECT_TIMEOUT_SECS: u64 = crate::session_persistence::MIN_CONNECT_TIMEOUT_SECS;
pub const MAX_CONNECT_TIMEOUT_SECS: u64 = crate::session_persistence::MAX_CONNECT_TIMEOUT_SECS;
pub const MIN_READ_WRITE_TIMEOUT_SECS: u64 =
    crate::session_persistence::MIN_READ_WRITE_TIMEOUT_SECS;
pub const MAX_READ_WRITE_TIMEOUT_SECS: u64 =
    crate::session_persistence::MAX_READ_WRITE_TIMEOUT_SECS;
pub const MIN_KEEP_ALIVE_SECS: u64 = crate::session_persistence::MIN_KEEP_ALIVE_SECS;
pub const MAX_KEEP_ALIVE_SECS: u64 = crate::session_persistence::MAX_KEEP_ALIVE_SECS;
pub const MIN_UPLOAD_SLOTS: u64 = crate::session_persistence::MIN_UPLOAD_SLOTS;
pub const MAX_UPLOAD_SLOTS: u64 = crate::session_persistence::MAX_UPLOAD_SLOTS;
pub const MIN_CONCURRENT_RECHECK_LIMIT: u64 =
    crate::session_persistence::MIN_CONCURRENT_RECHECK_LIMIT;
pub const MAX_CONCURRENT_RECHECK_LIMIT: u64 =
    crate::session_persistence::MAX_CONCURRENT_RECHECK_LIMIT;
pub const MIN_RECHECK_READ_MIBPS: u64 = crate::session_persistence::MIN_RECHECK_READ_MIBPS;
pub const MAX_RECHECK_READ_MIBPS: u64 = crate::session_persistence::MAX_RECHECK_READ_MIBPS;
pub const MIN_MAGNET_RESOLUTION_TIMEOUT_SECS: u64 =
    crate::session_persistence::MIN_MAGNET_RESOLUTION_TIMEOUT_SECS;
pub const MAX_MAGNET_RESOLUTION_TIMEOUT_SECS: u64 =
    crate::session_persistence::MAX_MAGNET_RESOLUTION_TIMEOUT_SECS;
pub const MIN_MAX_CONCURRENT_HANDSHAKES: u64 =
    crate::session_persistence::MIN_MAX_CONCURRENT_HANDSHAKES;
pub const MAX_MAX_CONCURRENT_HANDSHAKES: u64 =
    crate::session_persistence::MAX_MAX_CONCURRENT_HANDSHAKES;
pub const MIN_FASTRESUME_VALIDATION_DENOM: u64 =
    crate::session_persistence::MIN_FASTRESUME_VALIDATION_DENOM;
pub const MAX_FASTRESUME_VALIDATION_DENOM: u64 =
    crate::session_persistence::MAX_FASTRESUME_VALIDATION_DENOM;
/// `POST /torrents/limits` bounds.
pub const MIN_PEER_LIMIT: u64 = 1;
pub const MAX_PEER_LIMIT: u64 = 5000;
pub const MIN_CONCURRENT_INIT_LIMIT: u64 = 1;
pub const MAX_CONCURRENT_INIT_LIMIT: u64 = 32;

/// Session-wide Advanced knobs. `None` (or a missing field) means the default,
/// so a body that only carries the three original timeouts is still accepted.
///
/// Live knobs apply at once, to what starts next, and are saved when session
/// persistence is on: `connect_timeout_secs`, `read_write_timeout_secs`,
/// `keep_alive_secs` (seconds), `upload_slots` (per torrent started
/// afterwards) and `magnet_resolution_timeout_secs` (session default; a
/// per-add value still wins). Restart knobs are saved for the next start and
/// need persistence: `max_concurrent_handshakes` and
/// `fastresume_validation_denom` (0 skips probabilistic validation).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdvancedConfig {
    #[serde(default)]
    pub connect_timeout_secs: Option<u64>,
    #[serde(default)]
    pub read_write_timeout_secs: Option<u64>,
    #[serde(default)]
    pub keep_alive_secs: Option<u64>,
    #[serde(default)]
    pub upload_slots: Option<u64>,
    #[serde(default)]
    pub magnet_resolution_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_concurrent_handshakes: Option<u64>,
    #[serde(default)]
    pub fastresume_validation_denom: Option<u64>,
    #[serde(default)]
    pub concurrent_recheck_limit: Option<u64>,
    #[serde(default)]
    pub recheck_read_mibps: Option<u64>,
}

/// The restart knobs as saved for the next start.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdvancedRestartKnobs {
    pub max_concurrent_handshakes: Option<u64>,
    pub fastresume_validation_denom: Option<u64>,
}

/// `GET /session/advanced`: the knobs plus whether a restart is pending.
/// The three timeouts are the values in effect (including startup flags); the
/// other knobs are the saved values, null when at their default.
#[derive(Serialize)]
pub struct AdvancedStatus {
    #[serde(flatten)]
    pub config: AdvancedConfig,
    /// True when a saved restart knob differs from the one this process runs.
    pub restart_required: bool,
    /// The saved restart knobs, present only while `restart_required`.
    pub pending_restart: Option<AdvancedRestartKnobs>,
    /// False when session persistence is off, so restart knobs cannot be saved.
    pub can_save: bool,
}

fn secs_of(d: Option<Duration>) -> Option<u64> {
    d.map(|d| d.as_secs())
}

/// Check `value` against `min..=max`. `None` is the default and always passes.
/// The message names the field.
fn bounded(name: &str, value: Option<u64>, min: u64, max: u64) -> Result<Option<u64>> {
    match value {
        Some(v) if !(min..=max).contains(&v) => Err(ApiError::from((
            StatusCode::BAD_REQUEST,
            anyhow::anyhow!("{name} must be between {min} and {max}"),
        ))),
        other => Ok(other),
    }
}

/// Check every Advanced knob. Returns what to apply, or the first refusal.
fn validate_advanced(config: &AdvancedConfig) -> Result<AdvancedSettings> {
    Ok(AdvancedSettings {
        connect_timeout_secs: bounded(
            "connect_timeout_secs",
            config.connect_timeout_secs,
            MIN_CONNECT_TIMEOUT_SECS,
            MAX_CONNECT_TIMEOUT_SECS,
        )?,
        read_write_timeout_secs: bounded(
            "read_write_timeout_secs",
            config.read_write_timeout_secs,
            MIN_READ_WRITE_TIMEOUT_SECS,
            MAX_READ_WRITE_TIMEOUT_SECS,
        )?,
        keep_alive_secs: bounded(
            "keep_alive_secs",
            config.keep_alive_secs,
            MIN_KEEP_ALIVE_SECS,
            MAX_KEEP_ALIVE_SECS,
        )?,
        upload_slots: bounded(
            "upload_slots",
            config.upload_slots,
            MIN_UPLOAD_SLOTS,
            MAX_UPLOAD_SLOTS,
        )?,
        magnet_resolution_timeout_secs: bounded(
            "magnet_resolution_timeout_secs",
            config.magnet_resolution_timeout_secs,
            MIN_MAGNET_RESOLUTION_TIMEOUT_SECS,
            MAX_MAGNET_RESOLUTION_TIMEOUT_SECS,
        )?,
        max_concurrent_handshakes: bounded(
            "max_concurrent_handshakes",
            config.max_concurrent_handshakes,
            MIN_MAX_CONCURRENT_HANDSHAKES,
            MAX_MAX_CONCURRENT_HANDSHAKES,
        )?,
        fastresume_validation_denom: bounded(
            "fastresume_validation_denom",
            config.fastresume_validation_denom,
            MIN_FASTRESUME_VALIDATION_DENOM,
            MAX_FASTRESUME_VALIDATION_DENOM,
        )?,
        concurrent_recheck_limit: bounded(
            "concurrent_recheck_limit",
            config.concurrent_recheck_limit,
            MIN_CONCURRENT_RECHECK_LIMIT,
            MAX_CONCURRENT_RECHECK_LIMIT,
        )?,
        recheck_read_mibps: bounded(
            "recheck_read_mibps",
            config.recheck_read_mibps,
            MIN_RECHECK_READ_MIBPS,
            MAX_RECHECK_READ_MIBPS,
        )?,
    })
}

fn restart_knobs(settings: &AdvancedSettings) -> AdvancedRestartKnobs {
    AdvancedRestartKnobs {
        max_concurrent_handshakes: settings.max_concurrent_handshakes,
        fastresume_validation_denom: settings.fastresume_validation_denom,
    }
}

pub async fn h_get_advanced(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let session = state.api.session();
    let opts = session.peer_opts();
    let saved = session.saved_advanced();
    let saved_restart = restart_knobs(&saved);
    let restart_required = saved_restart != restart_knobs(&session.startup_advanced());
    Ok(Json(AdvancedStatus {
        config: AdvancedConfig {
            connect_timeout_secs: secs_of(opts.connect_timeout),
            read_write_timeout_secs: secs_of(opts.read_write_timeout),
            keep_alive_secs: secs_of(opts.keep_alive_interval),
            upload_slots: saved.upload_slots,
            magnet_resolution_timeout_secs: saved.magnet_resolution_timeout_secs,
            max_concurrent_handshakes: saved.max_concurrent_handshakes,
            fastresume_validation_denom: saved.fastresume_validation_denom,
            concurrent_recheck_limit: saved.concurrent_recheck_limit,
            recheck_read_mibps: saved.recheck_read_mibps,
        },
        restart_required,
        pending_restart: restart_required.then_some(saved_restart),
        can_save: session.has_persistence(),
    }))
}

/// Replace the Advanced knobs. Every value is checked first; a refused body
/// changes nothing. Live knobs apply at once and are saved when persistence is
/// on. A restart knob needs persistence: without it the live knobs still apply
/// and the answer is 409.
pub async fn h_set_advanced(
    State(state): State<ApiState>,
    Json(config): Json<AdvancedConfig>,
) -> axum::response::Response {
    let mut settings = match validate_advanced(&config) {
        Ok(settings) => settings,
        Err(err) => return err.into_response(),
    };
    let session = state.api.session();
    let persistent = session.has_persistence();
    let has_restart_knob = restart_knobs(&settings)
        != AdvancedRestartKnobs {
            max_concurrent_handshakes: None,
            fastresume_validation_denom: None,
        };
    if !persistent {
        // Nothing can be saved, so a restart knob must not linger in memory.
        settings.max_concurrent_handshakes = None;
        settings.fastresume_validation_denom = None;
    }
    session.set_advanced(settings);
    if !persistent && has_restart_knob {
        return ApiError::from((
            StatusCode::CONFLICT,
            "session persistence is off, so max_concurrent_handshakes and \
             fastresume_validation_denom cannot be saved for the next start; \
             the other settings were applied",
        ))
        .into_response();
    }
    if let Err(err) = session.persist_session_settings().await {
        tracing::warn!("could not save advanced settings: {err:#}");
        return ApiError::from(err).into_response();
    }
    let restart_required = persistent
        && restart_knobs(&session.saved_advanced()) != restart_knobs(&session.startup_advanced());
    Json(serde_json::json!({ "restart_required": restart_required })).into_response()
}

// --- Network settings (startup only) ---

/// Peer and discovery settings as the running process actually has them.
/// `encryption` is the peer protocol encryption mode (`disabled`, `prefer` or
/// `required`) the running session uses. A change applies to new connections
/// only; existing connections keep the mode they were made with.
/// `pex_enabled` is always true: peer exchange is part of the peer protocol and
/// has no flag. `http_api_listen` is the address this request arrived on, for
/// display only. `pending` holds values saved for the next start.
#[derive(Serialize)]
pub struct NetworkConfig {
    pub listen_ip: Option<String>,
    pub listen_port: Option<u16>,
    /// The port advertised to trackers, DHT and LSD. Null when the session has
    /// no listener and none was set. A change applies from the next announce
    /// and does not move the listener.
    pub announce_port: Option<u16>,
    pub dht_enabled: bool,
    pub pex_enabled: bool,
    pub lsd_enabled: bool,
    pub upnp_port_forward: bool,
    pub encryption: crate::EncryptionMode,
    /// The peer transport this process runs with: `tcp`, `utp` or `both`.
    /// A change is saved in `pending` and applies at the next start.
    pub peer_transport: crate::PeerTransport,
    /// How TCP and uTP peers share the rate limits: `prefer_tcp` or
    /// `peer_proportional`. A change applies at once.
    pub mixed_mode: crate::MixedModeAlgorithm,
    /// Anonymous mode (hidden client id, proxy forced). Applies at once.
    pub anonymous_mode: bool,
    /// Nothing is shared with peers. Writable, applies at once.
    pub disable_upload: bool,
    /// No tracker is contacted. Writable, applies at once.
    pub disable_trackers: bool,
    /// Forced tracker refresh interval, or null when trackers decide.
    /// Writable (0 clears it), applies at once.
    pub tracker_interval_secs: Option<u64>,
    /// Whether the UPnP media server is running. Writable, applies at once.
    pub upnp_server_enabled: bool,
    /// The name devices see. Null when this process has no media server.
    /// Writable (empty is the default name), applies at once.
    pub upnp_server_friendly_name: Option<String>,
    /// The interface peer, tracker and DHT sockets are bound to, or null for
    /// any. Writable: a change applies at once (WI-5566).
    pub bind_device: Option<String>,
    /// The local address the peer listener binds to, or null for the startup
    /// listen address. Writable, applies at once.
    pub bind_address: Option<String>,
    /// Link state of the bound interface and whether the kill switch is
    /// holding peer, tracker and DHT traffic back.
    pub bind_status: crate::session::BindStatus,
    pub http_api_listen: String,
    pub pending: Option<crate::session_persistence::NetworkSettings>,
    /// What this start did with the saved values: `applied`, `ignored`
    /// (`--ignore-saved-network`) or `fell_back` (they could not bind, so the
    /// startup flags were used). Null when nothing was saved at startup.
    pub pending_status: Option<crate::SavedNetworkStatus>,
    /// False when session persistence is off, so nothing can be saved.
    pub can_save: bool,
}

/// A write of the network settings. Deserialized leniently so an unknown or
/// forbidden field is still visible to the validator.
#[derive(Deserialize, Default)]
pub struct NetworkConfigUpdate {
    #[serde(default)]
    pub listen_ip: Option<String>,
    #[serde(default)]
    pub listen_port: Option<u16>,
    /// Port to advertise to trackers, DHT and LSD. Applies at once and is saved.
    #[serde(default)]
    pub announce_port: Option<u16>,
    #[serde(default)]
    pub dht_enabled: Option<bool>,
    #[serde(default)]
    pub pex_enabled: Option<bool>,
    #[serde(default)]
    pub lsd_enabled: Option<bool>,
    #[serde(default)]
    pub upnp_port_forward: Option<bool>,
    #[serde(default)]
    pub encryption: Option<String>,
    /// `tcp`, `utp` or `both`. Saved for the next start.
    #[serde(default)]
    pub peer_transport: Option<String>,
    /// `prefer_tcp` or `peer_proportional`. Applies at once and is saved.
    #[serde(default)]
    pub mixed_mode: Option<String>,
    #[serde(default)]
    pub anonymous_mode: Option<bool>,
    #[serde(default)]
    pub disable_upload: Option<bool>,
    #[serde(default)]
    pub disable_trackers: Option<bool>,
    /// 0 lets trackers decide; otherwise 30 to 86400.
    #[serde(default)]
    pub tracker_interval_secs: Option<u64>,
    #[serde(default)]
    pub upnp_server_enabled: Option<bool>,
    /// An empty string is the default name.
    #[serde(default)]
    pub upnp_server_friendly_name: Option<String>,
    /// Interface to bind to; an empty string means any. Applies at once.
    #[serde(default)]
    pub bind_device: Option<String>,
    /// Local address to bind the listener to; an empty string means any.
    /// Applies at once.
    #[serde(default)]
    pub bind_address: Option<String>,
    #[serde(default)]
    pub http_api_listen: Option<String>,
    #[serde(default)]
    pub disable_auth: Option<bool>,
    #[serde(default)]
    pub read_only: Option<bool>,
    /// Forget every saved value first, so the next start uses the startup
    /// flags. Other fields in the same body are then saved on top.
    #[serde(default)]
    pub reset: Option<bool>,
}

pub const MIN_TRACKER_INTERVAL_SECS: u64 = crate::session_persistence::MIN_TRACKER_INTERVAL_SECS;
pub const MAX_TRACKER_INTERVAL_SECS: u64 = crate::session_persistence::MAX_TRACKER_INTERVAL_SECS;
/// UPnP limits a friendly name to 64 characters.
pub const MAX_UPNP_FRIENDLY_NAME_CHARS: usize = 64;

/// The part of a write that applies to the running session at once. Returns
/// what is left, which needs a restart.
fn needs_restart(
    settings: &crate::session_persistence::NetworkSettings,
) -> crate::session_persistence::NetworkSettings {
    crate::session_persistence::NetworkSettings {
        encryption: None,
        mixed_mode: None,
        anonymous_mode: None,
        announce_port: None,
        disable_upload: None,
        disable_trackers: None,
        tracker_interval_secs: None,
        upnp_server_enabled: None,
        upnp_server_friendly_name: None,
        ..settings.clone()
    }
}

#[cfg(feature = "upnp-serve-adapter")]
fn upnp_server_state(session: &crate::Session) -> (bool, Option<String>) {
    (
        session.upnp_server_enabled(),
        session.upnp_server_friendly_name(),
    )
}

#[cfg(not(feature = "upnp-serve-adapter"))]
fn upnp_server_state(_session: &crate::Session) -> (bool, Option<String>) {
    (false, None)
}

#[cfg(feature = "upnp-serve-adapter")]
async fn set_upnp_server(
    session: &crate::Session,
    enabled: Option<bool>,
    friendly_name: Option<String>,
) -> anyhow::Result<()> {
    session.set_upnp_server(enabled, friendly_name).await
}

#[cfg(not(feature = "upnp-serve-adapter"))]
async fn set_upnp_server(
    _session: &crate::Session,
    _enabled: Option<bool>,
    _friendly_name: Option<String>,
) -> anyhow::Result<()> {
    anyhow::bail!("this build has no UPnP media server")
}

/// Check a network-settings write. Returns the settings to save for the next
/// start, or why the write was refused.
pub fn validate_network_update(
    update: &NetworkConfigUpdate,
) -> std::result::Result<crate::session_persistence::NetworkSettings, &'static str> {
    if update.http_api_listen.is_some()
        || update.disable_auth.is_some()
        || update.read_only.is_some()
    {
        return Err(
            "refusing to change the HTTP API bind address or authentication; \
                that would expose the web UI. Set --http-api-listen-addr at startup \
                and keep authentication on for any non-loopback bind",
        );
    }
    let encryption = match update.encryption.as_deref() {
        None => None,
        Some(raw) => Some(raw.parse::<crate::EncryptionMode>()?),
    };
    let peer_transport = match update.peer_transport.as_deref() {
        None => None,
        Some(raw) => Some(raw.parse::<crate::PeerTransport>()?),
    };
    let mixed_mode = match update.mixed_mode.as_deref() {
        None => None,
        Some(raw) => Some(raw.parse::<crate::MixedModeAlgorithm>()?),
    };
    if update.pex_enabled.is_some() {
        return Err("peer exchange is always on and cannot be turned off");
    }
    if update.listen_port == Some(0) {
        return Err("listen_port must be between 1 and 65535");
    }
    if update.announce_port == Some(0) {
        return Err("announce_port must be between 1 and 65535");
    }
    let listen_ip = match update.listen_ip.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) if raw.contains('%') => {
            return Err(
                "listen_ip cannot carry an IPv6 zone (%interface); give the address \
                 without it, or pick the interface with --bind-device",
            );
        }
        Some(raw) => Some(
            raw.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .map_err(|_| "listen_ip must be an IPv4 or IPv6 address")?,
        ),
    };
    if let Some(secs) = update.tracker_interval_secs
        && secs != 0
        && !(MIN_TRACKER_INTERVAL_SECS..=MAX_TRACKER_INTERVAL_SECS).contains(&secs)
    {
        return Err(
            "tracker_interval_secs must be 0 (the tracker decides) or between 30 and 86400",
        );
    }
    let upnp_server_friendly_name = match update.upnp_server_friendly_name.as_deref().map(str::trim)
    {
        Some(name)
            if name.chars().count() > MAX_UPNP_FRIENDLY_NAME_CHARS
                || name.chars().any(char::is_control) =>
        {
            return Err(
                "upnp_server_friendly_name must be at most 64 characters, without control characters",
            );
        }
        name => name.map(str::to_owned),
    };
    let settings = crate::session_persistence::NetworkSettings {
        listen_ip,
        listen_port: update.listen_port,
        dht_enabled: update.dht_enabled,
        lsd_enabled: update.lsd_enabled,
        upnp_port_forward: update.upnp_port_forward,
        encryption,
        peer_transport,
        mixed_mode,
        anonymous_mode: update.anonymous_mode,
        announce_port: update.announce_port,
        disable_upload: update.disable_upload,
        disable_trackers: update.disable_trackers,
        tracker_interval_secs: update.tracker_interval_secs,
        upnp_server_enabled: update.upnp_server_enabled,
        upnp_server_friendly_name,
    };
    if settings.is_empty()
        && update.reset != Some(true)
        && update.bind_device.is_none()
        && update.bind_address.is_none()
    {
        return Err("no network setting was given");
    }
    Ok(settings)
}

/// A runtime interface binding change: the new device and address, each
/// `None` for any. A field left out of the request keeps its current value.
#[derive(Debug, PartialEq, Eq)]
pub struct BindUpdate {
    pub device: Option<String>,
    pub address: Option<std::net::IpAddr>,
}

/// Check the `bind_device` / `bind_address` fields of a write. `Ok(None)`
/// when neither is present.
pub fn validate_bind_update(
    device: Option<&str>,
    address: Option<&str>,
    current_device: Option<String>,
    current_address: Option<std::net::IpAddr>,
) -> std::result::Result<Option<BindUpdate>, &'static str> {
    if device.is_none() && address.is_none() {
        return Ok(None);
    }
    let device = match device.map(str::trim) {
        None => current_device,
        Some("") => None,
        Some(name)
            if name.len() > 256
                || name.contains(['/', '\\'])
                || name.chars().any(char::is_control) =>
        {
            return Err("bind_device is not a valid interface name");
        }
        Some(name) => Some(name.to_owned()),
    };
    let address = match address.map(str::trim) {
        None => current_address,
        Some("") => None,
        Some(raw) if raw.contains('%') => {
            return Err(
                "bind_address cannot carry an IPv6 zone; pick the interface with bind_device",
            );
        }
        Some(raw) => {
            let ip = raw
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .map_err(|_| "bind_address must be an IPv4 or IPv6 address")?;
            Some(ip).filter(|ip| !ip.is_unspecified())
        }
    };
    Ok(Some(BindUpdate { device, address }))
}

/// Network interfaces the OS reports, with their addresses, for the bind
/// interface dropdown.
pub async fn h_get_network_interfaces() -> impl IntoResponse {
    Json(crate::session::list_interfaces())
}

pub async fn h_get_network(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let session = state.api.session();
    let listen = session.listen_addr();
    // Display only. The listener itself is not reachable from here, and this
    // handler never rebinds it.
    let http_api_listen = state
        .opts
        .web_ui_port
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let (upnp_server_enabled, upnp_server_friendly_name) = upnp_server_state(session);
    Ok(Json(NetworkConfig {
        listen_ip: listen.map(|addr| addr.ip().to_string()),
        listen_port: listen.map(|addr| addr.port()),
        announce_port: session.announce_port(),
        dht_enabled: session.dht_enabled(),
        pex_enabled: true,
        lsd_enabled: session.lsd_enabled(),
        upnp_port_forward: session.upnp_port_forward(),
        encryption: session.encryption_mode(),
        peer_transport: session.peer_transport(),
        mixed_mode: session.mixed_mode(),
        anonymous_mode: session.anonymous_mode(),
        disable_upload: session.upload_disabled(),
        disable_trackers: session.trackers_disabled(),
        tracker_interval_secs: secs_of(session.tracker_interval()),
        upnp_server_enabled,
        upnp_server_friendly_name,
        bind_device: session.bind_device_name(),
        bind_address: session.bind_status().address.map(|a| a.to_string()),
        bind_status: session.bind_status(),
        http_api_listen,
        pending: session.pending_network(),
        pending_status: session.saved_network_status(),
        can_save: session.has_persistence(),
    }))
}

pub async fn h_set_network(
    State(state): State<ApiState>,
    Json(update): Json<NetworkConfigUpdate>,
) -> axum::response::Response {
    // A request to move the HTTP API listener, or to turn authentication off,
    // is refused before any other field is looked at. Nothing is applied to
    // the running process: the values are saved for the next start.
    let settings = match validate_network_update(&update) {
        Ok(settings) => settings,
        Err(message) => return ApiError::from((StatusCode::BAD_REQUEST, message)).into_response(),
    };
    let session = state.api.session();
    let bind = match validate_bind_update(
        update.bind_device.as_deref(),
        update.bind_address.as_deref(),
        session.bind_device_name(),
        session.bind_status().address,
    ) {
        Ok(bind) => bind,
        Err(message) => return ApiError::from((StatusCode::BAD_REQUEST, message)).into_response(),
    };
    // The interface binding applies at once: listener, DHT, UDP trackers and
    // LSD restart on it. It is saved with the session settings.
    if let Some(bind) = bind {
        if let Err(e) = session.rebind(bind.device, bind.address).await {
            return ApiError::from((
                StatusCode::BAD_REQUEST,
                e.context("could not bind to the interface"),
            ))
            .into_response();
        }
        if settings.is_empty() && update.reset != Some(true) {
            return Json(serde_json::json!({
                "restart_required": false,
                "message": "Interface binding applied.",
                "bind_status": session.bind_status(),
            }))
            .into_response();
        }
    }
    // First of the rest, because it can fail: a refusal then leaves the other
    // settings as they were.
    if (settings.upnp_server_enabled.is_some() || settings.upnp_server_friendly_name.is_some())
        && let Err(e) = set_upnp_server(
            session,
            settings.upnp_server_enabled,
            settings.upnp_server_friendly_name.clone(),
        )
        .await
    {
        return ApiError::from((StatusCode::BAD_REQUEST, e)).into_response();
    }
    // These apply at once. Everything else is saved for the next start.
    if let Some(mode) = settings.encryption {
        session.set_encryption_mode(mode);
    }
    if let Some(mode) = settings.mixed_mode {
        session.set_mixed_mode(mode);
    }
    if let Some(anonymous) = settings.anonymous_mode {
        session.set_anonymous_mode(anonymous);
    }
    if let Some(port) = settings.announce_port.and_then(NonZeroU16::new) {
        session.set_announce_port(port);
    }
    if let Some(disabled) = settings.disable_upload {
        session.set_upload_disabled(disabled);
    }
    if let Some(disabled) = settings.disable_trackers {
        session.set_trackers_disabled(disabled);
    }
    if let Some(interval) = settings.tracker_interval() {
        session.set_tracker_interval(interval);
    }
    let restart_settings = needs_restart(&settings);
    let applies_now = restart_settings != settings;
    let restart_required = update.reset == Some(true) || !restart_settings.is_empty();
    if !session.has_persistence() && applies_now && !restart_required {
        return Json(serde_json::json!({
            "restart_required": false,
            "message": "Applied to the running session. Session persistence is off, so it is not saved for the next start.",
        }))
        .into_response();
    }
    if !session.has_persistence() {
        return ApiError::from((
            StatusCode::CONFLICT,
            "session persistence is off, so network settings cannot be saved for \
             the next start; set them with the startup flags instead",
        ))
        .into_response();
    }
    if update.reset == Some(true) {
        session.clear_pending_network();
    }
    if !settings.is_empty() {
        session.set_pending_network(settings);
    }
    if let Err(err) = session.persist_session_settings().await {
        tracing::warn!("could not save network settings: {err:#}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "could not save network settings" })),
        )
            .into_response();
    }
    let message = if session.pending_network().is_none() {
        "Saved network settings cleared. The next start uses the startup flags."
    } else if restart_required {
        "Network settings saved. Restart to apply them. Settings that can change \
         at runtime, such as the encryption mode, already apply."
    } else {
        "Saved. It applies now and after a restart."
    };
    Json(serde_json::json!({
        "restart_required": restart_required,
        "message": message,
    }))
    .into_response()
}

// --- Directory browsing ---

#[derive(Deserialize)]
pub struct BrowseQuery {
    pub path: Option<String>,
}

#[derive(Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Serialize)]
pub struct BrowseResponse {
    pub current: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
}

/// The folders the browser may show: the session's download folder and, when set, its
/// completed folder. Folders that do not exist are left out.
fn browse_roots(state: &ApiState) -> Vec<PathBuf> {
    std::iter::once(state.api.api_output_folder())
        .chain(state.api.api_completed_folder())
        .filter_map(|folder| PathBuf::from(folder).canonicalize().ok())
        .collect()
}

/// Resolves a browse request to a canonical directory inside one of `roots`. With no
/// path, the first root is used. Symlinks and `..` are resolved before the check, so
/// neither can step out of a root.
fn resolve_browse_path(requested: Option<PathBuf>, roots: &[PathBuf]) -> Result<PathBuf> {
    let path = match requested {
        Some(path) => path,
        None => roots
            .first()
            .cloned()
            .with_status_error(StatusCode::FORBIDDEN, "no download folder is configured")?,
    };

    let canonical = path
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("invalid path: {e}"))?;
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(ApiError::from((
            StatusCode::FORBIDDEN,
            "path is outside the download folders",
        )));
    }
    Ok(canonical)
}

pub async fn h_browse_directory(
    State(state): State<ApiState>,
    Query(query): Query<BrowseQuery>,
) -> Result<impl IntoResponse> {
    let roots = browse_roots(&state);
    let canonical = resolve_browse_path(query.path.map(PathBuf::from), &roots)?;

    // The parent is only offered while it is still inside a root.
    let parent = canonical
        .parent()
        .filter(|parent| roots.iter().any(|root| parent.starts_with(root)))
        .map(|p| p.to_string_lossy().into_owned());

    let mut entries = Vec::new();
    let read_dir =
        std::fs::read_dir(&canonical).map_err(|e| anyhow::anyhow!("cannot read directory: {e}"))?;

    for entry in read_dir.flatten() {
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        // Skip hidden files/dirs
        if name.starts_with('.') {
            continue;
        }
        let entry_path = entry.path();
        entries.push(DirEntry {
            name,
            path: entry_path.to_string_lossy().into_owned(),
            is_dir: file_type.is_dir(),
        });
    }

    // Sort: directories first, then alphabetically
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(Json(BrowseResponse {
        current: canonical.to_string_lossy().into_owned(),
        parent,
        entries,
    }))
}

// --- Proxy and IP filter (live) ---

#[derive(Serialize, Deserialize)]
pub struct ProxyConfigBody {
    /// `socks5://` or `http://` URL. A password in a POST is stored, never echoed.
    /// GET returns the same URL with the password replaced by `***`, or null.
    pub proxy_url: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct IpFilterBody {
    pub filter: String,
}

pub async fn h_get_proxy(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(ProxyConfigBody {
        proxy_url: state.api.session().proxy_url_redacted(),
    }))
}

pub async fn h_set_proxy(
    State(state): State<ApiState>,
    Json(body): Json<ProxyConfigBody>,
) -> axum::response::Response {
    let raw = body
        .proxy_url
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Err(err) = state.api.session().set_proxy_url(raw) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response();
    }
    if let Err(err) = state.api.session().persist_session_settings().await {
        tracing::warn!("could not save proxy: {err:#}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "could not save proxy" })),
        )
            .into_response();
    }
    // Peer TCP picks the proxy up live. Trackers, DHT, UDP trackers and LSD
    // keep the previous address until the process restarts. The URL is on disk,
    // so that restart still has it.
    Json(serde_json::json!({
        "restart_required": true,
        "message": "Proxy saved. Restart to apply it to trackers, DHT and local discovery. Peer connections use it immediately."
    })).into_response()
}

pub async fn h_get_ip_filter(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(IpFilterBody {
        filter: state.api.session().ip_filter_text(),
    }))
}

pub async fn h_set_ip_filter(
    State(state): State<ApiState>,
    Json(body): Json<IpFilterBody>,
) -> axum::response::Response {
    match state.api.session().set_ip_filter(&body.filter) {
        Ok(()) => Json(EmptyJsonResponse {}).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

// --- On-complete hook (auto-extract, command, webhook) ---

pub async fn h_get_on_complete(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(state.api.session().on_complete_hook()))
}

pub async fn h_set_on_complete(
    State(state): State<ApiState>,
    Json(body): Json<OnCompleteHook>,
) -> axum::response::Response {
    if let Some(url) = body.webhook_url.as_deref() {
        let url = url.trim();
        if !url.is_empty() && !url.starts_with("http://") && !url.starts_with("https://") {
            return ApiError::from((
                StatusCode::BAD_REQUEST,
                "webhook_url must use http:// or https://",
            ))
            .into_response();
        }
    }
    let session = state.api.session();
    session.set_on_complete_hook(body);
    if let Err(err) = session.persist_session_settings().await {
        tracing::warn!("could not save on_complete settings: {err:#}");
        return ApiError::from(err).into_response();
    }
    Json(EmptyJsonResponse {}).into_response()
}

// --- Let's Encrypt short-lived IP address certificate ---

pub async fn h_get_acme_ip_cert(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let settings = state.api.session().acme_ip_cert_settings();
    #[cfg(feature = "default-tls")]
    let status = state
        .opts
        .acme_manager
        .as_ref()
        .map(|m| m.status())
        .unwrap_or_default();
    let mut val = serde_json::to_value(settings).unwrap_or_else(|_| serde_json::json!({}));
    #[cfg(feature = "default-tls")]
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "status".to_owned(),
            serde_json::to_value(status).unwrap_or(serde_json::Value::Null),
        );
    }
    Ok(Json(val))
}

pub async fn h_set_acme_ip_cert(
    State(state): State<ApiState>,
    Json(body): Json<crate::session_persistence::AcmeIpCertSettings>,
) -> axum::response::Response {
    if let Err(msg) = body.validate() {
        return ApiError::from((StatusCode::BAD_REQUEST, anyhow::anyhow!(msg))).into_response();
    }
    let session = state.api.session();
    session.set_acme_ip_cert_settings(body);
    if let Err(err) = session.persist_session_settings().await {
        tracing::warn!("could not save acme_ip_cert settings: {err:#}");
        return ApiError::from(err).into_response();
    }
    #[cfg(feature = "default-tls")]
    if let Some(mgr) = state.opts.acme_manager.as_ref() {
        mgr.trigger();
    }
    Json(EmptyJsonResponse {}).into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn bind_update_validation() {
        use super::{BindUpdate, validate_bind_update};
        let cur_dev = Some("wg0".to_owned());
        let cur_addr = Some("10.8.0.2".parse().unwrap());
        // Absent fields: no change.
        assert_eq!(
            validate_bind_update(None, None, cur_dev.clone(), cur_addr),
            Ok(None)
        );
        // One field keeps the other.
        assert_eq!(
            validate_bind_update(Some(""), None, cur_dev.clone(), cur_addr),
            Ok(Some(BindUpdate {
                device: None,
                address: cur_addr
            }))
        );
        assert_eq!(
            validate_bind_update(None, Some("[::1]"), cur_dev.clone(), cur_addr),
            Ok(Some(BindUpdate {
                device: cur_dev.clone(),
                address: Some("::1".parse().unwrap())
            }))
        );
        // Unspecified means any.
        assert_eq!(
            validate_bind_update(None, Some("0.0.0.0"), None, None),
            Ok(Some(BindUpdate {
                device: None,
                address: None
            }))
        );
        assert!(validate_bind_update(Some("../etc"), None, None, None).is_err());
        assert!(validate_bind_update(Some("a\nb"), None, None, None).is_err());
        assert!(validate_bind_update(None, Some("fe80::1%eth0"), None, None).is_err());
        assert!(validate_bind_update(None, Some("nope"), None, None).is_err());
    }

    use std::path::Path;

    use super::*;

    fn canonical_roots(dirs: &[&Path]) -> Vec<PathBuf> {
        dirs.iter()
            .map(|dir| dir.canonicalize().expect("canonical test root"))
            .collect()
    }

    fn network_update(patch: impl FnOnce(&mut NetworkConfigUpdate)) -> NetworkConfigUpdate {
        let mut update = NetworkConfigUpdate::default();
        patch(&mut update);
        update
    }

    #[test]
    fn network_update_refuses_a_public_http_bind_without_auth() {
        let expose = network_update(|update| {
            update.http_api_listen = Some("0.0.0.0:3030".to_string());
            update.disable_auth = Some(true);
            update.listen_port = Some(6881);
        });
        let message = validate_network_update(&expose).unwrap_err();
        assert!(message.contains("expose the web UI"), "{message}");

        let bind_only = network_update(|update| {
            update.http_api_listen = Some("0.0.0.0:3030".to_string());
        });
        assert!(
            validate_network_update(&bind_only)
                .unwrap_err()
                .contains("expose the web UI")
        );

        let auth_off = network_update(|update| update.disable_auth = Some(true));
        assert!(
            validate_network_update(&auth_off)
                .unwrap_err()
                .contains("expose the web UI")
        );
    }

    #[test]
    fn network_update_round_trips_every_encryption_mode() {
        for mode in [
            crate::EncryptionMode::Disabled,
            crate::EncryptionMode::Prefer,
            crate::EncryptionMode::Required,
        ] {
            let update = network_update(|update| update.encryption = Some(mode.to_string()));
            let settings = validate_network_update(&update).expect("valid mode");
            assert_eq!(settings.encryption, Some(mode));
            // Case and surrounding whitespace do not matter.
            let loud = network_update(|update| {
                update.encryption = Some(format!(" {} ", mode).to_uppercase())
            });
            assert_eq!(
                validate_network_update(&loud)
                    .expect("valid mode")
                    .encryption,
                Some(mode)
            );
            // What the API reports is what the API accepts.
            assert_eq!(mode.to_string().parse::<crate::EncryptionMode>(), Ok(mode));
        }
    }

    #[test]
    fn network_update_refuses_unsupported_and_invalid_values() {
        let encryption = network_update(|update| update.encryption = Some("forced".to_string()));
        assert!(
            validate_network_update(&encryption)
                .unwrap_err()
                .contains("disabled, prefer, required")
        );
        let pex = network_update(|update| update.pex_enabled = Some(false));
        assert!(
            validate_network_update(&pex)
                .unwrap_err()
                .contains("peer exchange")
        );
        let port = network_update(|update| update.listen_port = Some(0));
        assert!(
            validate_network_update(&port)
                .unwrap_err()
                .contains("listen_port")
        );
        let ip = network_update(|update| update.listen_ip = Some("not-an-ip".to_string()));
        assert!(
            validate_network_update(&ip)
                .unwrap_err()
                .contains("listen_ip")
        );
        assert!(validate_network_update(&NetworkConfigUpdate::default()).is_err());
        let zone = network_update(|update| update.listen_ip = Some("fe80::1%eth0".to_string()));
        assert!(
            validate_network_update(&zone)
                .unwrap_err()
                .contains("IPv6 zone")
        );
    }

    async fn network_state(
        persist: Option<&Path>,
    ) -> (ApiState, std::sync::Arc<crate::Session>, tempfile::TempDir) {
        let output = tempfile::TempDir::new().unwrap();
        let session = crate::Session::new_with_opts(
            output.path().to_owned(),
            crate::SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                disable_local_service_discovery: true,
                persistence: persist.map(|folder| crate::SessionPersistenceConfig::Json {
                    folder: Some(folder.to_owned()),
                }),
                listen: Some(crate::ListenerOptions {
                    listen_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let api = crate::Api::new(
            session.clone(),
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let state = std::sync::Arc::new(crate::http_api::HttpApi::new(api, None));
        (state, session, output)
    }

    #[tokio::test]
    async fn set_network_without_persistence_is_a_conflict() {
        let (state, session, _output) = network_state(None).await;
        let update = network_update(|update| update.listen_port = Some(6881));
        let resp = h_set_network(State(state), Json(update)).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("persistence is off"));
        assert_eq!(session.pending_network(), None);
        session.stop().await;
    }

    #[tokio::test]
    async fn announce_port_applies_at_once_and_survives_a_reload() {
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let listen_port = session.listen_addr().unwrap().port();
        let update = network_update(|update| update.announce_port = Some(51_413));
        let resp = h_set_network(State(state.clone()), Json(update)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["restart_required"], false);
        assert_eq!(session.announce_port(), Some(51_413));

        let resp = h_get_network(State(state.clone())).await.unwrap();
        let got = body_json(resp.into_response()).await;
        assert_eq!(got["announce_port"], 51_413);
        assert_eq!(got["listen_port"], listen_port, "the listener stays put");

        let zero = network_update(|update| update.announce_port = Some(0));
        let resp = h_set_network(State(state), Json(zero)).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(session.announce_port(), Some(51_413));
        session.stop().await;
        drop(session);

        let (_state, session, _output) = network_state(Some(persist.path())).await;
        assert_eq!(session.announce_port(), Some(51_413));
        session.stop().await;
    }

    #[tokio::test]
    async fn announce_port_without_persistence_still_applies() {
        let (state, session, _output) = network_state(None).await;
        let update = network_update(|update| update.announce_port = Some(51_413));
        let resp = h_set_network(State(state), Json(update)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(session.announce_port(), Some(51_413));
        session.stop().await;
    }

    async fn post_queue(state: &ApiState, body: &str) -> StatusCode {
        let config: QueueConfig = serde_json::from_str(body).unwrap();
        h_set_queue(State(state.clone()), Json(config))
            .await
            .status()
    }

    #[tokio::test]
    async fn queue_min_free_disk_space_reads_writes_and_survives_a_reload() {
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let default = session.min_free_disk_space();
        assert!(default.is_some());

        // A body from a client that does not know the field leaves the guard on.
        let old = r#"{"max_active_downloads":2,"max_active_seeds":null}"#;
        assert_eq!(post_queue(&state, old).await, StatusCode::OK);
        assert_eq!(session.min_free_disk_space(), default);

        let set = r#"{"max_active_downloads":2,"min_free_disk_space":5000}"#;
        assert_eq!(post_queue(&state, set).await, StatusCode::OK);
        assert_eq!(session.min_free_disk_space(), Some(5000));
        let resp = h_get_queue(State(state.clone())).await.unwrap();
        let got = body_json(resp.into_response()).await;
        assert_eq!(got["min_free_disk_space"], 5000);
        assert_eq!(got["max_active_downloads"], 2);

        // A refused body changes nothing.
        let bad = r#"{"max_active_downloads":0,"min_free_disk_space":1}"#;
        assert_eq!(post_queue(&state, bad).await, StatusCode::BAD_REQUEST);
        assert_eq!(session.min_free_disk_space(), Some(5000));

        for off in [
            r#"{"min_free_disk_space":0}"#,
            r#"{"min_free_disk_space":null}"#,
        ] {
            session.set_min_free_disk_space(Some(5000));
            assert_eq!(post_queue(&state, off).await, StatusCode::OK);
            assert_eq!(session.min_free_disk_space(), None, "{off}");
        }
        let resp = h_get_queue(State(state)).await.unwrap();
        let got = body_json(resp.into_response()).await;
        assert_eq!(
            got.get("min_free_disk_space"),
            Some(&serde_json::Value::Null)
        );
        session.stop().await;
        drop(session);

        let (state, session, _output) = network_state(Some(persist.path())).await;
        assert_eq!(session.min_free_disk_space(), None, "off survives");
        let set = r#"{"min_free_disk_space":7000}"#;
        assert_eq!(post_queue(&state, set).await, StatusCode::OK);
        session.stop().await;
        drop((state, session));

        let (_state, session, _output) = network_state(Some(persist.path())).await;
        assert_eq!(session.min_free_disk_space(), Some(7000));
        session.stop().await;
    }

    #[test]
    fn network_update_checks_the_runtime_toggles() {
        for secs in [1, 29, 86_401] {
            let update = network_update(|u| u.tracker_interval_secs = Some(secs));
            assert!(validate_network_update(&update).is_err(), "{secs}");
        }
        for secs in [0, 30, 86_400] {
            let update = network_update(|u| u.tracker_interval_secs = Some(secs));
            let settings = validate_network_update(&update).unwrap();
            assert_eq!(settings.tracker_interval_secs, Some(secs));
            assert!(needs_restart(&settings).is_empty());
        }
        for name in ["x".repeat(65), "a\nb".to_owned()] {
            let update = network_update(|u| u.upnp_server_friendly_name = Some(name));
            assert!(validate_network_update(&update).is_err());
        }
        let update = network_update(|u| u.upnp_server_friendly_name = Some(" Attic ".to_owned()));
        assert_eq!(
            validate_network_update(&update)
                .unwrap()
                .upnp_server_friendly_name
                .as_deref(),
            Some("Attic")
        );
    }

    async fn network_json(state: &ApiState) -> serde_json::Value {
        body_json(
            h_get_network(State(state.clone()))
                .await
                .unwrap()
                .into_response(),
        )
        .await
    }

    #[tokio::test]
    async fn runtime_toggles_apply_at_once_and_survive_a_restart() {
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let net = network_json(&state).await;
        assert_eq!(net["disable_upload"], false);
        assert_eq!(net["disable_trackers"], false);
        assert_eq!(net["tracker_interval_secs"], serde_json::Value::Null);
        assert_eq!(net["upnp_server_enabled"], false);

        let on = network_update(|u| {
            u.disable_upload = Some(true);
            u.disable_trackers = Some(true);
            u.tracker_interval_secs = Some(120);
        });
        let resp = h_set_network(State(state.clone()), Json(on)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["restart_required"], false);
        assert!(session.upload_disabled());
        assert!(session.trackers_disabled());
        assert_eq!(session.tracker_interval(), Some(Duration::from_secs(120)));

        // A partial write leaves the others alone.
        let off = network_update(|u| u.disable_upload = Some(false));
        h_set_network(State(state.clone()), Json(off)).await;
        let net = network_json(&state).await;
        assert_eq!(net["disable_upload"], false);
        assert_eq!(net["disable_trackers"], true);
        assert_eq!(net["tracker_interval_secs"], 120);
        session.stop().await;

        let (state, session, _output) = network_state(Some(persist.path())).await;
        assert!(!session.upload_disabled());
        assert!(session.trackers_disabled());
        assert_eq!(session.tracker_interval(), Some(Duration::from_secs(120)));
        let clear = network_update(|u| u.tracker_interval_secs = Some(0));
        h_set_network(State(state), Json(clear)).await;
        assert_eq!(session.tracker_interval(), None);
        session.stop().await;
    }

    #[tokio::test]
    async fn runtime_toggles_apply_without_persistence() {
        let (state, session, _output) = network_state(None).await;
        let update = network_update(|u| u.disable_trackers = Some(true));
        let resp = h_set_network(State(state), Json(update)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(session.trackers_disabled());
        session.stop().await;
    }

    #[tokio::test]
    async fn a_refused_upnp_server_change_applies_and_saves_nothing() {
        // No HTTP server was set up, so there is nothing to serve media on.
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let update = network_update(|u| {
            u.upnp_server_enabled = Some(true);
            u.disable_upload = Some(true);
        });
        let resp = h_set_network(State(state), Json(update)).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(!session.upload_disabled());
        assert_eq!(session.pending_network(), None);
        session.stop().await;
    }

    #[tokio::test]
    async fn set_network_reset_clears_saved_values() {
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let save = network_update(|update| {
            update.listen_port = Some(6881);
            update.dht_enabled = Some(false);
        });
        let resp = h_set_network(State(state.clone()), Json(save)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(session.pending_network().unwrap().listen_port, Some(6881));

        let reset = network_update(|update| update.reset = Some(true));
        let resp = h_set_network(State(state), Json(reset)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("cleared"));
        assert_eq!(session.pending_network(), None);
        session.stop().await;
    }

    #[test]
    fn network_update_reset_alone_is_accepted() {
        let reset = network_update(|update| update.reset = Some(true));
        assert!(validate_network_update(&reset).unwrap().is_empty());
        let bracketed = network_update(|update| update.listen_ip = Some("[::1]".to_string()));
        assert_eq!(
            validate_network_update(&bracketed).unwrap().listen_ip,
            Some("::1".parse().unwrap())
        );
    }

    #[test]
    fn network_update_accepts_startup_settings() {
        let update = network_update(|update| {
            update.listen_ip = Some(" ::1 ".to_string());
            update.listen_port = Some(6881);
            update.dht_enabled = Some(false);
            update.lsd_enabled = Some(true);
            update.upnp_port_forward = Some(false);
        });
        let settings = validate_network_update(&update).unwrap();
        assert_eq!(settings.listen_ip, Some("::1".parse().unwrap()));
        assert_eq!(settings.listen_port, Some(6881));
        assert_eq!(settings.dht_enabled, Some(false));
        assert_eq!(settings.lsd_enabled, Some(true));
        assert_eq!(settings.upnp_port_forward, Some(false));
    }

    #[test]
    fn browse_defaults_to_first_root_and_allows_subdirectories() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let downloads = temp.path().join("downloads");
        std::fs::create_dir_all(downloads.join("movies")).expect("create folders");
        let roots = canonical_roots(&[&downloads]);

        assert_eq!(
            resolve_browse_path(None, &roots).expect("default"),
            roots[0]
        );
        let movies = resolve_browse_path(Some(downloads.join("movies")), &roots).expect("subdir");
        assert!(movies.ends_with("movies"));
    }

    #[test]
    fn browse_refuses_paths_outside_the_roots() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let downloads = temp.path().join("downloads");
        // Shares a string prefix with the root but is a different folder.
        let lookalike = temp.path().join("downloads-old");
        let secret = temp.path().join("secret");
        for dir in [&downloads, &lookalike, &secret] {
            std::fs::create_dir_all(dir).expect("create folders");
        }
        let roots = canonical_roots(&[&downloads]);

        assert!(resolve_browse_path(Some(PathBuf::from("/")), &roots).is_err());
        assert!(resolve_browse_path(Some(secret), &roots).is_err());
        assert!(resolve_browse_path(Some(lookalike), &roots).is_err());
        assert!(resolve_browse_path(Some(downloads.join("..")), &roots).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn browse_refuses_symlinks_that_leave_the_roots() {
        let temp = tempfile::tempdir().expect("temporary directory");
        let downloads = temp.path().join("downloads");
        let secret = temp.path().join("secret");
        std::fs::create_dir_all(&downloads).expect("create downloads");
        std::fs::create_dir_all(&secret).expect("create secret");
        std::os::unix::fs::symlink(&secret, downloads.join("escape")).expect("symlink");
        let roots = canonical_roots(&[&downloads]);

        assert!(resolve_browse_path(Some(downloads.join("escape")), &roots).is_err());
    }

    fn advanced(patch: impl FnOnce(&mut AdvancedConfig)) -> AdvancedConfig {
        let mut config = AdvancedConfig::default();
        patch(&mut config);
        config
    }

    /// Every knob with its bounds, as a setter and a getter on the body.
    type Knob = (&'static str, u64, u64, fn(&mut AdvancedConfig, Option<u64>));

    fn knobs() -> [Knob; 9] {
        [
            (
                "connect_timeout_secs",
                MIN_CONNECT_TIMEOUT_SECS,
                MAX_CONNECT_TIMEOUT_SECS,
                |c, v| c.connect_timeout_secs = v,
            ),
            (
                "read_write_timeout_secs",
                MIN_READ_WRITE_TIMEOUT_SECS,
                MAX_READ_WRITE_TIMEOUT_SECS,
                |c, v| c.read_write_timeout_secs = v,
            ),
            (
                "keep_alive_secs",
                MIN_KEEP_ALIVE_SECS,
                MAX_KEEP_ALIVE_SECS,
                |c, v| c.keep_alive_secs = v,
            ),
            (
                "upload_slots",
                MIN_UPLOAD_SLOTS,
                MAX_UPLOAD_SLOTS,
                |c, v| c.upload_slots = v,
            ),
            (
                "magnet_resolution_timeout_secs",
                MIN_MAGNET_RESOLUTION_TIMEOUT_SECS,
                MAX_MAGNET_RESOLUTION_TIMEOUT_SECS,
                |c, v| c.magnet_resolution_timeout_secs = v,
            ),
            (
                "max_concurrent_handshakes",
                MIN_MAX_CONCURRENT_HANDSHAKES,
                MAX_MAX_CONCURRENT_HANDSHAKES,
                |c, v| c.max_concurrent_handshakes = v,
            ),
            (
                "fastresume_validation_denom",
                MIN_FASTRESUME_VALIDATION_DENOM,
                MAX_FASTRESUME_VALIDATION_DENOM,
                |c, v| c.fastresume_validation_denom = v,
            ),
            (
                "concurrent_recheck_limit",
                MIN_CONCURRENT_RECHECK_LIMIT,
                MAX_CONCURRENT_RECHECK_LIMIT,
                |c, v| c.concurrent_recheck_limit = v,
            ),
            (
                "recheck_read_mibps",
                MIN_RECHECK_READ_MIBPS,
                MAX_RECHECK_READ_MIBPS,
                |c, v| c.recheck_read_mibps = v,
            ),
        ]
    }

    #[test]
    fn advanced_bounds_are_the_documented_ones() {
        let got: Vec<_> = knobs().iter().map(|k| (k.0, k.1, k.2)).collect();
        assert_eq!(
            got,
            vec![
                ("connect_timeout_secs", 1, 300),
                ("read_write_timeout_secs", 1, 600),
                ("keep_alive_secs", 1, 600),
                ("upload_slots", 1, 64),
                ("magnet_resolution_timeout_secs", 10, 900),
                ("max_concurrent_handshakes", 8, 512),
                ("fastresume_validation_denom", 0, 1000),
                ("concurrent_recheck_limit", 1, 32),
                ("recheck_read_mibps", 1, 100_000),
            ]
        );
        assert_eq!((MIN_PEER_LIMIT, MAX_PEER_LIMIT), (1, 5000));
        assert_eq!(
            (MIN_CONCURRENT_INIT_LIMIT, MAX_CONCURRENT_INIT_LIMIT),
            (1, 32)
        );
    }

    #[test]
    fn advanced_validation_accepts_min_max_null_and_refuses_outside() {
        for (name, min, max, set) in knobs() {
            // Null is the default and always passes.
            assert!(validate_advanced(&advanced(|c| set(c, None))).is_ok());
            // Both bounds are allowed.
            for ok in [min, max] {
                let settings = validate_advanced(&advanced(|c| set(c, Some(ok)))).unwrap();
                assert_eq!(
                    serde_json::to_value(settings).unwrap()[name],
                    serde_json::json!(ok),
                    "{name}={ok}"
                );
            }
            // One over the cap is refused with a 400 that names the field.
            let err = validate_advanced(&advanced(|c| set(c, Some(max + 1)))).unwrap_err();
            assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{name}");
            assert!(format!("{err}").contains(name), "{name}: {err}");
            // One under the minimum, where there is room below it.
            if min > 0 {
                let err = validate_advanced(&advanced(|c| set(c, Some(min - 1)))).unwrap_err();
                assert_eq!(err.status(), StatusCode::BAD_REQUEST, "{name}");
                assert!(format!("{err}").contains(name), "{name}: {err}");
            }
        }
    }

    #[test]
    fn advanced_body_decodes_old_three_field_and_empty_bodies() {
        let old: AdvancedConfig = serde_json::from_str(
            r#"{"connect_timeout_secs":10,"read_write_timeout_secs":null,"keep_alive_secs":120}"#,
        )
        .unwrap();
        assert_eq!(old.connect_timeout_secs, Some(10));
        assert_eq!(old.read_write_timeout_secs, None);
        assert_eq!(old.keep_alive_secs, Some(120));
        assert_eq!(old.upload_slots, None);
        assert_eq!(old.fastresume_validation_denom, None);
        assert!(validate_advanced(&old).is_ok());
        let empty: AdvancedConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, AdvancedConfig::default());
        let nulls: AdvancedConfig = serde_json::from_str(
            r#"{"upload_slots":null,"magnet_resolution_timeout_secs":null,
                "max_concurrent_handshakes":null,"fastresume_validation_denom":null}"#,
        )
        .unwrap();
        assert_eq!(nulls, AdvancedConfig::default());
    }

    async fn body_json(resp: axum::response::Response) -> serde_json::Value {
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null)
    }

    #[tokio::test]
    async fn set_advanced_applies_live_knobs_and_old_body_still_works() {
        let (state, session, _output) = network_state(None).await;
        // Old 3-field body.
        let resp = h_set_advanced(
            State(state.clone()),
            Json(advanced(|c| {
                c.connect_timeout_secs = Some(15);
                c.read_write_timeout_secs = Some(20);
                c.keep_alive_secs = Some(90);
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["restart_required"], false);
        assert_eq!(
            session.peer_opts().connect_timeout,
            Some(Duration::from_secs(15))
        );
        assert_eq!(session.upload_slots(), 4);
        assert_eq!(session.magnet_resolution_timeout_secs(), 120);

        // The new live knobs.
        let resp = h_set_advanced(
            State(state.clone()),
            Json(advanced(|c| {
                c.upload_slots = Some(64);
                c.magnet_resolution_timeout_secs = Some(10);
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(session.upload_slots(), 64);
        assert_eq!(session.magnet_resolution_timeout_secs(), 10);
        // A body without the timeouts clears them back to the engine default.
        assert_eq!(session.peer_opts().connect_timeout, None);

        // Null puts a knob back to its default.
        let resp = h_set_advanced(State(state.clone()), Json(advanced(|_| {}))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(session.upload_slots(), 4);
        assert_eq!(session.magnet_resolution_timeout_secs(), 120);

        // GET reports the live values.
        let resp = h_get_advanced(State(state)).await.unwrap().into_response();
        let got = body_json(resp).await;
        assert_eq!(got["restart_required"], false);
        assert_eq!(got["can_save"], false);
        assert!(got["pending_restart"].is_null());
        session.stop().await;
    }

    #[tokio::test]
    async fn set_advanced_refusal_changes_nothing_and_names_the_field() {
        let (state, session, _output) = network_state(None).await;
        let resp = h_set_advanced(
            State(state.clone()),
            Json(advanced(|c| c.upload_slots = Some(8))),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        // A good field next to a bad one is not half-applied.
        let resp = h_set_advanced(
            State(state),
            Json(advanced(|c| {
                c.upload_slots = Some(2);
                c.magnet_resolution_timeout_secs = Some(9);
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = body_json(resp).await;
        assert!(
            body["human_readable"]
                .as_str()
                .unwrap()
                .contains("magnet_resolution_timeout_secs")
        );
        assert_eq!(session.upload_slots(), 8);
        session.stop().await;
    }

    #[tokio::test]
    async fn set_advanced_restart_knob_without_persistence_is_a_conflict() {
        let (state, session, _output) = network_state(None).await;
        for patch in [
            (|c: &mut AdvancedConfig| c.max_concurrent_handshakes = Some(128))
                as fn(&mut AdvancedConfig),
            |c| c.fastresume_validation_denom = Some(0),
        ] {
            let resp = h_set_advanced(
                State(state.clone()),
                Json(advanced(|c| {
                    c.upload_slots = Some(16);
                    patch(c);
                })),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::CONFLICT);
            let body = body_json(resp).await;
            assert!(
                body["human_readable"]
                    .as_str()
                    .unwrap()
                    .contains("persistence is off")
            );
            // The live knob in the same body still applied.
            assert_eq!(session.upload_slots(), 16);
            assert_eq!(session.saved_advanced().max_concurrent_handshakes, None);
            assert_eq!(session.saved_advanced().fastresume_validation_denom, None);
        }
        session.stop().await;
    }

    #[tokio::test]
    async fn advanced_settings_round_trip_across_a_session_reload() {
        let persist = tempfile::TempDir::new().unwrap();
        let (state, session, _output) = network_state(Some(persist.path())).await;
        let resp = h_set_advanced(
            State(state.clone()),
            Json(AdvancedConfig {
                connect_timeout_secs: Some(31),
                read_write_timeout_secs: Some(32),
                keep_alive_secs: Some(33),
                upload_slots: Some(12),
                magnet_resolution_timeout_secs: Some(240),
                max_concurrent_handshakes: Some(200),
                fastresume_validation_denom: Some(0),
                concurrent_recheck_limit: Some(1),
                recheck_read_mibps: Some(25),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["restart_required"], true);
        // Saved restart knobs are pending, not running.
        assert_eq!(session.max_concurrent_handshakes(), 64);
        let got = body_json(
            h_get_advanced(State(state.clone()))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(got["restart_required"], true);
        assert_eq!(got["pending_restart"]["max_concurrent_handshakes"], 200);
        assert_eq!(got["pending_restart"]["fastresume_validation_denom"], 0);
        assert_eq!(got["can_save"], true);
        session.stop().await;

        // A new session over the same persistence folder.
        let output = tempfile::TempDir::new().unwrap();
        let session = crate::Session::new_with_opts(
            output.path().to_owned(),
            crate::SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                disable_local_service_discovery: true,
                persistence: Some(crate::SessionPersistenceConfig::Json {
                    folder: Some(persist.path().to_owned()),
                }),
                listen: Some(crate::ListenerOptions {
                    listen_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let opts = session.peer_opts();
        assert_eq!(opts.connect_timeout, Some(Duration::from_secs(31)));
        assert_eq!(opts.read_write_timeout, Some(Duration::from_secs(32)));
        assert_eq!(opts.keep_alive_interval, Some(Duration::from_secs(33)));
        assert_eq!(session.upload_slots(), 12);
        assert_eq!(session.magnet_resolution_timeout_secs(), 240);
        // The restart knobs are now the running ones.
        assert_eq!(session.max_concurrent_handshakes(), 200);
        assert_eq!(session.fastresume_validation_denom, Some(0));
        // The recheck knobs survived the restart.
        assert_eq!(session.get_concurrent_init_limit(), 1);
        assert_eq!(session.recheck_throttle.mibps(), Some(25));
        assert_eq!(
            session.saved_advanced(),
            session.startup_advanced(),
            "nothing is pending after the restart"
        );
        session.stop().await;
    }

    #[tokio::test]
    async fn update_limits_enforces_minimum_and_caps() {
        let (state, session, _output) = network_state(None).await;
        let limits = |peer: Option<usize>, init: Option<usize>| LimitsConfig {
            peer_limit: peer,
            concurrent_init_limit: init,
            ..Default::default()
        };
        // (peer_limit, concurrent_init_limit, status, field named in the refusal)
        let cases: [(Option<usize>, Option<usize>, StatusCode, &str); 9] = [
            (Some(1), Some(1), StatusCode::OK, ""),
            (Some(5000), Some(32), StatusCode::OK, ""),
            (None, None, StatusCode::OK, ""),
            (Some(0), None, StatusCode::BAD_REQUEST, "peer_limit"),
            (Some(5001), None, StatusCode::BAD_REQUEST, "peer_limit"),
            (
                None,
                Some(0),
                StatusCode::BAD_REQUEST,
                "concurrent_init_limit",
            ),
            (
                None,
                Some(33),
                StatusCode::BAD_REQUEST,
                "concurrent_init_limit",
            ),
            (
                Some(10),
                Some(33),
                StatusCode::BAD_REQUEST,
                "concurrent_init_limit",
            ),
            (Some(0), Some(5), StatusCode::BAD_REQUEST, "peer_limit"),
        ];
        for (peer, init, status, field) in cases {
            let before = (
                session.get_peer_limit(),
                session.get_concurrent_init_limit(),
            );
            let resp =
                h_update_session_ratelimits(State(state.clone()), Json(limits(peer, init))).await;
            assert_eq!(resp.status(), status, "{peer:?} {init:?}");
            if status == StatusCode::OK {
                assert_eq!(
                    session.get_peer_limit(),
                    peer.unwrap_or(before.0),
                    "{peer:?}"
                );
                assert_eq!(
                    session.get_concurrent_init_limit(),
                    init.unwrap_or(before.1),
                    "{init:?}"
                );
            } else {
                let body = body_json(resp).await;
                assert!(
                    body["human_readable"].as_str().unwrap().contains(field),
                    "{body}"
                );
                // A refusal changes nothing.
                assert_eq!(
                    (
                        session.get_peer_limit(),
                        session.get_concurrent_init_limit()
                    ),
                    before
                );
            }
        }
        session.stop().await;
    }

    #[test]
    fn browse_refuses_everything_when_no_root_exists() {
        let temp = tempfile::tempdir().expect("temporary directory");
        assert!(resolve_browse_path(None, &[]).is_err());
        assert!(resolve_browse_path(Some(temp.path().to_path_buf()), &[]).is_err());
    }

    /// The daemon's `AdvancedConfig` and the client's share one field set,
    /// pinned by the client's `advanced.json` fixture. A field the client sends
    /// that the daemon lacks would be dropped silently on save.
    #[test]
    fn advanced_config_field_set_matches_the_client_fixture() {
        use std::collections::BTreeSet;

        let keys = |value: serde_json::Value| -> BTreeSet<String> {
            value.as_object().unwrap().keys().cloned().collect()
        };
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rtbit-client/tests/fixtures/advanced.json");
        let text = std::fs::read_to_string(path).expect("client fixture");
        let fixture: serde_json::Value = serde_json::from_str(&text).unwrap();

        let daemon = keys(serde_json::to_value(AdvancedConfig::default()).unwrap());
        assert_eq!(daemon, keys(fixture.clone()), "daemon vs client fixture");
        assert!(!daemon.contains("peer_limit") && !daemon.contains("concurrent_init_limit"));

        // Every fixture key lands in a daemon field (none are dropped).
        let parsed: AdvancedConfig = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(keys(serde_json::to_value(parsed).unwrap()), keys(fixture));
    }
}
