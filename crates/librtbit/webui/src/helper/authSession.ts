// Session handling for API requests: resolving an expired access token before
// a request goes out, and one silent refresh + retry after a 401.
//
// Kept free of browser globals so it runs under `node --test`; the store, the
// fetch function and the API base are injected.

export interface SessionStore {
  getState: () => {
    refreshToken: string | null;
    getAccessToken: () => string | null;
    setTokens: (access: string, refresh: string, expiresIn: number) => void;
    expireSession: () => void;
    clearTokens: () => void;
  };
}

export interface TokenPayload {
  access_token: string;
  refresh_token: string;
  expires_in: number;
}

export type RefreshOutcome =
  // New tokens are stored
  | "refreshed"
  // The server refused the refresh token (or none is held): the session is over
  | "rejected"
  // No answer from the server: the session may still be fine
  | "unreachable";

export const createSession = (deps: {
  store: SessionStore;
  apiUrl: string;
  fetchFn: typeof fetch;
}) => {
  const { store, apiUrl, fetchFn } = deps;
  let inFlight: Promise<RefreshOutcome> | null = null;

  // Logout bookkeeping. `logoutGeneration` increments when a logout begins, so
  // a refresh that started earlier can tell it must not store its result;
  // `loggingOut` stops a refresh from starting while a logout is under way.
  let logoutGeneration = 0;
  let loggingOut = false;

  // Best-effort revoke of a token a refresh obtained after logout began. Never
  // goes through authedFetch (that could refresh again) and never throws.
  const revokeQuietly = async (refreshToken: string): Promise<void> => {
    try {
      await fetchFn(apiUrl + "/auth/logout", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ refresh_token: refreshToken }),
      });
    } catch {
      // The local session is already gone; nothing more to do
    }
  };

  const doRefresh = async (): Promise<RefreshOutcome> => {
    if (loggingOut) return "rejected";
    const generation = logoutGeneration;
    const { refreshToken, setTokens, expireSession } = store.getState();
    if (!refreshToken) return "rejected";
    let response: Response;
    try {
      response = await fetchFn(apiUrl + "/auth/refresh", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ refresh_token: refreshToken }),
      });
    } catch {
      return "unreachable";
    }
    if (generation !== logoutGeneration) {
      // Logout began while this refresh was in flight. Don't store anything;
      // revoke the rotated token if the server issued one.
      try {
        const body = await response.json();
        if (response.ok && typeof body?.refresh_token === "string") {
          await revokeQuietly(body.refresh_token);
        }
      } catch {
        // unparseable: nothing to revoke
      }
      return "rejected";
    }
    if (!response.ok) {
      // 5xx is an engine problem, not a verdict on the refresh token
      if (response.status >= 500) return "unreachable";
      expireSession();
      return "rejected";
    }
    // A proxy can answer 200 with an HTML page; that is no verdict on the
    // refresh token, so treat an unparseable or malformed body as unreachable.
    let tokens: TokenPayload;
    try {
      const body = await response.json();
      if (
        !body ||
        typeof body.access_token !== "string" ||
        typeof body.refresh_token !== "string" ||
        typeof body.expires_in !== "number"
      ) {
        return "unreachable";
      }
      tokens = body;
    } catch {
      return "unreachable";
    }
    if (generation !== logoutGeneration) {
      // Logout began while the body was being read
      await revokeQuietly(tokens.refresh_token);
      return "rejected";
    }
    setTokens(tokens.access_token, tokens.refresh_token, tokens.expires_in);
    return "refreshed";
  };

  // Concurrent callers share one refresh: refresh tokens rotate, so a second
  // call with the old token would be refused and log the user out.
  const refresh = (): Promise<RefreshOutcome> => {
    if (!inFlight) {
      inFlight = doRefresh().finally(() => {
        inFlight = null;
      });
    }
    return inFlight;
  };

  // Resolves the session before the first data request. With a stored session
  // whose access token is expired or inside the 30 s margin, refreshes it
  // silently. Does nothing when no session is held (auth off, or logged out).
  const ensureFresh = async (): Promise<RefreshOutcome | "fresh" | "none"> => {
    const { refreshToken, getAccessToken } = store.getState();
    if (!refreshToken) return "none";
    if (getAccessToken() !== null) return "fresh";
    return refresh();
  };

  // fetch with the bearer token. A 401 triggers one refresh and one retry; the
  // returned response is then the retry's. If the refresh is refused the
  // session is expired and the 401 response is returned for the caller to map.
  const authedFetch = async (
    url: string,
    init: RequestInit,
  ): Promise<Response> => {
    const send = () => {
      const token = store.getState().getAccessToken();
      // `new Headers` accepts plain objects, Headers instances and tuple arrays
      const headers = new Headers(init.headers);
      if (token) headers.set("Authorization", `Bearer ${token}`);
      return fetchFn(url, { ...init, headers });
    };

    await ensureFresh();
    const response = await send();
    if (response.status !== 401) return response;

    const outcome = await refresh();
    if (outcome === "refreshed") {
      const retry = await send();
      if (retry.status !== 401) return retry;
      store.getState().expireSession();
      return retry;
    }
    if (outcome === "unreachable") {
      // Not a session verdict; surface as a network failure
      throw new TypeError("network error");
    }
    store.getState().expireSession();
    return response;
  };

  // Revokes the refresh token that is current when the request goes out. The
  // server's /auth/logout needs only that token (no access token), so this
  // never triggers a refresh, which would rotate the token and leave the new
  // one valid. A refresh already in flight is awaited first, so the token read
  // is the rotated one. Always clears the local session, even if the request
  // fails; a failure is rethrown afterwards for the caller to ignore.
  const logout = async (): Promise<void> => {
    if (inFlight) await inFlight.catch(() => undefined);
    // From here on a refresh may not log the user back in: one already
    // running discards its result, and none starts until logout is done.
    logoutGeneration++;
    loggingOut = true;
    const { refreshToken, clearTokens } = store.getState();
    try {
      if (refreshToken) {
        await fetchFn(apiUrl + "/auth/logout", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ refresh_token: refreshToken }),
        });
      }
    } finally {
      clearTokens();
      loggingOut = false;
    }
  };

  return { refresh, ensureFresh, authedFetch, logout };
};
