//! Source maps, read both ways: where a source position went, and where a generated one came from.

use std::borrow::Cow;

use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::text::{NONE, to_u32};

#[derive(Deserialize)]
struct Raw<'a> {
    #[serde(borrow, default)]
    sources: Vec<Option<Cow<'a, str>>>,
    #[serde(borrow, default, rename = "sourceRoot")]
    source_root: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "sourcesContent")]
    sources_content: Vec<Option<Cow<'a, str>>>,
    #[serde(borrow, default)]
    mappings: Cow<'a, str>,
    #[serde(default)]
    sections: Option<IgnoredAny>,
}

/// Lines are 0-based and columns count UTF-16 units, as the format does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mapping {
    pub generated: (u32, u32),
    pub source: u32,
    pub original: (u32, u32),
}

#[derive(Debug)]
pub(crate) struct SourceMap {
    /// Source names with `sourceRoot` applied.
    pub sources: Vec<String>,
    pub contents: Vec<Option<String>>,
    /// Sorted by generated position.
    mappings: Vec<Mapping>,
    /// Indexes into `mappings`, sorted by source then original position.
    by_source: Vec<u32>,
}

impl SourceMap {
    /// `None` for anything that is not a flat map with at least one mapping; indexed maps
    /// (`sections`) are not read.
    pub(crate) fn parse(json: &str) -> Option<Self> {
        let raw: Raw<'_> = serde_json::from_str(json).ok()?;
        if raw.sections.is_some() {
            return None;
        }
        let mut mappings = decode(&raw.mappings, to_u32(raw.sources.len()));
        if mappings.is_empty() {
            return None;
        }
        if !mappings.is_sorted_by_key(|mapping| mapping.generated) {
            mappings.sort_by_key(|mapping| mapping.generated);
        }
        let mut by_source: Vec<u32> = (0..to_u32(mappings.len())).collect();
        by_source.sort_by_key(|at| mappings.get(*at as usize).map(|mapping| (mapping.source, mapping.original)));
        let root = raw.source_root.as_deref().unwrap_or("");
        let sources = raw
            .sources
            .iter()
            .map(|source| {
                let source = source.as_deref().unwrap_or("");
                if root.is_empty() || source.starts_with('/') || source.contains("://") {
                    source.to_owned()
                } else {
                    format!("{}/{source}", root.trim_end_matches('/'))
                }
            })
            .collect();
        let contents = raw.sources_content.into_iter().map(|content| content.map(Cow::into_owned)).collect();
        Some(Self { sources, contents, mappings, by_source })
    }

    /// Where the code from `start` up to `bound` in `source` went: the first mapping in that
    /// span, else the nearest one before `start` on its line.
    pub(crate) fn generated(&self, source: u32, start: (u32, u32), bound: (u32, u32)) -> Option<(u32, u32)> {
        let key = |at: &u32| self.mappings.get(*at as usize).map(|mapping| (mapping.source, mapping.original));
        let after = self.by_source.partition_point(|at| key(at) < Some((source, start)));
        let mapping = |at: usize| self.by_source.get(at).and_then(|at| self.mappings.get(*at as usize));
        if let Some(found) = mapping(after)
            && found.source == source
            && found.original < bound
        {
            return Some(found.generated);
        }
        let before = mapping(after.checked_sub(1)?)?;
        (before.source == source && before.original.0 == start.0).then_some(before.generated)
    }

    /// Where the generated position came from: the nearest mapping at or before it on its line.
    pub(crate) fn original(&self, line: u32, column: u32) -> Option<&Mapping> {
        let after = self.mappings.partition_point(|mapping| mapping.generated <= (line, column));
        let mapping = self.mappings.get(after.checked_sub(1)?)?;
        (mapping.generated.0 == line).then_some(mapping)
    }
}

fn digit(byte: u8) -> Option<i64> {
    Some(i64::from(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    }))
}

/// Decodes `mappings`, keeping the segments that name a source.
fn decode(mappings: &str, sources: u32) -> Vec<Mapping> {
    let mut out = Vec::with_capacity(mappings.len() / 6);
    let (mut line, mut column, mut source, mut original_line, mut original_column) =
        (0_u32, 0_i64, 0_i64, 0_i64, 0_i64);
    let mut fields = [0_i64; 5];
    let mut count = 0_usize;
    let (mut value, mut shift) = (0_i64, 0_u32);
    let mut flush = |fields: &[i64; 5], count: usize, line: u32, column: &mut i64| {
        let [by_column, by_source, by_line, by_original_column, _] = *fields;
        if count == 0 {
            return;
        }
        *column += by_column;
        if count < 4 {
            return;
        }
        source += by_source;
        original_line += by_line;
        original_column += by_original_column;
        let narrow = |value: i64| u32::try_from(value).ok().filter(|value| *value != NONE);
        if let (Some(column), Some(source), Some(original_line), Some(original_column)) =
            (narrow(*column), narrow(source), narrow(original_line), narrow(original_column))
            && source < sources
        {
            out.push(Mapping { generated: (line, column), source, original: (original_line, original_column) });
        }
    };
    for byte in mappings.bytes() {
        match byte {
            b',' | b';' => {
                flush(&fields, count, line, &mut column);
                count = 0;
                (value, shift) = (0, 0);
                if byte == b';' {
                    line = line.saturating_add(1);
                    column = 0;
                }
            }
            byte => {
                let Some(digit) = digit(byte) else { continue };
                value |= (digit & 31).checked_shl(shift).unwrap_or(0);
                if digit & 32 == 0 {
                    let decoded = if value & 1 == 1 { -(value >> 1) } else { value >> 1 };
                    if let Some(field) = fields.get_mut(count) {
                        *field = decoded;
                    }
                    count += 1;
                    (value, shift) = (0, 0);
                } else {
                    shift = shift.saturating_add(5).min(60);
                }
            }
        }
    }
    flush(&fields, count, line, &mut column);
    out
}

#[cfg(test)]
mod tests {
    use super::SourceMap;

    /// Encodes lines of `[generated column, source, line, column]` segments.
    fn map(sources: &[&str], lines: &[&[[i64; 4]]]) -> String {
        const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut mappings = String::new();
        let mut last = [0_i64; 4];
        for (at, line) in lines.iter().enumerate() {
            if at > 0 {
                mappings.push(';');
            }
            last = [0, last[1], last[2], last[3]];
            for (at, segment) in line.iter().enumerate() {
                if at > 0 {
                    mappings.push(',');
                }
                for (field, value) in segment.iter().enumerate() {
                    let delta = value - last[field];
                    last[field] = *value;
                    let mut rest = if delta < 0 { (-delta << 1) | 1 } else { delta << 1 };
                    loop {
                        let digit = rest & 31;
                        rest >>= 5;
                        mappings
                            .push(char::from(DIGITS[usize::try_from(digit | if rest > 0 { 32 } else { 0 }).unwrap()]));
                        if rest == 0 {
                            break;
                        }
                    }
                }
            }
        }
        serde_json::json!({ "version": 3, "sources": sources, "mappings": mappings }).to_string()
    }

    #[test]
    fn positions_map_both_ways() {
        let json = map(&["a.ts", "b.ts"], &[&[], &[[0, 0, 0, 0], [6, 0, 0, 6]], &[[4, 0, 2, 2], [40, 1, 700, 3]]]);
        let map = SourceMap::parse(&json).expect("flat map");
        assert_eq!(map.sources, ["a.ts", "b.ts"]);
        assert_eq!(map.generated(0, (2, 2), (2, 16)), Some((2, 4)));
        assert_eq!(map.generated(1, (700, 0), (700, 9)), Some((2, 40)));
        let back = map.original(2, 39).expect("mapped");
        assert_eq!((back.source, back.original), (0, (2, 2)));
        assert!(map.original(0, 5).is_none());
    }

    #[test]
    fn a_span_with_no_mapping_falls_back_to_its_line_or_nothing() {
        let json = map(&["a.ts", "b.ts"], &[&[[0, 0, 0, 0], [6, 0, 0, 6]], &[[4, 0, 2, 2]]]);
        let map = SourceMap::parse(&json).expect("flat map");
        // Nothing starts inside columns 3..5 of line 2; the mapping at column 2 precedes them.
        assert_eq!(map.generated(0, (2, 3), (2, 5)), Some((1, 4)));
        // A span reaching the next mapped line takes its first mapping.
        assert_eq!(map.generated(0, (1, 0), (2, 9)), Some((1, 4)));
        assert_eq!(map.generated(0, (1, 0), (1, 9)), None);
        assert_eq!(map.generated(1, (0, 0), (0, 5)), None);
    }

    #[test]
    fn indexed_and_empty_maps_are_refused() {
        assert!(SourceMap::parse(r#"{"version":3,"sections":[]}"#).is_none());
        assert!(SourceMap::parse(r#"{"version":3,"sources":["a"],"mappings":""}"#).is_none());
        assert!(SourceMap::parse("not json").is_none());
    }
}
