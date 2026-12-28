import { TorrentStats } from "../api-types";
import { moveLabel } from "../helper/moveLabel";

/** The torrent's running storage move, or why the last one failed. */
export const MoveStatus: React.FC<{
  stats: TorrentStats | null | undefined;
  className?: string;
}> = ({ stats, className }) => {
  if (stats?.moving) {
    const text = `${moveLabel(stats.moving)} to ${stats.moving.destination}`;
    return (
      <div className={`text-primary ${className ?? ""}`} title={text}>
        {text}
      </div>
    );
  }
  if (stats?.move_error) {
    const text = `Move failed: ${stats.move_error}`;
    return (
      <div className={`text-error ${className ?? ""}`} title={text}>
        {text}
      </div>
    );
  }
  return null;
};
