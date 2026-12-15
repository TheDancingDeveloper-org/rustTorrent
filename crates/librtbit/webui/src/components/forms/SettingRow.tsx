import React, { type ReactNode } from "react";
import { settingValueClass } from "./settingRowStyles";

export interface SettingRowProps {
  label: ReactNode;
  // Id of the control the label names
  htmlFor?: string;
  description?: ReactNode;
  // Shown beside the label, e.g. a restart-required badge
  badge?: ReactNode;
  // Registry id of the setting: marks the row for settings search
  setting?: string;
  // The control: an input, select, toggle or read-only value
  children: ReactNode;
  // Status or validation text shown under the control
  footer?: ReactNode;
  // "compact" keeps the control beside the label on narrow screens too
  // (toggles, short values); "wide" puts it under the label at every size
  // (text areas, folder pickers).
  control?: "default" | "compact" | "wide";
}

const columns = {
  default: "sm:grid-cols-[minmax(0,1fr)_minmax(12rem,18rem)]",
  compact: "grid-cols-[minmax(0,1fr)_auto]",
  wide: "",
};

// One setting per row: label and description on the left, the control
// aligned on the right.
export const SettingRow: React.FC<SettingRowProps> = ({
  label,
  htmlFor,
  description,
  badge,
  setting,
  children,
  footer,
  control = "default",
}) => {
  const LabelTag = htmlFor ? "label" : "span";
  return (
    <div
      data-setting-id={setting}
      className={`grid items-center gap-x-6 gap-y-2 py-3 border-t border-divider ${columns[control]}`}
    >
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
          <LabelTag htmlFor={htmlFor} className="font-medium text-text">
            {label}
          </LabelTag>
          {badge}
        </div>
        {description && (
          <div className="mt-0.5 text-sm text-secondary">{description}</div>
        )}
      </div>
      <div
        className={`flex min-w-0 flex-col gap-1 ${
          control === "wide" ? "" : "sm:items-end"
        } ${control === "compact" ? "items-end" : ""}`}
      >
        {children}
        {footer && (
          <div
            className={`text-xs ${control === "wide" ? "" : "sm:text-right"}`}
          >
            {footer}
          </div>
        )}
      </div>
    </div>
  );
};

// A read-only setting or statistic: label on the left, value on the right
export const InfoRow: React.FC<{
  label: string;
  value: ReactNode;
  description?: ReactNode;
}> = ({ label, value, description }) => (
  <SettingRow label={label} description={description} control="compact">
    <span className={`${settingValueClass} text-right break-all`}>{value}</span>
  </SettingRow>
);
