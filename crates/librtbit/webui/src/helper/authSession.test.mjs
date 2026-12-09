// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

const backing = new Map();
globalThis.localStorage = {
  getItem: (key) => (backing.has(key) ? backing.get(key) : null),
  setItem: (key, value) => backing.set(key, String(value)),
  removeItem: (key) => backing.delete(key),
  clear: () => backing.clear(),
};
const { useAuthStore } = await import("../stores/authStore.ts");
const { createSession } = await import("./authSession.ts");
const { isEngineUnreachable } = await import("./engineReachability.ts");

const json = (status, body) =>
  new Response(JSON.stringify(body ?? {}), { status });

// A fake engine: /auth/refresh accepts only "good-refresh" and issues
// "fresh-access"; data routes accept only "fresh-access".
const makeEngine = ({ refreshOk = true } = {}) => {
  const calls = [];
  const fetchFn = async (url, init = {}) => {
    const headers = new Headers(init.headers);
    const auth = headers.get("Authorization");
    calls.push({ url, auth, headers });
    if (url.endsWith("/auth/refresh")) {
      return refreshOk
        ? json(200, {
            access_token: "fresh-access",
            refresh_token: "good-refresh",
            expires_in: 3600,
          })
        : json(401);
    }
    return auth === "Bearer fresh-access" ? json(200, { ok: true }) : json(401);
  };
  return { calls, fetchFn };
};

const holdExpiredSession = () => {
  useAuthStore.setState({
    state: "loading",
    accessToken: "stale-access",
    refreshToken: "good-refresh",
    tokenExpiry: Date.now() - 60_000,
    sessionExpired: false,
  });
};

const sessionFor = (fetchFn) =>
  createSession({ store: useAuthStore, apiUrl: "", fetchFn });

test("boot with an expired token refreshes before the first data request", async () => {
  holdExpiredSession();
  const { calls, fetchFn } = makeEngine();
  const session = sessionFor(fetchFn);

  assert.equal(await session.ensureFresh(), "refreshed");
  const response = await session.authedFetch("/torrents", {});

  // The data request never went out with a stale token, so there was no 401
  // for the shell to misreport as an unreachable engine.
  assert.equal(response.status, 200);
  assert.deepEqual(
    calls.map((c) => [c.url, c.auth]),
    [
      ["/auth/refresh", null],
      ["/torrents", "Bearer fresh-access"],
    ],
  );
  assert.equal(useAuthStore.getState().state, "authenticated");
});

test("a token inside the 30 s margin counts as expired", async () => {
  useAuthStore.setState({
    accessToken: "stale-access",
    refreshToken: "good-refresh",
    tokenExpiry: Date.now() + 10_000,
  });
  const { fetchFn } = makeEngine();
  assert.equal(await sessionFor(fetchFn).ensureFresh(), "refreshed");
});

test("a 401 on a data request refreshes and retries once", async () => {
  // Token looks valid locally but the server rejects it
  useAuthStore.setState({
    accessToken: "revoked-access",
    refreshToken: "good-refresh",
    tokenExpiry: Date.now() + 3_600_000,
    sessionExpired: false,
  });
  const { calls, fetchFn } = makeEngine();
  const response = await sessionFor(fetchFn).authedFetch("/torrents", {});

  assert.equal(response.status, 200);
  assert.deepEqual(
    calls.map((c) => [c.url, c.auth]),
    [
      ["/torrents", "Bearer revoked-access"],
      ["/auth/refresh", null],
      ["/torrents", "Bearer fresh-access"],
    ],
  );
});

test("a refused refresh expires the session and returns the 401", async () => {
  holdExpiredSession();
  const { fetchFn } = makeEngine({ refreshOk: false });
  const response = await sessionFor(fetchFn).authedFetch("/torrents", {});

  assert.equal(response.status, 401);
  assert.equal(useAuthStore.getState().state, "login_required");
  assert.equal(useAuthStore.getState().sessionExpired, true);
});

test("concurrent requests share one refresh", async () => {
  holdExpiredSession();
  const { calls, fetchFn } = makeEngine();
  const session = sessionFor(fetchFn);
  const responses = await Promise.all([
    session.authedFetch("/torrents", {}),
    session.authedFetch("/version", {}),
    session.authedFetch("/stats", {}),
  ]);

  assert.deepEqual(
    responses.map((r) => r.status),
    [200, 200, 200],
  );
  assert.equal(calls.filter((c) => c.url === "/auth/refresh").length, 1);
});

test("an unreachable engine during refresh keeps the session", async () => {
  holdExpiredSession();
  const fetchFn = async () => {
    throw new TypeError("fetch failed");
  };
  await assert.rejects(sessionFor(fetchFn).authedFetch("/torrents", {}));
  assert.equal(useAuthStore.getState().sessionExpired, false);
  assert.equal(useAuthStore.getState().refreshToken, "good-refresh");
});

test("no session held: no refresh is attempted", async () => {
  useAuthStore.setState({
    accessToken: null,
    refreshToken: null,
    tokenExpiry: null,
  });
  const { calls, fetchFn } = makeEngine();
  assert.equal(await sessionFor(fetchFn).ensureFresh(), "none");
  assert.equal(calls.length, 0);
});

test("a 401 is never classified as an unreachable engine", () => {
  assert.equal(isEngineUnreachable({ status: 401 }), false);
  assert.equal(
    isEngineUnreachable({ status: 401, text: "network error" }),
    false,
  );
  assert.equal(isEngineUnreachable({ text: "network error" }), true);
  assert.equal(isEngineUnreachable({ status: 503 }), true);
  assert.equal(isEngineUnreachable({ status: 404 }), true);
  assert.equal(isEngineUnreachable({ status: 400 }), false);
});

test("logout with an expired access token revokes the current refresh token without rotating it", async () => {
  holdExpiredSession();
  const bodies = [];
  const { calls, fetchFn } = makeEngine();
  const wrapped = async (url, init = {}) => {
    if (url.endsWith("/auth/logout")) {
      bodies.push(JSON.parse(init.body).refresh_token);
      return new Response(null, { status: 204 });
    }
    return fetchFn(url, init);
  };
  await sessionFor(wrapped).logout();
  assert.deepEqual(bodies, ["good-refresh"]);
  assert.equal(
    calls.some((c) => c.url.endsWith("/auth/refresh")),
    false,
  );
  assert.equal(useAuthStore.getState().refreshToken, null);
});

test("logout during an in-flight refresh sends the rotated token", async () => {
  holdExpiredSession();
  const bodies = [];
  const fetchFn = async (url, init = {}) => {
    if (url.endsWith("/auth/refresh")) {
      await new Promise((r) => setTimeout(r, 10));
      return json(200, {
        access_token: "a2",
        refresh_token: "rotated-refresh",
        expires_in: 3600,
      });
    }
    bodies.push(JSON.parse(init.body).refresh_token);
    return new Response(null, { status: 204 });
  };
  const session = sessionFor(fetchFn);
  const pending = session.refresh();
  await session.logout();
  await pending;
  assert.deepEqual(bodies, ["rotated-refresh"]);
  assert.equal(useAuthStore.getState().refreshToken, null);
});

test("logout clears the local session even when the request fails", async () => {
  holdExpiredSession();
  const fetchFn = async () => {
    throw new TypeError("fetch failed");
  };
  await assert.rejects(sessionFor(fetchFn).logout());
  assert.equal(useAuthStore.getState().refreshToken, null);
});

test("authedFetch keeps caller headers given as a Headers instance or tuple array", async () => {
  useAuthStore.setState({
    accessToken: "fresh-access",
    refreshToken: "good-refresh",
    tokenExpiry: Date.now() + 3_600_000,
    sessionExpired: false,
  });
  const { calls, fetchFn } = makeEngine();
  const session = sessionFor(fetchFn);

  await session.authedFetch("/a", {
    headers: new Headers({ "X-Test": "one" }),
  });
  await session.authedFetch("/b", { headers: [["X-Test", "two"]] });

  assert.equal(calls[0].headers.get("X-Test"), "one");
  assert.equal(calls[0].auth, "Bearer fresh-access");
  assert.equal(calls[1].headers.get("X-Test"), "two");
  assert.equal(calls[1].auth, "Bearer fresh-access");
});

test("a 200 refresh with a non-JSON body is unreachable, not a thrown error", async () => {
  holdExpiredSession();
  const fetchFn = async () =>
    new Response("<html>proxy</html>", { status: 200 });
  assert.equal(await sessionFor(fetchFn).refresh(), "unreachable");
  // The session is kept: no verdict was given on the refresh token
  assert.equal(useAuthStore.getState().refreshToken, "good-refresh");
});

test("a 200 refresh missing token fields is unreachable and stores nothing", async () => {
  holdExpiredSession();
  const fetchFn = async () => json(200, { access_token: "x" });
  assert.equal(await sessionFor(fetchFn).refresh(), "unreachable");
  assert.equal(useAuthStore.getState().accessToken, "stale-access");
});

// An engine whose /auth/refresh answers after `delay` ms with a rotated token
// and whose /auth/logout is recorded; `logoutDelay` holds the logout request.
const makeRotatingEngine = ({ delay = 10, logoutDelay = 0 } = {}) => {
  const refreshed = [];
  const revoked = [];
  let n = 0;
  const fetchFn = async (url, init = {}) => {
    if (url.endsWith("/auth/refresh")) {
      await new Promise((r) => setTimeout(r, delay));
      const refresh_token = `rotated-${++n}`;
      refreshed.push(refresh_token);
      return json(200, {
        access_token: `a${n}`,
        refresh_token,
        expires_in: 3600,
      });
    }
    if (url.endsWith("/auth/logout")) {
      revoked.push(JSON.parse(init.body).refresh_token);
      await new Promise((r) => setTimeout(r, logoutDelay));
      return new Response(null, { status: 204 });
    }
    return json(200, {});
  };
  return { refreshed, revoked, fetchFn };
};

test("a refresh triggered while logout is under way does not log the user back in", async () => {
  holdExpiredSession();
  const { refreshed, revoked, fetchFn } = makeRotatingEngine({
    logoutDelay: 20,
  });
  const session = sessionFor(fetchFn);

  const loggingOut = session.logout();
  // A poll's authedFetch reaches refresh() after logout read the token
  const outcome = await session.refresh();
  await loggingOut;

  assert.equal(outcome, "rejected");
  assert.deepEqual(refreshed, []);
  assert.deepEqual(revoked, ["good-refresh"]);
  assert.equal(useAuthStore.getState().refreshToken, null);
  assert.equal(useAuthStore.getState().accessToken, null);
});

test("a refresh that began just before logout discards its result and revokes the rotated token", async () => {
  holdExpiredSession();
  const { refreshed, revoked, fetchFn } = makeRotatingEngine();
  const session = sessionFor(fetchFn);

  // refresh 1 is in flight; logout awaits it. A caller waiting on refresh 1
  // starts refresh 2 in the gap before logout resumes and begins revoking.
  const first = session.refresh();
  let second;
  first.then(() => {
    second = session.refresh();
  });
  await session.logout();
  assert.equal(await second, "rejected");

  assert.deepEqual(refreshed, ["rotated-1", "rotated-2"]);
  // logout revoked rotated-1; the stray refresh's rotated-2 is revoked too
  assert.deepEqual(revoked.sort(), ["rotated-1", "rotated-2"]);
  assert.equal(useAuthStore.getState().refreshToken, null);
  assert.equal(useAuthStore.getState().accessToken, null);
});

test("after logout completes a new login can refresh again", async () => {
  holdExpiredSession();
  const { fetchFn } = makeRotatingEngine({ delay: 0 });
  const session = sessionFor(fetchFn);
  await session.logout();
  holdExpiredSession();
  assert.equal(await session.refresh(), "refreshed");
});
