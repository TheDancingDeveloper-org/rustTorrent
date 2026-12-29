// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import { sortRssItems } from "./rssItemsSort.ts";

const makeItem = (overrides = {}) => ({
  id: "1",
  feed_name: "Feed A",
  title: "Item",
  url: "magnet:?xt=urn:btih:0000",
  published_at: "2026-01-01T10:00:00Z",
  first_seen_at: "2026-01-01T10:05:00Z",
  downloaded: false,
  downloaded_at: null,
  category: null,
  size_bytes: 0,
  ...overrides,
});

test("sorts by title case-insensitively", () => {
  const items = [
    makeItem({ id: "1", title: "beta" }),
    makeItem({ id: "2", title: "Alpha" }),
    makeItem({ id: "3", title: "gamma" }),
  ];

  assert.deepEqual(
    sortRssItems(items, "title", "asc").map((i) => i.id),
    ["2", "1", "3"],
  );
  assert.deepEqual(
    sortRssItems(items, "title", "desc").map((i) => i.id),
    ["3", "1", "2"],
  );
});

test("sorts by feed name", () => {
  const items = [
    makeItem({ id: "1", feed_name: "SubsPlease" }),
    makeItem({ id: "2", feed_name: "Erai-raws" }),
    makeItem({ id: "3", feed_name: "nyaa" }),
  ];

  assert.deepEqual(
    sortRssItems(items, "feed", "asc").map((i) => i.id),
    ["2", "3", "1"],
  );
});

test("sorts by published timestamp, falling back to when the item was first seen", () => {
  const items = [
    makeItem({ id: "1", published_at: "2026-01-02T00:00:00Z" }),
    makeItem({
      id: "2",
      published_at: null,
      first_seen_at: "2026-01-04T00:00:00Z",
    }),
    makeItem({ id: "3", published_at: "2026-01-03T00:00:00Z" }),
    makeItem({
      id: "4",
      published_at: "not-a-date",
      first_seen_at: "2026-01-01T00:00:00Z",
    }),
  ];

  assert.deepEqual(
    sortRssItems(items, "published", "desc").map((i) => i.id),
    ["2", "3", "1", "4"],
  );
  assert.deepEqual(
    sortRssItems(items, "published", "asc").map((i) => i.id),
    ["4", "1", "3", "2"],
  );
});

test("sorts by size numerically", () => {
  const items = [
    makeItem({ id: "1", size_bytes: 1024 }),
    makeItem({ id: "2", size_bytes: 0 }),
    makeItem({ id: "3", size_bytes: 10 * 1024 * 1024 }),
  ];

  assert.deepEqual(
    sortRssItems(items, "size", "desc").map((i) => i.id),
    ["3", "1", "2"],
  );
  assert.deepEqual(
    sortRssItems(items, "size", "asc").map((i) => i.id),
    ["2", "1", "3"],
  );
});

test("sorts by downloaded status", () => {
  const items = [
    makeItem({ id: "1", downloaded: false }),
    makeItem({ id: "2", downloaded: true }),
    makeItem({ id: "3", downloaded: false }),
  ];

  assert.deepEqual(
    sortRssItems(items, "status", "desc").map((i) => i.id),
    ["2", "1", "3"],
  );
  assert.deepEqual(
    sortRssItems(items, "status", "asc").map((i) => i.id),
    ["1", "3", "2"],
  );
});

test("does not mutate the input array", () => {
  const items = [
    makeItem({ id: "1", size_bytes: 20 }),
    makeItem({ id: "2", size_bytes: 10 }),
  ];
  const frozen = Object.freeze([...items]);
  const sorted = sortRssItems(frozen, "size", "asc");
  assert.deepEqual(
    sorted.map((i) => i.id),
    ["2", "1"],
  );
  assert.deepEqual(
    frozen.map((i) => i.id),
    ["1", "2"],
  );
});
