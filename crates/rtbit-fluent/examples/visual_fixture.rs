//! Fixture-backed headless screenshot harness for `rtbit-fluent` (WI-5464).
//!
//! Opens the real `FluentApp` window (`fluent_app::workspace` with `TitleBar`,
//! `ModalHost`, `MenuBar`, `Shell`, and `StatusBar`) against an in-process
//! `wiremock` daemon serving deterministic fixture responses, navigates to the
//! requested screen, writes runtime geometry/state metrics to `--metrics-file`,
//! and touches `--ready-file` once the screen is painted.

use std::path::PathBuf;
use std::time::Duration;

use fluent_app::{FluentApp, WindowTitle};
use gpui::{AppContext as _, AsyncApp};
use rtbit_fluent::app_settings::SettingsStore;
use rtbit_fluent::bridge::Bridge;
use rtbit_fluent::screens::main_screen::{MainCommand, MainScreen};
use rtbit_fluent::shell::Shell;
use rtbit_fluent::widgets::app_toolbar::Command;
use rtbit_fluent::widgets::status_bar::StatusBar;
use rtbit_fluent::{WINDOW_MIN_SIZE, WINDOW_SIZE, WINDOW_TITLE};
use rtbit_ui_core::{Connection, Screen};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SCREENS: &[&str] = &[
    "connect",
    "main-empty",
    "main-populated",
    "detail",
    "add-dialog",
    "remove-dialog",
    "settings",
    "rss",
];

const POPULATED_TORRENTS: &str = r#"{
  "torrents": [
    {
      "id": 3,
      "info_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "name": "Debian 13.1 amd64 netinst.iso",
      "output_folder": "/downloads/linux",
      "total_pieces": 1200,
      "category": "linux",
      "tags": ["iso", "verified"],
      "added_on": 1733800000,
      "trackers": ["https://tracker.debian.org/announce"],
      "stats": {
        "state": "live",
        "progress_bytes": 482344960,
        "total_bytes": 671088640,
        "uploaded_bytes": 134217728,
        "finished": false,
        "live": {
          "download_speed": {"mbps": 12.4, "human_readable": "12.40 MiB/s"},
          "upload_speed": {"mbps": 2.1, "human_readable": "2.10 MiB/s"},
          "time_remaining": {"duration": {"secs": 15, "nanos": 0}, "human_readable": "15s"}
        }
      }
    },
    {
      "id": 4,
      "info_hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "name": "Ubuntu 24.04.2 LTS desktop amd64.iso",
      "output_folder": "/downloads/linux",
      "total_pieces": 2400,
      "category": "linux",
      "tags": ["iso"],
      "added_on": 1733700000,
      "trackers": ["https://torrent.ubuntu.com/announce"],
      "stats": {
        "state": "live",
        "progress_bytes": 5368709120,
        "total_bytes": 5368709120,
        "uploaded_bytes": 10737418240,
        "finished": true,
        "live": {
          "download_speed": {"mbps": 0.0, "human_readable": "0 B/s"},
          "upload_speed": {"mbps": 4.8, "human_readable": "4.80 MiB/s"}
        }
      }
    },
    {
      "id": 5,
      "info_hash": "cccccccccccccccccccccccccccccccccccccccc",
      "name": "Blender 4.3 Open Movie Archive",
      "output_folder": "/downloads/media",
      "total_pieces": 800,
      "category": "media",
      "tags": ["creative-commons"],
      "added_on": 1733600000,
      "trackers": ["https://tracker.blender.org/announce"],
      "stats": {
        "state": "paused",
        "progress_bytes": 214748364,
        "total_bytes": 1073741824,
        "uploaded_bytes": 41943040,
        "finished": false
      }
    }
  ],
  "total": 3
}"#;

const DETAIL_TORRENT: &str = r#"{
  "id": 3,
  "info_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "name": "Debian 13.1 amd64 netinst.iso",
  "output_folder": "/downloads/linux",
  "total_pieces": 16,
  "files": [
    {"name": "debian-13.1-amd64-netinst.iso", "components": ["debian-13.1-amd64-netinst.iso"], "length": 671088000, "included": true, "attributes": {"padding": false}},
    {"name": "SHA256SUMS", "components": ["SHA256SUMS"], "length": 640, "included": true, "attributes": {"padding": false}}
  ]
}"#;

const DETAIL_HAVES_BYTES: [u8; 2] = [0b1111_1111, 0b1111_0000];

const RSS_ITEMS: &str = r#"[
  {"id": "item-1", "feed_name": "Linux Releases", "title": "Debian 13.1 amd64 netinst", "url": "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "downloaded": false},
  {"id": "item-2", "feed_name": "Linux Releases", "title": "Ubuntu 24.04.2 LTS", "url": "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "downloaded": true}
]"#;

const FIXTURES_DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../rtbit-client/tests/fixtures"
);

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES_DIR}/{name}"))
        .unwrap_or_else(|err| panic!("failed to read fixture {name}: {err}"))
}

fn json_ok(body: impl Into<String>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into(), "application/json")
}

struct Options {
    screen: String,
    dark: bool,
    ready_file: Option<PathBuf>,
    metrics_file: Option<PathBuf>,
}

fn parse_args() -> Option<Options> {
    let mut args = std::env::args().skip(1);
    let mut screen = "main-populated".to_owned();
    let mut dark = true;
    let mut ready_file = None;
    let mut metrics_file = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list-screens" => {
                for name in SCREENS {
                    println!("{name}");
                }
                return None;
            }
            "--screen" => {
                screen = args.next().expect("--screen requires a value");
            }
            "--theme" => match args.next().expect("--theme requires dark|light").as_str() {
                "dark" => dark = true,
                "light" => dark = false,
                other => panic!("unsupported --theme '{other}' (expected dark or light)"),
            },
            "--ready-file" => {
                ready_file = Some(PathBuf::from(
                    args.next().expect("--ready-file requires a path"),
                ));
            }
            "--metrics-file" => {
                metrics_file = Some(PathBuf::from(
                    args.next().expect("--metrics-file requires a path"),
                ));
            }
            other => panic!("unknown flag: {other}"),
        }
    }

    assert!(
        SCREENS.contains(&screen.as_str()),
        "unknown --screen '{screen}'; valid screens: {}",
        SCREENS.join(", ")
    );
    Some(Options {
        screen,
        dark,
        ready_file,
        metrics_file,
    })
}

async fn start_fixture_daemon(empty_torrents: bool) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/auth/login"))
        .respond_with(json_ok(fixture("login.json")))
        .mount(&server)
        .await;
    let torrents_body = if empty_torrents {
        r#"{"torrents":[],"total":0}"#.to_owned()
    } else {
        POPULATED_TORRENTS.to_owned()
    };
    Mock::given(method("GET"))
        .and(path("/torrents"))
        .respond_with(json_ok(torrents_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/stats"))
        .respond_with(json_ok(fixture("stats.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/3"))
        .respond_with(json_ok(DETAIL_TORRENT))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/3/trackers"))
        .respond_with(json_ok(fixture("trackers.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/3/peer_stats"))
        .respond_with(json_ok(fixture("peers.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/torrents/3/haves"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(DETAIL_HAVES_BYTES.to_vec())
                .insert_header("x-bitfield-len", "16"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rss/feeds"))
        .respond_with(json_ok(fixture("rss-feeds.json")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rss/items"))
        .respond_with(json_ok(RSS_ITEMS))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rss/rules"))
        .respond_with(json_ok(fixture("rss-rules.json")))
        .mount(&server)
        .await;
    for (route, file) in [
        ("/session/downloads", "downloads.json"),
        ("/session/advanced", "advanced.json"),
        ("/session/network", "network.json"),
        ("/session/proxy", "proxy.json"),
        ("/session/ip-filter", "ip-filter.json"),
        ("/session/folders", "folders.json"),
        ("/torrents/limits", "limits.json"),
        ("/speed/alt", "alt.json"),
        ("/speed/schedule", "schedule.json"),
        ("/torrents/seed_limits", "seed.json"),
        ("/session/queue", "queue.json"),
        ("/session/watch_folders", "watch_folders.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(json_ok(fixture(file)))
            .mount(&server)
            .await;
    }
    server
}

fn main() {
    let Some(opts) = parse_args() else {
        return;
    };

    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = runtime.block_on(start_fixture_daemon(opts.screen == "main-empty"));
    let bridge = Bridge::new(&server.uri()).expect("fixture bridge");
    let login =
        bridge.call(|client| async move { client.lock().await.login("admin", "secret").await });
    bridge
        .runtime()
        .block_on(login)
        .expect("login call")
        .expect("fixture login");
    // Keep the mock server and its runtime alive for the lifetime of the GPUI app process.
    let _server_guard = Box::leak(Box::new((runtime, server)));

    let mut app = FluentApp::new(WINDOW_TITLE)
        .window_size(WINDOW_SIZE.0, WINDOW_SIZE.1)
        .window_min_size(WINDOW_MIN_SIZE.0, WINDOW_MIN_SIZE.1)
        .window_position(0.0, 0.0);
    app = if opts.dark {
        app.dark_theme()
    } else {
        app.light_theme()
    };

    let screen_name = opts.screen;
    let ready_file = opts.ready_file;
    let metrics_file = opts.metrics_file;

    app.run(move |cx| {
        rtbit_fluent::screens::main_screen::bind_keys(cx);
        bridge.install(cx);
        cx.set_global(SettingsStore::open(None));
        let status = cx.new(|_| StatusBar::new());
        let main = cx.new(|cx| MainScreen::new(status.clone(), cx));
        let shell = cx.new(|cx| Shell::new(status.clone(), main.clone(), cx));

        match screen_name.as_str() {
            "connect" => {
                WindowTitle::set_status(cx, Connection::Disconnected.label());
            }
            "main-empty" | "main-populated" | "detail" | "add-dialog" | "remove-dialog" => {
                shell.update(cx, |s, cx| {
                    s.set_connection(Connection::Connected, cx);
                    s.select_screen("torrents", cx);
                });
                main.update(cx, |m, cx| m.run(MainCommand::Refresh, cx));
            }
            "settings" => {
                shell.update(cx, |s, cx| {
                    s.set_connection(Connection::Connected, cx);
                    s.select_screen("settings", cx);
                });
                main.update(cx, |m, cx| m.run(MainCommand::Refresh, cx));
            }
            "rss" => {
                shell.update(cx, |s, cx| {
                    s.set_connection(Connection::Connected, cx);
                    s.select_screen("rss", cx);
                });
                main.update(cx, |m, cx| m.run(MainCommand::Refresh, cx));
            }
            _ => unreachable!(),
        }

        let menu_bar = shell.read(cx).menu_bar();
        let root = cx.new(|cx| {
            rtbit_fluent::workspace(cx)
                .menu_bar(menu_bar)
                .content(shell.clone().into())
                .status_bar(status.into())
        });

        let wait_screen = screen_name.clone();
        let wait_shell = shell.clone();
        let wait_main = main.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            // Wait until the target screen's fixture data finishes loading.
            for _ in 0..200 {
                let loaded = cx.update(|cx| match wait_screen.as_str() {
                    "connect" => true,
                    "main-empty" | "main-populated" | "detail" | "add-dialog" | "remove-dialog" => {
                        wait_main.read(cx).is_loaded()
                    }
                    "settings" => {
                        wait_main.read(cx).is_loaded() && wait_shell.read(cx).settings_ready(cx)
                    }
                    "rss" => wait_main.read(cx).is_loaded() && wait_shell.read(cx).rss_loaded(cx),
                    _ => true,
                });
                if loaded {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }

            if wait_screen == "detail" {
                cx.update(|cx| {
                    wait_main.update(cx, |m, cx| m.select_and_open_detail("3", cx));
                });
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            } else {
                if wait_screen == "add-dialog" {
                    cx.update(|cx| {
                        wait_shell.update(cx, |s, cx| s.run_command(Command::AddFile, cx));
                    });
                } else if wait_screen == "remove-dialog" {
                    cx.update(|cx| {
                        wait_main.update(cx, |m, cx| {
                            m.run(MainCommand::SelectAll, cx);
                            m.run(MainCommand::Delete, cx);
                        });
                    });
                }
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }

            let metrics = cx.update(|cx| {
                let (win_w, win_h) = cx
                    .windows()
                    .into_iter()
                    .next()
                    .and_then(|handle| {
                        handle
                            .update(cx, |_, window, _| {
                                let b = window.bounds();
                                (f32::from(b.size.width), f32::from(b.size.height))
                            })
                            .ok()
                    })
                    .unwrap_or(WINDOW_SIZE);
                let current = wait_shell.read(cx).screen();
                let signed_in = !matches!(current, Screen::Connect | Screen::Setup);
                serde_json::json!({
                    "screen": wait_screen,
                    "window_width": win_w,
                    "window_height": win_h,
                    "title_bar_present": true,
                    "sidebar_visible": signed_in,
                    "toolbar_present": true,
                    "torrent_count": wait_main.read(cx).torrent_count(),
                    "rss_item_count": wait_shell.read(cx).rss_item_count(cx),
                    "detail_open": wait_main.read(cx).detail_open(),
                    "add_open": wait_main.read(cx).add_open(),
                    "remove_open": wait_main.read(cx).delete_pending(),
                    "marked_count": wait_main.read(cx).marked_count(),
                })
            });

            if let Some(path) = &metrics_file {
                std::fs::write(path, serde_json::to_string_pretty(&metrics).unwrap())
                    .expect("write metrics file");
            }
            if let Some(path) = &ready_file {
                std::fs::write(path, "ready\n").expect("write ready sentinel");
            }
        })
        .detach();

        root
    });
}
