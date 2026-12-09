//! Creating page objects.
//!
//! A new object is a [`DetachedObject`] of its document: it is on no page
//! until [`Page::insert_object`] puts it on one, and a save sees it once
//! [`Page::generate_content`] has run on that page. Coordinates are PDF user
//! space, the space [`PageObject::bounds`] reports top-level objects in
//! (y up, `/Rotate` not applied).
//!
//! [`Page::insert_object`]: crate::Page::insert_object
//! [`Page::generate_content`]: crate::Page::generate_content
//! [`PageObject::bounds`]: crate::PageObject::bounds

use crate::document::Document;
use crate::error::PdfiumError;
use crate::ffi_fn;
use crate::page_edit::DetachedObject;
use crate::types::{Color, RectF};

/// How a new path is outlined: its colour and line width in user space
/// units.
#[derive(Debug, Clone, Copy)]
pub struct Stroke {
    pub color: Color,
    pub width: f32,
}

impl<'lib> Document<'lib> {
    /// A new rectangle covering `rect`, filled with `fill` and outlined with
    /// `stroke`; an alpha below 255 makes either translucent. The stroke is
    /// centred on the edge, but PDFium's bounds of a stroked path allow a
    /// full line width on each side.
    ///
    /// Fails for a `rect` that is not finite or has `right < left` or
    /// `top < bottom`, a stroke width that is negative or not finite, or
    /// neither fill nor stroke.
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
        let object = DetachedObject::from_owned(handle, self.handle);
        let fill_mode = match fill {
            Some(_) => pdfium_sys::FPDF_FILLMODE_WINDING,
            None => pdfium_sys::FPDF_FILLMODE_NONE,
        };
        // SAFETY: `handle` is a live path object we own.
        let ok = unsafe {
            fill.is_none_or(|c| {
                set_fill(handle, c.r.into(), c.g.into(), c.b.into(), c.a.into()) != 0
            }) && stroke.is_none_or(|Stroke { color: c, width }| {
                set_stroke(handle, c.r.into(), c.g.into(), c.b.into(), c.a.into()) != 0
                    && set_width(handle, width) != 0
            }) && set_mode(handle, fill_mode as i32, stroke.is_some().into()) != 0
        };
        if !ok {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(object)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_pdf::page_pdf;
    use crate::{Color, Library, Matrix, PathDrawMode, RectF, SaveMode, Stroke};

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

    fn rect(left: f32, bottom: f32, right: f32, top: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn new_rectangles_save_with_their_bounds_colours_and_draw_mode() {
        // The page leaves a `cm` in force; new objects must not inherit it.
        let bytes = page_pdf(b"2 0 0 2 0 0 cm 0 0 5 5 re f");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let translucent = Color { a: 128, ..RED };
        let stroke = |width| Some(Stroke { color: BLUE, width });
        for (bounds, fill, stroke) in [
            (rect(100.0, 50.0, 120.0, 60.0), Some(RED), None),
            (rect(20.0, 40.0, 60.0, 80.0), None, stroke(2.0)),
            (
                rect(150.0, 10.0, 190.0, 30.0),
                Some(translucent),
                stroke(0.0),
            ),
        ] {
            let object = document.new_rect(bounds, fill, stroke).unwrap();
            page.insert_object(page.object_count(), object).unwrap();
        }
        page.generate_content().unwrap();
        drop(page);

        let saved = document.save_to_bytes(SaveMode::Full, None).unwrap();
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_eq!(page.object_count(), 4);
        let mode = |filled, stroked| Some(PathDrawMode { filled, stroked });

        let filled = page.object(1).unwrap();
        assert_eq!(filled.bounds(), Some(rect(100.0, 50.0, 120.0, 60.0)));
        assert_eq!(filled.path_draw_mode(), mode(true, false));
        assert_eq!(filled.fill_color(), Some(RED));

        let outlined = page.object(2).unwrap();
        // A full line width on each side.
        assert_eq!(outlined.bounds(), Some(rect(18.0, 38.0, 62.0, 82.0)));
        assert_eq!(outlined.path_draw_mode(), mode(false, true));
        assert_eq!(outlined.stroke_color(), Some(BLUE));
        assert_eq!(outlined.stroke_width(), Some(2.0));

        let both = page.object(3).unwrap();
        assert_eq!(both.path_draw_mode(), mode(true, true));
        assert_eq!(both.fill_color(), Some(translucent));
        assert_eq!(both.stroke_color(), Some(BLUE));
    }

    #[test]
    fn a_transform_applies_after_the_current_one_and_is_saved() {
        let bytes = page_pdf(b"");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let mut square = document
            .new_rect(rect(0.0, 0.0, 10.0, 10.0), Some(RED), None)
            .unwrap();
        let not_finite = Matrix {
            a: f32::NAN,
            d: 1.0,
            ..Matrix::default()
        };
        assert!(square.transform(not_finite).is_err());
        let scale = Matrix {
            a: 2.0,
            d: 2.0,
            ..Matrix::default()
        };
        // A quarter turn anticlockwise, then a move.
        let turn = Matrix {
            b: 1.0,
            c: -1.0,
            e: 100.0,
            f: 30.0,
            ..Matrix::default()
        };
        square.transform(scale).unwrap();
        square.transform(turn).unwrap();
        let expected = rect(80.0, 30.0, 100.0, 50.0);
        assert_eq!(square.object().bounds(), Some(expected));
        page.insert_object(0, square).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = document.save_to_bytes(SaveMode::Full, None).unwrap();
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let bounds = edited.page(0).unwrap().object(0).unwrap().bounds();
        assert_eq!(bounds, Some(expected));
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
                "infinite",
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
        let empty = rect(5.0, 5.0, 5.0, 5.0);
        assert!(document.new_rect(empty, Some(RED), None).is_ok());
    }
}
