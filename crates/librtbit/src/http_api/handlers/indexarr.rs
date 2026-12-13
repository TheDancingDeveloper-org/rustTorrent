//! Indexarr integration — proxy handlers that forward requests to an Indexarr instance.
//!
//! All endpoints return 404 when Indexarr integration is not enabled
//! (i.e. `state.opts.indexarr.client()` is `None`), except `/indexarr/status` and
//! `/indexarr/config`.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
};
use http::StatusCode;
use serde_json::json;

use super::ApiState;
use crate::{
    ApiError,
    api::Result as ApiResult,
    http_api::indexarr_config::{IndexarrClient, IndexarrConfigUpdate, IndexarrUpdateError},
};

/// The current Indexarr connection, or Err(Response) if Indexarr is not enabled.
fn indexarr_client(state: &ApiState) -> Result<Arc<IndexarrClient>, Box<Response>> {
    state.opts.indexarr.client().ok_or_else(|| {
        Box::new(
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Indexarr integration is not enabled"})),
            )
                .into_response(),
        )
    })
}

/// Forward a GET request to Indexarr, injecting the API key.
async fn proxy_get(
    indexarr: &IndexarrClient,
    path: &str,
    params: &HashMap<String, String>,
) -> Response {
    let url = format!("{}{}", indexarr.base_url, path);
    let mut req = indexarr.http.get(&url).query(params);
    if let Some(key) = &indexarr.api_key {
        req = req.header("X-Api-Key", key);
    }

    match req.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let body = resp.text().await.unwrap_or_default();
            (status, [("Content-Type", "application/json")], body).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("Failed to reach Indexarr: {e}")})),
        )
            .into_response(),
    }
}

/// Forward a POST request (JSON body) to Indexarr, injecting the API key.
async fn proxy_post_json(
    indexarr: &IndexarrClient,
    path: &str,
    body: serde_json::Value,
) -> Response {
    let url = format!("{}{}", indexarr.base_url, path);
    let mut req = indexarr.http.post(&url).json(&body);
    if let Some(key) = &indexarr.api_key {
        req = req.header("X-Api-Key", key);
    }

    match req.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let body = resp.text().await.unwrap_or_default();
            (status, [("Content-Type", "application/json")], body).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("Failed to reach Indexarr: {e}")})),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Public handler functions
// ---------------------------------------------------------------------------

/// GET /indexarr/config — the connection settings. The API key is only reported as set or not.
pub async fn h_indexarr_config_get(State(state): State<ApiState>) -> impl IntoResponse {
    Json(state.opts.indexarr.view())
}

/// POST /indexarr/config — change the connection settings, live, and save them.
/// Replies with the new settings, like the GET.
pub async fn h_indexarr_config_set(
    State(state): State<ApiState>,
    Json(update): Json<IndexarrConfigUpdate>,
) -> ApiResult<impl IntoResponse> {
    state.opts.indexarr.update(update).map(Json).map_err(|e| {
        let status = match &e {
            IndexarrUpdateError::Invalid(_) => StatusCode::BAD_REQUEST,
            IndexarrUpdateError::Save(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        ApiError::from((status, anyhow::Error::from(e)))
    })
}

/// GET /indexarr/status — check if Indexarr is enabled and reachable.
pub async fn h_indexarr_status(State(state): State<ApiState>) -> Response {
    let Some(indexarr) = state.opts.indexarr.client() else {
        return Json(json!({
            "enabled": false,
        }))
        .into_response();
    };

    let mut req = indexarr.http.get(format!("{}/health", indexarr.base_url));
    if let Some(key) = &indexarr.api_key {
        req = req.header("X-Api-Key", key);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or(json!({}));
            Json(json!({
                "enabled": true,
                "reachable": true,
                "indexarr": body,
            }))
            .into_response()
        }
        Ok(resp) => Json(json!({
            "enabled": true,
            "reachable": false,
            "error": format!("Indexarr returned status {}", resp.status()),
        }))
        .into_response(),
        Err(e) => Json(json!({
            "enabled": true,
            "reachable": false,
            "error": format!("{e}"),
        }))
        .into_response(),
    }
}

/// GET /indexarr/search — proxy to Indexarr search API.
pub async fn h_indexarr_search(
    State(state): State<ApiState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(&indexarr, "/api/v1/search", &params).await
}

/// GET /indexarr/recent — proxy to Indexarr recent torrents.
pub async fn h_indexarr_recent(
    State(state): State<ApiState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(&indexarr, "/api/v1/recent", &params).await
}

/// GET /indexarr/trending — proxy to Indexarr trending torrents.
pub async fn h_indexarr_trending(
    State(state): State<ApiState>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(&indexarr, "/api/v1/trending", &params).await
}

/// GET /indexarr/torrent/{info_hash} — proxy to Indexarr torrent detail.
pub async fn h_indexarr_torrent_detail(
    State(state): State<ApiState>,
    Path(info_hash): Path<String>,
) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(
        &indexarr,
        &format!("/api/v1/torrent/{info_hash}"),
        &HashMap::new(),
    )
    .await
}

/// GET /indexarr/identity/status — proxy to Indexarr identity status.
pub async fn h_indexarr_identity_status(State(state): State<ApiState>) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(&indexarr, "/api/v1/identity/status", &HashMap::new()).await
}

/// POST /indexarr/identity/acknowledge — proxy to Indexarr identity acknowledge.
pub async fn h_indexarr_identity_acknowledge(State(state): State<ApiState>) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_post_json(&indexarr, "/api/v1/identity/acknowledge", json!({})).await
}

/// GET /indexarr/sync/preferences — proxy to Indexarr sync preferences.
pub async fn h_indexarr_sync_preferences_get(State(state): State<ApiState>) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_get(
        &indexarr,
        "/api/v1/system/sync/preferences",
        &HashMap::new(),
    )
    .await
}

/// POST /indexarr/sync/preferences — proxy to Indexarr sync preferences.
pub async fn h_indexarr_sync_preferences_set(
    State(state): State<ApiState>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let indexarr = match indexarr_client(&state) {
        Ok(v) => v,
        Err(r) => return *r,
    };
    proxy_post_json(&indexarr, "/api/v1/system/sync/preferences", body).await
}
