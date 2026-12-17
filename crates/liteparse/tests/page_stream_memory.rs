//! Parsing must not hold every page's streams until the end of the parse (#535).
//!
//! PDFium keeps each stream a page loads until the document closes, so on one
//! open document an image-heavy file costs its size again in memory. This file
//! has one test so the process peak (`VmHWM`) belongs to that parse alone.
#![cfg(target_os = "linux")]

use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

const PAGES: usize = 8;
const IMAGE_SIDE: usize = 2896; // one byte per pixel: about 8 MiB per page
const MIB: u64 = 1024 * 1024;

/// A PDF whose pages each draw their own unfiltered 8 MiB image.
fn image_heavy_pdf() -> Vec<u8> {
    let image_len = IMAGE_SIDE * IMAGE_SIDE;
    let mut bytes = Vec::with_capacity(PAGES * (image_len + 1024) + 4096);
    let mut offsets = Vec::new();
    let mut object = |bytes: &mut Vec<u8>, body: &[u8]| {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        bytes.extend_from_slice(body);
        bytes.extend_from_slice(b"\nendobj\n");
    };
    bytes.extend_from_slice(b"%PDF-1.7\n");
    let kids = (0..PAGES)
        .map(|page| format!("{} 0 R", 3 + page * 3))
        .collect::<Vec<_>>()
        .join(" ");
    object(&mut bytes, b"<< /Type /Catalog /Pages 2 0 R >>");
    object(
        &mut bytes,
        format!("<< /Type /Pages /Kids [{kids}] /Count {PAGES} >>").as_bytes(),
    );
    for page in 0..PAGES {
        let id = 3 + page * 3;
        object(
            &mut bytes,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 720 720] /Contents {} 0 R \
                 /Resources << /XObject << /Im0 {} 0 R >> >> >>",
                id + 1,
                id + 2
            )
            .as_bytes(),
        );
        let content = b"q 720 0 0 720 0 0 cm /Im0 Do Q";
        let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        stream.extend_from_slice(content);
        stream.extend_from_slice(b"\nendstream");
        object(&mut bytes, &stream);
        let mut image = format!(
            "<< /Type /XObject /Subtype /Image /Width {IMAGE_SIDE} /Height {IMAGE_SIDE} \
             /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {image_len} >>\nstream\n"
        )
        .into_bytes();
        image.resize(image.len() + image_len, (page * 31) as u8);
        image.extend_from_slice(b"\nendstream");
        object(&mut bytes, &image);
    }
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in &offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len() + 1
        )
        .as_bytes(),
    );
    bytes
}

/// Peak resident memory of this process so far, in bytes.
fn peak_rss() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        * 1024
}

#[tokio::test]
async fn parse_does_not_keep_every_page_stream_alive() {
    let pdf = image_heavy_pdf();
    let file_len = pdf.len() as u64;
    let before = peak_rss();

    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        ..Default::default()
    });
    let result = parser.parse_input(PdfInput::Bytes(pdf)).await.unwrap();
    assert_eq!(result.pages.len(), PAGES);

    // Holding every page's image at once would add the file size again
    // (64 MiB). One page at a time adds about one image (8 MiB).
    let growth = peak_rss().saturating_sub(before);
    assert!(
        growth < 32 * MIB,
        "peak memory grew by {} MiB while parsing a {} MiB file",
        growth / MIB,
        file_len / MIB
    );
}
