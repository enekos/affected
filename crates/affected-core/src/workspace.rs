//! Workspace packages, read from the revision being walked.
//!
//! A bare import of a workspace package resolves through `node_modules`, which exists only
//! after `install`, and lands on whatever `main` or `exports` names, often a `dist/` that
//! exists only after a build. Neither says where the package's source is. The workspace
//! globs (`pnpm-workspace.yaml`, or `workspaces` in `package.json`) and each package's
//! manifest do, and they are read from the same revision as the importer, so a package the
//! diff adds, removes or renames resolves on each side as that side declares it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use crate::git::Git;
use crate::lockfile::yaml;
use crate::manifest;
use crate::source::Source;
use crate::tsconfig::{self, normalize};

/// Directories a build conventionally writes to. One counts as output only when git ignores
/// it or it is missing, so a committed `lib/` of hand-written code stays source.
const OUTPUT_DIRS: [&str; 3] = ["dist", "build", "lib"];
/// Manifest fields naming the package root's entry when there is no `exports`.
const ENTRY_FIELDS: [&str; 4] = ["main", "module", "types", "typings"];
/// Package tsconfigs that may declare where the build writes, most specific first.
const TSCONFIGS: [&str; 2] = ["tsconfig.build.json", "tsconfig.json"];
/// Extensions a build emits, stripped before looking for the source a file came from.
const EMITTED: [&str; 7] = [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs", ".jsx"];
/// Extensions a source file may have, in the order a source is preferred.
const SOURCES: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
/// Where a package conventionally keeps its source when no tsconfig says otherwise.
const SOURCE_DIR: &str = "src";

/// Source files per (package name, subpath).
type SourceCache = FxHashMap<(String, String), Arc<[PathBuf]>>;

/// One package the workspace globs match.
#[derive(Debug)]
pub(crate) struct Package {
    dir: PathBuf,
    manifest: PathBuf,
    exports: Option<Value>,
    /// `main`, `module`, `types` and `typings`, package-relative.
    entries: Vec<String>,
    /// The package tsconfig's `outDir` and the directory its sources live under.
    layout: Option<(PathBuf, PathBuf)>,
    /// Output directories that git ignores or that this revision lacks.
    built: Vec<PathBuf>,
}

/// The packages of one revision's workspace, by name.
#[derive(Debug, Default)]
pub(crate) struct Workspace {
    packages: FxHashMap<String, Package>,
    /// Package name by package directory, for lockfile importer directories.
    by_dir: FxHashMap<PathBuf, String>,
    /// Sources found per (package, subpath); bounded by the distinct requests in the graph.
    sources: Mutex<SourceCache>,
}

impl Workspace {
    /// The workspace the nearest workspace root at or above `cwd`, inside `root`, declares.
    /// Empty when there is none. `git` tells build output from source in the working tree.
    pub(crate) fn discover<S: Source>(source: &S, root: &Path, cwd: &Path, git: Option<&Git>) -> Self {
        let Some((dir, patterns)) = cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .find_map(|dir| globs(source, dir).map(|patterns| (dir.to_path_buf(), patterns)))
        else {
            return Self::default();
        };
        let mut manifests = matching_manifests(source, &dir, &patterns);
        manifests.sort();
        let mut packages: FxHashMap<String, Package> = FxHashMap::default();
        for path in manifests {
            let Some(package_dir) = path.parent().filter(|package_dir| *package_dir != dir) else { continue };
            let Some(value) =
                source.read_to_string(&path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok())
            else {
                continue;
            };
            let Some(name) = value.get("name").and_then(Value::as_str) else { continue };
            let entries =
                ENTRY_FIELDS.iter().filter_map(|field| value.get(*field)?.as_str()).map(package_relative).collect();
            let layout = TSCONFIGS
                .iter()
                .map(|config| package_dir.join(config))
                .filter(|config| source.metadata(config).is_ok())
                .find_map(|config| tsconfig::layout(source, &config));
            packages.entry(name.to_owned()).or_insert_with(|| Package {
                dir: package_dir.to_path_buf(),
                manifest: path.clone(),
                exports: value.get("exports").cloned(),
                entries,
                layout,
                built: Vec::new(),
            });
        }
        let (candidates, absent): (Vec<PathBuf>, Vec<PathBuf>) = packages
            .values()
            .flat_map(Package::output_roots)
            .partition(|dir| source.metadata(dir).is_ok_and(|metadata| metadata.is_dir()));
        // An output directory this revision lacks is reached only through the working tree's
        // `node_modules`, as the build there left it: it stands for this revision's source.
        let mut built = built(source, git, candidates);
        built.extend(absent);
        for package in packages.values_mut() {
            package.built = package.output_roots().into_iter().filter(|dir| built.contains(dir)).collect();
        }
        let by_dir = packages.iter().map(|(name, package)| (package.dir.clone(), name.clone())).collect();
        Self { packages, by_dir, sources: Mutex::default() }
    }

    pub(crate) fn package(&self, name: &str) -> Option<&Package> {
        self.packages.get(name)
    }

    /// Whether every entry point of the workspace package in lockfile-relative `dir`
    /// resolves to source in this revision, so imports of it already reach its own
    /// manifest's dependency nodes.
    pub(crate) fn follows_source<S: Source>(&self, source: &S, root: &Path, dir: &str) -> bool {
        let mut package_dir = root.to_path_buf();
        package_dir.extend(dir.split('/').filter(|segment| !segment.is_empty()));
        self.by_dir
            .get(&package_dir)
            .and_then(|name| self.packages.get(name))
            .is_some_and(|package| package.follows_source(source))
    }

    /// The source files standing for `request`, a subpath of workspace package `name`:
    /// empty when nothing maps.
    pub(crate) fn sources<S: Source>(&self, source: &S, name: &str, request: &str) -> Arc<[PathBuf]> {
        let Some(package) = self.packages.get(name) else { return Arc::from([]) };
        let subpath = format!(".{}", request.get(name.len()..).unwrap_or_default());
        let key = (name.to_owned(), subpath);
        // Poison means another reader panicked; the map still only holds complete entries.
        if let Some(cached) = self.sources.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Arc::clone(cached);
        }
        let found: Arc<[PathBuf]> = package.sources(source, &key.1).into();
        self.sources.lock().unwrap_or_else(PoisonError::into_inner).insert(key, Arc::clone(&found));
        found
    }
}

impl Package {
    pub(crate) fn manifest(&self) -> &Path {
        &self.manifest
    }

    /// Whether `path` lies inside this package.
    pub(crate) fn contains(&self, path: &Path) -> bool {
        path.starts_with(&self.dir)
    }

    /// Whether `path` lies in a build output directory that git ignores.
    pub(crate) fn is_built(&self, path: &Path) -> bool {
        self.built.iter().any(|dir| path.starts_with(dir))
    }

    fn output_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = OUTPUT_DIRS.iter().map(|dir| self.dir.join(dir)).collect();
        roots.extend(self.layout.as_ref().map(|(out_dir, _)| out_dir.clone()));
        roots.sort();
        roots.dedup();
        roots
    }

    /// The output directory `path` lies in, when that directory is ignored or missing.
    fn output_root<S: Source>(&self, source: &S, path: &Path) -> Option<PathBuf> {
        self.output_roots()
            .into_iter()
            .filter(|root| path.starts_with(root))
            .find(|root| self.built.contains(root) || source.metadata(root).is_err())
    }

    fn source_root(&self) -> PathBuf {
        self.layout.as_ref().map_or_else(|| self.dir.join(SOURCE_DIR), |(_, root_dir)| root_dir.clone())
    }

    /// Whether every `exports` target or entry field (and the conventional root entry)
    /// maps to source in this revision, so no import of the package stops at an opaque
    /// boundary that only its dependents' `link:` edge can reach.
    pub(crate) fn follows_source<S: Source>(&self, source: &S) -> bool {
        if let Some(exports) = &self.exports {
            let mut pending = vec![exports];
            let mut any = false;
            while let Some(value) = pending.pop() {
                match value {
                    Value::String(target) => {
                        if target == "./package.json" {
                            continue;
                        }
                        any = true;
                        let sourced = match target.split_once('*') {
                            Some((prefix, _)) => self.wildcard_has_source(source, prefix),
                            None => self.resolve_source(source, target).is_some(),
                        };
                        if !sourced {
                            return false;
                        }
                    }
                    Value::Array(items) => pending.extend(items.iter().filter(|item| !item.is_null())),
                    Value::Object(conditions) => pending.extend(conditions.values().filter(|item| !item.is_null())),
                    Value::Null => {}
                    _ => return false,
                }
            }
            any
        } else {
            self.entries.iter().all(|target| self.resolve_source(source, target).is_some())
                && !self.sources(source, ".").is_empty()
        }
    }

    /// Whether a wildcard `exports` prefix names a directory of source, mapping build output
    /// back to the source root just as `resolve_source` does for each file.
    fn wildcard_has_source<S: Source>(&self, source: &S, prefix: &str) -> bool {
        let dir = normalize(&self.dir.join(prefix));
        if !self.contains(&dir) {
            return false;
        }
        let is_dir = |path: &Path| source.metadata(path).is_ok_and(|metadata| metadata.is_dir());
        match self.output_root(source, &dir) {
            Some(output) => {
                let source_root = match &self.layout {
                    Some((out_dir, root_dir)) if *out_dir == output => root_dir.clone(),
                    _ => self.source_root(),
                };
                dir.strip_prefix(&output)
                    .is_ok_and(|rest| self.contains(&source_root.join(rest)) && is_dir(&source_root.join(rest)))
            }
            None => is_dir(&dir) && (dir != self.dir || probe(source, &self.dir.join("index")).is_some()),
        }
    }

    /// One `exports` target or entry field mapped to the source file it names in this revision.
    fn resolve_source<S: Source>(&self, source: &S, target: &str) -> Option<PathBuf> {
        let path = normalize(&self.dir.join(target));
        if !self.contains(&path) {
            return None;
        }
        match self.output_root(source, &path) {
            Some(output) => {
                let source_root = match &self.layout {
                    Some((out_dir, root_dir)) if *out_dir == output => root_dir.clone(),
                    _ => self.source_root(),
                };
                path.strip_prefix(&output).ok().and_then(|rest| probe(source, &source_root.join(rest)))
            }
            None => probe(source, &path),
        }
    }

    /// `exports` targets, or the entry fields, that are source; a target in build output maps
    /// to the file it was built from, through the tsconfig's `outDir` → `rootDir` or else
    /// `src/`; failing both, `src/index.*` or `src/<subpath>.*`.
    fn sources<S: Source>(&self, source: &S, subpath: &str) -> Vec<PathBuf> {
        let targets = match &self.exports {
            Some(exports) => manifest::condition_targets(exports, subpath, true, &[]),
            None if subpath == "." => self.entries.clone(),
            None => vec![subpath.to_owned()],
        };
        let mut found = Vec::new();
        for target in &targets {
            found.extend(self.resolve_source(source, target));
        }
        if found.is_empty() {
            let rest = subpath.strip_prefix("./").unwrap_or("index");
            found.extend(probe(source, &self.source_root().join(rest)));
        }
        found.sort();
        found.dedup();
        found
    }
}

/// `./x` for `x`, so manifest fields compare like `exports` targets.
fn package_relative(target: &str) -> String {
    if target.starts_with("./") { target.to_owned() } else { format!("./{target}") }
}

/// The source file `path` names: itself, the same name with a source extension in place of
/// an emitted one, or the extensionless path or its `index` with each source extension.
fn probe<S: Source>(source: &S, path: &Path) -> Option<PathBuf> {
    let is_file = |path: &Path| source.metadata(path).is_ok_and(|metadata| metadata.is_file());
    let text = path.to_string_lossy();
    let emitted = EMITTED.iter().find_map(|extension| text.strip_suffix(extension));
    if emitted.is_none() && is_file(path) {
        return Some(path.to_path_buf());
    }
    let stems = emitted.map(PathBuf::from).into_iter().chain([path.to_path_buf(), path.join("index")]);
    stems
        .flat_map(|stem| {
            SOURCES.iter().map(move |extension| {
                let mut candidate = stem.clone().into_os_string();
                candidate.push(extension);
                PathBuf::from(candidate)
            })
        })
        .find(|candidate| is_file(candidate))
        .or_else(|| is_file(path).then(|| path.to_path_buf()))
}

/// The workspace globs `dir` declares, from `pnpm-workspace.yaml` or `workspaces` in its
/// `package.json` (an array, or Yarn's `{ "packages": [...] }`).
fn globs<S: Source>(source: &S, dir: &Path) -> Option<Vec<String>> {
    let strings = |value: &Value| -> Option<Vec<String>> {
        Some(value.as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect())
    };
    if let Ok(text) = source.read_to_string(&dir.join("pnpm-workspace.yaml")) {
        let documents = yaml::documents(&text)?;
        return documents.first().and_then(|document| strings(document.get("packages")?));
    }
    let text = source.read_to_string(&dir.join("package.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let workspaces = value.get("workspaces")?;
    strings(workspaces).or_else(|| strings(workspaces.get("packages")?))
}

/// Every `package.json` in a directory the patterns include and no `!` pattern excludes.
fn matching_manifests<S: Source>(source: &S, dir: &Path, patterns: &[String]) -> Vec<PathBuf> {
    let (excluded, included): (Vec<&String>, Vec<&String>) =
        patterns.iter().partition(|pattern| pattern.starts_with('!'));
    let included: Vec<String> = included.into_iter().cloned().collect();
    let excluded: Vec<&str> = excluded.iter().filter_map(|pattern| pattern.strip_prefix('!')).collect();
    let (Some(include), Some(exclude)) = (glob_set(dir, included.iter().map(String::as_str)), glob_set(dir, excluded))
    else {
        return Vec::new();
    };
    let mut bases: Vec<PathBuf> =
        included.iter().map(|pattern| tsconfig::static_prefix(dir, std::slice::from_ref(pattern))).collect();
    bases.sort();
    bases.dedup();
    // Sorted, a nested base follows the base holding it.
    bases.dedup_by(|nested, holder| nested.starts_with(holder));
    let mut seen = FxHashSet::default();
    bases
        .iter()
        .flat_map(|base| source.files_under(base))
        .filter(|path| path.file_name().is_some_and(|name| name == "package.json"))
        .filter(|path| path.parent().is_some_and(|parent| include.is_match(parent) && !exclude.is_match(parent)))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// Workspace globs: `*` stays within one path segment, `**` crosses them. `None` when a
/// pattern is invalid, so a malformed workspace finds nothing rather than the wrong packages.
fn glob_set<'p>(dir: &Path, patterns: impl IntoIterator<Item = &'p str>) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let full = normalize(&dir.join(pattern.trim_end_matches('/')));
        let text = full.to_string_lossy().replace('\\', "/");
        builder.add(GlobBuilder::new(&text).literal_separator(true).build().ok()?);
    }
    builder.build().ok()
}

/// Of the existing output directories, those that are build output: untracked in a git
/// revision, ignored in the working tree. Without git, `lib/` is taken for source.
fn built<S: Source>(source: &S, git: Option<&Git>, candidates: Vec<PathBuf>) -> FxHashSet<PathBuf> {
    let mut built = FxHashSet::default();
    let mut unknown = Vec::new();
    for dir in candidates {
        match source.is_tracked(&dir) {
            Some(true) => {}
            Some(false) => {
                built.insert(dir);
            }
            None => unknown.push(dir),
        }
    }
    match git.map(|git| git.ignored(&unknown)) {
        Some(Ok(ignored)) => built.extend(ignored),
        _ => built.extend(unknown.into_iter().filter(|dir| !dir.ends_with("lib"))),
    }
    built
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Disk;

    #[test]
    fn package_relative_targets_start_with_a_dot() {
        assert_eq!(package_relative("dist/index.js"), "./dist/index.js");
        assert_eq!(package_relative("./dist/index.js"), "./dist/index.js");
    }

    #[test]
    fn probe_swaps_emitted_extensions_for_source_ones() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("src/nested"))?;
        std::fs::write(dir.path().join("src/a.ts"), "")?;
        std::fs::write(dir.path().join("src/nested/index.tsx"), "")?;
        let disk = Disk::new();
        let root = dir.path();
        assert_eq!(probe(&disk, &root.join("src/a.js")), Some(root.join("src/a.ts")));
        assert_eq!(probe(&disk, &root.join("src/a.d.ts")), Some(root.join("src/a.ts")));
        assert_eq!(probe(&disk, &root.join("src/a")), Some(root.join("src/a.ts")));
        assert_eq!(probe(&disk, &root.join("src/nested")), Some(root.join("src/nested/index.tsx")));
        assert_eq!(probe(&disk, &root.join("src/missing.js")), None);
        Ok(())
    }

    #[test]
    fn follows_source_requires_every_entry_point_to_resolve() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let disk = Disk::new();
        let root = dir.path();
        let package = |name: &str, manifest: &str, files: &[&str]| -> std::io::Result<Package> {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir)?;
            for file in files {
                let path = dir.join(file);
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::write(path, "")?;
            }
            let manifest_path = dir.join("package.json");
            std::fs::write(&manifest_path, manifest)?;
            let value: Value = serde_json::from_str(manifest).unwrap();
            Ok(Package {
                dir,
                manifest: manifest_path,
                exports: value.get("exports").cloned(),
                entries: ENTRY_FIELDS.iter().filter_map(|f| value.get(*f)?.as_str()).map(package_relative).collect(),
                layout: None,
                built: Vec::new(),
            })
        };
        let followed = [
            package("wildcard", r#"{"exports":{"./*":"./src/*.ts"}}"#, &["src/a.ts"])?,
            package("root-main", r#"{"main":"index.js"}"#, &["index.js"])?,
            package(
                "with-manifest",
                r#"{"exports":{".":"./src/index.ts","./package.json":"./package.json","./internal":null}}"#,
                &["src/index.ts", "package.json"],
            )?,
        ];
        for pkg in &followed {
            assert!(pkg.follows_source(&disk), "{}", pkg.dir.display());
        }
        let mut built = package("built-main", r#"{"main":"dist/index.js"}"#, &["src/index.ts"])?;
        built.layout = Some((built.dir.join("dist"), built.dir.join("src")));
        assert!(built.follows_source(&disk));
        let mut built_wildcard = package("built-wildcard", r#"{"exports":{"./*":"./dist/*.js"}}"#, &["src/a.ts"])?;
        built_wildcard.built = vec![built_wildcard.dir.join("dist")];
        assert!(built_wildcard.follows_source(&disk));
        let opaque = [
            package("bare", r#"{"name":"@ws/bare"}"#, &["only.mjs"])?,
            package("src-dir-without-index", r#"{"name":"@ws/src-dir"}"#, &["src/other.ts"])?,
            package("empty-glob", r#"{"exports":{"./*":"./*.ts"}}"#, &["only.mjs"])?,
            package("escaping-glob", r#"{"exports":{"./*":"../*.ts"}}"#, &["../outside.ts"])?,
            package("manifest-only", r#"{"exports":{".":"./dist/index.js","./package.json":"./package.json"}}"#, &[])?,
            package("manifest-export-only", r#"{"exports":{"./package.json":"./package.json"}}"#, &["package.json"])?,
            package(
                "partial-exports",
                r#"{"exports":{".":"./src/index.ts","./legacy":"./dist/legacy.js"}}"#,
                &["src/index.ts"],
            )?,
        ];
        for pkg in &opaque {
            assert!(!pkg.follows_source(&disk), "{}", pkg.dir.display());
        }
        Ok(())
    }
}
