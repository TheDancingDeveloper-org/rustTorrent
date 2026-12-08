// The engine counts as unreachable when the request got no response, or the
// server answered 404 or 5xx. A 401 is an auth problem (handled by the session
// refresh and the login page), never an unreachable engine; other failures
// keep the normal error alert.
export const isEngineUnreachable = (e: {
  status?: number;
  text?: unknown;
}): boolean => {
  if (e.status === undefined) return e.text === "network error";
  if (e.status === 401) return false;
  return e.status === 404 || e.status >= 500;
};
