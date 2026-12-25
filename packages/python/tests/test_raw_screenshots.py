"""``screenshot_format="raw"`` returns uncompressed pixels."""

from pathlib import Path

import pytest

from liteparse import LiteParse


FIXTURE = Path(__file__).resolve().parents[3] / "integration_tests_data" / "sample.pdf"


def test_raw_screenshots_carry_their_pixel_layout():
    parser = LiteParse(
        ocr_enabled=False, quiet=True, extract_screenshots=True, screenshot_format="raw"
    )
    for shots in (parser.screenshot(FIXTURE), parser.parse(FIXTURE).screenshots):
        assert shots
        for shot in shots:
            assert shot.pixel_format == "rgba8"
            assert shot.stride == shot.width * 4
            assert len(shot.image_bytes) == shot.stride * shot.height
            assert shot.image_bytes[:4] == b"\xff\xff\xff\xff"


def test_screenshots_default_to_png():
    parser = LiteParse(ocr_enabled=False, quiet=True)
    shot = parser.screenshot(FIXTURE)[0]
    assert shot.image_bytes.startswith(b"\x89PNG\r\n\x1a\n")
    assert shot.stride is None
    assert shot.pixel_format is None


def test_unknown_screenshot_format_is_rejected():
    with pytest.raises(ValueError, match="unknown screenshot format"):
        LiteParse(screenshot_format="bmp")
