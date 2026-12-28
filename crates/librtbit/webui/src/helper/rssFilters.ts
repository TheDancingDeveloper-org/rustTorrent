import type {
  RssFeedConfig,
  RssItem,
  RssNotificationTarget,
  RssRule,
  RssSeries,
} from "../api-types";

export function normalizeRssSearchQuery(query: string): string {
  return query.trim().toLowerCase();
}

function matchesAnyField(
  fields: (string | null | undefined)[],
  normalizedQuery: string,
): boolean {
  if (!normalizedQuery) return true;
  return fields.some((field) =>
    (field ?? "").toLowerCase().includes(normalizedQuery),
  );
}

export function matchesRssItemSearch(
  item: Pick<RssItem, "title" | "feed_name">,
  query: string,
): boolean {
  return matchesAnyField(
    [item.title, item.feed_name],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssFeedSearch(
  feed: Pick<RssFeedConfig, "name" | "url" | "category">,
  query: string,
): boolean {
  return matchesAnyField(
    [feed.name, feed.url, feed.category],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssRuleSearch(
  rule: Pick<RssRule, "name" | "match_regex" | "feed_names" | "category">,
  query: string,
): boolean {
  return matchesAnyField(
    [rule.name, rule.match_regex, rule.category, ...rule.feed_names],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssSeriesSearch(
  series: Pick<
    RssSeries,
    "name" | "quality" | "release_group" | "feed_names" | "category"
  >,
  query: string,
): boolean {
  return matchesAnyField(
    [
      series.name,
      series.quality,
      series.release_group,
      series.category,
      ...series.feed_names,
    ],
    normalizeRssSearchQuery(query),
  );
}

export function matchesRssNotificationSearch(
  target: Pick<RssNotificationTarget, "name" | "kind">,
  summary: string,
  query: string,
): boolean {
  return matchesAnyField(
    [target.name, target.kind, summary],
    normalizeRssSearchQuery(query),
  );
}
