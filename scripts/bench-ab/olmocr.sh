#!/bin/bash
# olmOCR-bench (allenai/olmocr's scorer, dataset allenai/olmOCR-bench) for the A/B workflow.
#
#   olmocr.sh setup                              # scorer + dataset into $AB_CACHE/olmocr (idempotent)
#   olmocr.sh shards <noocr|ocria>               # JSON array of shard names, for a job matrix
#   olmocr.sh run <lit> <out_dir> <noocr|ocria> <shard>
#
# A shard is one or more test files (bench_data/<category>.jsonl), or every n-th PDF of one
# (<category>:<i>/<n>, PDFs in sorted order). `run` parses each test page with
# the lit CLI the way olmocr's liteparse runner does (markdown, no links, the test's page), scores it
# with olmocr.bench.benchmark's own evaluate_candidate, and writes summary.json (passed / total per
# category, the synthetic "baseline" tests included), docs.jsonl (one line per test) and
# outputs/<pdf id>.md (lit's markdown for each page). combine_olmocr.py turns shard summaries into
# the benchmark's overall score.
#
# Environment: AB_CACHE (default ~/.cache/liteparse-ab), AB_CONCURRENCY (default 4 lit processes),
# AB_OLMOCR_DATA (an existing bench_data folder at OLMOCR_REVISION to use instead of downloading).
# The equation tests render KaTeX in Chromium (Playwright) and cache renders in
# ~/.cache/olmocr/bench/equations; keep that folder between runs, the first math shard is slow without it.
set -euo pipefail
unset VIRTUAL_ENV

OLMOCR_COMMIT=f7cfe4c22098b154c76b6ec950d1c0a464eecf8d     # allenai/olmocr (newer scorer than PyPI 0.4.27)
OLMOCR_REVISION=54a96a6fb6a2bd3b297e59869491db4d3625b711  # allenai/olmOCR-bench

AB_CACHE=${AB_CACHE:-$HOME/.cache/liteparse-ab}
ROOT=$AB_CACHE/olmocr
VENV=$ROOT/venv
DATA=${AB_OLMOCR_DATA:-$ROOT/data}
HERE=$(cd "$(dirname "$0")" && pwd)

# Shards: test files grouped so each takes a similar time. arxiv_math is half the tests and most of
# the scoring time (KaTeX renders, ~25 min on an empty equation cache), so it is split in two; the
# scan categories carry most of the OCR time in ocria mode.
shard_categories() {
  case $1 in
    arxiv_math_1) echo arxiv_math:1/2 ;;
    arxiv_math_2) echo arxiv_math:2/2 ;;
    scans) echo old_scans old_scans_math ;;
    layout) echo headers_footers multi_column long_tiny_text ;;
    tables) echo table_tests ;;
    *) echo "unknown shard: $1" >&2; return 1 ;;
  esac
}
SHARDS='["arxiv_math_1","arxiv_math_2","scans","layout","tables"]'

lit_args() {
  case $1 in
    noocr) echo --no-ocr ;;
    ocria) echo --ocr-backend ocria-nano ;;
    *) echo "unknown mode: $1 (noocr|ocria)" >&2; return 1 ;;
  esac
}

setup() {
  mkdir -p "$ROOT"
  # a venv restored from a cache can lose its interpreter (setup-uv installs Python outside it)
  if [ "$(cat "$ROOT/venv.version" 2>/dev/null)" != "$OLMOCR_COMMIT" ] || ! "$VENV/bin/python" -c '' 2>/dev/null; then
    rm -rf "$VENV" "$ROOT/venv.version"
    uv venv -q --python 3.12 "$VENV"
    # only what olmocr.bench.benchmark imports: its core and gpu/bench extras pull in vllm, boto3,
    # LLM clients and more
    uv pip install -q --python "$VENV/bin/python" --no-deps \
      "olmocr @ git+https://github.com/allenai/olmocr@$OLMOCR_COMMIT"
    uv pip install -q --python "$VENV/bin/python" pypdf pillow tqdm numpy fuzzysearch rapidfuzz \
      beautifulsoup4 lxml playwright
    echo "$OLMOCR_COMMIT" > "$ROOT/venv.version"
  fi
  # Chromium for the KaTeX equation tests (its system libraries too, on a CI runner)
  if [ -n "${CI:-}" ] && [ "$(uname)" = Linux ]; then
    "$VENV/bin/python" -m playwright install --with-deps chromium > /dev/null
  else
    "$VENV/bin/python" -m playwright install chromium > /dev/null
  fi
  if [ -n "${AB_OLMOCR_DATA:-}" ]; then
    return
  fi
  if [ "$(cat "$ROOT/data.revision" 2>/dev/null)" != "$OLMOCR_REVISION" ]; then
    rm -rf "$DATA" "$ROOT/hf" "$ROOT/data.revision"
    uv run -q --with huggingface_hub python -c '
import sys
from huggingface_hub import snapshot_download
snapshot_download("allenai/olmOCR-bench", repo_type="dataset", revision=sys.argv[1], local_dir=sys.argv[2],
                  allow_patterns=["bench_data/*.jsonl", "bench_data/pdfs/**"])
' "$OLMOCR_REVISION" "$ROOT/hf"
    rm -rf "$ROOT/hf/.cache"
    mv "$ROOT/hf/bench_data" "$DATA"
    rm -rf "$ROOT/hf"
    echo "$OLMOCR_REVISION" > "$ROOT/data.revision"
  fi
}

# one page: lit_page <pdf id> <page> (writes outputs/<pdf id>.md, an empty file when lit fails)
lit_page() {
  local id=$1 page=$2 dst
  dst=$OUT/outputs/$id.md
  [ "$page" = 1 ] || dst=$OUT/outputs/${id}_pg$page.md
  mkdir -p "$(dirname "$dst")"
  # shellcheck disable=SC2086
  if ! timeout 300 "$LIT" parse "$DATA/pdfs/$id.pdf" --format markdown --no-links --quiet \
      --target-pages "$page" $LIT_ARGS > "$dst" 2> "$dst.err"; then
    : > "$dst"
    echo "$id page $page: lit failed" >> "$OUT/lit_failures.txt"
  fi
  [ -s "$dst.err" ] || rm -f "$dst.err"
}

run() {
  local lit=$1 out=$2 mode=$3 shard=$4 cats files=() c
  cats=$(shard_categories "$shard")
  [ -x "$lit" ] || { echo "lit binary not found: $lit" >&2; exit 1; }
  mkdir -p "$out"
  out=$(cd "$out" && pwd)
  rm -rf "$out/outputs" "$out/lit_failures.txt"
  for c in $cats; do files+=("$DATA/${c%%:*}.jsonl${c#"${c%%:*}"}"); done
  export LIT=$lit OUT=$out DATA LIT_ARGS
  LIT_ARGS=$(lit_args "$mode")
  # noocr never loads a model: point lit at an empty model folder so an installed ocria-nano
  # package can't switch on its table model
  if [ "$mode" = noocr ]; then
    export LITEPARSE_MODEL_DIR=$ROOT/no-models
    mkdir -p "$LITEPARSE_MODEL_DIR"
  else
    # one OCR thread per lit process; AB_CONCURRENCY processes fill the runner
    LIT_ARGS="$LIT_ARGS --num-workers 1"
  fi
  export -f lit_page
  export PYTHONPATH=$HERE
  # unique (pdf, page) pairs the shard's tests read
  "$VENV/bin/python" -c '
import sys
from combine_olmocr import read_tests
for k in sorted({(t["pdf"][:-4], t["page"]) for f in sys.argv[1:] for t in read_tests(f)}):
    sys.stdout.write(f"{k[0]}\t{k[1]}\0")
' "${files[@]}" \
    | xargs -0 -n 1 -P "${AB_CONCURRENCY:-4}" bash -c 'IFS=$(printf "\t") read -r id page <<< "$1"; lit_page "$id" "$page"' _
  "$VENV/bin/python" "$HERE/combine_olmocr.py" collect "$DATA" "$out" "$mode" "$shard" "${files[@]}"
}

case ${1:-} in
  setup) setup ;;
  shards) lit_args "${2:?mode}" > /dev/null && echo "$SHARDS" ;;
  run) run "${2:?lit}" "${3:?out_dir}" "${4:?mode}" "${5:?shard}" ;;
  *) echo "usage: $0 setup | shards <mode> | run <lit> <out_dir> <mode> <shard>" >&2; exit 2 ;;
esac
