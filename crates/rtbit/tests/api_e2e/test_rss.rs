use tempfile::TempDir;

use crate::harness::{
    self, Daemon, StaticHttpServer, StubTracker, copy_dir_recursive, create_test_payload,
    create_torrent_file, wait_torrent_count, wait_torrent_finished,
};
use rtbit_client::RssRuleBody;

/// RSS end-to-end: feed → rule match → automatic download.
///
/// 1. Run a local HTTP server with an RSS feed XML and a .torrent enclosure
/// 2. Start rtbit, add the feed and a matching rule via the RSS API
/// 3. Trigger a poll, wait for the rule to match and download to complete
/// 4. Verify episode history
#[tokio::test(flavor = "multi_thread")]
#[ignore = "e2e: boots real daemons, runs in merge queue"]
async fn rss_feed_rule_auto_download() {
    let root = TempDir::with_prefix("api_e2e_rss_").unwrap();

    // ── Payload & tracker ──
    let payload_name = "rss-episode";
    let payload_root = root.path().join(payload_name);
    std::fs::create_dir_all(&payload_root).unwrap();
    create_test_payload(&payload_root, &[("episode.bin", 16384)]);

    let tracker = StubTracker::start();

    let torrent_dir = root.path().join("torrents");
    std::fs::create_dir_all(&torrent_dir).unwrap();
    let torrent_path = torrent_dir.join("rss-ep.torrent");
    create_torrent_file(
        &payload_root,
        &torrent_path,
        16384,
        Some(&tracker.announce_url()),
    );
    let torrent_bytes = std::fs::read(&torrent_path).unwrap();

    // ── Seeder ──
    let seeder_home = root.path().join("seeder");
    std::fs::create_dir_all(&seeder_home).unwrap();
    harness::provision_auth(&seeder_home);

    let seeder_bt_port = harness::free_port();
    let seeder_bt_str = seeder_bt_port.to_string();
    let seeder = Daemon::start(
        &seeder_home,
        &[
            "--listen-port",
            &seeder_bt_str,
            "--announce-port",
            &seeder_bt_str,
            "--listen-ip",
            "127.0.0.1",
        ],
        &[],
    );
    copy_dir_recursive(&payload_root, &seeder.download_dir);

    let mut seeder_client = seeder.client().await;
    seeder_client
        .add_torrent_file(
            &torrent_bytes,
            Some(seeder.download_dir.to_str().unwrap()),
            None,
            false,
        )
        .await
        .unwrap();

    let seeder_list = seeder_client.torrents_with_stats().await.unwrap();
    let seeder_tid = seeder_list.torrents[0].id.unwrap();
    wait_torrent_finished(&mut seeder_client, seeder_tid, 60).await;

    // ── Static HTTP server: RSS feed + torrent file ──
    let torrent_serve_path = "/episode.torrent";
    let feed_path = "/feed.xml";

    // Build the RSS XML
    // The feed server must be started first to know its URL for the enclosure
    let feed_server_port = harness::free_port();
    let torrent_url = format!("http://localhost:{feed_server_port}{torrent_serve_path}");
    let feed_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>E2E Test Feed</title>
    <item>
      <title>TestShow S01E01 720p</title>
      <enclosure url="{torrent_url}" type="application/x-bittorrent" />
    </item>
  </channel>
</rss>"#
    );

    let _feed_server = StaticHttpServer::start_on_port(
        feed_server_port,
        vec![
            (
                feed_path.to_string(),
                "application/rss+xml".to_string(),
                feed_xml.into_bytes(),
            ),
            (
                torrent_serve_path.to_string(),
                "application/x-bittorrent".to_string(),
                torrent_bytes.clone(),
            ),
        ],
    );

    // ── Downloader daemon ──
    let dl_home = root.path().join("downloader");
    std::fs::create_dir_all(&dl_home).unwrap();
    harness::provision_auth(&dl_home);

    let dl_bt_port = harness::free_port();
    let dl_bt_str = dl_bt_port.to_string();
    let dl = Daemon::start(
        &dl_home,
        &[
            "--listen-port",
            &dl_bt_str,
            "--announce-port",
            &dl_bt_str,
            "--listen-ip",
            "127.0.0.1",
            "--tracker-refresh-interval",
            "5s",
        ],
        &[],
    );

    let mut dl_client = dl.client().await;

    // ── Add RSS feed ──
    // Use `localhost` instead of `127.0.0.1` so the RSS URL check passes
    // (it rejects literal loopback IPs but accepts hostnames).
    let feed_url = format!("http://localhost:{}{}", feed_server_port, feed_path);
    dl_client.add_rss_feed("e2e-feed", &feed_url).await.unwrap();

    // Verify feed shows up
    let rss = dl_client.rss().await.unwrap();
    assert_eq!(rss.feeds.len(), 1);
    assert_eq!(rss.feeds[0].name, "e2e-feed");

    // ── Add matching rule ──
    dl_client
        .add_rss_rule(&RssRuleBody {
            name: "e2e-rule".to_string(),
            feed_names: vec!["e2e-feed".to_string()],
            category: None,
            priority: 1,
            match_regex: "TestShow.*720p".to_string(),
            enabled: true,
            track_episodes: true,
        })
        .await
        .unwrap();

    let rules = dl_client.rss_rules().await.unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].name, "e2e-rule");
    let rule_id = rules[0].id.clone();

    // ── Wait for RSS poll + auto-download ──
    // The daemon polls RSS feeds and auto-downloads matching items.
    // Wait for a torrent to appear.
    wait_torrent_count(&mut dl_client, 1, 60).await;

    let list = dl_client.torrents_with_stats().await.unwrap();
    let dl_tid = list.torrents[0].id.unwrap();

    // Wait for download completion
    wait_torrent_finished(&mut dl_client, dl_tid, 120).await;

    // ── Verify episode history ──
    let episodes = dl_client.rss_rule_episodes(&rule_id).await.unwrap();
    assert!(
        !episodes.is_empty(),
        "rule should have matched at least one episode"
    );
    // The episode should reference the downloaded torrent
    let ep = &episodes[0];
    assert!(ep.torrent_id.is_some(), "episode should have a torrent_id");

    // Verify the RSS items show the download
    let rss = dl_client.rss().await.unwrap();
    let downloaded_items: Vec<_> = rss.items.iter().filter(|i| i.downloaded).collect();
    assert!(
        !downloaded_items.is_empty(),
        "at least one RSS item should be marked downloaded"
    );
}
