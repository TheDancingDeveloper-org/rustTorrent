// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import { parseFlexgetSeriesYaml } from "./flexgetImport.ts";

test("returns empty result for blank input", () => {
  assert.deepEqual(parseFlexgetSeriesYaml(""), { entries: [], warnings: [] });
  assert.deepEqual(parseFlexgetSeriesYaml("   \n  "), {
    entries: [],
    warnings: [],
  });
});

test("warns when no series section is present", () => {
  const result = parseFlexgetSeriesYaml(`
tasks:
  movies:
    rss: https://example.com/feed.xml
`);
  assert.deepEqual(result.entries, []);
  assert.equal(result.warnings.length, 1);
  assert.match(result.warnings[0], /No `series:` section found/);
});

test("parses simple series list with comments and quotes", () => {
  const result = parseFlexgetSeriesYaml(`
series:
  # comedy
  - Severance
  - "Star Trek: Strange New Worlds" # sci-fi
  - 'The Bear'
  - "Show #1"
`);
  assert.deepEqual(result.warnings, []);
  assert.deepEqual(result.entries, [
    {
      name: "Severance",
      quality: null,
      release_group: null,
      category: null,
      destination_path: null,
      enabled: true,
    },
    {
      name: "Star Trek: Strange New Worlds",
      quality: null,
      release_group: null,
      category: null,
      destination_path: null,
      enabled: true,
    },
    {
      name: "The Bear",
      quality: null,
      release_group: null,
      category: null,
      destination_path: null,
      enabled: true,
    },
    {
      name: "Show #1",
      quality: null,
      release_group: null,
      category: null,
      destination_path: null,
      enabled: true,
    },
  ]);
});

test("parses per-show options and set block", () => {
  const result = parseFlexgetSeriesYaml(`
tasks:
  tv_shows:
    rss: https://example.com/tv.xml
    series:
      - Andor:
          quality: 2160p
          from_group: FLUX
          set:
            path: /media/tv/Andor/
            category: tv
      - Silo:
          target: 1080p webdl
          release_group: NTb
          enabled: false
`);
  assert.deepEqual(result.warnings, []);
  assert.deepEqual(result.entries, [
    {
      name: "Andor",
      quality: "2160p",
      release_group: "FLUX",
      category: "tv",
      destination_path: "/media/tv/Andor/",
      enabled: true,
    },
    {
      name: "Silo",
      quality: "1080p webdl",
      release_group: "NTb",
      category: null,
      destination_path: null,
      enabled: false,
    },
  ]);
});

test("parses grouped series with settings inheritance", () => {
  const result = parseFlexgetSeriesYaml(`
templates:
  tv:
    series:
      settings:
        hd:
          quality: 1080p
          from_group:
            - FLUX
            - NTb
          set:
            path: /tv/{show}/season {season}/
        sd:
          quality: 720p
      hd:
        - Foundation
        - Slow Horses:
            from_group: ETHEL
      sd:
        - Shrinking
`);
  assert.equal(result.warnings.length, 1);
  assert.match(result.warnings[0], /multiple release groups/);
  assert.deepEqual(result.entries, [
    {
      name: "Foundation",
      quality: "1080p",
      release_group: "FLUX",
      category: null,
      destination_path: "/tv/{show}/season {season}/",
      enabled: true,
    },
    {
      name: "Slow Horses",
      quality: "1080p",
      release_group: "ETHEL",
      category: null,
      destination_path: "/tv/{show}/season {season}/",
      enabled: true,
    },
    {
      name: "Shrinking",
      quality: "720p",
      release_group: null,
      category: null,
      destination_path: null,
      enabled: true,
    },
  ]);
});

test("deduplicates shows case-insensitively and merges missing fields", () => {
  const result = parseFlexgetSeriesYaml(`
templates:
  a:
    series:
      - Severance
tasks:
  b:
    series:
      - severance:
          quality: 2160p
          from_group: FLUX
`);
  assert.deepEqual(result.warnings, []);
  assert.deepEqual(result.entries, [
    {
      name: "Severance",
      quality: "2160p",
      release_group: "FLUX",
      category: null,
      destination_path: null,
      enabled: true,
    },
  ]);
});

test("parses flow sequence series and unquoted titles with colons", () => {
  const result = parseFlexgetSeriesYaml(`
series: [Show One, "Show Two"]
`);
  assert.deepEqual(result.warnings, []);
  assert.deepEqual(
    result.entries.map((e) => e.name),
    ["Show One", "Show Two"],
  );

  const withColon = parseFlexgetSeriesYaml(`
series:
  - CSI: Miami
`);
  assert.deepEqual(withColon.warnings, []);
  assert.deepEqual(
    withColon.entries.map((e) => e.name),
    ["CSI: Miami"],
  );
});
