#!/bin/bash
# ParseBench-2 (run-llama/ParseBench, dataset llamaindex/ParseBench-2) for the A/B workflow.
#
#   parsebench.sh setup                              # harness + dataset into $AB_CACHE/parsebench (idempotent)
#   parsebench.sh shards <noocr|ocria>               # JSON array of shard names, for a job matrix
#   parsebench.sh run <lit> <out_dir> <noocr|ocria> <shard>
#
# A shard is one or more ParseBench-2 subsets (the harness's --group names). `run` writes
# summary.json (per-subset averages, which combine_parsebench.py weighs into the six dimensions),
# docs.jsonl (per-case metrics) and outputs/<id>.md (lit's markdown for each case).
#
# Environment: AB_CACHE (default ~/.cache/liteparse-ab), AB_CONCURRENCY (default 4),
# AB_PB_DATA (an existing ParseBench-2 download at PB_REVISION to use instead of downloading).
set -euo pipefail
unset VIRTUAL_ENV

PB_COMMIT=c9106aa76ddde61fe5ff436cf03850f8172366ea   # run-llama/ParseBench
PB_REVISION=1eb046be709727ed0bbd6f8e0f343049123aec60 # llamaindex/ParseBench-2

AB_CACHE=${AB_CACHE:-$HOME/.cache/liteparse-ab}
ROOT=$AB_CACHE/parsebench
HARNESS=$ROOT/harness
DATA=${AB_PB_DATA:-$ROOT/data}
HERE=$(cd "$(dirname "$0")" && pwd)

# Shards: subsets grouped so each takes a similar time. Mac (M2 Max, 4 workers) noocr: the whole set in
# ~9 min; ocria is ~3.6x slower, so it gets finer shards.
shard_subsets() {
  case $1 in
    # noocr
    text_charts_forms) echo text,headings,strikeout,underline,charts,forms,fillable_forms ;;
    tables_all) echo tables,complex_table_headers,financial_tables,insurance_filing_tables ;;
    dense_layout) echo dense_tables,layout ;;
    # ocria
    text) echo text ;;
    formatting) echo headings,strikeout,underline ;;
    tables) echo tables,complex_table_headers ;;
    fin_tables) echo financial_tables,insurance_filing_tables ;;
    dense_tables) echo dense_tables ;;
    charts) echo charts ;;
    layout) echo layout ;;
    forms) echo forms,fillable_forms ;;
    *) echo "unknown shard: $1" >&2; return 1 ;;
  esac
}
shards() {
  case $1 in
    noocr) echo '["text_charts_forms","tables_all","dense_layout"]' ;;
    ocria) echo '["text","formatting","tables","fin_tables","dense_tables","charts","layout","forms"]' ;;
  esac
}

pipeline() {
  case $1 in
    noocr) echo liteparse_markdown ;;
    ocria) echo liteparse_ocria_nano ;;
    *) echo "unknown mode: $1 (noocr|ocria)" >&2; return 1 ;;
  esac
}

setup() {
  mkdir -p "$ROOT"
  if [ "$(git -C "$HARNESS" rev-parse HEAD 2>/dev/null)" != "$PB_COMMIT" ]; then
    rm -rf "$HARNESS"
    git init -q "$HARNESS"
    git -C "$HARNESS" fetch -q --depth 1 https://github.com/run-llama/ParseBench "$PB_COMMIT"
    git -C "$HARNESS" checkout -q FETCH_HEAD
  fi
  # lit is reached through LITEPARSE_BIN, so no extras: the base install has the scorers
  (cd "$HARNESS" && uv sync --frozen --quiet)
  if [ -n "${AB_PB_DATA:-}" ]; then
    return
  fi
  if [ "$(cat "$ROOT/data.revision" 2>/dev/null)" != "$PB_REVISION" ]; then
    rm -rf "$DATA" "$ROOT/data.revision"
    (cd "$HARNESS" && uv run --frozen python -c '
import sys
from huggingface_hub import snapshot_download
snapshot_download("llamaindex/ParseBench-2", repo_type="dataset", revision=sys.argv[1], local_dir=sys.argv[2])
' "$PB_REVISION" "$DATA")
    rm -rf "$DATA/.cache"
    echo "$PB_REVISION" > "$ROOT/data.revision"
  fi
}

run() {
  local lit=$1 out=$2 mode=$3 shard=$4
  local pipe subsets work
  pipe=$(pipeline "$mode")
  subsets=$(shard_subsets "$shard")
  [ -x "$lit" ] || { echo "lit binary not found: $lit" >&2; exit 1; }
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  if [ "$mode" = noocr ]; then
    # lit runs the pulled ocria-nano package's table/layout models even with --no-ocr, and their
    # output is not deterministic run to run: noocr is the text layer alone, with no models
    export LITEPARSE_MODEL_DIR=$ROOT/no-models
    mkdir -p "$LITEPARSE_MODEL_DIR"
  fi
  work=$out/.work
  rm -rf "$work" "$out/outputs"
  # the harness exits non-zero when any case fails; the failed cases still score 0, as upstream
  (cd "$HARNESS" && LITEPARSE_BIN=$lit uv run --frozen parse-bench run "$pipe" --dataset parsebench-2 \
    --input_dir "$DATA" --output_dir "$work" --group "$subsets" -m "${AB_CONCURRENCY:-4}" \
    --open_report False) > "$out/harness.log" 2>&1 || {
    echo "parse-bench exited $?; the end of harness.log:" >&2
    tail -40 "$out/harness.log" >&2
  }
  python3 "$HERE/combine_parsebench.py" collect "$work/parsebench-2" "$pipe" "$out" "$mode" "$shard" "$subsets"
  [ -n "${AB_KEEP_WORK:-}" ] || rm -rf "$work"
}

case ${1:-} in
  setup) setup ;;
  shards) pipeline "${2:?mode}" > /dev/null && shards "$2" ;;
  run) run "${2:?lit}" "${3:?out_dir}" "${4:?mode}" "${5:?shard}" ;;
  *) echo "usage: $0 setup | shards <mode> | run <lit> <out_dir> <mode> <shard>" >&2; exit 2 ;;
esac
