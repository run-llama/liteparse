//! Saved form values have a zero-width output anchor and retain their binary source.
use super::*;

#[derive(Debug, Clone, Serialize)]
pub struct GeneratedValue {
    pub kind: &'static str,
    pub text: String,
    pub current_state: u8,
    pub selected_index: Option<u8>,
    pub checkbox_half_points: Option<u16>,
    pub checkbox_raw_size_flag: Option<bool>,
    pub checkbox_stored_half_points: Option<u16>,
    pub size_fidelity: Option<&'static str>,
    pub fidelity: &'static str,
}

pub(super) fn from_data(
    form: &crate::office::doc::form_fields::FormData,
    record: &[u8],
    kind: u8,
) -> Result<GeneratedValue> {
    let (text, size, fidelity) = match (kind, form.kind) {
        (71, "checkbox") => {
            let checked = form
                .effective_checked
                .ok_or(Error::Invalid("checkbox state"))?;
            // Modern iSize polarity is not explicit in the binary specification.
            // Retain both source sizes and label this interpretation in display evidence.
            let size = if let Some(legacy) = &form.legacy_encoding {
                Some(legacy.checkbox_half_points)
            } else if form.raw_bits & 0x400 == 0 {
                Some(crate::office::doc::u16_at(record, 76)?)
            } else {
                None
            };
            (
                (if checked { "☒" } else { "☐" }).to_owned(),
                size,
                "normalized_checkbox_glyph_source_state_exact_visual_approximation",
            )
        }
        (83, "dropdown") => {
            let text = form
                .selected_text
                .as_ref()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Unsupported("dropdown current selection absent"))?;
            if text.len() > 65536
                || text
                    .chars()
                    .any(|c| c.is_control() || !super::super::supported_character(c as u32))
            {
                return Err(Error::Unsupported("dropdown display controls"));
            }
            (
                text.clone(),
                None,
                "saved_dropdown_current_selection_not_recalculated",
            )
        }
        _ => return Err(Error::Unsupported("generated form data type")),
    };
    Ok(GeneratedValue {
        kind: form.kind,
        text,
        current_state: form.raw_current_state,
        selected_index: form.selected_index,
        checkbox_half_points: size,
        checkbox_raw_size_flag: (kind == 71 && form.legacy_encoding.is_none())
            .then_some(form.raw_bits & 0x400 != 0),
        checkbox_stored_half_points: if kind == 71 {
            Some(match &form.legacy_encoding {
                Some(legacy) => legacy.checkbox_half_points,
                None => crate::office::doc::u16_at(record, 76)?,
            })
        } else {
            None
        },
        size_fidelity: (kind == 71).then_some(if form.legacy_encoding.is_some() {
            "legacy_stored_size_normalized_glyph_em"
        } else {
            "checkbox_size_flag_polarity_unverified_set_uses_marker_clear_uses_stored_hps"
        }),
        fidelity,
    })
}

pub(super) fn envelope(
    text: &str,
    start: usize,
    kind: u8,
    flags: u8,
    data: Option<data::DataEvidence>,
) -> Result<CachedHyperlink> {
    // Private-result state is retained when there is no cached result to display.
    // Nested, zombie and difference fields still require independent semantics.
    if text.len() > 65536 || flags & !0xbc != 0 {
        return Err(Error::Unsupported("generated form field flags"));
    }
    let units: Vec<_> = text.encode_utf16().collect();
    let separated = flags & 0x80 != 0;
    let marker_index = units
        .len()
        .checked_sub(if separated { 3 } else { 2 })
        .ok_or(Error::Invalid("generated form envelope"))?;
    let end = start
        .checked_add(units.len())
        .ok_or(Error::Limit("generated form CP"))?;
    let owned = data
        .as_ref()
        .filter(|d| d.generated.is_some())
        .ok_or(Error::Unsupported("generated form binary ownership"))?;
    if units.len() < 4
        || units[0] != 19
        || units[units.len() - 1] != 21
        || units[marker_index] != 1
        || (separated && units.get(marker_index + 1) != Some(&20))
        || units[1..marker_index]
            .iter()
            .any(|c| *c < 32 && !matches!(*c, 9))
        || owned.source_cp != start + marker_index
    {
        return Err(Error::Invalid("generated form envelope"));
    }
    let instruction = String::from_utf16(&units[1..marker_index + 1])
        .map_err(|_| Error::Invalid("generated form instruction scalar"))?;
    let name = if kind == 71 {
        "FORMCHECKBOX"
    } else {
        "FORMDROPDOWN"
    };
    if !instruction
        .strip_suffix('\u{1}')
        .is_some_and(|s| s.trim_matches([' ', '\t']).eq_ignore_ascii_case(name))
    {
        return Err(Error::Unsupported("generated form instruction identity"));
    }
    Ok(CachedHyperlink {
        en_space_placeholder: false,
        placeholder_evidence: Vec::new(),
        field_type: kind,
        tree: None,
        fidelity: Some(owned.generated.as_ref().unwrap().fidelity),
        source_cp: [start, end],
        result_cp: [start + marker_index, start + marker_index + 1],
        instruction,
        end_flags: flags,
        marker_evidence: Vec::new(),
        navigation_data: data,
    })
}

pub(super) fn validate(
    f: &CachedHyperlink,
    raw: &[u16],
    origin: usize,
    end: usize,
    previous: usize,
) -> Result<()> {
    let [a, b] = f.source_cp;
    if a < previous || a < origin || b >= end || b < a || b - origin > raw.len() {
        return Err(Error::Invalid("generated form source partition"));
    }
    let text = String::from_utf16(&raw[a - origin..b - origin])
        .map_err(|_| Error::Invalid("generated form source scalar"))?;
    let rebuilt = envelope(
        &text,
        a,
        f.field_type,
        f.end_flags,
        f.navigation_data.clone(),
    )?;
    if rebuilt.result_cp != f.result_cp || rebuilt.instruction != f.instruction {
        return Err(Error::Invalid("generated form source mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
