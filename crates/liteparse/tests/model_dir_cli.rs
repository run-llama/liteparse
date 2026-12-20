#![cfg(feature = "ocria-nano")]

use std::path::Path;
use std::process::{Command, Output};

fn lit() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lit"));
    command.env_remove("LITEPARSE_MODEL_DIR");
    command
}

fn fake_install(root: &Path) {
    std::fs::create_dir_all(root.join("ocria-nano")).unwrap();
}

fn assert_lists_install(output: &Output, root: &Path) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let expected = root.join("ocria-nano");
    assert!(
        stdout.contains(expected.to_string_lossy().as_ref()),
        "stdout: {stdout}"
    );
}

#[test]
fn models_list_uses_the_global_model_dir_flag() {
    let temp = tempfile::tempdir().unwrap();
    let custom = temp.path().join("portable-models");
    fake_install(&custom);

    let output = lit()
        .args(["models", "list", "--model-dir"])
        .arg(&custom)
        .output()
        .unwrap();
    assert_lists_install(&output, &custom);
}

#[test]
fn models_list_uses_liteparse_model_dir() {
    let temp = tempfile::tempdir().unwrap();
    let custom = temp.path().join("env-models");
    fake_install(&custom);

    let output = lit()
        .env("LITEPARSE_MODEL_DIR", &custom)
        .args(["models", "list"])
        .output()
        .unwrap();
    assert_lists_install(&output, &custom);
}

#[test]
fn model_dir_flag_takes_precedence_over_liteparse_model_dir() {
    let temp = tempfile::tempdir().unwrap();
    let env_dir = temp.path().join("env-models");
    let flag_dir = temp.path().join("flag-models");
    fake_install(&env_dir);
    fake_install(&flag_dir);

    let output = lit()
        .env("LITEPARSE_MODEL_DIR", &env_dir)
        .args(["models", "list", "--model-dir"])
        .arg(&flag_dir)
        .output()
        .unwrap();
    assert_lists_install(&output, &flag_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains(env_dir.to_string_lossy().as_ref()),
        "stdout: {stdout}"
    );
}

#[test]
fn parse_loads_models_from_the_flag_or_env_dir() {
    let sample_pdf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("integration_tests_data/sample.pdf");
    for use_flag in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let custom = temp.path().join("portable-models");
        let mut command = lit();
        command.args([
            "parse",
            sample_pdf.to_str().unwrap(),
            "--ocr-backend",
            "ocria-nano",
            "--max-pages",
            "1",
        ]);
        if use_flag {
            command.arg("--model-dir").arg(&custom);
        } else {
            command.env("LITEPARSE_MODEL_DIR", &custom);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let unique_root = temp.path().file_name().unwrap().to_string_lossy();
        let expected_suffix = format!(
            "{unique_root}{sep}portable-models{sep}ocria-nano",
            sep = std::path::MAIN_SEPARATOR
        );
        assert!(
            stderr.contains(&expected_suffix),
            "expected suffix {expected_suffix:?}, stderr: {stderr}"
        );
    }
}
