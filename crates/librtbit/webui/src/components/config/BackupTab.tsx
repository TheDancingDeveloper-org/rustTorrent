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
  backupFileName,
  extractWritableNetworkSettings,
  parseSettingsBackup,
  serializeSettingsBackup,
  summarizeBackupSections,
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
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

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
          combine_duplicate_items: rss.combine_duplicate_items ?? false,
        };
      }

      const json = serializeSettingsBackup(settings);
      const filename = backupFileName();
      const blob = new Blob([json], { type: "application/json" });
      const blobUrl = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = blobUrl;
      a.download = filename;
      a.click();
      URL.revokeObjectURL(blobUrl);

      const count = summarizeBackupSections(settings).length;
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
      const { settings } = backup;
      const sections = summarizeBackupSections(settings);
      if (sections.length === 0) {
        setStatus("Backup file contains no settings to import.");
        return;
      }

      const applied: string[] = [];
      const failed: string[] = [];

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
        await applySection("Proxy", () => API.setProxy(settings.proxy!));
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
            combine_duplicate_items: rss.combine_duplicate_items ?? false,
          }),
        );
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

      if (failed.length === 0) {
        setStatus(`Imported ${applied.length} setting groups: ${applied.join(", ")}.`);
      } else if (applied.length > 0) {
        setStatus(`Imported: ${applied.join(", ")}.`);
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
          Export your settings to a JSON file or restore them from a previous
          backup. Passwords, API keys, and auth tokens are never included.
        </p>

        <SettingRow
          setting="export-backup"
          label={settingLabel("export-backup")}
          description="Download current engine settings and browser UI preferences as a JSON file."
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
