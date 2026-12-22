//! Lines that mix directions, and right-to-left text in columns (Chrome print, DejaVu Sans).
//! A phrase reads in its own direction; the cells of a row keep their place on the page.

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

async fn parse(output_format: OutputFormat) -> liteparse::ParseResult {
    LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        output_format,
        ..Default::default()
    })
    .parse_input(PdfInput::Bytes(
        include_bytes!("fixtures/rtl_layout.pdf").to_vec(),
    ))
    .await
    .unwrap()
}

#[tokio::test]
async fn phrases_read_in_their_own_direction() {
    let text = parse(OutputFormat::Text).await.pages[0].text.clone();
    for phrase in [
        // Arabic after English on one line
        "Application Form استمارة طلب",
        // one Latin run, which PDFium hands over as "11", "Windows"
        "تم تثبيت Windows 11 على الجهاز",
        // an Arabic sentence with more Latin letters than Arabic ones
        "اشترك في Microsoft Office 365 اليوم",
        // Arabic letters after Latin ones, handed over back to front
        "طابعة",
    ] {
        assert!(text.contains(phrase), "missing {phrase:?} in:\n{text}");
    }
}

#[tokio::test]
async fn right_to_left_rows_keep_their_columns() {
    let text = parse(OutputFormat::Text).await.pages[0].text.clone();
    let row = |word: &str| text.lines().find(|l| l.contains(word)).unwrap();
    let end_of = |line: &str, cell: &str| {
        let at = line
            .find(cell)
            .unwrap_or_else(|| panic!("no {cell} in {line:?}"));
        line[..at].chars().count() + cell.chars().count()
    };
    // the row without a quantity keeps its price and total under those of the row above
    let (full, gap) = (row("قلم أزرق"), row("حقيبة"));
    assert_eq!(end_of(full, "25.00"), end_of(gap, "95.00"), "{text}");
    assert_eq!(end_of(full, "2.50"), end_of(gap, "90.00"), "{text}");
    // a bilingual row stays in three columns
    let row = row("INV-1001");
    assert!(row.trim_start().starts_with("Invoice Number  "), "{row:?}");
    assert!(
        row.contains("INV-1001  ") && row.contains("رقم الفاتورة"),
        "{row:?}"
    );

    let md = parse(OutputFormat::Markdown).await.pages[0]
        .markdown
        .clone();
    assert!(md.contains("| 25.00 | 2.50 | 10 | قلم أزرق |"), "{md}");
    assert!(md.contains("| 95.00 | 90.00 |  | حقيبة |"), "{md}");
}
