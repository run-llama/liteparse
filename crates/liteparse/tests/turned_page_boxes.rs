//! A sideways or upside-down page is read upright, but every box in the output, and the page's
//! screenshot, belong to the page as it is displayed.
use std::io::Write;
use std::sync::Arc;

use liteparse::ocr::{OcrEngine, OcrOptions, OcrResult};
use liteparse::types::{DocumentAnnotation, PdfInput, Rect, StructureTreeElement};
use liteparse::{LiteParse, LiteParseConfig, OutputFormat, ParseResult};

/// A bar down the left side, boxes joined by lines (which the layout reads as a figure) and a
/// picture.
const DRAWING: &str = "20 90 4 470 re f 1 w \
    60 300 80 30 re S 220 300 80 30 re S 60 200 80 30 re S 220 200 80 30 re S \
    140 315 m 220 315 l S 260 300 m 260 230 l S 220 215 m 140 215 l S 220 300 m 100 230 l S \
    q 90 0 0 40 60 100 cm /Im1 Do Q";

/// A 400x600 pt page of `content`, with `entries` added to its page dictionary. Objects 7 and 8
/// are a tagged link and a form field for its `/Annots`.
fn pdf(entries: &str, content: &str) -> PdfInput {
    let stream = |dict: &str, data: &str| {
        format!(
            "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
            data.len()
        )
    };
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 10 0 R /MarkInfo << /Marked true >> /AcroForm << /Fields [8 0 R] >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] {entries} /Contents 4 0 R /StructParents 0 /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>"),
        stream("", content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode", "DD>"),
        "<< /Type /Annot /Subtype /Link /Rect [38 536 200 554] /QuadPoints [38 554 200 554 38 536 200 536] /Border [0 0 0] /StructParent 1 /A << /S /URI /URI (https://example.com/) >> >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (city) /V (Delhi) /F 4 /Rect [40 440 190 460] /AP << /N 9 0 R >> >>".to_string(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 150 20] /Resources << /Font << /F1 5 0 R >> >>", "BT /F1 10 Tf 4 6 Td (Delhi) Tj ET"),
        "<< /Type /StructTreeRoot /K 11 0 R /ParentTree << /Nums [0 [12 0 R] 1 12 0 R] >> >>".to_string(),
        "<< /Type /StructElem /S /Document /P 10 0 R /Pg 3 0 R /K 12 0 R >>".to_string(),
        "<< /Type /StructElem /S /Link /P 11 0 R /Pg 3 0 R /K [0 << /Type /OBJR /Obj 7 0 R /Pg 3 0 R >>] >>".to_string(),
    ];
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        writeln!(data, "{} 0 obj\n{object}\nendobj", i + 1).unwrap();
    }
    let (xref, size) = (data.len(), objects.len() + 1);
    writeln!(data, "xref\n0 {size}\n0000000000 65535 f ").unwrap();
    for offset in offsets {
        writeln!(data, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        data,
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    PdfInput::Bytes(data)
}

fn config() -> LiteParseConfig {
    LiteParseConfig {
        dpi: Some(72.0),
        output_format: OutputFormat::Markdown,
        extract_annotations: true,
        extract_blocks: true,
        extract_content_bounds: true,
        extract_form_fields: true,
        extract_images: true,
        extract_screenshots: true,
        extract_structure_tree: true,
        extract_vector_graphics: true,
        quiet: true,
        ..LiteParseConfig::default()
    }
}

/// `rect` in tenths of a point.
fn tenths(rect: &Rect) -> [i32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|v| (v * 10.0).round() as i32)
}

/// Every box in the result but those of text and blocks.
fn boxes(result: &ParseResult) -> Vec<(&'static str, [i32; 4])> {
    fn tagged<'a>(element: &'a StructureTreeElement, out: &mut Vec<&'a DocumentAnnotation>) {
        out.extend(&element.annotations);
        element.children.iter().for_each(|child| tagged(child, out));
    }
    let page = &result.pages[0];
    let vectors = page.vector_graphics.as_ref().unwrap();
    let mut links = Vec::new();
    for root in &page.structure_tree.as_ref().unwrap().roots {
        tagged(root, &mut links);
    }

    let mut boxes = Vec::new();
    let mut add = |name, rect: &Rect| boxes.push((name, tenths(rect)));
    add("content", page.content_bounds.as_ref().unwrap());
    for a in page.annotations.as_ref().unwrap() {
        add("annotation", a.rect.as_ref().unwrap());
        a.quadpoint_rects.iter().for_each(|r| add("quadpoints", r));
    }
    for a in links {
        add("tagged link", a.rect.as_ref().unwrap());
    }
    for f in page.form_fields.as_ref().unwrap() {
        add("form field", f.rect.as_ref().unwrap());
    }
    vectors.shapes.iter().for_each(|s| add("shape", &s.bbox));
    vectors.figures.iter().for_each(|f| add("figure", f));
    for l in &vectors.lines {
        let (x, y, width, height) = (l.x1, l.y1, l.x2 - l.x1, l.y2 - l.y1);
        add(
            "line",
            &Rect {
                x,
                y,
                width,
                height,
            },
        );
    }
    result.images.iter().for_each(|i| add("image", &i.bbox));
    boxes.sort_unstable();
    boxes
}

#[tokio::test]
async fn a_turned_page_keeps_its_boxes_and_screenshot_as_displayed() {
    let parse = async |rotate: u32, text: &str| {
        let config = LiteParseConfig {
            ocr_enabled: false,
            ..config()
        };
        let content =
            format!("/Link << /MCID 0 >> BDC BT /F1 12 Tf 14 TL 40 540 Td {text} ET EMC {DRAWING}");
        let page = pdf(&format!("/Rotate {rotate} /Annots [7 0 R 8 0 R]"), &content);
        LiteParse::new(config).parse_input(page).await.unwrap()
    };
    for rotate in [90, 180, 270] {
        let turned = parse(rotate, "(First line of the text) Tj T* (Second line) Tj").await;
        // Too few characters to tell that the page reads sideways, so it is not turned.
        let displayed = parse(rotate, "(First line) Tj").await;
        assert_eq!(boxes(&turned), boxes(&displayed), "/Rotate {rotate}");

        let page = &turned.pages[0];
        let text = &page.text_items[0];
        let link = page.annotations.as_ref().unwrap()[0].rect.as_ref().unwrap();
        let (x, y) = (text.x + text.width / 2.0, text.y + text.height / 2.0);
        assert!(
            (link.x..link.x + link.width).contains(&x)
                && (link.y..link.y + link.height).contains(&y),
            "/Rotate {rotate}: {link:?} is not on its text, centered at ({x}, {y})"
        );
        let screenshot = &turned.screenshots[0];
        assert_eq!(
            (screenshot.width as f32, screenshot.height as f32),
            (page.page_width, page.page_height),
            "/Rotate {rotate}"
        );
    }
}

/// Reads four lines beside or above [`DRAWING`], on a page scanned this many quarter turns
/// clockwise.
struct TurnedLines(usize);

impl OcrEngine for TurnedLines {
    fn name(&self) -> &str {
        "turned-lines"
    }
    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        _pixels: &'c [u8],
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
        let scale = width as f32 / 400.0;
        let line = move |i: usize| {
            let across = i as f32 * 16.0;
            let bbox = match self.0 {
                2 => [60.0, 30.0 + across, 320.0, 42.0 + across],
                _ => [320.0 + across, 100.0, 332.0 + across, 360.0],
            };
            let [x1, y1, x2, y2] = bbox.map(|v| v * scale);
            let mut polygon = [[x1, y1], [x2, y1], [x2, y2], [x1, y2]];
            polygon.rotate_left(self.0);
            OcrResult {
                text: format!("Line number {i} of the scan"),
                bbox: [x1, y1, x2, y2],
                confidence: 0.95,
                polygon: Some(polygon),
                words: Vec::new(),
                rotation: None,
                faint: false,
            }
        };
        Box::pin(async move { Ok((0..4).map(line).collect()) })
    }
}

#[tokio::test]
async fn a_turned_scan_keeps_its_pictures_in_place() {
    for turns in [1, 2, 3] {
        let config = LiteParseConfig {
            ocr_enabled: true,
            ..config()
        };
        let scan = format!("q 400 0 0 600 0 0 cm /Im1 Do Q {DRAWING}");
        let result = LiteParse::new(config)
            .with_ocr_engine(Arc::new(TurnedLines(turns)))
            .parse_input(pdf("", &scan))
            .await
            .unwrap();
        let page = &result.pages[0];
        assert!(page.text.contains("Line number 0 of the scan"));
        // The picture alone is placed: the scan itself covers the page, whichever way it lies.
        let placed: Vec<_> = page
            .blocks
            .iter()
            .flatten()
            .filter(|b| b.kind == "figure")
            .map(|b| tenths(b.bbox.as_ref().unwrap()))
            .collect();
        assert_eq!(placed, [[600, 4600, 900, 400]], "{turns} quarter turns");
        assert_eq!(page.markdown.matches("![](").count(), 1);
        let figures = &page.vector_graphics.as_ref().unwrap().figures;
        assert_eq!(
            figures.iter().map(tenths).collect::<Vec<_>>(),
            [[600, 2700, 2400, 1300]],
            "{turns} quarter turns"
        );
    }
}
