use super::*;
fn fixture() -> (Story, FieldTable) {
    let text = "\u{13} TOC \\o \"1-3\" \\h \\z \\u \u{14}\u{13} HYPERLINK \\l \"_Toc1\" \u{14}A😀\t\u{13} PAGEREF _Toc1 \\h \u{14}7\u{15}\u{15}\rSecond\t8\r\u{15}\r";
    fixture_text(text)
}
fn fixture_text(text: &str) -> (Story, FieldTable) {
    let story = Story {
        kind: "body",
        start_cp: 100,
        utf16_units: text.encode_utf16().count(),
        text: text.into(),
    };
    let mut events = Vec::new();
    let mut begin_index = 0;
    let mut depth = 0;
    for (cp, c) in text.encode_utf16().enumerate() {
        let metadata = match c {
            19 => {
                depth += 1;
                {
                    let kind = if begin_index == 0 {
                        13
                    } else if begin_index % 2 == 1 {
                        88
                    } else {
                        37
                    };
                    begin_index += 1;
                    kind
                }
            }
            20 => 255,
            21 => {
                depth -= 1;
                0x80 | if depth > 0 { 0x40 } else { 0 }
            }
            _ => continue,
        };
        events.push((cp, c, metadata));
    }
    let mut plc = Vec::new();
    for (cp, _, _) in &events {
        plc.extend_from_slice(&(*cp as u32).to_le_bytes());
    }
    plc.extend_from_slice(&(story.utf16_units as u32).to_le_bytes());
    for (_, c, m) in events {
        plc.extend_from_slice(&[c as u8, m]);
    }
    let table = crate::office::doc::fields::decode(&story, &plc).unwrap();
    (story, table)
}
fn resolve(story: &Story, table: &FieldTable) -> Result<Tree> {
    let root = table
        .ranges
        .iter()
        .find(|r| r.parent_begin_cp.is_none())
        .unwrap();
    build(
        table,
        root,
        story,
        &story.text.encode_utf16().collect::<Vec<_>>(),
        &mut (8 * 1024 * 1024),
        |_| Err(Error::Invalid("unexpected data")),
    )
}
#[test]
fn nested_saved_display_preserves_paragraphs_and_astral_source_units() {
    let (story, table) = fixture();
    let tree = resolve(&story, &table).unwrap();
    let kept: Vec<_> = story
        .text
        .encode_utf16()
        .enumerate()
        .filter(|(i, _)| !tree.suppressed(story.start_cp + i))
        .map(|(_, c)| c)
        .collect();
    assert_eq!(String::from_utf16(&kept).unwrap(), "A😀\t7\rSecond\t8\r\r");
    let raw: Vec<_> = story.text.encode_utf16().collect();
    let stop = raw.iter().position(|c| *c == 13).unwrap() + 1;
    tree.validate_fragment([100, 100 + stop], &raw[..stop])
        .unwrap();
    tree.validate_fragment(
        [100 + stop, tree.source_cp[1]],
        &raw[stop..tree.source_cp[1] - 100],
    )
    .unwrap();
    let mut mutated = raw[..stop].to_vec();
    mutated[0] = 0;
    assert!(tree.validate_fragment([100, 100 + stop], &mutated).is_err());
}
#[test]
fn wrong_immediate_parent_or_nested_flag_cannot_relabel_a_field_tree() {
    let (story, mut table) = fixture();
    let child = table
        .ranges
        .iter_mut()
        .find(|r| r.parent_begin_cp.is_some())
        .unwrap();
    child.parent_begin_cp = Some(999);
    assert!(resolve(&story, &table).is_err());
    let (story, mut table) = fixture();
    let nested_end = table
        .events
        .iter_mut()
        .find(|e| e.kind == FieldCharacter::End)
        .unwrap();
    nested_end.metadata &= !0x40;
    assert!(resolve(&story, &table).is_err());
}
#[test]
fn unsupported_descendant_and_exhausted_budget_keep_tree_unresolved() {
    let (story, mut table) = fixture();
    table
        .events
        .iter_mut()
        .filter(|e| e.kind == FieldCharacter::Begin)
        .nth(2)
        .unwrap()
        .metadata = 58;
    assert!(resolve(&story, &table).is_err());
    let (story, table) = fixture();
    let root = table
        .ranges
        .iter()
        .find(|r| r.parent_begin_cp.is_none())
        .unwrap();
    assert!(
        build(
            &table,
            root,
            &story,
            &story.text.encode_utf16().collect::<Vec<_>>(),
            &mut 1,
            |_| Err(Error::Invalid("unexpected"))
        )
        .is_err()
    );
}

#[test]
fn long_toc_serializes_and_charges_full_tree_once_across_paragraphs() {
    let entry = "\u{13} HYPERLINK \\l \"_Toc1\" \u{14}Heading\t\u{13} PAGEREF _Toc1 \\h \u{14}7\u{15}\u{15}\r";
    let text = format!("\u{13} TOC \\h \u{14}{}\u{15}\r", entry.repeat(300));
    let (story, table) = fixture_text(&text);
    let tree = std::sync::Arc::new(resolve(&story, &table).unwrap());
    let root = &tree.nodes[0];
    let field = CachedHyperlink {
        en_space_placeholder: false,
        placeholder_evidence: Vec::new(),
        field_type: 13,
        tree: Some(tree.clone()),
        fidelity: Some("saved_nested_toc_results_not_recalculated"),
        source_cp: tree.source_cp,
        result_cp: root.result_cp,
        instruction: root.instruction.clone(),
        end_flags: root.end_flags,
        marker_evidence: Vec::new(),
        navigation_data: None,
    };
    let mut start = story.start_cp;
    let mut fragments = Vec::new();
    let mut work = 0;
    for (i, c) in text.encode_utf16().enumerate() {
        if c != 13 {
            continue;
        }
        let end = story.start_cp + i + 1;
        let part = super::super::for_paragraph(std::slice::from_ref(&field), [start, end]).unwrap();
        super::super::charge_evidence(&part, &mut work).unwrap();
        fragments.extend(part);
        start = end;
    }
    assert_eq!(fragments.len(), 301);
    let serialized = serde_json::to_string(&fragments).unwrap();
    assert_eq!(serialized.matches("\"cached_tree\":").count(), 1);
    let full = serde_json::to_string(tree.as_ref()).unwrap().len();
    assert!(serialized.len() < full + fragments.len() * 1500);
    assert!(work < tree.raw.len() * 5 + fragments.len() * 100);
}

#[test]
fn runtime_loop_visits_parent_before_decoder_completion_order_children() {
    let (story, table) = fixture();
    assert!(table.ranges.first().unwrap().parent_begin_cp.is_some());
    let fields = super::super::inspect_table(&[], &story, &table).unwrap();
    assert_eq!(fields.len(), 1);
    let kept: Vec<_> = story
        .text
        .encode_utf16()
        .enumerate()
        .filter(|(i, _)| !super::super::suppressed(&fields, story.start_cp + i))
        .map(|(_, c)| c)
        .collect();
    assert_eq!(String::from_utf16(&kept).unwrap(), "A😀\t7\rSecond\t8\r\r");
}

#[test]
fn nested_non_toc_fields_remain_unsupported_source_semantics() {
    let (story, mut table) = fixture();
    table.events.first_mut().unwrap().metadata = 88;
    let error = super::super::inspect_table(&[], &story, &table).unwrap_err();
    assert!(matches!(
        error,
        Error::Unsupported("render cached hyperlink semantics")
    ));
}
