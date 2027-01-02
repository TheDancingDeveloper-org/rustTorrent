import { expect, test } from "@playwright/test";
import { readFile } from "node:fs/promises";

test.describe("mock UI", () => {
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
});

test.describe("authenticated proxy round-trip (routed backend)", () => {
  test.use({ baseURL: "http://127.0.0.1:3031" });

  test("export copy warns about feed URLs and import skips masked proxy writes", async ({
    page,
  }) => {
    const API = "http://127.0.0.1:3030";
    const CORS = {
      "Access-Control-Allow-Origin": "*",
      "Access-Control-Allow-Headers": "*, Authorization",
      "Access-Control-Allow-Methods": "*",
    };
    const maskedProxy = "socks5://alice:***@127.0.0.1:9050";
    const redactedWebhookUrl = "https://hooks.example/...";
    const proxyWrites: unknown[] = [];
    const rssSettingsWrites: Array<{
      contentType: string | undefined;
      rawBody: string | null;
    }> = [];
    const notificationUpdates: unknown[] = [];
    const notificationAdds: unknown[] = [];

    await page.addInitScript(() => {
      localStorage.setItem("rtbit_access_token", "session-token");
      localStorage.setItem("rtbit_refresh_token", "refresh-token");
      localStorage.setItem(
        "rtbit_token_expiry",
        String(Date.now() + 3_600_000),
      );
    });

    await page.route(`${API}/**`, async (route) => {
      const request = route.request();
      const method = request.method();
      const path = new URL(request.url()).pathname;
      const reply = (json: object, status = 200) =>
        route.fulfill({ status, headers: CORS, json });

      if (method === "OPTIONS") {
        return route.fulfill({ status: 204, headers: CORS });
      }
      if (path === "/auth/status") {
        return reply({ auth_enabled: true, setup_required: false });
      }
      if (path === "/torrents") return reply({ torrents: [], total: 0 });
      if (path === "/torrents/limits") {
        return reply({ upload_bps: null, download_bps: null, peer_limit: null });
      }
      if (path === "/session/proxy") {
        if (method === "POST") {
          proxyWrites.push(request.postDataJSON());
          return route.fulfill({ status: 204, headers: CORS });
        }
        return reply({ proxy_url: maskedProxy });
      }
      if (path === "/session/folders") {
        return reply({ download_folder: "/downloads", completed_folder: null });
      }
      if (path === "/session/downloads") {
        return reply({ incomplete_file_suffix: false });
      }
      if (path === "/speed/alt") {
        return reply({
          enabled: false,
          config: { upload_bps: null, download_bps: null },
          schedule: null,
        });
      }
      if (path === "/torrents/seed_limits") {
        return reply({
          max_ratio: null,
          max_seeding_time_secs: null,
          max_inactive_seeding_time_secs: null,
        });
      }
      if (path === "/session/network") {
        return reply({});
      }
      if (path === "/session/ip-filter") {
        return reply({ filter: "" });
      }
      if (path === "/session/advanced") {
        return reply({
          connect_timeout_secs: null,
          read_write_timeout_secs: null,
          keep_alive_secs: null,
        });
      }
      if (path === "/rss/settings") {
        if (method === "POST") {
          rssSettingsWrites.push({
            contentType: request.headers()["content-type"],
            rawBody: request.postData(),
          });
          return reply({ rss_history_limit: 500 });
        }
        return reply({ rss_history_limit: 500 });
      }
      if (path === "/rss/feeds") return reply([]);
      if (path === "/rss/rules") return reply([]);
      if (path === "/rss/series") return reply([]);
      if (path === "/rss/notifications") {
        if (method === "POST") {
          notificationAdds.push(request.postDataJSON());
          return reply({ status: true, id: "new-id" });
        }
        return reply([
          {
            id: "notif-1",
            name: "Existing Webhook",
            kind: "webhook",
            enabled: true,
            url: redactedWebhookUrl,
            has_url: true,
            has_pushover_user_key: false,
            has_pushover_api_token: false,
            has_pushbullet_token: false,
          },
        ]);
      }
      if (path === "/rss/notifications/notif-1" && method === "PUT") {
        notificationUpdates.push(request.postDataJSON());
        return reply({ status: true });
      }
      return route.abort("connectionrefused");
    });

    await page.goto("/");
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Settings" });
    await dialog.getByRole("tab", { name: "Backup" }).click();

    await expect(dialog).toContainText("private tracker passkeys");

    const group = dialog.getByRole("group", { name: "Sections to include" });
    await group.getByRole("checkbox", { name: "Proxy" }).check();
    await group.getByRole("checkbox", { name: "RSS", exact: true }).check();
    await group.getByRole("checkbox", { name: "RSS notifications" }).check();
    await group.getByRole("checkbox", { name: "UI preferences" }).check();

    const [download] = await Promise.all([
      page.waitForEvent("download"),
      dialog.getByRole("button", { name: "Export JSON" }).click(),
    ]);
    const raw = await readFile((await download.path())!, "utf8");
    const parsed = JSON.parse(raw);
    expect(parsed.settings.proxy).toEqual({ proxy_url: maskedProxy });
    expect(parsed.settings.rss_notifications).toEqual([
      {
        name: "Existing Webhook",
        kind: "webhook",
        enabled: true,
        url: null,
      },
    ]);

    // Also simulate importing an older backup that still contains a redacted URL
    // and a new target with a redacted URL.
    const importPayload = {
      ...parsed,
      settings: {
        ...parsed.settings,
        rss_notifications: [
          {
            name: "Existing Webhook",
            kind: "webhook",
            enabled: true,
            url: redactedWebhookUrl,
          },
          {
            name: "New Redacted Webhook",
            kind: "webhook",
            enabled: true,
            url: redactedWebhookUrl,
          },
        ],
      },
    };

    await dialog.locator('input[type="file"]').setInputFiles({
      name: "proxy-backup.json",
      mimeType: "application/json",
      buffer: Buffer.from(JSON.stringify(importPayload, null, 2)),
    });

    const status = dialog.getByRole("status");
    await expect(status).toContainText(
      "Imported 3 setting groups: RSS, RSS notifications, UI preferences.",
    );
    await expect(status).toContainText("Skipped proxy");
    await expect(status).toContainText("Proxy & filters");
    await expect(status).toContainText("Kept existing webhook URL");
    await expect(status).toContainText("New Redacted Webhook");
    expect(proxyWrites).toEqual([]);
    expect(rssSettingsWrites).toEqual([
      {
        contentType: "application/json",
        rawBody: JSON.stringify({ rss_history_limit: 500 }),
      },
    ]);
    expect(notificationUpdates).toEqual([
      {
        name: "Existing Webhook",
        kind: "webhook",
        enabled: true,
      },
    ]);
    expect(notificationAdds).toEqual([]);
  });
});
