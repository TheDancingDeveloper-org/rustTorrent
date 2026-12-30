use std::{net::SocketAddr, path::PathBuf, str::FromStr};

use anyhow::Context;
use axum::{
    extract::{Path, Query, State},
    response::IntoResponse,
};
use bytes::Bytes;
use http::{
    HeaderMap, HeaderName, HeaderValue, StatusCode,
    header::{CONTENT_DISPOSITION, CONTENT_TYPE},
};
use librtbit_core::magnet::Magnet;
use serde::{Deserialize, Serialize};

use super::ApiState;
#[cfg(feature = "swagger")]
use crate::api::{
    ApiAddTorrentResponse, EmptyJsonResponse, ReannounceResponse, RemoveTrackersResponse,
    TorrentDetailsResponse, TorrentListResponse,
};
use crate::{
    AddTorrent, ApiError, CreateTorrentOptions, SUPPORTED_SCHEMES,
    api::{ApiTorrentListOpts, Result, TorrentIdOrHash},
    api_error::{WithStatus, WithStatusError},
    http_api::timeout::Timeout,
    http_api_types::TorrentAddQueryParams,
    torrent_state::peer::stats::snapshot::{PeerStatsFilter, PeerStatsFilterState},
    type_aliases::BF,
};

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents",
    params(ApiTorrentListOpts),
    responses(
        (status = 200, description = "List of torrents", body = TorrentListResponse)
    )
))]
pub async fn h_torrents_list(
    State(state): State<ApiState>,
    Query(opts): Query<ApiTorrentListOpts>,
) -> impl IntoResponse {
    axum::Json(state.api.api_torrent_list_ext(opts))
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents",
    params(TorrentAddQueryParams),
    request_body(content = Vec<u8>, description = "Torrent file bytes, magnet link, or URL"),
    responses(
        (status = 200, description = "Torrent added successfully", body = ApiAddTorrentResponse)
    )
))]
pub async fn h_torrents_post(
    State(state): State<ApiState>,
    Query(params): Query<TorrentAddQueryParams>,
    Timeout(timeout): Timeout<600_000, 3_600_000>,
    data: Bytes,
) -> Result<impl IntoResponse> {
    let is_url = params.is_url;
    let content_layout = params
        .content_layout
        .as_deref()
        .map(super::qbit::ContentLayout::parse);
    let mut opts = params.into_add_torrent_options();
    let data = data.to_vec();
    let maybe_magnet = |data: &[u8]| -> bool {
        std::str::from_utf8(data)
            .ok()
            .and_then(|s| Magnet::parse(s).ok())
            .is_some()
    };
    let add = match is_url {
        Some(true) => {
            let url = String::from_utf8(data).context("invalid utf-8 for passed URL")?;
            crate::safe_fetch::check_remote_add_url(&url)?;
            AddTorrent::Url(url.into())
        }
        Some(false) => AddTorrent::TorrentFileBytes(data.into()),

        // Guess the format.
        None if SUPPORTED_SCHEMES
            .iter()
            .any(|s| data.starts_with(s.as_bytes()))
            || maybe_magnet(&data) =>
        {
            let url = String::from_utf8(data).context("invalid utf-8 for passed URL")?;
            crate::safe_fetch::check_remote_add_url(&url)?;
            AddTorrent::Url(url.into())
        }
        _ => AddTorrent::TorrentFileBytes(data.into()),
    };
    if let Some(layout) = content_layout {
        apply_native_content_layout(&mut opts, layout, &add, || state.api.api_output_folder());
    }
    tokio::time::timeout(timeout, state.api.api_add_torrent(add, Some(opts)))
        .await
        .context("timeout")?
        .map(axum::Json)
}

/// Native add `content_layout`: the save path is `output_folder` (else the
/// session default) and the layout decides whether the torrent gets its own
/// folder under it, as on the WebUI API v2 add.
pub(crate) fn apply_native_content_layout(
    opts: &mut crate::AddTorrentOptions,
    layout: super::qbit::ContentLayout,
    add: &AddTorrent<'_>,
    default_root: impl FnOnce() -> String,
) {
    let save_root = opts.output_folder.take().unwrap_or_else(default_root);
    opts.sub_folder = None;
    opts.output_folder_root_from_name = false;
    let single_file_name = match add {
        AddTorrent::TorrentFileBytes(bytes) => super::qbit::single_file_torrent_name(bytes),
        _ => None,
    };
    layout.apply(opts, &save_root, single_file_name.as_deref());
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent details", body = TorrentDetailsResponse)
    )
))]
pub async fn h_torrent_details(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_torrent_details(idx).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/haves",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Bitfield of pieces (SVG or binary depending on Accept header)")
    )
))]
pub async fn h_torrent_haves(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    headers: HeaderMap,
) -> Result<impl IntoResponse> {
    fn generate_svg(bits: &BF, len: u32) -> String {
        if len == 0 {
            return r#"<svg width="100%" height="100" xmlns="http://www.w3.org/2000/svg"></svg>"#
                .to_string();
        }

        const HAVE_COLOR: &str = "#22c55e";
        const MISSING_COLOR: &str = "#374151";

        let bit_width = 100.0 / len as f64;
        let mut svg_segments = String::new();

        let mut bits_iter = bits.iter().map(|b| *b).enumerate().peekable();

        while let Some((i, value)) = bits_iter.next() {
            let mut count = 1;

            // Peek ahead to find how many subsequent bits have the same value
            while let Some((_, next_value)) = bits_iter.peek() {
                if *next_value == value {
                    count += 1;
                    bits_iter.next();
                } else {
                    break;
                }
            }

            let color = if value { HAVE_COLOR } else { MISSING_COLOR };
            let x_pos = i as f64 * bit_width;
            let segment_width = count as f64 * bit_width;

            svg_segments.push_str(&format!(
                r#"<rect x="{:.4}%" y="0" width="{:.4}%" height="100%" fill="{}" />"#,
                x_pos, segment_width, color
            ));
        }

        format!(
            r#"<svg width="100%" height="20" viewBox="0 0 100 100" preserveAspectRatio="none" xmlns="http://www.w3.org/2000/svg">
                {}
            </svg>"#,
            svg_segments
        )
    }

    let (bf, len) = state.api.api_dump_haves(idx)?;

    // Check if binary format is requested
    let wants_binary = headers
        .get(http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("application/octet-stream"));

    if wants_binary {
        let bytes = bf.into_boxed_slice();
        Ok((
            [
                (
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                ),
                (
                    HeaderName::from_static("x-bitfield-len"),
                    HeaderValue::from_str(&len.to_string()).unwrap(),
                ),
            ],
            bytes,
        )
            .into_response())
    } else {
        let svg = generate_svg(&bf, len);
        Ok((
            [(CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"))],
            svg,
        )
            .into_response())
    }
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/stats",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent stats (v0, deprecated)")
    )
))]
pub async fn h_torrent_stats_v0(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_stats_v0(idx).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/stats/v1",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent stats (current)")
    )
))]
pub async fn h_torrent_stats_v1(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_stats_v1(idx).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/trackers",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Per-tracker announce status (seeders/leechers per tracker)")
    )
))]
pub async fn h_torrent_trackers(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_tracker_status(idx).map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::IntoParams))]
pub struct TorrentLogsQuery {
    /// Return only lines with a larger id; omit (or pass -1) for all retained lines.
    #[serde(default)]
    pub last_known_id: Option<i64>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/logs",
    params(("id" = String, Path, description = "Torrent ID or info hash"), TorrentLogsQuery),
    responses(
        (status = 200, description = "The torrent's recent log lines, oldest first, each with an increasing id")
    )
))]
pub async fn h_torrent_logs(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    Query(q): Query<TorrentLogsQuery>,
) -> Result<impl IntoResponse> {
    let after = q.last_known_id.and_then(|id| u64::try_from(id).ok());
    state.api.api_torrent_logs(idx, after).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/web_seeds",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "The torrent's web seed URLs")
    )
))]
pub async fn h_torrent_web_seeds(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_web_seeds(idx).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/peer_stats",
    params(
        ("id" = String, Path, description = "Torrent ID or info hash"),
        ("state" = Option<String>, Query, description = "Filter peer state (all or live)")
    ),
    responses(
        (status = 200, description = "Per-peer statistics")
    )
))]
pub async fn h_peer_stats(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    Query(filter): Query<PeerStatsFilter>,
) -> Result<impl IntoResponse> {
    state.api.api_peer_stats(idx, filter).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/pause",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent paused", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_pause(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_pause(idx)
        .await
        .map(axum::Json)
}

async fn h_torrent_queue_move(
    state: ApiState,
    idx: TorrentIdOrHash,
    mv: crate::session::QueueMove,
) -> Result<impl IntoResponse> {
    if state.api.session().is_restoring() {
        return Err(anyhow::Error::new(crate::error::SessionRestoring).into());
    }
    let id = state.api.mgr_handle(idx)?.id();
    state.api.session().move_in_queue(&[id], mv).await;
    Ok(axum::Json(crate::api::EmptyJsonResponse {}))
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/queue/top",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent moved to the top of the queue", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_queue_top(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    h_torrent_queue_move(state, idx, crate::session::QueueMove::Top).await
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/queue/up",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent moved up one place in the queue", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_queue_up(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    h_torrent_queue_move(state, idx, crate::session::QueueMove::Up).await
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/queue/down",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent moved down one place in the queue", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_queue_down(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    h_torrent_queue_move(state, idx, crate::session::QueueMove::Down).await
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/queue/bottom",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent moved to the bottom of the queue", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_queue_bottom(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    h_torrent_queue_move(state, idx, crate::session::QueueMove::Bottom).await
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/start",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent started", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_start(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_start(idx)
        .await
        .map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/recheck",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Full integrity check started", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_recheck(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_recheck(idx)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct AddTrackersRequest {
    trackers: Vec<String>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/trackers",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    request_body(content = AddTrackersRequest, description = "Tracker announce URLs to merge"),
    responses(
        (status = 200, description = "Trackers attached", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_add_trackers(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<AddTrackersRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_add_trackers(idx, req.trackers)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct RemoveTrackersRequest {
    trackers: Vec<String>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/trackers/remove",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    request_body(content = RemoveTrackersRequest, description = "Tracker announce URLs to remove"),
    responses(
        (status = 200, description = "Trackers removed; their announce loops stop", body = RemoveTrackersResponse)
    )
))]
pub async fn h_torrent_action_remove_trackers(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<RemoveTrackersRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_remove_trackers(idx, req.trackers)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct EditTrackerRequest {
    orig_url: String,
    new_url: String,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/trackers/edit",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    request_body(content = EditTrackerRequest, description = "Tracker URL to replace and its replacement"),
    responses(
        (status = 200, description = "Tracker replaced", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_edit_tracker(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<EditTrackerRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_edit_tracker(idx, req.orig_url, req.new_url)
        .await
        .map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/reannounce",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Announce loops woken for an immediate announce", body = ReannounceResponse)
    )
))]
pub async fn h_torrent_action_reannounce(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_torrent_action_reannounce(idx).map(axum::Json)
}

/// Body of the per-torrent toggle endpoints (`sequential`, `first_last_piece`,
/// `force_start`, `super_seeding`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct ToggleRequest {
    pub enabled: bool,
}

/// Which per-torrent toggle a [`h_torrent_set_toggle`] call changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorrentToggle {
    Sequential,
    FirstLastPiece,
    ForceStart,
    SuperSeeding,
}

async fn h_torrent_set_toggle(
    state: ApiState,
    idx: TorrentIdOrHash,
    toggle: TorrentToggle,
    enabled: bool,
) -> Result<axum::Json<serde_json::Value>> {
    let handle = state.api.mgr_handle(idx)?;
    let session = state.api.session();
    match toggle {
        TorrentToggle::Sequential => handle.set_sequential_download(enabled),
        TorrentToggle::FirstLastPiece => handle.set_first_last_piece_priority(enabled),
        TorrentToggle::SuperSeeding => handle
            .shared()
            .super_seeding
            .store(enabled, std::sync::atomic::Ordering::Relaxed),
        TorrentToggle::ForceStart => {
            session
                .set_force_start(&handle, enabled)
                .await
                .map_err(|err| ApiError::from(err.context("error setting force start")))?;
            return Ok(axum::Json(serde_json::json!({})));
        }
    }
    session.try_update_persistence_metadata(&handle).await;
    Ok(axum::Json(serde_json::json!({})))
}

/// `POST /torrents/{id}/sequential` — download pieces in order.
pub async fn h_torrent_set_sequential(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<ToggleRequest>,
) -> Result<impl IntoResponse> {
    h_torrent_set_toggle(state, idx, TorrentToggle::Sequential, req.enabled).await
}

/// `POST /torrents/{id}/first_last_piece` — fetch the first and last pieces first.
pub async fn h_torrent_set_first_last_piece(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<ToggleRequest>,
) -> Result<impl IntoResponse> {
    h_torrent_set_toggle(state, idx, TorrentToggle::FirstLastPiece, req.enabled).await
}

/// `POST /torrents/{id}/force_start` — run outside the queue limits.
pub async fn h_torrent_set_force_start(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<ToggleRequest>,
) -> Result<impl IntoResponse> {
    h_torrent_set_toggle(state, idx, TorrentToggle::ForceStart, req.enabled).await
}

/// `POST /torrents/{id}/super_seeding` — initial-seeding mode.
pub async fn h_torrent_set_super_seeding(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<ToggleRequest>,
) -> Result<impl IntoResponse> {
    h_torrent_set_toggle(state, idx, TorrentToggle::SuperSeeding, req.enabled).await
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/forget",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent forgotten (files kept)", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_forget(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_forget(idx)
        .await
        .map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/delete",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Torrent deleted (files removed)", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_delete(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_delete(idx)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct UpdateOnlyFilesRequest {
    only_files: Vec<usize>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/update_only_files",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    request_body(content = UpdateOnlyFilesRequest, description = "File indices to download"),
    responses(
        (status = 200, description = "File selection updated", body = EmptyJsonResponse)
    )
))]
pub async fn h_torrent_action_update_only_files(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<UpdateOnlyFilesRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_action_update_only_files(idx, &req.only_files.into_iter().collect())
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct SetFileIncludedRequest {
    included: bool,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/files/{index}/included",
    params(
        ("id" = String, Path, description = "Torrent ID or info hash"),
        ("index" = usize, Path, description = "File index"),
    ),
    request_body(content = SetFileIncludedRequest, description = "Whether the file is downloaded"),
    responses(
        (status = 200, description = "File selection updated", body = EmptyJsonResponse),
        (status = 400, description = "File index out of range or metadata not resolved")
    )
))]
pub async fn h_torrent_file_set_included(
    State(state): State<ApiState>,
    Path((idx, file_index)): Path<(TorrentIdOrHash, usize)>,
    axum::Json(req): axum::Json<SetFileIncludedRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_file_set_included(idx, file_index, req.included)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
#[cfg_attr(feature = "swagger", derive(utoipa::ToSchema))]
pub struct SetFilePriorityRequest {
    priority: u8,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/files/{index}/priority",
    params(
        ("id" = String, Path, description = "Torrent ID or info hash"),
        ("index" = usize, Path, description = "File index"),
    ),
    request_body(content = SetFilePriorityRequest, description = "File priority: 0, 1, 6, or 7"),
    responses(
        (status = 200, description = "File priority updated", body = EmptyJsonResponse),
        (status = 400, description = "File index or priority is invalid")
    )
))]
pub async fn h_torrent_file_set_priority(
    State(state): State<ApiState>,
    Path((idx, file_index)): Path<(TorrentIdOrHash, usize)>,
    axum::Json(req): axum::Json<SetFilePriorityRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_torrent_file_set_priority(idx, file_index, req.priority)
        .await
        .map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/stats",
    responses(
        (status = 200, description = "Global session stats")
    )
))]
pub async fn h_session_stats(State(state): State<ApiState>) -> impl IntoResponse {
    axum::Json(state.api.api_session_stats())
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/peer_stats/prometheus",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Per-peer stats in Prometheus format", body = String)
    )
))]
pub async fn h_peer_stats_prometheus(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;

    let live = handle
        .live()
        .with_status_error(StatusCode::PRECONDITION_FAILED, "torrent is not live")?;

    let peer_stats = live.per_peer_stats_snapshot(PeerStatsFilter {
        state: PeerStatsFilterState::Live,
    });

    let mut buf = String::new();

    const NAME: &str = "rtbit_peer_fetched_bytes";

    use core::fmt::Write;
    writeln!(&mut buf, "# TYPE {NAME} counter").unwrap();
    for (addr, stats) in peer_stats.peers.iter() {
        // Filter out useless peers that never sent us much.
        const THRESHOLD: u64 = 1024 * 1024;
        if stats.counters.fetched_bytes >= THRESHOLD {
            writeln!(
                &mut buf,
                "{NAME}{{addr=\"{addr}\"}} {}",
                stats.counters.fetched_bytes - THRESHOLD
            )
            .unwrap();
        }
    }

    Ok(buf)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/torrents/{id}/metadata",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    responses(
        (status = 200, description = "Download .torrent file", content_type = "application/x-bittorrent")
    )
))]
pub async fn h_metadata(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;

    let (filename, bytes) = handle
        .with_metadata(|meta| {
            (
                meta.info
                    .name_or_else(|| format!("torrent_{idx}"))
                    .into_owned(),
                meta.torrent_bytes.clone(),
            )
        })
        .map_err(ApiError::from)?;

    Ok((
        [(
            http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}.torrent\""),
        )],
        bytes,
    ))
}

#[derive(Serialize)]
struct AddPeersResult {
    added: usize,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/{id}/add_peers",
    params(("id" = String, Path, description = "Torrent ID or info hash")),
    request_body(content = String, description = "Newline-delimited peer socket addresses"),
    responses(
        (status = 200, description = "Peers added")
    )
))]
pub async fn h_add_peers(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    body: Bytes,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    let live = handle.live().ok_or(crate::Error::TorrentIsNotLive)?;

    let body =
        std::str::from_utf8(&body).with_status_error(StatusCode::BAD_REQUEST, "invalid utf-8")?;

    let addrs = body
        .split('\n')
        .filter_map(|s| SocketAddr::from_str(s).ok());

    let mut count = 0;
    for addr in addrs {
        if live.add_peer_if_not_seen_from(addr, crate::torrent_state::peer::PeerSource::Manual)? {
            count += 1;
        }
    }

    Ok(axum::Json(AddPeersResult { added: count }))
}

#[derive(Deserialize, Debug)]
pub struct WebSeedsRequest {
    pub urls: Vec<String>,
}

#[derive(Deserialize, Debug)]
pub struct EditWebSeedRequest {
    pub orig_url: String,
    pub new_url: String,
}

/// `POST /torrents/{id}/web_seeds` — add HTTP sources (BEP 19).
pub async fn h_add_web_seeds(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<WebSeedsRequest>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    state
        .api
        .session()
        .add_web_seeds(&handle, req.urls)
        .await
        .with_status(StatusCode::BAD_REQUEST)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse {}))
}

/// `POST /torrents/{id}/web_seeds/remove`
pub async fn h_remove_web_seeds(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<WebSeedsRequest>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    let removed = state
        .api
        .session()
        .remove_web_seeds(&handle, &req.urls)
        .await
        .with_status(StatusCode::BAD_REQUEST)?;
    Ok(axum::Json(serde_json::json!({ "removed": removed })))
}

/// `POST /torrents/{id}/web_seeds/edit`
pub async fn h_edit_web_seed(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<EditWebSeedRequest>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    state
        .api
        .session()
        .edit_web_seed(&handle, &req.orig_url, &req.new_url)
        .await
        .with_status(StatusCode::BAD_REQUEST)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse {}))
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct BannedPeers {
    pub ips: Vec<std::net::IpAddr>,
}

#[derive(Serialize, Debug)]
pub struct BanPeersResult {
    pub changed: usize,
}

/// Parse `ip` or `ip:port` entries; the port is ignored.
fn parse_ban_ips(entries: &[String]) -> Result<Vec<std::net::IpAddr>> {
    entries
        .iter()
        .map(|raw| {
            let raw = raw.trim();
            raw.parse::<SocketAddr>()
                .map(|a| a.ip())
                .or_else(|_| raw.parse::<std::net::IpAddr>())
                .with_status_error(StatusCode::BAD_REQUEST, "invalid IP address")
        })
        .collect()
}

#[derive(Deserialize, Debug)]
pub struct BanPeersRequest {
    pub peers: Vec<String>,
}

/// `GET /peers/banned` — manually banned IPs.
pub async fn h_banned_peers(State(state): State<ApiState>) -> impl IntoResponse {
    axum::Json(BannedPeers {
        ips: state.api.session().banned_peers(),
    })
}

/// `POST /peers/ban` — ban IPs, drop their live connections and save the list.
pub async fn h_ban_peers(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BanPeersRequest>,
) -> Result<impl IntoResponse> {
    let ips = parse_ban_ips(&req.peers)?;
    let session = state.api.session();
    let changed = session.ban_peers(ips);
    if changed > 0 {
        session
            .persist_session_settings()
            .await
            .context("error saving peer bans")?;
    }
    Ok(axum::Json(BanPeersResult { changed }))
}

/// `POST /peers/unban` — lift bans and save the list.
pub async fn h_unban_peers(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BanPeersRequest>,
) -> Result<impl IntoResponse> {
    let ips = parse_ban_ips(&req.peers)?;
    let session = state.api.session();
    let changed = session.unban_peers(ips);
    if changed > 0 {
        session
            .persist_session_settings()
            .await
            .context("error saving peer bans")?;
    }
    Ok(axum::Json(BanPeersResult { changed }))
}

#[derive(Default, Deserialize, Debug)]
enum CreateTorrentOutput {
    #[default]
    #[serde(rename = "magnet")]
    Magnet,
    #[serde(rename = "torrent")]
    Torrent,
}

#[derive(Default, Deserialize, Debug)]
pub struct HttpCreateTorrentOptions {
    #[serde(default)]
    output: CreateTorrentOutput,
    #[serde(default)]
    trackers: Vec<String>,
    name: Option<String>,
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/torrents/create",
    request_body(content = String, description = "Local folder path to create torrent from"),
    responses(
        (status = 200, description = "Torrent created and seeding")
    )
))]
pub async fn h_create_torrent(
    State(state): State<ApiState>,
    axum_extra::extract::Query(opts): axum_extra::extract::Query<HttpCreateTorrentOptions>,
    body: Bytes,
) -> Result<impl IntoResponse> {
    if !state.opts.allow_create {
        return Err((
            StatusCode::FORBIDDEN,
            "creating torrents not allowed. Enable through CLI options",
        )
            .into());
    }

    let path = std::path::Path::new(
        std::str::from_utf8(body.as_ref())
            .with_status_error(StatusCode::BAD_REQUEST, "invalid utf-8")?,
    );

    let create_opts = CreateTorrentOptions {
        name: opts.name.as_deref(),
        trackers: opts.trackers,
        ..Default::default()
    };

    let (torrent, handle) = state
        .api
        .session()
        .create_and_serve_torrent(path, create_opts)
        .await?;

    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&handle.id().to_string()) {
        headers.insert("torrent-id", v);
    }
    if let Ok(v) = HeaderValue::from_str(&torrent.info_hash().as_string()) {
        headers.insert("torrent-info-hash", v);
    }

    match opts.output {
        CreateTorrentOutput::Magnet => {
            let magnet = torrent.as_magnet();
            Ok(magnet.to_string().into_response())
        }
        CreateTorrentOutput::Torrent => {
            let name = torrent
                .as_info()
                .info
                .data
                .name
                .as_ref()
                .map(|n| String::from_utf8_lossy(n.as_ref()))
                .unwrap_or("torrent".into());

            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/x-bittorrent"),
            );

            if let Ok(h) =
                HeaderValue::from_str(&format!("attachment; filename=\"{name}.torrent\""))
            {
                headers.insert(CONTENT_DISPOSITION, h);
            }

            Ok((headers, torrent.as_bytes()?).into_response())
        }
    }
}

#[derive(Deserialize)]
pub struct CreateOrEditCategoryRequest {
    pub name: String,
    pub save_path: Option<PathBuf>,
    /// Incomplete-download directory for the category's torrents.
    #[serde(default)]
    pub download_path: Option<PathBuf>,
    #[serde(default)]
    pub ratio_limit: Option<f64>,
    #[serde(default)]
    pub seeding_time_limit: Option<u64>,
    #[serde(default)]
    pub inactive_seeding_time_limit: Option<u64>,
    /// What to do at the limit; `null` defers to the global setting.
    #[serde(default)]
    pub share_limit_action: Option<crate::session::ShareLimitAction>,
}

#[derive(Deserialize)]
pub struct SetTorrentCategoryRequest {
    pub category: Option<String>,
}

#[derive(Deserialize)]
pub struct BulkCategoryRequest {
    pub ids: Vec<u64>,
    pub category: Option<String>,
}

#[derive(Deserialize)]
pub struct BulkTagsRequest {
    pub ids: Vec<u64>,
    pub tags: Vec<String>,
}

#[derive(Serialize)]
pub struct BulkEditFailure {
    pub id: u64,
    pub error: String,
}

#[derive(Serialize)]
pub struct BulkEditResponse {
    pub failures: Vec<BulkEditFailure>,
}

pub async fn h_bulk_set_torrent_category(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BulkCategoryRequest>,
) -> impl IntoResponse {
    let mut failures = Vec::new();
    for raw_id in req.ids {
        let id = match usize::try_from(raw_id) {
            Ok(id) => id,
            Err(_) => {
                return (StatusCode::BAD_REQUEST, "torrent id is out of range").into_response();
            }
        };
        if let Err(error) = state
            .api
            .api_set_torrent_category(TorrentIdOrHash::Id(id), req.category.clone())
            .await
        {
            failures.push(BulkEditFailure {
                id: raw_id,
                error: format!("{error:#}"),
            });
        }
    }
    axum::Json(BulkEditResponse { failures }).into_response()
}

#[derive(Clone, Copy)]
enum BulkTagEdit {
    Add,
    Remove,
    Set,
}

async fn bulk_edit_torrent_tags(
    state: &ApiState,
    req: BulkTagsRequest,
    edit: BulkTagEdit,
) -> axum::response::Response {
    if req.ids.len() > crate::api::MAX_BULK_IDS {
        return (
            StatusCode::BAD_REQUEST,
            "too many torrent ids (1000 at most per request)",
        )
            .into_response();
    }
    // Reject bad names once, up front, rather than as a failure per torrent.
    if !matches!(edit, BulkTagEdit::Remove)
        && let Err(error) = crate::api::validate_new_tags(&req.tags)
    {
        return error.into_response();
    }
    let mut failures = Vec::new();
    for raw_id in req.ids {
        let id = match usize::try_from(raw_id) {
            Ok(id) => id,
            Err(_) => {
                return (StatusCode::BAD_REQUEST, "torrent id is out of range").into_response();
            }
        };
        let idx = TorrentIdOrHash::Id(id);
        let result = match edit {
            BulkTagEdit::Add => state.api.api_add_torrent_tags(idx, &req.tags).await,
            BulkTagEdit::Remove => state.api.api_remove_torrent_tags(idx, &req.tags).await,
            BulkTagEdit::Set => state.api.api_set_torrent_tags(idx, &req.tags).await,
        };
        if let Err(error) = result {
            failures.push(BulkEditFailure {
                id: raw_id,
                error: format!("{error:#}"),
            });
        }
    }
    axum::Json(BulkEditResponse { failures }).into_response()
}

pub async fn h_bulk_add_torrent_tags(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BulkTagsRequest>,
) -> impl IntoResponse {
    bulk_edit_torrent_tags(&state, req, BulkTagEdit::Add).await
}

pub async fn h_bulk_remove_torrent_tags(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BulkTagsRequest>,
) -> impl IntoResponse {
    bulk_edit_torrent_tags(&state, req, BulkTagEdit::Remove).await
}

/// Replace each listed torrent's tag set.
pub async fn h_bulk_set_torrent_tags(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<BulkTagsRequest>,
) -> impl IntoResponse {
    bulk_edit_torrent_tags(&state, req, BulkTagEdit::Set).await
}

#[derive(Deserialize)]
pub struct TagNamesRequest {
    pub tags: Vec<String>,
}

#[derive(Deserialize)]
pub struct RenameTagRequest {
    pub from: String,
    pub to: String,
}

/// Register tags without assigning them to any torrent.
pub async fn h_create_tags(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<TagNamesRequest>,
) -> Result<impl IntoResponse> {
    state.api.api_create_tags(&req.tags).await.map(axum::Json)
}

/// Unregister tags and strip them from every torrent carrying them.
pub async fn h_delete_tags(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<TagNamesRequest>,
) -> Result<impl IntoResponse> {
    state.api.api_delete_tags(&req.tags).await.map(axum::Json)
}

pub async fn h_rename_tag(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<RenameTagRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_rename_tag(&req.from, &req.to)
        .await
        .map(axum::Json)
}

pub async fn h_list_tags(State(state): State<ApiState>) -> impl IntoResponse {
    axum::Json(state.api.api_list_tags())
}

pub async fn h_list_categories(State(state): State<ApiState>) -> impl IntoResponse {
    axum::Json(state.api.api_list_categories())
}

pub async fn h_create_or_edit_category(
    State(state): State<ApiState>,
    axum::Json(req): axum::Json<CreateOrEditCategoryRequest>,
) -> Result<impl IntoResponse> {
    let name = req.name.clone();
    state
        .api
        .api_create_or_edit_category(
            req.name,
            req.save_path,
            crate::session::ShareLimits {
                max_ratio: req.ratio_limit,
                max_seeding_time: req.seeding_time_limit.map(std::time::Duration::from_secs),
                max_inactive_seeding_time: req
                    .inactive_seeding_time_limit
                    .map(std::time::Duration::from_secs),
                action: req.share_limit_action,
            },
        )
        .await?;
    state
        .api
        .api_set_category_download_path(&name, req.download_path)
        .await
        .map(axum::Json)
}

pub async fn h_delete_category(
    State(state): State<ApiState>,
    Path(name): Path<String>,
) -> Result<impl IntoResponse> {
    state.api.api_remove_category(&name).await.map(axum::Json)
}

pub async fn h_set_torrent_category(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<SetTorrentCategoryRequest>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_set_torrent_category(idx, req.category)
        .await
        .map(axum::Json)
}

#[derive(Deserialize)]
pub struct SetTorrentLocationRequest {
    pub location: String,
}

pub async fn h_set_torrent_location(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<SetTorrentLocationRequest>,
) -> Result<impl IntoResponse> {
    let location = req.location.trim();
    if location.is_empty() {
        return Err(anyhow::anyhow!("location is required").into());
    }
    let location = PathBuf::from(location);
    state.api.validate_download_location(&location)?;
    let handle = state.api.mgr_handle(idx)?;
    // Live torrents move too; a cross-filesystem copy runs in the background
    // and shows in the stats as `moving`.
    state
        .api
        .session()
        .move_torrent(&handle, location)
        .await
        .with_status(StatusCode::CONFLICT)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse::default()))
}

#[derive(Deserialize)]
pub struct SetTorrentSavePathRequest {
    /// The folder to keep the torrent in. A multi-file torrent keeps its own
    /// subfolder inside it.
    pub path: String,
}

pub async fn h_set_torrent_save_path(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<SetTorrentSavePathRequest>,
) -> Result<impl IntoResponse> {
    let folder = req.path.trim();
    if folder.is_empty() {
        return Err(anyhow::anyhow!("path is required").into());
    }
    let folder = PathBuf::from(folder);
    state.api.validate_download_location(&folder)?;
    let handle = state.api.mgr_handle(idx)?;
    let session = state.api.session();
    session
        .move_torrent(&handle, session.folder_within(&handle, &folder))
        .await
        .with_status(StatusCode::CONFLICT)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse::default()))
}

#[derive(Deserialize)]
pub struct SetTorrentDownloadPathRequest {
    /// The incomplete-download directory; `null` or empty clears it.
    #[serde(default)]
    pub path: Option<String>,
}

pub async fn h_set_torrent_download_path(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<SetTorrentDownloadPathRequest>,
) -> Result<impl IntoResponse> {
    let path = req
        .path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    if let Some(path) = &path {
        state.api.validate_download_location(path)?;
    }
    let handle = state.api.mgr_handle(idx)?;
    state
        .api
        .session()
        .set_download_path(&handle, path)
        .await
        .with_status(StatusCode::CONFLICT)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse::default()))
}

#[derive(Deserialize)]
pub struct SetAutoManagementRequest {
    pub enabled: bool,
}

pub async fn h_set_torrent_auto_management(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<SetAutoManagementRequest>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    state
        .api
        .session()
        .set_auto_management(&handle, req.enabled)
        .await
        .with_status(StatusCode::CONFLICT)?;
    Ok(axum::Json(crate::api::EmptyJsonResponse::default()))
}

#[derive(Deserialize)]
pub struct RenameTorrentRequest {
    pub name: String,
}

pub async fn h_rename_torrent(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(req): axum::Json<RenameTorrentRequest>,
) -> Result<impl IntoResponse> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(anyhow::anyhow!("name is required").into());
    }
    state
        .api
        .mgr_handle(idx)?
        .set_display_name(Some(name.to_owned()));
    Ok(axum::Json(crate::api::EmptyJsonResponse::default()))
}

pub async fn h_get_torrent_rate_limits(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    state.api.api_torrent_rate_limits(idx).map(axum::Json)
}

/// Global seed limits the Seeding tab reads and writes. `null` disables a limit.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
pub struct SeedLimitsBody {
    pub ratio_limit: Option<f64>,
    pub time_limit_secs: Option<u64>,
    /// Seconds without transfer before the limit acts. Omitted on a per-torrent
    /// write keeps the torrent's current value; `0` disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_time_limit_secs: Option<u64>,
    /// What to do at the limit: `stop`, `remove`, `remove_with_files` or
    /// `super_seed`. `null` defers (per torrent: to the category and global
    /// setting; globally: stop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<crate::session::ShareLimitAction>,
}

impl From<crate::session::ShareLimits> for SeedLimitsBody {
    fn from(limits: crate::session::ShareLimits) -> Self {
        Self {
            ratio_limit: limits.max_ratio,
            time_limit_secs: limits.max_seeding_time.map(|d| d.as_secs()),
            inactive_time_limit_secs: limits.max_inactive_seeding_time.map(|d| d.as_secs()),
            action: limits.action,
        }
    }
}

impl From<SeedLimitsBody> for crate::session::ShareLimits {
    fn from(body: SeedLimitsBody) -> Self {
        use std::time::Duration;
        Self {
            max_ratio: body.ratio_limit.filter(|ratio| *ratio > 0.0),
            max_seeding_time: body
                .time_limit_secs
                .filter(|secs| *secs > 0)
                .map(Duration::from_secs),
            max_inactive_seeding_time: body
                .inactive_time_limit_secs
                .filter(|secs| *secs > 0)
                .map(Duration::from_secs),
            action: body.action,
        }
    }
}

pub async fn h_get_seed_limits(State(state): State<ApiState>) -> impl IntoResponse {
    axum::Json(SeedLimitsBody::from(state.api.session().seed_limits()))
}

pub async fn h_set_seed_limits(
    State(state): State<ApiState>,
    axum::Json(body): axum::Json<SeedLimitsBody>,
) -> axum::response::Response {
    if let Err(err) = state.api.session().set_seed_limits(body.into()).await {
        return ApiError::from(err.context("error saving seed limits")).into_response();
    }
    axum::Json(serde_json::json!({})).into_response()
}

pub async fn h_get_torrent_seed_limits(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    Ok(axum::Json(SeedLimitsBody::from(
        state.api.session().share_limits(&handle),
    )))
}

pub async fn h_set_torrent_seed_limits(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(body): axum::Json<SeedLimitsBody>,
) -> Result<impl IntoResponse> {
    let handle = state.api.mgr_handle(idx)?;
    // A per-torrent change keeps the inactive-seeding limit the torrent already has.
    // Without an inactive-time field the torrent keeps the limit it already has.
    let mut limits = crate::session::ShareLimits::from(body);
    if body.inactive_time_limit_secs.is_none() {
        limits.max_inactive_seeding_time = state
            .api
            .session()
            .share_limits(&handle)
            .max_inactive_seeding_time;
    }
    state.api.session().set_share_limits(&handle, limits).await;
    Ok(axum::Json(serde_json::json!({})))
}

pub async fn h_set_torrent_rate_limits(
    State(state): State<ApiState>,
    Path(idx): Path<TorrentIdOrHash>,
    axum::Json(limits): axum::Json<crate::session_persistence::TorrentRateLimits>,
) -> Result<impl IntoResponse> {
    state
        .api
        .api_set_torrent_rate_limits(idx, limits)
        .await
        .map(axum::Json)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anyhow::Context;
    use axum::extract::{Path, State};
    use tempfile::TempDir;

    use super::{
        AddTrackersRequest, EditTrackerRequest, RemoveTrackersRequest,
        h_torrent_action_add_trackers, h_torrent_action_edit_tracker, h_torrent_action_recheck,
        h_torrent_action_remove_trackers, h_torrent_queue_bottom, h_torrent_queue_down,
        h_torrent_queue_top, h_torrent_queue_up,
    };
    use crate::{
        AddTorrent, AddTorrentOptions, Api, CreateTorrentOptions, Session, SessionOptions,
        create_torrent,
        http_api::{HttpApi, HttpApiOptions},
        spawn_utils::BlockingSpawner,
        torrent_state::{ManagedTorrentHandle, TorrentStatsState},
    };
    use axum::response::IntoResponse;

    #[test]
    fn seed_limits_body_roundtrips_and_normalizes_disabled_values() {
        let limits = crate::session::ShareLimits::from(super::SeedLimitsBody {
            ratio_limit: Some(2.5),
            time_limit_secs: Some(7200),
            inactive_time_limit_secs: None,
            action: None,
        });
        assert_eq!(limits.max_ratio, Some(2.5));
        assert_eq!(
            limits.max_seeding_time,
            Some(std::time::Duration::from_secs(7200))
        );
        assert_eq!(super::SeedLimitsBody::from(limits).ratio_limit, Some(2.5));

        let disabled = crate::session::ShareLimits::from(super::SeedLimitsBody {
            ratio_limit: Some(0.0),
            time_limit_secs: Some(0),
            inactive_time_limit_secs: Some(0),
            action: None,
        });
        assert!(disabled.is_unset());
    }

    async fn torrent_api() -> anyhow::Result<(Arc<HttpApi>, ManagedTorrentHandle, TempDir)> {
        let payload = TempDir::with_prefix("rtbit_http_action_payload")?;
        std::fs::write(payload.path().join("payload.bin"), vec![0x5e; 32 * 1024])?;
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
        let session = Session::new_with_opts(
            payload.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_trackers: true,
                disable_local_service_discovery: true,
                ..Default::default()
            },
        )
        .await?;
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder: Some(payload.path().to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("expected torrent handle")?;
        handle.wait_until_initialized().await?;
        let api = Api::new(
            session,
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        Ok((
            Arc::new(HttpApi::new(api, Some(HttpApiOptions::default()))),
            handle,
            payload,
        ))
    }

    #[tokio::test]
    async fn add_trackers_handler_merges_urls() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        h_torrent_action_add_trackers(
            State(state),
            Path(handle.id().into()),
            axum::Json(AddTrackersRequest {
                trackers: vec!["https://tracker.example.test/announce".to_string()],
            }),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(handle.shared().trackers.read().len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn toggle_handlers_set_and_clear_flags() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        let id = || Path(handle.id().into());
        let on = || axum::Json(super::ToggleRequest { enabled: true });
        let off = || axum::Json(super::ToggleRequest { enabled: false });
        let err = |error| anyhow::anyhow!("{error:?}");

        super::h_torrent_set_sequential(State(state.clone()), id(), on())
            .await
            .map_err(err)?;
        super::h_torrent_set_first_last_piece(State(state.clone()), id(), on())
            .await
            .map_err(err)?;
        super::h_torrent_set_super_seeding(State(state.clone()), id(), on())
            .await
            .map_err(err)?;
        super::h_torrent_set_force_start(State(state.clone()), id(), on())
            .await
            .map_err(err)?;
        assert!(handle.is_sequential_download());
        assert!(handle.is_first_last_piece_priority());
        assert!(handle.is_force_started());
        let flags = state.api.api_torrent_list_ext(Default::default()).torrents[0]
            .flags
            .context("list carries flags")?;
        assert!(
            flags.sequential && flags.first_last_piece && flags.force_start && flags.super_seeding
        );

        super::h_torrent_set_sequential(State(state.clone()), id(), off())
            .await
            .map_err(err)?;
        super::h_torrent_set_first_last_piece(State(state.clone()), id(), off())
            .await
            .map_err(err)?;
        super::h_torrent_set_super_seeding(State(state.clone()), id(), off())
            .await
            .map_err(err)?;
        super::h_torrent_set_force_start(State(state.clone()), id(), off())
            .await
            .map_err(err)?;
        let flags = state.api.api_torrent_list_ext(Default::default()).torrents[0]
            .flags
            .context("list carries flags")?;
        assert!(
            !flags.sequential
                && !flags.first_last_piece
                && !flags.force_start
                && !flags.super_seeding
        );

        // Unknown torrents are an error, not a silent no-op.
        let missing =
            super::h_torrent_set_sequential(State(state), Path(999usize.into()), on()).await;
        assert!(missing.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn torrent_seed_limits_write_inactive_time_only_when_sent() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        let set = |inactive| {
            super::h_set_torrent_seed_limits(
                State(state.clone()),
                Path(handle.id().into()),
                axum::Json(super::SeedLimitsBody {
                    ratio_limit: Some(2.0),
                    time_limit_secs: None,
                    inactive_time_limit_secs: inactive,
                    action: None,
                }),
            )
        };
        set(Some(600)).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let inactive = || {
            state
                .api
                .session()
                .share_limits(&handle)
                .max_inactive_seeding_time
        };
        assert_eq!(inactive(), Some(std::time::Duration::from_secs(600)));
        // Omitted keeps it.
        set(None).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(inactive(), Some(std::time::Duration::from_secs(600)));
        // Zero clears it.
        set(Some(0)).await.map_err(|e| anyhow::anyhow!("{e:?}"))?;
        assert_eq!(inactive(), None);
        Ok(())
    }

    #[tokio::test]
    async fn edit_and_remove_tracker_handlers_mutate_list() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        let orig = "https://tracker.example.test/announce".to_string();
        let new = "udp://tracker.example.test:6969/announce".to_string();
        h_torrent_action_add_trackers(
            State(state.clone()),
            Path(handle.id().into()),
            axum::Json(AddTrackersRequest {
                trackers: vec![orig.clone()],
            }),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;

        // A bad replacement is rejected and leaves the original in place.
        let bad = h_torrent_action_edit_tracker(
            State(state.clone()),
            Path(handle.id().into()),
            axum::Json(EditTrackerRequest {
                orig_url: orig.clone(),
                new_url: "ftp://nope.example.test/".to_string(),
            }),
        )
        .await;
        assert!(bad.is_err());
        assert!(
            handle
                .shared()
                .trackers
                .read()
                .iter()
                .any(|t| t.as_str() == orig)
        );

        h_torrent_action_edit_tracker(
            State(state.clone()),
            Path(handle.id().into()),
            axum::Json(EditTrackerRequest {
                orig_url: orig.clone(),
                new_url: new.clone(),
            }),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        {
            let trackers = handle.shared().trackers.read();
            assert_eq!(trackers.len(), 1);
            assert!(trackers.iter().any(|t| t.as_str() == new));
        }
        let urls: Vec<String> = handle
            .shared()
            .tracker_status
            .snapshot()
            .into_iter()
            .map(|t| t.url)
            .collect();
        assert_eq!(urls, vec![new.clone()]);

        h_torrent_action_remove_trackers(
            State(state),
            Path(handle.id().into()),
            axum::Json(RemoveTrackersRequest {
                trackers: vec![new, orig],
            }),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert!(handle.shared().trackers.read().is_empty());
        assert!(handle.shared().tracker_status.snapshot().is_empty());
        Ok(())
    }

    /// A torrent whose data was found complete by the initial check must report
    /// every piece as held, not the per-session download counter (0).
    #[tokio::test]
    async fn live_stats_count_pieces_found_by_the_initial_check() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        state.api.session().unpause(&handle).await?;
        let live = handle.live().context("expected live torrent")?;
        let snapshot = live.stats_snapshot();
        assert_eq!(snapshot.have_pieces, 2);
        assert_eq!(snapshot.downloaded_and_checked_pieces, 0);
        Ok(())
    }

    #[tokio::test]
    async fn recheck_handler_starts_full_check() -> anyhow::Result<()> {
        let (state, handle, _payload) = torrent_api().await?;
        h_torrent_action_recheck(State(state), Path(handle.id().into()))
            .await
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        handle.wait_until_initialized().await?;
        assert!(matches!(handle.stats().state, TorrentStatsState::Paused));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn queue_moves_are_refused_with_503_while_restoring() -> anyhow::Result<()> {
        let output = TempDir::with_prefix("rtbit_http_restoring")?;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let session = Session::new_with_opts(
            output.path().to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_local_service_discovery: true,
                defer_restore: true,
                restore_gate: Some(gate.clone()),
                ..Default::default()
            },
        )
        .await?;
        let api = Api::new(
            session.clone(),
            None,
            #[cfg(feature = "tracing-subscriber-utils")]
            None,
        );
        let state = Arc::new(HttpApi::new(api, Some(HttpApiOptions::default())));

        let idx = || Path(0.into());
        for response in [
            h_torrent_queue_top(State(state.clone()), idx())
                .await
                .into_response(),
            h_torrent_queue_up(State(state.clone()), idx())
                .await
                .into_response(),
            h_torrent_queue_down(State(state.clone()), idx())
                .await
                .into_response(),
            h_torrent_queue_bottom(State(state.clone()), idx())
                .await
                .into_response(),
        ] {
            assert_eq!(response.status(), http::StatusCode::SERVICE_UNAVAILABLE);
            assert!(response.headers().contains_key(http::header::RETRY_AFTER));
        }
        session.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn queue_move_handlers_reorder() -> anyhow::Result<()> {
        let (state, first, payload) = torrent_api().await?;
        let session = state.api.session().clone();
        let torrent = create_torrent(
            payload.path(),
            CreateTorrentOptions {
                name: Some("second"),
                piece_length: Some(16_384),
                ..Default::default()
            },
            &BlockingSpawner::new(1),
        )
        .await?
        .as_bytes()?
        .to_vec();
        let second = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder: Some(payload.path().to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("expected second torrent")?;
        second.wait_until_initialized().await?;

        let order = || session.queue_order();
        let first_id = first.id();
        let second_id = second.id();
        assert_eq!(order(), vec![first_id, second_id]);

        let move_err = |error| anyhow::anyhow!("{error:?}");
        h_torrent_queue_top(State(state.clone()), Path(second_id.into()))
            .await
            .map_err(move_err)?;
        assert_eq!(order(), vec![second_id, first_id]);
        h_torrent_queue_down(State(state.clone()), Path(second_id.into()))
            .await
            .map_err(move_err)?;
        assert_eq!(order(), vec![first_id, second_id]);
        h_torrent_queue_up(State(state.clone()), Path(second_id.into()))
            .await
            .map_err(move_err)?;
        assert_eq!(order(), vec![second_id, first_id]);
        h_torrent_queue_bottom(State(state), Path(second_id.into()))
            .await
            .map_err(move_err)?;
        assert_eq!(order(), vec![first_id, second_id]);
        Ok(())
    }
}

#[cfg(test)]
mod native_content_layout_tests {
    use super::{AddTorrent, apply_native_content_layout};
    use crate::http_api::handlers::qbit::ContentLayout;

    fn opts(folder: Option<&str>) -> crate::AddTorrentOptions {
        crate::AddTorrentOptions {
            output_folder: folder.map(str::to_owned),
            sub_folder: Some("ignored".into()),
            output_folder_root_from_name: true,
            ..Default::default()
        }
    }

    #[test]
    fn no_subfolder_uses_the_save_path_itself() {
        let mut o = opts(Some("/dl"));
        let add = AddTorrent::Url("magnet:?xt=urn:btih:00".into());
        apply_native_content_layout(&mut o, ContentLayout::NoSubfolder, &add, || "/def".into());
        assert_eq!(o.output_folder.as_deref(), Some("/dl"));
        assert_eq!(o.output_folder_root, None);
        assert_eq!(o.sub_folder, None);
        assert!(!o.output_folder_root_from_name);
    }

    #[test]
    fn original_roots_under_the_session_default() {
        let mut o = opts(None);
        let add = AddTorrent::Url("magnet:?xt=urn:btih:00".into());
        apply_native_content_layout(&mut o, ContentLayout::Original, &add, || "/def".into());
        assert_eq!(o.output_folder, None);
        assert_eq!(o.output_folder_root.as_deref(), Some("/def"));
    }

    #[test]
    fn subfolder_gives_a_single_file_its_own_folder() {
        // d4:infod6:lengthi1e4:name8:show.mkv12:piece lengthi16384e6:pieces20:...ee
        let mut bytes =
            b"d4:infod6:lengthi1e4:name8:show.mkv12:piece lengthi16384e6:pieces20:".to_vec();
        bytes.extend_from_slice(&[0u8; 20]);
        bytes.extend_from_slice(b"ee");
        let add = AddTorrent::TorrentFileBytes(bytes.into());
        let mut o = opts(Some("/dl"));
        apply_native_content_layout(&mut o, ContentLayout::Subfolder, &add, || "/def".into());
        assert_eq!(o.output_folder.as_deref(), Some("/dl/show"));
    }
}
