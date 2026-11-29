//! Removing and inserting a page's top-level objects.
//!
//! [`Page::inline_form`] moves a form's objects onto the page so each can
//! be edited.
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
use crate::page::{Page, SegmentKind};
use crate::page_object::{PageObject, PageObjectKind, RawPathSegment};
use crate::types::{Matrix, RectF};

/// A page object on no page, owned by the caller and freed on drop. It
/// borrows its document, which owns the resources it draws with.
pub struct DetachedObject<'doc, 'lib: 'doc> {
    handle: pdfium_sys::FPDF_PAGEOBJECT,
    document: pdfium_sys::FPDF_DOCUMENT,
    _doc: PhantomData<&'doc Document<'lib>>,
}

impl<'doc, 'lib: 'doc> DetachedObject<'doc, 'lib> {
    /// Read access. Accessors that need a page report what they can without.
    pub fn object(&self) -> PageObject<'_, 'lib> {
        PageObject::from_handle(self.handle, std::ptr::null_mut())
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
    /// Top-level only: PDFium does not rewrite a Form XObject's stream, so a
    /// child removed from a form would still be saved. Inline the form first
    /// ([`Self::inline_form`]), or remove the whole form.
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
        Ok(DetachedObject {
            handle: object,
            document: self.doc_handle,
            _doc: PhantomData,
        })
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
        // SAFETY: PDFium takes ownership. The checks above rule out failure;
        // if it fails anyway, leak rather than risk a double free.
        if unsafe { insert(self.handle, handle, index) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }

    /// Replaces the Form XObject at top-level `index` with its children,
    /// placed where the form drew them, and returns their new indices.
    /// Nested forms stay forms.
    ///
    /// The clip around the form cannot be moved to its children, so this
    /// fails, changing nothing, unless that clip cuts nothing (none, or
    /// rectangles holding every child). Text clips are not visible to
    /// PDFium's API and are dropped.
    pub fn inline_form(&mut self, index: usize) -> Result<Range<usize>, PdfiumError> {
        let (Some(remove_child), Some(transform), Some(transform_clip)) = (
            ffi_fn!(FPDFFormObj_RemoveObject),
            ffi_fn!(FPDFPageObj_TransformF),
            ffi_fn!(FPDFPageObj_TransformClipPath),
        ) else {
            return Err(PdfiumError::OperationFailed);
        };
        let form = self
            .object(index)
            .filter(|object| object.kind() == PageObjectKind::Form)
            .ok_or(PdfiumError::OperationFailed)?;
        let m = form.matrix().ok_or(PdfiumError::OperationFailed)?;
        if !clip_cuts_nothing(&form, &m) {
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
            let child = DetachedObject {
                handle,
                document: self.doc_handle,
                _doc: PhantomData,
            };
            // Move the child's matrix and clip from form to page space.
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

/// Whether `form`'s clip cuts none of its children: no clip, or rectangles
/// holding them all. `m` is the form's matrix.
fn clip_cuts_nothing(form: &PageObject<'_, '_>, m: &Matrix) -> bool {
    let Some(paths) = form.clip_paths() else {
        return false;
    };
    if paths.is_empty() {
        return true;
    }
    let drawn: Option<Vec<RectF>> = (0..form.form_object_count().unwrap_or(0))
        .map(|index| Some(transform_rect(m, form.form_object(index)?.bounds()?)))
        .collect();
    let Some(drawn) = drawn else {
        return false;
    };
    paths
        .iter()
        .all(|path| clip_rectangle(path).is_some_and(|clip| drawn.iter().all(|r| holds(&clip, r))))
}

/// The axis-aligned box around `r` mapped through `m`.
fn transform_rect(m: &Matrix, r: RectF) -> RectF {
    let corners = [
        (r.left, r.bottom),
        (r.right, r.bottom),
        (r.left, r.top),
        (r.right, r.top),
    ]
    .map(|(x, y)| (m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f));
    let xs = corners.map(|(x, _)| x);
    let ys = corners.map(|(_, y)| y);
    RectF {
        left: xs.into_iter().fold(f32::INFINITY, f32::min),
        right: xs.into_iter().fold(f32::NEG_INFINITY, f32::max),
        bottom: ys.into_iter().fold(f32::INFINITY, f32::min),
        top: ys.into_iter().fold(f32::NEG_INFINITY, f32::max),
    }
}

/// The rectangle a clip path draws, if it is one as `re` draws it.
fn clip_rectangle(path: &[RawPathSegment]) -> Option<RectF> {
    let (first, lines) = path.split_first()?;
    if first.kind != Some(SegmentKind::MoveTo)
        || !(3..=4).contains(&lines.len())
        || lines.iter().any(|s| s.kind != Some(SegmentKind::LineTo))
    {
        return None;
    }
    let mut points: Vec<(f32, f32)> = path.iter().map(|s| s.point).collect::<Option<_>>()?;
    // A fourth line may close the rectangle explicitly.
    if points.len() == 5 && points.pop() != Some(points[0]) {
        return None;
    }
    let edges_along_an_axis = (0..4).all(|i| {
        let (p, q) = (points[i], points[(i + 1) % 4]);
        (p.0 == q.0) != (p.1 == q.1)
    });
    let mut corners = points.clone();
    corners.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
    corners.dedup();
    if !edges_along_an_axis || corners.len() != 4 {
        return None;
    }
    let (xs, ys): (Vec<f32>, Vec<f32>) = points.into_iter().unzip();
    Some(RectF {
        left: xs.iter().copied().fold(f32::INFINITY, f32::min),
        right: xs.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        bottom: ys.iter().copied().fold(f32::INFINITY, f32::min),
        top: ys.iter().copied().fold(f32::NEG_INFINITY, f32::max),
    })
}

/// Whether `outer` holds `inner`, allowing for `f32` rounding.
fn holds(outer: &RectF, inner: &RectF) -> bool {
    const SLACK: f32 = 0.01;
    inner.left >= outer.left - SLACK
        && inner.right <= outer.right + SLACK
        && inner.bottom >= outer.bottom - SLACK
        && inner.top <= outer.top + SLACK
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

        let edited = library
            .load_document_from_bytes(&saved(&document), None)
            .unwrap();
        let text = page_text(&edited, 0);
        assert!(text.contains("Keep") && text.contains("Inner"), "{text:?}");
        assert!(!text.contains("Secret"), "{text:?}");
        // Kept text is now compressed hex; `mentions` must still see it.
        let saved = saved(&document);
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

        let edited = library
            .load_document_from_bytes(&saved(&document), None)
            .unwrap();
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

        let edited = library
            .load_document_from_bytes(&saved(&document), None)
            .unwrap();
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

        let edited = library
            .load_document_from_bytes(&saved(&document), None)
            .unwrap();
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
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /XObject << /Fx 6 0 R >> >> >>".to_vec(),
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
                name: "a page-wide clip that cuts nothing",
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

            let edited = library
                .load_document_from_bytes(&saved(&document), None)
                .unwrap();
            assert_eq!(kinds(&edited, 0), case.inlined, "{name}");
            assert!(pixels(&edited.page(0).unwrap()) == before, "{name}: saved");
        }
    }

    #[test]
    fn a_form_whose_clip_cuts_it_is_not_inlined() {
        let library = Library::init();
        for page_content in [
            &b"q 0 0 30 30 re W n /Fx Do Q"[..],
            b"q 0 0 m 60 0 l 0 60 l h W n /Fx Do Q",
        ] {
            let bytes = form_pdf(page_content, "/BBox [0 0 200 200]", b"0 0 50 50 re f");
            let document = library.load_document_from_bytes(&bytes, None).unwrap();
            let mut page = document.page(0).unwrap();
            let before = pixels(&page);

            assert!(page.inline_form(0).is_err());
            assert_eq!(page.object_count(), 1);
            assert_eq!(page.object(0).unwrap().kind(), PageObjectKind::Form);
            assert!(pixels(&page) == before);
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

        let edited = library
            .load_document_from_bytes(&saved(&document), None)
            .unwrap();
        let text = page_text(&edited, 0);
        assert!(
            text.contains("Secret") && !text.contains("Inner"),
            "{text:?}"
        );
        assert!(mentions(&bytes, "Inner") && !mentions(&saved(&document), "Inner"));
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
