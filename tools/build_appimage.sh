#!/usr/bin/env bash
# Build the WADlock Linux AppImage from an already-built release binary.
#
# Usage: tools/build_appimage.sh <wadlock-binary> <version> <out-dir> [appimagetool] [runtime-file]
set -euo pipefail

if [ $# -lt 3 ] || [ $# -gt 5 ]; then
    echo "Usage: $0 <wadlock-binary> <version> <out-dir> [appimagetool] [runtime-file]" >&2
    exit 2
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="$1"
VERSION="$2"
OUT="$3"
TOOL="${4:-${WADLOCK_APPIMAGETOOL:-appimagetool}}"
RUNTIME_FILE="${5:-}"

case "$VERSION" in
    *[!A-Za-z0-9._+-]* | "")
        echo "error: unsafe version '$VERSION'" >&2
        exit 2
        ;;
esac
if [ ! -x "$BIN" ]; then
    echo "error: wadlock binary not found or not executable: $BIN" >&2
    exit 1
fi
if ! command -v "$TOOL" >/dev/null 2>&1 && [ ! -x "$TOOL" ]; then
    echo "error: appimagetool not found: $TOOL" >&2
    exit 1
fi
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd -P)"
APP_DIR="$OUT/AppDir-wadlock"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/usr/bin"
cp "$BIN" "$APP_DIR/usr/bin/wadlock"
chmod 0755 "$APP_DIR/usr/bin/wadlock"
cp "$ROOT/assets/wadlock.png" "$APP_DIR/wadlock.png"
cp "$ROOT/assets/wadlock.svg" "$APP_DIR/wadlock.svg"
cat > "$APP_DIR/wadlock.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Version=1.0
Name=WADlock
GenericName=Game Library & Launcher
Comment=Organize and launch UZDoom profiles, WADs and mods
Exec=wadlock
Icon=wadlock
Terminal=false
Categories=Game;
Keywords=Doom;UZDoom;WAD;IWAD;Mod;Freedoom;Launcher;
StartupNotify=false
StartupWMClass=wadlock
DESKTOP
cat > "$APP_DIR/AppRun" <<'APPRUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/wadlock" "$@"
APPRUN
chmod 0755 "$APP_DIR/AppRun"

NAME="wadlock-${VERSION}-linux-x86_64.AppImage"
rm -f "$OUT/$NAME" "$OUT/$NAME.sha256"
APPIMAGETOOL_ARGS=(--no-appstream)
if [ -n "$RUNTIME_FILE" ]; then
    if [ ! -f "$RUNTIME_FILE" ]; then
        echo "error: AppImage runtime file not found: $RUNTIME_FILE" >&2
        exit 1
    fi
    APPIMAGETOOL_ARGS+=(--runtime-file "$RUNTIME_FILE")
fi
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" "${APPIMAGETOOL_ARGS[@]}" "$APP_DIR" "$OUT/$NAME"
rm -rf "$APP_DIR"
if [ ! -s "$OUT/$NAME" ]; then
    echo "error: appimagetool did not produce $OUT/$NAME" >&2
    exit 1
fi
(cd "$OUT" && sha256sum "$NAME" > "$NAME.sha256")
echo "Built $OUT/$NAME"
