// @ts-nocheck
import assert from "node:assert/strict";
import test from "node:test";
import {
  collectSeriesSuggestions,
  deriveSeriesPrefillFromItem,
  formatDirSuggestion,
  loadSeriesDefaults,
  parentDirForAutocomplete,
  parseSeriesNames,
  saveSeriesDefaults,
} from "./rssSeriesPrefs.ts";

function memoryStorage() {
  const data = new Map();
  return {
    getItem: (key) => (data.has(key) ? data.get(key) : null),
    setItem: (key, value) => {
      data.set(key, String(value));
    },
  };
}

test("loadSeriesDefaults returns empty defaults when unset or corrupt", () => {
  const store = memoryStorage();
  assert.deepEqual(loadSeriesDefaults(store), {
    quality: "",
    releaseGroup: "",
    destinationPath: "",
  });

  store.setItem("rtbit.rss.seriesDefaults", "{not-json");
  assert.deepEqual(loadSeriesDefaults(store), {
    quality: "",
    releaseGroup: "",
    destinationPath: "",
  });
});

test("saveSeriesDefaults persists trimmed non-empty values and preserves prior ones", () => {
  const store = memoryStorage();
  saveSeriesDefaults(
    { quality: " 1080p ", releaseGroup: " GroupA ", destinationPath: "/tv/{show}" },
    store,
  );
  assert.deepEqual(loadSeriesDefaults(store), {
    quality: "1080p",
    releaseGroup: "GroupA",
    destinationPath: "/tv/{show}",
  });

  // Saving empty values keeps the previously remembered defaults.
  saveSeriesDefaults({ quality: "", releaseGroup: "   " }, store);
  assert.deepEqual(loadSeriesDefaults(store), {
    quality: "1080p",
    releaseGroup: "GroupA",
    destinationPath: "/tv/{show}",
  });

  // Template placeholders ({show}, {season}, {season_padded}) are preserved verbatim.
  saveSeriesDefaults(
    { destinationPath: " /tv/{show}/Season {season_padded}/ " },
    store,
  );
  assert.equal(
    loadSeriesDefaults(store).destinationPath,
    "/tv/{show}/Season {season_padded}/",
  );
  saveSeriesDefaults({ destinationPath: "/tv/{show}/season {season}/" }, store);
  assert.equal(
    loadSeriesDefaults(store).destinationPath,
    "/tv/{show}/season {season}/",
  );
});

test("collectSeriesSuggestions deduplicates case-insensitively and preserves order", () => {
  assert.deepEqual(
    collectSeriesSuggestions(
      ["groupa", "GroupB", null, "  ", "1080P"],
      ["2160p", "1080p"],
    ),
    ["2160p", "1080p", "groupa", "GroupB"],
  );
});

test("parentDirForAutocomplete extracts the directory to query", () => {
  assert.equal(parentDirForAutocomplete(""), null);
  assert.equal(parentDirForAutocomplete("   "), null);
  assert.equal(parentDirForAutocomplete("tv"), null);
  assert.equal(parentDirForAutocomplete("/"), "/");
  assert.equal(parentDirForAutocomplete("/home/user/tv/"), "/home/user/tv");
  assert.equal(parentDirForAutocomplete("/home/user/tv/sev"), "/home/user/tv");
  assert.equal(parentDirForAutocomplete("/home/user/tv/{show}/"), null);
  assert.equal(parentDirForAutocomplete("C:\\"), "C:\\");
  assert.equal(parentDirForAutocomplete("C:\\media\\tv\\"), "C:\\media\\tv");
  assert.equal(parentDirForAutocomplete("C:\\media\\tv\\se"), "C:\\media\\tv");
});

test("formatDirSuggestion appends a trailing separator cleanly", () => {
  assert.equal(formatDirSuggestion(""), "");
  assert.equal(formatDirSuggestion("/"), "/");
  assert.equal(formatDirSuggestion("/home/user/tv"), "/home/user/tv/");
  assert.equal(formatDirSuggestion("/home/user/tv/"), "/home/user/tv/");
  assert.equal(formatDirSuggestion("C:\\media\\tv"), "C:\\media\\tv\\");
  assert.equal(formatDirSuggestion("C:\\media\\tv\\"), "C:\\media\\tv\\");
});

test("parseSeriesNames splits on commas, trims, skips empties, and deduplicates case-insensitively", () => {
  assert.deepEqual(parseSeriesNames(""), []);
  assert.deepEqual(parseSeriesNames("   , , "), []);
  assert.deepEqual(parseSeriesNames("Severance"), ["Severance"]);
  assert.deepEqual(
    parseSeriesNames(" Severance , Andor, severance , , Silo, "),
    ["Severance", "Andor", "Silo"],
  );
});

test("deriveSeriesPrefillFromItem extracts show name, quality, release group, feed, and category", () => {
  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "Severance.S02E03.1080p.WEB-DL.DDP5.1.H264-FLUX.mkv",
      feed_name: "TV Feed",
      category: "tv",
    }),
    {
      name: "Severance",
      quality: "1080p",
      releaseGroup: "FLUX",
      feedNames: ["TV Feed"],
      category: "tv",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "The_Last_of_Us_1x02_720p_HDTV-EZTV",
      feed_name: "Shows",
      category: null,
    }),
    {
      name: "The Last of Us",
      quality: "720p",
      releaseGroup: "EZTV",
      feedNames: ["Shows"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "Andor.2025.WEB-DL",
      feed_name: "",
    }),
    {
      name: "Andor 2025",
      quality: "WEB-DL",
      releaseGroup: "",
      feedNames: [],
      category: "",
    },
  );
});
