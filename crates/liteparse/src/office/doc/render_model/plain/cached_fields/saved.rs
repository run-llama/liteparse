//! Validate saved literal field syntax without evaluating arguments or external locations.
use super::argument;

pub(super) fn instruction(text: &str, kind: u8) -> bool {
    let name = match kind {
        15 => "TITLE",
        16 => "SUBJECT",
        29 => "FILENAME",
        31 => "DATE",
        39 => "FILLIN",
        67 => "INCLUDEPICTURE",
        85 => "DOCPROPERTY",
        _ => return false,
    };
    let text = text.trim_matches([' ', '\t']);
    let end = text.find([' ', '\t']).unwrap_or(text.len());
    if !text[..end].eq_ignore_ascii_case(name) {
        return false;
    }
    let mut tail = text[end..].trim_start_matches([' ', '\t']);
    if matches!(kind, 67 | 85) || kind == 39 && !tail.is_empty() && !tail.starts_with('\\') {
        let Some((value, rest)) = argument(tail) else {
            return false;
        };
        if value.is_empty() || !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return false;
        }
        tail = rest.trim_start_matches([' ', '\t']);
    }
    let mut seen = 0u8;
    while !tail.is_empty() {
        let Some(rest) = tail.strip_prefix('\\') else {
            return false;
        };
        let Some(switch) = rest.chars().next() else {
            return false;
        };
        tail = &rest[switch.len_utf8()..];
        let bit = match (kind, switch) {
            (_, '*') => 1,
            (31, '@') => 2,
            (29, 'p') | (31, 'l') => 4,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
        if bit <= 2 {
            if !tail.starts_with([' ', '\t']) {
                return false;
            }
            let Some((value, rest)) = argument(tail.trim_start_matches([' ', '\t'])) else {
                return false;
            };
            if value.is_empty() || !rest.is_empty() && !rest.starts_with([' ', '\t']) {
                return false;
            }
            if bit == 1
                && !value.eq_ignore_ascii_case("MERGEFORMAT")
                && !(kind == 67 && value.eq_ignore_ascii_case("MERGEFORMATINET"))
            {
                return false;
            }
            tail = rest;
        } else if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
            return false;
        }
        tail = tail.trim_start_matches([' ', '\t']);
    }
    true
}
