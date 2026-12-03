use std::fs;
use std::process::Command;

#[test]
fn batch_cli_rejects_collisions_before_creating_output() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("input");
    let output = temp.path().join("output");
    fs::create_dir(&input).unwrap();
    for name in ["first.pdf", "report.pdf", "report.png"] {
        fs::write(input.join(name), []).unwrap();
    }

    let result = Command::new(env!("CARGO_BIN_EXE_lit"))
        .arg("batch-parse")
        .arg(&input)
        .arg(&output)
        .args(["--format", "text", "--no-ocr"])
        .output()
        .unwrap();

    assert!(!output.exists(), "created the output directory");
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    for expected in [
        "output path collision",
        "report.pdf",
        "report.png",
        "report.txt",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
}
