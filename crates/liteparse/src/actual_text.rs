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
//!
//! A span over several text objects whose text carries combining marks is one cluster: a letter
//! and its vowel marks (or a ligature and its marks), which Chrome / Skia write as a span over two
//! or three text objects,
//! the marks' glyphs and the base glyph. PDFium lays the whole text over the first object only,
//! often a mark drawn above or below the line, so the cluster left its line ("رَّ" over a shadda,
//! "כָּ" under a qamats) and its chars came back in any order. A cluster's chars read as its
//! text, in order, each with the box of all the span's objects together: they stand on the line
//! as one glyph, like a ligature.
//!
//! PDFium also orders a line, breaks lines and places word spaces by the boxes it gave those
//! chars, so a line with clusters comes over in pieces, its words out of order and spaces inside
//! them. [`ActualTextOrder::line_order`] rebuilds such lines from the corrected boxes: the
//! pieces of one line are joined, its letters and clusters ordered along the line, and a gap
//! between words ends a run.

use std::collections::HashMap;

use pdfium::{Font, Page, PageObject, RectF, TextPage};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::bidi::is_rtl_char;
use crate::glyph_names::resolve_glyph_name;

/// One right-to-left /ActualText span: its chars as PDFium makes them, and the same chars in
/// reading order when the span is written in visual order.
struct Span {
    reported: Vec<u32>,
    logical: Option<Vec<u32>>,
    /// For a cluster (text with combining marks), the box of all the span's objects.
    cluster: Option<RectF>,
}

/// Reads the right-to-left /ActualText spans of one page in reading order. Built the first time
/// the page shows a char from such a span; every other char reads as it is.
#[derive(Default)]
pub(crate) struct ActualTextOrder {
    /// text object id → its span, for objects with right-to-left /ActualText
    spans: Option<HashMap<usize, Span>>,
    /// char index → its unicode and box, for the chars of clusters
    clusters: HashMap<i32, (u32, RectF)>,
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
        if self.spans.is_none() {
            let spans = rtl_spans(page);
            self.clusters = cluster_chars(text_page, &spans);
            self.spans = Some(spans);
        }
        if let Some(&(u, _)) = self.clusters.get(&i) {
            return Some(u);
        }
        let object = text_page.char_at_unchecked(i).object_id()?;
        let span = self.spans.as_ref()?.get(&object)?;
        if span.cluster.is_some() {
            return None;
        }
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

/// One step of the order [`ActualTextOrder::line_order`] reads a page in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Read char `i`.
    Char(i32),
    /// A gap between words: a word space.
    Space,
    /// The end of a run: the next char starts an item of its own.
    Break,
}

/// Word spaces in a rebuilt line, as shares of the line's height. PDFium's own space stays where
/// the letters around it stand at least `SPACE_KEEP_EM` apart: it placed spaces by the boxes it
/// gave the clusters, and some fall inside words, between letters that touch. A gap of
/// `SPACE_ADD_EM` or more is a space wherever PDFium put one or not. (Joined Arabic letters touch
/// or overlap; at 16pt, Hebrew letters stand 1-3pt apart and words 5-6pt, about half the line.)
const SPACE_KEEP_EM: f32 = 0.2;
const SPACE_ADD_EM: f32 = 0.5;

impl ActualTextOrder {
    /// The order to read the page's chars in when some line holds an /ActualText cluster, None
    /// otherwise (read the chars as PDFium gives them). Lines without clusters keep PDFium's
    /// order. A line with clusters, joined with the pieces PDFium split off it (lines that share
    /// its height on the page), is rebuilt: its letters and clusters (a cluster's chars together,
    /// in its text's order) ordered right to left, or left to right if most of its letters are,
    /// with runs in the other direction (digits, Latin) kept as they read; its spaces dropped, and
    /// a [`Step::Space`] at each gap of a quarter of the line's height or more. PDFium's
    /// spaces in such a line come from the boxes it gave the clusters and fall inside words.
    pub(crate) fn line_order(&mut self, page: &Page, text_page: &TextPage) -> Option<Vec<Step>> {
        if self.spans.is_none() {
            let spans = rtl_spans(page);
            self.clusters = cluster_chars(text_page, &spans);
            self.spans = Some(spans);
        }
        if self.clusters.is_empty() {
            return None;
        }
        let n = text_page.char_count();
        let is_break = |j: i32| {
            let c = text_page.char_at_unchecked(j);
            c.is_generated() && matches!(c.unicode(), 0x0D | 0x0A)
        };
        // PDFium's lines: (chars, the line-break chars after them)
        let mut lines: Vec<(Vec<i32>, Vec<i32>)> = vec![(Vec::new(), Vec::new())];
        for j in 0..n {
            if is_break(j) {
                lines.last_mut().unwrap().1.push(j);
            } else {
                if !lines.last().unwrap().1.is_empty() {
                    lines.push((Vec::new(), Vec::new()));
                }
                lines.last_mut().unwrap().0.push(j);
            }
        }
        let char_box = |j: i32| -> Option<RectF> {
            self.cluster_box(j).or_else(|| {
                text_page.char_at_unchecked(j).char_box().map(|b| RectF {
                    left: b.left as f32,
                    top: b.top as f32,
                    right: b.right as f32,
                    bottom: b.bottom as f32,
                })
            })
        };
        let unicode = |j: i32| {
            self.clusters
                .get(&j)
                .map(|&(u, _)| u)
                .unwrap_or_else(|| text_page.char_at_unchecked(j).unicode())
        };
        let is_space = |j: i32| char::from_u32(unicode(j)).is_some_and(char::is_whitespace);
        // vertical extent of a line's inked chars, y up
        let band = |chars: &[i32]| -> Option<(f32, f32)> {
            chars
                .iter()
                .filter(|&&j| !is_space(j))
                .filter_map(|&j| char_box(j))
                .filter(|b| b.top > b.bottom)
                .map(|b| (b.bottom, b.top))
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        };
        let shares_band = |a: (f32, f32), b: (f32, f32)| {
            let overlap = a.1.min(b.1) - a.0.max(b.0);
            overlap > 0.5 * (a.1 - a.0).min(b.1 - b.0)
        };
        let has_cluster = |chars: &[i32]| chars.iter().any(|j| self.clusters.contains_key(j));

        let mut steps: Vec<Step> = Vec::with_capacity(n as usize);
        let mut k = 0;
        while k < lines.len() {
            // the line and the pieces after it that share its height, if any of them has a cluster
            let mut end = k + 1;
            let mut joined_band = band(&lines[k].0);
            let mut clustered = has_cluster(&lines[k].0);
            while end < lines.len() {
                let (Some(a), Some(b)) = (joined_band, band(&lines[end].0)) else {
                    break;
                };
                if !shares_band(a, b) || !(clustered || has_cluster(&lines[end].0)) {
                    break;
                }
                joined_band = Some((a.0.min(b.0), a.1.max(b.1)));
                clustered |= has_cluster(&lines[end].0);
                end += 1;
            }
            if !clustered {
                steps.extend(lines[k].0.iter().chain(&lines[k].1).map(|&j| Step::Char(j)));
                k += 1;
                continue;
            }
            let chars: Vec<i32> = lines[k..end]
                .iter()
                .flat_map(|l| l.0.iter().copied())
                .collect();
            steps.extend(rebuilt_line(&chars, &char_box, &unicode, &is_space, |j| {
                self.clusters
                    .contains_key(&j)
                    .then(|| text_page.char_at_unchecked(j).object_id())
                    .flatten()
            }));
            // the break after the joined line
            steps.extend(lines[end - 1].1.iter().map(|&j| Step::Char(j)));
            k = end;
        }
        Some(steps)
    }
}

/// The steps for one rebuilt line (see [`ActualTextOrder::line_order`]). `cluster_of` names the
/// cluster a char belongs to.
fn rebuilt_line(
    chars: &[i32],
    char_box: &dyn Fn(i32) -> Option<RectF>,
    unicode: &dyn Fn(i32) -> u32,
    is_space: &dyn Fn(i32) -> bool,
    cluster_of: impl Fn(i32) -> Option<usize>,
) -> Vec<Step> {
    // units: a cluster's chars in the order they came, or one char
    let mut units: Vec<(Vec<i32>, RectF)> = Vec::new();
    let mut unit_of_cluster: HashMap<usize, usize> = HashMap::new();
    // where PDFium put its spaces along the line
    let mut spaces: Vec<f32> = Vec::new();
    for &j in chars {
        if is_space(j) {
            if let Some(b) = char_box(j) {
                spaces.push((b.left + b.right) / 2.0);
            }
            continue;
        }
        let Some(b) = char_box(j) else { continue };
        match cluster_of(j) {
            Some(c) => match unit_of_cluster.get(&c) {
                Some(&u) => units[u].0.push(j),
                None => {
                    unit_of_cluster.insert(c, units.len());
                    units.push((vec![j], b));
                }
            },
            None => units.push((vec![j], b)),
        }
    }
    let letter = |u: &(Vec<i32>, RectF)| -> Option<char> {
        u.0.iter()
            .filter_map(|&j| char::from_u32(unicode(j)))
            .find(|c| c.is_alphabetic())
    };
    let rtl_letters = units
        .iter()
        .filter(|u| letter(u).is_some_and(is_rtl_char))
        .count();
    let ltr_letters = units
        .iter()
        .filter(|u| letter(u).is_some_and(|c| !is_rtl_char(c)))
        .count();
    let rtl = rtl_letters >= ltr_letters;
    let cx = |b: &RectF| (b.left + b.right) / 2.0;
    if rtl {
        units.sort_by(|a, b| cx(&b.1).total_cmp(&cx(&a.1)));
    } else {
        units.sort_by(|a, b| cx(&a.1).total_cmp(&cx(&b.1)));
    }
    // runs that read the other way: digits (with the punctuation between them) and Latin in a
    // right-to-left line, right-to-left letters in a left-to-right one
    let other_way = |u: &(Vec<i32>, RectF)| -> Option<bool> {
        let c =
            u.0.iter()
                .filter_map(|&j| char::from_u32(unicode(j)))
                .next()?;
        if c.is_numeric() || (c.is_alphabetic() && !is_rtl_char(c)) {
            Some(rtl)
        } else if is_rtl_char(c) && c.is_alphabetic() {
            Some(!rtl)
        } else {
            None // punctuation: joins a run only between two of its members
        }
    };
    let ways: Vec<Option<bool>> = units.iter().map(other_way).collect();
    let mut a = 0;
    while a < units.len() {
        if ways[a] != Some(true) {
            a += 1;
            continue;
        }
        let mut b = a + 1;
        while b < units.len() {
            match ways[b] {
                Some(true) => b += 1,
                None if ways[b + 1..].iter().find(|w| w.is_some()) == Some(&Some(true)) => b += 1,
                _ => break,
            }
        }
        // trailing punctuation is not part of the run
        while b > a + 1 && ways[b - 1].is_none() {
            b -= 1;
        }
        units[a..b].reverse();
        a = b;
    }
    let mut heights: Vec<f32> = units.iter().map(|u| u.1.top - u.1.bottom).collect();
    heights.sort_by(f32::total_cmp);
    let em = heights.get(heights.len() / 2).copied().unwrap_or(0.0);
    let mut steps = Vec::new();
    for (k, (chars, b)) in units.iter().enumerate() {
        if k > 0 {
            let p = &units[k - 1].1;
            // the room between this unit and the one before, whichever side it is on
            let gap = (p.left - b.right).max(b.left - p.right);
            let (from, to) = (p.right.min(b.right), p.left.max(b.left));
            let pdfium_space = spaces.iter().any(|&x| x >= from - 0.5 && x <= to + 0.5);
            if gap >= SPACE_ADD_EM * em || (pdfium_space && gap >= SPACE_KEEP_EM * em) {
                steps.push(Step::Space);
            }
        }
        steps.extend(chars.iter().map(|&j| Step::Char(j)));
    }
    steps
}

impl ActualTextOrder {
    /// The box char `i` stands in when it belongs to a cluster ([`Span::cluster`]): all of the
    /// cluster's objects, in page space (y up). Read after [`Self::unicode`] for the same char.
    pub(crate) fn cluster_box(&self, i: i32) -> Option<RectF> {
        if self.clusters.is_empty() {
            return None;
        }
        self.clusters.get(&i).map(|&(_, b)| b)
    }
}

/// The chars of each cluster on the page, with the unicode they read as (the span's text, in
/// the order PDFium hands its chars over) and the cluster's box. A cluster whose chars are not
/// all found is left out.
fn cluster_chars(text_page: &TextPage, spans: &HashMap<usize, Span>) -> HashMap<i32, (u32, RectF)> {
    let mut out = HashMap::new();
    if !spans.values().any(|s| s.cluster.is_some()) {
        return out;
    }
    let mut by_object: HashMap<usize, Vec<i32>> = HashMap::new();
    for j in 0..text_page.char_count() {
        let c = text_page.char_at_unchecked(j);
        if c.char_code() != 0 || c.is_generated() {
            continue;
        }
        if let Some(object) = c.object_id()
            && spans.get(&object).is_some_and(|s| s.cluster.is_some())
        {
            by_object.entry(object).or_default().push(j);
        }
    }
    for (object, chars) in by_object {
        let span = &spans[&object];
        let (Some(bx), reading) = (
            span.cluster,
            span.logical.as_ref().unwrap_or(&span.reported),
        ) else {
            continue;
        };
        if chars.len() != reading.len() {
            continue;
        }
        for (&j, &u) in chars.iter().zip(reading) {
            out.insert(j, (u, bx));
        }
    }
    out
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
    let mut paths: Vec<Vec<usize>> = page.object_paths().into_values().collect();
    paths.sort();
    // consecutive objects of one marked-content span: the same /ActualText on siblings
    let mut groups: Vec<Vec<(PageObject<'_, '_>, String, usize)>> = Vec::new();
    let mut prev: Option<&Vec<usize>> = None;
    for path in &paths {
        let Some(object) = page.object_at(path) else {
            continue;
        };
        let Some(text) = object.actual_text() else {
            prev = None;
            continue;
        };
        let follows = prev.is_some_and(|p| {
            p.len() == path.len()
                && p[..p.len() - 1] == path[..path.len() - 1]
                && p[p.len() - 1] + 1 == path[path.len() - 1]
        });
        match groups.last_mut() {
            Some(g) if follows && g[0].1 == text => g.push((object, text, path.len())),
            _ => groups.push(vec![(object, text, path.len())]),
        }
        prev = Some(path);
    }
    for group in groups {
        // (the bounds of a Form XObject's objects lack the form's matrix)
        let top_level = group[0].2 == 1;
        // only a span over several objects: in one object PDFium lays the text over the glyphs
        // it covers (see `run_text`)
        let cluster = (top_level && group.len() >= 2 && group[0].1.chars().any(is_combining_mark))
            .then(|| union_bounds(group.iter().map(|(o, _, _)| o)))
            .flatten();
        for (object, _, _) in &group {
            if let Some(mut span) = rtl_span(object, &mut fonts) {
                span.cluster = cluster;
                spans.insert(object.id(), span);
            }
        }
    }
    spans
}

/// The box around the objects' bounds, y up.
fn union_bounds<'a, 'p: 'a, 'l: 'a>(
    objects: impl Iterator<Item = &'a PageObject<'p, 'l>>,
) -> Option<RectF> {
    objects.filter_map(|o| o.bounds()).reduce(|a, b| RectF {
        left: a.left.min(b.left),
        top: a.top.max(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.min(b.bottom),
    })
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
        cluster: None,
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
