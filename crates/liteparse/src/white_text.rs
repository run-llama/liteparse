//! White text on the bare page (#432): a reader never sees it, so it is not page text.
//!
//! The page's shapes cannot tell what lies under it: PDFium reports a gradient fill as white
//! and a gradient painted without a box as nothing. So the part of the page that holds white
//! text is drawn once, on colored paper. Text is on the bare page when its box shows only
//! paper and white.

use pdfium::{Bitmap, Page, RectF, pdfium_sys};

use crate::types::TextItem;

/// The paper's red, green and blue. Red is 0, so a pixel's red says how much white is on it.
const PAPER: [u8; 3] = [0, 200, 90];

/// The largest drawing, in pixels (64 MB). White text spread over more than that is kept.
const MAX_PIXELS: i64 = 16_000_000;

/// Takes out the white text that sits on the bare page, unless no other text would be left:
/// then it is all there is to read.
pub(crate) fn drop_unseen_white_text(page: &Page, view_box: &RectF, items: &mut Vec<TextItem>) {
    let area = items.iter().filter(|i| is_white(i)).map(pixels_around);
    let Some(area) = area.reduce(|a, b| {
        let (left, top) = (a.left.min(b.left), a.top.min(b.top));
        let (right, bottom) = (a.right.max(b.right), a.bottom.max(b.bottom));
        Pixels {
            left,
            top,
            right,
            bottom,
        }
    }) else {
        return;
    };
    let Some(drawing) = Drawing::new(page, view_box, area) else {
        return;
    };
    let unseen = |item: &TextItem| is_white(item) && drawing.is_bare(item);
    if !items.iter().all(unseen) {
        items.retain(|item| !unseen(item));
    }
}

/// Filled with plain white. An item has the color of its first letter.
fn is_white(item: &TextItem) -> bool {
    item.fill_color
        .as_ref()
        .is_some_and(|argb| argb.ends_with("ffffff"))
}

/// Page pixels at 72 dpi.
#[derive(Clone, Copy)]
struct Pixels {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// The pixels an item touches, and one more on every side.
fn pixels_around(item: &TextItem) -> Pixels {
    Pixels {
        left: (item.x.floor() - 1.0) as i32,
        top: (item.y.floor() - 1.0) as i32,
        right: ((item.x + item.width).ceil() + 1.0) as i32,
        bottom: ((item.y + item.height).ceil() + 1.0) as i32,
    }
}

/// A part of the page, drawn on [`PAPER`].
struct Drawing<'lib> {
    bitmap: Bitmap<'lib>,
    area: Pixels,
}

impl<'lib> Drawing<'lib> {
    fn new(page: &Page<'_, 'lib>, view_box: &RectF, mut area: Pixels) -> Option<Self> {
        let (width, height) = page.viewport_size(view_box);
        let (width, height) = (width.round() as i32, height.round() as i32);
        area.left = area.left.max(0);
        area.top = area.top.max(0);
        let w = area.right.min(width) - area.left;
        let h = area.bottom.min(height) - area.top;
        if w <= 0 || h <= 0 || w as i64 * h as i64 > MAX_PIXELS {
            return None;
        }
        // SAFETY: `page` holds the PDFium lock for 'lib, which the bitmap is tied to.
        let bitmap = unsafe { Bitmap::new(w, h) }.ok()?;
        let [r, g, b] = PAPER;
        bitmap.fill_rect(0, 0, w, h, u32::from_be_bytes([255, r, g, b]).into());
        let flags = pdfium_sys::FPDF_ANNOT as i32;
        page.render_into(&bitmap, -area.left, -area.top, width, height, None, flags);
        Some(Self { bitmap, area })
    }

    /// Whether the item's box shows white letters on paper, and nothing else. A white box or a
    /// white image under the text would leave no paper.
    fn is_bare(&self, item: &TextItem) -> bool {
        let at = pixels_around(item);
        let xs =
            (at.left - self.area.left).max(0)..(at.right - self.area.left).min(self.bitmap.width());
        let ys =
            (at.top - self.area.top).max(0)..(at.bottom - self.area.top).min(self.bitmap.height());
        let (pixels, stride) = (self.bitmap.buffer(), self.bitmap.stride());
        let (mut paper, mut letters) = (false, false);
        for y in ys {
            for x in xs.clone() {
                let i = (y * stride + x * 4) as usize;
                let bgr = [pixels[i], pixels[i + 1], pixels[i + 2]];
                if !is_white_on_paper(bgr) {
                    return false;
                }
                paper |= bgr != [255; 3];
                letters |= bgr[2] != PAPER[0];
            }
        }
        paper && letters
    }
}

/// Whether a pixel (blue, green, red) is paper, white, or the soft edge of a white letter.
fn is_white_on_paper([b, g, r]: [u8; 3]) -> bool {
    let mixed = |paper: u8| paper as i32 + (255 - paper as i32) * r as i32 / 255;
    // PDFium rounds each channel on its own.
    (g as i32 - mixed(PAPER[1])).abs() <= 2 && (b as i32 - mixed(PAPER[2])).abs() <= 2
}
