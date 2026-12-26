use crate::types::{Anchor, ProjectedLine};

use super::inline::{
    SpanStyle, line_all_bold, line_starts_bold, line_uniform_style, render_line_inline,
};

/// Multiplier on line height used as the paragraph-break threshold.
const PARAGRAPH_GAP_MULTIPLIER: f32 = 1.5;

/// How much wider than the paragraph's own line spacing a gap must be, as a
/// multiple of line height, to separate paragraphs after a finished sentence.
const PARAGRAPH_EXTRA_GAP_RATIO: f32 = 0.35;

/// Tolerance for treating two font sizes as "the same" when grouping
/// paragraph lines, when at least one side falls back to a bbox-height
/// estimate. Set above descender-driven jitter (~1pt) but below a
/// 12→14pt section-heading step that often follows a smaller caption
/// line with the same bold style.
const FONT_SIZE_PARAGRAPH_TOLERANCE: f32 = 1.5;
/// Tolerance when both lines report real Tf-set sizes. Tight, so a
/// 12pt-bold caption line directly above a 14pt-bold section heading
/// doesn't accidentally merge them into a single paragraph that swallows
/// the heading.
const FONT_SIZE_PARAGRAPH_TOLERANCE_REAL: f32 = 0.5;

/// Pick the right size-equality tolerance depending on whether either
/// side has an estimated (jitter-prone) font size.
/// Largest font-size ratio a mid-sentence line break may span within one paragraph.
const MID_SENTENCE_SIZE_RATIO: f32 = 1.35;

/// The previous line breaks mid-sentence (no terminal punctuation) and the next starts lowercase.
fn runs_on(prev: &ProjectedLine, cur: &ProjectedLine) -> bool {
    let ends_open = !prev.text.trim_end().ends_with(|c: char| {
        matches!(
            c,
            '.' | '!'
                | '?'
                | ':'
                | ';'
                | '\u{201d}'
                | '"'
                | ')'
                | ']'
                | '\u{3002}'
                | '\u{300f}'
                | '\u{300d}'
        )
    });
    let starts_lower = cur
        .text
        .trim_start()
        .chars()
        .next()
        .is_some_and(|c| c.is_lowercase());
    ends_open && starts_lower
}

/// True when `text` ends with a spaced dash (` -`, ` –`, ` —`) introducing a
/// continuation on the next line (e.g. a bold amount at the end of a clause).
fn ends_open_dash(text: &str) -> bool {
    let t = text.trim_end();
    let mut chars = t.chars().rev();
    let Some(last) = chars.next() else {
        return false;
    };
    matches!(last, '-' | '\u{2013}' | '\u{2014}') && chars.next().is_some_and(|c| c.is_whitespace())
}

/// True when `text` begins with a multi-level dotted clause/section number
/// followed by a capitalized word (e.g. `22.1.1 USA Climbing...`, `1.4.2. Federal...`).
/// Requiring a capitalized/non-lowercase following token prevents decimal numbers
/// wrapping mid-sentence (e.g. `ChatGPT-` / `3.5 in November`) from triggering a
/// false clause break.
fn starts_with_clause_number(text: &str) -> bool {
    let t = text.trim_start();
    let mut parts = t.split_whitespace();
    let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
        return false;
    };
    if second.chars().next().is_some_and(|c| c.is_lowercase()) {
        return false;
    }
    let core = first.trim_end_matches('.');
    let mut segs = core.split('.');
    let mut count = 0usize;
    for seg in &mut segs {
        if seg.is_empty() || seg.len() > 4 || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// True when `text` begins with a bare 1-2 digit step number followed by a
/// capitalized word (e.g. `1 Place your Villager...`).
fn starts_with_step_number(text: &str) -> bool {
    let t = text.trim_start();
    let mut parts = t.split_whitespace();
    let (Some(first), Some(second)) = (parts.next(), parts.next()) else {
        return false;
    };
    (1..=2).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_digit())
        && second.chars().next().is_some_and(|c| c.is_uppercase())
}

fn font_size_paragraph_tolerance(prev: &ProjectedLine, cur: &ProjectedLine) -> f32 {
    if prev.font_size_is_estimated || cur.font_size_is_estimated {
        FONT_SIZE_PARAGRAPH_TOLERANCE
    } else {
        FONT_SIZE_PARAGRAPH_TOLERANCE_REAL
    }
}

/// Tolerance in points for treating two indent positions as "the same column".
const INDENT_TOLERANCE: f32 = 6.0;

/// Collapse runs of whitespace into single spaces. The projected text from
/// `projection.rs` pads with column-alignment spaces (e.g. `for    instance`)
/// which look fine as a layout grid but are wrong for prose.
pub(super) fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// True when `text` ends with a mid-word soft hyphen — a trailing `-` whose
/// preceding character is a letter. Distinguishes a wrapped word (`architec-`)
/// from a dangling list marker (`-`) or a numeric range (`5-`), neither of
/// which should be rejoined. Unicode-aware, so accented stems (`café-`)
/// qualify. Trims trailing whitespace first.
///
/// Single source of truth for the "ends open on a hyphen" test; the heading
/// continuation guard, region stitching, and block joining all key off this.
/// (Note: `stitch_regions` has an unrelated local `ends_open` that tests
/// sentence-terminal punctuation — different concept, hence the distinct name.)
pub(super) fn ends_hyphenated(text: &str) -> bool {
    let t = text.trim_end();
    t.ends_with('-') && t.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic())
}

/// True when `text` ends with a hyphen attached to a letter or digit (`architec-`,
/// `pyridine-3-`, `Billion-`): the token continues on the next line. A detached ` -`
/// (a dash, a list marker) does not.
pub(super) fn ends_open_hyphen(text: &str) -> bool {
    let t = text.trim_end();
    t.ends_with('-') && t.chars().rev().nth(1).is_some_and(|c| c.is_alphanumeric())
}

/// A token broken over a line end (`…pyridine-3-` / `carbonitrile 4a …`): `prev` ends in an
/// attached hyphen and `cur` starts lowercase, in the same region, no more than two line
/// heights below. The token joins whatever the indent or gap says about paragraphs, since
/// a break there would split one word or identifier into two.
pub(super) fn continues_hyphen_wrap(prev: &ProjectedLine, cur: &ProjectedLine) -> bool {
    if !ends_open_hyphen(&prev.text) || prev.region_path != cur.region_path {
        return false;
    }
    if !cur
        .text
        .trim_start()
        .chars()
        .next()
        .is_some_and(|c| c.is_lowercase())
    {
        return false;
    }
    let gap = cur.bbox.y - (prev.bbox.y + prev.bbox.height);
    let line_height = prev.bbox.height.max(cur.bbox.height).max(1.0);
    (-0.5 * line_height..=2.0 * line_height).contains(&gap)
}

/// True when `text` ends a sentence: its last non-space character (ignoring a
/// trailing closing quote / bracket) is `.`, `!`, or `?`. The heading
/// lowercase-continuation guard uses the negation — a previous line that does
/// *not* end a sentence is an open clause that a following lowercase line
/// continues, even when its left-edge indent defeats `continues_paragraph`
/// (centered short tail lines like "…journalistic or" → "scholarly works.").
pub(super) fn ends_sentence_final(text: &str) -> bool {
    let t = text
        .trim_end()
        .trim_end_matches(['"', '\'', ')', ']', '»', '”', '’']);
    t.chars()
        .next_back()
        .is_some_and(|c| matches!(c, '.' | '!' | '?'))
}

/// True when `prev` ends with a soft hyphen (see [`ends_hyphenated`]) and
/// `next` begins with a lowercase letter — the signal that a single word was
/// split across a line / block / region break and should be rejoined with the
/// hyphen dropped and no separator (`architec-` + `ture` → `architecture`). A
/// capitalized continuation (`well-` + `Known`) is left as a real compound.
pub(super) fn is_soft_hyphen_break(prev: &str, next: &str) -> bool {
    ends_hyphenated(prev)
        && next
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_lowercase())
}

/// Append `to_append` onto `prev`, de-hyphenating across the boundary. When
/// the boundary is a soft hyphen break (see [`is_soft_hyphen_break`], tested
/// against `check` — the plain text of the continuation), the trailing hyphen
/// is dropped and the text concatenated directly (`co-` + `operate` →
/// `cooperate`); otherwise the join is a single space.
///
/// `check` and `to_append` are separate so a caller tracking a styled `inline`
/// representation can test the condition against the raw text while appending
/// the inline-rendered chunk. Plain-text callers pass the same string twice.
pub(super) fn dehyphenate_join(prev: &mut String, check: &str, to_append: &str) {
    if check.is_empty() {
        return;
    }
    if prev.is_empty() {
        prev.push_str(to_append);
        return;
    }
    if is_soft_hyphen_break(prev, check) {
        while prev.ends_with(|c: char| c.is_whitespace()) {
            prev.pop();
        }
        prev.pop(); // the soft hyphen
        prev.push_str(to_append.trim_start());
    } else if ends_open_hyphen(prev) {
        // a hard hyphen at the break (`pyridine-3-` + `carbonitrile`, `well-` + `Known`): one
        // token, hyphen kept, no space
        while prev.ends_with(|c: char| c.is_whitespace()) {
            prev.pop();
        }
        prev.push_str(to_append.trim_start());
    } else {
        prev.push(' ');
        prev.push_str(to_append);
    }
}

/// Decide whether `cur` is a wrapped continuation of a heading line `prev`.
/// Looser than `continues_paragraph`: drops the indent-shift check, because
/// a centered wrapped heading has shifting left edges by line (the second
/// line is shorter, so its left edge is further right than the first), and
/// the projection's anchor classifier often labels short heading lines as
/// `Anchor::Left` rather than `Anchor::Center` since they don't anchor to a
/// column-center cluster. Without this relaxation, multi-line wrapped
/// headings like `# Author's Note to the` + `# 2021 Edition` fail the
/// merge check and emit as two separate `#` blocks.
pub(super) fn continues_heading(prev: &ProjectedLine, cur: &ProjectedLine) -> bool {
    let centered_mismatch = (prev.anchor == Anchor::Center) ^ (cur.anchor == Anchor::Center);
    if centered_mismatch {
        return false;
    }
    if (prev.dominant_font_size - cur.dominant_font_size).abs()
        > font_size_paragraph_tolerance(prev, cur)
    {
        return false;
    }
    if let (Some(p), Some(c)) = (line_uniform_style(prev), line_uniform_style(cur))
        && p.bold != c.bold
    {
        return false;
    }
    if line_all_bold(prev) != line_all_bold(cur) {
        return false;
    }
    if prev.region_path != cur.region_path {
        return false;
    }
    let prev_bottom = prev.bbox.y + prev.bbox.height;
    let gap = cur.bbox.y - prev_bottom;
    let line_height = prev.bbox.height.max(cur.bbox.height).max(1.0);
    gap <= line_height * PARAGRAPH_GAP_MULTIPLIER
}

/// Decide whether `cur` continues the paragraph started by `prev`.
pub(super) fn continues_paragraph(prev: &ProjectedLine, cur: &ProjectedLine) -> bool {
    paragraph_flow(prev, cur, false)
}

/// List-item continuation: like `continues_paragraph`, but tolerant of a
/// hanging indent. A wrapped list-item body commonly aligns under the marker's
/// *text* — i.e. indented to the right of the marker line — which
/// `continues_paragraph` would read as a new indented block.
pub(super) fn continues_list_item(prev: &ProjectedLine, cur: &ProjectedLine) -> bool {
    paragraph_flow(prev, cur, true)
}

fn paragraph_flow(prev: &ProjectedLine, cur: &ProjectedLine, allow_hanging_indent: bool) -> bool {
    // Anchor only signals a paragraph break when one of the lines is clearly
    // centered while the other isn't — justified prose routinely alternates
    // between Left / Right / Floating dominant anchors as line widths flex,
    // and treating those as paragraph breaks shreds normal text.
    let centered_mismatch = (prev.anchor == Anchor::Center) ^ (cur.anchor == Anchor::Center);
    if centered_mismatch {
        return false;
    }
    // A sentence that clearly runs on (no terminal punctuation, next line lowercase) within one region tolerates a
    // size jump of up to MID_SENTENCE_SIZE_RATIO: OCR text layers fit each line's font size separately, so one
    // paragraph reads 12.4 / 9.9 / 12.4 pt and the size check alone broke it after every line. A real heading
    // rarely ends mid-sentence with a lowercase line below it.
    let size_jump = (prev.dominant_font_size - cur.dominant_font_size).abs()
        > font_size_paragraph_tolerance(prev, cur);
    if size_jump {
        let (a, b) = (prev.dominant_font_size, cur.dominant_font_size);
        let ratio = a.max(b) / a.min(b).max(0.1);
        if !(prev.region_path == cur.region_path
            && ratio <= MID_SENTENCE_SIZE_RATIO
            && runs_on(prev, cur))
        {
            return false;
        }
    }
    let prev_bottom = prev.bbox.y + prev.bbox.height;
    let gap = cur.bbox.y - prev_bottom;
    let line_height = prev.bbox.height.max(cur.bbox.height).max(1.0);
    let tight_same_region = prev.region_path == cur.region_path && gap <= line_height * 0.6;
    let bold_runs_on = tight_same_region
        && (runs_on(prev, cur) || (ends_open_dash(&prev.text) && !ends_sentence_final(&prev.text)));

    // Uniform-bold ↔ non-bold transition is a paragraph break. Catches
    // body-size headings that share font size with the surrounding prose but
    // are emitted in a bold variant (e.g. Brill-Bold over Brill-Roman). Both
    // sides must have a uniform style for this to fire; mid-line emphasis
    // (None style) falls through to the gap/indent checks so prose with
    // mid-paragraph bold spans doesn't get fragmented. Exempt tight
    // mid-sentence continuations (e.g. a bold step lead-in wrapping onto a
    // lowercase regular line, or an open-dash clause ending in a bold value).
    if !bold_runs_on
        && let (Some(p), Some(c)) = (line_uniform_style(prev), line_uniform_style(cur))
        && p.bold != c.bold
    {
        return false;
    }
    // Same intent, but italic-tolerant: an all-bold line (which may mix bold
    // and bold-italic spans, so `line_uniform_style` yields None) adjacent to
    // a non-all-bold line is a paragraph break. Catches a bold section heading
    // hugging the body paragraph below it.
    let current_all_bold = line_all_bold(cur);
    if !bold_runs_on && line_all_bold(prev) != current_all_bold {
        return false;
    }
    if prev.region_path != cur.region_path {
        // Cross-region continuation: the same paragraph can wrap from the
        // bottom of one column into the top of the next. Only bridge regions
        // when the previous line clearly breaks mid-sentence (no terminal
        // punctuation) AND the next line starts with a lowercase letter — a
        // strict signal that catches the column-wrap case while rejecting
        // unrelated paragraphs that happen to sit in adjacent leaves.
        let prev_trim = prev.text.trim_end();
        let ends_open = !prev_trim.ends_with(|c: char| {
            matches!(
                c,
                '.' | '!' | '?' | ':' | ';' | '”' | '"' | ')' | ']' | '。' | '』' | '」'
            )
        });
        let starts_lower = cur
            .text
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_lowercase());
        return ends_open && starts_lower;
    }
    // A new multi-level numbered clause (e.g. `22.1.2 Each ...`) starts its
    // own paragraph after a completed sentence or an outdent from a hanging
    // continuation line (never splitting a hyphenated token like `ChatGPT-` / `3.5`).
    if !ends_open_hyphen(&prev.text)
        && starts_with_clause_number(&cur.text)
        && (ends_sentence_final(&prev.text) || cur.indent_x + INDENT_TOLERANCE < prev.indent_x)
    {
        return false;
    }
    if !allow_hanging_indent
        && (prev.indent_x - cur.indent_x).abs() > INDENT_TOLERANCE
        && cur.anchor == Anchor::Left
    {
        // Indent change on a left-aligned block usually means a new paragraph
        // (block-quote, list, indented passage, etc.). Allow first-line indent
        // by checking only when the *next* line shifts right relative to prev.
        // Exempt hanging-indent continuations of open clauses/steps (e.g.
        // `22.1.1 ... Collegiate` wrapping to indented `Qualification Series`).
        let hanging_continuation = tight_same_region
            && !ends_sentence_final(&prev.text)
            && !prev.text.trim_end().ends_with(':')
            && (runs_on(prev, cur)
                || starts_with_clause_number(&prev.text)
                || starts_with_step_number(&prev.text));
        if cur.indent_x > prev.indent_x + INDENT_TOLERANCE && !hanging_continuation {
            return false;
        }
    }
    // Vertical gap check.
    // A spaced, bold lead-in after a completed sentence begins a new definition.
    // Allow a small tolerance for platform-specific PDF font box measurements.
    if !allow_hanging_indent
        && !current_all_bold
        && gap > line_height * 0.95
        && ends_sentence_final(&prev.text)
        && line_starts_bold(cur)
    {
        return false;
    }
    gap <= line_height * PARAGRAPH_GAP_MULTIPLIER
}

/// Vertical gap between two consecutive lines of one region, or `None` when
/// they sit in different regions and the distance says nothing about spacing.
fn line_gap(prev: &ProjectedLine, cur: &ProjectedLine) -> Option<f32> {
    (prev.region_path == cur.region_path).then_some(cur.bbox.y - (prev.bbox.y + prev.bbox.height))
}

/// True when `cur` starts a new paragraph because the gap above it is clearly
/// wider than the spacing between the lines around it, even though it is under
/// the absolute limit in `paragraph_flow`. Comparing against the local spacing
/// keeps evenly double-spaced prose together.
///
/// The spacing comes from the running paragraph or, while that has only one
/// line, from `cur` and the line that continues it. With neither there is
/// nothing to compare against, so the lines stay together. The previous line
/// must end a sentence: a tall formula can also widen a gap mid-paragraph.
pub(super) fn starts_spaced_paragraph(
    accum: &ParaAccum,
    cur: &ProjectedLine,
    next: Option<&ProjectedLine>,
) -> bool {
    let prev = &accum.last;
    if !ends_sentence_final(&prev.text) {
        return false;
    }
    let Some(gap) = line_gap(prev, cur) else {
        return false;
    };
    let usual_gap = accum.line_gap.or_else(|| {
        next.filter(|n| continues_paragraph(cur, n))
            .and_then(|n| line_gap(cur, n))
    });
    let line_height = prev.bbox.height.max(cur.bbox.height).max(1.0);
    usual_gap.is_some_and(|usual| gap > usual + line_height * PARAGRAPH_EXTRA_GAP_RATIO)
}

/// Paragraph accumulator state. We track two parallel representations of the
/// running paragraph text:
///
/// - `raw` — plain text (no emphasis markers). Used for the paragraph-uniform
///   shortcut: if every contributing line had the same uniform style, we wrap
///   the whole paragraph once with `wrap_emphasis(raw, …)` to avoid the
///   `**foo** **bar** **baz**` per-line noise.
/// - `inline` — per-line markdown with emphasis baked in via
///   `render_line_inline`. Used when the paragraph contains mid-line emphasis
///   shifts or lines with differing uniform styles.
///
/// `uniform` is `Some((bold, italic))` while every line so far has been a
/// uniformly-styled line sharing the same (bold, italic) flags, and `None` as
/// soon as that invariant breaks.
pub(super) struct ParaAccum {
    pub(super) raw: String,
    pub(super) inline: String,
    pub(super) last: ProjectedLine,
    pub(super) uniform: Option<(bool, bool)>,
    /// Widest gap between two lines folded in so far; `None` until there are two.
    pub(super) line_gap: Option<f32>,
    /// Union of every line folded into this paragraph, so the emitted block
    /// reports the whole band it covers rather than its last line.
    pub(super) bbox: Option<crate::types::Rect>,
    /// Source items of every line folded in, in reading order.
    pub(super) item_indices: Vec<usize>,
}

/// Append `next_line` to a paragraph accumulator. Maintains both the `raw` and
/// `inline` text representations and updates the running `uniform` flag.
/// De-hyphenation runs on the `raw` boundary; the `inline` boundary mirrors it
/// when the trailing char is still a literal `-` (i.e. the hyphen sits outside
/// any emphasis wrap — the common case).
pub(super) fn append_to_paragraph(accum: &mut ParaAccum, next_line: &ProjectedLine) {
    let next_raw = collapse_whitespace(next_line.text.trim());
    if next_raw.is_empty() {
        return;
    }
    let next_inline = render_line_inline(next_line);
    // Strike, underline, mono, and script have no block-level flag, so they can't use
    // the uniform raw-text fast path — drop to `None` to force the `inline` rendering.
    let next_uniform: Option<SpanStyle> = line_uniform_style(next_line)
        .filter(|s| !s.strike && !s.underline && !s.mono && !s.sup && !s.sub);

    crate::types::Rect::extend(&mut accum.bbox, &next_line.bbox);
    accum
        .item_indices
        .extend_from_slice(&next_line.span_item_indices);

    if accum.raw.is_empty() {
        accum.raw.push_str(&next_raw);
        accum.inline.push_str(&next_inline);
        accum.uniform = next_uniform.map(|s| (s.bold, s.italic));
        accum.last = next_line.clone();
        return;
    }

    if let Some(gap) = line_gap(&accum.last, next_line) {
        accum.line_gap = Some(accum.line_gap.map_or(gap, |widest| widest.max(gap)));
    }

    // Raw side de-hyphenates against its own boundary. The inline side keys off
    // the same raw lowercase test but checks *its own* trailing char: a hyphen
    // tucked inside an emphasis wrap ends in `*`/`` ` `` rather than `-`, so it
    // won't strip and falls through to a space join — exactly the prior
    // behavior, now via one helper.
    dehyphenate_join(&mut accum.raw, &next_raw, &next_raw);
    // the inline side first rejoins an emphasis run split at the line break ("*… Man-*" +
    // "*ager …*"), so the hyphen is at its seam again
    super::inline::append_inline_continuation(&mut accum.inline, &next_raw, &next_inline);

    // Maintain the running uniform-style flag.
    accum.uniform = match (accum.uniform, next_uniform) {
        (Some(cur), Some(s)) if cur == (s.bold, s.italic) => Some(cur),
        _ => None,
    };
    accum.last = next_line.clone();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown_layout::test_helpers::styled_line;

    #[test]
    fn spaced_bold_lead_in_tolerates_small_bbox_metric_variations() {
        let previous = styled_line(&[("Previous sentence.", 50.0, Some("Arial"))], 0.0, 12.0);
        let definition = |y| {
            styled_line(
                &[
                    ("Term.", 50.0, Some("Arial-Bold")),
                    (" explanation", 90.0, Some("Arial")),
                ],
                y,
                12.0,
            )
        };
        // PDFium reports the same nominal gap slightly below one box height
        // on some platforms. A normally spaced continuation must still join.
        assert!(!continues_paragraph(&previous, &definition(23.83)));
        assert!(continues_paragraph(&previous, &definition(14.0)));
        let open = styled_line(&[("Previous sentence", 50.0, Some("Arial"))], 0.0, 12.0);
        assert!(continues_paragraph(&open, &definition(23.83)));
    }

    #[test]
    fn dehyphenate_join_keeps_hard_hyphen_without_space() {
        let mut s = String::from("2-Chloro-5-ethyl-6-methylpyridine-3-");
        dehyphenate_join(&mut s, "carbonitrile 4a", "carbonitrile 4a");
        assert_eq!(s, "2-Chloro-5-ethyl-6-methylpyridine-3-carbonitrile 4a");
        let mut s = String::from("a well-");
        dehyphenate_join(&mut s, "Known case", "Known case");
        assert_eq!(s, "a well-Known case");
        let mut s = String::from("ranges 5 -");
        dehyphenate_join(&mut s, "10", "10");
        assert_eq!(s, "ranges 5 - 10");
    }

    #[test]
    fn dehyphenate_join_only_strips_before_lowercase() {
        let mut s = String::from("co-");
        dehyphenate_join(&mut s, "operate", "operate");
        assert_eq!(s, "cooperate");

        // a capitalized continuation is a real compound: the hyphen stays, with no space
        let mut s = String::from("Vitamin-");
        dehyphenate_join(&mut s, "A", "A");
        assert_eq!(s, "Vitamin-A");
    }

    #[test]
    fn bold_mid_sentence_and_hanging_clause_continue_paragraph() {
        // Bold step lead-in wrapping mid-sentence onto a hanging lowercase line.
        let l1 = styled_line(
            &[(
                "1 Place your Villager on a tile that has at least one",
                28.0,
                Some("CeraPro-Bold"),
            )],
            50.0,
            11.0,
        );
        let l2 = styled_line(
            &[("free segment.", 37.0, Some("CeraPro-Regular"))],
            62.0,
            11.0,
        );
        assert!(continues_paragraph(&l1, &l2));

        // Open-dash clause ending in a bold amount on the next line.
        let dash = styled_line(
            &[("13. Invoice - AC/DC Revival -", 70.0, Some("Times-Roman"))],
            100.0,
            12.0,
        );
        let amt = styled_line(&[("400 €.", 70.0, Some("Times-Bold"))], 114.0, 12.0);
        assert!(continues_paragraph(&dash, &amt));

        // Real bold heading above a capitalized body sentence still breaks.
        let h = styled_line(&[("Introduction", 50.0, Some("Arial-Bold"))], 50.0, 12.0);
        let b = styled_line(&[("The quick brown fox.", 50.0, Some("Arial"))], 64.0, 12.0);
        assert!(!continues_paragraph(&h, &b));

        // Multi-level numbered clause with hanging indent joins its wrap, and
        // breaks before the next numbered clause.
        let c1 = styled_line(
            &[(
                "22.1.1 USA Climbing shall organize the Collegiate",
                63.0,
                Some("Arial"),
            )],
            100.0,
            11.0,
        );
        let c1_wrap = styled_line(
            &[("Qualification Series competitions.", 99.0, Some("Arial"))],
            111.5,
            11.0,
        );
        let c2 = styled_line(
            &[(
                "22.1.2 Each Division should arrange events.",
                63.0,
                Some("Arial"),
            )],
            126.0,
            11.0,
        );
        assert!(continues_paragraph(&c1, &c1_wrap));
        assert!(!continues_paragraph(&c1_wrap, &c2));

        // Decimal version number wrapping after an open hyphen must not break.
        let hyp = styled_line(
            &[("Since OpenAI launched ChatGPT-", 70.0, Some("Times"))],
            100.0,
            10.0,
        );
        let dec = styled_line(
            &[("3.5 in November 2022.", 50.0, Some("Times"))],
            112.0,
            10.0,
        );
        assert!(continues_paragraph(&hyp, &dec));
    }
}
