use crate::types::{ParsedPage, ProjectedLine};

use super::paragraphs::collapse_whitespace;

/// Fraction of page height treated as the "top band" for header detection.
/// Most running headers sit within the top 8–12% of a page; 12% gives some
/// slack for two-line headers without sweeping in body text.
const HEADER_BAND_FRACTION: f32 = 0.12;

/// Fraction of page height treated as the "bottom band" for footer detection.
const FOOTER_BAND_FRACTION: f32 = 0.12;

/// Fraction of pages on which a normalized line must appear (in the same
/// band) to be classified as a running header/footer.
const HEADER_FOOTER_MIN_FRACTION: f32 = 0.5;

/// Absolute floor on header/footer matches — single-page docs can't have a
/// "running" header by definition, and a single match on a 2-page doc is too
/// weak to act on.
const HEADER_FOOTER_MIN_PAGES: usize = 2;

/// Maximum number of distinct repeated lines a band may contain before the
/// repetition is treated as a content-bearing letterhead rather than running
/// chrome. Real running headers/footers are 1–3 short lines (running title,
/// classification mark, page number); ERP/accounting letterheads repeat an
/// entire block of labeled fields (`Invoice No`, `Terms`, …) at the top of
/// every page, and stripping those deletes document data from every page.
/// Lines matching a chrome pattern (`Page N of M`, URLs, © marks) are exempt
/// from the cap — they strip regardless of how crowded the band is.
const MAX_REPEATED_LINES_PER_BAND: usize = 3;

/// Normalize a line for cross-page header/footer matching. Lowercases,
/// collapses whitespace, and replaces every run of ASCII digits with `#` so
/// `Page 1 of 6` and `Page 2 of 6` collapse to the same key.
pub(super) fn normalize_for_repetition(s: &str) -> String {
    let collapsed = collapse_whitespace(s).to_lowercase();
    let mut out = String::with_capacity(collapsed.len());
    let mut in_digits = false;
    for c in collapsed.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            out.push(c);
            in_digits = false;
        }
    }
    out
}

/// Cross-page repetition detector. Returns normalized strings prefixed with
/// `h:` or `f:` to retain their margin band. Each key must
/// appear in the top or bottom band of ≥ `HEADER_FOOTER_MIN_FRACTION` of
/// pages (capped below by `HEADER_FOOTER_MIN_PAGES`). The caller uses this to
/// filter `ProjectedLine`s before classification.
///
/// "Same band" means a line whose top is within `HEADER_BAND_FRACTION` of the
/// page top (header) or whose bottom is within `FOOTER_BAND_FRACTION` of the
/// page bottom (footer). Header and footer bands are tracked separately so a
/// company name that appears as both a header and a body-section title on
/// different pages isn't stripped from the body.
///
/// Letterhead guard: repetition alone is not a license to delete content. If
/// a band accumulates more than `MAX_REPEATED_LINES_PER_BAND` distinct
/// repeated lines that *don't* match a chrome pattern, the block is a
/// content-bearing letterhead (ERP invoices repeat `Invoice No …` on every
/// page) and those lines are kept everywhere. Pattern-matched lines still
/// strip.
pub fn compute_header_footer_set(pages: &[ParsedPage]) -> std::collections::HashSet<String> {
    use std::collections::{HashMap, HashSet};
    let mut set: HashSet<String> = HashSet::new();
    if pages.len() < HEADER_FOOTER_MIN_PAGES {
        return set;
    }
    struct KeyStats {
        pages_seen: std::collections::HashSet<usize>,
        is_chrome_pattern: bool,
    }
    // Two counters keyed by `(band, normalized_text)` — band is `'h'` or `'f'`.
    let mut counts: HashMap<(char, String), KeyStats> = HashMap::new();
    for page in pages {
        let header_cutoff = page.page_height * HEADER_BAND_FRACTION;
        let footer_cutoff = page.page_height * (1.0 - FOOTER_BAND_FRACTION);
        for line in &page.projected_lines {
            let text = line.text.trim();
            if text.is_empty() {
                continue;
            }
            let norm = normalize_for_repetition(text);
            if norm.is_empty() {
                continue;
            }
            let is_pattern = matches_chrome_pattern(text);
            let line_bottom = line.bbox.y + line.bbox.height;
            for (band, in_band) in [
                // Header band: top of line within the top band.
                ('h', line.bbox.y <= header_cutoff),
                // Footer band: bottom of line at or below the footer cutoff.
                ('f', line_bottom >= footer_cutoff),
            ] {
                if !in_band {
                    continue;
                }
                let stats = counts.entry((band, norm.clone())).or_insert(KeyStats {
                    pages_seen: HashSet::new(),
                    is_chrome_pattern: false,
                });
                stats.pages_seen.insert(page.page_number);
                stats.is_chrome_pattern |= is_pattern;
            }
        }
    }
    let threshold = (pages.len() as f32 * HEADER_FOOTER_MIN_FRACTION)
        .ceil()
        .max(HEADER_FOOTER_MIN_PAGES as f32) as usize;
    // Qualify keys per band, then apply the letterhead guard per band.
    let mut qualified: HashMap<char, Vec<(String, bool)>> = HashMap::new();
    for ((band, norm), stats) in counts {
        if stats.pages_seen.len() >= threshold {
            qualified
                .entry(band)
                .or_default()
                .push((norm, stats.is_chrome_pattern));
        }
    }
    // Keep the band through lookup: a repeated footer page number normalizes
    // to `#`, which must not remove a numeric plot label in the header band.
    // Figure overlap alone is insufficient to exempt text: logos overlap real
    // running headers too, so those still need repetition-based removal.
    for (band, keys) in qualified {
        let non_pattern = keys.iter().filter(|(_, pat)| !pat).count();
        let letterhead = non_pattern > MAX_REPEATED_LINES_PER_BAND;
        for (norm, is_pattern) in keys {
            if is_pattern || !letterhead {
                set.insert(format!("{band}:{norm}"));
            }
        }
    }
    set
}

/// Fraction of page height treated as the top band for the single-page
/// chrome detector (slightly wider than the cross-page band — single-page
/// chrome can sit a bit deeper, e.g. a citation block above a paper title).
const SP_TOP_BAND_FRACTION: f32 = 0.15;
/// Fraction of page height for the bottom band of the single-page detector.
const SP_BOTTOM_BAND_FRACTION: f32 = 0.15;
/// Minimum gap (in multiples of body line height) between candidate chrome
/// and the rest of the page content. A real header/footer is visually
/// separated; body lines that happen to sit near the top/bottom are not.
const SP_ISOLATION_GAP_RATIO: f32 = 1.0;

/// Heuristic check: does the line text match a known running-chrome
/// signature? URLs/DOIs, journal-article preamble ("Please cite this
/// article…"), `Page N of M`, copyright marks, volume/issue markers, and
/// journal citation lines (year + page range + ≤ ~120 chars).
///
/// Returns true only for unambiguous chrome patterns — false-positive
/// recall on body prose is the main risk to guard.
fn matches_chrome_pattern(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_lowercase();

    // URL / DOI prefixes — chrome lines are very often a citation URL.
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.starts_with("www.")
        || lower.contains(" www.")
        || lower.contains("doi:")
        || lower.contains("doi.org/")
        || lower.contains("dx.doi.org")
    {
        return true;
    }

    // Common journal-paper top-banner phrases.
    if lower.contains("please cite this article")
        || lower.contains("contents lists available at")
        || lower.contains("available online at")
        || lower.contains("downloaded from")
    {
        return true;
    }

    // Copyright / trademark chrome.
    if t.contains('©') || lower.contains("copyright ") || lower.contains("all rights reserved") {
        return true;
    }

    // "Page N", "Page N of M", standalone page numbers.
    if let Some(rest) = lower.strip_prefix("page ") {
        let head: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !head.is_empty() {
            return true;
        }
    }
    // Lone page number (≤4 digits, possibly with a leading "p." or similar).
    if t.chars().all(|c| c.is_ascii_digit()) && t.len() <= 4 {
        return true;
    }

    // Volume / Issue markers ("Vol. 24" / "Vol 24" / "No. 3").
    let lb = lower.as_bytes();
    for i in 0..lb.len().saturating_sub(4) {
        // ASCII-only check — safe to byte-index because the prefix we look
        // for ("vol") is pure ASCII and we test bytes one at a time.
        let starts_word = i == 0 || !lb[i - 1].is_ascii_alphanumeric();
        if !starts_word {
            continue;
        }
        if lb[i] == b'v' && lb[i + 1] == b'o' && lb[i + 2] == b'l' {
            let sep = lb[i + 3];
            if sep == b'.' || sep == b' ' || sep == b',' {
                // any digit later in the line is enough
                if lb[i + 4..].iter().any(|b| b.is_ascii_digit()) {
                    return true;
                }
            }
        }
    }
    // Journal-cite-style: contains a 4-digit year (19xx/20xx) AND a numeric
    // page range (digits[-–]digits) AND short enough to plausibly be chrome.
    if t.len() <= 120 && has_year(&lower) && has_digit_range(t) {
        return true;
    }

    false
}

fn has_year(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        let starts_word = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !starts_word {
            continue;
        }
        if ((bytes[i] == b'1' && bytes[i + 1] == b'9')
            || (bytes[i] == b'2' && bytes[i + 1] == b'0'))
            && bytes[i + 2].is_ascii_digit()
            && bytes[i + 3].is_ascii_digit()
        {
            let ends_word = i + 4 >= bytes.len() || !bytes[i + 4].is_ascii_alphanumeric();
            if ends_word {
                return true;
            }
        }
    }
    false
}

/// Words that number an element of the document rather than cite pages:
/// "Table 1-1", "Figure 2-1", "Worksheet 2-3".
const NUMBERED_ELEMENT_WORDS: &[&str] = &["table", "figure", "fig", "worksheet"];

/// Whether the digit pair starting at `chars[start]` is a label rather than a
/// page range: it numbers an element named by the word before it
/// ("Table 1-1"), or a hyphen joins it to the token before it
/// ("Level-1-260C", a part or grade code).
fn is_label_number(chars: &[char], start: usize) -> bool {
    if start > 1 && chars[start - 1] == '-' && chars[start - 2].is_alphanumeric() {
        return true;
    }
    let mut k = start;
    while k > 0 && chars[k - 1].is_whitespace() {
        k -= 1;
    }
    let word_end = k;
    while k > 0 && (chars[k - 1].is_ascii_alphabetic() || chars[k - 1] == '.') {
        k -= 1;
    }
    let word: String = chars[k..word_end]
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    NUMBERED_ELEMENT_WORDS.contains(&word.trim_matches('.'))
}

fn has_digit_range(t: &str) -> bool {
    // Look for digit, optional spaces, '-' or '–', optional spaces, digit.
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            let g1_len = j - i;
            // Skip optional spaces.
            let mut k = j;
            while k < chars.len() && chars[k] == ' ' {
                k += 1;
            }
            if k < chars.len() && (chars[k] == '-' || chars[k] == '–' || chars[k] == '—') {
                let mut m = k + 1;
                while m < chars.len() && chars[m] == ' ' {
                    m += 1;
                }
                if m < chars.len() && chars[m].is_ascii_digit() {
                    let mut n = m + 1;
                    while n < chars.len() && chars[n].is_ascii_digit() {
                        n += 1;
                    }
                    let g2_len = n - m;
                    // A `YYYY-MM` / `YYYY-MM-DD` date is not a page range. A real
                    // citation page range never starts with a 4-digit calendar
                    // year whose second component is a 1-2 digit month — that
                    // pattern is an administrative date (e.g. a "MS-2024-07"
                    // tracking number), so skip it and keep scanning for a
                    // genuine range elsewhere on the line.
                    let g1_is_year = g1_len == 4
                        && ((chars[i] == '1' && chars[i + 1] == '9')
                            || (chars[i] == '2' && chars[i + 1] == '0'));
                    // Nor is a pair that labels something ("Table 1-1").
                    if !(g1_is_year && g2_len <= 2) && !is_label_number(&chars, i) {
                        return true;
                    }
                    i = n;
                    continue;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

/// Detect running header/footer chrome on a single page using position +
/// isolation + (pattern hint OR font-size delta from body). Returns the set
/// of `projected_lines` indices to strip before classification.
///
/// Designed to complement `compute_header_footer_set`: the cross-page
/// detector needs ≥2 pages and matching repetition; this one fires on
/// single-page docs or on multi-page docs where chrome doesn't repeat
/// consistently (e.g. per-page citation tags). Conservative by design —
/// requires a strong signature (pattern OR clear size delta) plus an
/// isolation gap, so real titles and section headings are preserved.
/// Page bands (fractions of the page height) inside which a layout-model furniture block may strip text.
const FURNITURE_BAND_FRACTION: f32 = 0.2;

/// Indices of `page.projected_lines` at least half covered by layout-model `PageHeader` / `PageFooter` blocks
/// in the top / bottom page band: running chrome the model saw on this page alone, which the
/// cross-page repetition set cannot catch on a one-page document. Rotated lines are skipped (their
/// projection frame is not the page frame).
pub fn model_furniture_lines(page: &ParsedPage) -> std::collections::HashSet<usize> {
    use crate::table_model::BLOCK_CLASSES;
    let mut out = std::collections::HashSet::new();
    let h = page.page_height;
    if h <= 0.0 || page.model_blocks.is_empty() {
        return out;
    }
    let furniture: Vec<&crate::types::Rect> = page
        .model_blocks
        .iter()
        .filter(|b| matches!(BLOCK_CLASSES[b.class], "PageHeader" | "PageFooter"))
        .map(|b| &b.bbox)
        .collect();
    let body: Vec<&crate::types::Rect> = page
        .model_blocks
        .iter()
        .filter(|b| !matches!(BLOCK_CLASSES[b.class], "PageHeader" | "PageFooter"))
        .map(|b| &b.bbox)
        .collect();
    let (top, bottom) = (
        h * FURNITURE_BAND_FRACTION,
        h * (1.0 - FURNITURE_BAND_FRACTION),
    );
    // the model's blocks are in page space; a projected line's box can be in the projection's reflowed space
    let pboxes = super::line_page_boxes(page, &page.projected_lines);
    for (idx, line) in page.projected_lines.iter().enumerate() {
        if line.text.trim().is_empty() || super::classify::is_rotated_line(line) {
            continue;
        }
        let b = &pboxes[idx];
        if !(b.y + b.height <= top || b.y >= bottom) {
            continue;
        }
        // At least half the line's width under furniture blocks at its height: a projected line can span two
        // side-by-side header blocks (left / right running heads), with its centre in the gap between them.
        let cy = b.y + b.height / 2.0;
        // Share of the line's text (span widths, not its box: "MUSIC .......... 35" is one wide line whose two
        // words each sit in a small header block) inside furniture blocks at its height.
        let at_cy = |r: &crate::types::Rect| r.y <= cy && cy <= r.y + r.height;
        let span_overlap = |r: &crate::types::Rect| -> f32 {
            line.spans
                .iter()
                .map(|sp| ((sp.x + sp.width).min(r.x + r.width) - sp.x.max(r.x)).max(0.0))
                .sum()
        };
        let ink: f32 = line.spans.iter().map(|sp| sp.width.max(0.0)).sum();
        let covered: f32 = furniture
            .iter()
            .filter(|r| at_cy(r))
            .map(|r| span_overlap(r))
            .sum();
        if ink > 0.0 && covered >= 0.5 * ink {
            out.insert(idx);
            continue;
        }
        // A line in no body block (letterhead logos, address strips beside a footer): furniture when it lies
        // beyond every body block toward the page edge, clear of them, so a table row or caption the model
        // missed inside the content area stays.
        let unblocked = !body.iter().any(|r| at_cy(r) && span_overlap(r) > 0.0);
        if unblocked && !body.is_empty() {
            // separated from the body by at least a line's height: a paragraph's last line just past a model block
            // that ends a little short is body text
            let gap = b.height.max(1.0);
            let beyond = if cy < h / 2.0 {
                body.iter().all(|r| r.y >= b.y + b.height + gap)
            } else {
                body.iter().all(|r| r.y + r.height <= b.y - gap)
            };
            if beyond {
                out.insert(idx);
            }
        }
    }
    out
}

pub fn detect_single_page_chrome(
    page: &ParsedPage,
    body_size: f32,
) -> std::collections::HashSet<usize> {
    use std::collections::HashSet;
    let mut out: HashSet<usize> = HashSet::new();
    if page.projected_lines.is_empty() {
        return out;
    }
    let h = page.page_height;
    if h <= 0.0 {
        return out;
    }
    let top_cutoff = h * SP_TOP_BAND_FRACTION;
    let bottom_cutoff = h * (1.0 - SP_BOTTOM_BAND_FRACTION);

    // Cache line top/bottom so isolation checks are straightforward.
    let tops: Vec<f32> = page.projected_lines.iter().map(|l| l.bbox.y).collect();
    let bots: Vec<f32> = page
        .projected_lines
        .iter()
        .map(|l| l.bbox.y + l.bbox.height)
        .collect();

    for (idx, line) in page.projected_lines.iter().enumerate() {
        let text = line.text.trim();
        // Running chrome is horizontal text; a rotated line (a sideways table, which projection
        // sets upright in a frame taller than the page) would otherwise sit in the "bottom band"
        // and its year-led rows match the date pattern.
        if text.is_empty() || super::classify::is_rotated_line(line) {
            continue;
        }
        let in_top = bots[idx] <= top_cutoff;
        let in_bottom = tops[idx] >= bottom_cutoff;
        if !(in_top || in_bottom) {
            continue;
        }

        // Isolation: gap to the nearest non-band neighbor must be ≥ the
        // configured ratio of body line height. For a top header we look
        // *down*; for a bottom footer we look *up*. Use body size as the gap
        // reference when known; otherwise fall back to the line's own height.
        let gap_ref = if body_size > 0.0 {
            body_size
        } else {
            line.bbox.height.max(1.0)
        };
        let required_gap = SP_ISOLATION_GAP_RATIO * gap_ref;
        // Isolation: the gap from the chrome group's outer edge to the nearest line on the
        // body side must be >= required_gap. Multi-line chrome counts as one unit: the group
        // grows through band lines that match the chrome pattern and sit tight against it.
        // (Skipping every pattern-matching line instead let a page whose body is itself a list
        // of URLs, such as a reference list, lose its first entries as chrome: every line
        // below was skipped, so nothing ever broke the isolation.)
        let is_candidate = |j: usize| {
            let band = if in_top {
                bots[j] <= top_cutoff
            } else {
                tops[j] >= bottom_cutoff
            };
            band && matches_chrome_pattern(page.projected_lines[j].text.trim())
        };
        let mut edge = if in_top { bots[idx] } else { tops[idx] };
        let isolated = loop {
            let next = (0..tops.len())
                .filter(|&j| {
                    j != idx
                        && if in_top {
                            tops[j] > edge
                        } else {
                            bots[j] < edge
                        }
                })
                .min_by(|&a, &b| {
                    if in_top {
                        tops[a].total_cmp(&tops[b])
                    } else {
                        bots[b].total_cmp(&bots[a])
                    }
                });
            let Some(next) = next else {
                break true;
            };
            let gap = if in_top {
                tops[next] - edge
            } else {
                edge - bots[next]
            };
            if gap >= required_gap {
                break true;
            }
            if !is_candidate(next) {
                break false;
            }
            edge = if in_top { bots[next] } else { tops[next] };
        };
        if !isolated {
            continue;
        }

        // Require a chrome pattern signature — drops the false-positive risk
        // of nuking real titles/headings that happen to sit in the band.
        // Font-size delta alone is too coarse: section titles routinely
        // differ from body by ≥15% but are not chrome.
        if !matches_chrome_pattern(text) {
            continue;
        }

        // Length guard: avoid stripping long paragraphs that happen to sit in
        // the band and start with a URL — chrome lines are short. 200 char
        // ceiling accommodates the 'Please cite' preamble (often 100-150
        // chars) without admitting body paragraphs.
        if text.chars().count() > 200 {
            continue;
        }

        out.insert(idx);
    }

    out.extend(detect_margin_line_numbers(page, body_size));

    out
}

/// Detect academic/legal margin line numbers (e.g. `5, 10, 15, 20, ...` or
/// `1, 2, 3, ...`) set in a small font in a vertical column strictly outside
/// the body text column, returning their `projected_lines` indices so they do
/// not split paragraphs or inject stray numbers into prose.
pub fn detect_margin_line_numbers(
    page: &ParsedPage,
    body_size: f32,
) -> std::collections::HashSet<usize> {
    let mut out = std::collections::HashSet::new();
    // Use the median bbox height of body-length lines so PDFs whose Tf font
    // size is 1.0 (scaled via text matrix) still get an accurate height ref.
    let mut body_heights: Vec<f32> = page
        .projected_lines
        .iter()
        .filter(|l| l.text.trim().len() >= 10 && l.bbox.height > 0.0)
        .map(|l| l.bbox.height)
        .collect();
    let ref_size = if !body_heights.is_empty() {
        body_heights.sort_by(f32::total_cmp);
        body_heights[body_heights.len() / 2]
    } else if body_size > 0.0 {
        body_size
    } else {
        return out;
    };
    let max_h = ref_size * 0.80;
    // Collect small standalone positive integer lines (including any already
    // marked by the top/bottom band detector so a run starting near the top
    // of the page like `5, 10, 15, 20` is not truncated to `15, 20`).
    let mut cands: Vec<(usize, u32, f32, f32, f32)> = Vec::new(); // (idx, val, x0, x1, y_mid)
    for (idx, line) in page.projected_lines.iter().enumerate() {
        if super::classify::is_rotated_line(line) {
            continue;
        }
        if line.bbox.height > max_h || line.bbox.height <= 0.0 {
            continue;
        }
        let t = line.text.trim();
        if t.is_empty() || t.len() > 3 || !t.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(val) = t.parse::<u32>() else {
            continue;
        };
        if val == 0 {
            continue;
        }
        cands.push((
            idx,
            val,
            line.bbox.x,
            line.bbox.x + line.bbox.width,
            line.bbox.y + line.bbox.height * 0.5,
        ));
    }
    if cands.len() < 3 {
        return out;
    }

    // Group candidates that share either a right edge (right-aligned left margin)
    // or a left edge (left-aligned right margin) within 4pt.
    let mut used = vec![false; cands.len()];
    for i in 0..cands.len() {
        if used[i] {
            continue;
        }
        let (_, _, x0_ref, x1_ref, _) = cands[i];
        let mut group: Vec<usize> = (0..cands.len())
            .filter(|&j| {
                !used[j]
                    && ((cands[j].3 - x1_ref).abs() <= 4.0 || (cands[j].2 - x0_ref).abs() <= 4.0)
            })
            .collect();
        if group.len() < 3 {
            continue;
        }
        group.sort_by(|&a, &b| cands[a].4.total_cmp(&cands[b].4));

        // Split the vertical column into maximal strictly-increasing runs
        // (line numbering can reset per column or half-page, e.g. 5..25, 5..25).
        let mut run_start = 0usize;
        while run_start < group.len() {
            let mut run_end = run_start + 1;
            while run_end < group.len() && cands[group[run_end]].1 > cands[group[run_end - 1]].1 {
                run_end += 1;
            }
            let run = &group[run_start..run_end];
            run_start = run_end;
            if run.len() < 3 {
                continue;
            }

            let vals: Vec<u32> = run.iter().map(|&g| cands[g].1).collect();
            let step_ok = [5u32, 10].iter().any(|&step| {
                let mut exact = 0usize;
                for w in vals.windows(2) {
                    let d = w[1] - w[0];
                    if d % step != 0 || d > step * 4 {
                        return false;
                    }
                    if d == step {
                        exact += 1;
                    }
                }
                exact >= 2
            });
            if !step_ok {
                continue;
            }

            // Verify that the column sits strictly outside adjacent body text on
            // the left or right (not inside a table or prose).
            let mut left_of_body = 0usize;
            let mut right_of_body = 0usize;
            for &g in run {
                let (idx, _, x0, x1, y_mid) = cands[g];
                let mut has_right_neighbor = false;
                let mut has_left_neighbor = false;
                for (j, other) in page.projected_lines.iter().enumerate() {
                    if j == idx || other.bbox.height <= max_h {
                        continue;
                    }
                    let oy_mid = other.bbox.y + other.bbox.height * 0.5;
                    if (oy_mid - y_mid).abs() > ref_size * 1.5 {
                        continue;
                    }
                    let ox0 = other.bbox.x;
                    let ox1 = other.bbox.x + other.bbox.width;
                    if ox0 >= x1 - 1.0 {
                        has_right_neighbor = true;
                    }
                    if ox1 <= x0 + 1.0 {
                        has_left_neighbor = true;
                    }
                }
                if has_right_neighbor && !has_left_neighbor {
                    left_of_body += 1;
                } else if has_left_neighbor && !has_right_neighbor {
                    right_of_body += 1;
                }
            }
            if left_of_body * 2 >= run.len() || right_of_body * 2 >= run.len() {
                for &g in run {
                    used[g] = true;
                    out.insert(cands[g].0);
                }
            }
        }
    }
    out
}

/// Whether `line` sits in the top band and repeats there across pages.
pub(super) fn is_running_header(
    line: &ProjectedLine,
    page: &ParsedPage,
    header_footer: &std::collections::HashSet<String>,
) -> bool {
    line.bbox.y <= page.page_height * HEADER_BAND_FRACTION
        && header_footer.contains(&format!("h:{}", normalize_for_repetition(line.text.trim())))
}

/// Whether `line` sits in the bottom band and repeats there across pages.
pub(super) fn is_running_footer(
    line: &ProjectedLine,
    page: &ParsedPage,
    header_footer: &std::collections::HashSet<String>,
) -> bool {
    line.bbox.y + line.bbox.height >= page.page_height * (1.0 - FOOTER_BAND_FRACTION)
        && header_footer.contains(&format!("f:{}", normalize_for_repetition(line.text.trim())))
}

#[cfg(test)]
mod tests {
    use super::super::test_helpers::header_footer_page;
    use super::*;

    #[test]
    fn normalize_collapses_digits_and_case() {
        assert_eq!(normalize_for_repetition("Page 1 of 6"), "page # of #");
        assert_eq!(normalize_for_repetition("PAGE 12 OF 6"), "page # of #");
        assert_eq!(normalize_for_repetition("Confidential"), "confidential");
    }

    #[test]
    fn detects_repeating_header_and_footer() {
        let pages = vec![
            header_footer_page(1, "Acme Confidential", "Page 1 of 3", "Body one."),
            header_footer_page(2, "Acme Confidential", "Page 2 of 3", "Body two."),
            header_footer_page(3, "Acme Confidential", "Page 3 of 3", "Body three."),
        ];
        let set = compute_header_footer_set(&pages);
        assert!(set.contains("h:acme confidential"));
        assert!(set.contains("f:page # of #"));
    }

    #[test]
    fn footer_repetition_does_not_remove_a_top_band_axis_label() {
        let mut pages: Vec<_> = (1..=3)
            .map(|n| header_footer_page(n, "", &n.to_string(), "Body text."))
            .collect();
        let mut axis = line("20", 350.0, 10.0, 5.0, 36.0);
        axis.in_figure = true;
        pages[2].projected_lines.push(axis);
        let set = compute_header_footer_set(&pages);
        assert!(set.contains("f:#"));
        assert!(!is_header_or_footer(
            pages[2].projected_lines.last().unwrap(),
            &pages[2],
            &set
        ));
        assert!(is_header_or_footer(
            &pages[2].projected_lines[2],
            &pages[2],
            &set
        ));
    }

    #[test]
    fn repeating_headers_inside_graphic_bounds_are_still_removed() {
        let mut pages: Vec<_> = (1..=3)
            .map(|n| header_footer_page(n, "Quarterly summary", "", "Body text."))
            .collect();
        for page in &mut pages {
            page.projected_lines[0].in_figure = true;
        }
        let set = compute_header_footer_set(&pages);
        assert!(is_header_or_footer(
            &pages[0].projected_lines[0],
            &pages[0],
            &set
        ));
    }

    #[test]
    fn skips_repetition_check_on_single_page() {
        let pages = vec![header_footer_page(1, "Solo", "footer", "body")];
        let set = compute_header_footer_set(&pages);
        assert!(set.is_empty());
    }

    #[test]
    fn body_text_not_classified_as_header() {
        // Same text in the body of every page should NOT be stripped — only
        // text within the top/bottom band qualifies.
        let mut pages = Vec::new();
        for n in 1..=3 {
            let mut p = header_footer_page(n, "unique header", "unique footer", "shared body text");
            // Move "shared body text" out of header/footer bands (already at y=50 in mid-page).
            // No-op — just illustrating intent.
            p.projected_lines[0].text = format!("unique header {n}");
            p.projected_lines[2].text = format!("unique footer {n}");
            pages.push(p);
        }
        let set = compute_header_footer_set(&pages);
        // "shared body text" sits mid-page — never matched.
        assert!(!set.contains("h:shared body text"));
    }

    use super::super::test_helpers::{line, page};

    /// Returns true if `line` (located on `page`) matches the running
    /// header/footer set: both the margin band and normalized text must match.
    /// This preserves top-band content when only footer text repeats, and vice versa.
    fn is_header_or_footer(
        line: &ProjectedLine,
        page: &ParsedPage,
        header_footer: &std::collections::HashSet<String>,
    ) -> bool {
        is_running_header(line, page, header_footer) || is_running_footer(line, page, header_footer)
    }

    /// Build a page (height 792, header band ≤95pt) whose header band holds
    /// `header_lines` and whose body holds one unique line per page.
    fn letterhead_page(n: usize, header_lines: &[&str]) -> ParsedPage {
        let mut lines: Vec<ProjectedLine> = header_lines
            .iter()
            .enumerate()
            .map(|(i, t)| line(t, 50.0, 10.0 + i as f32 * 12.0, 10.0, 10.0))
            .collect();
        lines.push(line(&format!("Body text {n}"), 50.0, 300.0, 10.0, 10.0));
        let mut p = page(lines);
        p.page_number = n;
        p
    }

    #[test]
    fn letterhead_block_is_kept_not_stripped() {
        // Five distinct content-bearing lines repeating in the header band —
        // an ERP invoice letterhead, not running chrome. None may be stripped.
        let head = [
            "ACME SUPPLY CO",
            "Invoice No ACME-00042",
            "Invoice Date 2026-07-21",
            "Terms Net 30",
            "Please Pay From Invoice And Remit To:",
        ];
        let pages = vec![letterhead_page(1, &head), letterhead_page(2, &head)];
        let set = compute_header_footer_set(&pages);
        assert!(
            set.is_empty(),
            "letterhead lines must survive, got {:?}",
            set
        );
    }

    #[test]
    fn page_number_still_stripped_inside_letterhead() {
        // A chrome-pattern line rides along with the letterhead: the guard
        // exempts it, so it strips while the content lines survive.
        let head = [
            "ACME SUPPLY CO",
            "Invoice No ACME-00042",
            "Invoice Date 2026-07-21",
            "Terms Net 30",
            "Page 1 of 2",
        ];
        let pages = vec![letterhead_page(1, &head), letterhead_page(2, &head)];
        let set = compute_header_footer_set(&pages);
        assert!(set.contains("h:page # of #"));
        assert!(!set.contains("h:acme supply co"));
        assert!(!set.contains("h:terms net #"));
    }

    #[test]
    fn small_repeated_header_at_cap_still_strips() {
        // Exactly MAX_REPEATED_LINES_PER_BAND non-pattern lines — normal
        // running-header territory, still stripped.
        let head = ["Acme Corp", "Quarterly Report", "Confidential"];
        let pages = vec![letterhead_page(1, &head), letterhead_page(2, &head)];
        let set = compute_header_footer_set(&pages);
        assert!(set.contains("h:acme corp"));
        assert!(set.contains("h:quarterly report"));
        assert!(set.contains("h:confidential"));
    }

    // ----- single-page chrome detector tests -----

    #[test]
    fn chrome_pattern_recognizes_common_signatures() {
        assert!(matches_chrome_pattern("http://example.com/foo"));
        assert!(matches_chrome_pattern("www.nature.com/scientificreports/"));
        assert!(matches_chrome_pattern(
            "Please cite this article in press as: ..."
        ));
        assert!(matches_chrome_pattern("Page 12 of 24"));
        assert!(matches_chrome_pattern("9"));
        assert!(matches_chrome_pattern("© 2023 Acme Corp"));
        assert!(matches_chrome_pattern(
            "Cell Chemical Biology 24, 1–9, November 16, 2017"
        ));
        // Not chrome
        assert!(!matches_chrome_pattern(
            "The quick brown fox jumps over the lazy dog."
        ));
        assert!(!matches_chrome_pattern("Introduction"));
        // Title with year but no range — should not be stripped as chrome.
        assert!(!matches_chrome_pattern("Acme Annual Report 2023"));
        // Administrative key-value band with a YYYY-MM tracking date — the
        // date must not be read as a journal page range.
        assert!(!matches_chrome_pattern(
            "SERFF Tracking #: FBLB-134215544 State Tracking #: Company Tracking #: MS-2024-07"
        ));
        // A genuine YYYY-MM / YYYY-MM-DD date is not a page range.
        assert!(!has_digit_range("Filed 2024-07"));
        assert!(!has_digit_range("Generated 2025-01-23"));
        // A real page range still registers, even with a year on the line.
        assert!(has_digit_range("Vol 24, 1-9, 2017"));
    }

    #[test]
    fn numbered_elements_and_codes_are_not_page_ranges() {
        // Captions and worksheet titles from IRS Publications 17, 505 and 970:
        // a year and a numbered element, but no page range.
        for caption in [
            "Table 1-1. 2025 Filing Requirements for Most Taxpayers",
            "Worksheet 2-1. 2026 Estimated Tax Worksheet Keep for Your Records",
            "Figure 3-1. Can You Claim the Lifetime Learning Credit for 2025?",
            "Fig. 2-4 shows the 2019 results",
            "Table\u{a0}1-1. 2025 Filing Requirements",
        ] {
            assert!(!matches_chrome_pattern(caption), "{caption}");
        }
        // An orderable-device row from a TI datasheet: the reel quantity 2000
        // reads as a year, and the moisture rating "Level-1-260C" is a code.
        assert!(!matches_chrome_pattern(
            "LM2904BAIPWR.A Active Production TSSOP (PW) 8 2000 LARGE T&R Yes NIPDAU Level-1-260C-UNLIM -40 to 125 2904BA"
        ));
        assert!(!has_digit_range("Level-1-260 2000"));
        // A real range elsewhere on the same line still counts, also when a
        // journal title ends in one of the words.
        assert!(has_digit_range("Table 1-1, J. Chem. 12, 1-9, 2017"));
        assert!(matches_chrome_pattern(
            "Atomic Data and Nuclear Data Tables 111–112, 1–9 (2016)"
        ));
        // A dash that is punctuation does not make a code.
        assert!(matches_chrome_pattern("ICML 2017, Sydney–6–11 August"));
        assert!(matches_chrome_pattern("ICML 2017 (Sydney)-6–11 August"));
        assert!(matches_chrome_pattern("ICML 2017, Sydney - 6-11 August"));
    }

    #[test]
    fn detects_top_url_chrome_on_single_page() {
        // 792pt page; top band = 0..118pt.
        let lines = vec![
            // Chrome line at y=20 (in top band)
            line("www.nature.com/scientificreports/", 50.0, 20.0, 10.0, 10.0),
            // Body title well below chrome (clear gap)
            line("Main Body Title", 50.0, 200.0, 14.0, 14.0),
            line("Body prose line one.", 50.0, 220.0, 10.0, 10.0),
            line("Body prose line two.", 50.0, 232.0, 10.0, 10.0),
        ];
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.0);
        assert!(strip.contains(&0), "top-band URL should strip");
        assert!(!strip.contains(&1));
        assert!(!strip.contains(&2));
    }

    #[test]
    fn detects_bottom_journal_citation_chrome() {
        let lines = vec![
            line("Body line.", 50.0, 300.0, 10.0, 10.0),
            line("More body.", 50.0, 312.0, 10.0, 10.0),
            // Footer at y=770 (page height 792, bottom band 673..792)
            line(
                "Cell Chemical Biology 24, 1–9, November 16, 2017",
                50.0,
                770.0,
                10.0,
                10.0,
            ),
        ];
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.0);
        assert!(strip.contains(&2), "bottom journal-cite should strip");
        assert!(!strip.contains(&0));
    }

    #[test]
    fn preserves_title_at_top_without_chrome_pattern() {
        // A document title at the top should NOT be stripped — no pattern
        // hint, and font-size delta alone is not a chrome signal.
        let lines = vec![
            line("My Important Document", 50.0, 30.0, 18.0, 18.0),
            line("Author Name", 50.0, 60.0, 10.0, 10.0),
            line("Body prose here.", 50.0, 200.0, 10.0, 10.0),
        ];
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.0);
        assert!(
            strip.is_empty(),
            "title without chrome pattern must survive, got {:?}",
            strip
        );
    }

    #[test]
    fn chrome_with_no_isolation_gap_is_not_stripped() {
        // URL at top followed *immediately* by body — no gap → don't strip.
        let lines = vec![
            line("http://example.com/foo", 50.0, 20.0, 10.0, 10.0),
            // Next line within 1× body size below — no isolation.
            line("Body line right after.", 50.0, 32.0, 10.0, 10.0),
            line("Continuing body.", 50.0, 44.0, 10.0, 10.0),
        ];
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.0);
        assert!(
            strip.is_empty(),
            "no isolation gap means it's part of body, got {:?}",
            strip
        );
    }

    #[test]
    fn reference_list_at_the_top_is_not_chrome() {
        // ParseBench text_simple__references: a page that is a list of URLs. Every entry
        // matches the chrome pattern, the first few sit in the top band, and the list runs
        // on tight below it, so none of them is isolated.
        let mut lines = vec![line("References", 50.0, 20.0, 16.0, 16.0)];
        for k in 0..12 {
            let y = 46.0 + 17.0 * k as f32;
            lines.push(line(
                &format!("[{}] https://example.org/ref/{k}", k + 1),
                50.0,
                y,
                14.0,
                11.0,
            ));
        }
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 11.0);
        assert!(
            strip.is_empty(),
            "reference entries stripped as chrome: {:?}",
            strip
        );
    }

    #[test]
    fn stacked_top_chrome_lines_strip_as_one_group() {
        // Two tight chrome lines over a clear gap still strip together.
        let lines = vec![
            line("https://doi.org/10.1000/xyz", 50.0, 20.0, 10.0, 10.0),
            line(
                "Downloaded from https://example.org",
                50.0,
                31.0,
                10.0,
                10.0,
            ),
            line("Main Body Title", 50.0, 200.0, 14.0, 14.0),
            line("Body prose line one.", 50.0, 220.0, 10.0, 10.0),
        ];
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.0);
        assert!(strip.contains(&0) && strip.contains(&1), "{:?}", strip);
        assert!(!strip.contains(&2));
    }

    #[test]
    fn detects_left_margin_line_numbers_including_resets() {
        let mut lines = Vec::new();
        // Two runs of 5, 10, 15, 20 in small font in the left margin beside body lines.
        let mut y = 50.0;
        for _run in 0..2 {
            for step in [5, 10, 15, 20] {
                let s = step.to_string();
                let w = if step < 10 { 3.0 } else { 6.0 };
                let x = 113.0 - w;
                let mut l = line(&s, x, y + 4.0, 5.0, 5.0);
                l.bbox.width = w;
                lines.push(l);
                let mut body = line(
                    "CARINA consists of a collection of hydrographic cruises",
                    122.0,
                    y,
                    10.7,
                    10.7,
                );
                body.bbox.width = 350.0;
                lines.push(body);
                y += 55.0;
            }
        }
        let p = page(lines);
        let strip = detect_single_page_chrome(&p, 10.7);
        for i in 0..8 {
            assert!(
                strip.contains(&(i * 2)),
                "margin number {i} should strip: {:?}",
                strip
            );
            assert!(!strip.contains(&(i * 2 + 1)), "body line {i} must stay");
        }
    }
}
