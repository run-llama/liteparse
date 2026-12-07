//! Removing, inserting and inlining a page's top-level objects.
//!
//! Edits take `&mut Page`, so no [`PageObject`] or text handle can outlive
//! an object it points to. [`Page::generate_content`] writes the edits;
//! until then a save does not see them.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Range;

use crate::document::Document;
use crate::error::PdfiumError;
use crate::ffi_fn;
use crate::page::Page;
use crate::page_object::{PageObject, PageObjectKind};
use crate::types::Matrix;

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
        let (
            Some(remove_child),
            Some(transform),
            Some(transform_clip),
            Some(get_clip),
            Some(count_clip_paths),
            Some(has_transparency),
            Some(count_marks),
        ) = (
            ffi_fn!(FPDFFormObj_RemoveObject),
            ffi_fn!(FPDFPageObj_TransformF),
            ffi_fn!(FPDFPageObj_TransformClipPath),
            ffi_fn!(FPDFPageObj_GetClipPath),
            ffi_fn!(FPDFClipPath_CountPaths),
            ffi_fn!(FPDFPageObj_HasTransparency),
            ffi_fn!(FPDFPageObj_CountMarks),
        )
        else {
            return Err(PdfiumError::OperationFailed);
        };
        let form = self
            .object(index)
            .filter(|object| object.kind() == PageObjectKind::Form)
            .ok_or(PdfiumError::OperationFailed)?;
        let m = form.matrix().ok_or(PdfiumError::OperationFailed)?;
        let handle = form.handle();
        // SAFETY: `handle` is a live object on this page. A clip of text
        // only has zero paths; no clip at all reads -1.
        let clipped = unsafe {
            let clip = get_clip(handle);
            !clip.is_null() && count_clip_paths(clip) != -1
        };
        if clipped || unsafe { has_transparency(handle) != 0 || count_marks(handle) != 0 } {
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

#[cfg(test)]
mod tests {
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::{Document, Library, PageObjectKind, SaveMode};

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

    fn pixels(page: &crate::Page<'_, '_>) -> Vec<u8> {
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
}
