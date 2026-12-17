//! Map changed lockfile resolutions back to the dependencies that each importer actually loads.
//!
//! Each supported lockfile is read on both revisions. A dependency an importer declares is
//! changed when its own resolution differs, or when anything it transitively reaches does.
//! An incomparable lockfile selects every entry, scoped to its directory for an added or
//! removed standalone npm install.
mod npm;
mod pnpm;
pub(crate) mod yaml;
mod yarn;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::manifest::{dependency_node, hoisted_node};
use crate::source::Source;
use crate::workspace::Workspace;

#[derive(Default)]
pub(crate) struct Impact {
    pub broad: BTreeSet<PathBuf>,
    /// An added or removed standalone npm install, invalidating consumers inside its directory.
    pub scoped: BTreeSet<PathBuf>,
    /// Pairs of (dependency node, changed lockfile).
    pub dependencies: BTreeSet<(PathBuf, PathBuf)>,
}

/// A lockfile's resolution graph in the shape pnpm and Yarn Berry share.
#[derive(Debug, Default)]
struct Resolution {
    /// Top-level fields that may change any resolution; a difference selects every entry.
    settings: Value,
    /// Workspace directory relative to the lockfile, `""` for its own directory.
    importers: BTreeMap<String, Importer>,
    /// Package id to its recorded resolution.
    packages: BTreeMap<String, Package>,
}

#[derive(Debug, Default)]
struct Importer {
    /// Fields besides the dependencies; a difference counts as a change to every dependency.
    settings: Value,
    dependencies: BTreeMap<String, Dependency>,
}

#[derive(Debug, Default, PartialEq)]
struct Dependency {
    /// The declared range and the recorded resolution, as the lockfile writes them.
    declared: String,
    targets: Vec<Target>,
    /// Whether a runtime section declares it; an importer's devDependencies are not
    /// installed for the workspace packages that link to it.
    runtime: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Package(String),
    /// A workspace package, by importer directory.
    Importer(String),
}

#[derive(Debug)]
struct Package {
    /// Everything recorded for the package; any difference is a change.
    record: Value,
    dependencies: Vec<Target>,
}

impl Resolution {
    /// The declared dependencies, as (importer, name), whose resolution here differs from
    /// `other` directly or through anything they reach, and the names of every package
    /// changed that way, which a hoisting install may let any file load. A changed
    /// workspace package's runtime closure also changes every dependency linking to it,
    /// unless `followed` holds that importer: imports of a source-followed package already
    /// reach its own dependency nodes.
    fn changed_against<'a>(
        &'a self,
        other: &Self,
        followed: &BTreeSet<String>,
    ) -> (BTreeSet<(&'a str, &'a str)>, BTreeSet<&'a str>) {
        let mut parents: BTreeMap<Target, Vec<Target>> = BTreeMap::new();
        let mut users: BTreeMap<&Target, Vec<(&str, &str)>> = BTreeMap::new();
        let mut changed = Vec::new();
        let mut direct = BTreeSet::new();
        for (id, package) in &self.packages {
            if other.packages.get(id).is_none_or(|prior| prior.record != package.record) {
                changed.push(Target::Package(id.clone()));
            }
            for target in &package.dependencies {
                parents.entry(target.clone()).or_default().push(Target::Package(id.clone()));
            }
        }
        for (dir, importer) in &self.importers {
            let prior = other.importers.get(dir);
            let rewired = prior.is_none_or(|prior| prior.settings != importer.settings);
            for (name, dependency) in &importer.dependencies {
                for target in &dependency.targets {
                    if dependency.runtime {
                        parents.entry(target.clone()).or_default().push(Target::Importer(dir.clone()));
                    }
                    users.entry(target).or_default().push((dir, name));
                }
                if rewired || prior.and_then(|prior| prior.dependencies.get(name)) != Some(dependency) {
                    direct.insert((dir.as_str(), name.as_str()));
                    if rewired || dependency.runtime {
                        changed.push(Target::Importer(dir.clone()));
                    }
                }
            }
        }
        let mut visited = BTreeSet::new();
        while let Some(target) = changed.pop() {
            if visited.contains(&target) {
                continue;
            }
            if let Target::Importer(dir) = &target
                && followed.contains(dir)
            {
                visited.insert(target);
                continue;
            }
            if let Some(found) = users.get(&target) {
                direct.extend(found.iter().copied());
            }
            if let Some(found) = parents.get(&target) {
                changed.extend(found.iter().filter(|parent| !visited.contains(*parent)).cloned());
            }
            visited.insert(target);
        }
        let installed = visited
            .iter()
            .filter_map(|target| match target {
                Target::Package(id) => self.packages.get_key_value(id).and_then(|(id, _)| package_name(id)),
                Target::Importer(_) => None,
            })
            .collect();
        (direct, installed)
    }
}

/// The package name of a pnpm or Yarn package id: `/@s/x@1.0.0`, `x@1.0.0(peer@2)`, `x@npm:1.0.0`.
fn package_name(id: &str) -> Option<&str> {
    let id = id.strip_prefix('/').unwrap_or(id);
    let start = usize::from(id.starts_with('@'));
    let at = id.get(start..)?.find('@')? + start;
    id.get(..at).filter(|name| !name.is_empty())
}

/// A workspace directory as the lockfile names it, `.` or a relative path inside the
/// lockfile's directory, normalised to `/`-separated segments with `""` for the root.
fn importer_dir(dir: &str) -> Option<String> {
    join_relative("", dir)
}

/// `relative` resolved against the lockfile-relative directory `base`; `None` when it
/// leaves the lockfile's directory or is absolute.
fn join_relative(base: &str, relative: &str) -> Option<String> {
    if relative.starts_with('/') || relative.contains('\\') || relative.contains(':') {
        return None;
    }
    let mut segments: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    Some(segments.join("/"))
}

fn manifest(root: &Path, dir: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    path.extend(dir.split('/').filter(|s| !s.is_empty()));
    path.push("package.json");
    path
}

fn precise(
    head: &impl Source,
    base: &impl Source,
    head_ws: &Workspace,
    base_ws: &Workspace,
    path: &Path,
    parse: fn(&str) -> Option<Resolution>,
) -> Option<BTreeSet<PathBuf>> {
    let root = path.parent()?;
    let old = parse(&base.read_to_string(path).ok()?)?;
    let new = parse(&head.read_to_string(path).ok()?)?;
    if old.settings != new.settings {
        return None;
    }
    let old_followed: BTreeSet<String> =
        old.importers.keys().filter(|dir| base_ws.follows_source(base, root, dir)).cloned().collect();
    let new_followed: BTreeSet<String> =
        new.importers.keys().filter(|dir| head_ws.follows_source(head, root, dir)).cloned().collect();
    let (mut changed, mut installed) = old.changed_against(&new, &old_followed);
    let (added, reinstalled) = new.changed_against(&old, &new_followed);
    changed.extend(added);
    installed.extend(reinstalled);
    let declared = changed.into_iter().map(|(dir, name)| dependency_node(&manifest(root, dir), name));
    let hoisted = installed.into_iter().map(|name| hoisted_node(&manifest(root, ""), name));
    Some(declared.chain(hoisted).collect())
}

pub(crate) fn compare(
    root: &Path,
    head: &impl Source,
    base: Option<&impl Source>,
    head_ws: &Workspace,
    base_ws: Option<&Workspace>,
    changed: &[PathBuf],
) -> Impact {
    let mut result = Impact::default();
    for path in changed {
        let comparison = match path.file_name().and_then(|p| p.to_str()) {
            Some("package-lock.json" | "npm-shrinkwrap.json") => {
                if path.parent() != Some(root) && base.is_some_and(|b| npm::added_or_removed_standalone(head, b, path))
                {
                    result.scoped.insert(path.clone());
                    continue;
                }
                base.and_then(|b| npm::changed(head, b, path))
            }
            Some("pnpm-lock.yaml" | "pnpm-lock.yml") => {
                base.zip(base_ws).and_then(|(b, ws)| precise(head, b, head_ws, ws, path, pnpm::resolution))
            }
            Some("yarn.lock") => {
                base.zip(base_ws).and_then(|(b, ws)| precise(head, b, head_ws, ws, path, yarn::resolution))
            }
            Some("bun.lock" | "bun.lockb") => None,
            _ => continue,
        };
        match comparison {
            Some(nodes) => result.dependencies.extend(nodes.into_iter().map(|n| (n, path.clone()))),
            None => {
                result.broad.insert(path.clone());
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_of_lockfile_ids() {
        assert_eq!(package_name("/@s/x@1.0.0"), Some("@s/x"));
        assert_eq!(package_name("x@1.0.0(peer@2.0.0)"), Some("x"));
        assert_eq!(package_name("x@npm:1.0.0"), Some("x"));
        assert_eq!(package_name("github.com/a/b"), None);
    }

    #[test]
    fn relative_paths_stay_inside_the_lockfile_directory() {
        assert_eq!(importer_dir(".").as_deref(), Some(""));
        assert_eq!(importer_dir("packages/a").as_deref(), Some("packages/a"));
        assert_eq!(join_relative("packages/a", "../b").as_deref(), Some("packages/b"));
        assert_eq!(join_relative("", "../outside"), None);
        assert_eq!(join_relative("", "/abs"), None);
        assert_eq!(join_relative("", "C:/abs"), None);
    }

    #[test]
    fn a_change_reaches_importers_through_packages_and_links() {
        let package = |record: &str, dependencies: Vec<Target>| Package { record: Value::from(record), dependencies };
        let dependency = |declared: &str, target: Target| Dependency {
            declared: declared.into(),
            targets: vec![target],
            runtime: true,
        };
        let build = |leaf: &str| Resolution {
            settings: Value::Null,
            importers: BTreeMap::from([
                (
                    "lib".to_owned(),
                    Importer {
                        settings: Value::Null,
                        dependencies: BTreeMap::from([
                            ("a".to_owned(), dependency("1", Target::Package("a@1".into()))),
                            ("b".to_owned(), dependency("1", Target::Package("b@1".into()))),
                        ]),
                    },
                ),
                (
                    "app".to_owned(),
                    Importer {
                        settings: Value::Null,
                        dependencies: BTreeMap::from([(
                            "lib".to_owned(),
                            dependency("link:../lib", Target::Importer("lib".into())),
                        )]),
                    },
                ),
            ]),
            packages: BTreeMap::from([
                ("a@1".to_owned(), package("a", vec![Target::Package("leaf@1".into())])),
                ("b@1".to_owned(), package("b", vec![])),
                ("leaf@1".to_owned(), package(leaf, vec![])),
            ]),
        };
        let (old, new) = (build("v1"), build("v2"));
        let (declared, installed) = new.changed_against(&old, &BTreeSet::new());
        assert_eq!(declared, BTreeSet::from([("app", "lib"), ("lib", "a")]));
        assert_eq!(installed, BTreeSet::from(["a", "leaf"]));
        assert!(old.changed_against(&build("v1"), &BTreeSet::new()).0.is_empty());

        // Imports that follow `lib` to its source already reach `lib/package.json#a`.
        let followed = BTreeSet::from(["lib".to_owned()]);
        let (declared, _) = new.changed_against(&old, &followed);
        assert_eq!(declared, BTreeSet::from([("lib", "a")]));

        // A devDependency of `lib` changes `lib`'s own tooling, never its `link:` dependents.
        let mut dev_only = build("v2");
        dev_only.importers.get_mut("lib").unwrap().dependencies.get_mut("a").unwrap().runtime = false;
        let (declared, installed) = dev_only.changed_against(&old, &BTreeSet::new());
        assert_eq!(declared, BTreeSet::from([("lib", "a")]));
        assert_eq!(installed, BTreeSet::from(["a", "leaf"]));
    }
}
