# rustTorrent web UI fix handoff — 2026-12-17

Work packages for the findings in
[`ui-audit-2026-12-17.md`](ui-audit-2026-12-17.md). Each package owns its
files **exclusively**: no two packages edit the same file, so they can run in
parallel once their dependencies have landed. Paths are relative to
`crates/librtbit/webui/src/`.

WP-A (primitives and tokens) lands first. Everything that adopts a primitive
depends on it.

| WP | Title | Findings | Exclusive files | Depends on |
|----|-------|----------|-----------------|------------|
| WP-A | Primitives and tokens | P3-1, P3-2, P3-4, P2-2, part of P2-3 | `globals.css`, `components/forms/FormInput.tsx`, `components/forms/Field.tsx` (new), `components/buttons/Button.tsx`, `components/buttons/IconButton.tsx`, `components/Spinner.tsx`, `helper/statusContrast.test.mjs` | — |
| WP-B | Auth and RSS forms | P1-1 | `components/auth/LoginPage.tsx`, `components/auth/SetupPage.tsx`, `components/RSSPage.tsx` | WP-A |
| WP-C | Torrent menu and row touch path | P1-2 (menu), P1-4, P2-3 (menu icons), P2-6 | `components/TorrentContextMenu.tsx`, `components/compact/TorrentTableRow.tsx`, `components/ProgressBar.tsx` | WP-A |
| WP-D | Logs | P1-2 (filter), P1-3, P2-3 (logs) | `components/LogLine.tsx`, `components/LogStream.tsx`, `components/modal/LogStreamModal.tsx` | WP-A |
| WP-E | Sidebar filters and Indexarr | P1-2 (filters, search), P2-3 (badges), P2-5 | `components/compact/CategoryFilter.tsx`, `components/compact/TagFilter.tsx`, `components/IndexarrBrowse.tsx` | WP-A |
| WP-F | Polling | P2-1 | `components/Footer.tsx`, `components/StatisticsPage.tsx`, `components/compact/TrackerFilter.tsx`, `hooks/useTorrentLimits.ts`, `hooks/usePolling.ts` (new) | — |
| WP-G | Toolbar, lazy loading, layout | P2-7, P3-3, P3-5 | `components/Toolbar.tsx`, `components/RootContent.tsx`, `components/buttons/MagnetInput.tsx`, `components/compact/DetailPane.tsx`, `components/compact/CompactLayout.tsx` | WP-A |
| WP-H | Regression guards and capture | verification | `e2e/audit-regressions.spec.ts`, `design/audits/<date>/` | WP-B … WP-G |

Order: **WP-A** and **WP-F** start at once (WP-F touches no primitive). After
WP-A lands, **WP-B, WP-C, WP-D, WP-E, WP-G** run in parallel. **WP-H** runs
last on a host where Playwright's Chromium starts.

Two cross-package edits need care:

- `RSSPage.tsx` holds a raw `setInterval` (P2-1, `:570`). It belongs to WP-B,
  not WP-F; WP-B moves it to `usePolling` once WP-F has landed, or to
  `customSetInterval` directly if WP-F is not in yet.
- `IndexarrBrowse.tsx:152` likewise belongs to WP-E.

## WP-A — Primitives and tokens

- Add `components/forms/Field.tsx`: label + control + optional hint/error,
  id from `useId()`, `htmlFor` wired, `aria-describedby` for the hint and
  error. Export a `TextInput` (and `NumberInput` with a unit suffix slot) that
  carries the shared input classes, so the ~20 local `inputCls` copies can go.
- `Button`: replace `text-white` / `hover:bg-red-600` in the danger variant
  with `text-on-primary` / `hover:bg-error-bg/90`; add a `size="sm"` that
  covers what `btnSmCls` and `toolbarIcon*` do today, so WP-G can drop them.
- `globals.css`: two radius tokens (control, surface); fix
  `--color-tertiary` (slate-600 light) or alias it to secondary; add
  `--color-log-*` only if the status tokens do not cover a level; add
  Indexarr category tokens (movie, tv, music, ebook, game) in light and dark.
- `Spinner`: a `size="xs"` variant usable inline in buttons.
- `statusContrast.test.mjs`: assert text and tertiary on every surface,
  including sunken, at 4.5:1.
- Checks: `npm test`, `npx tsc --noEmit`, `npm run lint`.

## WP-B — Auth and RSS forms

- Move every input in `LoginPage`, `SetupPage` and both `RSSPage` forms to
  `Field` + `TextInput`. Keep `autoComplete`, `required` and `autoFocus`.
- RSS: replace the raw `setInterval` at `:570` (see above).
- Done when: every input has an accessible name equal to its visible label,
  and clicking a label focuses its input.

## WP-C — Torrent menu and row touch path

- `TorrentContextMenu`: `aria-label` and a visible unit on the four limit
  inputs (`:731`, `:739`, `:775`, `:784`); `aria-label` on the new tag and
  category inputs (`:838`, `:901`); play/pause icons onto status tokens
  (`:585`, `:597`).
- `TorrentTableRow`: a "More actions" `IconButton` per row, shown for coarse
  pointers and on row hover/focus, opening the same menu; long-press opens it
  too. Progress fill onto `bg-primary-bg` to match cards (P2-6).
- `ProgressBar`: `transition-[width] motion-reduce:transition-none`.
- Done when: a touch user at `lg`+ can open the menu from a table row, and
  the existing `mock-ui.spec.ts` menu tests still pass.

## WP-D — Logs

- `LogLine`: map levels to `text-error`, `text-warning`, `text-success`,
  `text-accent-download`, `text-secondary`; remove raw palette classes; text
  at least 12px (`text-xs`).
- `LogStream`: `aria-label="Filter log lines (regular expression)"` on the
  filter.
- Done when: every level colour is at least 4.5:1 on the log background in
  both themes (add the pairs to `statusContrast.test.mjs` through WP-A, or a
  local test here).

## WP-E — Sidebar filters and Indexarr

- `aria-label` on the new-category and new-tag inputs and the Indexarr
  search.
- Indexarr category badges onto the WP-A category tokens.
- Replace both hand-rolled spinners (`:591`, `:650`) with `Spinner size="xs"`.
- Move the recent-items poll at `:152` to `usePolling`/`customSetInterval`.

## WP-F — Polling

- Add `hooks/usePolling.ts` over `helper/customSetInterval` (backs off while
  the tab is hidden, clears on unmount).
- Use it in `Footer`, `StatisticsPage`, `TrackerFilter` and
  `useTorrentLimits`.
- Done when: `grep -rn "setInterval(" src --include=*.tsx --include=*.ts`
  shows only `customSetInterval` and tests (after WP-B and WP-E too).

## WP-G — Toolbar, lazy loading, layout

- `Toolbar`: drop `toolbarIcon*` for `IconButton`/`Button size="sm"`;
  tooltips "Switch to light theme"/"Switch to dark theme" and "Log out".
- `MagnetInput`: one name for the add flow across button and modal title.
- `RootContent`: `lazy()` the config modal and log stream modal behind their
  open actions, inside the existing `LazyRouteBoundary`.
- `DetailPane`/`CompactLayout`: collapse the pane to a one-line hint when no
  torrent is selected.

## WP-H — Regression guards and capture

- Extend `e2e/audit-regressions.spec.ts`: every visible input has an
  accessible name (covers P1-1, P1-2); table rows expose a "More actions"
  button on a coarse pointer (P1-4).
- Re-take the screenshot set with `AUDIT_CAPTURE_DIR=… npx playwright test
  audit-capture` into `design/audits/<date>/`, and write the verification
  doc. Compare against `design/audits/2026-12-17/`, the capture before these
  fixes. Add mock log data so the `06-logs` views show log lines (P1-3).

## For every package

- Run `npm test`, `npx tsc --noEmit` and `npm run lint` in
  `crates/librtbit/webui`, plus `npx playwright test` where a browser starts.
- Don't spell the upstream client's brand name in code (see `CLAUDE.md`).
- One package per worker; edit only the files in your row.
