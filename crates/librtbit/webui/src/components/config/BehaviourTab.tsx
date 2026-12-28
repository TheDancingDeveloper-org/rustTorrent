import React, { useState } from "react";
import { Fieldset } from "../forms/Fieldset";
import { FormCheckbox } from "../forms/FormCheckbox";
import { QueueTab, QueueTabProps } from "./QueueTab";
import { SeedingTab } from "./SeedingTab";
import { settingLabel } from "./settingsRegistry";
import { SettingRow } from "../forms/SettingRow";
import { settingSelectClass } from "../forms/settingRowStyles";
import {
  DoubleClickAction,
  loadDoubleClickAction,
  loadStartPaused,
  saveDoubleClickAction,
  saveStartPaused,
} from "../../helper/behaviourPrefs";

const DOUBLE_CLICK_LABELS: Record<DoubleClickAction, string> = {
  details: "Open torrent details",
  toggle: "Start or pause the torrent",
  none: "Do nothing",
};

export const BehaviourTab: React.FC<QueueTabProps> = (queueProps) => {
  const [startPaused, setStartPaused] = useState(loadStartPaused);
  const [doubleClick, setDoubleClick] = useState(loadDoubleClickAction);

  return (
    <div className="py-2 xl:columns-2 xl:gap-8 [&>*]:break-inside-avoid">
      <QueueTab {...queueProps} />
      <SeedingTab />

      <Fieldset label="Adding Torrents">
        <FormCheckbox
          checked={startPaused}
          setting="add-start-paused"
          name="add_start_paused"
          help="New torrents are added paused. The add dialog can still override it per torrent. Saved in this browser."
          onChange={() => {
            setStartPaused(!startPaused);
            saveStartPaused(!startPaused);
          }}
        />
      </Fieldset>

      <Fieldset label="Torrent List">
        <SettingRow
          label={settingLabel("double-click-action")}
          htmlFor="double_click_action"
          setting="double-click-action"
          description="What double-clicking a row in the torrent list does. Saved in this browser."
        >
          <select
            id="double_click_action"
            value={doubleClick}
            onChange={(e) => {
              const value = e.target.value as DoubleClickAction;
              setDoubleClick(value);
              saveDoubleClickAction(value);
            }}
            className={settingSelectClass}
          >
            {(Object.keys(DOUBLE_CLICK_LABELS) as DoubleClickAction[]).map(
              (action) => (
                <option key={action} value={action}>
                  {DOUBLE_CLICK_LABELS[action]}
                </option>
              ),
            )}
          </select>
        </SettingRow>
      </Fieldset>
    </div>
  );
};
