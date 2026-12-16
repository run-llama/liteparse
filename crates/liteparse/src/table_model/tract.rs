//! LayoutNet's ONNX export on tract: the WebAssembly build, which has no ONNX Runtime, and natively
//! with the `ocria-tract` feature (parity checks). Same inputs and outputs as the ONNX Runtime
//! backend in [`super::net`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tract_onnx::prelude::*;
use tract_onnx::tract_core::internal::bail;

use super::net::{IMG_SIDE, ImgInput, Logits, ONNX_HEADER_KEY};

type Plan = Arc<TypedRunnableModel>;

/// The model and its plans: one for any number of units at the model's canvas side (tract can't
/// resolve the image branch's resize sizes from a symbolic canvas), else one per (units, side),
/// built on first use.
pub(super) struct TractNet {
    model: InferenceModel,
    inputs: Vec<String>,
    outputs: Vec<String>,
    /// the canvas side the model was exported for (`cfg.img.side`)
    side: usize,
    symbolic: Option<Plan>,
    fixed: Mutex<HashMap<(usize, usize), Plan>>,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("tract: {e}")
}

fn label(model: &InferenceModel, o: OutletId) -> String {
    model
        .outlet_label(o)
        .map(str::to_string)
        .unwrap_or_else(|| model.node(o.node).name.clone())
}

impl TractNet {
    /// The ONNX export in `bytes`, and the header it carries in its metadata.
    pub(super) fn from_bytes(bytes: &[u8]) -> Result<(TractNet, String), String> {
        let onnx = tract_onnx::onnx()
            .with_ignore_output_shapes(true)
            .with_ignore_value_info(true);
        let proto = onnx
            .proto_model_for_read(&mut std::io::Cursor::new(bytes))
            .map_err(err)?;
        let header = proto
            .metadata_props
            .iter()
            .find(|p| p.key == ONNX_HEADER_KEY)
            .map(|p| p.value.clone())
            .ok_or_else(|| format!("no `{ONNX_HEADER_KEY}` metadata"))?;
        let model = onnx.model_for_proto_model(&proto).map_err(err)?;
        let inputs: Vec<String> = model
            .input_outlets()
            .map_err(err)?
            .iter()
            .map(|&o| label(&model, o))
            .collect();
        let outputs = model
            .output_outlets()
            .map_err(err)?
            .iter()
            .map(|&o| label(&model, o))
            .collect();
        let side = serde_json::from_str::<serde_json::Value>(&header)
            .ok()
            .and_then(|h| h["cfg"]["img"]["side"].as_u64())
            .map_or(IMG_SIDE, |s| s as usize);
        let symbolic = (|| {
            let mut m = model.clone();
            if let Some(i) = inputs.iter().position(|n| n == "image") {
                m = m.with_input_fact(i, f32::fact([1, 1, side, side]).into())?;
            }
            m.into_optimized()?.into_runnable()
        })()
        .ok();
        Ok((
            TractNet {
                model,
                inputs,
                outputs,
                side,
                symbolic,
                fixed: Mutex::new(HashMap::new()),
            },
            header,
        ))
    }

    fn plan(&self, n: usize, fd: usize, side: usize) -> TractResult<Plan> {
        if let Some(p) = self.symbolic.as_ref().filter(|_| side == self.side) {
            return Ok(p.clone());
        }
        let mut fixed = self.fixed.lock().unwrap();
        if let Some(p) = fixed.get(&(n, side)) {
            return Ok(p.clone());
        }
        let mut m = self.model.clone();
        for (i, name) in self.inputs.iter().enumerate() {
            let fact: InferenceFact = match name.as_str() {
                "mask" => bool::fact([1, n]).into(),
                _ => f32::fact(input_shape(name, n, fd, side)?).into(),
            };
            m = m.with_input_fact(i, fact)?;
        }
        let p = m.into_optimized()?.into_runnable()?;
        fixed.insert((n, side), p.clone());
        Ok(p)
    }

    /// The model on one page; `None` (the caller treats the page as without LayoutNet) on error.
    pub(super) fn forward(
        &self,
        feats: &[f32],
        pairf: &[f32],
        n: usize,
        img: &ImgInput,
    ) -> Option<Logits> {
        let fd = feats.len() / n.max(1);
        let plan = self.plan(n, fd, img.side).ok()?;
        let mut args: TVec<TValue> = tvec![];
        for name in &self.inputs {
            let t: Tensor = match name.as_str() {
                "feats" => tensor(&[1, n, fd], feats.to_vec())?,
                "mask" => tract_ndarray::ArrayD::from_elem(vec![1, n], true).into_tensor(),
                "pairf" => tensor(&[1, n, n, 2], pairf.to_vec())?,
                "image" => tensor(&[1, 1, img.side, img.side], img.canvas.clone())?,
                "boxes" => tensor(&[1, n, 4], img.boxes.iter().flatten().copied().collect())?,
                "valid" => tensor(&[1, 2], vec![img.valid.0, img.valid.1])?,
                _ => return None,
            };
            args.push(t.into());
        }
        let res = plan.run(args).ok()?;
        let out = |name: &str| -> Option<(Vec<usize>, Vec<f32>)> {
            let t = &res[self.outputs.iter().position(|o| o == name)?];
            let v = t.to_plain_array_view::<f32>().ok()?;
            Some((t.shape().to_vec(), v.iter().copied().collect()))
        };
        let (_, node) = out("node")?;
        let (pshape, pair) = out("pair")?;
        let (cshape, cls) = out("cls")?;
        Some(Logits {
            n,
            node,
            pair,
            cls,
            n_cls: cshape[2],
            n_pair: pshape[1],
            order: out("order").map(|(_, v)| v).unwrap_or_default(),
            x: out("x").map(|(_, v)| v).unwrap_or_default(),
        })
    }
}

fn input_shape(name: &str, n: usize, fd: usize, side: usize) -> TractResult<Vec<usize>> {
    Ok(match name {
        "feats" => vec![1, n, fd],
        "pairf" => vec![1, n, n, 2],
        "image" => vec![1, 1, side, side],
        "boxes" => vec![1, n, 4],
        "valid" => vec![1, 2],
        _ => bail!("unexpected LayoutNet input `{name}`"),
    })
}

fn tensor(shape: &[usize], data: Vec<f32>) -> Option<Tensor> {
    tract_ndarray::ArrayD::from_shape_vec(shape.to_vec(), data)
        .ok()
        .map(|a| a.into_tensor())
}
