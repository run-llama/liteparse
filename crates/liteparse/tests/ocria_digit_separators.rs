//! Numbers in wide fixed-pitch print (line printers, typewriters) keep their decimal and thousands
//! separators with OCRia-nano-1: a comma there has a whole character cell to itself, so the
//! detector boxed the digits on either side apart and "1,182.16" read as "1,182 16". Skips without
//! an installed package.
#![cfg(feature = "ocria-nano")]

use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wide_pitch_numbers_stay_whole() {
    if !liteparse::ocr::ocria::installed() {
        eprintln!("skipping: no ocria-nano package installed");
        return;
    }
    let config = LiteParseConfig {
        ocr_backend: Some(OcrBackend::OcriaNano),
        quiet: true,
        ..Default::default()
    };
    let result = LiteParse::new(config)
        .parse_input(PdfInput::Bytes(
            include_bytes!("fixtures/wide-pitch-table.pdf").to_vec(),
        ))
        .await
        .unwrap();
    let text = &result.pages[0].text;
    // the first row of the table
    for number in [
        "1,182.16", "6.9236", "5,291.32", "1,435.64", "4.6708", "4,348.47",
    ] {
        assert!(text.contains(number), "page lacks {number:?}:\n{text}");
    }
}
