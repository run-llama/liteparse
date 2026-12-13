use super::super::{CachedHyperlink, record_marker, structural_modifier, validate_picture_results};
use super::*;
fn property(sprm: u16, operand: &[u8]) -> PropertyModifier {
    PropertyModifier {
        sprm,
        operand: operand.to_vec(),
    }
}
fn evidence() -> Vec<PropertyModifier> {
    vec![
        property(0x080a, &[1]),
        property(0x0856, &[1]),
        property(0x6a03, &123u32.to_le_bytes()),
    ]
}
#[test]
fn object_separator_and_picture_result_keep_distinct_owners() {
    let mut fields = vec![
        CachedHyperlink::from_source("\u{13} EMBED Equation.3 \u{14}\u{1}\u{15}", 10, 58, 0x84)
            .unwrap(),
    ];
    let picture = fields[0].result_cp[0];
    let separator = picture - 1;
    record_marker(&mut fields, separator, &evidence(), &mut 0).unwrap();
    assert!(structural_modifier(
        &fields,
        separator,
        &property(0x080a, &[1])
    ));
    assert!(!structural_modifier(
        &fields,
        picture,
        &property(0x080a, &[1])
    ));
    assert!(validate_picture_results(&fields, &[picture].into_iter().collect()).is_ok());
    assert!(validate_picture_results(&fields, &[separator].into_iter().collect()).is_err());
    let json = serde_json::to_value(&fields[0]).unwrap();
    assert_eq!(json["opaque_object_storage_identifier"], 123);
    assert_eq!(json["object_separator_cp"], separator);
}
#[test]
fn incomplete_overridden_and_malformed_object_identity_reject() {
    let mut props = evidence();
    assert_eq!(object_id(&props).unwrap(), 123);
    props.push(property(0x080a, &[0]));
    assert!(object_id(&props).is_err());
    props.push(property(0x080a, &[1]));
    assert_eq!(object_id(&props).unwrap(), 123);
    props.insert(0, property(0x080a, &[7]));
    assert!(object_id(&props).is_err());
    assert!(object_id(&evidence()[1..]).is_err());
    let mut fields = vec![
        CachedHyperlink::from_source("\u{13} EMBED Equation.3 \u{14}\u{1}\u{15}", 0, 58, 0x80)
            .unwrap(),
    ];
    let cp = fields[0].result_cp[0] - 1;
    assert!(record_marker(&mut fields, cp, &[], &mut 0).is_err());
}
#[test]
fn preview_envelope_rejects_private_nested_and_extra_result_content() {
    let text = "\u{13} EMBED Equation.3 \u{14}\u{1}\u{15}";
    for flags in [0xa0, 0xc0, 0] {
        assert!(CachedHyperlink::from_source(text, 0, 58, flags).is_err());
    }
    assert!(CachedHyperlink::from_source(&text.replace('\u{1}', "text"), 0, 58, 0x80).is_err());
    assert!(instruction(" INCRUSTAR Equation.3 "));
    assert!(instruction("embed Word.Picture.8 \\s \\* MERGEFORMAT"));
    for text in [
        "EMBED",
        "EMBED Equation.3 extra",
        "LINK Equation.3",
        "EMBED Equation.3 \\s \\s",
        "EMBED Equation.3 \\x",
    ] {
        assert!(!instruction(text));
    }
}

#[test]
fn adjacent_preview_and_field_end_share_a_span_without_claiming_neighbor_text() {
    let f = CachedHyperlink::from_source("\u{13} EMBED Equation.3 \u{14}\u{1}\u{15}", 10, 58, 0x80)
        .unwrap();
    let cp = f.result_cp[0];
    let pictures = [cp].into_iter().collect();
    let fields = [f];
    assert!(super::super::special_with_picture_markers(
        &fields,
        &pictures,
        cp - 1,
        cp + 2,
        Some(true)
    ));
    assert!(!super::super::special_with_picture_markers(
        &fields,
        &pictures,
        cp - 1,
        cp + 3,
        Some(true)
    ));
    assert!(!super::super::special_with_picture_markers(
        &fields,
        &pictures,
        cp - 1,
        cp + 2,
        None
    ));
    assert!(!super::super::special_with_picture_markers(
        &fields,
        &Default::default(),
        cp - 1,
        cp + 2,
        Some(true)
    ));
}

#[test]
fn signed_object_storage_identity_preserves_negative_source_bits() {
    let mut props = evidence();
    props[2] = property(0x6a03, &(-7i32).to_le_bytes());
    assert_eq!(object_id(&props).unwrap(), -7);
    let mut fields = vec![
        CachedHyperlink::from_source("\u{13} EMBED Equation.3 \u{14}\u{1}\u{15}", 0, 58, 0x80)
            .unwrap(),
    ];
    let cp = fields[0].result_cp[0] - 1;
    record_marker(&mut fields, cp, &props, &mut 0).unwrap();
    let json = serde_json::to_value(&fields[0]).unwrap();
    assert_eq!(json["opaque_object_storage_identifier"], -7);
    assert_eq!(
        json["opaque_object_storage_identifier_raw_bits"],
        (-7i32) as u32
    );
    assert!(!super::super::special_with_picture_markers(
        &fields,
        &Default::default(),
        0,
        usize::MAX,
        Some(true)
    ));
}
