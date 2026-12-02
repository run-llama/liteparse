"""Pool Omni Parse Bench shard summaries (opb_run.py) into the benchmark's scores.

    python combine_opb.py <summary.json> [...]

Each family scores the share of its tests passed, over every page; the headline is the mean of the text,
tables and layout families (omni_parse_bench's vocab.HEADLINE_FAMILIES), so shards pool by their counts.
"""
from __future__ import annotations

import json
import sys

HEADLINE_FAMILIES = ("text", "tables", "layout")


def combine(summaries: list[dict]) -> dict:
    counts: dict[str, list[int]] = {}
    for s in summaries:
        for fam, c in s["counts"].items():
            acc = counts.setdefault(fam, [0, 0])
            acc[0] += c["passed"]
            acc[1] += c["tests"]
    metrics = {fam: p / n * 100 for fam, (p, n) in counts.items() if n}
    head = [metrics[f] for f in HEADLINE_FAMILIES if f in metrics]
    return {"headline": sum(head) / len(head) if head else 0.0, "metrics": metrics,
            "n_docs": sum(s["n_docs"] for s in summaries),
            "failed": sum(len(s.get("failed", [])) for s in summaries)}


if __name__ == "__main__":
    print(json.dumps(combine([json.load(open(p)) for p in sys.argv[1:]]), indent=2))
