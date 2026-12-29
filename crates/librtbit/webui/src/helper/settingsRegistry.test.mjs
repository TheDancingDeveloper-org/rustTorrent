// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

import {
  SETTINGS,
  restartRequiredSettings,
  settingLabel,
} from "../components/config/settingsRegistry.ts";

test("setting ids are unique", () => {
  const ids = SETTINGS.map((s) => s.id);
  assert.equal(new Set(ids).size, ids.length);
});

test("both bind addresses are restart-required", () => {
  const bind = SETTINGS.filter((s) => /bind address/i.test(s.label));
  assert.equal(bind.length, 2);
  for (const setting of bind) {
    assert.equal(setting.restartRequired, true, setting.label);
  }
});

test("settingLabel reads the registry label", () => {
  assert.equal(settingLabel("peer-limit"), "Peer limit");
});

test("settingLabel throws on an unknown id", () => {
  assert.throws(() => settingLabel("no-such-setting"), /Unknown setting id/);
});

test("restartRequiredSettings filters by tab", () => {
  const tabs = new Set(
    restartRequiredSettings("connections").map((s) => s.tab),
  );
  assert.deepEqual([...tabs], ["connections"]);
});

test("queue, seeding and add settings share the Behaviour tab", () => {
  for (const id of [
    "max-active-downloads",
    "seed-ratio-limit",
    "add-start-paused",
    "double-click-action",
  ]) {
    assert.equal(SETTINGS.find((s) => s.id === id)?.tab, "behaviour", id);
  }
});

test("the encryption setting is live and no longer marked unsupported", () => {
  const setting = SETTINGS.find((s) => s.id === "encryption-mode");
  assert.ok(setting);
  assert.notEqual(setting.restartRequired, true);
  assert.doesNotMatch(setting.description ?? "", /no encryption-mode switch|not supported/i);
});

test("the API key fields are on the Security tab", () => {
  for (const id of ["api-key-name", "api-key-role"]) {
    assert.equal(SETTINGS.find((s) => s.id === id)?.tab, "security", id);
  }
});
