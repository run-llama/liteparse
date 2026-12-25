use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Built-in OCR engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OcrBackend {
    /// Tesseract, compiled in (the `tesseract` feature).
    #[default]
    Tesseract,
    /// LiteParse's own OCR models on ONNX Runtime (the `ocria-nano` feature); the models are
    /// downloaded once with `lit models pull ocria-nano`.
    OcriaNano,
}

impl std::str::FromStr for OcrBackend {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "tesseract" => Ok(OcrBackend::Tesseract),
            "ocria-nano" | "ocria_nano" => Ok(OcrBackend::OcriaNano),
            other => Err(format!(
                "unknown OCR backend {other:?} (expected tesseract or ocria-nano)"
            )),
        }
    }
}

/// How page screenshots are returned in `ScreenshotResult::image_bytes`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotFormat {
    /// PNG file bytes.
    #[default]
    Png,
    /// Uncompressed pixels, described by `ScreenshotResult::stride` and
    /// `ScreenshotResult::pixel_format`. Skips the PNG encode.
    Raw,
}

impl ScreenshotFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ScreenshotFormat::Png => "png",
            ScreenshotFormat::Raw => "raw",
        }
    }
}

impl std::str::FromStr for ScreenshotFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "png" => Ok(ScreenshotFormat::Png),
            "raw" => Ok(ScreenshotFormat::Raw),
            other => Err(format!(
                "unknown screenshot format {other:?} (expected png or raw)"
            )),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Configuration for LiteParse document parsing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiteParseConfig {
    /// OCR language code (Tesseract format: "eng", "fra", "deu", etc.).
    pub ocr_language: String,
    /// Whether OCR is enabled. When true, runs on text-sparse pages and embedded images.
    pub ocr_enabled: bool,
    /// Existing full-page images to use instead of rendering for OCR, keyed by
    /// 1-based document page number (also with target pages and batch parsing).
    /// Missing entries use the normal renderer. Images do not force OCR or
    /// replace requested screenshot outputs. Values are local image paths;
    /// DPI is derived from image dimensions and the PDF page size.
    /// Images must cover the full corrected viewport, including `/Rotate` and
    /// `page_orientation_corrections`, with matching content/form appearances.
    /// Cropped, deskewed or stretched images are unsupported. Paths are read
    /// lazily and must remain available until parsing finishes.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub ocr_page_images: HashMap<u32, String>,
    /// HTTP OCR server URL (uses Tesseract if not provided)
    pub ocr_server_url: Option<String>,
    /// Extra HTTP headers sent with every request to `ocr_server_url`, as
    /// `(name, value)` pairs. Use for auth, e.g. `("Authorization", "Bearer …")`.
    /// Ignored when `ocr_server_url` is None.
    pub ocr_server_headers: Vec<(String, String)>,
    /// Form fields sent as-is with every request to `ocr_server_url`, next to
    /// `file` and `language` (a `language` entry here replaces it). LiteParse
    /// adds no other field, so the caller owns flags such as
    /// `correct_rotation` or `return_word_boxes`. Default empty.
    #[serde(default)]
    pub ocr_request_fields: HashMap<String, String>,
    /// Per-page form fields, keyed by 1-based page number, merged over
    /// `ocr_request_fields` for that page's request. Default empty.
    #[serde(default)]
    pub ocr_page_request_fields: HashMap<u32, HashMap<String, String>>,
    /// Path to tessdata directory. Falls back to TESSDATA_PREFIX env var if not set.
    pub tessdata_path: Option<String>,
    /// Built-in OCR engine, used when no `ocr_server_url` is set. `None` picks ocria-nano when
    /// its package is installed (`lit models pull ocria-nano`), else Tesseract.
    #[serde(default)]
    pub ocr_backend: Option<OcrBackend>,
    /// Let ocria-nano read large pages of dense small text (newspapers, gazettes) in overlapping
    /// tiles at full resolution. Slower on those pages (about 2.5x); other pages are unaffected.
    /// Default `false` while it is evaluated.
    #[serde(default)]
    pub ocr_tiling: bool,
    /// Maximum number of pages to parse.
    pub max_pages: usize,
    /// Specific pages to parse (e.g., "1-5,10,15-20"). None means all pages.
    pub target_pages: Option<String>,
    /// Render parsed pages and return them in `ParseResult.screenshots`, in
    /// `screenshot_format`. Default `false`; the payloads can be large.
    #[serde(default)]
    pub extract_screenshots: bool,
    /// Format of page screenshots, from `extract_screenshots` and
    /// `LiteParse::screenshot`. Default PNG; `Raw` returns the pixels without
    /// encoding them (4 bytes per pixel: about 15 MB for an A4 page at 200 DPI).
    #[serde(default)]
    pub screenshot_format: ScreenshotFormat,
    /// Continue parsing after a page-level PDFium extraction failure and
    /// report it in `ParseResult.page_errors`. Default `false` preserves the
    /// fail-fast behavior. Document-open and document-level failures remain
    /// fatal regardless of this setting.
    #[serde(default)]
    pub continue_on_page_error: bool,
    /// DPI for rendering pages (used for OCR and screenshots). `None`: 250 when ocria-nano
    /// does the OCR (its models need it for small print), 150 otherwise.
    #[serde(default)]
    pub dpi: Option<f32>,
    /// Output format.
    pub output_format: OutputFormat,
    /// Keep very small text that would normally be filtered out.
    pub preserve_very_small_text: bool,
    /// Fold typographic quotes and dashes to ASCII in native PDF text. Default true.
    #[serde(default = "default_true")]
    pub normalize_punctuation: bool,
    /// Password for encrypted/protected documents.
    pub password: Option<String>,
    /// Suppress progress output.
    pub quiet: bool,
    /// Number of concurrent OCR workers. Defaults to (number of CPU cores - 1), minimum 1.
    pub num_workers: usize,
    /// Controls how raster image references are surfaced in markdown output.
    /// This does not enable embedded-image extraction.
    pub image_mode: ImageMode,
    /// Extract embedded image bytes and metadata into `ParseResult.images`.
    /// Defaults to false. `ImageMode::Embed` also enables extraction for
    /// backwards compatibility (see [`LiteParseConfig::effective_extract_images`]).
    pub extract_images: bool,
    /// Directory where extracted embedded images are written. Requires
    /// `extract_images` to be true.
    pub image_output_dir: Option<String>,
    /// Extract hyperlink annotations and render them as `[text](url)` in
    /// markdown output. Default on. Disable for benchmark parity with
    /// plain-text ground truth (the GT corpora never use link syntax).
    pub extract_links: bool,
    /// Keep running header/footer chrome in markdown output instead of
    /// stripping it. By default the markdown renderer removes lines that
    /// repeat in the top/bottom page bands across pages, single-page
    /// chrome like `Page N of M`, and text the layout model labels as a page header / footer). Set `true` to retain everything —
    /// useful for extraction pipelines that would rather deduplicate
    /// downstream than risk losing content. Only affects Markdown output.
    #[serde(default)]
    pub keep_headers_footers: bool,
    /// Path to a learned table-structure model (`bench/tables/export_tablenet_rs.py` output).
    /// When set (or an ocria-nano package is installed), born-digital pages get their tables
    /// from the model instead of the heuristic detectors wherever it finds one. Default `None`.
    #[serde(default)]
    pub table_model: Option<String>,
    /// Keep native text hidden by rectangular clips. By default a word that
    /// lies entirely outside its clip (e.g. overflow from a fixed-height
    /// table cell, which would otherwise land in the next row) is dropped;
    /// a partly visible word is always kept whole. Set `true` to keep all
    /// text the PDF contains, visible or not.
    #[serde(default)]
    pub keep_clipped_text: bool,
    /// Extract all PDF annotations into each parsed page. Default `false`.
    /// This is independent of `extract_links`, which only controls Markdown
    /// link reconstruction.
    pub extract_annotations: bool,
    /// Extract AcroForm widget fields and values. Default `false`.
    #[serde(default)]
    pub extract_form_fields: bool,
    /// Extract the tagged-PDF logical structure tree. Default `false`.
    #[serde(default)]
    pub extract_structure_tree: bool,
    /// Emit each page's classified layout blocks (headings, paragraphs, list
    /// items, tables with per-cell boxes, code, rules, figures) with bounding
    /// boxes. Default `false`.
    ///
    /// This is the same decomposition the Markdown renderer consumes, exposed
    /// as data. It is independent of `output_format`: blocks are available in
    /// JSON and text modes too, and enabling it never changes the rendered
    /// Markdown.
    #[serde(default)]
    pub extract_blocks: bool,
    /// Emit each page's `content_bounds`: the union bbox of its top-level
    /// content objects in viewport coords (visible content extent). Default
    /// `false` to keep the default output shape unchanged. Content bounds are
    /// still computed internally for the white-fill heuristic whenever
    /// `extract_vector_graphics` is on.
    #[serde(default)]
    pub extract_content_bounds: bool,
    /// Extract raw XFA packets (name + XML content) from XFA form documents
    /// into `ParseResult.xfa_packets`. Default `false`. Non-XFA documents
    /// yield an empty list.
    #[serde(default)]
    pub extract_xfa_packets: bool,
    /// Collect document-level provenance metadata into `ParseResult.doc_meta`.
    /// Default `false`: `None` for inputs converted from a non-PDF format,
    /// since the facts would describe the intermediate PDF rather than the caller's file.
    #[serde(default)]
    pub extract_document_metadata: bool,
    /// Detect solid rectangles and thick lines in rendered page screenshots
    /// and attach them to each `ScreenshotResult.rects`. Works on the raster,
    /// so it also finds structure in scanned/flattened pages that have no
    /// vector paths. Default `false` (adds a full-bitmap scan per page).
    #[serde(default)]
    pub detect_screenshot_rects: bool,
    /// Draw AcroForm field appearances (filled values, checkbox states) into
    /// rendered rasters (screenshots and OCR inputs). This initializes a
    /// PDFium form-fill environment and runs the document's open/JS actions,
    /// so it is off by default: plain parses should neither execute document
    /// scripts nor change raster bytes for form-bearing PDFs.
    #[serde(default)]
    pub render_form_fields: bool,
    /// Whether a systemic OCR failure (every OCR task failed *and* at least one
    /// was a text-sparse page whose primary text source was OCR) aborts the
    /// whole parse. Default `true`: surface the root cause instead of silently
    /// emitting blank pages. Set `false` to keep already-recovered native text
    /// and return partial results when OCR is unavailable — useful for callers
    /// that prefer a degraded document over a hard failure (e.g. when the host
    /// has its own OCR fallback or treats OCR as best-effort enrichment).
    pub ocr_failure_fatal: bool,
    /// Remove dot-screen specks from the OCR raster of 1-bit full-page scans on a
    /// dotted or dithered background, when rendered at 200 dpi or more. Rendered
    /// at the scan's resolution the dots read as diacritics and stray
    /// punctuation, and servers that downscale for detection alias them. Only
    /// pages dense with specks are touched; punctuation is several times larger
    /// than a speck and kept. Default `true`.
    #[serde(default = "default_true")]
    pub ocr_despeckle_scans: bool,
    /// OCR request-hedging schedule (milliseconds) for the HTTP OCR engine.
    /// Empty (default) = no hedging. With multiple delays (e.g.
    /// `[0, 5000, 10000, 15000, 20000]`), each OCR attempt fires a duplicate
    /// request at every delay and takes the first to succeed — trading extra
    /// OCR-server load for lower tail latency on a slow/stuck pod. No effect on
    /// the Tesseract engine.
    pub ocr_hedge_delays_ms: Vec<u64>,
    /// Emit per-word sub-boxes on each `TextItem` (`TextItem.words`). Default
    /// `false`: a text item already carries its own box, and word boxes roughly
    /// double the text-item payload (size + napi marshalling), so they are only
    /// worth computing for callers doing word-level bbox attribution. When
    /// `false`, `TextItem.words` is always empty and the per-word tracking is
    /// skipped entirely (zero allocation).
    pub emit_word_boxes: bool,
    /// Include rich PDF text metadata on public text items: MCID, glyph width,
    /// font metrics/weight/buggy state, fill/stroke colors, raw character
    /// codes, and generated-trailing-space state. Default `false` to preserve
    /// LiteParse's lightweight response shape. Layout-required metrics remain
    /// available internally; source character codes and generated-space state
    /// are not computed unless this is enabled.
    #[serde(default)]
    pub extract_text_metadata: bool,
    /// Restrict output to a sub-region of every page. Each field is the
    /// fraction of the page to crop away from that side (e.g. `left = 0.5`
    /// discards the left half). A text item is kept only when it lies
    /// *entirely* inside the surviving rectangle
    /// `[left·W, (1-right)·W] × [top·H, (1-bottom)·H]` (top-left origin).
    /// `None` (default) keeps the whole page. Applied after OCR merge, so it
    /// also drops OCR-sourced text outside the region.
    pub crop_box: Option<CropBox>,
    /// Drop diagonal (skewed) text — items whose rotation is more than 2°
    /// off the nearest right angle (0/90/180/270). Default `false`.
    pub skip_diagonal_text: bool,
    /// Per-page orientation corrections supplied by the caller, e.g. from an
    /// upstream orientation classifier that saw the rendered page. Each entry
    /// names a 1-based page and the clockwise angle (0/90/180/270) by which
    /// that page's content *appears* rotated in its viewport; LiteParse
    /// counter-rotates the page by that angle before extraction, so text
    /// coordinates, reading order, page dimensions and OCR rasters all come out
    /// upright. Applied on top of the PDF's own `/Rotate`. Pages not listed,
    /// and pages past the end of the document, are left unchanged. Default
    /// empty.
    #[serde(default)]
    pub page_orientation_corrections: Vec<PageOrientationCorrection>,
    /// Compute per-page complexity signals during `parse` and attach them to
    /// each `ParsedPage` (surfaced as a `complexity` object per page in JSON).
    /// These are the same signals the standalone `is_complex` API returns.
    /// Default `false`.
    pub include_complexity: bool,
    /// Expose page-scoped vector path data (`shapes` and merged horizontal /
    /// vertical `lines`) in parse results. Default `false`; path objects are
    /// still inspected internally for layout detection when disabled.
    pub extract_vector_graphics: bool,
}

/// A caller-supplied orientation correction for one page. See
/// [`LiteParseConfig::page_orientation_corrections`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PageOrientationCorrection {
    /// 1-based document page number.
    pub page: u32,
    /// Clockwise degrees the page content appears rotated in its viewport;
    /// must be one of 0, 90, 180, 270.
    pub angle: u16,
}

impl PageOrientationCorrection {
    /// Quarter turns to *add* to the page's `/Rotate` so the content reads
    /// upright: undoing a clockwise `angle` means rotating the page by
    /// `360 - angle` clockwise. Errors on a non-cardinal angle.
    pub fn quarter_turns_to_apply(&self) -> Result<i32, String> {
        match self.angle {
            0 => Ok(0),
            90 => Ok(3),
            180 => Ok(2),
            270 => Ok(1),
            other => Err(format!(
                "page_orientation_corrections: page {} has angle {other}; expected 0, 90, 180 or 270",
                self.page
            )),
        }
    }
}

/// A page sub-region expressed as the fraction cropped from each side.
/// All fields are in `[0, 1]`; `left + right < 1` and `top + bottom < 1`
/// for a non-empty region. Origin is top-left, matching `TextItem` coordinates.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct CropBox {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Image handling for the markdown emitter.
///
/// * `Off` — strip image references entirely.
/// * `Placeholder` (default) — emit `![](img_pN_K.png)` references in
///   reading order at each image's y position, but do **not** extract or
///   return pixel bytes. Keeps response size small while letting the LLM see
///   where figures live in the document.
/// * `Embed` — emit the same references as `Placeholder`, and extract the
///   embedded pixel bytes into `ParseResult.images` (equivalent to setting
///   `LiteParseConfig::extract_images`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImageMode {
    Off,
    Placeholder,
    Embed,
}

/// Supported output formats.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Json,
    Text,
    Markdown,
}

impl LiteParseConfig {
    /// The table model to use: the config path, else (with ocria-nano) the installed package's.
    pub fn effective_table_model(&self) -> Option<String> {
        let explicit = self.table_model.clone().filter(|p| !p.is_empty());
        // TableNet ships in the ocria-nano package and runs with that backend
        #[cfg(all(feature = "ocria-nano", not(target_arch = "wasm32")))]
        if explicit.is_none() && self.effective_ocr_backend() == OcrBackend::OcriaNano {
            return crate::models::installed_table_model()
                .map(|p| p.to_string_lossy().into_owned());
        }
        explicit
    }

    /// Whether embedded-image extraction should run. True when
    /// `extract_images` is set, or when the legacy `ImageMode::Embed` is
    /// configured (`Embed` implies byte extraction for backwards
    /// compatibility).
    pub fn effective_extract_images(&self) -> bool {
        self.extract_images || self.image_mode == ImageMode::Embed
    }

    /// Whether per-word boxes are needed for this run, whichever stage
    /// produces the text. True when `emit_word_boxes` is set, or when blocks
    /// are classified (markdown output or `extract_blocks`): the table
    /// detector splits PDFium's merged multi-cell runs on real word geometry,
    /// so it needs word boxes even when the caller didn't ask for them.
    ///
    /// Every stage that fills `TextItem.words` must gate on this, so a run
    /// with word boxes off stays allocation-free on the whole path — including
    /// the OCR merge, where native text and scanned pages must agree.
    pub fn effective_emit_word_boxes(&self) -> bool {
        self.emit_word_boxes || self.output_format == OutputFormat::Markdown || self.extract_blocks
    }

    /// Whether the bindings return `TextItem.words` (napi, python, wasm; the
    /// CLI JSON never does). Word boxes extracted only for `extract_blocks`
    /// are left out there, so turning on blocks doesn't grow their text-item
    /// payload. Rust callers still get them on `ParseResult`'s items.
    /// The built-in OCR backend a parse uses: `ocr_backend`, else ocria-nano when its package
    /// is installed, else Tesseract.
    pub fn effective_ocr_backend(&self) -> OcrBackend {
        if let Some(b) = self.ocr_backend {
            return b;
        }
        #[cfg(all(feature = "ocria-nano", not(target_arch = "wasm32")))]
        if crate::ocr::ocria::installed() {
            return OcrBackend::OcriaNano;
        }
        OcrBackend::Tesseract
    }

    /// The rendering resolution: `dpi`, else 250 when ocria-nano does the OCR (no
    /// `ocr_server_url`), else [`DEFAULT_DPI`].
    pub fn effective_dpi(&self) -> f32 {
        self.dpi.unwrap_or(
            if self.ocr_server_url.is_none()
                && self.effective_ocr_backend() == OcrBackend::OcriaNano
            {
                OCRIA_NANO_DPI
            } else {
                DEFAULT_DPI
            },
        )
    }

    pub fn output_word_boxes(&self) -> bool {
        self.emit_word_boxes || self.output_format == OutputFormat::Markdown
    }
}

/// Whether a built-in OCR engine can run without further setup: Tesseract when compiled in,
/// else ocria-nano when compiled in and its models are installed.
fn builtin_ocr_available() -> bool {
    #[cfg(all(feature = "ocria-nano", not(target_arch = "wasm32")))]
    if crate::ocr::ocria::installed() {
        return true;
    }
    cfg!(feature = "tesseract")
}

impl Default for LiteParseConfig {
    fn default() -> Self {
        Self {
            ocr_language: "eng".to_string(),
            // OCR is on by default only when a built-in engine is available
            // (the `tesseract` feature, or an installed `ocria-nano`). Builds
            // without one (neither engine, or WASM) default to OFF, so a consumer that
            // just wants native text extraction works out of the box instead of
            // hitting "OCR enabled but no engine available". OCR is still fully
            // available in those builds by opting in explicitly: set
            // `ocr_enabled = true` together with an `ocr_server_url` (or, on
            // WASM, an `ocrEngine` callback). That explicit request still fails
            // fast if no engine is reachable, so a real misconfiguration is
            // never silently swallowed.
            ocr_enabled: builtin_ocr_available(),
            ocr_page_images: HashMap::new(),
            ocr_server_url: None,
            ocr_server_headers: Vec::new(),
            ocr_backend: None,
            ocr_request_fields: HashMap::new(),
            ocr_page_request_fields: HashMap::new(),
            tessdata_path: None,
            max_pages: 1000,
            target_pages: None,
            extract_screenshots: false,
            screenshot_format: ScreenshotFormat::Png,
            continue_on_page_error: false,
            ocr_tiling: false,
            dpi: None,
            output_format: OutputFormat::Json,
            preserve_very_small_text: false,
            normalize_punctuation: true,
            password: None,
            quiet: false,
            num_workers: default_num_workers(),
            image_mode: ImageMode::Placeholder,
            extract_images: false,
            image_output_dir: None,
            extract_links: true,
            keep_headers_footers: false,
            table_model: None,
            keep_clipped_text: false,
            extract_annotations: false,
            extract_form_fields: false,
            extract_structure_tree: false,
            extract_blocks: false,
            extract_content_bounds: false,
            extract_xfa_packets: false,
            extract_document_metadata: false,
            detect_screenshot_rects: false,
            render_form_fields: false,
            ocr_failure_fatal: true,
            ocr_despeckle_scans: true,
            ocr_hedge_delays_ms: Vec::new(),
            emit_word_boxes: false,
            extract_text_metadata: false,
            crop_box: None,
            skip_diagonal_text: false,
            page_orientation_corrections: Vec::new(),
            include_complexity: false,
            extract_vector_graphics: false,
        }
    }
}

/// Returns the default number of OCR workers: CPU cores - 1, minimum 1.
fn default_num_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1).max(1))
        .unwrap_or(1)
}

/// Upper bound on the number of pages a `--target-pages` argument may expand
/// to. Ranges are materialised eagerly into a `Vec<u32>`, so without a cap a
/// tiny argument like `1-4294967295` would try to allocate ~17 GB and the
/// process would be OOM-killed before the document is even opened. No real
/// document approaches this many pages, so the cap only ever rejects nonsense
/// input.
const MAX_TARGET_PAGES: u64 = 100_000;

/// Pages per batch when a caller of
/// [`crate::parser::LiteParse::open_batch_session`] does
/// not pick a size. Small enough to keep the materialized result bounded;
/// large enough that the per-batch document reopen stays modest (it costs
/// roughly 13% at this size on a 457-page document, ~4% at 50).
pub const DEFAULT_PAGE_BATCH_SIZE: usize = 25;

/// Default render resolution for OCR rasters and screenshots
/// (`LiteParseConfig::dpi`).
pub const DEFAULT_DPI: f32 = 150.0;
/// Rendering resolution with the ocria-nano OCR backend.
pub const OCRIA_NANO_DPI: f32 = 250.0;

#[doc(hidden)]
pub fn parse_target_pages(s: &str) -> Result<Vec<u32>, String> {
    let mut pages = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.contains('-') {
            let bounds: Vec<&str> = part.splitn(2, '-').collect();
            let start: u32 = bounds[0]
                .trim()
                .parse()
                .map_err(|_| format!("invalid page number: {}", bounds[0]))?;
            let end: u32 = bounds[1]
                .trim()
                .parse()
                .map_err(|_| format!("invalid page number: {}", bounds[1]))?;
            if start > end {
                return Err(format!("invalid range: {}-{}", start, end));
            }
            // Reject before expanding so an oversized range can never allocate
            // gigabytes. `end >= start`, so the span cannot underflow.
            let span = end as u64 - start as u64 + 1;
            if pages.len() as u64 + span > MAX_TARGET_PAGES {
                return Err(format!(
                    "too many target pages: {}-{} exceeds the limit of {}",
                    start, end, MAX_TARGET_PAGES
                ));
            }
            for p in start..=end {
                pages.push(p);
            }
        } else {
            let p: u32 = part
                .parse()
                .map_err(|_| format!("invalid page number: {}", part))?;
            if pages.len() as u64 + 1 > MAX_TARGET_PAGES {
                return Err(format!(
                    "too many target pages: exceeds the limit of {}",
                    MAX_TARGET_PAGES
                ));
            }
            pages.push(p);
        }
    }
    pages.sort();
    pages.dedup();
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_target_pages() {
        assert_eq!(
            parse_target_pages("1-5,10,15-20").unwrap(),
            vec![1, 2, 3, 4, 5, 10, 15, 16, 17, 18, 19, 20]
        );
        assert_eq!(parse_target_pages("3").unwrap(), vec![3]);
        assert_eq!(parse_target_pages("1,1,2").unwrap(), vec![1, 2]);
        assert!(parse_target_pages("5-3").is_err());
        assert!(parse_target_pages("abc").is_err());
    }

    #[test]
    fn test_parse_target_pages_with_whitespace() {
        assert_eq!(parse_target_pages(" 1 , 2 - 4 ").unwrap(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_parse_target_pages_single_range() {
        assert_eq!(parse_target_pages("2-2").unwrap(), vec![2]);
    }

    #[test]
    fn test_parse_target_pages_rejects_oversized_range() {
        // The headline OOM repro from #269: a 12-character argument must not
        // be allowed to expand into a multi-gigabyte allocation.
        assert!(parse_target_pages("1-4294967295").is_err());
        assert!(parse_target_pages("0-4294967295").is_err());
        // The cap is on the total page count, so multiple ranges that
        // together exceed the limit are rejected too.
        assert!(parse_target_pages("1-60000,60001-120000").is_err());
        // A selection within the limit is still parsed normally.
        assert_eq!(parse_target_pages("1-1000").unwrap().len(), 1000);
    }

    #[test]
    fn test_default_config() {
        let c = LiteParseConfig::default();
        assert_eq!(c.ocr_language, "eng");
        // OCR defaults on only when a built-in engine is available.
        assert_eq!(c.ocr_enabled, builtin_ocr_available());
        assert_eq!(c.max_pages, 1000);
        assert!(!c.extract_screenshots);
        assert_eq!(c.screenshot_format, ScreenshotFormat::Png);
        assert!(!c.continue_on_page_error);
        assert_eq!(c.dpi, None);
        // the render default follows the OCR backend (explicit here: an installed ocria-nano
        // package would otherwise make it the default)
        let tess = LiteParseConfig {
            ocr_backend: Some(OcrBackend::Tesseract),
            ..LiteParseConfig::default()
        };
        assert_eq!(tess.effective_dpi(), DEFAULT_DPI);
        let nano = LiteParseConfig {
            ocr_backend: Some(OcrBackend::OcriaNano),
            ..LiteParseConfig::default()
        };
        assert_eq!(nano.effective_dpi(), OCRIA_NANO_DPI);
        assert_eq!(c.output_format, OutputFormat::Json);
        assert!(!c.preserve_very_small_text);
        assert!(!c.quiet);
        assert!(!c.extract_text_metadata);
        assert!(c.password.is_none());
        assert!(!c.extract_images);
        assert!(!c.extract_structure_tree);
    }

    #[test]
    fn extract_blocks_extracts_word_boxes() {
        let c = LiteParseConfig {
            extract_blocks: true,
            ..LiteParseConfig::default()
        };
        assert!(c.effective_emit_word_boxes());
    }

    #[test]
    fn word_boxes_extracted_only_for_blocks_are_not_output() {
        let mut c = LiteParseConfig {
            extract_blocks: true,
            ..LiteParseConfig::default()
        };
        assert!(!c.output_word_boxes());
        c.emit_word_boxes = true;
        assert!(c.output_word_boxes());
        c.emit_word_boxes = false;
        c.output_format = OutputFormat::Markdown;
        assert!(c.output_word_boxes());
    }

    #[test]
    fn test_output_format_lowercase_serde() {
        let s = serde_json::to_string(&OutputFormat::Json).unwrap();
        assert_eq!(s, "\"json\"");
        let back: OutputFormat = serde_json::from_str("\"text\"").unwrap();
        assert_eq!(back, OutputFormat::Text);
    }

    #[test]
    fn test_config_roundtrip() {
        let c = LiteParseConfig::default();
        let s = serde_json::to_string(&c).unwrap();
        let back: LiteParseConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(back.ocr_language, c.ocr_language);
        assert_eq!(back.output_format, c.output_format);
    }
}
