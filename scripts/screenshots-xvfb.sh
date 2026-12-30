#!/usr/bin/env bash
# Headless Xvfb + Mesa lavapipe screenshot capture and visual verification for
# rtbit-fluent (WI-5464).
#
# Runs `examples/visual_fixture` against an in-process fixture mock daemon under
# Xvfb, captures each key screen (connect, main-empty, main-populated, detail,
# add-dialog, remove-dialog, settings, rss), and asserts non-trivial rendering and geometry
# (window dimensions, title bar present, visible sidebar on signed-in screens,
# non-zero table rows on populated screens).
#
# Usage:
#   scripts/screenshots-xvfb.sh                       # dark theme -> screenshots-xvfb/
#   scripts/screenshots-xvfb.sh --out DIR
#   scripts/screenshots-xvfb.sh --only main-populated
#   scripts/screenshots-xvfb.sh --theme dark|light|all
#   scripts/screenshots-xvfb.sh --bin PATH
#
# Needs: Xvfb, import (ImageMagick), identify (ImageMagick), python3, and a
# software Vulkan ICD (mesa-vulkan-drivers / lavapipe).

set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 2

BINARY="${VISUAL_FIXTURE_BIN:-./target/debug/examples/visual_fixture}"
OUT_DIR="./screenshots-xvfb"
FILTER=""
THEME_MODE="dark"
TIMEOUT_DECISECONDS="${TIMEOUT_DECISECONDS:-300}"
SETTLE_SECONDS="${SETTLE_SECONDS:-1.5}"
WINDOW_W=1280
WINDOW_H=800
SCREEN="${XVFB_SCREEN:-${WINDOW_W}x${WINDOW_H}x24}"

while [[ $# -gt 0 ]]; do
    case $1 in
        --out) OUT_DIR="${2:?--out needs a directory}"; shift 2 ;;
        --only) FILTER="${2:?--only needs a screen name}"; shift 2 ;;
        --theme) THEME_MODE="${2:?--theme needs dark|light|all}"; shift 2 ;;
        --dark) THEME_MODE="dark"; shift ;;
        --light) THEME_MODE="light"; shift ;;
        --bin) BINARY="${2:?--bin needs a path}"; shift 2 ;;
        -h|--help) sed -n '/^#/!q; s/^# \?//p' "$0"; exit 0 ;;
        *) echo "Unknown flag: $1" >&2; exit 2 ;;
    esac
done

case "$THEME_MODE" in
    dark) THEMES=(dark) ;;
    light) THEMES=(light) ;;
    all) THEMES=(dark light) ;;
    *) echo "Invalid --theme '$THEME_MODE' (expected dark, light, or all)" >&2; exit 2 ;;
esac

for tool in Xvfb import identify python3; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool (apt: xvfb imagemagick python3)" >&2; exit 2; }
done
[[ -x "$BINARY" ]] || { echo "missing binary $BINARY (cargo build -p rtbit-fluent --example visual_fixture)" >&2; exit 2; }

mapfile -t ALL_SCREENS < <("$BINARY" --list-screens 2>/dev/null)
if ((${#ALL_SCREENS[@]} == 0)); then
    echo "visual_fixture --list-screens printed nothing" >&2
    exit 2
fi
if [[ -n "$FILTER" ]]; then
    SCREENS=("$FILTER")
else
    SCREENS=("${ALL_SCREENS[@]}")
fi

# Pick an unused X display number so concurrent runs on one runner never collide.
DISPLAY_NUM=99
while [[ -e "/tmp/.X${DISPLAY_NUM}-lock" || -S "/tmp/.X11-unix/X${DISPLAY_NUM}" ]]; do
    DISPLAY_NUM=$((DISPLAY_NUM + 1))
    if ((DISPLAY_NUM > 199)); then
        echo "no free X display number between :99 and :199" >&2
        exit 1
    fi
done
export DISPLAY=":$DISPLAY_NUM"
# Force X11 backend and software rendering when no hardware GPU is present.
unset WAYLAND_DISPLAY
export LIBGL_ALWAYS_SOFTWARE=1

WORK="$(mktemp -d)"
XVFB_PID=""
APP_PID=""
stop_app() {
    if [[ -n "$APP_PID" ]]; then
        kill "$APP_PID" 2>/dev/null || true
        wait "$APP_PID" 2>/dev/null || true
        APP_PID=""
    fi
}
cleanup() {
    stop_app
    [[ -n "$XVFB_PID" ]] && kill "$XVFB_PID" 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

Xvfb "$DISPLAY" -screen 0 "$SCREEN" -nolisten tcp >"$WORK/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 50); do
    [[ -S "/tmp/.X11-unix/X$DISPLAY_NUM" ]] && break
    sleep 0.1
done
[[ -S "/tmp/.X11-unix/X$DISPLAY_NUM" ]] || { echo "Xvfb did not start:" >&2; cat "$WORK/xvfb.log" >&2; exit 1; }

mkdir -p "$OUT_DIR"
REPORT="$OUT_DIR/report.txt"
: >"$REPORT"

start_app() {
    local sentinel="$1" log="$2"; shift 2
    rm -f "$sentinel"
    "$@" >"$log" 2>&1 &
    APP_PID=$!
    local t=$TIMEOUT_DECISECONDS
    while [[ ! -f "$sentinel" && $t -gt 0 ]] && kill -0 "$APP_PID" 2>/dev/null; do
        sleep 0.1
        t=$((t - 1))
    done
    [[ -f "$sentinel" ]]
}

grab() {
    timeout 30 import -window root -crop "${WINDOW_W}x${WINDOW_H}+0+0" +repage "$1"
}

verify_capture() {
    local screen="$1" png="$2" metrics="$3"
    python3 - "$screen" "$png" "$metrics" "$WINDOW_W" "$WINDOW_H" <<'PY'
import json
import subprocess
import sys

screen, png_path, metrics_path, want_w, want_h = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5])

errors = []
with open(metrics_path, encoding="utf-8") as fh:
    metrics = json.load(fh)

if not metrics.get("title_bar_present"):
    errors.append("metrics: title_bar_present is false")
if metrics.get("window_width", 0) < want_w - 2 or metrics.get("window_height", 0) < want_h - 2:
    errors.append(f"metrics: unexpected window size {metrics.get('window_width')}x{metrics.get('window_height')}")

if screen != "connect":
    if not metrics.get("sidebar_visible"):
        errors.append("metrics: sidebar_visible is false on signed-in screen")
    if not metrics.get("toolbar_present"):
        errors.append("metrics: toolbar_present is false on signed-in screen")

if screen in ("main-populated", "detail", "remove-dialog"):
    if int(metrics.get("torrent_count", 0)) <= 0:
        errors.append(f"metrics: expected non-zero torrent_count for {screen}, got {metrics.get('torrent_count')}")
if screen == "main-empty":
    if int(metrics.get("torrent_count", -1)) != 0:
        errors.append(f"metrics: expected torrent_count == 0 for main-empty, got {metrics.get('torrent_count')}")
if screen == "detail" and not metrics.get("detail_open"):
    errors.append("metrics: detail_open is false on detail screen")
if screen == "add-dialog" and not metrics.get("add_open"):
    errors.append("metrics: add_open is false on add-dialog screen")
if screen == "remove-dialog":
    if not metrics.get("remove_open"):
        errors.append("metrics: removal confirmation did not open")
    if metrics.get("marked_count") != metrics.get("torrent_count"):
        errors.append("metrics: selection does not cover the fixture list")
if screen == "rss" and int(metrics.get("rss_item_count", 0)) <= 0:
    errors.append(f"metrics: expected non-zero rss_item_count for rss, got {metrics.get('rss_item_count')}")

def inspect_region(crop: str | None) -> tuple[int, int, int, float]:
    cmd = ["identify"]
    if crop:
        # ImageMagick crops via convert -> identify so bounds are exact.
        p1 = subprocess.run(
            ["convert", png_path, "-crop", crop, "+repage", "miff:-"],
            capture_output=True,
            check=True,
        )
        p2 = subprocess.run(
            ["identify", "-format", "%w %h %k %[fx:standard_deviation]", "miff:-"],
            input=p1.stdout,
            capture_output=True,
            check=True,
        )
        out = p2.stdout.decode().strip()
    else:
        out = subprocess.check_output(
            ["identify", "-format", "%w %h %k %[fx:standard_deviation]", png_path],
            text=True,
        ).strip()
    w, h, colors, stddev = out.split()
    return int(w), int(h), int(colors), float(stddev)

w, h, colors, stddev = inspect_region(None)
if w != want_w or h != want_h:
    errors.append(f"image size {w}x{h} != {want_w}x{want_h}")
if colors < 8 or stddev < 0.005:
    errors.append(f"frame appears blank/uniform (colors={colors}, stddev={stddev:.5f})")

# Title bar band (top 36px): must render chrome/text, not a flat solid strip.
_, _, tb_colors, tb_std = inspect_region(f"{want_w}x36+0+0")
if tb_colors < 3 or tb_std < 0.002:
    errors.append(f"title bar strip looks blank (colors={tb_colors}, stddev={tb_std:.5f})")

# Signed-in sidebar band (left 220px below titlebar+menubar+toolbar).
if screen != "connect":
    _, _, sb_colors, sb_std = inspect_region("220x640+0+110")
    if sb_colors < 4 or sb_std < 0.002:
        errors.append(f"sidebar strip looks blank (colors={sb_colors}, stddev={sb_std:.5f})")

# Content region (right of sidebar) for populated screens must have rendered rows/controls.
if screen in ("main-populated", "detail", "rss", "settings", "add-dialog", "remove-dialog"):
    _, _, body_colors, body_std = inspect_region(f"{want_w - 220}x620+220+110")
    if body_colors < 6 or body_std < 0.004:
        errors.append(f"content region looks blank (colors={body_colors}, stddev={body_std:.5f})")

summary = (
    f"{screen}: {w}x{h} colors={colors} stddev={stddev:.4f} "
    f"titlebar_colors={tb_colors} torrents={metrics.get('torrent_count', 0)}"
)
if errors:
    print(f"FAIL {summary} :: " + "; ".join(errors), file=sys.stderr)
    sys.exit(1)
print(f"OK   {summary}")
PY
}

failed=0
total=0
declare -a SUMMARY_ROWS=()

for theme in "${THEMES[@]}"; do
    mkdir -p "$OUT_DIR/$theme"
    for screen in "${SCREENS[@]}"; do
        total=$((total + 1))
        sentinel="$WORK/ready-$theme-$screen"
        metrics="$OUT_DIR/$theme/$screen.metrics.json"
        log="$WORK/$theme-$screen.log"
        png="$OUT_DIR/$theme/$screen.png"
        printf "  [%-5s] %s\n" "$theme" "$screen"
        if ! start_app "$sentinel" "$log" "$BINARY" \
            --screen "$screen" \
            --theme "$theme" \
            --ready-file "$sentinel" \
            --metrics-file "$metrics"; then
            echo "  FAIL (no first frame; see log below): $screen [$theme]" >&2
            tail -n 30 "$log" >&2
            stop_app
            failed=$((failed + 1))
            SUMMARY_ROWS+=("| $screen | $theme | FAIL (no first frame) |")
            continue
        fi
        sleep "$SETTLE_SECONDS"
        if ! grab "$png"; then
            echo "  FAIL (capture): $screen [$theme]" >&2
            stop_app
            failed=$((failed + 1))
            SUMMARY_ROWS+=("| $screen | $theme | FAIL (capture) |")
            continue
        fi
        stop_app
        if verdict="$(verify_capture "$screen" "$png" "$metrics" 2>&1)"; then
            echo "  $verdict" | tee -a "$REPORT"
            SUMMARY_ROWS+=("| $screen | $theme | OK |")
        else
            echo "  $verdict" | tee -a "$REPORT" >&2
            if [[ -s "$log" ]]; then
                echo "  --- app log tail ($screen [$theme]) ---" >&2
                tail -n 40 "$log" >&2
            fi
            failed=$((failed + 1))
            SUMMARY_ROWS+=("| $screen | $theme | FAIL |")
        fi
    done
done

if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    {
        echo "### rtbit-fluent Xvfb screenshots"
        echo
        echo "| screen | theme | result |"
        echo "|---|---|---|"
        for row in "${SUMMARY_ROWS[@]}"; do
            echo "$row"
        done
    } >>"$GITHUB_STEP_SUMMARY"
fi

echo "Done: $((total - failed))/$total captures verified, output in $OUT_DIR/ (report: $REPORT)"
((failed == 0))
