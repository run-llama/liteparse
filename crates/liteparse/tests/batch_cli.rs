use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn batch_parse(input: &Path, output: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lit"))
        .arg("batch-parse")
        .arg(input)
        .arg(output)
        .args(["--format", "json", "--no-ocr"])
        .output()
        .unwrap()
}

#[test]
fn batch_cli_rejects_collisions_before_creating_output() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("input");
    let baseline = temp.path().join("baseline");
    let output = temp.path().join("output");
    fs::create_dir(&input).unwrap();
    fs::write(
        input.join("report.pdf"),
        include_bytes!("../../../integration_tests_data/sample.pdf"),
    )
    .unwrap();
    fs::write(
        input.join("graphic.svg"),
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="60"><rect width="40" height="60"/></svg>"#,
    )
    .unwrap();

    let result = batch_parse(&input, &baseline);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pdf = fs::read(baseline.join("report.json")).unwrap();
    let svg = fs::read(baseline.join("graphic.json")).unwrap();
    assert_ne!(pdf, svg, "fixtures must produce distinct extractions");

    fs::rename(input.join("graphic.svg"), input.join("report.svg")).unwrap();
    let result = batch_parse(&input, &output);
    let stderr = String::from_utf8_lossy(&result.stderr);
    if result.status.success() {
        assert_eq!(fs::read_dir(&output).unwrap().count(), 1, "{stderr}");
        let surviving = fs::read(output.join("report.json")).unwrap();
        assert!(surviving == pdf || surviving == svg, "{stderr}");
        panic!("batch parsing succeeded but overwrote one of two distinct extractions");
    }

    for expected in [
        "output path collision",
        "report.pdf",
        "report.svg",
        "report.json",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!output.exists(), "created the output directory");
}
