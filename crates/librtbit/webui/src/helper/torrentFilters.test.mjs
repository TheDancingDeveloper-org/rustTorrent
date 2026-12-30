// @ts-nocheck
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  compareTorrents,
  isTorrentVisible,
  matchesTracker,
  torrentTrackerHosts,
  TRACKER_FILTER_ERROR,
  TRACKER_FILTER_WARNING,
} from "./torrentFilters.ts";

const item = {
  id: 42,
  name: "Linux ISO",
  category: "images",
  tags: ["public", "hd"],
  stats: { state: "paused" },
  trackers: ["udp://EXAMPLE.org:80/announce", "https://example.org/other"],
};

test("search, status, category, tracker and tag must all match the same row", () => {
  const visible = (row) =>
    isTorrentVisible(row, "linux", "paused", "images", "example.org", {}, "hd");
  assert.ok(visible(item));
  for (const change of [
    { name: null },
    { stats: undefined },
    { category: "music" },
    { trackers: [] },
    { tags: ["public"] },
  ]) {
    assert.ok(!visible({ ...item, ...change }));
  }
});

test("tracker filters distinguish host, trackerless and current health by ID", () => {
  assert.deepEqual(torrentTrackerHosts(item), ["example.org"]);
  assert.ok(!matchesTracker(item, ""));
  assert.ok(matchesTracker({ ...item, trackers: ["invalid"] }, ""));
  const health = { 41: "error", 42: "warning" };
  assert.ok(matchesTracker(item, TRACKER_FILTER_WARNING, health));
  assert.ok(!matchesTracker(item, TRACKER_FILTER_ERROR, health));
  assert.ok(!matchesTracker(item, TRACKER_FILTER_WARNING, {}));
});

test("progress sorts by fraction, including unknown and zero sizes", () => {
  const half = { stats: { progress_bytes: 1, total_bytes: 2 } };
  const quarter = { stats: { progress_bytes: 10, total_bytes: 40 } };
  const empty = { stats: { progress_bytes: 0, total_bytes: 0 } };
  assert.ok(compareTorrents(half, quarter, "progress", "asc") > 0);
  assert.ok(compareTorrents(half, quarter, "progress", "desc") < 0);
  assert.ok(compareTorrents(empty, quarter, "progress", "asc") < 0);
  assert.equal(compareTorrents(empty, {}, "progress", "asc"), 0);
});
