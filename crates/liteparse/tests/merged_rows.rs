//! Regression fixtures for run-llama/liteparse#718: label/value rows with a
//! right-hand address column and one extra value present only on the first row,
//! and the wrapped-label rows the #718 fix must keep folding together.
use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

async fn table_rows(pdf: &[u8]) -> Vec<String> {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(pdf.to_vec()))
        .await
        .unwrap();
    result
        .text
        .lines()
        .filter(|line| line.starts_with('|') && !line.starts_with("|---"))
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn first_row_extra_value_does_not_merge_following_rows() {
    let rows = table_rows(include_bytes!("fixtures/merged_rows.pdf")).await;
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

/// A label and a notes cell that both wrap onto a tightly stacked line, with the
/// value columns empty there, are one row — not a new row with a populated label.
#[tokio::test]
async fn wrapped_label_and_notes_stay_one_row() {
    let rows = table_rows(include_bytes!("fixtures/wrapped_label_rows.pdf")).await;
    assert_eq!(
        rows,
        [
            "| Item | 2024 | 2023 | Notes |",
            "| Revenue | 1,234 | 1,100 | Recognised on delivery |",
            "| Total operating expenses | 2,345 | 2,100 | Includes one-off restructuring costs |",
            "| Net income | 567 | 512 | After tax |",
            "| Earnings per share, continuing operations | 1.23 | 1.10 | Basic and diluted, see note 4 |",
            "| Dividends | 0.40 | 0.35 | Declared |",
        ]
    );
}
