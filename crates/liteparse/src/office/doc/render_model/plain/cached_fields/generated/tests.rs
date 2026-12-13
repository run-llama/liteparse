use super::*;

fn checkbox(checked: bool) -> data::DataEvidence {
    data::DataEvidence {
        source_cp: 15,
        form_text: false,
        shape_picture: false,
        data_offset: 0,
        raw_record: Vec::new(),
        diagnostic: "test",
        generated: Some(GeneratedValue {
            kind: "checkbox",
            text: if checked { "☒" } else { "☐" }.into(),
            current_state: u8::from(checked),
            selected_index: None,
            checkbox_half_points: None,
            checkbox_raw_size_flag: None,
            checkbox_stored_half_points: None,
            size_fidelity: None,
            fidelity: "test",
        }),
    }
}
#[test]
fn absent_result_requires_binary_owner_and_keeps_instruction_source() {
    let text = "\u{13} FORMCHECKBOX \u{1}\u{15}";
    let mut proof = checkbox(true);
    proof.source_cp = text.encode_utf16().count() - 2;
    let field = envelope(text, 0, 71, 0x24, Some(proof.clone())).unwrap();
    assert_eq!(field.generated().unwrap().text, "☒");
    let serialized = serde_json::to_value(&field).unwrap();
    assert!(serialized.get("result_cp").is_none());
    assert_eq!(serialized["generated_anchor_cp"], field.result_cp()[0]);
    assert_eq!(
        serialized["data_marker_cp"],
        serde_json::json!(field.result_cp())
    );
    assert_eq!(field.source_cp(), [0, text.encode_utf16().count()]);
    assert!(CachedHyperlink::from_source(text, 0, 71, 0x24).is_err());
    proof.source_cp -= 1;
    assert!(envelope(text, 0, 71, 0x24, Some(proof)).is_err());
}
#[test]
fn cached_nested_and_unknown_flags_cannot_enter_generated_path() {
    assert!(matches!(
        CachedHyperlink::from_form_source(&"x".repeat(65537), 0, 71, 0, 0, &[]),
        Err(Error::Limit("generated form source bytes"))
    ));
    let text = "\u{13} FORMCHECKBOX \u{1}\u{15}";
    for flags in [0x80, 0x40, 1, 2] {
        assert!(envelope(text, 0, 71, flags, Some(checkbox(false))).is_err());
    }
    assert!(
        envelope(
            "\u{13} FORMCHECKBOX \u{1}\u{14}old\u{15}",
            0,
            71,
            0x24,
            Some(checkbox(false))
        )
        .is_err()
    );
}

#[test]
fn current_state_and_size_are_independent_from_reset_default() {
    let mut form = crate::office::doc::form_fields::FormData {
        legacy_encoding: None,
        kind: "checkbox",
        raw_bits: 1,
        raw_current_state: 25,
        default_state: Some(1),
        effective_checked: Some(false),
        selected_index: None,
        selected_text: None,
        name: String::new(),
        default_text: None,
        text_format: String::new(),
        help_text: String::new(),
        status_text: String::new(),
        entry_macro: String::new(),
        exit_macro: String::new(),
        items: Vec::new(),
    };
    let mut record = vec![0; 78];
    record[76..78].copy_from_slice(&22u16.to_le_bytes());
    let fixed = from_data(&form, &record, 71).unwrap();
    assert_eq!(fixed.text, "☐");
    assert_eq!(fixed.current_state, 25);
    assert_eq!(fixed.checkbox_half_points, Some(22));
    assert_eq!(fixed.checkbox_raw_size_flag, Some(false));
    assert_eq!(fixed.checkbox_stored_half_points, Some(22));
    assert!(fixed.size_fidelity.unwrap().contains("polarity_unverified"));
    form.raw_bits |= 0x400;
    let automatic = from_data(&form, &record, 71).unwrap();
    assert_eq!(automatic.checkbox_raw_size_flag, Some(true));
    assert_eq!(automatic.checkbox_stored_half_points, Some(22));
    assert_eq!(automatic.text, fixed.text);
    assert_eq!(automatic.size_fidelity, fixed.size_fidelity);
    assert_eq!(
        from_data(&form, &record, 71).unwrap().checkbox_half_points,
        None
    );
    form.kind = "dropdown";
    form.effective_checked = None;
    form.raw_bits = 2;
    assert!(from_data(&form, &record, 83).is_err());
    form.selected_index = Some(0);
    form.selected_text = Some("Current".into());
    assert_eq!(from_data(&form, &record, 83).unwrap().text, "Current");
}

#[test]
fn empty_separated_cache_uses_owned_state_without_overwriting_saved_text() {
    let text = "\u{13} FORMCHECKBOX \u{1}\u{14}\u{15}";
    let mut proof = checkbox(false);
    proof.source_cp = text.encode_utf16().count() - 3;
    let field = envelope(text, 0, 71, 0xa0, Some(proof.clone())).unwrap();
    let end = text.encode_utf16().count();
    assert_eq!(field.result_cp(), [end - 3, end - 2]);
    assert!(field.is_marker(end - 2));
    assert!(field.is_marker(end - 1));
    assert_eq!(
        super::super::next_boundary(std::slice::from_ref(&field), end - 2, end),
        end - 1
    );
    assert_eq!(
        super::super::next_boundary(std::slice::from_ref(&field), end - 1, end),
        end
    );
    assert_eq!(field.generated().unwrap().text, "☐");
    assert!(envelope(text, 0, 71, 0x20, Some(proof.clone())).is_err());
    assert!(
        envelope(
            "\u{13} FORMCHECKBOX \u{1}\u{14}X\u{15}",
            0,
            71,
            0xa0,
            Some(proof)
        )
        .is_err()
    );
}
