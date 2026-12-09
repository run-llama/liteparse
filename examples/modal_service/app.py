"""Production-ready Modal service for LiteParse + OCRia-nano (CPU-only).

Why CPU-only on Modal?
- OCRia-nano runs entirely on CPU (~57 MB total weights) with zero GPU cold starts.
- Pre-baking `lit models pull ocria-nano` into the container image gives sub-second
  container startup and deterministic, pinned weights.
- For high-throughput batch jobs or multi-worker containers, setting
  `ORT_INTRA_OP_NUM_THREADS=1` avoids ONNX Runtime thread oversubscription across
  concurrent workers and yields near-linear horizontal scaling.

Quick start:
    # 1. Batch-parse a local folder of PDFs in parallel on Modal
    modal run examples/modal_service/app.py --input-dir ./pdfs

    # 2. Deploy as an auto-scaling HTTP API
    modal deploy examples/modal_service/app.py
"""

from __future__ import annotations

import os
import time
from pathlib import Path
from typing import Any

import modal

APP_NAME = "liteparse-ocria-nano-service"
MODEL_DIR = "/opt/liteparse/models"

# Bake LiteParse and OCRia-nano weights into the image at build time so containers
# start immediately with zero runtime downloads.
image = (
    modal.Image.debian_slim(python_version="3.12")
    .pip_install("liteparse", "fastapi[standard]", "python-multipart")
    .env(
        {
            "LITEPARSE_MODEL_DIR": MODEL_DIR,
            # Pin 1 intra-op thread per worker process for maximum multi-container /
            # multi-worker throughput without thread contention.
            "ORT_INTRA_OP_NUM_THREADS": "1",
            "OMP_NUM_THREADS": "1",
        }
    )
    .run_commands(f"mkdir -p {MODEL_DIR} && lit models pull ocria-nano")
)

app = modal.App(APP_NAME, image=image)


@app.cls(
    # Sweet spot for cost-efficiency on Modal (~$6 / 1M pages): 2 vCPU / 4 GiB RAM
    # per replica, scaled horizontally across replicas. For lower single-document
    # tail latency on large PDFs, bump cpu=4.0, memory=8192 and remove the
    # ORT_INTRA_OP_NUM_THREADS=1 override above.
    cpu=2.0,
    memory=4096,
    scaledown_window=120,
    max_containers=64,
)
@modal.concurrent(max_inputs=2)
class LiteParseWorker:
    @modal.enter()
    def startup(self) -> None:
        from liteparse import LiteParse

        self.parser = LiteParse(
            ocr_backend="ocria-nano",
            output_format="markdown",
        )

    @modal.method()
    def parse_pdf_bytes(
        self,
        pdf_bytes: bytes,
        filename: str = "document.pdf",
        keep_headers_footers: bool = False,
    ) -> dict[str, Any]:
        """Parse a single PDF (bytes) and return markdown + timing metadata."""
        t0 = time.perf_counter()
        result = self.parser.parse(
            pdf_bytes,
            keep_headers_footers=keep_headers_footers,
        )
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        pages = [
            {
                "page_num": p.page_num,
                "markdown": p.markdown,
                "text": p.text,
            }
            for p in result.pages
        ]
        markdown = "\n\n---\n\n".join(p["markdown"] for p in pages)
        return {
            "filename": filename,
            "num_pages": len(pages),
            "elapsed_ms": round(elapsed_ms, 1),
            "markdown": markdown,
            "pages": pages,
        }


@app.function(cpu=2.0, memory=4096, scaledown_window=120)
@modal.fastapi_endpoint(method="POST", docs=True)
async def parse_http(
    file: Any = None,
    keep_headers_footers: bool = False,
) -> dict[str, Any]:
    """HTTP endpoint: POST a PDF as multipart/form-data (`file=@doc.pdf`)."""
    from fastapi import File, HTTPException, UploadFile

    if not isinstance(file, UploadFile):
        raise HTTPException(status_code=400, detail="Upload a PDF as multipart form field 'file'")
    data = await file.read()
    if not data:
        raise HTTPException(status_code=400, detail="Empty file")
    worker = LiteParseWorker()
    return worker.parse_pdf_bytes.remote(
        data,
        filename=file.filename or "document.pdf",
        keep_headers_footers=keep_headers_footers,
    )


@app.local_entrypoint()
def main(
    input_dir: str = "",
    file: str = "",
    output_dir: str = "",
    keep_headers_footers: bool = False,
) -> None:
    """Batch-parse one PDF or a directory of PDFs in parallel on Modal."""
    paths: list[Path] = []
    if file:
        paths.append(Path(file))
    elif input_dir:
        paths.extend(sorted(Path(input_dir).rglob("*.pdf")))
    else:
        raise SystemExit("Pass --file path/to/doc.pdf or --input-dir path/to/pdfs/")

    if not paths:
        raise SystemExit("No PDF files found.")

    worker = LiteParseWorker()
    t0 = time.perf_counter()
    payloads = [(p.read_bytes(), p.name, keep_headers_footers) for p in paths]
    results = list(worker.parse_pdf_bytes.starmap(payloads))
    wall_s = time.perf_counter() - t0

    total_pages = sum(r["num_pages"] for r in results)
    print(
        f"Parsed {len(results)} documents ({total_pages} pages) in {wall_s:.2f}s "
        f"({total_pages / max(wall_s, 1e-6):.2f} pages/sec)"
    )

    if output_dir:
        out_root = Path(output_dir)
        out_root.mkdir(parents=True, exist_ok=True)
        for src, res in zip(paths, results):
            out_path = out_root / f"{src.stem}.md"
            out_path.write_text(res["markdown"], encoding="utf-8")
        print(f"Wrote {len(results)} markdown files to {out_root}")
    elif len(results) == 1:
        print("\n--- MARKDOWN PREVIEW ---\n")
        print(results[0]["markdown"][:2000])
