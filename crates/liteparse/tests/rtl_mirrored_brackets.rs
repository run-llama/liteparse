//! Brackets inside right-to-left lines of a Chrome-printed PDF (#810). Chrome writes the mirrored
//! glyph of a bracket into the text layer, as the bracket's /ActualText, so the left bracket of
//! "(با تخفیف)" is stored as ")" and the right one as "(". The lines read in order, but the
//! brackets came out swapped: "این کتاب) با تخفیف( است.".

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

#[tokio::test]
async fn mirrored_brackets_in_rtl_lines_read_as_written() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let pdf = include_bytes!("fixtures/rtl_brackets_chrome.pdf");
    let result = parser
        .parse_input(PdfInput::Bytes(pdf.to_vec()))
        .await
        .unwrap();
    let lines: Vec<&str> = result.pages[0]
        .text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("--- Page"))
        .collect();
    assert_eq!(
        lines,
        [
            "این نامه\u{654} من است.",
            "این کتاب (با تخفیف) است.",
            "هذا مثال (بسيط) جدا.",
            "זה ספר [חדש] טוב.",
        ],
        "{lines:?}"
    );
}
