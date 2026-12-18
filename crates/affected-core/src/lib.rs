//! Which TypeScript entry points does a diff reach?
//!
//! Builds the import graph of each entry on the working tree and, when a git base is
//! given, on the fork point as well, read straight from the object database. A changed
//! file affects an entry when either graph reaches it, so imports that were added or
//! removed count too.

mod bindings;
mod explain;
mod export;
mod git;
mod graph;
mod imports;
mod links;
mod lockfile;
mod manifest;
mod mermaid;
mod source;
mod stack;
mod tsconfig;
mod workspace;

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use git::Git;
use globset::GlobSet;
use graph::{Graph, ParseCache, Shared, Walker};
use links::{Checkout, Links};
pub use links::{Link, LinkFrom, Repo};
use oxc_resolver::FileSystem;
use rayon::prelude::*;
use source::{Disk, GitTree, Source};

pub use explain::{Chain, DEFAULT_EXPLAIN_LIMIT, Explanation, KeepGraphs, Side};
pub use export::{GraphEdge, GraphEntry, GraphExport, GraphNode};
pub use stack::stack_parent;

/// Where an entry's import graph starts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Entry {
    /// A tsconfig: its `files` and `include`, resolved with its `paths` and conditions.
    Tsconfig(PathBuf),
    /// Source files, each resolved with its nearest tsconfig.
    Files(Vec<PathBuf>),
}

impl Entry {
    /// A single `.json` path is a tsconfig; anything else is a list of source files.
    #[must_use]
    pub fn from_paths(mut paths: Vec<PathBuf>) -> Self {
        match paths.as_slice() {
            [single] if single.extension().is_some_and(|extension| extension == "json") => {
                Self::Tsconfig(paths.swap_remove(0))
            }
            _ => Self::Files(paths),
        }
    }

    fn absolute(self, cwd: &Path) -> Self {
        match self {
            Self::Tsconfig(path) => Self::Tsconfig(absolute(cwd, &path)),
            Self::Files(files) => Self::Files(files.iter().map(|file| absolute(cwd, file)).collect()),
        }
    }
}

/// A traced dependency, relative to the caller's cwd. Without a revision it augments both graphs.
#[derive(Debug, Clone)]
pub struct TraceEdge {
    pub from: PathBuf,
    pub to: PathBuf,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub expression: String,
    pub revision: String,
}

/// What to analyse. Paths are relative to `cwd` unless absolute.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Options {
    pub cwd: PathBuf,
    pub entries: Vec<(String, Entry)>,
    /// Compare against the fork point of this ref; changed files come from git unless given.
    pub base: Option<String>,
    /// The changed files. Required without `base`.
    pub changed: Option<Vec<PathBuf>>,
    /// With `base`, also count uncommitted and untracked changes.
    pub uncommitted: bool,
    /// Follow type-only imports.
    pub types: bool,
    pub strict: bool,
    pub trace: Vec<TraceEdge>,
    /// Globs, relative to `cwd`: a changed file matching one hits every entry.
    pub globals: Vec<String>,
    /// Per-entry globs, relative to `cwd`: a changed file matching one hits that entry.
    /// For inputs no import reveals, such as templates read at runtime.
    pub inputs: Vec<(String, Vec<String>)>,
    /// Dependencies no import shows: a file matching a link's `from` depends on its `to`.
    pub links: Vec<Link>,
    /// Other checkouts, for `<name>:` link targets.
    pub repos: Vec<Repo>,
    /// Entries whose whole graph the report keeps, for [`Report::explain`], [`Report::dot`]
    /// and [`Report::graph`].
    pub graphs: KeepGraphs,
}

impl Options {
    #[must_use]
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            entries: Vec::new(),
            base: None,
            changed: None,
            uncommitted: true,
            types: true,
            strict: false,
            trace: Vec::new(),
            globals: Vec::new(),
            inputs: Vec::new(),
            links: Vec::new(),
            repos: Vec::new(),
            graphs: KeepGraphs::None,
        }
    }

    #[must_use]
    pub fn entry(mut self, name: impl Into<String>, entry: Entry) -> Self {
        self.entries.push((name.into(), entry));
        self
    }

    #[must_use]
    pub fn base(mut self, base: impl Into<String>) -> Self {
        self.base = Some(base.into());
        self
    }

    #[must_use]
    pub fn changed(mut self, changed: Vec<PathBuf>) -> Self {
        self.changed = Some(changed);
        self
    }

    #[must_use]
    pub fn uncommitted(mut self, uncommitted: bool) -> Self {
        self.uncommitted = uncommitted;
        self
    }

    #[must_use]
    pub fn types(mut self, types: bool) -> Self {
        self.types = types;
        self
    }

    #[must_use]
    pub fn globals(mut self, globs: Vec<String>) -> Self {
        self.globals = globs;
        self
    }

    #[must_use]
    pub fn inputs(mut self, entry: impl Into<String>, globs: Vec<String>) -> Self {
        self.inputs.push((entry.into(), globs));
        self
    }

    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.push(link);
        self
    }

    #[must_use]
    pub fn repo(mut self, repo: Repo) -> Self {
        self.repos.push(repo);
        self
    }

    #[must_use]
    pub fn graphs(mut self, graphs: KeepGraphs) -> Self {
        self.graphs = graphs;
        self
    }
}

/// The outcome for one entry. Paths are relative to `cwd`, with `/` separators.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntryReport {
    pub name: String,
    /// Every file the entry reaches on either revision, sorted.
    pub files: Vec<String>,
    /// The changed inputs that affect the entry, sorted. A runtime diff can exclude unused re-exports.
    pub hits: Vec<String>,
    /// The shortest import chain from an entry root to a changed file; empty when not hit.
    pub chain: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub selected: bool,
    /// Origin and revision of the shortest explanation.
    pub reason: Option<String>,
    pub revision: Option<String>,
    pub trace_steps: Vec<String>,
    /// Every edge on both revisions, when [`Options::graphs`] keeps this entry's graph.
    pub(crate) graph: Option<explain::EntryGraph>,
}

impl EntryReport {
    #[must_use]
    pub fn is_hit(&self) -> bool {
        self.selected
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Report {
    /// The changed files considered, sorted.
    pub changed: Vec<String>,
    pub entries: Vec<EntryReport>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid trace: {0}")]
    Trace(String),
    #[error("invalid link {index}: {message}")]
    Link { index: usize, message: String },
    #[error("pass `base` or `changed`")]
    NoChanges,
    #[error("`base` needs a git repository at {0}")]
    NotARepository(PathBuf),
    #[error(
        "no merge base with {0}: this is a shallow clone. Fetch history first (actions/checkout `fetch-depth: 0`, or `git fetch --unshallow`)"
    )]
    ShallowClone(String),
    #[error("invalid glob {glob}: {message}")]
    Glob { glob: String, message: String },
    #[error("entry not found: {0}")]
    EntryNotFound(PathBuf),
    #[error(
        "{config} extends {extends}, which does not exist; generate it first (for example `svelte-kit sync` or `nuxi prepare`)"
    )]
    MissingExtends { config: PathBuf, extends: PathBuf },
    #[error("invalid tsconfig {path}: {message}")]
    Tsconfig { path: PathBuf, message: String },
    #[error("git {command} failed: {stderr}")]
    Git { command: String, stderr: String },
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

/// Builds each entry's graph and reports which entries the changed files reach.
///
/// # Errors
///
/// Fails when neither `base` nor `changed` is given, an entry or tsconfig is missing or
/// invalid, or a git command fails.
pub fn analyze(options: &Options) -> Result<Report, Error> {
    let cwd = dunce::canonicalize(&options.cwd).map_err(|source| Error::Io { path: options.cwd.clone(), source })?;
    let git = Git::discover(&cwd);
    let root = git.as_ref().map_or_else(|| cwd.clone(), |git| git.root().to_path_buf());
    let entries: Vec<(&str, Entry)> =
        options.entries.iter().map(|(name, entry)| (name.as_str(), entry.clone().absolute(&cwd))).collect();

    let fork_point = match (&options.base, &git) {
        (Some(base), Some(git)) => Some(git.merge_base(base)?),
        (Some(_), None) => return Err(Error::NotARepository(cwd)),
        (None, _) => None,
    };
    let since_fork = match (&options.changed, &fork_point, &git) {
        (None, Some(commit), Some(git)) => Some(git.changed_since(commit, options.uncommitted)?),
        _ => None,
    };
    let mut changed: Vec<PathBuf> = match (&options.changed, &since_fork, &options.base, &fork_point, &git) {
        (Some(changed), ..) => changed.iter().map(|path| absolute(&cwd, path)).collect(),
        (None, Some(since_fork), Some(base), Some(commit), Some(git)) => {
            git.still_different(base, commit, since_fork.clone(), options.uncommitted)?
        }
        _ => return Err(Error::NoChanges),
    };
    changed.sort();
    changed.dedup();

    let base_tree = match (&fork_point, &git) {
        (Some(commit), Some(git)) => {
            // Every path that differs from the fork point is read from it, including those
            // `still_different` dropped from `changed`.
            let differs = match since_fork {
                Some(since_fork) if options.uncommitted => since_fork.into_iter().collect(),
                _ => git.changed_since(commit, true)?.into_iter().collect(),
            };
            Some(GitTree::load(git, commit, differs)?)
        }
        _ => None,
    };
    for edge in &options.trace {
        if edge.revision.as_deref().is_some_and(|r| !matches!(r, "head" | "base"))
            || [&edge.from, &edge.to].iter().any(|p| p.as_os_str().is_empty() || !absolute(&cwd, p).starts_with(&root))
        {
            return Err(Error::Trace(format!("invalid edge {} -> {}", edge.from.display(), edge.to.display())));
        }
    }
    let mut repos = Vec::new();
    let mut foreign = Vec::new();
    for repo in &options.repos {
        let path = absolute(&cwd, &repo.path);
        let path = dunce::canonicalize(&path).map_err(|source| Error::Io { path, source })?;
        let mut files: Vec<_> = match (&repo.changed, repo.base.as_ref().or(options.base.as_ref())) {
            (Some(files), _) => files.iter().map(|file| absolute(&path, file)).collect(),
            (None, Some(base)) => {
                let git = Git::discover(&path).ok_or_else(|| Error::NotARepository(path.clone()))?;
                let fork = git.merge_base(base)?;
                let since_fork = git.changed_since(&fork, options.uncommitted)?;
                git.still_different(base, &fork, since_fork, options.uncommitted)?
            }
            (None, None) => Vec::new(),
        };
        files.retain(|file| file.starts_with(&path));
        if options.changed.is_some() {
            files.extend(changed.iter().filter(|file| file.starts_with(&path)).cloned());
        }
        files.sort();
        files.dedup();
        foreign.extend(files.iter().cloned());
        repos.push(Arc::new(Checkout { name: repo.name.clone(), path, changed: files }));
    }
    let links = Links::compile(&options.links, &repos, &cwd)?;
    // Lockfile and manifest analysis belongs to the primary checkout only.
    foreign.extend(changed.extract_if(.., |path| links.is_foreign(&root, path)));
    foreign.sort();
    foreign.dedup();
    let scope = Scope { cwd: &cwd, root: &root, links, foreign, git: git.as_ref() };
    if !options.uncommitted
        && let (Some(_), Some(git)) = (&fork_point, &git)
    {
        let dirty = git.changed_since("HEAD", true)?;
        let tree = GitTree::load(git, "HEAD", dirty.into_iter().collect())?;
        return analyze_trees(options, &scope, &entries, changed, tree, base_tree);
    }
    analyze_trees(options, &scope, &entries, changed, Disk::new(), base_tree)
}

struct Scope<'a> {
    cwd: &'a Path,
    root: &'a Path,
    links: Links,
    /// Changed files of the other repositories.
    foreign: Vec<PathBuf>,
    git: Option<&'a Git>,
}

fn analyze_trees(
    options: &Options,
    scope: &Scope<'_>,
    entries: &[(&str, Entry)],
    mut changed: Vec<PathBuf>,
    tree: impl Source,
    base_tree: Option<GitTree>,
) -> Result<Report, Error> {
    let bindings = base_tree
        .as_ref()
        .filter(|_| !options.types && entries.iter().any(|(_, e)| matches!(e, Entry::Files(_))))
        .map(|base| bindings::compare(&tree, base, &changed))
        .unwrap_or_default();
    let head_cache = ParseCache::new(!bindings.is_empty());
    let base_cache = ParseCache::new(!bindings.is_empty());
    // Two committed snapshots can both differ from disk *and* from one another.
    let cache = if options.uncommitted { &head_cache } else { &base_cache };
    let Scope { cwd, root, links, foreign, git } = scope;
    let locks = lockfile::compare(root, &tree, base_tree.as_ref(), &changed);
    let shared = Shared {
        root,
        cwd,
        types: options.types,
        trace: &options.trace,
        links,
        foreign,
        git: *git,
        pnpm_links: &locks.pnpm_links,
    };
    let head = Walker::new(tree, &head_cache, "head", &shared);
    let base = base_tree.map(|tree| Walker::new(tree, cache, "base", &shared));
    for (_, entry) in entries {
        ensure_exists(entry, head.source(), base.as_ref().map(Walker::source))?;
    }
    changed.extend(graph::changed_dependencies(head.source(), base.as_ref().map(Walker::source), &changed));
    // Another repository's lockfile and manifests say nothing about what is installed here.
    changed.extend(foreign.iter().cloned());
    changed.sort();
    changed.dedup();
    // git lists a moved submodule pointer as its directory: every file below it changed.
    let is_dir = |path: &PathBuf| {
        let dir = |source: &dyn FileSystem| source.metadata(path).is_ok_and(|metadata| metadata.is_dir());
        dir(head.source()) || base.as_ref().is_some_and(|base| dir(base.source()))
    };
    let dirs: Vec<PathBuf> = changed.iter().filter(|path| is_dir(path)).cloned().collect();

    let globals = globs(cwd, &options.globals)?;
    // Entries share the walkers' caches, so running them side by side also spreads the
    // resolution work; `collect` keeps declaration order.
    let reports = entries
        .par_iter()
        .map(|(name, entry)| {
            let keep = options.graphs.keeps(name);
            let (head_graph, base_graph) = rayon::join(
                || head.build(entry, &bindings, keep),
                || base.as_ref().map(|base| base.build(entry, &bindings, keep)).transpose(),
            );
            let inputs = options.inputs.iter().filter(|(entry, _)| entry == name).flat_map(|(_, globs)| globs);
            let inputs = globs(cwd, &inputs.cloned().collect::<Vec<_>>())?;
            let matched = |path: &PathBuf| globals.is_match(path) || inputs.is_match(path);
            let (head_graph, base_graph) = (head_graph?, base_graph?);
            let mut report =
                report(name, cwd, &changed, &dirs, &head_graph, base_graph.as_ref(), matched, &locks, options.strict);
            if keep {
                let mut marked = changed.clone();
                for graph in std::iter::once(&head_graph).chain(base_graph.as_ref()) {
                    marked.extend(graph.files.iter().filter(|p| dirs.iter().any(|dir| p.starts_with(dir))).cloned());
                }
                report.graph = Some(explain::EntryGraph::new(cwd, &marked, &head_graph, base_graph.as_ref()));
            }
            Ok(report)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let changed = changed.iter().filter(|path| !manifest::is_dependency_node(path));
    Ok(Report { changed: changed.map(|path| relative(cwd, path)).collect(), entries: reports })
}

/// Every entry path must exist on at least one side of the diff: an entry the change adds
/// or deletes is fine, a typo is not.
fn ensure_exists(entry: &Entry, head: &impl Source, base: Option<&GitTree>) -> Result<(), Error> {
    let exists = |path: &Path| head.metadata(path).is_ok() || base.is_some_and(|base| base.metadata(path).is_ok());
    let paths = match entry {
        Entry::Tsconfig(path) => std::slice::from_ref(path),
        Entry::Files(files) => files.as_slice(),
    };
    match paths.iter().find(|path| !exists(path)) {
        Some(missing) => Err(Error::EntryNotFound(missing.clone())),
        None => Ok(()),
    }
}

/// Whether `path` is a glob rather than a literal path.
#[must_use]
pub fn is_glob(path: &str) -> bool {
    path.contains(['*', '?', '[', ']', '{', '}'])
}

/// An entry's paths with each glob replaced by the files it matches (see [`expand`]).
///
/// A path that exists is taken literally, so `app/[id]/page.tsx` stays itself. A glob that
/// matches nothing stays as written, so the analysis reports it as a missing entry.
///
/// # Errors
///
/// [`Error::Glob`] for an invalid glob, or the errors of listing the work tree.
pub fn expand_entry_paths(cwd: &Path, paths: Vec<String>) -> Result<Vec<String>, Error> {
    let mut expanded = Vec::with_capacity(paths.len());
    for path in paths {
        if is_glob(&path) && !cwd.join(&path).exists() {
            let files = expand(cwd, std::slice::from_ref(&path), &[])?;
            if !files.is_empty() {
                expanded.extend(files);
                continue;
            }
        }
        expanded.push(path);
    }
    Ok(expanded)
}

/// Files matching any `include` glob and no `exclude` glob, relative to `cwd`, sorted.
///
/// Globs are relative to `cwd`. Inside a git work tree the candidates are tracked and untracked
/// files git does not ignore; elsewhere every file under `cwd` outside `node_modules` and `.git`.
pub fn expand(cwd: &Path, include: &[String], exclude: &[String]) -> Result<Vec<String>, Error> {
    let cwd = dunce::canonicalize(cwd).map_err(|source| Error::Io { path: cwd.to_path_buf(), source })?;
    let candidates = match Git::discover(&cwd) {
        Some(git) => git.files(&cwd)?,
        None => Disk::new().files_under(&cwd),
    };
    let include = globs(&cwd, include)?;
    let exclude = globs(&cwd, exclude)?;
    let mut matched: Vec<String> = candidates
        .iter()
        .filter(|path| include.is_match(path) && !exclude.is_match(path))
        .map(|path| relative(&cwd, path))
        .collect();
    matched.sort();
    Ok(matched)
}

fn globs(cwd: &Path, patterns: &[String]) -> Result<GlobSet, Error> {
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in patterns {
        let text = tsconfig::normalize(&cwd.join(pattern)).to_string_lossy().replace('\\', "/");
        let glob = globset::GlobBuilder::new(&text)
            .literal_separator(true)
            .build()
            .map_err(|error| Error::Glob { glob: pattern.clone(), message: error.to_string() })?;
        builder.add(glob);
    }
    builder.build().map_err(|error| Error::Glob { glob: patterns.join(", "), message: error.to_string() })
}

#[expect(clippy::too_many_arguments, reason = "report joins two revision graphs with four change sources")]
fn report(
    name: &str,
    cwd: &Path,
    changed: &[PathBuf],
    dirs: &[PathBuf],
    head: &Graph,
    base: Option<&Graph>,
    matched: impl Fn(&PathBuf) -> bool,
    locks: &lockfile::Impact,
    strict: bool,
) -> EntryReport {
    use std::collections::BTreeSet;
    let graphs = [Some(("head", head)), base.map(|g| ("base", g))];
    let mut files = BTreeSet::new();
    let mut hits = BTreeSet::new();
    let mut diagnostics = Vec::new();
    type Explanation = (Vec<PathBuf>, &'static str, Option<&'static str>, Vec<String>);
    let mut explanation: Option<Explanation> = None;
    let mut consider = |chain: Vec<PathBuf>, reason, revision, steps| {
        if explanation.as_ref().is_none_or(|(old, ..)| chain.len() < old.len()) {
            explanation = Some((chain, reason, revision, steps));
        }
    };
    for path in changed {
        if matched(path) || locks.broad.contains(path) {
            hits.insert(relative(cwd, path));
            consider(vec![path.clone()], if matched(path) { "input" } else { "lockfile" }, None, vec![]);
        }
    }
    for (side, graph) in graphs.into_iter().flatten() {
        files.extend(graph.files.iter().filter(|p| !manifest::is_dependency_node(p)).map(|p| relative(cwd, p)));
        for (file, expression) in &graph.unknown {
            diagnostics.push(Diagnostic {
                file: relative(cwd, file),
                expression: expression.clone(),
                revision: side.into(),
            });
        }
        for path in changed {
            if let Some(chain) = graph.chain(path) {
                let steps: Vec<_> =
                    chain.iter().filter(|p| graph.traced.contains(*p)).map(|p| relative(cwd, p)).collect();
                let reason = match () {
                    () if !steps.is_empty() => "trace",
                    () if chain.iter().any(|p| graph.linked.contains(p)) => "link",
                    () => "graph",
                };
                hits.insert(relative(cwd, path));
                consider(chain, reason, Some(side), steps);
            }
        }
        for dir in dirs {
            let below = graph.files.iter().filter(|path| path.starts_with(dir) && *path != dir);
            if let Some(mut chain) = below.filter_map(|path| graph.chain(path)).min_by_key(Vec::len) {
                hits.insert(relative(cwd, dir));
                chain.push(dir.clone());
                consider(chain, "graph", Some(side), vec![]);
            }
        }
        for lock in &locks.scoped {
            if let Some(dir) = lock.parent()
                && let Some(file) = graph.files.iter().find(|p| p.starts_with(dir))
                && let Some(mut chain) = graph.chain(file)
            {
                hits.insert(relative(cwd, lock));
                chain.push(lock.clone());
                consider(chain, "lockfile", Some(side), vec![]);
            }
        }
        let direct = locks.dependencies.iter().filter_map(|(node, lock)| Some((graph.chain(node)?, lock)));
        for (mut chain, lock) in direct.chain(graph.propagated_locks()) {
            hits.insert(relative(cwd, lock));
            chain.push(lock.clone());
            consider(chain, "lockfile", Some(side), vec![]);
        }
    }
    diagnostics.sort_by(|a, b| (&a.file, &a.expression, &a.revision).cmp(&(&b.file, &b.expression, &b.revision)));
    diagnostics.dedup();
    let fallback = strict && !changed.is_empty() && hits.is_empty() && !diagnostics.is_empty();
    let selected = !hits.is_empty() || fallback;
    let (chain, reason, revision, trace_steps) = match explanation {
        Some((paths, reason, revision, steps)) => {
            (paths.iter().map(|p| relative(cwd, p)).collect(), Some(reason.into()), revision.map(str::to_owned), steps)
        }
        None if fallback => (vec![], Some("unknown".into()), None, vec![]),
        None => (vec![], None, None, vec![]),
    };
    EntryReport {
        name: name.into(),
        files: files.into_iter().collect(),
        hits: hits.into_iter().collect(),
        chain,
        selected,
        diagnostics,
        reason,
        revision,
        trace_steps,
        graph: None,
    }
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    tsconfig::normalize(&cwd.join(path))
}

/// `path` relative to `cwd`, climbing with `..` when it lies outside, `/`-separated.
fn relative(cwd: &Path, path: &Path) -> String {
    let base: Vec<Component<'_>> = cwd.components().collect();
    let target: Vec<Component<'_>> = path.components().collect();
    let shared = base.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let ups = base.len().saturating_sub(shared);
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_owned(), ups).collect();
    parts.extend(target.iter().skip(shared).map(|part| part.as_os_str().to_string_lossy().into_owned()));
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_climb_out_of_cwd() {
        assert_eq!(relative(Path::new("/repo/pkg"), Path::new("/repo/pkg/src/a.ts")), "src/a.ts");
        assert_eq!(relative(Path::new("/repo/pkg"), Path::new("/repo/server/a.ts")), "../server/a.ts");
    }

    #[test]
    fn a_single_json_path_is_a_tsconfig() {
        assert_eq!(Entry::from_paths(vec!["tsconfig.json".into()]), Entry::Tsconfig("tsconfig.json".into()));
        assert_eq!(Entry::from_paths(vec!["a.ts".into()]), Entry::Files(vec!["a.ts".into()]));
    }
}
