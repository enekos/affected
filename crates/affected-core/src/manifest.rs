//! `package.json` dependencies as graph nodes.
//!
//! A file importing an installed package depends on the version range its nearest
//! manifest declares for it. That range is a node of its own, `<manifest>#<name>`, which
//! a diff hits when the range changes, so a dependency bump reaches exactly the files
//! that import the bumped package.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::source::Source;

const SECTIONS: [&str; 4] = ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"];
const SEPARATOR: &str = "#";

/// The node standing for dependency `name` of `manifest`.
pub(crate) fn dependency_node(manifest: &Path, name: &str) -> PathBuf {
    let mut node = manifest.as_os_str().to_owned();
    node.push(SEPARATOR);
    node.push(name);
    PathBuf::from(node)
}

/// Marks a package a file loads from `node_modules` although no manifest declares it.
const HOISTED: &str = "hoisted:";

/// The node standing for package `name` installed, hoisted, into the `node_modules` beside
/// `manifest`. Lockfiles reach it when anything installed under that name changes.
pub(crate) fn hoisted_node(manifest: &Path, name: &str) -> PathBuf {
    dependency_node(manifest, &format!("{HOISTED}{name}"))
}

/// The hoisted node for a module `resolved` inside `root`'s `node_modules`: the install
/// root is the directory holding the outermost `node_modules`, the name follows the
/// innermost one, so pnpm's `node_modules/.pnpm/x@1/node_modules/x` is `x` at the top.
pub(crate) fn hoisted_node_of(root: &Path, resolved: &Path) -> Option<PathBuf> {
    let parts: Vec<&str> =
        resolved.strip_prefix(root).ok()?.components().map(|part| part.as_os_str().to_str()).collect::<Option<_>>()?;
    let first = parts.iter().position(|part| *part == "node_modules")?;
    let last = parts.iter().rposition(|part| *part == "node_modules")?;
    let mut name = (*parts.get(last + 1)?).to_owned();
    if name.starts_with('@') {
        name.push('/');
        name.push_str(parts.get(last + 2)?);
    }
    let mut manifest = root.to_path_buf();
    manifest.extend(parts.get(..first)?);
    manifest.push("package.json");
    Some(hoisted_node(&manifest, &name))
}

/// Whether a graph node is a dependency rather than a file.
pub(crate) fn is_dependency_node(node: &Path) -> bool {
    node.to_string_lossy().contains(concat!("package.json", "#"))
}

/// Every declared dependency and its version range; a name declared in several sections
/// joins their ranges. Empty when the manifest is missing or invalid.
pub(crate) fn dependencies<S: Source>(source: &S, path: &Path) -> FxHashMap<String, String> {
    let mut ranges: FxHashMap<String, String> = FxHashMap::default();
    let Ok(text) = source.read_to_string(path) else { return ranges };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return ranges };
    for section in SECTIONS {
        let Some(entries) = value.get(section).and_then(Value::as_object) else { continue };
        for (name, range) in entries {
            let range = range.as_str().map_or_else(|| range.to_string(), str::to_owned);
            ranges
                .entry(name.clone())
                .and_modify(|joined| joined.push_str(&format!(" {section}:{range}")))
                .or_insert(range);
        }
    }
    ranges
}

/// Every target `key` maps to in an `exports` or `imports` field, under any condition but
/// `skipped`: a resolver follows one branch, but the files of the others ship too (a
/// `browser` build, a `development` entry), so a change to any of them reaches the
/// importer. `skipped` holds the conditions the caller's mode rules out for certain, such
/// as `require` for an ESM import. Targets are package-relative (`./src/a.ts`), with a
/// pattern's `*` filled in; bare targets are left to the resolver.
pub(crate) fn condition_targets(field: &Value, key: &str, exports: bool, skipped: &[&str]) -> Vec<String> {
    // `"exports": "./a.js"` and `"exports": { "import": … }` both map the package root.
    let sugar = exports && !field.as_object().is_some_and(|map| map.keys().any(|k| k.starts_with('.')));
    let matched = if sugar {
        (key == ".").then_some((field, None))
    } else {
        field.as_object().and_then(|map| {
            map.get(key).map(|target| (target, None)).or_else(|| {
                map.iter()
                    .filter_map(|(pattern, target)| {
                        let (prefix, suffix) = pattern.split_once('*')?;
                        let rest = key.strip_prefix(prefix)?;
                        let fill = rest.strip_suffix(suffix)?;
                        Some((prefix.len(), target, fill))
                    })
                    .max_by_key(|(prefix, ..)| *prefix)
                    .map(|(_, target, fill)| (target, Some(fill)))
            })
        })
    };
    let mut targets = Vec::new();
    if let Some((target, fill)) = matched {
        let mut pending = vec![target];
        while let Some(value) = pending.pop() {
            match value {
                Value::String(path) if path.starts_with("./") => {
                    targets.push(fill.map_or_else(|| path.clone(), |fill| path.replace('*', fill)));
                }
                Value::Array(items) => pending.extend(items),
                Value::Object(conditions) => pending.extend(
                    conditions.iter().filter(|(condition, _)| !skipped.contains(&condition.as_str())).map(|(_, v)| v),
                ),
                _ => {}
            }
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

/// A manifest's `exports` and `imports` fields.
#[derive(Debug, Default)]
pub(crate) struct Fields {
    pub(crate) exports: Option<Value>,
    pub(crate) imports: Option<Value>,
}

/// Parsed manifests of one revision, bounded by the `package.json` files in the repository.
#[derive(Default)]
pub(crate) struct Manifests {
    parsed: Mutex<FxHashMap<PathBuf, Arc<FxHashMap<String, String>>>>,
    fields: Mutex<FxHashMap<PathBuf, Arc<Fields>>>,
}

impl Manifests {
    fn get<S: Source>(&self, source: &S, path: &Path) -> Arc<FxHashMap<String, String>> {
        // Poison means another reader panicked; the map still only holds complete entries.
        if let Some(cached) = self.parsed.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            return Arc::clone(cached);
        }
        let parsed = Arc::new(dependencies(source, path));
        self.parsed.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf(), Arc::clone(&parsed));
        parsed
    }

    /// The `exports` and `imports` of the manifest at `path`; empty when it is missing or invalid.
    pub(crate) fn fields<S: Source>(&self, source: &S, path: &Path) -> Arc<Fields> {
        // Poison means another reader panicked; the map still only holds complete entries.
        if let Some(cached) = self.fields.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            return Arc::clone(cached);
        }
        let value = source.read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let field = |name: &str| value.as_ref().and_then(|value| value.get(name)).cloned();
        let parsed = Arc::new(Fields { exports: field("exports"), imports: field("imports") });
        self.fields.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf(), Arc::clone(&parsed));
        parsed
    }

    /// The nearest manifest at or above `file`, inside `root`, that declares `name`.
    pub(crate) fn declaring<S: Source>(&self, source: &S, root: &Path, file: &Path, name: &str) -> Option<PathBuf> {
        file.ancestors().skip(1).take_while(|dir| dir.starts_with(root)).find_map(|dir| {
            let manifest = dir.join("package.json");
            self.get(source, &manifest).contains_key(name).then_some(manifest)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_nodes_are_told_apart_from_files() {
        let node = dependency_node(Path::new("/repo/package.json"), "@scope/pkg");
        assert_eq!(node, PathBuf::from("/repo/package.json#@scope/pkg"));
        assert!(is_dependency_node(&node));
        assert!(!is_dependency_node(Path::new("/repo/package.json")));
    }

    #[test]
    fn condition_targets_take_every_branch() {
        let exports = serde_json::json!({
            ".": { "browser": "./src/br.ts", "default": { "import": "./src/n.ts", "require": "./src/n.cjs" } },
            "./button": [{ "types": "./src/button.d.ts" }, "./src/button.ts"],
            "./*": { "development": "./src/*.ts", "default": "./dist/*.js" },
            "./ext/*": "ext-pkg/*",
        });
        let targets = |key: &str| condition_targets(&exports, key, true, &[]);
        assert_eq!(targets("."), ["./src/br.ts", "./src/n.cjs", "./src/n.ts"]);
        assert_eq!(condition_targets(&exports, ".", true, &["require"]), ["./src/br.ts", "./src/n.ts"]);
        assert_eq!(targets("./button"), ["./src/button.d.ts", "./src/button.ts"]);
        assert_eq!(targets("./card"), ["./dist/card.js", "./src/card.ts"]);
        assert!(targets("./ext/x").is_empty());
        let sugar = serde_json::json!({ "browser": "./b.js", "node": "./n.js" });
        assert_eq!(condition_targets(&sugar, ".", true, &[]), ["./b.js", "./n.js"]);
        assert!(condition_targets(&sugar, "./x", true, &[]).is_empty());
        let imports = serde_json::json!({ "#cfg": { "node": "./n.ts", "default": "./d.ts" }, "#lib/*": "./lib/*.ts" });
        assert_eq!(condition_targets(&imports, "#cfg", false, &[]), ["./d.ts", "./n.ts"]);
        assert_eq!(condition_targets(&imports, "#lib/a/b", false, &[]), ["./lib/a/b.ts"]);
    }

    #[test]
    fn hoisted_nodes_name_the_installed_package_at_its_install_root() {
        let root = Path::new("/repo");
        let node = |path: &str| hoisted_node_of(root, Path::new(path));
        assert_eq!(node("/repo/node_modules/x/lib/i.js"), Some(PathBuf::from("/repo/package.json#hoisted:x")));
        assert_eq!(node("/repo/node_modules/@s/x/i.js"), Some(PathBuf::from("/repo/package.json#hoisted:@s/x")));
        assert_eq!(
            node("/repo/node_modules/.pnpm/x@1.0.0/node_modules/x/i.js"),
            Some(PathBuf::from("/repo/package.json#hoisted:x"))
        );
        assert_eq!(node("/repo/app/node_modules/x/i.js"), Some(PathBuf::from("/repo/app/package.json#hoisted:x")));
        assert_eq!(node("/repo/src/a.ts"), None);
        assert_eq!(node("/elsewhere/node_modules/x/i.js"), None);
    }
}
