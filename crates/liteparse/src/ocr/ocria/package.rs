//! The ocria-nano model package this build of LiteParse expects: version, where it is published,
//! and every file's size and sha256. `lit models pull` installs it natively; the WASM build's
//! `OcriaNano.fromUrl` fetches the same files and checks them against the same pins.

pub const OCRIA_NANO: &str = "ocria-nano";
/// The ocria-nano release this build of lit installs.
pub const OCRIA_NANO_VERSION: &str = "1.5.2";
/// Where released model files are fetched from (`<base>/<file>`).
pub const MODEL_BASE_URL: &str = "https://huggingface.co/llamaindex/OCRia-nano/resolve/v1.5.2";

pub struct PinnedFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub const OCRIA_NANO_FILES: &[PinnedFile] = &[
    PinnedFile {
        name: "det.onnx",
        size: 1841589,
        sha256: "d25798f552d3a8f593d569ebfe4abc0b51b4f546e77dc310dbe49148b1efc3a0",
    },
    PinnedFile {
        name: "det.meta.json",
        size: 17,
        sha256: "ada6b3c5de0800eb43fa81dbec714d47cd2a712a22952ef23cf38c805b27350e",
    },
    PinnedFile {
        name: "router.onnx",
        size: 159029,
        sha256: "daccb2e3ce3891b7cb95037ada3861e05fd288d7678d2a1e662d9483e04dd361",
    },
    PinnedFile {
        name: "rec_latin.onnx",
        size: 4908333,
        sha256: "98c4d195af6f9926c96ee0d7c87f5d0dea77f9b868ffb5cba79a616fc5483cc8",
    },
    PinnedFile {
        name: "rec_latin.u8.onnx",
        size: 4908333,
        sha256: "298378fdc553584de1567118baae62ee8c14bca676890b7ccf25460098bae1c9",
    },
    PinnedFile {
        name: "rec_latin.charset.json",
        size: 5106,
        sha256: "28750343723775058ac5f5455bca5d23bd31a9f93d887ae70260e3ac029988d0",
    },
    PinnedFile {
        name: "rec_latin.meta.json",
        size: 36,
        sha256: "955ab1af09fed77c7da9449693e4a1aab79ca50c9fb258a4c431e9acec0e21dd",
    },
    PinnedFile {
        name: "rec_cjk.onnx",
        size: 5533963,
        sha256: "075fc393410aaa706f1230932e83550c20bcb86ef09f6d37711c705befa0997b",
    },
    PinnedFile {
        name: "rec_cjk.u8.onnx",
        size: 5533963,
        sha256: "343cec3f210499869cd7a3648efc9e096b4dc193fc529f2ca5e1b508e7c46882",
    },
    PinnedFile {
        name: "rec_cjk.charset.json",
        size: 43274,
        sha256: "0e48eca81c1c0afa5a3e081fdf5fcbdc669e746e7e0a7f264e85ac76c496035b",
    },
    PinnedFile {
        name: "rec_cjk.meta.json",
        size: 36,
        sha256: "955ab1af09fed77c7da9449693e4a1aab79ca50c9fb258a4c431e9acec0e21dd",
    },
    PinnedFile {
        name: "rec_rtl.onnx",
        size: 4709843,
        sha256: "ea55848a6f1c75c60a5a6cd4501394bc4679ec8b9fb409f0444ea9e5b0e92fee",
    },
    PinnedFile {
        name: "rec_rtl.u8.onnx",
        size: 4709843,
        sha256: "76aacac59d1d47f671fbd050cf8205ec85960dc3aede5aa663db662a43715895",
    },
    PinnedFile {
        name: "rec_rtl.charset.json",
        size: 1876,
        sha256: "8ad9b8f6c1bdc17b42a2351948e84a73c487f5bed7f783bc5e8474efad126a80",
    },
    PinnedFile {
        name: "rec_rtl.meta.json",
        size: 35,
        sha256: "1094046ecf470064c93cf757f569691e81f664fb62fbd1cbca0cc8421dd8c488",
    },
    PinnedFile {
        name: "rec_world.onnx",
        size: 11030166,
        sha256: "196a9a0da8a6503ce5ba6cab2eea6338c06b90ed1788393463cfbc677a341143",
    },
    PinnedFile {
        name: "rec_world.u8.onnx",
        size: 11030166,
        sha256: "d0560379fced12ad3ac9a106f7ae8ea5f73367e270112a465a7982c6ec618912",
    },
    PinnedFile {
        name: "rec_world.charset.json",
        size: 11602,
        sha256: "ebfd39142cec3f267eda2b81b42966ac9b0f73841a52285770f4db40a016d689",
    },
    PinnedFile {
        name: "rec_world.meta.json",
        size: 36,
        sha256: "955ab1af09fed77c7da9449693e4a1aab79ca50c9fb258a4c431e9acec0e21dd",
    },
    PinnedFile {
        name: "tablenet.onnx",
        size: 25321249,
        sha256: "fbf0f88fb977ad42fb9fdcb6610ba3e3fea6f44e0d157faa3c3d6bc46597d1f3",
    },
    PinnedFile {
        name: "tablenet_axial.bin",
        size: 1731713,
        sha256: "92176b8f924d10f58ff26432d85e756adfb294bd8f073a118a3ed9e198197b7d",
    },
];

/// Check `bytes` against the pinned size and sha256 of package file `name`.
pub fn check(name: &str, bytes: &[u8]) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let pin = OCRIA_NANO_FILES
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| format!("{name} is not part of {OCRIA_NANO}@{OCRIA_NANO_VERSION}"))?;
    if bytes.len() as u64 != pin.size {
        return Err(format!(
            "{name}: {} bytes, expected {} ({OCRIA_NANO}@{OCRIA_NANO_VERSION})",
            bytes.len(),
            pin.size
        ));
    }
    let got = format!("{:x}", Sha256::digest(bytes));
    if got != pin.sha256 {
        return Err(format!(
            "{name}: sha256 {got}, expected {} ({OCRIA_NANO}@{OCRIA_NANO_VERSION})",
            pin.sha256
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_rejects_wrong_size_and_unknown_files() {
        assert!(
            super::check("det.meta.json", b"{}")
                .unwrap_err()
                .contains("bytes, expected")
        );
        assert!(
            super::check("nope.onnx", b"")
                .unwrap_err()
                .contains("not part of")
        );
    }
}
