//! Replacing an image object's pixels, so content under a redaction is gone
//! from the file and not only covered.

use crate::bitmap::{Bitmap, BitmapFormat};
use crate::error::PdfiumError;
use crate::ffi_fn;
use crate::page::Page;
use crate::page_object::PageObjectKind;

impl<'doc, 'lib: 'doc> Page<'doc, 'lib> {
    /// Replaces top-level image object `index` with a new image object
    /// drawing `bitmap` where the old one drew: same matrix, same marked
    /// content (so `/MCID` tags and `/OC` visibility are kept), same place
    /// in the content stream. `bitmap` may differ in size from the old
    /// image; it is stretched over the same area. To blank a region, start
    /// from [`PageObject::image_bitmap`], paint over the region with
    /// [`Bitmap::fill_rect`] or [`Bitmap::buffer_mut`], and pass it back.
    ///
    /// Only this object changes. Other objects drawing the same image
    /// XObject, on this page or another, keep the old pixels, which stay in
    /// the file while anything draws them; replace each one. The old
    /// image's `/SMask`, `/Decode` and filters are not carried over: the new
    /// image is stored losslessly, and it is opaque unless `bitmap` is
    /// [`BitmapFormat::Bgra`], whose alpha becomes its soft mask.
    /// [`Self::generate_content`] writes the change.
    ///
    /// Top-level only: inline a form ([`Self::inline_form`]) first.
    ///
    /// Fails, changing nothing, if object `index` is not an image, is
    /// clipped or transparent (PDFium cannot move those onto a new object),
    /// or is a stencil mask (`/ImageMask`, painted in the fill colour, which
    /// a bitmap cannot reproduce); or if `bitmap` is empty or
    /// [`BitmapFormat::BgraPremul`] or [`BitmapFormat::Unknown`]. After
    /// these checks only a PDFium failure can stop it part-way.
    ///
    /// [`PageObject::image_bitmap`]: crate::PageObject::image_bitmap
    pub fn set_image_bitmap(
        &mut self,
        index: usize,
        bitmap: &Bitmap<'_>,
    ) -> Result<(), PdfiumError> {
        let (
            Some(new_image),
            Some(set_bitmap),
            Some(set_matrix),
            Some(get_mark),
            Some(add_mark),
            Some(count_marks),
            Some(get_clip),
            Some(count_clip_paths),
            Some(has_transparency),
            Some(destroy),
            // For `insert`, `remove_object`.
            Some(insert),
            Some(_remove),
        ) = (
            ffi_fn!(FPDFPageObj_NewImageObj),
            ffi_fn!(FPDFImageObj_SetBitmap),
            ffi_fn!(FPDFPageObj_SetMatrix),
            ffi_fn!(FPDFPageObj_GetMark),
            ffi_fn!(FPDFPageObj_AddExistingMark),
            ffi_fn!(FPDFPageObj_CountMarks),
            ffi_fn!(FPDFPageObj_GetClipPath),
            ffi_fn!(FPDFClipPath_CountPaths),
            ffi_fn!(FPDFPageObj_HasTransparency),
            ffi_fn!(FPDFPageObj_Destroy),
            ffi_fn!(FPDFPage_InsertObjectAtIndex),
            ffi_fn!(FPDFPage_RemoveObject),
        )
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let usable_bitmap = bitmap.width() > 0
            && bitmap.height() > 0
            && matches!(
                bitmap.format(),
                BitmapFormat::Gray | BitmapFormat::Bgr | BitmapFormat::Bgrx | BitmapFormat::Bgra
            );
        let old = self
            .object(index)
            .filter(|object| object.kind() == PageObjectKind::Image)
            .ok_or(PdfiumError::OperationFailed)?;
        let m = old.matrix().ok_or(PdfiumError::OperationFailed)?;
        let metadata = old.image_metadata().ok_or(PdfiumError::OperationFailed)?;
        let stencil = metadata.bits_per_pixel == 1
            && metadata.colorspace == pdfium_sys::FPDF_COLORSPACE_UNKNOWN as i32;
        let old = old.handle();
        // SAFETY: `old` is a live object on this page. A clip of text only
        // has zero paths; no clip at all reads -1.
        let (clipped, transparent, marks) = unsafe {
            let clip = get_clip(old);
            (
                !clip.is_null() && count_clip_paths(clip) != -1,
                has_transparency(old) != 0,
                std::os::raw::c_ulong::try_from(count_marks(old)),
            )
        };
        let marks = marks.map_err(|_| PdfiumError::OperationFailed)?;
        if !usable_bitmap || stencil || clipped || transparent {
            return Err(PdfiumError::OperationFailed);
        }

        let matrix = pdfium_sys::FS_MATRIX {
            a: m.a,
            b: m.b,
            c: m.c,
            d: m.d,
            e: m.e,
            f: m.f,
        };
        // SAFETY: the lock is held; `new` is ours until inserted, and
        // destroyed on failure; `old` and its marks live until it is removed
        // below; PDFium copies the bitmap's pixels.
        unsafe {
            let new = new_image(self.doc_handle);
            if new.is_null() {
                return Err(PdfiumError::OperationFailed);
            }
            let built = set_bitmap(std::ptr::null_mut(), 0, new, bitmap.handle()) != 0
                && set_matrix(new, &matrix) != 0
                && (0..marks).all(|i| {
                    let mark = get_mark(old, i);
                    !mark.is_null() && add_mark(new, mark) != 0
                });
            if !built {
                destroy(new);
                return Err(PdfiumError::OperationFailed);
            }
            // PDFium owns `new` from here, even on failure.
            if insert(self.handle, new, index + 1) == 0 {
                return Err(PdfiumError::OperationFailed);
            }
        }
        drop(self.remove_object(index)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::{BitmapFormat, Document, Library, Page, PageObjectKind, SaveMode};

    /// A 200 × 100 page drawing `content`, with these resources:
    /// - `/Im`: a 6 × 2 grey image whose rows are the bytes `SECRET` and
    ///   `PIXELS`;
    /// - `/Mask`: an 8 × 2 stencil mask;
    /// - `/Fx`: a form drawing `/Im`;
    /// - `/Half`: alpha 0.5; `/Off`: a hidden optional content group.
    fn image_pdf(content: &[u8]) -> Vec<u8> {
        pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [9 0 R] /D << /OFF [9 0 R] >> >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /XObject << /Im 5 0 R /Mask 6 0 R /Fx 7 0 R >> /ExtGState << /Half 8 0 R >> /Properties << /Off 9 0 R >> >> >>".to_vec(),
            stream("", content),
            stream(
                "/Type /XObject /Subtype /Image /Width 6 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8",
                b"SECRETPIXELS",
            ),
            stream(
                "/Type /XObject /Subtype /Image /Width 8 /Height 2 /ImageMask true /BitsPerComponent 1",
                &[0xF0, 0x0F],
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 100] /Resources << /XObject << /Im 5 0 R >> >>",
                b"q 30 0 0 20 150 10 cm /Im Do Q",
            ),
            b"<< /ca 0.5 >>".to_vec(),
            b"<< /Type /OCG /Name (Off) >>".to_vec(),
        ])
    }

    fn saved(document: &Document<'_>) -> Vec<u8> {
        document.save_to_bytes(SaveMode::Full, None).unwrap()
    }

    /// The grey level at page point (`x`, `y`), rendered at 72 dpi.
    fn grey(page: &Page<'_, '_>, x: usize, y: usize) -> u8 {
        page.render(72.0).unwrap().to_luma()[(100 - 1 - y) * 200 + x]
    }

    /// Object `index`'s own pixels as grey levels, row by row.
    fn image_greys(page: &Page<'_, '_>, index: usize) -> Vec<u8> {
        let bitmap = page.object(index).unwrap().image_bitmap().unwrap();
        let bpp = bitmap.format().bytes_per_pixel().unwrap();
        let stride = bitmap.stride() as usize;
        (0..bitmap.height() as usize)
            .flat_map(|row| {
                let buffer = bitmap.buffer();
                (0..bitmap.width() as usize)
                    .map(|col| buffer[row * stride + col * bpp])
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn a_blanked_region_is_gone_from_the_saved_image() {
        // The image covers (10, 10) to (70, 50); row 0 is the top half.
        let bytes = image_pdf(b"0 0 5 5 re f q 60 0 0 40 10 10 cm /Im Do Q 0 0 5 5 re f");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let before = page.object(1).unwrap().bounds().unwrap();
        assert_eq!(grey(&page, 15, 40), b'S');

        let bitmap = page.object(1).unwrap().image_bitmap().unwrap();
        assert_eq!(bitmap.format(), BitmapFormat::Gray);
        bitmap.fill_rect(0, 0, 6, 1, 0xFF00_0000);
        page.set_image_bitmap(1, &bitmap).unwrap();
        drop(bitmap);
        assert_eq!(grey(&page, 15, 40), 0, "in memory");
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        assert!(mentions(&bytes, "SECRET") && !mentions(&saved, "SECRET"));
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let kinds: Vec<PageObjectKind> = (0..page.object_count())
            .map(|i| page.object(i).unwrap().kind())
            .collect();
        assert_eq!(
            kinds,
            [
                PageObjectKind::Path,
                PageObjectKind::Image,
                PageObjectKind::Path
            ]
        );
        assert_eq!(page.object(1).unwrap().bounds(), Some(before));
        assert_eq!(image_greys(&page, 1), b"\0\0\0\0\0\0PIXELS");
        assert_eq!((grey(&page, 15, 40), grey(&page, 15, 20)), (0, b'P'));
    }

    #[test]
    fn a_new_bitmap_of_any_size_fills_the_same_area() {
        let bytes = image_pdf(b"q 60 0 0 40 10 10 cm /Im Do Q");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let mut bitmap = library.new_bitmap(3, 3, BitmapFormat::Bgr).unwrap();
        let stride = bitmap.stride() as usize;
        for row in bitmap.buffer_mut().chunks_mut(stride) {
            for pixel in row[..9].chunks_mut(3) {
                pixel.copy_from_slice(&[0, 0, 255]); // BGR red
            }
        }
        page.set_image_bitmap(0, &bitmap).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let b = page.object(0).unwrap().bounds().unwrap();
        assert_eq!((b.left, b.bottom, b.right, b.top), (10.0, 10.0, 70.0, 50.0));
        let rgb = page.render(72.0).unwrap().to_rgb();
        let at = |x: usize, y: usize| {
            let i = ((100 - 1 - y) * 200 + x) * 3;
            (rgb[i], rgb[i + 1], rgb[i + 2])
        };
        assert_eq!(at(11, 11), (255, 0, 0));
        assert_eq!(at(69, 49), (255, 0, 0));
        assert_eq!(at(75, 30), (255, 255, 255));
    }

    #[test]
    fn a_bgra_bitmap_keeps_its_alpha() {
        let bytes = image_pdf(b"1 0 0 rg 0 0 200 100 re f q 60 0 0 40 10 10 cm /Im Do Q");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        // Left pixel opaque black, right pixel fully transparent.
        let mut bitmap = library.new_bitmap(2, 1, BitmapFormat::Bgra).unwrap();
        bitmap.buffer_mut()[..8].copy_from_slice(&[0, 0, 0, 255, 0, 0, 0, 0]);
        page.set_image_bitmap(1, &bitmap).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let rgb = edited.page(0).unwrap().render(72.0).unwrap().to_rgb();
        let at = |x: usize, y: usize| {
            let i = ((100 - 1 - y) * 200 + x) * 3;
            (rgb[i], rgb[i + 1], rgb[i + 2])
        };
        assert_eq!(at(20, 30), (0, 0, 0));
        assert_eq!(at(60, 30), (255, 0, 0), "the page shows through");
    }

    #[test]
    fn other_uses_of_the_same_image_keep_their_pixels() {
        // `/Im` drawn twice on the page and once in a form.
        let bytes =
            image_pdf(b"q 60 0 0 40 10 10 cm /Im Do Q q 60 0 0 40 80 10 cm /Im Do Q /Fx Do");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();
        page.set_image_bitmap(0, &black).unwrap();
        let points = [(15, 40), (85, 40), (152, 25)];
        let greys = |page: &Page<'_, '_>| points.map(|(x, y)| grey(page, x, y));
        assert_eq!(greys(&page), [0, b'S', b'S'], "in memory");
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        assert_eq!(greys(&edited.page(0).unwrap()), [0, b'S', b'S']);
        assert!(mentions(&saved, "SECRET"), "still drawn by the others");
    }

    #[test]
    fn an_inline_image_can_be_replaced() {
        let bytes =
            image_pdf(b"q 60 0 0 40 10 10 cm BI /W 6 /H 2 /CS /G /BPC 8 ID SECRETPIXELS EI Q");
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(grey(&page, 15, 40), b'S');

        let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();
        page.set_image_bitmap(0, &black).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        assert!(!mentions(&saved, "SECRET"));
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        assert_eq!(page.object(0).unwrap().kind(), PageObjectKind::Image);
        assert_eq!((grey(&page, 15, 40), grey(&page, 15, 20)), (0, 0));
    }

    #[test]
    fn marked_content_is_kept() {
        let bytes = image_pdf(
            b"/Figure << /MCID 0 >> BDC q 60 0 0 40 10 10 cm /Im Do Q EMC \
              /OC /Off BDC q 60 0 0 40 80 10 cm /Im Do Q EMC",
        );
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert_eq!(grey(&page, 90, 40), 255, "hidden");

        let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();
        page.set_image_bitmap(0, &black).unwrap();
        page.set_image_bitmap(1, &black).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let page = edited.page(0).unwrap();
        let mcid = |index: usize| {
            let handle = page.object(index).unwrap().handle();
            // SAFETY: `handle` is an object on a loaded page.
            unsafe { crate::ffi!(FPDFPageObj_GetMarkedContentID(handle)) }
        };
        assert_eq!(mcid(0), 0);
        assert_eq!(grey(&page, 15, 40), 0);
        assert_eq!(grey(&page, 90, 40), 255, "still hidden");
    }

    #[test]
    fn an_image_that_cannot_be_replaced_exactly_is_left_alone() {
        let library = Library::init();
        for (what, content) in [
            ("a path", &b"0 0 5 5 re f"[..]),
            (
                "clipped",
                b"q 0 0 30 30 re W n q 60 0 0 40 10 10 cm /Im Do Q Q",
            ),
            ("transparent", b"q /Half gs 60 0 0 40 10 10 cm /Im Do Q"),
            (
                "a stencil mask",
                b"q 60 0 0 40 10 10 cm 1 0 0 rg /Mask Do Q",
            ),
            ("in a form", b"/Fx Do"),
        ] {
            let bytes = image_pdf(content);
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let before = page.render(72.0).unwrap().buffer().to_vec();
            let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();

            assert!(page.set_image_bitmap(0, &black).is_err(), "{what}");
            assert_eq!(page.object_count(), 1, "{what}");
            assert!(page.render(72.0).unwrap().buffer() == before, "{what}");
        }

        let bytes = image_pdf(b"q 60 0 0 40 10 10 cm /Im Do Q");
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();
        assert!(page.set_image_bitmap(1, &black).is_err(), "out of range");
        assert!(library.new_bitmap(0, 1, BitmapFormat::Gray).is_err());
        assert!(library.new_bitmap(1, 1, BitmapFormat::BgraPremul).is_err());
        assert!(library.new_bitmap(1, 1, BitmapFormat::Unknown).is_err());
    }
}
