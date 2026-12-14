//! The ocria-nano model package this build of LiteParse expects: version, where it is published,
//! and every file's size and sha256. `lit models pull` installs it natively; the WASM build's
//! `OcriaNano.fromUrl` fetches the same files and checks them against the same pins.

pub const OCRIA_NANO: &str = "ocria-nano";
/// The ocria-nano release this build of lit installs.
pub const OCRIA_NANO_VERSION: &str = "1.5.1";
/// Where released model files are fetched from (`<base>/<file>`).
pub const MODEL_BASE_URL: &str = "https://huggingface.co/llamaindex/OCRia-nano/resolve/v1.5.1";

pub struct PinnedFile {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub const OCRIA_NANO_FILES: &[PinnedFile] = &[
    PinnedFile {
        name: "det.onnx",
        size: 1841590,
        sha256: "1b02389ed66947eedf208dbf8547491d8c03a929b4e17b9529a9b601a21f7f83",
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
        size: 4923509,
        sha256: "5e97fcd6a2ce80dc0dbf7f5765d1536344dd6f89bb83444861b6d9432940db10",
    },
    PinnedFile {
        name: "rec_latin.u8.onnx",
        size: 4923509,
        sha256: "30cae919d054ab25a4cd161d268b3c8b54001d5a360fccb5a7c7385be3874508",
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
        size: 5549085,
        sha256: "369272ef08815c473f99c54f7835ccb9efe3c30f44ae0ee140cd30cf04bfd266",
    },
    PinnedFile {
        name: "rec_cjk.u8.onnx",
        size: 5549085,
        sha256: "562afe15244a2ec8d82f09b892d3b876acc332b240893cf2790282a7345eeec8",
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
        size: 4725018,
        sha256: "672586fdadcd5666887eafa9b58809644ec2e6d966884b3fcb16f2dfe6ed1637",
    },
    PinnedFile {
        name: "rec_rtl.u8.onnx",
        size: 4725018,
        sha256: "4f92a254ee7bdfc51adbcd91daa0b0275cc19fb6cb9014da154d646b182f1629",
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
        size: 11045186,
        sha256: "48ecf28f1643f8a606e9fb15a523ef5480bc69d552a6fff70062262286ad588a",
    },
    PinnedFile {
        name: "rec_world.u8.onnx",
        size: 11045186,
        sha256: "c997093d4b5102b11bf0f3974fcff649496c65677436ad1ead321af7c3b82f9e",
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
        size: 25319221,
        sha256: "29835cbe0fb30eef1594b255fa474d2bffc261c01439dd6a6c4b8bb38aedfeba",
    },
    PinnedFile {
        name: "tablenet_axial.bin",
        size: 1731674,
        sha256: "de72d28d308d8fac68c7d7277312abab36ba35a2c53fd71c79bdf6f149727921",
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
