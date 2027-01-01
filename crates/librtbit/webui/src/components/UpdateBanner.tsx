import { BsArrowUpCircle, BsX } from "react-icons/bs";
import { UpdateInfo } from "../helper/updateCheck";

interface UpdateBannerProps {
  update: UpdateInfo;
  onDismiss: () => void;
}

export const UpdateBanner: React.FC<UpdateBannerProps> = ({
  update,
  onDismiss,
}) => (
  <div
    role="status"
    aria-live="polite"
    className="flex items-center gap-2 px-3 py-1.5 text-sm bg-primary/10 border-b border-primary/25 text-primary"
  >
    <BsArrowUpCircle className="w-4 h-4 shrink-0" aria-hidden />
    <p className="flex-1 min-w-0 truncate">
      A new version of rustTorrent is available:{" "}
      <span className="font-semibold">v{update.version}</span>
    </p>
    <a
      href={update.url}
      target="_blank"
      rel="noopener noreferrer"
      className="shrink-0 font-medium underline underline-offset-2 hover:opacity-80 focus-ring rounded"
    >
      View release
    </a>
    <button
      type="button"
      onClick={onDismiss}
      aria-label={`Dismiss update notification for v${update.version}`}
      title="Dismiss"
      className="p-0.5 shrink-0 text-primary/80 hover:text-primary cursor-pointer rounded focus-ring touch-target"
    >
      <BsX className="w-4 h-4" />
    </button>
  </div>
);
