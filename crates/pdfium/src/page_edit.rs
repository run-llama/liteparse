//! Removing, inserting, inlining and replacing a page's top-level objects.
//!
//! Edits take `&mut Page`, so no [`PageObject`] or text handle can outlive
//! an object it points to. [`Page::generate_content`] writes the edits;
//! until then a save does not see them.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Range;

use crate::bitmap::{Bitmap, BitmapFormat};
use crate::document::Document;
use crate::error::PdfiumError;
use crate::page::Page;
use crate::page_object::{PageObject, PageObjectKind};
use crate::types::Matrix;
use crate::{ffi, ffi_fn};

/// A page object on no page, owned by the caller and freed on drop. It
/// borrows its document, which owns the resources it draws with.
pub struct DetachedObject<'doc, 'lib: 'doc> {
    handle: pdfium_sys::FPDF_PAGEOBJECT,
    document: pdfium_sys::FPDF_DOCUMENT,
    _doc: PhantomData<&'doc Document<'lib>>,
}

impl<'doc, 'lib: 'doc> DetachedObject<'doc, 'lib> {
    /// Takes ownership of `handle`, an object on no page that draws with
    /// `document`'s resources. Callers check that `FPDFPageObj_Destroy`
    /// exists first.
    pub(crate) fn from_owned(
        handle: pdfium_sys::FPDF_PAGEOBJECT,
        document: pdfium_sys::FPDF_DOCUMENT,
    ) -> Self {
        DetachedObject {
            handle,
            document,
            _doc: PhantomData,
        }
    }

    /// Read access; accessors that need the page return less.
    pub fn object(&self) -> PageObject<'_, 'lib> {
        PageObject::from_handle(self.handle, std::ptr::null_mut())
    }

    /// Applies `matrix` after the object's current transform, so it can be
    /// moved, scaled or rotated before it is inserted. A clip path the
    /// object has does not move. Fails, changing nothing, for a matrix that
    /// is not finite.
    pub fn transform(&mut self, matrix: Matrix) -> Result<(), PdfiumError> {
        let transform = ffi_fn!(FPDFPageObj_TransformF).ok_or(PdfiumError::OperationFailed)?;
        let Matrix { a, b, c, d, e, f } = matrix;
        if ![a, b, c, d, e, f].iter().all(|v| v.is_finite()) {
            return Err(PdfiumError::OperationFailed);
        }
        let matrix = pdfium_sys::FS_MATRIX { a, b, c, d, e, f };
        // SAFETY: we own the object; `matrix` outlives the call.
        if unsafe { transform(self.handle, &matrix) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }

    /// Gives up ownership; the caller must hand the handle to PDFium.
    fn into_handle(self) -> pdfium_sys::FPDF_PAGEOBJECT {
        ManuallyDrop::new(self).handle
    }
}

impl Drop for DetachedObject<'_, '_> {
    fn drop(&mut self) {
        // Constructors check that `FPDFPageObj_Destroy` exists.
        if let Some(destroy) = ffi_fn!(FPDFPageObj_Destroy) {
            // SAFETY: we are the only owner.
            unsafe { destroy(self.handle) };
        }
    }
}

impl<'doc, 'lib: 'doc> Page<'doc, 'lib> {
    /// Removes top-level object `index` and returns it.
    ///
    /// Top-level only: PDFium never rewrites a form's stream. Inline the form
    /// ([`Self::inline_form`]) or remove it (`path[0]`) instead.
    ///
    /// No handle into the page can outlive the removal:
    ///
    /// ```compile_fail,E0502
    /// fn remove_first(page: &mut liteparse_pdfium::Page<'_, '_>) {
    ///     let first = page.object(0);
    ///     let removed = page.remove_object(0); // `page` is still borrowed
    ///     drop((first, removed));
    /// }
    /// ```
    pub fn remove_object(
        &mut self,
        index: usize,
    ) -> Result<DetachedObject<'doc, 'lib>, PdfiumError> {
        let (Some(remove), Some(_destroy)) =
            (ffi_fn!(FPDFPage_RemoveObject), ffi_fn!(FPDFPageObj_Destroy))
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let object = self
            .object(index)
            .ok_or(PdfiumError::OperationFailed)?
            .handle();
        // SAFETY: `object` is on this page; `&mut self` excludes other handles.
        if unsafe { remove(self.handle, object) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(DetachedObject::from_owned(object, self.doc_handle))
    }

    /// Inserts `object` as top-level object `index` (`object_count()`
    /// appends). Fails if `index` is past the end or `object` is from
    /// another document; the object is consumed either way.
    pub fn insert_object(
        &mut self,
        index: usize,
        object: DetachedObject<'doc, 'lib>,
    ) -> Result<(), PdfiumError> {
        if object.document != self.doc_handle || index > self.object_count() {
            return Err(PdfiumError::OperationFailed);
        }
        let insert = ffi_fn!(FPDFPage_InsertObjectAtIndex).ok_or(PdfiumError::OperationFailed)?;
        let handle = object.into_handle();
        // SAFETY: PDFium owns the object from here, even on failure.
        if unsafe { insert(self.handle, handle, index) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }

    /// Replaces the Form XObject at top-level `index` with its children,
    /// placed where the form drew them, and returns their new indices.
    /// Nested forms stay forms.
    ///
    /// Fails, changing nothing, if the form is clipped, transparent or in
    /// marked content (such as optional content): PDFium cannot move those
    /// onto its children. An `/OC` entry in the form's own dictionary is not
    /// visible through PDFium's API and is lost. After these checks only a
    /// PDFium failure can stop it part-way, with the form removed.
    pub fn inline_form(&mut self, index: usize) -> Result<Range<usize>, PdfiumError> {
        let (Some(remove_child), Some(transform), Some(transform_clip), Some(count_marks)) = (
            ffi_fn!(FPDFFormObj_RemoveObject),
            ffi_fn!(FPDFPageObj_TransformF),
            ffi_fn!(FPDFPageObj_TransformClipPath),
            ffi_fn!(FPDFPageObj_CountMarks),
        ) else {
            return Err(PdfiumError::OperationFailed);
        };
        let form = self
            .object(index)
            .filter(|object| object.kind() == PageObjectKind::Form)
            .ok_or(PdfiumError::OperationFailed)?;
        let m = form.matrix().ok_or(PdfiumError::OperationFailed)?;
        let handle = form.handle();
        // SAFETY: `handle` is a live object on this page.
        if clipped_or_transparent(handle)? || unsafe { count_marks(handle) } != 0 {
            return Err(PdfiumError::OperationFailed);
        }

        let form = self.remove_object(index)?;
        let matrix = pdfium_sys::FS_MATRIX {
            a: m.a,
            b: m.b,
            c: m.c,
            d: m.d,
            e: m.e,
            f: m.f,
        };
        let mut children = Vec::with_capacity(form.object().form_object_count().unwrap_or(0));
        while let Some(child) = form.object().form_object(0) {
            let handle = child.handle();
            // SAFETY: `handle` is a child of `form`, which we own.
            if unsafe { remove_child(form.handle, handle) } == 0 {
                return Err(PdfiumError::OperationFailed);
            }
            let child = DetachedObject::from_owned(handle, self.doc_handle);
            // Move the child's matrix and clip from form to page space.
            // SAFETY: `handle` is a live child we own.
            if unsafe { transform(handle, &matrix) } == 0 {
                return Err(PdfiumError::OperationFailed);
            }
            unsafe {
                transform_clip(
                    handle,
                    m.a.into(),
                    m.b.into(),
                    m.c.into(),
                    m.d.into(),
                    m.e.into(),
                    m.f.into(),
                )
            };
            children.push(child);
        }
        let count = children.len();
        for (offset, child) in children.into_iter().enumerate() {
            self.insert_object(index + offset, child)?;
        }
        Ok(index..index + count)
    }

    /// Replaces top-level image object `index` with a new image object that
    /// draws `bitmap` in its place: same matrix, same marked content (`/MCID`
    /// tags, `/OC` visibility), same position in the content stream. `bitmap`
    /// is stretched over the old image's area, whatever its size. To blank a
    /// region, take [`PageObject::image_bitmap`], paint over the region with
    /// [`Bitmap::fill_rect`] or [`Bitmap::buffer_mut`], and pass it back.
    ///
    /// Only this object changes. Other objects drawing the same image
    /// XObject keep the old pixels, which stay in the file while anything
    /// draws them. The new image is stored losslessly and is opaque unless
    /// `bitmap` is [`BitmapFormat::Bgra`], whose alpha becomes its soft mask.
    /// The old image's `/SMask` or `/Mask`, and an `/OC` entry in its own
    /// dictionary, are not visible through PDFium's API and are lost.
    ///
    /// Top-level only: inline a form ([`Self::inline_form`]) first.
    ///
    /// Fails, changing nothing, if object `index` is not an image, is clipped
    /// or transparent (PDFium cannot move those onto a new object), or is a
    /// stencil mask (painted in the fill colour, which a bitmap cannot
    /// reproduce); or if `bitmap` is [`BitmapFormat::BgraPremul`] or
    /// [`BitmapFormat::Unknown`]. After these checks only a PDFium failure
    /// can stop it part-way.
    pub fn set_image_bitmap(
        &mut self,
        index: usize,
        bitmap: &Bitmap<'_>,
    ) -> Result<(), PdfiumError> {
        let (
            Some(new_image),
            Some(set_bitmap),
            Some(set_matrix),
            Some(count_marks),
            Some(get_mark),
            Some(add_mark),
            Some(_),
            Some(_),
            Some(_),
        ) = (
            ffi_fn!(FPDFPageObj_NewImageObj),
            ffi_fn!(FPDFImageObj_SetBitmap),
            ffi_fn!(FPDFPageObj_SetMatrix),
            ffi_fn!(FPDFPageObj_CountMarks),
            ffi_fn!(FPDFPageObj_GetMark),
            ffi_fn!(FPDFPageObj_AddExistingMark),
            // For `insert_object` and `remove_object`.
            ffi_fn!(FPDFPage_InsertObjectAtIndex),
            ffi_fn!(FPDFPage_RemoveObject),
            ffi_fn!(FPDFPageObj_Destroy),
        )
        else {
            return Err(PdfiumError::OperationFailed);
        };
        if !matches!(
            bitmap.format(),
            BitmapFormat::Gray | BitmapFormat::Bgr | BitmapFormat::Bgrx | BitmapFormat::Bgra
        ) {
            return Err(PdfiumError::OperationFailed);
        }
        let old = self
            .object(index)
            .filter(|object| object.kind() == PageObjectKind::Image)
            .ok_or(PdfiumError::OperationFailed)?;
        let metadata = old.image_metadata().ok_or(PdfiumError::OperationFailed)?;
        // PDFium reads a stencil mask as 1 bit per pixel with no colour space.
        let stencil = metadata.bits_per_pixel == 1
            && metadata.colorspace == pdfium_sys::FPDF_COLORSPACE_UNKNOWN as i32;
        let old = old.handle();
        if stencil || clipped_or_transparent(old)? {
            return Err(PdfiumError::OperationFailed);
        }
        let mut matrix = pdfium_sys::FS_MATRIX::default();
        // SAFETY: `old` is a live object on this page.
        if unsafe { ffi!(FPDFPageObj_GetMatrix(old, &mut matrix)) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        // SAFETY: as above.
        let marks = std::os::raw::c_ulong::try_from(unsafe { count_marks(old) })
            .map_err(|_| PdfiumError::OperationFailed)?;

        // SAFETY: the lock is held.
        let handle = unsafe { new_image(self.doc_handle) };
        if handle.is_null() {
            return Err(PdfiumError::OperationFailed);
        }
        let new = DetachedObject::from_owned(handle, self.doc_handle);
        // SAFETY: we own `new`; `old` and its marks live until it is removed
        // below; PDFium copies the bitmap's pixels.
        let built = unsafe {
            set_bitmap(std::ptr::null_mut(), 0, handle, bitmap.handle()) != 0
                && set_matrix(handle, &matrix) != 0
                && (0..marks).all(|i| {
                    let mark = get_mark(old, i);
                    !mark.is_null() && add_mark(handle, mark) != 0
                })
        };
        if !built {
            return Err(PdfiumError::OperationFailed);
        }
        self.insert_object(index + 1, new)?;
        self.remove_object(index)?;
        Ok(())
    }

    /// Writes the edits into the page's content stream. Run before saving or
    /// closing the page.
    ///
    /// Known PDFium issue: rewritten text objects lose `Tc`/`Tw` (character
    /// and word spacing), so such text saves tighter than it renders.
    pub fn generate_content(&self) -> Result<(), PdfiumError> {
        let generate = ffi_fn!(FPDFPage_GenerateContent).ok_or(PdfiumError::OperationFailed)?;
        // SAFETY: the page is loaded and the lock is held.
        if unsafe { generate(self.handle) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }
}

/// Whether `object` is clipped or has a transparent graphics state, neither
/// of which PDFium can move onto another object.
fn clipped_or_transparent(object: pdfium_sys::FPDF_PAGEOBJECT) -> Result<bool, PdfiumError> {
    let (Some(get_clip), Some(count_clip_paths), Some(has_transparency)) = (
        ffi_fn!(FPDFPageObj_GetClipPath),
        ffi_fn!(FPDFClipPath_CountPaths),
        ffi_fn!(FPDFPageObj_HasTransparency),
    ) else {
        return Err(PdfiumError::OperationFailed);
    };
    // SAFETY: the caller passes a live object. A clip of text only has zero
    // paths; no clip at all reads -1.
    Ok(unsafe {
        let clip = get_clip(object);
        (!clip.is_null() && count_clip_paths(clip) != -1) || has_transparency(object) != 0
    })
}

#[cfg(test)]
mod tests {
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::{BitmapFormat, Document, Library, Page, PageObjectKind, SaveMode};

    /// Page 0: "Keep", "Secret", a square, and a form with "Inner" and a
    /// square. Page 1 is empty.
    fn edit_pdf() -> Vec<u8> {
        let font = b"/Font << /F1 5 0 R >>";
        let content = b"BT /F1 12 Tf 10 50 Td (Keep) Tj ET BT /F1 12 Tf 10 20 Td (Secret) Tj ET 0 0 5 5 re f q /Fx1 Do Q";
        let form = b"BT /F1 12 Tf 100 20 Td (Inner) Tj ET 150 0 5 5 re f";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 7 0 R] /Count 2 >>".to_vec(),
            [
                b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << "
                    .as_slice(),
                font,
                b" /XObject << /Fx1 6 0 R >> >> >>",
            ]
            .concat(),
            stream("", content),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            stream(
                &format!(
                    "/Type /XObject /Subtype /Form /BBox [0 0 200 100] /Resources << {} >>",
                    std::str::from_utf8(font).unwrap()
                ),
                form,
            ),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 8 0 R >>".to_vec(),
            stream("", b""),
        ];
        pdf(&objects)
    }

    fn page_text(document: &Document<'_>, index: i32) -> String {
        let page = document.page(index).unwrap();
        let text = page.text().unwrap();
        text.get_text(0, text.char_count())
    }

    fn kinds(document: &Document<'_>, index: i32) -> Vec<PageObjectKind> {
        let page = document.page(index).unwrap();
        (0..page.object_count())
            .map(|i| page.object(i).unwrap().kind())
            .collect()
    }

    /// The path of the object that draws the first character of `word`.
    fn path_of(document: &Document<'_>, word: &str) -> Vec<usize> {
        let page = document.page(0).unwrap();
        let text = page.text().unwrap();
        let start = text
            .get_text(0, text.char_count())
            .find(word)
            .expect("word on the page");
        let id = text.char_at(start as i32).unwrap().object_id().unwrap();
        page.object_paths().remove(&id).unwrap()
    }

    fn saved(document: &Document<'_>) -> Vec<u8> {
        document.save_to_bytes(SaveMode::Full, None).unwrap()
    }

    #[test]
    fn a_path_reaches_top_level_objects_and_form_children() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let page = document.page(0).unwrap();

        let kind = |path: &[usize]| page.object_at(path).map(|object| object.kind());
        assert_eq!(kind(&[0]), Some(PageObjectKind::Text));
        assert_eq!(kind(&[2]), Some(PageObjectKind::Path));
        assert_eq!(kind(&[3]), Some(PageObjectKind::Form));
        assert_eq!(kind(&[3, 0]), Some(PageObjectKind::Text));
        assert_eq!(kind(&[3, 1]), Some(PageObjectKind::Path));
        // Empty, out of range, past the end of a form, below a non-form.
        for path in [&[][..], &[4], &[3, 2], &[0, 0]] {
            assert!(page.object_at(path).is_none(), "{path:?}");
        }

        let paths = page.object_paths();
        assert_eq!(paths.len(), 6);
        assert_eq!(paths[&page.object_at(&[3, 1]).unwrap().id()], [3, 1]);
        drop((paths, page));
        assert_eq!(path_of(&document, "Secret"), [1]);
        assert_eq!(path_of(&document, "Inner"), [3, 0]);
    }

    #[test]
    fn a_removed_text_object_is_gone_from_the_saved_file() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        assert_eq!(path_of(&document, "Secret"), [1]);
        let mut page = document.page(0).unwrap();

        let removed = page.remove_object(1).unwrap();
        assert_eq!(removed.object().kind(), PageObjectKind::Text);
        drop(removed);
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let text = page_text(&edited, 0);
        assert!(text.contains("Keep") && text.contains("Inner"), "{text:?}");
        assert!(!text.contains("Secret"), "{text:?}");
        // Kept text is now compressed hex; `mentions` must still see it.
        assert!(mentions(&saved, "Keep") && mentions(&bytes, "Secret"));
        assert!(!mentions(&saved, "Secret"));
        assert_eq!(
            kinds(&edited, 0),
            [
                PageObjectKind::Text,
                PageObjectKind::Path,
                PageObjectKind::Form
            ]
        );
    }

    #[test]
    fn removing_a_form_removes_everything_it_draws() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let path = path_of(&document, "Inner");
        assert_eq!(path, [3, 0]);
        let mut page = document.page(0).unwrap();

        let removed = page.remove_object(path[0]).unwrap();
        assert_eq!(removed.object().form_object_count(), Some(2));
        drop(removed);
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let text = page_text(&edited, 0);
        assert!(text.contains("Secret"), "{text:?}");
        assert!(!text.contains("Inner"), "{text:?}");
        assert_eq!(
            kinds(&edited, 0),
            [
                PageObjectKind::Text,
                PageObjectKind::Text,
                PageObjectKind::Path
            ]
        );
    }

    #[test]
    fn removing_and_reinserting_an_object_restores_the_page() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let original_text = page_text(&document, 0);
        let original_kinds = kinds(&document, 0);
        let mut page = document.page(0).unwrap();

        let removed = page.remove_object(1).unwrap();
        assert_eq!(page.object_count(), 3);
        page.insert_object(1, removed).unwrap();
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        assert_eq!(page_text(&edited, 0), original_text);
        assert_eq!(kinds(&edited, 0), original_kinds);
    }

    #[test]
    fn an_object_moves_to_another_page_of_the_document() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut from = document.page(0).unwrap();
        let mut to = document.page(1).unwrap();

        let moved = from.remove_object(1).unwrap();
        to.insert_object(to.object_count(), moved).unwrap();
        from.generate_content().unwrap();
        to.generate_content().unwrap();
        drop((from, to));

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        assert!(!page_text(&edited, 0).contains("Secret"));
        assert_eq!(page_text(&edited, 1), "Secret");
    }

    #[test]
    fn edits_without_a_valid_target_are_refused() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let other = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        assert!(page.remove_object(4).is_err());
        let removed = page.remove_object(0).unwrap();
        assert!(page.insert_object(4, removed).is_err());
        let foreign = other.page(0).unwrap().remove_object(0).unwrap();
        assert!(page.insert_object(0, foreign).is_err());

        // Only the removal that succeeded changed the page.
        assert_eq!(page.object_count(), 3);
    }

    /// A page drawing form `/Fx`, which may draw `/Fy` (a blue square).
    fn form_pdf(page_content: &[u8], form_dict: &str, form_content: &[u8]) -> Vec<u8> {
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [8 0 R] /D << /OFF [8 0 R] >> >> >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /XObject << /Fx 6 0 R >> /Font << /F1 5 0 R >> /ExtGState << /Half << /ca 0.5 >> >> /Properties << /Off 8 0 R >> >> >>".to_vec(),
            stream("", page_content),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
            stream(
                &format!(
                    "/Type /XObject /Subtype /Form /Resources << /Font << /F1 5 0 R >> /XObject << /Fy 7 0 R >> >> {form_dict}"
                ),
                form_content,
            ),
            stream(
                "/Type /XObject /Subtype /Form /BBox [0 0 200 200]",
                b"0 0 1 rg 0 0 8 8 re f",
            ),
            b"<< /Type /OCG /Name (Off) >>".to_vec(),
        ];
        pdf(&objects)
    }

    fn pixels(page: &Page<'_, '_>) -> Vec<u8> {
        page.render(144.0).unwrap().buffer().to_vec()
    }

    /// A page with one form, and the object kinds inlining it should leave.
    struct InlineCase {
        name: &'static str,
        page: &'static [u8],
        form_dict: &'static str,
        form: &'static [u8],
        inlined: &'static [PageObjectKind],
    }

    #[test]
    fn an_inlined_form_draws_the_same_page() {
        use PageObjectKind::{Form, Path, Text};
        let full = "/BBox [0 0 200 200]";
        let cases = [
            InlineCase {
                name: "text and a square, under the form's matrix and the page's",
                page: b"q 2 0 0 2 10 10 cm /Fx Do Q",
                form_dict: "/BBox [0 0 200 200] /Matrix [1 0 0 1 5 5]",
                form: b"BT /F1 8 Tf 2 2 Td (Hi) Tj ET 1 0 0 rg 20 0 10 10 re f",
                inlined: &[Text, Path],
            },
            InlineCase {
                name: "rotated",
                page: b"q 0 1 -1 0 150 10 cm /Fx Do Q",
                form_dict: full,
                form: b"BT /F1 8 Tf 2 2 Td (Hi) Tj ET 0 0 10 4 re f",
                inlined: &[Text, Path],
            },
            InlineCase {
                name: "a clip inside the form, scaled",
                page: b"q 3 0 0 3 10 10 cm /Fx Do Q",
                form_dict: "/BBox [0 0 15 15] /Matrix [1 0 0 1 2 2]",
                form: b"q 0 0 10 30 re W n 0 0 50 50 re f Q 20 0 4 4 re f",
                inlined: &[Path, Path],
            },
            InlineCase {
                name: "a page-wide clip, which PDFium drops",
                page: b"0 0 200 100 re W n q 2 0 0 2 10 10 cm /Fx Do Q",
                form_dict: full,
                form: b"0 0 20 20 re f",
                inlined: &[Path],
            },
            InlineCase {
                name: "a nested form stays a form",
                page: b"q 1 0 0 1 20 20 cm /Fx Do Q",
                form_dict: "/BBox [0 0 200 200] /Matrix [2 0 0 2 0 0]",
                form: b"/Fy Do 30 0 5 5 re f",
                inlined: &[Form, Path],
            },
            InlineCase {
                name: "an empty form",
                page: b"/Fx Do",
                form_dict: full,
                form: b"",
                inlined: &[],
            },
        ];
        let library = Library::init();
        for case in cases {
            let name = case.name;
            let bytes = form_pdf(case.page, case.form_dict, case.form);
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let before = pixels(&page);

            assert_eq!(
                page.inline_form(0).unwrap(),
                0..case.inlined.len(),
                "{name}"
            );
            assert!(pixels(&page) == before, "{name}: in memory");
            page.generate_content().unwrap();
            drop(page);

            let saved = saved(&document);
            let edited = library.load_document_from_bytes(&saved, None).unwrap();
            assert_eq!(kinds(&edited, 0), case.inlined, "{name}");
            assert!(pixels(&edited.page(0).unwrap()) == before, "{name}: saved");
        }
    }

    #[test]
    fn a_form_inlining_would_change_is_not_inlined() {
        let library = Library::init();
        let full = "/BBox [0 0 200 200]";
        let group = "/BBox [0 0 200 200] /Group << /S /Transparency >>";
        for (page_content, form_dict) in [
            (&b"q 0 0 30 30 re W n /Fx Do Q"[..], full),
            (b"q 0 0 m 60 0 l 0 60 l h W n /Fx Do Q", full),
            // Clipped by text.
            (b"BT /F1 40 Tf 7 Tr 0 10 Td (HI) Tj ET /Fx Do", full),
            // A transparency group under page alpha.
            (b"/Half gs /Fx Do", group),
            // Hidden optional content.
            (b"/OC /Off BDC /Fx Do EMC", full),
        ] {
            let bytes = form_pdf(page_content, form_dict, b"0 0 50 50 re f 20 20 50 50 re f");
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let before = pixels(&page);
            let objects = page.object_count();
            let form = objects - 1;

            let what = String::from_utf8_lossy(page_content);
            assert!(page.inline_form(form).is_err(), "{what}");
            assert_eq!(page.object_count(), objects, "{what}");
            assert_eq!(page.object(form).unwrap().kind(), PageObjectKind::Form);
            assert!(pixels(&page) == before, "{what}");
        }
    }

    #[test]
    fn text_from_an_inlined_form_can_be_removed_on_its_own() {
        let bytes = edit_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        assert!(page.inline_form(0).is_err(), "not a form");
        assert_eq!(page.inline_form(3).unwrap(), 3..5);
        page.generate_content().unwrap();
        drop(page);
        let path = path_of(&document, "Inner");
        assert_eq!(path, [3]);
        let mut page = document.page(0).unwrap();
        drop(page.remove_object(path[0]).unwrap());
        page.generate_content().unwrap();
        drop(page);

        let saved = saved(&document);
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        let text = page_text(&edited, 0);
        assert!(
            text.contains("Secret") && !text.contains("Inner"),
            "{text:?}"
        );
        assert!(mentions(&bytes, "Inner") && !mentions(&saved, "Inner"));
        assert_eq!(
            kinds(&edited, 0),
            [
                PageObjectKind::Text,
                PageObjectKind::Text,
                PageObjectKind::Path,
                PageObjectKind::Path
            ]
        );
    }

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

    /// The colour at point (`x`, `y`) of an `image_pdf` page, rendered at 72 dpi.
    fn rgb(page: &Page<'_, '_>, x: usize, y: usize) -> [u8; 3] {
        let i = ((100 - 1 - y) * 200 + x) * 3;
        page.render(72.0).unwrap().to_rgb()[i..i + 3]
            .try_into()
            .unwrap()
    }

    fn grey(page: &Page<'_, '_>, x: usize, y: usize) -> u8 {
        rgb(page, x, y)[0]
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
        use PageObjectKind::{Image, Path};
        assert_eq!(kinds(&edited, 0), [Path, Image, Path]);
        let page = edited.page(0).unwrap();
        assert_eq!(page.object(1).unwrap().bounds(), Some(before));
        // The first byte of each pixel, whatever format PDFium decodes it to.
        let pixels = page.object(1).unwrap().image_bitmap().unwrap();
        let bpp = pixels.format().bytes_per_pixel().unwrap();
        let firsts: Vec<u8> = (pixels.buffer().chunks(pixels.stride() as usize))
            .flat_map(|row| row[..6 * bpp].iter().step_by(bpp).copied())
            .collect();
        assert_eq!(firsts, b"\0\0\0\0\0\0PIXELS");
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
                pixel.copy_from_slice(&[0, 0, 255]);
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
        assert_eq!(rgb(&page, 11, 11), [255, 0, 0]);
        assert_eq!(rgb(&page, 69, 49), [255, 0, 0]);
        assert_eq!(rgb(&page, 75, 30), [255, 255, 255]);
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
        let page = edited.page(0).unwrap();
        assert_eq!(rgb(&page, 20, 30), [0, 0, 0]);
        assert_eq!(rgb(&page, 60, 30), [255, 0, 0], "the page shows through");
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
        assert_eq!(kinds(&edited, 0), [PageObjectKind::Image]);
        let page = edited.page(0).unwrap();
        assert_eq!((grey(&page, 15, 40), grey(&page, 15, 20)), (0, 0));
    }

    #[test]
    fn a_replaced_image_keeps_its_marked_content() {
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
        let first = page.object(0).unwrap().handle();
        // SAFETY: `first` is an object on a loaded page.
        assert_eq!(
            unsafe { crate::ffi!(FPDFPageObj_GetMarkedContentID(first)) },
            0
        );
        assert_eq!(grey(&page, 15, 40), 0);
        assert_eq!(grey(&page, 90, 40), 255, "still hidden");
    }

    #[test]
    fn an_image_a_replacement_would_change_is_left_alone() {
        let library = Library::init();
        for (what, content) in [
            (
                "clipped",
                &b"q 0 0 30 30 re W n q 60 0 0 40 10 10 cm /Im Do Q Q"[..],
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
            let before = pixels(&page);
            let black = library.new_bitmap(1, 1, BitmapFormat::Gray).unwrap();

            assert!(page.set_image_bitmap(0, &black).is_err(), "{what}");
            assert_eq!(page.object_count(), 1, "{what}");
            assert!(pixels(&page) == before, "{what}");
        }
    }
}
