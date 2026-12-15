import React from "react";
import {
  restartRequiredSettings,
  type SettingsTabId,
} from "./settingsRegistry";
import { StatusBadge } from "../StatusBadge";
import { SettingRow } from "../forms/SettingRow";

export const RestartRequiredBadge: React.FC = () => (
  <StatusBadge tone="warning">Restart required</StatusBadge>
);

// Read-only notes for the settings on a tab that only take effect at startup.
// Rendered from the registry, so the marker and the tab cannot drift apart.
export const RestartNotes: React.FC<{ tab: SettingsTabId }> = ({ tab }) => {
  const settings = restartRequiredSettings(tab);
  if (settings.length === 0) return null;
  return (
    <section aria-label="Settings that need a restart" className="mt-6">
      <h3 className="text-xs font-semibold uppercase tracking-wide text-tertiary mb-1">
        Set at startup
      </h3>
      {settings.map((setting) => (
        <SettingRow
          key={setting.id}
          label={setting.label}
          description={setting.description}
          control="compact"
        >
          <RestartRequiredBadge />
        </SettingRow>
      ))}
    </section>
  );
};
