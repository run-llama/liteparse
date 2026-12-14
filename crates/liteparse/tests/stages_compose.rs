//! Gate for the `stages` module: `parse()` must equal the stages composed by
//! hand.
//!
//! `LiteParse::parse` is written only in terms of `liteparse::stages`. This
//! test re-implements that sequence here, from the public stage functions,
//! and asserts the two produce identical output over the fixture corpus and
//! several configurations (markdown with every extraction option, OCR in
//! bounded rounds through a mock engine, orientation corrections, content
//! filters, AcroForm repair). If a step is added to `parse()` without a
//! public stage, this test is what breaks.
//!
//! Along the way the composed pipeline serializes and deserializes the page
//! set at two stage boundaries (after extract, after projection), so the
//! same test proves the boundary types round-trip losslessly.

use std::collections::BTreeMap;
use std::sync::Arc;

use liteparse::config::{CropBox, ImageMode, OcrBackend, OutputFormat, PageOrientationCorrection};
use liteparse::ocr::{OcrEngine, OcrOptions, OcrResult};
use liteparse::stages::{self, Library};
use liteparse::types::{Page, ParsedPage, PdfInput};
use liteparse::{LiteParse, LiteParseConfig, ParseResult};
use serial_test::serial;

const FIXTURES: &str = "../../integration_tests_data";

fn skip_integration() -> bool {
    std::env::var("SKIP_INTEGRATION_TESTS").as_deref() == Ok("yes")
}

fn fixture(name: &str) -> String {
    format!("{FIXTURES}/{name}")
}

/// Every PDF in the fixture corpus, sorted for stable failure output.
fn corpus_pdfs() -> Vec<String> {
    let mut paths: Vec<String> = std::fs::read_dir(FIXTURES)
        .expect("fixture directory")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension()? == "pdf").then(|| path.to_string_lossy().into_owned())
        })
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no fixture PDFs found under {FIXTURES}");
    paths
}

/// Deterministic mock OCR: one box per raster whose text encodes the raster
/// size, so a raster routed to the wrong page is visible in the output.
struct MockOcr;

impl OcrEngine for MockOcr {
    fn name(&self) -> &str {
        "mock"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _image_data: &'c [u8],
        width: u32,
        height: u32,
        _options: &'b OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = Result<Vec<OcrResult>, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            Ok(vec![
                OcrResult {
                    text: format!("MOCK {width}x{height}"),
                    bbox: [10.0, 10.0, 260.0, 40.0],
                    confidence: 0.99,
                    polygon: None,
                    rotation: None,
                    words: Vec::new(),
                    faint: false,
                },
                OcrResult {
                    text: "rotated".into(),
                    bbox: [300.0, 100.0, 330.0, 400.0],
                    confidence: 0.9,
                    polygon: Some([
                        [330.0, 100.0],
                        [330.0, 400.0],
                        [300.0, 400.0],
                        [300.0, 100.0],
                    ]),
                    rotation: None,
                    words: Vec::new(),
                    faint: false,
                },
            ])
        })
    }
}

/// Everything `ParseResult` reports, in a comparable form. Pages go through
/// their (lossless) serde form so every field is compared, not just the
/// rendered strings.
#[derive(Debug, PartialEq)]
struct Snapshot {
    total_pages: u32,
    pages: Vec<serde_json::Value>,
    page_errors: Vec<(u32, String)>,
    text: String,
    outline: String,
    images: Vec<serde_json::Value>,
    screenshots: Vec<(u32, u32, u32, bool, usize, Vec<u8>)>,
    image_error_count: u32,
    form_type: Option<i32>,
    creator: Option<String>,
    producer: Option<String>,
    doc_meta: Option<serde_json::Value>,
    xfa_packets: Option<serde_json::Value>,
}

fn snapshot(result: &ParseResult) -> Snapshot {
    Snapshot {
        total_pages: result.total_pages,
        pages: result
            .pages
            .iter()
            .map(|p| serde_json::to_value(p).unwrap())
            .collect(),
        page_errors: result
            .page_errors
            .iter()
            .map(|e| (e.page_number, e.message.clone()))
            .collect(),
        text: result.text.clone(),
        outline: format!("{:?}", result.outline),
        images: result
            .images
            .iter()
            .map(|i| serde_json::to_value(i).unwrap())
            .collect(),
        screenshots: result
            .screenshots
            .iter()
            .map(|s| {
                (
                    s.page_num,
                    s.width,
                    s.height,
                    s.is_solid_fill,
                    s.rects.len(),
                    s.image_bytes.clone(),
                )
            })
            .collect(),
        image_error_count: result.image_error_count,
        form_type: result.form_type,
        creator: result.creator.clone(),
        producer: result.producer.clone(),
        doc_meta: result
            .doc_meta
            .as_ref()
            .map(|m| serde_json::to_value(m).unwrap()),
        xfa_packets: result
            .xfa_packets
            .as_ref()
            .map(|x| serde_json::to_value(x).unwrap()),
    }
}

/// Serialize and deserialize `value`, asserting the round trip is lossless
/// (re-serializing the deserialized value yields the same JSON).
fn round_trip<T: serde::Serialize + serde::de::DeserializeOwned>(value: T, what: &str) -> T {
    let json = serde_json::to_string(&value).unwrap();
    let back: T = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(
        serde_json::to_string(&back).unwrap(),
        json,
        "{what}: serde round trip changed the value"
    );
    back
}

/// `parse()` written out by hand from the public stages. Mirrors
/// `LiteParse::parse_resolved` step for step; the point is that nothing in
/// that function is unreachable from here.
/// Page `page_number` rendered at 150 dpi as RGB, the way a caller hands its own page image to
/// [`stages::attach_layout_image`].
fn page_image(document: &stages::Document, page_number: usize) -> stages::LayoutImage {
    let page = document.page(page_number as i32 - 1).unwrap();
    let bmp = page.render(150.0).unwrap();
    let (w, h, stride) = (
        bmp.width() as usize,
        bmp.height() as usize,
        bmp.stride() as usize,
    );
    let bpp = bmp.format().bytes_per_pixel().unwrap();
    let buf = bmp.buffer();
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for p in buf[y * stride..y * stride + w * bpp].chunks_exact(bpp) {
            rgb.extend_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    stages::LayoutImage {
        width: w as u32,
        height: h as u32,
        rgb,
        dpi: 150.0,
    }
}

async fn compose(parser: &LiteParse, input: PdfInput) -> ParseResult {
    compose_with(parser, input, true, false).await
}

/// [`compose`], optionally leaving out the final deskew rotate-back, so a test
/// can show what a caller that skips it gets.
async fn compose_with(
    parser: &LiteParse,
    input: PdfInput,
    rotate_back: bool,
    layout_image: bool,
) -> ParseResult {
    let config = parser.config();
    let password = config.password.as_deref();
    let markdown = config.output_format == OutputFormat::Markdown;
    let target_pages = config
        .target_pages
        .as_ref()
        .map(|s| liteparse::config::parse_target_pages(s).unwrap());

    // Non-PDF inputs are converted before the pipeline starts; a PDF passes
    // through untouched.
    let (input, _guard) = liteparse::conversion::resolve_pdf_input(input, password, false)
        .await
        .unwrap();
    let want_doc_meta = config.extract_document_metadata && !_guard.is_converted();

    let engine = parser.ocr_engine().unwrap();
    let grayscale = engine.as_ref().is_some_and(|e| e.prefers_grayscale());

    // ── pdfium-bound: open, document facts, extract, complexity, screenshots
    let lib = Library::init();
    let repaired = config
        .extract_form_fields
        .then(|| stages::repair_acroform(&lib, &input, password))
        .flatten();
    let document_input = repaired.as_ref().unwrap_or(&input);
    let document = stages::open(
        &lib,
        document_input,
        password,
        &config.page_orientation_corrections,
    )
    .unwrap();
    let total_pages = document.page_count().max(0) as u32;
    let form_type = config.extract_form_fields.then(|| document.form_type());
    let creator = document.meta_text("Creator").filter(|v| !v.is_empty());
    let producer = document.meta_text("Producer").filter(|v| !v.is_empty());
    let doc_meta = want_doc_meta.then(|| {
        if repaired.is_some() {
            let source =
                stages::open(&lib, &input, password, &config.page_orientation_corrections).unwrap();
            return stages::document_metadata(&input, &source);
        }
        stages::document_metadata(&input, &document)
    });
    let xfa_packets = config
        .extract_xfa_packets
        .then(|| stages::xfa_packets(&document));
    let outline = stages::outline(&document);
    let extracted = stages::extract(
        &document,
        &parser.extract_request(target_pages.as_deref(), config.max_pages),
    )
    .unwrap();
    let ocr_render_options = parser.ocr_render_options(grayscale, &extracted);
    let screenshot_options = parser.screenshot_options(config.continue_on_page_error);
    // Extraction may have flattened form widgets into the open document;
    // screenshots that paint form fields need a document it did not touch.
    let pristine = (config.extract_screenshots
        && stages::screenshots_need_pristine_document(&extracted, &screenshot_options))
    .then(|| {
        stages::open(
            &lib,
            document_input,
            password,
            &config.page_orientation_corrections,
        )
        .unwrap()
    });
    let analysis_document = pristine.as_ref().unwrap_or(&document);
    let complexity: Vec<stages::PageComplexityStats> = if config.include_complexity {
        extracted
            .pages
            .iter()
            .map(|page| stages::page_complexity(analysis_document, page).unwrap())
            .collect()
    } else {
        Vec::new()
    };
    let screenshots = if config.extract_screenshots {
        let page_numbers: Vec<u32> = extracted
            .pages
            .iter()
            .map(|p| p.page_number as u32)
            .collect();
        stages::screenshots(analysis_document, Some(&page_numbers), &screenshot_options).unwrap()
    } else {
        Vec::new()
    };
    // The layout model's inputs need the open page; they stay in this process.
    let layout_model = parser.layout_model();
    // With `layout_image`, the page image comes from the caller instead of a render in
    // `layout_inputs`: here a 150 dpi render of the same page, so the result must not change.
    let mut layout_inputs = layout_model
        .map(|model| {
            let mut inputs =
                stages::layout_inputs(analysis_document, &extracted.pages, model, !layout_image);
            if layout_image {
                for (page_number, input) in inputs.iter_mut() {
                    let image = page_image(analysis_document, *page_number);
                    assert!(stages::attach_layout_image(input, &image, model));
                }
            }
            inputs
        })
        .unwrap_or_default();
    drop(pristine);
    drop(document);
    drop(lib);

    // Boundary 1: the whole extraction result crosses a (simulated) process
    // boundary before OCR. Image payloads are the documented exception (they
    // travel out of band, keyed by id), so they are carried across by hand.
    let image_bytes: Vec<_> = extracted.images.iter().map(|i| i.bytes.clone()).collect();
    let extracted = round_trip(extracted, "ExtractedPages after extract");
    let stages::ExtractedPages {
        pages,
        page_errors,
        mut images,
        image_error_count,
        ..
    } = extracted;
    for (image, bytes) in images.iter_mut().zip(image_bytes) {
        image.bytes = bytes;
    }
    let mut pages: Vec<Page> = pages;

    // ── OCR: render rounds (pdfium) → recognize (async) → merge (pure)
    if let Some(engine) = engine {
        let options = ocr_render_options;
        let ocr_input = repaired.as_ref().unwrap_or(&input);
        let mut start = 0;
        while start < pages.len() {
            let (rasters, next) = {
                let lib = Library::init();
                let document = stages::open(
                    &lib,
                    ocr_input,
                    password,
                    &config.page_orientation_corrections,
                )
                .unwrap();
                stages::render_for_ocr(&document, &pages, start, &options).unwrap()
            };
            start = next;
            if rasters.is_empty() {
                continue;
            }
            let rasters = round_trip(rasters, "Vec<OcrRaster>");
            let outcomes = stages::recognize(
                rasters,
                engine.clone(),
                &config.ocr_language,
                config.num_workers,
            )
            .await;
            let outcomes = round_trip(outcomes, "Vec<PageOcrOutcome>");
            stages::merge_ocr(
                &mut pages,
                outcomes,
                config.ocr_failure_fatal,
                config.effective_emit_word_boxes(),
            )
            .unwrap();
        }
    }

    // ── pure: filters, projection, complexity layout half
    stages::apply_content_filters(&mut pages, &parser.content_filters());
    stages::mark_ocr_layout_inputs(&pages, &mut layout_inputs);
    let (parsed, projection_signals) =
        stages::project_with_signals(pages, markdown || config.extract_blocks);

    // Boundary 2: projected pages cross before the layout model and the
    // markdown stages. The model's results are not serialized, so it runs after.
    let mut parsed: Vec<ParsedPage> = round_trip(parsed, "Vec<ParsedPage> after project");
    if let Some(model) = layout_model {
        stages::run_layout_model(
            model,
            &mut parsed,
            &layout_inputs,
            &projection_signals,
            config.num_workers,
        );
    }

    let mut complexity = complexity.into_iter().peekable();
    for page in parsed.iter_mut() {
        if let Some(mut stats) = complexity.next_if(|s| s.page_number == page.page_number) {
            stats.layout = Some(stages::layout_complexity(page));
            page.complexity = Some(stats);
        }
    }

    // ── markdown: document signals once, then per page
    if markdown || config.extract_blocks {
        let signals =
            stages::document_signals_with_outline(&parsed, &outline, config.keep_headers_footers);
        // `header_footer` is a set, so its JSON order is not stable across
        // serializations; compare the parts rather than the bytes.
        let back: stages::DocumentSignals =
            serde_json::from_str(&serde_json::to_string(&signals).unwrap()).unwrap();
        assert_eq!(back.body_size, signals.body_size);
        assert_eq!(back.heading_map, signals.heading_map);
        assert_eq!(back.explicit_heading_depth, signals.explicit_heading_depth);
        assert_eq!(back.header_footer, signals.header_footer);
        let signals = back;
        let options = parser.block_options(&outline);
        for page in parsed.iter_mut() {
            let blocks = stages::extract_blocks(page, &signals, &options);
            let blocks = blocks.map(|b| round_trip(b, "Vec<PositionedBlock>"));
            if config.extract_blocks {
                page.blocks = Some(stages::layout_blocks(
                    page,
                    blocks.as_deref().unwrap_or_default(),
                ));
            }
            if markdown {
                page.markdown = stages::render_page_markdown(page, blocks.as_deref());
            }
        }
    }
    let mut text = if markdown {
        parsed
            .iter()
            .map(|p| p.markdown.as_str())
            .collect::<Vec<_>>()
            .join("\n\n-----\n\n")
    } else {
        parsed
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    if markdown {
        stages::canonicalize_image_refs(&mut parsed, &mut text, &images);
    }
    // Last: deskewed pages' boxes go back onto the image.
    if rotate_back {
        stages::rotate_back_ocr_deskew(&mut parsed);
    }
    // `parse()` writes image files only with `image_output_dir`; none of the
    // configurations here set it, so `path` stays unset on both sides.
    for image in images.iter_mut() {
        image.path = None;
    }

    ParseResult {
        total_pages,
        pages: parsed,
        page_errors,
        text,
        outline,
        images,
        screenshots,
        image_error_count,
        form_type,
        creator,
        producer,
        doc_meta,
        xfa_packets,
    }
}

/// Parse `path` both ways, assert equality, and hand back the result so a
/// caller can check the configuration actually exercised what it meant to.
async fn assert_parse_equals_composition(
    config: LiteParseConfig,
    path: &str,
    with_ocr: bool,
) -> ParseResult {
    let mut parser = LiteParse::new(config);
    if with_ocr {
        parser = parser.with_ocr_engine(Arc::new(MockOcr));
    }
    let input = PdfInput::Path(path.to_string());
    let via_parse = parser
        .parse_input(input.clone())
        .await
        .unwrap_or_else(|e| panic!("parse() failed on {path}: {e}"));
    let via_stages = compose(&parser, input).await;
    assert_eq!(
        snapshot(&via_parse),
        snapshot(&via_stages),
        "parse() and the composed stages diverged on {path}"
    );
    via_parse
}

/// Every extraction option on, no OCR: exercises extract, complexity,
/// screenshots, projection, blocks and markdown, and the duplicate-image
/// rewrite.
fn everything_config() -> LiteParseConfig {
    LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Markdown,
        image_mode: ImageMode::Embed,
        extract_images: true,
        extract_blocks: true,
        include_complexity: true,
        extract_content_bounds: true,
        emit_word_boxes: true,
        extract_text_metadata: true,
        extract_vector_graphics: true,
        extract_annotations: true,
        extract_structure_tree: true,
        extract_document_metadata: true,
        extract_xfa_packets: true,
        extract_screenshots: true,
        detect_screenshot_rects: true,
        extract_links: true,
        ..LiteParseConfig::default()
    }
}

#[tokio::test]
#[serial]
async fn parse_equals_composed_stages_markdown_with_every_option() {
    let (mut with_images, mut with_blocks, mut with_screenshots) = (0, 0, 0);
    for path in corpus_pdfs() {
        let result = assert_parse_equals_composition(everything_config(), &path, false).await;
        with_images += usize::from(!result.images.is_empty());
        with_blocks += usize::from(
            result
                .pages
                .iter()
                .any(|p| p.blocks.as_ref().is_some_and(|b| !b.is_empty())),
        );
        with_screenshots += usize::from(!result.screenshots.is_empty());
    }
    // The equality is only meaningful if the branches ran. None of the
    // fixture PDFs embeds a raster image; the demo 10-K does on three pages,
    // so those pages (plus one without) cover image extraction, the figure
    // block and the duplicate-image rewrite.
    assert!(with_blocks > 0, "no fixture produced blocks");
    assert!(with_screenshots > 0, "no fixture produced screenshots");
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        target_pages: Some("1,2,108,119".into()),
        ..everything_config()
    };
    let result =
        assert_parse_equals_composition(config, "../../demo/docs/apple-10k-2024.pdf", false).await;
    with_images += usize::from(!result.images.is_empty());
    assert!(with_images > 0, "no fixture produced images");
}

/// Text output with blocks: the non-markdown branch of the layout stage.
#[tokio::test]
#[serial]
async fn parse_equals_composed_stages_text_output() {
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Text,
        extract_blocks: true,
        ..LiteParseConfig::default()
    };
    for path in corpus_pdfs() {
        assert_parse_equals_composition(config.clone(), &path, false).await;
    }
}

/// OCR through the stage split, one page per round (`num_workers: 1`) so the
/// render → recognize → merge loop runs several times, plus the
/// selection-by-complexity gate and the native-text artifact filters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn parse_equals_composed_stages_with_ocr_rounds() {
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: true,
        num_workers: 1,
        quiet: true,
        output_format: OutputFormat::Markdown,
        include_complexity: true,
        ..LiteParseConfig::default()
    };
    let mut ocr_pages = 0;
    for path in corpus_pdfs() {
        let result = assert_parse_equals_composition(config.clone(), &path, true).await;
        ocr_pages += result
            .pages
            .iter()
            .filter(|p| p.text_items.iter().any(|i| i.text.starts_with("MOCK ")))
            .count();
    }
    assert!(ocr_pages > 0, "no fixture page had mock OCR text merged in");
}

/// LayoutNet weights for the layout-model tests: `$LITEPARSE_TEST_TABLE_MODEL`,
/// else the installed OCRia-nano package's. The tests skip without them, or when
/// this build can't load them.
fn layout_model_path() -> Option<String> {
    let path = std::env::var("LITEPARSE_TEST_TABLE_MODEL").ok();
    #[cfg(feature = "ocria-nano")]
    let path = path.or_else(|| {
        liteparse::models::installed_table_model().map(|p| p.to_string_lossy().into_owned())
    });
    // a `.onnx` model needs ONNX Runtime, which a build without `ocria-nano` lacks
    let path = path?;
    if stages::load_layout_model(std::path::Path::new(&path)).is_none() {
        eprintln!("skipping: LayoutNet at {path} does not load in this build");
        return None;
    }
    Some(path)
}

/// LayoutNet with another OCR engine: the Tesseract backend (so nothing loads
/// the model by default) plus an explicit `table_model`, as a caller keeping
/// its own OCR server would configure it.
fn layout_model_config(path: String, ocr_enabled: bool) -> LiteParseConfig {
    LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        table_model: Some(path),
        ocr_enabled,
        num_workers: if ocr_enabled { 1 } else { 4 },
        quiet: true,
        output_format: OutputFormat::Markdown,
        extract_blocks: true,
        include_complexity: true,
        ..LiteParseConfig::default()
    }
}

/// The layout model through the stage split, with and without OCR. With OCR,
/// `parse()` renders the model's page images inside the OCR loop and the
/// composition renders them up front, so this also pins those two as equal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn parse_equals_composed_stages_with_layout_model() {
    let Some(path) = layout_model_path() else {
        eprintln!("skipping: no LayoutNet weights (set LITEPARSE_TEST_TABLE_MODEL)");
        return;
    };
    let (mut model_pages, mut ocr_model_pages) = (0, 0);
    for pdf in corpus_pdfs() {
        for with_ocr in [false, true] {
            let config = layout_model_config(path.clone(), with_ocr);
            let result = assert_parse_equals_composition(config, &pdf, with_ocr).await;
            let pages = result
                .pages
                .iter()
                .filter(|p| !p.model_classes.is_empty())
                .count();
            if with_ocr {
                ocr_model_pages += pages;
            } else {
                model_pages += pages;
            }
        }
    }
    assert!(model_pages > 0, "the layout model ran on no page");
    assert!(
        ocr_model_pages > 0,
        "the layout model ran on no page with OCR on"
    );
}

/// The layout model's page image from the caller ([`stages::attach_layout_image`]) in place of
/// the render in `layout_inputs`: the same page at the same resolution gives the same result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn parse_equals_composed_stages_with_a_caller_page_image() {
    let Some(path) = layout_model_path() else {
        eprintln!("skipping: no LayoutNet weights (set LITEPARSE_TEST_TABLE_MODEL)");
        return;
    };
    let mut model_pages = 0;
    for pdf in corpus_pdfs() {
        let parser = LiteParse::new(layout_model_config(path.clone(), false));
        let input = PdfInput::Path(pdf.clone());
        let via_parse = parser.parse_input(input.clone()).await.unwrap();
        let via_image = compose_with(&parser, input, true, true).await;
        assert_eq!(snapshot(&via_parse), snapshot(&via_image), "{pdf}");
        model_pages += via_parse
            .pages
            .iter()
            .filter(|p| !p.model_classes.is_empty())
            .count();
    }
    assert!(model_pages > 0, "the layout model ran on no page");
}

/// A converted image input is a scanned page: OCR is its only text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn parse_equals_composed_stages_on_converted_image() {
    if skip_integration() {
        return;
    }
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: true,
        quiet: true,
        output_format: OutputFormat::Markdown,
        ..LiteParseConfig::default()
    };
    let result = assert_parse_equals_composition(config, &fixture("receipt.png"), true).await;
    assert!(
        result.text.contains("MOCK "),
        "a converted image should be OCR-only: {}",
        result.text
    );
}

/// Mock OCR for a scan tilted 1 degree clockwise: five long text lines that
/// descend to the right, each with its tilted polygon, so the OCR merge
/// deskews the page.
struct SkewedMockOcr;

impl OcrEngine for SkewedMockOcr {
    fn name(&self) -> &str {
        "skewed-mock"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _image_data: &'c [u8],
        width: u32,
        height: u32,
        _options: &'b OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = Result<Vec<OcrResult>, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let (w, h) = (width as f32, height as f32);
            let (x0, len, line_h) = (0.1 * w, 0.7 * w, 0.02 * h);
            let rise = len * 1.0f32.to_radians().tan();
            Ok((0..5)
                .map(|i| {
                    let y0 = h * (0.2 + 0.12 * i as f32);
                    let polygon = [
                        [x0, y0],
                        [x0 + len, y0 + rise],
                        [x0 + len, y0 + rise + line_h],
                        [x0, y0 + line_h],
                    ];
                    OcrResult {
                        text: format!("skewed line {i} with several words"),
                        bbox: [x0, y0, x0 + len, y0 + rise + line_h],
                        confidence: 0.95,
                        polygon: Some(polygon),
                        words: Vec::new(),
                        rotation: None,
                        faint: false,
                    }
                })
                .collect())
        })
    }
}

/// A deskewed scan: `parse()` rotates the OCR boxes back onto the image, and
/// the composed stages match it only when they end with
/// `stages::rotate_back_ocr_deskew`. Without that call the text is the same
/// but the OCR boxes stay in the upright frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn composed_stages_need_deskew_rotate_back() {
    if skip_integration() {
        return;
    }
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: true,
        quiet: true,
        output_format: OutputFormat::Markdown,
        extract_blocks: true,
        emit_word_boxes: true,
        ..LiteParseConfig::default()
    };
    let parser = LiteParse::new(config).with_ocr_engine(Arc::new(SkewedMockOcr));
    let input = PdfInput::Path(fixture("receipt.png"));
    let via_parse = parser.parse_input(input.clone()).await.unwrap();
    let rotated = compose_with(&parser, input.clone(), true, false).await;
    let unrotated = compose_with(&parser, input, false, false).await;

    assert_eq!(
        snapshot(&via_parse),
        snapshot(&rotated),
        "parse() and the composed stages with the rotate-back diverged"
    );

    // The page was deskewed, and the rotate-back consumed the angle.
    let page = &unrotated.pages[0];
    let deg = page.ocr_deskew.expect("the skewed scan was not deskewed");
    assert!((deg - 1.0).abs() < 0.05, "deskew angle {deg}");
    assert!(via_parse.pages[0].ocr_deskew.is_none());

    // Same text either way; only geometry moves.
    assert_eq!(via_parse.text, unrotated.text);
    let ocr_boxes = |r: &ParseResult| -> Vec<(f32, f32, f32, f32)> {
        r.pages[0]
            .text_items
            .iter()
            .filter(|i| i.confidence.is_some())
            .map(|i| (i.x, i.y, i.width, i.height))
            .collect()
    };
    let (back, upright) = (ocr_boxes(&via_parse), ocr_boxes(&unrotated));
    assert!(!back.is_empty(), "no OCR items on the page");
    assert_eq!(back.len(), upright.len());
    assert!(
        back.iter().zip(&upright).all(|(a, b)| a != b),
        "every OCR box should move: {back:?} vs {upright:?}"
    );
    // A second call is a no-op.
    let mut again = via_parse.pages.clone();
    stages::rotate_back_ocr_deskew(&mut again);
    assert_eq!(
        serde_json::to_value(&again).unwrap(),
        serde_json::to_value(&via_parse.pages).unwrap()
    );
}

/// Orientation corrections applied at open, a page selection, and the
/// content filters.
#[tokio::test]
#[serial]
async fn parse_equals_composed_stages_with_orientation_selection_and_filters() {
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Markdown,
        page_orientation_corrections: vec![PageOrientationCorrection { page: 1, angle: 90 }],
        target_pages: Some("1".into()),
        max_pages: 1,
        crop_box: Some(CropBox {
            top: 0.05,
            bottom: 0.05,
            left: 0.0,
            right: 0.0,
        }),
        skip_diagonal_text: true,
        ..LiteParseConfig::default()
    };
    for name in ["sample_rotated_90cw.pdf", "diagonal_text.pdf"] {
        assert_parse_equals_composition(config.clone(), &fixture(name), false).await;
    }
}

/// Form-field extraction: AcroForm repair before open, widget flattening
/// during extract, and the re-flatten on the reopened OCR document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn parse_equals_composed_stages_with_form_fields() {
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: true,
        quiet: true,
        output_format: OutputFormat::Markdown,
        extract_form_fields: true,
        extract_document_metadata: true,
        ..LiteParseConfig::default()
    };
    assert_parse_equals_composition(config, &fixture("filled_acroform.pdf"), true).await;
}

/// Form fields plus screenshots that paint form fields: the one combination
/// where `parse()` reopens a pristine document after extraction flattened
/// widgets, so the composed pipeline must do the same.
#[tokio::test]
#[serial]
async fn parse_equals_composed_stages_with_form_fields_and_rendered_screenshots() {
    let config = LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Markdown,
        extract_form_fields: true,
        extract_screenshots: true,
        render_form_fields: true,
        include_complexity: true,
        ..LiteParseConfig::default()
    };
    let result =
        assert_parse_equals_composition(config, &fixture("filled_acroform.pdf"), false).await;
    assert!(
        !result.screenshots.is_empty(),
        "fixture should produce screenshots"
    );
}

/// The configured OCR request fields reach every raster, with a page's own
/// fields merged over the base for that page only.
#[test]
#[serial]
fn ocr_page_request_fields_merge_over_the_base() {
    let lib = Library::init();
    let input = PdfInput::Path(fixture("page_labels.pdf"));
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let probe = LiteParse::new(everything_config());
    let extracted = stages::extract(&document, &probe.extract_request(None, usize::MAX)).unwrap();
    let numbers: Vec<u32> = extracted
        .pages
        .iter()
        .map(|p| p.page_number as u32)
        .collect();
    assert!(numbers.len() >= 2, "fixture needs two pages");
    let fields = |pairs: &[(&str, &str)]| -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let parser = LiteParse::new(LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_request_fields: fields(&[("correct_rotation", "true"), ("return_word_boxes", "true")]),
        ocr_page_request_fields: [(numbers[0], fields(&[("correct_rotation", "false")]))].into(),
        ..everything_config()
    });
    let options = stages::OcrRenderOptions {
        max_rasters: 0,
        selection: Some(numbers.iter().copied().collect()),
        ..parser.ocr_render_options(false, &extracted)
    };
    let (rasters, _) = stages::render_for_ocr(&document, &extracted.pages, 0, &options).unwrap();
    let got: BTreeMap<u32, BTreeMap<String, String>> = rasters
        .iter()
        .map(|r| (r.page_number as u32, r.request_fields.clone()))
        .collect();
    let want: BTreeMap<u32, BTreeMap<String, String>> = numbers
        .iter()
        .map(|&n| {
            let rotate = if n == numbers[0] { "false" } else { "true" };
            let page_fields = [("correct_rotation", rotate), ("return_word_boxes", "true")]
                .map(|(k, v)| (k.to_string(), v.to_string()));
            (n, BTreeMap::from(page_fields))
        })
        .collect();
    assert_eq!(got, want);
}

/// An explicit OCR page selection bypasses the complexity gate: a text-dense
/// page that scoring would never send to OCR is rastered anyway, and pages
/// outside the selection are skipped.
#[tokio::test]
#[serial]
async fn render_for_ocr_selection_overrides_complexity_gate() {
    let parser = LiteParse::new(everything_config());
    let lib = Library::init();
    let input = PdfInput::Path(fixture("sample.pdf"));
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let pages = stages::extract(&document, &parser.extract_request(None, usize::MAX))
        .unwrap()
        .pages;
    let first = pages[0].page_number as u32;
    // An image for a native-text page must not force OCR or even open its
    // image file. The explicit selection below can still override the gate.
    let gated_options = stages::OcrRenderOptions {
        page_images: std::collections::HashMap::from([(first, "missing-page-image.png".into())]),
        ..Default::default()
    };
    let gated = stages::render_for_ocr(&document, &pages, 0, &gated_options)
        .unwrap()
        .0;
    assert!(
        gated.iter().all(|r| r.page_number as u32 != first),
        "sample.pdf page 1 has native text and should not be rastered by the scoring gate"
    );
    let options = stages::OcrRenderOptions {
        selection: Some([first].into_iter().collect()),
        ..stages::OcrRenderOptions::default()
    };
    let (rasters, next) = stages::render_for_ocr(&document, &pages, 0, &options).unwrap();
    assert_eq!(next, pages.len());
    assert_eq!(rasters.len(), 1);
    assert_eq!(rasters[0].page_number as u32, first);
    assert!(rasters[0].has_native_text);
    let (width, height) = rasters[0].image.dimensions();
    assert!(width > 0 && height > 0);
    // The raster's pixels survive the boundary as base64, not a number array.
    let json = serde_json::to_value(&rasters[0]).unwrap();
    assert!(json["image"]["data"].is_string());
}

/// A hand-built outcome for a page that is not being merged is an error,
/// not a panic.
#[test]
fn merge_ocr_rejects_outcome_for_unknown_page() {
    let mut pages: Vec<Page> = Vec::new();
    let outcome = stages::PageOcrOutcome {
        page_number: 7,
        dpi: 150.0,
        has_native_text: false,
        image_rects: Vec::new(),
        replace_native: false,
        results: vec![OcrResult {
            text: "x".into(),
            bbox: [0.0, 0.0, 10.0, 10.0],
            confidence: 1.0,
            polygon: None,
            rotation: None,
            words: Vec::new(),
            faint: false,
        }],
        error: None,
    };
    let err = stages::merge_ocr(&mut pages, vec![outcome], false, false).unwrap_err();
    assert!(err.to_string().contains("page 7"), "{err}");
}

/// Sanity check on the round-trip helper itself: a page with every optional
/// field populated survives serde unchanged, including the fields the public
/// JSON output omits (word boxes, graphics, structure nodes, image refs).
#[tokio::test]
#[serial]
async fn extracted_pages_round_trip_keeps_internal_fields() {
    let parser = LiteParse::new(everything_config());
    let lib = Library::init();
    let input = PdfInput::Path(fixture("sample.pdf"));
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let pages = stages::extract(&document, &parser.extract_request(None, usize::MAX))
        .unwrap()
        .pages;
    let has_words = pages
        .iter()
        .any(|p| p.text_items.iter().any(|i| !i.words.is_empty()));
    assert!(has_words, "fixture should produce word boxes");
    let back = round_trip(pages.clone(), "Vec<Page>");
    for (a, b) in pages.iter().zip(&back) {
        assert_eq!(a.text_items.len(), b.text_items.len());
        assert_eq!(a.graphics.len(), b.graphics.len());
        assert_eq!(a.struct_nodes.len(), b.struct_nodes.len());
        assert_eq!(a.image_refs.len(), b.image_refs.len());
        for (x, y) in a.text_items.iter().zip(&b.text_items) {
            assert_eq!(x.words.len(), y.words.len());
        }
    }
}

/// `extract` over a page subset must give each page what one call over the whole
/// document gives it, on the same open document, so a caller can extract page by
/// page (or batch by batch) without reopening. Extraction mutates the document
/// (widget flattening), so this is not automatic; see
/// `widget_text_survives_extracting_an_earlier_page_first` for the case that broke.
#[tokio::test]
#[serial]
async fn extract_page_by_page_equals_one_call_on_one_document() {
    if skip_integration() {
        return;
    }
    let parser = LiteParse::new(LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        output_format: OutputFormat::Markdown,
        ..LiteParseConfig::default()
    });
    let lib = Library::init();
    let mut flattened_pages = 0;
    for pdf in corpus_pdfs() {
        let input = PdfInput::Path(pdf.clone());
        let Ok(document) = stages::open(&lib, &input, None, &[]) else {
            continue;
        };
        let Ok(whole) = stages::extract(&document, &parser.extract_request(None, usize::MAX))
        else {
            continue;
        };
        flattened_pages += whole.flattened_page_numbers.len();
        drop(document);
        let document = stages::open(&lib, &input, None, &[]).unwrap();
        for expected in &whole.pages {
            let target = [expected.page_number as u32];
            let one = stages::extract(
                &document,
                &parser.extract_request(Some(&target), usize::MAX),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&one.pages[0]).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "{pdf} page {}: extracted alone differs from the whole-document call",
                expected.page_number
            );
        }
    }
    assert!(
        flattened_pages > 1,
        "the corpus should have a document with several flattened form pages"
    );
}

/// Two pages, each with a text widget painting a running header, where the form's
/// only listed field is a signature on page 1: the header widgets are not in
/// `/Fields`. This is how a 2009 government gazette in the platform's corpus is
/// built. Flattening page 1 removes the signature field, and pdfium then drops the
/// empty `/AcroForm`, so the document's form type reads 0 from then on.
fn signed_form_with_orphan_header_widgets_pdf() -> Vec<u8> {
    use lopdf::{Document, Object, Stream, StringFormat, dictionary};
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let mut page_ids = Vec::new();
    let mut signature_id = None;
    for body in ["First page body", "Second page body"] {
        let page_id = doc.new_object_id();
        let appearance = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 200.into(), 20.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "Helv" => font_id } },
            },
            b"BT /Helv 12 Tf 2 5 Td (Running header) Tj ET".to_vec(),
        ));
        let header_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "P" => page_id,
            "T" => Object::String(b"header".to_vec(), StringFormat::Literal),
            "V" => Object::String(b"Running header".to_vec(), StringFormat::Literal),
            "Rect" => vec![50.into(), 750.into(), 250.into(), 770.into()], "F" => 4,
            "AP" => dictionary! { "N" => appearance },
        });
        let mut annots = vec![Object::Reference(header_id)];
        if signature_id.is_none() {
            let id = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "P" => page_id,
                "T" => Object::String(b"Signature1".to_vec(), StringFormat::Literal),
                "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()], "F" => 132,
            });
            annots.push(Object::Reference(id));
            signature_id = Some(id);
        }
        let content = format!("BT /Helv 11 Tf 50 600 Td ({body}) Tj ET");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "Helv" => font_id } },
                "Annots" => annots,
                "Contents" => content_id,
            }),
        );
        page_ids.push(page_id);
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
            "Count" => 2,
        }),
    );
    let acroform_id = doc.add_object(dictionary! {
        "Fields" => vec![Object::Reference(signature_id.expect("page 1 has the signature"))],
        "SigFlags" => 3,
    });
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => acroform_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[tokio::test]
#[serial]
async fn widget_text_survives_extracting_an_earlier_page_first() {
    let parser = LiteParse::new(LiteParseConfig {
        // the heuristic pipeline the stages compose (an installed ocria-nano package would add LayoutNet)
        ocr_backend: Some(OcrBackend::Tesseract),
        output_format: OutputFormat::Markdown,
        ..LiteParseConfig::default()
    });
    let lib = Library::init();
    let input = PdfInput::Bytes(signed_form_with_orphan_header_widgets_pdf());
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let texts: Vec<String> = [1u32, 2]
        .iter()
        .map(|&n| {
            let target = [n];
            let extracted = stages::extract(
                &document,
                &parser.extract_request(Some(&target), usize::MAX),
            )
            .unwrap();
            assert_eq!(
                extracted.flattened_page_numbers,
                [n],
                "page {n} widgets flattened"
            );
            extracted.pages[0]
                .text_items
                .iter()
                .map(|item| item.text.as_str())
                .collect()
        })
        .collect();
    assert!(texts[0].contains("Running header"), "page 1: {}", texts[0]);
    assert!(texts[1].contains("Running header"), "page 2: {}", texts[1]);
}

/// A 24x24 pt page filled by a synthetic 100x100 px (300 dpi) dot-screen image
/// (2x2 px dots every 6 px), stored at `bits` per pixel.
fn dot_screen_pdf(bits: u8) -> Vec<u8> {
    let (w, h) = (100usize, 100usize);
    let ink = |x: usize, y: usize| x % 6 < 2 && y % 6 < 2;
    let mut data = Vec::new();
    for y in 0..h {
        if bits == 1 {
            // DeviceGray 1 bpc: 0 = black, rows padded to a byte.
            let mut row = vec![0xFFu8; w.div_ceil(8)];
            for x in (0..w).filter(|&x| ink(x, y)) {
                row[x / 8] &= !(0x80 >> (x % 8));
            }
            data.extend(row);
        } else {
            data.extend((0..w).map(|x| if ink(x, y) { 0u8 } else { 255 }));
        }
    }
    let content = b"q 24 0 0 24 0 0 cm /Im1 Do Q";
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 24 24] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content, b"\nendstream"].concat(),
        [
            format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent {bits} /Length {} >>\nstream\n",
                data.len()
            )
            .as_bytes(),
            &data,
            b"\nendstream",
        ]
        .concat(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// Count of dark raster pixels after rendering the dot screen for OCR at 300 dpi.
fn dark_pixels(bits: u8, despeckle: bool) -> usize {
    let lib = Library::init();
    // pdfium reads the bytes in place, so they must outlive `document`.
    let input = PdfInput::Bytes(dot_screen_pdf(bits));
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let parser = LiteParse::new(LiteParseConfig::default());
    let pages = stages::extract(&document, &parser.extract_request(None, usize::MAX))
        .unwrap()
        .pages;
    let options = stages::OcrRenderOptions {
        dpi: 300.0, // 1 image px per raster px
        grayscale: true,
        despeckle_scans: despeckle,
        ..stages::OcrRenderOptions::default()
    };
    let (rasters, _) = stages::render_for_ocr(&document, &pages, 0, &options).unwrap();
    assert_eq!(rasters.len(), 1, "an image-only page needs OCR");
    rasters[0]
        .image
        .pixels(true)
        .unwrap()
        .iter()
        .filter(|&&p| p < 128)
        .count()
}

/// Only 1-bit full-page scans get despeckled, and only with the option on.
#[test]
#[serial]
fn despeckle_scans_only_touches_one_bit_scans() {
    assert!(dark_pixels(1, false) > 0);
    assert!(
        dark_pixels(8, true) > 0,
        "8-bit scan must not be despeckled"
    );
    assert_eq!(
        dark_pixels(1, true),
        0,
        "1-bit dot screen should be despeckled"
    );
}
