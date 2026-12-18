//! Right-to-left text with vowel marks, as Chrome / Skia write it (#804). The glyphs are drawn
//! left to right, one text object each, and a letter with its marks is one /ActualText span over
//! two objects: the marks' glyph, drawn above or below the line, then the letter's. PDFium lays the
//! span's text over the first object only, the mark, so the cluster left its line, its chars came
//! back in any order, and the line's words and spaces were placed by those boxes. The lines now
//! read in order, with their marks on their letters.

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

/// Glyph codes: letters and marks of the three lines (the /ToUnicode below maps them).
const LETTERS: &[(u8, u32)] = &[
    (1, 0x0628),  // ب
    (2, 0x062A),  // ت
    (3, 0x0643),  // ك
    (4, 0x0633),  // س
    (5, 0x0645),  // م
    (6, 0x0650),  // kasra
    (7, 0x0652),  // sukun
    (8, 0x05E9),  // ש
    (9, 0x05B8),  // qamats
    (11, 0x05DC), // ל
    (12, 0x05D5), // ו
    (13, 0x05DD), // ם
    (14, 0x0646), // ن
    (15, 0x062E), // خ
    (16, 0x0647), // ه
    (17, 0x0654), // hamza above
    (18, 0x06A9), // ک
    (19, 0x0627), // ا
];

/// Marks get a small glyph; letters a box as wide as their advance.
fn is_mark(code: u8) -> bool {
    matches!(code, 6 | 7 | 9 | 17)
}

/// One glyph, drawn as its own text object at (x, y).
fn glyph(code: u8, x: f32, y: f32) -> String {
    format!("BT /F1 12 Tf 1 0 0 1 {x} {y} Tm <{code:02X}> Tj ET\n")
}

/// A cluster: the mark's glyph (above or below the line) then the letter's, in one /ActualText.
fn cluster(text: &str, mark: u8, mark_dy: f32, letter: u8, x: f32, y: f32) -> String {
    let hex: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
    format!(
        "/Span << /ActualText <FEFF{hex}> >> BDC\n{}{}EMC\n",
        glyph(mark, x + 1.5, y + mark_dy),
        glyph(letter, x, y)
    )
}

fn pdf() -> Vec<u8> {
    let mut content = String::new();
    // "بِسْمِ كتب", drawn left to right: كتب (ب ت ك), a word gap, then مِ سْ بِ
    let y = 700.0;
    for (k, code) in [1, 2, 3].into_iter().enumerate() {
        content += &glyph(code, 100.0 + 7.2 * k as f32, y);
    }
    content += &cluster("م\u{0650}", 6, -4.0, 5, 128.0, y);
    content += &cluster("س\u{0652}", 7, 10.0, 4, 135.2, y);
    content += &cluster("ب\u{0650}", 6, -4.0, 1, 142.4, y);
    // "שָׁלוֹם": ם, then וֹ (one object, its own span), ל, and שָׁ as mark + letter
    let y = 660.0;
    content += &glyph(13, 100.0, y);
    content += "/Span << /ActualText <FEFF05D505B9> >> BDC\n";
    content += &glyph(12, 107.2, y);
    content += "EMC\n";
    content += &glyph(11, 114.4, y);
    content += &cluster("\u{05E9}\u{05B8}\u{05C1}", 9, -4.0, 8, 121.6, y);
    // "نسخهٔ کتاب": کتاب (ب ا ت ک), a word gap, then هٔ (mark above), خ, س, ن
    let y = 620.0;
    for (k, code) in [1, 19, 2, 18].into_iter().enumerate() {
        content += &glyph(code, 100.0 + 7.2 * k as f32, y);
    }
    content += &cluster("ه\u{0654}", 17, 10.0, 16, 135.0, y);
    for (k, code) in [15, 4, 14].into_iter().enumerate() {
        content += &glyph(code, 142.2 + 7.2 * k as f32, y);
    }

    let n = 19;
    let names: String = (1..=n)
        .map(|c| if is_mark(c) { "/m " } else { "/g " })
        .collect();
    let widths: String = (1..=n)
        .map(|c| if is_mark(c) { "0 " } else { "600 " })
        .collect();
    let bfchars: String = LETTERS
        .iter()
        .map(|&(c, u)| format!("<{c:02X}> <{u:04X}>\n"))
        .collect();
    let to_unicode = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
{} beginbfchar\n{bfchars}endbfchar\n\
endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend",
        LETTERS.len()
    );
    let letter_glyph = "600 0 0 0 600 700 d1 0 0 600 700 re f";
    let mark_glyph = "0 0 0 0 300 150 d1 0 0 300 150 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        format!(
            "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 600 700] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /g 6 0 R /m 7 0 R >> /Encoding << /Type /Encoding /Differences [1 {names}] >> /FirstChar 1 /LastChar {n} /Widths [{widths}] /ToUnicode 8 0 R >>"
        ),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        format!("<< /Length {} >>\nstream\n{letter_glyph}\nendstream", letter_glyph.len() + 1),
        format!("<< /Length {} >>\nstream\n{mark_glyph}\nendstream", mark_glyph.len() + 1),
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
async fn rtl_lines_with_mark_clusters_read_in_order() {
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
    assert_eq!(
        lines,
        [
            "ب\u{0650}س\u{0652}م\u{0650} كتب",
            "ש\u{05B8}\u{05C1}לו\u{05B9}ם",
            "نسخه\u{0654} کتاب",
        ],
        "{lines:?}"
    );
}
