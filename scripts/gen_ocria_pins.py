#!/usr/bin/env python3
"""Generate OCRIA_NANO_FILES pins for crates/liteparse/src/ocr/ocria/package.rs.

Usage:
    python3 scripts/gen_ocria_pins.py /path/to/ocria-nano --version 1.5.0
    python3 scripts/gen_ocria_pins.py /path/to/ocria-nano --version 1.6.0 --repo llamaindex/ocria-nano
"""

from __future__ import annotations

import argparse
import hashlib
from pathlib import Path

ORDERED_FILES = [
    "det.onnx",
    "det.meta.json",
    "router.onnx",
    "rec_latin.onnx",
    "rec_latin.u8.onnx",
    "rec_latin.charset.json",
    "rec_latin.meta.json",
    "rec_cjk.onnx",
    "rec_cjk.u8.onnx",
    "rec_cjk.charset.json",
    "rec_cjk.meta.json",
    "rec_rtl.onnx",
    "rec_rtl.u8.onnx",
    "rec_rtl.charset.json",
    "rec_rtl.meta.json",
    "rec_world.onnx",
    "rec_world.u8.onnx",
    "rec_world.charset.json",
    "rec_world.meta.json",
    "tablenet.bin",
    "tablenet.onnx",
    "tablenet_axial.bin",
]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model_dir", type=Path, help="Directory containing ocria-nano artifacts")
    parser.add_argument("--version", required=True, help="Release version without leading v (e.g. 1.5.0)")
    parser.add_argument("--repo", default="llamaindex/OCRia-nano", help="HuggingFace repo id")
    args = parser.parse_args()

    version = args.version.lstrip("v")
    print(f'pub const OCRIA_NANO_VERSION: &str = "{version}";')
    print(f'pub const MODEL_BASE_URL: &str = "https://huggingface.co/{args.repo}/resolve/v{version}";')
    print()
    print("pub const OCRIA_NANO_FILES: &[PinnedFile] = &[")
    total_bytes = 0
    for name in ORDERED_FILES:
        path = args.model_dir / name
        if not path.is_file():
            continue
        data = path.read_bytes()
        total_bytes += len(data)
        digest = hashlib.sha256(data).hexdigest()
        print("    PinnedFile {")
        print(f'        name: "{name}",')
        print(f"        size: {len(data)},")
        print(f'        sha256: "{digest}",')
        print("    },")
    print("];")
    print(f"// Total pinned size: {total_bytes / (1024 * 1024):.2f} MB ({total_bytes} bytes)")


if __name__ == "__main__":
    main()
