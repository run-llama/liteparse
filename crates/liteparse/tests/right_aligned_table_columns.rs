//! Borderless tables whose money columns are right-aligned (#449).
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

#[tokio::test]
async fn grouped_sparse_rows_keep_one_table_and_right_aligned_columns() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Markdown,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse("tests/fixtures/right_aligned_table.pdf")
        .await
        .unwrap();
    let markdown = &result.pages[0].markdown;

    assert_eq!(
        markdown.lines().filter(|l| l.starts_with("|---|")).count(),
        1,
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "| Order Date | Suffix | Line Section | Item Code | Description | Status | Unit Cost | Freight Charge | Tax | Total Billed |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "|  |  |  |  | Shipment was delayed in transit and re-routed through the regional distribution hub. |  |  |  |  |  |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "|  |  |  | IC-1048 | WIDGET ASSEMBLYShipped |  | $482,110.40 | $0.00 | $9,215.75 | $491,326.15 |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "|  |  |  | IC-1048 | BRACKET SET | Shipped | $0.00 | $0.00 | $0.00 | $0.00 |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "|  |  |  | IC-1048 | CONTROL MODULEShipped |  | $31,905.22 | $4,100.00 | $0.00 | $36,005.22 |"
        ),
        "{markdown}"
    );
}
