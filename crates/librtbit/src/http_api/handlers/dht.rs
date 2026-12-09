use axum::{extract::State, response::IntoResponse};

use super::ApiState;
use crate::api::Result;

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/dht/stats",
    responses(
        (status = 200, description = "DHT statistics, or {\"disabled\": true} when DHT is off")
    )
))]
pub async fn h_dht_stats(State(state): State<ApiState>) -> Result<axum::response::Response> {
    // DHT being off is a normal state the Web UI polls for, not an error.
    if !state.api.dht_enabled() {
        return Ok(axum::Json(serde_json::json!({ "disabled": true })).into_response());
    }
    state
        .api
        .api_dht_stats()
        .map(|s| axum::Json(s).into_response())
}

#[cfg_attr(feature = "swagger", utoipa::path(
    get,
    path = "/dht/table",
    responses(
        (status = 200, description = "DHT routing table")
    )
))]
pub async fn h_dht_table(State(state): State<ApiState>) -> Result<impl IntoResponse + 'static> {
    state.api.api_dht_table().map(axum::Json)
}
