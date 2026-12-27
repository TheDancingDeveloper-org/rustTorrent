import type {
  RssRule,
  RssRuleEpisode,
  RssSeries,
  RssSeriesMatch,
} from "../api-types";

/** A rule tracks episodes unless the daemon says otherwise (older daemons omit it). */
export const ruleTracksEpisodes = (
  rule?: Pick<RssRule, "track_episodes"> | null,
) => rule?.track_episodes ?? true;

/** `S01E02`, zero-padded like release names. */
export const episodeMarker = (
  entry: Pick<RssRuleEpisode, "season" | "episode">,
) =>
  `S${String(entry.season).padStart(2, "0")}E${String(entry.episode).padStart(2, "0")}`;

/** The date part of `matched_at`, or the raw value when it is not ISO-shaped. */
export const matchedDate = (matchedAt: string) =>
  /^\d{4}-\d{2}-\d{2}/.test(matchedAt) ? matchedAt.slice(0, 10) : matchedAt;

/** Display label for a tracked series quality filter. */
export const seriesQualityLabel = (series: Pick<RssSeries, "quality">) =>
  series.quality?.trim() || "Any";

/** Display label for a tracked series release group filter. */
export const seriesGroupLabel = (series: Pick<RssSeries, "release_group">) =>
  series.release_group?.trim() || "Any";

/** Display label for a tracked series feed scope. */
export const seriesFeedsLabel = (series: Pick<RssSeries, "feed_names">) =>
  series.feed_names.length > 0 ? series.feed_names.join(", ") : "All feeds";

/** Display label for the latest tracked episode of a series. */
export const seriesLatestLabel = (
  series: Pick<RssSeries, "latest_season" | "latest_episode" | "episode_count">,
) => {
  if (series.latest_season == null || series.latest_episode == null) {
    return "-";
  }
  const latest = episodeMarker({
    season: series.latest_season,
    episode: series.latest_episode,
  });
  return series.episode_count > 1 ? `${latest} (${series.episode_count})` : latest;
};

/**
 * Number of distinct pending, untracked, downloadable episodes matching a series.
 * Duplicate releases of the same season/episode are counted once to match backend catch-up.
 */
export const countPendingCatchUpEpisodes = (
  matches: Pick<RssSeriesMatch, "item" | "season" | "episode" | "already_tracked">[],
) => {
  const unique = new Set<string>();
  for (const entry of matches) {
    if (entry.item.downloaded || entry.already_tracked || !entry.item.url) {
      continue;
    }
    unique.add(`${entry.season}x${entry.episode}`);
  }
  return unique.size;
};
