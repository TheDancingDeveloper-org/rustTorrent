use std::path::PathBuf;

use rtbit_client::{Client, Error, QueueMove, TorrentShareLimits, TorrentToggle};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(path).expect("fixture")
}

#[tokio::test]
async fn login_then_lists_torrents_and_stats_from_fixtures() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .and(body_json(
            serde_json::json!({"username": "ada", "password": "secret"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("torrents.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/stats"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("stats.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    let tokens = client.login("ada", "secret").await.unwrap();
    assert_eq!(tokens.access_token, "access-1");
    let list = client.torrents().await.unwrap();
    assert_eq!(list.total, 1);
    assert_eq!(list.torrents[0].name.as_deref(), Some("example"));
    assert_eq!(list.torrents[0].tags.as_ref().map(Vec::len), Some(1));
    let stats = client.stats().await.unwrap();
    assert_eq!(stats.counters.fetched_bytes, 100);
    assert!((stats.download_speed.mbps - 1.5).abs() < f64::EPSILON);
    assert_eq!(stats.peers.live, 3);
    assert_eq!(stats.connections.tcp.v4.successes, 1);
}

#[tokio::test]
async fn a_401_triggers_exactly_one_refresh_and_one_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/refresh"))
        .and(body_json(serde_json::json!({"refresh_token": "refresh-1"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("refresh.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .and(header("authorization", "Bearer access-2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("torrents.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let list = client.torrents().await.unwrap();
    assert_eq!(list.total, 1);
    server.verify().await;
}

#[tokio::test]
async fn a_second_401_after_refresh_is_unauthorised_and_does_not_refresh_again() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .respond_with(ResponseTemplate::new(401))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("refresh.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let err = client.torrents().await.unwrap_err();
    assert!(matches!(err, Error::Unauthorised));
    server.verify().await;
}

#[tokio::test]
async fn setup_required_is_not_set_up() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(ResponseTemplate::new(403).set_body_string("setup required"))
        .mount(&server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    let err = client.login("ada", "secret").await.unwrap_err();
    assert!(matches!(err, Error::NotSetUp));
}

#[tokio::test]
async fn start_pause_and_delete_post_the_native_routes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    for route in [
        "/torrents/7/start",
        "/torrents/7/pause",
        "/torrents/7/forget",
        "/torrents/8/delete",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
    }

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.start_torrent(7).await.unwrap();
    client.pause_torrent(7).await.unwrap();
    client.forget_torrent(7).await.unwrap();
    // Distinct IDs ensure swapping the two endpoints cannot pass this test.
    client.delete_torrent(8).await.unwrap();
}

#[tokio::test]
async fn n_polls_log_in_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .and(wiremock::matchers::query_param("with_stats", "true"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("torrents.json"), "application/json"),
        )
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/stats"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("stats.json"), "application/json"),
        )
        .expect(3)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    for _ in 0..3 {
        client.torrents_with_stats().await.unwrap();
        client.stats().await.unwrap();
    }
    server.verify().await;
}

#[tokio::test]
async fn add_magnet_posts_the_query_and_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Example";
    Mock::given(method("POST"))
        .and(path("/torrents"))
        .and(wiremock::matchers::query_param("is_url", "true"))
        .and(wiremock::matchers::query_param("paused", "true"))
        .and(wiremock::matchers::query_param(
            "output_folder",
            "/data/incoming",
        ))
        .and(wiremock::matchers::query_param("category", "movies"))
        .and(wiremock::matchers::body_string(magnet))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client
        .add_magnet(magnet, Some("/data/incoming"), Some("movies"), true)
        .await
        .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn add_torrent_file_posts_the_bytes_without_is_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents"))
        .and(wiremock::matchers::query_param_is_missing("is_url"))
        .and(wiremock::matchers::body_bytes(b"d8:announce0:e".as_slice()))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client
        .add_torrent_file(b"d8:announce0:e", None, None, false)
        .await
        .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn detail_reads_files_trackers_peers_and_pieces() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/7"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("torrent.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/7/trackers"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("trackers.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/7/peer_stats"))
        .and(wiremock::matchers::query_param("state", "live"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("peers.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    // 0b1010_0000 then 0b1000_0000: pieces 0, 2 and 8 of 10.
    Mock::given(method("GET"))
        .and(path("/torrents/7/haves"))
        .and(header("accept", "application/octet-stream"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-bitfield-len", "10")
                .set_body_raw(vec![0b1010_0000, 0b1000_0000], "application/octet-stream"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let torrent = client.torrent(7).await.unwrap();
    let files = torrent.files.expect("files");
    assert_eq!(files.len(), 2);
    assert!(files[0].included);
    assert!(!files[1].included);
    let trackers = client.trackers(7).await.unwrap();
    assert_eq!(trackers.trackers[0].seeders, Some(4));
    let peers = client.peers(7).await.unwrap();
    assert_eq!(peers.peers[0].addr, "1.2.3.4:6881");
    assert_eq!(peers.peers[0].fetched_bytes, 20);
    let pieces = client.haves(7).await.unwrap();
    assert_eq!(pieces.have_count(), 3);
    assert!(pieces.have[0] && !pieces.have[1] && pieces.have[8]);
    server.verify().await;
}

#[tokio::test]
async fn file_selection_and_tracker_add_post_json() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/7/update_only_files"))
        .and(body_json(serde_json::json!({"only_files": [0, 2]})))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/7/trackers"))
        .and(body_json(
            serde_json::json!({"trackers": ["http://new.example/announce"]}),
        ))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.update_only_files(7, &[0, 2]).await.unwrap();
    client
        .add_trackers(7, &["http://new.example/announce".into()])
        .await
        .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn settings_reads_the_five_tabs_and_posts_only_the_changed_section() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    for (route, file) in [
        ("/session/downloads", "downloads.json"),
        ("/session/advanced", "advanced.json"),
        ("/session/network", "network.json"),
        ("/session/proxy", "proxy.json"),
        ("/session/ip-filter", "ip-filter.json"),
        ("/session/folders", "folders.json"),
        ("/torrents/limits", "limits.json"),
        ("/speed/alt", "alt.json"),
        ("/speed/schedule", "schedule.json"),
        ("/torrents/seed_limits", "seed.json"),
        ("/session/queue", "queue.json"),
        ("/session/watch_folders", "watch_folders.json"),
        ("/session/on_complete", "on_complete.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(fixture(file), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/torrents/seed_limits"))
        .and(body_json(
            serde_json::json!({"ratio_limit": 1.5, "time_limit_secs": null}),
        ))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let snap = client.settings().await.unwrap();
    assert!(snap.network.dht_enabled);
    assert_eq!(
        snap.proxy.proxy_url.as_deref(),
        Some("socks5://user:***@127.0.0.1:1080")
    );
    assert_eq!(snap.folders.download_folder, "/data/in");
    assert_eq!(snap.seed_limits.ratio_limit, Some(2.0));
    assert!(snap.on_complete.auto_extract);
    assert_eq!(snap.queue.max_active_downloads, Some(3));
    assert_eq!(snap.watch_folders.len(), 1);
    assert_eq!(
        snap.watch_folders[0].after_add,
        rtbit_client::WatchFileAction::Rename
    );
    assert_eq!(
        snap.on_complete.webhook_url.as_deref(),
        Some("http://localhost:9000/hook")
    );
    // The masked proxy is not posted back. Only the changed seed limit is.
    client
        .set_seed_limits(&rtbit_client::SeedLimits {
            ratio_limit: Some(1.5),
            time_limit_secs: None,
            action: None,
        })
        .await
        .unwrap();
    server.verify().await;
}

#[test]
fn network_reads_saved_values_status_and_can_save() {
    let old: rtbit_client::NetworkConfig = serde_json::from_str(&fixture("network.json")).unwrap();
    assert!(old.can_save, "an older daemon without can_save is savable");
    assert_eq!(old.pending, None);
    assert_eq!(old.announce_port, None);
    assert_eq!(old.pending_status, None);

    let net: rtbit_client::NetworkConfig =
        serde_json::from_str(&fixture("network-pending.json")).unwrap();
    assert_eq!(
        net.pending_status,
        Some(rtbit_client::SavedNetworkStatus::FellBack)
    );
    let pending = net.pending.unwrap();
    assert_eq!(pending.listen_ip.as_deref(), Some("192.168.1.5"));
    assert_eq!(pending.listen_port, Some(51413));
    assert_eq!(pending.dht_enabled, Some(false));
    assert_eq!(pending.lsd_enabled, None);

    let unknown: rtbit_client::NetworkConfig = serde_json::from_str(
        r#"{"listen_ip":null,"listen_port":null,"dht_enabled":false,"pex_enabled":true,"lsd_enabled":false,"upnp_port_forward":false,"encryption":null,"pending_status":"later","can_save":false}"#,
    )
    .unwrap();
    assert_eq!(
        unknown.pending_status,
        Some(rtbit_client::SavedNetworkStatus::Unknown)
    );
    assert!(!unknown.can_save);
}

#[tokio::test]
async fn network_set_posts_only_given_fields_and_reset_posts_reset() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/network"))
        .and(body_json(
            serde_json::json!({"listen_port": 51413, "dht_enabled": false}),
        ))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"restart_required":true,"message":"saved"}"#,
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/network"))
        .and(body_json(serde_json::json!({"reset": true})))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client
        .set_network(&rtbit_client::NetworkSettings {
            listen_port: Some(51413),
            dht_enabled: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    client.reset_network().await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn min_free_disk_space_keeps_the_queue_limits_and_announce_port_posts_alone() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    for (route, body) in [
        (
            "/session/queue",
            r#"{"max_active_downloads":3,"max_active_seeds":null,"min_free_disk_space":1073741824}"#,
        ),
        (
            "/session/network",
            r#"{"listen_ip":null,"listen_port":6881,"announce_port":51413,"dht_enabled":true,"pex_enabled":true,"lsd_enabled":false,"upnp_port_forward":false,"encryption":null}"#,
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
            .mount(&server)
            .await;
    }
    for (route, body) in [
        (
            "/session/queue",
            serde_json::json!({"max_active_downloads": 3, "max_active_seeds": null, "min_free_disk_space": 5000}),
        ),
        (
            "/session/queue",
            serde_json::json!({"max_active_downloads": 3, "max_active_seeds": null, "min_free_disk_space": 0}),
        ),
        // Without the field the daemon keeps its threshold.
        (
            "/session/queue",
            serde_json::json!({"max_active_downloads": 1, "max_active_seeds": null}),
        ),
        (
            "/session/network",
            serde_json::json!({"announce_port": 51414}),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(body_json(body))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
    }

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    assert_eq!(
        client.queue().await.unwrap().min_free_disk_space,
        Some(1 << 30)
    );
    client.set_min_free_disk_space(Some(5000)).await.unwrap();
    client.set_min_free_disk_space(None).await.unwrap();
    client
        .set_queue(&rtbit_client::QueueConfig {
            max_active_downloads: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(client.network().await.unwrap().announce_port, Some(51413));
    client
        .set_announce_port(std::num::NonZeroU16::new(51414).unwrap())
        .await
        .unwrap();
    server.verify().await;
}

#[test]
fn encryption_mode_round_trips_through_the_wire_names() {
    use rtbit_client::EncryptionMode;
    for mode in EncryptionMode::ALL {
        assert_eq!(EncryptionMode::parse(mode.as_str()), Some(mode));
        assert_eq!(
            serde_json::to_string(&mode).unwrap(),
            format!("\"{}\"", mode.as_str())
        );
        let net: rtbit_client::NetworkConfig = serde_json::from_str(&format!(
            r#"{{"listen_ip":null,"listen_port":null,"dht_enabled":false,"pex_enabled":true,"lsd_enabled":false,"upnp_port_forward":false,"encryption":"{}"}}"#,
            mode.as_str()
        ))
        .unwrap();
        assert_eq!(
            net.encryption.as_deref().and_then(EncryptionMode::parse),
            Some(mode)
        );
    }
    assert_eq!(EncryptionMode::parse("forced"), None);
    assert_eq!(EncryptionMode::default(), EncryptionMode::Prefer);
}

#[tokio::test]
async fn network_set_posts_the_encryption_mode() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/network"))
        .and(body_json(serde_json::json!({"encryption": "required"})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"restart_required":false,"message":"saved"}"#,
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client
        .set_network(&rtbit_client::NetworkSettings {
            encryption: Some(rtbit_client::EncryptionMode::Required.as_str().to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn runtime_toggles_post_only_their_own_field() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    for body in [
        serde_json::json!({"disable_upload": true}),
        serde_json::json!({"disable_trackers": false}),
        serde_json::json!({"tracker_interval_secs": 120}),
        serde_json::json!({"tracker_interval_secs": 0}),
        serde_json::json!({"upnp_server_enabled": true, "upnp_server_friendly_name": "Attic"}),
        serde_json::json!({"upnp_server_enabled": false}),
    ] {
        Mock::given(method("POST"))
            .and(path("/session/network"))
            .and(body_json(body))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
    }
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.set_upload_disabled(true).await.unwrap();
    client.set_trackers_disabled(false).await.unwrap();
    client.set_tracker_interval(Some(120)).await.unwrap();
    client.set_tracker_interval(None).await.unwrap();
    client.set_upnp_server(true, Some("Attic")).await.unwrap();
    client.set_upnp_server(false, None).await.unwrap();
    server.verify().await;

    // The running values decode; a daemon without them reads as the defaults.
    let net: rtbit_client::NetworkConfig = serde_json::from_str(
        r#"{"listen_ip":null,"listen_port":null,"dht_enabled":false,"pex_enabled":true,"lsd_enabled":false,"upnp_port_forward":false,"encryption":null,"disable_upload":true,"disable_trackers":true,"tracker_interval_secs":120,"upnp_server_enabled":true,"upnp_server_friendly_name":"Attic"}"#,
    )
    .unwrap();
    assert!(net.disable_upload && net.disable_trackers && net.upnp_server_enabled);
    assert_eq!(net.tracker_interval_secs, Some(120));
    assert_eq!(net.upnp_server_friendly_name.as_deref(), Some("Attic"));
    let old: rtbit_client::NetworkConfig = serde_json::from_str(&fixture("network.json")).unwrap();
    assert!(!old.disable_upload && !old.disable_trackers && !old.upnp_server_enabled);
    assert_eq!(old.tracker_interval_secs, None);
}

#[tokio::test]
async fn network_save_without_persistence_is_a_daemon_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/network"))
        .respond_with(ResponseTemplate::new(409))
        .mount(&server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let err = client.reset_network().await.unwrap_err();
    assert!(matches!(err, rtbit_client::Error::Daemon { status, .. } if status.as_u16() == 409));
}

#[tokio::test]
async fn rss_lists_feeds_and_items_and_posts_one_download() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    for (route, file) in [
        ("/rss/feeds", "rss-feeds.json"),
        ("/rss/items", "rss-items.json"),
        ("/rss/rules", "rss-rules.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(fixture(file), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/rss/items/ep-1/download"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let snap = client.rss().await.unwrap();
    assert_eq!(snap.feeds.len(), 1);
    assert_eq!(snap.feeds[0].name, "Show");
    assert_eq!(snap.items[0].title, "Episode One");
    assert!(!snap.items[0].downloaded);
    assert_eq!(snap.rules.len(), 1);
    assert_eq!(snap.rules[0].id, "r-1");
    assert_eq!(snap.rules[0].feed_names, ["Show"]);
    assert_eq!(snap.rules[0].category.as_deref(), Some("tv"));
    assert_eq!(snap.rules[0].priority, 2);
    assert!(snap.rules[0].enabled);
    assert!(
        snap.rules[0].track_episodes,
        "a daemon without the field tracks episodes"
    );
    client.download_rss_item("ep-1").await.unwrap();
    server.verify().await;
}

fn rule_body() -> rtbit_client::RssRuleBody {
    rtbit_client::RssRuleBody {
        name: "Show 1080p".into(),
        feed_names: vec!["Show".into()],
        category: Some("tv".into()),
        priority: 2,
        match_regex: "Show.*1080p".into(),
        enabled: true,
        track_episodes: false,
    }
}

async fn logged_in(server: &MockServer) -> Client {
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client
}

#[tokio::test]
async fn rss_rule_add_update_and_delete_use_the_rule_routes() {
    let server = MockServer::start().await;
    let expected = serde_json::json!({
        "name": "Show 1080p",
        "feed_names": ["Show"],
        "category": "tv",
        "priority": 2,
        "match_regex": "Show.*1080p",
        "enabled": true,
        "track_episodes": false,
    });
    Mock::given(method("POST"))
        .and(path("/rss/rules"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(expected.clone()))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"status":true}"#, "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/rss/rules/r%201"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(expected))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"status":true}"#, "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/rss/rules/r-1"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"status":true}"#, "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = logged_in(&server).await;
    client.add_rss_rule(&rule_body()).await.unwrap();
    client.update_rss_rule("r 1", &rule_body()).await.unwrap();
    client.delete_rss_rule("r-1").await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn rss_rule_episodes_reads_the_rule_history() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rss/rules/r%201/episodes"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"[{"show":"show name","season":1,"episode":2,"title":"Show Name S01E02",
                "matched_at":"2026-10-31T10:00:00Z","torrent_id":4},
               {"show":"show name","season":1,"episode":1,"title":"Show Name S01E01",
                "matched_at":"2026-10-30T10:00:00Z","torrent_id":null}]"#,
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = logged_in(&server).await;
    let episodes = client.rss_rule_episodes("r 1").await.unwrap();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0].episode, 2);
    assert_eq!(episodes[0].torrent_id, Some(4));
    assert_eq!(episodes[1].torrent_id, None);
    assert_eq!(episodes[1].title, "Show Name S01E01");
    server.verify().await;
}

#[tokio::test]
async fn a_rejected_rule_pattern_keeps_the_daemon_reason() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/rss/rules"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(
            r#"{"error_kind":"internal_error","human_readable":"invalid filter pattern: invalid regex: unclosed group","status":400}"#,
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = logged_in(&server).await;
    let err = client.add_rss_rule(&rule_body()).await.unwrap_err();
    match err {
        Error::Daemon {
            message: Some(text),
            ..
        } => assert_eq!(
            text,
            "invalid filter pattern: invalid regex: unclosed group"
        ),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn a_401_on_rule_delete_refreshes_once_and_retries() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/rss/rules/r-1"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/refresh"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("refresh.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/rss/rules/r-1"))
        .and(header("authorization", "Bearer access-2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"status":true}"#, "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = logged_in(&server).await;
    client.delete_rss_rule("r-1").await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn set_file_included_posts_one_file_and_surfaces_bad_index() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/7/files/2/included"))
        .and(body_json(serde_json::json!({"included": true})))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/7/files/9/included"))
        .respond_with(ResponseTemplate::new(400))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.set_file_included(7, 2, true).await.unwrap();
    assert!(client.set_file_included(7, 9, true).await.is_err());
    server.verify().await;
}

#[tokio::test]
async fn set_file_priority_posts_level() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/7/files/2/priority"))
        .and(body_json(serde_json::json!({"priority": 6})))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.set_file_priority(7, 2, 6).await.unwrap();
    server.verify().await;
}

#[test]
fn advanced_decodes_legacy_and_full_bodies() {
    // An older daemon sends only the three timeouts. The new knobs read as None.
    let legacy: rtbit_client::AdvancedConfig =
        serde_json::from_str(&fixture("advanced-legacy.json")).unwrap();
    assert_eq!(legacy.connect_timeout_secs, Some(10));
    assert_eq!(legacy.keep_alive_secs, Some(120));
    assert_eq!(legacy.fastresume_validation_denom, None);

    let full: rtbit_client::AdvancedConfig =
        serde_json::from_str(&fixture("advanced.json")).unwrap();
    assert_eq!(full.upload_slots, Some(4));
    assert_eq!(full.magnet_resolution_timeout_secs, Some(120));
    assert_eq!(full.max_concurrent_handshakes, Some(64));
    assert_eq!(full.fastresume_validation_denom, Some(50));
}

#[test]
fn advanced_post_body_omits_unset_knobs() {
    // A legacy-only body must serialise to the three-field shape an old daemon expects.
    let legacy = rtbit_client::AdvancedConfig {
        connect_timeout_secs: Some(10),
        read_write_timeout_secs: Some(30),
        keep_alive_secs: Some(120),
        ..Default::default()
    };
    let value = serde_json::to_value(&legacy).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"connect_timeout_secs": 10, "read_write_timeout_secs": 30, "keep_alive_secs": 120})
    );
}

#[tokio::test]
async fn set_advanced_round_trips_body_and_reads_restart_flag() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let body = rtbit_client::AdvancedConfig {
        connect_timeout_secs: Some(10),
        read_write_timeout_secs: Some(30),
        keep_alive_secs: Some(120),
        upload_slots: Some(4),
        magnet_resolution_timeout_secs: Some(120),
        max_concurrent_handshakes: Some(64),
        fastresume_validation_denom: Some(50),
        concurrent_recheck_limit: Some(2),
        recheck_read_mibps: Some(100),
    };
    Mock::given(method("POST"))
        .and(path("/session/advanced"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(serde_json::to_value(&body).unwrap()))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(r#"{"restart_required": true}"#, "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let saved = client.set_advanced(&body).await.unwrap();
    assert!(saved.restart_required);
    server.verify().await;
}

#[tokio::test]
async fn set_advanced_treats_empty_reply_as_no_restart() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/session/advanced"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let saved = client
        .set_advanced(&rtbit_client::AdvancedConfig {
            connect_timeout_secs: Some(10),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!saved.restart_required);
    server.verify().await;
}

/// The full fixture is the daemon's `GET /session/advanced` field set. The
/// daemon crate checks the same file, so a field added on one side only fails
/// a test on the other. `peer_limit` and `concurrent_init_limit` belong to
/// `/torrents/limits` and must not appear here: the daemon ignores them.
#[test]
fn advanced_field_set_matches_the_shared_fixture() {
    use std::collections::BTreeSet;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(
        dead_code,
        reason = "fields exist only so `deny_unknown_fields` checks the wire shape; they are never read"
    )]
    struct StrictCopy {
        connect_timeout_secs: Option<u64>,
        read_write_timeout_secs: Option<u64>,
        keep_alive_secs: Option<u64>,
        upload_slots: Option<u64>,
        magnet_resolution_timeout_secs: Option<u64>,
        max_concurrent_handshakes: Option<u64>,
        fastresume_validation_denom: Option<u64>,
        concurrent_recheck_limit: Option<u64>,
        recheck_read_mibps: Option<u64>,
    }
    let text = fixture("advanced.json");
    serde_json::from_str::<StrictCopy>(&text).expect("fixture has exactly the daemon fields");

    // Build the sent key set from a fully populated literal, not by decoding the
    // fixture: a field missing from the fixture decodes as `None`, and
    // `skip_serializing_if` then drops it, so the comparison would never see it.
    // The literal has no `..Default`, so a new client field fails to compile here.
    let full = rtbit_client::AdvancedConfig {
        connect_timeout_secs: Some(10),
        read_write_timeout_secs: Some(30),
        keep_alive_secs: Some(120),
        upload_slots: Some(4),
        magnet_resolution_timeout_secs: Some(120),
        max_concurrent_handshakes: Some(64),
        fastresume_validation_denom: Some(50),
        concurrent_recheck_limit: Some(2),
        recheck_read_mibps: Some(100),
    };
    // Exhaustive destructure, no `..`: adding a client field breaks compilation
    // until this test and the shared fixture list it.
    let rtbit_client::AdvancedConfig {
        connect_timeout_secs: _,
        read_write_timeout_secs: _,
        keep_alive_secs: _,
        upload_slots: _,
        magnet_resolution_timeout_secs: _,
        max_concurrent_handshakes: _,
        fastresume_validation_denom: _,
        concurrent_recheck_limit: _,
        recheck_read_mibps: _,
    } = &full;
    let sent: BTreeSet<String> = serde_json::to_value(&full)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let expected: BTreeSet<String> = serde_json::from_str::<serde_json::Value>(&text)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(sent, expected, "client body keys differ from the daemon's");
    assert!(!sent.contains("peer_limit") && !sent.contains("concurrent_init_limit"));
}

#[tokio::test]
async fn set_limits_posts_peer_and_init_limits_to_the_limits_route() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let limits = rtbit_client::RateLimits {
        upload_bps: None,
        download_bps: Some(1_000_000),
        peer_limit: Some(50),
        concurrent_init_limit: Some(4),
    };
    Mock::given(method("POST"))
        .and(path("/torrents/limits"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(serde_json::to_value(&limits).unwrap()))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    client.set_limits(&limits).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn bulk_category_is_one_request_and_decodes_refused_torrents() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/torrents/bulk/category"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(serde_json::json!({
            "ids": [3, 5],
            "category": "movies"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "failures": [{"id": 5, "error": "torrent is read-only"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = logged_in(&server).await;
    let response = client
        .set_torrents_category(&[3, 5], Some("movies"))
        .await
        .unwrap();
    assert_eq!(response.failures.len(), 1);
    assert_eq!(response.failures[0].id, 5);
    assert_eq!(response.failures[0].error, "torrent is read-only");
    server.verify().await;
}

#[tokio::test]
async fn bulk_tag_add_and_remove_each_use_one_request() {
    let server = MockServer::start().await;
    for (route, tags) in [
        ("/torrents/bulk/tags/add", serde_json::json!(["new", "tv"])),
        ("/torrents/bulk/tags/remove", serde_json::json!(["old"])),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .and(body_json(serde_json::json!({"ids": [3, 5], "tags": tags})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "failures": []
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    let mut client = logged_in(&server).await;
    client
        .add_torrents_tags(&[3, 5], &["new".into(), "tv".into()])
        .await
        .unwrap();
    client
        .remove_torrents_tags(&[3, 5], &["old".into()])
        .await
        .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn categories_list_reads_limits_and_save_posts_only_set_limits() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    Mock::given(method("GET"))
        .and(path("/torrents/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tv": {"name": "tv", "ratio_limit": 2.5,
                   "seeding_time_limit": {"secs": 3600, "nanos": 0}},
            "iso": {"name": "iso"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/categories"))
        .and(body_json(serde_json::json!({
            "name": "tv", "ratio_limit": 1.5, "seeding_time_limit": 7200
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let cats = client.list_categories().await.unwrap();
    assert_eq!(cats[0].name, "iso");
    assert_eq!(cats[0].ratio_limit, None);
    assert_eq!(cats[1].ratio_limit, Some(2.5));
    assert_eq!(cats[1].seeding_time_limit, Some(3600));
    assert_eq!(cats[1].inactive_seeding_time_limit, None);

    let limits = rtbit_client::CategoryLimits::parse("1.5", "120", "").unwrap();
    client
        .save_category(&limits.into_body("tv", None))
        .await
        .unwrap();
}

#[tokio::test]
async fn on_complete_round_trips_through_get_and_post() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/session/on_complete"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(fixture("on_complete.json"), "application/json"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let saved = rtbit_client::OnCompleteConfig {
        auto_extract: false,
        extract_to_subfolder: true,
        command: None,
        webhook_url: Some("https://hooks.example/done".into()),
        ..Default::default()
    };
    Mock::given(method("POST"))
        .and(path("/session/on_complete"))
        .and(header("authorization", "Bearer access-1"))
        .and(body_json(serde_json::to_value(&saved).unwrap()))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = logged_in(&server).await;
    let got = client.on_complete().await.unwrap();
    assert!(got.auto_extract);
    assert!(!got.extract_to_subfolder);
    assert_eq!(
        got.command.as_deref(),
        Some("notify-send \"$RTBIT_TORRENT_NAME done\"")
    );
    assert_eq!(
        got.webhook_url.as_deref(),
        Some("http://localhost:9000/hook")
    );
    client.set_on_complete(&saved).await.unwrap();
    server.verify().await;
}

#[tokio::test]
async fn delete_category_sends_delete_with_encoded_name() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/torrents/categories/my%20cat"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let mut client = logged_in(&server).await;
    client.delete_category("my cat").await.unwrap();
    server.verify().await;
}

#[test]
fn category_limits_validate() {
    use rtbit_client::CategoryLimits as L;
    assert_eq!(L::parse(" ", "", "").unwrap(), L::default());
    assert!(L::parse("-1", "", "").is_err());
    assert!(L::parse("abc", "", "").is_err());
    assert!(L::parse("inf", "", "").is_err());
    assert!(L::parse("", "1.5", "").is_err());
    assert!(L::parse("", "", "-3").is_err());
    assert_eq!(L::parse("0", "5", "6").unwrap().inactive_minutes, Some(6));
}

#[tokio::test]
async fn add_with_sends_only_files_and_reads_the_new_id() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents"))
        .and(wiremock::matchers::query_param("only_files", "0,2"))
        .and(wiremock::matchers::query_param("output_folder", "/data"))
        .and(wiremock::matchers::query_param_is_missing("list_only"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"id":7,"details":{"info_hash":"aa","name":"x","output_folder":"/data","files":[]},"output_folder":"/data"}"#,
            "application/json",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let params = rtbit_client::AddParams {
        save_path: Some("/data".into()),
        only_files: Some(vec![0, 2]),
        ..Default::default()
    };
    let added = client.add_with(b"d4:infoe", false, &params).await.unwrap();
    assert_eq!(added.id, Some(7));
    server.verify().await;
}

#[tokio::test]
async fn add_with_sends_category_order_and_layout() {
    use wiremock::matchers::{query_param, query_param_is_missing};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents"))
        .and(query_param("category", "tv shows"))
        .and(query_param("sequential_download", "true"))
        .and(query_param("first_last_piece_priority", "true"))
        .and(query_param("content_layout", "NoSubfolder"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(r#"{"id":3}"#, "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents"))
        .and(query_param_is_missing("category"))
        .and(query_param_is_missing("sequential_download"))
        .and(query_param_is_missing("first_last_piece_priority"))
        .and(query_param_is_missing("content_layout"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(r#"{"id":4}"#, "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let params = rtbit_client::AddParams {
        category: Some("tv shows".into()),
        sequential_download: true,
        first_last_piece_priority: true,
        content_layout: Some(rtbit_client::ContentLayout::NoSubfolder),
        ..Default::default()
    };
    let added = client.add_with(b"d4:infoe", false, &params).await.unwrap();
    assert_eq!(added.id, Some(3));
    let plain = client
        .add_with(b"d4:infoe", false, &rtbit_client::AddParams::default())
        .await
        .unwrap();
    assert_eq!(plain.id, Some(4));
    server.verify().await;
}

#[tokio::test]
async fn resolve_magnet_returns_the_torrent_bytes() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
    Mock::given(method("POST"))
        .and(path("/torrents/resolve_magnet"))
        .and(wiremock::matchers::body_string(magnet))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(b"d4:infoe".to_vec(), "application/x-bittorrent"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    assert_eq!(client.resolve_magnet(magnet).await.unwrap(), b"d4:infoe");
    server.verify().await;
}

#[tokio::test]
async fn toggles_post_enabled_to_their_native_routes() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    for (toggle, route, enabled) in [
        (TorrentToggle::Sequential, "/torrents/4/sequential", true),
        (
            TorrentToggle::FirstLastPiece,
            "/torrents/4/first_last_piece",
            false,
        ),
        (TorrentToggle::ForceStart, "/torrents/4/force_start", true),
        (
            TorrentToggle::SuperSeeding,
            "/torrents/4/super_seeding",
            false,
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(header("authorization", "Bearer access-1"))
            .and(body_json(serde_json::json!({ "enabled": enabled })))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
        client.set_torrent_toggle(4, toggle, enabled).await.unwrap();
    }
}

#[tokio::test]
async fn reannounce_and_queue_moves_post_the_native_routes() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    for route in [
        "/torrents/4/reannounce",
        "/torrents/4/queue/top",
        "/torrents/4/queue/up",
        "/torrents/4/queue/down",
        "/torrents/4/queue/bottom",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
            .expect(1)
            .mount(&server)
            .await;
    }
    client.reannounce_torrent(4).await.unwrap();
    for movement in [
        QueueMove::Top,
        QueueMove::Up,
        QueueMove::Down,
        QueueMove::Bottom,
    ] {
        client.move_in_queue(4, movement).await.unwrap();
    }
}

#[tokio::test]
async fn per_torrent_limits_read_and_write() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    Mock::given(method("GET"))
        .and(path("/torrents/4/limits"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(r#"{"download_bps":1024}"#, "application/json"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/4/seed_limits"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            r#"{"ratio_limit":1.5,"time_limit_secs":null,"inactive_time_limit_secs":60}"#,
            "application/json",
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/4/limits"))
        .and(body_json(
            serde_json::json!({ "download_bps": null, "upload_bps": 2048 }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/torrents/4/seed_limits"))
        .and(body_json(serde_json::json!({
            "ratio_limit": 2.0,
            "time_limit_secs": null,
            "inactive_time_limit_secs": 0
        })))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{}", "application/json"))
        .expect(1)
        .mount(&server)
        .await;

    let rate = client.torrent_rate_limits(4).await.unwrap();
    assert_eq!(rate.download_bps, Some(1024));
    assert_eq!(rate.upload_bps, None);
    let share = client.torrent_share_limits(4).await.unwrap();
    assert_eq!(share.ratio_limit, Some(1.5));
    assert_eq!(share.inactive_time_limit_secs, Some(60));
    client
        .set_torrent_rate_limits(4, None, Some(2048))
        .await
        .unwrap();
    client
        .set_torrent_share_limits(
            4,
            &TorrentShareLimits {
                ratio_limit: Some(2.0),
                time_limit_secs: None,
                inactive_time_limit_secs: Some(0),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn torrent_file_returns_the_raw_bytes() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    Mock::given(method("GET"))
        .and(path("/torrents/4/metadata"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(b"d4:infod4:name1:aee".to_vec(), "application/x-bittorrent"),
        )
        .mount(&server)
        .await;
    assert_eq!(
        client.torrent_file(4).await.unwrap(),
        b"d4:infod4:name1:aee"
    );
}

#[test]
fn list_flags_parse_and_default_when_absent() {
    let list: rtbit_client::TorrentList = serde_json::from_str(
        r#"{"torrents":[
            {"id":1,"info_hash":"a","name":"a","output_folder":"/d",
             "flags":{"sequential":true,"first_last_piece":false,"force_start":true,"super_seeding":false,"queue_position":3}},
            {"id":2,"info_hash":"b","name":"b","output_folder":"/d"}
        ],"total":2}"#,
    )
    .unwrap();
    let flags = list.torrents[0].flags.unwrap();
    assert!(flags.sequential && flags.force_start && !flags.super_seeding);
    assert_eq!(flags.queue_position, 3);
    assert!(TorrentToggle::Sequential.is_on(&flags));
    assert!(list.torrents[1].flags.is_none());
}

#[tokio::test]
async fn tag_peer_log_and_credential_routes_post_their_bodies() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    for (route, body) in [
        ("/tags/create", serde_json::json!({"tags": ["a"]})),
        ("/tags/delete", serde_json::json!({"tags": ["a"]})),
        ("/tags/rename", serde_json::json!({"from": "a", "to": "b"})),
        ("/peers/unban", serde_json::json!({"peers": ["1.2.3.4"]})),
        (
            "/auth/change_credentials",
            serde_json::json!({"current_password": "old", "new_username": null, "new_password": "new"}),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(body_json(body))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/torrents/bulk/tags/set"))
        .and(body_json(serde_json::json!({"ids": [1, 2], "tags": ["x"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/rust_log"))
        .and(wiremock::matchers::body_string("debug"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/peers/banned"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"ips": ["1.2.3.4"]})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let a = vec!["a".to_string()];
    client.create_tags(&a).await.unwrap();
    client.delete_tags(&a).await.unwrap();
    client.rename_tag("a", "b").await.unwrap();
    client.unban_peers(&["1.2.3.4".to_string()]).await.unwrap();
    client
        .change_credentials("old", None, Some("new"))
        .await
        .unwrap();
    client
        .set_torrents_tags(&[1, 2], &["x".to_string()])
        .await
        .unwrap();
    client.set_log_filter("debug").await.unwrap();
    let banned = client.banned_peers().await.unwrap();
    assert_eq!(banned, vec!["1.2.3.4".parse::<std::net::IpAddr>().unwrap()]);
    server.verify().await;
}

#[tokio::test]
async fn runtime_settings_read_and_write_their_routes() {
    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    for (route, body) in [
        ("/rust_log", serde_json::json!({"filter": "info"})),
        (
            "/rss/settings",
            serde_json::json!({"rss_history_limit": 500, "combine_duplicate_items": false}),
        ),
        (
            "/indexarr/config",
            serde_json::json!({"enabled": false, "url": null, "api_key_set": true}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/rss/settings"))
        .and(body_json(
            serde_json::json!({"rss_history_limit": 250, "combine_duplicate_items": true}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"rss_history_limit": 250, "combine_duplicate_items": true}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    // Unset fields stay out of the body, so the daemon keeps them.
    Mock::given(method("POST"))
        .and(path("/indexarr/config"))
        .and(body_json(
            serde_json::json!({"enabled": true, "url": "http://one"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"enabled": true, "url": "http://one", "api_key_set": true}),
        ))
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(client.log_filter().await.unwrap(), "info");
    let rss = client.rss_settings().await.unwrap();
    assert_eq!(rss.rss_history_limit, 500);
    assert!(!rss.combine_duplicate_items);
    client
        .set_rss_settings(&rtbit_client::RssSettings {
            rss_history_limit: 250,
            combine_duplicate_items: true,
        })
        .await
        .unwrap();
    let config = client.indexarr_config().await.unwrap();
    assert!(!config.enabled && config.api_key_set);
    let config = client
        .set_indexarr_config(&rtbit_client::IndexarrConfigUpdate {
            enabled: Some(true),
            url: Some("http://one".into()),
            api_key: None,
        })
        .await
        .unwrap();
    assert!(config.enabled);
    assert_eq!(config.url.as_deref(), Some("http://one"));
    server.verify().await;
}

/// WI-5577: the read-only user, API keys and torrent creation.
#[tokio::test]
async fn account_key_and_create_routes_match_the_daemon() {
    use rtbit_client::Role;
    use wiremock::matchers::{body_string, query_param};

    let server = MockServer::start().await;
    let mut client = logged_in(&server).await;
    assert!(client.is_for(&server.uri()));
    assert!(client.is_for(&format!("{}/", server.uri())));
    assert!(!client.is_for("http://127.0.0.1:1"));

    Mock::given(method("GET"))
        .and(path("/auth/read_only_user"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"username": "viewer"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/read_only_user"))
        .and(body_json(
            serde_json::json!({"username": "viewer", "password": "pw"}),
        ))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let key = serde_json::json!(
        {"id": "ab12", "name": "sonarr", "role": "read_only", "created_at": 1700000000}
    );
    Mock::given(method("GET"))
        .and(path("/auth/api_keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([key])))
        .expect(1)
        .mount(&server)
        .await;
    let mut created = key.clone();
    created["key"] = "rtb_secret".into();
    Mock::given(method("POST"))
        .and(path("/auth/api_keys"))
        .and(body_json(
            serde_json::json!({"name": "sonarr", "role": "read_only"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(created))
        .expect(1)
        .mount(&server)
        .await;
    for route in ["/auth/read_only_user", "/auth/api_keys/ab12"] {
        Mock::given(method("DELETE"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/torrents/create"))
        .and(query_param("output", "magnet"))
        .and(query_param("name", "My files & more"))
        .and(query_param("trackers", "http://t.example/announce?a=1&b=2"))
        .and(body_string("/data/my files"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("torrent-id", "7")
                .insert_header("torrent-info-hash", "00ff")
                .set_body_string("magnet:?xt=urn:btih:00ff"),
        )
        .expect(1)
        .mount(&server)
        .await;

    assert_eq!(
        client.read_only_user().await.unwrap().as_deref(),
        Some("viewer")
    );
    client.set_read_only_user("viewer", "pw").await.unwrap();
    client.remove_read_only_user().await.unwrap();
    let keys = client.api_keys().await.unwrap();
    assert_eq!(keys[0].role, Role::ReadOnly);
    let created = client
        .create_api_key("sonarr", Role::ReadOnly)
        .await
        .unwrap();
    assert_eq!(created.info, keys[0]);
    assert_eq!(created.key, "rtb_secret");
    assert!(!format!("{created:?}").contains("rtb_secret"));
    client.delete_api_key("ab12").await.unwrap();
    let torrent = client
        .create_torrent(
            "/data/my files",
            Some("My files & more"),
            &["http://t.example/announce?a=1&b=2".to_owned()],
        )
        .await
        .unwrap();
    assert_eq!((torrent.id, torrent.info_hash.as_str()), (7, "00ff"));
    assert_eq!(torrent.magnet, "magnet:?xt=urn:btih:00ff");
    server.verify().await;
}

async fn mount_login(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("login.json"), "application/json"),
        )
        .mount(server)
        .await;
}

/// WI-5578: the daemon answers these only once the swarm has sent the metadata,
/// which takes longer than the 5 s read timeout.
#[tokio::test]
async fn magnet_calls_outlive_the_read_timeout() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    let slow = std::time::Duration::from_secs(6);
    for (route, body) in [
        ("/torrents", "{}"),
        ("/torrents/resolve_magnet", "d4:infoe"),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(body)
                    .set_delay(slow),
            )
            .mount(&server)
            .await;
    }

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
    let (mut by_options, mut resolver) = (client.clone(), client.clone());
    let params = rtbit_client::AddParams::default();
    let (added, added_with, resolved) = tokio::join!(
        client.add_magnet(magnet, None, None, false),
        by_options.add_with(magnet.as_bytes(), true, &params),
        resolver.resolve_magnet(magnet),
    );
    added.unwrap();
    added_with.unwrap();
    assert_eq!(resolved.unwrap(), b"d4:infoe");
}

/// The refresh token works once, so a clone must adopt the pair another copy got.
#[tokio::test]
async fn clones_share_one_token_refresh() {
    let server = MockServer::start().await;
    mount_login(&server).await;
    Mock::given(method("GET"))
        .and(path("/stats"))
        .and(header("authorization", "Bearer access-1"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/stats"))
        .and(header("authorization", "Bearer access-9"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(fixture("stats.json"), "application/json"),
        )
        .mount(&server)
        .await;
    let mut pair: serde_json::Value = serde_json::from_str(&fixture("login.json")).unwrap();
    pair["access_token"] = "access-9".into();
    pair["refresh_token"] = "refresh-9".into();
    Mock::given(method("POST"))
        .and(path("/auth/refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pair))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = Client::new(server.uri()).unwrap();
    client.login("ada", "secret").await.unwrap();
    let mut clone = client.clone();
    let (a, b) = tokio::join!(clone.stats(), client.stats());
    a.unwrap();
    b.unwrap();
    assert_eq!(client.refresh_token(), Some("refresh-9"));
    assert_eq!(clone.refresh_token(), Some("refresh-9"));
    server.verify().await;
}
