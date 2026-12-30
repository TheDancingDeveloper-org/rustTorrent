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

test("matchesRssSeriesSearch matches name, quality, group, category, destination path, and feeds", () => {
  const series = {
    name: "Severance",
    quality: "2160p",
    release_group: "FLUX",
    feed_names: ["TV"],
    category: "drama",
    destination_path: "/media/tv/Severance/Season {season}",
  };
  assert.equal(matchesRssSeriesSearch(series, "severance"), true);
  assert.equal(matchesRssSeriesSearch(series, "2160p"), true);
  assert.equal(matchesRssSeriesSearch(series, "flux"), true);
  assert.equal(matchesRssSeriesSearch(series, "tv"), true);
  assert.equal(matchesRssSeriesSearch(series, "drama"), true);
  assert.equal(matchesRssSeriesSearch(series, "/media/tv"), true);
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

test("matchesRssItemSearch supports -exclude terms and multi-term AND matching", () => {
  const episode = {
    title: "[GroupA] Example Show - 12 (1080p).mkv",
    feed_name: "Anime",
  };
  const batch = {
    title: "[GroupA] Example Show (01-12) (1080p) [Batch]",
    feed_name: "Anime",
  };
  assert.equal(matchesRssItemSearch(episode, "-batch"), true);
  assert.equal(matchesRssItemSearch(batch, "-batch"), false);
  assert.equal(matchesRssItemSearch(episode, "1080p -batch"), true);
  assert.equal(matchesRssItemSearch(batch, "1080p -batch"), false);
  assert.equal(matchesRssItemSearch(episode, "1080p -"), true);
  assert.equal(matchesRssItemSearch(batch, '1080p -"[Batch]"'), false);
});

test("matchesRssItemSearch supports /regex/ and -/regex/ with safe invalid fallback", () => {
  const v2 = {
    title: "[GroupA] Example Show - 12v2 (1080p).mkv",
    feed_name: "Anime",
  };
  const batch = {
    title: "[GroupA] Example Show (01-12) (1080p) [Batch]",
    feed_name: "Anime",
  };
  assert.equal(matchesRssItemSearch(v2, "/\\b12v\\d\\b/"), true);
  assert.equal(matchesRssItemSearch(batch, "/\\b12v\\d\\b/"), false);
  assert.equal(matchesRssItemSearch(v2, "-/\\(01-\\d+\\)|batch/"), true);
  assert.equal(matchesRssItemSearch(batch, "-/\\(01-\\d+\\)|batch/"), false);
  // Invalid regex falls back to literal substring matching instead of throwing.
  assert.equal(matchesRssItemSearch(batch, "/[unclosed/"), false);
  assert.equal(matchesRssItemSearch(batch, "/[batch]/"), true);
});

test("matchesRssItemSearch preserves literal apostrophes and unpaired quotes", () => {
  const jojo = {
    title: "JoJo's Bizarre Adventure - 01 (1080p).mkv",
    feed_name: "Anime",
  };
  const assassin = {
    title: "Assassin's Creed Documentary (1080p)",
    feed_name: "Docs",
  };
  const dont = {
    title: "Don't Look Up (2021) 1080p",
    feed_name: "Movies",
  };
  assert.equal(matchesRssItemSearch(jojo, "JoJo's Bizarre Adventure"), true);
  assert.equal(matchesRssItemSearch(jojo, "jojo's 1080p"), true);
  assert.equal(matchesRssItemSearch(assassin, "Assassin's"), true);
  assert.equal(matchesRssItemSearch(dont, "don't look"), true);
  assert.equal(matchesRssItemSearch(jojo, 'unpaired "quote'), false);
});

test("matchesRssItemSearch guards against oversized and nested-quantifier regexes", () => {
  const item = {
    title: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!",
    feed_name: "Test",
  };
  // Nested quantifier falls back to literal substring matching instead of backtracking.
  assert.equal(matchesRssItemSearch(item, "/(a+)+!/"), false);
  const literalNested = {
    title: "contains /(a+)+!/ literally",
    feed_name: "Test",
  };
  assert.equal(matchesRssItemSearch(literalNested, "/(a+)+!/"), true);

  // Repeated alternation group falls back to literal substring matching.
  assert.equal(matchesRssItemSearch(item, "/(a|a)+$/"), false);
  // Non-repeated alternation still works as regex.
  assert.equal(matchesRssItemSearch(literalNested, "/(foo|nested|literally)/"), true);

  // Oversized regex (>128 chars) falls back to literal substring matching.
  const longPattern = `/${"a".repeat(129)}/`;
  assert.equal(matchesRssItemSearch(item, longPattern), false);
});

test("non-item RSS filters keep plain substring matching", () => {
  const feed = {
    name: "TV - Releases",
    url: "https://example.com/rss/tv",
    category: "shows",
  };
  const rule = {
    name: "HD Anime",
    match_regex: "1080p.*HEVC",
    feed_names: ["Nyaa"],
    category: "anime",
  };
  // Leading '-' and spaces are treated literally on non-item tabs.
  assert.equal(matchesRssFeedSearch(feed, "- releases"), true);
  assert.equal(matchesRssFeedSearch(feed, "-shows"), false);
  assert.equal(matchesRssFeedSearch(feed, "/shows/"), false);
  assert.equal(matchesRssRuleSearch(rule, "1080p.*hevc"), true);
  assert.equal(matchesRssRuleSearch(rule, "-anime"), false);
});
