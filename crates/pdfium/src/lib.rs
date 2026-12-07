mod annot_edit;
mod bitmap;
mod document;
mod error;
mod font;
mod library;
mod object_create;
mod page;
mod page_edit;
mod page_image;
mod page_object;
mod struct_tree;
mod text_create;
mod text_edit;
mod text_page;
mod types;
mod user_unit;

#[cfg(test)]
mod test_font;
#[cfg(test)]
mod test_pdf;

pub use annot_edit::AnnotationInfo;
pub use bitmap::{Bitmap, BitmapFormat};
pub use document::{
    Document, FormEnvironment, OutlineEntry, SaveMode, SignatureSummary, WRITABLE_VERSIONS,
    XfaPacket,
};
pub use error::PdfiumError;
pub use font::{Font, FontType};
pub use library::Library;
pub use object_create::Stroke;
pub use page::{
    FormPageGuard, ImageBounds, ImageObjectInfo, ImageObjects, Page, PathObject, PathSegment,
    PdfAnnotation, PdfFormField, PdfLink, SegmentKind, ViewportTransform,
};
pub use page_edit::DetachedObject;
pub use page_object::{ImageMetadata, PageObject, PageObjectKind, PathDrawMode, RawPathSegment};
pub use struct_tree::{StructNode, StructureAttributeValue, StructureElement, StructureTree};
pub use text_create::{LoadedFont, StandardFont};
pub use text_page::{TextChar, TextCharIter, TextPage};
pub use types::*;

/// Raw FFI layer, re-exported for callers that need to hold raw handles
/// (e.g. `FPDF_PAGEOBJECT`) returned by the safe wrappers.
pub use pdfium_sys;

/// Unified FFI call macro. On wasm, calls pdfium_sys extern functions directly.
/// On non-wasm, calls through the runtime-loaded function pointers.
#[cfg(not(target_arch = "wasm32"))]
macro_rules! ffi {
    ($fn_name:ident($($args:expr),* $(,)?)) => {
        (pdfium_sys::dynamic::pdfium().$fn_name)($($args),*)
    }
}

#[cfg(target_arch = "wasm32")]
macro_rules! ffi {
    ($fn_name:ident($($args:expr),* $(,)?)) => {
        pdfium_sys::$fn_name($($args),*)
    }
}

pub(crate) use ffi;

/// An optional PDFium function, `None` if the loaded build lacks it (always
/// `Some` on wasm). Resolve all of an operation's functions before its first
/// call, so a missing one fails before anything changes.
#[cfg(not(target_arch = "wasm32"))]
macro_rules! ffi_fn {
    ($fn_name:ident) => {
        pdfium_sys::dynamic::pdfium().$fn_name
    };
}

#[cfg(target_arch = "wasm32")]
macro_rules! ffi_fn {
    ($fn_name:ident) => {
        Some(pdfium_sys::$fn_name)
    };
}

pub(crate) use ffi_fn;
