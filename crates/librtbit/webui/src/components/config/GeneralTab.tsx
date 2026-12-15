import React from "react";
import { useStatsStore } from "../../stores/statsStore";
import { formatBytes } from "../../helper/formatBytes";
import { formatSecondsToTime } from "../../helper/formatSecondsToTime";
import { Fieldset } from "../forms/Fieldset";
import { InfoRow } from "../forms/SettingRow";

export interface GeneralTabProps {
  version: string;
}

export const GeneralTab: React.FC<GeneralTabProps> = ({ version }) => {
  const stats = useStatsStore((state) => state.stats);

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
    </div>
  );
};
