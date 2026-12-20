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
//!     RTL line runs right-to-left across the page.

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum PieceDir {
    Rtl,
    Ltr,
    Neutral,
}

fn piece_dir(s: &str) -> PieceDir {
    let mut rtl = false;
    let mut ltr = false;
    for c in s.chars() {
        if is_rtl_char(c) {
            rtl = true;
        } else if is_strong_ltr_char(c) {
            ltr = true;
        }
    }
    match (rtl, ltr) {
        (true, true) => {
            if is_rtl_text(s) {
                PieceDir::Rtl
            } else {
                PieceDir::Ltr
            }
        }
        (true, false) => PieceDir::Rtl,
        (false, true) => PieceDir::Ltr,
        (false, false) => PieceDir::Neutral,
    }
}

/// Reorder pieces that are already sorted left-to-right by x into reading order.
///
/// A right-to-left line is read from the highest x, so the x-sorted slice is
/// reversed. Embedded left-to-right runs keep their own left-to-right order:
/// after the reverse, each strong-LTR run (with neutrals that sit between its
/// letters) is reversed back. Digits and punctuation stay where the reverse
/// placed them, which is the order an Arabic amount such as `75.00 SAR` is read.
pub(crate) fn reorder_x_sorted_reading_order<T>(items: &mut [T], text: impl Fn(&T) -> &str) {
    if items.len() < 2 || !is_rtl_pieces(items.iter().map(|item| text(item))) {
        return;
    }
    items.reverse();
    let dirs: Vec<PieceDir> = items.iter().map(|item| piece_dir(text(item))).collect();
    let mut i = 0;
    while i < items.len() {
        if dirs[i] != PieceDir::Ltr {
            i += 1;
            continue;
        }
        let start = i;
        let mut last_ltr = i;
        let mut j = i + 1;
        while j < items.len() && matches!(dirs[j], PieceDir::Ltr | PieceDir::Neutral) {
            if dirs[j] == PieceDir::Ltr {
                last_ltr = j;
            }
            j += 1;
        }
        items[start..=last_ltr].reverse();
        i = last_ltr + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn arabic_line_pieces_reorder_into_reading_order() {
        let mut invoice = ["SAR", "75.00", ":", "الفرعي", "المجموع"];
        reorder_x_sorted_reading_order(&mut invoice, |s| *s);
        assert_eq!(invoice, ["المجموع", "الفرعي", ":", "75.00", "SAR"]);

        let mut mixed = ["2020", "سنة", "Microsoft", "Excel", "استعمل النظام"];
        reorder_x_sorted_reading_order(&mut mixed, |s| *s);
        assert_eq!(
            mixed,
            ["استعمل النظام", "Microsoft", "Excel", "سنة", "2020"]
        );

        let mut latin = ["Total", "due", "75.00", "SAR"];
        reorder_x_sorted_reading_order(&mut latin, |s| *s);
        assert_eq!(latin, ["Total", "due", "75.00", "SAR"]);
    }
}
