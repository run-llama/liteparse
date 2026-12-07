//! Runtime loading of the pdfium shared library via `libloading`.
//!
//! On non-wasm targets, pdfium is loaded at runtime instead of being linked
//! at compile time. This avoids rpath issues when `liteparse` is used as a
//! library dependency in other Rust projects.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use libloading::Library;

use crate::*;

static BINDINGS: OnceLock<PdfiumBindings> = OnceLock::new();

/// The compile-time lib directory baked in by pdfium-sys's build.rs.
const PDFIUM_LIB_DIR: &str = env!("PDFIUM_LIB_DIR");

macro_rules! load_fn {
    ($lib:expr, $name:literal) => {{
        let sym = unsafe { $lib.get::<*const ()>($name.as_bytes())? };
        unsafe { std::mem::transmute(*sym) }
    }};
}

/// Like `load_fn!`, but yields `None` instead of failing the whole load when
/// the symbol is missing. For APIs a trimmed pdfium build may omit — callers
/// must degrade gracefully rather than assume the function exists.
macro_rules! load_fn_opt {
    ($lib:expr, $name:literal) => {{
        unsafe { $lib.get::<*const ()>($name.as_bytes()) }
            .ok()
            .map(|sym| unsafe { std::mem::transmute(*sym) })
    }};
}

/// Holds all pdfium function pointers loaded at runtime.
pub struct PdfiumBindings {
    // Keep the library handle alive — dropping it would unload the symbols.
    _lib: Library,

    // -- Library lifecycle --
    pub FPDF_InitLibrary: unsafe extern "C" fn(),
    pub FPDF_GetLastError: unsafe extern "C" fn() -> std::os::raw::c_ulong,

    // -- Document --
    pub FPDF_LoadDocument: unsafe extern "C" fn(FPDF_STRING, FPDF_BYTESTRING) -> FPDF_DOCUMENT,
    pub FPDF_LoadMemDocument: unsafe extern "C" fn(
        *const std::os::raw::c_void,
        std::os::raw::c_int,
        FPDF_BYTESTRING,
    ) -> FPDF_DOCUMENT,
    pub FPDF_CloseDocument: unsafe extern "C" fn(FPDF_DOCUMENT),
    pub FPDF_GetPageCount: unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_int,
    pub FPDF_GetFormType: unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_int,
    pub FPDFCatalog_IsTagged: unsafe extern "C" fn(FPDF_DOCUMENT) -> FPDF_BOOL,
    pub FPDFDOC_InitFormFillEnvironment:
        unsafe extern "C" fn(FPDF_DOCUMENT, *mut FPDF_FORMFILLINFO) -> FPDF_FORMHANDLE,
    pub FPDFDOC_ExitFormFillEnvironment: unsafe extern "C" fn(FPDF_FORMHANDLE),
    pub FORM_OnAfterLoadPage: unsafe extern "C" fn(FPDF_PAGE, FPDF_FORMHANDLE),
    pub FORM_OnBeforeClosePage: unsafe extern "C" fn(FPDF_PAGE, FPDF_FORMHANDLE),
    pub FORM_DoDocumentJSAction: unsafe extern "C" fn(FPDF_FORMHANDLE),
    pub FORM_DoDocumentOpenAction: unsafe extern "C" fn(FPDF_FORMHANDLE),
    pub FORM_DoPageAAction: unsafe extern "C" fn(FPDF_PAGE, FPDF_FORMHANDLE, std::os::raw::c_int),
    pub FPDF_FFLDraw: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_BITMAP,
        FPDF_PAGE,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
    ),
    pub FPDF_GetMetaText: unsafe extern "C" fn(
        FPDF_DOCUMENT,
        FPDF_BYTESTRING,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_GetPageLabel: unsafe extern "C" fn(
        FPDF_DOCUMENT,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_GetFileVersion:
        unsafe extern "C" fn(FPDF_DOCUMENT, *mut std::os::raw::c_int) -> FPDF_BOOL,
    pub FPDF_GetSecurityHandlerRevision: unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_int,
    pub FPDF_GetDocPermissions: unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_ulong,
    // Loaded optionally like the signature calls below; callers treat a missing symbol as
    // "no viewer preference".
    pub FPDF_VIEWERREF_GetName: Option<
        unsafe extern "C" fn(
            FPDF_DOCUMENT,
            FPDF_BYTESTRING,
            *mut std::os::raw::c_char,
            std::os::raw::c_ulong,
        ) -> std::os::raw::c_ulong,
    >,
    // `fpdf_signature` is absent from some trimmed pdfium builds, so these
    // three load optionally and callers fall back to "no signature info".
    pub FPDF_GetSignatureCount: Option<unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_int>,
    pub FPDF_GetSignatureObject:
        Option<unsafe extern "C" fn(FPDF_DOCUMENT, std::os::raw::c_int) -> FPDF_SIGNATURE>,
    pub FPDFSignatureObj_GetByteRange: Option<
        unsafe extern "C" fn(
            FPDF_SIGNATURE,
            *mut std::os::raw::c_int,
            std::os::raw::c_ulong,
        ) -> std::os::raw::c_ulong,
    >,
    pub FPDF_GetXFAPacketCount: unsafe extern "C" fn(FPDF_DOCUMENT) -> std::os::raw::c_int,
    pub FPDF_GetXFAPacketName: unsafe extern "C" fn(
        FPDF_DOCUMENT,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_GetXFAPacketContent: unsafe extern "C" fn(
        FPDF_DOCUMENT,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
        *mut std::os::raw::c_ulong,
    ) -> FPDF_BOOL,

    pub FPDF_GetPageSizeByIndexF:
        unsafe extern "C" fn(FPDF_DOCUMENT, std::os::raw::c_int, *mut FS_SIZEF) -> FPDF_BOOL,

    // -- Page --
    pub FPDF_LoadPage: unsafe extern "C" fn(FPDF_DOCUMENT, std::os::raw::c_int) -> FPDF_PAGE,
    pub FPDF_ClosePage: unsafe extern "C" fn(FPDF_PAGE),
    pub FPDF_GetPageWidthF: unsafe extern "C" fn(FPDF_PAGE) -> f32,
    pub FPDF_GetPageHeightF: unsafe extern "C" fn(FPDF_PAGE) -> f32,
    pub FPDF_GetPageBoundingBox: unsafe extern "C" fn(FPDF_PAGE, *mut FS_RECTF) -> FPDF_BOOL,
    pub FPDFPage_GetRotation: unsafe extern "C" fn(FPDF_PAGE) -> std::os::raw::c_int,
    pub FPDFPage_SetRotation: unsafe extern "C" fn(FPDF_PAGE, std::os::raw::c_int),
    pub FPDFPage_SetCropBox: unsafe extern "C" fn(FPDF_PAGE, f32, f32, f32, f32),
    /// LlamaParse fork API (absent from stock pdfium and older fork
    /// releases); callers fall back to the raw-byte `/UserUnit` scan.
    pub FPDFPage_GetUserUnit: Option<unsafe extern "C" fn(FPDF_PAGE) -> f32>,
    pub FPDFPage_Flatten:
        Option<unsafe extern "C" fn(FPDF_PAGE, std::os::raw::c_int) -> std::os::raw::c_int>,
    /// Page-editing functions (object edits, widget-appearance copies).
    /// Optional: a build without them still parses.
    pub FPDF_CreateNewDocument: Option<unsafe extern "C" fn() -> FPDF_DOCUMENT>,
    pub FPDF_ImportPagesByIndex: Option<
        unsafe extern "C" fn(
            FPDF_DOCUMENT,
            FPDF_DOCUMENT,
            *const std::os::raw::c_int,
            std::os::raw::c_ulong,
            std::os::raw::c_int,
        ) -> FPDF_BOOL,
    >,
    pub FPDFPage_RemoveObject:
        Option<unsafe extern "C" fn(FPDF_PAGE, FPDF_PAGEOBJECT) -> FPDF_BOOL>,
    pub FPDFPageObj_Destroy: Option<unsafe extern "C" fn(FPDF_PAGEOBJECT)>,
    pub FPDFPage_GenerateContent: Option<unsafe extern "C" fn(FPDF_PAGE) -> FPDF_BOOL>,
    pub FPDFPage_InsertObjectAtIndex:
        Option<unsafe extern "C" fn(FPDF_PAGE, FPDF_PAGEOBJECT, usize) -> FPDF_BOOL>,
    pub FPDFFormObj_RemoveObject:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, FPDF_PAGEOBJECT) -> FPDF_BOOL>,
    pub FPDFPageObj_TransformF:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, *const FS_MATRIX) -> FPDF_BOOL>,
    pub FPDFPageObj_TransformClipPath:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, f64, f64, f64, f64, f64, f64)>,
    pub FPDFPageObj_HasTransparency: Option<unsafe extern "C" fn(FPDF_PAGEOBJECT) -> FPDF_BOOL>,
    pub FPDFPageObj_CountMarks:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int>,
    pub FPDFText_SetCharcodes:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, *const u32, usize) -> FPDF_BOOL>,
    pub FPDFText_SetPositions:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, *const f32, usize) -> FPDF_BOOL>,
    pub FPDFPageObj_SetMatrix:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, *const FS_MATRIX) -> FPDF_BOOL>,
    /// Fork API (chromium/8193+): a text object's own glyphs, which a text
    /// page may merge or drop.
    pub FPDFTextObj_CountGlyphs:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int>,
    pub FPDFTextObj_GetGlyphs: Option<
        unsafe extern "C" fn(
            FPDF_PAGEOBJECT,
            std::os::raw::c_int,
            std::os::raw::c_int,
            *mut FPDF_GLYPH_LP,
        ) -> std::os::raw::c_int,
    >,
    /// New path objects (`Document::new_rect`).
    pub FPDFPageObj_CreateNewRect:
        Option<unsafe extern "C" fn(f32, f32, f32, f32) -> FPDF_PAGEOBJECT>,
    pub FPDFPageObj_SetFillColor: Option<
        unsafe extern "C" fn(
            FPDF_PAGEOBJECT,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
        ) -> FPDF_BOOL,
    >,
    pub FPDFPageObj_SetStrokeColor: Option<
        unsafe extern "C" fn(
            FPDF_PAGEOBJECT,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
            std::os::raw::c_uint,
        ) -> FPDF_BOOL,
    >,
    pub FPDFPageObj_SetStrokeWidth: Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, f32) -> FPDF_BOOL>,
    pub FPDFPath_SetDrawMode:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, std::os::raw::c_int, FPDF_BOOL) -> FPDF_BOOL>,
    /// New text objects and the fonts they draw with (`Document::new_text`).
    pub FPDFText_LoadStandardFont:
        Option<unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_BYTESTRING) -> FPDF_FONT>,
    pub FPDFText_LoadFont: Option<
        unsafe extern "C" fn(
            FPDF_DOCUMENT,
            *const u8,
            u32,
            std::os::raw::c_int,
            FPDF_BOOL,
        ) -> FPDF_FONT,
    >,
    pub FPDFFont_Close: Option<unsafe extern "C" fn(FPDF_FONT)>,
    pub FPDFPageObj_CreateTextObj:
        Option<unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_FONT, f32) -> FPDF_PAGEOBJECT>,
    pub FPDFText_SetText:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, FPDF_WIDESTRING) -> FPDF_BOOL>,
    /// `fpdf_save.h`: writing a document back out (see
    /// `Document::save_to_bytes`). Optional: a trimmed build without them
    /// cannot save, which a read-only parse never needs.
    pub FPDF_SaveAsCopy:
        Option<unsafe extern "C" fn(FPDF_DOCUMENT, *mut FPDF_FILEWRITE, FPDF_DWORD) -> FPDF_BOOL>,
    pub FPDF_SaveWithVersion: Option<
        unsafe extern "C" fn(
            FPDF_DOCUMENT,
            *mut FPDF_FILEWRITE,
            FPDF_DWORD,
            std::os::raw::c_int,
        ) -> FPDF_BOOL,
    >,
    pub FPDF_PageToDevice: unsafe extern "C" fn(
        FPDF_PAGE,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        f64,
        f64,
        *mut std::os::raw::c_int,
        *mut std::os::raw::c_int,
    ) -> FPDF_BOOL,

    // -- Page objects --
    pub FPDFPage_CountObjects: unsafe extern "C" fn(FPDF_PAGE) -> std::os::raw::c_int,
    pub FPDFPage_GetObject: unsafe extern "C" fn(FPDF_PAGE, std::os::raw::c_int) -> FPDF_PAGEOBJECT,
    pub FPDFPageObj_GetType: unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    pub FPDFPageObj_GetBounds:
        unsafe extern "C" fn(FPDF_PAGEOBJECT, *mut f32, *mut f32, *mut f32, *mut f32) -> FPDF_BOOL,
    pub FPDFPageObj_GetMarkedContentID:
        unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    pub FPDFImageObj_GetRenderedBitmap:
        unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_PAGE, FPDF_PAGEOBJECT) -> FPDF_BITMAP,
    pub FPDFImageObj_GetBitmap: unsafe extern "C" fn(FPDF_PAGEOBJECT) -> FPDF_BITMAP,
    /// Replacing an image's pixels (`Page::set_image_bitmap`). Optional: an
    /// edit a parse never needs.
    pub FPDFPageObj_NewImageObj: Option<unsafe extern "C" fn(FPDF_DOCUMENT) -> FPDF_PAGEOBJECT>,
    pub FPDFImageObj_SetBitmap: Option<
        unsafe extern "C" fn(
            *mut FPDF_PAGE,
            std::os::raw::c_int,
            FPDF_PAGEOBJECT,
            FPDF_BITMAP,
        ) -> FPDF_BOOL,
    >,
    pub FPDFPageObj_GetMark:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, std::os::raw::c_ulong) -> FPDF_PAGEOBJECTMARK>,
    pub FPDFPageObj_AddExistingMark:
        Option<unsafe extern "C" fn(FPDF_PAGEOBJECT, FPDF_PAGEOBJECTMARK) -> FPDF_BOOL>,
    pub FPDFImageObj_GetImageDataDecoded: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFImageObj_GetImageDataRaw: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFImageObj_GetImageFilterCount:
        unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    pub FPDFImageObj_GetImageFilter: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFImageObj_GetImageMetadata:
        unsafe extern "C" fn(FPDF_PAGEOBJECT, FPDF_PAGE, *mut FPDF_IMAGEOBJ_METADATA) -> FPDF_BOOL,
    pub FPDFImageObj_GetImagePixelSize: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
    ) -> FPDF_BOOL,
    pub FPDFPageObj_GetClipPath: Option<unsafe extern "C" fn(FPDF_PAGEOBJECT) -> FPDF_CLIPPATH>,
    pub FPDFClipPath_CountPaths: Option<unsafe extern "C" fn(FPDF_CLIPPATH) -> std::os::raw::c_int>,
    pub FPDFClipPath_CountPathSegments:
        Option<unsafe extern "C" fn(FPDF_CLIPPATH, std::os::raw::c_int) -> std::os::raw::c_int>,
    pub FPDFClipPath_GetPathSegment: Option<
        unsafe extern "C" fn(
            FPDF_CLIPPATH,
            std::os::raw::c_int,
            std::os::raw::c_int,
        ) -> FPDF_PATHSEGMENT,
    >,
    pub FPDFPageObj_GetMatrix: unsafe extern "C" fn(FPDF_PAGEOBJECT, *mut FS_MATRIX) -> FPDF_BOOL,
    pub FPDFPageObj_GetStrokeColor: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
    ) -> FPDF_BOOL,
    pub FPDFPageObj_GetFillColor: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
    ) -> FPDF_BOOL,
    pub FPDFPageObj_GetStrokeWidth: unsafe extern "C" fn(FPDF_PAGEOBJECT, *mut f32) -> FPDF_BOOL,
    pub FPDFPath_GetDrawMode: unsafe extern "C" fn(
        FPDF_PAGEOBJECT,
        *mut std::os::raw::c_int,
        *mut FPDF_BOOL,
    ) -> FPDF_BOOL,
    pub FPDFFormObj_CountObjects: unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    pub FPDFFormObj_GetObject:
        unsafe extern "C" fn(FPDF_PAGEOBJECT, std::os::raw::c_ulong) -> FPDF_PAGEOBJECT,
    pub FPDFPath_CountSegments: unsafe extern "C" fn(FPDF_PAGEOBJECT) -> std::os::raw::c_int,
    pub FPDFPath_GetPathSegment:
        unsafe extern "C" fn(FPDF_PAGEOBJECT, std::os::raw::c_int) -> FPDF_PATHSEGMENT,
    pub FPDFPathSegment_GetPoint:
        unsafe extern "C" fn(FPDF_PATHSEGMENT, *mut f32, *mut f32) -> FPDF_BOOL,
    pub FPDFPathSegment_GetType: unsafe extern "C" fn(FPDF_PATHSEGMENT) -> std::os::raw::c_int,
    pub FPDFPathSegment_GetClose: unsafe extern "C" fn(FPDF_PATHSEGMENT) -> FPDF_BOOL,

    // -- TextPage --
    pub FPDFText_LoadPage: unsafe extern "C" fn(FPDF_PAGE) -> FPDF_TEXTPAGE,
    pub FPDFText_ClosePage: unsafe extern "C" fn(FPDF_TEXTPAGE),
    pub FPDFText_CountChars: unsafe extern "C" fn(FPDF_TEXTPAGE) -> std::os::raw::c_int,
    pub FPDFText_GetUnicode:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_uint,
    pub FPDFText_GetCharCode:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_uint,
    /// Fork API (chromium/8028+); absent in older fork builds, so optional.
    pub FPDFText_GetCharInfoBatch: Option<
        unsafe extern "C" fn(
            FPDF_TEXTPAGE,
            std::os::raw::c_int,
            std::os::raw::c_int,
            *mut FPDF_CHARINFO_LP,
        ) -> std::os::raw::c_int,
    >,
    pub FPDFText_GetFontSize: unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> f64,
    pub FPDFText_GetFontWeight:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDFText_GetFontInfo: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
        *mut std::os::raw::c_int,
    ) -> std::os::raw::c_ulong,
    pub FPDFText_GetCharAngle: unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> f32,
    pub FPDFText_GetCharBox: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        *mut f64,
        *mut f64,
        *mut f64,
        *mut f64,
    ) -> FPDF_BOOL,
    pub FPDFText_GetLooseCharBox:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int, *mut FS_RECTF) -> FPDF_BOOL,
    pub FPDFText_GetCharOrigin:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int, *mut f64, *mut f64) -> FPDF_BOOL,
    pub FPDFText_GetMatrix:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int, *mut FS_MATRIX) -> FPDF_BOOL,
    pub FPDFText_IsGenerated:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDFText_IsHyphen:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDFText_HasUnicodeMapError:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDFText_GetTextObject:
        unsafe extern "C" fn(FPDF_TEXTPAGE, std::os::raw::c_int) -> FPDF_PAGEOBJECT,
    pub FPDFText_GetStrokeColor: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
    ) -> FPDF_BOOL,
    pub FPDFText_GetFillColor: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
        *mut std::os::raw::c_uint,
    ) -> FPDF_BOOL,
    pub FPDFText_CountRects: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        std::os::raw::c_int,
    ) -> std::os::raw::c_int,
    pub FPDFText_GetRect: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        *mut f64,
        *mut f64,
        *mut f64,
        *mut f64,
    ) -> FPDF_BOOL,
    pub FPDFText_GetBoundedText: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        f64,
        f64,
        f64,
        f64,
        *mut std::os::raw::c_ushort,
        std::os::raw::c_int,
    ) -> std::os::raw::c_int,
    pub FPDFText_GetText: unsafe extern "C" fn(
        FPDF_TEXTPAGE,
        std::os::raw::c_int,
        std::os::raw::c_int,
        *mut std::os::raw::c_ushort,
    ) -> std::os::raw::c_int,
    pub FPDFTextObj_GetTextRenderMode:
        unsafe extern "C" fn(FPDF_PAGEOBJECT) -> FPDF_TEXT_RENDERMODE,

    // -- Bitmap --
    pub FPDFBitmap_CreateEx: unsafe extern "C" fn(
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_int,
    ) -> FPDF_BITMAP,
    pub FPDFBitmap_Destroy: unsafe extern "C" fn(FPDF_BITMAP),
    pub FPDFBitmap_GetWidth: unsafe extern "C" fn(FPDF_BITMAP) -> std::os::raw::c_int,
    pub FPDFBitmap_GetHeight: unsafe extern "C" fn(FPDF_BITMAP) -> std::os::raw::c_int,
    pub FPDFBitmap_GetStride: unsafe extern "C" fn(FPDF_BITMAP) -> std::os::raw::c_int,
    pub FPDFBitmap_GetFormat: unsafe extern "C" fn(FPDF_BITMAP) -> std::os::raw::c_int,
    pub FPDFBitmap_GetBuffer: unsafe extern "C" fn(FPDF_BITMAP) -> *mut std::os::raw::c_void,
    pub FPDFBitmap_FillRect: unsafe extern "C" fn(
        FPDF_BITMAP,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        FPDF_DWORD,
    ) -> FPDF_BOOL,

    // -- Rendering --
    pub FPDF_RenderPageBitmap: unsafe extern "C" fn(
        FPDF_BITMAP,
        FPDF_PAGE,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
        std::os::raw::c_int,
    ),

    // -- Font --
    pub FPDFTextObj_GetFont: unsafe extern "C" fn(FPDF_PAGEOBJECT) -> FPDF_FONT,
    pub FPDFFont_GetBaseFontName:
        unsafe extern "C" fn(FPDF_FONT, *mut std::os::raw::c_char, usize) -> usize,
    pub FPDFFont_GetType: unsafe extern "C" fn(FPDF_FONT) -> FPDF_FONT_TYPE,
    pub FPDFFont_GetIsEmbedded: unsafe extern "C" fn(FPDF_FONT) -> std::os::raw::c_int,
    pub FPDFFont_GetAscent: unsafe extern "C" fn(FPDF_FONT, f32, *mut f32) -> FPDF_BOOL,
    pub FPDFFont_GetDescent: unsafe extern "C" fn(FPDF_FONT, f32, *mut f32) -> FPDF_BOOL,
    pub FPDFFont_GetGlyphWidth: unsafe extern "C" fn(FPDF_FONT, u32, f32, *mut f32) -> FPDF_BOOL,
    pub FPDFFont_GetGlyphWidthFromCharCode:
        unsafe extern "C" fn(FPDF_FONT, u32, f32, *mut f32) -> FPDF_BOOL,
    pub FPDFFont_GetGlyphPathFromCharCode:
        unsafe extern "C" fn(FPDF_FONT, u32, f32) -> FPDF_GLYPHPATH,
    pub FPDFGlyphPath_CountGlyphSegments:
        unsafe extern "C" fn(FPDF_GLYPHPATH) -> std::os::raw::c_int,
    pub FPDFGlyphPath_GetGlyphPathSegment:
        unsafe extern "C" fn(FPDF_GLYPHPATH, std::os::raw::c_int) -> FPDF_PATHSEGMENT,
    pub FPDFFont_HasToUnicode: unsafe extern "C" fn(FPDF_FONT) -> FPDF_BOOL,
    pub FPDFFont_GetCharGlyphName: unsafe extern "C" fn(
        FPDF_FONT,
        u32,
        *mut std::os::raw::c_char,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFFont_GetEncoding: unsafe extern "C" fn(
        FPDF_FONT,
        *mut std::os::raw::c_char,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFFont_GetCharGlyphIndex: unsafe extern "C" fn(FPDF_FONT, u32) -> std::os::raw::c_int,
    pub FPDFFont_GetFontData:
        unsafe extern "C" fn(FPDF_FONT, *mut u8, usize, *mut usize) -> FPDF_BOOL,

    // -- Outline (bookmarks) --
    pub FPDFBookmark_GetFirstChild:
        unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_BOOKMARK) -> FPDF_BOOKMARK,
    pub FPDFBookmark_GetNextSibling:
        unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_BOOKMARK) -> FPDF_BOOKMARK,
    pub FPDFBookmark_GetTitle: unsafe extern "C" fn(
        FPDF_BOOKMARK,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFBookmark_GetDest: unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_BOOKMARK) -> FPDF_DEST,
    pub FPDFBookmark_GetAction: unsafe extern "C" fn(FPDF_BOOKMARK) -> FPDF_ACTION,
    pub FPDFAction_GetDest: unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_ACTION) -> FPDF_DEST,
    pub FPDFAction_GetURIPath: unsafe extern "C" fn(
        FPDF_DOCUMENT,
        FPDF_ACTION,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFLink_Enumerate:
        unsafe extern "C" fn(FPDF_PAGE, *mut std::os::raw::c_int, *mut FPDF_LINK) -> FPDF_BOOL,
    pub FPDFLink_GetAction: unsafe extern "C" fn(FPDF_LINK) -> FPDF_ACTION,
    pub FPDFLink_GetAnnotRect: unsafe extern "C" fn(FPDF_LINK, *mut FS_RECTF) -> FPDF_BOOL,
    pub FPDFLink_CountQuadPoints: unsafe extern "C" fn(FPDF_LINK) -> std::os::raw::c_int,
    pub FPDFLink_GetQuadPoints:
        unsafe extern "C" fn(FPDF_LINK, std::os::raw::c_int, *mut FS_QUADPOINTSF) -> FPDF_BOOL,
    // -- Annotations --
    pub FPDFPage_GetAnnotCount: unsafe extern "C" fn(FPDF_PAGE) -> std::os::raw::c_int,
    pub FPDFPage_GetAnnot: unsafe extern "C" fn(FPDF_PAGE, std::os::raw::c_int) -> FPDF_ANNOTATION,
    pub FPDFPage_CloseAnnot: unsafe extern "C" fn(FPDF_ANNOTATION),
    /// Optional: an edit (`Page::remove_annotation`) a parse never needs.
    pub FPDFPage_RemoveAnnot:
        Option<unsafe extern "C" fn(FPDF_PAGE, std::os::raw::c_int) -> FPDF_BOOL>,
    pub FPDFAnnot_GetSubtype: unsafe extern "C" fn(FPDF_ANNOTATION) -> FPDF_ANNOTATION_SUBTYPE,
    pub FPDFAnnot_GetStringValue: unsafe extern "C" fn(
        FPDF_ANNOTATION,
        FPDF_BYTESTRING,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_HasKey: unsafe extern "C" fn(FPDF_ANNOTATION, FPDF_BYTESTRING) -> FPDF_BOOL,
    pub FPDFAnnot_GetRect: unsafe extern "C" fn(FPDF_ANNOTATION, *mut FS_RECTF) -> FPDF_BOOL,
    pub FPDFAnnot_HasAttachmentPoints: unsafe extern "C" fn(FPDF_ANNOTATION) -> FPDF_BOOL,
    pub FPDFAnnot_CountAttachmentPoints: unsafe extern "C" fn(FPDF_ANNOTATION) -> usize,
    pub FPDFAnnot_GetAttachmentPoints:
        unsafe extern "C" fn(FPDF_ANNOTATION, usize, *mut FS_QUADPOINTSF) -> FPDF_BOOL,
    pub FPDFAnnot_GetLink: unsafe extern "C" fn(FPDF_ANNOTATION) -> FPDF_LINK,
    pub FPDFAnnot_GetLinkedAnnot:
        unsafe extern "C" fn(FPDF_ANNOTATION, FPDF_BYTESTRING) -> FPDF_ANNOTATION,
    pub FPDFAnnot_GetObjNum: unsafe extern "C" fn(FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetFlags: unsafe extern "C" fn(FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_SetFlags:
        Option<unsafe extern "C" fn(FPDF_ANNOTATION, std::os::raw::c_int) -> FPDF_BOOL>,
    pub FPDFAnnot_GetObjectCount: unsafe extern "C" fn(FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetObject:
        unsafe extern "C" fn(FPDF_ANNOTATION, std::os::raw::c_int) -> FPDF_PAGEOBJECT,
    pub FPDFAnnot_GetFormFieldFlags:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetFormFieldName: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_ANNOTATION,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_GetFormFieldAlternateName: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_ANNOTATION,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_GetFormFieldType:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetFormFieldValue: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_ANNOTATION,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_GetFormFieldExportValue: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_ANNOTATION,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_GetOptionCount:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetOptionLabel: unsafe extern "C" fn(
        FPDF_FORMHANDLE,
        FPDF_ANNOTATION,
        std::os::raw::c_int,
        *mut FPDF_WCHAR,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDFAnnot_IsOptionSelected:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION, std::os::raw::c_int) -> FPDF_BOOL,
    pub FPDFAnnot_IsChecked: unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> FPDF_BOOL,
    pub FPDFAnnot_GetFormControlCount:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFAnnot_GetFormControlIndex:
        unsafe extern "C" fn(FPDF_FORMHANDLE, FPDF_ANNOTATION) -> std::os::raw::c_int,
    pub FPDFDest_GetDestPageIndex:
        unsafe extern "C" fn(FPDF_DOCUMENT, FPDF_DEST) -> std::os::raw::c_int,
    pub FPDFDest_GetLocationInPage: unsafe extern "C" fn(
        FPDF_DEST,
        *mut FPDF_BOOL,
        *mut FPDF_BOOL,
        *mut FPDF_BOOL,
        *mut FS_FLOAT,
        *mut FS_FLOAT,
        *mut FS_FLOAT,
    ) -> FPDF_BOOL,

    // -- Structure tree --
    pub FPDF_StructTree_GetForPage: unsafe extern "C" fn(FPDF_PAGE) -> FPDF_STRUCTTREE,
    pub FPDF_StructTree_Close: unsafe extern "C" fn(FPDF_STRUCTTREE),
    pub FPDF_StructTree_CountChildren: unsafe extern "C" fn(FPDF_STRUCTTREE) -> std::os::raw::c_int,
    pub FPDF_StructTree_GetChildAtIndex:
        unsafe extern "C" fn(FPDF_STRUCTTREE, std::os::raw::c_int) -> FPDF_STRUCTELEMENT,
    pub FPDF_StructElement_GetType: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_StructElement_GetAltText: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_StructElement_GetActualText: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_StructElement_GetID: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_StructElement_GetTitle: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
    pub FPDF_StructElement_CountChildren:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetChildAtIndex:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT, std::os::raw::c_int) -> FPDF_STRUCTELEMENT,
    pub FPDF_StructElement_GetChildMarkedContentID:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetMarkedContentID:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetMarkedContentIdCount:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetMarkedContentIdAtIndex:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetChildObjNum:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT, std::os::raw::c_int) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetAttributeCount:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT) -> std::os::raw::c_int,
    pub FPDF_StructElement_GetAttributeAtIndex:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT, std::os::raw::c_int) -> FPDF_STRUCTELEMENT_ATTR,
    pub FPDF_StructElement_Attr_GetCount:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT_ATTR) -> std::os::raw::c_int,
    pub FPDF_StructElement_Attr_GetName: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT_ATTR,
        std::os::raw::c_int,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
        *mut std::os::raw::c_ulong,
    ) -> FPDF_BOOL,
    pub FPDF_StructElement_Attr_GetValue: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT_ATTR,
        FPDF_BYTESTRING,
    )
        -> FPDF_STRUCTELEMENT_ATTR_VALUE,
    pub FPDF_StructElement_Attr_GetType:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT_ATTR_VALUE) -> FPDF_OBJECT_TYPE,
    pub FPDF_StructElement_Attr_GetBooleanValue:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT_ATTR_VALUE, *mut FPDF_BOOL) -> FPDF_BOOL,
    pub FPDF_StructElement_Attr_GetNumberValue:
        unsafe extern "C" fn(FPDF_STRUCTELEMENT_ATTR_VALUE, *mut f32) -> FPDF_BOOL,
    pub FPDF_StructElement_Attr_GetStringValue: unsafe extern "C" fn(
        FPDF_STRUCTELEMENT_ATTR_VALUE,
        *mut std::os::raw::c_void,
        std::os::raw::c_ulong,
        *mut std::os::raw::c_ulong,
    ) -> FPDF_BOOL,
}

// SAFETY: PdfiumBindings contains only function pointers and a Library handle.
// The Library handle is thread-safe (it just holds a dlopen handle).
// Function pointers are inherently Send+Sync.
unsafe impl Send for PdfiumBindings {}
unsafe impl Sync for PdfiumBindings {}

impl PdfiumBindings {
    fn load(lib: Library) -> Result<Self, libloading::Error> {
        Ok(Self {
            FPDF_InitLibrary: load_fn!(lib, "FPDF_InitLibrary"),
            FPDF_GetLastError: load_fn!(lib, "FPDF_GetLastError"),
            FPDF_LoadDocument: load_fn!(lib, "FPDF_LoadDocument"),
            FPDF_LoadMemDocument: load_fn!(lib, "FPDF_LoadMemDocument"),
            FPDF_CloseDocument: load_fn!(lib, "FPDF_CloseDocument"),
            FPDF_GetPageCount: load_fn!(lib, "FPDF_GetPageCount"),
            FPDF_GetPageSizeByIndexF: load_fn!(lib, "FPDF_GetPageSizeByIndexF"),
            FPDF_GetFormType: load_fn!(lib, "FPDF_GetFormType"),
            FPDFCatalog_IsTagged: load_fn!(lib, "FPDFCatalog_IsTagged"),
            FPDFDOC_InitFormFillEnvironment: load_fn!(lib, "FPDFDOC_InitFormFillEnvironment"),
            FPDFDOC_ExitFormFillEnvironment: load_fn!(lib, "FPDFDOC_ExitFormFillEnvironment"),
            FORM_OnAfterLoadPage: load_fn!(lib, "FORM_OnAfterLoadPage"),
            FORM_OnBeforeClosePage: load_fn!(lib, "FORM_OnBeforeClosePage"),
            FORM_DoDocumentJSAction: load_fn!(lib, "FORM_DoDocumentJSAction"),
            FORM_DoDocumentOpenAction: load_fn!(lib, "FORM_DoDocumentOpenAction"),
            FORM_DoPageAAction: load_fn!(lib, "FORM_DoPageAAction"),
            FPDF_FFLDraw: load_fn!(lib, "FPDF_FFLDraw"),
            FPDF_GetMetaText: load_fn!(lib, "FPDF_GetMetaText"),
            FPDF_GetPageLabel: load_fn!(lib, "FPDF_GetPageLabel"),
            FPDF_GetFileVersion: load_fn!(lib, "FPDF_GetFileVersion"),
            FPDF_GetSecurityHandlerRevision: load_fn!(lib, "FPDF_GetSecurityHandlerRevision"),
            FPDF_GetDocPermissions: load_fn!(lib, "FPDF_GetDocPermissions"),
            FPDF_VIEWERREF_GetName: load_fn_opt!(lib, "FPDF_VIEWERREF_GetName"),
            FPDF_GetSignatureCount: load_fn_opt!(lib, "FPDF_GetSignatureCount"),
            FPDF_GetSignatureObject: load_fn_opt!(lib, "FPDF_GetSignatureObject"),
            FPDFSignatureObj_GetByteRange: load_fn_opt!(lib, "FPDFSignatureObj_GetByteRange"),
            FPDF_GetXFAPacketCount: load_fn!(lib, "FPDF_GetXFAPacketCount"),
            FPDF_GetXFAPacketName: load_fn!(lib, "FPDF_GetXFAPacketName"),
            FPDF_GetXFAPacketContent: load_fn!(lib, "FPDF_GetXFAPacketContent"),
            FPDF_LoadPage: load_fn!(lib, "FPDF_LoadPage"),
            FPDF_ClosePage: load_fn!(lib, "FPDF_ClosePage"),
            FPDF_GetPageWidthF: load_fn!(lib, "FPDF_GetPageWidthF"),
            FPDF_GetPageHeightF: load_fn!(lib, "FPDF_GetPageHeightF"),
            FPDF_GetPageBoundingBox: load_fn!(lib, "FPDF_GetPageBoundingBox"),
            FPDFPage_GetRotation: load_fn!(lib, "FPDFPage_GetRotation"),
            FPDFPage_SetRotation: load_fn!(lib, "FPDFPage_SetRotation"),
            FPDFPage_SetCropBox: load_fn!(lib, "FPDFPage_SetCropBox"),
            FPDFPage_GetUserUnit: load_fn_opt!(lib, "FPDFPage_GetUserUnit"),
            FPDFPage_Flatten: load_fn_opt!(lib, "FPDFPage_Flatten"),
            FPDF_CreateNewDocument: load_fn_opt!(lib, "FPDF_CreateNewDocument"),
            FPDF_ImportPagesByIndex: load_fn_opt!(lib, "FPDF_ImportPagesByIndex"),
            FPDFPage_RemoveObject: load_fn_opt!(lib, "FPDFPage_RemoveObject"),
            FPDFPageObj_Destroy: load_fn_opt!(lib, "FPDFPageObj_Destroy"),
            FPDFPage_GenerateContent: load_fn_opt!(lib, "FPDFPage_GenerateContent"),
            FPDFPage_InsertObjectAtIndex: load_fn_opt!(lib, "FPDFPage_InsertObjectAtIndex"),
            FPDFFormObj_RemoveObject: load_fn_opt!(lib, "FPDFFormObj_RemoveObject"),
            FPDFPageObj_TransformF: load_fn_opt!(lib, "FPDFPageObj_TransformF"),
            FPDFPageObj_TransformClipPath: load_fn_opt!(lib, "FPDFPageObj_TransformClipPath"),
            FPDFPageObj_HasTransparency: load_fn_opt!(lib, "FPDFPageObj_HasTransparency"),
            FPDFPageObj_CountMarks: load_fn_opt!(lib, "FPDFPageObj_CountMarks"),
            FPDFText_SetCharcodes: load_fn_opt!(lib, "FPDFText_SetCharcodes"),
            FPDFText_SetPositions: load_fn_opt!(lib, "FPDFText_SetPositions"),
            FPDFPageObj_SetMatrix: load_fn_opt!(lib, "FPDFPageObj_SetMatrix"),
            FPDFTextObj_CountGlyphs: load_fn_opt!(lib, "FPDFTextObj_CountGlyphs"),
            FPDFTextObj_GetGlyphs: load_fn_opt!(lib, "FPDFTextObj_GetGlyphs"),
            FPDFPageObj_CreateNewRect: load_fn_opt!(lib, "FPDFPageObj_CreateNewRect"),
            FPDFPageObj_SetFillColor: load_fn_opt!(lib, "FPDFPageObj_SetFillColor"),
            FPDFPageObj_SetStrokeColor: load_fn_opt!(lib, "FPDFPageObj_SetStrokeColor"),
            FPDFPageObj_SetStrokeWidth: load_fn_opt!(lib, "FPDFPageObj_SetStrokeWidth"),
            FPDFPath_SetDrawMode: load_fn_opt!(lib, "FPDFPath_SetDrawMode"),
            FPDFText_LoadStandardFont: load_fn_opt!(lib, "FPDFText_LoadStandardFont"),
            FPDFText_LoadFont: load_fn_opt!(lib, "FPDFText_LoadFont"),
            FPDFFont_Close: load_fn_opt!(lib, "FPDFFont_Close"),
            FPDFPageObj_CreateTextObj: load_fn_opt!(lib, "FPDFPageObj_CreateTextObj"),
            FPDFText_SetText: load_fn_opt!(lib, "FPDFText_SetText"),
            FPDF_SaveAsCopy: load_fn_opt!(lib, "FPDF_SaveAsCopy"),
            FPDF_SaveWithVersion: load_fn_opt!(lib, "FPDF_SaveWithVersion"),
            FPDF_PageToDevice: load_fn!(lib, "FPDF_PageToDevice"),
            FPDFPage_CountObjects: load_fn!(lib, "FPDFPage_CountObjects"),
            FPDFPage_GetObject: load_fn!(lib, "FPDFPage_GetObject"),
            FPDFPageObj_GetType: load_fn!(lib, "FPDFPageObj_GetType"),
            FPDFPageObj_GetBounds: load_fn!(lib, "FPDFPageObj_GetBounds"),
            FPDFPageObj_GetMarkedContentID: load_fn!(lib, "FPDFPageObj_GetMarkedContentID"),
            FPDFImageObj_GetRenderedBitmap: load_fn!(lib, "FPDFImageObj_GetRenderedBitmap"),
            FPDFImageObj_GetBitmap: load_fn!(lib, "FPDFImageObj_GetBitmap"),
            FPDFPageObj_NewImageObj: load_fn_opt!(lib, "FPDFPageObj_NewImageObj"),
            FPDFImageObj_SetBitmap: load_fn_opt!(lib, "FPDFImageObj_SetBitmap"),
            FPDFPageObj_GetMark: load_fn_opt!(lib, "FPDFPageObj_GetMark"),
            FPDFPageObj_AddExistingMark: load_fn_opt!(lib, "FPDFPageObj_AddExistingMark"),
            FPDFImageObj_GetImageDataDecoded: load_fn!(lib, "FPDFImageObj_GetImageDataDecoded"),
            FPDFImageObj_GetImageDataRaw: load_fn!(lib, "FPDFImageObj_GetImageDataRaw"),
            FPDFImageObj_GetImageFilterCount: load_fn!(lib, "FPDFImageObj_GetImageFilterCount"),
            FPDFImageObj_GetImageFilter: load_fn!(lib, "FPDFImageObj_GetImageFilter"),
            FPDFImageObj_GetImageMetadata: load_fn!(lib, "FPDFImageObj_GetImageMetadata"),
            FPDFImageObj_GetImagePixelSize: load_fn!(lib, "FPDFImageObj_GetImagePixelSize"),
            FPDFPageObj_GetClipPath: load_fn_opt!(lib, "FPDFPageObj_GetClipPath"),
            FPDFClipPath_CountPaths: load_fn_opt!(lib, "FPDFClipPath_CountPaths"),
            FPDFClipPath_CountPathSegments: load_fn_opt!(lib, "FPDFClipPath_CountPathSegments"),
            FPDFClipPath_GetPathSegment: load_fn_opt!(lib, "FPDFClipPath_GetPathSegment"),
            FPDFPageObj_GetMatrix: load_fn!(lib, "FPDFPageObj_GetMatrix"),
            FPDFPageObj_GetStrokeColor: load_fn!(lib, "FPDFPageObj_GetStrokeColor"),
            FPDFPageObj_GetFillColor: load_fn!(lib, "FPDFPageObj_GetFillColor"),
            FPDFPageObj_GetStrokeWidth: load_fn!(lib, "FPDFPageObj_GetStrokeWidth"),
            FPDFPath_GetDrawMode: load_fn!(lib, "FPDFPath_GetDrawMode"),
            FPDFFormObj_CountObjects: load_fn!(lib, "FPDFFormObj_CountObjects"),
            FPDFFormObj_GetObject: load_fn!(lib, "FPDFFormObj_GetObject"),
            FPDFPath_CountSegments: load_fn!(lib, "FPDFPath_CountSegments"),
            FPDFPath_GetPathSegment: load_fn!(lib, "FPDFPath_GetPathSegment"),
            FPDFPathSegment_GetPoint: load_fn!(lib, "FPDFPathSegment_GetPoint"),
            FPDFPathSegment_GetType: load_fn!(lib, "FPDFPathSegment_GetType"),
            FPDFPathSegment_GetClose: load_fn!(lib, "FPDFPathSegment_GetClose"),
            FPDFText_LoadPage: load_fn!(lib, "FPDFText_LoadPage"),
            FPDFText_ClosePage: load_fn!(lib, "FPDFText_ClosePage"),
            FPDFText_CountChars: load_fn!(lib, "FPDFText_CountChars"),
            FPDFText_GetUnicode: load_fn!(lib, "FPDFText_GetUnicode"),
            FPDFText_GetCharCode: load_fn!(lib, "FPDFText_GetCharCode"),
            FPDFText_GetCharInfoBatch: load_fn_opt!(lib, "FPDFText_GetCharInfoBatch"),
            FPDFText_GetFontSize: load_fn!(lib, "FPDFText_GetFontSize"),
            FPDFText_GetFontWeight: load_fn!(lib, "FPDFText_GetFontWeight"),
            FPDFText_GetFontInfo: load_fn!(lib, "FPDFText_GetFontInfo"),
            FPDFText_GetCharAngle: load_fn!(lib, "FPDFText_GetCharAngle"),
            FPDFText_GetCharBox: load_fn!(lib, "FPDFText_GetCharBox"),
            FPDFText_GetLooseCharBox: load_fn!(lib, "FPDFText_GetLooseCharBox"),
            FPDFText_GetCharOrigin: load_fn!(lib, "FPDFText_GetCharOrigin"),
            FPDFText_GetMatrix: load_fn!(lib, "FPDFText_GetMatrix"),
            FPDFText_IsGenerated: load_fn!(lib, "FPDFText_IsGenerated"),
            FPDFText_IsHyphen: load_fn!(lib, "FPDFText_IsHyphen"),
            FPDFText_HasUnicodeMapError: load_fn!(lib, "FPDFText_HasUnicodeMapError"),
            FPDFText_GetTextObject: load_fn!(lib, "FPDFText_GetTextObject"),
            FPDFText_GetStrokeColor: load_fn!(lib, "FPDFText_GetStrokeColor"),
            FPDFText_GetFillColor: load_fn!(lib, "FPDFText_GetFillColor"),
            FPDFText_CountRects: load_fn!(lib, "FPDFText_CountRects"),
            FPDFText_GetRect: load_fn!(lib, "FPDFText_GetRect"),
            FPDFText_GetBoundedText: load_fn!(lib, "FPDFText_GetBoundedText"),
            FPDFText_GetText: load_fn!(lib, "FPDFText_GetText"),
            FPDFTextObj_GetTextRenderMode: load_fn!(lib, "FPDFTextObj_GetTextRenderMode"),
            FPDFBitmap_CreateEx: load_fn!(lib, "FPDFBitmap_CreateEx"),
            FPDFBitmap_Destroy: load_fn!(lib, "FPDFBitmap_Destroy"),
            FPDFBitmap_GetWidth: load_fn!(lib, "FPDFBitmap_GetWidth"),
            FPDFBitmap_GetHeight: load_fn!(lib, "FPDFBitmap_GetHeight"),
            FPDFBitmap_GetStride: load_fn!(lib, "FPDFBitmap_GetStride"),
            FPDFBitmap_GetFormat: load_fn!(lib, "FPDFBitmap_GetFormat"),
            FPDFBitmap_GetBuffer: load_fn!(lib, "FPDFBitmap_GetBuffer"),
            FPDFBitmap_FillRect: load_fn!(lib, "FPDFBitmap_FillRect"),
            FPDF_RenderPageBitmap: load_fn!(lib, "FPDF_RenderPageBitmap"),
            FPDFTextObj_GetFont: load_fn!(lib, "FPDFTextObj_GetFont"),
            FPDFFont_GetBaseFontName: load_fn!(lib, "FPDFFont_GetBaseFontName"),
            FPDFFont_GetType: load_fn!(lib, "FPDFFont_GetType"),
            FPDFFont_GetIsEmbedded: load_fn!(lib, "FPDFFont_GetIsEmbedded"),
            FPDFFont_GetAscent: load_fn!(lib, "FPDFFont_GetAscent"),
            FPDFFont_GetDescent: load_fn!(lib, "FPDFFont_GetDescent"),
            FPDFFont_GetGlyphWidth: load_fn!(lib, "FPDFFont_GetGlyphWidth"),
            FPDFFont_GetGlyphWidthFromCharCode: load_fn!(lib, "FPDFFont_GetGlyphWidthFromCharCode"),
            FPDFFont_GetGlyphPathFromCharCode: load_fn!(lib, "FPDFFont_GetGlyphPathFromCharCode"),
            FPDFGlyphPath_CountGlyphSegments: load_fn!(lib, "FPDFGlyphPath_CountGlyphSegments"),
            FPDFGlyphPath_GetGlyphPathSegment: load_fn!(lib, "FPDFGlyphPath_GetGlyphPathSegment"),
            FPDFFont_HasToUnicode: load_fn!(lib, "FPDFFont_HasToUnicode"),
            FPDFFont_GetCharGlyphName: load_fn!(lib, "FPDFFont_GetCharGlyphName"),
            FPDFFont_GetEncoding: load_fn!(lib, "FPDFFont_GetEncoding"),
            FPDFFont_GetCharGlyphIndex: load_fn!(lib, "FPDFFont_GetCharGlyphIndex"),
            FPDFFont_GetFontData: load_fn!(lib, "FPDFFont_GetFontData"),

            FPDFBookmark_GetFirstChild: load_fn!(lib, "FPDFBookmark_GetFirstChild"),
            FPDFBookmark_GetNextSibling: load_fn!(lib, "FPDFBookmark_GetNextSibling"),
            FPDFBookmark_GetTitle: load_fn!(lib, "FPDFBookmark_GetTitle"),
            FPDFBookmark_GetDest: load_fn!(lib, "FPDFBookmark_GetDest"),
            FPDFBookmark_GetAction: load_fn!(lib, "FPDFBookmark_GetAction"),
            FPDFAction_GetDest: load_fn!(lib, "FPDFAction_GetDest"),
            FPDFAction_GetURIPath: load_fn!(lib, "FPDFAction_GetURIPath"),
            FPDFLink_Enumerate: load_fn!(lib, "FPDFLink_Enumerate"),
            FPDFLink_GetAction: load_fn!(lib, "FPDFLink_GetAction"),
            FPDFLink_GetAnnotRect: load_fn!(lib, "FPDFLink_GetAnnotRect"),
            FPDFLink_CountQuadPoints: load_fn!(lib, "FPDFLink_CountQuadPoints"),
            FPDFLink_GetQuadPoints: load_fn!(lib, "FPDFLink_GetQuadPoints"),
            FPDFPage_GetAnnotCount: load_fn!(lib, "FPDFPage_GetAnnotCount"),
            FPDFPage_GetAnnot: load_fn!(lib, "FPDFPage_GetAnnot"),
            FPDFPage_CloseAnnot: load_fn!(lib, "FPDFPage_CloseAnnot"),
            FPDFPage_RemoveAnnot: load_fn_opt!(lib, "FPDFPage_RemoveAnnot"),
            FPDFAnnot_GetSubtype: load_fn!(lib, "FPDFAnnot_GetSubtype"),
            FPDFAnnot_GetStringValue: load_fn!(lib, "FPDFAnnot_GetStringValue"),
            FPDFAnnot_HasKey: load_fn!(lib, "FPDFAnnot_HasKey"),
            FPDFAnnot_GetRect: load_fn!(lib, "FPDFAnnot_GetRect"),
            FPDFAnnot_HasAttachmentPoints: load_fn!(lib, "FPDFAnnot_HasAttachmentPoints"),
            FPDFAnnot_CountAttachmentPoints: load_fn!(lib, "FPDFAnnot_CountAttachmentPoints"),
            FPDFAnnot_GetAttachmentPoints: load_fn!(lib, "FPDFAnnot_GetAttachmentPoints"),
            FPDFAnnot_GetLink: load_fn!(lib, "FPDFAnnot_GetLink"),
            FPDFAnnot_GetLinkedAnnot: load_fn!(lib, "FPDFAnnot_GetLinkedAnnot"),
            FPDFAnnot_GetObjNum: load_fn!(lib, "FPDFAnnot_GetObjNum"),
            FPDFAnnot_GetFlags: load_fn!(lib, "FPDFAnnot_GetFlags"),
            FPDFAnnot_SetFlags: load_fn_opt!(lib, "FPDFAnnot_SetFlags"),
            FPDFAnnot_GetObjectCount: load_fn!(lib, "FPDFAnnot_GetObjectCount"),
            FPDFAnnot_GetObject: load_fn!(lib, "FPDFAnnot_GetObject"),
            FPDFAnnot_GetFormFieldFlags: load_fn!(lib, "FPDFAnnot_GetFormFieldFlags"),
            FPDFAnnot_GetFormFieldName: load_fn!(lib, "FPDFAnnot_GetFormFieldName"),
            FPDFAnnot_GetFormFieldAlternateName: load_fn!(
                lib,
                "FPDFAnnot_GetFormFieldAlternateName"
            ),
            FPDFAnnot_GetFormFieldType: load_fn!(lib, "FPDFAnnot_GetFormFieldType"),
            FPDFAnnot_GetFormFieldValue: load_fn!(lib, "FPDFAnnot_GetFormFieldValue"),
            FPDFAnnot_GetFormFieldExportValue: load_fn!(lib, "FPDFAnnot_GetFormFieldExportValue"),
            FPDFAnnot_GetOptionCount: load_fn!(lib, "FPDFAnnot_GetOptionCount"),
            FPDFAnnot_GetOptionLabel: load_fn!(lib, "FPDFAnnot_GetOptionLabel"),
            FPDFAnnot_IsOptionSelected: load_fn!(lib, "FPDFAnnot_IsOptionSelected"),
            FPDFAnnot_IsChecked: load_fn!(lib, "FPDFAnnot_IsChecked"),
            FPDFAnnot_GetFormControlCount: load_fn!(lib, "FPDFAnnot_GetFormControlCount"),
            FPDFAnnot_GetFormControlIndex: load_fn!(lib, "FPDFAnnot_GetFormControlIndex"),
            FPDFDest_GetDestPageIndex: load_fn!(lib, "FPDFDest_GetDestPageIndex"),
            FPDFDest_GetLocationInPage: load_fn!(lib, "FPDFDest_GetLocationInPage"),

            FPDF_StructTree_GetForPage: load_fn!(lib, "FPDF_StructTree_GetForPage"),
            FPDF_StructTree_Close: load_fn!(lib, "FPDF_StructTree_Close"),
            FPDF_StructTree_CountChildren: load_fn!(lib, "FPDF_StructTree_CountChildren"),
            FPDF_StructTree_GetChildAtIndex: load_fn!(lib, "FPDF_StructTree_GetChildAtIndex"),
            FPDF_StructElement_GetType: load_fn!(lib, "FPDF_StructElement_GetType"),
            FPDF_StructElement_GetAltText: load_fn!(lib, "FPDF_StructElement_GetAltText"),
            FPDF_StructElement_GetActualText: load_fn!(lib, "FPDF_StructElement_GetActualText"),
            FPDF_StructElement_GetID: load_fn!(lib, "FPDF_StructElement_GetID"),
            FPDF_StructElement_GetTitle: load_fn!(lib, "FPDF_StructElement_GetTitle"),
            FPDF_StructElement_CountChildren: load_fn!(lib, "FPDF_StructElement_CountChildren"),
            FPDF_StructElement_GetChildAtIndex: load_fn!(lib, "FPDF_StructElement_GetChildAtIndex"),
            FPDF_StructElement_GetChildMarkedContentID: load_fn!(
                lib,
                "FPDF_StructElement_GetChildMarkedContentID"
            ),
            FPDF_StructElement_GetMarkedContentID: load_fn!(
                lib,
                "FPDF_StructElement_GetMarkedContentID"
            ),
            FPDF_StructElement_GetMarkedContentIdCount: load_fn!(
                lib,
                "FPDF_StructElement_GetMarkedContentIdCount"
            ),
            FPDF_StructElement_GetMarkedContentIdAtIndex: load_fn!(
                lib,
                "FPDF_StructElement_GetMarkedContentIdAtIndex"
            ),
            FPDF_StructElement_GetChildObjNum: load_fn!(lib, "FPDF_StructElement_GetChildObjNum"),
            FPDF_StructElement_GetAttributeCount: load_fn!(
                lib,
                "FPDF_StructElement_GetAttributeCount"
            ),
            FPDF_StructElement_GetAttributeAtIndex: load_fn!(
                lib,
                "FPDF_StructElement_GetAttributeAtIndex"
            ),
            FPDF_StructElement_Attr_GetCount: load_fn!(lib, "FPDF_StructElement_Attr_GetCount"),
            FPDF_StructElement_Attr_GetName: load_fn!(lib, "FPDF_StructElement_Attr_GetName"),
            FPDF_StructElement_Attr_GetValue: load_fn!(lib, "FPDF_StructElement_Attr_GetValue"),
            FPDF_StructElement_Attr_GetType: load_fn!(lib, "FPDF_StructElement_Attr_GetType"),
            FPDF_StructElement_Attr_GetBooleanValue: load_fn!(
                lib,
                "FPDF_StructElement_Attr_GetBooleanValue"
            ),
            FPDF_StructElement_Attr_GetNumberValue: load_fn!(
                lib,
                "FPDF_StructElement_Attr_GetNumberValue"
            ),
            FPDF_StructElement_Attr_GetStringValue: load_fn!(
                lib,
                "FPDF_StructElement_Attr_GetStringValue"
            ),

            _lib: lib,
        })
    }
}

/// Shared library file name for the current platform.
fn dylib_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "libpdfium.dylib"
    }
    #[cfg(target_os = "windows")]
    {
        "pdfium.dll"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "libpdfium.so"
    }
}

/// Get the directory containing the current shared library (the .pyd/.so/.node/.dll
/// that this code is compiled into). This lets us find sibling files like pdfium.dll
/// that are bundled next to the native extension in Python wheels, Node packages, etc.
fn self_dir() -> Option<PathBuf> {
    // Use a static function in this module as the probe address.
    let addr = self_dir as *const ();

    #[cfg(target_os = "windows")]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleExW(
                dwFlags: u32,
                lpModuleName: *const u8,
                phModule: *mut *mut std::ffi::c_void,
            ) -> i32;
            fn GetModuleFileNameW(
                hModule: *mut std::ffi::c_void,
                lpFilename: *mut u16,
                nSize: u32,
            ) -> u32;
        }

        const FROM_ADDRESS: u32 = 0x00000004;
        const UNCHANGED_REFCOUNT: u32 = 0x00000002;

        unsafe {
            let mut module = std::ptr::null_mut();
            if GetModuleHandleExW(
                FROM_ADDRESS | UNCHANGED_REFCOUNT,
                addr as *const u8,
                &mut module,
            ) == 0
            {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
            if len == 0 || len >= buf.len() as u32 {
                return None;
            }
            let path = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
            path.parent().map(|p| p.to_path_buf())
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        #[repr(C)]
        struct DlInfo {
            dli_fname: *const std::os::raw::c_char,
            dli_fbase: *mut std::ffi::c_void,
            dli_sname: *const std::os::raw::c_char,
            dli_saddr: *mut std::ffi::c_void,
        }

        unsafe extern "C" {
            fn dladdr(addr: *const std::ffi::c_void, info: *mut DlInfo) -> i32;
        }

        unsafe {
            let mut info: DlInfo = std::mem::zeroed();
            if dladdr(addr as *const std::ffi::c_void, &mut info) != 0 && !info.dli_fname.is_null()
            {
                let cstr = std::ffi::CStr::from_ptr(info.dli_fname);
                let path = PathBuf::from(cstr.to_string_lossy().as_ref());
                return path.parent().map(|p| p.to_path_buf());
            }
            None
        }
    }
}

/// Search paths for the pdfium shared library, in priority order.
fn search_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let name = dylib_name();

    // 1. Runtime env var override (directory containing the shared library)
    if let Ok(dir) = std::env::var("PDFIUM_LIB_PATH") {
        paths.push(PathBuf::from(&dir).join(name));
    }

    // 2. Compile-time baked path from build.rs
    if !PDFIUM_LIB_DIR.is_empty() {
        let lib_dir = PathBuf::from(PDFIUM_LIB_DIR);
        paths.push(lib_dir.join(name));

        // On Windows, pdfium-binaries puts the DLL in bin/, not lib/
        #[cfg(target_os = "windows")]
        if let Some(parent) = lib_dir.parent() {
            paths.push(parent.join("bin").join(name));
        }
    }

    // 3. Next to the native extension (Python .pyd/.so, Node .node, etc.)
    //    Uses dladdr (Unix) / GetModuleHandleExW (Windows) to find our own module path.
    if let Some(dir) = self_dir() {
        paths.push(dir.join(name));
    }

    // 4. Next to the current executable
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        paths.push(exe_dir.join(name));
    }

    // 5. Bare library name (system search paths / LD_LIBRARY_PATH / DYLD_LIBRARY_PATH / PATH)
    paths.push(PathBuf::from(name));

    paths
}

/// Load the pdfium shared library from a specific path.
pub fn load(lib_path: &Path) -> Result<(), String> {
    if BINDINGS.get().is_some() {
        return Ok(());
    }
    let lib = unsafe { Library::new(lib_path) }
        .map_err(|e| format!("failed to load pdfium from {}: {e}", lib_path.display()))?;
    let bindings =
        PdfiumBindings::load(lib).map_err(|e| format!("failed to resolve pdfium symbols: {e}"))?;
    let _ = BINDINGS.set(bindings);
    Ok(())
}

/// Load the pdfium shared library from default search paths.
///
/// Search order:
/// 1. `PDFIUM_LIB_PATH` env var (directory containing the shared library)
/// 2. Compile-time cached download path
/// 3. System library search paths
pub fn load_default() -> Result<(), String> {
    if BINDINGS.get().is_some() {
        return Ok(());
    }

    let paths = search_paths();
    let mut last_err = String::from("no search paths configured");

    for path in &paths {
        match unsafe { Library::new(path) } {
            Ok(lib) => match PdfiumBindings::load(lib) {
                Ok(bindings) => {
                    let _ = BINDINGS.set(bindings);
                    return Ok(());
                }
                Err(e) => {
                    last_err = format!(
                        "failed to resolve pdfium symbols from {}: {e}",
                        path.display()
                    );
                }
            },
            Err(e) => {
                last_err = format!("{}: {e}", path.display());
            }
        }
    }

    Err(format!(
        "could not find pdfium shared library. Last error: {last_err}. \
         Set PDFIUM_LIB_PATH to the directory containing {}",
        dylib_name()
    ))
}

/// Get a reference to the loaded pdfium bindings.
///
/// # Panics
/// Panics if `load()` or `load_default()` has not been called successfully.
pub fn pdfium() -> &'static PdfiumBindings {
    BINDINGS
        .get()
        .expect("pdfium not loaded — call pdfium_sys::dynamic::load_default() first")
}
