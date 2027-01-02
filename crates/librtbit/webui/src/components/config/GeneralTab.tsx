import React, { useContext, useState } from "react";
import { APIContext } from "../../context";
import { useStatsStore } from "../../stores/statsStore";
import { formatBytes } from "../../helper/formatBytes";
import { formatSecondsToTime } from "../../helper/formatSecondsToTime";
import { Fieldset } from "../forms/Fieldset";
import { InfoRow, SettingRow } from "../forms/SettingRow";
import { saveButtonClass } from "../forms/settingRowStyles";
import { settingLabel } from "./settingsRegistry";

export interface GeneralTabProps {
  version: string;
}

export const GeneralTab: React.FC<GeneralTabProps> = ({ version }) => {
  const API = useContext(APIContext);
  const stats = useStatsStore((state) => state.stats);
  const [copyingLog, setCopyingLog] = useState(false);
  const [logStatus, setLogStatus] = useState<string | null>(null);
  const [logError, setLogError] = useState<string | null>(null);

  const handleCopyScrubbedLog = async () => {
    setCopyingLog(true);
    setLogStatus(null);
    setLogError(null);
    try {
      const text = await API.getScrubbedLog();
      await navigator.clipboard.writeText(text);
      setLogStatus("Scrubbed log copied to clipboard.");
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setLogError(`Could not copy log: ${message}`);
    } finally {
      setCopyingLog(false);
    }
  };

  return (
    <div className="py-2">
      <Fieldset label="This session">
        <InfoRow label="Version" value={version} />
        <InfoRow
          label="Uptime"
          value={formatSecondsToTime(stats.uptime_seconds)}
        />
        <InfoRow
          label="Total Downloaded"
          value={formatBytes(stats.counters.fetched_bytes)}
        />
        <InfoRow
          label="Total Uploaded"
          value={formatBytes(stats.counters.uploaded_bytes)}
        />
        <InfoRow label="Live Peers" value={String(stats.peers.live)} />
        <InfoRow
          label="Download Speed"
          value={stats.download_speed.human_readable}
        />
        <InfoRow
          label="Upload Speed"
          value={stats.upload_speed.human_readable}
        />
      </Fieldset>

      <Fieldset label="Features">
        <InfoRow
          label="Web Seeds"
          value="Enabled"
          description={
            <>
              Web seed support is enabled by default. Use{" "}
              <code className="text-xs bg-surface px-1 py-0.5 rounded">
                --disable-webseeds
              </code>{" "}
              at startup to disable it.
            </>
          }
        />
      </Fieldset>

      <Fieldset label="Diagnostics">
        <SettingRow
          setting="copy-scrubbed-log"
          label={settingLabel("copy-scrubbed-log")}
          description="Copies the daemon log to the clipboard with passwords, tokens, passkeys, auth headers, and home usernames redacted."
        >
          <button
            type="button"
            onClick={handleCopyScrubbedLog}
            disabled={copyingLog}
            className={saveButtonClass}
          >
            {copyingLog ? "Copying…" : "Copy scrubbed log"}
          </button>
        </SettingRow>
        {logStatus && (
          <p role="status" className="text-sm text-secondary mt-2">
            {logStatus}
          </p>
        )}
        {logError && (
          <p role="alert" className="text-sm text-error mt-2">
            {logError}
          </p>
        )}
      </Fieldset>
    </div>
  );
};
