//! A ligature glyph whose /ToUnicode entry has several code points: PDFium splits it into one
//! char per code point and reverses right-to-left runs one char at a time, so the letters of
//! an Arabic ligature came back reversed ("يف" for "في", "هللا" for "الله", #545). They now
//! come back in /ToUnicode order, with any marks, spaces and digits inside the glyph in their
//! place ("لَا", "اللّه", "صلى الله", "لاً", "ب١٢"). A glyph mapped to a presentation-form ligature
//! (U+FEFB) and a Latin "fi" ligature keep their order. The table model's units, which read
//! PDFium's chars on their own, get the same order.

use liteparse::table_model::units::pdf_units;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};
use pdfium::Library;

/// One glyph per line, from a Type3 font (a filled box) whose /ToUnicode maps codes 1-5 to
/// "في", "الله", "لا" (lam-alef as two code points), U+FEFB (lam-alef presentation form), "fi",
/// and codes 6-10 to "لَا", "اللّه", "صلى الله", "لاً", "ب١٢".
fn ligature_pdf() -> Vec<u8> {
    let content = "BT /F1 12 Tf 100 160 Td <01> Tj ET\n\
BT /F1 12 Tf 100 130 Td <02> Tj ET\n\
BT /F1 12 Tf 100 100 Td <03> Tj ET\n\
BT /F1 12 Tf 100 70 Td <04> Tj ET\n\
BT /F1 12 Tf 100 40 Td <05> Tj ET\n\
BT /F1 12 Tf 100 340 Td <06> Tj ET\n\
BT /F1 12 Tf 100 310 Td <07> Tj ET\n\
BT /F1 12 Tf 100 280 Td <08> Tj ET\n\
BT /F1 12 Tf 100 250 Td <09> Tj ET\n\
BT /F1 12 Tf 100 220 Td <0A> Tj ET";
    let glyph = "1000 0 0 0 1000 700 d1 0 0 1000 700 re f";
    let to_unicode = "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
10 beginbfchar\n\
<01> <0641064A>\n\
<02> <0627064406440647>\n\
<03> <06440627>\n\
<04> <FEFB>\n\
<05> <00660069>\n\
<06> <0644064E0627>\n\
<07> <06270644064406510647>\n\
<08> <06350644064900200627064406440647>\n\
<09> <06440627064B>\n\
<0A> <062806610662>\n\
endbfchar\n\
endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 700] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /g 6 0 R >> /Encoding << /Type /Encoding /Differences [1 /g /g /g /g /g /g /g /g /g /g] >> /FirstChar 1 /LastChar 10 /Widths [1000 1000 1000 1000 1000 1000 1000 1000 1000 1000] /ToUnicode 7 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        format!("<< /Length {} >>\nstream\n{glyph}\nendstream", glyph.len()),
        format!("<< /Length {} >>\nstream\n{to_unicode}\nendstream", to_unicode.len()),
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
async fn ligature_glyphs_keep_their_tounicode_order() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(ligature_pdf()))
        .await
        .unwrap();
    let lines: Vec<&str> = result.pages[0]
        .text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        lines,
        [
            "\u{0644}\u{064E}\u{0627}",
            "\u{0627}\u{0644}\u{0644}\u{0651}\u{0647}",
            "صلى الله",
            "\u{0644}\u{0627}\u{064B}",
            "ب١٢",
            "في",
            "الله",
            "لا",
            "لا",
            "fi"
        ],
        "{lines:?}"
    );
}

#[test]
fn table_units_read_ligature_glyphs_in_tounicode_order() {
    let lib = Library::init();
    let bytes = ligature_pdf();
    let doc = lib.load_document_from_bytes(&bytes, None).unwrap();
    let page = doc.page(0).unwrap();
    let texts: Vec<String> = pdf_units(&page).0.into_iter().map(|u| u.text).collect();
    for word in [
        "\u{0644}\u{064E}\u{0627}",
        "\u{0627}\u{0644}\u{0644}\u{0651}\u{0647}",
        "صلى الله",
        "\u{0644}\u{0627}\u{064B}",
        "ب١٢",
        "في",
    ] {
        assert!(texts.iter().any(|t| t == word), "{word} in {texts:?}");
    }
    // PDFium's order of the split glyphs is gone ("يف" for "في", "هللا" for "الله")
    assert!(
        texts
            .iter()
            .all(|t| !t.contains("يف") && !t.contains("هللا")),
        "{texts:?}"
    );
}
