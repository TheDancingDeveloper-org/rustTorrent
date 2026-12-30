use std::{net::Ipv4Addr, path::Path, sync::Arc, time::Duration};

use axum::extract::FromRequest;
use axum::response::IntoResponse;
use bytes::Bytes;
use http::StatusCode;
use tower::ServiceExt;

use crate::{
    AddTorrent, AddTorrentOptions, Api, CreateTorrentOptions, ListenerMode, Session,
    SessionOptions, create_torrent,
    http_api::{HttpApi, HttpApiOptions},
    listen::ListenerOptions,
    spawn_utils::BlockingSpawner,
    torrent_state::TorrentStatsState,
};

use super::{
    AddTaskForm, CreatorParams, CreatorStatus, CreatorTask, QbitSessions, QbitState,
    QbitTorrentCreator, RequiredTaskIdQuery, SyncSnapshots, creator_params, creator_task_status,
    h_app_build_info, h_app_preferences, h_app_set_preferences, h_app_version,
    h_torrentcreator_add_task, h_torrentcreator_delete_task, h_torrentcreator_torrent_file,
    h_torrents_add_tags, h_torrents_create_tags, h_torrents_delete_tags, h_torrents_fetch_metadata,
    h_torrents_info, h_torrents_parse_metadata, h_torrents_recheck, h_torrents_remove_tags,
    h_torrents_rename_tag, h_torrents_set_tags, matches_category, origin_allowed, qbit_file_name,
};

async fn qbit_state() -> (Arc<QbitState>, Arc<Session>, tempfile::TempDir) {
    qbit_state_with(SessionOptions::default()).await
}

/// A state whose restore is held back until `gate` gets a permit.
async fn restoring_qbit_state() -> (
    Arc<QbitState>,
    Arc<Session>,
    tempfile::TempDir,
    Arc<tokio::sync::Semaphore>,
) {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (state, session, output) = qbit_state_with(SessionOptions {
        defer_restore: true,
        restore_gate: Some(gate.clone()),
        ..Default::default()
    })
    .await;
    assert!(session.is_restoring());
    (state, session, output, gate)
}

async fn qbit_state_with(
    opts: SessionOptions,
) -> (Arc<QbitState>, Arc<Session>, tempfile::TempDir) {
    let output = tempfile::TempDir::with_prefix("qbit_preferences").unwrap();
    let session = Session::new_with_opts(
        output.path().to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                announce_port: Some(4241),
                ..Default::default()
            }),
            ..opts
        },
    )
    .await
    .unwrap();
    let api = Api::new(
        session.clone(),
        None,
        #[cfg(feature = "tracing-subscriber-utils")]
        None,
    );
    let api_state = Arc::new(HttpApi::new(
        api,
        Some(HttpApiOptions {
            web_ui_port: Some(3031),
            allow_create: true,
            ..Default::default()
        }),
    ));
    (
        Arc::new(QbitState {
            api_state,
            sessions: QbitSessions::new(),
            creator: QbitTorrentCreator::default(),
            sync: SyncSnapshots::default(),
            clientdata: super::ClientDataStore::open(None),
        }),
        session,
        output,
    )
}

#[tokio::test]
async fn preferences_reports_fixed_listener_and_runtime_announce_port() {
    let (state, session, _output) = qbit_state().await;

    let preferences = h_app_preferences(axum::extract::State(state)).await.0;

    assert_eq!(
        preferences.listen_port,
        session.listen_addr().unwrap().port()
    );
    assert_eq!(preferences.announce_port, 4241);
    assert_eq!(preferences.web_ui_port, 3031);
}

#[tokio::test]
async fn parse_metadata_returns_details_without_adding_torrent() {
    let (state, session, output) = qbit_state().await;
    let payload = output.path().join("payload.bin");
    std::fs::write(&payload, vec![7u8; 4096]).unwrap();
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
    let boundary = "metadataBoundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"payload.torrent\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
    )
    .into_bytes()
    .into_iter()
    .chain(torrent)
    .chain(format!("\r\n--{boundary}--\r\n").into_bytes())
    .collect::<Vec<_>>();
    let request = axum::extract::Request::builder()
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap();
    let response = h_torrents_parse_metadata(
        axum::extract::State(state),
        axum::extract::Multipart::from_request(request, &())
            .await
            .unwrap(),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let metadata: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(metadata["name"], "payload.bin");
    assert_eq!(metadata["size"], 4096);
    assert_eq!(metadata["files"][0]["size"], 4096);
    assert_eq!(session.with_torrents(|torrents| torrents.count()), 0);
}

#[tokio::test]
async fn fetch_metadata_rejects_private_url_before_fetching() {
    let (state, _session, _output) = qbit_state().await;
    let response = h_torrents_fetch_metadata(
        axum::extract::State(state),
        Bytes::from_static(b"url=http%3A%2F%2F127.0.0.1%2Ftorrent"),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn fetch_metadata_rejects_file_url_in_magnet_field() {
    use crate::http_api::handlers::remote_add_guard_tests::{REFUSAL, valid_torrent_file_url};

    let (state, session, output) = qbit_state().await;
    // A readable, valid torrent: only the scheme guard can refuse this.
    let file_url = valid_torrent_file_url(output.path()).await;
    let body = serde_urlencoded::to_string([("magnet", file_url.as_str())]).unwrap();
    let response = h_torrents_fetch_metadata(axum::extract::State(state), Bytes::from(body))
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains(REFUSAL), "{body:?}");
    assert_eq!(session.with_torrents(|torrents| torrents.count()), 0);
}

#[tokio::test]
async fn torrents_add_refuses_file_url() {
    use crate::http_api::handlers::remote_add_guard_tests::valid_torrent_file_url;

    let (state, session, output) = qbit_state().await;
    let file_url = valid_torrent_file_url(output.path()).await;
    let boundary = "urlsBoundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"urls\"\r\n\r\n{file_url}\r\n--{boundary}--\r\n"
    );
    let request = axum::extract::Request::builder()
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap();
    let response = super::h_torrents_add(
        axum::extract::State(state),
        axum::extract::Multipart::from_request(request, &())
            .await
            .unwrap(),
    )
    .await
    .into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(session.with_torrents(|torrents| torrents.count()), 0);
}

#[tokio::test]
async fn set_preferences_updates_port_idempotently_without_rebinding_listener() {
    let (state, session, _output) = qbit_state().await;
    let listen_addr = session.listen_addr().unwrap();
    let body = Bytes::from_static(b"json=%7B%22announce_port%22%3A51234%7D");

    for _ in 0..2 {
        let response = h_app_set_preferences(axum::extract::State(state.clone()), body.clone())
            .await
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
    }

    assert_eq!(session.announce_port(), Some(51_234));
    assert_eq!(session.listen_addr(), Some(listen_addr));
}

#[tokio::test]
async fn set_preferences_ignores_unsupported_fields_and_missing_port() {
    let (state, session, _output) = qbit_state().await;
    // A read-modify-write client posting its whole preferences object back.
    let body = Bytes::from(
        "json=%7B%22save_path%22%3A%22%2Ftmp%22%2C%22dl_limit%22%3A0%2C%22max_ratio%22%3A1.5%7D",
    );
    let response = h_app_set_preferences(axum::extract::State(state.clone()), body)
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(session.announce_port(), Some(4241));
}

#[tokio::test]
async fn set_preferences_rejects_invalid_announce_port_and_malformed_form() {
    let (state, session, _output) = qbit_state().await;
    let invalid_bodies = [
        "json=%7B%22announce_port%22%3A0%7D",
        "json=%7B%22announce_port%22%3A65536%7D",
        "json=not-json",
        "announce_port=4241",
    ];

    for body in invalid_bodies {
        let response = h_app_set_preferences(
            axum::extract::State(state.clone()),
            Bytes::copy_from_slice(body.as_bytes()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "body={body}");
    }
    assert_eq!(session.announce_port(), Some(4241));
}

async fn set_prefs(state: &Arc<QbitState>, json: &str) -> StatusCode {
    let body = format!("json={}", urlencoding::encode(json));
    h_app_set_preferences(axum::extract::State(state.clone()), Bytes::from(body))
        .await
        .into_response()
        .status()
}

async fn reported_encryption(state: &Arc<QbitState>) -> serde_json::Value {
    serde_json::to_value(
        h_app_preferences(axum::extract::State(state.clone()))
            .await
            .0,
    )
    .unwrap()["encryption"]
        .clone()
}

#[tokio::test]
async fn preferences_encryption_maps_prefer_require_disable_both_ways() {
    use crate::EncryptionMode::{Disabled, Prefer, Required};
    let (state, session, _output) = qbit_state().await;
    // The default is prefer, which WebUI API v2 reports as 0.
    assert_eq!(session.encryption_mode(), Prefer);
    assert_eq!(reported_encryption(&state).await, 0);

    for (wire, mode) in [(1, Required), (2, Disabled), (0, Prefer)] {
        let status = set_prefs(&state, &format!(r#"{{"encryption":{wire}}}"#)).await;
        assert_eq!(status, StatusCode::OK, "encryption={wire}");
        assert_eq!(session.encryption_mode(), mode, "encryption={wire}");
        assert_eq!(reported_encryption(&state).await, wire, "encryption={wire}");
    }
}

#[tokio::test]
async fn set_preferences_rejects_unknown_encryption_values_and_changes_nothing() {
    use crate::EncryptionMode::Required;
    let (state, session, _output) = qbit_state().await;
    assert_eq!(
        set_prefs(&state, r#"{"encryption":1}"#).await,
        StatusCode::OK
    );

    for bad in ["3", "-1", "255", "1.5", r#""1""#, "true"] {
        let json = format!(r#"{{"encryption":{bad},"announce_port":6000}}"#);
        assert_eq!(
            set_prefs(&state, &json).await,
            StatusCode::BAD_REQUEST,
            "encryption={bad}"
        );
    }
    // Nothing from a refused request is applied, including its other fields.
    assert_eq!(session.encryption_mode(), Required);
    assert_eq!(reported_encryption(&state).await, 1);
    assert_eq!(session.announce_port(), Some(4241));
}

#[tokio::test]
async fn set_preferences_without_encryption_leaves_the_mode_alone() {
    use crate::EncryptionMode::Disabled;
    let (state, session, _output) = qbit_state().await;
    assert_eq!(
        set_prefs(&state, r#"{"encryption":2}"#).await,
        StatusCode::OK
    );
    assert_eq!(set_prefs(&state, r#"{"dl_limit":0}"#).await, StatusCode::OK);
    assert_eq!(session.encryption_mode(), Disabled);
}

#[tokio::test]
async fn preferences_report_and_toggle_anonymous_mode_and_binding() {
    let (state, session, _output) = qbit_state().await;
    let prefs = || async {
        serde_json::to_value(
            h_app_preferences(axum::extract::State(state.clone()))
                .await
                .0,
        )
        .unwrap()
    };
    let p = prefs().await;
    assert_eq!(p["anonymous_mode"], false);
    // No --bind-device and a wildcard listener: both report empty (any).
    assert_eq!(p["current_network_interface"], "");
    assert!(p["current_interface_address"].is_string());

    assert_eq!(
        set_prefs(&state, r#"{"anonymous_mode":true}"#).await,
        StatusCode::OK
    );
    assert!(session.anonymous_mode());
    assert_eq!(prefs().await["anonymous_mode"], true);

    // Absent key leaves it alone.
    assert_eq!(set_prefs(&state, r#"{"dl_limit":0}"#).await, StatusCode::OK);
    assert!(session.anonymous_mode());

    assert_eq!(
        set_prefs(&state, r#"{"anonymous_mode":false}"#).await,
        StatusCode::OK
    );
    assert!(!session.anonymous_mode());
}

#[tokio::test]
async fn preferences_binding_is_writable_and_echoing_it_back_changes_nothing() {
    let (state, session, _output) = qbit_state().await;
    let prefs = || async {
        serde_json::to_value(
            h_app_preferences(axum::extract::State(state.clone()))
                .await
                .0,
        )
        .unwrap()
    };
    let listen = session.listen_addr();
    // A read-modify-write client posts the reported values back: no rebind.
    let p = prefs().await;
    let echo = serde_json::json!({
        "current_network_interface": p["current_network_interface"],
        "current_interface_address": p["current_interface_address"],
    });
    assert_eq!(set_prefs(&state, &echo.to_string()).await, StatusCode::OK);
    assert_eq!(session.listen_addr(), listen);
    assert_eq!(session.bind_status().state, crate::BindLinkState::Unbound);

    // An address that is not local: bound, and the kill switch engages.
    assert_eq!(
        set_prefs(&state, r#"{"current_interface_address":"203.0.113.77"}"#).await,
        StatusCode::OK
    );
    assert!(session.bind_status().kill_switch_engaged);
    assert_eq!(prefs().await["current_interface_address"], "203.0.113.77");

    // Blank releases it.
    assert_eq!(
        set_prefs(&state, r#"{"current_interface_address":""}"#).await,
        StatusCode::OK
    );
    assert!(!session.bind_status().kill_switch_engaged);
    assert_eq!(session.bind_status().state, crate::BindLinkState::Unbound);

    // Bad values are refused and change nothing.
    assert_eq!(
        set_prefs(&state, r#"{"current_interface_address":"not-an-ip"}"#).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        set_prefs(
            &state,
            r#"{"current_network_interface":"rtbit-no-such-if0"}"#
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(session.bind_device_name(), None);
}

#[tokio::test]
async fn app_version_is_on_the_5x_line() {
    assert!(h_app_version().await.starts_with("v5."));
}

#[tokio::test]
async fn build_info_reports_compatible_schema_and_real_bitness() {
    let build_info = serde_json::to_value(h_app_build_info().await.0).unwrap();
    let object = build_info.as_object().unwrap();

    assert_eq!(object.len(), 5);
    for key in ["qt", "libtorrent", "boost", "openssl"] {
        assert!(build_info[key].is_string(), "{key} must be a string");
    }
    assert_eq!(build_info["bitness"], usize::BITS);
    assert_eq!(
        build_info["boost"],
        concat!("rtbit ", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test]
async fn preferences_report_seeding_limits_as_disabled() {
    let (state, _session, _output) = qbit_state().await;
    let preferences =
        serde_json::to_value(h_app_preferences(axum::extract::State(state)).await.0).unwrap();
    assert_eq!(preferences["max_ratio_enabled"], false);
    assert_eq!(preferences["max_seeding_time_enabled"], false);
    assert!(preferences["max_ratio"].is_f64());
    assert!(preferences["max_ratio_act"].is_u64());
    assert!(preferences["max_seeding_time"].is_i64());
}

#[test]
fn sessions_slide_forward_on_use_and_prune_idle_entries() {
    let sessions = QbitSessions::with_idle_ttl(Duration::from_millis(300));
    let live = sessions.create_session();
    std::thread::sleep(Duration::from_millis(200));
    // Still inside the idle window, so this use slides the expiry forward.
    assert!(sessions.validate_session(&live));
    std::thread::sleep(Duration::from_millis(200));
    // 400ms since creation, but only 200ms since last use.
    assert!(sessions.validate_session(&live));

    let stale = sessions.create_session();
    std::thread::sleep(Duration::from_millis(400));
    // `live` and `stale` have both been idle longer than the TTL, so creating
    // a new session prunes them and only `fresh` remains.
    let fresh = sessions.create_session();
    assert_eq!(sessions.sessions.read().len(), 1);
    assert!(!sessions.sessions.read().contains_key(&stale));
    assert!(sessions.validate_session(&fresh));
}

#[test]
fn purge_expired_drops_only_idle_sessions() {
    let sessions = QbitSessions::with_idle_ttl(Duration::from_millis(300));
    let stale = sessions.create_session();
    std::thread::sleep(Duration::from_millis(400));
    sessions
        .sessions
        .write()
        .insert("fresh".into(), std::time::Instant::now());
    assert_eq!(sessions.purge_expired(), 1);
    assert!(!sessions.sessions.read().contains_key(&stale));
    assert!(sessions.validate_session("fresh"));
    assert_eq!(sessions.purge_expired(), 0);
}

#[tokio::test]
async fn set_preferences_partially_applies_speed_limits() {
    let (state, session, _output) = qbit_state().await;
    // Unknown keys are ignored; known keys apply.
    let json = r#"{"dl_limit":1048576,"alt_up_limit":2048,"bogus_key":[1,2],"locale":"de"}"#;
    let body = format!("json={}", urlencoding::encode(json));
    let response = h_app_set_preferences(axum::extract::State(state.clone()), Bytes::from(body))
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::OK);

    let prefs = serde_json::to_value(
        h_app_preferences(axum::extract::State(state.clone()))
            .await
            .0,
    )
    .unwrap();
    assert_eq!(prefs["dl_limit"], 1_048_576);
    assert_eq!(prefs["up_limit"], 0);
    assert_eq!(prefs["alt_up_limit"], 2048);
    assert_eq!(prefs["alt_dl_limit"], 0);
    assert_eq!(session.alt_speed_status().config.upload_rate, Some(2048));

    // -1 clears a limit; untouched keys keep their values.
    let body = format!("json={}", urlencoding::encode(r#"{"dl_limit":-1}"#));
    h_app_set_preferences(axum::extract::State(state.clone()), Bytes::from(body)).await;
    let prefs =
        serde_json::to_value(h_app_preferences(axum::extract::State(state)).await.0).unwrap();
    assert_eq!(prefs["dl_limit"], 0);
    assert_eq!(prefs["alt_up_limit"], 2048);
}

#[test]
fn origin_check_allows_same_origin_and_non_browser_clients() {
    let headers = |origin: Option<&str>, host: Option<&str>| {
        let mut map = http::HeaderMap::new();
        if let Some(origin) = origin {
            map.insert(http::header::ORIGIN, origin.parse().unwrap());
        }
        if let Some(host) = host {
            map.insert(http::header::HOST, host.parse().unwrap());
        }
        map
    };
    assert!(origin_allowed(&headers(None, None)));
    assert!(origin_allowed(&headers(None, Some("10.0.0.2:3030"))));
    assert!(origin_allowed(&headers(
        Some("http://10.0.0.2:3030"),
        Some("10.0.0.2:3030")
    )));
    assert!(origin_allowed(&headers(
        Some("HTTP://Example.TEST:3030/path"),
        Some("example.test:3030")
    )));
    assert!(!origin_allowed(&headers(
        Some("https://evil.example"),
        Some("10.0.0.2:3030")
    )));
    assert!(!origin_allowed(&headers(
        Some("null"),
        Some("10.0.0.2:3030")
    )));
    assert!(!origin_allowed(&headers(
        Some("http://10.0.0.2:3030"),
        None
    )));
}

#[tokio::test]
async fn cross_origin_login_post_is_rejected_by_the_router() {
    let (state, _session, _output) = qbit_state().await;
    let router = super::make_qbit_router(state.api_state.clone());
    let request = http::Request::builder()
        .method("POST")
        .uri("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("host", "10.0.0.2:3030")
        .header("origin", "https://evil.example")
        .body(axum::body::Body::from("username=a&password=b"))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_sets_a_strict_http_only_session_cookie() {
    let (state, _session, _output) = qbit_state().await;
    let router = super::make_qbit_router(state.api_state.clone());
    let request = http::Request::builder()
        .method("POST")
        .uri("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("host", "127.0.0.1:3030")
        .body(axum::body::Body::from("username=a&password=b"))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[http::header::SET_COOKIE]
        .to_str()
        .unwrap();
    assert!(cookie.starts_with("SID="), "cookie: {cookie}");
    for attribute in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(
            cookie.split("; ").any(|a| a == attribute),
            "missing {attribute} in {cookie}"
        );
    }
}

#[test]
fn map_state_reports_queued_and_forced() {
    use super::map_state;
    let (live, paused) = (TorrentStatsState::Live, TorrentStatsState::Paused);
    assert_eq!(map_state(paused, false, true, false), "queuedDL");
    assert_eq!(map_state(paused, true, true, false), "queuedUP");
    assert_eq!(map_state(paused, false, false, false), "stoppedDL");
    assert_eq!(map_state(live, false, false, true), "forcedDL");
    assert_eq!(map_state(live, true, false, true), "forcedUP");
    assert_eq!(map_state(live, true, false, false), "uploading");
}

#[test]
fn queue_preferences_map_to_limits() {
    use super::{SetPreferences, queue_limits_update};
    let prefs = |json: &str| serde_json::from_str::<SetPreferences>(json).unwrap();

    assert_eq!(queue_limits_update(&prefs("{}"), (None, None)), None);
    // Turning queueing on with no limits uses the defaults.
    assert_eq!(
        queue_limits_update(&prefs(r#"{"queueing_enabled":true}"#), (None, None)),
        Some((Some(3), Some(3)))
    );
    assert_eq!(
        queue_limits_update(
            &prefs(r#"{"queueing_enabled":true,"max_active_downloads":2,"max_active_uploads":-1}"#),
            (None, None)
        ),
        Some((Some(2), None))
    );
    // A limit change while queueing is on keeps the other limit.
    assert_eq!(
        queue_limits_update(&prefs(r#"{"max_active_downloads":5}"#), (Some(1), Some(4))),
        Some((Some(5), Some(4)))
    );
    // Limits sent while queueing is off do not turn it on.
    assert_eq!(
        queue_limits_update(&prefs(r#"{"max_active_downloads":5}"#), (None, None)),
        Some((None, None))
    );
    assert_eq!(
        queue_limits_update(&prefs(r#"{"queueing_enabled":false}"#), (Some(1), Some(1))),
        Some((None, None))
    );
}

#[tokio::test]
async fn prio_endpoints_reorder_queue_and_report_priority() {
    let (state, session, output) = qbit_state().await;
    let mut hashes = Vec::new();
    for byte in [0x41u8, 0x42, 0x43] {
        let dir = output.path().join(format!("src{byte}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("payload.bin"), vec![byte; 32 * 1024]).unwrap();
        let torrent = create_torrent(
            &dir,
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
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder: Some(output.path().join("dl").to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        hashes.push(handle.info_hash().as_string());
    }
    let router = super::make_qbit_router(state.api_state.clone());
    let post = |action: &str, body: String| {
        http::Request::builder()
            .method("POST")
            .uri(format!("/torrents/{action}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body))
            .unwrap()
    };
    let priorities = || {
        let router = router.clone();
        let hashes = hashes.clone();
        async move {
            let request = http::Request::builder()
                .uri("/torrents/info")
                .body(axum::body::Body::empty())
                .unwrap();
            let response = router.oneshot(request).await.unwrap();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let list: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
            hashes
                .iter()
                .map(|h| {
                    list.iter().find(|t| t["hash"] == *h).unwrap()["priority"]
                        .as_u64()
                        .unwrap()
                })
                .collect::<Vec<_>>()
        }
    };

    // Queueing off: every priority is 0.
    assert_eq!(priorities().await, vec![0, 0, 0]);
    session.set_queue_limits(Some(1), None).await.unwrap();
    assert_eq!(priorities().await, vec![1, 2, 3]);

    for (action, hash, expected) in [
        ("topPrio", 2, vec![2, 3, 1]),
        ("increasePrio", 1, vec![3, 2, 1]),
        ("bottomPrio", 2, vec![2, 1, 3]),
        ("decreasePrio", 0, vec![3, 1, 2]),
    ] {
        let response = router
            .clone()
            .oneshot(post(action, format!("hashes={}", hashes[hash])))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{action}");
        assert_eq!(priorities().await, expected, "{action}");
    }

    // setForceStart starts the torrent outside the queue.
    let response = router
        .clone()
        .oneshot(post(
            "setForceStart",
            format!("hashes={}&value=true", hashes[0]),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let handle = state
        .api_state
        .api
        .mgr_handle(crate::api::TorrentIdOrHash::parse(&hashes[0]).unwrap())
        .unwrap();
    assert!(handle.is_force_started());
    assert!(!handle.is_paused());
}

#[tokio::test]
async fn queue_and_force_start_routes_succeed() {
    let (state, _session, _output) = qbit_state().await;
    let router = super::make_qbit_router(state.api_state.clone());
    for action in [
        "topPrio",
        "bottomPrio",
        "increasePrio",
        "decreasePrio",
        "setForceStart",
        "toggleSequentialDownload",
        "toggleFirstLastPiecePrio",
    ] {
        let request = http::Request::builder()
            .method("POST")
            .uri(format!("/torrents/{action}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from("hashes=all&value=true"))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{action}");
    }
}

#[tokio::test]
async fn web_seed_routes_round_trip_and_reject_invalid_urls() {
    let (state, session, output) = qbit_state().await;
    let payload = output.path().join("web-seed-payload.bin");
    std::fs::write(&payload, vec![0x72; 32 * 1024]).unwrap();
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
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(output.path().join("dl").to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    let hash = handle.info_hash().as_string();
    let router = super::make_qbit_router(state.api_state.clone());
    let post = |action: &str, body: String| {
        http::Request::builder()
            .method("POST")
            .uri(format!("/torrents/{action}"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body))
            .unwrap()
    };
    let list = || {
        let router = router.clone();
        let hash = hash.clone();
        async move {
            let response = router
                .oneshot(
                    http::Request::builder()
                        .uri(format!("/torrents/webseeds?hash={hash}"))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Vec<serde_json::Value>>(&body).unwrap()
        }
    };

    let response = router
        .clone()
        .oneshot(post(
            "addWebSeeds",
            format!("hash={hash}&urls=https%3A%2F%2Fseed.example%2Fa"),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(list().await[0]["url"], "https://seed.example/a");
    // The native route the Web UI uses reports the same seeds.
    let native = state
        .api_state
        .api
        .api_web_seeds(crate::api::TorrentIdOrHash::Hash(handle.info_hash()))
        .unwrap();
    assert_eq!(native.len(), 1);
    assert_eq!(native[0].url, "https://seed.example/a");

    let response = router
        .clone()
        .oneshot(post(
            "editWebSeed",
            format!(
                "hash={hash}&origUrl=https%3A%2F%2Fseed.example%2Fa&newUrl=https%3A%2F%2Fseed.example%2Fb"
            ),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(list().await[0]["url"], "https://seed.example/b");

    let response = router
        .clone()
        .oneshot(post(
            "removeWebSeeds",
            format!("hash={hash}&urls=https%3A%2F%2Fseed.example%2Fb"),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(list().await.is_empty());

    let response = router
        .oneshot(post("addWebSeeds", format!("hash={hash}&urls=not-a-url")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recheck_endpoint_accepts_qbit_hash_form() {
    let (state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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

    let body = Bytes::from(format!("hashes={}", handle.info_hash().as_string()));
    assert_eq!(
        h_torrents_recheck(axum::extract::State(state), body).await,
        "Ok."
    );
    assert!(matches!(
        handle.stats().state,
        TorrentStatsState::Initializing
    ));
    handle.wait_until_initialized().await.unwrap();
    assert!(matches!(handle.stats().state, TorrentStatsState::Paused));
}

#[tokio::test]
async fn piece_order_toggles_flip_per_torrent_flags() {
    let (state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x52; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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
    assert!(!handle.is_sequential_download());
    assert!(!handle.is_first_last_piece_priority());

    let body = || Bytes::from(format!("hashes={}", handle.info_hash().as_string()));
    let toggle_seq = || {
        super::h_torrents_toggle_sequential_download(axum::extract::State(state.clone()), body())
    };
    let toggle_fl = || {
        super::h_torrents_toggle_first_last_piece_prio(axum::extract::State(state.clone()), body())
    };

    assert_eq!(toggle_seq().await, "Ok.");
    assert!(handle.is_sequential_download());
    assert!(!handle.is_first_last_piece_priority());

    assert_eq!(toggle_fl().await, "Ok.");
    assert!(handle.is_first_last_piece_priority());

    let info = super::build_torrent_info(&handle, &handle.stats(), 0);
    assert!(info.seq_dl);
    assert!(info.f_l_piece_prio);

    assert_eq!(toggle_seq().await, "Ok.");
    assert_eq!(toggle_fl().await, "Ok.");
    assert!(!handle.is_sequential_download());
    assert!(!handle.is_first_last_piece_priority());
}

#[tokio::test]
async fn per_torrent_rate_limits_round_trip_on_handle() {
    use std::num::NonZeroU32;

    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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

    // Defaults to unlimited.
    assert_eq!(handle.rate_limits().download_bps, None);
    assert_eq!(handle.rate_limits().upload_bps, None);

    // Each direction is set independently and persists on the override
    // (this torrent is paused, so there is no live limiter to update).
    handle.set_download_limit(NonZeroU32::new(4096));
    handle.set_upload_limit(NonZeroU32::new(8192));
    assert_eq!(handle.rate_limits().download_bps, NonZeroU32::new(4096));
    assert_eq!(handle.rate_limits().upload_bps, NonZeroU32::new(8192));

    // Setting one leaves the other untouched.
    handle.set_download_limit(NonZeroU32::new(1024));
    assert_eq!(handle.rate_limits().download_bps, NonZeroU32::new(1024));
    assert_eq!(handle.rate_limits().upload_bps, NonZeroU32::new(8192));

    // None clears the limit.
    handle.set_download_limit(None);
    assert_eq!(handle.rate_limits().download_bps, None);
}

#[tokio::test]
async fn rename_file_moves_on_disk_and_updates_metadata_when_paused() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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

    // Discover file 0's real on-disk location from the metadata.
    let old_rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    let old_abs = output.path().join(&old_rel);
    assert!(old_abs.exists(), "expected file at {old_abs:?}");

    // A path escaping the root is rejected before anything moves.
    assert!(
        handle
            .rename_files(&[(0, std::path::PathBuf::from("../escape.bin"))])
            .is_err()
    );
    assert!(old_abs.exists(), "rejected rename must not move anything");

    // A valid rename moves the file on disk and updates file_infos.
    let new_rel = std::path::PathBuf::from("renamed_dir/renamed.bin");
    handle.rename_files(&[(0, new_rel.clone())]).unwrap();
    assert_eq!(
        handle
            .with_metadata(|m| m.file_infos[0].relative_filename.clone())
            .unwrap(),
        new_rel
    );
    assert!(!old_abs.exists(), "old path should be gone");
    assert!(
        output.path().join(&new_rel).exists(),
        "new path should exist"
    );

    // The display-name override is independent of file renames.
    assert!(handle.name().is_some());
    handle.set_display_name(Some("Custom Name".to_string()));
    assert_eq!(handle.name().as_deref(), Some("Custom Name"));
    handle.set_display_name(Some("   ".to_string()));
    assert_ne!(
        handle.name().as_deref(),
        Some("   "),
        "blank name clears override"
    );
}

#[tokio::test]
async fn set_location_relocates_torrent_files_when_paused() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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

    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    let old_abs = output.path().join(&rel);
    assert!(old_abs.exists(), "expected file at {old_abs:?}");

    // Relocate to a sibling directory on the same filesystem.
    let new_root = output.path().join("relocated");
    handle.set_location(new_root.clone()).unwrap();

    assert!(!old_abs.exists(), "old location should be gone");
    assert!(
        new_root.join(&rel).exists(),
        "file should now live under the new root"
    );
}

async fn add_single_file_torrent(
    session: &Arc<crate::Session>,
    root: &std::path::Path,
    paused: bool,
    file_renames: Vec<(usize, std::path::PathBuf)>,
) -> crate::torrent_state::ManagedTorrentHandle {
    let torrent = create_torrent(
        root,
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
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused,
                overwrite: true,
                output_folder: Some(root.to_string_lossy().into_owned()),
                file_renames,
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    handle
}

#[tokio::test]
async fn session_set_location_pauses_live_torrent_and_resumes_it() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), false, Vec::new()).await;
    assert!(handle.live().is_some(), "torrent should be live");
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();

    // The handle-level move still refuses a live torrent...
    let new_root = output.path().join("moved");
    assert!(handle.set_location(new_root.clone()).is_err());

    // ...while the session pauses it for the move and resumes it.
    session
        .set_location(&handle, new_root.clone())
        .await
        .unwrap();
    assert!(
        new_root.join(&rel).exists(),
        "file should be under new root"
    );
    assert!(
        !output.path().join(&rel).exists(),
        "old file should be gone"
    );
    assert_eq!(handle.output_folder(), new_root);
    assert!(
        !handle.is_paused(),
        "torrent should be resumed after the move"
    );
}

#[tokio::test]
async fn session_set_location_copies_live_torrent_across_filesystems() {
    let (_state, session, output) = qbit_state().await;
    let payload = vec![0x5a; 48 * 1024];
    std::fs::write(output.path().join("payload.bin"), &payload).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), false, Vec::new()).await;
    assert!(handle.live().is_some(), "torrent should be live");
    // Act as if the new root were on another volume.
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    let new_root = output.path().join("other-volume");
    session
        .set_location(&handle, new_root.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(new_root.join(&rel)).unwrap(), payload);
    assert!(!output.path().join(&rel).exists(), "source is deleted");
    assert_eq!(handle.output_folder(), new_root);
    assert!(handle.stats().moving.is_none(), "move progress is cleared");
    assert!(!handle.is_paused(), "torrent resumes after the move");
    // No recheck: the torrent is still complete.
    handle.wait_until_initialized().await.unwrap();
    assert!(handle.stats().finished);
}

#[tokio::test]
async fn download_path_stages_incomplete_torrent_and_clearing_moves_it_back() {
    let (_state, session, output) = qbit_state().await;
    let src = output.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("payload.bin"), vec![0x33; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        &src,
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
    // A torrent made from a directory is multi-file: it keeps its `src`
    // folder under both the save path and the download path.
    let save = output.path().join("save");
    let incomplete_root = output.path().join("incomplete");
    let incomplete = incomplete_root.join("src");
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(save.to_string_lossy().into_owned()),
                download_path: Some(incomplete_root.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    assert_eq!(
        handle.output_folder(),
        incomplete,
        "stages in the download path"
    );
    assert_eq!(
        handle.shared().pending_save_path.read().clone(),
        Some(save.clone())
    );

    // A new save path while staged only retargets the completion move.
    let save2 = output.path().join("save2").join("src");
    session.set_save_path(&handle, save2.clone()).await.unwrap();
    assert_eq!(handle.output_folder(), incomplete);
    assert_eq!(
        handle.shared().pending_save_path.read().clone(),
        Some(save2.clone())
    );

    // Clearing the download path moves the data to the save path.
    session.set_download_path(&handle, None).await.unwrap();
    assert_eq!(handle.output_folder(), save2);
    assert!(handle.shared().pending_save_path.read().is_none());
    assert!(handle.shared().download_path.read().is_none());

    // Setting one again stages it there.
    session
        .set_download_path(&handle, Some(incomplete_root.clone()))
        .await
        .unwrap();
    assert_eq!(handle.output_folder(), incomplete);
    assert_eq!(
        handle.shared().pending_save_path.read().clone(),
        Some(save2)
    );
}

#[tokio::test]
async fn auto_management_follows_category_save_path() {
    let (state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("payload.bin"), vec![0x44; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, &data, true, Vec::new()).await;
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    let movies_root = output.path().join("movies");
    // Multi-file (made from a directory): keeps its `data` folder.
    let movies = movies_root.join("data");
    let api = &state.api_state.api;
    api.api_create_or_edit_category("movies".into(), Some(movies_root), Default::default())
        .await
        .unwrap();
    *handle.shared().category.write() = Some("movies".into());

    session.set_auto_management(&handle, true).await.unwrap();
    assert_eq!(handle.output_folder(), movies);
    assert!(movies.join(&rel).exists());

    // Editing the category's save path moves its auto-managed torrents.
    let films_root = output.path().join("films");
    let films = films_root.join("data");
    api.api_create_or_edit_category("movies".into(), Some(films_root), Default::default())
        .await
        .unwrap();
    assert_eq!(handle.output_folder(), films);
    assert!(films.join(&rel).exists());
    assert!(!movies.join(&rel).exists());

    // A manual torrent stays put when the category path changes again.
    session.set_auto_management(&handle, false).await.unwrap();
    let other = output.path().join("other");
    api.api_create_or_edit_category("movies".into(), Some(other), Default::default())
        .await
        .unwrap();
    assert_eq!(handle.output_folder(), films);
}

#[tokio::test]
async fn session_rename_files_works_on_live_torrent_and_reports_renames() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), false, Vec::new()).await;
    assert!(handle.renamed_files().is_empty());

    let new_rel = std::path::PathBuf::from("sub/renamed.bin");
    session
        .rename_files(&handle, &[(0, new_rel.clone())])
        .await
        .unwrap();
    assert!(output.path().join(&new_rel).exists());
    assert_eq!(handle.renamed_files(), vec![(0, new_rel)]);
    assert!(
        !handle.is_paused(),
        "torrent should be resumed after the rename"
    );
}

#[tokio::test]
async fn add_torrent_applies_restored_file_renames() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        output.path(),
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
    // Lay the file out the way an earlier rename would have left it.
    let dest = output.path().join("dest");
    let rel = std::path::PathBuf::from("restored/payload.bin");
    std::fs::create_dir_all(dest.join("restored")).unwrap();
    std::fs::rename(output.path().join("payload.bin"), dest.join(&rel)).unwrap();

    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(dest.to_string_lossy().into_owned()),
                file_renames: vec![(0, rel.clone())],
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    assert_eq!(
        handle
            .with_metadata(|m| m.file_infos[0].relative_filename.clone())
            .unwrap(),
        rel
    );
    assert_eq!(handle.renamed_files(), vec![(0, rel.clone())]);
    // The restored file is recognised as complete data at the renamed path.
    assert!(dest.join(&rel).exists());
    assert!(!dest.join("payload.bin").exists());
}

#[tokio::test]
async fn add_torrent_ignores_invalid_restored_file_renames() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(
        &session,
        output.path(),
        true,
        vec![(0, std::path::PathBuf::from("../escape.bin"))],
    )
    .await;
    assert!(handle.renamed_files().is_empty());
}

#[test]
fn category_filter_supports_qbit_special_values() {
    assert!(matches_category("all", "Linux ISOs"));
    assert!(matches_category("all", ""));
    assert!(matches_category("uncategorized", ""));
    assert!(matches_category("", ""));
    assert!(!matches_category("uncategorized", "Linux ISOs"));
    assert!(matches_category("Linux ISOs", "Linux ISOs"));
    assert!(!matches_category("linux isos", "Linux ISOs"));
}

#[test]
fn qbit_multi_file_names_include_torrent_root_for_save_path_imports() {
    assert_eq!(
        qbit_file_name(Some("release"), "disc/file.bin", true, true),
        Path::new("release").join("disc/file.bin").to_string_lossy()
    );
    assert_eq!(
        qbit_file_name(Some("release"), "single.bin", false, true),
        "single.bin"
    );
    assert_eq!(
        qbit_file_name(Some("release"), "only.bin", true, true),
        Path::new("release").join("only.bin").to_string_lossy()
    );
    assert_eq!(
        qbit_file_name(Some("release"), "disc/file.bin", true, false),
        "disc/file.bin"
    );
}

#[test]
fn test_eta_overflow_safety() {
    // Simulate: very large remaining bytes / very small download speed
    // This should not panic, and should clamp to a safe fallback.
    let remaining: u64 = u64::MAX;
    let dl_speed: u64 = 1;
    let eta_secs = remaining / dl_speed;
    let eta = i64::try_from(eta_secs).unwrap_or(8640000i64);
    assert_eq!(eta, 8640000i64, "should clamp to fallback on overflow");

    // Large but within i64 range
    let remaining: u64 = 1_000_000_000_000;
    let dl_speed: u64 = 100;
    let eta_secs = remaining / dl_speed;
    let eta = i64::try_from(eta_secs).unwrap_or(8640000i64);
    assert_eq!(
        eta, 10_000_000_000i64,
        "should return exact ETA when it fits in i64"
    );

    // Zero speed: the calling code uses a guard, but verify the fallback path
    let dl_speed: u64 = 0;
    let eta = 1_000_000u64
        .checked_div(dl_speed)
        .map(|seconds| i64::try_from(seconds).unwrap_or(8_640_000))
        .unwrap_or(8_640_000);
    assert_eq!(eta, 8640000i64, "zero speed should return 8640000");
}

#[test]
fn test_timestamp_cast_safety() {
    // Current unix timestamp fits in i64, but test the boundary
    let now: u64 = i64::MAX as u64 + 1;
    let result = i64::try_from(now).unwrap_or(i64::MAX);
    assert_eq!(result, i64::MAX, "should clamp to i64::MAX on overflow");

    // Normal timestamp should pass through
    let now: u64 = 1_700_000_000;
    let result = i64::try_from(now).unwrap_or(i64::MAX);
    assert_eq!(result, 1_700_000_000i64);
}

#[test]
fn parse_tags_trims_splits_and_drops_empties() {
    assert_eq!(
        super::parse_tags("tv, , radarr ,,sonarr"),
        vec!["tv".to_string(), "radarr".to_string(), "sonarr".to_string()]
    );
    assert!(super::parse_tags("").is_empty());
    assert!(super::parse_tags("  , ,").is_empty());
}

/// Add a paused torrent over a single file of `byte` repeated, so each
/// call with a different byte yields a distinct info hash.
async fn add_paused_torrent(
    session: &Arc<Session>,
    output: &tempfile::TempDir,
    byte: u8,
) -> crate::torrent_state::ManagedTorrentHandle {
    let dir = output.path().join(format!("src{byte}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("payload.bin"), vec![byte; 32 * 1024]).unwrap();
    let torrent = create_torrent(
        &dir,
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
    handle
}

fn torrent_tags(handle: &crate::torrent_state::ManagedTorrentHandle) -> Vec<String> {
    handle.shared().tags.read().iter().cloned().collect()
}

#[tokio::test]
async fn tag_endpoints_drive_backend_tags() {
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x11).await;
    let b = add_paused_torrent(&session, &output, 0x22).await;
    let (ha, hb) = (a.info_hash().as_string(), b.info_hash().as_string());
    let st = || axum::extract::State(state.clone());
    let form = |s: String| Bytes::from(s);

    // createTags registers tags without touching any torrent.
    h_torrents_create_tags(st(), form("tags=tv, hd".into())).await;
    assert_eq!(session.tags().list(), vec!["hd", "tv"]);
    assert!(torrent_tags(&a).is_empty());

    // addTags assigns tags (registering new ones) to every listed torrent.
    h_torrents_add_tags(st(), form(format!("hashes={ha}|{hb}&tags=tv,new"))).await;
    assert_eq!(torrent_tags(&a), vec!["new", "tv"]);
    assert_eq!(torrent_tags(&b), vec!["new", "tv"]);
    assert!(session.tags().exists("new"));

    // removeTags with a specific tag only drops it from the given torrent.
    h_torrents_remove_tags(st(), form(format!("hashes={ha}&tags=tv"))).await;
    assert_eq!(torrent_tags(&a), vec!["new"]);
    assert_eq!(torrent_tags(&b), vec!["new", "tv"]);

    // setTags replaces the whole tag set.
    h_torrents_set_tags(st(), form(format!("hashes={hb}&tags=only"))).await;
    assert_eq!(torrent_tags(&b), vec!["only"]);

    // renameTag moves the registry entry and every torrent that carries it.
    h_torrents_rename_tag(st(), form("from=only&to=renamed".into())).await;
    assert_eq!(torrent_tags(&b), vec!["renamed"]);
    assert!(!session.tags().exists("only"));
    assert!(session.tags().exists("renamed"));

    // renameTag rejects a comma in either name with 400: tags are
    // comma-separated on the wire, so such a name could never round-trip.
    let response = h_torrents_rename_tag(st(), form("from=renamed&to=with,comma".into()))
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // renameTag reports a conflicting target as 409.
    h_torrents_create_tags(st(), form("tags=exists".into())).await;
    let response = h_torrents_rename_tag(st(), form("from=renamed&to=exists".into()))
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(session.tags().exists("renamed"));

    // deleteTags unregisters a tag and strips it from every torrent.
    h_torrents_delete_tags(st(), form("tags=new".into())).await;
    assert!(torrent_tags(&a).is_empty());
    assert!(!session.tags().exists("new"));

    // removeTags with an empty list clears every tag on the torrent.
    h_torrents_add_tags(st(), form(format!("hashes={ha}&tags=x,y"))).await;
    h_torrents_remove_tags(st(), form(format!("hashes={ha}&tags="))).await;
    assert!(torrent_tags(&a).is_empty());

    // torrents/info exposes the tags and filters by them; an empty tag
    // selects untagged torrents.
    let info = |tag: &str| {
        let state = state.clone();
        let tag = tag.to_owned();
        async move {
            let query = super::TorrentsInfoQuery {
                tag: Some(tag),
                ..Default::default()
            };
            let response = h_torrents_info(axum::extract::State(state), super::QbitParams(query))
                .await
                .into_response();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Vec<serde_json::Value>>(&body).unwrap()
        }
    };
    let only = info("renamed").await;
    assert_eq!(only.len(), 1);
    assert_eq!(only[0]["hash"], hb);
    assert_eq!(only[0]["tags"], "renamed");
    let untagged = info("").await;
    assert_eq!(untagged.len(), 1);
    assert_eq!(untagged[0]["hash"], ha);
    assert!(info("missing").await.is_empty());
}

#[tokio::test]
async fn native_tag_endpoints_drive_backend_tags() {
    use crate::http_api::handlers::torrents::{
        BulkTagsRequest, RenameTagRequest, TagNamesRequest, h_bulk_set_torrent_tags, h_create_tags,
        h_delete_tags, h_rename_tag,
    };
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x44).await;
    let st = || axum::extract::State(state.api_state.clone());
    let names = |t: &[&str]| {
        axum::Json(TagNamesRequest {
            tags: t.iter().map(|s| (*s).to_owned()).collect(),
        })
    };

    // create registers tags without touching any torrent.
    h_create_tags(st(), names(&["tv", "hd"])).await.unwrap();
    assert_eq!(session.tags().list(), vec!["hd", "tv"]);
    assert!(torrent_tags(&a).is_empty());

    // set replaces a torrent's tag set, registering new tags.
    let id = u64::try_from(a.id()).unwrap();
    let set = |tags: &[&str]| {
        axum::Json(BulkTagsRequest {
            ids: vec![id],
            tags: tags.iter().map(|s| (*s).to_owned()).collect(),
        })
    };
    h_bulk_set_torrent_tags(st(), set(&["tv", "fresh"])).await;
    assert_eq!(torrent_tags(&a), vec!["fresh", "tv"]);
    assert!(session.tags().exists("fresh"));
    h_bulk_set_torrent_tags(st(), set(&["hd"])).await;
    assert_eq!(torrent_tags(&a), vec!["hd"]);

    // rename moves the registry entry and the torrent's tag.
    let rename = |from: &str, to: &str| {
        axum::Json(RenameTagRequest {
            from: from.to_owned(),
            to: to.to_owned(),
        })
    };
    h_rename_tag(st(), rename("hd", "uhd")).await.unwrap();
    assert_eq!(torrent_tags(&a), vec!["uhd"]);
    assert!(!session.tags().exists("hd"));
    let err = h_rename_tag(st(), rename("uhd", "tv")).await.err().unwrap();
    assert_eq!(err.status(), StatusCode::CONFLICT);
    let err = h_rename_tag(st(), rename("uhd", "a,b"))
        .await
        .err()
        .unwrap();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);

    // delete unregisters a tag and strips it from the torrent.
    h_delete_tags(st(), names(&["uhd"])).await.unwrap();
    assert!(torrent_tags(&a).is_empty());
    assert!(!session.tags().exists("uhd"));
}

#[tokio::test]
async fn legacy_tag_store_is_imported_once() {
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x33).await;
    let path = output.path().join("qbit-tags.json");
    let legacy = serde_json::json!({
        "all": ["movies"],
        "per_torrent": {
            a.info_hash().as_string(): ["hd"],
            "f".repeat(40): ["gone"],
        },
    });
    std::fs::write(&path, legacy.to_string()).unwrap();

    super::migrate_legacy_tag_store(&state.api_state.api, &path).await;

    assert_eq!(torrent_tags(&a), vec!["hd"]);
    assert_eq!(session.tags().list(), vec!["hd", "movies"]);
    assert!(!path.exists());
    assert!(path.with_extension("json.migrated").exists());
}

#[tokio::test]
async fn legacy_tag_store_skips_invalid_tags_and_imports_the_rest() {
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x34).await;
    let path = output.path().join("qbit-tags.json");
    let oversized = "x".repeat(crate::api::MAX_TAG_NAME_CHARS + 1);
    let legacy = serde_json::json!({
        "all": ["movies", oversized.clone(), "a,b"],
        "per_torrent": {
            a.info_hash().as_string(): ["hd", oversized, "c,d"],
        },
    });
    std::fs::write(&path, legacy.to_string()).unwrap();

    super::migrate_legacy_tag_store(&state.api_state.api, &path).await;

    assert_eq!(torrent_tags(&a), vec!["hd"]);
    assert_eq!(session.tags().list(), vec!["hd", "movies"]);
    assert!(!path.exists());
    assert!(path.with_extension("json.migrated").exists());
}

#[tokio::test]
async fn unreadable_legacy_tag_store_is_left_in_place() {
    let (state, session, output) = qbit_state().await;
    let path = output.path().join("qbit-tags.json");
    std::fs::write(&path, b"{ not json").unwrap();
    super::migrate_legacy_tag_store(&state.api_state.api, &path).await;
    assert!(path.exists());
    assert!(session.tags().list().is_empty());
}

#[test]
fn matches_tag_treats_empty_as_untagged() {
    let tags: std::collections::BTreeSet<String> = ["tv".to_owned()].into();
    assert!(super::matches_tag("tv", &tags));
    assert!(!super::matches_tag("hd", &tags));
    assert!(!super::matches_tag("", &tags));
    assert!(super::matches_tag("", &Default::default()));
}

#[test]
fn offset_limit_pagination_matches_qbittorrent_semantics() {
    use super::apply_offset_limit;
    let v = || vec![0, 1, 2, 3, 4];
    // Normal window.
    assert_eq!(apply_offset_limit(v(), 1, Some(2)), vec![1, 2]);
    // Offset past the end -> empty (not the whole list).
    assert_eq!(apply_offset_limit(v(), 5, None), Vec::<i32>::new());
    assert_eq!(apply_offset_limit(v(), 99, Some(3)), Vec::<i32>::new());
    // Offset exactly at the end -> empty.
    assert_eq!(apply_offset_limit(v(), 5, None), Vec::<i32>::new());
    // limit == 0 means no limit.
    assert_eq!(apply_offset_limit(v(), 0, Some(0)), vec![0, 1, 2, 3, 4]);
    // No offset, no limit.
    assert_eq!(apply_offset_limit(v(), 0, None), vec![0, 1, 2, 3, 4]);
}

#[test]
fn share_limit_wire_encoding_round_trips() {
    use super::{minutes_from_qbit, minutes_to_qbit, ratio_from_qbit, ratio_to_qbit};
    use std::time::Duration;
    assert_eq!(ratio_from_qbit(-1.0), None);
    assert_eq!(ratio_from_qbit(-2.0), None);
    assert_eq!(ratio_from_qbit(0.0), Some(0.0));
    assert_eq!(ratio_to_qbit(ratio_from_qbit(1.5)), 1.5);
    assert_eq!(ratio_to_qbit(None), -1.0);
    assert_eq!(minutes_from_qbit(-1), None);
    assert_eq!(minutes_from_qbit(-2), None);
    assert_eq!(minutes_from_qbit(90), Some(Duration::from_mins(90)));
    assert_eq!(minutes_to_qbit(minutes_from_qbit(90)), 90);
    assert_eq!(minutes_to_qbit(None), -1);
}

#[test]
fn torrent_creator_task_store_lifecycle() {
    let creator = QbitTorrentCreator::default();
    let id = creator.new_task(CreatorParams {
        source_path: "/data/movie".to_string(),
        ..Default::default()
    });
    let task = creator.get(&id).unwrap();
    assert!(matches!(task.status, CreatorStatus::Running));
    assert_eq!(task.params.source_path, "/data/movie");
    assert_eq!(creator.all().len(), 1);

    creator.finish(
        &id,
        Some(bytes::Bytes::from_static(b"torrent")),
        "abc".to_string(),
    );
    let task = creator.get(&id).unwrap();
    assert!(matches!(task.status, CreatorStatus::Finished));
    assert_eq!(task.info_hash.as_deref(), Some("abc"));
    assert_eq!(task.torrent_bytes.as_deref(), Some(&b"torrent"[..]));

    let failing = creator.new_task(CreatorParams::default());
    creator.fail(&failing, "boom".to_string());
    let task = creator.get(&failing).unwrap();
    assert!(matches!(task.status, CreatorStatus::Failed));
    assert_eq!(task.error.as_deref(), Some("boom"));

    assert!(creator.remove(&id));
    assert!(!creator.remove(&id));
    assert!(creator.get(&id).is_none());
    assert_eq!(creator.all().len(), 1);
}

#[tokio::test]
async fn torrentcreator_add_task_produces_a_torrent_file() {
    let (state, _session, output) = qbit_state().await;
    std::fs::write(output.path().join("data.bin"), vec![7u8; 4096]).unwrap();

    let body = Bytes::from(format!("sourcePath={}", output.path().to_string_lossy()));
    let response = h_torrentcreator_add_task(axum::extract::State(state.clone()), body)
        .await
        .into_response();
    assert_eq!(response.status(), StatusCode::OK);

    // The task is registered synchronously; poll it to completion.
    let all = state.creator.all();
    assert_eq!(all.len(), 1);
    let (id, _) = all.into_iter().next().unwrap();
    for _ in 0..200 {
        if !matches!(
            state.creator.get(&id).unwrap().status,
            CreatorStatus::Running
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let task = state.creator.get(&id).unwrap();
    assert!(
        matches!(task.status, CreatorStatus::Finished),
        "creation did not finish: {:?}",
        task.error
    );
    assert!(
        task.torrent_bytes.is_some(),
        "expected generated torrent bytes"
    );
    assert!(task.info_hash.is_some());
}

async fn wait_for_creator_task(state: &QbitState, id: &str) -> CreatorTask {
    for _ in 0..250 {
        let task = state.creator.get(id).unwrap();
        if task.status != CreatorStatus::Running {
            return task;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("creator task {id} did not finish");
}

fn task_id_of(response: axum::response::Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let all =
        futures::executor::block_on(axum::body::to_bytes(response.into_body(), 1 << 16)).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&all).unwrap();
    json["taskID"].as_str().unwrap().to_owned()
}

#[test]
fn creator_params_validate_and_parse_the_form() {
    let form = |body: &str| -> AddTaskForm { serde_urlencoded::from_str(body).unwrap() };

    assert!(creator_params(form("")).is_err());
    assert!(creator_params(form("sourcePath=/d&format=v2")).is_err());
    assert!(creator_params(form("sourcePath=/d&format=hybrid")).is_err());
    assert!(creator_params(form("sourcePath=/d&format=v9")).is_err());
    assert!(creator_params(form("sourcePath=/d&pieceSize=1000")).is_err());
    assert!(creator_params(form("sourcePath=/d&pieceSize=8192")).is_err());

    let params = creator_params(form(
        "sourcePath=/d&pieceSize=65536&private=true&startSeeding=1&comment=hi\
         &trackers=http%3A%2F%2Fa%2Fann%7Chttp%3A%2F%2Fb%2Fann%0A%0Ahttp%3A%2F%2Fc%2Fann\
         &urlSeeds=http%3A%2F%2Fseed%2F%0A",
    ))
    .unwrap();
    assert_eq!(params.format, "v1");
    assert_eq!(params.piece_size, 65536);
    assert!(params.private);
    assert!(params.start_seeding);
    assert_eq!(params.comment, "hi");
    assert_eq!(
        params.trackers,
        vec!["http://a/ann", "http://b/ann", "http://c/ann"]
    );
    assert_eq!(params.url_seeds, vec!["http://seed/"]);
}

#[tokio::test]
async fn torrentcreator_add_task_honours_private_comment_seeds_and_file_path() {
    let (state, _session, output) = qbit_state().await;
    let src = output.path().join("src");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("data.bin"), vec![7u8; 40_000]).unwrap();
    let out_file = output.path().join("made.torrent");

    let body = serde_urlencoded::to_string([
        ("sourcePath", src.to_string_lossy().as_ref()),
        ("torrentFilePath", out_file.to_string_lossy().as_ref()),
        ("private", "true"),
        ("comment", "made by test"),
        ("trackers", "http://t1/announce|http://t2/announce"),
        ("urlSeeds", "http://seed.example/"),
        ("pieceSize", "16384"),
    ])
    .unwrap();
    let response =
        h_torrentcreator_add_task(axum::extract::State(state.clone()), Bytes::from(body))
            .await
            .into_response();
    let id = task_id_of(response);
    let task = wait_for_creator_task(&state, &id).await;
    assert_eq!(task.status, CreatorStatus::Finished, "{:?}", task.error);

    let bytes = task.torrent_bytes.unwrap();
    assert_eq!(std::fs::read(&out_file).unwrap(), bytes.as_ref());
    let meta = librtbit_core::torrent_metainfo::torrent_from_bytes(&bytes).unwrap();
    assert!(meta.info.data.private);
    assert_eq!(meta.info.data.piece_length, 16384);
    assert_eq!(
        meta.comment.as_ref().map(|c| c.as_ref()),
        Some(&b"made by test"[..])
    );
    let trackers: Vec<_> = meta.iter_announce().map(|t| t.as_ref().to_vec()).collect();
    assert_eq!(
        trackers,
        vec![
            b"http://t1/announce".to_vec(),
            b"http://t2/announce".to_vec()
        ]
    );
    let seeds: Vec<_> = meta
        .url_list
        .as_ref()
        .unwrap()
        .iter()
        .map(|u| u.as_ref().to_vec())
        .collect();
    assert_eq!(seeds, vec![b"http://seed.example/".to_vec()]);

    let status = creator_task_status(id.clone(), state.creator.get(&id).unwrap());
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["status"], "Finished");
    assert_eq!(json["progress"], 100.0);
    assert_eq!(json["private"], true);
    assert_eq!(json["pieceSize"], 16384);
    assert!(json["timeFinished"].is_string());
}

#[tokio::test]
async fn torrentcreator_start_seeding_adds_the_torrent_to_the_session() {
    let (state, session, output) = qbit_state().await;
    let src = output.path().join("seedme");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("a.bin"), vec![3u8; 20_000]).unwrap();

    let body = serde_urlencoded::to_string([
        ("sourcePath", src.to_string_lossy().as_ref()),
        ("startSeeding", "true"),
    ])
    .unwrap();
    let response =
        h_torrentcreator_add_task(axum::extract::State(state.clone()), Bytes::from(body))
            .await
            .into_response();
    let id = task_id_of(response);
    let task = wait_for_creator_task(&state, &id).await;
    assert_eq!(task.status, CreatorStatus::Finished, "{:?}", task.error);

    let info_hash =
        <librtbit_core::Id20 as std::str::FromStr>::from_str(task.info_hash.as_deref().unwrap())
            .unwrap();
    let handle = session
        .get(crate::api::TorrentIdOrHash::Hash(info_hash))
        .expect("created torrent should be managed");
    assert_eq!(handle.output_folder(), src);
}

#[tokio::test]
async fn torrentcreator_failed_task_and_unknown_ids() {
    let (state, _session, output) = qbit_state().await;
    let missing = output.path().join("does-not-exist");
    let body = format!("sourcePath={}", missing.to_string_lossy());
    let response =
        h_torrentcreator_add_task(axum::extract::State(state.clone()), Bytes::from(body))
            .await
            .into_response();
    let id = task_id_of(response);
    let task = wait_for_creator_task(&state, &id).await;
    assert_eq!(task.status, CreatorStatus::Failed);
    assert!(task.error.is_some());

    let file = h_torrentcreator_torrent_file(
        axum::extract::State(state.clone()),
        super::QbitParams(RequiredTaskIdQuery {
            task_id: id.clone(),
        }),
    )
    .await;
    assert_eq!(file.status(), StatusCode::CONFLICT);
    let unknown = h_torrentcreator_torrent_file(
        axum::extract::State(state.clone()),
        super::QbitParams(RequiredTaskIdQuery {
            task_id: "nope".into(),
        }),
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let deleted = h_torrentcreator_delete_task(
        axum::extract::State(state.clone()),
        Bytes::from(format!("taskID={id}")),
    )
    .await;
    assert_eq!(deleted.status(), StatusCode::OK);
    let again = h_torrentcreator_delete_task(
        axum::extract::State(state.clone()),
        Bytes::from(format!("taskID={id}")),
    )
    .await;
    assert_eq!(again.status(), StatusCode::NOT_FOUND);

    let bad = h_torrentcreator_add_task(
        axum::extract::State(state.clone()),
        Bytes::from_static(b"sourcePath=/x&format=v2"),
    )
    .await
    .into_response();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert!(state.creator.all().is_empty());
}

#[test]
fn tracker_status_maps_to_qbit_codes() {
    use super::qbit_tracker_status;
    use tracker_comms::TrackerAnnounceState::*;
    assert_eq!(qbit_tracker_status(Disabled), 0);
    assert_eq!(qbit_tracker_status(NotContacted), 1);
    assert_eq!(qbit_tracker_status(Working), 2);
    assert_eq!(qbit_tracker_status(Updating), 3);
    assert_eq!(qbit_tracker_status(Error), 4);
}

#[test]
fn tracker_info_maps_tier_and_completed_count() {
    use super::qbit_tracker_info;
    use tracker_comms::{TrackerAnnounceState, TrackerStatus};

    let info = qbit_tracker_info(TrackerStatus {
        url: "https://tracker.example/announce".to_owned(),
        state: TrackerAnnounceState::Working,
        tier: 3,
        seeders: Some(4),
        leechers: Some(2),
        peers_returned: Some(6),
        num_downloaded: Some(17),
        last_announce_unix: Some(1),
        interval_secs: Some(60),
        last_error: None,
    });

    assert_eq!(info.tier, 3);
    assert_eq!(info.num_downloaded, 17);
}

#[test]
fn rate_limit_conversions_round_trip_and_treat_zero_as_unlimited() {
    use std::num::NonZeroU32;
    assert_eq!(super::limit_to_bps(0), None);
    assert_eq!(super::bps_to_u64(None), 0);
    assert_eq!(super::limit_to_bps(1024), NonZeroU32::new(1024));
    assert_eq!(super::bps_to_u64(NonZeroU32::new(1024)), 1024);
    // Values beyond u32 saturate rather than overflow.
    assert_eq!(super::limit_to_bps(u64::MAX), NonZeroU32::new(u32::MAX));
}

#[test]
fn per_torrent_limit_treats_non_positive_as_unlimited() {
    use std::num::NonZeroU32;
    assert_eq!(super::parse_torrent_limit(0), None);
    assert_eq!(super::parse_torrent_limit(-1), None);
    assert_eq!(super::parse_torrent_limit(-999), None);
    assert_eq!(super::parse_torrent_limit(2048), NonZeroU32::new(2048));
    assert_eq!(
        super::parse_torrent_limit(i64::MAX),
        NonZeroU32::new(u32::MAX)
    );
}

#[tokio::test]
async fn clientdata_survives_reopen_and_null_removes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qbit-clientdata.json");
    let store = super::ClientDataStore::open(Some(path.clone()));
    let changes = serde_json::json!({"a": 1, "b": "x"});
    store
        .store(changes.as_object().unwrap().clone())
        .await
        .unwrap();
    let removal = serde_json::json!({"a": null});
    store
        .store(removal.as_object().unwrap().clone())
        .await
        .unwrap();

    let reopened = super::ClientDataStore::open(Some(path.clone()));
    assert_eq!(
        serde_json::Value::Object(reopened.load(&[]).await),
        serde_json::json!({"b": "x"})
    );

    // A corrupt file starts empty instead of failing the router.
    std::fs::write(&path, b"not json").unwrap();
    assert!(
        super::ClientDataStore::open(Some(path))
            .load(&[])
            .await
            .is_empty()
    );
}

#[test]
fn content_layout_sets_the_output_folder() {
    use super::ContentLayout;
    let opts = |layout: ContentLayout, single: Option<&str>| {
        let mut opts = AddTorrentOptions::default();
        layout.apply(&mut opts, "/data", single);
        (opts.output_folder, opts.output_folder_root)
    };
    assert_eq!(ContentLayout::parse("Subfolder"), ContentLayout::Subfolder);
    assert_eq!(
        ContentLayout::parse("NoSubfolder"),
        ContentLayout::NoSubfolder
    );
    assert_eq!(ContentLayout::parse("Original"), ContentLayout::Original);
    assert_eq!(ContentLayout::parse("bogus"), ContentLayout::Original);
    assert_eq!(
        opts(ContentLayout::Original, None),
        (None, Some("/data".to_owned()))
    );
    assert_eq!(
        opts(ContentLayout::NoSubfolder, None),
        (Some("/data".to_owned()), None)
    );
    assert_eq!(
        opts(ContentLayout::Subfolder, Some("show.mkv")),
        (Some("/data/show".to_owned()), None)
    );
    // The name of a URL/magnet single-file torrent is unknown before the add.
    assert_eq!(
        opts(ContentLayout::Subfolder, None),
        (None, Some("/data".to_owned()))
    );
}

#[test]
fn incomplete_read_only_payload_reports_missing_files() {
    use super::qbit_state_for;
    use crate::torrent_state::{READ_ONLY_INCOMPLETE_PAYLOAD, stats::TorrentStats};
    let stats = |error: Option<&str>| TorrentStats {
        state: TorrentStatsState::Paused,
        file_progress: Vec::new(),
        error: error.map(str::to_owned),
        progress_bytes: 0,
        uploaded_bytes: 0,
        total_bytes: 10,
        finished: false,
        live: None,
        queued_for_init: None,
        moving: None,
        move_error: None,
    };
    let mut checking = stats(None);
    checking.state = TorrentStatsState::Initializing;
    checking.queued_for_init = Some(false);
    assert_eq!(qbit_state_for(&checking, false, false), "checkingDL");
    checking.queued_for_init = Some(true);
    assert_eq!(qbit_state_for(&checking, false, false), "queuedForChecking");
    assert_eq!(
        qbit_state_for(&stats(Some(READ_ONLY_INCOMPLETE_PAYLOAD)), false, false),
        "missingFiles"
    );
    assert_eq!(qbit_state_for(&stats(None), false, false), "stoppedDL");
    assert!(super::matches_filter(
        "errored",
        "missingFiles",
        &stats(Some(READ_ONLY_INCOMPLETE_PAYLOAD))
    ));
    assert!(!super::matches_filter(
        "running",
        "missingFiles",
        &stats(None)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn free_space_at_path_answers_only_under_download_roots() {
    use super::{FreeSpaceQuery, h_app_get_free_space_at_path};
    let (state, _session, output) = qbit_state().await;
    let ask = |path: String| {
        let state = state.clone();
        async move {
            h_app_get_free_space_at_path(
                axum::extract::State(state),
                super::QbitParams(FreeSpaceQuery { path }),
            )
            .await
        }
    };
    let root = output.path().to_string_lossy().into_owned();
    let child = output
        .path()
        .join("not/yet/created")
        .to_string_lossy()
        .into_owned();
    for allowed in [root.clone(), child] {
        let response = ask(allowed).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(std::str::from_utf8(&body).unwrap().parse::<u64>().is_ok());
    }
    for refused in [
        String::new(),
        "/".to_owned(),
        "/tmp".to_owned(),
        format!("{root}/../.."),
        format!("{root}-sibling"),
    ] {
        assert_eq!(ask(refused).await.status(), StatusCode::BAD_REQUEST);
    }
}

mod completed_move {
    use super::*;
    use crate::SessionPersistenceConfig;
    use crate::http_api::handlers::qbit::{qbit_content_path, qbit_save_path};

    async fn session_with_persistence(
        output: &Path,
        db: &Path,
        completed: Option<std::path::PathBuf>,
    ) -> Arc<Session> {
        Session::new_with_opts(
            output.to_owned(),
            SessionOptions {
                disable_dht: true,
                disable_local_service_discovery: true,
                persistence: Some(SessionPersistenceConfig::Json {
                    folder: Some(db.to_owned()),
                }),
                completed_folder: completed,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    /// A finished torrent whose payload (`files`, as relative names) already
    /// sits in `data`; the torrent is added paused so nothing else races.
    async fn add_finished(
        session: &Arc<Session>,
        data: &Path,
        files: &[&str],
    ) -> crate::torrent_state::ManagedTorrentHandle {
        add_finished_opts(session, data, files, false).await
    }

    /// As `add_finished`; `root_from_name` is what a native-API (Web UI)
    /// add sets.
    async fn add_finished_opts(
        session: &Arc<Session>,
        data: &Path,
        files: &[&str],
        root_from_name: bool,
    ) -> crate::torrent_state::ManagedTorrentHandle {
        for f in files {
            let p = data.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![0x37; 20 * 1024]).unwrap();
        }
        let torrent = create_torrent(
            data,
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
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder: Some(data.to_string_lossy().into_owned()),
                    output_folder_root_from_name: root_from_name,
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        handle
    }

    fn name_of(handle: &crate::torrent_state::ManagedTorrentHandle) -> String {
        handle.name().unwrap()
    }

    async fn check_move_updates_reported_paths(files: &[&str]) {
        let dir = tempfile::tempdir().unwrap();
        // The payload sits in the download folder: only such data is moved.
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        let handle = add_finished(&session, &data, files).await;
        let old_save = qbit_save_path(&handle);

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        for f in files {
            assert!(completed.join(f).exists(), "{f} should be in completed");
            assert!(!data.join(f).exists(), "{f} should be gone from source");
        }
        let save = qbit_save_path(&handle);
        assert_ne!(save, old_save);
        assert_eq!(save, completed.to_string_lossy());
        assert_eq!(
            qbit_content_path(&handle, &name_of(&handle)),
            completed.join(name_of(&handle)).to_string_lossy()
        );

        // The new location is persisted: a restarted session restores the
        // torrent at the completed folder.
        session.stop().await;
        drop(handle);
        drop(session);
        let restarted =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        let restored = restarted.with_torrents(|it| it.map(|(_, h)| h.clone()).collect::<Vec<_>>());
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].output_folder(), completed);
        assert_eq!(qbit_save_path(&restored[0]), completed.to_string_lossy());
        restarted.stop().await;
    }

    #[tokio::test]
    async fn completed_move_updates_qbit_paths_single_file() {
        check_move_updates_reported_paths(&["single.bin"]).await;
    }

    #[tokio::test]
    async fn completed_move_updates_qbit_paths_multi_file() {
        check_move_updates_reported_paths(&["a.bin", "sub/b.bin"]).await;
    }

    #[tokio::test]
    async fn failed_completed_move_keeps_old_location() {
        let dir = tempfile::tempdir().unwrap();
        // The payload sits in the download folder: only such data is moved.
        let data = dir.path().join("out");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        let handle = add_finished(&session, &data, &["single.bin"]).await;
        let old_save = qbit_save_path(&handle);

        // A regular file where a directory is needed makes the move fail.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let result = session
            .move_completed_torrent(handle.id(), &handle, blocker.join("completed"))
            .await;
        assert!(result.is_err());
        assert!(data.join("single.bin").exists());
        assert_eq!(qbit_save_path(&handle), old_save);
        assert_eq!(handle.output_folder(), data);
        session.stop().await;
    }

    #[tokio::test]
    async fn completion_watcher_moves_and_reports_new_location() {
        let dir = tempfile::tempdir().unwrap();
        // The payload sits in the download folder: only such data is moved.
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session = session_with_persistence(
            &dir.path().join("out"),
            &dir.path().join("db"),
            Some(completed.clone()),
        )
        .await;
        let handle = add_finished(&session, &data, &["single.bin"]).await;
        session.unpause(&handle).await.unwrap();

        // Completion is detected on start; wait for the resulting move.
        tokio::time::timeout(Duration::from_secs(60), async {
            while handle.output_folder() != completed {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("torrent was not moved to the completed folder");
        assert_eq!(qbit_save_path(&handle), completed.to_string_lossy());
        assert!(completed.join("single.bin").exists());
        session.stop().await;
    }

    /// Read `buf.len()` bytes at `offset` of file `file_id` through the
    /// torrent's own storage handles (what seeding reads from).
    fn read_through_storage(
        handle: &crate::torrent_state::ManagedTorrentHandle,
        file_id: usize,
        offset: u64,
        buf: &mut [u8],
    ) -> anyhow::Result<()> {
        let g = handle.locked.read();
        let files = match &g.state {
            crate::ManagedTorrentState::Paused(p) => &*p.files,
            crate::ManagedTorrentState::Live(l) => &*l.files,
            s => anyhow::bail!("unexpected state {}", s.name()),
        };
        files.pread_exact(file_id, offset, buf)
    }

    #[tokio::test]
    async fn cross_device_fallback_reanchors_live_torrent_storage() {
        let dir = tempfile::tempdir().unwrap();
        // The payload sits in the download folder: only such data is moved.
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        // Force the copy+delete fallback (as for separate volumes).
        session
            .force_copy_fallback
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let files = ["a.bin", "sub/b.bin"];
        let handle = add_finished(&session, &data, &files).await;
        session.unpause(&handle).await.unwrap();
        assert!(handle.live().is_some(), "torrent should be seeding");

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        for f in files {
            assert!(completed.join(f).exists());
            assert!(!data.join(f).exists(), "{f} should be deleted from source");
        }
        assert!(!data.join("sub").exists(), "emptied subdir is pruned");
        assert!(handle.live().is_some(), "torrent resumes seeding");
        assert_eq!(qbit_save_path(&handle), completed.to_string_lossy());

        // Seeding reads from the new files, not from stale handles to the
        // deleted sources: an open handle to a deleted file would still return
        // the old bytes, so change the new copies in place and expect to see that.
        // File ids follow the torrent's own file order, which comes from the
        // directory walk at creation and differs between filesystems, so map
        // each id to its path through the metadata rather than `files`.
        let torrent_files: Vec<std::path::PathBuf> = handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .map(|fi| fi.relative_filename.clone())
                    .collect()
            })
            .unwrap();
        assert_eq!(torrent_files.len(), files.len());
        for (file_id, relative) in torrent_files.iter().enumerate() {
            let new_file = completed.join(relative);
            std::fs::write(&new_file, vec![0x55u8; 20 * 1024]).unwrap();
            let mut buf = vec![0u8; 1024];
            read_through_storage(&handle, file_id, 0, &mut buf).unwrap();
            assert!(
                buf.iter().all(|b| *b == 0x55),
                "file {file_id} ({relative:?}) is not read from its new location: first \
                 bytes {:#04x?} (0x37 = stale handle to the old file, 0x55 = new file), \
                 new file {new_file:?}, override {:?}",
                &buf[..8],
                handle.output_folder()
            );
        }
        session.stop().await;
    }

    /// A file renamed after download is moved from its renamed path.
    async fn check_completed_move_of_renamed_file(force_copy: bool) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        session
            .force_copy_fallback
            .store(force_copy, std::sync::atomic::Ordering::Relaxed);
        let handle = add_finished(&session, &data, &["a.bin", "sub/b.bin"]).await;
        let renamed = std::path::PathBuf::from("renamed/x.bin");
        let (renamed_id, other) = handle
            .with_metadata(|m| (0usize, m.file_infos[1].relative_filename.clone()))
            .unwrap();
        session
            .rename_files(&handle, &[(renamed_id, renamed.clone())])
            .await
            .unwrap();
        assert!(data.join(&renamed).exists());

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(handle.output_folder(), completed);
        for f in [&renamed, &other] {
            assert!(completed.join(f).exists(), "{f:?} should be in completed");
            assert!(!data.join(f).exists(), "{f:?} should be gone from source");
        }
        session.stop().await;
    }

    #[tokio::test]
    async fn cross_device_move_of_renamed_file() {
        check_completed_move_of_renamed_file(true).await;
    }

    #[tokio::test]
    async fn same_filesystem_move_of_renamed_file() {
        check_completed_move_of_renamed_file(false).await;
    }

    /// A selective download (only_files) whose selected file shares a piece
    /// with an unselected file that has data on disk. Storage writes a chunk
    /// into every file it spans, so the unselected file holds part of a piece
    /// that counts as have: the move must carry it, or the torrent would seed
    /// zeros for that range from an empty placeholder.
    async fn check_completed_move_of_only_files_torrent(force_copy: bool) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        session
            .force_copy_fallback
            .store(force_copy, std::sync::atomic::Ordering::Relaxed);
        // 20 KiB + 20 KiB with 16 KiB pieces: piece 1 (16..32 KiB) spans both
        // files whichever order the directory walk gives them.
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("wanted.bin"), vec![0x11; 20 * 1024]).unwrap();
        std::fs::write(data.join("skipped.bin"), vec![0x22; 20 * 1024]).unwrap();
        let torrent = create_torrent(
            &data,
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
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder: Some(data.to_string_lossy().into_owned()),
                    only_files_regex: Some("wanted".to_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        assert_eq!(handle.only_files().map(|o| o.len()), Some(1));

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(handle.output_folder(), completed);
        for (f, byte) in [("wanted.bin", 0x11u8), ("skipped.bin", 0x22u8)] {
            assert_eq!(
                std::fs::read(completed.join(f)).unwrap(),
                vec![byte; 20 * 1024],
                "{f} must arrive at the destination with its data"
            );
            assert!(!data.join(f).exists(), "{f} should be gone from source");
        }

        // The boundary piece reads back correctly through the torrent's storage.
        let torrent_files: Vec<std::path::PathBuf> = handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .map(|fi| fi.relative_filename.clone())
                    .collect()
            })
            .unwrap();
        for (file_id, relative) in torrent_files.iter().enumerate() {
            let byte = if relative == std::path::Path::new("skipped.bin") {
                0x22u8
            } else {
                0x11u8
            };
            let mut buf = vec![0u8; 20 * 1024];
            read_through_storage(&handle, file_id, 0, &mut buf).unwrap();
            assert!(
                buf.iter().all(|b| *b == byte),
                "{relative:?} does not read back after the move"
            );
        }
        session.stop().await;
    }

    #[tokio::test]
    async fn cross_device_move_of_only_files_torrent() {
        check_completed_move_of_only_files_torrent(true).await;
    }

    #[tokio::test]
    async fn same_filesystem_move_of_only_files_torrent() {
        check_completed_move_of_only_files_torrent(false).await;
    }

    /// A move never overwrites a file already in the completed folder, on
    /// either path: the move fails, the user's file survives unchanged, and
    /// the torrent keeps its old location and source files.
    async fn check_move_does_not_overwrite_existing_destination_file(force_copy: bool) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        session
            .force_copy_fallback
            .store(force_copy, std::sync::atomic::Ordering::Relaxed);
        let files = ["a.bin", "sub/b.bin"];
        let handle = add_finished(&session, &data, &files).await;
        std::fs::create_dir_all(completed.join("sub")).unwrap();
        std::fs::write(completed.join("sub/b.bin"), b"user data").unwrap();

        let res = session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await;

        assert!(res.is_err(), "move onto an existing file must fail");
        assert_eq!(
            std::fs::read(completed.join("sub/b.bin")).unwrap(),
            b"user data",
            "the existing destination file is kept"
        );
        assert_eq!(handle.output_folder(), data);
        for f in files {
            assert_eq!(
                std::fs::read(data.join(f)).unwrap(),
                vec![0x37; 20 * 1024],
                "{f} stays at the source, intact"
            );
            assert!(
                !completed.join(f).exists() || f == "sub/b.bin",
                "{f} must not be moved"
            );
        }
        session.stop().await;
    }

    #[tokio::test]
    async fn cross_device_move_does_not_overwrite_existing_destination_file() {
        check_move_does_not_overwrite_existing_destination_file(true).await;
    }

    #[tokio::test]
    async fn same_filesystem_move_does_not_overwrite_existing_destination_file() {
        check_move_does_not_overwrite_existing_destination_file(false).await;
    }

    /// A copy that fails part-way rolls back: files already copied and the
    /// directories the move created are removed, sources stay intact.
    #[cfg(unix)]
    #[tokio::test]
    async fn cross_device_copy_failure_removes_copied_files_and_created_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        session
            .force_copy_fallback
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let files = ["a.bin", "sub/b.bin"];
        let handle = add_finished(&session, &data, &files).await;
        let unreadable = data.join("sub/b.bin");
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&unreadable).is_ok() {
            // Running as root: permissions don't stop the read.
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
            session.stop().await;
            return;
        }

        let res = session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await;
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert!(res.is_err(), "the copy must fail");
        assert!(
            !completed.join("a.bin").exists(),
            "copied file is rolled back"
        );
        assert!(
            !completed.exists(),
            "directories the move created are removed"
        );
        assert_eq!(handle.output_folder(), data);
        for f in files {
            assert!(data.join(f).exists(), "{f} stays at the source");
        }
        session.stop().await;
    }

    /// A stale `<name>.part` next to the finished `<name>` is not orphaned:
    /// the finished file is moved and the stale `.part` is removed.
    #[tokio::test]
    async fn cross_device_move_drops_stale_part_next_to_finished_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        session
            .force_copy_fallback
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let files = ["a.bin", "sub/b.bin"];
        let handle = add_finished(&session, &data, &files).await;
        std::fs::write(data.join("a.bin.part"), b"stale").unwrap();

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(completed.join("a.bin")).unwrap(),
            vec![0x37; 20 * 1024]
        );
        assert!(!data.join("a.bin.part").exists(), "stale .part is removed");
        assert!(!completed.join("a.bin.part").exists());
        session.stop().await;
    }

    /// Same-filesystem move: a stale `<name>.part` next to the finished
    /// `<name>` is removed from the old folder, and nothing else is touched.
    #[tokio::test]
    async fn same_fs_move_drops_stale_part_next_to_finished_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("out");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        let files = ["a.bin", "sub/b.bin"];
        let handle = add_finished(&session, &data, &files).await;
        std::fs::write(data.join("a.bin.part"), b"stale").unwrap();
        std::fs::write(data.join("unrelated.txt"), b"keep").unwrap();

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(handle.output_folder(), completed);
        for f in files {
            assert!(completed.join(f).exists(), "{f} is moved");
        }
        assert!(!data.join("a.bin.part").exists(), "stale .part is removed");
        assert!(!completed.join("a.bin.part").exists());
        assert_eq!(
            std::fs::read(data.join("unrelated.txt")).unwrap(),
            b"keep",
            "unrelated files are untouched"
        );
        session.stop().await;
    }

    #[tokio::test]
    async fn created_torrent_outside_download_folder_is_not_moved() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let completed = dir.path().join("completed");
        let shared = dir.path().join("seed").join("sample-two");
        for f in ["a.mkv", "b.nfo"] {
            std::fs::create_dir_all(&shared).unwrap();
            std::fs::write(shared.join(f), vec![0x37; 20 * 1024]).unwrap();
        }
        let session =
            session_with_persistence(&out, &dir.path().join("db"), Some(completed.clone())).await;
        let (_, handle) = session
            .create_and_serve_torrent(
                &shared,
                CreateTorrentOptions {
                    piece_length: Some(16_384),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        let before = handle.output_folder();

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(handle.output_folder(), before, "seeds in place");
        for f in ["a.mkv", "b.nfo"] {
            assert!(
                shared.join(f).exists(),
                "{f} must stay in the shared folder"
            );
            assert!(
                !completed.join(f).exists(),
                "{f} must not be flattened into the completed root"
            );
        }
        session.stop().await;
    }

    #[tokio::test]
    async fn torrent_added_onto_data_outside_download_folder_is_not_moved() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("library");
        let completed = dir.path().join("completed");
        let session =
            session_with_persistence(&dir.path().join("out"), &dir.path().join("db"), None).await;
        let handle = add_finished(&session, &elsewhere, &["a.bin", "sub/b.bin"]).await;

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        assert_eq!(handle.output_folder(), elsewhere);
        assert!(elsewhere.join("a.bin").exists());
        assert!(elsewhere.join("sub/b.bin").exists());
        assert!(!completed.join("a.bin").exists());
        session.stop().await;
    }

    /// A Web UI add: no `output_folder_root`, the output folder is
    /// `<downloads>/<name>`.
    #[tokio::test]
    async fn web_ui_add_reports_single_level_content_path_after_move_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let completed = dir.path().join("complete");
        let session = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let album = out.join("Album");
        let handle = add_finished_opts(&session, &album, &["01.flac", "sub/02.flac"], true).await;
        assert_eq!(name_of(&handle), "Album");
        assert_eq!(qbit_save_path(&handle), out.to_string_lossy());
        assert_eq!(qbit_content_path(&handle, "Album"), album.to_string_lossy());

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        let moved = completed.join("Album");
        assert_eq!(handle.output_folder(), moved);
        assert!(moved.join("01.flac").exists());
        assert!(moved.join("sub/02.flac").exists());
        assert_eq!(qbit_save_path(&handle), completed.to_string_lossy());
        assert_eq!(
            qbit_content_path(&handle, "Album"),
            moved.to_string_lossy(),
            "content_path must be complete/Album, not complete/Album/Album"
        );

        session.stop().await;
        drop(handle);
        drop(session);
        let restarted = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let restored = restarted.with_torrents(|it| it.map(|(_, h)| h.clone()).collect::<Vec<_>>());
        assert_eq!(restored.len(), 1);
        restored[0].wait_until_initialized().await.unwrap();
        assert_eq!(restored[0].output_folder(), moved);
        assert_eq!(qbit_save_path(&restored[0]), completed.to_string_lossy());
        assert_eq!(
            qbit_content_path(&restored[0], "Album"),
            moved.to_string_lossy()
        );
        restarted.stop().await;
    }

    /// A finished multi-file torrent added with `output_folder_root = root`, so
    /// its files sit under `root/<name>` (an add-time subfolder).
    async fn add_finished_with_root(
        session: &Arc<Session>,
        root: &Path,
        name: &str,
        files: &[&str],
    ) -> crate::torrent_state::ManagedTorrentHandle {
        let payload = root.join(name);
        for f in files {
            let p = payload.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![0x37; 20 * 1024]).unwrap();
        }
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
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(torrent),
                Some(AddTorrentOptions {
                    paused: true,
                    overwrite: true,
                    output_folder_root: Some(root.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        handle.wait_until_initialized().await.unwrap();
        handle
    }

    #[tokio::test]
    async fn completed_move_of_subfolder_torrent_reports_completed_root_and_album_content() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let completed = dir.path().join("complete");
        let session = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let handle = add_finished_with_root(&session, &out, "Album", &["01.flac", "02.flac"]).await;
        assert_eq!(handle.output_folder(), out.join("Album"));

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        let moved = completed.join("Album");
        assert_eq!(handle.output_folder(), moved);
        assert!(moved.join("01.flac").exists());
        assert_eq!(qbit_save_path(&handle), completed.to_string_lossy());
        assert_eq!(
            qbit_content_path(&handle, "Album"),
            moved.to_string_lossy(),
            "content_path must be complete/Album, not complete/Album/Album"
        );
        assert_eq!(
            crate::session_persistence::location_fields(&handle),
            (moved.clone(), Some(completed.clone()))
        );

        // The same holds after a restart.
        session.stop().await;
        drop(handle);
        drop(session);
        let restarted = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let restored = restarted.with_torrents(|it| it.map(|(_, h)| h.clone()).collect::<Vec<_>>());
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].output_folder(), moved);
        assert_eq!(qbit_save_path(&restored[0]), completed.to_string_lossy());
        assert_eq!(
            qbit_content_path(&restored[0], "Album"),
            moved.to_string_lossy()
        );
        restarted.stop().await;
    }

    #[tokio::test]
    async fn restored_complete_torrent_is_not_moved_again_or_flattened() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let completed = dir.path().join("complete");
        let session = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let handle =
            add_finished_with_root(&session, &out, "Album", &["01.flac", "sub/02.flac"]).await;
        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();
        session.stop().await;
        drop(handle);
        drop(session);

        // Restart with the completed folder configured: the restored, already
        // complete torrent re-runs the completion path.
        let restarted =
            session_with_persistence(&out, &dir.path().join("db"), Some(completed.clone())).await;
        let restored = restarted.with_torrents(|it| it.map(|(_, h)| h.clone()).collect::<Vec<_>>());
        let handle = &restored[0];
        handle.wait_until_initialized().await.unwrap();
        restarted
            .move_completed_torrent(handle.id(), handle, completed.clone())
            .await
            .unwrap();

        let moved = completed.join("Album");
        assert_eq!(handle.output_folder(), moved);
        assert!(moved.join("01.flac").exists());
        assert!(moved.join("sub/02.flac").exists());
        assert!(
            !completed.join("01.flac").exists() && !completed.join("sub").exists(),
            "files must not be flattened into the completed root"
        );
        assert_eq!(qbit_save_path(handle), completed.to_string_lossy());
        restarted.stop().await;
    }

    #[tokio::test]
    async fn download_folder_nested_in_completed_folder_is_still_moved() {
        let dir = tempfile::tempdir().unwrap();
        let completed = dir.path().join("complete");
        let out = completed.join("incoming");
        let session = session_with_persistence(&out, &dir.path().join("db"), None).await;
        let handle = add_finished_with_root(&session, &out, "Album", &["01.flac"]).await;

        session
            .move_completed_torrent(handle.id(), &handle, completed.clone())
            .await
            .unwrap();

        let moved = completed.join("Album");
        assert_eq!(handle.output_folder(), moved);
        assert!(moved.join("01.flac").exists());
        assert!(!out.join("Album").join("01.flac").exists());
        assert_eq!(qbit_save_path(&handle), completed.to_string_lossy());
        session.stop().await;
    }
}

#[test]
fn add_extras_parse_every_field() {
    let mut extras = super::torrent_actions::AddExtras::default();
    for (k, v) in [
        ("skip_checking", "true"),
        ("autoTMM", "false"),
        ("sequentialDownload", "true"),
        ("firstLastPiecePrio", "1"),
        ("rename", " New "),
        ("ratioLimit", "-1"),
        ("seedingTimeLimit", "-2"),
        ("inactiveSeedingTimeLimit", "45"),
        ("downloadPath", "/dl"),
        ("useDownloadPath", "true"),
        ("cookie", "uid=1"),
    ] {
        extras.set(k, v);
    }
    assert!(extras.skip_checking);
    assert_eq!(extras.auto_tmm, Some(false));
    assert_eq!(extras.sequential_download, Some(true));
    assert_eq!(extras.first_last_piece_prio, Some(true));
    assert_eq!(extras.rename.as_deref(), Some("New"));
    assert_eq!(extras.ratio_limit, Some(-1.0));
    assert_eq!(extras.seeding_time_limit, Some(-2));
    assert_eq!(extras.inactive_seeding_time_limit, Some(45));
    assert_eq!(extras.download_path.as_deref(), Some("/dl"));
    assert_eq!(extras.use_download_path, Some(true));
    assert_eq!(extras.cookie.as_deref(), Some("uid=1"));
}

/// Send one request through the compat router and return its status and body.
async fn route_request(
    router: &axum::Router,
    method: &str,
    uri: &str,
    form: Option<&str>,
    sid: Option<&str>,
) -> (StatusCode, Bytes) {
    let mut request = http::Request::builder().method(method).uri(uri);
    if form.is_some() {
        request = request.header("content-type", "application/x-www-form-urlencoded");
    }
    if let Some(sid) = sid {
        request = request.header(http::header::COOKIE, format!("SID={sid}"));
    }
    let request = request
        .body(axum::body::Body::from(form.unwrap_or_default().to_owned()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, body)
}

fn info_hashes(body: &[u8]) -> Vec<String> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(body).unwrap();
    list.iter()
        .map(|t| t["hash"].as_str().unwrap().to_owned())
        .collect()
}

/// Some clients (cross-seed 6.13.7) send every call as a POST with the
/// parameters in a form body. Each read endpoint must answer such a POST
/// exactly as it answers the matching GET with a query string.
#[tokio::test]
async fn read_endpoints_accept_post_with_form_params() {
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x31).await;
    let b = add_paused_torrent(&session, &output, 0x32).await;
    let (ha, hb) = (a.info_hash().as_string(), b.info_hash().as_string());
    let router = super::make_qbit_router(state.api_state.clone());

    let (status, _) = route_request(
        &router,
        "POST",
        "/torrents/createCategory",
        Some("category=tv&savePath="),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = route_request(
        &router,
        "POST",
        "/torrents/setCategory",
        Some(&format!("hashes={hb}&category=tv")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Endpoints whose whole body is stable between two calls.
    let exact = [
        ("/app/version", String::new()),
        ("/app/webapiVersion", String::new()),
        ("/app/buildInfo", String::new()),
        ("/app/preferences", String::new()),
        ("/app/defaultSavePath", String::new()),
        ("/torrents/categories", String::new()),
        ("/torrents/tags", String::new()),
        ("/torrents/files", format!("hash={ha}")),
        ("/torrents/trackers", format!("hash={ha}")),
        ("/torrents/webseeds", format!("hash={ha}")),
        ("/torrents/pieceStates", format!("hash={ha}")),
    ];
    for (path, params) in &exact {
        let (get_status, get_body) =
            route_request(&router, "GET", &format!("{path}?{params}"), None, None).await;
        let (post_status, post_body) =
            route_request(&router, "POST", path, Some(params), None).await;
        assert_eq!(get_status, StatusCode::OK, "GET {path}");
        assert_eq!(post_status, StatusCode::OK, "POST {path}");
        assert_eq!(post_body, get_body, "POST {path} differs from GET");
    }

    // torrents/info: the form parameters must filter just like the query.
    for (params, expected) in [
        (String::new(), vec![ha.clone(), hb.clone()]),
        (format!("hashes={ha}"), vec![ha.clone()]),
        ("category=tv".to_owned(), vec![hb.clone()]),
        ("filter=stopped&category=tv".to_owned(), vec![hb.clone()]),
        ("filter=downloading".to_owned(), vec![]),
    ] {
        let (get_status, get_body) = route_request(
            &router,
            "GET",
            &format!("/torrents/info?{params}"),
            None,
            None,
        )
        .await;
        let (post_status, post_body) =
            route_request(&router, "POST", "/torrents/info", Some(&params), None).await;
        assert_eq!(get_status, StatusCode::OK, "GET info?{params}");
        assert_eq!(post_status, StatusCode::OK, "POST info {params}");
        let mut get_hashes = info_hashes(&get_body);
        let mut post_hashes = info_hashes(&post_body);
        get_hashes.sort();
        post_hashes.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(get_hashes, expected, "GET info?{params}");
        assert_eq!(post_hashes, expected, "POST info {params}");
    }

    // Remaining reads answer a POST too (their bodies carry timestamps or ids).
    for (path, params) in [
        ("/torrents/properties", format!("hash={ha}")),
        ("/transfer/info", String::new()),
        ("/sync/maindata", "rid=0".to_owned()),
        ("/sync/torrentPeers", format!("hash={ha}&rid=0")),
        ("/torrents/count", String::new()),
    ] {
        let (status, _) = route_request(&router, "POST", path, Some(&params), None).await;
        assert_eq!(status, StatusCode::OK, "POST {path}");
    }

    // A missing required parameter is still a 400 on POST, as on GET, and a
    // form field overrides the same key in the query string.
    let (status, _) = route_request(&router, "POST", "/torrents/files", Some(""), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = route_request(
        &router,
        "POST",
        "/torrents/info?hashes=0000000000000000000000000000000000000000",
        Some(&format!("hashes={ha}")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info_hashes(&body), vec![ha.clone()]);
}

/// A POST to a read endpoint goes through the same SID-cookie check as a GET.
#[tokio::test]
async fn read_endpoint_post_still_requires_a_session() {
    let (_state, session, _output) = qbit_state().await;
    let api = Api::new(
        session,
        None,
        #[cfg(feature = "tracing-subscriber-utils")]
        None,
    );
    let router = super::make_qbit_router(Arc::new(HttpApi::new(
        api,
        Some(HttpApiOptions {
            basic_auth: Some(("admin".into(), "secret".into())),
            ..Default::default()
        }),
    )));

    for path in ["/app/version", "/app/preferences", "/torrents/info"] {
        for method in ["GET", "POST"] {
            let (status, body) =
                route_request(&router, method, path, Some("filter=all"), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
            assert_eq!(&body[..], b"Not authenticated", "{method} {path}");
        }
        let (status, _) =
            route_request(&router, "POST", path, Some("filter=all"), Some("bogus")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "POST {path} with a bad SID");
    }

    // With a valid session the same POST succeeds.
    let request = http::Request::builder()
        .method("POST")
        .uri("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("username=admin&password=secret"))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[http::header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    let sid = cookie
        .split(';')
        .next()
        .and_then(|c| c.strip_prefix("SID="))
        .unwrap();
    let (status, body) = route_request(&router, "POST", "/app/version", None, Some(sid)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with(b"v"), "{body:?}");
}

/// Edge cases of a POST to a read endpoint: how the body is read, the body
/// cap, and the cross-origin check.
#[tokio::test]
async fn read_endpoint_post_body_handling() {
    let (state, session, output) = qbit_state().await;
    let a = add_paused_torrent(&session, &output, 0x41).await;
    let _b = add_paused_torrent(&session, &output, 0x42).await;
    let ha = a.info_hash().as_string();
    let router = super::make_qbit_router(state.api_state.clone());
    let post = |content_type: Option<&str>, origin: Option<&str>, body: Vec<u8>| {
        let mut request = http::Request::builder()
            .method("POST")
            .uri("/torrents/info")
            .header(http::header::HOST, "10.0.0.2:3030");
        if let Some(content_type) = content_type {
            request = request.header(http::header::CONTENT_TYPE, content_type);
        }
        if let Some(origin) = origin {
            request = request.header(http::header::ORIGIN, origin);
        }
        let request = request.body(axum::body::Body::from(body)).unwrap();
        let router = router.clone();
        async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, body)
        }
    };

    // A body with no content type is read as a form.
    let (status, body) = post(None, None, format!("hashes={ha}").into_bytes()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info_hashes(&body), vec![ha.clone()]);

    // A JSON body is not a form: it is ignored and no filter applies.
    let json = format!(r#"{{"hashes":"{ha}"}}"#).into_bytes();
    let (status, body) = post(Some("application/json"), None, json).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info_hashes(&body).len(), 2);

    // The content type's parameters and case don't matter.
    let (status, body) = post(
        Some("Application/X-WWW-Form-Urlencoded; charset=UTF-8"),
        None,
        format!("hashes={ha}").into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info_hashes(&body), vec![ha.clone()]);

    // A body over the 1 MiB cap is refused.
    let mut big = format!("hashes={ha}&pad=").into_bytes();
    big.resize((1 << 20) + 1, b'a');
    let (status, _) = post(Some("application/x-www-form-urlencoded"), None, big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    // A cross-origin POST to a read route is refused like one to a write route.
    let (status, _) = post(
        Some("application/x-www-form-urlencoded"),
        Some("https://evil.example"),
        format!("hashes={ha}").into_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The legacy tag import waits for the restore: run earlier, it would drop the
/// tags of torrents not back yet and rename the file.
#[tokio::test(flavor = "multi_thread")]
async fn legacy_tag_import_waits_for_the_restore() {
    let (state, session, output, gate) = restoring_qbit_state().await;
    let path = output.path().join("qbit-tags.json");
    std::fs::write(&path, serde_json::json!({"all": ["movies"]}).to_string()).unwrap();

    let api = state.api_state.api.clone();
    let import = tokio::spawn({
        let path = path.clone();
        async move { super::migrate_legacy_tag_store(&api, &path).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!import.is_finished());
    assert!(path.exists());

    gate.add_permits(1);
    tokio::time::timeout(Duration::from_secs(30), import)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.tags().list(), vec!["movies"]);
    assert!(!path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_safety_failed_import_keeps_legacy_file() {
    let (state, session, output, gate) = restoring_qbit_state().await;
    let path = output.path().join("qbit-tags.json");
    let contents = serde_json::json!({"all": ["movies"]}).to_string();
    std::fs::write(&path, &contents).unwrap();
    gate.close();
    assert!(session.wait_restored().await);
    super::migrate_legacy_tag_store(&state.api_state.api, &path).await;
    assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    assert!(session.tags().list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_safety_native_bulk_changes_wait_for_restore() {
    let (state, session, _output, gate) = restoring_qbit_state().await;
    let api = &state.api_state.api;
    let tags = ["movies".to_owned()];
    api.api_create_tags(&tags).await.unwrap();
    for result in [
        api.api_rename_tag("movies", "films").await,
        api.api_delete_tags(&tags).await,
        api.api_create_or_edit_category("films".into(), None, Default::default())
            .await,
        api.api_remove_category("films").await,
    ] {
        assert_eq!(
            result.err().unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    assert_eq!(session.tags().list(), vec!["movies"]);
    gate.add_permits(1);
    assert!(session.wait_restored().await);
    api.api_rename_tag("movies", "films").await.unwrap();
    assert_eq!(session.tags().list(), vec!["films"]);
}

/// A shutdown during the restore leaves the legacy file for the next start.
#[tokio::test(flavor = "multi_thread")]
async fn legacy_tag_import_is_skipped_on_shutdown() {
    let (state, session, output, _gate) = restoring_qbit_state().await;
    let path = output.path().join("qbit-tags.json");
    std::fs::write(&path, serde_json::json!({"all": ["movies"]}).to_string()).unwrap();
    session.stop().await;
    super::migrate_legacy_tag_store(&state.api_state.api, &path).await;
    assert!(path.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_are_refused_with_503_while_restoring() {
    let (state, session, _output, gate) = restoring_qbit_state().await;
    let router = super::make_qbit_router(state.api_state.clone());
    let unknown = "f".repeat(40);
    let post = |uri: &str, body: String| {
        let request = http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(axum::body::Body::from(body))
            .unwrap();
        router.clone().oneshot(request)
    };

    for (uri, body) in [
        ("/torrents/pause", "hashes=all".to_owned()),
        ("/torrents/delete", format!("hashes={unknown}")),
        (
            "/torrents/setCategory",
            format!("hashes={unknown}&category="),
        ),
        ("/torrents/addTrackers", format!("hash={unknown}")),
        ("/torrents/topPrio", "hashes=".to_owned()),
        ("/torrents/deleteTags", "tags=a".to_owned()),
        ("/transfer/pauseSession", String::new()),
        ("/torrents/bottomPrio", "hashes=all".to_owned()),
        ("/torrents/increasePrio", "hashes=all".to_owned()),
        ("/torrents/decreasePrio", "hashes=all".to_owned()),
        ("/torrents/renameTag", "oldName=a&newName=b".to_owned()),
        ("/torrents/editCategory", "category=a&savePath=".to_owned()),
        ("/torrents/removeCategories", "categories=a".to_owned()),
        ("/transfer/resumeSession", String::new()),
    ] {
        let response = post(uri, body).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(response.headers().contains_key(http::header::RETRY_AFTER));
    }

    // qBittorrent clients add with a multipart form.
    let request = http::Request::builder()
        .method("POST")
        .uri("/torrents/add")
        .header("content-type", "multipart/form-data; boundary=x")
        .body(axum::body::Body::from(format!(
            "--x\r\nContent-Disposition: form-data; name=\"urls\"\r\n\r\n\
             magnet:?xt=urn:btih:{unknown}\r\n--x--\r\n"
        )))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key(http::header::RETRY_AFTER));

    let error = state
        .api_state
        .api
        .api_add_torrent(
            AddTorrent::from_url(format!("magnet:?xt=urn:btih:{unknown}")),
            None,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        error
            .into_response()
            .headers()
            .contains_key(http::header::RETRY_AFTER)
    );

    gate.add_permits(1);
    assert!(session.wait_restored().await);
    let response = post("/torrents/pause", "hashes=all".to_owned())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// `*_session` fields count this process's transfers only, and the all-time
/// upload total survives a pause and resume.
#[tokio::test(flavor = "multi_thread")]
async fn session_fields_exclude_restored_totals() {
    use std::sync::atomic::Ordering;

    let (_state, session, output) = qbit_state().await;
    let handle = add_paused_torrent(&session, &output, 7).await;
    // As restored from a previous run.
    handle
        .shared()
        .uploaded_bytes_base
        .store(1000, Ordering::Relaxed);
    handle
        .shared()
        .uploaded_bytes_at_load
        .store(1000, Ordering::Relaxed);

    session.unpause(&handle).await.unwrap();
    handle.wait_until_initialized().await.unwrap();
    let live = handle.live().expect("torrent should be live");
    live.add_transferred_for_test(30, 70);
    let check = |label: &str| {
        let info = super::torrents::build_torrent_info(&handle, &handle.stats(), 0);
        assert_eq!(info.uploaded, 1070, "{label}");
        assert_eq!(info.uploaded_session, 70, "{label}");
        assert_eq!(info.downloaded_session, 30, "{label}");
    };
    check("live");
    session.pause(&handle).await.unwrap();
    check("paused");
    session.unpause(&handle).await.unwrap();
    handle.wait_until_initialized().await.unwrap();
    check("resumed");
}

/// A paused torrent with 1000 bytes uploaded in a previous run, then started
/// and given 30 bytes downloaded and 70 uploaded in this one.
async fn live_torrent_with_transfers(
    session: &Arc<Session>,
    output: &tempfile::TempDir,
    byte: u8,
) -> crate::torrent_state::ManagedTorrentHandle {
    use std::sync::atomic::Ordering;

    let handle = add_paused_torrent(session, output, byte).await;
    let shared = handle.shared();
    shared.uploaded_bytes_base.store(1000, Ordering::Relaxed);
    shared.uploaded_bytes_at_load.store(1000, Ordering::Relaxed);
    session.unpause(&handle).await.unwrap();
    handle.wait_until_initialized().await.unwrap();
    handle
        .live()
        .expect("torrent should be live")
        .add_transferred_for_test(30, 70);
    handle
}

fn assert_transfers(handle: &crate::torrent_state::ManagedTorrentHandle, label: &str) {
    let info = super::torrents::build_torrent_info(handle, &handle.stats(), 0);
    assert_eq!(info.uploaded, 1070, "{label}");
    assert_eq!(info.uploaded_session, 70, "{label}");
    assert_eq!(info.downloaded_session, 30, "{label}");
}

#[tokio::test(flavor = "multi_thread")]
async fn transfer_counters_survive_a_forced_recheck() {
    let (_state, session, output) = qbit_state().await;
    let handle = live_torrent_with_transfers(&session, &output, 8).await;

    session.force_recheck(&handle).await.unwrap();
    assert_transfers(&handle, "checking");
    handle.wait_until_initialized().await.unwrap();
    assert!(handle.live().is_some(), "should resume after the check");
    assert_transfers(&handle, "rechecked");
}

#[tokio::test(flavor = "multi_thread")]
async fn transfer_counters_survive_a_fatal_error() {
    let (_state, session, output) = qbit_state().await;
    let handle = live_torrent_with_transfers(&session, &output, 9).await;

    let live = handle.live().unwrap();
    assert!(live.on_fatal_error(anyhow::anyhow!("disk gone")).is_err());
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(handle.stats().state, TorrentStatsState::Error) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("torrent should stop with an error");
    assert_transfers(&handle, "errored");
}

#[tokio::test(flavor = "multi_thread")]
async fn properties_report_this_sessions_transfers() {
    let (state, session, output) = qbit_state().await;
    let handle = live_torrent_with_transfers(&session, &output, 10).await;
    let router = super::make_qbit_router(state.api_state.clone());

    for label in ["live", "paused"] {
        let request = http::Request::builder()
            .uri(format!(
                "/torrents/properties?hash={}",
                handle.info_hash().as_string()
            ))
            .body(axum::body::Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{label}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let properties: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(properties["total_uploaded"], 1070, "{label}");
        assert_eq!(properties["total_uploaded_session"], 70, "{label}");
        assert_eq!(properties["total_downloaded_session"], 30, "{label}");
        if label == "live" {
            session.pause(&handle).await.unwrap();
        }
    }
}

// Manual moves (issue #452).

async fn create_test_torrent(root: &Path) -> Vec<u8> {
    create_torrent(
        root,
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
    .to_vec()
}

async fn set_location_request(
    state: &Arc<QbitState>,
    handle: &crate::torrent_state::ManagedTorrentHandle,
    location: &Path,
) -> Result<(), String> {
    use crate::http_api::handlers::torrents::{SetTorrentLocationRequest, h_set_torrent_location};
    h_set_torrent_location(
        axum::extract::State(state.api_state.clone()),
        axum::extract::Path(crate::api::TorrentIdOrHash::Id(handle.id())),
        axum::Json(SetTorrentLocationRequest {
            location: location.to_string_lossy().into_owned(),
        }),
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("{e:?}"))
}

#[tokio::test]
async fn manual_move_of_staged_torrent_retargets_the_completion_move() {
    let (state, session, output) = qbit_state().await;
    let src = output.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("payload.bin"), vec![0x33; 32 * 1024]).unwrap();
    let torrent = create_test_torrent(&src).await;
    let incomplete_root = output.path().join("incomplete");
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(output.path().join("save").to_string_lossy().into_owned()),
                download_path: Some(incomplete_root.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    let staged = handle.output_folder();
    handle
        .shared()
        .auto_management
        .store(true, std::sync::atomic::Ordering::Relaxed);

    let target = output.path().join("elsewhere");
    set_location_request(&state, &handle, &target)
        .await
        .unwrap();

    // The data stays in the download path until the torrent completes, and
    // then goes to the folder the user picked, not the old save path.
    assert_eq!(handle.output_folder(), staged);
    assert_eq!(
        handle.shared().pending_save_path.read().clone(),
        Some(target)
    );
    assert!(
        !handle
            .shared()
            .auto_management
            .load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[tokio::test]
async fn manual_move_turns_off_automatic_management() {
    let (state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("payload.bin"), vec![0x44; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, &data, true, Vec::new()).await;
    let api = &state.api_state.api;
    api.api_create_or_edit_category(
        "movies".into(),
        Some(output.path().join("movies")),
        Default::default(),
    )
    .await
    .unwrap();
    *handle.shared().category.write() = Some("movies".into());
    session.set_auto_management(&handle, true).await.unwrap();

    let manual = output.path().join("manual");
    set_location_request(&state, &handle, &manual)
        .await
        .unwrap();
    api.api_create_or_edit_category(
        "movies".into(),
        Some(output.path().join("films")),
        Default::default(),
    )
    .await
    .unwrap();

    assert_eq!(handle.output_folder(), manual);
    assert!(
        !handle
            .shared()
            .auto_management
            .load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[tokio::test]
async fn move_refuses_a_destination_holding_the_finished_file_of_a_partial_one() {
    let (state, session, output) = qbit_state().await;
    let src = output.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_test_torrent(&src).await;
    // The torrent's file is incomplete, so it lives under `.part`.
    std::fs::rename(src.join("payload.bin"), src.join("payload.bin.part")).unwrap();
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(src.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    // Someone else's file of the same name is already at the destination.
    let dest = output.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("payload.bin"), b"someone else's").unwrap();

    assert!(set_location_request(&state, &handle, &dest).await.is_err());

    assert_eq!(handle.output_folder(), src);
    assert!(src.join("payload.bin.part").exists());
    assert!(!dest.join("payload.bin.part").exists());
    assert_eq!(
        std::fs::read(dest.join("payload.bin")).unwrap(),
        b"someone else's"
    );
}

#[tokio::test]
async fn a_moving_torrent_cannot_be_resumed() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), true, Vec::new()).await;
    *handle.shared().move_progress.lock() = Some(Default::default());

    assert!(session.unpause(&handle).await.is_err());
    assert!(session.force_recheck(&handle).await.is_err());
    assert!(handle.is_paused());
}

#[tokio::test]
async fn set_save_path_copies_across_filesystems_in_the_background() {
    use crate::http_api::handlers::torrents::{SetTorrentSavePathRequest, h_set_torrent_save_path};
    let (state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let payload = vec![0x5a; 48 * 1024];
    std::fs::write(data.join("payload.bin"), &payload).unwrap();
    let handle = add_single_file_torrent(&session, &data, false, Vec::new()).await;
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);

    let folder = output.path().join("other-volume");
    h_set_torrent_save_path(
        axum::extract::State(state.api_state.clone()),
        axum::extract::Path(crate::api::TorrentIdOrHash::Id(handle.id())),
        axum::Json(SetTorrentSavePathRequest {
            path: folder.to_string_lossy().into_owned(),
        }),
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("{e:?}"))
    .unwrap();
    // The request returned before the copy ran.
    assert!(handle.stats().moving.is_some());
    assert!(data.join(&rel).exists());

    tokio::time::timeout(Duration::from_secs(10), async {
        while handle.stats().moving.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A multi-file torrent keeps its own folder inside the chosen one.
    let moved = folder.join("data");
    assert_eq!(handle.output_folder(), moved);
    assert_eq!(std::fs::read(moved.join(&rel)).unwrap(), payload);
    assert!(!data.join(&rel).exists());
    assert_eq!(handle.stats().move_error, None);
}

#[tokio::test]
async fn a_failed_move_is_reported_and_keeps_the_data() {
    let (_state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, &data, true, Vec::new()).await;
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();
    handle
        .shared()
        .auto_management
        .store(true, std::sync::atomic::Ordering::Relaxed);
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let dest = output.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join(&rel), b"someone else's").unwrap();

    session.move_torrent(&handle, dest.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while handle.stats().moving.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let error = handle.stats().move_error.expect("the failure is reported");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(handle.output_folder(), data);
    assert!(data.join(&rel).exists());
    assert_eq!(std::fs::read(dest.join(&rel)).unwrap(), b"someone else's");
    assert!(
        handle
            .shared()
            .auto_management
            .load(std::sync::atomic::Ordering::Relaxed),
        "a failed move leaves automatic management as it was"
    );

    // The next move clears the error.
    session
        .move_torrent(&handle, output.path().join("free"))
        .await
        .unwrap();
    assert_eq!(handle.stats().move_error, None);
}

/// Wait for the torrent's storage move to end.
async fn wait_for_move(handle: &crate::torrent_state::ManagedTorrentHandle) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while handle.stats().moving.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn deleting_during_a_move_does_not_bring_the_torrent_back() {
    let output = tempfile::TempDir::new().unwrap();
    let persistence = tempfile::TempDir::new().unwrap();
    let session = Session::new_with_opts(
        output.path().to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            persistence: Some(crate::SessionPersistenceConfig::Json {
                folder: Some(persistence.path().to_owned()),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), true, Vec::new()).await;
    let id = handle.id();
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);
    session
        .move_torrent(&handle, output.path().join("dest"))
        .await
        .unwrap();

    let during_move = session.delete(id.into(), false).await;
    wait_for_move(&handle).await;
    if during_move.is_err() {
        session.delete(id.into(), false).await.unwrap();
    }
    session.stop().await;

    let store = crate::session_persistence::json::JsonSessionPersistenceStore::new(
        persistence.path().to_owned(),
        BlockingSpawner::new(1),
    )
    .await
    .unwrap();
    assert!(
        crate::session_persistence::SessionPersistenceStore::get(&store, id)
            .await
            .is_err(),
        "the deleted torrent was written back"
    );
    assert!(during_move.is_err(), "delete is refused while a move runs");
}

#[tokio::test]
async fn a_torrent_being_checked_is_not_moved() {
    let (_state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let torrent = create_test_torrent(&data).await;
    // Hold every check slot, so the torrent stays in its initial check.
    let slots = session.concurrent_initialize_semaphore.clone();
    let held = slots
        .clone()
        .acquire_many_owned(u32::try_from(slots.available_permits()).unwrap())
        .await
        .unwrap();
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(data.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    let dest = output.path().join("dest");

    // The rename path refuses a torrent that isn't stopped...
    assert!(session.set_location(&handle, dest.clone()).await.is_err());
    // ...and so must the copy path, before it copies anything.
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let error = session
        .set_location(&handle, dest.clone())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("checked and stopped"),
        "{error:#}"
    );
    assert!(!dest.exists());
    assert_eq!(handle.output_folder(), data);
    drop(held);
}

#[tokio::test]
async fn a_move_survives_its_caller_going_away() {
    use futures::FutureExt;
    let (_state, session, output) = qbit_state().await;
    let data = output.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("payload.bin"), vec![0x71; 48 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, &data, false, Vec::new()).await;
    let rel = handle
        .with_metadata(|m| m.file_infos[0].relative_filename.clone())
        .unwrap();

    // A rename, as a dropped HTTP request would leave it.
    let renamed = output.path().join("renamed");
    assert!(
        session
            .move_torrent(&handle, renamed.clone())
            .now_or_never()
            .is_none()
    );
    wait_for_move(&handle).await;
    assert_eq!(handle.output_folder(), renamed);
    assert!(renamed.join(&rel).exists());
    assert!(!handle.is_paused());

    // A copy (what a rename between bind mounts turns into).
    session
        .force_copy_fallback
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let copied = output.path().join("copied");
    assert!(
        session
            .set_location(&handle, copied.clone())
            .now_or_never()
            .is_none()
    );
    wait_for_move(&handle).await;
    assert_eq!(handle.output_folder(), copied);
    assert!(copied.join(&rel).exists());
    assert!(!renamed.join(&rel).exists());
    assert!(!handle.is_paused());
}

#[tokio::test]
async fn pausing_a_moving_torrent_keeps_its_queue_flags() {
    let (_state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), true, Vec::new()).await;
    handle
        .shared()
        .queued
        .store(true, std::sync::atomic::Ordering::Relaxed);
    *handle.shared().move_progress.lock() = Some(Default::default());

    assert!(session.pause(&handle).await.is_err());
    assert!(handle.is_queued());
}

#[tokio::test]
async fn set_save_path_rejects_a_folder_outside_the_download_roots() {
    use crate::http_api::handlers::torrents::{SetTorrentSavePathRequest, h_set_torrent_save_path};
    let (state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), true, Vec::new()).await;
    let elsewhere = tempfile::TempDir::new().unwrap();

    for folder in [elsewhere.path().to_owned(), output.path().join("../escape")] {
        let result = h_set_torrent_save_path(
            axum::extract::State(state.api_state.clone()),
            axum::extract::Path(crate::api::TorrentIdOrHash::Id(handle.id())),
            axum::Json(SetTorrentSavePathRequest {
                path: folder.to_string_lossy().into_owned(),
            }),
        )
        .await;
        assert!(result.is_err(), "{folder:?} must be refused");
    }
    assert_eq!(handle.output_folder(), output.path());
    assert!(handle.stats().moving.is_none());
}

#[tokio::test]
async fn refused_delete_is_reported_to_the_client() {
    let (state, session, output) = qbit_state().await;
    std::fs::write(output.path().join("payload.bin"), vec![0x71; 32 * 1024]).unwrap();
    let handle = add_single_file_torrent(&session, output.path(), true, Vec::new()).await;
    *handle.shared().move_progress.lock() = Some(Default::default());
    let body = format!("hashes={}&deleteFiles=true", handle.info_hash().as_string());

    let response = super::torrent_actions::h_torrents_delete(
        axum::extract::State(state.clone()),
        Bytes::from(body),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(session.get(handle.id().into()).is_some());
    assert!(output.path().join("payload.bin").exists());
}

#[tokio::test]
async fn dropped_set_download_path_still_records_the_save_path() {
    use futures::FutureExt;
    let (_state, session, output) = qbit_state().await;
    let src = output.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("payload.bin"), vec![0x33; 32 * 1024]).unwrap();
    let torrent = create_test_torrent(&src).await;
    // Added where there is no data, so it is unfinished.
    let save = output.path().join("save");
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                paused: true,
                overwrite: true,
                output_folder: Some(save.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    let incomplete = output.path().join("incomplete");

    assert!(
        session
            .set_download_path(&handle, Some(incomplete.clone()))
            .now_or_never()
            .is_none()
    );
    wait_for_move(&handle).await;

    assert_eq!(handle.output_folder(), incomplete.join("src"));
    assert_eq!(handle.shared().pending_save_path.read().clone(), Some(save));
}
