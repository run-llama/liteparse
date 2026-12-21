#!/usr/bin/env bash
#
# Copy the pdfium shared library into the liteparse package directory
# so it can be found at runtime via @loader_path (macOS) or $ORIGIN (Linux).
#
# Usage: ./scripts/copy-pdfium.sh
#
# The script auto-detects the pdfium library location from:
#   1. PDFIUM_LIB_PATH env var (set by CI or user)
#   2. The pdfium-sys build cache (~/.cache/pdfium-rs or ~/Library/Caches/pdfium-rs)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
OUTPUT_DIR="${SCRIPT_DIR}/../liteparse"

# Determine OS and library filename
case "$(uname -s)" in
    Darwin*)  DYLIB="libpdfium.dylib" ;;
    Linux*)   DYLIB="libpdfium.so" ;;
    MINGW*|MSYS*|CYGWIN*) DYLIB="pdfium.dll" ;;
    *)        echo "Unsupported OS: $(uname -s)" >&2; exit 1 ;;
esac

# Find the pdfium library
find_pdfium() {
    # 1. Explicit env var
    if [ -n "${PDFIUM_LIB_PATH:-}" ] && [ -f "${PDFIUM_LIB_PATH}/${DYLIB}" ]; then
        echo "${PDFIUM_LIB_PATH}/${DYLIB}"
        return
    fi

    # 2. Vendor directory
    local vendor="${SCRIPT_DIR}/../../vendor/pdfium/release/lib/${DYLIB}"
    if [ -f "$vendor" ]; then
        echo "$vendor"
        return
    fi

    # 3. Cargo build output (debug and release)
    local workspace_root="${SCRIPT_DIR}/../../../.."
    for profile in release debug; do
        local deps="${workspace_root}/target/${profile}/deps/${DYLIB}"
        if [ -f "$deps" ]; then
            echo "$deps"
            return
        fi
    done

    # 4. Build cache
    local cache_base
    case "$(uname -s)" in
        Darwin*) cache_base="$HOME/Library/Caches/pdfium-rs" ;;
        *)       cache_base="${XDG_CACHE_HOME:-$HOME/.cache}/pdfium-rs" ;;
    esac

    # Match the pinned release tag directory written by pdfium-sys/build.rs
    local build_rs="${SCRIPT_DIR}/../../../crates/pdfium-sys/build.rs"
    local tag
    tag=$(sed -n -E 's/^const PDFIUM_RELEASE_TAG: &str = "([^"]+)";.*/\1/p' "$build_rs")
    if [ -z "$tag" ]; then
        echo "Error: Could not parse PDFIUM_RELEASE_TAG from ${build_rs}" >&2
        return 1
    fi
    local cache_dir
    cache_dir="${cache_base}/$(printf '%s' "$tag" | tr '/' '_')"

    if [ -d "$cache_dir" ]; then
        local found
        found=$(find "$cache_dir" -name "$DYLIB" -type f 2>/dev/null | LC_ALL=C sort | head -1)
        if [ -n "$found" ]; then
            echo "$found"
            return
        fi
    fi

    echo ""
}

PDFIUM_PATH=$(find_pdfium)

if [ -z "$PDFIUM_PATH" ]; then
    echo "Error: Could not find ${DYLIB}. Set PDFIUM_LIB_PATH to the directory containing it." >&2
    exit 1
fi

cp "$PDFIUM_PATH" "${OUTPUT_DIR}/${DYLIB}"
echo "Copied ${PDFIUM_PATH} -> ${OUTPUT_DIR}/${DYLIB}"
