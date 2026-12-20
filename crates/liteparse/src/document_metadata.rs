//! Document-level PDF provenance metadata extraction.

use crate::types::{DocumentMetadata, PdfInput};
use pdfium::Document;
use std::io::{Read, Seek, SeekFrom};

const SCAN_BUFFER_BYTES: usize = 1 << 20;
const SCAN_OVERLAP: usize = 64;
const XMP_MAX_BYTES: usize = 64 * 1024;
/// Above this size, resolving the catalog's `/Metadata` object costs more than
/// the whole parse: lopdf decodes every stream, so a 103 MB file takes ~7.8 s
/// (worst case measured under the cap is ~0.5 s). Larger documents report no
/// `xmp` at all rather than a cheaper guess — the first `<?xpacket` in the raw
/// bytes is frequently an embedded image's packet, not the document's.
#[cfg(not(target_arch = "wasm32"))]
const XMP_CATALOG_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub fn extract(input: &PdfInput, document: &Document<'_>) -> DocumentMetadata {
    let mut metadata = match input {
        #[cfg(not(target_arch = "wasm32"))]
        PdfInput::Path(path) => std::fs::File::open(path)
            .ok()
            .map(|mut file| extract_raw_facts(&mut file))
            .unwrap_or_default(),
        PdfInput::Bytes(bytes) => extract_raw_facts(&mut std::io::Cursor::new(bytes)),
        #[cfg(target_arch = "wasm32")]
        PdfInput::Path(_) => DocumentMetadata::default(),
    };

    // `meta_text` reports an Info key that is present but empty as `Some("")`;
    // the metadata block has always treated that as absent.
    metadata.creation_date = document
        .meta_text("CreationDate")
        .filter(|value| !value.is_empty());
    metadata.mod_date = document
        .meta_text("ModDate")
        .filter(|value| !value.is_empty());
    metadata.file_version = document.file_version();
    let security_revision = document.security_handler_revision();
    metadata.is_encrypted = Some(security_revision != -1);
    if security_revision != -1 {
        metadata.security_handler_revision = Some(security_revision);
        metadata.permissions = Some(document.permissions());
    }
    let signatures = document.signature_summary(metadata.raw_file_size);
    metadata.signature_count = signatures.count;
    metadata.signature_byte_range_reaches_eof = signatures.byte_range_reaches_eof;

    #[cfg(not(target_arch = "wasm32"))]
    if let Some((xmp, truncated)) = catalog_xmp(input, metadata.raw_file_size) {
        metadata.xmp = Some(xmp);
        metadata.xmp_truncated = Some(truncated);
    }
    metadata
}

/// Read the document catalog's `/Metadata` XMP stream — the only XMP that is
/// certainly the document's own. `None` when the file is too large to parse
/// cheaply, has no catalog metadata, or cannot be decoded (encrypted or
/// damaged); the caller then reports no XMP.
#[cfg(not(target_arch = "wasm32"))]
fn catalog_xmp(input: &PdfInput, file_size: Option<u64>) -> Option<(String, bool)> {
    if file_size? > XMP_CATALOG_MAX_FILE_BYTES {
        return None;
    }
    let document = match input {
        PdfInput::Path(path) => lopdf::Document::load(path).ok()?,
        PdfInput::Bytes(bytes) => lopdf::Document::load_mem(bytes).ok()?,
    };
    let object = document.catalog().ok()?.get(b"Metadata").ok()?;
    let stream = document.dereference(object).ok()?.1.as_stream().ok()?;
    let bytes = stream
        .decompressed_content()
        .unwrap_or_else(|_| stream.content.clone());
    let truncated = bytes.len() > XMP_MAX_BYTES;
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(XMP_MAX_BYTES)]).into_owned();
    (!text.trim().is_empty()).then_some((text, truncated))
}

fn extract_raw_facts<R: Read + Seek>(reader: &mut R) -> DocumentMetadata {
    let mut metadata = DocumentMetadata::default();
    let file_size = reader.seek(SeekFrom::End(0)).ok();
    metadata.raw_file_size = file_size;
    if reader.seek(SeekFrom::Start(0)).is_err() {
        return metadata;
    }

    let mut buffer = vec![0u8; SCAN_BUFFER_BYTES];
    let mut carry = 0usize;
    let mut eof_count = 0u32;
    let mut startxref_count = 0u32;

    loop {
        // Must be a full fill, not a single `read`: a short read would shrink
        // the window below a marker's length and lose it entirely.
        let got = fill_buffer(reader, &mut buffer[carry..]);
        let window_len = carry + got;
        if window_len == 0 {
            break;
        }
        let countable = if got > 0 && window_len > SCAN_OVERLAP {
            window_len - SCAN_OVERLAP
        } else {
            window_len
        };
        let window = &buffer[..window_len];
        eof_count = eof_count.saturating_add(count_occurrences_before(window, b"%%EOF", countable));
        startxref_count = startxref_count.saturating_add(count_occurrences_before(
            window,
            b"startxref",
            countable,
        ));
        if got == 0 {
            break;
        }
        carry = window_len - countable;
        buffer.copy_within(countable..window_len, 0);
    }

    metadata.eof_section_count = Some(eof_count);
    metadata.startxref_count = Some(startxref_count);

    if let Some(file_size) = file_size {
        let tail_start = file_size.saturating_sub(SCAN_BUFFER_BYTES as u64);
        if reader.seek(SeekFrom::Start(tail_start)).is_ok()
            && let Some(tail) = read_up_to(reader, (file_size - tail_start) as usize)
        {
            metadata.trailer_id_pair_differs = trailer_id_pair_differs(&tail);
        }
    }

    metadata
}

/// Read up to `max` bytes, retrying short reads. `None` when the reader
/// yielded nothing at all.
fn read_up_to<R: Read>(reader: &mut R, max: usize) -> Option<Vec<u8>> {
    let mut buffer = vec![0u8; max];
    let got = fill_buffer(reader, &mut buffer);
    buffer.truncate(got);
    (got > 0).then_some(buffer)
}

/// Fill `buf` completely, looping over short reads. Returns the byte count,
/// short only at EOF or on a read error.
fn fill_buffer<R: Read>(reader: &mut R, buf: &mut [u8]) -> usize {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(got) => filled += got,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    filled
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

fn count_occurrences_before(haystack: &[u8], needle: &[u8], start_limit: usize) -> u32 {
    memchr::memmem::find_iter(haystack, needle)
        .take_while(|offset| *offset < start_limit)
        .count()
        .min(u32::MAX as usize) as u32
}

fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode a PDF hexadecimal string `<...>` starting at `start` (pointing at `<`).
/// Ignores embedded PDF whitespace, decodes hex digits case-insensitively, and
/// pads an odd trailing digit with `0` per PDF 1.7 §7.3.4.3.
fn parse_pdf_hex_string(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut pos = start + 1;
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    while pos < bytes.len() {
        let b = bytes[pos];
        pos += 1;
        if b == b'>' {
            if let Some(hi) = high {
                out.push(hi << 4);
            }
            return Some((out, pos));
        }
        if is_pdf_whitespace(b) {
            continue;
        }
        let nibble = hex_nibble(b)?;
        match high.take() {
            None => high = Some(nibble),
            Some(hi) => out.push((hi << 4) | nibble),
        }
    }
    None
}

/// Decode a PDF literal string `(...)` starting at `start` (pointing at `(`)
/// per PDF 1.7 §7.3.4.2, handling balanced parentheses, backslash escapes,
/// octal codes, line continuations, and CR/CRLF normalization.
fn parse_pdf_literal_string(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if bytes.get(start) != Some(&b'(') {
        return None;
    }
    let mut pos = start + 1;
    let mut depth = 1usize;
    let mut out = Vec::new();
    while pos < bytes.len() {
        let b = bytes[pos];
        pos += 1;
        match b {
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((out, pos));
                }
                out.push(b')');
            }
            b'\r' => {
                if bytes.get(pos) == Some(&b'\n') {
                    pos += 1;
                }
                out.push(b'\n');
            }
            b'\\' => {
                let esc = *bytes.get(pos)?;
                pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'\n' => {}
                    b'\r' => {
                        if bytes.get(pos) == Some(&b'\n') {
                            pos += 1;
                        }
                    }
                    b'0'..=b'7' => {
                        let mut val = (esc - b'0') as u16;
                        for _ in 0..2 {
                            if let Some(&d @ b'0'..=b'7') = bytes.get(pos) {
                                val = val * 8 + (d - b'0') as u16;
                                pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push((val & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

fn parse_pdf_string(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    match bytes.get(start)? {
        b'<' => parse_pdf_hex_string(bytes, start),
        b'(' => parse_pdf_literal_string(bytes, start),
        _ => None,
    }
}

fn trailer_id_pair_differs(bytes: &[u8]) -> Option<bool> {
    let mut cursor = 0usize;
    let mut last_pair: Option<(Vec<u8>, Vec<u8>)> = None;
    while let Some(offset) = find_bytes(&bytes[cursor..], b"/ID") {
        let id_start = cursor + offset;
        let mut pos = id_start + 3;
        while bytes.get(pos).is_some_and(|b| is_pdf_whitespace(*b)) {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b'[') {
            pos += 1;
            while bytes.get(pos).is_some_and(|b| is_pdf_whitespace(*b)) {
                pos += 1;
            }
            if let Some((first, after_first)) = parse_pdf_string(bytes, pos) {
                pos = after_first;
                while bytes.get(pos).is_some_and(|b| is_pdf_whitespace(*b)) {
                    pos += 1;
                }
                if let Some((second, after_second)) = parse_pdf_string(bytes, pos) {
                    pos = after_second;
                    while bytes.get(pos).is_some_and(|b| is_pdf_whitespace(*b)) {
                        pos += 1;
                    }
                    if bytes.get(pos) == Some(&b']') {
                        last_pair = Some((first, second));
                    }
                }
            }
        }
        cursor = id_start + 3;
    }
    last_pair.map(|(first, second)| first != second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_raw_provenance_facts() {
        let pdf = b"%PDF-1.4\n/ID [<aaaa><bbbb>]\nstartxref\n1\n%%EOF\n\
                    update\n/ID [ <cccc> <dddd> ]\nstartxref\n2\n%%EOF\ntail";
        let metadata = extract_raw_facts(&mut std::io::Cursor::new(pdf));
        assert_eq!(metadata.raw_file_size, Some(pdf.len() as u64));
        assert_eq!(metadata.eof_section_count, Some(2));
        assert_eq!(metadata.startxref_count, Some(2));
        assert_eq!(metadata.trailer_id_pair_differs, Some(true));
        // XMP comes from the catalog only; the raw scan never guesses at it.
        assert_eq!(metadata.xmp, None);
    }

    /// A reader that hands back one byte at a time, like a slow pipe.
    struct DripReader(std::io::Cursor<Vec<u8>>);

    impl Read for DripReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let take = buf.len().min(1);
            self.0.read(&mut buf[..take])
        }
    }

    impl Seek for DripReader {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }

    #[test]
    fn short_reads_do_not_lose_markers_or_the_trailer() {
        let pdf = b"%PDF-1.4\nbody\n/ID [<aaaa><bbbb>]\nstartxref\n1\n%%EOF\n";
        let metadata = extract_raw_facts(&mut DripReader(std::io::Cursor::new(pdf.to_vec())));
        assert_eq!(metadata.trailer_id_pair_differs, Some(true));
        assert_eq!(metadata.startxref_count, Some(1));
        assert_eq!(metadata.eof_section_count, Some(1));
    }

    #[test]
    fn trailer_id_uses_last_valid_pair() {
        assert_eq!(
            trailer_id_pair_differs(b"/ID [<aa><bb>] junk /ID [<cc><cc>]"),
            Some(false)
        );
        assert_eq!(trailer_id_pair_differs(b"no trailer id"), None);
    }

    #[test]
    fn finds_markers_that_cross_scan_chunks_without_double_counting() {
        let mut pdf = vec![b'x'; SCAN_BUFFER_BYTES - 7];
        pdf.extend_from_slice(b"startxref\n%%EOF\npayload");
        let metadata = extract_raw_facts(&mut std::io::Cursor::new(pdf));
        assert_eq!(metadata.startxref_count, Some(1));
        assert_eq!(metadata.eof_section_count, Some(1));
    }

    #[test]
    fn trailer_id_normalizes_hex_case_whitespace_and_odd_digit() {
        assert_eq!(trailer_id_pair_differs(b"/ID [<AABB> <aabb>]"), Some(false));
        assert_eq!(
            trailer_id_pair_differs(b"/ID [<aa bb> <aabb>]"),
            Some(false)
        );
        assert_eq!(trailer_id_pair_differs(b"/ID [<aab> <aab0>]"), Some(false));
        assert_eq!(trailer_id_pair_differs(b"/ID [<AABB> <aabc>]"), Some(true));
    }

    #[test]
    fn trailer_id_supports_literal_and_mixed_pdf_strings() {
        assert_eq!(
            trailer_id_pair_differs(b"/ID [(abc123)(abc123)]"),
            Some(false)
        );
        assert_eq!(
            trailer_id_pair_differs(b"/ID [(orig\\(1\\)) (mod\\(2\\))]"),
            Some(true)
        );
        assert_eq!(
            trailer_id_pair_differs(b"/ID [(\\101\\102) <4142>]"),
            Some(false)
        );
    }

    #[test]
    fn trailer_id_rejects_unclosed_hex_and_longer_key_names() {
        assert_eq!(
            trailer_id_pair_differs(b"/ID [<aa> <bb] /Other <cc>]"),
            None
        );
        assert_eq!(
            trailer_id_pair_differs(b"/ID [<aa><bb>] /IDFoo [<cc><cc>]"),
            Some(true)
        );
    }
}
