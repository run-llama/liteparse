"""Compare two bench-ab result trees and write the PR report.

    python3 compare.py BASE_DIR HEAD_DIR OUT_DIR

Each tree is laid out <bench>/<mode>/<shard>/{summary.json, docs.jsonl, outputs/} as the runners
(scripts/bench-ab/<bench>.sh run) write it. OUT_DIR gets report.md (the PR comment), and
diffs/<bench>/<mode>/<doc>.diff for every document whose output changed. A doc line in docs.jsonl
carries either "pass" (one test: olmOCR, OPB) or "metrics" (scores of one case: ParseBench).
"""
from __future__ import annotations

import difflib
import importlib
import json
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
BENCHES = {"parsebench": "ParseBench-2", "opb": "OmniParseBench", "olmocr": "olmOCR-bench"}
MODES = {"noocr": "no OCR", "ocria": "OCRia-nano-1"}
TOP = 8          # documents listed per direction
INLINE_DIFFS = 3  # regressed documents whose diff is shown in the comment
DIFF_LINES = 30
DIFF_WIDTH = 160  # a paragraph is one line in markdown; clip it in the comment (the artifact has it whole)


def load(tree: Path, bench: str, mode: str):
    """Summaries, doc lines by id, and output files by name, merged over the shards."""
    summaries, docs, outputs = [], {}, {}
    root = tree / bench / mode
    if not root.is_dir():
        return None
    for shard in sorted(p for p in root.iterdir() if p.is_dir()):
        s = shard / "summary.json"
        if not s.exists():
            continue
        summaries.append(json.loads(s.read_text()))
        d = shard / "docs.jsonl"
        if d.exists():
            for line in d.read_text().splitlines():
                if line.strip():
                    x = json.loads(line)
                    docs[x["id"]] = x
        o = shard / "outputs"
        if o.is_dir():
            for f in o.rglob("*"):
                if f.is_file():
                    outputs[f.relative_to(o).as_posix()] = f
    return summaries, docs, outputs


def failures(summaries: list[dict]) -> int:
    """Documents lit failed on (a crash or timeout scores as an empty output, not as an error)."""
    return sum(len(s.get("failed") or []) + int(s.get("lit_failures") or 0) for s in summaries)


def doc_score(x: dict) -> float:
    if "pass" in x:
        return float(bool(x["pass"]))
    m = x.get("metrics") or {}
    return sum(m.values()) / len(m) if m else 0.0


def doc_key(x: dict) -> str:
    """Tests group by their page for the per-document lists; cases are their own document."""
    return str(x.get("page") or x["id"])


def fmt(v: float | None) -> str:
    if v is None:
        return "—"
    return f"{v * 100:.2f}" if abs(v) <= 1.0 else f"{v:.2f}"


def fmt_delta(a: float | None, b: float | None) -> str:
    if a is None or b is None:
        return "—"
    d = (b - a) * (100 if max(abs(a), abs(b)) <= 1.0 else 1)
    if abs(d) < 0.005:
        return "0.00"
    return f"{'🟢 +' if d > 0 else '🔴 '}{d:.2f}"


def compare(base: Path, head: Path, out: Path) -> str:
    lines = ["<!-- bench-ab -->", "## Benchmark A/B", ""]
    headline_rows, sections = [], []
    for bench, title in BENCHES.items():
        for mode, mode_title in MODES.items():
            a, b = load(base, bench, mode), load(head, bench, mode)
            if a is None and b is None:
                continue
            label = f"{title} ({mode_title})"
            if a is None or b is None or not a[0] or not b[0]:
                side = "base" if not a or not a[0] else "head"
                headline_rows.append(f"| {label} | — | — | — | — | missing {side} results |")
                continue
            combine = importlib.import_module(f"combine_{bench}").combine
            ca, cb = combine(a[0]), combine(b[0])
            sa, sb = {s["shard"] for s in a[0]}, {s["shard"] for s in b[0]}
            note = "" if sa == sb else f" (shards differ: {sorted(sa ^ sb)})"
            fa, fb = failures(a[0]), failures(b[0])
            if fa or fb:
                note += f" · lit failed on {fa} → {fb} docs"

            # per document
            per_a, per_b = defaultdict(list), defaultdict(list)
            for i, x in a[1].items():
                per_a[doc_key(x)].append(doc_score(x))
            for i, x in b[1].items():
                per_b[doc_key(x)].append(doc_score(x))
            deltas = {k: sum(per_b[k]) / len(per_b[k]) - sum(per_a[k]) / len(per_a[k])
                      for k in per_a.keys() & per_b.keys()}
            gains = sum(1 for i in a[1].keys() & b[1].keys() if doc_score(b[1][i]) > doc_score(a[1][i]))
            losses = sum(1 for i in a[1].keys() & b[1].keys() if doc_score(b[1][i]) < doc_score(a[1][i]))

            # changed outputs
            changed = []
            for name in sorted(a[2].keys() & b[2].keys()):
                ta = a[2][name].read_text(errors="replace")
                tb = b[2][name].read_text(errors="replace")
                if ta != tb:
                    diff = "".join(difflib.unified_diff(ta.splitlines(True), tb.splitlines(True),
                                                        f"base/{name}", f"head/{name}"))
                    p = out / "diffs" / bench / mode / (name + ".diff")
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_text(diff)
                    changed.append((name, diff))
            headline_rows.append(f"| {label} | {fmt(ca['headline'])} | {fmt(cb['headline'])} | "
                                 f"{fmt_delta(ca['headline'], cb['headline'])} | "
                                 f"+{gains} / −{losses} | {len(changed)}{note} |")

            s = [f"<details><summary><b>{label}</b>: {fmt_delta(ca['headline'], cb['headline'])}, "
                 f"{len(changed)} outputs changed</summary>", ""]
            if mode == "ocria":
                s += ["_The learned table model isn't deterministic: a few table documents can flip with no "
                      "change. Weigh single-document flips here with that in mind._", ""]
            s += ["| Metric | Base | Head | Δ |", "|---|---:|---:|---:|"]
            for k in sorted(ca["metrics"].keys() | cb["metrics"].keys()):
                va, vb = ca["metrics"].get(k), cb["metrics"].get(k)
                s.append(f"| {k} | {fmt(va)} | {fmt(vb)} | {fmt_delta(va, vb)} |")
            worst = sorted((d, k) for k, d in deltas.items() if d < 0)[:TOP]
            best = sorted(((d, k) for k, d in deltas.items() if d > 0), reverse=True)[:TOP]
            if worst:
                s += ["", "Worse: " + ", ".join(f"`{k}` ({d * 100:+.1f})" for d, k in worst)]
            if best:
                s += ["", "Better: " + ", ".join(f"`{k}` ({d * 100:+.1f})" for d, k in best)]
            shown = 0
            worst_keys = [k for _, k in worst]
            for k in worst_keys:
                for name, diff in changed:
                    stem = name.rsplit(".", 1)[0]
                    if shown < INLINE_DIFFS and stem in (k, k.replace("/", "__")):
                        body = [l if len(l) <= DIFF_WIDTH else l[:DIFF_WIDTH] + " …"
                                for l in diff.splitlines()[2:DIFF_LINES + 2]]
                        s += ["", f"<details><summary><code>{name}</code></summary>", "", "```diff",
                              *body, "```", "</details>"]
                        shown += 1
            s += ["", "</details>", ""]
            sections.append("\n".join(s))

    lines += ["| Benchmark | Base | Head | Δ | Flips | Outputs changed |", "|---|---:|---:|---:|---:|---:|",
              *headline_rows, "", *sections,
              "Diffs of every changed output are in the `bench-ab-report` artifact of the run."]
    return "\n".join(lines)


def main():
    base, head, out = map(Path, sys.argv[1:4])
    out.mkdir(parents=True, exist_ok=True)
    report = compare(base, head, out)
    (out / "report.md").write_text(report)
    print(report)


if __name__ == "__main__":
    main()
