//! A page-sized image is returned on a page without text, where it is all the
//! page shows, and still skipped as a background behind a page's own text.
//! Markdown places neither; an image smaller than the page is placed either way.
use std::io::Cursor;

use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

const PAGE: (f32, f32) = (595.0, 842.0);

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 160])
    });
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, image::ImageFormat::Jpeg)
        .unwrap();
    bytes.into_inner()
}

/// A one-page PDF drawing a JPEG at `(x, y, width, height)` (PDF user space)
/// and, when given, a line of text over it.
fn pdf(placement: (f32, f32, f32, f32), text: Option<&str>) -> Vec<u8> {
    turned_pdf(placement, text, false)
}

/// [`pdf`], on a page turned a quarter (`/Rotate 90`) when `turned`, its text
/// written to read upright once turned.
fn turned_pdf(placement: (f32, f32, f32, f32), text: Option<&str>, turned: bool) -> Vec<u8> {
    let image = jpeg(124, 175);
    let (x, y, w, h) = placement;
    let mut content = format!("q {w} 0 0 {h} {x} {y} cm /Im1 Do Q\n");
    if let Some(text) = text {
        let matrix = if turned {
            "0 1 -1 0 520 72"
        } else {
            "1 0 0 1 72 740"
        };
        content.push_str(&format!("BT /F1 11 Tf {matrix} Tm ({text}) Tj ET\n"));
    }
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Rotate {rotate} /Resources << /Font << /F1 4 0 R >> /XObject << /Im1 6 0 R >> >> /Contents 5 0 R >>",
            PAGE.0,
            PAGE.1,
            rotate = if turned { 90 } else { 0 }
        )
        .into_bytes(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
    let mut xobject = format!(
        "<< /Type /XObject /Subtype /Image /Width 124 /Height 175 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        image.len()
    )
    .into_bytes();
    xobject.extend_from_slice(&image);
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

async fn parse(pdf: Vec<u8>) -> liteparse::ParseResult {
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
}

#[tokio::test]
async fn a_page_that_is_one_image_returns_it() {
    // an export that is one image per page, or a scan without a text layer
    let result = parse(pdf((0.0, 0.0, PAGE.0, PAGE.1), None)).await;
    assert_eq!(result.images.len(), 1);
    assert_eq!(result.images[0].format, "jpg");
    // a placeholder would stand in for the whole page, scan or not
    assert_eq!(result.pages[0].markdown.trim(), "");
}

#[tokio::test]
async fn a_page_sized_background_behind_text_is_still_skipped() {
    let result = parse(pdf(
        (0.0, 0.0, PAGE.0, PAGE.1),
        Some("Text over a full page background."),
    ))
    .await;
    assert!(result.images.is_empty());
    assert_eq!(
        result.pages[0].markdown.trim(),
        "Text over a full page background."
    );
}

#[tokio::test]
async fn a_page_sized_background_on_a_turned_page_is_skipped() {
    // The image and the page are compared as shown, both turned.
    let result = parse(turned_pdf(
        (0.0, 0.0, PAGE.0, PAGE.1),
        Some("Text over a full page background."),
        true,
    ))
    .await;
    assert!(result.images.is_empty());
    assert!(!result.pages[0].markdown.contains("![]("));
}

#[tokio::test]
async fn a_photo_on_a_page_without_text_is_in_the_markdown() {
    let result = parse(pdf((100.0, 300.0, 300.0, 400.0), None)).await;
    assert_eq!(result.images.len(), 1);
    assert_eq!(result.pages[0].markdown.matches("![](").count(), 1);
}
