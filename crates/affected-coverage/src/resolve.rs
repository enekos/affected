//! Reads evidence against the files it is about: which lines can run, which did, and what
//! that says about the lines a change touched.

use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::evidence::{Evidence, EvidenceMap, Positional, Slots};
use crate::git::Changes;
use crate::report::{BranchHits, DiffFile, DiffReport, FileReport, FunctionHits, LineHits, Unknown, ranges};
use crate::scope::is_source;
use crate::source::Source;
use crate::syntax::{ArmHits, Syntax};
use crate::text::{NONE, to_u32};
use crate::v8::{CHANGED, Context};

pub(crate) struct Plan<'a> {
    pub context: &'a Context<'a>,
    /// Files git knows, relative to the root.
    pub known: &'a [String],
    pub changes: Option<(&'a str, &'a Changes)>,
    /// Report files nothing loaded as uncovered.
    pub all: bool,
    pub allow_stale: bool,
}

pub(crate) struct Built {
    pub files: Vec<FileReport>,
    pub diff: Option<DiffReport>,
}

pub(crate) fn build(evidence: &EvidenceMap, plan: &Plan<'_>) -> Built {
    let mut entries: Vec<(&PathBuf, &Evidence)> = evidence.iter().collect();
    entries.sort_unstable_by_key(|entry| entry.0);
    let mut files: Vec<FileReport> =
        entries.par_iter().map(|(path, evidence)| measured(path, evidence, plan)).collect();

    let unloaded = Unloaded::new(entries.iter().map(|entry| entry.0.as_path()), plan);
    if plan.all {
        let reported: FxHashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
        let missing: Vec<&String> =
            plan.known.iter().filter(|file| !reported.contains(file.as_str()) && unloaded.expects(file)).collect();
        let missing: Vec<FileReport> = missing.par_iter().filter_map(|file| unloaded.report(file)).collect();
        files.extend(missing);
    }
    files.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    // Two names for one file, when a report named a file that could not be found.
    files.dedup_by(|next, kept| next.path == kept.path);

    let diff = plan.changes.map(|(base, changes)| diff(base, changes, &files, &unloaded, plan));
    Built { files, diff }
}

fn empty(path: String, lines: usize) -> FileReport {
    FileReport {
        path,
        lines: Vec::new(),
        functions: Vec::new(),
        branches: Vec::new(),
        partial: Vec::new(),
        stale: None,
        unloaded: false,
        attributed: vec![None; lines],
    }
}

fn measured(path: &Path, evidence: &Evidence, plan: &Plan<'_>) -> FileReport {
    let Context { resolver, sources, .. } = plan.context;
    let source = path.is_absolute().then(|| sources.get(path)).flatten();
    let syntax = source.as_deref().map(|source| &source.syntax);
    let mut report = empty(resolver.display(path), syntax.map_or(0, |syntax| syntax.lines.count() as usize));
    let mut placed = false;
    let mut stale = evidence.stale;
    if let (Some(slots), Some(syntax)) = (&evidence.slots, syntax) {
        from_slots(syntax, slots, &mut report);
        placed = true;
    }
    if let Some(positional) = &evidence.positional {
        let outdated = syntax.and_then(|syntax| outdated(positional, syntax)).filter(|_| !plan.allow_stale);
        match (outdated, placed) {
            (Some(reason), false) => stale = stale.or(Some(reason)),
            // Counts V8 placed on the file as it is now stand without the ones that cannot be.
            (Some(_), true) => {}
            (None, true) => add_positional(positional, &mut report),
            (None, false) => {
                from_positional(positional, source.as_deref(), &mut report);
                placed = true;
            }
        }
    }
    if !placed {
        report.stale = Some(stale.unwrap_or(CHANGED).to_owned());
    }
    report
}

/// The count that answers for a line V8 was probed on.
fn line_hits(syntax: &Syntax, slots: &Slots, started: &[Option<u64>], line: u32) -> Option<u64> {
    let at = line.checked_sub(1)? as usize;
    if let Some(hits) = started.get(at).copied().flatten() {
        return Some(hits);
    }
    if let Some(hits) = syntax.line_slot.get(at).and_then(|slot| slots.get(*slot)) {
        return Some(hits);
    }
    // Nothing was generated for the line itself: it runs when what it is part of does.
    let mut unit = syntax.owner_of(line);
    while let Some(owner) = unit {
        if let Some(hits) = slots.get(owner.slot) {
            return Some(hits);
        }
        unit = syntax.units.get(owner.parent as usize);
    }
    None
}

fn from_slots(syntax: &Syntax, slots: &Slots, report: &mut FileReport) {
    // A line is as covered as the most-run statement starting on it.
    let mut started: Vec<Option<u64>> = vec![None; syntax.lines.count() as usize];
    for unit in &syntax.units {
        if let (Some(hits), Some(line)) = (slots.get(unit.slot), started.get_mut(unit.line.saturating_sub(1) as usize))
        {
            *line = Some(line.map_or(hits, |most| most.max(hits)));
        }
    }
    for line in 1..=syntax.lines.count() {
        if !syntax.executable(line) {
            continue;
        }
        let Some(hits) = line_hits(syntax, slots, &started, line) else { continue };
        report.lines.push(LineHits { line, hits });
        if let Some(attributed) = report.attributed.get_mut(line as usize - 1) {
            *attributed = Some(hits);
        }
    }
    for function in syntax.functions.iter().filter(|function| function.line != NONE) {
        if let Some(hits) = slots.get(function.slot) {
            report.functions.push(FunctionHits { name: function.name.to_string(), line: function.line, hits });
        }
    }
    let covered = |line: u32| {
        report.attributed.get(line.saturating_sub(1) as usize).copied().flatten().is_some_and(|hits| hits > 0)
    };
    let mut partial = Vec::new();
    for branch in &syntax.branches {
        let arms: Option<Vec<u64>> = branch
            .arms
            .iter()
            .map(|arm| match arm.hits {
                ArmHits::Slot(slot) => slots.get(slot),
                ArmHits::Rest { whole, taken } => Some(slots.get(whole)?.saturating_sub(slots.get(taken)?)),
            })
            .collect();
        // An arm nothing was generated for leaves the branch unknowable.
        let Some(arms) = arms else { continue };
        partial.extend(
            branch
                .arms
                .iter()
                .zip(&arms)
                .filter(|(arm, hits)| **hits == 0 && covered(arm.line))
                .map(|(arm, _)| arm.line),
        );
        report.branches.push(BranchHits { line: branch.line, kind: branch.kind.name().to_owned(), arms });
    }
    partial.sort_unstable();
    partial.dedup();
    report.partial = partial;
}

/// Why a line report cannot be about the file as it is now.
fn outdated(positional: &Positional, syntax: &Syntax) -> Option<&'static str> {
    let count = syntax.lines.count();
    if positional.lines.keys().any(|line| *line > count) {
        return Some(CHANGED);
    }
    if dense(positional, syntax) {
        return None;
    }
    // Reports count lines that hold code. More than a few that do not means the lines moved.
    let codeless = positional.lines.keys().filter(|line| !syntax.has_code(**line)).count();
    (codeless * 10 > positional.lines.len()).then_some(CHANGED)
}

/// Whether the report counts every line rather than the ones that can run, as Node's own
/// reporter does.
fn dense(positional: &Positional, syntax: &Syntax) -> bool {
    if !syntax.parsed {
        return false;
    }
    let reported = positional.lines.len();
    if reported * 100 >= syntax.lines.count() as usize * 95 && reported > 0 {
        return true;
    }
    let code = (1..=syntax.lines.count()).filter(|line| syntax.has_code(*line)).count();
    let with_code = positional.lines.keys().filter(|line| syntax.has_code(**line)).count();
    let stray = positional.lines.keys().any(|line| syntax.has_code(*line) && !syntax.executable(*line));
    stray && with_code * 100 >= code * 95
}

fn from_positional(positional: &Positional, source: Option<&Source>, report: &mut FileReport) {
    let syntax = source.map(|source| &source.syntax);
    let dense = syntax.is_some_and(|syntax| dense(positional, syntax));
    let mut lines: Vec<LineHits> = positional
        .lines
        .iter()
        .filter(|(line, _)| match syntax {
            Some(syntax) if dense => syntax.executable(**line),
            Some(syntax) => syntax.has_code(**line),
            None => true,
        })
        .map(|(line, hits)| LineHits { line: *line, hits: *hits })
        .collect();
    lines.sort_unstable_by_key(|line| line.line);
    // Without the file the lines are all there is: a table as long as the last of them could be
    // as long as a report cares to claim.
    for line in lines.iter().filter(|_| source.is_some()) {
        if let Some(attributed) = report.attributed.get_mut(line.line as usize - 1) {
            *attributed = Some(line.hits);
        }
    }
    report.lines = lines;
    if let Some(source) = source.filter(|source| source.syntax.parsed) {
        fill(positional, source, &mut report.attributed);
    }

    let mut functions: Vec<FunctionHits> = positional
        .functions
        .iter()
        .map(|((line, name), hits)| FunctionHits { name: name.to_string(), line: *line, hits: *hits })
        .collect();
    functions.sort_unstable_by(|left, right| (left.line, &left.name).cmp(&(right.line, &right.name)));
    report.functions = functions;

    let mut branches: Vec<(&(u32, Box<str>), &crate::evidence::Branch)> = positional.branches.iter().collect();
    // Block ids are numbers in every tool that writes them; the text settles the rest.
    branches.sort_unstable_by_key(|(key, _)| (key.0, key.1.parse::<u64>().unwrap_or(u64::MAX), &key.1));
    let covered = |line: u32| report.hits(line).is_some_and(|hits| hits > 0);
    let mut partial: Vec<u32> = Vec::new();
    let mut hits = Vec::with_capacity(branches.len());
    for ((line, _), branch) in branches {
        if branch.arms.contains(&0) && covered(*line) {
            partial.push(*line);
        }
        let kind = branch.kind.as_deref().unwrap_or("branch").to_owned();
        hits.push(BranchHits { line: *line, kind, arms: branch.arms.clone() });
    }
    partial.dedup();
    report.branches.extend(hits);
    report.partial = partial;
}

/// Gives the lines a report is silent about the count of what they are part of: the
/// innermost reported span holding them, else the statement or function they continue.
fn fill(positional: &Positional, source: &Source, attributed: &mut [Option<u64>]) {
    let syntax = &source.syntax;
    // Start, end, count.
    type Extent = ((u32, u32), (u32, u32), u64);
    let mut spans: Vec<Extent> =
        positional.spans.iter().map(|(span, hits)| ((span.0, span.1), (span.2, span.3), *hits)).collect();
    spans.sort_unstable_by_key(|span| (span.0, std::cmp::Reverse(span.1)));
    let mut functions: FxHashMap<u32, u64> = FxHashMap::default();
    for ((line, _), hits) in &positional.functions {
        let most = functions.entry(*line).or_default();
        *most = (*most).max(*hits);
    }

    let mut next = 0;
    let mut open: Vec<((u32, u32), u64)> = Vec::new();
    for line in 1..=syntax.lines.count() {
        let at = line as usize - 1;
        let Some(code) = syntax.first_code.get(at).copied().filter(|code| *code != NONE) else { continue };
        if !syntax.executable(line) || attributed.get(at).copied().flatten().is_some() {
            continue;
        }
        let position = (line, syntax.position16(&source.text, code).1);
        while let Some(span) = spans.get(next).filter(|span| span.0 <= position) {
            while open.last().is_some_and(|top| top.0 <= span.0) {
                open.pop();
            }
            open.push((span.1, span.2));
            next += 1;
        }
        while open.last().is_some_and(|top| top.0 <= position) {
            open.pop();
        }
        let mut hits = open.last().map(|top| top.1);
        let mut unit = syntax.owner_of(line);
        while let (None, Some(owner)) = (hits, unit) {
            if owner.function != NONE {
                hits = functions.get(&owner.line).copied();
                break;
            }
            hits = positional.lines.get(&owner.line).copied();
            unit = syntax.units.get(owner.parent as usize);
        }
        if let (Some(hits), Some(attributed)) = (hits, attributed.get_mut(at)) {
            *attributed = Some(hits);
        }
    }
}

/// Adds what a line report counted to lines V8 already answered for.
fn add_positional(positional: &Positional, report: &mut FileReport) {
    for line in &mut report.lines {
        if let Some(hits) = positional.lines.get(&line.line) {
            line.hits = line.hits.saturating_add(*hits);
            if let Some(attributed) = report.attributed.get_mut(line.line as usize - 1) {
                *attributed = Some(line.hits);
            }
        }
    }
    let mut by_line: FxHashMap<u32, (u64, u32)> = FxHashMap::default();
    for ((line, _), hits) in &positional.functions {
        let entry = by_line.entry(*line).or_default();
        *entry = (entry.0.max(*hits), entry.1 + 1);
    }
    let mut starting: FxHashMap<u32, u32> = FxHashMap::default();
    report.functions.iter().for_each(|function| *starting.entry(function.line).or_default() += 1);
    for function in &mut report.functions {
        // Only where both agree there is one function on the line is it the same function.
        if let (Some((hits, 1)), Some(1)) = (by_line.get(&function.line), starting.get(&function.line)) {
            function.hits = function.hits.saturating_add(*hits);
        }
    }
    let lines = &report.lines;
    let covered = |line: u32| {
        lines
            .binary_search_by_key(&line, |hits| hits.line)
            .is_ok_and(|at| lines.get(at).is_some_and(|line| line.hits > 0))
    };
    report.partial.retain(|line| covered(*line));
}

/// Files no report mentions, and whether a report could have.
struct Unloaded<'a> {
    plan: &'a Plan<'a>,
    /// Packages some measured file belongs to.
    packages: FxHashSet<PathBuf>,
    extensions: FxHashSet<String>,
}

fn extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|extension| extension.to_str())
}

/// The nearest directory at or above `directory` with a `package.json`, else the root.
fn package(directory: &Path, root: &Path, found: &mut FxHashMap<PathBuf, PathBuf>) -> PathBuf {
    if let Some(package) = found.get(directory) {
        return package.clone();
    }
    let package = if directory == root || !directory.starts_with(root) || directory.join("package.json").is_file() {
        directory.to_owned()
    } else {
        directory.parent().map_or_else(|| directory.to_owned(), |parent| package(parent, root, found))
    };
    found.insert(directory.to_owned(), package.clone());
    package
}

impl<'a> Unloaded<'a> {
    fn new<'p>(measured: impl Iterator<Item = &'p Path>, plan: &'a Plan<'a>) -> Self {
        let root = &plan.context.resolver.root;
        let mut found = FxHashMap::default();
        let mut packages = FxHashSet::default();
        let mut extensions = FxHashSet::default();
        for path in measured.filter(|path| path.starts_with(root)) {
            if let Some(directory) = path.parent() {
                packages.insert(package(directory, root, &mut found));
            }
            extensions.extend(extension(path).map(str::to_owned));
        }
        Self { plan, packages, extensions }
    }

    /// Whether the reports would have counted `relative` had anything loaded it.
    fn expects(&self, relative: &str) -> bool {
        let Context { resolver, scope, .. } = self.plan.context;
        let path = resolver.root.join(relative);
        let near =
            |directory: &Path| self.packages.contains(&package(directory, &resolver.root, &mut FxHashMap::default()));
        is_source(&path)
            && extension(&path)
                .is_some_and(|extension| self.extensions.contains(extension) || self.extensions.is_empty())
            && scope.measures(relative)
            && path.parent().is_some_and(near)
    }

    /// Whether `relative` is the kind of file the reports are about, loaded or not.
    fn concerns(&self, relative: &str) -> bool {
        let path = Path::new(relative);
        let known = extension(path).is_some_and(|extension| self.extensions.contains(extension));
        (known || is_source(path)) && self.plan.context.scope.measures(relative)
    }

    fn source(&self, relative: &str) -> Option<std::sync::Arc<Source>> {
        let Context { resolver, sources, .. } = self.plan.context;
        sources.get(&resolver.root.join(relative)).filter(|source| source.syntax.parsed && !source.syntax.ignore_file)
    }

    /// `relative` with everything in it that can run counted as never run.
    fn report(&self, relative: &str) -> Option<FileReport> {
        let source = self.source(relative)?;
        let syntax = &source.syntax;
        let mut report = empty(relative.to_owned(), syntax.lines.count() as usize);
        report.unloaded = true;
        for line in (1..=syntax.lines.count()).filter(|line| syntax.executable(*line)) {
            report.lines.push(LineHits { line, hits: 0 });
            if let Some(attributed) = report.attributed.get_mut(line as usize - 1) {
                *attributed = Some(0);
            }
        }
        // A file of types alone has nothing to load.
        if report.lines.is_empty() {
            return None;
        }
        report.functions = syntax
            .functions
            .iter()
            .filter(|function| function.line != NONE)
            .map(|function| FunctionHits { name: function.name.to_string(), line: function.line, hits: 0 })
            .collect();
        report.branches = syntax
            .branches
            .iter()
            .map(|branch| BranchHits {
                line: branch.line,
                kind: branch.kind.name().to_owned(),
                arms: vec![0; branch.arms.len()],
            })
            .collect();
        Some(report)
    }
}

/// The changed lines of one file that can run, and whether they did.
fn changed(path: &str, hunks: &[(u32, u32)], file: &FileReport, partial: &[u32]) -> Option<DiffFile> {
    let mut out =
        DiffFile { path: path.to_owned(), covered: 0, uncovered: Vec::new(), partial: Vec::new(), unknown: None };
    let mut uncovered = Vec::new();
    let mut count = |line: u32, hits: Option<u64>| match hits {
        Some(0) => uncovered.push(line),
        Some(_) => {
            out.covered += 1;
            if partial.binary_search(&line).is_ok() {
                out.partial.push(line);
            }
        }
        None => {}
    };
    if file.attributed.is_empty() {
        // Only the lines the report counted: a hunk may run to the end of any file.
        let inside = |line: u32| hunks.iter().any(|(start, end)| (*start..=*end).contains(&line));
        file.lines.iter().filter(|line| inside(line.line)).for_each(|line| count(line.line, Some(line.hits)));
    } else {
        let last = to_u32(file.attributed.len());
        for (start, end) in hunks {
            for line in (*start).max(1)..=(*end).min(last) {
                count(line, file.hits(line));
            }
        }
    }
    uncovered.sort_unstable();
    uncovered.dedup();
    out.uncovered = ranges(uncovered.into_iter());
    out.partial.sort_unstable();
    out.partial.dedup();
    (out.covered > 0 || !out.uncovered.is_empty()).then_some(out)
}

fn diff(base: &str, changes: &Changes, files: &[FileReport], unloaded: &Unloaded<'_>, plan: &Plan<'_>) -> DiffReport {
    let by_path: FxHashMap<&str, &FileReport> = files.iter().map(|file| (file.path.as_str(), file)).collect();
    let mut paths: Vec<&String> = changes.keys().collect();
    paths.sort_unstable();
    let mut report = DiffReport {
        base: base.to_owned(),
        lines: crate::report::Counter::default(),
        files: Vec::new(),
        unmeasured: Vec::new(),
    };
    for path in paths {
        let Some(hunks) = changes.get(path) else { continue };
        let never_run = |unknown: Unknown| {
            let all = unloaded.report(path)?;
            let mut file = changed(path, hunks, &all, &[])?;
            file.unknown = Some(unknown);
            Some(file)
        };
        let file = match by_path.get(path.as_str()) {
            Some(file) if file.unloaded => changed(path, hunks, file, &[]).map(|mut changed| {
                changed.unknown = Some(Unknown::NeverLoaded);
                changed
            }),
            Some(file) if file.stale.is_none() => changed(path, hunks, file, &file.partial),
            // Counts for another version of the file say nothing about this one.
            Some(_) if plan.allow_stale => None,
            Some(_) => never_run(Unknown::Stale),
            None if unloaded.expects(path) => never_run(Unknown::NeverLoaded),
            None => {
                // A file of types alone was never going to be counted.
                let runs = !is_source(Path::new(path))
                    || unloaded.source(path).is_some_and(|source| !source.syntax.units.is_empty());
                if unloaded.concerns(path) && runs {
                    report.unmeasured.push(path.clone());
                }
                None
            }
        };
        if let Some(file) = file {
            let uncovered: u64 = file.uncovered.iter().map(|(start, end)| u64::from(end - start) + 1).sum();
            report.lines.covered += u64::from(file.covered);
            report.lines.total += u64::from(file.covered) + uncovered;
            report.files.push(file);
        }
    }
    let uncovered = |file: &DiffFile| file.uncovered.iter().map(|(start, end)| end - start + 1).sum::<u32>();
    report.files.sort_by(|left, right| uncovered(right).cmp(&uncovered(left)).then_with(|| left.path.cmp(&right.path)));
    report
}

#[cfg(test)]
mod tests {
    use super::{changed, empty};
    use crate::report::LineHits;

    #[test]
    fn a_file_that_is_not_here_is_held_to_the_lines_its_report_counted() {
        let mut file = empty("gone.js".to_owned(), 0);
        file.lines = vec![LineHits { line: 2, hits: 0 }, LineHits { line: 3_000_000_000, hits: 1 }];
        assert_eq!(file.hits(3_000_000_000), Some(1));
        assert_eq!(file.hits(5), None);
        let diff = changed("gone.js", &[(1, u32::MAX)], &file, &[]).expect("changed lines");
        assert_eq!((diff.covered, diff.uncovered), (1, vec![(2, 2)]));
    }
}
