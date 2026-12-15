// Polls `GET /torrents/{id}/logs` for the per-torrent Logs tab. Kept free of
// browser globals so it runs under `node --test`; the fetch is injected.

export interface PolledLogLine {
  id: number;
}

export interface TorrentLogPollOptions<T extends PolledLogLine> {
  /** Fetch lines newer than `lastKnownId` (all retained ones when undefined). */
  fetchLines: (lastKnownId: number | undefined) => Promise<T[]>;
  /** New lines, oldest first. */
  onLines: (lines: T[]) => void;
  onError: (error: unknown) => void;
  intervalMs?: number;
  /** Injectable for tests. */
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

/**
 * Fetch the retained lines, then keep asking for newer ones every
 * `intervalMs`. Errors are reported and polling carries on. Returns a cancel
 * function.
 */
export const pollTorrentLogs = <T extends PolledLogLine>(
  opts: TorrentLogPollOptions<T>,
): (() => void) => {
  const setTimer =
    opts.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    opts.clearTimer ??
    ((h: unknown) => clearTimeout(h as ReturnType<typeof setTimeout>));
  const intervalMs = opts.intervalMs ?? 2000;

  let lastKnownId: number | undefined = undefined;
  let canceled = false;
  let timer: unknown = null;

  const tick = async () => {
    try {
      const lines = await opts.fetchLines(lastKnownId);
      if (canceled) return;
      if (lines.length > 0) {
        lastKnownId = lines[lines.length - 1].id;
        opts.onLines(lines);
      }
    } catch (e) {
      if (canceled) return;
      opts.onError(e);
    }
    if (!canceled) {
      timer = setTimer(tick, intervalMs);
    }
  };
  void tick();

  return () => {
    canceled = true;
    if (timer !== null) clearTimer(timer);
  };
};
