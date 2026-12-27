// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import {
  episodeMarker,
  matchedDate,
  ruleTracksEpisodes,
  seriesFeedsLabel,
  seriesGroupLabel,
  seriesLatestLabel,
  seriesQualityLabel,
} from "./rssEpisodes.ts";

test("a rule without the field tracks episodes", () => {
  assert.equal(ruleTracksEpisodes({}), true);
  assert.equal(ruleTracksEpisodes(null), true);
  assert.equal(ruleTracksEpisodes({ track_episodes: false }), false);
  assert.equal(ruleTracksEpisodes({ track_episodes: true }), true);
});

test("episode markers are zero-padded", () => {
  assert.equal(episodeMarker({ season: 1, episode: 2 }), "S01E02");
  assert.equal(episodeMarker({ season: 12, episode: 105 }), "S12E105");
});

test("matched dates show the day only", () => {
  assert.equal(matchedDate("2026-10-31T10:00:00+00:00"), "2026-10-31");
  assert.equal(matchedDate("yesterday"), "yesterday");
});

test("series labels fall back cleanly when unset", () => {
  assert.equal(seriesQualityLabel({ quality: null }), "Any");
  assert.equal(seriesQualityLabel({ quality: " 1080p " }), "1080p");
  assert.equal(seriesGroupLabel({ release_group: "" }), "Any");
  assert.equal(seriesGroupLabel({ release_group: "FLUX" }), "FLUX");
  assert.equal(seriesFeedsLabel({ feed_names: [] }), "All feeds");
  assert.equal(seriesFeedsLabel({ feed_names: ["TV", "HD"] }), "TV, HD");
});

test("series latest label formats episode marker and count", () => {
  assert.equal(
    seriesLatestLabel({
      latest_season: null,
      latest_episode: null,
      episode_count: 0,
    }),
    "-",
  );
  assert.equal(
    seriesLatestLabel({
      latest_season: 2,
      latest_episode: 5,
      episode_count: 1,
    }),
    "S02E05",
  );
  assert.equal(
    seriesLatestLabel({
      latest_season: 2,
      latest_episode: 5,
      episode_count: 4,
    }),
    "S02E05 (4)",
  );
});
