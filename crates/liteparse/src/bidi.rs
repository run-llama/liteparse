//! Minimal bidirectional-text helpers.
//!
//! PDF content streams store right-to-left text in *logical* order already —
//! a correctly generated Hebrew/Arabic PDF places the first logical character
//! at the highest x and advances leftward, and PDFium hands the characters back
//! in that same stream order. So liteparse never needs to reverse characters;
//! what it does need is to stop assuming that "left to right on the page" means
//! "first to last in reading order".
//!
//! Two places care:
//!   * `extract` measures inter-character gaps along the writing direction
//!     (see `SegmentBuilder::gap_to`), so RTL runs are not sheared into
//!     fragments by the line-change heuristics.
//!   * line assembly concatenates a line's items in reading order, which for an
//!     RTL line runs right-to-left across the page ([`reading_order`]).

/// Strong right-to-left character (Unicode bidi class R or AL). Covers Hebrew,
/// Arabic, Syriac, Thaana, N'Ko, Samaritan, Mandaic, Adlam and the Arabic
/// presentation-form blocks that subset fonts commonly map to, but not
/// Arabic-Indic and Persian digits ([`is_arabic_digit`]): numbers run left to
/// right in right-to-left text ("۱۴۰۴/۸/۱۳"), as in any other.
pub(crate) fn is_rtl_char(c: char) -> bool {
    !is_arabic_digit(c)
        && matches!(c as u32,
            0x0590..=0x05FF   // Hebrew
            | 0x0600..=0x07BF // Arabic, Syriac, Thaana, N'Ko
            | 0x0800..=0x089F // Samaritan, Mandaic, Syriac Supplement, Arabic Extended-B
            | 0x08A0..=0x08FF // Arabic Extended-A
            | 0xFB1D..=0xFDFF // Hebrew/Arabic presentation forms A
            | 0xFE70..=0xFEFF // Arabic presentation forms B
            | 0x10800..=0x10FFF // Cypriot..Old Hungarian etc.
            | 0x1E800..=0x1EFFF // Mende Kikakui, Adlam, Arabic Math
        )
}

/// Arabic-Indic (U+0660..U+0669) and Persian (U+06F0..U+06F9) digits, and the Arabic percent
/// sign and decimal and thousands separators (U+066A..U+066C).
pub(crate) fn is_arabic_digit(c: char) -> bool {
    matches!(c as u32, 0x0660..=0x066C | 0x06F0..=0x06F9)
}

/// Chars of the Arabic blocks whose bidi class is weak or neutral (AN, EN, ET, CS, ON): the
/// digits and number signs, the percent and per-mille signs, the Arabic comma, and a few
/// religious and poetic signs. They are not letters of a word.
pub(crate) fn is_arabic_weak(c: char) -> bool {
    matches!(c as u32,
        0x0600..=0x0607 | 0x0609..=0x060A | 0x060C | 0x060E..=0x060F | 0x0660..=0x066C
        | 0x06DD..=0x06DE | 0x06E9 | 0x06F0..=0x06F9 | 0x0890..=0x0891 | 0x08E2)
}

/// Strong left-to-right character. Deliberately *not* the complement of
/// [`is_rtl_char`]: digits, punctuation and whitespace are bidi-neutral and
/// must not vote on a line's base direction, or every "12.34 SAR" amount on an
/// Arabic invoice would drag its line back to LTR.
fn is_strong_ltr_char(c: char) -> bool {
    c.is_alphabetic() && !is_rtl_char(c)
}

/// Base direction of a run of characters, decided by majority of
/// strong-direction characters. Neutral-only text (pure numbers, punctuation)
/// is LTR, which keeps every left-to-right document on exactly the path it took
/// before.
fn is_rtl_chars(chars: impl Iterator<Item = char>) -> bool {
    let mut rtl = 0usize;
    let mut ltr = 0usize;
    for c in chars {
        if is_rtl_char(c) {
            rtl += 1;
        } else if is_strong_ltr_char(c) {
            ltr += 1;
        }
    }
    rtl > ltr
}

/// Base direction of a line of text. See [`is_rtl_chars`].
pub(crate) fn is_rtl_text(s: &str) -> bool {
    !s.is_ascii() && is_rtl_chars(s.chars())
}

/// Base direction of a line still held as separate pieces, without joining
/// them first — line assembly needs the direction *before* it picks a join
/// order, and the pieces can be numerous.
///
/// Every RTL character is non-ASCII, so a line whose pieces are all ASCII has
/// an RTL count of zero and cannot be RTL whatever its LTR count. `is_ascii` is
/// a byte-wise scan rather than per-`char` classification, which keeps this off
/// the hot path for left-to-right documents — the overwhelmingly common case.
pub(crate) fn is_rtl_pieces<'a>(pieces: impl IntoIterator<Item = &'a str> + Clone) -> bool {
    if pieces.clone().into_iter().all(|p| p.is_ascii()) {
        return false;
    }
    is_rtl_chars(pieces.into_iter().flat_map(str::chars))
}

/// One piece of a line: its text and where it stands.
#[derive(Clone, Copy)]
pub(crate) struct Piece<'a> {
    pub text: &'a str,
    pub left: f32,
    pub right: f32,
    /// line height, the scale gaps are judged by
    pub height: f32,
}

impl<'a> Piece<'a> {
    pub(crate) fn of(item: &'a crate::types::TextItem) -> Self {
        Piece {
            text: &item.text,
            left: item.x,
            right: item.x + item.width,
            height: item.height,
        }
    }
}

/// Whether text holds a right-to-left letter that is part of right-to-left text. A font with a
/// broken mapping turns odd glyphs of a left-to-right page into Arabic letters, which then stand
/// against Latin letters, control characters or replacement characters ("Ǐ˛ƧƵ\u{3}ۋ\u{3}À");
/// those do not count. Neither does an accent without a letter (a TeX hook arrow decodes to
/// U+0592).
pub(crate) fn has_rtl_word(chars: impl IntoIterator<Item = char>) -> bool {
    let broken = |c: char| is_strong_ltr_char(c) || c.is_control() || c == '\u{FFFD}';
    let line_end = |c: char| matches!(c, '\r' | '\n' | '\t');
    let mut before_broken = false;
    // a right-to-left letter whose left neighbour is fine, waiting for its right one
    let mut open = false;
    for c in chars {
        let is_broken = broken(c) && !line_end(c);
        if open && !is_broken {
            return true;
        }
        open = is_rtl_char(c) && c.is_alphabetic() && !before_broken;
        before_broken = is_broken;
    }
    open
}

/// Direction of one piece by its strong characters; None for digits and punctuation.
pub(crate) fn piece_rtl(s: &str) -> Option<bool> {
    s.chars()
        .any(|c| is_rtl_char(c) || is_strong_ltr_char(c))
        .then(|| is_rtl_text(s))
}

/// The reading order of a line's pieces, given sorted by x: indices into `pieces`, each with
/// whether it stands in a run that reads against the line's base direction `rtl`.
///
/// Pieces follow the base direction, except that a run of pieces of the other direction (with
/// the digits and punctuation between them) keeps its own: "Microsoft" "Excel" in an Arabic
/// line, two Arabic words in an English one. Digits at a run's edge follow the base direction,
/// so an Arabic amount reads "75.00 SAR". A run holds words of one phrase: it ends at a gap
/// wider than the line is high, so the cells of a table row always follow the base direction.
pub(crate) fn reading_order(pieces: &[Piece], rtl: bool) -> Vec<(usize, bool)> {
    let mut order: Vec<(usize, bool)> = (0..pieces.len()).map(|i| (i, false)).collect();
    if rtl {
        order.reverse();
    }
    if pieces.iter().all(|p| p.text.is_ascii()) && !rtl {
        return order;
    }
    let near = |a: usize, b: usize| {
        let (l, r) = (&pieces[a.min(b)], &pieces[a.max(b)]);
        r.left - l.right <= l.height.max(r.height)
    };
    let against: Vec<Option<bool>> = order
        .iter()
        .map(|&(i, _)| piece_rtl(pieces[i].text).map(|d| d != rtl))
        .collect();
    let mut start = 0;
    while start < order.len() {
        if against[start] != Some(true) {
            start += 1;
            continue;
        }
        let mut last = start;
        let mut next = start + 1;
        while next < order.len()
            && against[next] != Some(false)
            && near(order[next - 1].0, order[next].0)
        {
            if against[next] == Some(true) {
                last = next;
            }
            next += 1;
        }
        order[start..=last].reverse();
        order[start..=last].iter_mut().for_each(|o| o.1 = true);
        start = last + 1;
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reading order of `(text, gap to the next piece)`, listed left to right, 10pt high.
    fn read(line: &[(&str, f32)]) -> Vec<String> {
        let mut x = 0.0;
        let pieces: Vec<Piece> = line
            .iter()
            .map(|&(text, gap)| {
                let left = x;
                x += 20.0 + gap;
                Piece {
                    text,
                    left,
                    right: left + 20.0,
                    height: 10.0,
                }
            })
            .collect();
        reading_order(&pieces, is_rtl_pieces(pieces.iter().map(|p| p.text)))
            .into_iter()
            .map(|(i, _)| pieces[i].text.to_string())
            .collect()
    }

    #[test]
    fn pieces_read_in_the_line_direction() {
        assert_eq!(
            read(&[
                ("SAR", 3.0),
                ("75.00", 3.0),
                (":", 0.0),
                ("الفرعي", 3.0),
                ("المجموع", 0.0)
            ]),
            ["المجموع", "الفرعي", ":", "75.00", "SAR"]
        );
        assert_eq!(
            read(&[("Total", 3.0), ("due", 3.0), ("75.00", 3.0), ("SAR", 0.0)]),
            ["Total", "due", "75.00", "SAR"]
        );
    }

    #[test]
    fn embedded_runs_keep_their_own_direction() {
        // Latin in an Arabic line
        assert_eq!(
            read(&[
                ("سنة", 3.0),
                ("Microsoft", 3.0),
                ("Excel", 3.0),
                ("استعمل النظام", 0.0)
            ]),
            ["استعمل النظام", "Microsoft", "Excel", "سنة"]
        );
        // Arabic in an English line
        assert_eq!(
            read(&[
                ("Application", 3.0),
                ("Form", 3.0),
                ("طلب", 3.0),
                ("استمارة", 0.0)
            ]),
            ["Application", "Form", "استمارة", "طلب"]
        );
    }

    #[test]
    fn stray_letters_of_a_broken_font_are_not_rtl_text() {
        let has = |s: &str| has_rtl_word(s.chars());
        assert!(has("Total المجموع"));
        assert!(has("نص"));
        assert!(has("a و b"));
        assert!(has("المجموع\r\n"));
        assert!(!has("\u{1cf}\u{2db}\u{1a7}\u{3}\u{6cb}\u{3}\u{c0}\u{1b5}"));
        assert!(!has("\u{1ff}\u{629}\u{3}"));
        assert!(!has("(C) \u{592} H"));
        assert!(!has("Total due 75.00"));
    }

    #[test]
    fn a_column_gap_ends_a_run() {
        // two Latin cells of an Arabic row: the row reads right to left
        assert_eq!(
            read(&[
                ("Riyadh", 60.0),
                ("Omar", 60.0),
                ("اسم الموظف والمدينة", 0.0)
            ]),
            ["اسم الموظف والمدينة", "Omar", "Riyadh"]
        );
    }

    #[test]
    fn strong_direction_classification() {
        assert!(is_rtl_char('\u{05DE}')); // Hebrew mem
        assert!(is_rtl_char('\u{0642}')); // Arabic qaf
        assert!(!is_rtl_char('A'));
        assert!(!is_rtl_char('7'));
        // Arabic-Indic and Persian digits run left to right like any number
        assert!(!is_rtl_char('\u{0664}'));
        assert!(!is_rtl_char('\u{06F4}'));
        assert!(!is_rtl_char('\u{066B}'));
        // the Arabic comma is a word's neighbour, not one of its letters
        assert!(is_arabic_weak('\u{060C}') && !is_arabic_weak('\u{0642}'));
        // Digits and punctuation are neutral, not strong LTR.
        assert!(!is_strong_ltr_char('7'));
        assert!(!is_strong_ltr_char('.'));
        assert!(is_strong_ltr_char('A'));
    }

    #[test]
    fn line_direction_ignores_neutrals() {
        // An Arabic label with a Latin currency code and an amount stays RTL:
        // the digits must not outvote the letters.
        assert!(is_rtl_text("المجموع الفرعي: 75.00"));
        assert!(is_rtl_text("סך הכל 12.34"));
        // A Latin line with a stray Hebrew word stays LTR.
        assert!(!is_rtl_text("Total due 87.75 ILS"));
        // Neutral-only lines stay LTR so LTR documents are untouched.
        assert!(!is_rtl_text("2026-07-27 10:30"));
        assert!(!is_rtl_text(""));
    }

    #[test]
    fn ascii_fast_path_agrees_with_full_scan() {
        // The `is_ascii` short-circuit must be an optimization only: for any
        // input it has to return exactly what the per-char scan would.
        for s in [
            "",
            "Total due 87.75 ILS",
            "2026-07-27",
            "!@#$%^&*()",
            "\u{05DE}\u{05E1}",
            "mixed \u{0642} latin",
            "caf\u{e9} na\u{ef}ve",
        ] {
            assert_eq!(is_rtl_text(s), is_rtl_chars(s.chars()), "mismatch on {s:?}");
            assert_eq!(is_rtl_pieces([s]), is_rtl_chars(s.chars()));
        }
        // Split across pieces, where no single piece is decisive.
        assert_eq!(
            is_rtl_pieces(["12.34 ", "\u{05DE}\u{05E1}\u{05E2}"]),
            is_rtl_chars("12.34 \u{05DE}\u{05E1}\u{05E2}".chars())
        );
    }

    #[test]
    fn currency_code_does_not_flip_short_rtl_line() {
        // "USD" is 3 strong LTR chars; the Hebrew must still win.
        assert!(is_rtl_text("סך הכל לתשלום 87.75 ILS"));
    }
}
