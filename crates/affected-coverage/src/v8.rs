//! Raw V8 coverage, as Node writes it to `NODE_V8_COVERAGE`: one file per process, with
//! execution counts for nested byte ranges of every script the process loaded.
//!
//! Each process answers for the probes of each source file it ran. Probes are placed by
//! [`crate::syntax`], so ranges from different processes never have to be merged: only the
//! counts they give at the same probes are summed.

use std::borrow::Cow;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::evidence::{self, EvidenceMap, Slots};
use crate::paths::{Resolver, from_url};
use crate::scope::Scope;
use crate::source::{Source, Sources};
use crate::sourcemap::SourceMap;
use crate::syntax::Syntax;
use crate::text::{NONE, to_u32, utf16_len};

pub(crate) const CHANGED: &str =
    "what ran is not the file as it is now: it changed since, or ran compiled without a source map";
pub(crate) const EDITED: &str = "the file was edited after coverage was recorded";
pub(crate) const RECOMPILE: &str = "the file changed after it was compiled";

/// Node appends `//# sourceURL=<url>` to TypeScript it strips types from, so the script V8
/// saw runs this far past the file plus its URL.
const STRIPPED_SUFFIX_SLACK: u32 = 64;

#[derive(Deserialize)]
struct Dump<'a> {
    #[serde(borrow, default)]
    result: Vec<Script<'a>>,
    #[serde(borrow, default, rename = "source-map-cache")]
    maps: Option<FxHashMap<Cow<'a, str>, MapEntry<'a>>>,
}

#[derive(Deserialize)]
struct Script<'a> {
    #[serde(borrow)]
    url: Cow<'a, str>,
    #[serde(borrow)]
    functions: &'a RawValue,
}

#[derive(Deserialize)]
struct MapEntry<'a> {
    #[serde(default, rename = "lineLengths")]
    line_lengths: Option<Vec<u32>>,
    #[serde(borrow, default)]
    data: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Function {
    ranges: Vec<Range>,
}

#[derive(Deserialize, Clone, Copy)]
struct Range {
    #[serde(rename = "startOffset")]
    start: u32,
    #[serde(rename = "endOffset")]
    end: u32,
    count: u64,
}

/// The ranges of one script flattened: `(offset, count)` holds from each offset to the next.
struct Segments(Vec<(u32, Option<u64>)>);

impl Segments {
    fn new(functions: &[Function]) -> Self {
        let mut ranges: Vec<Range> = functions
            .iter()
            .flat_map(|function| &function.ranges)
            .filter(|range| range.start < range.end)
            .copied()
            .collect();
        // Outer before inner; V8 lists a function before what it contains, which settles ties.
        ranges.sort_by_key(|range| (range.start, std::cmp::Reverse(range.end)));
        let mut segments: Vec<(u32, Option<u64>)> = Vec::with_capacity(ranges.len() * 2);
        let mut open: Vec<(u32, u64)> = Vec::new();
        let mut mark = |offset: u32, count: Option<u64>| match segments.last_mut() {
            Some(last) if last.0 == offset => last.1 = count,
            Some(last) if last.1 == count => {}
            _ => segments.push((offset, count)),
        };
        for range in ranges {
            while let Some(top) = open.last().copied()
                && top.0 <= range.start
            {
                open.pop();
                mark(top.0, open.last().map(|outer| outer.1));
            }
            // Ranges nest; one that does not is cut to what contains it.
            let end = open.last().map_or(range.end, |outer| outer.0.min(range.end));
            if range.start < end {
                open.push((end, range.count));
                mark(range.start, Some(range.count));
            }
        }
        while let Some(top) = open.pop() {
            mark(top.0, open.last().map(|outer| outer.1));
        }
        Self(segments)
    }

    /// How often the innermost range holding `offset` ran, or `None` outside every range.
    fn at(&self, offset: u32) -> Option<u64> {
        let after = self.0.partition_point(|segment| segment.0 <= offset);
        self.0.get(after.checked_sub(1)?)?.1
    }
}

/// One source file a script answers for.
struct Target {
    path: PathBuf,
    source: Arc<Source>,
    /// Where each probe landed in the generated script, or `None` when the script is the file.
    offsets: Option<Vec<u32>>,
    stale: Option<&'static str>,
}

type PlanCell = Arc<OnceLock<Arc<Vec<Target>>>>;

pub(crate) struct Context<'a> {
    pub resolver: &'a Resolver,
    pub sources: &'a Sources,
    pub scope: &'a Scope,
}

#[derive(Default)]
pub(crate) struct Ingested {
    pub evidence: EvidenceMap,
    pub warnings: Vec<String>,
}

impl Ingested {
    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.evidence = evidence::merge(self.evidence, other.evidence);
        self.warnings.extend(other.warnings);
        self
    }

    /// Dates what was read by when `report` was written.
    pub(crate) fn recorded_in(mut self, report: &Path) -> Self {
        let recorded = fs::metadata(report).and_then(|metadata| metadata.modified()).ok();
        for evidence in self.evidence.values_mut() {
            evidence.recorded = recorded;
        }
        self
    }
}

pub(crate) struct V8<'a> {
    context: &'a Context<'a>,
    /// Scripts are the same in every process that loads them: what they answer for is worked out once.
    plans: Mutex<FxHashMap<(String, u64), PlanCell>>,
}

impl<'a> V8<'a> {
    pub(crate) fn new(context: &'a Context<'a>) -> Self {
        Self { context, plans: Mutex::default() }
    }

    pub(crate) fn ingest(&self, files: &[PathBuf]) -> Ingested {
        files.par_iter().map(|file| self.file(file).recorded_in(file)).reduce(Ingested::default, Ingested::merge)
    }

    fn file(&self, file: &Path) -> Ingested {
        let failed = |message: String| Ingested { warnings: vec![message], ..Ingested::default() };
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) => return failed(format!("{}: {error}", file.display())),
        };
        // Node writes `{"result": […]}`; browser tools save the array itself.
        let dump = if text.trim_start().starts_with('[') {
            serde_json::from_str(&text).map(|result| Dump { result, maps: None })
        } else {
            serde_json::from_str::<Dump<'_>>(&text)
        };
        let dump = match dump {
            Ok(dump) => dump,
            Err(error) => return failed(format!("{}: not V8 coverage: {error}", file.display())),
        };
        // Node keys a map by the script's `file:` URL, and on Windows names a CommonJS script by its path.
        let by_path: FxHashMap<String, &MapEntry<'_>> =
            dump.maps.iter().flatten().filter_map(|(url, entry)| Some((path_key(&from_url(url)?), entry))).collect();
        let evidence = dump
            .result
            .par_iter()
            .fold(EvidenceMap::default, |mut evidence, script| {
                self.script(script, &by_path, &mut evidence);
                evidence
            })
            .reduce(EvidenceMap::default, evidence::merge);
        Ingested { evidence, warnings: Vec::new() }
    }

    fn script(&self, script: &Script<'_>, maps: &FxHashMap<String, &MapEntry<'_>>, evidence: &mut EvidenceMap) {
        let Some(path) = from_url(&script.url).filter(|path| path.is_absolute()) else { return };
        let entry = maps.get(&path_key(&path)).copied();
        let targets = self.plan(&script.url, &path, entry);
        if targets.is_empty() {
            return;
        }
        let Ok(functions) = serde_json::from_str::<Vec<Function>>(script.functions.get()) else { return };
        let segments = Segments::new(&functions);
        for target in targets.iter() {
            let syntax = &target.source.syntax;
            let found = evidence.entry(target.path.clone()).or_default();
            let stale = target.stale.or_else(|| {
                (target.offsets.is_none() && !aligned(&functions, syntax, utf16_len(&script.url))).then_some(CHANGED)
            });
            if let Some(stale) = stale {
                found.stale = Some(stale);
                continue;
            }
            let slots = found.slots.get_or_insert_with(|| Slots::new(syntax.slots));
            for (at, probe) in syntax.probes.iter().enumerate() {
                let offset = match &target.offsets {
                    Some(offsets) => offsets.get(at).copied().unwrap_or(NONE),
                    None => probe.offset16,
                };
                if offset != NONE
                    && let Some(count) = segments.at(offset)
                {
                    slots.add(probe.slot, count);
                }
            }
        }
    }

    fn plan(&self, url: &str, path: &Path, entry: Option<&MapEntry<'_>>) -> Arc<Vec<Target>> {
        let data = entry.and_then(|entry| entry.data).map(RawValue::get);
        let mut hasher = FxHasher::default();
        data.hash(&mut hasher);
        let cell = {
            let mut plans = self.plans.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(plans.entry((url.to_owned(), hasher.finish())).or_default())
        };
        Arc::clone(cell.get_or_init(|| {
            let map = data.and_then(SourceMap::parse);
            Arc::new(match (map, entry) {
                (Some(map), Some(entry)) => self.mapped(path, &map, entry.line_lengths.as_deref()),
                _ => self.direct(path).into_iter().collect(),
            })
        }))
    }

    /// The script is a file as it is on disk.
    fn direct(&self, path: &Path) -> Option<Target> {
        let (path, source) = self.measured(path, path.parent()?)?;
        Some(Target { path, source, offsets: None, stale: None })
    }

    /// The script was compiled from other files: each probe is looked up through the map.
    fn mapped(&self, path: &Path, map: &SourceMap, line_lengths: Option<&[u32]>) -> Vec<Target> {
        let Some(directory) = path.parent() else { return Vec::new() };
        let generated: Option<Vec<u16>> = fs::read_to_string(path).ok().map(|text| text.encode_utf16().collect());
        let breaks = |unit: &u16| matches!(*unit, 0x0A | 0x2028 | 0x2029);
        let (starts, generated) = match (line_lengths, generated) {
            (Some(lengths), generated) if !lengths.is_empty() => {
                let length = lengths.iter().fold(to_u32(lengths.len() - 1), |sum, length| sum.saturating_add(*length));
                // Only the text Node measured says what its positions point at.
                (line_starts(lengths.iter().copied()), generated.filter(|text| to_u32(text.len()) == length))
            }
            (_, Some(text)) => (line_starts(text.split(breaks).map(|line| to_u32(line.len()))), Some(text)),
            (_, None) => return Vec::new(),
        };
        // Bundlers map a token to the blank before it, which V8 counts with what came before.
        let token = |mut offset: u32| {
            let blank = |unit: &u16| matches!(*unit, 0x09 | 0x0A | 0x0D | 0x20);
            while generated.as_ref().and_then(|text| text.get(offset as usize)).is_some_and(blank) {
                offset += 1;
            }
            offset
        };
        let mut taken = FxHashSet::default();
        let mut targets = Vec::new();
        for (index, name) in map.sources.iter().enumerate() {
            let Some((path, source)) = source_path(name).and_then(|name| self.measured(&name, directory)) else {
                continue;
            };
            if !taken.insert(path.clone()) {
                continue;
            }
            let syntax = &source.syntax;
            let offsets = syntax
                .probes
                .iter()
                .map(|probe| {
                    let start = syntax.position16(&source.text, probe.offset);
                    let bound = syntax.position16(&source.text, probe.bound);
                    let (line, column) = map.generated(to_u32(index), start, bound)?;
                    starts.get(line as usize)?.checked_add(column).map(token)
                })
                .map(|offset| offset.unwrap_or(NONE))
                .collect();
            let compiled = map.contents.get(index).and_then(Option::as_deref);
            let stale = compiled.is_some_and(|compiled| !same_text(compiled, &source.text)).then_some(RECOMPILE);
            targets.push(Target { path, source, offsets: Some(offsets), stale });
        }
        targets
    }

    /// The source file `path` names, when it is one this run measures.
    fn measured(&self, path: &Path, base: &Path) -> Option<(PathBuf, Arc<Source>)> {
        let Context { resolver, sources, scope } = self.context;
        let path = resolver.resolve(path, base)?;
        if !scope.measures(&resolver.relative(&path)?) {
            return None;
        }
        let source = sources.get(&path)?;
        (source.syntax.parsed && !source.syntax.ignore_file).then_some((path, source))
    }
}

/// One spelling for a path however it was written: `D:\a\b.js` and `d:/a/b.js` are one file.
fn path_key(path: &Path) -> String {
    let key = path.to_string_lossy().replace('\\', "/");
    match key.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_uppercase() => {
            key.replacen(char::from(*letter), &char::from(letter.to_ascii_lowercase()).to_string(), 1)
        }
        _ => key,
    }
}

/// UTF-16 offsets of line starts, from line lengths that leave out the line break.
fn line_starts(lengths: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut next = 0_u32;
    lengths
        .map(|length| {
            let start = next;
            next = next.saturating_add(length).saturating_add(1);
            start
        })
        .collect()
}

/// The path a source map means by a source name, bundler schemes included.
fn source_path(name: &str) -> Option<PathBuf> {
    match name.split_once("://") {
        Some(("file", _)) | None => from_url(name),
        // `webpack://package/./src/a.ts`: the path follows the namespace.
        Some((_, rest)) => {
            let path = rest.split_once('/')?.1.split(['?', '#']).next()?;
            (!path.is_empty()).then(|| PathBuf::from(path))
        }
    }
}

fn same_text(left: &str, right: &str) -> bool {
    left == right || left.bytes().filter(|byte| *byte != b'\r').eq(right.bytes().filter(|byte| *byte != b'\r'))
}

/// Whether the script V8 ran is the file as it is now: the script ends where the file does
/// and functions end where the file's functions do.
fn aligned(functions: &[Function], syntax: &Syntax, url_length: u32) -> bool {
    let outer = |function: &&Function| function.ranges.first().is_some_and(|range| range.start == 0);
    let root =
        functions.iter().filter(outer).filter_map(|function| function.ranges.first()).map(|range| range.end).max();
    if root == Some(syntax.utf16_len) {
        return true;
    }
    let suffix = root.and_then(|root| root.checked_sub(syntax.utf16_len));
    if suffix.is_none_or(|suffix| suffix > url_length.saturating_add(STRIPPED_SUFFIX_SLACK)) {
        return false;
    }
    let ends = functions.iter().filter_map(|function| function.ranges.first()).filter(|range| range.start > 0);
    let (matching, total) = ends.fold((0_u32, 0_u32), |(matching, total), range| {
        (matching + u32::from(syntax.function_ends.binary_search(&range.end).is_ok()), total + 1)
    });
    matching.saturating_mul(10) >= total.saturating_mul(9)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Function, Range, Segments, from_url, line_starts, path_key, source_path};

    fn function(ranges: &[(u32, u32, u64)]) -> Function {
        Function { ranges: ranges.iter().map(|range| Range { start: range.0, end: range.1, count: range.2 }).collect() }
    }

    #[test]
    fn the_innermost_range_answers() {
        let segments = Segments::new(&[
            function(&[(0, 100, 1)]),
            function(&[(10, 50, 3), (20, 30, 0), (30, 40, 2)]),
            function(&[(60, 70, 0)]),
        ]);
        let counts: Vec<Option<u64>> =
            [0, 9, 10, 20, 29, 30, 40, 50, 65, 70, 99, 100].map(|at| segments.at(at)).to_vec();
        let expected = [1, 1, 3, 0, 0, 2, 3, 1, 0, 1, 1].map(Some);
        assert_eq!(counts.split_last(), Some((&None, expected.as_slice())));
    }

    #[test]
    fn equal_and_crossing_ranges_do_not_break_nesting() {
        let segments = Segments::new(&[function(&[(0, 10, 1)]), function(&[(0, 10, 5)]), function(&[(5, 20, 7)])]);
        assert_eq!([0, 5, 9, 10, 15].map(|at| segments.at(at)), [Some(5), Some(7), Some(7), None, None]);
    }

    #[test]
    fn line_starts_count_the_break() {
        assert_eq!(line_starts([3, 0, 5].into_iter()), [0, 4, 5]);
    }

    #[test]
    fn bundler_source_names_become_paths() {
        assert_eq!(source_path("webpack://app/./src/a.ts?1234").as_deref(), Some("./src/a.ts".as_ref()));
        assert_eq!(source_path("../src/a.ts").as_deref(), Some("../src/a.ts".as_ref()));
        assert_eq!(path_key(Path::new(r"D:\a\dist\lib.js")), path_key(&from_url("file:///d:/a/dist/lib.js").unwrap()));
        assert_eq!(source_path("file:///repo/src/a.ts").as_deref(), Some("/repo/src/a.ts".as_ref()));
        assert_eq!(source_path("webpack://app").as_deref(), None);
    }
}
