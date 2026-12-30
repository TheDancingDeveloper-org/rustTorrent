import { expect, test, type Page } from "@playwright/test";

const SIZES = [
  { name: "desktop", width: 1440, height: 900 },
  { name: "390px", width: 390, height: 844 },
];

async function openRss(page: Page, tab: RegExp) {
  await page.goto("/mock.html");
  const sidebarToggle = page.getByTitle("Open sidebar");
  if (await sidebarToggle.isVisible()) {
    await sidebarToggle.click();
    await page
      .getByRole("dialog", { name: "Navigation" })
      .getByRole("button", { name: "RSS" })
      .click();
  } else {
    await page.getByRole("button", { name: "RSS" }).click();
  }
  await page.getByRole("button", { name: tab }).click();
}

for (const size of SIZES) {
  test.describe(`RSS series at ${size.name}`, () => {
    test.beforeEach(async ({ page }) => {
      await page.setViewportSize({ width: size.width, height: size.height });
    });

    test("opens the matches of a series and catches up", async ({ page }) => {
      await openRss(page, /^Series/);
      await page
        .getByRole("button", { name: "Open Media Weekly", exact: true })
        .click();

      const matches = page.getByRole("list", {
        name: "Matched files for Open Media Weekly",
      });
      await expect(matches.getByRole("listitem")).toHaveCount(3);
      await expect(matches.getByText("Pending")).toHaveCount(2);

      await page.getByRole("button", { name: /^Catch up/ }).click();
      await expect(
        page.getByText("Queued 2 episodes (1 skipped)."),
      ).toBeVisible();
      await expect(matches.getByText("Done")).toHaveCount(3);
      await expect(
        page.getByRole("button", { name: /^Catch up/ }),
      ).toBeHidden();
      await expect(page.getByRole("alert")).toHaveCount(0);

      const box = await matches.boundingBox();
      expect(box!.x).toBeGreaterThanOrEqual(0);
      expect(box!.x + box!.width).toBeLessThanOrEqual(size.width);
    });

    test("keeps a catch-up error on screen after the list reloads", async ({
      page,
    }) => {
      await openRss(page, /^Series/);
      await page
        .getByRole("button", { name: "Linux Docs Live", exact: true })
        .click();
      await page.getByRole("button", { name: /^Catch up/ }).click();

      // The reload is over once the episode that worked shows as done.
      const matches = page.getByRole("list", {
        name: "Matched files for Linux Docs Live",
      });
      await expect(matches.getByText("Done")).toHaveCount(1);
      await expect(matches.getByText("Pending")).toHaveCount(1);
      await expect(page.getByText("Queued 1 episode.")).toBeVisible();
      await expect(page.getByRole("alert")).toContainText(
        "S01E04.720p.WEB-DL-DOCS.mkv: magnet metadata resolution timed out",
      );
    });

    test("keeps notification secrets when only the name is edited", async ({
      page,
    }) => {
      await openRss(page, /^Notifications/);
      await page
        .getByRole("button", { name: "Edit notification Example Webhook" })
        .click();
      const url = page.getByPlaceholder("Saved (leave blank to keep)");
      await expect(url).toHaveValue("");
      await page.getByPlaceholder("e.g. My Phone").fill("Renamed Hook");
      await page.getByRole("button", { name: "Save", exact: true }).click();

      await expect(
        page.getByRole("heading", { name: "Edit Notification" }),
      ).toBeHidden();
      await expect(
        page.getByText("https://example.com/...").filter({ visible: true }),
      ).toBeVisible();
      await page
        .getByRole("button", { name: "Edit notification Renamed Hook" })
        .click();
      await expect(
        page.getByPlaceholder("Saved (leave blank to keep)"),
      ).toBeVisible();
    });

    test("filters the series list", async ({ page }) => {
      await openRss(page, /^Series/);
      const docs = page.getByRole("button", {
        name: "Linux Docs Live",
        exact: true,
      });
      const media = page.getByRole("button", {
        name: "Open Media Weekly",
        exact: true,
      });
      await expect(media).toBeVisible();

      const search = page.getByRole("textbox", { name: "Filter RSS" });
      await search.fill("docs");
      await expect(media).toBeHidden();
      await expect(docs).toBeVisible();
      await search.fill("nothing here");
      await expect(
        page
          .getByText("No tracked series match your filter.")
          .filter({ visible: true }),
      ).toBeVisible();
      await page.getByRole("button", { name: "Clear search" }).click();
      await expect(media).toBeVisible();
    });

    test("imports TV shows from a FlexGet YAML config", async ({ page }) => {
      await openRss(page, /^Series/);
      const addBtn = page.getByRole("button", { name: "Add Series" });
      const importBtn = page.getByRole("button", {
        name: "Import",
        exact: true,
      });
      await expect(addBtn).toBeVisible();
      await expect(importBtn).toBeVisible();

      const addBox = await addBtn.boundingBox();
      const importBox = await importBtn.boundingBox();
      expect(importBox!.x).toBeGreaterThanOrEqual(addBox!.x + addBox!.width);

      await importBtn.click();
      const dialog = page.getByRole("dialog", {
        name: "Import from FlexGet YAML",
      });
      await expect(dialog).toBeVisible();

      await dialog.getByLabel("FlexGet config YAML").fill(`
tasks:
  tv:
    series:
      - Open Media Weekly
      - Severance:
          quality: 2160p
          from_group: FLUX
`);
      const list = dialog.getByRole("list", { name: "Parsed FlexGet series" });
      await expect(list.getByRole("listitem")).toHaveCount(2);
      await expect(list.getByText("Already tracked")).toBeVisible();
      await expect(
        dialog.getByRole("button", { name: "Import (1)" }),
      ).toBeVisible();

      await dialog.getByRole("button", { name: "Import (1)" }).click();
      await expect(dialog).toBeHidden();
      await expect(
        page
          .getByRole("button", { name: "Severance", exact: true })
          .filter({ visible: true }),
      ).toBeVisible();
    });

    test("batch adds multiple series using commas", async ({ page }) => {
      await openRss(page, /^Series/);
      await page.getByRole("button", { name: "Add Series" }).click();
      await expect(
        page.getByRole("heading", { name: "Add Series" }),
      ).toBeVisible();

      await page.getByLabel("Show Name").fill("Andor, Silo, andor, ,");
      const saveBtn = page.getByRole("button", { name: "Save (2)" });
      await expect(saveBtn).toBeVisible();
      await saveBtn.click();

      await expect(
        page.getByRole("heading", { name: "Add Series" }),
      ).toBeHidden();
      await expect(
        page
          .getByRole("button", { name: "Andor", exact: true })
          .filter({ visible: true }),
      ).toBeVisible();
      await expect(
        page
          .getByRole("button", { name: "Silo", exact: true })
          .filter({ visible: true }),
      ).toBeVisible();
    });
  });
}

test("sorts RSS items by a column header on wide screens", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await openRss(page, /^Items/);
  const rows = page.locator("tbody tr");
  await expect(rows.first()).toContainText("Glass River");

  const size = page.getByRole("columnheader", { name: "Size" });
  await size.getByRole("button").click();
  const first = (await size.getAttribute("aria-sort")) ?? "";
  const largest = "Atlas public dataset";
  const smallest = "Amber Terminal";
  await expect(rows.first()).toContainText(
    first === "descending" ? largest : smallest,
  );
  await size.getByRole("button").click();
  await expect(size).not.toHaveAttribute("aria-sort", first);
  await expect(rows.first()).toContainText(
    first === "descending" ? smallest : largest,
  );
});

test("sorts RSS items with the select at 390px", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openRss(page, /^Items/);
  const rows = page
    .getByRole("list", { name: "RSS items" })
    .getByRole("listitem");
  await page.getByLabel("Sort items by").selectOption("size:desc");
  await expect(rows.first()).toContainText("Atlas public dataset");
  await page.getByLabel("Sort items by").selectOption("size:asc");
  await expect(rows.first()).toContainText("Amber Terminal");
});

test("filters RSS items with -exclude and /regex/ queries", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await openRss(page, /^Items/);
  const rows = page.locator("tbody tr");
  await expect(rows).toHaveCount(10);

  const search = page.getByRole("textbox", { name: "Filter RSS" });
  await expect(search).toHaveAttribute(
    "aria-describedby",
    "rss-item-filter-hint",
  );
  await expect(page.getByText("-exclude /regex/")).toBeVisible();

  await search.fill("-dataset");
  await expect(rows).toHaveCount(9);
  await expect(rows.filter({ hasText: "Atlas public dataset" })).toHaveCount(0);
  await expect(rows.filter({ hasText: "Glass River" })).toHaveCount(1);
  await expect(rows.filter({ hasText: "Amber Terminal" })).toHaveCount(1);

  await search.fill("/amber.*\\d+\\.\\d+/");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("Amber Terminal");

  await page.getByRole("button", { name: "Clear search" }).click();
  await expect(rows).toHaveCount(10);
});

test("treats quoted RSS filter text literally and slashes in a class as regex", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await openRss(page, /^Items/);
  const rows = page.locator("tbody tr");
  const search = page.getByRole("textbox", { name: "Filter RSS" });
  await expect(rows).toHaveCount(10);

  // As an exclusion this would leave nine rows.
  await search.fill('"-dataset"');
  await expect(rows.filter({ hasText: "Glass River" })).toHaveCount(0);
  await expect(rows.filter({ hasText: "Atlas public dataset" })).toHaveCount(0);

  await search.fill("/am[/b]er/");
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText("Amber Terminal");
  await expect(page.getByRole("status").filter({ hasText: "/" })).toHaveCount(0);
});

for (const size of SIZES) {
  test(`explains rejected RSS filter regexes at ${size.name}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: size.width, height: size.height });
    await openRss(page, /^Items/);
    const search = page.getByRole("textbox", { name: "Filter RSS" });
    const warning = page
      .getByRole("status")
      .filter({ hasText: "literal text" });
    await expect(page.getByText("-exclude /regex/")).toBeVisible();
    await expect(warning).toHaveCount(0);
    const searchBox = await search.boundingBox();

    for (const [query, reason] of [
      ["/(unclosed/", "/(unclosed/ is not a valid regex"],
      ["-/(unclosed/", "-/(unclosed/ is not a valid regex"],
      ["/(a+)+/", "/(a+)+/ could be too slow"],
      ["-/(a+)+/", "-/(a+)+/ could be too slow"],
      [`-/${"a".repeat(129)}/`, "is longer than 128 characters"],
    ]) {
      await search.fill(query);
      await expect(warning).toContainText(reason);
      await expect(warning).toContainText(
        query.startsWith("-")
          ? "Only items containing that literal text are excluded."
          : "Searching for it as literal text instead.",
      );
      // The input must not jump sideways while the user is typing.
      expect((await search.boundingBox())!.x).toBe(searchBox!.x);
      const box = await warning.boundingBox();
      expect(box!.x).toBeGreaterThanOrEqual(0);
      expect(box!.x + box!.width).toBeLessThanOrEqual(size.width);
      expect(
        await warning.evaluate((el) => el.scrollWidth - el.clientWidth),
      ).toBeLessThanOrEqual(0);
      expect(
        await page.evaluate(
          () => document.documentElement.scrollWidth - window.innerWidth,
        ),
      ).toBeLessThanOrEqual(0);
    }

    await search.fill("/amber/");
    await expect(warning).toHaveCount(0);
  });
}

test("suggests and saves a templated series destination path", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await openRss(page, /^Series/);

  await page.getByRole("button", { name: "Add Series", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Add Series" }),
  ).toBeVisible();

  const dest = page.getByLabel("Destination Path");
  await expect(dest).toHaveValue("");

  await expect
    .poll(async () =>
      page
        .locator("#rss-destination-presets option")
        .evaluateAll((opts) =>
          opts.map((opt) => (opt as HTMLOptionElement).value),
        ),
    )
    .toEqual(expect.arrayContaining(["/", "/downloads/", "/media/"]));

  await expect(
    page.getByText("Unknown placeholders are left as-is."),
  ).toBeVisible();

  await dest.fill("/media/");
  await expect
    .poll(async () =>
      page
        .locator("#rss-destination-presets option")
        .evaluateAll((opts) =>
          opts.map((opt) => (opt as HTMLOptionElement).value),
        ),
    )
    .toEqual(expect.arrayContaining(["/media/downloads/", "/media/media/"]));

  await page.getByLabel("Show Name").fill("Template Test Show");
  const templatePath = "/media/tv/{show}/Season {season_padded}/";
  await dest.fill(templatePath);
  await page.getByRole("button", { name: "Save", exact: true }).click();

  await expect(page.getByRole("heading", { name: "Add Series" })).toBeHidden();
  await expect(
    page.getByText(templatePath).filter({ visible: true }),
  ).toBeVisible();
});

test("FlexGet preserves choices on refresh and locks a running import", async ({ page }) => {
  await page.clock.install();
  await openRss(page, /^Series/);
  await page.getByRole("button", { name: "Import", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Import from FlexGet YAML" });
  const yaml = dialog.getByLabel("FlexGet config YAML");
  await yaml.fill("series:\n  - First Show\n  - Second Show");
  await dialog.getByRole("button", { name: "None", exact: true }).click();
  await page.evaluate(async () => {
    const path = "/src/http-api.ts";
    const { RssAPI } = await import(path);
    await RssAPI.addSeries({ name: "First Show", feed_names: [], enabled: true });
    RssAPI.addSeries = () => new Promise<void>((resolve) => {
      window.addEventListener("finish-import", () => resolve(), { once: true });
    });
  });
  await page.clock.fastForward(31_000);
  await expect(dialog.getByText("Already tracked")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Import (0)" })).toBeDisabled();
  await dialog.getByRole("button", { name: "Select new (1)" }).click();
  await dialog.getByRole("button", { name: "Import (1)" }).click();
  await expect(dialog.getByRole("button", { name: "Cancel" })).toBeDisabled();
  await expect(yaml).toBeDisabled();
  await page.evaluate(() => window.dispatchEvent(new Event("finish-import")));
  await expect(dialog).toBeHidden();
});
