//! lcov tracefiles: read as evidence, and written from a report.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::evidence::{Branch, Evidence, Positional};
use crate::report::FileReport;
use crate::v8::{Context, Ingested};

pub(crate) fn ingest(file: &Path, context: &Context<'_>) -> Ingested {
    let mut ingested = Ingested::default();
    let text = match fs::read(file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            ingested.warnings.push(format!("{}: {error}", file.display()));
            return ingested;
        }
    };
    let directory = file.parent().unwrap_or(Path::new("."));
    let records = parse(&text);
    let names: Vec<(&str, &Path)> = records.iter().map(|(name, _)| (name.as_str(), directory)).collect();
    let located = locate(&names, context);
    for ((_, positional), path) in records.into_iter().zip(located) {
        let Some(path) = path else { continue };
        let evidence = Evidence { positional: Some(positional), ..Evidence::default() };
        ingested.evidence.entry(path).or_default().merge(evidence);
    }
    ingested
}

/// The files the names in one report are about, each written relative to its directory: a file
/// that exists, else the name itself. `None` for a name that is not a path, or one the user's
/// filters leave out, found or not.
///
/// A report written on another machine names its files under that machine's checkout. The names
/// found by their tails give its root away, which places the rest, a file at the top of the
/// repository included, whose bare name alone would be a guess.
pub(crate) fn locate(names: &[(&str, &Path)], context: &Context<'_>) -> Vec<Option<PathBuf>> {
    let resolver = context.resolver;
    let read: Vec<Option<(PathBuf, Option<PathBuf>)>> = names
        .par_iter()
        .map(|(name, directory)| {
            let name = crate::paths::from_url(name)?;
            let found = resolver.resolve(&name, directory);
            Some((name, found))
        })
        .collect();
    let mut roots: Vec<PathBuf> =
        read.iter().flatten().filter_map(|(name, found)| resolver.root_of(name, found.as_deref()?)).collect();
    roots.sort_unstable();
    roots.dedup();
    read.into_iter()
        .map(|entry| {
            let (name, found) = entry?;
            match found.or_else(|| resolver.under(&name, &roots)) {
                Some(path) => {
                    let kept = resolver.relative(&path).is_none_or(|relative| context.scope.allows(&relative));
                    kept.then_some(path)
                }
                None => {
                    let shown = name
                        .is_absolute()
                        .then(|| resolver.relative(&crate::paths::normalize(&name)))
                        .flatten()
                        .unwrap_or_else(|| name.to_string_lossy().replace('\\', "/"));
                    context.scope.allows(shown.trim_start_matches("./")).then_some(name)
                }
            }
        })
        .collect()
}

/// One record per `SF:`; a file named twice gives two records.
pub(crate) fn parse(text: &str) -> Vec<(String, Positional)> {
    let mut records = Vec::new();
    let mut name: Option<&str> = None;
    let mut record = Positional::default();
    let mut declared: FxHashMap<&str, VecDeque<u32>> = FxHashMap::default();
    let mut called: Vec<(&str, u64)> = Vec::new();
    let mut arms: FxHashMap<(u32, &str), Vec<&str>> = FxHashMap::default();
    for line in text.lines() {
        let line = line.trim();
        if line == "end_of_record" {
            // FNDA identifies functions only by name. Node emits same-named functions
            // in declaration order, including a zero count for each uncalled function.
            for (function, hits) in called.drain(..) {
                if let Some(lines) = declared.get_mut(function) {
                    let line = if lines.len() > 1 { lines.pop_front() } else { lines.front().copied() };
                    if let Some(line) = line {
                        let total = record.functions.entry((line, function.into())).or_default();
                        *total = total.saturating_add(hits);
                    }
                }
            }
            declared.clear();
            arms.clear();
            if let Some(name) = name.take() {
                records.push((name.to_owned(), std::mem::take(&mut record)));
            }
            record = Positional::default();
            continue;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        match key {
            "SF" => name = Some(value),
            "DA" => {
                let mut fields = value.split(',');
                if let (Some(line), Some(hits)) = (number(fields.next()), count(fields.next())) {
                    let total = record.lines.entry(line).or_default();
                    *total = total.saturating_add(hits);
                }
            }
            "FN" => {
                // `FN:line,name` or, since lcov 2, `FN:line,end,name`.
                let Some((line, rest)) = value.split_once(',') else { continue };
                let name = match rest.split_once(',') {
                    Some((end, name)) if end.bytes().all(|byte| byte.is_ascii_digit()) => name,
                    _ => rest,
                };
                if let Some(line) = number(Some(line)) {
                    declared.entry(name).or_default().push_back(line);
                    record.functions.entry((line, name.into())).or_default();
                }
            }
            "FNDA" => {
                if let Some((hits, name)) = value.split_once(',')
                    && let Some(hits) = count(Some(hits))
                {
                    called.push((name, hits));
                }
            }
            "BRDA" => {
                let mut fields = value.splitn(4, ',');
                let (Some(line), Some(block), Some(arm), Some(taken)) =
                    (number(fields.next()), fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                // `-` marks an arm of a branch that was never reached.
                let hits = count(Some(taken)).unwrap_or(0);
                let seen = arms.entry((line, block)).or_default();
                let at = seen.iter().position(|seen| *seen == arm).unwrap_or_else(|| {
                    seen.push(arm);
                    seen.len() - 1
                });
                let branch: &mut Branch = record.branches.entry((line, block.into())).or_default();
                if branch.arms.len() <= at {
                    branch.arms.resize(at + 1, 0);
                }
                if let Some(total) = branch.arms.get_mut(at) {
                    *total = total.saturating_add(hits);
                }
            }
            _ => {}
        }
    }
    records
}

fn number(field: Option<&str>) -> Option<u32> {
    field?.trim().parse().ok().filter(|line| *line > 0)
}

/// A count: some tools write it as a decimal, and a negative one is a known gcov artefact.
fn count(field: Option<&str>) -> Option<u64> {
    let field = field?.trim();
    field.parse().ok().or_else(|| {
        let value = field.parse::<f64>().ok().filter(|value| value.is_finite())?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to the range of u64 first"
        )]
        Some(value.clamp(0.0, u64::MAX as f64) as u64)
    })
}

pub(crate) fn write(files: &[FileReport]) -> String {
    let mut out = String::new();
    for file in files {
        put!(out, "TN:\nSF:{}", file.path);
        for function in &file.functions {
            put!(out, "FN:{},{}", function.line, function.name);
        }
        for function in &file.functions {
            put!(out, "FNDA:{},{}", function.hits, function.name);
        }
        let called = file.functions.iter().filter(|function| function.hits > 0).count();
        put!(out, "FNF:{}\nFNH:{called}", file.functions.len());
        let (mut arms, mut taken) = (0_usize, 0_usize);
        for (block, branch) in file.branches.iter().enumerate() {
            for (arm, hits) in branch.arms.iter().enumerate() {
                put!(out, "BRDA:{},{block},{arm},{hits}", branch.line);
                arms += 1;
                taken += usize::from(*hits > 0);
            }
        }
        put!(out, "BRF:{arms}\nBRH:{taken}");
        for line in &file.lines {
            put!(out, "DA:{},{}", line.line, line.hits);
        }
        let covered = file.lines.iter().filter(|line| line.hits > 0).count();
        put!(out, "LF:{}\nLH:{covered}\nend_of_record", file.lines.len());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn repeated_function_names_keep_their_own_lines_and_call_counts() {
        let records = parse("SF:src/a.ts\nFN:2,run\nFN:4,run\nFN:6,unused\nFNDA:0,run\nFNDA:3,run\nend_of_record\n");
        let [(_, file)] = records.as_slice() else { panic!("expected one file") };
        assert_eq!(file.functions.get(&(2, "run".into())), Some(&0));
        assert_eq!(file.functions.get(&(4, "run".into())), Some(&3));
        assert_eq!(file.functions.get(&(6, "unused".into())), Some(&0));
    }

    #[test]
    fn records_sum_what_they_repeat() {
        let records = parse(
            "TN:\nSF:src/a.ts\nFN:1,3,f\nFN:5,g\nFNDA:2,f\nDA:1,2\nDA:2,0\nDA:2,3\nDA:x,1\n\
             BRDA:1,0,0,1\nBRDA:1,0,1,-\nBRDA:1,0,0,4\nLF:2\nLH:1\nend_of_record\n\
             SF:src/b.ts\r\nDA:1,1.0\r\nend_of_record\r\nSF:unfinished.ts\nDA:1,1\n",
        );
        let [(first, a), (second, b)] = records.as_slice() else { panic!("two records: {records:?}") };
        assert_eq!((first.as_str(), second.as_str()), ("src/a.ts", "src/b.ts"));
        assert_eq!((a.lines.get(&1), a.lines.get(&2)), (Some(&2), Some(&3)));
        assert_eq!(a.functions.get(&(1, "f".into())), Some(&2));
        assert_eq!(a.functions.get(&(5, "g".into())), Some(&0));
        assert_eq!(a.branches.get(&(1, "0".into())).map(|branch| branch.arms.clone()), Some(vec![5, 0]));
        assert_eq!(b.lines.get(&1), Some(&1));
    }
}
