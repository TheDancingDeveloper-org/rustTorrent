import type {
  AdvancedConfig,
  AltSpeedConfig,
  AltSpeedSchedule,
  DownloadsConfig,
  FoldersConfig,
  IpFilterConfig,
  LimitsConfig,
  NetworkConfig,
  NetworkSettings,
  ProxyConfig,
  RssSettings,
  SeedLimitsConfig,
} from "../api-types";
import type { DoubleClickAction } from "./behaviourPrefs";
import type { SpeedLimitUnit } from "./speedLimitUnit";

const VALID_DOUBLE_CLICK_ACTIONS = ["details", "toggle", "none"] as const;
const VALID_SPEED_LIMIT_UNITS = ["bps", "mbps"] as const;

export const SETTINGS_BACKUP_FORMAT = "rusttorrent-settings" as const;
export const SETTINGS_BACKUP_VERSION = 1 as const;

export interface AltSpeedBackup {
  enabled: boolean;
  config: AltSpeedConfig;
  schedule: AltSpeedSchedule | null;
}

export interface UiPrefsBackup {
  start_paused?: boolean;
  double_click_action?: DoubleClickAction;
  speed_limit_unit?: SpeedLimitUnit;
}

export interface SettingsBackupSections {
  limits?: LimitsConfig;
  folders?: FoldersConfig;
  downloads?: DownloadsConfig;
  alt_speed?: AltSpeedBackup;
  seed_limits?: SeedLimitsConfig;
  network?: NetworkSettings;
  proxy?: ProxyConfig;
  ip_filter?: IpFilterConfig;
  advanced?: AdvancedConfig;
  rss?: RssSettings;
  ui?: UiPrefsBackup;
}

export interface SettingsBackupData {
  format: typeof SETTINGS_BACKUP_FORMAT;
  version: typeof SETTINGS_BACKUP_VERSION;
  exported_at: string;
  settings: SettingsBackupSections;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const assertSectionObject = (
  sections: Record<string, unknown>,
  key: keyof SettingsBackupSections,
): Record<string, unknown> | undefined => {
  if (!(key in sections) || sections[key] === undefined) return undefined;
  const val = sections[key];
  if (!isRecord(val)) {
    throw new Error(`Invalid "${key}" section: expected an object.`);
  }
  return val;
};

/** Extract only writable network fields so read-only runtime info is not exported. */
export function extractWritableNetworkSettings(
  config: NetworkConfig,
): NetworkSettings {
  const out: NetworkSettings = {
    listen_ip: config.listen_ip,
    listen_port: config.listen_port,
    dht_enabled: config.dht_enabled,
    lsd_enabled: config.lsd_enabled,
    upnp_port_forward: config.upnp_port_forward,
    encryption: config.encryption,
  };
  if (config.peer_transport !== undefined) {
    out.peer_transport = config.peer_transport;
  }
  if (config.mixed_mode !== undefined) {
    out.mixed_mode = config.mixed_mode;
  }
  if (config.disable_upload !== undefined) {
    out.disable_upload = config.disable_upload;
  }
  if (config.disable_trackers !== undefined) {
    out.disable_trackers = config.disable_trackers;
  }
  if (config.tracker_interval_secs !== undefined) {
    out.tracker_interval_secs = config.tracker_interval_secs;
  }
  if (config.upnp_server_enabled !== undefined) {
    out.upnp_server_enabled = config.upnp_server_enabled;
  }
  if (config.upnp_server_friendly_name !== undefined) {
    out.upnp_server_friendly_name = config.upnp_server_friendly_name;
  }
  return out;
}

export function serializeSettingsBackup(
  settings: SettingsBackupSections,
  now: Date = new Date(),
): string {
  const payload: SettingsBackupData = {
    format: SETTINGS_BACKUP_FORMAT,
    version: SETTINGS_BACKUP_VERSION,
    exported_at: now.toISOString(),
    settings,
  };
  return JSON.stringify(payload, null, 2);
}

export function backupFileName(now: Date = new Date()): string {
  return `rusttorrent-settings-${now.toISOString().slice(0, 10)}.json`;
}

export function parseSettingsBackup(raw: string): SettingsBackupData {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("File is not valid JSON.");
  }

  if (!isRecord(parsed)) {
    throw new Error("Backup file must contain a JSON object.");
  }
  if (parsed.format !== SETTINGS_BACKUP_FORMAT) {
    throw new Error(
      `Unsupported backup format. Expected "${SETTINGS_BACKUP_FORMAT}".`,
    );
  }
  if (parsed.version !== SETTINGS_BACKUP_VERSION) {
    throw new Error(
      `Unsupported backup version. Expected ${SETTINGS_BACKUP_VERSION}.`,
    );
  }
  if (!isRecord(parsed.settings)) {
    throw new Error('Backup file is missing a "settings" object.');
  }

  const s = parsed.settings;
  const settings: SettingsBackupSections = {};

  const limits = assertSectionObject(s, "limits");
  if (limits) settings.limits = limits as LimitsConfig;

  const folders = assertSectionObject(s, "folders");
  if (folders) {
    if (typeof folders.download_folder !== "string") {
      throw new Error(
        'Invalid "folders.download_folder": expected a string.',
      );
    }
    if (
      folders.completed_folder !== null &&
      folders.completed_folder !== undefined &&
      typeof folders.completed_folder !== "string"
    ) {
      throw new Error(
        'Invalid "folders.completed_folder": expected a string or null.',
      );
    }
    settings.folders = {
      download_folder: folders.download_folder,
      completed_folder: folders.completed_folder ?? null,
    };
  }

  const downloads = assertSectionObject(s, "downloads");
  if (downloads) {
    if (typeof downloads.incomplete_file_suffix !== "boolean") {
      throw new Error(
        'Invalid "downloads.incomplete_file_suffix": expected a boolean.',
      );
    }
    settings.downloads = {
      incomplete_file_suffix: downloads.incomplete_file_suffix,
    };
  }

  const altSpeed = assertSectionObject(s, "alt_speed");
  if (altSpeed) {
    if (typeof altSpeed.enabled !== "boolean" || !isRecord(altSpeed.config)) {
      throw new Error(
        'Invalid "alt_speed" section: expected boolean "enabled" and object "config".',
      );
    }
    settings.alt_speed = {
      enabled: altSpeed.enabled,
      config: altSpeed.config as unknown as AltSpeedConfig,
      schedule: isRecord(altSpeed.schedule)
        ? (altSpeed.schedule as unknown as AltSpeedSchedule)
        : null,
    };
  }

  const seedLimits = assertSectionObject(s, "seed_limits");
  if (seedLimits) settings.seed_limits = seedLimits as unknown as SeedLimitsConfig;

  const network = assertSectionObject(s, "network");
  if (network) settings.network = network as NetworkSettings;

  const proxy = assertSectionObject(s, "proxy");
  if (proxy) {
    if (proxy.proxy_url !== null && typeof proxy.proxy_url !== "string") {
      throw new Error('Invalid "proxy.proxy_url": expected a string or null.');
    }
    settings.proxy = { proxy_url: proxy.proxy_url };
  }

  const ipFilter = assertSectionObject(s, "ip_filter");
  if (ipFilter) {
    if (typeof ipFilter.filter !== "string") {
      throw new Error('Invalid "ip_filter.filter": expected a string.');
    }
    settings.ip_filter = { filter: ipFilter.filter };
  }

  const advanced = assertSectionObject(s, "advanced");
  if (advanced) settings.advanced = advanced as unknown as AdvancedConfig;

  const rss = assertSectionObject(s, "rss");
  if (rss) {
    if (
      typeof rss.rss_history_limit !== "number" ||
      !Number.isFinite(rss.rss_history_limit)
    ) {
      throw new Error(
        'Invalid "rss.rss_history_limit": expected a finite number.',
      );
    }
    if (
      rss.combine_duplicate_items !== undefined &&
      typeof rss.combine_duplicate_items !== "boolean"
    ) {
      throw new Error(
        'Invalid "rss.combine_duplicate_items": expected a boolean.',
      );
    }
    settings.rss = {
      rss_history_limit: rss.rss_history_limit,
      ...(rss.combine_duplicate_items !== undefined
        ? { combine_duplicate_items: rss.combine_duplicate_items }
        : {}),
    };
  }

  const ui = assertSectionObject(s, "ui");
  if (ui) {
    const cleanUi: UiPrefsBackup = {};
    if (ui.start_paused !== undefined) {
      if (typeof ui.start_paused !== "boolean") {
        throw new Error('Invalid "ui.start_paused": expected a boolean.');
      }
      cleanUi.start_paused = ui.start_paused;
    }
    if (ui.double_click_action !== undefined) {
      if (
        typeof ui.double_click_action !== "string" ||
        !(VALID_DOUBLE_CLICK_ACTIONS as readonly string[]).includes(
          ui.double_click_action,
        )
      ) {
        throw new Error(
          `Invalid "ui.double_click_action": expected one of ${VALID_DOUBLE_CLICK_ACTIONS.join(", ")}.`,
        );
      }
      cleanUi.double_click_action = ui.double_click_action as DoubleClickAction;
    }
    if (ui.speed_limit_unit !== undefined) {
      if (
        typeof ui.speed_limit_unit !== "string" ||
        !(VALID_SPEED_LIMIT_UNITS as readonly string[]).includes(
          ui.speed_limit_unit,
        )
      ) {
        throw new Error(
          `Invalid "ui.speed_limit_unit": expected one of ${VALID_SPEED_LIMIT_UNITS.join(", ")}.`,
        );
      }
      cleanUi.speed_limit_unit = ui.speed_limit_unit as SpeedLimitUnit;
    }
    settings.ui = cleanUi;
  }

  return {
    format: SETTINGS_BACKUP_FORMAT,
    version: SETTINGS_BACKUP_VERSION,
    exported_at:
      typeof parsed.exported_at === "string" ? parsed.exported_at : "",
    settings,
  };
}

const SECTION_LABELS: Record<keyof SettingsBackupSections, string> = {
  limits: "Speed & queue limits",
  folders: "Folders",
  downloads: "Downloads",
  alt_speed: "Alternative speed limits",
  seed_limits: "Seed limits",
  network: "Network",
  proxy: "Proxy",
  ip_filter: "IP filter",
  advanced: "Advanced timeouts",
  rss: "RSS",
  ui: "UI preferences",
};

export function summarizeBackupSections(
  settings: SettingsBackupSections,
): string[] {
  return (Object.keys(SECTION_LABELS) as (keyof SettingsBackupSections)[])
    .filter((key) => settings[key] !== undefined)
    .map((key) => SECTION_LABELS[key]);
}
