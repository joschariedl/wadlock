#!/usr/bin/env bash
# Capture the twelve WADlock website screenshots from a release build.
#
# Usage: tools/capture_screenshots.sh [--binary PATH] [--out DIR] [--guide PATH]
#
# Starts an isolated headless sway compositor at 1920x1200 (16:10), builds a
# temporary demo library with tools/prepare_screenshot_demo.py, and captures
# every `wadlock --screenshot <scene>` scene with grim. The real WADlock
# library is never touched.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${WADLOCK_SCREENSHOT_BIN:-$ROOT/target/release/wadlock}"
OUT="$ROOT/screenshots"
GUIDE="$OUT/SCREENSHOTS.md"
DEMO=""
VERSION=""

usage() {
  cat <<EOF
Usage: $0 [options]

Options:
  --binary PATH   WADlock release binary to capture (default: $ROOT/target/release/wadlock)
  --out DIR       Directory for the PNG screenshots (default: $ROOT/screenshots)
  --guide PATH    Markdown guide to copy into the output directory
  --version VER   Release version to stamp into the copied guide
  --demo DIR      Directory to use for the generated demo library (default: temp dir)
  -h, --help      Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary) BIN="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --guide) GUIDE="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --demo) DEMO="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [[ ! -x "$BIN" ]]; then
  echo "WADlock binary not found or not executable: $BIN" >&2
  echo "Build it first with: cargo build --release --locked" >&2
  exit 1
fi
for tool in sway grim python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Required tool '$tool' was not found on PATH." >&2
    exit 1
  fi
done

mkdir -p "$OUT"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/wadlock-screenshots.XXXXXX")"
if [[ -z "$DEMO" ]]; then
  DEMO="$TMP/demo"
fi
RT="$TMP/rt"
SWAY_PID=""
APP_PID=""

cleanup() {
  if [[ -n "$APP_PID" ]]; then
    kill "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
  fi
  if [[ -n "$SWAY_PID" ]]; then
    kill "$SWAY_PID" 2>/dev/null || true
    wait "$SWAY_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

python3 "$ROOT/tools/prepare_screenshot_demo.py" "$DEMO" >/dev/null
mkdir -p "$RT"
chmod 700 "$RT"
cat > "$TMP/sway.conf" <<EOF
output HEADLESS-1 resolution 1920x1200
output * bg #111111 solid_color
default_border none
default_floating_border none
EOF

start_sway() {
  local renderer="$1"
  local log="$TMP/sway-${renderer}.log"
  XDG_RUNTIME_DIR="$RT" WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER="$renderer" \
    sway -c "$TMP/sway.conf" -d > "$log" 2>&1 &
  SWAY_PID=$!
  for _ in $(seq 1 100); do
    [[ -S "$RT/wayland-1" ]] && return 0
    if ! kill -0 "$SWAY_PID" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  kill "$SWAY_PID" 2>/dev/null || true
  wait "$SWAY_PID" 2>/dev/null || true
  SWAY_PID=""
  return 1
}

renderer="${WADLOCK_SCREENSHOT_RENDERER:-}"
if [[ -z "$renderer" ]]; then
  # wlroots 0.19's GLES2 headless backend needs a DRM render node; GPU-less CI
  # runners have none, so use the software pixman renderer there (and retry
  # with it if a detected render node still fails).
  if compgen -G "/dev/dri/renderD*" >/dev/null; then
    renderer="gles2"
  else
    renderer="pixman"
  fi
fi
if ! start_sway "$renderer"; then
  if [[ "$renderer" != "pixman" ]]; then
    echo "Headless sway failed with WLR_RENDERER=${renderer}; retrying with pixman." >&2
    rm -f "$RT/wayland-1"
    if ! start_sway pixman; then
      echo "Headless sway did not create a Wayland socket." >&2
      tail -n 40 "$TMP/sway-pixman.log" >&2 || true
      exit 1
    fi
  else
    echo "Headless sway did not create a Wayland socket." >&2
    tail -n 40 "$TMP/sway-${renderer}.log" >&2 || true
    exit 1
  fi
fi
export XDG_RUNTIME_DIR="$RT"
export WAYLAND_DISPLAY="wayland-1"
export SWAYSOCK
SWAYSOCK="$(ls "$RT"/sway-ipc.*.sock 2>/dev/null | head -n 1 || true)"
if [[ -z "$SWAYSOCK" ]]; then
  echo "Headless sway did not create a Sway IPC socket." >&2
  exit 1
fi
export WADLOCK_HOME="$DEMO"
export XDG_DATA_HOME="$DEMO/xdg-data"
export XDG_CONFIG_HOME="$DEMO/xdg-config"
export XDG_CACHE_HOME="$DEMO/xdg-cache"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME"
unset DISPLAY || true

SCENES=(
  01-library
  02-profile-overview
  03-profile-load-order
  04-profile-artwork
  05-profile-keymap
  06-mod-library
  07-map-library
  08-map-library-files
  09-options-video
  10-mod-options
  11-settings
  12-engine-iwads
)

for scene in "${SCENES[@]}"; do
  rm -f "$DEMO/config/gui.lock"
  "$BIN" --screenshot "$scene" > "$TMP/app-$scene.log" 2>&1 &
  APP_PID=$!
  # Give the app time to map its window, decode artwork and finish background
  # compatibility/mod-option scanning before capturing the frame. The first
  # scene on a fresh runner can take longer while shader/GL caches warm up.
  for _ in $(seq 1 100); do
    if swaymsg -t get_tree 2>/dev/null | grep -q '"app_id": "wadlock"'; then
      break
    fi
    sleep 0.1
  done
  sleep 7
  captured=0
  for _ in 1 2 3; do
    grim -o HEADLESS-1 "$OUT/$scene.png"
    if [[ -s "$OUT/$scene.png" ]] && (( $(stat -c%s "$OUT/$scene.png") > 30000 )); then
      captured=1
      break
    fi
    sleep 3
  done
  if [[ "$captured" != 1 ]]; then
    echo "Failed to capture a rendered frame for $scene (blank or missing PNG)" >&2
    kill "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
    APP_PID=""
    rm -f "$DEMO/config/gui.lock"
    exit 1
  fi
  kill "$APP_PID" 2>/dev/null || true
  wait "$APP_PID" 2>/dev/null || true
  APP_PID=""
  rm -f "$DEMO/config/gui.lock"
done

if [[ -f "$GUIDE" ]]; then
  if [[ "$(readlink -f "$GUIDE")" != "$(readlink -f "$OUT/SCREENSHOTS.md" 2>/dev/null || echo "$OUT/SCREENSHOTS.md")" ]]; then
    cp "$GUIDE" "$OUT/SCREENSHOTS.md"
  fi
  if [[ -n "$VERSION" ]]; then
    python3 - "$OUT/SCREENSHOTS.md" "$VERSION" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
version = sys.argv[2]
minor = version.rsplit("beta.", 1)[-1] if "beta." in version else ""
text = path.read_text()
text = re.sub(r"0\.1\.0-beta\.\d+", version, text)
if minor:
    text = re.sub(r"\bBeta \d+ highlights\b", f"Beta {minor} highlights", text)
    text = re.sub(r"\bbeta \d+ release build\b", f"beta {minor} release build", text)
path.write_text(text)
PY
  fi
fi

python3 "$ROOT/tools/check_screenshots.py" "$OUT"

echo "Captured ${#SCENES[@]} screenshots into $OUT"
