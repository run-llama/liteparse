#!/usr/bin/env bash
#
# Copy the pdfium shared library next to the .node file so it can be found
# at runtime via @loader_path (macOS) or $ORIGIN (Linux).
#
# Usage: ./scripts/copy-pdfium.sh [output-dir] [target-triple]
#   output-dir:    directory containing the .node file (default: .)
#   target-triple: Rust target the library is for (default: rustc's host).
#                  Pass it whenever the build used `--target`.
#
# Looks where crates/pdfium-sys/build.rs does, in the same order:
#   1. PDFIUM_LIB_PATH env var (set by CI or user)
#   2. vendor/pdfium/release
#   3. The build cache: <cache>/pdfium-rs/<release tag>/<asset>
# The tag and the target's asset name are read from build.rs, so a library of
# another PDFium release or architecture left in the cache is never picked.
#
# Also run with busybox sh (Alpine) and Git Bash (Windows).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
BUILD_RS="$REPO_ROOT/crates/pdfium-sys/build.rs"

OUTPUT_DIR="${1:-.}"
TARGET="${2:-}"
if [ -z "$TARGET" ]; then
    TARGET=$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')
fi

# On Windows the DLL is in bin/ (lib/ holds the import library)
case "$TARGET" in
    *-apple-darwin) DYLIB="libpdfium.dylib"; SUBDIR="lib" ;;
    *-linux-*)      DYLIB="libpdfium.so";    SUBDIR="lib" ;;
    *-windows-*)    DYLIB="pdfium.dll";      SUBDIR="bin" ;;
    *)              echo "Error: Unsupported target: ${TARGET}" >&2; exit 1 ;;
esac

TAG=$(sed -n -E 's/^const PDFIUM_RELEASE_TAG: &str = "([^"]+)";.*/\1/p' "$BUILD_RS")
[ -n "$TAG" ] || { echo "Error: Could not parse PDFIUM_RELEASE_TAG from ${BUILD_RS}" >&2; exit 1; }

# The target's arm in pdfium_asset_stem(): "<triple>" [| "<triple>"] => "<asset>",
ASSET=$(sed -n -E "/\"${TARGET}\".*=>/s/.*=> \"(pdfium-[^\"]+)\".*/\1/p" "$BUILD_RS")
[ -n "$ASSET" ] || { echo "Error: No pdfium asset for ${TARGET} in ${BUILD_RS}" >&2; exit 1; }

# Same base directory as dirs_cache() in build.rs
if [ -n "${XDG_CACHE_HOME:-}" ]; then
    CACHE_BASE="$XDG_CACHE_HOME"
else
    case "$TARGET" in
        *-windows-*)    CACHE_BASE="${LOCALAPPDATA:-${USERPROFILE:-$HOME}/AppData/Local}" ;;
        *-apple-darwin) CACHE_BASE="$HOME/Library/Caches" ;;
        *)              CACHE_BASE="$HOME/.cache" ;;
    esac
fi
CACHED="${CACHE_BASE}/pdfium-rs/$(printf '%s' "$TAG" | tr '/' '_')/${ASSET}/${SUBDIR}/${DYLIB}"

for candidate in \
    ${PDFIUM_LIB_PATH:+"${PDFIUM_LIB_PATH}/${DYLIB}"} \
    ${PDFIUM_LIB_PATH:+"${PDFIUM_LIB_PATH}/../${SUBDIR}/${DYLIB}"} \
    "${REPO_ROOT}/vendor/pdfium/release/${SUBDIR}/${DYLIB}" \
    "$CACHED"
do
    if [ -f "$candidate" ]; then
        cp "$candidate" "${OUTPUT_DIR}/${DYLIB}"
        echo "Copied ${candidate} -> ${OUTPUT_DIR}/${DYLIB}"
        exit 0
    fi
done

echo "Error: Could not find ${DYLIB} (${TAG}, ${ASSET}) at ${CACHED}." >&2
echo "Build pdfium-sys for ${TARGET} first, or set PDFIUM_LIB_PATH to the directory containing it." >&2
exit 1
