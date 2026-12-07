//! Hand-built PDFs for this crate's unit tests.

/// A file holding `objects`, numbered from 1 in order (object 1 is the
/// catalog), with a cross-reference table and a trailer whose `/Root` is
/// object 1.
pub(crate) fn pdf<O: AsRef<[u8]>>(objects: &[O]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object.as_ref());
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// A one-page file: a 200 × 100 point page drawing `content`.
pub(crate) fn page_pdf(content: &[u8]) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_vec(),
        stream("", content),
    ])
}

/// A stream object with the dictionary entries `dict` and the data `data`.
pub(crate) fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Whether `text` appears in `pdf`, literally or as hex, in the file or any
/// inflated stream, including split across the strings of a `TJ` array.
pub(crate) fn mentions(pdf: &[u8], text: &str) -> bool {
    let hex: String = text.bytes().map(|b| format!("{b:02X}")).collect();
    let needles = [
        text.as_bytes().to_vec(),
        hex.clone().into_bytes(),
        hex.to_lowercase().into_bytes(),
    ];
    let mut outside_streams = pdf.to_vec();
    let mut haystacks = Vec::new();
    for range in stream_ranges(pdf) {
        haystacks.push(inflate(&pdf[range.clone()]));
        outside_streams[range].fill(b' ');
    }
    haystacks.push(outside_streams);
    let joined: Vec<Vec<u8>> = haystacks.iter().map(|h| join_tj_strings(h)).collect();
    haystacks.extend(joined);
    haystacks.iter().any(|haystack| {
        needles.iter().any(|needle| {
            haystack
                .windows(needle.len())
                .any(|w| w == needle.as_slice())
        })
    })
}

/// The contents of the strings in each `[...]` array of `data`, joined, so
/// `[(He) -20 (llo)]` gives `Hello` and `[<48> 5 <65>]` gives `4865`.
fn join_tj_strings(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'[' => depth += 1,
            b']' if depth > 0 => {
                depth -= 1;
                out.push(b' ');
            }
            b'(' if depth > 0 => {
                let mut nesting = 1;
                i += 1;
                while i < data.len() {
                    match data[i] {
                        // Keep escapes as written, so `\(` cannot close.
                        b'\\' if i + 1 < data.len() => {
                            out.extend_from_slice(&data[i..i + 2]);
                            i += 2;
                            continue;
                        }
                        b'(' => nesting += 1,
                        b')' => nesting -= 1,
                        _ => {}
                    }
                    if nesting == 0 {
                        break;
                    }
                    out.push(data[i]);
                    i += 1;
                }
            }
            b'<' if depth > 0 => {
                i += 1;
                while i < data.len() && data[i] != b'>' {
                    if !data[i].is_ascii_whitespace() {
                        out.push(data[i]);
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// `data` inflated, or as it is when it does not inflate.
fn inflate(data: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut inflated = Vec::new();
    match flate2::read::ZlibDecoder::new(data).read_to_end(&mut inflated) {
        Ok(_) => inflated,
        Err(_) => data.to_vec(),
    }
}

/// Where the data of each stream in `pdf` lies.
fn stream_ranges(pdf: &[u8]) -> Vec<std::ops::Range<usize>> {
    let find = |from: usize, needle: &[u8]| {
        pdf[from..]
            .windows(needle.len())
            .position(|w| w == needle)
            .map(|at| from + at)
    };
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(keyword) = find(from, b"stream") {
        let mut start = keyword + b"stream".len();
        from = start;
        if pdf[..keyword].ends_with(b"end") {
            continue;
        }
        if pdf[start..].starts_with(b"\r\n") {
            start += 2;
        } else if pdf[start..].starts_with(b"\n") {
            start += 1;
        } else {
            continue;
        }
        let Some(end) = find(start, b"endstream") else {
            break;
        };
        ranges.push(start..end);
        from = end + b"endstream".len();
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_finds_words_split_across_tj_strings() {
        let page = |content: &[u8]| pdf(&[stream("", content)]);
        assert!(mentions(&page(b"[(He) -20 (llo)] TJ"), "Hello"));
        assert!(mentions(&page(b"[<48> .0001 <656C> 3 <6C6F>] TJ"), "Hello"));
        assert!(mentions(&page(b"[(a\\)b) 5 (c)] TJ"), "a\\)bc"));
        assert!(!mentions(&page(b"[(Hel) -20 (p)] TJ (lo) Tj"), "Hello"));
    }
}
