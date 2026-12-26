//! A page stored sideways or upside down (`/Rotate`) is read upright. OCR has to see it
//! the same way up as its text items, or it reads the native text again and misses the pictures.
use std::collections::HashMap;
use std::sync::Arc;

use liteparse::ocr::{OcrEngine, OcrOptions, OcrResult};
use liteparse::stages::{self, Library};
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

/// A 400x600 pt page drawn upright and displayed turned by `rotate` degrees. `/Im1` is black,
/// `/Im2` light gray.
fn pdf(content: &str, rotate: u32) -> PdfInput {
    let stream = |dict: &str, data: &str| {
        format!(
            "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
            data.len()
        )
    };
    let image = "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Rotate {rotate} /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R /Im2 7 0 R >> >> >>"
        ),
        stream("", content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        stream(image, "00>"),
        stream(image, "DD>"),
    ];
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        data.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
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
    PdfInput::Bytes(data)
}

/// Three lines of text above a black picture.
const TEXT_AND_PICTURE: &str = "BT /F1 12 Tf 14 TL 40 540 Td (First line of the native text) Tj T* (Second line of the native text) Tj T* (Third line of the native text) Tj ET q 120 0 0 40 60 300 cm /Im1 Do Q";

/// Reads all the dark pixels it is given as one word, `PICTURE`.
struct DarkPixels;

impl OcrEngine for DarkPixels {
    fn name(&self) -> &str {
        "dark-pixels"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        pixels: &'c [u8],
        width: u32,
        _height: u32,
        _options: &'b OcrOptions,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = Result<Vec<OcrResult>, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let mut bbox = [f32::MAX, f32::MAX, 0.0, 0.0];
            for (i, _) in pixels
                .as_chunks::<3>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, p)| p[0] < 128)
            {
                let (x, y) = ((i as u32 % width) as f32, (i as u32 / width) as f32);
                bbox = [
                    x.min(bbox[0]),
                    y.min(bbox[1]),
                    bbox[2].max(x + 1.0),
                    bbox[3].max(y + 1.0),
                ];
            }
            Ok(vec![OcrResult {
                text: "PICTURE".into(),
                bbox,
                confidence: 0.95,
                polygon: None,
                words: Vec::new(),
                rotation: None,
                faint: false,
            }])
        })
    }
}

/// The page image OCR gets, rendered from a reopened document as `parse()` does.
fn ocr_raster(input: &PdfInput) -> stages::OcrRaster {
    let lib = Library::init();
    let document = stages::open(&lib, input, None, &[]).unwrap();
    let pages = stages::extract(&document, &stages::ExtractRequest::default())
        .unwrap()
        .pages;
    drop(document);
    let document = stages::open(&lib, input, None, &[]).unwrap();
    let options = stages::OcrRenderOptions::default();
    let (mut rasters, _) = stages::render_for_ocr(&document, &pages, 0, &options).unwrap();
    assert_eq!(rasters.len(), 1);
    rasters.remove(0)
}

#[test]
fn ocr_gets_a_turned_page_upright() {
    let upright = ocr_raster(&pdf(TEXT_AND_PICTURE, 0));
    for rotate in [90, 180, 270] {
        let turned = ocr_raster(&pdf(TEXT_AND_PICTURE, rotate));
        assert_eq!(turned.image.dimensions(), upright.image.dimensions());
        assert!(
            turned.image.pixels(false).unwrap() == upright.image.pixels(false).unwrap(),
            "/Rotate {rotate}: OCR image differs from the upright page's"
        );
        assert_eq!(turned.image_rects, upright.image_rects);
    }
}

#[tokio::test]
async fn a_turned_page_parses_like_the_upright_one() {
    let dir = tempfile::tempdir().unwrap();
    let parse = async |rotate: u32, page_image: Option<String>| {
        let config = LiteParseConfig {
            ocr_enabled: true,
            quiet: true,
            ocr_page_images: HashMap::from_iter(page_image.map(|path| (1, path))),
            ..Default::default()
        };
        LiteParse::new(config)
            .with_ocr_engine(Arc::new(DarkPixels))
            .parse_input(pdf(TEXT_AND_PICTURE, rotate))
            .await
            .unwrap()
            .text
    };
    let upright = parse(0, None).await;
    assert_eq!(upright.matches("PICTURE").count(), 1, "{upright}");
    for rotate in [90, 180, 270] {
        assert_eq!(parse(rotate, None).await, upright, "/Rotate {rotate}");

        // the caller's own image of the page, as a viewer displays it
        let displayed = {
            let input = pdf(TEXT_AND_PICTURE, rotate);
            let lib = Library::init();
            let document = stages::open(&lib, &input, None, &[]).unwrap();
            let options = LiteParse::new(LiteParseConfig::default()).screenshot_options(false);
            stages::screenshots(&document, None, &options)
                .unwrap()
                .remove(0)
        };
        let path = dir.path().join(format!("{rotate}.png"));
        std::fs::write(&path, displayed.image_bytes).unwrap();
        assert_eq!(
            parse(rotate, Some(path.to_string_lossy().into_owned())).await,
            upright,
            "/Rotate {rotate} with a page image"
        );
    }
}

/// A Bates number written along the edge of a scan: the scan is displayed the right way up.
#[test]
fn a_sideways_stamp_does_not_turn_a_scan() {
    let scan = "q 400 0 0 600 0 0 cm /Im2 Do Q BT /F1 9 Tf 60 12 Td (CONFIDENTIAL DOCUMENT ABC0001234) Tj ET";
    let raster = ocr_raster(&pdf(scan, 90));
    let (width, height) = raster.image.dimensions();
    assert!(width > height, "{width}x{height}: the scan was turned");
}
