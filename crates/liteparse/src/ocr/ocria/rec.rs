//! Line recognizers (CTC, decoded in-graph) and the script router (`lpocr_rec.Recognizer`,
//! `lpocr_rec.LineRouter`).

use super::OcriaError;
use super::img::{Img, resize_area, resize_linear};
use super::pool::SessionPool;

/// Default recognizer / router input height.
pub const H: usize = 32;
const STRIDE: usize = 4;
const MAX_W: usize = 1280;
const BUCKET_W: usize = 128;
const BATCH: usize = 32;
/// Most input pixels in one recognizer run. Natively a batch runs whole; on tract (the WebAssembly
/// build) a wide batch runs a few lines at a time, at the batch's padded width, so its activations
/// stay small enough for a 128 MB isolate. Lines don't interact, so the readings are the same.
#[cfg(any(target_arch = "wasm32", feature = "ocria-tract"))]
const RUN_PIXELS: usize = 4 * H * MAX_W;
#[cfg(not(any(target_arch = "wasm32", feature = "ocria-tract")))]
const RUN_PIXELS: usize = usize::MAX;

/// Grey line image at height `h`, width scaled with the aspect ratio * `xscale` (`Recognizer._prep`).
fn prep(crop: &Img, h: usize, xscale: f64, min_w: usize, max_w: usize) -> Img {
    let g = crop.to_gray();
    let nw = ((g.w as f64 * h as f64 * xscale / g.h.max(1) as f64).round_ties_even() as usize)
        .clamp(min_w, max_w);
    if g.h > h {
        resize_area(&g, nw, h)
    } else {
        resize_linear(&g, nw, h)
    }
}

/// A line's reading: text, mean confidence, and each word's horizontal extent as shares (0..1)
/// of the line image (left to right; none for right-to-left readings, which are reordered).
pub type Read = (String, f32, Vec<(f32, f32)>);

pub struct Recognizer {
    pub(super) pool: SessionPool,
    chars: Vec<String>,
    /// Exported in visual order: RTL readings are reordered to logical order.
    visual_rtl: bool,
    /// Input height (32 for nano-1/step3, 48 for H=48 models).
    input_h: usize,
    /// Horizontal width multiplier (1.0 default; e.g. 2/3 for H=48 squeezed-width models).
    xscale: f64,
    /// Maximum scaled input width (1280 at H=32 or squeezed H=48, 1920 at full-width H=48).
    max_w: usize,
    /// Input pixels per output timestep (4 or 8).
    stride: usize,
}

impl Recognizer {
    /// `input_h` and `xscale` come from the model's `rec_<group>.meta.json` (`rec_meta`): a
    /// recognizer run at a height it was not exported for fails in tract's shape solver.
    pub fn with_config(
        pool: SessionPool,
        chars: Vec<String>,
        visual_rtl: bool,
        input_h: usize,
        xscale: f64,
    ) -> Result<Self, OcriaError> {
        // timestep stride from one probe run: input width / output steps
        let (shape, _) = pool
            .infer([1, 1, input_h, 64], vec![1f32; input_h * 64], &["ids"])?
            .i64("ids")?;
        let steps = shape[1];
        let eff_scale = (input_h as f64 * xscale / H as f64).max(1.0);
        let max_w = ((MAX_W as f64 * eff_scale).ceil() as usize).max(MAX_W);
        Ok(Recognizer {
            pool,
            chars,
            visual_rtl,
            input_h,
            xscale,
            max_w,
            stride: 64 / steps.max(1),
        })
    }

    /// (text, confidence, word spans) per crop. Lines are batched by width (sorted, 32 per batch, padded
    /// to a multiple of 128 px) exactly as the reference does: a line's output depends on the
    /// padded width it was run at.
    pub fn read(&self, crops: &[&Img]) -> Result<Vec<Read>, OcriaError> {
        let lines: Vec<Img> = crops
            .iter()
            .map(|c| prep(c, self.input_h, self.xscale, STRIDE * 2, self.max_w))
            .collect();
        let mut order: Vec<usize> = (0..lines.len()).collect();
        order.sort_by_key(|&i| lines[i].w);
        let mut out = vec![(String::new(), 0f32, Vec::new()); lines.len()];
        for batch in order.chunks(BATCH) {
            let maxw = batch.iter().map(|&i| lines[i].w).max().unwrap_or(1);
            let w = maxw.div_ceil(BUCKET_W) * BUCKET_W;
            // a power of two: on tract a run is padded to one, so it stays within RUN_PIXELS
            let lines_per_run = (RUN_PIXELS / (self.input_h * w)).max(1);
            let lines_per_run = 1 << lines_per_run.ilog2();
            for idx in batch.chunks(lines_per_run) {
                self.read_run(&lines, idx, w, &mut out)?;
            }
        }
        Ok(out)
    }

    /// Read the lines `idx` in one run, padded to width `w`, into `out`.
    fn read_run(
        &self,
        lines: &[Img],
        idx: &[usize],
        w: usize,
        out: &mut [Read],
    ) -> Result<(), OcriaError> {
        let h = self.input_h;
        let mut x = vec![1f32; idx.len() * h * w];
        for (j, &i) in idx.iter().enumerate() {
            let l = &lines[i];
            for y in 0..h {
                for xx in 0..l.w {
                    x[(j * h + y) * w + xx] = (l.data[y * l.w + xx] as f64 / 127.5 - 1.0) as f32;
                }
            }
        }
        let mut res = self.pool.infer([idx.len(), 1, h, w], x, &["ids", "conf"])?;
        let (shape, ids) = res.i64("ids")?;
        let (_, conf) = res.f32("conf")?;
        let t_all = shape[1];
        for (j, &i) in idx.iter().enumerate() {
            let t = (lines[i].w / self.stride).min(t_all);
            let (mut text, mut cs, mut prev) = (String::new(), Vec::new(), 0i64);
            // each word's first and last timestep: CTC emits a character at the step it is seen
            let mut spans: Vec<(usize, usize)> = Vec::new();
            let mut in_word = false;
            for k in 0..t {
                let c = ids[j * t_all + k];
                if c != 0 && c != prev {
                    if let Some(s) = self.chars.get((c - 1) as usize) {
                        text.push_str(s);
                        if s.trim().is_empty() {
                            in_word = false;
                        } else if in_word {
                            if let Some(last) = spans.last_mut() {
                                last.1 = k;
                            }
                        } else {
                            spans.push((k, k));
                            in_word = true;
                        }
                    }
                    cs.push(conf[j * t_all + k]);
                }
                prev = c;
            }
            let mut words: Vec<(f32, f32)> = Vec::new();
            if self.visual_rtl && text.chars().any(is_rtl_char) {
                text = visual_to_logical(&text);
            } else {
                // as shares of the line image: a step covers `stride` input pixels; a glyph spans
                // about a step either side of the one it is emitted at
                let wl = lines[i].w.max(1) as f32;
                let px = self.stride as f32;
                words = spans
                    .iter()
                    .map(|&(a, b)| {
                        let x0 = (a as f32 * px - px).max(0.0) / wl;
                        let x1 = ((b + 1) as f32 * px + px).min(wl) / wl;
                        (x0, x1)
                    })
                    .collect();
            }
            let mean = if cs.is_empty() {
                0.0
            } else {
                (cs.iter().map(|&v| v as f64).sum::<f64>() / cs.len() as f64) as f32
            };
            out[i] = (text, mean, words);
        }
        Ok(())
    }
}

fn is_rtl_char(ch: char) -> bool {
    ('\u{0590}'..='\u{08ff}').contains(&ch) || ('\u{fb1d}'..='\u{feff}').contains(&ch)
}

/// python-bidi `get_display(s, base_dir="R")` (itself unicode-bidi): reorder a visual-order
/// reading into logical order with an RTL paragraph level.
fn visual_to_logical(s: &str) -> String {
    use unicode_bidi::{BidiInfo, Level};
    let info = BidiInfo::new(s, Some(Level::rtl()));
    let mut out = String::with_capacity(s.len());
    for para in &info.paragraphs {
        out.push_str(&info.reorder_line(para, para.range.clone()));
    }
    out
}

pub const GROUPS: [&str; 4] = ["latin", "cjk", "rtl", "world"];
const ROUTER_W: usize = 512;
const ROUTER_BATCH: usize = 64;

pub struct Router {
    pub(super) pool: SessionPool,
}

impl Router {
    pub fn new(pool: SessionPool) -> Self {
        Router { pool }
    }

    fn prep(crop: &Img) -> Vec<f32> {
        let g = prep(crop, H, 1.0, 8, usize::MAX);
        // tile short lines across the router width, then cut to it
        let mut x = vec![0f32; H * ROUTER_W];
        for y in 0..H {
            for xx in 0..ROUTER_W {
                let v = g.data[y * g.w + xx % g.w];
                x[y * ROUTER_W + xx] = v as f32 / 127.5 - 1.0;
            }
        }
        x
    }

    fn softmax(z: &[f32]) -> Vec<f32> {
        let m = z.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let e: Vec<f32> = z.iter().map(|v| (v - m).exp()).collect();
        let s: f32 = e.iter().sum();
        e.iter().map(|v| v / s).collect()
    }

    /// Group probabilities per crop, 4-way orientation probabilities `[0°, 90°, 180°, 270°]`,
    /// and whether the router actually outputs 4 orientation classes (legacy 2-class routers
    /// output `[0°, 180°]` and map to `[p0, 0.0, p180, 0.0]`).
    fn probs(&self, crops: &[Img]) -> Result<(Vec<[f32; 4]>, Vec<[f32; 4]>, bool), OcriaError> {
        let (mut gs, mut os) = (Vec::new(), Vec::new());
        let mut four_way = false;
        for part in crops.chunks(ROUTER_BATCH) {
            let mut x = Vec::with_capacity(part.len() * H * ROUTER_W);
            for c in part {
                x.extend(Self::prep(c));
            }
            let mut res = self
                .pool
                .infer([part.len(), 1, H, ROUTER_W], x, &["group", "flip"])?;
            let (_, g) = res.f32("group")?;
            let (_, f) = res.f32("flip")?;
            let f_dim = (f.len() / part.len().max(1)).max(2);
            four_way = f_dim == 4;
            for j in 0..part.len() {
                let p = Self::softmax(&g[j * 4..j * 4 + 4]);
                gs.push([p[0], p[1], p[2], p[3]]);
                let op = Self::softmax(&f[j * f_dim..j * f_dim + f_dim]);
                if f_dim == 4 {
                    os.push([op[0], op[1], op[2], op[3]]);
                } else {
                    os.push([op[0], 0.0, op[1], 0.0]);
                }
            }
        }
        Ok((gs, os, four_way))
    }

    /// Page-level routing (`LineRouter.route`): (group index per crop, turn the page 180°?,
    /// each group's share of the line width, 4-way orientation share `[0°, 90°, 180°, 270°]`
    /// when the router has 4 orientation classes, or `None` for a 2-class `[0°, 180°]` router).
    pub fn route(
        &self,
        crops: &[Img],
    ) -> Result<(Vec<usize>, bool, [f64; 4], Option<[f64; 4]>), OcriaError> {
        const OVERRIDE: f32 = 0.9;
        const MIN_ASPECT: f64 = 4.0;
        const FLIP_MIN_LINES: usize = 3;
        const FLIP_VOTE: f64 = 0.7;
        const OTHER_SHARE: f64 = 0.65;
        if crops.is_empty() {
            return Ok((Vec::new(), false, [0.0; 4], None));
        }
        let (gp, op, four_way) = self.probs(crops)?;
        let w: Vec<f64> = crops.iter().map(|c| c.w as f64).collect();
        let wsum: f64 = w.iter().sum();
        let mut share = [0f64; 4];
        let mut orient_share = [0f64; 4];
        for ((p, o), &wi) in gp.iter().zip(&op).zip(&w) {
            for k in 0..4 {
                share[k] += p[k] as f64 * wi;
                orient_share[k] += o[k] as f64 * wi;
            }
        }
        for k in 0..4 {
            share[k] /= wsum;
            orient_share[k] /= wsum;
        }
        let mut dom = argmax(&share);
        if dom != 0 && share[dom] <= OTHER_SHARE {
            dom = 0;
        }
        let groups = gp
            .iter()
            .zip(crops)
            .map(|(p, c)| {
                let own = argmax(&p.map(|v| v as f64));
                let pmax = p.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                if own != dom && pmax > OVERRIDE && c.w as f64 >= MIN_ASPECT * c.h as f64 {
                    own
                } else {
                    dom
                }
            })
            .collect();
        let flip = crops.len() >= FLIP_MIN_LINES && orient_share[2] > FLIP_VOTE;
        Ok((groups, flip, share, four_way.then_some(orient_share)))
    }
}

/// np.argmax: the first maximum.
pub fn argmax(v: &[f64]) -> usize {
    let mut best = 0;
    for i in 1..v.len() {
        if v[i] > v[best] {
            best = i;
        }
    }
    best
}
