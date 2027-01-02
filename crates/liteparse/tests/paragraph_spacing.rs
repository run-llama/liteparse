//! Regression fixture for run-llama/liteparse#553: paragraphs set further apart
//! than their own lines, but by less than the absolute paragraph-gap limit.
//! Page 1 has 16pt leading with 30pt between paragraphs; page 2 is one
//! double-spaced paragraph with the same 30pt between every line.
use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

async fn page_paragraphs(page: &str) -> Vec<String> {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        target_pages: Some(page.to_string()),
        quiet: true,
        ..LiteParseConfig::default()
    });
    let pdf = include_bytes!("fixtures/paragraph_spacing.pdf");
    let result = parser
        .parse_input(PdfInput::Bytes(pdf.to_vec()))
        .await
        .unwrap();
    result
        .text
        .split("\n\n")
        .map(|paragraph| paragraph.trim().to_string())
        .filter(|paragraph| !paragraph.is_empty())
        .collect()
}

#[tokio::test]
async fn gap_wider_than_line_spacing_separates_paragraphs() {
    assert_eq!(
        page_paragraphs("1").await,
        [
            "The harbour opened to fishing boats in the spring, once the ice along the northern wall had melted and the crews had finished repairing their nets.",
            "Traders arrived a few weeks later with salt and rope, and the market on the quay stayed open until dusk for as long as the weather held.",
            "By autumn most of the boats had been hauled ashore, and the town turned to mending, storing and waiting for the next thaw.",
        ]
    );
}

#[tokio::test]
async fn evenly_double_spaced_lines_stay_one_paragraph() {
    assert_eq!(
        page_paragraphs("2").await,
        [
            "The lighthouse was built on the western point. Its lamp could be seen from twenty miles away. Two keepers shared the work through the winter, and a third joined them when the storms came.",
        ]
    );
}
