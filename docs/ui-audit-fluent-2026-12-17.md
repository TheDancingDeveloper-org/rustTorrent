# rustTorrent desktop (Fluent) UI audit — 2026-12-17

Phase 1 (GUI audit) of the repo polish pass for the native desktop client,
using the native form of the `impeccable audit` method. It is the companion to
the web UI audit of the same date. Review only: no product code changed.

Scope: `crates/rtbit-fluent` at `main` `32f40d5`, and the `fluent-gpui` design
system at the pinned rev `a7ba5dd` where the cause is there. Paths are relative
to `crates/rtbit-fluent/src/` unless they say otherwise.

## Method: what was live and what was static

- **Live, on Windows 11.** A native MSVC **debug** build ran against a local
  mock daemon, through a throwaway variant of `examples/visual_fixture.rs`
  (not committed) that logs requests and opens chosen screens. Input was sent
  as window messages to that window only.
- **Accessibility tree.** Names, roles and focusability were read through UI
  Automation (UIA), which is what Narrator uses. Narrator itself was not run.
- **Contrast.** Calculated from the theme's token values.
- **Static.** Findings marked *source* come from reading code and were not
  reproduced on screen.
- **Not checked:** a real daemon, Narrator, high contrast, moving between
  monitors with different scaling, the snap flyout, tray behaviour, the
  bulk-edit dialog on screen, release-build performance, and the crate's unit
  tests and clippy. The design detector does not apply to native apps.

The screenshots are in `design/audits/2026-12-17-fluent/`: seven screens at
1280x800 and 860x560 in both themes, `scale/` at 125% and 150% (simulated with
`WM_DPICHANGED`), and `evidence/` for individual findings. Settings and Autobrr
show a "daemon is not set up" banner and empty values because the mock does not
serve those routes. That is not a finding.

## Audit health score

| # | Dimension | Score | Key finding |
|---|-----------|-------|-------------|
| 1 | Accessibility | 1 | The sidebar is absent from UIA and the Tab order; inputs and switches have no names |
| 2 | Performance | 3 | 200 rows scroll without visible trouble; debug build only, not profiled |
| 3 | Appearance and theming | 3 | Semantic tokens nearly everywhere; placeholder and accent-pill contrast fail |
| 4 | Platform conformance | 1 | Dialog keyboard handling is unsafe: Enter on Cancel removes the torrent |
| 5 | Adaptivity | 2 | Scales well at 125% and 150%, but the Add dialog does not fit the default window |
| **Total** | | **10/20** | **Acceptable** (significant work needed; fix P0-1 first) |

### Implementation integrity verdict

**Pass on appearance, fail on behaviour.** It looks like one coherent Fluent
app in both themes. The drift is under the surface: dialogs, the sidebar, form
fields, the command palette and some switches are built from raw `div`s beside
design-system controls that already supply focus, names and roles.

## Executive summary

- **10/20, Acceptable.** 1 P0, 8 P1, 5 P2, 6 P3, and 7 items for `fluent-gpui`.
- Top issues:
  1. Enter removes the torrent even when Cancel has focus (P0-1).
  2. Dialogs do not take or hold focus, so keys reach the torrent behind them
     (P1-1, P1-2).
  3. The detail pane can show two torrents at once (P1-4).
  4. An unreadable speed limit is applied as "unlimited" (P1-5).
  5. The sidebar cannot be reached by keyboard or screen reader (P1-7).
- Next: land WP-A and WP-B from the
  [handoff](ui-fix-handoff-fluent-2026-12-17.md), then the rest in parallel.

## P0 — Blocking

### P0-1 Enter confirms removal while Cancel has focus

- **Location:** `screens/main_screen.rs:2359` and `:2528`
- **Category:** Platform conformance
- **Evidence:** live. With Cancel visibly focused, Enter sent
  `POST /torrents/3/forget` (`evidence/p0-1-cancel-focused.png`).
- **Impact:** the key that should back out removes the torrent. *Source:* with
  "Also delete downloaded files" on, the same path starts the job that deletes
  the files.
- **Cause:** `capture_key_down` takes Enter before the focused button sees it.
- **Standard:** Windows dialogs: Enter activates the focused button. WCAG 3.2.
- **Recommendation:** let a focused button handle Enter. Use the default action
  only when focus is not on a button, and give Cancel the initial focus here.
  The existing test at `:4292` presses Enter straight after opening and must
  change with it.
- **Also (*source*):** the same capture is in `add_dialog.rs:984`,
  `bulk_edit_dialog.rs:160`, `category_dialog.rs:251`, `limits_dialog.rs:196`,
  `torrent_edit_dialog.rs:164` and `rss.rs:708`.
- **Suggested command:** `/impeccable harden`

## P1 — Major

### P1-1 Keys pass through the remove dialog

- **Location:** `screens/main_screen.rs:2303`, `:2528`; `widgets/modal.rs:19`
- **Category:** Accessibility
- **Evidence:** live. Space on Cancel closed the dialog **and** sent
  `POST /torrents/3/pause`. The first several Tab stops are controls behind it.
- **Impact:** one key press does two things, the second unseen.
- **Standard:** WCAG 2.4.3; modal dialogs contain focus.
- **Recommendation:** a focus scope in the shared modal that takes focus, traps
  Tab, stops key events, and restores focus on close.
- **Suggested command:** `/impeccable harden`

### P1-2 Overlays open without keyboard focus

- **Location:** `shell.rs:753`; `widgets/command_palette.rs`;
  `screens/category_dialog.rs`, `limits_dialog.rs`, `torrent_edit_dialog.rs`
- **Category:** Platform conformance
- **Evidence:** live.
  - Palette: typing does nothing, Space pauses the torrent behind it, and Esc
    closes the detail pane instead. After a click into its input, typing works,
    but holding Down moves the selection out of view without scrolling.
  - New category: typed text is lost and Esc does not close it.
  - Torrent limits and Set location, opened from the palette: Esc does not
    close them.
- **Impact:** a keyboard feature needs the mouse before it works.
- **Recommendation:** move focus to the first field on open, as the Add dialog
  already does. Replace the palette with `fluent-gpui`'s `CommandPalette`, or
  focus its input and scroll to the selection.
- **Suggested command:** `/impeccable harden`

### P1-3 The status bar can stay at "0 torrents, 0 B/s"

- **Location:** `screens/main_screen.rs:1114` (`apply_to_status`)
- **Category:** Performance (state correctness)
- **Evidence:** live. Still at zero 10 s after connecting with three torrents,
  at mock delays of 0, 20, 60 and 150 ms. It is a race: some zero-delay runs
  were right. It is visible in several of the captures.
- **Cause:** starting a load bumps the generation. A render during the load
  records it as applied, so the finished result with the same number is skipped.
- **Impact:** wrong totals in the main status surface. *Source:* the same skip
  loses live detail figures and the poll diff that raises desktop
  notifications; notifications were not tested.
- **Recommendation:** record the generation only when a ready value for it was
  applied. Add a test that renders while loading.
- **Suggested command:** `/impeccable harden`

### P1-4 The detail pane mixes two torrents

- **Location:** `screens/main_screen.rs:965` (`move_selection`), `:1137`
- **Category:** Platform conformance (state correctness)
- **Evidence:** live. Click a row, then press Down: the pane shows Ubuntu's
  state, progress and size beside Debian's name, hash and path
  (`evidence/p1-4-mixed-detail.png`).
- **Cause:** arrow keys move the selection and its live figures but never load
  the new torrent's detail.
- **Impact:** wrong information. *Source:* edits in the detail tabs would go to
  the previously loaded torrent.
- **Recommendation:** send every selection change through one function that
  updates the pane, and ignore live figures for any other torrent id.
- **Suggested command:** `/impeccable harden`

### P1-5 An unreadable speed limit is applied as unlimited

- **Location:** `widgets/status_bar.rs:170` (`apply_limits`)
- **Category:** Platform conformance (error handling)
- **Evidence:** live. "5 mb" in the Download box and Apply sent
  `"download_bps":null`, closed the popover and showed no error.
- **Cause:** `parse::<u32>().ok()` treats a parse failure like a blank box.
- **Impact:** someone trying to limit a connection silently removes the limit.
  The field is in raw bytes per second, which makes the mistake likely.
- **Standard:** WCAG 3.3.1 Error Identification.
- **Recommendation:** only blank means unlimited. Otherwise keep the popover
  open with an error. Use KiB/s, as the torrent dialogs do (P3-4).
- **Suggested command:** `/impeccable harden`

### P1-6 Palette filter commands do nothing

- **Location:** `shell.rs:797`–`801`, `:912`
- **Category:** Platform conformance
- **Evidence:** live for "Live" (`evidence/p1-6-live-filter.png`); *source* for
  the others.
- **Cause:** `"live"`, `"paused"` and `"initializing"` are compared with
  capitalised labels, and `"stopped"` matches no label. Only "All" works.
- **Recommendation:** pass `StatusFilter` values, not strings, and drop or map
  "stopped". Test every palette id.
- **Suggested command:** `/impeccable harden`

### P1-7 The sidebar is missing from UIA and the Tab order

- **Location:** `widgets/sidebar.rs`; `widgets/status_bar.rs:265`
- **Category:** Accessibility
- **Evidence:** live UIA tree. Navigation, filters, categories, tags and
  trackers do not appear at all. Nor do the speed-limit and alt-speed segments
  of the status bar. *Source:* the Add dialog's category and tag chips
  (`add_dialog.rs:636`, `:914`) use the same raw `div` pattern.
- **Impact:** filters cannot be used from the keyboard or a screen reader.
- **Standard:** WCAG 2.1.1, 4.1.2.
- **Recommendation:** use `NavView`, or add role, name, selected state, focus
  and arrow keys in `widgets/sidebar.rs`. Use design-system buttons for the
  status segments and `ToggleButton` for the chips.
- **Suggested command:** `/impeccable harden`

### P1-8 Inputs and switches have no names, and the Add dialog does not fit

Two separate defects that share a file and a fix.

- **Location:** local `field()` copies at `add_dialog.rs:806`,
  `bulk_edit_dialog.rs:74`, `category_dialog.rs:145`, `connect.rs:646`,
  `limits_dialog.rs:143`; switches at `add_dialog.rs:788`, `settings.rs` about
  `:1730`, and five in `desktop_settings.rs` from `:291`; `widgets/modal.rs:39`
- **Category:** Accessibility; Adaptivity
- **Evidence:** live.
  - Every edit box checked in Connect, Add and Settings, the filter box, the
    palette input and the switches have an empty UIA name.
  - Add dialog: at the default 1280x800 the title is cut off at the top and
    Cancel/Add at the bottom (`add-dialog-default-*.png`). At 860x560 the
    magnet field and the buttons are out of view.
- **Cause:** labels are loose text; `modal::card` has no maximum height.
- **Standard:** WCAG 1.3.1, 4.1.2, 1.4.10.
- **Recommendation:** the design system's `Field`, `.accessible_name` and
  `.label`. Cap the card at the window height, scroll the body, and pin the
  title and buttons.
- **Suggested command:** `/impeccable adapt`

## P2 — Minor

| ID | Location | Finding | Fix | Command |
|----|----------|---------|-----|---------|
| P2-1 | `widgets/modal.rs` | Dialogs have no dialog role, name or message text in UIA, and the controls behind stay exposed (WCAG 4.1.2) | Build on the design system's `Dialog` or add the role, name and description | `/impeccable harden` |
| P2-2 | `screens/settings.rs:1560`–`1720`, `category_dialog.rs`, `add_dialog.rs` | Choice groups show the selection only by accent colour; UIA sees plain buttons (WCAG 1.4.1, 4.1.2) | `RadioGroup`, or `ToggleButton` with a pressed state | `/impeccable harden` |
| P2-3 | `widgets/sidebar.rs:121` | Rows squash from 32px to about 22px instead of scrolling, already at the default size; the active pill sits off centre | Probably a missing `flex_none` on rows; let the sidebar scroll | `/impeccable layout` |
| P2-4 | `screens/main_screen.rs:128`, `screens/detail.rs:1221` | The detail pane is a fixed 260px. At 860x560, Progress text runs into "Info hash", values clip at the right, and the columns after Down are cut off | Resizable height with a limit; one column when narrow; horizontal scroll or column priority | `/impeccable adapt` |
| P2-5 | `widgets/sidebar.rs:26` and theme | Light-theme muted text is 4.48:1 on surface and 4.22:1 on dim (WCAG 1.4.3 needs 4.5:1) | Use the secondary text token for counts and headings | `/impeccable colorize` |

## P3 — Polish

| ID | Location | Finding | Command |
|----|----------|---------|---------|
| P3-1 | `main_screen.rs:1075` | Matches `"return"`, but gpui sends `"enter"`, so the branch never runs | `/impeccable polish` |
| P3-2 | `main_screen.rs:2641` | The table wrapper is an extra Tab stop with no visible focus | `/impeccable polish` |
| P3-3 | `main_screen.rs:2240` | "+ New category" shows a plus icon and a plus in the text | `/impeccable polish` |
| P3-4 | `settings.rs:2256`–`2299`, `status_bar.rs` | Speed limits in raw B/s here, KiB/s in the torrent dialogs | `/impeccable clarify` |
| P3-5 | `main_screen.rs:2303` | Remove uses the accent style, not a danger style | `/impeccable clarify` |
| P3-6 | `main_screen.rs` | The empty state is only "No torrents yet.", with no Add action | `/impeccable onboard` |

## Items for fluent-gpui

These need fixes in the design system, then a new pinned rev here.

| ID | Priority | Finding |
|----|----------|---------|
| F-1 | P2 | Placeholder contrast: 1.88:1 and 1.65:1 in light, 2.44:1 and 2.65:1 in dark |
| F-2 | P2 | The dark accent pill is 2.45:1 on surface and 1.92:1 on a selected row (WCAG 1.4.11 needs 3:1) |
| F-3 | P2 | `MenuBar`, `DataGrid`, its rows and `ProgressBar` have no UIA name |
| F-4 | P2 | `WM_NCHITTEST` returns `HTCLIENT` over minimise, maximise and close. Windows offers the snap flyout when maximise reports `HTMAXBUTTON`, so hovering probably does not show it; the flyout itself was not tested |
| F-5 | P3 | Menu items are exposed with the mnemonic marker: "&File", "&Edit" |
| F-6 | P3 | Caption buttons are Tab stops |
| F-7 | P3 | The About dialog uses a white scrim (app dialogs use black), and a search found no reduced-motion support |

## Patterns

- **Hand-built controls beside finished ones.** Most accessibility findings
  disappear when the app uses `Field`, `NavView`, `Dialog`, `RadioGroup` and
  `ToggleButton`.
- **Each dialog writes its own Enter and Esc handling.** Seven copies, the same
  defect. One modal primitive should own focus and keys.
- **Strings where types would do.** The palette filters and the `"return"` key
  both failed without an error.

## What works well

- Semantic theme tokens nearly everywhere; light and dark are both coherent.
- The torrent table has Grid semantics, a clear focus ring, and Home, End and
  arrow keys that keep the selection in view.
- Toolbar buttons and detail tabs are named. Shortcuts are shown in menus.
- Status badges pass contrast in both themes (4.79:1 to 10.13:1).
- Layout is clean at 125% and 150%.

## Recommended actions

1. **P0** `/impeccable harden`: Enter and focus in dialogs (P0-1, P1-1, P1-2).
2. **P1** `/impeccable harden`: wrong state and silent failures (P1-3 to P1-6).
3. **P1** `/impeccable harden`: sidebar and names (P1-7, P1-8).
4. **P1** `/impeccable adapt`: dialog height, then the detail pane (P1-8, P2-4).
5. **P2** `/impeccable layout`, `/impeccable colorize`: sidebar rows, muted text.
6. **Last** `/impeccable polish`, then repeat the audit.
