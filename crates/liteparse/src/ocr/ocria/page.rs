//! Page-level steps around the models (`server.py`): line crops, column-gutter splitting,
//! orientation, reading-order quads, and the reading filters.

use super::Quad;
use super::det::separator_between;
use super::img::{Img, otsu, perspective_transform, warp_perspective_cubic};

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// Perspective-crop a (possibly rotated) quad, as PaddleOCR does (`lpocr_rec._crop`).
pub fn crop(img: &Img, q: &Quad) -> Img {
    let w = (dist(q[0], q[1]).max(dist(q[2], q[3])) as usize).max(2);
    let h = (dist(q[0], q[3]).max(dist(q[1], q[2])) as usize).max(2);
    let dst = [
        [0.0, 0.0],
        [w as f32, 0.0],
        [w as f32, h as f32],
        [0.0, h as f32],
    ];
    let m = perspective_transform(q, &dst);
    let c = warp_perspective_cubic(img, &m, w, h);
    if h as f64 / w as f64 >= 1.5 {
        // vertical box: turn it horizontal
        c.rot90(1)
    } else {
        c
    }
}

fn extent(q: &Quad) -> (f64, f64, f64, f64) {
    let xs = q.iter().map(|p| p[0] as f64);
    let ys = q.iter().map(|p| p[1] as f64);
    (
        xs.clone().fold(f64::INFINITY, f64::min),
        ys.clone().fold(f64::INFINITY, f64::min),
        xs.fold(f64::NEG_INFINITY, f64::max),
        ys.fold(f64::NEG_INFINITY, f64::max),
    )
}

/// Boxes that are clearly horizontal text lines (at least 3x wider than tall, >= 30 px).
/// A quad's axis-aligned bounds: (x0, y0, x1, y1).
pub fn bounds(q: &Quad) -> (f32, f32, f32, f32) {
    let (mut x0, mut y0, mut x1, mut y1) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for p in q {
        x0 = x0.min(p[0]);
        y0 = y0.min(p[1]);
        x1 = x1.max(p[0]);
        y1 = y1.max(p[1]);
    }
    (x0, y0, x1, y1)
}

/// Boxes at least `ratio` times the median box height: headlines and mastheads among body lines.
pub fn large_lines(boxes: &[Quad], ratio: f32) -> Vec<Quad> {
    let h = |q: &Quad| {
        let (_, y0, _, y1) = bounds(q);
        y1 - y0
    };
    let mut hs: Vec<f32> = boxes.iter().map(h).collect();
    if hs.is_empty() {
        return Vec::new();
    }
    hs.sort_by(f32::total_cmp);
    let med = hs[hs.len() / 2];
    boxes
        .iter()
        .filter(|q| h(q) >= ratio * med)
        .copied()
        .collect()
}

pub fn long_lines(boxes: &[Quad]) -> usize {
    boxes
        .iter()
        .filter(|q| {
            let (x0, y0, x1, y1) = extent(q);
            let (dx, dy) = (x1 - x0, y1 - y0);
            dx >= 30.0 && dx >= 3.0 * dy
        })
        .count()
}

/// Detector boxes of a page scanned on its side: many boxes, almost none horizontal lines.
pub fn looks_sideways(boxes: &[Quad]) -> bool {
    boxes.len() >= 15 && (long_lines(boxes) as f64) < 0.25 * boxes.len() as f64
}

/// Most boxes standing upright (taller than 1.5x their width): the lines of a page turned a
/// quarter, as the detector finds them; a sparse page (a plot's axis labels, a short form) has
/// too few boxes for [`looks_sideways`].
pub fn mostly_tall(boxes: &[Quad]) -> bool {
    let tall = boxes
        .iter()
        .filter(|q| {
            let (xs, ys) = (q.iter().map(|p| p[0]), q.iter().map(|p| p[1]));
            let w = xs.clone().fold(f32::NEG_INFINITY, f32::max) - xs.fold(f32::INFINITY, f32::min);
            let h = ys.clone().fold(f32::NEG_INFINITY, f32::max) - ys.fold(f32::INFINITY, f32::min);
            h > 1.5 * w
        })
        .count();
    boxes.len() >= 4 && tall * 10 >= boxes.len() * 4
}

/// A box quad (screen order in the image it was read in) as a quad in the original image
/// whose corners run in reading order: upside-down pages swap corners; pages read after a
/// quarter turn map back with x = w0 - 1 - y', y = x'.
pub fn reading_frame(q: &Quad, flip: bool, sideways: bool, w0: usize) -> Quad {
    let mut p = *q;
    if flip {
        p = [p[2], p[3], p[0], p[1]];
    }
    if sideways {
        for pt in p.iter_mut() {
            *pt = [(w0 as f64 - 1.0 - pt[1] as f64) as f32, pt[0]];
        }
    }
    p
}

/// Starts of `size`-long tiles covering `0..n`, evenly spread so neighbours overlap by at
/// least `overlap` (one tile when `n` fits).
pub fn tile_starts(n: usize, size: usize, overlap: usize) -> Vec<usize> {
    if n <= size || size <= overlap {
        return vec![0];
    }
    let k = (n - overlap).div_ceil(size - overlap);
    let step = (n - size) as f64 / (k - 1) as f64;
    (0..k).map(|i| (i as f64 * step).round() as usize).collect()
}

/// The core of tile `i` along one axis: its span minus half of each overlap it shares with a
/// neighbour. Cores of consecutive tiles meet, so they partition `0..n`.
pub fn tile_core(starts: &[usize], i: usize, n: usize, size: usize) -> (f32, f32) {
    let end = |j: usize| (starts[j] + size).min(n) as f32;
    let lo = if i == 0 {
        0.0
    } else {
        (starts[i] as f32 + end(i - 1)) / 2.0
    };
    let hi = if i + 1 == starts.len() {
        n as f32
    } else {
        (starts[i + 1] as f32 + end(i)) / 2.0
    };
    (lo, hi)
}

/// Share of a line's character trigrams found in another reading of the same place for the two
/// to count as one line read twice.
const DUP_TRIGRAM_SHARE: f32 = 0.6;

/// Character trigrams of `t`'s letters and digits, lowercased.
fn trigrams(t: &str) -> std::collections::HashMap<[char; 3], u32> {
    let cs: Vec<char> = t
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let mut m = std::collections::HashMap::new();
    for w in cs.windows(3) {
        *m.entry([w[0], w[1], w[2]]).or_insert(0) += 1;
    }
    m
}

/// Tile results with one copy per line. A line cut by a tile edge comes back twice: whole or
/// longer from one tile, a fragment from its neighbour, or a fragment from each.
/// - Two readings on the same text line that overlap side by side, at least one of them cut, are
///   stitched into one (see [`stitch`]).
/// - Otherwise, readings whose boxes overlap and that share most of their trigrams are one line
///   read twice: the first kept wins (uncut copies first, then longer readings).
pub fn dedup_tiled(mut rs: Vec<(crate::ocr::OcrResult, bool)>) -> Vec<crate::ocr::OcrResult> {
    use crate::ocr::OcrResult;
    rs.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then(b.0.text.chars().count().cmp(&a.0.text.chars().count()))
    });
    let mut keep: Vec<(OcrResult, bool, std::collections::HashMap<[char; 3], u32>)> = Vec::new();
    'next: for (r, cut) in rs {
        for slot in keep.iter_mut() {
            let k = &slot.0;
            if (cut || slot.1) && same_line(&r, k) && side_by_side(&r, k) && agree_in_overlap(&r, k)
            {
                let merged = stitch(&slot.0, &r);
                let g = trigrams(&merged.text);
                *slot = (merged, false, g);
                continue 'next;
            }
        }
        let g = trigrams(&r.text);
        let n: u32 = g.values().sum();
        let dup = n > 0
            && keep.iter().any(|(k, _, gk)| {
                overlaps(&r, k) && {
                    let shared: u32 = g
                        .iter()
                        .map(|(t, c)| (*c).min(*gk.get(t).unwrap_or(&0)))
                        .sum();
                    shared as f32 >= DUP_TRIGRAM_SHARE * n as f32
                }
            });
        if !dup {
            keep.push((r, cut, g));
        }
    }
    keep.into_iter().map(|(r, _, _)| r).collect()
}

fn overlaps(a: &crate::ocr::OcrResult, b: &crate::ocr::OcrResult) -> bool {
    a.bbox[0] < b.bbox[2] && b.bbox[0] < a.bbox[2] && a.bbox[1] < b.bbox[3] && b.bbox[1] < a.bbox[3]
}

/// Most of the shorter box's height is shared: the two lie on one text line.
fn same_line(a: &crate::ocr::OcrResult, b: &crate::ocr::OcrResult) -> bool {
    let v = a.bbox[3].min(b.bbox[3]) - a.bbox[1].max(b.bbox[1]);
    v > 0.5 * (a.bbox[3] - a.bbox[1]).min(b.bbox[3] - b.bbox[1])
}

/// The two overlap horizontally, and neither spans the other: two pieces of one line, one
/// reaching further left and the other further right.
fn side_by_side(a: &crate::ocr::OcrResult, b: &crate::ocr::OcrResult) -> bool {
    const TOL: f32 = 4.0;
    let overlap = a.bbox[0] < b.bbox[2] && b.bbox[0] < a.bbox[2];
    let a_spans_b = a.bbox[0] <= b.bbox[0] + TOL && a.bbox[2] >= b.bbox[2] - TOL;
    let b_spans_a = b.bbox[0] <= a.bbox[0] + TOL && b.bbox[2] >= a.bbox[2] - TOL;
    overlap && !a_spans_b && !b_spans_a
}

/// The two pieces read the same text where they overlap: the left piece's tail past the right
/// piece's start and the right piece's head before the left piece's end (cut in proportion to
/// their boxes) share at least half their trigrams. Two different lines on one baseline (a label
/// and the next column's text) don't.
fn agree_in_overlap(a: &crate::ocr::OcrResult, b: &crate::ocr::OcrResult) -> bool {
    let (l, r) = if a.bbox[0] <= b.bbox[0] {
        (a, b)
    } else {
        (b, a)
    };
    let lw = (l.bbox[2] - l.bbox[0]).max(1.0);
    let rw = (r.bbox[2] - r.bbox[0]).max(1.0);
    let tail = cut_text(&l.text, (r.bbox[0] - l.bbox[0]) / lw, false);
    let head = cut_text(&r.text, (l.bbox[2] - r.bbox[0]) / rw, true);
    let (gt, gh) = (trigrams(&tail), trigrams(&head));
    let n = gt.values().sum::<u32>().min(gh.values().sum::<u32>());
    if n == 0 {
        // overlap too narrow to hold a trigram: nothing shows they are one line
        return false;
    }
    let shared: u32 = gt
        .iter()
        .map(|(t, c)| (*c).min(*gh.get(t).unwrap_or(&0)))
        .sum();
    shared * 2 >= n
}

/// One line from two overlapping pieces: the left piece up to the seam (the middle of their
/// overlap), the right piece from it. With word boxes on both, the cut follows the words' own
/// positions; otherwise each piece's text is cut in proportion to its box, at a space.
pub fn stitch(a: &crate::ocr::OcrResult, b: &crate::ocr::OcrResult) -> crate::ocr::OcrResult {
    let (l, r) = if a.bbox[0] <= b.bbox[0] {
        (a, b)
    } else {
        (b, a)
    };
    let seam = (r.bbox[0] + l.bbox[2]) / 2.0;
    let centre = |w: &crate::ocr::OcrWord| (w.bbox[0] + w.bbox[2]) / 2.0;
    let (text, words) = if !l.words.is_empty() && !r.words.is_empty() {
        let words: Vec<crate::ocr::OcrWord> = l
            .words
            .iter()
            .filter(|w| centre(w) < seam)
            .chain(r.words.iter().filter(|w| centre(w) >= seam))
            .cloned()
            .collect();
        (
            words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            words,
        )
    } else {
        let left = cut_text(
            &l.text,
            (seam - l.bbox[0]) / (l.bbox[2] - l.bbox[0]).max(1.0),
            true,
        );
        let right = cut_text(
            &r.text,
            (seam - r.bbox[0]) / (r.bbox[2] - r.bbox[0]).max(1.0),
            false,
        );
        (
            format!("{} {}", left.trim_end(), right.trim_start())
                .trim()
                .to_string(),
            Vec::new(),
        )
    };
    let bbox = [
        l.bbox[0].min(r.bbox[0]),
        l.bbox[1].min(r.bbox[1]),
        l.bbox[2].max(r.bbox[2]),
        l.bbox[3].max(r.bbox[3]),
    ];
    let (nl, nr) = (
        l.text.chars().count().max(1) as f32,
        r.text.chars().count().max(1) as f32,
    );
    crate::ocr::OcrResult {
        text,
        bbox,
        confidence: (l.confidence * nl + r.confidence * nr) / (nl + nr),
        polygon: Some([
            [bbox[0], bbox[1]],
            [bbox[2], bbox[1]],
            [bbox[2], bbox[3]],
            [bbox[0], bbox[3]],
        ]),
        words,
        rotation: None,
        faint: false,
    }
}

/// The part of `text` before (`head`) or from (`!head`) the share `at` of its length, moved to
/// the nearest space so no word is split.
fn cut_text(text: &str, at: f32, head: bool) -> String {
    let cs: Vec<char> = text.chars().collect();
    let k = ((at.clamp(0.0, 1.0) * cs.len() as f32).round() as usize).min(cs.len());
    let space = (0..=cs.len())
        .filter(|&i| i == 0 || i == cs.len() || cs[i - 1] == ' ')
        .min_by_key(|&i| i.abs_diff(k))
        .unwrap_or(k);
    if head {
        cs[..space].iter().collect()
    } else {
        cs[space..].iter().collect()
    }
}

/// Move a result read in a tile to the page: box, polygon and word boxes shift by (dx, dy).
pub fn shift_result(r: &mut crate::ocr::OcrResult, dx: f32, dy: f32) {
    let shift = |b: &mut [f32; 4]| {
        b[0] += dx;
        b[1] += dy;
        b[2] += dx;
        b[3] += dy;
    };
    shift(&mut r.bbox);
    if let Some(poly) = r.polygon.as_mut() {
        for p in poly.iter_mut() {
            p[0] += dx;
            p[1] += dy;
        }
    }
    for w in r.words.iter_mut() {
        shift(&mut w.bbox);
    }
}

/// Minimum blank-run width, in line heights, for a column gutter.
const GUTTER_MIN: f64 = 0.4;

/// Cut near-horizontal boxes at blank vertical runs that line up with other boxes' edges and
/// stay clear in the neighbouring lines (`server.split_gutters`).
pub fn split_gutters(img: &Img, boxes: &[Quad]) -> Vec<Quad> {
    if boxes.len() < 3 {
        return boxes.to_vec();
    }
    let gray = img.mean_gray();
    let (gw, gh) = (gray.w as i64, gray.h as i64);
    let px = |x: i64, y: i64| gray.data[(y * gw + x) as usize];
    let ext: Vec<(f64, f64, f64, f64)> = boxes.iter().map(extent).collect();
    let mut out = Vec::with_capacity(boxes.len());
    for (i, q) in boxes.iter().enumerate() {
        let (x0, y0, x1, y1) = ext[i];
        let h = y1 - y0;
        let tilt = (q[1][1] as f64 - q[0][1] as f64).abs();
        if h < 6.0 || x1 - x0 < 4.0 * h || tilt > 0.25 * h {
            out.push(*q);
            continue;
        }
        let ya = ((y0 + 0.15 * h) as i64).max(0).min(gh);
        let yb = ((y1 - 0.15 * h).ceil() as i64).clamp(0, gh);
        let xa = (x0 as i64).max(0);
        let xb = (x1.ceil() as i64).min(gw);
        if yb <= ya || xb <= xa {
            out.push(*q);
            continue;
        }
        let (mut lo, mut hi) = (255u8, 0u8);
        for y in ya..yb {
            for x in xa..xb {
                let v = px(x, y);
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if (hi as i32) - (lo as i32) < 60 {
            out.push(*q);
            continue;
        }
        let thr = otsu(
            (ya..yb)
                .flat_map(|y| (xa..xb).map(move |x| (x, y)))
                .map(|(x, y)| px(x, y)),
        );
        // A printed column rule (a thin solid stroke that carries on above and below the line, through the
        // space between lines) belongs to the gutter, not the text: glyph stems stop at the line.
        let rule = rule_columns(&px, (xa, xb), (y0, y1), (gw, gh), thr);
        // ink columns (relative to xa)
        let idx: Vec<i64> = (xa..xb)
            .filter(|&x| !rule.contains(&x) && (ya..yb).any(|y| px(x, y) < thr))
            .map(|x| x - xa)
            .collect();
        if idx.len() < 2 {
            out.push(*q);
            continue;
        }
        let (cy, tol) = ((y0 + y1) / 2.0, 0.6 * h);
        let mut cuts: Vec<(f64, f64)> = Vec::new();
        for g in 0..idx.len() - 1 {
            if ((idx[g + 1] - idx[g]) as f64) <= GUTTER_MIN * h {
                continue;
            }
            // blank columns [a, b)
            let (a, b) = ((xa + idx[g] + 1) as f64, (xa + idx[g + 1]) as f64);
            let near = ext.iter().enumerate().filter(|&(j, e)| {
                j != i
                    && ((e.1 + e.3) / 2.0 - cy).abs() < 25.0 * h
                    && 0.5 * h < e.3 - e.1
                    && e.3 - e.1 < 2.0 * h
            });
            let (mut left, mut right) = (0, 0);
            for (_, e) in near {
                left += ((e.0 - b).abs() < tol) as usize;
                right += ((e.2 - a).abs() < tol) as usize;
            }
            // both sides need a column of edges; a hanging-indent marker has only one
            if left < 1 || right < 1 || left + right < 3 || a - x0 < 3.0 * h {
                continue;
            }
            // a comma or full stop inside a number lies below the rows tested for ink
            let side = |x0: f64, x1: f64| {
                [[x0, y0], [x1, y0], [x1, y1], [x0, y1]].map(|p| p.map(|v| v as f32))
            };
            if separator_between(&gray, &side(x0, a), &side(b, x1)) {
                continue;
            }
            // the gutter stays clear in the neighbouring lines, judged per line
            let m = (((b - a) * 0.25) as i64).max(1) as f64;
            let (sa, sb) = ((a + m) as i64, (b - m) as i64);
            if sb <= sa {
                continue;
            }
            let (mut ok, mut bad) = (0, 0);
            for (j, e) in ext.iter().enumerate() {
                if j == i
                    || ((e.1 + e.3) / 2.0 - cy).abs() > 4.0 * h
                    || !(0.5 * h < e.3 - e.1 && e.3 - e.1 < 2.0 * h)
                {
                    continue;
                }
                if e.2 <= sa as f64 || e.0 >= sb as f64 {
                    ok += 1;
                    continue;
                }
                let eh = e.3 - e.1;
                let (ra, rb) = (
                    ((e.1 + 0.15 * eh) as i64).clamp(0, gh),
                    ((e.3 - 0.15 * eh).ceil() as i64).clamp(0, gh),
                );
                let (ca, cb) = (sa.clamp(0, gw), sb.clamp(0, gw));
                let inked =
                    (ra..rb).any(|y| (ca..cb).any(|x| !rule.contains(&x) && px(x, y) < thr));
                if inked {
                    bad += 1;
                } else {
                    ok += 1;
                }
            }
            if !(ok >= 2 && (bad == 0 || (bad == 1 && ok >= 3))) {
                continue;
            }
            cuts.push((a, b));
        }
        if cuts.is_empty() {
            out.push(*q);
            continue;
        }
        let pad = 0.15 * h;
        let mut edges = vec![x0];
        for &(a, b) in &cuts {
            edges.push(a + pad);
            edges.push(b - pad);
        }
        edges.push(x1);
        for pair in edges.chunks(2) {
            let (s, e) = (pair[0], pair[1]);
            if e - s > 0.5 * h {
                let (s, e, ya, yb) = (s as f32, e as f32, y0 as f32, y1 as f32);
                out.push([[s, ya], [e, ya], [e, yb], [s, yb]]);
            }
        }
    }
    out
}

/// Columns of a printed vertical rule crossing the line box `y0..y1`: runs at most ~0.15 line heights wide
/// that are inked down the whole line and through bands of 0.35 line heights above and below it, with blank
/// columns on both sides, widened by their anti-aliased edges.
fn rule_columns(
    px: &impl Fn(i64, i64) -> u8,
    (xa, xb): (i64, i64),
    (y0, y1): (f64, f64),
    (gw, gh): (i64, i64),
    thr: u8,
) -> std::collections::HashSet<i64> {
    let h = y1 - y0;
    let band = (0.35 * h).ceil() as i64;
    let (top, bot) = (y0 as i64, y1.ceil() as i64);
    let inked_share = |x: i64, ya: i64, yb: i64| -> f64 {
        let (ya, yb) = (ya.clamp(0, gh), yb.clamp(0, gh));
        if yb <= ya || x < 0 || x >= gw {
            return 0.0;
        }
        (ya..yb).filter(|&y| px(x, y) < thr).count() as f64 / (yb - ya) as f64
    };
    let solid: Vec<bool> = (xa..xb)
        .map(|x| {
            inked_share(x, top, bot) >= 0.9
                && inked_share(x, top - band, top) >= 0.8
                && inked_share(x, bot, bot + band) >= 0.8
        })
        .collect();
    let max_w = ((0.15 * h).ceil() as i64).max(3);
    let mut out = std::collections::HashSet::new();
    let mut i = 0usize;
    while i < solid.len() {
        if !solid[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < solid.len() && solid[i] {
            i += 1;
        }
        // a stroke between blank columns (a light ground): on a dark panel every gap between light letters is
        // "inked" top to bottom too
        let flank = ((0.25 * h).ceil() as i64).max(3);
        let blank_side = |from: i64, to: i64| {
            (from..to)
                .filter(|&x| inked_share(x, top, bot) < 0.1)
                .count() as i64
                * 2
                >= to - from
        };
        let (rs, re) = (xa + start as i64, xa + i as i64);
        if (i - start) as i64 <= max_w && blank_side(rs - flank, rs) && blank_side(re, re + flank) {
            // with its anti-aliased edges, inked in only part of the line
            let pad = ((0.06 * h).ceil() as i64).max(2);
            out.extend((xa + start as i64 - pad)..(xa + i as i64 + pad));
        }
    }
    out
}

/// The most common group (np.bincount(..).argmax(): the lowest index on ties).
pub fn majority(groups: &[usize]) -> usize {
    let mut n = [0usize; 4];
    for &g in groups {
        n[g] += 1;
    }
    let mut best = 0;
    for i in 1..4 {
        if n[i] > n[best] {
            best = i;
        }
    }
    best
}

/// Characters that show a reading really is in `group`'s script (`server.SCRIPT_CHARS`).
pub fn script_chars(group: usize, text: &str) -> usize {
    text.chars()
        .filter(|&c| {
            let u = c as u32;
            match group {
                0 => {
                    c.is_ascii_alphabetic()
                        || (0x00c0..=0x024f).contains(&u)
                        || (0x0370..=0x04ff).contains(&u)
                }
                1 => [
                    (0x3040, 0x30ff),
                    (0x3400, 0x9fff),
                    (0xac00, 0xd7af),
                    (0xf900, 0xfaff),
                ]
                .iter()
                .any(|&(a, b)| (a..=b).contains(&u)),
                2 => [(0x0590, 0x08ff), (0xfb1d, 0xfdff), (0xfe70, 0xfeff)]
                    .iter()
                    .any(|&(a, b)| (a..=b).contains(&u)),
                _ => [
                    (0x0900, 0x0dff),
                    (0x0e00, 0x0eff),
                    (0x0f00, 0x109f),
                    (0x10a0, 0x10ff),
                    (0x0530, 0x058f),
                    (0x1200, 0x139f),
                    (0x1780, 0x17ff),
                ]
                .iter()
                .any(|&(a, b)| (a..=b).contains(&u)),
            }
        })
        .count()
}

/// Cyrillic / Greek lookalikes of Latin letters (`server._HOMO`).
const HOMO_FROM: &str = "аеорсухкіјѕԁԛԝАВЕКМНОРСТХІЈЅΑΒΕΖΗΙΚΜΝΟΡΤΥΧοαν";
const HOMO_TO: &str = "aeopcyxkijsdqwABEKMHOPCTXIJSABEZHIKMNOPTYXoav";
/// Lookalikes from the other scripts a Latin line picks up: the Latin recognizer's own foreign
/// classes (Thai น ท ร, Armenian ա) and the world recognizer reading a Latin line ("REPՍBLQՍE",
/// "C๐mmunicatoทร"). Zero digits that look like "o" count here: inside a Latin word they are
/// the letter.
const HOMO_EXTRA_FROM: &str = "ՍսՕօոհցզաԼՏนทรอบ๐ບນຣ໐၀ဝ";
const HOMO_EXTRA_TO: &str = "UuOonhgqwLSunsououusooo";

/// First code point of each run of decimal digits the recognizers can write besides ASCII
/// (Arabic-Indic, Extended Arabic-Indic, the Indic scripts, Thai, Lao, Tibetan, Myanmar, Khmer).
const DIGIT_ZEROS: [u32; 18] = [
    0x0660, 0x06f0, 0x0966, 0x09e6, 0x0a66, 0x0ae6, 0x0b66, 0x0be6, 0x0c66, 0x0ce6, 0x0d66, 0x0de6,
    0x0e50, 0x0ed0, 0x0f20, 0x1040, 0x1090, 0x17e0,
];

fn is_latin_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || (c.is_alphabetic() && ('\u{00c0}'..='\u{024f}').contains(&c))
}

/// Latin letters in `text` (ASCII and Latin-1 / Extended-A/B; not Greek or Cyrillic).
pub fn latin_letters(text: &str) -> usize {
    text.chars().filter(|&c| is_latin_letter(c)).count()
}

/// Latin and Greek lookalikes of Cyrillic letters, for a Cyrillic word the Latin recognizer wrote
/// partly in Latin ("aрганізацый", "ФOPYMA", "ПяТAГΑ").
const CYR_FROM: &str = "aceopxyiABCEHKMOPTXYIΑΒΓΕΗΚΜΟΠΡΤΧαο";
const CYR_TO: &str = "асеорхуіАВСЕНКМОРТХУІАВГЕНКМОПРТХао";

/// The Latin letter a Cyrillic or other-script lookalike stands for in a Latin word. Small-cap and
/// italic Cyrillic forms (т н м п г л) only look Latin in context, so they are mapped here and
/// not in `server._HOMO`; т н м take the word's case ("ZQX272003тOKEN", "OнMS").
fn latin_lookalike(c: char, upper: bool) -> Option<char> {
    homoglyph(c).or(match c {
        'т' => Some(if upper { 'T' } else { 't' }),
        'н' => Some(if upper { 'H' } else { 'h' }),
        'м' => Some(if upper { 'M' } else { 'm' }),
        'п' | 'л' => Some('n'),
        'г' => Some('r'),
        _ => None,
    })
}

fn homoglyph(c: char) -> Option<char> {
    HOMO_FROM
        .chars()
        .zip(HOMO_TO.chars())
        .chain(HOMO_EXTRA_FROM.chars().zip(HOMO_EXTRA_TO.chars()))
        .find(|m| m.0 == c)
        .map(|m| m.1)
}

/// Clean a reading of other scripts' lookalike characters. In a line that is mostly Latin, inside a
/// word with at least as many Latin letters as other letters, lookalikes become the Latin letter
/// ("REPՍBLQՍE" -> "REPUBLQUE"), a word of lookalikes alone does too ("В - Linear"), and other
/// scripts' digits become ASCII digits ("(UA०८" -> "(UA08"). Lines mostly in another script
/// (a Cyrillic page read by the Latin recognizer, a bilingual Gurmukhi line) are left alone.
pub fn clean_latin(text: &str) -> String {
    let lat = latin_letters(text);
    let oth = text
        .chars()
        .filter(|&c| c.is_alphabetic() && !is_latin_letter(c))
        .count();
    let latin_line = lat > 0 && lat >= 2 * oth;
    let cyr_line = text
        .chars()
        .filter(|&c| ('\u{0400}'..='\u{04ff}').contains(&c))
        .count()
        > lat;
    let mut out = String::with_capacity(text.len());
    for (k, word) in text.split(char::is_whitespace).enumerate() {
        if k > 0 {
            // split() drops the separator; every separator here is one whitespace char
            out.push(' ');
        }
        let wl = latin_letters(word);
        let wo = word
            .chars()
            .filter(|&c| c.is_alphabetic() && !is_latin_letter(c))
            .count();
        let upper = word.chars().filter(|c| c.is_uppercase()).count()
            > word.chars().filter(|c| c.is_lowercase()).count();
        // Greek letters standing alone are real ("α = 0.05"), never lookalikes
        let all_lookalike = wo > 0
            && word.chars().all(|c| {
                !c.is_alphabetic()
                    || is_latin_letter(c)
                    || (latin_lookalike(c, upper).is_some()
                        && !('\u{0370}'..='\u{03ff}').contains(&c))
            });
        // Cyrillic / Greek inside a Latin word fold anywhere (`server._HOMO`); the other scripts'
        // lookalikes only in a Latin line, since Thai and Lao glue Latin words to their own
        // without a space ("Windowsนี้")
        let cg = word
            .chars()
            .filter(|&c| ('\u{0370}'..='\u{04ff}').contains(&c))
            .count();
        let fold_cg = cg > 0 && wl >= cg;
        let fold = latin_line && wo > 0 && (wl >= wo || all_lookalike);
        // the other way: a Cyrillic word with Latin / Greek lookalikes inside
        let cyr = word
            .chars()
            .filter(|&c| ('\u{0400}'..='\u{04ff}').contains(&c))
            .count();
        let lookalikes_only = word
            .chars()
            .filter(|&c| c.is_alphabetic() && !('\u{0400}'..='\u{04ff}').contains(&c))
            .all(|c| CYR_FROM.contains(c));
        let to_cyr =
            (cyr >= 2 && cyr > wl + (cg - cyr)) || (cyr >= 1 && cyr_line && lookalikes_only);
        for c in word.chars() {
            let c = if to_cyr {
                CYR_FROM
                    .chars()
                    .zip(CYR_TO.chars())
                    .find(|m| m.0 == c)
                    .map_or(c, |m| m.1)
            } else if fold || (fold_cg && ('\u{0370}'..='\u{04ff}').contains(&c)) {
                latin_lookalike(c, upper).unwrap_or(c)
            } else {
                c
            };
            let u = c as u32;
            let digit = DIGIT_ZEROS.iter().find(|&&z| (z..z + 10).contains(&u));
            match digit {
                Some(&z) if latin_line => out.push(char::from(b'0' + (u - z) as u8)),
                _ => out.push(c),
            }
        }
    }
    out
}

/// A single short token ("1", "12", "x3"): no space, at least one letter or digit, at most six
/// characters. Faint detector candidates are only kept as one.
pub fn is_short_token(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && t.chars().count() <= 6
        && !t.chars().any(char::is_whitespace)
        && t.chars().any(char::is_alphanumeric)
}

/// Boxes that echo part of a longer line: inside another box (to 2 px), at most half its width,
/// and read as text that line's own read already holds. The detector can box one glyph of a line
/// again ("1" inside "€ 10.083.560.007,71", issue #753), which then reads as a cell of its own.
pub fn nested_echoes(boxes: &[Quad], texts: &[&str]) -> Vec<bool> {
    let squash = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let b: Vec<(f32, f32, f32, f32)> = boxes.iter().map(bounds).collect();
    (0..boxes.len())
        .map(|k| {
            let t = squash(texts[k]);
            let (x0, y0, x1, y1) = b[k];
            !t.is_empty()
                && (0..boxes.len()).any(|j| {
                    let (a0, b0, a1, b1) = b[j];
                    j != k
                        && x0 >= a0 - 2.0
                        && x1 <= a1 + 2.0
                        && y0 >= b0 - 2.0
                        && y1 <= b1 + 2.0
                        && 2.0 * (x1 - x0) <= a1 - a0
                        && squash(texts[j]).contains(&t)
                })
        })
        .collect()
}

/// The box a short token in `q` would have as a [`super::det::Faint`] candidate: its own
/// extent across, padded, and the band of the level line whose middle half holds its centre
/// (the nearest such line among `boxes`) down. `None` when no line runs level beside it. A
/// lone glyph's own box comes out cut short or run into the rule under it, and reads unsure.
pub fn row_box(q: &Quad, boxes: &[Quad], img: &Img) -> Option<Quad> {
    // the side margin of a detected line, as `det::faint_boxes`
    const PAD: f32 = 0.35;
    let (x0, y0, x1, y1) = bounds(q);
    let cy = (y0 + y1) / 2.0;
    let (_, ry0, _, ry1) = boxes
        .iter()
        .filter(|b| *b != q && (b[1][1] - b[0][1]).abs() <= 0.1 * (b[1][0] - b[0][0]))
        .map(bounds)
        .filter(|r| {
            let h = r.3 - r.1;
            r.2 - r.0 >= 2.0 * h && cy >= r.1 + 0.25 * h && cy <= r.3 - 0.25 * h
        })
        .min_by(|a, b| {
            (a.1 + a.3 - 2.0 * cy)
                .abs()
                .total_cmp(&(b.1 + b.3 - 2.0 * cy).abs())
        })?;
    let h = ry1 - ry0;
    // a token no wider than a few glyphs of the row
    if x1 - x0 > 2.0 * h {
        return None;
    }
    let cx = (x0 + x1) / 2.0;
    let half = ((x1 - x0) / 2.0).max(0.3 * h) + PAD * h;
    let (bx0, bx1) = ((cx - half).max(0.0), (cx + half).min(img.w as f32));
    let (by0, by1) = (ry0.max(0.0), ry1.min(img.h as f32));
    Some([[bx0, by0], [bx1, by0], [bx1, by1], [bx0, by1]])
}

/// Whether a short token in `q` sits in a column gutter: lines close on both sides, each
/// within one line height, in its row or the rows just above and below (a paragraph's last
/// line stops short, the next one's first line is indented). A patent's line numbers stand
/// between its two columns, and kept, join the lines either side; a table cell's token has a
/// column of space around it.
pub fn in_gutter(q: &Quad, boxes: &[Quad]) -> bool {
    let (x0, y0, x1, y1) = bounds(q);
    let cy = (y0 + y1) / 2.0;
    let (mut left, mut right) = (false, false);
    for b in boxes.iter().filter(|b| *b != q) {
        let r = bounds(b);
        let h = r.3 - r.1;
        if r.2 - r.0 < 2.0 * h || cy < r.1 - 2.5 * h || cy > r.3 + 2.5 * h {
            continue;
        }
        left |= r.2 <= x0 + 0.5 * h && x0 - r.2 < h;
        right |= r.0 >= x1 - 0.5 * h && r.0 - x1 < h;
    }
    left && right
}

/// A table cell's symbol (a dash for "none", "?", "*") read at least this confidently. Rule
/// fragments and specks read as "|", "." or "'", which are not symbols.
pub const SYMBOL_CONF: f32 = 0.75;

/// Whether `text` is a cell symbol: one to three characters, all from the symbols tables
/// write in a cell of their own. The caller also checks that it sits in a row of text: a
/// horizontal rule lies between rows, a cell's dash in the middle of one. Not currency signs:
/// a table that sets "€" apart from its right-aligned amounts has one beside every number,
/// and as items of their own they split and merge the amounts' cells.
pub fn is_table_symbol(text: &str, conf: f32) -> bool {
    const SYMBOLS: &str = "-\u{2013}\u{2014}?*%#+=/~";
    let t = text.trim();
    conf >= SYMBOL_CONF
        && (1..=3).contains(&t.chars().count())
        && t.chars().all(|c| SYMBOLS.contains(c))
}

/// A detector false positive on a picture: no letter or digit, or 1-2 unsure characters.
pub fn is_junk(text: &str, conf: f32) -> bool {
    const JUNK_CONF: f32 = 0.8;
    let word = text.chars().filter(|c| c.is_alphanumeric()).count();
    word == 0 || (word <= 2 && conf < JUNK_CONF)
}

#[cfg(test)]
mod tests {
    #[test]
    fn large_lines_picks_headlines_among_body_lines() {
        let q = |y: f32, h: f32| [[0.0, y], [500.0, y], [500.0, y + h], [0.0, y + h]];
        let mut boxes: Vec<Quad> = (0..20).map(|i| q(100.0 + 30.0 * i as f32, 20.0)).collect();
        boxes.push(q(0.0, 80.0)); // a headline 4x the body height
        boxes.push(q(900.0, 40.0)); // a subhead 2x: stays with the tiles
        let large = large_lines(&boxes, 2.5);
        assert_eq!(large.len(), 1);
        assert_eq!(bounds(&large[0]), (0.0, 0.0, 500.0, 80.0));
        assert!(large_lines(&[], 2.5).is_empty());
    }

    use super::*;

    #[test]
    fn nested_echo_drops_a_glyph_boxed_twice() {
        let q = |x0: f32, y0: f32, x1: f32, y1: f32| [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let boxes = [
            q(811.0, 1471.0, 1043.0, 1495.0),
            q(832.0, 1477.0, 851.0, 1489.0),
            q(856.0, 1498.0, 1047.0, 1528.0),
            q(1060.0, 1477.0, 1075.0, 1489.0),
        ];
        // the nested "1" echoes its line; a "9" there, or a "1" outside it, is no echo
        let echo = nested_echoes(
            &boxes,
            &["€ 10.083.560.007,71", "1", "2.486.822.055,73", "1"],
        );
        assert_eq!(echo, [false, true, false, false]);
        let echo = nested_echoes(
            &boxes,
            &["€ 10.083.560.007,71", "9", "2.486.822.055,73", "1"],
        );
        assert_eq!(echo, [false, false, false, false]);
    }

    #[test]
    fn row_box_takes_the_rows_band() {
        let img = Img {
            w: 400,
            h: 100,
            ch: 3,
            data: vec![255; 400 * 100 * 3],
        };
        let q = |x0: f32, y0: f32, x1: f32, y1: f32| [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
        let row = q(0.0, 20.0, 200.0, 48.0);
        // a "1" cut short, and an "si" run into the rule under it
        let r = row_box(&q(300.0, 28.0, 318.0, 42.0), &[row], &img).unwrap();
        assert_eq!((r[0][1], r[2][1]), (20.0, 48.0));
        assert!(r[0][0] < 300.0 && r[1][0] > 318.0);
        let r = row_box(&q(300.0, 22.0, 340.0, 58.0), &[row], &img).unwrap();
        assert_eq!((r[0][1], r[2][1]), (20.0, 48.0));
        // off the row, or a long line
        assert!(row_box(&q(300.0, 60.0, 318.0, 80.0), &[row], &img).is_none());
        assert!(row_box(&q(220.0, 20.0, 380.0, 48.0), &[row], &img).is_none());
    }

    #[test]
    fn split_gutters_keeps_numbers_whole() {
        // five lines of one number, "1.580" and "05" 20 px apart; `marks`: with the commas
        let page = |marks: bool| {
            let mut img = Img::new(300, 140, 1);
            img.data.fill(255);
            // two levels of ink, as in a resampled scan: the ink test leaves out the darker
            // class's own top level
            let mut fill = |x0: usize, x1: usize, y0: usize, y1: usize| {
                for y in y0..y1 {
                    for x in x0..x1 {
                        img.data[y * 300 + x] = if x % 2 == 0 { 0 } else { 40 };
                    }
                }
            };
            for i in 0..5 {
                let y = 10 + 24 * i;
                fill(4, 78, y + 3, y + 16);
                fill(98, 140, y + 3, y + 16);
                if marks {
                    fill(86, 90, y + 17, y + 20);
                }
            }
            img
        };
        // the first line came out whole, the others in two boxes whose edges line up at the comma
        let q = |x0: f32, x1: f32, i: usize| {
            let y = 10.0 + 24.0 * i as f32;
            [[x0, y], [x1, y], [x1, y + 20.0], [x0, y + 20.0]]
        };
        let mut boxes = vec![q(2.0, 142.0, 0)];
        for i in 1..5 {
            boxes.extend([q(2.0, 80.0, i), q(96.0, 142.0, i)]);
        }
        assert_eq!(split_gutters(&page(true), &boxes).len(), boxes.len());
        // without the commas the same blank run is a column gutter
        assert_eq!(split_gutters(&page(false), &boxes).len(), boxes.len() + 1);
    }

    #[test]
    fn gutter_tokens() {
        let q = |x0: f32, x1: f32| [[x0, 20.0], [x1, 20.0], [x1, 48.0], [x0, 48.0]];
        let lines = [q(0.0, 200.0), q(240.0, 440.0)];
        // a line number between two columns' lines
        assert!(in_gutter(&q(210.0, 230.0), &lines));
        // a table cell's "1", far from both neighbours
        let cells = [q(0.0, 200.0), q(400.0, 600.0)];
        assert!(!in_gutter(&q(290.0, 310.0), &cells));
        // a token beside one line only
        assert!(!in_gutter(&q(210.0, 230.0), &lines[..1]));
    }

    #[test]
    fn table_symbols() {
        for t in ["-", "--", "\u{2013}", "?", "??", "*", "%"] {
            assert!(is_table_symbol(t, 0.8), "{t:?}");
        }
        for t in ["|", ".", "'", "----", "1", "a-", "\u{20ac}", ""] {
            assert!(!is_table_symbol(t, 0.99), "{t:?}");
        }
        assert!(!is_table_symbol("-", 0.6));
    }

    #[test]
    fn short_tokens() {
        for t in ["1", "12", " 7 ", "x3", "€1", "1,0"] {
            assert!(is_short_token(t), "{t:?}");
        }
        for t in ["", "|", "--", "1 2", "1234567"] {
            assert!(!is_short_token(t), "{t:?}");
        }
    }

    #[test]
    fn homoglyphs_fold_only_inside_latin_words() {
        assert_eq!(clean_latin("pt6а-42 Привет"), "pt6a-42 Привет");
    }

    #[test]
    fn clean_latin_folds_other_scripts_in_latin_lines() {
        // world-recognizer readings of Latin words
        assert_eq!(clean_latin("REPՍBLQՍE FRANÇAISE"), "REPUBLQUE FRANÇAISE");
        assert_eq!(
            clean_latin("C๐mmunicatoทร Security"),
            "Communicatons Security"
        );
        // a lone lookalike word in a Latin line
        assert_eq!(clean_latin("В - Linear 1- Center"), "B - Linear 1- Center");
        // other scripts' digits in a Latin line
        assert_eq!(
            clean_latin("KLAR 08 (UA०८ SHIP TERM"),
            "KLAR 08 (UA08 SHIP TERM"
        );
        assert_eq!(clean_latin("GSTIN: 27ADC300६/१ZK"), "GSTIN: 27ADC3006/1ZK");
        // small-cap / italic Cyrillic forms in Latin words
        assert_eq!(clean_latin("ZQX272003тOKEN OнMS"), "ZQX272003TOKEN OHMS");
        assert_eq!(
            clean_latin("airborлe пoise to гeduce"),
            "airborne noise to reduce"
        );
        // Latin / Greek lookalikes inside Cyrillic words
        assert_eq!(
            clean_latin("aрганізацый ФOPYMA ПяТAГΑ"),
            "арганізацый ФОРУМА ПяТАГА"
        );
        // a Greek letter in an English line stays Greek
        assert_eq!(
            clean_latin("significant at α = 0.05 level"),
            "significant at α = 0.05 level"
        );
    }

    #[test]
    fn clean_latin_leaves_other_script_lines() {
        for s in [
            "Привет мир, как дела",
            "ReturnToWorkSA ਦਾ ਨਿਯਮ ਸਮੂਹ (Regulation Group) ਰਿਟਰਨ ਟੂ ਵਰਕ",
            "३ मार्च २०२४ को",
            "การบริหารความเสี่ยง ๒๕๖๗",
            "Հայաստանի Հանրապետություն",
            "ติดตั้ง Windowsนี้ ได้ที่ร้าน",
        ] {
            assert_eq!(clean_latin(s), s);
        }
    }

    #[test]
    fn reading_frame_maps_quarter_turn_back() {
        let q = [[0.0, 0.0], [10.0, 0.0], [10.0, 2.0], [0.0, 2.0]];
        let r = reading_frame(&q, false, true, 100);
        assert_eq!(r[0], [99.0, 0.0]);
        assert_eq!(r[1], [99.0, 10.0]);
    }

    #[test]
    fn tiles_cover_the_side_with_the_overlap() {
        assert_eq!(tile_starts(1500, 1600, 600), vec![0]);
        for n in [1601, 3205, 4096, 11402] {
            let s = tile_starts(n, 1600, 600);
            assert_eq!(s[0], 0);
            assert_eq!(
                s.last().unwrap() + 1600,
                n,
                "last tile ends at the edge ({n})"
            );
            for w in s.windows(2) {
                assert!(
                    w[0] + 1600 - w[1] >= 600,
                    "overlap {} at {n}",
                    w[0] + 1600 - w[1]
                );
            }
        }
    }

    #[test]
    fn tile_cores_partition_the_side() {
        for n in [3205usize, 4096, 7000] {
            let s = tile_starts(n, 1600, 600);
            let cores: Vec<(f32, f32)> = (0..s.len()).map(|i| tile_core(&s, i, n, 1600)).collect();
            assert_eq!(cores[0].0, 0.0);
            assert_eq!(cores.last().unwrap().1, n as f32);
            for (i, w) in cores.windows(2).enumerate() {
                assert_eq!(w[0].1, w[1].0, "cores meet ({n})");
                // each core lies inside its tile
                assert!(w[0].1 <= (s[i] + 1600) as f32 && w[1].0 >= s[i + 1] as f32);
            }
        }
    }

    #[test]
    fn shifted_result_moves_every_box() {
        let mut r = crate::ocr::OcrResult {
            text: "ab cd".into(),
            bbox: [1.0, 2.0, 30.0, 12.0],
            confidence: 0.9,
            polygon: Some([[1.0, 2.0], [30.0, 2.0], [30.0, 12.0], [1.0, 12.0]]),
            words: vec![crate::ocr::OcrWord {
                text: "ab".into(),
                bbox: [1.0, 2.0, 12.0, 12.0],
            }],
            rotation: None,
            faint: false,
        };
        shift_result(&mut r, 100.0, 50.0);
        assert_eq!(r.bbox, [101.0, 52.0, 130.0, 62.0]);
        assert_eq!(r.polygon.unwrap()[2], [130.0, 62.0]);
        assert_eq!(r.words[0].bbox, [101.0, 52.0, 112.0, 62.0]);
    }

    trait OcrResultExt {
        fn below(self) -> Self;
    }
    impl OcrResultExt for crate::ocr::OcrResult {
        fn below(mut self) -> Self {
            self.bbox[1] += 40.0;
            self.bbox[3] += 40.0;
            self
        }
    }

    #[test]
    fn dedup_keeps_the_whole_copy_of_a_line_read_twice() {
        let line = |text: &str, x0: f32, x1: f32| crate::ocr::OcrResult {
            text: text.into(),
            bbox: [x0, 10.0, x1, 30.0],
            confidence: 0.9,
            polygon: None,
            words: Vec::new(),
            rotation: None,
            faint: false,
        };
        let out = dedup_tiled(vec![
            (line("LISHED DAILY, BY PHILLIPS & SMITH", 40.0, 400.0), true),
            (
                line("PUBLISHED DAILY, BY PHILLIPS & SMITH, AT THE", 0.0, 480.0),
                false,
            ),
            (
                OcrResultExt::below(line("an unrelated line below", 0.0, 300.0)),
                false,
            ),
        ]);
        let texts: Vec<&str> = out.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "PUBLISHED DAILY, BY PHILLIPS & SMITH, AT THE",
                "an unrelated line below"
            ]
        );
    }

    #[test]
    fn stitch_joins_two_cut_pieces_at_the_seam() {
        let word = |t: &str, x0: f32, x1: f32| crate::ocr::OcrWord {
            text: t.into(),
            bbox: [x0, 10.0, x1, 30.0],
        };
        let piece = |words: Vec<crate::ocr::OcrWord>| {
            let (x0, x1) = (words[0].bbox[0], words.last().unwrap().bbox[2]);
            crate::ocr::OcrResult {
                text: words
                    .iter()
                    .map(|w| w.text.clone())
                    .collect::<Vec<_>>()
                    .join(" "),
                bbox: [x0, 10.0, x1, 30.0],
                confidence: 0.9,
                polygon: None,
                words,
                rotation: None,
                faint: false,
            }
        };
        // the left tile ends at x=330 (cuts "SMITH,"), the right tile starts at x=200
        let left = piece(vec![
            word("PUBLISHED", 0.0, 100.0),
            word("DAILY,", 110.0, 170.0),
            word("BY", 180.0, 200.0),
            word("PHILLIPS", 210.0, 290.0),
            word("SMI", 300.0, 330.0),
        ]);
        let right = piece(vec![
            word("Y", 200.0, 205.0),
            word("PHILLIPS", 210.0, 290.0),
            word("SMITH,", 300.0, 360.0),
            word("AT", 370.0, 390.0),
            word("THE", 400.0, 440.0),
        ]);
        let out = dedup_tiled(vec![(left, true), (right, true)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "PUBLISHED DAILY, BY PHILLIPS SMITH, AT THE");
        assert_eq!(out[0].bbox, [0.0, 10.0, 440.0, 30.0]);
    }

    #[test]
    fn different_text_on_one_baseline_is_not_stitched() {
        let line = |text: &str, x0: f32, x1: f32| crate::ocr::OcrResult {
            text: text.into(),
            bbox: [x0, 10.0, x1, 30.0],
            confidence: 0.9,
            polygon: None,
            words: Vec::new(),
            rotation: None,
            faint: false,
        };
        let out = dedup_tiled(vec![
            (line("Subscription price per year", 0.0, 300.0), true),
            (line("Notices of births and deaths", 280.0, 600.0), false),
        ]);
        assert_eq!(out.len(), 2);
    }
}
