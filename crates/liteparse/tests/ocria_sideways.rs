//! Pages scanned on their side read with OCRia-nano-1 (issue #771): its v1.5.0 detector finds no
//! box, or a few short ones, on sideways text, so the upright read gave the orientation checks
//! nothing to judge and the pages came back empty. Skips without an installed package.
#![cfg(feature = "ocria-nano")]

use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sideways_tables_read_in_both_turns() {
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
            include_bytes!("fixtures/sideways-tables.pdf").to_vec(),
        ))
        .await
        .unwrap();
    // a table turned counter-clockwise and clockwise (no box upright), then a ruled table turned
    // counter-clockwise (short cell boxes either way, the upright read garbled)
    let expect = [
        ["Quarterly Inventory Summary", "Mountain", "Widget H"],
        ["Quarterly Inventory Summary", "Mountain", "Widget H"],
        ["Total", "Part-009", "12.50"],
    ];
    assert_eq!(result.pages.len(), expect.len());
    for (page, want) in result.pages.iter().zip(expect) {
        for w in want {
            assert!(
                page.text.contains(w),
                "page {} lacks {w:?}:\n{}",
                page.page_number,
                page.text
            );
        }
    }
}
