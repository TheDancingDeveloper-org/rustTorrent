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

export interface RssSeriesPrefill {
  name: string;
  quality: string;
  releaseGroup: string;
  feedNames: string[];
  category: string;
}

const KNOWN_QUALITIES: Record<string, string> = {
  "2160p": "2160p",
  "1080p": "1080p",
  "720p": "720p",
  "480p": "480p",
  "web-dl": "WEB-DL",
  webrip: "WEBRip",
  bluray: "BluRay",
  hdtv: "HDTV",
};

const QUALITY_RE = /(?:^|[\s._\-([/])(2160p|1080p|720p|480p|web-dl|webrip|bluray|hdtv)(?:$|[\s._\-)\]/])/i;
const LEADING_GROUP_RE = /^\[([^\]]+)\]\s*(?:-\s*)?/;
const EPISODE_OR_SUFFIX_RE =
  /(?:^|[\s._-])(?:s\d{1,2}e\d{1,3}(?:-e?\d{1,3})?|\d{1,2}x\d{1,3}|e\d{1,3}|s\d{1,2})(?:$|[\s._\-([/])|\s*-\s*\d{1,4}(?:$|[\s._\-([/])|\s*\(\d{1,3}-\d{1,3}\)|\s*\((?:19|20)\d{2}\)|\s*[[(]/i;
const RELEASE_GROUP_RE = /-([A-Za-z0-9]+)$/;

/**
 * Derive Add Series modal field values from an RSS item's title and metadata.
 */
export function deriveSeriesPrefillFromItem(item: {
  title: string;
  feed_name?: string | null;
  category?: string | null;
}): RssSeriesPrefill {
  const rawTitle = item.title.trim();

  // Extract leading fansub/release group like `[Kakumei Subs] `.
  const leadingGroupMatch = LEADING_GROUP_RE.exec(rawTitle);
  const titleWithoutLeadingGroup = leadingGroupMatch
    ? rawTitle.slice(leadingGroupMatch[0].length)
    : rawTitle;

  // Strip episode markers, anime numbering, batch ranges, years, and bracketed/paren metadata.
  const epMatch = EPISODE_OR_SUFFIX_RE.exec(titleWithoutLeadingGroup);
  let namePart = epMatch
    ? titleWithoutLeadingGroup.slice(0, epMatch.index)
    : titleWithoutLeadingGroup;
  if (!epMatch) {
    const qMatch = QUALITY_RE.exec(namePart);
    if (qMatch && qMatch.index > 0) {
      namePart = namePart.slice(0, qMatch.index);
    }
  }
  const name = namePart
    .replace(/[._]+/g, " ")
    .replace(/[\s\-([{]+$/g, "")
    .replace(/\s+/g, " ")
    .trim();

  const qualityMatch = QUALITY_RE.exec(rawTitle);
  const quality = qualityMatch
    ? (KNOWN_QUALITIES[qualityMatch[1].toLowerCase()] ?? qualityMatch[1])
    : "";

  const titleWithoutExt = rawTitle.replace(/\.(?:mkv|mp4|avi|torrent)$/i, "");
  const trailingGroupMatch = !/web-dl$/i.test(titleWithoutExt)
    ? RELEASE_GROUP_RE.exec(titleWithoutExt)
    : null;
  const releaseGroup =
    leadingGroupMatch?.[1].trim() || (trailingGroupMatch ? trailingGroupMatch[1] : "");

  return {
    name,
    quality,
    releaseGroup,
    feedNames: item.feed_name ? [item.feed_name] : [],
    category: item.category ?? "",
  };
}

