use axum::{extract::State, response::IntoResponse};
#[cfg(feature = "tracing-subscriber-utils")]
use futures::TryStreamExt;
#[cfg(feature = "tracing-subscriber-utils")]
use tracing::debug;

use super::ApiState;
use crate::api::Result;

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/rust_log",
    responses(
        (status = 200, description = "The log filter in effect, as {\"filter\": \"...\"}")
    )
))]
pub async fn h_get_rust_log(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let filter = state.api.api_get_rust_log()?;
    Ok(axum::Json(serde_json::json!({ "filter": filter })))
}

#[cfg_attr(feature = "swagger", utoipa::path(
    post,
    path = "/rust_log",
    request_body(content = String, description = "New RUST_LOG value"),
    responses(
        (status = 200, description = "RUST_LOG updated"),
        (status = 400, description = "The filter does not parse; the old one stays")
    )
))]
pub async fn h_set_rust_log(
    State(state): State<ApiState>,
    new_value: String,
) -> Result<impl IntoResponse> {
    state.api.api_set_rust_log(&new_value).map(axum::Json)
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/logs/scrubbed",
    responses(
        (status = 200, description = "Scrubbed plain-text log file (or recent in-memory log buffer)")
    )
))]
pub async fn h_get_scrubbed_log(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let api = state.api.clone();
    let (text, source) = tokio::task::spawn_blocking(move || api.api_scrubbed_log())
        .await
        .map_err(|e| anyhow::anyhow!("log scrub task failed: {e}"))??;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::HeaderName::from_static("x-log-source"), source),
        ],
        text,
    ))
}

#[cfg(feature = "tracing-subscriber-utils")]
#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/stream_logs",
    responses(
        (status = 200, description = "Recent and continuous newline-delimited JSON log stream")
    )
))]
pub async fn h_stream_logs(State(state): State<ApiState>) -> Result<impl IntoResponse> {
    let s = state.api.api_log_lines_stream()?.map_err(|e| {
        debug!(error=%e, "stream_logs");
        e
    });
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/x-ndjson"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        axum::body::Body::from_stream(s),
    ))
}
