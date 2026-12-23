#!/usr/bin/env bash
# Wadlock installer / uninstaller.
#
# Per-user by default. Installs:
#   - the wadlock binary
#   - an application-menu entry (wadlock.desktop)
#   - 512px PNG + scalable SVG icons in the hicolor theme
#
# Run from a Wadlock source checkout to build and install it locally, or run
# the same script standalone (for example via curl) to install a published
# GitHub release. Releases are checksum-verified before anything is installed.

set -euo pipefail

REPO="joschariedl/wadlock"
BIN_NAME="wadlock"
DESKTOP_FILE_NAME="wadlock.desktop"
LATEST_API="https://api.github.com/repos/${REPO}/releases/latest"
DEFAULT_RELEASE_BASE="https://github.com/${REPO}/releases/download"

MODE="auto"
BINARY_INPUT=""
RELEASE_VERSION=""
SCOPE="user"
PREFIX=""
NO_BUILD=0
NO_DESKTOP=0
UNINSTALL=0
ICON_INPUT=""

WORK_DIR=""

info() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Wadlock installer

Usage:
  ./install.sh [OPTIONS]
  curl -fsSL https://raw.githubusercontent.com/joschariedl/wadlock/main/install.sh | bash
  ./install.sh --uninstall [--system | --prefix DIR]

Installing with no mode option:
  - from a source checkout: builds target/release/wadlock with Cargo and installs it
  - when run standalone: downloads the latest published GitHub release and verifies
    its SHA-256 checksum

Source / release selection:
  --source, --from-source   Build and install from the local source checkout
  --release                 Download and install a published GitHub release
  --version VERSION         Install a specific release (for example 0.1.0 or v0.1.0)
  --binary PATH             Install an existing wadlock binary
  --no-build                With --source, reuse target/release/wadlock if present
  --icon PATH               Use a custom .svg or .png application icon

Where to install:
  --user                    Per-user install (default): ~/.local/bin and
                            ${XDG_DATA_HOME:-~/.local/share}
  --system                  System-wide install under /usr/local (requires root)
  --prefix DIR              Custom prefix: DIR/bin and DIR/share

Other:
  --no-desktop              Skip the desktop entry and icons (CLI install only)
  --uninstall               Remove the binary, launcher entry and installed icons
                            (your library, profiles, saves and artwork are kept)
  -h, --help                Show this help

Environment:
  XDG_DATA_HOME             Data directory for per-user installs
  GITHUB_TOKEN              Optional token used only for the GitHub release lookup
  WADLOCK_RELEASE_BASE_URL  Override the release download base URL (mirrors/testing)

Examples:
  ./install.sh
  ./install.sh --source --no-build
  ./install.sh --release --version 0.1.0
  ./install.sh --prefix "$HOME/.local"
  ./install.sh --uninstall
EOF
}

set_mode() {
    local new_mode="$1"
    if [ "$MODE" = "auto" ]; then
        MODE="$new_mode"
    elif [ "$MODE" != "$new_mode" ]; then
        die "Choose only one of --source, --release or --binary."
    fi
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
        --source | --from-source)
            set_mode source
            shift
            ;;
        --release)
            set_mode release
            shift
            ;;
        --binary)
            [ $# -ge 2 ] || die "--binary requires a path."
            set_mode binary
            BINARY_INPUT="$2"
            shift 2
            ;;
        --binary=*)
            set_mode binary
            BINARY_INPUT="${1#*=}"
            shift
            ;;
        --version)
            [ $# -ge 2 ] || die "--version requires a release version, for example 0.1.0."
            if [ "$MODE" != "auto" ] && [ "$MODE" != "release" ]; then
                die "--version can only be combined with --release."
            fi
            MODE="release"
            RELEASE_VERSION="$2"
            shift 2
            ;;
        --version=*)
            if [ "$MODE" != "auto" ] && [ "$MODE" != "release" ]; then
                die "--version can only be combined with --release."
            fi
            MODE="release"
            RELEASE_VERSION="${1#*=}"
            shift
            ;;
        --system)
            SCOPE="system"
            shift
            ;;
        --user)
            SCOPE="user"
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
        --no-build)
            NO_BUILD=1
            shift
            ;;
        --no-desktop)
            NO_DESKTOP=1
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

# Locate this script, if it is a real file (not piped via curl | bash).
SCRIPT_SOURCE="${BASH_SOURCE:-}"
if [ -n "$SCRIPT_SOURCE" ] && [ -f "$SCRIPT_SOURCE" ]; then
    SCRIPT_DIR="$(cd -- "$(dirname -- "$SCRIPT_SOURCE")" && pwd -P)"
else
    SCRIPT_SOURCE=""
    SCRIPT_DIR=""
fi

is_source_tree() {
    [ -n "$SCRIPT_DIR" ] &&
        [ -f "$SCRIPT_DIR/Cargo.toml" ] &&
        [ -f "$SCRIPT_DIR/crates/wadlock-app/Cargo.toml" ]
}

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
        [ -n "$PREFIX" ] || die "--prefix cannot be /."
        if [ "$UNINSTALL" -eq 0 ] && [ ! -d "$PREFIX" ] && ! mkdir -p -- "$PREFIX" 2>/dev/null; then
            die "Cannot create prefix directory: $PREFIX"
        fi
    fi
    BIN_DIR="$PREFIX/bin"
    DATA_DIR="$PREFIX/share"
else
    [ -n "${HOME:-}" ] || die "HOME is not set; use --prefix for a custom location."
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
ICON_SVG_DEST="$ICON_SVG_DIR/wadlock.svg"
ICON_PNG_DEST="$ICON_PNG_DIR/wadlock.png"
DOC_DIR="$DATA_DIR/doc/wadlock"
NOTICE_DEST="$DOC_DIR/BRANDING-NOTICE.md"
DESKTOP_DEST="$APPS_DIR/$DESKTOP_FILE_NAME"

# ── Small helpers ───────────────────────────────────────────────────────────

cleanup() {
    if [ -n "$WORK_DIR" ] && [ -d "$WORK_DIR" ]; then
        rm -rf -- "$WORK_DIR"
    fi
}
trap cleanup EXIT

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

sha256_of_file() {
    local file="$1" hash
    if command -v sha256sum >/dev/null 2>&1; then
        hash="$(sha256sum -- "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        hash="$(shasum -a 256 -- "$file" | awk '{print $1}')"
    elif command -v openssl >/dev/null 2>&1; then
        hash="$(openssl dgst -sha256 -- "$file" | awk '{print $NF}')"
    else
        die "A SHA-256 tool is required (sha256sum, shasum or openssl)."
    fi
    printf '%s' "$hash" | tr '[:upper:]' '[:lower:]'
}

download_file() {
    local url="$1" dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --connect-timeout 20 --retry 2 -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget -q --timeout=30 --tries=2 -O "$dest" "$url"
    else
        die "Downloading a release needs curl or wget."
    fi
}

download_latest_json() {
    local dest="$1"
    if command -v curl >/dev/null 2>&1; then
        local args=(-fsSL --connect-timeout 20 --retry 2)
        if [ -n "${GITHUB_TOKEN:-}" ]; then
            args+=(-H "Authorization: Bearer ${GITHUB_TOKEN}" -H "Accept: application/vnd.github+json")
        fi
        curl "${args[@]}" -o "$dest" "$LATEST_API"
    elif command -v wget >/dev/null 2>&1; then
        if [ -n "${GITHUB_TOKEN:-}" ]; then
            wget -q --timeout=30 --tries=2 --header="Authorization: Bearer ${GITHUB_TOKEN}" -O "$dest" "$LATEST_API"
        else
            wget -q --timeout=30 --tries=2 -O "$dest" "$LATEST_API"
        fi
    else
        die "Downloading a release needs curl or wget."
    fi
}

# ── Uninstall ───────────────────────────────────────────────────────────────

if [ "$UNINSTALL" -eq 1 ]; then
    removed=0
    for target in "$BIN_DIR/$BIN_NAME" "$DESKTOP_DEST" "$ICON_SVG_DEST" "$ICON_PNG_DEST" "$NOTICE_DEST"; do
        if [ -e "$target" ] || [ -L "$target" ]; then
            rm -f -- "$target"
            info "Removed $target"
            removed=1
        fi
    done
    if [ "$removed" -eq 0 ]; then
        info "No Wadlock installation was found in $BIN_DIR or $APPS_DIR."
    else
        refresh_caches
        info "Uninstalled Wadlock. Your library and game data were left untouched."
    fi
    exit 0
fi

# ── Resolve mode ────────────────────────────────────────────────────────────

if [ "$MODE" = "auto" ]; then
    if is_source_tree; then
        MODE="source"
    else
        MODE="release"
    fi
fi

if [ "$NO_BUILD" -eq 1 ] && [ "$MODE" != "source" ]; then
    die "--no-build can only be used with a source checkout (--source)."
fi
if [ -n "$ICON_INPUT" ] && [ ! -f "$ICON_INPUT" ]; then
    die "Icon file not found: $ICON_INPUT"
fi
if ! command -v install >/dev/null 2>&1; then
    die "The 'install' command (GNU coreutils) is required."
fi

BINARY_SRC=""
ICON_SVG_SRC=""
ICON_PNG_SRC=""
NOTICE_SRC=""

resolve_icons_from_dir() {
    local dir="$1"
    if [ -f "$dir/wadlock.svg" ]; then
        ICON_SVG_SRC="$dir/wadlock.svg"
    fi
    if [ -f "$dir/wadlock.png" ]; then
        ICON_PNG_SRC="$dir/wadlock.png"
    fi
}

resolve_notice_from_dir() {
    local dir="$1"
    if [ -z "$NOTICE_SRC" ] && [ -f "$dir/BRANDING-NOTICE.md" ]; then
        NOTICE_SRC="$dir/BRANDING-NOTICE.md"
    fi
}

if [ -n "$ICON_INPUT" ]; then
    case "$ICON_INPUT" in
        *.svg | *.SVG) ICON_SVG_SRC="$ICON_INPUT" ;;
        *.png | *.PNG) ICON_PNG_SRC="$ICON_INPUT" ;;
        *) die "--icon must be a .svg or .png file." ;;
    esac
fi

# ── Source install ──────────────────────────────────────────────────────────

if [ "$MODE" = "source" ]; then
    is_source_tree || die "No Wadlock source checkout was found next to this script. Run ./install.sh from the repository, or use --release."
    BINARY_SRC="$SCRIPT_DIR/target/release/wadlock"
    if [ "$NO_BUILD" -eq 1 ]; then
        [ -x "$BINARY_SRC" ] || die "--no-build was given but $BINARY_SRC does not exist. Run without --no-build first."
    else
        command -v cargo >/dev/null 2>&1 || die "cargo was not found. Install Rust from https://rustup.rs, or install a published release with --release."
        info "Building Wadlock in release mode from $SCRIPT_DIR ..."
        (cd "$SCRIPT_DIR" && cargo build --release --locked)
        [ -x "$BINARY_SRC" ] || die "The build finished but $BINARY_SRC was not produced."
    fi
    if [ -z "$ICON_INPUT" ]; then
        resolve_icons_from_dir "$SCRIPT_DIR/assets"
    fi
    resolve_notice_from_dir "$SCRIPT_DIR/assets"
fi

# ── Release download ────────────────────────────────────────────────────────

if [ "$MODE" = "release" ]; then
    [ "$(uname -s)" = "Linux" ] || die "Published Wadlock releases are currently Linux-only."
    case "$(uname -m)" in
        x86_64 | amd64) ARCH="x86_64" ;;
        aarch64 | arm64) ARCH="aarch64" ;;
        *) die "Unsupported architecture: $(uname -m)" ;;
    esac

    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/wadlock-install.XXXXXX")"

    tags_to_try=()
    if [ -n "$RELEASE_VERSION" ]; then
        VERSION="${RELEASE_VERSION#v}"
        [ -n "$VERSION" ] || die "--version cannot be empty."
        tags_to_try=("v${VERSION}")
        if [ "$RELEASE_VERSION" != "v${VERSION}" ]; then
            tags_to_try+=("${VERSION}")
        fi
    else
        info "Looking up the latest Wadlock release..."
        if ! download_latest_json "$WORK_DIR/latest.json"; then
            die "Could not look up the latest Wadlock release. Check your network connection, or install from a source checkout with --source."
        fi
        latest_tag="$(grep -o '"tag_name"[[:space:]]*:[[:space:]]*"[^"]*"' "$WORK_DIR/latest.json" | head -n 1 | sed 's/.*"//; s/"$//')"
        [ -n "$latest_tag" ] || die "GitHub did not return a release tag. No release may be published yet; use --source from a checkout, or pass --version once a release exists."
        VERSION="${latest_tag#v}"
        tags_to_try=("$latest_tag")
    fi

    RELEASE_BASE="${WADLOCK_RELEASE_BASE_URL:-$DEFAULT_RELEASE_BASE}"
    RELEASE_BASE="${RELEASE_BASE%/}"
    ASSET_NAME="wadlock-${VERSION}-${ARCH}-linux.tar.gz"
    ARCHIVE_PATH="$WORK_DIR/$ASSET_NAME"
    CHECKSUM_PATH="$WORK_DIR/$ASSET_NAME.sha256"

    USED_TAG=""
    DOWNLOADED=0
    for candidate_tag in "${tags_to_try[@]}"; do
        ASSET_URL="${RELEASE_BASE}/${candidate_tag}/${ASSET_NAME}"
        if download_file "$ASSET_URL" "$ARCHIVE_PATH"; then
            USED_TAG="$candidate_tag"
            DOWNLOADED=1
            break
        fi
    done
    [ "$DOWNLOADED" -eq 1 ] || die "Could not download Wadlock ${VERSION} (${ARCH}) from ${RELEASE_BASE}. The release may not exist yet, or the asset name may be different."

    CHECKSUM_URL="${RELEASE_BASE}/${USED_TAG}/${ASSET_NAME}.sha256"
    if ! download_file "$CHECKSUM_URL" "$CHECKSUM_PATH"; then
        die "Could not download the SHA-256 checksum for $ASSET_NAME. Refusing to install an unverified download."
    fi
    EXPECTED_SHA="$(awk 'NR == 1 { print tolower($1) }' "$CHECKSUM_PATH")"
    case "$EXPECTED_SHA" in
        "" | *[!0-9a-f]*) die "The downloaded checksum file is malformed." ;;
    esac
    [ "${#EXPECTED_SHA}" -eq 64 ] || die "The downloaded checksum file is malformed."
    ACTUAL_SHA="$(sha256_of_file "$ARCHIVE_PATH")"
    if [ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]; then
        die "SHA-256 checksum mismatch for $ASSET_NAME. Refusing to install the download."
    fi
    info "Verified SHA-256 checksum ($ACTUAL_SHA)."

    mkdir -p -- "$WORK_DIR/extract"
    tar -xzf "$ARCHIVE_PATH" -C "$WORK_DIR/extract" --strip-components=1
    [ -f "$WORK_DIR/extract/wadlock" ] || die "The release archive did not contain a wadlock binary."
    BINARY_SRC="$WORK_DIR/extract/wadlock"
    if [ -z "$ICON_INPUT" ]; then
        resolve_icons_from_dir "$WORK_DIR/extract"
    fi
    resolve_notice_from_dir "$WORK_DIR/extract"
fi

# ── Binary mode ─────────────────────────────────────────────────────────────

if [ "$MODE" = "binary" ]; then
    [ -n "$BINARY_INPUT" ] || die "--binary requires a path."
    [ -f "$BINARY_INPUT" ] || die "Binary not found: $BINARY_INPUT"
    BINARY_DIR="$(cd -- "$(dirname -- "$BINARY_INPUT")" && pwd -P)"
    BINARY_SRC="$BINARY_DIR/$(basename -- "$BINARY_INPUT")"
    if [ -z "$ICON_INPUT" ]; then
        if [ -n "$SCRIPT_DIR" ] && [ -d "$SCRIPT_DIR/assets" ]; then
            resolve_icons_from_dir "$SCRIPT_DIR/assets"
        fi
        if [ -z "$ICON_SVG_SRC" ] && [ -z "$ICON_PNG_SRC" ]; then
            resolve_icons_from_dir "$BINARY_DIR"
        fi
    fi
    if [ -n "$SCRIPT_DIR" ] && [ -d "$SCRIPT_DIR/assets" ]; then
        resolve_notice_from_dir "$SCRIPT_DIR/assets"
    fi
    if [ -z "$NOTICE_SRC" ]; then
        resolve_notice_from_dir "$BINARY_DIR"
    fi
fi

# ── Validate the binary ─────────────────────────────────────────────────────

[ -n "$BINARY_SRC" ] || die "Internal error: no binary source was selected."
[ -f "$BINARY_SRC" ] || die "Binary not found: $BINARY_SRC"
[ -x "$BINARY_SRC" ] || die "Not executable: $BINARY_SRC"

if ! VERSION_OUTPUT="$("$BINARY_SRC" --version 2>/dev/null)"; then
    die "Could not run \"$BINARY_SRC --version\". Is this a Wadlock binary for this architecture?"
fi
case "$VERSION_OUTPUT" in
    "wadlock "*) ;;
    *) die "That file does not look like a Wadlock binary (--version returned: $VERSION_OUTPUT)." ;;
esac
DETECTED_VERSION="${VERSION_OUTPUT#wadlock }"
if [ "$MODE" = "release" ] && [ "$DETECTED_VERSION" != "$VERSION" ]; then
    die "The release archive contains Wadlock $DETECTED_VERSION, but version $VERSION was expected."
fi

if [ -z "$ICON_INPUT" ] && [ "$NO_DESKTOP" -eq 0 ] && [ -z "$ICON_SVG_SRC" ] && [ -z "$ICON_PNG_SRC" ]; then
    die "No application icon (wadlock.svg / wadlock.png) was found. Pass --icon PATH, or use --no-desktop."
fi

# ── Install ─────────────────────────────────────────────────────────────────

install_dir_checked() {
    mkdir -p -- "$1" || die "Cannot create directory: $1"
}

install_file_atomic() {
    local src="$1" dest="$2" mode="$3"
    local dir tmp
    dir="$(dirname -- "$dest")"
    install_dir_checked "$dir"
    tmp="$dir/.$(basename -- "$dest").tmp.$$"
    if ! install -m "$mode" -- "$src" "$tmp"; then
        rm -f -- "$tmp"
        die "Could not write $dest"
    fi
    mv -f -- "$tmp" "$dest"
}

install_dir_checked "$BIN_DIR"
BIN_DIR_ABS="$(cd -- "$BIN_DIR" && pwd -P)"
TARGET_BIN="$BIN_DIR_ABS/$BIN_NAME"

# Work out whether the source and destination binary are the same file (for
# example when re-running with --binary on an already installed wadlock).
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
    if [ -n "$NOTICE_SRC" ]; then
        install_file_atomic "$NOTICE_SRC" "$NOTICE_DEST" 0644
    fi

    case "$TARGET_BIN" in
        *$'\n'* | *$'\r'*) die "Cannot write a desktop entry: the install path contains a newline." ;;
    esac
    install_dir_checked "$APPS_DIR"
    DESKTOP_TMP="$APPS_DIR/.wadlock.tmp.$$.desktop"
    DESKTOP_EXEC="$(desktop_exec_quote "$TARGET_BIN")"
    cat >"$DESKTOP_TMP" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=Wadlock
GenericName=Doom Library & Launcher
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

# ── Summary ─────────────────────────────────────────────────────────────────

info "Installed Wadlock ${DETECTED_VERSION}"
printf '    Binary:  %s\n' "$TARGET_BIN"
if [ "$NO_DESKTOP" -eq 0 ]; then
    printf '    Launcher: %s\n' "$DESKTOP_DEST"
    if [ -n "$ICON_SVG_SRC" ]; then
        printf '    Icon:    %s\n' "$ICON_SVG_DEST"
    fi
    if [ -n "$ICON_PNG_SRC" ]; then
        printf '    Icon:    %s\n' "$ICON_PNG_DEST"
    fi
    if [ -n "$NOTICE_SRC" ]; then
        printf '    Notice:  %s\n' "$NOTICE_DEST"
    fi
else
    info "Skipped desktop entry and icons (--no-desktop)."
fi
case ":${PATH:-}:" in
    *":$BIN_DIR_ABS:"*) ;;
    *)
        warn "$BIN_DIR_ABS is not in your PATH."
        printf '         The application launcher works without it. For the CLI, add:\n'
        printf '             export PATH="%s:$PATH"\n' "$BIN_DIR_ABS"
        ;;
esac
info "Launch Wadlock from your application launcher, or run: $TARGET_BIN"
if [ -n "$SCRIPT_SOURCE" ]; then
    info "Uninstall later with: $0 --uninstall"
else
    info "Uninstall later by running the installer again with --uninstall."
fi
