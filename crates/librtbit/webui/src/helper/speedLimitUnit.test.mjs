// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import {
  BYTES_PER_MEGABIT,
  bpsToDisplayValue,
  displayValueToBps,
  formatSpeedLimitHelp,
} from "./speedLimitUnit.ts";

test("bpsToDisplayValue returns empty string when unset or non-positive", () => {
  for (const unit of ["bps", "mbps"]) {
    assert.equal(bpsToDisplayValue(null, unit), "");
    assert.equal(bpsToDisplayValue(undefined, unit), "");
    assert.equal(bpsToDisplayValue(0, unit), "");
    assert.equal(bpsToDisplayValue(-100, unit), "");
  }
});

test("bpsToDisplayValue converts bytes/s and Mbps accurately", () => {
  assert.equal(bpsToDisplayValue(1_250_000, "bps"), "1250000");
  assert.equal(bpsToDisplayValue(1_250_000, "mbps"), "10");
  assert.equal(bpsToDisplayValue(12_500_000, "mbps"), "100");
  assert.equal(bpsToDisplayValue(1_562_500, "mbps"), "12.5");
  assert.equal(bpsToDisplayValue(62_500, "mbps"), "0.5");
});

test("small and uneven limits survive an Mbps round trip", () => {
  for (const bps of [1, 50, 63, 1_000_001]) {
    const shown = bpsToDisplayValue(bps, "mbps");
    assert.notEqual(shown, "0");
    assert.equal(displayValueToBps(Number(shown), "mbps"), bps);
  }
});

test("displayValueToBps converts bytes/s and Mbps back to integer bytes/s", () => {
  assert.equal(BYTES_PER_MEGABIT, 125_000);
  assert.equal(displayValueToBps(Number.NaN, "bps"), null);
  assert.equal(displayValueToBps(0, "mbps"), null);
  assert.equal(displayValueToBps(-5, "mbps"), null);
  assert.equal(displayValueToBps(1000, "bps"), 1000);
  assert.equal(displayValueToBps(10, "mbps"), 1_250_000);
  assert.equal(displayValueToBps(12.5, "mbps"), 1_562_500);
  assert.equal(displayValueToBps(0.5, "mbps"), 62_500);
  assert.equal(displayValueToBps(100, "mbps"), 12_500_000);
});

test("formatSpeedLimitHelp reflects the selected unit", () => {
  const fmt = (bytes) => `${bytes} B`;
  assert.equal(
    formatSpeedLimitHelp(null, "download", "bps", fmt),
    "Limit total download speed to this number of bytes per second (currently disabled)",
  );
  assert.equal(
    formatSpeedLimitHelp(null, "download", "mbps", fmt),
    "Limit total download speed in megabits per second (currently disabled)",
  );
  assert.equal(
    formatSpeedLimitHelp(1_250_000, "upload", "mbps", fmt),
    "Limit total upload speed in megabits per second (current 1250000 B per second)",
  );
});
