import { expect, Route, test } from "@playwright/test";

// Headless Chromium hides scroll bars by default; these bugs are about them
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

test("the torrent list and its header share one scroll container", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1100, height: 600 });
  await page.goto("http://127.0.0.1:3032/mock.html");
  const grid = page.getByRole("grid", { name: "Torrents" });
  await expect(grid.locator("[data-row-index='0']")).toBeVisible();

  // Every element around or inside the grid that actually scrolls sideways
  const sideways = await grid.evaluate((g) => {
    const all = [g, ...g.querySelectorAll("*")];
    for (let e = g.parentElement; e; e = e.parentElement) all.push(e);
    return all.filter(
      (e) =>
        /(auto|scroll)/.test(getComputedStyle(e).overflowX) &&
        e.scrollWidth > e.clientWidth,
    ).length;
  });
  expect(sideways).toBe(1);

  // Keyboard moves must not leave the focused row under the sticky header
  await grid.locator("[data-row-index='0']").click();
  await page.keyboard.press("End");
  // ... nor under the horizontal scroll bar at the bottom
  const hiddenBelow = () =>
    page.evaluate(() => {
      const row = document.activeElement!;
      let box = row.parentElement!;
      while (getComputedStyle(box).overflowY !== "auto")
        box = box.parentElement!;
      const visibleBottom = box.getBoundingClientRect().top + box.clientHeight;
      return row.getBoundingClientRect().bottom - visibleBottom;
    });
  await expect(page.locator("[role='row']:focus")).toBeInViewport();
  await expect.poll(hiddenBelow).toBeLessThan(3);
  await page.keyboard.press("Home");
  for (let i = 0; i < 20; i++) await page.keyboard.press("ArrowDown");
  await expect.poll(hiddenBelow).toBeLessThan(3);
  await page.keyboard.press("Home");
  await expect(page.locator("[data-row-index='0']:focus")).toBeVisible();
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          document.activeElement!.getBoundingClientRect().top -
          document.querySelector("thead")!.getBoundingClientRect().bottom,
      ),
    )
    .toBeGreaterThan(-3);
});

test("a long file list scrolls inside the add dialog", async ({ page }) => {
  const API = "http://127.0.0.1:3030";
  const headers = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Headers": "*",
    "Access-Control-Allow-Methods": "*",
  };
  const files = Array.from({ length: 200 }, (_, i) => ({
    name: `file-${i}.bin`,
    components: [`file-${i}.bin`],
    length: 1000,
    included: true,
    attributes: {},
  }));
  await page.route(`${API}/**`, async (route: Route) => {
    const method = route.request().method();
    const path = new URL(route.request().url()).pathname;
    if (method === "OPTIONS") return route.fulfill({ status: 204, headers });
    if (path !== "/torrents") return route.abort("connectionrefused");
    return route.fulfill({
      headers,
      json:
        method === "POST"
          ? {
              id: null,
              output_folder: "/downloads",
              seen_peers: null,
              details: { name: "many", info_hash: "a", files },
            }
          : { torrents: [] },
    });
  });
  await page.goto("http://127.0.0.1:3031/");
  await page
    .locator('input[type="file"]')
    .first()
    .setInputFiles({
      name: "many.torrent",
      mimeType: "application/x-bittorrent",
      buffer: Buffer.from("d4:infode"),
    });
  await expect(page.getByText("file-0.bin")).toBeVisible();
  await expect(page.getByRole("button", { name: "OK" })).toBeInViewport();
});
