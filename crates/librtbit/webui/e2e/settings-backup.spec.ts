import { expect, test } from "@playwright/test";
import { readFile } from "node:fs/promises";

test.beforeEach(async ({ page }) => {
  await page.goto("/mock.html");
});

test("exports and imports settings backup as JSON", async ({ page }) => {
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await expect(dialog).toBeVisible();

  await dialog.getByRole("tab", { name: "Backup" }).click();

  const [download] = await Promise.all([
    page.waitForEvent("download"),
    dialog.getByRole("button", { name: "Export JSON" }).click(),
  ]);

  expect(download.suggestedFilename()).toMatch(
    /^rusttorrent-settings-\d{4}-\d{2}-\d{2}\.json$/,
  );
  const path = await download.path();
  expect(path).toBeTruthy();
  const raw = await readFile(path!, "utf8");
  const parsed = JSON.parse(raw);

  expect(parsed.format).toBe("rusttorrent-settings");
  expect(parsed.version).toBe(1);
  expect(parsed.settings.limits).toBeTruthy();
  expect(parsed.settings.folders).toBeTruthy();
  expect(parsed.settings.network).toBeTruthy();
  expect(parsed.settings.network.http_api_listen).toBeUndefined();
  expect(parsed.settings.network.pex_enabled).toBeUndefined();
  expect(Array.isArray(parsed.settings.rss_feeds)).toBe(true);
  expect(Array.isArray(parsed.settings.rss_rules)).toBe(true);
  expect(Array.isArray(parsed.settings.rss_series)).toBe(true);
  expect(Array.isArray(parsed.settings.rss_notifications)).toBe(true);
  expect(parsed.settings.ui).toBeTruthy();
  await expect(dialog.getByRole("status")).toContainText("Exported");

  // Re-import the exported JSON with modified UI preference.
  parsed.settings.ui.start_paused = true;
  await dialog
    .locator('input[type="file"]')
    .setInputFiles({
      name: "backup.json",
      mimeType: "application/json",
      buffer: Buffer.from(JSON.stringify(parsed, null, 2)),
    });

  await expect(dialog.getByRole("status")).toContainText("Imported");
  await expect(dialog.getByRole("status")).toContainText("RSS feeds");
  await expect(dialog.getByRole("status")).toContainText("RSS rules");
  await expect(dialog.getByRole("status")).toContainText("RSS series");
  await expect(dialog.getByRole("status")).toContainText("RSS notifications");
  await expect(dialog.getByRole("status")).toContainText("UI preferences");
});

test("rejects invalid JSON backup files", async ({ page }) => {
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("tab", { name: "Backup" }).click();

  await dialog.locator('input[type="file"]').setInputFiles({
    name: "bad.json",
    mimeType: "application/json",
    buffer: Buffer.from("{not json"),
  });

  await expect(dialog.getByRole("alert")).toContainText(
    "Could not import backup",
  );
});

test("settings search finds backup export and import actions", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("searchbox", { name: "Search settings" }).fill("backup");
  const results = dialog.getByRole("list", { name: "Matching settings" });
  await expect(results).toContainText("Export settings backup (JSON)");
  await expect(results).toContainText("Import settings backup (JSON)");
});

test("checkbox list limits backup export and import to selected sections", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("tab", { name: "Backup" }).click();

  await expect(dialog.getByText("All included (none checked)")).toBeVisible();
  const group = dialog.getByRole("group", { name: "Sections to include" });
  await group.getByRole("checkbox", { name: "Folders" }).check();
  await group.getByRole("checkbox", { name: "RSS feeds" }).check();
  await expect(dialog.getByText("2 selected")).toBeVisible();

  const [download] = await Promise.all([
    page.waitForEvent("download"),
    dialog.getByRole("button", { name: "Export JSON" }).click(),
  ]);
  const raw = await readFile((await download.path())!, "utf8");
  const parsed = JSON.parse(raw);

  expect(Object.keys(parsed.settings).sort()).toEqual(["folders", "rss_feeds"]);
  await expect(dialog.getByRole("status")).toContainText("Exported 2 setting groups");

  // Re-import with only Folders checked; RSS feeds should be skipped.
  await group.getByRole("checkbox", { name: "RSS feeds" }).uncheck();
  await dialog.locator('input[type="file"]').setInputFiles({
    name: "partial.json",
    mimeType: "application/json",
    buffer: Buffer.from(JSON.stringify(parsed, null, 2)),
  });
  await expect(dialog.getByRole("status")).toContainText(
    "Imported 1 setting groups: Folders.",
  );

  // Clear restores "all included".
  await dialog.getByRole("button", { name: "Clear" }).click();
  await expect(dialog.getByText("All included (none checked)")).toBeVisible();
});
