//! Arabic lines are extracted in logical character order, then projection used
//! to merge the pieces left to right. Neutral amounts such as `75.00 SAR`
//! fused first, and the Arabic words were prepended onto that chunk.

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

fn logical_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect()
}

#[tokio::test]
async fn arabic_lines_keep_reading_order() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..Default::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(
            include_bytes!("fixtures/arabic_reading_order.pdf").to_vec(),
        ))
        .await
        .unwrap();
    let page = &result.pages[0];
    assert_eq!(
        logical_lines(&page.text),
        [
            "هذا مثال بسيط جدا",
            "المجموع الفرعي: 75.00 SAR",
            "استعمل النظام Microsoft Excel سنة 2020",
            "Total due 75.00 SAR",
        ]
    );

    let markdown = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        output_format: OutputFormat::Markdown,
        ..Default::default()
    })
    .parse_input(PdfInput::Bytes(
        include_bytes!("fixtures/arabic_reading_order.pdf").to_vec(),
    ))
    .await
    .unwrap();
    let md = markdown.pages[0]
        .markdown
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        md.contains("المجموع الفرعي: 75.00 SAR"),
        "markdown invoice line lost reading order: {md}"
    );
    assert!(
        md.contains("استعمل النظام Microsoft Excel"),
        "markdown mixed line lost reading order: {md}"
    );
}
