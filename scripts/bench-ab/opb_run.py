"""Omni Parse Bench for one lit binary: parse each page of a shard with the `lit` CLI, map the output to opb's
outputs as the upstream liteparse adapter does, and score each page with opb's own unit tests.

    python opb_run.py <lit> <data_dir> <out_dir> <noocr|ocria> <shard>   (run with the harness's python)

The upstream adapter (omni_parse_bench/harness/providers/liteparse.py) runs the pinned PyPI package, which an
A/B of a PR build can't use. This runs the same parse through the CLI instead -- markdown with
--keep-headers-footers (links kept, as upstream), and --extract-blocks JSON for the blocks (the same blocks
under every format, less the links, which `relink` puts back) -- and hands the result to the adapter's own
`parse`. Against an upstream run of the same lit version (2.21.1, every page, no OCR) the family scores are
identical and 2,933 of 2,937 predictions byte-identical (the rest: bold runs inside linked blocks).

A shard is `<k>of<n>`: every n-th page of the manifest, from the k-th. Writes to out_dir:
    summary.json    pass / total counts per family, which combine_opb.py pools across shards
    docs.jsonl      one line per test: id, page, family, suite, test_type, pass
    outputs/<page_id>.md, predictions/<page_id>.json
"""
from __future__ import annotations

import concurrent.futures
import json
import os
import re
import struct
import subprocess
import sys
import time
from pathlib import Path

from omni_parse_bench import data, vocab
from omni_parse_bench.harness import contract
from omni_parse_bench.harness.providers import liteparse as adapter
from omni_parse_bench.scorers.unit_tests import compare
from omni_parse_bench.scorers.unit_tests import tests as opb_tests

TIMEOUT = adapter.PARSE_TIMEOUT


def lit_args(lit: str, page: Path, fmt: str, mode: str) -> list[str]:
    """The adapter's settings: keep_headers_footers, links kept (it leaves extract_links at its default), one
    OCR worker, and the OCR backend always named: the text layer alone with tesseract named for noocr (with
    the ocria-nano models installed, an unnamed backend turns on LayoutNet's tables even without OCR), the
    ocria-nano backend at its default DPI for ocria."""
    args = [lit, "parse", str(page), "--format", fmt, "--quiet", "--keep-headers-footers",
            "--num-workers", "1"]
    if fmt == "json":
        args.append("--extract-blocks")
    args += ["--no-ocr", "--ocr-backend", "tesseract"] if mode == "noocr" else ["--ocr-backend", "ocria-nano"]
    return args


def f32(x):
    """JSON floats as the Python package hands them over: lit's f32 values widened to float, not the shortest
    decimal the CLI prints (they differ in the last digits, which a block's box fractions keep)."""
    if isinstance(x, float):
        return struct.unpack("f", struct.pack("f", x))[0]
    if isinstance(x, list):
        return [f32(v) for v in x]
    if isinstance(x, dict):
        return {k: f32(v) for k, v in x.items()}
    return x


LINK = re.compile(r"\[([^\]\n]+)\]\(([^)\s]+)\)")


def relink(blocks: list[dict], md: str) -> list[dict]:
    """The markdown's links put back into the blocks' text. The package reads its blocks from a markdown
    parse, whose text carries `[label](url)` (an underlined link's label as `<u>label</u>`); the CLI's JSON
    parse extracts no links, so each link of the markdown, in order, wraps the first occurrence of its plain
    label outside a link in the blocks' text from there on."""
    links = LINK.findall(md)
    if not links:
        return blocks
    texts = []   # (holder, key) of every text field in reading order: block text, lines, table cells

    def visit(b: dict) -> None:
        if isinstance(b.get("text"), str):
            texts.append((b, "text"))
        for i, _ in enumerate(b.get("lines") or []):
            texts.append((b["lines"], i))
        for row in ([b["header"]] if b.get("header") else []) + (b.get("rows") or []):
            for c in row:
                visit(c)

    for b in blocks:
        visit(b)
    at = 0
    for label, url in links:
        plain = label.replace("<u>", "").replace("</u>", "")
        for j in range(at, len(texts)):
            holder, key = texts[j]
            text = holder[key]
            linked = [m.span() for m in LINK.finditer(text)]
            # the label as the markdown has it (an underline the blocks kept), else its plain text
            hit = next(((i, len(sub)) for sub in dict.fromkeys((label, plain)) for i in find_all(text, sub)
                        if not any(a <= i < b for a, b in linked)), None)
            if hit:
                start, n = hit
                holder[key] = text[:start] + f"[{label}]({url})" + text[start + n:]
                at = j
                break
    return blocks


def find_all(text: str, sub: str):
    i = text.find(sub)
    while i >= 0:
        yield i
        i = text.find(sub, i + 1)


def lit(args: list[str]) -> str:
    out = subprocess.run(args, capture_output=True, text=True, errors="replace", timeout=TIMEOUT)
    if out.returncode:
        raise RuntimeError(f"lit exited {out.returncode}: {out.stderr.strip()[-500:]}")
    # the CLI ends its output with a newline the package's page.markdown doesn't have
    return out.stdout.removesuffix("\n")


def predict(lit_bin: str, page: data.Page, mode: str) -> tuple[dict, str, str | None]:
    """The page's outputs (empty on a failure, which fails every test as the harness scores a failed page),
    lit's markdown and the error, if any."""
    wants = frozenset(page.outputs) & adapter.SUPPORTS
    md = ""
    try:
        raw = {"markdown": "", "width": 0.0, "height": 0.0, "blocks": []}
        if wants:   # a blocks-only page too: its links go back into the blocks (relink)
            md = raw["markdown"] = lit(lit_args(lit_bin, page.doc_path, "markdown", mode))
        if "blocks" in wants:
            doc = json.loads(lit(lit_args(lit_bin, page.doc_path, "json", mode)))
            if not doc["pages"]:
                raise ValueError("LiteParse returned no pages")
            p = f32(doc["pages"][0])
            raw |= {"width": p["width"], "height": p["height"], "blocks": relink(p.get("blocks") or [], md)}
        outputs, errs = adapter.parse(raw, contract.Request(wants, {}), adapter.LiteParse(ocr=mode == "ocria",
                                      ocr_backend="ocria-nano" if mode == "ocria" else "tesseract"))
        return outputs, md, "; ".join(f"{k}: {v}" for k, v in errs.items()) or None
    except Exception as exc:  # noqa: BLE001 -- a failed page scores as one with no outputs
        return {}, md, f"{type(exc).__name__}: {exc}"


def main() -> None:
    lit_bin, data_dir, out, mode, shard = sys.argv[1:6]
    k, n = (int(x) for x in shard.split("of"))
    out = Path(out)
    for d in ("outputs", "predictions"):
        (out / d).mkdir(parents=True, exist_ok=True)
    _, pages = data.read_manifest(data_dir)
    pages = pages[k - 1::n]
    workers = int(os.environ.get("AB_CONCURRENCY", "4"))
    started = time.time()
    counts: dict[str, dict[str, int]] = {}
    failed, lines = [], []
    with concurrent.futures.ThreadPoolExecutor(workers) as pool:
        jobs = {pool.submit(predict, lit_bin, p, mode): p for p in pages}
        for i, job in enumerate(concurrent.futures.as_completed(jobs), 1):
            page = jobs[job]
            outputs, md, err = job.result()
            if err:
                failed.append({"page": page.page_id, "error": err})
            (out / "outputs" / f"{page.page_id}.md").write_text(md)
            (out / "predictions" / f"{page.page_id}.json").write_text(
                json.dumps({"pages": [outputs]}, ensure_ascii=False))
            gold = opb_tests.read(page.gt_path)
            by_id = {t.id: t for t in gold}
            for v in compare.score(outputs, gold):
                t = by_id[v.id]
                fam = vocab.FAMILIES[t.test_type]
                ok = v.result == "pass"
                c = counts.setdefault(fam, {"passed": 0, "tests": 0})
                c["passed"] += ok
                c["tests"] += 1
                lines.append({"id": v.id, "page": page.page_id, "family": fam, "suite": page.suite,
                              "test_type": t.test_type, "pass": ok})
            if i % 250 == 0:
                print(f"  {i}/{len(pages)} pages, {time.time() - started:.0f} s", file=sys.stderr, flush=True)
    with open(out / "docs.jsonl", "w") as docs:
        for x in sorted(lines, key=lambda x: (x["page"], x["id"])):
            docs.write(json.dumps(x, ensure_ascii=False) + "\n")
    failed.sort(key=lambda x: x["page"])
    metrics = {f: c["passed"] / c["tests"] * 100 for f, c in counts.items()}
    head = [metrics[f] for f in vocab.HEADLINE_FAMILIES if f in metrics]
    metrics["headline"] = sum(head) / len(head) if head else 0.0
    summary = {"bench": "opb", "mode": mode, "shard": shard, "metrics": metrics, "counts": counts,
               "n_docs": len(pages), "failed": failed, "seconds": round(time.time() - started, 1)}
    (out / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False))
    print(f"opb {mode} {shard}: {len(pages)} pages, {len(failed)} failed, headline {metrics['headline']:.2f}, "
          f"{summary['seconds']} s", file=sys.stderr)


if __name__ == "__main__":
    main()
