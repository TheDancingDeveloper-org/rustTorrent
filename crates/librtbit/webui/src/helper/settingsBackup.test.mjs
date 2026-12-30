// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import {
  SETTINGS_BACKUP_FORMAT,
  SETTINGS_BACKUP_VERSION,
  backupFileName,
  extractWritableNetworkSettings,
  parseSettingsBackup,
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
    rss: { rss_history_limit: 500, combine_duplicate_items: true },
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
    ui: { start_paused: false },
  });
  const parsed = parseSettingsBackup(json);
  assert.deepEqual(summarizeBackupSections(parsed.settings), [
    "Folders",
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
    () => parseSettingsBackup(wrap({ ui: { double_click_action: "explode" } })),
    /double_click_action/i,
  );
  assert.throws(
    () => parseSettingsBackup(wrap({ ui: { speed_limit_unit: "gbps" } })),
    /speed_limit_unit/i,
  );
});
