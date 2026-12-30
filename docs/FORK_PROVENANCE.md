# Fork provenance

rustTorrent is a permanent hard fork of Igor Katson's rqbit project. The
original Apache-2.0 copyright and license notice remains in place; this
repository does not merge future upstream changes automatically.

The shared crates were consolidated into this monorepo from these Forgejo
`main` commits on 2026-07-12:

| Crate | Import commit |
|---|---|
| `librtbit` | `ebe3b08` |
| `librtbit-bencode` | `6dcfe4e` |
| `librtbit-buffers` | `419c931` |
| `librtbit-clone-to-owned` | `c4695ad` |
| `librtbit-core` | `03d397b` |
| `librtbit-dht` | `cc70c2c` |
| `librtbit-lsd` | `1891e65` |
| `librtbit-peer-protocol` | `3204753` |
| `librtbit-sha1-wrapper` | `01328fc` |
| `librtbit-tracker-comms` | `ba038a6` |
| `librtbit-upnp` | `8d8c10e` |
| `librtbit-upnp-serve` | `88dddc1` |

Upstream advisories and changelogs may be monitored for security ideas to
hand-port, but upstream source is not an integration dependency.

## fluent-gpui / gpui

The native desktop client (`crates/rtbit-fluent`) depends on
[fluent-gpui](https://github.com/thedancingdeveloper/fluent-gpui), a fork of
[gpui](https://github.com/zed-industries/zed/tree/main/crates/gpui) from
Zed Industries, Inc. (Apache-2.0). The fork adds the Fluent design system
crates (`fluent-app`, `fluent-core`, `fluent-layout`, `fluent-primitives`)
and is pinned to [v4.1.0+zed.d5a7fa7a2247](https://github.com/thedancingdeveloper/fluent-gpui/releases/tag/v4.1.0%2Bzed.d5a7fa7a2247)
at revision [`390da74`](https://github.com/thedancingdeveloper/fluent-gpui/commit/390da74d62da1dd3e27440b50d2b5fe72bff678c).

## Web UI

The bundled web UI (`crates/librtbit/webui`) is a React + TypeScript
application developed in this repository. It was rewritten from the rqbit
upstream web UI; both are Apache-2.0. Third-party npm dependencies are
listed in `crates/librtbit/webui/package-lock.json`.
