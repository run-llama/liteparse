use crate::error::PdfiumError;
use crate::ffi;
use crate::library::Library;
use crate::page::Page;

/// An open PDF document.
///
/// The `'lib` lifetime ties this `Document` to the [`Library`] that opened
/// it, statically guaranteeing that no PDFium calls happen after the
/// process-wide PDFium lock has been released.
pub struct Document<'lib> {
    pub(crate) handle: pdfium_sys::FPDF_DOCUMENT,
    /// Per-page `/UserUnit` multipliers (see [`crate::user_unit`]); empty
    /// when no page declares one, which is the overwhelmingly common case.
    /// PDFium ignores `/UserUnit`, so pages carry this multiplier and apply
    /// it to all viewport-space geometry and rendering.
    pub(crate) page_user_units: Vec<f32>,
    /// `FPDF_GetFormType` when the document was loaded. Flattening any page's
    /// widgets drops the catalog's `/AcroForm`, after which `form_type()` reads 0
    /// for every page, including ones still carrying widgets.
    pub(crate) form_type_at_load: i32,
    pub(crate) _lib: std::marker::PhantomData<&'lib Library>,
}

/// PDFium's form-fill environment for an open document. The callback table
/// must remain alive until the handle is closed, even though LiteParse leaves
/// every callback null and uses the environment for read-only field access.
pub struct FormEnvironment<'doc, 'lib: 'doc> {
    pub(crate) handle: pdfium_sys::FPDF_FORMHANDLE,
    _callbacks: Box<pdfium_sys::FPDF_FORMFILLINFO>,
    _doc: std::marker::PhantomData<&'doc Document<'lib>>,
}

/// One entry in the document's outline (bookmarks tree).
#[derive(Debug, Clone)]
pub struct OutlineEntry {
    /// Hierarchy depth, 1-based (top-level entries are level 1).
    pub level: u8,
    /// Bookmark title.
    pub title: String,
    /// Zero-based page index of the destination, or `None` if the destination
    /// isn't a page in this document (external link, missing dest, etc).
    pub page_index: Option<i32>,
    /// Y coordinate of the destination on the page in PDF user space (origin
    /// bottom-left), or `None` if the destination doesn't specify one. To
    /// compare against viewport-space line bboxes (origin top-left) use
    /// `page_height - y`.
    pub y: Option<f32>,
}

/// One raw packet from an XFA form document's `/XFA` array.
#[derive(Debug, Clone)]
pub struct XfaPacket {
    /// Zero-based index in the XFA array.
    pub index: i32,
    /// Packet name (e.g. `template`, `datasets`), when present.
    pub name: Option<String>,
    /// Raw packet bytes (usually XML), when readable.
    pub content: Option<Vec<u8>>,
}

/// Signature summary used for document provenance metadata.
#[derive(Debug, Clone, Copy, Default)]
pub struct SignatureSummary {
    /// `None` when the loaded pdfium build has no signature API, which is not
    /// the same as a document with zero signatures.
    pub count: Option<u32>,
    /// `None` when signatures exist but PDFium did not expose any byte range.
    pub byte_range_reaches_eof: Option<bool>,
}

/// The `fpdf_signature` entry points, resolved together. `None` when the
/// loaded pdfium build does not export them.
struct SignatureApi {
    count: unsafe extern "C" fn(pdfium_sys::FPDF_DOCUMENT) -> std::os::raw::c_int,
    object: unsafe extern "C" fn(
        pdfium_sys::FPDF_DOCUMENT,
        std::os::raw::c_int,
    ) -> pdfium_sys::FPDF_SIGNATURE,
    byte_range: unsafe extern "C" fn(
        pdfium_sys::FPDF_SIGNATURE,
        *mut std::os::raw::c_int,
        std::os::raw::c_ulong,
    ) -> std::os::raw::c_ulong,
}

impl SignatureApi {
    #[cfg(not(target_arch = "wasm32"))]
    fn load() -> Option<Self> {
        let bindings = pdfium_sys::dynamic::pdfium();
        Some(Self {
            count: bindings.FPDF_GetSignatureCount?,
            object: bindings.FPDF_GetSignatureObject?,
            byte_range: bindings.FPDFSignatureObj_GetByteRange?,
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn load() -> Option<Self> {
        Some(Self {
            count: pdfium_sys::FPDF_GetSignatureCount,
            object: pdfium_sys::FPDF_GetSignatureObject,
            byte_range: pdfium_sys::FPDFSignatureObj_GetByteRange,
        })
    }
}

/// The page-editing entry points [`Document::widget_appearance_copy`] needs,
/// resolved together so a build missing any of them degrades to "no widget
/// text" rather than failing the whole pdfium load.
struct PageEditApi {
    create: unsafe extern "C" fn() -> pdfium_sys::FPDF_DOCUMENT,
    import: unsafe extern "C" fn(
        pdfium_sys::FPDF_DOCUMENT,
        pdfium_sys::FPDF_DOCUMENT,
        *const std::os::raw::c_int,
        std::os::raw::c_ulong,
        std::os::raw::c_int,
    ) -> pdfium_sys::FPDF_BOOL,
    remove_object: unsafe extern "C" fn(
        pdfium_sys::FPDF_PAGE,
        pdfium_sys::FPDF_PAGEOBJECT,
    ) -> pdfium_sys::FPDF_BOOL,
    destroy_object: unsafe extern "C" fn(pdfium_sys::FPDF_PAGEOBJECT),
    generate_content: unsafe extern "C" fn(pdfium_sys::FPDF_PAGE) -> pdfium_sys::FPDF_BOOL,
    flatten:
        unsafe extern "C" fn(pdfium_sys::FPDF_PAGE, std::os::raw::c_int) -> std::os::raw::c_int,
    set_flags: unsafe extern "C" fn(
        pdfium_sys::FPDF_ANNOTATION,
        std::os::raw::c_int,
    ) -> pdfium_sys::FPDF_BOOL,
}

impl PageEditApi {
    #[cfg(not(target_arch = "wasm32"))]
    fn load() -> Option<Self> {
        let bindings = pdfium_sys::dynamic::pdfium();
        Some(Self {
            create: bindings.FPDF_CreateNewDocument?,
            import: bindings.FPDF_ImportPagesByIndex?,
            remove_object: bindings.FPDFPage_RemoveObject?,
            destroy_object: bindings.FPDFPageObj_Destroy?,
            generate_content: bindings.FPDFPage_GenerateContent?,
            flatten: bindings.FPDFPage_Flatten?,
            set_flags: bindings.FPDFAnnot_SetFlags?,
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn load() -> Option<Self> {
        Some(Self {
            create: pdfium_sys::FPDF_CreateNewDocument,
            import: pdfium_sys::FPDF_ImportPagesByIndex,
            remove_object: pdfium_sys::FPDFPage_RemoveObject,
            destroy_object: pdfium_sys::FPDFPageObj_Destroy,
            generate_content: pdfium_sys::FPDFPage_GenerateContent,
            flatten: pdfium_sys::FPDFPage_Flatten,
            set_flags: pdfium_sys::FPDFAnnot_SetFlags,
        })
    }
}

/// How [`Document::save_to_bytes`] writes the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    /// Rewrite the whole file.
    Full,
    /// Append the changes to the original bytes as an incremental update,
    /// which keeps existing signatures' byte ranges intact.
    Incremental,
    /// Rewrite the whole file without its encryption.
    RemoveSecurity,
}

impl SaveMode {
    fn flags(self) -> pdfium_sys::FPDF_DWORD {
        pdfium_sys::FPDF_DWORD::from(match self {
            SaveMode::Full => pdfium_sys::FPDF_NO_INCREMENTAL,
            SaveMode::Incremental => pdfium_sys::FPDF_INCREMENTAL,
            SaveMode::RemoveSecurity => pdfium_sys::FPDF_REMOVE_SECURITY,
        })
    }
}

/// The header versions PDFium writes: 10 (PDF 1.0) to 17 (PDF 1.7).
/// `CPDF_Creator::SetFileVersion` ignores any other value and keeps the
/// document's own version.
pub const WRITABLE_VERSIONS: std::ops::RangeInclusive<i32> = 10..=17;

/// The `fpdf_save.h` entry points, resolved together so a build without them
/// reports [`PdfiumError::OperationFailed`] from a save instead of failing the
/// whole pdfium load.
struct SaveApi {
    save_as_copy: unsafe extern "C" fn(
        pdfium_sys::FPDF_DOCUMENT,
        *mut pdfium_sys::FPDF_FILEWRITE,
        pdfium_sys::FPDF_DWORD,
    ) -> pdfium_sys::FPDF_BOOL,
    save_with_version: unsafe extern "C" fn(
        pdfium_sys::FPDF_DOCUMENT,
        *mut pdfium_sys::FPDF_FILEWRITE,
        pdfium_sys::FPDF_DWORD,
        std::os::raw::c_int,
    ) -> pdfium_sys::FPDF_BOOL,
}

impl SaveApi {
    #[cfg(not(target_arch = "wasm32"))]
    fn load() -> Option<Self> {
        let bindings = pdfium_sys::dynamic::pdfium();
        Some(Self {
            save_as_copy: bindings.FPDF_SaveAsCopy?,
            save_with_version: bindings.FPDF_SaveWithVersion?,
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn load() -> Option<Self> {
        Some(Self {
            save_as_copy: pdfium_sys::FPDF_SaveAsCopy,
            save_with_version: pdfium_sys::FPDF_SaveWithVersion,
        })
    }
}

/// An `FPDF_FILEWRITE` that appends every block PDFium writes to a buffer.
/// `#[repr(C)]` with the PDFium struct first, so the pointer PDFium passes
/// back to `WriteBlock` is also a pointer to the whole sink.
#[repr(C)]
struct ByteSink {
    file_write: pdfium_sys::FPDF_FILEWRITE,
    bytes: Vec<u8>,
}

unsafe extern "C" fn write_block(
    this: *mut pdfium_sys::FPDF_FILEWRITE,
    data: *const std::ffi::c_void,
    size: std::os::raw::c_ulong,
) -> std::os::raw::c_int {
    let append = || -> Option<()> {
        let size = usize::try_from(size).ok()?;
        if this.is_null() || (data.is_null() && size > 0) {
            return None;
        }
        // SAFETY: `this` is the `file_write` field of the `ByteSink` that
        // `save_to_bytes` passed to PDFium, which is its first field under
        // `#[repr(C)]`, and the sink outlives the save call.
        let sink = unsafe { &mut *this.cast::<ByteSink>() };
        if size > 0 {
            // SAFETY: PDFium passes `size` readable bytes at `data`.
            let block = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
            sink.bytes.try_reserve(size).ok()?;
            sink.bytes.extend_from_slice(block);
        }
        Some(())
    };
    // An unwinding panic must not cross into PDFium's C++ frames.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(append)) {
        Ok(Some(())) => 1,
        _ => 0,
    }
}

impl<'lib> Document<'lib> {
    /// Writes the document, with any changes made through PDFium, to a new
    /// buffer. `version` sets the version in the file header, one of
    /// [`WRITABLE_VERSIONS`] (`14` for PDF 1.4); `None` keeps the document's
    /// own.
    ///
    /// Changes to a page's objects reach the file only after
    /// `FPDFPage_GenerateContent` has run on that page.
    ///
    /// Returns [`PdfiumError::OperationFailed`] when `version` is outside
    /// [`WRITABLE_VERSIONS`] (PDFium would silently keep the document's own),
    /// when PDFium reports a failed save, when a write could not be
    /// buffered, or when the loaded pdfium build does not export the
    /// `fpdf_save.h` functions.
    pub fn save_to_bytes(
        &self,
        mode: SaveMode,
        version: Option<i32>,
    ) -> Result<Vec<u8>, PdfiumError> {
        if version.is_some_and(|v| !WRITABLE_VERSIONS.contains(&v)) {
            return Err(PdfiumError::OperationFailed);
        }
        let api = SaveApi::load().ok_or(PdfiumError::OperationFailed)?;
        let mut sink = ByteSink {
            file_write: pdfium_sys::FPDF_FILEWRITE {
                version: 1,
                WriteBlock: Some(write_block),
            },
            bytes: Vec::new(),
        };
        let file_write = std::ptr::addr_of_mut!(sink.file_write);
        // SAFETY: the document is open and the `Library` lock is held for
        // `'lib`; `file_write` points into `sink`, which lives until after
        // the call returns, and `write_block` only appends to that sink.
        let saved = unsafe {
            match version {
                Some(v) => (api.save_with_version)(self.handle, file_write, mode.flags(), v),
                None => (api.save_as_copy)(self.handle, file_write, mode.flags()),
            }
        };
        if saved == 0 {
            return Err(PdfiumError::OperationFailed);
        }
        Ok(sink.bytes)
    }

    pub fn page_count(&self) -> i32 {
        unsafe { ffi!(FPDF_GetPageCount(self.handle)) }
    }

    pub fn form_type(&self) -> i32 {
        unsafe { ffi!(FPDF_GetFormType(self.handle)) }
    }

    /// [`Self::form_type`] as it was when the document was loaded, before any
    /// [`Self::flatten_form_widgets`] removed the catalog's `/AcroForm`. Use this
    /// to decide whether pages may carry form widgets: after one page is flattened,
    /// `form_type()` reads 0 while every other page still has its widgets.
    pub fn form_type_at_load(&self) -> i32 {
        self.form_type_at_load
    }

    /// Whether the catalog declares the document tagged (`/MarkInfo /Marked true`).
    /// A structure tree can be present without this flag — residual or stale
    /// tagging — so callers that treat the tree as authoritative gate on it.
    pub fn is_tagged(&self) -> bool {
        (unsafe { ffi!(FPDFCatalog_IsTagged(self.handle)) }) != 0
    }

    /// Initialize read-only AcroForm access. Returns `None` for documents with
    /// no form catalog or when PDFium rejects the form-fill environment.
    pub fn form_environment(&self) -> Option<FormEnvironment<'_, 'lib>> {
        if self.form_type() == 0 {
            return None;
        }
        let mut callbacks = Box::new(pdfium_sys::FPDF_FORMFILLINFO::default());
        callbacks.version = 1;
        let handle = unsafe {
            ffi!(FPDFDOC_InitFormFillEnvironment(
                self.handle,
                &mut *callbacks
            ))
        };
        (!handle.is_null()).then_some(FormEnvironment {
            handle,
            _callbacks: callbacks,
            _doc: std::marker::PhantomData,
        })
    }

    pub fn page(&self, index: i32) -> Result<Page<'_, 'lib>, PdfiumError> {
        let handle = unsafe { ffi!(FPDF_LoadPage(self.handle, index)) };
        if handle.is_null() {
            return Err(PdfiumError::PageNotFound);
        }
        // Prefer the fork's dict-reading API; the byte-scan table (see
        // `crate::user_unit`) is the fallback for binaries that predate it.
        let user_unit = Self::user_unit_from_api(handle).unwrap_or_else(|| {
            self.page_user_units
                .get(index as usize)
                .copied()
                .unwrap_or(1.0)
        });
        Ok(Page {
            handle,
            doc_handle: self.handle,
            user_unit,
            _doc: std::marker::PhantomData,
        })
    }

    /// Read `/UserUnit` through the fork's `FPDFPage_GetUserUnit` export.
    /// `None` when the loaded pdfium binary does not provide it.
    #[cfg(not(target_arch = "wasm32"))]
    fn user_unit_from_api(page: pdfium_sys::FPDF_PAGE) -> Option<f32> {
        let get_user_unit = pdfium_sys::dynamic::pdfium().FPDFPage_GetUserUnit?;
        let user_unit = unsafe { get_user_unit(page) };
        // The API already clamps to >= 1.0; guard anyway so a misbehaving
        // binary can't zero out all geometry.
        Some(if user_unit.is_finite() && user_unit >= 1.0 {
            user_unit
        } else {
            1.0
        })
    }

    /// On wasm the export is statically linked (the pinned pdfium-binaries
    /// release ships it), so unlike the dynamic path this can never be
    /// absent at runtime — bumping the pin below a release that carries
    /// `FPDFPage_GetUserUnit` would be a link error, not a silent fallback.
    #[cfg(target_arch = "wasm32")]
    fn user_unit_from_api(page: pdfium_sys::FPDF_PAGE) -> Option<f32> {
        let user_unit = unsafe { pdfium_sys::FPDFPage_GetUserUnit(page) };
        Some(if user_unit.is_finite() && user_unit >= 1.0 {
            user_unit
        } else {
            1.0
        })
    }

    /// A private one-page document whose page 0 is page `index` reduced to its
    /// visible form-widget appearances, flattened into page content so pdfium's
    /// text API reports the glyphs they paint.
    ///
    /// The page is imported into a fresh document, every annotation that is not a
    /// visible widget is hidden, the original content objects are removed, and the
    /// page is flattened. Extracting the appearances on a copy — rather than
    /// flattening them over the ordinary text — keeps pdfium from suppressing
    /// either run when their origins coincide; this document's own pages are never
    /// touched. `None` when the loaded pdfium build lacks the editing API or any
    /// step fails; the caller keeps the page text it already has. Load page 0 of
    /// the result fresh: a page handle open across a flatten keeps its old text.
    pub fn widget_appearance_copy(&self, index: i32) -> Option<Document<'lib>> {
        let api = PageEditApi::load()?;
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return None;
        }
        let copy = Document {
            handle,
            form_type_at_load: 0,
            page_user_units: self
                .page_user_units
                .get(index as usize)
                .map(|unit| vec![*unit])
                .unwrap_or_default(),
            _lib: std::marker::PhantomData,
        };
        if unsafe { (api.import)(copy.handle, self.handle, &index, 1, 0) } == 0 {
            return None;
        }
        let page = copy.page(0).ok()?;
        let annot_count = unsafe { ffi!(FPDFPage_GetAnnotCount(page.handle)) };
        for annot_index in 0..annot_count {
            let annot = unsafe { ffi!(FPDFPage_GetAnnot(page.handle, annot_index)) };
            if annot.is_null() {
                return None;
            }
            let flags = unsafe { ffi!(FPDFAnnot_GetFlags(annot)) };
            let suppressed = (pdfium_sys::FPDF_ANNOT_FLAG_INVISIBLE
                | pdfium_sys::FPDF_ANNOT_FLAG_HIDDEN
                | pdfium_sys::FPDF_ANNOT_FLAG_NOVIEW) as i32;
            let visible_widget = unsafe { ffi!(FPDFAnnot_GetSubtype(annot)) }
                == pdfium_sys::FPDF_ANNOT_WIDGET as i32
                && flags & suppressed == 0;
            let ok = visible_widget
                || unsafe {
                    (api.set_flags)(annot, flags | pdfium_sys::FPDF_ANNOT_FLAG_HIDDEN as i32)
                } != 0;
            unsafe { ffi!(FPDFPage_CloseAnnot(annot)) };
            if !ok {
                return None;
            }
        }
        for object_index in (0..unsafe { ffi!(FPDFPage_CountObjects(page.handle)) }).rev() {
            let object = unsafe { ffi!(FPDFPage_GetObject(page.handle, object_index)) };
            if object.is_null() || unsafe { (api.remove_object)(page.handle, object) } == 0 {
                return None;
            }
            unsafe { (api.destroy_object)(object) };
        }
        if unsafe { (api.generate_content)(page.handle) } == 0
            || unsafe { (api.flatten)(page.handle, pdfium_sys::FLAT_NORMALDISPLAY as i32) }
                != pdfium_sys::FLATTEN_SUCCESS as i32
        {
            return None;
        }
        drop(page);
        Some(copy)
    }

    /// Flatten the visible form-widget appearances on `index` into the page
    /// content stream and hand back a freshly loaded page reflecting them.
    ///
    /// Flattening mutates this document in place and invalidates the page
    /// handle it ran on, so the load/flatten/reload sequence lives here rather
    /// than at call sites where a stale handle would be easy to keep using.
    /// Returns `Ok(None)` when nothing was flattened — the caller should keep
    /// using its existing page.
    pub fn flatten_form_widgets(&self, index: i32) -> Result<Option<Page<'_, 'lib>>, PdfiumError> {
        {
            let page = self.page(index)?;
            if !page.flatten_form_widgets_for_display() {
                return Ok(None);
            }
        }
        self.page(index).map(Some)
    }

    /// Value of `tag` in the document's Info dictionary (`Creator`,
    /// `Producer`, `CreationDate`, ...). `None` when the document has no Info
    /// dictionary; `Some("")` when it has one but the key is missing or
    /// empty — pdfium reports both the same way.
    pub fn meta_text(&self, tag: &str) -> Option<String> {
        let tag_c = std::ffi::CString::new(tag).ok()?;
        let needed = unsafe {
            ffi!(FPDF_GetMetaText(
                self.handle,
                tag_c.as_ptr(),
                std::ptr::null_mut(),
                0
            ))
        } as usize;
        if needed < 2 {
            return None;
        }
        // `needed` is byte length of the UTF-16 value including a trailing NUL.
        let mut buf: Vec<u16> = vec![0; needed / 2];
        let written = unsafe {
            ffi!(FPDF_GetMetaText(
                self.handle,
                tag_c.as_ptr(),
                buf.as_mut_ptr() as *mut std::os::raw::c_void,
                needed as std::os::raw::c_ulong,
            ))
        } as usize;
        if written < 2 {
            return None;
        }
        let chars = written / 2;
        let end = if buf.get(chars - 1) == Some(&0) {
            chars - 1
        } else {
            chars
        };
        // `end == 0` is an Info dictionary that exists but has no (or an
        // empty) value for `tag`; pdfium cannot tell those two apart. `None`
        // is reserved for a document with no Info dictionary at all, which
        // callers reporting provenance need to distinguish from `""`.
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    /// The document's `/PageLabels` entry for a zero-based page index, when
    /// the document defines one.
    ///
    /// This is the label a reader displays for the page — `"iv"`, `"A-1"`,
    /// `"12"` — which is not always the page's position in the document.
    /// `None` when the document has no `/PageLabels` tree, or none covering
    /// this page; callers should fall back to the one-based page number.
    pub fn page_label(&self, page_index: i32) -> Option<String> {
        if page_index < 0 {
            return None;
        }
        let needed = unsafe {
            ffi!(FPDF_GetPageLabel(
                self.handle,
                page_index,
                std::ptr::null_mut(),
                0
            ))
        } as usize;
        // `needed` is the byte length of the UTF-16 label including its
        // trailing NUL, so anything under 4 bytes is an empty or absent label.
        if needed < 4 {
            return None;
        }
        let mut buf: Vec<u16> = vec![0; needed / 2];
        let written = unsafe {
            ffi!(FPDF_GetPageLabel(
                self.handle,
                page_index,
                buf.as_mut_ptr() as *mut std::os::raw::c_void,
                needed as std::os::raw::c_ulong,
            ))
        } as usize;
        if written < 4 {
            return None;
        }
        let chars = written / 2;
        let end = if buf.get(chars - 1) == Some(&0) {
            chars - 1
        } else {
            chars
        };
        let label = String::from_utf16_lossy(&buf[..end]);
        (!label.is_empty()).then_some(label)
    }

    /// Encoded PDF version (`14` means PDF 1.4), when present.
    pub fn file_version(&self) -> Option<i32> {
        let mut version = 0;
        let ok = unsafe { ffi!(FPDF_GetFileVersion(self.handle, &mut version)) };
        (ok != 0).then_some(version)
    }

    /// PDF security-handler revision, or `-1` for an unencrypted document.
    pub fn security_handler_revision(&self) -> i32 {
        unsafe { ffi!(FPDF_GetSecurityHandlerRevision(self.handle)) }
    }

    /// Document permission flags reported by PDFium.
    pub fn permissions(&self) -> u64 {
        unsafe { ffi!(FPDF_GetDocPermissions(self.handle)) as u64 }
    }

    /// Count signatures and determine whether every readable final byte-range
    /// segment reaches the current end of the file. Needs `file_size` to answer
    /// the byte-range question at all — without it the verdict stays `None`
    /// rather than defaulting to "reaches EOF".
    pub fn signature_summary(&self, file_size: Option<u64>) -> SignatureSummary {
        const MAX_BYTE_RANGE_VALUES: usize = 8;
        let Some(api) = SignatureApi::load() else {
            return SignatureSummary::default();
        };
        let count = unsafe { (api.count)(self.handle) }.max(0) as u32;
        let Some(file_size) = file_size.filter(|_| count > 0) else {
            return SignatureSummary {
                count: Some(count),
                byte_range_reaches_eof: None,
            };
        };

        let mut known = false;
        let mut reaches_eof = true;
        for index in 0..count {
            let signature = unsafe { (api.object)(self.handle, index as i32) };
            if signature.is_null() {
                continue;
            }
            let mut ranges = [0i32; MAX_BYTE_RANGE_VALUES];
            let len = unsafe {
                (api.byte_range)(
                    signature,
                    ranges.as_mut_ptr(),
                    ranges.len() as std::os::raw::c_ulong,
                )
            } as usize;
            if !(2..=MAX_BYTE_RANGE_VALUES).contains(&len) {
                continue;
            }
            known = true;
            let start = i64::from(ranges[len - 2]);
            let length = i64::from(ranges[len - 1]);
            if start < 0
                || length < 0
                || u64::try_from(start + length)
                    .ok()
                    .is_some_and(|range_end| range_end < file_size)
            {
                reaches_eof = false;
            }
        }
        SignatureSummary {
            count: Some(count),
            byte_range_reaches_eof: known.then_some(reaches_eof),
        }
    }

    /// Number of packets in the document's `/XFA` array (0 for non-XFA docs).
    pub fn xfa_packet_count(&self) -> i32 {
        unsafe { ffi!(FPDF_GetXFAPacketCount(self.handle)) }
    }

    /// Read every packet from the document's `/XFA` array. Empty for
    /// non-XFA documents. Individual name/content read failures surface as
    /// `None` fields rather than dropping the packet.
    pub fn xfa_packets(&self) -> Vec<XfaPacket> {
        let count = self.xfa_packet_count();
        if count <= 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            let name_len = unsafe {
                ffi!(FPDF_GetXFAPacketName(
                    self.handle,
                    index,
                    std::ptr::null_mut(),
                    0
                ))
            } as usize;
            let name = (name_len > 0)
                .then(|| {
                    let mut buf = vec![0u8; name_len];
                    let written = unsafe {
                        ffi!(FPDF_GetXFAPacketName(
                            self.handle,
                            index,
                            buf.as_mut_ptr() as *mut std::os::raw::c_void,
                            name_len as std::os::raw::c_ulong,
                        ))
                    } as usize;
                    if written == 0 {
                        return None;
                    }
                    buf.truncate(written.min(name_len));
                    while buf.last() == Some(&0) {
                        buf.pop();
                    }
                    Some(String::from_utf8_lossy(&buf).into_owned())
                })
                .flatten();

            let mut content_len: std::os::raw::c_ulong = 0;
            let sized = unsafe {
                ffi!(FPDF_GetXFAPacketContent(
                    self.handle,
                    index,
                    std::ptr::null_mut(),
                    0,
                    &mut content_len,
                ))
            };
            let content = (sized != 0 && content_len > 0)
                .then(|| {
                    let mut buf = vec![0u8; content_len as usize];
                    let mut written: std::os::raw::c_ulong = 0;
                    let ok = unsafe {
                        ffi!(FPDF_GetXFAPacketContent(
                            self.handle,
                            index,
                            buf.as_mut_ptr() as *mut std::os::raw::c_void,
                            content_len,
                            &mut written,
                        ))
                    };
                    if ok == 0 {
                        return None;
                    }
                    buf.truncate((written as usize).min(buf.len()));
                    Some(buf)
                })
                .flatten();

            out.push(XfaPacket {
                index,
                name,
                content,
            });
        }
        out
    }

    /// Walk the document outline (bookmarks). Returns entries in pre-order
    /// (depth-first), so parents precede their children. Empty when the
    /// document has no outline.
    pub fn outline(&self) -> Vec<OutlineEntry> {
        let mut out = Vec::new();
        let root = unsafe {
            ffi!(FPDFBookmark_GetFirstChild(
                self.handle,
                std::ptr::null_mut()
            ))
        };
        if !root.is_null() {
            self.walk_bookmark(root, 1, &mut out);
        }
        out
    }

    fn walk_bookmark(
        &self,
        bookmark: pdfium_sys::FPDF_BOOKMARK,
        level: u8,
        out: &mut Vec<OutlineEntry>,
    ) {
        let mut cur = bookmark;
        while !cur.is_null() {
            let title = read_bookmark_title(cur);
            let (page_index, y) = resolve_dest(self.handle, cur);
            out.push(OutlineEntry {
                level,
                title,
                page_index,
                y,
            });

            let child = unsafe { ffi!(FPDFBookmark_GetFirstChild(self.handle, cur)) };
            if !child.is_null() {
                self.walk_bookmark(child, level.saturating_add(1), out);
            }

            cur = unsafe { ffi!(FPDFBookmark_GetNextSibling(self.handle, cur)) };
        }
    }
}

impl FormEnvironment<'_, '_> {
    /// Execute document-level JavaScript and open actions. Some AcroForms
    /// only compute field values/appearances in these actions, so run this
    /// once after init when the environment is used for rendering. Mirrors
    /// the LlamaParse extract binary's document setup.
    pub fn run_document_actions(&self) {
        unsafe { ffi!(FORM_DoDocumentJSAction(self.handle)) };
        unsafe { ffi!(FORM_DoDocumentOpenAction(self.handle)) };
    }
}

impl Drop for FormEnvironment<'_, '_> {
    fn drop(&mut self) {
        unsafe { ffi!(FPDFDOC_ExitFormFillEnvironment(self.handle)) };
    }
}

fn read_bookmark_title(bookmark: pdfium_sys::FPDF_BOOKMARK) -> String {
    let needed = unsafe { ffi!(FPDFBookmark_GetTitle(bookmark, std::ptr::null_mut(), 0)) } as usize;
    if needed < 2 {
        return String::new();
    }
    // `needed` is byte length including a trailing UTF-16 NUL terminator.
    let mut buf: Vec<u16> = vec![0; needed / 2];
    let written = unsafe {
        ffi!(FPDFBookmark_GetTitle(
            bookmark,
            buf.as_mut_ptr() as *mut std::os::raw::c_void,
            needed as std::os::raw::c_ulong,
        ))
    } as usize;
    if written < 2 {
        return String::new();
    }
    let chars = written / 2;
    let end = if buf.get(chars - 1) == Some(&0) {
        chars - 1
    } else {
        chars
    };
    String::from_utf16_lossy(&buf[..end])
}

fn resolve_dest(
    doc: pdfium_sys::FPDF_DOCUMENT,
    bookmark: pdfium_sys::FPDF_BOOKMARK,
) -> (Option<i32>, Option<f32>) {
    let mut dest = unsafe { ffi!(FPDFBookmark_GetDest(doc, bookmark)) };
    if dest.is_null() {
        let action = unsafe { ffi!(FPDFBookmark_GetAction(bookmark)) };
        if !action.is_null() {
            dest = unsafe { ffi!(FPDFAction_GetDest(doc, action)) };
        }
    }
    if dest.is_null() {
        return (None, None);
    }
    let page_index = unsafe { ffi!(FPDFDest_GetDestPageIndex(doc, dest)) };
    let page_index = if page_index >= 0 {
        Some(page_index)
    } else {
        None
    };

    let mut has_x: pdfium_sys::FPDF_BOOL = 0;
    let mut has_y: pdfium_sys::FPDF_BOOL = 0;
    let mut has_z: pdfium_sys::FPDF_BOOL = 0;
    let mut x: f32 = 0.0;
    let mut y: f32 = 0.0;
    let mut z: f32 = 0.0;
    let ok = unsafe {
        ffi!(FPDFDest_GetLocationInPage(
            dest, &mut has_x, &mut has_y, &mut has_z, &mut x, &mut y, &mut z
        ))
    };
    let y_out = if ok != 0 && has_y != 0 { Some(y) } else { None };
    (page_index, y_out)
}

impl Drop for Document<'_> {
    fn drop(&mut self) {
        unsafe { ffi!(FPDF_CloseDocument(self.handle)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Library;

    /// A one-page 200x100 file with a small content stream.
    fn one_page_pdf() -> Vec<u8> {
        crate::test_pdf::pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_vec(),
            crate::test_pdf::stream("", b"0 0 1 rg 10 10 50 30 re f"),
        ])
    }

    /// Opens `bytes`, rotates its first page a quarter turn, and saves it.
    fn rotate_and_save(bytes: &[u8], mode: SaveMode, version: Option<i32>) -> Vec<u8> {
        let library = Library::init();
        let document = library.load_document_from_bytes(bytes, None).unwrap();
        document.page(0).unwrap().set_rotation(1);
        document.save_to_bytes(mode, version).unwrap()
    }

    /// The rotation and page count of `bytes` as PDFium reads them back.
    fn reopen(bytes: &[u8]) -> (i32, i32) {
        let library = Library::init();
        let document = library.load_document_from_bytes(bytes, None).unwrap();
        let rotation = document.page(0).unwrap().rotation();
        (document.page_count(), rotation)
    }

    #[test]
    fn a_full_save_rewrites_the_file_with_the_edit() {
        let original = one_page_pdf();
        let saved = rotate_and_save(&original, SaveMode::Full, None);
        assert!(saved.starts_with(b"%PDF-1.7"), "{:?}", &saved[..16]);
        assert!(
            !saved.starts_with(&original),
            "a full save rewrites the file"
        );
        assert_eq!(reopen(&saved), (1, 1));
        // The source document is unchanged.
        assert_eq!(reopen(&original), (1, 0));
    }

    #[test]
    fn an_incremental_save_appends_to_the_original_bytes() {
        let original = one_page_pdf();
        let saved = rotate_and_save(&original, SaveMode::Incremental, None);
        assert!(saved.len() > original.len());
        assert!(
            saved.starts_with(&original),
            "an incremental update keeps every original byte in place"
        );
        assert_eq!(reopen(&saved), (1, 1));
    }

    #[test]
    fn a_version_sets_the_file_header() {
        for (version, header) in [(10, b"%PDF-1.0"), (14, b"%PDF-1.4"), (17, b"%PDF-1.7")] {
            let saved = rotate_and_save(&one_page_pdf(), SaveMode::Full, Some(version));
            assert!(saved.starts_with(header), "{version}: {:?}", &saved[..16]);
            assert_eq!(reopen(&saved), (1, 1));
        }
    }

    #[test]
    fn a_version_pdfium_cannot_write_is_refused() {
        // PDFium writes 1.0 to 1.7 only; it would keep the original header
        // for anything else, so the call refuses rather than ignore it.
        let original = one_page_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&original, None).unwrap();
        for version in [9, 18, 20, -1] {
            assert_eq!(
                document.save_to_bytes(SaveMode::Full, Some(version)),
                Err(PdfiumError::OperationFailed),
                "{version}"
            );
        }
    }

    #[test]
    fn saving_an_unchanged_document_keeps_its_pages() {
        let original = one_page_pdf();
        let library = Library::init();
        let document = library.load_document_from_bytes(&original, None).unwrap();
        let saved = document.save_to_bytes(SaveMode::Full, None).unwrap();
        drop(document);
        drop(library);
        assert_eq!(reopen(&saved), (1, 0));
    }
}
