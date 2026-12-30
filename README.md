# rustTorrent

rustTorrent is a native BitTorrent app for **Windows and Linux**, written in Rust.
Download on your computer, or use the same desktop app to manage a server that
keeps seeding while your laptop is off.

[Download the desktop beta](https://github.com/TheDancingDeveloper-org/rustTorrent/releases) ·
[Self-host with Docker](#docker) · [Try the web UI](https://rusttorrent.dev/demo/) ·
[Website](https://rusttorrent.dev/) · [Discord](https://discord.gg/NhxA5YFWEt)

![Native desktop in dark mode showing transfer speeds, tracker filters and details for a Debian download](website/img/desktop.png)

> **Beta software.** Expect bugs, breaking changes and incomplete features.
> [Report issues](https://github.com/TheDancingDeveloper-org/rustTorrent/issues).

## Install the desktop app

Open **Assets** on the [newest beta release](https://github.com/TheDancingDeveloper-org/rustTorrent/releases).
Both packages below include the local download engine. You can start without Docker or a separate server.

| Platform | Choose this file | Install |
| --- | --- | --- |
| Windows x64 | `rtbit-desktop-…-windows-x86_64.msi` | Run the installer and launch rustTorrent. |
| Debian or Ubuntu x64 | `rtbit-fluent-…-amd64.deb` | Open the package in your software installer. |

Select **Magnet** to paste a link or **Add** to open a torrent file. Choose a save
folder, select files and set speed limits before starting the download.

![Desktop add dialog in light mode with a magnet link field, folder picker, file selection and per-torrent limits](design/audits/2026-12-17-fluent/add-dialog-default-light.png)

Already running rustTorrent elsewhere? Open **Settings → Advanced → Connect to a remote daemon**
and sign in to your server. Files stay on the machine running the engine.

## Features

- **Native desktop** — organise transfers with categories and tags, filter by tracker,
  and inspect files, peers and individual pieces. The GPU-rendered client uses GPUI.
- **Web UI** — responsive React + TypeScript interface with a compact table view, detail
  panes, and dark mode. Works from any browser, desktop or mobile.
- **HTTP API** — everything the UI does is an API call: add torrents, query state, select
  files, stream content. Swagger documentation included.
- **qBittorrent-compatible API** — speaks the qBittorrent WebUI protocol, so Sonarr,
  Radarr, and other *arr applications connect without adapters.
- **Full peer discovery** — DHT, HTTP and UDP trackers, peer exchange, local service
  discovery, and UPnP port forwarding. Magnet links resolve metadata straight from the
  swarm.
- **Streaming** — play media files directly from incomplete torrents over HTTP.
- **RSS automation** — subscribe to feeds with filter rules and download new releases
  automatically.
- **Docker ready** — multi-stage build producing a minimal scratch-based image.
- **Memory safe** — written entirely in Rust; the bencode, DHT, and peer-protocol parsers
  are additionally fuzz-tested.

## Quick start

For the [desktop app](#install-the-desktop-app), use the installers above.
The options below run the server with its built-in browser interface.

![Web UI showing the torrent list and sidebar filters](docs/images/web-ui.png)

### Docker

```bash
docker run -d --name rusttorrent \
  -p 127.0.0.1:3030:3030 -p 4240:4240 \
  -v rtbit-db:/home/rtbit/db \
  -v rtbit-cache:/home/rtbit/cache \
  -v ~/downloads:/home/rtbit/downloads \
  -v ~/completed:/home/rtbit/completed \
  ghcr.io/thedancingdeveloper-org/rusttorrent:beta
```

Or build from the repository:

```bash
git clone https://github.com/TheDancingDeveloper-org/rustTorrent.git
cd rustTorrent
docker compose up --build -d
```

**Ports:** `3030` (web UI + API), `4240` (BitTorrent TCP + uTP). Publishing `3030`
without an address, as `-p 3030:3030` or the bundled compose file does, makes it
reachable from your whole network. Until the first-run setup is complete, anyone
who can reach that port can claim the setup, so finish setup before exposing it,
or keep it on `127.0.0.1` as in the command above.

**Volumes:** the image declares four volumes. Mount all of them to keep state
across container upgrades and removal.

| Container path | Contents |
|----------------|----------|
| `/home/rtbit/db` | Session, RSS, DHT and credential state (`XDG_DATA_HOME`). Back this up before upgrading. |
| `/home/rtbit/cache` | Cache data that can be rebuilt. |
| `/home/rtbit/downloads` | Default download folder for new torrents. |
| `/home/rtbit/completed` | Folder for completed torrents, when a completed folder is configured. |

**Image tags:** `beta` is the newest pre-release and `latest` is the newest
stable release. There is no stable release of the current series yet, so use
`beta`: `latest` is still `v0.1.0-rc.1`. `<tag>` (for example
`v0.2.0-beta.11`) is that release. Pin an exact tag when you
need reproducible deployments. Other tags are used for development:
`staging` tracks `main` and `sha-<commit>` is an immutable build of one commit.
Container images are published for `linux/amd64` and `linux/arm64` for release
tags only; `main` builds are `linux/amd64`.

### Prebuilt server binaries

Static binaries for Linux and Windows, with SHA256 checksums, are attached to
each [GitHub release](https://github.com/TheDancingDeveloper-org/rustTorrent/releases):

```bash
VERSION=v0.2.0-beta.11 # the newest version on the releases page
curl -LO https://github.com/TheDancingDeveloper-org/rustTorrent/releases/download/$VERSION/rtbit-$VERSION-linux-x86_64
chmod +x rtbit-$VERSION-linux-x86_64
./rtbit-$VERSION-linux-x86_64 server start ~/Downloads
```

The web UI comes up at [http://localhost:3030](http://localhost:3030).

### From source

```bash
git clone https://github.com/TheDancingDeveloper-org/rustTorrent.git
cd rustTorrent
cargo build --release
./target/release/rtbit server start ~/Downloads
```

Building from source requires Rust 1.101.0 or newer and Node.js with npm for
the bundled web UI.

**Development shortcuts:**

```bash
make testserver        # simulated traffic at http://localhost:3030
make webui-dev         # hot-reload WebUI at :3031 (proxies API to :3030)
```

See [docs/TESTING.md](docs/TESTING.md) for running the test suites.

## Configuration

Most behaviour is configurable from the web UI's settings dialog or via CLI flags
(`rtbit --help`). The first browser visit walks through authentication setup.

## Repository layout

| Path | Contents |
|------|----------|
| `crates/rtbit` | CLI binary and server entry point |
| `crates/librtbit` | Core session, torrent state machine, storage, HTTP API, web UI |
| `crates/librtbit-*` | Protocol building blocks: bencode, DHT, peer protocol, trackers, UPnP, LSD |
| `crates/rtbit-fluent` | Native desktop client (gpui) |
| `crates/rtbit-ui-core`, `crates/rtbit-client` | Toolkit-free client state and the daemon API client it uses |
| `website/` | Static rusttorrent.dev website and deployment assets |
| `fuzz/` | Fuzz targets for the protocol parsers |
| `docs/` | Architecture notes, testing guide, fork provenance, release notes (`docs/releases/`) |

## CI

Pull requests run only the CI areas they touch; the merge queue runs the full
suite before anything reaches `main`. See [docs/ci.md](docs/ci.md).

## Naming

The project has several names, and they refer to different things:

- **rustTorrent** is the project, the repository and the container image
  (`rusttorrent`).
- **`rtbit-fluent`** is the native desktop app.
- **`rtbit`** is the command-line program (`rtbit server start …`) and the
  `crates/rtbit` package.
- **`librtbit`** is the core engine library, in `crates/librtbit`. It is published
  as the **`swarmforge`** package, so depend on `swarmforge` and import `librtbit`.
  The other `librtbit-*` directories are published as `swarmforge-*` packages.
- **rqbit** is the upstream project this repository forks. Its name appears only
  in attribution.

## Attribution

rustTorrent is a permanent hard fork of [rqbit](https://github.com/ikatson/rqbit) by
**Igor Katson**, licensed under Apache 2.0. The original copyright and license notices
are preserved; see [NOTICE](NOTICE) and [docs/FORK_PROVENANCE.md](docs/FORK_PROVENANCE.md)
for details of what was imported and when. We're grateful for Igor's work — rustTorrent
builds on that foundation.

## License

Apache 2.0 — see [LICENSE](LICENSE). Each path in the repository is described in
[docs/REPOSITORY-LAYOUT.md](docs/REPOSITORY-LAYOUT.md). Contribution guidelines are in
[CONTRIBUTING.md](CONTRIBUTING.md), the release history is in
[CHANGELOG.md](CHANGELOG.md), and security reports follow [SECURITY.md](SECURITY.md).
