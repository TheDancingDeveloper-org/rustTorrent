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

  // Fansub / anime formats with leading [Group], year, parens, brackets, and anime numbering.
  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "[Kakumei Subs] Penguin Highway (2018) (BD 1080p HEVC Opus) [Dual Audio]",
      feed_name: "nekobt",
    }),
    {
      name: "Penguin Highway",
      quality: "1080p",
      releaseGroup: "Kakumei Subs",
      feedNames: ["nekobt"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "[SubsPlease] Ao Ashi S2 (01-12) (1080p) [Batch]",
      feed_name: "nyaa",
    }),
    {
      name: "Ao Ashi",
      quality: "1080p",
      releaseGroup: "SubsPlease",
      feedNames: ["nyaa"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "[Doomdos] - Da Zhuzai - S01E106 [1080p IQ WEB-DL] [The Great Ruler]",
      feed_name: "nekobt",
    }),
    {
      name: "Da Zhuzai",
      quality: "1080p",
      releaseGroup: "Doomdos",
      feedNames: ["nekobt"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "[BSA] Wazamonogatari Karen Ogre E02 [1080p][HEVC x265 10bit][Multi-Subs][weekly]",
      feed_name: "nekobt",
    }),
    {
      name: "Wazamonogatari Karen Ogre",
      quality: "1080p",
      releaseGroup: "BSA",
      feedNames: ["nekobt"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "[SubVision] World Is Dancing - 10 (WEB 1080p x264 8Bit AAC)",
      feed_name: "nekobt",
    }),
    {
      name: "World Is Dancing",
      quality: "1080p",
      releaseGroup: "SubVision",
      feedNames: ["nekobt"],
      category: "",
    },
  );

  // Hyphenated numeric titles stay intact while spaced anime episode numbering is still stripped.
  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "9-1-1.S01E02.1080p.WEB-DL-GRP",
      feed_name: "TV Feed",
    }),
    {
      name: "9-1-1",
      quality: "1080p",
      releaseGroup: "GRP",
      feedNames: ["TV Feed"],
      category: "",
    },
  );

  assert.deepEqual(
    deriveSeriesPrefillFromItem({
      title: "Show - 10",
      feed_name: "nyaa",
    }),
    {
      name: "Show",
      quality: "",
      releaseGroup: "",
      feedNames: ["nyaa"],
      category: "",
    },
  );
});
