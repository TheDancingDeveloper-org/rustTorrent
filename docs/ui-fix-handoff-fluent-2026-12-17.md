# rustTorrent desktop (Fluent) fix handoff — 2026-12-17

Work packages for the findings in
[`ui-audit-fluent-2026-12-17.md`](ui-audit-fluent-2026-12-17.md). Each package
owns its files **exclusively**, so packages can run in parallel once their
dependencies have landed. Paths are relative to `crates/rtbit-fluent/src/`.

| WP | Title | Findings | Exclusive files | Depends on |
|----|-------|----------|-----------------|------------|
| WP-A | Modal and form primitives | P1-1, P2-1, P1-8 (height); basis for P0-1 and P1-2 | `widgets/modal.rs`, `widgets/form.rs` (new), `widgets/mod.rs` | — |
| WP-B | Main screen | P0-1, P1-1, P1-3, P1-4, P2-4, P3-1, P3-2, P3-3, P3-5, P3-6 | `screens/main_screen.rs`, `screens/detail.rs` | WP-A for the dialog; the rest can start at once |
| WP-C | Shell, palette and sidebar | P1-2 (palette), P1-6, P1-7 (sidebar), P2-3, P2-5 | `shell.rs`, `widgets/command_palette.rs`, `widgets/sidebar.rs` | — |
| WP-D | Add dialog | P1-8, P1-7 (chips), P2-2, Enter handling | `screens/add_dialog.rs` | WP-A |
| WP-E | Small dialogs and Connect | P1-2 (dialogs), P1-8, P2-2, Enter handling | `screens/limits_dialog.rs`, `screens/category_dialog.rs`, `screens/bulk_edit_dialog.rs`, `screens/torrent_edit_dialog.rs`, `screens/connect.rs` | WP-A |
| WP-F | Status bar | P1-5, P1-7 (segments), P3-4 (popover) | `widgets/status_bar.rs` | — |
| WP-G | Settings and RSS | P1-8, P2-2, P3-4, RSS Enter handling | `screens/settings.rs`, `screens/desktop_settings.rs`, `screens/rss.rs` | WP-A |
| WP-H | Regression pass and capture | verification | `examples/visual_fixture.rs`, `design/audits/<date>-fluent/` | WP-B … WP-G, WP-I |
| WP-I | Adopt the new fluent-gpui rev | F-1 … F-7 | workspace `Cargo.toml`, `Cargo.lock` | FG-1, FG-2 |

In the `fluent-gpui` repository:

| WP | Title | Findings | Depends on |
|----|-------|----------|------------|
| FG-1 | Contrast, scrim and motion | F-1, F-2, F-7 | — |
| FG-2 | UIA names, caption hit-testing and Tab stops | F-3, F-4, F-5, F-6 | — |

**Do P0-1 first.** If WP-A will take a while, ship a small fix in
`main_screen.rs` alone: stop taking Enter while Cancel has focus.

## Done when

Unit tests belong in each package, next to the code. All keyboard checks start
from a freshly opened window without using the mouse.

- **WP-A:** a modal takes focus on open, traps Tab, stops keys reaching the
  window behind, and restores focus on close. Enter goes to a focused button
  first. The card never exceeds the window; its title and buttons stay visible
  while the body scrolls. UIA shows a named dialog.
- **WP-B:**
  - Enter and Space on Cancel send no request. The test around `:4292` is
    updated, and one covers each button with the delete-files switch on and off.
  - A render during a poll does not lose that poll's result.
  - Click then Down shows one torrent in the pane, and edits go to that one.
  - At 860x560 nothing in the detail pane overlaps.
- **WP-C:** opening the palette and typing filters at once; Esc closes it; the
  selection stays in view; every palette id has a test. Every sidebar row is
  reachable by keyboard and named in UIA, and rows keep 32px and scroll.
  `main_screen.rs:2129` builds the sidebar items: keep that interface, or agree
  the change with WP-B.
- **WP-D:** title and buttons visible at 1280x800 and 860x560; all fields,
  switches and chips named.
- **WP-E:** focus starts in the first field, Esc closes, and all five files use
  the shared field helper.
- **WP-F:** "5 mb" shows an error and sends nothing; blank still means
  unlimited; units match the torrent dialogs.
- **WP-G:** all fields and switches named; choice groups expose their selection;
  speed units match the torrent dialogs, with the stored value unchanged.
- **WP-H:** repeat the captures and the UIA check on Windows with a release
  build. Also cover what this audit did not: Narrator, high contrast, the snap
  flyout, monitors with different scaling, and a real daemon.
