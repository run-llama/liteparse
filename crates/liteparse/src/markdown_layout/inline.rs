use crate::projection::{is_bold_item, is_italic_item, is_mono_item, is_strike_item};
use crate::types::{ProjectedLine, TextItem};

use super::paragraphs::{collapse_whitespace, dehyphenate_join};

/// Per-span style flags used by the inline-emphasis renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SpanStyle {
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) mono: bool,
    pub(super) strike: bool,
    pub(super) underline: bool,
    pub(super) sup: bool,
    pub(super) sub: bool,
}

impl SpanStyle {
    pub(super) fn from_item(item: &TextItem) -> Self {
        SpanStyle {
            bold: is_bold_item(item),
            italic: is_italic_item(item),
            mono: is_mono_item(item),
            strike: is_strike_item(item),
            underline: item.underline,
            sup: item.sup,
            sub: item.sub,
        }
    }

    pub(super) fn is_plain(self) -> bool {
        !self.bold
            && !self.italic
            && !self.mono
            && !self.strike
            && !self.underline
            && !self.sup
            && !self.sub
    }
}

/// Escape characters that would otherwise be interpreted as markdown emphasis.
/// Deliberately narrow: only `*`, `_`, and backslash. Aggressive escaping
/// (`#`, `[`, backticks, etc.) breaks more output than it saves in practice.
/// An `_` between two letters or digits stays bare: CommonMark never reads an
/// intraword underscore as emphasis, and `snake_case`, `first_last@host.com`
/// or a URL path should survive verbatim (`mcc\_compliance` splits the token
/// for any consumer that doesn't unescape). Inline math (`$…$`, see
/// [`math_runs`]) passes through untouched.
pub fn escape_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (is_math, run) in math_runs(s) {
        if is_math {
            out.push_str(run);
            continue;
        }
        let chars: Vec<char> = run.chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            let intraword = c == '_'
                && i > 0
                && chars[i - 1].is_alphanumeric()
                && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
            match c {
                '\\' | '*' | '_' if !intraword => {
                    out.push('\\');
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
    }
    out
}

/// Split `s` into runs, flagging the `$…$` spans a renderer reads as inline
/// math under pandoc's `tex_math_dollars` rule: the opening `$` is followed
/// by a non-space, the closing `$` follows a non-space and isn't followed by
/// a digit (so "$5 to $10" stays text) unless the span is plainly LaTeX
/// (`\`, `^`, `_` or `{`: "$\mathbb{R}$3" from a split script). The math
/// pass (`tex_math`) emits its LaTeX this way, and it must reach the output
/// unescaped.
pub(crate) fn math_runs(s: &str) -> Vec<(bool, &str)> {
    let b = s.as_bytes();
    let mut runs = Vec::new();
    let (mut lit, mut i) = (0, 0);
    while i < b.len() {
        let opens = b[i] == b'$'
            && (i == 0 || b[i - 1] != b'\\')
            && b.get(i + 1)
                .is_some_and(|c| !c.is_ascii_whitespace() && *c != b'$');
        let close = opens
            .then(|| {
                let j = i + 1 + s[i + 1..].find('$')?;
                let latex = s[i + 1..j].contains(['\\', '^', '_', '{']);
                let ok = !b[j - 1].is_ascii_whitespace()
                    && b[j - 1] != b'\\'
                    && (latex || !b.get(j + 1).is_some_and(u8::is_ascii_digit));
                ok.then_some(j)
            })
            .flatten();
        match close {
            Some(j) => {
                if lit < i {
                    runs.push((false, &s[lit..i]));
                }
                runs.push((true, &s[i..=j]));
                i = j + 1;
                lit = i;
            }
            None => i += 1,
        }
    }
    if lit < s.len() {
        runs.push((false, &s[lit..]));
    }
    runs
}

/// Escape `text` for use as the body of a span with `style`. Backslash escapes
/// are inert inside code spans per CommonMark, so mono text is passed through
/// verbatim.
fn style_body(text: &str, style: SpanStyle) -> String {
    if style.mono {
        text.to_string()
    } else {
        escape_inline(text)
    }
}

/// Render `text` as a single styled markdown span: style-aware escaping
/// (`style_body`) plus marker wrapping (`apply_style`). Always use this pair
/// through here — calling `escape_inline` + `apply_style` directly would
/// backslash-escape the body of a code span, which CommonMark renders
/// literally.
fn render_span(text: &str, style: SpanStyle) -> String {
    apply_style(&style_body(text, style), style)
}

/// Wrap `inner` in a markdown inline link to `url`. Uses the angle-bracket
/// destination form when the URL contains characters that would otherwise
/// terminate or break the `(url)` form (whitespace or parentheses).
pub fn apply_link(inner: &str, url: &str) -> String {
    if url.contains([' ', '\t', '(', ')']) {
        format!("[{}](<{}>)", inner, url)
    } else {
        format!("[{}]({})", inner, url)
    }
}

/// Wrap `inner` with the markdown markers for `style`. Mono wins over bold/italic:
/// inline code (`` `…` ``) doesn't compose with emphasis in CommonMark, so when
/// a span is mono we drop the `**/*` wrap. Bold + italic → `***…***`.
fn apply_style(inner: &str, style: SpanStyle) -> String {
    let styled = if style.mono {
        // The fence must be longer than the longest backtick run inside the
        // content (a matching-length interior run would close the span early),
        // with a space buffer so an edge backtick can't merge into the fence.
        // CommonMark strips one space from each end, so the content round-trips.
        let longest_run = {
            let mut longest = 0usize;
            let mut run = 0usize;
            for c in inner.chars() {
                run = if c == '`' { run + 1 } else { 0 };
                longest = longest.max(run);
            }
            longest
        };
        if longest_run == 0 {
            format!("`{}`", inner)
        } else {
            let fence = "`".repeat(longest_run + 1);
            format!("{fence} {inner} {fence}")
        }
    } else if style.sup || style.sub {
        // a footnote marker or index: the script tag alone (`<sup>**1**</sup>` reads as noise)
        inner.to_string()
    } else {
        match (style.bold, style.italic) {
            (true, true) => format!("***{}***", inner),
            (true, false) => format!("**{}**", inner),
            (false, true) => format!("*{}*", inner),
            (false, false) => inner.to_string(),
        }
    };
    // Raised / lowered script: HTML `<sup>` / `<sub>` (no markdown syntax).
    let styled = if style.sup {
        format!("<sup>{}</sup>", styled)
    } else if style.sub {
        format!("<sub>{}</sub>", styled)
    } else {
        styled
    };
    // Underline has no markdown syntax: HTML `<u>…</u>`, outside emphasis and code.
    let styled = if style.underline {
        format!("<u>{}</u>", styled)
    } else {
        styled
    };
    // Strikethrough (GFM `~~…~~`) wraps outermost so it composes with emphasis
    // and inline code (`~~**foo**~~`, `~~`bar`~~`).
    if style.strike {
        format!("~~{}~~", styled)
    } else {
        styled
    }
}

/// Render a `ProjectedLine` to markdown with per-span emphasis. Adjacent
/// same-style spans are merged into a single emphasis run; whitespace between
/// spans is preserved as one space (the underlying projection output already
/// has the right inter-word spacing baked into span text).
///
/// Per-line shortcut: when every non-whitespace span shares the same style,
/// emit one outer wrap around the collapsed line text instead of run-by-run
/// (avoids `**foo** **bar** **baz**` noise on uniformly styled lines).
///
/// Falls back to `collapse_whitespace(line.text)` when the line has no usable
/// spans (e.g. OCR-only lines where TextItem styling isn't populated).
/// A line's spans as the renderer styles them: a merged item that kept its differently-styled
/// pieces (`TextItem::style_pieces`) contributes those pieces.
fn styled_spans(line: &ProjectedLine) -> Vec<&TextItem> {
    line.spans.iter().flat_map(styled_pieces).collect()
}

fn styled_pieces(item: &TextItem) -> impl Iterator<Item = &TextItem> {
    let pieces = if item.style_pieces.is_empty() {
        std::slice::from_ref(item)
    } else {
        item.style_pieces.as_slice()
    };
    pieces.iter().filter(|s| !s.text.trim().is_empty())
}

pub(super) fn render_line_inline(line: &ProjectedLine) -> String {
    let spans: Vec<&TextItem> = styled_spans(line);
    if spans.is_empty() {
        return collapse_whitespace(&line.text);
    }

    // Spans in reading order regardless of extraction order. Stable so equal-x spans keep
    // their original sequence. On a line with right-to-left text the items are ordered as
    // `build_one_line` ordered them for `line.text` (the uniform-style shortcut below falls
    // back on that string, so the two have to agree), and the pieces of a merged item stay in
    // the order they were joined in.
    let mut spans = spans;
    if line.rtl || line.text.chars().any(crate::bidi::is_rtl_char) {
        let mut items: Vec<&TextItem> = line.spans.iter().collect();
        items.sort_by(|a, b| a.x.total_cmp(&b.x));
        let pieces: Vec<_> = items.iter().map(|s| crate::bidi::Piece::of(s)).collect();
        spans = crate::bidi::reading_order(&pieces, line.rtl)
            .into_iter()
            .flat_map(|(i, _)| styled_pieces(items[i]))
            .collect();
    } else {
        spans.sort_by(|a, b| a.x.total_cmp(&b.x));
    }

    let styles: Vec<SpanStyle> = spans.iter().map(|s| SpanStyle::from_item(s)).collect();
    let links: Vec<Option<&str>> = spans.iter().map(|s| s.link.as_deref()).collect();

    // Per-line shortcut — only when the whole line shares one style AND carries
    // no hyperlinks (a link must wrap only the spans it covers, so link lines
    // always take the per-group path below).
    let uniform = styles.iter().all(|s| *s == styles[0]) && links.iter().all(|l| l.is_none());
    if uniform {
        let joined = collapse_whitespace(&line.text);
        if joined.is_empty() {
            return joined;
        }
        return render_span(&joined, styles[0]);
    }

    // Group consecutive spans by style. Within a group, span texts join with
    // a single space (we lose intra-group spacing precision; acceptable).
    let mut out = String::new();
    let mut i = 0;
    while i < spans.len() {
        let style = styles[i];
        let link = links[i];
        let mut j = i + 1;
        while j < spans.len() && styles[j] == style && links[j] == link {
            j += 1;
        }
        let mut group_text = String::new();
        for span in &spans[i..j] {
            if !group_text.is_empty() && !group_text.ends_with(' ') {
                group_text.push(' ');
            }
            group_text.push_str(span.text.trim());
        }
        let group_text = collapse_whitespace(&group_text);
        let mut rendered = render_span(&group_text, style);
        if let Some(url) = link {
            rendered = apply_link(&rendered, url);
        }
        // Between groups, a space only where the page has one: a style that changes inside a
        // word (`Taha` + raised `1`, `**Note**` + `:`) abuts its neighbour.
        if !out.is_empty()
            && !out.ends_with(' ')
            && (i == 0 || spans_separated(spans[i - 1], spans[i], &line.text))
        {
            out.push(' ');
        }
        out.push_str(&rendered);
        i = j;
    }
    out
}

/// Whether two consecutive spans of a line (in reading order) are separated by a space. The
/// line's own text (projection's join, which already decided word spacing) answers when it holds
/// the two spans' touching words either joined or apart (not at a sub/superscript, which its
/// join spaces off); otherwise the page geometry does: a
/// gap over an eighth of the smaller span's height (a word space is a quarter em or more).
fn spans_separated(a: &TextItem, b: &TextItem, line_text: &str) -> bool {
    let last = a.text.split_whitespace().next_back().unwrap_or("");
    let first = b.text.split_whitespace().next().unwrap_or("");
    // a raised / lowered script hugs its word: projection's join spaces it off, the page doesn't
    let script = a.sup || a.sub || b.sup || b.sub;
    if !script && !last.is_empty() && !first.is_empty() {
        let apart = line_text.contains(&format!("{last} {first}"));
        let joined = line_text.contains(&format!("{last}{first}"));
        if apart != joined {
            return apart;
        }
    }
    let gap = if b.x < a.x {
        a.x - (b.x + b.width)
    } else {
        b.x - (a.x + a.width)
    };
    gap > a.height.min(b.height) * 0.125
}

/// Render the text portion of a list item with per-span emphasis. The marker
/// itself isn't included in the output (the renderer handles it separately).
///
/// When the line is uniformly styled we wrap the marker-stripped `rest` with
/// the line's style — this avoids the awkward emphasis-marker mismatch we'd
/// hit if we naively stripped a leading bullet out of an already-wrapped
/// rendered line (`**• item**` → `** item**`).
///
/// When the line is mixed-style we render the full line via the inline pipeline
/// and then best-effort-strip the marker prefix (with optional emphasis wrap
/// around it). On any failure we fall back to plain escaped `rest`.
pub(super) fn render_list_item_text(line: &ProjectedLine, marker: &str, rest: &str) -> String {
    if let Some(style) = line_uniform_style(line) {
        return render_span(&collapse_whitespace(rest), style);
    }
    let full = render_line_inline(line);
    if let Some(stripped) = strip_leading_marker_from_inline(&full, marker) {
        return stripped;
    }
    escape_inline(&collapse_whitespace(rest))
}

/// Try to strip a leading list marker (optionally wrapped in emphasis markers)
/// off `s`. Recognizes `***MARK*** `, `**MARK** `, `*MARK* `, `` `MARK` ``,
/// and bare `MARK `. Returns the suffix on a match.
fn strip_leading_marker_from_inline(s: &str, marker: &str) -> Option<String> {
    for wrap in ["***", "**", "*", "`"] {
        let prefix = format!("{wrap}{marker}{wrap} ");
        if let Some(rest) = s.strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
    }
    let prefix = format!("{marker} ");
    s.strip_prefix(&prefix).map(|r| r.to_string())
}

/// Append an inline-rendered continuation line to an existing list-item body.
/// De-hyphenates against the raw text boundary (mirrors the paragraph rule)
/// and falls back to a space join otherwise.
pub(super) fn append_inline_continuation(
    prev_text: &mut String,
    next_raw: &str,
    next_inline: &str,
) {
    let next_raw = collapse_whitespace(next_raw);
    // An emphasis run that continues onto the next line ("*… Network on*" then "*Drug Use …*")
    // stays one run: the closing marker and the reopening one are dropped at the seam.
    let next_inline = if prev_text.ends_with("</u>")
        && next_inline.starts_with("<u>")
        && !next_inline.starts_with("<u></u>")
    {
        prev_text.truncate(prev_text.len() - "</u>".len());
        &next_inline["<u>".len()..]
    } else {
        next_inline
    };
    let next_inline = match continued_emphasis(prev_text, next_inline) {
        Some(n) => {
            prev_text.truncate(prev_text.len() - n);
            &next_inline[n..]
        }
        None => next_inline,
    };
    // A link wrapped onto the next line ("[the official](u)" then "[camp handbook](u) for")
    // stays one link: the first label's close and the second's opening bracket are dropped.
    let next_inline = match continued_link(prev_text, next_inline) {
        Some(close) => {
            prev_text.truncate(prev_text.len() - close);
            &next_inline[1..]
        }
        None => next_inline,
    };
    dehyphenate_join(prev_text, &next_raw, next_inline);
}

/// Length of the `](url)` that closes a link at the end of `prev` when `next` opens with a link
/// to the same `url`. Only plain labels qualify (no bracket inside either label), so a bracket in
/// the text itself is never taken for a link's.
fn continued_link(prev: &str, next: &str) -> Option<usize> {
    if !prev.ends_with(')') || !next.starts_with('[') {
        return None;
    }
    let close_at = prev.rfind("](")?;
    let close = &prev[close_at..];
    let open_at = prev[..close_at].rfind('[')?;
    if prev[open_at + 1..close_at].contains(']') {
        return None;
    }
    let label_end = next.find(close)?;
    if next[1..label_end].contains(['[', ']']) {
        return None;
    }
    Some(close.len())
}

/// Length of an emphasis marker (`*`, `**`, `***` or `~~`) that closes `prev` and reopens
/// `next` identically, with text on both sides of the seam (not `\*`, not a lone marker).
fn continued_emphasis(prev: &str, next: &str) -> Option<usize> {
    for (ch, lens) in [('*', &[1usize, 2, 3][..]), ('~', &[2][..])] {
        let tail = prev.chars().rev().take_while(|&c| c == ch).count();
        let head = next.chars().take_while(|&c| c == ch).count();
        if tail == 0 || tail != head || !lens.contains(&tail) {
            continue;
        }
        let before = prev[..prev.len() - tail].chars().last();
        let after = next[head..].chars().next();
        let ok = before.is_some_and(|c| !c.is_whitespace() && c != '\\')
            && after.is_some_and(|c| !c.is_whitespace());
        return ok.then_some(tail);
    }
    None
}

/// Returns the shared `SpanStyle` of `line` when every non-whitespace span on
/// the line has the same style; `None` when spans disagree. Mono is folded
/// into the style for the purpose of "uniform" — a fully-mono line is
/// uniform-mono. Used by the paragraph-level optimization to decide whether
/// to wrap once around the whole paragraph or fall back to per-line inline.
pub(super) fn line_uniform_style(line: &ProjectedLine) -> Option<SpanStyle> {
    // A line carrying any hyperlink can't use the uniform fast path: the link
    // wraps only its own spans, so such lines must render via the per-group
    // path in `render_line_inline`. A link on part of an item lives on its
    // pieces, so the pieces are what is checked.
    let spans = styled_spans(line);
    if spans
        .iter()
        .any(|s| !s.text.trim().is_empty() && s.link.is_some())
    {
        return None;
    }
    let mut iter = spans.into_iter().map(SpanStyle::from_item);
    let first = iter.next()?;
    for s in iter {
        if s != first {
            return None;
        }
    }
    Some(first)
}

/// True when every non-whitespace span on the line is bold and non-mono.
/// Unlike `line_uniform_style`, this tolerates per-span *italic* variation,
/// so a heading whose spans mix bold and bold-italic (e.g.
/// "**4** ***Foo*** **Bar**") still reads as a single bold line. Returns
/// false for an empty / all-whitespace line.
pub(super) fn line_all_bold(line: &ProjectedLine) -> bool {
    let mut saw_span = false;
    for span in &line.spans {
        if span.text.trim().is_empty() {
            continue;
        }
        if is_mono_item(span) || !is_bold_item(span) {
            return false;
        }
        saw_span = true;
    }
    saw_span
}

pub(super) fn line_starts_bold(line: &ProjectedLine) -> bool {
    styled_spans(line)
        .into_iter()
        .min_by(|a, b| {
            if line.rtl {
                b.x.total_cmp(&a.x)
            } else {
                a.x.total_cmp(&b.x)
            }
        })
        .is_some_and(|span| !is_mono_item(span) && is_bold_item(span))
}

#[cfg(test)]
mod tests {
    use super::super::test_helpers::styled_line;
    use super::*;

    #[test]
    fn render_line_inline_mid_line_bold() {
        // Plain span, then bold span: should produce a mid-line `**bold**` run.
        let l = styled_line(
            &[
                ("regular text with", 50.0, Some("Arial")),
                ("bold word", 200.0, Some("Arial-Bold")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.contains("regular text with"), "got: {out}");
        assert!(out.contains("**bold word**"), "got: {out}");
        assert!(
            !out.starts_with("**"),
            "mid-line shouldn't open with bold: {out}"
        );
    }

    #[test]
    fn render_line_inline_uniform_bold_uses_shortcut() {
        // All spans bold → single outer wrap, no per-span noise.
        let l = styled_line(
            &[
                ("first", 50.0, Some("Arial-Bold")),
                ("second", 100.0, Some("Arial-Bold")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.starts_with("**") && out.ends_with("**"), "got: {out}");
        // Only one bold run, not two — the shortcut should kick in.
        assert_eq!(out.matches("**").count(), 2, "got: {out}");
    }

    #[test]
    fn escape_inline_leaves_dollar_math_alone() {
        assert_eq!(
            escape_inline(r"where $x_{i}\in \mathbb{R}$ and a*b"),
            r"where $x_{i}\in \mathbb{R}$ and a\*b"
        );
        // Currency is not math: the closing `$` is followed by a digit.
        assert_eq!(
            escape_inline("costs $5 to $10 a*b"),
            r"costs $5 to $10 a\*b"
        );
        assert_eq!(escape_inline("$ x*1$"), r"$ x\*1$");
        // A script split off after the span still leaves the LaTeX intact.
        assert_eq!(escape_inline(r"M×$\mathbb{R}$3"), r"M×$\mathbb{R}$3");
    }

    #[test]
    fn escape_inline_keeps_intraword_underscores() {
        // CommonMark never reads an underscore between alphanumerics as emphasis.
        assert_eq!(
            escape_inline("mcc_compliance@masterchemical.com"),
            "mcc_compliance@masterchemical.com"
        );
        assert_eq!(escape_inline("snake_case and x_1"), "snake_case and x_1");
        // At a word edge it can open or close emphasis, so it stays escaped.
        assert_eq!(
            escape_inline("_lead and trail_ and __init__"),
            r"\_lead and trail\_ and \_\_init\_\_"
        );
    }

    #[test]
    fn render_line_inline_escapes_emphasis_chars() {
        let l = styled_line(&[("5*4=20", 50.0, Some("Arial"))], 100.0, 10.0);
        let out = render_line_inline(&l);
        assert_eq!(out, "5\\*4=20");
    }

    #[test]
    fn render_line_inline_italic_then_bold() {
        let l = styled_line(
            &[
                ("italic", 50.0, Some("Arial-Italic")),
                ("plain", 100.0, Some("Arial")),
                ("bold", 150.0, Some("Arial-Bold")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.contains("*italic*"), "got: {out}");
        assert!(out.contains("plain"), "got: {out}");
        assert!(out.contains("**bold**"), "got: {out}");
    }

    #[test]
    fn render_line_inline_wraps_link_span() {
        // Plain span followed by a linked span → `[anchor](url)` mid-line.
        let mut l = styled_line(
            &[
                ("see", 50.0, Some("Arial")),
                ("the docs", 150.0, Some("Arial")),
            ],
            100.0,
            10.0,
        );
        l.spans[1].link = Some("https://example.com/docs".to_string());
        let out = render_line_inline(&l);
        assert!(out.contains("see"), "got: {out}");
        assert!(
            out.contains("[the docs](https://example.com/docs)"),
            "got: {out}"
        );
    }

    #[test]
    fn render_line_inline_link_wraps_outside_emphasis() {
        // An italic linked span → `[*anchor*](url)` (link outside emphasis).
        let mut l = styled_line(&[("cite", 50.0, Some("Arial-Italic"))], 100.0, 10.0);
        l.spans[0].link = Some("https://example.com/p.pdf".to_string());
        let out = render_line_inline(&l);
        assert_eq!(out, "[*cite*](https://example.com/p.pdf)");
    }

    #[test]
    fn render_line_inline_link_url_with_space_uses_angle_brackets() {
        let mut l = styled_line(&[("link", 50.0, Some("Arial"))], 100.0, 10.0);
        l.spans[0].link = Some("https://example.com/a b".to_string());
        let out = render_line_inline(&l);
        assert_eq!(out, "[link](<https://example.com/a b>)");
    }

    #[test]
    fn emphasis_continues_across_line_join() {
        let mut prev = "hallucinogen. *South African Network on*".to_string();
        append_inline_continuation(&mut prev, "Drug Use (2014)", "*Drug Use (2014)*");
        assert_eq!(
            prev,
            "hallucinogen. *South African Network on Drug Use (2014)*"
        );
        let mut bold = "**Bold start**".to_string();
        append_inline_continuation(&mut bold, "ends here", "**ends here** plain");
        assert_eq!(bold, "**Bold start ends here** plain");
        // different markers, escaped stars and lone markers are left alone
        let mut mixed = "**bold**".to_string();
        append_inline_continuation(&mut mixed, "italic", "*italic*");
        assert_eq!(mixed, "**bold** *italic*");
        let mut esc = "price 5\\*".to_string();
        append_inline_continuation(&mut esc, "x", "*x*");
        assert_eq!(esc, "price 5\\* *x*");
    }

    #[test]
    fn render_line_inline_strike_span() {
        // A struck-through span mid-line → `~~word~~`, plain neighbors untouched.
        let mut l = styled_line(
            &[
                ("keep this", 50.0, Some("Arial")),
                ("removed", 150.0, Some("Arial")),
            ],
            100.0,
            10.0,
        );
        l.spans[1].strike = true;
        let out = render_line_inline(&l);
        assert!(out.contains("keep this"), "got: {out}");
        assert!(out.contains("~~removed~~"), "got: {out}");
    }

    #[test]
    fn render_line_inline_strike_composes_with_bold() {
        // Strike wraps outside emphasis: `~~**word**~~`.
        let mut l = styled_line(&[("gone", 50.0, Some("Arial-Bold"))], 100.0, 10.0);
        l.spans[0].strike = true;
        let out = render_line_inline(&l);
        assert_eq!(out, "~~**gone**~~");
    }

    #[test]
    fn render_line_inline_mono_span() {
        let l = styled_line(
            &[
                ("call", 50.0, Some("Arial")),
                ("foo()", 100.0, Some("Courier")),
                ("on it", 150.0, Some("Arial")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.contains("`foo()`"), "got: {out}");
        // Plain spans stay unwrapped.
        assert!(out.contains("call"));
        assert!(out.contains("on it"));
    }

    #[test]
    fn render_line_inline_mono_span_is_not_escaped() {
        let l = styled_line(
            &[
                ("call", 50.0, Some("Arial")),
                ("get_user_id", 100.0, Some("Courier")),
                ("now", 200.0, Some("Arial")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.contains("`get_user_id`"), "got: {out}");
        assert!(!out.contains('\\'), "got: {out}");
    }

    #[test]
    fn render_line_inline_mono_span_keeps_backslashes() {
        let l = styled_line(
            &[
                ("open", 50.0, Some("Arial")),
                (r"C:\Program\bin", 100.0, Some("Courier")),
                ("next", 200.0, Some("Arial")),
            ],
            100.0,
            10.0,
        );
        let out = render_line_inline(&l);
        assert!(out.contains(r"`C:\Program\bin`"), "got: {out}");
    }

    #[test]
    fn render_line_inline_uniform_mono_line_is_not_escaped() {
        let l = styled_line(&[("a_b*c", 50.0, Some("Courier"))], 100.0, 10.0);
        let out = render_line_inline(&l);
        assert_eq!(out, "`a_b*c`");
    }

    #[test]
    fn mono_span_with_single_backtick_uses_double_fence() {
        let l = styled_line(&[("a`b", 50.0, Some("Courier"))], 100.0, 10.0);
        let out = render_line_inline(&l);
        assert_eq!(out, "`` a`b ``");
    }

    #[test]
    fn mono_span_with_double_backtick_run_uses_longer_fence() {
        // A 2-backtick run inside the content would close a 2-backtick fence
        // early; the fence must be one longer than the longest interior run.
        let l = styled_line(&[("a``b", 50.0, Some("Courier"))], 100.0, 10.0);
        let out = render_line_inline(&l);
        assert_eq!(out, "``` a``b ```");
    }

    #[test]
    fn a_link_wrapped_onto_the_next_line_stays_one_link() {
        let mut text = String::from("The packing list is in the [official](https://example.com/h)");
        append_inline_continuation(
            &mut text,
            "camp handbook for this year.",
            "[camp handbook](https://example.com/h) for this year.",
        );
        assert_eq!(
            text,
            "The packing list is in the [official camp handbook](https://example.com/h) for this year."
        );
    }

    #[test]
    fn links_to_different_addresses_across_a_line_break_stay_apart() {
        let mut text = String::from("See [one](https://a.example)");
        append_inline_continuation(&mut text, "two here", "[two](https://b.example) here");
        assert_eq!(
            text,
            "See [one](https://a.example) [two](https://b.example) here"
        );
    }

    #[test]
    fn a_bracket_in_the_text_is_not_taken_for_a_wrapped_link() {
        let mut text = String::from("[note] see [docs](https://a.example)");
        append_inline_continuation(&mut text, "x] y", "[x] y [z](https://a.example)");
        assert_eq!(
            text,
            "[note] see [docs](https://a.example) [x] y [z](https://a.example)"
        );
    }
}
