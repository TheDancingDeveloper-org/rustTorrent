// @ts-nocheck
import test from "node:test";
import assert from "node:assert/strict";

const { buildUploadTorrentUrl } = await import("./uploadTorrentUrl.ts");

test("add request carries output_folder_root_from_name when output_folder is set", () => {
  for (const data of ["magnet:?xt=urn:btih:abc", new Uint8Array([1, 2])]) {
    const url = buildUploadTorrentUrl(data, {
      output_folder: "/downloads/name",
    });
    assert.match(url, /&output_folder=%2Fdownloads%2Fname(&|$)/);
    assert.match(url, /&output_folder_root_from_name=true(&|$)/);
  }
});

test("add request omits output_folder_root_from_name without output_folder", () => {
  for (const opts of [
    undefined,
    {},
    { output_folder: "" },
    { overwrite: true },
  ]) {
    const url = buildUploadTorrentUrl(new Uint8Array([1]), opts);
    assert.ok(!url.includes("output_folder"), url);
  }
});

test("query values are URL-encoded so & # + % in a folder cannot break the add", () => {
  const folder = "/downloads/a&b#c+d%e f";
  const url = buildUploadTorrentUrl(new Uint8Array([1]), {
    output_folder: folder,
    category: "tv&movies",
    initial_peers: ["1.2.3.4:80", "[::1]:81"],
  });
  const params = new URL(url, "http://x").searchParams;
  assert.equal(params.get("output_folder"), folder);
  assert.equal(params.get("category"), "tv&movies");
  assert.equal(params.get("initial_peers"), "1.2.3.4:80,[::1]:81");
  assert.equal(params.get("output_folder_root_from_name"), "true");
  assert.equal(params.get("overwrite"), "true");
});

test("only_files and timeouts stay comma-joined and numeric", () => {
  const url = buildUploadTorrentUrl(new Uint8Array([1]), {
    only_files: [0, 2, 5],
    peer_opts: { connect_timeout: 7, read_write_timeout: 9 },
  });
  const params = new URL(url, "http://x").searchParams;
  assert.equal(params.get("only_files"), "0,2,5");
  assert.equal(params.get("peer_connect_timeout"), "7");
  assert.equal(params.get("peer_read_write_timeout"), "9");
});
