import React from "react";
import { useStatsStore } from "../../stores/statsStore";
import { useUIStore } from "../../stores/uiStore";
import { formatBytes } from "../../helper/formatBytes";
import { formatSecondsToTime } from "../../helper/formatSecondsToTime";
import { Fieldset } from "../forms/Fieldset";
import { FormCheckbox } from "../forms/FormCheckbox";
import { InfoRow } from "../forms/SettingRow";

export interface GeneralTabProps {
  version: string;
}

export const GeneralTab: React.FC<GeneralTabProps> = ({ version }) => {
  const stats = useStatsStore((state) => state.stats);
  const updateCheckEnabled = useUIStore((state) => state.updateCheckEnabled);
  const setUpdateCheckEnabled = useUIStore(
    (state) => state.setUpdateCheckEnabled,
  );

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

      <Fieldset label="Updates">
        <FormCheckbox
          checked={updateCheckEnabled}
          setting="update-check-enabled"
          name="update_check_enabled"
          help="Off by default. When enabled, this browser fetches release information directly from api.github.com (sending your IP address and User-Agent) at most every 6 hours. Saved in this browser."
          onChange={(e) => setUpdateCheckEnabled(e.target.checked)}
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
    </div>
  );
};
