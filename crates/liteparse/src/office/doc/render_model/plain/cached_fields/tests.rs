use super::*;
#[test]
fn exact_cached_envelope_and_scalar_ranges() {
    let text = "\u{13} HYPERLINK \"https://example.test\" \u{14}é😀\u{15}";
    let f = CachedHyperlink::from_source(text, 7, 88, 0x84).unwrap();
    assert_eq!(f.source_cp[1], 7 + text.encode_utf16().count());
    assert_eq!(f.result_cp[1] - f.result_cp[0], 3);
    assert!(marker(std::slice::from_ref(&f), 7));
    assert!(suppressed(std::slice::from_ref(&f), 8));
    assert!(!suppressed(std::slice::from_ref(&f), f.result_cp[0]));
    assert!(!special_matches(
        std::slice::from_ref(&f),
        7,
        9,
        Some(false)
    ));
    assert!(!special_matches(
        std::slice::from_ref(&f),
        7,
        8,
        Some(false)
    ));
}
#[test]
fn unresolved_field_semantics_and_crossings_reject() {
    let text = "\u{13} HYPERLINK \"https://example.test\" \u{14}X\u{15}";
    for flags in [0, 0x81, 0x82, 0xa0, 0xc0] {
        assert!(CachedHyperlink::from_source(text, 0, 88, flags).is_err());
    }
    assert!(CachedHyperlink::from_source(text, 0, 31, 0x80).is_err());
    for text in [
        "\u{13} DATE \u{14}X\u{15}",
        "\u{13} HYPERLINK x extra \u{14}X\u{15}",
        "\u{13} HYPERLINK \"x\" \u{14}\u{15}",
        "\u{13} HYPERLINK \"x\" \u{14}X\rY\u{15}",
        "\u{13} HYPERLINK \"x\" \u{14}\u{13}X\u{15}\u{15}",
    ] {
        assert!(CachedHyperlink::from_source(text, 0, 88, 0x80).is_err());
    }
    let f = CachedHyperlink::from_source(text, 3, 88, 0x80).unwrap();
    assert!(for_paragraph(std::slice::from_ref(&f), [4, 100]).is_err());
    assert!(for_paragraph(&[f], [0, 8]).is_err());
}

#[test]
fn literal_navigation_switches_preserve_cached_text_and_source_envelope() {
    for instruction in [
        r#"HYPERLINK https://example.test/"#,
        r#"HYPERLINK "https://example.test/" \o "Unicode café 提示" \t "_blank""#,
        r#"HYPERLINK "C:\\folder\\file.doc" \l "bookmark" \n"#,
        r#"HYPERLINK \l "local_bookmark""#,
        r#"HYPERLINK "" \l "local_bookmark""#,
        r#"HYPERLINK "x" \o "A \"quoted\" tooltip" \m"#,
    ] {
        let text = format!("\u{13} {instruction} \u{14}café😀\u{15}");
        let field = CachedHyperlink::from_source(&text, 17, 88, 0x8c).unwrap();
        assert_eq!(field.instruction, format!(" {instruction} "));
        assert_eq!(field.result_cp[1] - field.result_cp[0], 6);
        assert_eq!(field.source_cp[1], 17 + text.encode_utf16().count());
        for cp in field.result_cp[0]..field.result_cp[1] {
            assert!(!suppressed(std::slice::from_ref(&field), cp));
        }
    }
}

#[test]
fn malformed_or_unqualified_navigation_syntax_stays_rejected() {
    for instruction in [
        r#"HYPERLINK "x"\o "tip""#,
        r#"HYPERLINK "x" \o "tip"\n"#,
        r#"HYPERLINK "x" \o"tip""#,
        r#"HYPERLINK "x" \o "bad\q""#,
        r#"HYPERLINK "x" \o "unterminated"#,
        r#"HYPERLINK "x" \t "_new""#,
        r#"HYPERLINK "x" \h"#,
        r#"HYPERLINK "x" \o "a" \o "b""#,
        r#"HYPERLINK "x" \n extra"#,
        r#"HYPERLINK "" \o "only tooltip""#,
        r#"HYPERLINK \l """#,
        "HYPERLINK \"x\" \u{1}",
    ] {
        let text = format!("\u{13}{instruction}\u{14}result\u{15}");
        assert!(
            CachedHyperlink::from_source(&text, 0, 88, 0x80).is_err(),
            "{instruction}"
        );
    }
}

#[test]
fn owned_navigation_marker_is_instruction_only_and_keeps_display_cp() {
    let instruction = " HYPERLINK \"https://example.test\" \u{1}";
    let start = 13;
    let marker_cp = start + instruction.encode_utf16().count();
    let proof = data::DataEvidence {
        source_cp: marker_cp,
        form_text: false,
        shape_picture: false,
        generated: None,
        data_offset: 7,
        raw_record: vec![0; 68],
        diagnostic: "malformed_hyperlink_navigation_data_ignored",
    };
    let text = format!("\u{13}{instruction}\u{14}result😀\u{15}");
    assert!(CachedHyperlink::from_source(&text, start, 88, 0x84).is_err());
    let field =
        CachedHyperlink::from_owned_source(&text, start, 88, 0x84, Some(proof.clone())).unwrap();
    assert!(marker(std::slice::from_ref(&field), marker_cp));
    let fields = std::slice::from_ref(&field);
    assert!(field_visibility_matches(
        fields,
        marker_cp,
        marker_cp + 1,
        Some(true)
    ));
    assert!(!field_visibility_matches(
        fields,
        marker_cp,
        marker_cp + 1,
        None
    ));
    assert!(!field_visibility_matches(
        fields,
        field.result_cp[0],
        field.result_cp[1],
        Some(true)
    ));
    assert!(!field_visibility_matches(
        fields,
        marker_cp - 1,
        marker_cp + 1,
        Some(true)
    ));

    assert!(suppressed(std::slice::from_ref(&field), marker_cp));
    assert_eq!(field.result_cp[0], marker_cp + 2);
    assert_eq!(
        next_boundary(std::slice::from_ref(&field), marker_cp - 1, usize::MAX),
        marker_cp
    );
    assert_eq!(
        next_boundary(std::slice::from_ref(&field), marker_cp, usize::MAX),
        marker_cp + 1
    );
    let mut wrong = proof.clone();
    wrong.source_cp += 1;
    assert!(CachedHyperlink::from_owned_source(&text, start, 88, 0x84, Some(wrong)).is_err());
    for text in [
        text.replace("\u{1}", "\u{1} extra"),
        text.replace("result", "\u{1}result"),
    ] {
        assert!(
            CachedHyperlink::from_owned_source(&text, start, 88, 0x84, Some(proof.clone()))
                .is_err()
        );
    }
}

#[test]
fn saved_page_fields_keep_global_source_anchors_without_evaluating_page_number() {
    for (kind, name) in [(33, "PAGE"), (26, "NUMPAGES")] {
        let text = format!("\u{13} {name} \\* Arabic \\* MERGEFORMAT \u{14}99\u{15}");
        let field = CachedHyperlink::from_source(&text, 700, kind, 0x8c).unwrap();
        assert_eq!(field.source_cp(), [700, 700 + text.encode_utf16().count()]);
        assert_eq!(field.result_cp()[1] - field.result_cp()[0], 2);
        assert_eq!(field.fidelity, Some("saved_field_result_not_recalculated"));
        for code in [
            "DATE",
            "PAGE \\h",
            "PAGE \\* Arabic \\* Arabic",
            "PAGE \\* UNKNOWN",
        ] {
            let invalid = format!("\u{13}{code}\u{14}99\u{15}");
            assert!(CachedHyperlink::from_source(&invalid, 700, kind, 0x84).is_err());
        }
    }
}

#[test]
fn cached_field_global_cp_overflow_is_an_error() {
    assert!(
        CachedHyperlink::from_source("\u{13} PAGE \u{14}1\u{15}", usize::MAX, 33, 0x80).is_err()
    );
}

#[test]
fn shape_cache_retains_both_controls_and_requires_owned_drawing() {
    let text = "\u{13} SHAPE \\* MERGEFORMAT \u{14}\u{8}\u{1}\u{15}";
    let start = 50;
    let end = start + text.encode_utf16().count();
    let proof = data::DataEvidence {
        source_cp: end - 2,
        form_text: false,
        shape_picture: true,
        generated: None,
        data_offset: 12,
        raw_record: vec![0; 68],
        diagnostic: "shape_result_picture_source_retained_unpainted",
    };
    let field =
        CachedHyperlink::from_owned_source(text, start, 95, 0x9c, Some(proof.clone())).unwrap();
    assert!(!suppressed(std::slice::from_ref(&field), end - 3));
    assert!(suppressed(std::slice::from_ref(&field), end - 2));
    assert_eq!(field.result_cp(), [end - 3, end - 1]);
    assert_eq!(field.unpainted_shape_picture_cp(), Some(end - 2));
    assert!(validate_shape_anchors(std::slice::from_ref(&field), &Default::default()).is_err());
    assert!(
        validate_shape_anchors(
            std::slice::from_ref(&field),
            &[end - 3].into_iter().collect()
        )
        .is_ok()
    );
    assert!(CachedHyperlink::from_source(text, start, 95, 0x9c).is_err());
    for bad in [
        text.replace("SHAPE", "QUOTE"),
        text.replace("\u{8}", "x"),
        text.replace("\u{1}", ""),
        text.replace("MERGEFORMAT", "MACROBUTTON"),
    ] {
        assert!(
            CachedHyperlink::from_owned_source(&bad, start, 95, 0x9c, Some(proof.clone())).is_err()
        );
    }
    let serialized = serde_json::to_value(&field).unwrap();
    assert!(serialized.get("navigation_data").is_none());
    assert_eq!(
        serialized["shape_picture_data"]["raw_record"],
        serde_json::json!(vec![0; 68])
    );
}

#[test]
fn inactive_header_field_selection_rejects_straddling_slot_boundaries() {
    let ranges = [[100, 120], [150, 170]];
    assert!(inactive_contains(&ranges, [100, 120]).unwrap());
    assert!(inactive_contains(&ranges, [105, 119]).unwrap());
    assert!(!inactive_contains(&ranges, [120, 150]).unwrap());
    assert!(!inactive_contains(&ranges, [20, 99]).unwrap());
    for field in [[99, 101], [119, 121], [110, 160], [90, 180]] {
        assert!(inactive_contains(&ranges, field).is_err());
    }
}

#[test]
fn cached_kerning_keeps_single_scalar_domain_and_rejects_retained_pairs() {
    for (result, suffix, accepted) in [("2", "", true), ("23", "", false), ("2", "X", false)] {
        let field_text = format!("\u{13}PAGE \u{14}{result}\u{15}");
        let text = format!("{field_text}{suffix}\r");
        let mut paragraph = super::super::tests::paragraph(&text);
        let mut properties = paragraph.runs[0].properties.clone();
        properties.kerning_threshold_half_points = 14;
        paragraph.runs = text
            .chars()
            .enumerate()
            .map(|(cp, ch)| super::super::PlainRun {
                source_cp: [cp, cp + 1],
                text: ch.to_string(),
                properties: properties.clone(),
            })
            .collect();
        paragraph.cached_fields =
            vec![CachedHyperlink::from_source(&field_text, 0, 33, 0x80).unwrap()];
        assert_eq!(validate(&paragraph).is_ok(), accepted, "{text:?}");
        assert!(
            paragraph
                .runs
                .iter()
                .all(|r| r.properties.kerning_threshold_half_points == 14)
        );
    }
}

#[test]
fn typed_form_en_spaces_allow_special_flag_without_admitting_other_cached_text() {
    let instruction = " FORMTEXT \u{1}";
    let proof = data::DataEvidence {
        source_cp: instruction.encode_utf16().count(),
        form_text: true,
        shape_picture: false,
        generated: None,
        data_offset: 7,
        raw_record: vec![0; 68],
        diagnostic: "saved_form_text_not_recalculated",
    };
    let raw = format!("\u{13}{instruction}\u{14}\u{2002}\u{2002}\u{15}");
    let mut field =
        CachedHyperlink::from_owned_source(&raw, 0, 70, 0x80, Some(proof.clone())).unwrap();
    let [start, end] = field.result_cp();
    assert!(special_matches(
        std::slice::from_ref(&field),
        start,
        end,
        Some(true)
    ));
    assert!(special_matches(
        std::slice::from_ref(&field),
        start,
        end,
        Some(false)
    ));
    assert!(!special_matches(
        std::slice::from_ref(&field),
        start,
        end,
        None
    ));
    assert!(!placeholder_matches(
        std::slice::from_ref(&field),
        start - 1,
        end
    ));
    assert!(!placeholder_matches(
        std::slice::from_ref(&field),
        start,
        end + 1
    ));
    let direct = [crate::office::doc::formatting::PropertyModifier {
        sprm: 0x0855,
        operand: vec![1],
    }];
    record_placeholder(
        std::slice::from_mut(&mut field),
        [start, end],
        &direct,
        &mut 0,
    )
    .unwrap();
    assert!(field.has_special_placeholder());
    assert_eq!(field.placeholder_evidence[0].direct_modifiers, direct);
    for result in ["A", "\u{2002}A", "\u{2003}"] {
        let raw = format!("\u{13}{instruction}\u{14}{result}\u{15}");
        let other =
            CachedHyperlink::from_owned_source(&raw, 0, 70, 0x80, Some(proof.clone())).unwrap();
        let [a, b] = other.result_cp();
        assert!(!special_matches(&[other], a, b, Some(true)));
    }
    assert!(CachedHyperlink::from_source(&raw, 0, 70, 0x80).is_err());
    let mut invalid = proof;
    invalid.form_text = false;
    assert!(CachedHyperlink::from_owned_source(&raw, 0, 70, 0x80, Some(invalid)).is_err());
}

#[test]
fn form_placeholder_pointer_is_exact_zero_with_full_operand() {
    for operand in [
        vec![],
        vec![0],
        vec![0, 0, 0],
        vec![0, 0, 0, 0, 0],
        vec![1, 0, 0, 0],
    ] {
        assert!(!placeholder_structural_modifier(
            &crate::office::doc::formatting::PropertyModifier {
                sprm: 0x6a03,
                operand
            }
        ));
    }
    assert!(placeholder_structural_modifier(
        &crate::office::doc::formatting::PropertyModifier {
            sprm: 0x6a03,
            operand: vec![0; 4]
        }
    ));
}

#[test]
fn saved_literals_preserve_authored_results_without_refreshing_metadata() {
    for (kind, instruction) in [
        (15, r#"TITLE \* MERGEFORMAT"#),
        (16, "SUBJECT"),
        (85, r#"DOCPROPERTY "Release Date" \* MERGEFORMAT"#),
        (39, r#"FILLIN \* MERGEFORMAT"#),
        (39, r#"FILLIN "Prompt""#),
        (29, r#"FILENAME \p \* MERGEFORMAT"#),
        (31, r#"DATE \@ "yyyy" \* MERGEFORMAT"#),
        (31, r#"DATE \l"#),
    ] {
        let source = format!("\u{13}{instruction}\u{14}Old café😀\u{15}");
        let field = CachedHyperlink::from_source(&source, 23, kind, 0x8c).unwrap();
        assert_eq!(field.result_cp[1] - field.result_cp[0], 10);
        assert_eq!(field.instruction, instruction);
        assert_eq!(field.fidelity, Some("saved_field_result_not_recalculated"));
        for cp in field.result_cp[0]..field.result_cp[1] {
            assert!(!suppressed(std::slice::from_ref(&field), cp));
        }
        for flags in [0xac, 0xcc, 0x8d, 0x8e] {
            assert!(CachedHyperlink::from_source(&source, 23, kind, flags).is_err());
        }
    }
    for instruction in [
        r#"DATE \@ "unterminated"#,
        "TITLE injected",
        r#"FILENAME \x"#,
    ] {
        let source = format!("\u{13}{instruction}\u{14}X\u{15}");
        let kind = if instruction.starts_with("DATE") {
            31
        } else if instruction.starts_with("TITLE") {
            15
        } else {
            29
        };
        assert!(CachedHyperlink::from_source(&source, 0, kind, 0x80).is_err());
    }
}

#[test]
fn cached_include_picture_requires_exact_embedded_owner_and_visible_result() {
    let source = "\u{13}INCLUDEPICTURE \"https://example.invalid/image.png\" \\* MERGEFORMATINET\u{14}\u{1}\u{15}";
    let field = CachedHyperlink::from_source(source, 5, 67, 0x80).unwrap();
    let cp = field.result_cp[0];
    assert_eq!(field.result_cp[1], cp + 1);
    let fields = [field];
    assert!(validate_picture_results(&fields, &std::collections::BTreeSet::from([cp])).is_ok());
    assert!(
        validate_picture_results(&fields, &std::collections::BTreeSet::from([cp + 1])).is_err()
    );
    assert!(validate_picture_results(&fields, &std::collections::BTreeSet::new()).is_err());
    assert!(!suppressed(&fields, cp));
    for flags in [0xa0, 0xac, 0xc0] {
        assert!(CachedHyperlink::from_source(source, 5, 67, flags).is_err());
    }
    for result in ["x", "\u{1}\u{1}", "", "\u{8}"] {
        let text = format!("\u{13}INCLUDEPICTURE \"x\"\u{14}{result}\u{15}");
        assert!(CachedHyperlink::from_source(&text, 0, 67, 0x80).is_err());
    }
}

#[test]
fn saved_document_property_requires_literal_name_without_nested_evaluation() {
    for instruction in ["DOCPROPERTY", r#"DOCPROPERTY """#, "DOCPROPERTY Name extra"] {
        let source = format!("\u{13}{instruction}\u{14}X\u{15}");
        assert!(CachedHyperlink::from_source(&source, 0, 85, 0x80).is_err());
    }
    let source = "\u{13}DOCPROPERTY Name\u{14}Error! Unknown document property name.\u{15}";
    let field = CachedHyperlink::from_source(source, 0, 85, 0x80).unwrap();
    assert_eq!(field.result_cp[1] - field.result_cp[0], 38);
}
