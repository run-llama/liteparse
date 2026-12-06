//! A composite (Type0, Identity-H) font with no /ToUnicode: PDFium passes each
//! glyph's CID through as its code point, so CID 0x0B36 read as Oriya "ଶ" (#727).
//! Such glyphs come out as U+FFFD; the mapped Latin text around them is unchanged.

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

fn unmapped_cid_pdf() -> Vec<u8> {
    // "x" and "y" from Helvetica, with two subscript glyphs of an Identity-H
    // font that has no /ToUnicode between them.
    let content = "BT /F1 12 Tf 20 60 Td (x) Tj ET\n\
BT /F2 7 Tf 27 57 Td <0B360B35> Tj ET\n\
BT /F1 12 Tf 45 60 Td (y) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 4 0 R /F2 6 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type0 /BaseFont /CIDFont+F8 /Encoding /Identity-H /DescendantFonts [7 0 R] >>".to_string(),
        "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /CIDFont+F8 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 500 /CIDToGIDMap /Identity >>".to_string(),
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
    data
}

#[tokio::test]
async fn unmapped_cid_glyphs_become_replacement_chars() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(unmapped_cid_pdf()))
        .await
        .unwrap();
    let text = &result.pages[0].text;
    assert!(
        !text.chars().any(|c| ('\u{0B00}'..='\u{0D7F}').contains(&c)),
        "raw CIDs leaked as Indic letters: {text:?}"
    );
    assert_eq!(text.matches('\u{FFFD}').count(), 2, "{text:?}");
    assert!(text.contains('x') && text.contains('y'), "{text:?}");
}
