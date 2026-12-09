// The bulk edit routes answer 200 with `{failures: [{id, error}]}` when some
// torrents could not be edited. Turn that into an error so callers' existing
// error handling shows which torrents failed and why.
export interface BulkEditFailure {
  id: number;
  error: string;
}

export function bulkEditFailureMessage(response: unknown): string | null {
  const failures = (response as { failures?: BulkEditFailure[] } | null)
    ?.failures;
  if (!Array.isArray(failures) || failures.length === 0) {
    return null;
  }
  const lines = failures.map((f) => `torrent ${f.id}: ${f.error}`);
  return `${failures.length} torrent(s) failed: ${lines.join("; ")}`;
}

export function throwOnBulkEditFailures(response: unknown): void {
  const message = bulkEditFailureMessage(response);
  if (message) {
    throw new Error(message);
  }
}
