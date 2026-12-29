import { expect, test, type Page } from "@playwright/test";

const isDark = (page: Page) =>
  page.evaluate(() => document.body.classList.contains("dark"));

test.use({ colorScheme: "light" });

test("a chosen theme survives a reload and OS theme changes", async ({
  page,
}) => {
  await page.goto("/mock.html");
  await expect(page.locator("tbody tr").first()).toBeVisible();
  expect(await isDark(page)).toBe(false);

  // With no saved choice the page follows the OS.
  await page.emulateMedia({ colorScheme: "dark" });
  await expect.poll(() => isDark(page)).toBe(true);
  await page.emulateMedia({ colorScheme: "light" });
  await expect.poll(() => isDark(page)).toBe(false);

  await page.getByTitle("Toggle dark mode").click();
  await expect.poll(() => isDark(page)).toBe(true);

  await page.reload();
  await expect(page.locator("tbody tr").first()).toBeVisible();
  expect(await isDark(page)).toBe(true);

  await page.emulateMedia({ colorScheme: "dark" });
  await page.emulateMedia({ colorScheme: "light" });
  expect(await isDark(page)).toBe(true);
});
