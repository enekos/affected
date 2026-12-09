use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use oxc_resolver::{ResolveOptions, ResolverGeneric};
use serde_json::Value;

use crate::Error;
use crate::source::Source;

/// How deep an `extends` chain may go before it is treated as a cycle.
const MAX_EXTENDS_DEPTH: usize = 32;

const TS_EXTENSIONS: [&str; 5] = [".ts", ".tsx", ".d.ts", ".mts", ".cts"];
const JS_EXTENSIONS: [&str; 4] = [".js", ".jsx", ".mjs", ".cjs"];

/// How many projects a chain of `references` may pull in.
const MAX_PROJECTS: usize = 256;

/// The part of a tsconfig that decides which files a program starts from.
#[derive(Debug)]
pub(crate) struct Tsconfig {
    /// The config file itself.
    pub(crate) path: PathBuf,
    /// The config file and every config it extends, nearest first.
    pub(crate) configs: Vec<PathBuf>,
    /// The program's root files: `files` plus everything `include` matches.
    pub(crate) roots: Vec<PathBuf>,
    /// `compilerOptions.customConditions`.
    pub(crate) conditions: Vec<String>,
    /// The configs its `references` point at.
    pub(crate) references: Vec<PathBuf>,
    pub(crate) jsx: Jsx,
}

/// How JSX compiles: the automatic runtime (`jsx: react-jsx` or `react-jsxdev`) imports
/// `<jsxImportSource>/jsx-runtime` into every JSX file without any import in the source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct Jsx {
    automatic: bool,
    dev: bool,
    source: Option<String>,
}

impl Jsx {
    fn new(jsx: Option<&str>, source: Option<String>) -> Self {
        Self { automatic: matches!(jsx, Some("react-jsx" | "react-jsxdev")), dev: jsx == Some("react-jsxdev"), source }
    }

    /// The runtime module a JSX file loads; a file's `@jsxImportSource` pragma names its package.
    pub(crate) fn runtime(&self, pragma: Option<&str>) -> Option<String> {
        let source = pragma.or_else(|| self.automatic.then(|| self.source.as_deref().unwrap_or("react")))?;
        Some(format!("{source}/{}", if self.dev { "jsx-dev-runtime" } else { "jsx-runtime" }))
    }
}

/// What resolving a file's imports takes from its nearest tsconfig.
#[derive(Debug, Default)]
pub(crate) struct Resolution {
    /// The config file and every config it extends, nearest first.
    pub(crate) configs: Vec<PathBuf>,
    pub(crate) conditions: Vec<String>,
    pub(crate) jsx: Jsx,
}

/// A tsconfig and, transitively, every project it references: what `tsc --build` builds.
/// A missing referenced project is skipped.
pub(crate) fn load_projects<S: Source>(source: &S, path: &Path) -> Result<Vec<Tsconfig>, Error> {
    let mut projects = Vec::new();
    let mut seen = vec![path.to_path_buf()];
    let mut pending = vec![path.to_path_buf()];
    while let Some(config) = pending.pop() {
        let project = match load(source, &config) {
            Ok(project) => project,
            Err(Error::EntryNotFound(_) | Error::MissingExtends { .. }) if config != path => continue,
            Err(error) => return Err(error),
        };
        for reference in &project.references {
            if seen.len() < MAX_PROJECTS && !seen.contains(reference) {
                seen.push(reference.clone());
                pending.push(reference.clone());
            }
        }
        projects.push(project);
    }
    Ok(projects)
}

#[derive(Default)]
struct Merged {
    files: Option<(PathBuf, Vec<String>)>,
    include: Option<(PathBuf, Vec<String>)>,
    exclude: Option<(PathBuf, Vec<String>)>,
    allow_js: Option<bool>,
    conditions: Option<Vec<String>>,
    out_dir: Option<PathBuf>,
    root_dir: Option<PathBuf>,
    jsx: Option<String>,
    jsx_import_source: Option<String>,
}

pub(crate) fn load<S: Source>(source: &S, path: &Path) -> Result<Tsconfig, Error> {
    let (merged, configs, references) = config_chain(source, path)?;
    roots(source, path, merged, configs, references)
}

type ConfigChain = (Merged, Vec<PathBuf>, Vec<PathBuf>);

pub(crate) fn resolution<S: Source>(source: &S, path: &Path) -> Result<Resolution, Error> {
    let (merged, configs, _) = config_chain(source, path)?;
    let jsx = Jsx::new(merged.jsx.as_deref(), merged.jsx_import_source);
    Ok(Resolution { configs, conditions: merged.conditions.unwrap_or_default(), jsx })
}

/// Where `tsc` writes a project's output and where that output's sources live: `outDir`
/// and `rootDir`, or, without `rootDir`, the directory every `include` pattern lies under.
/// `None` when the config does not load or sets no `outDir`.
pub(crate) fn layout<S: Source>(source: &S, path: &Path) -> Option<(PathBuf, PathBuf)> {
    let (merged, _, _) = config_chain(source, path).ok()?;
    let out_dir = merged.out_dir?;
    let root_dir = merged.root_dir.or_else(|| {
        let (dir, patterns) = merged.include?;
        let prefixes: Vec<PathBuf> = patterns
            .iter()
            .map(|pattern| {
                let mut prefix = dir.clone();
                prefix.extend(pattern.split('/').take_while(|segment| !has_wildcard(segment)));
                let prefix = normalize(&prefix);
                // A wildcard-free pattern may name a file; its sources are its directory's.
                match source.metadata(&prefix) {
                    Ok(metadata) if metadata.is_file() => prefix.parent().map(Path::to_path_buf).unwrap_or(prefix),
                    _ => prefix,
                }
            })
            .collect();
        common_ancestor(&prefixes)
    })?;
    Some((out_dir, root_dir))
}

/// The deepest directory holding every path, or `None` when there are none.
fn common_ancestor(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut common = paths.first()?.clone();
    for path in paths {
        while !path.starts_with(&common) {
            if !common.pop() {
                return None;
            }
        }
    }
    Some(common)
}

fn config_chain<S: Source>(source: &S, path: &Path) -> Result<ConfigChain, Error> {
    let mut merged = Merged::default();
    let mut configs = Vec::new();
    let mut references = Vec::new();
    let leaf = path.parent().unwrap_or(Path::new("/"));
    let mut pending = vec![path.to_path_buf()];
    while let Some(config) = pending.pop() {
        if configs.contains(&config) {
            continue;
        }
        if configs.len() >= MAX_EXTENDS_DEPTH {
            return Err(Error::Tsconfig { path: path.into(), message: "extends chain exceeds limit".into() });
        }
        let value = match read(source, &config) {
            Err(Error::EntryNotFound(extends)) if config != path => {
                return Err(Error::MissingExtends { config: path.into(), extends });
            }
            value => value?,
        };
        let dir = config.parent().map(Path::to_path_buf).unwrap_or_default();
        merge(&mut merged, &value, &dir, leaf);
        configs.push(config);
        if configs.len() == 1 {
            references = references_of(source, &value, &dir);
        }
        for parent in &extends(&value) {
            if parent.starts_with('.') || Path::new(parent).is_absolute() {
                let mut base = normalize(&dir.join(parent)).into_os_string();
                if !base.to_string_lossy().ends_with(".json") {
                    base.push(".json");
                }
                pending.push(PathBuf::from(base));
            } else if let Some(package) = package_config(source, &dir, parent) {
                pending.push(package);
            }
        }
    }

    Ok((merged, configs, references))
}

fn roots<S: Source>(
    source: &S,
    path: &Path,
    merged: Merged,
    configs: Vec<PathBuf>,
    references: Vec<PathBuf>,
) -> Result<Tsconfig, Error> {
    let config_dir = path.parent().unwrap_or(Path::new("/"));
    let allow_js = merged.allow_js.unwrap_or(false);
    let mut roots: Vec<PathBuf> = merged
        .files
        .as_ref()
        .map(|(dir, files)| files.iter().map(|file| normalize(&dir.join(file))).collect())
        .unwrap_or_default();
    let include = match (&merged.include, &merged.files) {
        (Some(include), _) => Some(include.clone()),
        (None, None) => Some((config_dir.to_path_buf(), vec!["**/*".to_owned()])),
        (None, Some(_)) => None,
    };
    if let Some((dir, patterns)) = include {
        let exclude = merged.exclude.clone().unwrap_or_else(|| {
            let mut defaults =
                vec!["node_modules".to_owned(), "bower_components".to_owned(), "jspm_packages".to_owned()];
            if let Some(out_dir) = &merged.out_dir {
                defaults.push(out_dir.to_string_lossy().into_owned());
            }
            (config_dir.to_path_buf(), defaults)
        });
        roots.extend(expand(source, &dir, &patterns, &exclude, allow_js)?);
    }
    roots.sort();
    roots.dedup();
    Ok(Tsconfig {
        path: path.to_path_buf(),
        configs,
        roots,
        conditions: merged.conditions.unwrap_or_default(),
        references,
        jsx: Jsx::new(merged.jsx.as_deref(), merged.jsx_import_source),
    })
}

fn read<S: Source>(source: &S, path: &Path) -> Result<Value, Error> {
    let invalid = |message: String| Error::Tsconfig { path: path.to_path_buf(), message };
    let mut text = source.read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::EntryNotFound(path.to_path_buf())
        } else {
            Error::Io { path: path.to_path_buf(), source: error }
        }
    })?;
    json_strip_comments::strip(&mut text).map_err(|error| invalid(error.to_string()))?;
    serde_json::from_str(&text).map_err(|error| invalid(error.to_string()))
}

/// `references[].path`: a config file, or a directory holding `tsconfig.json`.
fn references_of<S: Source>(source: &S, value: &Value, dir: &Path) -> Vec<PathBuf> {
    let Some(references) = value.get("references").and_then(Value::as_array) else { return Vec::new() };
    references
        .iter()
        .filter_map(|reference| reference.get("path")?.as_str())
        .map(|path| {
            let target = normalize(&dir.join(path));
            if source.metadata(&target).is_ok_and(|metadata| metadata.is_dir()) {
                target.join("tsconfig.json")
            } else {
                target
            }
        })
        .collect()
}

/// An `extends` naming a package, found the way TypeScript finds it: in the nearest
/// `node_modules`, as the named file, that file plus `.json`, or a directory's
/// `tsconfig.json`; failing that through the package's `exports` (`@acme/tsconfig/base`
/// mapped to `./configs/base.json`) or, for `#config`, the nearest `imports`.
/// Symlinked workspace packages come back as their path in the repository.
fn package_config<S: Source>(source: &S, dir: &Path, specifier: &str) -> Option<PathBuf> {
    let is_file = |path: &Path| source.metadata(path).is_ok_and(|metadata| metadata.is_file());
    let found = dir
        .ancestors()
        .find_map(|ancestor| {
            let target = ancestor.join("node_modules").join(specifier);
            let mut with_json = target.clone().into_os_string();
            with_json.push(".json");
            [target.clone(), PathBuf::from(with_json), target.join("tsconfig.json")].into_iter().find(|candidate| {
                candidate.extension().is_some_and(|extension| extension == "json") && is_file(candidate)
            })
        })
        .or_else(|| {
            let options = ResolveOptions {
                tsconfig: None,
                condition_names: ["node", "import", "require", "types", "default"].map(str::to_owned).to_vec(),
                extensions: vec![".json".to_owned()],
                main_files: vec!["tsconfig".to_owned()],
                // Canonicalized below, the same way as a path found directly.
                symlinks: false,
                ..ResolveOptions::default()
            };
            let resolver = ResolverGeneric::new_with_file_system(source.clone(), options);
            resolver.resolve(dir, specifier).ok().map(|resolution| resolution.path().to_path_buf())
        })?;
    Some(source.canonicalize(&found).unwrap_or(found))
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    Some(value?.as_array()?.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
}

fn extends(value: &Value) -> Vec<String> {
    match value.get("extends") {
        Some(Value::String(parent)) => vec![parent.clone()],
        other => strings(other).unwrap_or_default(),
    }
}

/// TypeScript 5.5's `${configDir}`: the directory of the config being built, not of the
/// config that declares the field, so a shared base can name each project's own files.
const CONFIG_DIR: &str = "${configDir}";

fn substitute(text: &str, leaf: &Path) -> String {
    if text.contains(CONFIG_DIR) { text.replace(CONFIG_DIR, &glob_text(leaf)) } else { text.to_owned() }
}

/// Fields of a nearer config win; paths stay relative to the config that declared them,
/// with `${configDir}` standing for `leaf`, the directory of the config being built.
fn merge(merged: &mut Merged, value: &Value, dir: &Path, leaf: &Path) {
    let located = |key: &str| {
        strings(value.get(key)).map(|items| (dir.to_path_buf(), items.iter().map(|i| substitute(i, leaf)).collect()))
    };
    merged.files = merged.files.take().or_else(|| located("files"));
    merged.include = merged.include.take().or_else(|| located("include"));
    merged.exclude = merged.exclude.take().or_else(|| located("exclude"));
    let options = value.get("compilerOptions");
    let option = |key: &str| options.and_then(|options| options.get(key));
    merged.allow_js = merged.allow_js.or_else(|| option("allowJs").and_then(Value::as_bool));
    merged.conditions = merged.conditions.take().or_else(|| strings(option("customConditions")));
    let text = |key: &str| option(key).and_then(Value::as_str).map(str::to_owned);
    merged.jsx = merged.jsx.take().or_else(|| text("jsx"));
    merged.jsx_import_source = merged.jsx_import_source.take().or_else(|| text("jsxImportSource"));
    merged.out_dir = merged
        .out_dir
        .take()
        .or_else(|| option("outDir").and_then(Value::as_str).map(|out| normalize(&dir.join(substitute(out, leaf)))));
    merged.root_dir = merged
        .root_dir
        .take()
        .or_else(|| option("rootDir").and_then(Value::as_str).map(|root| normalize(&dir.join(substitute(root, leaf)))));
}

fn has_wildcard(segment: &str) -> bool {
    segment.contains(['*', '?'])
}

/// The globs of one include pattern. A pattern whose last segment has no wildcard may name a
/// file or a directory, so it matches both: the path itself and every file below it. A dot
/// in that segment is no sign of a file, as `src/lib.v2` or `.` inside `my.app` show.
fn pattern_globs(dir: &Path, pattern: &str) -> Vec<String> {
    let text = glob_text(&normalize(&dir.join(pattern)));
    let last = text.rsplit('/').next().unwrap_or_default();
    if has_wildcard(last) {
        return vec![text];
    }
    let tree = format!("{}/**/*", text.trim_end_matches('/'));
    vec![text, tree]
}

/// A path as glob text: `/` separators, since globset reads `\\` as an escape (candidates are normalized for us).
fn glob_text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// tsconfig globs: `*` stays within one path segment, `**` crosses them.
fn glob(pattern: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(pattern).literal_separator(true).build()
}

/// A webpack-style context: `*` crosses directories, as the computed part of a request may hold `/`.
pub(crate) fn context_glob(dir: &Path, pattern: &str) -> Result<GlobSet, Error> {
    let invalid = |error: globset::Error| Error::Tsconfig { path: dir.to_path_buf(), message: error.to_string() };
    let text = glob_text(&normalize(&dir.join(pattern)));
    let glob = GlobBuilder::new(&text).literal_separator(false).build().map_err(invalid)?;
    GlobSetBuilder::new().add(glob).build().map_err(invalid)
}

pub(crate) fn glob_set(dir: &Path, patterns: &[String], directory_prefix: bool) -> Result<GlobSet, Error> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let invalid = |error: globset::Error| Error::Tsconfig { path: dir.to_path_buf(), message: error.to_string() };
        for text in pattern_globs(dir, pattern) {
            builder.add(glob(&text).map_err(invalid)?);
        }
        if directory_prefix && !has_wildcard(pattern) {
            builder.add(glob(&format!("{}/**", glob_text(&normalize(&dir.join(pattern))))).map_err(invalid)?);
        }
    }
    builder.build().map_err(|error| Error::Tsconfig { path: dir.to_path_buf(), message: error.to_string() })
}

fn expand<S: Source>(
    source: &S,
    dir: &Path,
    patterns: &[String],
    exclude: &(PathBuf, Vec<String>),
    allow_js: bool,
) -> Result<Vec<PathBuf>, Error> {
    let include = glob_set(dir, patterns, false)?;
    let exclude = glob_set(&exclude.0, &exclude.1, true)?;
    let base = static_prefix(dir, patterns);
    let supported = |path: &Path| {
        let name = path.to_string_lossy();
        TS_EXTENSIONS.iter().any(|extension| name.ends_with(extension))
            || (allow_js && JS_EXTENSIONS.iter().any(|extension| name.ends_with(extension)))
    };
    Ok(source
        .files_under(&base)
        .into_iter()
        .filter(|path| supported(path) && include.is_match(path) && !exclude.is_match(path))
        .collect())
}

/// The deepest directory every include pattern lives under, so only that subtree is listed.
pub(crate) fn static_prefix(dir: &Path, patterns: &[String]) -> PathBuf {
    let prefixes: Vec<PathBuf> = patterns
        .iter()
        .map(|pattern| {
            let full = normalize(&dir.join(pattern));
            full.ancestors()
                .find(|ancestor| !ancestor.to_string_lossy().contains(['*', '?']) && ancestor != &full)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| dir.to_path_buf())
        })
        .collect();
    let Some(first) = prefixes.first() else { return dir.to_path_buf() };
    let mut common = first.clone();
    for prefix in &prefixes {
        while !prefix.starts_with(&common) {
            if !common.pop() {
                return PathBuf::from("/");
            }
        }
    }
    common
}

/// Removes `.` and folds `..` without touching the filesystem.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wildcard_free_pattern_names_a_file_or_a_directory() {
        assert_eq!(pattern_globs(Path::new("/repo"), "src"), ["/repo/src", "/repo/src/**/*"]);
        assert_eq!(pattern_globs(Path::new("/repo"), "src/**/*.ts"), ["/repo/src/**/*.ts"]);
        assert_eq!(
            pattern_globs(Path::new("/repo/pkg"), "../server/index.ts"),
            ["/repo/server/index.ts", "/repo/server/index.ts/**/*"]
        );
        assert_eq!(pattern_globs(Path::new("/my.app"), "."), ["/my.app", "/my.app/**/*"]);
    }

    #[test]
    fn lists_only_the_subtree_patterns_can_match() {
        let patterns = ["src/**/*".to_owned(), "src/lib/*.ts".to_owned()];
        assert_eq!(static_prefix(Path::new("/repo"), &patterns), PathBuf::from("/repo/src"));
        let spread = ["src/**/*".to_owned(), "test/*.ts".to_owned()];
        assert_eq!(static_prefix(Path::new("/repo"), &spread), PathBuf::from("/repo"));
    }
}
