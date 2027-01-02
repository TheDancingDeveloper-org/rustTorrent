// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import {
  RELEASES_API_URL,
  RELEASES_PAGE_PREFIX,
  UPDATE_CHECK_TTL_MS,
  checkForUpdate,
  compareSemver,
  findNewerRelease,
  isCacheFresh,
  loadDismissedVersion,
  loadUpdateCheckCache,
  loadUpdateCheckEnabled,
  normalizeVersion,
  parseSemver,
  saveDismissedVersion,
  saveUpdateCheckCache,
  saveUpdateCheckEnabled,
} from "./updateCheck.ts";

function installStorage(entries = {}) {
  const map = new Map(Object.entries(entries));
  globalThis.localStorage = {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  };
  return map;
}

const releaseUrl = (tag) => `${RELEASES_PAGE_PREFIX}releases/tag/${tag}`;

test("normalizeVersion trims whitespace and leading v", () => {
  assert.equal(normalizeVersion("v0.2.0-beta.11"), "0.2.0-beta.11");
  assert.equal(normalizeVersion("  V1.2.3 "), "1.2.3");
  assert.equal(normalizeVersion("0.2.0"), "0.2.0");
});

test("parseSemver parses stable, prerelease, and build metadata", () => {
  assert.deepEqual(parseSemver("v1.2.3"), {
    major: 1,
    minor: 2,
    patch: 3,
    prerelease: [],
  });
  assert.deepEqual(parseSemver("0.2.0-beta.11"), {
    major: 0,
    minor: 2,
    patch: 0,
    prerelease: ["beta", 11],
  });
  assert.deepEqual(parseSemver("0.2.0-rc.1+abc123"), {
    major: 0,
    minor: 2,
    patch: 0,
    prerelease: ["rc", 1],
  });
  assert.equal(parseSemver(""), null);
  assert.equal(parseSemver("dev"), null);
  assert.equal(parseSemver("1.2"), null);
});

test("compareSemver follows semver precedence rules", () => {
  const cmp = (a, b) => compareSemver(parseSemver(a), parseSemver(b));
  assert.equal(cmp("0.2.0", "0.2.0"), 0);
  assert.equal(cmp("0.2.0-beta.9", "0.2.0-beta.11"), -1);
  assert.equal(cmp("0.2.0-beta.11", "0.2.0-rc.1"), -1);
  assert.equal(cmp("0.2.0-rc.1", "0.2.0"), -1);
  assert.equal(cmp("0.2.0", "0.2.0-beta.11"), 1);
  assert.equal(cmp("0.2.0", "0.2.1"), -1);
  assert.equal(cmp("0.2.0", "0.3.0"), -1);
  assert.equal(cmp("0.2.0", "1.0.0"), -1);
  assert.equal(cmp("1.0.0-1", "1.0.0-alpha"), -1);
});

test("findNewerRelease ignores drafts and untrusted URLs", () => {
  const releases = [
    { tag_name: "v0.3.0", html_url: releaseUrl("v0.3.0"), draft: true, prerelease: false },
    { tag_name: "v0.4.0", html_url: "https://example.com/v0.4.0", draft: false, prerelease: false },
    { tag_name: "v0.2.1", html_url: releaseUrl("v0.2.1"), draft: false, prerelease: false },
  ];
  assert.deepEqual(findNewerRelease("0.2.0", releases), {
    version: "0.2.1",
    url: releaseUrl("v0.2.1"),
    publishedPrerelease: false,
  });
});

test("findNewerRelease skips prereleases on stable channel, includes on prerelease channel", () => {
  const releases = [
    { tag_name: "v0.2.0-beta.12", html_url: releaseUrl("v0.2.0-beta.12"), draft: false, prerelease: true },
    { tag_name: "v0.2.0-beta.11", html_url: releaseUrl("v0.2.0-beta.11"), draft: false, prerelease: true },
  ];
  assert.equal(findNewerRelease("0.1.9", releases), null);
  assert.deepEqual(findNewerRelease("0.2.0-beta.11", releases), {
    version: "0.2.0-beta.12",
    url: releaseUrl("v0.2.0-beta.12"),
    publishedPrerelease: true,
  });
});

test("findNewerRelease picks the highest newer release regardless of order", () => {
  const releases = [
    { tag_name: "v0.2.0-beta.12", html_url: releaseUrl("v0.2.0-beta.12"), draft: false, prerelease: true },
    { tag_name: "v0.2.0", html_url: releaseUrl("v0.2.0"), draft: false, prerelease: false },
    { tag_name: "v0.2.0-rc.1", html_url: releaseUrl("v0.2.0-rc.1"), draft: false, prerelease: true },
  ];
  assert.deepEqual(findNewerRelease("0.2.0-beta.11", releases), {
    version: "0.2.0",
    url: releaseUrl("v0.2.0"),
    publishedPrerelease: false,
  });
});

test("isCacheFresh checks version match and TTL", () => {
  const now = 1_000_000;
  const cache = { checkedAt: now - 1000, checkedVersion: "0.2.0", latest: null };
  assert.equal(isCacheFresh(cache, "0.2.0", now, UPDATE_CHECK_TTL_MS), true);
  assert.equal(isCacheFresh(cache, "v0.2.0", now, UPDATE_CHECK_TTL_MS), true);
  assert.equal(isCacheFresh(cache, "0.2.1", now, UPDATE_CHECK_TTL_MS), false);
  assert.equal(isCacheFresh(cache, "0.2.0", now + UPDATE_CHECK_TTL_MS, UPDATE_CHECK_TTL_MS), false);
  assert.equal(isCacheFresh(cache, "0.2.0", now - 2000, UPDATE_CHECK_TTL_MS), false);
});

test("update check enabled defaults to false and persists boolean values", () => {
  installStorage();
  assert.equal(loadUpdateCheckEnabled(), false);

  saveUpdateCheckEnabled(true);
  assert.equal(loadUpdateCheckEnabled(), true);

  saveUpdateCheckEnabled(false);
  assert.equal(loadUpdateCheckEnabled(), false);

  // Invalid or non-boolean values fall back to disabled (opt-in).
  installStorage({ "rtbit.view.updateCheck.enabled": JSON.stringify("yes") });
  assert.equal(loadUpdateCheckEnabled(), false);
});

test("dismissed version and cache persist via localStorage", () => {
  installStorage();
  assert.equal(loadDismissedVersion(), null);
  saveDismissedVersion("v0.2.1");
  assert.equal(loadDismissedVersion(), "0.2.1");
  saveDismissedVersion(null);
  assert.equal(loadDismissedVersion(), null);

  const entry = {
    checkedAt: 12345,
    checkedVersion: "0.2.0",
    latest: { version: "0.2.1", url: releaseUrl("v0.2.1"), publishedPrerelease: false },
  };
  saveUpdateCheckCache(entry);
  assert.deepEqual(loadUpdateCheckCache(), entry);
});

test("checkForUpdate returns cached result without calling fetch when fresh", async () => {
  installStorage();
  const now = 10_000;
  const cached = {
    checkedAt: now - 500,
    checkedVersion: "0.2.0",
    latest: { version: "0.2.1", url: releaseUrl("v0.2.1"), publishedPrerelease: false },
  };
  saveUpdateCheckCache(cached);

  let called = false;
  const result = await checkForUpdate("0.2.0", {
    nowMs: now,
    fetchImpl: async () => {
      called = true;
      throw new Error("should not be called");
    },
  });
  assert.equal(called, false);
  assert.deepEqual(result, cached.latest);
});

test("checkForUpdate fetches, caches, and returns newer release", async () => {
  installStorage();
  let requestedUrl = "";
  const result = await checkForUpdate("0.2.0-beta.11", {
    nowMs: 50_000,
    fetchImpl: async (url) => {
      requestedUrl = String(url);
      return {
        ok: true,
        json: async () => [
          {
            tag_name: "v0.2.0-beta.12",
            html_url: releaseUrl("v0.2.0-beta.12"),
            draft: false,
            prerelease: true,
          },
        ],
      };
    },
  });

  assert.equal(requestedUrl, RELEASES_API_URL);
  assert.deepEqual(result, {
    version: "0.2.0-beta.12",
    url: releaseUrl("v0.2.0-beta.12"),
    publishedPrerelease: true,
  });
  assert.deepEqual(loadUpdateCheckCache(), {
    checkedAt: 50_000,
    checkedVersion: "0.2.0-beta.11",
    latest: result,
  });
});

test("checkForUpdate fails silently on HTTP error or network error", async () => {
  installStorage();
  const r1 = await checkForUpdate("0.2.0", {
    nowMs: 1,
    fetchImpl: async () => ({ ok: false, status: 403 }),
  });
  assert.equal(r1, null);
  assert.equal(loadUpdateCheckCache(), null);

  const r2 = await checkForUpdate("0.2.0", {
    nowMs: 1,
    fetchImpl: async () => {
      throw new Error("network down");
    },
  });
  assert.equal(r2, null);
  assert.equal(loadUpdateCheckCache(), null);
});
