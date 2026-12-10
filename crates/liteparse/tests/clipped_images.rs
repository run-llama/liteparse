//! An image is reported by the part its clip path leaves visible.
use std::io::Cursor;

use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

const PAGE: (f32, f32) = (595.0, 842.0);

fn jpeg() -> Vec<u8> {
    let image = image::RgbImage::from_fn(120, 120, |x, y| {
        image::Rgb([(x * 2) as u8, (y * 2) as u8, 160])
    });
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, image::ImageFormat::Jpeg)
        .unwrap();
    bytes.into_inner()
}

/// A one-page PDF with a caption line and one JPEG drawn at `image`
/// (`x, y, width, height` in PDF user space), clipped to `clip` when given.
fn pdf(image: (f32, f32, f32, f32), clip: Option<(f32, f32, f32, f32)>) -> Vec<u8> {
    let bytes = jpeg();
    let (x, y, w, h) = image;
    let clip = clip
        .map(|(cx, cy, cw, ch)| format!("{cx} {cy} {cw} {ch} re W n "))
        .unwrap_or_default();
    let content = format!(
        "q {clip}{w} 0 0 {h} {x} {y} cm /Im1 Do Q\nBT /F1 11 Tf 72 60 Td (A caption at the foot of the page.) Tj ET\n"
    );
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 5 0 R >>",
            PAGE.0, PAGE.1
        )
        .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
    let mut xobject = format!(
        "<< /Type /XObject /Subtype /Image /Width 120 /Height 120 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        bytes.len()
    )
    .into_bytes();
    xobject.extend_from_slice(&bytes);
    xobject.extend_from_slice(b"\nendstream");
    objects.push(xobject);

    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        data.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        data.extend_from_slice(object);
        data.extend_from_slice(b"\nendobj\n");
    }
    let xref = data.len();
    data.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        data.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    data.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    data
}

async fn images(pdf: Vec<u8>) -> Vec<liteparse::types::ExtractedImage> {
    LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        extract_images: true,
        quiet: true,
        ..LiteParseConfig::default()
    })
    .parse_input(PdfInput::Bytes(pdf))
    .await
    .unwrap()
    .images
}

fn assert_box(image: &liteparse::types::ExtractedImage, x: f32, y: f32, w: f32, h: f32) {
    let b = &image.bbox;
    let close = |a: f32, b: f32| (a - b).abs() < 0.5;
    assert!(
        close(b.x, x) && close(b.y, y) && close(b.width, w) && close(b.height, h),
        "expected ({x}, {y}, {w}, {h}), got {b:?}"
    );
}

#[tokio::test]
async fn an_unclipped_image_keeps_its_drawn_box() {
    let found = images(pdf((100.0, 400.0, 300.0, 300.0), None)).await;
    assert_eq!(found.len(), 1);
    // viewport space: top-left origin
    assert_box(&found[0], 100.0, PAGE.1 - 700.0, 300.0, 300.0);
}

#[tokio::test]
async fn a_cropped_image_is_reported_by_its_visible_part() {
    // a 300pt photo cropped to its 100pt middle, as office exports crop pictures
    let found = images(pdf(
        (100.0, 400.0, 300.0, 300.0),
        Some((200.0, 500.0, 100.0, 100.0)),
    ))
    .await;
    assert_eq!(found.len(), 1);
    assert_box(&found[0], 200.0, PAGE.1 - 600.0, 100.0, 100.0);
}

#[tokio::test]
async fn a_page_sized_image_cropped_to_a_corner_is_not_a_background() {
    // drawn over the whole page, visible in a 200pt square only
    let found = images(pdf(
        (0.0, 0.0, PAGE.0, PAGE.1),
        Some((50.0, 600.0, 200.0, 200.0)),
    ))
    .await;
    assert_eq!(found.len(), 1);
    assert_box(&found[0], 50.0, PAGE.1 - 800.0, 200.0, 200.0);
}

#[tokio::test]
async fn an_image_its_clip_hides_is_left_out() {
    let found = images(pdf(
        (100.0, 400.0, 300.0, 300.0),
        Some((450.0, 100.0, 50.0, 50.0)),
    ))
    .await;
    assert!(found.is_empty(), "{found:?}");
}
