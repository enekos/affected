//! Report output, byte-compatible with the Node CLI (`Affected.toString()` and `JSON.stringify`).

use affected_core::{Entry, EntryReport, Options, Report};
use serde::Serialize;

use crate::Format;

/// A filter that matches no test file, so the runner exits 0 having run nothing.
const NO_TESTS: &str = "__affected_no_tests__";

/// Rows in the job summary before the rest is counted.
const SUMMARY_ROWS: usize = 200;

/// `affected`, `unknown` or `unaffected`, as the Node package reports it.
fn status(entry: &EntryReport) -> &'static str {
    if !entry.hits.is_empty() {
        "affected"
    } else if !entry.diagnostics.is_empty() {
        "unknown"
    } else {
        "unaffected"
    }
}

/// One line per entry: `name  ← changed file (+N more)  via a → b`.
#[must_use]
pub fn text(report: &Report) -> String {
    report.entries.iter().map(describe).collect::<Vec<_>>().join("\n")
}

fn describe(entry: &EntryReport) -> String {
    let name = &entry.name;
    if status(entry) == "unknown" {
        let selected = if entry.is_hit() { " (selected)" } else { "" };
        return match entry.diagnostics.first() {
            Some(d) => format!("{name}  unknown{selected}  {}: {} [{}]", d.file, d.expression, d.revision),
            None => format!("{name}  unknown{selected}"),
        };
    }
    if !entry.is_hit() {
        return format!("{name}  unaffected");
    }
    let Some((changed, via)) = entry.chain.split_last() else {
        return format!("{name}  ←");
    };
    let others = match entry.hits.len() {
        0 | 1 => String::new(),
        n => format!(" (+{} more)", n - 1),
    };
    let via = if via.is_empty() { String::new() } else { format!("  via {}", via.join(" → ")) };
    format!("{name}  ← {changed}{others}{via}")
}

/// The names of the hit entries, in declaration order.
pub fn hit_names(report: &Report) -> impl Iterator<Item = &str> {
    report.entries.iter().filter(|entry| entry.is_hit()).map(|entry| entry.name.as_str())
}

/// Every root of entry `name`: its tsconfig, or its files, with `/` separators.
fn entry_roots<'a>(options: &'a Options, name: &str) -> impl Iterator<Item = String> + 'a {
    let paths: &[std::path::PathBuf] =
        match options.entries.iter().find(|(entry, _)| entry == name).map(|(_, entry)| entry) {
            Some(Entry::Tsconfig(path)) => std::slice::from_ref(path),
            Some(Entry::Files(paths)) => paths,
            _ => &[],
        };
    paths.iter().map(|path| path.to_string_lossy().replace('\\', "/"))
}

/// Every root of every entry in `names`, in order, without repeats.
pub fn entry_paths<'a>(options: &Options, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for name in names {
        for root in entry_roots(options, name) {
            if !files.contains(&root) {
                files.push(root);
            }
        }
    }
    files
}

/// Every root of every hit entry: what `{files}`, `--format paths` and the `files` output hold.
#[must_use]
pub fn selected_paths(report: &Report, options: &Options) -> Vec<String> {
    entry_paths(options, hit_names(report))
}

/// Arguments that make a test runner run exactly `paths`, or nothing when `paths` is empty.
fn runner_args(format: Format, paths: Vec<String>) -> Vec<String> {
    let none = || vec![NO_TESTS.to_owned()];
    match format {
        Format::Vitest => {
            let paths = if paths.is_empty() { none() } else { paths };
            std::iter::once("--passWithNoTests".to_owned()).chain(paths).collect()
        }
        Format::Jest => {
            let paths = if paths.is_empty() { none() } else { paths };
            ["--passWithNoTests".to_owned(), "--runTestsByPath".to_owned()].into_iter().chain(paths).collect()
        }
        // Playwright filters are regular expressions over the file path.
        Format::Playwright => {
            let paths =
                if paths.is_empty() { none() } else { paths.iter().map(|path| escape_regex(path) + "$").collect() };
            std::iter::once("--pass-with-no-tests".to_owned()).chain(paths).collect()
        }
        _ => paths,
    }
}

fn escape_regex(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The items a list format prints: hit names, paths or runner arguments. Empty for text and JSON.
#[must_use]
pub fn list(report: &Report, options: &Options, format: Format) -> Vec<String> {
    match format {
        Format::Text | Format::Json => Vec::new(),
        Format::Names => hit_names(report).map(str::to_owned).collect(),
        Format::Paths => selected_paths(report, options),
        Format::Vitest | Format::Jest | Format::Playwright => runner_args(format, selected_paths(report, options)),
    }
}

/// The `$GITHUB_OUTPUT` lines, as the Node CLI writes them: `affected` (JSON array of hit names),
/// `any`, `files` (every root of each hit entry), `matrix`, `count` and `total`.
#[must_use]
pub fn github_output(report: &Report, options: &Options) -> String {
    let names: Vec<&str> = hit_names(report).collect();
    output_lines(&names, &selected_paths(report, options), report.entries.len(), !names.is_empty())
}

/// `$GITHUB_OUTPUT` lines that select every entry, for when the analysis failed and everything runs.
#[must_use]
pub fn github_output_everything(options: &Options) -> String {
    let names: Vec<&str> = options.entries.iter().map(|(name, _)| name.as_str()).collect();
    output_lines(&names, &entry_paths(options, names.iter().copied()), names.len(), true)
}

fn output_lines(names: &[&str], files: &[String], total: usize, any: bool) -> String {
    format!(
        "affected={}\nany={any}\nfiles={}\nmatrix={{\"entry\":{}}}\ncount={}\ntotal={total}\n",
        to_json(names),
        to_json(files),
        to_json(names),
        names.len(),
    )
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// A Markdown job summary of what was hit and why, as the Node CLI writes it.
#[must_use]
pub fn github_summary(report: &Report, base: Option<&str>) -> String {
    let hit: Vec<&EntryReport> = report.entries.iter().filter(|entry| entry.is_hit()).collect();
    let unknown = report.entries.iter().filter(|entry| status(entry) == "unknown").count();
    let changed = report.changed.len();
    let mut out = format!(
        "### affected: {} of {} selected\n\n{changed} changed file{}",
        hit.len(),
        report.entries.len(),
        if changed == 1 { "" } else { "s" }
    );
    if let Some(base) = base {
        out.push_str(&format!(" since the fork point with `{base}`"));
    }
    out.push('.');
    if unknown > 0 {
        out.push_str(&format!(" {unknown} with incomplete analysis."));
    }
    out.push('\n');
    if !hit.is_empty() {
        out.push_str("\n| Entry | Why |\n|---|---|\n");
        for entry in hit.iter().take(SUMMARY_ROWS) {
            let why = if status(entry) == "unknown" {
                let first = entry.diagnostics.first();
                format!(
                    "unknown: `{}` in {}",
                    cell(first.map_or("", |d| d.expression.as_str())),
                    cell(first.map_or("", |d| d.file.as_str()))
                )
            } else {
                entry.chain.iter().map(|path| format!("`{}`", cell(path))).collect::<Vec<_>>().join(" → ")
            };
            out.push_str(&format!("| `{}` | {why} |\n", cell(&entry.name)));
        }
        if hit.len() > SUMMARY_ROWS {
            out.push_str(&format!("| … | {} more |\n", hit.len() - SUMMARY_ROWS));
        }
    }
    out
}

fn to_json<T: Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "[]".to_owned())
}

#[derive(Serialize)]
struct JsonReport<'a> {
    changed: &'a [String],
    entries: Vec<JsonEntry<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonEntry<'a> {
    name: &'a str,
    hit: bool,
    status: &'static str,
    diagnostics: Vec<JsonDiagnostic<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<&'a str>,
    trace_steps: &'a [String],
    hits: &'a [String],
    chain: &'a [String],
    files: &'a [String],
}

#[derive(Serialize)]
struct JsonDiagnostic<'a> {
    file: &'a str,
    expression: &'a str,
    revision: &'a str,
}

/// The report as the Node CLI's `--json` prints it: two-space indented, no trailing newline.
///
/// # Errors
///
/// Only if serialization fails, which plain strings and booleans never do.
pub fn json(report: &Report) -> serde_json::Result<String> {
    let entries = report
        .entries
        .iter()
        .map(|entry| JsonEntry {
            name: &entry.name,
            hit: entry.is_hit(),
            status: status(entry),
            diagnostics: entry
                .diagnostics
                .iter()
                .map(|d| JsonDiagnostic { file: &d.file, expression: &d.expression, revision: &d.revision })
                .collect(),
            reason: entry.reason.as_deref().filter(|reason| !reason.is_empty()),
            revision: entry.revision.as_deref().filter(|revision| !revision.is_empty()),
            trace_steps: &entry.trace_steps,
            hits: &entry.hits,
            chain: &entry.chain,
            files: &entry.files,
        })
        .collect();
    serde_json::to_string_pretty(&JsonReport { changed: &report.changed, entries })
}
