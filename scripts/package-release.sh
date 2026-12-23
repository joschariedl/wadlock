#!/usr/bin/env bash
# Build a local Wadlock release archive and its SHA-256 checksum.
#
# This script never publishes anything. Upload the two output files as assets
# of a GitHub release tag v<VERSION> when you are ready to release.

set -euo pipefail

REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
OUTPUT_DIR="$REPO_ROOT/dist"
VERSION=""
ARCH=""

info() { printf '==> %s\n' "$*"; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: scripts/package-release.sh [OPTIONS] [VERSION]

Builds:
  dist/wadlock-<VERSION>-<ARCH>-linux.tar.gz
  dist/wadlock-<VERSION>-<ARCH>-linux.tar.gz.sha256

The archive contains the release binary, both app icons, BRANDING-NOTICE.md, LICENSE and README.md.

Options:
  --output-dir DIR   Write artifacts to DIR instead of ./dist
  -h, --help         Show this help

VERSION defaults to the workspace version in Cargo.toml. ARCH is detected from
uname -m and can be overridden with the ARCH environment variable.

The script does not create a GitHub release or upload anything.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        -h | --help)
            usage
            exit 0
            ;;
        --output-dir)
            [ $# -ge 2 ] || die "--output-dir requires a directory."
            OUTPUT_DIR="$2"
            shift 2
            ;;
        --output-dir=*)
            OUTPUT_DIR="${1#*=}"
            shift
            ;;
        -*)
            die "Unknown option: $1 (try --help)."
            ;;
        *)
            [ -z "$VERSION" ] || die "Unexpected argument: $1 (try --help)."
            VERSION="$1"
            shift
            ;;
    esac
done

cd -- "$REPO_ROOT"

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)"
fi
VERSION="${VERSION#v}"
[ -n "$VERSION" ] || die "Could not determine the Wadlock version."

if [ -z "$ARCH" ]; then
    case "$(uname -m)" in
        x86_64 | amd64) ARCH="x86_64" ;;
        aarch64 | arm64) ARCH="aarch64" ;;
        *) die "Unsupported build architecture: $(uname -m) (set ARCH to override)." ;;
    esac
fi

for required in "$REPO_ROOT/assets/wadlock.svg" "$REPO_ROOT/assets/wadlock.png" "$REPO_ROOT/assets/BRANDING-NOTICE.md" "$REPO_ROOT/LICENSE" "$REPO_ROOT/README.md"; do
    [ -f "$required" ] || die "Missing required file: $required"
done

command -v cargo >/dev/null 2>&1 || die "cargo was not found. Install Rust from https://rustup.rs."
command -v tar >/dev/null 2>&1 || die "tar was not found."

info "Building Wadlock $VERSION in release mode..."
cargo build --release --locked

BIN="$REPO_ROOT/target/release/wadlock"
[ -x "$BIN" ] || die "Release build did not produce $BIN."

case "$OUTPUT_DIR" in
    /*) ;;
    *) OUTPUT_DIR="$REPO_ROOT/$OUTPUT_DIR" ;;
esac
OUTPUT_DIR="${OUTPUT_DIR%/}"
mkdir -p -- "$OUTPUT_DIR"
OUTPUT_DIR="$(cd -- "$OUTPUT_DIR" && pwd -P)"

STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/wadlock-package.XXXXXX")"
cleanup() { rm -rf -- "$STAGE_DIR"; }
trap cleanup EXIT

PKG_NAME="wadlock-${VERSION}-${ARCH}-linux"
PKG_DIR="$STAGE_DIR/$PKG_NAME"
TAR_NAME="${PKG_NAME}.tar.gz"
TAR_PATH="$OUTPUT_DIR/$TAR_NAME"
SHA_PATH="$OUTPUT_DIR/${TAR_NAME}.sha256"

mkdir -p -- "$PKG_DIR"
install -m 0755 -- "$BIN" "$PKG_DIR/wadlock"
install -m 0644 -- "$REPO_ROOT/assets/wadlock.svg" "$PKG_DIR/wadlock.svg"
install -m 0644 -- "$REPO_ROOT/assets/wadlock.png" "$PKG_DIR/wadlock.png"
install -m 0644 -- "$REPO_ROOT/assets/BRANDING-NOTICE.md" "$PKG_DIR/BRANDING-NOTICE.md"
install -m 0644 -- "$REPO_ROOT/LICENSE" "$PKG_DIR/LICENSE"
install -m 0644 -- "$REPO_ROOT/README.md" "$PKG_DIR/README.md"

info "Packaging $TAR_NAME..."
tar -C "$STAGE_DIR" -czf "$TAR_PATH" "$PKG_NAME"

if command -v sha256sum >/dev/null 2>&1; then
    HASH="$(cd -- "$OUTPUT_DIR" && sha256sum -- "$TAR_NAME" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
    HASH="$(cd -- "$OUTPUT_DIR" && shasum -a 256 -- "$TAR_NAME" | awk '{print $1}')"
elif command -v openssl >/dev/null 2>&1; then
    HASH="$(openssl dgst -sha256 -- "$TAR_PATH" | awk '{print $NF}')"
else
    die "A SHA-256 tool is required (sha256sum, shasum or openssl)."
fi
printf '%s  %s\n' "$HASH" "$TAR_NAME" >"$SHA_PATH"

SIZE="$(wc -c <"$TAR_PATH" | tr -d ' ')"
info "Created release artifacts:"
printf '    %s (%s bytes)\n' "$TAR_PATH" "$SIZE"
printf '    %s\n' "$SHA_PATH"
printf '    SHA-256: %s\n' "$HASH"
printf '\n'
printf 'Release tag expected by install.sh: v%s\n' "$VERSION"
printf 'Upload both files to that GitHub release. Nothing was published by this script.\n'
