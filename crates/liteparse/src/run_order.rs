//! Left-to-right runs inside right-to-left lines.
//!
//! PDFium guesses the reading order of a line that mixes directions from its words' boxes and,
//! in a right-to-left line, hands the words of a Latin run over back to front: "Microsoft Office
//! 365" comes as "365", "Office", "Microsoft", and "Windows 11" as "11", "Windows". Boxes alone
//! cannot undo that ("11 Windows" is laid out the same way), but the document can: a producer
//! that lays out bidirectional text draws each run of one direction as one text object. So a
//! text object that holds Latin letters and no right-to-left ones, drawn left to right, reads in
//! the order it is drawn, and PDFium's order inside it is dropped.
//!
//! The order *between* objects says nothing: Chrome draws a right-to-left line from its left end
//! and LibreOffice from its right. Projection orders those by direction (`bidi::reading_order`).

use std::collections::HashSet;

use pdfium::TextPage;

use crate::actual_text::Step;
use crate::bidi::{has_rtl_word, is_rtl_char};

/// A gap this wide between two letters of a run is a space, as a share of the type size, where
/// PDFium's own space was lost with its order.
const SPACE_EM: f32 = 0.2;

/// Text objects end to end within this share of the type size are one run: Chrome cuts a run
/// where it kerns ("Windows 1", "1", which overlap by 0.07 em in Arial).
const ABUT_EM: f32 = 0.12;

struct Glyph {
    index: i32,
    object: usize,
    /// pen position the glyph is drawn at
    x: f32,
    right: f32,
    baseline: f32,
    size: f32,
    letter: bool,
    word: bool,
}

/// Put the chars of each scrambled left-to-right run back in the order they are drawn in, and
/// set each such run apart as items of its own. None when the page has no such run.
/// `steps` is the order the page is read in so far, None for PDFium's own.
pub(crate) fn drawn_order(text_page: &TextPage, steps: Option<&[Step]>) -> Option<Vec<Step>> {
    let chars = (0..text_page.char_count())
        .filter_map(|i| char::from_u32(text_page.char_at_unchecked(i).unicode()));
    if !has_rtl_word(chars) {
        return None;
    }
    let len = steps.map_or(text_page.char_count() as usize, <[Step]>::len);
    let step = |k: usize| steps.map_or(Step::Char(k as i32), |s| s[k]);
    // Objects that draw right-to-left letters, whose punctuation and digits are theirs. A font
    // with a broken mapping even has Latin letters inside its right-to-left words.
    let rtl_objects: HashSet<usize> = (0..text_page.char_count())
        .map(|i| text_page.char_at_unchecked(i))
        .filter(|c| char::from_u32(c.unicode()).is_some_and(is_rtl_char))
        .filter_map(|c| c.object_id())
        .collect();
    let mut out: Option<Vec<Step>> = None;
    let mut glyphs: Vec<Glyph> = Vec::new();
    // steps before `copied` are in `out` (once there is one)
    let mut copied = 0;
    // the first and one past the last step of the stretch in `glyphs`
    let (mut start, mut end) = (0, 0);
    for k in 0..=len {
        let glyph = (k < len)
            .then(|| read(text_page, step(k), &rtl_objects))
            .flatten();
        match glyph {
            Some(Read::Space) => continue,
            Some(Read::Glyph(g)) => {
                if glyphs.is_empty() {
                    start = k;
                }
                end = k + 1;
                glyphs.push(g);
                continue;
            }
            // right-to-left text, a line break or the end of the page ends the stretch
            None => {}
        }
        let rtl_follows = k < len && rtl_to_the_right(text_page, step(k), &glyphs, &rtl_objects);
        if let Some(runs) = reordered(std::mem::take(&mut glyphs)) {
            let out = out.get_or_insert_with(Vec::new);
            out.extend((copied..start).map(step));
            out.extend(runs);
            copied = end;
        } else if rtl_follows {
            let out = out.get_or_insert_with(Vec::new);
            out.extend((copied..k).map(step));
            out.push(Step::Break);
            copied = k;
        }
    }
    let mut out = out?;
    out.extend((copied..len).map(step));
    Some(out)
}

/// Whether `step` is a right-to-left letter that carries on a line to the right of the
/// left-to-right stretch `before` it. PDFium reads such a line left to right and may hand its
/// right-to-left words over letter by letter in that order ("HP" then "طابعة" back to front). A
/// word in an item of its own is turned back when extraction finishes the item, one at the tail
/// of a Latin item is not.
fn rtl_to_the_right(
    text_page: &TextPage,
    step: Step,
    before: &[Glyph],
    rtl_objects: &HashSet<usize>,
) -> bool {
    let (Step::Char(index), Some(last)) = (step, before.last()) else {
        return false;
    };
    let c = text_page.char_at_unchecked(index);
    c.object_id().is_some_and(|o| rtl_objects.contains(&o))
        && c.origin().is_some_and(|(x, y)| {
            x as f32 >= last.x && (y as f32 - last.baseline).abs() <= 0.5 * last.size
        })
}

enum Read {
    Glyph(Glyph),
    Space,
}

/// One step as part of a stretch without right-to-left text; None for what ends a stretch.
fn read(text_page: &TextPage, step: Step, rtl_objects: &HashSet<usize>) -> Option<Read> {
    let index = match step {
        Step::Char(index) => index,
        Step::Space => return Some(Read::Space),
        Step::Break => return None,
    };
    let c = text_page.char_at_unchecked(index);
    let ch = char::from_u32(c.unicode());
    if matches!(ch, Some(' ' | '\u{A0}')) {
        return Some(Read::Space);
    }
    if c.is_generated() || ch.is_some_and(is_rtl_char) || c.angle().abs() > 0.01 {
        return None;
    }
    let object = c.object_id().filter(|o| !rtl_objects.contains(o))?;
    let (x, y) = c.origin()?;
    let b = c.loose_char_box()?;
    Some(Read::Glyph(Glyph {
        index,
        object,
        x: x as f32,
        right: b.right,
        baseline: y as f32,
        size: (b.top - b.bottom).abs(),
        letter: ch.is_some_and(char::is_alphabetic),
        word: ch.is_some_and(char::is_alphanumeric),
    }))
}

/// A stretch of glyphs without right-to-left text, with each scrambled run in it put in drawing
/// order; None when no run is scrambled. Runs keep the order PDFium gave them.
fn reordered(glyphs: Vec<Glyph>) -> Option<Vec<Step>> {
    // the glyphs one object draws, or several that touch end to end
    let mut runs: Vec<Vec<Glyph>> = Vec::new();
    for g in glyphs {
        let same_run = |run: &Vec<Glyph>| {
            let size = g.size.max(run[0].size);
            let abuts = |a: f32, b: f32| (a - b).abs() <= ABUT_EM * size;
            (g.baseline - run[0].baseline).abs() <= 0.2 * size
                && run.iter().any(|r| {
                    // punctuation at the end of a run is placed by the line, not the run
                    r.object == g.object
                        || (r.word && g.word && (abuts(g.x, r.right) || abuts(g.right, r.x)))
                })
        };
        match runs.last_mut() {
            Some(run) if same_run(run) => run.push(g),
            _ => runs.push(vec![g]),
        }
    }
    let scrambled =
        |run: &[Glyph]| run.iter().any(|g| g.letter) && run.windows(2).any(|w| w[1].x < w[0].x);
    // PDFium takes some runs apart mid-object ("1", "1", "Windows "): join neighbours one
    // object draws
    let mut joined: Vec<Vec<Glyph>> = Vec::new();
    for run in runs {
        match joined.last_mut() {
            Some(last)
                if last
                    .iter()
                    .any(|a| run.iter().any(|b| a.object == b.object)) =>
            {
                last.extend(run)
            }
            _ => joined.push(run),
        }
    }
    if !joined.iter().any(|r| scrambled(r)) {
        return None;
    }
    let mut steps = Vec::new();
    for mut run in joined {
        let size = run.iter().map(|g| g.size).fold(0.0, f32::max);
        // stable: the chars of one ligature share a position
        if scrambled(&run) {
            run.sort_by(|a, b| a.x.total_cmp(&b.x));
        }
        steps.push(Step::Break);
        for (k, g) in run.iter().enumerate() {
            if k > 0 && g.x - run[k - 1].right > SPACE_EM * size {
                steps.push(Step::Space);
            }
            steps.push(Step::Char(g.index));
        }
    }
    steps.push(Step::Break);
    Some(steps)
}
