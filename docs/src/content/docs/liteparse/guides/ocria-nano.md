---
title: "OCRia-nano-1.5"
description: OCRia-nano-1.5 is LlamaIndex's 32M-parameter OCR, table and layout model pipeline built for LiteParse.
sidebar:
  label: OCRia-nano-1.5
  order: 5
---

OCRia-nano-1.5 is LiteParse's own OCR and document-parsing model pipeline, built to be the best document parsing you
can run on a CPU. It is 32M parameters (55 MB) in total and its open weights are on
[Hugging Face](https://huggingface.co/llamaindex/OCRia-nano).

With OCRia-nano-1.5, LiteParse scores 63.1 on ParseBench-2 and 78.3 on OmniParseBench, and parses over 26 pages per
second on a 16-vCPU machine. The model is available under a modified OpenRAIL license.

- [Launch blog](https://www.llamaindex.ai/blog/introducing-ocria-nano-1-5)
- [Technical report (PDF)](https://arxiv.org/abs/2611.38018)
- [Model card on Hugging Face](https://huggingface.co/llamaindex/OCRia-nano)

## What's in OCRia-nano-1.5

- **Text-line detector**: finds text lines on your documents, with a RepVGG-style FPN that handles dense text,
  tightly packed columns and small footnotes.
- **Script router**: picks a recognizer for each line, so documents that mix scripts get the best recognizer.
- **Four recognizers**: Latin, CJK (Chinese, Japanese, Korean), right-to-left (Arabic, Hebrew, ...) and a world-script
  model covering about 17 more scripts. They read 48 px text crops and were trained on a broad multilingual data mix.
- **LayoutNet**: a joint table and layout model. It reads a compact 768×768 render of the page through an HGNetV2-B0
  backbone to find tables, group layout blocks and set the reading order, and an axial-attention head predicts each
  table's rows, columns, spanning headers and multi-line cells, including borderless grids.

Everything runs in-process through ONNX Runtime, which is downloaded once with the models.

### What changed since OCRia-nano-1.0

Compared with OCRia-nano-1.0, the new models add 5 to 8 points on text across ParseBench-2 and OmniParseBench, 6 points
on ParseBench-2 tables, and nearly 11 points on arXiv math pages in olmOCR-Bench. The package is larger (32M parameters,
up from 8.2M) and its file format changed, so LiteParse 2.23 and later only run OCRia-nano-1.5: run
`lit models pull ocria-nano` again after upgrading.

## Install

The weights are not bundled with LiteParse. You can download them with:

```bash
lit models pull ocria-nano     # models + ONNX Runtime, sha256 verified
lit models list                # installed packages
lit models rm ocria-nano       # remove
```

Offline or air-gapped machines can install from a directory holding the package files:

```bash
lit models pull ocria-nano --from <dir>
```

Use `--model-dir <path>` for a portable or per-command model directory (for example
`lit models pull ocria-nano --model-dir ./models`, then `lit parse scan.pdf --model-dir ./models`).
It overrides `LITEPARSE_MODEL_DIR`, which moves the model directory for every command (default
`~/.cache/liteparse/models`). `ORT_DYLIB_PATH` points at an existing ONNX Runtime library.

## Use it from the CLI

Once pulled, OCRia-nano-1.5 becomes the default backend:

```bash
lit parse scan.pdf                           # OCRia-nano-1.5 OCR + LayoutNet tables
lit parse scan.pdf --format markdown         # tables come out as Markdown tables
lit parse scan.pdf --ocr-backend tesseract   # back to Tesseract for one run
```

- Pages render at 250 dpi (Tesseract: 150). `--dpi` overrides it.
- `--ocr-language` is ignored: OCRia-nano-1.5 detects each line's script and picks the recognizer itself.

See the [CLI reference](/liteparse/cli-reference/#lit-models) for every option.

## Use it from Python

```python
from liteparse import LiteParse, models

models.pull("ocria-nano")  # once
result = LiteParse(ocr_backend="ocria-nano").parse("scan.pdf")
```

## Use it from Node.js / TypeScript

```typescript
import { LiteParse, models } from "@llamaindex/liteparse";

await models.pull("ocria-nano"); // once
const result = await new LiteParse({ ocrBackend: "ocria-nano" }).parse("scan.pdf");
```

## Use it in the browser (WASM)

The WASM package runs the same OCRia-nano-1.5 models inside WebAssembly, in browsers, Node, Deno and Cloudflare Workers.
The models download on first use:

```ts
import init, { LiteParse, OcriaNano } from "@llamaindex/liteparse-wasm";
await init();

const ocria = await OcriaNano.fromUrl(); // downloads from Hugging Face, checks sha256
const parser = LiteParse.withOcriaNano({ ocrEnabled: true, outputFormat: "markdown" }, ocria);
const result = await parser.parse(pdfBytes);
```

`OcriaNano.fromUrl({ scripts: ["latin"], layout: false })` is the smallest setup (about 7 MB of models). See
[Browser usage](/liteparse/guides/browser-usage/#ocr-with-ocria-nano-15) for self-hosting and bundling the files.

## Benchmarks

We report every category rather than one overall score: parsers are good at different things. The two GPU
vision-language models are 18–31x larger and are a reference point for what much larger models reach, not like-for-like
competitors. Bold marks the best CPU score.

| | LiteParse + OCRia-nano-1.5 | LiteParse + OCRia-nano-1.0 | PaddleOCR-VL-1.8 *(reference)* | Granite-Docling-v2-500M *(reference)* |
| --- | ---: | ---: | ---: | ---: |
| Runs on | CPU | CPU | GPU | GPU |
| Parameters | 32M | 8.2M | 0.99B¹ | 577M |
| Size | 55 MB | 31 MB | 2.05 GB¹ | 1.15 GB |
| **ParseBench-2** | | | | |
| text | **74.77** | 69.49 | 77.31 | 71.23 |
| tables | **67.74** | 61.42 | 80.79 | 67.89 |
| layout | **74.19** | 72.76 | 74.81 | 78.66 |
| forms | **73.96** | 72.77 | 74.33 | 79.41 |
| formatting | 84.67 | **84.99** | 79.60 | 77.35 |
| **OmniParseBench** | | | | |
| text | **65.41** | 57.23 | 72.41 | 58.67 |
| tables | **76.72** | 73.97 | 88.86 | 66.39 |
| layout | **92.80** | 90.97 | 91.47 | 92.47 |
| **olmOCR-Bench** | | | | |
| arxiv_math | **64.5** | 53.7 | 84.3 | 60.5 |
| baseline | **99.7** | 99.5 | 99.6 | 97.2 |
| headers_footers | **88.7** | 87.8 | 95.8 | 89.6 |
| long_tiny_text | **81.7** | 76.9 | 81.4 | 76.7 |
| multi_column | **73.5** | 71.8 | 82.6 | 71.5 |
| old_scans | **28.1** | 25.7 | 48.9 | 35.4 |
| old_scans_math² | 0.0 | 0.0 | 75.5 | 62.4 |
| table_tests | **75.9** | 74.6 | 85.6 | 78.7 |

¹ The full pipeline: a 0.96B VLM plus the PP-DocLayoutV4 layout model (~34M).
² LiteParse writes math as LaTeX by reading a PDF's embedded fonts. Scanned pages have no fonts to read, so it doesn't
yet recognize math on scans.

*Benchmarks: ParseBench-2 (dataset v2.11, parse-bench 2.2.4), OmniParseBench v1.10.11, olmOCR-Bench (olmocr 0.4.27).
LiteParse was run with each benchmark's official adapter on a desktop CPU; the OCRia-nano-1.0 column is LiteParse 2.22,
the release that shipped it. On ParseBench-2, the VLM scores are their official published outputs, re-scored on the
same data; on OmniParseBench and olmOCR-Bench they were served on NVIDIA L4 GPUs with each benchmark's reference
server. Failed pages count as zero: PaddleOCR-VL 2 and Granite-Docling 54 on OmniParseBench, Granite-Docling 36 on
olmOCR-Bench.*

### Speed and cost

Throughput on Modal CPU containers over 500 documents, half needing OCR and half born-digital:

| Modal container | Workers | Pages/s | $ per 1M pages |
| --- | ---: | ---: | ---: |
| 2 vCPU / 4 GiB | 4 | 5.24 | $6.70 |
| 4 vCPU / 8 GiB | 8 | 12.28 | $5.71 |
| 8 vCPU / 16 GiB | 16 | 18.48 | $7.59 |
| 16 vCPU / 32 GiB | 32 | 26.40 | $10.63 |

## License

The OCRia-nano-1.5 weights are licensed separately from LiteParse, under a modified OpenRAIL license (see the `LICENSE` in
the [model repository](https://huggingface.co/llamaindex/OCRia-nano)).
