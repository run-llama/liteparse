use crate::bidi::is_rtl_char;
use crate::error::LiteParseError;
use crate::glyph_names::resolve_glyph_name;
use crate::types::{
    DocumentAnnotation, ExtractedImage, FormField, GraphicPrimitive, ImageRef, OutlineTarget,
    Page as LitePage, PageError, PdfInput, Rect, StructNode, StructureAttributeValue,
    StructureTree, StructureTreeElement, TextItem, VectorGraphics, VectorLine, VectorShape,
    WordBox,
};
use image::ImageEncoder;
use pdfium::{
    Document, Font, FontType, FormEnvironment, Library, Page, PathObject, PdfLink, RectF,
    SegmentKind, TextPage,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Dedup spatial-grid cell size bounds (pt). The cell tracks the typical item
/// footprint so a cell holds O(1) non-overlapping items.
const DEDUP_MIN_CELL_SIZE: f32 = 8.0;
const DEDUP_MAX_CELL_SIZE: f32 = 256.0;
/// Items spanning more grid cells than this (full-page watermarks,
/// row-spanning leaders) skip the grid and go to a side list that every item
/// checks against.
const DEDUP_MAX_CELLS_PER_ITEM: i64 = 64;

/// Open a PDF from path or bytes with an optional password.
///
/// The document borrows `lib` (the PDFium lock) and `input`.
pub(crate) fn load_document_from_input<'lib>(
    lib: &'lib Library,
    input: &'lib PdfInput,
    password: Option<&str>,
) -> Result<Document<'lib>, LiteParseError> {
    match input {
        PdfInput::Path(path) => Ok(lib.load_document(path, password)?),
        PdfInput::Bytes(data) => Ok(lib.load_document_from_bytes(data, password)?),
    }
}

/// Rewrite `/Rotate` on every page named in `corrections` so its content
/// reads upright (see `LiteParseConfig::page_orientation_corrections`).
///
/// PDFium stores the new rotation in the page dictionary of the open
/// document, so it survives every later `FPDF_LoadPage` of that page: text
/// extraction, OCR rasters and screenshots all see the corrected page without
/// any further plumbing. It does NOT survive reopening the input, which is why
/// every document open in `parser.rs` goes through
/// `LiteParse::open_document` rather than this crate's raw loader.
///
/// Pages past the end of the document are skipped: a caller that parses a
/// page slice (`target_pages`) may hand over corrections for the whole
/// document. A non-cardinal angle is a config error.
pub(crate) fn apply_page_orientation_corrections(
    document: &Document,
    corrections: &[crate::config::PageOrientationCorrection],
) -> Result<(), LiteParseError> {
    let page_count = document.page_count().max(0) as u32;
    for correction in corrections {
        let quarter_turns = correction
            .quarter_turns_to_apply()
            .map_err(LiteParseError::Config)?;
        if quarter_turns == 0 || correction.page == 0 || correction.page > page_count {
            continue;
        }
        let page = document.page((correction.page - 1) as i32)?;
        page.set_rotation((page.rotation() + quarter_turns).rem_euclid(4));
    }
    Ok(())
}

/// Extract pages from a `PdfInput` (file path or bytes) with filtering.
///
/// This convenience entry point acquires the PDFium lock internally for the
/// full extraction. Callers that already hold a [`Library`] (e.g. because
/// they're also rendering bitmaps in the same critical section) should call
/// [`extract_pages_from_document`] directly.
pub fn extract_pages_from_input(
    input: &PdfInput,
    target_pages: Option<&[u32]>,
    max_pages: usize,
    password: Option<&str>,
) -> Result<Vec<LitePage>, LiteParseError> {
    let lib = Library::init();
    let document = load_document_from_input(&lib, input, password)?;
    extract_pages_from_document(&document, target_pages, max_pages)
}

/// Extract pages from an already-open PDFium document.
pub(crate) fn extract_pages_from_document(
    document: &Document,
    target_pages: Option<&[u32]>,
    max_pages: usize,
) -> Result<Vec<LitePage>, LiteParseError> {
    Ok(extract_pages_and_images(
        document,
        target_pages,
        max_pages,
        false,
        None,
        ExtractionOutputOptions::default(),
    )?
    .pages)
}

/// Output of [`extract_pages_and_images`].
///
/// Serializable so the whole result can cross a stage boundary (see
/// `stages`); image payloads (`ExtractedImage::bytes`) are the one thing
/// that does not, and travel separately keyed by image id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtractedPages {
    pub pages: Vec<LitePage>,
    pub page_errors: Vec<PageError>,
    /// Empty unless `output_options.extract_images` was set.
    pub images: Vec<ExtractedImage>,
    pub image_error_count: u32,
    /// Whether any page was flattened to recover form-widget text. Flattening
    /// mutates the open PDFium document, so a caller that still needs the
    /// original widget annotations must reopen the input.
    pub flattened_form_widgets: bool,
    /// The page numbers extraction actually flattened. Flattening is a
    /// per-page decision, so any consumer reproducing it on a reopened
    /// document (e.g. OCR raster rendering) must apply it to exactly these
    /// pages — flattening a page extraction never touched hides that page's
    /// non-widget annotations from the raster.
    pub flattened_page_numbers: Vec<u32>,
}

impl ExtractedPages {
    /// Append the result of extracting later pages.
    pub(crate) fn append(&mut self, other: ExtractedPages) {
        self.pages.extend(other.pages);
        self.page_errors.extend(other.page_errors);
        self.images.extend(other.images);
        self.image_error_count += other.image_error_count;
        self.flattened_form_widgets |= other.flattened_form_widgets;
        self.flattened_page_numbers
            .extend(other.flattened_page_numbers);
    }
}

/// Same as `extract_pages_from_document` but optionally also renders every
/// raster image object to bytes (when `output_options.extract_images` is true). Returned
/// `ExtractedImage`s carry the same ids the markdown emitter will reference,
/// so callers can match them up by id.
pub fn extract_pages_and_images(
    document: &Document,
    target_pages: Option<&[u32]>,
    max_pages: usize,
    extract_links: bool,
    glyph_resolver: Option<&dyn crate::GlyphResolver>,
    output_options: ExtractionOutputOptions,
) -> Result<ExtractedPages, LiteParseError> {
    extract_pages_and_images_with_cache(
        document,
        target_pages,
        max_pages,
        extract_links,
        glyph_resolver,
        output_options,
        &mut ImageCache::default(),
    )
}

/// [`extract_pages_and_images`] with a caller-owned image cache, so image
/// dedup spans several calls (one per reopened document).
pub(crate) fn extract_pages_and_images_with_cache(
    document: &Document,
    target_pages: Option<&[u32]>,
    max_pages: usize,
    extract_links: bool,
    glyph_resolver: Option<&dyn crate::GlyphResolver>,
    output_options: ExtractionOutputOptions,
    image_cache: &mut ImageCache,
) -> Result<ExtractedPages, LiteParseError> {
    let page_count = document.page_count();
    let mut pages = Vec::new();
    let mut page_errors = Vec::new();
    let mut images: Vec<ExtractedImage> = Vec::new();
    let mut image_error_count = 0u32;
    let mut flattened_form_widgets = false;
    let mut flattened_page_numbers: Vec<u32> = Vec::new();
    let form_environment = output_options
        .extract_form_fields
        .then(|| document.form_environment())
        .flatten();

    for page_index in 0..page_count {
        let page_number = page_index as u32 + 1;

        if let Some(targets) = target_pages
            && !targets.contains(&page_number)
        {
            continue;
        }

        if pages.len() + page_errors.len() >= max_pages {
            break;
        }

        let page_result = extract_single_page(
            document,
            page_index,
            page_number,
            extract_links,
            glyph_resolver,
            &output_options,
            form_environment.as_ref(),
            image_cache,
        );

        match resolve_page_result(
            page_number,
            page_result,
            output_options.continue_on_page_error,
            &mut page_errors,
        )? {
            Some(extraction) => {
                if extraction.flattened_form_widgets {
                    flattened_page_numbers.push(page_number);
                }
                pages.push(extraction.page);
                images.extend(extraction.images);
                image_error_count += extraction.image_error_count;
                flattened_form_widgets |= extraction.flattened_form_widgets;
            }
            // A failed page's cached renders must not seed dedup for later
            // pages: a hit would emit `duplicate_of` pointing at an image id
            // that never made it into the output.
            None => image_cache.remove_page(page_number),
        }
    }

    Ok(ExtractedPages {
        pages,
        page_errors,
        images,
        image_error_count,
        flattened_form_widgets,
        flattened_page_numbers,
    })
}

/// Everything one successfully extracted page contributes to the document
/// output. Accumulated page-locally so a failed page is rolled back by
/// dropping this value (plus [`ImageCache::remove_page`] for its cache
/// inserts) instead of undoing shared-state mutations.
struct PageExtraction {
    page: LitePage,
    /// Rendered image bytes; empty unless `extract_images` was set.
    images: Vec<ExtractedImage>,
    image_error_count: u32,
    /// Whether this page was flattened to recover form-widget text.
    flattened_form_widgets: bool,
}

/// If >= 70% of the page's non-whitespace native glyphs share one non-zero
/// visual quarter-turn rotation (90°, 180°, or 270°), return the CW quarter
/// turns (1, 2, or 3) needed to bring the page upright.
fn detect_native_page_rotation(page: &pdfium::Page) -> u8 {
    let page_rotation = page.rotation();
    // Only auto-upright pages that actually carry a non-zero PDF /Rotate;
    // portrait pages (/Rotate 0) with a sideways landscape table are handled
    // downstream without rotating the whole page.
    if page_rotation == 0 {
        return 0;
    }
    let Ok(text_page) = page.text() else {
        return 0;
    };
    let count = text_page.char_count();
    if count < 20 {
        return 0;
    }
    let mut chars = [0usize; 4];
    let mut total = 0usize;
    for i in 0..count {
        let ch = text_page.char_at_unchecked(i);
        let u = ch.unicode();
        if u <= 0x20 || char::from_u32(u).is_some_and(char::is_whitespace) {
            continue;
        }
        let angle = ch.angle();
        if angle < 0.0 {
            continue;
        }
        let visual = if ch.font_size() < 0.0 {
            angle + std::f32::consts::PI
        } else {
            angle
        };
        let deg = adjust_angle_for_rotation(visual, page_rotation).to_degrees();
        let q = ((deg.rem_euclid(360.0) / 90.0).round() as usize) % 4;
        chars[q] += 1;
        total += 1;
        if total >= 400 {
            break;
        }
    }
    if total < 20 {
        return 0;
    }
    let (q, &top) = chars.iter().enumerate().max_by_key(|&(_, c)| *c).unwrap();
    if q != 0 && (top as f32) >= (total as f32) * 0.7 && !is_stamped_scan(page, &text_page) {
        ((4 - q) % 4) as u8
    } else {
        0
    }
}

/// A scan whose only native text is a stamp (a Bates number, a court filing line): a raster
/// covers the page and every glyph sits in its outer tenth. The stamp's direction says
/// nothing about the scan's.
fn is_stamped_scan(page: &Page, text_page: &TextPage) -> bool {
    let Some(view_box) = page.view_box() else {
        return false;
    };
    let in_margin = |v: f64, from: f32, to: f32| {
        let share = (v as f32 - from) / (to - from);
        !(0.1..=0.9).contains(&share)
    };
    let only_stamps = (0..text_page.char_count())
        .filter_map(|i| text_page.char_at_unchecked(i).origin())
        .all(|(x, y)| {
            in_margin(x, view_box.left, view_box.right)
                || in_margin(y, view_box.bottom, view_box.top)
        });
    let (page_width, page_height) = page.viewport_size(&view_box);
    only_stamps
        && page
            .image_bounds(IMAGE_MIN_SIZE_PT, f32::INFINITY)
            .iter()
            .chain(&page.form_image_bounds(IMAGE_MIN_SIZE_PT))
            .any(|b| covers_page(b.width, b.height, page_width, page_height))
}

/// Load a page, turned upright when its native text runs another way (see
/// [`detect_native_page_rotation`]). Also returns the CW quarter turns made.
///
/// Like an orientation correction, the turn lives in the open document only: a
/// later load of the page from the same document is upright already, while a
/// reopened document has to be turned again.
pub(crate) fn load_page_upright<'doc, 'lib>(
    document: &'doc Document<'lib>,
    page_index: i32,
) -> Result<(Page<'doc, 'lib>, u8), LiteParseError> {
    let page = document.page(page_index)?;
    let turns = detect_native_page_rotation(&page);
    if turns == 0 {
        return Ok((page, 0));
    }
    page.set_rotation((page.rotation() + turns as i32).rem_euclid(4));
    drop(page);
    Ok((document.page(page_index)?, turns))
}

#[allow(clippy::too_many_arguments)]
fn extract_single_page(
    document: &Document,
    page_index: i32,
    page_number: u32,
    extract_links: bool,
    glyph_resolver: Option<&dyn crate::GlyphResolver>,
    output_options: &ExtractionOutputOptions,
    form_environment: Option<&FormEnvironment<'_, '_>>,
    image_cache: &mut ImageCache,
) -> Result<PageExtraction, LiteParseError> {
    let mut images = Vec::new();
    let mut image_error_count = 0u32;
    let mut flattened_form_widgets = false;
    let (page, auto_upright_turns) = load_page_upright(document, page_index)?;
    let raw_page_width = page.width();
    let raw_page_height = page.height();
    let view_box = page.view_box().unwrap_or(RectF {
        left: 0.0,
        top: raw_page_height,
        right: raw_page_width,
        bottom: 0.0,
    });
    // All extracted geometry is converted to the rotation-adjusted
    // viewport coordinate space. Keep the page dimensions in that same
    // space so projection, filtering, and consumers do not clip content
    // at the unrotated MediaBox width on /Rotate 90 or /Rotate 270 pages.
    let (page_width, page_height) = page.viewport_size(&view_box);
    // Once a qualifying widget is found, PDFium flattens every visible
    // annotation on the page. Collect every annotation-backed output first.
    let links = if extract_links {
        page.links(&view_box)
    } else {
        Vec::new()
    };
    // Computed when emitted (`extract_content_bounds`) or needed
    // internally by the white-fill heuristic (`extract_vector_graphics`).
    let content_bounds = (output_options.extract_content_bounds
        || output_options.extract_vector_graphics)
        .then(|| {
            page.content_bounds()
                .map(|bounds| rect_from_pdfium(page.bounds_to_viewport(&view_box, &bounds)))
        })
        .flatten();
    let paths = page.path_objects(&view_box);
    let graphics = extract_layout_graphics(&paths);
    let vector_graphics = output_options
        .extract_vector_graphics
        .then(|| build_vector_graphics(&paths, content_bounds.as_ref()));
    let struct_nodes = extract_page_struct_nodes(&page, &view_box);
    let extracted_refs = extract_page_image_refs(
        &page,
        page_number,
        (page_width, page_height),
        output_options.extract_images,
    );
    let mut image_refs = extracted_refs.refs;
    image_error_count += extracted_refs.error_count;
    let pdf_annotations =
        if output_options.extract_annotations || output_options.extract_structure_tree {
            page.annotations(&view_box)
        } else {
            Default::default()
        };
    let annotations = output_options
        .extract_annotations
        .then(|| pdf_annotations.iter().map(document_annotation).collect());
    let structure_tree = output_options.extract_structure_tree.then(|| {
        let annotations_by_object = pdf_annotations
            .iter()
            .filter(|annotation| annotation.subtype == "link")
            .filter_map(|annotation| annotation.object_number.map(|n| (n, annotation)))
            .collect::<std::collections::HashMap<_, _>>();
        StructureTree {
            roots: page
                .structure_tree()
                .into_iter()
                .map(|element| structure_tree_element(element, &annotations_by_object))
                .collect(),
        }
    });
    let form_fields = output_options.extract_form_fields.then(|| {
        form_environment.map_or_else(Vec::new, |form| {
            page.form_fields(form, &view_box, page_number)
                .into_iter()
                .map(|field| FormField {
                    id: field.id,
                    field_type: field.field_type,
                    page: field.page,
                    annotation_index: field.annotation_index,
                    widget_index: field.widget_index,
                    object_number: field.object_number,
                    name: field.name,
                    alternate_name: field.alternate_name,
                    value: field.value,
                    export_value: field.export_value,
                    field_flags: field.field_flags,
                    control_count: field.control_count,
                    control_index: field.control_index,
                    checked: field.checked,
                    rect: field.rect.map(rect_from_pdfium),
                    options: field.options,
                    selected_options: field.selected_options,
                })
                .collect()
        })
    });

    if output_options.extract_images && !image_refs.is_empty() {
        let rendered = render_page_images(&page, page_number, &image_refs, image_cache);
        image_error_count += rendered.error_count;
        images.extend(rendered.images);
        for image_ref in &mut image_refs {
            image_ref.jpeg_bytes = None;
            image_ref.raw_bytes = None;
        }
    }

    // PDFium's text API reads only the page content stream. Filled form
    // values commonly live in widget appearance streams, so promote only
    // those widget appearances into page content and reload before text
    // extraction. Non-widget annotations are excluded, and this does not
    // initialize the form environment or execute document JS.
    //
    // `widget_text_rects` is empty for the overwhelming majority of pages —
    // documents with no AcroForm catalog never even reach the annotation
    // walk — so the whole path costs one `form_type()` call for most files.
    // Decorations and links are placed per word, so a page with either needs
    // word boxes even when the caller did not ask for them; they are cleared
    // again below.
    let need_decor_words =
        !output_options.emit_word_boxes && (has_thin_h_graphics(&graphics) || !links.is_empty());
    let text_opts = if need_decor_words {
        let mut o = output_options.clone();
        o.emit_word_boxes = true;
        o
    } else {
        output_options.clone()
    };
    let extract_text = |page: &Page| -> Result<Vec<TextItem>, LiteParseError> {
        let text_page = page.text()?;
        let spans = page_math_spans(
            page,
            &text_page,
            &view_box,
            &paths,
            glyph_resolver,
            output_options.keep_clipped_text,
        )
        .unwrap_or_default();
        let (emitted, consumed) = crate::tex_math::emitted(&spans);
        let mut items = extract_page_text_items(
            page,
            &text_page,
            &view_box,
            glyph_resolver,
            &text_opts,
            &consumed,
        )?;
        items.extend(emitted.into_iter().map(math_item));
        Ok(items)
    };
    // Widgets paint text whether or not the catalog has an /AcroForm: orphan widgets (a form
    // page cut out of its document, or a broken writer) still render their appearance in every
    // viewer, and can hold all of a page's body text. The probe is an annotation-count call on
    // pages without annotations, so it runs on every page.
    let widget_text_rects = page.form_widget_text_rects(&view_box);
    let mut text_items = if widget_text_rects.is_empty() {
        extract_text(&page)?
    } else {
        // PDFium's text layer keeps only one of two runs that start at
        // essentially the same point, so a flattened appearance can
        // suppress page text it lands on. Usually widget rects sit over
        // blank space, and this bounds-only probe says so without touching
        // the text API; only when a widget really does cover existing text
        // do we extract twice and put back what was suppressed.
        let overlaps_existing_text = page.text_objects_overlap(&view_box, &widget_text_rects);
        let before = overlaps_existing_text
            .then(|| extract_text(&page))
            .transpose()?;
        drop(page);
        match document.flatten_form_widgets(page_index)? {
            Some(flattened_page) => {
                flattened_form_widgets = true;
                let mut items = extract_text(&flattened_page)?;
                if let Some(before) = before {
                    restore_flattened_over_text(&mut items, before, &widget_text_rects);
                }
                items
            }
            None => extract_text(&document.page(page_index)?)?,
        }
    };
    crate::encoding_repair::repair_text_items(&mut text_items);
    let word_links = assign_links(&mut text_items, &links);
    assign_text_decorations(&mut text_items, &graphics, &word_links);
    if need_decor_words {
        for item in &mut text_items {
            item.words.clear();
        }
    }

    let mut extraction = PageExtraction {
        page: LitePage {
            ocr_deskew: None,
            auto_upright_turns,
            page_number: page_number as usize,
            page_label: document.page_label(page_index),
            page_width,
            page_height,
            content_bounds: output_options
                .extract_content_bounds
                .then_some(content_bounds)
                .flatten(),
            text_items,
            graphics,
            vector_graphics,
            struct_nodes,
            image_refs,
            annotations,
            form_fields,
            structure_tree,
        },
        images,
        image_error_count,
        flattened_form_widgets,
    };
    if auto_upright_turns != 0 {
        turn_outputs_back(&mut extraction);
    }
    Ok(extraction)
}

/// Move the boxes of a page read upright that layout does not use back onto
/// the page as displayed. Text, graphics and image refs stay upright for
/// layout, and `stages::rotate_back_ocr_deskew` moves the boxes made from them.
fn turn_outputs_back(extraction: &mut PageExtraction) {
    let page = &mut extraction.page;
    let turns = page.auto_upright_turns;
    let upright = (page.page_width, page.page_height);
    let back = |bbox| crate::stages::turned_back(turns, upright, bbox);
    let rect = |r: &mut Rect| {
        (r.x, r.y, r.width, r.height) = back((r.x, r.y, r.width, r.height));
    };
    let annotation = |a: &mut DocumentAnnotation| {
        a.rect
            .iter_mut()
            .chain(&mut a.quadpoint_rects)
            .for_each(rect);
    };

    page.content_bounds.iter_mut().for_each(rect);
    if let Some(vectors) = &mut page.vector_graphics {
        for shape in &mut vectors.shapes {
            rect(&mut shape.bbox);
        }
        for line in &mut vectors.lines {
            let (x, y, w, h) = back((line.x1, line.y1, line.x2 - line.x1, line.y2 - line.y1));
            (line.x1, line.y1, line.x2, line.y2) = (x, y, x + w, y + h);
        }
    }
    page.annotations.iter_mut().flatten().for_each(annotation);
    for field in page.form_fields.iter_mut().flatten() {
        field.rect.iter_mut().for_each(rect);
    }
    let mut elements: Vec<&mut StructureTreeElement> = page
        .structure_tree
        .iter_mut()
        .flat_map(|tree| &mut tree.roots)
        .collect();
    while let Some(element) = elements.pop() {
        element.annotations.iter_mut().for_each(annotation);
        elements.extend(&mut element.children);
    }
    for image in &mut extraction.images {
        rect(&mut image.bbox);
    }
}

fn resolve_page_result<T>(
    page_number: u32,
    result: Result<T, LiteParseError>,
    continue_on_page_error: bool,
    page_errors: &mut Vec<PageError>,
) -> Result<Option<T>, LiteParseError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if continue_on_page_error => {
            page_errors.push(PageError {
                page_number,
                message: error.to_string(),
            });
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Put back page text that flattening suppressed.
///
/// PDFium's text layer emits only one of two text runs that start at
/// essentially the same point, so a flattened widget appearance can knock out
/// page text it lands on. When the two carry the *same* string — a producer
/// that wrote the value into both the content stream and the appearance — that
/// is precisely the dedup a partially flattened file needs, and matching on
/// trimmed text leaves it alone. When they differ, such as a pre-printed label
/// sitting where the value is typed, dropping one is pure data loss, so the
/// pre-flatten copy is restored.
///
/// Only called for the page where a widget rect actually covers existing text;
/// `before` is the pre-flatten extraction of the same page.
///
/// Note this recovers one direction only. If the collision goes the other way
/// PDFium can suppress the *appearance* text instead, and the field value is
/// lost with no pre-flatten copy to restore it from.
fn restore_flattened_over_text(
    items: &mut Vec<TextItem>,
    before: Vec<TextItem>,
    widget_rects: &[RectF],
) {
    let surviving: std::collections::HashSet<&str> = items
        .iter()
        .map(|item| item.text.trim())
        .filter(|text| !text.is_empty())
        .collect();
    let mut restored: Vec<TextItem> = before
        .iter()
        .filter(|item| {
            let text = item.text.trim();
            !text.is_empty()
                && !surviving.contains(text)
                && widget_rects
                    .iter()
                    .any(|rect| rect_contains_center(rect, item))
        })
        .cloned()
        .collect();
    items.append(&mut restored);
}

fn rect_contains_center(rect: &RectF, item: &TextItem) -> bool {
    let cx = item.x + item.width / 2.0;
    let cy = item.y + item.height / 2.0;
    cx >= rect.left && cx <= rect.right && cy >= rect.top && cy <= rect.bottom
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ExtractionOutputOptions {
    pub continue_on_page_error: bool,
    pub extract_content_bounds: bool,
    pub extract_text_metadata: bool,
    pub extract_images: bool,
    pub extract_vector_graphics: bool,
    pub extract_annotations: bool,
    pub extract_form_fields: bool,
    pub extract_structure_tree: bool,
    pub emit_word_boxes: bool,
    /// Split items at a superscript / subscript run (a size step with a baseline shift), so
    /// markdown can mark it. Plain text keeps such runs in their word.
    pub split_scripts: bool,
    /// Keep native text hidden by rectangular clips (e.g. overflow in a fixed-height cell).
    pub keep_clipped_text: bool,
    /// Keep native typographic quotes and dashes instead of folding them to ASCII.
    pub preserve_punctuation: bool,
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value.as_ref().filter(|v| !v.is_empty()).cloned()
}

fn document_annotation(annotation: &pdfium::PdfAnnotation) -> DocumentAnnotation {
    DocumentAnnotation {
        subtype: annotation.subtype.clone(),
        // The pdfium layer keeps present-but-empty strings as `Some("")`; this
        // output has always omitted them.
        contents: non_empty(&annotation.contents),
        created: non_empty(&annotation.created),
        modified: non_empty(&annotation.modified),
        title: non_empty(&annotation.title),
        rect: annotation.rect.map(rect_from_pdfium),
        quadpoint_rects: annotation
            .quadpoint_rects
            .iter()
            .copied()
            .map(rect_from_pdfium)
            .collect(),
        uri: annotation.uri.clone(),
    }
}

fn structure_tree_element(
    element: pdfium::StructureElement,
    annotations_by_object: &std::collections::HashMap<i32, &pdfium::PdfAnnotation>,
) -> StructureTreeElement {
    let attributes = element
        .attributes
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                pdfium::StructureAttributeValue::Boolean(v) => StructureAttributeValue::Boolean(v),
                pdfium::StructureAttributeValue::Number(v) => StructureAttributeValue::Number(v),
                pdfium::StructureAttributeValue::String(v) => StructureAttributeValue::String(v),
            };
            (name, value)
        })
        .collect();
    StructureTreeElement {
        element_type: element.element_type,
        id: element.id,
        actual_text: element.actual_text,
        alt_text: element.alt_text,
        title: element.title,
        attributes,
        marked_content_ids: element.marked_content_ids,
        children: element
            .children
            .into_iter()
            .map(|child| structure_tree_element(child, annotations_by_object))
            .collect(),
        annotations: element
            .annotation_object_numbers
            .into_iter()
            .filter_map(|number| annotations_by_object.get(&number))
            .map(|annotation| document_annotation(annotation))
            .collect(),
    }
}

fn rect_from_pdfium(rect: RectF) -> Rect {
    Rect {
        x: rect.left,
        y: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    }
}

/// Assign hyperlink URIs to the words whose bbox center falls inside a link
/// annotation's rectangle. Both the boxes and the link rect are in viewport
/// space. First matching link wins.
///
/// A link annotation usually covers part of a text item: one word of a
/// sentence, or the end of one line and the start of the next. Words are
/// matched one by one, so only the covered words carry the link. An item whose
/// words all share one link (or none) gets it as `item.link`; an item whose
/// words differ is returned with its per-word links, and
/// `assign_text_decorations` splits it into `style_pieces`. An item without
/// word boxes (OCR text) is matched by its own center.
///
/// A link rect taller than `MULTILINE_DROP_FACTOR`× the height of the text it
/// covers is a multi-line annotation given to us as a single *union* box (no
/// per-line quad points). Its true anchor — which words on the intervening
/// lines are actually linked — is unrecoverable, so we drop it rather than
/// wrap a whole sentence in a misleading link. Well-formed multi-line links
/// expose quad points and arrive here as one single-line rect per line.
///
/// Returns, per item, the link of each of its words when they differ, and an
/// empty list otherwise.
fn assign_links(items: &mut [TextItem], links: &[PdfLink]) -> Vec<Vec<Option<String>>> {
    if links.is_empty() {
        return vec![Vec::new(); items.len()];
    }
    const MULTILINE_DROP_FACTOR: f32 = 1.8;
    let mut word_links: Vec<Vec<Option<String>>> =
        items.iter().map(|it| vec![None; it.words.len()]).collect();
    let holds = |r: &RectF, x: f32, y: f32, w: f32, h: f32| {
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom
    };
    for link in links {
        let r = &link.rect;
        // (item, word) pairs the link covers; `None` for an item without words.
        let mut covered: Vec<(usize, Option<usize>)> = Vec::new();
        let mut heights: Vec<f32> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            if it.words.is_empty() {
                if holds(r, it.x, it.y, it.width, it.height) {
                    covered.push((i, None));
                    heights.push(it.height);
                }
                continue;
            }
            for (w, word) in it.words.iter().enumerate() {
                if holds(r, word.x, word.y, word.width, word.height) {
                    covered.push((i, Some(w)));
                    heights.push(word.height);
                }
            }
        }
        if covered.is_empty() {
            continue;
        }
        heights.sort_by(f32::total_cmp);
        let median_h = heights[heights.len() / 2];
        if median_h > 0.0 && (r.bottom - r.top) > MULTILINE_DROP_FACTOR * median_h {
            continue;
        }
        for (i, word) in covered {
            let slot = match word {
                Some(w) => &mut word_links[i][w],
                None => &mut items[i].link,
            };
            if slot.is_none() {
                *slot = Some(link.uri.clone());
            }
        }
    }
    for (item, links) in items.iter_mut().zip(word_links.iter_mut()) {
        if let Some(first) = links.first()
            && links.iter().all(|link| link == first)
        {
            item.link = first.clone();
            links.clear();
        }
        if links.is_empty() {
            // Styled output renders an item's weight pieces, so they carry its link too.
            for piece in &mut item.style_pieces {
                piece.link = item.link.clone();
            }
        }
    }
    word_links
}

/// Max thickness (pt) for a stroke/rect to count as a strikethrough line.
const STRIKE_MAX_THICKNESS_PT: f32 = 2.0;
/// A strike line must horizontally cover at least this fraction of the item.
const STRIKE_MIN_COVER_FRACTION: f32 = 0.6;

/// Fast check for whether a page has any thin horizontal vector graphic that
/// could be an underline or strikethrough (so we only emit temporary word boxes
/// on pages that actually need partial-item decoration splitting).
fn has_thin_h_graphics(graphics: &[GraphicPrimitive]) -> bool {
    graphics.iter().any(|g| match g {
        GraphicPrimitive::Stroke {
            x1,
            y1,
            x2,
            y2,
            width,
            ..
        } => {
            let dy = (y1 - y2).abs();
            let dx = (x1 - x2).abs();
            dy <= STRIKE_MAX_THICKNESS_PT && *width <= STRIKE_MAX_THICKNESS_PT && dx > dy
        }
        GraphicPrimitive::Rect { bbox, .. } => {
            bbox.height <= STRIKE_MAX_THICKNESS_PT && bbox.width > bbox.height
        }
    })
}

/// Merge collinear touching/overlapping horizontal segments `(x0, x1, y)` within
/// 1 pt vertically and 2 pt horizontally (handles Word redlines split into
/// per-word or per-color pieces). The flag is whether any merged piece is
/// visible on a white page (see [`is_visible_line`]).
fn merge_h_segs(mut segs: Vec<(f32, f32, f32, bool)>) -> Vec<(f32, f32, f32, bool)> {
    if segs.len() <= 1 {
        return segs;
    }
    segs.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.total_cmp(&b.0)));
    let mut merged: Vec<(f32, f32, f32, bool)> = Vec::with_capacity(segs.len());
    let mut i = 0;
    while i < segs.len() {
        let y0 = segs[i].2;
        let mut j = i + 1;
        while j < segs.len() && (segs[j].2 - y0).abs() <= 1.0 {
            j += 1;
        }
        let row = &mut segs[i..j];
        row.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur = row[0];
        for &(x0, x1, y, visible) in &row[1..] {
            if x0 <= cur.1 + 2.0 {
                cur.1 = cur.1.max(x1);
                cur.2 = (cur.2 + y) * 0.5;
                cur.3 |= visible;
            } else {
                merged.push(cur);
                cur = (x0, x1, y, visible);
            }
        }
        merged.push(cur);
        i = j;
    }
    merged
}

/// Whether a line in ARGB hex colour `color` shows on a white page: not fully
/// transparent and not pure white. Unknown colours count as visible. PDF
/// editors that replace text paint a white box over the old text, often with
/// a white hairline border whose bottom edge runs along the new text's
/// baseline (#717); such a line only decorates white text.
fn is_visible_line(color: Option<&String>) -> bool {
    match color.map(String::as_str) {
        Some(c) if c.len() == 8 => !(c.starts_with("00") || c[2..].eq_ignore_ascii_case("ffffff")),
        _ => true,
    }
}

/// Whether a text item is drawn in white, so an invisible-on-white line can
/// still decorate it (white text on a dark banner).
fn item_is_white(item: &TextItem) -> bool {
    !is_visible_line(item.fill_color.as_ref())
}

fn collect_strike_segs(graphics: &[GraphicPrimitive]) -> Vec<(f32, f32, f32, bool)> {
    let mut segs = Vec::new();
    for g in graphics {
        match g {
            GraphicPrimitive::Stroke {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                ..
            } => {
                let dy = (y1 - y2).abs();
                let dx = (x1 - x2).abs();
                if dy <= STRIKE_MAX_THICKNESS_PT && *width <= STRIKE_MAX_THICKNESS_PT && dx > dy {
                    segs.push((
                        x1.min(*x2),
                        x1.max(*x2),
                        (y1 + y2) * 0.5,
                        is_visible_line(color.as_ref()),
                    ));
                }
            }
            GraphicPrimitive::Rect { bbox, fill, .. } => {
                if bbox.height <= STRIKE_MAX_THICKNESS_PT && bbox.width > bbox.height {
                    segs.push((
                        bbox.x,
                        bbox.x + bbox.width,
                        bbox.y + bbox.height * 0.5,
                        is_visible_line(fill.as_ref()),
                    ));
                }
            }
        }
    }
    merge_h_segs(segs)
}

fn collect_underline_segs(graphics: &[GraphicPrimitive]) -> Vec<(f32, f32, f32, bool)> {
    let mut segs = Vec::new();
    for g in graphics {
        match g {
            GraphicPrimitive::Stroke {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                ..
            } => {
                let (dx, dy) = ((x1 - x2).abs(), (y1 - y2).abs());
                if dy <= STRIKE_MAX_THICKNESS_PT
                    && *width <= STRIKE_MAX_THICKNESS_PT
                    && dx > 4.0 * dy.max(0.1)
                {
                    segs.push((
                        x1.min(*x2),
                        x1.max(*x2),
                        (y1 + y2) * 0.5,
                        is_visible_line(color.as_ref()),
                    ));
                }
            }
            GraphicPrimitive::Rect { bbox, fill, .. } => {
                if bbox.height <= STRIKE_MAX_THICKNESS_PT && bbox.width > 4.0 * bbox.height.max(0.1)
                {
                    segs.push((
                        bbox.x,
                        bbox.x + bbox.width,
                        bbox.y + bbox.height * 0.5,
                        is_visible_line(fill.as_ref()),
                    ));
                }
            }
        }
    }
    merge_h_segs(segs)
}

/// Mark strikethrough and underline decorations on `items`, splitting partially
/// covered items into `style_pieces` using their per-word boxes so partial-line
/// underlines/redlines render only the decorated words. `word_links` are the
/// per-word links `assign_links` left for items whose words differ; those items
/// are split the same way, so a link wraps only the words it covers.
fn assign_text_decorations(
    items: &mut [TextItem],
    graphics: &[GraphicPrimitive],
    word_links: &[Vec<Option<String>>],
) {
    let strike_segs = collect_strike_segs(graphics);
    let ul_segs = collect_underline_segs(graphics);
    let mixed_links = word_links.iter().any(|links| !links.is_empty());
    if strike_segs.is_empty() && ul_segs.is_empty() && !mixed_links {
        return;
    }

    let mut word_flags: Vec<Vec<(bool, bool)>> = items
        .iter()
        .map(|it| vec![(it.strike, it.underline); it.words.len()])
        .collect();

    // 1. Strikethrough
    for (idx, item) in items.iter_mut().enumerate() {
        if item.math || item.width <= 0.0 || item.height <= 0.0 || item.text.trim().is_empty() {
            continue;
        }
        let band_top = item.y + item.height * 0.20;
        let band_bot = item.y + item.height * 0.65;
        let (ix0, ix1) = (item.x, item.x + item.width);
        let white_item = item_is_white(item);
        for &(sx0, sx1, sy, visible) in &strike_segs {
            if !(visible || white_item)
                || sy < band_top
                || sy > band_bot
                || sx1 <= ix0
                || sx0 >= ix1
            {
                continue;
            }
            let overlap = (ix1.min(sx1) - ix0.max(sx0)).max(0.0);
            if overlap >= item.width * STRIKE_MIN_COVER_FRACTION {
                item.strike = true;
                for wf in &mut word_flags[idx] {
                    wf.0 = true;
                }
            } else if !item.words.is_empty() {
                for (wi, w) in item.words.iter().enumerate() {
                    if w.width <= 0.0 {
                        continue;
                    }
                    let wov = ((w.x + w.width).min(sx1) - w.x.max(sx0)).max(0.0);
                    if wov >= w.width * STRIKE_MIN_COVER_FRACTION {
                        word_flags[idx][wi].0 = true;
                    }
                }
            }
        }
    }

    // 2. Underline (judged per line with the 70% coverage guard)
    for &(sx0, sx1, sy, visible) in &ul_segs {
        let len = sx1 - sx0;
        if len < 2.0 {
            continue;
        }
        let on: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                !it.math
                    && (visible || item_is_white(it))
                    && it.width > 0.0
                    && it.height > 0.0
                    && it.rotation.rem_euclid(360.0) < 1.0
                    && !it.text.trim().is_empty()
                    && sy >= it.y + it.height * 0.80
                    && sy <= it.y + it.height + (it.height * 0.25).max(2.0)
                    && it.x < sx1
                    && it.x + it.width > sx0
            })
            .map(|(i, _)| i)
            .collect();
        if on.is_empty() {
            continue;
        }
        let mut spans: Vec<(f32, f32)> = on
            .iter()
            .map(|&i| (items[i].x.max(sx0), (items[i].x + items[i].width).min(sx1)))
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut covered, mut reach) = (0.0f32, f32::NEG_INFINITY);
        for (a, b) in spans {
            let a = a.max(reach);
            if b > a {
                covered += b - a;
            }
            reach = reach.max(b);
        }
        if covered < len * 0.7 {
            continue;
        }
        for i in on {
            let it = &mut items[i];
            let overlap = ((it.x + it.width).min(sx1) - it.x.max(sx0)).max(0.0);
            if overlap >= it.width * 0.5 {
                it.underline = true;
                for wf in &mut word_flags[i] {
                    wf.1 = true;
                }
            } else if !it.words.is_empty() {
                for (wi, w) in it.words.iter().enumerate() {
                    if w.width <= 0.0 {
                        continue;
                    }
                    let wov = ((w.x + w.width).min(sx1) - w.x.max(sx0)).max(0.0);
                    if wov >= w.width * 0.5 {
                        word_flags[i][wi].1 = true;
                    }
                }
            }
        }
    }

    // 3. Materialize `style_pieces` for items with mixed per-word strike/underline
    //    or links
    for (idx, item) in items.iter_mut().enumerate() {
        let wf = &word_flags[idx];
        let links = word_links.get(idx).filter(|links| links.len() == wf.len());
        let link_of = |wi: usize| links.and_then(|links| links[wi].as_deref());
        if !item.style_pieces.is_empty() {
            // Weight pieces: split each further where its words' decorations or links change.
            let styles: Vec<WordStyle> = (0..wf.len())
                .map(|wi| match links {
                    Some(_) => (wf[wi], link_of(wi)),
                    None => (wf[wi], item.link.as_deref()),
                })
                .collect();
            let pieces = std::mem::take(&mut item.style_pieces);
            for piece in pieces {
                item.style_pieces
                    .extend(decorate_weight_piece(piece, &item.words, &styles, item));
            }
            continue;
        }
        if wf.is_empty() {
            continue;
        }
        let first = wf[0];
        if links.is_none() && wf.iter().all(|&f| f == first) {
            item.strike = first.0;
            item.underline = first.1;
            continue;
        }
        let mut pieces = Vec::new();
        let mut wi = 0;
        while wi < wf.len() {
            let (s, u) = wf[wi];
            let link = link_of(wi);
            let mut wj = wi + 1;
            while wj < wf.len() && wf[wj] == (s, u) && link_of(wj) == link {
                wj += 1;
            }
            let mut text = String::new();
            let mut x0 = f32::INFINITY;
            let mut x1 = f32::NEG_INFINITY;
            for w in &item.words[wi..wj] {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&w.text);
                x0 = x0.min(w.x);
                x1 = x1.max(w.x + w.width);
            }
            let mut piece = item.clone();
            piece.text = text;
            piece.x = x0;
            piece.width = (x1 - x0).max(0.0);
            piece.strike = s;
            piece.underline = u;
            if links.is_some() {
                piece.link = link.map(str::to_owned);
            }
            piece.style_pieces = Vec::new();
            piece.words = Vec::new();
            pieces.push(piece);
            wi = wj;
        }
        item.strike = false;
        item.underline = false;
        item.style_pieces = pieces;
    }
}

/// A word's strike / underline flags and link: the pieces of a styled item split where it changes.
type WordStyle<'a> = ((bool, bool), Option<&'a str>);

/// A weight piece with the strike / underline and link of the item's words inside it, split
/// where they change. A piece whose words reach past its edges (a weight switch inside a word)
/// takes its words' majority instead.
fn decorate_weight_piece(
    mut piece: TextItem,
    words: &[WordBox],
    styles: &[WordStyle],
    item: &TextItem,
) -> Vec<TextItem> {
    let (x0, x1) = (piece.x, piece.x + piece.width);
    let inside: Vec<(&WordBox, WordStyle)> = words
        .iter()
        .zip(styles.iter().copied())
        .filter(|(w, _)| (x0..=x1).contains(&(w.x + w.width * 0.5)))
        .collect();
    let Some(&(_, first)) = inside.first() else {
        piece.strike = item.strike;
        piece.underline = item.underline;
        piece.link = item.link.clone();
        return vec![piece];
    };
    let whole = inside
        .iter()
        .all(|(w, _)| w.x >= x0 - 0.5 && w.x + w.width <= x1 + 0.5)
        && inside
            .iter()
            .map(|(w, _)| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            == piece.text;
    if !whole || inside.iter().all(|&(_, s)| s == first) {
        let n = inside.len();
        let majority = |count: usize| count * 2 > n;
        piece.strike = majority(inside.iter().filter(|(_, s)| s.0.0).count());
        piece.underline = majority(inside.iter().filter(|(_, s)| s.0.1).count());
        piece.link = inside
            .iter()
            .filter_map(|(_, s)| s.1)
            .find(|&link| majority(inside.iter().filter(|(_, s)| s.1 == Some(link)).count()))
            .map(str::to_owned);
        return vec![piece];
    }
    let mut out: Vec<TextItem> = Vec::new();
    for group in inside.chunk_by(|a, b| a.1 == b.1) {
        let text = group
            .iter()
            .map(|(w, _)| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let left = group.iter().map(|(w, _)| w.x).fold(f32::INFINITY, f32::min);
        let right = group
            .iter()
            .map(|(w, _)| w.x + w.width)
            .fold(f32::NEG_INFINITY, f32::max);
        let mut sub = piece.clone();
        sub.text = text;
        sub.x = left;
        sub.width = (right - left).max(0.0);
        ((sub.strike, sub.underline), sub.link) = (group[0].1.0, group[0].1.1.map(str::to_owned));
        out.push(sub);
    }
    out
}

/// Mark text items whose vertical *middle* band is crossed by a thin horizontal
/// line (a strikethrough). The line may be drawn as a `Stroke` or as a thin
/// filled `Rect`. Underlines (near the baseline) and overlines (near the top)
/// are excluded by the band check; table rules / HRs almost never pass through
/// the middle of a glyph run, and the per-item width-coverage gate keeps long
/// dividers from tagging incidental text they happen to cross.
#[cfg(test)]
fn assign_strikethrough(items: &mut [TextItem], graphics: &[GraphicPrimitive]) {
    let segs = collect_strike_segs(graphics);
    if segs.is_empty() {
        return;
    }
    for item in items.iter_mut() {
        if item.math || item.width <= 0.0 || item.height <= 0.0 || item.text.trim().is_empty() {
            continue;
        }
        let band_top = item.y + item.height * 0.20;
        let band_bot = item.y + item.height * 0.65;
        let (ix0, ix1) = (item.x, item.x + item.width);
        for &(sx0, sx1, sy, _) in &segs {
            if sy < band_top || sy > band_bot {
                continue;
            }
            let overlap = (ix1.min(sx1) - ix0.max(sx0)).max(0.0);
            if overlap >= item.width * STRIKE_MIN_COVER_FRACTION {
                item.strike = true;
                break;
            }
        }
    }
}

/// Walk the document outline (bookmarks). Returns entries in pre-order.
/// Empty when the PDF has no outline.
pub(crate) fn extract_outline(document: &Document) -> Vec<OutlineTarget> {
    document
        .outline()
        .into_iter()
        .filter_map(|e| {
            Some(OutlineTarget {
                level: e.level,
                title: e.title,
                page_index: e.page_index?,
                y_pdf: e.y,
            })
        })
        .collect()
}

/// Walk the page's structure tree (tagged PDFs). Returns nodes in pre-order;
/// empty when the page is untagged.
fn extract_page_struct_nodes(page: &Page, view_box: &RectF) -> Vec<StructNode> {
    page.struct_tree(view_box)
        .into_iter()
        .map(|n| StructNode {
            role: n.role,
            mcids: n.mcids,
            bbox: n.bbox.map(|b| Rect {
                x: b.left,
                y: b.top,
                width: b.right - b.left,
                height: b.bottom - b.top,
            }),
            alt_text: n.alt_text,
        })
        .collect()
}

/// Extract raw text items and print each page as a JSON-line object to stdout.
pub fn extract(pdf_path: &str, page_num: Option<u32>) -> Result<(), LiteParseError> {
    let target_pages: Option<Vec<u32>> = page_num.map(|p| vec![p]);
    let pages = extract_pages_from_input(
        &PdfInput::Path(pdf_path.to_string()),
        target_pages.as_deref(),
        usize::MAX,
        None,
    )?;
    for page in &pages {
        println!("{}", serde_json::to_string(page)?);
    }
    Ok(())
}

/// Check if the page has any visible (non-render-mode-3) printable characters.
/// Used to decide whether to skip invisible text or use it (OCR text layers).
/// Determine whether invisible (render mode 3) characters should be skipped.
///
/// Returns true only when the page has a clear mix of visible and invisible
/// text with the visible portion dominating — this indicates the invisible
/// text is likely a redundant OCR layer over a native-text PDF.
///
/// When invisible text is the majority, or the only text on the page,
/// returns false so we keep it (it IS the content, e.g. scanned PDFs with
/// an OCR text layer and no native text).
fn should_skip_invisible(text_page: &TextPage, char_count: i32) -> bool {
    let mut visible = 0u32;
    let mut invisible = 0u32;

    for i in 0..char_count {
        let Some(ch) = text_page.char_at(i) else {
            continue;
        };
        let unicode = ch.unicode();
        if unicode == 0 || unicode == 0xFFFE || unicode == 0xFFFF {
            continue;
        }
        if let Some(c) = char::from_u32(unicode)
            && (c.is_whitespace() || c.is_control())
        {
            continue;
        }
        if ch.is_generated() {
            continue;
        }
        if ch.text_render_mode() == Some(3) {
            invisible += 1;
        } else {
            visible += 1;
        }
    }

    // Only skip invisible text when visible text clearly dominates.
    // If invisible text is a significant portion (>30% of all text),
    // keep it — the page likely has mixed content where both matter.
    if visible == 0 {
        return false; // All invisible → keep it
    }
    if invisible == 0 {
        return false; // No invisible text to skip
    }
    let total = visible + invisible;
    let invisible_ratio = invisible as f64 / total as f64;
    invisible_ratio < 0.3
}

/// Minimum image extent (in PDF points) below which we ignore the image
/// object. Filters out hairline rasterized rules, icons embedded in glyphs,
/// and other sub-25pt fragments that would otherwise pollute the figure
/// stream. Matches the threshold used by `ocr_merge::has_images`.
const IMAGE_MIN_SIZE_PT: f32 = 25.0;

/// Max fraction of the page each axis can cover. Drops full-page background
/// images (scanned pages, watermarks).
const IMAGE_MAX_COVERAGE: f32 = 0.9;

/// Whether an image of `width` x `height` covers a `page_width` x
/// `page_height` page on both axes, as a background or a scan does. Both sizes
/// in the same (viewport) space.
pub(crate) fn covers_page(width: f32, height: f32, page_width: f32, page_height: f32) -> bool {
    width > page_width * IMAGE_MAX_COVERAGE && height > page_height * IMAGE_MAX_COVERAGE
}

/// Extract every image referenced in `refs`, preserving valid JPEG streams and
/// rendering other images to PNG. Returns one `ExtractedImage` per ref. Used
/// when embedded-image extraction is explicitly enabled. Failures for
/// individual images are counted but do not fail the whole parse.
struct CachedImage {
    raw_bytes: Vec<u8>,
    id: String,
    /// Source page of the canonical render; lets a failed page's inserts be
    /// rolled back so later duplicates never reference a dropped image id.
    page: u32,
    format: String,
    bytes: std::sync::Arc<Vec<u8>>,
}

/// Dedup key: hash of the source stream plus the metadata that affects
/// decoding. The hash only prefilters; the full raw bytes are still compared
/// on lookup within the matching bucket.
#[derive(PartialEq, Eq, Hash)]
struct CacheKey {
    raw_hash: u64,
    width: u32,
    height: u32,
    bits_per_pixel: u32,
    colorspace: i32,
}

#[derive(Default)]
pub(crate) struct ImageCache {
    entries: std::collections::HashMap<CacheKey, Vec<CachedImage>>,
}

impl ImageCache {
    fn key(r: &ImageRef, raw_bytes: &[u8]) -> CacheKey {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        raw_bytes.hash(&mut hasher);
        CacheKey {
            raw_hash: hasher.finish(),
            width: r.pixel_width,
            height: r.pixel_height,
            bits_per_pixel: r.bits_per_pixel,
            colorspace: r.colorspace,
        }
    }

    fn get(&self, r: &ImageRef, raw_bytes: &[u8]) -> Option<&CachedImage> {
        self.entries
            .get(&Self::key(r, raw_bytes))?
            .iter()
            .find(|entry| entry.raw_bytes == *raw_bytes)
    }

    fn insert(&mut self, r: &ImageRef, entry: CachedImage) {
        self.entries
            .entry(Self::key(r, &entry.raw_bytes))
            .or_default()
            .push(entry);
    }

    /// Drop every entry rendered from `page_number`. Called when that page
    /// fails after its images were cached, so a later duplicate can't resolve
    /// to a canonical image that was rolled back out of the output.
    fn remove_page(&mut self, page_number: u32) {
        self.entries.retain(|_, bucket| {
            bucket.retain(|entry| entry.page != page_number);
            !bucket.is_empty()
        });
    }
}

pub(crate) struct RenderedImages {
    pub images: Vec<ExtractedImage>,
    pub error_count: u32,
}

fn render_page_images(
    page: &Page,
    page_number: u32,
    refs: &[ImageRef],
    cache: &mut ImageCache,
) -> RenderedImages {
    let mut out = Vec::with_capacity(refs.len());
    let mut error_count = 0;
    for r in refs {
        if let Some(raw_bytes) = r.raw_bytes.as_ref()
            && let Some(cached) = cache.get(r, raw_bytes)
        {
            out.push(ExtractedImage {
                id: r.id.clone(),
                name: format!("img_{}.{}", r.id, cached.format),
                path: None,
                page: page_number,
                bbox: r.bbox.clone(),
                width: r.pixel_width,
                height: r.pixel_height,
                rotation: r.rotation,
                format: cached.format.clone(),
                duplicate_of: Some(cached.id.clone()),
                bytes: std::sync::Arc::clone(&cached.bytes),
            });
            continue;
        }

        let encoded = if let Some(jpeg) = r.jpeg_bytes.clone() {
            Ok(("jpg".to_string(), jpeg))
        } else {
            let bmp = match page.render_image_object(r.obj_index) {
                Ok(b) => b,
                Err(_) => {
                    error_count += 1;
                    continue;
                }
            };
            let w = bmp.width().max(0) as u32;
            let h = bmp.height().max(0) as u32;
            if w == 0 || h == 0 {
                error_count += 1;
                continue;
            }
            let rgba = bmp.to_rgba();
            encode_png(&rgba, w, h).map(|png| ("png".to_string(), png))
        };
        let (format, bytes) = match encoded {
            Ok(value) => value,
            Err(_) => {
                error_count += 1;
                continue;
            }
        };
        let bytes = std::sync::Arc::new(bytes);
        out.push(ExtractedImage {
            id: r.id.clone(),
            name: format!("img_{}.{}", r.id, format),
            path: None,
            page: page_number,
            bbox: r.bbox.clone(),
            width: r.pixel_width,
            height: r.pixel_height,
            rotation: r.rotation,
            format: format.clone(),
            duplicate_of: None,
            bytes: std::sync::Arc::clone(&bytes),
        });
        if let Some(raw_bytes) = r.raw_bytes.clone() {
            cache.insert(
                r,
                CachedImage {
                    raw_bytes,
                    id: r.id.clone(),
                    page: page_number,
                    format,
                    bytes,
                },
            );
        }
    }
    RenderedImages {
        images: out,
        error_count,
    }
}

/// Encode RGBA pixel bytes to PNG. Used by both the image-embed path and the
/// `render` module (page rasterization / screenshots).
pub(crate) fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, LiteParseError> {
    let mut png_buf = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png_buf);
    encoder.write_image(rgba, width, height, image::ColorType::Rgba8.into())?;
    Ok(png_buf)
}

/// Encode tightly-packed pixel bytes to PNG, inferring the color type from the
/// buffer length: 1 byte/px (grayscale), 3 (RGB), or 4 (RGBA). The OCR render
/// pipeline produces the first two (`RenderedPage::pixels`); the wasm OCR
/// bridge uses this to hand PNG bytes to the JS `recognize` callback.
pub fn encode_pixels_png(
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<u8>, LiteParseError> {
    let px = width as usize * height as usize;
    let color = if px > 0 && pixels.len() == px {
        image::ExtendedColorType::L8
    } else if px > 0 && pixels.len() == px * 3 {
        image::ExtendedColorType::Rgb8
    } else if px > 0 && pixels.len() == px * 4 {
        image::ExtendedColorType::Rgba8
    } else {
        return Err(LiteParseError::Other(format!(
            "pixel buffer length {} does not match {width}x{height} at 1/3/4 bytes per pixel",
            pixels.len()
        )));
    };
    let mut png_buf = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png_buf);
    encoder.write_image(pixels, width, height, color)?;
    Ok(png_buf)
}

/// Walk image objects on a page and return a stable per-page `ImageRef` for
/// each one. `obj_index` is the index among image-typed page objects (not all
/// page objects), so a later embed pass can pull pixel bytes via
/// `Page::render_image_object`. IDs are scoped to the page number so they
/// remain stable across runs.
struct ExtractedImageRefs {
    refs: Vec<ImageRef>,
    error_count: u32,
}

/// Whether the page's text layer holds any visible character.
fn page_has_text(page: &Page) -> bool {
    page.text().is_ok_and(|text| {
        text.chars().any(|c| {
            char::from_u32(c.unicode()).is_some_and(|c| !c.is_whitespace() && !c.is_control())
        })
    })
}

/// The page's images, `page_size` its viewport size. A page-sized image (see
/// [`covers_page`]) is a background or the scan behind the page's own text and
/// is left out; on a page with no text of its own (one image per page, a scan
/// without a text layer) it is all the page shows, and kept. Markdown never
/// places one either way (see `classify`).
fn extract_page_image_refs(
    page: &Page,
    page_number: u32,
    page_size: (f32, f32),
    include_data: bool,
) -> ExtractedImageRefs {
    // Measured by what their clips leave visible: a photo cropped by a clip
    // reports its whole picture's bounds, which can run off the page.
    let clips = crate::text_clip::image_clips(page);
    let mut extracted =
        page.image_objects_clipped(IMAGE_MIN_SIZE_PT, f32::INFINITY, include_data, &clips);
    let page_sized =
        |b: &pdfium::ImageBounds| covers_page(b.width, b.height, page_size.0, page_size.1);
    // The text layer is read only for a page that has such an image.
    if extracted.images.iter().any(|i| page_sized(&i.bounds)) && page_has_text(page) {
        extracted.images.retain(|i| !page_sized(&i.bounds));
    }
    let refs = extracted
        .images
        .into_iter()
        .enumerate()
        .map(|(i, image)| ImageRef {
            // 1-based image number to match the platform extractor's
            // `img_p%d_%d` naming (C `imageNum` starts at 1).
            id: format!("p{}_{}", page_number, i + 1),
            bbox: Rect {
                x: image.bounds.x,
                y: image.bounds.y,
                width: image.bounds.width,
                height: image.bounds.height,
            },
            obj_index: image.object_index,
            format: if image.jpeg_bytes.is_some() {
                "jpg".to_string()
            } else {
                "png".to_string()
            },
            pixel_width: image.pixel_width,
            pixel_height: image.pixel_height,
            rotation: image.rotation,
            jpeg_bytes: image.jpeg_bytes,
            raw_bytes: image.raw_bytes,
            bits_per_pixel: image.bits_per_pixel,
            colorspace: image.colorspace,
        })
        .collect();
    ExtractedImageRefs {
        refs,
        error_count: extracted.error_count,
    }
}

/// Extract simplified vector graphics from a page. We keep only what the
/// markdown layout pass cares about:
///   - filled paths → a single bounding `Rect` (covers cell backgrounds /
///     code-block fills / banner fills regardless of internal complexity);
///   - stroked paths → one `Stroke` per `LineTo` between consecutive points,
///     plus the implicit closing stroke when a subpath has its close flag set.
///
/// BezierTo segments don't emit strokes (we just advance the current point so
/// later LineTos start from the right place).
fn extract_layout_graphics(paths: &[PathObject]) -> Vec<GraphicPrimitive> {
    let mut out = Vec::new();

    for path in paths {
        // Filled paths: emit one Rect for the full bbox. Cheap signal for
        // cell backgrounds / figure clusters / code-block fills.
        if path.is_filled {
            out.push(GraphicPrimitive::Rect {
                bbox: rectf_to_rect(&path.bbox),
                fill: path.fill_color.as_ref().map(color_to_argb_hex),
                // a fill-only path still carries the graphics state's stroke colour (black by
                // default); recorded as a stroke, every white per-line cell background in a Word
                // table read as a bordered box and cut one tall row into one row per line
                stroke: path
                    .is_stroked
                    .then(|| path.stroke_color.as_ref().map(color_to_argb_hex))
                    .flatten(),
            });
        }

        if !path.is_stroked {
            continue;
        }

        // Stroked paths: walk segments and emit one Stroke per LineTo.
        let color = path.stroke_color.as_ref().map(color_to_argb_hex);
        let mut current: Option<(f32, f32)> = None;
        let mut subpath_start: Option<(f32, f32)> = None;

        for seg in &path.segments {
            match seg.kind {
                SegmentKind::MoveTo => {
                    current = Some((seg.x, seg.y));
                    subpath_start = Some((seg.x, seg.y));
                }
                SegmentKind::LineTo => {
                    if let Some((px, py)) = current {
                        out.push(GraphicPrimitive::Stroke {
                            x1: px,
                            y1: py,
                            x2: seg.x,
                            y2: seg.y,
                            color: color.clone(),
                            width: path.stroke_width,
                        });
                    }
                    current = Some((seg.x, seg.y));
                    if seg.close
                        && let (Some((cx, cy)), Some((sx, sy))) = (current, subpath_start)
                        && (cx - sx).hypot(cy - sy) > 0.01
                    {
                        out.push(GraphicPrimitive::Stroke {
                            x1: cx,
                            y1: cy,
                            x2: sx,
                            y2: sy,
                            color: color.clone(),
                            width: path.stroke_width,
                        });
                    }
                }
                SegmentKind::BezierTo => {
                    // Don't synthesize a stroke for a curve; just advance.
                    current = Some((seg.x, seg.y));
                }
            }
        }
    }

    out
}

const PATH_EPSILON: f32 = 0.001;
const LINE_AXIS_TOLERANCE: f32 = 1.0;

#[derive(Clone)]
struct LineCandidate {
    line: VectorLine,
    shape_index: usize,
}

fn build_vector_graphics(paths: &[PathObject], content_bounds: Option<&Rect>) -> VectorGraphics {
    let painted: Vec<(usize, &PathObject)> = paths
        .iter()
        .enumerate()
        .filter(|(_, path)| path.is_stroked || path.is_filled)
        .collect();
    let white_fill = compute_white_fill_flags(&painted, content_bounds);
    let raw_shapes: Vec<VectorShape> = painted
        .iter()
        .map(|(_, path)| VectorShape {
            bbox: rectf_to_rect(&path.bbox),
            stroke: path.is_stroked,
            stroke_color: path
                .is_stroked
                .then(|| path.stroke_color.as_ref().map(color_to_argb_hex))
                .flatten(),
            fill: path.is_filled,
            fill_color: path
                .is_filled
                .then(|| path.fill_color.as_ref().map(color_to_argb_hex))
                .flatten(),
            has_curve: path
                .segments
                .iter()
                .any(|s| s.kind == SegmentKind::BezierTo),
        })
        .collect();

    // LlamaParse collapses consecutively drawn, same-color solid fills when
    // one contains the other. Preserve order: an intervening paint operation
    // stops merging.
    let mut keep = vec![true; raw_shapes.len()];
    for i in 0..raw_shapes.len().saturating_sub(1) {
        if !keep[i] || !mergeable_shape(&raw_shapes[i]) {
            continue;
        }
        for j in i + 1..raw_shapes.len() {
            if !keep[j] {
                continue;
            }
            if !mergeable_shape(&raw_shapes[j])
                || raw_shapes[i].fill_color != raw_shapes[j].fill_color
            {
                break;
            }
            if rect_contains(&raw_shapes[i].bbox, &raw_shapes[j].bbox) {
                keep[j] = false;
            } else if rect_contains(&raw_shapes[j].bbox, &raw_shapes[i].bbox) {
                keep[i] = false;
            } else {
                break;
            }
        }
    }
    let shapes = raw_shapes
        .iter()
        .cloned()
        .zip(keep.iter().copied())
        .filter_map(|(shape, retained)| retained.then_some(shape))
        .collect();

    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    for (shape_index, (_, path)) in painted.iter().enumerate() {
        if white_fill[shape_index] {
            continue;
        }
        let mut current = None;
        for segment in &path.segments {
            match segment.kind {
                SegmentKind::MoveTo => current = Some((segment.x, segment.y)),
                SegmentKind::BezierTo => current = Some((segment.x, segment.y)),
                SegmentKind::LineTo => {
                    if let Some(from) = current {
                        push_axis_line(
                            path,
                            shape_index,
                            from,
                            (segment.x, segment.y),
                            &mut horizontal,
                            &mut vertical,
                        );
                    }
                    current = Some((segment.x, segment.y));
                }
            }
        }
    }
    horizontal.sort_by(|a: &LineCandidate, b| {
        a.line
            .y1
            .total_cmp(&b.line.y1)
            .then(a.line.x1.total_cmp(&b.line.x1))
    });
    vertical.sort_by(|a: &LineCandidate, b| {
        a.line
            .x1
            .total_cmp(&b.line.x1)
            .then(a.line.y1.total_cmp(&b.line.y1))
    });
    let mut lines = merge_axis_lines(horizontal, true, &raw_shapes, &keep);
    lines.extend(merge_axis_lines(vertical, false, &raw_shapes, &keep));
    // Figure regions are found later, with the page's text, during projection.
    VectorGraphics {
        shapes,
        lines,
        figures: Vec::new(),
    }
}

/// Port of the LlamaParse extract binary's `PATH_FLAGS_WHITE_FILL` heuristic.
/// An unstroked solid-white fill is background paint when it is aligned to
/// the page's content margin, or when it is drawn immediately after and
/// overlapping another white-filled area (pdf writers often paint the
/// background left-to-right, top-to-bottom as a run of adjacent fills).
/// Flagged shapes keep their bbox in `shapes` (still useful for chart /
/// spreadsheet layout detection) but contribute no line segments, which
/// would otherwise create false positives in outlined-table detection.
fn compute_white_fill_flags(
    painted: &[(usize, &PathObject)],
    content_bounds: Option<&Rect>,
) -> Vec<bool> {
    const LINE_DELTA_THRESHOLD: f32 = 1.0;
    let mut flags = vec![false; painted.len()];
    let Some(content) = content_bounds else {
        return flags;
    };
    for i in 0..painted.len() {
        let (path_index, path) = painted[i];
        if path.is_stroked || !path.is_filled {
            continue;
        }
        let Some(fill) = path.fill_color.as_ref() else {
            continue;
        };
        if fill.r != 0xff || fill.g != 0xff || fill.b != 0xff {
            continue;
        }
        let bounds = &path.bbox;
        let margin_aligned = (bounds.left - content.x).abs() < LINE_DELTA_THRESHOLD
            || (bounds.top - content.y).abs() < LINE_DELTA_THRESHOLD
            || (bounds.right - (content.x + content.width)).abs() < LINE_DELTA_THRESHOLD
            || (bounds.bottom - (content.y + content.height)).abs() < LINE_DELTA_THRESHOLD;
        if margin_aligned {
            flags[i] = true;
        } else if i > 0 {
            // Consecutively drawn (adjacent path-object indices; the C
            // implementation additionally requires the same parent object,
            // which the flattened path list approximates) and overlapping a
            // white area extends the blank space.
            let (prev_index, prev) = painted[i - 1];
            if flags[i - 1] && path_index == prev_index + 1 && rects_overlap(&prev.bbox, bounds) {
                flags[i] = true;
            }
        }
    }
    flags
}

/// Bbox overlap with the extract binary's `PDF_POINT_EQUAL_THRESHOLD`
/// slack, in y-down viewport coords (`top <= bottom`).
fn rects_overlap(a: &pdfium::RectF, b: &pdfium::RectF) -> bool {
    !(a.left - PATH_EPSILON > b.right
        || a.right + PATH_EPSILON < b.left
        || a.top - PATH_EPSILON > b.bottom
        || a.bottom + PATH_EPSILON < b.top)
}

fn mergeable_shape(s: &VectorShape) -> bool {
    s.fill && !s.stroke && s.fill_color.is_some()
}
fn rect_contains(a: &Rect, b: &Rect) -> bool {
    a.x - PATH_EPSILON <= b.x + PATH_EPSILON
        && a.y - PATH_EPSILON <= b.y + PATH_EPSILON
        && a.x + a.width + PATH_EPSILON >= b.x + b.width - PATH_EPSILON
        && a.y + a.height + PATH_EPSILON >= b.y + b.height - PATH_EPSILON
}

fn push_axis_line(
    path: &PathObject,
    shape_index: usize,
    a: (f32, f32),
    b: (f32, f32),
    h: &mut Vec<LineCandidate>,
    v: &mut Vec<LineCandidate>,
) {
    let (mut x1, mut y1, mut x2, mut y2) = (a.0, a.1, b.0, b.1);
    let target = if (y2 - y1).abs() < LINE_AXIS_TOLERANCE {
        if x2 < x1 {
            std::mem::swap(&mut x1, &mut x2);
        }
        &mut *h
    } else if (x2 - x1).abs() < LINE_AXIS_TOLERANCE {
        if y2 < y1 {
            std::mem::swap(&mut y1, &mut y2);
        }
        &mut *v
    } else {
        return;
    };
    target.push(LineCandidate {
        shape_index,
        line: VectorLine {
            x1,
            y1,
            x2,
            y2,
            stroke: path.is_stroked,
            stroke_width: path.is_stroked.then_some(path.stroke_width),
            stroke_color: path
                .is_stroked
                .then(|| path.stroke_color.as_ref().map(color_to_argb_hex))
                .flatten(),
            fill: path.is_filled,
            fill_color: path
                .is_filled
                .then(|| path.fill_color.as_ref().map(color_to_argb_hex))
                .flatten(),
        },
    });
}

fn merge_axis_lines(
    mut candidates: Vec<LineCandidate>,
    horizontal: bool,
    shapes: &[VectorShape],
    shape_retained: &[bool],
) -> Vec<VectorLine> {
    let mut retained = vec![true; candidates.len()];
    for i in 0..candidates.len() {
        if !retained[i]
            || is_merged_shape_boundary(&candidates[i], horizontal, shapes, shape_retained)
        {
            retained[i] = false;
            continue;
        }
        for j in i + 1..candidates.len() {
            let same_axis = if horizontal {
                (candidates[i].line.y1 - candidates[j].line.y1).abs() < PATH_EPSILON
            } else {
                (candidates[i].line.x1 - candidates[j].line.x1).abs() < PATH_EPSILON
            };
            if !same_axis {
                break;
            }
            if !retained[j]
                || is_merged_shape_boundary(&candidates[j], horizontal, shapes, shape_retained)
            {
                retained[j] = false;
                continue;
            }
            let a = &candidates[i].line;
            let b = &candidates[j].line;
            let compatible = a.stroke == b.stroke
                && (a.stroke || (a.fill && b.fill))
                && (!a.stroke
                    || ((a.stroke_width.unwrap_or(0.0) - b.stroke_width.unwrap_or(0.0)).abs()
                        < PATH_EPSILON
                        && (a.stroke_color.is_none()
                            || b.stroke_color.is_none()
                            || a.stroke_color == b.stroke_color)))
                && (a.stroke || a.fill_color == b.fill_color);
            if !compatible {
                continue;
            }
            let threshold = PATH_EPSILON
                + if a.stroke {
                    a.stroke_width.unwrap_or(0.0)
                } else {
                    0.0
                };
            let touching = if horizontal {
                b.x1 < a.x2 + threshold && b.x2 > a.x1 - threshold
            } else {
                b.y1 < a.y2 + threshold && b.y2 > a.y1 - threshold
            };
            if touching {
                let b = candidates[j].line.clone();
                if horizontal {
                    candidates[i].line.x1 = candidates[i].line.x1.min(b.x1);
                    candidates[i].line.x2 = candidates[i].line.x2.max(b.x2);
                } else {
                    candidates[i].line.y1 = candidates[i].line.y1.min(b.y1);
                    candidates[i].line.y2 = candidates[i].line.y2.max(b.y2);
                }
                retained[j] = false;
            }
        }
    }
    candidates
        .into_iter()
        .zip(retained)
        .filter_map(|(c, keep)| keep.then_some(c.line))
        .collect()
}

fn is_merged_shape_boundary(
    candidate: &LineCandidate,
    horizontal: bool,
    shapes: &[VectorShape],
    shape_retained: &[bool],
) -> bool {
    if shape_retained[candidate.shape_index] {
        return false;
    }
    let shape = &shapes[candidate.shape_index].bbox;
    if horizontal {
        (candidate.line.y1 - shape.y).abs() < PATH_EPSILON
            || (candidate.line.y1 - (shape.y + shape.height)).abs() < PATH_EPSILON
    } else {
        (candidate.line.x1 - shape.x).abs() < PATH_EPSILON
            || (candidate.line.x1 - (shape.x + shape.width)).abs() < PATH_EPSILON
    }
}

fn rectf_to_rect(r: &RectF) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        width: r.right - r.left,
        height: r.bottom - r.top,
    }
}

/// Unicode combining diacritical marks, which PDFs often draw as their own
/// glyph back over the base letter: Latin diacritics, and the marks of scripts
/// that stack them above / below the base (Thai and Lao vowels and tones, Arabic
/// harakat, Hebrew points, Indic signs).
pub(crate) fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{0591}'..='\u{05BD}'
            | '\u{05BF}'
            | '\u{05C1}'..='\u{05C2}'
            | '\u{05C4}'..='\u{05C5}'
            | '\u{05C7}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
            | '\u{0900}'..='\u{0902}'
            | '\u{093C}'
            | '\u{0941}'..='\u{0948}'
            | '\u{094D}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}'
            | '\u{0E31}'
            | '\u{0E34}'..='\u{0E3A}'
            | '\u{0E47}'..='\u{0E4E}'
            | '\u{0EB1}'
            | '\u{0EB4}'..='\u{0EBC}'
            | '\u{0EC8}'..='\u{0ECD}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// Fold typographic punctuation to its ASCII equivalent so extracted text
/// matches plain-ASCII transcriptions: curly quotes → `'`/`"`, the dash family
/// (en/em/figure/non-breaking/minus) → `-`. Applied to every decoded character
/// at extraction time so all output formats are consistent. `keep_typographic`
/// (the `normalize_punctuation: false` opt-out) skips the quote/dash folding;
/// math alphanumerics are always folded.
fn normalize_punct(c: char, keep_typographic: bool) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' if !keep_typographic => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' if !keep_typographic => '"',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}'
            if !keep_typographic =>
        {
            '-'
        }
        '\u{1D400}'..='\u{1D7FF}' => fold_math_alphanumeric(c),
        _ => c,
    }
}

/// Word's Calibri/Cambria subsets map the "ti" ligature glyph through a /ToUnicode entry for an
/// unrelated character (":" "^" "9": "fes:val", "Fes9val", "skep^cal"), and no glyph name is left
/// to recover it from. Read as "ti" when the character sits inside a lowercase word (lowercase
/// letters on both sides, no space) and, for the punctuation, its advance is ligature-wide
/// (~0.46 of the line box against ~0.22 for a real colon); a "9" is digit-wide either way, so
/// the lowercase context decides it.
fn misdecoded_ti_ligature(
    text_page: &TextPage,
    i: i32,
    char_count: i32,
    c: char,
    cv: &CharView<'_, '_>,
) -> bool {
    if !matches!(c, ':' | '^' | '9') || i == 0 || i + 1 >= char_count {
        return false;
    }
    let at = |k: i32| char::from_u32(text_page.char_at_unchecked(k).unicode());
    if !at(i + 1).is_some_and(|x| x.is_lowercase()) {
        return false;
    }
    let prev = at(i - 1);
    if c == '9' {
        if !prev.is_some_and(|x| x.is_lowercase()) {
            return false;
        }
        // Hex literals and alphanumeric codes ("003d3c9f", "0076e9f4") carry lowercase hex
        // letters around a real '9'; reject if the enclosing alphanumeric token has any other digit.
        let has_other_digit = |step: i32| -> bool {
            let mut k = i + step;
            let mut n = 0;
            while (0..char_count).contains(&k) && n < 32 {
                match at(k) {
                    Some(x) if x.is_ascii_digit() => return true,
                    Some(x) if x.is_alphanumeric() => {}
                    _ => break,
                }
                k += step;
                n += 1;
            }
            false
        };
        return !has_other_digit(-1) && !has_other_digit(1);
    }
    // word-initial "ti" (":me", ":cket") follows a space; the width test below decides it
    if !prev.is_some_and(|x| x.is_lowercase() || x.is_whitespace()) {
        return false;
    }
    cv.loose_char_box().is_some_and(|b| {
        let (w, h) = ((b.right - b.left).abs(), (b.bottom - b.top).abs());
        h > 0.0 && w / h > 0.38
    })
}

/// PDFium-generated spaces that only mark letter-spacing: with character spacing (Tc) every
/// glyph sits apart from the next, and PDFium inserts a space wherever the gap passes its own
/// threshold ("P h o n e", "TRI NI TY"). On a line whose glyphs without a space between them sit
/// at least 0.1 em (of the loose box height) apart (tracked text; ordinary text abuts at ~0), a generated space whose gap
/// is no wider than that tracking plus 0.12 em is dropped. Gaps come from the loose (advance)
/// boxes, so they measure spacing, not glyph shape.
/// Returns those spaces, and the tracking (per em) of every character on a tracked line, which
/// the missing-space recovery subtracts from the gaps it measures.
fn tracking_generated_spaces(
    text_page: &TextPage,
    char_count: i32,
) -> (
    std::collections::HashSet<i32>,
    std::collections::HashMap<i32, f32>,
) {
    let mut out = (
        std::collections::HashSet::new(),
        std::collections::HashMap::new(),
    );
    let mut start = 0;
    while start < char_count {
        let mut end = start;
        let mut generated = 0;
        while end < char_count {
            let ch = text_page.char_at_unchecked(end);
            let u = ch.unicode();
            if u == 0x0A || u == 0x0D {
                break;
            }
            generated += (u == 0x20 && ch.is_generated()) as usize;
            end += 1;
        }
        if generated >= 3 {
            tracking_line(text_page, start, end, &mut out);
        }
        start = end + 1;
    }
    out
}

fn tracking_line(
    text_page: &TextPage,
    start: i32,
    end: i32,
    out: &mut (
        std::collections::HashSet<i32>,
        std::collections::HashMap<i32, f32>,
    ),
) {
    // glyphs in order, with the generated space (if any) between each and the next
    let mut glyphs: Vec<(RectF, Option<i32>)> = Vec::new();
    let mut pending: Option<i32> = None;
    let mut spaced = false; // a real (drawn) space since the last glyph
    let mut pairs: Vec<(f32, Option<i32>, f32)> = Vec::new(); // (gap, generated space, em)
    for k in start..end {
        let ch = text_page.char_at_unchecked(k);
        if char::from_u32(ch.unicode()).is_some_and(char::is_whitespace) {
            if ch.is_generated() {
                pending = Some(k);
            } else {
                spaced = true;
            }
            continue;
        }
        let Some(b) = ch.loose_char_box() else {
            continue;
        };
        let h = (b.top - b.bottom).abs();
        if let Some((p, _)) = glyphs.last() {
            let ph = (p.top - p.bottom).abs();
            let same_row =
                ((p.top + p.bottom) / 2.0 - (b.top + b.bottom) / 2.0).abs() < 0.3 * ph.max(h);
            if same_row && b.left >= p.left && !spaced && h > 0.0 {
                pairs.push((b.left - p.right, pending, ph.max(h)));
            } else if !same_row || b.left < p.left {
                pairs.push((f32::NAN, None, 0.0)); // breaks the line's run: not usable
            }
        }
        glyphs.push((b, None));
        pending = None;
        spaced = false;
    }
    let mut tight: Vec<f32> = pairs
        .iter()
        .filter(|(g, sp, em)| sp.is_none() && g.is_finite() && *em > 0.0)
        .map(|(g, _, em)| g / em)
        .collect();
    // every glyph followed by a generated space ("E - m a i l"): the spacing itself is the
    // tracking, read from the spaced pairs when they are most of the line
    let spaced_pairs: Vec<f32> = pairs
        .iter()
        .filter(|(g, sp, em)| sp.is_some() && g.is_finite() && *em > 0.0)
        .map(|(g, _, em)| g / em)
        .collect();
    if tight.len() < 3 && pairs.len() >= 6 && spaced_pairs.len() * 10 >= pairs.len() * 6 {
        tight = spaced_pairs;
    }
    if tight.len() < 3 {
        return;
    }
    tight.sort_by(f32::total_cmp);
    let tracking = tight[tight.len() / 2];
    if tracking < 0.1 {
        return;
    }
    for &(g, sp, em) in &pairs {
        if let Some(k) = sp
            && g.is_finite()
            && g / em <= tracking + 0.12
        {
            out.0.insert(k);
        }
    }
    out.1.extend((start..end).map(|k| (k, tracking)));
}

/// Word spaces PDFium never puts on the text page. Word exports often draw the space
/// between a heading number and its title as its own text object (`(51-8.1)Tj 1.39 0 Td
/// ( )Tj 0.16 0 Td (Savings...)Tj`). When the font's space glyph has no outline, that
/// object's box has zero width and PDFium skips it, so the gap is left to PDFium's own
/// space heuristic, which misses a word space set narrower than usual ("51-8.1Savings").
/// The skipped object still marks the word break: this keeps the viewport origin of every
/// top-level zero-width text object that draws at least one glyph, so the missing-space
/// recovery can honour it. Objects that draw nothing (an empty `()Tj`, or a `BT`…`ET` that
/// only sets a font, which many generators emit mid-word) are not word breaks, and neither
/// is a space marked as standing for other text: InDesign draws one at each hyphenation
/// point inside `/Span << /ActualText (\xAD) >>` ("com-parability"). Nor is a thin space
/// (`/ActualText <feff2009>`), which PMC sets around operators ("n = 7,505", "< 0.001") where
/// the text has none. Built only when the recovery first needs it, once per page for both
/// extraction passes.
struct DroppedSpaces {
    /// (y, x, content-stream index) of each such object, sorted by y.
    origins: Vec<(f32, f32, usize)>,
    /// Content-stream index of every top-level text object, by `PageObject::id`.
    order: std::collections::HashMap<usize, usize>,
}

/// Thin, hair, six-per-em and narrow no-break spaces: spacing inside a token, not a word
/// break.
fn is_thin_space(c: char) -> bool {
    matches!(c, '\u{2006}' | '\u{2009}' | '\u{200A}' | '\u{202F}')
}

impl DroppedSpaces {
    fn new(page: &Page, vp_xform: &pdfium::ViewportTransform) -> Self {
        let mut origins = Vec::new();
        let mut order = std::collections::HashMap::new();
        for index in 0..page.object_count() {
            let Some(object) = page.object(index) else {
                continue;
            };
            if object.kind() != pdfium::PageObjectKind::Text {
                continue;
            }
            order.insert(object.id(), index);
            let Some(b) = object.bounds() else {
                continue;
            };
            if (b.right - b.left).abs() < 0.01
                && (b.top - b.bottom).abs() < 0.01
                && object.glyph_codes().is_some_and(|c| !c.is_empty())
                && object.actual_text().is_none_or(|t| {
                    !t.is_empty() && t.chars().all(|c| c.is_whitespace() && !is_thin_space(c))
                })
            {
                let (x, y) = vp_xform.transform_point(b.left, b.bottom);
                origins.push((y, x, index));
            }
        }
        origins.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { origins, order }
    }

    /// Whether a skipped text object sits on `baseline` (within `y_tol`) with its origin
    /// after `after` and no further than `before` along the line, and is drawn between the
    /// objects of the two glyphs around the gap (`prev_object`, `next_object`). The content
    /// order keeps a space object that belongs to other text (a cell's trailing space under a
    /// right-aligned number, say) from splitting a word it happens to lie inside.
    fn between(
        &self,
        baseline: f32,
        y_tol: f32,
        (after, before): (f32, f32),
        (prev_object, next_object): (Option<usize>, Option<usize>),
    ) -> bool {
        let (Some(&prev), Some(&next)) = (
            prev_object.and_then(|o| self.order.get(&o)),
            next_object.and_then(|o| self.order.get(&o)),
        ) else {
            return false;
        };
        let start = self
            .origins
            .partition_point(|&(y, _, _)| y < baseline - y_tol);
        self.origins[start..]
            .iter()
            .take_while(|&&(y, _, _)| y <= baseline + y_tol)
            .any(|&(_, x, index)| x > after && x <= before && prev < index && index < next)
    }
}

/// The same subsets' "ft" ligature reads as ">" ("Wirtscha>skriminalität"): a ligature-wide
/// ">" with lowercase letters on both sides.
fn misdecoded_ft_ligature(
    text_page: &TextPage,
    i: i32,
    char_count: i32,
    c: char,
    cv: &CharView<'_, '_>,
) -> bool {
    if c != '>' || i == 0 || i + 1 >= char_count {
        return false;
    }
    let lower = |k: i32| {
        char::from_u32(text_page.char_at_unchecked(k).unicode()).is_some_and(|x| x.is_lowercase())
    };
    lower(i - 1)
        && lower(i + 1)
        && cv.loose_char_box().is_some_and(|b| {
            let (w, h) = ((b.right - b.left).abs(), (b.bottom - b.top).abs());
            h > 0.0 && w / h > 0.38
        })
}

/// The glyph Wingdings (the original, not 2 or 3) draws at `c`'s code, for the codes documents
/// use as bullets, arrows and checkboxes. Its fonts carry no ToUnicode map, so PDFium reports the
/// code itself (`§` for the square bullet) or its symbol-font private-use alias (U+F0A7).
fn wingdings_char(c: char) -> Option<char> {
    let code = match c as u32 {
        u @ 0xF020..=0xF0FF => u - 0xF000,
        u @ 0x20..=0xFF => u,
        _ => return None,
    };
    Some(match code {
        0x20 => ' ',
        0x6C => '\u{25CF}', // ●
        0x6E => '\u{25A0}', // ■
        0x6F => '\u{25A1}', // □
        0x71 => '\u{2751}', // ❑
        0x75 => '\u{25C6}', // ◆
        0x76 => '\u{2756}', // ❖
        0x77 => '\u{2B25}', // ⬥
        0x9F => '\u{2022}', // •
        0xA1 => '\u{25CB}', // ○
        0xA7 => '\u{25AA}', // ▪
        0xA8 => '\u{25FB}', // ◻
        0xD8 => '\u{27A2}', // ➢
        0xE8 => '\u{2794}', // ➔
        0xF0 => '\u{21E8}', // ⇨
        0xFB => '\u{2717}', // ✗
        0xFC => '\u{2713}', // ✓
        0xFD => '\u{2612}', // ☒
        0xFE => '\u{2611}', // ☑
        _ => return None,
    })
}

/// `Wingdings`, `ABCDEE+Wingdings-Regular`, `Wingdings,Bold`; not `Wingdings2` / `Wingdings3`.
fn is_wingdings_font(name: &str) -> bool {
    let base = name.rsplit_once('+').map_or(name, |(_, b)| b);
    base.strip_prefix("Wingdings").is_some_and(|rest| {
        !rest.starts_with(['2', '3']) && !rest.starts_with(" 2") && !rest.starts_with(" 3")
    })
}

/// The glyph ZapfDingbats draws at `c`'s code for common bullets, checkmarks,
/// stars, and arrows. Subset fonts like `AAAAAF+ZapfDingbatsITC` often emit
/// the ASCII charcode itself (e.g. `'4'` for `✔`, `'l'` for `●`, `'n'` for `■`),
/// turning every bulleted item into a stray digit or letter.
fn zapf_dingbats_char(c: char) -> Option<char> {
    if c == '\u{F020}' {
        return Some(' ');
    }
    let code = match c as u32 {
        u @ 0xF021..=0xF0FF => u - 0xF000,
        u @ 0x21..=0xFF => u,
        _ => return None,
    };
    Some(match code {
        0x33 => '\u{2713}', // ✓
        0x34 => '\u{2714}', // ✔
        0x35 => '\u{2715}', // ✕
        0x36 => '\u{2716}', // ✖
        0x37 => '\u{2717}', // ✗
        0x38 => '\u{2718}', // ✘
        0x48 => '\u{2605}', // ★
        0x49 => '\u{2729}', // ✩
        0x6C => '\u{25CF}', // ●
        0x6D => '\u{274D}', // ❍
        0x6E => '\u{25A0}', // ■
        0x6F => '\u{274F}', // ❏
        0x70 => '\u{2750}', // ❐
        0x71 => '\u{2751}', // ❑
        0x72 => '\u{2752}', // ❒
        0x73 => '\u{25B2}', // ▲
        0x74 => '\u{25BC}', // ▼
        0x75 => '\u{25C6}', // ◆
        0x76 => '\u{2756}', // ❖
        0x77 => '\u{25D7}', // ◗
        0xA8 => '\u{2663}', // ♣
        0xA9 => '\u{2666}', // ♦
        0xAA => '\u{2665}', // ♥
        0xAB => '\u{2660}', // ♠
        0xD4 => '\u{2192}', // →
        0xD5 => '\u{2194}', // ↔
        0xD6 => '\u{2195}', // ↕
        0xD7 => '\u{2798}', // ➘
        0xD8 => '\u{2799}', // ➙
        0xD9 => '\u{279A}', // ➚
        0xDA => '\u{279B}', // ➛
        0xDB => '\u{279C}', // ➜
        0xDC => '\u{279D}', // ➝
        0xDD => '\u{279E}', // ➞
        0xDE => '\u{279F}', // ➟
        0xDF => '\u{27A0}', // ➠
        0xE0 => '\u{27A1}', // ➡
        0xE2 => '\u{27A2}', // ➢
        0xE3 => '\u{27A3}', // ➣
        0xE4 => '\u{27A4}', // ➤
        _ => return None,
    })
}

/// `ZapfDingbats`, `AAAAAF+ZapfDingbatsITC`, `ITC Zapf Dingbats`, `Dingbats`.
fn is_zapf_dingbats_font(name: &str) -> bool {
    let base = name.rsplit_once('+').map_or(name, |(_, b)| b);
    base.as_bytes()
        .windows(8)
        .any(|w| w.eq_ignore_ascii_case(b"dingbats"))
}

/// Greek fonts often map μ to the MICRO SIGN (U+00B5) that sits in Latin-1; inside Greek words
/// ("ΔΗΜΟΣ", "μέτρα" read "µέτρα") it is the letter. A micro sign with a Greek letter next to it
/// is read as μ; elsewhere ("5 µm") it stays.
fn greek_mu(text_page: &TextPage, i: i32, char_count: i32, c: char) -> char {
    if c != '\u{00B5}' {
        return c;
    }
    let greek = |k: i32| {
        (0..char_count).contains(&k)
            && char::from_u32(text_page.char_at_unchecked(k).unicode())
                .is_some_and(|x| matches!(x, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}'))
    };
    if greek(i - 1) || greek(i + 1) {
        '\u{03BC}'
    } else {
        c
    }
}

/// Mathematical Alphanumeric Symbols (U+1D400 block: Word's Cambria Math italic "𝐿𝑜𝑤 𝐵𝐴𝑉",
/// bold / script / fraktur / double-struck letters and digits) → the plain letter or digit,
/// the way a reader (and NFKC) reads them. The block repeats fixed-size alphabets.
fn fold_math_alphanumeric(c: char) -> char {
    let u = c as u32;
    match u {
        // 13 Latin alphabets of 52 (A-Z, a-z); a few slots are unassigned holes
        0x1D400..=0x1D6A3 => {
            let k = ((u - 0x1D400) % 52) as u8;
            if k < 26 {
                (b'A' + k) as char
            } else {
                (b'a' + k - 26) as char
            }
        }
        0x1D6A4 => 'i',
        0x1D6A5 => 'j',
        // 5 Greek alphabets of 58: 25 capitals (Θ variant at 17), ∇, 25 small, ∂, 6 variants
        0x1D6A8..=0x1D7C9 => {
            let k = (u - 0x1D6A8) % 58;
            match k {
                17 => 'Θ',
                0..=24 => char::from_u32(0x391 + k).unwrap_or(c),
                25 => '∇',
                26..=50 => char::from_u32(0x3B1 + k - 26).unwrap_or(c),
                51 => '∂',
                _ => ['ϵ', 'ϑ', 'ϰ', 'ϕ', 'ϱ', 'ϖ'][(k - 52) as usize],
            }
        }
        0x1D7CA => 'Ϝ',
        0x1D7CB => 'ϝ',
        // 5 digit sets of 10
        0x1D7CE..=0x1D7FF => (b'0' + ((u - 0x1D7CE) % 10) as u8) as char,
        _ => c,
    }
}

/// Character-level text extraction.
///
/// Instead of using PDFium's rect API (which splits text at every font attribute
/// change), we iterate through individual characters and group them by spatial
/// proximity. This keeps words like "A-MEM" together even when internal characters
/// have different font sizes (e.g. small-caps), and keeps punctuation attached to
/// adjacent text (e.g. citation commas/semicolons).
///
/// Segments break at:
/// - Line changes (large vertical shift)
/// - Column breaks (large horizontal gap)
/// - Explicit newline characters
fn extract_page_text_items(
    page: &Page,
    text_page: &TextPage,
    view_box: &RectF,
    glyph_resolver: Option<&dyn crate::GlyphResolver>,
    output_options: &ExtractionOutputOptions,
    math_chars: &std::collections::HashSet<i32>,
) -> Result<Vec<TextItem>, LiteParseError> {
    let args = (
        page,
        text_page,
        view_box,
        glyph_resolver,
        output_options,
        math_chars,
    );
    let dropped_spaces = std::cell::OnceCell::new();
    let (items, cal, tight) = extract_page_text_items_pass(args, &dropped_spaces, None)?;
    if !tight {
        return Ok(items);
    }
    // A font set tighter than its space metric is only known once the page has shown a few
    // of its spaces, so the words before that fused ("believeIamjust"); read the page once
    // more with the calibration known from the start.
    let (items, _, _) = extract_page_text_items_pass(args, &dropped_spaces, Some(cal))?;
    Ok(items)
}

type SpaceCal = std::collections::HashMap<String, FontSpaceCal>;

fn spacing_accent(c: u32) -> Option<char> {
    Some(match char::from_u32(c)? {
        '`' => '\u{0300}',
        '´' => '\u{0301}',
        'ˆ' | '^' => '\u{0302}',
        '˜' | '~' => '\u{0303}',
        '¯' => '\u{0304}',
        '˘' => '\u{0306}',
        '˙' => '\u{0307}',
        '¨' => '\u{0308}',
        '˚' => '\u{030A}',
        '˝' => '\u{030B}',
        'ˇ' => '\u{030C}',
        '¸' => '\u{0327}',
        _ => return None,
    })
}

pub(crate) struct AccentOverlay {
    index: i32,
    pub(crate) letter: char,
}

// PDFium can emit an overprinted accent anywhere in its line. Read its text at
// the base's index and retain the base's advance for segmentation.
pub(crate) fn accent_overlays(
    page: &Page,
    text: &TextPage,
    candidates: Option<Vec<(i32, char)>>,
    visible: impl Fn(i32) -> bool,
) -> (HashMap<i32, AccentOverlay>, HashSet<i32>) {
    if page.rotation() != 0 || page.viewer_direction_is_r2l() {
        return Default::default();
    }
    let candidates = match candidates {
        Some(candidates) => candidates,
        None => {
            let mut candidates = Vec::new();
            for (i, ch) in text.chars().enumerate() {
                let u = ch.unicode();
                if char::from_u32(u).is_some_and(is_rtl_char)
                    || (is_actual_text_rtl(u) && ch.char_code() == 0 && !ch.is_generated())
                {
                    return Default::default();
                }
                if let Some(mark) = spacing_accent(u) {
                    candidates.push((i as i32, mark));
                }
            }
            candidates
        }
    };
    if candidates.is_empty() {
        return Default::default();
    }
    let count = text.char_count();
    let font_of = |c: &pdfium::TextChar<'_>| {
        c.text_object()
            .and_then(|obj| unsafe { Font::from_text_object(obj) })
            .map(|font| font.handle())
    };
    let mut overlays = HashMap::new();
    for (i, mark) in candidates {
        let accent = text.char_at_unchecked(i);
        if !visible(i)
            || accent.char_code() == 0
            || accent.has_unicode_map_error()
            || accent.angle().abs() > 0.01
        {
            continue;
        }
        let Some((_, y)) = accent.origin() else {
            continue;
        };
        let Some(ink) = accent.char_box() else {
            continue;
        };
        let Some(accent_box) = accent.loose_char_box() else {
            continue;
        };
        let font = font_of(&accent);
        if font.is_none() {
            continue;
        }
        let accent_height = accent_box.top - accent_box.bottom;
        let x = ((ink.left + ink.right) * 0.5) as f32;
        let mut matches = (i.saturating_sub(256).max(0)..i.saturating_add(257).min(count))
            .filter_map(|j| {
                let base = text.char_at_unchecked(j);
                let c = char::from_u32(base.unicode())?;
                if !c.is_ascii_alphabetic() && c != 'ı' {
                    return None;
                }
                let letter =
                    unicode_normalization::char::compose(if c == 'ı' { 'i' } else { c }, mark)?;
                let b = base.loose_char_box()?;
                let em = b.top - b.bottom;
                if !(b.left < x && x < b.right && em > 0.0)
                    || !(0.8 * em..=1.2 * em).contains(&accent_height)
                {
                    return None;
                }
                let (_, baseline) = base.origin()?;
                let baseline_limit = if c.is_ascii_uppercase() { 0.30 } else { 0.16 };
                let base_ink = base.char_box()?;
                let gap = if mark == '\u{0327}' {
                    base_ink.bottom - ink.top
                } else {
                    ink.bottom - base_ink.top
                };
                let word = || {
                    (j - 3..=j.saturating_add(3))
                        .filter(|&k| k != j)
                        .filter_map(|k| text.char_at(k))
                        .any(|neighbor| {
                            char::from_u32(neighbor.unicode())
                                .is_some_and(|c| c.is_alphabetic() && !is_rtl_char(c))
                                && neighbor.loose_char_box().is_some_and(|n| {
                                    (n.right - b.left).abs().min((n.left - b.right).abs())
                                        < 0.1 * em
                                })
                                && neighbor.origin().is_some_and(|(_, ny)| {
                                    (ny - baseline).abs() < 0.1 * f64::from(em)
                                })
                                && font_of(&neighbor) == font
                        })
                };
                ((baseline - y).abs() <= baseline_limit * f64::from(em)
                    && (-0.06..=0.24).contains(&(gap / f64::from(em)))
                    && base.angle().abs() <= 0.01
                    && base.char_code() != 0
                    && !base.has_unicode_map_error()
                    && base.text_render_mode() == accent.text_render_mode()
                    && visible(j)
                    && font_of(&base) == font
                    && (!matches!(mark, '\u{0302}'..='\u{0304}' | '\u{0307}') || word()))
                .then_some((j, AccentOverlay { index: i, letter }))
            });
        if let Some((j, overlay)) = matches.next()
            && matches.next().is_none()
        {
            overlays
                .entry(j)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(overlay));
        }
    }
    let overlays: HashMap<_, _> = overlays
        .into_iter()
        .filter_map(|(j, overlay)| Some((j, overlay?)))
        .collect();
    let marks: HashSet<_> = overlays.values().map(|accent| accent.index).collect();
    let mut skip = HashSet::new();
    // Spaces synthesized around overlays can split a word even after moving the accent.
    let synthetic = |i| {
        text.char_at(i)
            .is_some_and(|c| c.unicode() == u32::from(' ') && c.is_generated())
    };
    for &i in &marks {
        let between = |j| marks.contains(&j) || synthetic(j);
        let left = (0..i).rev().find(|&j| !between(j));
        let right = (i + 1..count).find(|&j| !between(j));
        if let Some((l, r)) = left.zip(right) {
            let (lch, rch) = (text.char_at_unchecked(l), text.char_at_unchecked(r));
            if let (Some(a), Some(b), Some((_, ay)), Some((_, by))) = (
                lch.loose_char_box(),
                rch.loose_char_box(),
                lch.origin(),
                rch.origin(),
            ) {
                let em = a.top - a.bottom;
                if (b.left - a.right).abs() < 0.1 * em && (ay - by).abs() < 0.1 * f64::from(em) {
                    skip.extend(l + 1..r);
                }
            }
        }
    }
    skip.extend(marks);
    (overlays, skip)
}

#[allow(clippy::type_complexity)]
fn extract_page_text_items_pass(
    (page, text_page, view_box, glyph_resolver, output_options, math_chars): (
        &Page,
        &TextPage,
        &RectF,
        Option<&dyn crate::GlyphResolver>,
        &ExtractionOutputOptions,
        &std::collections::HashSet<i32>,
    ),
    dropped_spaces: &std::cell::OnceCell<DroppedSpaces>,
    seed_cal: Option<SpaceCal>,
) -> Result<(Vec<TextItem>, SpaceCal, bool), LiteParseError> {
    let ExtractionOutputOptions {
        emit_word_boxes,
        extract_text_metadata,
        split_scripts,
        keep_clipped_text,
        ..
    } = *output_options;
    let char_count = text_page.char_count();
    let mut glyph_order = GlyphOrder::default();
    let mut actual_text_order = crate::actual_text::ActualTextOrder::default();
    if char_count <= 0 {
        return Ok((Vec::new(), SpaceCal::new(), false));
    }

    // Hard limit: gaps larger than this always cause a split (column breaks).
    const MAX_INLINE_GAP: f32 = 15.0;

    let debug = std::env::var("LITEPARSE_DEBUG").is_ok();
    let viewer_r2l = page.viewer_direction_is_r2l();
    let dbg_gaps = std::env::var("LITEPARSE_DEBUG_GAPS").is_ok();
    // Empirical per-font space calibration: for fonts that expose no
    // space-glyph metric, recover the genuine inter-word gap from the spaces
    // PDFium *does* emit for that font (normalized by rendered em height) and
    // feed it through the same threshold rule the metric path uses.
    let seeded = seed_cal.is_some();
    let mut font_space_cal: SpaceCal = seed_cal.unwrap_or_default();
    // a font whose printed spaces are tighter than its space metric (see the threshold below)
    let mut tight_spacing = false;
    // Pass-1 missing-space candidates whose split decision could flip once calibration settles:
    // (font_key, loose_gap, em_vp, space_w, recovered_in_pass_1).
    let mut space_checks: Vec<(String, f32, f32, f32, bool)> = Vec::new();

    // Pre-scan: check if ALL text on this page is invisible (render mode 3)
    // — some scanned PDFs have an invisible OCR text layer as the only text,
    // which we should use rather than skip — and detect garbage-CMap fonts.
    // With the fork's batch API both prescans fold into one chunked pass;
    // otherwise they each walk the page with per-char FFI calls.
    let mut char_chunks = CharInfoChunks::new(text_page);
    let mut accent_candidates = Vec::new();
    let (skip_invisible, garbage_fonts, rtl_actual_text, rtl_text) = match char_chunks.as_mut() {
        Some(chunks) => prescan_page_batched(chunks, char_count, &mut accent_candidates),
        None => (
            should_skip_invisible(text_page, char_count),
            detect_garbage_unicode_fonts(text_page, char_count),
            (0..char_count).any(|i| {
                let c = text_page.char_at_unchecked(i);
                c.char_code() == 0 && !c.is_generated() && is_actual_text_rtl(c.unicode())
            }),
            (0..char_count).any(|i| {
                char::from_u32(text_page.char_at_unchecked(i).unicode()).is_some_and(is_rtl_char)
            }),
        ),
    };

    if debug {
        eprintln!("[extract-debug] char_count={char_count}, skip_invisible={skip_invisible}");
    }

    let clips = crate::text_clip::TextClip::new(page, text_page, keep_clipped_text);
    let page_rotation = page.rotation();
    let (overlays, skip_overlays) = if !rtl_text && !rtl_actual_text && !viewer_r2l {
        accent_overlays(
            page,
            text_page,
            char_chunks.is_some().then_some(accent_candidates),
            |i| {
                !clips.hides(i)
                    && !math_chars.contains(&i)
                    && (!skip_invisible
                        || text_page.char_at_unchecked(i).text_render_mode() != Some(3))
            },
        )
    } else {
        Default::default()
    };
    let vp_xform = page.viewport_transform(view_box);
    let mut items: Vec<TextItem> = Vec::new();
    let mut seg = SegmentBuilder::new(emit_word_boxes, extract_text_metadata);
    let mut obj_meta = ObjMetaCache::default();
    let mut glyph_decoder = GlyphDecoder::new(
        std::env::var("LITEPARSE_DEBUG_GLYPH").is_ok(),
        garbage_fonts,
        glyph_resolver,
    );

    let (tracking_spaces, tracking) = tracking_generated_spaces(text_page, char_count);
    // Built on the first unmapped composite-font glyph; most pages never need it.
    let mut unicode_coded_fonts: Option<std::collections::HashSet<usize>> = None;
    // A page whose lines hold right-to-left /ActualText clusters is read in the order those lines
    // are rebuilt in (see `actual_text`); any other page char by char.
    let line_order = if rtl_actual_text {
        actual_text_order.line_order(page, text_page)
    } else {
        None
    };
    // PDFium turns Latin runs around in right-to-left lines: read them as they are drawn.
    let line_order = if rtl_text {
        crate::run_order::drawn_order(text_page, line_order.as_deref()).or(line_order)
    } else {
        line_order
    };
    let steps = line_order.as_ref().map_or(char_count as usize, Vec::len);
    for step in 0..steps {
        let i = match line_order.as_ref().map(|o| o[step]) {
            None => step as i32,
            Some(crate::actual_text::Step::Char(i)) => i,
            Some(crate::actual_text::Step::Space) => {
                seg.mark_pending_space(false, u32::from(' '));
                continue;
            }
            Some(crate::actual_text::Step::Break) => {
                seg.flush(&mut items);
                continue;
            }
        };
        let ch = text_page.char_at_unchecked(i);
        let cv = CharView {
            ch: &ch,
            rec: char_chunks.as_mut().and_then(|chunks| chunks.record(i)),
        };
        if tracking_spaces.contains(&i) || skip_overlays.contains(&i) {
            continue;
        }
        if clips.hides(i) || math_chars.contains(&i) {
            seg.flush(&mut items);
            continue;
        }
        let code = cv.char_code();
        let unicode = actual_text_order
            .unicode(page, text_page, i, code, cv.is_generated())
            .unwrap_or_else(|| glyph_order.unicode(text_page, i, char_count, cv.unicode(), code));
        let is_generated = cv.is_generated();

        // Skip invisible text (render mode 3) only when the page also has visible text.
        // If all text is invisible, it's likely an OCR text layer and we should keep it.
        if skip_invisible && cv.text_render_mode() == Some(3) {
            if debug {
                let c_display = char::from_u32(unicode).unwrap_or('?');
                eprintln!(
                    "[extract-debug] i={i} SKIP invisible char='{c_display}' unicode=0x{unicode:04X}"
                );
            }
            continue;
        }

        // Glyph-name recovery: when the font's unicode mapping is missing or
        // untrusted, resolve the charcode's PostScript glyph name instead.
        let decoded: Option<&str> = if is_generated {
            None
        } else {
            glyph_decoder.decode(&cv, unicode)
        };
        // A glyph the decoder recovered (glyph-name / reverse-cmap / outline-hash
        // resolver) carries correct text even though PDFium still reports a
        // /ToUnicode map error for its raw char code. Don't count these toward the
        // item's unmapped-char tally.
        let recovered = decoded.is_some();

        // Skip null / invalid sentinels (unless the glyph name recovered them)
        if decoded.is_none() && (unicode == 0 || unicode == 0xFFFE || unicode == 0xFFFF) {
            if debug {
                eprintln!("[extract-debug] i={i} SKIP sentinel unicode=0x{unicode:04X}");
            }
            continue;
        }

        // Map to a Rust char, with special-case replacements.
        // Some PDF fonts encode ligatures as control characters; expand them.
        // We use the first char for segment decisions, then append trailing chars.
        let (c, ligature_tail): (char, &str) = if let Some(s) = decoded {
            let mut it = s.chars();
            (it.next().unwrap(), it.as_str())
        } else if unicode >= 0x20
            && !is_generated
            && cv.has_unicode_map_error()
            && obj_meta
                .meta_for(&ch, cv.text_object())
                .font
                .as_ref()
                .is_some_and(|f| {
                    is_composite_font(f.font_type())
                        && !unicode_coded_fonts
                            .get_or_insert_with(|| {
                                unicode_coded_composite_fonts(text_page, char_count)
                            })
                            .contains(&(f.handle() as usize))
                })
        {
            // A composite (CID) font glyph with no Unicode mapping: PDFium passes
            // the raw CID through as the code point, which reads as a real letter
            // of whatever script that number lands in (Identity-H subscripts come
            // out as Oriya/Tamil, #727). Emit U+FFFD instead so the loss stays
            // visible, as other extractors do. Fonts whose codes are Unicode
            // (Tesseract's GlyphLessFont) keep the raw code: it is the right text.
            ('\u{FFFD}', "")
        } else {
            match unicode {
                0x01 => (' ', ""), // SOH → space: buggy subset fonts (e.g. some
                // Calibri/Cambria embeds) encode the space glyph as 0x01. Left as
                // a raw control char it fuses adjacent words ("StatisticsCheatSheet");
                // as a space it drives the normal pending-space word break below.
                0x02 => ('-', ""),   // STX → hyphen (common in some PDF encodings)
                0x1A => ('f', "f"),  // ff ligature
                0x1B => ('f', "t"),  // ft ligature
                0x1C => ('f', "i"),  // fi ligature
                0x1D => ('T', "h"),  // Th ligature
                0x1E => ('f', "fi"), // ffi ligature
                0x1F => ('f', "l"),  // fl ligature
                _ => match char::from_u32(unicode).or_else(|| {
                    // PDFium reports a character outside the BMP (math alphanumerics
                    // "𝐿𝑜𝑤 𝐵𝐴𝑉", emoji) as two UTF-16 halves; the low half that follows
                    // is invalid on its own and skipped below
                    if !(0xD800..0xDC00).contains(&unicode) || i + 1 >= char_count {
                        return None;
                    }
                    let lo = text_page.char_at_unchecked(i + 1).unicode();
                    if !(0xDC00..0xE000).contains(&lo) {
                        return None;
                    }
                    char::from_u32(0x10000 + ((unicode - 0xD800) << 10) + (lo - 0xDC00))
                }) {
                    Some(ch_mapped) => (ch_mapped, ""),
                    None => {
                        if debug {
                            eprintln!("[extract-debug] i={i} SKIP invalid unicode=0x{unicode:04X}");
                        }
                        continue;
                    }
                },
            }
        };
        let c = normalize_punct(c, output_options.preserve_punctuation);
        let (c, ligature_tail) = if ligature_tail.is_empty()
            && decoded.is_none()
            && misdecoded_ti_ligature(text_page, i, char_count, c, &cv)
        {
            ('t', "i")
        } else if ligature_tail.is_empty()
            && decoded.is_none()
            && misdecoded_ft_ligature(text_page, i, char_count, c, &cv)
        {
            ('f', "t")
        } else {
            (c, ligature_tail)
        };
        let c = greek_mu(text_page, i, char_count, c);
        let c = match wingdings_char(c) {
            Some(mapped)
                if obj_meta
                    .meta_for(&ch, cv.text_object())
                    .font_name
                    .as_deref()
                    .is_some_and(is_wingdings_font) =>
            {
                mapped
            }
            _ => match zapf_dingbats_char(c) {
                Some(mapped)
                    if obj_meta
                        .meta_for(&ch, cv.text_object())
                        .font_name
                        .as_deref()
                        .is_some_and(is_zapf_dingbats_font) =>
                {
                    mapped
                }
                _ => c,
            },
        };
        let overlay = overlays.get(&i);
        let c = overlay.map_or(c, |accent| accent.letter);

        // Newlines: flush the current segment
        if c == '\n' || c == '\r' {
            seg.flush(&mut items);
            continue;
        }

        // Whitespace: mark that we're in a pending-space state while retaining
        // the source character code and PDFium-generated distinction.
        if c.is_whitespace() {
            seg.mark_pending_space(is_generated, cv.char_code());
            // Keep PDFium-generated gaps as item boundaries so the emitted
            // item can retain the same trailing-space-generated distinction
            // as the source extractor. The visible text remains trimmed.
            if is_generated && extract_text_metadata {
                seg.flush(&mut items);
            }
            continue;
        }

        // Skip non-space generated characters (synthetic glyphs)
        if is_generated {
            if debug {
                eprintln!(
                    "[extract-debug] i={i} SKIP generated char='{c}' unicode=0x{unicode:04X}"
                );
            }
            continue;
        }

        // A char of an /ActualText cluster stands in the box of the whole cluster (see
        // `actual_text`); PDFium put it on one of the cluster's glyphs, often a mark.
        let cluster_box = actual_text_order.cluster_box(i);
        // Get loose bounds in viewport space for the item bounding box
        let Some(loose_box) = cluster_box.or_else(|| cv.loose_char_box()) else {
            if debug {
                eprintln!("[extract-debug] i={i} SKIP no loose_char_box char='{c}'");
            }
            continue;
        };
        let mut vp_loose = vp_xform.transform_bounds(&loose_box);
        if let Some(accent) = overlay.and_then(|a| text_page.char_at_unchecked(a.index).char_box())
        {
            let ink = vp_xform.transform_bounds(&RectF {
                left: accent.left as f32,
                right: accent.right as f32,
                top: accent.top as f32,
                bottom: accent.bottom as f32,
            });
            vp_loose.top = vp_loose.top.min(ink.top);
            vp_loose.bottom = vp_loose.bottom.max(ink.bottom);
        }

        // Skip zero-height characters (phantom dots from dot leader decorations)
        if vp_loose.bottom - vp_loose.top < 0.5 {
            if debug {
                eprintln!(
                    "[extract-debug] i={i} SKIP zero-height char='{c}' height={:.2} vp=({:.1},{:.1})-({:.1},{:.1})",
                    vp_loose.bottom - vp_loose.top,
                    vp_loose.left,
                    vp_loose.top,
                    vp_loose.right,
                    vp_loose.bottom
                );
            }
            continue;
        }

        // Also get strict char box for gap calculation (stays in viewport space)
        let Some(strict_rect) = cluster_box.or_else(|| cv.strict_char_box()) else {
            if debug {
                eprintln!("[extract-debug] i={i} SKIP no char_box char='{c}'");
            }
            continue;
        };
        let vp_strict = vp_xform.transform_bounds(&strict_rect);
        // A quarter-turned character is compared in its run's reading frame
        // (see `RunFrame`); a run never mixes frames.
        let frame = RunFrame::of(char_rotation_deg(
            ch.angle(),
            obj_meta.meta_for(&ch, cv.text_object()).font_size,
            page_rotation,
        ));
        if seg.has_content && seg.frame != frame {
            seg.flush(&mut items);
        }
        let vp_loose = frame.to_frame(&vp_loose);
        let vp_strict = frame.to_frame(&vp_strict);
        // (a cluster's chars carry the origin of the glyph PDFium put them on, maybe a mark)
        let baseline = ch
            .origin()
            .filter(|_| cluster_box.is_none())
            .map(|(ox, oy)| {
                let (x, y) = vp_xform.transform_point(ox as f32, oy as f32);
                frame.y_of(x, y)
            });
        // A font whose own metrics make its line box several ems tall: every glyph of it gets a
        // normal line box on its baseline (#529).
        let vp_loose = normalize_tall_font_box(
            &vp_loose,
            &vp_strict,
            baseline,
            obj_meta.meta_for(&ch, cv.text_object()).font_em_metrics,
        )
        .unwrap_or(vp_loose);

        if seg.has_content {
            // Use viewport-space coordinates for gap/overlap checks
            let y_tolerance: f32 = 2.0;
            let y_overlap = vp_loose.top < seg.vp_bottom + y_tolerance
                && vp_loose.bottom > seg.vp_top - y_tolerance;

            // Gaps are measured along the segment's writing direction, so a
            // right-to-left run reads exactly like a left-to-right one: positive
            // means "further along the line", negative means "doubled back".
            let gap = seg.gap_to(&vp_strict, c);

            // Detect line change using complementary checks:
            // 1. Strict vertical separation: char's strict top is well below last char's strict bottom
            // 2. Line wrap: char goes back against the writing direction AND strict top is below
            //    last char's strict bottom (even slightly), indicating text wrapped to a new line
            //    within the same text object
            // 3. Very large backward jump: a long run that jumps back by more than
            //    half its width, or any run that jumps back by more than a few
            //    character widths. The half-width test needs the run to already be
            //    wider than 20pt, so a short run ("48.") used to absorb the next
            //    glyph however far left it sat. Kerning and italic overhang stay
            //    inside one glyph, so three character widths (at least 1.5em) is
            //    the cutoff, scaled to the glyph advance and the font size rather
            //    than an absolute run width.
            let strict_below = vp_strict.top > seg.last_char_bottom;
            let large_backward_jump = gap < -5.0;
            let seg_width = seg.vp_right - seg.vp_left;
            // `font_size` is the raw `Tf` operand, which is 1 when the size
            // lives in `Tm`/CTM (common in TeX output), and glyph advances are
            // scaled by it. Take the larger of that and what the run measures on
            // the page so the cutoff is always in page units. Half an em floors
            // a run of narrow glyphs (".", "i") so a sub-glyph overlap (or a
            // ligature reporting both letters at one origin) is not a split.
            let vp_height = (seg.vp_bottom - seg.vp_top).abs();
            let em = seg.font_size.max(vp_height);
            let vp_char_w = if seg.char_count > 0 {
                seg_width / seg.char_count as f32
            } else {
                0.0
            };
            let char_w = seg.avg_char_width().max(vp_char_w).max(em * 0.5);
            // Combining marks (a separately drawn acute over an earlier "e")
            // jump back by design; leave them to the run they were drawn in.
            let backward_jump = char_w > 0.0 && gap < -(char_w * 3.0) && !is_combining_mark(c);
            // In a document whose viewer preferences set `/Direction /R2L`, PDFium hands back
            // the pieces of a left-to-right line in right-to-left order once the line needs
            // bidi reordering (a decomposed "™" is enough), which turns "W.I.S.E.-CSI" into
            // ".-E.S.I.WCSI". There, a glyph that ends before the run so far begins is such a
            // piece: start a new run so each piece keeps its own position and projection puts
            // them back in order. Other documents jump back like this for ordinary reasons (a
            // line number drawn after its line), and their spacing must stay as drawn.
            let reversed_run = viewer_r2l
                && !seg.dir_is_rtl(c)
                && !is_rtl_char(c)
                && !seg.text.chars().next_back().is_some_and(is_rtl_char)
                && !is_combining_mark(c)
                && seg.rotation_deg.abs() < 1.0
                && vp_strict.right > vp_strict.left
                && vp_strict.right <= seg.vp_left.min(seg.last_char_left) + 0.25
                && y_overlap
                && (seg.vp_top..=seg.vp_bottom)
                    .contains(&((vp_strict.top + vp_strict.bottom) / 2.0));
            let very_large_backward_jump =
                (seg_width > 20.0 && gap < -(seg_width * 0.5)) || backward_jump || reversed_run;
            // 4. Baseline step: the glyph sits on a baseline well above or below the
            //    previous glyph's, at a size the strict boxes still overlap (a line set
            //    a few points above the run's own, right after it). Only upright
            //    horizontal runs at the run's own size: raised / lowered smaller
            //    type (footnote markers, CO2, 10th) stays put or goes to `size_break`.
            let cur_h = (vp_loose.bottom - vp_loose.top).abs();
            let last_h = seg.last_char_loose_height;
            let same_size = last_h > 0.0 && cur_h > last_h * 0.9 && last_h > cur_h * 0.9;
            let baseline_step = seg.rotation_deg.abs() < 1.0
                && same_size
                && !is_combining_mark(c)
                && match (baseline, seg.last_char_baseline) {
                    (Some(b), Some(last)) => (b - last).abs() > 0.4 * cur_h.min(last_h),
                    _ => false,
                };
            // The chars PDFium splits one glyph into share its box exactly; in a right-to-left
            // run the second one reads as a jump back by the glyph's width. They stay together.
            let same_glyph =
                vp_strict.left == seg.last_char_left && vp_strict.right == seg.last_char_right;
            // A producer that draws right-to-left words left to right hands over each letter
            // where the one before ends (within a quarter em: ink boxes of joined letters
            // overlap or leave a hair between them): a step back of one glyph in a
            // right-to-left run, never a new line. The word is put back in order when the run is
            // flushed. Text in reading order steps left, so it never lands here.
            let visual_rtl_step = seg.dir_rtl == Some(true)
                && is_rtl_char(c)
                && !is_combining_mark(c)
                && y_overlap
                && (vp_strict.left - seg.last_char_right).abs() < (0.25 * em).max(0.5)
                && vp_strict.right > vp_strict.left;
            // A mark sits above or below its base by design (Thai sara u, Arabic kasra under
            // the line): only a far jump moves it to another line.
            let line_changed = if same_glyph || visual_rtl_step {
                false
            } else if is_combining_mark(c) {
                very_large_backward_jump
            } else {
                vp_strict.top > seg.last_char_bottom + y_tolerance
                    || (strict_below && large_backward_jump)
                    || very_large_backward_jump
                    || baseline_step
            };

            // Dot leader detection: break at the boundary between dots and non-dots.
            // This prevents items like "Total . . . . 330,100" from merging.
            let dot_leader_break = if seg.pending_space {
                // With a pending space: break at dot/non-dot transitions
                (c == '.' && seg.has_non_dot_content())
                    || (c != '.' && !seg.has_non_dot_content() && seg.char_count >= 3)
            } else {
                // Without a pending space: break when a dot follows non-dot content
                // with a gap larger than typical intra-word spacing (dot leader dots
                // are spaced apart, unlike periods in abbreviations like "U.S.").
                // A loosely-kerned abbreviation/sentence period sits at ~1x the
                // average char width; genuine no-space dot leaders run far wider
                // (2x+). The 2x cutoff avoids shearing the trailing period off
                // abbreviations like "Sci."/"Chem." when the font kerns the
                // period a hair loose, which would drop it entirely downstream.
                // Content right after a dot-only run is a leader's value
                // ("......4711000001"); 4+ dots so a "...word" ellipsis stays whole.
                (c == '.' && seg.has_non_dot_content() && gap > seg.avg_char_width() * 2.0)
                    || (c != '.' && !seg.has_non_dot_content() && seg.char_count >= 4)
            };

            if dbg_gaps && y_overlap && !line_changed && gap > 0.0 {
                let fs = if seg.font_size > 0.0 {
                    seg.font_size
                } else {
                    seg.vp_bottom - seg.vp_top
                };
                let split = gap >= MAX_INLINE_GAP
                    || (seg.pending_space && gap > seg.avg_char_width() * 2.2);
                let loose_gap = seg.loose_gap_to(&vp_strict, c);
                let em_vp = (vp_loose.bottom - vp_loose.top).abs();
                let space_w = obj_meta
                    .meta_for(&ch, cv.text_object())
                    .font_space_width
                    .map(|w| w * em_vp)
                    .unwrap_or(-1.0);
                eprintln!(
                    "[gap] {} gap={:.2} loose={:.2} sw={:.2} g/sw={:.2} fs={:.2} g/fs={:.2} avgcw={:.2} g/cw={:.2} ps={} -> after='{:.20}' next='{}'",
                    if split { "SPLIT" } else { "merge" },
                    gap,
                    loose_gap,
                    space_w,
                    if space_w > 0.0 {
                        loose_gap / space_w
                    } else {
                        0.0
                    },
                    fs,
                    if fs > 0.0 { gap / fs } else { 0.0 },
                    seg.avg_char_width(),
                    gap / seg.avg_char_width().max(0.1),
                    seg.pending_space as u8,
                    seg.text,
                    c,
                );
            }
            // A size step with a baseline shift (a superscript / subscript run, or back from
            // one) starts a new item, so projection can tell the raised or lowered run from the
            // text it follows. A declared size change alone is no script: producers draw the same
            // visible text with different size / matrix pairs ("290-300." after a reference's
            // "Nat. Energy 2018, 3,"), and splitting those let projection misplace the piece.
            let (size_break, weight_switch) = if split_scripts {
                let m = obj_meta.meta_for(&ch, cv.text_object());
                let size_break = seg.font_height.is_some_and(|sh| {
                    let fh = if m.font_size > 0.0 {
                        m.scale_y.map(|sy| m.font_size * sy)
                    } else {
                        None
                    };
                    let shifted = (vp_strict.bottom - seg.last_char_bottom).abs()
                        > 0.15
                            * (seg.vp_bottom - seg.vp_top)
                                .abs()
                                .max(vp_strict.bottom - vp_strict.top);
                    shifted
                        && fh.is_some_and(|fh| {
                            sh > 0.0 && fh > 0.0 && (fh < sh * 0.78 || sh < fh * 0.78)
                        })
                });
                // A switch between bold and regular type keeps the run whole, so every
                // consumer sees the same item; styled output renders its pieces.
                let (name, weight, flags) = seg.run_font();
                let weight_switch = (name != m.font_name.as_deref()
                    || weight != m.font_weight
                    || flags != m.font_flags)
                    && crate::projection::font_is_bold(name, weight, flags)
                        != crate::projection::font_is_bold(
                            m.font_name.as_deref(),
                            m.font_weight,
                            m.font_flags,
                        );
                (size_break, weight_switch.then_some(m))
            } else {
                (false, None)
            };
            seg.pending_weight_run = weight_switch.map(|m| WeightRun {
                start: 0,
                left: vp_loose.left,
                prev_right: 0.0,
                font_name: m.font_name.clone(),
                font_weight: m.font_weight,
                font_flags: m.font_flags,
            });
            if !y_overlap || line_changed || gap >= MAX_INLINE_GAP || dot_leader_break || size_break
            {
                // A break for the size step alone into smaller type: the run keeps its host's band.
                let host = (size_break
                    && y_overlap
                    && !line_changed
                    && gap < MAX_INLINE_GAP
                    && !dot_leader_break
                    && (vp_loose.bottom - vp_loose.top).abs()
                        < 0.85 * (seg.vp_bottom - seg.vp_top).abs())
                .then_some((seg.vp_top, seg.vp_bottom));
                if reversed_run {
                    seg.reversed = true;
                }
                seg.flush(&mut items);
                let meta = obj_meta.meta_for(&ch, cv.text_object());
                seg.start(
                    c,
                    &vp_loose,
                    &vp_strict,
                    baseline,
                    &cv,
                    recovered,
                    page_rotation,
                    &meta,
                );
                seg.host_band = host;
                seg.reversed = reversed_run;
                seg.append_ligature_tail(ligature_tail);
            } else if seg.pending_space {
                let avg_cw = seg.avg_char_width();
                if gap > avg_cw * 2.2 {
                    seg.flush(&mut items);
                    let meta = obj_meta.meta_for(&ch, cv.text_object());
                    seg.start(
                        c,
                        &vp_loose,
                        &vp_strict,
                        baseline,
                        &cv,
                        recovered,
                        page_rotation,
                        &meta,
                    );
                    seg.append_ligature_tail(ligature_tail);
                } else {
                    // Genuine inline space PDFium emitted: sample its size
                    // (loose gap / em height) per font, alpha-alpha only, to
                    // calibrate the no-space-metric recovery below.
                    if let Some(fk) = seg.font_name.as_ref() {
                        let prev_alnum = seg
                            .text
                            .chars()
                            .last()
                            .is_some_and(|p| p.is_ascii_alphanumeric());
                        if prev_alnum && c.is_ascii_alphanumeric() {
                            let em_vp = (vp_loose.bottom - vp_loose.top).abs();
                            let loose_gap = seg.loose_gap_to(&vp_strict, c);
                            if !seeded && em_vp > 0.0 && loose_gap > 0.0 {
                                font_space_cal
                                    .entry(fk.clone())
                                    .or_default()
                                    .push(loose_gap / em_vp);
                            }
                        }
                    }
                    seg.commit_pending_space();
                    seg.push_char(c, &vp_loose, &vp_strict, baseline, &cv, recovered);
                    seg.append_ligature_tail(ligature_tail);
                }
            } else {
                // Missing-space recovery: PDFium sometimes omits the space glyph
                // between words, fusing them ("of the" -> "ofthe"). Detect it from
                // the advance-relative gap (measured against the previous char's
                // LOOSE right edge, so intra-word kerning/overhang is subtracted out)
                // compared to the font's actual ASCII-space advance. Only fires
                // between two ASCII alphanumerics, which keeps abbreviation dots,
                // hyphens, and CJK untouched. When the font exposes no space-glyph
                // metric (common in embedded subset fonts) fall back to a fraction
                // of the rendered em height as the space estimate.
                let em_vp = (vp_loose.bottom - vp_loose.top).abs();
                let space_w = obj_meta
                    .meta_for(&ch, cv.text_object())
                    .font_space_width
                    .map(|w| w * em_vp)
                    .unwrap_or(0.0);
                // also from the next glyph's loose (advance) box: a "j" or "f" whose ink reaches
                // back under the previous letter hid a word space ("am just" read 0.27pt)
                let loose_gap = seg
                    .loose_gap_to(&vp_strict, c)
                    .max(seg.loose_gap_to(&vp_loose, c))
                    - tracking.get(&i).map_or(0.0, |t| t * em_vp);
                let both_alnum = c.is_ascii_alphanumeric()
                    && seg
                        .text
                        .chars()
                        .last()
                        .is_some_and(|p| p.is_ascii_alphanumeric());
                // Empirically-recovered space width: the median genuine-space ratio for this
                // font x em height, run through the same 0.7 factor as the metric path.
                let calibrated = seg
                    .font_name
                    .as_ref()
                    .and_then(|fk| font_space_cal.get(fk))
                    .and_then(FontSpaceCal::median)
                    .map(|ratio| 0.7 * ratio * em_vp);
                let (thresh, is_tight) = space_recovery_threshold(space_w, em_vp, calibrated);
                if is_tight {
                    tight_spacing = true;
                }
                let recovered_space = both_alnum && thresh > 0.0 && loose_gap > thresh;
                if !seeded
                    && both_alnum
                    && (recovered_space || (em_vp > 0.0 && loose_gap > 0.12 * em_vp))
                    && let Some(fk) = seg.font_name.as_ref()
                {
                    space_checks.push((fk.clone(), loose_gap, em_vp, space_w, recovered_space));
                }
                // A space the PDF draws as its own zero-width object (see `DroppedSpaces`):
                // the glyph after it starts past the previous glyph, so the word break is real
                // even when the gap is narrower than the threshold above.
                let next_object = cv.text_object().map(|o| o as usize);
                let drawn_space = || {
                    loose_gap > 0.0
                        // a space object lies between two different text objects; checked
                        // first so a gap inside one object never builds the page scan
                        && seg.last_char_object.is_some_and(|o| Some(o) != next_object)
                        && next_object.is_some()
                        && seg.rotation_deg.abs() < 1.0
                        && !seg.dir_is_rtl(c)
                        && baseline.is_some_and(|b| {
                            dropped_spaces
                                .get_or_init(|| DroppedSpaces::new(page, &vp_xform))
                                .between(
                                    b,
                                    0.2 * em_vp,
                                    (seg.last_char_loose_left, vp_loose.left.min(vp_strict.left)),
                                    (seg.last_char_object, next_object),
                                )
                        })
                };
                if recovered_space || drawn_space() {
                    seg.text.push(' ');
                    seg.break_word();
                }
                seg.push_char(c, &vp_loose, &vp_strict, baseline, &cv, recovered);
                seg.append_ligature_tail(ligature_tail);
            }
        } else {
            let meta = obj_meta.meta_for(&ch, cv.text_object());
            seg.start(
                c,
                &vp_loose,
                &vp_strict,
                baseline,
                &cv,
                recovered,
                page_rotation,
                &meta,
            );
            seg.append_ligature_tail(ligature_tail);
        }
        if let Some(accent) = overlay
            && extract_text_metadata
        {
            seg.char_codes
                .push(text_page.char_at_unchecked(accent.index).char_code());
        }
    }

    seg.flush(&mut items);
    fix_reversed_runs(&mut items, &seg.reversed_items);

    // Drop items entirely outside the page view box. Print-spread / imposed
    // PDFs carry the neighbouring page's text at x beyond the page edge in
    // the same content stream; viewers never show it. Partially-visible
    // items are kept.
    // Item coordinates have already been transformed into the
    // rotation-adjusted viewport. Clip against dimensions in that same space;
    // using the raw CropBox dimensions here drops the right/bottom portion of
    // /Rotate 90 and /Rotate 270 pages.
    let (vb_w, vb_h) = page.viewport_size(view_box);
    let pre_clip_count = items.len();
    items.retain(|it| {
        it.x < vb_w
            && it.x + it.width.max(0.1) > 0.0
            && it.y < vb_h
            && it.y + it.height.max(0.1) > 0.0
    });
    if debug && items.len() < pre_clip_count {
        eprintln!(
            "[extract-debug] off-page clip removed {} items",
            pre_clip_count - items.len()
        );
    }

    if debug {
        eprintln!("[extract-debug] items before dedup: {}", items.len());
    }

    // Dedup: remove items with identical text and overlapping bounding boxes.
    // Some PDFs (especially those with chart/figure annotations) produce duplicate
    // text objects at the same position.
    let pre_dedup_count = items.len();
    dedup_overlapping_items(&mut items, debug);

    if debug && items.len() < pre_dedup_count {
        eprintln!(
            "[extract-debug] dedup removed {} items ({} → {})",
            pre_dedup_count - items.len(),
            pre_dedup_count,
            items.len()
        );
    }

    let need_repass =
        needs_calibration_repass(tight_spacing, seeded, &space_checks, &font_space_cal);

    Ok((items, font_space_cal, need_repass))
}

/// Math spans for a page (see [`crate::tex_math`]), or None when the page
/// isn't set in TeX.
fn page_math_spans(
    page: &Page,
    text_page: &TextPage,
    view_box: &RectF,
    paths: &[PathObject],
    glyph_resolver: Option<&dyn crate::GlyphResolver>,
    keep_clipped_text: bool,
) -> Option<Vec<crate::tex_math::MathSpan>> {
    use crate::tex_math::{RawChar, RawText, Rule};
    let char_count = text_page.char_count();
    if char_count <= 0 {
        return None;
    }
    // Most pages have no TeX math font: check each text object's font once
    // before paying for glyph boxes and decoding.
    let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let has_tex_font = (0..char_count).any(|i| {
        let ch = text_page.char_at_unchecked(i);
        let obj = ch.text_object();
        if !seen.insert(obj.map_or(0, |p| p as usize)) {
            return false;
        }
        obj.and_then(|o| unsafe { Font::from_text_object(o) })
            .and_then(|f| f.base_name())
            .or_else(|| ch.font_name())
            .is_some_and(|n| crate::tex_math::is_tex_math_font(&n))
    });
    if !has_tex_font {
        return None;
    }
    let clips = crate::text_clip::TextClip::new(page, text_page, keep_clipped_text);
    let page_rotation = page.rotation();
    let vp_xform = page.viewport_transform(view_box);
    let (_, page_h) = page.viewport_size(view_box);
    let mut char_chunks = CharInfoChunks::new(text_page);
    // The same glyph-name recovery as the text pass: a Symbol font with no
    // ToUnicode otherwise reads as Latin ("t" for tau). TeX math fonts decode
    // without the glyph resolver: its outline matches turn the codes the math
    // reader composes (a negated relation, a large operator) into plain text.
    let mut glyph_decoder =
        GlyphDecoder::new(false, std::collections::HashSet::new(), glyph_resolver);
    let mut tex_glyph_decoder = GlyphDecoder::new(false, std::collections::HashSet::new(), None);
    // Per text object: font name, effective size, descent at that size, and
    // the font when it has no ToUnicode.
    type ObjInfo = (std::rc::Rc<str>, f32, f32, Option<std::rc::Rc<Font>>);
    let mut objs: std::collections::HashMap<usize, ObjInfo> = std::collections::HashMap::new();
    // (font handle, char code) -> glyph-name text.
    let mut names: std::collections::HashMap<(usize, u32), Option<char>> =
        std::collections::HashMap::new();
    let mut chars = Vec::new();
    for i in 0..char_count {
        let ch = text_page.char_at_unchecked(i);
        let cv = CharView {
            ch: &ch,
            rec: char_chunks.as_mut().and_then(|chunks| chunks.record(i)),
        };
        if cv.is_generated() || cv.text_render_mode() == Some(3) || clips.hides(i) {
            continue;
        }
        // Upright glyphs only.
        let angle = adjust_angle_for_rotation(cv.ch.angle().max(0.0), page_rotation);
        if angle > 0.01 && angle < 2.0 * std::f32::consts::PI - 0.01 {
            continue;
        }
        let obj = cv.text_object();
        let key = obj.map_or(0, |p| p as usize);
        let (font_name, size, descent, no_tu_font) = objs
            .entry(key)
            .or_insert_with(|| {
                let font = obj.and_then(|o| unsafe { Font::from_text_object(o) });
                let name = font
                    .as_ref()
                    .and_then(|f| f.base_name())
                    .or_else(|| ch.font_name())
                    .unwrap_or_default();
                let fs = ch.font_size() as f32;
                let scale = ch.matrix().map_or(1.0, |m| decompose_scale(&m).1);
                let descent = font.as_ref().and_then(|f| f.descent(fs)).unwrap_or(0.0);
                let no_tu = font.filter(|f| !f.has_to_unicode()).map(std::rc::Rc::new);
                (name.into(), fs * scale, descent * scale, no_tu)
            })
            .clone();
        let unicode = cv.unicode();
        // Note: with no ToUnicode, the encoding's glyph name is the truth: a
        // Symbol font under WinAnsiEncoding + Differences names "tau" for
        // the code PDFium reads as "t".
        let named = no_tu_font.and_then(|f| {
            let code = cv.char_code();
            *names.entry((f.handle() as usize, code)).or_insert_with(|| {
                f.char_glyph_name(code)
                    .as_deref()
                    .and_then(resolve_glyph_name)
                    .and_then(|r| {
                        let mut cs = r.chars();
                        cs.next().filter(|c| !c.is_control() && cs.next().is_none())
                    })
            })
        });
        let text = if crate::tex_math::always_use_char_code(&font_name) {
            RawText::Code(cv.char_code())
        } else if let Some(c) = named.or_else(|| {
            let decoder = if crate::tex_math::is_tex_math_font(&font_name) {
                &mut tex_glyph_decoder
            } else {
                &mut glyph_decoder
            };
            decoder.decode(&cv, unicode).and_then(|d| d.chars().next())
        }) {
            RawText::Unicode(c)
        } else if cv.has_unicode_map_error() || unicode < 0x20 {
            RawText::Code(cv.char_code())
        } else {
            match char::from_u32(unicode) {
                Some(c) => RawText::Unicode(c),
                None => continue,
            }
        };
        let (Some((ox, oy)), Some(loose)) = (ch.origin(), cv.loose_char_box()) else {
            continue;
        };
        let (_, origin_y) = vp_xform.transform_point(ox as f32, oy as f32);
        let vp_loose = vp_xform.transform_bounds(&loose);
        let ink = cv.strict_char_box().map(|b| vp_xform.transform_bounds(&b));
        chars.push(RawChar {
            index: i,
            text,
            font_name,
            size: if size > 0.0 {
                size
            } else {
                vp_loose.bottom - vp_loose.top
            },
            descent,
            origin_y,
            x0: vp_loose.left,
            x1: vp_loose.right,
            ink: ink.map(|b| (b.top, b.bottom)),
            loose: (vp_loose.top, vp_loose.bottom),
        });
    }
    // Note: PDFium pads a stroked path's bounds by the stroke width on every
    // side (a 0.6pt fraction bar reads 1.2pt tall); take the geometric line.
    let mut rules: Vec<Rule> = paths
        .iter()
        .filter_map(|p| {
            let pad = if p.is_stroked {
                p.stroke_width.max(0.0)
            } else {
                0.0
            };
            let b = &p.bbox;
            let (x0, x1) = (b.left + pad, (b.right - pad).max(b.left + pad));
            let (top, bottom) = (b.top + pad, (b.bottom - pad).max(b.top + pad));
            Rule::from_box(x0, x1, top, bottom, page_h)
        })
        .collect();
    // Note: some PDFs draw rules as stretched 1x1 images.
    rules.extend(
        page.image_bounds(0.0, f32::INFINITY)
            .into_iter()
            .filter_map(|b| Rule::from_box(b.x, b.x + b.width, b.y, b.y + b.height, page_h)),
    );
    crate::tex_math::page_math(&chars, &rules, page_h)
}

/// The text item a math span is spliced in as.
fn math_item(span: &crate::tex_math::MathSpan) -> TextItem {
    TextItem {
        text: format!("${}$", span.tex),
        x: span.x0,
        y: span.top,
        width: span.x1 - span.x0,
        height: span.bottom - span.top,
        font_size: Some(span.size),
        font_height: Some(span.size),
        math: true,
        ..Default::default()
    }
}

/// Remove duplicate text items: exact text matches with any bbox overlap,
/// and near-duplicates (different text) with high bbox overlap (>50% area).
/// Pair predicate for [`dedup_overlapping_items`]: should the *earlier* item
/// `i` be dropped in favor of the later item `j` (later = painted on top)?
///
/// Callers must already have filtered out diagonal items (see the comment in
/// `dedup_overlapping_items`).
fn dedup_pair_drops_earlier(items: &[TextItem], i: usize, j: usize, debug: bool) -> bool {
    let a = &items[i];
    let b = &items[j];

    // Compute intersection area
    let ix_left = a.x.max(b.x);
    let ix_right = (a.x + a.width).min(b.x + b.width);
    let iy_top = a.y.max(b.y);
    let iy_bottom = (a.y + a.height).min(b.y + b.height);

    if ix_left >= ix_right || iy_top >= iy_bottom {
        return false; // no overlap
    }

    let intersection = (ix_right - ix_left) * (iy_bottom - iy_top);
    let area_a = a.width * a.height;
    let area_b = b.width * b.height;
    let smaller_area = area_a.min(area_b);

    // Strong overlap: >50% of the smaller item is covered. Guards against
    // dropping legitimate repeats of the same word elsewhere on the page —
    // true duplicate stamps overlap essentially 100%, unrelated repeats
    // share at most a sliver of slack loose-box area.
    if !(smaller_area > 0.0 && intersection / smaller_area > 0.5) {
        return false;
    }

    // Different lines must never dedupe, even with heavy loose-box overlap —
    // but only when the pair shows the tall-box pathology signature (one box
    // several times the height of the other, e.g. #486's 50pt line over a
    // 10pt line). Similarly-sized overlapping stamps are restamps/footer
    // overprints and keep the legacy dedupe, or repeated headers and tag
    // clouds would survive as duplicates.
    let ha = a.height.abs().max(1e-6);
    let hb = b.height.abs().max(1e-6);
    if ha.max(hb) > 2.5 * ha.min(hb) && !dedup_same_line(a, b) {
        if debug {
            eprintln!(
                "[extract-debug] DEDUP skip (different lines) i={i} text='{}' at ({:.1},{:.1} {}x{}) j={j} text='{}' at ({:.1},{:.1} {}x{})",
                a.text, a.x, a.y, a.width, a.height, b.text, b.x, b.y, b.width, b.height,
            );
        }
        return false;
    }

    if a.text == b.text {
        if debug {
            eprintln!(
                "[extract-debug] DEDUP exact-match drop i={i} text='{}' at ({:.1},{:.1} {}x{}) in favor of j={j} at ({:.1},{:.1} {}x{}) overlap_ratio={:.2}",
                a.text,
                a.x,
                a.y,
                a.width,
                a.height,
                b.x,
                b.y,
                b.width,
                b.height,
                intersection / smaller_area
            );
        }
        return true;
    }

    // Dotted leaders are decoration, not a text layer: a value that shares an
    // item with the dots under its label, or that has a dot run painted under
    // it, would otherwise read as overpainted (#622). Only items that still
    // match once the leaders are gone are the same content.
    let (sa, sb) = (strip_leader_runs(&a.text), strip_leader_runs(&b.text));
    if (sa != a.text || sb != b.text) && sa != sb {
        if debug {
            eprintln!(
                "[extract-debug] DEDUP skip (leader) i={i} text='{}' j={j} text='{}'",
                a.text, b.text
            );
        }
        return false;
    }

    // Different text but strong overlap: likely overpainted text layers
    // (e.g. old/new branding); keep the later one (on top in paint order).
    // Skip when sizes differ wildly (area ratio > 5x) — a small cell value
    // inside a row-spanning dotted leader is separate content, not a layer.
    let larger_area = area_a.max(area_b);
    if larger_area / smaller_area > 5.0 {
        if debug {
            eprintln!(
                "[extract-debug] DEDUP skip (area ratio {:.1}x) i={i} text='{}' j={j} text='{}'",
                larger_area / smaller_area,
                a.text,
                b.text
            );
        }
        return false;
    }
    if debug {
        eprintln!(
            "[extract-debug] DEDUP overlap drop i={i} text='{}' at ({:.1},{:.1} {}x{}) in favor of j={j} text='{}' at ({:.1},{:.1} {}x{}) overlap_ratio={:.2}",
            a.text,
            a.x,
            a.y,
            a.width,
            a.height,
            b.text,
            b.x,
            b.y,
            b.width,
            b.height,
            intersection / smaller_area
        );
    }
    true
}

/// `t` with every run of 4+ leader characters (`.` `_` `·` `…`, spaces
/// allowed between) removed and whitespace collapsed.
fn strip_leader_runs(t: &str) -> String {
    let leader = |ch: char| matches!(ch, '.' | '_' | '\u{00B7}' | '\u{2026}');
    if !t.contains(leader) {
        return t.to_string();
    }
    let chars: Vec<char> = t.chars().collect();
    let mut out = String::with_capacity(t.len());
    let mut i = 0;
    while i < chars.len() {
        if leader(chars[i]) {
            let mut j = i;
            let mut n = 0;
            while j < chars.len() && (leader(chars[j]) || chars[j] == ' ') {
                n += leader(chars[j]) as usize;
                j += 1;
            }
            if n >= 4 {
                out.push(' ');
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out == t.split_whitespace().collect::<Vec<_>>().join(" ") {
        t.to_string()
    } else {
        out
    }
}

/// Remove items an overlapping later item duplicates or overpaints.
///
/// An item is dropped iff *some later item* passes
/// [`dedup_pair_drops_earlier`] — drops only ever hit the earlier item of a
/// pair, so the result is independent of comparison order and the search can
/// consult a uniform spatial grid: only items whose bounding boxes can
/// intersect are ever compared. This must stay near-linear — single-page CAD
/// exports and receipt ribbons reach 10⁵–10⁶ items, and this pass runs while
/// holding the process-global PDFium lock.
///
/// Diagonal (non-right-angle) text never participates: its *loose*
/// axis-aligned bounding box — the hull of a rotated glyph run — is far
/// larger than the ink, so two stacked lines of the same skewed block report
/// heavy bbox overlap even though the glyphs never touch. True duplicate
/// stamps are upright and still handled.
fn dedup_overlapping_items(items: &mut Vec<TextItem>, debug: bool) {
    if items.len() < 2 {
        return;
    }

    let upright: Vec<u32> = (0..items.len())
        .filter(|&i| !is_diagonal_rotation(items[i].rotation))
        .map(|i| i as u32)
        .collect();
    if upright.len() < 2 {
        return;
    }

    let (sum_w, sum_h) = upright.iter().fold((0.0f64, 0.0f64), |(w, h), &i| {
        let it = &items[i as usize];
        (w + it.width.max(0.0) as f64, h + it.height.max(0.0) as f64)
    });
    let avg_dim = ((sum_w + sum_h) / (2 * upright.len()) as f64) as f32;
    let cell = avg_dim.clamp(DEDUP_MIN_CELL_SIZE, DEDUP_MAX_CELL_SIZE);
    let cell_range = |it: &TextItem| -> (i32, i32, i32, i32) {
        (
            (it.x / cell).floor() as i32,
            ((it.x + it.width) / cell).floor() as i32,
            (it.y / cell).floor() as i32,
            ((it.y + it.height) / cell).floor() as i32,
        )
    };

    let mut grid: std::collections::HashMap<(i32, i32), Vec<u32>> =
        std::collections::HashMap::new();
    let mut oversized: Vec<u32> = Vec::new();
    for &idx in &upright {
        let (cx0, cx1, cy0, cy1) = cell_range(&items[idx as usize]);
        let cells = (cx1 as i64 - cx0 as i64 + 1) * (cy1 as i64 - cy0 as i64 + 1);
        if cells > DEDUP_MAX_CELLS_PER_ITEM {
            oversized.push(idx);
            continue;
        }
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                grid.entry((cx, cy)).or_default().push(idx);
            }
        }
    }

    let mut keep = vec![true; items.len()];
    // Generation stamps so a candidate sharing several cells with the current
    // item is only tested once.
    let mut last_seen = vec![u32::MAX; items.len()];
    for (generation, &i) in upright.iter().enumerate() {
        let i = i as usize;
        let generation = generation as u32;
        last_seen[i] = generation;
        let mut check = |j: u32, keep_i: &mut bool| -> bool {
            let j = j as usize;
            if j <= i || last_seen[j] == generation {
                return false;
            }
            last_seen[j] = generation;
            if dedup_pair_drops_earlier(items, i, j, debug) {
                *keep_i = false;
                return true; // i is gone, move to next i
            }
            false
        };
        let (cx0, cx1, cy0, cy1) = cell_range(&items[i]);
        let cells = (cx1 as i64 - cx0 as i64 + 1) * (cy1 as i64 - cy0 as i64 + 1);
        'search: {
            // An oversized item's cell walk would be huge; its overlap
            // partners are found by the exhaustive pass below instead.
            if cells <= DEDUP_MAX_CELLS_PER_ITEM {
                for cx in cx0..=cx1 {
                    for cy in cy0..=cy1 {
                        let Some(bucket) = grid.get(&(cx, cy)) else {
                            continue;
                        };
                        for &j in bucket {
                            if check(j, &mut keep[i]) {
                                break 'search;
                            }
                        }
                    }
                }
                for &j in &oversized {
                    if check(j, &mut keep[i]) {
                        break 'search;
                    }
                }
            } else {
                for &j in &upright {
                    if check(j, &mut keep[i]) {
                        break 'search;
                    }
                }
            }
        }
    }

    // A dot run painted under a label or value on its line is decoration;
    // the content stays (the pair predicate never lets a leader drop it).
    for &l in &upright {
        let l = l as usize;
        if !keep[l] || !is_pure_leader(&items[l]) {
            continue;
        }
        let covers = |c: u32| {
            let c = c as usize;
            c != l && leader_covered(&items[l], &items[c])
        };
        let (cx0, cx1, cy0, cy1) = cell_range(&items[l]);
        let cells = (cx1 as i64 - cx0 as i64 + 1) * (cy1 as i64 - cy0 as i64 + 1);
        let covered = if cells <= DEDUP_MAX_CELLS_PER_ITEM {
            (cx0..=cx1)
                .flat_map(|cx| (cy0..=cy1).map(move |cy| (cx, cy)))
                .filter_map(|k| grid.get(&k))
                .flatten()
                .chain(&oversized)
                .any(|&c| covers(c))
        } else {
            upright.iter().any(|&c| covers(c))
        };
        if covered {
            if debug {
                eprintln!(
                    "[extract-debug] DEDUP leader drop i={l} text='{}' under content",
                    items[l].text
                );
            }
            keep[l] = false;
        }
    }

    let mut idx = 0;
    items.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// A text item made only of leader runs (see [`strip_leader_runs`]).
fn is_pure_leader(it: &TextItem) -> bool {
    !it.text.trim().is_empty() && strip_leader_runs(&it.text).is_empty()
}

/// Is the pure leader `l` painted under the non-leader item `c` — same line,
/// more than half of the smaller box shared?
fn leader_covered(l: &TextItem, c: &TextItem) -> bool {
    if is_pure_leader(c) || c.text.trim().is_empty() || !dedup_same_line(l, c) {
        return false;
    }
    let w = (l.x + l.width).min(c.x + c.width) - l.x.max(c.x);
    let h = (l.y + l.height).min(c.y + c.height) - l.y.max(c.y);
    let smaller = (l.width * l.height).min(c.width * c.height);
    w > 0.0 && h > 0.0 && smaller > 0.0 && w * h / smaller > 0.5
}

/// True when `rotation` (degrees) is more than 2° off the nearest right angle
/// (0/90/180/270). A page's diagonal watermark/stamp text
/// is classified identically on both sides.
fn is_diagonal_rotation(rotation: f32) -> bool {
    let nearest_right_angle = (rotation / 90.0).round() * 90.0;
    (rotation - nearest_right_angle).abs() > 2.0
}

/// Apply caller-requested content filters to already-extracted (and
/// OCR-merged) pages, in place, just before grid projection:
///
/// * `skip_diagonal` drops skewed text (watermarks, rotated stamps).
/// * `crop_box` keeps only items lying *entirely* inside the surviving page
///   region — fractions cropped from each side, top-left origin.
///
/// Running here (after OCR merge, before projection) means both native and
/// OCR-sourced items are filtered and removed text never reaches the output.
/// No-op when neither filter is requested.
pub(crate) fn apply_content_filters(
    pages: &mut [LitePage],
    crop_box: Option<&crate::config::CropBox>,
    skip_diagonal: bool,
) {
    if crop_box.is_none() && !skip_diagonal {
        return;
    }
    for page in pages.iter_mut() {
        if skip_diagonal {
            page.text_items
                .retain(|it| !is_diagonal_rotation(it.rotation));
        }
        if let Some(cb) = crop_box {
            let w = page.page_width;
            let h = page.page_height;
            let min_x = cb.left * w;
            let max_x = (1.0 - cb.right) * w;
            let min_y = cb.top * h;
            let max_y = (1.0 - cb.bottom) * h;
            page.text_items.retain(|it| {
                it.x >= min_x
                    && it.x + it.width <= max_x
                    && it.y >= min_y
                    && it.y + it.height <= max_y
            });
        }
    }
}

/// What the reader sees as a character's rotation, in degrees, from PDFium's char angle.
///
/// PDFium's per-char angle comes from the char matrix (Tm × CTM, including
/// horizontal scaling) and ignores the sign of the font size. A negative `Tf`
/// operand scales glyph space by -1 on both axes, i.e. a 180° rotation, so a
/// page that pairs a y-flipped CTM and `-100 Tz` with a negative font size
/// renders perfectly upright while PDFium reports 180°. Fold the font-size
/// sign back in.
fn char_rotation_deg(angle_rad: f32, font_size: f32, page_rotation: i32) -> f32 {
    if angle_rad < 0.0 {
        return 0.0;
    }
    let visual = if font_size < 0.0 {
        angle_rad + std::f32::consts::PI
    } else {
        angle_rad
    };
    adjust_angle_for_rotation(visual, page_rotation).to_degrees()
}

/// The frame a run's characters are compared in while it is assembled.
///
/// The run assembly below is written for horizontal text: gaps are measured
/// along x, and a glyph that sits lower marks a wrapped line. A run turned a
/// quarter turn advances along y instead, so in viewport coordinates its word
/// gaps were read from the glyphs' ink heights, and a run reading top to
/// bottom was cut at every glyph (each one sits "below" the last). Such a
/// run's boxes are turned into its own reading frame first (x along the
/// baseline, y towards the next line) and its item is turned back in `flush`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RunFrame {
    /// Horizontal text, and any angle that is not a quarter turn: viewport coordinates.
    #[default]
    Viewport,
    /// Rotation 90: reads top to bottom, lines stack right to left.
    Down,
    /// Rotation 270: reads bottom to top, lines stack left to right.
    Up,
}

impl RunFrame {
    fn of(rotation_deg: f32) -> Self {
        if (rotation_deg - 90.0).abs() <= 2.0 {
            RunFrame::Down
        } else if (rotation_deg - 270.0).abs() <= 2.0 {
            RunFrame::Up
        } else {
            RunFrame::Viewport
        }
    }

    /// A viewport point's distance towards the next line, the frame's y.
    fn y_of(self, x: f32, y: f32) -> f32 {
        match self {
            RunFrame::Viewport => y,
            RunFrame::Down => -x,
            RunFrame::Up => x,
        }
    }

    fn to_frame(self, r: &RectF) -> RectF {
        match self {
            RunFrame::Viewport => *r,
            RunFrame::Down => RectF {
                left: r.top,
                top: -r.right,
                right: r.bottom,
                bottom: -r.left,
            },
            RunFrame::Up => RectF {
                left: -r.bottom,
                top: r.left,
                right: -r.top,
                bottom: r.right,
            },
        }
    }

    fn to_viewport(self, r: &RectF) -> RectF {
        match self {
            RunFrame::Viewport => *r,
            RunFrame::Down => RectF {
                left: -r.bottom,
                top: r.left,
                right: -r.top,
                bottom: r.right,
            },
            RunFrame::Up => RectF {
                left: r.top,
                top: -r.right,
                right: r.bottom,
                bottom: -r.left,
            },
        }
    }
}

/// Adjust character angle for page rotation.
/// PDFium returns counter-clockwise angle in PDF space; page /Rotate is clockwise.
fn adjust_angle_for_rotation(angle_rad: f32, page_rotation: i32) -> f32 {
    use std::f32::consts::PI;
    let mut a = angle_rad;
    match page_rotation {
        1 => a -= 3.0 * PI / 2.0, // 90°
        2 => a -= PI,             // 180°
        3 => a -= PI / 2.0,       // 270°
        _ => {}
    }
    a = a.rem_euclid(2.0 * PI);
    // Float error can leave a full turn a hair under 2π (e.g. π + PDFium's
    // 3.1415925), which would surface as 359.99998° instead of 0°.
    if 2.0 * PI - a < 1e-4 {
        a = 0.0;
    }
    a
}

/// Decompose scale factors from a 2D affine matrix.
/// Computes eigenvalues of M^T * M.
pub(crate) fn decompose_scale(m: &pdfium::Matrix) -> (f32, f32) {
    let (a, b, c, d) = (m.a as f64, m.b as f64, m.c as f64, m.d as f64);
    // M^T * M
    let mt_a = a * a + b * b;
    let mt_b = a * c + b * d;
    let mt_d = c * c + d * d;
    let first = (mt_a + mt_d) / 2.0;
    let disc = ((mt_a + mt_d).powi(2) - 4.0 * (mt_a * mt_d - mt_b * mt_b)).sqrt() / 2.0;
    let sx = (first + disc).sqrt();
    let sy = (first - disc).sqrt();
    let sx = if sx.is_nan() { 1.0 } else { sx };
    let sy = if sy.is_nan() { 1.0 } else { sy };
    (sx as f32, sy as f32)
}

/// Missing-space recovery threshold for one character step, and whether tight
/// per-font calibration overrode the font's declared space width.
fn space_recovery_threshold(space_w: f32, em_vp: f32, calibrated: Option<f32>) -> (f32, bool) {
    if space_w > 0.0 {
        // Tight setting squeezes word spaces below the font's space advance
        // (2.3pt gaps against a 4.2pt space fused "believeIamjust"); the spaces
        // the page does print say how wide its word spaces really are. Floor at
        // max(0.35 * space_w, 0.12 * em_vp) so condensed/overlapping spaces in
        // another part of the page never collapse `thresh` into intra-word kerning.
        let floor = (0.35 * space_w).max(0.12 * em_vp);
        match calibrated {
            Some(cal) if cal < 0.7 * space_w && cal >= floor => (cal, true),
            _ => (0.7 * space_w, false),
        }
    } else {
        // No space-glyph metric: fall back to a fixed em fraction when we lack
        // enough samples for the font.
        (
            calibrated
                .map(|cal| cal.max(0.12 * em_vp))
                .unwrap_or(0.35 * em_vp),
            false,
        )
    }
}

/// Returns true only when re-running extraction with final per-font calibration
/// would flip at least one pass-1 missing-space decision; otherwise pass 2 is
/// guaranteed to emit the exact same items.
fn needs_calibration_repass(
    tight_spacing: bool,
    seeded: bool,
    space_checks: &[(String, f32, f32, f32, bool)],
    font_space_cal: &SpaceCal,
) -> bool {
    tight_spacing
        && !seeded
        && space_checks
            .iter()
            .any(|(fk, loose_gap, em_vp, space_w, recovered_p1)| {
                let cal = font_space_cal
                    .get(fk)
                    .and_then(FontSpaceCal::median)
                    .map(|ratio| 0.7 * ratio * *em_vp);
                let (thresh, _) = space_recovery_threshold(*space_w, *em_vp, cal);
                let recovered_p2 = thresh > 0.0 && *loose_gap > thresh;
                recovered_p2 != *recovered_p1
            })
}

/// Minimum genuine-space samples required before trusting per-font calibration.
const MIN_SPACE_CAL_SAMPLES: usize = 6;

/// Maximum genuine-space samples retained per font for calibration.
const MAX_SPACE_CAL_SAMPLES: usize = 512;

/// Per-font empirical space-width samples kept sorted so median lookup is O(1).
#[derive(Default)]
struct FontSpaceCal {
    samples: Vec<f32>,
}

impl FontSpaceCal {
    fn push(&mut self, value: f32) {
        if self.samples.len() >= MAX_SPACE_CAL_SAMPLES {
            return;
        }
        let pos = self
            .samples
            .partition_point(|x| x.total_cmp(&value) == std::cmp::Ordering::Less);
        self.samples.insert(pos, value);
    }

    fn median(&self) -> Option<f32> {
        if self.samples.len() < MIN_SPACE_CAL_SAMPLES {
            return None;
        }
        let mid = self.samples.len() / 2;
        if self.samples.len().is_multiple_of(2) {
            Some((self.samples[mid - 1] + self.samples[mid]) / 2.0)
        } else {
            Some(self.samples[mid])
        }
    }
}

/// Type0 fonts and their CID descendants: their character codes are CIDs
/// (glyph ids under Identity-H), which carry no Unicode meaning on their own.
fn is_composite_font(font_type: FontType) -> bool {
    matches!(
        font_type,
        FontType::Type0 | FontType::CidType0 | FontType::CidType2
    )
}

/// Composite fonts on the page (by `FPDF_FONT` handle) whose character codes
/// are Unicode: nearly every glyph PDFium did map has `unicode == char_code`.
/// Tesseract's GlyphLessFont (the invisible text layer of OCR'd scans) is the
/// common case: its identity ToUnicode range still leaves some glyphs (curly
/// quotes, dashes, minus) flagged as unmapped, yet their raw codes are correct.
fn unicode_coded_composite_fonts(
    text_page: &TextPage,
    char_count: i32,
) -> std::collections::HashSet<usize> {
    // font handle -> (mapped glyphs, mapped glyphs with unicode == char_code)
    let mut tally: std::collections::HashMap<usize, (usize, usize)> =
        std::collections::HashMap::new();
    let mut last_obj = None;
    let mut last_font = None;
    for i in 0..char_count {
        let ch = text_page.char_at_unchecked(i);
        if ch.is_generated() || ch.has_unicode_map_error() {
            continue;
        }
        let unicode = ch.unicode();
        if unicode <= 0x20 {
            continue;
        }
        let obj = ch.text_object();
        if obj != last_obj {
            last_obj = obj;
            last_font = obj
                .and_then(|o| unsafe { Font::from_text_object(o) })
                .filter(|f| is_composite_font(f.font_type()))
                .map(|f| f.handle() as usize);
        }
        if let Some(font) = last_font {
            let (mapped, same) = tally.entry(font).or_default();
            *mapped += 1;
            *same += (unicode == ch.char_code()) as usize;
        }
    }
    tally
        .into_iter()
        .filter(|&(_, (mapped, same))| mapped >= 3 && same * 10 >= mapped * 9)
        .map(|(font, _)| font)
        .collect()
}

/// Check if a font is "buggy" based on its name and type.
pub(crate) fn is_buggy_font(font_name: &str, font_type: FontType) -> bool {
    // TrueType subset fonts: name starts with "TT" or contains "+TT"
    if font_name.starts_with("TT") || font_name.contains("+TT") {
        return true;
    }
    // Type1 fonts with 6-char prefix + underscore: "ABCDEF_..."
    if font_type == FontType::Type1 && font_name.len() >= 7 {
        let bytes = font_name.as_bytes();
        if bytes[6] == b'_' {
            return true;
        }
    }
    false
}

/// Check if a Unicode codepoint indicates buggy encoding.
/// C0 controls (<=0x1F), DEL + C1 controls (0x7F-0x9F), and the private use area.
/// None of these are ever legitimate rendered text; C1 controls in particular
/// are emitted by a common class of subset fonts that mangle ToUnicode into
/// the 0x80-0x9F range.
pub(crate) fn is_buggy_codepoint(unicode: u32) -> bool {
    unicode <= 0x1F || (0x7F..=0x9F).contains(&unicode) || (unicode > 0xE000 && unicode <= 0xF8FF)
}

fn color_to_argb_hex(c: &pdfium::Color) -> String {
    format!("{:02x}{:02x}{:02x}{:02x}", c.a, c.r, c.g, c.b)
}

/// Per-page glyph-name-based unicode recovery (fork API).
///
/// When a font has no /ToUnicode CMap, PDFium derives unicode from the
/// encoding alone — garbage for custom/Identity encodings (Mode 10 glyph
/// soup), and guessed control-code expansions for ligatures (Mode 16). The
/// PostScript glyph name the font assigns to the charcode (from /Encoding
/// /Differences or the embedded font program) resolved against the Adobe
/// Glyph List is the authoritative signal in both cases.
struct GlyphDecoder<'a> {
    fonts: std::collections::HashMap<usize, FontGlyphInfo>,
    /// Chars arrive in runs per text object; cache the last object's font key
    /// to skip the FPDFTextObj_GetFont FFI call on the common path.
    last_obj: usize,
    last_key: usize,
    /// Font handles whose /ToUnicode the prescan flagged as garbage (high
    /// fraction of control/PUA unicodes across the page).
    garbage_fonts: std::collections::HashSet<usize>,
    /// Optional last-resort recovery hook for untrusted glyphs that the
    /// built-in glyph-name / reverse-cmap recovery could not decode.
    resolver: Option<&'a dyn crate::GlyphResolver>,
    debug: bool,
}

struct FontGlyphInfo {
    font: Font,
    /// No /ToUnicode and no standard base encoding (or the prescan flagged
    /// the ToUnicode as garbage): PDFium's unicode values for this font are
    /// untrusted, so every charcode gets a recovery try.
    untrusted: bool,
    /// The font's name matches the buggy-subset heuristic while
    /// declaring a *standard* base encoding (e.g. MacRomanEncoding) — the
    /// encoding is a lie, so PDFium derives glyph names from it that are just
    /// as wrong as the unicode. Skip glyph-name recovery for these and rely on
    /// the embedded cmap / outline-hash resolver instead (matches the C path,
    /// which ignores glyph names for `PARSE_TEXT_FONT_BUGGY` fonts).
    encoding_lies: bool,
    /// charcode → resolved replacement text (None = unrecoverable)
    cache: std::collections::HashMap<u32, Option<String>>,
    /// Lazily-built glyph_index → unicode map from the embedded font
    /// program's cmap table (None = not yet built, Some(None) = unavailable).
    reverse_cmap: Option<Option<std::collections::HashMap<u32, u32>>>,
}

impl<'a> GlyphDecoder<'a> {
    fn new(
        debug: bool,
        garbage_fonts: std::collections::HashSet<usize>,
        resolver: Option<&'a dyn crate::GlyphResolver>,
    ) -> Self {
        Self {
            fonts: std::collections::HashMap::new(),
            garbage_fonts,
            resolver,
            last_obj: 0,
            last_key: 0,
            debug,
        }
    }

    /// Returns replacement text for this char when its glyph name resolves
    /// and the current unicode is suspicious (control/PUA/sentinel/map-error)
    /// or the font's unicode mapping is untrusted altogether.
    fn decode(&mut self, cv: &CharView<'_, '_>, unicode: u32) -> Option<&str> {
        // Include U+00A4 (¤): legacy ISO-8859-1/15 PDFs routinely write <00A4>
        // in ToUnicode for a glyph whose font program actually names it "Euro"
        // (U+20AC). Checking the glyph name / embedded cmap resolves "Euro" ->
        // "€" deterministically while leaving genuine "currency" glyphs as "¤".
        let cheap_suspicious = matches!(unicode, 0 | 0x00A4 | 0xFFFE | 0xFFFF)
            || (unicode < 0x20 && !matches!(unicode, 0x09 | 0x0A | 0x0D))
            || (0xE000..=0xF8FF).contains(&unicode);

        let obj_ptr = cv.text_object()?;
        let obj = obj_ptr as usize;
        let key = if obj == self.last_obj {
            self.last_key
        } else {
            let font = unsafe { Font::from_text_object(obj_ptr) }?;
            let key = font.handle() as usize;
            let debug = self.debug;
            let garbage = self.garbage_fonts.contains(&key);
            self.fonts.entry(key).or_insert_with(|| {
                let has_to_unicode = font.has_to_unicode();
                let encoding = font.encoding();
                // Embedded subset fonts whose name matches the "buggy
                // font" heuristic (TrueType `+TT` / Type1 `......_` subset tags)
                // routinely lie about their encoding: a standard base encoding
                // (e.g. MacRomanEncoding) decodes to a shifted alphabet because
                // the embedded glyph program doesn't follow it. PDFium's unicode
                // for these looks plausible (printable letters), so the cheap
                // per-glyph suspicion checks never fire — flag the whole font
                // untrusted so every glyph goes through recovery. Mirrors the C
                // path's `PARSE_TEXT_FONT_BUGGY` name flagging (embedded &&
                // isBuggyFont).
                let name_buggy = font.is_embedded()
                    && font
                        .base_name()
                        .is_some_and(|name| is_buggy_font(&name, font.font_type()));
                let untrusted = garbage
                    || name_buggy
                    || (!has_to_unicode
                        && !matches!(
                            encoding.as_deref(),
                            Some("WinAnsiEncoding")
                                | Some("MacRomanEncoding")
                                | Some("MacExpertEncoding")
                                | Some("StandardEncoding")
                        ));
                if debug {
                    eprintln!(
                        "[glyph] font={:?} to_unicode={} encoding={:?} garbage={} name_buggy={} untrusted={}",
                        font.base_name(),
                        has_to_unicode,
                        encoding,
                        garbage,
                        name_buggy,
                        untrusted
                    );
                }
                FontGlyphInfo {
                    font,
                    untrusted,
                    encoding_lies: name_buggy,
                    cache: std::collections::HashMap::new(),
                    reverse_cmap: None,
                }
            });
            self.last_obj = obj;
            self.last_key = key;
            key
        };
        let info = self.fonts.get_mut(&key)?;

        // map-error FFI check is the expensive part of "suspicious"; only
        // consult it when the cheap checks and font trust don't decide.
        if !info.untrusted && !cheap_suspicious && !cv.has_unicode_map_error() {
            return None;
        }
        let debug = self.debug;
        let resolver = self.resolver;

        let char_code = cv.char_code();
        let encoding_lies = info.encoding_lies;
        let FontGlyphInfo {
            font,
            cache,
            reverse_cmap,
            ..
        } = info;
        let resolved = cache
            .entry(char_code)
            .or_insert_with(|| {
                let name = font.char_glyph_name(char_code);
                // Glyph names of buggy-subset fonts are derived from a lying
                // base encoding, so they mis-decode exactly like PDFium's
                // unicode (e.g. charcode 0x53 → name "S" but the glyph draws
                // 'R'). Skip name recovery for them so the embedded-cmap /
                // outline-hash resolver below — the only trustworthy signals —
                // get the chance to correct the glyph.
                let resolved = if encoding_lies {
                    None
                } else {
                    name.as_deref()
                        .and_then(resolve_glyph_name)
                        .filter(|r| r.chars().all(|c| !c.is_control()))
                };
                // Fallback: reverse-map the glyph index through the embedded
                // font program's own cmap table.
                let resolved = resolved.or_else(|| {
                    let glyph = font.char_glyph_index(char_code)?;
                    let map = reverse_cmap
                        .get_or_insert_with(|| {
                            let data = font.font_data();
                            let map = data.as_deref().and_then(crate::font_cmap::reverse_cmap);
                            if debug {
                                eprintln!(
                                    "[glyph] reverse_cmap build: data={:?} bytes, entries={:?}",
                                    data.as_ref().map(|d| d.len()),
                                    map.as_ref().map(|m| m.len())
                                );
                            }
                            map
                        })
                        .as_ref()?;
                    let u = *map.get(&glyph)?;
                    if (0xE000..=0xF8FF).contains(&u) {
                        return None;
                    }
                    // Synthetic subset cmaps just echo the charcode back
                    // (charcode-identity, not semantic unicode). A recovery
                    // that "resolves" to the charcode itself is that
                    // signature, not a real mapping — keep PDFium's value.
                    if u == char_code && u != unicode {
                        return None;
                    }
                    let c = char::from_u32(u).filter(|c| !c.is_control())?;
                    Some(match crate::glyph_names::presentation_form_expansion(c) {
                        Some(s) => s.to_string(),
                        None => c.to_string(),
                    })
                });
                // Last resort: hand the glyph's vector outline to the injected
                // resolver. Only reached for untrusted glyphs the deterministic 
                // recovery above could not decode.
                let resolved = resolved.or_else(|| {
                    let resolver = resolver?;
                    let segments =
                        font.glyph_path_segments(char_code, crate::GLYPH_RESOLVER_FONT_SIZE)?;
                    let text = resolver.resolve(&segments)?;
                    if text.is_empty() || text.chars().any(|c| c.is_control()) {
                        return None;
                    }
                    if debug {
                        eprintln!("[glyph] cc=0x{char_code:04X} resolver -> {text:?}");
                    }
                    Some(text)
                });
                if debug {
                    eprintln!(
                        "[glyph] cc=0x{char_code:04X} unicode=0x{unicode:04X} name={name:?} -> {resolved:?}"
                    );
                }
                resolved
            });
        // Don't double-expand a ligature PDFium already split. With no
        // /ToUnicode, PDFium derives per-char unicodes from the glyph names
        // itself, expanding a single ligature glyph (e.g. the "fi" glyph at
        // char_code 0x02) into separate 'f' and 'i' TextChar entries that all
        // share that one char_code. Resolving the multi-char glyph name ("fi")
        // once per entry would emit "fi"+"fi" → "fifind". When PDFium already
        // gave a clean (non-suspicious) char that is part of the resolved
        // string, it has done the expansion — keep its char. Suspicious-char
        // recoveries (control-code ligatures, glyph soup) still expand.
        if let Some(r) = resolved.as_deref()
            && r.chars().count() > 1
            && !cheap_suspicious
            && let Some(u) = char::from_u32(unicode)
            && r.contains(u)
        {
            return None;
        }
        resolved.as_deref()
    }
}

const ARABIC_LAM: u32 = 0x0644;

/// How far (points) past a word's rightmost letter a combining mark may sit and still belong
/// to the letter just before the word (see `SegmentBuilder::place_rtl_mark`).
const RTL_MARK_REACH: f32 = 3.0;

/// `s` with its grapheme clusters (a base and the combining marks after it) in reverse order.
fn reverse_clusters(s: &str) -> String {
    let mut clusters: Vec<String> = Vec::new();
    for ch in s.chars() {
        match clusters.last_mut() {
            Some(last) if is_combining_mark(ch) => last.push(ch),
            _ => clusters.push(ch.to_string()),
        }
    }
    clusters.reverse();
    clusters.concat()
}

/// Combining marks of the Hebrew and Arabic blocks (points, cantillation, harakat).
fn is_rtl_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7
        | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8 | 0x06EA..=0x06ED)
}

/// Alef and its hamza / madda forms, the second letter of a lam-alef ligature.
fn is_alef(u: u32) -> bool {
    matches!(u, 0x0622 | 0x0623 | 0x0625 | 0x0627)
}

/// Logical order for lam + alef chars that share a char code but not a glyph box, such as the
/// chars of an /ActualText span, which PDFium can also hand back alef first ("األثاث" for
/// "الأثاث", crbug.com/582704055). Split glyphs are handled by [`glyph_logical_order`].
/// Separate alef and lam glyphs (the article "ال") carry different codes and are left alone.
fn lam_alef_order(text_page: &TextPage, i: i32, char_count: i32, unicode: u32, code: u32) -> u32 {
    // A shared code alone does not make one glyph: every /ActualText char has code 0, and
    // Chrome / Skia give each glyph its own one-char span ("پالود" drawn letter by letter).
    let object = text_page.char_at_unchecked(i).object_id();
    let shares_glyph = |j: i32| {
        (0..char_count)
            .contains(&j)
            .then(|| {
                let c = text_page.char_at_unchecked(j);
                (c.char_code() == code && c.object_id() == object).then(|| c.unicode())
            })
            .flatten()
    };
    if is_alef(unicode) && shares_glyph(i + 1) == Some(ARABIC_LAM) {
        return ARABIC_LAM;
    }
    if unicode == ARABIC_LAM
        && let Some(prev) = shares_glyph(i - 1).filter(|&u| is_alef(u))
    {
        return prev;
    }
    unicode
}

/// How PDFium's bidi pass (`CFX_BidiChar::AppendChar`) classes a char when it puts a line into
/// reading order. Runs of `Right` chars, and of `Neutral` chars between them, are reversed one
/// char at a time; `LeftWeak` runs (marks, digits, number separators) and `Left` runs keep
/// their order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PdfiumBidi {
    Left,
    LeftWeak,
    Right,
    Neutral,
}

fn pdfium_bidi(u: u32) -> PdfiumBidi {
    let Some(c) = char::from_u32(u) else {
        return PdfiumBidi::Neutral;
    };
    let weak = unicode_normalization::char::is_combining_mark(c)
        // EN / AN digits and number signs
        || c.is_ascii_digit()
        || matches!(u, 0x0600..=0x0605 | 0x0660..=0x066C | 0x06DD | 0x06F0..=0x06F9 | 0x08E2)
        // ET, CS, ES
        || matches!(c, '#' | '$' | '%' | '+' | '-' | ',' | '.' | '/' | ':' | '\u{00A0}'
            | '\u{00B0}' | '\u{2030}' | '\u{2212}' | '\u{060C}')
        // BN: zero-width and format controls (ZWNJ / ZWJ inside Arabic ligatures)
        || matches!(u, 0x00AD | 0x200B..=0x200D | 0x2060..=0x2064 | 0xFEFF);
    if weak {
        PdfiumBidi::LeftWeak
    } else if crate::bidi::is_rtl_char(c) && !matches!(u, 0xFD3E | 0xFD3F) {
        PdfiumBidi::Right
    } else if c.is_alphabetic() {
        PdfiumBidi::Left
    } else {
        PdfiumBidi::Neutral
    }
}

/// The bracket PDFium swaps a char for when it adds it to a right-to-left run (its mirror
/// table is an involution on these, so the same swap undoes it).
fn bidi_mirror(u: u32) -> u32 {
    let pair = |a: char, b: char| [(u32::from(a), u32::from(b)), (u32::from(b), u32::from(a))];
    [
        pair('(', ')'),
        pair('[', ']'),
        pair('{', '}'),
        pair('<', '>'),
        pair('«', '»'),
        pair('‹', '›'),
    ]
    .into_iter()
    .flatten()
    .find_map(|(from, to)| (from == u).then_some(to))
    .unwrap_or(u)
}

/// Letter sequences PDFium writes for one presentation-form ligature char (U+FEFB lam-alef,
/// U+FDF2 "الله", ...). PDFium splits such a char into its NFKC letters in reading order, all
/// with the glyph's char code and box, so they look like a split /ToUnicode entry but are
/// already in the right order.
fn is_presentation_ligature(units: &[u32]) -> bool {
    use unicode_normalization::UnicodeNormalization;
    static LIGATURES: std::sync::OnceLock<std::collections::HashSet<Vec<u32>>> =
        std::sync::OnceLock::new();
    LIGATURES
        .get_or_init(|| {
            (0x0675..=0x0678)
                .chain(0xFB1D..=0xFDFF)
                .chain(0xFE70..=0xFEFC)
                .filter_map(char::from_u32)
                .map(|c| std::iter::once(c).nfkc().map(u32::from).collect::<Vec<_>>())
                .filter(|letters| letters.len() > 1)
                .collect()
        })
        .contains(units)
}

/// Reading order of the code points of one glyph, given in the order PDFium reports them, or
/// None when that order is already right. PDFium splits a glyph whose /ToUnicode entry has
/// several code points into one char per code point, in /ToUnicode (reading) order, then puts
/// the right-to-left line into reading order without regard to glyphs: within the glyph, its
/// bidi runs ([`PdfiumBidi`]) come back in reverse order, right-to-left and neutral runs
/// reversed char by char (brackets mirrored), marks and digits in their own order. So "في"
/// comes back "يف", "اللّه" "هّللا", "لاً" "ًال" and "ب١٢" "١٢ب" (crbug.com/575985355). This
/// undoes that. Glyphs with no right-to-left letter ("fi", "ffi", digits, a lone mark) are left
/// alone.
fn glyph_logical_order(units: &[u32]) -> Option<Vec<u32>> {
    if units.len() < 2 || is_presentation_ligature(units) {
        return None;
    }
    let classes: Vec<PdfiumBidi> = units.iter().map(|&u| pdfium_bidi(u)).collect();
    if !classes.contains(&PdfiumBidi::Right) {
        return None;
    }
    let mut runs: Vec<(PdfiumBidi, &[u32])> = Vec::new();
    let mut start = 0;
    for k in 1..=units.len() {
        if k == units.len() || classes[k] != classes[start] {
            runs.push((classes[start], &units[start..k]));
            start = k;
        }
    }
    let mut order = Vec::with_capacity(units.len());
    for &(class, run) in runs.iter().rev() {
        match class {
            PdfiumBidi::Right | PdfiumBidi::Neutral => {
                order.extend(run.iter().rev().map(|&u| bidi_mirror(u)))
            }
            PdfiumBidi::Left | PdfiumBidi::LeftWeak => order.extend_from_slice(run),
        }
    }
    (order != units).then_some(order)
}

/// Longest glyph whose chars [`GlyphOrder`] reorders. Real ligatures ("صلى الله عليه وسلم" as
/// one glyph) stay well under it; a degenerate font repeating one code and box for a whole line
/// is left as PDFium reports it.
const MAX_GLYPH_CHARS: i32 = 32;

/// Reads a page's chars with the code points of each right-to-left ligature glyph in reading
/// order ([`glyph_logical_order`]), as the chars are visited first to last. The chars of one
/// glyph are the consecutive chars with its char code and its exact box; two copies of the same
/// glyph side by side share a code but not a box. A glyph is worked out once, at its first
/// right-to-left char, and its other chars read from that. Chars that share a code but not a
/// box still go through [`lam_alef_order`].
#[derive(Default)]
pub(crate) struct GlyphOrder {
    /// the glyph last worked out: its first char's index and its code points in reading order
    glyph: Option<(i32, Vec<u32>)>,
}

impl GlyphOrder {
    /// Unicode of char `i` in reading order; `unicode` and `code` are the char's own.
    pub(crate) fn unicode(
        &mut self,
        text_page: &TextPage,
        i: i32,
        char_count: i32,
        unicode: u32,
        code: u32,
    ) -> u32 {
        if let Some((start, order)) = &self.glyph
            && (*start..*start + order.len() as i32).contains(&i)
        {
            return order[(i - start) as usize];
        }
        // Only right-to-left text has glyphs to reorder: Latin, digits and ASCII punctuation
        // return here without a call into PDFium.
        if unicode < 0x0590 {
            return unicode;
        }
        let shares_code = |j: i32| {
            (0..char_count).contains(&j) && text_page.char_at_unchecked(j).char_code() == code
        };
        if !(shares_code(i - 1) || shares_code(i + 1)) {
            return unicode;
        }
        let box_key = |b: pdfium::CharBox| (b.left, b.right, b.bottom, b.top);
        let Some(glyph_box) = text_page.char_at_unchecked(i).char_box().map(box_key) else {
            return lam_alef_order(text_page, i, char_count, unicode, code);
        };
        let in_glyph = |j: i32| {
            shares_code(j) && {
                let c = text_page.char_at_unchecked(j);
                !c.is_generated() && c.char_box().map(box_key) == Some(glyph_box)
            }
        };
        let (mut start, mut end) = (i, i + 1);
        while end - start <= MAX_GLYPH_CHARS && in_glyph(start - 1) {
            start -= 1;
        }
        while end - start <= MAX_GLYPH_CHARS && in_glyph(end) {
            end += 1;
        }
        if end - start < 2 || end - start > MAX_GLYPH_CHARS {
            return lam_alef_order(text_page, i, char_count, unicode, code);
        }
        let units: Vec<u32> = (start..end)
            .map(|j| {
                if j == i {
                    unicode
                } else {
                    text_page.char_at_unchecked(j).unicode()
                }
            })
            .collect();
        let at = (i - start) as usize;
        match glyph_logical_order(&units) {
            // the glyph's chars before this one have already been read as they are
            Some(order) if order[..at] == units[..at] => {
                let u = order[at];
                self.glyph = Some((start, order));
                u
            }
            _ => unicode,
        }
    }
}

/// Control/PUA/sentinel codepoints that signal a garbage /ToUnicode mapping.
fn is_suspicious_unicode(unicode: u32) -> bool {
    matches!(unicode, 0 | 0xFFFE | 0xFFFF) || unicode < 0x20 || (0xE000..=0xF8FF).contains(&unicode)
}

/// Prescan: flag fonts whose /ToUnicode maps a high fraction of chars into
/// control/PUA/sentinel codepoints — a structurally present but garbage CMap
/// (e.g. `text_simple__spd`). Chars from flagged fonts get glyph-name /
/// reverse-cmap recovery even when their individual unicode looks plausible.
fn detect_garbage_unicode_fonts(
    text_page: &TextPage,
    char_count: i32,
) -> std::collections::HashSet<usize> {
    // Cheap gate: a font is only flagged when some of its chars map into
    // suspicious codepoints, so a page with no suspicious unicode at all (the
    // overwhelmingly common case) can skip the per-char text-object and font
    // resolution below — one FFI call per char instead of three. The gate
    // scans all chars (a superset of what the counting pass considers), so an
    // all-clear here is an all-clear for the full pass.
    let any_suspicious = (0..char_count).any(|i| {
        let unicode = text_page.char_at_unchecked(i).unicode();
        !matches!(unicode, 0x09 | 0x0A | 0x0D | 0x20) && is_suspicious_unicode(unicode)
    });
    if !any_suspicious {
        return std::collections::HashSet::new();
    }

    let mut counts: std::collections::HashMap<usize, (u32, u32)> = std::collections::HashMap::new();
    let mut last_obj: usize = 0;
    let mut last_key: usize = 0;
    for i in 0..char_count {
        let ch = text_page.char_at_unchecked(i);
        if ch.is_generated() {
            continue;
        }
        let unicode = ch.unicode();
        if matches!(unicode, 0x09 | 0x0A | 0x0D | 0x20) {
            continue;
        }
        let Some(obj_ptr) = ch.text_object() else {
            continue;
        };
        let obj = obj_ptr as usize;
        let key = if obj == last_obj {
            last_key
        } else {
            let Some(font) = (unsafe { Font::from_text_object(obj_ptr) }) else {
                continue;
            };
            last_obj = obj;
            last_key = font.handle() as usize;
            last_key
        };
        let entry = counts.entry(key).or_insert((0, 0));
        entry.0 += 1;
        if is_suspicious_unicode(unicode) {
            entry.1 += 1;
        }
    }
    counts
        .into_iter()
        .filter(|&(_, (total, suspicious))| total >= 20 && suspicious * 10 >= total)
        .map(|(key, _)| key)
        .collect()
}

/// Whether a just-decoded glyph should count toward its item's unmapped-char
/// tally (which sets `TextItem::has_unicode_map_error` by majority vote in
/// `flush`).
fn counts_as_unmapped(recovered: bool, raw_map_error: bool) -> bool {
    !recovered && raw_map_error
}

/// Text metadata that is constant across one text object, captured once and
/// reused by every segment that starts inside it. Nearly all of
/// [`SegmentBuilder::start`]'s FFI round-trips and string allocations resolve
/// per-object or per-font constants; on dense pages (hundreds of thousands of
/// tiny text objects sharing a handful of fonts) re-deriving them at every
/// segment start dominated extraction time.
struct ObjTextMeta {
    font_name: Option<String>,
    font_flags: Option<i32>,
    font_weight: Option<i32>,
    /// Raw pdfium font size for the object; <= 0 means "unavailable" and the
    /// segment falls back to its loose-box height (resolved in `start`).
    font_size: f32,
    /// Ascent/descent at `font_size`. None when the font is missing or
    /// `font_size <= 0` (that case is recomputed per segment against the
    /// fallback size).
    font_ascent: Option<f32>,
    font_descent: Option<f32>,
    /// The font's ascent and descent per em, independent of any size or scale.
    font_em_metrics: Option<(f32, f32)>,
    /// Vertical scale of the char matrix (font_height = font_size * scale_y).
    scale_y: Option<f32>,
    /// Mirrors the pre-cache logic: only probed when the font has a base
    /// name, false otherwise.
    font_is_embedded: bool,
    /// Buggy-by-name verdict (embedded + known-bad name/type). Per-char buggy
    /// codepoint checks still run in the segment.
    font_name_is_buggy: bool,
    font: Option<Font>,
    fill_color: Option<String>,
    stroke_color: Option<String>,
    mcid: Option<i32>,
    /// Advance width of the ASCII space in this object's font, per em
    /// (mirrors [`pdfium::TextChar::font_space_width`]).
    font_space_width: Option<f32>,
}

/// Font-level constants shared by every text object using the same font,
/// keyed by `FPDF_FONT` handle.
struct FontMeta {
    base_name: Option<String>,
    /// Name/flags from `FPDFText_GetFontInfo`; the name is only used when the
    /// font exposes no base name.
    info_name: Option<String>,
    flags: Option<i32>,
    weight: Option<i32>,
    is_embedded: bool,
    name_is_buggy: bool,
    space_width_per_em: Option<f32>,
    /// The font's own ascent and descent per em (descriptor metrics at size 1).
    em_metrics: Option<(f32, f32)>,
}

#[derive(Default)]
struct ObjMetaCache {
    last_obj: usize,
    last: Option<std::rc::Rc<ObjTextMeta>>,
    fonts: std::collections::HashMap<usize, FontMeta>,
    /// (font handle, font_size bits) -> (ascent, descent).
    metrics: std::collections::HashMap<(usize, u32), (Option<f32>, Option<f32>)>,
    /// Packed ARGB -> hex string, shared across objects.
    colors: std::collections::HashMap<u32, String>,
}

impl ObjMetaCache {
    /// `obj_ptr` is the char's text object (from [`CharView::text_object`]),
    /// passed in so the batch path avoids the per-char FFI lookup.
    fn meta_for(
        &mut self,
        ch: &pdfium::TextChar,
        obj_ptr: Option<pdfium::pdfium_sys::FPDF_PAGEOBJECT>,
    ) -> std::rc::Rc<ObjTextMeta> {
        let key = obj_ptr.map_or(0, |p| p as usize);
        if key != 0
            && key == self.last_obj
            && let Some(meta) = &self.last
        {
            return std::rc::Rc::clone(meta);
        }
        let meta = std::rc::Rc::new(self.build(ch, obj_ptr));
        self.last_obj = key;
        self.last = Some(std::rc::Rc::clone(&meta));
        meta
    }

    fn hex(&mut self, c: &pdfium::Color) -> String {
        let key = u32::from_be_bytes([c.a, c.r, c.g, c.b]);
        self.colors
            .entry(key)
            .or_insert_with(|| color_to_argb_hex(c))
            .clone()
    }

    fn build(
        &mut self,
        ch: &pdfium::TextChar,
        obj_ptr: Option<pdfium::pdfium_sys::FPDF_PAGEOBJECT>,
    ) -> ObjTextMeta {
        let font = obj_ptr.and_then(|obj| unsafe { Font::from_text_object(obj) });
        let fs = ch.font_size() as f32;
        let mut font_name = None;
        let mut font_flags = None;
        let font_weight;
        let font_space_width;
        let mut font_is_embedded = false;
        let mut font_name_is_buggy = false;
        let mut font_ascent = None;
        let mut font_descent = None;
        let mut font_em_metrics = None;
        match &font {
            Some(f) => {
                let handle = f.handle() as usize;
                let fm = self.fonts.entry(handle).or_insert_with(|| {
                    let base_name = f.base_name();
                    let (is_embedded, name_is_buggy) = match &base_name {
                        Some(name) => {
                            let embedded = f.is_embedded();
                            (embedded, embedded && is_buggy_font(name, f.font_type()))
                        }
                        None => (false, false),
                    };
                    let (info_name, flags) = match ch.font_info() {
                        Some((name, flags)) => (Some(name), Some(flags)),
                        None => (None, None),
                    };
                    let weight = ch.font_weight();
                    // Same probe order as `TextChar::font_space_width`.
                    let space_width_per_em = f
                        .glyph_width_from_char_code(0x20, 1.0)
                        .filter(|w| *w > 0.0)
                        .or_else(|| f.glyph_width(0x20, 1.0).filter(|w| *w > 0.0));
                    FontMeta {
                        base_name,
                        info_name,
                        flags,
                        weight: (weight > 0).then_some(weight),
                        is_embedded,
                        name_is_buggy,
                        space_width_per_em,
                        em_metrics: match (f.ascent(1.0), f.descent(1.0)) {
                            (Some(a), Some(d)) if a.is_finite() && d.is_finite() => Some((a, d)),
                            _ => None,
                        },
                    }
                });
                font_name = fm.base_name.clone().or_else(|| fm.info_name.clone());
                font_flags = fm.flags;
                font_weight = fm.weight;
                font_is_embedded = fm.is_embedded;
                font_name_is_buggy = fm.name_is_buggy;
                font_space_width = fm.space_width_per_em;
                font_em_metrics = fm.em_metrics;
                if fs > 0.0 {
                    let (ascent, descent) = *self
                        .metrics
                        .entry((handle, fs.to_bits()))
                        .or_insert_with(|| (f.ascent(fs), f.descent(fs)));
                    font_ascent = ascent;
                    font_descent = descent;
                }
            }
            None => {
                if let Some((name, flags)) = ch.font_info() {
                    font_name = Some(name);
                    font_flags = Some(flags);
                }
                let weight = ch.font_weight();
                font_weight = (weight > 0).then_some(weight);
                font_space_width = None;
            }
        }
        let scale_y = if obj_ptr.is_some() {
            ch.matrix().map(|m| decompose_scale(&m).1)
        } else {
            None
        };
        let stroke_color = ch.stroke_color().map(|c| self.hex(&c));
        let fill_color = ch.fill_color().map(|c| self.hex(&c));
        ObjTextMeta {
            font_name,
            font_flags,
            font_weight,
            font_size: fs,
            font_ascent,
            font_descent,
            font_em_metrics,
            scale_y,
            font_is_embedded,
            font_name_is_buggy,
            font,
            fill_color,
            stroke_color,
            mcid: ch.marked_content_id(),
            font_space_width,
        }
    }
}

/// Raw `CPDF_TextPage::CharType` values surfaced by the fork's batched
/// char-info records (`FPDF_CHARINFO_LP::char_type`).
const CHAR_TYPE_GENERATED: i32 = 1;
const CHAR_TYPE_NOT_UNICODE: i32 = 2;
const CHAR_TYPE_HYPHEN: i32 = 3;

/// Records per `FPDFText_GetCharInfoBatch` call (80 bytes each → ~1.3 MB).
const CHAR_INFO_CHUNK: usize = 16 * 1024;

/// Chunked reader over the fork's batched char-info API (chromium/8028+).
/// `new` returns None when the loaded pdfium predates the API; callers then
/// fall back to the per-character FFI getters.
pub(crate) struct CharInfoChunks<'a, 'page, 'lib: 'page> {
    text_page: &'a TextPage<'page, 'lib>,
    buf: Vec<pdfium::pdfium_sys::FPDF_CHARINFO_LP>,
    /// Absolute char index of `buf[0]`.
    start: i32,
}

impl<'a, 'page, 'lib: 'page> CharInfoChunks<'a, 'page, 'lib> {
    pub(crate) fn new(text_page: &'a TextPage<'page, 'lib>) -> Option<Self> {
        // Empty-buffer call probes symbol support without reading records.
        text_page.char_infos_batch(0, &mut [])?;
        Some(Self {
            text_page,
            buf: Vec::new(),
            start: 0,
        })
    }

    /// Record for absolute char index `i` (must be within the page's char
    /// count), refilling the chunk buffer on demand. Returns None only if
    /// the batch call unexpectedly comes back empty for a valid index.
    pub(crate) fn record(&mut self, i: i32) -> Option<pdfium::pdfium_sys::FPDF_CHARINFO_LP> {
        let off = i - self.start;
        if off < 0 || off as usize >= self.buf.len() {
            self.buf.resize(CHAR_INFO_CHUNK, Default::default());
            let written = self
                .text_page
                .char_infos_batch(i, &mut self.buf)
                .unwrap_or(0);
            self.buf.truncate(written);
            self.start = i;
        }
        self.buf.get((i - self.start) as usize).copied()
    }
}

/// Per-character accessor that reads from a batched record when available
/// and falls back to the per-character FFI getters otherwise. Method
/// semantics mirror the corresponding [`pdfium::TextChar`] methods exactly.
pub(crate) struct CharView<'a, 'tp> {
    pub(crate) ch: &'a pdfium::TextChar<'tp>,
    pub(crate) rec: Option<pdfium::pdfium_sys::FPDF_CHARINFO_LP>,
}

impl CharView<'_, '_> {
    pub(crate) fn unicode(&self) -> u32 {
        match &self.rec {
            Some(rec) => rec.unicode,
            None => self.ch.unicode(),
        }
    }

    pub(crate) fn char_code(&self) -> u32 {
        match &self.rec {
            Some(rec) => rec.char_code,
            None => self.ch.char_code(),
        }
    }

    pub(crate) fn is_generated(&self) -> bool {
        match &self.rec {
            Some(rec) => rec.char_type == CHAR_TYPE_GENERATED,
            None => self.ch.is_generated(),
        }
    }

    pub(crate) fn has_unicode_map_error(&self) -> bool {
        match &self.rec {
            Some(rec) => rec.char_type == CHAR_TYPE_NOT_UNICODE,
            None => self.ch.has_unicode_map_error(),
        }
    }

    pub(crate) fn is_hyphen(&self) -> bool {
        match &self.rec {
            Some(rec) => rec.char_type == CHAR_TYPE_HYPHEN,
            None => self.ch.is_hyphen(),
        }
    }

    pub(crate) fn text_render_mode(&self) -> Option<i32> {
        match &self.rec {
            Some(rec) => (rec.text_render_mode >= 0).then_some(rec.text_render_mode),
            None => self.ch.text_render_mode(),
        }
    }

    pub(crate) fn text_object(&self) -> Option<pdfium::pdfium_sys::FPDF_PAGEOBJECT> {
        match &self.rec {
            Some(rec) => (!rec.text_object.is_null()).then_some(rec.text_object),
            None => self.ch.text_object(),
        }
    }

    pub(crate) fn loose_char_box(&self) -> Option<RectF> {
        match &self.rec {
            Some(rec) => Some(RectF {
                left: rec.loose_box.left,
                top: rec.loose_box.top,
                right: rec.loose_box.right,
                bottom: rec.loose_box.bottom,
            }),
            None => self.ch.loose_char_box(),
        }
    }

    /// Strict char box as an f32 rect (page space).
    pub(crate) fn strict_char_box(&self) -> Option<RectF> {
        match &self.rec {
            Some(rec) => Some(RectF {
                left: rec.left as f32,
                top: rec.top as f32,
                right: rec.right as f32,
                bottom: rec.bottom as f32,
            }),
            None => self.ch.char_box().map(|b| RectF {
                left: b.left as f32,
                top: b.top as f32,
                right: b.right as f32,
                bottom: b.bottom as f32,
            }),
        }
    }
}

/// One chunked pass computing both [`should_skip_invisible`] and
/// [`detect_garbage_unicode_fonts`] from batched records. Must mirror those
/// functions' logic exactly — they remain the behavior reference (and the
/// live path) for pdfium builds without the batch API.
/// PDFium's char type for a char of an /ActualText span (`CPDF_TextPage::CharType::kActualText`).
const CHAR_TYPE_ACTUAL_TEXT: i32 = 5;

/// A right-to-left letter or a combining mark: what makes an /ActualText span's chars worth a
/// look (see [`crate::actual_text`]).
fn is_actual_text_rtl(unicode: u32) -> bool {
    char::from_u32(unicode).is_some_and(|c| is_rtl_char(c) || is_combining_mark(c))
}

fn prescan_page_batched(
    chunks: &mut CharInfoChunks<'_, '_, '_>,
    char_count: i32,
    accent_candidates: &mut Vec<(i32, char)>,
) -> (bool, std::collections::HashSet<usize>, bool, bool) {
    let mut rtl_actual_text = false;
    let mut rtl_text = false;
    let mut visible = 0u32;
    let mut invisible = 0u32;
    let mut counts: std::collections::HashMap<usize, (u32, u32)> = std::collections::HashMap::new();
    let mut last_obj: usize = 0;
    let mut last_key: usize = 0;

    for i in 0..char_count {
        let Some(rec) = chunks.record(i) else {
            continue;
        };
        let unicode = rec.unicode;
        let generated = rec.char_type == CHAR_TYPE_GENERATED;
        if rec.char_type == 0
            && let Some(mark) = spacing_accent(unicode)
        {
            accent_candidates.push((i, mark));
        }
        rtl_text |= char::from_u32(unicode).is_some_and(is_rtl_char);
        rtl_actual_text |= rec.char_type == CHAR_TYPE_ACTUAL_TEXT && is_actual_text_rtl(unicode);

        // Visible/invisible tally (mirrors `should_skip_invisible`).
        if !matches!(unicode, 0 | 0xFFFE | 0xFFFF) {
            let ws_or_ctrl =
                char::from_u32(unicode).is_some_and(|c| c.is_whitespace() || c.is_control());
            if !ws_or_ctrl && !generated {
                if rec.text_render_mode == 3 {
                    invisible += 1;
                } else {
                    visible += 1;
                }
            }
        }

        // Garbage-font tally (mirrors `detect_garbage_unicode_fonts`).
        if generated || matches!(unicode, 0x09 | 0x0A | 0x0D | 0x20) {
            continue;
        }
        if rec.text_object.is_null() {
            continue;
        }
        let obj = rec.text_object as usize;
        let key = if obj == last_obj {
            last_key
        } else {
            let Some(font) = (unsafe { Font::from_text_object(rec.text_object) }) else {
                continue;
            };
            last_obj = obj;
            last_key = font.handle() as usize;
            last_key
        };
        let entry = counts.entry(key).or_insert((0, 0));
        entry.0 += 1;
        if is_suspicious_unicode(unicode) {
            entry.1 += 1;
        }
    }

    let skip_invisible = if visible == 0 || invisible == 0 {
        false
    } else {
        (invisible as f64 / (visible + invisible) as f64) < 0.3
    };
    let garbage_fonts = counts
        .into_iter()
        .filter(|&(_, (total, suspicious))| total >= 20 && suspicious * 10 >= total)
        .map(|(key, _)| key)
        .collect();
    (skip_invisible, garbage_fonts, rtl_actual_text, rtl_text)
}

/// A font's own line box (ascent − descent, per em) above which its vertical metrics are treated
/// as pathological. Text fonts sit between about 1.0 and 1.6 em. TeX symbol fonts that also hold
/// big delimiters reach about 4 em (MnSymbol10 in the CI set's trouble_docs_3: 4.01 em) and lay
/// out correctly with their own boxes, so the bar sits above them. Cambria Math carries 5.58 em
/// (`/Ascent 3116 /Descent -2463`), and WPS Office and other producers embed those metrics in the
/// Cambria subsets they use for digits, Latin letters and leader dots (#529).
const TALL_FONT_LINE_BOX_EM: f32 = 5.0;

/// Ascent and descent, per em, of the line box such a font's glyphs get instead.
const NORMAL_ASCENT_EM: f32 = 0.8;
const NORMAL_DESCENT_EM: f32 = 0.2;

/// The loose box a glyph gets when its font's own line box is pathological (#529): one em on the
/// glyph's baseline, `NORMAL_ASCENT_EM` above and `NORMAL_DESCENT_EM` below, grown to the glyph's
/// ink where the ink reaches further. `None` keeps the loose box as it is.
///
/// A font with Cambria Math's metrics can still draw a glyph taller than one em (a big
/// delimiter); taking the ink into account keeps such a glyph as tall as it is drawn, while a
/// digit or a leader dot (ink well inside one em) gets the plain one-em box.
///
/// Decided per font, not per glyph, and applied to every glyph of the font, a run's first
/// included: then a lone period lines up with its neighbours instead of falling out of the line
/// their boxes define (the problem 2f644f2 fixed for the per-glyph #486 clamp), while short
/// runs no longer reach over the lines around them. Scale-free like that clamp: the font's em
/// on the page is the loose height over the font's own line box, so no `Tf`/`Tm` size enters.
///
/// Only upright glyphs: the baseline must split the loose box the way the font's ascent and
/// descent do. A rotated glyph's vertical extent is its advance, which fails that check.
fn normalize_tall_font_box(
    vp_loose: &RectF,
    vp_ink: &RectF,
    baseline: Option<f32>,
    em_metrics: Option<(f32, f32)>,
) -> Option<RectF> {
    let (ascent, descent) = em_metrics?;
    let line_box = ascent - descent;
    if line_box <= TALL_FONT_LINE_BOX_EM {
        return None;
    }
    let baseline = baseline?;
    let top = vp_loose.top.min(vp_loose.bottom);
    let em = (vp_loose.bottom - vp_loose.top).abs() / line_box;
    if em <= 0.0 || ((baseline - top) - ascent * em).abs() > 0.25 * em {
        return None;
    }
    let mut top = baseline - NORMAL_ASCENT_EM * em;
    let mut bottom = baseline + NORMAL_DESCENT_EM * em;
    if vp_ink.bottom > vp_ink.top {
        top = top.min(vp_ink.top);
        bottom = bottom.max(vp_ink.bottom);
    }
    Some(RectF {
        left: vp_loose.left,
        top,
        right: vp_loose.right,
        bottom,
    })
}

/// Maximum loose-box height as a multiple of the INK height before the
/// vertical extent is treated as pathological. A single glyph in a font
/// with very tall vertical metrics (e.g. Cambria Math
/// `/Ascent 3116 /Descent -2463` makes a 9pt hyphen 50pt tall with ~0.6pt
/// of ink) would otherwise stretch its whole line over adjacent lines
/// (#486). When triggered, vertical expansion uses the ink (strict) box
/// instead — the same "judge by ink box, not loose box" move as #485.
///
/// Deliberately scale-free: both boxes live in the same space, so no font
/// size (text-space, device-space, matrix-scaled or otherwise) enters the
/// decision, and text-matrix scaling like sample.pdf's `1 Tf` cannot shift
/// the verdict. The bar sits at 40x: the highest healthy ratios measured
/// across the corpus are hairline punctuation and display-math marks
/// (~20x for a 12.3pt box around 0.6pt of ink, ~14x for a 39.9pt math box
/// around 2.8pt of ink), while #486's hyphen reads ~84x. Clamping the
/// former fragments their lines (periods detach from words, math marks
/// unjoin formulas); only the latter is clamped.
fn clamped_vertical_bounds(vp_loose: &RectF, vp_strict: &RectF) -> (f32, f32) {
    let loose_h = (vp_loose.bottom - vp_loose.top).abs();
    let strict_h = (vp_strict.bottom - vp_strict.top).abs();
    if strict_h > 0.0 && strict_h < loose_h && loose_h > 40.0 * strict_h {
        (vp_strict.top, vp_strict.bottom)
    } else {
        (vp_loose.top, vp_loose.bottom)
    }
}

/// A line box far taller than the font's em (font size x matrix scale) comes from broken font
/// metrics, not the glyph: a Word-embedded font whose 12pt body text gets 62pt loose boxes made
/// each run cover four lines, and the overpaint dedupe then dropped most words of the paragraph.
/// No real font reaches 3 em (Cambria Math's tall metrics are ~2.7 em), so above that the box is
/// cut to a normal band around the baseline.
fn em_clamped_bounds(top: f32, bottom: f32, em: Option<f32>, baseline: Option<f32>) -> (f32, f32) {
    match (em.filter(|e| *e > 0.5), baseline) {
        (Some(em), Some(bl)) if (bottom - top).abs() > 3.0 * em && top < bl && bl < bottom => {
            (top.max(bl - 1.1 * em), bottom.min(bl + 0.35 * em))
        }
        _ => (top, bottom),
    }
}

/// True when two items print on the same line, for the dedupe overpaint
/// check. Overpainted layers share a baseline; adjacent lines 10pt apart
/// must never dedupe even when a pathological loose box makes them overlap
/// (#486). Horizontal text compares vertical centers, vertical text compares
/// horizontal centers, with 50% of the smaller extent as slack for slight
/// restamp offsets.
fn dedup_same_line(a: &TextItem, b: &TextItem) -> bool {
    fn orientation(rotation: f32) -> Option<bool> {
        // Some(true) = horizontal (near 0/180), Some(false) = vertical (near 90/270).
        let norm = rotation.rem_euclid(360.0);
        let dist_to = |target: f32| {
            let d = (norm - target).abs();
            d.min(360.0 - d)
        };
        let d_horiz = dist_to(0.0).min(dist_to(180.0));
        let d_vert = dist_to(90.0).min(dist_to(270.0));
        if d_horiz <= 45.0 && d_horiz <= d_vert {
            Some(true)
        } else if d_vert < 45.0 {
            Some(false)
        } else {
            None
        }
    }
    match (orientation(a.rotation), orientation(b.rotation)) {
        (Some(true), Some(true)) => {
            let ha = a.height.abs();
            let hb = b.height.abs();
            let smaller = ha.min(hb);
            if !(smaller > 0.0) {
                return true;
            }
            let ca = a.y + a.height / 2.0;
            let cb = b.y + b.height / 2.0;
            (ca - cb).abs() <= 0.5 * smaller
        }
        (Some(false), Some(false)) => {
            let wa = a.width.abs();
            let wb = b.width.abs();
            let smaller = wa.min(wb);
            if !(smaller > 0.0) {
                return true;
            }
            let ca = a.x + a.width / 2.0;
            let cb = b.x + b.width / 2.0;
            (ca - cb).abs() <= 0.5 * smaller
        }
        // Mixed orientations overlapping heavily is not an overpaint layer.
        (Some(_), Some(_)) => false,
        // Unknown orientation: fail open (preserve old behavior).
        _ => true,
    }
}

/// Clean up the runs split off a line PDFium handed back in right-to-left order (see
/// `reversed_run`). The spaces it emitted between them sit on whichever side of a run the
/// reordering left them, so a run is followed by a space only when the next run on its line
/// starts a visible gap away. PDFium also mirrors the brackets it reorders: "(40)" comes back
/// as ")", "40", "(" from left to right. A lone bracket is turned to face the text it
/// touches: opening when only the run on its right abuts it, closing when only the one on
/// its left does.
fn fix_reversed_runs(items: &mut [TextItem], reversed: &[usize]) {
    const PAIRS: [(char, char); 6] = [
        ('(', ')'),
        ('[', ']'),
        ('{', '}'),
        ('（', '）'),
        ('［', '］'),
        ('｛', '｝'),
    ];
    if reversed.is_empty() {
        return;
    }
    // Upright items by top edge. A run's line-mates must overlap it vertically, so each run
    // scans only the window from one tallest-item height above its top to its bottom,
    // instead of the whole page (a dense reversed page splits into thousands of runs).
    let mut upright: Vec<usize> = (0..items.len())
        .filter(|&j| items[j].rotation == 0.0)
        .collect();
    upright.sort_unstable_by(|&a, &b| items[a].y.total_cmp(&items[b].y));
    let max_h = upright
        .iter()
        .map(|&j| items[j].height)
        .fold(0.0f32, f32::max);
    for &i in reversed {
        let it = &items[i];
        let (left, right) = (it.x, it.x + it.width);
        let same_line = |o: &TextItem| {
            let overlap = (o.y + o.height).min(it.y + it.height) - o.y.max(it.y);
            overlap > 0.5 * o.height.min(it.height) && o.rotation == 0.0
        };
        // A gap narrower than this is kerning or overhang, not a space.
        let tol = 0.12 * it.height.max(1.0);
        let mut next_gap = None::<f32>;
        let mut abuts_left = false;
        let start = upright.partition_point(|&j| items[j].y <= it.y - max_h);
        for &j in &upright[start..] {
            let o = &items[j];
            if o.y >= it.y + it.height {
                break;
            }
            if j == i || !same_line(o) {
                continue;
            }
            if o.x + o.width > right && o.x > left {
                let gap = o.x - right;
                next_gap = Some(next_gap.map_or(gap, |g| g.min(gap)));
            }
            if o.x < left && ((o.x + o.width) - left).abs() <= tol {
                abuts_left = true;
            }
        }
        let followed_by_space = next_gap.is_some_and(|g| g > tol);
        let abuts_right = next_gap.is_some_and(|g| g.abs() <= tol);
        let mut chars = it.text.chars();
        let lone_bracket = match (chars.next(), chars.next()) {
            (Some(c), None) => PAIRS.iter().find(|(o, cl)| c == *o || c == *cl),
            _ => None,
        };
        let item = &mut items[i];
        item.followed_by_space = followed_by_space;
        if let Some(&(open, close)) = lone_bracket {
            match (abuts_left, abuts_right) {
                (false, true) => item.text = open.to_string(),
                (true, false) => item.text = close.to_string(),
                _ => {}
            }
        }
    }
}

/// Accumulates characters into a single TextItem segment.
struct SegmentBuilder {
    text: String,
    // Viewport-space bounding box (union of loose bounds, top-left origin)
    vp_left: f32,
    vp_right: f32,
    vp_top: f32,
    vp_bottom: f32,
    // Right edge of last char strict bounds (for gap calculation)
    last_char_right: f32,
    // Right edge of last char LOOSE bounds (advance-relative gap calculation)
    last_char_loose_right: f32,
    // Left edges of the same boxes. Right-to-left runs (Hebrew, Arabic) advance
    // leftward, so their trailing edge is the LEFT one; `gap_to` picks the pair
    // that matches the segment's writing direction.
    last_char_left: f32,
    last_char_loose_left: f32,
    // Text object that drew the last char (`PageObject::id`); `None` for a generated one.
    last_char_object: Option<usize>,
    // Writing direction of the segment, latched from its first strong-direction
    // character. Stays `None` through leading neutrals (digits, punctuation) so
    // a segment opening with "(" still picks up RTL from the Hebrew/Arabic
    // letter that follows.
    dir_rtl: Option<bool>,
    // Bottom of last char strict bounds (for line-change detection)
    last_char_bottom: f32,
    // Viewport-space baseline (glyph origin y) of the last char, when PDFium reports one.
    last_char_baseline: Option<f32>,
    // Loose-box height of the last char (its line height at its own size).
    last_char_loose_height: f32,
    // Count of non-space characters (for avg width calculation)
    char_count: usize,
    // Count of characters whose Unicode came from PDFium's char-code fallback
    // (no usable ToUnicode / glyph-name mapping, e.g. Type3 fonts).
    unmapped_char_count: usize,
    // Font metadata (captured from the first character)
    font_name: Option<String>,
    font_size: f32,
    font_height: Option<f32>,
    font_ascent: Option<f32>,
    font_descent: Option<f32>,
    font_weight: Option<i32>,
    font_flags: Option<i32>,
    font_is_buggy: bool,
    font_is_embedded: bool,
    font: Option<Font>,
    rotation_deg: f32,
    // Frame the segment's boxes are held in until `flush` (see `RunFrame`).
    frame: RunFrame,
    text_width: f32,
    mcid: Option<i32>,
    fill_color: Option<String>,
    stroke_color: Option<String>,
    char_codes: Vec<u32>,
    pending_space_char_codes: Vec<u32>,
    pending_space_generated: bool,
    has_content: bool,
    pending_space: bool,
    // This run was split off a reversed line, and the indices of `items` that were.
    reversed: bool,
    reversed_items: Vec<usize>,
    // Per-word sub-boxes, finalized at each inter-word space break. The
    // currently-open word is accumulated in the `word_*` fields below and
    // flushed into `words` by `break_word`.
    words: Vec<WordBox>,
    cur_word: String,
    word_left: f32,
    word_right: f32,
    word_top: f32,
    word_bottom: f32,
    word_has: bool,
    // When false, per-word tracking is skipped entirely and `words` stays empty.
    emit_words: bool,
    // When false, source-code/trailing-space metadata is not accumulated.
    extract_text_metadata: bool,
    // Right-to-left letters of the segment as (byte end in `text`, loose left, loose right), so
    // a combining mark drawn over an earlier letter can be placed after it (see `push_char`).
    rtl_spans: Vec<(usize, f32, f32)>,
    // Set on a run split off at a size step into smaller raised / lowered type: the host
    // segment's (top, bottom), which the item takes as its band (see `TextItem::script_geom`).
    host_band: Option<(f32, f32)>,
    // The last run that took a host band: (top, bottom, right edge), so a later small-type
    // segment continuing it ("LC" "50" ... "(mg/L)", other cells drawn in between) takes it too.
    last_script: Option<(f32, f32, f32)>,
    // Runs after a switch between bold and regular type (the first run is the segment's own
    // font), and the run the next pushed char opens. `flush` turns them into `style_pieces`.
    weight_runs: Vec<WeightRun>,
    pending_weight_run: Option<WeightRun>,
}

/// A run of one weight inside a segment: its byte start in `text`, its frame-space left edge, the
/// right edge of the run before it, and its font.
struct WeightRun {
    start: usize,
    left: f32,
    prev_right: f32,
    font_name: Option<String>,
    font_weight: Option<i32>,
    font_flags: Option<i32>,
}

impl SegmentBuilder {
    fn new(emit_words: bool, extract_text_metadata: bool) -> Self {
        Self {
            text: String::new(),
            vp_left: f32::MAX,
            vp_right: f32::MIN,
            vp_top: f32::MAX,
            vp_bottom: f32::MIN,
            last_char_right: f32::MIN,
            last_char_loose_right: f32::MIN,
            last_char_left: f32::MAX,
            last_char_loose_left: f32::MAX,
            last_char_object: None,
            dir_rtl: None,
            last_char_bottom: f32::MIN,
            last_char_baseline: None,
            last_char_loose_height: 0.0,
            char_count: 0,
            unmapped_char_count: 0,
            font_name: None,
            font_size: 0.0,
            font_height: None,
            font_ascent: None,
            font_descent: None,
            font_weight: None,
            font_flags: None,
            font_is_buggy: false,
            font_is_embedded: false,
            font: None,
            rotation_deg: 0.0,
            frame: RunFrame::Viewport,
            text_width: 0.0,
            mcid: None,
            fill_color: None,
            stroke_color: None,
            char_codes: Vec::new(),
            pending_space_char_codes: Vec::new(),
            pending_space_generated: false,
            has_content: false,
            pending_space: false,
            reversed: false,
            reversed_items: Vec::new(),
            words: Vec::new(),
            cur_word: String::new(),
            word_left: f32::MAX,
            word_right: f32::MIN,
            word_top: f32::MAX,
            word_bottom: f32::MIN,
            word_has: false,
            emit_words,
            extract_text_metadata,
            rtl_spans: Vec::new(),
            host_band: None,
            last_script: None,
            weight_runs: Vec::new(),
            pending_weight_run: None,
        }
    }

    /// The font of the run the segment is currently in.
    fn run_font(&self) -> (Option<&str>, Option<i32>, Option<i32>) {
        match self.weight_runs.last() {
            Some(r) => (r.font_name.as_deref(), r.font_weight, r.font_flags),
            None => (self.font_name.as_deref(), self.font_weight, self.font_flags),
        }
    }

    /// Split the item into `style_pieces` at its weight runs. Upright left-to-right runs only:
    /// the pieces are placed by x.
    fn weight_pieces(&self, item: &TextItem) -> Vec<TextItem> {
        if self.weight_runs.is_empty()
            || self.frame != RunFrame::Viewport
            || self.dir_rtl == Some(true)
            || !self.rtl_spans.is_empty()
        {
            return Vec::new();
        }
        let first = WeightRun {
            start: 0,
            left: self.vp_left,
            prev_right: 0.0,
            font_name: self.font_name.clone(),
            font_weight: self.font_weight,
            font_flags: self.font_flags,
        };
        let runs: Vec<&WeightRun> = std::iter::once(&first).chain(&self.weight_runs).collect();
        let mut pieces = Vec::with_capacity(runs.len());
        for (i, run) in runs.iter().enumerate() {
            let end = runs.get(i + 1).map_or(self.text.len(), |r| r.start);
            let Some(text) = self.text.get(run.start..end).map(str::trim) else {
                return Vec::new();
            };
            if text.is_empty() {
                continue;
            }
            let right = runs.get(i + 1).map_or(self.vp_right, |r| r.prev_right);
            let mut piece = item.clone();
            piece.text = text.to_string();
            piece.x = run.left;
            piece.width = (right - run.left).max(0.0);
            piece.font_name = run.font_name.clone();
            piece.font_weight = run.font_weight;
            piece.font_flags = run.font_flags;
            piece.words = Vec::new();
            piece.char_codes = Vec::new();
            pieces.push(piece);
        }
        let bold = |p: &TextItem| {
            crate::projection::font_is_bold(p.font_name.as_deref(), p.font_weight, p.font_flags)
        };
        if pieces.len() < 2 || pieces.iter().all(|p| bold(p) == bold(&pieces[0])) {
            return Vec::new();
        }
        pieces
    }

    /// Extend the currently-open word with a character's loose box, opening a
    /// fresh word if none is active. No-op unless word emission is enabled.
    fn add_word_char(&mut self, c: char, vp_loose: &RectF) {
        if !self.emit_words {
            return;
        }
        if self.word_has {
            self.word_left = self.word_left.min(vp_loose.left);
            self.word_right = self.word_right.max(vp_loose.right);
            self.word_top = self.word_top.min(vp_loose.top);
            self.word_bottom = self.word_bottom.max(vp_loose.bottom);
        } else {
            self.cur_word.clear();
            self.word_left = vp_loose.left;
            self.word_right = vp_loose.right;
            self.word_top = vp_loose.top;
            self.word_bottom = vp_loose.bottom;
            self.word_has = true;
        }
        self.cur_word.push(c);
    }

    /// Finalize the open word (if any) into `words` and reset the accumulator.
    /// Called at each inter-word space and at segment flush.
    fn break_word(&mut self) {
        if !self.word_has {
            return;
        }
        let trimmed = self.cur_word.trim();
        if !trimmed.is_empty() {
            self.words.push(WordBox {
                text: trimmed.to_string(),
                x: self.word_left,
                y: self.word_top,
                width: self.word_right - self.word_left,
                height: self.word_bottom - self.word_top,
                confidence: None,
            });
        }
        self.cur_word.clear();
        self.word_has = false;
    }

    /// Gap from the segment's last character to the incoming one, measured
    /// along the writing direction against the previous char's *trailing* edge
    /// (its right edge for left-to-right text, its left edge for right-to-left).
    /// Positive means the incoming char sits further along the line, negative
    /// means it doubled back — the same sign convention in both directions, so
    /// every threshold downstream stays direction-agnostic.
    fn gap_to(&self, vp_strict: &RectF, c: char) -> f32 {
        if self.dir_is_rtl(c) {
            self.last_char_left - vp_strict.right
        } else {
            vp_strict.left - self.last_char_right
        }
    }

    /// As [`gap_to`](Self::gap_to), but against the previous char's LOOSE box,
    /// which subtracts out intra-word kerning/overhang. This is the
    /// advance-relative gap the missing-space recovery compares to the font's
    /// space width.
    fn loose_gap_to(&self, vp_strict: &RectF, c: char) -> f32 {
        if self.dir_is_rtl(c) {
            self.last_char_loose_left - vp_strict.right
        } else {
            vp_strict.left - self.last_char_loose_right
        }
    }

    /// Writing direction to use for the pair (segment tail, `c`). Falls back to
    /// the incoming character while the segment has only seen neutrals.
    fn dir_is_rtl(&self, c: char) -> bool {
        self.dir_rtl.unwrap_or_else(|| is_rtl_char(c))
    }

    /// Record `c`'s contribution to the segment's writing direction. Neutral
    /// characters (digits, punctuation, spaces) leave it untouched.
    fn note_direction(&mut self, c: char) {
        if is_rtl_char(c) {
            self.dir_rtl = Some(true);
        } else if c.is_alphabetic() {
            self.dir_rtl = Some(false);
        }
    }

    /// Average width of non-space characters in the current segment.
    /// Prefers actual glyph widths (text_width) over bbox width, since bbox
    /// includes inter-character gaps that inflate the average and cause
    /// separate table cell values to merge into one item.
    fn avg_char_width(&self) -> f32 {
        if self.char_count == 0 {
            return 5.0;
        }
        if self.text_width > 0.0 {
            // `text_width` is summed from `font.glyph_width(..., self.font_size)`, which is in
            // unscaled text-space units when the font size is baked into Tm/CTM (`Tf ≈ 1.0`).
            // Scale to viewport points using the rendered em height when it is materially larger
            // than `font_size`, matching the viewport-space `gap` comparisons.
            let raw = self.text_width / self.char_count as f32;
            let em_h = self
                .last_char_loose_height
                .max((self.vp_bottom - self.vp_top).abs());
            if self.font_size > 0.0 && self.font_size <= 2.5 && em_h > self.font_size * 2.5 {
                raw * (em_h / self.font_size)
            } else {
                raw
            }
        } else {
            (self.vp_right - self.vp_left) / self.char_count as f32
        }
    }

    /// Start a new segment with the given character. `meta` carries the
    /// object/font-level metadata for the character's text object (see
    /// [`ObjMetaCache`]); only per-character values are read from `cv`.
    fn start(
        &mut self,
        c: char,
        vp_loose: &RectF,
        vp_strict: &RectF,
        baseline: Option<f32>,
        cv: &CharView<'_, '_>,
        recovered: bool,
        page_rotation: i32,
        meta: &ObjTextMeta,
    ) {
        // a run in smaller raised / lowered type keeps its host's band past a space or other
        // break while it stays in that type on that line; full-size type ends it
        let small_inside = |top: f32, bottom: f32| {
            // line-box (loose) heights on both sides: a full-size `(` has less ink than the
            // host's box, but the same box
            let mid = (vp_loose.top + vp_loose.bottom) * 0.5;
            mid > top
                && mid < bottom
                && (vp_loose.bottom - vp_loose.top).abs() < 0.85 * (bottom - top).abs()
        };
        self.host_band = self
            .host_band
            .filter(|&(top, bottom)| small_inside(top, bottom))
            .or_else(|| {
                self.last_script.and_then(|(top, bottom, right)| {
                    let near = vp_loose.left >= right - 1.0
                        && vp_loose.left - right < 2.0 * (bottom - top).abs();
                    (near && small_inside(top, bottom)).then_some((top, bottom))
                })
            });
        self.text.clear();
        self.text.push(c);
        self.rtl_spans.clear();
        if crate::bidi::is_rtl_char(c) {
            self.rtl_spans
                .push((self.text.len(), vp_loose.left, vp_loose.right));
        }
        // A run's first glyph keeps its loose box even when its metrics are
        // pathological: clamped to ink, a lone period or math mark would drop
        // out of the line its neighbours' (equally tall) boxes define. Glyphs
        // joining a run are clamped in `push_char` (#486).
        let em = meta.scale_y.map(|sy| (meta.font_size * sy).abs());
        let (eff_top, eff_bottom) = em_clamped_bounds(vp_loose.top, vp_loose.bottom, em, baseline);
        self.vp_left = vp_loose.left;
        self.vp_right = vp_loose.right;
        self.vp_top = eff_top;
        self.vp_bottom = eff_bottom;
        self.last_char_right = vp_strict.right;
        self.last_char_loose_right = vp_loose.right;
        self.last_char_left = vp_strict.left;
        self.last_char_loose_left = vp_loose.left;
        self.last_char_object = cv.text_object().map(|o| o as usize);
        self.last_char_bottom = vp_strict.bottom;
        self.last_char_baseline = baseline;
        self.last_char_loose_height = (vp_loose.bottom - vp_loose.top).abs();
        self.dir_rtl = None;
        self.note_direction(c);
        self.char_count = 1;
        self.unmapped_char_count = if counts_as_unmapped(recovered, cv.has_unicode_map_error()) {
            1
        } else {
            0
        };
        self.has_content = true;
        self.pending_space = false;
        if self.extract_text_metadata {
            self.pending_space_char_codes.clear();
        }
        self.pending_space_generated = false;
        self.words.clear();
        self.word_has = false;
        let eff_word_box = RectF {
            left: vp_loose.left,
            top: eff_top,
            right: vp_loose.right,
            bottom: eff_bottom,
        };
        self.add_word_char(c, &eff_word_box);
        self.text_width = 0.0;
        if self.extract_text_metadata {
            self.char_codes.clear();
            self.char_codes.push(cv.char_code());
        }
        self.font_is_buggy = false;
        self.font_is_embedded = false;
        self.font = None;

        // Font info (object/font-level, precomputed in `meta`)
        self.font_name = meta.font_name.clone();
        self.font_flags = meta.font_flags;

        let fs = meta.font_size;
        self.font_size = if fs > 0.0 {
            fs
        } else {
            (vp_loose.bottom - vp_loose.top).abs()
        };

        self.font_weight = meta.font_weight;

        // Angle adjusted for page rotation and the font-size sign.
        self.rotation_deg = char_rotation_deg(cv.ch.angle(), meta.font_size, page_rotation);
        self.frame = RunFrame::of(self.rotation_deg);

        // Font object for ascent/descent/glyph widths/buggy detection
        if let Some(font) = &meta.font {
            self.font_is_embedded = meta.font_is_embedded;
            if meta.font_name_is_buggy {
                self.font_is_buggy = true;
            }

            if fs > 0.0 {
                self.font_ascent = meta.font_ascent;
                self.font_descent = meta.font_descent;
            } else {
                // Metrics scale with the effective size, which fell back to
                // this segment's loose-box height above.
                self.font_ascent = font.ascent(self.font_size);
                self.font_descent = font.descent(self.font_size);
            }

            // Glyph width for first char
            let char_code = cv.char_code();
            if let Some(w) = font.glyph_width_from_char_code(char_code, self.font_size) {
                self.text_width += w;
            }

            self.font = Some(font.clone());
        }

        // fontHeight = fontSize * scaleY
        if let Some(sy) = meta.scale_y {
            self.font_height = Some(self.font_size * sy);
        }

        // Colors from first glyph
        self.stroke_color = meta.stroke_color.clone();
        self.fill_color = meta.fill_color.clone();

        // Marked content from first glyph
        self.mcid = meta.mcid;

        // Check codepoint for buggy encoding
        let unicode = cv.unicode();
        if !self.font_is_buggy && self.font_is_embedded && is_buggy_codepoint(unicode) {
            self.font_is_buggy = true;
        }
    }

    /// Add a visible character to the current segment.
    fn push_char(
        &mut self,
        c: char,
        vp_loose: &RectF,
        vp_strict: &RectF,
        baseline: Option<f32>,
        cv: &CharView<'_, '_>,
        recovered: bool,
    ) {
        if self.place_rtl_mark(c, vp_loose) {
            // the segment's box still covers the mark; the trailing-edge fields stay on the
            // last letter, so the next char's gap is measured from it
            self.vp_left = self.vp_left.min(vp_loose.left);
            self.vp_right = self.vp_right.max(vp_loose.right);
            self.vp_top = self.vp_top.min(vp_loose.top);
            self.vp_bottom = self.vp_bottom.max(vp_loose.bottom);
            self.char_count += 1;
            return;
        }
        if let Some(mut run) = self.pending_weight_run.take() {
            run.start = self.text.len();
            run.prev_right = self.last_char_loose_right;
            self.weight_runs.push(run);
        }
        self.text.push(c);
        if crate::bidi::is_rtl_char(c) {
            self.rtl_spans
                .push((self.text.len(), vp_loose.left, vp_loose.right));
        }
        // Same tall-glyph clamp as `start` (#486), and the broken-metrics em clamp.
        let (eff_top, eff_bottom) = clamped_vertical_bounds(vp_loose, vp_strict);
        let (eff_top, eff_bottom) = em_clamped_bounds(
            eff_top,
            eff_bottom,
            self.font_height.map(f32::abs),
            baseline,
        );
        let eff_word_box = RectF {
            left: vp_loose.left,
            top: eff_top,
            right: vp_loose.right,
            bottom: eff_bottom,
        };
        self.add_word_char(c, &eff_word_box);
        self.vp_left = self.vp_left.min(vp_loose.left);
        self.vp_right = self.vp_right.max(vp_loose.right);
        self.vp_top = self.vp_top.min(eff_top);
        self.vp_bottom = self.vp_bottom.max(eff_bottom);
        if is_combining_mark(c) {
            // a mark is drawn over its base: the base's line metrics stay, and the next
            // letter's gap is measured from the base, not from the narrow mark
            self.last_char_right = self.last_char_right.max(vp_strict.right);
            self.last_char_loose_right = self.last_char_loose_right.max(vp_loose.right);
        } else {
            self.last_char_right = vp_strict.right;
            self.last_char_loose_right = vp_loose.right;
            self.last_char_left = vp_strict.left;
            self.last_char_loose_left = vp_loose.left;
            self.last_char_object = cv.text_object().map(|o| o as usize);
            self.last_char_bottom = vp_strict.bottom;
            self.last_char_baseline = baseline;
            self.last_char_loose_height = (vp_loose.bottom - vp_loose.top).abs();
        }
        self.note_direction(c);
        self.char_count += 1;
        if self.extract_text_metadata {
            self.char_codes.push(cv.char_code());
        }
        if counts_as_unmapped(recovered, cv.has_unicode_map_error()) {
            self.unmapped_char_count += 1;
        }

        // Accumulate glyph width
        if let Some(ref font) = self.font {
            let char_code = cv.char_code();
            if cv.is_generated() {
                if let Some(w) = font.glyph_width(cv.unicode(), self.font_size) {
                    self.text_width += w;
                }
            } else if let Some(w) = font.glyph_width_from_char_code(char_code, self.font_size) {
                self.text_width += w;
            }
        }

        // Check codepoint for buggy encoding on subsequent chars
        if !self.font_is_buggy && self.font_is_embedded {
            let unicode = cv.unicode();
            if is_buggy_codepoint(unicode) {
                self.font_is_buggy = true;
            }
        }
    }

    /// Some producers draw each right-to-left word left to right while putting the words
    /// themselves in reading order, so a word's letters come over in increasing x and only
    /// some steps of the segment run left to right. Reverse the grapheme clusters of each such
    /// word: every letter step inside it goes right on the page. A word written in reading
    /// order steps left, so it is never touched.
    fn reverse_visual_words(&mut self) {
        let mut out = String::with_capacity(self.text.len());
        let mut changed: Vec<(String, String)> = Vec::new();
        let mut rest = self.text.as_str();
        let mut offset = 0;
        while !rest.is_empty() {
            let word_len = rest
                .find(|c: char| {
                    !(is_rtl_char(c) || is_combining_mark(c))
                        || crate::bidi::is_arabic_weak(c)
                        || c.is_whitespace()
                })
                .unwrap_or(rest.len());
            if word_len == 0 {
                let c = rest.chars().next().unwrap();
                out.push(c);
                rest = &rest[c.len_utf8()..];
                offset += c.len_utf8();
                continue;
            }
            let word = &rest[..word_len];
            let (start, end) = (offset, offset + word_len);
            // the word's letters (not marks), by where each ends in the text
            let letters: Vec<f32> = self
                .rtl_spans
                .iter()
                .filter(|s| s.0 > start && s.0 <= end)
                .filter(|s| {
                    !self.text[..s.0]
                        .chars()
                        .next_back()
                        .is_some_and(is_combining_mark)
                })
                .map(|s| 0.5 * (s.1 + s.2))
                .collect();
            let ascending = letters.len() >= 2 && letters.windows(2).all(|w| w[1] > w[0] + 0.5);
            if ascending {
                let reversed = reverse_clusters(word);
                out.push_str(&reversed);
                changed.push((word.to_string(), reversed));
            } else {
                out.push_str(word);
            }
            rest = &rest[word_len..];
            offset += word_len;
        }
        if changed.is_empty() {
            return;
        }
        self.text = out;
        for wb in &mut self.words {
            if let Some((_, reversed)) = changed.iter().find(|(w, _)| *w == wb.text) {
                wb.text = reversed.clone();
            }
        }
    }

    /// A right-to-left combining mark (Arabic harakat, Hebrew points) that PDFium hands over
    /// after the rest of its word ("يقصدُ" for "يُقصد"): insert it after the letter of the
    /// current word that its box sits over. Returns false when the mark already follows its
    /// letter, or no letter of the word lies under it; the caller then appends it as usual.
    fn place_rtl_mark(&mut self, c: char, vp_loose: &RectF) -> bool {
        if self.dir_rtl != Some(true) || !is_rtl_combining_mark(c) || self.rtl_spans.len() < 2 {
            return false;
        }
        // a mark from the same glyph as the letter before it ("لاً" drawn as one glyph) shares
        // that letter's box and is already in place (see `GlyphOrder`)
        if self
            .rtl_spans
            .last()
            .is_some_and(|&(_, l, r)| l == vp_loose.left && r == vp_loose.right)
        {
            return false;
        }
        let word_start = self.text.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let cx = (vp_loose.left + vp_loose.right) / 2.0;
        let Some(k) = self
            .rtl_spans
            .iter()
            .position(|&(end, l, r)| end > word_start && cx >= l - 0.5 && cx <= r + 0.5)
        else {
            // Just past the word's first (rightmost) letter: the mark sits on the letter before
            // the word, which PDFium hands over separately and line assembly puts back in front.
            let word_right = self
                .rtl_spans
                .iter()
                .filter(|s| s.0 > word_start)
                .map(|s| s.2)
                .fold(f32::MIN, f32::max);
            if word_right > f32::MIN && cx > word_right && cx - word_right < RTL_MARK_REACH {
                self.text.insert(word_start, c);
                if self.emit_words && self.word_has {
                    self.cur_word.insert(0, c);
                }
                let n = c.len_utf8();
                for s in self.rtl_spans.iter_mut().filter(|s| s.0 > word_start) {
                    s.0 += n;
                }
                return true;
            }
            return false;
        };
        if k + 1 == self.rtl_spans.len() {
            return false;
        }
        let at = self.rtl_spans[k].0;
        self.text.insert(at, c);
        if self.emit_words && self.word_has {
            let in_word = self.cur_word.len() + at;
            if let Some(w) = in_word.checked_sub(self.text.len() - c.len_utf8())
                && self.cur_word.is_char_boundary(w)
            {
                self.cur_word.insert(w, c);
            }
        }
        let n = c.len_utf8();
        for s in &mut self.rtl_spans[k..] {
            s.0 += n;
        }
        true
    }

    /// Append extra characters to the segment text (for ligature expansion).
    /// Does not update bounding boxes or char count.
    fn append_ligature_tail(&mut self, tail: &str) {
        self.text.push_str(tail);
        if self.word_has {
            self.cur_word.push_str(tail);
        }
    }

    /// Returns true if the segment contains any characters that aren't dots or spaces.
    fn has_non_dot_content(&self) -> bool {
        self.text
            .chars()
            .any(|c| c != '.' && c != ' ' && c != '·' && c != '•')
    }

    /// Record that a space was seen.
    fn mark_pending_space(&mut self, is_generated: bool, char_code: u32) {
        if self.has_content {
            self.pending_space = true;
            if self.extract_text_metadata {
                self.pending_space_generated = is_generated;
                self.pending_space_char_codes.push(char_code);
            }
        }
    }

    /// Commit a pending space into the segment text.
    fn commit_pending_space(&mut self) {
        if self.pending_space {
            self.break_word();
            self.text.push(' ');
            if self.extract_text_metadata {
                self.char_codes.append(&mut self.pending_space_char_codes);
            }
            self.pending_space = false;
            self.pending_space_generated = false;
        }
    }

    /// Flush the current segment into the items list and reset.
    fn flush(&mut self, items: &mut Vec<TextItem>) {
        if !self.has_content {
            return;
        }
        let items_before = items.len();

        self.break_word();
        if self.extract_text_metadata {
            self.char_codes.append(&mut self.pending_space_char_codes);
        }
        // Visual-order RTL PDFs emit Hebrew/Arabic glyphs left-to-right (increasing x)
        // within a word/run. Logical RTL always advances right-to-left (decreasing x).
        // When every RTL letter pair in a pure-RTL segment strictly increases in x,
        // reverse grapheme clusters (keeping combining marks attached to their base).
        if self.dir_rtl == Some(true)
            && self.rtl_spans.len() >= 2
            && !self
                .text
                .chars()
                .any(|c| c.is_alphabetic() && !is_rtl_char(c))
        {
            let mut ltr_steps = 0usize;
            let mut rtl_steps = 0usize;
            for w in self.rtl_spans.windows(2) {
                let cx0 = 0.5 * (w[0].1 + w[0].2);
                let cx1 = 0.5 * (w[1].1 + w[1].2);
                if cx1 > cx0 + 0.5 {
                    ltr_steps += 1;
                } else if cx1 < cx0 - 0.5 {
                    rtl_steps += 1;
                }
            }
            if ltr_steps > 0 && rtl_steps == 0 {
                let mut clusters: Vec<String> = Vec::new();
                for ch in self.text.chars() {
                    if is_combining_mark(ch) {
                        if let Some(last) = clusters.last_mut() {
                            last.push(ch);
                        } else {
                            clusters.push(ch.to_string());
                        }
                    } else {
                        clusters.push(ch.to_string());
                    }
                }
                clusters.reverse();
                self.text = clusters.concat();
                for wb in &mut self.words {
                    let mut wcl: Vec<String> = Vec::new();
                    for ch in wb.text.chars() {
                        if is_combining_mark(ch) {
                            if let Some(last) = wcl.last_mut() {
                                last.push(ch);
                            } else {
                                wcl.push(ch.to_string());
                            }
                        } else {
                            wcl.push(ch.to_string());
                        }
                    }
                    wcl.reverse();
                    wb.text = wcl.concat();
                }
                self.words.reverse();
            } else if ltr_steps > 0 {
                self.reverse_visual_words();
            }
        }
        let trimmed = self.text.trim();
        if !trimmed.is_empty() {
            let (band_top, band_bottom) = self.host_band.unwrap_or((self.vp_top, self.vp_bottom));
            if let Some((t, b)) = self.host_band {
                self.last_script = Some((t, b, self.vp_right));
            }
            // `script_geom` is a top and a height on the item's line, which a
            // quarter-turned item's viewport box does not have.
            let script_geom = self
                .host_band
                .filter(|_| self.frame == RunFrame::Viewport)
                .map(|_| (self.vp_top, self.vp_bottom - self.vp_top));
            // The em height, read along the frame's y whichever way the run is turned.
            let line_height = band_bottom - band_top;
            // Back to viewport coordinates for the item and its word boxes.
            let frame = self.frame;
            let bbox = frame.to_viewport(&RectF {
                left: self.vp_left,
                top: band_top,
                right: self.vp_right,
                bottom: band_bottom,
            });
            if frame != RunFrame::Viewport {
                for w in &mut self.words {
                    let b = frame.to_viewport(&RectF {
                        left: w.x,
                        top: w.y,
                        right: w.x + w.width,
                        bottom: w.y + w.height,
                    });
                    (w.x, w.y, w.width, w.height) =
                        (b.left, b.top, b.right - b.left, b.bottom - b.top);
                }
            }

            let mut item = TextItem {
                text: trimmed.to_string(),
                x: bbox.left,
                y: bbox.top,
                width: bbox.right - bbox.left,
                height: bbox.bottom - bbox.top,
                rotation: self.rotation_deg,
                font_name: self.font_name.clone(),
                font_size: Some(if self.font_size > 0.0 {
                    self.font_size
                } else {
                    line_height
                }),
                font_height: self.font_height,
                font_ascent: self.font_ascent,
                font_descent: self.font_descent,
                font_weight: self.font_weight,
                font_flags: self.font_flags,
                text_width: if self.text_width > 0.0 {
                    Some(self.text_width)
                } else {
                    None
                },
                font_is_buggy: self.font_is_buggy,
                // Majority vote: a stray mapped char (e.g. a space) inside an
                // otherwise unmappable Type3 run must not rescue the item.
                has_unicode_map_error: self.unmapped_char_count * 2 >= self.char_count.max(1),
                mcid: self.mcid,
                fill_color: self.fill_color.clone(),
                stroke_color: self.stroke_color.clone(),
                char_codes: std::mem::take(&mut self.char_codes),
                trailing_space_generated: self.pending_space_generated,
                followed_by_space: self.pending_space && self.dir_rtl != Some(true),
                confidence: None,
                ocr_faint: false,
                link: None,
                strike: false,
                underline: false,
                sup: false,
                sub: false,
                style_pieces: Vec::new(),
                script_geom,
                math: false,
                words: std::mem::take(&mut self.words),
            };
            item.style_pieces = self.weight_pieces(&item);
            items.push(item);
        }

        let mut reversed_items = std::mem::take(&mut self.reversed_items);
        if self.reversed && items.len() > items_before {
            reversed_items.push(items.len() - 1);
        }
        *self = Self::new(self.emit_words, self.extract_text_metadata);
        self.reversed_items = reversed_items;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn rtl_ligature_glyphs_come_back_in_reading_order() {
        let order = |s: &str| {
            let units: Vec<u32> = s.chars().map(u32::from).collect();
            glyph_logical_order(&units)
                .map(|o| o.into_iter().filter_map(char::from_u32).collect::<String>())
        };
        // PDFium order of a split /ToUnicode entry is reversed (#545)
        assert_eq!(order("يف").as_deref(), Some("في"));
        assert_eq!(order("هللا").as_deref(), Some("الله"));
        // lam-alef glyphs mapped to "لا" / "لأ" come back alef first
        assert_eq!(order("ال").as_deref(), Some("لا"));
        assert_eq!(order("أل").as_deref(), Some("لأ"));
        // a presentation-form ligature (U+FEFB, U+FDF2) is split in reading order already
        assert_eq!(order("لا"), None);
        assert_eq!(order("الله"), None);
        // marks and spaces inside the glyph: its runs come back in reverse order, letters
        // reversed, a run of marks or digits in its own order (PDFium output -> /ToUnicode)
        let cases = [
            ("\u{0627}\u{064E}\u{0644}", "\u{0644}\u{064E}\u{0627}"), // لَا
            ("\u{064B}\u{0627}\u{0644}", "\u{0644}\u{0627}\u{064B}"), // لاً (stc)
            ("\u{0627}\u{0644}\u{064B}", "\u{064B}\u{0644}\u{0627}"),
            ("\u{0651}\u{0644}", "\u{0644}\u{0651}"), // لّ
            ("هّللا", "اللّه"),
            ("هللا ىلص", "صلى الله"),
            // shadda + fatha form one weak run and keep their order
            (
                "\u{0627}\u{0651}\u{064E}\u{0644}",
                "\u{0644}\u{0651}\u{064E}\u{0627}",
            ),
            ("١٢ب", "ب١٢"),
        ];
        for (pdfium, tounicode) in cases {
            assert_eq!(order(pdfium).as_deref(), Some(tounicode), "{pdfium}");
        }
        // PDFium mirrors a bracket in an RTL run, which puts "(ب)" back as it was
        assert_eq!(order("(ب)"), None);
        // Latin ligatures, single glyphs, and glyphs with no RTL letter keep their order
        assert_eq!(order("fi"), None);
        assert_eq!(order("ffi"), None);
        assert_eq!(order("ف"), None);
        assert_eq!(order("١٢"), None);
        assert_eq!(order("\u{0651}\u{064E}"), None);
    }

    #[test]
    fn em_clamp_cuts_broken_metric_boxes_only() {
        // 62pt loose box around a 12pt em line with baseline at 360: cut to a normal band
        let (t, b) = em_clamped_bounds(300.0, 362.0, Some(12.0), Some(360.0));
        assert!((t - 346.8).abs() < 0.01 && (b - 362.0).abs() < 0.01);
        // a healthy 15pt box, or one with no em / baseline, is left alone
        assert_eq!(
            em_clamped_bounds(348.0, 363.0, Some(12.0), Some(360.0)),
            (348.0, 363.0)
        );
        assert_eq!(
            em_clamped_bounds(300.0, 362.0, None, Some(360.0)),
            (300.0, 362.0)
        );
    }

    #[test]
    fn math_alphanumerics_fold_to_plain() {
        let fold = |s: &str| {
            s.chars()
                .map(|c| normalize_punct(c, false))
                .collect::<String>()
        };
        assert_eq!(fold("𝐿𝑜𝑤 𝐵𝐴𝑉 = 𝑅𝑍𝑀𝑆"), "Low BAV = RZMS");
        assert_eq!(fold("𝐱 𝔸 𝟙𝟚 𝛼𝛽 𝚺 ∂"), "x A 12 αβ Σ ∂");
    }

    #[test]
    fn encode_pixels_png_infers_color_type() {
        for (bpp, expected_color) in [
            (1, image::ColorType::L8),
            (3, image::ColorType::Rgb8),
            (4, image::ColorType::Rgba8),
        ] {
            let pixels = vec![0x7Fu8; 2 * 3 * bpp];
            let png = encode_pixels_png(&pixels, 2, 3).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            let decoded = image::load_from_memory(&png).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (2, 3));
            assert_eq!(decoded.color(), expected_color);
        }
    }

    #[test]
    fn encode_pixels_png_rejects_mismatched_length() {
        assert!(encode_pixels_png(&[0u8; 5], 2, 3).is_err());
        assert!(encode_pixels_png(&[], 2, 3).is_err());
        assert!(encode_pixels_png(&[0u8; 3], 0, 0).is_err());
    }

    fn rotated_text_pdf() -> Vec<u8> {
        let content =
            b"BT /F1 10 Tf 20 40 Td (FIRSTMARK) Tj ET\nBT /F1 10 Tf 20 250 Td (SECONDMARK) Tj ET";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Rotate 90 /Resources << /Font << /F1 7 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Rotate 270 /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>".to_vec(),
            [
                format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
                content,
                b"\nendstream",
            ]
            .concat(),
            [
                format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
                content,
                b"\nendstream",
            ]
            .concat(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            pdf.extend_from_slice(object);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    /// One normal page plus a `/UserUnit 36` page whose text is written at
    /// 0.3 pt — real size 10.8 pt. PDFium reports the raw sub-point metrics,
    /// so without the user-unit rescale every char on page 2 dies in the
    /// zero-height (< 0.5 pt) filter, which is exactly how spreadsheet-export
    /// invoices used to parse as completely empty pages.
    fn user_unit_pdf() -> Vec<u8> {
        let normal = b"BT /F1 10 Tf 20 40 Td (NORMALMARK) Tj ET";
        let tiny = b"BT /F1 0.3 Tf 2 50 Td (TINYMARK) Tj ET";
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Resources << /Font << /F1 7 0 R >> >> /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 40 100] /UserUnit 36 /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>".to_vec(),
            [
                format!("<< /Length {} >>\nstream\n", normal.len()).as_bytes(),
                normal.as_slice(),
                b"\nendstream",
            ]
            .concat(),
            [
                format!("<< /Length {} >>\nstream\n", tiny.len()).as_bytes(),
                tiny.as_slice(),
                b"\nendstream",
            ]
            .concat(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            pdf.extend_from_slice(object);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn user_unit_page_extracts_text_at_real_scale() {
        let pages =
            extract_pages_from_input(&PdfInput::Bytes(user_unit_pdf()), None, usize::MAX, None)
                .unwrap();

        assert_eq!(pages.len(), 2);

        // The normal page is untouched by the user-unit machinery.
        assert_eq!((pages[0].page_width, pages[0].page_height), (200.0, 300.0));
        let normal_text: String = pages[0]
            .text_items
            .iter()
            .map(|i| i.text.as_str())
            .collect();
        assert!(normal_text.contains("NORMALMARK"), "page 1: {normal_text}");

        // The /UserUnit 36 page reports its real dimensions...
        assert_eq!(
            (pages[1].page_width, pages[1].page_height),
            (40.0 * 36.0, 100.0 * 36.0)
        );
        // ...and its 0.3 pt-written text survives extraction at ~10.8 pt.
        let tiny_items: Vec<_> = pages[1]
            .text_items
            .iter()
            .filter(|i| i.text.contains("TINYMARK"))
            .collect();
        assert_eq!(tiny_items.len(), 1, "items: {:?}", pages[1].text_items);
        let item = tiny_items[0];
        assert!(
            item.height > 5.0 && item.height < 20.0,
            "expected ~10.8pt tall text, got {}",
            item.height
        );
        // Baseline sanity: the text sits in the upper half of the page in
        // top-left viewport coordinates (written at y=50 of 100, scaled 36x).
        assert!(
            (item.y - (100.0 - 50.3) * 36.0).abs() < 36.0,
            "unexpected y: {}",
            item.y
        );
    }

    fn type1_page_pdf(base_font: &str, content: &str) -> Vec<u8> {
        let content = content.as_bytes();
        let objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base_font} >>").into_bytes(),
            [
                format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
                content,
                b"\nendstream",
            ]
            .concat(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            pdf.extend_from_slice(object);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    fn assert_x_near(item: &TextItem, want: f32) {
        assert!(
            (item.x - want).abs() < 0.25,
            "text {:?} x={} want {want}",
            item.text,
            item.x
        );
    }

    /// Issue #504: a `TJ` row places `CODE1`, `SOME DESCRIPTION`, and `48.`,
    /// then `PROD1` is drawn back inside the first gap. The short `48.` run
    /// must not swallow `PROD1`, or the description is dropped as overpaint.
    #[test]
    fn short_run_backward_jump_keeps_intervening_text() {
        let content = "BT /F1 8 Tf 1 0 0 1 10 700 Tm [(CODE1) -12500 (SOME DESCRIPTION) -27917 (48.)] TJ ET\n\
                       BT /F1 8 Tf 1 0 0 1 70 700 Tm (PROD1) Tj ET";
        let pages = extract_pages_from_input(
            &PdfInput::Bytes(type1_page_pdf("Helvetica", content)),
            None,
            usize::MAX,
            None,
        )
        .unwrap();
        let items = &pages[0].text_items;
        assert_eq!(
            items.len(),
            4,
            "items: {:?}",
            items
                .iter()
                .map(|it| (it.text.as_str(), it.x, it.width))
                .collect::<Vec<_>>()
        );
        let by_text = |text: &str| {
            items
                .iter()
                .find(|it| it.text == text)
                .unwrap_or_else(|| panic!("missing {text:?} in {items:?}"))
        };
        assert_x_near(by_text("CODE1"), 10.0);
        assert_x_near(by_text("PROD1"), 70.0);
        assert_x_near(by_text("SOME DESCRIPTION"), 137.6);
        assert_x_near(by_text("48."), 441.4);
    }

    /// Issue #505: Times-Roman 7.7pt, "90000" drawn first on a baseline 5pt
    /// below the short "13", which is itself left of "18 Jul, 2025". "90000"
    /// is just under 20pt wide, so the same short-run backward jump used to
    /// merge it with "13" and the overlap then dropped both.
    #[test]
    fn short_run_backward_jump_on_offset_baseline_keeps_each_string() {
        let content = "BT /F1 7.7 Tf 1 0 0 1 121.33 392.47 Tm (90000) Tj ET\n\
                       BT /F1 7.7 Tf 1 0 0 1 36 397.48 Tm (13) Tj ET\n\
                       BT /F1 7.7 Tf 1 0 0 1 58.68 397.48 Tm (18 Jul, 2025) Tj ET";
        let pages = extract_pages_from_input(
            &PdfInput::Bytes(type1_page_pdf("Times-Roman", content)),
            None,
            usize::MAX,
            None,
        )
        .unwrap();
        let items = &pages[0].text_items;
        let got: Vec<(&str, f32)> = items.iter().map(|it| (it.text.as_str(), it.x)).collect();
        assert_eq!(
            got.len(),
            3,
            "expected 90000, 13, and the date as separate items, got {got:?}"
        );
        let by_text = |text: &str| {
            items
                .iter()
                .find(|it| it.text == text)
                .unwrap_or_else(|| panic!("missing {text:?} in {got:?}"))
        };
        assert_x_near(by_text("90000"), 121.33);
        assert_x_near(by_text("13"), 36.0);
        assert_x_near(by_text("18 Jul, 2025"), 58.68);
    }

    /// A same-line kern of a fraction of a glyph must stay one item. The
    /// adjustment is large enough that the strict boxes overlap (negative
    /// gap) and small enough to be ordinary kerning, not a column jump.
    #[test]
    fn small_negative_kerning_stays_one_item() {
        // 250 thousandths of an em at 12pt is 3pt of pull-together — about
        // half a glyph of Helvetica 'A' (advance 8pt), well under three
        // character widths.
        let content = "BT /F1 12 Tf 1 0 0 1 72 700 Tm [(A) 250 (VATAR)] TJ ET";
        let pdf = type1_page_pdf("Helvetica", content);

        {
            let lib = pdfium::Library::init();
            let doc = lib.load_document_from_bytes(&pdf, None).unwrap();
            let page = doc.page(0).unwrap();
            let text_page = page.text().unwrap();
            let a = text_page.char_at(0).unwrap().char_box().unwrap();
            let v = text_page.char_at(1).unwrap().char_box().unwrap();
            let gap = v.left - a.right;
            assert!(
                gap < -0.5 && gap > -8.0,
                "kerning fixture gap {gap} should be a small negative overlap, not a column jump"
            );
        }

        let pages =
            extract_pages_from_input(&PdfInput::Bytes(pdf), None, usize::MAX, None).unwrap();
        let items = &pages[0].text_items;
        assert_eq!(
            items.len(),
            1,
            "items: {:?}",
            items.iter().map(|it| it.text.as_str()).collect::<Vec<_>>()
        );
        assert_eq!(items[0].text, "AVATAR");
    }

    // A run turned a quarter turn advances along y. Read in viewport coordinates, every
    // glyph of a run reading top to bottom sat "below" the one before it, so the run was
    // cut at each glyph gap; a run reading bottom to top stayed whole.
    #[test]
    fn quarter_turned_lines_stay_whole_in_both_directions() {
        // `0 -1 1 0` turns the text 90° clockwise (reads top to bottom, lines stack right
        // to left); `0 1 -1 0` turns it the other way.
        let content = "BT /F1 12 Tf 0 -1 1 0 300 700 Tm (Revenue rose by twelve percent.) Tj ET\n\
                       BT /F1 12 Tf 0 -1 1 0 282 700 Tm (Costs fell by three percent.) Tj ET\n\
                       BT /F1 12 Tf 0 1 -1 0 100 300 Tm (Revenue rose by twelve percent.) Tj ET\n\
                       BT /F1 12 Tf 0 1 -1 0 118 300 Tm (Costs fell by three percent.) Tj ET";
        let pages = extract_pages_from_input(
            &PdfInput::Bytes(type1_page_pdf("Helvetica", content)),
            None,
            usize::MAX,
            None,
        )
        .unwrap();
        let lines = |rotation: f32| {
            let mut lines = pages[0]
                .text_items
                .iter()
                .filter(|it| (it.rotation - rotation).abs() < 1.0)
                .map(|it| it.text.as_str())
                .collect::<Vec<_>>();
            lines.sort_unstable();
            lines
        };
        let expected = [
            "Costs fell by three percent.",
            "Revenue rose by twelve percent.",
        ];
        assert_eq!(lines(90.0), expected, "reading top to bottom");
        assert_eq!(lines(270.0), expected, "reading bottom to top");

        // The item's box is in viewport coordinates either way: one line height wide.
        for item in &pages[0].text_items {
            assert!(
                item.width < 20.0 && item.height > 100.0,
                "{:?} is {}x{}",
                item.text,
                item.width,
                item.height
            );
        }
    }

    /// TeX-style output sets `1 Tf` and puts the real size in `Tm`, so the
    /// `Tf` operand is 1 and glyph advances come back at 1pt scale. The
    /// backward-jump cutoff must still be measured in page units, or ordinary
    /// kerning (and ligatures like "fi") would split words apart.
    #[test]
    fn tm_scaled_kerning_stays_one_item() {
        let content = "BT /F1 1 Tf 12 0 0 12 72 700 Tm [(A) 250 (VATAR)] TJ ET";
        let pages = extract_pages_from_input(
            &PdfInput::Bytes(type1_page_pdf("Helvetica", content)),
            None,
            usize::MAX,
            None,
        )
        .unwrap();
        let items = &pages[0].text_items;
        assert_eq!(
            items.iter().map(|it| it.text.as_str()).collect::<Vec<_>>(),
            vec!["AVATAR"]
        );
    }

    #[test]
    fn rotated_pages_use_viewport_dimensions_and_keep_edge_text() {
        let pages =
            extract_pages_from_input(&PdfInput::Bytes(rotated_text_pdf()), None, usize::MAX, None)
                .unwrap();

        assert_eq!(pages.len(), 2);
        for page in &pages {
            assert_eq!((page.page_width, page.page_height), (300.0, 200.0));
            let raw_text = page
                .text_items
                .iter()
                .map(|item| item.text.as_str())
                .collect::<String>()
                .replace(char::is_whitespace, "");
            assert!(raw_text.contains("FIRSTMARK"), "raw text: {raw_text}");
            assert!(raw_text.contains("SECONDMARK"), "raw text: {raw_text}");
        }

        let parsed = crate::projection::project_pages_to_grid(pages);
        for page in parsed {
            let text = page
                .text_items
                .iter()
                .map(|item| item.text.as_str())
                .collect::<String>()
                .replace(char::is_whitespace, "");
            assert!(text.contains("FIRSTMARK"), "extracted text: {text}");
            assert!(text.contains("SECONDMARK"), "extracted text: {text}");
            assert!(
                page.text_items
                    .iter()
                    .all(|item| item.x + item.width <= page.page_width + 0.1)
            );
        }
    }

    // A glyph PDFium flags with a raw /ToUnicode map error normally counts
    // toward the item's unmapped tally...
    #[test]
    fn unrecovered_map_error_counts_as_unmapped() {
        assert!(counts_as_unmapped(false, true));
    }

    // ...but once the decoder recovers it (glyph-name / reverse-cmap /
    // outline-hash resolver) the text is correct, so it must NOT count — this
    // is the fix that stops the OCR merge from discarding fully-recovered
    // buggy-font items as "unusable native".
    #[test]
    fn recovered_map_error_does_not_count_as_unmapped() {
        assert!(!counts_as_unmapped(true, true));
    }

    // A cleanly-mapped glyph never counts, recovered or not.
    #[test]
    fn cleanly_mapped_glyph_never_counts_as_unmapped() {
        assert!(!counts_as_unmapped(false, false));
        assert!(!counts_as_unmapped(true, false));
    }

    fn segment_with_one_char() -> SegmentBuilder {
        let mut segment = SegmentBuilder::new(false, true);
        segment.text = "A".into();
        segment.vp_left = 1.0;
        segment.vp_right = 7.0;
        segment.vp_top = 2.0;
        segment.vp_bottom = 12.0;
        segment.char_count = 1;
        segment.has_content = true;
        segment.char_codes = vec![65];
        segment
    }

    #[test]
    fn generated_trailing_space_is_exposed_without_changing_trimmed_text() {
        let mut segment = segment_with_one_char();
        segment.mark_pending_space(true, 32);
        let mut items = Vec::new();
        segment.flush(&mut items);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "A");
        assert_eq!(items[0].char_codes, vec![65, 32]);
        assert!(items[0].trailing_space_generated);
    }

    #[test]
    fn real_trailing_space_is_not_marked_as_generated() {
        let mut segment = segment_with_one_char();
        segment.mark_pending_space(false, 32);
        let mut items = Vec::new();
        segment.flush(&mut items);

        assert_eq!(items[0].char_codes, vec![65, 32]);
        assert!(!items[0].trailing_space_generated);
    }

    #[test]
    fn disabled_text_metadata_does_not_accumulate_source_codes() {
        let mut segment = SegmentBuilder::new(false, false);
        segment.text = "A".into();
        segment.vp_left = 1.0;
        segment.vp_right = 7.0;
        segment.vp_top = 2.0;
        segment.vp_bottom = 12.0;
        segment.char_count = 1;
        segment.has_content = true;
        segment.mark_pending_space(true, 32);
        let mut items = Vec::new();
        segment.flush(&mut items);

        assert!(items[0].char_codes.is_empty());
        assert!(!items[0].trailing_space_generated);
    }

    fn strike_item() -> TextItem {
        TextItem {
            text: "word".to_string(),
            x: 100.0,
            y: 100.0,
            width: 40.0,
            height: 10.0,
            ..Default::default()
        }
    }

    fn h_stroke(x1: f32, x2: f32, y: f32) -> GraphicPrimitive {
        GraphicPrimitive::Stroke {
            x1,
            y1: y,
            x2,
            y2: y,
            color: None,
            width: 0.5,
        }
    }

    #[test]
    fn strike_midline_stroke_detected() {
        let mut items = [strike_item()];
        // Line through the vertical middle (y≈105) spanning the item width.
        assign_strikethrough(&mut items, &[h_stroke(100.0, 140.0, 105.0)]);
        assert!(items[0].strike);
    }

    #[test]
    fn strike_underline_not_detected() {
        let mut items = [strike_item()];
        // Line near the baseline (bottom, y≈110) is an underline, not a strike.
        assign_strikethrough(&mut items, &[h_stroke(100.0, 140.0, 110.0)]);
        assert!(!items[0].strike);
    }

    #[test]
    fn strike_short_line_not_detected() {
        let mut items = [strike_item()];
        // Mid-band but only covers ~25% of the item width.
        assign_strikethrough(&mut items, &[h_stroke(100.0, 110.0, 105.0)]);
        assert!(!items[0].strike);
    }

    fn colored_h_stroke(x1: f32, x2: f32, y: f32, argb: &str) -> GraphicPrimitive {
        GraphicPrimitive::Stroke {
            x1,
            y1: y,
            x2,
            y2: y,
            color: Some(argb.to_string()),
            width: 0.0,
        }
    }

    #[test]
    fn underline_dark_line_at_baseline_detected() {
        let mut items = [strike_item()];
        assign_text_decorations(
            &mut items,
            &[colored_h_stroke(98.0, 142.0, 109.4, "ff000000")],
            &[],
        );
        assert!(items[0].underline);
    }

    #[test]
    fn underline_white_box_border_not_detected() {
        // #717: PDF editors replace text by painting a white box over it and drawing
        // the new text on top; the box's white hairline border runs along the new
        // text's baseline, but it is invisible on the page, so it is no underline.
        let mut items = [strike_item()];
        let edges = [
            colored_h_stroke(98.0, 142.0, 109.4, "ffffffff"),
            colored_h_stroke(98.0, 142.0, 102.5, "ffffffff"),
        ];
        assign_text_decorations(&mut items, &edges, &[]);
        assert!(!items[0].underline);
        // A fully transparent line draws nothing either.
        assign_text_decorations(
            &mut items,
            &[colored_h_stroke(98.0, 142.0, 109.4, "00000000")],
            &[],
        );
        assert!(!items[0].underline);
        // Nor is a white midline a strikethrough of dark text.
        assign_text_decorations(
            &mut items,
            &[colored_h_stroke(98.0, 142.0, 105.0, "ffffffff")],
            &[],
        );
        assert!(!items[0].strike);
    }

    #[test]
    fn underline_white_line_under_white_text_detected() {
        // White text on a dark banner can still carry a white underline.
        let mut items = [TextItem {
            fill_color: Some("ffffffff".to_string()),
            ..strike_item()
        }];
        assign_text_decorations(
            &mut items,
            &[colored_h_stroke(98.0, 142.0, 109.4, "ffffffff")],
            &[],
        );
        assert!(items[0].underline);
    }

    fn ti(text: &str, x: f32, y: f32, w: f32, h: f32) -> TextItem {
        TextItem {
            text: text.to_string(),
            x,
            y,
            width: w,
            height: h,
            ..Default::default()
        }
    }

    #[test]
    fn dedup_keeps_adjacent_lines_despite_tall_loose_box() {
        // #486: a 9pt hyphen in Cambria Math (Ascent 3116 / Descent -2463)
        // stretches its line to 50.2pt tall, covering 78% of the line above
        // with a 3.9x area ratio — just under the old cutoffs. Adjacent
        // lines must survive; overpaint dedupe requires a shared baseline.
        let mut items = vec![
            ti(
                "Based upon payment history, the otherwise applicable premium shall be modified.",
                72.0,
                83.9,
                325.6,
                10.0,
            ),
            ti(
                "if there are no late fees in the previous 24 months. History is re-",
                72.0,
                74.4,
                254.7,
                50.2,
            ),
            ti("evaluated at each renewal.", 72.0, 104.7, 107.6, 10.0),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(
            items.len(),
            3,
            "tall loose box must not drop the line above"
        );
    }

    #[test]
    fn dedup_same_line_allows_true_overpaint() {
        // Identical boxes on the same baseline still dedupe.
        assert!(dedup_same_line(
            &ti("old", 0.0, 0.0, 10.0, 5.0),
            &ti("new", 0.0, 0.0, 10.0, 5.0)
        ));
        // 10.4pt-apart baselines with 10pt-tall boxes do not share a line.
        assert!(!dedup_same_line(
            &ti("a", 72.0, 83.9, 325.6, 10.0),
            &ti("b", 72.0, 74.4, 254.7, 50.2)
        ));
    }

    #[test]
    fn clamped_vertical_bounds_uses_ink_for_pathological_loose() {
        // #486 hyphen: 50.2pt loose box, ~0.6pt ink (~84x disproportion).
        let loose = RectF {
            left: 0.0,
            top: 74.4,
            right: 10.0,
            bottom: 124.6,
        };
        let strict = RectF {
            left: 0.0,
            top: 90.0,
            right: 10.0,
            bottom: 90.6,
        };
        let (top, bottom) = clamped_vertical_bounds(&loose, &strict);
        assert_eq!((top, bottom), (90.0, 90.6));
        // Normal 10pt line (10pt loose, 3pt ink: 3.3x) is untouched.
        let normal_loose = RectF {
            left: 0.0,
            top: 83.9,
            right: 10.0,
            bottom: 93.9,
        };
        let normal_strict = RectF {
            left: 0.0,
            top: 90.0,
            right: 10.0,
            bottom: 93.0,
        };
        let (top, bottom) = clamped_vertical_bounds(&normal_loose, &normal_strict);
        assert_eq!((top, bottom), (83.9, 93.9));
        // Hairline punctuation (12.3pt loose, 0.6pt ink: ~20x) is untouched:
        // clamping it would detach periods from their words.
        let hair_loose = RectF {
            left: 0.0,
            top: 119.0,
            right: 10.0,
            bottom: 131.3,
        };
        let hair_strict = RectF {
            left: 0.0,
            top: 130.0,
            right: 10.0,
            bottom: 130.6,
        };
        let (top, bottom) = clamped_vertical_bounds(&hair_loose, &hair_strict);
        assert_eq!((top, bottom), (119.0, 131.3));
        // Display math (39.9pt loose, 9.9pt ink: 4x) is untouched.
        let math_loose = RectF {
            left: 0.0,
            top: 79.0,
            right: 10.0,
            bottom: 118.9,
        };
        let math_strict = RectF {
            left: 0.0,
            top: 90.0,
            right: 10.0,
            bottom: 99.9,
        };
        let (top, bottom) = clamped_vertical_bounds(&math_loose, &math_strict);
        assert_eq!((top, bottom), (79.0, 118.9));
    }

    #[test]
    fn dedup_drops_earlier_exact_duplicate() {
        let mut items = vec![
            ti("hello", 0.0, 0.0, 10.0, 5.0),
            ti("hello", 1.0, 0.0, 10.0, 5.0),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].x, 1.0);
    }

    #[test]
    fn dedup_keeps_non_overlapping() {
        let mut items = vec![ti("a", 0.0, 0.0, 5.0, 5.0), ti("b", 100.0, 100.0, 5.0, 5.0)];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn dedup_drops_earlier_when_different_text_overlaps_heavily() {
        let mut items = vec![
            ti("old", 0.0, 0.0, 10.0, 5.0),
            ti("new", 0.0, 0.0, 10.0, 5.0),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "new");
    }

    #[test]
    fn dedup_keeps_both_when_different_text_overlaps_lightly() {
        let mut items = vec![
            ti("aaa", 0.0, 0.0, 10.0, 5.0),
            ti("bbb", 9.0, 0.0, 10.0, 5.0),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn dedup_keeps_overlapping_diagonal_lines() {
        // Two stacked lines of one rotated block: their loose axis-aligned
        // bounding boxes overlap heavily, but both must survive (the
        // "Paris has the" / "eiffel tower" @51° regression).
        let mut items = vec![
            TextItem {
                rotation: 51.0,
                ..ti("Paris has the", 0.0, 0.0, 100.0, 40.0)
            },
            TextItem {
                rotation: 51.0,
                ..ti("eiffel tower", 5.0, 5.0, 100.0, 40.0)
            },
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn dedup_keeps_value_merged_with_leader_under_label() {
        // #622: the dots under a label and the value after them are one item;
        // the label painted later must not take it for an overpainted layer.
        let mut items = vec![
            ti("....................4711000001", 48.0, 172.0, 189.6, 12.3),
            ti("Invoice number", 48.0, 172.0, 75.4, 12.3),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn dedup_drops_leader_under_value_not_value() {
        // #622: a dot run painted under (after) a value is decoration.
        let mut items = vec![
            ti("0A1B2C-3D4E5F-6A7B8C", 176.4, 214.0, 81.6, 12.3),
            ti("....................", 176.4, 214.0, 61.2, 12.3),
            ti(
                "..........................................",
                48.0,
                214.0,
                128.4,
                12.3,
            ),
            ti("Account", 48.0, 214.0, 41.6, 12.3),
        ];
        dedup_overlapping_items(&mut items, false);
        let texts: Vec<_> = items.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["0A1B2C-3D4E5F-6A7B8C", "Account"]);
    }

    #[test]
    fn dedup_still_drops_restamp_differing_only_in_leader_length() {
        let mut items = vec![
            ti("Intro ....... 3", 0.0, 0.0, 100.0, 10.0),
            ti("Intro ......... 3", 0.0, 0.0, 100.0, 10.0),
        ];
        dedup_overlapping_items(&mut items, false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Intro ......... 3");
    }

    #[test]
    fn strip_leader_runs_keeps_short_dot_runs() {
        assert_eq!(strip_leader_runs("U.S. Inc..."), "U.S. Inc...");
        assert_eq!(strip_leader_runs("Total . . . . 330"), "Total 330");
        assert_eq!(strip_leader_runs("________"), "");
    }

    /// Exhaustive-search oracle: applies the dedup rule ("drop an item iff
    /// some later upright item passes the pair predicate") by checking every
    /// pair. The grid-backed search must match this on any layout.
    fn dedup_overlapping_items_exhaustive(items: &mut Vec<TextItem>) {
        if items.len() < 2 {
            return;
        }
        let mut keep = vec![true; items.len()];
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                if is_diagonal_rotation(items[i].rotation)
                    || is_diagonal_rotation(items[j].rotation)
                {
                    continue;
                }
                if dedup_pair_drops_earlier(items, i, j, false) {
                    keep[i] = false;
                    break;
                }
            }
        }
        for l in 0..items.len() {
            if keep[l]
                && !is_diagonal_rotation(items[l].rotation)
                && is_pure_leader(&items[l])
                && (0..items.len()).any(|c| {
                    c != l
                        && !is_diagonal_rotation(items[c].rotation)
                        && leader_covered(&items[l], &items[c])
                })
            {
                keep[l] = false;
            }
        }
        let mut idx = 0;
        items.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
    }

    #[test]
    fn dedup_grid_matches_exhaustive_on_random_layouts() {
        // Deterministic LCG so failures reproduce.
        let mut state = 0x2545F4914F6CDD1Du64;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as f32 / (1u64 << 31) as f32
        };
        for round in 0..50 {
            let n = 20 + (round * 17) % 300;
            let mut items: Vec<TextItem> = (0..n)
                .map(|k| {
                    // Cluster positions so overlaps are common, vary size so
                    // both the area-ratio skip and the oversized side-list
                    // trigger, and reuse a small text alphabet so exact-match
                    // dedup fires.
                    let big = next() < 0.05;
                    TextItem {
                        rotation: if next() < 0.1 { 51.0 } else { 0.0 },
                        ..ti(
                            ["a", "b", "cc", "ddd"][k % 4],
                            next() * 200.0,
                            next() * 3000.0,
                            if big { 500.0 } else { 4.0 + next() * 30.0 },
                            if big { 2000.0 } else { 4.0 + next() * 12.0 },
                        )
                    }
                })
                .collect();
            let mut expected = items.clone();
            dedup_overlapping_items_exhaustive(&mut expected);
            dedup_overlapping_items(&mut items, false);
            let got: Vec<_> = items
                .iter()
                .map(|it| (it.text.clone(), it.x, it.y))
                .collect();
            let want: Vec<_> = expected
                .iter()
                .map(|it| (it.text.clone(), it.x, it.y))
                .collect();
            assert_eq!(
                got, want,
                "grid dedup diverged from oracle on round {round}"
            );
        }
    }

    #[test]
    fn dedup_scales_to_ribbon_pages() {
        // Single-page CAD exports / receipt ribbons put 10⁵–10⁶ items on one
        // page; dedup must stay effectively linear there. A hang here (CI
        // timeout) means quadratic behavior regressed.
        let n: usize = 200_000;
        let mut items: Vec<TextItem> = (0..n)
            .map(|k| {
                // Every 10th item is a near-exact restamp of its predecessor
                // (slightly nudged, same text) so the exact-match dedup path
                // fires; everything else is a disjoint grid cell.
                let dup = k % 10 == 0 && k > 0;
                let base = if dup { k - 1 } else { k };
                let col = (base % 40) as f32;
                let row = (base / 40) as f32;
                ti(
                    "cell",
                    col * 5.0 + if dup { 0.3 } else { 0.0 },
                    row * 8.0,
                    4.0,
                    6.0,
                )
            })
            .collect();
        dedup_overlapping_items(&mut items, false);
        let dups = (n - 1) / 10;
        assert!(
            items.len() <= n - dups && items.len() >= n - 2 * dups,
            "expected ~{dups} restamped predecessors dropped, got {} of {n} items left",
            items.len()
        );
    }

    #[test]
    fn dedup_noop_for_empty_or_single() {
        let mut empty: Vec<TextItem> = vec![];
        dedup_overlapping_items(&mut empty, false);
        assert!(empty.is_empty());
        let mut one = vec![ti("x", 0.0, 0.0, 1.0, 1.0)];
        dedup_overlapping_items(&mut one, false);
        assert_eq!(one.len(), 1);
    }

    fn rot(text: &str, rotation: f32) -> TextItem {
        TextItem {
            rotation,
            ..ti(text, 10.0, 10.0, 20.0, 5.0)
        }
    }

    fn page_with(items: Vec<TextItem>) -> LitePage {
        LitePage {
            ocr_deskew: None,
            auto_upright_turns: 0,
            page_number: 1,
            page_label: None,
            page_width: 100.0,
            page_height: 100.0,
            content_bounds: None,
            text_items: items,
            graphics: Vec::new(),
            vector_graphics: None,
            struct_nodes: Vec::new(),
            image_refs: Vec::new(),
            annotations: None,
            form_fields: None,
            structure_tree: None,
        }
    }

    fn texts(page: &LitePage) -> Vec<&str> {
        page.text_items.iter().map(|it| it.text.as_str()).collect()
    }

    #[test]
    fn is_diagonal_rotation_matches() {
        // Within 2° of a right angle → not diagonal.
        assert!(!is_diagonal_rotation(0.0));
        assert!(!is_diagonal_rotation(1.9));
        assert!(!is_diagonal_rotation(90.0));
        assert!(!is_diagonal_rotation(271.5));
        assert!(!is_diagonal_rotation(358.5));
        // More than 2° off → diagonal (2.57° San-francisco case, 51°, 324°).
        assert!(is_diagonal_rotation(2.57));
        assert!(is_diagonal_rotation(51.0));
        assert!(is_diagonal_rotation(324.0));
    }

    #[test]
    fn skip_diagonal_keeps_only_upright_text() {
        let mut pages = vec![page_with(vec![
            rot("upright", 0.0),
            rot("slightly-skewed", 2.57),
            rot("diagonal", 51.0),
            rot("landscape", 90.0),
        ])];
        apply_content_filters(&mut pages, None, true);
        assert_eq!(texts(&pages[0]), vec!["upright", "landscape"]);
    }

    #[test]
    fn crop_box_keeps_only_items_fully_inside_region() {
        // 100×100 page; crop away the left half (left = 0.5) → survivors must
        // sit entirely within x ∈ [50, 100].
        let cb = crate::config::CropBox {
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.5,
        };
        let mut pages = vec![page_with(vec![
            ti("left", 10.0, 10.0, 20.0, 5.0),     // fully left → dropped
            ti("straddle", 45.0, 10.0, 20.0, 5.0), // crosses x=50 → dropped
            ti("right", 60.0, 10.0, 20.0, 5.0),    // fully right → kept
        ])];
        apply_content_filters(&mut pages, Some(&cb), false);
        assert_eq!(texts(&pages[0]), vec!["right"]);
    }

    #[test]
    fn content_filters_noop_without_options() {
        let mut pages = vec![page_with(vec![rot("diagonal", 45.0)])];
        apply_content_filters(&mut pages, None, false);
        assert_eq!(pages[0].text_items.len(), 1);
    }

    #[test]
    fn adjust_angle_no_rotation() {
        assert!((adjust_angle_for_rotation(0.5, 0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn adjust_angle_180() {
        let r = adjust_angle_for_rotation(PI, 2);
        assert!(r.abs() < 1e-5 || (r - 2.0 * PI).abs() < 1e-5);
    }

    #[test]
    fn adjust_angle_wraps_into_0_2pi() {
        let r = adjust_angle_for_rotation(0.0, 1);
        assert!((0.0..2.0 * PI).contains(&r));
    }

    #[test]
    fn decompose_scale_identity() {
        let m = pdfium::Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        };
        let (sx, sy) = decompose_scale(&m);
        assert!((sx - 1.0).abs() < 1e-5);
        assert!((sy - 1.0).abs() < 1e-5);
    }

    #[test]
    fn decompose_scale_uniform() {
        let m = pdfium::Matrix {
            a: 2.0,
            b: 0.0,
            c: 0.0,
            d: 2.0,
            e: 0.0,
            f: 0.0,
        };
        let (sx, sy) = decompose_scale(&m);
        assert!((sx - 2.0).abs() < 1e-4);
        assert!((sy - 2.0).abs() < 1e-4);
    }

    #[test]
    fn buggy_font_truetype_subset_prefix() {
        assert!(is_buggy_font("TTFoo", FontType::TrueType));
        assert!(is_buggy_font("ABCDEF+TTBar", FontType::TrueType));
        assert!(!is_buggy_font("Arial", FontType::TrueType));
    }

    #[test]
    fn buggy_font_type1_underscore() {
        assert!(is_buggy_font("ABCDEF_Foo", FontType::Type1));
        assert!(!is_buggy_font("ABCDEF_Foo", FontType::TrueType));
        assert!(!is_buggy_font("Short", FontType::Type1));
    }

    #[test]
    fn buggy_codepoint_ranges() {
        assert!(is_buggy_codepoint(0x00));
        assert!(is_buggy_codepoint(0x1F));
        assert!(!is_buggy_codepoint(0x20));
        assert!(is_buggy_codepoint(0xE001));
        assert!(is_buggy_codepoint(0xF8FF));
        assert!(!is_buggy_codepoint(0xE000));
        assert!(!is_buggy_codepoint(0xF900));
        // DEL + C1 controls (0x7F-0x9F): mangled-ToUnicode signature.
        assert!(is_buggy_codepoint(0x7F));
        assert!(is_buggy_codepoint(0x80));
        assert!(is_buggy_codepoint(0x9F));
        assert!(!is_buggy_codepoint(0xA0));
    }

    #[test]
    fn color_to_argb_hex_formats() {
        let c = pdfium::Color {
            r: 0xAB,
            g: 0xCD,
            b: 0xEF,
            a: 0x12,
        };
        assert_eq!(color_to_argb_hex(&c), "12abcdef");
        let z = pdfium::Color {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        assert_eq!(color_to_argb_hex(&z), "00000000");
    }

    fn vector_path(
        bbox: RectF,
        segments: Vec<pdfium::PathSegment>,
        stroke: bool,
        fill: bool,
        stroke_width: f32,
        color: pdfium::Color,
    ) -> PathObject {
        PathObject {
            bbox,
            stroke_color: stroke.then_some(color),
            fill_color: fill.then_some(color),
            stroke_width,
            is_stroked: stroke,
            is_filled: fill,
            segments,
        }
    }

    #[test]
    fn vector_graphics_reports_paint_curve_and_merges_axis_lines() {
        let black = pdfium::Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        let paths = vec![
            vector_path(
                RectF {
                    left: 10.0,
                    top: 10.0,
                    right: 30.0,
                    bottom: 11.0,
                },
                vec![
                    pdfium::PathSegment {
                        kind: SegmentKind::MoveTo,
                        x: 10.0,
                        y: 10.0,
                        close: false,
                    },
                    pdfium::PathSegment {
                        kind: SegmentKind::LineTo,
                        x: 20.0,
                        y: 10.0,
                        close: false,
                    },
                    pdfium::PathSegment {
                        kind: SegmentKind::BezierTo,
                        x: 20.0,
                        y: 10.0,
                        close: false,
                    },
                ],
                true,
                false,
                1.0,
                black,
            ),
            vector_path(
                RectF {
                    left: 20.0,
                    top: 10.2,
                    right: 30.0,
                    bottom: 11.0,
                },
                vec![
                    pdfium::PathSegment {
                        kind: SegmentKind::MoveTo,
                        x: 20.0,
                        y: 10.0,
                        close: false,
                    },
                    pdfium::PathSegment {
                        kind: SegmentKind::LineTo,
                        x: 30.0,
                        y: 10.0,
                        close: false,
                    },
                ],
                true,
                false,
                1.0,
                black,
            ),
        ];
        let output = build_vector_graphics(&paths, None);
        assert_eq!(output.shapes.len(), 2);
        assert!(output.shapes[0].has_curve);
        assert_eq!(output.shapes[0].stroke_color.as_deref(), Some("ff000000"));
        assert_eq!(output.lines.len(), 1);
        assert!((output.lines[0].x1 - 10.0).abs() < 0.001);
        assert!((output.lines[0].x2 - 30.0).abs() < 0.001);
        assert_eq!(output.lines[0].stroke_width, Some(1.0));
    }

    #[test]
    fn white_fill_on_content_margin_suppresses_lines_but_keeps_shape() {
        let white = pdfium::Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        // Unstroked solid-white fill whose left edge sits on the content
        // margin: with content bounds it must contribute no lines; without
        // content bounds the heuristic is inert and the edges survive.
        let rect_segments = vec![
            pdfium::PathSegment {
                kind: SegmentKind::MoveTo,
                x: 10.0,
                y: 10.0,
                close: false,
            },
            pdfium::PathSegment {
                kind: SegmentKind::LineTo,
                x: 100.0,
                y: 10.0,
                close: false,
            },
            pdfium::PathSegment {
                kind: SegmentKind::LineTo,
                x: 100.0,
                y: 50.0,
                close: false,
            },
            pdfium::PathSegment {
                kind: SegmentKind::LineTo,
                x: 10.0,
                y: 50.0,
                close: false,
            },
        ];
        let paths = vec![vector_path(
            RectF {
                left: 10.0,
                top: 10.0,
                right: 100.0,
                bottom: 50.0,
            },
            rect_segments,
            false,
            true,
            0.0,
            white,
        )];
        let content = Rect {
            x: 10.0,
            y: 5.0,
            width: 500.0,
            height: 700.0,
        };

        let with_bounds = build_vector_graphics(&paths, Some(&content));
        assert_eq!(with_bounds.shapes.len(), 1);
        assert!(with_bounds.lines.is_empty());

        let without_bounds = build_vector_graphics(&paths, None);
        assert!(!without_bounds.lines.is_empty());
    }

    #[test]
    fn white_fill_extends_to_consecutive_overlapping_white_fill() {
        let white = pdfium::Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let segments = |x1: f32, x2: f32| {
            vec![
                pdfium::PathSegment {
                    kind: SegmentKind::MoveTo,
                    x: x1,
                    y: 10.0,
                    close: false,
                },
                pdfium::PathSegment {
                    kind: SegmentKind::LineTo,
                    x: x2,
                    y: 10.0,
                    close: false,
                },
            ]
        };
        // First fill sits on the left content margin; the second is drawn
        // immediately after and overlaps it, so the blank area extends.
        let paths = vec![
            vector_path(
                RectF {
                    left: 10.0,
                    top: 10.0,
                    right: 60.0,
                    bottom: 50.0,
                },
                segments(10.0, 60.0),
                false,
                true,
                0.0,
                white,
            ),
            vector_path(
                RectF {
                    left: 59.0,
                    top: 10.0,
                    right: 120.0,
                    bottom: 50.0,
                },
                segments(59.0, 120.0),
                false,
                true,
                0.0,
                white,
            ),
        ];
        let content = Rect {
            x: 10.0,
            y: 5.0,
            width: 500.0,
            height: 700.0,
        };
        let output = build_vector_graphics(&paths, Some(&content));
        assert!(output.lines.is_empty());
    }

    #[test]
    fn vector_graphics_merges_consecutive_contained_solid_fills() {
        let blue = pdfium::Color {
            r: 0,
            g: 0,
            b: 255,
            a: 255,
        };
        let paths = vec![
            vector_path(
                RectF {
                    left: 0.0,
                    top: 0.0,
                    right: 20.0,
                    bottom: 20.0,
                },
                vec![],
                false,
                true,
                0.0,
                blue,
            ),
            vector_path(
                RectF {
                    left: 2.0,
                    top: 2.0,
                    right: 10.0,
                    bottom: 10.0,
                },
                vec![],
                false,
                true,
                0.0,
                blue,
            ),
        ];
        let output = build_vector_graphics(&paths, None);
        assert_eq!(output.shapes.len(), 1);
        assert_eq!(output.shapes[0].bbox.width, 20.0);
        assert_eq!(output.shapes[0].fill_color.as_deref(), Some("ff0000ff"));
    }

    #[test]
    fn vector_graphics_ignores_unpainted_and_diagonal_paths() {
        let path = vector_path(
            RectF {
                left: 0.0,
                top: 0.0,
                right: 10.0,
                bottom: 10.0,
            },
            vec![
                pdfium::PathSegment {
                    kind: SegmentKind::MoveTo,
                    x: 0.0,
                    y: 0.0,
                    close: false,
                },
                pdfium::PathSegment {
                    kind: SegmentKind::LineTo,
                    x: 10.0,
                    y: 10.0,
                    close: false,
                },
            ],
            false,
            false,
            0.0,
            pdfium::Color::default(),
        );
        let output = build_vector_graphics(&[path], None);
        assert!(output.shapes.is_empty());
        assert!(output.lines.is_empty());
    }

    #[test]
    fn extract_pages_from_input_missing_file_errors() {
        let res = extract_pages_from_input(
            &PdfInput::Path("/nonexistent/path/does-not-exist.pdf".to_string()),
            None,
            usize::MAX,
            None,
        );
        assert!(res.is_err());
    }

    #[test]
    fn page_error_is_fail_fast_by_default() {
        let mut page_errors = Vec::new();
        let result = resolve_page_result::<()>(
            3,
            Err(LiteParseError::Other("broken page".into())),
            false,
            &mut page_errors,
        );

        assert!(result.is_err());
        assert!(page_errors.is_empty());
    }

    #[test]
    fn page_error_can_be_collected_and_skipped() {
        let mut page_errors = Vec::new();
        let result = resolve_page_result::<()>(
            3,
            Err(LiteParseError::Other("broken page".into())),
            true,
            &mut page_errors,
        )
        .unwrap();

        assert!(result.is_none());
        assert_eq!(
            page_errors,
            vec![PageError {
                page_number: 3,
                message: "broken page".into(),
            }]
        );
    }

    #[test]
    fn image_cache_remove_page_drops_failed_pages_renders() {
        let image_ref = |id: &str, raw: &[u8]| ImageRef {
            id: id.to_string(),
            bbox: Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            obj_index: 0,
            format: "png".into(),
            pixel_width: 1,
            pixel_height: 1,
            rotation: 0.0,
            jpeg_bytes: None,
            raw_bytes: Some(raw.to_vec()),
            bits_per_pixel: 32,
            colorspace: 0,
        };
        let cached = |id: &str, page: u32, raw: &[u8]| CachedImage {
            raw_bytes: raw.to_vec(),
            id: id.to_string(),
            page,
            format: "png".into(),
            bytes: std::sync::Arc::new(Vec::new()),
        };

        let mut cache = ImageCache::default();
        cache.insert(&image_ref("p2_1", b"two"), cached("p2_1", 2, b"two"));
        cache.insert(&image_ref("p3_1", b"three"), cached("p3_1", 3, b"three"));

        // Page 2 failed after rendering: its cache entry must go so a later
        // duplicate of the same bytes can't claim `duplicate_of: "p2_1"` for
        // an image that was rolled back out of the output.
        cache.remove_page(2);

        assert!(cache.get(&image_ref("p5_1", b"two"), b"two").is_none());
        assert_eq!(
            cache
                .get(&image_ref("p5_2", b"three"), b"three")
                .map(|c| c.id.as_str()),
            Some("p3_1")
        );
    }

    #[test]
    fn font_space_cal_matches_sort_median_and_caps_samples() {
        let mut cal = FontSpaceCal::default();
        let mut raw = Vec::new();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for step in 0..(MAX_SPACE_CAL_SAMPLES + 64) {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            // Include duplicates and varied positive ratios.
            let value = if step % 7 == 0 {
                0.42
            } else {
                0.15 + ((state >> 33) as f32 / (1u64 << 31) as f32) * 0.8
            };
            cal.push(value);
            if raw.len() < MAX_SPACE_CAL_SAMPLES {
                raw.push(value);
            }
            if raw.len() < MIN_SPACE_CAL_SAMPLES {
                assert_eq!(cal.median(), None);
            } else {
                let mut sorted = raw.clone();
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mid = sorted.len() / 2;
                let expected = if sorted.len().is_multiple_of(2) {
                    (sorted[mid - 1] + sorted[mid]) / 2.0
                } else {
                    sorted[mid]
                };
                assert_eq!(
                    cal.median().map(f32::to_bits),
                    Some(expected.to_bits()),
                    "median diverged at step {step}"
                );
            }
        }
        assert_eq!(cal.samples.len(), MAX_SPACE_CAL_SAMPLES);
    }

    #[test]
    fn early_spaces_on_courier_page_do_not_trigger_repass() {
        let space_line = format!("{}a", "a ".repeat(40));
        let body_line = format!("{}abc", "abcdefghijklmnopqrstuvwxyz".repeat(3));
        let mut content = String::new();
        for i in 0..72 {
            let line = if i < 12 { &space_line } else { &body_line };
            let y = 820.0 - i as f32 * 11.0;
            content.push_str(&format!(
                "BT /F1 10 Tf 1 0 0 1 12 {y:.1} Tm ({line}) Tj ET\n"
            ));
        }
        let pdf = type1_page_pdf("Courier", &content);
        let lib = pdfium::Library::init();
        let doc = lib.load_document_from_bytes(&pdf, None).unwrap();
        let page = doc.page(0).unwrap();
        let text_page = page.text().unwrap();
        let view_box = page.view_box().unwrap();
        let opts = ExtractionOutputOptions::default();
        let math_chars = std::collections::HashSet::new();
        let dropped = std::cell::OnceCell::new();
        let args = (&page, &text_page, &view_box, None, &opts, &math_chars);

        let (pass1_items, cal, need_repass) =
            extract_page_text_items_pass(args, &dropped, None).unwrap();
        assert!(
            cal.get("Courier").and_then(FontSpaceCal::median).is_some(),
            "expected Courier calibration samples to be collected"
        );
        assert!(
            !need_repass,
            "pass 2 should be elided when no missing-space decision can change"
        );

        let (pass2_items, _, _) = extract_page_text_items_pass(args, &dropped, Some(cal)).unwrap();
        let pass1_texts: Vec<&str> = pass1_items.iter().map(|i| i.text.as_str()).collect();
        let pass2_texts: Vec<&str> = pass2_items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(pass1_texts, pass2_texts);
    }

    #[test]
    fn calibration_repass_triggers_only_when_decision_flips() {
        let mut cal = SpaceCal::new();
        let entry = cal.entry("TightFont".to_string()).or_default();
        for _ in 0..MIN_SPACE_CAL_SAMPLES {
            entry.push(0.28); // 0.7 * 0.28 * 10.0 = 1.96 (< 0.7 * 4.2 = 2.94, >= floor 1.47)
        }

        // Early fused gap (2.3pt vs 4.2pt space metric): pass 1 kept it fused, final
        // calibration splits it -> pass 2 must run.
        let early_fused = vec![("TightFont".to_string(), 2.3, 10.0, 4.2, false)];
        assert!(needs_calibration_repass(true, false, &early_fused, &cal));
        assert!(!needs_calibration_repass(true, true, &early_fused, &cal));
        assert!(!needs_calibration_repass(false, false, &early_fused, &cal));

        // Candidate gap narrower than the calibrated threshold (1.5pt <= 1.96pt):
        // pass 2 would not flip it -> pass 2 is elided.
        let no_flip = vec![("TightFont".to_string(), 1.5, 10.0, 4.2, false)];
        assert!(!needs_calibration_repass(true, false, &no_flip, &cal));
        assert!(!needs_calibration_repass(true, false, &[], &cal));

        // Early split that would un-split after the median settles higher -> pass 2 must run.
        let early_split_unflips = vec![("TightFont".to_string(), 1.8, 10.0, 4.2, true)];
        assert!(needs_calibration_repass(
            true,
            false,
            &early_split_unflips,
            &cal
        ));
    }
}
