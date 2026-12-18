use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use oxc_resolver::{
    ResolveError, ResolveOptions, ResolverGeneric, TsconfigDiscovery, TsconfigOptions, TsconfigReferences,
};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::bindings::{Binding, Changes};
use crate::git::Git;
use crate::imports::{self, Kind, Specifier};
use crate::links::{Links, Target};
use crate::lockfile::PnpmLinks;
use crate::manifest::{self, Manifests};
use crate::source::{self, Source};
use crate::tsconfig;
use crate::workspace::Workspace;
use crate::{Entry, Error, TraceEdge};

/// Parsed module requests per file. Files identical to the working tree share one entry
/// across revisions; the rest are cached per revision.
#[derive(Default)]
pub(crate) struct ParseCache {
    bindings: bool,
    disk: Mutex<FxHashMap<PathBuf, Arc<[Specifier]>>>,
    revision: Mutex<FxHashMap<PathBuf, Arc<[Specifier]>>>,
}

impl ParseCache {
    pub(crate) fn new(bindings: bool) -> Self {
        Self { bindings, ..Self::default() }
    }
    fn specifiers<S: Source>(&self, source: &S, path: &Path) -> Arc<[Specifier]> {
        let map = if source.matches_disk(path) { &self.disk } else { &self.revision };
        // Poison means another parser panicked; the map still only holds complete entries.
        if let Some(cached) = map.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            return Arc::clone(cached);
        }
        let parsed: Arc<[Specifier]> = match source.read_to_string(path) {
            Ok(text) if imports::is_parseable(path) => imports::extract(path, &text, self.bindings).into(),
            Err(error) if imports::is_parseable(path) => Arc::from([Specifier {
                request: format!("cannot read source: {error}").into(),
                type_only: false,
                kind: Kind::Unknown,
            }]),
            _ => Arc::from([]),
        };
        map.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf(), Arc::clone(&parsed));
        parsed
    }
}

/// Every node an entry reaches, with the breadth-first parent of each so the shortest
/// import chain to any node can be read back. A node is a file, or a dependency declared
/// in a `package.json` (see [`manifest::dependency_node`]).
#[derive(Debug, Default)]
pub(crate) struct Graph {
    pub(crate) files: Vec<PathBuf>,
    parents: Vec<Option<usize>>,
    precise: FxHashMap<PathBuf, Option<Vec<PathBuf>>>,
    index: FxHashMap<PathBuf, usize>,
    pub(crate) unknown: Vec<(PathBuf, String)>,
    /// First importer that couldn't follow each (dependency node, lockfile) to source.
    propagated: BTreeMap<(PathBuf, PathBuf), usize>,
    /// Target node of each trace edge chosen by the breadth-first walk.
    pub(crate) traced: FxHashSet<PathBuf>,
    /// Likewise for each link.
    pub(crate) linked: FxHashSet<PathBuf>,
    /// Every edge, not only the breadth-first tree, when the caller keeps the graph.
    pub(crate) edges: Option<Vec<(usize, usize, EdgeKind)>>,
}

/// Why one node depends on another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum EdgeKind {
    Import,
    Link,
    Trace,
}

impl Graph {
    fn insert(&mut self, path: PathBuf, parent: Option<usize>) -> Option<usize> {
        if self.index.contains_key(&path) {
            return None;
        }
        let id = self.files.len();
        self.index.insert(path.clone(), id);
        self.files.push(path);
        self.parents.push(parent);
        Some(id)
    }

    /// Inserts `path` below `parent`, recording the edge even when `path` is already known.
    fn link(&mut self, path: PathBuf, parent: usize, kind: EdgeKind) -> Option<usize> {
        if let Some(edges) = &mut self.edges {
            edges.push((parent, self.index.get(&path).copied().unwrap_or(self.files.len()), kind));
        }
        self.insert(path, Some(parent))
    }

    /// The nodes an entry starts from.
    pub(crate) fn roots(&self) -> impl Iterator<Item = usize> + '_ {
        self.parents.iter().enumerate().filter(|(_, parent)| parent.is_none()).map(|(id, _)| id)
    }

    /// The import chain from an entry root to `path`, root first.
    pub(crate) fn chain(&self, path: &Path) -> Option<Vec<PathBuf>> {
        if let Some(chain) = self.precise.get(path) {
            return chain.clone();
        }
        self.file_chain(path)
    }

    /// The shortest chain to the dependency node itself could go through a
    /// different, fully resolved subpath. Explain the request that needed the fallback.
    pub(crate) fn propagated_locks(&self) -> impl Iterator<Item = (Vec<PathBuf>, &PathBuf)> {
        self.propagated.iter().filter_map(|((node, lock), parent)| {
            let mut chain = self.file_chain(self.files.get(*parent)?)?;
            chain.push(node.clone());
            Some((chain, lock))
        })
    }

    fn file_chain(&self, path: &Path) -> Option<Vec<PathBuf>> {
        let mut current = *self.index.get(path)?;
        let mut chain = vec![self.files.get(current)?.clone()];
        while let Some(parent) = self.parents.get(current).copied().flatten() {
            chain.push(self.files.get(parent)?.clone());
            current = parent;
        }
        chain.reverse();
        Some(chain)
    }
}

type Consumers = FxHashMap<PathBuf, Vec<(usize, Option<Arc<Binding>>)>>;

impl Graph {
    /// Walk *every* incoming edge of the changed export, including paths through
    /// different barrels and aliases. Opaque consumers retain ordinary reachability.
    fn binding_chain(&self, changed: &Path, names: &[String], consumers: &Consumers) -> Option<Vec<PathBuf>> {
        use std::collections::VecDeque;
        let mut queue: VecDeque<_> = names.iter().map(|name| (name.clone(), vec![changed.to_owned()])).collect();
        let mut seen = FxHashSet::default();
        let mut best = None;
        while let Some((symbol, suffix)) = queue.pop_front() {
            let file = suffix.last()?;
            if !seen.insert((file.clone(), symbol.clone())) {
                continue;
            }
            if self.index.get(file).and_then(|i| self.parents.get(*i)).is_some_and(Option::is_none) {
                let path: Vec<_> = suffix.into_iter().rev().collect();
                if best.as_ref().is_none_or(|old: &Vec<_>| path.len() < old.len()) {
                    best = Some(path);
                }
                continue;
            }
            for (id, binding) in consumers.get(file).into_iter().flatten() {
                let parent = self.files.get(*id)?;
                let mut forward = |name: &str| {
                    let mut path = suffix.clone();
                    path.push(parent.clone());
                    queue.push_back((name.to_owned(), path));
                };
                match binding.as_deref() {
                    Some(Binding::Star) => {
                        if symbol != "default" {
                            forward(&symbol);
                        }
                    }
                    Some(Binding::Aliases(pairs)) => {
                        for (_, alias) in pairs.iter().filter(|(name, _)| name == &symbol) {
                            forward(alias);
                        }
                    }
                    Some(Binding::Names(names)) if !names.contains(&symbol) => {}
                    _ => {
                        let mut path = self.file_chain(parent)?;
                        path.extend(suffix.iter().rev().cloned());
                        if best.as_ref().is_none_or(|old| path.len() < old.len()) {
                            best = Some(path);
                        }
                    }
                }
            }
        }
        best
    }
}

/// Frontiers smaller than this are walked on the calling thread.
const PARALLEL_FRONTIER: usize = 64;

const EXTENSIONS: [&str; 10] = [".ts", ".tsx", ".d.ts", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".json"];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Mode {
    require: bool,
    types: bool,
}

fn resolve_options(root: &Path, context: &Context, mode: Mode) -> ResolveOptions {
    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>();
    let mut condition_names = context.conditions.clone();
    condition_names.extend(owned(&[if mode.require { "require" } else { "import" }, "node", "default"]));
    if mode.types {
        condition_names.push("types".to_owned());
    }
    let runtime = if mode.types && !mode.require { vec!["module", "main"] } else { vec!["main", "module"] };
    let main_fields = if mode.types { ["types", "typings"].into_iter().chain(runtime).collect() } else { runtime };
    let mut options = ResolveOptions {
        cwd: Some(root.to_path_buf()),
        tsconfig: match &context.tsconfig {
            _ if context.unreadable_tsconfig => None,
            Some(config_file) => Some(TsconfigDiscovery::Manual(TsconfigOptions {
                config_file: config_file.clone(),
                references: TsconfigReferences::Auto,
            })),
            None => Some(TsconfigDiscovery::Auto),
        },
        condition_names,
        extensions: EXTENSIONS.iter().filter(|s| mode.types || **s != ".d.ts").map(|s| (*s).into()).collect(),
        extension_alias: vec![
            (".js".into(), owned(&[".ts", ".tsx", ".d.ts", ".js"])),
            (".jsx".into(), owned(&[".tsx", ".jsx"])),
            (".mjs".into(), owned(&[".mts", ".d.mts", ".mjs"])),
            (".cjs".into(), owned(&[".cts", ".d.cts", ".cjs"])),
        ],
        main_fields: owned(&main_fields),
        builtin_modules: true,
        ..ResolveOptions::default()
    };
    if !mode.types {
        for (extension, aliases) in &mut options.extension_alias {
            // The emitted file is the runtime input when it exists alongside the TS source.
            aliases.sort_by_key(|ext| ext != extension);
            aliases.retain(|ext| !ext.starts_with(".d."));
        }
    }
    options
}

/// Files inside the repository and outside `node_modules` are followed; packages are not.
pub(crate) fn is_followed(root: &Path, path: &Path) -> bool {
    path.starts_with(root) && !path.components().any(|part| part.as_os_str() == "node_modules")
}

/// A bare specifier's package name: `@scope/pkg/sub` → `@scope/pkg`, `pkg/sub` → `pkg`.
/// `None` for relative, absolute, `#imports`, URL and `node:` requests.
fn package_name(request: &str) -> Option<&str> {
    if request.starts_with(['.', '/', '#']) || request.contains(':') {
        return None;
    }
    let mut parts = request.splitn(3, '/');
    let first = parts.next()?;
    let end = if first.starts_with('@') { first.len() + 1 + parts.next()?.len() } else { first.len() };
    request.get(..end)
}

/// One way of resolving requests: an entry tsconfig (its `paths`, `baseUrl` and conditions),
/// or `None` for each file's nearest tsconfig.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Context {
    tsconfig: Option<PathBuf>,
    conditions: Vec<String>,
    /// The nearest tsconfig does not load (say it extends a file a build generates), so
    /// relative imports resolve without it rather than not at all.
    unreadable_tsconfig: bool,
    jsx: tsconfig::Jsx,
}

/// A file under one resolution context.
type EdgeKey = (Arc<Context>, PathBuf);

#[derive(Default)]
struct Dependencies {
    bindings: FxHashMap<PathBuf, Arc<Binding>>,
    files: Vec<PathBuf>,
    /// Dependencies a link declares.
    linked: Vec<PathBuf>,
    unknown: Vec<String>,
    propagated: Vec<(PathBuf, PathBuf)>,
}

#[derive(Default)]
struct FileConfig {
    paths: Vec<PathBuf>,
    conditions: Vec<String>,
    jsx: tsconfig::Jsx,
    error: Option<String>,
}

type ResolverCache<S> = FxHashMap<(Context, Mode), Arc<ResolverGeneric<S>>>;

/// What the walkers of both revisions have in common.
pub(crate) struct Shared<'a> {
    pub(crate) root: &'a Path,
    pub(crate) cwd: &'a Path,
    pub(crate) types: bool,
    pub(crate) trace: &'a [TraceEdge],
    pub(crate) links: &'a Links,
    pub(crate) pnpm_links: &'a PnpmLinks,
    pub(crate) foreign: &'a [PathBuf],
    /// Tells ignored build output from source in the working tree.
    pub(crate) git: Option<&'a Git>,
}

/// Builds entry graphs over one revision. Resolvers and each file's resolved dependencies
/// are kept for the whole analysis, so entries that share files resolve them once; both
/// maps are bounded by the files and tsconfigs of the repository.
pub(crate) struct Walker<'c, S: Source> {
    source: S,
    root: PathBuf,
    types: bool,
    parses: &'c ParseCache,
    manifests: Manifests,
    /// This revision's workspace packages, read from its own globs and manifests.
    workspace: Workspace,
    resolvers: Mutex<ResolverCache<S>>,
    configs: Mutex<FxHashMap<PathBuf, Arc<FileConfig>>>,
    trace: FxHashMap<PathBuf, Vec<PathBuf>>,
    links: &'c Links,
    pnpm_links: &'c PnpmLinks,
    foreign: &'c [PathBuf],
    edges: Mutex<FxHashMap<EdgeKey, Arc<Dependencies>>>,
    /// The repository opens a path under any letter case, so a resolved path may not be
    /// spelled the way git and the changed files spell it.
    folds_case: bool,
}

impl<'c, S: Source> Walker<'c, S> {
    pub(crate) fn new(source: S, parses: &'c ParseCache, revision: &str, shared: &Shared<'c>) -> Self {
        let mut traced: FxHashMap<PathBuf, Vec<PathBuf>> = FxHashMap::default();
        for edge in shared.trace.iter().filter(|e| e.revision.as_deref().is_none_or(|side| side == revision)) {
            let (from, to) = (crate::absolute(shared.cwd, &edge.from), crate::absolute(shared.cwd, &edge.to));
            traced.entry(from).or_default().push(to);
        }
        let workspace = Workspace::discover(&source, shared.root, shared.cwd, shared.git);
        Self {
            source,
            root: shared.root.to_path_buf(),
            types: shared.types,
            parses,
            manifests: Manifests::default(),
            workspace,
            resolvers: Mutex::default(),
            configs: Mutex::default(),
            trace: traced,
            links: shared.links,
            pnpm_links: shared.pnpm_links,
            foreign: shared.foreign,
            edges: Mutex::default(),
            folds_case: source::folds_case(shared.root),
        }
    }

    pub(crate) fn source(&self) -> &S {
        &self.source
    }

    fn resolver(&self, context: &Context, mode: Mode) -> Arc<ResolverGeneric<S>> {
        let mut resolvers = self.resolvers.lock().unwrap_or_else(PoisonError::into_inner);
        let resolver = resolvers.entry((context.clone(), mode)).or_insert_with(|| {
            Arc::new(ResolverGeneric::new_with_file_system(
                self.source.clone(),
                resolve_options(&self.root, context, mode),
            ))
        });
        Arc::clone(resolver)
    }

    /// The graph of one entry. Roots missing from this revision are skipped: the caller
    /// has checked that each exists on at least one side of the diff.
    pub(crate) fn build(&self, entry: &Entry, changes: &Changes, keep_edges: bool) -> Result<Graph, Error> {
        let mut graph = Graph { edges: keep_edges.then(Vec::new), ..Graph::default() };
        let mut frontier: Vec<(usize, Arc<Context>)> = Vec::new();
        match entry {
            Entry::Tsconfig(path) => {
                if self.source.metadata(path).is_err() {
                    return Ok(graph);
                }
                for project in tsconfig::load_projects(&self.source, path)? {
                    let context = Arc::new(Context {
                        tsconfig: Some(project.path),
                        conditions: project.conditions,
                        unreadable_tsconfig: false,
                        jsx: project.jsx,
                    });
                    for file in project.configs.into_iter().chain(project.roots) {
                        if let Some(id) = graph.insert(file, None) {
                            frontier.push((id, Arc::clone(&context)));
                        }
                    }
                }
            }
            Entry::Files(files) => {
                let context = Arc::new(Context {
                    tsconfig: None,
                    conditions: Vec::new(),
                    unreadable_tsconfig: false,
                    jsx: tsconfig::Jsx::default(),
                });
                for file in files.iter().filter(|file| self.source.metadata(file).is_ok()) {
                    if let Some(id) = graph.insert(file.clone(), None) {
                        frontier.push((id, Arc::clone(&context)));
                    }
                }
            }
        }

        let refine = !changes.is_empty() && matches!(entry, Entry::Files(_));
        let mut consumers = Consumers::default();
        while !frontier.is_empty() {
            let visit = |(id, context): &(usize, Arc<Context>)| {
                let file = graph.files.get(*id)?;
                Some((*id, Arc::clone(context), self.dependencies(context, file)))
            };
            // Fork-join costs more than it saves on a small frontier, or once its files are cached.
            let found: Vec<_> = if frontier.len() < PARALLEL_FRONTIER {
                frontier.iter().filter_map(visit).collect()
            } else {
                frontier.par_iter().filter_map(visit).collect()
            };
            frontier.clear();
            for (parent, context, dependencies) in found {
                let Some(file) = graph.files.get(parent) else { continue };
                for hit in &dependencies.propagated {
                    graph.propagated.entry(hit.clone()).or_insert(parent);
                }
                for expr in &dependencies.unknown {
                    graph.unknown.push((file.clone(), expr.clone()));
                }
                let traced = self.trace.get(file).cloned().unwrap_or_default();
                for dependency in &dependencies.files {
                    if refine {
                        consumers
                            .entry(dependency.clone())
                            .or_default()
                            .push((parent, dependencies.bindings.get(dependency).cloned()));
                    }
                    if let Some(id) = graph.link(dependency.clone(), parent, EdgeKind::Import) {
                        frontier.push((id, Arc::clone(&context)));
                    }
                }
                for dependency in &dependencies.linked {
                    if let Some(id) = graph.link(dependency.clone(), parent, EdgeKind::Link) {
                        graph.linked.insert(dependency.clone());
                        frontier.push((id, Arc::clone(&context)));
                    }
                }
                for dependency in traced {
                    if refine {
                        consumers.entry(dependency.clone()).or_default().push((parent, None));
                    }
                    if let Some(id) = graph.link(dependency.clone(), parent, EdgeKind::Trace) {
                        graph.traced.insert(dependency);
                        frontier.push((id, Arc::clone(&context)));
                    }
                }
            }
        }
        if refine {
            for (path, names) in changes.iter().filter(|(p, _)| graph.index.contains_key(*p)) {
                let chain = graph.binding_chain(path, names, &consumers);
                graph.precise.insert(path.clone(), chain);
            }
        }
        Ok(graph)
    }

    fn dependencies(&self, context: &Arc<Context>, file: &Path) -> Arc<Dependencies> {
        let key = (Arc::clone(context), file.to_path_buf());
        if let Some(cached) = self.edges.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Arc::clone(cached);
        }
        let resolved = Arc::new(self.resolve_all(context, file));
        self.edges.lock().unwrap_or_else(PoisonError::into_inner).insert(key, Arc::clone(&resolved));
        resolved
    }

    fn file_config(&self, dir: &Path) -> Arc<FileConfig> {
        let mut configs = self.configs.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(configs.entry(dir.into()).or_insert_with(|| {
            let mut config = FileConfig::default();
            if let Some(path) = dir
                .ancestors()
                .take_while(|p| p.starts_with(&self.root))
                .map(|p| p.join("tsconfig.json"))
                .find(|p| self.source.metadata(p).is_ok())
            {
                match tsconfig::resolution(&self.source, &path) {
                    Ok(resolution) => {
                        config.paths = resolution.configs;
                        config.conditions = resolution.conditions;
                        config.jsx = resolution.jsx;
                    }
                    Err(error) => {
                        config.paths.push(path);
                        config.error = Some(error.to_string());
                    }
                }
            }
            Arc::new(config)
        }))
    }

    fn resolve_all(&self, context: &Context, file: &Path) -> Dependencies {
        let mut deps = Dependencies::default();
        if !is_followed(&self.root, file) || self.links.is_foreign(&self.root, file) {
            return deps;
        }
        if self.source.symlink_metadata(file).is_ok_and(|m| m.is_symlink()) {
            if let Ok(target) = self.source.canonicalize(file)
                && is_followed(&self.root, &target)
            {
                deps.files.push(target);
            }
        } else if imports::is_parseable(file) {
            self.resolve_imports(context, file, &mut deps);
        }
        if !self.links.is_empty() && !manifest::is_dependency_node(file) {
            let targets = self.links.of_file(file, || match self.source.read_to_string(file) {
                Ok(text) => Some(text),
                Err(err) => {
                    deps.unknown.push(format!("cannot read source for content link: {err}"));
                    None
                }
            });
            for target in &targets {
                self.resolve_target(target, &mut deps);
            }
        }
        if self.folds_case {
            self.respell(&mut deps);
        }
        for found in [&mut deps.files, &mut deps.linked] {
            found.retain(|path| path != file);
            found.sort();
            found.dedup();
        }
        deps
    }

    /// Respells each dependency the filesystem matched only ignoring case as it is on disk, so it
    /// meets the changed file of that name, and reports it: git and a case-sensitive checkout
    /// do not resolve it.
    fn respell(&self, deps: &mut Dependencies) {
        for found in [&mut deps.files, &mut deps.linked] {
            for path in
                found.iter_mut().filter(|path| is_followed(&self.root, path) && !manifest::is_dependency_node(path))
            {
                if let Some(spelled) = self.source.spelling(&self.root, path) {
                    deps.unknown.push(format!(
                        "{} matches {} only on a case-insensitive filesystem",
                        crate::relative(&self.root, path),
                        crate::relative(&self.root, &spelled)
                    ));
                    *path = spelled;
                }
            }
        }
    }

    fn resolve_imports(&self, context: &Context, file: &Path, deps: &mut Dependencies) {
        let dir = file.parent().unwrap_or(&self.root);
        let local;
        let context = if context.tsconfig.is_none() {
            let config = self.file_config(dir);
            deps.files.extend(config.paths.iter().cloned());
            deps.unknown.extend(config.error.iter().cloned());
            local = Context {
                tsconfig: config.paths.first().cloned(),
                conditions: config.conditions.clone(),
                unreadable_tsconfig: config.error.is_some(),
                jsx: config.jsx.clone(),
            };
            &local
        } else {
            context
        };
        let specifiers = self.parses.specifiers(&self.source, file);
        // The automatic JSX runtime is an import the source never spells out.
        if matches!(file.extension().and_then(|s| s.to_str()), Some("tsx" | "jsx")) {
            let pragma = specifiers.iter().find(|s| s.kind == Kind::JsxImportSource).map(|s| &*s.request);
            if let Some(runtime) = context.jsx.runtime(pragma) {
                let spec = Specifier { request: runtime.into(), type_only: false, kind: Kind::Module };
                self.resolve_request(context, file, &spec, deps);
            }
        }
        let mut broad: FxHashSet<PathBuf> = deps.files.iter().cloned().collect();
        for spec in specifiers.iter().filter(|s| self.types || !s.type_only) {
            let start = deps.files.len();
            let request = &spec.request;
            match &spec.kind {
                Kind::Module | Kind::Bound(_) | Kind::Require | Kind::DynamicImport => {
                    self.resolve_request(context, file, spec, deps);
                }
                Kind::JsxImportSource => {}
                Kind::Unknown => deps.unknown.push(request.to_string()),
                Kind::File => {
                    let path = tsconfig::normalize(&dir.join(&**request));
                    // An inferred ancestor directory is a base for further path building.
                    if !file.starts_with(&path) {
                        self.resolve_path(&path, &mut deps.files);
                    }
                }
                Kind::Glob => self.resolve_glob(context, file, request, &[], deps),
                Kind::GlobExcept(excluded) => self.resolve_glob(context, file, request, excluded, deps),
                Kind::Context => self.resolve_context(dir, request, deps),
            }
            if !self.parses.bindings {
                continue;
            }
            for path in deps.files.get(start..).unwrap_or_default() {
                if let Kind::Bound(binding) = &spec.kind
                    && !broad.contains(path)
                {
                    let prior = deps.bindings.entry(path.clone()).or_insert_with(|| Arc::new(binding.clone()));
                    if prior.as_ref() == binding {
                        continue;
                    }
                }
                broad.insert(path.clone());
                deps.bindings.remove(path);
            }
        }
    }

    /// A module request, in every module kind the importing file may emit.
    fn resolve_request(&self, context: &Context, file: &Path, spec: &Specifier, deps: &mut Dependencies) {
        let dir = file.parent().unwrap_or(&self.root);
        let request = &spec.request;
        let ext = file.extension().and_then(|s| s.to_str());
        let static_import = matches!(spec.kind, Kind::Module | Kind::Bound(_));
        let require = spec.kind == Kind::Require || (static_import && matches!(ext, Some("cts" | "cjs")));
        // A TS static import can emit either module kind. Keep both runtime branches
        // for package specifiers when the file extension does not determine its emit.
        let ambiguous = static_import && matches!(ext, Some("ts" | "tsx")) && !request.starts_with('.');
        let modes: &[bool] = if ambiguous { &[false, true] } else { std::slice::from_ref(&require) };
        let linked = self.links.of_import(file, request);
        // A link naming the request overrides where a workspace package's source is.
        let workspace = linked.is_none();
        let mut resolved = false;
        for &require in modes {
            let mode = |types| Mode { require, types };
            if !spec.type_only {
                let resolver = self.resolver(context, Mode { require, types: false });
                resolved |= self.resolve_module(&resolver, mode(false), file, request, workspace, deps);
            }
            if self.types {
                let resolver = self.resolver(context, Mode { require, types: true });
                let typed = self.resolve_module(&resolver, mode(true), file, request, workspace, deps);
                if spec.type_only {
                    resolved |= typed;
                }
            }
        }
        // A linked request is accounted for even when nothing is there to resolve.
        if let Some(targets) = linked {
            resolved = true;
            for target in &targets {
                self.resolve_target(target, deps);
            }
        }
        if !resolved {
            deps.unknown.push(format!("unresolved module {request}"));
        }
        // Retain the alias as a graph input when a tracked symlink itself changes.
        if request.starts_with('.') {
            let path = tsconfig::normalize(&dir.join(&**request));
            deps.files.extend(
                path.ancestors()
                    .take_while(|p| p.starts_with(&self.root))
                    .filter(|p| self.source.symlink_metadata(p).is_ok_and(|m| m.is_symlink()))
                    .map(Path::to_owned),
            );
        }
    }

    /// The files a link target names in this revision. Outside the repository there is no
    /// tree to read, so a target there names the changed files it matches.
    fn resolve_target(&self, target: &Target<'_>, deps: &mut Dependencies) {
        let prefix = &target.prefix;
        let candidates = target.changed.or_else(|| self.links.is_foreign(&self.root, prefix).then_some(self.foreign));
        let matcher = match target.matcher() {
            Ok(matcher) => matcher,
            Err(err) => {
                deps.unknown.push(format!("invalid rendered link glob: {err}"));
                return;
            }
        };
        let matches = |path: &Path| {
            path.strip_prefix(prefix).is_ok_and(|rest| matcher.as_ref().is_none_or(|glob| glob.is_match(rest)))
        };
        if let Some(files) = candidates {
            deps.linked.extend(files.iter().filter(|path| matches(path)).cloned());
        } else if matcher.is_none() {
            self.resolve_path(prefix, &mut deps.linked);
        } else if is_followed(&self.root, prefix) {
            deps.linked.extend(self.source.files_under(prefix).into_iter().filter(|path| matches(path)));
        }
    }

    fn resolve_module(
        &self,
        resolver: &ResolverGeneric<S>,
        mode: Mode,
        file: &Path,
        request: &str,
        workspace: bool,
        deps: &mut Dependencies,
    ) -> bool {
        let resolution = resolver.resolve_file(file, request);
        if let Err(ResolveError::Builtin { .. }) = resolution {
            return true;
        }
        let bare = package_name(request);
        let package = bare.filter(|_| workspace).and_then(|name| self.workspace.package(name).map(|p| (name, p)));
        let found = &mut deps.files;
        let start = found.len();
        // A workspace package resolved to its ignored build output, to another revision's
        // layout through the working tree's `node_modules`, or not at all (before `install`)
        // is followed to its source in this revision.
        let mut unsourced = true;
        if let Ok(resolution) = &resolution
            && is_followed(&self.root, resolution.path())
        {
            let path = resolution.path();
            let built = package.is_some_and(|(_, package)| package.is_built(path));
            unsourced = package.is_some_and(|(_, package)| built || !package.contains(path));
            if !built {
                found.push(path.to_path_buf());
            }
            // Package exports and package imports depend on the manifest selecting the implementation.
            if (request.starts_with('#')
                || resolution.package_json().is_some_and(|pkg| bare.is_some() && pkg.name() == bare))
                && let Some(package) = resolution.package_json()
                && is_followed(&self.root, package.realpath())
            {
                found.push(package.realpath().to_path_buf());
                self.resolve_conditions(resolver, mode, package.realpath(), request, bare, found);
            }
        }
        let mut sourced = false;
        if let Some((name, package)) = package
            && unsourced
        {
            let sources = self.workspace.sources(&self.source, name, request);
            sourced = !sources.files.is_empty();
            if sourced {
                found.extend(sources.files.iter().cloned());
                found.push(package.manifest().to_path_buf());
            } else {
                let message = format!(
                    "workspace package {name} has no source to follow for {request}; declare one with a packageSource link"
                );
                if !deps.unknown.contains(&message) {
                    deps.unknown.push(message);
                }
            }
        }
        // An installed package, or one that does not resolve: the dependency its nearest manifest declares.
        if let Some(name) = bare
            && let Some(manifest) = self.manifests.declaring(&self.source, &self.root, file, name)
        {
            let node = manifest::dependency_node(&manifest, name);
            if let Some(links) = self.pnpm_links.get(&node) {
                let followed = package.and_then(|(_, package)| {
                    self.follows_sources(name, request, found.get(start..)?).then_some(package.manifest())
                });
                for (target, lock) in links {
                    if followed != Some(target.as_path()) {
                        deps.propagated.push((node.clone(), lock.clone()));
                    }
                }
            }
            found.push(node);
            return true;
        }
        if sourced {
            return true;
        }
        // An undeclared package hoisted beside a declared one: what the lockfile installs under its name.
        if bare.is_some()
            && let Ok(resolution) = &resolution
            && let Some(node) = manifest::hoisted_node_of(&self.root, resolution.path())
        {
            found.push(node);
        }
        resolution.is_ok()
    }

    /// Only this request's edges count. Another subpath of the same workspace
    /// package can resolve even when this one stops at generated output.
    fn follows_sources(&self, name: &str, request: &str, reached: &[PathBuf]) -> bool {
        let sources = self.workspace.sources(&self.source, name, request);
        sources.complete
            && sources.files.iter().any(|path| imports::is_implementation(path))
            && sources
                .files
                .iter()
                .all(|path| is_followed(&self.root, path) && imports::is_parseable(path) && reached.contains(path))
    }

    /// Every target of the `exports` or `imports` entry `request` matched, under any condition
    /// `mode` does not rule out.
    fn resolve_conditions(
        &self,
        resolver: &ResolverGeneric<S>,
        mode: Mode,
        manifest: &Path,
        request: &str,
        bare: Option<&str>,
        found: &mut Vec<PathBuf>,
    ) {
        let Some(dir) = manifest.parent() else { return };
        let fields = self.manifests.fields(&self.source, manifest);
        let (field, key, exports) = match bare {
            Some(name) if !request.starts_with('#') => {
                (&fields.exports, format!(".{}", request.get(name.len()..).unwrap_or_default()), true)
            }
            _ => (&fields.imports, request.to_owned(), false),
        };
        let Some(field) = field else { return };
        // The module kind and declaration mode are known; any other condition may be set.
        let mut skipped = vec![if mode.require { "import" } else { "require" }];
        if !mode.types {
            skipped.push("types");
        }
        for target in manifest::condition_targets(field, &key, exports, &skipped) {
            if let Ok(resolution) = resolver.resolve(dir, &target)
                && is_followed(&self.root, resolution.path())
            {
                found.push(resolution.path().to_path_buf());
            }
        }
    }

    /// The directory a root-relative glob (`/src/pages/*.ts`) starts from: Vite's project root,
    /// taken to be the directory of the file's nearest tsconfig, or the repository root.
    fn project_dir(&self, dir: &Path) -> PathBuf {
        let config = self.file_config(dir);
        config.paths.first().and_then(|path| path.parent()).map_or_else(|| self.root.clone(), Path::to_path_buf)
    }

    /// A file, or every file below a directory.
    fn resolve_path(&self, path: &Path, found: &mut Vec<PathBuf>) {
        match self.source.metadata(path) {
            Ok(metadata) if metadata.is_file() => found.push(path.to_path_buf()),
            Ok(metadata) if metadata.is_dir() && is_followed(&self.root, path) => {
                found.extend(self.source.files_under(path));
            }
            _ => {}
        }
    }

    /// `/src/…` is relative to the project, `./…` to the file; anything else is an alias the
    /// governing tsconfig's `paths` (or `baseUrl`) maps, to every target it lists.
    fn glob_patterns(&self, context: &Context, file: &Path, pattern: &str) -> Option<Vec<String>> {
        let dir = file.parent().unwrap_or(&self.root);
        if let Some(rest) = pattern.strip_prefix('/') {
            return Some(vec![self.project_dir(dir).join(rest).to_string_lossy().into_owned()]);
        }
        if pattern.starts_with("./") || pattern.starts_with("../") {
            return Some(vec![pattern.to_owned()]);
        }
        let resolver = self.resolver(context, Mode { require: false, types: false });
        let tsconfig = resolver.find_tsconfig(file).ok().flatten()?;
        let targets = tsconfig.resolve_path_alias_or_base_url(pattern);
        (!targets.is_empty()).then(|| targets.iter().map(|target| target.to_string_lossy().into_owned()).collect())
    }

    fn resolve_glob(
        &self,
        context: &Context,
        file: &Path,
        pattern: &str,
        excluded: &[String],
        deps: &mut Dependencies,
    ) {
        let dir = file.parent().unwrap_or(&self.root);
        let expand = |patterns: &mut Vec<String>, pattern: &str| match self.glob_patterns(context, file, pattern) {
            Some(expanded) => {
                patterns.extend(expanded);
                true
            }
            None => false,
        };
        let mut patterns = Vec::new();
        let mut exclusions = Vec::new();
        if !expand(&mut patterns, pattern) {
            return deps.unknown.push(format!("unresolved glob alias {pattern}"));
        }
        if let Some(unmapped) = excluded.iter().find(|excluded| !expand(&mut exclusions, excluded)) {
            return deps.unknown.push(format!("unresolved glob alias {unmapped}"));
        }
        let (globs, exclude) =
            match (tsconfig::glob_set(dir, &patterns, false), tsconfig::glob_set(dir, &exclusions, false)) {
                (Ok(globs), Ok(exclude)) => (globs, exclude),
                (Err(error), _) | (_, Err(error)) => {
                    return deps.unknown.push(format!("invalid glob {pattern}: {error}"));
                }
            };
        let base = tsconfig::static_prefix(dir, &patterns);
        if !is_followed(&self.root, &base) {
            return deps.unknown.push(format!("glob outside the repository {pattern}"));
        }
        deps.files.extend(
            self.source.files_under(&base).into_iter().filter(|path| globs.is_match(path) && !exclude.is_match(path)),
        );
    }

    /// A computed request: every file its glob matches, its `*` crossing directories.
    fn resolve_context(&self, dir: &Path, pattern: &str, deps: &mut Dependencies) {
        let globs = match tsconfig::context_glob(dir, pattern) {
            Ok(globs) => globs,
            Err(error) => return deps.unknown.push(format!("invalid glob {pattern}: {error}")),
        };
        let base = tsconfig::static_prefix(dir, &[pattern.to_owned()]);
        if !is_followed(&self.root, &base) {
            return deps.unknown.push(format!("computed request outside the repository {pattern}"));
        }
        deps.files.extend(self.source.files_under(&base).into_iter().filter(|path| globs.is_match(path)));
    }
}

/// Changed dependency nodes: for each changed `package.json`, the dependencies whose
/// version range differs between the two revisions. Without a base revision every
/// dependency of a changed manifest counts.
pub(crate) fn changed_dependencies<H: Source, B: Source>(
    head: &H,
    base: Option<&B>,
    changed: &[PathBuf],
) -> Vec<PathBuf> {
    let mut nodes = Vec::new();
    for path in changed.iter().filter(|path| path.file_name().is_some_and(|name| name == "package.json")) {
        let after = manifest::dependencies(head, path);
        let names: FxHashSet<String> = match base {
            Some(base) => {
                let before = manifest::dependencies(base, path);
                let mut names: FxHashSet<String> = after
                    .iter()
                    .filter(|(name, range)| before.get(*name) != Some(*range))
                    .map(|(name, _)| name.clone())
                    .collect();
                names.extend(before.keys().filter(|name| !after.contains_key(*name)).cloned());
                names
            }
            None => after.into_keys().collect(),
        };
        nodes.extend(names.iter().map(|name| manifest::dependency_node(path, name)));
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_of_bare_specifiers() {
        assert_eq!(package_name("zod"), Some("zod"));
        assert_eq!(package_name("lodash/fp"), Some("lodash"));
        assert_eq!(package_name("@scope/pkg/sub/path"), Some("@scope/pkg"));
        assert_eq!(package_name("./a"), None);
        assert_eq!(package_name("#internal"), None);
        assert_eq!(package_name("node:fs"), None);
        assert_eq!(package_name("@scope"), None);
    }
}
