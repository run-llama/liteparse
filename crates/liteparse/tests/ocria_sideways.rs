//! Regression test for sideways-scanned pages with ocria-nano.
//!
//! Uses a synthetic rotated table image (`tests/fixtures/sideways_table.png`) that causes
//! `det.onnx` v1.5.0 to return 0-1 boxes upright. Tests both 90° and 270° orientations, plus
//! a blank page to confirm no extra detector pass runs when there is no unexplained ink.
#![cfg(feature = "ocria-nano")]

use std::path::Path;

use image::imageops;
use liteparse::ocr::ocria::{self, OcriaEngine, OcriaOptions};

fn load_fixture_rgb() -> image::RgbImage {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sideways_table.png");
    image::open(&path)
        .unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()))
        .to_rgb8()
}

fn load_engine() -> Option<OcriaEngine> {
    if !ocria::installed() {
        return None;
    }
    let dir = ocria::default_model_dir()?;
    let runtime = match std::env::var_os("ORT_DYLIB_PATH") {
        Some(p) => std::path::PathBuf::from(p),
        None => dir.join("runtime").join(ocria::RUNTIME_LIB),
    };
    Some(
        OcriaEngine::load(&dir, Some(&runtime), OcriaOptions::default())
            .expect("failed to load ocria-nano engine"),
    )
}

#[test]
fn synthetic_sideways_fixture_reads_at_90_and_270_and_skips_blank() {
    let img_90 = load_fixture_rgb();
    assert_eq!(img_90.dimensions(), (2066, 2924));

    let Some(engine) = load_engine() else {
        eprintln!("skipping ocria-nano sideways integration check: models not installed");
        return;
    };

    // 1. Blank page: should return empty and only invoke the detector once (no sideways retry).
    let blank = vec![255u8; 800 * 1100 * 3];
    let blank_res = engine.run(&blank, 800, 1100).unwrap();
    assert!(blank_res.is_empty(), "blank page returned: {blank_res:?}");
    let det_after_blank = engine.stats()["models"]["det"]["calls"].as_u64().unwrap();
    assert_eq!(
        det_after_blank, 1,
        "blank page should not trigger a rotated detector pass"
    );

    // 2. Synthetic table rotated 90° CW.
    let res_90 = engine
        .run(img_90.as_raw(), img_90.width(), img_90.height())
        .unwrap();
    let text_90: String = res_90
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for needle in ["Quarterly", "Inventory", "North", "Widget", "Total"] {
        assert!(
            text_90.contains(needle),
            "90° sideways read missing {needle:?}; got {text_90:?}"
        );
    }

    // 3. Same synthetic table rotated 270° CW (180° from the 90° fixture).
    let img_270 = imageops::rotate180(&img_90);
    let res_270 = engine
        .run(img_270.as_raw(), img_270.width(), img_270.height())
        .unwrap();
    let text_270: String = res_270
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for needle in ["Quarterly", "Inventory", "North", "Widget", "Total"] {
        assert!(
            text_270.contains(needle),
            "270° sideways read missing {needle:?}; got {text_270:?}"
        );
    }
}
