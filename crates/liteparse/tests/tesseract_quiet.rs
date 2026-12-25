//! Tesseract prints "Empty page!!" to stderr for some images with no text.
//! With quiet parsing that message must not reach stderr (#839).

use std::path::Path;
use std::process::{Command, Output};

/// 128x128 RGB PNG with diagonal stripes, which makes Tesseract report an empty page.
fn striped_png(path: &Path) {
    let mut img = image::RgbImage::new(128, 128);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let v = if ((x + y) >> 3) % 2 == 1 { 153 } else { 255 };
        *pixel = image::Rgb([v, 0, 0]);
    }
    img.save(path).unwrap();
}

fn parse(path: &Path, quiet: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lit"));
    cmd.arg("parse")
        .arg(path)
        .args(["--ocr-backend", "tesseract"]);
    if quiet {
        cmd.arg("--quiet");
    }
    cmd.output().unwrap()
}

#[test]
fn quiet_tesseract_does_not_print_empty_page_to_stderr() {
    let temp = tempfile::tempdir().unwrap();
    let png = temp.path().join("stripes.png");
    striped_png(&png);

    let loud = parse(&png, false);
    assert!(
        loud.status.success(),
        "{}",
        String::from_utf8_lossy(&loud.stderr)
    );
    let loud_stderr = String::from_utf8_lossy(&loud.stderr);
    assert!(
        loud_stderr.contains("Empty page!!"),
        "fixture should make Tesseract report an empty page, stderr was: {loud_stderr}"
    );

    let quiet = parse(&png, true);
    assert!(
        quiet.status.success(),
        "{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let quiet_stderr = String::from_utf8_lossy(&quiet.stderr);
    assert!(
        !quiet_stderr.contains("Empty page!!"),
        "quiet parsing leaked Tesseract output: {quiet_stderr}"
    );
    assert!(
        quiet_stderr.trim().is_empty(),
        "quiet parsing wrote to stderr: {quiet_stderr}"
    );
}
