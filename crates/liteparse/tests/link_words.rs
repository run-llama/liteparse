//! A link annotation over part of a line links only the words it covers.
use liteparse::config::OcrBackend;
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};

const LEFT: f32 = 50.0;
const SIZE: f32 = 10.0;

/// The advance of `c` in the test font, in thousandths of the font size. The
/// font's `/Widths` come from here, so a word's box follows from the text. The
/// widths differ: a page whose glyphs are all one width reads as monospace,
/// and monospace text takes the code path, which keeps no links.
fn advance(c: char) -> u32 {
    match c {
        ' ' | '.' | ',' => 250,
        'A'..='Z' => 650,
        'i' | 'l' | 't' | 'f' => 300,
        'm' | 'w' => 800,
        _ => 520,
    }
}

fn width(text: &str) -> f32 {
    text.chars().map(advance).sum::<u32>() as f32 * SIZE / 1000.0
}

struct Line<'a> {
    text: &'a str,
    baseline: f32,
    /// A lead-in at the start of `text` set in the bold font, e.g. `"Note:"`.
    bold: &'a str,
    /// `(words, uri)`: a link annotation over the first occurrence of `words`.
    links: &'a [(&'a str, &'a str)],
}

async fn markdown(lines: &[Line<'_>]) -> String {
    let result = LiteParse::new(LiteParseConfig {
        ocr_backend: Some(OcrBackend::Tesseract),
        ocr_enabled: false,
        output_format: OutputFormat::Markdown,
        quiet: true,
        ..LiteParseConfig::default()
    })
    .parse_input(PdfInput::Bytes(pdf(lines)))
    .await
    .unwrap();
    result.pages[0].markdown.trim().to_string()
}

fn pdf(lines: &[Line<'_>]) -> Vec<u8> {
    let content: String = lines
        .iter()
        .map(|l| {
            let rest = &l.text[l.bold.len()..];
            format!(
                "BT /F2 {SIZE} Tf {LEFT} {} Td ({}) Tj /F1 {SIZE} Tf ({rest}) Tj ET\n",
                l.baseline, l.bold
            )
        })
        .collect();
    let annotations: Vec<String> = lines
        .iter()
        .flat_map(|l| {
            l.links.iter().map(move |(words, uri)| {
                let start = l.text.find(words).expect("linked words are on the line");
                let x0 = LEFT + width(&l.text[..start]);
                let x1 = x0 + width(words);
                format!(
                    "<< /Type /Annot /Subtype /Link /Rect [{x0} {} {x1} {}] /Border [0 0 0] /A << /S /URI /URI ({uri}) >> >>",
                    l.baseline - 3.0,
                    l.baseline + 9.0,
                )
            })
        })
        .collect();
    let first_annotation = 7;
    let refs: Vec<String> = (0..annotations.len())
        .map(|i| format!("{} 0 R", first_annotation + i))
        .collect();
    let widths = (32u8..=126)
        .map(|b| advance(b as char).to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R /F2 6 0 R >> >> /Contents 5 0 R /Annots [{}] >>",
            refs.join(" ")
        ),
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 32 /LastChar 126 /Widths [{widths}] >>"
        ),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        format!(
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /FirstChar 32 /LastChar 126 /Widths [{widths}] >>"
        ),
    ];
    objects.extend(annotations);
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
async fn a_link_inside_a_line_wraps_only_its_words() {
    let md = markdown(&[Line {
        text: "Please see the timetable for the shuttle.",
        baseline: 700.0,
        bold: "",
        links: &[("the timetable", "https://example.com/t")],
    }])
    .await;
    assert_eq!(
        md,
        "Please see [the timetable](https://example.com/t) for the shuttle."
    );
}

#[tokio::test]
async fn a_link_on_the_first_word_is_kept() {
    // The line's center lies outside the link, so matching whole items lost it.
    let md = markdown(&[Line {
        text: "Timetable leaves at noon from the square.",
        baseline: 700.0,
        bold: "",
        links: &[("Timetable", "https://example.com/t")],
    }])
    .await;
    assert_eq!(
        md,
        "[Timetable](https://example.com/t) leaves at noon from the square."
    );
}

#[tokio::test]
async fn a_link_wrapped_onto_the_next_line_is_one_link() {
    // One annotation per line, as a browser exports a wrapped link.
    let md = markdown(&[
        Line {
            text: "The list is in the official",
            baseline: 700.0,
            bold: "",
            links: &[("official", "https://example.com/h")],
        },
        Line {
            text: "camp handbook for this year.",
            baseline: 688.0,
            bold: "",
            links: &[("camp handbook", "https://example.com/h")],
        },
    ])
    .await;
    assert_eq!(
        md,
        "The list is in the [official camp handbook](https://example.com/h) for this year."
    );
}

#[tokio::test]
async fn two_links_on_one_line_keep_their_own_addresses() {
    let md = markdown(&[Line {
        text: "Read the guide or the map before you go.",
        baseline: 700.0,
        bold: "",
        links: &[
            ("guide", "https://example.com/g"),
            ("map", "https://example.com/m"),
        ],
    }])
    .await;
    assert_eq!(
        md,
        "Read the [guide](https://example.com/g) or the [map](https://example.com/m) before you go."
    );
}

#[tokio::test]
async fn a_link_after_a_bold_lead_in_wraps_only_its_words() {
    // The bold lead-in splits the line into weight pieces; the link still
    // follows the words, not the regular piece's center.
    let md = markdown(&[Line {
        text: "Note: please see the timetable for the shuttle.",
        baseline: 700.0,
        bold: "Note:",
        links: &[("the timetable", "https://example.com/t")],
    }])
    .await;
    assert_eq!(
        md,
        "**Note:** please see [the timetable](https://example.com/t) for the shuttle."
    );
}

#[tokio::test]
async fn a_linked_bold_lead_in_keeps_its_link() {
    let md = markdown(&[Line {
        text: "Timetable: leaves at noon from the square.",
        baseline: 700.0,
        bold: "Timetable:",
        links: &[("Timetable:", "https://example.com/t")],
    }])
    .await;
    assert_eq!(
        md,
        "[**Timetable:**](https://example.com/t) leaves at noon from the square."
    );
}
