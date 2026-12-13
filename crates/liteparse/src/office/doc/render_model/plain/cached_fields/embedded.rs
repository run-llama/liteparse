//! Saved embedded-object previews retain separate object and picture identities.
use crate::office::doc::{Error, Result, formatting::PropertyModifier};

pub(super) fn instruction(text: &str) -> bool {
    let mut words = text.split_ascii_whitespace();
    if !words
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("EMBED") || w.eq_ignore_ascii_case("INCRUSTAR"))
    {
        return false;
    }
    let Some(class) = words.next() else {
        return false;
    };
    if class.len() > 256
        || !class
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
    {
        return false;
    }
    let mut seen = 0;
    while let Some(word) = words.next() {
        let bit = match word {
            "\\s" => 1,
            "\\*"
                if words
                    .next()
                    .is_some_and(|w| w.eq_ignore_ascii_case("MERGEFORMAT")) =>
            {
                2
            }
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    true
}

// The separator owns the opaque OLE identifier; the result U1 owns its PICF preview.
// Direct complete flags bound this subset without inferring missing style properties.
pub(super) fn object_id(properties: &[PropertyModifier]) -> Result<i32> {
    for p in properties {
        if matches!(p.sprm, 0x080a | 0x0856) && !matches!(p.operand.as_slice(), [0] | [1])
            || p.sprm == 0x6a03 && p.operand.len() != 4
        {
            return Err(Error::Invalid("embedded separator modifier"));
        }
    }
    let last = |sprm| properties.iter().rev().find(|p| p.sprm == sprm);
    for sprm in [0x080a, 0x0856] {
        if last(sprm).is_none_or(|p| p.operand != [1]) {
            return Err(Error::Unsupported("embedded separator object flags"));
        }
    }
    let value = last(0x6a03).ok_or(Error::Invalid("embedded separator object identifier"))?;
    let bytes: [u8; 4] = value
        .operand
        .as_slice()
        .try_into()
        .map_err(|_| Error::Invalid("embedded separator object identifier"))?;
    Ok(i32::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests;
