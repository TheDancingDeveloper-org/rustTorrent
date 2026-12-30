import type { Page, Route } from "@playwright/test";

export const API = "http://127.0.0.1:3030";
export const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "*",
  "Access-Control-Allow-Methods": "*",
};

export const torrent = (id: number, name: string, extra: object = {}) => ({
  id,
  info_hash: String(id).repeat(40),
  name,
  output_folder: "/downloads",
  total_pieces: 1,
  stats: {
    state: "paused",
    error: null,
    file_progress: [],
    progress_bytes: 100,
    uploaded_bytes: 0,
    total_bytes: 100,
    finished: true,
    live: null,
    ...extra,
  },
});

export const row = (page: Page, name: string) =>
  page.getByRole("row").filter({ hasText: name });

export const routeTorrentList = async (
  page: Page,
  torrents: ReturnType<typeof torrent>[],
) => {
  await page.route(`${API}/**`, async (route: Route) => {
    const request = route.request();
    const url = new URL(request.url());
    const reply = (json: object, status = 200) =>
      route.fulfill({ status, headers: CORS, json });
    if (request.method() === "OPTIONS") {
      return route.fulfill({ status: 204, headers: CORS });
    }
    if (url.pathname === "/auth/status") {
      return reply({ auth_enabled: false, setup_required: false });
    }
    if (url.pathname === "/torrents" && request.method() === "GET") {
      return reply({ torrents, total: torrents.length });
    }
    return route.abort("connectionrefused");
  });
};
