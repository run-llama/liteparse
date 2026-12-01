//! Removing characters from text objects, leaving the other glyphs in place.
//!
//! Each object is rewritten in place, so it keeps its font, colours, clip,
//! graphics state and marked content. Glyphs come from the object itself
//! (`FPDFTextObj_GetGlyphs`), not the text page, which merges spaces, drops
//! overstrikes and hides duplicate objects.

use std::collections::{HashMap, HashSet};

use crate::error::PdfiumError;
use crate::ffi_fn;
use crate::page::Page;
use crate::text_page::TextPage;
use crate::types::Matrix;

/// A glyph: its code and origin in the object's text space.
struct Glyph {
    code: u32,
    x: f64,
    y: f64,
    remove: bool,
}

/// One text object to rewrite.
struct Rewrite {
    handle: pdfium_sys::FPDF_PAGEOBJECT,
    index: usize,
    matrix: Matrix,
    glyphs: Vec<Glyph>,
}

type GlyphFns = (
    unsafe extern "C" fn(pdfium_sys::FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    unsafe extern "C" fn(
        pdfium_sys::FPDF_PAGEOBJECT,
        std::os::raw::c_int,
        std::os::raw::c_int,
        *mut pdfium_sys::FPDF_GLYPH_LP,
    ) -> std::os::raw::c_int,
);

impl<'doc, 'lib: 'doc> Page<'doc, 'lib> {
    /// Removes the characters at `chars` and returns how many glyphs went.
    /// Other glyphs stay put; emptied objects are removed. Generated
    /// characters are skipped. Removing any character of a ligature removes
    /// the glyph, and glyphs the text page hides under a removed one (an
    /// overstrike, or a fake-bold or shadow copy of its object) go with it.
    ///
    /// `chars` are indices into [`Page::text`] of this page as it is now;
    /// any edit to the page invalidates them.
    ///
    /// Fails, changing nothing, for an index out of range, a character in a
    /// form (inline it first), vertical text, `/ActualText`, or a character
    /// that matches none of its object's glyphs. `/ActualText` properties
    /// are kept, not edited. Every check runs before the first change, so
    /// only a failing PDFium call can leave the page part-edited.
    pub fn remove_chars(&mut self, chars: &[i32]) -> Result<usize, PdfiumError> {
        let (
            Some(set_codes),
            Some(set_positions),
            Some(set_matrix),
            Some(count_glyphs),
            Some(get_glyphs),
            Some(_),
            Some(_),
        ) = (
            ffi_fn!(FPDFText_SetCharcodes),
            ffi_fn!(FPDFText_SetPositions),
            ffi_fn!(FPDFPageObj_SetMatrix),
            ffi_fn!(FPDFTextObj_CountGlyphs),
            ffi_fn!(FPDFTextObj_GetGlyphs),
            // For `remove_object`.
            ffi_fn!(FPDFPage_RemoveObject),
            ffi_fn!(FPDFPageObj_Destroy),
        )
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let rewrites = self.plan_char_removal(chars, (count_glyphs, get_glyphs))?;
        let mut removed = 0;
        let mut emptied = Vec::new();
        for rewrite in &rewrites {
            let kept: Vec<&Glyph> = rewrite.glyphs.iter().filter(|g| !g.remove).collect();
            removed += rewrite.glyphs.len() - kept.len();
            if kept.len() == rewrite.glyphs.len() {
                continue;
            }
            let Some(first) = kept.first() else {
                emptied.push(rewrite.index);
                continue;
            };
            let codes: Vec<u32> = kept.iter().map(|g| g.code).collect();
            let positions: Vec<f32> = kept[1..].iter().map(|g| (g.x - first.x) as f32).collect();
            // Move the origin to the first kept glyph.
            let m = rewrite.matrix;
            let (x, y) = (first.x as f32, first.y as f32);
            let matrix = pdfium_sys::FS_MATRIX {
                a: m.a,
                b: m.b,
                c: m.c,
                d: m.d,
                e: m.a * x + m.c * y + m.e,
                f: m.b * x + m.d * y + m.f,
            };
            // SAFETY: `handle` is on this page; `&mut self` excludes other
            // handles; the slices outlive the calls.
            let ok = unsafe {
                set_codes(rewrite.handle, codes.as_ptr(), codes.len()) != 0
                    && (positions.is_empty()
                        || set_positions(rewrite.handle, positions.as_ptr(), positions.len()) != 0)
                    && set_matrix(rewrite.handle, &matrix) != 0
            };
            if !ok {
                return Err(PdfiumError::OperationFailed);
            }
        }
        emptied.sort_unstable_by(|a, b| b.cmp(a));
        for index in emptied {
            self.remove_object(index)?;
        }
        Ok(removed)
    }

    /// Reads and checks every object to rewrite, before anything changes.
    fn plan_char_removal(
        &self,
        chars: &[i32],
        glyph_fns: GlyphFns,
    ) -> Result<Vec<Rewrite>, PdfiumError> {
        let top_level: HashMap<pdfium_sys::FPDF_PAGEOBJECT, usize> = (0..self.object_count())
            .filter_map(|index| Some((self.object(index)?.handle(), index)))
            .collect();
        let text = self.text()?;
        let infos = char_infos(&text).ok_or(PdfiumError::OperationFailed)?;
        if chars
            .iter()
            .any(|&index| usize::try_from(index).map_or(true, |i| i >= infos.len()))
        {
            return Err(PdfiumError::OperationFailed);
        }
        let doomed: HashSet<usize> = chars
            .iter()
            .map(|&index| index as usize)
            .filter(|&index| infos[index].char_type != CHAR_GENERATED)
            .collect();

        let mut rewrites: HashMap<pdfium_sys::FPDF_PAGEOBJECT, Rewrite> = HashMap::new();
        for &index in &doomed {
            let handle = infos[index].text_object;
            if handle.is_null() || rewrites.contains_key(&handle) {
                continue;
            }
            let object = *top_level.get(&handle).ok_or(PdfiumError::OperationFailed)?;
            rewrites.insert(handle, self.read_rewrite(object, glyph_fns)?);
        }

        // Match each character of a rewritten object to the glyph with its
        // code nearest its origin. Glyphs no character matches are ones the
        // text page dropped (repeated spaces, overstrikes).
        let mut matched: HashMap<pdfium_sys::FPDF_PAGEOBJECT, Vec<bool>> = rewrites
            .iter()
            .map(|(&handle, r)| (handle, vec![false; r.glyphs.len()]))
            .collect();
        let mut font_size: HashMap<pdfium_sys::FPDF_PAGEOBJECT, f64> = HashMap::new();
        for (index, info) in infos.iter().enumerate() {
            let Some(rewrite) = rewrites.get_mut(&info.text_object) else {
                continue;
            };
            match info.char_type {
                CHAR_GENERATED => continue,
                CHAR_NORMAL | CHAR_NOT_UNICODE | CHAR_HYPHEN | CHAR_PIECE => {}
                // `/ActualText` or unknown: not the object's glyphs.
                _ => return Err(PdfiumError::OperationFailed),
            }
            let origin = text
                .char_at(index as i32)
                .and_then(|ch| ch.origin())
                .ok_or(PdfiumError::OperationFailed)?;
            let (x, y) = to_text_space(&rewrite.matrix, origin);
            let glyph = rewrite
                .glyphs
                .iter()
                .enumerate()
                .filter(|(_, g)| g.code == info.char_code)
                .map(|(i, g)| (i, (g.x - x).abs() + (g.y - y).abs()))
                .filter(|&(_, distance)| distance <= MATCH_SLACK)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
                .ok_or(PdfiumError::OperationFailed)?;
            matched.get_mut(&info.text_object).expect("rewritten")[glyph] = true;
            rewrite.glyphs[glyph].remove |= doomed.contains(&index);
            let size = font_size.entry(info.text_object).or_default();
            *size = size.max(f64::from(info.font_size));
        }

        for (handle, rewrite) in rewrites.iter_mut() {
            // An unmatched glyph goes with the removed glyph it overstrikes.
            let window = OVERSTRIKE * font_size.get(handle).copied().unwrap_or(0.0);
            let matched = &matched[handle];
            let gone: Vec<(u32, f64)> = rewrite
                .glyphs
                .iter()
                .filter(|g| g.remove)
                .map(|g| (g.code, g.x))
                .collect();
            for (glyph, _) in matched.iter().enumerate().filter(|(_, m)| !**m) {
                let g = &mut rewrite.glyphs[glyph];
                g.remove |= gone
                    .iter()
                    .any(|&(code, x)| code == g.code && (x - g.x).abs() <= window);
            }
        }

        // Copies the text page hid: top-level text objects with no
        // characters that repeat a rewritten object's glyphs close by.
        let shown: HashSet<pdfium_sys::FPDF_PAGEOBJECT> =
            infos.iter().map(|info| info.text_object).collect();
        let mut copies = Vec::new();
        for (&handle, &index) in &top_level {
            if rewrites.contains_key(&handle) || shown.contains(&handle) {
                continue;
            }
            let object = self.object(index).ok_or(PdfiumError::OperationFailed)?;
            if object.kind() != crate::PageObjectKind::Text {
                continue;
            }
            let Ok(candidate) = self.read_rewrite(index, glyph_fns) else {
                continue;
            };
            let original = rewrites
                .iter()
                .find(|(h, r)| is_copy(r, &candidate, font_size.get(*h).copied().unwrap_or(0.0)));
            if let Some((_, original)) = original {
                let mut copy = candidate;
                for (glyph, source) in copy.glyphs.iter_mut().zip(&original.glyphs) {
                    glyph.remove = source.remove;
                }
                copies.push(copy);
            }
        }
        drop(text);

        let rewrites: Vec<Rewrite> = rewrites.into_values().chain(copies).collect();
        Ok(rewrites)
    }

    /// Object `index`'s glyphs, refusing it unless it is horizontal text
    /// with an invertible matrix.
    fn read_rewrite(&self, index: usize, (count, get): GlyphFns) -> Result<Rewrite, PdfiumError> {
        let object = self.object(index).ok_or(PdfiumError::OperationFailed)?;
        let handle = object.handle();
        let matrix = object
            .matrix()
            .filter(|m| m.a * m.d - m.b * m.c != 0.0)
            .ok_or(PdfiumError::OperationFailed)?;
        // SAFETY: `handle` is on this page and outlives the calls.
        let total =
            usize::try_from(unsafe { count(handle) }).map_err(|_| PdfiumError::OperationFailed)?;
        let mut raw = vec![pdfium_sys::FPDF_GLYPH_LP::default(); total];
        if total > 0 {
            // SAFETY: `raw` holds `total` records.
            let written = unsafe { get(handle, 0, total as i32, raw.as_mut_ptr()) };
            if usize::try_from(written).ok() != Some(total) {
                return Err(PdfiumError::OperationFailed);
            }
        }
        // `FPDFText_SetPositions` only moves glyphs along the baseline.
        if raw.iter().any(|g| f64::from(g.y).abs() > BASELINE_SLACK) {
            return Err(PdfiumError::OperationFailed);
        }
        let glyphs = raw
            .iter()
            .map(|g| {
                // Round-trip through page space as PDFium does (in `f32`), so
                // rewritten glyphs land on exactly the pixels they did.
                let m = matrix;
                let page = (
                    f64::from(m.a * g.x + m.c * g.y + m.e),
                    f64::from(m.b * g.x + m.d * g.y + m.f),
                );
                let (x, y) = to_text_space(&matrix, page);
                Glyph {
                    code: g.char_code,
                    x,
                    y,
                    remove: false,
                }
            })
            .collect();
        Ok(Rewrite {
            handle,
            index,
            matrix,
            glyphs,
        })
    }
}

/// `FPDF_CHARINFO_LP::char_type` values (`fpdf_text.h`).
const CHAR_NORMAL: i32 = 0;
const CHAR_GENERATED: i32 = 1;
const CHAR_NOT_UNICODE: i32 = 2;
const CHAR_HYPHEN: i32 = 3;
const CHAR_PIECE: i32 = 4;

/// How far, in text space, a character's origin may lie from its glyph's.
const MATCH_SLACK: f64 = 0.05;
/// Largest offset from the baseline that still counts as on it.
const BASELINE_SLACK: f64 = 0.01;
/// How close, in font sizes, an unmatched glyph must be to a removed glyph
/// with the same code to be its overstrike.
const OVERSTRIKE: f64 = 0.25;

/// Whether `copy` repeats `original`: the same glyphs at the same relative
/// positions, the same scale and rotation, and an origin less than a font
/// size away.
fn is_copy(original: &Rewrite, copy: &Rewrite, font_size: f64) -> bool {
    const EPSILON: f64 = 1e-3;
    let (m, n) = (original.matrix, copy.matrix);
    let linear_equal = [(m.a, n.a), (m.b, n.b), (m.c, n.c), (m.d, n.d)]
        .iter()
        .all(|&(p, q)| f64::from(p - q).abs() <= EPSILON);
    let offset = f64::from(n.e - m.e).hypot(f64::from(n.f - m.f));
    linear_equal
        && offset <= font_size
        && original.glyphs.len() == copy.glyphs.len()
        && original.glyphs.iter().zip(&copy.glyphs).all(|(a, b)| {
            a.code == b.code && (a.x - b.x).abs() <= EPSILON && (a.y - b.y).abs() <= EPSILON
        })
}

/// One record per character; `None` without `FPDFText_GetCharInfoBatch`.
fn char_infos(text: &TextPage<'_, '_>) -> Option<Vec<pdfium_sys::FPDF_CHARINFO_LP>> {
    let count = usize::try_from(text.char_count()).ok()?;
    let mut infos = vec![pdfium_sys::FPDF_CHARINFO_LP::default(); count];
    let mut start = 0;
    while start < count {
        let written = text.char_infos_batch(start as i32, &mut infos[start..])?;
        if written == 0 {
            return None;
        }
        start += written;
    }
    Some(infos)
}

/// `point` mapped through the inverse of `m`, which must be invertible.
fn to_text_space(m: &Matrix, (x, y): (f64, f64)) -> (f64, f64) {
    let [a, b, c, d, e, f] = [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::from);
    let det = a * d - b * c;
    let (x, y) = (x - e, y - f);
    ((d * x - c * y) / det, (a * y - b * x) / det)
}

#[cfg(test)]
mod tests {
    use crate::ffi_fn;
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::types::RectF;
    use crate::{Document, Library, Page, SaveMode};

    /// The char codes object `index` draws, read from the object itself.
    fn glyph_codes(page: &Page<'_, '_>, index: usize) -> Vec<u32> {
        let count = ffi_fn!(FPDFTextObj_CountGlyphs).unwrap();
        let get = ffi_fn!(FPDFTextObj_GetGlyphs).unwrap();
        let handle = page.object(index).unwrap().handle();
        // SAFETY: `handle` is on `page`; `glyphs` holds `n` records.
        let n = unsafe { count(handle) };
        let mut glyphs = vec![pdfium_sys::FPDF_GLYPH_LP::default(); n as usize];
        assert_eq!(unsafe { get(handle, 0, n, glyphs.as_mut_ptr()) }, n);
        glyphs.iter().map(|g| g.char_code).collect()
    }

    /// `pdf` saved and reloaded: the codes of its first page's objects.
    fn saved_codes(library: &Library, document: &Document<'_>) -> Vec<Vec<u32>> {
        let saved = saved(document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        (0..page.object_count())
            .map(|i| glyph_codes(&page, i))
            .collect()
    }

    fn codes(text: &[u8]) -> Vec<u32> {
        text.iter().map(|&b| u32::from(b)).collect()
    }

    /// A ToUnicode CMap mapping each one-byte code to a UTF-16 hex value.
    fn to_unicode(pairs: &[(u8, &str)]) -> Vec<u8> {
        let chars: String = pairs
            .iter()
            .map(|(code, unicode)| format!("<{code:02X}> <{unicode}> "))
            .collect();
        format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
             /CMapName /Test def 1 begincodespacerange <00> <FF> endcodespacerange \
             {} beginbfchar {chars}endbfchar \
             endcmap CMapName currentdict /CMap defineresource pop end end",
            pairs.len()
        )
        .into_bytes()
    }

    /// A 200 × 100 page drawing `content` in Helvetica (`/F1`).
    fn text_pdf(content: &[u8], to_unicode: Option<&[u8]>) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream("", content),
        ];
        match to_unicode {
            Some(cmap) => {
                objects.push(
                    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>"
                        .to_vec(),
                );
                objects.push(stream("", cmap));
            }
            None => {
                objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec())
            }
        }
        pdf(&objects)
    }

    /// The page at 144 dpi: BGRA rows of `stride` bytes.
    struct Render {
        pixels: Vec<u8>,
        width: usize,
        height: usize,
        stride: usize,
    }

    const DPI_SCALE: f32 = 2.0;

    fn render(page: &Page<'_, '_>) -> Render {
        let bitmap = page.render(72.0 * DPI_SCALE).unwrap();
        Render {
            pixels: bitmap.buffer().to_vec(),
            width: bitmap.width() as usize,
            height: bitmap.height() as usize,
            stride: bitmap.stride() as usize,
        }
    }

    /// `boxes` in page space, as pixel rectangles grown by `margin` pixels.
    fn pixel_boxes(boxes: &[RectF], margin: f32, page_height: f32) -> Vec<[f32; 4]> {
        boxes
            .iter()
            .map(|b| {
                [
                    b.left * DPI_SCALE - margin,
                    (page_height - b.top) * DPI_SCALE - margin,
                    b.right * DPI_SCALE + margin,
                    (page_height - b.bottom) * DPI_SCALE + margin,
                ]
            })
            .collect()
    }

    /// Pixels in removed glyphs' boxes are blank and all others unchanged;
    /// overlaps with kept glyphs' boxes are not checked.
    fn assert_only_removed_glyphs_vanish(
        before: &Render,
        after: &Render,
        removed: &[RectF],
        kept: &[RectF],
        what: &str,
    ) {
        // Anti-aliasing reaches half a pixel past a box.
        const MARGIN: f32 = 0.5;
        let removed = pixel_boxes(removed, MARGIN, 100.0);
        let kept = pixel_boxes(kept, MARGIN, 100.0);
        let inside = |boxes: &[[f32; 4]], x: usize, y: usize| {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            boxes
                .iter()
                .any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3])
        };
        let (mut inked, mut changed) = (0, 0);
        for y in 0..before.height {
            for x in 0..before.width {
                let at = y * before.stride + x * 4;
                let (was, now) = (&before.pixels[at..at + 4], &after.pixels[at..at + 4]);
                match (inside(&removed, x, y), inside(&kept, x, y)) {
                    (true, true) => {}
                    (true, false) => {
                        assert!(
                            now[..3] == [255, 255, 255],
                            "{what}: ink left at ({x}, {y})"
                        );
                        inked += usize::from(was[..3] != [255, 255, 255]);
                    }
                    (false, _) => changed += usize::from(was != now),
                }
            }
        }
        assert_eq!(
            changed, 0,
            "{what}: pixels changed away from the removed glyphs"
        );
        assert!(
            removed.is_empty() || inked > 0,
            "{what}: no ink was checked"
        );
    }

    fn saved(document: &Document<'_>) -> Vec<u8> {
        document.save_to_bytes(SaveMode::Full, None).unwrap()
    }

    fn page_text(page: &Page<'_, '_>) -> String {
        let text = page.text().unwrap();
        text.get_text(0, text.char_count())
    }

    /// `word`'s char indices, and the boxes of removed and kept characters.
    fn locate(page: &Page<'_, '_>, word: &str) -> (Vec<i32>, Vec<RectF>, Vec<RectF>) {
        let text = page.text().unwrap();
        let all = text.get_text(0, text.char_count());
        let start = all
            .find(word)
            .unwrap_or_else(|| panic!("{word:?} in {all:?}"));
        let range = start as i32..(start + word.chars().count()) as i32;
        let (mut removed, mut kept) = (Vec::new(), Vec::new());
        for index in 0..text.char_count() {
            let ch = text.char_at(index).unwrap();
            if ch.is_generated() {
                continue;
            }
            let b = ch.loose_char_box().unwrap();
            if range.contains(&index) {
                removed.push(b);
            } else {
                kept.push(b);
            }
        }
        (range.collect(), removed, kept)
    }

    #[test]
    fn removed_characters_vanish_and_the_rest_stay_in_place() {
        // (name, content, word removed, text that must remain)
        let cases: [(&str, &[u8], &str, &[&str]); 11] = [
            (
                "the last word",
                b"BT /F1 12 Tf 10 50 Td (Hello world) Tj ET",
                "world",
                &["Hello"],
            ),
            (
                "the first word",
                b"BT /F1 12 Tf 10 50 Td (Hello world) Tj ET",
                "Hello",
                &["world"],
            ),
            (
                "the middle",
                b"BT /F1 12 Tf 10 50 Td (Hello world) Tj ET",
                "lo wo",
                &["Hel", "rld"],
            ),
            (
                "kerned",
                b"BT /F1 12 Tf 10 50 Td [(He) -500 (llo) 300 (wo) -1200 (rld)] TJ ET",
                "llo",
                &["He", "wo", "rld"],
            ),
            (
                "scaled horizontally",
                b"BT /F1 12 Tf 150 Tz 10 50 Td (Hello world) Tj ET",
                "lo w",
                &["Hel", "orld"],
            ),
            (
                "raised",
                b"BT /F1 12 Tf 4 Ts 10 50 Td (Hello world) Tj ET",
                "ello",
                &["H", "world"],
            ),
            (
                // Saved without `Tc`/`Tw`, kept glyphs would move.
                "with character and word spacing",
                b"BT /F1 12 Tf 2 Tc 5 Tw 10 50 Td (Hello world) Tj ET",
                "lo w",
                &["Hel", "orld"],
            ),
            (
                "rotated",
                b"BT /F1 12 Tf 0 1 -1 0 100 10 Tm (Hello world) Tj ET",
                "o w",
                &["Hell", "orld"],
            ),
            (
                "under a scaled text matrix",
                b"BT /F1 6 Tf 2 0 0 3 10 20 Tm [(Abc) -300 (xyz)] TJ ET",
                "xyz",
                &["Abc"],
            ),
            (
                "across two objects",
                b"BT /F1 12 Tf 10 50 Td (Hello) Tj ET BT /F1 12 Tf 60 50 Td (world) Tj ET",
                "llo",
                &["He", "world"],
            ),
            (
                "a whole object",
                b"BT /F1 12 Tf 10 50 Td (Hello) Tj ET BT /F1 12 Tf 60 50 Td (world) Tj ET",
                "world",
                &["Hello"],
            ),
        ];
        let library = Library::init();
        for (name, content, word, still_there) in cases {
            let bytes = text_pdf(content, None);
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let objects = page.object_count();
            let before = render(&page);
            let (chars, removed, kept) = locate(&page, word);

            let count = page.remove_chars(&chars).unwrap();
            assert_eq!(count, word.chars().count(), "{name}");
            assert_only_removed_glyphs_vanish(&before, &render(&page), &removed, &kept, name);
            page.generate_content().unwrap();
            drop(page);

            let saved = saved(&document);
            let edited = library.load_document_from_bytes(&saved, None).unwrap();
            let page = edited.page(0).unwrap();
            let after = render(&page);
            assert_only_removed_glyphs_vanish(&before, &after, &removed, &kept, name);
            let text = page_text(&page);
            assert!(
                still_there.iter().all(|kept| text.contains(kept)) && !text.contains(word.trim()),
                "{name}: {text:?}"
            );
            // Words must not occur elsewhere in the file (e.g. "lo" in
            // `/Catalog`), or this proves nothing.
            assert!(!mentions(&saved, word.trim()), "{name}: in the saved file");
            let emptied = usize::from(name == "a whole object");
            assert_eq!(page.object_count(), objects - emptied, "{name}");
        }
    }

    #[test]
    fn removing_part_of_a_ligature_removes_the_glyph() {
        // Code `A` draws one glyph that reads as "fi".
        let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
            /CMapName /Test def 1 begincodespacerange <00> <FF> endcodespacerange \
            3 beginbfchar <41> <00660069> <78> <0078> <79> <0079> endbfchar \
            endcmap CMapName currentdict /CMap defineresource pop end end";
        let bytes = text_pdf(b"BT /F1 12 Tf 10 50 Td (xAy) Tj ET", Some(cmap));
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(page_text(&page), "xfiy");

        // Index 2 is the "i" of "fi".
        assert_eq!(page.remove_chars(&[2]).unwrap(), 1);
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        // The gap reads as a space.
        assert_eq!(page_text(&edited.page(0).unwrap()), "x y");
    }

    #[test]
    fn repeated_spaces_are_kept() {
        let library = Library::init();
        // The text page shows one space; both are glyphs.
        let bytes = text_pdf(b"BT /F1 12 Tf 10 50 Td (Hello  world) Tj ET", None);
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(page_text(&page), "Hello world");
        assert_eq!(page.remove_chars(&[0]).unwrap(), 1);
        page.generate_content().unwrap();
        drop(page);
        assert_eq!(saved_codes(&library, &document), [codes(b"ello  world")]);
    }

    #[test]
    fn an_overstrike_goes_with_the_glyph_shown() {
        let library = Library::init();
        // The text page drops the second "H", 0.5pt after the first: it
        // goes with the first.
        let bytes = text_pdf(b"BT /F1 12 Tf 10 50 Td [(H) 680 (Hi)] TJ ET", None);
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(page_text(&page), "Hi");
        assert_eq!(page.remove_chars(&[0]).unwrap(), 2);
        page.generate_content().unwrap();
        drop(page);
        assert_eq!(saved_codes(&library, &document), [codes(b"i")]);
    }

    #[test]
    fn hidden_copies_of_a_rewritten_object_lose_the_same_glyphs() {
        // Fake bold: the text page shows the first copy and hides the second.
        let shift = 0.3;
        let content = format!(
            "BT /F1 12 Tf 10 50 Td (Hello world) Tj ET BT /F1 12 Tf {} 50 Td (Hello world) Tj ET",
            10.0 + shift
        );
        let bytes = text_pdf(content.as_bytes(), None);
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(page_text(&page), "Hello world");
        let before = render(&page);
        let (chars, removed, kept) = locate(&page, "world");
        let with_copy = |boxes: Vec<RectF>| -> Vec<RectF> {
            let copies: Vec<RectF> = boxes
                .iter()
                .map(|b| RectF {
                    left: b.left + shift,
                    right: b.right + shift,
                    ..*b
                })
                .collect();
            boxes.into_iter().chain(copies).collect()
        };
        let (removed, kept) = (with_copy(removed), with_copy(kept));

        assert_eq!(page.remove_chars(&chars).unwrap(), 10);
        assert_only_removed_glyphs_vanish(&before, &render(&page), &removed, &kept, "fake bold");
        page.generate_content().unwrap();
        drop(page);
        let saved = saved(&document);
        assert!(!mentions(&saved, "world"));
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_only_removed_glyphs_vanish(&before, &render(&page), &removed, &kept, "fake bold");
        assert_eq!(glyph_codes(&page, 0), codes(b"Hello "));
        assert_eq!(glyph_codes(&page, 1), codes(b"Hello "));
    }

    #[test]
    fn a_ligature_survives_removing_its_neighbour() {
        let library = Library::init();
        // Code `A` draws one glyph that reads as U+FB01; the text page marks
        // both its characters as pieces.
        let cmap = to_unicode(&[(b'A', "FB01"), (b'x', "0078"), (b'y', "0079")]);
        let bytes = text_pdf(b"BT /F1 12 Tf 10 50 Td (xAy) Tj ET", Some(&cmap));
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(page_text(&page), "xfiy");
        assert_eq!(page.remove_chars(&[0]).unwrap(), 1);
        page.generate_content().unwrap();
        drop(page);
        assert_eq!(saved_codes(&library, &document), [codes(b"Ay")]);
    }

    #[test]
    fn right_to_left_characters_map_to_their_glyphs() {
        let library = Library::init();
        // Hebrew: the text page reverses each word and marks every
        // character a piece.
        let cmap = to_unicode(&[
            (b'a', "05D0"),
            (b'b', "05D1"),
            (b'c', "05D2"),
            (b' ', "0020"),
        ]);
        let bytes = text_pdf(b"BT /F1 12 Tf 10 50 Td (abc cab) Tj ET", Some(&cmap));
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(
            page_text(&page),
            "\u{5d1}\u{5d0}\u{5d2} \u{5d2}\u{5d1}\u{5d0}"
        );
        let before = render(&page);
        // The first word read is the last one drawn.
        let (chars, removed, kept) = locate(&page, "\u{5d1}\u{5d0}\u{5d2}");
        assert_eq!(page.remove_chars(&chars).unwrap(), 3);
        assert_only_removed_glyphs_vanish(&before, &render(&page), &removed, &kept, "Hebrew");
        page.generate_content().unwrap();
        drop(page);
        assert_eq!(saved_codes(&library, &document), [codes(b"abc ")]);
    }

    #[test]
    fn removing_only_generated_characters_changes_nothing() {
        // The wide gap reads as a generated space inside the object. The
        // text page drops the second "H", drawn 0.5pt after the first, so
        // rewriting the object from it would lose that glyph.
        let bytes = text_pdf(
            b"BT /F1 12 Tf 10 50 Td [(H) 680 (Hi) -3000 (end)] TJ ET",
            None,
        );
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let before = render(&page);
        let text = page.text().unwrap();
        let generated: Vec<i32> = (0..text.char_count())
            .filter(|&i| text.char_at(i).unwrap().is_generated())
            .collect();
        drop(text);
        assert_eq!(generated.len(), 1);

        assert_eq!(page.remove_chars(&generated).unwrap(), 0);
        assert!(render(&page).pixels == before.pixels);
    }

    #[test]
    fn text_that_cannot_be_rewritten_is_refused_and_unchanged() {
        let vertical_font: &[u8] = b"<< /Type /Font /Subtype /Type0 /BaseFont /V \
            /Encoding /Identity-V /DescendantFonts [<< /Type /Font /Subtype /CIDFontType2 \
            /BaseFont /V /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) \
            /Supplement 0 >> /FontDescriptor << /Type /FontDescriptor /FontName /V \
            /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 \
            /Descent -200 /CapHeight 700 /StemV 80 >> >>] >>";
        let vertical = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream("", b"BT /F1 12 Tf 100 90 Td <00410042> Tj ET"),
            vertical_font.to_vec(),
        ]);
        let cases = [
            // The text page reads "XYZ", not the drawn glyphs.
            (
                "/ActualText",
                text_pdf(
                    b"/Span << /ActualText (XYZ) >> BDC BT /F1 12 Tf 10 50 Td (abc) Tj ET EMC",
                    None,
                ),
                "XYZ",
            ),
            // Glyphs stacked down the page share no baseline.
            ("vertical text", vertical, "AB"),
        ];
        let library = Library::init();
        for (name, bytes, expected) in cases {
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let before = render(&page);
            assert_eq!(page_text(&page), expected, "{name}");
            assert!(page.remove_chars(&[0]).is_err(), "{name}");
            assert_eq!(page_text(&page), expected, "{name}");
            assert!(render(&page).pixels == before.pixels, "{name}");
        }
    }

    #[test]
    fn edits_that_cannot_be_made_are_refused_and_change_nothing() {
        let library = Library::init();
        let form_page = {
            let objects: Vec<Vec<u8>> = vec![
                b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /XObject << /Fx 6 0 R >> >> >>".to_vec(),
                stream("", b"BT /F1 12 Tf 10 50 Td (Hello) Tj ET /Fx Do"),
                b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
                stream(
                    "/Type /XObject /Subtype /Form /BBox [0 0 200 100] /Resources << /Font << /F1 5 0 R >> >>",
                    b"BT /F1 12 Tf 10 20 Td (Inner) Tj ET",
                ),
            ];
            pdf(&objects)
        };
        let document = library.load_document_from_bytes(&form_page, None).unwrap();
        let mut page = document.page(0).unwrap();
        let before = render(&page);
        let text = page_text(&page);
        let inner = text.find("Inner").unwrap() as i32;
        let count = page.text().unwrap().char_count();

        // A character inside a form.
        assert!(page.remove_chars(&[0, inner]).is_err());
        // Out of range.
        assert!(page.remove_chars(&[count]).is_err());
        assert!(page.remove_chars(&[-1]).is_err());
        assert_eq!(page_text(&page), text);
        assert!(render(&page).pixels == before.pixels);

        // Nothing to remove.
        assert_eq!(page.remove_chars(&[]).unwrap(), 0);

        // Once the form is inlined, its text can go.
        page.inline_form(1).unwrap();
        let inner = page_text(&page).find("Inner").unwrap() as i32;
        assert_eq!(page.remove_chars(&[inner]).unwrap(), 1);
    }
}
