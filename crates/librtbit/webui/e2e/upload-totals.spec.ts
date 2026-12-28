import { expect, Page, Route, test } from "@playwright/test";

// The upload total and ratio must be the engine's all-time figures (#431), not
// the live run's counter, which restarts at zero after a restart or pause and
// is absent for a paused torrent. The real app shell against a routed backend,
// so both numbers are known.
test.use({ baseURL: "http://127.0.0.1:3031" });

const API = "http://127.0.0.1:3030";
const GiB = 1024 ** 3;
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "*",
  "Access-Control-Allow-Methods": "*",
};

const speed = { mbps: 1, human_readable: "1 MB/s" };

const torrent = (id: number, name: string, stats: object) => ({
  id,
  info_hash: String(id).repeat(40),
  name,
  output_folder: "/downloads",
  total_pieces: 4,
  stats: {
    error: null,
    file_progress: [GiB],
    progress_bytes: GiB,
    total_bytes: GiB,
    finished: true,
    ...stats,
  },
});

// Restarted a moment ago: 3 GB all time, 5 MB in this run.
const SEEDING = torrent(1, "Seeding.After.Restart", {
  state: "live",
  uploaded_bytes: 3 * GiB,
  live: {
    snapshot: {
      have_bytes: GiB,
      have_pieces: 4,
      downloaded_and_checked_bytes: 0,
      downloaded_and_checked_pieces: 0,
      fetched_bytes: 0,
      uploaded_bytes: 5 * 1024 ** 2,
      initially_needed_bytes: 0,
      remaining_bytes: 0,
      total_bytes: GiB,
      total_piece_download_ms: 0,
      peer_stats: { queued: 0, connecting: 0, live: 1, seen: 1, dead: 0 },
    },
    average_piece_download_time: { secs: 0, nanos: 0 },
    download_speed: speed,
    upload_speed: speed,
    all_time_download_speed: speed,
    time_remaining: null,
  },
});

// No live run at all, and more uploaded than the one above.
const PAUSED = torrent(2, "Paused.Torrent", {
  state: "paused",
  uploaded_bytes: 4 * GiB,
  live: null,
});

const open = async (page: Page, path = "/") => {
  await page.route(`${API}/**`, async (route: Route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (request.method() === "OPTIONS") {
      return route.fulfill({ status: 204, headers: CORS });
    }
    if (url.pathname === "/auth/status") {
      return route.fulfill({
        status: 200,
        headers: CORS,
        json: { auth_enabled: false, setup_required: false },
      });
    }
    if (url.pathname === "/torrents" && request.method() === "GET") {
      return route.fulfill({
        status: 200,
        headers: CORS,
        json: { torrents: [SEEDING, PAUSED] },
      });
    }
    return route.abort("connectionrefused");
  });
  await page.goto(path);
};

const cases = [
  { name: "Seeding.After.Restart", total: "3 GB", ratio: "3.00" },
  { name: "Paused.Torrent", total: "4 GB", ratio: "4.00" },
];

test("the table shows the all-time upload total and ratio", async ({
  page,
}) => {
  await open(page);
  for (const { name, total, ratio } of cases) {
    const row = page.locator("tbody tr").filter({ hasText: name });
    await expect(
      row.getByRole("gridcell", { name: total, exact: true }),
    ).toBeVisible();
    await expect(
      row.getByRole("gridcell", { name: ratio, exact: true }),
    ).toBeVisible();
  }
});

test("sorting by Sent uses the all-time total", async ({ page }) => {
  await open(page, "/?sort=uploadedBytes&dir=asc");
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0)).toContainText("Seeding.After.Restart");
  await expect(rows.nth(1)).toContainText("Paused.Torrent");
});

test("the overview tab shows the all-time upload total and ratio", async ({
  page,
}) => {
  await open(page);
  for (const { name, total, ratio } of cases) {
    await page.locator("tbody tr").filter({ hasText: name }).click();
    await expect(page.getByText(`(${total} total)`)).toBeVisible();
    await expect(
      page.locator("span").filter({
        hasText: new RegExp(`^Ratio ${ratio.replace(".", "\\.")}$`),
      }),
    ).toBeVisible();
  }
});

test("the torrent cards show the all-time upload total", async ({ page }) => {
  // Below the large-screen breakpoint the app renders cards, not the table.
  await page.setViewportSize({ width: 800, height: 900 });
  await open(page);
  const card = (name: string) =>
    page.locator("div.rounded-xl").filter({ hasText: name });

  for (const { name, total } of cases) {
    await expect(card(name).getByText(total, { exact: true })).toBeVisible();
  }
  // Next to the upload speed of the live torrent.
  await expect(card("Seeding.After.Restart")).toContainText("1 MB/s(3 GB)");
});
