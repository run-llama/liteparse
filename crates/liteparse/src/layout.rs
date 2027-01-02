//! Public, serializable view of the markdown classifier's block decomposition.
//!
//! The classifier's internal [`Block`](crate::markdown_layout::Block) is a Rust
//! enum with per-variant payloads. That shape can't cross the napi or PyO3
//! boundary — neither supports enums carrying data — so the public type is a
//! single flat struct discriminated by `kind`, with the variant-specific fields
//! as `Option`s. This mirrors how the crate already exposes
//! `StructureAttributeValue` to the bindings, and keeps one block shape across
//! Rust, JSON, Node, Python, and WASM instead of three divergent ones.
//!
//! Every field that doesn't apply to a block's `kind` is `None` and is skipped
//! during serialization, so a heading serializes as `{kind, text, level, bbox}`
//! rather than a wall of nulls.

use serde::{Deserialize, Serialize};

use crate::markdown_layout::{Block, Cell, PositionedBlock, SpanCell};
use crate::types::{ParsedPage, Rect, TextItem};

/// One table cell: its rendered text and the region it occupied.
///
/// `bbox` is `None` for cells with no ink behind them — padding inserted to
/// square off a ragged grid, or halves of a merged run split at an estimated
/// position rather than an observed boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutCell {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<Rect>,
    /// Merge spans, present only when > 1. In a `merged_table`, a cell that a
    /// neighbour's span covers is absent from its row (the HTML model). In a
    /// `table`, the covered cell stays in its row as an empty cell without a
    /// box, so each row keeps one cell per column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colspan: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rowspan: Option<u16>,
    /// Indices into the page's `text_items` of the items the cell's text was
    /// read from, in reading order, without repeats. One item can feed
    /// several cells when a run that straddles a column boundary is split.
    /// Empty for padding cells.
    #[serde(default)]
    pub text_item_indices: Vec<usize>,
}

impl From<&Cell> for LayoutCell {
    fn from(c: &Cell) -> Self {
        LayoutCell {
            text: c.text.clone(),
            bbox: c.bbox.clone(),
            colspan: None,
            rowspan: None,
            text_item_indices: unique(&c.text_item_indices),
        }
    }
}

impl From<&SpanCell> for LayoutCell {
    fn from(c: &SpanCell) -> Self {
        LayoutCell {
            text: c.text.clone(),
            bbox: c.bbox.clone(),
            colspan: (c.colspan > 1).then_some(c.colspan),
            rowspan: (c.rowspan > 1).then_some(c.rowspan),
            text_item_indices: unique(&c.text_item_indices),
        }
    }
}

/// `indices` with repeats dropped, first occurrence kept.
fn unique(indices: &[usize]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::with_capacity(indices.len());
    for &i in indices {
        if !out.contains(&i) {
            out.push(i);
        }
    }
    out
}

/// A classified block plus where it sits on the page.
///
/// `kind` discriminates the block; see each field for which kinds populate it.
/// Blocks appear in reading order. Model text blocks can differ from Markdown groupings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayoutBlock {
    /// One of `heading`, `paragraph`, `list_item`, `code`, `table`,
    /// `merged_table`, `grid_fallback`, `rule`, `figure`, `caption`.
    pub kind: String,
    /// Zero-based index of the linked table or figure in this page's blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<usize>,
    /// Zero-based index of the linked caption in this page's blocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<usize>,
    /// Rendered text for the text-bearing kinds (`heading`, `paragraph`, `caption`,
    /// `list_item`). Table text lives in `header`/`rows`; code and grid text in
    /// `lines`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Heading level (1–6), or list nesting depth for `list_item`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    /// Whether the block's text is uniformly bold / italic. `paragraph` and
    /// `list_item` only; omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// `list_item`: whether the list is ordered, and the original marker as it
    /// appeared on the page (`138.`, `iii)`, `•`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ordered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    /// Verbatim source lines for `code` and `grid_fallback`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<String>>,
    /// Best-effort language hint for `code`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// `table`: the header row, when one was detected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<Vec<LayoutCell>>,
    /// `table`: the body rows. `merged_table`: all rows (header rows lead,
    /// counted by `header_rows`); rows are ragged — cells covered by a
    /// neighbour's span are absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<Vec<LayoutCell>>>,
    /// `merged_table`: how many leading rows of `rows` are header rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_rows: Option<usize>,
    /// `figure`: the image's page-scoped id and encoded format, matching the
    /// `img_{id}.{format}` target the markdown renderer emits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Region of the page this block occupies, in the same top-left, 72-DPI
    /// viewport space as `text_items`. The union of every source line that fed
    /// the block, so a wrapped heading or multi-line paragraph reports its full
    /// band. `None` when the block has no page geometry behind it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<Rect>,
    /// Indices into the page's `text_items` of every item the block was read
    /// from, sorted. For tables, the union of the cells' (plus text read inside
    /// the table that no cell holds). For `figure`, the text read inside it
    /// (chart labels), when the layout model is on; else empty, as for a `rule`
    /// drawn as a stroke.
    #[serde(default)]
    pub text_item_indices: Vec<usize>,
}

impl LayoutBlock {
    /// Base value with every variant-specific field cleared.
    fn of(kind: &'static str, bbox: Option<Rect>) -> Self {
        LayoutBlock {
            kind: kind.to_string(),
            target: None,
            caption: None,
            text: None,
            level: None,
            bold: false,
            italic: false,
            ordered: None,
            marker: None,
            lines: None,
            lang: None,
            header: None,
            rows: None,
            header_rows: None,
            id: None,
            format: None,
            bbox,
            text_item_indices: Vec::new(),
        }
    }
}

/// Layout cells for one table row. The row keeps one cell per column, so a
/// consumer that ignores spans sees the same grid as before. A cell that spans
/// columns gets `colspan`. A covered cell stays as an empty cell without a box.
fn cells(row: &[Cell]) -> Vec<LayoutCell> {
    let mut out: Vec<LayoutCell> = row.iter().map(LayoutCell::from).collect();
    let mut head = 0;
    for (i, cell) in row.iter().enumerate() {
        if cell.covered && i > 0 {
            out[i].bbox = None;
            let span = out[head].colspan.unwrap_or(1) + 1;
            out[head].colspan = Some(span);
        } else {
            head = i;
        }
    }
    out
}

impl From<&PositionedBlock> for LayoutBlock {
    fn from(pb: &PositionedBlock) -> Self {
        let bbox = pb.bbox.clone();
        let block = match &pb.block {
            Block::Heading { level, text } => LayoutBlock {
                text: Some(text.clone()),
                level: Some(*level),
                ..LayoutBlock::of("heading", bbox)
            },
            Block::Paragraph { text, bold, italic } => LayoutBlock {
                text: Some(text.clone()),
                bold: *bold,
                italic: *italic,
                ..LayoutBlock::of("paragraph", bbox)
            },
            Block::ListItem {
                ordered,
                marker,
                level,
                text,
                bold,
                italic,
            } => LayoutBlock {
                text: Some(text.clone()),
                level: Some(*level),
                ordered: Some(*ordered),
                marker: Some(marker.clone()),
                bold: *bold,
                italic: *italic,
                ..LayoutBlock::of("list_item", bbox)
            },
            Block::CodeBlock { lines, lang } => LayoutBlock {
                lines: Some(lines.clone()),
                lang: lang.clone(),
                ..LayoutBlock::of("code", bbox)
            },
            Block::Table { header, rows } => LayoutBlock {
                header: header.as_ref().map(|h| cells(h)),
                rows: Some(rows.iter().map(|r| cells(r)).collect()),
                ..LayoutBlock::of("table", bbox)
            },
            Block::MergedTable { rows, header_rows } => LayoutBlock {
                header_rows: Some(*header_rows),
                rows: Some(
                    rows.iter()
                        .map(|r| r.iter().map(LayoutCell::from).collect())
                        .collect(),
                ),
                ..LayoutBlock::of("merged_table", bbox)
            },
            Block::GridFallback { lines } => LayoutBlock {
                lines: Some(lines.clone()),
                ..LayoutBlock::of("grid_fallback", bbox)
            },
            Block::HorizontalRule => LayoutBlock::of("rule", bbox),
            Block::Figure { id, format } => LayoutBlock {
                id: Some(id.clone()),
                format: Some(format.clone()),
                ..LayoutBlock::of("figure", bbox)
            },
        };
        let mut text_item_indices = match &pb.block {
            Block::Table { .. } | Block::MergedTable { .. } => block
                .header
                .iter()
                .flatten()
                .chain(block.rows.iter().flatten().flatten())
                .flat_map(|c| c.text_item_indices.iter().copied())
                .collect(),
            _ => pb.text_item_indices.clone(),
        };
        text_item_indices.sort_unstable();
        text_item_indices.dedup();
        LayoutBlock {
            text_item_indices,
            ..block
        }
    }
}

/// The page's layout blocks with a joint model's blocks in place of the
/// heuristic text blocks: heuristic figures and tables stay (their rows / ids come from those
/// paths), every model block whose centre falls in a kept table is dropped, and the rest are
/// emitted by class (heading / title, page header / footer, list item, code, caption, else paragraph,
/// which also takes a table block no kept table covers; figure text is left to the figures).
/// Text the model blocks leave unclaimed links to the kept table or figure holding it, else
/// keeps its heuristic block, so every item the Markdown renders is in some block.
pub(crate) fn with_model_blocks(
    page: &ParsedPage,
    heuristic: Vec<LayoutBlock>,
) -> Vec<LayoutBlock> {
    let (kept, rest): (Vec<LayoutBlock>, Vec<LayoutBlock>) = heuristic.into_iter().partition(|b| {
        matches!(
            b.kind.as_str(),
            "table" | "merged_table" | "grid_fallback" | "figure"
        )
    });
    let inside = |r: &Rect| {
        let (cx, cy) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
        kept.iter().any(|t| {
            t.kind != "figure"
                && t.bbox.as_ref().is_some_and(|b| {
                    b.x <= cx && cx <= b.x + b.width && b.y <= cy && cy <= b.y + b.height
                })
        })
    };
    let mut out = kept.clone();
    // each text item links to one block: the kept heuristic blocks' items first, then the model
    // block holding the item's centre
    let mut claimed: std::collections::HashSet<usize> = kept
        .iter()
        .flat_map(|b| b.text_item_indices.iter().copied())
        .collect();
    for m in &page.model_blocks {
        if inside(&m.bbox) || m.text.trim().is_empty() {
            continue;
        }
        let (kind, level): (&'static str, Option<u8>) =
            match crate::table_model::BLOCK_CLASSES[m.class] {
                "Title" => ("heading", Some(1)),
                "Heading" => ("heading", Some(2)),
                "PageHeader" => ("page_header", None),
                "PageFooter" => ("page_footer", None),
                "Caption" => ("caption", None),
                "List" => ("list_item", None),
                "Code" => ("code", None),
                // figure text (chart labels, a diagram's words) is the figure's: it links to the
                // figure holding it below, rather than becoming a block over the picture
                "FigureText" => continue,
                // a Table block no kept table covers (those were dropped above) is most often a
                // misread (an address, key/value lines, a numbered list): its text keeps the
                // model's grouping and box, as a paragraph (#787)
                _ => ("paragraph", None),
            };
        let mut b = LayoutBlock::of(kind, Some(m.bbox.clone()));
        b.level = level;
        let r = &m.bbox;
        b.text_item_indices = page
            .text_items
            .iter()
            .enumerate()
            .filter(|(i, it)| {
                let (cx, cy) = (it.x + it.width / 2.0, it.y + it.height / 2.0);
                !claimed.contains(i)
                    && !it.text.trim().is_empty()
                    && r.x <= cx
                    && cx <= r.x + r.width
                    && r.y <= cy
                    && cy <= r.y + r.height
            })
            .map(|(i, _)| i)
            .collect();
        // the text is the claimed items', as the Markdown renders them: the model's own unit text
        // is raw PDFium characters (no ligature or glyph-name recovery, its own word spacing,
        // `minor` runs left out), and a block with no items behind it has no text on the page
        if b.text_item_indices.is_empty() {
            continue;
        }
        claimed.extend(b.text_item_indices.iter().copied());
        // the box covers the text it now carries: an item can reach past the model block that
        // holds its centre (one item split over several model blocks, the rest dropped)
        if let Some(r) = items_bbox(&page.text_items, &b.text_item_indices) {
            Rect::extend(&mut b.bbox, &r);
        }
        let lines = item_lines(&page.text_items, &b.text_item_indices);
        if kind == "code" {
            b.lines = Some(lines);
        } else {
            b.text = Some(lines.join(" "));
        }
        out.push(b);
    }
    // Text no model block claimed: a Table / FigureText region with no kept table over it (often
    // a misread: an address or key/value lines), part of a block dropped for centring in a table,
    // or items outside every model block. Each such item keeps the heuristic block it is in, as
    // the Markdown renders it: the whole block when none of its text was claimed, else the
    // unclaimed part (#787).
    let has_text = |i: &usize| {
        page.text_items
            .get(*i)
            .is_some_and(|it| !it.text.trim().is_empty())
    };
    for h in &rest {
        let own: Vec<usize> = h
            .text_item_indices
            .iter()
            .copied()
            .filter(has_text)
            .collect();
        let orphans: Vec<usize> = own
            .iter()
            .copied()
            .filter(|i| !claimed.contains(i))
            .collect();
        if orphans.is_empty() {
            continue;
        }
        claimed.extend(orphans.iter().copied());
        // text read inside a kept table (a line the table's cells didn't match, emitted beside it
        // in the Markdown) or figure (chart labels) links to the block holding it rather than
        // becoming a block over it; item by item, as one such line can cross two tables
        let table_at = |i: usize| {
            let it = &page.text_items[i];
            let (cx, cy) = (it.x + it.width / 2.0, it.y + it.height / 2.0);
            kept.iter().position(|t| {
                t.bbox.as_ref().is_some_and(|b| {
                    b.x <= cx && cx <= b.x + b.width && b.y <= cy && cy <= b.y + b.height
                })
            })
        };
        let mut outside: Vec<usize> = Vec::new();
        for i in orphans {
            match table_at(i) {
                // `out` starts with the kept blocks, in order
                Some(k) => {
                    let t = &mut out[k].text_item_indices;
                    if let Err(at) = t.binary_search(&i) {
                        t.insert(at, i);
                    }
                }
                None => outside.push(i),
            }
        }
        let orphans = outside;
        if orphans.is_empty() {
            continue;
        }
        if orphans.len() == own.len() {
            out.push(h.clone());
            continue;
        }
        let lines = item_lines(&page.text_items, &orphans);
        let mut b = LayoutBlock {
            bbox: items_bbox(&page.text_items, &orphans),
            text_item_indices: orphans,
            ..h.clone()
        };
        if b.lines.is_some() {
            b.lines = Some(lines);
        } else {
            b.text = Some(lines.join(" "));
        }
        out.push(b);
    }
    clip_to_page(&mut out, page.page_width, page.page_height);
    let order = xy_cut_order(&out, page.page_width * page.page_height);
    let mut slots: Vec<Option<LayoutBlock>> = out.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// Link only standalone model captions, once the page is in reading order.
pub(crate) fn link_captions(blocks: &mut [LayoutBlock]) {
    fn valid_box(block: &LayoutBlock) -> Option<&Rect> {
        block.bbox.as_ref().filter(|r| {
            r.width > 0.0
                && r.height > 0.0
                && (r.x + r.width).is_finite()
                && (r.y + r.height).is_finite()
        })
    }

    let mut proposals = Vec::new();
    for (i, caption) in blocks.iter().enumerate() {
        if caption.kind != "caption" {
            continue;
        }
        let Some(c) = valid_box(caption) else {
            continue;
        };
        let prefix = caption
            .text
            .as_deref()
            .unwrap_or_default()
            .trim_start()
            .split(|ch: char| !ch.is_alphabetic())
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut candidates = Vec::new();
        for (j, target) in blocks.iter().enumerate() {
            let mismatch = match target.kind.as_str() {
                "figure" => prefix == "table",
                "table" | "merged_table" => matches!(prefix.as_str(), "fig" | "figure"),
                _ => continue,
            };
            let Some(t) = valid_box(target) else {
                continue;
            };
            // Require at least half the narrower box in the same column and a gap
            // of at most two caption heights, capped for multi-line captions. A figure's
            // box often runs a little into its caption (gap < 0): that still counts while
            // the caption reaches past the target, but text wholly inside it does not.
            let overlap = (c.x + c.width).min(t.x + t.width) - c.x.max(t.x);
            let alignment = overlap / c.width.min(t.width);
            let gap = (c.y - (t.y + t.height)).max(t.y - (c.y + c.height));
            let limit = (2.0 * c.height).min(36.0);
            if alignment >= 0.5 && gap > -c.height && gap.abs() <= limit {
                candidates.push(((mismatch, gap.abs(), -alignment), j));
            }
        }
        // A caption with equally plausible targets stays unlinked. Never redirect
        // a losing caption to a more distant object when its first choice is taken.
        candidates.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let Some(&(score, j)) = candidates.first() else {
            continue;
        };
        if candidates.get(1).is_none_or(|next| next.0 != score) {
            proposals.push((score, i, j));
        }
    }
    // Prefer the closest, best aligned caption, breaking ties in reading order.
    proposals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    for (_, i, j) in proposals {
        if blocks[j].caption.is_none() {
            blocks[i].target = Some(j);
            blocks[j].caption = Some(i);
        }
    }
}

/// The text of `items[idxs]` as lines, top to bottom, each line's items in reading order (left
/// to right, or right to left on a right-to-left line). Items that touch join without a space,
/// so a word split across items (a style change mid-word) stays whole.
fn item_lines(items: &[TextItem], idxs: &[usize]) -> Vec<String> {
    let mut sorted: Vec<&TextItem> = idxs.iter().filter_map(|&i| items.get(i)).collect();
    sorted.sort_by(|a, b| (a.y + a.height / 2.0).total_cmp(&(b.y + b.height / 2.0)));
    let mut lines: Vec<Vec<&TextItem>> = Vec::new();
    for it in sorted {
        let cy = it.y + it.height / 2.0;
        match lines.last_mut() {
            Some(l)
                if (cy - (l[0].y + l[0].height / 2.0)).abs() < 0.5 * l[0].height.max(it.height) =>
            {
                l.push(it)
            }
            _ => lines.push(vec![it]),
        }
    }
    lines
        .into_iter()
        .map(|mut l| {
            l.sort_by(|a, b| a.x.total_cmp(&b.x));
            let rtl = crate::bidi::is_rtl_pieces(l.iter().map(|it| it.text.as_str()));
            let pieces: Vec<_> = l.iter().map(|it| crate::bidi::Piece::of(it)).collect();
            let l: Vec<&TextItem> = crate::bidi::reading_order(&pieces, rtl)
                .into_iter()
                .map(|(i, _)| l[i])
                .collect();
            let mut out = String::new();
            let mut prev: Option<&TextItem> = None;
            for it in l {
                let t = it.text.trim();
                if t.is_empty() {
                    continue;
                }
                if let Some(p) = prev {
                    let gap = if it.x < p.x {
                        p.x - (it.x + it.width)
                    } else {
                        it.x - (p.x + p.width)
                    };
                    let spaced = p.text.ends_with(char::is_whitespace)
                        || it.text.starts_with(char::is_whitespace);
                    if spaced || gap > 0.1 * p.height.max(it.height) {
                        out.push(' ');
                    }
                }
                out.push_str(t);
                prev = Some(it);
            }
            out
        })
        .collect()
}

/// The union of the boxes of `items[idxs]`.
fn items_bbox(items: &[TextItem], idxs: &[usize]) -> Option<Rect> {
    let mut r: Option<Rect> = None;
    for it in idxs.iter().filter_map(|&i| items.get(i)) {
        Rect::extend(
            &mut r,
            &Rect {
                x: it.x,
                y: it.y,
                width: it.width,
                height: it.height,
            },
        );
    }
    r
}

/// Block indices in reading order by recursive XY-cut over the block boxes: a region splits at a
/// vertical gutter clear of every block top to bottom (columns, read left to right) when there
/// is one (the widest), else at its topmost horizontal gap (the band above it first); a region with neither
/// reads top to bottom, then left to right. Blocks covering half the page or more (full-bleed
/// backgrounds) would hide every gutter, so they come first and take no part in the cuts.
fn xy_cut_order(blocks: &[LayoutBlock], page_area: f32) -> Vec<usize> {
    let rect = |i: usize| {
        blocks[i].bbox.clone().unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        })
    };
    let (mut order, rest): (Vec<usize>, Vec<usize>) = (0..blocks.len())
        .partition(|&i| page_area > 0.0 && rect(i).width * rect(i).height >= 0.5 * page_area);
    let boxes: Vec<[f32; 4]> = (0..blocks.len())
        .map(|i| {
            let r = rect(i);
            [r.x, r.y, r.x + r.width, r.y + r.height]
        })
        .collect();
    xy_cut(&boxes, rest, &mut order);
    order
}

/// A gap of at least `min` between the intervals `[lo, hi)` of `ids` along one axis (`a` = 0 for
/// x, 1 for y): the widest, or with `first` the lowest; its cut position and width.
fn find_gap(
    boxes: &[[f32; 4]],
    ids: &[usize],
    a: usize,
    min: f32,
    first: bool,
) -> Option<(f32, f32)> {
    let mut iv: Vec<(f32, f32)> = ids
        .iter()
        .map(|&i| (boxes[i][a], boxes[i][a + 2]))
        .collect();
    iv.sort_by(|p, q| p.0.total_cmp(&q.0));
    let mut best: Option<(f32, f32)> = None;
    let mut reach = f32::NEG_INFINITY;
    for (lo, hi) in iv {
        if reach > f32::NEG_INFINITY && lo - reach >= min && best.is_none_or(|b| lo - reach > b.1) {
            best = Some(((lo + reach) / 2.0, lo - reach));
            if first {
                break;
            }
        }
        reach = reach.max(hi);
    }
    best
}

fn xy_cut(boxes: &[[f32; 4]], ids: Vec<usize>, out: &mut Vec<usize>) {
    if ids.len() <= 1 {
        out.extend(ids);
        return;
    }
    let (axis, cut) = if let Some((c, _)) = find_gap(boxes, &ids, 0, 4.0, false) {
        (0, c)
    } else if let Some((c, _)) = find_gap(boxes, &ids, 1, 1.0, true) {
        (1, c)
    } else {
        let mut ids = ids;
        ids.sort_by(|&a, &b| {
            boxes[a][1]
                .total_cmp(&boxes[b][1])
                .then(boxes[a][0].total_cmp(&boxes[b][0]))
        });
        out.extend(ids);
        return;
    };
    let (first, second): (Vec<usize>, Vec<usize>) = ids
        .into_iter()
        .partition(|&i| (boxes[i][axis] + boxes[i][axis + 2]) / 2.0 < cut);
    xy_cut(boxes, first, out);
    xy_cut(boxes, second, out);
}

/// Public block list for one page: the classifier's blocks converted to the
/// flat serializable shape, with geometry in the page's viewport frame.
///
/// Block and cell boxes are unioned from `ProjectedLine.bbox`, which lives in
/// the *projection* frame. On pages where rotation handling moved text (see
/// `ParsedPage::projected_item_frames`) that frame is a virtual canvas —
/// unrotated sidebars, body text pushed a page-height down — so those boxes
/// are mapped back here through the items they were read from. Pages
/// without rotated text pass through unchanged.
pub(crate) fn blocks_for_page(page: &ParsedPage, blocks: &[PositionedBlock]) -> Vec<LayoutBlock> {
    let mut out: Vec<LayoutBlock> = blocks.iter().map(LayoutBlock::from).collect();
    let n_items = page.text_items.len();
    for block in &mut out {
        block.text_item_indices.retain(|&i| i < n_items);
        for cell in block
            .header
            .iter_mut()
            .flatten()
            .chain(block.rows.iter_mut().flatten().flatten())
        {
            cell.text_item_indices.retain(|&i| i < n_items);
        }
    }
    if !page.projected_item_frames.is_empty() {
        // A table's boxes go through the quarter turn, which carries its empty cells and the
        // grid's borders (see `remap_to_page_frame`); its cells' item links (#787) must not turn
        // them into the union of the items read, which drops both. It is remapped without its
        // links, then gets them back.
        let is_table = |b: &LayoutBlock| matches!(b.kind.as_str(), "table" | "merged_table");
        let mut links: Vec<(usize, Vec<Vec<usize>>)> = Vec::new();
        for (k, block) in out.iter_mut().enumerate() {
            if !is_table(block) {
                continue;
            }
            let mut saved = vec![std::mem::take(&mut block.text_item_indices)];
            for cell in block
                .header
                .iter_mut()
                .flatten()
                .chain(block.rows.iter_mut().flatten().flatten())
            {
                saved.push(std::mem::take(&mut cell.text_item_indices));
            }
            links.push((k, saved));
        }
        remap_to_page_frame(&mut out, &page.text_items, &page.projected_item_frames);
        for (k, saved) in links {
            let block = &mut out[k];
            let mut saved = saved.into_iter();
            block.text_item_indices = saved.next().unwrap_or_default();
            for cell in block
                .header
                .iter_mut()
                .flatten()
                .chain(block.rows.iter_mut().flatten().flatten())
            {
                cell.text_item_indices = saved.next().unwrap_or_default();
            }
        }
    }
    clip_to_page(&mut out, page.page_width, page.page_height);
    out
}

/// Clip block and cell boxes to the page. Ruled-grid boundaries come from
/// vector paths, whose bounds PDFium reports unclipped, so a path drawn past
/// the page edge would otherwise stretch a column (and the table) off the page;
/// a full-bleed image's bounds and text set past the edge overhang it too. A
/// box outside the page is no region of it (and a consumer normalizing by the
/// page size gets coordinates outside [0, 1]).
fn clip_to_page(blocks: &mut [LayoutBlock], width: f32, height: f32) {
    if !(width > 0.0 && width.is_finite() && height > 0.0 && height.is_finite()) {
        return;
    }
    for block in blocks.iter_mut() {
        let cells = block
            .header
            .iter_mut()
            .flatten()
            .chain(block.rows.iter_mut().flatten().flatten());
        for r in std::iter::once(&mut block.bbox)
            .chain(cells.map(|c| &mut c.bbox))
            .flatten()
        {
            clip_rect(r, width, height);
        }
    }
}

/// Leaves a non-finite rect as-is (`f32::clamp` panics on NaN, and `inf - inf` is NaN).
fn clip_rect(r: &mut Rect, width: f32, height: f32) {
    if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) {
        return;
    }
    let x1 = (r.x + r.width).clamp(0.0, width);
    let y1 = (r.y + r.height).clamp(0.0, height);
    r.x = r.x.clamp(0.0, x1);
    r.y = r.y.clamp(0.0, y1);
    r.width = x1 - r.x;
    r.height = y1 - r.y;
}

/// Map text-derived block and cell boxes from the projection frame back to
/// the page frame. A box with item links is the union of those items' rects.
/// A ruled table records no links, so its boxes go through the quarter turn and
/// offset that the block's own items took (`QuarterTurn::fit` over `frames`),
/// which also carries empty cells and the grid's borders; failing a fit, a box
/// is the union of the items whose projected centres it holds. When the fit
/// moves nothing (the projection left those items in place), the boxes stay
/// as they are. `figure` and
/// `rule` boxes come from graphics, already in page coordinates, and are left
/// alone; so is a box nothing maps.
fn remap_to_page_frame(blocks: &mut [LayoutBlock], items: &[TextItem], frames: &[(Rect, Rect)]) {
    for block in blocks.iter_mut() {
        if matches!(block.kind.as_str(), "figure" | "rule") {
            continue;
        }
        let turn = block
            .bbox
            .as_ref()
            .and_then(|b| QuarterTurn::fit(b, frames));
        // the block's items stayed where they were: its unlinked boxes are page boxes already
        let in_place = turn.is_some_and(|t| t.is_identity());
        let remap = |bbox: &mut Option<Rect>, indices: &[usize]| {
            if in_place && indices.is_empty() {
                return;
            }
            remap_opt(bbox, indices, items, frames, turn.as_ref())
        };
        remap(&mut block.bbox, &block.text_item_indices);
        for cell in block.header.iter_mut().flatten() {
            remap(&mut cell.bbox, &cell.text_item_indices);
        }
        for cell in block.rows.iter_mut().flatten().flatten() {
            remap(&mut cell.bbox, &cell.text_item_indices);
        }
    }
}

fn remap_opt(
    bbox: &mut Option<Rect>,
    indices: &[usize],
    items: &[TextItem],
    frames: &[(Rect, Rect)],
    turn: Option<&QuarterTurn>,
) {
    let Some(b) = bbox.as_ref() else {
        return;
    };
    let mut acc: Option<Rect> = None;
    for &i in indices {
        let item = &items[i];
        Rect::extend(
            &mut acc,
            &Rect {
                x: item.x,
                y: item.y,
                width: item.width,
                height: item.height,
            },
        );
    }
    let acc = acc
        .or_else(|| turn.map(|t| t.apply(b)))
        .or_else(|| crate::markdown_layout::frame_page_box(b, frames));
    if acc.is_some() {
        *bbox = acc;
    }
}

/// The rigid map from the projection frame to the page frame for one block: a
/// rotation by a multiple of 90 degrees, then an offset. The projection turns a
/// rotated group of text upright and may move it as a whole, so the items of
/// one block share a single such map.
#[derive(Debug, Clone, Copy, PartialEq)]
struct QuarterTurn {
    /// 0..=3: `(x, y)`, `(-y, x)`, `(-x, -y)`, `(y, -x)`.
    q: u8,
    dx: f32,
    dy: f32,
}

impl QuarterTurn {
    /// Largest disagreement, in points, between a fitted map and the items it was fitted on.
    const MAX_RESIDUAL_PT: f32 = 2.0;

    fn rotate(q: u8, x: f32, y: f32) -> (f32, f32) {
        match q {
            1 => (-y, x),
            2 => (-x, -y),
            3 => (y, -x),
            _ => (x, y),
        }
    }

    /// The map the items whose projected centres lie in `block` took, from their
    /// `(projected, original)` frames. None with fewer than two such items or
    /// when no quarter turn fits them all.
    fn fit(block: &Rect, frames: &[(Rect, Rect)]) -> Option<Self> {
        let centre = |r: &Rect| (r.x + r.width / 2.0, r.y + r.height / 2.0);
        let pairs: Vec<((f32, f32), (f32, f32))> = frames
            .iter()
            .map(|(p, o)| (centre(p), centre(o)))
            .filter(|&((x, y), _)| {
                block.x - 1.0 <= x
                    && x <= block.x + block.width + 1.0
                    && block.y - 1.0 <= y
                    && y <= block.y + block.height + 1.0
            })
            .collect();
        if pairs.len() < 2 {
            return None;
        }
        let median = |mut v: Vec<f32>| {
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        (0..4u8)
            .map(|q| {
                let rotated: Vec<_> = pairs
                    .iter()
                    .map(|&((px, py), o)| (Self::rotate(q, px, py), o))
                    .collect();
                let dx = median(rotated.iter().map(|((x, _), (ox, _))| ox - x).collect());
                let dy = median(rotated.iter().map(|((_, y), (_, oy))| oy - y).collect());
                let residual = rotated
                    .iter()
                    .map(|((x, y), (ox, oy))| (x + dx - ox).abs().max((y + dy - oy).abs()))
                    .fold(0.0f32, f32::max);
                (Self { q, dx, dy }, residual)
            })
            .filter(|&(_, r)| r <= Self::MAX_RESIDUAL_PT)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t)
    }

    /// No turn and an offset under a point: the projection left these items in place.
    fn is_identity(&self) -> bool {
        self.q == 0 && self.dx.abs() < 1.0 && self.dy.abs() < 1.0
    }

    fn apply(&self, r: &Rect) -> Rect {
        let corners = [
            (r.x, r.y),
            (r.x + r.width, r.y),
            (r.x, r.y + r.height),
            (r.x + r.width, r.y + r.height),
        ]
        .map(|(x, y)| Self::rotate(self.q, x, y));
        let x0 = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
        let x1 = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::NEG_INFINITY, f32::max);
        let y0 = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
        let y1 = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::NEG_INFINITY, f32::max);
        Rect {
            x: x0 + self.dx,
            y: y0 + self.dy,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn para(bbox: Rect) -> LayoutBlock {
        LayoutBlock {
            text: Some("t".into()),
            ..LayoutBlock::of("paragraph", Some(bbox))
        }
    }

    fn item(r: Rect) -> TextItem {
        TextItem {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
            ..TextItem::default()
        }
    }

    #[test]
    fn remap_unions_the_rects_of_the_items_read() {
        let items = vec![
            // Body text displaced one page-height (792pt) down by rotation
            // handling; the page-frame rects are the items' own.
            item(rect(50.0, 100.0, 100.0, 10.0)),
            item(rect(50.0, 112.0, 120.0, 10.0)),
            // A rotated sidebar, unrotated in the projection frame.
            item(rect(14.0, 300.0, 12.0, 200.0)),
        ];
        let mut blocks = vec![
            LayoutBlock {
                text_item_indices: vec![0, 1],
                ..para(rect(50.0, 892.0, 120.0, 22.0))
            },
            LayoutBlock {
                text_item_indices: vec![2],
                ..para(rect(20.0, 30.0, 200.0, 12.0))
            },
            LayoutBlock::of("figure", Some(rect(300.0, 300.0, 50.0, 50.0))),
        ];
        remap_to_page_frame(&mut blocks, &items, &[]);
        assert_eq!(blocks[0].bbox, Some(rect(50.0, 100.0, 120.0, 22.0)));
        assert_eq!(blocks[1].bbox, Some(rect(14.0, 300.0, 12.0, 200.0)));
        // Graphics-derived boxes are already in page space.
        assert_eq!(blocks[2].bbox, Some(rect(300.0, 300.0, 50.0, 50.0)));
    }

    /// A table read from text the projection turned upright records no item links. Its
    /// boxes, an empty cell's included, go through the turn its own items took; a second
    /// rotated group elsewhere on the page, moved by a different offset, does not affect it.
    #[test]
    fn remap_turns_an_unlinked_table_back_with_its_own_items() {
        let page_turn = QuarterTurn {
            q: 3,
            dx: 0.0,
            dy: 612.0,
        };
        let other_turn = QuarterTurn {
            q: 3,
            dx: 0.0,
            dy: 1404.0,
        };
        let projected = [
            rect(60.0, 100.0, 23.0, 13.0),
            rect(250.0, 100.0, 32.0, 13.0),
            rect(60.0, 130.0, 31.0, 13.0),
        ];
        let mut frames: Vec<(Rect, Rect)> = projected
            .iter()
            .map(|p| (p.clone(), page_turn.apply(p)))
            .collect();
        let elsewhere = rect(60.0, 400.0, 80.0, 13.0);
        frames.push((elsewhere.clone(), other_turn.apply(&elsewhere)));
        let cell = |text: &str, bbox: Rect| LayoutCell {
            text: text.into(),
            bbox: Some(bbox),
            colspan: None,
            rowspan: None,
            text_item_indices: Vec::new(),
        };
        let grid = rect(50.0, 92.0, 300.0, 60.0);
        let empty = rect(240.0, 122.0, 110.0, 30.0);
        let mut blocks = vec![LayoutBlock {
            rows: Some(vec![
                vec![
                    cell("Item", projected[0].clone()),
                    cell("Count", projected[1].clone()),
                ],
                vec![cell("Alpha", projected[2].clone()), cell("", empty.clone())],
            ]),
            ..LayoutBlock::of("table", Some(grid.clone()))
        }];
        remap_to_page_frame(&mut blocks, &[], &frames);
        let close = |a: Option<Rect>, b: Rect| {
            let a = a.unwrap();
            assert!(
                (a.x - b.x).abs() < 0.01
                    && (a.y - b.y).abs() < 0.01
                    && (a.width - b.width).abs() < 0.01
                    && (a.height - b.height).abs() < 0.01,
                "{a:?} != {b:?}"
            );
        };
        close(blocks[0].bbox.clone(), page_turn.apply(&grid));
        let rows = blocks[0].rows.as_ref().unwrap();
        close(rows[0][0].bbox.clone(), frames[0].1.clone());
        close(rows[1][1].bbox.clone(), page_turn.apply(&empty));
    }

    #[test]
    fn clip_to_page_clips_offpage_cells() {
        let cell = |text: &str, bbox: Rect| LayoutCell {
            text: text.into(),
            bbox: Some(bbox),
            colspan: None,
            rowspan: None,
            text_item_indices: Vec::new(),
        };
        // A ruled column whose right boundary came from a path drawn far past
        // the 595pt page edge.
        let mut blocks = vec![
            LayoutBlock {
                header: Some(vec![cell("h", rect(-20.0, -5.0, 200.0, 20.0))]),
                rows: Some(vec![vec![
                    cell("a", rect(160.0, 650.0, 274.0, 14.0)),
                    cell("", rect(434.0, 650.0, 5088.0, 14.0)),
                ]]),
                ..LayoutBlock::of("table", Some(rect(160.0, 650.0, 5362.0, 14.0)))
            },
            para(rect(-10.0, 10.0, 100.0, 10.0)),
        ];
        clip_to_page(&mut blocks, 595.0, 842.0);
        assert_eq!(blocks[0].bbox, Some(rect(160.0, 650.0, 435.0, 14.0)));
        let header = &blocks[0].header.as_ref().unwrap()[0];
        assert_eq!(header.bbox, Some(rect(0.0, 0.0, 180.0, 15.0)));
        let row = &blocks[0].rows.as_ref().unwrap()[0];
        assert_eq!(row[0].bbox, Some(rect(160.0, 650.0, 274.0, 14.0)));
        assert_eq!(row[1].bbox, Some(rect(434.0, 650.0, 161.0, 14.0)));
        // Every block is clipped, not only tables.
        assert_eq!(blocks[1].bbox, Some(rect(0.0, 10.0, 90.0, 10.0)));
    }

    #[test]
    fn clip_to_page_leaves_non_finite_geometry_alone() {
        let nan = rect(f32::NAN, 10.0, 50.0, 10.0);
        let mut blocks = vec![LayoutBlock::of("table", Some(nan))];
        clip_to_page(&mut blocks, 595.0, 842.0);
        assert!(blocks[0].bbox.as_ref().unwrap().x.is_nan());
        let inf = rect(f32::NEG_INFINITY, 10.0, f32::INFINITY, 10.0);
        let mut blocks = vec![LayoutBlock::of("table", Some(inf.clone()))];
        clip_to_page(&mut blocks, 595.0, 842.0);
        assert_eq!(blocks[0].bbox, Some(inf));
        let mut blocks = vec![LayoutBlock::of("table", Some(rect(0.0, 0.0, 900.0, 10.0)))];
        clip_to_page(&mut blocks, f32::NAN, 842.0);
        assert_eq!(blocks[0].bbox, Some(rect(0.0, 0.0, 900.0, 10.0)));
    }

    #[test]
    fn remap_leaves_boxes_with_no_items_untouched() {
        let items = vec![item(rect(0.0, 100.0, 10.0, 10.0))];
        let mut blocks = vec![para(rect(200.0, 200.0, 50.0, 10.0))];
        remap_to_page_frame(&mut blocks, &items, &[]);
        assert_eq!(blocks[0].bbox, Some(rect(200.0, 200.0, 50.0, 10.0)));
    }

    #[test]
    fn block_items_are_sorted_and_deduplicated() {
        let pb = PositionedBlock::sourced(
            Block::Paragraph {
                text: "x".into(),
                bold: false,
                italic: false,
            },
            None,
            vec![5, 2, 5, 9, 2],
        );
        assert_eq!(LayoutBlock::from(&pb).text_item_indices, vec![2, 5, 9]);
    }

    #[test]
    fn table_block_items_are_the_union_of_its_cells() {
        let cell = |items: Vec<usize>| Cell {
            text_item_indices: items,
            ..Cell::from("x")
        };
        // The block's own list is ignored: only the cells say what was read.
        let pb = PositionedBlock::sourced(
            Block::Table {
                header: Some(vec![cell(vec![3])]),
                rows: vec![vec![cell(vec![1]), cell(vec![2, 1])]],
            },
            None,
            vec![9],
        );
        assert_eq!(LayoutBlock::from(&pb).text_item_indices, vec![1, 2, 3]);
    }

    #[test]
    fn cell_items_keep_reading_order() {
        let cell = Cell {
            text_item_indices: vec![9, 3, 9, 7],
            ..Cell::from("a b")
        };
        assert_eq!(LayoutCell::from(&cell).text_item_indices, vec![9, 3, 7]);
        let span = SpanCell {
            text_item_indices: vec![4, 4, 1],
            ..SpanCell::spanning("wide", 2, 1)
        };
        assert_eq!(LayoutCell::from(&span).text_item_indices, vec![4, 1]);
    }

    #[test]
    fn out_of_range_items_are_dropped_at_the_boundary() {
        let page = ParsedPage {
            page_number: 1,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text: String::new(),
            markdown: String::new(),
            text_items: vec![crate::types::TextItem::default(); 2],
            projected_lines: vec![],
            regions: crate::types::Region::default(),
            graphics: vec![],
            vector_graphics: None,
            figures: vec![],
            projected_item_frames: vec![],
            struct_nodes: vec![],
            image_refs: vec![],
            complexity: None,
            annotations: None,
            form_fields: None,
            structure_tree: None,
            blocks: None,
            ocr_deskew: None,
            auto_upright_turns: 0,
            model_tables: Vec::new(),
            model_classes: Vec::new(),
            model_blocks: Vec::new(),
        };
        let para = PositionedBlock::sourced(
            Block::Paragraph {
                text: "p".into(),
                bold: false,
                italic: false,
            },
            None,
            vec![0, 1, 2, 7],
        );
        let cell = Cell {
            text_item_indices: vec![1, 2],
            ..Cell::from("c")
        };
        let table = PositionedBlock::new(
            Block::Table {
                header: None,
                rows: vec![vec![cell]],
            },
            None,
        );
        let out = blocks_for_page(&page, &[para, table]);
        assert_eq!(out[0].text_item_indices, vec![0, 1]);
        assert_eq!(out[1].text_item_indices, vec![1]);
        assert_eq!(
            out[1].rows.as_ref().unwrap()[0][0].text_item_indices,
            vec![1]
        );
    }

    /// A page with `items` (text, box) and the layout model's `blocks` (class, box, text).
    fn model_page(items: &[(&str, Rect)], blocks: &[(&str, Rect, &str)]) -> ParsedPage {
        let class = |name: &str| {
            crate::table_model::BLOCK_CLASSES
                .iter()
                .position(|c| *c == name)
                .unwrap()
        };
        ParsedPage {
            page_number: 1,
            page_label: None,
            page_width: 612.0,
            page_height: 792.0,
            content_bounds: None,
            text: String::new(),
            markdown: String::new(),
            text_items: items
                .iter()
                .map(|(t, r)| TextItem {
                    text: t.to_string(),
                    ..item(r.clone())
                })
                .collect(),
            projected_lines: vec![],
            regions: crate::types::Region::default(),
            graphics: vec![],
            vector_graphics: None,
            figures: vec![],
            projected_item_frames: vec![],
            struct_nodes: vec![],
            image_refs: vec![],
            complexity: None,
            annotations: None,
            form_fields: None,
            structure_tree: None,
            blocks: None,
            ocr_deskew: None,
            auto_upright_turns: 0,
            model_tables: Vec::new(),
            model_classes: Vec::new(),
            model_blocks: blocks
                .iter()
                .map(|(c, r, t)| crate::table_model::ModelBlock {
                    bbox: r.clone(),
                    class: class(c),
                    text: t.to_string(),
                    prec: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn standalone_caption_keeps_its_items_and_model_box() {
        let bbox = rect(40.0, 40.0, 120.0, 14.0);
        let page = model_page(
            &[("Résultats", rect(42.0, 42.0, 80.0, 10.0))],
            &[("Caption", bbox.clone(), "raw")],
        );
        let out = crate::stages::layout_blocks(&page, &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, "caption");
        assert_eq!(out[0].text.as_deref(), Some("Résultats"));
        assert_eq!(out[0].bbox, Some(bbox.clone()));
        assert_eq!(out[0].text_item_indices, vec![0]);
        let json = serde_json::to_value(&out[0]).unwrap();
        assert!(json.get("target").is_none() && json.get("caption").is_none());

        // Text inside a retained table stays with that table.
        let table = LayoutBlock {
            text_item_indices: vec![0],
            ..LayoutBlock::of("table", Some(bbox))
        };
        let out = with_model_blocks(&page, vec![table]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, "table");
        assert_eq!(out[0].text_item_indices, vec![0]);
    }

    #[test]
    fn captions_choose_only_aligned_nearby_targets() {
        let at = |kind, x, y| LayoutBlock::of(kind, Some(rect(x, y, 100.0, 10.0)));
        let mut blocks = vec![
            at("caption", 10.0, 20.0),
            at("caption", 120.0, 35.0),
            at("table", 120.0, 50.0),
            at("table", 10.0, 50.0),
            at("caption", 10.0, 35.0),
            LayoutBlock::of("caption", None),
            LayoutBlock::of("figure", None),
            at("caption", 10.0, 200.0),
            at("grid_fallback", 10.0, 215.0),
        ];
        link_captions(&mut blocks);
        assert_eq!(blocks[2].caption, Some(1));
        assert_eq!(blocks[1].target, Some(2));
        assert_eq!(blocks[3].caption, Some(4));
        assert_eq!(blocks[4].target, Some(3));
        for i in [0, 5, 6, 7, 8] {
            assert!(blocks[i].target.is_none() && blocks[i].caption.is_none());
        }
    }

    #[test]
    fn caption_may_overlap_its_target_but_not_sit_inside_it() {
        // (caption y, linked): past the figure's bottom edge (100), across it, wholly inside
        for (y, linked) in [(99.96, true), (80.0, true), (60.0, false)] {
            let mut blocks = [
                LayoutBlock::of("figure", Some(rect(0.0, 0.0, 200.0, 100.0))),
                LayoutBlock::of("caption", Some(rect(0.0, y, 200.0, 30.0))),
            ];
            link_captions(&mut blocks);
            assert_eq!(blocks[1].target, linked.then_some(0), "caption at {y}");
        }

        // an axis label straddling the edge does not take the figure from its caption
        let mut blocks = [
            LayoutBlock::of("figure", Some(rect(0.0, 0.0, 200.0, 100.0))),
            LayoutBlock::of("caption", Some(rect(80.0, 89.0, 40.0, 15.0))),
            LayoutBlock::of("caption", Some(rect(0.0, 106.0, 200.0, 10.0))),
        ];
        link_captions(&mut blocks);
        assert_eq!(blocks[0].caption, Some(2));
        assert_eq!(blocks[1].target, None);
    }

    #[test]
    fn explicit_prefix_resolves_ambiguous_geometry() {
        for (text, expected) in [("Results", None), ("Fig. 1", Some(0)), ("TABLE 1", Some(2))] {
            let mut blocks = [
                LayoutBlock::of("figure", Some(rect(0.0, 0.0, 100.0, 50.0))),
                LayoutBlock::of("caption", Some(rect(0.0, 55.0, 100.0, 10.0))),
                LayoutBlock::of("merged_table", Some(rect(0.0, 70.0, 100.0, 50.0))),
            ];
            blocks[1].text = Some(text.into());
            link_captions(&mut blocks);
            assert_eq!(blocks[1].target, expected);
        }
    }

    #[test]
    fn item_lines_join_touching_items_and_read_rtl_lines_right_to_left() {
        let it = |t: &str, x: f32, w: f32| TextItem {
            text: t.to_string(),
            ..item(rect(x, 100.0, w, 10.0))
        };
        // a word split across two items (a style change mid-word), then a spaced word
        let items = vec![
            it("Impor", 50.0, 30.0),
            it("tant", 80.0, 22.0),
            it("note", 110.0, 24.0),
        ];
        assert_eq!(item_lines(&items, &[2, 0, 1]), vec!["Important note"]);
        // a space PDFium kept at the end of an item is a word break even with no gap
        let items = vec![it("big ", 50.0, 24.0), it("cat", 74.0, 20.0)];
        assert_eq!(item_lines(&items, &[0, 1]), vec!["big cat"]);
        // right to left: the rightmost item reads first
        let items = vec![it("עולם", 50.0, 30.0), it("שלום", 90.0, 30.0)];
        assert_eq!(item_lines(&items, &[0, 1]), vec!["שלום עולם"]);
    }

    #[test]
    fn model_blocks_keep_text_the_model_leaves_unclaimed() {
        // An address the model calls a Table (no table on the page), a heading it reads as Text,
        // and a two-line paragraph whose second line lies outside every model block (#787).
        let page = model_page(
            &[
                ("Jane Doe", rect(50.0, 100.0, 60.0, 10.0)),
                ("34 Placeholder Street", rect(50.0, 112.0, 120.0, 10.0)),
                ("INVOICE No. 2024-0815", rect(50.0, 200.0, 150.0, 14.0)),
                ("We thank you for", rect(50.0, 300.0, 100.0, 10.0)),
                ("your order.", rect(50.0, 312.0, 60.0, 10.0)),
            ],
            &[
                (
                    "Table",
                    rect(48.0, 98.0, 125.0, 26.0),
                    "Jane Doe 34 Placeholder Street",
                ),
                (
                    "Heading",
                    rect(48.0, 198.0, 155.0, 18.0),
                    "INVOICE No. 2024-0815",
                ),
                // the unit text has a raw ligature code where the item has "fl"
                (
                    "Text",
                    rect(48.0, 298.0, 105.0, 12.0),
                    "We thank you \u{1f}or",
                ),
                // a stray block with no item behind it
                ("Title", rect(300.0, 50.0, 9.0, 12.0), "L"),
            ],
        );
        let heuristic = vec![
            LayoutBlock {
                text: Some("Jane Doe 34 Placeholder Street".into()),
                text_item_indices: vec![0, 1],
                ..LayoutBlock::of("paragraph", Some(rect(50.0, 100.0, 120.0, 22.0)))
            },
            LayoutBlock {
                text: Some("INVOICE No. 2024-0815".into()),
                level: Some(1),
                text_item_indices: vec![2],
                ..LayoutBlock::of("heading", Some(rect(50.0, 200.0, 150.0, 14.0)))
            },
            LayoutBlock {
                text: Some("We thank you for your order.".into()),
                text_item_indices: vec![3, 4],
                ..LayoutBlock::of("paragraph", Some(rect(50.0, 300.0, 100.0, 22.0)))
            },
        ];
        let out = with_model_blocks(&page, heuristic);
        let mut linked: Vec<usize> = out
            .iter()
            .flat_map(|b| b.text_item_indices.iter().copied())
            .collect();
        linked.sort_unstable();
        assert_eq!(linked, vec![0, 1, 2, 3, 4], "every item is in one block");

        let texts: Vec<(&str, &str)> = out
            .iter()
            .map(|b| (b.kind.as_str(), b.text.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            texts,
            vec![
                // the Table-labelled address keeps its heuristic block, whole
                ("paragraph", "Jane Doe 34 Placeholder Street"),
                ("heading", "INVOICE No. 2024-0815"),
                // its text is the item's, not the model's unit text
                ("paragraph", "We thank you for"),
                // the line the model block missed: its part of the heuristic paragraph
                ("paragraph", "your order."),
            ]
        );
        assert_eq!(out[3].text_item_indices, vec![4]);
        // a model block's box grows to cover the items it reads (the heading item is wider)
        let h = out[1].bbox.as_ref().unwrap();
        assert!(h.x <= 48.0 && h.x + h.width >= 203.0);
        let b = out[3].bbox.as_ref().unwrap();
        assert_eq!((b.y, b.height), (312.0, 10.0));
    }
}
