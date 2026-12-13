//! Router-level checks of the settings that change at runtime: `/indexarr/config`,
//! `/rss/settings` and `/rust_log`.

use std::{net::Ipv4Addr, sync::Arc};

use axum::{Router, body::Body, routing::get};
use http::{HeaderMap, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{
    HttpApi, HttpApiOptions, handlers::make_api_router, indexarr_config::IndexarrConfig,
    indexarr_config::IndexarrStore,
};
use crate::{
    Api, ListenerMode, Session, SessionOptions, api::LogFilterHandle, listen::ListenerOptions,
    rss::db::RssDatabase,
};

async fn router(opts: HttpApiOptions, log_filter: Option<LogFilterHandle>) -> Router {
    let output = tempfile::TempDir::with_prefix("runtime_config").unwrap();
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
    let api = Api::new(
        session,
        log_filter,
        #[cfg(feature = "tracing-subscriber-utils")]
        None,
    );
    let state = Arc::new(HttpApi::new(api, Some(opts)));
    make_api_router(state)
}

async fn call(router: &Router, method: &str, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// A stand-in Indexarr that reports its name and the API key it was sent.
async fn fake_indexarr(name: &'static str) -> String {
    let app = Router::new().route(
        "/health",
        get(move |headers: HeaderMap| async move {
            let key = headers.get("X-Api-Key").map(|v| v.to_str().unwrap());
            axum::Json(json!({"name": name, "key": key}))
        }),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

#[tokio::test]
async fn indexarr_config_applies_live_persists_and_hides_the_key() {
    let (one, two) = (fake_indexarr("one").await, fake_indexarr("two").await);
    let dir = tempfile::tempdir().unwrap();
    let opts = || HttpApiOptions {
        indexarr: IndexarrStore::load(dir.path().into(), IndexarrConfig::default()),
        ..Default::default()
    };
    let app = router(opts(), None).await;

    let (status, body) = call(&app, "GET", "/indexarr/config", "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"enabled": false, "url": null, "api_key_set": false})
    );
    let (status, _) = call(&app, "GET", "/indexarr/recent", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let update = json!({"enabled": true, "url": one, "api_key": "sekrit"}).to_string();
    let (status, body) = call(&app, "POST", "/indexarr/config", &update).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"enabled": true, "url": one, "api_key_set": true})
    );
    let (_, body) = call(&app, "GET", "/indexarr/status", "").await;
    assert_eq!(body["indexarr"], json!({"name": "one", "key": "sekrit"}));

    // Only the URL changes; the key is kept and goes to the new server.
    let update = json!({ "url": two }).to_string();
    call(&app, "POST", "/indexarr/config", &update).await;
    let (_, body) = call(&app, "GET", "/indexarr/status", "").await;
    assert_eq!(body["indexarr"], json!({"name": "two", "key": "sekrit"}));

    for bad in [r#"{"url": "ftp://x"}"#, r#"{"url": ""}"#] {
        let (status, _) = call(&app, "POST", "/indexarr/config", bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (status, _) = call(&app, "POST", "/indexarr/config", r#"{"apikey": "x"}"#).await;
    assert!(status.is_client_error(), "an unknown field is refused");

    // A restart picks the saved settings up.
    let app = router(opts(), None).await;
    let (_, body) = call(&app, "GET", "/indexarr/status", "").await;
    assert_eq!(body["indexarr"], json!({"name": "two", "key": "sekrit"}));
}

#[tokio::test]
async fn rss_settings_save_the_history_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rss.db");
    let opts = || HttpApiOptions {
        rss_db: Some(Arc::new(parking_lot::Mutex::new(
            RssDatabase::open(&path).unwrap(),
        ))),
        rss_history_limit: Some(500),
        ..Default::default()
    };
    let app = router(opts(), None).await;
    let (_, body) = call(&app, "GET", "/rss/settings", "").await;
    assert_eq!(body, json!({"rss_history_limit": 500}));

    let (status, body) = call(
        &app,
        "POST",
        "/rss/settings",
        r#"{"rss_history_limit": 250}"#,
    )
    .await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"rss_history_limit": 250}))
    );
    for bad in [0, 99, 100_001] {
        let body = json!({ "rss_history_limit": bad }).to_string();
        let (status, _) = call(&app, "POST", "/rss/settings", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    let app = router(opts(), None).await;
    let (_, body) = call(&app, "GET", "/rss/settings", "").await;
    assert_eq!(body, json!({"rss_history_limit": 250}));
}

#[tokio::test]
async fn rust_log_reads_back_the_filter_in_effect() {
    let handle = LogFilterHandle::new("info".into(), |filter| {
        anyhow::ensure!(filter != "bad", "does not parse");
        Ok(())
    });
    let app = router(HttpApiOptions::default(), Some(handle)).await;
    let (status, body) = call(&app, "GET", "/rust_log", "").await;
    assert_eq!((status, body), (StatusCode::OK, json!({"filter": "info"})));

    let (status, _) = call(&app, "POST", "/rust_log", "librtbit=debug,info").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "POST", "/rust_log", "bad").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, body) = call(&app, "GET", "/rust_log", "").await;
    assert_eq!(body, json!({"filter": "librtbit=debug,info"}));
}

#[tokio::test]
async fn read_only_mode_serves_the_reads_but_not_the_writes() {
    let app = router(
        HttpApiOptions {
            read_only: true,
            ..Default::default()
        },
        None,
    )
    .await;
    for path in ["/indexarr/config", "/rss/settings"] {
        let (status, _) = call(&app, "GET", path, "").await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let (status, _) = call(&app, "POST", path, "{}").await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
}
