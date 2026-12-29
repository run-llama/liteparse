//! White text on the bare page is never seen, so it is not page text (#432).
//! Every page here is drawn by the test, one way of painting at a time.
use liteparse::stages::{self, ExtractRequest, ExtractionOutputOptions};
use pdfium::Library;

const VISIBLE: &str = "0 g BT /F1 14 Tf 72 100 Td (VISIBLE) Tj ET";
/// White letters at (72, 500), 14 pt: about 92 pt wide.
const WHITE: &str = "1 g BT /F1 14 Tf 72 500 Td (WHITE TEXT) Tj ET";
/// A rectangle around the white letters.
const BOX: &str = "60 490 200 30 re";

const SHADING: &str = "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [60 0 260 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0 0 0.6] /C1 [0.6 0 0] /N 1 >> /Extend [true true] >>";

fn stream(dict: &str, content: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

/// One page. `page` holds extra page entries, such as /Rotate.
fn pdf(content: &str, page: &str) -> Vec<u8> {
    let image = |shade: &str| {
        stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode",
            shade,
        )
    };
    let form = |content: &str| {
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >>",
            content,
        )
    };
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] {page} /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Dark 6 0 R /White 7 0 R /DarkForm 8 0 R /TextForm 9 0 R >> /Shading << /S1 {SHADING} >> /Pattern << /P1 << /Type /Pattern /PatternType 2 /Shading {SHADING} >> >> /ExtGState << /Half << /ca 0.5 >> /Difference << /BM /Difference >> >> >> >>"
        ),
        stream("", content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        image("14>"),
        image("FF>"),
        form(&format!("0.1 g {BOX} f")),
        form(WHITE),
    ];
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, object) in objects.iter().enumerate() {
        xref.push_str(&format!("{:010} 00000 n \n", data.len()));
        data.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let start = data.len();
    data.extend_from_slice(xref.as_bytes());
    data.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    data
}

/// The page's words, sorted: rotated pages list them in another order.
fn words(content: &str, page: &str) -> Vec<String> {
    words_with(content, page, Default::default())
}

fn words_with(content: &str, page: &str, output: ExtractionOutputOptions) -> Vec<String> {
    let lib = Library::init();
    let bytes = pdf(content, page);
    let doc = lib.load_document_from_bytes(&bytes, None).unwrap();
    let request = ExtractRequest {
        output,
        ..Default::default()
    };
    let extraction = stages::extract(&doc, &request).unwrap();
    let mut words: Vec<String> = extraction.pages[0]
        .text_items
        .iter()
        .flat_map(|item| item.text.split_whitespace().map(str::to_string))
        .collect();
    words.sort();
    words
}

fn assert_left_out(name: &str, content: &str) {
    let content = format!("{VISIBLE}\n{content}");
    assert_eq!(words(&content, ""), ["VISIBLE"], "{name}");
}

fn assert_stays(name: &str, content: &str) {
    let content = format!("{VISIBLE}\n{content}");
    assert_eq!(words(&content, ""), ["TEXT", "VISIBLE", "WHITE"], "{name}");
}

#[test]
fn white_text_on_the_bare_page_is_left_out() {
    assert_left_out("gray", WHITE);
    assert_left_out("rgb", &WHITE.replace("1 g", "1 1 1 rg"));
    assert_left_out("cmyk", &WHITE.replace("1 g", "0 0 0 0 k"));
    assert_left_out("in a form", "/TextForm Do");
    assert_left_out(
        "dark box elsewhere",
        &format!("0.1 g 60 600 200 30 re f {WHITE}"),
    );
    assert_left_out("inside an outline", &format!("0.1 G {BOX} S {WHITE}"));
    assert_left_out(
        "dark box clipped away from it",
        &format!("q 300 0 100 100 re W n 0.1 g {BOX} f Q {WHITE}"),
    );
}

#[test]
fn white_text_is_left_out_however_much_of_the_page_it_is() {
    // Like the two stamps on every page of a GPO bill, the first at the place the issue gives.
    let stamps = "1 g BT /F1 1 Tf 0 5 -5 0 22 18 Tm (VerDate Aug 31 2005 05:35 Dec 11, 2008 Jkt 079200 PO 00000 Frm 00002) Tj ET \
        BT /F1 1 Tf 0 5 -5 0 14 18 Tm (operator on STATION with BILLS) Tj ET";
    assert_left_out("stamps in the margin", stamps);
}

#[test]
fn white_text_on_anything_that_shows_it_stays() {
    for (name, under) in [
        ("dark box", format!("0.1 g {BOX} f")),
        (
            "dark box under half of it",
            "0.1 g 60 490 50 30 re f".into(),
        ),
        ("see-through box", format!("q /Half gs 0.1 g {BOX} f Q")),
        ("dark box in a form", "/DarkForm Do".into()),
        (
            "box filled with a gradient",
            format!("/Pattern cs /P1 scn {BOX} f"),
        ),
        ("gradient without a box", format!("q {BOX} W n /S1 sh Q")),
        ("image", "q 200 0 0 30 60 490 cm /Dark Do Q".into()),
        (
            "inline image",
            "q 200 0 0 30 60 490 cm BI /W 1 /H 1 /CS /G /BPC 8 /F /AHx ID 14> EI Q".into(),
        ),
        ("thick line", "0.1 G 20 w 60 505 m 260 505 l S".into()),
    ] {
        assert_stays(name, &format!("{under} {WHITE}"));
    }
}

#[test]
fn white_text_on_a_white_box_stays() {
    assert_stays("white box", &format!("1 g {BOX} f {WHITE}"));
    assert_stays(
        "white image",
        &format!("q 200 0 0 30 60 490 cm /White Do Q {WHITE}"),
    );
}

#[test]
fn letters_that_show_by_themselves_stay() {
    assert_stays("almost white", &WHITE.replace("1 g", "0.99 g"));
    assert_stays("outlined", &format!("0 G 0.5 w 2 Tr {WHITE}"));
    assert_stays(
        "filled with a gradient",
        &WHITE.replace("1 g", "/Pattern cs /P1 scn"),
    );
    assert_stays("blended", &format!("/Difference gs {WHITE}"));
    let pale = "0.995 g BT /F1 14 Tf 72 480 Td (PALE) Tj ET";
    let below = WHITE.replace("500", "460");
    assert_eq!(words(&format!("{WHITE} {pale} {below}"), ""), ["PALE"]);
}

#[test]
fn keep_clipped_text_keeps_clipped_white_text() {
    let content = format!("{VISIBLE} q 0 0 50 50 re W n {WHITE} Q");
    let keep = ExtractionOutputOptions {
        keep_clipped_text: true,
        ..Default::default()
    };
    assert_eq!(words_with(&content, "", keep), ["TEXT", "VISIBLE", "WHITE"]);
    assert_eq!(words(&content, ""), ["VISIBLE"]);
}

#[test]
fn slanted_text_is_judged_where_it_is_drawn() {
    for (cos, sin) in [(0.866, 0.5), (0.5, 0.866), (0.707, -0.707)] {
        let turn = format!("{cos} {sin} {} {cos} 300 400 cm", -sin);
        let text = "1 g BT /F1 14 Tf 0 0 Td (WHITE TEXT) Tj ET";
        assert_left_out("slanted", &format!("q {turn} {text} Q"));
        assert_stays(
            "slanted, on a dark box",
            &format!("q {turn} 0.1 g -10 -10 200 30 re f {text} Q"),
        );
    }
}

#[test]
fn a_page_with_only_white_text_keeps_it() {
    assert_eq!(words(WHITE, ""), ["TEXT", "WHITE"]);
    let cut_off = format!("{WHITE} 0 g BT /F1 14 Tf 72 900 Td (ABOVE THE PAGE) Tj ET");
    assert_eq!(words(&cut_off, ""), ["TEXT", "WHITE"]);
}

#[test]
fn the_check_looks_in_the_right_place_on_any_page() {
    let boxed = WHITE.replace("500", "300").replace("WHITE", "BOXED");
    let content = format!("{VISIBLE} {WHITE} 0.1 g 60 290 200 30 re f {boxed}");
    for page in [
        "",
        "/Rotate 90",
        "/Rotate 180",
        "/Rotate 270",
        "/CropBox [50 80 400 600]",
        "/CropBox [50 80 400 600] /Rotate 90",
        "/UserUnit 2",
        "/UserUnit 4",
    ] {
        assert_eq!(
            words(&content, page),
            ["BOXED", "TEXT", "VISIBLE"],
            "{page}"
        );
    }
}
