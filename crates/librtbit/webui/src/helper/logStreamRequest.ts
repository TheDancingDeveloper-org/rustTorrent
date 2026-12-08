// The request behind the server logs window. Kept free of browser globals so
// it runs under `node --test`; the authenticated fetch is injected.

export const SESSION_EXPIRED_TEXT = "session expired, please log in again";

export type LogStreamOpen =
  | { ok: true; response: Response }
  | {
      ok: false;
      error: {
        text: string;
        details?: { statusText: string; text: string };
      };
    };

/**
 * Opens the log stream with the bearer token (refresh and one retry on 401 are
 * done by `authedFetch`) and keeps the abort signal. A 401 that survives the
 * refresh means the session is over, reported as "session expired".
 */
export const openLogStream = async (
  authedFetch: (url: string, init: RequestInit) => Promise<Response>,
  url: string,
  signal: AbortSignal,
): Promise<LogStreamOpen> => {
  const response = await authedFetch(url, { signal });
  if (response.status === 401) {
    return { ok: false, error: { text: SESSION_EXPIRED_TEXT } };
  }
  if (!response.ok) {
    return {
      ok: false,
      error: {
        text: "error fetching logs",
        details: {
          statusText: response.statusText,
          text: await response.text(),
        },
      },
    };
  }
  return { ok: true, response };
};
