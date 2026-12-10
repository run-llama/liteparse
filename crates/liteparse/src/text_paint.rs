//! Text whose fill never reaches the page: filled white with nothing painted
//! under it, or filled the colour of the opaque rectangle directly beneath it.
//! Only top-level text objects are judged. An unknown backdrop (image, shading,
//! form, pattern or translucent fill, anything that is not a plain rectangle)
//! preserves the text. PDFium reports pattern and shading fills as opaque white,
//! so every candidate is confirmed against a 72 dpi render of the page and kept
//! when any pixel under it differs from the expected backdrop. The search and
//! the renders are capped per page, and text past a cap is preserved.

use std::collections::HashSet;

use pdfium::{Color, Page, PageObject, PageObjectKind, RectF};

use crate::extract::CharView;
use crate::text_clip::rectangle;

/// Bounding box comparisons spent searching under the text of one page.
const MAX_SEARCH_STEPS: usize = 20_000_000;
/// Pixels one confirmation render may cover, 16 MB of bitmap.
const MAX_REGION_PIXELS: u64 = 4_000_000;
/// Confirmation renders for one page.
const MAX_REGIONS: usize = 4;
/// Pixels compared across all candidates of one page.
const MAX_COMPARED_PIXELS: u64 = 16_000_000;

/// A top-level object below the text being judged. Whether it is a plain opaque
/// rectangle is only worked out when a text object lands on it.
struct Painted {
    bounds: RectF,
    index: Option<usize>,
}

/// A text object whose fill looks invisible, with the colour the page should
/// show under it.
struct Candidate {
    id: usize,
    bounds: RectF,
    backdrop: Color,
}

/// A candidate's area on the page, in pixels at 72 dpi.
#[derive(Clone, Copy)]
struct PixelBox {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl PixelBox {
    fn pixels(&self) -> u64 {
        let side = |from: i32, to: i32| (i64::from(to) - i64::from(from)).max(0) as u64;
        side(self.left, self.right) * side(self.top, self.bottom)
    }

    fn union(&self, other: &Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

pub(crate) struct TextPaint {
    unpainted: HashSet<usize>,
}

impl TextPaint {
    pub(crate) fn new(page: &Page, view_box: &RectF) -> Self {
        let mut candidates = Vec::new();
        let mut below: Vec<Painted> = Vec::new();
        // The opaque paths, the only things text other than white can vanish into.
        let mut paths: Vec<(RectF, Color)> = Vec::new();
        let mut steps = MAX_SEARCH_STEPS;
        for index in 0..page.object_count() {
            let Some(object) = page.object(index) else {
                continue;
            };
            let Some(bounds) = object.bounds() else {
                // An object with unknown extent could be anywhere.
                below.push(Painted {
                    bounds: everywhere(),
                    index: None,
                });
                continue;
            };
            if object.kind() == PageObjectKind::Text {
                if let Some(backdrop) =
                    fill_never_shows(page, &object, &bounds, &below, &paths, &mut steps)
                {
                    candidates.push(Candidate {
                        id: object.id(),
                        bounds,
                        backdrop,
                    });
                } else {
                    below.push(Painted {
                        bounds,
                        index: None,
                    });
                }
                continue;
            }
            if object.kind() == PageObjectKind::Path
                && let Some(fill) = object.fill_color().filter(|c| c.a == 255)
            {
                paths.push((bounds, fill));
            }
            below.push(Painted {
                bounds,
                index: Some(index),
            });
        }
        Self {
            unpainted: confirm(page, view_box, &candidates),
        }
    }

    /// Generated separators have no reliable source object and are preserved.
    /// Only fill-only text (render mode 0) is judged, since a stroke still paints.
    pub(crate) fn hides(&self, cv: &CharView<'_, '_>) -> bool {
        !cv.is_generated()
            && cv.text_render_mode() == Some(0)
            && cv
                .text_object()
                .is_some_and(|obj| self.unpainted.contains(&(obj as usize)))
    }
}

fn everywhere() -> RectF {
    RectF {
        left: f32::NEG_INFINITY,
        right: f32::INFINITY,
        bottom: f32::NEG_INFINITY,
        top: f32::INFINITY,
    }
}

/// The backdrop colour the text is expected to vanish into, if its fill matches.
fn fill_never_shows(
    page: &Page,
    text: &PageObject,
    bounds: &RectF,
    below: &[Painted],
    paths: &[(RectF, Color)],
    steps: &mut usize,
) -> Option<Color> {
    let fill = text.fill_color().filter(|c| c.a == 255)?;
    let white = same_rgb(&fill, &WHITE);
    if !white {
        search(paths, steps, |(b, c)| {
            same_rgb(c, &fill) && contains(b, bounds)
        })??;
    }
    let Some(top) = search(below, steps, |p| overlaps(&p.bounds, bounds))? else {
        // Nothing painted under it: the backdrop is the white page.
        return white.then_some(WHITE);
    };
    if !contains(&top.bounds, bounds) {
        return None;
    }
    let backdrop = opaque_rect_fill(&page.object(top.index?)?)?;
    same_rgb(&fill, &backdrop).then_some(backdrop)
}

/// The last of `items` that matches, if any. `None` once the steps run out.
fn search<'a, T>(
    items: &'a [T],
    steps: &mut usize,
    matches: impl Fn(&T) -> bool,
) -> Option<Option<&'a T>> {
    for item in items.iter().rev() {
        *steps = steps.checked_sub(1)?;
        if matches(item) {
            return Some(Some(item));
        }
    }
    Some(None)
}

/// Ids of the candidates whose whole area renders as the expected backdrop.
fn confirm(page: &Page, view_box: &RectF, candidates: &[Candidate]) -> HashSet<usize> {
    // Pixel boxes at 72 dpi, one pixel wider on every side to absorb rounding.
    let (view_w, view_h) = page.viewport_size(view_box);
    let mut boxes: Vec<_> = candidates
        .iter()
        .map(|c| {
            let b = page.bounds_to_viewport(view_box, &c.bounds);
            let area = PixelBox {
                left: (b.left.floor() as i32 - 1).max(0),
                top: (b.top.floor() as i32 - 1).max(0),
                right: (b.right.ceil() as i32 + 1).min(view_w.floor() as i32),
                bottom: (b.bottom.ceil() as i32 + 1).min(view_h.floor() as i32),
            };
            (area, c)
        })
        .filter(|(area, _)| (1..=MAX_REGION_PIXELS).contains(&area.pixels()))
        .collect();
    // Neighbours share a render for as long as it stays within the limit.
    boxes.sort_by_key(|(area, _)| (area.top, area.left));
    let mut regions: Vec<(PixelBox, Vec<(PixelBox, &Candidate)>)> = Vec::new();
    for (area, candidate) in boxes {
        if let Some((region, members)) = regions.last_mut()
            && region.union(&area).pixels() <= MAX_REGION_PIXELS
        {
            *region = region.union(&area);
            members.push((area, candidate));
        } else if regions.len() < MAX_REGIONS {
            regions.push((area, vec![(area, candidate)]));
        } else {
            break;
        }
    }

    let mut unpainted = HashSet::new();
    let mut pixels_left = MAX_COMPARED_PIXELS;
    for (region, members) in regions {
        let Ok(bitmap) = page.render_region(
            72.0,
            region.left,
            region.top,
            region.right - region.left,
            region.bottom - region.top,
        ) else {
            continue;
        };
        let stride = bitmap.stride() as usize;
        let pixels = bitmap.buffer();
        for (area, c) in members {
            let Some(rest) = pixels_left.checked_sub(area.pixels()) else {
                return unpainted;
            };
            pixels_left = rest;
            let shows_backdrop = (area.top..area.bottom).all(|y| {
                (area.left..area.right).all(|x| {
                    let at = (y - region.top) as usize * stride + (x - region.left) as usize * 4;
                    // BGRA, with a little slack for rounding in blends.
                    [(2, c.backdrop.r), (1, c.backdrop.g), (0, c.backdrop.b)]
                        .iter()
                        .all(|&(i, v)| pixels[at + i].abs_diff(v) <= 2)
                })
            });
            if shows_backdrop {
                unpainted.insert(c.id);
            }
        }
    }
    unpainted
}

const WHITE: Color = Color {
    r: 255,
    g: 255,
    b: 255,
    a: 255,
};

fn same_rgb(a: &Color, b: &Color) -> bool {
    (a.r, a.g, a.b) == (b.r, b.g, b.b)
}

fn overlaps(a: &RectF, b: &RectF) -> bool {
    a.left <= b.right && b.left <= a.right && a.bottom <= b.top && b.bottom <= a.top
}

fn contains(outer: &RectF, inner: &RectF) -> bool {
    outer.left <= inner.left
        && inner.right <= outer.right
        && outer.bottom <= inner.bottom
        && inner.top <= outer.top
}

/// The fill of a path that paints exactly one axis-aligned rectangle in an
/// opaque flat colour with no stroke and no clip.
fn opaque_rect_fill(object: &PageObject) -> Option<Color> {
    if object.kind() != PageObjectKind::Path {
        return None;
    }
    let mode = object.path_draw_mode()?;
    if !mode.filled || mode.stroked || !object.clip_paths()?.is_empty() {
        return None;
    }
    let fill = object.fill_color().filter(|c| c.a == 255)?;
    let matrix = object.matrix()?;
    let segments: Vec<_> = (0..object.path_segment_count()?)
        .map(|i| object.path_segment(i))
        .collect::<Option<_>>()?;
    rectangle(&segments, &matrix)?;
    Some(fill)
}
