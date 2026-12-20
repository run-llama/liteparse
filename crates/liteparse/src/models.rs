//! `lit models`: download, list and remove LiteParse's optional model packages.
//!
//! One package today, `ocria-nano` (OCR + table models). Its files are pinned here by
//! SHA-256, as is the ONNX Runtime build it runs on, which comes from Microsoft's GitHub
//! release. A pull writes to a temporary sibling directory and renames it into place only
//! once every file has verified, so an interrupted pull never leaves a half-installed package.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::LiteParseError;
use crate::ocr::ocria::{RUNTIME_LIB, default_model_dir};

use crate::ocr::ocria::package::{MODEL_BASE_URL, OCRIA_NANO_FILES, PinnedFile};
/// The package name `lit models pull` takes.
pub use crate::ocr::ocria::package::{OCRIA_NANO, OCRIA_NANO_VERSION};

/// All platforms pull `tablenet.onnx` + `tablenet_axial.bin` (HGNetv2-B0 runs through ONNX
/// Runtime everywhere). The uint8-weight recognizers (`*.u8.onnx`) are only loaded on x86-64.
fn wanted(f: &PinnedFile) -> bool {
    match f.name {
        n if n.ends_with(".u8.onnx") => cfg!(target_arch = "x86_64"),
        _ => true,
    }
}

/// ONNX Runtime 1.31.1 for one platform: its library inside Microsoft's NuGet package (the source
/// used first), and the GitHub release archive with the library's path inside it (the fallback).
struct RuntimeArchive {
    name: &'static str,
    sha256: &'static str,
    lib: &'static str,
    nuget: &'static str,
    /// sha256 of the library itself, as the signed NuGet package holds it
    nuget_sha256: &'static str,
}

const ORT_VERSION: &str = "1.31.1";

/// Microsoft's NuGet package of the same version: one archive (160 MB) holding every platform's
/// library, author-signed by Microsoft and countersigned by NuGet.org (2026-10-23). Only this
/// platform's library is fetched from it (HTTP range requests, 6-13 MB), checked against its own
/// pin; the whole package (pinned too) when the server ignores ranges. Its libraries are separate
/// builds from the GitHub archives' (the macOS one is Developer ID signed, the archive's ad hoc),
/// so the two sources are pinned apart.
const NUGET_NAME: &str = "microsoft.ml.onnxruntime.1.31.1.nupkg";
const NUGET_URL: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.31.1/microsoft.ml.onnxruntime.1.31.1.nupkg";
const NUGET_SHA256: &str = "6871ccbc97f3d5bdb4095a1dcec33aa78d56f6ed8de5980ef5fa1d9f2e7c679a";

fn runtime_archive() -> Option<RuntimeArchive> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    Some(match (os, arch) {
        ("macos", "aarch64") => RuntimeArchive {
            name: "onnxruntime-osx-arm64-1.31.1.tgz",
            sha256: "2e1344a1926ee50eb25b38153cb6992c3567515aef0e677a1a520a1798896d6f",
            lib: "onnxruntime-osx-arm64-1.31.1/lib/libonnxruntime.1.31.1.dylib",
            nuget: "runtimes/osx-arm64/native/libonnxruntime.dylib",
            nuget_sha256: "2685dc296147c47b0dbd8e0615547b12fc0c445d158d1f374cbd0705d9626fdc",
        },
        ("linux", "x86_64") => RuntimeArchive {
            name: "onnxruntime-linux-x64-1.31.1.tgz",
            sha256: "c849e36a1ef3e22d4ff217b9d1ce4a3cf5b9467b975610913ae959ad5b16bdc9",
            lib: "onnxruntime-linux-x64-1.31.1/lib/libonnxruntime.so.1.31.1",
            nuget: "runtimes/linux-x64/native/libonnxruntime.so",
            nuget_sha256: "a96f132e5eb5ca04e23a7d2fc1078fb95aa591e8d71d0f237702ece3a1e0f4ea",
        },
        ("linux", "aarch64") => RuntimeArchive {
            name: "onnxruntime-linux-aarch64-1.31.1.tgz",
            sha256: "5317505e2da99be65f8e2775ba3c2afd6d2961fd78aba1bd8f56159f48820c78",
            lib: "onnxruntime-linux-aarch64-1.31.1/lib/libonnxruntime.so.1.31.1",
            nuget: "runtimes/linux-arm64/native/libonnxruntime.so",
            nuget_sha256: "7e17c55d675be73f67a218dbecb55522395f61dafb3da03ebc7ade56a4c2f813",
        },
        ("windows", "x86_64") => RuntimeArchive {
            name: "onnxruntime-win-x64-1.31.1.zip",
            sha256: "5869e26bb25314375f2d5ef1877e3ea06b1543d6c710e6e4a1ec2f7177ab4b2c",
            lib: "onnxruntime-win-x64-1.31.1/lib/onnxruntime.dll",
            nuget: "runtimes/win-x64/native/onnxruntime.dll",
            nuget_sha256: "cb2fa518b18356617f6f9f460c012501da2819ec7e5c1d80bd8f5de20492db0c",
        },
        ("windows", "aarch64") => RuntimeArchive {
            name: "onnxruntime-win-arm64-1.31.1.zip",
            sha256: "817f4129073f84f81cde3ff92b1a4e06d007691e7208deed08a8b6d6df143f7f",
            lib: "onnxruntime-win-arm64-1.31.1/lib/onnxruntime.dll",
            nuget: "runtimes/win-arm64/native/onnxruntime.dll",
            nuget_sha256: "3ec71b45c71ed057096f4914fddb379a38b9ec813794052b96fec7de81e2ea20",
        },
        _ => return None,
    })
}

const LICENSE_NOTICE: &str = "\
ocria-nano is LiteParse's own OCR and table model package. Its weights are NOT covered by
LiteParse's open-source licence: they come under the ocria-nano model licence, installed
alongside them as LICENSE. By downloading you agree to its terms. ONNX Runtime (MIT, Microsoft)
is downloaded with it.";

fn err(msg: impl Into<String>) -> LiteParseError {
    LiteParseError::Other(msg.into())
}

fn sha256_file(path: &Path) -> Result<String, LiteParseError> {
    let mut f = std::fs::File::open(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| err(e.to_string()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

fn verify(path: &Path, sha256: &str) -> Result<(), LiteParseError> {
    let got = sha256_file(path)?;
    if got != sha256 {
        return Err(err(format!(
            "checksum mismatch for {}: expected {sha256}, got {got}",
            path.display()
        )));
    }
    Ok(())
}

/// A Hugging Face access token for a private model repo: `HF_TOKEN`, else the token
/// `hf auth login` stores (`$HF_HOME/token`, default `~/.cache/huggingface/token`).
fn hf_token() -> Option<String> {
    if let Ok(t) = std::env::var("HF_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t.trim().to_string());
    }
    let home = std::env::var_os("HF_HOME").map(PathBuf::from).or_else(|| {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache").join("huggingface"))
    })?;
    let t = std::fs::read_to_string(home.join("token")).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Whether a download from `url` that came back with `status` should be tried again with the
/// user's Hugging Face token. Downloads go out without it first: the released models are public,
/// and a saved token that has expired or been revoked makes Hugging Face answer 401 even for a
/// public file. Only a private (pre-release) repo refuses the anonymous request (401/403, or 404
/// for a repo the caller can't see), and only huggingface.co ever gets the token.
fn retry_with_hf_token(url: &str, status: reqwest::StatusCode) -> bool {
    url.starts_with("https://huggingface.co/") && matches!(status.as_u16(), 401 | 403 | 404)
}

async fn download(url: &str, dst: &Path, quiet: bool) -> Result<(), LiteParseError> {
    let client = reqwest::Client::new();
    let fail = |e: reqwest::Error| err(format!("download {url}: {e}"));
    let mut resp = client.get(url).send().await.map_err(fail)?;
    if retry_with_hf_token(url, resp.status())
        && let Some(token) = hf_token()
    {
        resp = client
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(fail)?;
    }
    let mut resp = resp.error_for_status().map_err(fail)?;
    let total = resp.content_length();
    let mut f = std::fs::File::create(dst).map_err(|e| err(format!("{}: {e}", dst.display())))?;
    let mut done = 0u64;
    // a live counter only on a terminal; in logs (CI, pipes) every redraw would be a new chunk
    let live = !quiet && total.is_some() && std::io::IsTerminal::is_terminal(&std::io::stderr());
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| err(format!("download {url}: {e}")))?
    {
        f.write_all(&chunk).map_err(|e| err(e.to_string()))?;
        done += chunk.len() as u64;
        if live && let Some(t) = total {
            eprint!("\r  {:>5.1} / {:.1} MB", done as f64 / 1e6, t as f64 / 1e6);
        }
    }
    if live {
        eprintln!();
    }
    Ok(())
}

/// Copy `src` to `dst` (following symlinks), or download it when `src` is a URL.
async fn fetch(src: &str, dst: &Path, quiet: bool) -> Result<(), LiteParseError> {
    if src.starts_with("https://") || src.starts_with("http://") {
        download(src, dst, quiet).await
    } else {
        std::fs::copy(src, dst)
            .map(|_| ())
            .map_err(|e| err(format!("{src}: {e}")))
    }
}

/// Pull options: where the model files come from (a released URL base by default, or a local
/// directory holding the same file names), and whether to print progress.
pub struct PullOptions {
    pub from: Option<PathBuf>,
    pub quiet: bool,
}

/// The `version` and `onnxruntime` fields of the manifest in `dir`, if it has one.
fn manifest_versions(dir: &Path) -> (Option<String>, Option<String>) {
    let manifest = std::fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let field = |k: &str| {
        manifest
            .as_ref()
            .and_then(|v| v.get(k))
            .and_then(|x| x.as_str())
            .map(str::to_string)
    };
    (field("version"), field("onnxruntime"))
}

/// Every pinned file this platform uses is in `dir` at its pinned size, and so is the runtime.
/// Sizes, not hashes: this runs on every `pull`, and a pull verifies each file's hash anyway.
fn files_present(dir: &Path) -> bool {
    OCRIA_NANO_FILES.iter().filter(|f| wanted(f)).all(|f| {
        std::fs::metadata(dir.join(f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size)
    }) && dir.join("runtime").join(RUNTIME_LIB).is_file()
}

/// `dir` holds a complete install of the package version (and ONNX Runtime) this build pins.
fn is_current(dir: &Path) -> bool {
    let (version, ort) = manifest_versions(dir);
    version.as_deref() == Some(OCRIA_NANO_VERSION)
        && ort.as_deref() == Some(ORT_VERSION)
        && files_present(dir)
}

/// Move the freshly pulled `tmp` into place as `dir`. The old install is renamed aside first and
/// deleted last, so a failure at any step leaves it whole: on Windows a package in use by another
/// process (a loaded ONNX Runtime) can't be renamed or deleted, and deleting it in place would
/// remove the files that aren't locked and break it (#783).
fn swap_in(tmp: &Path, dir: &Path) -> Result<(), LiteParseError> {
    let parent = dir.parent().ok_or_else(|| err("bad model directory"))?;
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let old_prefix = format!(".{name}.old");
    // old installs a previous swap couldn't delete, because something still had them open
    for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&old_prefix) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let old = (0..)
        .map(|i| parent.join(format!("{old_prefix}{i}")))
        .find(|p| !p.exists())
        .expect("an unused name");
    let had_old = dir.exists();
    if had_old && let Err(e) = std::fs::rename(dir, &old) {
        let _ = std::fs::remove_dir_all(tmp);
        return Err(err(format!(
            "{}: {e} (is {name} in use by another process? The installed copy is unchanged; \
             close that process and pull again)",
            dir.display()
        )));
    }
    if let Err(e) = std::fs::rename(tmp, dir) {
        if had_old {
            let _ = std::fs::rename(&old, dir);
        }
        let _ = std::fs::remove_dir_all(tmp);
        return Err(err(format!("{}: {e}", dir.display())));
    }
    if had_old {
        // best effort: whatever is still in use stays until the next pull
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(())
}

/// `lit models pull ocria-nano[@version]`: install the package into its model directory. A no-op
/// when that version is already installed and complete, so it is safe to call on every start.
pub async fn pull(spec: &str, opts: &PullOptions) -> Result<PathBuf, LiteParseError> {
    let (name, version) = spec.split_once('@').unwrap_or((spec, "latest"));
    if name != OCRIA_NANO {
        return Err(err(format!(
            "unknown model package {name:?} (available: {OCRIA_NANO})"
        )));
    }
    if version != "latest" && version != OCRIA_NANO_VERSION {
        return Err(err(format!(
            "this lit installs {OCRIA_NANO}@{OCRIA_NANO_VERSION}; upgrade lit for {version}"
        )));
    }
    let rt = runtime_archive().ok_or_else(|| {
        err(format!(
            "ocria-nano has no ONNX Runtime build for {}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let dir = default_model_dir().ok_or_else(|| err("no home directory to install models into"))?;
    if is_current(&dir) {
        if !opts.quiet {
            eprintln!(
                "{OCRIA_NANO}@{OCRIA_NANO_VERSION} is already installed in {} \
                 (`lit models rm {OCRIA_NANO}` first to reinstall).",
                dir.display()
            );
        }
        return Ok(dir);
    }
    if !opts.quiet {
        eprintln!("{LICENSE_NOTICE}\n");
        eprintln!(
            "Installing {OCRIA_NANO}@{OCRIA_NANO_VERSION} into {}",
            dir.display()
        );
    }
    let parent = dir.parent().ok_or_else(|| err("bad model directory"))?;
    std::fs::create_dir_all(parent).map_err(|e| err(e.to_string()))?;
    let tmp = parent.join(format!(".{OCRIA_NANO}.partial"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("runtime")).map_err(|e| err(e.to_string()))?;
    let result = async {
        for f in OCRIA_NANO_FILES.iter().filter(|f| wanted(f)) {
            let src = match &opts.from {
                Some(d) => d.join(f.name).to_string_lossy().into_owned(),
                None => format!("{MODEL_BASE_URL}/{}", f.name),
            };
            if !opts.quiet {
                eprintln!("  {} ({:.1} MB)", f.name, f.size as f64 / 1e6);
            }
            let dst = tmp.join(f.name);
            fetch(&src, &dst, opts.quiet).await?;
            verify(&dst, f.sha256)?;
        }
        // the licence travels with the weights; a local source may not have one yet
        let lic = match &opts.from {
            Some(d) => d.join("LICENSE").to_string_lossy().into_owned(),
            None => format!("{MODEL_BASE_URL}/LICENSE"),
        };
        if opts.from.is_none() || Path::new(&lic).exists() {
            fetch(&lic, &tmp.join("LICENSE"), true).await?;
        }
        // ONNX Runtime: a copy of either pinned archive in <from>/runtime/, else the library from the
        // NuGet package (range requests, else the whole package), else the GitHub release archive
        let lib_dst = tmp.join("runtime").join(RUNTIME_LIB);
        let local = opts.from.as_ref().and_then(|d| {
            [
                (rt.name, rt.sha256, rt.lib),
                (NUGET_NAME, NUGET_SHA256, rt.nuget),
            ]
            .into_iter()
            .map(|(n, sha, member)| (d.join("runtime").join(n), n, sha, member))
            .find(|(p, ..)| p.exists())
        });
        if !opts.quiet {
            eprintln!("  ONNX Runtime {ORT_VERSION} ({})", rt.nuget);
        }
        if let Some((p, n, sha, member)) = local {
            let src = p.to_string_lossy();
            install_runtime(&src, &tmp.join(n), sha, member, &lib_dst, opts.quiet).await?;
        } else {
            let nuget = async {
                if !fetch_zip_member(NUGET_URL, rt.nuget, &lib_dst).await? {
                    if !opts.quiet {
                        eprintln!("  no range requests; downloading the whole package (160 MB)");
                    }
                    let arch = tmp.join(NUGET_NAME);
                    install_runtime(
                        NUGET_URL,
                        &arch,
                        NUGET_SHA256,
                        rt.nuget,
                        &lib_dst,
                        opts.quiet,
                    )
                    .await?;
                }
                verify(&lib_dst, rt.nuget_sha256)
            }
            .await;
            if let Err(e) = nuget {
                if !opts.quiet {
                    eprintln!(
                        "  NuGet: {e}\n  falling back to the GitHub release ({})",
                        rt.name
                    );
                }
                let gh = format!(
                    "https://github.com/microsoft/onnxruntime/releases/download/v{ORT_VERSION}/{}",
                    rt.name
                );
                let arch = tmp.join(rt.name);
                install_runtime(&gh, &arch, rt.sha256, rt.lib, &lib_dst, opts.quiet).await?;
            }
        }
        let manifest = serde_json::json!({
            "package": OCRIA_NANO, "version": OCRIA_NANO_VERSION, "onnxruntime": ORT_VERSION,
        });
        std::fs::write(tmp.join("manifest.json"), manifest.to_string())
            .map_err(|e| err(e.to_string()))?;
        Ok::<(), LiteParseError>(())
    }
    .await;
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    swap_in(&tmp, &dir)?;
    if !opts.quiet {
        eprintln!(
            "Done. OCR now uses ocria-nano by default (`--ocr-backend tesseract` to override, \
             `lit models rm ocria-nano` to uninstall)."
        );
    }
    Ok(dir)
}

/// One byte range of `url`; `None` when the server answers with the whole body (200, not 206).
async fn get_range(
    client: &reqwest::Client,
    url: &str,
    range: &str,
) -> Result<Option<(Vec<u8>, u64)>, LiteParseError> {
    let resp = client
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={range}"))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| err(format!("download {url}: {e}")))?;
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Ok(None);
    }
    // "bytes a-b/total"
    let total = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next())
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| err(format!("download {url}: no Content-Range total")))?;
    let body = resp
        .bytes()
        .await
        .map_err(|e| err(format!("download {url}: {e}")))?;
    Ok(Some((body.to_vec(), total)))
}

fn le16(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]) as usize
}

fn le32(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as u64
}

/// Write one member of the remote zip `url` to `dst` without downloading the rest: the end of
/// central directory record, the central directory, then the member's local header and data
/// (stored or deflated, checked against its CRC-32). `false` when the server ignores range
/// requests, so the caller downloads the whole archive instead.
async fn fetch_zip_member(url: &str, member: &str, dst: &Path) -> Result<bool, LiteParseError> {
    const MAX_PREALLOC: u64 = 16 * 1024 * 1024;
    let bad = |what: &str| err(format!("{url}: {what}"));
    let client = reqwest::Client::new();
    // the EOCD record (22 bytes) ends the file, after a comment of at most 65,535 bytes
    let Some((tail, total)) = get_range(&client, url, "-65557").await? else {
        return Ok(false);
    };
    let tail_off = total
        .checked_sub(tail.len() as u64)
        .ok_or_else(|| bad("invalid Content-Range total"))?;
    let eocd = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] && i + 22 + le16(&tail, i + 20) == tail.len()
        })
        .ok_or_else(|| bad("no end of central directory"))?;
    let (cd_size, cd_off) = (le32(&tail, eocd + 12), le32(&tail, eocd + 16));
    let cd_end = cd_off
        .checked_add(cd_size)
        .ok_or_else(|| bad("zip64 or truncated central directory"))?;
    if cd_off == 0xffff_ffff || cd_size == 0xffff_ffff || cd_size == 0 || cd_end > total {
        return Err(bad("zip64 or truncated central directory"));
    }
    let cd = if cd_off >= tail_off {
        let start =
            usize::try_from(cd_off - tail_off).map_err(|_| bad("truncated central directory"))?;
        let len = usize::try_from(cd_size).map_err(|_| bad("truncated central directory"))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| bad("truncated central directory"))?;
        tail.get(start..end)
            .ok_or_else(|| bad("truncated central directory"))?
            .to_vec()
    } else {
        let range = format!("{cd_off}-{}", cd_end - 1);
        let cd = get_range(&client, url, &range)
            .await?
            .ok_or_else(|| bad("range ignored"))?
            .0;
        if cd.len() as u64 != cd_size {
            return Err(bad("truncated central directory"));
        }
        cd
    };
    let mut at = 0usize;
    let entry = loop {
        let Some(name_start) = at.checked_add(46) else {
            return Err(bad(&format!("{member} not found")));
        };
        if name_start > cd.len() || cd[at..at + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(bad(&format!("{member} not found")));
        }
        let (nlen, xlen, clen) = (le16(&cd, at + 28), le16(&cd, at + 30), le16(&cd, at + 32));
        let Some(name_end) = name_start.checked_add(nlen) else {
            return Err(bad(&format!("{member} not found")));
        };
        if cd.get(name_start..name_end) == Some(member.as_bytes()) {
            break at;
        }
        let Some(next) = name_end.checked_add(xlen).and_then(|v| v.checked_add(clen)) else {
            return Err(bad(&format!("{member} not found")));
        };
        at = next;
    };
    let (method, crc) = (le16(&cd, entry + 10), le32(&cd, entry + 16) as u32);
    let (csize, usize_) = (le32(&cd, entry + 20), le32(&cd, entry + 24));
    let lho = le32(&cd, entry + 42);
    if csize == 0xffff_ffff || usize_ == 0xffff_ffff || lho == 0xffff_ffff {
        return Err(bad("zip64 entry unsupported"));
    }
    let head_end = lho.checked_add(29).ok_or_else(|| bad("bad local header"))?;
    let head = get_range(&client, url, &format!("{lho}-{head_end}"))
        .await?
        .ok_or_else(|| bad("range ignored"))?
        .0;
    if head.len() < 30 || head[..4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err(bad("bad local header"));
    }
    let start = lho
        .checked_add(30)
        .and_then(|v| v.checked_add(le16(&head, 26) as u64))
        .and_then(|v| v.checked_add(le16(&head, 28) as u64))
        .ok_or_else(|| bad("bad local header"))?;
    let data = if csize == 0 {
        Vec::new()
    } else {
        let data_end = start
            .checked_add(csize - 1)
            .ok_or_else(|| bad("truncated member data"))?;
        let data = get_range(&client, url, &format!("{start}-{data_end}"))
            .await?
            .ok_or_else(|| bad("range ignored"))?
            .0;
        if data.len() as u64 != csize {
            return Err(bad("truncated member data"));
        }
        data
    };
    let mut out = Vec::with_capacity(usize_.min(MAX_PREALLOC) as usize);
    match method {
        0 => out.extend_from_slice(&data),
        8 => {
            flate2::read::DeflateDecoder::new(&data[..])
                .take(usize_.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| bad(&format!("{member}: {e}")))?;
        }
        m => return Err(bad(&format!("{member}: compression method {m}"))),
    }
    let mut c = flate2::Crc::new();
    c.update(&out);
    if out.len() as u64 != usize_ || c.sum() != crc {
        return Err(bad(&format!("{member}: size or CRC mismatch")));
    }
    std::fs::write(dst, &out).map_err(|e| err(format!("{}: {e}", dst.display())))?;
    Ok(true)
}

/// Fetch the runtime archive `src` to `archive`, check it, write its member `member` to `lib`
/// and delete the archive.
async fn install_runtime(
    src: &str,
    archive: &Path,
    sha256: &str,
    member: &str,
    lib: &Path,
    quiet: bool,
) -> Result<(), LiteParseError> {
    let result = async {
        fetch(src, archive, quiet).await?;
        verify(archive, sha256)?;
        extract_one(archive, member, lib)
    }
    .await;
    let _ = std::fs::remove_file(archive);
    result
}

/// Write the archive member `member` (a .tgz, or a .zip / .nupkg) to `dst`.
fn extract_one(archive: &Path, member: &str, dst: &Path) -> Result<(), LiteParseError> {
    let f = std::fs::File::open(archive).map_err(|e| err(e.to_string()))?;
    let name = archive.to_string_lossy();
    if name.ends_with(".zip") || name.ends_with(".nupkg") {
        let mut z = zip::ZipArchive::new(f).map_err(|e| err(e.to_string()))?;
        let found = z
            .file_names()
            .filter_map(Result::ok)
            .find(|n| n.trim_start_matches("./") == member)
            .map(|n| n.into_owned());
        let found = found.ok_or_else(|| err(format!("{member} not found in {name}")))?;
        let mut m = z
            .by_name(&found)
            .map_err(|e| err(format!("{member}: {e}")))?;
        let mut out = std::fs::File::create(dst).map_err(|e| err(e.to_string()))?;
        std::io::copy(&mut m, &mut out).map_err(|e| err(e.to_string()))?;
        return Ok(());
    }
    let mut t = tar::Archive::new(flate2::read::GzDecoder::new(f));
    for entry in t.entries().map_err(|e| err(e.to_string()))? {
        let mut entry = entry.map_err(|e| err(e.to_string()))?;
        // release tarballs name their members "./onnxruntime-…"
        if entry
            .path()
            .map_err(|e| err(e.to_string()))?
            .to_string_lossy()
            .trim_start_matches("./")
            == member
        {
            let mut out = std::fs::File::create(dst).map_err(|e| err(e.to_string()))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| err(e.to_string()))?;
            return Ok(());
        }
    }
    Err(err(format!("{member} not found in {name}")))
}

/// An installed package: its directory, version and size on disk.
pub struct Installed {
    pub name: &'static str,
    pub version: Option<String>,
    pub dir: PathBuf,
    pub bytes: u64,
    /// Every pinned file is present at its pinned size.
    pub complete: bool,
}

fn dir_size(p: &Path) -> u64 {
    std::fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// `lit models list`.
pub fn list() -> Vec<Installed> {
    let Some(dir) = default_model_dir() else {
        return Vec::new();
    };
    if !dir.exists() {
        return Vec::new();
    }
    let (version, _) = manifest_versions(&dir);
    let complete = files_present(&dir);
    vec![Installed {
        name: OCRIA_NANO,
        version,
        bytes: dir_size(&dir),
        dir,
        complete,
    }]
}

/// `lit models list` output, one line per installed package.
pub fn list_report() -> String {
    let installed = list();
    if installed.is_empty() {
        return "No model packages installed (try `lit models pull ocria-nano`).".to_string();
    }
    installed
        .iter()
        .map(|m| {
            format!(
                "{}@{}  {:.1} MB  {}{}",
                m.name,
                m.version.as_deref().unwrap_or("?"),
                m.bytes as f64 / 1e6,
                m.dir.display(),
                if m.complete {
                    ""
                } else {
                    "  (incomplete: pull again)"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `lit models rm ocria-nano`: delete the installed package. Returns the removed directory.
pub fn remove(name: &str) -> Result<Option<PathBuf>, LiteParseError> {
    if name != OCRIA_NANO {
        return Err(err(format!(
            "unknown model package {name:?} (available: {OCRIA_NANO})"
        )));
    }
    let Some(dir) = default_model_dir() else {
        return Ok(None);
    };
    if !dir.exists() {
        return Ok(None);
    }
    std::fs::remove_dir_all(&dir).map_err(|e| err(format!("{}: {e}", dir.display())))?;
    Ok(Some(dir))
}

/// The installed ocria-nano TableNet weights, if any: this platform's copy (see `wanted`), else
/// whichever the installed package has.
pub fn installed_table_model() -> Option<PathBuf> {
    let dir = default_model_dir()?;
    let names = ["tablenet.onnx", "tablenet.bin"];
    names.iter().map(|n| dir.join(n)).find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    /// A stored (uncompressed) zip with `entries`, as a .nupkg would hold the runtime library.
    fn write_zip(path: &std::path::Path, entries: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }

    /// A complete install of the pinned package in `dir`, with sparse files of the pinned sizes.
    fn fake_install(dir: &std::path::Path) {
        use super::*;
        std::fs::create_dir_all(dir.join("runtime")).unwrap();
        for f in OCRIA_NANO_FILES.iter().filter(|f| wanted(f)) {
            std::fs::File::create(dir.join(f.name))
                .unwrap()
                .set_len(f.size)
                .unwrap();
        }
        std::fs::write(dir.join("runtime").join(RUNTIME_LIB), b"lib").unwrap();
        let manifest = serde_json::json!({
            "package": OCRIA_NANO, "version": OCRIA_NANO_VERSION, "onnxruntime": ORT_VERSION,
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn only_a_complete_install_of_the_pinned_version_is_current() {
        use super::*;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(OCRIA_NANO);
        assert!(!is_current(&dir));
        fake_install(&dir);
        assert!(is_current(&dir));

        // another package version, or a manifest without the runtime version
        let manifest = dir.join("manifest.json");
        std::fs::write(&manifest, r#"{"version":"1.4.0","onnxruntime":"1.31.1"}"#).unwrap();
        assert!(!is_current(&dir));
        std::fs::write(
            &manifest,
            format!(r#"{{"version":"{OCRIA_NANO_VERSION}"}}"#),
        )
        .unwrap();
        assert!(!is_current(&dir));

        // a truncated file, or no runtime
        fake_install(&dir);
        std::fs::File::options()
            .write(true)
            .open(dir.join("det.onnx"))
            .unwrap()
            .set_len(10)
            .unwrap();
        assert!(!is_current(&dir));
        assert!(!files_present(&dir));
        fake_install(&dir);
        std::fs::remove_file(dir.join("runtime").join(RUNTIME_LIB)).unwrap();
        assert!(!is_current(&dir));
    }

    #[test]
    fn swap_in_replaces_the_install_and_clears_old_copies() {
        let root = tempfile::tempdir().unwrap();
        let (dir, tmp) = (root.path().join("pkg"), root.path().join(".pkg.partial"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v"), "old").unwrap();
        // left by an earlier swap whose old copy was still in use
        std::fs::create_dir_all(root.path().join(".pkg.old0")).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("v"), "new").unwrap();

        super::swap_in(&tmp, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("v")).unwrap(), "new");
        let mut left: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["pkg"]);
    }

    #[test]
    fn failed_swap_in_keeps_the_existing_install() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("pkg");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("v"), "old").unwrap();
        // the new copy can't be moved into place (here: it isn't there)
        assert!(super::swap_in(&root.path().join(".pkg.partial"), &dir).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("v")).unwrap(), "old");
        let left: Vec<_> = std::fs::read_dir(root.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn hf_token_only_retried_on_a_refused_huggingface_download() {
        use reqwest::StatusCode;
        let hf = "https://huggingface.co/llamaindex/OCRia-nano/resolve/v1.5.0/det.onnx";
        // a public model downloads without the token, so a stale saved one can't break it
        assert!(!super::retry_with_hf_token(hf, StatusCode::OK));
        // a private repo refuses the anonymous request; then the token is sent
        for code in [401, 403, 404] {
            assert!(super::retry_with_hf_token(
                hf,
                StatusCode::from_u16(code).unwrap()
            ));
        }
        assert!(!super::retry_with_hf_token(
            hf,
            StatusCode::INTERNAL_SERVER_ERROR
        ));
        // the token never goes to any other host
        for url in [
            "https://github.com/microsoft/onnxruntime/releases/download/x.tgz",
            "https://huggingface.co.evil.example/x",
            "http://huggingface.co/llamaindex/OCRia-nano/resolve/v1.5.0/det.onnx",
        ] {
            assert!(!super::retry_with_hf_token(url, StatusCode::UNAUTHORIZED));
        }
    }

    #[test]
    fn extract_one_reads_a_zip_member() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("pkg.nupkg");
        write_zip(
            &archive,
            &[
                ("runtimes/linux-x64/native/libonnxruntime.so", b"lib bytes"),
                ("./LICENSE", b"licence"),
            ],
        );
        let out = dir.path().join("lib.so");
        super::extract_one(
            &archive,
            "runtimes/linux-x64/native/libonnxruntime.so",
            &out,
        )
        .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"lib bytes");
        // members named "./..." match without the prefix
        super::extract_one(&archive, "LICENSE", &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"licence");
        assert!(super::extract_one(&archive, "missing.so", &out).is_err());
    }

    #[test]
    fn extract_one_does_not_create_or_truncate_dst_when_member_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("pkg.nupkg");
        write_zip(&archive, &[("present.bin", b"ok")]);

        let existing = dir.path().join("existing.so");
        std::fs::write(&existing, b"keep me").unwrap();
        assert!(super::extract_one(&archive, "missing.so", &existing).is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");

        let fresh = dir.path().join("fresh.so");
        assert!(super::extract_one(&archive, "missing.so", &fresh).is_err());
        assert!(!fresh.exists());
    }

    async fn serve_range_bytes(payload: Vec<u8>, override_total: Option<u64>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/pkg.nupkg", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let reported_total = override_total.unwrap_or(payload.len() as u64);
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = vec![0u8; 4096];
                let n = match sock.read(&mut req_buf).await {
                    Ok(n) if n > 0 => n,
                    _ => continue,
                };
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let range_hdr = req
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("range").then_some(v.trim())
                    })
                    .unwrap_or("");
                let spec = range_hdr.strip_prefix("bytes=").unwrap_or("");
                let (start, end) = if let Some(suffix) = spec.strip_prefix('-') {
                    let s: usize = suffix.parse().unwrap_or(0);
                    let start = payload.len().saturating_sub(s);
                    (start, payload.len().saturating_sub(1))
                } else if let Some((a, b)) = spec.split_once('-') {
                    let a: usize = a.parse().unwrap_or(0);
                    let b: usize = b.parse().unwrap_or(payload.len().saturating_sub(1));
                    (a, b.min(payload.len().saturating_sub(1)))
                } else {
                    (0, payload.len().saturating_sub(1))
                };
                let slice = if start <= end && end < payload.len() {
                    &payload[start..=end]
                } else {
                    &[][..]
                };
                let resp = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{reported_total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.write_all(slice).await;
            }
        });
        url
    }

    #[tokio::test]
    async fn fetch_zip_member_ignores_eocd_signature_inside_zip_comment() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("commented.nupkg");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            z.start_file("runtimes/lib.so", opts).unwrap();
            z.write_all(b"hello runtime payload").unwrap();
            // Embed a decoy EOCD signature followed by 22 bytes inside the archive comment.
            let mut comment = vec![0x50, 0x4b, 0x05, 0x06];
            comment.extend_from_slice(&[0xff; 22]);
            z.set_raw_comment(comment.into()).unwrap();
            z.finish().unwrap();
        }
        let zip_bytes = std::fs::read(&archive).unwrap();
        let url = serve_range_bytes(zip_bytes, None).await;
        let out = dir.path().join("out.so");
        assert!(
            super::fetch_zip_member(&url, "runtimes/lib.so", &out)
                .await
                .unwrap()
        );
        assert_eq!(std::fs::read(&out).unwrap(), b"hello runtime payload");
    }

    #[tokio::test]
    async fn fetch_zip_member_rejects_bad_total_and_empty_cd_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.so");

        // 1) Content-Range total smaller than returned tail length must return Err, not underflow.
        let mut fake_eocd = vec![0u8; 30];
        fake_eocd[8..12].copy_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        let url_small_total = serve_range_bytes(fake_eocd, Some(10)).await;
        assert!(
            super::fetch_zip_member(&url_small_total, "a", &out)
                .await
                .is_err()
        );

        // 2) EOCD with cd_size = 0 and cd_off < tail_off must return Err, not underflow cd_size - 1.
        let mut empty_cd = vec![0u8; 70_000];
        let eocd_at = empty_cd.len() - 22;
        empty_cd[eocd_at..eocd_at + 4].copy_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        // cd_size = 0, cd_off = 0 (which is < tail_off = 70000 - 65557)
        let url_empty_cd = serve_range_bytes(empty_cd, None).await;
        assert!(
            super::fetch_zip_member(&url_empty_cd, "a", &out)
                .await
                .is_err()
        );
    }
}
