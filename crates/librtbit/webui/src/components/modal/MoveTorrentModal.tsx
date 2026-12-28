import { useContext, useState } from "react";
import { BsFolder2Open } from "react-icons/bs";
import { TorrentListItem } from "../../api-types";
import { APIContext } from "../../context";
import { ErrorWithLabel } from "../../rtbit-web";
import { useTorrentStore } from "../../stores/torrentStore";
import { Button } from "../buttons/Button";
import { ErrorComponent } from "../ErrorComponent";
import { DirectoryBrowser } from "../forms/DirectoryBrowser";
import { settingInputClass } from "../forms/settingRowStyles";
import { Spinner } from "../Spinner";
import { Modal } from "./Modal";
import { ModalBody } from "./ModalBody";
import { ModalFooter } from "./ModalFooter";

/** Mounted while open; `onHide` unmounts it. */
export const MoveTorrentModal: React.FC<{
  onHide: () => void;
  torrents: Pick<TorrentListItem, "id" | "name">[];
}> = ({ onHide, torrents }) => {
  const [folder, setFolder] = useState("");
  const [browserOpen, setBrowserOpen] = useState(false);
  const [error, setError] = useState<ErrorWithLabel | null>(null);
  const [moving, setMoving] = useState(false);

  const API = useContext(APIContext);
  const refreshTorrents = useTorrentStore((state) => state.refreshTorrents);

  const destination = folder.trim();
  const isBulk = torrents.length > 1;

  const move = async () => {
    if (!destination || moving) return;
    setMoving(true);
    setError(null);

    const errors: string[] = [];
    for (const torrent of torrents) {
      try {
        await API.setSavePath(torrent.id, destination);
      } catch (e) {
        const name = torrent.name || `id=${torrent.id}`;
        const reason = (e as { text?: unknown })?.text ?? e;
        errors.push(`${name}: ${reason}`);
      }
    }
    refreshTorrents();

    if (errors.length > 0) {
      setError({
        text: `Failed to move ${errors.length} torrent${errors.length > 1 ? "s" : ""}`,
        details: { text: errors.join("\n") },
      });
      setMoving(false);
    } else {
      onHide();
    }
  };

  return (
    <Modal
      isOpen
      onClose={onHide}
      title={isBulk ? `Move ${torrents.length} torrents` : "Move torrent"}
    >
      <ModalBody>
        <ul className="max-h-32 overflow-y-auto rounded-md bg-surface-sunken p-3 space-y-1 mb-3">
          {torrents.map((torrent) => (
            <li key={torrent.id} className="text-text truncate font-medium">
              {torrent.name || `Torrent #${torrent.id}`}
            </li>
          ))}
        </ul>

        <label htmlFor="move-destination" className="block text-text mb-1">
          Move to folder
        </label>
        <div className="flex gap-2">
          <input
            id="move-destination"
            type="text"
            className={`${settingInputClass} flex-1 font-mono text-sm`}
            placeholder="/path/to/folder"
            value={folder}
            onChange={(e) => setFolder(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void move();
            }}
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
          initialPath={folder}
          onSelect={setFolder}
          onClose={() => setBrowserOpen(false)}
        />
        <p className="text-sm text-secondary mt-2 mb-3">
          A torrent with several files keeps its own folder inside this one. An
          unfinished torrent with a separate download folder moves here when it
          completes. Automatic management is turned off for moved torrents.
        </p>

        {error && <ErrorComponent error={error} />}
      </ModalBody>

      <ModalFooter>
        {moving && <Spinner />}
        <Button variant="cancel" onClick={onHide}>
          Cancel
        </Button>
        <Button
          variant="primary"
          onClick={move}
          disabled={!destination || moving}
        >
          Move
        </Button>
      </ModalFooter>
    </Modal>
  );
};
