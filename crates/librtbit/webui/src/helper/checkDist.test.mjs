import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { checkDist } from "../../check-dist.mjs";

/** @param {string} indexHtml */
function fixture(indexHtml) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "check-dist-"));
  fs.mkdirSync(path.join(root, "assets"));
  for (const f of ["index.js", "index.css", "logo.svg"]) {
    fs.writeFileSync(path.join(root, "assets", f), "");
  }
  fs.writeFileSync(path.join(root, "index.html"), indexHtml);
  return root;
}

test("relative asset URLs pass", () => {
  const root = fixture(
    '<link href="./assets/logo.svg"><script src="assets/index.js"></script>',
  );
  assert.deepEqual(checkDist(root), []);
});

test("absolute /assets/ URLs fail (GH regression WI-5316)", () => {
  const root = fixture(
    '<link href="/assets/index.css"><script src="/assets/index.js"></script>',
  );
  const out = checkDist(root);
  assert.equal(out.length, 2);
  assert.match(out[0], /not relative/);
});

test("missing relative target fails", () => {
  const root = fixture('<script src="./assets/nope.js"></script>');
  assert.equal(checkDist(root).length >= 1, true);
});
