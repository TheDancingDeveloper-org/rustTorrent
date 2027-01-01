# Changelog

All notable changes to rustTorrent are recorded here. The full release notes for
each tag are in `docs/releases/<tag>.md`.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions before 1.0 may include breaking changes between pre-releases; the
upgrade notes in each release describe what to back up and check.

## [Unreleased]

## [0.2.0] - 2027-01-01

### Added

- API key management to the web UI: create, copy, list and revoke keys under Settings → Security. ([#467](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/467), [`2696b75`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/2696b756c33a756304eeb885c591e4d53aa386d3), [`ea0cb4f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/ea0cb4f7bd4a88d2a7c664ffa99d9bba5ab262ed))
- The web UI warned before closing Settings or switching tabs discarded a newly created API key that had not been copied. ([#495](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/495), [`6c39179`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/6c3917927eb8bb6aca2b5fd58318cb8dee4c943d))
- A message next to the RSS Items filter when a `/regex/` or `-/regex/` is invalid, too long or potentially slow and is searched as literal text instead. ([#494](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/494), [`138257f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/138257f68576b6d9dd8d5e06527535fa685ec1c1))
- A way to search the RSS Items filter for text starting with `-` or `/`, by quoting it (`"-foo"`) or using a backslash (`\-foo`, `\/foo\/`). ([#494](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/494), [`138257f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/138257f68576b6d9dd8d5e06527535fa685ec1c1))
- A `:nightly` container image, built from `main` once a day when there are changes. ([#513](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/513), [`8744387`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/87443874faf8d73257259afa6951ee8850119d0d))
- Tracked RSS series: follow a show by name, quality and release group, see which stored feed items match, and catch up on the episodes you do not have yet. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`419d9df`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/419d9dfa34d279289b2a8c11c203787df93091d5), [`5510865`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/55108652b6be9b2dd027d6429f8748c661dc4b3d))
- Webhook, Pushover and Pushbullet notifications for downloads started by RSS; saved keys and webhook addresses are never shown again. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`871a996`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/871a996ea123cb4f94362bf54054b6b50500532f))
- Sorting and a search field to the RSS page. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`26a1562`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/26a1562386b627a9becc74d439a367da57ac36cd), [`d373759`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/d3737592c04e6ac3751e49c3d49c7ecb5bfbc32b))
- Recognition of more episode names in RSS titles, such as `Show - 47`, `Show S2 - 12`, `EP22` and `S02 E05`, and of show names in any script. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`6abd1c3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/6abd1c3f8e2b706c04ae0492911c8440fcc8e3aa), [`c1629d3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/c1629d3a99e81a16fc241f207dfa7037a4636748))
- Per-series destination path overrides with `{show}`, `{season}`, and `{season_padded}` templates, remembered series form defaults, and folder autocomplete in the RSS Series modal. ([#470](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/470), [`8da9db4`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8da9db47fdf51f455d22d0d82ac6fb8b0b2593ff))
- Multi-term AND matching, `-term` exclusions, and `/regex/` (or `-/regex/`) patterns to the RSS Items filter box. ([#471](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/471), [`228bfee`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/228bfeea6ef56dfaf28ad56d0919534e3a502bdb), [`afe9f00`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/afe9f00636895856e63e3068331e6f4f658b0fd5), [`be71e11`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/be71e11f82b222476e088d41677ad4d361429462))
- The web UI gained a Move action in the torrent context menu with progress and error reporting. ([#461](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/461), [`8b10bc3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8b10bc3c489ef9b1d24e6decdfc1696213e4a401), [`4e2e07a`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/4e2e07aa713228d12bb8372541d3f38fc0ebd89a), [`790a56b`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/790a56beb3a0587f5bc436c55a6c719ac546de6e))
- Speed settings accept Mbps as well as bytes per second. ([#437](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/437), [`bf9323e`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/bf9323ea0cf135208973137a428d5660df1474d8), [`44e1ad4`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/44e1ad44faae5d89c8d837939a51924fcb016a8a))
- RSS series can be imported from FlexGet YAML or added in batches by name. ([#477](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/477), [`7424d8b`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/7424d8ba60cceb309af2fc6787a22e0afafaeabe), [#509](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/509), [`1101561`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1101561958a8bece584d73cea9657ef8c91a219d), [`daea1f9`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/daea1f9a3fb23567a85dc37522488fc92db506c7), [`75d6aea`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/75d6aea832da6a5b0a0a493c432bfbfe3ff79ea8))

### Changed

- Revoking an API key in the web UI stopped happening on a single click and required confirmation in a dialog that names the key. ([#495](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/495), [`6c39179`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/6c3917927eb8bb6aca2b5fd58318cb8dee4c943d))
- Raised the minimum Rust version for building rustTorrent from source to 1.101.0. [PR #484](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/484) · [Commit](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/b37785d010fd6a7bfdd6c7dad22f27e5775f06bd).
- Existing RSS rules that skip episodes already downloaded now also do so for titles like `Name - 12`, of which they used to download every release. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`1658c91`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1658c91270fdae348e5fa2a393f204c6fd617211), [`c1629d3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/c1629d3a99e81a16fc241f207dfa7037a4636748))
- CI and compatibility checks now run on GitHub-hosted Ubuntu runners. ([#478](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/478), [`26f0feb`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/26f0feb7dd51fc68fd051b0dae4483d6664c753f), [`cedc3ba`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/cedc3ba47749e3551b87ac6137a3fcb52a778aed))
- The desktop client upgraded to fluent-gpui 4.1. ([#487](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/487), [`9303172`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/9303172a7c0c0e05113ba7cda95ba824ec0ee9ea), [`77af183`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/77af1839c39958b413ae9e37b5f309afd873a369), [`db4f385`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/db4f385cc415f4502188a1281737180891ea4fd9))
- Text logs use the format YYYY-MM-DD HH:MM:SS LEVEL target: message. ([#510](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/510), [`04c9b4f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/04c9b4f50b06b4c277b0f9f926520c4c8e6be3a0))

### Fixed

- The RSS Items filter misreading a leading apostrophe (`'90s kids don't`) and a slash inside a regex character class (`/[a/b]/`). ([#494](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/494), [`138257f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/138257f68576b6d9dd8d5e06527535fa685ec1c1))
- More slow `/regex/` patterns in the RSS Items filter that could freeze the browser tab. ([#494](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/494), [`138257f`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/138257f68576b6d9dd8d5e06527535fa685ec1c1))
- The web UI stopped leaving “Also delete downloaded files” checked after dismissal and hiding the reason for a failed removal. [PR #480](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/480) · [Commit](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/6799feae56647e17e9f0c0e6d89ce47d2c7eef81).
- RSS rules mixed up the episodes of shows with a word starting with "s" in their name and of releases with a `[Group]` prefix, and missed duplicates between differently punctuated titles. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`1658c91`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1658c91270fdae348e5fa2a393f204c6fd617211), [`c1629d3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/c1629d3a99e81a16fc241f207dfa7037a4636748))
- RSS feeds that put spaces around a magnet link, or only an info hash in the item ID, can be downloaded from, and the size in a magnet link is shown. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`349cfc7`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/349cfc79e34fc6360fa99389b205749d44522341))
- The same RSS episode is no longer added twice when the feed check, catch-up and a manual download run at once. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`1658c91`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1658c91270fdae348e5fa2a393f204c6fd617211), [`c1629d3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/c1629d3a99e81a16fc241f207dfa7037a4636748))
- Renaming an RSS feed to an invalid or already used name no longer deletes the feed. ([#430](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/430), [`8babd2c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8babd2c594f50216bca3bfce8440f600bcf876a1), [`1658c91`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1658c91270fdae348e5fa2a393f204c6fd617211))
- The web UI keeps your chosen light or dark theme after a page reload. ([#465](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/465), [`7bf59a8`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/7bf59a8ab616ed731a4489e7e32bb3aaa78db6d3), [`1e19089`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/1e190896c7a6f26dd9aca8971286a7c6c3a86f15))
- Restored drag-to-snap and double-click to maximise or restore from the Windows title bar. ([fluent-gpui #114](https://github.com/thedancingdeveloper/fluent-gpui/pull/114), [31c9fcc](https://github.com/thedancingdeveloper/fluent-gpui/commit/31c9fcc2c46b00327f519b67f11977ef69ab60c9)). ([#487](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/487), [`9303172`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/9303172a7c0c0e05113ba7cda95ba824ec0ee9ea), [`77af183`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/77af1839c39958b413ae9e37b5f309afd873a369), [`db4f385`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/db4f385cc415f4502188a1281737180891ea4fd9))
- The HTTP API starts before saved torrents finish restoring, so the web UI can load during restoration. ([#399](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/399), [`acef90e`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/acef90ea047ad92d39cb9604cc2234fe92eec58e))
- Magnet links now preserve tracker URLs containing special characters and carry the torrent name. ([#454](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/454), [`7a9e4be`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/7a9e4be8fb8ff4a7431066fe0f16b6ad997e1658), [`2ee7ebd`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/2ee7ebdd697c80ec01ac9cf80300a75154035185))
- qBitController and Captain qBit can list torrents again using the compatibility API. ([#429](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/429), [`3f64eed`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/3f64eed213ed51ab83131f1db3e24ee35c113558))
- RSS feeds receive User-Agent and Accept headers, try all resolved addresses and poll newly saved or edited feeds immediately. ([#428](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/428), [`417ebb5`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/417ebb59c5b3eb565c895a17d503439923a18fac), [`8cd9d26`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8cd9d262ff0af1838792b39e073157e10e1657b3))
- RSS handles non-ASCII feed titles and NxM episode numbers, and the Items page hides items from disabled feeds. ([#439](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/439), [`38457e7`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/38457e7b3e1f3c1a99bd5dbc5294ffce9f75fce5), [#507](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/507), [`462eb82`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/462eb826a4e26a55fe062a6c1295c338baaaeb0c), [`f37161c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/f37161c750da0ccc2f176ebafd1225ab3fba3fae))
- PostgreSQL sessions can look up stored torrents by ID. ([#450](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/450), [`f81f271`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/f81f27186facc1189c822388b16d7d725b051fa9))
- The compatibility API reports session transfer totals in its session fields, and the web UI shows all-time upload totals and ratio. ([#440](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/440), [`c27d74d`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/c27d74d97b009ae5d55b5b1e135b9c42e557ae93), [#441](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/441), [`3413168`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/3413168a6ca8e082cce6cc3397fbc64c1715a66c), [`27fedee`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/27fedeed3fb2524674c8de2d298439bff219f966), [`37ff887`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/37ff88733289f47844129b65c410afeba88dea6b), [`15651c3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/15651c3923b40b105939723cd6493f3dbd56de4a))
- Fast resume rechecks data when a sampled piece fails validation and keeps its bitfield when validation is paused. ([#451](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/451), [`a1af70e`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/a1af70e6cc94c2a01bb352e9a5b6e39adbe43293), [`595cc16`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/595cc16dae512bed2d3f028c124f741f81f4c1b1))
- The startup banner recognises credentials stored in credentials.json. ([#436](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/436), [`4882921`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/4882921ba14067da9a5a6e326ddb4c97122bdc3c))
- A 40-character torrent URL is fetched as a URL. ([#438](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/438), [`3b6b30c`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/3b6b30c98064964d81782ce6f390b23aed533909), [`3cc3fea`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/3cc3feac6ba22c39a2e9f3cadf5e9823106d6966))
- The delete dialog opened from the context menu stays open when clicked. ([#435](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/435), [`2d18f00`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/2d18f000fad0f6232a40d697e16dddb52d8b903a), [`222c2be`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/222c2beb04abbf6eef94c4d736eb43f015d4b793))
- Manual storage moves turn off automatic management, prevent incomplete torrents from moving back on completion and preserve the saved path when a request is interrupted. ([#461](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/461), [`8b10bc3`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8b10bc3c489ef9b1d24e6decdfc1696213e4a401), [`4e2e07a`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/4e2e07aa713228d12bb8372541d3f38fc0ebd89a), [`790a56b`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/790a56beb3a0587f5bc436c55a6c719ac546de6e))

- Torrent URLs and magnet links are accepted when their schemes use uppercase or mixed case. ([#512](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/512), [`bf8d540`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/bf8d540eb013530ab2cefe462d02184bec350716))

### Security

- Updated Linux desktop D-Bus dependencies for RUSTSEC-2026-0751 and RUSTSEC-2026-0752. ([#516](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/516), [`773f8d0`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/773f8d07dea521b9909223a20d7ca3b0d973d5c5))
- Updated zbus and zvariant for RUSTSEC-2026-0724 and updated the web UI's lint tooling to patched dependencies. ([#447](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/447), [`b5890f4`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/b5890f41727f64c9bc840d3e3d30b05ac189f339), [#478](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/478), [`26f0feb`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/26f0feb7dd51fc68fd051b0dae4483d6664c753f), [#466](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/466), [`32eaa0e`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/32eaa0e65f3be6c2cf4fc514c60ef09af98be437), [#483](https://github.com/TheDancingDeveloper-org/rustTorrent/pull/483), [`cb047a4`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/cb047a4874ab41c51930cd83e8758d753853064f), [`8d600ac`](https://github.com/TheDancingDeveloper-org/rustTorrent/commit/8d600ac332ec867c57e922b818761d2046717bf6))

## [0.2.0-beta.11] - 2026-12-25

### Fixed

- With TCP and uTP both enabled, a peer whose TCP connection never completes a handshake is now retried over uTP. Networks that accept every TCP connection (some VPN exits) no longer stop outgoing uTP from being used.
- Settings: inputs have visible borders and line up in one column with the checkboxes and values, long tabs use two columns on wide screens so they no longer scroll at 1366×768 and larger, and fields no longer sit against the right edge.
- The torrent list no longer shows two scroll bars on top of each other, and its header now scrolls with the rows.
- Adding a torrent with many files scrolls the file list inside the dialog, so the dialog's buttons stay on screen.
- Per-torrent download and upload speeds and ETA are averaged over 5 seconds again instead of about half a second, so they no longer jump between refreshes (#413).

## [0.2.0-beta.10] - 2026-12-24

### Fixed

- Desktop app: in the "Remove torrent?" prompt, Enter no longer removes the torrent (and its
  files, if ticked) while Cancel is focused or before you have chosen a button, and Space on a
  prompt button no longer pauses the torrent behind it.
- `scripts/import-qbit` restores each torrent's trackers from its `.fastresume` (`--no-trackers` to skip), so migrated magnet-resolved torrents no longer arrive trackerless; the migration guide now says which extra-tracker settings are not migrated and how to set `auto_trackers` (#401).
- `scripts/import-qbit --qbit-conf` merges qBittorrent's static additional-trackers list into `auto_trackers` (#401).

### Changed

- Restoring a torrent no longer calls `set_len` on files that already have the expected length, which avoids a metadata write per file on Btrfs and other copy-on-write filesystems.

## [0.2.0-beta.9] - 2026-12-20

### Fixed

- The WebUI API v2 compat layer accepts POST on every read endpoint (such as `app/version`, `app/preferences`, `torrents/info`, `torrents/files` and `torrents/trackers`), reading parameters from a urlencoded form body as well as the query string, so cross-seed 6.13.7 no longer gets 405 and can see and inject torrents.
- DHT: recursive lookups no longer send each request a second time.

## [0.2.0-beta.8] - 2026-12-15

### Added

- API: `GET /torrents/{id}/logs` returns a torrent's own log (the last 1000 lines),
  with `?last_known_id=N` for newer lines only.


### Changed

- WebUI: the settings dialog keeps one size across tabs, is wider on large screens, and
  shows its tabs as a sidebar from medium screens up. Each setting sits on one row, with
  its label on the left and its control on the right.
- Container image: the runtime base is Alpine 3.24 (3.21 is end of life), pinned by
  digest, and `rtbit` is built with `cargo-auditable` so scanners can report Rust crate
  vulnerabilities from the binary.

### Fixed

- WebUI: the server log window and each torrent's Logs tab were empty. Log history is now
  kept whether or not a browser is connected, each torrent keeps its own bounded log, and
  both follow the level set with `POST /rust_log`.
- WebUI: the "Restart required" badge and settings save buttons were hard to read in the
  dark theme.

## [0.2.0-beta.7] - 2026-12-14

### Added

- Native autobrr: IRC announce listener, release filters, auto-add, API and desktop screen.
- uTP as a supported peer transport (`--peer-transport`) and mixed-mode rate limiting
  (`--mixed-mode`).
- Runtime interface and address binding with a kill switch, anonymous mode, and NAT-PMP
  port mapping.
- Incomplete-download folder, live and cross-filesystem moves, and automatic torrent
  management that moves data.
- Watch folder management, excluded file names, automatic trackers, and hooks on torrent
  add, completion and removal, on Windows too.
- Saved peer bans, per-peer details, and web-seed editing in the native API.
- rtbit-fluent: notifications, a full tray menu, magnet and `.torrent` handling, a richer
  add dialog, and more per-torrent actions.
- API: `GET`/`POST /indexarr/config` change the Indexarr connection without a restart.
  The change is saved in `indexarr.json` next to the credentials and then wins over the
  command line, environment and config file.
- API: `POST /rss/settings` saves the RSS history limit (100 to 100000 items), and
  `GET /rust_log` returns the log filter in effect.
- `POST /session/network` switches uploading, trackers and the UPnP media server on or
  off, forces a tracker refresh interval and renames the media server, all without a
  restart (`disable_upload`, `disable_trackers`, `tracker_interval_secs`,
  `upnp_server_enabled`, `upnp_server_friendly_name`). `--disable-upload` is now in every
  build, and `--tracker-refresh-interval` also applies to `server start` and to UDP
  trackers.
- Share-limit actions: a seed at its ratio or seeding-time limit can be stopped,
  removed, removed with its files, or switched to super-seeding, set globally,
  per category or per torrent (native API, `max_ratio_act`, desktop Seeding tab
  and category dialog). `setSuperSeeding` now runs BEP 16 super-seeding.
- `GET`/`POST`/`DELETE /auth/read_only_user`: admins manage the read-only account over the API.
- Native API: `min_free_disk_space` on `/session/queue` and `announce_port` on
  `/session/network`, readable and writable, applied at once and saved.


### Changed

- API: `POST /rust_log` answers 400 for a filter that does not parse. It used to answer 200
  and keep the old filter.
- rtbit-fluent: changing the admin password no longer restarts the engine. An account set up
  outside the app needs its current password.

### Fixed

- `rtbit-client`: magnet adds wait for the swarm instead of timing out early.
- Web UI: the super-seeding switch calls the right endpoint.

## [0.2.0-beta.6] - 2026-12-12

### Added

- rtbit-fluent: a menu bar (File, Edit, View, Tools, Help) and an icon toolbar along the
  top of every screen. Commands that do not apply are disabled, Add works from any
  screen, and the filter box moved into the toolbar.


### Changed

- rtbit-fluent: the RSS screen's Add rule and Download buttons now sit in a compact,
  borderless in-page action row aligned with the content instead of a second grey
  toolbar bar.

## [0.2.0-beta.5] - 2026-11-03

### Added

- qbit web-seed endpoints, tracker tier and downloaded-count reporting, app
  network and shutdown endpoints, torrent metadata controls, and in-flight
  piece-state reporting.
- Per-file priorities, per-category share limits, torrent location and rename
  controls, missing-payload diagnosis, and richer rtbit-fluent torrent and
  filter management.


### Changed

- Rechecks now report progress, enforce concurrent and throughput limits, and
  persist the related advanced settings. Session recovery and legacy session
  directory migration are more robust.
- External URL fetches are hardened, shutdown persistence is smoke-tested, and
  release artifacts receive fluent-client smoke coverage.

### Fixed

- Tracker and DHT retry backoff, low-disk protection, crash-safe state writes,
  and graceful shutdown behavior are now enforced across the daemon and UI.



### Changed

- The desktop client is now the gpui-based `rtbit-fluent`. Releases ship
  `rtbit-fluent-<tag>-linux-x86_64`, `rtbit-fluent-<tag>-amd64.deb` (installs
  `/usr/bin/rtbit-fluent`) and its SBOM. The Windows desktop build
  (`rtbit-fluent-<tag>-windows-x86_64.exe`) is built natively on a self-hosted
  Windows runner and Authenticode-signed. The
  `rtbit-egui` artifacts are no longer published; uninstall the `rtbit-egui`
  package and install `rtbit-fluent`. Some screens of the old client are not
  yet at parity.

### Removed

- The egui client (`rtbit-egui`) and the fluent mockup example.

## [0.2.0-beta.4] - 2026-10-30

### Added

- The native client (`rtbit-egui`) is packaged in the release for Linux and
  Windows: a `.deb` and a Windows executable are attached to the GitHub
  release. It stores credentials in the OS keychain on Linux only.


### Changed

- The native GUI runs on fluent2-egui 0.4.2 and egui 0.37, and popups now
  render above modal dialogs.
- Tags can be renamed, and one tag can be replaced in bulk across torrents.
- The web UI keeps torrent filters, sort and search in the URL history, and
  serves every built asset, including lazy page chunks.

### Fixed

- Adding a stopped torrent through the qbit API, and stopping a torrent that
  is still checking, no longer leave it in the wrong state. A cancelled check
  no longer overwrites a stopped torrent.
- Torrents are stopped before the bitfield flusher and the uTP dispatcher
  shut down.
- Each session flush writes its own temp file, so concurrent flushes do not
  clobber one another.

## [0.2.0-beta.3] - 2026-10-29


### Changed

- The native client's file list is a tree, the daemon error bar is the Fluent
  message bar, and the status filter is a navigation pane. Error text stays the
  fixed safe sentences.
- The published container image no longer needs the desktop workspace crates
  to build. This release does not include Indexarr or the native client.

## [0.2.0-beta.1] - 2026-10-21

### Added

- Session and API authentication: logins now survive a restart (sessions are
  persisted next to the credentials, hashed at rest), and revocable API keys
  (`Authorization: Bearer rtb_...`) can be created, listed and deleted through
  `GET`/`POST /auth/api_keys` and `DELETE /auth/api_keys/{id}`. A read-only
  account role is available for integrations that should not mutate the
  session. Sessions are bound to the credential they were issued for, so
  changing the admin password signs every existing session out, and logins are
  capped at 30 days.
- First-run setup is protected by a one-time setup token, printed in the daemon
  log and written to an owner-only `setup-token` file while setup is pending.
  Passwords are hashed with argon2, and an existing plaintext
  `credentials.json` is migrated automatically.
- An optional TOML configuration file (`--config` or `RTBIT_CONFIG`) for
  non-secret settings, with `CLI > environment > file > default` precedence,
  an error on unknown keys, and `rtbit config dump` to print the resolved
  settings.
- An on-complete hook: a shell command and/or a JSON webhook fired when a
  torrent finishes, with `RTBIT_EVENT`, `RTBIT_TORRENT_ID`, `RTBIT_INFO_HASH`,
  `RTBIT_TORRENT_NAME`, `RTBIT_OUTPUT_FOLDER` and `RTBIT_COMPLETED_AT` in the
  environment. It is not fired for torrents that were already complete when
  the session was restored.
- Engine controls for the active-download and active-seed limits, a minimum
  free-disk guard before starting a torrent, and `.part` file handling for
  in-progress payloads.
- Logging improvements: `--log-file-rotation never|hourly|daily`,
  `--log-file-max-files N`, and `--log-format text|json`.
- Operation improvements: an unauthenticated `/healthz` route, a Docker
  `HEALTHCHECK`, hardened systemd units (`Restart=on-failure`,
  `TimeoutStopSec=30`), and a per-user unit that runs `rtbit` by name.
- A startup banner reporting the Web UI URL, authentication state, state and
  download folders, and the listen address.
- Indexarr integration flags: `--indexarr-enabled`, `--indexarr-url`,
  `--indexarr-api-key` and their `RTBIT_INDEXARR_*` environment equivalents.
- Desktop OS integration: opening `.torrent` files and magnet links with the
  app, forwarding them to the running instance instead of starting a second
  one (including Linux `%U` handling), a tray icon, autostart, an updater, and
  a themed splash screen with a failure state and retry after a 20 s timeout.
- Web UI accessibility and keyboard work: design tokens and primitives, a
  redesigned app shell with a mobile navigation drawer and an "engine
  unreachable" panel with retry, labelled toolbar and search controls, an
  `aria-pressed` theme toggle, a torrent table with roving tabindex,
  `Shift+F10`/context-menu support and `aria-sort` headers, keyboard column
  resizing, 44 px rows on coarse pointers, and keyboard-operable torrent
  context menus.
- Web UI feature work: settings search, restart markers, an empty state and
  expiry notice for the queue, paste and drag-and-drop torrent adding, toasts,
  a connection-lost banner, a keyboard shortcuts overlay with view
  preferences, and consistent theming and contrast on the feature pages.
- WebUI API v2 compat: the torrent creator now accepts the full task option
  set (private, comment, URL seeds, `torrentFilePath`, `startSeeding`, and v2
  or hybrid formats).
- WebUI API v2 compat: sequential download and first/last piece priority are
  stored and reported (`toggleSequentialDownload`,
  `toggleFirstLastPiecePrio`, `seq_dl`, `f_l_piece_prio`), and `picker` uses
  them.
- WebUI API v2 compat: `log/main` and `log/peers` over a bounded in-memory log
  ring, and session peer bans through `transfer/banPeers`.
- WebUI API v2 compat: moving and renaming a running torrent now work and are
  persisted (`setLocation`, `setSavePath`, `renameFile`, `renameFolder` no
  longer require a stopped torrent).
- WebUI API v2 compat: `clientdata/load` and `clientdata/store` over a small
  JSON key/value file in the session directory, and
  `torrents/properties` now reports `comment`, `created_by` and
  `creation_date`.
- WebUI API v2 compat: trackers can be added, edited and removed on a live
  torrent, and force-reannounce works without a restart.
- Native torrent tags: a session tag registry plus a per-torrent tag set,
  persisted by the JSON session store (`tags.json` and per-torrent state). The
  WebUI API v2 compat tag endpoints (`torrents/tags`, `createTags`,
  `deleteTags`, `addTags`, `removeTags`, `setTags`), the `tags` field and `tag`
  filter of `torrents/info`, and `torrents/add`'s `tags` field now use them. A
  legacy `qbit-tags.json` is imported once at startup.
- Torrent queue ordering and force-start: each torrent has a persisted queue
  position that the policy pass follows when it fills the active-download and
  active-seed slots, and force-started torrents run outside the limits. The
  queue limits are saved with the session settings. WebUI API v2 compat:
  `topPrio`/`bottomPrio`/`increasePrio`/`decreasePrio` move torrents in the
  queue, `setForceStart` sets force-start, `torrents/info` reports `priority`,
  `force_start` and the `queuedDL`/`queuedUP`/`forcedDL`/`forcedUP` states, and
  `app/preferences` reads and sets `queueing_enabled`, `max_active_downloads`
  and `max_active_uploads`.
- Per-torrent speed limits are saved in session state and survive a restart,
  and have a native API (`GET`/`POST /torrents/{id}/limits`). WebUI API v2
  compat: `torrents/info` and `torrents/properties` report `dl_limit`/`up_limit`
  (were always -1), `setDownloadLimit`/`setUploadLimit` save the torrent, and
  `torrents/add` accepts `dlLimit`/`upLimit`.
- WebUI API v2 compat conformance tests: every routed endpoint in
  `qbit_parity_spec.json` declares a response contract that is validated
  against a live torrent, plus an add/stop/start/recheck/setCategory/delete
  lifecycle test through the compat router.
- WebUI API v2 compat: `transfer/getSpeedLimits` and `transfer/setSpeedLimits`
  over the native session limiter and alt-speed config; `transfer/info` and
  `sync/maindata` report real `dht_nodes` from the DHT routing tables.
- WebUI API v2 compat: `sync/maindata` now answers a known `rid` with a delta
  (changed fields only, plus `torrents_removed` / `categories_removed` /
  `tags_removed`) instead of a full snapshot every poll, and
  `sync/torrentPeers` is routed with the same rid encoding.
- Packaging: RPM packages (`rtbit-<tag>-x86_64.rpm`) alongside the Debian
  package, a CycloneDX SBOM in every release, and Authenticode signing of the
  Windows executable with an RFC 3161 timestamp. `verify-release.sh` checks
  the signature and timestamp.
- Packaging: per-release channel manifests for AUR (`rtbit-bin`), Homebrew,
  Flatpak (offline, with a signed vendor tarball) and winget. Rendering fails
  closed when a digest or placeholder is missing.
- Release verification now requires a valid keyless cosign signature over
  `SHA256SUMS` and every listed artefact before the release is published.


### Changed

- WebUI API v2 compat coverage grew from 66 to 81 of 97 in-scope endpoints
  (36 of them full, 45 partial) across `auth`, `app`, `torrents`, `transfer`,
  `sync`, `torrentcreator`, `clientdata` and `log`. `log` and `transfer` are
  now fully routed.
- `app/version` reports `v5.0.0` (was `v0.0.1`), which is the version gate
  several *arr apps check before enabling features. The advertised
  `webapiVersion` is still `2.11.3`.
- Torrent tags moved from `qbit-tags.json` to `tags.json` plus per-torrent
  state. A legacy `qbit-tags.json` is imported once at startup.
- `--log-file` now defaults to the `info` filter instead of
  `librtbit=debug,info`, so log files are less verbose unless asked.
- The compat layer is split into per-controller modules. This is
  behaviour-neutral and internal only.
- Web UI polling is visibility-aware, the speed tab reads from the session
  store, and feature pages are loaded lazily, reducing background work while
  the tab is hidden.
- The desktop app now builds for Linux and Windows only; macOS bundle targets
  were removed. The self-updater is behind the `self-update` feature so the
  Flatpak build can omit it.
- The `torrents` table gains columns for queue and share state, `.part`
  handling, output-folder roots, file renames and the have-bitfield. They are
  added with `ALTER TABLE ... ADD COLUMN IF NOT EXISTS` on startup.

### Fixed

- WebUI API v2 compat: `torrentcreator/status` emits `taskID` (was `taskId`),
  matching the upstream field name.
- WebUI API v2 compat: `setPreferences` applies speed-limit and seeding-limit
  fields partially, ignores unknown fields, and treats `announce_port` as
  optional instead of rejecting the whole request.
- WebUI API v2 compat: session IDs expire after one hour of inactivity and
  idle sessions are purged, instead of accumulating for the process lifetime.
- Torrents that were queued, held for disk space or paused by a share limit no
  longer come back permanently paused after a restart; those flags are
  persisted and restored.
- Share limits, the uploaded byte total and the `.part` choice are persisted
  correctly, including when they change through the compat API. Session state
  is also persisted on a 60 s timer and on shutdown rather than only at
  selected points.
- PostgreSQL persistence no longer binds the same parameter twice, and writes
  are serialised behind a single lock.
- An on-complete command that hangs is bounded by a timeout, and resuming a
  torrent resets its inactivity clock for share limits.
- Tests no longer write compat tags into the user's real data directory
  (`qbit-tags.json`), which leaked tags between runs.
- Desktop: the app reads hashed credentials correctly, read-only accounts can
  log out, and the CLI no longer consumes the pending setup token.
- Web UI: the `M` shortcut reopens the shortcuts overlay reliably, focus
  follows Home/End scrolling, and the overflow menu is named "More options"
  and operable from the keyboard.
- Web UI status text meets WCAG AA contrast in both themes (emerald-800,
  amber-800 and red-700 on light; red-300 on dark).
- An invalid CORS allow regexp is logged as a warning instead of being
  silently ignored. `RTBIT_CORS_ALLOW_REGEXP` takes precedence over the bare
  `CORS_ALLOW_REGEXP`.

## [0.1.0-rc.5] - 2026-10-18

### Fixed

- Release workflow: pin cosign to v2.6.5. cosign v3 writes only the new bundle
  format and ignores `--output-signature`/`--output-certificate`, so the
  `v0.1.0-rc.4` release failed at signing and rc.4 has container images but no
  binary release.

## [0.1.0-rc.4] - 2026-10-18

### Fixed

- Release workflow: the sign and channels jobs install `gettext-base` when
  `envsubst` is missing, which `sigstore/cosign-installer` needs. The
  `v0.1.0-rc.3` release failed at signing, so rc.3 has container images but no
  binary release.

## [0.1.0-rc.3] - 2026-10-18

### Fixed

- Release packaging: the `.deb` and `.rpm` builds now find the `rtbit` binary
  (`expand: true` on the nfpm binary entry). The `v0.1.0-rc.2` release build
  failed at this step, so rc.2 has no binary release.

## [0.1.0-rc.2] - 2026-10-18


### Changed

- Repository hygiene: restored the full `LICENSE` text; added `NOTICE`,
  `CONTRIBUTING.md` and `SECURITY.md`; corrected stale `../libs` paths.
- Every crate and package is at version `0.1.0-rc.5`, including the `librtbit-*`
  crates, `rtbit`, the desktop app and `fuzz`/`benchv2`.
- Release notes moved from the repository root to `docs/releases/`, and
  `documentation/` was merged into `docs/`. The layout of each path is described
  in `docs/REPOSITORY-LAYOUT.md`.

### Fixed

- An invalid CORS allow regexp is now logged as a warning instead of being
  silently ignored. The regexp can be set with `RTBIT_CORS_ALLOW_REGEXP`; the
  bare `CORS_ALLOW_REGEXP` is still read as a fallback.

## [0.1.0-rc.1]

First release candidate for 0.1.0. Intended for validation; back up the
persistent session directory before upgrading.

### Added

- Expanded qBittorrent WebUI API v2 compatibility from 19 to 64 endpoints.
- File, folder and display renames, with a guard that refuses a rename which
  would overwrite an existing destination.
- Whole-torrent relocation via `setLocation` and `setSavePath`.
- Torrent-creator task API.
- `setShareLimits`, with ratio and seeding-time limits stored and reported
  through the compatible API.
- Release pipeline: `dev` → `main` → `v*` tag promotion. `dev` publishes `:dev`,
  `main` publishes `:staging`, and a `v*` tag publishes the multi-architecture
  image (`:<tag>`, `:latest`, `:beta`), binaries, `.deb` and checksums. Every
  build also publishes an immutable `sha-<commit>` tag.


### Changed

- Replaced the unmaintained `parse_duration` crate with `humantime`.
- Bumped `quinn-proto` to a patched release.
- Refreshed web UI and benchmark-harness dependencies.
- Dependabot version updates now target the `dev` branch.

## [0.1.0-beta.3]

### Added

- `--storage-read-only` and `RTBIT_STORAGE_READ_ONLY`: filesystem storage that
  refuses payload writes, creation, resizing, deletion and directory removal,
  so existing payloads can be verified without modification.
- Native and qBittorrent-compatible force-recheck endpoints, which keep the
  torrent's paused or live state.
- Web UI **Force Recheck** context-menu action.
- Tracker URLs can be added to existing torrents at runtime and persist across
  JSON and PostgreSQL session reloads.


### Changed

- Restored trackers start announcing immediately for live torrents, recovering
  qBittorrent imports whose tracker lists existed only in `.fastresume` data.
- qBittorrent `savepath` values are treated as payload roots for multi-file
  torrents, including the single-entry multi-file metainfo case.
- Corrected output-folder roots persist through both session backends and are
  reflected by the compatible API.
- The reusable engine and protocol packages are published as the `swarmforge`
  / `swarmforge-*` 0.1.0 family. Cargo package names changed; library import
  names such as `librtbit` are preserved through aliases. See
  `docs/SWARMFORGE-0.1.0-RELEASE.md` for the atomic migration guidance.
- Production `/web/` routes use the same-origin API.
- Release tags publish multi-architecture (`linux/amd64`, `linux/arm64`) images.

## [0.1.0-beta.2]

### Added

- Polished management interface with a torrent table, detail tabs (overview,
  files, peers, pieces, transfer history, trackers) and multi-file upload flows.
- Tracker state tracking (working, error, not contacted) with seeders, leechers,
  announce timestamps and the last error; tracker filter in the sidebar.
- Alternative (turtle-mode) speed limits and a weekly schedule.
- RSS feeds, feed history, download rules, categories with category-specific
  save paths, and configurable download and completed folders.
- First-run username and password setup, access and refresh tokens, and logout.
- Live demo generated from the current web UI source.


### Changed

- Source, CI, binary releases and website delivery moved into the monorepo.
- The Docker build and web UI were consolidated so the shipped interface is
  built from the reviewed source tree.

[0.2.0-beta.5]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.2.0-beta.5
[Unreleased]: https://github.com/TheDancingDeveloper-org/rustTorrent/compare/v0.2.0-beta.5...HEAD
[0.2.0-beta.4]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.2.0-beta.4
[0.2.0-beta.3]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.2.0-beta.3
[0.2.0-beta.1]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.2.0-beta.1
[0.1.0-rc.5]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-rc.5
[0.1.0-rc.4]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-rc.4
[0.1.0-rc.3]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-rc.3
[0.1.0-rc.2]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-rc.2
[0.1.0-rc.1]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-rc.1
[0.1.0-beta.3]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-beta.3
[0.1.0-beta.2]: https://github.com/TheDancingDeveloper-org/rustTorrent/releases/tag/v0.1.0-beta.2
