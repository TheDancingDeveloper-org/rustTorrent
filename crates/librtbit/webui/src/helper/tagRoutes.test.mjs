// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

// http-api.ts is not importable under node (extensionless imports, window),
// so check the tag client's routes from its source.
const source = readFileSync(new URL("../http-api.ts", import.meta.url), "utf8");

const tagSection = () => {
  const start = source.indexOf("  getTags:");
  const end = source.indexOf("  // Alt speed");
  assert.ok(start > 0 && end > start, "tag section not found");
  return source.slice(start, end);
};

const body = (name) => {
  const section = tagSection();
  const start = section.indexOf(`  ${name}:`);
  assert.ok(start >= 0, `${name} missing`);
  const next = section.slice(start + 1).search(/\n {2}\w+: /);
  return next < 0
    ? section.slice(start)
    : section.slice(start, start + 1 + next);
};

const expected = {
  getTags: ["GET", "/tags"],
  createTags: ["POST", "/tags/create"],
  deleteTags: ["POST", "/tags/delete"],
  renameTag: ["POST", "/tags/rename"],
  addTorrentTags: ["POST", "/torrents/bulk/tags/add"],
  removeTorrentTags: ["POST", "/torrents/bulk/tags/remove"],
  setTorrentTags: ["POST", "/torrents/bulk/tags/set"],
};

for (const [name, [method, path]] of Object.entries(expected)) {
  test(`${name} calls the native ${path} route`, () => {
    const text = body(name);
    assert.ok(text.includes(`"${method}"`), `${name} should use ${method}`);
    assert.ok(text.includes(`"${path}"`), `${name} should call ${path}`);
    assert.ok(!text.includes("/api/v2"), `${name} must not use compat routes`);
  });
}

test("no tag mutation uses the compat form endpoints", () => {
  assert.ok(!source.includes("postTagForm"));
  assert.ok(!tagSection().includes("/api/v2"));
});
