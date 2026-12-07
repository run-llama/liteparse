//! A hand-built TrueType font for this crate's unit tests, so tests that
//! embed a font need no font file.

/// Units per em of [`ttf`] fonts.
pub(crate) const UNITS_PER_EM: u16 = 1000;

/// A TrueType font mapping each of `chars` (in the Basic Multilingual Plane)
/// to its own glyph: a filled box `advance` units wide, from the baseline to
/// 700 units up, inset by 50 units on each side. Advances are
/// `advance(index)` for the char at `index`. Glyph 0 is an empty `.notdef`,
/// and a last glyph is mapped by no char: PDFium leaves a font's last glyph
/// out of the widths and `ToUnicode` map it writes for a CID font.
pub(crate) fn ttf(chars: &[char], advance: impl Fn(usize) -> u16) -> Vec<u8> {
    let mut sorted: Vec<(u16, u16)> = chars
        .iter()
        .enumerate()
        .map(|(i, &c)| (u16::try_from(u32::from(c)).expect("BMP char"), i as u16 + 1))
        .collect();
    sorted.sort_unstable();
    let glyph_count = chars.len() as u16 + 2;
    let advances: Vec<u16> = std::iter::once(500)
        .chain((0..chars.len()).map(&advance))
        .chain([500])
        .collect();

    // glyf and loca: .notdef is empty; each other glyph one rectangle.
    let mut glyf = Vec::new();
    let mut loca = vec![0u32];
    for &width in &advances[1..] {
        let (x_min, x_max) = (50i16, (width as i16 - 50).max(51));
        let (y_min, y_max) = (0i16, 700i16);
        push16(&mut glyf, 1); // numberOfContours
        for v in [x_min, y_min, x_max, y_max] {
            push16(&mut glyf, v as u16);
        }
        push16(&mut glyf, 3); // endPtsOfContours
        push16(&mut glyf, 0); // instructionLength
        glyf.extend_from_slice(&[0x01; 4]); // on curve, 16-bit deltas
        // Points (x_min, y_min), (x_min, y_max), (x_max, y_max), (x_max, y_min).
        for dx in [x_min, 0, x_max - x_min, 0] {
            push16(&mut glyf, dx as u16);
        }
        for dy in [y_min, y_max - y_min, 0, y_min - y_max] {
            push16(&mut glyf, dy as u16);
        }
        loca.push(glyf.len() as u32);
    }

    let mut head = Vec::new();
    push32(&mut head, 0x0001_0000); // version
    push32(&mut head, 0x0001_0000); // fontRevision
    push32(&mut head, 0); // checkSumAdjustment
    push32(&mut head, 0x5F0F_3CF5); // magicNumber
    push16(&mut head, 0x000B); // flags
    push16(&mut head, UNITS_PER_EM);
    head.extend_from_slice(&[0; 16]); // created, modified
    let max_advance = *advances.iter().max().unwrap();
    for v in [0, 0, max_advance as i16, 700] {
        push16(&mut head, v as u16); // xMin, yMin, xMax, yMax
    }
    push16(&mut head, 0); // macStyle
    push16(&mut head, 8); // lowestRecPPEM
    push16(&mut head, 2); // fontDirectionHint
    push16(&mut head, 1); // indexToLocFormat: long
    push16(&mut head, 0); // glyphDataFormat

    let mut hhea = Vec::new();
    push32(&mut hhea, 0x0001_0000);
    for v in [800i16, -200, 0] {
        push16(&mut hhea, v as u16); // ascender, descender, lineGap
    }
    push16(&mut hhea, max_advance); // advanceWidthMax
    for v in [0i16, 0, max_advance as i16, 1, 0, 0, 0, 0, 0, 0, 0] {
        // minLeftSideBearing, minRightSideBearing, xMaxExtent,
        // caretSlopeRise, caretSlopeRun, caretOffset, 4 reserved,
        // metricDataFormat
        push16(&mut hhea, v as u16);
    }
    push16(&mut hhea, glyph_count); // numberOfHMetrics

    let mut maxp = Vec::new();
    push32(&mut maxp, 0x0001_0000);
    push16(&mut maxp, glyph_count);
    for v in [4u16, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        // maxPoints, maxContours, composite limits, maxZones, the rest 0
        push16(&mut maxp, v);
    }

    let mut hmtx = Vec::new();
    for &width in &advances {
        push16(&mut hmtx, width);
        push16(&mut hmtx, 50); // leftSideBearing
    }

    // cmap: one (3, 1) format 4 subtable, a segment per char plus the
    // closing 0xFFFF segment.
    let segments: Vec<(u16, u16)> = sorted
        .iter()
        .map(|&(code, glyph)| (code, glyph.wrapping_sub(code)))
        .chain(std::iter::once((0xFFFF, 1)))
        .collect();
    let seg_x2 = segments.len() as u16 * 2;
    let search_range = 2 * (1u16 << (15 - (segments.len() as u16).leading_zeros()));
    let mut format4 = Vec::new();
    push16(&mut format4, 4);
    push16(&mut format4, 16 + 8 * segments.len() as u16); // length
    push16(&mut format4, 0); // language
    push16(&mut format4, seg_x2);
    push16(&mut format4, search_range);
    push16(&mut format4, search_range.trailing_zeros() as u16 - 1); // entrySelector
    push16(&mut format4, seg_x2 - search_range); // rangeShift
    segments
        .iter()
        .for_each(|&(code, _)| push16(&mut format4, code)); // endCode
    push16(&mut format4, 0); // reservedPad
    segments
        .iter()
        .for_each(|&(code, _)| push16(&mut format4, code)); // startCode
    segments
        .iter()
        .for_each(|&(_, delta)| push16(&mut format4, delta)); // idDelta
    segments.iter().for_each(|_| push16(&mut format4, 0)); // idRangeOffset
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 1] {
        push16(&mut cmap, v); // version, numTables, platformID, encodingID
    }
    push32(&mut cmap, 12);
    cmap.extend_from_slice(&format4);

    // name: family and PostScript name, in UTF-16BE for (3, 1, 0x409).
    let names = [(1u16, "Test"), (2, "Regular"), (4, "Test"), (6, "TestFont")];
    let mut name = Vec::new();
    push16(&mut name, 0);
    push16(&mut name, names.len() as u16);
    push16(&mut name, 6 + 12 * names.len() as u16);
    let mut strings = Vec::new();
    for (id, text) in names {
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for v in [3u16, 1, 0x409, id, utf16.len() as u16, strings.len() as u16] {
            push16(&mut name, v);
        }
        strings.extend_from_slice(&utf16);
    }
    name.extend_from_slice(&strings);

    let mut post = Vec::new();
    push32(&mut post, 0x0003_0000);
    post.extend_from_slice(&[0; 28]);

    let mut loca_bytes = Vec::new();
    loca.iter()
        .for_each(|&offset| push32(&mut loca_bytes, offset));

    sfnt(&mut [
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca_bytes),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ])
}

/// An sfnt file holding `tables`, which must be sorted by tag.
fn sfnt(tables: &mut [([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let count = tables.len() as u16;
    let search_range = 16 * (1u16 << (15 - count.leading_zeros()));
    let mut out = Vec::new();
    push32(&mut out, 0x0001_0000);
    push16(&mut out, count);
    push16(&mut out, search_range);
    push16(&mut out, (search_range / 16).trailing_zeros() as u16);
    push16(&mut out, count * 16 - search_range);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in tables.iter_mut() {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let checksum = data
            .chunks(4)
            .map(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]]))
            .fold(0u32, u32::wrapping_add);
        out.extend_from_slice(tag);
        push32(&mut out, checksum);
        push32(&mut out, offset as u32);
        push32(&mut out, data.len() as u32);
        offset += data.len();
    }
    for (_, data) in tables.iter() {
        out.extend_from_slice(data);
    }
    out
}

fn push16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn push32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
