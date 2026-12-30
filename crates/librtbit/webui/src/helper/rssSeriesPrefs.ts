export interface RssSeriesDefaults {
  quality: string;
  releaseGroup: string;
  destinationPath: string;
}

export const RSS_SERIES_DEFAULTS_KEY = "rtbit.rss.seriesDefaults";

const EMPTY_DEFAULTS: RssSeriesDefaults = {
  quality: "",
  releaseGroup: "",
  destinationPath: "",
};

interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function getStorage(storage?: StorageLike | null): StorageLike | null {
  if (storage !== undefined) return storage;
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

export function loadSeriesDefaults(
  storage?: StorageLike | null,
): RssSeriesDefaults {
  const store = getStorage(storage);
  if (!store) return { ...EMPTY_DEFAULTS };
  try {
    const raw = store.getItem(RSS_SERIES_DEFAULTS_KEY);
    if (!raw) return { ...EMPTY_DEFAULTS };
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return { ...EMPTY_DEFAULTS };
    return {
      quality: typeof parsed.quality === "string" ? parsed.quality : "",
      releaseGroup:
        typeof parsed.releaseGroup === "string" ? parsed.releaseGroup : "",
      destinationPath:
        typeof parsed.destinationPath === "string"
          ? parsed.destinationPath
          : "",
    };
  } catch {
    return { ...EMPTY_DEFAULTS };
  }
}

export function saveSeriesDefaults(
  update: Partial<RssSeriesDefaults>,
  storage?: StorageLike | null,
): RssSeriesDefaults {
  const store = getStorage(storage);
  const prev = loadSeriesDefaults(store);
  const next: RssSeriesDefaults = {
    quality:
      update.quality && update.quality.trim()
        ? update.quality.trim()
        : prev.quality,
    releaseGroup:
      update.releaseGroup && update.releaseGroup.trim()
        ? update.releaseGroup.trim()
        : prev.releaseGroup,
    destinationPath:
      update.destinationPath && update.destinationPath.trim()
        ? update.destinationPath.trim()
        : prev.destinationPath,
  };
  if (store) {
    try {
      store.setItem(RSS_SERIES_DEFAULTS_KEY, JSON.stringify(next));
    } catch {
      // Ignore quota / privacy mode errors.
    }
  }
  return next;
}

/** Merge base presets and previously used values, deduplicated case-insensitively. */
export function collectSeriesSuggestions(
  values: Array<string | null | undefined>,
  presets: string[] = [],
): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of [...presets, ...values]) {
    const trimmed = raw?.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(trimmed);
  }
  return result;
}

/**
 * Extract the directory to query for autocomplete suggestions as the user types
 * a destination path (e.g. `/home/user/tv/` or `/home/user/tv/s` -> `/home/user/tv`).
 * Returns null when the input has no directory separator or contains template
 * placeholders such as `{show}`.
 */
export function parentDirForAutocomplete(destinationPath: string): string | null {
  const trimmed = destinationPath.trim();
  if (!trimmed || trimmed.includes("{")) return null;
  const slashIndex = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (slashIndex === -1) return null;
  if (slashIndex === 0) return trimmed.slice(0, 1);
  // Preserve Windows drive roots like `C:\`.
  if (slashIndex === 2 && trimmed[1] === ":") return trimmed.slice(0, 3);
  return trimmed.slice(0, slashIndex);
}

/**
 * Append a trailing path separator so selecting a directory suggestion lets
 * the user immediately keep typing or autocomplete the next level.
 */
export function formatDirSuggestion(dirPath: string): string {
  const trimmed = dirPath.trim();
  if (!trimmed) return "";
  if (trimmed.endsWith("/") || trimmed.endsWith("\\")) return trimmed;
  const sep = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/";
  return `${trimmed}${sep}`;
}

/**
 * Split a comma-separated show name input into trimmed, unique (case-insensitive)
 * non-empty series names while preserving the first occurrence's casing and order.
 */
export function parseSeriesNames(input: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const part of input.split(",")) {
    const trimmed = part.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(trimmed);
  }
  return result;
}

