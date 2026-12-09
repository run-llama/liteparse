//! A page's annotations by `/Annots` index, in PDF user space, for callers
//! that edit them. [`Page::annotations`] reads them in viewport space.

use crate::error::PdfiumError;
use crate::page::{Page, annotation_subtype_name};
use crate::types::RectF;
use crate::{ffi, ffi_fn};

/// An annotation's subtype and rectangle.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationInfo {
    /// The lower-case subtype name, as in [`PdfAnnotation::subtype`]
    /// (`"unknown"` when PDFium does not know it).
    ///
    /// [`PdfAnnotation::subtype`]: crate::PdfAnnotation::subtype
    pub subtype: String,
    /// `/Rect` in PDF user space with `top >= bottom`; `None` when absent or
    /// malformed.
    pub rect: Option<RectF>,
}

impl<'doc, 'lib: 'doc> Page<'doc, 'lib> {
    /// The number of entries in the page's `/Annots`.
    pub fn annotation_count(&self) -> usize {
        let count = unsafe { ffi!(FPDFPage_GetAnnotCount(self.handle)) };
        usize::try_from(count).unwrap_or(0)
    }

    /// The subtype and rectangle of annotation `index`; `None` past the end
    /// or when the entry is not an annotation dictionary.
    pub fn annotation_info(&self, index: usize) -> Option<AnnotationInfo> {
        let index = std::os::raw::c_int::try_from(index).ok()?;
        let annot = unsafe { ffi!(FPDFPage_GetAnnot(self.handle, index)) };
        if annot.is_null() {
            return None;
        }
        let subtype = unsafe { ffi!(FPDFAnnot_GetSubtype(annot)) };
        let mut rect = pdfium_sys::FS_RECTF::default();
        let has_rect = unsafe { ffi!(FPDFAnnot_GetRect(annot, &mut rect)) } != 0;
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

    /// Removes annotation `index` from `/Annots`; later annotations move
    /// down one index. Unlike object edits, it needs no
    /// [`Self::generate_content`] before a save.
    ///
    /// Only the `/Annots` entry goes: a saved file still holds the
    /// annotation while something else refers to it, such as its popup's
    /// `/Parent` (remove the popup too) or, for a widget, its form field in
    /// `/AcroForm`.
    ///
    /// Fails, changing nothing, when `index` is past the end.
    pub fn remove_annotation(&mut self, index: usize) -> Result<(), PdfiumError> {
        let remove = ffi_fn!(FPDFPage_RemoveAnnot).ok_or(PdfiumError::OperationFailed)?;
        let index =
            std::os::raw::c_int::try_from(index).map_err(|_| PdfiumError::OperationFailed)?;
        // SAFETY: PDFium checks `index`; `&mut self` rules out a form
        // environment's open view of the page.
        if unsafe { remove(self.handle, index) } == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_pdf::{mentions, pdf};
    use crate::{Document, Library, SaveMode};

    /// Page 1 has a text note and its popup, a square with a `/Rect` given
    /// right to left and top to bottom, and a link. Page 2 has no `/Annots`.
    fn annotated_pdf() -> Vec<u8> {
        pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 8 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>",
            "<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (SecretNote) /Popup 5 0 R >>",
            "<< /Type /Annot /Subtype /Popup /Rect [40 10 90 40] /Parent 4 0 R >>",
            "<< /Type /Annot /Subtype /Square /Rect [180 90 150 60] >>",
            "<< /Type /Annot /Subtype /Link /Rect [100 10 140 20] /A << /S /URI /URI (https://example.com/secret) >> >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>",
        ])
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

        assert_eq!(subtypes(&document), ["text", "popup", "square", "link"]);
        let rect = |left, bottom, right, top| {
            Some(RectF {
                left,
                top,
                right,
                bottom,
            })
        };
        assert_eq!(
            page.annotation_info(0).unwrap().rect,
            rect(10.0, 10.0, 30.0, 30.0)
        );
        assert_eq!(
            page.annotation_info(2).unwrap().rect,
            rect(150.0, 60.0, 180.0, 90.0)
        );
        assert_eq!(page.annotation_info(4), None);
        assert_eq!(document.page(1).unwrap().annotation_count(), 0);
    }

    #[test]
    fn a_removed_annotation_is_gone_from_a_full_save() {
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
        assert!(document.page(1).unwrap().remove_annotation(0).is_err());
    }
}
