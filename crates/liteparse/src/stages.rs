//! The parse pipeline as public stage functions.
//!
//! [`LiteParse::parse`](crate::LiteParse::parse) is a fixed sequence of
//! stages: open → orientation → extract → complexity → OCR render →
//! recognition → OCR merge → content filters → grid projection → block
//! classification → markdown rendering → deskew rotate-back. This module
//! exposes each stage as a function over serializable types so a caller can
//! run the same sequence itself and insert its own inputs between stages —
//! its own OCR engine, a page selection, extra blocks — or put a process
//! boundary between any two.
//!
//! Stages split into two kinds. **pdfium-bound** stages take an open
//! [`Document`] and must run while the [`Library`] that opened it is alive
//! (PDFium is single-threaded behind a process-global lock, so keep these
//! sections short and never hold a `Document` across an `.await`).
//! **Pure** stages take and return plain data and can run anywhere.
//!
//! | Stage | Function | Kind |
//! | --- | --- | --- |
//! | open + orientation | [`open`], [`apply_orientation`] | pdfium |
//! | document facts | [`outline`], [`xfa_packets`], [`document_metadata`] | pdfium |
//! | extract | [`extract`] | pdfium |
//! | complexity | [`page_complexity`], [`layout_complexity`] | pdfium / pure |
//! | OCR | [`render_for_ocr`] → [`recognize`] → [`merge_ocr`] | pdfium / any / pure |
//! | content filters | [`apply_content_filters`] | pure |
//! | projection | [`project`], [`project_with_signals`] | pure |
//! | layout model | [`layout_inputs`] (+ [`attach_layout_renders`] or [`attach_layout_image`]) → [`mark_ocr_layout_inputs`] → [`run_layout_model`] | pdfium / pure / pure |
//! | markdown | [`document_signals`] → [`extract_blocks`] → [`render_page_markdown`] | pure |
//! | deskew rotate-back | [`rotate_back_ocr_deskew`] | pure |
//! | screenshots | [`screenshots`] | pdfium |
//!
//! A caller sequencing these stages itself must finish with
//! [`rotate_back_ocr_deskew`]: after projection, [`layout_complexity`],
//! [`layout_blocks`] and [`render_page_markdown`] (and
//! [`canonicalize_image_refs`] if used), as the last stage before reading
//! boxes. [`merge_ocr`] deskews tilted scans, and without this stage the OCR
//! item, word, block and cell boxes of those pages stay in the upright frame,
//! off the image by the page's tilt.
//!
//! [`Document`] and [`Library`] are the `pdfium` crate's types re-exported
//! verbatim, so that crate's handle API is part of this module's contract.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{CropBox, ImageMode, PageOrientationCorrection};
use crate::error::LiteParseError;
use crate::extract;
use crate::markdown_layout;
use crate::ocr::OcrEngine;
use crate::ocr_merge;
use crate::projection;
use crate::render;
use crate::types::{
    DocumentMetadata, ExtractedImage, OutlineTarget, Page, ParsedPage, PdfInput, Rect, XfaPacket,
};

pub use crate::extract::{ExtractedPages, ExtractionOutputOptions};
pub use crate::layout::{LayoutBlock, LayoutCell};
pub use crate::markdown_layout::{Block, Cell, PositionedBlock, SpanCell, render_blocks};
pub use crate::ocr::{EncodedOcrImage, OcrImage, OcrImageFormat, OcrResult};
pub use crate::ocr_merge::{
    ComplexityReason, LayoutComplexityReason, LayoutComplexityStats, OcrMergeState, OcrRaster,
    OcrRenderOptions, PageComplexityStats, PageOcrOutcome,
};
pub use crate::parser::ScreenshotResult;
/// The PDFium handle types the pdfium-bound stages take. Re-exported so a
/// caller needs no direct dependency on the pdfium crate.
pub use pdfium::{Document, Library};

// ── Open ───────────────────────────────────────────────────────────────

/// Open `input` and apply per-page orientation corrections. The document
/// borrows `input`.
///
/// `/Rotate` rewrites live in the open document only, so every reopen of the
/// same input (extraction, OCR rounds, screenshots) must go through this
/// function with the same `corrections` to see the same page geometry.
pub fn open<'lib>(
    lib: &'lib Library,
    input: &'lib PdfInput,
    password: Option<&str>,
    corrections: &[PageOrientationCorrection],
) -> Result<Document<'lib>, LiteParseError> {
    let document = extract::load_document_from_input(lib, input, password)?;
    apply_orientation(&document, corrections)?;
    Ok(document)
}

/// Counter-rotate the pages named in `corrections` so their content reads
/// upright. [`open`] already does this; call it directly only on a document
/// opened some other way.
pub fn apply_orientation(
    document: &Document,
    corrections: &[PageOrientationCorrection],
) -> Result<(), LiteParseError> {
    extract::apply_page_orientation_corrections(document, corrections)
}

/// Rewrite an AcroForm whose widgets are orphaned from their pages so
/// form-field extraction can see them. Returns the repaired input when a
/// rewrite was needed, `None` when the document is fine as is. The result is
/// what to [`open`] for extraction; provenance facts should still come from
/// the original input.
#[cfg(not(target_arch = "wasm32"))]
pub fn repair_acroform(
    lib: &Library,
    input: &PdfInput,
    password: Option<&str>,
) -> Option<PdfInput> {
    crate::acroform_repair::repair_orphaned_widgets(lib, input, password)
}

// ── Document facts ─────────────────────────────────────────────────────

/// Walk the document outline (bookmarks). Document-level, and several times
/// more expensive than opening the document, so a caller parsing in page
/// batches should do it once.
pub fn outline(document: &Document) -> Vec<OutlineTarget> {
    extract::extract_outline(document)
}

/// Raw XFA packets from the document's `/XFA` array. Empty for a non-XFA
/// document.
pub fn xfa_packets(document: &Document) -> Vec<XfaPacket> {
    document
        .xfa_packets()
        .into_iter()
        .map(|packet| XfaPacket {
            index: packet.index.max(0) as u32,
            name: packet.name,
            content_length: packet
                .content
                .as_ref()
                .map_or(0, |content| content.len() as u32),
            content: packet
                .content
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        })
        .collect()
}

/// Provenance metadata (dates, security, signatures, incremental-save
/// markers, XMP). `input` must be the file the facts describe: pass the
/// original input, not an AcroForm-repaired or format-converted copy.
pub fn document_metadata(input: &PdfInput, document: &Document) -> DocumentMetadata {
    crate::document_metadata::extract(input, document)
}

// ── Extract ────────────────────────────────────────────────────────────

/// What [`extract`] pulls out of the document.
#[derive(Clone, Copy)]
pub struct ExtractRequest<'a> {
    /// 1-based pages to extract; `None` means every page.
    pub target_pages: Option<&'a [u32]>,
    /// Upper bound on extracted pages, applied after `target_pages`.
    pub max_pages: usize,
    /// Resolve link annotations onto the text items they cover.
    pub extract_links: bool,
    /// Last-resort glyph recovery for buggy fonts (see [`crate::GlyphResolver`]).
    pub glyph_resolver: Option<&'a dyn crate::GlyphResolver>,
    /// Which optional outputs to produce (images, word boxes, form fields…).
    pub output: ExtractionOutputOptions,
}

impl Default for ExtractRequest<'_> {
    fn default() -> Self {
        Self {
            target_pages: None,
            max_pages: usize::MAX,
            extract_links: false,
            glyph_resolver: None,
            output: ExtractionOutputOptions::default(),
        }
    }
}

/// Extract text items, graphics, structure nodes and (optionally) images
/// from an open document. This is the only stage that reads *text* content
/// through PDFium; everything downstream works on the returned [`Page`]s.
///
/// With `extract_form_fields`, extraction may flatten some pages' widget
/// annotations into page content to recover their text. That mutates the
/// open document: a later [`screenshots`] call with `render_form_fields` on
/// this same document would paint those widgets twice, and an OCR raster
/// from a reopened document must re-flatten the same pages to match. The
/// returned `flattened_form_widgets` / `flattened_page_numbers` say what
/// happened; [`screenshots_need_pristine_document`] and
/// `LiteParse::ocr_render_options` turn them into the right follow-up. A page
/// turned upright (`Page::auto_upright_turns`) stays turned in the open
/// document too, so its screenshot also needs a fresh one.
pub fn extract(
    document: &Document,
    request: &ExtractRequest<'_>,
) -> Result<ExtractedPages, LiteParseError> {
    extract::extract_pages_and_images(
        document,
        request.target_pages,
        request.max_pages,
        request.extract_links,
        request.glyph_resolver,
        request.output,
    )
}

/// [`extract`] with an image cache shared across calls, for a parse that
/// extracts its pages over several opened documents.
pub(crate) fn extract_with_cache(
    document: &Document,
    request: &ExtractRequest<'_>,
    image_cache: &mut extract::ImageCache,
) -> Result<ExtractedPages, LiteParseError> {
    extract::extract_pages_and_images_with_cache(
        document,
        request.target_pages,
        request.max_pages,
        request.extract_links,
        request.glyph_resolver,
        request.output,
        image_cache,
    )
}

// ── Complexity ─────────────────────────────────────────────────────────

/// Score one extracted page: does it need OCR, and why. Reads page objects
/// (images, filled paths) through PDFium, so it runs against the document
/// the page was extracted from. `layout` is left unset; see
/// [`layout_complexity`] for the post-projection half.
pub fn page_complexity(
    document: &Document,
    page: &Page,
) -> Result<PageComplexityStats, LiteParseError> {
    let page_obj = document.page((page.page_number - 1) as i32)?;
    ocr_merge::calculate_page_complexity(page, &page_obj)
}

/// Layout-difficulty signals (columns, tables, dense graphics) for a
/// projected page. Pure; fills `PageComplexityStats::layout`.
pub fn layout_complexity(page: &ParsedPage) -> LayoutComplexityStats {
    ocr_merge::calculate_layout_complexity(page)
}

// ── OCR ────────────────────────────────────────────────────────────────

/// Rasterize the pages in `pages[start..]` that need OCR (or that
/// `options.selection` names), stopping after `options.max_rasters`. Returns
/// the rasters and the index to resume from, so a long document runs in
/// bounded rounds. `options.page_images` supplies full-page images that bypass
/// rendering for those pages; missing entries render normally. OCR selection,
/// native-text masking and pixel-to-page scaling still apply. Drop the
/// [`Document`] before awaiting recognition.
pub fn render_for_ocr(
    document: &Document,
    pages: &[Page],
    start: usize,
    options: &OcrRenderOptions,
) -> Result<(Vec<OcrRaster>, usize), LiteParseError> {
    ocr_merge::render_pages_for_ocr(document, pages, start, options)
}

/// Run an [`OcrEngine`] over rasters, at most `num_workers` at a time. Pure
/// recognition; failures are per-outcome, not errors.
/// Results are returned in input order on every target. A caller with its own
/// OCR service can skip this and build [`PageOcrOutcome`]s directly from
/// the [`OcrRaster`] facts and its engine's word boxes (raster pixel space).
pub async fn recognize(
    rasters: Vec<OcrRaster>,
    engine: Arc<dyn OcrEngine>,
    language: &str,
    num_workers: usize,
) -> Vec<PageOcrOutcome> {
    ocr_merge::recognize_rasters(rasters, engine, language, num_workers).await
}

/// In-flight OCR recognitions for a sliding render window.
///
/// [`recognize`] waits for every raster in the batch it was given.
/// [`LiteParse::parse`](crate::LiteParse::parse) instead keeps at most
/// `num_workers` recognitions running and renders the next page as soon as
/// one finishes, so a slow page does not idle the other workers. Raster
/// memory stays bounded by `num_workers` when each round is rendered with
/// [`OcrWindow::render_next`], which renders no more pages than there are
/// free slots.
///
/// Native recognition runs on Tokio blocking threads.
/// On WASM, recognition futures can await JavaScript promises.
pub struct OcrWindow {
    inner: ocr_merge::OcrTaskPool,
}

impl OcrWindow {
    /// Start a window that will run at most `num_workers` recognitions at once.
    pub fn new(engine: Arc<dyn OcrEngine>, language: &str, num_workers: usize) -> Self {
        Self {
            inner: ocr_merge::OcrTaskPool::new(engine, language, num_workers),
        }
    }

    /// Ask the engine to read large pages of dense small text in overlapping tiles
    /// (`LiteParseConfig::ocr_tiling`). Off by default.
    pub fn with_tiling(self, on: bool) -> Self {
        Self {
            inner: self.inner.with_tiling(on),
        }
    }

    /// How many more rasters can be submitted without waiting.
    pub fn available_capacity(&self) -> usize {
        self.inner.available_capacity()
    }

    /// [`render_for_ocr`] capped at [`available_capacity`](Self::available_capacity)
    /// (`options.max_rasters` is ignored). Renders nothing, and returns
    /// `start` unchanged, when the window is full.
    pub fn render_next(
        &self,
        document: &Document,
        pages: &[Page],
        start: usize,
        options: &OcrRenderOptions,
    ) -> Result<(Vec<OcrRaster>, usize), LiteParseError> {
        // One page per round: recognition of each page starts as soon as it is rendered
        // instead of after the whole round (the document is reopened per round, which is
        // cheap next to rendering a page).
        match self.available_capacity() {
            0 => Ok((Vec::new(), start)),
            _ => ocr_merge::render_pages_for_ocr_capped(document, pages, start, options, 1),
        }
    }

    /// Record recognitions that have already finished, without waiting.
    pub fn complete_ready(&mut self) {
        self.inner.complete_ready()
    }

    /// Wait until one in-flight recognition finishes and record it. Returns
    /// `false` without waiting when nothing is in flight.
    pub async fn complete_one(&mut self) -> bool {
        self.inner.complete_one().await
    }

    /// Remove completed outcomes in submission order. Later calls to `finish`
    /// return only outcomes that have not been removed.
    pub fn take_completed(&mut self) -> Vec<PageOcrOutcome> {
        self.inner.take_completed()
    }

    /// Start recognition for one raster, first waiting for a free slot if the
    /// window is full.
    pub async fn submit(&mut self, raster: OcrRaster) {
        self.inner.submit(raster).await
    }

    /// Wait for the remaining recognitions and return every outcome, in
    /// submission order.
    pub async fn finish(self) -> Vec<PageOcrOutcome> {
        self.inner.finish().await
    }

    /// [`finish`](Self::finish), then [`merge_ocr`] the outcomes into `pages`.
    pub async fn finish_and_merge(
        self,
        pages: &mut [Page],
        ocr_failure_fatal: bool,
        emit_word_boxes: bool,
    ) -> Result<(), LiteParseError> {
        let outcomes = self.finish().await;
        merge_ocr(pages, outcomes, ocr_failure_fatal, emit_word_boxes)
    }
}

/// Merge recognition outcomes into `pages` in place: drop unusable native
/// text, filter engine artifacts, append the surviving results as `OCR`
/// text items in viewport points. Errors only when every outcome failed and
/// one of the failed pages had no usable native text (`ocr_failure_fatal`).
/// Use [`OcrMergeState`] for incremental merging with one final failure check.
///
/// Pass `LiteParseConfig::effective_emit_word_boxes` for `emit_word_boxes`:
/// each engine result is one word, so this is the only place the OCR path can
/// attach a word box, and it has to agree with what extraction used or a run
/// ends up with word boxes on native text only. See
/// [`ExtractionOutputOptions::emit_word_boxes`](crate::extract::ExtractionOutputOptions).
pub fn merge_ocr(
    pages: &mut [Page],
    outcomes: Vec<PageOcrOutcome>,
    ocr_failure_fatal: bool,
    emit_word_boxes: bool,
) -> Result<(), LiteParseError> {
    ocr_merge::merge_ocr_results(pages, outcomes, ocr_failure_fatal, emit_word_boxes)
}

// ── Content filters ────────────────────────────────────────────────────

/// Caller-requested item filters applied between OCR merge and projection.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContentFilters<'a> {
    /// Keep only items lying entirely inside the surviving page region.
    pub crop_box: Option<&'a CropBox>,
    /// Drop skewed text (watermarks, rotated stamps).
    pub skip_diagonal_text: bool,
}

/// Apply [`ContentFilters`] to `pages` in place. Runs after [`merge_ocr`] so
/// OCR text is filtered too, and before [`project`] so removed items never
/// reach the output. No-op when no filter is requested.
pub fn apply_content_filters(pages: &mut [Page], filters: &ContentFilters<'_>) {
    extract::apply_content_filters(pages, filters.crop_box, filters.skip_diagonal_text);
}

// ── Projection ─────────────────────────────────────────────────────────

/// Grid projection: turn each page's items into plain text with spatial
/// layout, plus the per-line structure the markdown stages read. Pure and
/// per page, so it can run over any page subset.
pub fn project(pages: Vec<Page>) -> Vec<ParsedPage> {
    projection::project_pages_to_grid(pages)
}

/// [`project`] for markdown output: emphasis runs within a line stay separate items.
pub fn project_for_markdown(pages: Vec<Page>) -> Vec<ParsedPage> {
    projection::project_pages_for_markdown(pages)
}

// ── Layout model ───────────────────────────────────────────────────────

/// One projected page's per-item signals, from [`project_with_signals`].
pub use crate::projection::ProjSignals as ProjectionSignals;
/// What [`run_layout_model`] needs from one open page: its text units, ruling
/// lines and render. Built by [`layout_inputs`] while the document is open.
pub use crate::table_model::PageInput as LayoutInput;
/// LayoutNet: the learned table and block-class model shipped in the
/// OCRia-nano package (`tablenet.bin` / `tablenet.onnx`). It reads the page's
/// text units, so it runs with any OCR engine, or none.
pub use crate::table_model::net::TableNet as LayoutModel;

/// Load LayoutNet weights, cached per path. A `.bin` runs on the built-in Rust
/// kernels; a `.onnx` needs ONNX Runtime (the `ocria-nano` feature) and
/// otherwise falls back to the `.bin` beside it. `None` when neither loads
/// (without poisoning later calls with a valid path).
pub fn load_layout_model(path: &std::path::Path) -> Option<&'static LayoutModel> {
    crate::table_model::load(path)
}

/// The layout model's inputs for `pages`, as `(page_number, input)` in page
/// order. A page with no usable text layer gets an OCR input, whose units
/// come from its projected OCR items at [`run_layout_model`].
///
/// Build these from the document [`extract`] ran on: PDFium reports slightly
/// different character boxes for a page extraction has not touched.
/// `render: false` leaves out the page render (ruling lines and the image
/// branch) for [`attach_layout_renders`] to add later, from any document
/// opened the same way, so the render can overlap OCR.
pub fn layout_inputs(
    document: &Document,
    pages: &[Page],
    model: &LayoutModel,
    render: bool,
) -> Vec<(usize, LayoutInput)> {
    pages
        .iter()
        .filter_map(|p| {
            let page = document.page(p.page_number as i32 - 1).ok()?;
            crate::table_model::page_input(&page, render, render && model.has_img())
                .map(|input| (p.page_number, input))
        })
        .collect()
}

/// Add the page render to inputs [`layout_inputs`] built with `render: false`.
pub fn attach_layout_renders(
    document: &Document,
    inputs: &mut [(usize, LayoutInput)],
    model: &LayoutModel,
) {
    for (page_number, input) in inputs {
        if let Ok(page) = document.page(*page_number as i32 - 1) {
            input.attach_render(&page, true, model.has_img());
        }
    }
}

/// A page image the caller already rendered (a page screenshot), for
/// [`attach_layout_image`]: `rgb` is row-major, 3 bytes per pixel, `width` x
/// `height`, at `dpi` pixels per inch (72 points).
#[derive(Clone, Debug)]
pub struct LayoutImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    pub dpi: f32,
}

/// Give an input [`layout_inputs`] built with `render: false` its ruling lines
/// and image branch from `image` instead of a PDFium render, so a caller that
/// already rendered the page does not render it twice. The image must show the
/// whole page in the frame the document was opened in (after `/Rotate` and
/// orientation corrections). The model was trained on renders at 150 dpi, so
/// an image near that resolution reads closest. `false` when `image`'s pixel
/// buffer does not match its size.
pub fn attach_layout_image(
    input: &mut LayoutInput,
    image: &LayoutImage,
    model: &LayoutModel,
) -> bool {
    let raw = crate::table_model::features::RawRaster::from_rgb(
        image.width as usize,
        image.height as usize,
        &image.rgb,
        image.dpi,
    );
    match raw {
        Some(raw) => {
            input.attach_image(raw, true, model.has_img());
            true
        }
        None => false,
    }
}

/// Turn the inputs of pages whose text is now mostly OCR (80% of characters
/// or more) into OCR inputs. Run it after [`merge_ocr`] and
/// [`apply_content_filters`]: an invisible old OCR layer or a garbled layer
/// that fresh OCR replaced would otherwise feed the model the discarded text.
pub fn mark_ocr_layout_inputs(pages: &[Page], inputs: &mut [(usize, LayoutInput)]) {
    for (page_number, input) in inputs.iter_mut() {
        if input.ocr {
            continue;
        }
        let Some(page) = pages.iter().find(|p| p.page_number == *page_number) else {
            continue;
        };
        let (mut ocr, mut all) = (0usize, 0usize);
        for item in &page.text_items {
            let n = item.text.chars().filter(|c| !c.is_whitespace()).count();
            all += n;
            if item.confidence.is_some() {
                ocr += n;
            }
        }
        if all > 0 && ocr * 5 >= all * 4 {
            input.ocr = true;
            input.units.clear();
        }
    }
}

/// [`project`] (or [`project_for_markdown`] with `for_markdown`) that also
/// returns each page's projection signals by page number, for
/// [`run_layout_model`].
pub fn project_with_signals(
    pages: Vec<Page>,
    for_markdown: bool,
) -> (Vec<ParsedPage>, HashMap<usize, ProjectionSignals>) {
    // signals collect in a thread-local map: drop anything a dump left behind
    projection::take_signals();
    projection::collect_signals(true);
    let parsed = if for_markdown {
        project_for_markdown(pages)
    } else {
        project(pages)
    };
    projection::collect_signals(false);
    (parsed, projection::take_signals())
}

/// Run the layout model on each page that has an input, on up to
/// `num_workers` threads. It sets the page's `model_tables`, `model_classes`
/// and `model_blocks`, and splits projected lines that run across two of the
/// model's blocks. [`extract_blocks`] and [`layout_blocks`] read those fields.
///
/// The `model_*` fields are not serialized, so this stage and the block
/// stages after it must run in one process.
pub fn run_layout_model(
    model: &LayoutModel,
    pages: &mut [ParsedPage],
    inputs: &[(usize, LayoutInput)],
    signals: &HashMap<usize, ProjectionSignals>,
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] num_workers: usize,
) {
    let opt = crate::table_model::decode::DecodeOptions::default();
    // a separate block-class model beside the table model (a two-model setup): none ships
    let run = |(page_number, input): &(usize, LayoutInput)| {
        crate::table_model::run_page(model, None, input, signals.get(page_number), &opt)
    };
    // pages are independent here (pure compute on built inputs): run them on up to
    // num_workers threads, then assign in page order
    #[cfg(not(target_arch = "wasm32"))]
    let models: Vec<crate::table_model::PageModel> = {
        let workers = num_workers.max(1).min(inputs.len().max(1));
        if workers <= 1 {
            inputs.iter().map(run).collect()
        } else {
            let chunk = inputs.len().div_ceil(workers);
            std::thread::scope(|sc| {
                let hs: Vec<_> = inputs
                    .chunks(chunk)
                    .map(|part| sc.spawn(move || part.iter().map(run).collect::<Vec<_>>()))
                    .collect();
                hs.into_iter()
                    .flat_map(|h| h.join().expect("table model thread"))
                    .collect()
            })
        }
    };
    #[cfg(target_arch = "wasm32")]
    let models: Vec<crate::table_model::PageModel> = inputs.iter().map(run).collect();
    for ((page_number, _), pm) in inputs.iter().zip(models) {
        if let Some(pp) = pages.iter_mut().find(|p| p.page_number == *page_number) {
            pp.model_tables = pm.tables;
            pp.model_classes = pm.classes;
            pp.model_blocks = pm.blocks;
            // split lines the projection ran across two of the model's blocks (narrow gutters)
            crate::resegment::resegment_by_model_blocks(pp);
            // reorder blocks when the model ships a reading-order head (no-op otherwise)
            crate::resegment::reorder_by_model_order(pp);
        }
    }
}

// ── Markdown ───────────────────────────────────────────────────────────

/// Whole-document signals the block classifier needs: computed once over
/// every page, then applied per page by [`extract_blocks`]. Heading levels
/// are ranked against the document's body font size, and running
/// headers/footers are the lines that repeat across pages — neither is
/// knowable from one page alone. A caller that classifies pages in batches
/// must compute this over the whole document first, or heading levels drift
/// between batches.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentSignals {
    /// Dominant body font size in points; `0.0` when no page has sized lines.
    pub body_size: f32,
    /// `(font_size, heading_level)` pairs, largest size first, levels 1..=6.
    pub heading_map: Vec<(f32, u8)>,
    /// Normalized texts of running headers/footers to suppress. Empty when
    /// `keep_headers_footers` was set or the document is too short to tell.
    pub header_footer: HashSet<String>,
}

/// Compute [`DocumentSignals`] over every page of the document.
pub fn document_signals(pages: &[ParsedPage], keep_headers_footers: bool) -> DocumentSignals {
    if pages.is_empty() {
        return DocumentSignals::default();
    }
    let body_size = markdown_layout::compute_body_size(pages);
    let heading_map = markdown_layout::build_heading_map(pages, body_size);
    let header_footer = if keep_headers_footers {
        HashSet::new()
    } else {
        markdown_layout::compute_header_footer_set(pages)
    };
    DocumentSignals {
        body_size,
        heading_map,
        header_footer,
    }
}

/// Per-document inputs to [`extract_blocks`] other than the signals.
#[derive(Clone, Copy)]
pub struct BlockOptions<'a> {
    /// Document outline; entries for the page act as a high-priority heading
    /// source on untagged PDFs.
    pub outline: &'a [OutlineTarget],
    /// Whether and how figures appear in the block list.
    pub image_mode: ImageMode,
    /// Disable running-chrome suppression (the cross-page set in the signals, the
    /// single-page detector and the layout model's page header / footer blocks).
    pub keep_headers_footers: bool,
}

/// Classify one projected page into its final block sequence: headings,
/// paragraphs, lists, code, tables, rules, figures — after chrome
/// suppression, rule dedup and soft-hyphen splicing. This is exactly the
/// decomposition [`render_page_markdown`] renders and
/// `ParsedPage::blocks` reports.
///
/// Table detection splits merged cells on `TextItem.words`, so extract with
/// `LiteParseConfig::effective_emit_word_boxes` to get the blocks `parse()`
/// reports.
///
/// Returns `None` for a page with no projected lines (blank, or fully OCR
/// without font metadata): there is no structure to report, and rendering
/// falls back to the projection text.
pub fn extract_blocks(
    page: &ParsedPage,
    signals: &DocumentSignals,
    options: &BlockOptions<'_>,
) -> Option<Vec<PositionedBlock>> {
    // A page without text can still place images, and they are its only content.
    if page.projected_lines.is_empty()
        && (matches!(options.image_mode, ImageMode::Off)
            || crate::markdown_layout::placed_image_refs(page)
                .next()
                .is_none())
    {
        return None;
    }

    // Filter outline entries to this page so the classifier's y/title match
    // is a O(entries_on_page) scan per line, not O(whole doc).
    let target_index = (page.page_number as i32).saturating_sub(1);
    let page_outline: Vec<OutlineTarget> = options
        .outline
        .iter()
        .filter(|e| e.page_index == target_index)
        .cloned()
        .collect();
    let mut chrome_indices = if options.keep_headers_footers {
        HashSet::new()
    } else {
        // Running chrome on this page alone: the single-page heuristics plus the layout model's
        // page header / footer blocks (the cross-page repetition set cannot see one-page documents).
        let mut c = markdown_layout::detect_single_page_chrome(page, signals.body_size);
        c.extend(markdown_layout::model_furniture_lines(page));
        c
    };
    chrome_indices.extend(markdown_layout::detect_margin_line_numbers(
        page,
        signals.body_size,
    ));
    let mut blocks = markdown_layout::classify_page_with_filters(
        page,
        &signals.heading_map,
        &signals.header_footer,
        &page_outline,
        options.image_mode,
        &chrome_indices,
    );
    // A page whose only surviving blocks are horizontal rules (all its text
    // was stripped as chrome) should render empty, not as a stack of bare
    // `---` separators.
    let has_content = blocks
        .iter()
        .any(|b| !matches!(b.block, Block::HorizontalRule | Block::Figure { .. }));
    if !has_content {
        blocks.retain(|b| !matches!(b.block, Block::HorizontalRule));
    }
    dedupe_rules(&mut blocks);
    let blocks = markdown_layout::split_repeated_header_tables(blocks);
    let blocks = markdown_layout::merge_spanned_tables(blocks, &page.text_items);
    let blocks = markdown_layout::unwrap_numbered_list_tables(blocks);
    let blocks = markdown_layout::rejoin_paragraphs_around_figures(blocks);
    Some(markdown_layout::splice_soft_hyphens(blocks))
}

/// Render one page's markdown from its blocks. A page that classified to
/// `None` renders its projection text as plain lines so nothing is silently
/// dropped; a blank page renders empty.
pub fn render_page_markdown(page: &ParsedPage, blocks: Option<&[PositionedBlock]>) -> String {
    match blocks {
        Some(blocks) => resolve_soft_hyphens(&render_blocks(blocks)),
        None => {
            let mut out = String::new();
            markdown_layout::render_plain_lines(page.text.lines(), &mut out);
            out
        }
    }
}

/// SOFT HYPHENs (U+00AD) the PDF carries as text: one that ended a line, joined back to a
/// lowercase continuation, is a broken word (`психологи\u{AD} ческая` → `психологическая`); one
/// before any other break printed as a hyphen; and one inside a word is an invisible hint.
fn resolve_soft_hyphens(md: &str) -> String {
    if !md.contains('\u{00AD}') {
        return md.to_string();
    }
    let chars: Vec<char> = md.chars().collect();
    let mut out = String::with_capacity(md.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\u{00AD}' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && matches!(chars[j], ' ' | '\t') {
            j += 1;
        }
        let after_letter = i > 0 && chars[i - 1].is_alphabetic();
        if j > i + 1 && after_letter && chars.get(j).is_some_and(|c| c.is_lowercase()) {
            i = j;
        } else if j > i + 1 || chars.get(j) == Some(&'\n') {
            out.push('-');
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

/// The public, flat view of a page's blocks (`ParsedPage::blocks`), with
/// block boxes mapped back from the projected frame into viewport space.
/// On a page [`run_layout_model`] gave blocks, the model's text blocks replace
/// the heuristic ones; heuristic table and figure blocks stay.
pub fn layout_blocks(page: &ParsedPage, blocks: &[PositionedBlock]) -> Vec<LayoutBlock> {
    let heuristic = crate::layout::blocks_for_page(page, blocks);
    let mut out = if page.model_blocks.is_empty() {
        heuristic
    } else {
        let mut blocks = crate::layout::with_model_blocks(page, heuristic);
        crate::layout::link_captions(&mut blocks);
        blocks
    };
    // The blocks read the same words as the markdown: a model block's text and a wrapped
    // table cell keep a line-end hyphen as a SOFT HYPHEN plus a space (`meth\u{AD} ods`),
    // which the markdown resolves when it is rendered.
    for block in &mut out {
        if let Some(text) = block.text.as_mut() {
            *text = resolve_soft_hyphens(text);
        }
        for row in block
            .header
            .iter_mut()
            .chain(block.rows.iter_mut().flatten())
        {
            for cell in row {
                cell.text = resolve_soft_hyphens(&cell.text);
            }
        }
    }
    out
}

/// Point duplicate-image figure references at the canonical image's file
/// name, in every page's markdown and in `full_text`. Only the canonical
/// image is written to disk, so a `![](img_p2_1.jpg)` for a duplicate
/// placement would otherwise reference a file that does not exist.
pub fn canonicalize_image_refs(
    pages: &mut [ParsedPage],
    full_text: &mut String,
    images: &[ExtractedImage],
) {
    let by_id: HashMap<&str, &ExtractedImage> = images
        .iter()
        .map(|image| (image.id.as_str(), image))
        .collect();
    let renames: Vec<(String, String)> = images
        .iter()
        .filter_map(|image| {
            let canonical = by_id.get(image.duplicate_of.as_ref()?.as_str())?;
            Some((
                format!("![](img_{}.{})", image.id, image.format),
                format!("![]({})", canonical.name),
            ))
        })
        .collect();
    if renames.is_empty() {
        return;
    }

    for markdown in pages
        .iter_mut()
        .map(|page| &mut page.markdown)
        .chain(std::iter::once(full_text))
    {
        for (from, to) in &renames {
            if markdown.contains(from.as_str()) {
                *markdown = markdown.replace(from.as_str(), to);
            }
        }
    }
}

/// Collapse cosmetic horizontal-rule noise on a single page's block stream:
/// drop leading/trailing rules (which would otherwise abut the `-----` page
/// separator) and collapse runs of consecutive rules to one. Rules come from
/// two sources — vector-graphics detection and decorative divider text — and
/// doubling up reads as sloppy output to a human, while carrying no extra
/// structure for an LLM.
fn dedupe_rules(blocks: &mut Vec<PositionedBlock>) {
    use Block::HorizontalRule;
    while matches!(blocks.first().map(|b| &b.block), Some(HorizontalRule)) {
        blocks.remove(0);
    }
    while matches!(blocks.last().map(|b| &b.block), Some(HorizontalRule)) {
        blocks.pop();
    }
    blocks.dedup_by(|a, b| {
        let both_rules = matches!((&a.block, &b.block), (HorizontalRule, HorizontalRule));
        if both_rules {
            // The survivor stands for the run, so it keeps the dropped
            // rule's source items (a text divider folded into a stroke).
            b.text_item_indices.append(&mut a.text_item_indices);
        }
        both_rules
    });
}

// ── Deskew rotate-back ─────────────────────────────────────────────────

/// Move the boxes of every deskewed page back onto the page image. Pure and
/// per page.
///
/// On a skewed scan [`merge_ocr`] rotates the OCR items upright about the
/// page centre (`Page::ocr_deskew`) so lines group into rows. Projection,
/// block classification and markdown all run on those upright items, and
/// [`project`] carries the angle onto [`ParsedPage::ocr_deskew`]. This stage
/// undoes the rotation on the output geometry: each OCR item box and every
/// layout block and table-cell box becomes the axis-aligned bound of itself
/// rotated back about the page centre. A word box, which the merge moved by
/// its centre at its measured size, moves its centre back and keeps its size,
/// so it comes back as the rect the OCR engine measured. Native items were
/// never rotated and stay put. Text and markdown do not change.
///
/// Run it last, after [`layout_blocks`] (whose boxes it moves) and after
/// [`layout_complexity`] (which measures the upright frame). It clears
/// `ocr_deskew` on each page it moves, so a second call is a no-op. Pages
/// without a deskew are untouched.
pub fn rotate_back_ocr_deskew(pages: &mut [ParsedPage]) {
    for page in pages {
        if page.auto_upright_turns != 0 {
            let turns = std::mem::take(&mut page.auto_upright_turns);
            rotate_back_auto_upright(page, turns);
        }
        if let Some(deg) = page.ocr_deskew.take() {
            rotate_back_page(page, deg);
        }
    }
}

/// Inverse-rotate a page that was automatically turned `turns` CW quarter-turns
/// (1 = 90° CW, 2 = 180°, 3 = 270° CW) to extract/layout upright, mapping
/// output boxes back onto the original page coordinate frame.
fn rotate_back_auto_upright(page: &mut ParsedPage, turns: u8) {
    let (wu, hu) = (page.page_width, page.page_height);
    let back = |x: f32, y: f32, w: f32, h: f32| turned_back(turns, (wu, hu), (x, y, w, h));
    let rect = |r: &mut Rect| {
        (r.x, r.y, r.width, r.height) = back(r.x, r.y, r.width, r.height);
    };
    // Layout finds the figures; the rest of `vector_graphics` never left the displayed page.
    page.figures.iter_mut().for_each(rect);
    if let Some(vectors) = &mut page.vector_graphics {
        vectors.figures.iter_mut().for_each(rect);
    }
    for item in &mut page.text_items {
        (item.x, item.y, item.width, item.height) = back(item.x, item.y, item.width, item.height);
        for w in &mut item.words {
            (w.x, w.y, w.width, w.height) = back(w.x, w.y, w.width, w.height);
        }
    }
    for block in page.blocks.iter_mut().flatten() {
        if let Some(r) = block.bbox.as_mut() {
            rect(r);
        }
        for cell in block
            .header
            .iter_mut()
            .flatten()
            .chain(block.rows.iter_mut().flatten().flatten())
        {
            if let Some(r) = cell.bbox.as_mut() {
                rect(r);
            }
        }
    }
    if turns == 1 || turns == 3 {
        (page.page_width, page.page_height) = (hu, wu);
    }
}

/// Where the box `(x, y, w, h)` of a page that measures `(wu, hu)` after
/// `turns` CW quarter-turns lies on the page as it was before them.
pub(crate) fn turned_back(
    turns: u8,
    (wu, hu): (f32, f32),
    (x, y, w, h): (f32, f32, f32, f32),
) -> (f32, f32, f32, f32) {
    match turns {
        1 => (y, wu - (x + w), h, w),
        2 => (wu - (x + w), hu - (y + h), w, h),
        3 => (hu - (y + h), x, h, w),
        _ => (x, y, w, h),
    }
}

fn rotate_back_page(page: &mut ParsedPage, deg: f32) {
    let (cx, cy) = (page.page_width / 2.0, page.page_height / 2.0);
    let back = |x: f32, y: f32, w: f32, h: f32| -> (f32, f32, f32, f32) {
        let pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
            .map(|(px, py)| ocr_merge::rotate_about(px, py, cx, cy, deg));
        let x0 = pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let x1 = pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
        let y0 = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let y1 = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        (x0, y0, x1 - x0, y1 - y0)
    };
    let rect = |r: &mut Rect| {
        (r.x, r.y, r.width, r.height) = back(r.x, r.y, r.width, r.height);
    };
    for item in page
        .text_items
        .iter_mut()
        .filter(|i| i.confidence.is_some())
    {
        (item.x, item.y, item.width, item.height) = back(item.x, item.y, item.width, item.height);
        for w in &mut item.words {
            let (mx, my) =
                ocr_merge::rotate_about(w.x + w.width / 2.0, w.y + w.height / 2.0, cx, cy, deg);
            (w.x, w.y) = (mx - w.width / 2.0, my - w.height / 2.0);
        }
    }
    for block in page.blocks.iter_mut().flatten() {
        if let Some(r) = block.bbox.as_mut() {
            rect(r);
        }
        for cell in block
            .header
            .iter_mut()
            .flatten()
            .chain(block.rows.iter_mut().flatten().flatten())
        {
            if let Some(r) = cell.bbox.as_mut() {
                rect(r);
            }
        }
    }
}

// ── Screenshots ────────────────────────────────────────────────────────

/// How [`screenshots`] renders pages.
#[derive(Debug, Clone, Copy)]
pub struct ScreenshotOptions {
    pub dpi: f32,
    /// Detect solid rectangles/lines in the raster (`ScreenshotResult::rects`).
    pub detect_rects: bool,
    /// Paint form-field appearances (runs document actions).
    pub render_form_fields: bool,
    /// Skip pages that fail to render instead of failing the call.
    pub continue_on_page_error: bool,
}

/// Whether [`screenshots`] must run on a freshly opened document rather
/// than the one [`extract`] ran on. True when extraction turned a page
/// upright, since the screenshot shows the page as displayed, like every box
/// in the output. Also true when extraction flattened widget
/// annotations into page content *and* the screenshots will paint form
/// fields through the form environment: on the mutated document the widgets
/// would be drawn twice. Plain screenshots are unaffected, since flattening
/// promotes the same appearance streams the renderer would paint.
pub fn screenshots_need_pristine_document(
    extracted: &ExtractedPages,
    options: &ScreenshotOptions,
) -> bool {
    (extracted.flattened_form_widgets && options.render_form_fields)
        || extracted.pages.iter().any(|p| p.auto_upright_turns != 0)
}

/// Render pages to PNG. `page_numbers` is 1-based; `None` renders every
/// page.
pub fn screenshots(
    document: &Document,
    page_numbers: Option<&[u32]>,
    options: &ScreenshotOptions,
) -> Result<Vec<ScreenshotResult>, LiteParseError> {
    Ok(render::render_document_pages(
        document,
        page_numbers,
        options.dpi,
        options.detect_rects,
        options.render_form_fields,
        options.continue_on_page_error,
    )?
    .into_iter()
    .map(|page| ScreenshotResult {
        page_num: page.page_num,
        width: page.width,
        height: page.height,
        image_bytes: page.png_bytes,
        is_solid_fill: page.is_solid_fill,
        rects: page.rects,
    })
    .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Anchor, ProjectedLine, Rect, TextItem};

    fn line(text: &str, x: f32, y: f32, h: f32, size: f32) -> ProjectedLine {
        ProjectedLine {
            text: text.into(),
            rtl: crate::bidi::is_rtl_text(text),
            bbox: Rect {
                x,
                y,
                width: text.chars().count() as f32 * (size * 0.5),
                height: h,
            },
            anchor: Anchor::Left,
            indent_x: x,
            dominant_font_size: size,
            font_size_is_estimated: false,
            heading_font_size: None,
            dominant_font_name: Some("Arial".into()),
            all_bold: false,
            all_italic: false,
            all_mono: false,
            all_strike: false,
            spans: vec![TextItem::default()],
            span_item_indices: vec![0],
            region_path: Vec::new(),
            mcid: None,
            in_figure: false,
        }
    }

    fn page_with(n: usize, lines: Vec<ProjectedLine>) -> ParsedPage {
        ParsedPage {
            page_number: n,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text: "fallback".into(),
            markdown: String::new(),
            text_items: vec![],
            projected_lines: lines,
            regions: crate::types::Region::default(),
            graphics: vec![],
            vector_graphics: None,
            figures: vec![],
            projected_item_frames: vec![],
            model_tables: Vec::new(),
            model_classes: Vec::new(),
            model_blocks: Vec::new(),
            struct_nodes: vec![],
            image_refs: vec![],
            complexity: None,
            annotations: None,
            form_fields: None,
            structure_tree: None,
            blocks: None,
            ocr_deskew: None,
            auto_upright_turns: 0,
        }
    }

    /// The markdown stages composed as `parse()` composes them, one string
    /// per page.
    fn render_pages(pages: &[ParsedPage]) -> Vec<String> {
        let signals = document_signals(pages, false);
        let options = BlockOptions {
            outline: &[],
            image_mode: ImageMode::Placeholder,
            keep_headers_footers: false,
        };
        pages
            .iter()
            .map(|page| {
                let blocks = extract_blocks(page, &signals, &options);
                render_page_markdown(page, blocks.as_deref())
            })
            .collect()
    }

    fn render_document(pages: &[ParsedPage]) -> String {
        render_pages(pages).join("\n\n-----\n\n")
    }

    #[test]
    fn empty_document_renders_empty() {
        assert_eq!(render_document(&[]), "");
    }

    /// Markdown of a one-page scan: three horizontal body lines, then the OCR
    /// items `row` as `(text, x, y, rotation)`. A sideways item's box stands
    /// upright: 10pt wide and 5pt tall per character.
    fn ocr_markdown(row: &[(&str, f32, f32, f32)]) -> String {
        let body = [
            "Register of changes for the period ending May",
            "Prepared by the records office for its review",
            "All amounts are in dollars before any tax is due",
        ];
        let text_items = body
            .iter()
            .zip([100.0, 120.0, 140.0])
            .map(|(&text, y)| (text, 50.0, y, 0.0))
            .chain(row.iter().copied())
            .map(|(text, x, y, rotation)| {
                let length = text.chars().count() as f32 * 5.0;
                let (width, height) = if rotation == 0.0 {
                    (length, 10.0)
                } else {
                    (10.0, length)
                };
                TextItem {
                    text: text.into(),
                    x,
                    y,
                    width,
                    height,
                    rotation,
                    font_size: Some(10.0),
                    font_name: Some("OCR".into()),
                    confidence: Some(0.9),
                    ..Default::default()
                }
            })
            .collect();
        let page = crate::types::Page {
            page_number: 1,
            ocr_deskew: None,
            auto_upright_turns: 0,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text_items,
            graphics: vec![],
            vector_graphics: None,
            struct_nodes: vec![],
            image_refs: vec![],
            annotations: None,
            form_fields: None,
            structure_tree: None,
        };
        render_document(&project_for_markdown(vec![page]))
    }

    #[test]
    fn a_row_with_one_sideways_glyph_stays_in_the_markdown() {
        // OCR can read a row's index digit as one glyph at 90°. The glyph sits just
        // under the line above, so projection keeps it on its row. The row is still
        // horizontal text: markdown keeps it and leaves the glyph out.
        let md = ocr_markdown(&[
            ("L", 50.0, 155.0, 90.0),
            ("Current", 80.0, 155.0, 0.0),
            ("A-001", 150.0, 155.0, 0.0),
            ("Smith", 230.0, 155.0, 0.0),
        ]);
        assert!(md.contains("Current A-001 Smith"), "{md}");
        assert!(!md.contains('L'), "{md}");
    }

    #[test]
    fn a_line_made_mostly_of_sideways_text_is_skipped() {
        // A margin stamp read at 90° with one fragment read upright is still margin
        // furniture: the whole line stays out of the markdown.
        let md = ocr_markdown(&[
            ("arXiv:2401.00001v1", 50.0, 360.0, 90.0),
            ("Q7", 52.0, 400.0, 0.0),
        ]);
        assert!(!md.contains("arXiv"), "{md}");
        assert!(!md.contains("Q7"), "{md}");
    }

    #[test]
    fn dedupe_rules_drops_edges_and_collapses_runs() {
        use Block::{HorizontalRule, Paragraph};
        let p = |t: &str| Paragraph {
            text: t.into(),
            bold: false,
            italic: false,
        };
        let mut blocks: Vec<PositionedBlock> = [
            HorizontalRule,
            p("a"),
            HorizontalRule,
            HorizontalRule,
            p("b"),
            HorizontalRule,
        ]
        .into_iter()
        .map(PositionedBlock::unlocated)
        .collect();
        blocks[3].text_item_indices = vec![4, 7];
        dedupe_rules(&mut blocks);
        let kinds: Vec<bool> = blocks
            .iter()
            .map(|b| matches!(b.block, Block::HorizontalRule))
            .collect();
        // Leading + trailing rules gone; the doubled interior run collapsed to one.
        assert_eq!(kinds, vec![false, true, false]);
        // The survivor keeps the dropped rule's items.
        assert_eq!(blocks[1].text_item_indices, vec![4, 7]);
    }

    #[test]
    fn stages_link_blocks_back_to_text_items() {
        let mut text_items = Vec::new();
        for (i, (text, y, h)) in [
            ("Heading For The Page", 50.0, 18.0),
            ("First line of body prose here.", 80.0, 10.0),
            ("second line of body prose here.", 92.0, 10.0),
            ("Third line of body prose here.", 104.0, 10.0),
        ]
        .into_iter()
        .enumerate()
        {
            text_items.push(TextItem {
                text: text.into(),
                x: 50.0,
                y,
                width: 200.0,
                height: h,
                font_size: Some(h),
                font_name: Some("Arial".into()),
                ..Default::default()
            });
            assert_eq!(text_items.len(), i + 1);
        }
        let page = crate::types::Page {
            page_number: 1,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text_items,
            graphics: Vec::new(),
            vector_graphics: None,
            struct_nodes: Vec::new(),
            image_refs: Vec::new(),
            annotations: None,
            form_fields: None,
            structure_tree: None,
            ocr_deskew: None,
            auto_upright_turns: 0,
        };
        let pages = project(vec![page]);
        let signals = document_signals(&pages, false);
        let options = BlockOptions {
            outline: &[],
            image_mode: ImageMode::Placeholder,
            keep_headers_footers: false,
        };
        let blocks = extract_blocks(&pages[0], &signals, &options).expect("page has lines");
        let layout = layout_blocks(&pages[0], &blocks);
        assert_eq!(layout.len(), 2);
        assert_eq!(layout[0].kind, "heading");
        assert_eq!(layout[0].text_item_indices, vec![0]);
        assert_eq!(layout[1].kind, "paragraph");
        assert_eq!(layout[1].text_item_indices, vec![1, 2, 3]);
        // Indices address the projected page's `text_items`.
        assert_eq!(pages[0].text_items[0].text, "Heading For The Page");
    }

    #[test]
    fn layout_blocks_keep_caller_supplied_items() {
        let cell = |text: &str, items: Vec<usize>| SpanCell {
            text_item_indices: items,
            ..SpanCell::new(text)
        };
        let block = PositionedBlock::new(
            Block::MergedTable {
                rows: vec![
                    vec![SpanCell::spanning("wide", 2, 1)],
                    vec![cell("a", vec![0]), cell("b", vec![1, 1])],
                ],
                header_rows: 1,
            },
            None,
        );
        let page = ParsedPage {
            text_items: vec![TextItem::default(); 2],
            ..page_with(1, vec![])
        };
        let out = layout_blocks(&page, &[block]);
        assert_eq!(out[0].text_item_indices, vec![0, 1]);
        let rows = out[0].rows.as_ref().unwrap();
        assert!(rows[0][0].text_item_indices.is_empty());
        assert_eq!(rows[1][1].text_item_indices, vec![1]);
    }

    #[test]
    fn caption_indices_follow_final_page_order() {
        let bbox = |y, height| Rect {
            x: 50.0,
            y,
            width: 150.0,
            height,
        };
        let mut page = page_with(1, vec![]);
        for (class, text, y) in [
            ("Caption", "Figure 1", 460.0),
            ("Text", "Table 3", 375.0),
            ("Caption", "Table 2", 180.0),
            ("Heading", "Table 1", 160.0),
            ("Caption", "Données", 30.0),
        ] {
            page.model_blocks.push(crate::table_model::ModelBlock {
                bbox: bbox(y, 10.0),
                class: crate::table_model::BLOCK_CLASSES
                    .iter()
                    .position(|c| *c == class)
                    .unwrap(),
                text: text.into(),
                prec: Vec::new(),
            });
            page.text_items.push(TextItem {
                text: text.into(),
                x: 50.0,
                y,
                width: 120.0,
                height: 10.0,
                ..TextItem::default()
            });
        }
        let blocks = [
            PositionedBlock::new(
                Block::Figure {
                    id: "1".into(),
                    format: "png".into(),
                },
                Some(bbox(400.0, 50.0)),
            ),
            PositionedBlock::new(
                Block::Table {
                    header: None,
                    rows: vec![],
                },
                Some(bbox(200.0, 50.0)),
            ),
            PositionedBlock::new(
                Block::MergedTable {
                    rows: vec![],
                    header_rows: 0,
                },
                Some(bbox(50.0, 50.0)),
            ),
        ];
        let out = layout_blocks(&page, &blocks);
        assert_eq!(out.len(), 8);
        assert_eq!(out[2].kind, "heading");
        assert_eq!(out[5].kind, "paragraph");
        for (i, j, kind) in [(0, 1, "merged_table"), (3, 4, "table"), (7, 6, "figure")] {
            assert_eq!(out[i].kind, "caption");
            assert_eq!(out[i].target, Some(j));
            assert_eq!(out[j].kind, kind);
            assert_eq!(out[j].caption, Some(i));
        }
        for (i, block) in out.iter().enumerate() {
            if let Some(j) = block.target {
                assert_eq!(out[j].caption, Some(i));
            }
            if let Some(j) = block.caption {
                assert_eq!(out[j].target, Some(i));
            }
        }
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json[1]["caption"], 0);
        assert_eq!(json[0]["target"], 1);
        assert!(json[2].get("target").is_none());

        page.model_blocks.clear();
        let out = layout_blocks(&page, &blocks);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].kind, "figure");
        assert!(
            out.iter()
                .all(|b| b.target.is_none() && b.caption.is_none())
        );
    }

    #[test]
    fn layout_blocks_resolve_soft_hyphens_like_markdown() {
        let page = ParsedPage {
            model_blocks: vec![crate::table_model::ModelBlock {
                bbox: Rect {
                    x: 50.0,
                    y: 100.0,
                    width: 200.0,
                    height: 40.0,
                },
                class: crate::table_model::BLOCK_CLASSES
                    .iter()
                    .position(|c| *c == "Text")
                    .expect("a Text class"),
                text: "Most meth\u{AD} ods obtain bound\u{AD} ing boxes".into(),
                prec: Vec::new(),
            }],
            // the block's text is its items' (#787), a soft hyphen ending each wrapped line
            text_items: [
                ("Most meth\u{AD}", 102.0),
                ("ods obtain bound\u{AD}", 114.0),
                ("ing boxes", 126.0),
            ]
            .iter()
            .map(|(t, y)| TextItem {
                text: t.to_string(),
                x: 55.0,
                y: *y,
                width: 150.0,
                height: 10.0,
                ..TextItem::default()
            })
            .collect(),
            ..page_with(1, vec![])
        };
        let out = layout_blocks(&page, &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].text.as_deref(),
            Some("Most methods obtain bounding boxes")
        );

        let table = PositionedBlock::new(
            Block::MergedTable {
                rows: vec![vec![SpanCell::new("bound\u{AD} ing box")]],
                header_rows: 0,
            },
            None,
        );
        let out = layout_blocks(&page_with(1, vec![]), &[table]);
        assert_eq!(out[0].rows.as_ref().unwrap()[0][0].text, "bounding box");
    }

    #[test]
    fn page_without_projected_lines_falls_back_to_plain_text() {
        let mut p = page_with(1, vec![]);
        p.text = "    hello   world\n\n\n  a_b *c*\n".into();
        assert_eq!(
            render_page_markdown(&p, None),
            "hello   world\n\na_b \\*c\\*"
        );
    }

    #[test]
    fn blank_page_renders_empty() {
        let mut p = page_with(1, vec![]);
        p.text = " \n\n".into();
        assert_eq!(render_page_markdown(&p, None), "");
    }

    #[test]
    fn heading_and_paragraph() {
        let p = page_with(
            1,
            vec![
                line("My Title For This Test Document", 50.0, 50.0, 18.0, 18.0),
                // Enough body text to dominate the char-weighted body-size
                // mode so the title at 18pt registers as larger-than-body.
                line("First sentence of body prose here.", 50.0, 80.0, 10.0, 10.0),
                line(
                    "Second sentence of body prose here.",
                    50.0,
                    92.0,
                    10.0,
                    10.0,
                ),
                line(
                    "Third sentence of body prose here.",
                    50.0,
                    104.0,
                    10.0,
                    10.0,
                ),
            ],
        );
        let out = render_document(&[p]);
        assert!(out.contains("# My Title For This Test Document"));
        assert!(out.contains("First sentence of body prose here."));
    }

    #[test]
    fn per_page_markdown_joins_with_separator() {
        let a = page_with(1, vec![line("A page.", 50.0, 80.0, 10.0, 10.0)]);
        let b = page_with(2, vec![line("B page.", 50.0, 80.0, 10.0, 10.0)]);
        let pages = [a, b];
        let per_page = render_pages(&pages);
        assert_eq!(per_page.len(), 2);
        assert!(per_page[0].contains("A page."));
        assert!(per_page[1].contains("B page."));
        // The per-page strings carry no separator on their own.
        assert!(!per_page[0].contains("-----"));
        let out = render_document(&pages);
        assert!(out.contains("-----"));
        assert!(out.find("A page.").unwrap() < out.find("B page.").unwrap());
    }

    #[test]
    fn canonicalize_image_refs_points_duplicates_at_canonical_file() {
        let image = |id: &str, dup: Option<&str>| ExtractedImage {
            id: id.into(),
            name: format!("img_{id}.jpg"),
            page: 1,
            bbox: Rect::default(),
            width: 1,
            height: 1,
            rotation: 0.0,
            format: "jpg".into(),
            path: None,
            duplicate_of: dup.map(Into::into),
            bytes: Arc::new(Vec::new()),
        };
        let mut pages = vec![page_with(1, vec![])];
        pages[0].markdown = "intro\n\n![](img_p2_1.jpg)\n\noutro".into();
        let mut full_text = pages[0].markdown.clone();
        let images = vec![image("p1_1", None), image("p2_1", Some("p1_1"))];
        canonicalize_image_refs(&mut pages, &mut full_text, &images);
        assert_eq!(pages[0].markdown, "intro\n\n![](img_p1_1.jpg)\n\noutro");
        assert_eq!(full_text, pages[0].markdown);
    }
}
