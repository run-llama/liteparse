//! Creating page objects: filled and stroked rectangles, such as redaction
//! boxes.
//!
//! A new object is a [`DetachedObject`] of its document: it is on no page
//! until [`Page::insert_object`] puts it on one, and a save sees it once
//! [`Page::generate_content`] has run on that page. Coordinates are PDF user
//! space, the space [`PageObject::bounds`] reports top-level objects in
//! (y up, the MediaBox origin wherever the page puts it, `/Rotate` not
//! applied).
//!
//! [`Page::insert_object`]: crate::Page::insert_object
//! [`Page::generate_content`]: crate::Page::generate_content
//! [`PageObject::bounds`]: crate::PageObject::bounds

use crate::document::Document;
use crate::error::PdfiumError;
use crate::ffi_fn;
use crate::page_edit::DetachedObject;
use crate::types::{Color, Matrix, RectF};

/// How a new path is outlined: its colour and line width in points.
#[derive(Debug, Clone, Copy)]
pub struct Stroke {
    pub color: Color,
    pub width: f32,
}

impl<'lib> Document<'lib> {
    /// A new rectangle covering `rect`, filled with `fill` and outlined with
    /// `stroke`. An alpha below 255 makes either translucent; a redaction box
    /// wants an opaque fill. The stroke is centred on the edge; PDFium's
    /// bounds of a stroked path allow a full line width on each side.
    ///
    /// Fails for a `rect` that is not finite or has `right < left` or
    /// `top < bottom`, a stroke width that is negative or not finite, or
    /// neither fill nor stroke (that path would draw nothing).
    ///
    /// The object borrows its document, so it cannot outlive it:
    ///
    /// ```compile_fail,E0505
    /// # use liteparse_pdfium::{Library, RectF};
    /// let library = Library::init();
    /// let document = library.load_document("in.pdf", None).unwrap();
    /// let rect = document.new_rect(RectF::default(), None, None);
    /// drop(document); // `rect` still borrows it
    /// drop(rect);
    /// ```
    pub fn new_rect(
        &self,
        rect: RectF,
        fill: Option<Color>,
        stroke: Option<Stroke>,
    ) -> Result<DetachedObject<'_, 'lib>, PdfiumError> {
        let (
            Some(create),
            Some(set_fill),
            Some(set_stroke),
            Some(set_width),
            Some(set_mode),
            Some(_destroy),
        ) = (
            ffi_fn!(FPDFPageObj_CreateNewRect),
            ffi_fn!(FPDFPageObj_SetFillColor),
            ffi_fn!(FPDFPageObj_SetStrokeColor),
            ffi_fn!(FPDFPageObj_SetStrokeWidth),
            ffi_fn!(FPDFPath_SetDrawMode),
            // For `DetachedObject`'s drop.
            ffi_fn!(FPDFPageObj_Destroy),
        )
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let RectF {
            left,
            top,
            right,
            bottom,
        } = rect;
        let valid_rect = [left, top, right, bottom].iter().all(|v| v.is_finite())
            && left <= right
            && bottom <= top;
        let valid_stroke = stroke.is_none_or(|s| s.width.is_finite() && s.width >= 0.0);
        if !valid_rect || !valid_stroke || (fill.is_none() && stroke.is_none()) {
            return Err(PdfiumError::OperationFailed);
        }

        // SAFETY: the lock is held; the object is new and ours.
        let handle = unsafe { create(left, bottom, right - left, top - bottom) };
        if handle.is_null() {
            return Err(PdfiumError::OperationFailed);
        }
        // Frees the object if a step below fails.
        let object = DetachedObject::from_new(handle, self.handle);
        let fill_mode = match fill {
            Some(_) => pdfium_sys::FPDF_FILLMODE_WINDING,
            None => pdfium_sys::FPDF_FILLMODE_NONE,
        };
        let rgba = |c: Color| (c.r.into(), c.g.into(), c.b.into(), c.a.into());
        // SAFETY: `handle` is a live path object we own.
        let ok = unsafe {
            fill.is_none_or(|c| {
                let (r, g, b, a) = rgba(c);
                set_fill(handle, r, g, b, a) != 0
            }) && stroke.is_none_or(|s| {
                let (r, g, b, a) = rgba(s.color);
                set_stroke(handle, r, g, b, a) != 0 && set_width(handle, s.width) != 0
            }) && set_mode(handle, fill_mode as i32, i32::from(stroke.is_some())) != 0
        };
        if !ok {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(object)
    }
}

impl DetachedObject<'_, '_> {
    /// Applies `matrix` after the object's current transform, so a new
    /// object can be moved, scaled or rotated before it is inserted. Fails,
    /// changing nothing, for a matrix that is not finite.
    pub fn transform(&mut self, matrix: Matrix) -> Result<(), PdfiumError> {
        let transform = ffi_fn!(FPDFPageObj_TransformF).ok_or(PdfiumError::OperationFailed)?;
        let Matrix { a, b, c, d, e, f } = matrix;
        if ![a, b, c, d, e, f].iter().all(|v| v.is_finite()) {
            return Err(PdfiumError::OperationFailed);
        }
        let matrix = pdfium_sys::FS_MATRIX { a, b, c, d, e, f };
        // SAFETY: we own the object; `matrix` outlives the call.
        if unsafe { transform(self.handle(), &matrix) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::test_pdf::{pdf, stream};
    use crate::{Color, Document, Library, Matrix, Page, PathDrawMode, RectF, SaveMode, Stroke};

    const RED: Color = Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
    };
    const BLUE: Color = Color {
        r: 0,
        g: 0,
        b: 255,
        a: 255,
    };

    /// A 200 × 100 page drawing `content`, with Helvetica as `/F1`.
    fn page_pdf(content: &[u8]) -> Vec<u8> {
        pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream("", content),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ])
    }

    fn rect(left: f32, bottom: f32, right: f32, top: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    fn saved(document: &Document<'_>) -> Vec<u8> {
        document.save_to_bytes(SaveMode::Full, None).unwrap()
    }

    /// The RGB of the pixel at page point (`x`, `y`), rendered at 72 dpi on a
    /// 200 × 100 page.
    fn pixel(page: &Page<'_, '_>, x: usize, y: usize) -> (u8, u8, u8) {
        let bitmap = page.render(72.0).unwrap();
        let rgb = bitmap.to_rgb();
        let at = ((100 - 1 - y) * 200 + x) * 3;
        (rgb[at], rgb[at + 1], rgb[at + 2])
    }

    #[test]
    fn a_new_rectangle_is_saved_with_its_bounds_and_colours() {
        // The page leaves a `cm` in force; new objects must not inherit it.
        let bytes = page_pdf(b"2 0 0 2 0 0 cm 0 0 5 5 re f");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let filled = document
            .new_rect(rect(100.0, 50.0, 120.0, 60.0), Some(RED), None)
            .unwrap();
        page.insert_object(page.object_count(), filled).unwrap();
        let outlined = document
            .new_rect(
                rect(20.0, 40.0, 60.0, 80.0),
                None,
                Some(Stroke {
                    color: BLUE,
                    width: 2.0,
                }),
            )
            .unwrap();
        page.insert_object(page.object_count(), outlined).unwrap();
        let translucent = Color { a: 128, ..RED };
        let both = document
            .new_rect(
                rect(150.0, 10.0, 190.0, 30.0),
                Some(translucent),
                Some(Stroke {
                    color: BLUE,
                    width: 0.0,
                }),
            )
            .unwrap();
        page.insert_object(page.object_count(), both).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_eq!(page.object_count(), 4);
        let bounds = |index: usize| {
            let b = page.object(index).unwrap().bounds().unwrap();
            (b.left, b.bottom, b.right, b.top)
        };
        let rgba = |c: Option<Color>| c.map(|c| (c.r, c.g, c.b, c.a));

        let filled = page.object(1).unwrap();
        assert_eq!(bounds(1), (100.0, 50.0, 120.0, 60.0));
        assert_eq!(
            filled.path_draw_mode(),
            Some(PathDrawMode {
                filled: true,
                stroked: false
            })
        );
        assert_eq!(rgba(filled.fill_color()), Some((255, 0, 0, 255)));

        let outlined = page.object(2).unwrap();
        assert_eq!(bounds(2), (18.0, 38.0, 62.0, 82.0));
        assert_eq!(
            outlined.path_draw_mode(),
            Some(PathDrawMode {
                filled: false,
                stroked: true
            })
        );
        assert_eq!(rgba(outlined.stroke_color()), Some((0, 0, 255, 255)));
        assert_eq!(outlined.stroke_width(), Some(2.0));

        let both = page.object(3).unwrap();
        assert_eq!(
            both.path_draw_mode(),
            Some(PathDrawMode {
                filled: true,
                stroked: true
            })
        );
        assert_eq!(rgba(both.fill_color()), Some((255, 0, 0, 128)));
        assert_eq!(rgba(both.stroke_color()), Some((0, 0, 255, 255)));

        assert_eq!(pixel(&page, 110, 55), (255, 0, 0));
        assert_eq!(pixel(&page, 40, 60), (255, 255, 255), "inside the outline");
        assert_eq!(pixel(&page, 20, 60), (0, 0, 255), "on the outline");
        let (r, g, b) = pixel(&page, 170, 20);
        assert!(
            r == 255 && (120..=135).contains(&g) && g == b,
            "{r} {g} {b}"
        );
    }

    #[test]
    fn a_box_drawn_over_text_hides_it() {
        let bytes = page_pdf(b"BT /F1 20 Tf 10 40 Td (Secret) Tj ET");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let before = page.render(72.0).unwrap().to_luma();
        assert!(before.iter().any(|&v| v < 128), "the text is drawn");

        let text = page.object(0).unwrap().bounds().unwrap();
        let black = Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        let cover = rect(
            text.left - 1.0,
            text.bottom - 1.0,
            text.right + 1.0,
            text.top + 1.0,
        );
        let redaction = document.new_rect(cover, Some(black), None).unwrap();
        page.insert_object(page.object_count(), redaction).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let after = page.render(72.0).unwrap().to_luma();
        // Every pixel is white or the box's black: no grey text edges show.
        assert!(after.iter().all(|&v| v == 0 || v == 255));
        let covered = |x: usize, y: usize| after[(100 - 1 - y) * 200 + x] == 0;
        let (x, y) = (
            ((text.left + text.right) / 2.0) as usize,
            ((text.bottom + text.top) / 2.0) as usize,
        );
        assert!(covered(x, y) && !covered(5, 5));
    }

    #[test]
    fn a_transform_moves_a_new_object() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let mut square = document
            .new_rect(rect(0.0, 0.0, 10.0, 10.0), Some(RED), None)
            .unwrap();
        let bad = Matrix {
            a: f32::NAN,
            d: 1.0,
            ..Matrix::default()
        };
        assert!(square.transform(bad).is_err());
        // Scale by 2, then a quarter turn anticlockwise, then move right.
        let scale = Matrix {
            a: 2.0,
            d: 2.0,
            ..Matrix::default()
        };
        let turn = Matrix {
            b: 1.0,
            c: -1.0,
            e: 100.0,
            f: 30.0,
            ..Matrix::default()
        };
        square.transform(scale).unwrap();
        square.transform(turn).unwrap();
        let b = square.object().bounds().unwrap();
        assert_eq!(
            (b.left, b.bottom, b.right, b.top),
            (80.0, 30.0, 100.0, 50.0)
        );
        page.insert_object(0, square).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let b = page.object(0).unwrap().bounds().unwrap();
        assert_eq!(
            (b.left, b.bottom, b.right, b.top),
            (80.0, 30.0, 100.0, 50.0)
        );
        assert_eq!(pixel(&page, 90, 40), (255, 0, 0));
    }

    #[test]
    fn a_rectangle_that_would_draw_wrongly_or_not_at_all_is_refused() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let stroke = |width| Some(Stroke { color: BLUE, width });
        let unit = rect(0.0, 0.0, 1.0, 1.0);
        for (what, rect, fill, stroke) in [
            ("no paint", unit, None, None),
            (
                "not finite",
                rect(0.0, 0.0, f32::INFINITY, 1.0),
                Some(RED),
                None,
            ),
            ("NaN", rect(f32::NAN, 0.0, 1.0, 1.0), Some(RED), None),
            ("right of left", rect(1.0, 0.0, 0.0, 1.0), Some(RED), None),
            (
                "top below bottom",
                rect(0.0, 1.0, 1.0, 0.0),
                Some(RED),
                None,
            ),
            ("negative width", unit, None, stroke(-1.0)),
            ("NaN width", unit, Some(RED), stroke(f32::NAN)),
        ] {
            assert!(document.new_rect(rect, fill, stroke).is_err(), "{what}");
        }
        // An empty rectangle is a valid, if invisible, path.
        assert!(
            document
                .new_rect(rect(5.0, 5.0, 5.0, 5.0), Some(RED), None)
                .is_ok()
        );
    }
}
