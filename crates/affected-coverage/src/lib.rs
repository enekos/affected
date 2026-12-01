//! Coverage for JavaScript and TypeScript, read from whatever a test run left behind: raw V8
//! output, Istanbul JSON or lcov. Counts are placed on the files as they are now, checked
//! against them, and set against the lines a change touched.

use std::path::PathBuf;

use rayon::prelude::*;

/// Appends a formatted line to a `String`.
macro_rules! put {
    ($out:expr, $($format:tt)*) => {{
        $out.push_str(&format!($($format)*));
        $out.push('\n');
    }};
}

pub mod cli;
mod detect;
mod evidence;
mod git;
mod istanbul;
mod lcov;
mod paths;
mod report;
mod resolve;
mod scope;
mod source;
mod sourcemap;
mod syntax;
mod text;
mod v8;

pub use report::{
    BranchHits, Counter, DiffFile, DiffReport, FileReport, Format, FunctionHits, LineHits, Report, Totals, Unknown,
};

pub(crate) const NO_FILE: &str = "the reports are about no file here: check the paths in them, or --include";
pub(crate) const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Usage(String),
    #[error("git: {0}")]
    Git(String),
    #[error("{0}")]
    Input(String),
    #[error(
        "no coverage reports found: name a file or directory, set NODE_V8_COVERAGE, or run the tests through `affected coverage -- <command>`"
    )]
    NoInput,
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

/// Which lines the report is held against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Base {
    /// No diff coverage.
    #[default]
    None,
    /// A ref worked out from the environment: a diff when it resolves, none when it does not.
    Guessed(String),
    /// A ref the user named: failing to resolve it is an error.
    Named(String),
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub cwd: PathBuf,
    /// Report files and directories; empty to look where tools leave them.
    pub inputs: Vec<PathBuf>,
    /// Where `NODE_V8_COVERAGE` points, if anywhere.
    pub node_v8_coverage: Option<String>,
    pub base: Base,
    /// Compare the base with `HEAD` rather than the working tree.
    pub committed: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// Count source files nothing loaded as uncovered.
    pub all: bool,
    /// Place counts on files that changed after they were recorded.
    pub allow_stale: bool,
}

/// Withdraws the counts of files edited after the reports that counted them were written: an
/// edit that moves nothing still changes what the counts are of.
fn outdate(evidence: &mut evidence::EvidenceMap, git: Option<&git::Git>, context: &v8::Context<'_>) {
    let newer: Vec<(PathBuf, String, std::time::SystemTime)> = evidence
        .iter()
        .filter_map(|(path, evidence)| {
            let recorded = evidence.recorded?;
            let modified = path.is_absolute().then(|| context.sources.get(path)).flatten()?.modified?;
            (modified > recorded).then(|| Some((path.clone(), context.resolver.relative(path)?, recorded))).flatten()
        })
        .collect();
    let edited: Vec<&PathBuf> = match git {
        Some(git) => {
            let asked: Vec<(&str, std::time::SystemTime)> =
                newer.iter().map(|(_, relative, recorded)| (relative.as_str(), *recorded)).collect();
            let edited = git.edited(&asked);
            newer.iter().filter(|file| edited.binary_search(&file.1).is_ok()).map(|file| &file.0).collect()
        }
        None => newer.iter().map(|file| &file.0).collect(),
    };
    for path in edited {
        let recorded = evidence.get(path).and_then(|evidence| evidence.recorded);
        evidence.insert(path.clone(), evidence::Evidence { stale: Some(v8::EDITED), recorded, ..Default::default() });
    }
}

/// Reads the reports and measures the files they are about.
///
/// # Errors
///
/// When no report is found, an input is not a report, a glob is malformed, or a named base
/// does not resolve.
pub fn measure(options: &Options) -> Result<Report, Error> {
    let cwd = dunce::canonicalize(&options.cwd).map_err(|source| Error::Io { path: options.cwd.clone(), source })?;
    let git = git::Git::discover(&cwd);
    let root = git.as_ref().map_or_else(|| cwd.clone(), |git| git.root.clone());
    let known = git.as_ref().map(git::Git::files).transpose()?.unwrap_or_default();

    let mut inputs = Vec::new();
    for input in &options.inputs {
        inputs.extend(detect::explicit(&cwd.join(input)).map_err(Error::Input)?);
    }
    if options.inputs.is_empty() {
        inputs = detect::discover(&cwd, options.node_v8_coverage.as_deref());
    }
    if inputs.is_empty() {
        return Err(Error::NoInput);
    }

    let scope = scope::Scope::new(&options.include, &options.exclude)?;
    let resolver = paths::Resolver::new(root.clone(), cwd, &known);
    let sources = source::Sources::default();
    let context = v8::Context { resolver: &resolver, sources: &sources, scope: &scope };

    let of = |kind: detect::Kind| -> Vec<PathBuf> {
        inputs.iter().filter(|input| input.kind == kind).map(|input| input.path.clone()).collect()
    };
    // Processes that loaded the same script share one reading of it.
    let v8 = v8::V8::new(&context);
    let (raw, positional) = rayon::join(
        || v8.ingest(&of(detect::Kind::V8)),
        || {
            inputs
                .par_iter()
                .map(|input| match input.kind {
                    detect::Kind::V8 => v8::Ingested::default(),
                    detect::Kind::Istanbul => istanbul::ingest(&input.path, &context).recorded_in(&input.path),
                    detect::Kind::Lcov => lcov::ingest(&input.path, &context).recorded_in(&input.path),
                })
                .reduce(v8::Ingested::default, v8::Ingested::merge)
        },
    );
    let mut ingested = raw.merge(positional);
    if !options.allow_stale {
        outdate(&mut ingested.evidence, git.as_ref(), &context);
    }
    let mut warnings = ingested.warnings;

    let changes = match (&options.base, &git) {
        (Base::None, _) => None,
        (Base::Named(_), None) => return Err(Error::Git("not a git repository".to_owned())),
        (Base::Guessed(_), None) => None,
        (Base::Named(base), Some(git)) => Some((base.as_str(), git.changes(base, options.committed)?)),
        (Base::Guessed(base), Some(git)) => match git.changes(base, options.committed) {
            Ok(changes) => Some((base.as_str(), changes)),
            Err(error) => {
                warnings.push(format!("no diff coverage: {error}"));
                None
            }
        },
    };
    let plan = resolve::Plan {
        context: &context,
        known: &known,
        changes: changes.as_ref().map(|(base, changes)| (*base, changes)),
        all: options.all,
        allow_stale: options.allow_stale,
    };
    let built = resolve::build(&ingested.evidence, &plan);
    if built.files.is_empty() {
        warnings.push(NO_FILE.to_owned());
    }

    let mut totals = Totals::default();
    for file in &built.files {
        let file = file.totals();
        totals.lines.add(file.lines);
        totals.functions.add(file.functions);
        totals.branches.add(file.branches);
    }
    let mut kinds: Vec<(detect::Kind, usize)> = Vec::new();
    for input in &inputs {
        match kinds.iter_mut().find(|kind| kind.0 == input.kind) {
            Some(kind) => kind.1 += 1,
            None => kinds.push((input.kind, 1)),
        }
    }
    let inputs =
        inputs.iter().map(|input| format!("{} {}", input.kind.name(), resolver.display(&input.path))).collect();
    warnings.sort_unstable();
    warnings.dedup();
    Ok(Report {
        root: root.to_string_lossy().into_owned(),
        inputs,
        kinds: kinds.into_iter().map(|(kind, count)| (kind.name().to_owned(), count)).collect(),
        totals,
        diff: built.diff,
        files: built.files,
        warnings,
    })
}
