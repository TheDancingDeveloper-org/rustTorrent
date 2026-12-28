// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import { uploadedTotal, uploadRatio } from "./uploadTotals.ts";

test("the total ignores the live run's counter", () => {
  const stats = {
    uploaded_bytes: 3000,
    total_bytes: 1000,
    live: { snapshot: { uploaded_bytes: 5 } },
  };
  assert.equal(uploadedTotal(stats), 3000);
  assert.equal(uploadRatio(stats), 3);
});

test("a paused torrent keeps its total", () => {
  const stats = { uploaded_bytes: 500, total_bytes: 1000, live: null };
  assert.equal(uploadedTotal(stats), 500);
  assert.equal(uploadRatio(stats), 0.5);
});

test("missing stats or size are zero", () => {
  assert.equal(uploadedTotal(undefined), 0);
  assert.equal(uploadRatio({ uploaded_bytes: 5, total_bytes: 0 }), 0);
});
