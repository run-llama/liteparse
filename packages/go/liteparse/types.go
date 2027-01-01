package liteparse

// TextItem represents an extracted text item, matching the `text_items`
// entries in the CLI's JSON output.
type TextItem struct {
	Text                   string   `json:"text"`
	X                      float64  `json:"x"`
	Y                      float64  `json:"y"`
	Width                  float64  `json:"width"`
	Height                 float64  `json:"height"`
	Rotation               *float64 `json:"rotation,omitempty"`
	FontName               *string  `json:"font_name,omitempty"`
	FontSize               *float64 `json:"font_size,omitempty"`
	FontHeight             *float64 `json:"font_height,omitempty"`
	FontAscent             *float64 `json:"font_ascent,omitempty"`
	FontDescent            *float64 `json:"font_descent,omitempty"`
	FontWeight             *int     `json:"font_weight,omitempty"`
	TextWidth              *float64 `json:"text_width,omitempty"`
	FontIsBuggy            *bool    `json:"font_is_buggy,omitempty"`
	MCID                   *int     `json:"mcid,omitempty"`
	FillColor              *string  `json:"fill_color,omitempty"`
	StrokeColor            *string  `json:"stroke_color,omitempty"`
	CharCodes              []uint32 `json:"char_codes,omitempty"`
	TrailingSpaceGenerated bool     `json:"trailing_space_generated,omitempty"`
	Confidence             *float64 `json:"confidence,omitempty"`
	// Link, Strike, Words, and the other rich text metadata below are only
	// present when the CLI emits them (e.g. --extract-text-metadata, or the
	// native bindings); they decode to zero values otherwise.
	FontFlags          *int      `json:"font_flags,omitempty"`
	HasUnicodeMapError bool      `json:"has_unicode_map_error,omitempty"`
	FollowedBySpace    bool      `json:"followed_by_space,omitempty"`
	Link               *string   `json:"link,omitempty"`
	Strike             bool      `json:"strike,omitempty"`
	Underline          bool      `json:"underline,omitempty"`
	Sup                bool      `json:"sup,omitempty"`
	Sub                bool      `json:"sub,omitempty"`
	Math               bool      `json:"math,omitempty"`
	Words              []WordBox `json:"words,omitempty"`
}

// WordBox represents a word bounding box within a TextItem.
type WordBox struct {
	Text   string  `json:"text"`
	X      float64 `json:"x"`
	Y      float64 `json:"y"`
	Width  float64 `json:"width"`
	Height float64 `json:"height"`
}

// Rect is an axis-aligned rectangle in top-left-origin, 72-DPI viewport
// coordinates (the same space as TextItem).
type Rect struct {
	X      float64 `json:"x"`
	Y      float64 `json:"y"`
	Width  float64 `json:"width"`
	Height float64 `json:"height"`
}

// LayoutCell is one table cell of a LayoutBlock of kind "table".
type LayoutCell struct {
	Text            string `json:"text"`
	BBox            *Rect  `json:"bbox,omitempty"`
	Colspan         *int   `json:"colspan,omitempty"`
	Rowspan         *int   `json:"rowspan,omitempty"`
	TextItemIndices []int  `json:"text_item_indices,omitempty"`
}

// LayoutBlock is a classified block of page content. Kind is one of
// "heading", "paragraph", "list_item", "code", "table", "merged_table",
// "grid_fallback", "rule", "figure"; fields that do not apply to a kind
// are nil. Present only with WithExtractBlocks.
type LayoutBlock struct {
	Kind            string         `json:"kind"`
	Text            *string        `json:"text,omitempty"`
	Level           *int           `json:"level,omitempty"`
	Bold            bool           `json:"bold,omitempty"`
	Italic          bool           `json:"italic,omitempty"`
	Ordered         *bool          `json:"ordered,omitempty"`
	Marker          *string        `json:"marker,omitempty"`
	Lines           []string       `json:"lines,omitempty"`
	Lang            *string        `json:"lang,omitempty"`
	Header          []LayoutCell   `json:"header,omitempty"`
	Rows            [][]LayoutCell `json:"rows,omitempty"`
	HeaderRows      *int           `json:"header_rows,omitempty"`
	ID              *string        `json:"id,omitempty"`
	Format          *string        `json:"format,omitempty"`
	BBox            *Rect          `json:"bbox,omitempty"`
	TextItemIndices []int          `json:"text_item_indices,omitempty"`
}

// DocumentAnnotation is one PDF annotation, present only with
// WithExtractAnnotations.
type DocumentAnnotation struct {
	Subtype        string  `json:"subtype"`
	Contents       *string `json:"contents,omitempty"`
	Created        *string `json:"created,omitempty"`
	Modified       *string `json:"modified,omitempty"`
	Title          *string `json:"title,omitempty"`
	Rect           *Rect   `json:"rect,omitempty"`
	QuadpointRects []Rect  `json:"quadpoint_rects,omitempty"`
	URI            *string `json:"uri,omitempty"`
}

// FormField is one AcroForm widget, present only with WithExtractFormFields.
type FormField struct {
	ID              string   `json:"id"`
	Type            string   `json:"type"`
	Page            int      `json:"page"`
	AnnotationIndex int      `json:"annotation_index"`
	WidgetIndex     int      `json:"widget_index"`
	FieldFlags      int      `json:"field_flags"`
	ObjectNumber    *int     `json:"object_number,omitempty"`
	Name            *string  `json:"name,omitempty"`
	AlternateName   *string  `json:"alternate_name,omitempty"`
	Value           *string  `json:"value,omitempty"`
	ExportValue     *string  `json:"export_value,omitempty"`
	ControlCount    *int     `json:"control_count,omitempty"`
	ControlIndex    *int     `json:"control_index,omitempty"`
	Checked         *bool    `json:"checked,omitempty"`
	Rect            *Rect    `json:"rect,omitempty"`
	Options         []string `json:"options,omitempty"`
	SelectedOptions []string `json:"selected_options,omitempty"`
}

// StructureTreeElement is one node of a tagged-PDF structure tree, present
// only with WithExtractStructureTree.
type StructureTreeElement struct {
	Type             string                 `json:"type"`
	ID               *string                `json:"id,omitempty"`
	ActualText       *string                `json:"actual_text,omitempty"`
	AltText          *string                `json:"alt_text,omitempty"`
	Title            *string                `json:"title,omitempty"`
	Attributes       map[string]any         `json:"attributes,omitempty"`
	MarkedContentIDs []int                  `json:"marked_content_ids,omitempty"`
	Children         []StructureTreeElement `json:"children,omitempty"`
	Annotations      []DocumentAnnotation   `json:"annotations,omitempty"`
}

// StructureTree is a page-scoped tagged-PDF logical structure tree.
type StructureTree struct {
	Roots []StructureTreeElement `json:"roots"`
}

// VectorShape is one PDF path object's paint state and bounding box.
type VectorShape struct {
	BBox        Rect    `json:"bbox"`
	Stroke      bool    `json:"stroke"`
	StrokeColor *string `json:"stroke_color,omitempty"`
	Fill        bool    `json:"fill"`
	FillColor   *string `json:"fill_color,omitempty"`
	HasCurve    bool    `json:"has_curve"`
}

// VectorLine is a merged horizontal or vertical path segment.
type VectorLine struct {
	X1          float64  `json:"x1"`
	Y1          float64  `json:"y1"`
	X2          float64  `json:"x2"`
	Y2          float64  `json:"y2"`
	Stroke      bool     `json:"stroke"`
	StrokeWidth *float64 `json:"stroke_width,omitempty"`
	StrokeColor *string  `json:"stroke_color,omitempty"`
	Fill        bool     `json:"fill"`
	FillColor   *string  `json:"fill_color,omitempty"`
}

// VectorGraphics holds a page's vector path output, present only with
// WithExtractVectorGraphics.
type VectorGraphics struct {
	Shapes []VectorShape `json:"shapes"`
	Lines  []VectorLine  `json:"lines"`
}

// PageComplexity holds per-page complexity signals, as returned by
// IsComplex and embedded per page when WithIncludeComplexity is set.
// Reasons are the CLI's snake_case reason strings (e.g. "scanned").
type PageComplexity struct {
	PageNumber           int               `json:"page_number"`
	TextLength           int               `json:"text_length"`
	TextCoverage         float64           `json:"text_coverage"`
	HasSubstantialImages bool              `json:"has_substantial_images"`
	ImageBlockCount      int               `json:"image_block_count"`
	ImageCoverage        float64           `json:"image_coverage"`
	LargestImageCoverage float64           `json:"largest_image_coverage"`
	FullPageImage        bool              `json:"full_page_image"`
	UncoveredVectorArea  *float64          `json:"uncovered_vector_area,omitempty"`
	IsGarbled            bool              `json:"is_garbled"`
	PageArea             float64           `json:"page_area"`
	NeedsOCR             bool              `json:"needs_ocr"`
	Reasons              []string          `json:"reasons"`
	Layout               *LayoutComplexity `json:"layout,omitempty"`
}

// LayoutComplexity holds layout-difficulty signals for a page.
type LayoutComplexity struct {
	ColumnCount        int      `json:"column_count"`
	RuledTableCount    int      `json:"ruled_table_count"`
	RuledTableCoverage float64  `json:"ruled_table_coverage"`
	TextTableRunCount  int      `json:"text_table_run_count"`
	FigureCount        int      `json:"figure_count"`
	FigureCoverage     float64  `json:"figure_coverage"`
	IsComplex          bool     `json:"is_complex"`
	Reasons            []string `json:"reasons"`
}

// ParsedPage is one parsed page. PageNum is the 1-based document page
// number; PageLabel is the document's /PageLabels label when defined.
type ParsedPage struct {
	PageNum        int                  `json:"page"`
	PageLabel      *string              `json:"page_label,omitempty"`
	Width          float64              `json:"width"`
	Height         float64              `json:"height"`
	Text           string               `json:"text"`
	TextItems      []TextItem           `json:"text_items"`
	ContentBounds  *Rect                `json:"content_bounds,omitempty"`
	Complexity     *PageComplexity      `json:"complexity,omitempty"`
	VectorGraphics *VectorGraphics      `json:"vector_graphics,omitempty"`
	Annotations    []DocumentAnnotation `json:"annotations,omitempty"`
	FormFields     []FormField          `json:"form_fields,omitempty"`
	StructureTree  *StructureTree       `json:"structure_tree,omitempty"`
	Blocks         []LayoutBlock        `json:"blocks,omitempty"`
}

// PageError is a page-level extraction failure, reported only when
// WithContinueOnPageError is set.
type PageError struct {
	PageNumber int    `json:"page"`
	Message    string `json:"message"`
}

// OutlineTarget is one document outline (bookmark) entry. PageIndex is
// zero-based; YPDF is in PDF user space (origin bottom-left).
type OutlineTarget struct {
	Level     int      `json:"level"`
	Title     string   `json:"title"`
	PageIndex int      `json:"page_index"`
	YPDF      *float64 `json:"y_pdf,omitempty"`
}

// ExtractedImage is the metadata of one extracted embedded image.
type ExtractedImage struct {
	ID          string  `json:"id"`
	Name        string  `json:"name"`
	Path        *string `json:"path,omitempty"`
	Page        int     `json:"page"`
	BBox        Rect    `json:"bbox"`
	Width       int     `json:"width"`
	Height      int     `json:"height"`
	Rotation    float64 `json:"rotation"`
	Format      string  `json:"format"`
	DuplicateOf *string `json:"duplicate_of,omitempty"`
}

// XfaPacket is one raw XFA packet, present only with WithExtractXFA.
type XfaPacket struct {
	Index         int     `json:"index"`
	Name          *string `json:"name,omitempty"`
	ContentLength int     `json:"content_length"`
	Content       *string `json:"content,omitempty"`
}

// ParseResult is the structured result of parsing a document. Text is the
// concatenation of every page's Text.
type ParseResult struct {
	TotalPages      int              `json:"total_pages"`
	Pages           []ParsedPage     `json:"pages"`
	Text            string           `json:"-"`
	Outline         []OutlineTarget  `json:"outline,omitempty"`
	PageErrors      []PageError      `json:"page_errors,omitempty"`
	Images          []ExtractedImage `json:"images,omitempty"`
	ImageErrorCount int              `json:"image_error_count,omitempty"`
	FormType        *int             `json:"form_type,omitempty"`
	XFAPackets      []XfaPacket      `json:"xfa_packets,omitempty"`
}

// ScreenshotResult holds one rendered page screenshot.
type ScreenshotResult struct {
	PageNum    int
	Width      int
	Height     int
	ImageBytes []byte
}

// ParseBatch holds the pages parsed in one ParseBatches chunk.
type ParseBatch struct {
	StartPage  int
	EndPage    int
	TotalPages int
	Result     ParseResult
}
