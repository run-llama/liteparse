//! Learned table structure (TableNet): text units on a page -> tables with rows, columns, cells,
//! spans and header rows. A port of the Python pipeline in `bench/tables/` (units.py, rules.py,
//! tn_core.py, tablenet.py); parity is checked stage by stage against fixtures written by
//! `bench/tables/dump_parity.py` (see the tests at the bottom).

pub mod decode;
pub mod features;
pub mod net;
#[cfg(any(
    all(feature = "ocria-nano-wasm", target_arch = "wasm32"),
    feature = "ocria-tract"
))]
mod tract;
pub mod units;

/// Units running against the page's main direction (a sidebar, a rotated label) take part in
/// the forward pass but are never table cells: their logits are set to -9 (as tablelab.run_model).
pub fn mask_minor(l: &mut net::Logits, minor: &[bool]) {
    let n = l.n;
    for (i, &m) in minor.iter().enumerate() {
        if !m {
            continue;
        }
        l.node[i * 2] = -9.0;
        l.node[i * 2 + 1] = -9.0;
        for k in 0..4 {
            for j in 0..n {
                l.pair[(k * n + i) * n + j] = -9.0;
                l.pair[(k * n + j) * n + i] = -9.0;
            }
        }
    }
}

/// Pages with more units than this skip the model (attention and decoding grow with N^2; such
/// pages are dense prose or indexes, where the heuristic path is kept).
pub const MAX_UNITS: usize = 1500;

/// What the model needs from an open PDFium page (built while the document is open: PDFium
/// isn't thread-safe), joined later with that page's projection signals.
#[derive(Clone, Debug)]
pub struct PageInput {
    pub units: Vec<units::Unit>,
    /// rendered page size in points
    pub wh: (f64, f64),
    pub rules: Option<features::Rules>,
    /// no usable text layer: the units come from the page's OCR items at `run_page`
    pub ocr: bool,
    /// the page for a model with an image branch
    pub img: Option<features::PageImage>,
    /// the page render, when `rules` / `img` are left to `run_page` (on the parallel workers,
    /// off the PDFium lock); with the (rules, img) wanted from it
    raw: Option<(features::RawRaster, bool, bool)>,
}

impl PageInput {
    /// Ruling lines and image input: built here from the deferred render, or as stored.
    fn raster(&self) -> (Option<features::Rules>, Option<features::PageImage>) {
        match &self.raw {
            Some((raw, r, i)) => features::process_raster(raw, *r, *i),
            None => (None, None),
        }
    }

    /// Render the page for the ruling lines and the image branch, for an input built by
    /// [`page_input`] with neither. The render (unlike the units, whose character boxes PDFium
    /// reports differently once extraction has run on the page) is the same from a reopened
    /// document, so a parse can build it later, overlapping OCR.
    pub fn attach_render(&mut self, page: &pdfium::Page, with_rules: bool, with_img: bool) {
        if !(with_rules || with_img) {
            return;
        }
        self.raw = features::render_raw(page).map(|r| (r, with_rules, with_img));
    }

    /// [`Self::attach_render`] from a page image the caller already has (see
    /// [`features::RawRaster::from_rgb`]) instead of a PDFium render. The image must show the
    /// whole page in the frame the units were read in.
    pub fn attach_image(&mut self, raw: features::RawRaster, with_rules: bool, with_img: bool) {
        if !(with_rules || with_img) {
            return;
        }
        self.raw = Some((raw, with_rules, with_img));
    }
}

/// Units and ruling lines of a page. A page without a usable text layer (under 20 characters)
/// is an OCR page: its units are built from LiteParse's OCR items once projected (`run_page`).
pub fn page_input(page: &pdfium::Page, with_rules: bool, with_img: bool) -> Option<PageInput> {
    let (mut units, wh) = units::pdf_units(page);
    if units.len() > MAX_UNITS {
        return None;
    }
    crate::encoding_repair::repair_unit_texts(&mut units);
    let ocr = units.iter().map(|u| u.text.chars().count()).sum::<usize>() < 20;
    let units = if ocr { Vec::new() } else { units };
    // One render serves the ruling lines and the image branch. Only the render needs PDFium;
    // turning it into rules and the image input is deferred to `run_page`, which runs pages on
    // the parallel workers.
    let raw = (with_rules || with_img)
        .then(|| features::render_raw(page).map(|r| (r, with_rules, with_img)))
        .flatten();
    Some(PageInput {
        units,
        wh,
        rules: None,
        ocr,
        img: None,
        raw,
    })
}

/// An OCR page's units and their projection signals, straight from LiteParse's projected OCR
/// items (units.py `_lit_ocr_units`): one unit per item, box in page points, height un-padded
/// (/1.4), leaf ids numbered in item order; an item bridging a column gutter is then cut there
/// ([`units::split_ocr`]).
fn ocr_units(
    input: &PageInput,
    sig: &crate::projection::ProjSignals,
) -> (Vec<units::Unit>, Vec<Option<features::Proj>>) {
    let (sx, sy) = (
        input.wh.0 / sig.width.max(1.0) as f64,
        input.wh.1 / sig.height.max(1.0) as f64,
    );
    let r1 = |v: f32| (v * 10.0).round() as i64;
    let mut ids: Vec<&Vec<u16>> = Vec::new();
    let (mut us, mut proj) = (Vec::new(), Vec::new());
    for it in &sig.items {
        let t = it.text.trim();
        let [x, y, w, h] = it.bx;
        if t.is_empty() || w <= 0.0 || h <= 0.0 {
            continue;
        }
        let bx = [
            x as f64 * sx,
            y as f64 * sy,
            (x + w) as f64 * sx,
            (y + h) as f64 * sy,
        ];
        let path = sig
            .leaves
            .iter()
            .find(|(b, _)| r1(b[0]) == r1(x) && r1(b[1]) == r1(y))
            .map(|l| &l.1);
        let leaf = match path {
            Some(p) => match ids.iter().position(|q| *q == p) {
                Some(i) => i as f32,
                None => {
                    ids.push(p);
                    (ids.len() - 1) as f32
                }
            },
            None => -1.0,
        };
        us.push(units::Unit {
            bx,
            pbox: bx,
            text: t.to_string(),
            h: (bx[3] - bx[1]) / 1.4,
            size: 0.0,
            bold: None,
            q: 0,
            minor: false,
            // OCR word boxes (when the engine measured them): a line read across a ruled cell
            // boundary is cut there by the lattice
            words: if it.words.len() >= 2 {
                it.words
                    .iter()
                    .map(|(x0, x1, w)| (*x0 as f64 * sx, *x1 as f64 * sx, w.clone()))
                    .collect()
            } else {
                Vec::new()
            },
        });
        proj.push(Some(features::Proj {
            feat_text: it.faint.then(|| faint_mask(t)),
            flow: it.flow as u8 as f32,
            lc: it.lc as f32,
            rc: it.rc as f32,
            cc: it.cc as f32,
            snap: it.snap,
            block: it.block as f32,
            leaf,
        }));
    }
    // a detector box bridging two cells splits back into them; each piece keeps its item's signals
    let (from, us): (Vec<usize>, Vec<units::Unit>) = units::split_ocr(us).into_iter().unzip();
    let proj = from
        .iter()
        .zip(&us)
        .map(|(&i, u)| {
            proj[i].clone().map(|mut p| {
                if p.feat_text.is_some() {
                    p.feat_text = Some(faint_mask(&u.text));
                }
                p
            })
        })
        .collect();
    (us, proj)
}

/// The text the table model's features read for an OCR faint-token read. LayoutNet reads a lone
/// value-like token ("1", "€1", "1.0") recovered between two cells as a reason to fuse the table's
/// rows (issue #615): the same token as an opaque word leaves the table intact. Tuned to the
/// LayoutNet of OCRia-nano-1 v1.0.0; a retrained model that has seen such tokens may not need it.
fn faint_mask(t: &str) -> String {
    "x".repeat(t.chars().count())
}

/// One unit's block class probabilities (layout models): its box on the page (points, top-left
/// origin), character count, and softmax over `BLOCK_CLASSES`.
#[derive(Clone, Debug)]
pub struct UnitClass {
    pub bbox: crate::types::Rect,
    pub chars: usize,
    pub probs: Vec<f32>,
}

/// Block classes of a layout model's class head (build_grounded.py BLOCK_CLASSES).
pub const BLOCK_CLASSES: [&str; 13] = [
    "Text",
    "Heading",
    "Title",
    "PageHeader",
    "PageFooter",
    "List",
    "Table",
    "Caption",
    "Footnote",
    "Formula",
    "Code",
    "FigureText",
    "KeyValue",
];

/// A layout block from a joint model: units grouped by the same_block
/// head, labelled by their summed class probabilities.
#[derive(Clone, Debug)]
pub struct ModelBlock {
    pub bbox: crate::types::Rect,
    /// index into BLOCK_CLASSES
    pub class: usize,
    /// the units' text in reading order
    pub text: String,
    /// reading-order preference over every other block of the page (mean antisymmetric logit:
    /// > 0 means this block precedes the other), indexed like `PageModel::blocks`; empty when
    /// the loaded model has no reading-order head
    pub prec: Vec<f32>,
}

/// What the model found on a page: its tables and (layout models) every unit's block class and
/// its layout blocks.
#[derive(Clone, Debug, Default)]
pub struct PageModel {
    pub tables: Vec<ModelTable>,
    pub classes: Vec<UnitClass>,
    pub blocks: Vec<ModelBlock>,
}

/// A block's units split into its lines' runs: a new part starts where the vertical gap to the
/// next line is more than the block's median line height (a paragraph break; leading alone is a
/// fraction of it), or where the lines change between heading-like (the class head's Heading +
/// Title share over half, by characters) and body text, since the same_block head often joins
/// a heading to the paragraph under it.
fn split_paragraphs(g: &[usize], units: &[units::Unit], cls: &[f32], c: usize) -> Vec<Vec<usize>> {
    if g.len() < 2 || c < 3 {
        return vec![g.to_vec()];
    }
    let mut by_y: Vec<usize> = g.to_vec();
    by_y.sort_by(|&a, &b| {
        let (pa, pb) = (units[a].pbox, units[b].pbox);
        ((pa[1] + pa[3]) / 2.0).total_cmp(&((pb[1] + pb[3]) / 2.0))
    });
    // lines: units overlapping the current line by more than half the smaller height
    let mut lines: Vec<(f64, f64, Vec<usize>)> = Vec::new();
    for i in by_y {
        let p = units[i].pbox;
        match lines.last_mut() {
            Some(l) if (l.1.min(p[3]) - l.0.max(p[1])) > 0.5 * (l.1 - l.0).min(p[3] - p[1]) => {
                l.0 = l.0.min(p[1]);
                l.1 = l.1.max(p[3]);
                l.2.push(i);
            }
            _ => lines.push((p[1], p[3], vec![i])),
        }
    }
    if lines.len() < 2 {
        return vec![g.to_vec()];
    }
    let mut hs: Vec<f64> = lines.iter().map(|l| l.1 - l.0).collect();
    hs.sort_by(f64::total_cmp);
    let line_h = hs[hs.len() / 2].max(1.0);
    let headingish = |l: &[usize]| {
        let (mut head, mut all) = (0f32, 0f32);
        for &i in l {
            let row = &cls[i * c..(i + 1) * c];
            let m = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let e: Vec<f32> = row.iter().map(|v| (v - m).exp()).collect();
            let z: f32 = e.iter().sum();
            let n = units[i]
                .text
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .count()
                .max(1) as f32;
            head += n * (e[1] + e[2]) / z;
            all += n;
        }
        head * 2.0 > all
    };
    let mut parts: Vec<Vec<usize>> = vec![lines[0].2.clone()];
    for k in 1..lines.len() {
        let gap = lines[k].0 - lines[k - 1].1;
        if gap > line_h || headingish(&lines[k].2) != headingish(&lines[k - 1].2) {
            parts.push(Vec::new());
        }
        parts.last_mut().unwrap().extend_from_slice(&lines[k].2);
    }
    parts
}

/// A block's units split where their horizontal extents leave a gap wider than the units' median
/// height (about three word spaces), keeping the original order inside each part.
fn split_at_gaps(g: &[usize], units: &[units::Unit]) -> Vec<Vec<usize>> {
    let mut hs: Vec<f64> = g
        .iter()
        .map(|&i| units[i].pbox[3] - units[i].pbox[1])
        .collect();
    hs.sort_by(f64::total_cmp);
    let gap = hs.get(hs.len() / 2).copied().unwrap_or(0.0).max(1.0);
    let mut by_x: Vec<usize> = g.to_vec();
    by_x.sort_by(|&a, &b| units[a].pbox[0].total_cmp(&units[b].pbox[0]));
    let mut parts: Vec<Vec<usize>> = Vec::new();
    let mut right = f64::NEG_INFINITY;
    for i in by_x {
        let p = units[i].pbox;
        if parts.is_empty() || p[0] - right > gap {
            parts.push(Vec::new());
        }
        parts.last_mut().unwrap().push(i);
        right = right.max(p[2]);
    }
    parts
}

/// Pick a block's class from its units' class logits using character-weighted
/// softmax probabilities. Combines `Heading` (1) and `Title` (2) before
/// comparing against other classes so the two heading classes cannot split the
/// vote and lose to `Text` (0), matching `split_paragraphs`.
fn pick_block_class(
    g: &[usize],
    units: &[units::Unit],
    cls: &[f32],
    c: usize,
    fallback: usize,
) -> usize {
    if g.is_empty() || c == 0 {
        return fallback;
    }
    let mut s = vec![0f32; c];
    for &i in g {
        let z = &cls[i * c..(i + 1) * c];
        let m = z.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut e = vec![0f32; c];
        let mut sum = 0f32;
        for (k, &v) in z.iter().enumerate() {
            let ev = (v - m).exp();
            e[k] = ev;
            sum += ev;
        }
        if sum <= 0.0 || !sum.is_finite() {
            continue;
        }
        let w = units[i]
            .text
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .count()
            .max(1) as f32;
        for (k, &ev) in e.iter().enumerate() {
            s[k] += w * (ev / sum);
        }
    }
    let best = (0..c)
        .max_by(|&a, &b| s[a].total_cmp(&s[b]))
        .unwrap_or(fallback);
    if c >= 3 && s[1] + s[2] > s[best] {
        if s[2] > s[1] { 2 } else { 1 }
    } else {
        best
    }
}

/// Units grouped into blocks from same_block logits: connected components of positive links,
/// then average linkage inside each component (average linkage over a whole dense page is
/// O(n^3); its components are small).
fn block_groups(l: &net::Logits, keep: &[usize]) -> Vec<Vec<usize>> {
    let n = l.n;
    let m = keep.len();
    let mut parent: Vec<usize> = (0..m).collect();
    fn root(p: &mut [usize], mut k: usize) -> usize {
        while p[k] != k {
            p[k] = p[p[k]];
            k = p[k];
        }
        k
    }
    for a in 0..m {
        for b in a + 1..m {
            if l.pair[(4 * n + keep[a]) * n + keep[b]] > 0.0 {
                let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                if ra != rb {
                    parent[ra] = rb;
                }
            }
        }
    }
    let mut comps: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for a in 0..m {
        let r = root(&mut parent, a);
        comps.entry(r).or_default().push(a);
    }
    let mut out = Vec::new();
    for (_, c) in comps {
        let k = c.len();
        let mut p = vec![0f64; k * k];
        for x in 0..k {
            for y in 0..k {
                p[x * k + y] = l.pair[(4 * n + keep[c[x]]) * n + keep[c[y]]] as f64;
            }
        }
        for g in decode::avg_link(&p, k, 0.0) {
            out.push(g.into_iter().map(|x| keep[c[x]]).collect());
        }
    }
    out
}

/// A decoded table: its grid and its box on the page (points, top-left origin).
#[derive(Clone, Debug)]
pub struct ModelTable {
    pub bbox: crate::types::Rect,
    pub grid: decode::Grid,
}

/// Each unit's projection signals: the projected items whose centres fall in its page box
/// (padded by a fifth of its height) - flow averaged, anchor counts maxed, snap / block / leaf by
/// vote (first seen wins a tie) - as units.projection_signals does with the dump.
fn join_signals(
    input: &PageInput,
    sig: &crate::projection::ProjSignals,
) -> Vec<Option<features::Proj>> {
    let (w, h) = input.wh;
    let (sx, sy) = (
        w / sig.width.max(1.0) as f64,
        h / sig.height.max(1.0) as f64,
    );
    let centre = |b: &[f32; 4]| {
        (
            (b[0] + b[2] / 2.0) as f64 * sx,
            (b[1] + b[3] / 2.0) as f64 * sy,
        )
    };
    let items: Vec<(f64, f64)> = sig.items.iter().map(|it| centre(&it.bx)).collect();
    let mut leaf_ids: Vec<&Vec<u16>> = Vec::new();
    let leaves: Vec<(f64, f64, usize)> = sig
        .leaves
        .iter()
        .map(|(b, path)| {
            let id = match leaf_ids.iter().position(|p| *p == path) {
                Some(i) => i,
                None => {
                    leaf_ids.push(path);
                    leaf_ids.len() - 1
                }
            };
            let (cx, cy) = centre(b);
            (cx, cy, id)
        })
        .collect();
    fn vote<T: PartialEq + Copy>(v: &[T]) -> Option<T> {
        let mut c: Vec<(T, usize)> = Vec::new();
        for &x in v {
            match c.iter_mut().find(|(k, _)| *k == x) {
                Some(e) => e.1 += 1,
                None => c.push((x, 1)),
            }
        }
        let mut best: Option<(T, usize)> = None;
        for (k, n) in c {
            if best.is_none_or(|(_, bn)| n > bn) {
                best = Some((k, n));
            }
        }
        best.map(|b| b.0)
    }
    input
        .units
        .iter()
        .map(|u| {
            let b = u.pbox;
            let pad = 0.2 * (b[3] - b[1]);
            let inside = |x: f64, y: f64| {
                b[0] - pad <= x && x <= b[2] + pad && b[1] - pad <= y && y <= b[3] + pad
            };
            let hit: Vec<&crate::projection::ProjSignalItem> = sig
                .items
                .iter()
                .zip(&items)
                .filter(|(_, p)| inside(p.0, p.1))
                .map(|(it, _)| it)
                .collect();
            if hit.is_empty() {
                return None;
            }
            let lv: Vec<usize> = leaves
                .iter()
                .filter(|&&(x, y, _)| inside(x, y))
                .map(|l| l.2)
                .collect();
            Some(features::Proj {
                feat_text: None,
                flow: hit.iter().map(|it| it.flow as u8 as f32).sum::<f32>() / hit.len() as f32,
                lc: hit.iter().map(|it| it.lc).max().unwrap() as f32,
                rc: hit.iter().map(|it| it.rc).max().unwrap() as f32,
                cc: hit.iter().map(|it| it.cc).max().unwrap() as f32,
                snap: vote(&hit.iter().map(|it| it.snap).collect::<Vec<_>>()).unwrap_or(' '),
                block: vote(&hit.iter().map(|it| it.block).collect::<Vec<_>>()).unwrap_or(0) as f32,
                leaf: vote(&lv).map_or(-1.0, |l| l as f32),
            })
        })
        .collect()
}

/// Run the model on one page. A page whose text mostly runs in one rotated direction (a table
/// set sideways) is turned upright first: units, ruling lines and the page image all go into that
/// reading frame, which is how the model saw tables in training, and every box it returns comes
/// back to the page. Left as is, the units' reading-frame geometry and the sideways render
/// disagree and the model finds a fragment of the table.
pub fn run_page(
    net: &net::TableNet,
    layout_net: Option<&net::TableNet>,
    input: &PageInput,
    sig: Option<&crate::projection::ProjSignals>,
    opt: &decode::DecodeOptions,
) -> PageModel {
    let Some(q) = main_rotation(input) else {
        return run_page_framed(net, layout_net, input, sig, opt);
    };
    let (w, h) = input.wh;
    let (rules, img) = {
        let deferred = input.raster();
        (
            input.rules.clone().or(deferred.0),
            input.img.clone().or(deferred.1),
        )
    };
    let upright = PageInput {
        units: input
            .units
            .iter()
            .map(|u| units::Unit {
                pbox: units::to_frame(u.pbox, q, w, h),
                ..u.clone()
            })
            .collect(),
        wh: if q % 2 == 1 { (h, w) } else { (w, h) },
        rules: rules.map(|r| rotate_rules(&r, q, w, h)),
        ocr: input.ocr,
        img: img.map(|im| rotate_image(&im, q)),
        raw: None,
    };
    let mut pm = run_page_framed(net, layout_net, &upright, sig, opt);
    let back = |r: &mut crate::types::Rect| {
        let b = units::from_frame(
            [
                r.x as f64,
                r.y as f64,
                (r.x + r.width) as f64,
                (r.y + r.height) as f64,
            ],
            q,
            w,
            h,
        );
        *r = crate::types::Rect {
            x: b[0] as f32,
            y: b[1] as f32,
            width: (b[2] - b[0]) as f32,
            height: (b[3] - b[1]) as f32,
        };
    };
    for t in &mut pm.tables {
        back(&mut t.bbox);
        for c in &mut t.grid.cells {
            c.bx = units::from_frame(c.bx, q, w, h);
        }
    }
    for c in &mut pm.classes {
        back(&mut c.bbox);
    }
    for b in &mut pm.blocks {
        back(&mut b.bbox);
    }
    pm
}

/// The rotated reading direction (1..3) carrying at least 60% of a text-layer page's
/// characters, if any.
fn main_rotation(input: &PageInput) -> Option<u8> {
    if input.ocr {
        return None;
    }
    let mut by_q = [0usize; 4];
    for u in &input.units {
        by_q[(u.q & 3) as usize] += u.text.chars().filter(|c| !c.is_whitespace()).count();
    }
    let total: usize = by_q.iter().sum();
    (1..4u8).find(|&q| total > 0 && by_q[q as usize] * 10 >= total * 6)
}

/// Ruling lines in reading direction `q`'s frame: each segment's box goes through
/// [`units::to_frame`], and a quarter turn swaps horizontal and vertical.
fn rotate_rules(r: &features::Rules, q: u8, w: f64, h: f64) -> features::Rules {
    let mut out = features::Rules::default();
    let segs =
        r.h.iter()
            .map(|s| [s[1], s[0], s[2], s[0]])
            .chain(r.v.iter().map(|s| [s[0], s[1], s[0], s[2]]));
    for [x0, y0, x1, y1] in segs {
        let b = units::to_frame([x0 as f64, y0 as f64, x1 as f64, y1 as f64], q, w, h);
        let (b0, b1, b2, b3) = (b[0] as f32, b[1] as f32, b[2] as f32, b[3] as f32);
        if (b3 - b1).abs() <= (b2 - b0).abs() {
            out.h.push([(b1 + b3) / 2.0, b0.min(b2), b0.max(b2)]);
        } else {
            out.v.push([(b0 + b2) / 2.0, b1.min(b3), b1.max(b3)]);
        }
    }
    out
}

/// The image-branch page turned into reading direction `q`'s frame (the pixel form of
/// [`units::to_frame`]: q = 1 maps (x, y) to (h - 1 - y, x)).
fn rotate_image(im: &features::PageImage, q: u8) -> features::PageImage {
    let (w, h) = (im.w, im.h);
    let (nw, nh) = if q % 2 == 1 { (h, w) } else { (w, h) };
    let mut px = vec![255u8; nw * nh];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match q {
                1 => (h - 1 - y, x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            px[ny * nw + nx] = im.px[y * w + x];
        }
    }
    features::PageImage {
        w: nw,
        h: nh,
        px,
        k: im.k,
    }
}

/// Refine an unruled table's cell spans (`rowspan`/`colspan`) and `head_rows` using `TableNet`'s
/// embedded 2D axial grid head (`tn14_axial`). Keeps `decode_grid`'s row/col bands, places each
/// unit into its center `(r, c)` slot (matching training), predicts `(merge_r, merge_d, hdr)`,
/// and applies greedy strictly-rectangular merging.
fn refine_grid_axial(
    net: &net::TableNet,
    logits: &net::Logits,
    units: &[decode::DUnit],
    group: &[usize],
    grid: &decode::Grid,
) -> Option<decode::Grid> {
    let n_rows = grid.n_rows;
    let n_cols = grid.n_cols;
    let d = net.cfg.d;
    if n_rows < 2 || n_cols < 2 || n_rows > 110 || n_cols > 48 || logits.x.len() < logits.n * d {
        return None;
    }
    let (mut tx0, mut ty0, mut tx1, mut ty1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &i in group {
        let b = units[i].bx;
        tx0 = tx0.min(b[0]);
        ty0 = ty0.min(b[1]);
        tx1 = tx1.max(b[2]);
        ty1 = ty1.max(b[3]);
    }
    let tw = (tx1 - tx0).max(1.0);
    let th = (ty1 - ty0).max(1.0);
    let nx = |v: f64| ((v - tx0) / tw).clamp(0.0, 1.0) as f32;
    let ny = |v: f64| ((v - ty0) / th).clamp(0.0, 1.0) as f32;

    let mut row_lo = vec![f32::INFINITY; n_rows];
    let mut row_hi = vec![f32::NEG_INFINITY; n_rows];
    let mut col_lo = vec![f32::INFINITY; n_cols];
    let mut col_hi = vec![f32::NEG_INFINITY; n_cols];
    for c in &grid.cells {
        if c.r0 == c.r1 && c.r0 < n_rows {
            row_lo[c.r0] = row_lo[c.r0].min(ny(c.bx[1]));
            row_hi[c.r0] = row_hi[c.r0].max(ny(c.bx[3]));
        }
        if c.c0 == c.c1 && c.c0 < n_cols {
            col_lo[c.c0] = col_lo[c.c0].min(nx(c.bx[0]));
            col_hi[c.c0] = col_hi[c.c0].max(nx(c.bx[2]));
        }
    }
    let fill_bands = |lo: &mut [f32], hi: &mut [f32]| {
        let n = lo.len();
        let valid: Vec<usize> = (0..n)
            .filter(|&k| lo[k].is_finite() && hi[k].is_finite() && hi[k] > lo[k])
            .collect();
        if valid.is_empty() {
            for k in 0..n {
                lo[k] = k as f32 / n as f32;
                hi[k] = (k + 1) as f32 / n as f32;
            }
            return;
        }
        for k in 0..n {
            if lo[k].is_finite() && hi[k].is_finite() && hi[k] > lo[k] {
                continue;
            }
            let lt = valid.iter().copied().rev().find(|&j| j < k);
            let rt = valid.iter().copied().find(|&j| j > k);
            let (c, h) = match (lt, rt) {
                (Some(li), Some(ri)) => {
                    let t = (k - li) as f32 / (ri - li) as f32;
                    let c = (1.0 - t) * 0.5 * (lo[li] + hi[li]) + t * 0.5 * (lo[ri] + hi[ri]);
                    let h = 0.5 * ((hi[li] - lo[li]) + (hi[ri] - lo[ri]));
                    (c, h)
                }
                (Some(li), None) => {
                    let h = hi[li] - lo[li];
                    (hi[li] + (k - li) as f32 * h - 0.5 * h, h)
                }
                (None, Some(ri)) => {
                    let h = hi[ri] - lo[ri];
                    (lo[ri] - (ri - k) as f32 * h + 0.5 * h, h)
                }
                (None, None) => (0.5, 1.0 / n as f32),
            };
            lo[k] = (c - 0.45 * h).clamp(0.0, 1.0);
            hi[k] = (c + 0.45 * h).clamp((lo[k] + 1e-3).min(1.0), 1.0);
        }
        for k in 0..(n - 1) {
            if hi[k] > lo[k + 1] {
                let m = 0.5 * (hi[k] + lo[k + 1]);
                hi[k] = (lo[k] + 1e-4).max(m);
                lo[k + 1] = (hi[k + 1] - 1e-4).min(m);
            }
        }
    };
    fill_bands(&mut row_lo, &mut row_hi);
    fill_bands(&mut col_lo, &mut col_hi);

    let row_mid: Vec<f32> = (0..n_rows).map(|r| 0.5 * (row_lo[r] + row_hi[r])).collect();
    let col_mid: Vec<f32> = (0..n_cols).map(|c| 0.5 * (col_lo[c] + col_hi[c])).collect();

    let cell_dim = d + 7;
    let total = n_rows * n_cols;
    let mut grid_feats = vec![0f32; total * cell_dim];
    let mut cnt = vec![0u32; total];
    for &ui in group {
        let b = units[ui].bx;
        let ux = nx(0.5 * (b[0] + b[2]));
        let uy = ny(0.5 * (b[1] + b[3]));
        let r = (0..n_rows)
            .min_by(|&a, &b| (row_mid[a] - uy).abs().total_cmp(&(row_mid[b] - uy).abs()))
            .unwrap_or(0);
        let c = (0..n_cols)
            .min_by(|&a, &b| (col_mid[a] - ux).abs().total_cmp(&(col_mid[b] - ux).abs()))
            .unwrap_or(0);
        let slot = r * n_cols + c;
        let dst = &mut grid_feats[slot * cell_dim..slot * cell_dim + d];
        let src = &logits.x[ui * d..(ui + 1) * d];
        for k in 0..d {
            dst[k] += src[k];
        }
        cnt[slot] += 1;
    }
    for r in 0..n_rows {
        for c in 0..n_cols {
            let slot = r * n_cols + c;
            let dst = &mut grid_feats[slot * cell_dim..(slot + 1) * cell_dim];
            if cnt[slot] > 0 {
                let inv = 1.0 / cnt[slot] as f32;
                for v in &mut dst[..d] {
                    *v *= inv;
                }
                dst[d] = 1.0;
            }
            dst[d + 1] = col_lo[c];
            dst[d + 2] = row_lo[r];
            dst[d + 3] = col_hi[c];
            dst[d + 4] = row_hi[r];
            dst[d + 5] = col_hi[c] - col_lo[c];
            dst[d + 6] = row_hi[r] - row_lo[r];
        }
    }

    let (merge_r, merge_d, hdr) = net.axial_grid(&grid_feats, n_rows, n_cols)?;

    // Map each non-empty decode_grid cell to its single (r, c) slot: exact when r0==r1/c0==c1,
    // and nearest band center within [r0..=r1] x [c0..=c1] when decode_grid already spanned it.
    let cell_slots: Vec<Option<(usize, usize)>> = grid
        .cells
        .iter()
        .map(|cell| {
            if cell.text.trim().is_empty() {
                return None;
            }
            let r_lo = cell.r0.min(n_rows - 1);
            let r_hi = cell.r1.min(n_rows - 1).max(r_lo);
            let c_lo = cell.c0.min(n_cols - 1);
            let c_hi = cell.c1.min(n_cols - 1).max(c_lo);
            let sr = if r_lo == r_hi {
                r_lo
            } else {
                let uy = ny(0.5 * (cell.bx[1] + cell.bx[3]));
                (r_lo..=r_hi)
                    .min_by(|&a, &b| (row_mid[a] - uy).abs().total_cmp(&(row_mid[b] - uy).abs()))
                    .unwrap_or(r_lo)
            };
            let sc = if c_lo == c_hi {
                c_lo
            } else {
                let ux = nx(0.5 * (cell.bx[0] + cell.bx[2]));
                (c_lo..=c_hi)
                    .min_by(|&a, &b| (col_mid[a] - ux).abs().total_cmp(&(col_mid[b] - ux).abs()))
                    .unwrap_or(c_lo)
            };
            Some((sr, sc))
        })
        .collect();

    let merge_r_th: f32 = std::env::var("LITEPARSE_AXIAL_MR_TH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3.0);
    let merge_d_th: f32 = std::env::var("LITEPARSE_AXIAL_MD_TH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(99.0);
    let body_merge: bool = std::env::var("LITEPARSE_AXIAL_BODY")
        .map(|v| v != "0")
        .unwrap_or(true);
    let hdr_mode = std::env::var("LITEPARSE_AXIAL_HDR").unwrap_or_else(|_| "keep".into());
    let preserve_spans: bool = std::env::var("LITEPARSE_AXIAL_PRESERVE")
        .map(|v| v != "0")
        .unwrap_or(true);

    // Compute candidate header rows first so header-only gating can use them
    let mut ax_head_rows = Vec::new();
    for r in 0..n_rows {
        let n_hdr = (0..n_cols).filter(|&c| hdr[r * n_cols + c] > 0.0).count();
        if n_hdr * 2 >= n_cols {
            ax_head_rows.push(r);
        }
    }
    let head_rows: Vec<usize> = match hdr_mode.as_str() {
        "keep" => grid.head_rows.clone(),
        "union" => {
            let mut u = grid.head_rows.clone();
            for &r in &ax_head_rows {
                if !u.contains(&r) {
                    u.push(r);
                }
            }
            u.sort_unstable();
            u
        }
        _ => ax_head_rows,
    };
    let max_hdr_row = head_rows.iter().copied().max();

    let mut owner: Vec<usize> = (0..total).collect();
    let mut comps: Vec<(usize, usize, usize, usize, usize)> = (0..total)
        .map(|idx| {
            let r = idx / n_cols;
            let c = idx % n_cols;
            (r, r, c, c, 1)
        })
        .collect();
    let mut comp_occ = vec![false; total];
    if preserve_spans {
        // Seed comps from decode_grid existing spans (in body rows, or everywhere)
        for (ci, slot) in cell_slots.iter().enumerate() {
            let Some((sr, sc)) = slot else {
                continue;
            };
            let cell = &grid.cells[ci];
            let r0 = cell.r0.min(n_rows - 1);
            let r1 = cell.r1.min(n_rows - 1).max(r0);
            let c0 = cell.c0.min(n_cols - 1);
            let c1 = cell.c1.min(n_cols - 1).max(c0);
            if r0 == r1 && c0 == c1 {
                comp_occ[sr * n_cols + sc] = true;
                continue;
            }
            // Only preserve if all slots in rect are still singleton unowned
            let mut ok = true;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    let idx = r * n_cols + c;
                    if owner[idx] != idx || comp_occ[idx] {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok {
                let root = r0 * n_cols + c0;
                comps[root] = (r0, r1, c0, c1, (r1 - r0 + 1) * (c1 - c0 + 1));
                comp_occ[root] = true;
                for r in r0..=r1 {
                    for c in c0..=c1 {
                        let idx = r * n_cols + c;
                        if idx != root {
                            owner[idx] = root;
                            comps[idx].4 = 0;
                        }
                    }
                }
            } else {
                comp_occ[sr * n_cols + sc] = true;
            }
        }
    } else {
        for slot in cell_slots.iter().flatten() {
            comp_occ[slot.0 * n_cols + slot.1] = true;
        }
    }

    let is_hdr_row = |r: usize| max_hdr_row.is_some_and(|m| r <= m);
    let mut edges: Vec<(f32, usize, usize)> = Vec::new();
    for r in 0..n_rows {
        if !body_merge && !is_hdr_row(r) {
            continue;
        }
        for c in 0..(n_cols - 1) {
            let w = merge_r[r * (n_cols - 1) + c];
            if w > merge_r_th {
                edges.push((w, r * n_cols + c, r * n_cols + c + 1));
            }
        }
    }
    for r in 0..(n_rows - 1) {
        if !body_merge && !(is_hdr_row(r) && is_hdr_row(r + 1)) {
            continue;
        }
        for c in 0..n_cols {
            let w = merge_d[r * n_cols + c];
            if w > merge_d_th {
                edges.push((w, r * n_cols + c, (r + 1) * n_cols + c));
            }
        }
    }
    edges.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, a, b) in edges {
        let ca = owner[a];
        let cb = owner[b];
        if ca == cb || (comp_occ[ca] && comp_occ[cb]) {
            continue;
        }
        let (ar0, ar1, ac0, ac1, an) = comps[ca];
        let (br0, br1, bc0, bc1, bn) = comps[cb];
        let same_rows = ar0 == br0 && ar1 == br1 && (ac1 + 1 == bc0 || bc1 + 1 == ac0);
        let same_cols = ac0 == bc0 && ac1 == bc1 && (ar1 + 1 == br0 || br1 + 1 == ar0);
        if !same_rows && !same_cols {
            continue;
        }
        comps[ca] = (
            ar0.min(br0),
            ar1.max(br1),
            ac0.min(bc0),
            ac1.max(bc1),
            an + bn,
        );
        comp_occ[ca] = comp_occ[ca] || comp_occ[cb];
        comps[cb].4 = 0;
        for r in br0..=br1 {
            for c in bc0..=bc1 {
                owner[r * n_cols + c] = ca;
            }
        }
    }

    // Preserve decode_grid's exact cell->slot assignment (avoiding Euclidean re-bucketing drift)
    // and collect cells into their merged rectangular components.
    let mut comp_to_idx: Vec<usize> = vec![usize::MAX; total];
    let mut rect_cells: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (cid, &(r0, r1, c0, c1, sz)) in comps.iter().enumerate() {
        if sz > 0 {
            comp_to_idx[cid] = rect_cells.len();
            rect_cells.push((r0, r1, c0, c1));
        }
    }
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); rect_cells.len()];
    for (ci, slot) in cell_slots.iter().enumerate() {
        let Some((sr, sc)) = slot else {
            continue;
        };
        let cid = owner[sr * n_cols + sc];
        let bi = comp_to_idx[cid];
        if bi < buckets.len() {
            buckets[bi].push(ci);
        }
    }

    let mut cells = Vec::with_capacity(rect_cells.len());
    for ((r0, r1, c0, c1), cis) in rect_cells.into_iter().zip(buckets) {
        if cis.is_empty() {
            continue;
        }
        if cis.len() == 1 {
            let src = &grid.cells[cis[0]];
            cells.push(decode::GridCell {
                r0,
                c0,
                r1,
                c1,
                text: src.text.clone(),
                bx: src.bx,
            });
            continue;
        }
        let boxes: Vec<[f64; 4]> = cis.iter().map(|&i| grid.cells[i].bx).collect();
        let text = decode::reading_order(&boxes)
            .into_iter()
            .map(|k| grid.cells[cis[k]].text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut bx = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for &i in &cis {
            let p = grid.cells[i].bx;
            bx = [
                bx[0].min(p[0]),
                bx[1].min(p[1]),
                bx[2].max(p[2]),
                bx[3].max(p[3]),
            ];
        }
        cells.push(decode::GridCell {
            r0,
            c0,
            r1,
            c1,
            text,
            bx,
        });
    }
    cells.sort_by_key(|c| (c.r0, c.c0));

    Some(decode::Grid {
        cells,
        head_rows,
        n_rows,
        n_cols,
    })
}

/// The page's tables: features, model, decoding.
fn run_page_framed(
    net: &net::TableNet,
    layout_net: Option<&net::TableNet>,
    input: &PageInput,
    sig: Option<&crate::projection::ProjSignals>,
    opt: &decode::DecodeOptions,
) -> PageModel {
    let (units, proj): (std::borrow::Cow<[units::Unit]>, Vec<Option<features::Proj>>) = if input.ocr
    {
        let Some(s) = sig else {
            return PageModel::default();
        };
        let (us, proj) = ocr_units(input, s);
        (us.into(), proj)
    } else {
        let proj = match sig {
            Some(s) => join_signals(input, s),
            None => vec![None; input.units.len()],
        };
        (input.units.as_slice().into(), proj)
    };
    let n = units.len();
    if !(2..=MAX_UNITS).contains(&n)
        || units.iter().map(|u| u.text.chars().count()).sum::<usize>() < 20
    {
        return PageModel::default();
    }
    let f32x4 = |b: [f64; 4]| [b[0] as f32, b[1] as f32, b[2] as f32, b[3] as f32];
    let fu: Vec<features::FUnit> = units
        .iter()
        .zip(proj)
        .map(|(u, p)| features::FUnit {
            bx: f32x4(u.bx),
            pbox: f32x4(u.pbox),
            text: u.text.clone(),
            h: u.h as f32,
            bold: u.bold,
            proj: p,
        })
        .collect();
    let wh = (input.wh.0 as f32, input.wh.1 as f32);
    let deferred = input.raster();
    let rules = input.rules.as_ref().or(deferred.0.as_ref());
    let page_img = input.img.as_ref().or(deferred.1.as_ref());
    let feats = features::unit_features_ex(&fu, wh, rules, net.cfg.text_feats);
    let pairf = match rules {
        Some(r) => features::pair_rule_features(&fu.iter().map(|u| u.pbox).collect::<Vec<_>>(), r),
        None => vec![0f32; n * n * 2],
    };
    let img = page_img
        .filter(|_| net.has_img() || layout_net.is_some_and(|l| l.has_img()))
        .map(|im| {
            im.input_with_side(
                &fu.iter().map(|u| u.pbox).collect::<Vec<_>>(),
                net.img_side(),
            )
        });
    let mut logits = net.forward(&feats, &pairf, n, img.as_ref());
    let minor: Vec<bool> = units.iter().map(|u| u.minor).collect();
    mask_minor(&mut logits, &minor);
    let du: Vec<decode::DUnit> = units
        .iter()
        .map(|u| decode::DUnit {
            bx: u.bx,
            text: u.text.clone(),
            h: u.h,
        })
        .collect();
    let mut out = Vec::new();
    for g in decode::decode_tables(&du, &logits, opt) {
        let g: Vec<usize> = g.into_iter().filter(|&i| !minor[i]).collect();
        if g.len() < 2 {
            continue;
        }
        let mut grid = decode::decode_grid(&du, &g, &logits, opt);
        // rules are in page points, cell boxes in the reading frame: the same on upright text
        let mut ruled = false;
        if let Some(r) = rules.filter(|_| g.iter().all(|&i| units[i].q == 0)) {
            let words: Vec<&[(f64, f64, String)]> =
                units.iter().map(|u| u.words.as_slice()).collect();
            match grid.lattice(&r.h, &r.v, &du, &words, &g) {
                Some(l) => {
                    grid = l;
                    ruled = true;
                }
                None => grid.merge_unruled_rows(&r.h),
            }
        }
        // When the model carries the embedded 2D axial grid head (`tn14_axial`), refine cell
        // spans (`rowspan`/`colspan`) and header rows on unruled tables using the full 2D grid.
        if !ruled
            && net.has_axial()
            && grid.n_rows >= 2
            && grid.n_cols >= 2
            && let Some(refined) = refine_grid_axial(net, &logits, &du, &g, &grid)
        {
            grid = refined;
        }
        // one column is a list or a stack of lines, not a table (seen on OCR pages: a
        // signature block's lines grouped into a 1-wide grid); tables of contents, charts and
        // multi-column prose read as grids are no tables either
        // (a grid drawn in ruling lines is no table of contents)
        if grid.n_cols < 2 || (!ruled && grid.is_toc()) || grid.is_chart() || grid.is_prose() {
            continue;
        }
        let mut g = g;
        if g.iter().all(|&i| units[i].q == 0) {
            g.extend(grid.place_rotated(&units, &minor));
            // OCR text inside the table on a page with a text layer (outline / picture columns)
            if let Some(s) = sig.filter(|_| !input.ocr) {
                let (sx, sy) = (
                    input.wh.0 / s.width.max(1.0) as f64,
                    input.wh.1 / s.height.max(1.0) as f64,
                );
                let t = grid
                    .cells
                    .iter()
                    .filter(|c| !c.text.trim().is_empty())
                    .fold(
                        [
                            f64::INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::NEG_INFINITY,
                        ],
                        |a, c| {
                            [
                                a[0].min(c.bx[0]),
                                a[1].min(c.bx[1]),
                                a[2].max(c.bx[2]),
                                a[3].max(c.bx[3]),
                            ]
                        },
                    );
                let items: Vec<([f64; 4], String)> = s
                    .items
                    .iter()
                    .filter(|it| it.ocr && !it.text.trim().is_empty())
                    .map(|it| {
                        let [x, y, w, h] = it.bx;
                        (
                            [
                                x as f64 * sx,
                                y as f64 * sy,
                                (x + w) as f64 * sx,
                                (y + h) as f64 * sy,
                            ],
                            it.text.clone(),
                        )
                    })
                    .filter(|(b, _)| {
                        let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
                        t[0] <= cx && cx <= t[2] && t[1] <= cy && cy <= t[3]
                    })
                    .collect();
                if !items.is_empty() {
                    grid.place_ocr(&items);
                }
            }
        }
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for &i in &g {
            let p = units[i].pbox;
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[2]),
                b[3].max(p[3]),
            ];
        }
        let bbox = crate::types::Rect {
            x: b[0] as f32,
            y: b[1] as f32,
            width: (b[2] - b[0]) as f32,
            height: (b[3] - b[1]) as f32,
        };
        out.push(ModelTable { bbox, grid });
    }
    // block classes: from the layout model when one is given (same units and features), else
    // from the table model's own class head (a joint model)
    let layout_logits = layout_net
        .filter(|l| l.feat_dim == net.feat_dim)
        .map(|l| l.forward(&feats, &pairf, n, img.as_ref()));
    let cl = layout_logits.as_ref().unwrap_or(&logits);
    let mut classes = Vec::new();
    if cl.n_cls > 0 {
        let c = cl.n_cls;
        for (i, u) in units.iter().enumerate() {
            if u.minor {
                continue;
            }
            let z = &cl.cls[i * c..(i + 1) * c];
            let m = z.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let e: Vec<f32> = z.iter().map(|v| (v - m).exp()).collect();
            let sum: f32 = e.iter().sum();
            let p = u.pbox;
            classes.push(UnitClass {
                bbox: crate::types::Rect {
                    x: p[0] as f32,
                    y: p[1] as f32,
                    width: (p[2] - p[0]) as f32,
                    height: (p[3] - p[1]) as f32,
                },
                chars: u.text.chars().count(),
                probs: e.iter().map(|v| v / sum).collect(),
            });
        }
    }
    let mut blocks = Vec::new();
    let mut block_units: Vec<Vec<usize>> = Vec::new();
    if cl.n_pair == 5 && cl.n_cls > 0 && layout_net.is_none() {
        let keep: Vec<usize> = (0..n).filter(|&i| !units[i].minor).collect();
        let c = cl.n_cls;
        for g in block_groups(cl, &keep) {
            let class = pick_block_class(&g, &units, &cl.cls, c, 0);
            // Groups split at wide horizontal gaps: running headers and footers are rows of
            // separate items (page number, title, section tabs) that the same_block head joins
            // into one page-wide block, and side-by-side text blocks get joined the same way;
            // also at paragraph breaks and heading / body changes.
            let parts: Vec<Vec<usize>> = split_at_gaps(&g, &units)
                .into_iter()
                .flat_map(|part| split_paragraphs(&part, &units, &cl.cls, c))
                .collect();
            for g in parts {
                // each part takes its own class
                let class = pick_block_class(&g, &units, &cl.cls, c, class);
                let boxes: Vec<[f64; 4]> = g.iter().map(|&i| units[i].bx).collect();
                let text = decode::reading_order(&boxes)
                    .into_iter()
                    .map(|k| units[g[k]].text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut b = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                for &i in &g {
                    let p = units[i].pbox;
                    b = [
                        b[0].min(p[0]),
                        b[1].min(p[1]),
                        b[2].max(p[2]),
                        b[3].max(p[3]),
                    ];
                }
                blocks.push(ModelBlock {
                    bbox: crate::types::Rect {
                        x: b[0] as f32,
                        y: b[1] as f32,
                        width: (b[2] - b[0]) as f32,
                        height: (b[3] - b[1]) as f32,
                    },
                    class,
                    text,
                    prec: Vec::new(),
                });
                block_units.push(g);
            }
        }
        // Pairwise reading-order preference between blocks (mean antisymmetric order logit over
        // their unit pairs: > 0 means block `a` precedes block `b`).
        if !cl.order.is_empty() && blocks.len() > 1 {
            let nb = blocks.len();
            let mut prec = vec![vec![0f32; nb]; nb];
            for a in 0..nb {
                for b in (a + 1)..nb {
                    let mut s = 0f32;
                    let mut k = 0usize;
                    for &i in &block_units[a] {
                        for &j in &block_units[b] {
                            s += (cl.order(i, j) - cl.order(j, i)) * 0.5;
                            k += 1;
                        }
                    }
                    if k > 0 {
                        let m = s / k as f32;
                        prec[a][b] = m;
                        prec[b][a] = -m;
                    }
                }
            }
            for (a, p) in prec.into_iter().enumerate() {
                blocks[a].prec = p;
            }
        }
    }
    PageModel {
        tables: out,
        classes,
        blocks,
    }
}

impl decode::Grid {
    /// A table of contents: at most three columns, and most rows end in a page number (arabic or
    /// roman) with the arabic ones non-decreasing down the table. Rendered as text, not a table.
    pub fn is_toc(&self) -> bool {
        if self.n_cols > 3 {
            return false;
        }
        let mut rows: Vec<Vec<(usize, &str)>> = vec![Vec::new(); self.n_rows];
        for c in &self.cells {
            let t = c.text.trim();
            if !t.is_empty() {
                rows[c.r0].push((c.c0, t));
            }
        }
        let rows: Vec<_> = rows.into_iter().filter(|r| !r.is_empty()).collect();
        let mut hits = 0;
        let mut arabic = Vec::new();
        for r in &rows {
            let last = r.iter().max_by_key(|(q, _)| *q).unwrap().1;
            let roman = last.len() <= 7 && last.chars().all(|ch| "ivxlcdmIVXLCDM".contains(ch));
            let num = last.len() <= 4 && last.chars().all(|ch| ch.is_ascii_digit());
            if r.len() >= 2 && (roman || num) {
                hits += 1;
                if num {
                    arabic.push(last.parse::<u32>().unwrap_or(0));
                }
            }
        }
        let rising = arabic.windows(2).filter(|w| w[1] < w[0]).count() <= arabic.len() / 10;
        hits >= 3 && hits * 5 >= rows.len() * 3 && rising
    }

    /// Multi-column prose read as a table: long, mostly non-numeric cells whose text runs on
    /// down each column, a cell that doesn't end a sentence followed by one that starts
    /// lowercase ("calendar 2024, more than 70%" / "will be from recycled content"). A real
    /// table's cells are independent, so its columns rarely flow even when one column is long.
    pub fn is_prose(&self) -> bool {
        let words = |t: &str| t.split_whitespace().count();
        let cells: Vec<&decode::GridCell> = self
            .cells
            .iter()
            .filter(|c| !c.text.trim().is_empty())
            .collect();
        if cells.len() < 6 {
            return false;
        }
        let mut wc: Vec<usize> = cells.iter().map(|c| words(&c.text)).collect();
        wc.sort_unstable();
        if wc[wc.len() / 2] < 4 {
            return false;
        }
        let numeric = cells
            .iter()
            .filter(|c| words(&c.text) <= 3 && c.text.chars().any(|ch| ch.is_ascii_digit()))
            .count();
        if numeric * 10 >= cells.len() * 3 {
            return false;
        }
        let mut cols: std::collections::BTreeMap<usize, Vec<&decode::GridCell>> =
            Default::default();
        for c in &cells {
            if c.c0 == c.c1 {
                cols.entry(c.c0).or_default().push(c);
            }
        }
        let (mut pairs, mut flow) = (0usize, 0usize);
        for col in cols.values_mut() {
            col.sort_by_key(|c| c.r0);
            for w in col.windows(2) {
                if w[1].r0 > w[0].r1 + 2 {
                    continue; // not adjacent: more than one empty row between them
                }
                pairs += 1;
                let up = w[0].text.trim_end();
                let open = !up.ends_with(['.', '!', '?', ':', ';']);
                let lower = w[1]
                    .text
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_lowercase());
                flow += (open && lower) as usize;
            }
        }
        pairs >= 3 && flow * 10 >= pairs * 4
    }

    /// A chart read as a table: a sparse, mostly numeric grid with an axis - some column holding
    /// at least three lone numbers in an evenly stepped, monotonic run (the tick labels).
    pub fn is_chart(&self) -> bool {
        let slots = self.n_rows * self.n_cols;
        if slots == 0 {
            return false;
        }
        let parse = |t: &str| -> Option<f64> {
            let t = t.trim().trim_end_matches('%').replace(',', "");
            if t.is_empty()
                || !t
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == '-' || ch == '+')
            {
                return None;
            }
            t.parse::<f64>().ok()
        };
        let (mut filled, mut nonempty, mut numeric) = (0, 0, 0);
        let mut cols: std::collections::BTreeMap<usize, Vec<(usize, f64)>> = Default::default();
        let mut flow: Vec<((usize, usize), f64)> = Vec::new();
        for c in &self.cells {
            if c.text.trim().is_empty() {
                continue;
            }
            nonempty += 1;
            filled += (c.r1 - c.r0 + 1) * (c.c1 - c.c0 + 1);
            if let Some(v) = parse(&c.text) {
                numeric += 1;
                if c.c0 == c.c1 {
                    cols.entry(c.c0).or_default().push((c.r0, v));
                }
                flow.push(((c.r0, c.c0), v));
            }
        }
        if filled * 2 >= slots || numeric * 2 < nonempty {
            return false;
        }
        let stepped = |vs: &[f64]| {
            vs.len() >= 3 && {
                let d: Vec<f64> = vs.windows(2).map(|w| w[1] - w[0]).collect();
                d[0] != 0.0
                    && d.iter()
                        .all(|&x| (x - d[0]).abs() <= 1e-6 * d[0].abs().max(1.0))
            }
        };
        // a column of ticks (y axis), or every number on the grid in reading order (an x axis of
        // years strewn diagonally, one per row)
        flow.sort_by_key(|&(rc, _)| rc);
        let all: Vec<f64> = flow.iter().map(|&(_, v)| v).collect();
        stepped(&all)
            || cols.values_mut().any(|vs| {
                vs.sort_by_key(|&(r, _)| r);
                stepped(&vs.iter().map(|&(_, v)| v).collect::<Vec<_>>())
            })
    }

    /// As LiteParse's `MergedTable` rows: covered slots omitted, empty slots as empty cells; the
    /// header is the run of header rows at the top (MergedTable heads only leading rows).
    pub fn to_span_rows(&self) -> (Vec<Vec<crate::markdown_layout::SpanCell>>, usize) {
        use crate::markdown_layout::SpanCell;
        let mut at = std::collections::HashMap::new();
        let mut taken = std::collections::HashSet::new();
        for (k, c) in self.cells.iter().enumerate() {
            at.insert((c.r0, c.c0), k);
            for r in c.r0..=c.r1 {
                for q in c.c0..=c.c1 {
                    taken.insert((r, q));
                }
            }
        }
        let mut rows = Vec::with_capacity(self.n_rows);
        for r in 0..self.n_rows {
            let mut row = Vec::new();
            let mut q = 0;
            while q < self.n_cols {
                if let Some(&k) = at.get(&(r, q)) {
                    let c = &self.cells[k];
                    let b = c.bx;
                    row.push(SpanCell {
                        text: c.text.clone(),
                        colspan: (c.c1 - q + 1) as u16,
                        rowspan: (c.r1 - r + 1) as u16,
                        bbox: Some(crate::types::Rect {
                            x: b[0] as f32,
                            y: b[1] as f32,
                            width: (b[2] - b[0]) as f32,
                            height: (b[3] - b[1]) as f32,
                        }),
                        text_item_indices: Vec::new(),
                    });
                    q = c.c1 + 1;
                } else if taken.contains(&(r, q)) {
                    q += 1;
                } else {
                    row.push(SpanCell {
                        text: String::new(),
                        colspan: 1,
                        rowspan: 1,
                        bbox: None,
                        text_item_indices: Vec::new(),
                    });
                    q += 1;
                }
            }
            rows.push(row);
        }
        let header_rows = (0..self.n_rows)
            .take_while(|r| self.head_rows.contains(r))
            .count();
        (rows, header_rows)
    }
}

/// The model from its weights (`tablenet.bin`), for callers without a model path (WASM). Each
/// call parses and keeps one model for the life of the process; load it once and reuse it.
pub fn load_bytes(bytes: &[u8]) -> Result<&'static net::TableNet, String> {
    Ok(Box::leak(Box::new(net::TableNet::from_bytes(bytes)?)))
}

/// The model from its ONNX export (`tablenet.onnx`, plus `tablenet_axial.bin` when the package
/// ships it), run on tract: WebAssembly, for packages that ship LayoutNet as ONNX only. Like
/// [`load_bytes`], each call keeps one model for the life of the process.
#[cfg(any(
    all(feature = "ocria-nano-wasm", target_arch = "wasm32"),
    feature = "ocria-tract"
))]
pub fn load_onnx_bytes(
    onnx: &[u8],
    axial: Option<&[u8]>,
) -> Result<&'static net::TableNet, String> {
    Ok(Box::leak(Box::new(net::TableNet::from_onnx_bytes(
        onnx, axial,
    )?)))
}

/// The model, loaded and cached per path on first use.
///
/// Invalid or unreadable paths return `None` without caching or poisoning
/// subsequent calls with a valid model path.
pub fn load(path: &std::path::Path) -> Option<&'static net::TableNet> {
    if path.as_os_str().is_empty() {
        return None;
    }

    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, &'static net::TableNet>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(&net) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Some(net);
    }

    let net = load_from_path(path)?;

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let leaked = *guard.entry(key).or_insert_with(|| Box::leak(Box::new(net)));
    Some(leaked)
}

fn load_from_path(path: &std::path::Path) -> Option<net::TableNet> {
    // a package that ships LayoutNet as ONNX only (see models::installed_table_model); an
    // older package's ONNX export has no header, but the `.bin` beside it does
    let mut path = path.to_path_buf();
    if path.extension().is_some_and(|e| e == "onnx") {
        #[cfg(feature = "ocria-nano")]
        if let Some(net) = net::TableNet::from_onnx(&path, path.parent()?) {
            return Some(net);
        }
        path.set_extension("bin");
    }
    let bytes = std::fs::read(&path).ok()?;
    #[allow(unused_mut)]
    let mut net = net::TableNet::from_bytes(&bytes).ok()?;
    // The ONNX export of the same model, shipped next to it in the model package, runs through
    // ONNX Runtime: 1.4-2x faster than the Rust kernels on x86 Linux. Not on macOS, where the
    // Rust path's matrix products go through Accelerate and beat ONNX Runtime (~1.6x).
    #[cfg(all(feature = "ocria-nano", not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        net.attach_onnx(&path.with_extension("onnx"), dir);
    }
    Some(net)
}

#[cfg(test)]
mod faint_mask_tests {
    use super::*;

    #[test]
    fn masked_token_keeps_its_length_and_reads_as_a_word() {
        assert_eq!(faint_mask("1"), "x");
        assert_eq!(faint_mask("€1"), "xx");
    }
}

#[cfg(test)]
mod load_cache_tests {
    use super::*;

    /// Build a minimal valid `TNET` weight payload (0 encoder layers, no image branch).
    fn minimal_tnet_bytes() -> Vec<u8> {
        let specs: [(&str, &[usize]); 10] = [
            ("inp.0.weight", &[2, 2]),
            ("inp.0.bias", &[2]),
            ("inp.2.weight", &[2, 2]),
            ("inp.2.bias", &[2]),
            ("node.weight", &[2, 2]),
            ("node.bias", &[2]),
            ("qk.weight", &[16, 2]),
            ("qk.bias", &[16]),
            ("pair_geo.weight", &[4, 16]),
            ("pair_geo.bias", &[4]),
        ];
        let mut offset = 0usize;
        let mut tensors = Vec::new();
        for (name, shape) in specs {
            let n: usize = shape.iter().product();
            tensors.push(serde_json::json!({
                "name": name,
                "shape": shape,
                "offset": offset,
            }));
            offset += n;
        }
        let header = serde_json::json!({
            "cfg": {
                "d": 2,
                "layers": 0,
                "heads": 1,
                "pair_d": 2,
                "stack_feats": false,
                "rule_feats": false,
            },
            "feat_dim": 4,
            "tensors": tensors,
        });
        let header_bytes = serde_json::to_vec(&header).unwrap();
        let mut out = Vec::with_capacity(8 + header_bytes.len() + offset * 4);
        out.extend_from_slice(b"TNET");
        out.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&header_bytes);
        out.resize(out.len() + offset * 4, 0u8);
        out
    }

    #[test]
    fn invalid_path_does_not_poison_valid_load() {
        let unique = format!(
            "liteparse_table_model_cache_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        let model_a = dir.join("a.bin");
        let model_b = dir.join("b.bin");
        let bytes = minimal_tnet_bytes();
        std::fs::write(&model_a, &bytes).unwrap();
        std::fs::write(&model_b, &bytes).unwrap();

        // Invalid / empty paths return None without poisoning subsequent loads.
        assert!(load(std::path::Path::new("")).is_none());
        assert!(load(std::path::Path::new("/dev/null")).is_none());
        assert!(load(&dir.join("missing.bin")).is_none());

        // A valid path loads cleanly even after failed loads.
        let a1 = load(&model_a).expect("valid model_a should load after /dev/null");
        let a2 = load(&model_a).expect("cached model_a should reload from cache");
        assert!(
            std::ptr::eq(a1, a2),
            "same path should return the same cached instance"
        );

        // Invalid paths still return None after a valid model is cached.
        assert!(load(std::path::Path::new("/dev/null")).is_none());

        // Distinct valid paths cache independently.
        let b1 = load(&model_b).expect("distinct valid model_b should load");
        assert!(
            !std::ptr::eq(a1, b1),
            "distinct paths should have independent cache entries"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dummy_unit(text: &str) -> units::Unit {
        units::Unit {
            bx: [0.0, 0.0, 100.0, 12.0],
            pbox: [0.0, 0.0, 100.0, 12.0],
            text: text.to_string(),
            words: Vec::new(),
            h: 12.0,
            q: 0,
            minor: false,
            bold: Some(false),
            size: 12.0,
        }
    }

    #[test]
    fn block_class_combines_heading_and_title_votes() {
        let units = vec![dummy_unit("SECTION OVERVIEW")];
        // Softmax probs ~ [0.38 Text, 0.32 Heading, 0.30 Title]: Heading + Title (0.62) > Text (0.38)
        let cls_heading = vec![0.38f32.ln(), 0.32f32.ln(), 0.30f32.ln()];
        assert_eq!(pick_block_class(&[0], &units, &cls_heading, 3, 0), 1);

        // When Title > Heading inside the combined heading mass, Title (2) wins
        let cls_title = vec![0.38f32.ln(), 0.29f32.ln(), 0.33f32.ln()];
        assert_eq!(pick_block_class(&[0], &units, &cls_title, 3, 0), 2);

        // When Text genuinely exceeds Heading + Title, Text (0) still wins
        let cls_text = vec![0.60f32.ln(), 0.20f32.ln(), 0.20f32.ln()];
        assert_eq!(pick_block_class(&[0], &units, &cls_text, 3, 0), 0);
    }

    #[test]
    fn block_class_uses_char_weighted_softmax_not_raw_logits() {
        // Unit 0: 20 chars confident Heading; Unit 1: 1 char with huge raw Text logit.
        // Summing raw logits would let the 1-char outlier flip the whole block to Text.
        let units = vec![dummy_unit("IntroductionToSystem"), dummy_unit(".")];
        let cls = vec![
            0.0, 4.0, 0.0, // unit 0: ~96% Heading
            50.0, 0.0, 0.0, // unit 1: 100% Text, extreme raw logit scale
        ];
        assert_eq!(pick_block_class(&[0, 1], &units, &cls, 3, 0), 1);
    }
}
