//! Istanbul coverage objects: `coverage-final.json`, and the per-process files nyc keeps in
//! `.nyc_output`, which still point into compiled code and carry the map back.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::evidence::{Branch, Evidence, Positional};
use crate::lcov::locate;
use crate::sourcemap::SourceMap;
use crate::v8::{Context, Ingested};

#[derive(Deserialize, Default, Clone, Copy)]
struct Position {
    #[serde(default)]
    line: Option<u32>,
    #[serde(default, deserialize_with = "istanbul_column")]
    column: Option<u32>,
}

// v8-to-istanbul can report -1 for an unknown column at a mapped range boundary.
// Keep the line and its execution counts, as for a position with an omitted column.
fn istanbul_column<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<u32>, D::Error> {
    match Option::<i64>::deserialize(input)? {
        None | Some(-1) => Ok(None),
        Some(value) => u32::try_from(value).map(Some).map_err(serde::de::Error::custom),
    }
}

#[derive(Deserialize, Default, Clone, Copy)]
struct Location {
    #[serde(default)]
    start: Position,
    #[serde(default)]
    end: Position,
}

#[derive(Deserialize)]
struct FunctionMeta<'a> {
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
    #[serde(default)]
    decl: Option<Location>,
    #[serde(default)]
    loc: Option<Location>,
    #[serde(default)]
    line: Option<u32>,
}

#[derive(Deserialize)]
struct BranchMeta<'a> {
    #[serde(borrow, default, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(default)]
    loc: Option<Location>,
    #[serde(default)]
    line: Option<u32>,
}

#[derive(Deserialize)]
struct FileCoverage<'a> {
    #[serde(borrow, default)]
    path: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "statementMap")]
    statement_map: FxHashMap<Cow<'a, str>, Location>,
    #[serde(borrow, default)]
    s: FxHashMap<Cow<'a, str>, u64>,
    #[serde(borrow, default, rename = "fnMap")]
    function_map: FxHashMap<Cow<'a, str>, FunctionMeta<'a>>,
    #[serde(borrow, default)]
    f: FxHashMap<Cow<'a, str>, u64>,
    #[serde(borrow, default, rename = "branchMap")]
    branch_map: FxHashMap<Cow<'a, str>, BranchMeta<'a>>,
    #[serde(borrow, default)]
    b: FxHashMap<Cow<'a, str>, Vec<u64>>,
    #[serde(borrow, default, rename = "inputSourceMap")]
    input_source_map: Option<&'a RawValue>,
}

/// A source an entry is about, the directory its name is relative to, and its counts.
type Named = (String, PathBuf, Positional);

pub(crate) fn ingest(file: &Path, context: &Context<'_>) -> Ingested {
    let failed = |message: String| Ingested { warnings: vec![message], ..Ingested::default() };
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) => return failed(format!("{}: {error}", file.display())),
    };
    let entries: FxHashMap<Cow<'_, str>, &RawValue> = match serde_json::from_str(&text) {
        Ok(entries) => entries,
        Err(error) => return failed(format!("{}: not Istanbul coverage: {error}", file.display())),
    };
    let directory = file.parent().unwrap_or(Path::new("."));
    let entries: Vec<_> = entries.into_iter().collect();
    let entries: Vec<Result<Vec<Named>, String>> = entries
        .par_iter()
        .map(|(key, raw)| {
            let Ok(coverage) = serde_json::from_str::<FileCoverage<'_>>(raw.get()) else {
                return Err(format!("{}: '{key}' is not an Istanbul file entry", file.display()));
            };
            let name = coverage.path.as_deref().unwrap_or(key);
            Ok(read(&coverage, name)
                .into_iter()
                .map(|(name, positional)| {
                    let base =
                        Path::new(name.as_ref()).parent().filter(|parent| parent.is_absolute()).unwrap_or(directory);
                    let base = base.to_owned();
                    (name.into_owned(), base, positional)
                })
                .collect())
        })
        .collect();
    let mut ingested = Ingested::default();
    let mut records = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => records.extend(entry),
            Err(warning) => ingested.warnings.push(warning),
        }
    }
    // One report, one root: the files it names are found together.
    let names: Vec<(&str, &Path)> = records.iter().map(|(name, base, _)| (name.as_str(), base.as_path())).collect();
    let located = locate(&names, context);
    for ((_, _, positional), path) in records.into_iter().zip(located) {
        let Some(path) = path else { continue };
        let evidence = Evidence { positional: Some(positional), ..Evidence::default() };
        ingested.evidence.entry(path).or_default().merge(evidence);
    }
    ingested
}

/// Sends positions in compiled code back to where they came from.
struct Remap {
    map: SourceMap,
    /// Each source of the map as a path next to the compiled file.
    names: Vec<String>,
}

impl Remap {
    fn new(raw: &RawValue, compiled: &str) -> Option<Self> {
        let map = SourceMap::parse(raw.get())?;
        let directory = Path::new(compiled).parent().unwrap_or(Path::new(""));
        let names = map
            .sources
            .iter()
            .map(|source| match crate::paths::from_url(source) {
                Some(path) if path.is_absolute() => path.to_string_lossy().into_owned(),
                Some(path) => crate::paths::normalize(&directory.join(path)).to_string_lossy().into_owned(),
                None => source.clone(),
            })
            .collect();
        Some(Self { map, names })
    }

    /// The source and position of a 1-based line and 0-based column.
    fn position(&self, position: Position) -> Option<(u32, u32, u32)> {
        let mapping = self.map.original(position.line?.checked_sub(1)?, position.column.unwrap_or(0))?;
        Some((mapping.source, mapping.original.0 + 1, mapping.original.1))
    }
}

/// The evidence in one file entry, by the source file it is about.
fn read<'a>(coverage: &'a FileCoverage<'a>, name: &'a str) -> Vec<(Cow<'a, str>, Positional)> {
    let remap = coverage.input_source_map.and_then(|raw| Remap::new(raw, name));
    let mut files: Vec<Positional> = Vec::new();
    files.resize_with(remap.as_ref().map_or(1, |remap| remap.names.len()), Positional::default);
    // Where a location is, in the file it belongs to: source index, start, end.
    let place = |location: Location| -> Option<(usize, u32, u32, u32, u32)> {
        let Some(remap) = &remap else {
            let line = location.start.line.filter(|line| *line > 0)?;
            let end = location.end.line.unwrap_or(line).max(line);
            return Some((0, line, location.start.column.unwrap_or(0), end, location.end.column.unwrap_or(u32::MAX)));
        };
        let (source, line, column) = remap.position(location.start)?;
        // Compiled code that ends in another file, or before it starts, has no extent to keep.
        let end = remap.position(location.end).filter(|end| end.0 == source && (end.1, end.2) >= (line, column));
        let (_, end_line, end_column) = end.unwrap_or((source, line, u32::MAX));
        Some((source as usize, line, column, end_line, end_column))
    };

    for (id, location) in &coverage.statement_map {
        let hits = coverage.s.get(id).copied().unwrap_or(0);
        let Some((file, line, column, end_line, end_column)) = place(*location) else { continue };
        let Some(file) = files.get_mut(file) else { continue };
        // A line is as covered as its most-run statement.
        let total = file.lines.entry(line).or_default();
        *total = (*total).max(hits);
        let total = file.spans.entry((line, column, end_line, end_column)).or_default();
        *total = (*total).max(hits);
    }
    for (id, meta) in &coverage.function_map {
        let hits = coverage.f.get(id).copied().unwrap_or(0);
        let declared = meta.decl.or(meta.loc).unwrap_or(Location {
            start: Position { line: meta.line, column: Some(0) },
            end: Position { line: meta.line, column: None },
        });
        let Some((file, line, ..)) = place(declared) else { continue };
        let extent = meta.loc.and_then(place).filter(|extent| extent.0 == file);
        let Some(file) = files.get_mut(file) else { continue };
        let name = meta.name.as_deref().unwrap_or("(anonymous)");
        let total = file.functions.entry((line, name.into())).or_default();
        *total = total.saturating_add(hits);
        if let Some((_, line, column, end_line, end_column)) = extent {
            let total = file.spans.entry((line, column, end_line, end_column)).or_default();
            *total = (*total).max(hits);
        }
    }
    for (id, meta) in &coverage.branch_map {
        let location = meta.loc.unwrap_or(Location {
            start: Position { line: meta.line, column: Some(0) },
            end: Position { line: meta.line, column: None },
        });
        let Some((file, line, ..)) = place(location) else { continue };
        let Some(file) = files.get_mut(file) else { continue };
        let arms = coverage.b.get(id).cloned().unwrap_or_default();
        file.branches.insert((line, id.as_ref().into()), Branch { kind: meta.kind.as_deref().map(Into::into), arms });
    }

    match remap {
        None => files.into_iter().map(|file| (Cow::Borrowed(name), file)).collect(),
        Some(remap) => remap
            .names
            .into_iter()
            .zip(files)
            .filter(|(_, file)| !file.lines.is_empty() || !file.functions.is_empty())
            .map(|(name, file)| (Cow::Owned(name), file))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::{FileCoverage, read};

    #[test]
    fn statements_functions_and_branches_keep_their_own_maps() {
        let json = r#"{"path":"/repo/src/a.js",
            "statementMap":{"0":{"start":{"line":1,"column":0},"end":{"line":3,"column":1}},
                            "1":{"start":{"line":2,"column":2},"end":{"line":2,"column":12}},
                            "2":{"start":{"line":2,"column":14},"end":{"line":2,"column":20}}},
            "s":{"0":4,"1":0,"2":2},
            "fnMap":{"0":{"name":"f","decl":{"start":{"line":1,"column":9},"end":{"line":1,"column":10}},
                          "loc":{"start":{"line":1,"column":13},"end":{"line":3,"column":1}},"line":1}},
            "f":{"0":4},
            "branchMap":{"0":{"type":"if","loc":{"start":{"line":2,"column":2},"end":{"line":2,"column":12}},
                              "locations":[{"start":{"line":2,"column":2},"end":{}},{"start":{},"end":{}}]}},
            "b":{"0":[0,4]}}"#;
        let coverage: FileCoverage<'_> = serde_json::from_str(json).expect("istanbul entry");
        let files = read(&coverage, "/repo/src/a.js");
        let [(name, file)] = files.as_slice() else { panic!("one file") };
        assert_eq!(name, "/repo/src/a.js");
        assert_eq!((file.lines.get(&1), file.lines.get(&2), file.lines.len()), (Some(&4), Some(&2), 2));
        assert_eq!(file.functions.get(&(1, "f".into())), Some(&4));
        assert_eq!(file.branches.get(&(2, "0".into())).map(|branch| branch.arms.clone()), Some(vec![0, 4]));
        assert_eq!(file.spans.get(&(1, 13, 3, 1)), Some(&4));
    }
}
