"""ParseBench-2 results for the A/B workflow.

    combine(summaries) -> {"headline", "metrics"}: the official overall and six dimension scores from the
        shards' summary.json files (weights copied from parse_bench.evaluation.next_score at PB_COMMIT).
    python3 combine_parsebench.py collect <run_dir> <pipeline> <out_dir> <mode> <shard> <subsets>
        (used by parsebench.sh run) reads one harness run and writes summary.json, docs.jsonl, outputs/.

A shard's summary.json carries each subset's average of every metric a dimension slot reads
("<subset>/<metric>"), so dimensions that span shards (formatting, tables, forms) combine exactly.
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path

# NEXT_DIMENSIONS of parse_bench/evaluation/next_score.py: dimension -> [(subset, metric, weight)]
DIMENSIONS = {
    "text": [("text", "text_next", 1.0)],
    "formatting": [
        ("text", "formatting_v2", 3 / 4),
        ("headings", "formatting_v2", 1 / 8),
        ("strikeout", "formatting_v2", 1 / 16),
        ("underline", "formatting_v2", 1 / 16),
    ],
    "tables": [
        ("tables", "table_next", 1 / 2),
        ("complex_table_headers", "table_next", 1 / 8),
        ("financial_tables", "table_next", 1 / 8),
        ("insurance_filing_tables", "table_next", 1 / 8),
        ("dense_tables", "table_next", 1 / 8),
    ],
    "charts": [("charts", "chart_next", 1.0)],
    "layout": [("layout", "layout_grounding_pass_rate", 1.0)],
    "forms": [("forms", "forms_v2", 7 / 8), ("fillable_forms", "forms_v2", 1 / 8)],
}
SUBSET_METRICS: dict[str, list[str]] = {}
for _slots in DIMENSIONS.values():
    for _subset, _metric, _ in _slots:
        SUBSET_METRICS.setdefault(_subset, []).append(_metric)


def combine(summaries: list[dict]) -> dict:
    """Dimension scores and the overall (mean of six dimensions) from per-shard summaries.

    A dimension with a slot no summary carries is left out of "metrics", and the headline is None unless
    all six dimensions are present (as the harness reports it).
    """
    slot_scores: dict[str, float] = {}
    for s in summaries:
        slot_scores.update(s.get("metrics", {}))
    metrics: dict[str, float] = {}
    for name, slots in DIMENSIONS.items():
        values = [(slot_scores.get(f"{subset}/{metric}"), w) for subset, metric, w in slots]
        if all(v is not None for v, _ in values):
            metrics[name] = sum(v * w for v, w in values) / sum(w for _, w in values)
    headline = sum(metrics.values()) / len(metrics) if len(metrics) == len(DIMENSIONS) else None
    return {"headline": headline, "metrics": metrics}


def _finite(v) -> float | None:
    return float(v) if isinstance(v, (int, float)) and math.isfinite(v) else None


def collect(run_dir: Path, pipeline: str, out: Path, mode: str, shard: str, subsets: list[str]) -> None:
    """One harness run (``<run_dir>/<subset>/<pipeline>/``) -> summary.json, docs.jsonl, outputs/."""
    score = json.loads((run_dir / "_score" / pipeline / "_next_score.json").read_text())
    slot = {(r["subset"], r["metric"]): r["score"] for d in score["dimensions"].values() for r in d["slots"]}
    metrics: dict[str, float] = {}
    docs: list[dict] = []
    outputs = out / "outputs"
    outputs.mkdir(parents=True, exist_ok=True)
    for subset in subsets:
        for metric in SUBSET_METRICS[subset]:
            v = _finite(slot.get((subset, metric)))
            if v is not None:
                metrics[f"{subset}/{metric}"] = v
        results = run_dir / subset / pipeline
        report = results / "_evaluation_report.json"
        per_doc = json.loads(report.read_text()).get("per_example_results", []) if report.exists() else []
        for r in per_doc:
            if "#q" in r["test_id"]:
                continue
            m = {}
            for x in r.get("metrics", []):
                if x.get("metric_name") in SUBSET_METRICS[subset] and _finite(x.get("value")) is not None:
                    m[x["metric_name"]] = float(x["value"])
            docs.append({"id": r["test_id"], "metrics": m})  # "<subset>/<case>"
        for f in sorted(results.rglob("*.result.json")):
            rel = f.relative_to(results).as_posix()[: -len(".result.json")]
            md = (json.loads(f.read_text()).get("output") or {}).get("markdown") or ""
            (outputs / f"{subset}__{rel.replace('/', '__')}.md").write_text(md)
    summary = {"bench": "parsebench", "mode": mode, "shard": shard, "metrics": metrics, "n_docs": len(docs)}
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    with open(out / "docs.jsonl", "w") as fh:
        for d in sorted(docs, key=lambda d: d["id"]):
            fh.write(json.dumps(d) + "\n")
    missing = [f"{s}/{m}" for s in subsets for m in SUBSET_METRICS[s] if f"{s}/{m}" not in metrics]
    if missing:
        sys.exit(f"parsebench {shard}: no score for {', '.join(missing)} (see harness.log)")


if __name__ == "__main__":
    if len(sys.argv) == 8 and sys.argv[1] == "collect":
        _, _, run_dir, pipeline, out, mode, shard, subsets = sys.argv
        collect(Path(run_dir), pipeline, Path(out), mode, shard, subsets.split(","))
    elif len(sys.argv) > 1 and sys.argv[1] == "combine":
        print(json.dumps(combine([json.loads(Path(p).read_text()) for p in sys.argv[2:]]), indent=2))
    else:
        sys.exit(__doc__)
