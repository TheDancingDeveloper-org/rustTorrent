import React, { useContext, useRef, useState } from "react";
import { APIContext } from "../../context";
import { RssAPI } from "../../http-api";
import {
  loadDoubleClickAction,
  loadStartPaused,
  saveDoubleClickAction,
  saveStartPaused,
} from "../../helper/behaviourPrefs";
import {
  SPEED_LIMIT_UNIT_KEY,
  SPEED_LIMIT_UNITS,
} from "../../helper/speedLimitUnit";
import { loadViewPref, oneOf, saveViewPref } from "../../helper/viewPrefs";
import {
  BACKUP_SECTION_KEYS,
  BACKUP_SECTION_LABELS,
  backupFileName,
  extractRssNotificationBackup,
  extractRssRuleBackup,
  extractRssSeriesBackup,
  extractWritableNetworkSettings,
  filterBackupSections,
  isAuthenticatedProxyUrl,
  isRedactedWebhookUrl,
  parseSettingsBackup,
  serializeSettingsBackup,
  summarizeBackupSections,
  type BackupSectionKey,
  type SettingsBackupSections,
} from "../../helper/settingsBackup";
import { Fieldset } from "../forms/Fieldset";
import { SettingRow } from "../forms/SettingRow";
import { saveButtonClass } from "../forms/settingRowStyles";
import { settingLabel } from "./settingsRegistry";

export interface BackupTabProps {
  /** Called after an import succeeds so ConfigModal reloads shared tab state. */
  onImported?: () => void | Promise<void>;
}

const errorMessage = (err: unknown): string => {
  if (err instanceof Error && err.message) return err.message;
  if (
    typeof err === "object" &&
    err !== null &&
    "text" in err &&
    typeof (err as { text: unknown }).text === "string"
  ) {
    return (err as { text: string }).text;
  }
  return "Unknown error";
};

export const BackupTab: React.FC<BackupTabProps> = ({ onImported }) => {
  const API = useContext(APIContext);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [selectedSections, setSelectedSections] = useState<
    Set<BackupSectionKey>
  >(() => new Set());
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const toggleSection = (key: BackupSectionKey) => {
    setSelectedSections((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleExport = async () => {
    setExporting(true);
    setStatus(null);
    setError(null);
    try {
      const [
        limits,
        folders,
        downloads,
        altSpeed,
        seedLimits,
        network,
        proxy,
        ipFilter,
        advanced,
        rss,
        rssFeeds,
        rssRules,
        rssSeries,
        rssNotifications,
      ] = await Promise.all([
        API.getLimits(),
        API.getFolders(),
        API.getDownloadsConfig(),
        API.getAltSpeed(),
        API.getSeedLimits(),
        API.getNetworkConfig(),
        API.getProxy(),
        API.getIpFilter(),
        API.getAdvanced(),
        RssAPI.getSettings().catch(() => null),
        RssAPI.getFeeds().catch(() => null),
        RssAPI.getRules().catch(() => null),
        RssAPI.getSeries().catch(() => null),
        RssAPI.getNotifications().catch(() => null),
      ]);

      const settings: SettingsBackupSections = {
        limits,
        folders,
        downloads,
        alt_speed: {
          enabled: altSpeed.enabled,
          config: altSpeed.config,
          schedule: altSpeed.schedule,
        },
        seed_limits: seedLimits,
        network: extractWritableNetworkSettings(network),
        proxy,
        ip_filter: ipFilter,
        advanced,
        ui: {
          start_paused: loadStartPaused(),
          double_click_action: loadDoubleClickAction(),
          speed_limit_unit: loadViewPref(
            SPEED_LIMIT_UNIT_KEY,
            "bps",
            oneOf(SPEED_LIMIT_UNITS),
          ),
        },
      };
      if (rss) {
        settings.rss = {
          rss_history_limit: rss.rss_history_limit,
        };
      }
      if (rssFeeds) settings.rss_feeds = rssFeeds;
      if (rssRules) settings.rss_rules = rssRules.map(extractRssRuleBackup);
      if (rssSeries) settings.rss_series = rssSeries.map(extractRssSeriesBackup);
      if (rssNotifications) {
        settings.rss_notifications = rssNotifications.map(
          extractRssNotificationBackup,
        );
      }

      const selected = [...selectedSections];
      const filteredSettings = filterBackupSections(settings, selected);
      const json = serializeSettingsBackup(filteredSettings);
      const filename = backupFileName();
      const blob = new Blob([json], { type: "application/json" });
      const blobUrl = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = blobUrl;
      a.download = filename;
      a.click();
      URL.revokeObjectURL(blobUrl);

      const count = summarizeBackupSections(filteredSettings).length;
      setStatus(`Exported ${count} setting groups to ${filename}.`);
    } catch (err) {
      setError(`Could not export settings: ${errorMessage(err)}`);
    } finally {
      setExporting(false);
    }
  };

  const handleImportFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    // Reset input so selecting the same file again still triggers onChange.
    e.target.value = "";
    if (!file) return;

    setImporting(true);
    setStatus(null);
    setError(null);

    try {
      const text = await file.text();
      const backup = parseSettingsBackup(text);
      const settings = filterBackupSections(backup.settings, [
        ...selectedSections,
      ]);
      const sections = summarizeBackupSections(settings);
      if (sections.length === 0) {
        setStatus("No matching settings to import for the selected sections.");
        return;
      }

      const applied: string[] = [];
      const failed: string[] = [];
      const warnings: string[] = [];

      const applySection = async (label: string, fn: () => Promise<unknown>) => {
        try {
          await fn();
          applied.push(label);
        } catch {
          failed.push(label);
        }
      };

      if (settings.limits) {
        await applySection("Speed & queue limits", () =>
          API.setLimits(settings.limits!),
        );
      }
      if (settings.folders) {
        await applySection("Folders", () => API.setFolders(settings.folders!));
      }
      if (settings.downloads) {
        await applySection("Downloads", () =>
          API.setDownloadsConfig(settings.downloads!),
        );
      }
      if (settings.alt_speed) {
        const alt = settings.alt_speed;
        await applySection("Alternative speed limits", async () => {
          await API.setAltSpeedConfig(alt.config);
          await API.toggleAltSpeed(alt.enabled);
          if (alt.schedule) {
            await API.setSpeedSchedule(alt.schedule);
          }
        });
      }
      if (settings.seed_limits) {
        await applySection("Seed limits", () =>
          API.setSeedLimits(settings.seed_limits!),
        );
      }
      if (settings.network) {
        await applySection("Network", () =>
          API.setNetworkConfig(settings.network!),
        );
      }
      if (settings.proxy) {
        if (isAuthenticatedProxyUrl(settings.proxy.proxy_url)) {
          warnings.push(
            "Skipped proxy (authenticated proxy URL credentials are masked on export; re-enter them in Proxy & filters).",
          );
        } else {
          await applySection("Proxy", () => API.setProxy(settings.proxy!));
        }
      }
      if (settings.ip_filter) {
        await applySection("IP filter", () =>
          API.setIpFilter(settings.ip_filter!),
        );
      }
      if (settings.advanced) {
        await applySection("Advanced timeouts", () =>
          API.setAdvanced(settings.advanced!),
        );
      }
      if (settings.rss) {
        const rss = settings.rss;
        await applySection("RSS", () =>
          RssAPI.setSettings({
            rss_history_limit: rss.rss_history_limit,
          }),
        );
      }
      if (settings.rss_feeds) {
        const feeds = settings.rss_feeds;
        await applySection("RSS feeds", async () => {
          const existingNames = new Set(
            (await RssAPI.getFeeds()).map((f) => f.name),
          );
          for (const feed of feeds) {
            if (existingNames.has(feed.name)) {
              await RssAPI.updateFeed(feed.name, feed);
            } else {
              await RssAPI.addFeed(feed);
            }
          }
        });
      }
      if (settings.rss_rules) {
        const rules = settings.rss_rules;
        await applySection("RSS rules", async () => {
          const existingByName = new Map(
            (await RssAPI.getRules()).map((r) => [r.name, r.id]),
          );
          for (const rule of rules) {
            const existingId = existingByName.get(rule.name);
            if (existingId) {
              await RssAPI.updateRule(existingId, rule);
            } else {
              await RssAPI.addRule(rule);
            }
          }
        });
      }
      if (settings.rss_series) {
        const seriesList = settings.rss_series;
        await applySection("RSS series", async () => {
          const existingByName = new Map(
            (await RssAPI.getSeries()).map((s) => [s.name, s.id]),
          );
          for (const series of seriesList) {
            const payload = {
              name: series.name,
              quality: series.quality,
              release_group: series.release_group,
              feed_names: series.feed_names,
              category: series.category,
              destination_path: series.destination_path ?? null,
              enabled: series.enabled,
            };
            const existingId = existingByName.get(series.name);
            if (existingId) {
              await RssAPI.updateSeries(existingId, payload);
            } else {
              await RssAPI.addSeries(payload);
            }
          }
        });
      }
      if (settings.rss_notifications) {
        const notifications = settings.rss_notifications;
        await applySection("RSS notifications", async () => {
          const existingByName = new Map(
            (await RssAPI.getNotifications()).map((n) => [n.name, n.id]),
          );
          const skipped: string[] = [];
          const preservedUrls: string[] = [];
          for (const target of notifications) {
            const hasUsableUrl =
              !!target.url && !isRedactedWebhookUrl(target.url);
            const body = {
              name: target.name,
              kind: target.kind,
              enabled: target.enabled,
              ...(hasUsableUrl ? { url: target.url! } : {}),
            };
            const existingId = existingByName.get(target.name);
            if (existingId) {
              if (target.kind === "webhook" && !hasUsableUrl) {
                preservedUrls.push(target.name);
              }
              await RssAPI.updateNotification(existingId, body);
            } else if (
              target.kind === "pushover" ||
              target.kind === "pushbullet" ||
              !hasUsableUrl
            ) {
              skipped.push(target.name);
            } else {
              await RssAPI.addNotification(body);
            }
          }
          if (preservedUrls.length > 0) {
            warnings.push(
              `Kept existing webhook URL for redacted/missing entries (${preservedUrls.join(", ")}).`,
            );
          }
          if (skipped.length > 0) {
            warnings.push(
              `Skipped new notifications missing secrets/URL (${skipped.join(", ")}).`,
            );
          }
        });
      }
      if (settings.ui) {
        const ui = settings.ui;
        if (ui.start_paused !== undefined) saveStartPaused(ui.start_paused);
        if (ui.double_click_action !== undefined) {
          saveDoubleClickAction(ui.double_click_action);
        }
        if (ui.speed_limit_unit !== undefined) {
          saveViewPref(SPEED_LIMIT_UNIT_KEY, ui.speed_limit_unit);
        }
        applied.push("UI preferences");
      }

      if (onImported) {
        await onImported();
      }

      const warningSuffix = warnings.length > 0 ? ` ${warnings.join(" ")}` : "";
      if (failed.length === 0) {
        setStatus(
          `Imported ${applied.length} setting groups: ${applied.join(", ")}.${warningSuffix}`,
        );
      } else if (applied.length > 0) {
        setStatus(`Imported: ${applied.join(", ")}.${warningSuffix}`);
        setError(`Could not apply: ${failed.join(", ")}.`);
      } else {
        setError(`Could not apply: ${failed.join(", ")}.`);
      }
    } catch (err) {
      setError(`Could not import backup: ${errorMessage(err)}`);
    } finally {
      setImporting(false);
    }
  };

  return (
    <div className="py-2">
      <Fieldset label="JSON backup">
        <p className="text-sm text-secondary mb-2">
          Export your settings, RSS feeds, rules, series, and notifications to a
          JSON file or restore them from a backup. Passwords, API keys, auth
          tokens, and notification secrets are not exported, and authenticated
          proxy passwords are masked. Treat backup files as sensitive: RSS feed
          URLs (which can contain private tracker passkeys) are included
          verbatim when that section is exported. Webhook notification URLs are
          redacted by the server and are not exported, so existing webhook URLs
          are kept on update and must be re-entered for new targets.
        </p>

        <div className="border-t border-divider pt-2 pb-3">
          <div className="flex items-center justify-between gap-2 mb-1.5">
            <span className="text-sm font-medium text-text">
              Sections to include
            </span>
            <div className="flex items-center gap-2 text-xs text-secondary">
              <span>
                {selectedSections.size === 0
                  ? "All included (none checked)"
                  : `${selectedSections.size} selected`}
              </span>
              {selectedSections.size > 0 && (
                <button
                  type="button"
                  onClick={() => setSelectedSections(new Set())}
                  className="underline text-secondary hover:text-text cursor-pointer focus-ring rounded px-1"
                >
                  Clear
                </button>
              )}
            </div>
          </div>
          <div
            role="group"
            aria-label="Sections to include"
            className="grid grid-cols-2 sm:grid-cols-3 gap-x-4 gap-y-1.5"
          >
            {BACKUP_SECTION_KEYS.map((key) => (
              <label
                key={key}
                className="flex items-center gap-2 text-sm text-text cursor-pointer select-none"
              >
                <input
                  type="checkbox"
                  checked={selectedSections.has(key)}
                  onChange={() => toggleSection(key)}
                  className="h-4 w-4 rounded border-divider-strong bg-surface accent-primary focus-ring cursor-pointer"
                />
                <span>{BACKUP_SECTION_LABELS[key]}</span>
              </label>
            ))}
          </div>
        </div>

        <SettingRow
          setting="export-backup"
          label={settingLabel("export-backup")}
          description="Download selected engine settings and browser UI preferences as a JSON file. RSS feed URLs may include passkeys."
        >
          <button
            type="button"
            onClick={handleExport}
            disabled={exporting || importing}
            className={saveButtonClass}
          >
            {exporting ? "Exporting…" : "Export JSON"}
          </button>
        </SettingRow>

        <SettingRow
          setting="import-backup"
          label={settingLabel("import-backup")}
          description="Load a JSON backup file and apply all included setting groups immediately."
        >
          <input
            ref={fileInputRef}
            type="file"
            accept=".json,application/json"
            onChange={handleImportFile}
            aria-label="Choose JSON backup file"
            className="hidden"
          />
          <button
            type="button"
            onClick={() => fileInputRef.current?.click()}
            disabled={exporting || importing}
            className={saveButtonClass}
          >
            {importing ? "Importing…" : "Import JSON"}
          </button>
        </SettingRow>

        {status && (
          <p role="status" className="text-sm text-secondary mt-3">
            {status}
          </p>
        )}
        {error && (
          <p role="alert" className="text-sm text-error mt-2">
            {error}
          </p>
        )}
      </Fieldset>
    </div>
  );
};
