import { expect, test } from "@playwright/test";

// UI fix WP-G: settings tabs are an accessible, scrollable tab list.

test.beforeEach(async ({ page }) => {
  await page.goto("/mock.html");
});

test("settings dialog is named and its tabs follow the tab pattern", async ({
  page,
}) => {
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await expect(dialog).toBeVisible();

  const tablist = dialog.getByRole("tablist", { name: "Settings" });
  const tabs = tablist.getByRole("tab");
  const first = tabs.first();
  await expect(first).toHaveAttribute("aria-selected", "true");
  await expect(dialog.getByRole("tabpanel")).toHaveCount(1);
  const panelId = await first.getAttribute("aria-controls");
  await expect(dialog.locator(`[id="${panelId}"]`)).toHaveAttribute(
    "role",
    "tabpanel",
  );

  // Only the selected tab is in the tab order; arrows move and select
  await first.focus();
  await page.keyboard.press("ArrowRight");
  const second = tabs.nth(1);
  await expect(second).toBeFocused();
  await expect(second).toHaveAttribute("aria-selected", "true");
  await expect(first).toHaveAttribute("tabindex", "-1");
  await expect(dialog.getByRole("tabpanel")).toHaveAttribute(
    "aria-labelledby",
    (await second.getAttribute("id"))!,
  );

  await page.keyboard.press("ArrowLeft");
  await expect(first).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("End");
  await expect(tabs.last()).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowRight");
  await expect(first).toHaveAttribute("aria-selected", "true");
});

test("settings tabs scroll at 390px and keep the active tab visible", async ({
  page,
}) => {
  // The Settings button is in the collapsed toolbar at 390px, so open the
  // dialog wide and then narrow the viewport
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await page.setViewportSize({ width: 390, height: 844 });
  const tablist = page
    .getByRole("dialog", { name: "Settings" })
    .getByRole("tablist");

  const overflows = await tablist.evaluate(
    (el) => el.scrollWidth > el.clientWidth,
  );
  expect(overflows).toBe(true);

  await tablist.getByRole("tab").first().focus();
  await page.keyboard.press("End");
  const last = tablist.getByRole("tab").last();
  await expect(last).toHaveAttribute("aria-selected", "true");
  // Scrolled horizontally into the list's visible area
  await expect
    .poll(async () => {
      const list = (await tablist.boundingBox())!;
      const tab = (await last.boundingBox())!;
      return (
        tab.x >= list.x - 1 && tab.x + tab.width <= list.x + list.width + 1
      );
    })
    .toBe(true);
});

test("settings dialog keeps one size across tabs on desktop", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await expect(dialog.getByRole("tabpanel")).toBeVisible();
  const box = async () => {
    const b = (await dialog
      .getByRole("tabpanel")
      .locator("xpath=..")
      .boundingBox())!;
    return { width: Math.round(b.width), height: Math.round(b.height) };
  };

  const tabs = dialog
    .getByRole("tablist", { name: "Settings" })
    .getByRole("tab");
  const first = await box();
  // Wider than the old 4xl dialog on a large screen
  expect(first.width).toBeGreaterThan(600);
  for (let i = 1; i < (await tabs.count()); i++) {
    await tabs.nth(i).click();
    expect(await box()).toEqual(first);
  }
});

test("all settings tabs are visible without scrolling on desktop", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const tablist = page
    .getByRole("dialog", { name: "Settings" })
    .getByRole("tablist", { name: "Settings" });
  await expect(tablist).toHaveAttribute("aria-orientation", "vertical");
  const scrolls = await tablist.evaluate(
    (el) =>
      el.scrollWidth > el.clientWidth || el.scrollHeight > el.clientHeight,
  );
  expect(scrolls).toBe(false);
  const tabs = tablist.getByRole("tab");
  for (let i = 0; i < (await tabs.count()); i++) {
    await expect(tabs.nth(i)).toBeInViewport({ ratio: 1 });
  }
  // Up and down move along the vertical list
  await tabs.first().focus();
  await page.keyboard.press("ArrowDown");
  await expect(tabs.nth(1)).toHaveAttribute("aria-selected", "true");
});

test("each setting is one row with its control on the right", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("tab", { name: "Peers & encryption" }).click();
  const row = dialog.locator('[data-setting-id="encryption-mode"]');
  await expect(row).toBeVisible();
  const label = (await row
    .getByText("Encryption mode", { exact: true })
    .boundingBox())!;
  const select = (await row.getByRole("combobox").boundingBox())!;
  // Control sits to the right of the label, on the same row
  expect(select.x).toBeGreaterThan(label.x + label.width);
  expect(select.y).toBeLessThan(label.y + label.height + 40);
});

test("no settings tab scrolls and controls share one column", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1366, height: 768 });
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  const panel = dialog.getByRole("tabpanel");
  const tabs = dialog
    .getByRole("tablist", { name: "Settings" })
    .getByRole("tab");
  await expect(tabs.first()).toBeVisible();

  for (let i = 0; i < (await tabs.count()); i++) {
    await tabs.nth(i).click();
    const name = await tabs.nth(i).innerText();
    await expect
      .poll(
        () =>
          panel
            .locator("xpath=..")
            .evaluate((el) => el.scrollHeight - el.clientHeight),
        { message: `${name} scrolls` },
      )
      .toBeLessThanOrEqual(0);
  }

  // A checkbox starts where the inputs beside it start
  await dialog.getByRole("tab", { name: "Peers & encryption" }).click();
  const x = async (id: string) =>
    (await panel.locator(`#${id}`).boundingBox())!.x;
  expect(
    Math.abs((await x("upnp_port_forward")) - (await x("listen_port"))),
  ).toBeLessThan(6);
});
