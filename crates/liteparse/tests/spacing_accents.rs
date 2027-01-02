use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig, OutputFormat};
use lopdf::{Document, Stream, dictionary};

fn pdf(content: &str) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let code = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
        "Encoding" => dictionary! {
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => vec![
                1.into(), lopdf::Object::Name(b"dotlessi".to_vec()),
                lopdf::Object::Name(b"caron".to_vec()), lopdf::Object::Name(b"breve".to_vec()),
                lopdf::Object::Name(b"ring".to_vec()), lopdf::Object::Name(b"hungarumlaut".to_vec()),
                lopdf::Object::Name(b"dotaccent".to_vec()), lopdf::Object::Name(b"minute".to_vec()),
                lopdf::Object::Name(b"second".to_vec()),
            ],
        },
    });
    let cmap = doc.add_object(Stream::new(
        dictionary! {},
        br"begincmap
1 begincodespacerange
<00> <FF>
endcodespacerange
8 beginbfchar
<41> <304B>
<42> <3099>
<43> <306F>
<44> <309A>
<45> <309B>
<46> <309C>
<47> <2032>
<48> <2033>
endbfchar
endcmap"
            .to_vec(),
    ));
    let international = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding", "ToUnicode" => cmap,
    });
    let contents = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font, "Code" => code, "Intl" => international } },
        "Contents" => contents,
    });
    doc.set_object(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
        },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut data = Vec::new();
    doc.save_to(&mut data).unwrap();
    data
}

#[tokio::test]
async fn overlapping_accents_compose_with_their_own_line_and_font() {
    let cases = [
        ("u", "250", "ü"),
        ("e", "264", "é"),
        ("o", "140", "ò"),
        ("a", "210", "â"),
        ("n", "230", "ñ"),
        ("c", "270", "ç"),
        ("r", "002", "ř"),
        ("a", "003", "ă"),
        ("a", "004", "å"),
        ("o", "005", "ő"),
        ("a", "257", "ā"),
        ("e", "006", "ė"),
        (r"\001", "250", "ï"),
    ];
    let mut content = r"BT /Code 12 Tf 72 708 Td (Uup) Tj ET".to_string();
    for (k, (base, mark, _)) in cases.iter().enumerate() {
        let y = 700 - 26 * k;
        content += &format!(
            "\nBT /Code 12 Tf 72 {y} Td (L) Tj 7.2 0 Td [(\\{mark})]TJ 0 0 Td ({base}x) Tj ET"
        );
    }
    let page = &parser()
        .parse_input(PdfInput::Bytes(pdf(&content)))
        .await
        .unwrap()
        .pages[0];
    assert!(page.text_items.iter().any(|item| item.text == "Uup"));
    for (_, _, expected) in cases {
        assert!(
            page.text_items
                .iter()
                .any(|i| i.text == format!("L{expected}x")),
            "missing L{expected}x in {:?}",
            page.text
        );
    }
}

#[tokio::test]
async fn literal_punctuation_and_math_stay_separate() {
    let data = pdf(r"
        BT /F1 12 Tf 72 700 Td (Signs: ` \264 ^ ~ \250 \257 M\374ller.) Tj ET
        BT /Code 12 Tf 72 670 Td (let x = `answer`;) Tj ET
        BT /Code 12 Tf 72 640 Td (a) Tj 0 0 Td (\210) Tj ET
        BT /Code 12 Tf 72 610 Td (n) Tj 0 0 Td (\230) Tj ET
        BT /Code 12 Tf 72 580 Td (a) Tj 0 0 Td (\257) Tj ET
        BT /F1 12 Tf 0 1 -1 0 300 600 Tm (Mul) Tj 0 1 -1 0 300 610 Tm (\250) Tj ET
    ");
    let page = &parser()
        .parse_input(PdfInput::Bytes(data))
        .await
        .unwrap()
        .pages[0];
    let text = page
        .text_items
        .iter()
        .map(|it| it.text.as_str())
        .collect::<Vec<_>>();
    for want in [
        "`", "´", "^", "~", "¨", "¯", "Müller", "`answer`", "ˆ", "˜", "Mul",
    ] {
        assert!(
            text.iter().any(|it| it.contains(want)),
            "missing {want:?} in {text:?}"
        );
    }
    for unwanted in ["â", "ñ", "ā", "Mül"] {
        assert!(!text.contains(&unwanted), "{text:?}");
    }
}

fn parser() -> LiteParse {
    LiteParse::new(LiteParseConfig {
        output_format: OutputFormat::Markdown,
        normalize_punctuation: false,
        ocr_enabled: false,
        quiet: true,
        ..LiteParseConfig::default()
    })
}

fn tex_pdf() -> Vec<u8> {
    // Three draw operations, as in pdfTeX: prefix, overlay, and rest of the line.
    pdf(r"
        BT /F1 12 Tf 72 700 Td [(Jens M)]TJ 40 0 Td [(\250)]TJ
        -1.324 0 Td [(uller, and Andreas Geiger.)]TJ ET
        BT /F1 12 Tf 72 674 Td (Fred) Tj 24.34 0 Td (eric Bastien) Tj
        1.34 0 Td (\264) Tj ET
    ")
}

#[tokio::test]
async fn spacing_accents_in_either_draw_order_join_the_word() {
    let result = parser()
        .parse_input(PdfInput::Bytes(tex_pdf()))
        .await
        .unwrap();
    let page = &result.pages[0];
    for want in ["Müller", "Fredéric"] {
        assert!(
            page.text.contains(want),
            "missing {want:?} in {:?}",
            page.text
        );
        assert!(page.markdown.contains(want), "{}", page.markdown);
        assert!(page.text_items.iter().any(|item| item.text.contains(want)));
        assert!(
            page.text_items
                .iter()
                .flat_map(|item| &item.words)
                .any(|word| word.text.trim_end_matches(',') == want)
        );
    }
}

#[tokio::test]
async fn overprint_spaces_do_not_split_words_in_a_batch() {
    let data = pdf(r"
        BT /F1 12 Tf 72 700 Td [(C) 527 (\270) -194 (aglar)]TJ ET
        BT /F1 12 Tf 72 674 Td (Names: \307aglar and M\374ller) Tj ET
    ");
    let parser = parser();
    let direct = parser
        .parse_input(PdfInput::Bytes(data.clone()))
        .await
        .unwrap();
    let mut session = parser
        .open_batch_session(PdfInput::Bytes(data), 1)
        .await
        .unwrap();
    let batch = session.next_batch().await.unwrap().unwrap();
    assert!(session.next_batch().await.unwrap().is_none());
    assert_eq!(direct.pages[0].text, batch.result.pages[0].text);
    assert!(
        direct.pages[0]
            .text_items
            .iter()
            .any(|i| i.text == "Çaglar"),
        "{:?}",
        direct.pages[0].text
    );
}

#[test]
fn learned_table_units_read_the_same_accented_words() {
    let data = tex_pdf();
    let lib = pdfium::Library::init();
    let doc = lib.load_document_from_bytes(&data, None).unwrap();
    let page = doc.page(0).unwrap();
    let input = liteparse::table_model::page_input(&page, false, false).unwrap();
    for want in ["Müller", "Fredéric"] {
        assert!(
            input.units.iter().any(|unit| unit.text.contains(want)),
            "{:?}",
            input.units.iter().map(|u| &u.text).collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn prime_symbols_and_kana_marks_keep_their_unicode() {
    let data = pdf(r"
        BT /Intl 12 Tf 72 700 Td (ABCDEF) Tj ET
        BT /Intl 12 Tf 72 670 Td (23G 17H) Tj ET
    ");
    let result = parser().parse_input(PdfInput::Bytes(data)).await.unwrap();
    let text = result.pages[0]
        .text_items
        .iter()
        .map(|i| i.text.as_str())
        .collect::<Vec<_>>();
    for want in ["か\u{3099}は\u{309A}\u{309B}\u{309C}", "23′", "17″"] {
        assert!(text.iter().any(|t| t.contains(want)), "{text:?}");
    }
}
