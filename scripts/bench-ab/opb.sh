#!/bin/bash
# Omni Parse Bench (datalab-to/omni_parse_bench, dataset datalab-to/omni_parse_bench) for the A/B workflow.
#
#   opb.sh setup                              # harness + dataset into $AB_CACHE/opb (idempotent)
#   opb.sh shards <noocr|ocria>               # JSON array of shard names, for a job matrix
#   opb.sh run <lit> <out_dir> <noocr|ocria> <shard>
#
# A shard is `<k>of<n>`, every n-th page of the manifest. `run` parses each page with the lit CLI as the
# upstream liteparse adapter configures the Python package (opb_run.py), scores it with opb's unit tests and
# writes summary.json (pass / total counts per family, pooled by combine_opb.py), docs.jsonl (one line per
# test) and outputs/<page_id>.md (lit's markdown for each page).
#
# Environment: AB_CACHE (default ~/.cache/liteparse-ab), AB_CONCURRENCY (default 4),
# AB_OPB_DATA (an existing dataset download at OPB_REVISION to use instead of downloading).
set -euo pipefail
unset VIRTUAL_ENV

OPB_COMMIT=65cc5b63f7f7f7e126416558b03bd107a417ac64   # datalab-to/omni_parse_bench
OPB_REVISION=c7afc687911ff903eb36ca2daa450008629679f1 # datalab-to/omni_parse_bench (HF dataset), 2,937 pages

AB_CACHE=${AB_CACHE:-$HOME/.cache/liteparse-ab}
ROOT=$AB_CACHE/opb
HARNESS=$ROOT/harness
DATA=${AB_OPB_DATA:-$ROOT/data}
HERE=$(cd "$(dirname "$0")" && pwd)

shards() {
  case $1 in
    noocr) echo '["1of1"]' ;;
    ocria) echo '["1of4","2of4","3of4","4of4"]' ;;
    *) echo "unknown mode: $1 (noocr|ocria)" >&2; return 1 ;;
  esac
}

setup() {
  mkdir -p "$ROOT"
  if [ "$(git -C "$HARNESS" rev-parse HEAD 2>/dev/null)" != "$OPB_COMMIT" ]; then
    rm -rf "$HARNESS"
    git init -q "$HARNESS"
    git -C "$HARNESS" fetch -q --depth 1 https://github.com/datalab-to/omni_parse_bench "$OPB_COMMIT"
    git -C "$HARNESS" checkout -q FETCH_HEAD
  fi
  # `benchmark` = the adapters (markdown -> html, the liteparse mapping) and the Hugging Face client
  (cd "$HARNESS" && uv sync --frozen --quiet --extra benchmark)
  if [ -n "${AB_OPB_DATA:-}" ]; then
    return
  fi
  if [ "$(cat "$ROOT/data.revision" 2>/dev/null)" != "$OPB_REVISION" ]; then
    rm -rf "$DATA" "$ROOT/data.revision"
    (cd "$HARNESS" && uv run --frozen python -c '
import sys
from huggingface_hub import snapshot_download
snapshot_download("datalab-to/omni_parse_bench", repo_type="dataset", revision=sys.argv[1], local_dir=sys.argv[2],
                  allow_patterns=["manifest.parquet", "gold/*", "pages/*"])
' "$OPB_REVISION" "$DATA")
    rm -rf "$DATA/.cache"
    echo "$OPB_REVISION" > "$ROOT/data.revision"
  fi
}

run() {
  local lit=$1 out=$2 mode=$3 shard=$4
  shards "$mode" | grep -q "\"$shard\"" || { echo "unknown shard for $mode: $shard" >&2; exit 1; }
  [ -x "$lit" ] || { echo "lit binary not found: $lit" >&2; exit 1; }
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  rm -rf "$out/outputs" "$out/predictions"
  (cd "$HARNESS" && uv run --frozen python "$HERE/opb_run.py" "$lit" "$DATA" "$out" "$mode" "$shard")
}

case ${1:-} in
  setup) setup ;;
  shards) shards "${2:?mode}" ;;
  run) run "${2:?lit}" "${3:?out_dir}" "${4:?mode}" "${5:?shard}" ;;
  *) echo "usage: $0 setup | shards <mode> | run <lit> <out_dir> <mode> <shard>" >&2; exit 2 ;;
esac
