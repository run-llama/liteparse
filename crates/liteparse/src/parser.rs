//! The `LiteParse` orchestrator: input resolution, configuration, and the
//! fixed parse sequence.
//!
//! Invariant: every step of `parse()` goes through [`crate::stages`]. This
//! file owns the *sequence* and the config-to-stage plumbing; it must not
//! reach into `extract`, `ocr_merge`, `projection` or `markdown_layout`
//! directly, or a caller sequencing the stages themselves could no longer
//! reproduce `parse()`. `tests/stages_compose.rs` asserts that equivalence.

use crate::config::{LiteParseConfig, parse_target_pages};
#[cfg(not(target_arch = "wasm32"))]
use crate::conversion;
use crate::error::LiteParseError;
use crate::ocr::OcrEngine;
#[cfg(not(target_arch = "wasm32"))]
use crate::ocr::http_simple::HttpOcrEngine;
#[cfg(feature = "tesseract")]
use crate::ocr::tesseract::TesseractOcrEngine;
#[cfg(not(target_arch = "wasm32"))]
use crate::office as native_office;

use crate::stages;
use crate::types::{
    DocumentMetadata, ExtractedImage, OutlineTarget, Page, PageError, ParsedPage, PdfInput,
    ScreenshotRect, XfaPacket,
};
use pdfium::Library;

/// Receive filtered OCR text before document-wide layout is available.
#[cfg(target_arch = "wasm32")]
pub type OcrPageCallback<'a> = dyn Fn(&ParsedPage) -> Result<(), LiteParseError> + 'a;

/// Projection signal collection for a parse with OCR previews, on from `start` until dropped.
/// Collection is per thread: a parse that fails mid-OCR would otherwise leave it on, and the
/// next parse would read its stale signals.
#[cfg(target_arch = "wasm32")]
struct PreviewSignals;

#[cfg(target_arch = "wasm32")]
impl PreviewSignals {
    fn start() -> Self {
        crate::projection::collect_signals(true);
        PreviewSignals
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for PreviewSignals {
    fn drop(&mut self) {
        crate::projection::collect_signals(false);
        crate::projection::take_signals();
    }
}

/// Result of parsing a document.
pub struct ParseResult {
    /// Total number of pages in the source document, before `target_pages` or
    /// `max_pages` limits are applied.
    pub total_pages: u32,
    /// Parsed pages with projected text layout.
    pub pages: Vec<ParsedPage>,
    /// Page-level PDFium extraction failures collected when
    /// `continue_on_page_error` is enabled.
    pub page_errors: Vec<PageError>,
    /// Full document text, concatenated from all pages.
    pub text: String,
    /// Document outline (bookmarks) when present. Used by the markdown
    /// emitter as a high-priority heading source on untagged PDFs.
    pub outline: Vec<OutlineTarget>,
    /// Raster images extracted from the document. Empty unless the parser
    /// was configured with `extract_images`. Each entry carries the same
    /// `id` and `format` the markdown emitter referenced, so the caller can
    /// match them up without parsing markdown.
    pub images: Vec<ExtractedImage>,
    /// Page screenshots encoded as PNG. Empty unless `extract_screenshots`
    /// is enabled.
    pub screenshots: Vec<ScreenshotResult>,
    /// Number of embedded image objects that could not be extracted. A bad
    /// image does not fail the rest of the document parse.
    pub image_error_count: u32,
    /// PDFium form type (0 none, 1 AcroForm, 2 XFA full, 3 XFA foreground),
    /// present only when form-field extraction is enabled.
    pub form_type: Option<i32>,
    /// The document's `/Info` `Creator` entry, when present.
    pub creator: Option<String>,
    /// The document's `/Info` `Producer` entry, when present.
    pub producer: Option<String>,
    /// Document provenance metadata (dates, version/security, signatures,
    /// incremental-save markers, trailer IDs, raw XMP, and source size).
    /// Present only when `extract_document_metadata` is enabled, and `None`
    /// for inputs converted from a non-PDF format.
    pub doc_meta: Option<DocumentMetadata>,
    /// Raw XFA packets, present only when `extract_xfa_packets` is enabled.
    /// `Some([])` means extraction ran on a non-XFA document.
    pub xfa_packets: Option<Vec<XfaPacket>>,
}

/// Result of rendering a single page screenshot.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ScreenshotResult {
    pub page_num: u32,
    pub width: u32,
    pub height: u32,
    pub image_bytes: Vec<u8>,
    /// True when every pixel has the same color (blank page after render).
    pub is_solid_fill: bool,
    /// Solid rectangles/lines detected in the raster (viewport coords).
    /// Populated only when `LiteParseConfig::detect_screenshot_rects` is on.
    pub rects: Vec<ScreenshotRect>,
}

/// Env var pointing at a fragmented glyph-outline → unicode font database
/// directory (`%02x%02x.msgpack` shards). When set, [`LiteParse::new`]
/// auto-wires a [`crate::FontDbResolver`] so buggy/obfuscated-font glyphs are
/// recovered without any extra wiring. Unset (default) leaves the hook dormant.
#[cfg(not(target_arch = "wasm32"))]
const FONT_DB_DIR_ENV: &str = "LITEPARSE_FONT_DB_DIR";

#[cfg(not(target_arch = "wasm32"))]
fn write_extracted_images(
    output_dir: &str,
    images: &mut [ExtractedImage],
) -> Result<(), LiteParseError> {
    use std::collections::HashMap;
    use std::path::Path;

    std::fs::create_dir_all(output_dir)?;
    // Platform contract (mirrors the LlamaParse C extractor, which the worker
    // pipeline is built around): only the canonical file is written; every
    // duplicate placement keeps its own `name` but points `path` at the
    // canonical file. Markdown figure references are rewritten to the
    // canonical name (`stages::canonicalize_image_refs`) so they only ever
    // reference files that exist.
    let mut written: HashMap<String, String> = HashMap::new();
    for image in images {
        if let Some(canonical) = image.duplicate_of.as_ref()
            && let Some(path) = written.get(canonical)
        {
            image.path = Some(path.clone());
            continue;
        }

        let path = Path::new(output_dir).join(&image.name);
        std::fs::write(&path, image.bytes.as_slice())?;
        let path = path.to_string_lossy().into_owned();
        image.path = Some(path.clone());
        written.insert(image.id.clone(), path);
    }
    Ok(())
}

/// Build the default glyph resolver from the environment, if configured.
#[cfg(not(target_arch = "wasm32"))]
fn default_glyph_resolver() -> Option<std::sync::Arc<dyn crate::GlyphResolver>> {
    let dir = std::env::var_os(FONT_DB_DIR_ENV)?;
    if dir.is_empty() {
        return None;
    }
    Some(std::sync::Arc::new(crate::FontDbResolver::new(dir)))
}

#[cfg(target_arch = "wasm32")]
fn default_glyph_resolver() -> Option<std::sync::Arc<dyn crate::GlyphResolver>> {
    None
}

/// A document input already converted to PDF, if it needed converting.
///
/// Holds the [`conversion::PdfInputGuard`] so the temporary file produced for
/// a DOCX/XLSX/PPTX/image source stays alive for as long as the resolved input
/// is usable. Reusing one of these across several parses is what keeps batch
/// parsing from re-running LibreOffice for every batch.
pub(crate) struct ResolvedInput {
    input: PdfInput,
    #[cfg(not(target_arch = "wasm32"))]
    guard: conversion::PdfInputGuard,
}

impl ResolvedInput {
    /// True when `input` points at a temporary PDF we produced, so raw-file
    /// provenance describes the intermediate rather than the caller's document.
    fn is_converted(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.guard.is_converted()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

/// Main LiteParse orchestrator.
///
/// ### Thread safety
///
/// `LiteParse` is `Send + Sync` and safe to share across threads (e.g.
/// behind an `Arc`, or used concurrently from a multi-threaded `tokio`
/// runtime).
///
/// PDFium itself is **not** thread-safe, so all PDFium FFI work — document
/// loading, page rendering, text extraction — is serialized through a
/// process-global lock held by [`pdfium::Library`]. From a caller's
/// perspective, this means concurrent `parse_*` / `screenshot*` calls are
/// safe but their PDFium portions run sequentially. The OCR pass and grid
/// projection (which dominate runtime for OCR-heavy documents) run outside
/// the lock and remain fully concurrent.
#[derive(Clone)]
pub struct LiteParse {
    config: LiteParseConfig,
    /// Optional caller-provided OCR engine. When set, this overrides the
    /// built-in selection logic (HTTP OCR / Tesseract). This is the primary
    /// mechanism for plugging an OCR engine in environments without the
    /// built-ins (e.g. WASM, where the JS side supplies a callback engine).
    ocr_engine_override: Option<std::sync::Arc<dyn OcrEngine>>,
    /// Optional caller-provided learned table / layout model (LayoutNet). When set, it is used
    /// instead of loading `config.table_model` from disk (e.g. WASM, where the JS side supplies
    /// the weights as bytes).
    table_net_override: Option<&'static crate::table_model::net::TableNet>,
    /// Optional caller-provided glyph recovery hook. When set, it is consulted
    /// as a last resort for buggy/obfuscated-font glyphs that liteparse's
    /// built-in cmap/AGL recovery could not decode. The published package ships
    /// none; the platform build injects an outline → unicode font-DB resolver.
    glyph_resolver: Option<std::sync::Arc<dyn crate::GlyphResolver>>,
}

/// Run block classification once and fan the result out to everything that
/// needs it: the rendered per-page markdown (when Markdown is the output
/// format) and each page's `blocks` (when `extract_blocks` is on).
///
/// Classification is the expensive part of the markdown pipeline, so the two
/// consumers share a single pass rather than each triggering their own. Returns
/// the joined document markdown when that is the output format.
fn apply_layout(
    parser: &LiteParse,
    parsed_pages: &mut [ParsedPage],
    outline: &[OutlineTarget],
) -> Option<String> {
    let config = &parser.config;
    let wants_markdown = config.output_format == crate::config::OutputFormat::Markdown;
    if !wants_markdown && !config.extract_blocks {
        return None;
    }
    let signals = stages::document_signals(parsed_pages, config.keep_headers_footers);
    let block_options = parser.block_options(outline);
    let mut page_md = Vec::with_capacity(parsed_pages.len());
    for page in parsed_pages.iter_mut() {
        let blocks = stages::extract_blocks(page, &signals, &block_options);
        if config.extract_blocks {
            // A page with no structural decomposition reports an empty list,
            // not `None` — extraction *was* enabled, there was just nothing to
            // decompose.
            page.blocks = Some(stages::layout_blocks(
                page,
                blocks.as_deref().unwrap_or_default(),
            ));
        }
        if wants_markdown {
            page_md.push(stages::render_page_markdown(page, blocks.as_deref()));
        }
    }
    if !wants_markdown {
        return None;
    }
    let md = page_md.join("\n\n-----\n\n");
    for (page, page_md) in parsed_pages.iter_mut().zip(page_md) {
        page.markdown = page_md;
    }
    Some(md)
}

impl LiteParse {
    pub fn new(config: LiteParseConfig) -> Self {
        Self {
            config,
            ocr_engine_override: None,
            table_net_override: None,
            glyph_resolver: default_glyph_resolver(),
        }
    }

    /// Override the OCR engine. When set, the engine is used regardless of
    /// `ocr_server_url` / built-in Tesseract availability.
    pub fn with_ocr_engine(mut self, engine: std::sync::Arc<dyn OcrEngine>) -> Self {
        self.ocr_engine_override = Some(engine);
        self
    }

    /// Use this learned table / layout model (see [`crate::table_model::load_bytes`]) instead
    /// of loading `config.table_model` from disk.
    pub fn with_table_net(mut self, net: &'static crate::table_model::net::TableNet) -> Self {
        self.table_net_override = Some(net);
        self
    }

    /// Inject a glyph recovery hook. When set, glyphs that liteparse considers
    /// untrusted and cannot decode with its built-in cmap/AGL recovery are
    /// passed to the resolver as vector-outline segments for a final attempt.
    pub fn with_glyph_resolver(
        mut self,
        resolver: std::sync::Arc<dyn crate::GlyphResolver>,
    ) -> Self {
        self.glyph_resolver = Some(resolver);
        self
    }

    /// Parse the configured `target_pages` string (e.g. `"1-5,10"`) into an
    /// explicit page list, or `None` when no selection was configured.
    fn resolve_target_pages(&self) -> Result<Option<Vec<u32>>, LiteParseError> {
        self.config
            .target_pages
            .as_ref()
            .map(|s| parse_target_pages(s))
            .transpose()
            .map_err(|e| format!("invalid --target-pages: {}", e).into())
    }

    /// Open `input` and apply the configured per-page orientation
    /// corrections. `/Rotate` rewrites live in the open document only, so
    /// every code path that reopens the input (extraction, OCR rounds, the
    /// pristine form-render copy, batch sessions) must open through here to
    /// see the same page geometry.
    fn open_document<'lib>(
        &self,
        lib: &'lib Library,
        input: &'lib PdfInput,
        password: Option<&str>,
    ) -> Result<pdfium::Document<'lib>, LiteParseError> {
        stages::open(
            lib,
            input,
            password,
            &self.config.page_orientation_corrections,
        )
    }

    fn validate_output_config(&self) -> Result<(), LiteParseError> {
        if self.config.image_output_dir.is_some() && !self.config.effective_extract_images() {
            return Err(LiteParseError::Config(
                "image_output_dir requires extract_images = true (or image_mode = embed)"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// The extract stage's request for a full parse, derived from config.
    /// One place, so a caller composing the stages can build the same
    /// request from the same config (`tests/stages_compose.rs` does exactly that).
    pub fn extract_request<'a>(
        &'a self,
        target_pages: Option<&'a [u32]>,
        max_pages: usize,
    ) -> stages::ExtractRequest<'a> {
        let markdown = self.config.output_format == crate::config::OutputFormat::Markdown;
        stages::ExtractRequest {
            target_pages,
            max_pages,
            extract_links: self.config.extract_links && markdown,
            glyph_resolver: self.glyph_resolver.as_deref(),
            output: stages::ExtractionOutputOptions {
                continue_on_page_error: self.config.continue_on_page_error,
                extract_content_bounds: self.config.extract_content_bounds,
                extract_images: self.config.effective_extract_images(),
                emit_word_boxes: self.config.effective_emit_word_boxes(),
                extract_text_metadata: self.config.extract_text_metadata,
                extract_vector_graphics: self.config.extract_vector_graphics,
                extract_annotations: self.config.extract_annotations,
                extract_form_fields: self.config.extract_form_fields,
                extract_structure_tree: self.config.extract_structure_tree,
                split_scripts: self.style_runs(),
                keep_clipped_text: self.config.keep_clipped_text,
                preserve_punctuation: !self.config.normalize_punctuation,
            },
        }
    }

    /// The OCR render stage's options for a full parse, derived from config
    /// and from what extraction did to the document.
    ///
    /// Extraction may have flattened SOME pages' form widgets into page
    /// content in its (since dropped) document instance; those pages are
    /// re-flattened on the reopened OCR document so the rasters match what
    /// extraction saw. With `render_form_fields` the form environment paints
    /// the widgets instead, so no re-flatten is needed.
    pub fn ocr_render_options(
        &self,
        grayscale: bool,
        extracted: &stages::ExtractedPages,
    ) -> stages::OcrRenderOptions {
        let reflatten_pages = if extracted.flattened_form_widgets && !self.config.render_form_fields
        {
            extracted.flattened_page_numbers.iter().copied().collect()
        } else {
            std::collections::HashSet::new()
        };
        stages::OcrRenderOptions {
            // Limit direct `stages::render_for_ocr` calls to at most
            // `num_workers.max(1)` rasters per call.
            // `parse()` uses `OcrWindow::render_next`, which limits rendering
            // by free slots and ignores this field.
            max_rasters: self.config.num_workers.max(1),
            dpi: self.config.effective_dpi(),
            page_images: self.config.ocr_page_images.clone(),
            max_long_edge: None,
            grayscale,
            render_form_fields: self.config.render_form_fields,
            continue_on_page_error: self.config.continue_on_page_error,
            reflatten_pages,
            selection: None,
            despeckle_scans: self.config.ocr_despeckle_scans,
            request_fields: self.config.ocr_request_fields.clone(),
            page_request_fields: self.config.ocr_page_request_fields.clone(),
        }
    }

    /// The screenshot stage's options, derived from config. `parse()` passes
    /// `config.continue_on_page_error`; `screenshot()` is always fail-fast.
    pub fn screenshot_options(&self, continue_on_page_error: bool) -> stages::ScreenshotOptions {
        stages::ScreenshotOptions {
            dpi: self.config.effective_dpi(),
            detect_rects: self.config.detect_screenshot_rects,
            render_form_fields: self.config.render_form_fields,
            continue_on_page_error,
        }
    }

    /// The block-classification stage's options, derived from config.
    pub fn block_options<'a>(&self, outline: &'a [OutlineTarget]) -> stages::BlockOptions<'a> {
        stages::BlockOptions {
            outline,
            image_mode: self.config.image_mode,
            keep_headers_footers: self.config.keep_headers_footers,
        }
    }

    /// The content-filter stage's options, derived from config.
    pub fn content_filters(&self) -> stages::ContentFilters<'_> {
        stages::ContentFilters {
            crop_box: self.config.crop_box.as_ref(),
            skip_diagonal_text: self.config.skip_diagonal_text,
        }
    }

    /// The layout model (LayoutNet) a parse would run: the one given to
    /// [`Self::with_table_net`], else `config.table_model`, else (with the
    /// OCRia-nano backend) the installed package's. Loaded once per process.
    pub fn layout_model(&self) -> Option<&'static crate::table_model::net::TableNet> {
        self.table_net_override.or_else(|| {
            self.config
                .effective_table_model()
                .and_then(|p| stages::load_layout_model(std::path::Path::new(&p)))
        })
    }

    /// The OCR engine a parse would use: the override when set, else the
    /// HTTP engine for `ocr_server_url`, else built-in Tesseract. `None` when
    /// OCR is disabled; an error when it is enabled but nothing can serve it.
    pub fn ocr_engine(&self) -> Result<Option<std::sync::Arc<dyn OcrEngine>>, LiteParseError> {
        if !self.config.ocr_enabled {
            return Ok(None);
        }
        if let Some(engine) = self.ocr_engine_override.clone() {
            return Ok(Some(engine));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(ref url) = self.config.ocr_server_url {
                return Ok(Some(std::sync::Arc::new(
                    HttpOcrEngine::with_headers(
                        url.clone(),
                        self.config.ocr_server_headers.clone(),
                    )
                    .with_retry(crate::ocr::http_simple::OcrRetryConfig {
                        hedge_delays_ms: self.config.ocr_hedge_delays_ms.clone(),
                        ..Default::default()
                    }),
                )));
            }
            if self.config.effective_ocr_backend() == crate::config::OcrBackend::OcriaNano {
                #[cfg(feature = "ocria-nano")]
                return crate::ocr::ocria::lazy_engine()
                    .map(|e| Some(e as std::sync::Arc<dyn OcrEngine>));
                #[cfg(not(feature = "ocria-nano"))]
                return Err(
                    "this build has no ocria-nano OCR backend (the `ocria-nano` feature)".into(),
                );
            }
            #[cfg(feature = "tesseract")]
            {
                Ok(Some(std::sync::Arc::new(TesseractOcrEngine::new(
                    self.config.tessdata_path.clone(),
                ))))
            }
            #[cfg(not(feature = "tesseract"))]
            {
                Err("OCR enabled but no --ocr-server-url provided and tesseract feature is disabled".into())
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Err(
                "OCR enabled but no `ocrEngine` callback was provided (WASM builds have no built-in OCR engine)".into(),
            )
        }
    }

    /// Determine the complexity of each page in a document, returning a vector
    /// of `PageComplexityStats` for each page. This is useful for deciding
    /// whether to enable OCR on a per-page basis, or for other heuristics.
    ///
    /// Besides the OCR-need signals, each entry carries `layout` signals
    /// (multi-column, ruled tables, dense graphics) computed by running the
    /// real grid-projection pass — useful for routing pages to a
    /// higher-accuracy pipeline even when no OCR is needed.
    pub async fn is_complex(
        &self,
        input: PdfInput,
    ) -> Result<Vec<stages::PageComplexityStats>, LiteParseError> {
        let log = |msg: &str| {
            if !self.config.quiet {
                eprintln!("{}", msg);
            }
        };

        let t0 = web_time::Instant::now();

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(kind) = self.office_kind(&input) {
            let mut request = self.office_request(self.resolve_target_pages()?, true);
            request.screenshots = None;
            request.image_rects = true;
            let decoded = self.decode_office(kind, input, request).await?;
            let mut stats = Self::office_complexity(&decoded.pages, &decoded.image_rects);
            let mut pages = decoded.pages;
            stages::apply_content_filters(&mut pages, &self.content_filters());
            for (stats, page) in stats.iter_mut().zip(&stages::project(pages)) {
                stats.layout = Some(stages::layout_complexity(page));
            }
            return Ok(stats);
        }

        #[cfg(not(target_arch = "wasm32"))]
        let (validated_input, _guard) = conversion::resolve_pdf_input(
            input,
            self.config.password.as_deref(),
            false,
            self.config.use_libreoffice,
        )
        .await?;

        #[cfg(target_arch = "wasm32")]
        let validated_input = input;

        // Determine which pages to extract
        let target_pages = self.resolve_target_pages()?;

        // Load the document and extract text items. Complexity signals derive
        // from the text layer and page objects only — embedded image rasters
        // and hyperlinks are irrelevant here, so both are skipped to keep this
        // pass fast (its whole purpose is a cheap pre-OCR check).
        let password = self.config.password.as_deref();

        let (mut pages, mut page_complexities) = {
            let lib = Library::init();
            let document = self.open_document(&lib, &validated_input, password)?;

            // Complexity deliberately runs against the flattened document: once
            // widget text lives in the content stream it is genuinely within
            // PDFium's reach, so it should count toward the page's text budget
            // instead of routing the page to OCR to recover text we already
            // have. `AnnotationText` still fires for the non-widget appearance
            // text it was introduced for.
            let pages = stages::extract(
                &document,
                &stages::ExtractRequest {
                    target_pages: target_pages.as_deref(),
                    max_pages: self.config.max_pages,
                    extract_links: false, // irrelevant for complexity stats
                    glyph_resolver: self.glyph_resolver.as_deref(),
                    output: stages::ExtractionOutputOptions {
                        continue_on_page_error: self.config.continue_on_page_error,
                        keep_clipped_text: self.config.keep_clipped_text,
                        preserve_punctuation: !self.config.normalize_punctuation,
                        ..Default::default()
                    },
                },
            )?
            .pages;
            let t_extract = web_time::Instant::now();
            log(&format!(
                "[liteparse] extract: {:.1}ms ({} pages)",
                t_extract.duration_since(t0).as_secs_f64() * 1000.0,
                pages.len()
            ));

            // In tolerant mode a page whose stats fail is dropped from both
            // vectors (consumers match stats to pages by `page_number`), so
            // the layout zip below stays aligned.
            let mut kept_pages = Vec::with_capacity(pages.len());
            let mut page_complexities = Vec::with_capacity(pages.len());
            for page in pages {
                match stages::page_complexity(&document, &page) {
                    Ok(stats) => {
                        page_complexities.push(stats);
                        kept_pages.push(page);
                    }
                    Err(error) if self.config.continue_on_page_error => log(&format!(
                        "[liteparse] complexity failed on page {}: {}",
                        page.page_number, error
                    )),
                    Err(error) => return Err(error),
                }
            }
            let pages = kept_pages;
            log(&format!(
                "[liteparse] complexity: {:.1}ms",
                web_time::Instant::now()
                    .duration_since(t_extract)
                    .as_secs_f64()
                    * 1000.0
            ));
            // `lib` is dropped here, releasing the PDFium lock; the layout
            // pass below is pure CPU over the already-extracted items.
            (pages, page_complexities)
        };

        // Layout signals come from the real projection pass so they match
        // what a full parse will decide.
        let t_layout = web_time::Instant::now();
        // Same order as parse: complexity sees every item, layout the filtered page.
        stages::apply_content_filters(&mut pages, &self.content_filters());
        let parsed_pages = stages::project(pages);
        for (stats, page) in page_complexities.iter_mut().zip(&parsed_pages) {
            stats.layout = Some(stages::layout_complexity(page));
        }
        log(&format!(
            "[liteparse] layout: {:.1}ms",
            web_time::Instant::now()
                .duration_since(t_layout)
                .as_secs_f64()
                * 1000.0
        ));

        Ok(page_complexities)
    }

    /// Parse a document from a file path, returning structured results.
    ///
    /// Non-PDF files are automatically converted to PDF first (requires
    /// LibreOffice/ImageMagick on the system).
    ///
    /// Not available on `wasm32` — the browser has no filesystem. Use
    /// [`LiteParse::parse_input`] with [`PdfInput::Bytes`] instead.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn parse(&self, input: &str) -> Result<ParseResult, LiteParseError> {
        self.parse_input(PdfInput::Path(input.to_string())).await
    }

    /// Parse a document from either a file path or raw bytes.
    ///
    /// Use `PdfInput::Path` for files on disk or `PdfInput::Bytes` for
    /// in-memory PDF data (e.g. from a network response or Node.js Buffer).
    pub async fn parse_input(&self, input: PdfInput) -> Result<ParseResult, LiteParseError> {
        self.validate_output_config()?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(kind) = self.office_kind(&input) {
            let request = self.office_request(self.resolve_target_pages()?, true);
            let decoded = self.decode_office(kind, input, request).await?;
            return Ok(self.office_result(decoded, Vec::new()));
        }
        let resolved = self.resolve_input(input).await?;
        let target_pages = self.resolve_target_pages()?;
        self.parse_resolved(
            &resolved,
            target_pages.as_deref(),
            self.config.max_pages,
            None,
            #[cfg(target_arch = "wasm32")]
            None,
        )
        .await
    }

    /// The native decoder for `input`: `None` for formats it does not handle,
    /// and for every format with `use_libreoffice` (legacy conversion).
    #[cfg(not(target_arch = "wasm32"))]
    fn office_kind(&self, input: &PdfInput) -> Option<native_office::Kind> {
        if self.config.use_libreoffice {
            return None;
        }
        native_office::Kind::detect(input)
    }

    /// What to ask the native Office decoders for, from config: text, plus
    /// screenshots and picture positions when the parse reports them.
    #[cfg(not(target_arch = "wasm32"))]
    fn office_request(&self, target_pages: Option<Vec<u32>>, text: bool) -> native_office::Request {
        native_office::Request {
            target_pages,
            max_pages: self.config.max_pages,
            text,
            screenshots: (text && self.config.extract_screenshots).then(|| {
                native_office::ScreenshotRequest {
                    dpi: self.config.effective_dpi(),
                    detect_rects: self.config.detect_screenshot_rects,
                }
            }),
            image_rects: text && self.config.include_complexity,
        }
    }

    /// Decode Word or PowerPoint input with the native decoders
    /// ([`crate::native_office`]). These formats never go through
    /// LibreOffice, so a decoder failure is this call's error.
    #[cfg(not(target_arch = "wasm32"))]
    async fn decode_office(
        &self,
        kind: native_office::Kind,
        input: PdfInput,
        request: native_office::Request,
    ) -> Result<native_office::Decoded, LiteParseError> {
        let t0 = web_time::Instant::now();
        let decoded =
            tokio::task::spawn_blocking(move || native_office::decode(kind, input, &request))
                .await
                .map_err(|e| LiteParseError::Conversion(format!("{kind:?} decoder task: {e}")))?
                .map_err(|e| {
                    LiteParseError::Conversion(format!("cannot decode {kind:?} document: {e}"))
                })?;
        if !self.config.quiet {
            eprintln!(
                "[liteparse] decoded {} {kind:?} page(s) in {:.0}ms",
                decoded.pages.len().max(decoded.screenshots.len()),
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        Ok(decoded)
    }

    /// Complexity stats of decoded Office pages: no OCR signal can fire on
    /// text read from the source, apart from pages with no text or with
    /// pictures. Layout signals come from the projected pages, as for PDFs.
    #[cfg(not(target_arch = "wasm32"))]
    fn office_complexity(
        pages: &[Page],
        image_rects: &[Vec<crate::types::Rect>],
    ) -> Vec<stages::PageComplexityStats> {
        pages
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let images = image_rects.get(i).map(Vec::as_slice).unwrap_or(&[]);
                crate::ocr_merge::calculate_native_page_complexity(page, images, 0, 1)
            })
            .collect()
    }

    /// The parse result of decoded Office pages: the same projection and
    /// layout passes as PDF text, then the decoder's own screenshots.
    #[cfg(not(target_arch = "wasm32"))]
    fn office_result(
        &self,
        decoded: native_office::Decoded,
        outline: Vec<OutlineTarget>,
    ) -> ParseResult {
        let complexity = self
            .config
            .include_complexity
            .then(|| Self::office_complexity(&decoded.pages, &decoded.image_rects));
        let mut result = self.parse_from_pages(decoded.pages, outline);
        if let Some(stats) = complexity {
            for (page, mut stats) in result.pages.iter_mut().zip(stats) {
                stats.layout = Some(stages::layout_complexity(page));
                page.complexity = Some(stats);
            }
        }
        result.total_pages = decoded.total_pages;
        result.creator = decoded.creator;
        result.producer = decoded.producer;
        result.screenshots = decoded.screenshots;
        result
    }

    /// Parse with early OCR previews. Calls can arrive out of page order.
    /// Callback errors reject parsing; the final result remains authoritative.
    #[cfg(target_arch = "wasm32")]
    pub async fn parse_input_with_ocr_page_callback(
        &self,
        input: PdfInput,
        on_ocr_page: &OcrPageCallback<'_>,
    ) -> Result<ParseResult, LiteParseError> {
        self.validate_output_config()?;
        let resolved = self.resolve_input(input).await?;
        let target_pages = self.resolve_target_pages()?;
        self.parse_resolved(
            &resolved,
            target_pages.as_deref(),
            self.config.max_pages,
            None,
            Some(on_ocr_page),
        )
        .await
    }

    /// Convert a non-PDF input to PDF (if needed) and return it alongside the
    /// guard that keeps any temporary file alive.
    ///
    /// Split out of [`LiteParse::parse_input`] so [`ParseSession`] can pay the
    /// conversion cost once and reuse the result for every page batch.
    async fn resolve_input(&self, input: PdfInput) -> Result<ResolvedInput, LiteParseError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (input, guard) = conversion::resolve_pdf_input(
                input,
                self.config.password.as_deref(),
                false,
                self.config.use_libreoffice,
            )
            .await?;
            Ok(ResolvedInput { input, guard })
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(ResolvedInput { input })
        }
    }

    /// Parse an already-resolved input over an explicit page selection.
    ///
    /// `target_pages` and `max_pages` are parameters rather than config reads
    /// so batch parsing can narrow the selection per batch.
    ///
    /// `outline` lets a caller that already walked the bookmark tree supply it
    /// instead of paying for it again. The walk resolves a page destination per
    /// entry, which costs several times more than opening the document, so a
    /// batch parse that recomputed it per batch would spend most of its
    /// overhead there.
    async fn parse_resolved(
        &self,
        resolved: &ResolvedInput,
        target_pages: Option<&[u32]>,
        max_pages: usize,
        outline: Option<Vec<OutlineTarget>>,
        #[cfg(target_arch = "wasm32")] on_ocr_page: Option<&OcrPageCallback<'_>>,
    ) -> Result<ParseResult, LiteParseError> {
        let log = |msg: &str| {
            if !self.config.quiet {
                eprintln!("{}", msg);
            }
        };

        let t0 = web_time::Instant::now();

        // Provenance facts describe the file on disk, so they are meaningless
        // for a PDF we generated ourselves from a DOCX/XLSX/image.
        let want_doc_meta = self.config.extract_document_metadata && !resolved.is_converted();

        let validated_input = &resolved.input;

        // Extract text (and pre-render OCR pages in one PDF load when OCR is on).
        // The PDFium lock is acquired for this entire critical section and
        // released before any `.await` below — OCR (network / CPU) and grid
        // projection (pure Rust) do not touch PDFium, so they can run
        // concurrently with other `LiteParse` calls.
        let password = self.config.password.as_deref();
        // Build the OCR engine up front so the renderer knows whether to emit a
        // grayscale buffer (cheaper, for engines that binarize internally) or RGB.
        let ocr_engine = self.ocr_engine()?;
        let ocr_grayscale = ocr_engine.as_ref().is_some_and(|e| e.prefers_grayscale());
        // The learned table model (weights loaded once per process).
        let table_net = self.layout_model();

        #[allow(unused_mut)] // mutated only by the native image-output writer
        let (
            pages,
            page_errors,
            total_pages,
            outline,
            mut images,
            screenshots,
            image_error_count,
            complexity,
            form_type,
            creator,
            producer,
            doc_meta,
            xfa_packets,
            ocr_render_options,
            repaired_input,
            mut table_inputs,
            defer_table_inputs,
        ) = {
            let lib = Library::init();
            #[cfg(not(target_arch = "wasm32"))]
            let repaired_input = self
                .config
                .extract_form_fields
                .then(|| stages::repair_acroform(&lib, validated_input, password))
                .flatten();
            #[cfg(not(target_arch = "wasm32"))]
            let document_input = repaired_input.as_ref().unwrap_or(validated_input);
            #[cfg(target_arch = "wasm32")]
            let document_input = validated_input;
            let document = self.open_document(&lib, document_input, password)?;
            let total_pages = document.page_count().max(0) as u32;
            let form_type = self
                .config
                .extract_form_fields
                .then(|| document.form_type());
            // An Info key that is present but empty is reported as `Some("")`
            // by `meta_text`; the public metadata keeps treating it as absent.
            let creator = document
                .meta_text("Creator")
                .filter(|value| !value.is_empty());
            let producer = document
                .meta_text("Producer")
                .filter(|value| !value.is_empty());
            let doc_meta = want_doc_meta.then(|| {
                // AcroForm repair rewrites the file, so provenance has to come
                // from the original document; fall back if it no longer loads.
                #[cfg(not(target_arch = "wasm32"))]
                if repaired_input.is_some()
                    && let Ok(source) = self.open_document(&lib, validated_input, password)
                {
                    return stages::document_metadata(validated_input, &source);
                }
                stages::document_metadata(validated_input, &document)
            });
            let xfa_packets = self
                .config
                .extract_xfa_packets
                .then(|| stages::xfa_packets(&document));
            let outline = outline.unwrap_or_else(|| stages::outline(&document));
            let extracted =
                stages::extract(&document, &self.extract_request(target_pages, max_pages))?;
            // Derived here, before the document is dropped, so the OCR rounds
            // below reproduce exactly what extraction did to it.
            let ocr_render_options = self.ocr_render_options(ocr_grayscale, &extracted);
            let screenshot_options = self.screenshot_options(self.config.continue_on_page_error);
            // Reopening the input costs a full parse, so it is confined to the
            // one consumer that genuinely needs live widget annotations: the
            // opt-in form renderer, which initializes the form environment to
            // run document actions and paint computed field appearances that
            // have no appearance stream to flatten.
            //
            // Plain rendering (screenshots) does not need it — flattening
            // promotes the widget appearances into page content, so the
            // raster is the same either way. Complexity likewise runs on the
            // flattened document by design (see `is_complex`). OCR rasters
            // render in bounded rounds after this section, each against a
            // freshly reopened (hence pristine) document.
            let needs_pristine_document = self.config.extract_screenshots
                && stages::screenshots_need_pristine_document(&extracted, &screenshot_options);
            let pristine_document = needs_pristine_document
                .then(|| self.open_document(&lib, document_input, password))
                .transpose()?;
            let analysis_document = pristine_document.as_ref().unwrap_or(&document);
            // With OCR on, the table inputs' page renders (nearly all of their cost) are made
            // inside the OCR loop instead, overlapping recognition, from the document each round
            // reopens. A reopened document renders the same only when extraction flattened
            // nothing and turned no page upright (a reopen keeps neither). The units still come
            // from this document: PDFium reports slightly different character boxes on a page
            // extraction has run on.
            let defer_table_inputs = table_net.is_some()
                && ocr_engine.is_some()
                && !extracted.flattened_form_widgets
                && extracted.pages.iter().all(|p| p.auto_upright_turns == 0);
            let stages::ExtractedPages {
                pages,
                page_errors,
                images,
                image_error_count,
                ..
            } = extracted;
            let t_extract = web_time::Instant::now();
            log(&format!(
                "[liteparse] extract: {:.1}ms ({} pages)",
                t_extract.duration_since(t0).as_secs_f64() * 1000.0,
                pages.len()
            ));
            let complexity = if self.config.include_complexity {
                let mut complexity = Vec::with_capacity(pages.len());
                for page in &pages {
                    match stages::page_complexity(analysis_document, page) {
                        Ok(stats) => complexity.push(stats),
                        // The page's text is already extracted; a tolerant
                        // parse keeps it and just leaves `complexity` unset
                        // (stats attach by page number below).
                        Err(error) if self.config.continue_on_page_error => log(&format!(
                            "[liteparse] complexity failed on page {}: {}",
                            page.page_number, error
                        )),
                        Err(error) => return Err(error),
                    }
                }
                complexity
            } else {
                Vec::new()
            };
            let screenshots = if self.config.extract_screenshots {
                let page_numbers = pages
                    .iter()
                    .map(|page| page.page_number as u32)
                    .collect::<Vec<_>>();
                stages::screenshots(analysis_document, Some(&page_numbers), &screenshot_options)?
            } else {
                Vec::new()
            };
            // Learned table model: units and ruling lines need the open page (PDFium isn't
            // thread-safe), so they are built here and joined with projection signals later.
            let t_tin = web_time::Instant::now();
            let mut table_inputs = Vec::new();
            if let Some(net) = table_net {
                table_inputs =
                    stages::layout_inputs(analysis_document, &pages, net, !defer_table_inputs);
            }
            if !table_inputs.is_empty() {
                log(&format!(
                    "[liteparse] table inputs: {:.1}ms",
                    t_tin.elapsed().as_secs_f64() * 1000.0
                ));
            }
            // Close the documents before handing out the input they read from.
            drop((pristine_document, document));
            #[cfg(target_arch = "wasm32")]
            let repaired_input: Option<crate::types::PdfInput> = None;
            // `lib` is dropped here, releasing the PDFium lock.
            (
                pages,
                page_errors,
                total_pages,
                outline,
                images,
                screenshots,
                image_error_count,
                complexity,
                form_type,
                creator,
                producer,
                doc_meta,
                xfa_packets,
                ocr_render_options,
                repaired_input,
                table_inputs,
                defer_table_inputs,
            )
        };
        let mut pages = pages;
        #[cfg(target_arch = "wasm32")]
        let mut projected_previews = std::collections::HashMap::new();
        // OCR previews project their pages during the OCR loop and the final result reuses
        // those projections, so the layout model's projection signals must be recorded from
        // here on (collection only records). Without them an OCR page gets no layout model.
        #[cfg(target_arch = "wasm32")]
        let _preview_signals =
            (on_ocr_page.is_some() && !table_inputs.is_empty()).then(PreviewSignals::start);
        let t1 = web_time::Instant::now();

        if let Some(engine) = ocr_engine {
            let render_options = ocr_render_options;
            let ocr_input = repaired_input.as_ref().unwrap_or(validated_input);
            let mut scan_start = 0usize;
            let mut ocr_tasks =
                stages::OcrWindow::new(engine, &self.config.ocr_language, self.config.num_workers)
                    .with_tiling(self.config.ocr_tiling);
            // Deferred table-input renders: inputs before `table_next` have theirs.
            let deferred_net = table_net.filter(|_| defer_table_inputs);
            let mut table_next = 0usize;
            let mut t_tin = std::time::Duration::ZERO;
            #[cfg(target_arch = "wasm32")]
            let mut preview_merge = on_ocr_page.map(|_| {
                let indices: std::collections::HashMap<_, _> = pages
                    .iter()
                    .enumerate()
                    .map(|(index, page)| (page.page_number, index))
                    .collect();
                (stages::OcrMergeState::default(), indices)
            });
            loop {
                // Reap completions before deciding whether to render so every
                // available slot can be refilled immediately.
                ocr_tasks.complete_ready();

                #[cfg(target_arch = "wasm32")]
                if let Some((merge, indices)) = preview_merge.as_mut() {
                    for outcome in ocr_tasks.take_completed() {
                        let succeeded = outcome.error.is_none();
                        let index = *indices.get(&outcome.page_number).ok_or_else(|| {
                            LiteParseError::Other(format!(
                                "No page for OCR outcome {}",
                                outcome.page_number
                            ))
                        })?;
                        let page = &mut pages[index];
                        merge.merge(
                            std::slice::from_mut(page),
                            vec![outcome],
                            self.config.effective_emit_word_boxes(),
                        )?;
                        if succeeded && let Some(callback) = on_ocr_page {
                            // The scan has passed this page; move its data instead of retaining a raw copy.
                            let raw = std::mem::replace(
                                page,
                                Page {
                                    page_number: page.page_number,
                                    page_width: page.page_width,
                                    page_height: page.page_height,
                                    ..Default::default()
                                },
                            );
                            let mut preview = vec![raw];
                            stages::apply_content_filters(&mut preview, &self.content_filters());
                            // the page is moved out of `pages` here, so mark its layout input
                            // now rather than with the other pages after OCR
                            stages::mark_ocr_layout_inputs(&preview, &mut table_inputs);
                            let preview = self.project(preview).pop().expect("one projected page");
                            // Final pages are rotated back after layout; give the
                            // callback the same output frame without touching the
                            // stored (still upright) preview.
                            if preview.ocr_deskew.is_some() || preview.auto_upright_turns != 0 {
                                let mut shown = [preview.clone()];
                                stages::rotate_back_ocr_deskew(&mut shown);
                                callback(&shown[0])?;
                            } else {
                                callback(&preview)?;
                            }
                            projected_previews.insert(preview.page_number, preview);
                        }
                    }
                }

                if scan_start >= pages.len() || ocr_tasks.available_capacity() == 0 {
                    // About to wait on recognition: first render the table inputs of the pages
                    // the OCR scan has passed, while the recognitions run.
                    let passed = scan_start
                        .checked_sub(1)
                        .map_or(0, |i| pages[i].page_number);
                    let upto = table_next
                        + table_inputs[table_next..]
                            .iter()
                            .take_while(|(n, _)| *n <= passed)
                            .count();
                    if let Some(net) = deferred_net
                        && table_next < upto
                    {
                        let t = web_time::Instant::now();
                        {
                            let lib = Library::init();
                            let document = self.open_document(&lib, ocr_input, password)?;
                            stages::attach_layout_renders(
                                &document,
                                &mut table_inputs[table_next..upto],
                                net,
                            );
                        }
                        table_next = upto;
                        t_tin += t.elapsed();
                        continue;
                    }
                    if !ocr_tasks.complete_one().await {
                        break;
                    }
                    continue;
                }

                // Open the document for one render round that fills the available
                // slots. Drop the document and library before awaiting OCR.
                // On native targets, this releases the process-wide PDFium lock.
                let (rendered, next_start) = {
                    let lib = Library::init();
                    let document = self.open_document(&lib, ocr_input, password)?;
                    ocr_tasks.render_next(&document, &pages, scan_start, &render_options)?
                };
                scan_start = next_start;
                for raster in rendered {
                    ocr_tasks.submit(raster).await;
                }
            }
            if deferred_net.is_some() && !table_inputs.is_empty() {
                log(&format!(
                    "[liteparse] table renders: {:.1}ms (during OCR)",
                    t_tin.as_secs_f64() * 1000.0
                ));
            }

            // Merge once, after every page has been recognized:
            // `ocr_failure_fatal` only applies when *every* OCR task failed,
            // which can't be decided from a single page's outcome.
            // With previews, outcomes were drained above; check their state below.
            ocr_tasks
                .finish_and_merge(
                    &mut pages,
                    self.config.ocr_failure_fatal,
                    self.config.effective_emit_word_boxes(),
                )
                .await?;
            #[cfg(target_arch = "wasm32")]
            if let Some((merge, _)) = preview_merge {
                merge.finish(self.config.ocr_failure_fatal)?;
            }
        }
        let t_ocr = web_time::Instant::now();
        log(&format!(
            "[liteparse] ocr: {:.1}ms",
            t_ocr.duration_since(t1).as_secs_f64() * 1000.0
        ));

        // Caller-requested content filters (page-region crop, diagonal-text
        // removal). Runs after OCR merge so it also drops OCR text outside the
        // crop region, and before projection so filtered items never surface.
        stages::apply_content_filters(&mut pages, &self.content_filters());

        stages::mark_ocr_layout_inputs(&pages, &mut table_inputs);

        // Grid projection (keeping per-item projection signals for the table model)
        if !table_inputs.is_empty() {
            crate::projection::collect_signals(true);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let mut parsed_pages = self.project(pages);
        #[cfg(target_arch = "wasm32")]
        let mut parsed_pages = if projected_previews.is_empty() {
            self.project(pages)
        } else {
            pages
                .into_iter()
                .map(|page| {
                    projected_previews
                        .remove(&page.page_number)
                        .unwrap_or_else(|| {
                            self.project(vec![page]).pop().expect("one projected page")
                        })
                })
                .collect::<Vec<_>>()
        };
        if !table_inputs.is_empty() {
            crate::projection::collect_signals(false);
            let signals = crate::projection::take_signals();
            let t_tm = web_time::Instant::now();
            if let Some(net) = table_net {
                stages::run_layout_model(
                    net,
                    &mut parsed_pages,
                    &table_inputs,
                    &signals,
                    self.config.num_workers,
                );
            }
            log(&format!(
                "[liteparse] table model: {:.1}ms over {} pages",
                t_tm.elapsed().as_secs_f64() * 1000.0,
                table_inputs.len()
            ));
        }

        // Attach per-page complexity signals, including the layout signals
        // that need the projected page (same as `is_complex()` reports).
        // Matched by page number, not position: a tolerant parse may have no
        // stats for a page whose complexity pass failed.
        let mut complexity = complexity.into_iter().peekable();
        for page in parsed_pages.iter_mut() {
            let Some(mut stats) = complexity.next_if(|stats| stats.page_number == page.page_number)
            else {
                continue;
            };
            stats.layout = Some(stages::layout_complexity(page));
            page.complexity = Some(stats);
        }
        let t2 = web_time::Instant::now();
        log(&format!(
            "[liteparse] project: {:.1}ms",
            t2.duration_since(t_ocr).as_secs_f64() * 1000.0
        ));

        let laid_out = apply_layout(self, &mut parsed_pages, &outline);
        let mut full_text = if let Some(md) = laid_out {
            let t3 = web_time::Instant::now();
            log(&format!(
                "[liteparse] markdown: {:.1}ms",
                t3.duration_since(t2).as_secs_f64() * 1000.0
            ));
            md
        } else {
            parsed_pages
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        if self.config.output_format == crate::config::OutputFormat::Markdown {
            stages::canonicalize_image_refs(&mut parsed_pages, &mut full_text, &images);
        }
        // Last geometry stage: projection and layout ran on upright OCR items.
        stages::rotate_back_ocr_deskew(&mut parsed_pages);

        let total = web_time::Instant::now().duration_since(t0).as_secs_f64() * 1000.0;
        log(&format!("[liteparse] total: {:.1}ms", total));

        #[cfg(not(target_arch = "wasm32"))]
        if self.config.effective_extract_images()
            && let Some(output_dir) = self.config.image_output_dir.as_deref()
        {
            write_extracted_images(output_dir, &mut images)?;
        }

        Ok(ParseResult {
            total_pages,
            pages: parsed_pages,
            page_errors,
            text: full_text,
            outline,
            images,
            screenshots,
            image_error_count,
            form_type,
            creator,
            producer,
            doc_meta,
            xfa_packets,
        })
    }

    /// Parse from pre-extracted pages, skipping PDFium text extraction.
    ///
    /// The caller supplies `Page`s already populated with text items (and,
    /// optionally, graphics / struct nodes / image refs) in viewport space
    /// (top-left origin, 72 DPI). This runs only grid projection and the
    /// configured output formatter, so it touches neither PDFium nor OCR and
    /// is fully synchronous. Used when an external extractor (e.g. with its
    /// own font-recovery pipeline) owns text extraction.
    /// Markdown output and layout blocks keep emphasis and super/subscript runs apart; plain
    /// text and JSON keep such runs inside their word, as the text grid was always built.
    /// Blocks follow markdown so `extract_blocks` reports the same blocks under every format.
    fn style_runs(&self) -> bool {
        self.config.output_format == crate::config::OutputFormat::Markdown
            || self.config.extract_blocks
    }

    /// Grid projection (see [`Self::style_runs`]).
    fn project(&self, pages: Vec<Page>) -> Vec<ParsedPage> {
        if self.style_runs() {
            stages::project_for_markdown(pages)
        } else {
            stages::project(pages)
        }
    }

    pub fn parse_from_pages(&self, pages: Vec<Page>, outline: Vec<OutlineTarget>) -> ParseResult {
        let total_pages = pages.len().min(u32::MAX as usize) as u32;
        let mut parsed_pages = self.project(pages);

        let full_text = if let Some(md) = apply_layout(self, &mut parsed_pages, &outline) {
            md
        } else {
            parsed_pages
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        };

        ParseResult {
            total_pages,
            pages: parsed_pages,
            page_errors: Vec::new(),
            text: full_text,
            outline,
            images: Vec::new(),
            screenshots: Vec::new(),
            image_error_count: 0,
            form_type: None,
            creator: None,
            producer: None,
            doc_meta: None,
            xfa_packets: None,
        }
    }

    /// Page selection for `parse_from_blocks`: `target_pages` filters by
    /// 1-based page number, then `max_pages` truncates. Returns the aligned
    /// `(pages, page_blocks, page_stats)` triple plus whether any filtering
    /// occurred — the caller drops the doc-level `all_blocks` when it did.
    fn select_block_pages(
        &self,
        pages: Vec<Page>,
        page_blocks: Vec<Vec<stages::PositionedBlock>>,
        complexity: Vec<Option<stages::PageComplexityStats>>,
    ) -> Result<
        (
            Vec<Page>,
            Vec<Vec<stages::PositionedBlock>>,
            Vec<Option<stages::PageComplexityStats>>,
            bool,
        ),
        LiteParseError,
    > {
        let mut selected: Vec<((Page, Vec<stages::PositionedBlock>), _)> =
            pages.into_iter().zip(page_blocks).zip(complexity).collect();
        let mut page_filtered = false;
        if let Some(targets) = self.resolve_target_pages()? {
            let keep: std::collections::HashSet<usize> =
                targets.iter().map(|p| *p as usize).collect();
            selected.retain(|((p, _), _)| keep.contains(&p.page_number));
            page_filtered = true;
        }
        if selected.len() > self.config.max_pages {
            selected.truncate(self.config.max_pages);
            page_filtered = true;
        }
        let mut pages = Vec::with_capacity(selected.len());
        let mut page_blocks = Vec::with_capacity(selected.len());
        let mut page_stats = Vec::with_capacity(selected.len());
        for ((p, b), s) in selected {
            pages.push(p);
            page_blocks.push(b);
            page_stats.push(s);
        }
        Ok((pages, page_blocks, page_stats, page_filtered))
    }

    /// Build the output directly from blocks: the caller owns block-level
    /// structure (headings, lists, tables, merged cells) alongside the text
    /// items, so per-page markdown renders from the block model with
    /// `render_blocks` while page `.text` still comes from grid projection
    /// over the supplied text items. Block and cell `text_item_indices` are
    /// left empty: projection reorders and merges the supplied items, so
    /// indices into them would not address the returned `text_items`.
    pub fn parse_from_blocks(
        &self,
        pages: Vec<Page>,
        page_blocks: Vec<Vec<stages::PositionedBlock>>,
        all_blocks: Option<Vec<stages::PositionedBlock>>,
        outline: Vec<OutlineTarget>,
        images: Vec<crate::types::ExtractedImage>,
        page_stats: Vec<Option<stages::PageComplexityStats>>,
    ) -> Result<ParseResult, LiteParseError> {
        // Reported before page filtering, matching every other path.
        let total_pages = pages.len().min(u32::MAX as usize) as u32;
        let (pages, page_blocks, page_stats, page_filtered) =
            self.select_block_pages(pages, page_blocks, page_stats)?;
        let all_blocks = if page_filtered { None } else { all_blocks };

        let markdown_out = self.config.output_format == crate::config::OutputFormat::Markdown;
        let mut parsed_pages = self.project(pages);
        for ((page, blocks), stats) in parsed_pages.iter_mut().zip(&page_blocks).zip(page_stats) {
            if markdown_out {
                page.markdown = stages::render_blocks(blocks);
            }
            if self.config.extract_blocks {
                let mut blocks = blocks.clone();
                blocks
                    .iter_mut()
                    .for_each(stages::PositionedBlock::clear_text_items);
                page.blocks = Some(stages::layout_blocks(page, &blocks));
            }
            page.complexity = stats;
            if !self.config.extract_content_bounds {
                page.content_bounds = None;
            }
        }

        let full_text = if markdown_out {
            match all_blocks {
                Some(blocks) => stages::render_blocks(&blocks),
                None => parsed_pages
                    .iter()
                    .map(|p| p.markdown.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n-----\n\n"),
            }
        } else {
            parsed_pages
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        };

        Ok(ParseResult {
            total_pages,
            pages: parsed_pages,
            page_errors: Vec::new(),
            text: full_text,
            outline,
            images,
            screenshots: Vec::new(),
            image_error_count: 0,
            form_type: None,
            creator: None,
            producer: None,
            doc_meta: None,
            // Office containers carry no XFA packets; `Some([])` keeps the
            // JSON shape identical to the conversion path, which also finds
            // none in a LibreOffice-produced PDF.
            xfa_packets: self.config.extract_xfa_packets.then(Vec::new),
        })
    }

    /// Generate screenshots of document pages as PNG bytes.
    ///
    /// Non-PDF files are automatically converted to PDF first (requires
    /// LibreOffice/ImageMagick on the system). Plain-text formats cannot be
    /// rendered and return a clear error.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn screenshot(
        &self,
        input: &str,
        page_numbers: Option<Vec<u32>>,
    ) -> Result<Vec<ScreenshotResult>, LiteParseError> {
        self.screenshot_input(PdfInput::Path(input.to_string()), page_numbers)
            .await
    }

    /// Generate screenshots from a file path or raw bytes.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn screenshot_input(
        &self,
        input: PdfInput,
        page_numbers: Option<Vec<u32>>,
    ) -> Result<Vec<ScreenshotResult>, LiteParseError> {
        let log = |msg: &str| {
            if !self.config.quiet {
                eprintln!("{}", msg);
            }
        };

        if let Some(kind) = self.office_kind(&input) {
            let mut request = self.office_request(page_numbers, false);
            request.screenshots = Some(native_office::ScreenshotRequest {
                dpi: self.config.effective_dpi(),
                detect_rects: self.config.detect_screenshot_rects,
            });
            return Ok(self.decode_office(kind, input, request).await?.screenshots);
        }

        let (validated_input, _guard) = conversion::resolve_pdf_input(
            input,
            self.config.password.as_deref(),
            true,
            self.config.use_libreoffice,
        )
        .await?;

        if let PdfInput::Path(ref path) = validated_input
            && !conversion::is_pdf(path)
        {
            log("[liteparse] converted input to PDF for screenshot rendering");
        }

        let lib = Library::init();
        let document =
            self.open_document(&lib, &validated_input, self.config.password.as_deref())?;
        stages::screenshots(
            &document,
            page_numbers.as_deref(),
            &self.screenshot_options(false),
        )
    }

    pub fn config(&self) -> &LiteParseConfig {
        &self.config
    }

    /// Open a document for bounded-memory batch parsing.
    ///
    /// Returns an error if `target_pages` is configured — an explicit page
    /// selection and generated batch ranges would be ambiguous together.
    pub async fn open_batch_session(
        &self,
        input: PdfInput,
        batch_size: usize,
    ) -> Result<ParseSession, LiteParseError> {
        self.validate_output_config()?;
        if self.config.target_pages.is_some() {
            return Err(LiteParseError::Config(
                "batch parsing cannot be combined with target_pages".to_string(),
            ));
        }
        if batch_size == 0 {
            return Err(LiteParseError::Config(
                "batch size must be at least 1".to_string(),
            ));
        }

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(kind) = self.office_kind(&input) {
            // The decoders lay the whole document out in one pass, so the
            // session decodes once here and hands the pages out per batch.
            let request = self.office_request(None, true);
            let decoded = self.decode_office(kind, input, request).await?;
            let total_pages = decoded.total_pages;
            return Ok(ParseSession {
                page_limit: (decoded.pages.len().min(u32::MAX as usize) as u32)
                    .min(self.config.max_pages.min(u32::MAX as usize) as u32),
                parser: self.clone(),
                source: SessionSource::Office(decoded),
                total_pages,
                outline: Vec::new(),
                next_page: 1,
                batch_size,
            });
        }

        let input = self.resolve_input(input).await?;
        // One cheap open (a few ms even for a 100 MB file — PDFium maps the
        // file and parses the xref rather than reading it) so the caller knows
        // the page count before the first batch is parsed, and so the
        // document-level bookmark walk is paid once instead of per batch.
        let (total_pages, outline) = {
            let lib = Library::init();
            let document =
                self.open_document(&lib, &input.input, self.config.password.as_deref())?;
            (
                document.page_count().max(0) as u32,
                stages::outline(&document),
            )
        };

        Ok(ParseSession {
            page_limit: total_pages.min(self.config.max_pages.min(u32::MAX as usize) as u32),
            parser: self.clone(),
            source: SessionSource::Pdf(input),
            total_pages,
            outline,
            next_page: 1,
            batch_size,
        })
    }
}

/// A document opened once and parsed in bounded page batches.
pub struct ParseSession {
    parser: LiteParse,
    source: SessionSource,
    total_pages: u32,
    /// Walked once at open. Document-level, so every batch reports the same
    /// outline, and re-walking it per batch would dominate batching overhead.
    outline: Vec<OutlineTarget>,
    /// Last source page this session will parse: `min(total_pages, max_pages)`.
    page_limit: u32,
    /// Next source page to parse, 1-based.
    next_page: u32,
    batch_size: usize,
}

/// What a [`ParseSession`] reads its batches from.
enum SessionSource {
    /// A PDF (or input converted to one), parsed per batch.
    Pdf(ResolvedInput),
    /// A Word or PowerPoint document decoded at open; batches take its pages
    /// (and their screenshots and picture positions) in order.
    #[cfg(not(target_arch = "wasm32"))]
    Office(native_office::Decoded),
}

/// One batch of pages from a [`ParseSession`].
pub struct ParseBatch {
    /// First source page in this batch, 1-based.
    pub start_page: u32,
    /// Last source page in this batch, 1-based and inclusive.
    pub end_page: u32,
    /// The pages in `start_page..=end_page`, parsed as an ordinary result.
    pub result: ParseResult,
}

impl ParseSession {
    /// Total pages in the source document, before `max_pages` or batching.
    pub fn total_pages(&self) -> u32 {
        self.total_pages
    }

    /// Parse and return the next batch, or `None` once every page within
    /// `max_pages` has been yielded.
    pub async fn next_batch(&mut self) -> Result<Option<ParseBatch>, LiteParseError> {
        if self.next_page > self.page_limit {
            return Ok(None);
        }
        let start_page = self.next_page;
        let end_page = start_page
            .saturating_add(self.batch_size.min(u32::MAX as usize) as u32 - 1)
            .min(self.page_limit);
        let targets: Vec<u32> = (start_page..=end_page).collect();

        let result = match &mut self.source {
            SessionSource::Pdf(input) => {
                self.parser
                    .parse_resolved(
                        input,
                        Some(&targets),
                        targets.len(),
                        Some(self.outline.clone()),
                        #[cfg(target_arch = "wasm32")]
                        None,
                    )
                    .await?
            }
            #[cfg(not(target_arch = "wasm32"))]
            SessionSource::Office(decoded) => {
                let n = targets.len().min(decoded.pages.len());
                let shots = decoded.screenshots.len().min(n);
                let images = decoded.image_rects.len().min(n);
                let batch = native_office::Decoded {
                    total_pages: decoded.total_pages,
                    pages: decoded.pages.drain(..n).collect(),
                    creator: decoded.creator.clone(),
                    producer: decoded.producer.clone(),
                    screenshots: decoded.screenshots.drain(..shots).collect(),
                    image_rects: decoded.image_rects.drain(..images).collect(),
                };
                self.parser.office_result(batch, Vec::new())
            }
        };

        self.next_page = end_page.saturating_add(1);
        Ok(Some(ParseBatch {
            start_page,
            end_page,
            result,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Page, TextItem};

    /// The skewed invoice scan of issue #719, replayed from its OCR detections:
    /// deskewed, the amounts line up with their labels and nothing crosses the
    /// gap left of them, which must not split them off as a column.
    #[test]
    fn skewed_invoice_keeps_amounts_in_their_tables() {
        use crate::ocr_merge::{PageOcrOutcome, merge_ocr_results};

        let mut page = page_with_text_metadata();
        page.text_items.clear();
        (page.page_width, page.page_height) = (595.68, 841.92);
        let mut pages = vec![page];
        let outcome = PageOcrOutcome {
            page_number: 1,
            dpi: 150.0,
            has_native_text: false,
            image_rects: Vec::new(),
            replace_native: false,
            results: serde_json::from_str(include_str!(
                "../tests/fixtures/skewed_invoice_ocr.json"
            ))
            .unwrap(),
            error: None,
        };
        merge_ocr_results(&mut pages, vec![outcome], false, true).unwrap();
        assert!(pages[0].ocr_deskew.is_some());
        let parser = LiteParse::new(LiteParseConfig {
            output_format: crate::config::OutputFormat::Markdown,
            ..Default::default()
        });
        let md = parser.parse_from_pages(pages, vec![]).pages[0]
            .markdown
            .clone();
        for row in [
            "| Pos | Our item code | Description | Qty Unit | Unit price | Amount |",
            "| 10 | NW-DESK-120 | Office desk 120x80, flat packed | 3 pcs | 100,00 | 300,00 |",
            "| Net amount | 300,00 EUR |",
            "| VAT 21% | 63,00 EUR |",
            "| Total to pay | 363,00 EUR |",
        ] {
            assert!(md.contains(row), "missing {row:?} in\n{md}");
        }
    }

    fn page_with_text_metadata() -> Page {
        Page {
            ocr_deskew: None,
            auto_upright_turns: 0,
            page_number: 1,
            page_label: None,
            page_width: 100.0,
            page_height: 100.0,
            content_bounds: None,
            text_items: vec![TextItem {
                text: "hello".into(),
                width: 20.0,
                height: 10.0,
                font_name: Some("Helvetica".into()),
                font_size: Some(10.0),
                font_height: Some(10.0),
                font_ascent: Some(8.0),
                font_descent: Some(-2.0),
                font_weight: Some(700),
                text_width: Some(19.0),
                font_is_buggy: true,
                mcid: Some(3),
                fill_color: Some("ff112233".into()),
                stroke_color: Some("ff445566".into()),
                char_codes: vec![104, 101, 108, 108, 111],
                trailing_space_generated: true,
                ..Default::default()
            }],
            graphics: vec![],
            vector_graphics: None,
            struct_nodes: vec![],
            image_refs: vec![],
            annotations: None,
            form_fields: None,
            structure_tree: None,
        }
    }

    /// On a deskewed scan, measured word boxes without quads come back, after
    /// projection and the rotate-back, as the rects the OCR engine measured.
    #[test]
    fn deskewed_ocr_word_boxes_come_back_as_measured() {
        use crate::ocr::{OcrResult, OcrWord};
        use crate::ocr_merge::{PageOcrOutcome, merge_ocr_results};
        // Pixels `a..b` along a 30 px tall line from `(x, y)`, tilted 5° (y down).
        let (sin, cos) = 5f32.to_radians().sin_cos();
        let quad = |x: f32, y: f32, a: f32, b: f32| {
            [(a, 0.0), (b, 0.0), (b, 30.0), (a, 30.0)]
                .map(|(u, v)| [x + u * cos - v * sin, y + u * sin + v * cos])
        };
        let bounds = |q: [[f32; 2]; 4]| {
            let xs = q.map(|p| p[0]);
            let ys = q.map(|p| p[1]);
            let min = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
            let max = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
            [min(xs), min(ys), max(xs), max(ys)]
        };
        let line = |y: f32, text: &str, words: Vec<OcrWord>| OcrResult {
            text: text.into(),
            bbox: bounds(quad(100.0, y, 0.0, 800.0)),
            confidence: 0.9,
            polygon: Some(quad(100.0, y, 0.0, 800.0)),
            rotation: None,
            words,
            faint: false,
        };
        let measured = vec![
            OcrWord {
                text: "Invoice".into(),
                bbox: bounds(quad(100.0, 200.0, 0.0, 300.0)),
            },
            OcrWord {
                text: "total".into(),
                bbox: bounds(quad(100.0, 200.0, 400.0, 700.0)),
            },
        ];
        let outcome = PageOcrOutcome {
            page_number: 1,
            dpi: 144.0,
            has_native_text: false,
            image_rects: Vec::new(),
            replace_native: false,
            results: vec![
                line(200.0, "Invoice total", measured.clone()),
                line(400.0, "Second line of text", Vec::new()),
                line(600.0, "Third line of text", Vec::new()),
            ],
            error: None,
        };
        let mut page = page_with_text_metadata();
        page.text_items.clear();
        (page.page_width, page.page_height) = (612.0, 792.0);
        let mut pages = vec![page];
        merge_ocr_results(&mut pages, vec![outcome], false, true).unwrap();
        pages[0].ocr_deskew.expect("three 5° lines deskew the page");
        let mut parsed = stages::project(pages);
        stages::rotate_back_ocr_deskew(&mut parsed);

        let got: Vec<(String, [f32; 4])> = parsed[0]
            .text_items
            .iter()
            .flat_map(|i| &i.words)
            .filter(|w| w.text == "Invoice" || w.text == "total")
            .map(|w| (w.text.clone(), [w.x, w.y, w.x + w.width, w.y + w.height]))
            .collect();
        // An unmeasured line's one word box comes back with its item's box.
        let close = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        for item in parsed[0]
            .text_items
            .iter()
            .filter(|i| i.text.ends_with("of text"))
        {
            let w = &item.words[0];
            assert!(
                close(
                    [w.x, w.y, w.width, w.height],
                    [item.x, item.y, item.width, item.height]
                ),
                "{}: {w:?} vs item {:?}",
                item.text,
                [item.x, item.y, item.width, item.height]
            );
        }
        assert_eq!(got.len(), 2, "{got:?}");
        for ((text, rect), want) in got.iter().zip(&measured) {
            assert_eq!(text, &want.text);
            let points = want.bbox.map(|v| v / 2.0);
            assert!(close(*rect, points), "{text}: {rect:?} != {points:?}");
        }
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn test_new_stores_config() {
        let mut cfg = LiteParseConfig::default();
        cfg.ocr_enabled = false;
        cfg.max_pages = 7;
        let lp = LiteParse::new(cfg);
        assert!(!lp.config().ocr_enabled);
        assert_eq!(lp.config().max_pages, 7);
    }

    #[test]
    fn parse_from_pages_preserves_internal_text_metadata() {
        let result = LiteParse::new(LiteParseConfig::default())
            .parse_from_pages(vec![page_with_text_metadata()], vec![]);
        let item = &result.pages[0].text_items[0];
        assert_eq!(item.font_name.as_deref(), Some("Helvetica"));
        assert_eq!(item.font_size, Some(10.0));
        assert_eq!(item.font_height, Some(10.0));
        assert_eq!(item.font_ascent, Some(8.0));
        assert_eq!(item.font_descent, Some(-2.0));
        assert_eq!(item.font_weight, Some(700));
        assert_eq!(item.text_width, Some(19.0));
        assert!(item.font_is_buggy);
        assert_eq!(item.mcid, Some(3));
        assert_eq!(item.fill_color.as_deref(), Some("ff112233"));
        assert_eq!(item.stroke_color.as_deref(), Some("ff445566"));
        assert_eq!(item.char_codes, vec![104, 101, 108, 108, 111]);
        assert!(item.trailing_space_generated);
    }

    /// `parse_from_blocks`: markdown comes from the block model, page text
    /// from grid projection over the text items, and the doc-level markdown
    /// renders from `all_blocks` rather than a page join.
    #[test]
    fn parse_from_blocks_renders_blocks_and_projects_text() {
        use crate::markdown_layout::{Block, PositionedBlock};

        let blocks = vec![PositionedBlock::unlocated(Block::Heading {
            level: 1,
            text: "hello".into(),
        })];
        let result = LiteParse::new(LiteParseConfig {
            output_format: crate::config::OutputFormat::Markdown,
            ..Default::default()
        })
        .parse_from_blocks(
            vec![page_with_text_metadata()],
            vec![blocks.clone()],
            Some(blocks),
            vec![],
            vec![],
            vec![None],
        )
        .expect("no page filter configured");
        assert_eq!(result.pages.len(), 1);
        assert_eq!(result.pages[0].markdown, "# hello");
        assert_eq!(result.text, "# hello");
        // Projection, not a reading-order join: the projected page text
        // carries the item's text content.
        assert!(result.pages[0].text.contains("hello"));
    }

    /// Supplied indices address the supplied items, which projection
    /// reorders, so they are not reported.
    #[test]
    fn parse_from_blocks_drops_supplied_item_indices() {
        use crate::markdown_layout::{Block, Cell, PositionedBlock};

        let mut page = page_with_text_metadata();
        page.page_width = 612.0;
        page.page_height = 792.0;
        let cell = Cell {
            text_item_indices: vec![0],
            ..Cell::from("hello")
        };
        let blocks = vec![PositionedBlock::sourced(
            Block::Table {
                header: None,
                rows: vec![vec![cell]],
            },
            None,
            vec![0],
        )];
        let result = LiteParse::new(LiteParseConfig {
            extract_blocks: true,
            ..Default::default()
        })
        .parse_from_blocks(vec![page], vec![blocks], None, vec![], vec![], vec![None])
        .expect("no page filter configured");
        let block = &result.pages[0].blocks.as_ref().unwrap()[0];
        assert!(block.text_item_indices.is_empty());
        assert!(
            block.rows.as_ref().unwrap()[0][0]
                .text_item_indices
                .is_empty()
        );
    }

    /// Page filtering drops `all_blocks` (a doc-level render would leak
    /// filtered pages' content) and falls back to joining survivors.
    #[test]
    fn parse_from_blocks_page_filter_drops_all_blocks() {
        use crate::markdown_layout::{Block, PositionedBlock};

        let mut p2 = page_with_text_metadata();
        p2.page_number = 2;
        p2.text_items[0].text = "world".into();
        let b1 = vec![PositionedBlock::unlocated(Block::Heading {
            level: 1,
            text: "hello".into(),
        })];
        let b2 = vec![PositionedBlock::unlocated(Block::Heading {
            level: 1,
            text: "world".into(),
        })];
        let all = b1.iter().chain(&b2).cloned().collect::<Vec<_>>();
        let result = LiteParse::new(LiteParseConfig {
            output_format: crate::config::OutputFormat::Markdown,
            target_pages: Some("2".into()),
            ..Default::default()
        })
        .parse_from_blocks(
            vec![page_with_text_metadata(), p2],
            vec![b1, b2],
            Some(all),
            vec![],
            vec![],
            vec![None, None],
        )
        .expect("valid page filter");
        assert_eq!(result.pages.len(), 1);
        assert_eq!(result.pages[0].page_number, 2);
        assert_eq!(result.text, "# world");
    }

    #[test]
    fn image_extraction_is_opt_in_but_embed_mode_implies_it() {
        let default = LiteParseConfig::default();
        assert!(!default.effective_extract_images());

        // `image_mode = embed` predates `extract_images` and must keep
        // extracting bytes for existing callers.
        let embed = LiteParseConfig {
            image_mode: crate::config::ImageMode::Embed,
            ..Default::default()
        };
        assert!(embed.effective_extract_images());

        let explicit = LiteParseConfig {
            extract_images: true,
            ..Default::default()
        };
        assert!(explicit.effective_extract_images());
    }

    #[test]
    fn image_output_dir_requires_image_extraction() {
        let parser = LiteParse::new(LiteParseConfig {
            image_output_dir: Some("images".into()),
            ..Default::default()
        });
        assert_eq!(
            parser.validate_output_config().unwrap_err().to_string(),
            "invalid config: image_output_dir requires extract_images = true (or image_mode = embed)"
        );

        let embed = LiteParse::new(LiteParseConfig {
            image_mode: crate::config::ImageMode::Embed,
            image_output_dir: Some("images".into()),
            ..Default::default()
        });
        assert!(embed.validate_output_config().is_ok());
    }

    #[test]
    fn image_output_writes_duplicates_from_canonical_bytes() {
        fn image(id: &str, duplicate_of: Option<&str>, bytes: &[u8]) -> ExtractedImage {
            ExtractedImage {
                id: id.into(),
                name: format!("img_{id}.png"),
                path: None,
                page: 1,
                bbox: crate::types::Rect::default(),
                width: 2,
                height: 2,
                rotation: 0.0,
                format: "png".into(),
                duplicate_of: duplicate_of.map(str::to_owned),
                bytes: std::sync::Arc::new(bytes.to_vec()),
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut images = vec![
            image("p1_1", None, b"canonical"),
            image("p2_1", Some("p1_1"), b"canonical"),
        ];
        write_extracted_images(dir.path().to_str().unwrap(), &mut images).unwrap();

        // Platform contract: one file on disk; the duplicate keeps its own
        // placement `name` but shares the canonical file's `path`.
        assert_eq!(images[0].name, "img_p1_1.png");
        assert_eq!(images[1].name, "img_p2_1.png");
        assert_eq!(images[0].path, images[1].path);
        assert_eq!(
            std::fs::read(images[0].path.as_ref().unwrap()).unwrap(),
            b"canonical"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn duplicate_image_markdown_refs_are_rewritten_to_canonical() {
        fn image(id: &str, format: &str, duplicate_of: Option<&str>) -> ExtractedImage {
            ExtractedImage {
                id: id.into(),
                name: format!("img_{id}.{format}"),
                path: None,
                page: 1,
                bbox: crate::types::Rect::default(),
                width: 2,
                height: 2,
                rotation: 0.0,
                format: format.into(),
                duplicate_of: duplicate_of.map(str::to_owned),
                bytes: std::sync::Arc::new(Vec::new()),
            }
        }

        let mut pages = vec![ParsedPage {
            page_number: 1,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text: String::new(),
            markdown: "intro\n\n![](img_p2_1.jpg)\n\noutro".into(),
            text_items: vec![],
            projected_lines: vec![],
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
        }];
        let mut full_text = pages[0].markdown.clone();
        let images = vec![
            image("p1_1", "jpg", None),
            image("p2_1", "jpg", Some("p1_1")),
        ];

        stages::canonicalize_image_refs(&mut pages, &mut full_text, &images);

        // The duplicate's ref now points at the canonical file; canonical
        // refs and surrounding text are untouched.
        assert_eq!(pages[0].markdown, "intro\n\n![](img_p1_1.jpg)\n\noutro");
        assert_eq!(full_text, pages[0].markdown);
    }

    /// A non-PDF source is converted exactly once, when the session opens:
    /// the converted temporary PDF outlives every batch and is only removed
    /// when the session is dropped. Lives here rather than in the integration
    /// tests because it asserts against [`ResolvedInput`] internals.
    #[tokio::test]
    #[serial_test::serial]
    async fn test_batch_session_owns_converted_source_for_its_lifetime() {
        if std::env::var("SKIP_INTEGRATION_TESTS").as_deref() == Ok("yes") {
            return;
        }
        let parser = LiteParse::new(LiteParseConfig {
            ocr_enabled: false,
            quiet: true,
            ..LiteParseConfig::default()
        });
        let mut session = parser
            .open_batch_session(
                PdfInput::Path("../../integration_tests_data/receipt.png".to_string()),
                1,
            )
            .await
            .expect("should convert and open a .png");

        let SessionSource::Pdf(input) = &session.source else {
            panic!("an image should resolve to a converted PDF");
        };
        assert!(input.is_converted());
        let converted_path = match &input.input {
            PdfInput::Path(p) => p.clone(),
            PdfInput::Bytes(_) => panic!("a converted image should resolve to a temp file path"),
        };

        let mut pages = 0;
        while let Some(batch) = session.next_batch().await.expect("batch should parse") {
            pages += batch.result.pages.len();
            assert!(
                std::path::Path::new(&converted_path).exists(),
                "converted temp PDF should outlive every batch — a missing file \
                 would mean it was re-resolved or cleaned up per batch"
            );
        }
        assert_eq!(pages, 1);

        drop(session);
        assert!(
            !std::path::Path::new(&converted_path).exists(),
            "dropping the session should clean up the converted temp PDF"
        );
    }

    /// Word and PowerPoint input goes to the native decoders unless the
    /// legacy LibreOffice path is asked for; the converter refuses those
    /// formats unless it is.
    #[tokio::test]
    async fn test_office_routing_follows_use_libreoffice() {
        let input = PdfInput::Path("deck.pptx".to_string());
        let native = LiteParse::new(LiteParseConfig::default());
        assert_eq!(
            native.office_kind(&input),
            Some(native_office::Kind::Presentation)
        );
        let legacy = LiteParse::new(LiteParseConfig {
            use_libreoffice: true,
            ..LiteParseConfig::default()
        });
        assert_eq!(legacy.office_kind(&input), None);
        let refused = conversion::resolve_pdf_input(input, None, false, false).await;
        assert!(matches!(refused, Err(LiteParseError::Conversion(m)) if m.contains("natively")));
    }

    /// Word input is decoded natively once, when the session opens, and
    /// batches hand out its pages in order; nothing is converted to PDF.
    #[tokio::test]
    async fn test_batch_session_decodes_word_natively() {
        let parser = LiteParse::new(LiteParseConfig {
            ocr_enabled: false,
            quiet: true,
            ..LiteParseConfig::default()
        });
        let mut session = parser
            .open_batch_session(
                PdfInput::Path("../../integration_tests_data/sample3.doc".to_string()),
                1,
            )
            .await
            .expect("should decode and open a .doc");
        assert!(matches!(session.source, SessionSource::Office(_)));
        // The page count depends on the fonts installed (layout measures
        // text with system fonts), so only require a multi-page document.
        let total = session.total_pages();
        assert!(total >= 2, "expected a multi-page document, got {total}");

        let mut numbers = Vec::new();
        while let Some(batch) = session.next_batch().await.expect("batch should parse") {
            assert_eq!(batch.start_page, batch.end_page);
            assert_eq!(batch.result.pages.len(), 1);
            assert!(batch.result.text.contains(char::is_alphanumeric));
            numbers.push(batch.result.pages[0].page_number);
        }
        assert_eq!(numbers, (1..=total as usize).collect::<Vec<_>>());
    }
}
