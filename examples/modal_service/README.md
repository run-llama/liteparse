# Serving LiteParse + OCRia-nano on Modal

This example deploys **LiteParse** with **OCRia-nano** as a serverless, CPU-only document parsing service on [Modal](https://modal.com):

- **Zero GPU required**: OCRia-nano (~57 MB total weights) runs entirely on CPU.
- **Fast cold starts**: `lit models pull ocria-nano` is baked into the Modal image at build time.
- **Linear horizontal scaling**: Uses `ORT_INTRA_OP_NUM_THREADS=1` per worker process so concurrent replicas/workers avoid ONNX Runtime thread oversubscription.

## Prerequisites

```bash
pip install modal
modal setup
```

## 1. Batch-Parse a Directory of PDFs

```bash
modal run examples/modal_service/app.py --input-dir ./pdfs --output-dir ./out_md
```

Or test a single PDF:

```bash
modal run examples/modal_service/app.py --file ./sample.pdf
```

## 2. Deploy as an Auto-Scaling HTTP API

```bash
modal deploy examples/modal_service/app.py
```

Modal prints your endpoint URL (e.g. `https://<workspace>--liteparse-ocria-nano-service-parse-http.modal.run`). Test it with `curl`:

```bash
curl -X POST \
  -F "file=@sample.pdf" \
  "https://<workspace>--liteparse-ocria-nano-service-parse-http.modal.run"
```
