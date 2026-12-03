use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

pub fn batch_output_paths(
    files: &[String],
    input_dir: &str,
    output_dir: &str,
    out_ext: &str,
) -> io::Result<Vec<PathBuf>> {
    let input_dir = Path::new(input_dir);
    let output_dir = Path::new(output_dir);
    let mut outputs = Vec::with_capacity(files.len());
    let mut inputs_by_output = HashMap::with_capacity(files.len());

    for input in files {
        let path = Path::new(input);
        let relative = path.strip_prefix(input_dir).unwrap_or(path);
        let output = output_dir.join(relative).with_extension(out_ext);
        let key = if case_insensitive(&output) {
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

#[cfg(not(target_os = "macos"))]
fn case_insensitive(_output: &Path) -> bool {
    cfg!(target_os = "windows")
}

#[cfg(target_os = "macos")]
fn case_insensitive(output: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // Output directories may not exist yet. Query the nearest existing ancestor.
    for parent in output.ancestors().skip(1) {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        match parent.metadata() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Ok(metadata) if metadata.is_dir() => {
                let Ok(path) = CString::new(parent.as_os_str().as_bytes()) else {
                    break;
                };
                // SAFETY: The path is NUL-terminated and lives through the call.
                return unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) } != 1;
            }
            _ => break,
        }
    }
    // Preserve collision detection when the volume's behavior is unknown.
    true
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

    #[cfg(target_os = "macos")]
    #[test]
    fn batch_output_respects_destination_volume_case_sensitivity() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("CaseProbe"), []).unwrap();
        let insensitive = temp.path().join("caseprobe").exists();
        let output = temp.path().join("new").join("out");
        let files = ["docs/Report.pdf", "docs/report.pdf"].map(String::from);

        let result = batch_output_paths(&files, "docs", output.to_str().unwrap(), "txt");
        if insensitive {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("output path collision")
            );
        } else {
            assert_eq!(
                result.unwrap(),
                [output.join("Report.txt"), output.join("report.txt")]
            );
        }
        assert!(!output.exists());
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
