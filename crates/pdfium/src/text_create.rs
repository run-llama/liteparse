//! Creating text objects, and loading the fonts they draw with.
//!
//! [`Document::new_text`] places one line of text in a font from
//! [`Document::load_standard_font`] or [`Document::load_font`]. Like a
//! rectangle from [`Document::new_rect`], the result is a [`DetachedObject`]
//! for [`Page::insert_object`], placed in PDF user space.
//!
//! Text is encoded and checked before the object is made, and a character
//! the font cannot draw is refused: left to `FPDFText_SetText`, PDFium
//! would silently write code 255 (`ÿ`) for it in a standard font, and glyph
//! 0 (`.notdef`, usually blank) in an embedded one.
//!
//! [`Page::insert_object`]: crate::Page::insert_object

use std::ffi::CStr;
use std::marker::PhantomData;

use crate::document::Document;
use crate::error::PdfiumError;
use crate::page_edit::DetachedObject;
use crate::types::{Color, Matrix};
use crate::{ffi, ffi_fn};

/// A standard Latin font every PDF reader provides: the standard 14 fonts
/// without Symbol and ZapfDingbats. Nothing is embedded. Text in them is
/// WinAnsi-encoded, so it may hold printable ASCII, Latin-1 (U+00A0 to
/// U+00FF) and the other characters WinAnsi has: `€ ‚ ƒ „ … † ‡ ˆ ‰ Š ‹ Œ Ž
/// ‘ ’ “ ” • – — ˜ ™ š › œ ž Ÿ`. WinAnsi draws U+00A0 and U+00AD with the
/// glyphs `space` and `hyphen`, so they extract as U+0020 and U+002D.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandardFont {
    Helvetica,
    HelveticaBold,
    HelveticaOblique,
    HelveticaBoldOblique,
    TimesRoman,
    TimesBold,
    TimesItalic,
    TimesBoldItalic,
    Courier,
    CourierBold,
    CourierOblique,
    CourierBoldOblique,
}

impl StandardFont {
    /// The font's PostScript name.
    pub fn name(self) -> &'static str {
        let name = self.c_name().to_bytes();
        std::str::from_utf8(name).expect("ASCII")
    }

    fn c_name(self) -> &'static CStr {
        match self {
            StandardFont::Helvetica => c"Helvetica",
            StandardFont::HelveticaBold => c"Helvetica-Bold",
            StandardFont::HelveticaOblique => c"Helvetica-Oblique",
            StandardFont::HelveticaBoldOblique => c"Helvetica-BoldOblique",
            StandardFont::TimesRoman => c"Times-Roman",
            StandardFont::TimesBold => c"Times-Bold",
            StandardFont::TimesItalic => c"Times-Italic",
            StandardFont::TimesBoldItalic => c"Times-BoldItalic",
            StandardFont::Courier => c"Courier",
            StandardFont::CourierBold => c"Courier-Bold",
            StandardFont::CourierOblique => c"Courier-Oblique",
            StandardFont::CourierBoldOblique => c"Courier-BoldOblique",
        }
    }
}

/// How a [`LoadedFont`] maps characters to codes.
#[derive(Clone, Copy)]
enum Encoding {
    /// One byte per character (a standard font).
    WinAnsi,
    /// A glyph index per character, mapped by PDFium from the font's
    /// `cmap` (an embedded TrueType font).
    Identity,
}

/// A font loaded into a document for new text, closed on drop. A text
/// object keeps the font it uses, so the font can be dropped as soon as its
/// objects are created.
pub struct LoadedFont<'doc, 'lib: 'doc> {
    handle: pdfium_sys::FPDF_FONT,
    document: pdfium_sys::FPDF_DOCUMENT,
    encoding: Encoding,
    _doc: PhantomData<&'doc Document<'lib>>,
}

impl Drop for LoadedFont<'_, '_> {
    fn drop(&mut self) {
        // Constructors check that `FPDFFont_Close` exists.
        if let Some(close) = ffi_fn!(FPDFFont_Close) {
            // SAFETY: we hold the reference PDFium gave us at load.
            unsafe { close(self.handle) };
        }
    }
}

impl<'lib> Document<'lib> {
    /// Loads `font` for [`Self::new_text`].
    pub fn load_standard_font(
        &self,
        font: StandardFont,
    ) -> Result<LoadedFont<'_, 'lib>, PdfiumError> {
        let (Some(load), Some(_close)) =
            (ffi_fn!(FPDFText_LoadStandardFont), ffi_fn!(FPDFFont_Close))
        else {
            return Err(PdfiumError::OperationFailed);
        };
        // SAFETY: the name is a NUL-terminated string that outlives the call.
        let handle = unsafe { load(self.handle, font.c_name().as_ptr()) };
        self.loaded_font(handle, Encoding::WinAnsi)
    }

    /// Loads a TrueType font (a `.ttf`, or an OpenType font with TrueType
    /// outlines) for [`Self::new_text`], so text can use any script the font
    /// covers. The whole font is embedded in the document, unsubset, as a
    /// composite (`Type0`, `Identity-H`) font with a `ToUnicode` map, so the
    /// text stays extractable. PDFium copies `data`.
    ///
    /// Fails for data that is not a single TrueType font: a collection
    /// (`ttcf`), CFF outlines (`OTTO`), or anything PDFium cannot load.
    pub fn load_font(&self, data: &[u8]) -> Result<LoadedFont<'_, 'lib>, PdfiumError> {
        let (Some(load), Some(_close)) = (ffi_fn!(FPDFText_LoadFont), ffi_fn!(FPDFFont_Close))
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let truetype = matches!(data.get(..4), Some([0, 1, 0, 0] | b"true"));
        let size = u32::try_from(data.len()).map_err(|_| PdfiumError::OperationFailed)?;
        if !truetype {
            return Err(PdfiumError::OperationFailed);
        }
        // SAFETY: `data` holds `size` bytes and outlives the call.
        let handle = unsafe {
            load(
                self.handle,
                data.as_ptr(),
                size,
                pdfium_sys::FPDF_FONT_TRUETYPE as i32,
                1, // a CID font, so any glyph can be addressed
            )
        };
        self.loaded_font(handle, Encoding::Identity)
    }

    fn loaded_font(
        &self,
        handle: pdfium_sys::FPDF_FONT,
        encoding: Encoding,
    ) -> Result<LoadedFont<'_, 'lib>, PdfiumError> {
        if handle.is_null() {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(LoadedFont {
            handle,
            document: self.handle,
            encoding,
            _doc: PhantomData,
        })
    }

    /// A new text object drawing `text` in `font` at `size` points, filled
    /// with `color`, with its baseline starting at `origin`. Use
    /// [`LoadedFont::text_width`] to fit it to a box before creating it, or
    /// read [`DetachedObject::object`]'s bounds after; rotate or scale it
    /// with [`DetachedObject::transform`].
    ///
    /// Fails for empty text, a character `font` cannot draw (see
    /// [`LoadedFont::text_width`]), a size that is not finite and positive,
    /// an origin that is not finite, or a font from another document.
    pub fn new_text(
        &self,
        text: &str,
        font: &LoadedFont<'_, 'lib>,
        size: f32,
        color: Color,
        origin: (f32, f32),
    ) -> Result<DetachedObject<'_, 'lib>, PdfiumError> {
        let (Some(create), Some(set_codes), Some(set_fill), Some(_transform), Some(_destroy)) = (
            ffi_fn!(FPDFPageObj_CreateTextObj),
            ffi_fn!(FPDFText_SetCharcodes),
            ffi_fn!(FPDFPageObj_SetFillColor),
            // For `DetachedObject::transform`.
            ffi_fn!(FPDFPageObj_TransformF),
            // For `DetachedObject`'s drop.
            ffi_fn!(FPDFPageObj_Destroy),
        ) else {
            return Err(PdfiumError::OperationFailed);
        };
        let (x, y) = origin;
        let valid = size.is_finite() && size > 0.0 && x.is_finite() && y.is_finite();
        if !valid || text.is_empty() || font.document != self.handle {
            return Err(PdfiumError::OperationFailed);
        }
        let codes = font.encode(text)?;

        // SAFETY: the lock is held and `font` is loaded into this document.
        let handle = unsafe { create(self.handle, font.handle, size) };
        if handle.is_null() {
            return Err(PdfiumError::OperationFailed);
        }
        // Frees the object if a step below fails.
        let mut object = DetachedObject::from_new(handle, self.handle);
        let Color { r, g, b, a } = color;
        // SAFETY: `handle` is a live text object we own; `codes` outlives
        // the call.
        let ok = unsafe {
            set_codes(handle, codes.as_ptr(), codes.len()) != 0
                && set_fill(handle, r.into(), g.into(), b.into(), a.into()) != 0
        };
        if !ok {
            return Err(PdfiumError::OperationFailed);
        }
        object.transform(Matrix {
            a: 1.0,
            d: 1.0,
            e: x,
            f: y,
            ..Matrix::default()
        })?;
        Ok(object)
    }
}

impl LoadedFont<'_, '_> {
    /// The advance width of `text` at `size` points: how far its baseline
    /// runs, before any transform. Glyphs may ink a little past either end,
    /// so a caller fitting text to a box leaves a margin, or measures the
    /// new object's bounds.
    ///
    /// Fails, like [`Document::new_text`], for a size that is not finite
    /// and positive, or a character the font cannot draw: a control
    /// character, a character outside the Basic Multilingual Plane, one
    /// WinAnsi lacks (for a [`StandardFont`]), or one the font's `cmap` does
    /// not map (for a [`Document::load_font`] font).
    pub fn text_width(&self, text: &str, size: f32) -> Result<f32, PdfiumError> {
        if !size.is_finite() || size <= 0.0 {
            return Err(PdfiumError::OperationFailed);
        }
        let mut width = 0.0;
        for code in self.encode(text)? {
            let mut advance = 0.0;
            // SAFETY: the font is loaded; `advance` outlives the call.
            let ok = unsafe {
                ffi!(FPDFFont_GetGlyphWidthFromCharCode(
                    self.handle,
                    code,
                    size,
                    &mut advance
                ))
            };
            if ok == 0 {
                return Err(PdfiumError::OperationFailed);
            }
            width += advance;
        }
        Ok(width)
    }

    /// The font's code for each character of `text`, or an error if any is
    /// one it cannot draw.
    fn encode(&self, text: &str) -> Result<Vec<u32>, PdfiumError> {
        if text
            .chars()
            .any(|c| c.is_control() || u32::from(c) > 0xFFFF)
        {
            return Err(PdfiumError::OperationFailed);
        }
        match self.encoding {
            Encoding::WinAnsi => text
                .chars()
                .map(win_ansi)
                .collect::<Option<Vec<u32>>>()
                .ok_or(PdfiumError::OperationFailed),
            Encoding::Identity => self.glyph_indices(text),
        }
    }

    /// PDFium's codes for `text` in an `Identity` font, read back from a
    /// scratch text object. Code 0 is `.notdef`: a character the font lacks.
    fn glyph_indices(&self, text: &str) -> Result<Vec<u32>, PdfiumError> {
        let (Some(create), Some(set_text), Some(count), Some(get), Some(destroy)) = (
            ffi_fn!(FPDFPageObj_CreateTextObj),
            ffi_fn!(FPDFText_SetText),
            ffi_fn!(FPDFTextObj_CountGlyphs),
            ffi_fn!(FPDFTextObj_GetGlyphs),
            ffi_fn!(FPDFPageObj_Destroy),
        ) else {
            return Err(PdfiumError::OperationFailed);
        };
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let expected = wide.len() - 1;
        // SAFETY: the font is loaded into `document`; the object is ours,
        // destroyed below; `wide` is NUL-terminated and `glyphs` holds
        // `expected` records.
        unsafe {
            let scratch = create(self.document, self.handle, 1.0);
            if scratch.is_null() {
                return Err(PdfiumError::OperationFailed);
            }
            let mut glyphs = vec![pdfium_sys::FPDF_GLYPH_LP::default(); expected];
            let ok = set_text(scratch, wide.as_ptr()) != 0
                && usize::try_from(count(scratch)).ok() == Some(expected)
                && (expected == 0
                    || get(scratch, 0, expected as i32, glyphs.as_mut_ptr()) == expected as i32);
            destroy(scratch);
            let codes: Vec<u32> = glyphs.iter().map(|g| g.char_code).collect();
            if !ok || codes.contains(&0) {
                return Err(PdfiumError::OperationFailed);
            }
            Ok(codes)
        }
    }
}

/// `c`'s code in WinAnsiEncoding (PDF 32000-1, Annex D), if it has one.
fn win_ansi(c: char) -> Option<u32> {
    let code = match c {
        ' '..='~' | '\u{A0}'..='\u{FF}' => u32::from(c),
        '€' => 0x80,
        '‚' => 0x82,
        'ƒ' => 0x83,
        '„' => 0x84,
        '…' => 0x85,
        '†' => 0x86,
        '‡' => 0x87,
        'ˆ' => 0x88,
        '‰' => 0x89,
        'Š' => 0x8A,
        '‹' => 0x8B,
        'Œ' => 0x8C,
        'Ž' => 0x8E,
        '‘' => 0x91,
        '’' => 0x92,
        '“' => 0x93,
        '”' => 0x94,
        '•' => 0x95,
        '–' => 0x96,
        '—' => 0x97,
        '˜' => 0x98,
        '™' => 0x99,
        'š' => 0x9A,
        '›' => 0x9B,
        'œ' => 0x9C,
        'ž' => 0x9E,
        'Ÿ' => 0x9F,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_font::ttf;
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::{Library, Page, PageObjectKind, SaveMode};

    const RED: Color = Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
    };

    /// Every character WinAnsi encodes, in code order.
    fn win_ansi_chars() -> String {
        (0x20..=0xFFu32)
            .filter_map(|code| {
                let c = (0x20..=0xFFFF)
                    .filter_map(char::from_u32)
                    .find(|&c| win_ansi(c) == Some(code))?;
                Some(c)
            })
            .collect()
    }

    /// A 200 × 100 page drawing `content`.
    fn page_pdf(content: &[u8]) -> Vec<u8> {
        pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_vec(),
            stream("", content),
        ])
    }

    fn saved(document: &Document<'_>) -> Vec<u8> {
        document.save_to_bytes(SaveMode::Full, None).unwrap()
    }

    fn page_text(page: &Page<'_, '_>) -> String {
        let text = page.text().unwrap();
        text.get_text(0, text.char_count())
    }

    /// The origin of each character on the page.
    fn origins(page: &Page<'_, '_>) -> Vec<(f64, f64)> {
        let text = page.text().unwrap();
        (0..text.char_count())
            .map(|i| text.char_at(i).unwrap().origin().unwrap())
            .collect()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn standard_font_text_is_extracted_where_it_was_placed() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let font = document
            .load_standard_font(StandardFont::Helvetica)
            .unwrap();
        let text = "Name: Zoë “Smith” – €5";
        let object = document
            .new_text(text, &font, 12.0, RED, (20.0, 50.0))
            .unwrap();
        let detached = object.object().bounds().unwrap();
        page.insert_object(0, object).unwrap();
        drop(font);
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_eq!(page_text(&page), text);
        let object = page.object(0).unwrap();
        assert_eq!(object.kind(), PageObjectKind::Text);
        let c = object.fill_color().unwrap();
        assert_eq!((c.r, c.g, c.b, c.a), (255, 0, 0, 255));
        assert_eq!(object.bounds(), Some(detached));

        let origins = origins(&page);
        assert!(close(origins[0].0, 20.0) && close(origins[0].1, 50.0));
        // Each character starts where the text before it ends.
        let font = edited.load_standard_font(StandardFont::Helvetica).unwrap();
        for ((index, c), origin) in text.char_indices().zip(&origins).skip(1) {
            let before = font.text_width(&text[..index], 12.0).unwrap();
            assert!(close(origin.0, 20.0 + f64::from(before)), "{c}");
            assert!(close(origin.1, 50.0), "{c}");
        }
        let width = font.text_width(text, 12.0).unwrap();
        assert!(detached.left >= 20.0 && detached.right <= 20.0 + width + 1.0);
    }

    #[test]
    fn every_win_ansi_character_round_trips_in_every_standard_font() {
        let chars = win_ansi_chars();
        assert_eq!(chars.chars().count(), 0x7F - 0x20 + 27 + 0x100 - 0xA0);
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let fonts = [
            StandardFont::Helvetica,
            StandardFont::HelveticaBold,
            StandardFont::HelveticaOblique,
            StandardFont::HelveticaBoldOblique,
            StandardFont::TimesRoman,
            StandardFont::TimesBold,
            StandardFont::TimesItalic,
            StandardFont::TimesBoldItalic,
            StandardFont::Courier,
            StandardFont::CourierBold,
            StandardFont::CourierOblique,
            StandardFont::CourierBoldOblique,
        ];
        for (line, standard) in fonts.iter().enumerate() {
            let font = document.load_standard_font(*standard).unwrap();
            let y = 95.0 - 7.0 * line as f32;
            let object = document
                .new_text(&chars, &font, 2.0, RED, (1.0, y))
                .unwrap();
            page.insert_object(page.object_count(), object).unwrap();
        }
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let text = page.text().unwrap();
        for (line, standard) in fonts.iter().enumerate() {
            let object = page.object(line).unwrap();
            // SAFETY: the object is a text object on a loaded page.
            let font = unsafe { crate::Font::from_text_object(object.handle()) }.unwrap();
            assert_eq!(font.base_name().as_deref(), Some(standard.name()));
            let got: String = text
                .chars()
                .filter(|ch| ch.text_object() == Some(object.handle()))
                .filter_map(|ch| char::from_u32(ch.unicode()))
                .collect();
            // WinAnsi names these glyphs `space` and `hyphen`.
            let expected = chars.replace('\u{A0}', " ").replace('\u{AD}', "-");
            assert_eq!(got, expected, "{}", standard.name());
        }
    }

    #[test]
    fn an_embedded_font_draws_and_extracts_non_latin_text() {
        let chars = ['П', 'р', 'и', 'в', 'е', 'т', ' ', 'Ω', '中', 'ก', 'ア'];
        let advance = |index: usize| 500 + 50 * index as u16;
        let mut data = ttf(&chars, advance);
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let font = document.load_font(&data).unwrap();
        // PDFium keeps its own copy.
        data.fill(0);
        let text = "Привет Ω中กア";
        assert_eq!(
            font.text_width(text, 10.0).unwrap(),
            (0..chars.len())
                .map(|i| f32::from(advance(i)) / 100.0)
                .sum()
        );
        let object = document
            .new_text(text, &font, 10.0, RED, (10.0, 30.0))
            .unwrap();
        page.insert_object(0, object).unwrap();
        drop(font);
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        assert!(!mentions(&saved, "Привет"), "the text is glyph indices");
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_eq!(page_text(&page), text);
        let origins = origins(&page);
        let mut x = 10.0;
        for (index, origin) in origins.iter().enumerate() {
            assert!(close(origin.0, x) && close(origin.1, 30.0), "{index}");
            x += f64::from(advance(index)) / 100.0;
        }
        // The first glyph is a red box from x + 0.5 to x + 4.5, y to y + 7.
        let bitmap = page.render(72.0).unwrap();
        let rgb = bitmap.to_rgb();
        let pixel = |x: usize, y: usize| {
            let at = ((100 - 1 - y) * 200 + x) * 3;
            (rgb[at], rgb[at + 1], rgb[at + 2])
        };
        assert_eq!(pixel(12, 33), (255, 0, 0));
        assert_eq!(pixel(12, 25), (255, 255, 255));
    }

    #[test]
    fn text_a_font_cannot_draw_is_refused() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let other = library.load_document_from_bytes(&bytes, None).unwrap();
        let helvetica = document
            .load_standard_font(StandardFont::Helvetica)
            .unwrap();
        let data = ttf(&['a', 'b'], |_| 500);
        let embedded = document.load_font(&data).unwrap();
        let foreign = other.load_standard_font(StandardFont::Helvetica).unwrap();

        for (what, font, text) in [
            ("Greek in WinAnsi", &helvetica, "Ω"),
            ("CJK in WinAnsi", &helvetica, "中"),
            ("a line break", &helvetica, "a\nb"),
            ("a tab", &helvetica, "a\tb"),
            ("not in the font", &embedded, "abc"),
            ("a line break, embedded", &embedded, "a\nb"),
            ("outside the BMP", &embedded, "a😀"),
        ] {
            assert!(font.text_width(text, 10.0).is_err(), "{what}");
            assert!(
                document
                    .new_text(text, font, 10.0, RED, (0.0, 0.0))
                    .is_err(),
                "{what}"
            );
        }
        let new_text = |text, font, size, origin| document.new_text(text, font, size, RED, origin);
        assert!(new_text("", &helvetica, 10.0, (0.0, 0.0)).is_err());
        assert!(new_text("a", &helvetica, 0.0, (0.0, 0.0)).is_err());
        assert!(new_text("a", &helvetica, f32::NAN, (0.0, 0.0)).is_err());
        assert!(new_text("a", &helvetica, 10.0, (f32::INFINITY, 0.0)).is_err());
        assert!(new_text("a", &foreign, 10.0, (0.0, 0.0)).is_err());
        assert!(helvetica.text_width("a", -1.0).is_err());
        // The characters each font has.
        assert!(new_text("ÿ", &helvetica, 10.0, (0.0, 0.0)).is_ok());
        assert!(new_text("ab", &embedded, 10.0, (0.0, 0.0)).is_ok());
    }

    #[test]
    fn only_a_single_truetype_font_loads() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let font = ttf(&['a'], |_| 500);
        let with_tag = |tag: &[u8]| [tag, &font[4..]].concat();

        assert!(document.load_font(&font).is_ok());
        assert!(document.load_font(&with_tag(b"true")).is_ok());
        for (what, data) in [
            ("empty", Vec::new()),
            ("CFF outlines", with_tag(b"OTTO")),
            ("a collection", with_tag(b"ttcf")),
            ("truncated", font[..40].to_vec()),
            ("not a font", b"%PDF-1.7".to_vec()),
        ] {
            assert!(document.load_font(&data).is_err(), "{what}");
        }
    }
}
