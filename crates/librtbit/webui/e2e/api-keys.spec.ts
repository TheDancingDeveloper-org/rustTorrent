import { expect, Page, Route, test } from "@playwright/test";

// API keys in Settings > Security (#463), against the real app shell and a
// routed backend so the requests it sends can be checked.
test.use({ baseURL: "http://127.0.0.1:3031" });

const API = "http://127.0.0.1:3030";
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "*, Authorization",
  "Access-Control-Allow-Methods": "*",
};
const SECRET = "rtb_0123456789abcdef-secret";

type Key = { id: string; name: string; role: string; created_at: number };
type Reply = { status: number; text: string };

const key = (id: string, name: string, role = "read_only"): Key => ({
  id,
  name,
  role,
  created_at: 1_790_000_000,
});

const routeBackend = async (
  page: Page,
  { keys = [] as Key[], authEnabled = true } = {},
) => {
  const backend = {
    keys: [...keys],
    // Set to make the next requests of that method fail
    fail: {} as Partial<Record<"GET" | "POST" | "DELETE", Reply>>,
    requests: [] as { method: string; path: string; auth?: string }[],
    created: [] as unknown[],
  };
  await page.route(`${API}/**`, async (route: Route) => {
    const request = route.request();
    const method = request.method();
    const path = new URL(request.url()).pathname;
    const reply = (json: object, status = 200) =>
      route.fulfill({ status, headers: CORS, json });
    if (method === "OPTIONS") {
      return route.fulfill({ status: 204, headers: CORS });
    }
    if (path === "/auth/status") {
      return reply({ auth_enabled: authEnabled, setup_required: false });
    }
    if (path === "/torrents") return reply({ torrents: [], total: 0 });
    if (path === "/torrents/limits") {
      return reply({ upload_bps: null, download_bps: null });
    }
    if (path.startsWith("/auth/api_keys")) {
      backend.requests.push({
        method,
        path,
        auth: request.headers()["authorization"],
      });
      const failure = backend.fail[method as "GET" | "POST" | "DELETE"];
      if (failure) {
        return route.fulfill({
          status: failure.status,
          headers: CORS,
          body: failure.text,
        });
      }
      if (method === "GET") return reply(backend.keys);
      if (method === "POST") {
        const body = request.postDataJSON();
        backend.created.push(body);
        const made = key(`new${backend.created.length}`, body.name, body.role);
        backend.keys.push(made);
        return reply({ ...made, key: SECRET }, 201);
      }
      const id = path.split("/").pop();
      backend.keys = backend.keys.filter((k) => k.id !== id);
      return route.fulfill({ status: 204, headers: CORS });
    }
    return route.abort("connectionrefused");
  });
  return backend;
};

const signIn = (page: Page) =>
  page.addInitScript(() => {
    localStorage.setItem("rtbit_access_token", "session-token");
    localStorage.setItem("rtbit_refresh_token", "refresh-token");
    localStorage.setItem(
      "rtbit_token_expiry",
      String(Date.now() + 3_600_000),
    );
  });

const openSecurity = async (page: Page) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Settings" });
  await dialog.getByRole("tab", { name: "Security" }).click();
  return dialog;
};

test("lists keys with their role, using the session token", async ({
  page,
}) => {
  await signIn(page);
  const backend = await routeBackend(page, {
    keys: [key("a1", "dashboard"), key("b2", "automation", "admin")],
  });
  const dialog = await openSecurity(page);

  await expect(dialog.getByText("dashboard", { exact: true })).toBeVisible();
  await expect(dialog.getByText("automation", { exact: true })).toBeVisible();
  await expect(dialog.getByText(/^Read-only · Created/)).toHaveCount(1);
  await expect(dialog.getByText(/^Admin · Created/)).toHaveCount(1);
  expect(backend.requests[0]).toEqual({
    method: "GET",
    path: "/auth/api_keys",
    auth: "Bearer session-token",
  });
});

test("creates a key, shows it once and never stores or logs it", async ({
  page,
}) => {
  const logs: string[] = [];
  page.on("console", (message) => logs.push(message.text()));
  await signIn(page);
  const backend = await routeBackend(page);
  let dialog = await openSecurity(page);

  await expect(dialog.getByText("No API keys created yet.")).toBeVisible();
  const create = dialog.getByRole("button", { name: "Create API Key" });
  await expect(create).toBeDisabled();
  await dialog.getByLabel("API Key Name").fill("   ");
  await expect(create).toBeDisabled();

  // Least privilege unless chosen otherwise
  await expect(dialog.getByLabel("API Key Role")).toHaveValue("read_only");
  await dialog.getByLabel("API Key Name").fill("  userscript ");
  await create.click();

  const shown = dialog.getByLabel("Newly created API key");
  await expect(shown).toHaveValue(SECRET);
  await expect(dialog.getByLabel("API Key Name")).toHaveValue("");
  await expect(
    dialog.getByRole("button", { name: "Revoke API key userscript" }),
  ).toBeVisible();

  await dialog.getByLabel("API Key Name").fill("bot");
  await dialog.getByLabel("API Key Role").selectOption("admin");
  await create.click();
  await expect(dialog.getByText("API key “bot” created")).toBeVisible();
  expect(backend.created).toEqual([
    { name: "userscript", role: "read_only" },
    { name: "bot", role: "admin" },
  ]);

  await dialog.getByRole("button", { name: "Dismiss" }).click();
  await expect(shown).toHaveCount(0);
  const stored = await page.evaluate(() =>
    JSON.stringify([{ ...localStorage }, { ...sessionStorage }, location.href]),
  );
  expect(stored).not.toContain(SECRET);
  expect(logs.join("\n")).not.toContain(SECRET);

  // After a reload only the metadata is left
  dialog = await openSecurity(page);
  await expect(
    dialog.getByRole("button", { name: "Revoke API key userscript" }),
  ).toBeVisible();
  await expect(dialog.getByLabel("Newly created API key")).toHaveCount(0);
});

const createKey = async (page: Page) => {
  const dialog = await openSecurity(page);
  await dialog.getByLabel("API Key Name").fill("userscript");
  await dialog.getByRole("button", { name: "Create API Key" }).click();
  await expect(dialog.getByLabel("Newly created API key")).toBeVisible();
  return dialog;
};

test("copies the new key to the clipboard", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await signIn(page);
  await routeBackend(page);
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "Copy", exact: true }).click();
  await expect(dialog.getByRole("button", { name: "Copied" })).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
    SECRET,
  );
});

test("copies without the clipboard API, as over plain HTTP", async ({
  page,
}) => {
  await signIn(page);
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
    document.addEventListener("copy", () => {
      const field = document.activeElement as HTMLInputElement;
      (window as unknown as { copied: string }).copied = field.value.slice(
        field.selectionStart ?? 0,
        field.selectionEnd ?? 0,
      );
    });
  });
  await routeBackend(page);
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "Copy", exact: true }).click();
  await expect(dialog.getByRole("button", { name: "Copied" })).toBeVisible();
  expect(
    await page.evaluate(() => (window as unknown as { copied: string }).copied),
  ).toBe(SECRET);
});

test("says so when the key could not be copied", async ({ page }) => {
  await signIn(page);
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
    document.execCommand = () => false;
  });
  await routeBackend(page);
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "Copy", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("Could not copy");
  await expect(dialog.getByRole("button", { name: "Copied" })).toHaveCount(0);
});

test("revokes only the chosen key", async ({ page }) => {
  await signIn(page);
  const backend = await routeBackend(page, {
    keys: [key("a1", "dashboard"), key("b2", "automation", "admin")],
  });
  const dialog = await openSecurity(page);

  await dialog
    .getByRole("button", { name: "Revoke API key dashboard" })
    .click();
  await expect(dialog.getByText("dashboard", { exact: true })).toHaveCount(0);
  await expect(dialog.getByText("automation", { exact: true })).toBeVisible();
  expect(
    backend.requests.filter((r) => r.method === "DELETE").map((r) => r.path),
  ).toEqual(["/auth/api_keys/a1"]);
});

test("a failed load is not shown as an empty list and can be retried", async ({
  page,
}) => {
  await signIn(page);
  const backend = await routeBackend(page, { keys: [key("a1", "dashboard")] });
  backend.fail.GET = { status: 403, text: "this needs an admin account" };
  const dialog = await openSecurity(page);

  await expect(dialog.getByRole("alert")).toContainText(
    "this needs an admin account",
  );
  await expect(dialog.getByText("No API keys created yet.")).toHaveCount(0);

  delete backend.fail.GET;
  await dialog.getByRole("button", { name: "Retry" }).click();
  await expect(dialog.getByText("dashboard", { exact: true })).toBeVisible();
  await expect(dialog.getByRole("alert")).toHaveCount(0);
});

test("a refused create keeps the name and shows no key", async ({ page }) => {
  await signIn(page);
  const backend = await routeBackend(page);
  backend.fail.POST = { status: 500, text: "failed to save API keys: full" };
  const dialog = await openSecurity(page);

  await dialog.getByLabel("API Key Name").fill("userscript");
  await dialog.getByRole("button", { name: "Create API Key" }).click();
  await expect(dialog.getByRole("alert")).toHaveText(
    "failed to save API keys: full",
  );
  await expect(dialog.getByLabel("API Key Name")).toHaveValue("userscript");
  await expect(dialog.getByLabel("Newly created API key")).toHaveCount(0);
});

test("a refused revoke is reported and the list is refreshed", async ({
  page,
}) => {
  await signIn(page);
  const backend = await routeBackend(page, {
    keys: [key("a1", "dashboard"), key("b2", "automation")],
  });
  const dialog = await openSecurity(page);
  await expect(dialog.getByText("dashboard", { exact: true })).toBeVisible();

  // Revoked from another browser in the meantime
  backend.keys = [key("b2", "automation")];
  backend.fail.DELETE = { status: 404, text: "no such API key" };
  await dialog
    .getByRole("button", { name: "Revoke API key dashboard" })
    .click();
  await expect(dialog.getByRole("alert")).toHaveText("no such API key");
  await expect(dialog.getByText("dashboard", { exact: true })).toHaveCount(0);
  await expect(dialog.getByText("automation", { exact: true })).toBeVisible();
});

test("offers no API keys when authentication is off", async ({ page }) => {
  const backend = await routeBackend(page, { authEnabled: false });
  const dialog = await openSecurity(page);

  await expect(
    dialog.getByText("Authentication is not enabled."),
  ).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: "Create API Key" }),
  ).toHaveCount(0);
  expect(backend.requests).toEqual([]);
});
