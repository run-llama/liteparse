//! TeX math with a glyph resolver configured: the resolver repairs untrusted glyphs of other
//! fonts, while TeX math fonts keep the codes the math reader decodes (`\neq`, `\sum`).
use std::sync::Arc;

use liteparse::config::OutputFormat;
use liteparse::types::PdfInput;
use liteparse::{GlyphResolver, LiteParse, LiteParseConfig};

/// Answers every glyph it is asked about, as a broad glyph database would.
struct AnswersEverything;

impl GlyphResolver for AnswersEverything {
    fn resolve(&self, _segments: &[(i32, f32, f32)]) -> Option<String> {
        Some("x".into())
    }
}

async fn markdown(resolver: Option<Arc<dyn GlyphResolver>>) -> String {
    let path = format!(
        "{}/tests/fixtures/tex_math_operators.pdf",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut parser = LiteParse::new(LiteParseConfig {
        quiet: true,
        output_format: OutputFormat::Markdown,
        ..LiteParseConfig::default()
    });
    if let Some(resolver) = resolver {
        parser = parser.with_glyph_resolver(resolver);
    }
    let pdf = std::fs::read(path).expect("fixture");
    let result = parser
        .parse_input(PdfInput::Bytes(pdf))
        .await
        .expect("parse");
    result.pages[0].markdown.clone()
}

#[tokio::test]
async fn tex_math_reads_the_same_with_a_glyph_resolver() {
    let plain = markdown(None).await;
    assert!(plain.contains(r"\neq"), "{plain}");
    assert!(plain.contains(r"\sum"), "{plain}");
    let resolved = markdown(Some(Arc::new(AnswersEverything))).await;
    assert_eq!(resolved, plain);
}
