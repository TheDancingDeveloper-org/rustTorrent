//! `/autobrr/*`: IRC networks, indexer definitions, filters, the release
//! history (live feed) and the filter dry run.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};

use super::ApiState;
use crate::{
    ApiError,
    api::Result,
    autobrr::{
        db::EventQuery,
        filter::CompiledFilter,
        irc::Announce,
        models::{Filter, IndexerDef, IrcNetwork},
        parse::CompiledIndexer,
        service::{AnnounceRequest, AutobrrService, FilterTestRequest},
    },
};

fn service(state: &ApiState) -> Result<&Arc<AutobrrService>> {
    state
        .opts
        .autobrr
        .as_ref()
        .ok_or_else(|| ApiError::from(anyhow::anyhow!("autobrr is not enabled")))
}

fn bad_request(e: impl std::fmt::Display) -> ApiError {
    ApiError::from((StatusCode::BAD_REQUEST, anyhow::anyhow!("{e}")))
}

fn not_found(what: &str, id: &str) -> ApiError {
    ApiError::from((
        StatusCode::NOT_FOUND,
        anyhow::anyhow!("{what} {id:?} not found"),
    ))
}

/// Ids appear in URLs; keep them short and plain.
fn check_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(bad_request(
            "id must be 1-64 characters of letters, digits, '-', '_' or '.'",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Networks
// ---------------------------------------------------------------------------

/// GET /autobrr/networks -- networks with secrets redacted.
pub async fn h_networks_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    let list = svc.db().lock().networks().map_err(ApiError::from)?;
    Ok(Json(
        list.iter().map(IrcNetwork::redacted).collect::<Vec<_>>(),
    ))
}

/// GET /autobrr/networks/status -- connection state of running networks.
pub async fn h_networks_status(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    Ok(Json(service(&state)?.network_statuses()))
}

fn validate_network(n: &IrcNetwork) -> Result<()> {
    check_id(&n.id)?;
    if n.server.trim().is_empty() || n.nick.trim().is_empty() {
        return Err(bad_request("server and nick are required"));
    }
    for c in &n.channels {
        if !c.name.starts_with(['#', '&', '+', '!']) {
            return Err(bad_request(format!("{:?} is not a channel name", c.name)));
        }
    }
    Ok(())
}

/// PUT /autobrr/networks/{id} -- create or replace. Fields sent back as
/// `<redacted>` keep their stored value.
pub async fn h_network_put(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(mut n): Json<IrcNetwork>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    n.id = id;
    validate_network(&n)?;
    {
        let db = svc.db().lock();
        if let Some(prev) = db.network(&n.id).map_err(ApiError::from)? {
            n.keep_secrets_from(&prev);
        }
        db.network_put(&n).map_err(ApiError::from)?;
    }
    svc.reload_networks();
    Ok(Json(n.redacted()))
}

/// DELETE /autobrr/networks/{id}
pub async fn h_network_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    if !svc
        .db()
        .lock()
        .network_delete(&id)
        .map_err(ApiError::from)?
    {
        return Err(not_found("network", &id));
    }
    svc.reload_networks();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Indexers
// ---------------------------------------------------------------------------

/// GET /autobrr/indexers -- definitions with settings redacted.
pub async fn h_indexers_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    let list = svc.db().lock().indexers().map_err(ApiError::from)?;
    Ok(Json(
        list.iter().map(IndexerDef::redacted).collect::<Vec<_>>(),
    ))
}

/// PUT /autobrr/indexers/{id}
pub async fn h_indexer_put(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(mut d): Json<IndexerDef>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    d.id = id;
    check_id(&d.id)?;
    {
        let db = svc.db().lock();
        if let Some(prev) = db.indexer(&d.id).map_err(ApiError::from)? {
            d.keep_secrets_from(&prev);
        }
        CompiledIndexer::new(d.clone()).map_err(bad_request)?;
        db.indexer_put(&d).map_err(ApiError::from)?;
    }
    svc.reload_rules();
    Ok(Json(d.redacted()))
}

/// DELETE /autobrr/indexers/{id}
pub async fn h_indexer_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    if !svc
        .db()
        .lock()
        .indexer_delete(&id)
        .map_err(ApiError::from)?
    {
        return Err(not_found("indexer", &id));
    }
    svc.reload_rules();
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

/// GET /autobrr/filters
pub async fn h_filters_list(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    Ok(Json(svc.db().lock().filters().map_err(ApiError::from)?))
}

/// PUT /autobrr/filters/{id}
pub async fn h_filter_put(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(mut f): Json<Filter>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    f.id = id;
    check_id(&f.id)?;
    CompiledFilter::new(f.clone()).map_err(bad_request)?;
    svc.db().lock().filter_put(&f).map_err(ApiError::from)?;
    svc.reload_rules();
    Ok(Json(f))
}

/// DELETE /autobrr/filters/{id}
pub async fn h_filter_delete(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    if !svc.db().lock().filter_delete(&id).map_err(ApiError::from)? {
        return Err(not_found("filter", &id));
    }
    svc.reload_rules();
    Ok(StatusCode::NO_CONTENT)
}

/// POST /autobrr/filters/test -- dry-run a (possibly unsaved) filter.
pub async fn h_filter_test(
    State(state): State<ApiState>,
    Json(req): Json<FilterTestRequest>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    Ok(Json(svc.test_filter(req).map_err(bad_request)?))
}

// ---------------------------------------------------------------------------
// Releases
// ---------------------------------------------------------------------------

/// GET /autobrr/releases -- release history, newest first. Poll with
/// `after_id` for a live feed.
pub async fn h_releases_list(
    State(state): State<ApiState>,
    Query(q): Query<EventQuery>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    Ok(Json(svc.db().lock().events(&q).map_err(ApiError::from)?))
}

/// DELETE /autobrr/releases -- clear the history (also resets dedupe).
pub async fn h_releases_clear(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    let removed = svc.db().lock().events_clear().map_err(ApiError::from)?;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

/// POST /autobrr/announce -- push an announce line through the pipeline, as
/// if it arrived on IRC. With `dry_run` nothing is added.
pub async fn h_announce(
    State(state): State<ApiState>,
    Json(req): Json<AnnounceRequest>,
) -> Result<impl IntoResponse> {
    let svc = service(&state)?;
    let a = Announce {
        network_id: req.network_id,
        channel: req.channel,
        nick: req.nick,
        text: req.line,
    };
    Ok(Json(svc.handle_announce(&a, req.dry_run).await))
}
