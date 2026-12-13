use super::*;
fn framed(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 68];
    bytes[..4].copy_from_slice(&((68 + payload.len()) as u32).to_le_bytes());
    bytes[4..6].copy_from_slice(&68u16.to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}
#[test]
fn bounded_navigation_record_keeps_invalid_optional_payload_inert() {
    let bytes = framed(&[1, 2, 3]);
    let result = record(&bytes, 0, 23, &mut 4096).unwrap();
    assert_eq!(result.raw_record, bytes);
    assert_eq!(result.source_cp, 23);
    assert_eq!(
        result.diagnostic,
        "malformed_hyperlink_navigation_data_ignored"
    );
    let mut prefixed = vec![7; 5];
    prefixed.extend_from_slice(&framed(&[0; 25]));
    let result = record(&prefixed, 5, 37, &mut 4096).unwrap();
    assert_eq!(result.data_offset, 5);
    assert_eq!(
        result.diagnostic,
        "hyperlink_navigation_data_retained_not_evaluated"
    );
}
#[test]
fn framing_and_budget_fail_before_retaining_unowned_bytes() {
    let good = framed(&[0; 25]);
    for offset in [good.len(), usize::MAX] {
        assert!(record(&good, offset, 1, &mut 4096).is_err());
    }
    for index in [0, 4, 6] {
        let mut bad = good.clone();
        bad[index] ^= 128;
        assert!(record(&bad, 0, 1, &mut 4096).is_err());
    }
    assert!(record(&good[..70], 0, 1, &mut 4096).is_err());
    assert!(record(&good, 0, 1, &mut 92).is_err());
}

fn context(direct: &[(u16, &[u8])], piece: &[(u16, &[u8])]) -> Context {
    use crate::office::doc::{
        formatting::{CharacterSpan, PropertyModifier},
        formatting_inspection::{FormattingInspection, PieceProperties},
    };
    let formatting = FormattingInspection {
        schema_version: 1,
        status: "fixture",
        binary_version: 0x112,
        authored_story_end_cp: 1,
        trailing_nonstory_cp_range: None,
        pieces: vec![PieceProperties {
            start_cp: 0,
            end_cp: 1,
            file_offset: 0,
            compressed: true,
            raw_flags: 0,
            raw_prm: u16::from(!piece.is_empty()),
        }],
        raw_property_groups: if piece.is_empty() {
            vec![]
        } else {
            vec![
                piece
                    .iter()
                    .flat_map(|(op, value)| {
                        op.to_le_bytes().into_iter().chain(value.iter().copied())
                    })
                    .collect(),
            ]
        },
        character_spans: vec![CharacterSpan {
            start_cp: 0,
            end_cp: 1,
            properties: direct
                .iter()
                .map(|(sprm, operand)| PropertyModifier {
                    sprm: *sprm,
                    operand: operand.to_vec(),
                })
                .collect(),
        }],
        unresolved: ["style", "piece", "visibility"],
    };
    let revisions = crate::office::doc::visibility::resolve_revision_evidence(&formatting).unwrap();
    let mut stream = framed(&[0; 25]);
    stream.extend_from_slice(&framed(&[0; 25]));
    Context {
        formatting,
        revisions,
        stream,
        remaining: 4096,
    }
}
#[test]
fn actual_source_order_preserves_binary_state_and_pointer_across_style_resets() {
    for reset in [(0x2a33, vec![0]), (0x4a30, vec![10, 0])] {
        let mut c = context(
            &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0]), (reset.0, &reset.1)],
            &[],
        );
        assert_eq!(c.marker(0).unwrap().data_offset, 0);
        let mut c = context(
            &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0]), (reset.0, &reset.1)],
            &[(0x6a03, &[93, 0, 0, 0])],
        );
        assert_eq!(c.marker(0).unwrap().data_offset, 93);
    }
    let mut c = context(
        &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0])],
        &[(0x0806, &[0])],
    );
    assert!(c.marker(0).is_err());
    let mut c = context(
        &[(0x0806, &[0]), (0x6a03, &[0, 0, 0, 0])],
        &[(0x0806, &[1])],
    );
    assert!(c.marker(0).is_ok());
    let mut c = context(
        &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0])],
        &[(0x0855, &[0])],
    );
    assert!(c.marker(0).is_err());
    let mut c = context(
        &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0])],
        &[(0x6a03, &[255, 255, 255, 255])],
    );
    assert!(c.marker(0).is_err());
}

#[test]
fn forbidden_style_binary_data_does_not_become_an_implicit_marker() {
    use crate::office::doc::{
        formatting::PropertyModifier,
        styles::{Style, StyleProperties, Stylesheet},
        symbols::{Font, FontTable},
    };
    let style = |index, kind, bytes| Style {
        index,
        builtin_id: 0,
        kind,
        base_style: None,
        next_style: index,
        linked_style: None,
        revision_marked: false,
        name: "fixture".into(),
        raw_flags: 0,
        properties: vec![StyleProperties {
            kind: "character",
            bytes,
        }],
        raw_revision: vec![],
    };
    let fonts = FontTable {
        status: "fixture",
        fonts: vec![Font {
            index: 0,
            name: "Fixture".into(),
            alternate_name: None,
            charset: 0,
            family: 0,
            weight: 400,
            panose: vec![],
            signature: vec![],
        }],
    };
    for owner in [0, 10] {
        let mut entries: Vec<Option<Style>> = (0..11).map(|_| None).collect();
        entries[0] = Some(style(0, 1, vec![0x73, 0x48, 9, 4, 0x43, 0x4a, 24, 0]));
        entries[10] = Some(style(10, 2, vec![]));
        entries[owner].as_mut().unwrap().properties[0]
            .bytes
            .extend_from_slice(&[6, 8, 1]);
        let styles = Stylesheet {
            schema_version: 1,
            status: "fixture",
            std_base_bytes: 10,
            raw_header: vec![0; 20],
            styles: entries,
            unresolved: [""; 3],
        };
        assert!(
            crate::office::doc::render_model::runs::resolve(
                &styles,
                &fonts,
                0,
                &[] as &[PropertyModifier]
            )
            .is_err()
        );
    }
}

#[test]
fn hidden_instruction_data_retains_known_revision_state() {
    let mut c = context(
        &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0]), (0x0802, &[1])],
        &[],
    );
    assert!(c.marker(0).is_ok());
    for property in [0x0800, 0x0801] {
        let mut c = context(
            &[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0]), (property, &[1])],
            &[],
        );
        assert!(c.marker(0).is_err());
    }
    c.revisions.spans[0].properties.field_hidden = None;
    assert!(c.marker(0).is_err());
}

fn form_record(checkbox: bool) -> Vec<u8> {
    let mut payload = vec![255; 4];
    payload.extend(u16::from(checkbox).to_le_bytes());
    payload.extend(0u16.to_le_bytes());
    payload.extend(if checkbox { 20u16 } else { 0 }.to_le_bytes());
    let string = |bytes: &mut Vec<u8>, value: &str| {
        bytes.extend((value.encode_utf16().count() as u16).to_le_bytes());
        bytes.extend(value.encode_utf16().flat_map(u16::to_le_bytes));
        bytes.extend([0, 0]);
    };
    string(&mut payload, "Entry");
    if checkbox {
        payload.extend([0, 0]);
    } else {
        string(&mut payload, "Default differs");
    }
    for value in ["", "", "", "OnEntry", "OnExit"] {
        string(&mut payload, value);
    }
    framed(&payload)
}

#[test]
fn owned_formtext_uses_saved_display_not_default_or_macro_text() {
    let mut c = context(&[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0])], &[]);
    c.stream = form_record(false);
    let mut proof = c.form_marker(0).unwrap();
    let instruction = " FORMTEXT \u{1}";
    proof.source_cp = instruction.encode_utf16().count();
    let text = format!("\u{13}{instruction}\u{14}Saved 😀\u{15}");
    let field =
        super::super::CachedHyperlink::from_owned_source(&text, 0, 70, 0x84, Some(proof.clone()))
            .unwrap();
    let units: Vec<_> = text.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&units[field.result_cp()[0]..field.result_cp()[1]]).unwrap(),
        "Saved 😀"
    );
    assert_eq!(field.navigation_data.as_ref().unwrap().raw_record, c.stream);
    assert!(super::super::CachedHyperlink::from_source(&text, 0, 70, 0x84).is_err());
    assert!(
        super::super::CachedHyperlink::from_owned_source(&text, 0, 88, 0x84, Some(proof.clone()))
            .is_err()
    );
    for flags in [0xa4, 0xc4, 0x85] {
        assert!(
            super::super::CachedHyperlink::from_owned_source(
                &text,
                0,
                70,
                flags,
                Some(proof.clone())
            )
            .is_err()
        );
    }
    proof.source_cp += 1;
    assert!(
        super::super::CachedHyperlink::from_owned_source(&text, 0, 70, 0x84, Some(proof)).is_err()
    );
}

#[test]
fn formtext_marker_rejects_wrong_form_kind_truncation_and_budget_exhaustion() {
    for case in 0..3 {
        let mut c = context(&[(0x0806, &[1]), (0x6a03, &[0, 0, 0, 0])], &[]);
        c.stream = form_record(case == 0);
        if case == 1 {
            c.stream.pop();
        }
        if case == 2 {
            c.remaining = c.stream.len();
        }
        assert!(c.form_marker(0).is_err(), "case {case}");
    }
}

#[test]
fn shape_picture_owner_keeps_payload_and_rejects_hidden_binary_or_unbounded_records() {
    let mut c = context(&[(0x6a03, &[0, 0, 0, 0])], &[]);
    let expected = c.stream[..93].to_vec();
    let evidence = c.shape_picture(0).unwrap();
    assert_eq!(evidence.raw_record, expected);
    assert!(evidence.shape_picture);
    c.remaining = 92;
    assert!(matches!(
        c.shape_picture(0),
        Err(crate::office::doc::Error::Limit(_))
    ));
    let mut binary = context(&[(0x6a03, &[0, 0, 0, 0]), (0x0806, &[1])], &[]);
    assert!(binary.shape_picture(0).is_err());
    let mut hidden = context(&[(0x6a03, &[0, 0, 0, 0]), (0x0802, &[1])], &[]);
    assert!(hidden.shape_picture(0).is_err());
    let mut short = context(&[(0x6a03, &[0, 0, 0, 0])], &[]);
    short.stream.truncate(68);
    assert!(short.shape_picture(0).is_err());
}
