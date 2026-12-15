//! Router-level test for `GET /torrents/{id}/logs`: a torrent added with the
//! WebUI log layers installed has its own log lines, served by the API.

use std::{net::Ipv4Addr, sync::Arc};

use http::StatusCode;
use serde_json::Value;
use tower::ServiceExt;
use tracing_subscriber::prelude::*;

use crate::{
    AddTorrent, AddTorrentOptions, Api, CreateTorrentOptions, ListenerMode, Session,
    SessionOptions, create_torrent,
    http_api::{HttpApi, HttpApiOptions},
    listen::ListenerOptions,
    spawn_utils::BlockingSpawner,
    tracing_subscriber_config_utils::{Subscriber, webui_log_layers},
};

async fn get(router: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let request = http::Request::builder()
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn torrent_logs_endpoint_returns_the_torrents_own_lines() {
    // The current-thread test runtime runs every task on this thread, so the
    // thread-default subscriber sees the session's events. At the default
    // `info`, as a freshly started server runs.
    let (line_sub, _broadcast) = Subscriber::new();
    let (layers, _handles) = webui_log_layers("info", line_sub).unwrap();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layers));

    let output = tempfile::TempDir::with_prefix("torrent_logs").unwrap();
    let payload = output.path().join("payload");
    std::fs::create_dir(&payload).unwrap();
    std::fs::write(payload.join("a.bin"), vec![0x41; 16 * 1024]).unwrap();
    let torrent = create_torrent(
        &payload,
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

    let session = Session::new_with_opts(
        output.path().to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(output.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    let id = handle.id();

    let api = Api::new(session, None, None);
    let state = Arc::new(HttpApi::new(api, Some(HttpApiOptions::default())));
    let router = super::make_api_router(state);

    let (status, body) = get(&router, &format!("/torrents/{id}/logs")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lines = body.as_array().unwrap();
    assert!(!lines.is_empty(), "no log lines for torrent {id}");
    for line in lines {
        assert!(line["fields"]["message"].is_string(), "{line}");
        assert!(line["level"].is_string(), "{line}");
        let in_torrent = line["spans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|span| span["name"] == "torrent" && span["id"] == id);
        assert!(in_torrent, "line outside torrent {id}: {line}");
    }

    // The same lines by info hash; none newer than the last id.
    let info_hash = handle.info_hash().as_string();
    let (status, by_hash) = get(&router, &format!("/torrents/{info_hash}/logs")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_hash, body);
    let last = lines.last().unwrap()["id"].as_u64().unwrap();
    let (_, newer) = get(
        &router,
        &format!("/torrents/{id}/logs?last_known_id={last}"),
    )
    .await;
    assert_eq!(newer, Value::Array(Vec::new()));

    let (status, _) = get(&router, "/torrents/999/logs").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
