import React, { useContext, useEffect, useState } from "react";
import { Fieldset } from "../forms/Fieldset";
import { FormInput } from "../forms/FormInput";
import { FormCheckbox } from "../forms/FormCheckbox";
import { APIContext } from "../../context";
import { AltSpeedConfig, AltSpeedSchedule } from "../../api-types";
import { SettingRow } from "../forms/SettingRow";
import {
  settingInputClass,
  settingSelectClass,
} from "../forms/settingRowStyles";
import { settingLabel } from "./settingsRegistry";
import { formatBytes } from "../../helper/formatBytes";
import { loadViewPref, oneOf, saveViewPref } from "../../helper/viewPrefs";
import {
  SPEED_LIMIT_UNITS,
  SPEED_LIMIT_UNIT_KEY,
  SPEED_LIMIT_UNIT_LABELS,
  SpeedLimitUnit,
  bpsToDisplayValue,
  displayValueToBps,
  formatSpeedLimitHelp,
} from "../../helper/speedLimitUnit";

export interface RateLimitsTabProps {
  downloadBps: number | null | undefined;
  uploadBps: number | null | undefined;
  peerLimit: number | null | undefined;
  concurrentInitLimit: number | null | undefined;
  onDownloadBpsChange: (value: number | null) => void;
  onUploadBpsChange: (value: number | null) => void;
  onPeerLimitChange: (value: number | null) => void;
  onConcurrentInitLimitChange: (value: number | null) => void;
}

const DAY_LABELS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const DAY_BITS = [1, 2, 4, 8, 16, 32, 64];

const minutesToTimeStr = (minutes: number): string => {
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return `${h.toString().padStart(2, "0")}:${m.toString().padStart(2, "0")}`;
};

const timeStrToMinutes = (time: string): number => {
  const [h, m] = time.split(":").map(Number);
  return (h || 0) * 60 + (m || 0);
};

const SpeedLimitInput: React.FC<{
  setting: string;
  name: string;
  direction: string;
  unit: SpeedLimitUnit;
  bps: number | null | undefined;
  onBpsChange: (value: number | null) => void;
}> = ({ setting, name, direction, unit, bps, onBpsChange }) => {
  // The typed text is kept while editing: re-deriving it from bytes/s on every
  // keystroke would turn "10.0" into "10" and the next "5" into 105.
  const [draft, setDraft] = useState<string | null>(null);

  return (
    <FormInput
      setting={setting}
      name={name}
      inputType="number"
      step={unit === "mbps" ? "any" : "1"}
      min="0"
      value={draft ?? bpsToDisplayValue(bps, unit)}
      onChange={(e) => {
        setDraft(e.target.value);
        onBpsChange(displayValueToBps(e.target.valueAsNumber, unit));
      }}
      onBlur={() => setDraft(null)}
      help={formatSpeedLimitHelp(bps, direction, unit, formatBytes)}
    />
  );
};

export const RateLimitsTab: React.FC<RateLimitsTabProps> = ({
  downloadBps,
  uploadBps,
  peerLimit,
  concurrentInitLimit,
  onDownloadBpsChange,
  onUploadBpsChange,
  onPeerLimitChange,
  onConcurrentInitLimitChange,
}) => {
  const API = useContext(APIContext);

  const [speedUnit, setSpeedUnit] = useState<SpeedLimitUnit>(() =>
    loadViewPref(SPEED_LIMIT_UNIT_KEY, "bps", oneOf(SPEED_LIMIT_UNITS)),
  );
  const [altEnabled, setAltEnabled] = useState(false);
  const [altConfig, setAltConfig] = useState<AltSpeedConfig>({
    download_rate: null,
    upload_rate: null,
  });
  const [schedule, setSchedule] = useState<AltSpeedSchedule>({
    enabled: false,
    start_minutes: 0,
    end_minutes: 0,
    days: 0,
  });
  const [altLoaded, setAltLoaded] = useState(false);
  const [altError, setAltError] = useState<string | null>(null);

  useEffect(() => {
    API.getAltSpeed()
      .then((status) => {
        setAltEnabled(status.enabled);
        setAltConfig(status.config);
        if (status.schedule) {
          setSchedule(status.schedule);
        }
        setAltLoaded(true);
      })
      .catch(() => {
        // Server doesn't support alternative speed limits — hide the section
        // instead of offering a toggle that can't be saved.
        setAltLoaded(false);
      });
  }, [API]);

  const handleAltToggle = async (enabled: boolean) => {
    setAltEnabled(enabled);
    setAltError(null);
    try {
      await API.toggleAltSpeed(enabled);
    } catch {
      // revert on error and tell the user why the checkbox snapped back
      setAltEnabled(!enabled);
      setAltError("Could not update alternative speed limits on the server.");
    }
  };

  const handleAltConfigSave = async (config: AltSpeedConfig) => {
    setAltConfig(config);
    try {
      await API.setAltSpeedConfig(config);
    } catch {
      // silent
    }
  };

  const handleScheduleSave = async (sched: AltSpeedSchedule) => {
    setSchedule(sched);
    try {
      await API.setSpeedSchedule(sched);
    } catch {
      // silent
    }
  };

  return (
    <>
      <Fieldset label="Speed Limits">
        <SettingRow
          label={settingLabel("speed-limit-unit")}
          htmlFor="speed_limit_unit"
          setting="speed-limit-unit"
          description="Unit for entering download and upload rate limits. Saved in this browser."
        >
          <select
            id="speed_limit_unit"
            value={speedUnit}
            onChange={(e) => {
              const value = e.target.value as SpeedLimitUnit;
              setSpeedUnit(value);
              saveViewPref(SPEED_LIMIT_UNIT_KEY, value);
            }}
            className={settingSelectClass}
          >
            {SPEED_LIMIT_UNITS.map((unit) => (
              <option key={unit} value={unit}>
                {SPEED_LIMIT_UNIT_LABELS[unit]}
              </option>
            ))}
          </select>
        </SettingRow>
        <SpeedLimitInput
          setting="download-rate-limit"
          name="download_bps"
          direction="download"
          unit={speedUnit}
          bps={downloadBps}
          onBpsChange={onDownloadBpsChange}
        />
        <SpeedLimitInput
          setting="upload-rate-limit"
          name="upload_bps"
          direction="upload"
          unit={speedUnit}
          bps={uploadBps}
          onBpsChange={onUploadBpsChange}
        />
        <FormInput
          setting="peer-limit"
          name="peer_limit"
          inputType="number"
          value={peerLimit?.toString() ?? ""}
          onChange={(e) => {
            const val = e.target.valueAsNumber;
            onPeerLimitChange(isNaN(val) || val <= 0 ? null : val);
          }}
          help={`Maximum number of peers per torrent (current: ${peerLimit ?? "default"})`}
        />
        <FormInput
          setting="concurrent-init-limit"
          name="concurrent_init_limit"
          inputType="number"
          value={concurrentInitLimit?.toString() ?? ""}
          onChange={(e) => {
            const val = e.target.valueAsNumber;
            onConcurrentInitLimitChange(isNaN(val) || val <= 0 ? null : val);
          }}
          help={`Maximum number of torrents initializing concurrently (current: ${concurrentInitLimit ?? "default"})`}
        />
      </Fieldset>

      {altLoaded && (
        <Fieldset label="Alternative Speed Limits">
          <FormCheckbox
            checked={altEnabled}
            setting="alt-speed-enabled"
            name="alt_speed_enabled"
            help="When enabled, alternative speed limits override the normal limits above."
            onChange={() => handleAltToggle(!altEnabled)}
          />
          {altError && <p className="text-sm text-error mt-1">{altError}</p>}
          {altEnabled && (
            <div className="ml-6">
              <FormInput
                setting="alt-download-limit"
                name="alt_download_rate"
                inputType="number"
                value={
                  altConfig.download_rate != null
                    ? String(Math.round(altConfig.download_rate / 1024))
                    : ""
                }
                onChange={(e) => {
                  const val = e.target.valueAsNumber;
                  const newConfig = {
                    ...altConfig,
                    download_rate: isNaN(val) || val <= 0 ? null : val * 1024,
                  };
                  handleAltConfigSave(newConfig);
                }}
                help="Alternative download speed limit in KB/s (0 or empty = unlimited)"
              />
              <FormInput
                setting="alt-upload-limit"
                name="alt_upload_rate"
                inputType="number"
                value={
                  altConfig.upload_rate != null
                    ? String(Math.round(altConfig.upload_rate / 1024))
                    : ""
                }
                onChange={(e) => {
                  const val = e.target.valueAsNumber;
                  const newConfig = {
                    ...altConfig,
                    upload_rate: isNaN(val) || val <= 0 ? null : val * 1024,
                  };
                  handleAltConfigSave(newConfig);
                }}
                help="Alternative upload speed limit in KB/s (0 or empty = unlimited)"
              />
            </div>
          )}

          <div>
            <FormCheckbox
              checked={schedule.enabled}
              setting="speed-schedule"
              name="alt_schedule_enabled"
              help="Automatically enable alternative speed limits during scheduled times."
              onChange={() => {
                handleScheduleSave({
                  ...schedule,
                  enabled: !schedule.enabled,
                });
              }}
            />
            {schedule.enabled && (
              <div className="ml-6">
                <SettingRow label="Start time" htmlFor="schedule_start">
                  <input
                    type="time"
                    id="schedule_start"
                    className={settingInputClass}
                    value={minutesToTimeStr(schedule.start_minutes)}
                    onChange={(e) => {
                      handleScheduleSave({
                        ...schedule,
                        start_minutes: timeStrToMinutes(e.target.value),
                      });
                    }}
                  />
                </SettingRow>
                <SettingRow label="End time" htmlFor="schedule_end">
                  <input
                    type="time"
                    id="schedule_end"
                    className={settingInputClass}
                    value={minutesToTimeStr(schedule.end_minutes)}
                    onChange={(e) => {
                      handleScheduleSave({
                        ...schedule,
                        end_minutes: timeStrToMinutes(e.target.value),
                      });
                    }}
                  />
                </SettingRow>
                <SettingRow label="Days">
                  <div
                    role="group"
                    aria-label="Days"
                    className="flex gap-3 flex-wrap sm:justify-start"
                  >
                    {DAY_LABELS.map((day, i) => (
                      <label
                        key={day}
                        className="flex items-center gap-1 text-sm cursor-pointer"
                      >
                        <input
                          type="checkbox"
                          className="accent-primary focus-ring"
                          checked={(schedule.days & DAY_BITS[i]) !== 0}
                          onChange={() => {
                            handleScheduleSave({
                              ...schedule,
                              days: schedule.days ^ DAY_BITS[i],
                            });
                          }}
                        />
                        {day}
                      </label>
                    ))}
                  </div>
                </SettingRow>
              </div>
            )}
          </div>
        </Fieldset>
      )}
    </>
  );
};
