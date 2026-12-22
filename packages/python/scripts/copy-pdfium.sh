#!/usr/bin/env bash
#
# Copy the pdfium shared library into the liteparse package directory
# so it can be found at runtime via @loader_path (macOS) or $ORIGIN (Linux).
#
# Usage: ./scripts/copy-pdfium.sh [target-triple]
#
# See packages/node/scripts/copy-pdfium.sh for where the library comes from.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

# "${BASH:-sh}": the Alpine wheel build runs this with busybox sh, without bash
exec "${BASH:-sh}" "$SCRIPT_DIR/../../node/scripts/copy-pdfium.sh" "$SCRIPT_DIR/../liteparse" "$@"
