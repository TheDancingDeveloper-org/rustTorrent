// The engine's top-level `uploaded_bytes` counts every run of a torrent. The
// live snapshot's counter restarts at zero after a restart or pause, so it must
// not be shown as the torrent's total.

interface UploadStats {
  uploaded_bytes?: number;
  total_bytes?: number;
}

/** All-time bytes uploaded for a torrent. */
export function uploadedTotal(stats: UploadStats | null | undefined): number {
  return stats?.uploaded_bytes ?? 0;
}

/** All-time upload over the torrent's size. */
export function uploadRatio(stats: UploadStats | null | undefined): number {
  const total = stats?.total_bytes ?? 0;
  return total > 0 ? uploadedTotal(stats) / total : 0;
}
