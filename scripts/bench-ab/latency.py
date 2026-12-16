"""Latency A/B of two `lit` binaries on one machine: a fixed sample of the benchmark documents, each
parsed by both binaries in a random order, one parse at a time, a few repeats each.

    python3 latency.py BASE_LIT HEAD_LIT OUT_DIR MODE [--docs N] [--reps R]

Documents come from the datasets the bench runners set up under $AB_CACHE (<bench>/data): every Nth
file in sorted order per benchmark, so both sides and every run time the same files. The benchmark
documents are single pages, where process start-up is a good part of the time, so no OCR also times
demo/docs/apple-10k-2024.pdf (121 pages) whole, as the group "10-K". Each parse is
`lit parse <doc> --format markdown --quiet` (noocr: --no-ocr and no model package; ocria:
--ocr-backend ocria-nano), timed by wall clock and by the process's CPU time (os.wait4 rusage, user +
system, which shrugs off most of a shared runner's noise). OUT_DIR gets latency.json.

A doc's time is its median over repeats; the headline is the geometric mean over docs of head/base,
with a 95% bootstrap interval over docs, overall and per benchmark.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import random
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

BENCHES = ("parsebench", "opb", "olmocr")
LONG = Path(__file__).resolve().parents[2] / "demo/docs/apple-10k-2024.pdf"
TIMEOUT = 300


def sample(cache: Path, n: int, mode: str) -> list[tuple[str, Path]]:
    exts = {".pdf"} if mode == "noocr" else {".pdf", ".png", ".jpg"}
    docs = []
    for bench in BENCHES:
        root = cache / bench / "data"
        files = sorted(p for p in root.rglob("*") if p.suffix.lower() in exts and p.is_file()
                       and "/.cache/" not in p.as_posix())
        if not files:
            raise SystemExit(f"no documents under {root}: run scripts/bench-ab/{bench}.sh setup")
        step = max(1, len(files) // n)
        docs += [(bench, p) for p in files[::step][:n]]
    if mode == "noocr" and LONG.exists():
        docs.append(("10-K", LONG))
    return docs


def parse(lit: str, doc: Path, args: list[str], env: dict) -> tuple[float, float, bool]:
    """(wall seconds, cpu seconds, ok) of one parse."""
    t = time.perf_counter()
    p = subprocess.Popen([lit, "parse", str(doc), "--format", "markdown", "--quiet", *args],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    deadline = t + TIMEOUT
    while True:
        pid, status, ru = os.wait4(p.pid, os.WNOHANG)
        if pid:
            break
        if time.perf_counter() > deadline:
            p.kill()
            pid, status, ru = os.wait4(p.pid, 0)
            break
        time.sleep(0.002)
    wall = time.perf_counter() - t
    p.returncode = os.waitstatus_to_exitcode(status)
    return wall, ru.ru_utime + ru.ru_stime, p.returncode == 0


def geomean_ci(ratios: list[float], seed: int = 0) -> tuple[float, float, float]:
    logs = [math.log(r) for r in ratios]
    g = math.exp(statistics.fmean(logs))
    rng = random.Random(seed)
    boots = sorted(math.exp(statistics.fmean(rng.choices(logs, k=len(logs)))) for _ in range(2000))
    return g, boots[50], boots[1949]


def summarize(rows: list[dict], key: str) -> dict:
    ok = [r for r in rows if r["base_ok"] and r["head_ok"] and r[f"base_{key}"] > 0 and r[f"head_{key}"] > 0]
    if not ok:
        return {}
    if len(ok) == 1:  # one document (the 10-K): its interval comes from the paired repeats
        ratios = [h / b for h, b in zip(ok[0][f"head_{key}s"], ok[0][f"base_{key}s"]) if b > 0]
    else:
        ratios = [r[f"head_{key}"] / r[f"base_{key}"] for r in ok]
    g, lo, hi = geomean_ci(ratios)
    return {"ratio": g, "lo": lo, "hi": hi, "n": len(ok),
            "base_total": sum(r[f"base_{key}"] for r in ok), "head_total": sum(r[f"head_{key}"] for r in ok)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("base")
    ap.add_argument("head")
    ap.add_argument("out")
    ap.add_argument("mode", choices=["noocr", "ocria"])
    ap.add_argument("--docs", type=int, default=None, help="documents per benchmark")
    ap.add_argument("--reps", type=int, default=None)
    ap.add_argument("--base-model-dir", default=None, help="LITEPARSE_MODEL_DIR for base (ocria mode)")
    ap.add_argument("--head-model-dir", default=None, help="LITEPARSE_MODEL_DIR for head (ocria mode)")
    a = ap.parse_args()
    docs_per = a.docs or (100 if a.mode == "noocr" else 40)
    reps = a.reps or (5 if a.mode == "noocr" else 3)
    cache = Path(os.environ.get("AB_CACHE", Path.home() / ".cache/liteparse-ab"))
    docs = sample(cache, docs_per, a.mode)

    env = dict(os.environ)
    if a.mode == "noocr":
        env["LITEPARSE_MODEL_DIR"] = tempfile.mkdtemp(prefix="no-models-")
        args = ["--no-ocr"]
    else:
        args = ["--ocr-backend", "ocria-nano", "--num-workers", "1"]
    sides = {"base": a.base, "head": a.head}
    side_envs = {"base": dict(env), "head": dict(env)}
    if a.mode == "ocria":
        if a.base_model_dir:
            side_envs["base"]["LITEPARSE_MODEL_DIR"] = a.base_model_dir
        if a.head_model_dir:
            side_envs["head"]["LITEPARSE_MODEL_DIR"] = a.head_model_dir

    # warm the page cache and the binaries
    for _, doc in docs[:: max(1, len(docs) // 6)]:
        for s, lit in sides.items():
            parse(lit, doc, args, side_envs[s])

    times = {(i, s): [] for i in range(len(docs)) for s in sides}
    ok = {(i, s): True for i in range(len(docs)) for s in sides}
    rng = random.Random(1)
    started = time.time()
    for rep in range(reps):
        order = list(range(len(docs)))
        rng.shuffle(order)
        for i in order:
            pair = list(sides)
            rng.shuffle(pair)
            for s in pair:
                wall, cpu, good = parse(sides[s], docs[i][1], args, side_envs[s])
                times[i, s].append((wall, cpu))
                ok[i, s] &= good

    rows = []
    for i, (bench, doc) in enumerate(docs):
        r = {"bench": bench, "doc": doc.name if bench == "10-K" else doc.relative_to(cache / bench / "data").as_posix()}
        for s in sides:
            r[f"{s}_wall"] = statistics.median(w for w, _ in times[i, s])
            r[f"{s}_cpu"] = statistics.median(c for _, c in times[i, s])
            r[f"{s}_ok"] = ok[i, s]
            r[f"{s}_walls"] = [round(w, 4) for w, _ in times[i, s]]
            r[f"{s}_cpus"] = [round(c, 4) for _, c in times[i, s]]
        rows.append(r)
    result = {"mode": a.mode, "docs_per_bench": docs_per, "reps": reps, "seconds": round(time.time() - started),
              "cpu_count": os.cpu_count(),
              "overall": {k: summarize(rows, k) for k in ("wall", "cpu")},
              "by_bench": {b: {k: summarize([r for r in rows if r["bench"] == b], k) for k in ("wall", "cpu")}
                           for b in dict.fromkeys(r["bench"] for r in rows)},
              "docs": rows}
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    (out / "latency.json").write_text(json.dumps(result, indent=1))
    w = result["overall"]["wall"]
    print(f"latency {a.mode}: {len(docs)} docs x {reps} reps in {result['seconds']} s; "
          f"head/base wall {w['ratio']:.3f} [{w['lo']:.3f}, {w['hi']:.3f}]")


if __name__ == "__main__":
    main()
