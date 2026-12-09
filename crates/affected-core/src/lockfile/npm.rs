//! npm `package-lock.json` and `npm-shrinkwrap.json`, lockfile versions 2 and 3: changed install
//! locations mapped back to the dependencies that each importer actually loads.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::manifest::{dependency_node, hoisted_node};
use crate::source::Source;

type Packages = Map<String, Value>;

fn packages(source: &impl Source, path: &Path) -> Option<Packages> {
    let value: Value = serde_json::from_slice(&source.read(path).ok()?).ok()?;
    if !matches!(value.get("lockfileVersion")?.as_u64()?, 2 | 3) {
        return None;
    }
    let packages = value.get("packages")?.as_object()?;
    packages.get("")?.as_object()?;
    Some(packages.clone())
}

/// npm first looks beside the importer, then climbs to each enclosing node_modules.
fn installed(packages: &Packages, from: &str, name: &str) -> Option<String> {
    let name = Path::new(name);
    if name.is_absolute() || name.components().any(|p| !matches!(p, std::path::Component::Normal(_))) {
        return None;
    }
    for dir in Path::new(from).ancestors() {
        if dir.ends_with("node_modules") {
            continue;
        }
        let candidate = dir.join("node_modules").join(name).to_string_lossy().replace('\\', "/");
        if packages.contains_key(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// A package installed directly in an importer's `node_modules`, where any file below the
/// importer can load it: `(importer, name)` of `[<importer>/]node_modules/<name>`.
fn hoisted(location: &str) -> Option<(&str, &str)> {
    let (importer, name) = match location.strip_prefix("node_modules/") {
        Some(name) => ("", name),
        None => location.split_once("/node_modules/")?,
    };
    let scoped = name.starts_with('@') && name.matches('/').count() == 1;
    (!in_modules(importer) && (scoped || !name.contains('/'))).then_some((importer, name))
}

fn in_modules(path: &str) -> bool {
    path.split('/').any(|part| part == "node_modules")
}

fn consumers(packages: &Packages, other: &Packages, lock: &Path) -> Option<BTreeSet<PathBuf>> {
    let root = lock.parent()?;
    let mut parents: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut direct: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut changed = Vec::new();
    let mut nodes = BTreeSet::new();
    for (location, record) in packages {
        let record = record.as_object()?;
        if in_modules(location) && other.get(location).and_then(Value::as_object) != Some(record) {
            changed.push(location.clone());
        }
        if record.get("link").and_then(Value::as_bool) == Some(true) {
            let target = record.get("resolved")?.as_str()?;
            if !packages.contains_key(target) {
                return None;
            }
            parents.entry(target.to_owned()).or_default().push(location);
        }
        for section in ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"] {
            let Some(declared) = record.get(section) else { continue };
            if section == "devDependencies" && in_modules(location) {
                continue;
            }
            for (name, range) in declared.as_object()? {
                range.as_str()?;
                let Some(target) = installed(packages, location, name) else {
                    if section == "optionalDependencies"
                        || (section == "peerDependencies"
                            && record
                                .get("peerDependenciesMeta")
                                .and_then(|m| m.get(name))
                                .and_then(|v| v.get("optional"))
                                .and_then(Value::as_bool)
                                == Some(true))
                    {
                        continue;
                    }
                    return None;
                };
                parents.entry(target.clone()).or_default().push(location);
                if !in_modules(location) {
                    let node = dependency_node(&root.join(location).join("package.json"), name);
                    let prior = other.get(location).and_then(|r| r.get(section)).and_then(|v| v.get(name));
                    if prior != Some(range) || installed(other, location, name).as_ref() != Some(&target) {
                        nodes.insert(node.clone());
                        changed.push(location.clone());
                    }
                    direct.entry(target).or_default().push(node);
                }
            }
        }
    }
    let mut visited = BTreeSet::new();
    while let Some(location) = changed.pop() {
        if !visited.insert(location.clone()) {
            continue;
        }
        if let Some((importer, name)) = hoisted(&location) {
            nodes.insert(hoisted_node(&root.join(importer).join("package.json"), name));
        }
        if let Some(users) = direct.get(&location) {
            nodes.extend(users.iter().cloned());
        }
        if let Some(users) = parents.get(&location) {
            changed.extend(users.iter().map(|p| (*p).to_owned()));
        }
    }
    Some(nodes)
}

/// A standalone install cannot put dependencies in a sibling package. Only narrow a
/// missing-side fallback when the surviving lock describes one complete local install.
pub(super) fn added_or_removed_standalone(head: &impl Source, base: &impl Source, path: &Path) -> bool {
    let absent = |result: std::io::Result<_>| result.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let known = if absent(head.symlink_metadata(path)) {
        packages(base, path)
    } else if absent(base.symlink_metadata(path)) {
        packages(head, path)
    } else {
        None
    };
    known.is_some_and(|packages| {
        packages.iter().all(|(location, record)| {
            (location.is_empty() || location.starts_with("node_modules/"))
                && !location.split('/').any(|part| part == "..")
                && record.get("link").is_none()
                && record.get("workspaces").is_none()
        }) && consumers(&packages, &Packages::new(), path).is_some()
    })
}

/// The dependency nodes whose installed closure differs between the two revisions; `None`
/// when either revision has no comparable lockfile.
pub(super) fn changed(head: &impl Source, base: &impl Source, path: &Path) -> Option<BTreeSet<PathBuf>> {
    let (old, new) = (packages(base, path)?, packages(head, path)?);
    let mut nodes = consumers(&old, &new, path)?;
    nodes.extend(consumers(&new, &old, path)?);
    Some(nodes)
}
