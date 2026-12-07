//! Optional display-math reader (`mr_enc.onnx` + `mr_dec.onnx` + `mr.vocab.json`).
//!
//! Runs strictly on scanned/OCR pages inside LayoutNet `"Formula"` blocks (never on born-digital
//! PDFs where `tex_math.rs` already reads glyph positions, and zero cost when the ONNX files are
//! absent from the model directory).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ort::session::Session;
use ort::value::Tensor;

use super::img::{Img, resize_area, resize_linear};
use super::{default_model_dir, pool, runtime_for_package};

const H: usize = 80;
const MAX_W: usize = 1280;
const MAX_LEN: usize = 160;
const BOS: i64 = 1;
const EOS: i64 = 2;
const DEC_LAYERS: usize = 3;
const HEADS: usize = 4;
const HEAD_DIM: usize = 64;

/// Optional 2-stage KV-cached ONNX display math reader.
pub struct MathReader {
    enc_path: PathBuf,
    dec_path: PathBuf,
    enc_idle: Mutex<Vec<Session>>,
    dec_idle: Mutex<Vec<Session>>,
    vocab: Vec<String>,
}

impl MathReader {
    /// Process-wide reader loaded once from `$LITEPARSE_MODEL_DIR/ocria-nano` (or cache),
    /// returning `None` cleanly when `mr_enc.onnx` / `mr_dec.onnx` / `mr.vocab.json` are absent.
    pub fn global() -> Option<&'static Self> {
        static READER: OnceLock<Option<MathReader>> = OnceLock::new();
        READER
            .get_or_init(|| {
                let dir = default_model_dir()?;
                Self::load(&dir)
            })
            .as_ref()
    }

    pub fn load(dir: &Path) -> Option<Self> {
        let enc_path = dir.join("mr_enc.onnx");
        let dec_path = dir.join("mr_dec.onnx");
        let vocab_path = dir.join("mr.vocab.json");
        if !enc_path.exists() || !dec_path.exists() || !vocab_path.exists() {
            return None;
        }
        if !runtime_for_package(dir) {
            return None;
        }
        let raw = std::fs::read_to_string(&vocab_path).ok()?;
        let vocab: Vec<String> = serde_json::from_str(&raw).ok()?;
        if vocab.len() < 8 {
            return None;
        }
        let enc = pool::open(&enc_path, Some(1)).ok()?;
        let dec = pool::open(&dec_path, Some(1)).ok()?;
        Some(Self {
            enc_path,
            dec_path,
            enc_idle: Mutex::new(vec![enc]),
            dec_idle: Mutex::new(vec![dec]),
            vocab,
        })
    }

    /// Decode a cropped grayscale formula image `(grey, w, h)` into a LaTeX string.
    /// Returns `None` if the crop is blank, ONNX inference fails, or decoding degenerates.
    pub fn read(&self, grey: &[u8], w: usize, h: usize) -> Option<String> {
        let (inp, pad_w) = prep_input(grey, w, h)?;

        let mut enc_sess = match self.enc_idle.lock().ok()?.pop() {
            Some(s) => s,
            None => pool::open(&self.enc_path, Some(1)).ok()?,
        };
        let enc_res = (|| -> Option<(usize, Vec<f32>, Vec<f32>)> {
            let t_img = Tensor::from_array(([1usize, 1, H, pad_w], inp)).ok()?;
            let out = enc_sess.run(ort::inputs!["img" => t_img]).ok()?;
            let (s_ck, ck) = out["ck"].try_extract_tensor::<f32>().ok()?;
            let (_, cv) = out["cv"].try_extract_tensor::<f32>().ok()?;
            let s_len = s_ck.get(2).copied().unwrap_or(0) as usize;
            if s_len == 0 {
                return None;
            }
            Some((s_len, ck.to_vec(), cv.to_vec()))
        })();
        if let Ok(mut idle) = self.enc_idle.lock() {
            idle.push(enc_sess);
        }
        let (s_len, ck, cv) = enc_res?;

        let mut dec_sess = match self.dec_idle.lock().ok()?.pop() {
            Some(s) => s,
            None => pool::open(&self.dec_path, Some(1)).ok()?,
        };
        let dec_res = (|| -> Option<Vec<usize>> {
            let mut pk: Vec<f32> = Vec::new();
            let mut pv: Vec<f32> = Vec::new();
            let mut t_len: usize = 0;
            let mut cur_tok: i64 = BOS;
            let mut ids: Vec<usize> = Vec::with_capacity(64);
            let mut repeat_run: usize = 0;
            let mut last_id: usize = usize::MAX;
            for step in 0..(MAX_LEN - 1) {
                let t_tok = Tensor::from_array(([1usize], vec![cur_tok])).ok()?;
                let t_step = Tensor::from_array(([1usize], vec![step as i64])).ok()?;
                let t_pk = Tensor::from_array(([DEC_LAYERS, HEADS, t_len, HEAD_DIM], pk)).ok()?;
                let t_pv = Tensor::from_array(([DEC_LAYERS, HEADS, t_len, HEAD_DIM], pv)).ok()?;
                let t_ck =
                    Tensor::from_array(([DEC_LAYERS, HEADS, s_len, HEAD_DIM], ck.clone())).ok()?;
                let t_cv =
                    Tensor::from_array(([DEC_LAYERS, HEADS, s_len, HEAD_DIM], cv.clone())).ok()?;
                let out = dec_sess
                    .run(ort::inputs![
                        "tok_id" => t_tok,
                        "step_idx" => t_step,
                        "past_k" => t_pk,
                        "past_v" => t_pv,
                        "ck" => t_ck,
                        "cv" => t_cv,
                    ])
                    .ok()?;
                let (_, logits) = out["logits"].try_extract_tensor::<f32>().ok()?;
                let (_, nk) = out["new_k"].try_extract_tensor::<f32>().ok()?;
                let (_, nv) = out["new_v"].try_extract_tensor::<f32>().ok()?;
                let mut best_i = 0usize;
                let mut best_v = f32::NEG_INFINITY;
                for (i, &v) in logits.iter().enumerate() {
                    if v > best_v {
                        best_v = v;
                        best_i = i;
                    }
                }
                if best_i as i64 == EOS {
                    break;
                }
                if best_i == last_id {
                    repeat_run += 1;
                    if repeat_run >= 8 {
                        // Degenerate repetition loop (e.g. \cdots\cdots...): bail out so the
                        // caller keeps the original OCR text instead of emitting garbage.
                        return None;
                    }
                } else {
                    last_id = best_i;
                    repeat_run = 1;
                }
                ids.push(best_i);
                cur_tok = best_i as i64;
                pk = nk.to_vec();
                pv = nv.to_vec();
                t_len += 1;
            }
            if ids.len() >= MAX_LEN - 2 {
                // Never hit <eos>: likely runaway decode.
                return None;
            }
            Some(ids)
        })();
        if let Ok(mut idle) = self.dec_idle.lock() {
            idle.push(dec_sess);
        }
        let ids = dec_res?;
        let toks: Vec<&str> = ids
            .into_iter()
            .filter_map(|i| {
                (i > 3)
                    .then(|| self.vocab.get(i).map(|s| s.as_str()))
                    .flatten()
            })
            .collect();
        let latex = detok(&toks);
        let trimmed = latex.trim();
        if trimmed.len() < 2 {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

/// Ink-crop, resize to `H = 80` (with 4px top/bottom margin, aspect-preserving), pad width to a
/// multiple of 32, and invert to `1.0 - px / 255.0` (matching `mr.prep` + `mr.collate`).
fn prep_input(grey: &[u8], w: usize, h: usize) -> Option<(Vec<f32>, usize)> {
    if w < 4 || h < 4 || grey.len() < w * h {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0usize, 0usize);
    for y in 0..h {
        let row = &grey[y * w..(y + 1) * w];
        for (x, &p) in row.iter().enumerate() {
            if p < 235 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let pad = 2usize;
    let cx0 = x0.saturating_sub(pad);
    let cy0 = y0.saturating_sub(pad);
    let cx1 = (x1 + 1 + pad).min(w);
    let cy1 = (y1 + 1 + pad).min(h);
    let cw = cx1 - cx0;
    let ch = cy1 - cy0;
    if cw < 3 || ch < 3 {
        return None;
    }
    let mut crop = Vec::with_capacity(cw * ch);
    for y in cy0..cy1 {
        crop.extend_from_slice(&grey[y * w + cx0..y * w + cx1]);
    }
    let img = Img {
        data: crop,
        w: cw,
        h: ch,
        ch: 1,
    };
    let mut th = H - 8;
    let mut s = th as f64 / ch as f64;
    if cw as f64 * s > MAX_W as f64 {
        s = MAX_W as f64 / cw as f64;
        th = ((ch as f64 * s).round() as usize).max(8);
    }
    let nw = ((cw as f64 * s).round() as usize).clamp(8, MAX_W);
    let resized = if s < 1.0 {
        resize_area(&img, nw, th)
    } else {
        resize_linear(&img, nw, th)
    };
    let top = (H - th) / 2;
    let pad_w = nw.div_ceil(32) * 32;
    let mut out = vec![0.0f32; H * pad_w]; // white (255) -> 1.0 - 1.0 = 0.0
    for y in 0..th {
        let dst = &mut out[(top + y) * pad_w..(top + y) * pad_w + nw];
        let src = &resized.data[y * nw..(y + 1) * nw];
        for (d, &p) in dst.iter_mut().zip(src) {
            *d = 1.0 - (p as f32 / 255.0);
        }
    }
    Some((out, pad_w))
}

/// Match `mr.detok`: re-insert a space only where a `\command` would otherwise run into a letter.
pub(crate) fn detok(toks: &[&str]) -> String {
    let mut out = String::new();
    let mut prev_cmd = false;
    for &t in toks {
        let starts_alpha = t.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if prev_cmd && starts_alpha {
            out.push(' ');
        }
        out.push_str(t);
        prev_cmd =
            t.len() >= 2 && t.starts_with('\\') && t[1..].chars().all(|c| c.is_ascii_alphabetic());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detok_inserts_space_after_command_before_letter() {
        assert_eq!(detok(&["\\alpha", "+", "\\beta", "x"]), "\\alpha+\\beta x");
        assert_eq!(
            detok(&["\\frac", "{", "a", "}", "{", "b", "}"]),
            "\\frac{a}{b}"
        );
        assert_eq!(
            detok(&["\\sum", "_", "{", "i", "=", "1", "}"]),
            "\\sum_{i=1}"
        );
    }

    #[test]
    fn prep_input_rejects_blank_and_pads_multiple_of_32() {
        let blank = vec![255u8; 40 * 100];
        assert!(prep_input(&blank, 100, 40).is_none());
        let mut img = vec![255u8; 40 * 100];
        for y in 10..30 {
            for x in 15..85 {
                img[y * 100 + x] = 0;
            }
        }
        let (buf, pw) = prep_input(&img, 100, 40).expect("non-blank");
        assert_eq!(pw % 32, 0);
        assert_eq!(buf.len(), H * pw);
        assert!(buf.iter().any(|&v| v > 0.5));
    }
}
