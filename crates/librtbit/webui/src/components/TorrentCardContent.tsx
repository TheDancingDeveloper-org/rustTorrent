import { useRef } from "react";
import { GoClock, GoFile, GoPeople, GoArrowSwitch } from "react-icons/go";
import { BsArrowRepeat, BsThreeDotsVertical } from "react-icons/bs";
import { TorrentListItem, STATE_INITIALIZING } from "../api-types";
import { TorrentActions } from "./buttons/TorrentActions";
import { IconButton } from "./buttons/IconButton";
import { ProgressBar } from "./ProgressBar";
import { Speed } from "./Speed";
import { uploadedTotal } from "../helper/uploadTotals";
import { formatBytes } from "../helper/formatBytes";
import { getCompletionETA } from "../helper/getCompletionETA";
import { StatusIcon } from "./StatusIcon";
import { Button } from "./buttons/Button";
import { API } from "../http-api";
import { isMissingFilesError } from "../helper/missingFiles.js";
import { MoveStatus } from "./MoveStatus";

export const TorrentCardContent: React.FC<{
  torrent: TorrentListItem;
}> = ({ torrent }) => {
  const id = torrent.id;
  const moreRef = useRef<HTMLDivElement>(null);
  const statsResponse = torrent.stats ?? null;
  const state = statsResponse?.state ?? "";
  const error = statsResponse?.error ?? null;
  const missingFiles = isMissingFilesError(error);
  const totalBytes = statsResponse?.total_bytes ?? 1;
  const progressBytes = statsResponse?.progress_bytes ?? 0;
  const finished = statsResponse?.finished || false;
  const progressPercentage = error
    ? 100
    : totalBytes == 0
      ? 100
      : (progressBytes / totalBytes) * 100;

  const formatPeersString = () => {
    const peer_stats = statsResponse?.live?.snapshot.peer_stats;
    if (!peer_stats) {
      return "";
    }
    return `${peer_stats.live} / ${peer_stats.seen}`;
  };

  const totalUploadedBytes = uploadedTotal(statsResponse);
  const ratio = statsResponse?.ratio;
  const queuePosition = statsResponse?.queue_position;
  const isSequential = statsResponse?.sequential;

  const statusIcon = (className: string) => {
    return (
      <StatusIcon
        className={className}
        error={!!error}
        live={!!statsResponse?.live}
        finished={finished}
      />
    );
  };

  // Touch has no right-click, so "More actions" re-dispatches a contextmenu event at the
  // button's corner. The card list handles it exactly like a right-click, opening the same menu.
  const openMoreMenu = () => {
    const rect = moreRef.current?.getBoundingClientRect();
    if (!rect) return;
    moreRef.current?.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        cancelable: true,
        clientX: rect.left,
        clientY: rect.bottom,
      }),
    );
  };

  return (
    <div className="flex flex-col border p-1.5 sm:p-2 border-divider rounded-xl shadow-xs hover:drop-shadow-sm bg-surface-raised">
      <section className="flex flex-col lg:flex-row items-center gap-1.5 sm:gap-2">
        {/* Icon */}
        <div className="hidden md:block">{statusIcon("w-10 h-10")}</div>
        {/* Name, progress, stats */}
        <div className="w-full flex flex-col gap-1 sm:gap-2">
          <div className="flex items-center gap-1.5 sm:gap-2">
            <div className="md:hidden">
              {statusIcon("w-4 h-4 sm:w-5 sm:h-5")}
            </div>
            <div className="text-left text-sm sm:text-base lg:text-lg text-ellipsis break-all line-clamp-2 sm:line-clamp-none">
              {torrent.name}
            </div>
          </div>
          <MoveStatus
            stats={statsResponse}
            className="text-xs sm:text-sm break-all"
          />
          {error ? (
            <div className="text-error">
              <p>
                <strong>{missingFiles ? "Files missing:" : "Error:"}</strong>{" "}
                {error}
              </p>
              {missingFiles && (
                <div className="flex gap-2 mt-1">
                  <Button
                    size="sm"
                    onClick={() => {
                      const location = window.prompt("Set location to:");
                      if (location) void API.setLocation(id, location);
                    }}
                  >
                    Set location…
                  </Button>
                  <Button size="sm" onClick={() => void API.recheck(id)}>
                    Force recheck
                  </Button>
                </div>
              )}
            </div>
          ) : (
            <>
              <div>
                <ProgressBar
                  now={progressPercentage}
                  label={error}
                  variant={
                    state == STATE_INITIALIZING
                      ? "warn"
                      : finished
                        ? "success"
                        : "info"
                  }
                />
              </div>
              <div className="flex flex-wrap gap-x-3 gap-y-0.5 sm:gap-x-4 sm:gap-y-1 items-center text-nowrap text-xs sm:text-sm font-medium text-secondary">
                <div className="flex gap-1 sm:gap-2 items-center">
                  <GoPeople className="w-3 h-3 sm:w-4 sm:h-4" />{" "}
                  {formatPeersString().toString()}
                </div>
                <div className="flex gap-1 sm:gap-2 items-center">
                  <GoFile className="w-3 h-3 sm:w-4 sm:h-4" />
                  <div>
                    {formatBytes(progressBytes)}/{formatBytes(totalBytes)}
                  </div>
                </div>
                {statsResponse && (
                  <>
                    <div className="flex gap-1 sm:gap-2 items-center">
                      <GoClock className="w-3 h-3 sm:w-4 sm:h-4" />
                      {getCompletionETA(statsResponse)}
                    </div>
                    <div className="flex gap-1 sm:gap-2 items-center">
                      <Speed statsResponse={statsResponse} />
                    </div>
                    {(totalUploadedBytes > 0 || ratio != null) && (
                      <div className="flex gap-1 sm:gap-2 items-center">
                        <GoArrowSwitch className="w-3 h-3 sm:w-4 sm:h-4" />
                        <span>
                          {formatBytes(totalUploadedBytes)}
                          {ratio != null && (
                            <span className="text-tertiary">
                              {" "}
                              (ratio: {ratio.toFixed(2)})
                            </span>
                          )}
                        </span>
                      </div>
                    )}
                    {queuePosition != null && (
                      <span className="inline-flex items-center px-1.5 py-0.5 text-xs font-medium bg-surface border border-divider rounded">
                        Q: {queuePosition}
                      </span>
                    )}
                    {isSequential && (
                      <span
                        className="inline-flex items-center"
                        title="Sequential download"
                      >
                        <BsArrowRepeat className="w-3 h-3 sm:w-4 sm:h-4 text-primary" />
                      </span>
                    )}
                  </>
                )}
              </div>
            </>
          )}
        </div>
        {/* Actions */}
        {statsResponse && (
          <div className="flex items-center">
            <TorrentActions torrent={{ ...torrent, stats: statsResponse }} />
            <div ref={moreRef}>
              <IconButton label="More actions" onClick={openMoreMenu}>
                <BsThreeDotsVertical className="w-4 h-4" />
              </IconButton>
            </div>
          </div>
        )}
      </section>
    </div>
  );
};
