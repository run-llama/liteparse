//! Binary navigation data belongs to an instruction marker, separate from display text.
use crate::office::doc::{Error, Result};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub(super) struct DataEvidence {
    pub source_cp: usize,
    #[serde(skip)]
    pub form_text: bool,
    #[serde(skip)]
    pub shape_picture: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<super::GeneratedValue>,
    pub data_offset: usize,
    pub raw_record: Vec<u8>,
    pub diagnostic: &'static str,
}

pub(super) struct Context {
    formatting: crate::office::doc::formatting_inspection::FormattingInspection,
    revisions: crate::office::doc::visibility::RevisionEvidence,
    stream: Vec<u8>,
    remaining: usize,
}
impl Context {
    pub fn new(data: &[u8]) -> Result<Self> {
        let formatting =
            crate::office::doc::formatting_inspection::inspect_character_formatting(data)?;
        let revisions = crate::office::doc::visibility::resolve_revision_evidence(&formatting)?;
        let stream = crate::office::doc::compound::Compound::open(data)?.stream("Data")?;
        Ok(Self {
            formatting,
            revisions,
            stream,
            remaining: 4 * 1024 * 1024,
        })
    }
    pub fn marker_for_kind(&mut self, cp: usize, kind: u8) -> Result<DataEvidence> {
        match kind {
            88 => self.marker(cp),
            70 => self.form_marker(cp),
            71 | 83 => self.value_marker(cp, kind),
            _ => Err(Error::Unsupported("cached binary field kind")),
        }
    }
    pub fn form_marker(&mut self, cp: usize) -> Result<DataEvidence> {
        let mut owned = self.marker(cp)?;
        let form = crate::office::doc::form_fields::decode_saved_data(
            &owned.raw_record,
            &mut self.remaining,
        )?;
        if form.kind != "text" {
            return Err(Error::Unsupported("cached FORMTEXT data kind"));
        }
        owned.form_text = true;
        owned.diagnostic = "formtext_saved_result_not_recalculated_defaults_and_macros_inert";
        Ok(owned)
    }
    fn value_marker(&mut self, cp: usize, kind: u8) -> Result<DataEvidence> {
        let mut owned = self.marker(cp)?;
        let form = crate::office::doc::form_fields::decode_saved_data(
            &owned.raw_record,
            &mut self.remaining,
        )?;
        owned.generated = Some(super::generated::from_data(&form, &owned.raw_record, kind)?);
        owned.diagnostic = "generated_current_form_value_defaults_and_macros_inert";
        Ok(owned)
    }
    pub fn marker(&mut self, cp: usize) -> Result<DataEvidence> {
        self.owned_record(cp, false)
    }
    pub fn shape_picture(&mut self, cp: usize) -> Result<DataEvidence> {
        self.owned_record(cp, true)
    }
    fn owned_record(&mut self, cp: usize, shape: bool) -> Result<DataEvidence> {
        let span = self
            .revisions
            .spans
            .get(self.revisions.spans.partition_point(|s| s.end_cp <= cp))
            .filter(|s| s.start_cp <= cp && cp < s.end_cp)
            .ok_or(Error::Invalid("hyperlink data marker coverage"))?;
        if !span.unresolved.is_empty()
            || span.properties.special != Some(true)
            || span.properties.deleted != Some(false)
            || span.properties.inserted != Some(false)
            || span.properties.field_hidden.is_none()
        {
            return Err(Error::Unsupported("hyperlink data marker visibility"));
        }
        if shape && span.properties.field_hidden != Some(false) {
            return Err(Error::Unsupported("SHAPE hidden picture result"));
        }
        let direct = self
            .formatting
            .character_spans
            .get(span.source_span_index)
            .filter(|s| s.start_cp <= cp && cp < s.end_cp)
            .ok_or(Error::Invalid("hyperlink data CHPX ownership"))?;
        let piece = self
            .formatting
            .pieces
            .get(span.piece_index)
            .filter(|p| p.start_cp <= cp && cp < p.end_cp)
            .ok_or(Error::Invalid("hyperlink data piece ownership"))?;
        {
            let (properties, start, end) = (&direct.properties[..], direct.start_cp, direct.end_cp);
            if properties
                .iter()
                .any(|p| p.sprm == 0x0806 && p.operand.as_slice() == [1])
                && (start != cp || end != cp + 1)
            {
                return Err(Error::Unsupported("hyperlink CFData character extent"));
            }
        }
        let modifiers = crate::office::doc::visibility::piece_modifiers(
            piece.raw_prm,
            &self.formatting.raw_property_groups,
        )?;
        if modifiers
            .iter()
            .any(|p| p.sprm == 0x0806 && p.operand.as_slice() == [1])
            && (piece.start_cp != cp || piece.end_cp != cp + 1)
        {
            return Err(Error::Unsupported("hyperlink CFData piece extent"));
        }
        let mut binary = false;
        for p in direct.properties.iter().chain(&modifiers) {
            self.remaining = self
                .remaining
                .checked_sub(p.operand.len() + 3)
                .ok_or(Error::Limit("hyperlink data work"))?;
            if p.sprm == 0x0806 {
                binary = match p.operand.as_slice() {
                    [0] => false,
                    [1] => true,
                    _ => return Err(Error::Invalid("hyperlink CFData Boolean")),
                };
            }
        }
        if binary == shape {
            return Err(Error::Unsupported("hyperlink marker is not binary data"));
        }
        let location = span
            .evidence
            .iter()
            .rev()
            .find(|p| p.sprm == 0x6a03)
            .filter(|p| p.operand.len() == 4)
            .ok_or(Error::Unsupported("hyperlink data location"))?;
        let offset = crate::office::doc::u32_at(&location.operand, 0)? as usize;
        if shape {
            return shape_record(&self.stream, offset, cp, &mut self.remaining);
        }
        record(&self.stream, offset, cp, &mut self.remaining)
    }
}

// The opaque picture record is retained with an explicit unpainted-result diagnostic.
// Its byte bounds establish ownership without interpreting its visual payload.
pub(super) fn shape_record(
    stream: &[u8],
    offset: usize,
    cp: usize,
    budget: &mut usize,
) -> Result<DataEvidence> {
    let tail = stream
        .get(offset..)
        .ok_or(Error::Invalid("SHAPE picture offset"))?;
    let len = crate::office::doc::u32_at(tail, 0)? as usize;
    if !(68..=4 * 1024 * 1024).contains(&len)
        || len > tail.len()
        || crate::office::doc::u16_at(tail, 4)? != 68
    {
        return Err(Error::Unsupported("SHAPE picture record framing"));
    }
    *budget = budget
        .checked_sub(len)
        .ok_or(Error::Limit("SHAPE picture bytes"))?;
    Ok(DataEvidence {
        source_cp: cp,
        form_text: false,
        shape_picture: true,
        generated: None,
        data_offset: offset,
        raw_record: tail[..len].to_vec(),
        diagnostic: "shape_result_picture_source_retained_unpainted",
    })
}

// NilPICF bounds identify the retained record. HFD affects navigation only;
// cached display remains available when its optional navigation payload is invalid.
fn record(stream: &[u8], offset: usize, cp: usize, budget: &mut usize) -> Result<DataEvidence> {
    let tail = stream
        .get(offset..)
        .ok_or(Error::Invalid("hyperlink data offset"))?;
    let len = crate::office::doc::u32_at(tail, 0)? as usize;
    if !(68..=4 * 1024 * 1024).contains(&len)
        || len > tail.len()
        || crate::office::doc::u16_at(tail, 4)? != 68
        || tail[6..68].iter().any(|b| *b != 0)
    {
        return Err(Error::Unsupported("hyperlink NilPICF framing"));
    }
    *budget = budget
        .checked_sub(len)
        .ok_or(Error::Limit("hyperlink data bytes"))?;
    Ok(DataEvidence {
        source_cp: cp,
        form_text: false,
        shape_picture: false,
        generated: None,
        data_offset: offset,
        raw_record: tail[..len].to_vec(),
        diagnostic: if len < 93 {
            "malformed_hyperlink_navigation_data_ignored"
        } else {
            "hyperlink_navigation_data_retained_not_evaluated"
        },
    })
}

#[cfg(test)]
mod tests;
