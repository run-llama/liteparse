//! Column resegmentation from the layout model's blocks.
//!
//! On dense multi-column pages with narrow gutters the projection can build one line across two
//! columns ("caved in and signed an Halifax went hunting with ..."), and the XY-cut leaf then holds
//! both columns, so markdown reads them interleaved. The layout model (LayoutNet) sees the page's
//! text units and segments them into blocks; where a projected line's spans fall in two different
//! model blocks *and* a horizontal gap separates them, the line is split there. Every line of a leaf
//! that had such a split is then given a sub-path per block and the leaf's run is reordered block by
//! block (columns left to right, each top to bottom), so paragraph grouping and reading order follow
//! the model's columns. Leaves without a split are untouched (byte-identical output).

use crate::table_model::BLOCK_CLASSES;
use crate::types::{ParsedPage, ProjectedLine, Rect};

/// Minimum horizontal gap between two spans, in multiples of the line's font size, for a block change
/// to count as a gutter (a word space is ~0.25-0.33 em).
const GUTTER_EM: f32 = 0.5;
/// Lines a model block must hold within one leaf to count as a column for reordering.
const MIN_COLUMN_LINES: usize = 3;
/// A block at most this share of the text's width whose words are this share numbers / times is a
/// margin of line numbers, schedule times or page numbers, not a column ("19 20 21 ...", "14:00-14:10").
const MARGINAL_MAX_WIDTH: f32 = 0.15;
const MARGINAL_MIN_NUMERIC: f32 = 0.8;

/// A line number, time, time range or section number: "19", "14:00-14:10", "2pm", "(3)", "§3.1".
fn numeric_token(t: &str) -> bool {
    let t = t.trim_end_matches(['a', 'p', 'A', 'P', 'm', 'M', '.']);
    !t.is_empty()
        && t.chars().count() <= 14
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    ':' | '.' | ',' | '-' | '\u{2013}' | '\u{2014}' | '(' | ')' | '/' | '\u{a7}'
                )
        })
}

/// A single-symbol list bullet or marker ("•", "▪", "-", "*", or PUA Wingdings/Symbol glyphs like
/// `\u{F0B7}`). Narrow blocks holding only these beside body text are list markers, not a column.
fn bullet_marker_token(t: &str) -> bool {
    let mut chars = t.chars();
    let Some(c) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    matches!(
        c,
        '\u{2022}'
            | '\u{2023}'
            | '\u{2043}'
            | '\u{2219}'
            | '\u{25AA}'..='\u{25CF}'
            | '\u{25E6}'
            | '\u{2713}'..='\u{2718}'
            | '\u{27A2}'..='\u{27A4}'
            | '\u{E000}'..='\u{F8FF}'
            | '-'
            | '\u{2013}'
            | '\u{2014}'
            | '*'
            | '+'
            | '>'
            | '\u{00BB}'
            | '\u{00B7}'
    )
}

fn union(a: &Rect, b: &Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (
        (a.x + a.width).max(b.x + b.width),
        (a.y + a.height).max(b.y + b.height),
    );
    Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

/// Split and reorder `page.projected_lines` along the layout model's blocks. Returns the number of
/// lines split. No-op without at least two model blocks.
pub(crate) fn resegment_by_model_blocks(page: &mut ParsedPage) -> usize {
    let blocks = &page.model_blocks;
    if blocks.len() < 2 || page.projected_lines.is_empty() {
        return 0;
    }
    let is_table = |c: usize| matches!(BLOCK_CLASSES[c], "Table" | "FigureText");
    // the smallest model block containing a point (nested blocks: the inner one)
    let block_at = |x: f32, y: f32| -> Option<usize> {
        blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.bbox.x <= x
                    && x <= b.bbox.x + b.bbox.width
                    && b.bbox.y <= y
                    && y <= b.bbox.y + b.bbox.height
            })
            .min_by(|a, b| {
                (a.1.bbox.width * a.1.bbox.height).total_cmp(&(b.1.bbox.width * b.1.bbox.height))
            })
            .map(|(i, _)| i)
    };

    // each span's model block
    let assigns: Vec<Vec<Option<usize>>> = page
        .projected_lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| block_at(s.x + s.width / 2.0, s.y + s.height / 2.0))
                .collect()
        })
        .collect();
    // marginal blocks: narrow runs of line numbers / times / page numbers beside the text. Splitting them off
    // as a column moved "19 20 21 ... 37" or a schedule's time column ahead of the text they number.
    let (tx0, tx1) = page
        .projected_lines
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), l| {
            (a.min(l.bbox.x), b.max(l.bbox.x + l.bbox.width))
        });
    let mut words = vec![(0usize, 0usize); blocks.len()];
    for (line, assign) in page.projected_lines.iter().zip(&assigns) {
        for (sp, a) in line.spans.iter().zip(assign) {
            if let Some(k) = a {
                for w in sp.text.split_whitespace() {
                    words[*k].0 += 1;
                    words[*k].1 += (numeric_token(w) || bullet_marker_token(w)) as usize;
                }
            }
        }
    }
    let marginal: Vec<bool> = blocks
        .iter()
        .zip(&words)
        .map(|(b, &(n, num))| {
            n > 0
                && b.bbox.width <= MARGINAL_MAX_WIDTH * (tx1 - tx0).max(1.0)
                && num as f32 >= MARGINAL_MIN_NUMERIC * n as f32
        })
        .collect();

    // 1. split lines that cross a block boundary at a gutter. Candidate cuts first, per line (index, gap centre).
    let lines = std::mem::take(&mut page.projected_lines);
    let mut cand: Vec<Vec<(usize, f32)>> = vec![Vec::new(); lines.len()];
    for (li, (line, assign)) in lines.iter().zip(&assigns).enumerate() {
        let rotated = line.spans.iter().any(|s| s.rotation.abs() > 1.0);
        let touches_table = assign.iter().flatten().any(|&b| is_table(blocks[b].class));
        if line.spans.len() < 2 || rotated || touches_table || line.rtl || line.all_mono {
            continue;
        }
        let gap_min = GUTTER_EM * line.dominant_font_size.max(4.0);
        let mut prev_block = assign[0];
        for i in 1..line.spans.len() {
            let (a, b) = (&line.spans[i - 1], &line.spans[i]);
            if let (Some(pb), Some(cb)) = (prev_block, assign[i])
                && pb != cb
                && !marginal[pb]
                && !marginal[cb]
                && b.x - (a.x + a.width) >= gap_min
            {
                cand[li].push((i, (a.x + a.width + b.x) / 2.0));
            }
            if assign[i].is_some() {
                prev_block = assign[i];
            }
        }
    }
    // A column gutter is a channel: the same gap on several lines of the leaf. A lone wide word gap where a
    // model block edge cuts through justified text ("... access to | it.") is not, and splitting there moved
    // line endings into a column of their own.
    let mut keep: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
    for li in 0..lines.len() {
        let em = lines[li].dominant_font_size.max(4.0);
        for &(i, x) in &cand[li] {
            let support = (0..lines.len())
                .filter(|&lj| {
                    lines[lj].region_path == lines[li].region_path
                        && cand[lj].iter().any(|&(_, y)| (y - x).abs() <= em)
                })
                .count();
            if support >= MIN_COLUMN_LINES {
                keep[li].push(i);
            }
        }
    }
    let mut out: Vec<(ProjectedLine, Option<usize>)> = Vec::with_capacity(lines.len());
    let mut split_paths: Vec<Vec<u16>> = Vec::new();
    let mut n_split = 0;
    for ((line, assign), cuts) in lines.into_iter().zip(assigns).zip(keep) {
        let majority = {
            let mut best: Option<(usize, usize)> = None;
            for b in assign.iter().flatten() {
                let n = assign.iter().filter(|a| **a == Some(*b)).count();
                if best.is_none_or(|(_, m)| n > m) {
                    best = Some((*b, n));
                }
            }
            best.map(|(b, _)| b)
        };
        // cuts: before span i where its block differs from the previous one across a gutter that lines up on
        // other lines of the leaf (monospace, rotated, RTL and table lines have none)
        if cuts.is_empty() {
            out.push((line, majority));
            continue;
        }
        n_split += 1;
        if !split_paths.contains(&line.region_path) {
            split_paths.push(line.region_path.clone());
        }
        let mut bounds = vec![0];
        bounds.extend(cuts);
        bounds.push(line.spans.len());
        for w in bounds.windows(2) {
            let spans = line.spans[w[0]..w[1]].to_vec();
            let mut bbox = Rect {
                x: spans[0].x,
                y: spans[0].y,
                width: spans[0].width,
                height: spans[0].height,
            };
            for s in &spans[1..] {
                bbox = union(
                    &bbox,
                    &Rect {
                        x: s.x,
                        y: s.y,
                        width: s.width,
                        height: s.height,
                    },
                );
            }
            let text = spans
                .iter()
                .map(|s| s.text.trim())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let block = assign[w[0]..w[1]].iter().flatten().next().copied();
            let mut part = line.clone();
            part.indent_x = line.indent_x + (bbox.x - line.bbox.x);
            part.text = text;
            part.bbox = bbox;
            part.spans = spans;
            out.push((part, block));
        }
    }
    // Leaves whose whole lines fall in side-by-side model blocks (columns the XY-cut missed: separate lines
    // read row by row across the page) are reordered too. Each such block must hold >= MIN_COLUMN_LINES of
    // the leaf's lines, so forms / key-value rows (one-line blocks side by side) keep their row order.
    {
        let mut i = 0;
        while i < out.len() {
            let path = out[i].0.region_path.clone();
            let mut j = i + 1;
            while j < out.len() && out[j].0.region_path == path {
                j += 1;
            }
            let mono = out[i..j].iter().filter(|(l, _)| l.all_mono).count() * 2 > j - i;
            if !split_paths.contains(&path) && !mono {
                let mut count: Vec<(usize, usize)> = Vec::new();
                for (_, b) in &out[i..j] {
                    if let Some(b) = b {
                        match count.iter_mut().find(|(k, _)| k == b) {
                            Some(c) => c.1 += 1,
                            None => count.push((*b, 1)),
                        }
                    }
                }
                let cols: Vec<usize> = count
                    .iter()
                    .filter(|(k, n)| *n >= MIN_COLUMN_LINES && !marginal[*k])
                    .map(|(k, _)| *k)
                    .collect();
                let side_by_side = cols.iter().any(|&a| {
                    cols.iter().any(|&b| {
                        let (ra, rb) = (&blocks[a].bbox, &blocks[b].bbox);
                        a != b
                            && ra.x + ra.width <= rb.x
                            && ra.y < rb.y + rb.height
                            && rb.y < ra.y + ra.height
                    })
                });
                if side_by_side {
                    split_paths.push(path);
                }
            }
            i = j;
        }
    }
    if split_paths.is_empty() {
        page.projected_lines = out.into_iter().map(|(l, _)| l).collect();
        return 0;
    }

    // 2. in each leaf that had a split, a sub-path per column and a column-by-column order (each top to bottom).
    let mut result: Vec<ProjectedLine> = Vec::with_capacity(out.len());
    let mut i = 0;
    while i < out.len() {
        let path = out[i].0.region_path.clone();
        let mut j = i + 1;
        while j < out.len() && out[j].0.region_path == path {
            j += 1;
        }
        if !split_paths.contains(&path) {
            result.extend(out[i..j].iter().map(|(l, _)| l.clone()));
            i = j;
            continue;
        }
        // a marginal block is no column: its lines join the nearest column in y order, beside the lines they number
        let mut present: Vec<usize> = out[i..j]
            .iter()
            .filter_map(|(_, b)| *b)
            .filter(|&k| !marginal[k])
            .collect();
        present.sort_unstable();
        present.dedup();
        present.sort_by(|&a, &b| blocks[a].bbox.x.total_cmp(&blocks[b].bbox.x));
        // Columns: blocks whose x-ranges overlap share one (an indented quote or list stays in its column instead
        // of sorting after every block at the column's left edge). Blocks spanning most of the leaf (a full-width
        // heading) would fuse the columns, so they are left out of the clustering and join the nearest column.
        let (lx0, lx1) = out[i..j]
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), (l, _)| {
                (a.min(l.bbox.x), b.max(l.bbox.x + l.bbox.width))
            });
        let wide = |k: usize| blocks[k].bbox.width > 0.6 * (lx1 - lx0).max(1.0);
        let mut col_right: Vec<f32> = Vec::new();
        let mut col_of: Vec<(usize, usize)> = Vec::new();
        for &k in present.iter().filter(|&&k| !wide(k)) {
            let r = &blocks[k].bbox;
            match col_right.last_mut() {
                Some(right) if r.x < *right => *right = right.max(r.x + r.width),
                _ => col_right.push(r.x + r.width),
            }
            col_of.push((k, col_right.len() - 1));
        }
        let nearest = |l: &ProjectedLine| -> usize {
            let cx = l.bbox.x + l.bbox.width / 2.0;
            *present
                .iter()
                .min_by(|&&a, &&b| {
                    let d = |k: usize| {
                        let r = &blocks[k].bbox;
                        if cx < r.x {
                            r.x - cx
                        } else if cx > r.x + r.width {
                            cx - r.x - r.width
                        } else {
                            0.0
                        }
                    };
                    d(a).total_cmp(&d(b))
                })
                .unwrap()
        };
        // a line's column: its block's, or (wide block / no block) the column whose x-range is nearest its centre
        let col_left: Vec<f32> = (0..col_right.len())
            .map(|c| {
                col_of
                    .iter()
                    .filter(|(_, cc)| *cc == c)
                    .map(|(k, _)| blocks[*k].bbox.x)
                    .fold(f32::MAX, f32::min)
            })
            .collect();
        let column_at = |l: &ProjectedLine| -> usize {
            let cx = l.bbox.x + l.bbox.width / 2.0;
            (0..col_right.len())
                .min_by(|&a, &b| {
                    let d = |c: usize| {
                        if cx < col_left[c] {
                            col_left[c] - cx
                        } else if cx > col_right[c] {
                            cx - col_right[c]
                        } else {
                            0.0
                        }
                    };
                    d(a).total_cmp(&d(b))
                })
                .unwrap_or(0)
        };
        let _ = &nearest;
        let mut leaf: Vec<(usize, ProjectedLine)> = out[i..j]
            .iter()
            .map(|(l, b)| {
                let col = b
                    .and_then(|k| col_of.iter().find(|(kk, _)| *kk == k).map(|(_, c)| *c))
                    .unwrap_or_else(|| column_at(l));
                (col, l.clone())
            })
            .collect();
        leaf.sort_by(|(ra, a), (rb, b)| {
            ra.cmp(rb)
                .then(a.bbox.y.total_cmp(&b.bbox.y))
                .then(a.bbox.x.total_cmp(&b.bbox.x))
        });
        for (rank, mut l) in leaf {
            l.region_path.push(rank as u16);
            result.push(l);
        }
        i = j;
    }
    page.projected_lines = result;
    n_split
}

/// Minimum absolute mean antisymmetric order logit required for the model's reading-order head
/// to override XY-cut order between a pair of layout blocks.
const ORDER_CONFIDENCE_TAU: f32 = 2.0;

/// Reorder projected lines by the layout model's reading-order head when the loaded model carries
/// one (`ModelBlock::prec` populated).
///
/// For each pair of blocks `(a, b)`, the model's order decision is accepted only when
/// `|prec[a][b]| > ORDER_CONFIDENCE_TAU`; otherwise XY-cut order (each block's first projected
/// line) is kept. Blocks are ranked by Copeland wins over those pairwise decisions (ties broken
/// by XY-cut order), and lines follow their block's rank while preserving XY-cut order inside
/// each block. Numeric page footers remain at the end of the page, and non-table region paths
/// are rebuilt from block indices so downstream markdown grouping follows the new order.
///
/// Returns the number of lines whose index changed. Models without a reading-order head leave
/// `page.projected_lines` untouched and return `0`.
pub(crate) fn reorder_by_model_order(page: &mut ParsedPage) -> usize {
    let blocks = &page.model_blocks;
    let nl = page.projected_lines.len();
    if blocks.len() < 2 || nl < 2 || blocks.iter().all(|b| b.prec.is_empty()) {
        return 0;
    }
    let block_idx = |l: &ProjectedLine| -> Option<usize> {
        let cx = l.bbox.x + l.bbox.width / 2.0;
        let cy = l.bbox.y + l.bbox.height / 2.0;
        blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                !b.prec.is_empty()
                    && b.bbox.x <= cx
                    && cx <= b.bbox.x + b.bbox.width
                    && b.bbox.y <= cy
                    && cy <= b.bbox.y + b.bbox.height
            })
            .min_by(|a, b| {
                (a.1.bbox.width * a.1.bbox.height).total_cmp(&(b.1.bbox.width * b.1.bbox.height))
            })
            .map(|(i, _)| i)
    };
    let nbk = blocks.len();
    let mut first = vec![usize::MAX; nbk];
    for (k, l) in page.projected_lines.iter().enumerate() {
        if let Some(b) = block_idx(l) {
            first[b] = first[b].min(k);
        }
    }
    // On a strictly single-column page (no two active blocks sit side-by-side
    // in distinct horizontal columns), top-to-bottom `y` order is already exact.
    // Skip model reordering so a noisy `prec` head cannot hoist a narrow wrap
    // line above a centered heading or invert a single-column RTL page.
    let has_side_by_side = (0..nbk).any(|a| {
        if first[a] == usize::MAX {
            return false;
        }
        let ba = &blocks[a].bbox;
        ((a + 1)..nbk).any(|b| {
            if first[b] == usize::MAX {
                return false;
            }
            let bb = &blocks[b].bbox;
            let v_overlap = (ba.y + ba.height).min(bb.y + bb.height) - ba.y.max(bb.y);
            let min_h = ba.height.min(bb.height).max(1.0);
            let h_disjoint = ba.x + ba.width <= bb.x + 4.0 || bb.x + bb.width <= ba.x + 4.0;
            v_overlap >= 0.2 * min_h && h_disjoint
        })
    });
    if !has_side_by_side {
        return 0;
    }
    let mut wins = vec![0i32; nbk];
    for a in 0..nbk {
        for b in (a + 1)..nbk {
            if first[a] == usize::MAX || first[b] == usize::MAX {
                continue;
            }
            // Two blocks stacked vertically in the same column (overlapping
            // horizontally by at least half the narrower block and disjoint
            // vertically) always read top-to-bottom in every upright script
            // (LTR and RTL alike). Enforcing this prevents a confused order
            // head from inverting a single-column page upside down.
            let ba = &blocks[a].bbox;
            let bb = &blocks[b].bbox;
            let h_overlap = (ba.x + ba.width).min(bb.x + bb.width) - ba.x.max(bb.x);
            let min_w = ba.width.min(bb.width).max(1.0);
            let same_col_stacked = h_overlap >= 0.5 * min_w
                && (ba.y + ba.height <= bb.y + 2.0 || bb.y + bb.height <= ba.y + 2.0);
            let a_first = if same_col_stacked {
                ba.y < bb.y
            } else {
                let p = blocks[a].prec.get(b).copied().unwrap_or(0.0);
                if p.abs() > ORDER_CONFIDENCE_TAU {
                    p > 0.0
                } else {
                    first[a] < first[b]
                }
            };
            if a_first {
                wins[a] += 1;
            } else {
                wins[b] += 1;
            }
        }
    }
    let mut bidx: Vec<usize> = (0..nbk).collect();
    bidx.sort_by(|&a, &b| wins[b].cmp(&wins[a]).then(first[a].cmp(&first[b])));
    let mut grank = vec![u32::MAX; nbk];
    for (r, &b) in bidx.iter().enumerate() {
        grank[b] = r as u32;
    }
    let mut carry = -1f32;
    let bk: Vec<f32> = page
        .projected_lines
        .iter()
        .map(|l| {
            let r = block_idx(l).map(|b| grank[b] as f32).unwrap_or(carry + 0.5);
            carry = r;
            r
        })
        .collect();
    let mut order: Vec<usize> = (0..nl).collect();
    order.sort_by(|&a, &b| bk[a].total_cmp(&bk[b]).then(a.cmp(&b)));
    let moved = order.iter().enumerate().filter(|(r, k)| *r != **k).count();
    if moved == 0 {
        return 0;
    }
    let blocks = &page.model_blocks;
    let block_of = |l: &ProjectedLine| -> Option<usize> {
        let cx = l.bbox.x + l.bbox.width / 2.0;
        let cy = l.bbox.y + l.bbox.height / 2.0;
        blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.bbox.x <= cx
                    && cx <= b.bbox.x + b.bbox.width
                    && b.bbox.y <= cy
                    && cy <= b.bbox.y + b.bbox.height
            })
            .min_by(|a, b| {
                (a.1.bbox.width * a.1.bbox.height).total_cmp(&(b.1.bbox.width * b.1.bbox.height))
            })
            .map(|(i, _)| i)
    };
    let old = std::mem::take(&mut page.projected_lines);
    let mut out: Vec<ProjectedLine> = Vec::with_capacity(nl);
    // never NUMERIC_FOOTER_PATH ([u16::MAX]): markdown splits the page at the first line carrying it
    let mut prev_path: Vec<u16> = vec![u16::MAX - 1, u16::MAX];
    let is_footer = |l: &ProjectedLine| l.region_path == crate::projection::NUMERIC_FOOTER_PATH;
    let (body, mut foot): (Vec<usize>, Vec<usize>) =
        order.into_iter().partition(|&k| !is_footer(&old[k]));
    foot.sort_unstable();
    for k in body {
        let mut l = old[k].clone();
        // Table and figure-text lines keep the projection's region path (table extraction groups
        // by it); other lines take their block's path under a prefix no XY-cut path uses.
        l.region_path = match block_of(&l) {
            Some(b) if matches!(BLOCK_CLASSES[blocks[b].class], "Table" | "FigureText") => {
                l.region_path.clone()
            }
            Some(b) => vec![u16::MAX - 1, b as u16],
            None => prev_path.clone(),
        };
        prev_path = l.region_path.clone();
        out.push(l);
    }
    out.extend(foot.into_iter().map(|k| old[k].clone()));
    page.projected_lines = out;
    moved
}

#[cfg(test)]
mod tests {
    use super::{bullet_marker_token, numeric_token, reorder_by_model_order};
    use crate::markdown_layout::test_helpers::{line as th_line, page as th_page};
    use crate::table_model::ModelBlock;
    use crate::types::{ParsedPage, ProjectedLine, Rect};

    fn mk_line(text: &str, x: f32, y: f32, path: Vec<u16>) -> ProjectedLine {
        let mut l = th_line(text, x, y, 12.0, 10.0);
        l.bbox.width = 80.0;
        l.region_path = path;
        l
    }

    fn mk_page(lines: Vec<ProjectedLine>, blocks: Vec<ModelBlock>) -> ParsedPage {
        let mut p = th_page(lines);
        p.model_blocks = blocks;
        p
    }

    #[test]
    fn order_head_noop_without_prec_and_below_tau() {
        let b0 = ModelBlock {
            bbox: Rect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 40.0,
            },
            class: 0,
            text: "A".into(),
            prec: Vec::new(),
        };
        let b1 = ModelBlock {
            bbox: Rect {
                x: 200.0,
                y: 0.0,
                width: 100.0,
                height: 40.0,
            },
            class: 0,
            text: "B".into(),
            prec: Vec::new(),
        };
        let mut p = mk_page(
            vec![
                mk_line("A1", 10.0, 10.0, vec![0]),
                mk_line("B1", 210.0, 10.0, vec![1]),
            ],
            vec![b0, b1],
        );
        assert_eq!(reorder_by_model_order(&mut p), 0);

        // Low-confidence reversal (|prec| = 1.5 <= 2.0) keeps XY-cut order.
        p.model_blocks[0].prec = vec![0.0, -1.5];
        p.model_blocks[1].prec = vec![1.5, 0.0];
        assert_eq!(reorder_by_model_order(&mut p), 0);
        assert_eq!(p.projected_lines[0].text, "A1");
    }

    #[test]
    fn order_head_reorders_confident_blocks_and_keeps_footer_last() {
        let b0 = ModelBlock {
            bbox: Rect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 60.0,
            },
            class: 0,
            text: "A".into(),
            prec: vec![0.0, -3.5],
        };
        let b1 = ModelBlock {
            bbox: Rect {
                x: 200.0,
                y: 0.0,
                width: 100.0,
                height: 60.0,
            },
            class: 0,
            text: "B".into(),
            prec: vec![3.5, 0.0],
        };
        let mut p = mk_page(
            vec![
                mk_line("A1", 10.0, 10.0, vec![0]),
                mk_line("A2", 10.0, 30.0, vec![0]),
                mk_line("B1", 210.0, 10.0, vec![1]),
                mk_line(
                    "1",
                    250.0,
                    750.0,
                    crate::projection::NUMERIC_FOOTER_PATH.to_vec(),
                ),
            ],
            vec![b0, b1],
        );
        assert!(reorder_by_model_order(&mut p) > 0);
        let texts: Vec<&str> = p.projected_lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["B1", "A1", "A2", "1"]);
    }

    #[test]
    fn numeric_tokens_are_margins() {
        for t in [
            "19",
            "14:00-14:10",
            "2pm",
            "5:35pm",
            "(3)",
            "§3.1",
            "2025",
            "1.2.3.",
        ] {
            assert!(numeric_token(t), "{t}");
        }
        for t in ["Abstract", "a", "pm", "Room", "7F", "COVID-19", "-", "..."] {
            assert!(!numeric_token(t), "{t}");
        }
    }

    #[test]
    fn order_head_preserves_top_to_bottom_in_single_column() {
        // Two blocks stacked vertically in the same column with inverted model
        // precedence must still read top-to-bottom (prevents upside-down RTL
        // single-column inversions).
        let top = ModelBlock {
            bbox: Rect {
                x: 50.0,
                y: 50.0,
                width: 400.0,
                height: 100.0,
            },
            class: 0,
            text: "Top".into(),
            prec: vec![0.0, -4.0],
        };
        let bot = ModelBlock {
            bbox: Rect {
                x: 50.0,
                y: 200.0,
                width: 400.0,
                height: 100.0,
            },
            class: 0,
            text: "Bot".into(),
            prec: vec![4.0, 0.0],
        };
        let mut p = mk_page(
            vec![
                mk_line("Top heading", 60.0, 60.0, vec![0]),
                mk_line("Bottom paragraph", 60.0, 210.0, vec![0]),
            ],
            vec![top, bot],
        );
        assert_eq!(reorder_by_model_order(&mut p), 0);
        let texts: Vec<&str> = p.projected_lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["Top heading", "Bottom paragraph"]);

        // Centered header + short left-aligned wrap line (no horizontal overlap,
        // no vertical overlap): still single-column, must not hoist wrap line.
        let hdr = ModelBlock {
            bbox: Rect {
                x: 300.0,
                y: 30.0,
                width: 240.0,
                height: 12.0,
            },
            class: 0,
            text: "Header".into(),
            prec: vec![0.0, -4.0],
        };
        let wrap = ModelBlock {
            bbox: Rect {
                x: 100.0,
                y: 85.0,
                width: 180.0,
                height: 12.0,
            },
            class: 0,
            text: "who acquire access.".into(),
            prec: vec![4.0, 0.0],
        };
        let mut p2 = mk_page(
            vec![
                mk_line("Header", 305.0, 32.0, vec![0]),
                mk_line("who acquire access.", 105.0, 86.0, vec![0]),
            ],
            vec![hdr, wrap],
        );
        assert_eq!(reorder_by_model_order(&mut p2), 0);
    }

    #[test]
    fn bullet_markers_are_marginal() {
        for tok in ["\u{f0b7}", "•", "▪", "-", "*", "»"] {
            assert!(bullet_marker_token(tok), "expected bullet marker: {tok:?}");
        }
        for tok in ["A", "1.", "word", "--", "•x"] {
            assert!(
                !bullet_marker_token(tok),
                "expected non-bullet token: {tok:?}"
            );
        }
    }
}
