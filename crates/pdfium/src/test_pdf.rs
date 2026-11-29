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

/// A stream object with the dictionary entries `dict` and the data `data`.
pub(crate) fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Whether `text` appears anywhere in the file `pdf`: outside its streams
/// as stored, or in any stream once inflated, written literally or as a
/// hex string (PDFium writes the text it regenerates as hex). For checking
/// that text a test removed is gone from a saved file, not only from what
/// PDFium extracts. Compressed bytes are never searched, where a short
/// needle could turn up by chance.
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
    haystacks.iter().any(|haystack| {
        needles.iter().any(|needle| {
            haystack
                .windows(needle.len())
                .any(|w| w == needle.as_slice())
        })
    })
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
