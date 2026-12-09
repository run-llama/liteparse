//! Where ocria-nano's OCR time goes: OCR page images one after another with the installed
//! package and print each model's calls and run time. Build with `--features ocria-nano` (ONNX
//! Runtime; set ORT_INTRA_OP_NUM_THREADS=1 for one core) or `--features ocria-tract` (tract, the
//! WebAssembly engine, natively). Pages run in sequence, so both use one core, as in the browser.
//! Usage: ocria_profile <page.png> [...]
#[cfg(feature = "ocria-nano")]
fn main() {
    let engine = liteparse::ocr::ocria::shared_engine().expect("ocria-nano engine");
    let t0 = std::time::Instant::now();
    for path in std::env::args().skip(1) {
        let img = image::open(&path).expect("page image").to_rgb8();
        let t = std::time::Instant::now();
        let lines = engine
            .run(img.as_raw(), img.width(), img.height())
            .expect("ocr");
        eprintln!(
            "{path}: {}x{}, {} lines, {:.2}s",
            img.width(),
            img.height(),
            lines.len(),
            t.elapsed().as_secs_f64()
        );
    }
    let stats = engine.stats();
    let total = t0.elapsed().as_secs_f64();
    println!("total {total:.2}s over {} pages", stats["pages"]);
    if let Some(models) = stats["models"].as_object() {
        let mut rows: Vec<_> = models.iter().collect();
        rows.sort_by(|a, b| {
            let r = |v: &serde_json::Value| v["run_s"].as_f64().unwrap_or(0.0);
            r(b.1).total_cmp(&r(a.1))
        });
        // wait: getting a session (ONNX Runtime) or building a plan for a new input shape (tract)
        for (name, m) in rows {
            let run = m["run_s"].as_f64().unwrap_or(0.0);
            let wait = m["wait_s"].as_f64().unwrap_or(0.0);
            // plans: tract only (one per input shape)
            let plans = m["plans"]
                .as_u64()
                .map_or(String::new(), |p| format!("  plans {p:3}"));
            println!(
                "{name:12} calls {:5}  run {run:7.2}s  wait {wait:6.2}s{plans}  ({:4.1}% of total)",
                m["calls"],
                100.0 * (run + wait) / total.max(1e-9)
            );
        }
    }
}

#[cfg(not(feature = "ocria-nano"))]
fn main() {
    eprintln!("build with --features ocria-nano or --features ocria-tract");
}
