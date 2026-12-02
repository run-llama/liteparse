#!/bin/bash
# Cache key of the bench results of one revision: the git trees that make `lit` at REV, plus the
# bench-ab scripts at HEAD (they hold the harness and dataset pins, so a re-pin re-measures).
#   key.sh REV
set -euo pipefail
REV=${1:?revision}
{
  for p in crates/liteparse crates/pdfium crates/pdfium-sys Cargo.toml Cargo.lock; do
    git rev-parse "$REV:$p"
  done
  git rev-parse "HEAD:scripts/bench-ab"
} | sha256sum | cut -c1-24
