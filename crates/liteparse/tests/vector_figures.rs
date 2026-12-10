//! With vector graphics extraction on, each page reports the regions its
//! layout treats as figures.
use liteparse::config::OcrBackend;
use liteparse::types::{PdfInput, Rect};
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

const PAGE_HEIGHT: f32 = 842.0;

/// A one-page PDF with a line of text above and below `drawing`, a content
/// stream fragment in PDF user space.
fn pdf(drawing: &str) -> Vec<u8> {
    let content = format!(
        "BT /F1 12 Tf 72 762 Td (Report on the onboarding process and its owners.) Tj ET\n{drawing}\nBT /F1 11 Tf 72 82 Td (The figure above shows the steps in order.) Tj ET\n"
    );
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        data.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = data.len();
    data.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        data.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    data.extend_from_slice(
        format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    data
}

/// Four labelled boxes joined by arrows, one of them diagonal: a flow chart
/// spanning x 100..420 and y 482..642 in user space.
fn flow_chart() -> String {
    let mut ops = String::from("1 w\n");
    for (x, y, label) in [
        (100, 602, "Request"),
        (300, 602, "Review"),
        (300, 482, "Approve"),
        (100, 482, "Reject"),
    ] {
        ops.push_str(&format!(
            "{x} {y} 120 40 re S\nBT /F1 10 Tf {} {} Td ({label}) Tj ET\n",
            x + 10,
            y + 15
        ));
    }
    ops.push_str("220 622 m 300 622 l S\n360 602 m 360 522 l S\n300 502 m 220 502 l S\n300 602 m 220 522 l S\n");
    ops
}

async fn figures(pdf: Vec<u8>, extract_vector_graphics: bool) -> Option<Vec<Rect>> {
    let result = LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Json,
        extract_vector_graphics,
        quiet: true,
        ..LiteParseConfig::default()
    })
    .parse_input(PdfInput::Bytes(pdf))
    .await
    .unwrap();
    result.pages[0]
        .vector_graphics
        .as_ref()
        .map(|v| v.figures.clone())
}

#[tokio::test]
async fn a_drawn_diagram_is_reported_as_one_figure_region() {
    let found = figures(pdf(&flow_chart()), true).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let f = &found[0];
    // viewport space: top-left origin
    let close = |a: f32, b: f32| (a - b).abs() < 2.0;
    assert!(
        close(f.x, 100.0)
            && close(f.y, PAGE_HEIGHT - 642.0)
            && close(f.width, 320.0)
            && close(f.height, 160.0),
        "{f:?}"
    );
}

#[tokio::test]
async fn a_ruled_table_is_not_a_figure() {
    let mut grid = String::from("0.5 w\n");
    for row in 0..5 {
        let y = 642 - row * 25;
        grid.push_str(&format!("80 {y} m 500 {y} l S\n"));
    }
    for column in 0..4 {
        let x = 80 + column * 140;
        grid.push_str(&format!("{x} 642 m {x} 542 l S\n"));
    }
    for row in 0..4 {
        for column in 0..3 {
            grid.push_str(&format!(
                "BT /F1 10 Tf {} {} Td (cell {row}{column}) Tj ET\n",
                90 + column * 140,
                625 - row * 25
            ));
        }
    }
    assert_eq!(figures(pdf(&grid), true).await, Some(vec![]));
}

#[tokio::test]
async fn figure_regions_need_vector_graphics_extraction() {
    assert!(figures(pdf(&flow_chart()), false).await.is_none());
}
