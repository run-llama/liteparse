//! /ActualText written in visual order (crbug.com/582704055). Some producers draw each Arabic word
//! left to right, glyph by glyph, and give a run of its glyphs an /ActualText that is the glyphs'
//! own texts from left to right: "ةمكوح" over the glyphs of "حوكمة". PDFium takes /ActualText to
//! be in reading order, so every such word came out reversed. It now reads in reading order,
//! including where the run is only part of a word ("ربمسي" next to a plain "د" for "ديسمبر"),
//! and an /ActualText already in reading order is left as it is.

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

/// A Type3 font (each glyph a filled box) whose glyph names are the Arabic letters' AGL names
/// and whose /ToUnicode maps each code to its letter. Codes: 1 ة, 2 م, 3 ك, 4 و, 5 ح, 6 ر, 7 ب,
/// 8 س, 9 ي, 10 د.
fn pdf() -> Vec<u8> {
    // one text object drawing `codes` left to right, 8pt apart
    let glyphs = |codes: &[u8], x: f32, y: f32| -> String {
        let hex: String = codes.iter().map(|c| format!("{c:02X}")).collect();
        format!("1 0 0 1 {x} {y} Tm <{hex}> Tj\n")
    };
    let actual = |text: &str| -> String {
        let hex: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
        format!("/Span << /ActualText <FEFF{hex}> >> BDC\n")
    };
    let mut content = String::new();
    // line 1: "حوكمة" with /ActualText in visual order
    content += &actual("ةمكوح");
    content += &format!(
        "BT /F1 10 Tf\n{}ET\nEMC\n",
        glyphs(&[1, 2, 3, 4, 5], 100.0, 700.0)
    );
    // line 2: the same glyphs with /ActualText in reading order
    content += &actual("حوكمة");
    content += &format!(
        "BT /F1 10 Tf\n{}ET\nEMC\n",
        glyphs(&[1, 2, 3, 4, 5], 100.0, 670.0)
    );
    // line 3: "ديسمبر": a run "ربمسي" in visual order, then a plain "د" to its right
    content += &actual("ربمسي");
    content += &format!(
        "BT /F1 10 Tf\n{}ET\nEMC\n",
        glyphs(&[6, 7, 2, 8, 9], 100.0, 640.0)
    );
    content += &format!("BT /F1 10 Tf\n{}ET\n", glyphs(&[10], 140.0, 640.0));

    let names = [
        "uni0629.fina",
        "uni0645.medi",
        "uni0643.init",
        "uni0648.fina",
        "uni062D.init",
        "uni0631.fina",
        "uni0628.medi",
        "uni0633.medi",
        "uni064A.medi",
        "uni062F.init",
    ];
    let differences: String = names.iter().map(|n| format!("/{n} ")).collect();
    let char_procs: String = names.iter().map(|n| format!("/{n} 6 0 R ")).collect();
    let widths = vec!["800"; names.len()].join(" ");
    let letters = "ةمكوحربسيد";
    let bfchars: String = letters
        .chars()
        .enumerate()
        .map(|(k, c)| format!("<{:02X}> <{:04X}>\n", k + 1, c as u32))
        .collect();
    let to_unicode = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
{} beginbfchar\n{bfchars}endbfchar\n\
endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend",
        names.len()
    );
    let glyph = "800 0 0 0 800 700 d1 0 0 800 700 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        format!(
            "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 800 700] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << {char_procs}>> /Encoding << /Type /Encoding /Differences [1 {differences}] >> /FirstChar 1 /LastChar {} /Widths [{widths}] /ToUnicode 7 0 R >>",
            names.len()
        ),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        format!("<< /Length {} >>\nstream\n{glyph}\nendstream", glyph.len() + 1),
        format!("<< /Length {} >>\nstream\n{to_unicode}\nendstream", to_unicode.len() + 1),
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
async fn visual_order_actual_text_reads_in_reading_order() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    });
    let result = parser.parse_input(PdfInput::Bytes(pdf())).await.unwrap();
    let lines: Vec<&str> = result.pages[0]
        .text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(lines, ["حوكمة", "حوكمة", "ديسمبر"], "{lines:?}");
}
