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
  RssFeedConfig,
  RssNotificationKind,
  RssNotificationTarget,
  RssRule,
  RssSeries,
  RssSettings,
  SeedLimitsConfig,
} from "../api-types";
import type { DoubleClickAction } from "./behaviourPrefs";
import type { SpeedLimitUnit } from "./speedLimitUnit";

const VALID_DOUBLE_CLICK_ACTIONS = ["details", "toggle", "none"] as const;
const VALID_SPEED_LIMIT_UNITS = ["bps", "mbps"] as const;
const VALID_NOTIFICATION_KINDS = ["webhook", "pushover", "pushbullet"] as const;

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

export interface RssRuleBackup {
  name: string;
  feed_names: string[];
  category?: string | null;
  priority: number;
  match_regex: string;
  enabled: boolean;
  track_episodes?: boolean;
}

export interface RssSeriesBackup {
  name: string;
  quality: string | null;
  release_group: string | null;
  feed_names: string[];
  category: string | null;
  destination_path?: string | null;
  enabled: boolean;
}

export interface RssNotificationBackup {
  name: string;
  kind: RssNotificationKind;
  enabled: boolean;
  url: string | null;
  include_show: boolean;
  include_episode: boolean;
  include_quality: boolean;
  include_release_group: boolean;
  include_title: boolean;
  include_feed: boolean;
  title_template: string | null;
  message_template: string | null;
  webhook_body_template: string | null;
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
  rss_feeds?: RssFeedConfig[];
  rss_rules?: RssRuleBackup[];
  rss_series?: RssSeriesBackup[];
  rss_notifications?: RssNotificationBackup[];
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

const assertSectionArray = (
  sections: Record<string, unknown>,
  key: keyof SettingsBackupSections,
): unknown[] | undefined => {
  if (!(key in sections) || sections[key] === undefined) return undefined;
  const val = sections[key];
  if (!Array.isArray(val)) {
    throw new Error(`Invalid "${key}" section: expected an array.`);
  }
  return val;
};

const isStringArray = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === "string");

const isOptionalStringOrNull = (value: unknown): boolean =>
  value === undefined || value === null || typeof value === "string";

export function extractRssRuleBackup(rule: RssRule): RssRuleBackup {
  return {
    name: rule.name,
    feed_names: [...rule.feed_names],
    category: rule.category ?? null,
    priority: rule.priority,
    match_regex: rule.match_regex,
    enabled: rule.enabled,
    ...(rule.track_episodes !== undefined
      ? { track_episodes: rule.track_episodes }
      : {}),
  };
}

export function extractRssSeriesBackup(series: RssSeries): RssSeriesBackup {
  return {
    name: series.name,
    quality: series.quality,
    release_group: series.release_group,
    feed_names: [...series.feed_names],
    category: series.category,
    destination_path: series.destination_path ?? null,
    enabled: series.enabled,
  };
}

export function extractRssNotificationBackup(
  target: RssNotificationTarget,
): RssNotificationBackup {
  return {
    name: target.name,
    kind: target.kind,
    enabled: target.enabled,
    url: target.url,
    include_show: target.include_show,
    include_episode: target.include_episode,
    include_quality: target.include_quality,
    include_release_group: target.include_release_group,
    include_title: target.include_title,
    include_feed: target.include_feed,
    title_template: target.title_template,
    message_template: target.message_template,
    webhook_body_template: target.webhook_body_template,
  };
}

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

  const rssFeeds = assertSectionArray(s, "rss_feeds");
  if (rssFeeds) {
    settings.rss_feeds = rssFeeds.map((entry, i) => {
      if (
        !isRecord(entry) ||
        typeof entry.name !== "string" ||
        typeof entry.url !== "string" ||
        typeof entry.poll_interval_secs !== "number" ||
        !Number.isFinite(entry.poll_interval_secs) ||
        typeof entry.enabled !== "boolean" ||
        typeof entry.auto_download !== "boolean" ||
        !isOptionalStringOrNull(entry.category) ||
        !isOptionalStringOrNull(entry.filter_regex)
      ) {
        throw new Error(`Invalid "rss_feeds[${i}]" entry.`);
      }
      return {
        name: entry.name,
        url: entry.url,
        poll_interval_secs: entry.poll_interval_secs,
        category: (entry.category as string | null | undefined) ?? null,
        filter_regex: (entry.filter_regex as string | null | undefined) ?? null,
        enabled: entry.enabled,
        auto_download: entry.auto_download,
      };
    });
  }

  const rssRules = assertSectionArray(s, "rss_rules");
  if (rssRules) {
    settings.rss_rules = rssRules.map((entry, i) => {
      if (
        !isRecord(entry) ||
        typeof entry.name !== "string" ||
        !isStringArray(entry.feed_names) ||
        typeof entry.priority !== "number" ||
        !Number.isFinite(entry.priority) ||
        typeof entry.match_regex !== "string" ||
        typeof entry.enabled !== "boolean" ||
        !isOptionalStringOrNull(entry.category) ||
        (entry.track_episodes !== undefined &&
          typeof entry.track_episodes !== "boolean")
      ) {
        throw new Error(`Invalid "rss_rules[${i}]" entry.`);
      }
      return {
        name: entry.name,
        feed_names: entry.feed_names,
        category: (entry.category as string | null | undefined) ?? null,
        priority: entry.priority,
        match_regex: entry.match_regex,
        enabled: entry.enabled,
        ...(entry.track_episodes !== undefined
          ? { track_episodes: entry.track_episodes }
          : {}),
      };
    });
  }

  const rssSeries = assertSectionArray(s, "rss_series");
  if (rssSeries) {
    settings.rss_series = rssSeries.map((entry, i) => {
      if (
        !isRecord(entry) ||
        typeof entry.name !== "string" ||
        !isOptionalStringOrNull(entry.quality) ||
        !isOptionalStringOrNull(entry.release_group) ||
        !isStringArray(entry.feed_names) ||
        !isOptionalStringOrNull(entry.category) ||
        !isOptionalStringOrNull(entry.destination_path) ||
        typeof entry.enabled !== "boolean"
      ) {
        throw new Error(`Invalid "rss_series[${i}]" entry.`);
      }
      return {
        name: entry.name,
        quality: (entry.quality as string | null | undefined) ?? null,
        release_group:
          (entry.release_group as string | null | undefined) ?? null,
        feed_names: entry.feed_names,
        category: (entry.category as string | null | undefined) ?? null,
        destination_path:
          (entry.destination_path as string | null | undefined) ?? null,
        enabled: entry.enabled,
      };
    });
  }

  const rssNotifications = assertSectionArray(s, "rss_notifications");
  if (rssNotifications) {
    settings.rss_notifications = rssNotifications.map((entry, i) => {
      if (
        !isRecord(entry) ||
        typeof entry.name !== "string" ||
        typeof entry.kind !== "string" ||
        !(VALID_NOTIFICATION_KINDS as readonly string[]).includes(entry.kind) ||
        typeof entry.enabled !== "boolean" ||
        !isOptionalStringOrNull(entry.url) ||
        typeof entry.include_show !== "boolean" ||
        typeof entry.include_episode !== "boolean" ||
        typeof entry.include_quality !== "boolean" ||
        typeof entry.include_release_group !== "boolean" ||
        typeof entry.include_title !== "boolean" ||
        typeof entry.include_feed !== "boolean" ||
        !isOptionalStringOrNull(entry.title_template) ||
        !isOptionalStringOrNull(entry.message_template) ||
        !isOptionalStringOrNull(entry.webhook_body_template)
      ) {
        throw new Error(`Invalid "rss_notifications[${i}]" entry.`);
      }
      return {
        name: entry.name,
        kind: entry.kind as RssNotificationKind,
        enabled: entry.enabled,
        url: (entry.url as string | null | undefined) ?? null,
        include_show: entry.include_show,
        include_episode: entry.include_episode,
        include_quality: entry.include_quality,
        include_release_group: entry.include_release_group,
        include_title: entry.include_title,
        include_feed: entry.include_feed,
        title_template:
          (entry.title_template as string | null | undefined) ?? null,
        message_template:
          (entry.message_template as string | null | undefined) ?? null,
        webhook_body_template:
          (entry.webhook_body_template as string | null | undefined) ?? null,
      };
    });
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

export type BackupSectionKey = keyof SettingsBackupSections;

export const BACKUP_SECTION_LABELS: Record<BackupSectionKey, string> = {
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
  rss_feeds: "RSS feeds",
  rss_rules: "RSS rules",
  rss_series: "RSS series",
  rss_notifications: "RSS notifications",
  ui: "UI preferences",
};

export const BACKUP_SECTION_KEYS = Object.keys(
  BACKUP_SECTION_LABELS,
) as BackupSectionKey[];

/** If no sections are selected, returns all sections. */
export function resolveSelectedBackupSections(
  selected: readonly BackupSectionKey[],
): BackupSectionKey[] {
  if (selected.length === 0) return [...BACKUP_SECTION_KEYS];
  const wanted = new Set(selected);
  return BACKUP_SECTION_KEYS.filter((key) => wanted.has(key));
}

/** Filters a backup settings object to the selected sections (or all if none selected). */
export function filterBackupSections(
  settings: SettingsBackupSections,
  selected: readonly BackupSectionKey[],
): SettingsBackupSections {
  const allowed = resolveSelectedBackupSections(selected);
  const filtered: SettingsBackupSections = {};
  for (const key of allowed) {
    if (settings[key] !== undefined) {
      (filtered as Record<BackupSectionKey, unknown>)[key] = settings[key];
    }
  }
  return filtered;
}

export function summarizeBackupSections(
  settings: SettingsBackupSections,
): string[] {
  return BACKUP_SECTION_KEYS.filter((key) => settings[key] !== undefined).map(
    (key) => BACKUP_SECTION_LABELS[key],
  );
}
