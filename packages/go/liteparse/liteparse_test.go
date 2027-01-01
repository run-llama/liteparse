package liteparse

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// fakeCLI is a stand-in for the lit binary: it logs its argv to $FAKE_LOG
// and answers parse/is-complex/screenshot with canned output, so the tests
// below need neither a real lit nor a PDF.
const fakeCLI = `package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

func main() {
	if log := os.Getenv("FAKE_LOG"); log != "" {
		f, _ := os.OpenFile(log, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
		fmt.Fprintln(f, strings.Join(os.Args[1:], " "))
		f.Close()
	}
	if os.Getenv("FAKE_FAIL") == "1" {
		fmt.Fprintln(os.Stderr, "boom")
		os.Exit(1)
	}
	args := os.Args[1:]
	opt := func(name string) string {
		for i, a := range args {
			if a == name && i+1 < len(args) {
				return args[i+1]
			}
		}
		return ""
	}
	switch args[0] {
	case "parse":
		if opt("--format") == "markdown" {
			fmt.Println("# Title")
			return
		}
		start := 1
		if tp := opt("--target-pages"); tp != "" {
			n, _ := strconv.Atoi(strings.Split(tp, "-")[0])
			start = n
		}
		total := 3
		if start > total {
			fmt.Printf("{\"total_pages\":%d,\"pages\":[]}", total)
			return
		}
		bounds := ""
		if strings.Contains(strings.Join(args, " "), "--extract-content-bounds") {
			bounds = ",\"content_bounds\":{\"x\":1,\"y\":2,\"width\":3,\"height\":4}"
		}
		fmt.Printf("{\"total_pages\":%d,\"pages\":[{\"page\":%d,\"page_label\":\"iv\",\"width\":612,\"height\":792%s,\"text\":\"hello world\",\"text_items\":[{\"text\":\"hello\",\"x\":1,\"y\":2,\"width\":30,\"height\":10,\"font_size\":12}]}]}", total, start, bounds)
	case "is-complex":
		fmt.Print("[{\"page_number\":1,\"text_length\":11,\"text_coverage\":0.5,\"has_substantial_images\":false,\"image_block_count\":0,\"image_coverage\":0,\"largest_image_coverage\":0,\"full_page_image\":false,\"is_garbled\":false,\"page_area\":100,\"needs_ocr\":false,\"reasons\":[]}]")
	case "screenshot":
		dir := opt("--output-dir")
		// 1x1 transparent PNG.
		png := []byte{0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82}
		if err := os.WriteFile(filepath.Join(dir, "page_1.png"), png, 0o644); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		if err := os.WriteFile(filepath.Join(dir, "page_2.png"), png, 0o644); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	default:
		fmt.Fprintln(os.Stderr, "unknown command")
		os.Exit(2)
	}
}
`

func buildFakeCLI(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "main.go"), []byte(fakeCLI), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "go.mod"), []byte("module fakelit\n\ngo 1.24\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	bin := filepath.Join(dir, "fakelit")
	cmd := exec.Command("go", "build", "-o", bin, ".")
	cmd.Dir = dir
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Skipf("go toolchain unavailable for fake CLI: %v (%s)", err, out)
	}
	return bin
}

func TestParseWithFakeCLI(t *testing.T) {
	bin := buildFakeCLI(t)
	log := filepath.Join(t.TempDir(), "args.log")
	t.Setenv("FAKE_LOG", log)

	c := New(WithCLIPath(bin), WithOCREnabled(false), WithExtractContentBounds(true),
		WithOCRServerHeaders(map[string]string{"B": "2", "A": "1"}))
	res, err := c.ParseFile("doc.pdf")
	if err != nil {
		t.Fatal(err)
	}
	if res.TotalPages != 3 || len(res.Pages) != 1 || res.Pages[0].PageNum != 1 {
		t.Fatalf("unexpected result: %+v", res)
	}
	if res.Pages[0].PageLabel == nil || *res.Pages[0].PageLabel != "iv" {
		t.Fatalf("page_label: %v", res.Pages[0].PageLabel)
	}
	if res.Pages[0].ContentBounds == nil || res.Pages[0].ContentBounds.Width != 3 {
		t.Fatalf("content_bounds: %+v", res.Pages[0].ContentBounds)
	}
	if !strings.Contains(res.Text, "hello world") {
		t.Fatalf("text: %q", res.Text)
	}
	got, _ := os.ReadFile(log)
	for _, want := range []string{"--format json", "--no-ocr", "--extract-content-bounds", "--ocr-server-header A: 1", "--ocr-server-header B: 2"} {
		if !strings.Contains(string(got), want) {
			t.Errorf("argv missing %q, got: %s", want, got)
		}
	}
	// Header order must be deterministic (sorted), not map order.
	if strings.Index(string(got), "A: 1") > strings.Index(string(got), "B: 2") {
		t.Errorf("headers not sorted: %s", got)
	}
}

func TestParseMarkdownAndBytes(t *testing.T) {
	c := New(WithCLIPath(buildFakeCLI(t)))
	md, err := c.ParseMarkdown([]byte("%PDF-fake"))
	if err != nil {
		t.Fatal(err)
	}
	if md != "# Title" {
		t.Fatalf("markdown: %q", md)
	}
}

func TestContextCancel(t *testing.T) {
	c := New(WithCLIPath(buildFakeCLI(t)))
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := c.ParseFileContext(ctx, "doc.pdf"); err == nil {
		t.Fatal("expected error from cancelled context")
	}
}

func TestCLIErrorSurfacesStderr(t *testing.T) {
	t.Setenv("FAKE_FAIL", "1")
	c := New(WithCLIPath(buildFakeCLI(t)))
	_, err := c.ParseFile("doc.pdf")
	if err == nil || !strings.Contains(err.Error(), "boom") {
		t.Fatalf("err: %v", err)
	}
}

func TestIsComplexAndScreenshot(t *testing.T) {
	c := New(WithCLIPath(buildFakeCLI(t)))

	stats, err := c.IsComplex("doc.pdf")
	if err != nil {
		t.Fatal(err)
	}
	if len(stats) != 1 || stats[0].PageNumber != 1 || stats[0].TextLength != 11 {
		t.Fatalf("stats: %+v", stats)
	}

	shots, err := c.Screenshot("doc.pdf", nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(shots) != 2 || shots[0].PageNum != 1 || shots[1].PageNum != 2 {
		t.Fatalf("shots: %+v", shots)
	}
	if shots[0].Width != 1 || shots[0].Height != 1 || len(shots[0].ImageBytes) == 0 {
		t.Fatalf("shot 0: %dx%d %d bytes", shots[0].Width, shots[0].Height, len(shots[0].ImageBytes))
	}
}

func TestParseBatches(t *testing.T) {
	log := filepath.Join(t.TempDir(), "args.log")
	t.Setenv("FAKE_LOG", log)
	c := New(WithCLIPath(buildFakeCLI(t)))

	batches, err := c.ParseBatches("doc.pdf", 2)
	if err != nil {
		t.Fatal(err)
	}
	if len(batches) != 2 {
		t.Fatalf("batches: %d (%+v)", len(batches), batches)
	}
	if batches[0].TotalPages != 3 || batches[1].StartPage != 3 {
		t.Fatalf("batches: %+v", batches)
	}
	got, _ := os.ReadFile(log)
	if strings.Contains(string(got), "target-pages 1-25") {
		t.Fatalf("unexpected batching: %s", got)
	}
}

func TestSearchItems(t *testing.T) {
	fs := 12.0
	items := []TextItem{
		{Text: "Hello", X: 0, Y: 0, Width: 50, Height: 12, FontSize: &fs},
		{Text: "WORLD", X: 55, Y: 0, Width: 50, Height: 12, FontSize: &fs},
		{Text: "next line", X: 0, Y: 20, Width: 90, Height: 12, FontSize: &fs},
	}
	got := SearchItems(items, "hello world", false)
	if len(got) != 1 {
		t.Fatalf("matches: %+v", got)
	}
	if got[0].Width != 105 || got[0].Text != "hello world" {
		t.Fatalf("match: %+v", got[0])
	}
	if got := SearchItems(items, "HELLO WORLD", true); len(got) != 0 {
		t.Fatalf("case-sensitive matches: %+v", got)
	}
	if got := SearchItems(items, "", false); got != nil {
		t.Fatalf("empty phrase: %+v", got)
	}
}

// TestIntegration exercises a real lit binary against the sample PDF. It is
// opt-in because it needs lit installed:
//
//	LITEPARSE_INTEGRATION=1 LITEPARSE_CLI_PATH=/path/to/lit go test ./...
func TestIntegration(t *testing.T) {
	if os.Getenv("LITEPARSE_INTEGRATION") == "" {
		t.Skip("set LITEPARSE_INTEGRATION=1 to run against a real lit binary")
	}
	p := "../../../integration_tests_data/sample.pdf"
	if _, err := os.Stat(p); err != nil {
		t.Skip("sample.pdf not found")
	}
	res, err := ParseFile(p)
	if err != nil {
		t.Fatal(err)
	}
	if res.TotalPages != 1 || len(res.Pages) == 0 || res.Pages[0].Text == "" {
		t.Fatalf("unexpected result: total=%d pages=%d", res.TotalPages, len(res.Pages))
	}
	stats, err := IsComplex(p)
	if err != nil {
		t.Fatal(err)
	}
	if len(stats) == 0 {
		t.Fatal("no complexity stats")
	}
	shots, err := Screenshot(p, nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(shots) == 0 || len(shots[0].ImageBytes) == 0 {
		t.Fatal("no screenshot")
	}
}
