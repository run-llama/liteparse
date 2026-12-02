"""olmOCR-bench scoring for the A/B workflow.

    python combine_olmocr.py collect <bench_data> <out_dir> <mode> <shard> <tests.jsonl[:i/n]>...
        score one shard's outputs/ with olmocr.bench.benchmark.evaluate_candidate (run by olmocr.sh)
    python combine_olmocr.py combine <summary.json>...
        print the overall score of a set of shard summaries

The overall score is the benchmark's own (olmocr.bench.benchmark.main, "Final Summary"): the mean of
the per-file pass rates, where each .jsonl file is one category and the synthetic baseline tests (one
per PDF without a baseline test of its own: the page parsed to something, without repeated junk)
are one more category, "baseline". Shards hold disjoint PDFs, so their counts add up.
"""
from __future__ import annotations

import json
import os
import shutil
import sys


def split(spec: str) -> tuple[str, int, int]:
    """"<file>.jsonl[:i/n]" -> (file, i, n): the i-th of n slices of its PDFs (1/1 = all)."""
    path, _, part = spec.partition(".jsonl")
    i, n = (int(x) for x in part[1:].split("/")) if part else (1, 1)
    return path + ".jsonl", i, n


def read_tests(spec: str) -> list[dict]:
    """The raw test records of one shard spec: every n-th PDF in sorted order, from the i-th."""
    path, i, n = split(spec)
    tests = [json.loads(line) for line in open(path) if line.strip()]
    keep = set(sorted({t["pdf"] for t in tests})[i - 1::n])
    return [t for t in tests if t["pdf"] in keep]


def combine(summaries: list[dict]) -> dict:
    """Shard summaries -> {"headline": overall %, "metrics": {category: pass %}}."""
    counts: dict[str, list[int]] = {}
    for s in summaries:
        for cat, m in s["metrics"].items():
            c = counts.setdefault(cat, [0, 0])
            c[0] += m["passed"]
            c[1] += m["total"]
    rates = {cat: 100 * p / t for cat, (p, t) in sorted(counts.items()) if t}
    headline = sum(rates.values()) / len(rates) if rates else 0.0
    return {"headline": headline, "metrics": rates}


def collect(data: str, out: str, mode: str, shard: str, jsonl_files: list[str]) -> None:
    from olmocr.bench.benchmark import evaluate_candidate
    from olmocr.bench.tests import BaselineTest, load_tests

    # tests as benchmark.main loads them for a subset of the .jsonl files
    tests, category = [], {}
    # (a slice is written out first: load_tests renders every math test's reference equation)
    sliced = os.path.join(out, ".tests")
    os.makedirs(sliced, exist_ok=True)
    for spec in jsonl_files:
        path, _, _ = split(spec)
        cat = os.path.splitext(os.path.basename(path))[0]
        part = os.path.join(sliced, cat + ".jsonl")
        with open(part, "w") as f:
            f.writelines(json.dumps(t) + "\n" for t in read_tests(spec))
        for t in load_tests(part):
            category[t.id] = cat
            tests.append(t)
    pdfs = sorted({t.pdf for t in tests})
    for pdf in pdfs:
        if not any(t.type == "baseline" for t in tests if t.pdf == pdf):
            tests.append(BaselineTest(id=f"{pdf}_baseline", pdf=pdf, page=1, type="baseline"))
            category[tests[-1].id] = "baseline"

    # the scorer reads <candidate>/<pdf stem>_pg<page>_repeat1.md: link outputs/ into that layout
    cand = os.path.join(out, ".candidate")
    os.makedirs(cand, exist_ok=True)
    for t in tests:
        pid = t.pdf[:-4]
        src = os.path.join(out, "outputs", pid + ("" if t.page == 1 else f"_pg{t.page}") + ".md")
        dst = os.path.join(cand, f"{pid}_pg{t.page}_repeat1.md")
        if os.path.exists(src) and not os.path.lexists(dst):
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            os.symlink(src, dst)
    *_, errors, _, _, _, results = evaluate_candidate(cand, tests, pdfs, force=True)
    for e in errors:
        print(f"olmocr: {e}", file=sys.stderr)

    passed = {}
    for pages in results.values():
        for page_results in pages.values():
            for t, ok, _ in page_results:
                passed[t.id] = ok
    metrics: dict[str, dict] = {}
    # load_tests reads in parallel, so test order varies run to run: write docs.jsonl sorted
    with open(os.path.join(out, "docs.jsonl"), "w") as f:
        for t in sorted(tests, key=lambda t: t.id):
            ok = bool(passed.get(t.id, False))
            cat = category[t.id]
            m = metrics.setdefault(cat, {"passed": 0, "total": 0})
            m["total"] += 1
            m["passed"] += ok
            f.write(json.dumps({"id": t.id, "page": t.pdf[:-4], "category": cat, "type": t.type, "pass": ok}) + "\n")
    failures = os.path.join(out, "lit_failures.txt")
    summary = {
        "bench": "olmocr", "mode": mode, "shard": shard, "metrics": metrics, "n_docs": len(pdfs),
        "lit_failures": sum(1 for _ in open(failures)) if os.path.exists(failures) else 0,
    }
    with open(os.path.join(out, "summary.json"), "w") as f:
        json.dump(summary, f, indent=1)
    rates = combine([summary])
    print(f"olmocr {mode} {shard}: " + "  ".join(f"{k}={v:.1f}" for k, v in rates["metrics"].items()))
    shutil.rmtree(cand)
    shutil.rmtree(sliced)


if __name__ == "__main__":
    if sys.argv[1:2] == ["collect"]:
        collect(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:])
    elif sys.argv[1:2] == ["combine"]:
        print(json.dumps(combine([json.load(open(p)) for p in sys.argv[2:]]), indent=1))
    else:
        sys.exit(__doc__)
