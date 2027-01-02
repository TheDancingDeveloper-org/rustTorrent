// Checks GitHub releases for a newer rustTorrent version, caching the result
// and remembering dismissed versions in localStorage via viewPrefs.

import { isBoolean, isNumber, isStringOrNull, loadViewPref, saveViewPref } from "./viewPrefs.ts";

export const REPO_OWNER = "TheDancingDeveloper-org";
export const REPO_NAME = "rustTorrent";
export const RELEASES_API_URL = `https://api.github.com/repos/${REPO_OWNER}/${REPO_NAME}/releases?per_page=10`;
export const RELEASES_PAGE_PREFIX = `https://github.com/${REPO_OWNER}/${REPO_NAME}/`;
export const UPDATE_CHECK_TTL_MS = 6 * 60 * 60 * 1000; // 6 hours
export const UPDATE_CHECK_TIMEOUT_MS = 5000;

const ENABLED_KEY = "updateCheck.enabled";
const CACHE_KEY = "updateCheck.cache";
const DISMISSED_KEY = "updateCheck.dismissedVersion";

export interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: (number | string)[];
}

export interface GithubReleaseLike {
  tag_name?: unknown;
  html_url?: unknown;
  draft?: unknown;
  prerelease?: unknown;
}

export interface UpdateInfo {
  version: string;
  url: string;
  publishedPrerelease: boolean;
}

export interface UpdateCheckCache {
  checkedAt: number;
  checkedVersion: string;
  latest: UpdateInfo | null;
}

export function normalizeVersion(raw: string): string {
  return raw.trim().replace(/^v/i, "");
}

export function parseSemver(raw: string): ParsedSemver | null {
  const cleaned = normalizeVersion(raw);
  // Strip build metadata (+...) before parsing core and prerelease.
  const withoutBuild = cleaned.split("+")[0];
  const match = withoutBuild.match(/^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/);
  if (!match) return null;

  const major = Number(match[1]);
  const minor = Number(match[2]);
  const patch = Number(match[3]);
  if (!Number.isSafeInteger(major) || !Number.isSafeInteger(minor) || !Number.isSafeInteger(patch)) {
    return null;
  }

  const prerelease: (number | string)[] = match[4]
    ? match[4].split(".").map((part) => (/^\d+$/.test(part) ? Number(part) : part))
    : [];

  return { major, minor, patch, prerelease };
}

export function compareSemver(a: ParsedSemver, b: ParsedSemver): number {
  if (a.major !== b.major) return a.major < b.major ? -1 : 1;
  if (a.minor !== b.minor) return a.minor < b.minor ? -1 : 1;
  if (a.patch !== b.patch) return a.patch < b.patch ? -1 : 1;

  const aPre = a.prerelease;
  const bPre = b.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  // A normal release has higher precedence than a pre-release of the same version.
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const len = Math.min(aPre.length, bPre.length);
  for (let i = 0; i < len; i++) {
    const left = aPre[i];
    const right = bPre[i];
    if (left === right) continue;
    const leftNum = typeof left === "number";
    const rightNum = typeof right === "number";
    if (leftNum && rightNum) return left < right ? -1 : 1;
    // Numeric identifiers always have lower precedence than non-numeric identifiers.
    if (leftNum !== rightNum) return leftNum ? -1 : 1;
    return left < right ? -1 : 1;
  }

  if (aPre.length !== bPre.length) return aPre.length < bPre.length ? -1 : 1;
  return 0;
}

export function findNewerRelease(
  currentVersion: string,
  releases: unknown,
): UpdateInfo | null {
  const current = parseSemver(currentVersion);
  if (!current || !Array.isArray(releases)) return null;

  const allowPrerelease = current.prerelease.length > 0;
  let best: { parsed: ParsedSemver; info: UpdateInfo } | null = null;

  for (const item of releases) {
    if (!item || typeof item !== "object") continue;
    const release = item as GithubReleaseLike;
    if (release.draft === true) continue;
    const isPrerelease = release.prerelease === true;
    if (isPrerelease && !allowPrerelease) continue;

    if (typeof release.tag_name !== "string" || typeof release.html_url !== "string") {
      continue;
    }
    if (!release.html_url.startsWith(RELEASES_PAGE_PREFIX)) {
      continue;
    }

    const parsed = parseSemver(release.tag_name);
    if (!parsed) continue;
    if (compareSemver(parsed, current) <= 0) continue;

    if (!best || compareSemver(parsed, best.parsed) > 0) {
      best = {
        parsed,
        info: {
          version: normalizeVersion(release.tag_name),
          url: release.html_url,
          publishedPrerelease: isPrerelease,
        },
      };
    }
  }

  return best?.info ?? null;
}

function isUpdateInfo(value: unknown): value is UpdateInfo {
  if (!value || typeof value !== "object") return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v.version === "string" &&
    typeof v.url === "string" &&
    v.url.startsWith(RELEASES_PAGE_PREFIX) &&
    typeof v.publishedPrerelease === "boolean"
  );
}

function isCache(value: unknown): value is UpdateCheckCache | null {
  if (value === null) return true;
  if (typeof value !== "object") return false;
  const v = value as Record<string, unknown>;
  return (
    isNumber(v.checkedAt) &&
    typeof v.checkedVersion === "string" &&
    (v.latest === null || isUpdateInfo(v.latest))
  );
}

export function isCacheFresh(
  cache: UpdateCheckCache | null,
  currentVersion: string,
  nowMs: number = Date.now(),
  ttlMs: number = UPDATE_CHECK_TTL_MS,
): boolean {
  if (!cache) return false;
  if (cache.checkedVersion !== normalizeVersion(currentVersion)) return false;
  const age = nowMs - cache.checkedAt;
  return age >= 0 && age < ttlMs;
}

export const loadUpdateCheckEnabled = (): boolean =>
  loadViewPref(ENABLED_KEY, false, isBoolean);

export const saveUpdateCheckEnabled = (enabled: boolean): void =>
  saveViewPref(ENABLED_KEY, enabled);

export const loadUpdateCheckCache = (): UpdateCheckCache | null =>
  loadViewPref(CACHE_KEY, null, isCache);

export const saveUpdateCheckCache = (cache: UpdateCheckCache): void =>
  saveViewPref(CACHE_KEY, cache);

export const loadDismissedVersion = (): string | null =>
  loadViewPref(DISMISSED_KEY, null, isStringOrNull);

export const saveDismissedVersion = (version: string | null): void =>
  saveViewPref(DISMISSED_KEY, version ? normalizeVersion(version) : null);

export interface CheckForUpdateOptions {
  fetchImpl?: typeof fetch;
  nowMs?: number;
  ttlMs?: number;
  signal?: AbortSignal;
}

export async function checkForUpdate(
  currentVersion: string,
  options: CheckForUpdateOptions = {},
): Promise<UpdateInfo | null> {
  const normalizedCurrent = normalizeVersion(currentVersion);
  if (!parseSemver(normalizedCurrent)) return null;

  const nowMs = options.nowMs ?? Date.now();
  const ttlMs = options.ttlMs ?? UPDATE_CHECK_TTL_MS;

  const cached = loadUpdateCheckCache();
  if (isCacheFresh(cached, normalizedCurrent, nowMs, ttlMs)) {
    return cached!.latest;
  }

  const fetchImpl = options.fetchImpl ?? globalThis.fetch;
  if (typeof fetchImpl !== "function") return null;

  const controller = new AbortController();
  const onAbort = () => controller.abort();
  options.signal?.addEventListener("abort", onAbort, { once: true });
  const timer = setTimeout(() => controller.abort(), UPDATE_CHECK_TIMEOUT_MS);

  try {
    const response = await fetchImpl(RELEASES_API_URL, {
      headers: { Accept: "application/vnd.github+json" },
      signal: controller.signal,
    });
    if (!response.ok) return null;
    const data: unknown = await response.json();
    const latest = findNewerRelease(normalizedCurrent, data);
    saveUpdateCheckCache({
      checkedAt: nowMs,
      checkedVersion: normalizedCurrent,
      latest,
    });
    return latest;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
    options.signal?.removeEventListener("abort", onAbort);
  }
}
