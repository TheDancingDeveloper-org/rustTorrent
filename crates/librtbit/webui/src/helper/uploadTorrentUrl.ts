import type { AddTorrentOptions } from "../api-types";

// Builds the POST /torrents URL for an add. Every Web UI add goes through here.
export function buildUploadTorrentUrl(
  data: string | File | ArrayBuffer | Uint8Array,
  opts?: AddTorrentOptions,
): string {
  let url = "/torrents?&overwrite=true";
  if (opts?.list_only) {
    url += "&list_only=true";
  }
  if (opts?.only_files != null) {
    url += `&only_files=${opts.only_files.map((f) => encodeURIComponent(String(f))).join(",")}`;
  }
  if (opts?.peer_opts?.connect_timeout) {
    url += `&peer_connect_timeout=${encodeURIComponent(String(opts.peer_opts.connect_timeout))}`;
  }
  if (opts?.peer_opts?.read_write_timeout) {
    url += `&peer_read_write_timeout=${encodeURIComponent(String(opts.peer_opts.read_write_timeout))}`;
  }
  if (opts?.paused) {
    url += "&paused=true";
  }
  if (opts?.initial_peers) {
    url += `&initial_peers=${opts.initial_peers.map(encodeURIComponent).join(",")}`;
  }
  if (opts?.output_folder) {
    url += `&output_folder=${encodeURIComponent(opts.output_folder)}`;
    // The add dialog sends `<downloads>/<name>`; the server records the
    // parent as the save-path root only when asked (native API adds don't).
    url += "&output_folder_root_from_name=true";
  }
  if (opts?.category) {
    url += `&category=${encodeURIComponent(opts.category)}`;
  }
  if (typeof data === "string") {
    url += "&is_url=true";
  }
  return url;
}
