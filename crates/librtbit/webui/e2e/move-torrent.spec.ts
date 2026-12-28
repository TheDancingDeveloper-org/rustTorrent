import { expect, Page, Route, test } from "@playwright/test";

// "Move…" in the torrent menu, against the real app shell and a routed backend
// so the requests it sends can be checked.
test.use({ baseURL: "http://127.0.0.1:3031" });

const API = "http://127.0.0.1:3030";
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "*",
  "Access-Control-Allow-Methods": "*",
};

const torrent = (id: number, name: string, extra: object = {}) => ({
  id,
  info_hash: String(id).repeat(40),
  name,
  output_folder: "/downloads",
  total_pieces: 1,
  stats: {
    state: "paused",
    error: null,
    file_progress: [],
    progress_bytes: 100,
    uploaded_bytes: 0,
    total_bytes: 100,
    finished: true,
    live: null,
    ...extra,
  },
});

type Move = { id: number; path: string };

const routeBackend = async (
  page: Page,
  torrents: ReturnType<typeof torrent>[],
  refused: number[] = [],
) => {
  const moves: Move[] = [];
  await page.route(`${API}/**`, async (route: Route) => {
    const request = route.request();
    const url = new URL(request.url());
    const reply = (json: object, status = 200) =>
      route.fulfill({ status, headers: CORS, json });
    if (request.method() === "OPTIONS") {
      return route.fulfill({ status: 204, headers: CORS });
    }
    if (url.pathname === "/auth/status") {
      return reply({ auth_enabled: false, setup_required: false });
    }
    if (url.pathname === "/torrents" && request.method() === "GET") {
      return reply({ torrents, total: torrents.length });
    }
    if (url.pathname === "/fs/browse") {
      const inMovies = url.searchParams.get("path") === "/downloads/movies";
      return reply({
        current: inMovies ? "/downloads/movies" : "/downloads",
        parent: inMovies ? "/downloads" : null,
        entries: inMovies
          ? []
          : [{ name: "movies", path: "/downloads/movies", is_dir: true }],
      });
    }
    const move = url.pathname.match(/^\/torrents\/(\d+)\/set_save_path$/);
    if (move && request.method() === "POST") {
      const id = Number(move[1]);
      moves.push({ id, path: request.postDataJSON().path });
      return refused.includes(id)
        ? reply({ human_readable: "destination already exists" }, 409)
        : reply({});
    }
    return route.abort("connectionrefused");
  });
  return moves;
};

const row = (page: Page, name: string) =>
  page.getByRole("row").filter({ hasText: name });

const openMoveDialog = async (page: Page, name: string) => {
  await row(page, name).click({ button: "right" });
  await page
    .getByRole("menu", { name: "Torrent actions" })
    .getByRole("menuitem", { name: "Move…" })
    .click();
};

test("Move… moves one torrent to the folder picked in the browser", async ({
  page,
}) => {
  const moves = await routeBackend(page, [
    torrent(1, "alpha"),
    torrent(2, "beta"),
  ]);
  await page.goto("/");
  await openMoveDialog(page, "alpha");

  const dialog = page.getByRole("dialog", { name: "Move torrent" });
  await expect(dialog.getByRole("button", { name: "Move" })).toBeDisabled();
  // Clicking inside the dialog must not close it with the menu
  await dialog.getByRole("button", { name: "Browse directories" }).click();
  await dialog.getByRole("button", { name: "movies" }).click();
  await dialog.getByRole("button", { name: "Select" }).click();
  await expect(dialog.getByLabel("Move to folder")).toHaveValue(
    "/downloads/movies",
  );
  await dialog.getByRole("button", { name: "Move", exact: true }).click();

  await expect(dialog).toBeHidden();
  expect(moves).toEqual([{ id: 1, path: "/downloads/movies" }]);
});

test("Move… moves every selected torrent and reports the ones refused", async ({
  page,
}) => {
  const moves = await routeBackend(
    page,
    [torrent(1, "alpha"), torrent(2, "beta"), torrent(3, "gamma")],
    [2],
  );
  await page.goto("/");
  await row(page, "alpha").click();
  await row(page, "beta").click({ modifiers: ["Shift"] });
  await openMoveDialog(page, "beta");

  const dialog = page.getByRole("dialog", { name: "Move 2 torrents" });
  await dialog.getByLabel("Move to folder").fill("/downloads/films");
  await dialog.getByRole("button", { name: "Move", exact: true }).click();

  await expect(dialog.getByText("Failed to move 1 torrent")).toBeVisible();
  await expect(
    dialog.getByText("beta: destination already exists"),
  ).toBeVisible();
  expect(moves.sort((a, b) => a.id - b.id)).toEqual([
    { id: 1, path: "/downloads/films" },
    { id: 2, path: "/downloads/films" },
  ]);
});

test("Move… works from the card view", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 900 });
  const moves = await routeBackend(page, [torrent(1, "alpha")]);
  await page.goto("/");
  await page.getByText("alpha").click({ button: "right" });
  await page.getByRole("menuitem", { name: "Move…" }).click();

  const dialog = page.getByRole("dialog", { name: "Move torrent" });
  await dialog.getByLabel("Move to folder").fill("/downloads/films");
  await dialog.getByLabel("Move to folder").press("Enter");

  await expect(dialog).toBeHidden();
  expect(moves).toEqual([{ id: 1, path: "/downloads/films" }]);
});

test("a running move and a failed one are shown", async ({ page }) => {
  await routeBackend(page, [
    torrent(1, "alpha", {
      moving: {
        destination: "/downloads/films",
        total_bytes: 200,
        moved_bytes: 50,
      },
    }),
    torrent(2, "beta", { move_error: "error creating file" }),
  ]);
  await page.goto("/");

  await expect(row(page, "alpha")).toContainText("Moving 25%");
  await expect(row(page, "alpha")).toContainText(
    "Moving 25% to /downloads/films",
  );
  await expect(row(page, "beta")).toContainText(
    "Move failed: error creating file",
  );

  // Card view
  await page.setViewportSize({ width: 800, height: 900 });
  await page.reload();
  await expect(page.getByText("Moving 25% to /downloads/films")).toBeVisible();
  await expect(
    page.getByText("Move failed: error creating file"),
  ).toBeVisible();
});

// The same outside-click handling closed the menu's delete dialog.
test("a click inside the delete dialog does not close it", async ({ page }) => {
  await routeBackend(page, [torrent(1, "alpha")]);
  await page.goto("/");
  await row(page, "alpha").click({ button: "right" });
  await page.getByRole("menuitem", { name: /^Delete/ }).click();

  const dialog = page.getByRole("dialog", { name: "Delete torrent" });
  await dialog.getByLabel("Also delete downloaded files").click();
  await expect(
    dialog.getByLabel("Also delete downloaded files"),
  ).toBeChecked();
});
