// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

const { buildUploadTorrentUrl } = await import("./uploadTorrentUrl.ts");

test("add request carries output_folder_root_from_name when output_folder is set", () => {
  for (const data of ["magnet:?xt=urn:btih:abc", new Uint8Array([1, 2])]) {
    const url = buildUploadTorrentUrl(data, {
      output_folder: "/downloads/name",
    });
    assert.match(url, /&output_folder=\/downloads\/name(&|$)/);
    assert.match(url, /&output_folder_root_from_name=true(&|$)/);
  }
});

test("add request omits output_folder_root_from_name without output_folder", () => {
  for (const opts of [undefined, {}, { output_folder: "" }, { overwrite: true }]) {
    const url = buildUploadTorrentUrl(new Uint8Array([1]), opts);
    assert.ok(!url.includes("output_folder"), url);
  }
});
