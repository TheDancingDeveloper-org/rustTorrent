// @ts-nocheck
import { test } from "node:test";
import assert from "node:assert/strict";
import { matchesTag } from "./torrentFilters.ts";

const torrent = (tags) => ({ id: 1, name: "x", tags });

test("null filter shows every torrent", () => {
  assert.ok(matchesTag(torrent(["hd"]), null));
  assert.ok(matchesTag(torrent([]), null));
  assert.ok(matchesTag(torrent(undefined), null));
});

test("empty filter shows only untagged torrents", () => {
  assert.ok(matchesTag(torrent([]), ""));
  assert.ok(matchesTag(torrent(undefined), ""));
  assert.ok(!matchesTag(torrent(["hd"]), ""));
});

test("a named filter matches torrents carrying that tag", () => {
  assert.ok(matchesTag(torrent(["hd", "tv"]), "tv"));
  assert.ok(!matchesTag(torrent(["hd"]), "tv"));
  assert.ok(!matchesTag(torrent(undefined), "tv"));
});
