#![allow(unsafe_code, reason = "napi-derive expands to the FFI glue Node calls into")]

use std::path::PathBuf;

use affected_core::{Entry, Explanation, GraphExport, KeepGraphs, Link, Options, Repo, Report, TraceEdge};
use napi::bindgen_prelude::{AsyncTask, Env, Error, Result, Status, Task};
use napi_derive::napi;

#[napi(object)]
#[derive(Debug)]
pub struct NativeEntry {
    pub name: String,
    pub paths: Vec<String>,
    pub inputs: Option<Vec<String>>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeTraceEdge {
    pub from: String,
    pub to: String,
    pub revision: Option<String>,
}

/// `from`, `specifier`, or `from` with `pattern`: see `Link` in `index.ts`.
#[napi(object)]
#[derive(Debug)]
pub struct NativeLink {
    pub from: Option<String>,
    pub specifier: Option<String>,
    pub pattern: Option<String>,
    pub to: Vec<String>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeRepo {
    pub name: String,
    pub path: String,
    pub base: Option<String>,
    pub changed: Option<Vec<String>>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeDiagnostic {
    pub file: String,
    pub expression: String,
    pub revision: String,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeOptions {
    pub cwd: String,
    pub entries: Vec<NativeEntry>,
    pub base: Option<String>,
    pub changed: Option<Vec<String>>,
    pub uncommitted: Option<bool>,
    pub types: Option<bool>,
    pub globals: Option<Vec<String>>,
    pub strict: Option<bool>,
    pub mermaid: Option<bool>,
    /// `dot` or `json`: every entry's whole graph, in `dot` or `graph`.
    pub graph: Option<String>,
    /// Entries to explain with every chain, in their `explanation`.
    pub explain: Option<Vec<String>>,
    /// Chains per changed file and side; 20 by default.
    pub explain_limit: Option<u32>,
    pub trace: Option<Vec<NativeTraceEdge>>,
    pub links: Option<Vec<NativeLink>>,
    pub repos: Option<Vec<NativeRepo>>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeEntryReport {
    pub name: String,
    pub files: Vec<String>,
    pub hits: Vec<String>,
    pub chain: Vec<String>,
    pub diagnostics: Vec<NativeDiagnostic>,
    pub selected: bool,
    pub reason: Option<String>,
    pub revision: Option<String>,
    pub trace_steps: Vec<String>,
    pub explanation: Option<NativeExplanation>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeChain {
    pub side: String,
    pub files: Vec<String>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeExplanation {
    pub entry: String,
    pub chains: Vec<NativeChain>,
    pub truncated: bool,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeGraphEntry {
    pub name: String,
    pub roots: Vec<String>,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeGraphNode {
    pub path: String,
    pub kind: String,
    pub changed: bool,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeGraphEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub side: String,
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeGraph {
    pub entries: Vec<NativeGraphEntry>,
    pub nodes: Vec<NativeGraphNode>,
    pub edges: Vec<NativeGraphEdge>,
}

impl From<GraphExport> for NativeGraph {
    fn from(graph: GraphExport) -> Self {
        Self {
            entries: graph.entries.into_iter().map(|e| NativeGraphEntry { name: e.name, roots: e.roots }).collect(),
            nodes: graph
                .nodes
                .into_iter()
                .map(|n| NativeGraphNode { path: n.path, kind: n.kind.into(), changed: n.changed })
                .collect(),
            edges: graph
                .edges
                .into_iter()
                .map(|e| NativeGraphEdge { from: e.from, to: e.to, kind: e.kind.into(), side: e.side.into() })
                .collect(),
        }
    }
}

impl From<Explanation> for NativeExplanation {
    fn from(explanation: Explanation) -> Self {
        Self {
            entry: explanation.entry,
            chains: explanation
                .chains
                .into_iter()
                .map(|chain| NativeChain { side: chain.side.as_str().into(), files: chain.files })
                .collect(),
            truncated: explanation.truncated,
        }
    }
}

/// What to render from a report besides its entries.
#[derive(Debug, Clone, Default)]
pub struct Render {
    mermaid: bool,
    graph: Option<Graph>,
    explain: Vec<String>,
    explain_limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Graph {
    Dot,
    Json,
}

impl Render {
    fn of(native: &NativeOptions) -> Result<Self> {
        let graph = match native.graph.as_deref() {
            None => None,
            Some("dot") => Some(Graph::Dot),
            Some("json") => Some(Graph::Json),
            Some(other) => return Err(Error::new(Status::InvalidArg, format!("unknown graph format \"{other}\""))),
        };
        let explain_limit = match native.explain_limit {
            None => affected_core::DEFAULT_EXPLAIN_LIMIT,
            Some(0) => return Err(Error::new(Status::InvalidArg, "explainLimit must be positive")),
            Some(limit) => usize::try_from(limit).unwrap_or(usize::MAX),
        };
        Ok(Self {
            mermaid: native.mermaid.unwrap_or(false),
            graph,
            explain: native.explain.clone().unwrap_or_default(),
            explain_limit,
        })
    }

    fn graphs(&self) -> KeepGraphs {
        if self.graph.is_some() {
            KeepGraphs::All
        } else if self.explain.is_empty() {
            KeepGraphs::None
        } else {
            KeepGraphs::Entries(self.explain.clone())
        }
    }
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeReport {
    pub mermaid: Option<String>,
    pub dot: Option<String>,
    pub graph: Option<NativeGraph>,
    pub changed: Vec<String>,
    pub entries: Vec<NativeEntryReport>,
}

impl TryFrom<NativeOptions> for Options {
    type Error = Error;

    fn try_from(native: NativeOptions) -> Result<Self> {
        let mut options = Options::new(native.cwd)
            .uncommitted(native.uncommitted.unwrap_or(true))
            .types(native.types.unwrap_or(true))
            .globals(native.globals.unwrap_or_default());
        options.strict = native.strict.unwrap_or(false);
        options.trace = native
            .trace
            .unwrap_or_default()
            .into_iter()
            .map(|e| TraceEdge { from: e.from.into(), to: e.to.into(), revision: e.revision })
            .collect();
        for entry in native.entries {
            if let Some(inputs) = entry.inputs {
                options = options.inputs(entry.name.clone(), inputs);
            }
            let paths = affected_core::expand_entry_paths(&options.cwd, entry.paths)
                .map_err(|error| Error::new(Status::InvalidArg, format!("entry {}: {error}", entry.name)))?;
            options = options.entry(entry.name, Entry::from_paths(paths.into_iter().map(PathBuf::from).collect()));
        }
        if let Some(base) = native.base {
            options = options.base(base);
        }
        if let Some(changed) = native.changed {
            options = options.changed(changed.into_iter().map(PathBuf::from).collect());
        }
        for (index, link) in native.links.unwrap_or_default().into_iter().enumerate() {
            let link = Link::from_parts(link.from, link.specifier, link.pattern, link.to)
                .map_err(|message| Error::new(Status::InvalidArg, format!("invalid link {index}: {message}")))?;
            options = options.link(link);
        }
        for repo in native.repos.unwrap_or_default() {
            let mut checkout = Repo::new(repo.name, repo.path);
            checkout.base = repo.base;
            checkout.changed = repo.changed.map(|changed| changed.into_iter().map(PathBuf::from).collect());
            options = options.repo(checkout);
        }
        Ok(options)
    }
}

impl NativeReport {
    fn from_report(report: Report, render: &Render) -> Self {
        let mut explanations: Vec<Option<NativeExplanation>> = report
            .entries
            .iter()
            .map(|entry| {
                render
                    .explain
                    .contains(&entry.name)
                    .then(|| report.explain(&entry.name, render.explain_limit).map(Into::into))
                    .flatten()
            })
            .collect();
        Self {
            mermaid: render.mermaid.then(|| report.mermaid()),
            dot: (render.graph == Some(Graph::Dot)).then(|| report.dot()),
            graph: (render.graph == Some(Graph::Json)).then(|| report.graph().into()),
            changed: report.changed,
            entries: report
                .entries
                .into_iter()
                .zip(explanations.iter_mut())
                .map(|(entry, explanation)| NativeEntryReport {
                    explanation: explanation.take(),
                    name: entry.name,
                    files: entry.files,
                    hits: entry.hits,
                    chain: entry.chain,
                    selected: entry.selected,
                    reason: entry.reason,
                    revision: entry.revision,
                    trace_steps: entry.trace_steps,
                    diagnostics: entry
                        .diagnostics
                        .into_iter()
                        .map(|d| NativeDiagnostic { file: d.file, expression: d.expression, revision: d.revision })
                        .collect(),
                })
                .collect(),
        }
    }
}

fn run(options: &Options) -> Result<Report> {
    affected_core::analyze(options).map_err(|error| Error::new(Status::GenericFailure, error.to_string()))
}

fn prepare(native: NativeOptions) -> Result<(Options, Render)> {
    let render = Render::of(&native)?;
    let options = Options::try_from(native)?.graphs(render.graphs());
    Ok((options, render))
}

#[napi]
pub fn analyze(options: NativeOptions) -> Result<NativeReport> {
    let (options, render) = prepare(options)?;
    run(&options).map(|report| NativeReport::from_report(report, &render))
}

/// Files matching any `include` glob and no `exclude` glob, relative to `cwd`, sorted.
#[napi]
pub fn expand(cwd: String, include: Vec<String>, exclude: Vec<String>) -> Result<Vec<String>> {
    affected_core::expand(cwd.as_ref(), &include, &exclude)
        .map_err(|error| Error::new(Status::GenericFailure, error.to_string()))
}

/// The ref below the checked-out branch of a `gh stack` stack, if it is in one.
#[napi]
#[must_use]
pub fn stack_parent(cwd: String) -> Option<String> {
    affected_core::stack_parent(cwd.as_ref())
}

#[derive(Debug)]
pub struct Analysis(Options, Render);

impl Task for Analysis {
    type Output = Report;
    type JsValue = NativeReport;

    fn compute(&mut self) -> Result<Report> {
        run(&self.0)
    }

    fn resolve(&mut self, _env: Env, output: Report) -> Result<NativeReport> {
        Ok(NativeReport::from_report(output, &self.1))
    }
}

#[napi(ts_return_type = "Promise<NativeReport>")]
pub fn analyze_async(options: NativeOptions) -> Result<AsyncTask<Analysis>> {
    let (options, render) = prepare(options)?;
    Ok(AsyncTask::new(Analysis(options, render)))
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeCoverageOutcome {
    pub stdout: String,
    pub stderr: String,
    pub code: u32,
}

/// `affected coverage <arguments>`, with `base` standing in for `--base auto`.
#[napi]
pub fn coverage_cli(arguments: Vec<String>, cwd: String, base: String) -> NativeCoverageOutcome {
    let var = |name: &str| std::env::var(name).ok();
    let base = || base.clone();
    let env = affected_coverage::cli::Env { cwd: cwd.into(), var: &var, base: &base };
    let outcome = affected_coverage::cli::main(arguments.into_iter().map(Into::into), &env);
    NativeCoverageOutcome { stdout: outcome.stdout, stderr: outcome.stderr, code: u32::from(outcome.code) }
}

#[napi(object)]
#[derive(Debug)]
pub struct NativeCoverageOptions {
    pub cwd: String,
    pub reports: Vec<String>,
    pub node_v8_coverage: Option<String>,
    pub base: Option<String>,
    /// The base was worked out, not named: no diff when it does not resolve.
    pub guessed: Option<bool>,
    pub committed: Option<bool>,
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub all: Option<bool>,
    pub allow_stale: Option<bool>,
}

/// The coverage report as JSON.
#[napi]
pub fn measure_coverage(options: NativeCoverageOptions) -> Result<String> {
    use affected_coverage::Base;
    let failed = |error: String| Error::new(Status::GenericFailure, error);
    let options = affected_coverage::Options {
        cwd: options.cwd.into(),
        inputs: options.reports.into_iter().map(Into::into).collect(),
        node_v8_coverage: options.node_v8_coverage,
        base: match (options.base, options.guessed.unwrap_or(false)) {
            (None, _) => Base::None,
            (Some(base), true) => Base::Guessed(base),
            (Some(base), false) => Base::Named(base),
        },
        committed: options.committed.unwrap_or(false),
        include: options.include.unwrap_or_default(),
        exclude: options.exclude.unwrap_or_default(),
        all: options.all.unwrap_or(false),
        allow_stale: options.allow_stale.unwrap_or(false),
    };
    let report = affected_coverage::measure(&options).map_err(|error| failed(error.to_string()))?;
    report.render(affected_coverage::Format::Json, true).map_err(|error| failed(error.to_string()))
}
