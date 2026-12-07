//! Reading and removing a page's annotations by index.
//!
//! [`Page::annotations`] reads annotations for output, in viewport space.
//! These read the two facts a caller needs to choose what to remove, in PDF
//! user space, the space [`PageObject::bounds`] and text positions use.
//!
//! [`PageObject::bounds`]: crate::PageObject::bounds

use crate::error::PdfiumError;
use crate::page::{Page, annotation_subtype_name};
use crate::types::RectF;
use crate::{ffi, ffi_fn};

/// An annotation's subtype and rectangle.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationInfo {
    /// The subtype's name in lower case, as in [`PdfAnnotation::subtype`]:
    /// `"link"`, `"highlight"`, `"widget"`, `"popup"` and so on; `"unknown"`
    /// for one PDFium does not know.
    ///
    /// [`PdfAnnotation::subtype`]: crate::PdfAnnotation::subtype
    pub subtype: String,
    /// `/Rect` in PDF user space, normalized so `top >= bottom`; `None` when
    /// absent or malformed.
    pub rect: Option<RectF>,
}

impl<'doc, 'lib: 'doc> Page<'doc, 'lib> {
    /// How many entries the page's `/Annots` array has.
    pub fn annotation_count(&self) -> usize {
        // SAFETY: the page is loaded and the lock is held.
        let count = unsafe { ffi!(FPDFPage_GetAnnotCount(self.handle)) };
        usize::try_from(count).unwrap_or(0)
    }

    /// The subtype and rectangle of annotation `index`; `None` past the end
    /// or for an entry that is not an annotation dictionary.
    pub fn annotation_info(&self, index: usize) -> Option<AnnotationInfo> {
        let index = std::os::raw::c_int::try_from(index).ok()?;
        // SAFETY: the page is loaded; the handle is closed below.
        let annot = unsafe { ffi!(FPDFPage_GetAnnot(self.handle, index)) };
        if annot.is_null() {
            return None;
        }
        let mut rect = pdfium_sys::FS_RECTF::default();
        // SAFETY: `annot` is open until the close below.
        let (subtype, has_rect) = unsafe {
            (
                ffi!(FPDFAnnot_GetSubtype(annot)),
                ffi!(FPDFAnnot_GetRect(annot, &mut rect)) != 0,
            )
        };
        unsafe { ffi!(FPDFPage_CloseAnnot(annot)) };
        Some(AnnotationInfo {
            subtype: annotation_subtype_name(subtype).to_string(),
            rect: has_rect.then_some(RectF {
                left: rect.left.min(rect.right),
                top: rect.top.max(rect.bottom),
                right: rect.left.max(rect.right),
                bottom: rect.top.min(rect.bottom),
            }),
        })
    }

    /// Removes annotation `index` from the page; later annotations move
    /// down one index. The change is in the page dictionary, so a save sees
    /// it without [`Self::generate_content`].
    ///
    /// Only the one entry goes:
    /// - a markup annotation's `/Popup` is an annotation of its own; remove
    ///   it too;
    /// - removing a form widget leaves its field, and the field's value, in
    ///   the document's `/AcroForm`.
    ///
    /// A [`SaveMode::Full`] save drops the removed dictionary when nothing
    /// else refers to it. A [`SaveMode::Incremental`] save keeps the
    /// original bytes, the dictionary included.
    ///
    /// Fails, changing nothing, for an index past the end.
    ///
    /// [`SaveMode::Full`]: crate::SaveMode::Full
    /// [`SaveMode::Incremental`]: crate::SaveMode::Incremental
    pub fn remove_annotation(&mut self, index: usize) -> Result<(), PdfiumError> {
        let remove = ffi_fn!(FPDFPage_RemoveAnnot).ok_or(PdfiumError::OperationFailed)?;
        if index >= self.annotation_count() {
            return Err(PdfiumError::OperationFailed);
        }
        let index =
            std::os::raw::c_int::try_from(index).map_err(|_| PdfiumError::OperationFailed)?;
        // SAFETY: the page is loaded, `index` is in range, and `&mut self`
        // excludes a form environment's open view of the page.
        if unsafe { remove(self.handle, index) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_pdf::{mentions, pdf, stream};
    use crate::{Document, Library, SaveMode};

    /// A page with a text note (`/Contents (SecretNote)`) and its popup, a
    /// square whose `/Rect` is given right to left and top to bottom, and a
    /// link. A second page has no `/Annots`.
    fn annotated_pdf() -> Vec<u8> {
        pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 9 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>".to_vec(),
            stream("", b"0 0 5 5 re f"),
            b"<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (SecretNote) /Popup 6 0 R >>".to_vec(),
            b"<< /Type /Annot /Subtype /Popup /Rect [40 10 90 40] /Parent 5 0 R >>".to_vec(),
            b"<< /Type /Annot /Subtype /Square /Rect [180 90 150 60] >>".to_vec(),
            b"<< /Type /Annot /Subtype /Link /Rect [100 10 140 20] /A << /S /URI /URI (https://example.com/secret) >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>".to_vec(),
        ])
    }

    fn rect(left: f32, bottom: f32, right: f32, top: f32) -> Option<RectF> {
        Some(RectF {
            left,
            top,
            right,
            bottom,
        })
    }

    fn subtypes(document: &Document<'_>) -> Vec<String> {
        let page = document.page(0).unwrap();
        (0..page.annotation_count())
            .map(|i| page.annotation_info(i).unwrap().subtype)
            .collect()
    }

    #[test]
    fn annotations_are_read_by_index() {
        let bytes = annotated_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let page = document.page(0).unwrap();

        assert_eq!(page.annotation_count(), 4);
        let info = |index| page.annotation_info(index);
        assert_eq!(
            info(0),
            Some(AnnotationInfo {
                subtype: "text".into(),
                rect: rect(10.0, 10.0, 30.0, 30.0),
            })
        );
        assert_eq!(info(1).unwrap().subtype, "popup");
        assert_eq!(
            info(2),
            Some(AnnotationInfo {
                subtype: "square".into(),
                rect: rect(150.0, 60.0, 180.0, 90.0),
            })
        );
        assert_eq!(info(3).unwrap().subtype, "link");
        assert_eq!(info(4), None);
        assert_eq!(info(usize::MAX), None);
        assert_eq!(document.page(1).unwrap().annotation_count(), 0);
    }

    #[test]
    fn a_removed_annotation_is_gone_from_the_saved_file() {
        let bytes = annotated_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        // The note, then its popup, which moved down to index 0.
        page.remove_annotation(0).unwrap();
        assert_eq!(page.annotation_info(0).unwrap().subtype, "popup");
        page.remove_annotation(0).unwrap();
        drop(page);

        let saved = document.save_to_bytes(SaveMode::Full, None).unwrap();
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        assert_eq!(subtypes(&edited), ["square", "link"]);
        assert!(mentions(&bytes, "SecretNote") && !mentions(&saved, "SecretNote"));
        // An incremental save appends to the original bytes, note and all.
        let appended = document.save_to_bytes(SaveMode::Incremental, None).unwrap();
        let edited = library.load_document_from_bytes(&appended, None).unwrap();
        assert_eq!(subtypes(&edited), ["square", "link"]);
        assert!(mentions(&appended, "SecretNote"));
    }

    #[test]
    fn every_annotation_can_be_removed() {
        let bytes = annotated_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();

        for index in (0..page.annotation_count()).rev() {
            page.remove_annotation(index).unwrap();
        }
        assert_eq!(page.annotation_count(), 0);
        assert!(page.links(&page.view_box().unwrap()).is_empty());
        drop(page);

        let saved = document.save_to_bytes(SaveMode::Full, None).unwrap();
        let edited = library.load_document_from_bytes(&saved, None).unwrap();
        assert_eq!(edited.page(0).unwrap().annotation_count(), 0);
        assert!(!mentions(&saved, "example.com"));
    }

    #[test]
    fn removing_an_annotation_that_is_not_there_is_refused() {
        let bytes = annotated_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&bytes, None).unwrap();
        let mut page = document.page(0).unwrap();
        assert!(page.remove_annotation(4).is_err());
        assert!(page.remove_annotation(usize::MAX).is_err());
        assert_eq!(page.annotation_count(), 4);

        let mut empty = document.page(1).unwrap();
        assert!(empty.remove_annotation(0).is_err());
    }
}
