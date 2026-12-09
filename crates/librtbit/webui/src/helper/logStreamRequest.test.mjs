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
const { openLogStream, SESSION_EXPIRED_TEXT } = await import(
  "./logStreamRequest.ts"
);

const json = (status, body) =>
  new Response(JSON.stringify(body ?? {}), { status });

const holdSession = (accessToken) => {
  useAuthStore.setState({
    state: "loading",
    accessToken,
    refreshToken: "good-refresh",
    tokenExpiry: Date.now() + 3_600_000,
    sessionExpired: false,
  });
};

const makeEngine = ({ refreshOk = true } = {}) => {
  const calls = [];
  const fetchFn = async (url, init = {}) => {
    const auth = new Headers(init.headers).get("Authorization");
    calls.push({ url, auth, signal: init.signal });
    if (url.endsWith("/auth/refresh")) {
      return refreshOk
        ? json(200, {
            access_token: "fresh-access",
            refresh_token: "good-refresh",
            expires_in: 3600,
          })
        : json(401);
    }
    return auth === "Bearer fresh-access" ? json(200, {}) : json(401);
  };
  return { calls, fetchFn };
};

const sessionFor = (fetchFn) =>
  createSession({ store: useAuthStore, apiUrl: "", fetchFn });

test("log stream request carries the bearer token and the abort signal", async () => {
  holdSession("fresh-access");
  const { calls, fetchFn } = makeEngine();
  const controller = new AbortController();

  const result = await openLogStream(
    sessionFor(fetchFn).authedFetch,
    "/stream_logs",
    controller.signal,
  );

  assert.equal(result.ok, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].auth, "Bearer fresh-access");
  assert.equal(calls[0].signal, controller.signal);
});

test("log stream recovers from one 401 by refreshing and retrying", async () => {
  holdSession("stale-access");
  const { calls, fetchFn } = makeEngine();
  const controller = new AbortController();

  const result = await openLogStream(
    sessionFor(fetchFn).authedFetch,
    "/stream_logs",
    controller.signal,
  );

  assert.equal(result.ok, true);
  assert.deepEqual(
    calls.map((c) => c.url),
    ["/stream_logs", "/auth/refresh", "/stream_logs"],
  );
  assert.equal(calls[2].auth, "Bearer fresh-access");
  assert.equal(calls[2].signal, controller.signal);
});

test("log stream says session expired when the refresh fails", async () => {
  holdSession("stale-access");
  const { fetchFn } = makeEngine({ refreshOk: false });

  const result = await openLogStream(
    sessionFor(fetchFn).authedFetch,
    "/stream_logs",
    new AbortController().signal,
  );

  assert.equal(result.ok, false);
  assert.equal(result.error.text, SESSION_EXPIRED_TEXT);
  assert.match(result.error.text, /session expired/);
  assert.doesNotMatch(JSON.stringify(result.error), /Unauthorized/);
});
