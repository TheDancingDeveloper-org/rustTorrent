import { expect, Locator, Page, Route, test } from "@playwright/test";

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

const askToRevoke = async (page: Page, name: string) => {
  await page
    .getByRole("dialog", { name: "Settings" })
    .getByRole("button", { name: `Revoke API key ${name}` })
    .click();
  const confirm = page.getByRole("dialog", { name: "Revoke API key" });
  await expect(confirm.getByText(name, { exact: true })).toBeVisible();
  await expect(confirm).toContainText("cannot be restored");
  return confirm;
};

const deletes = (backend: { requests: { method: string; path: string }[] }) =>
  backend.requests.filter((r) => r.method === "DELETE").map((r) => r.path);

test("cancelling a revoke sends nothing and keeps the key", async ({
  page,
}) => {
  await signIn(page);
  const backend = await routeBackend(page, { keys: [key("a1", "dashboard")] });
  const dialog = await openSecurity(page);

  const dismissals = [
    (confirm: Locator) =>
      confirm.getByRole("button", { name: "Cancel" }).click(),
    (confirm: Locator) =>
      confirm.getByRole("button", { name: "Close modal" }).click(),
    () => page.keyboard.press("Escape"),
  ];
  for (const dismiss of dismissals) {
    const confirm = await askToRevoke(page, "dashboard");
    await dismiss(confirm);
    await expect(confirm).toHaveCount(0);
    await expect(dialog.getByText("dashboard", { exact: true })).toBeVisible();
  }
  expect(deletes(backend)).toEqual([]);
});

test("revokes only the chosen key", async ({ page }) => {
  await signIn(page);
  const backend = await routeBackend(page, {
    keys: [key("a1", "dashboard"), key("b2", "automation", "admin")],
  });
  const dialog = await openSecurity(page);

  // Hold the request to see the dialog while it is in flight
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route(`${API}/auth/api_keys/a1`, async (route) => {
    if (route.request().method() === "DELETE") await held;
    await route.fallback();
  });

  const confirm = await askToRevoke(page, "dashboard");
  expect(deletes(backend)).toEqual([]);
  await confirm.getByRole("button", { name: "Revoke API Key" }).click();
  await expect(
    confirm.getByRole("button", { name: "Revoking..." }),
  ).toBeDisabled();
  await expect(confirm.getByRole("button", { name: "Cancel" })).toBeDisabled();
  release();

  await expect(confirm).toHaveCount(0);
  await expect(dialog.getByText("dashboard", { exact: true })).toHaveCount(0);
  await expect(dialog.getByText("automation", { exact: true })).toBeVisible();
  expect(deletes(backend)).toEqual(["/auth/api_keys/a1"]);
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
  const confirm = await askToRevoke(page, "dashboard");
  await confirm.getByRole("button", { name: "Revoke API Key" }).click();
  await expect(confirm).toHaveCount(0);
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

const uncopiedWarning = (page: Page) =>
  page.getByRole("dialog", { name: "API key not copied" });

test("warns before closing Settings with an uncopied key", async ({ page }) => {
  await signIn(page);
  await routeBackend(page);
  const dialog = await createKey(page);
  const warning = uncopiedWarning(page);

  const closings = [
    () => dialog.getByRole("button", { name: "Cancel" }).click(),
    () => dialog.getByRole("button", { name: "Close modal" }).click(),
    () => dialog.getByRole("button", { name: "OK", exact: true }).click(),
    () => page.keyboard.press("Escape"),
  ];
  for (const close of closings) {
    await close();
    await expect(warning).toContainText("“userscript” has not been copied");
    await warning.getByRole("button", { name: "Go Back" }).click();
    await expect(warning).toHaveCount(0);
    await expect(dialog.getByLabel("Newly created API key")).toHaveValue(
      SECRET,
    );
  }

  // Escape on the warning goes back too, without closing Settings
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(warning).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(warning).toHaveCount(0);
  await expect(dialog.getByLabel("Newly created API key")).toBeVisible();

  await dialog.getByRole("button", { name: "Cancel" }).click();
  await warning.getByRole("button", { name: "Discard Key" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("discarding an uncopied key from OK still saves the settings", async ({
  page,
}) => {
  await signIn(page);
  await routeBackend(page);
  const saved: string[] = [];
  await page.route(`${API}/torrents/{limits,folders}`, async (route) => {
    const request = route.request();
    if (request.method() !== "POST" && request.method() !== "PUT") {
      return route.fallback();
    }
    saved.push(new URL(request.url()).pathname);
    return route.fulfill({ status: 200, headers: CORS, json: {} });
  });
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "OK", exact: true }).click();
  const warning = uncopiedWarning(page);
  await expect(warning).toBeVisible();
  expect(saved).toEqual([]);
  await warning.getByRole("button", { name: "Discard Key" }).click();
  await expect.poll(() => saved).toContain("/torrents/limits");
});

test("warns before leaving the Security tab with an uncopied key", async ({
  page,
}) => {
  await signIn(page);
  await routeBackend(page);
  const dialog = await createKey(page);
  const warning = uncopiedWarning(page);
  const shown = dialog.getByLabel("Newly created API key");
  const security = dialog.getByRole("tab", { name: "Security" });

  await dialog.getByRole("tab", { name: "Speed" }).click();
  await expect(warning).toContainText("“userscript” has not been copied");
  await warning.getByRole("button", { name: "Go Back" }).click();
  await expect(security).toHaveAttribute("aria-selected", "true");
  await expect(shown).toHaveValue(SECRET);

  // A search neither hides the key nor jumps away without asking
  await dialog.getByLabel("Search settings").fill("history");
  await expect(shown).toBeVisible();
  const result = dialog
    .getByRole("list", { name: "Matching settings" })
    .getByRole("button")
    .first();
  await result.click();
  await warning.getByRole("button", { name: "Go Back" }).click();
  await expect(shown).toBeVisible();
  await result.click();
  await warning.getByRole("button", { name: "Discard Key" }).click();
  await expect(warning).toHaveCount(0);
  await expect(dialog.getByRole("tab", { name: "RSS" })).toHaveAttribute(
    "aria-selected",
    "true",
  );

  // It is gone, so nothing is left to warn about
  await security.click();
  await expect(shown).toHaveCount(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("does not warn once the key was copied", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await signIn(page);
  await routeBackend(page);
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "Copy", exact: true }).click();
  // Still copied after the brief "Copied" label is gone
  await expect(dialog.getByRole("button", { name: "Copied" })).toBeVisible();
  await expect(
    dialog.getByRole("button", { name: "Copy", exact: true }),
  ).toBeVisible();

  const speed = dialog.getByRole("tab", { name: "Speed" });
  await speed.click();
  await expect(speed).toHaveAttribute("aria-selected", "true");
  await expect(uncopiedWarning(page)).toHaveCount(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("does not warn after copying the key by hand", async ({ page }) => {
  await signIn(page);
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
    document.execCommand = () => false;
  });
  await routeBackend(page);
  const dialog = await createKey(page);

  await dialog.getByRole("button", { name: "Copy", exact: true }).click();
  await expect(dialog.getByRole("alert")).toContainText("Could not copy");
  await dialog.getByLabel("Newly created API key").press("ControlOrMeta+c");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("does not warn after dismissing or revoking the new key", async ({
  page,
}) => {
  await signIn(page);
  await routeBackend(page);
  const dialog = await createKey(page);
  const speed = dialog.getByRole("tab", { name: "Speed" });
  const shown = dialog.getByLabel("Newly created API key");

  const confirm = await askToRevoke(page, "userscript");
  await confirm.getByRole("button", { name: "Revoke API Key" }).click();
  await expect(shown).toHaveCount(0);
  await speed.click();
  await expect(speed).toHaveAttribute("aria-selected", "true");

  await dialog.getByRole("tab", { name: "Security" }).click();
  await dialog.getByLabel("API Key Name").fill("bot");
  await dialog.getByRole("button", { name: "Create API Key" }).click();
  await expect(shown).toBeVisible();
  await dialog.getByRole("button", { name: "Dismiss" }).click();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});
