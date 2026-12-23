use crate::types::{OutlineTarget, ParsedPage, ProjectedLine, Rect, TextItem};

use super::blocks::{Block, Cell, PositionedBlock, SpanCell, paragraph_from_accum};
use super::headings::{
    HEADING_MAX_TEXT_CHARS, MAX_HEADING_LEVELS, heading_level_for, heading_size_of,
    is_caption_line, is_toc_title, looks_like_bold_heading, looks_like_numbered_bold_heading,
    normalize_outline_text, outline_heading_match, page_is_toc, struct_heading_level,
};
use super::hr::detect_horizontal_rules;
use super::inline::{
    append_inline_continuation, escape_inline, line_uniform_style, render_line_inline,
    render_list_item_text,
};
use super::lists::{
    LIST_INDENT_STEP_PT, detect_ordered_list_lines, parse_list_marker,
    split_ordered_marker_for_emit,
};
use super::paragraphs::{
    ParaAccum, append_to_paragraph, collapse_whitespace, continues_heading, continues_hyphen_wrap,
    continues_list_item, continues_paragraph, ends_hyphenated, ends_open_hyphen,
    ends_sentence_final, is_soft_hyphen_break,
};
use super::repetition::{is_running_footer, is_running_header};
use super::tables::{detect_ruled_tables, detect_tables_banded, merge_table_runs};

fn table_column_count(block: &Block) -> usize {
    match block {
        Block::Table { header, rows } => header
            .as_ref()
            .map(|h| h.len())
            .or_else(|| rows.first().map(Vec::len))
            .unwrap_or(0),
        _ => 0,
    }
}

fn filled_cell_count(block: &Block) -> usize {
    match block {
        Block::Table { header, rows } => header
            .iter()
            .flat_map(|row| row.iter())
            .chain(rows.iter().flat_map(|row| row.iter()))
            .filter(|cell| !cell.text.trim().is_empty())
            .count(),
        _ => 0,
    }
}

fn numeric_filled_cell_count(block: &Block) -> usize {
    match block {
        Block::Table { header, rows } => header
            .iter()
            .flat_map(|row| row.iter())
            .chain(rows.iter().flat_map(|row| row.iter()))
            .filter(|cell| cell.text.bytes().any(|byte| byte.is_ascii_digit()))
            .count(),
        _ => 0,
    }
}

fn table_covers_global(local: &Block, global: &Block) -> bool {
    let global_numeric = numeric_filled_cell_count(global);
    if global_numeric == 0 {
        filled_cell_count(local) as f32 >= 0.6 * filled_cell_count(global) as f32
    } else {
        numeric_filled_cell_count(local) as f32 >= 0.6 * global_numeric as f32
    }
}

/// A document-order page interruption that breaks the normal text flow: either
/// a horizontal rule (from vector graphics) or a figure injection (a raster
/// image ref). Collected into one y-sorted stream so the two kinds interleave
/// correctly by vertical position rather than emitting all of one before the
/// other.
#[derive(Clone)]
enum Interruption {
    /// A divider rule, carrying the region of the stroke that produced it.
    Hr(crate::types::Rect),
    Figure(crate::types::ImageRef),
    /// A ruled table that the global pass built, or a caption of that table.
    /// The classifier puts it at its top y, the same as other interruptions.
    /// The global pass removes its lines from the region pipeline, so the
    /// region pass does not find the table again.
    Table(super::blocks::PositionedBlock),
}

#[derive(Clone, Copy)]
struct HeadingRun<'a> {
    level: u8,
    last_line: usize,
    outline: Option<&'a OutlineTarget>,
}

/// Find a complete wrapped bookmark title without consuming any lines on a
/// partial match. The normal heading-flow checks still decide how to emit it.
fn complete_outline_heading(
    lines: &[ProjectedLine],
    start: usize,
    entry: &OutlineTarget,
    page: &ParsedPage,
    outline: &[OutlineTarget],
    table_covered: &std::collections::HashSet<usize>,
    interruptions: &[f32],
) -> Option<usize> {
    let title = normalize_outline_text(&entry.title);
    let mut matched = normalize_outline_text(lines[start].text.trim());
    if matched.is_empty() || matched == title || !title.starts_with(&matched) {
        return None;
    }
    if title.chars().count() > HEADING_MAX_TEXT_CHARS {
        return None;
    }
    // A short bounded lookahead avoids considering an entire paragraph as a
    // title while supporting ordinary wrapped headings.
    const MAX_OUTLINE_HEADING_LINES: usize = 8;
    for end in (start + 1)..lines.len().min(start + MAX_OUTLINE_HEADING_LINES) {
        let previous = &lines[end - 1];
        let next = &lines[end];
        let text = next.text.trim();
        if text.is_empty()
            || table_covered.contains(&end)
            || next.all_mono
            || next.in_figure
            || is_rotated_line(next)
            || decorative_divider_kind(text).is_some()
            || parse_list_marker(text).is_some()
            || struct_heading_level(next, &page.struct_nodes).is_some()
            || outline_heading_match(next, page.page_height, outline, text, Some(entry)).is_some()
            || next.bbox.y <= previous.bbox.y
            || interruptions
                .iter()
                .any(|y| *y > previous.bbox.y && *y <= next.bbox.y)
            || !continues_heading(previous, next)
        {
            return None;
        }
        matched.push(' ');
        matched.push_str(&normalize_outline_text(text));
        if matched == title {
            return Some(end);
        }
        if !title.starts_with(&matched) {
            return None;
        }
    }
    None
}

/// Returns true if any span on the line is rotated more than ~5° off
/// horizontal — used to exclude sidebar / margin-stamp text (arXiv banners,
/// watermarks, vertical legends) from the body-size and heading-size
/// histograms so it doesn't compete with normal-flow text for heading slots.
pub(super) fn is_rotated_line(line: &ProjectedLine) -> bool {
    line.spans.iter().any(|s| is_sideways(s.rotation))
}

/// Whether text at `rotation` degrees reads more than ~5° off the horizontal
/// axes. 0° and 180° are both horizontal text.
fn is_sideways(rotation: f32) -> bool {
    let r = rotation.abs() % 360.0;
    !(r < 5.0 || (175.0..=185.0).contains(&r) || (355.0..=360.0).contains(&r))
}

/// `line` without its sideways spans, when they carry less than half of its
/// non-whitespace characters: OCR read one glyph or speck of a horizontal row
/// at 90°, and projection put it on the row. `None` when the line has no
/// sideways span, or is mostly sideways text and so stays margin furniture.
/// Text, box and indent are rebuilt from the upright spans the way projection
/// builds them; the line's other aggregates are kept.
fn without_stray_sideways(line: &ProjectedLine) -> Option<ProjectedLine> {
    let chars = |s: &&TextItem| s.text.chars().filter(|c| !c.is_whitespace()).count();
    let (sideways, upright): (Vec<&TextItem>, Vec<&TextItem>) =
        line.spans.iter().partition(|s| is_sideways(s.rotation));
    let sideways_chars: usize = sideways.iter().map(chars).sum();
    if sideways_chars == 0 || sideways_chars >= upright.iter().map(chars).sum() {
        return None;
    }
    let mut pieces: Vec<&str> = upright.iter().map(|s| s.text.as_str()).collect();
    if line.rtl {
        pieces.reverse();
    }
    let mut text = String::new();
    for piece in pieces {
        if !text.is_empty() && !text.ends_with(' ') {
            text.push(' ');
        }
        text.push_str(piece);
    }
    // The stray glyph's item leaves with it; unaligned indices are dropped rather than guessed.
    let span_item_indices = if line.span_item_indices.len() == line.spans.len() {
        line.spans
            .iter()
            .zip(&line.span_item_indices)
            .filter(|(s, _)| !is_sideways(s.rotation))
            .map(|(_, &i)| i)
            .collect()
    } else {
        Vec::new()
    };
    let bbox = upright
        .iter()
        .map(|s| Rect {
            x: s.x,
            y: s.y,
            width: s.width,
            height: s.height,
        })
        .reduce(|a, b| a.union(&b))?;
    Some(ProjectedLine {
        text,
        indent_x: bbox.x,
        bbox,
        spans: upright.into_iter().cloned().collect(),
        span_item_indices,
        ..line.clone()
    })
}

/// Whether the page's rotated lines are its content rather than margin furniture: they carry at
/// least 30% of its non-whitespace characters. Banners, stamps and vertical legends are a sliver
/// of a page; a table or figure set sideways is most of it.
pub(super) fn rotated_text_is_content(page: &ParsedPage) -> bool {
    let (mut rotated, mut all) = (0usize, 0usize);
    for line in &page.projected_lines {
        let n = line.text.chars().filter(|c| !c.is_whitespace()).count();
        all += n;
        if is_rotated_line(line) {
            rotated += n;
        }
    }
    all > 0 && rotated * 10 >= all * 3
}

/// Classify a single page's `ProjectedLine`s into blocks.
#[cfg(test)]
pub(super) fn classify_page(page: &ParsedPage, heading_map: &[(f32, u8)]) -> Vec<PositionedBlock> {
    classify_page_with_filters(
        page,
        heading_map,
        &std::collections::HashSet::new(),
        &[],
        crate::config::ImageMode::Placeholder,
        &std::collections::HashSet::new(),
    )
}

/// The lines to take off a page as running headers and footers: the single-page
/// chrome, and the lines repeated across pages (`compute_header_footer_set`) peeled
/// from each edge inward. A repeated line with a kept line of the page's own
/// between it and its edge is that page's text, not its header or footer: an
/// agenda's "Hall B, doors open 08:30" under each day's heading, or a section's
/// first lines that recur near the top of several pages.
fn running_lines_from_the_edges(
    page: &ParsedPage,
    header_footer: &std::collections::HashSet<String>,
    chrome_indices: &std::collections::HashSet<usize>,
) -> std::collections::HashSet<usize> {
    let lines = &page.projected_lines;
    let mut dropped = chrome_indices.clone();
    if header_footer.is_empty() {
        return dropped;
    }
    let shows_text = |i: usize| !lines[i].text.trim().is_empty();
    let top = |i: usize| lines[i].bbox.y;
    let bottom = |i: usize| lines[i].bbox.y + lines[i].bbox.height;
    // From the top down: a running header goes when every line wholly above it went too.
    let mut headers: Vec<usize> = (0..lines.len())
        .filter(|&i| !dropped.contains(&i) && is_running_header(&lines[i], page, header_footer))
        .collect();
    headers.sort_by(|&a, &b| top(a).total_cmp(&top(b)));
    for i in headers {
        let kept_above =
            (0..lines.len()).any(|j| shows_text(j) && !dropped.contains(&j) && bottom(j) <= top(i));
        if !kept_above {
            dropped.insert(i);
        }
    }
    // From the bottom up, the same for running footers.
    let mut footers: Vec<usize> = (0..lines.len())
        .filter(|&i| !dropped.contains(&i) && is_running_footer(&lines[i], page, header_footer))
        .collect();
    footers.sort_by(|&a, &b| bottom(b).total_cmp(&bottom(a)));
    for i in footers {
        let kept_below =
            (0..lines.len()).any(|j| shows_text(j) && !dropped.contains(&j) && top(j) >= bottom(i));
        if !kept_below {
            dropped.insert(i);
        }
    }
    dropped
}

/// The page's images that markdown places. A page-sized one is left out: it is
/// the page's background or scan, and is reported only in `images`; a
/// placeholder for it would stand in for the page's whole content.
pub(crate) fn placed_image_refs(
    page: &ParsedPage,
) -> impl Iterator<Item = &crate::types::ImageRef> {
    page.image_refs.iter().filter(|r| {
        !crate::extract::covers_page(
            r.bbox.width,
            r.bbox.height,
            page.page_width,
            page.page_height,
        )
    })
}

/// Same as `classify_page` but also strips lines matching a precomputed
/// running header/footer set. Use this when emitting a whole document so
/// repeating chrome (titles, page numbers) doesn't show up in every page.
///
/// `outline` is the document outline filtered to entries whose `page_index`
/// matches this page (or the full outline — out-of-page entries are
/// ignored). Heading promotion from struct tree + outline outranks the
/// font-size heading map.
pub fn classify_page_with_filters(
    page: &ParsedPage,
    heading_map: &[(f32, u8)],
    header_footer: &std::collections::HashSet<String>,
    outline: &[OutlineTarget],
    image_mode: crate::config::ImageMode,
    chrome_indices: &std::collections::HashSet<usize>,
) -> Vec<PositionedBlock> {
    let debug = *super::flags::DEBUG_MD;

    // TOC suppression: when ≥3 lines on this page look like TOC entries
    // (alpha body + trailing page-number), demote heading promotion so each
    // entry stays a paragraph instead of becoming a fake H1/H2. The TOC's
    // own title ("Contents", "Table of Contents") is shorter without a
    // trailing number — it falls through the size/bold heuristics with no
    // special handling needed.
    // Fallback TOC detection: when projection truncates the trailing page
    // numbers on TOC entries (common when entries use dot-leaders that the
    // projection eats), `page_is_toc` misses. If a `Contents` / `Table of
    // Contents` title is the first text on the page, treat the rest as TOC
    // entries even without page-number tails. Guard: don't fire if the page
    // has a substantial body paragraph (≥3 lines of ≥80 chars each) — that's
    // a real content page that just happens to mention "contents" near the
    // top.
    let toc_page = page_is_toc(page) || {
        let mut saw_title = false;
        let mut long_lines = 0usize;
        for line in &page.projected_lines {
            if is_rotated_line(line) {
                continue;
            }
            let t = line.text.trim();
            if t.is_empty() {
                continue;
            }
            if !saw_title {
                if is_toc_title(t) {
                    saw_title = true;
                    continue;
                }
                if t.chars().count() > 40 {
                    break;
                }
            } else if t.chars().count() >= 80 {
                // Dot-leader fragments ("`. . . . . . . .`") are part of
                // TOC layout, not body paragraphs — skip them.
                let alpha = t.chars().filter(|c| c.is_alphabetic()).count();
                let alpha_ratio = alpha as f32 / t.chars().count() as f32;
                if alpha_ratio < 0.3 {
                    continue;
                }
                long_lines += 1;
                if long_lines >= 3 {
                    saw_title = false;
                    break;
                }
            }
        }
        saw_title
    };

    // Strip running header/footer lines up-front so they don't leak into
    // table detection (a repeating two-column footer would otherwise look
    // like a 2-row table) or paragraph grouping.

    let need_filter = !header_footer.is_empty() || !chrome_indices.is_empty();
    let filtered_owned: Vec<ProjectedLine> = if !need_filter {
        Vec::new()
    } else {
        let dropped = running_lines_from_the_edges(page, header_footer, chrome_indices);
        page.projected_lines
            .iter()
            .enumerate()
            .filter(|(idx, _)| !dropped.contains(idx))
            .map(|(_, l)| l.clone())
            .collect()
    };
    let lines: &[ProjectedLine] = if !need_filter {
        &page.projected_lines
    } else {
        &filtered_owned
    };

    // Projection appends detached footers after all body lines. Filtering keeps
    // that order, so both slices can borrow their lines without a partition copy.
    // Keep footers outside table detection: extending a table region can lower
    // its validated coverage enough to reject the table.
    let footer_start = lines
        .iter()
        .position(|line| line.region_path == crate::projection::NUMERIC_FOOTER_PATH)
        .unwrap_or(lines.len());
    let (lines, footer_lines) = lines.split_at(footer_start);
    // Learned table model (`table_model`): its tables replace the heuristic detectors wherever
    // they lie. A projected line whose centre falls inside a model table is that table's text:
    // drop it from the region pipeline (so no detector re-finds it) and emit the table as a
    // y-positioned interruption, like the global ruled pass below.
    let mut model_tables: Vec<(f32, PositionedBlock)> = Vec::new();
    let mut model_edits: std::collections::HashMap<usize, Option<ProjectedLine>> =
        std::collections::HashMap::new();
    let pboxes = if page.model_tables.is_empty() {
        Vec::new()
    } else {
        line_page_boxes(page, lines)
    };
    let sboxes: Vec<Vec<Rect>> = lines
        .iter()
        .zip(&pboxes)
        .map(|(l, pb)| span_page_boxes(page, l, pb))
        .collect();
    // Boxes of neighbouring model tables can overlap (side by side, or stacked), and a projected
    // line can run across two of them. A span is therefore claimed once, over all tables, and
    // what no table claims is emitted once, after the last of them.
    let owners = if page.model_tables.len() > 1 {
        span_table_owners(&page.model_tables, lines, &pboxes, &sboxes)
    } else {
        std::collections::HashMap::new()
    };
    let contested: std::collections::HashSet<usize> = owners.keys().map(|&(i, _)| i).collect();
    let mut claims: Vec<TableClaim> = Vec::new();
    let mut claimed: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    for (ti, t) in page.model_tables.iter().enumerate() {
        // page coordinates: the model's boxes are in page space, while a projected line's
        // box can be in the projection's reflowed space (regions re-stacked: a Federal
        // Register page's lines sat ~780 pt below their text)
        let centred: Vec<usize> = (0..lines.len())
            .filter(|&i| {
                let o = &pboxes[i];
                in_table_box(&t.bbox, o.x + o.width / 2.0, o.y + o.height / 2.0)
            })
            .collect();
        let inside: Vec<usize> = (0..lines.len())
            .filter(|&i| {
                centred.binary_search(&i).is_ok()
                    || (0..lines[i].spans.len()).any(|k| owners.get(&(i, k)) == Some(&ti))
            })
            .collect();
        if inside.is_empty() {
            continue;
        }
        // a header band printed just above the table joins it (table_fix::absorb_header_band)
        let mut grid = t.grid.clone();
        // (text item, centre) of each span the table covers, to link to its cell
        let mut covered: Vec<(usize, f32, f32)> = Vec::new();
        let band = super::table_fix::absorb_header_band(&mut grid, lines, &pboxes, &model_edits);
        for &i in &band {
            model_edits.insert(i, None);
            let l = &lines[i];
            claimed.extend((0..l.spans.len()).map(|k| (i, k)));
            if l.span_item_indices.len() == l.spans.len() {
                for (sp, &item) in l.spans.iter().zip(&l.span_item_indices) {
                    if !sp.text.trim().is_empty() {
                        covered.push((item, sp.x + sp.width / 2.0, sp.y + sp.height / 2.0));
                    }
                }
            }
        }
        // Grid text is matched back to the lines span by span, as multisets (see `match_keys`):
        // covered spans are the table's, any span whose text the model left outside the table
        // survives as a (reduced) line, so nothing is silently dropped or emitted twice.
        let by_word = inside.iter().any(|i| contested.contains(i));
        let mut pool: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for key in grid.cells.iter().flat_map(|c| match_keys(&c.text, by_word)) {
            *pool.entry(key).or_default() += 1;
        }
        let mut claim = TableClaim {
            table: ti,
            grid,
            centred,
            inside,
            band: !band.is_empty(),
            by_word,
            pool,
            covered,
            lines: std::collections::BTreeSet::new(),
        };
        // text that overlaps another table's is matched to the cell it lies in first
        if claim.by_word {
            for i in claim.inside.clone() {
                claim.take(i, &lines[i], &sboxes[i], &mut claimed, true, |k| {
                    owners.get(&(i, k)).is_none_or(|&o| o == ti)
                });
            }
        }
        // a span nearest to another table's cells waits for that table
        for i in claim.inside.clone() {
            claim.take(i, &lines[i], &sboxes[i], &mut claimed, false, |k| {
                owners.get(&(i, k)).is_none_or(|&o| o == ti)
            });
        }
        for &i in &claim.lines {
            model_edits.insert(i, None);
        }
        claims.push(claim);
    }
    // A span its nearest table doesn't hold can still be in the grid of another one around it.
    for claim in claims.iter_mut().filter(|c| c.by_word) {
        for i in claim.centred.clone() {
            claim.take(i, &lines[i], &sboxes[i], &mut claimed, false, |_| true);
        }
    }
    // Leftover text of a line is emitted with the last table that claimed part of it.
    let last_claim: std::collections::HashMap<usize, usize> = claims
        .iter()
        .flat_map(|c| c.lines.iter().map(|&i| (i, c.table)))
        .collect();
    for claim in claims {
        if claim.lines.is_empty() && !claim.band {
            continue;
        }
        let (mut rows, header_rows) = claim.grid.to_span_rows();
        link_cells_to_items(&mut rows, &claim.covered);
        // placed in the flow at its first line's (projected) position, which equals b.y unless
        // the projection moved the region
        let first = if claim.centred.is_empty() {
            &claim.inside
        } else {
            &claim.centred
        };
        let flow_y = first
            .iter()
            .map(|&i| lines[i].bbox.y)
            .fold(f32::INFINITY, f32::min);
        model_tables.push((
            flow_y,
            PositionedBlock::new(
                Block::MergedTable { rows, header_rows },
                Some(page.model_tables[claim.table].bbox.clone()),
            ),
        ));
        // Leftover text inside the table's box is emitted in place as plain paragraphs: handed
        // back to the region pipeline it can be re-detected as a table spanning (and swallowing)
        // the model's own.
        for &i in &claim.lines {
            model_edits.insert(i, None);
            if last_claim.get(&i) != Some(&claim.table) {
                continue;
            }
            let rest: Vec<usize> = (0..lines[i].spans.len())
                .filter(|&k| !claimed.contains(&(i, k)))
                .collect();
            if let Some(l) = residual_line(&lines[i], &rest) {
                let y = l.bbox.y;
                let text = super::inline::escape_inline(&l.text);
                let block = Block::Paragraph {
                    text,
                    bold: l.all_bold,
                    italic: l.all_italic,
                };
                let mut pb = PositionedBlock::new(block, Some(l.bbox.clone()));
                pb.text_item_indices = l.span_item_indices.clone();
                model_tables.push((y, pb));
            }
        }
    }
    let model_owned: Option<Vec<ProjectedLine>> = if model_edits.is_empty() {
        None
    } else {
        Some(
            lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| match model_edits.get(&i) {
                    Some(edit) => edit.clone(),
                    None => Some(l.clone()),
                })
                .collect(),
        )
    };
    let lines: &[ProjectedLine] = model_owned.as_deref().unwrap_or(lines);

    // Global ruled-table pass. `detect_ruled_tables` is otherwise called per
    // xy_cut leaf, but a ruled table whose rows scatter across several leaves
    // never has its full text in any single leaf and gets rejected as
    // mostly-empty. Run it once over all lines, pull the consumed lines out of
    // the region pipeline, and emit each table as a y-positioned interruption.
    // Runs before cross-region merge so that pass (and the region indices its
    // runs carry) operate on the already-filtered line list.
    // Rule segments are extracted from the page graphics once and shared by
    // every table-detection pass below (global, per-region, leaf veto, bands).
    let rule_segments = super::tables::extract_rule_segments(&page.graphics);
    let mut global_ruled_tables: Vec<(f32, PositionedBlock)> = Vec::new();
    let mut global_ruled_consumed: std::collections::HashSet<usize> =
        std::collections::HashSet::new();
    for (run, consumed) in super::tables::detect_ruled_tables_global(
        lines,
        &rule_segments,
        page.page_width,
        page.page_height,
    ) {
        // Only rescue tables the per-region path can't see whole: those
        // whose rows scatter across ≥2 xy_cut leaves. A table living in a
        // single region is already handled (often better) by per-region
        // detection — replacing it here only risks regressions.
        let mut groups: std::collections::HashMap<&Vec<u16>, Vec<usize>> =
            std::collections::HashMap::new();
        for &i in &consumed {
            groups.entry(&lines[i].region_path).or_default().push(i);
        }
        if groups.len() < 2 {
            continue;
        }
        // A local table vetoes the global run only when it has at least two
        // columns, a material share of the lines, and at least 60% of the
        // global run's numeric cells. Newmark p91's local label grid has 20/29
        // filled cells but almost none of the values, which sit around
        // x=500–530 outside its x=72–500 grid. A true data-region table still
        // vetoes; a prose-fused decorative frame has few numbers to compare.
        // If the global run has no numbers, retain the filled-cell fallback.
        let already_handled = groups.values().any(|idxs| {
            if idxs.len() < 2 || idxs.len() * 4 < consumed.len() {
                return false;
            }
            let sub: Vec<ProjectedLine> = idxs.iter().map(|&i| lines[i].clone()).collect();
            let covers_global = |block: &Block| table_covers_global(block, &run.block);
            super::tables::detect_ruled_tables(
                &sub,
                &rule_segments,
                page.page_width,
                page.page_height,
            )
            .iter()
            .any(|r| table_column_count(&r.block) >= 2 && covers_global(&r.block))
                || super::tables::detect_tables(&sub)
                    .iter()
                    .any(|r| table_column_count(&r.block) >= 2 && covers_global(&r.block))
        });
        if already_handled {
            continue;
        }
        // Single-column gate. A decorative banner/frame around a prose
        // column (just a left+right border, no interior verticals) unions
        // into a 1-column "grid" whose lone cell is the whole paragraph
        // block. A real data table always has ≥2 columns; a 1-col ruled
        // region is a framed text box, never tabular. Word-count gating can't
        // be used here: genuine scattered description grids have equally long
        // cells.
        if table_column_count(&run.block) < 2 {
            continue;
        }
        let own: Vec<ProjectedLine> = consumed.iter().map(|&i| lines[i].clone()).collect();
        if model_vetoes_table(page, &own) {
            continue;
        }
        let top_y = consumed
            .iter()
            .map(|&i| lines[i].bbox.y)
            .fold(f32::INFINITY, f32::min);
        // The run's interstitials (a caption above a ruled grid, see
        // `tables::take_title_rows`) come from consumed lines, so they print
        // here, above the table. The sort below is stable, so they stay first.
        for note in run
            .interstitials
            .iter()
            .filter(|n| !n.text.trim().is_empty())
        {
            global_ruled_tables.push((
                top_y,
                PositionedBlock::sourced(
                    Block::Paragraph {
                        text: escape_inline(&collapse_whitespace(&note.text)),
                        bold: false,
                        italic: false,
                    },
                    note.bbox.clone(),
                    note.text_item_indices.clone(),
                ),
            ));
        }
        global_ruled_tables.push((
            top_y,
            PositionedBlock::sourced(run.block, run.bbox, run.item_indices),
        ));
        global_ruled_consumed.extend(consumed);
    }
    let global_ruled_owned: Option<Vec<ProjectedLine>> = if global_ruled_consumed.is_empty() {
        None
    } else {
        Some(
            lines
                .iter()
                .enumerate()
                .filter(|(i, _)| !global_ruled_consumed.contains(i))
                .map(|(_, l)| l.clone())
                .collect(),
        )
    };
    let lines: &[ProjectedLine] = global_ruled_owned.as_deref().unwrap_or(lines);

    // Cross-region table re-merge: when a V-cut sliced a table into sibling
    // leaves, fuse the slices back into single rows (one synthetic region)
    // before grouping. Each successful merge carries its own validated table
    // runs, which are handed to `classify_region` so emission is guaranteed
    // even for shapes the standard detectors would reject in normal flow.
    // TOC pages are skipped: their split number/title/page-number leaves
    // baseline-align perfectly and fuse into a convincing-but-wrong table.
    let mut cross_merged_owned: Option<Vec<ProjectedLine>> = None;
    // Paths are not unique: separate merges can share an ancestor.
    // Cache against the exact fused line range, updating it after each splice.
    let mut cross_region_runs: Vec<(std::ops::Range<usize>, Vec<super::tables::TableRun>)> =
        Vec::new();
    for _ in 0..3 {
        if toc_page {
            break;
        }
        let cur: &[ProjectedLine] = cross_merged_owned.as_deref().unwrap_or(lines);
        let Some(m) = super::cross_region::find_cross_region_table_merge(cur) else {
            break;
        };
        let mut next: Vec<ProjectedLine> = Vec::with_capacity(cur.len());
        next.extend_from_slice(&cur[..m.start]);
        let merged_start = m.start + m.before.len();
        let merged_end = merged_start + m.merged.len();
        let spliced_end = merged_end + m.after.len();
        next.extend(m.before);
        next.extend(m.merged);
        next.extend(m.after);
        next.extend_from_slice(&cur[m.end..]);
        cross_region_runs.retain_mut(|(range, _)| {
            if range.end <= m.start {
                true
            } else if range.start >= m.end {
                range.start = spliced_end + (range.start - m.end);
                range.end = spliced_end + (range.end - m.end);
                true
            } else {
                // A later merge consumed these rows; its runs replace theirs.
                false
            }
        });
        cross_region_runs.push((merged_start..merged_end, m.runs));
        cross_merged_owned = Some(next);
    }
    let lines: &[ProjectedLine] = cross_merged_owned.as_deref().unwrap_or(lines);

    // Region-grouped pipeline: split the filtered line list into contiguous
    // runs sharing a `region_path` (one xy_cut leaf each) and classify each
    // leaf as its own mini-page. Paragraph / list / code / heading state is
    // scoped per leaf so a column-wrap can't silently fuse two leaves into one
    // paragraph, and table detection runs per-leaf so a misfired borderless
    // table can't consume lines from a different leaf (otherwise a spurious
    // table starting in one column's footnote area eats the first lines of the
    // next column, dropping those words from any block). Cross-leaf merges
    // happen only in `stitch_regions` at the
    // end, where the rule is explicit and inspectable.
    let mut region_ranges: Vec<(usize, usize)> = Vec::new();
    {
        let mut s = 0;
        while s < lines.len() {
            let path = &lines[s].region_path;
            let mut e = s + 1;
            // Adjacent merges may share a path. Keep their validated table
            // slices separate so each exact-range cache remains usable.
            while e < lines.len()
                && lines[e].region_path == *path
                && !cross_region_runs
                    .iter()
                    .any(|(range, _)| range.start == e || range.end == e)
            {
                e += 1;
            }
            region_ranges.push((s, e));
            s = e;
        }
    }

    // Page-level interruptions (HRs from vector graphics + figure refs) need
    // to interleave with text by y-position. Collect once, then dispatch into
    // each region's classify call by y-band so they emit in the right slot.
    // Two interruptions belonging to *no* region (e.g. an HR in a margin band
    // that no leaf covers) are emitted between regions in y order.
    let mut all_interruptions: Vec<(f32, Interruption)> = detect_horizontal_rules(page)
        .into_iter()
        .map(|r| (r.y, Interruption::Hr(r)))
        .collect();
    if !matches!(image_mode, crate::config::ImageMode::Off) {
        for r in placed_image_refs(page) {
            all_interruptions.push((r.bbox.y, Interruption::Figure(r.clone())));
        }
    }
    global_ruled_tables.extend(model_tables);
    for (y, block) in global_ruled_tables {
        all_interruptions.push((y, Interruption::Table(block)));
    }
    all_interruptions.sort_by(|a, b| a.0.total_cmp(&b.0));

    // region_boundary_idx[k] = index into `blocks` where region k's first
    // block lives. Used by `stitch_regions` to know where to test cross-leaf
    // paragraph continuation. Stored alongside the region's last line so the
    // stitcher can use the same `continues_paragraph` cross-region rule that
    // governs intra-region merging — no second source of truth.
    let mut region_boundaries: Vec<usize> = Vec::new();
    let mut interrupt_cursor = 0usize;
    let mut blocks: Vec<PositionedBlock> = Vec::new();

    let push_interruption = |blocks: &mut Vec<PositionedBlock>, kind: Interruption| {
        blocks.push(positioned_interruption(kind));
    };

    for (rstart, rend) in region_ranges {
        let region_lines = &lines[rstart..rend];

        // Compute this region's y-extent so we can slot in interruptions that
        // fall above or inside it. xy_cut leaves are rectangular partitions,
        // so a leaf's y-band is well-defined.
        let mut y_min = f32::INFINITY;
        let mut y_max = f32::NEG_INFINITY;
        for l in region_lines {
            y_min = y_min.min(l.bbox.y);
            y_max = y_max.max(l.bbox.y + l.bbox.height);
        }

        // Emit any interruptions that sit above this region's top edge before
        // we start emitting the region's own blocks.
        while interrupt_cursor < all_interruptions.len()
            && all_interruptions[interrupt_cursor].0 < y_min
        {
            let (_, kind) = all_interruptions[interrupt_cursor].clone();
            push_interruption(&mut blocks, kind);
            interrupt_cursor += 1;
        }

        // Hand the region its in-band interruptions (y in [y_min, y_max]) so
        // the per-line loop can interleave them by y, matching the old
        // page-level behavior within a leaf.
        let mut region_interruptions: Vec<(f32, Interruption)> = Vec::new();
        while interrupt_cursor < all_interruptions.len()
            && all_interruptions[interrupt_cursor].0 <= y_max
        {
            region_interruptions.push(all_interruptions[interrupt_cursor].clone());
            interrupt_cursor += 1;
        }

        let region_start = blocks.len();
        let precomputed_tables = cross_region_runs
            .iter()
            .find(|(range, _)| *range == (rstart..rend))
            .map(|(_, runs)| runs.clone());
        let region_blocks = classify_region(
            region_lines,
            region_interruptions,
            page,
            &rule_segments,
            heading_map,
            outline,
            toc_page,
            debug,
            precomputed_tables,
        );
        if !region_blocks.is_empty() {
            region_boundaries.push(region_start);
            blocks.extend(region_blocks);
        }
    }

    // Trailing interruptions below the last region.
    while interrupt_cursor < all_interruptions.len() {
        let (_, kind) = all_interruptions[interrupt_cursor].clone();
        push_interruption(&mut blocks, kind);
        interrupt_cursor += 1;
    }

    // Appending here gives the footer its own final paragraph, outside table
    // detection and cross-column paragraph continuation.
    let mut blocks = stitch_regions(blocks, &region_boundaries);
    for b in blocks.iter_mut() {
        // A table with covered cells gets its clean-up and its decorations in
        // `merge_spanned_tables`, after the repeated-header split.
        if super::table_fix::has_covered_cells(&b.block) {
            super::table_fix::defer_fix(&mut b.block);
        } else {
            super::table_fix::fix_block(&mut b.block);
            super::table_fix::decorate_table_cells(&mut b.block, &page.text_items);
        }
    }
    blocks.extend(footer_lines.iter().map(|line| {
        PositionedBlock::sourced(
            Block::Paragraph {
                text: line.text.clone(),
                bold: false,
                italic: false,
            },
            Some(line.bbox.clone()),
            line.span_item_indices.clone(),
        )
    }));
    blocks
}

/// Turn an interruption into a positioned block. Both the page-level walker
/// and `FlowState::emit_before` funnel through here so the two emission paths
/// stay identical.
fn positioned_interruption(kind: Interruption) -> PositionedBlock {
    match kind {
        Interruption::Hr(rect) => PositionedBlock::new(Block::HorizontalRule, Some(rect)),
        Interruption::Figure(r) => PositionedBlock::new(
            Block::Figure {
                id: r.id,
                format: r.format,
            },
            Some(r.bbox),
        ),
        Interruption::Table(b) => b,
    }
}

/// Mutable per-line flow state threaded through `classify_region`: the active
/// paragraph accumulator, the active code run, and the current list run. The
/// flush/reset/emit methods live here so list-state resets collapse to method
/// calls; methods on the struct also sidestep the borrow-checker friction of
/// threading five `&mut Option<…>` cells through a free closure.
#[derive(Default)]
struct FlowState {
    paragraph: Option<ParaAccum>,
    code: Option<(Vec<String>, Option<Rect>, Vec<usize>)>,
    list_base_indent: Option<f32>,
    last_list_item_idx: Option<usize>,
    last_list_line: Option<usize>,
}

impl FlowState {
    /// Drop the active list run. A heading, table, code block, or paragraph
    /// break all terminate the current list.
    fn reset_list(&mut self) {
        self.list_base_indent = None;
        self.last_list_item_idx = None;
        self.last_list_line = None;
    }

    /// Emit the active paragraph (if it has non-blank content) and clear it.
    fn flush_paragraph(&mut self, blocks: &mut Vec<PositionedBlock>) {
        if let Some(mut acc) = self.paragraph.take()
            && !acc.raw.trim().is_empty()
        {
            let bbox = acc.bbox.clone();
            let items = std::mem::take(&mut acc.item_indices);
            blocks.push(PositionedBlock::sourced(
                paragraph_from_accum(acc),
                bbox,
                items,
            ));
        }
    }

    /// Emit the active code run (if non-empty) and clear it.
    fn flush_code(&mut self, blocks: &mut Vec<PositionedBlock>) {
        if let Some((lines, bbox, items)) = self.code.take()
            && !lines.is_empty()
        {
            let lang = detect_code_language(&lines);
            // Monospace body text (typewriter / Courier documents, forms, catalogues) is not code: emit it as
            // paragraphs, breaking where a line ends a sentence and the next starts a new one. Fencing it kept
            // every hard line break and a guessed language tag.
            if lang.is_none() && mono_run_reads_as_prose(&lines) {
                let mut para: Vec<&str> = Vec::new();
                let flush = |para: &mut Vec<&str>, blocks: &mut Vec<PositionedBlock>| {
                    if !para.is_empty() {
                        let text = super::inline::escape_inline(&para.join(" "));
                        blocks.push(PositionedBlock::new(
                            Block::Paragraph {
                                text,
                                bold: false,
                                italic: false,
                            },
                            bbox.clone(),
                        ));
                        para.clear();
                    }
                };
                for l in lines.iter().map(|l| l.trim()) {
                    if l.is_empty() {
                        flush(&mut para, blocks);
                        continue;
                    }
                    let starts_new = l.chars().next().is_some_and(|c| {
                        c.is_uppercase() || c.is_ascii_digit() || "•-*".contains(c)
                    });
                    if starts_new
                        && para
                            .last()
                            .is_some_and(|p| p.ends_with(['.', '!', '?', ':', ')']))
                    {
                        flush(&mut para, blocks);
                    }
                    para.push(l);
                }
                flush(&mut para, blocks);
                return;
            }
            blocks.push(PositionedBlock::sourced(
                Block::CodeBlock { lines, lang },
                bbox,
                items,
            ));
        }
    }

    /// Emit any interruptions whose y is at or above `before_y`, flushing the
    /// active paragraph/code/list state first so each lands as its own block.
    fn emit_before(
        &mut self,
        blocks: &mut Vec<PositionedBlock>,
        iter: &mut std::iter::Peekable<std::vec::IntoIter<(f32, Interruption)>>,
        before_y: f32,
    ) {
        while let Some((y, _)) = iter.peek() {
            if *y > before_y {
                break;
            }
            let (_, kind) = iter.next().unwrap();
            self.flush_paragraph(blocks);
            self.flush_code(blocks);
            self.reset_list();
            blocks.push(positioned_interruption(kind));
        }
    }
}

/// Classify the lines of a single xy_cut leaf into a sequence of blocks. All
/// per-line state (active paragraph, code run, list run, heading_run) is local
/// to this call — nothing crosses a leaf boundary except through the explicit
/// `stitch_regions` post-pass. Page-level signals (`heading_map`,
/// `struct_nodes`, `outline`, header/footer y-bands) are still consulted
/// because they're computed once per document.
#[allow(clippy::too_many_arguments)]
fn classify_region(
    lines: &[ProjectedLine],
    interruptions: Vec<(f32, Interruption)>,
    page: &ParsedPage,
    rule_segments: &super::tables::RuleSegments,
    heading_map: &[(f32, u8)],
    outline: &[OutlineTarget],
    toc_page: bool,
    debug: bool,
    precomputed_tables: Option<Vec<super::tables::TableRun>>,
) -> Vec<PositionedBlock> {
    let mut blocks: Vec<PositionedBlock> = Vec::new();
    let mut state = FlowState::default();
    let mut heading_run: Option<HeadingRun<'_>> = None;
    let rotated_content = rotated_text_is_content(page);
    // (first line, last line, outline level) for a fully verified title.
    let mut outline_heading_run: Option<(usize, usize, u8)> = None;
    // Track whether we've already emitted a TOC title on this page. Once seen,
    // any subsequent line matching `is_toc_title` (e.g. "Index", "List of
    // Figures") is a TOC entry pointing at that chapter, not another title,
    // and must stay suppressed.
    let mut toc_title_emitted = false;

    // Per-region table detection. Indices are local to `lines`. Page-level
    // graphics are still consulted for ruled-table detection because path
    // objects are page-coordinate; the detector intersects them against the
    // sub-list's line bboxes anyway.
    // When the learned table model ran on the page (it labels every unit), its tables already
    // replace the heuristics where they lie; elsewhere the heuristic detectors can still fire on
    // text the model judged not to be a table (multi-column prose read as a grid).
    // There only tables whose cells don't read as prose columns are kept (`Smart`).
    let heuristic = heuristic_tables_mode(page);
    let ruled_runs = match heuristic {
        // bordered text panels read as ruled tables too: same prose test as the borderless runs
        // A run with merged cells (`filled_without_merges` is `Some`) passed this
        // test on its build without merges (see `build_ruled_table_from`). Its
        // merged cells hold more words, so the test does not read them.
        HeuristicTables::Smart => {
            detect_ruled_tables(lines, rule_segments, page.page_width, page.page_height)
                .into_iter()
                .filter(|run| {
                    run.filled_without_merges.is_some() || !table_block_is_prose(&run.block)
                })
                .collect()
        }
        HeuristicTables::On => {
            detect_ruled_tables(lines, rule_segments, page.page_width, page.page_height)
        }
    };
    // Invalid cached spans must be redetected from these lines, not clamped:
    // stale cells could silently replace unrelated text.
    let precomputed_tables = precomputed_tables
        .filter(|runs| runs.iter().all(|r| r.start < r.end && r.end <= lines.len()));
    let borderless_runs = match heuristic {
        HeuristicTables::On => precomputed_tables
            .unwrap_or_else(|| detect_tables_banded(lines, rule_segments, page.page_height)),
        // keep the borderless detector's tables unless their cells read as prose columns
        HeuristicTables::Smart => precomputed_tables
            .unwrap_or_else(|| detect_tables_banded(lines, rule_segments, page.page_height))
            .into_iter()
            .filter(|run| !table_block_is_prose(&run.block))
            .collect(),
    };
    // A table that carries under 70% of the text of the lines it spans loses
    // the rest, since the loop below skips the span. Handing back lines no
    // cell took a word from cannot help when every line shares a word with
    // the cells, so such a run is read as text: every value kept, no grid.
    let (table_runs, vetoed): (Vec<_>, Vec<_>) = merge_table_runs(ruled_runs, borderless_runs)
        .into_iter()
        .filter(|run| run.start < run.end && run.end <= lines.len())
        .filter(|run| {
            super::tables::run_text_kept(run, lines)
                .is_none_or(|kept| kept >= super::tables::TABLE_MIN_TEXT_KEPT)
        })
        .partition(|run| {
            heuristic != HeuristicTables::Smart
                || !model_vetoes_table(page, &lines[run.start..run.end])
        });
    // A vetoed grid of side-by-side text lists reads column by column, not across the gutter
    // (once: the reordered lines are not reordered again).
    thread_local! {
        static REORDERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if let Some(reordered) = (!REORDERED.with(|r| r.get()))
        .then(|| {
            vetoed
                .iter()
                .find_map(|run| vetoed_columns_reordered(lines, run))
        })
        .flatten()
    {
        REORDERED.with(|r| r.set(true));
        let blocks = classify_region(
            &reordered,
            interruptions,
            page,
            rule_segments,
            heading_map,
            outline,
            toc_page,
            debug,
            None,
        );
        REORDERED.with(|r| r.set(false));
        return blocks;
    }

    // Region-wide pre-pass: which line indices carry a lettered/roman marker
    // (`a.`, `i.`) that belongs to a confirmed sequential list run. Only these
    // are treated as list items below — a lone `A.` / initial is left alone.
    // Lines already inside a detected table are excluded so enumerated table
    // footnotes (`(a)`, `(b)` below a table) aren't pulled out as a list,
    // which would disturb the table's row/track inference.
    let table_covered: std::collections::HashSet<usize> = table_runs
        .iter()
        .flat_map(|run| run.start..run.end)
        .collect();
    let ordered_list_lines = detect_ordered_list_lines(lines, &table_covered);

    const TABLE_HR_SUPPRESS_HEADROOM_ROWS: f32 = 4.0;
    let table_y_extents: Vec<(f32, f32)> = table_runs
        .iter()
        .map(|run| {
            let top_line = &lines[run.start];
            let row_h = top_line.bbox.height.max(super::MIN_ROW_HEIGHT_PT);
            let top = top_line.bbox.y - row_h * TABLE_HR_SUPPRESS_HEADROOM_ROWS;
            let last = &lines[run.end.saturating_sub(1).max(run.start)];
            let bot = last.bbox.y + last.bbox.height;
            (top, bot)
        })
        .collect();

    let mut table_iter = table_runs.into_iter().peekable();

    let in_table_band = |y: f32| {
        table_y_extents
            .iter()
            .any(|(top, bot)| y >= *top - 2.0 && y <= *bot + 2.0)
    };
    // Figures and rules inside a table's band would split it, so they go. A table never does:
    // its lines were already pulled out of the flow, so dropping it loses them (a TableNet table
    // whose band a smaller heuristic table overlaps vanished from the page).
    let mut region_interruptions: Vec<(f32, Interruption)> = interruptions
        .into_iter()
        .filter(|(y, kind)| matches!(kind, Interruption::Table(_)) || !in_table_band(*y))
        .collect();
    region_interruptions.sort_by(|a, b| a.0.total_cmp(&b.0));
    let interruption_positions: Vec<f32> = region_interruptions.iter().map(|(y, _)| *y).collect();
    let mut interruptions = region_interruptions.into_iter().peekable();

    // Outside tables, a line whose only sideways text is a stray OCR glyph
    // renders without it, instead of being skipped below as margin furniture.
    // Table runs were detected on the lines as projected and keep them.
    let upright: Vec<(usize, ProjectedLine)> = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !rotated_content && !table_covered.contains(i))
        .filter_map(|(i, line)| without_stray_sideways(line).map(|u| (i, u)))
        .collect();
    let upright_owned: Option<Vec<ProjectedLine>> = (!upright.is_empty()).then(|| {
        let mut owned = lines.to_vec();
        for (i, line) in upright {
            owned[i] = line;
        }
        owned
    });
    let lines: &[ProjectedLine] = upright_owned.as_deref().unwrap_or(lines);

    let mut idx = 0;
    while idx < lines.len() {
        if let Some(run) = table_iter.peek()
            && run.start == idx
        {
            // Flush any interruptions above this table's top edge first.
            let table_top = lines[run.start].bbox.y;
            state.emit_before(&mut blocks, &mut interruptions, table_top);
            state.flush_paragraph(&mut blocks);
            state.flush_code(&mut blocks);
            state.reset_list();
            let mut run = table_iter.next().unwrap();
            // Lines in the span that no cell took a word from (a note under
            // the table, a column the grid left out) go the same way.
            let left_out = super::tables::lines_left_out(&run, lines);
            run.interstitials.extend(left_out.into_iter().map(|i| {
                Cell::sourced(
                    lines[i].text.clone(),
                    lines[i].bbox.clone(),
                    super::tables::line_items_in_reading_order(&lines[i]),
                )
            }));
            // Prose lines the run stepped over between its header and body
            // sit inside `[run.start, run.end)`, which this loop skips — emit
            // each as its own paragraph ahead of the table so the text isn't
            // dropped. Interstitials carry raw text, like table cells, so they
            // get the escaping a plain paragraph gets.
            for note in run.interstitials {
                if note.text.is_empty() {
                    continue;
                }
                blocks.push(PositionedBlock::sourced(
                    Block::Paragraph {
                        text: escape_inline(&collapse_whitespace(&note.text)),
                        bold: false,
                        italic: false,
                    },
                    note.bbox,
                    note.text_item_indices,
                ));
            }
            blocks.push(PositionedBlock::sourced(
                run.block,
                run.bbox,
                run.item_indices,
            ));
            idx = run.end;
            continue;
        }
        let line_idx = idx;
        let line = &lines[line_idx];
        // Emit any interruptions that fall above this line.
        state.emit_before(&mut blocks, &mut interruptions, line.bbox.y);
        idx += 1;
        let text = line.text.trim();
        if text.is_empty() {
            continue;
        }
        // Skip rotated text (vertical sidebars, arXiv banners, watermarks).
        // Including it would either inject a paragraph of disconnected
        // characters or be misclassified as a heading. Not when rotated text
        // is the page's content (a table or figure set sideways): projection
        // has already turned it upright, and skipping it drops the page.
        if is_rotated_line(line) && !rotated_content {
            continue;
        }
        if debug {
            eprintln!(
                "[md] y={:.1} h={:.1} size={:.2} anchor={:?} indent={:.1} text={:?}",
                line.bbox.y,
                line.bbox.height,
                line.dominant_font_size,
                line.anchor,
                line.indent_x,
                text
            );
        }

        // Code block detection runs first so a mono heading-shaped line
        // (rare but plausible — e.g., a code identifier in a large mono font)
        // still becomes code. Mono content also wouldn't make a useful
        // heading.
        if line.all_mono {
            state.flush_paragraph(&mut blocks);
            state.reset_list();
            let code = state.code.get_or_insert_with(Default::default);
            code.0.push(line.text.trim_end().to_string());
            Rect::extend(&mut code.1, &line.bbox);
            code.2.extend_from_slice(&line.span_item_indices);
            continue;
        }
        // Any non-mono line ends the current code block (if any).
        state.flush_code(&mut blocks);

        // Decorative divider / flourish lines (`* * * *`, a lone em-dash).
        // Handled before heading/paragraph classification so the ornament
        // neither glues onto the next paragraph nor gets promoted to a heading.
        if let Some(is_rule) = decorative_divider_kind(text) {
            state.flush_paragraph(&mut blocks);
            state.reset_list();
            heading_run = None;
            if is_rule {
                blocks.push(PositionedBlock::sourced(
                    Block::HorizontalRule,
                    Some(line.bbox.clone()),
                    line.span_item_indices.clone(),
                ));
            }
            if debug {
                eprintln!(
                    "[md decorative] {} '{}'",
                    if is_rule { "rule" } else { "drop" },
                    text.chars().take(40).collect::<String>(),
                );
            }
            continue;
        }

        // Priority chain: tagged-PDF struct tree → outline → font-size map.
        let tagged_level = struct_heading_level(line, &page.struct_nodes);
        // Caption lines ("Figure 7", "Table 3.") are routinely set in a
        // distinct (and slightly larger) font that lands them in the
        // font-size heading map. Suppress font-size promotion for them;
        // outline / struct-tree signals still win since those are explicit.
        let is_first_toc_title = is_toc_title(text) && !toc_title_emitted;
        let toc_suppress = toc_page && !is_first_toc_title;
        // Outline entries on a TOC page are the TOC itself — every entry
        // prefix-matches an outline target ("Introduction", "Part I", ...).
        // Promoting them to `##` shreds the document's heading structure (a
        // TOC page is just `# Contents`). Tagged-PDF struct levels are explicit
        // and still win.
        let outline_match = if tagged_level.is_none() && !toc_suppress {
            outline_heading_match(line, page.page_height, outline, text, None)
        } else {
            None
        };
        if let Some(entry) = outline_match
            && let Some(end) = complete_outline_heading(
                lines,
                line_idx,
                entry,
                page,
                outline,
                &table_covered,
                &interruption_positions,
            )
        {
            outline_heading_run = Some((line_idx, end, entry.level));
        }
        let continuation_level = outline_heading_run
            .and_then(|(start, end, level)| (line_idx > start && line_idx <= end).then_some(level));
        let outline_level = tagged_level
            .or_else(|| outline_match.map(|entry| entry.level))
            .or(continuation_level);
        // Rotated lines (margin stamps like a sideways "arXiv:…" watermark) are
        // excluded from `build_heading_map`, but their size can still coincide
        // with a map entry built from horizontal text. Suppress font-size
        // promotion for them so they don't surface as spurious headings.
        let size_level =
            if is_caption_line(text) || toc_suppress || is_rotated_line(line) || line.in_figure {
                None
            } else {
                heading_level_for(heading_size_of(line), heading_map)
            };
        // Guard against height-jitter false headings: a line that flows from
        // the previous line (same paragraph) AND starts lowercase is a
        // mid-paragraph continuation, not a heading — even if its
        // height-estimated size jittered into a heading slot. A real heading
        // has a break above it and is capitalized, so it won't satisfy both.
        // Outline / struct-tree levels are explicit and bypass this guard.
        let size_level = size_level.filter(|_| {
            let starts_lower = text.chars().next().is_some_and(|c| c.is_lowercase());
            let prev = state
                .paragraph
                .as_ref()
                .map(|p| &p.last)
                .or(state.last_list_line.map(|i| &lines[i]));
            // A previous line ending in a mid-word hyphen wrap means this
            // line is its continuation regardless of capitalization
            // ("…SOLAR 10.7 Billion-" / "Parameter Model: We have…").
            let prev_hyphen_wrap = prev.is_some_and(|p| ends_hyphenated(&p.text));
            // `prev` is the *live body paragraph* (or list line) immediately
            // above, so it only exists mid-paragraph — never right after a
            // heading. A lowercase line that *completes a sentence* (ends with
            // terminal punctuation) while its predecessor is left open (no
            // terminal punctuation) is a wrapped sentence tail, not a heading —
            // even when a centered short tail's large left-edge indent defeats
            // `continues_paragraph` ("…journalistic or" → "scholarly works.").
            // Requiring the tail to end a sentence keeps genuine lowercase
            // headings (which rarely end in `.`/`!`/`?`) promoted.
            let sentence_tail = starts_lower
                && ends_sentence_final(text)
                && prev.is_some_and(|p| !ends_sentence_final(&p.text));
            let is_continuation =
                prev.is_some_and(|p| continues_paragraph(p, line)) || sentence_tail;
            !((starts_lower || prev_hyphen_wrap) && is_continuation)
        });
        // Long-text guard: a real heading is a label, not a sentence with
        // multiple clauses. Footnotes / citations / captions that happen to
        // be set slightly larger than body text (e.g. a 10.7pt citation
        // over a 9pt body) score as the smallest heading level in the size
        // map; without a length cap they emit as `##`-shaped sentences.
        // Threshold is generous — book titles and long subsection labels
        // can run 100+ chars — but a 200-char citation is unambiguously
        // not a heading.
        let size_level = size_level.filter(|_| text.chars().count() <= HEADING_MAX_TEXT_CHARS);
        // Attribution lines under figures/charts are never section headings,
        // even when the chart caption font is slightly above body size.
        let size_level =
            size_level.filter(|_| !crate::markdown_layout::headings::is_attribution_line(text));
        // Run-in label guard: a size-promoted line that contains a mid-line
        // ". " followed by ≥3 more words AND ends with a mid-word "-" wrap
        // is almost always a paragraph leading with a bold run-in label
        // ("Base model. Any n-layer transformer architec-"), not a section
        // heading. Both signals must fire — a heading occasionally has either
        // on its own (e.g. abbreviation periods, intentional hyphen).
        let size_level = size_level.filter(|_| {
            let has_mid_sentence = text.contains(". ") || text.contains(": ");
            let mid_word_wrap = text.trim_end().ends_with('-');
            !(has_mid_sentence && mid_word_wrap)
        });
        // On a page whose sizes are estimated from box heights (scans, OCR) a line ending in an
        // attached hyphen is the first half of a token, not a finished heading: promoted, it
        // splits the token across a heading and the paragraph below ("…pyridine-3-" /
        // "carbonitrile 4a …"). Left in the paragraph, the join keeps it whole.
        let open_hyphen_scan = line.font_size_is_estimated && ends_open_hyphen(text);
        let size_level = size_level.filter(|_| !open_hyphen_scan);
        // A standalone "Contents" / "Table of Contents" / "Index" line is
        // almost always a real H1, even when `page_is_toc` is false — many
        // TOCs list entries without inline trailing page numbers, so the
        // page-level detector misses them. `is_toc_title` matches the *entire*
        // trimmed line against an exact whitelist, so it can't fire mid-prose.
        let toc_title_level = if is_first_toc_title { Some(1u8) } else { None };
        if is_first_toc_title {
            toc_title_emitted = true;
        }
        // Learned block classes (joint layout model): a confident "text" call demotes a
        // font-size heading, a confident heading call promotes a line no size rule caught (scans
        // with no font sizes, body-size headings). Tagged / outline levels stay authoritative.
        let model = model_heading(page, line);
        // a promoted line must not be the next line of the paragraph above (a wrapped sentence's
        // tail or a continuation line the model scored as heading-like)
        let continues_live_paragraph = state
            .paragraph
            .as_ref()
            .map(|p| &p.last)
            .or(state.last_list_line.map(|i| &lines[i]))
            .is_some_and(|p| continues_paragraph(p, line));
        // Demotion trusts the model over the font only where the font is weak evidence: a
        // height-estimated size (scans, OCR) jitters into the heading map, while a real Tf size
        // well above body is a heading the model may simply not know the style of (question
        // headings, slide titles).
        let demote = model.is_some_and(|m| m.0 <= m.3) && line.font_size_is_estimated;
        let size_level = size_level.filter(|_| !demote);
        let model_level = model
            .filter(|&(ph, _, promote, _)| {
                outline_level.is_none()
                    && size_level.is_none()
                    && !toc_suppress
                    && ph >= promote
                    && text.chars().count() <= HEADING_MAX_TEXT_CHARS
                    && !is_caption_line(text)
                    && !continues_live_paragraph
                    // a sentence's end, or a ")" closing a "(" on an earlier line, is prose torn
                    // from a paragraph, not a heading
                    && !ends_sentence_final(text)
                    && !open_hyphen_scan
                    && text.matches(')').count() <= text.matches('(').count()
            })
            .map(|(ph, pt, _, _)| {
                if pt * 2.0 > ph {
                    1
                } else {
                    heading_level_for(heading_size_of(line), heading_map)
                        .unwrap_or((heading_map.len() as u8 + 1).clamp(1, MAX_HEADING_LEVELS as u8))
                }
            });
        let level = outline_level
            .or(size_level)
            .or(model_level)
            .or(toc_title_level)
            .map(|l| l.clamp(1, MAX_HEADING_LEVELS as u8));
        let mut demoted_heading = false;
        // Unconditional wrap-continuation merge: when the previous block is a
        // live heading_run and this line continues it (same font, same region,
        // tight gap), merge regardless of whether this line itself qualifies
        // as a heading. Catches body-size wrap continuations of bold headings
        // ("Cellular Cycle\nand Replication") where line 2 has the same
        // sub-body size and would otherwise emit as a stray bold paragraph.
        // Gate the unconditional merge: only fold body-sized continuations that
        // *look* like the rest of a heading, not body prose. `continues_heading`
        // only enforces structural agreement (font/bold/region/gap), so a body
        // paragraph that happens to share those traits (e.g. a heading followed
        // by an all-bold body paragraph) would otherwise be absorbed.
        // Reject the candidate if it starts a list item (`l.`, `1.`, `· `…) or
        // contains a mid-sentence period — both are unambiguous prose signals
        // and never appear inside a real wrapped heading.
        let cont_looks_like_heading = parse_list_marker(text).is_none() && !text.contains(". ");
        // The heading is only "directly above" when no paragraph is pending:
        // `blocks.last()` stays the heading while a paragraph accumulates.
        let heading_directly_above = state.paragraph.is_none();
        if level.is_none()
            && cont_looks_like_heading
            && heading_directly_above
            && let Some(run) = heading_run
            && continues_heading(&lines[run.last_line], line)
            && let Some(PositionedBlock {
                block:
                    Block::Heading {
                        level: last_level,
                        text: htext,
                    },
                bbox: heading_bbox,
                text_item_indices: heading_items,
            }) = blocks.last_mut()
            && *last_level == run.level
        {
            // The continuation line is part of the same heading.
            Rect::extend(heading_bbox, &line.bbox);
            let combined_chars = htext.chars().count() + 1 + text.chars().count();
            if combined_chars <= HEADING_MAX_TEXT_CHARS {
                if debug {
                    eprintln!(
                        "[MD heading-wrap-uncond] merge h{} '{}' <- '{}' (prev_idx={} cur_idx={} combined={})",
                        run.level,
                        htext.chars().take(40).collect::<String>(),
                        text.chars().take(60).collect::<String>(),
                        run.last_line,
                        line_idx,
                        combined_chars
                    );
                }
                append_inline_continuation(htext, text, &collapse_whitespace(text));
                heading_items.extend_from_slice(&line.span_item_indices);
                heading_run = Some(HeadingRun {
                    last_line: line_idx,
                    ..run
                });
                continue;
            }
        }
        if let Some(level) = level {
            // Only a complete match to a different bookmark is an unambiguous
            // new heading; preserve the normal fallback for partial matches.
            let starts_new_outline = heading_run
                .and_then(|run| run.outline)
                .zip(outline_match)
                .is_some_and(|(previous, current)| {
                    !std::ptr::eq(previous, current)
                        && normalize_outline_text(text) == normalize_outline_text(&current.title)
                });
            // Merge a wrapped continuation into the heading directly above when
            // it flows as one block: same level, the heading is still the last
            // emitted block, and the line continues the paragraph. A real
            // section heading is followed by body text (which breaks the run),
            // so only a genuinely multi-line heading/caption merges here.
            // Without `heading_directly_above`, demotion below would overwrite
            // the pending paragraph and drop its text.
            // Two lines matching different bookmarks begin distinct headings.
            if heading_directly_above
                && !starts_new_outline
                && let Some(run) = heading_run
                && run.level == level
                && continues_heading(&lines[run.last_line], line)
                && let Some(PositionedBlock {
                    block:
                        Block::Heading {
                            level: last_level,
                            text: htext,
                        },
                    text_item_indices: heading_items,
                    bbox: heading_bbox,
                    ..
                }) = blocks.last_mut()
                && *last_level == level
            {
                // Length guard: a wrapped multi-line heading is fine, but a
                // run that grows past `HEADING_MAX_TEXT_CHARS` is almost
                // certainly a footnote/citation block whose font is only
                // slightly above body (e.g. 10.7pt over 9pt body). Demote
                // the existing heading block back to a paragraph and let
                // the current line continue that paragraph below. The
                // first line scored as a solo heading because it was under
                // the limit on its own; only the second-or-later line tips
                // the cumulative content into footnote territory.
                let combined_chars = htext.chars().count() + 1 + text.chars().count();
                if combined_chars > HEADING_MAX_TEXT_CHARS {
                    let demoted = std::mem::take(htext);
                    let item_indices = std::mem::take(heading_items);
                    blocks.pop();
                    state.paragraph = Some(ParaAccum {
                        raw: demoted.clone(),
                        inline: demoted,
                        last: lines[run.last_line].clone(),
                        uniform: None,
                        bbox: Some(lines[run.last_line].bbox.clone()),
                        item_indices,
                    });
                    heading_run = None;
                    demoted_heading = true;
                } else {
                    Rect::extend(heading_bbox, &line.bbox);
                    append_inline_continuation(htext, text, &collapse_whitespace(text));
                    heading_items.extend_from_slice(&line.span_item_indices);
                    heading_run = Some(HeadingRun {
                        last_line: line_idx,
                        ..run
                    });
                    continue;
                }
            }
            if !demoted_heading {
                state.flush_paragraph(&mut blocks);
                state.reset_list();
                if debug {
                    eprintln!(
                        "[MD heading-emit size/outline] h{} idx={} '{}' size={:.2}",
                        level,
                        line_idx,
                        text.chars().take(80).collect::<String>(),
                        line.dominant_font_size,
                    );
                }
                blocks.push(PositionedBlock::sourced(
                    Block::Heading {
                        level,
                        text: collapse_whitespace(text),
                    },
                    Some(line.bbox.clone()),
                    line.span_item_indices.clone(),
                ));
                heading_run = Some(HeadingRun {
                    level,
                    last_line: line_idx,
                    outline: outline_match,
                });
                continue;
            }
        }

        // List item? Bullets/decimals come from `parse_list_marker`; lettered
        // and roman markers are only accepted when the region pre-pass
        // confirmed them as part of a sequential run.
        let list_marker: Option<(bool, String, String)> = parse_list_marker(text)
            .map(|(o, m, r)| (o, m, r.to_string()))
            .or_else(|| {
                if ordered_list_lines.contains(&line_idx) {
                    split_ordered_marker_for_emit(text).map(|(m, r)| (true, m, r))
                } else {
                    None
                }
            });
        if let Some((ordered, marker, rest)) = list_marker {
            let rest = rest.as_str();
            // Numbered bold-section heading: "1. **Foo**" / "5. **The dynamics**".
            // When the post-marker body is uniformly bold + body-sized,
            // standalone (paragraph-break gap above and below), short, and
            // mostly alpha, treat it as a heading rather than the first item
            // of an ordered list. Without this, decimal-numbered section
            // headings in technical/legal/scientific PDFs silently emit as
            // ordered list items and lose all heading structure.
            if ordered
                && !toc_suppress
                && looks_like_numbered_bold_heading(
                    line,
                    rest,
                    state
                        .paragraph
                        .as_ref()
                        .map(|p| &p.last)
                        .or(state.last_list_line.map(|i| &lines[i])),
                )
            {
                state.flush_paragraph(&mut blocks);
                state.reset_list();
                let level = (heading_map.len() as u8 + 1).clamp(1, MAX_HEADING_LEVELS as u8);
                blocks.push(PositionedBlock::sourced(
                    Block::Heading {
                        level,
                        text: collapse_whitespace(text),
                    },
                    Some(line.bbox.clone()),
                    line.span_item_indices.clone(),
                ));
                continue;
            }
            state.flush_paragraph(&mut blocks);
            let base = *state.list_base_indent.get_or_insert(line.indent_x);
            let level = (((line.indent_x - base) / LIST_INDENT_STEP_PT)
                .round()
                .max(0.0)) as u8;
            state.last_list_item_idx = Some(blocks.len());
            state.last_list_line = Some(line_idx);
            // Render the list-item text via the inline pipeline so per-span
            // emphasis surfaces. We strip the marker from `rest` (already
            // done by `parse_list_marker`), but emphasis lives on `line.spans`,
            // which still contain the marker span — render the line and then
            // peel the marker off the front of the rendered string.
            let item_text = render_list_item_text(line, &marker, rest);
            blocks.push(PositionedBlock::sourced(
                Block::ListItem {
                    ordered,
                    marker,
                    level,
                    text: item_text,
                    bold: false,
                    italic: false,
                },
                Some(line.bbox.clone()),
                line.span_item_indices.clone(),
            ));
            continue;
        }

        // Continuation of a list item: same gap/font rules as paragraphs, but
        // hanging-indent tolerant. Wrapped bodies either left-flush below the
        // marker (footnote style) or align under the marker's text (indented
        // right) — `continues_list_item` accepts both.
        if let Some(item_idx) = state.last_list_item_idx
            && let Some(prev_idx) = state.last_list_line
            && continues_list_item(&lines[prev_idx], line)
            && let Some(item) = blocks.get_mut(item_idx)
            && let Block::ListItem {
                text: prev_text, ..
            } = &mut item.block
        {
            // De-hyphenate against the prior rendered text, then append the
            // inline-styled continuation.
            let cont_inline = render_line_inline(line);
            append_inline_continuation(prev_text, text, &cont_inline);
            // The wrapped line belongs to the same item, so it grows its box.
            Rect::extend(&mut item.bbox, &line.bbox);
            item.text_item_indices
                .extend_from_slice(&line.span_item_indices);
            state.last_list_line = Some(line_idx);
            continue;
        }

        // Bold body-size heading. Section headings in academic / technical
        // PDFs are routinely body-sized + bold (e.g. "Abstract",
        // "1 Introduction"); without this rule they look just like a bold
        // first sentence of a paragraph. Runs after list-marker detection so
        // bold bullet items stay as list items.
        let prev_for_gap = state
            .paragraph
            .as_ref()
            .map(|p| &p.last)
            .or(state.last_list_line.map(|i| &lines[i]));
        let next_for_gap = lines.get(idx);
        if !toc_suppress
            && looks_like_bold_heading(line, prev_for_gap, next_for_gap)
            && !model_heading(page, line).is_some_and(|m| m.0 <= m.3)
        {
            state.flush_paragraph(&mut blocks);
            state.reset_list();
            // Level: one deeper than the deepest size-based level we already
            // have. With an empty heading_map this lands on H1; with a full
            // 6-level map it caps at H6.
            let level = (heading_map.len() as u8 + 1).clamp(1, MAX_HEADING_LEVELS as u8);
            if debug {
                eprintln!(
                    "[MD heading-emit bold] h{} idx={} '{}' size={:.2}",
                    level,
                    line_idx,
                    text.chars().take(80).collect::<String>(),
                    line.dominant_font_size,
                );
            }
            blocks.push(PositionedBlock::sourced(
                Block::Heading {
                    level,
                    text: collapse_whitespace(text),
                },
                Some(line.bbox.clone()),
                line.span_item_indices.clone(),
            ));
            // Arm the heading_run so a wrapped continuation on the next line
            // merges into this heading instead of emitting as a second one.
            heading_run = Some(HeadingRun {
                level,
                last_line: line_idx,
                outline: None,
            });
            continue;
        }

        match state.paragraph.as_mut() {
            Some(acc)
                if continues_paragraph(&acc.last, line)
                    || continues_hyphen_wrap(&acc.last, line) =>
            {
                append_to_paragraph(acc, line);
            }
            _ => {
                state.flush_paragraph(&mut blocks);
                state.reset_list();
                let inline = render_line_inline(line);
                let raw = collapse_whitespace(text);
                // Strike, underline, mono, and script have no block-level Paragraph flag,
                // so a line carrying any of them must keep the per-line `inline` rendering
                // rather than take the uniform raw-text fast path.
                let uniform = line_uniform_style(line)
                    .filter(|s| !s.strike && !s.underline && !s.mono && !s.sup && !s.sub)
                    .map(|s| (s.bold, s.italic));
                state.paragraph = Some(ParaAccum {
                    raw,
                    inline,
                    bbox: Some(line.bbox.clone()),
                    last: line.clone(),
                    uniform,
                    item_indices: line.span_item_indices.clone(),
                });
            }
        }
    }

    state.flush_paragraph(&mut blocks);
    state.flush_code(&mut blocks);
    // Flush any trailing interruptions that sat below the last text line.
    state.emit_before(&mut blocks, &mut interruptions, f32::INFINITY);
    blocks
}

/// Classify a line that is *purely decorative* — no alphanumeric content, made
/// up only of divider symbols (`* * * *`, `———`, `____`). Returns:
///   - `Some(true)`  → a section divider (≥3 symbols): emit a thematic break.
///   - `Some(false)` → a lone 1–2 char, drop it, tool small
///   - `None`        → not decorative; classify normally.
///
/// Without this, a `* * * *` divider line flows into the paragraph accumulator
/// and glues the ornament onto the start of the following paragraph, and a lone
/// decorative dash gets size-promoted to a `# -` heading.
fn decorative_divider_kind(text: &str) -> Option<bool> {
    let mut symbols = 0usize;
    for c in text.chars() {
        if c.is_whitespace() {
            continue;
        }
        if c.is_alphanumeric() || !is_divider_symbol(c) {
            return None;
        }
        symbols += 1;
    }
    if symbols == 0 {
        return None;
    }
    Some(symbols >= 3)
}

/// Characters treated as decorative divider/ornament glyphs. Deliberately
/// conservative — excludes `.`, `=`, `~`, `+`, `#` which carry meaning elsewhere
/// (dot leaders, ellipses, setext-ish rules, headers).
fn is_divider_symbol(c: char) -> bool {
    matches!(
        c,
        '*' | '-' | '_' | '–' | '—' | '•' | '·' | '●' | '▪' | '■' | '◦' | '★' | '☆'
    )
}

/// Best-effort language hint for a fenced code block, used as the fence
/// info-string. Conservative: returns `Some` only when the body carries
/// strong, language-specific signals; otherwise `None` (bare fence). This
/// feeds markdown consumers that key off the language tag (e.g. syntax
/// highlighting).
/// A monospace run that reads as prose rather than code: lines of several words, almost no code punctuation.
fn mono_run_reads_as_prose(lines: &[String]) -> bool {
    let nonempty: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    if nonempty.is_empty() {
        return false;
    }
    // CJK prose sets every character full-width, so it reads as monospace, and has no spaces to
    // count words by: a run that is largely CJK text is prose, never code
    let (cjk, visible) = nonempty.iter().flat_map(|l| l.chars()).filter(|c| !c.is_whitespace()).fold(
        (0usize, 0usize),
        |(k, n), c| {
            let is_cjk = matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' | '\u{FF00}'..='\u{FFEF}');
            (k + is_cjk as usize, n + 1)
        },
    );
    if visible > 0 && cjk * 10 >= visible * 3 {
        return true;
    }
    let words: usize = nonempty.iter().map(|l| l.split_whitespace().count()).sum();
    let chars: usize = nonempty
        .iter()
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).count())
        .sum();
    let symbols: usize = nonempty
        .iter()
        .map(|l| l.chars().filter(|c| "{}[];=<>|\\$^~`".contains(*c)).count())
        .sum();
    let wordy_lines = nonempty
        .iter()
        .filter(|l| l.split_whitespace().count() >= 4)
        .count();
    (words as f32 / nonempty.len() as f32) >= 4.0
        && (symbols as f32) < 0.02 * chars as f32
        && wordy_lines * 2 >= nonempty.len()
}

fn detect_code_language(lines: &[String]) -> Option<String> {
    let body = lines.join("\n");
    let trimmed = body.trim_start();

    // JSON: starts with a brace/bracket and reads as an object/array with
    // quoted keys. Checked first because `{`/`[` are unambiguous openers.
    if let Some(first) = trimmed.chars().find(|c| !c.is_whitespace())
        && (first == '{' || first == '[')
        && body.contains("\":")
        && body.matches('{').count() + body.matches('[').count() >= 1
    {
        return Some("json".to_string());
    }

    // C / C++: preprocessor includes, namespace qualifiers, stream ops.
    let cpp_hits = [
        "#include",
        "std::",
        "int main",
        "nullptr",
        "->",
        "::",
        "template<",
    ]
    .iter()
    .filter(|s| body.contains(**s))
    .count();
    if cpp_hits >= 2 {
        return Some("cpp".to_string());
    }

    // Python: keyword-led lines, f-strings, comprehensions, dunder/`self.`.
    let py_signals = [
        "self.", "import ", "from ", "def ", "class ", "print(", "lambda ", "elif ", "f'", "f\"",
        "__", " for ", "len(", "sorted(", "range(",
    ];
    let py_hits = py_signals.iter().filter(|s| body.contains(**s)).count();
    // A colon-terminated control line (`if ...:`, `for ...:`, `def ...:`) is a
    // strong Python tell that other curly-brace languages lack.
    let py_colon_block = lines.iter().any(|l| {
        let t = l.trim_end();
        t.ends_with(':')
            && [
                "if ", "for ", "while ", "def ", "class ", "elif ", "else", "try", "except",
                "with ",
            ]
            .iter()
            .any(|kw| t.trim_start().starts_with(kw))
    });
    if py_hits >= 2 || (py_hits >= 1 && py_colon_block) {
        return Some("python".to_string());
    }

    None
}

/// Cross-region merging. Walks the concatenated block stream and, at each
/// region boundary, tries to fuse the last block of region A with the first
/// block of region B when they represent one logical unit split across leaves.
/// This is the *only* place per-region scoping is relaxed — every other
/// detector now treats a region as a hard wall — so the merge rules here are
/// deliberately narrow and inspectable.
///
/// Currently supports:
/// - **Paragraph → Paragraph**: same cross-region rule as
///   `continues_paragraph`'s `region_path != region_path` arm: the previous
///   paragraph ends mid-sentence (no terminal punctuation) and the next
///   starts lowercase. Heals a column wrap losing its tail to a separate
///   block.
/// - **Hyphen splice**: previous paragraph ends `<letter>-` and next starts
///   ASCII-lowercase. Already handled in `render_blocks` for the adjacent
///   case, but doing it here too lets the merged block flow through the
///   uniform paragraph-rendering path and avoids a `\n\n` slipping in when
///   the renderer sees an intervening non-paragraph block.
///
/// Lists, code blocks, headings, and tables are *not* fused across regions.
/// A bullet point split across columns is rare and a false merge is worse
/// than a true split; a table split across leaves indicates a projection-side
/// issue better fixed there than papered over here.
fn stitch_regions(blocks: Vec<PositionedBlock>, region_starts: &[usize]) -> Vec<PositionedBlock> {
    if region_starts.len() <= 1 {
        return blocks;
    }
    let boundary_set: std::collections::HashSet<usize> =
        region_starts.iter().skip(1).copied().collect();
    let mut out: Vec<PositionedBlock> = Vec::with_capacity(blocks.len());
    for (i, block) in blocks.into_iter().enumerate() {
        if boundary_set.contains(&i)
            && let Some(prev) = out.last_mut()
            && let (
                Block::Paragraph {
                    text: prev_text, ..
                },
                Block::Paragraph {
                    text: cur_text,
                    bold: false,
                    italic: false,
                },
            ) = (&mut prev.block, &block.block)
        {
            // Either merge below fuses the two blocks, so the survivor covers
            // both leaves. Computed up front because `prev_text` borrows
            // `prev` for the rest of the arm.
            let merged_bbox = match (&prev.bbox, &block.bbox) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (some, None) | (None, some) => some.clone(),
            };
            let prev_trim = prev_text.trim_end();
            let starts_lower = cur_text
                .trim_start()
                .chars()
                .next()
                .is_some_and(|c| c.is_lowercase());
            // Hyphen-splice path: a mid-word soft hyphen break across the
            // leaf boundary. Drop the hyphen, join with no separator.
            if is_soft_hyphen_break(prev_text, cur_text) {
                // Pop the trailing `-` (it may have whitespace after it from
                // a previous trim, so re-trim).
                while prev_text.ends_with(|c: char| c.is_whitespace()) {
                    prev_text.pop();
                }
                prev_text.pop(); // the '-'
                prev_text.push_str(cur_text.trim_start());
                prev.bbox = merged_bbox;
                prev.text_item_indices
                    .extend_from_slice(&block.text_item_indices);
                continue;
            }
            // A hard hyphen (`pyridine-3-` + `carbonitrile`): one token, hyphen kept.
            if ends_open_hyphen(prev_text) && starts_lower {
                while prev_text.ends_with(|c: char| c.is_whitespace()) {
                    prev_text.pop();
                }
                prev_text.push_str(cur_text.trim_start());
                prev.bbox = merged_bbox;
                prev.text_item_indices
                    .extend_from_slice(&block.text_item_indices);
                continue;
            }
            let ends_open = !prev_trim.ends_with(|c: char| {
                matches!(
                    c,
                    '.' | '!' | '?' | ':' | ';' | '”' | '"' | ')' | ']' | '。' | '』' | '」'
                )
            });
            if ends_open && starts_lower {
                prev_text.push(' ');
                prev_text.push_str(cur_text.trim_start());
                prev.bbox = merged_bbox;
                prev.text_item_indices
                    .extend_from_slice(&block.text_item_indices);
                continue;
            }
        }
        out.push(block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::blocks::{Block, render_blocks};
    use super::super::headings::{build_heading_map, compute_body_size};
    use super::super::repetition::compute_header_footer_set;
    use super::super::test_helpers::{
        header_footer_page, line, line_with_spans, mono_line, page, page_with_graphics, stroke,
        styled_line,
    };
    use super::*;
    use crate::types::TextItem;

    /// A page 100pt tall (header band to 12pt, footer band from 88pt) holding
    /// `(text, y)` lines, 3pt high each.
    fn banded_page(n: usize, lines: &[(&str, f32)]) -> ParsedPage {
        let mut p = page(
            lines
                .iter()
                .map(|&(t, y)| line(t, 50.0, y, 3.0, 3.0))
                .collect(),
        );
        p.page_number = n;
        p.page_height = 100.0;
        p
    }

    fn peeled(pages: &[ParsedPage], page: usize) -> Vec<String> {
        let set = compute_header_footer_set(pages);
        let dropped = running_lines_from_the_edges(&pages[page], &set, &Default::default());
        let mut texts: Vec<String> = dropped
            .iter()
            .map(|&i| pages[page].projected_lines[i].text.clone())
            .collect();
        texts.sort();
        texts
    }

    #[test]
    fn a_repeated_line_under_a_pages_own_heading_is_kept() {
        let days = ["Monday", "Tuesday", "Wednesday"];
        let pages: Vec<_> = days
            .iter()
            .enumerate()
            .map(|(n, day)| {
                banded_page(
                    n + 1,
                    &[
                        ("Spring Forum", 1.0),
                        (day, 5.0),
                        ("Hall B, doors open at nine", 9.0),
                        ("Talks, lunch and workshops.", 50.0),
                    ],
                )
            })
            .collect();
        assert_eq!(peeled(&pages, 1), ["Spring Forum"]);
    }

    #[test]
    fn a_two_line_running_header_goes_whole() {
        let pages: Vec<_> = (1..=3)
            .map(|n| {
                banded_page(
                    n,
                    &[
                        ("Spring Forum", 1.0),
                        ("Programme", 5.0),
                        ("Talks, lunch and workshops.", 50.0),
                    ],
                )
            })
            .collect();
        assert_eq!(peeled(&pages, 2), ["Programme", "Spring Forum"]);
    }

    #[test]
    fn a_repeated_line_above_a_pages_own_last_line_is_kept() {
        let pages: Vec<_> = ["Monday", "Tuesday", "Wednesday"]
            .iter()
            .enumerate()
            .map(|(n, day)| {
                banded_page(
                    n + 1,
                    &[
                        ("Talks, lunch and workshops.", 50.0),
                        ("Contact the info desk", 89.0),
                        (&format!("Printed for {day}"), 93.0),
                        ("Spring Forum handout", 97.0),
                    ],
                )
            })
            .collect();
        assert_eq!(peeled(&pages, 0), ["Spring Forum handout"]);
    }

    fn image_ref(x: f32, y: f32, width: f32, height: f32) -> crate::types::ImageRef {
        crate::types::ImageRef {
            id: "p1_1".into(),
            bbox: crate::types::Rect {
                x,
                y,
                width,
                height,
            },
            obj_index: 0,
            format: "jpg".into(),
            pixel_width: 1240,
            pixel_height: 1754,
            rotation: 0.0,
            jpeg_bytes: None,
            raw_bytes: None,
            bits_per_pixel: 24,
            colorspace: 0,
        }
    }

    fn figures(p: &ParsedPage) -> usize {
        classify_page(p, &[])
            .iter()
            .filter(|b| matches!(b.block, Block::Figure { .. }))
            .count()
    }

    #[test]
    fn a_page_sized_image_is_not_a_figure() {
        let mut p = page(vec![line(
            "Scanned invoice 114, total 4 350 EUR.",
            72.0,
            100.0,
            12.0,
            11.0,
        )]);
        p.image_refs = vec![image_ref(0.0, 0.0, 612.0, 792.0)];
        assert_eq!(figures(&p), 0);
    }

    #[test]
    fn an_image_beside_text_is_a_figure() {
        let mut p = page(vec![line(
            "A caption under the picture.",
            72.0,
            420.0,
            12.0,
            11.0,
        )]);
        p.image_refs = vec![image_ref(72.0, 100.0, 300.0, 300.0)];
        assert_eq!(figures(&p), 1);
    }

    // Hand-built multi-sibling paths exercise cache collisions. The binary
    // control uses the child indices emitted by the current XY-cut projector;
    // this fixture does not reproduce projection from a PDF.
    #[test]
    fn synthetic_separate_tables_with_common_region_path() {
        for counts in [[8, 7], [7, 8], [8, 8]] {
            for binary_paths in [false, true] {
                separate_tables_with_common_region_path(counts, binary_paths);
            }
        }
    }

    fn separate_tables_with_common_region_path(counts: [usize; 2], binary_paths: bool) {
        let mut lines = Vec::new();
        for (table, count, top) in [(0, counts[0], 100.0), (1, counts[1], 400.0)] {
            for side in 0..2 {
                for row in 0..count {
                    let label = format!("Item{table}row{row}");
                    let number = format!("{}", 100 + table * 10 + row);
                    let cells = if side == 0 {
                        vec![(label.as_str(), 50.0)]
                    } else {
                        vec![(number.as_str(), 250.0), ("42", 350.0)]
                    };
                    let mut l = line_with_spans(&cells, top + row as f32 * 20.0, 10.0);
                    l.region_path = if binary_paths {
                        if table == 0 {
                            vec![0, side as u16]
                        } else {
                            vec![1, 1, side as u16]
                        }
                    } else {
                        vec![(table * 3 + side) as u16, 0]
                    };
                    lines.push(l);
                }
            }
            if table == 0 {
                let mut divider = line("Separate section", 50.0, 320.0, 10.0, 10.0);
                divider.region_path = if binary_paths { vec![1, 0] } else { vec![2] };
                lines.push(divider);
            }
        }
        let p = page(lines);
        let blocks = classify_page(&p, &[]);
        let md = render_blocks(&blocks);
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b.block, Block::Table { .. }))
                .count(),
            2,
            "{md}"
        );
        for (table, count) in counts.into_iter().enumerate() {
            for row in 0..count {
                assert_eq!(
                    md.matches(&format!("Item{table}row{row}")).count(),
                    1,
                    "{md}"
                );
                assert_eq!(
                    md.matches(&format!("{}", 100 + table * 10 + row)).count(),
                    1,
                    "{md}"
                );
            }
        }
        assert!(md.contains("Separate section"), "{md}");
    }

    #[test]
    fn synthetic_adjacent_direct_tables_keep_cached_runs() {
        for binary_paths in [false, true] {
            let mut lines = Vec::new();
            for table in 0..2 {
                for side in 0..2 {
                    for row in 0..4 {
                        let text = match (side, row) {
                            (0, 0) => "Area".to_string(),
                            (1, 0) => "Competence".to_string(),
                            (0, _) => format!("{row}. Sample label T{table}"),
                            _ => format!(
                                "{row}.1 Valuing sustainability {row}.2 Supporting fairness"
                            ),
                        };
                        let mut l = line_with_spans(
                            &[(&text, if side == 0 { 50.0 } else { 250.0 })],
                            100.0 + table as f32 * 300.0 + row as f32 * 50.0,
                            10.0,
                        );
                        l.region_path = if binary_paths {
                            vec![table, side]
                        } else {
                            vec![table * 2 + side, 0]
                        };
                        lines.push(l);
                    }
                }
            }
            let blocks = classify_page(&page(lines), &[]);
            let md = render_blocks(&blocks);
            assert_eq!(
                blocks
                    .iter()
                    .filter(|b| matches!(b.block, Block::Table { .. }))
                    .count(),
                2,
                "{md}"
            );
            for table in 0..2 {
                for row in 1..4 {
                    assert_eq!(
                        md.matches(&format!("{row}. Sample label T{table}")).count(),
                        1,
                        "{md}"
                    );
                }
            }
        }
    }

    #[test]
    fn blocks_report_the_region_they_were_read_from() {
        // Same shape as the heading/paragraph case below: an 18pt title, a
        // two-line paragraph, then a separate paragraph further down.
        let p = page(vec![
            line("Title of the document goes here", 50.0, 50.0, 18.0, 18.0),
            line("First sentence of the para-", 50.0, 80.0, 10.0, 10.0),
            line("graph continues here.", 50.0, 92.0, 10.0, 10.0),
            line("Another paragraph.", 50.0, 130.0, 10.0, 10.0),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);

        let bbox = |i: usize| blocks[i].bbox.clone().expect("block should be located");
        // The heading is one line: its own band.
        let h = bbox(0);
        assert_eq!((h.y, h.height), (50.0, 18.0));
        // The paragraph wraps two lines, so it spans from the top of the first
        // to the bottom of the second (80.0 → 92.0 + 10.0), not just one line.
        let para = bbox(1);
        assert_eq!((para.y, para.height), (80.0, 22.0));
        // The following paragraph keeps its own band rather than inheriting it.
        let next = bbox(2);
        assert_eq!((next.y, next.height), (130.0, 10.0));
    }

    #[test]
    fn horizontal_rule_reports_the_stroke_it_came_from() {
        let lines = vec![
            line("before the rule", 50.0, 100.0, 10.0, 10.0),
            line("after the rule", 50.0, 300.0, 10.0, 10.0),
        ];
        let p = page_with_graphics(lines, vec![stroke(50.0, 200.0, 450.0, 200.0, 0.5)]);
        let blocks = classify_page(&p, &[]);
        let hr = blocks
            .iter()
            .find(|b| matches!(b.block, Block::HorizontalRule))
            .expect("expected an HR block");
        // The rule carries the drawn stroke's x-extent, not just its y.
        let r = hr.bbox.clone().expect("HR should be located");
        assert_eq!(r.y, 200.0);
        assert_eq!(r.x, 50.0);
        assert_eq!(r.width, 400.0);
    }

    #[test]
    fn classify_emits_heading_and_paragraph() {
        let p = page(vec![
            line("Title of the document goes here", 50.0, 50.0, 18.0, 18.0),
            line("First sentence of the para-", 50.0, 80.0, 10.0, 10.0),
            line("graph continues here.", 50.0, 92.0, 10.0, 10.0),
            line("Another paragraph.", 50.0, 130.0, 10.0, 10.0),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 3);
        match &blocks[0].block {
            Block::Heading { level, text } => {
                assert_eq!(*level, 1);
                assert_eq!(text, "Title of the document goes here");
            }
            other => panic!("expected heading, got {other:?}"),
        }
        match &blocks[1].block {
            Block::Paragraph { text: t, .. } => {
                assert!(t.contains("paragraph continues"), "got: {t}");
                assert!(!t.contains("para-"), "de-hyphenation failed: {t}");
            }
            other => panic!("expected paragraph, got {other:?}"),
        }
        match &blocks[2].block {
            Block::Paragraph { text: t, .. } => assert_eq!(t, "Another paragraph."),
            other => panic!("expected paragraph, got {other:?}"),
        }
    }

    #[test]
    fn paragraph_break_on_big_gap() {
        let p = page(vec![
            line("Line A.", 50.0, 80.0, 10.0, 10.0),
            line("Line B.", 50.0, 200.0, 10.0, 10.0),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn classify_emits_list_items() {
        let p = page(vec![
            line("Intro line.", 50.0, 50.0, 10.0, 10.0),
            line("• first bullet", 60.0, 80.0, 10.0, 10.0),
            line("• second bullet", 60.0, 92.0, 10.0, 10.0),
            line("◦ nested item", 72.0, 104.0, 10.0, 10.0),
            line("• back to top", 60.0, 116.0, 10.0, 10.0),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        let list_items: Vec<&Block> = blocks
            .iter()
            .map(|b| &b.block)
            .filter(|b| matches!(b, Block::ListItem { .. }))
            .collect();
        assert_eq!(list_items.len(), 4);
        if let Block::ListItem { level, text, .. } = list_items[0] {
            assert_eq!(*level, 0);
            assert_eq!(text, "first bullet");
        } else {
            panic!();
        }
        // The "- nested item" line is indented +12pt from the base bullet.
        if let Block::ListItem { level, .. } = list_items[2] {
            assert_eq!(*level, 1);
        } else {
            panic!();
        }
    }

    #[test]
    fn classify_emits_code_block() {
        let p = page(vec![
            line("Intro line.", 50.0, 50.0, 10.0, 10.0),
            mono_line("    let x = 1;", 80.0),
            mono_line("    let y = x + 2;", 92.0),
            line("After the code.", 50.0, 120.0, 10.0, 10.0),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        // Expect: Paragraph("Intro line."), CodeBlock(2 lines), Paragraph("After...")
        assert_eq!(blocks.len(), 3);
        match &blocks[1].block {
            Block::CodeBlock { lines, .. } => {
                assert_eq!(lines.len(), 2);
                assert!(lines[0].contains("let x = 1;"));
                assert!(lines[1].contains("let y = x + 2;"));
            }
            other => panic!("expected code block, got {other:?}"),
        }
        let s = render_blocks(&blocks);
        assert!(s.contains("```\n    let x = 1;"));
        assert!(s.ends_with("After the code."));
    }

    #[test]
    fn detect_code_language_classifies_common_langs() {
        let py = vec![
            "self.mm_list = sorted([x for x in self.files_list])".to_string(),
            "self.mm_total = len(self.mm_list)".to_string(),
        ];
        assert_eq!(detect_code_language(&py).as_deref(), Some("python"));

        let py_block = vec![
            "if item.total > 0:".to_string(),
            "    print('many')".to_string(),
        ];
        assert_eq!(detect_code_language(&py_block).as_deref(), Some("python"));

        let json = vec![
            "{".to_string(),
            "    \"formatVersion\": \"1.0\",".to_string(),
            "}".to_string(),
        ];
        assert_eq!(detect_code_language(&json).as_deref(), Some("json"));

        let cpp = vec![
            "#include <vector>".to_string(),
            "std::vector<int> v;".to_string(),
        ];
        assert_eq!(detect_code_language(&cpp).as_deref(), Some("cpp"));

        // Ambiguous / unknown content stays untagged (bare fence).
        let unknown = vec!["let x = 1;".to_string(), "let y = x + 2;".to_string()];
        assert_eq!(detect_code_language(&unknown), None);
    }

    #[test]
    fn classify_marks_paragraph_bold_when_all_lines_bold() {
        let mut a = line("Bold line one.", 50.0, 50.0, 10.0, 10.0);
        let mut b = line("bold continuation.", 50.0, 62.0, 10.0, 10.0);
        // Mark the underlying spans as bold so per-span style detection sees
        // it — the new inline pipeline reads from `spans`, not the per-line
        // `all_bold` shortcut flag.
        let bold_span = TextItem {
            text: "x".into(),
            font_name: Some("Arial-Bold".into()),
            ..Default::default()
        };
        a.spans = vec![bold_span.clone()];
        b.spans = vec![bold_span];
        a.all_bold = true;
        b.all_bold = true;
        let p = page(vec![a, b]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 1);
        match &blocks[0].block {
            Block::Paragraph { bold, italic, .. } => {
                assert!(*bold);
                assert!(!*italic);
            }
            other => panic!("expected paragraph, got {other:?}"),
        }
        let s = render_blocks(&blocks);
        assert!(s.starts_with("**") && s.ends_with("**"), "got: {s}");
    }

    #[test]
    fn detects_simple_borderless_table() {
        let lines = vec![
            line_with_spans(
                &[("Name", 50.0), ("Age", 150.0), ("City", 250.0)],
                100.0,
                10.0,
            ),
            line_with_spans(
                &[("Alice", 50.0), ("30", 150.0), ("NYC", 250.0)],
                115.0,
                10.0,
            ),
            line_with_spans(&[("Bob", 50.0), ("25", 150.0), ("LA", 250.0)], 130.0, 10.0),
        ];
        let p = page(lines);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 1, "got: {blocks:?}");
        match &blocks[0].block {
            Block::Table { header, rows } => {
                // Header isn't bold so no header row promoted.
                assert!(header.is_none());
                assert_eq!(rows.len(), 3);
                assert_eq!(rows[0][0], "Name");
                assert_eq!(rows[1][2], "NYC");
            }
            other => panic!("expected table, got {other:?}"),
        }
    }

    #[test]
    fn global_ruled_table_survives_single_column_leaf_veto() {
        let rows = [
            ("Account", "2024", "2023"),
            ("Cash", "$1,000", "$900"),
            ("Debt", "$500", "$600"),
            ("Equity", "$500", "$300"),
        ];
        let mut label_lines = Vec::new();
        let mut current_value_lines = Vec::new();
        let mut prior_value_lines = Vec::new();
        for (row_idx, (label, current, prior)) in rows.iter().enumerate() {
            let y = 100.0 + row_idx as f32 * 25.0;
            let mut label_line = line_with_spans(&[(*label, 100.0)], y, 10.0);
            label_line.region_path = vec![0];
            label_lines.push(label_line);

            let mut current_value = line_with_spans(&[(*current, 323.0)], y, 8.0);
            current_value.region_path = vec![1];
            current_value_lines.push(current_value);

            let mut prior_value = line_with_spans(&[(*prior, 354.0)], y, 8.0);
            prior_value.region_path = vec![2];
            prior_value_lines.push(prior_value);
        }
        label_lines.extend(current_value_lines);
        label_lines.extend(prior_value_lines);

        let mut graphics = Vec::new();
        for y in [90.0, 115.0, 140.0, 165.0, 190.0] {
            graphics.push(stroke(80.0, y, 380.0, y, 0.5));
        }
        for x in [80.0, 320.0, 350.0, 380.0] {
            graphics.push(stroke(x, 90.0, x, 190.0, 0.5));
        }
        let page = page_with_graphics(label_lines, graphics);
        let rule_segments = super::super::tables::extract_rule_segments(&page.graphics);
        let label_leaf = &page.projected_lines[..rows.len()];
        let label_runs = detect_ruled_tables(
            label_leaf,
            &rule_segments,
            page.page_width,
            page.page_height,
        );
        assert!(
            label_runs
                .iter()
                .any(|run| table_column_count(&run.block) == 1),
            "the label leaf should independently form a single-column ruled run: {label_runs:?}"
        );
        assert!(super::super::tables::detect_tables(label_leaf).is_empty());

        let blocks = classify_page(&page, &[]);
        let table = blocks
            .iter()
            .find_map(|block| match &block.block {
                Block::Table { header, rows } => Some((header, rows)),
                _ => None,
            })
            .expect("the global ruled pass should emit the scattered table");

        let (header, rows) = table;
        let col_count = header
            .as_ref()
            .map(Vec::len)
            .or_else(|| rows.first().map(Vec::len))
            .unwrap_or(0);
        assert!(col_count >= 2, "expected multiple columns, got {table:?}");
        let cells = header
            .iter()
            .flat_map(|cells| cells.iter())
            .chain(rows.iter().flat_map(|row| row.iter()))
            .map(|cell| cell.text.as_str())
            .collect::<Vec<_>>();
        assert!(
            cells.contains(&"$1,000"),
            "missing current value: {cells:?}"
        );
        assert!(cells.contains(&"$900"), "missing prior value: {cells:?}");
    }

    #[test]
    fn global_veto_uses_filled_cells_when_numeric_count_is_zero() {
        let local = Block::Table {
            header: None,
            rows: vec![vec!["Label".into(), "Description".into()]],
        };
        let global = Block::Table {
            header: None,
            rows: vec![vec!["Label".into(), "Current".into(), "Prior".into()]],
        };
        assert_eq!(numeric_filled_cell_count(&global), 0);
        assert!(table_covers_global(&local, &global));

        let sparse_local = Block::Table {
            header: None,
            rows: vec![vec!["Label".into(), "".into()]],
        };
        assert!(!table_covers_global(&sparse_local, &global));
    }

    #[test]
    fn global_veto_numeric_coverage_distinguishes_data_from_prose_frame() {
        let global = Block::Table {
            header: None,
            rows: vec![vec![
                "Asset".into(),
                "100".into(),
                "200".into(),
                "300".into(),
                "400".into(),
                "500".into(),
            ]],
        };
        let data_region = Block::Table {
            header: None,
            rows: vec![vec!["100".into(), "200".into(), "300".into()]],
        };
        let prose_frame = Block::Table {
            header: None,
            rows: vec![vec![
                "Narrative".into(),
                "1".into(),
                "Additional prose".into(),
                "Footer".into(),
            ]],
        };

        assert!(table_covers_global(&data_region, &global));
        assert!(filled_cell_count(&prose_frame) as f32 >= 0.6 * filled_cell_count(&global) as f32);
        assert!(!table_covers_global(&prose_frame, &global));
    }

    #[test]
    fn global_ruled_table_survives_sparse_two_column_leaf_veto() {
        let rows = [
            ("Account", "Current Period", Some("$900"), None, None),
            ("Cash", "Cash Position", Some("$1,000"), None, None),
            ("Debt", "Long-Term Debt", None, None, Some("$600")),
            ("Equity", "1", None, None, Some("$100")),
        ];
        let mut label_lines = Vec::new();
        let mut middle_value_lines = Vec::new();
        let mut last_value_lines = Vec::new();
        for (row_idx, (label, first, second, third, fourth)) in rows.iter().enumerate() {
            let y = 100.0 + row_idx as f32 * 25.0;
            let mut label_line = line_with_spans(&[(*label, 100.0), (*first, 160.0)], y, 10.0);
            label_line.region_path = vec![0];
            label_lines.push(label_line);

            let middle_spans: Vec<(&str, f32)> = [(*second, 230.0), (*third, 300.0)]
                .into_iter()
                .filter_map(|(text, x)| text.map(|text| (text, x)))
                .collect();
            if !middle_spans.is_empty() {
                let mut middle_values = line_with_spans(&middle_spans, y, 8.0);
                middle_values.region_path = vec![1];
                middle_value_lines.push(middle_values);
            }

            if let Some(text) = fourth {
                let mut last_value = line_with_spans(&[(*text, 370.0)], y, 8.0);
                last_value.region_path = vec![2];
                last_value_lines.push(last_value);
            }
        }
        label_lines.extend(middle_value_lines);
        label_lines.extend(last_value_lines);

        let mut graphics = Vec::new();
        for y in [90.0, 115.0, 140.0, 165.0, 190.0] {
            graphics.push(stroke(80.0, y, 430.0, y, 0.5));
        }
        for x in [80.0, 150.0, 220.0, 290.0, 360.0, 430.0] {
            graphics.push(stroke(x, 90.0, x, 190.0, 0.5));
        }
        let page = page_with_graphics(label_lines, graphics);
        let label_leaf = &page.projected_lines[..rows.len()];
        let label_runs = super::super::tables::detect_tables(label_leaf);
        let label_run = label_runs
            .iter()
            .find(|run| table_column_count(&run.block) == 2)
            .expect("the label leaf should independently form a two-column table");
        assert_eq!(filled_cell_count(&label_run.block), 8);
        assert_eq!(numeric_filled_cell_count(&label_run.block), 1);

        let rule_segments = super::super::tables::extract_rule_segments(&page.graphics);
        let global_run = super::super::tables::detect_ruled_tables_global(
            &page.projected_lines,
            &rule_segments,
            page.page_width,
            page.page_height,
        )
        .into_iter()
        .find(|(run, _)| table_column_count(&run.block) == 5)
        .expect("the page-wide detector should find the five-column table")
        .0;
        assert!(
            filled_cell_count(&label_run.block) as f32
                >= 0.6 * filled_cell_count(&global_run.block) as f32,
            "the old filled-cell criterion would veto this global run"
        );
        assert!(
            (numeric_filled_cell_count(&label_run.block) as f32)
                < 0.6 * numeric_filled_cell_count(&global_run.block) as f32,
            "the label-side table should not cover the global numeric cells"
        );

        let blocks = classify_page(&page, &[]);
        let table = blocks
            .iter()
            .find_map(|block| match &block.block {
                Block::Table { header, rows } => Some((header, rows)),
                _ => None,
            })
            .expect("the global ruled pass should emit the fuller scattered table");
        let (header, rows) = table;
        let col_count = header
            .as_ref()
            .map(Vec::len)
            .or_else(|| rows.first().map(Vec::len))
            .unwrap_or(0);
        assert_eq!(col_count, 5, "expected the label and four value columns");
        let cells = header
            .iter()
            .flat_map(|cells| cells.iter())
            .chain(rows.iter().flat_map(|row| row.iter()))
            .map(|cell| cell.text.as_str())
            .collect::<Vec<_>>();
        for value in ["$900", "$1,000", "$600", "$100"] {
            assert!(
                cells.iter().any(|cell| cell.contains(value)),
                "missing {value}: {cells:?}"
            );
        }
    }

    #[test]
    fn a_stray_sideways_glyph_leaves_with_its_item() {
        let mut l = line_with_spans(
            &[
                ("L", 50.0),
                ("Current", 80.0),
                ("A-001", 150.0),
                ("Smith", 230.0),
            ],
            155.0,
            10.0,
        );
        l.spans[0].rotation = 90.0;
        l.span_item_indices = vec![4, 5, 6, 7];
        let upright = without_stray_sideways(&l).unwrap();
        assert_eq!(upright.text, "Current A-001 Smith");
        assert_eq!(upright.span_item_indices, vec![5, 6, 7]);
    }

    #[test]
    fn a_detached_numeric_footer_keeps_its_items() {
        let mut body = line("Body text of the page.", 50.0, 100.0, 10.0, 10.0);
        body.span_item_indices = vec![0];
        let mut footer = line("12", 300.0, 760.0, 10.0, 10.0);
        footer.region_path = crate::projection::NUMERIC_FOOTER_PATH.to_vec();
        footer.span_item_indices = vec![1];
        let blocks = classify_page(&page(vec![body, footer]), &[]);
        let last = blocks.last().unwrap();
        assert!(matches!(&last.block, Block::Paragraph { text, .. } if text == "12"));
        assert_eq!(last.text_item_indices, vec![1]);
    }

    #[test]
    fn full_format_strips_header_footer() {
        let pages = vec![
            header_footer_page(1, "Acme Confidential", "Page 1 of 2", "First page body."),
            header_footer_page(2, "Acme Confidential", "Page 2 of 2", "Second page body."),
        ];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let set = compute_header_footer_set(&pages);
        let blocks = classify_page_with_filters(
            &pages[0],
            &map,
            &set,
            &[],
            crate::config::ImageMode::Placeholder,
            &std::collections::HashSet::new(),
        );
        let s = render_blocks(&blocks);
        assert!(!s.contains("Acme Confidential"), "got: {s}");
        assert!(!s.contains("Page 1 of 2"), "got: {s}");
        assert!(s.contains("First page body."));
    }

    #[test]
    fn classify_paragraph_with_mid_line_bold() {
        // First line has a bold word mid-line → not uniformly styled; paragraph
        // should emit baked-in `**bold**` inside the text and `bold=false` at
        // the block level.
        let a = styled_line(
            &[
                ("a sentence with a", 50.0, Some("Arial")),
                ("bold", 180.0, Some("Arial-Bold")),
                ("word in it.", 230.0, Some("Arial")),
            ],
            50.0,
            10.0,
        );
        let p = page(vec![a]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 1, "got: {blocks:?}");
        match &blocks[0].block {
            Block::Paragraph { text, bold, italic } => {
                assert!(!*bold, "mixed-style paragraph shouldn't set block bold");
                assert!(!*italic);
                assert!(text.contains("**bold**"), "got: {text}");
            }
            other => panic!("expected paragraph, got {other:?}"),
        }
    }

    #[test]
    fn classify_list_item_strips_marker_under_emphasis() {
        // Whole bullet line is bold (marker + text). Rendered text should be
        // wrapped, with the marker dropped (the renderer prints it).
        let l = styled_line(
            &[
                ("•", 60.0, Some("Arial-Bold")),
                ("important item", 80.0, Some("Arial-Bold")),
            ],
            50.0,
            10.0,
        );
        let p = page(vec![l]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 1);
        match &blocks[0].block {
            Block::ListItem { text, .. } => {
                assert_eq!(text, "**important item**");
            }
            other => panic!("expected list item, got {other:?}"),
        }
    }

    #[test]
    fn hr_emitted_between_lines_by_y_order() {
        let lines = vec![
            line("before the rule", 50.0, 100.0, 10.0, 10.0),
            line("after the rule", 50.0, 300.0, 10.0, 10.0),
        ];
        // Stroke between the two lines, far from either's baseline.
        let p = page_with_graphics(lines, vec![stroke(50.0, 200.0, 450.0, 200.0, 0.5)]);
        let blocks = classify_page(&p, &[]);
        let has_hr = blocks
            .iter()
            .position(|b| matches!(b.block, Block::HorizontalRule));
        assert!(has_hr.is_some(), "expected an HR block, got {blocks:?}");
        // HR must land between the two paragraphs, not before/after both.
        let pos = has_hr.unwrap();
        assert!(pos > 0 && pos < blocks.len() - 1);
    }

    #[test]
    fn heading_demotion_keeps_the_paragraph_below_it() {
        // A 14pt heading, a body line, then a 14pt line that continues the
        // heading's geometry and would push it past HEADING_MAX_TEXT_CHARS.
        // The body line is a pending paragraph, not yet a block, so the
        // heading is not the block directly above: demoting it must not
        // overwrite the paragraph, and the 14pt line must not merge above it.
        let heading = "Referral from the clinic with the history and a list of current medications for review";
        let second = "Follow-up visit is requested within two weeks of the date";
        assert!(heading.len() <= HEADING_MAX_TEXT_CHARS);
        assert!(heading.len() + 1 + second.len() > HEADING_MAX_TEXT_CHARS);
        let p = page(vec![
            line(heading, 50.0, 100.0, 14.0, 14.0),
            line("Patient reports mild symptoms.", 50.0, 118.0, 10.0, 10.0),
            line(second, 50.0, 130.0, 14.0, 14.0),
        ]);
        let md = render_blocks(&classify_page(&p, &[(14.0, 2)]));
        let body = md
            .find("Patient reports mild symptoms.")
            .expect("paragraph dropped");
        let follow = md
            .find("Follow-up visit")
            .expect("second heading line dropped");
        assert!(body < follow, "reading order lost: {md:?}");
    }

    /// A model table of single-slot cells `(row, col, text, x)`, 12 pt rows from `y`.
    fn model_table(
        bbox: [f32; 4],
        cells: &[(usize, usize, &str, f32, f32)],
    ) -> crate::table_model::ModelTable {
        use crate::table_model::decode::{Grid, GridCell};
        let grid = Grid {
            cells: cells
                .iter()
                .map(|&(r, c, t, x, y)| GridCell {
                    r0: r,
                    c0: c,
                    r1: r,
                    c1: c,
                    text: t.into(),
                    bx: [x, y, x + 5.0 * t.len() as f32, y + 10.0].map(f64::from),
                })
                .collect(),
            head_rows: vec![],
            n_rows: cells.iter().map(|c| c.0 + 1).max().unwrap(),
            n_cols: cells.iter().map(|c| c.1 + 1).max().unwrap(),
        };
        crate::table_model::ModelTable {
            bbox: Rect {
                x: bbox[0],
                y: bbox[1],
                width: bbox[2] - bbox[0],
                height: bbox[3] - bbox[1],
            },
            grid,
        }
    }

    #[test]
    fn a_line_across_two_side_by_side_model_tables_is_emitted_once() {
        // Both boxes hold the lines' centre; each grid holds half of each line.
        let mut p = page(vec![
            line_with_spans(
                &[
                    ("Method", 50.0),
                    ("Built", 200.0),
                    ("Quality", 300.0),
                    ("Extra", 380.0),
                ],
                100.0,
                10.0,
            ),
            line_with_spans(
                &[("Kind", 50.0), ("Detached", 200.0), ("Condition", 300.0)],
                112.0,
                10.0,
            ),
        ]);
        p.model_tables = vec![
            model_table(
                [50.0, 100.0, 290.0, 122.0],
                &[(0, 0, "Method", 50.0, 100.0), (1, 0, "Kind", 50.0, 112.0)],
            ),
            model_table(
                [180.0, 100.0, 410.0, 122.0],
                &[
                    (0, 0, "Built", 200.0, 100.0),
                    (0, 1, "Quality", 300.0, 100.0),
                    (1, 0, "Detached", 200.0, 112.0),
                    (1, 1, "Condition", 300.0, 112.0),
                ],
            ),
        ];
        let md = render_blocks(&classify_page(&p, &[]));
        for w in [
            "Method",
            "Built",
            "Quality",
            "Kind",
            "Detached",
            "Condition",
            "Extra",
        ] {
            assert_eq!(md.matches(w).count(), 1, "{w} in: {md}");
        }
    }

    #[test]
    fn a_line_in_two_stacked_model_tables_goes_to_the_one_with_its_cell() {
        // The boxes overlap on "Notes 12", the upper table's last row. The lower table has the
        // letters for it too, and must keep them for its own text.
        let mut p = page(vec![
            line_with_spans(&[("Total", 50.0), ("99", 200.0)], 100.0, 10.0),
            line_with_spans(&[("Notes", 50.0), ("12", 200.0)], 112.0, 10.0),
            line_with_spans(&[("Stones", 50.0), ("21", 200.0)], 124.0, 10.0),
        ]);
        let upper = model_table(
            [50.0, 100.0, 220.0, 122.0],
            &[
                (0, 0, "Total", 50.0, 100.0),
                (0, 1, "99", 200.0, 100.0),
                (1, 0, "Notes", 50.0, 112.0),
                (1, 1, "12", 200.0, 112.0),
            ],
        );
        let lower = model_table(
            [50.0, 114.0, 220.0, 134.0],
            &[(0, 0, "Stones", 50.0, 124.0), (0, 1, "21", 200.0, 124.0)],
        );
        for tables in [vec![upper.clone(), lower.clone()], vec![lower, upper]] {
            p.model_tables = tables;
            let md = render_blocks(&classify_page(&p, &[]));
            for w in ["Total", "99", "Notes", "12", "Stones", "21"] {
                assert_eq!(md.matches(w).count(), 1, "{w} in: {md}");
            }
        }
    }

    #[test]
    fn overlapping_model_tables_never_swallow_a_number_neither_holds() {
        // Both grids read "1225"; "5221" is in neither, and must survive although the second
        // grid's spare characters spell it.
        let mut p = page(vec![
            line_with_spans(
                &[("1225", 50.0), ("5221", 120.0), ("Star", 200.0)],
                100.0,
                10.0,
            ),
            line_with_spans(&[("88", 50.0), ("Moon", 200.0)], 112.0, 10.0),
        ]);
        p.model_tables = vec![
            model_table(
                [50.0, 100.0, 222.0, 122.0],
                &[(0, 0, "1225", 50.0, 100.0), (1, 0, "88", 50.0, 112.0)],
            ),
            model_table(
                [50.0, 100.0, 222.0, 122.0],
                &[
                    (0, 0, "1225", 50.0, 100.0),
                    (0, 1, "Star", 200.0, 100.0),
                    (1, 1, "Moon", 200.0, 112.0),
                ],
            ),
        ];
        let md = render_blocks(&classify_page(&p, &[]));
        assert_eq!(md.matches("5221").count(), 1, "{md}");
        for w in ["88", "Star", "Moon"] {
            assert_eq!(md.matches(w).count(), 1, "{w} in: {md}");
        }
    }

    #[test]
    fn a_line_centred_between_two_model_tables_is_split_over_both() {
        // the line's centre is in the gutter, and the text splits a number the grid reads whole
        let mut p = page(vec![
            line_with_spans(&[("840.79", 50.0), ("6 11.21", 300.0)], 100.0, 10.0),
            line_with_spans(&[("841.05", 50.0), ("608.34", 300.0)], 112.0, 10.0),
        ]);
        p.model_tables = vec![
            model_table(
                [50.0, 100.0, 90.0, 122.0],
                &[(0, 0, "840.79", 50.0, 100.0), (1, 0, "841.05", 50.0, 112.0)],
            ),
            model_table(
                [298.0, 100.0, 345.0, 122.0],
                &[
                    (0, 0, "611.21", 300.0, 100.0),
                    (1, 0, "608.34", 300.0, 112.0),
                ],
            ),
        ];
        let md = render_blocks(&classify_page(&p, &[]));
        for w in ["840.79", "841.05", "611.21", "608.34"] {
            assert_eq!(md.matches(w).count(), 1, "{w} in: {md}");
        }
        assert!(!md.contains("6 11.21"), "{md}");
    }

    #[test]
    fn residual_line_keeps_item_indices_aligned_with_spans() {
        let mut l = line("a b c", 50.0, 50.0, 10.0, 10.0);
        l.spans = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(k, t)| TextItem {
                text: t.to_string(),
                x: 50.0 + 20.0 * k as f32,
                y: 50.0,
                width: 10.0,
                height: 10.0,
                ..TextItem::default()
            })
            .collect();
        l.span_item_indices = vec![7, 8, 9];
        let r = residual_line(&l, &[0, 2]).unwrap();
        assert_eq!(r.text, "a c");
        assert_eq!(r.span_item_indices, vec![7, 9]);
    }

    #[test]
    fn model_table_cells_link_to_the_items_they_cover() {
        let cell = |t: &str, x: f32| SpanCell {
            bbox: Some(Rect {
                x,
                y: 100.0,
                width: 50.0,
                height: 12.0,
            }),
            ..SpanCell::new(t)
        };
        let mut rows = vec![vec![cell("Date", 50.0), cell("2024-01-15", 120.0)]];
        // one item centred in each cell, and one just past the second cell (its nearest)
        link_cells_to_items(
            &mut rows,
            &[(4, 140.0, 106.0), (3, 70.0, 106.0), (5, 175.0, 106.0)],
        );
        assert_eq!(rows[0][0].text_item_indices, vec![3]);
        assert_eq!(rows[0][1].text_item_indices, vec![4, 5]);
    }

    fn tag(mut l: crate::types::ProjectedLine, idx: usize) -> crate::types::ProjectedLine {
        l.span_item_indices = vec![idx];
        l
    }

    #[test]
    fn blocks_carry_the_items_they_were_read_from() {
        let p = page(vec![
            tag(
                line("Title of the document goes here", 50.0, 50.0, 18.0, 18.0),
                0,
            ),
            tag(
                line("First sentence of the para-", 50.0, 80.0, 10.0, 10.0),
                1,
            ),
            tag(line("graph continues here.", 50.0, 92.0, 10.0, 10.0), 2),
            tag(line("Another paragraph.", 50.0, 130.0, 10.0, 10.0), 3),
        ]);
        let pages = vec![p];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let blocks = classify_page(&pages[0], &map);
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0].block, Block::Heading { .. }));
        assert_eq!(blocks[0].text_item_indices, vec![0]);
        assert_eq!(blocks[1].text_item_indices, vec![1, 2]);
        assert_eq!(blocks[2].text_item_indices, vec![3]);
    }

    #[test]
    fn demoted_heading_keeps_its_items() {
        // A heading-sized first line under the length cap, then a
        // continuation that tips the run over `HEADING_MAX_TEXT_CHARS`: the
        // heading demotes to a paragraph that must carry both lines' items.
        let long_a = "A rather long citation-style opening line that scores as a heading on its own because it stays just under the cap";
        let long_b = "But the continuation line pushes the combined run far over the limit";
        assert!(long_a.chars().count() <= HEADING_MAX_TEXT_CHARS);
        assert!(long_a.chars().count() + 1 + long_b.chars().count() > HEADING_MAX_TEXT_CHARS);
        let mut lines_v = vec![
            tag(line(long_a, 50.0, 50.0, 14.0, 14.0), 0),
            tag(line(long_b, 50.0, 66.0, 14.0, 14.0), 1),
        ];
        for i in 0..10 {
            lines_v.push(tag(
                line(
                    "plain body text keeps the size map honest and body-dominant here.",
                    50.0,
                    300.0 + i as f32 * 12.0,
                    10.0,
                    10.0,
                ),
                2 + i,
            ));
        }
        let pages = vec![page(lines_v.clone())];
        let body = compute_body_size(&pages);
        let map = build_heading_map(&pages, body);
        let mut solo = lines_v;
        solo.remove(1);
        assert!(matches!(
            classify_page(&page(solo), &map)[0].block,
            Block::Heading { .. }
        ));
        let blocks = classify_page(&pages[0], &map);
        assert!(matches!(blocks[0].block, Block::Paragraph { .. }));
        assert_eq!(blocks[0].text_item_indices, vec![0, 1]);
    }

    #[test]
    fn list_continuation_extends_item_indices() {
        let p = page(vec![
            tag(line("Intro line.", 50.0, 50.0, 10.0, 10.0), 0),
            tag(line("• bullet starts here and", 60.0, 80.0, 10.0, 10.0), 1),
            tag(line("wraps onto a second line", 60.0, 92.0, 10.0, 10.0), 2),
        ]);
        let blocks = classify_page(&p, &[]);
        let item = blocks
            .iter()
            .find(|b| matches!(b.block, Block::ListItem { .. }))
            .expect("expected a list item");
        assert_eq!(item.text_item_indices, vec![1, 2]);
    }

    #[test]
    fn a_line_no_ruled_cell_took_keeps_its_items() {
        // The note hangs off the grid's left edge, so no cell takes it; it
        // comes back as a paragraph ahead of the table.
        let ys = [100.0_f32, 130.0, 160.0, 190.0, 220.0];
        let mut graphics = Vec::new();
        for y in ys {
            graphics.push(stroke(50.0, y, 350.0, y, 0.5));
        }
        for x in [50.0_f32, 150.0, 250.0, 350.0] {
            graphics.push(stroke(x, 100.0, x, 220.0, 0.5));
        }
        let rows = [
            ["Part", "Qty", "Price"],
            ["Bolt", "2,000", "$1.20"],
            ["Nut", "3,000", "$0.80"],
            ["Washer", "1,500", "$0.40"],
        ];
        let mut lines = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let y = ys[r] + 10.0;
            let mut l =
                line_with_spans(&[(row[0], 60.0), (row[1], 160.0), (row[2], 260.0)], y, 10.0);
            l.span_item_indices = (3 * r..3 * r + 3).collect();
            lines.push(l);
            if r == 1 {
                let mut note = line_with_spans(&[("Overhanging", 0.0)], y + 10.0, 10.0);
                note.span_item_indices = vec![99];
                lines.push(note);
            }
        }
        let blocks = classify_page(&page_with_graphics(lines, graphics), &[]);
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b.block, Block::Table { .. })),
            "no table: {blocks:?}"
        );
        let note = blocks
            .iter()
            .find(|b| matches!(&b.block, Block::Paragraph { text, .. } if text == "Overhanging"))
            .unwrap_or_else(|| panic!("left-out line missing: {blocks:?}"));
        assert_eq!(note.text_item_indices, vec![99]);
    }

    #[test]
    fn stitch_regions_hard_hyphen_join_unions_items() {
        let mut a = tag(line("treated with pyridine-3-", 50.0, 700.0, 10.0, 10.0), 0);
        a.region_path = vec![0];
        let mut b = tag(line("carbonitrile in water.", 320.0, 50.0, 10.0, 10.0), 1);
        b.region_path = vec![1];
        let blocks = classify_page(&page(vec![a, b]), &[]);
        assert_eq!(blocks.len(), 1, "expected a single stitched paragraph");
        let Block::Paragraph { text, .. } = &blocks[0].block else {
            panic!("expected a paragraph: {blocks:?}");
        };
        assert!(text.contains("pyridine-3-carbonitrile"), "{text}");
        assert_eq!(blocks[0].text_item_indices, vec![0, 1]);
    }

    #[test]
    fn stitch_regions_unions_items_across_leaves() {
        let mut a = tag(
            line("The sentence continues without", 50.0, 700.0, 10.0, 10.0),
            0,
        );
        a.region_path = vec![0];
        let mut b = tag(line("ending punctuation here.", 320.0, 50.0, 10.0, 10.0), 1);
        b.region_path = vec![1];
        let blocks = classify_page(&page(vec![a, b]), &[]);
        assert_eq!(blocks.len(), 1, "expected a single stitched paragraph");
        assert_eq!(blocks[0].text_item_indices, vec![0, 1]);
    }
}

/// `line` cut down to the spans in `rest` (text and box rebuilt from them); `None` when empty.
/// A heuristic table the layout model vetoed that is side-by-side text lists ("Common conditions
/// treated" | "Treatment techniques"): each of its lines spans both lists, so the vetoed lines read
/// across the gutter ("Arthritis & Joint Pain Bracing & Custom Splinting ..."). Split the lines at
/// the gutters (gaps of 8pt or more in the union of the run's spans) and return the region's lines
/// with the run's text column by column. None when a column is mostly numbers (label / value
/// panels read row by row) or holds a single line.
fn vetoed_columns_reordered(
    lines: &[ProjectedLine],
    run: &super::tables::TableRun,
) -> Option<Vec<ProjectedLine>> {
    let rl = lines.get(run.start..run.end)?;
    if rl.len() < 2 {
        return None;
    }
    let mut iv: Vec<(f32, f32)> = rl
        .iter()
        .flat_map(|l| l.spans.iter())
        .filter(|sp| !sp.text.trim().is_empty())
        .map(|sp| (sp.x, sp.x + sp.width))
        .collect();
    iv.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cuts: Vec<f32> = Vec::new();
    let mut reach = f32::NEG_INFINITY;
    for &(a, b) in &iv {
        if reach.is_finite() && a - reach >= 8.0 {
            cuts.push((a + reach) / 2.0);
        }
        reach = reach.max(b);
    }
    if cuts.is_empty() {
        return None;
    }
    let mut cols: Vec<Vec<ProjectedLine>> = vec![Vec::new(); cuts.len() + 1];
    for line in rl {
        let mut parts: Vec<Vec<usize>> = vec![Vec::new(); cuts.len() + 1];
        for (k, sp) in line.spans.iter().enumerate() {
            let cx = sp.x + sp.width / 2.0;
            parts[cuts.partition_point(|&c| c < cx)].push(k);
        }
        for (c, part) in parts.into_iter().enumerate() {
            if let Some(l) = residual_line(line, &part) {
                cols[c].push(l);
            }
        }
    }
    let numeric = |t: &str| {
        let n = t.chars().filter(|c| !c.is_whitespace()).count().max(1);
        t.chars()
            .filter(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '%' | '$' | '-' | '€'))
            .count()
            * 2
            >= n
    };
    if cols
        .iter()
        .any(|c| c.len() < 2 || c.iter().filter(|l| numeric(&l.text)).count() * 2 >= c.len())
    {
        return None;
    }
    let mut out: Vec<ProjectedLine> = lines[..run.start].to_vec();
    out.extend(cols.into_iter().flatten());
    out.extend_from_slice(&lines[run.end..]);
    Some(out)
}

/// Whether a page point lies in a model table's box (1 pt of slack).
fn in_table_box(b: &Rect, x: f32, y: f32) -> bool {
    b.x - 1.0 <= x && x <= b.x + b.width + 1.0 && b.y - 1.0 <= y && y <= b.y + b.height + 1.0
}

/// The model table each `(line, span)` belongs to, for the lines more than one table reaches: of
/// the tables whose box holds the span's centre, the one with the nearest filled cell (the first
/// on a tie). Only lines centred in some table count, or mostly inside tables (one across two side
/// by side can have its centre between them): a line that merely reaches into one is not table text.
fn span_table_owners(
    tables: &[crate::table_model::ModelTable],
    lines: &[ProjectedLine],
    pboxes: &[Rect],
    sboxes: &[Vec<Rect>],
) -> std::collections::HashMap<(usize, usize), usize> {
    let cell_dist = |t: &crate::table_model::ModelTable, x: f32, y: f32| {
        t.grid
            .cells
            .iter()
            .filter(|c| !c.text.trim().is_empty())
            .map(|c| {
                let [x0, y0, x1, y1] = c.bx.map(|v| v as f32);
                let dx = (x0 - x).max(x - x1).max(0.0);
                let dy = (y0 - y).max(y - y1).max(0.0);
                dx * dx + dy * dy
            })
            .fold(f32::INFINITY, f32::min)
    };
    let mut owners = std::collections::HashMap::new();
    for (i, (line, o)) in lines.iter().zip(pboxes).enumerate() {
        let (lx, ly) = (o.x + o.width / 2.0, o.y + o.height / 2.0);
        let mut reach: std::collections::BTreeSet<usize> = (0..tables.len())
            .filter(|&ti| in_table_box(&tables[ti].bbox, lx, ly))
            .collect();
        let centred = !reach.is_empty();
        let mut own: Vec<((usize, usize), usize)> = Vec::new();
        for (k, sp) in line.spans.iter().enumerate() {
            if sp.text.trim().is_empty() {
                continue;
            }
            let b = &sboxes[i][k];
            let (x, y) = (b.x + b.width / 2.0, b.y + b.height / 2.0);
            let owner = tables
                .iter()
                .enumerate()
                .filter(|(_, t)| in_table_box(&t.bbox, x, y))
                .map(|(ti, t)| (ti, cell_dist(t, x, y)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((ti, _)) = owner {
                reach.insert(ti);
                own.push(((i, k), ti));
            }
        }
        let filled = line.spans.iter().filter(|s| !s.text.trim().is_empty());
        if reach.len() > 1 && (centred || 2 * own.len() > filled.count()) {
            owners.extend(own);
        }
    }
    owners
}

/// A model table being matched back to the page's lines.
struct TableClaim {
    /// Index in `ParsedPage::model_tables`.
    table: usize,
    grid: crate::table_model::decode::Grid,
    /// Lines whose centre is in the table's box.
    centred: Vec<usize>,
    /// `centred`, plus lines with a span that belongs to the table.
    inside: Vec<usize>,
    /// The grid absorbed a header band.
    band: bool,
    /// The table shares a line with another one: match whole words (see `match_keys`).
    by_word: bool,
    /// The grid's `match_keys` no span has been matched to yet.
    pool: std::collections::HashMap<String, usize>,
    /// (text item, centre) of each span the table covers.
    covered: Vec<(usize, f32, f32)>,
    /// Lines the table claimed text of.
    lines: std::collections::BTreeSet<usize>,
}

impl TableClaim {
    /// Whether the cell the span lies in reads its text, however either is split into words.
    fn cell_reads(&self, sp: &TextItem, b: &Rect) -> bool {
        let squash = |t: &str| t.chars().filter(|&ch| text_char(ch)).collect::<String>();
        let text = squash(&strip_leader_runs(&sp.text));
        let (x, y) = (b.x + b.width / 2.0, b.y + b.height / 2.0);
        self.grid.cells.iter().any(|c| {
            let [x0, y0, x1, y1] = c.bx.map(|v| v as f32);
            x0 <= x && x <= x1 && y0 <= y && y <= y1 && squash(&c.text).contains(&text)
        })
    }

    /// Claim the unclaimed spans of line `i` that pass `may` and whose text the grid still has;
    /// with `in_cell`, those the cell they lie in reads.
    fn take(
        &mut self,
        i: usize,
        line: &ProjectedLine,
        boxes: &[Rect],
        claimed: &mut std::collections::HashSet<(usize, usize)>,
        in_cell: bool,
        may: impl Fn(usize) -> bool,
    ) {
        let aligned = line.span_item_indices.len() == line.spans.len();
        for (k, sp) in line.spans.iter().enumerate() {
            if claimed.contains(&(i, k)) || !may(k) {
                continue;
            }
            // dot leaders ("RIDING WEAR······10.1") are not cell text: the table drops them
            let mut need: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for key in match_keys(&strip_leader_runs(&sp.text), self.by_word) {
                *need.entry(key).or_default() += 1;
            }
            let held = need
                .iter()
                .all(|(key, &n)| self.pool.get(key).is_some_and(|&have| have >= n));
            if in_cell {
                if !self.cell_reads(sp, &boxes[k]) {
                    continue;
                }
                if !held {
                    // split differently in the grid ("6 11.2" for "611.2")
                    need = match_keys(&sp.text.split_whitespace().collect::<String>(), true)
                        .into_iter()
                        .map(|key| (key, 1))
                        .collect();
                }
            } else if !held {
                continue;
            }
            for (key, n) in need {
                if let Some(have) = self.pool.get_mut(&key) {
                    *have = have.saturating_sub(n);
                }
            }
            claimed.insert((i, k));
            self.lines.insert(i);
            if aligned && !sp.text.trim().is_empty() {
                let b = &boxes[k];
                let (cx, cy) = (b.x + b.width / 2.0, b.y + b.height / 2.0);
                self.covered.push((line.span_item_indices[k], cx, cy));
            }
        }
    }
}

fn residual_line(line: &ProjectedLine, keep: &[usize]) -> Option<ProjectedLine> {
    let rest: Vec<TextItem> = keep.iter().map(|&k| line.spans[k].clone()).collect();
    if rest.iter().all(|sp| sp.text.trim().is_empty()) {
        return None;
    }
    let mut l = line.clone();
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for sp in &rest {
        x0 = x0.min(sp.x);
        y0 = y0.min(sp.y);
        x1 = x1.max(sp.x + sp.width);
        y1 = y1.max(sp.y + sp.height);
    }
    l.text = rest
        .iter()
        .map(|sp| sp.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    l.bbox = Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    };
    l.indent_x = x0;
    l.spans = rest;
    // `span_item_indices` stays aligned with `spans`
    l.span_item_indices = if line.span_item_indices.len() == line.spans.len() {
        keep.iter().map(|&k| line.span_item_indices[k]).collect()
    } else {
        Vec::new()
    };
    Some(l)
}

/// Give each cell of a model table the text items it was read from: each covered span's item
/// (`(item, centre x, centre y)`, page space like the cells' boxes) goes to the cell holding its
/// centre, else the nearest cell, so every item the table covers links to one cell.
fn link_cells_to_items(rows: &mut [Vec<SpanCell>], covered: &[(usize, f32, f32)]) {
    let dist = |b: &Rect, x: f32, y: f32| {
        let dx = (b.x - x).max(x - (b.x + b.width)).max(0.0);
        let dy = (b.y - y).max(y - (b.y + b.height)).max(0.0);
        dx * dx + dy * dy
    };
    let mut cells: Vec<&mut SpanCell> = rows.iter_mut().flatten().collect();
    // reading order within a cell: top to bottom, then left to right
    let mut covered = covered.to_vec();
    covered.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.1.total_cmp(&b.1)));
    for (item, x, y) in covered {
        let best = cells
            .iter()
            .enumerate()
            .filter_map(|(k, c)| c.bbox.as_ref().map(|b| (k, dist(b, x, y))))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((k, _)) = best
            && !cells[k].text_item_indices.contains(&item)
        {
            cells[k].text_item_indices.push(item);
        }
    }
}

/// Characters that identify text when matching a model table's cells back to its lines:
/// letters, digits and any non-ASCII glyph (combining marks), never ASCII punctuation - units
/// drop leader dots and the like, which would leave a covered line looking uncovered.
fn text_char(ch: char) -> bool {
    ch.is_alphanumeric() || (!ch.is_ascii() && !ch.is_whitespace() && ch != '\u{00AD}')
}

/// What a model table's text is matched back to its lines by: its `text_char`s, one by one, which
/// tolerates words the grid splits or joins, or (`by_word`) its words. Characters are not enough
/// when tables overlap: a grid of digits with some to spare, their spans being another table's,
/// holds those of many a number it doesn't read, and that number would be lost.
fn match_keys(text: &str, by_word: bool) -> Vec<String> {
    let chars = |t: &str| t.chars().filter(|&ch| text_char(ch)).collect::<String>();
    if by_word {
        text.split_whitespace()
            .map(chars)
            .filter(|w| !w.is_empty())
            .collect()
    } else {
        chars(text).chars().map(String::from).collect()
    }
}

/// Which heuristic table detectors run on a page: all of them, or (`Smart`, on pages the learned
/// table model ran on) only tables whose cells don't read as prose columns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeuristicTables {
    On,
    Smart,
}

/// A heuristic table whose cells read as multi-column prose: mostly non-numeric cells whose
/// text runs on down each column (a cell that doesn't end a sentence over one that
/// starts lowercase). The same test as `table_model::Grid::is_prose`; the borderless
/// detector's false tables on multi-column reports look like this, real tables don't.
pub(super) fn table_block_is_prose(block: &Block) -> bool {
    let grid: Vec<Vec<&str>> = match block {
        Block::Table { header, rows } => header
            .iter()
            .chain(rows.iter())
            .map(|r| r.iter().map(|c| c.text.as_str()).collect())
            .collect(),
        Block::MergedTable { rows, .. } => rows
            .iter()
            .map(|r| r.iter().map(|c| c.text.as_str()).collect())
            .collect(),
        _ => return false,
    };
    let words = |t: &str| t.split_whitespace().count();
    let cells: Vec<&str> = grid
        .iter()
        .flatten()
        .copied()
        .filter(|t| !t.trim().is_empty())
        .collect();
    if cells.len() < 6 {
        return false;
    }
    let mut wc: Vec<usize> = cells.iter().map(|t| words(t)).collect();
    wc.sort_unstable();
    let median_words = wc[wc.len() / 2];
    if median_words < 2 {
        return false;
    }
    let numeric = cells
        .iter()
        .filter(|t| words(t) <= 3 && t.chars().any(|ch| ch.is_ascii_digit()))
        .count();
    if numeric * 10 >= cells.len() * 3 {
        return false;
    }
    let n_cols = grid.iter().map(|r| r.len()).max().unwrap_or(0);
    let (mut pairs, mut flow) = (0usize, 0usize);
    for q in 0..n_cols {
        let col: Vec<(usize, &str)> = grid
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.get(q).filter(|t| !t.trim().is_empty()).map(|t| (i, *t)))
            .collect();
        for w in col.windows(2) {
            if w[1].0 > w[0].0 + 2 {
                continue;
            }
            pairs += 1;
            let open = !w[0].1.trim_end().ends_with(['.', '!', '?', ':', ';']);
            let lower = w[1]
                .1
                .trim_start()
                .chars()
                .next()
                .is_some_and(|ch| ch.is_lowercase());
            flow += (open && lower) as usize;
        }
    }
    // long cells (4+ words) need 40% of adjacent pairs to flow; short line fragments (narrow
    // prose columns split one line per row, 2-3 words a cell) need 60%
    pairs >= 3
        && (if median_words >= 4 {
            flow * 10 >= pairs * 4
        } else {
            flow * 10 >= pairs * 6
        })
}

/// Which heuristic table detectors run on `page` (see the per-region detection above). Only
/// pages the learned table model ran on (non-empty `model_classes`) are affected.
fn heuristic_tables_mode(page: &ParsedPage) -> HeuristicTables {
    if page.model_classes.is_empty() {
        return HeuristicTables::On;
    }
    // `Smart` keeps the borderless heuristic's real tables that TableNet misses (scores better on
    // table benchmarks than running no heuristic detectors)
    HeuristicTables::Smart
}

/// Mean P(Table) of the layout model over the units centred in `boxes` (page space), weighted
/// by their characters. None without a layout model or when no unit lies inside.
fn model_table_prob(page: &ParsedPage, boxes: &[Rect]) -> Option<f32> {
    if page.model_classes.is_empty() {
        return None;
    }
    let (mut w, mut p) = (0f32, 0f32);
    for u in &page.model_classes {
        let (cx, cy) = (
            u.bbox.x + u.bbox.width / 2.0,
            u.bbox.y + u.bbox.height / 2.0,
        );
        if boxes.iter().any(|b| {
            b.x - 1.0 <= cx
                && cx <= b.x + b.width + 1.0
                && b.y - 1.0 <= cy
                && cy <= b.y + b.height + 1.0
        }) {
            let k = u.chars.max(1) as f32;
            w += k;
            p += k * u.probs[6];
        }
    }
    (w > 0.0).then(|| p / w)
}

/// A heuristic table the layout model reads as not a table: its mean P(Table) over the table's
/// own lines (`lines`) is under 0.3. Heuristic tables only see lines no model table claimed, so
/// these are aligned prose, stat panels, timelines and the like read as grids; their lines fall
/// through to paragraphs. A higher threshold (0.5) scored the same; limiting the check to short
/// (<= 3-row) tables kept half the gain, since some false tables are large.
fn model_vetoes_table(page: &ParsedPage, lines: &[ProjectedLine]) -> bool {
    model_table_prob(page, &line_page_boxes(page, lines)).is_some_and(|p| p < 0.3)
}

/// The joint layout model's view of a line: (P(heading or title), P(title), promote threshold,
/// demote threshold) - probabilities averaged over the units centred in the line, weighted by
/// their characters. None without a layout model.
fn model_heading(page: &ParsedPage, line: &ProjectedLine) -> Option<(f32, f32, f32, f32)> {
    if page.model_classes.is_empty() {
        return None;
    }
    let (promote, demote) = (0.6, 0.15);
    let b = &line.bbox;
    let (x0, y0, x1, y1) = (
        b.x - 1.0,
        b.y - 1.0,
        b.x + b.width + 1.0,
        b.y + b.height + 1.0,
    );
    let (mut w, mut ph, mut pt) = (0f32, 0f32, 0f32);
    for u in &page.model_classes {
        let (cx, cy) = (
            u.bbox.x + u.bbox.width / 2.0,
            u.bbox.y + u.bbox.height / 2.0,
        );
        if x0 <= cx && cx <= x1 && y0 <= cy && cy <= y1 {
            let k = u.chars.max(1) as f32;
            w += k;
            ph += k * (u.probs[1] + u.probs[2]);
            pt += k * u.probs[2];
        }
    }
    (w > 0.0).then(|| (ph / w, pt / w, promote, demote))
}

/// A projected (upright-frame) box mapped back to page space through the page's
/// `projected_item_frames`: the union of the original boxes of the items whose projected
/// centres fall inside it. None when no item does.
pub(crate) fn frame_page_box(b: &Rect, frames: &[(Rect, Rect)]) -> Option<Rect> {
    let mut out: Option<Rect> = None;
    for (proj, orig) in frames {
        let (cx, cy) = (proj.x + proj.width / 2.0, proj.y + proj.height / 2.0);
        if b.x - 1.0 <= cx
            && cx <= b.x + b.width + 1.0
            && b.y - 1.0 <= cy
            && cy <= b.y + b.height + 1.0
        {
            Rect::extend(&mut out, orig);
        }
    }
    out
}

/// Each projected line's box in the page space the layout model ran in: [`page_boxes`], or on a page
/// whose text projection turned upright (rotated content) the original boxes of its items, since no
/// vertical shift maps the upright frame back to the page.
pub(crate) fn line_page_boxes(page: &ParsedPage, lines: &[ProjectedLine]) -> Vec<Rect> {
    let mut b = page_boxes(page, lines);
    if !page.projected_item_frames.is_empty() {
        for (pb, line) in b.iter_mut().zip(lines) {
            if let Some(r) = frame_page_box(&line.bbox, &page.projected_item_frames) {
                *pb = r;
            }
        }
    }
    b
}

/// The boxes of a projected line's spans in the page space of its own box `pb` (see
/// [`line_page_boxes`]).
fn span_page_boxes(page: &ParsedPage, line: &ProjectedLine, pb: &Rect) -> Vec<Rect> {
    line.spans
        .iter()
        .map(|sp| {
            let b = Rect {
                x: sp.x,
                y: sp.y,
                width: sp.width,
                height: sp.height,
            };
            frame_page_box(&b, &page.projected_item_frames).unwrap_or(Rect {
                y: b.y + pb.y - line.bbox.y,
                ..b
            })
        })
        .collect()
}

/// Each projected line's box in page coordinates. The projection can move text in y (a rotated
/// margin stamp - Federal Register pages - pushes every later group ~a page down), while the
/// model's tables are in page space; x, width and text are kept, so each span is matched to its
/// original text item and the line is shifted back by its most common offset (a span that
/// matches several items, e.g. the same "2022 ...." row in three tables, takes the offset most
/// common on the page).
pub(super) fn page_boxes(page: &ParsedPage, lines: &[ProjectedLine]) -> Vec<Rect> {
    use std::collections::HashMap;
    let key = |t: &str, x: f32, w: f32| {
        (
            t.to_string(),
            (x * 4.0).round() as i64,
            (w * 4.0).round() as i64,
        )
    };
    let mut orig: HashMap<(String, i64, i64), Vec<f32>> = HashMap::new();
    for it in &page.text_items {
        orig.entry(key(&it.text, it.x, it.width))
            .or_default()
            .push(it.y);
    }
    let cands: Vec<Vec<i64>> = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .flat_map(|sp| {
                    orig.get(&key(&sp.text, sp.x, sp.width))
                        .into_iter()
                        .flatten()
                        .map(move |y| ((sp.y - y) * 2.0).round() as i64)
                })
                .collect()
        })
        .collect();
    let mut hist: HashMap<i64, usize> = HashMap::new();
    for c in &cands {
        let mut u = c.clone();
        u.sort_unstable();
        u.dedup();
        for d in u {
            *hist.entry(d).or_default() += 1;
        }
    }
    lines
        .iter()
        .zip(&cands)
        .map(|(l, c)| {
            let dy = c
                .iter()
                .max_by_key(|d| (hist.get(d).copied().unwrap_or(0), -(d.abs())))
                .map_or(0.0, |&d| d as f32 / 2.0);
            Rect {
                x: l.bbox.x,
                y: l.bbox.y - dy,
                width: l.bbox.width,
                height: l.bbox.height,
            }
        })
        .collect()
}

/// `text` without its leader runs: three or more of the same dot / underscore / ellipsis glyph.
fn strip_leader_runs(text: &str) -> String {
    let is_leader = |c: char| {
        matches!(
            c,
            '.' | '\u{00B7}' | '\u{2026}' | '\u{2022}' | '_' | '\u{2219}'
        )
    };
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut j = i;
        while j < chars.len() && is_leader(c) && (chars[j] == c || chars[j] == ' ') {
            j += 1;
        }
        if is_leader(c) && chars[i..j].iter().filter(|&&x| x == c).count() >= 3 {
            i = j;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}
