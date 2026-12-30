// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import {
  getRssItemSearchWarnings,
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

const itemTitled = (title) => ({ title, feed_name: "Feed" });
const matchesTitle = (title, query) =>
  matchesRssItemSearch(itemTitled(title), query);

test("regex guard rejects patterns that can backtrack badly", () => {
  const unsafe = [
    "(a?)+",
    "(a?)*",
    "(a?){40}",
    "(?:a?){2,40}",
    "((a+)?)+",
    "(a+?)+",
    "(a*)+",
    "(a{2})+",
    "(a|a)+$",
    "(?<x>a+)+",
    ".*.*",
    ".+.+",
    ".*.+",
    ".+.*",
    ".*?.*",
    "(.*)(.*)",
    "[\\s\\S]*.*",
    "\\w+\\w+",
    "(ab)+(ab)+",
    ".*.*.*.*.*x",
    ".*a.*b.*c.*d",
    "a+b+c+d+e+f+",
    "a{1,21}b{1,21}c{1,}d+e+f+",
    `${"a?".repeat(30)}${"a".repeat(30)}`,
  ];
  for (const pattern of unsafe) {
    const query = `/${pattern}/`;
    const warnings = getRssItemSearchWarnings(query);
    assert.equal(warnings.length, 1, pattern);
    assert.match(warnings[0], /too slow/, pattern);
    // The text itself is still searchable.
    assert.equal(matchesTitle(`has ${query} inside`, query), true, pattern);
    assert.equal(matchesTitle("aaaaaaaaaaaax", query), false, pattern);
  }
});

test("regex guard allows realistic patterns", () => {
  const cases = [
    ["\\b(ep)?\\d+\\b", "Show ep12"],
    ["^\\[Group\\].*S\\d+E\\d+.*1080p", "[Group] Show S01E02 (1080p)"],
    ["amber.*\\d+\\.\\d+", "Amber Terminal 2.4"],
    ["(foo|bar)?baz", "barbaz"],
    ["(?:720|1080)p", "Show 1080p"],
    ["S\\d{1,2}E\\d{1,3}", "Show S01E02"],
    ["(ab)+c", "ababc"],
    ["[(+*]+x", "(+x"],
    ["\\(a\\+\\)+", "(a+)"],
  ];
  for (const [pattern, title] of cases) {
    const query = `/${pattern}/`;
    assert.deepEqual(getRssItemSearchWarnings(query), [], pattern);
    assert.equal(matchesTitle(title, query), true, pattern);
    assert.equal(matchesTitle("nothing", query), false, pattern);
  }
});

test("a slash inside a character class does not end the regex", () => {
  assert.equal(matchesTitle("xbx", "/[a/b]/"), true);
  assert.equal(matchesTitle("x/x", "/[a/b]/"), true);
  assert.equal(matchesTitle("xyz", "/[a/b]/"), false);
  assert.equal(matchesTitle("1 a/b 2", "/1 [a/b]+ 2/ -other"), true);
  assert.equal(matchesTitle("1 a/b 2 other", "/1 [a/b]+ 2/ -other"), false);
  assert.equal(matchesTitle("x]y", "/x[\\]/]y/"), true);
  assert.equal(matchesTitle("a[b", "/a\\[b/i -c"), true);
  // So does a bare slash outside one.
  assert.equal(matchesTitle("a1/b", "/a\\d/b/"), true);
  // An unclosed class still ends at the slash, so later terms keep working.
  assert.equal(matchesTitle("/[open/ 1080p", "1080p /[open/ -720p"), true);
  assert.equal(matchesTitle("/[open/ 720p", "/[open/ -720p"), false);
});

test("quotes and backslashes make - and / literal", () => {
  for (const query of ['"-foo"', "'-foo'", "\\-foo"]) {
    assert.equal(matchesTitle("a -FOO b", query), true, query);
    assert.equal(matchesTitle("a foo b", query), false, query);
    assert.equal(matchesTitle("other", query), false, query);
  }
  for (const query of ['"/foo/"', "\\/foo\\/"]) {
    assert.equal(matchesTitle("a /foo/ b", query), true, query);
    assert.equal(matchesTitle("a foo b", query), false, query);
    assert.deepEqual(getRssItemSearchWarnings(query), [], query);
  }
  assert.equal(matchesTitle("a -foo b", '-"-foo"'), false);
  assert.equal(matchesTitle("a foo b", "-\\-foo"), true);
  assert.equal(matchesTitle("a /foo/ b", "-\\/foo\\/"), false);
  assert.equal(matchesTitle("a foo b", "-\\/foo\\/"), true);
  // Other backslashes are ordinary text.
  assert.equal(matchesTitle("dir\\name", "dir\\name"), true);
});

test("quoted phrases can be required or excluded", () => {
  assert.equal(matchesTitle("Show [Batch]", '-"[Batch]"'), false);
  assert.equal(matchesTitle("Show", '-"[Batch]"'), true);
  for (const quoted of ["'quoted phrase'", '"quoted phrase"']) {
    assert.equal(matchesTitle("a quoted phrase", quoted), true);
    assert.equal(matchesTitle("phrase quoted", quoted), false);
    assert.equal(matchesTitle("a quoted phrase", `-${quoted}`), false);
    assert.equal(matchesTitle("phrase quoted", `-${quoted}`), true);
  }
});

test("apostrophes in words do not open or close a phrase", () => {
  const query = "'90s kids don't";
  assert.equal(matchesTitle("Kids of the '90s don't care", query), true);
  assert.equal(matchesTitle("Kids of the 90s don't care", query), false);
  assert.equal(matchesTitle("Kids of the '90s do", query), false);
  assert.equal(matchesTitle("Now it's fine", "'it's fine'"), true);
  assert.equal(matchesTitle("fine, it's", "'it's fine'"), false);
});

test("getRssItemSearchWarnings explains every regex fallback", () => {
  for (const query of ["", "foo -bar", "/foo/ -/bar/i", "/foo", '"/(/"', "/a/b.c"]) {
    assert.deepEqual(getRssItemSearchWarnings(query), [], query);
  }

  const reasons = [
    ["/(/", /not a valid regex/],
    ["/foo/zz", /not a valid regex/],
    [`/${"a".repeat(129)}/`, /longer than 128 characters/],
    ["/(a+)+/", /too slow/],
  ];
  for (const [query, reason] of reasons) {
    const [included, ...rest] = getRssItemSearchWarnings(query);
    assert.deepEqual(rest, []);
    assert.match(included, reason);
    assert.match(included, /as literal text/);

    const [excluded] = getRssItemSearchWarnings(`-${query}`);
    assert.ok(excluded.startsWith("-/"));
    assert.match(excluded, reason);
    assert.match(excluded, /Only items containing that literal text are excluded/);
    assert.ok(excluded.length < 160);
  }

  assert.equal(getRssItemSearchWarnings("/(/ -/(a+)+/").length, 2);
  assert.equal(getRssItemSearchWarnings("/(/ /(/").length, 1);
});
