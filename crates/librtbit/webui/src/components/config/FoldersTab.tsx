import React, { useState } from "react";
import { Fieldset } from "../forms/Fieldset";
import { BsFolder2Open } from "react-icons/bs";
import { DirectoryBrowser } from "../forms/DirectoryBrowser";
import { RestartNotes } from "./SettingNotes";
import { settingLabel } from "./settingsRegistry";
import { SettingRow } from "../forms/SettingRow";
import { settingInputClass } from "../forms/settingRowStyles";

export interface FoldersTabProps {
  downloadFolder: string;
  completedFolder: string;
  onDownloadFolderChange: (value: string) => void;
  onCompletedFolderChange: (value: string) => void;
}

// Folder input with browse button
const FolderInput: React.FC<{
  setting: string;
  name: string;
  value: string;
  help?: string;
  placeholder?: string;
  onChange: (value: string) => void;
}> = ({ setting, name, value, help, placeholder, onChange }) => {
  const [browserOpen, setBrowserOpen] = useState(false);

  return (
    <SettingRow
      label={settingLabel(setting)}
      htmlFor={name}
      description={help}
      setting={setting}
      control="wide"
    >
      <div className="flex gap-2">
        <input
          type="text"
          className={`${settingInputClass} flex-1 font-mono text-sm`}
          id={name}
          name={name}
          placeholder={placeholder}
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
        <button
          type="button"
          className="flex items-center gap-1 px-3 py-1.5 border border-divider rounded hover:bg-surface-raised text-secondary hover:text-text transition-colors cursor-pointer focus-ring"
          onClick={() => setBrowserOpen(!browserOpen)}
          title="Browse directories"
          aria-label="Browse directories"
        >
          <BsFolder2Open className="w-4 h-4" />
        </button>
      </div>
      <DirectoryBrowser
        isOpen={browserOpen}
        initialPath={value}
        onSelect={(path) => onChange(path)}
        onClose={() => setBrowserOpen(false)}
      />
    </SettingRow>
  );
};

export const FoldersTab: React.FC<FoldersTabProps> = ({
  downloadFolder,
  completedFolder,
  onDownloadFolderChange,
  onCompletedFolderChange,
}) => {
  return (
    <div className="py-2">
      <Fieldset label="Download Location">
        <FolderInput
          setting="download-folder"
          name="download_folder"
          value={downloadFolder}
          onChange={onDownloadFolderChange}
          help="New torrents will be saved to this folder by default"
          placeholder="/path/to/downloads"
        />
      </Fieldset>
      <Fieldset label="Move on Completion">
        <FolderInput
          setting="completed-folder"
          name="completed_folder"
          value={completedFolder}
          onChange={onCompletedFolderChange}
          help="Finished torrents will be moved here. Leave empty to disable"
          placeholder="/path/to/completed (optional)"
        />
      </Fieldset>
      <RestartNotes tab="folders" />
    </div>
  );
};
