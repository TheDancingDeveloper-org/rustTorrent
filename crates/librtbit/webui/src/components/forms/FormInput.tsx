import { ChangeEventHandler, ReactNode } from "react";
import { settingLabel } from "../config/settingsRegistry";
import { SettingRow } from "./SettingRow";
import { settingInputClass, useSettingRows } from "./settingRowStyles";

export const FormInput: React.FC<{
  value: string;
  // Registry id of the setting: supplies the label and marks the field for settings search
  setting?: string;
  label?: string;
  autoFocus?: boolean;
  name: string;
  inputType?: string;
  step?: string;
  min?: string;
  onKeyDown?: React.KeyboardEventHandler<HTMLInputElement>;
  placeholder?: string;
  help?: string;
  disabled?: boolean;
  onChange?: ChangeEventHandler<HTMLInputElement>;
  onBlur?: React.FocusEventHandler<HTMLInputElement>;
  // Validation or status text under the input (settings rows only)
  footer?: ReactNode;
}> = ({
  autoFocus,
  value,
  name,
  disabled,
  onChange,
  onBlur,
  onKeyDown,
  setting,
  label,
  help,
  inputType,
  step,
  min,
  placeholder,
  footer,
}) => {
  const rows = useSettingRows();
  const text = setting ? settingLabel(setting) : label;

  if (rows) {
    return (
      <SettingRow
        label={text}
        htmlFor={name}
        description={help}
        setting={setting}
        footer={footer}
      >
        <input
          autoFocus={autoFocus}
          type={inputType}
          step={step}
          min={min}
          className={settingInputClass}
          id={name}
          name={name}
          disabled={disabled}
          placeholder={placeholder}
          value={value}
          onKeyDown={onKeyDown}
          onChange={onChange}
          onBlur={onBlur}
        />
      </SettingRow>
    );
  }

  return (
    <div className="flex flex-col gap-2 mb-2" data-setting-id={setting}>
      <label htmlFor={name}>{text}</label>
      <input
        autoFocus={autoFocus}
        type={inputType}
        step={step}
        min={min}
        className="block border border-divider rounded bg-transparent py-1.5 pl-2 focus:ring-0 focus:border-primary sm:leading-6"
        id={name}
        name={name}
        disabled={disabled}
        placeholder={placeholder}
        value={value}
        onKeyDown={onKeyDown}
        onChange={onChange}
        onBlur={onBlur}
      />
      {help && <div className="text-sm text-secondary">{help}</div>}
      {footer}
    </div>
  );
};
