// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import {
  BACKUP_SECTION_KEYS,
  SETTINGS_BACKUP_FORMAT,
  SETTINGS_BACKUP_VERSION,
  backupFileName,
  extractRssNotificationBackup,
  extractRssRuleBackup,
  extractRssSeriesBackup,
  extractWritableNetworkSettings,
  filterBackupSections,
  isAuthenticatedProxyUrl,
  isRedactedWebhookUrl,
  parseSettingsBackup,
  resolveSelectedBackupSections,
  serializeSettingsBackup,
  summarizeBackupSections,
} from "./settingsBackup.ts";

test("round-trips a full settings backup through JSON", () => {
  const settings = {
    limits: { download_bps: 1000, upload_bps: 500, peer_limit: 50 },
    folders: { download_folder: "/downloads", completed_folder: "/done" },
    downloads: { incomplete_file_suffix: true },
    alt_speed: {
      enabled: false,
      config: { download_rate: 100, upload_rate: 50 },
      schedule: null,
    },
    seed_limits: { ratio_limit: 2, time_limit_secs: 3600 },
    network: { listen_port: 51413, dht_enabled: true },
    proxy: { proxy_url: "socks5://127.0.0.1:9050" },
    ip_filter: { filter: "1.2.3.4" },
    advanced: {
      connect_timeout_secs: 10,
      read_write_timeout_secs: 30,
      keep_alive_secs: 60,
    },
    rss: { rss_history_limit: 500 },
    rss_feeds: [
      {
        name: "Demo Feed",
        url: "https://example.com/rss",
        poll_interval_secs: 300,
        category: "tv",
        filter_regex: null,
        enabled: true,
        auto_download: false,
      },
    ],
    rss_rules: [
      extractRssRuleBackup({
        id: "rule-1",
        name: "HD Rule",
        feed_names: ["Demo Feed"],
        category: "tv",
        priority: 10,
        match_regex: "1080p",
        enabled: true,
        track_episodes: true,
      }),
    ],
    rss_series: [
      extractRssSeriesBackup({
        id: "series-1",
        name: "Example Show",
        quality: "1080p",
        release_group: "DEMO",
        feed_names: ["Demo Feed"],
        category: "tv",
        destination_path: "/shows/{show}",
        enabled: true,
        latest_season: 1,
        latest_episode: 5,
        episode_count: 5,
      }),
    ],
    rss_notifications: [
      extractRssNotificationBackup({
        id: "notif-1",
        name: "My Webhook",
        kind: "webhook",
        enabled: true,
        url: "https://example.com/hook",
        has_url: true,
        has_pushover_user_key: false,
        has_pushover_api_token: false,
        has_pushbullet_token: false,
      }),
    ],
    ui: {
      start_paused: true,
      double_click_action: "toggle",
      speed_limit_unit: "mbps",
    },
  };

  const now = new Date("2026-12-30T10:30:00.000Z");
  const json = serializeSettingsBackup(settings, now);
  const parsed = parseSettingsBackup(json);

  assert.equal(parsed.format, SETTINGS_BACKUP_FORMAT);
  assert.equal(parsed.version, SETTINGS_BACKUP_VERSION);
  assert.equal(parsed.exported_at, "2026-12-30T10:30:00.000Z");
  assert.deepEqual(parsed.settings, settings);
  assert.equal(backupFileName(now), "rusttorrent-settings-2026-12-30.json");
  assert.equal("id" in parsed.settings.rss_rules[0], false);
  assert.equal("episode_count" in parsed.settings.rss_series[0], false);
  assert.equal("has_pushover_api_token" in parsed.settings.rss_notifications[0], false);
});

test("extractWritableNetworkSettings drops read-only runtime fields", () => {
  const writable = extractWritableNetworkSettings({
    listen_ip: "0.0.0.0",
    listen_port: 6881,
    dht_enabled: true,
    pex_enabled: true,
    lsd_enabled: false,
    upnp_port_forward: true,
    encryption: "prefer",
    http_api_listen: "127.0.0.1:3030",
    pending: { listen_port: 6882 },
    pending_status: "applied",
    can_save: true,
  });

  assert.deepEqual(writable, {
    listen_ip: "0.0.0.0",
    listen_port: 6881,
    dht_enabled: true,
    lsd_enabled: false,
    upnp_port_forward: true,
    encryption: "prefer",
  });
});

test("parseSettingsBackup accepts partial backups and summarizes sections", () => {
  const json = serializeSettingsBackup({
    folders: { download_folder: "/data", completed_folder: null },
    rss_feeds: [],
    rss_rules: [],
    rss_series: [],
    rss_notifications: [],
    ui: { start_paused: false },
  });
  const parsed = parseSettingsBackup(json);
  assert.deepEqual(summarizeBackupSections(parsed.settings), [
    "Folders",
    "RSS feeds",
    "RSS rules",
    "RSS series",
    "RSS notifications",
    "UI preferences",
  ]);
});

test("parseSettingsBackup rejects malformed JSON and invalid headers", () => {
  assert.throws(() => parseSettingsBackup("{"), /not valid JSON/i);
  assert.throws(() => parseSettingsBackup("[]"), /JSON object/i);
  assert.throws(
    () => parseSettingsBackup(JSON.stringify({ format: "other", version: 1, settings: {} })),
    /Unsupported backup format/i,
  );
  assert.throws(
    () =>
      parseSettingsBackup(
        JSON.stringify({
          format: SETTINGS_BACKUP_FORMAT,
          version: 99,
          settings: {},
        }),
      ),
    /Unsupported backup version/i,
  );
  assert.throws(
    () =>
      parseSettingsBackup(
        JSON.stringify({
          format: SETTINGS_BACKUP_FORMAT,
          version: SETTINGS_BACKUP_VERSION,
        }),
      ),
    /missing a "settings" object/i,
  );
});

test("parseSettingsBackup rejects invalid section field types", () => {
  const wrap = (settings) =>
    JSON.stringify({
      format: SETTINGS_BACKUP_FORMAT,
      version: SETTINGS_BACKUP_VERSION,
      settings,
    });

  assert.throws(
    () => parseSettingsBackup(wrap({ folders: { download_folder: 123 } })),
    /folders\.download_folder/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ downloads: { incomplete_file_suffix: "yes" } })),
    /incomplete_file_suffix/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ rss: { rss_history_limit: "500" } })),
    /rss_history_limit/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ rss_feeds: {} })),
    /rss_feeds.*array/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ rss_rules: [{ name: "bad" }] })),
    /rss_rules\[0\]/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ rss_series: [{ name: "bad" }] })),
    /rss_series\[0\]/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ rss_notifications: [{ name: "bad", kind: "fax" }] })),
    /rss_notifications\[0\]/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ ui: { double_click_action: "explode" } })),
    /double_click_action/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ ui: { speed_limit_unit: "gbps" } })),
    /speed_limit_unit/i,
  );
});

test("resolveSelectedBackupSections returns all sections when none are selected", () => {
  assert.deepEqual(resolveSelectedBackupSections([]), BACKUP_SECTION_KEYS);
  assert.deepEqual(resolveSelectedBackupSections(["ui", "folders", "ui"]), [
    "folders",
    "ui",
  ]);
});

test("filterBackupSections includes all when selection is empty and only marked keys otherwise", () => {
  const settings = {
    folders: { download_folder: "/data", completed_folder: null },
    rss_feeds: [],
    ui: { start_paused: true },
  };
  assert.deepEqual(filterBackupSections(settings, []), settings);
  assert.deepEqual(filterBackupSections(settings, ["folders", "rss_feeds"]), {
    folders: settings.folders,
    rss_feeds: settings.rss_feeds,
  });
  assert.deepEqual(filterBackupSections(settings, ["proxy"]), {});
});

test("isAuthenticatedProxyUrl detects userinfo in proxy URLs", () => {
  assert.equal(isAuthenticatedProxyUrl(null), false);
  assert.equal(isAuthenticatedProxyUrl(undefined), false);
  assert.equal(isAuthenticatedProxyUrl(""), false);
  assert.equal(isAuthenticatedProxyUrl("socks5://127.0.0.1:9050"), false);
  assert.equal(isAuthenticatedProxyUrl("http://proxy.example:8080"), false);
  assert.equal(
    isAuthenticatedProxyUrl("socks5://alice:***@127.0.0.1:9050"),
    true,
  );
  assert.equal(
    isAuthenticatedProxyUrl("http://alice:secret@proxy.example:8080"),
    true,
  );
  assert.equal(isAuthenticatedProxyUrl("http://alice@proxy.example:8080"), true);
});

test("isRedactedWebhookUrl detects server-redacted notification URLs", () => {
  assert.equal(isRedactedWebhookUrl(null), false);
  assert.equal(isRedactedWebhookUrl(undefined), false);
  assert.equal(isRedactedWebhookUrl(""), false);
  assert.equal(isRedactedWebhookUrl("https://hooks.example/secret-path"), false);
  assert.equal(isRedactedWebhookUrl("https://hooks.example/..."), true);
  assert.equal(isRedactedWebhookUrl("https://hooks.example:8443/..."), true);
  assert.equal(isRedactedWebhookUrl("..."), true);
});

test("extractRssNotificationBackup strips redacted webhook URLs", () => {
  const redacted = extractRssNotificationBackup({
    id: "notif-1",
    name: "My Webhook",
    kind: "webhook",
    enabled: true,
    url: "https://hooks.example/...",
    has_url: true,
    has_pushover_user_key: false,
    has_pushover_api_token: false,
    has_pushbullet_token: false,
  });
  assert.equal(redacted.url, null);

  const full = extractRssNotificationBackup({
    id: "notif-2",
    name: "Unredacted Webhook",
    kind: "webhook",
    enabled: true,
    url: "https://hooks.example/real-token",
    has_url: true,
    has_pushover_user_key: false,
    has_pushover_api_token: false,
    has_pushbullet_token: false,
  });
  assert.equal(full.url, "https://hooks.example/real-token");
});
