// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import {
  bulkEditFailureMessage,
  throwOnBulkEditFailures,
} from "./bulkEditFailures.ts";

test("no failures is not an error", () => {
  for (const r of [undefined, null, {}, { failures: [] }, "", 1]) {
    assert.equal(bulkEditFailureMessage(r), null);
    assert.doesNotThrow(() => throwOnBulkEditFailures(r));
  }
});

test("each failing torrent is named with its error", () => {
  const response = {
    failures: [
      { id: 3, error: "torrent not found" },
      { id: 7, error: "error persisting tags" },
    ],
  };
  assert.throws(
    () => throwOnBulkEditFailures(response),
    (e) =>
      e instanceof Error &&
      e.message.includes("2 torrent(s) failed") &&
      e.message.includes("torrent 3: torrent not found") &&
      e.message.includes("torrent 7: error persisting tags"),
  );
});
