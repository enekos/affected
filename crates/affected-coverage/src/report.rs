//! What was measured, and how it is shown.

use serde::Serialize;
use serde::ser::SerializeStruct;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counter {
    pub covered: u64,
    pub total: u64,
}

impl Counter {
    pub(crate) fn count(&mut self, covered: bool) {
        self.total += 1;
        self.covered += u64::from(covered);
    }

    pub(crate) fn add(&mut self, other: Self) {
        self.total += other.total;
        self.covered += other.covered;
    }

    /// `None` when there was nothing to cover.
    #[must_use]
    pub fn percent(self) -> Option<f64> {
        #[expect(clippy::cast_precision_loss, reason = "counts of lines are far below 2^52")]
        (self.total > 0).then_some(self.covered as f64 * 100.0 / self.total as f64)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub lines: Counter,
    pub functions: Counter,
    pub branches: Counter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineHits {
    pub line: u32,
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FunctionHits {
    pub name: String,
    pub line: u32,
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchHits {
    pub line: u32,
    /// `if`, `cond-expr`, `binary-expr`, `switch`, or what the report called it.
    pub kind: String,
    /// One count per path through the branch.
    pub arms: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReport {
    /// Relative to the repository root, with forward slashes.
    pub path: String,
    /// Executable lines in order.
    pub lines: Vec<LineHits>,
    pub functions: Vec<FunctionHits>,
    pub branches: Vec<BranchHits>,
    /// Covered lines with a branch arm that never ran.
    pub partial: Vec<u32>,
    /// Why the counts could not be placed on the file as it is now.
    pub stale: Option<String>,
    /// No report mentions the file: nothing loaded it.
    pub unloaded: bool,
    /// Per line, the count that answers for it; fuller than `lines` when a report only
    /// counts where statements start.
    pub(crate) attributed: Vec<Option<u64>>,
}

impl FileReport {
    #[must_use]
    pub fn totals(&self) -> Totals {
        let mut totals = Totals::default();
        self.lines.iter().for_each(|line| totals.lines.count(line.hits > 0));
        self.functions.iter().for_each(|function| totals.functions.count(function.hits > 0));
        self.branches.iter().flat_map(|branch| &branch.arms).for_each(|hits| totals.branches.count(*hits > 0));
        totals
    }

    /// The count that answers for `line`: from the per-line table when the file was read, else
    /// from the lines the report counted.
    pub(crate) fn hits(&self, line: u32) -> Option<u64> {
        if self.attributed.is_empty() {
            let at = self.lines.binary_search_by_key(&line, |hits| hits.line).ok()?;
            return self.lines.get(at).map(|hits| hits.hits);
        }
        self.attributed.get(line.checked_sub(1)? as usize).copied().flatten()
    }

    /// Uncovered lines as inclusive ranges.
    #[must_use]
    pub fn uncovered(&self) -> Vec<(u32, u32)> {
        ranges(self.lines.iter().filter(|line| line.hits == 0).map(|line| line.line))
    }
}

impl Serialize for FileReport {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let totals = self.totals();
        let uncalled: Vec<&FunctionHits> = self.functions.iter().filter(|function| function.hits == 0).collect();
        let mut out = serializer.serialize_struct("FileReport", 9)?;
        out.serialize_field("path", &self.path)?;
        out.serialize_field("lines", &totals.lines)?;
        out.serialize_field("functions", &totals.functions)?;
        out.serialize_field("branches", &totals.branches)?;
        out.serialize_field("uncovered", &self.uncovered())?;
        out.serialize_field("partial", &self.partial)?;
        out.serialize_field("uncalled", &uncalled)?;
        out.serialize_field("stale", &self.stale)?;
        out.serialize_field("unloaded", &self.unloaded)?;
        out.end()
    }
}

/// Collapses ascending lines into inclusive ranges.
pub(crate) fn ranges(lines: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for line in lines {
        match out.last_mut() {
            Some(last) if last.1.saturating_add(1) >= line => last.1 = last.1.max(line),
            _ => out.push((line, line)),
        }
    }
    out
}

/// Why a changed file counts as uncovered without line counts to show for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unknown {
    /// No process loaded the file.
    NeverLoaded,
    /// The file changed after the coverage was recorded.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub covered: u32,
    /// Changed lines that can run and did not, as inclusive ranges.
    pub uncovered: Vec<(u32, u32)>,
    /// Changed lines that ran with a branch arm that never did.
    pub partial: Vec<u32>,
    pub unknown: Option<Unknown>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffReport {
    pub base: String,
    pub lines: Counter,
    /// Files with changed lines that can run, most uncovered first.
    pub files: Vec<DiffFile>,
    /// Changed source files the reports say nothing about and cannot be expected to.
    pub unmeasured: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub root: String,
    /// The reports read, as `kind path`.
    pub inputs: Vec<String>,
    /// How many reports of each kind were read.
    #[serde(skip)]
    pub kinds: Vec<(String, usize)>,
    pub totals: Totals,
    pub diff: Option<DiffReport>,
    pub files: Vec<FileReport>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
    Lcov,
    /// GitHub Actions workflow commands: one annotation per uncovered changed range.
    Github,
    Markdown,
}

/// To one decimal, rounded down: 99.96% of lines is not all of them.
pub(crate) fn percent(counter: Counter) -> String {
    if counter.total == 0 {
        return "—".to_owned();
    }
    let tenths = u128::from(counter.covered.min(counter.total)) * 1000 / u128::from(counter.total);
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// How many ranges a table row lists before it says how many more there are.
const LISTED_RANGES: usize = 24;

fn spans(ranges: &[(u32, u32)]) -> String {
    let mut spans: Vec<String> = ranges
        .iter()
        .take(LISTED_RANGES)
        .map(|(start, end)| if start == end { start.to_string() } else { format!("{start}–{end}") })
        .collect();
    if let Some(more) = ranges.len().checked_sub(LISTED_RANGES).filter(|more| *more > 0) {
        spans.push(format!("… {more} more"));
    }
    spans.join(", ")
}

impl Report {
    /// # Errors
    ///
    /// Only when JSON serialisation fails, which the types here do not allow.
    pub fn render(&self, format: Format, files: bool) -> Result<String, serde_json::Error> {
        Ok(match format {
            Format::Text => self.text(files),
            Format::Json => serde_json::to_string_pretty(self)? + "\n",
            Format::Lcov => crate::lcov::write(&self.files),
            Format::Github => self.github(),
            Format::Markdown => self.markdown(),
        })
    }

    fn stale(&self) -> impl Iterator<Item = &FileReport> {
        self.files.iter().filter(|file| file.stale.is_some())
    }

    fn text(&self, files: bool) -> String {
        let mut out = String::new();
        let kinds: Vec<String> = self.kinds.iter().map(|(kind, count)| format!("{count} {kind}")).collect();
        put!(out, "Coverage of {} files from {} reports", self.files.len(), kinds.join(" + "));
        for (name, counter) in
            [("lines", self.totals.lines), ("functions", self.totals.functions), ("branches", self.totals.branches)]
        {
            put!(out, "  {name:<10} {:>6}  {} / {}", percent(counter), counter.covered, counter.total);
        }
        if let Some(diff) = &self.diff {
            put!(
                out,
                "\nChanged lines since {}: {}  {} / {}",
                diff.base,
                percent(diff.lines),
                diff.lines.covered,
                diff.lines.total
            );
            let width = diff.files.iter().map(|file| file.path.len()).max().unwrap_or(0);
            for file in diff.files.iter().filter(|file| !file.uncovered.is_empty() || !file.partial.is_empty()) {
                let mut notes = Vec::new();
                match file.unknown {
                    Some(Unknown::NeverLoaded) => notes.push(format!("never loaded: {}", spans(&file.uncovered))),
                    Some(Unknown::Stale) => notes.push(format!("stale report: {}", spans(&file.uncovered))),
                    None if file.uncovered.is_empty() => {}
                    None => notes.push(spans(&file.uncovered)),
                }
                if !file.partial.is_empty() {
                    let partial: Vec<String> = file.partial.iter().map(u32::to_string).collect();
                    notes.push(format!("partly taken: {}", partial.join(", ")));
                }
                put!(out, "  {:<width$}  {}", file.path, notes.join("; "));
            }
            if !diff.unmeasured.is_empty() {
                put!(out, "\nChanged but outside what the reports measure:");
                diff.unmeasured.iter().for_each(|file| {
                    put!(out, "  {file}");
                });
            }
        }
        if self.stale().next().is_some() {
            put!(out, "\nStale: the report no longer matches these files");
            for file in self.stale() {
                put!(out, "  {}  {}", file.path, file.stale.as_deref().unwrap_or(""));
            }
        }
        if files {
            let width = self.files.iter().map(|file| file.path.len()).max().unwrap_or(4).max(4);
            put!(out, "\n{:<width$}  {:>6}  {:>6}  {:>6}  uncovered", "file", "lines", "funcs", "branch");
            for file in &self.files {
                let totals = file.totals();
                put!(
                    out,
                    "{:<width$}  {:>6}  {:>6}  {:>6}  {}",
                    file.path,
                    percent(totals.lines),
                    percent(totals.functions),
                    percent(totals.branches),
                    spans(&file.uncovered())
                );
            }
        }
        for warning in &self.warnings {
            put!(out, "\nwarning: {warning}");
        }
        out
    }

    fn github(&self) -> String {
        // Workflow commands end at a newline and split properties on `,` and `:`.
        let property = |text: &str| {
            text.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A").replace(':', "%3A").replace(',', "%2C")
        };
        let mut out = String::new();
        if let Some(diff) = &self.diff {
            for file in &diff.files {
                let path = property(&file.path);
                let reason = match file.unknown {
                    Some(Unknown::NeverLoaded) => "No test loads this file",
                    Some(Unknown::Stale) => "The coverage report is older than this file",
                    None => "Not covered by tests",
                };
                for (start, end) in &file.uncovered {
                    put!(out, "::warning file={path},line={start},endLine={end},title=Uncovered::{reason}");
                }
                for line in &file.partial {
                    put!(out, "::notice file={path},line={line},title=Partly covered::A branch on this line never ran");
                }
            }
            put!(
                out,
                "::notice title=Coverage::{} of changed lines covered ({} / {}), {} of all lines",
                percent(diff.lines),
                diff.lines.covered,
                diff.lines.total,
                percent(self.totals.lines)
            );
        } else {
            put!(out, "::notice title=Coverage::{} of lines covered", percent(self.totals.lines));
        }
        out
    }

    fn markdown(&self) -> String {
        let mut out = String::from("### Coverage\n\n| | covered | of | |\n|---|---:|---:|---:|\n");
        let mut row = |name: &str, counter: Counter| {
            put!(out, "| {name} | {} | {} | {} |", counter.covered, counter.total, percent(counter));
        };
        if let Some(diff) = &self.diff {
            row(&format!("**changed lines** since `{}`", diff.base), diff.lines);
        }
        row("lines", self.totals.lines);
        row("functions", self.totals.functions);
        row("branches", self.totals.branches);
        if let Some(diff) = &self.diff {
            let uncovered: Vec<&DiffFile> = diff.files.iter().filter(|file| !file.uncovered.is_empty()).collect();
            if !uncovered.is_empty() {
                out.push_str("\n| changed file | uncovered lines |\n|---|---|\n");
            }
            for file in uncovered {
                let note = match file.unknown {
                    Some(Unknown::NeverLoaded) => " (never loaded)",
                    Some(Unknown::Stale) => " (stale report)",
                    None => "",
                };
                put!(out, "| `{}`{note} | {} |", file.path, spans(&file.uncovered));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Counter, percent, ranges};

    #[test]
    fn percentages_round_down() {
        assert_eq!(percent(Counter { covered: 9996, total: 10000 }), "99.9%");
        assert_eq!(percent(Counter { covered: 2, total: 3 }), "66.6%");
        assert_eq!(percent(Counter { covered: 7, total: 7 }), "100.0%");
        assert_eq!(percent(Counter { covered: 0, total: 0 }), "—");
    }

    #[test]
    fn neighbouring_lines_collapse() {
        assert_eq!(ranges([1, 2, 3, 7, 9, 10].into_iter()), [(1, 3), (7, 7), (9, 10)]);
    }
}
