import React, { useCallback, useContext, useEffect, useState } from "react";
import { BsFolderFill } from "react-icons/bs";
import { GoArrowUp } from "react-icons/go";
import { BrowseResponse } from "../../api-types";
import { APIContext } from "../../context";
import { Spinner } from "../Spinner";

/** Inline picker for a folder on the server. */
export const DirectoryBrowser: React.FC<{
  isOpen: boolean;
  initialPath: string;
  onSelect: (path: string) => void;
  onClose: () => void;
}> = ({ isOpen, initialPath, onSelect, onClose }) => {
  const API = useContext(APIContext);
  const [browseData, setBrowseData] = useState<BrowseResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadDirectory = useCallback(
    (path?: string) => {
      setLoading(true);
      setError(null);
      API.browseDirectory(path)
        .then((data) => {
          setBrowseData(data);
        })
        .catch((e) => {
          setError(e?.text || "Failed to browse directory");
        })
        .finally(() => setLoading(false));
    },
    [API],
  );

  useEffect(() => {
    if (isOpen) {
      loadDirectory(initialPath || undefined);
    }
  }, [isOpen, initialPath, loadDirectory]);

  if (!isOpen) return null;

  const dirEntries = browseData?.entries.filter((e) => e.is_dir) ?? [];

  return (
    <div className="border border-divider rounded bg-surface mt-1 overflow-hidden">
      {/* Header with current path and actions */}
      <div className="flex items-center gap-2 px-3 py-2 bg-surface border-b border-divider">
        <span className="text-xs text-secondary truncate flex-1 font-mono">
          {browseData?.current ?? "Loading..."}
        </span>
        <button
          type="button"
          className="text-xs px-2 py-1 rounded bg-primary-bg text-on-primary hover:bg-primary-bg-hover cursor-pointer focus-ring"
          onClick={() => {
            if (browseData) {
              onSelect(browseData.current);
              onClose();
            }
          }}
          disabled={!browseData}
        >
          Select
        </button>
        <button
          type="button"
          className="text-xs px-2 py-1 rounded bg-surface-raised text-secondary hover:text-text border border-divider cursor-pointer"
          onClick={onClose}
        >
          Cancel
        </button>
      </div>

      {/* Directory listing */}
      <div className="max-h-48 overflow-y-auto">
        {loading && (
          <div className="flex justify-center p-3">
            <Spinner />
          </div>
        )}

        {error && (
          <div className="p-3 text-sm text-error" role="alert">
            {error}
          </div>
        )}

        {!loading && !error && browseData && (
          <div className="divide-y divide-divider/50">
            {/* Parent directory */}
            {browseData.parent && (
              <button
                type="button"
                className="flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left hover:bg-surface-raised cursor-pointer"
                onClick={() => loadDirectory(browseData.parent!)}
              >
                <GoArrowUp className="w-4 h-4 text-secondary flex-shrink-0" />
                <span className="text-secondary">..</span>
              </button>
            )}
            {/* Directories */}
            {dirEntries.map((entry) => (
              <button
                key={entry.path}
                type="button"
                className="flex items-center gap-2 w-full px-3 py-1.5 text-sm text-left hover:bg-surface-raised cursor-pointer"
                onClick={() => loadDirectory(entry.path)}
              >
                <BsFolderFill className="w-4 h-4 text-warning flex-shrink-0" />
                <span className="truncate">{entry.name}</span>
              </button>
            ))}
            {dirEntries.length === 0 && !browseData.parent && (
              <div className="px-3 py-2 text-sm text-secondary">
                No subdirectories
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
};
