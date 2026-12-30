import { expect, Page, test } from "@playwright/test";
import { API, CORS, routeTorrentList, row, torrent } from "./torrent-backend";

test.use({ baseURL: "http://127.0.0.1:3031" });

async function openList(page: Page, refused?: number) {
  const torrents = [
    torrent(1, "alpha"),
    torrent(2, "beta"),
    torrent(3, "gamma"),
  ];
  const posts: string[] = [];
  await routeTorrentList(page, torrents);
  await page.route(`${API}/torrents/*/{forget,delete}`, async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const path = new URL(route.request().url()).pathname;
    posts.push(path);
    const id = Number(path.split("/")[2]);
    if (id === refused) {
      return route.fulfill({
        status: 409,
        headers: CORS,
        json: { human_readable: "move in progress" },
      });
    }
    const index = torrents.findIndex((t) => t.id === id);
    if (index >= 0) torrents.splice(index, 1);
    return route.fulfill({ headers: CORS, json: {} });
  });
  await page.goto("/");
  return posts;
}

for (const dismiss of ["Escape", "Close modal", "Cancel"]) {
  test(`${dismiss} discards the delete-files choice before the next removal`, async ({
    page,
  }) => {
    const posts = await openList(page);
    await row(page, "alpha").click();
    const remove = page.getByRole("button", { name: "Delete selected" });
    const dialog = page.getByRole("dialog", { name: "Delete torrent" });
    const files = dialog.getByLabel("Also delete downloaded files");
    await remove.click();
    await files.check();
    if (dismiss === "Escape") await page.keyboard.press("Escape");
    else await dialog.getByRole("button", { name: dismiss }).click();
    await expect(dialog).toBeHidden();
    expect(posts).toEqual([]);

    await row(page, "beta").click();
    await remove.click();
    await expect(dialog.getByText("beta")).toBeVisible();
    await expect(files).not.toBeChecked();
    await dialog.getByRole("button", { name: "Delete Torrent" }).click();
    await expect(dialog).toBeHidden();
    await expect(row(page, "beta")).toHaveCount(0);
    await expect(row(page, "alpha")).toBeVisible();
    expect(posts).toEqual(["/torrents/2/forget"]);
  });
}

test("bulk delete sends only selected IDs and names the refused torrent", async ({
  page,
}) => {
  const posts = await openList(page, 1);
  await row(page, "alpha").click();
  await row(page, "beta").click({ modifiers: ["Shift"] });
  await page.getByRole("button", { name: "Delete selected" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete 2 torrents" });
  await dialog.getByLabel("Also delete downloaded files").check();
  await dialog.getByRole("button", { name: "Delete 2 Torrents" }).click();
  await expect(dialog.getByText("Failed to delete 1 torrent")).toBeVisible();
  await expect(dialog.getByText("alpha: move in progress")).toBeVisible();
  expect(posts.sort()).toEqual(["/torrents/1/delete", "/torrents/2/delete"]);
});

test("card menu removes one torrent and keeps files by default", async ({
  page,
}) => {
  await page.setViewportSize({ width: 800, height: 900 });
  const posts = await openList(page);
  await page.getByText("gamma", { exact: true }).click({ button: "right" });
  await page.getByRole("menuitem", { name: /^Delete/ }).click();
  const dialog = page.getByRole("dialog", { name: "Delete torrent" });
  await expect(
    dialog.getByLabel("Also delete downloaded files"),
  ).not.toBeChecked();
  await dialog.getByRole("button", { name: "Delete Torrent" }).click();
  await expect(dialog).toBeHidden();
  await expect(
    page.getByRole("status").filter({ hasText: "Removed gamma" }),
  ).toHaveCount(1);
  await expect(page.getByText("gamma", { exact: true })).toHaveCount(0);
  await expect(page.getByText("alpha")).toBeVisible();
  expect(posts).toEqual(["/torrents/3/forget"]);
});
