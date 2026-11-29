//! Saved TOC trees retain nested instruction boundaries independently of display.
use super::*;
use crate::office::doc::fields::{FieldRange, FieldTable};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Node {
    pub field_type: u8,
    pub source_cp: [usize; 2],
    pub result_cp: [usize; 2],
    pub parent_begin_cp: Option<usize>,
    pub instruction: String,
    pub end_flags: u8,
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Tree {
    pub source_cp: [usize; 2],
    pub nodes: Vec<Node>,
    pub suppressed_ranges: Vec<[usize; 2]>,
    pub marker_cps: Vec<usize>,
    pub navigation_data: Vec<data::DataEvidence>,
    #[serde(skip)]
    pub raw: Vec<u16>,
}
impl Tree {
    pub fn suppressed(&self, cp: usize) -> bool {
        self.suppressed_ranges
            .get(self.suppressed_ranges.partition_point(|r| r[1] <= cp))
            .is_some_and(|r| r[0] <= cp)
    }
    pub fn marker(&self, cp: usize) -> bool {
        self.marker_cps.binary_search(&cp).is_ok()
    }
    pub fn boundary(&self, cp: usize, end: usize) -> usize {
        let intervals = self
            .suppressed_ranges
            .get(self.suppressed_ranges.partition_point(|r| r[1] <= cp));
        let next_interval = intervals.map_or(end, |r| if r[0] > cp { r[0] } else { r[1] });
        let i = self.marker_cps.partition_point(|v| *v < cp);
        let next_marker = self
            .marker_cps
            .get(i)
            .map_or(end, |v| if *v == cp { cp + 1 } else { *v });
        next_interval.min(next_marker).min(end)
    }
    pub fn validate_fragment(&self, range: [usize; 2], raw: &[u16]) -> Result<()> {
        let a = range[0]
            .checked_sub(self.source_cp[0])
            .ok_or(Error::Invalid("TOC fragment origin"))?;
        let b = range[1]
            .checked_sub(self.source_cp[0])
            .ok_or(Error::Invalid("TOC fragment terminal"))?;
        if self.raw.get(a..b) != Some(raw) {
            return Err(Error::Invalid("TOC fragment source text"));
        }
        Ok(())
    }
}

pub(super) fn build(
    table: &FieldTable,
    root: &FieldRange,
    story: &Story,
    units: &[u16],
    budget: &mut usize,
    mut navigation: impl FnMut(usize) -> Result<data::DataEvidence>,
) -> Result<Tree> {
    if story.kind != "body"
        || !table.topology_valid
        || !table.diagnostics.is_empty()
        || table.unindexed_marker_units != 0
        || table.ranges.len() > 4096
        || root.parent_begin_cp.is_some()
    {
        return Err(Error::Unsupported("TOC field topology"));
    }
    let local = |cp: usize| {
        cp.checked_sub(story.start_cp)
            .filter(|v| *v <= units.len())
            .ok_or(Error::Invalid("TOC story CP"))
    };
    let raw = units
        .get(local(root.source.start)?..local(root.source.end)?)
        .ok_or(Error::Invalid("TOC root source"))?;
    if raw.len() > 1024 * 1024 {
        return Err(Error::Limit("TOC source units"));
    }
    *budget = budget
        .checked_sub(raw.len().saturating_mul(4))
        .ok_or(Error::Limit("TOC source work"))?;
    let events: BTreeMap<_, _> = table.events.iter().map(|e| (e.cp, e)).collect();
    let mut ranges: Vec<_> = table
        .ranges
        .iter()
        .filter(|r| root.source.start <= r.source.start && r.source.end <= root.source.end)
        .collect();
    ranges.sort_by_key(|r| r.source.start);
    let mut nodes: Vec<Node> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut suppressed = Vec::new();
    let mut markers = Vec::new();
    let mut data = Vec::new();
    for range in ranges {
        while stack
            .last()
            .is_some_and(|i| nodes[*i].source_cp[1] <= range.source.start)
        {
            stack.pop();
        }
        let parent = stack.last().map(|i| &nodes[*i]);
        if range.parent_begin_cp != parent.map(|p| p.source_cp[0]) {
            return Err(Error::Invalid("TOC immediate parent ownership"));
        }
        if range.source.start >= range.source.end
            || range.instruction.start <= range.source.start
            || range.instruction.start > range.instruction.end
            || range.instruction.end >= range.source.end
        {
            return Err(Error::Invalid("TOC child source bounds"));
        }
        let result = range
            .result
            .as_ref()
            .filter(|r| r.start < r.end)
            .ok_or(Error::Unsupported("TOC saved result absent"))?;
        if result.start <= range.instruction.end || result.end >= range.source.end {
            return Err(Error::Invalid("TOC child result bounds"));
        }
        if parent.is_some_and(|p| {
            range.source.start < p.result_cp[0] || range.source.end > p.result_cp[1]
        }) {
            return Err(Error::Unsupported("TOC nested instruction field"));
        }
        let begin = events
            .get(&range.source.start)
            .filter(|e| e.kind == FieldCharacter::Begin)
            .ok_or(Error::Invalid("TOC begin event"))?;
        let end = events
            .get(&(range.source.end - 1))
            .filter(|e| e.kind == FieldCharacter::End)
            .ok_or(Error::Invalid("TOC end event"))?;
        if parent
            .is_some_and(|p| !matches!((p.field_type, begin.metadata), (13, 88 | 37) | (88, 37)))
        {
            return Err(Error::Unsupported("TOC descendant parent type"));
        }
        if end.metadata & 0x80 == 0
            || end.metadata & !0xdc != 0
            || (end.metadata & 0x40 != 0) != parent.is_some()
            || (parent.is_none() && begin.metadata != 13)
            || (parent.is_some() && !matches!(begin.metadata, 37 | 88))
        {
            return Err(Error::Unsupported("TOC cached descendant semantics"));
        }
        if range.instruction.start != range.source.start + 1
            || range.instruction.end + 1 != result.start
            || result.end + 1 != range.source.end
            || events
                .get(&range.instruction.end)
                .is_none_or(|e| e.kind != FieldCharacter::Separator)
        {
            return Err(Error::Invalid("TOC indexed envelope"));
        }
        let instruction = String::from_utf16(
            &units[local(range.instruction.start)?..local(range.instruction.end)?],
        )
        .map_err(|_| Error::Invalid("TOC instruction UTF16"))?;
        let literal = if let Some(prefix) = instruction.strip_suffix('\u{1}') {
            if begin.metadata == 13 || prefix.contains('\u{1}') {
                return Err(Error::Unsupported("TOC navigation marker position"));
            }
            data.push(navigation(range.instruction.end - 1)?);
            markers.push(range.instruction.end - 1);
            prefix
        } else {
            instruction.as_str()
        };
        if !instruction_valid(literal, begin.metadata) {
            return Err(Error::Unsupported("TOC cached instruction grammar"));
        }
        suppressed.push([range.source.start, result.start]);
        suppressed.push([result.end, range.source.end]);
        markers.extend([range.source.start, range.instruction.end, result.end]);
        nodes.push(Node {
            field_type: begin.metadata,
            source_cp: [range.source.start, range.source.end],
            result_cp: [result.start, result.end],
            parent_begin_cp: range.parent_begin_cp,
            instruction,
            end_flags: end.metadata,
        });
        stack.push(nodes.len() - 1);
        if stack.len() > 4 {
            return Err(Error::Limit("TOC nesting depth"));
        }
    }
    suppressed.sort_unstable();
    let mut merged: Vec<[usize; 2]> = Vec::new();
    for r in suppressed {
        if let Some(last) = merged.last_mut().filter(|last| r[0] <= last[1]) {
            last[1] = last[1].max(r[1]);
        } else {
            merged.push(r);
        }
    }
    markers.sort_unstable();
    if markers.windows(2).any(|p| p[0] == p[1]) {
        return Err(Error::Invalid("TOC duplicate marker"));
    }
    Ok(Tree {
        source_cp: [root.source.start, root.source.end],
        nodes,
        suppressed_ranges: merged,
        marker_cps: markers,
        navigation_data: data,
        raw: raw.to_vec(),
    })
}

fn instruction_valid(text: &str, kind: u8) -> bool {
    if kind == 88 {
        return super::instruction_valid(text);
    }
    let text = text.trim_matches([' ', '\t']);
    let Some((name, mut tail)) = text.split_once([' ', '\t']) else {
        return kind == 13 && text.eq_ignore_ascii_case("TOC");
    };
    if !name.eq_ignore_ascii_case(if kind == 13 { "TOC" } else { "PAGEREF" }) {
        return false;
    }
    tail = tail.trim_start_matches([' ', '\t']);
    if kind == 37 {
        let Some((bookmark, rest)) = argument(tail) else {
            return false;
        };
        if bookmark.is_empty()
            || !bookmark
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return false;
        }
        tail = rest;
    }
    let mut seen = std::collections::BTreeSet::new();
    while !tail.trim_matches([' ', '\t']).is_empty() {
        tail = tail.trim_start_matches([' ', '\t']);
        let Some(rest) = tail.strip_prefix('\\') else {
            return false;
        };
        let Some(switch) = rest.chars().next() else {
            return false;
        };
        if !seen.insert(switch) {
            return false;
        }
        tail = &rest[switch.len_utf8()..];
        if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
            return false;
        }
        let takes_arg = if kind == 13 {
            match switch {
                'h' | 'z' | 'u' => false,
                'o' | 't' | 'f' | 'c' | 'n' | 'p' | 'b' | '*' => true,
                _ => return false,
            }
        } else {
            match switch {
                'h' | 'p' => false,
                '*' => true,
                _ => return false,
            }
        };
        if takes_arg {
            let Some((value, rest)) = argument(tail.trim_start_matches([' ', '\t'])) else {
                return false;
            };
            if value.is_empty()
                || (switch == '*'
                    && !value.eq_ignore_ascii_case("MERGEFORMAT")
                    && !value.eq_ignore_ascii_case("Arabic"))
            {
                return false;
            }
            tail = rest;
        }
    }
    true
}

#[cfg(test)]
mod tests;
