// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import {
  matchesRssFeedSearch,
  matchesRssItemSearch,
  matchesRssNotificationSearch,
  matchesRssRuleSearch,
  matchesRssSeriesSearch,
  normalizeRssSearchQuery,
} from "./rssFilters.ts";

test("normalizeRssSearchQuery trims and lowercases", () => {
  assert.equal(normalizeRssSearchQuery(""), "");
  assert.equal(normalizeRssSearchQuery("   "), "");
  assert.equal(normalizeRssSearchQuery("  1080p HEVC  "), "1080p hevc");
});

test("matchesRssItemSearch matches title and feed name case-insensitively", () => {
  const item = {
    title: "Ubuntu 24.04 LTS Desktop",
    feed_name: "Linux ISOs",
  };
  assert.equal(matchesRssItemSearch(item, ""), true);
  assert.equal(matchesRssItemSearch(item, "   "), true);
  assert.equal(matchesRssItemSearch(item, "ubuntu"), true);
  assert.equal(matchesRssItemSearch(item, "24.04"), true);
  assert.equal(matchesRssItemSearch(item, "linux isos"), true);
  assert.equal(matchesRssItemSearch(item, "debian"), false);
});

test("matchesRssFeedSearch matches name, url, and category", () => {
  const feed = {
    name: "TV Releases",
    url: "https://example.com/rss/tv",
    category: "shows",
  };
  assert.equal(matchesRssFeedSearch(feed, ""), true);
  assert.equal(matchesRssFeedSearch(feed, "releases"), true);
  assert.equal(matchesRssFeedSearch(feed, "example.com"), true);
  assert.equal(matchesRssFeedSearch(feed, "SHOWS"), true);
  assert.equal(matchesRssFeedSearch(feed, "movies"), false);
});

test("matchesRssRuleSearch matches name, regex, category, and feed names", () => {
  const rule = {
    name: "HD Anime",
    match_regex: "1080p.*HEVC",
    feed_names: ["Nyaa", "Backup"],
    category: "anime",
  };
  assert.equal(matchesRssRuleSearch(rule, "hd anime"), true);
  assert.equal(matchesRssRuleSearch(rule, "hevc"), true);
  assert.equal(matchesRssRuleSearch(rule, "backup"), true);
  assert.equal(matchesRssRuleSearch(rule, "anime"), true);
  assert.equal(matchesRssRuleSearch(rule, "720p"), false);
});

test("matchesRssSeriesSearch matches name, quality, group, category, and feeds", () => {
  const series = {
    name: "Severance",
    quality: "2160p",
    release_group: "FLUX",
    feed_names: ["TV"],
    category: "drama",
  };
  assert.equal(matchesRssSeriesSearch(series, "severance"), true);
  assert.equal(matchesRssSeriesSearch(series, "2160p"), true);
  assert.equal(matchesRssSeriesSearch(series, "flux"), true);
  assert.equal(matchesRssSeriesSearch(series, "tv"), true);
  assert.equal(matchesRssSeriesSearch(series, "drama"), true);
  assert.equal(matchesRssSeriesSearch(series, "comedy"), false);
});

test("matchesRssNotificationSearch matches name, kind, and summary", () => {
  const target = { name: "Home Alerts", kind: "pushover" };
  assert.equal(
    matchesRssNotificationSearch(target, "user ••••1234", "alerts"),
    true,
  );
  assert.equal(
    matchesRssNotificationSearch(target, "user ••••1234", "PUSHOVER"),
    true,
  );
  assert.equal(
    matchesRssNotificationSearch(target, "user ••••1234", "1234"),
    true,
  );
  assert.equal(
    matchesRssNotificationSearch(target, "user ••••1234", "webhook"),
    false,
  );
});
