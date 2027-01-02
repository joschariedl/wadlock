#!/usr/bin/env bash
# WADlock installer / uninstaller.
#
# Installs WADlock on Linux from a source checkout (building with Cargo) or
# from an extracted release tarball with a prebuilt wadlock binary next to this
# script. Default per-user install:
#   - the wadlock binary
#   - an application-menu entry (wadlock.desktop)
#   - 512px PNG + scalable SVG icons in the hicolor theme
#   - the branding/attribution notice

set -euo pipefail

BIN_NAME="wadlock"
DESKTOP_FILE_NAME="wadlock.desktop"
SOURCE_URL="https://github.com/joschariedl/wadlock"

SCOPE="user"
PREFIX=""
NO_BUILD=0
NO_DESKTOP=0
UNINSTALL=0
DELETE_DATA=0
ICON_INPUT=""

info() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
WADlock installer

Installs from a source checkout (built with Cargo), or from an extracted
release folder containing the prebuilt wadlock binary next to this script.
Installs an application-menu entry, icons and the branding notice.

Usage:
  ./install.sh [OPTIONS]
  ./install.sh --uninstall [OPTIONS]

Build:
  --no-build              In a source checkout, reuse target/release/wadlock
                          already built there (skips `cargo build --release --locked`).
                          Release folders with a bundled wadlock always use it.

Where to install:
  --user                  Per-user install (default): ~/.local/bin and
                          ${XDG_DATA_HOME:-~/.local/share}
  --system                System-wide install under /usr/local (requires root)
  --prefix DIR            Custom prefix: DIR/bin and DIR/share

Other:
  --icon PATH             Use a custom .svg or .png application icon
  --no-desktop            Skip the desktop entry, icons and notice (CLI only)
  --uninstall             Remove the installed binary, launcher, icons and
                          notice (your library, profiles, saves and artwork are
                          left untouched)
  --delete-data           With --uninstall, also permanently delete all
                          WADlock data on this PC: profiles, saves, settings,
                          artwork, downloads, caches and profile shortcuts.
                          Mod, map and game files added from elsewhere stay
                          untouched. This cannot be undone.
  -h, --help              Show this help

Environment:
  XDG_DATA_HOME           Data directory for per-user installs

Examples:
  ./install.sh
  ./install.sh --no-build
  ./install.sh --prefix "$HOME/.local"
  ./install.sh --uninstall
  ./install.sh --uninstall --delete-data
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        --delete-data)
            DELETE_DATA=1
            shift
            ;;
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --no-desktop)
            NO_DESKTOP=1
            shift
            ;;
        --user)
            SCOPE="user"
            shift
            ;;
        --system)
            SCOPE="system"
            shift
            ;;
        --prefix)
            [ $# -ge 2 ] || die "--prefix requires a directory."
            SCOPE="prefix"
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            SCOPE="prefix"
            PREFIX="${1#*=}"
            shift
            ;;
        --icon)
            [ $# -ge 2 ] || die "--icon requires a path."
            ICON_INPUT="$2"
            shift 2
            ;;
        --icon=*)
            ICON_INPUT="${1#*=}"
            shift
            ;;
        --)
            shift
            break
            ;;
        -*)
            die "Unknown option: $1 (try --help)."
            ;;
        *)
            die "Unexpected argument: $1 (try --help)."
            ;;
    esac
done
[ $# -eq 0 ] || die "Unexpected argument: $1 (try --help)."

# Locate this script, if it is a real file.
SCRIPT_SOURCE="${BASH_SOURCE:-}"
if [ -n "$SCRIPT_SOURCE" ] && [ -f "$SCRIPT_SOURCE" ]; then
    SCRIPT_DIR="$(cd -- "$(dirname -- "$SCRIPT_SOURCE")" && pwd -P)"
else
    SCRIPT_SOURCE=""
    SCRIPT_DIR=""
fi

if [ "$DELETE_DATA" -eq 1 ] && [ "$UNINSTALL" -eq 0 ]; then
    die "--delete-data can only be used together with --uninstall."
fi

# ── Install locations ───────────────────────────────────────────────────────

expand_home() {
    case "$1" in
        "~") printf '%s' "$HOME" ;;
        "~/"*) printf '%s/%s' "$HOME" "${1#\~/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

if [ "$SCOPE" = "system" ] || [ "$SCOPE" = "prefix" ]; then
    if [ "$SCOPE" = "system" ]; then
        PREFIX="/usr/local"
        if [ "$(id -u)" -ne 0 ]; then
            die "--system installs under /usr/local and needs root. Run it with sudo, or use the default per-user install."
        fi
    else
        [ -n "$PREFIX" ] || die "--prefix requires a non-empty directory."
        PREFIX="$(expand_home "$PREFIX")"
        case "$PREFIX" in
            /*) ;;
            *) die "--prefix must be an absolute path." ;;
        esac
        PREFIX="${PREFIX%/}"
        [ -n "$PREFIX" ] || die "--prefix can't be /."
        if [ "$UNINSTALL" -eq 0 ] && [ ! -d "$PREFIX" ] && ! mkdir -p -- "$PREFIX" 2>/dev/null; then
            die "Couldn't create prefix directory: $PREFIX"
        fi
    fi
    BIN_DIR="$PREFIX/bin"
    DATA_DIR="$PREFIX/share"
else
    [ -n "${HOME:-}" ] || die "HOME isn't set; use --prefix for a custom location."
    BIN_DIR="$HOME/.local/bin"
    DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
    DATA_DIR="${DATA_DIR%/}"
    case "$DATA_DIR" in
        /*) ;;
        *) die "XDG_DATA_HOME must be an absolute path." ;;
    esac
fi

APPS_DIR="$DATA_DIR/applications"
ICON_SVG_DIR="$DATA_DIR/icons/hicolor/scalable/apps"
ICON_PNG_DIR="$DATA_DIR/icons/hicolor/512x512/apps"
DOC_DIR="$DATA_DIR/doc/wadlock"
ICON_SVG_DEST="$ICON_SVG_DIR/wadlock.svg"
ICON_PNG_DEST="$ICON_PNG_DIR/wadlock.png"
NOTICE_DEST="$DOC_DIR/BRANDING-NOTICE.md"
DESKTOP_DEST="$APPS_DIR/$DESKTOP_FILE_NAME"

# ── Small helpers ───────────────────────────────────────────────────────────

refresh_caches() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1 && [ -d "$DATA_DIR/icons/hicolor" ]; then
        gtk-update-icon-cache -q -t -f "$DATA_DIR/icons/hicolor" >/dev/null 2>&1 || true
    fi
}

desktop_exec_quote() {
    # Quote one argument for a Desktop Entry Exec= value per the freedesktop
    # Desktop Entry spec: wrap in double quotes and escape \ " ` $; % becomes %%.
    local input="$1"
    local out="" i ch
    for ((i = 0; i < ${#input}; i++)); do
        ch="${input:i:1}"
        case "$ch" in
            '\') out+='\\' ;;
            '"') out+='\"' ;;
            '`') out+='\`' ;;
            '$') out+='\$' ;;
            '%') out+='%%' ;;
            *) out+="$ch" ;;
        esac
    done
    printf '"%s"' "$out"
}

# ── Uninstall ───────────────────────────────────────────────────────────────

if [ "$UNINSTALL" -eq 1 ]; then
    if [ "$DELETE_DATA" -eq 0 ] && [ -t 0 ]; then
        printf 'Also delete all WADlock data on this PC? (profiles, saves, settings, artwork, downloads, caches and profile shortcuts; mod/map/game files added elsewhere stay untouched) [y/N] '
        answer=""
        read -r answer || true
        case "$answer" in
            y | Y | yes | YES) DELETE_DATA=1 ;;
        esac
    fi

    delete_data_fallback() {
        local roots=()
        if [ -n "${WADLOCK_HOME:-}" ]; then
            roots=("$WADLOCK_HOME/config" "$WADLOCK_HOME/data" "$WADLOCK_HOME/cache")
        else
            local cfg_base="${XDG_CONFIG_HOME:-$HOME/.config}"
            local data_base="${XDG_DATA_HOME:-$HOME/.local/share}"
            local cache_base="${XDG_CACHE_HOME:-$HOME/.cache}"
            roots=("$cfg_base/wadlock" "$data_base/wadlock" "$cache_base/wadlock")
            for shortcut in "$APPS_DIR"/wadlock-*.desktop; do
                [ -e "$shortcut" ] || [ -L "$shortcut" ] || continue
                rm -f -- "$shortcut" || warn "Couldn't remove profile shortcut $shortcut"
            done
        fi
        for root in "${roots[@]}"; do
            if [ -e "$root" ] || [ -L "$root" ]; then
                rm -rf -- "$root" || die "Couldn't delete WADlock data at $root"
                info "Deleted WADlock data $root"
            fi
        done
    }

    deleted_data=0
    if [ "$DELETE_DATA" -eq 1 ]; then
        cli_deleted=0
        if [ -x "$BIN_DIR/$BIN_NAME" ] && "$BIN_DIR/$BIN_NAME" --delete-all-data >/dev/null 2>&1; then
            cli_deleted=1
        fi
        if [ "$cli_deleted" -eq 0 ]; then
            delete_data_fallback
        fi
        deleted_data=1
    fi

    removed=0
    for target in "$BIN_DIR/$BIN_NAME" "$BIN_DIR/wadlock-install.json" "$DESKTOP_DEST" "$ICON_SVG_DEST" "$ICON_PNG_DEST" "$NOTICE_DEST"; do
        if [ -e "$target" ] || [ -L "$target" ]; then
            rm -f -- "$target"
            info "Removed $target"
            removed=1
        fi
    done
    if [ "$removed" -eq 0 ]; then
        info "No WADlock installation was found in $BIN_DIR or $APPS_DIR."
    else
        refresh_caches
    fi
    if [ "$deleted_data" -eq 1 ]; then
        info "Deleted all WADlock data. Mod, map and game files you added from elsewhere were left untouched."
    else
        info "Uninstalled WADlock. Your library and game data were left untouched."
        info "To also delete all WADlock data on this PC, run: $0 --uninstall --delete-data"
    fi
    exit 0
fi

# ── Source checkout / release bundle & build ────────────────────────────────

has_assets() {
    [ -n "$SCRIPT_DIR" ] &&
        [ -f "$SCRIPT_DIR/assets/wadlock.svg" ] &&
        [ -f "$SCRIPT_DIR/assets/wadlock.png" ] &&
        [ -f "$SCRIPT_DIR/assets/BRANDING-NOTICE.md" ]
}

is_source_tree() {
    has_assets &&
        [ -f "$SCRIPT_DIR/Cargo.toml" ] &&
        [ -f "$SCRIPT_DIR/crates/wadlock-app/Cargo.toml" ]
}

is_release_bundle() {
    has_assets &&
        [ -f "$SCRIPT_DIR/$BIN_NAME" ] &&
        [ -x "$SCRIPT_DIR/$BIN_NAME" ]
}

if ! command -v install >/dev/null 2>&1; then
    die "The 'install' command (GNU coreutils) is required."
fi

INSTALL_KIND=""
if is_source_tree; then
    INSTALL_KIND="linux_source"
    BINARY_SRC="$SCRIPT_DIR/target/release/wadlock"
    if [ "$NO_BUILD" -eq 1 ]; then
        [ -x "$BINARY_SRC" ] || die "--no-build was given but $BINARY_SRC doesn't exist. Run ./install.sh without --no-build first."
    else
        command -v cargo >/dev/null 2>&1 || die "cargo wasn't found. Install Rust 1.95 or newer from https://rustup.rs, then run ./install.sh again."
        if ! command -v pkg-config >/dev/null 2>&1 || ! pkg-config --exists libudev 2>/dev/null; then
            die "Controller support needs pkg-config and the libudev development files.
    Debian/Ubuntu: sudo apt install pkg-config libudev-dev
    Fedora: sudo dnf install pkgconf-pkg-config systemd-devel
    Arch: sudo pacman -S pkgconf systemd-libs"
        fi
        info "Building WADlock in release mode from $SCRIPT_DIR ..."
        (cd "$SCRIPT_DIR" && cargo build --release --locked)
        [ -x "$BINARY_SRC" ] || die "The build finished but $BINARY_SRC wasn't produced."
    fi
elif is_release_bundle; then
    INSTALL_KIND="linux_tarball"
    BINARY_SRC="$SCRIPT_DIR/$BIN_NAME"
    info "Using the bundled prebuilt wadlock binary in $SCRIPT_DIR."
else
    die "Run this script from a WADlock source checkout or an extracted release folder. Clone or download it from:
    git clone ${SOURCE_URL}.git
    cd wadlock
    ./install.sh"
fi

VERSION_OUTPUT="$("$BINARY_SRC" --version 2>/dev/null || true)"
case "$VERSION_OUTPUT" in
    "wadlock "*) ;;
    *) die "The built file doesn't look like a WADlock binary (--version returned: $VERSION_OUTPUT)." ;;
esac
DETECTED_VERSION="${VERSION_OUTPUT#wadlock }"

# ── Icons and attribution notice (from this checkout) ───────────────────────

ICON_SVG_SRC=""
ICON_PNG_SRC=""
NOTICE_SRC="$SCRIPT_DIR/assets/BRANDING-NOTICE.md"

if [ -n "$ICON_INPUT" ]; then
    [ -f "$ICON_INPUT" ] || die "Icon file not found: $ICON_INPUT"
    case "$ICON_INPUT" in
        *.svg | *.SVG) ICON_SVG_SRC="$ICON_INPUT" ;;
        *.png | *.PNG) ICON_PNG_SRC="$ICON_INPUT" ;;
        *) die "--icon must be a .svg or .png file." ;;
    esac
else
    ICON_SVG_SRC="$SCRIPT_DIR/assets/wadlock.svg"
    ICON_PNG_SRC="$SCRIPT_DIR/assets/wadlock.png"
fi

# ── Install ─────────────────────────────────────────────────────────────────

install_dir_checked() {
    mkdir -p -- "$1" || die "Couldn't create directory: $1"
}

install_file_atomic() {
    local src="$1" dest="$2" mode="$3"
    local dir tmp
    dir="$(dirname -- "$dest")"
    install_dir_checked "$dir"
    tmp="$dir/.$(basename -- "$dest").tmp.$$"
    if ! install -m "$mode" -- "$src" "$tmp"; then
        rm -f -- "$tmp"
        die "Couldn't write $dest"
    fi
    mv -f -- "$tmp" "$dest"
}

install_dir_checked "$BIN_DIR"
BIN_DIR_ABS="$(cd -- "$BIN_DIR" && pwd -P)"
TARGET_BIN="$BIN_DIR_ABS/$BIN_NAME"

BINARY_SRC_ABS="$(cd -- "$(dirname -- "$BINARY_SRC")" && pwd -P)/$(basename -- "$BINARY_SRC")"
if [ "$BINARY_SRC_ABS" != "$TARGET_BIN" ]; then
    install_file_atomic "$BINARY_SRC" "$TARGET_BIN" 0755
else
    info "Binary is already in place at $TARGET_BIN"
fi

if [ "$NO_DESKTOP" -eq 0 ]; then
    if [ -n "$ICON_SVG_SRC" ]; then
        install_file_atomic "$ICON_SVG_SRC" "$ICON_SVG_DEST" 0644
    fi
    if [ -n "$ICON_PNG_SRC" ]; then
        install_file_atomic "$ICON_PNG_SRC" "$ICON_PNG_DEST" 0644
    fi
    install_file_atomic "$NOTICE_SRC" "$NOTICE_DEST" 0644

    case "$TARGET_BIN" in
        *$'\n'* | *$'\r'*) die "Couldn't write a desktop entry: the install path contains a newline." ;;
    esac
    install_dir_checked "$APPS_DIR"
    DESKTOP_TMP="$APPS_DIR/.wadlock.tmp.$$.desktop"
    DESKTOP_EXEC="$(desktop_exec_quote "$TARGET_BIN")"
    cat >"$DESKTOP_TMP" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=WADlock
GenericName=Game Library & Launcher
Comment=Organize and launch UZDoom profiles, WADs and mods
Exec=${DESKTOP_EXEC}
Icon=wadlock
Terminal=false
Categories=Game;
Keywords=Doom;UZDoom;WAD;IWAD;Mod;Freedoom;Launcher;
StartupNotify=false
StartupWMClass=wadlock
EOF
    chmod 0644 "$DESKTOP_TMP"
    if command -v desktop-file-validate >/dev/null 2>&1; then
        if ! desktop-file-validate "$DESKTOP_TMP"; then
            rm -f -- "$DESKTOP_TMP"
            die "The generated desktop entry failed desktop-file-validate."
        fi
    fi
    mv -f -- "$DESKTOP_TMP" "$DESKTOP_DEST"
    refresh_caches
fi

# Install manifest next to the binary: lets WADlock recognize how it was
# installed (release tarball vs source build) for its safe in-app updater.
json_escape() {
    local value="$1"
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    value="${value//$'\n'/\\n}"
    value="${value//$'\r'/\\r}"
    value="${value//$'\t'/\\t}"
    printf '%s' "$value"
}
MANIFEST_DEST="$BIN_DIR_ABS/wadlock-install.json"
MANIFEST_TMP="$BIN_DIR_ABS/.wadlock-install.json.tmp.$$"
if ! printf '{\n  "schema": 1,\n  "kind": "%s",\n  "version": "%s"\n}\n' \
    "$INSTALL_KIND" "$(json_escape "$DETECTED_VERSION")" >"$MANIFEST_TMP"; then
    rm -f -- "$MANIFEST_TMP"
    die "Couldn't write the install manifest $MANIFEST_DEST"
fi
chmod 0644 "$MANIFEST_TMP"
mv -f -- "$MANIFEST_TMP" "$MANIFEST_DEST"

# ── Summary ─────────────────────────────────────────────────────────────────

info "Installed WADlock ${DETECTED_VERSION} (built locally from source)"
printf '    Binary:  %s\n' "$TARGET_BIN"
if [ "$NO_DESKTOP" -eq 0 ]; then
    printf '    Launcher: %s\n' "$DESKTOP_DEST"
    if [ -n "$ICON_SVG_SRC" ]; then
        printf '    Icon:    %s\n' "$ICON_SVG_DEST"
    fi
    if [ -n "$ICON_PNG_SRC" ]; then
        printf '    Icon:    %s\n' "$ICON_PNG_DEST"
    fi
    printf '    Notice:  %s\n' "$NOTICE_DEST"
else
    info "Skipped desktop entry, icons and branding notice (--no-desktop)."
fi
case ":${PATH:-}:" in
    *":$BIN_DIR_ABS:"*) ;;
    *)
        warn "$BIN_DIR_ABS isn't in your PATH."
        printf '         The application launcher works without it. For the CLI, add:\n'
        printf '             export PATH="%s:$PATH"\n' "$BIN_DIR_ABS"
        ;;
esac
info "Launch WADlock from your application launcher, or run: $TARGET_BIN"
if [ -n "$SCRIPT_SOURCE" ]; then
    info "Uninstall later with: $0 --uninstall"
else
    info "Uninstall later by running the installer again with --uninstall."
fi
