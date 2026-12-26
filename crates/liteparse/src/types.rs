use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[doc(hidden)]
#[derive(Debug, Clone)]
pub enum PdfInput {
    /// Path to a PDF file on disk.
    Path(String),
    /// Raw PDF bytes (e.g. from a network response or in-memory buffer).
    Bytes(Vec<u8>),
}

/// Document-level provenance metadata extracted from PDFium plus a bounded
/// streaming scan of the source PDF. Fields stay optional so malformed
/// metadata never prevents the document itself from being parsed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mod_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_version: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_encrypted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security_handler_revision: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<u64>,
    /// Literal `%%EOF` markers in the file. A rough incremental-update signal:
    /// embedded PDF attachments and content-stream text inflate it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eof_section_count: Option<u32>,
    /// Literal `startxref` markers in the file, with the same caveat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startxref_count: Option<u32>,
    /// Whether the two halves of the last trailer `/ID` array differ, which
    /// usually means the file was updated after creation. `None` when no
    /// hex-string `/ID` pair was found in the last 1 MiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trailer_id_pair_differs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_file_size: Option<u64>,
    /// The document catalog's `/Metadata` XMP packet, capped at 64 KiB.
    /// `None` when the document has none, when it is too large to resolve
    /// cheaply (see `extract_document_metadata`), or in WASM builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xmp: Option<String>,
    /// True when the catalog's XMP stream exceeded the 64 KiB cap and `xmp`
    /// holds only its first 64 KiB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xmp_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_byte_range_reaches_eof: Option<bool>,
}

/// Represents a single text item extracted from a PDF page,
/// including its content, position, size, rotation, and font metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TextItem {
    pub text: String,
    /// Viewport-space coordinates (top-left origin, 72 DPI).
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Rotation in degrees (counter-clockwise, adjusted for page rotation).
    pub rotation: f32,
    pub font_name: Option<String>,
    pub font_size: Option<f32>,
    /// Font size * scale_y from the text matrix — accounts for CTM scaling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_ascent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_descent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_flags: Option<i32>,
    /// Sum of glyph widths (using charcode-based lookup when possible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_width: Option<f32>,
    /// Whether the font has buggy encoding (private-use codepoints, TT subset, etc.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub font_is_buggy: bool,
    /// Whether most characters in this item could not be mapped to Unicode
    /// (e.g. a Type3 font with no ToUnicode map). The text content is
    /// PDFium's char-code fallback and does not reflect the rendered glyphs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_unicode_map_error: bool,
    /// Marked content ID from the PDF structure tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcid: Option<i32>,
    /// Fill color as ARGB hex string (e.g. "ff000000").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<String>,
    /// Stroke color as ARGB hex string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<String>,
    /// Raw character codes from the PDF content stream. These correspond to
    /// source glyphs rather than Unicode scalar values, so ligature expansion
    /// can produce more text characters than entries in this array.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub char_codes: Vec<u32>,
    /// Whether the trailing source space was synthesized by PDFium rather than
    /// represented by a real space glyph in the PDF content stream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trailing_space_generated: bool,
    /// A space (a glyph, or one PDFium synthesized from the glyph gap) followed
    /// the last glyph of this left-to-right item. Projection keeps it when it
    /// rejoins the item with an abutting neighbour.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub followed_by_space: bool,
    /// OCR confidence score (0.0–1.0). None for native PDF text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// Target URI when this item falls inside a hyperlink annotation's
    /// rectangle. Populated in `extract.rs`; consumed by the markdown emitter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Whether a thin horizontal stroke/rect crosses this item's vertical middle
    /// band (a strikethrough line). Populated in `extract.rs`; consumed by the
    /// markdown emitter to wrap the text in `~~…~~`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strike: bool,
    /// Whether a thin horizontal stroke/rect runs just under this item's
    /// baseline and spans its text (an underline). Populated in `extract.rs`;
    /// the markdown emitter wraps the text in `<u>…</u>`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    /// Raised (superscript) or lowered (subscript) small text relative to its
    /// line, e.g. a footnote marker. Set in projection; the markdown emitter
    /// wraps it in `<sup>…</sup>` / `<sub>…</sub>`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sup: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sub: bool,
    /// The pieces an item was merged from, when their emphasis differs (bold / italic / struck /
    /// monospace / underline / script): the markdown renderer styles each piece, while lines,
    /// tables and blocks see the one merged item. Empty otherwise. Internal.
    #[serde(skip)]
    pub style_pieces: Vec<TextItem>,
    /// A super/subscript run split from its line at a size step: its own glyph box `(y, height)`.
    /// `y` / `height` then hold the host text's band, so lines and tables group the run with its
    /// host as before the split; script detection reads this box. Internal.
    #[serde(skip)]
    pub script_geom: Option<(f32, f32)>,
    /// Whether this item is LaTeX rebuilt from TeX math fonts (`$…$`).
    /// Populated in `extract.rs`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub math: bool,
    /// Per-word sub-boxes within this item, split on the inter-word spaces seen
    /// during segment building. A segment groups several words together (it only
    /// breaks at line/column boundaries), so this exposes the finer word-level
    /// geometry needed for bbox attribution. Empty for items that produced no
    /// word split (e.g. OCR-sourced or single-token items). Internal/attribution
    /// use only — the public JSON output (`output/json.rs`) builds its own
    /// item view without it, but it is marshalled across the napi boundary
    /// and must survive a stage boundary (see `stages`), so it serializes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<WordBox>,
    /// Read by ocria-nano's faint-token pass (see `OcrResult::faint`); internal only.
    #[serde(skip)]
    pub ocr_faint: bool,
}

/// The `TextItem` fields governed by `extract_text_metadata`, pre-gated by
/// [`TextItem::text_metadata`]. This struct defines which fields count as
/// rich text metadata: every output surface (CLI JSON, napi, python, wasm)
/// builds its public items from it, so a new metadata field added here is a
/// compile error in each surface until it is wired through.
///
/// All fields are `Option`/slice so "extraction disabled" is representable
/// even for the plain-`bool` fields on `TextItem`: `None`/empty means the
/// caller did not opt in and the field must be omitted from output.
pub struct TextMetadata<'a> {
    pub font_height: Option<f32>,
    pub font_ascent: Option<f32>,
    pub font_descent: Option<f32>,
    pub font_weight: Option<i32>,
    pub text_width: Option<f32>,
    pub font_is_buggy: Option<bool>,
    pub mcid: Option<i32>,
    pub fill_color: Option<&'a str>,
    pub stroke_color: Option<&'a str>,
    pub char_codes: Option<&'a [u32]>,
    pub trailing_space_generated: Option<bool>,
}

impl TextItem {
    /// The rich-metadata view of this item: real values when `enabled`, all
    /// absent otherwise. See [`TextMetadata`].
    pub fn text_metadata(&self, enabled: bool) -> TextMetadata<'_> {
        if enabled {
            TextMetadata {
                font_height: self.font_height,
                font_ascent: self.font_ascent,
                font_descent: self.font_descent,
                font_weight: self.font_weight,
                text_width: self.text_width,
                font_is_buggy: Some(self.font_is_buggy),
                mcid: self.mcid,
                fill_color: self.fill_color.as_deref(),
                stroke_color: self.stroke_color.as_deref(),
                char_codes: Some(&self.char_codes),
                trailing_space_generated: Some(self.trailing_space_generated),
            }
        } else {
            TextMetadata {
                font_height: None,
                font_ascent: None,
                font_descent: None,
                font_weight: None,
                text_width: None,
                font_is_buggy: None,
                mcid: None,
                fill_color: None,
                stroke_color: None,
                char_codes: None,
                trailing_space_generated: None,
            }
        }
    }
}

/// One word's bounding box within a `TextItem`, in the same viewport space
/// (top-left origin, 72 DPI) as the parent item. `text` is the word's content
/// with inter-word spaces excluded.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

/// Serialization is lossless: every field the later stages read (graphics,
/// structure nodes, image refs, per-item word boxes) round-trips through
/// `Serialize`/`Deserialize`, so a caller sequencing the `stages` module can
/// put a process or activity boundary between any two stages. The public JSON
/// output does not use this shape (see `output/json.rs`).
#[doc(hidden)]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Page {
    pub page_number: usize,
    /// Tilt (degrees) the OCR merge removed from this page's OCR items: on a skewed scan the
    /// items are rotated upright about the page centre so lines group into rows correctly,
    /// and their output boxes are rotated back after layout (see `ParsedPage::ocr_deskew`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_deskew: Option<f32>,
    /// CW quarter-turns (0..=3) automatically applied to bring a wholly-rotated
    /// page upright for extraction/layout. `stages::rotate_back_ocr_deskew`
    /// inverse-rotates output boxes back onto the original page frame. Boxes
    /// layout does not read (content bounds, vector graphics, annotations, form
    /// fields, the structure tree, extracted images) are in that frame already.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub auto_upright_turns: u8,
    /// The document's `/PageLabels` entry for this page ("iv", "A-1"), when
    /// the PDF defines one. This is what a reader displays for the page and
    /// is not always its position in the document; `None` means the PDF has
    /// no label for it and consumers should fall back to `page_number`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_label: Option<String>,
    pub page_width: f32,
    pub page_height: f32,
    /// Union bbox of the page's top-level content objects in viewport
    /// coords (visible content extent). `None` for empty pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_bounds: Option<Rect>,
    #[serde(with = "styled_items")]
    pub text_items: Vec<TextItem>,
    /// Vector graphics on the page, distilled from PDFium path objects.
    /// Not part of the public JSON/text outputs — consumed by the markdown
    /// layout pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphics: Vec<GraphicPrimitive>,
    /// Lossless-enough, PDFium-compatible path output requested by the caller.
    /// Kept separate from the lossy internal `graphics` layout primitives.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_graphics: Option<VectorGraphics>,
    /// Structure-tree nodes for this page when the PDF is tagged. Each node
    /// carries its role, marked-content ids, and the union bbox of its tagged
    /// content. Empty for untagged PDFs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub struct_nodes: Vec<StructNode>,
    /// Raster image objects detected on the page. Empty when the page has no
    /// images. Threaded through to `ParsedPage.image_refs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_refs: Vec<ImageRef>,
    /// Public annotation data when explicitly requested. `None` distinguishes
    /// disabled extraction from an enabled page with no annotations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Vec<DocumentAnnotation>>,
    /// AcroForm widgets when explicitly requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_fields: Option<Vec<FormField>>,
    /// Tagged-PDF logical structure when explicitly requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure_tree: Option<StructureTree>,
}

/// A page that could not be extracted while tolerant page errors were enabled.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PageError {
    /// Source page number (1-indexed). Serialized as `page` to match the
    /// sibling per-page fields in the JSON output (`pages[]`, `images[]`).
    #[serde(rename = "page")]
    pub page_number: u32,
    /// Human-readable extraction failure.
    pub message: String,
}

/// One PDF page annotation. Coordinates use the same top-left, 72-DPI
/// viewport space as [`TextItem`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentAnnotation {
    pub subtype: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contents: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quadpoint_rects: Vec<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// Scalar value from a tagged-PDF structure element's `/A` dictionary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum StructureAttributeValue {
    Boolean(bool),
    Number(f32),
    String(String),
}

/// A complete page-scoped tagged-PDF logical structure tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructureTree {
    pub roots: Vec<StructureTreeElement>,
}

/// One tagged-PDF structure element. Field names follow the
/// repository's snake_case JSON convention rather than PDFium's C spellings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructureTreeElement {
    #[serde(rename = "type")]
    pub element_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, StructureAttributeValue>,
    pub marked_content_ids: Vec<i32>,
    pub children: Vec<StructureTreeElement>,
    pub annotations: Vec<DocumentAnnotation>,
}

/// One AcroForm widget and its resolved field metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormField {
    pub id: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub page: u32,
    pub annotation_index: i32,
    pub widget_index: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_number: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternate_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export_value: Option<String>,
    pub field_flags: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_index: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_options: Vec<String>,
}

/// One raw packet from an XFA form document's `/XFA` array. Surfaced on
/// `ParseResult.xfa_packets` when `extract_xfa_packets` is enabled.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XfaPacket {
    /// Zero-based index in the XFA array.
    pub index: u32,
    /// Packet name (e.g. `template`, `datasets`), when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Decoded content length in bytes.
    pub content_length: u32,
    /// Packet content (usually XML), lossily decoded as UTF-8. `None` when
    /// the packet stream could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// One solid rectangle (or thick line) detected in a rendered page bitmap.
/// Coordinates are in the same top-left, 72-DPI viewport space as text
/// items. Detection runs on the raster, so it also covers scanned/flattened
/// pages that carry no vector paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Fill color as ARGB hex string (e.g. "ff1a2b3c").
    pub color: String,
    /// True when only one dimension reaches the minimum rectangle size
    /// (a solid line rather than a filled area).
    pub is_line: bool,
}

/// One entry in the document outline (bookmarks). Coordinates are in PDF
/// user space (origin bottom-left) — convert to viewport with
/// `page_height - y` once you know the page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutlineTarget {
    /// Hierarchy depth, 1-based.
    pub level: u8,
    pub title: String,
    /// Zero-based page index of the destination.
    pub page_index: i32,
    /// Y in PDF user space, top of the target location. `None` when the
    /// destination doesn't specify a Y.
    pub y_pdf: Option<f32>,
}

/// One node from the structure tree of a page. Pre-flattened in pre-order
/// (parent before children).
#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructNode {
    pub role: String,
    pub mcids: Vec<i32>,
    /// Union bbox of page objects tagged with `mcids`, in viewport coords.
    /// `None` when none of the mcids resolved to a bbox.
    pub bbox: Option<Rect>,
    pub alt_text: Option<String>,
}

/// Represents a fully parsed page with projected text layout.
///
/// Like [`Page`], serialization is lossless so the markdown stages can run on
/// the other side of a process boundary from projection. The public JSON
/// output builds its own view of this type (`output/json.rs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedPage {
    pub page_number: usize,
    /// The document's `/PageLabels` entry for this page ("iv", "A-1"), when
    /// the PDF defines one. This is what a reader displays for the page and
    /// is not always its position in the document; `None` means the PDF has
    /// no label for it and consumers should fall back to `page_number`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_label: Option<String>,
    pub page_width: f32,
    pub page_height: f32,
    /// Union bbox of the page's top-level content objects in viewport
    /// coords (visible content extent). `None` for empty pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_bounds: Option<Rect>,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub markdown: String,
    #[serde(with = "styled_items")]
    pub text_items: Vec<TextItem>,
    /// Per-line structural metadata used by the markdown emitter. Not part of
    /// the public JSON/text outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projected_lines: Vec<ProjectedLine>,
    /// Body XY-cut region tree. Isolated numeric footer lines are detached
    /// from this tree; other lines use its leaves as their `region_path`. Internal-only.
    #[serde(default)]
    pub regions: Region,
    /// Vector graphics on the page (decomposed paths) used by the markdown
    /// emitter for ruled-table / HR / figure-cluster detection. Not part of
    /// the public JSON/text output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphics: Vec<GraphicPrimitive>,
    /// Public vector path extraction. Absent unless explicitly enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_graphics: Option<VectorGraphics>,
    /// Figure-region bounding rectangles derived from `graphics`. Pre-computed
    /// in `to_parsed_pages` so the XY-cut layout pass can treat them as
    /// obstacles, and reused downstream for figure classification.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<Rect>,
    /// `(projected, original)` geometry of every text item, populated only
    /// when the two differ for at least one item on the page. Rotation
    /// reading-order handling unrotates 90°/270° text and can displace whole
    /// groups onto a virtual canvas below the page so they read in the right
    /// order; `ProjectedLine.bbox` (and so every block bbox unioned from it)
    /// lives in that projected frame. Block/cell boxes are mapped back
    /// through this table before they are reported, so they land in the
    /// same viewport space as `text_items`. Empty for pages without rotated
    /// text, which is the overwhelming majority.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projected_item_frames: Vec<(Rect, Rect)>,
    /// Tables decoded by the learned table model (`table_model`) when it is enabled; the
    /// markdown classifier emits them and drops the lines they cover. Not serialized.
    #[serde(skip)]
    pub model_tables: Vec<crate::table_model::ModelTable>,
    /// Block class per unit from a joint layout model (`table_model`), for markdown heading
    /// decisions; empty without one.
    #[serde(skip)]
    pub model_classes: Vec<crate::table_model::UnitClass>,
    /// Layout blocks from the table model's block head; they replace the heuristic text
    /// blocks in `blocks`. Empty otherwise.
    #[serde(skip)]
    pub model_blocks: Vec<crate::table_model::ModelBlock>,
    /// Structure-tree nodes for this page (tagged PDFs only). Pre-flattened in
    /// pre-order. Consumed by the markdown classifier for highest-priority
    /// heading / figure / table detection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub struct_nodes: Vec<StructNode>,
    /// Raster image objects on the page. Bbox in viewport coords. Populated
    /// during extraction; consumed by the markdown emitter to interleave
    /// `Block::Figure` references at the right y position. Empty when the
    /// page has no embedded images. Not part of the public JSON/text output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_refs: Vec<ImageRef>,
    /// Per-page complexity signals (the same the `is_complex` API returns).
    /// Populated only when `LiteParseConfig::include_complexity` is set;
    /// `None` otherwise. Surfaced as a per-page `complexity` object in JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complexity: Option<crate::ocr_merge::PageComplexityStats>,
    /// Page annotations when `LiteParseConfig::extract_annotations` is true.
    /// `None` means extraction was disabled; `Some([])` means enabled with no
    /// annotations on this page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Vec<DocumentAnnotation>>,
    /// AcroForm widgets when `extract_form_fields` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub form_fields: Option<Vec<FormField>>,
    /// Tagged-PDF logical structure when `extract_structure_tree` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure_tree: Option<StructureTree>,
    /// Classified layout blocks when `extract_blocks` is true, in reading
    /// order. `None` means extraction was disabled; `Some([])` means enabled
    /// but the page had no structural decomposition (blank, or fully-OCR
    /// without the font metadata the classifier needs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<crate::layout::LayoutBlock>>,
    /// Tilt (degrees) the OCR merge removed from this page's OCR items
    /// (`Page::ocr_deskew`), carried through projection. While set, the OCR item,
    /// word, block and table-cell boxes are still in the upright frame;
    /// [`stages::rotate_back_ocr_deskew`](crate::stages::rotate_back_ocr_deskew)
    /// moves them back onto the image and clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr_deskew: Option<f32>,
    /// CW quarter-turns (0..=3) automatically applied to bring a wholly-rotated
    /// page upright for extraction/layout; `stages::rotate_back_ocr_deskew`
    /// inverse-rotates output block boxes back onto the original page frame.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub auto_upright_turns: u8,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

/// One embedded raster image on a page. `id` is a stable, page-scoped slug
/// used as the markdown link target (e.g. `img_p1_1.png`). `obj_index` is
/// the image's position among image page-objects, so a later embed pass can
/// re-open the document and pull pixel bytes with `render_image_object`.
#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRef {
    pub id: String,
    pub bbox: Rect,
    pub obj_index: usize,
    pub format: String,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rotation: f32,
    /// Pixel payloads are consumed during extraction (they become
    /// `ExtractedImage.bytes`) and nothing after extraction reads them, so
    /// they stay out of the serialized page: a stage boundary after extract
    /// carries the image bytes on `ExtractedImage`, not here.
    #[serde(skip)]
    pub jpeg_bytes: Option<Vec<u8>>,
    #[serde(skip)]
    pub raw_bytes: Option<Vec<u8>>,
    pub bits_per_pixel: u32,
    pub colorspace: i32,
}

/// A raster image extracted from a page along with its pixel bytes. Surfaced
/// on `ParseResult.images` only when `extract_images` is enabled; otherwise
/// the extraction step skips the render and only `ImageRef`s are
/// produced. JPEG streams are preserved without re-encoding when PDFium
/// exposes a valid directly decoded DCT stream; other images are encoded as
/// PNG from PDFium's rendered bitmap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedImage {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub page: u32,
    pub bbox: Rect,
    pub width: u32,
    pub height: u32,
    pub rotation: f32,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    /// Encoded image bytes. Shared (`Arc`) so duplicate entries reference the
    /// canonical image's buffer instead of copying it per occurrence. Not
    /// serialized: an image payload crossing a boundary goes as a file or a
    /// separate blob, keyed by `id`.
    #[serde(skip)]
    pub bytes: std::sync::Arc<Vec<u8>>,
}

#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// Smallest rect containing both inputs. Used by the block classifier to
    /// grow a block's bbox as source lines are appended to it (paragraph
    /// accumulation, wrapped headings, list-item continuations) and to merge
    /// blocks that are spliced together after construction.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Rect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }

    /// Fold `rect` into an optional accumulator. `None` adopts the rect; `Some`
    /// unions. Blocks whose sources carry no geometry stay `None` rather than
    /// reporting a bogus rect anchored at the origin.
    pub fn extend(acc: &mut Option<Rect>, rect: &Rect) {
        *acc = Some(match acc {
            Some(existing) => existing.union(rect),
            None => rect.clone(),
        });
    }
}

/// Page-scoped vector path output. Coordinates use the same top-left,
/// 72-DPI viewport space as text items.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VectorGraphics {
    pub shapes: Vec<VectorShape>,
    pub lines: Vec<VectorLine>,
    /// Regions the layout treats as figures: clusters of these graphics
    /// (charts, diagrams) that reading order is laid out around. The same
    /// regions `ParsedPage::figures` holds; omitted when the page has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub figures: Vec<Rect>,
}

/// One PDF path object's paint state and viewport bounding box.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorShape {
    pub bbox: Rect,
    pub stroke: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<String>,
    pub fill: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<String>,
    pub has_curve: bool,
}

/// A strict horizontal or vertical path segment after adjacent compatible
/// segments have been merged, matching LlamaParse PDFium path semantics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorLine {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub stroke: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stroke_width: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<String>,
    pub fill: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<String>,
}

/// Lightweight vector-graphic primitive derived from PDFium path objects.
/// Only the shapes useful to the markdown emitter (ruled tables, HRs, figure
/// clusters) are kept — bezier curves and complex paths are decomposed into
/// straight strokes, or dropped.
#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GraphicPrimitive {
    /// A single straight line segment in viewport coords. Used for HR/table
    /// border detection.
    Stroke {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: Option<String>,
        width: f32,
    },
    /// An axis-aligned rectangle — typically a filled cell background, banner,
    /// or fully-stroked table border drawn as a single path.
    Rect {
        bbox: Rect,
        fill: Option<String>,
        stroke: Option<String>,
    },
}

impl GraphicPrimitive {
    /// Bbox of the primitive in viewport coords.
    pub fn bbox(&self) -> Rect {
        match self {
            GraphicPrimitive::Stroke { x1, y1, x2, y2, .. } => {
                let x = x1.min(*x2);
                let y = y1.min(*y2);
                Rect {
                    x,
                    y,
                    width: (x2 - x1).abs(),
                    height: (y2 - y1).abs(),
                }
            }
            GraphicPrimitive::Rect { bbox, .. } => bbox.clone(),
        }
    }
}

mod styled_items {
    use super::TextItem;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Span {
        #[serde(flatten)]
        item: TextItem,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        style_pieces: Vec<Span>,
    }

    impl From<TextItem> for Span {
        fn from(mut item: TextItem) -> Self {
            let style_pieces = std::mem::take(&mut item.style_pieces)
                .into_iter()
                .map(Span::from)
                .collect();
            Self { item, style_pieces }
        }
    }

    impl From<Span> for TextItem {
        fn from(span: Span) -> Self {
            let mut item = span.item;
            item.style_pieces = span.style_pieces.into_iter().map(TextItem::from).collect();
            item
        }
    }

    pub fn serialize<S: Serializer>(spans: &[TextItem], serializer: S) -> Result<S::Ok, S::Error> {
        spans
            .iter()
            .cloned()
            .map(Span::from)
            .collect::<Vec<_>>()
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<TextItem>, D::Error> {
        Vec::<Span>::deserialize(deserializer)
            .map(|spans| spans.into_iter().map(TextItem::from).collect())
    }
}

/// Per-line structural metadata derived during grid projection. Used by the
/// markdown emitter; not surfaced in JSON/text output.
#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectedLine {
    pub text: String,
    pub bbox: Rect,
    pub anchor: Anchor,
    pub indent_x: f32,
    pub dominant_font_size: f32,
    /// True when `dominant_font_size` was derived from bbox height (PDFium
    /// reported the font size baked into the text matrix, ~1.0) rather than a
    /// real font-size value. Height-derived sizes jitter ±1pt line-to-line
    /// based on glyph content (descenders, parens, capitals), so heading
    /// detection must use a wider margin over body for these lines.
    pub font_size_is_estimated: bool,
    /// Precise matrix-derived size (`Tf_size × text_matrix_scale`) for
    /// matrix-baked-size lines, when a glyph exposed a text matrix. Used
    /// *only* by heading detection (body-size + heading map), where the
    /// jitter-free value beats the bbox-height estimate in `dominant_font_size`.
    /// Deliberately NOT consumed by table/paragraph grouping, which stay on
    /// `dominant_font_size` to avoid perturbing well-tuned line grouping.
    pub heading_font_size: Option<f32>,
    pub dominant_font_name: Option<String>,
    pub all_bold: bool,
    pub all_italic: bool,
    pub all_mono: bool,
    pub all_strike: bool,
    #[serde(with = "styled_items")]
    pub spans: Vec<TextItem>,
    /// Index of each span's source item in the page's `text_items`, aligned
    /// with `spans`. Anything that reorders or extends `spans` must do the
    /// same here.
    #[serde(default)]
    pub span_item_indices: Vec<usize>,
    /// True when the line's base direction is right-to-left (strong RTL
    /// characters outnumber strong LTR ones). `spans` is always in x-ascending
    /// order; consumers that rebuild the line's *text* must walk it in reverse
    /// when this is set, or labels detach from their values.
    pub rtl: bool,
    /// Path from the page's region-tree root to the leaf containing this line.
    /// Equality means "same leaf"; prefix relationship means "one contains the
    /// other". Replaces the prior flat `column_id` scheme so nested layouts
    /// (banded splits with sub-columns) survive paragraph/table grouping.
    pub region_path: Vec<u16>,
    pub mcid: Option<i32>,
    /// True when the line's original-coordinate bbox falls inside a detected
    /// figure/chart region. Chart text (axis labels, legends, category titles)
    /// is often set in a font larger than real headings; if it reached the
    /// heading-size histogram it would hijack the top heading levels and get
    /// promoted itself. Heading detection skips these lines.
    pub in_figure: bool,
}

/// XY-cut region tree node. A page's root region recursively splits along H or
/// V axes until each leaf holds a coherent block of items.
#[doc(hidden)]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Region {
    pub bbox: Rect,
    pub kind: RegionKind,
}

#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RegionKind {
    Leaf {
        item_indices: Vec<usize>,
    },
    Split {
        axis: CutAxis,
        children: Vec<Region>,
    },
}

impl Default for RegionKind {
    fn default() -> Self {
        RegionKind::Leaf {
            item_indices: Vec::new(),
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CutAxis {
    Horizontal,
    Vertical,
}

#[doc(hidden)]
#[derive(Debug, Serialize)]
pub enum Snap {
    Left,
    Right,
    Center,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Anchor {
    Left,
    Right,
    Center,
    /// Inline span that does not snap to a column edge — used by lines whose
    /// dominant items couldn't be classified as Left/Right/Center.
    Floating,
}

#[doc(hidden)]
#[derive(Debug, Serialize)]
pub struct ProjectedTextItem {
    pub item: TextItem,
    pub snap: Snap,
    pub anchor: Anchor,
    pub is_dup: bool,
    pub rendered: bool,
    pub num_spaces: usize,
    pub force_unsnapped: bool,
    pub is_margin_line_number: bool,
    pub rotated: bool,
    pub d: f32,
    pub orig_x: f32,
    pub orig_y: f32,
    pub orig_width: f32,
    pub orig_height: f32,
    pub orig_rotation: f32,
    /// Place among the page's items as extraction emitted them.
    pub stream_index: usize,
}

#[doc(hidden)]
pub type AnchorMap = HashMap<i32, Vec<(usize, usize)>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item() -> TextItem {
        TextItem {
            text: "hi".into(),
            x: 1.0,
            y: 2.0,
            width: 10.0,
            height: 4.0,
            font_name: Some("Arial".into()),
            font_size: Some(12.0),
            ..Default::default()
        }
    }

    #[test]
    fn text_item_skips_none_fields() {
        let item = sample_item();
        let s = serde_json::to_string(&item).unwrap();
        assert!(!s.contains("font_height"));
        assert!(!s.contains("confidence"));
        assert!(!s.contains("font_is_buggy"));
        assert!(s.contains("\"text\":\"hi\""));
    }

    #[test]
    fn text_item_includes_buggy_flag_when_true() {
        let mut item = sample_item();
        item.font_is_buggy = true;
        let s = serde_json::to_string(&item).unwrap();
        assert!(s.contains("font_is_buggy"));
    }

    #[test]
    fn projected_spans_keep_style_pieces_across_stage_serialization() {
        let plain = sample_item();
        let mut bold = sample_item();
        bold.text = "bold".into();
        bold.font_weight = Some(700);
        bold.style_pieces = vec![sample_item()];
        let mut mixed = sample_item();
        mixed.text = "hibold".into();
        mixed.style_pieces = vec![plain, bold];
        let line = ProjectedLine {
            text: "hibold".into(),
            bbox: Rect::default(),
            anchor: Anchor::Left,
            indent_x: 0.0,
            dominant_font_size: 12.0,
            font_size_is_estimated: false,
            heading_font_size: None,
            dominant_font_name: None,
            all_bold: false,
            all_italic: false,
            all_mono: false,
            all_strike: false,
            spans: vec![mixed.clone()],
            span_item_indices: vec![0],
            rtl: false,
            region_path: vec![],
            mcid: None,
            in_figure: false,
        };
        assert!(
            serde_json::to_value(&mixed)
                .unwrap()
                .get("style_pieces")
                .is_none()
        );
        let json = serde_json::to_value(&line).unwrap();
        let mut legacy = json.clone();
        legacy["spans"][0]
            .as_object_mut()
            .unwrap()
            .remove("style_pieces");
        let restored_legacy: ProjectedLine = serde_json::from_value(legacy).unwrap();
        assert!(restored_legacy.spans[0].style_pieces.is_empty());
        let restored: ProjectedLine = serde_json::from_value(json).unwrap();
        assert_eq!(restored.spans[0].style_pieces.len(), 2);
        assert_eq!(restored.spans[0].style_pieces[1].text, "bold");
        assert_eq!(restored.spans[0].style_pieces[1].font_weight, Some(700));
        assert_eq!(restored.spans[0].style_pieces[1].style_pieces[0].text, "hi");
    }

    #[test]
    fn page_serializes() {
        let p = Page {
            ocr_deskew: None,
            auto_upright_turns: 0,
            page_number: 1,
            page_label: None,
            page_width: 100.0,
            page_height: 200.0,
            content_bounds: None,
            text_items: vec![sample_item()],
            graphics: vec![],
            vector_graphics: None,
            struct_nodes: vec![],
            image_refs: vec![],
            annotations: None,
            form_fields: None,
            structure_tree: None,
        };
        let s = serde_json::to_string(&p).unwrap();
        assert!(s.contains("\"page_number\":1"));
    }

    #[test]
    fn anchor_map_basic() {
        let mut m: AnchorMap = HashMap::new();
        m.entry(5).or_default().push((1, 2));
        assert_eq!(m.get(&5).unwrap()[0], (1, 2));
    }
}
