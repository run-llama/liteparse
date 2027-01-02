# @llamaindex/liteparse-wasm

Browser/WebAssembly build of [LiteParse](https://github.com/run-llama/liteparse) — a fast, lightweight PDF parser with spatial text extraction.

This package runs entirely in the browser. No server, no cloud calls.

## Install

```sh
npm install @llamaindex/liteparse-wasm
```

## Quick start

```ts
import init, { LiteParse } from "@llamaindex/liteparse-wasm";

// Load the wasm module (point at the file shipped with the package).
await init();

const parser = new LiteParse({
  ocrEnabled: false, // OCR requires a JS-side engine (see below)
  outputFormat: "json",
});

// `data` is a Uint8Array (e.g. from fetch / File / drag-drop).
const bytes = new Uint8Array(await file.arrayBuffer());
const result = await parser.parse(bytes);

console.log(result.text);          // full document text
console.log(result.pages[0]);      // per-page items with bboxes
```

### Images

`parse`, `isComplex` and `openBatchSession` also take image bytes: PNG, JPEG,
TIFF, WebP, BMP, GIF and SVG. Multi-page TIFFs keep their page order, skipping
reduced-resolution images and transparency masks marked by `NewSubfileType`.
If a page cannot be decoded, conversion fails with its page number.
TIFF pages use 150 dpi. Other images produce one page, sized from the image's
DPI metadata when available (otherwise 150 dpi). The format
is detected from the bytes, so no file name or MIME type is needed. An image has
no text layer, so its text comes from OCR (`ocrEnabled: true` with an
`ocrEngine`, or [OCRia-nano-1.5](#built-in-ocr-ocria-nano-15)).

```ts
const png = new Uint8Array(await (await fetch("/scan.png")).arrayBuffer());
const result = await parser.parse(png);
```

## PDF bookmarks

PDF bookmarks are available as a document-level outline on every parse result:

```ts
const result = await parser.parse(bytes);
for (const entry of result.outline) {
  console.log("  ".repeat(entry.level - 1), entry.title, "page", entry.pageIndex + 1);
}
```

Entries follow bookmark order. `level` starts at 1, `pageIndex` starts at 0,
and `yPdf` is an optional PDF-space Y coordinate measured from the bottom of
the page. The list is empty when there are no resolved bookmark destinations.
It describes the whole document, even when selecting pages or parsing in
batches; unresolved destinations are omitted.

## Document complexity

Before committing to a full parse, check whether a document needs OCR or heavier
processing. `isComplex` is a cheap, text-layer-only pass that returns one entry per page
with a `needsOcr` verdict and the signals behind it — useful for routing documents or
deciding whether the JS-side OCR engine is worth wiring up.

```ts
const parser = new LiteParse({ ocrEnabled: false });
const bytes = new Uint8Array(await file.arrayBuffer());
const pages = await parser.isComplex(bytes);

if (pages.some((p) => p.needsOcr)) {
  // This document would benefit from OCR — see "OCR in the browser" below
  for (const page of pages.filter((p) => p.needsOcr)) {
    console.log(`Page ${page.pageNumber}: ${page.reasons.join(", ")}`);
  }
}
```

`reasons` is one of `"scanned"`, `"no-text"`, `"sparse-text"`, `"embedded-images"`,
`"garbled"`, `"vector-text"`, or `"annotation-text"`.

## Config options

All optional, camelCase:

| Option | Type | Default | Description |
|---|---|---|---|
| `ocrLanguage` | `string` | `"eng"` | Language code passed to the OCR engine |
| `ocrEnabled` | `boolean` | `false` | Run OCR on text-sparse pages |
| `maxPages` | `number` | `1000` | Stop after this many pages |
| `targetPages` | `string` | — | e.g. `"1-5,10,15-20"` |
| `extractScreenshots` | `boolean` | `false` | Return parsed pages as PNG bytes on `result.screenshots` |
| `dpi` | `number` | `150` | Render DPI for OCR / screenshots |
| `outputFormat` | `"json" \| "text" \| "markdown"` | `"json"` | Output format; `"markdown"` returns rendered Markdown on `result.text` |
| `imageMode` | `"off" \| "placeholder" \| "embed"` | `"placeholder"` | How raster images are surfaced in markdown output |
| `extractLinks` | `boolean` | `true` | Render hyperlink annotations as `[text](url)` in markdown output |
| `extractVectorGraphics` | `boolean` | `false` | Include page-scoped shapes and merged horizontal/vertical lines |
| `extractAnnotations` | `boolean` | `false` | Include page annotations and their metadata/geometry in structured output |
| `extractStructureTree` | `boolean` | `false` | Include the tagged-PDF logical structure tree |
| `preserveVerySmallText` | `boolean` | `false` | Keep tiny text that's normally filtered |
| `password` | `string` | — | Password for protected PDFs |
| `quiet` | `boolean` | `false` | Suppress progress logging |
| `numWorkers` | `number` | `1` | Maximum concurrent OCR calls |
| `ocrEngine` | `object` | — | JS-side OCR engine (see below) |
| `onOcrPage` | `(page: ParsedPage) => void` | — | Early OCR text and boxes during `parse()` |

## OCR in the browser

The native HTTP-OCR and Tesseract backends are not available in the browser.
To use OCR, set `ocrEnabled: true` and supply an `ocrEngine` object with a
`recognize` method. Supplying `ocrEngine` alone does not enable OCR.

```ts
const parser = new LiteParse({
  ocrEnabled: true,
  ocrLanguage: "eng",
  // Use more than 1 only if the engine supports concurrent jobs.
  numWorkers: 2,
  ocrEngine: {
    /**
     * @param imageData PNG-encoded image bytes
     * @param width  rendered page width  in pixels
     * @param height rendered page height in pixels
     * @param language e.g. "eng"
     * @returns array of { text, bbox: [x1,y1,x2,y2], confidence }
     */
    async recognize(imageData, width, height, language) {
      // e.g. call a worker that wraps tesseract.js, or a remote OCR service
      return [
        { text: "Hello", bbox: [10, 20, 80, 40], confidence: 0.98 },
      ];
    },
  },
});
```

LiteParse keeps at most `numWorkers` calls to `recognize` active. When one call
finishes, LiteParse prepares and starts the next page without waiting for the
other calls. An OCR engine can send the calls to a Web Worker pool or to
concurrent HTTP requests. Results stay assigned to their source pages when
jobs finish out of order. Active calls can keep up to `numWorkers` rendered
page rasters in memory, so use a small value for high-DPI documents.

A failed `recognize` call only affects its own page. For recognition failures,
`ocrFailureFatal: true` (the default) rejects parsing only when every OCR call
failed and at least one failed page had little native text. Other parsing or
callback errors can also reject parsing. If parsing fails, OCR calls that have
already started can continue.

### Built-in OCR: OCRia-nano-1.5

OCRia-nano-1.5, LiteParse's own OCR models, also runs inside the WASM build: the
same detector, script router and recognizers as the native CLI, executed in
WebAssembly (no server, no ONNX Runtime). Optionally it also runs LayoutNet,
LiteParse's learned table and layout model. The models are downloaded on first
use; load them once and share the handle. See the [OCRia-nano-1.5 guide](https://developers.llamaindex.ai/liteparse/guides/ocria-nano/) and the
[model card](https://huggingface.co/llamaindex/OCRia-nano).

```ts
import init, { LiteParse, OcriaNano } from "@llamaindex/liteparse-wasm";
await init();

// Downloads this release's model files from Hugging Face and checks their sha256.
const ocria = await OcriaNano.fromUrl();

const parser = LiteParse.withOcriaNano({ ocrEnabled: true, outputFormat: "markdown" }, ocria);
const result = await parser.parse(pdfBytes);
```

`fromUrl` options:

| Option | Default | |
| --- | --- | --- |
| `baseUrl` | this release on Hugging Face | where the files are (`<baseUrl>/<file>`), e.g. your own CDN |
| `scripts` | all | recognizers to download: `"latin"` (always), `"cjk"`, `"rtl"`, `"world"`; lines routed to a missing one are read by the Latin model |
| `layout` | `true` | download LayoutNet (learned tables / layout) |
| `verify` | `true` | check each file's size and sha256 against the release |

```ts
// smallest setup: Latin OCR only, from your own host (about 7 MB of models)
const ocria = await OcriaNano.fromUrl({ baseUrl: "https://cdn.example.com/ocria-nano", scripts: ["latin"], layout: false });
```

To cache or bundle the files yourself, pass their bytes to `OcriaNano.load`
instead: `OcriaNano.load({ det, detMeta, router, recLatin: { onnx, charset },
recCjk, recRtl, recWorld, tablenet, tablenetAxial })`, each a `Uint8Array` of the
file of that name in the model repository (`det.onnx`, `det.meta.json`, `router.onnx`,
`rec_latin.onnx` + `rec_latin.charset.json` + `rec_latin.meta.json`, ...,
`tablenet.onnx`, `tablenet_axial.bin`).

| Files | Size |
| --- | --- |
| Detector + router + Latin recognizer (`det`, `router`, `rec_latin`) | 7 MB |
| All four recognizers (+ `rec_cjk`, `rec_rtl`, `rec_world`) | 28 MB |
| LayoutNet (`tablenet.onnx` + `tablenet_axial.bin`) | 27 MB |

Notes:

- The OCRia-nano-1.5 models are licensed separately from LiteParse (see the
  `LICENSE` in the model repository); using them is opt-in.
- Output matches the native CLI on clean pages. On very noisy scans a few
  characters can differ: the Latin recognizer is int8-quantized, and WASM
  evaluates it with slightly different rounding than ONNX Runtime does natively.
- OCR runs on one thread: about 1-4 s per scanned page on a laptop, versus
  0.3-0.6 s natively with all cores. Pages with a text layer are not OCR'd.
- The build uses WebAssembly SIMD, available in all current browsers, Node 16.4+,
  Deno and Cloudflare Workers.

### Receive OCR pages before parsing ends

With `onOcrPage`, LiteParse merges each completed OCR result into its page on
the caller thread. Set it to receive that page's text and boxes before parsing
finishes:

```typescript
import type { ParsedPage } from "@llamaindex/liteparse-wasm";

const previews = new Map<number, ParsedPage>();
const parser = new LiteParse({
  ocrEnabled: true,
  ocrEngine,
  numWorkers: 4,
  onOcrPage(page) {
    previews.set(page.pageNum, page);
    // Schedule a UI update here. Keep this callback short and synchronous.
  },
});
const result = await parser.parse(pdfBytes);
// Replace the previews with the final pages, which include document layout.
previews.clear();
for (const page of result.pages) previews.set(page.pageNum, page);
```

The callback runs once for each successful OCR page, including an empty OCR
result. It does not run for failed OCR jobs or pages that do not need OCR.
Calls can arrive out of order. Use the source `pageNum`, not the callback order.
Early delivery also works with `numWorkers: 1`.

The page contains merged, filtered text and boxes. It has no `blocks` or
`complexity`, and its `markdown` is empty. Document-wide layout still runs at
the end. Treat these pages as previews and use the final result for complete
output. Changes to a JS preview do not change the final Rust result.
The parser reuses each preview's internal text layout for the final result.
Previews are not memory-bounded streaming; the parser still retains the whole
document for final assembly.

Callbacks run synchronously on the caller thread. Their return values are
ignored; LiteParse does not await them. A synchronous exception rejects
`parse()`. A rejected Promise returned by an async callback does not reject
`parse()`; handle that rejection in the application.
A later parse error can also invalidate earlier previews. The caller must
handle rejection and manage its own OCR worker pool. The callback applies to
`parse()` only, not to `ParseSession.nextBatch()`.

Without a callback, LiteParse retains the existing final merge path and does
not create or serialize preview pages. With a callback, successful pages merge
as they finish, while the failure check still considers all OCR calls together.
One failed page does not reject an otherwise successful OCR run.
Handle parse rejection without depending on an exact error string.

## Building from source

Requires Rust + [`wasm-pack`](https://drager.github.io/wasm-pack/):

```sh
# from packages/wasm
npm run build           # web target (default)
npm run build:bundler   # for webpack/rollup/vite
npm run build:nodejs    # for node.js
```

Output goes to `pkg/`.

## License

Apache-2.0
