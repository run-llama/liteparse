//! Right-to-left /ActualText spans (crbug.com/582704055).
//!
//! PDFium reads a text object's /ActualText instead of its glyphs, lays the text over the
//! object's box in even steps, and hands it over as it is, taking it to be in reading order. Two
//! things go wrong with right-to-left text:
//!
//! - The steps start at either end of the box, and the run may come over back to front, so a
//!   char's box need not be where its letter is drawn. Each char keeps its place and box here
//!   and reads as the letter that belongs there: the k-th box from the right holds the k-th char
//!   in reading order.
//! - Some producers write the /ActualText in the order the glyphs are drawn, left to right: each
//!   glyph's own text, glyphs from left to right ("ةمكوح" over the glyphs of "حوكمة", "ا\u{64B}قلا"
//!   over alef-tanween, qaf, lam-alef). A span is taken to be written so when its letters equal
//!   its glyphs' own letters read left to right, and not right to left; each glyph's text comes
//!   from its name ("uni0629.fina", "uni06440627") or else the embedded font's cmap, as in glyph
//!   recovery. Its reading order is the glyphs' texts in reverse, each glyph's letters and marks
//!   in their own order.
//!
//! Spans with digits or Latin letters, which run left to right inside, are left as they are.

use std::collections::HashMap;

use pdfium::{Font, Page, PageObject, TextPage};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::bidi::is_rtl_char;
use crate::glyph_names::resolve_glyph_name;

/// One right-to-left /ActualText span: its chars as PDFium makes them, and the same chars in
/// reading order when the span is written in visual order.
struct Span {
    reported: Vec<u32>,
    logical: Option<Vec<u32>>,
}

/// Reads the right-to-left /ActualText spans of one page in reading order. Built the first time
/// the page shows a char from such a span; every other char reads as it is.
#[derive(Default)]
pub(crate) struct ActualTextOrder {
    /// text object id → its span, for objects with right-to-left /ActualText
    spans: Option<HashMap<usize, Span>>,
    /// the run being read: its first index and the unicode of each of its chars
    run: Option<(i32, Vec<u32>)>,
}

impl ActualTextOrder {
    /// Unicode of char `i` when it comes from a right-to-left /ActualText span; None for every
    /// other char.
    ///
    /// PDFium lays a span's text over the object's box in even steps, starting at the right or
    /// at the left end, and may hand the run over back to front, so a char's box says nothing of
    /// which letter it is. Each char keeps its place and box here and reads as the letter that
    /// belongs on that box: the k-th box from the right holds the k-th char in reading order.
    /// Line assembly then reads the span like any right-to-left glyphs.
    /// `code` and `generated` are the char's own, which the caller has already read.
    pub(crate) fn unicode(
        &mut self,
        page: &Page,
        text_page: &TextPage,
        i: i32,
        code: u32,
        generated: bool,
    ) -> Option<u32> {
        // chars of an /ActualText span carry no char code; every other char returns here
        // without a call into PDFium
        if code != 0 || generated {
            return None;
        }
        if let Some((start, text)) = &self.run
            && (*start..*start + text.len() as i32).contains(&i)
        {
            return Some(text[(i - start) as usize]);
        }
        let object = text_page.char_at_unchecked(i).object_id()?;
        let span = self
            .spans
            .get_or_insert_with(|| rtl_spans(page))
            .get(&object)?;
        let in_span = |j: i32| {
            (0..text_page.char_count()).contains(&j) && {
                let c = text_page.char_at_unchecked(j);
                !c.is_generated() && c.char_code() == 0 && c.object_id() == Some(object)
            }
        };
        let (mut start, mut end) = (i, i + 1);
        while in_span(start - 1) {
            start -= 1;
        }
        while in_span(end) {
            end += 1;
        }
        let text = run_text(text_page, start, end, span)?;
        let u = text[(i - start) as usize];
        self.run = Some((start, text));
        Some(u)
    }
}

/// The unicode of each char of the run `start..end` (see [`ActualTextOrder::unicode`]); None
/// when the run is not the span's text, forwards or backwards.
fn run_text(text_page: &TextPage, start: i32, end: i32, span: &Span) -> Option<Vec<u32>> {
    let n = span.reported.len();
    if (end - start) as usize != n || n < 2 {
        return None;
    }
    let run: Vec<u32> = (start..end)
        .map(|j| text_page.char_at_unchecked(j).unicode())
        .collect();
    if run != span.reported && !run.iter().rev().eq(span.reported.iter()) {
        return None;
    }
    let mut xs = Vec::with_capacity(n);
    for j in start..end {
        let b = text_page.char_at_unchecked(j).char_box()?;
        xs.push((b.left + b.right) / 2.0);
    }
    let mut from_right: Vec<usize> = (0..n).collect();
    from_right.sort_by(|&a, &b| xs[b].total_cmp(&xs[a]));
    let reading = span.logical.as_ref().unwrap_or(&span.reported);
    let mut text = vec![0; n];
    for (k, &p) in from_right.iter().enumerate() {
        text[p] = reading[k];
    }
    Some(text)
}

/// Every text object on the page whose /ActualText holds right-to-left text.
fn rtl_spans(page: &Page) -> HashMap<usize, Span> {
    let mut fonts: HashMap<usize, FontText> = HashMap::new();
    let mut spans = HashMap::new();
    for path in page.object_paths().into_values() {
        let Some(object) = page.object_at(&path) else {
            continue;
        };
        if let Some(span) = rtl_span(&object, &mut fonts) {
            spans.insert(object.id(), span);
        }
    }
    spans
}

fn rtl_span(object: &PageObject<'_, '_>, fonts: &mut HashMap<usize, FontText>) -> Option<Span> {
    let text = object.actual_text()?;
    // right-to-left letters only: digits and Latin inside the span run left to right
    if !text.chars().any(is_rtl_char)
        || text
            .chars()
            .any(|c| c.is_numeric() || (c.is_alphanumeric() && !is_rtl_char(c)))
    {
        return None;
    }
    // the chars PDFium makes of the /ActualText (`CPDF_TextPage::ProcessMarkedContent`)
    let reported: Vec<char> = text
        .chars()
        .filter(|&c| (c as u32) < 0xFFFD)
        .map(|c| {
            if (c as u32) <= 0x80 && !is_printable(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let logical = visual_order(object, &reported, fonts);
    Some(Span {
        reported: reported.iter().map(|&c| c as u32).collect(),
        logical: logical.map(|l| l.iter().map(|&c| c as u32).collect()),
    })
}

/// `text` in reading order when it is the object's glyphs' texts from left to right.
fn visual_order(
    object: &PageObject<'_, '_>,
    text: &[char],
    fonts: &mut HashMap<usize, FontText>,
) -> Option<Vec<char>> {
    let mut glyphs = object.glyphs()?;
    if glyphs.len() < 2 {
        return None;
    }
    let font = object.font()?;
    let font_text = fonts
        .entry(font.handle() as usize)
        .or_insert_with(|| FontText::new(font));
    // left to right on the page
    glyphs.sort_by(|a, b| a.1.total_cmp(&b.1));
    let units: Vec<Vec<char>> = glyphs
        .iter()
        .map(|&(code, _, _)| font_text.letters(code))
        .collect::<Option<_>>()?;
    visual_to_logical(text, &units)
}

/// `isprint` in the C locale.
fn is_printable(c: char) -> bool {
    (' '..='~').contains(&c)
}

/// `text` in reading order, when its letters are `units` (each glyph's letters, glyphs left to
/// right) read left to right and not right to left; None otherwise. Marks in `text` stay with
/// the glyph whose letters they follow. Letters compare by NFKC, so a span written in
/// presentation forms ("ﺔﻴﻟﺎﻤﻟ") reads like one in plain letters.
fn visual_to_logical(text: &[char], units: &[Vec<char>]) -> Option<Vec<char>> {
    // each char of `text` with the letters it stands for (none for a mark)
    let letters_of: Vec<Vec<char>> = text.iter().map(|&c| letters(c)).collect();
    let letters: Vec<char> = letters_of.iter().flatten().copied().collect();
    let ltr: Vec<char> = units.iter().flatten().copied().collect();
    let rtl: Vec<char> = units.iter().rev().flatten().copied().collect();
    if letters != ltr || letters == rtl {
        return None;
    }
    // split `text` at glyph boundaries: each glyph takes its letters and the marks after them
    let mut pieces: Vec<Vec<char>> = vec![Vec::new(); units.len()];
    let mut glyph = 0;
    let mut taken = 0;
    for (&c, of) in text.iter().zip(&letters_of) {
        if !of.is_empty() {
            while taken == units[glyph].len() {
                glyph += 1;
                taken = 0;
            }
            taken += of.len();
            // a char whose letters span two glyphs cannot be split
            if taken > units[glyph].len() {
                return None;
            }
        }
        pieces[glyph].push(c);
    }
    Some(pieces.into_iter().rev().flatten().collect())
}

/// The letters `c` stands for: its NFKC form without marks or controls.
fn letters(c: char) -> Vec<char> {
    std::iter::once(c)
        .nfkc()
        .filter(|&c| !is_combining_mark(c) && !c.is_control())
        .collect()
}

/// The letters each glyph of one font draws.
struct FontText {
    font: Font,
    letters: HashMap<u32, Option<Vec<char>>>,
    /// glyph index → unicode from the embedded font program's cmap, built on first use
    cmap: Option<Option<HashMap<u32, u32>>>,
}

impl FontText {
    fn new(font: Font) -> Self {
        Self {
            font,
            letters: HashMap::new(),
            cmap: None,
        }
    }

    /// The letters of the glyph at `code` (marks dropped), from its name or else the embedded
    /// font's cmap. None when neither reads, or the glyph draws no letter.
    fn letters(&mut self, code: u32) -> Option<Vec<char>> {
        let Self {
            font,
            letters,
            cmap,
        } = self;
        letters
            .entry(code)
            .or_insert_with(|| {
                let text = font
                    .char_glyph_name(code)
                    .as_deref()
                    .and_then(resolve_glyph_name)
                    .or_else(|| {
                        let glyph = font.char_glyph_index(code)?;
                        let cmap = cmap
                            .get_or_insert_with(|| {
                                font.font_data()
                                    .as_deref()
                                    .and_then(crate::font_cmap::reverse_cmap)
                            })
                            .as_ref()?;
                        char::from_u32(*cmap.get(&glyph)?).map(String::from)
                    })?;
                let letters: Vec<char> = text.chars().flat_map(self::letters).collect();
                (!letters.is_empty()).then_some(letters)
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(glyphs: &[&str]) -> Vec<Vec<char>> {
        glyphs.iter().map(|g| g.chars().collect()).collect()
    }

    fn order(text: &str, glyphs: &[&str]) -> Option<String> {
        let text: Vec<char> = text.chars().collect();
        visual_to_logical(&text, &units(glyphs)).map(|o| o.into_iter().collect())
    }

    #[test]
    fn visual_actual_text_comes_back_in_reading_order() {
        // stc annual report, page 90: glyphs left to right, /ActualText the same way
        assert_eq!(
            order("ةمكوح", &["ة", "م", "ك", "و", "ح"]).as_deref(),
            Some("حوكمة")
        );
        // a lam-alef glyph keeps its letters, a mark stays on its glyph
        assert_eq!(
            order("ا\u{64B}قلا", &["ا", "ق", "لا"]).as_deref(),
            Some("لاقا\u{64B}")
        );
        assert_eq!(
            order("ةيعامتجلا", &["ة", "ي", "ع", "ا", "م", "ت", "ج", "لا"]).as_deref(),
            Some("لاجتماعية")
        );
        // already in reading order, or not matching the glyphs: left alone
        assert_eq!(order("حوكمة", &["ة", "م", "ك", "و", "ح"]), None);
        assert_eq!(order("ابم", &["ة", "م", "ك"]), None);
        // the same either way round
        assert_eq!(order("مم", &["م", "م"]), None);
        // presentation forms, as some spans are written
        assert_eq!(
            order("\u{FE94}\u{FEF4}\u{FEDF}", &["ة", "ي", "ل"]).as_deref(),
            Some("\u{FEDF}\u{FEF4}\u{FE94}")
        );
    }
}
