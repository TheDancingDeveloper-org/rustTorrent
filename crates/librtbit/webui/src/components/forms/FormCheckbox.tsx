import { ChangeEventHandler } from "react";
import { settingLabel } from "../config/settingsRegistry";
import { SettingRow } from "./SettingRow";
import { useSettingRows } from "./settingRowStyles";

export const FormCheckbox: React.FC<{
  checked: boolean;
  // Registry id of the setting: supplies the label and marks the field for settings search
  setting?: string;
  label?: string;
  name: string;
  help?: string;
  disabled?: boolean;
  inputType?: "checkbox" | "switch";
  onChange?: ChangeEventHandler<HTMLInputElement>;
  children?: React.ReactNode;
  classNames?: string;
  labelLink?: string | null;
  onLabelLinkClick?: React.MouseEventHandler<HTMLAnchorElement>;
}> = ({
  checked,
  name,
  disabled,
  onChange,
  setting,
  label,
  help,
  inputType,
  children,
  labelLink,
  onLabelLinkClick,
}) => {
  const rows = useSettingRows();
  const text = setting ? settingLabel(setting) : label;

  const input = (
    <input
      type={inputType || "checkbox"}
      className={
        rows
          ? "block size-4 accent-primary cursor-pointer focus-ring"
          : "block mt-1"
      }
      id={name}
      name={name}
      disabled={disabled}
      checked={checked}
      onChange={onChange}
    />
  );

  if (rows) {
    return (
      <SettingRow
        label={text}
        htmlFor={name}
        description={help}
        setting={setting}
        control="compact"
      >
        {input}
        {children}
      </SettingRow>
    );
  }

  return (
    <div className={`flex gap-3 items-start`} data-setting-id={setting}>
      <div className="flex">{input}</div>
      <div className="flex flex-col gap-1">
        {labelLink ? (
          <a
            href={labelLink}
            target="_blank"
            rel="noopener"
            onClick={onLabelLinkClick}
            className="text-primary hover:underline"
          >
            {text}
          </a>
        ) : (
          <label htmlFor={name}>{text}</label>
        )}

        {help && <div className="text-sm text-secondary mb-3">{help}</div>}
      </div>
      {children}
    </div>
  );
};
