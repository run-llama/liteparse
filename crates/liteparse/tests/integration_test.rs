use std::path::Path;

use liteparse::config::{CropBox, OutputFormat, ScreenshotFormat};
use liteparse::conversion::convert_data_to_pdf;
use liteparse::ocr_merge::ComplexityReason;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, PixelFormat};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn test_screenshot_image_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let lit = LiteParse::new(LiteParseConfig::default());
    let results = lit
        .screenshot("../../integration_tests_data/receipt.png", None)
        .await
        .expect("Should be able to screenshot converted image");
    assert_eq!(results.len(), 1);
    assert!(results[0].width > 0);
    assert!(results[0].height > 0);
    assert!(!results[0].image_bytes.is_empty());
}

#[tokio::test]
#[serial]
async fn test_screenshot_pdf_integration() {
    let lit = LiteParse::new(LiteParseConfig::default());
    let results = lit
        .screenshot("../../integration_tests_data/sample.pdf", None)
        .await
        .expect("Should be able to screenshot PDF");
    assert_eq!(results.len(), 1);
    assert!(!results[0].image_bytes.is_empty());
}

#[tokio::test]
#[serial]
async fn test_parse_can_return_screenshots() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        extract_screenshots: true,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("Should parse and render PDF pages");

    assert_eq!(parsed.screenshots.len(), parsed.pages.len());
    assert_eq!(
        parsed.screenshots[0].page_num,
        parsed.pages[0].page_number as u32
    );
    assert!(
        parsed.screenshots[0]
            .image_bytes
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
}

/// Raw screenshots hold exactly the pixels the PNG decodes to, from both
/// `screenshot` and `parse`.
#[tokio::test]
#[serial]
async fn test_raw_screenshots_match_png_pixels() {
    let pdf = "../../integration_tests_data/sample.pdf";
    let parser = |screenshot_format| {
        LiteParse::new(LiteParseConfig {
            ocr_enabled: false,
            extract_screenshots: true,
            screenshot_format,
            ..LiteParseConfig::default()
        })
    };
    let png_shots = parser(ScreenshotFormat::Png)
        .screenshot(pdf, None)
        .await
        .expect("Should render PNG");
    let raw = parser(ScreenshotFormat::Raw);
    let raw_shots = raw.screenshot(pdf, None).await.expect("Should render raw");
    let parsed = raw.parse(pdf).await.expect("Should parse and render raw");

    assert!(!png_shots.is_empty());
    assert_eq!(png_shots[0].stride, None);
    assert_eq!(png_shots[0].pixel_format, None);
    for shots in [&raw_shots, &parsed.screenshots] {
        assert_eq!(shots.len(), png_shots.len());
        for (shot, png) in shots.iter().zip(&png_shots) {
            assert_eq!((shot.width, shot.height), (png.width, png.height));
            assert_eq!(shot.stride, Some(shot.width * 4));
            assert_eq!(shot.pixel_format, Some(PixelFormat::Rgba8));
            let decoded = image::load_from_memory(&png.image_bytes)
                .unwrap()
                .to_rgba8();
            assert!(shot.image_bytes == decoded.into_raw(), "pixels differ");
        }
    }
}

#[tokio::test]
async fn test_screenshot_rejects_text_file() {
    let dir = tempfile::tempdir().unwrap();
    let txt_path = dir.path().join("notes.txt");
    std::fs::write(&txt_path, "hello").unwrap();
    let lit = LiteParse::new(LiteParseConfig::default());
    let err = lit
        .screenshot(txt_path.to_str().unwrap(), None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Cannot screenshot text-based format"));
}

#[tokio::test]
#[serial]
async fn test_convert_data_to_pdf_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let fixture_path = "../../integration_tests_data/receipt.png";
    let data = tokio::fs::read(fixture_path)
        .await
        .expect("Should be able to read file");
    let (converted, _temps) = convert_data_to_pdf(data, None)
        .await
        .expect("Should be able to convert data to PDF");
    assert!(Path::new(&converted.pdf_path).exists());
}

#[tokio::test]
#[serial]
async fn test_parse_bytes_image_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let fixture_path = "../../integration_tests_data/receipt.png";
    let lit = LiteParse::new(LiteParseConfig::default());
    let data = tokio::fs::read(fixture_path)
        .await
        .expect("Should be able to read file");
    let input = PdfInput::Bytes(data);
    let parsed = lit
        .parse_input(input)
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 1);
    assert_eq!(parsed.total_pages, 1);
}

#[tokio::test]
#[serial]
async fn test_total_pages_precedes_target_page_filtering() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        target_pages: Some("2".into()),
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/filled_acroform.pdf")
        .await
        .expect("Should be able to parse a selected page");

    assert_eq!(parsed.total_pages, 3);
    assert_eq!(parsed.pages.len(), 1);
    assert_eq!(parsed.pages[0].page_number, 2);
}

/// Batching must not change what any individual page parses to — only how many
/// pages are materialized at once.
#[tokio::test]
#[serial]
async fn test_batch_parse_matches_whole_document() {
    let config = || LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    };
    let path = "../../integration_tests_data/filled_acroform.pdf";

    let whole = LiteParse::new(config())
        .parse(path)
        .await
        .expect("whole-document parse should succeed");

    let mut session = LiteParse::new(config())
        .open_batch_session(PdfInput::Path(path.to_string()), 2)
        .await
        .expect("should open a session");
    assert_eq!(session.total_pages(), whole.total_pages);

    let mut batches = Vec::new();
    while let Some(batch) = session.next_batch().await.expect("batch should parse") {
        batches.push(batch);
    }

    // 3 pages at 2 per batch: [1-2], [3-3].
    assert_eq!(batches.len(), 2);
    assert_eq!((batches[0].start_page, batches[0].end_page), (1, 2));
    assert_eq!((batches[1].start_page, batches[1].end_page), (3, 3));

    let batched: Vec<_> = batches.iter().flat_map(|b| b.result.pages.iter()).collect();
    assert_eq!(batched.len(), whole.pages.len());
    for (got, want) in batched.iter().zip(&whole.pages) {
        assert_eq!(got.page_number, want.page_number);
        assert_eq!(got.text, want.text);
    }
    for batch in &batches {
        assert_eq!(batch.result.total_pages, whole.total_pages);
    }
}

/// `max_pages` bounds the session the same way it bounds a whole parse, and a
/// batch size larger than the document collapses to a single batch.
#[tokio::test]
#[serial]
async fn test_batch_parse_respects_max_pages() {
    let mut session = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        max_pages: 2,
        ..LiteParseConfig::default()
    })
    .open_batch_session(
        PdfInput::Path("../../integration_tests_data/filled_acroform.pdf".to_string()),
        100,
    )
    .await
    .expect("should open a session");

    let first = session
        .next_batch()
        .await
        .expect("batch should parse")
        .expect("a first batch");
    assert_eq!(session.total_pages(), 3, "reports the source page count");
    assert_eq!((first.start_page, first.end_page), (1, 2));
    assert_eq!(first.result.pages.len(), 2);
    assert!(
        session.next_batch().await.expect("clean end").is_none(),
        "max_pages should end the session before page 3"
    );
}

/// An explicit page selection and generated batch ranges are ambiguous
/// together, so the combination is rejected up front.
#[tokio::test]
#[serial]
async fn test_batch_parse_rejects_target_pages() {
    let opened = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        target_pages: Some("1-2".into()),
        ..LiteParseConfig::default()
    })
    .open_batch_session(
        PdfInput::Path("../../integration_tests_data/filled_acroform.pdf".to_string()),
        25,
    )
    .await;
    assert!(
        opened.is_err(),
        "target_pages + batching should be rejected"
    );
}

#[tokio::test]
#[serial]
async fn test_parse_bytes_office_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let fixture_path = "../../integration_tests_data/sample3.doc";
    let lit = LiteParse::new(LiteParseConfig::default());
    let data = tokio::fs::read(fixture_path)
        .await
        .expect("Should be able to read file");
    let input = PdfInput::Bytes(data);
    let parsed = lit
        .parse_input(input)
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 2);
}

#[tokio::test]
#[serial]
async fn test_parse_image_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let lit = LiteParse::new(LiteParseConfig::default());
    let parsed = lit
        .parse("../../integration_tests_data/receipt.png")
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 1);
}

#[tokio::test]
#[serial]
async fn test_parse_office_doc_integration() {
    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }
    let lit = LiteParse::new(LiteParseConfig::default());
    let parsed = lit
        .parse("../../integration_tests_data/sample3.doc")
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 2);
}

#[tokio::test]
#[serial]
async fn test_parse_pdf_integration() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        extract_document_metadata: true,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 1);
    let doc_meta = parsed.doc_meta.expect("doc_meta requested");
    assert!(doc_meta.file_version.is_some());
    assert_eq!(doc_meta.is_encrypted, Some(false));
    assert!(doc_meta.raw_file_size.is_some_and(|size| size > 0));
    assert!(doc_meta.eof_section_count.is_some_and(|count| count > 0));
    assert_eq!(doc_meta.signature_count, Some(0));
}

/// Provenance is opt-in and stays absent on the default path.
#[tokio::test]
#[serial]
async fn test_doc_meta_absent_unless_requested() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("Should be able to parse");
    assert!(parsed.doc_meta.is_none());
}

#[tokio::test]
#[serial]
async fn test_blocks_absent_unless_requested() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("Should be able to parse");
    assert!(parsed.pages.iter().all(|p| p.blocks.is_none()));
}

/// Blocks are a parallel view of the same classification the Markdown renderer
/// uses, so turning them on must not perturb the rendered Markdown, and every
/// block must report where it came from.
#[tokio::test]
#[serial]
async fn test_extract_blocks_carries_geometry_without_changing_markdown() {
    let base = LiteParseConfig {
        ocr_enabled: false,
        ..LiteParseConfig::default()
    };
    let without = LiteParse::new(base.clone())
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("Should be able to parse");
    let with = LiteParse::new(LiteParseConfig {
        extract_blocks: true,
        ..base
    })
    .parse("../../integration_tests_data/sample.pdf")
    .await
    .expect("Should be able to parse");

    assert_eq!(without.text, with.text, "markdown must be unchanged");

    let blocks = with.pages[0]
        .blocks
        .as_ref()
        .expect("blocks should be populated");
    assert!(!blocks.is_empty());
    assert!(
        blocks.iter().all(|b| b.bbox.is_some()),
        "every block on a text page should be located"
    );
    // Boxes describe real page regions, not placeholders.
    assert!(blocks.iter().all(|b| {
        let r = b.bbox.as_ref().unwrap();
        r.width > 0.0 && r.height > 0.0
    }));
    // Blocks come back in reading order (top-to-bottom on a single-column page).
    let ys: Vec<f32> = blocks.iter().map(|b| b.bbox.as_ref().unwrap().y).collect();
    assert!(
        ys.windows(2).all(|w| w[0] <= w[1]),
        "blocks should be in reading order, got {ys:?}"
    );
    // Every block links back to the page's text items: in bounds, sorted,
    // present on every text-bearing block, and never shared between blocks.
    let n_items = with.pages[0].text_items.len();
    let mut seen = std::collections::HashSet::new();
    for b in blocks {
        assert!(b.text_item_indices.iter().all(|&i| i < n_items));
        assert!(b.text_item_indices.windows(2).all(|w| w[0] < w[1]));
        assert!(
            matches!(b.kind.as_str(), "rule" | "figure") || !b.text_item_indices.is_empty(),
            "{} block carries no text items",
            b.kind
        );
        for &i in &b.text_item_indices {
            assert!(seen.insert(i), "item {i} attributed to two blocks");
        }
        let cells = b
            .header
            .iter()
            .flatten()
            .chain(b.rows.iter().flatten().flatten());
        for cell in cells {
            assert!(cell.text_item_indices.iter().all(|&i| i < n_items));
            assert!(
                cell.text_item_indices
                    .iter()
                    .all(|i| b.text_item_indices.contains(i))
            );
        }
    }
}

#[tokio::test]
#[serial]
async fn test_parse_bytes_pdf_integration() {
    let fixture_path = "../../integration_tests_data/sample.pdf";
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        extract_document_metadata: true,
        ..LiteParseConfig::default()
    });
    let data = tokio::fs::read(fixture_path)
        .await
        .expect("Should be able to read file");
    let expected_size = data.len() as u64;
    let input = PdfInput::Bytes(data);
    let parsed = lit
        .parse_input(input)
        .await
        .expect("Should be able to parse");
    assert_eq!(parsed.pages.len(), 1);
    assert_eq!(
        parsed.doc_meta.and_then(|meta| meta.raw_file_size),
        Some(expected_size)
    );
}

/// Stress test: many concurrent `parse_input` calls on a multi-threaded
/// tokio runtime through a single `Arc<LiteParse>`. Before the PDFium
/// process-global lock was introduced, this scenario caused malloc
/// double-free / heap corruption because PDFium FFI is not thread-safe.
///
/// We intentionally do **not** use `#[serial]` here — this test must run
/// concurrently with itself (across tasks within the test) to exercise the
/// lock. Other tests in this file are `#[serial]` so they won't race.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_concurrent_parse_does_not_crash() {
    use std::sync::Arc;
    use tokio::task::JoinSet;

    let env_var = std::env::var("SKIP_INTEGRATION_TESTS");
    if let Ok(v) = env_var
        && v == "yes"
    {
        return;
    }

    let lit = Arc::new(LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    }));

    let bytes = tokio::fs::read("../../integration_tests_data/sample.pdf")
        .await
        .expect("fixture exists");

    let mut set: JoinSet<usize> = JoinSet::new();
    for _ in 0..16 {
        let lit = lit.clone();
        let bytes = bytes.clone();
        set.spawn(async move {
            let parsed = lit
                .parse_input(PdfInput::Bytes(bytes))
                .await
                .expect("parse should succeed");
            parsed.pages.len()
        });
    }

    let mut total = 0;
    while let Some(joined) = set.join_next().await {
        total += joined.expect("task panicked");
    }
    // 16 tasks × 1 page each
    assert_eq!(total, 16);
}

/// A page whose only text is painted by an annotation's `/AP /N` appearance
/// stream extracts as empty (PDFium tokenizes the page content stream only),
/// so it must be distinguishable from a genuinely blank page. See issue #378.
#[tokio::test]
#[serial]
async fn test_annotation_text_complexity_reason() {
    let lit = LiteParse::new(LiteParseConfig::default());
    let stats = lit
        .is_complex(PdfInput::Path(
            "../../integration_tests_data/annotation_text.pdf".into(),
        ))
        .await
        .expect("is_complex should succeed");

    assert_eq!(stats.len(), 1);
    let page = &stats[0];
    assert_eq!(page.text_length, 0, "annotation text is not extractable");
    assert!(page.needs_ocr);
    assert!(page.reasons.contains(&ComplexityReason::NoText));
    assert!(
        page.reasons.contains(&ComplexityReason::AnnotationText),
        "expected annotation-text, got {:?}",
        page.reasons
    );
}

/// Filled AcroForm values are visible page content even though PDFium's text
/// API does not expose widget appearance streams until they are flattened.
#[tokio::test]
#[serial]
async fn test_filled_acroform_values_are_extracted_as_text() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        ..Default::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/filled_acroform.pdf")
        .await
        .expect("filled form should parse");

    // See scripts/generate_filled_acroform_fixture.py for what each widget
    // is meant to exercise.
    for (expected, case) in [
        (
            "ACROFORM-CUSTOMER-7319",
            "painted directly by the appearance",
        ),
        ("2026-07-28", "painted through a nested form XObject"),
        ("50.00", "painted by the appearance and the content stream"),
    ] {
        assert_eq!(
            parsed.text.matches(expected).count(),
            1,
            "visible form value should appear exactly once ({case}): {expected}"
        );
        assert!(
            parsed.pages[0]
                .text_items
                .iter()
                .any(|item| item.text.contains(expected)),
            "form value should be a positioned text item ({case}): {expected}"
        );
    }
    assert!(
        !parsed.text.contains("DEFAULT-ONLY-SHOULD-NOT-APPEAR"),
        "an unpainted default choice must not be treated as a filled value"
    );
    assert!(
        !parsed.text.contains("ANNOTATION-ONLY-SHOULD-NOT-APPEAR"),
        "non-widget annotation appearances must not become page text"
    );
    assert!(
        !parsed.text.contains("HIDDEN-SHOULD-NOT-APPEAR"),
        "a hidden widget is never rendered, so its value is not visible text"
    );
    // Flattening replaces the page content under a widget rect with that
    // widget's appearance, so page text drawn there is dropped unless it is
    // put back. This label sits inside the `amount` rect and no appearance
    // reproduces it.
    assert_eq!(
        parsed.text.matches("PREPRINTED-LABEL").count(),
        1,
        "page text under a widget rect must survive flattening exactly once"
    );
    assert!(
        parsed.pages[0].form_fields.is_none(),
        "default text extraction must not enable structured form metadata"
    );
    // Page 3's only annotation paints its value through a nested form XObject.
    // Nothing else on that page would trigger a flatten, so this fails unless
    // the appearance walk descends into form objects.
    assert!(
        parsed.pages[2]
            .text_items
            .iter()
            .any(|item| item.text.contains("NESTED-ONLY-VALUE")),
        "a widget whose value is painted only through a nested form XObject \
         must still be detected and flattened"
    );

    let with_metadata = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        extract_annotations: true,
        extract_form_fields: true,
        ..Default::default()
    })
    .parse("../../integration_tests_data/filled_acroform.pdf")
    .await
    .expect("filled form should parse with structured metadata");

    assert_eq!(
        with_metadata.pages[0].annotations.as_ref().unwrap().len(),
        6
    );
    assert!(
        with_metadata.pages[0]
            .annotations
            .as_ref()
            .unwrap()
            .iter()
            .any(|annotation| {
                annotation.subtype == "freetext"
                    && annotation.contents.as_deref() == Some("ANNOTATION-ONLY-SHOULD-NOT-APPEAR")
            }),
        "non-widget annotation metadata should remain available when requested"
    );
    let fields = with_metadata.pages[0].form_fields.as_ref().unwrap();
    assert_eq!(fields.len(), 5);
    assert!(fields.iter().any(|field| {
        field.name.as_deref() == Some("customer_name")
            && field.value.as_deref() == Some("ACROFORM-CUSTOMER-7319")
    }));
    assert!(fields.iter().any(|field| {
        field.name.as_deref() == Some("default_only_choice")
            && field.value.as_deref() == Some("DEFAULT-ONLY-SHOULD-NOT-APPEAR")
    }));
    assert_eq!(
        with_metadata.pages[1].annotations.as_ref().unwrap().len(),
        1
    );
    let second_page_fields = with_metadata.pages[1].form_fields.as_ref().unwrap();
    assert_eq!(second_page_fields.len(), 1);
    assert_eq!(
        second_page_fields[0].name.as_deref(),
        Some("complexity_sentinel")
    );
    assert_eq!(second_page_fields[0].value.as_deref(), Some("OK"));
    let third_page_fields = with_metadata.pages[2].form_fields.as_ref().unwrap();
    assert_eq!(third_page_fields.len(), 1);
    assert_eq!(third_page_fields[0].name.as_deref(), Some("nested_only"));

    // Complexity sees the flattened text. `AnnotationText` means "the text is
    // there, just outside the extractable surface" — once a widget value has
    // been promoted into page content that no longer holds, so the reason must
    // not fire and the page must not be routed to OCR to recover text the
    // parser already returned. `test_annotation_text_complexity_reason` covers
    // the non-widget appearance text the reason still exists for.
    let complexity = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        ..Default::default()
    })
    .is_complex(PdfInput::Path(
        "../../integration_tests_data/filled_acroform.pdf".into(),
    ))
    .await
    .expect("complexity analysis should run on the flattened document");
    assert_eq!(complexity.len(), 3);
    assert!(
        !complexity[1]
            .reasons
            .contains(&ComplexityReason::AnnotationText),
        "widget text is extractable after flattening, so it is not annotation-only text"
    );
}

/// A blank multi-page PDF: no text, so every page is text-poor and routes to
/// OCR. Pages take distinct sizes so each page's raster is uniquely
/// identifiable by the dimensions the OCR engine receives.
fn blank_pdf(page_sizes: &[(u32, u32)]) -> Vec<u8> {
    let kids: Vec<String> = (0..page_sizes.len())
        .map(|i| format!("{} 0 R", i + 3))
        .collect();
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_sizes.len()
        )
        .into_bytes(),
    ];
    for (width, height) in page_sizes {
        objects.push(
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >>")
                .into_bytes(),
        );
    }
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF",
            objects.len() + 1,
            xref
        )
        .as_bytes(),
    );
    pdf
}

/// An OCR engine that reports each raster's dimensions as its recognized
/// text (so misrouted rasters are detectable per page), counts calls, and
/// tracks the concurrent-recognition high-water mark (so the round structure
/// itself is observable: serialized rounds of one page cap it at 1).
struct ProbeEngine {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    peak_in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl liteparse::ocr::OcrEngine for ProbeEngine {
    fn name(&self) -> &str {
        "probe"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _image_data: &'c [u8],
        width: u32,
        height: u32,
        _options: &'b liteparse::ocr::OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Vec<liteparse::ocr::OcrResult>,
                        Box<dyn std::error::Error + Send + Sync>,
                    >,
                > + Send
                + '_,
        >,
    > {
        use std::sync::atomic::Ordering;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let now_in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_in_flight
            .fetch_max(now_in_flight, Ordering::SeqCst);
        let in_flight = self.in_flight.clone();
        Box::pin(async move {
            // Hold the slot briefly so overlapping recognitions overlap
            // observably; a serialized round of one page keeps the peak at 1.
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(vec![liteparse::ocr::OcrResult {
                text: format!("DIM{width}x{height}"),
                bbox: [10.0, 10.0, 200.0, 40.0],
                confidence: 0.99,
                polygon: None,
                rotation: None,
                words: Vec::new(),
                faint: false,
            }])
        })
    }
}

struct RefillProbeEngine {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    peak_in_flight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    first_in_flight: std::sync::Arc<std::sync::atomic::AtomicBool>,
    refilled_while_first_in_flight: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl liteparse::ocr::OcrEngine for RefillProbeEngine {
    fn name(&self) -> &str {
        "refill-probe"
    }

    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _image_data: &'c [u8],
        _width: u32,
        _height: u32,
        _options: &'b liteparse::ocr::OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Vec<liteparse::ocr::OcrResult>,
                        Box<dyn std::error::Error + Send + Sync>,
                    >,
                > + Send
                + '_,
        >,
    > {
        use std::sync::atomic::Ordering;

        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_in_flight.fetch_max(active, Ordering::SeqCst);
        if call == 0 {
            self.first_in_flight.store(true, Ordering::SeqCst);
        } else if call >= 2 && self.first_in_flight.load(Ordering::SeqCst) {
            self.refilled_while_first_in_flight
                .store(true, Ordering::SeqCst);
        }

        let first_in_flight = self.first_in_flight.clone();
        let in_flight = self.in_flight.clone();
        Box::pin(async move {
            if call == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                first_in_flight.store(false, Ordering::SeqCst);
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(Vec::new())
        })
    }
}

#[tokio::test]
#[serial]
async fn test_ocr_worker_is_refilled_before_slowest_request_finishes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let refilled = Arc::new(AtomicBool::new(false));
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: true,
        num_workers: 2,
        dpi: Some(72.0),
        quiet: true,
        ..Default::default()
    })
    .with_ocr_engine(Arc::new(RefillProbeEngine {
        calls: calls.clone(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak_in_flight: peak.clone(),
        first_in_flight: Arc::new(AtomicBool::new(false)),
        refilled_while_first_in_flight: refilled.clone(),
    }));

    parser
        .parse_input(PdfInput::Bytes(blank_pdf(&[(200, 200); 4])))
        .await
        .expect("OCR parse should succeed");

    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert!(
        refilled.load(Ordering::SeqCst),
        "a free OCR worker should start the next page without waiting for the slowest request"
    );
}

/// OCR keeps a bounded window of `num_workers` rendered pages. Every page must
/// be recognized exactly once and each page's OCR text must land on the page
/// whose raster produced it — distinct page sizes make a misroute visible when
/// the document is reopened to refill the window. `num_workers: 1` serializes
/// recognition; `num_workers: 4` overlaps the whole four-page document. Both
/// must agree page-for-page.
#[tokio::test]
#[serial]
async fn test_ocr_rounds_cover_every_page_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Distinct sizes so a raster delivered to the wrong page is detectable.
    let page_sizes: [(u32, u32); 4] = [(612, 792), (400, 500), (300, 300), (500, 900)];
    let expected_texts: Vec<String> = page_sizes
        .iter()
        .map(|(width, height)| {
            let scale = 150.0 / 72.0;
            format!(
                "DIM{}x{}",
                (*width as f32 * scale).round() as u32,
                (*height as f32 * scale).round() as u32
            )
        })
        .collect();

    let run = |num_workers: usize| {
        let calls = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let engine = ProbeEngine {
            calls: calls.clone(),
            in_flight: Arc::new(AtomicUsize::new(0)),
            peak_in_flight: peak.clone(),
        };
        let parser = LiteParse::new(LiteParseConfig {
            ocr_enabled: true,
            num_workers,
            dpi: Some(150.0),
            quiet: true,
            ..Default::default()
        })
        .with_ocr_engine(std::sync::Arc::new(engine));
        (parser, calls, peak)
    };

    let assert_pages_carry_own_rasters = |result: &liteparse::ParseResult, label: &str| {
        assert_eq!(result.pages.len(), page_sizes.len(), "{label}: page count");
        for (page, expected) in result.pages.iter().zip(&expected_texts) {
            let text: String = page
                .text_items
                .iter()
                .map(|item| item.text.as_str())
                .collect();
            assert!(
                text.contains(expected.as_str()),
                "{label}: page {} carries {text:?}, expected {expected:?} — OCR text landed on the wrong page",
                page.page_number
            );
        }
    };

    // A one-page window keeps recognition fully serialized.
    let (parser, calls, peak) = run(1);
    let serialized = parser
        .parse_input(PdfInput::Bytes(blank_pdf(&page_sizes)))
        .await
        .expect("single-page-round OCR parse should succeed");
    assert_pages_carry_own_rasters(&serialized, "rounds of 1");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        page_sizes.len(),
        "one recognition per page"
    );
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "num_workers=1 must serialize recognition"
    );

    // A window wide enough for the document overlaps recognition while
    // preserving identical routing.
    let (parser, calls, peak) = run(4);
    let overlapped = parser
        .parse_input(PdfInput::Bytes(blank_pdf(&page_sizes)))
        .await
        .expect("single-round OCR parse should succeed");
    assert_pages_carry_own_rasters(&overlapped, "rounds of 4");
    assert_eq!(calls.load(Ordering::SeqCst), page_sizes.len());
    assert!(
        peak.load(Ordering::SeqCst) > 1,
        "num_workers=4 over 4 pages must overlap recognition within the round"
    );
}

/// The initial window is bounded by rasters rendered, not by page span, so
/// OCR-needing pages sparsely scattered through a mostly-native-text document
/// still fill the worker pool and recognize concurrently.
///
/// This guards a real regression: bounding the round by page span instead
/// made each round contain only the OCR-needing pages that happened to fall
/// inside its span — often one or two — which starved the worker pool and
/// serialized recognition. On this document that was a 2.4x wall-clock loss
/// at realistic OCR latency, with no test failing.
#[tokio::test]
#[serial]
async fn test_ocr_rounds_fill_across_sparse_pages() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    // Fewer workers than the fixture's OCR pages (4: 2 sparse-text, 3 with images, overlapping),
    // so the window has more than one round of pages to fill across native-text pages.
    let workers = 3;
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: true,
        num_workers: workers,
        dpi: Some(72.0), // Small rasters: this test is about scheduling, not pixels.
        quiet: true,
        ..Default::default()
    })
    .with_ocr_engine(std::sync::Arc::new(ProbeEngine {
        calls: calls.clone(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak_in_flight: peak.clone(),
    }));

    let result = parser
        .parse("../../demo/docs/apple-10k-2024.pdf")
        .await
        .expect("should parse the 10-K with OCR enabled");

    let recognized = calls.load(Ordering::SeqCst);
    assert!(
        recognized > workers,
        "expected the fixture to need OCR on more than one round's worth of pages, got {recognized}"
    );
    assert!(
        result.pages.len() > recognized,
        "fixture should be mostly native text, so OCR pages ({recognized}) must be sparse \
         among its {} pages",
        result.pages.len()
    );
    // The scan-ahead must fill the worker pool even though the OCR-needing
    // pages are interleaved with native-text pages it skips.
    assert_eq!(
        peak.load(Ordering::SeqCst),
        workers,
        "the OCR window must fill to num_workers across skipped pages; a lower peak means \
         the window is being cut short by page span"
    );
}

/// The raw item mode keeps every glyph: the char codes across all
/// items add up to the page's char count minus the generated line breaks it
/// drops, items keep their trailing whitespace, and a generated glyph only
/// ever closes an item.
#[test]
#[serial]
fn raw_text_items_account_for_every_glyph() {
    use liteparse::extract_raw_text_items;

    let lib = pdfium::Library::init();
    let document = lib
        .load_document("../../integration_tests_data/sample.pdf", None)
        .expect("sample.pdf loads");
    let page = document.page(0).expect("page 0 loads");
    let text_page = page.text().expect("text page loads");
    let view_box = page.view_box().expect("page has a bounding box");

    let items = extract_raw_text_items(&page, &text_page, &view_box, None);
    assert!(!items.is_empty(), "sample.pdf page 1 has text");

    let generated_breaks = text_page
        .chars()
        .filter(|c| c.is_generated() && matches!(c.unicode(), 0x0A | 0x0D))
        .count();
    let glyphs_in_items: usize = items.iter().map(|item| item.char_codes.len()).sum();
    assert_eq!(
        glyphs_in_items + generated_breaks,
        text_page.char_count() as usize,
        "every glyph lands in exactly one item"
    );

    for item in &items {
        assert!(!item.text.is_empty() || item.char_codes.iter().all(|&c| c == 0));
        assert!(item.width >= 0.0 && item.height >= 0.0);
        assert!((0.0..std::f32::consts::TAU).contains(&item.angle_radians));
        // A space glyph is always the last glyph of its item.
        let spaces: Vec<usize> = item
            .text
            .char_indices()
            .filter(|(_, c)| c.is_ascii_whitespace())
            .map(|(i, _)| i)
            .collect();
        assert!(
            spaces.iter().all(|&i| i == item.text.len() - 1),
            "whitespace closes an item: {:?}",
            item.text
        );
    }
    let text: String = items.iter().map(|item| item.text.as_str()).collect();
    assert!(
        text.chars().any(|c| c.is_alphabetic()),
        "sample text survives: {text:?}"
    );
}

/// The opt-in entry point returns the same items plus one advance per glyph.
/// Those advances add up to `text_width`, except in an item with a ligature
/// (sample.pdf prints "file" with an fi ligature), where they add up to less.
#[test]
#[serial]
fn glyph_widths_are_opt_in_and_sum_to_text_width() {
    use liteparse::{extract_raw_text_items, extract_raw_text_items_with_glyph_widths};

    let lib = pdfium::Library::init();
    let document = lib
        .load_document("../../integration_tests_data/sample.pdf", None)
        .expect("sample.pdf loads");
    let page = document.page(0).expect("page 0 loads");
    let text_page = page.text().expect("text page loads");
    let view_box = page.view_box().expect("page has a bounding box");

    let plain = extract_raw_text_items(&page, &text_page, &view_box, None);
    let with_widths = extract_raw_text_items_with_glyph_widths(&page, &text_page, &view_box, None);
    assert!(plain.iter().all(|item| item.glyph_widths.is_none()));
    assert!(plain.iter().all(|item| item.glyph_boxes.is_none()));
    assert_eq!(plain.len(), with_widths.len());

    let mut uneven = false;
    let mut ligature = false;
    let mut tight = false;
    for (a, b) in plain.iter().zip(&with_widths) {
        let widths = b.glyph_widths.as_ref().expect("opt-in fills glyph_widths");
        assert_eq!(widths.len(), b.char_codes.len());
        let sum = widths.iter().fold(0.0f32, |sum, w| sum + w);
        if sum < b.text_width {
            ligature = true;
        } else {
            assert_eq!(sum.to_bits(), b.text_width.to_bits(), "{:?}", b.text);
        }
        let boxes = b.glyph_boxes.as_ref().expect("opt-in fills glyph_boxes");
        assert_eq!(boxes.len(), b.char_codes.len());
        // Ink is shorter than the ascent-to-descent cell for most letters.
        tight |= boxes
            .iter()
            .any(|g| g.strict.bottom - g.strict.top < g.loose.bottom - g.loose.top - 0.5);
        let mut b = b.clone();
        b.glyph_widths = None;
        b.glyph_boxes = None;
        assert_eq!(a, &b, "opt-in changes nothing else");
        uneven |= widths
            .windows(2)
            .any(|w| w[0] > 0.0 && w[1] > 0.0 && w[0] != w[1]);
    }
    assert!(
        uneven,
        "a proportional font gives glyphs different advances"
    );
    assert!(ligature, "sample.pdf has an item with a ligature");
    assert!(tight, "strict boxes hug the ink inside the loose cells");
}

/// One page that shows `(\002ce) Tj` in 12 pt Helvetica, where char code 2 is the
/// `fi` ligature and its ToUnicode entry maps it to "fi".
fn ligature_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 72 700 Td (\\002ce) Tj ET\n";
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /X def\n\
                1 begincodespacerange <00> <FF> endcodespacerange\n\
                1 beginbfchar <02> <00660069> endbfchar\n\
                1 beginbfrange <20> <7E> <0020> endbfrange\n\
                endcmap CMapName currentdict /CMap defineresource pop end end\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding \
         /BaseEncoding /WinAnsiEncoding /Differences [2 /fi] >> /ToUnicode 6 0 R >>"
            .to_string(),
        format!("<< /Length {} >>\nstream\n{cmap}endstream", cmap.len()),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    pdf
}

/// Without the opt-in, `text_width` is the Helvetica advances of the item's glyphs:
/// a ligature glyph is read by its char code and each of its two chars carries its
/// whole advance, and a generated space with no font adds 0. With the opt-in, the
/// two chars share the ligature's one advance.
#[test]
#[serial]
fn text_width_reads_char_codes_and_counts_a_missing_width_as_zero() {
    use liteparse::{extract_raw_text_items, extract_raw_text_items_with_glyph_widths};

    let lib = pdfium::Library::init();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ligature.pdf");
    std::fs::write(&path, ligature_pdf()).unwrap();
    let document = lib
        .load_document(path.to_str().unwrap(), None)
        .expect("ligature.pdf loads");
    let page = document.page(0).expect("page 0 loads");
    let text_page = page.text().expect("text page loads");
    let view_box = page.view_box().expect("page has a bounding box");
    let items = extract_raw_text_items(&page, &text_page, &view_box, None);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].text, "fice");
    // Helvetica advances per 1000 em: fi 500, c 500, e 556; at 12 pt.
    assert_eq!(items[0].text_width, 6.0 + 6.0 + 6.0 + 6.672);
    let with_widths = extract_raw_text_items_with_glyph_widths(&page, &text_page, &view_box, None);
    assert_eq!(
        with_widths[0].glyph_widths,
        Some(vec![3.0, 3.0, 6.0, 6.672])
    );

    let document = lib
        .load_document("../../integration_tests_data/diagonal_column.pdf", None)
        .expect("diagonal_column.pdf loads");
    let page = document.page(0).expect("page 0 loads");
    let text_page = page.text().expect("text page loads");
    let view_box = page.view_box().expect("page has a bounding box");
    let generated: Vec<_> = extract_raw_text_items(&page, &text_page, &view_box, None)
        .into_iter()
        .filter(|item| item.char_codes == [0])
        .collect();
    assert!(!generated.is_empty(), "the page has generated spaces");
    assert!(generated.iter().all(|item| item.text_width == 0.0));
}

/// A page whose content stream pairs a y-flipped CTM and `-100 Tz` with a
/// negative `Tf` operand renders upright, but PDFium's per-char angle only
/// sees the mirrored char matrix and reports 180°. `rotation` must describe
/// the visual orientation, otherwise callers that "correct" page rotation
/// from it flip an upright page upside down.
#[tokio::test]
async fn test_negative_font_size_is_not_reported_as_rotated() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/negative_font_size.pdf")
        .await
        .expect("Should parse PDF");

    let items: Vec<_> = parsed
        .pages
        .iter()
        .flat_map(|p| p.text_items.iter())
        .collect();
    assert!(!items.is_empty(), "expected native text items");
    for item in &items {
        assert!(
            item.rotation.abs() < 1.0,
            "item {:?} reported rotation {} on an upright page",
            item.text,
            item.rotation
        );
    }
    let text = parsed.pages[0].text.as_str();
    assert!(text.contains("Upright text drawn with a negative font size"));
    assert!(text.contains("Second line stays upright too"));
}

/// `page_labels.pdf` carries a `/PageLabels` number tree that maps pages 0-1 to
/// lowercase roman and pages 2-3 to decimal restarting at 1, so the labels
/// ("i", "ii", "1", "2") deliberately disagree with the 1-based page numbers.
/// pypdf reports the same four labels for this file, which is the contract the
/// LlamaIndex reader's `page_label` metadata has to match.
#[tokio::test]
async fn parse_reports_pdf_page_labels() {
    let parser = LiteParse::new(LiteParseConfig::default());
    let result = parser
        .parse("../../integration_tests_data/page_labels.pdf")
        .await
        .expect("parse page_labels.pdf");

    let labels: Vec<Option<&str>> = result
        .pages
        .iter()
        .map(|p| p.page_label.as_deref())
        .collect();
    assert_eq!(
        labels,
        vec![Some("i"), Some("ii"), Some("1"), Some("2")],
        "page labels must come from /PageLabels, not the page index"
    );
}

/// A PDF with no `/PageLabels` tree reports `None` rather than a synthesized
/// label, so callers can tell "no label" from a label that happens to equal
/// the page number and fall back to `page_number` themselves.
#[tokio::test]
async fn parse_reports_no_page_label_when_pdf_has_none() {
    let parser = LiteParse::new(LiteParseConfig::default());
    let result = parser
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .expect("parse sample.pdf");

    assert!(
        result.pages.iter().all(|p| p.page_label.is_none()),
        "sample.pdf has no /PageLabels tree"
    );
}

/// `diagonal_text.pdf` draws each word on its own diagonal baseline. pdfium's
/// char boxes enclose a rotated glyph in page axes, so a grounding box built
/// from their corners is far taller across the baseline than the ink is; the
/// outline-derived box is not. The C extractor's value for the first word is the
/// pinned figure; the rest are held to a fraction of their enclosing box.
#[test]
#[serial]
fn raw_text_diagonal_grounding_bounds_follow_the_glyph_outlines() {
    use liteparse::extract_raw_text_items;

    let lib = pdfium::Library::init();
    let document = lib
        .load_document("../../integration_tests_data/diagonal_text.pdf", None)
        .expect("diagonal_text.pdf loads");
    let page = document.page(0).expect("page 0 loads");
    let text_page = page.text().expect("text page loads");
    let view_box = page.view_box().expect("page has a bounding box");

    let items = extract_raw_text_items(&page, &text_page, &view_box, None);
    let rotated: Vec<_> = items
        .iter()
        .filter(|item| {
            let quarter = std::f32::consts::FRAC_PI_2;
            (item.angle_radians % quarter).abs() > 0.05
        })
        .collect();
    assert!(!rotated.is_empty(), "the fixture has diagonal text");
    let first = rotated[0]
        .grounding_bounds
        .expect("the first diagonal word has grounding bounds");
    assert!(
        ((first.bottom - first.top) - 34.049).abs() < 0.01,
        "first word across-baseline extent {} differs from the C extractor's 34.049",
        first.bottom - first.top
    );
    for item in rotated {
        let bounds = item
            .grounding_bounds
            .expect("a diagonal word with real glyphs has grounding bounds");
        let across = bounds.bottom - bounds.top;
        assert!(
            across > 0.0 && across < item.height,
            "{:?}: outline box ({across}) should sit inside the loose box ({})",
            item.text,
            item.height
        );
    }
}

// ---------------------------------------------------------------------------
// page_orientation_corrections
//
// `sample_rotated_180.pdf` / `sample_rotated_90cw.pdf` are `sample.pdf` with
// a `/Rotate` applied via `qpdf --rotate`, so their content *appears* rotated
// in the viewport exactly the way a scanned upside-down / sideways page would
// to an orientation classifier. A correction equal to that apparent rotation
// must give back the upright parse.
// ---------------------------------------------------------------------------

fn text_only_parser(corrections: Vec<liteparse::config::PageOrientationCorrection>) -> LiteParse {
    LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        page_orientation_corrections: corrections,
        ..LiteParseConfig::default()
    })
}

fn correction(page: u32, angle: u16) -> liteparse::config::PageOrientationCorrection {
    liteparse::config::PageOrientationCorrection { page, angle }
}

#[tokio::test]
async fn test_rotated_fixture_auto_uprights_text_while_preserving_original_coords() {
    let upright = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    let rotated = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample_rotated_180.pdf")
        .await
        .unwrap();
    assert_eq!(
        rotated.pages[0].text, upright.pages[0].text,
        "rotated born-digital PDF should auto-upright its extracted text"
    );
    assert_ne!(
        rotated.pages[0].text_items[0].y.round() as i32,
        upright.pages[0].text_items[0].y.round() as i32,
        "without explicit page_orientation_corrections, item boxes stay in the original page frame"
    );
}

#[tokio::test]
async fn test_orientation_correction_180_restores_upright_parse() {
    let upright = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    let corrected = text_only_parser(vec![correction(1, 180)])
        .parse("../../integration_tests_data/sample_rotated_180.pdf")
        .await
        .unwrap();
    assert_eq!(corrected.pages[0].text, upright.pages[0].text);
    assert_eq!(corrected.pages[0].page_width, upright.pages[0].page_width);
    assert_eq!(corrected.pages[0].page_height, upright.pages[0].page_height);
}

#[tokio::test]
async fn test_orientation_correction_90_restores_upright_parse() {
    let upright = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    // `--rotate=+90` displays the page turned 90° clockwise, so the content
    // appears rotated 90° clockwise: the correction angle is 90.
    let corrected = text_only_parser(vec![correction(1, 90)])
        .parse("../../integration_tests_data/sample_rotated_90cw.pdf")
        .await
        .unwrap();
    assert_eq!(corrected.pages[0].text, upright.pages[0].text);
    assert_eq!(corrected.pages[0].page_width, upright.pages[0].page_width);
    assert_eq!(corrected.pages[0].page_height, upright.pages[0].page_height);
}

// Without a correction the sideways fixture's text is quarter-turned text, which reads
// top to bottom. It must come out with the upright parse's words in the upright order;
// the lines used to come out last to first, each cut into fragments.
#[tokio::test]
async fn test_sideways_fixture_keeps_upright_words_and_order() {
    let words = |text: &str| {
        text.split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let upright = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    let sideways = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample_rotated_90cw.pdf")
        .await
        .unwrap();
    assert_eq!(
        words(&sideways.pages[0].text),
        words(&upright.pages[0].text)
    );
}

#[tokio::test]
async fn test_orientation_correction_applies_to_screenshots() {
    let upright = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    })
    .screenshot("../../integration_tests_data/sample.pdf", None)
    .await
    .unwrap();
    let corrected = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        page_orientation_corrections: vec![correction(1, 90)],
        ..LiteParseConfig::default()
    })
    .screenshot("../../integration_tests_data/sample_rotated_90cw.pdf", None)
    .await
    .unwrap();
    // A sideways page renders landscape; the correction must turn it back.
    assert_eq!(
        (corrected[0].width, corrected[0].height),
        (upright[0].width, upright[0].height)
    );
}

#[tokio::test]
async fn test_orientation_correction_ignores_out_of_range_pages() {
    let upright = text_only_parser(vec![])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    let corrected = text_only_parser(vec![correction(7, 180), correction(1, 0)])
        .parse("../../integration_tests_data/sample.pdf")
        .await
        .unwrap();
    assert_eq!(corrected.pages[0].text, upright.pages[0].text);
}

#[tokio::test]
async fn test_orientation_correction_rejects_non_cardinal_angle() {
    let result = text_only_parser(vec![correction(1, 45)])
        .parse("../../integration_tests_data/sample.pdf")
        .await;
    match result {
        Err(liteparse::LiteParseError::Config(message)) => {
            assert!(message.contains("45"), "{message}")
        }
        Err(other) => panic!("expected a config error, got {other}"),
        Ok(_) => panic!("45° is not a valid correction and must be rejected"),
    }
}

/// Fails recognition for the listed raster widths; succeeds otherwise.
struct FailingWidthsEngine {
    fail: Vec<u32>,
}

impl liteparse::ocr::OcrEngine for FailingWidthsEngine {
    fn name(&self) -> &str {
        "failing-widths"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _pixels: &'c [u8],
        width: u32,
        _height: u32,
        _options: &'b liteparse::ocr::OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Vec<liteparse::ocr::OcrResult>,
                        Box<dyn std::error::Error + Send + Sync>,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            if self.fail.contains(&width) {
                return Err("EXPECTED_OCR_FAILURE".into());
            }
            Ok(vec![liteparse::ocr::OcrResult {
                text: format!("SUCCESS_{width}"),
                bbox: [4.0, 4.0, 100.0, 24.0],
                confidence: 0.99,
                polygon: None,
                rotation: None,
                words: Vec::new(),
                faint: false,
            }])
        })
    }
}

async fn parse_with_failing_widths(
    fail: &[u32],
    fatal: bool,
) -> Result<liteparse::ParseResult, liteparse::LiteParseError> {
    LiteParse::new(LiteParseConfig {
        ocr_enabled: true,
        num_workers: 2,
        dpi: Some(72.0),
        quiet: true,
        ocr_failure_fatal: fatal,
        ..Default::default()
    })
    .with_ocr_engine(std::sync::Arc::new(FailingWidthsEngine {
        fail: fail.to_vec(),
    }))
    .parse_input(PdfInput::Bytes(blank_pdf(&[
        (200, 200),
        (201, 200),
        (202, 200),
    ])))
    .await
}

// `ocr_failure_fatal` only aborts when *every* OCR task failed. One failed
// page among successes must never abort the parse, regardless of the setting
// or of the order in which concurrent recognitions complete.
#[tokio::test]
#[serial]
async fn test_ocr_partial_failure_is_never_fatal() {
    for fatal in [true, false] {
        let result = parse_with_failing_widths(&[201], fatal)
            .await
            .unwrap_or_else(|e| panic!("fatal={fatal}: one failed page aborted the parse: {e}"));
        assert_eq!(result.pages.len(), 3);
        assert!(result.pages[0].text.contains("SUCCESS_200"));
        assert!(result.pages[1].text.trim().is_empty());
        assert!(result.pages[2].text.contains("SUCCESS_202"));
    }
}

#[tokio::test]
#[serial]
async fn test_ocr_systemic_failure_respects_fatal_flag() {
    let all = [200, 201, 202];
    match parse_with_failing_widths(&all, true).await {
        Err(err) => assert!(err.to_string().contains("EXPECTED_OCR_FAILURE")),
        Ok(_) => panic!("every page failing OCR must abort when fatal"),
    }

    let result = parse_with_failing_widths(&all, false)
        .await
        .expect("non-fatal mode must return partial results");
    assert_eq!(result.pages.len(), 3);
}

async fn diagonal_column_count(config: LiteParseConfig) -> usize {
    let stats = LiteParse::new(LiteParseConfig {
        quiet: true,
        ..config
    })
    .is_complex(PdfInput::Path(
        "../../integration_tests_data/diagonal_column.pdf".into(),
    ))
    .await
    .expect("is_complex should succeed");
    stats[0].layout.as_ref().expect("layout stats").column_count
}

/// `is_complex` honors the same content filters as `parse`, so a column of
/// diagonal watermark text only counts when it isn't filtered out.
#[tokio::test]
#[serial]
async fn test_is_complex_applies_content_filters() {
    assert_eq!(diagonal_column_count(LiteParseConfig::default()).await, 2);
    assert_eq!(
        diagonal_column_count(LiteParseConfig {
            skip_diagonal_text: true,
            ..LiteParseConfig::default()
        })
        .await,
        1
    );
    assert_eq!(
        diagonal_column_count(LiteParseConfig {
            crop_box: Some(CropBox {
                top: 0.0,
                right: 0.5,
                bottom: 0.0,
                left: 0.0,
            }),
            ..LiteParseConfig::default()
        })
        .await,
        1
    );
}

/// Map exports alternate restacked 90° labels with off-axis marker glyphs; the
/// layout canvas must grow linearly instead of doubling per label.
#[tokio::test]
#[serial]
async fn test_rotated_map_labels_keep_layout_canvas_bounded() {
    let lit = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let parsed = lit
        .parse("../../integration_tests_data/rotated_map_labels.pdf")
        .await
        .expect("map-style page should parse");

    let page = &parsed.pages[0];
    let canvas = &page.regions.bbox;
    assert!(
        canvas.height < 50.0 * page.page_height,
        "layout canvas {:.0}pt tall for a {:.0}pt page",
        canvas.height,
        page.page_height
    );
}

/// `max_long_edge` picks a dpi per page in one render call: pages over the cap
/// render with their long edge at exactly the cap, smaller pages keep the
/// configured dpi, and `None` leaves every page at the configured dpi.
#[test]
#[serial]
fn test_render_for_ocr_max_long_edge_fits_each_page() {
    use liteparse::stages::{self, Library, OcrRenderOptions};

    let lib = Library::init();
    let input = PdfInput::Bytes(blank_pdf(&[(612, 792), (960, 540), (200, 200)]));
    let document = stages::open(&lib, &input, None, &[]).unwrap();
    let parser = LiteParse::new(LiteParseConfig::default());
    let pages = stages::extract(&document, &parser.extract_request(None, usize::MAX))
        .unwrap()
        .pages;
    let render = |max_long_edge, max_rasters| {
        let options = OcrRenderOptions {
            dpi: 300.0,
            max_long_edge,
            max_rasters,
            selection: Some([1, 2, 3].into_iter().collect()),
            ..OcrRenderOptions::default()
        };
        stages::render_for_ocr(&document, &pages, 0, &options).unwrap()
    };

    let (capped, next) = render(Some(1600), 0);
    assert_eq!(next, 3);
    let sizes: Vec<_> = capped.iter().map(|r| r.image.dimensions()).collect();
    assert_eq!(sizes, [(1236, 1600), (1600, 900), (833, 833)]);
    assert!((capped[0].dpi - 1600.0 * 72.0 / 792.0).abs() < 1e-3);
    assert!((capped[1].dpi - 120.0).abs() < 1e-3);
    assert_eq!(capped[2].dpi, 300.0);

    // Bounded rounds still resume where the cap-fitted round stopped.
    let (first_round, next) = render(Some(1600), 2);
    assert_eq!((first_round.len(), next), (2, 2));

    for off in [None, Some(0)] {
        let (uncapped, _) = render(off, 0);
        assert!(uncapped.iter().all(|r| r.dpi == 300.0), "{off:?}");
        assert_eq!(uncapped[0].image.dimensions(), (2550, 3300));
    }
}
