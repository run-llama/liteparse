//! ocria-nano: LiteParse's own OCR models run in-process on ONNX Runtime.
//!
//! A port of the evaluation server (`ocr/lpocr/server.py` + `lpocr_rec.py`) with the settings
//! the benchmarks use: line detector (long side 1600, threshold 0.5, collinear merge 0.6;
//! a second, larger pass on pages of small print),
//! column-gutter split, sideways-page retry, a script router feeding four recognizers (Latin,
//! CJK, RTL, world) with the low-confidence script rescue, homoglyph folding and the junk
//! filter. Results come back in the same shape the HTTP engine receives.
//!
//! ONNX Runtime is loaded at run time (`ort`'s `load-dynamic`): nothing links against it, and
//! the library is found at the path given to [`OcriaEngine::load`] or `ORT_DYLIB_PATH`.

mod det;
mod img;
pub mod package;
mod page;
pub(crate) mod pool;
mod rec;
#[cfg(feature = "ocr-serve")]
pub mod serve;

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::pin::Pin;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

use super::{OcrEngine, OcrOptions, OcrResult};
use crate::error::LiteParseError;
pub use det::Adaptive;
use det::Detector;
use img::Img;
use pool::SessionPool;
use rec::{GROUPS, Recognizer, Router};

/// A line quad: [top-left, top-right, bottom-right, bottom-left] along the text.
pub(crate) type Quad = [[f32; 2]; 4];

#[derive(Debug, thiserror::Error)]
pub enum OcriaError {
    #[cfg(not(target_arch = "wasm32"))]
    #[error("ONNX Runtime: {0}")]
    Ort(#[from] ort::Error),
    #[error("ocria-nano model files: {0}")]
    Model(String),
}

impl From<OcriaError> for LiteParseError {
    fn from(e: OcriaError) -> Self {
        LiteParseError::Ocr(e.to_string())
    }
}

/// File names inside an ocria-nano model directory.
pub const DETECTOR_FILE: &str = "det.onnx";
pub const ROUTER_FILE: &str = "router.onnx";
/// The detector's recommended thresholds, `{"thresh": .., "merge": ..}` (optional).
pub const DETECTOR_META_FILE: &str = "det.meta.json";
/// `(text, confidence)` per box, whether the page was read upside down, the page's script group,
/// and the router's 4-way orientation shares `[0°, 90°, 180°, 270°]`.
type PageReads = (Vec<rec::Read>, bool, usize, [f64; 4]);

/// A faint candidate ([`det::Faint`]) is kept only at this confidence. Rule fragments and
/// specks read as "|", "l" or a letter pair at 0.5-0.7; the lone "1"s of issue #615 read at 0.97+.
const FAINT_CONF: f32 = 0.9;

/// A page read at no more than this confidence, from at least `SIDEWAYS_RETRY_MIN_BOXES`
/// boxes, is tried a quarter turn round before its read is kept (see `run_page`).
const SIDEWAYS_RETRY_MAX_CONF: f32 = 0.56;
const SIDEWAYS_RETRY_MIN_BOXES: usize = 4;
/// ...and at most this share of its boxes are long horizontal lines: a page read upright
/// has plenty, a page on its side has almost none.
const SIDEWAYS_RETRY_MAX_LONG_SHARE: f32 = 0.45;
/// How much better the turned page's sample must read than the upright page did.
const SIDEWAYS_RETRY_MARGIN: f32 = 0.15;

/// Mean confidence of a page's reads, weighted by characters.
fn read_conf(reads: &[rec::Read]) -> f32 {
    let (mut num, mut den) = (0f32, 0f32);
    for (t, c, _) in reads {
        let n = t.trim().chars().count().max(1) as f32;
        num += c * n;
        den += n;
    }
    if den > 0.0 { num / den } else { 0.0 }
}

/// Detector thresholds for a model without `det.meta.json`.
const DET_THRESH: f32 = 0.5;
const DET_MERGE: f32 = 0.6;

/// The default second detection pass for small print (see [`det::Adaptive`]). On 132 scanned
/// control pages at 250 dpi it runs on two, a broadsheet page saved as letter (11,358 ->
/// 27,252 characters read) and a wiring diagram (695 -> 2,085), and leaves the others as they
/// were; at a `quantile` of 0.4 it no longer runs on the broadsheet page. `min_cover` keeps it
/// off pages whose small lines are a few scattered labels: of the pages it ran on in a
/// 2,300-page sample, 45 of 108 came out unchanged, and every page it improved had small lines
/// over at least 0.3% of the page. Off in the WebAssembly build, where a 3200 px detector input
/// does not fit a small isolate.
#[cfg(not(target_arch = "wasm32"))]
const DET_ADAPTIVE: Option<det::Adaptive> = Some(det::Adaptive {
    min_h: 14.0,
    target_h: 22.0,
    max_side: 3200,
    quantile: 0.25,
    min_cover: 0.003,
});
#[cfg(target_arch = "wasm32")]
const DET_ADAPTIVE: Option<det::Adaptive> = None;

/// A tiled page's first-pass line at least this many times the page's median line height is also
/// read once at page scale (`OcriaEngine::with_large_lines`).
const TILE_LARGE_LINE: f32 = 2.5;
/// Least height, as a share of a large line's box, of a tile reading it replaces.
const LARGE_PIECE_H: f32 = 0.4;

/// Pipeline switches and thresholds. The defaults are the benchmarked configuration.
#[derive(Clone, Debug)]
pub struct OcriaOptions {
    /// ONNX Runtime intra-op threads, shared by every model session (0 = one per core). A
    /// lone page uses them all; pages OCR'd concurrently share them.
    pub threads: usize,
    pub det_long_side: usize,
    /// Detector probability threshold. `None`: the model's recommendation (`det.meta.json`
    /// `"thresh"`), else `DET_THRESH`. Calibration differs between detector versions.
    pub det_thresh: Option<f32>,
    /// Collinear box merge threshold. `None`: `det.meta.json` `"merge"`, else `DET_MERGE`.
    pub det_merge: Option<f32>,
    /// Second detection pass for pages of small print (None = one pass at `det_long_side`).
    pub det_adaptive: Option<det::Adaptive>,
    /// Cut boxes that run across a column gutter.
    pub gutter: bool,
    /// Retry pages that look sideways a quarter turn round.
    pub orient: bool,
    /// Re-read low-confidence "Latin" pages with the other recognizers.
    pub rescue: bool,
    /// Drop readings with no letter or digit, or 1-2 unsure characters.
    pub junk: bool,
    /// Read faint short tokens next to detected lines, kept at `FAINT_CONF` (None = off).
    pub faint: Option<det::Faint>,
    /// Tile geometry for large pages of dense small text, used when a request asks for tiling
    /// (`OcrOptions::tiling`; see [`Detector::dense_large_page`], [`OcriaEngine::run_tiled`]).
    /// None = never tile.
    pub tiles: Option<Tiling>,
}

/// Tile geometry for [`OcriaEngine::run_tiled`], in image pixels.
#[derive(Clone, Copy, Debug)]
pub struct Tiling {
    /// Tile side. Smaller than the detector's long side, so each tile is detected unscaled and
    /// covers few enough lines that neighbouring columns don't run together.
    pub size: usize,
    /// Overlap between neighbouring tiles. A line is kept from the tile whose core holds its
    /// centre, so only a line longer than the overlap can come back cut.
    pub overlap: usize,
}

impl Default for OcriaOptions {
    fn default() -> Self {
        OcriaOptions {
            threads: 0,
            det_long_side: std::env::var("LP_DET_LONG")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(1600),
            det_thresh: std::env::var("LP_DET_THRESH")
                .ok()
                .and_then(|v| v.parse().ok()),
            det_merge: std::env::var("LP_DET_MERGE")
                .ok()
                .and_then(|v| v.parse().ok()),
            det_adaptive: DET_ADAPTIVE.map(|mut a| {
                if let Some(v) = std::env::var("LP_ADAPT_MAX")
                    .ok()
                    .and_then(|v| v.parse().ok())
                {
                    a.max_side = v;
                }
                a
            }),
            gutter: true,
            orient: true,
            rescue: true,
            junk: true,
            faint: Some(det::Faint {
                thresh: 0.1,
                max: 24,
            }),
            tiles: Some(Tiling {
                size: std::env::var("LP_TILE_SIZE")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1024),
                overlap: std::env::var("LP_TILE_OVERLAP")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(300),
            }),
        }
    }
}

pub struct OcriaEngine {
    det: Detector,
    router: Router,
    /// One recognizer per script group (GROUPS order); every group has one.
    recs: [Arc<Recognizer>; 4],
    opts: OcriaOptions,
    pages: std::sync::atomic::AtomicU64,
    /// Wall time inside `run`, all pages summed (µs).
    run_us: std::sync::atomic::AtomicU64,
}

#[cfg(not(target_arch = "wasm32"))]
fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The process's ONNX Runtime environment (sessions are built from it), once `init_runtime` has
/// loaded the library. ort keeps only a weak reference, so this static keeps it alive.
#[cfg(not(target_arch = "wasm32"))]
static ENV: OnceLock<ort::environment::Environment> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn environment() -> Option<&'static ort::environment::Environment> {
    ENV.get()
}

/// Load ONNX Runtime once per process from `path` (`None`: `ORT_DYLIB_PATH`), with one
/// intra-op thread pool that every session shares. The first call's `threads` wins; when
/// `threads == 0`, `ORT_INTRA_OP_NUM_THREADS` (if set to a positive integer) overrides `cores()`,
/// which prevents thread oversubscription when running multiple LiteParse processes on one host.
#[cfg(not(target_arch = "wasm32"))]
fn init_runtime(path: Option<&Path>, threads: usize) -> Result<(), OcriaError> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| {
        let threads = if threads == 0 {
            std::env::var("ORT_INTRA_OP_NUM_THREADS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&n| n > 0)
                .unwrap_or_else(cores)
        } else {
            threads
        };
        // Microsoft's macOS/Linux ORT builds (1.29+) start a telemetry client (1DS) when the
        // library initialises, before any API call could turn it off. It uploads usage events
        // over HTTP, and its upload thread races static teardown at exit: ~15% of runs aborted
        // with `recursive_mutex lock failed`. The library reads this variable at that point.
        if std::env::var_os("ORT_DISABLE_TELEMETRY").is_none() {
            // SAFETY: set once, before the runtime loads; nothing in liteparse reads it, and the
            // only reader is the library about to be loaded below
            unsafe { std::env::set_var("ORT_DISABLE_TELEMETRY", "1") };
        }
        // load the library first: the thread-pool options already call into it
        let builder = match path {
            Some(p) => ort::init_from(p).map_err(|e| e.to_string())?,
            None => ort::init(),
        };
        let pool = ort::environment::GlobalThreadPoolOptions::default()
            .with_intra_threads(threads)
            .and_then(|o| o.with_spin_control(false))
            .map_err(|e| e.to_string())?;
        // ort enables ORT's event telemetry by default (ETW on Windows); keep it off everywhere
        let env = builder
            .with_name("liteparse-ocria")
            .with_telemetry(false)
            .with_global_thread_pool(pool)
            .build()
            .map_err(|e| e.to_string())?;
        let _ = ENV.set(env);
        Ok(())
    })
    .clone()
    .map_err(OcriaError::Model)
}

/// Sessions per model: the wide one, plus up to one two-thread session per two cores for pages
/// OCR'd concurrently.
#[cfg(not(target_arch = "wasm32"))]
fn pool(path: PathBuf) -> Result<SessionPool, OcriaError> {
    SessionPool::new(path, (cores() / 2).max(1))
}

/// Whether this CPU needs the uint8-weight recognizers. ONNX Runtime runs int8-weight (U8S8)
/// convolutions on x86-64 without VNNI with VPMADDUBSW, whose 16-bit pair sums saturate, so the
/// output differs from every other CPU (BHL all-pages CER 0.047 → 0.065 on an EPYC 7R13). The
/// `*.u8.onnx` copies hold the same weights as uint8 (q + 128, zero point 128): bit-identical
/// output through 32-bit accumulation everywhere, but the recognizer runs 1.75x slower than int8
/// where VNNI is available, so they are only loaded where they are needed.
#[cfg(not(target_arch = "wasm32"))]
fn needs_u8_weights() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        !(std::arch::is_x86_feature_detected!("avx512vnni")
            || std::arch::is_x86_feature_detected!("avxvnni"))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn recognizer(dir: &Path, group: &str) -> Result<Recognizer, OcriaError> {
    let u8 = dir.join(format!("rec_{group}.u8.onnx"));
    let model = if needs_u8_weights() && u8.exists() {
        u8
    } else {
        dir.join(format!("rec_{group}.onnx"))
    };
    let charset = dir.join(format!("rec_{group}.charset.json"));
    let chars: Vec<String> = serde_json::from_slice(
        &std::fs::read(&charset)
            .map_err(|e| OcriaError::Model(format!("{}: {e}", charset.display())))?,
    )
    .map_err(|e| OcriaError::Model(format!("{}: {e}", charset.display())))?;
    let meta = std::fs::read(dir.join(format!("rec_{group}.meta.json"))).ok();
    let (visual_rtl, input_h, xscale) = rec_meta(meta.as_deref());
    Recognizer::with_config(pool(model)?, chars, visual_rtl, input_h, xscale)
}

/// A recognizer's `rec_<group>.meta.json` settings: (visual RTL order, input height, width
/// scale). A missing or unreadable file means the defaults (`false`, [`rec::H`], `1.0`).
fn rec_meta(meta: Option<&[u8]>) -> (bool, usize, f64) {
    let v = meta.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
    let v = v.as_ref();
    let visual_rtl = v
        .and_then(|v| v.get("visual_rtl").and_then(|x| x.as_bool()))
        .unwrap_or(false);
    let input_h = v
        .and_then(|v| v.get("input_h").and_then(|x| x.as_u64()))
        .map(|h| h as usize)
        .unwrap_or(rec::H);
    let xscale = v
        .and_then(|v| v.get("xscale").and_then(|x| x.as_f64()))
        .unwrap_or(1.0);
    (visual_rtl, input_h, xscale)
}

impl OcriaEngine {
    /// Load the models in `dir` (det.onnx, router.onnx, rec_<group>.onnx +
    /// rec_<group>.charset.json [+ rec_<group>.meta.json] for latin / cjk / rtl / world).
    /// `runtime` is the ONNX Runtime shared library; `None` uses `ORT_DYLIB_PATH`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(
        dir: &Path,
        runtime: Option<&Path>,
        opts: OcriaOptions,
    ) -> Result<Self, OcriaError> {
        init_runtime(runtime, opts.threads)?;
        // thresholds the detector was tuned with ship next to it (det.meta.json)
        let meta = std::fs::read(dir.join(DETECTOR_META_FILE)).ok();
        let recs = [
            Arc::new(recognizer(dir, GROUPS[0])?),
            Arc::new(recognizer(dir, GROUPS[1])?),
            Arc::new(recognizer(dir, GROUPS[2])?),
            Arc::new(recognizer(dir, GROUPS[3])?),
        ];
        Ok(Self::assemble(
            pool(dir.join(DETECTOR_FILE))?,
            meta.as_deref(),
            pool(dir.join(ROUTER_FILE))?,
            recs,
            opts,
        ))
    }

    /// The engine from model bytes (WebAssembly, where there is no model directory): the
    /// files of an ocria-nano package, as [`OcriaModels`] names them. Recognizers left out
    /// fall back to the Latin one, so a Latin-only page set needs just three model files.
    #[cfg(target_arch = "wasm32")]
    pub fn from_models(m: &OcriaModels, opts: OcriaOptions) -> Result<Self, OcriaError> {
        let rec = |r: &RecModel| -> Result<Recognizer, OcriaError> {
            let chars: Vec<String> = serde_json::from_slice(&r.charset)
                .map_err(|e| OcriaError::Model(format!("recognizer charset: {e}")))?;
            let (visual_rtl, input_h, xscale) = rec_meta(r.meta.as_deref());
            Recognizer::with_config(
                SessionPool::from_bytes(&r.onnx)?,
                chars,
                visual_rtl,
                input_h,
                xscale,
            )
        };
        let latin = Arc::new(rec(&m.latin)?);
        let other = |r: &Option<RecModel>| -> Result<Arc<Recognizer>, OcriaError> {
            Ok(match r {
                Some(r) => Arc::new(rec(r)?),
                None => latin.clone(),
            })
        };
        let recs = [
            latin.clone(),
            other(&m.cjk)?,
            other(&m.rtl)?,
            other(&m.world)?,
        ];
        Ok(Self::assemble(
            SessionPool::from_bytes(&m.det)?,
            m.det_meta.as_deref(),
            SessionPool::from_bytes(&m.router)?,
            recs,
            opts,
        ))
    }

    fn assemble(
        det_pool: SessionPool,
        det_meta: Option<&[u8]>,
        router_pool: SessionPool,
        recs: [Arc<Recognizer>; 4],
        opts: OcriaOptions,
    ) -> Self {
        let meta: serde_json::Value = det_meta
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or_default();
        let from_meta = |k: &str| meta.get(k).and_then(|v| v.as_f64()).map(|v| v as f32);
        let mut det = Detector::new(
            det_pool,
            opts.det_long_side,
            opts.det_thresh
                .or(from_meta("thresh"))
                .unwrap_or(DET_THRESH),
            opts.det_merge.or(from_meta("merge")).unwrap_or(DET_MERGE),
        );
        det.adaptive = opts.det_adaptive;
        det.faint = opts.faint;
        OcriaEngine {
            det,
            router: Router::new(router_pool),
            recs,
            opts,
            pages: Default::default(),
            run_us: Default::default(),
        }
    }

    /// Cumulative timings: pages, wall time in `run`, and per model the calls, time waiting for
    /// a session and time inside the calls (JSON).
    pub fn stats(&self) -> serde_json::Value {
        use std::sync::atomic::Ordering::Relaxed;
        let model = |p: &pool::SessionPool| {
            let s = p.stats();
            #[allow(unused_mut)]
            let mut m = serde_json::json!({
                "calls": s.calls.load(Relaxed),
                "wait_s": s.wait_us.load(Relaxed) as f64 / 1e6,
                "run_s": s.run_us.load(Relaxed) as f64 / 1e6,
            });
            // tract: plans built, one per input shape
            #[cfg(any(target_arch = "wasm32", feature = "ocria-tract"))]
            {
                m["plans"] = p.plans().into();
            }
            m
        };
        let mut models = serde_json::Map::new();
        models.insert("det".into(), model(&self.det.pool));
        models.insert("router".into(), model(&self.router.pool));
        for (g, r) in GROUPS.iter().zip(&self.recs) {
            models.insert(format!("rec_{g}"), model(&r.pool));
        }
        serde_json::json!({
            "pages": self.pages.load(Relaxed),
            "run_s": self.run_us.load(Relaxed) as f64 / 1e6,
            "models": models,
        })
    }

    /// OCR one page image (RGB or grey, row-major).
    pub fn run(&self, data: &[u8], width: u32, height: u32) -> Result<Vec<OcrResult>, OcriaError> {
        self.run_with(data, width, height, false, None)
    }

    /// [`Self::run`], reading a large page of dense small text in tiles when `tiling` is set and
    /// the engine has a tile geometry (`OcriaOptions::tiles`).
    pub fn run_with(
        &self,
        data: &[u8],
        width: u32,
        height: u32,
        tiling: bool,
        hires: Option<&crate::ocr::HiresImage>,
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let t0 = web_time::Instant::now();
        let out = self.run_page(data, width, height, tiling, hires);
        self.pages
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.run_us.fetch_add(
            t0.elapsed().as_micros() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        out
    }

    fn run_page(
        &self,
        data: &[u8],
        width: u32,
        height: u32,
        tiling: bool,
        hires: Option<&crate::ocr::HiresImage>,
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let (w, h) = (width as usize, height as usize);
        let ch = if data.len() == w * h { 1 } else { 3 };
        let mut img0 = Img {
            w,
            h,
            ch,
            data: data.to_vec(),
        };
        if ch == 1 {
            // the server decodes every request as RGB
            img0 = Img {
                w,
                h,
                ch: 3,
                data: img0.data.iter().flat_map(|&v| [v, v, v]).collect(),
            };
        }
        // the first pass decides tiling; an untiled page's detection continues from it
        let first = self.det.first_pass(&img0)?;
        // tile a page whose body lines no whole-page pass can resolve (measured at the page's
        // own resolution); `LP_TILE_OLDGATE` brings back the dense-page rule for comparison
        let small_h = if tiling && self.opts.tiles.is_some() {
            self.det.lines_too_small(&img0)?
        } else {
            None
        };
        let old_gate = tiling
            && self.opts.tiles.is_some()
            && std::env::var_os("LP_TILE_OLDGATE").is_some()
            && self.det.dense_large_page(&img0, &first);
        if let Some(t) = self.opts.tiles
            && (small_h.is_some() || old_gate)
        {
            let out = match (small_h, hires) {
                // cut the tiles from the source-resolution raster, sized so the detector sees
                // body lines near its target height, and bring the lines back to this raster
                (Some(h), Some(hi)) if hi.w > img0.w => {
                    let s = hi.w as f32 / img0.w as f32;
                    let t = self.det.tiling_for(h * s, t);
                    let himg = Img {
                        w: hi.w,
                        h: hi.h,
                        ch: 3,
                        data: hi.data.iter().flat_map(|&v| [v, v, v]).collect(),
                    };
                    let large: Vec<Quad> = first
                        .0
                        .iter()
                        .map(|q| q.map(|p| [p[0] * s, p[1] * s]))
                        .collect();
                    eprintln!(
                        "[tile] source raster {}x{} (x{:.2}), line h {:.1} px, tiles {} overlap {}",
                        hi.w,
                        hi.h,
                        s,
                        h * s,
                        t.size,
                        t.overlap
                    );
                    let mut out = self.run_tiled(&himg, t, &large)?;
                    for r in out.iter_mut() {
                        page::scale_result(r, 1.0 / s);
                    }
                    out
                }
                (Some(h), _) => {
                    let t = self.det.tiling_for(h, t);
                    eprintln!(
                        "[tile] line h {:.1} px, tiles {} overlap {}",
                        h, t.size, t.overlap
                    );
                    self.run_tiled(&img0, t, &first.0)?
                }
                (None, _) => self.run_tiled(&img0, t, &first.0)?,
            };
            let out = match hires {
                Some(hi) if std::env::var_os("LP_HIRES").is_some() => {
                    self.refine_hires(&img0, out, hi)?
                }
                _ => out,
            };
            return self.vote_views(&img0, out);
        }
        let out = self.run_image_in(&img0, false, Some(first))?;
        let out = match hires {
            Some(hi) if std::env::var_os("LP_HIRES").is_some() => {
                self.refine_hires(&img0, out, hi)?
            }
            _ => out,
        };
        self.vote_views(&img0, out)
    }

    /// `LP_VOTE=n` (prototype): read every line again from `n` slightly different framings of its
    /// box (edges moved in or out, shifted up/down/sideways by a few % of the line height) and keep
    /// the reading closest, by summed edit distance, to all the others (the medoid). The
    /// recognizer's per-line errors move with the framing, so the consensus drops most of them.
    fn vote_views(&self, img: &Img, mut out: Vec<OcrResult>) -> Result<Vec<OcrResult>, OcriaError> {
        let n: usize = match std::env::var("LP_VOTE").ok().and_then(|v| v.parse().ok()) {
            Some(n) if n > 0 => n,
            _ => return Ok(out),
        };
        let t0 = web_time::Instant::now();
        // only lines read less confidently than this are voted on (LP_VOTE_CONF, default all)
        let max_conf: f32 = std::env::var("LP_VOTE_CONF")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2.0);
        let quad = |r: &OcrResult| -> Quad {
            r.polygon.unwrap_or([
                [r.bbox[0], r.bbox[1]],
                [r.bbox[2], r.bbox[1]],
                [r.bbox[2], r.bbox[3]],
                [r.bbox[0], r.bbox[3]],
            ])
        };
        // deterministic framings (Halton points): (pad, shift down, shift right) in line heights
        let halton = |mut i: usize, b: usize| {
            let (mut f, mut r) = (1.0f32, 0.0f32);
            while i > 0 {
                f /= b as f32;
                r += f * (i % b) as f32;
                i /= b;
            }
            r
        };
        let views: Vec<(f32, f32, f32)> = (1..=n)
            .map(|i| {
                (
                    -0.08 + 0.10 * halton(i, 2),
                    -0.05 + 0.10 * halton(i, 3),
                    -0.3 + 0.6 * halton(i, 5),
                )
            })
            .collect();
        let idx: Vec<usize> = (0..out.len())
            .filter(|&i| {
                !out[i].faint && out[i].text.chars().count() >= 3 && out[i].confidence < max_conf
            })
            .collect();
        let mut quads: Vec<Quad> = Vec::with_capacity(idx.len() * n);
        for &i in &idx {
            let q = quad(&out[i]);
            let (tl, tr, bl) = (q[0], q[1], q[3]);
            let h = ((bl[0] - tl[0]).powi(2) + (bl[1] - tl[1]).powi(2))
                .sqrt()
                .max(1.0);
            let w = ((tr[0] - tl[0]).powi(2) + (tr[1] - tl[1]).powi(2))
                .sqrt()
                .max(1.0);
            let nv = [(bl[0] - tl[0]) / h, (bl[1] - tl[1]) / h];
            let uv = [(tr[0] - tl[0]) / w, (tr[1] - tl[1]) / w];
            for &(py, dy, dx) in &views {
                let top = (dy - py) * h;
                let bot = (dy + py) * h;
                let sx = dx * h;
                let mv = |p: [f32; 2], o: f32| {
                    [p[0] + nv[0] * o + uv[0] * sx, p[1] + nv[1] * o + uv[1] * sx]
                };
                let mut v = [mv(q[0], top), mv(q[1], top), mv(q[2], bot), mv(q[3], bot)];
                for p in v.iter_mut() {
                    p[0] = p[0].clamp(0.0, img.w as f32 - 1.0);
                    p[1] = p[1].clamp(0.0, img.h as f32 - 1.0);
                }
                quads.push(v);
            }
        }
        if quads.is_empty() {
            return Ok(out);
        }
        let (reads, _flip, _) = self.read(img, &quads, Some(false))?;
        let lev = |a: &[char], b: &[char]| -> usize {
            let mut p: Vec<usize> = (0..=b.len()).collect();
            for (i, ca) in a.iter().enumerate() {
                let mut c = vec![i + 1];
                for (j, cb) in b.iter().enumerate() {
                    c.push((p[j + 1] + 1).min(c[j] + 1).min(p[j] + (ca != cb) as usize));
                }
                p = c;
            }
            p[b.len()]
        };
        let mut changed = 0usize;
        for (k, &i) in idx.iter().enumerate() {
            let vr = &reads[k * n..(k + 1) * n];
            let mut cands: Vec<(String, f32, Option<&Vec<(f32, f32)>>)> =
                vec![(out[i].text.clone(), out[i].confidence, None)];
            cands.extend(
                vr.iter()
                    .filter(|r| !r.0.trim().is_empty())
                    .map(|r| (r.0.clone(), r.1, Some(&r.2))),
            );
            let cs: Vec<Vec<char>> = cands.iter().map(|c| c.0.chars().collect()).collect();
            let best = (0..cands.len())
                .min_by_key(|&a| (cs.iter().map(|b| lev(&cs[a], b)).sum::<usize>(), a))
                .unwrap();
            if best != 0 {
                let (text, conf, spans) = cands[best].clone();
                if text != out[i].text {
                    changed += 1;
                }
                let pts = quad(&out[i]);
                out[i].words = word_boxes(&text, spans.unwrap(), &pts);
                out[i].text = text;
                out[i].confidence = conf;
            }
        }
        eprintln!(
            "[vote] {} lines x {} views, {} changed ({:.0} ms)",
            idx.len(),
            n,
            changed,
            t0.elapsed().as_secs_f64() * 1000.0
        );
        Ok(out)
    }

    /// `LP_HIRES_MODE=reread`: keep pass 1's line boxes and only recognize the small ones again,
    /// cropped from `hi` (boxes scaled by `s`). `LP_HIRES_KEEP=better` keeps a re-reading only when
    /// it is at least as confident as pass 1's; default: always take it.
    fn reread_hires(
        &self,
        mut pass1: Vec<OcrResult>,
        hi: &crate::ocr::HiresImage,
        s: f32,
        small_h: f32,
        t0: web_time::Instant,
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let only_better = std::env::var("LP_HIRES_KEEP").as_deref() == Ok("better");
        let idx: Vec<usize> = (0..pass1.len())
            .filter(|&i| !pass1[i].faint && pass1[i].bbox[3] - pass1[i].bbox[1] < small_h)
            .collect();
        let quad = |r: &OcrResult| -> Quad {
            r.polygon.unwrap_or([
                [r.bbox[0], r.bbox[1]],
                [r.bbox[2], r.bbox[1]],
                [r.bbox[2], r.bbox[3]],
                [r.bbox[0], r.bbox[3]],
            ])
        };
        let quads: Vec<Quad> = idx
            .iter()
            .map(|&i| quad(&pass1[i]).map(|p| [p[0] * s, p[1] * s]))
            .collect();
        let mut data = Vec::with_capacity(hi.w * hi.h * 3);
        for &v in &hi.data {
            data.extend_from_slice(&[v, v, v]);
        }
        let himg = Img {
            w: hi.w,
            h: hi.h,
            ch: 3,
            data,
        };
        let (reads, _flip, _) = self.read(&himg, &quads, Some(false))?;
        let (mut taken, mut changed, mut gain) = (0usize, 0usize, 0f32);
        for (&i, (text, conf, spans)) in idx.iter().zip(reads) {
            let r = &mut pass1[i];
            if text.trim().is_empty() || (only_better && conf < r.confidence) {
                continue;
            }
            taken += 1;
            gain += conf - r.confidence;
            if text != r.text {
                changed += 1;
            }
            let pts = quad(r);
            r.words = word_boxes(&text, &spans, &pts);
            r.text = text;
            r.confidence = conf;
        }
        eprintln!(
            "[hires] reread x{:.2}: small lines {}/{} re-read, taken {} (text changed {}), mean conf gain {:+.3} ({:.0} ms)",
            s,
            idx.len(),
            pass1.len(),
            taken,
            changed,
            gain / taken.max(1) as f32,
            t0.elapsed().as_secs_f64() * 1000.0
        );
        Ok(pass1)
    }

    /// Selective high-res pass (prototype). `pass1` was read from `img` (the normal render). Its
    /// lines shorter than `LP_SMALL_H` px (default 28: the recognizer reads every line at 32 px,
    /// so shorter crops are upsampled) are re-read from `hi`, the same page rendered at a higher
    /// resolution: `hi` is cut into tiles the detector reads unscaled (`LP_HIRES_TILE`, default
    /// the detector's long side) and only tiles holding a small line's centre are read. Each
    /// re-read line replaces the pass-1 small lines it overlaps; pass-1 lines no high-res line
    /// covers, and every large line, are kept. The model never sees a downscaled image here:
    /// tiles are detected at their own size and lines are cropped from the high-res pixels.
    fn refine_hires(
        &self,
        img: &Img,
        pass1: Vec<OcrResult>,
        hi: &crate::ocr::HiresImage,
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let t0 = web_time::Instant::now();
        let env = |k: &str, d: f32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(d)
        };
        let small_h = env("LP_SMALL_H", 28.0);
        let s = hi.w as f32 / img.w as f32;
        if s < 1.2 || pass1.is_empty() {
            return Ok(pass1);
        }
        let hgt = |r: &OcrResult| r.bbox[3] - r.bbox[1];
        let is_small = |r: &OcrResult| !r.faint && hgt(r) < small_h;
        let small: Vec<&OcrResult> = pass1.iter().filter(|r| is_small(r)).collect();
        let n_small = small.len();
        if n_small == 0 {
            return Ok(pass1);
        }
        if std::env::var("LP_HIRES_MODE").as_deref() == Ok("reread") {
            drop(small);
            return self.reread_hires(pass1, hi, s, small_h, t0);
        }
        let size = (env("LP_HIRES_TILE", self.opts.det_long_side as f32) as usize).max(256);
        // overlap about one small line's width, so a line cut at one tile's edge is whole in
        // its neighbour
        let mut ws: Vec<f32> = small.iter().map(|r| (r.bbox[2] - r.bbox[0]) * s).collect();
        ws.sort_by(f32::total_cmp);
        let overlap = (env("LP_HIRES_OVERLAP", ws[ws.len() / 2]) as usize).clamp(128, size / 2);
        let xs = page::tile_starts(hi.w, size, overlap);
        let ys = page::tile_starts(hi.h, size, overlap);
        let cx: Vec<(f32, f32)> = (0..xs.len())
            .map(|i| page::tile_core(&xs, i, hi.w, size))
            .collect();
        let cy: Vec<(f32, f32)> = (0..ys.len())
            .map(|i| page::tile_core(&ys, i, hi.h, size))
            .collect();
        let find = |cores: &[(f32, f32)], v: f32| cores.iter().position(|&(a, b)| a <= v && v < b);
        let mut want = vec![false; xs.len() * ys.len()];
        for r in &small {
            let (mx, my) = (
                (r.bbox[0] + r.bbox[2]) / 2.0 * s,
                (r.bbox[1] + r.bbox[3]) / 2.0 * s,
            );
            if let (Some(xi), Some(yi)) = (find(&cx, mx), find(&cy, my)) {
                want[yi * xs.len() + xi] = true;
            }
        }
        drop(small);
        let mut out: Vec<(OcrResult, bool)> = Vec::new();
        // tile cores read, in `img` pixels
        let mut cores: Vec<[f32; 4]> = Vec::new();
        for (yi, &y0) in ys.iter().enumerate() {
            for (xi, &x0) in xs.iter().enumerate() {
                if !want[yi * xs.len() + xi] {
                    continue;
                }
                let (x1, y1) = ((x0 + size).min(hi.w), (y0 + size).min(hi.h));
                let (tw, th) = (x1 - x0, y1 - y0);
                let mut data = Vec::with_capacity(tw * th * 3);
                for y in y0..y1 {
                    for &v in &hi.data[y * hi.w + x0..y * hi.w + x1] {
                        data.extend_from_slice(&[v, v, v]);
                    }
                }
                let tile = Img {
                    w: tw,
                    h: th,
                    ch: 3,
                    data,
                };
                let ((ax, bx), (ay, by)) = (cx[xi], cy[yi]);
                cores.push([ax / s, ay / s, bx / s, by / s]);
                for mut r in self.run_image_in(&tile, true, None)? {
                    let (gx, gy) = (
                        (r.bbox[0] + r.bbox[2]) / 2.0 + x0 as f32,
                        (r.bbox[1] + r.bbox[3]) / 2.0 + y0 as f32,
                    );
                    if !(ax <= gx && gx < bx && ay <= gy && gy < by) {
                        continue;
                    }
                    const EDGE: f32 = 6.0;
                    let cut = (r.bbox[0] <= EDGE && x0 > 0)
                        || (r.bbox[2] >= tw as f32 - EDGE && x1 < hi.w)
                        || (r.bbox[1] <= EDGE && y0 > 0)
                        || (r.bbox[3] >= th as f32 - EDGE && y1 < hi.h);
                    page::shift_result(&mut r, x0 as f32, y0 as f32);
                    page::scale_result(&mut r, 1.0 / s);
                    out.push((r, cut));
                }
            }
        }
        let fine = page::dedup_tiled(out);
        let inter = |a: &[f32; 4], b: &[f32; 4]| {
            (a[2].min(b[2]) - a[0].max(b[0])).max(0.0) * (a[3].min(b[3]) - a[1].max(b[1])).max(0.0)
        };
        let area = |a: &[f32; 4]| (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
        let in_cores = |r: &OcrResult| {
            let (mx, my) = ((r.bbox[0] + r.bbox[2]) / 2.0, (r.bbox[1] + r.bbox[3]) / 2.0);
            cores
                .iter()
                .any(|c| c[0] <= mx && mx < c[2] && c[1] <= my && my < c[3])
        };
        // Pass-1 small lines a high-res reading covers (a third of their box) are replaced.
        // Pass-1 large lines (headlines, but also boxes that ran two body lines together) are
        // replaced by the high-res pieces inside them when those read at least as confidently,
        // by character-weighted confidence, else they stay and the pieces go.
        let wconf = |rs: &[&OcrResult]| {
            let n: f32 = rs.iter().map(|r| r.text.chars().count() as f32).sum();
            rs.iter()
                .map(|r| r.confidence * r.text.chars().count() as f32)
                .sum::<f32>()
                / n.max(1.0)
        };
        let cover = env("LP_HIRES_COVER", 0.33);
        let mut drop_fine = vec![false; fine.len()];
        let mut replaced = 0usize;
        let mut large_kept = 0usize;
        let mut large_replaced = 0usize;
        let mut kept: Vec<OcrResult> = Vec::new();
        for r in pass1 {
            if is_small(&r) {
                if in_cores(&r)
                    && fine.iter().any(|f| {
                        let i = inter(&f.bbox, &r.bbox);
                        i > cover * area(&r.bbox) || i > 0.5 * area(&f.bbox)
                    })
                {
                    replaced += 1;
                } else {
                    kept.push(r);
                }
                continue;
            }
            let pieces: Vec<usize> = (0..fine.len())
                .filter(|&j| inter(&fine[j].bbox, &r.bbox) > 0.5 * area(&fine[j].bbox))
                .collect();
            if pieces.is_empty() {
                kept.push(r);
                continue;
            }
            let pr: Vec<&OcrResult> = pieces.iter().map(|&j| &fine[j]).collect();
            if wconf(&pr) >= r.confidence {
                large_replaced += 1;
                replaced += 1;
            } else {
                for &j in &pieces {
                    drop_fine[j] = true;
                }
                large_kept += 1;
                kept.push(r);
            }
        }
        let n_fine = fine.len();
        let mut res: Vec<OcrResult> = fine
            .into_iter()
            .zip(drop_fine)
            .filter_map(|(f, d)| (!d).then_some(f))
            .collect();
        let added = res.len();
        eprintln!(
            "[hires] scale x{:.2} small lines {}/{} tiles {}/{} ({}px, overlap {}) hires lines {} -> added {} replaced {} (large: {} replaced, {} kept) kept-pass1 {} ({:.0} ms)",
            s,
            n_small,
            kept.len() + replaced,
            cores.len(),
            want.len(),
            size,
            overlap,
            n_fine,
            added,
            replaced,
            large_replaced,
            large_kept,
            kept.len(),
            t0.elapsed().as_secs_f64() * 1000.0
        );
        res.extend(kept);
        res.sort_by(|a, b| {
            a.bbox[1]
                .total_cmp(&b.bbox[1])
                .then(a.bbox[0].total_cmp(&b.bbox[0]))
        });
        Ok(res)
    }

    /// A page of small print too large for the detector's passes, read in overlapping tiles. Each
    /// tile goes through the whole page pipeline ([`Self::run_image`]) at full resolution, and a
    /// line is kept from the one tile whose core holds its centre: a tile's core is the tile minus
    /// half the overlap on every side it shares with another tile, so the cores partition the page.
    /// A line one tile sees whole and its neighbour sees cut has two different centres, so both
    /// can pass; [`page::dedup_tiled`] keeps one.
    /// `first`: the whole page's first-pass boxes. Its large lines (headlines, mastheads) are
    /// wider than the tile overlap and come back cut from the tiles, so they are also read once
    /// at page scale ([`Self::with_large_lines`]).
    fn run_tiled(
        &self,
        img: &Img,
        t: Tiling,
        first: &[Quad],
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let t = match std::env::var("LP_TILE_REF")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
        {
            Some(r) if (img.w.max(img.h) as f32) > r => {
                let s = img.w.max(img.h) as f32 / r;
                let t2 = Tiling {
                    size: (t.size as f32 * s) as usize,
                    overlap: (t.overlap as f32 * s) as usize,
                };
                eprintln!(
                    "[srcres] img {}x{} tiles scaled x{:.2}: size {} overlap {}",
                    img.w, img.h, s, t2.size, t2.overlap
                );
                t2
            }
            _ => t,
        };
        // LP_TILE_VOTE: every line lies whole in several overlapping tiles, each detecting and
        // framing it on its own; keep the reading that agrees most with all of them (medoid)
        let tile_vote = std::env::var("LP_TILE_VOTE").is_ok();
        let mut views: Vec<OcrResult> = Vec::new();
        let xs = page::tile_starts(img.w, t.size, t.overlap);
        let ys = page::tile_starts(img.h, t.size, t.overlap);
        // (result, whether it touches an edge its tile shares with another tile: maybe cut)
        let mut out: Vec<(OcrResult, bool)> = Vec::new();
        for (yi, &y0) in ys.iter().enumerate() {
            let y1 = (y0 + t.size).min(img.h);
            let (cy0, cy1) = page::tile_core(&ys, yi, img.h, t.size);
            for (xi, &x0) in xs.iter().enumerate() {
                let x1 = (x0 + t.size).min(img.w);
                let (cx0, cx1) = page::tile_core(&xs, xi, img.w, t.size);
                let tile = img.crop_rect(x0, y0, x1, y1);
                let dump = std::env::var("LP_TILE_DUMP").ok() == Some(format!("{xi},{yi}"));
                if dump {
                    let _ = image::GrayImage::from_raw(
                        tile.w as u32,
                        tile.h as u32,
                        tile.data.iter().step_by(tile.ch).copied().collect(),
                    )
                    .map(|g| g.save("/tmp/lp_tile_dump.png"));
                    eprintln!(
                        "[tiledump] tile ({xi},{yi}) at x {x0}-{x1} y {y0}-{y1}, core x {cx0:.0}-{cx1:.0} y {cy0:.0}-{cy1:.0}"
                    );
                }
                for mut r in self.run_image_in(&tile, true, None)? {
                    if tile_vote {
                        const E2: f32 = 6.0;
                        let (tw, th) = ((x1 - x0) as f32, (y1 - y0) as f32);
                        let cut = (r.bbox[0] <= E2 && x0 > 0)
                            || (r.bbox[2] >= tw - E2 && x1 < img.w)
                            || (r.bbox[1] <= E2 && y0 > 0)
                            || (r.bbox[3] >= th - E2 && y1 < img.h);
                        if !cut && !r.faint {
                            let mut c = r.clone();
                            page::shift_result(&mut c, x0 as f32, y0 as f32);
                            views.push(c);
                        }
                    }
                    if dump {
                        eprintln!(
                            "[tiledump]   y {:4.0}-{:4.0} x {:4.0}-{:4.0} c {:.2} {:?}",
                            r.bbox[1] + y0 as f32,
                            r.bbox[3] + y0 as f32,
                            r.bbox[0] + x0 as f32,
                            r.bbox[2] + x0 as f32,
                            r.confidence,
                            r.text
                        );
                    }
                    let (gx, gy) = (
                        (r.bbox[0] + r.bbox[2]) / 2.0 + x0 as f32,
                        (r.bbox[1] + r.bbox[3]) / 2.0 + y0 as f32,
                    );
                    if !(cx0 <= gx && gx < cx1 && cy0 <= gy && gy < cy1) {
                        continue;
                    }
                    const EDGE: f32 = 6.0;
                    let (tw, th) = ((x1 - x0) as f32, (y1 - y0) as f32);
                    let cut = (r.bbox[0] <= EDGE && x0 > 0)
                        || (r.bbox[2] >= tw - EDGE && x1 < img.w)
                        || (r.bbox[1] <= EDGE && y0 > 0)
                        || (r.bbox[3] >= th - EDGE && y1 < img.h);
                    page::shift_result(&mut r, x0 as f32, y0 as f32);
                    out.push((r, cut));
                }
            }
        }
        let mut out = page::dedup_tiled(out);
        if tile_vote {
            if std::env::var("LP_TILE_VOTE_PAGE").is_ok() {
                views.extend(
                    self.run_image_in(img, false, None)?
                        .into_iter()
                        .filter(|r| !r.faint),
                );
            }
            if std::env::var("LP_TILE_VOTE_BASE").as_deref() == Ok("page") {
                // lines from the whole page (no fragments at tile edges); tiles only vote on text
                let mut base = self.run_image_in(img, false, None)?;
                base = tile_medoid(base, &views);
                base.sort_by(|a, b| {
                    a.bbox[1]
                        .total_cmp(&b.bbox[1])
                        .then(a.bbox[0].total_cmp(&b.bbox[0]))
                });
                return Ok(base);
            }
            out = tile_medoid(out, &views);
        }
        let large = page::large_lines(first, TILE_LARGE_LINE);
        if !large.is_empty() {
            out = self.with_large_lines(img, out, &large)?;
        }
        out.sort_by(|a, b| {
            a.bbox[1]
                .total_cmp(&b.bbox[1])
                .then(a.bbox[0].total_cmp(&b.bbox[0]))
        });
        Ok(out)
    }

    /// Read `large` (page-scale boxes of a tiled page) once on the whole page, and let each reading
    /// replace the tile readings of its pieces (centred in its box, at least [`LARGE_PIECE_H`] of
    /// its height) when it reads at least as confidently as they
    /// do, by character-weighted confidence. A large box that is really a few body lines run
    /// together, or a picture, reads worse than its tiles and changes nothing.
    fn with_large_lines(
        &self,
        img: &Img,
        mut out: Vec<OcrResult>,
        large: &[Quad],
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let (reads, flip, _, _) = self.read(img, large, None)?;
        if flip {
            // the tiles read upright: a page-scale vote for upside down is not to be trusted here
            return Ok(out);
        }
        for (quad, (text, conf, spans)) in large.iter().zip(reads) {
            if text.trim().is_empty() || (self.opts.junk && page::is_junk(&text, conf)) {
                continue;
            }
            let pts = if self.opts.orient {
                page::reading_frame(quad, false, false, img.w)
            } else {
                *quad
            };
            let (x0, y0, x1, y1) = page::bounds(&pts);
            // a tile reading of a piece of this line: centred in its box and of its type size (a
            // smaller line the box also covers, such as a date line under a masthead, stays)
            let inside = |r: &OcrResult| {
                let (gx, gy) = ((r.bbox[0] + r.bbox[2]) / 2.0, (r.bbox[1] + r.bbox[3]) / 2.0);
                x0 <= gx
                    && gx <= x1
                    && y0 <= gy
                    && gy <= y1
                    && r.bbox[3] - r.bbox[1] >= LARGE_PIECE_H * (y1 - y0)
            };
            let (mut num, mut den) = (0f32, 0f32);
            for r in out.iter().filter(|r| inside(r)) {
                let n = r.text.trim().chars().count() as f32;
                num += r.confidence * n;
                den += n;
            }
            if den > 0.0 && conf < num / den {
                continue;
            }
            out.retain(|r| !inside(r));
            let upright = pts[1][0] > pts[0][0]
                && (pts[1][1] - pts[0][1]).abs() < 0.2 * (pts[1][0] - pts[0][0]);
            let words = if upright {
                word_boxes(&text, &spans, &pts)
            } else {
                Vec::new()
            };
            out.push(OcrResult {
                text,
                bbox: [x0.trunc(), y0.trunc(), x1.trunc(), y1.trunc()],
                confidence: conf,
                polygon: Some(pts),
                words,
                rotation: None,
                faint: false,
            });
        }
        Ok(out)
    }

    /// OCR one RGB page image: the whole pipeline (detection, orientation, gutters, reading,
    /// filters).
    /// [`Self::run_image`]; `tile`: the image is one tile of a page already read upright, so it
    /// makes no orientation decision of its own (a tile of a few lines can look sideways).
    /// `first`: the first detection pass, when the caller already ran it on `img0`.
    fn run_image_in(
        &self,
        img0: &Img,
        tile: bool,
        first: Option<det::FirstPass>,
    ) -> Result<Vec<OcrResult>, OcriaError> {
        let tile_det_scale = std::env::var("LP_TILE_DET_SCALE")
            .ok()
            .and_then(|v| v.parse::<f32>().ok());
        let (mut boxes, mut faint) = match (first, tile_det_scale) {
            (Some(first), _) => self.det.detect_with_faint_from(img0, first)?,
            // experiment: detect a tile at `scale` of its size (boxes come back in tile pixels)
            (None, Some(sc)) if tile => {
                let side = ((img0.w.max(img0.h) as f32 * sc) as usize / 32 * 32).max(64);
                let f = self.det.detect_at(img0, side)?;
                self.det.detect_with_faint_from(img0, f)?
            }
            (None, _) => self.det.detect_with_faint(img0)?,
        };
        let mut sideways = false;
        let mut flip_hint: Option<bool> = None;
        let mut turned: Option<Img> = None;
        let tall = page::mostly_tall(&boxes);
        if self.opts.orient && !tile && (page::looks_sideways(&boxes) || tall) {
            // maybe a page scanned on its side: detect again a quarter turn counter-clockwise and
            // keep that when it finds far more lines (the router's flip vote finishes 270 deg)
            let t = img0.rot90(1);
            let tboxes = self.det.detect(&t)?;
            // a numeric table also has few long boxes, and turned, each stacked column of numbers
            // reads as one long line: the turn must also read better, not only find longer boxes
            // a page of upright boxes needs no line count: the turn must read clearly better
            let longer = page::long_lines(&tboxes) > 2 * page::long_lines(&boxes) + 5;
            let margin = if longer { 0.05 } else { 0.1 };
            if longer || tall {
                let (conf_t, flip_t) = self.sample_conf(&t, &tboxes)?;
                if conf_t > self.sample_conf(&img0, &boxes)?.0 + margin {
                    turned = Some(t);
                    boxes = tboxes;
                    faint.clear();
                    sideways = true;
                    // the sample's widest lines settle upside down (the whole page's vote can
                    // miss on a page of short digit boxes, reading "1985" as "S86I")
                    flip_hint = Some(flip_t);
                }
            }
        }
        let img = turned.as_ref().unwrap_or(img0);
        if self.opts.gutter && !(tile && std::env::var_os("LP_TILE_NOGUTTER").is_some()) {
            boxes = page::split_gutters(img, &boxes);
        }
        let (mut reads, mut flip, mut dom, orient_share) = if boxes.is_empty() {
            (Vec::new(), false, 0, [1.0, 0.0, 0.0, 0.0])
        } else {
            self.read(img, &boxes, flip_hint)?
        };
        // Dense small print on its side can merge into a few wide blobs that pass for lines,
        // so the box shapes above never suggest a turn; the read then comes out as garbage
        // with low confidence and few long lines, OR a 4-way router directly flags 90°/270°.
        let router_sideways = orient_share[1] + orient_share[3] > 0.55;
        let low_conf_sideways = boxes.len() >= SIDEWAYS_RETRY_MIN_BOXES
            && read_conf(&reads) < SIDEWAYS_RETRY_MAX_CONF
            && (page::long_lines(&boxes) as f32)
                <= SIDEWAYS_RETRY_MAX_LONG_SHARE * boxes.len() as f32;
        if self.opts.orient && !tile && !sideways && (router_sideways || low_conf_sideways) {
            let t = img0.rot90(1);
            let coarse = self.det.detect_coarse(&t)?;
            if router_sideways || page::long_lines(&coarse) > 2 * page::long_lines(&boxes) + 5 {
                let tboxes = self.det.detect(&t)?;
                let (conf_t, flip_t) = self.sample_conf(&t, &tboxes)?;
                let margin = if router_sideways {
                    0.08
                } else {
                    SIDEWAYS_RETRY_MARGIN
                };
                if conf_t > read_conf(&reads) + margin {
                    let t = turned.insert(t);
                    boxes = if self.opts.gutter
                        && !(tile && std::env::var_os("LP_TILE_NOGUTTER").is_some())
                    {
                        page::split_gutters(t, &tboxes)
                    } else {
                        tboxes
                    };
                    faint.clear();
                    sideways = true;
                    (reads, flip, dom, _) = self.read(t, &boxes, Some(flip_t))?;
                }
            }
        }
        let img = turned.as_ref().unwrap_or(img0);
        // a short token whose box reads as junk: read it again in its row's line band
        if self.opts.junk && !flip && !sideways {
            let mut retry: Vec<(usize, Quad)> = Vec::new();
            for (k, (q, (text, conf, _))) in boxes.iter().zip(&reads).enumerate() {
                if page::is_junk(text, *conf)
                    && let Some(r) = page::row_box(q, &boxes, img)
                {
                    retry.push((k, r));
                }
            }
            if !retry.is_empty() {
                let crops: Vec<Img> = retry.iter().map(|(_, b)| page::crop(img, b)).collect();
                let refs: Vec<&Img> = crops.iter().collect();
                let res = self.rec_for(dom).read(&refs)?;
                for ((k, _), (text, conf, _)) in retry.into_iter().zip(res) {
                    let text = page::clean_latin(&text);
                    // a detected box: the bar any detected box clears, not the faint one. It
                    // keeps its own box: the band is wider, and reaching into a column gutter
                    // it joins the lines either side into one
                    if conf > reads[k].1
                        && ((!page::is_junk(&text, conf) && page::is_short_token(&text))
                            || page::is_table_symbol(&text, conf))
                        && !page::in_gutter(&boxes[k], &boxes)
                    {
                        reads[k] = (text, conf, Vec::new());
                    }
                }
            }
        }
        let n_lines = boxes.len();
        // a cell's symbol in a row of text: no letter or digit, and still no junk
        let mut symbol: Vec<bool> = boxes
            .iter()
            .zip(&reads)
            .map(|(q, (text, conf, _))| {
                !flip
                    && !sideways
                    && page::is_table_symbol(text, *conf)
                    && page::row_box(q, &boxes, img).is_some()
                    && !page::in_gutter(q, &boxes)
            })
            .collect();
        if !faint.is_empty() && !flip {
            // with the page's recognizer: a lone glyph is too short for the router
            let crops: Vec<Img> = faint.iter().map(|b| page::crop(img, b)).collect();
            let refs: Vec<&Img> = crops.iter().collect();
            let res = self.rec_for(dom).read(&refs)?;
            for (quad, (text, conf, _)) in faint.into_iter().zip(res) {
                let text = page::clean_latin(&text);
                // a faint candidate sits in a row by construction
                let sym = page::is_table_symbol(&text, conf);
                if ((conf >= FAINT_CONF && page::is_short_token(&text)) || sym)
                    && !page::in_gutter(&quad, &boxes[..n_lines])
                {
                    boxes.push(quad);
                    reads.push((text, conf, Vec::new()));
                    symbol.push(sym);
                }
            }
        }
        let mut out = Vec::new();
        for (k, (quad, (text, conf, spans))) in boxes.iter().zip(reads).enumerate() {
            if text.trim().is_empty()
                || (self.opts.junk && page::is_junk(&text, conf) && !symbol[k])
            {
                continue;
            }
            let pts = if self.opts.orient {
                page::reading_frame(quad, flip, sideways, img0.w)
            } else {
                *quad
            };
            let (mut x1, mut y1, mut x2, mut y2) = (
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            );
            for p in &pts {
                x1 = x1.min(p[0]);
                y1 = y1.min(p[1]);
                x2 = x2.max(p[0]);
                y2 = y2.max(p[1]);
            }
            // upright lines only: merging places a rotated result's word boxes in another frame
            let upright = !flip
                && !sideways
                && pts[1][0] > pts[0][0]
                && (pts[1][1] - pts[0][1]).abs() < 0.2 * (pts[1][0] - pts[0][0]);
            let words = if upright {
                word_boxes(&text, &spans, &pts)
            } else {
                Vec::new()
            };
            out.push(OcrResult {
                text,
                // the server sends int() of each extent
                bbox: [x1.trunc(), y1.trunc(), x2.trunc(), y2.trunc()],
                confidence: conf,
                polygon: Some(pts),
                words,
                rotation: None,
                faint: k >= n_lines,
            });
        }
        Ok(out)
    }

    fn rec_for(&self, group: usize) -> &Recognizer {
        &self.recs[group]
    }

    /// Mean reading confidence over the widest boxes (up to 24), weighted by text length: how
    /// well the page reads in this frame.
    fn sample_conf(&self, img: &Img, boxes: &[Quad]) -> Result<(f32, bool), OcriaError> {
        let mut by_w: Vec<&Quad> = boxes.iter().collect();
        let width = |q: &Quad| {
            let xs = q.iter().map(|p| p[0]);
            xs.clone().fold(f32::NEG_INFINITY, f32::max) - xs.fold(f32::INFINITY, f32::min)
        };
        by_w.sort_by(|a, b| width(b).total_cmp(&width(a)));
        let sample: Vec<Quad> = by_w.into_iter().take(24).copied().collect();
        if sample.is_empty() {
            return Ok((0.0, false));
        }
        let (reads, flip, _, _) = self.read(img, &sample, None)?;
        let (mut num, mut den) = (0f32, 0f32);
        for (t, c, _) in &reads {
            let n = t.trim().chars().count().max(1) as f32;
            num += c * n;
            den += n;
        }
        Ok((if den > 0.0 { num / den } else { 0.0 }, flip))
    }

    /// Readings per box, whether the page was read upside down (`server.read`) and the page's
    /// script group.
    fn read(
        &self,
        img: &Img,
        boxes: &[Quad],
        flip_hint: Option<bool>,
    ) -> Result<PageReads, OcriaError> {
        let mut crops: Vec<Img> = boxes.iter().map(|b| page::crop(img, b)).collect();
        let (mut groups, flip, share, orient_share) = self.router.route(&crops)?;
        let flip = flip_hint.unwrap_or(flip);
        if flip {
            crops = crops.iter().map(|c| c.rot90(2)).collect();
        }
        let n = crops.len();
        let mut out: Vec<rec::Read> = vec![(String::new(), 0f32, Vec::new()); n];
        let subset = |idx: &[usize]| -> Vec<&Img> { idx.iter().map(|&i| &crops[i]).collect() };
        for gi in 0..GROUPS.len() {
            let idx: Vec<usize> = (0..n).filter(|&i| groups[i] == gi).collect();
            if idx.is_empty() {
                continue;
            }
            for (&i, res) in idx.iter().zip(self.rec_for(gi).read(&subset(&idx))?) {
                out[i] = res;
            }
        }
        let mut dom = page::majority(&groups);
        // a routed reading this confident is a real reading, not the 0.5-0.7 junk of the wrong recognizer
        const KEEP_CONF: f32 = 0.75;
        if self.opts.rescue && dom == 0 {
            // a whole page of another script sent to the Latin recognizer reads as confident-
            // looking junk at 0.5-0.7; the right recognizer then scores 0.83-0.90
            const RESCUE_CONF: f64 = 0.75;
            const RESCUE_MARGIN: f64 = 0.15;
            // Only scripts the router saw a fair share of are tried. A page that needs the rescue
            // still carries its script in the router's shares (0.49 on the bilingual XFUND form
            // it fixes), while low-confidence Latin regions (chart labels, logos) carry almost
            // none: trying every script there switched them to other-script junk and made the
            // slowest pages ~13% slower.
            const RESCUE_SHARE: f64 = 0.2;
            let lat: Vec<usize> = (0..n).filter(|&i| groups[i] == dom).collect();
            if !lat.is_empty() && share[1..].iter().any(|&s| s >= RESCUE_SHARE) {
                let lat_conf = mean(lat.iter().map(|&i| out[i].1));
                if lat_conf < RESCUE_CONF {
                    let sample: Vec<usize> = lat.iter().copied().take(40).collect();
                    let (mut best, mut best_conf) = (None, lat_conf + RESCUE_MARGIN);
                    for gi in (1..GROUPS.len()).filter(|&gi| share[gi] >= RESCUE_SHARE) {
                        let c = mean(
                            self.rec_for(gi)
                                .read(&subset(&sample))?
                                .into_iter()
                                .map(|r| r.1),
                        );
                        if c >= best_conf {
                            best = Some(gi);
                            best_conf = c;
                        }
                    }
                    if let Some(gi) = best {
                        for (&i, res) in lat.iter().zip(self.rec_for(gi).read(&subset(&lat))?) {
                            // per line: a bilingual page keeps its confident Latin lines
                            if !(out[i].1 >= KEEP_CONF && out[i].1 >= res.1) {
                                out[i] = res;
                                groups[i] = gi;
                            }
                        }
                        dom = gi;
                    }
                }
            }
            // Per-line rescue when the page stays Latin: a map or form mixing English labels and noise boxes with
            // another script keeps the sample's mean below the page bar, though each line of that script reads at
            // 0.85-0.95 with its own recognizer. Every Latin-routed line on a page carrying the script's share is
            // re-read, not only weak ones: Armenian (ո h ս ...) reads as plausible Latin at 0.75+. A switch needs the
            // margin and the script's own characters, so English lines on a bilingual page stay Latin.
            if dom == 0 {
                const LINE_MARGIN: f32 = 0.1;
                const LINE_SHARE: f64 = 0.15;
                const LINE_CONF: f32 = 0.8;
                for gi in (1..GROUPS.len()).filter(|&gi| share[gi] >= LINE_SHARE) {
                    let weak: Vec<usize> = (0..n).filter(|&i| groups[i] == 0).collect();
                    if weak.is_empty() {
                        break;
                    }
                    for (&i, res) in weak.iter().zip(self.rec_for(gi).read(&subset(&weak))?) {
                        // a real line of the script reads at 0.83-0.95; specks and smudges on old scans read as
                        // 2-character CJK at 0.1-0.77, a margin above the Latin junk they replace
                        if res.1 >= out[i].1 + LINE_MARGIN
                            && res.1 >= LINE_CONF
                            && page::script_chars(gi, &res.0) >= 3
                            && page::script_chars(gi, &res.0) > page::latin_letters(&res.0)
                        {
                            out[i] = res;
                            groups[i] = gi;
                        }
                    }
                }
            }
        }
        // lines routed away from the page's script are read with the page's recognizer too;
        // the off-script reading must win clearly
        let odd: Vec<usize> = (0..n).filter(|&i| groups[i] != dom).collect();
        if !odd.is_empty() {
            for (&i, res) in odd.iter().zip(self.rec_for(dom).read(&subset(&odd))?) {
                // A confident reading in the routed script stands: the page's recognizer cannot write
                // that script (Latin drops CJK characters, CJK misspells English) and still scores high.
                // ... and is mostly that script: "REPՍBLQՍE" is a Latin line the world recognizer read
                let routed_ok = out[i].1 >= KEEP_CONF
                    && page::script_chars(groups[i], &out[i].0) >= 2
                    && page::script_chars(groups[i], &out[i].0) > page::latin_letters(&out[i].0);
                let replace = !routed_ok
                    && (out[i].1 < res.1 + 0.1 || page::script_chars(groups[i], &out[i].0) < 3);
                if replace {
                    out[i] = res;
                }
            }
        }
        // every line, not only Latin-routed ones: lines re-read by the page's Latin recognizer keep
        // their routed group, and the world recognizer writes Latin lines with lookalikes
        for o in out.iter_mut() {
            o.0 = page::clean_latin(&o.0);
        }
        Ok((out, flip, dom, orient_share))
    }
}

/// Word boxes from the recognizer's word spans (shares of the line along its reading direction),
/// placed on the line's quad (top-left, top-right, bottom-right, bottom-left in reading order).
/// Empty unless there is one span per word of the final text: cleanup that merged or split words
/// leaves the line one box.
fn lev_chars(a: &[char], b: &[char]) -> usize {
    let mut p: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut c = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            c.push((p[j + 1] + 1).min(c[j] + 1).min(p[j] + (ca != cb) as usize));
        }
        p = c;
    }
    p[b.len()]
}

/// For each kept line, the readings of the same line from other tiles (same vertical band,
/// same left and right ends within half a line height); keep their medoid.
fn tile_medoid(mut out: Vec<OcrResult>, views: &[OcrResult]) -> Vec<OcrResult> {
    let (mut changed, mut nv) = (0usize, 0usize);
    for r in out.iter_mut() {
        if r.faint {
            continue;
        }
        let h = r.bbox[3] - r.bbox[1];
        let same = |v: &&OcrResult| {
            let ov = r.bbox[3].min(v.bbox[3]) - r.bbox[1].max(v.bbox[1]);
            let hv = v.bbox[3] - v.bbox[1];
            ov > 0.6 * h.min(hv)
                && (v.bbox[0] - r.bbox[0]).abs() < 0.5 * h
                && (v.bbox[2] - r.bbox[2]).abs() < 0.5 * h
        };
        let mut cands: Vec<&OcrResult> = views.iter().filter(same).collect();
        if cands.len() < 2 {
            continue;
        }
        nv += cands.len();
        cands.insert(0, &*r);
        let cs: Vec<Vec<char>> = cands.iter().map(|c| c.text.chars().collect()).collect();
        let best = (0..cands.len())
            .min_by_key(|&a| (cs.iter().map(|b| lev_chars(&cs[a], b)).sum::<usize>(), a))
            .unwrap();
        if best != 0 && cands[best].text != r.text {
            let c = cands[best].clone();
            changed += 1;
            r.text = c.text;
            r.confidence = c.confidence;
            r.words = c.words;
        }
    }
    eprintln!(
        "[tilevote] {} lines, {:.1} views/line, {} changed",
        out.len(),
        nv as f32 / out.len().max(1) as f32,
        changed
    );
    out
}

fn word_boxes(text: &str, spans: &[(f32, f32)], pts: &[[f32; 2]; 4]) -> Vec<crate::ocr::OcrWord> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 2 || words.len() != spans.len() {
        return Vec::new();
    }
    let at =
        |a: [f32; 2], b: [f32; 2], f: f32| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
    words
        .iter()
        .zip(spans)
        .map(|(w, &(f0, f1))| {
            let q = [
                at(pts[0], pts[1], f0),
                at(pts[0], pts[1], f1),
                at(pts[3], pts[2], f1),
                at(pts[3], pts[2], f0),
            ];
            let xs = q.iter().map(|p| p[0]);
            let ys = q.iter().map(|p| p[1]);
            crate::ocr::OcrWord {
                text: w.to_string(),
                bbox: [
                    xs.clone().fold(f32::INFINITY, f32::min),
                    ys.clone().fold(f32::INFINITY, f32::min),
                    xs.fold(f32::NEG_INFINITY, f32::max),
                    ys.fold(f32::NEG_INFINITY, f32::max),
                ],
            }
        })
        .collect()
}

/// np.mean over Python floats.
fn mean(v: impl Iterator<Item = f32>) -> f64 {
    let (s, n) = v.fold((0f64, 0usize), |(s, n), x| (s + x as f64, n + 1));
    if n == 0 { f64::NAN } else { s / n as f64 }
}

#[cfg(not(target_arch = "wasm32"))]
impl OcrEngine for OcriaEngine {
    fn name(&self) -> &str {
        "ocria-nano"
    }

    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        image_data: &'c [u8],
        width: u32,
        height: u32,
        options: &'b OcrOptions,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<OcrResult>, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            self.run_with(
                image_data,
                width,
                height,
                options.tiling,
                options.hires.as_deref(),
            )
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl OcrEngine for OcriaEngine {
    fn name(&self) -> &str {
        "ocria-nano"
    }

    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        image_data: &'c [u8],
        width: u32,
        height: u32,
        options: &'b OcrOptions,
    ) -> super::OcrFuture<'a> {
        Box::pin(async move {
            self.run_with(
                image_data,
                width,
                height,
                options.tiling,
                options.hires.as_deref(),
            )
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

/// One recognizer's files: the model, its charset (`rec_<group>.charset.json`) and the
/// optional `rec_<group>.meta.json`.
#[cfg(target_arch = "wasm32")]
pub struct RecModel {
    pub onnx: Vec<u8>,
    pub charset: Vec<u8>,
    pub meta: Option<Vec<u8>>,
}

/// An ocria-nano package's files as bytes ([`OcriaEngine::from_models`]).
#[cfg(target_arch = "wasm32")]
pub struct OcriaModels {
    /// `det.onnx` and the optional `det.meta.json`.
    pub det: Vec<u8>,
    pub det_meta: Option<Vec<u8>>,
    /// `router.onnx`.
    pub router: Vec<u8>,
    pub latin: RecModel,
    pub cjk: Option<RecModel>,
    pub rtl: Option<RecModel>,
    pub world: Option<RecModel>,
}

/// Where ocria-nano's model directory lives: `$LITEPARSE_MODEL_DIR/ocria-nano`, else
/// `~/.cache/liteparse/models/ocria-nano` (`%LOCALAPPDATA%\liteparse\models` on Windows).
#[cfg(not(target_arch = "wasm32"))]
pub fn default_model_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LITEPARSE_MODEL_DIR") {
        return Some(PathBuf::from(d).join("ocria-nano"));
    }
    #[cfg(windows)]
    let base =
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("liteparse").join("models"));
    #[cfg(not(windows))]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/liteparse/models"));
    base.map(|b| b.join("ocria-nano"))
}

/// Whether a complete ocria-nano package is installed (models + runtime), checked once per
/// process: an installed package makes ocria-nano the default OCR backend.
#[cfg(not(target_arch = "wasm32"))]
pub fn installed() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        default_model_dir().is_some_and(|d| {
            d.join(DETECTOR_FILE).exists()
                && (std::env::var_os("ORT_DYLIB_PATH").is_some()
                    || d.join("runtime").join(RUNTIME_LIB).exists())
        })
    })
}

/// The process-wide engine as an [`OcrEngine`] that loads on its first page: documents that
/// need no OCR never load ONNX Runtime or the models.
#[cfg(not(target_arch = "wasm32"))]
pub struct LazyEngine;

/// [`LazyEngine`] once the package is known to be there (the check is a few file lookups;
/// loading waits for the first OCR'd page).
#[cfg(not(target_arch = "wasm32"))]
pub fn lazy_engine() -> Result<Arc<LazyEngine>, LiteParseError> {
    if !installed() {
        // the same message the load would give
        shared_engine()?;
    }
    Ok(Arc::new(LazyEngine))
}

#[cfg(not(target_arch = "wasm32"))]
impl OcrEngine for LazyEngine {
    fn name(&self) -> &str {
        "ocria-nano"
    }

    fn recognize<'a, 'b: 'a, 'c: 'a>(
        &'a self,
        image_data: &'c [u8],
        width: u32,
        height: u32,
        options: &'b OcrOptions,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<OcrResult>, Box<dyn std::error::Error + Send + Sync>>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let engine = shared_engine()
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            engine
                .run_with(
                    image_data,
                    width,
                    height,
                    options.tiling,
                    options.hires.as_deref(),
                )
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

/// ONNX Runtime's shared-library file name on this platform.
#[cfg(not(target_arch = "wasm32"))]
pub const RUNTIME_LIB: &str = if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else if cfg!(windows) {
    "onnxruntime.dll"
} else {
    "libonnxruntime.so"
};

/// Load ONNX Runtime for the model package in `dir` (`ORT_DYLIB_PATH`, else `<dir>/runtime/`), as
/// the OCR engine does, for other in-process models of the package (LayoutNet). `false` when the
/// runtime isn't there or doesn't load.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn runtime_for_package(dir: &Path) -> bool {
    let runtime = match std::env::var_os("ORT_DYLIB_PATH") {
        Some(p) => PathBuf::from(p),
        None => dir.join("runtime").join(RUNTIME_LIB),
    };
    runtime.exists() && init_runtime(Some(&runtime), 0).is_ok()
}

/// The process-wide engine, loaded on first use from [`default_model_dir`]; ONNX Runtime from
/// `ORT_DYLIB_PATH`, else `<model dir>/runtime/`.
#[cfg(not(target_arch = "wasm32"))]
pub fn shared_engine() -> Result<Arc<OcriaEngine>, LiteParseError> {
    static ENGINE: OnceLock<Result<Arc<OcriaEngine>, String>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let dir = default_model_dir().ok_or("no home directory to find the ocria-nano models in")?;
            if !dir.join(DETECTOR_FILE).exists() {
                return Err(format!(
                    "ocria-nano models not found in {}; download them with `lit models pull ocria-nano`",
                    dir.display()
                ));
            }
            let runtime = match std::env::var_os("ORT_DYLIB_PATH") {
                Some(p) => PathBuf::from(p),
                None => dir.join("runtime").join(RUNTIME_LIB),
            };
            if !runtime.exists() {
                return Err(format!(
                    "ONNX Runtime not found at {}; run `lit models pull ocria-nano` again",
                    runtime.display()
                ));
            }
            OcriaEngine::load(&dir, Some(&runtime), OcriaOptions::default())
                .map(Arc::new)
                .map_err(|e| e.to_string())
        })
        .clone()
        .map_err(LiteParseError::Ocr)
}

#[cfg(test)]
mod tests {
    use super::read_conf;

    #[test]
    fn read_conf_weights_by_characters() {
        let reads = vec![
            ("a long confident line".to_string(), 0.9, Vec::new()),
            ("x".to_string(), 0.1, Vec::new()),
        ];
        let c = read_conf(&reads);
        assert!(c > 0.85 && c < 0.9, "{c}");
        assert_eq!(read_conf(&[]), 0.0);
    }
}
