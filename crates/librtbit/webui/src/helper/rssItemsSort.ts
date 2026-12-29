import type { RssItem } from "../api-types";
import type { SortToggleDirection } from "./sortToggle";

export const RSS_ITEM_SORT_COLUMNS = [
  "title",
  "feed",
  "published",
  "size",
  "status",
] as const;

export type RssItemSortColumn = (typeof RSS_ITEM_SORT_COLUMNS)[number];

export const RSS_ITEM_SORT_LABELS: Record<RssItemSortColumn, string> = {
  title: "Title",
  feed: "Feed",
  published: "Published",
  size: "Size",
  status: "Status",
};

function parseTimestamp(value?: string | null): number {
  if (!value) return 0;
  const parsed = Date.parse(value);
  return Number.isNaN(parsed) ? 0 : parsed;
}

export function getRssItemSortValue(
  item: RssItem,
  column: RssItemSortColumn,
): number | string {
  switch (column) {
    case "title":
      return (item.title ?? "").toLowerCase();
    case "feed":
      return (item.feed_name ?? "").toLowerCase();
    case "published":
      return (
        parseTimestamp(item.published_at) || parseTimestamp(item.first_seen_at)
      );
    case "size":
      return item.size_bytes ?? 0;
    case "status":
      return item.downloaded ? 1 : 0;
  }
}

export function compareRssItems(
  a: RssItem,
  b: RssItem,
  column: RssItemSortColumn,
  direction: SortToggleDirection,
): number {
  const aVal = getRssItemSortValue(a, column);
  const bVal = getRssItemSortValue(b, column);
  const cmp =
    typeof aVal === "string"
      ? aVal.localeCompare(bVal as string)
      : (aVal as number) - (bVal as number);
  return direction === "asc" ? cmp : -cmp;
}

export function sortRssItems(
  items: RssItem[],
  column: RssItemSortColumn,
  direction: SortToggleDirection,
): RssItem[] {
  return [...items].sort((a, b) => compareRssItems(a, b, column, direction));
}
