# LiteParse Go

Go support for LiteParse. This package is a typed wrapper around the `lit`
CLI: every call runs one `lit` subprocess and decodes its JSON output.
Unlike the Python and Node.js packages it does not ship a native binary, so
it carries no build step of its own — but it does need a `lit` binary at
runtime (see [Requirements](#requirements)).

## Install

```sh
go get github.com/run-llama/liteparse/packages/go/liteparse
```

## Requirements

A `lit` binary, found in this order:

1. `liteparse.WithCLIPath(...)`
2. the `LITEPARSE_CLI_PATH` environment variable
3. `lit` on `PATH` (e.g. `npm i -g @llamaindex/liteparse`,
   `pip install liteparse`, or `cargo install liteparse`)

## Usage

```go
package main

import (
	"context"
	"fmt"
	"log"

	"github.com/run-llama/liteparse/packages/go/liteparse"
)

func main() {
	parser := liteparse.New(
		liteparse.WithOCREnabled(false),
		liteparse.WithQuiet(true),
	)

	res, err := parser.ParseFileContext(context.Background(), "document.pdf")
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(res.Text)

	// Per-page text items with bounding boxes:
	for _, item := range res.Pages[0].TextItems {
		fmt.Printf("%s @ (%.0f, %.0f)\n", item.Text, item.X, item.Y)
	}

	// Phrase search across a page's text items:
	for _, hit := range liteparse.SearchItems(res.Pages[0].TextItems, "hello world", false) {
		fmt.Println("match:", hit.Text)
	}

	// Screenshots and complexity checks:
	shots, _ := parser.Screenshot("document.pdf", []int{1})
	stats, _ := parser.IsComplex("document.pdf")
	_ = shots
	_ = stats
}
```

Raw bytes are accepted anywhere a path is:

```go
res, err := parser.Parse(data) // []byte
```

Options map one-to-one onto `lit parse` flags (`WithExtractBlocks`,
`WithExtractAnnotations`, `WithIncludeComplexity`, ...). A `Client` is safe
for concurrent use — each call is its own subprocess — and the `*Context`
methods take a `context.Context` that kills the subprocess on cancellation.

## Limitations

- Parse output is the CLI's JSON shape, so fields the native bindings expose
  but the CLI does not print (document metadata, creator/producer, screenshot
  rects) are unavailable here. `ParsedPage` has no `Markdown` field for the
  same reason; use `ParseMarkdown` if you need rendered Markdown.
- Each call pays process startup. For tight loops over many small documents
  the native Python/Node workers will be faster.
- The wrapped CLI version and this package should move together: an older
  `lit` will reject newer flags (e.g. `--ocr-backend`) with a clear error on
  stderr, surfaced in the returned error.

## Development

```sh
cd packages/go/liteparse
go vet ./...
go test ./...   # hermetic: drives a fake lit, no Rust build needed
```

To run the tests against a real `lit` and the sample PDF:

```sh
LITEPARSE_INTEGRATION=1 LITEPARSE_CLI_PATH=/path/to/lit go test ./...
```
