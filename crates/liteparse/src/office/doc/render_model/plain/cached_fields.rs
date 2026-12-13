//! Source-owned cached display results; instruction and marker text stays in runs.
use crate::office::doc::{Error, Result, Story, fields::FieldCharacter};
use serde::Serialize;
mod data;
mod embedded;
mod generated;
mod saved;
mod tree;
pub use generated::GeneratedValue;

#[derive(Debug, Clone)]
pub struct CachedHyperlink {
    field_type: u8,
    en_space_placeholder: bool,
    placeholder_evidence: Vec<PlaceholderEvidence>,
    tree: Option<std::sync::Arc<tree::Tree>>,
    fidelity: Option<&'static str>,
    source_cp: [usize; 2],
    result_cp: [usize; 2],
    instruction: String,
    end_flags: u8,
    marker_evidence: Vec<MarkerEvidence>,
    navigation_data: Option<data::DataEvidence>,
}
#[derive(Debug, Clone, Serialize)]
struct PlaceholderEvidence {
    source_cp: [usize; 2],
    special: bool,
    direct_modifiers: Vec<crate::office::doc::formatting::PropertyModifier>,
}
#[derive(Debug, Clone, Serialize)]
struct MarkerEvidence {
    source_cp: usize,
    direct_modifiers: Vec<crate::office::doc::formatting::PropertyModifier>,
}
impl Serialize for CachedHyperlink {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if self.field_type != 88 {
            map.serialize_entry("field_type", &self.field_type)?;
        }
        if let Some(value) = self.fidelity {
            map.serialize_entry("fidelity", value)?;
        }
        if !self.placeholder_evidence.is_empty() {
            map.serialize_entry("special_en_space_placeholder", &self.placeholder_evidence)?;
        }
        map.serialize_entry("source_cp", &self.source_cp)?;
        if self.generated().is_some() {
            map.serialize_entry("generated_anchor_cp", &self.result_cp[0])?;
            map.serialize_entry("data_marker_cp", &self.result_cp)?;
        } else if self.tree.is_none() {
            map.serialize_entry("result_cp", &self.result_cp)?;
        }
        if self.tree.is_none() {
            map.serialize_entry("instruction", &self.instruction)?;
        }
        if let Some(tree) = &self.tree {
            map.serialize_entry("cached_tree_root_cp", &tree.source_cp[0])?;
            if self.source_cp[0] == tree.source_cp[0] {
                map.serialize_entry("cached_tree", tree.as_ref())?;
            }
            map.serialize_entry("clipped_suppressed_ranges", &self.tree_suppressed_ranges())?;
        }
        map.serialize_entry("end_flags", &self.end_flags)?;
        map.serialize_entry("marker_evidence", &self.marker_evidence)?;
        if self.field_type == 58
            && let Some(marker) = self
                .marker_evidence
                .iter()
                .find(|m| m.source_cp + 1 == self.result_cp[0])
            && let Ok(id) = embedded::object_id(&marker.direct_modifiers)
        {
            map.serialize_entry("opaque_object_storage_identifier", &id)?;
            map.serialize_entry("opaque_object_storage_identifier_raw_bits", &(id as u32))?;
            map.serialize_entry("object_separator_cp", &marker.source_cp)?;
        }
        if let Some(data) = &self.navigation_data {
            map.serialize_entry(
                if data.shape_picture {
                    "shape_picture_data"
                } else {
                    "navigation_data"
                },
                data,
            )?;
        }
        map.end()
    }
}
impl CachedHyperlink {
    /// Validate one complete indexed source envelope for caller-supplied models.
    /// Binary resolution additionally checks PLC identity, CFSpec and visibility.
    pub fn from_source(text: &str, start_cp: usize, field_type: u8, end_flags: u8) -> Result<Self> {
        Self::from_owned_source(text, start_cp, field_type, end_flags, None)
    }
    /// Construct a literal TOC model from source text and its explicit field PLC.
    /// Binary resolution additionally proves character properties and navigation data.
    pub fn from_indexed_toc_source(text: &str, start_cp: usize, plc: &[u8]) -> Result<Self> {
        if text.len() > 4 * 1024 * 1024 || plc.len() > 128 * 1024 {
            return Err(Error::Limit("TOC indexed source"));
        }
        let story = Story {
            kind: "body",
            start_cp,
            utf16_units: text.encode_utf16().count(),
            text: text.into(),
        };
        let table = crate::office::doc::fields::decode(&story, plc)?;
        let mut fields = inspect_table(&[], &story, &table)?;
        if fields.len() != 1 || fields[0].tree.is_none() {
            return Err(Error::Unsupported("TOC single root source"));
        }
        Ok(fields.remove(0))
    }
    /// Clip a proved field to one physical paragraph while retaining its tree identity.
    pub fn paragraph_fragment(&self, range: [usize; 2]) -> Result<Option<Self>> {
        if range[0] >= range[1] {
            return Err(Error::Invalid("cached field paragraph range"));
        }
        if self.source_cp[1] <= range[0] || range[1] <= self.source_cp[0] {
            return Ok(None);
        }
        if self.tree.is_some() {
            let mut fragment = self.clone();
            fragment.source_cp = [
                self.source_cp[0].max(range[0]),
                self.source_cp[1].min(range[1]),
            ];
            return Ok(Some(fragment));
        }
        if self.source_cp[0] < range[0] || self.source_cp[1] >= range[1] {
            return Err(Error::Unsupported("render cached field paragraph crossing"));
        }
        Ok(Some(self.clone()))
    }
    /// Bind an opaque saved SHAPE picture to its indexed result envelope.
    /// Document validation separately requires the companion drawing anchor owner.
    pub fn from_shape_source(
        text: &str,
        start_cp: usize,
        end_flags: u8,
        record: &[u8],
    ) -> Result<Self> {
        if text.len() > 65536 {
            return Err(Error::Limit("SHAPE source bytes"));
        }
        let marker = start_cp
            .checked_add(text.encode_utf16().count())
            .and_then(|v| v.checked_sub(2))
            .ok_or(Error::Limit("SHAPE marker CP"))?;
        let evidence = data::shape_record(record, 0, marker, &mut (4 * 1024 * 1024))?;
        Self::from_owned_source(text, start_cp, 95, end_flags, Some(evidence))
    }
    /// Build a generated-value model from a complete source envelope and FFData record.
    /// Binary document resolution additionally establishes PLC, CFSpec and visibility.
    pub fn from_form_source(
        text: &str,
        start_cp: usize,
        field_type: u8,
        end_flags: u8,
        data_offset: usize,
        record: &[u8],
    ) -> Result<Self> {
        if text.len() > 65536 {
            return Err(Error::Limit("generated form source bytes"));
        }
        if !matches!(field_type, 71 | 83) {
            return Err(Error::Unsupported("generated form type"));
        }
        let end = start_cp
            .checked_add(text.encode_utf16().count())
            .ok_or(Error::Limit("form CP"))?;
        let marker = end
            .checked_sub(if end_flags & 0x80 != 0 { 3 } else { 2 })
            .ok_or(Error::Invalid("form marker CP"))?;
        let form = crate::office::doc::form_fields::decode_saved_data(record, &mut (1024 * 1024))?;
        let value = generated::from_data(&form, record, field_type)?;
        Self::from_owned_source(
            text,
            start_cp,
            field_type,
            end_flags,
            Some(data::DataEvidence {
                source_cp: marker,
                form_text: false,
                shape_picture: false,
                generated: Some(value),
                data_offset,
                raw_record: record.to_vec(),
                diagnostic: "generated_current_form_value_defaults_and_macros_inert",
            }),
        )
    }
    fn from_owned_source(
        text: &str,
        start_cp: usize,
        field_type: u8,
        end_flags: u8,
        navigation_data: Option<data::DataEvidence>,
    ) -> Result<Self> {
        if matches!(field_type, 71 | 83) {
            return generated::envelope(text, start_cp, field_type, end_flags, navigation_data);
        }
        if text.len() > 65536
            || !matches!(
                field_type,
                15 | 16 | 26 | 29 | 31 | 33 | 39 | 58 | 67 | 70 | 85 | 88 | 95
            )
            || end_flags & !0x9c != 0
            || end_flags & 0x80 == 0
        {
            return Err(Error::Unsupported("render cached hyperlink flags"));
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.first() != Some(&19)
            || units.last() != Some(&21)
            || units.iter().filter(|c| matches!(**c, 19..=21)).count() != 3
        {
            return Err(Error::Invalid("render cached hyperlink envelope"));
        }
        let separator = units
            .iter()
            .position(|c| *c == 20)
            .ok_or(Error::Invalid("render cached hyperlink separator"))?;
        if separator + 2 >= units.len()
            || units.iter().any(|c| matches!(c, 7 | 11 | 12 | 13))
            || (!matches!(field_type, 58 | 67 | 95)
                && units[separator + 1..units.len() - 1].contains(&1))
        {
            return Err(Error::Unsupported("render cached hyperlink result"));
        }
        let end = start_cp
            .checked_add(units.len())
            .ok_or(Error::Limit("render cached hyperlink source"))?;
        let instruction = String::from_utf16(&units[1..separator])
            .map_err(|_| Error::Invalid("render hyperlink instruction scalar"))?;
        if !qualified_instruction(
            &instruction,
            start_cp + 1,
            navigation_data.as_ref(),
            field_type,
        ) || (!matches!(field_type, 58 | 67 | 95)
            && !units[separator + 1..units.len() - 1]
                .iter()
                .any(|c| *c > 32))
        {
            return Err(Error::Unsupported("render cached hyperlink instruction"));
        }
        if matches!(field_type, 58 | 67) && units[separator + 1..units.len() - 1] != [1] {
            return Err(Error::Unsupported("saved picture field result control"));
        }
        if field_type == 95 {
            let result = &units[separator + 1..units.len() - 1];
            if result != [8, 1]
                || !navigation_data
                    .as_ref()
                    .is_some_and(|d| d.shape_picture && d.source_cp == end - 2)
            {
                return Err(Error::Unsupported("SHAPE result ownership"));
            }
        }
        let en_space_placeholder = field_type == 70
            && navigation_data.as_ref().is_some_and(|d| d.form_text)
            && !units[separator + 1..units.len() - 1].is_empty()
            && units[separator + 1..units.len() - 1]
                .iter()
                .all(|c| *c == 0x2002);
        Ok(Self {
            field_type,
            en_space_placeholder,
            placeholder_evidence: Vec::new(),
            tree: None,
            fidelity: if field_type == 58 {
                Some("saved_embedded_object_preview_object_semantics_unresolved")
            } else {
                (field_type != 88).then_some("saved_field_result_not_recalculated")
            },
            source_cp: [start_cp, end],
            result_cp: [start_cp + separator + 1, end - 1],
            instruction,
            end_flags,
            marker_evidence: Vec::new(),
            navigation_data,
        })
    }
    /// Source ranges for a saved preview; object internals remain opaque.
    pub fn embedded_preview_source(&self) -> Option<([usize; 2], usize, usize)> {
        (self.field_type == 58).then_some((
            self.source_cp,
            self.result_cp[0] - 1,
            self.result_cp[0],
        ))
    }
    pub fn has_special_placeholder(&self) -> bool {
        !self.placeholder_evidence.is_empty()
    }
    fn is_marker(&self, cp: usize) -> bool {
        if let Some(tree) = &self.tree {
            return tree.marker(cp);
        }
        if self.generated().is_some() {
            return cp == self.source_cp[0]
                || cp + 1 == self.source_cp[1]
                || (self.end_flags & 0x80 != 0 && cp + 2 == self.source_cp[1])
                || self
                    .navigation_data
                    .as_ref()
                    .is_some_and(|d| d.source_cp == cp);
        }
        [
            self.source_cp[0],
            self.result_cp[0] - 1,
            self.source_cp[1] - 1,
        ]
        .contains(&cp)
            || self
                .navigation_data
                .as_ref()
                .is_some_and(|d| d.source_cp == cp)
    }
    fn data_at(&self, cp: usize) -> Option<&data::DataEvidence> {
        self.navigation_data
            .as_ref()
            .filter(|d| d.source_cp == cp)
            .or_else(|| {
                self.tree.as_ref().and_then(|t| {
                    t.navigation_data
                        .get(t.navigation_data.partition_point(|d| d.source_cp < cp))
                        .filter(|d| d.source_cp == cp)
                })
            })
    }
    pub fn tree_suppressed_ranges(&self) -> Option<Vec<[usize; 2]>> {
        self.tree.as_ref().map(|t| {
            let first = t
                .suppressed_ranges
                .partition_point(|r| r[1] <= self.source_cp[0]);
            t.suppressed_ranges[first..]
                .iter()
                .take_while(|r| r[0] < self.source_cp[1])
                .map(|r| [r[0].max(self.source_cp[0]), r[1].min(self.source_cp[1])])
                .collect()
        })
    }
    /// Identifies an inspector-owned standalone decimal PAGE cache.
    pub fn is_page_number(&self) -> bool {
        self.field_type == 33 && self.tree.is_none() && self.generated().is_none()
    }
    /// Identifies a standalone NUMPAGES cache retained as literal saved text.
    pub fn is_saved_page_count(&self) -> bool {
        self.field_type == 26 && self.tree.is_none() && self.generated().is_none()
    }
    /// Locked PAGE caches retain their saved display rather than recalculating.
    pub fn page_number_recalculates(&self) -> bool {
        self.is_page_number() && self.end_flags & 0x10 == 0
    }
    pub fn shape_anchor_cp(&self) -> Option<usize> {
        (self.field_type == 95).then_some(self.result_cp[0])
    }
    pub fn unpainted_shape_picture_cp(&self) -> Option<usize> {
        self.navigation_data
            .as_ref()
            .filter(|d| d.shape_picture)
            .map(|d| d.source_cp)
    }
    pub fn generated(&self) -> Option<&GeneratedValue> {
        self.navigation_data
            .as_ref()
            .and_then(|d| d.generated.as_ref())
    }
    pub fn source_cp(&self) -> [usize; 2] {
        self.source_cp
    }
    /// Layout source interval: cached text, or the data marker when generated() is present.
    pub fn result_cp(&self) -> [usize; 2] {
        self.result_cp
    }
}

pub fn suppressed(fields: &[CachedHyperlink], cp: usize) -> bool {
    containing(fields, cp).is_some_and(|f| {
        f.tree.as_ref().map_or_else(
            || {
                cp < f.result_cp[0]
                    || cp >= f.result_cp[1]
                    || f.unpainted_shape_picture_cp() == Some(cp)
            },
            |t| t.suppressed(cp),
        )
    })
}
/// Audit text excludes drawing atoms whose paint and placement have their own owner.
pub fn audit_suppressed(fields: &[CachedHyperlink], cp: usize) -> bool {
    suppressed(fields, cp)
        || containing(fields, cp).is_some_and(|f| f.shape_anchor_cp() == Some(cp))
}
/// A cached field prefix can precede the first visible drawing atom in a paragraph.
pub fn initial_shape_anchor(paragraph: &super::PlainParagraph, cp: usize) -> bool {
    paragraph
        .cached_fields
        .iter()
        .any(|f| f.shape_anchor_cp() == Some(cp))
        && paragraph
            .runs
            .iter()
            .take_while(|r| r.source_cp[0] < cp)
            .all(|r| {
                r.source_cp[1] <= cp
                    && (r.source_cp[0]..r.source_cp[1])
                        .all(|at| suppressed(&paragraph.cached_fields, at))
            })
        && paragraph
            .runs
            .iter()
            .any(|r| r.source_cp == [cp, cp + 1] && r.text == "\u{8}")
}
pub fn generated_at(fields: &[CachedHyperlink], cp: usize) -> Option<&GeneratedValue> {
    containing(fields, cp)
        .filter(|f| f.result_cp[0] == cp)
        .and_then(|f| f.generated())
}
fn containing(fields: &[CachedHyperlink], cp: usize) -> Option<&CachedHyperlink> {
    fields
        .get(fields.partition_point(|f| f.source_cp[1] <= cp))
        .filter(|f| f.source_cp[0] <= cp)
}
pub(super) fn marker(fields: &[CachedHyperlink], cp: usize) -> bool {
    containing(fields, cp).is_some_and(|f| f.is_marker(cp))
}
pub(super) fn next_boundary(fields: &[CachedHyperlink], cp: usize, end: usize) -> usize {
    let i = fields.partition_point(|f| f.source_cp[1] <= cp);
    fields.get(i).map_or(end, |f| {
        if let Some(tree) = &f.tree {
            return tree.boundary(cp, end).min(f.source_cp[1]);
        }
        [
            f.source_cp[0],
            f.source_cp[0] + 1,
            f.result_cp[0] - 1,
            f.result_cp[0],
            f.result_cp[1],
            f.source_cp[1],
        ]
        .into_iter()
        .chain(
            f.generated()
                .into_iter()
                .flat_map(|_| [f.source_cp[1] - 2, f.source_cp[1] - 1]),
        )
        .chain(
            f.navigation_data
                .iter()
                .flat_map(|d| [d.source_cp, d.source_cp + 1]),
        )
        .filter(|n| *n > cp)
        .min()
        .unwrap_or(end)
        .min(end)
    })
}
fn qualified_instruction(
    text: &str,
    start: usize,
    data: Option<&data::DataEvidence>,
    kind: u8,
) -> bool {
    if kind == 95 {
        let words: Vec<_> = text.split_ascii_whitespace().collect();
        return data.is_some_and(|d| d.shape_picture)
            && (words.len() == 1 && words[0].eq_ignore_ascii_case("SHAPE")
                || words.len() == 3
                    && words[0].eq_ignore_ascii_case("SHAPE")
                    && words[1] == "\\*"
                    && words[2].eq_ignore_ascii_case("MERGEFORMAT"));
    }
    if let Some(data) = data {
        let Some(prefix) = text.strip_suffix('\u{1}') else {
            return false;
        };
        if prefix.contains('\u{1}')
            || start.checked_add(prefix.encode_utf16().count()) != Some(data.source_cp)
        {
            return false;
        }
        match kind {
            88 => instruction_valid(prefix),
            70 => {
                prefix
                    .trim_matches([' ', '\t'])
                    .eq_ignore_ascii_case("FORMTEXT")
                    && data.form_text
            }
            _ => false,
        }
    } else {
        match kind {
            88 => instruction_valid(text),
            26 | 33 => page_instruction(text, kind),
            58 => embedded::instruction(text),
            15 | 16 | 29 | 31 | 39 | 67 | 85 => saved::instruction(text, kind),
            _ => false,
        }
    }
}

fn page_instruction(text: &str, kind: u8) -> bool {
    let mut words = text.split_ascii_whitespace();
    let name = if kind == 33 { "PAGE" } else { "NUMPAGES" };
    if !words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case(name))
    {
        return false;
    }
    let mut seen = 0u8;
    while let Some(switch) = words.next() {
        if switch != "\\*" {
            return false;
        }
        let flag = match words.next() {
            Some(value) if value.eq_ignore_ascii_case("Arabic") => 1,
            Some(value) if value.eq_ignore_ascii_case("MERGEFORMAT") => 2,
            _ => return false,
        };
        if seen & flag != 0 {
            return false;
        }
        seen |= flag;
    }
    true
}

// Hidden field text is permitted only for the owned, suppressed navigation marker.
pub(super) fn field_visibility_matches(
    fields: &[CachedHyperlink],
    start: usize,
    end: usize,
    hidden: Option<bool>,
) -> bool {
    hidden == Some(false)
        || (hidden == Some(true)
            && end.checked_sub(start) == Some(1)
            && containing(fields, start)
                .and_then(|f| f.data_at(start))
                .is_some())
}

pub(super) fn structural_modifier(
    fields: &[CachedHyperlink],
    cp: usize,
    p: &crate::office::doc::formatting::PropertyModifier,
) -> bool {
    if containing(fields, cp).is_some_and(|f| f.field_type == 58 && cp + 1 == f.result_cp[0])
        && matches!(p.sprm, 0x080a | 0x0856 | 0x6a03)
    {
        return true;
    }
    let data = containing(fields, cp).and_then(|f| f.data_at(cp)).is_some();
    (p.sprm == 0x0855 && p.operand.as_slice() == [1])
        || (p.sprm == 0x6a03
            && (p.operand.as_slice() == [0, 0, 0, 0] || data && p.operand.len() == 4))
        || (data && p.sprm == 0x0806 && matches!(p.operand.as_slice(), [0] | [1]))
        || (data && p.sprm == 0x0802 && p.toggle().is_ok_and(|v| v.is_some()))
}

// Literal arguments retain source spelling; escapes are validated without evaluation.
// Navigation switches change the link target or tooltip, not its cached display text.
fn argument(text: &str) -> Option<(&str, &str)> {
    if let Some(rest) = text.strip_prefix('"') {
        let mut escaped = false;
        for (i, c) in rest.char_indices() {
            if c.is_control() || i > 4096 {
                return None;
            }
            if escaped {
                if !matches!(c, '\\' | '"') {
                    return None;
                }
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                return Some((&rest[..i], &rest[i + 1..]));
            }
        }
        None
    } else {
        let end = text.find([' ', '\t']).unwrap_or(text.len());
        let value = &text[..end];
        (!value.is_empty()
            && value.len() <= 4096
            && value
                .chars()
                .all(|c| !c.is_control() && !matches!(c, '\\' | '"')))
        .then_some((value, &text[end..]))
    }
}
fn instruction_valid(text: &str) -> bool {
    let text = text.trim_matches([' ', '\t']);
    let Some((name, rest)) = text.split_once([' ', '\t']) else {
        return false;
    };
    if !name.eq_ignore_ascii_case("HYPERLINK") {
        return false;
    }
    let mut tail = rest.trim_matches([' ', '\t']);
    let mut destination = false;
    if !tail.starts_with('\\') {
        let Some((value, remaining)) = argument(tail) else {
            return false;
        };
        if !remaining.is_empty() && !remaining.starts_with([' ', '\t']) {
            return false;
        }
        destination = !value.is_empty();
        tail = remaining;
    }
    let mut seen = 0u8;
    while !tail.is_empty() {
        if !tail.starts_with([' ', '\t', '\\']) {
            return false;
        }
        tail = tail.trim_start_matches([' ', '\t']);
        if tail.is_empty() {
            break;
        }
        let Some(rest) = tail.strip_prefix('\\') else {
            return false;
        };
        let Some(switch) = rest.chars().next() else {
            return false;
        };
        let bit = match switch {
            'l' => 1,
            'o' => 2,
            't' => 4,
            'm' => 8,
            'n' => 16,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
        tail = &rest[switch.len_utf8()..];
        if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
            return false;
        }
        if bit <= 4 {
            let Some((value, remaining)) = argument(tail.trim_start_matches([' ', '\t'])) else {
                return false;
            };
            if !remaining.is_empty() && !remaining.starts_with([' ', '\t']) {
                return false;
            }
            if value.is_empty()
                || switch == 't' && !matches!(value, "_top" | "_self" | "_blank" | "_parent")
            {
                return false;
            }
            if switch == 'l' {
                destination = true;
            }
            tail = remaining;
        }
    }
    destination
}

pub(super) fn inspect(data: &[u8], body: &Story) -> Result<Vec<CachedHyperlink>> {
    inspect_story(data, body)
}

pub(super) fn inspect_story(data: &[u8], body: &Story) -> Result<Vec<CachedHyperlink>> {
    inspect_story_selected(data, body, &[])
}

fn inactive_contains(inactive: &[[usize; 2]], field: [usize; 2]) -> Result<bool> {
    if let Some(range) = inactive.iter().find(|r| r[0] < field[1] && field[0] < r[1]) {
        if range[0] <= field[0] && field[1] <= range[1] {
            return Ok(true);
        }
        return Err(Error::Invalid("field crosses inactive header boundary"));
    }
    Ok(false)
}

/// Skip only whole indexed fields inside independently proved inactive header slots.
/// Global field topology remains checked even when the corresponding slot is inactive.
pub(super) fn inspect_story_selected(
    data: &[u8],
    body: &Story,
    inactive: &[[usize; 2]],
) -> Result<Vec<CachedHyperlink>> {
    let end = body
        .start_cp
        .checked_add(body.utf16_units)
        .ok_or(Error::Limit("selected field story"))?;
    if inactive.len() > 6
        || inactive.windows(2).any(|w| w[0][1] > w[1][0])
        || inactive
            .iter()
            .any(|r| r[0] < body.start_cp || r[0] >= r[1] || r[1] > end)
        || (!inactive.is_empty() && body.kind != "headers")
    {
        return Err(Error::Invalid("inactive field ranges"));
    }

    if !body.text.chars().any(|c| matches!(c, '\u{13}'..='\u{15}')) {
        return Ok(Vec::new());
    }
    let inspection = crate::office::doc::field_inspection::inspect_fields(data)?;
    let table = inspection
        .stories
        .iter()
        .find(|s| {
            s.kind == body.kind && s.start_cp == body.start_cp && s.utf16_units == body.utf16_units
        })
        .and_then(|s| s.table.as_ref())
        .ok_or(Error::Unsupported("render cached field table"))?;
    if !table.topology_valid
        || !table.diagnostics.is_empty()
        || table.unindexed_marker_units != 0
        || table.ranges.len() > 4096
    {
        return Err(Error::Unsupported("render cached field topology"));
    }
    inspect_table_selected(data, body, table, inactive)
}
fn inspect_table(
    data: &[u8],
    body: &Story,
    table: &crate::office::doc::fields::FieldTable,
) -> Result<Vec<CachedHyperlink>> {
    inspect_table_selected(data, body, table, &[])
}
fn inspect_table_selected(
    data: &[u8],
    body: &Story,
    table: &crate::office::doc::fields::FieldTable,
    inactive: &[[usize; 2]],
) -> Result<Vec<CachedHyperlink>> {
    let units: Vec<u16> = body.text.encode_utf16().collect();
    if units.len() != body.utf16_units {
        return Err(Error::Invalid("cached field story units"));
    }
    let local = |cp: usize| {
        cp.checked_sub(body.start_cp)
            .filter(|value| *value <= units.len())
            .ok_or(Error::Invalid("cached field story CP"))
    };
    let mut out = Vec::new();
    let mut data_context = None;
    let mut tree_end = 0;
    let mut tree_budget = 8 * 1024 * 1024;
    let parents: std::collections::BTreeSet<_> = table
        .ranges
        .iter()
        .filter_map(|range| range.parent_begin_cp)
        .collect();
    let mut source_ranges: Vec<_> = table.ranges.iter().collect();
    source_ranges.sort_by_key(|r| r.source.start);
    for range in source_ranges {
        if inactive_contains(inactive, [range.source.start, range.source.end])?
            || range.source.start < tree_end
        {
            continue;
        }

        let result = range.result.as_ref();
        let begin = table
            .events
            .get(table.events.partition_point(|e| e.cp < range.source.start))
            .filter(|e| e.cp == range.source.start && e.kind == FieldCharacter::Begin)
            .ok_or(Error::Invalid("render field begin"))?;
        let end = table
            .events
            .get(
                table
                    .events
                    .partition_point(|e| e.cp + 1 < range.source.end),
            )
            .filter(|e| e.cp + 1 == range.source.end && e.kind == FieldCharacter::End)
            .ok_or(Error::Invalid("render field end"))?;
        if begin.metadata == 13 && range.parent_begin_cp.is_none() {
            let tree = tree::build(table, range, body, &units, &mut tree_budget, |cp| {
                if data_context.is_none() {
                    data_context = Some(data::Context::new(data)?);
                }
                data_context
                    .as_mut()
                    .ok_or(Error::Invalid("TOC data context"))?
                    .marker(cp)
            })?;
            let root = tree.nodes.first().ok_or(Error::Invalid("TOC root node"))?;
            tree_end = tree.source_cp[1];
            out.push(CachedHyperlink {
                en_space_placeholder: false,
                placeholder_evidence: Vec::new(),
                field_type: 13,
                fidelity: Some("saved_nested_toc_results_not_recalculated"),
                source_cp: tree.source_cp,
                result_cp: root.result_cp,
                instruction: root.instruction.clone(),
                end_flags: root.end_flags,
                marker_evidence: Vec::new(),
                navigation_data: None,
                tree: Some(std::sync::Arc::new(tree)),
            });
            continue;
        }
        if parents.contains(&range.source.start) {
            return Err(Error::Unsupported("render cached hyperlink semantics"));
        }
        let generated =
            matches!(begin.metadata, 71 | 83) && result.is_none_or(|r| r.start == r.end);
        if result.is_none() && !generated {
            return Err(Error::Unsupported("render field result absent"));
        }
        if range.parent_begin_cp.is_some()
            || (!generated
                && (!matches!(
                    begin.metadata,
                    15 | 16 | 26 | 29 | 31 | 33 | 39 | 58 | 67 | 70 | 85 | 88 | 95
                ) || end.metadata & !0x9c != 0
                    || end.metadata & 0x80 == 0
                    || result.is_none_or(|r| r.start >= r.end)))
        {
            return Err(Error::Unsupported("render cached hyperlink semantics"));
        }
        let text = String::from_utf16(
            units
                .get(local(range.source.start)?..local(range.source.end)?)
                .ok_or(Error::Invalid("cached field source range"))?,
        )
        .map_err(|_| Error::Invalid("render field UTF16"))?;
        let instruction = units
            .get(local(range.instruction.start)?..local(range.instruction.end)?)
            .ok_or(Error::Invalid("cached field instruction range"))?;
        let navigation_data = if begin.metadata == 95 {
            if body.kind != "body" {
                return Err(Error::Unsupported("SHAPE secondary story ownership"));
            }
            let result = result.ok_or(Error::Unsupported("SHAPE saved result absent"))?;
            if units.get(local(result.start)?..local(result.end)?) != Some(&[8, 1][..]) {
                return Err(Error::Unsupported("SHAPE saved result controls"));
            }
            if data_context.is_none() {
                data_context = Some(data::Context::new(data)?);
            }
            Some(
                data_context
                    .as_mut()
                    .unwrap()
                    .shape_picture(result.end - 1)?,
            )
        } else if instruction.contains(&1) {
            if instruction.last() != Some(&1)
                || instruction.iter().filter(|c| **c == 1).count() != 1
            {
                return Err(Error::Unsupported("hyperlink data instruction position"));
            }
            if data_context.is_none() {
                data_context = Some(data::Context::new(data)?);
            }
            Some(
                data_context
                    .as_mut()
                    .ok_or(Error::Invalid("hyperlink data context"))?
                    .marker_for_kind(range.instruction.end - 1, begin.metadata)?,
            )
        } else {
            None
        };
        let field = CachedHyperlink::from_owned_source(
            &text,
            range.source.start,
            begin.metadata,
            end.metadata,
            navigation_data,
        )?;
        if !generated && result.is_some_and(|r| field.result_cp != [r.start, r.end]) {
            return Err(Error::Invalid("render cached field indexed result"));
        }
        out.push(field);
    }
    out.sort_by_key(|f| f.source_cp[0]);
    if out
        .windows(2)
        .any(|w| w[0].source_cp[1] > w[1].source_cp[0])
    {
        return Err(Error::Unsupported("render nested cached hyperlink"));
    }
    Ok(out)
}

/// Bind saved INCLUDEPICTURE results to independently decoded embedded rasters.
pub(super) fn validate_picture_results(
    fields: &[CachedHyperlink],
    pictures: &std::collections::BTreeSet<usize>,
) -> Result<()> {
    for f in fields {
        if matches!(f.field_type, 58 | 67)
            && (f.result_cp[1] != f.result_cp[0] + 1 || !pictures.contains(&f.result_cp[0]))
        {
            return Err(Error::Unsupported(
                "saved picture field embedded preview ownership",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_shape_anchors(
    fields: &[CachedHyperlink],
    anchors: &std::collections::BTreeSet<usize>,
) -> Result<()> {
    for f in fields {
        if f.field_type == 95 && !anchors.contains(&f.result_cp[0]) {
            return Err(Error::Unsupported("SHAPE result drawing anchor ownership"));
        }
    }
    Ok(())
}

pub(super) fn for_paragraph(
    fields: &[CachedHyperlink],
    range: [usize; 2],
) -> Result<Vec<CachedHyperlink>> {
    let mut out = Vec::new();
    for f in fields
        .iter()
        .skip(fields.partition_point(|f| f.source_cp[1] <= range[0]))
        .take_while(|f| f.source_cp[0] < range[1])
    {
        if let Some(fragment) = f.paragraph_fragment(range)? {
            out.push(fragment);
        }
    }
    Ok(out)
}

pub(super) fn validate(paragraph: &super::PlainParagraph) -> Result<()> {
    if paragraph.cached_fields.is_empty() {
        return Ok(());
    }
    let text: Vec<u16> = paragraph
        .runs
        .iter()
        .flat_map(|r| r.text.encode_utf16())
        .collect();
    let origin = paragraph.source_cp[0];
    let mut previous = origin;
    for f in &paragraph.cached_fields {
        let [a, b] = f.source_cp;
        let [c, d] = f.result_cp;
        if let Some(tree) = &f.tree {
            if a < previous || a < origin || b > paragraph.source_cp[1] || a >= b {
                return Err(Error::Invalid("TOC paragraph fragment ownership"));
            }
            tree.validate_fragment(
                [a, b],
                text.get(a - origin..b - origin)
                    .ok_or(Error::Invalid("TOC paragraph text bounds"))?,
            )?;
            previous = b;
            continue;
        }
        if f.generated().is_some() {
            generated::validate(f, &text, origin, paragraph.source_cp[1], previous)?;
            previous = b;
            continue;
        }
        if a < previous
            || a < origin
            || b >= paragraph.source_cp[1]
            || !(a + 1 < c && c < d && d + 1 == b)
            || b - origin > text.len()
        {
            return Err(Error::Invalid("render cached field ownership"));
        }
        if text[a - origin] != 19
            || text[c - 1 - origin] != 20
            || text[d - origin] != 21
            || String::from_utf16(&text[a + 1 - origin..c - 1 - origin])
                .ok()
                .as_deref()
                != Some(&f.instruction)
            || !qualified_instruction(
                &f.instruction,
                f.source_cp[0] + 1,
                f.navigation_data.as_ref(),
                f.field_type,
            )
        {
            return Err(Error::Invalid("render cached field source envelope"));
        }
        if f.field_type == 58 {
            let marker = f
                .marker_evidence
                .iter()
                .find(|m| m.source_cp + 1 == f.result_cp[0])
                .ok_or(Error::Invalid("embedded separator evidence"))?;
            embedded::object_id(&marker.direct_modifiers)?;
        }
        previous = b;
    }
    for run in &paragraph.runs {
        let hidden = suppressed(&paragraph.cached_fields, run.source_cp[0]);
        if (run.source_cp[0]..run.source_cp[1])
            .any(|cp| suppressed(&paragraph.cached_fields, cp) != hidden)
        {
            return Err(Error::Invalid("render cached field run boundary"));
        }
    }
    if paragraph.runs.iter().any(|r| {
        r.properties.hidden
            || r.properties.bidi
            || r.properties.hint != 0
            || (r.properties.kerning_threshold_half_points != 0
                && !no_retained_kerning_pair(paragraph))
            || r.text.chars().any(|c| matches!(c, '\u{b}' | '\u{c}'))
    }) {
        return Err(Error::Unsupported("render cached field run context"));
    }
    Ok(())
}

// A single retained scalar has no within-paragraph kerning pair. Drawing atoms
// and suppressed field bytes retain separate source owners and do not form text.
fn no_retained_kerning_pair(paragraph: &super::PlainParagraph) -> bool {
    if paragraph
        .cached_fields
        .iter()
        .any(|f| f.generated().is_some())
    {
        return false;
    }
    let mut count = 0;
    for run in &paragraph.runs {
        let mut cp = run.source_cp[0];
        for ch in run.text.chars() {
            if !audit_suppressed(&paragraph.cached_fields, cp) && ch != '\r' {
                if ch.is_control() {
                    return false;
                }
                count += 1;
                if count > 1 {
                    return false;
                }
            }
            cp += ch.len_utf16();
        }
    }
    true
}

// The typed all-en-space result retains the raw zero pointer in its evidence.
// The displayed source characters are spaces rather than picture references.
pub(super) fn placeholder_structural_modifier(
    p: &crate::office::doc::formatting::PropertyModifier,
) -> bool {
    p.sprm == 0x0855 && p.toggle().is_ok() || p.sprm == 0x6a03 && p.operand == [0, 0, 0, 0]
}

pub(super) fn placeholder_matches(fields: &[CachedHyperlink], start: usize, end: usize) -> bool {
    start < end
        && containing(fields, start).is_some_and(|f| {
            f.en_space_placeholder && f.result_cp[0] <= start && end <= f.result_cp[1]
        })
}

pub(super) fn record_placeholder(
    fields: &mut [CachedHyperlink],
    range: [usize; 2],
    direct: &[crate::office::doc::formatting::PropertyModifier],
    work: &mut usize,
) -> Result<()> {
    if !placeholder_matches(fields, range[0], range[1]) {
        return Err(Error::Invalid("form placeholder source range"));
    }
    *work = work
        .checked_add(direct.iter().map(|p| p.operand.len() + 3).sum::<usize>() + 16)
        .filter(|w| *w <= 8 * 1024 * 1024)
        .ok_or(Error::Limit("form placeholder evidence"))?;
    let index = fields.partition_point(|f| f.source_cp[1] <= range[0]);
    fields[index]
        .placeholder_evidence
        .push(PlaceholderEvidence {
            source_cp: range,
            special: true,
            direct_modifiers: direct.to_vec(),
        });
    Ok(())
}

// One CHPX span can cover adjacent separator, picture and end-field controls.
// Binary searches restrict enumeration to actual owners, not every CP in a long span.
pub(super) fn special_with_picture_markers(
    fields: &[CachedHyperlink],
    pictures: &std::collections::BTreeSet<usize>,
    start: usize,
    end: usize,
    special: Option<bool>,
) -> bool {
    if special != Some(true) || start >= end {
        return false;
    }
    let mut owners: std::collections::BTreeSet<_> = pictures.range(start..end).copied().collect();
    for f in fields
        .iter()
        .skip(fields.partition_point(|f| f.source_cp[1] <= start))
        .take_while(|f| f.source_cp[0] < end)
    {
        if let Some(tree) = &f.tree {
            owners.extend(
                tree.marker_cps
                    .iter()
                    .skip(tree.marker_cps.partition_point(|cp| *cp < start))
                    .take_while(|cp| **cp < end)
                    .copied(),
            );
        } else {
            for cp in [
                Some(f.source_cp[0]),
                Some(f.result_cp[0] - 1),
                Some(f.source_cp[1] - 1),
                f.navigation_data.as_ref().map(|d| d.source_cp),
            ]
            .into_iter()
            .flatten()
            .filter(|cp| start <= *cp && *cp < end)
            {
                if f.is_marker(cp) {
                    owners.insert(cp);
                }
            }
        }
    }
    end.checked_sub(start) == Some(owners.len())
}

pub(super) fn special_matches(
    fields: &[CachedHyperlink],
    start: usize,
    end: usize,
    special: Option<bool>,
) -> bool {
    let any = (start..end).any(|cp| marker(fields, cp));
    let all = (start..end).all(|cp| marker(fields, cp));
    any == all && special == Some(all)
        || special == Some(true) && placeholder_matches(fields, start, end)
}

pub(super) fn record_marker(
    fields: &mut [CachedHyperlink],
    cp: usize,
    direct: &[crate::office::doc::formatting::PropertyModifier],
    work: &mut usize,
) -> Result<()> {
    let index = fields.partition_point(|f| f.source_cp[1] <= cp);
    let field = fields
        .get_mut(index)
        .ok_or(Error::Invalid("render field marker owner"))?;
    if field.marker_evidence.len()
        >= field
            .tree
            .as_ref()
            .map_or(3 + usize::from(field.navigation_data.is_some()), |t| {
                t.marker_cps.len()
            })
        || !field.is_marker(cp)
    {
        return Err(Error::Invalid("render field marker evidence"));
    }
    *work = work
        .checked_add(direct.iter().map(|p| p.operand.len() + 3).sum::<usize>() + 1)
        .filter(|n| *n <= 8 * 1024 * 1024)
        .ok_or(Error::Limit("render field marker evidence"))?;
    if field.field_type == 58 && cp + 1 == field.result_cp[0] {
        embedded::object_id(direct)?;
    }
    field.marker_evidence.push(MarkerEvidence {
        source_cp: cp,
        direct_modifiers: direct.to_vec(),
    });
    Ok(())
}

pub(super) fn charge_evidence(fields: &[CachedHyperlink], work: &mut usize) -> Result<()> {
    for field in fields {
        if let Some(tree) = field
            .tree
            .as_ref()
            .filter(|t| field.source_cp[0] == t.source_cp[0])
        {
            *work = work
                .checked_add(
                    tree.raw.len().saturating_mul(4)
                        + tree
                            .navigation_data
                            .iter()
                            .map(|d| d.raw_record.len())
                            .sum::<usize>(),
                )
                .filter(|n| *n <= 8 * 1024 * 1024)
                .ok_or(Error::Limit("TOC retained source evidence"))?;
        }
        *work = work
            .checked_add(
                field
                    .navigation_data
                    .as_ref()
                    .map_or(0, |d| d.raw_record.len()),
            )
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or(Error::Limit("render cached navigation data"))?;
        *work = work
            .checked_add(field.instruction.len() + 1)
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or(Error::Limit("render cached field evidence"))?;
        for marker in &field.marker_evidence {
            for p in &marker.direct_modifiers {
                *work = work
                    .checked_add(p.operand.len() + 3)
                    .filter(|n| *n <= 8 * 1024 * 1024)
                    .ok_or(Error::Limit("render cached field evidence"))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
