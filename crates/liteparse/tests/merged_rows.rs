//! Regression fixture for run-llama/liteparse#718: label/value rows with a
//! right-hand address column and one extra value present only on the first row.
use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

#[tokio::test]
async fn first_row_extra_value_does_not_merge_following_rows() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(
            include_bytes!("fixtures/merged_rows.pdf")
                .as_slice()
                .to_vec(),
        ))
        .await
        .unwrap();

    let rows: Vec<&str> = result
        .text
        .lines()
        .filter(|line| line.starts_with('|') && !line.starts_with("|---"))
        .collect();
    assert_eq!(
        rows,
        [
            "| Supplier | : K-10077 | ACME HOLDING GROUP | ACME TRADING LTD |",
            "| Order Date | : 2026-11-24 00:00 |  | 12 HIGH STREET |",
            "| Buyer | : SMITH JOHN |  | 1017 AB AMSTERDAM |",
            "| Reference A | : FP-61840 |  | NETHERLANDS |",
        ]
    );
}
