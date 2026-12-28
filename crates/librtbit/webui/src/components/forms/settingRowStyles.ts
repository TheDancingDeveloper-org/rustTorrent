import { createContext, useContext } from "react";

// Set by the settings dialog: inside it, FormInput and FormCheckbox render as
// one SettingRow each instead of a stacked label, input and help text.
export const SettingRowsContext = createContext(false);
export const useSettingRows = () => useContext(SettingRowsContext);

// Shared control styles for settings rows
export const settingInputClass =
  "w-full px-2 py-1.5 bg-surface border border-divider-strong rounded text-text placeholder:text-tertiary focus-ring focus:border-primary";
export const settingSelectClass = settingInputClass;
// Read-only value in the control column
export const settingValueClass = "text-text font-medium tabular-nums";

// The save button settings sections share (primary fill, readable in both themes)
export const saveButtonClass =
  "px-3 py-1.5 text-sm font-medium rounded bg-primary-bg text-on-primary hover:bg-primary-bg-hover disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer transition-colors focus-ring";
