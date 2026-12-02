//! Synthetic borderless table whose wide inter-column gutters XY-cut into leaves.
use liteparse::types::PdfInput;
use liteparse::{LiteParse, LiteParseConfig};

/// A one-page borderless 11-column table. The geometry mirrors ERP purchase-order
/// tables: no rules, small type, regular rows, and several wide column gutters.
fn borderless_table_pdf() -> Vec<u8> {
    let xs = [
        42.5, 62.5, 79.4, 124.7, 273.5, 320.9, 348.0, 394.9, 422.4, 464.3, 515.3,
    ];
    let headers = [
        "Lin.",
        "Num.",
        "Item Code",
        "Descripcion de articulo",
        "Cantidad",
        "Ud.",
        "Preci",
        "Ud.",
        "Descuent",
        "Total de linea",
        "Fch.pl.rec",
    ];
    let mut content = String::new();
    let mut text = |x: f32, y: f32, s: &str| {
        content.push_str(&format!("BT /F1 8.15 Tf {x:.2} {y:.2} Td ({s}) Tj ET\n"));
    };
    let pdf_y = |extract_y: f32| 841.89 - extract_y - 8.15;
    for (x, header) in xs.iter().zip(headers) {
        text(*x, pdf_y(279.94), header);
    }
    for row in 0..20 {
        let y = pdf_y(312.82 + row as f32 * 15.31);
        let values = [
            format!("{}", 17 + row),
            format!("{}", row % 10),
            format!("{:07}", 559_033 + row),
            format!("ABC {}x4,{} Z{}AA", 100 + row, row % 10, 100 + row),
            format!("{},{:04}", 20_000 + row * 137, 1000 + row * 37 % 9000),
            "kg".to_string(),
            format!("{},0467 EUR", row + 1),
            "kg".to_string(),
            format!("{},4924", row + 2),
            format!("{},{:02}", 10_000 + row * 997, row % 100),
            format!("{}.{}.{}", 20 + row, 30 + row, 50 + row),
        ];
        for (x, value) in xs.iter().zip(&values) {
            text(*x, y, value);
        }
    }

    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut data = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(data.len());
        data.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = data.len();
    data.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        data.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    data.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    data
}

#[tokio::test]
async fn borderless_table_columns_merge_back_into_rows() {
    let parser = LiteParse::new(LiteParseConfig {
        ocr_enabled: false,
        quiet: true,
        extract_blocks: true,
        ..LiteParseConfig::default()
    });
    let result = parser
        .parse_input(PdfInput::Bytes(borderless_table_pdf()))
        .await
        .unwrap();
    let blocks = result.pages[0].blocks.as_ref().unwrap();
    let table = blocks
        .iter()
        .find(|block| block.kind == "table")
        .expect("borderless table should produce one table block");
    let rows = table.rows.as_ref().unwrap();
    assert_eq!(rows.len(), 20);
    assert!(
        rows.iter().any(|row| {
            row.len() == 11
                && row
                    .iter()
                    .any(|cell| cell.text.contains("ABC 100x4,0 Z100AA"))
                && row.iter().any(|cell| cell.text == "0559033")
        }),
        "first table row should stay row-major: {rows:#?}"
    );
}
