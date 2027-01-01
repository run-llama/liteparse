// Package liteparse provides Go support for LiteParse by wrapping the lit
// CLI and decoding its JSON output into typed values.
//
// The lit binary must be installed and on PATH (or pointed to with
// WithCLIPath or the LITEPARSE_CLI_PATH environment variable). This package
// never builds anything itself: each call is one `lit` subprocess, so a
// Client is safe for concurrent use and parses run in parallel.
package liteparse

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

// Config holds LiteParse options. Every field maps to a `lit parse` flag;
// zero values leave the CLI default in effect. The pointer bools distinguish
// "unset" from an explicit false where the CLI default is true.
type Config struct {
	cliPath string

	OCREnabled            *bool
	OCRLanguage           string
	OCRServerURL          string
	OCRServerHeaders      map[string]string
	OCRBackend            string // "", "tesseract", or "ocria-nano"
	OCRTiling             bool
	TessdataPath          string
	MaxPages              int
	TargetPages           string
	ContinueOnPageError   bool
	DPI                   float64
	PreserveVerySmallText *bool
	Password              string
	Quiet                 bool
	NumWorkers            int
	ImageMode             string // "", "off", "placeholder", or "embed"
	ExtractImages         bool
	ImageOutputDir        string
	ExtractLinks          *bool
	KeepHeadersFooters    bool
	TableModel            string
	KeepClippedText       bool
	ExtractAnnotations    bool
	ExtractFormFields     bool
	ExtractStructureTree  bool
	ExtractBlocks         bool
	ExtractXFA            bool
	ExtractContentBounds  bool
	IncludeComplexity     bool
	ExtractTextMetadata   bool
	ExtractVectorGraphics bool
}

// Option configures a Client.
type Option func(*Config)

// WithCLIPath sets the path to the lit binary, overriding the
// LITEPARSE_CLI_PATH environment variable and PATH lookup.
func WithCLIPath(path string) Option { return func(c *Config) { c.cliPath = path } }

func WithOCREnabled(v bool) Option {
	return func(c *Config) { c.OCREnabled = &v }
}
func WithOCRLanguage(lang string) Option { return func(c *Config) { c.OCRLanguage = lang } }
func WithOCRServerURL(url string) Option { return func(c *Config) { c.OCRServerURL = url } }
func WithOCRServerHeaders(h map[string]string) Option {
	return func(c *Config) { c.OCRServerHeaders = h }
}
func WithOCRBackend(backend string) Option { return func(c *Config) { c.OCRBackend = backend } }
func WithOCRTiling(v bool) Option          { return func(c *Config) { c.OCRTiling = v } }
func WithTessdataPath(p string) Option     { return func(c *Config) { c.TessdataPath = p } }
func WithMaxPages(n int) Option            { return func(c *Config) { c.MaxPages = n } }
func WithTargetPages(s string) Option      { return func(c *Config) { c.TargetPages = s } }
func WithPassword(pw string) Option        { return func(c *Config) { c.Password = pw } }
func WithQuiet(q bool) Option              { return func(c *Config) { c.Quiet = q } }
func WithDPI(d float64) Option             { return func(c *Config) { c.DPI = d } }
func WithNumWorkers(n int) Option          { return func(c *Config) { c.NumWorkers = n } }
func WithImageMode(m string) Option        { return func(c *Config) { c.ImageMode = m } }
func WithExtractImages(v bool) Option      { return func(c *Config) { c.ExtractImages = v } }
func WithImageOutputDir(d string) Option {
	return func(c *Config) { c.ImageOutputDir = d }
}
func WithExtractLinks(v bool) Option { return func(c *Config) { c.ExtractLinks = &v } }
func WithKeepHeadersFooters(v bool) Option {
	return func(c *Config) { c.KeepHeadersFooters = v }
}
func WithContinueOnPageError(v bool) Option {
	return func(c *Config) { c.ContinueOnPageError = v }
}
func WithExtractAnnotations(v bool) Option {
	return func(c *Config) { c.ExtractAnnotations = v }
}
func WithExtractFormFields(v bool) Option {
	return func(c *Config) { c.ExtractFormFields = v }
}
func WithExtractStructureTree(v bool) Option {
	return func(c *Config) { c.ExtractStructureTree = v }
}
func WithExtractBlocks(v bool) Option { return func(c *Config) { c.ExtractBlocks = v } }
func WithExtractXFA(v bool) Option    { return func(c *Config) { c.ExtractXFA = v } }
func WithExtractContentBounds(v bool) Option {
	return func(c *Config) { c.ExtractContentBounds = v }
}
func WithIncludeComplexity(v bool) Option {
	return func(c *Config) { c.IncludeComplexity = v }
}
func WithExtractTextMetadata(v bool) Option {
	return func(c *Config) { c.ExtractTextMetadata = v }
}
func WithExtractVectorGraphics(v bool) Option {
	return func(c *Config) { c.ExtractVectorGraphics = v }
}
func WithTableModel(p string) Option { return func(c *Config) { c.TableModel = p } }
func WithKeepClippedText(v bool) Option {
	return func(c *Config) { c.KeepClippedText = v }
}
func WithPreserveVerySmallText(v bool) Option {
	return func(c *Config) { c.PreserveVerySmallText = &v }
}

// Client wraps the lit CLI. It is safe for concurrent use: every call runs
// its own subprocess.
type Client struct {
	cfg Config
}

// New returns a Client. The lit binary is resolved at call time:
// WithCLIPath, then LITEPARSE_CLI_PATH, then "lit" on PATH.
func New(opts ...Option) *Client {
	c := &Client{cfg: Config{MaxPages: 1000, OCRLanguage: "eng"}}
	for _, o := range opts {
		o(&c.cfg)
	}
	if c.cfg.cliPath == "" {
		if v := os.Getenv("LITEPARSE_CLI_PATH"); v != "" {
			c.cfg.cliPath = v
		} else {
			c.cfg.cliPath = "lit"
		}
	}
	return c
}

func (c *Client) cli() string { return c.cfg.cliPath }

// Parse parses a file path (string) or raw document bytes ([]byte).
func (c *Client) Parse(input any) (ParseResult, error) {
	return c.ParseContext(context.Background(), input)
}

// ParseContext is Parse with a context; cancelling it kills the subprocess.
func (c *Client) ParseContext(ctx context.Context, input any) (ParseResult, error) {
	path, cleanup, err := toPath(input)
	if err != nil {
		return ParseResult{}, err
	}
	defer cleanup()
	return c.runParse(ctx, path)
}

// ParseFile parses the document at path.
func (c *Client) ParseFile(path string) (ParseResult, error) {
	return c.ParseFileContext(context.Background(), path)
}

// ParseFileContext is ParseFile with a context.
func (c *Client) ParseFileContext(ctx context.Context, path string) (ParseResult, error) {
	return c.runParse(ctx, path)
}

// ParseBytes parses raw document bytes.
func (c *Client) ParseBytes(data []byte) (ParseResult, error) {
	return c.ParseContext(context.Background(), data)
}

// ParseBytesContext is ParseBytes with a context.
func (c *Client) ParseBytesContext(ctx context.Context, data []byte) (ParseResult, error) {
	return c.ParseContext(ctx, data)
}

// ParseMarkdown parses input and returns the document rendered as Markdown
// (`lit parse --format markdown`).
func (c *Client) ParseMarkdown(input any) (string, error) {
	return c.ParseMarkdownContext(context.Background(), input)
}

// ParseMarkdownContext is ParseMarkdown with a context.
func (c *Client) ParseMarkdownContext(ctx context.Context, input any) (string, error) {
	path, cleanup, err := toPath(input)
	if err != nil {
		return "", err
	}
	defer cleanup()
	out, err := c.run(ctx, c.parseArgs(path, "markdown"))
	if err != nil {
		return "", err
	}
	return strings.TrimSuffix(string(out), "\n"), nil
}

func (c *Client) parseArgs(file, format string) []string {
	args := []string{"parse", file, "--format", format}
	cfg := &c.cfg
	if cfg.Quiet {
		args = append(args, "--quiet")
	}
	if cfg.MaxPages > 0 {
		args = append(args, "--max-pages", strconv.Itoa(cfg.MaxPages))
	}
	if cfg.TargetPages != "" {
		args = append(args, "--target-pages", cfg.TargetPages)
	}
	if cfg.Password != "" {
		args = append(args, "--password", cfg.Password)
	}
	if cfg.OCRLanguage != "" {
		args = append(args, "--ocr-language", cfg.OCRLanguage)
	}
	if ptrBool(cfg.OCREnabled, true) == false {
		args = append(args, "--no-ocr")
	}
	if cfg.OCRServerURL != "" {
		args = append(args, "--ocr-server-url", cfg.OCRServerURL)
	}
	if len(cfg.OCRServerHeaders) > 0 {
		keys := make([]string, 0, len(cfg.OCRServerHeaders))
		for k := range cfg.OCRServerHeaders {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			args = append(args, "--ocr-server-header", k+": "+cfg.OCRServerHeaders[k])
		}
	}
	if cfg.OCRBackend != "" {
		args = append(args, "--ocr-backend", cfg.OCRBackend)
	}
	if cfg.OCRTiling {
		args = append(args, "--with-tiling")
	}
	if cfg.TessdataPath != "" {
		args = append(args, "--tessdata-path", cfg.TessdataPath)
	}
	if cfg.DPI > 0 {
		args = append(args, "--dpi", strconv.FormatFloat(cfg.DPI, 'g', -1, 64))
	}
	if ptrBool(cfg.PreserveVerySmallText, false) {
		args = append(args, "--preserve-small-text")
	}
	if cfg.NumWorkers > 0 {
		args = append(args, "--num-workers", strconv.Itoa(cfg.NumWorkers))
	}
	if cfg.ImageMode != "" {
		args = append(args, "--image-mode", cfg.ImageMode)
	}
	if cfg.ExtractImages {
		args = append(args, "--extract-images")
	}
	if cfg.ImageOutputDir != "" {
		args = append(args, "--image-output-dir", cfg.ImageOutputDir)
	}
	if ptrBool(cfg.ExtractLinks, true) == false {
		args = append(args, "--no-links")
	}
	if cfg.KeepHeadersFooters {
		args = append(args, "--keep-headers-footers")
	}
	if cfg.TableModel != "" {
		args = append(args, "--table-model", cfg.TableModel)
	}
	if cfg.KeepClippedText {
		args = append(args, "--keep-clipped-text")
	}
	if cfg.ContinueOnPageError {
		args = append(args, "--continue-on-page-error")
	}
	if cfg.ExtractAnnotations {
		args = append(args, "--extract-annotations")
	}
	if cfg.ExtractFormFields {
		args = append(args, "--extract-form-fields")
	}
	if cfg.ExtractStructureTree {
		args = append(args, "--extract-structure-tree")
	}
	if cfg.ExtractBlocks {
		args = append(args, "--extract-blocks")
	}
	if cfg.ExtractXFA {
		args = append(args, "--extract-xfa-packets")
	}
	if cfg.ExtractContentBounds {
		args = append(args, "--extract-content-bounds")
	}
	if cfg.IncludeComplexity {
		args = append(args, "--complexity")
	}
	if cfg.ExtractTextMetadata {
		args = append(args, "--extract-text-metadata")
	}
	if cfg.ExtractVectorGraphics {
		args = append(args, "--extract-vector-graphics")
	}
	return args
}

func (c *Client) runParse(ctx context.Context, file string) (ParseResult, error) {
	out, err := c.run(ctx, c.parseArgs(file, "json"))
	if err != nil {
		return ParseResult{}, err
	}
	idx := bytes.IndexByte(out, '{')
	if idx < 0 {
		return ParseResult{}, fmt.Errorf("liteparse: no JSON output: %s", strings.TrimSpace(string(out)))
	}
	var res ParseResult
	if err := json.Unmarshal(out[idx:], &res); err != nil {
		return ParseResult{}, fmt.Errorf("liteparse: parse json: %w", err)
	}
	var textBuf strings.Builder
	for _, p := range res.Pages {
		textBuf.WriteString(p.Text)
		textBuf.WriteString("\n")
	}
	res.Text = textBuf.String()
	if res.TotalPages == 0 {
		res.TotalPages = len(res.Pages)
	}
	return res, nil
}

// run executes the CLI and returns stdout, or a descriptive error carrying
// the child's stderr.
func (c *Client) run(ctx context.Context, args []string) ([]byte, error) {
	cmd := exec.CommandContext(ctx, c.cli(), args...)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return nil, fmt.Errorf("liteparse: %w: %s", err, strings.TrimSpace(stderr.String()))
	}
	return stdout.Bytes(), nil
}

// IsComplex runs the is-complex command and returns per-page signals.
func (c *Client) IsComplex(input any) ([]PageComplexity, error) {
	return c.IsComplexContext(context.Background(), input)
}

// IsComplexContext is IsComplex with a context.
func (c *Client) IsComplexContext(ctx context.Context, input any) ([]PageComplexity, error) {
	path, cleanup, err := toPath(input)
	if err != nil {
		return nil, err
	}
	defer cleanup()

	args := []string{"is-complex", path}
	if c.cfg.MaxPages > 0 {
		args = append(args, "--max-pages", strconv.Itoa(c.cfg.MaxPages))
	}
	if c.cfg.TargetPages != "" {
		args = append(args, "--target-pages", c.cfg.TargetPages)
	}
	if c.cfg.Password != "" {
		args = append(args, "--password", c.cfg.Password)
	}
	if c.cfg.Quiet {
		args = append(args, "--quiet")
	}
	out, err := c.run(ctx, args)
	if err != nil {
		return nil, err
	}
	idx := bytes.IndexByte(out, '[')
	if idx < 0 {
		return nil, fmt.Errorf("liteparse: no JSON output from is-complex: %s", strings.TrimSpace(string(out)))
	}
	raw := out[idx:]
	if end := bytes.LastIndexByte(raw, ']'); end >= 0 {
		raw = raw[:end+1]
	}
	var res []PageComplexity
	if err := json.Unmarshal(raw, &res); err != nil {
		return nil, fmt.Errorf("liteparse: parse json: %w", err)
	}
	return res, nil
}

// Screenshot renders the given pages (all pages when pageNumbers is empty)
// to PNG and returns their bytes, sorted by page number.
func (c *Client) Screenshot(input any, pageNumbers []int) ([]ScreenshotResult, error) {
	return c.ScreenshotContext(context.Background(), input, pageNumbers)
}

// ScreenshotContext is Screenshot with a context.
func (c *Client) ScreenshotContext(ctx context.Context, input any, pageNumbers []int) ([]ScreenshotResult, error) {
	path, cleanup, err := toPath(input)
	if err != nil {
		return nil, err
	}
	defer cleanup()

	outDir, err := os.MkdirTemp("", "liteparse-shots-*")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(outDir)

	args := []string{"screenshot", path, "--output-dir", outDir}
	if len(pageNumbers) > 0 {
		parts := make([]string, len(pageNumbers))
		for i, n := range pageNumbers {
			parts[i] = strconv.Itoa(n)
		}
		args = append(args, "--target-pages", strings.Join(parts, ","))
	}
	if c.cfg.Password != "" {
		args = append(args, "--password", c.cfg.Password)
	}
	if c.cfg.DPI > 0 {
		args = append(args, "--dpi", strconv.FormatFloat(c.cfg.DPI, 'g', -1, 64))
	}
	if c.cfg.Quiet {
		args = append(args, "--quiet")
	}
	if _, err := c.run(ctx, args); err != nil {
		return nil, err
	}

	entries, err := os.ReadDir(outDir)
	if err != nil {
		return nil, err
	}
	var results []ScreenshotResult
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		name := e.Name()
		if !strings.HasPrefix(name, "page_") || !strings.HasSuffix(name, ".png") {
			continue
		}
		numStr := strings.TrimSuffix(strings.TrimPrefix(name, "page_"), ".png")
		n, err := strconv.Atoi(numStr)
		if err != nil {
			continue
		}
		data, err := os.ReadFile(filepath.Join(outDir, name))
		if err != nil {
			return nil, err
		}
		w, h := 0, 0
		if cfg, err := png.DecodeConfig(bytes.NewReader(data)); err == nil {
			w, h = cfg.Width, cfg.Height
		}
		results = append(results, ScreenshotResult{PageNum: n, Width: w, Height: h, ImageBytes: data})
	}
	sort.Slice(results, func(i, j int) bool { return results[i].PageNum < results[j].PageNum })
	return results, nil
}

// ParseBatches parses a document in page batches of batchSize pages. The
// first batch's result reports the document's total page count, so no
// throwaway full parse is needed.
func (c *Client) ParseBatches(input any, batchSize int) ([]ParseBatch, error) {
	return c.ParseBatchesContext(context.Background(), input, batchSize)
}

// ParseBatchesContext is ParseBatches with a context.
func (c *Client) ParseBatchesContext(ctx context.Context, input any, batchSize int) ([]ParseBatch, error) {
	if batchSize <= 0 {
		batchSize = 25
	}
	var batches []ParseBatch
	for start := 1; ; start += batchSize {
		end := start + batchSize - 1
		cfg := c.cfg
		cfg.TargetPages = strconv.Itoa(start) + "-" + strconv.Itoa(end)
		client := &Client{cfg: cfg}
		res, err := client.ParseContext(ctx, input)
		if err != nil {
			return nil, err
		}
		if res.TotalPages == 0 {
			res.TotalPages = len(res.Pages)
		}
		if len(res.Pages) == 0 {
			break
		}
		batches = append(batches, ParseBatch{
			StartPage:  res.Pages[0].PageNum,
			EndPage:    res.Pages[len(res.Pages)-1].PageNum,
			TotalPages: res.TotalPages,
			Result:     res,
		})
		if res.Pages[len(res.Pages)-1].PageNum >= res.TotalPages {
			break
		}
	}
	return batches, nil
}

// SearchItems searches items within one page for phrase matches spanning
// consecutive items, returning one item per match whose box is the union
// of the matched items' boxes.
func SearchItems(items []TextItem, phrase string, caseSensitive bool) []TextItem {
	if phrase == "" || len(items) == 0 {
		return nil
	}
	normalize := func(s string) string {
		if caseSensitive {
			return s
		}
		return strings.ToLower(s)
	}
	norm := make([]string, len(items))
	for i, it := range items {
		norm[i] = normalize(it.Text)
	}
	// Separator inserted between consecutive items when joining them: ""
	// for items on the same line with a small gap (a split word), else " ".
	seps := make([]string, len(items))
	for i := 1; i < len(items); i++ {
		prev, cur := items[i-1], items[i]
		fontSize := 12.0
		if prev.FontSize != nil {
			fontSize = *prev.FontSize
		} else if cur.FontSize != nil {
			fontSize = *cur.FontSize
		}
		sameLine := abs(cur.Y-prev.Y) < fontSize*0.5
		gap := cur.X - (prev.X + prev.Width)
		if !(sameLine && gap <= fontSize*0.3) {
			seps[i] = " "
		}
	}
	q := normalize(phrase)

	var results []TextItem
	start := 0
	for start < len(items) {
		var combined strings.Builder
		found := false
		for end := start; end < len(items); end++ {
			combined.WriteString(seps[end])
			combined.WriteString(norm[end])
			if !strings.Contains(combined.String(), q) {
				if combined.Len() > len(q)*2 {
					break
				}
				continue
			}
			// Narrow from the left while the match survives.
			s := start
			joined := combined.String()
			for s < end {
				skip := len(norm[s]) + len(seps[s+1])
				if !strings.Contains(joined[skip:], q) {
					break
				}
				joined = joined[skip:]
				s++
			}
			matched := items[s : end+1]
			x, y := matched[0].X, matched[0].Y
			x2, y2 := matched[0].X+matched[0].Width, matched[0].Y+matched[0].Height
			for _, m := range matched[1:] {
				x = min(x, m.X)
				y = min(y, m.Y)
				x2 = max(x2, m.X+m.Width)
				y2 = max(y2, m.Y+m.Height)
			}
			results = append(results, TextItem{
				Text:     phrase,
				X:        x,
				Y:        y,
				Width:    x2 - x,
				Height:   y2 - y,
				FontName: matched[0].FontName,
				FontSize: matched[0].FontSize,
			})
			start = end + 1
			found = true
			break
		}
		if !found {
			start++
		}
	}
	return results
}

// Package-level helpers using a default Client.

func Parse(input any) (ParseResult, error) { return New().Parse(input) }
func ParseFile(path string) (ParseResult, error) {
	return New().ParseFile(path)
}
func ParseBytes(data []byte) (ParseResult, error) { return New().ParseBytes(data) }
func ParseContext(ctx context.Context, input any) (ParseResult, error) {
	return New().ParseContext(ctx, input)
}
func ParseFileContext(ctx context.Context, path string) (ParseResult, error) {
	return New().ParseFileContext(ctx, path)
}
func IsComplex(input any) ([]PageComplexity, error) { return New().IsComplex(input) }
func Screenshot(input any, pageNumbers []int) ([]ScreenshotResult, error) {
	return New().Screenshot(input, pageNumbers)
}

func toPath(input any) (string, func(), error) {
	switch v := input.(type) {
	case string:
		return v, func() {}, nil
	case []byte:
		tmp, err := os.CreateTemp("", "liteparse-*.pdf")
		if err != nil {
			return "", nil, err
		}
		if _, err := tmp.Write(v); err != nil {
			tmp.Close()
			os.Remove(tmp.Name())
			return "", nil, err
		}
		if err := tmp.Close(); err != nil {
			os.Remove(tmp.Name())
			return "", nil, err
		}
		return tmp.Name(), func() { os.Remove(tmp.Name()) }, nil
	default:
		return "", nil, fmt.Errorf("liteparse: unsupported input type %T", input)
	}
}

func ptrBool(p *bool, def bool) bool {
	if p == nil {
		return def
	}
	return *p
}

func abs(f float64) float64 {
	if f < 0 {
		return -f
	}
	return f
}
