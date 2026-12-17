use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Where `batch-parse` writes each input, mirroring its path under `input_dir`
/// with the output extension. Errors if two inputs would write the same file.
/// macOS and Windows default to case-insensitive file systems, where
/// `Report.json` and `report.json` are one file, so there paths compare
/// case-insensitively (as the Node CLI does).
pub fn batch_output_paths(
    files: &[String],
    input_dir: &str,
    output_dir: &str,
    out_ext: &str,
) -> io::Result<Vec<PathBuf>> {
    let case_insensitive = cfg!(any(target_os = "macos", target_os = "windows"));
    output_paths(files, input_dir, output_dir, out_ext, case_insensitive)
}

fn output_paths(
    files: &[String],
    input_dir: &str,
    output_dir: &str,
    out_ext: &str,
    case_insensitive: bool,
) -> io::Result<Vec<PathBuf>> {
    let input_dir = Path::new(input_dir);
    let output_dir = Path::new(output_dir);
    let mut outputs = Vec::with_capacity(files.len());
    let mut inputs_by_output = HashMap::with_capacity(files.len());

    for input in files {
        let path = Path::new(input);
        let relative = path.strip_prefix(input_dir).unwrap_or(path);
        let output = output_dir.join(relative).with_extension(out_ext);
        let key = if case_insensitive {
            PathBuf::from(output.to_string_lossy().to_lowercase())
        } else {
            output.clone()
        };
        if let Some(first) = inputs_by_output.insert(key, input) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "output path collision: {first} and {input} would both write to {}",
                    output.display()
                ),
            ));
        }
        outputs.push(output);
    }

    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_output_rejects_colliding_inputs() {
        let files = ["docs/other.pdf", "docs/report.pdf", "docs/report.png"].map(String::from);
        let error = batch_output_paths(&files, "docs", "out", "txt").unwrap_err();

        assert!(error.to_string().contains("output path collision"));
        assert!(error.to_string().contains("docs/report.pdf"));
        assert!(error.to_string().contains("docs/report.png"));
        assert!(error.to_string().contains("report.txt"));
    }

    #[test]
    fn batch_output_folds_case_only_where_the_file_system_does() {
        let files = ["docs/Report.pdf", "docs/report.svg"].map(String::from);

        let error = output_paths(&files, "docs", "out", "json", true).unwrap_err();
        assert!(error.to_string().contains("docs/Report.pdf"));
        assert!(error.to_string().contains("docs/report.svg"));
        assert_eq!(
            output_paths(&files, "docs", "out", "json", false).unwrap(),
            [Path::new("out/Report.json"), Path::new("out/report.json")]
        );
    }

    #[test]
    fn batch_output_preserves_distinct_subdirectories() {
        let files = ["docs/report.pdf", "docs/nested/report.png"].map(String::from);

        assert_eq!(
            batch_output_paths(&files, "docs", "out", "txt").unwrap(),
            [
                Path::new("out/report.txt"),
                Path::new("out/nested/report.txt")
            ]
        );
    }
}
