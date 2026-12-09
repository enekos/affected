//! Finds the file on disk that a report means by a path or URL.

use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rustc_hash::FxHashMap;

/// Turns a `file:` URL or a path as written in a report into a path. `None` for other schemes.
pub(crate) fn from_url(url: &str) -> Option<PathBuf> {
    let Some(rest) = url.strip_prefix("file://") else {
        return (!url.contains("://") && !url.starts_with("node:") && !url.is_empty()).then(|| PathBuf::from(url));
    };
    // `file:///path` and `file://localhost/path`; anything else is another machine.
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path.starts_with('/') {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.bytes();
    while let Some(byte) = rest.next() {
        if byte == b'%' {
            let hex = [rest.next()?, rest.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    // `/C:/dir` names a drive.
    let drive = matches!(path.as_bytes(), [b'/', letter, b':', ..] if letter.is_ascii_alphabetic());
    Some(PathBuf::from(if drive { path.get(1..).unwrap_or(&path) } else { &path }))
}

/// Drops `.` and resolves `..` without touching the disk.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            component => out.push(component),
        }
    }
    out
}

#[derive(Debug)]
pub(crate) struct Resolver {
    /// The repository root, or the working directory outside one.
    pub root: PathBuf,
    cwd: PathBuf,
    /// Known files relative to `root`, by file name, for reports written on another machine.
    by_name: FxHashMap<String, Vec<String>>,
    found: Mutex<FxHashMap<(PathBuf, PathBuf), Option<PathBuf>>>,
}

impl Resolver {
    pub(crate) fn new(root: PathBuf, cwd: PathBuf, known: &[String]) -> Self {
        let mut by_name: FxHashMap<String, Vec<String>> = FxHashMap::default();
        for file in known {
            let name = file.rsplit('/').next().unwrap_or(file);
            by_name.entry(name.to_owned()).or_default().push(file.clone());
        }
        Self { root, cwd, by_name, found: Mutex::default() }
    }

    /// The existing file `path` names, as written by a report living in `base`.
    pub(crate) fn resolve(&self, path: &Path, base: &Path) -> Option<PathBuf> {
        let key = (path.to_owned(), base.to_owned());
        if let Some(found) = self.found.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return found.clone();
        }
        let found = self.find(path, base);
        self.found.lock().unwrap_or_else(PoisonError::into_inner).insert(key, found.clone());
        found
    }

    fn find(&self, path: &Path, base: &Path) -> Option<PathBuf> {
        let existing = |path: &Path| path.is_file().then(|| dunce::canonicalize(path).ok()).flatten();
        if path.is_absolute() {
            if let Some(found) = existing(path) {
                return Some(found);
            }
        } else {
            // The report's directory and each one above it, then where the command runs.
            let above = base.ancestors().take_while(|dir| dir.starts_with(&self.root));
            let anchors = above.chain([self.cwd.as_path(), self.root.as_path()]);
            if let Some(found) = anchors.map(|anchor| normalize(&anchor.join(path))).find_map(|path| existing(&path)) {
                return Some(found);
            }
        }
        self.by_suffix(path).and_then(|relative| existing(&self.root.join(relative)))
    }

    /// The one known file sharing the longest run of trailing components with `path`.
    fn by_suffix(&self, path: &Path) -> Option<&str> {
        let wanted: Vec<&str> = path
            .components()
            .rev()
            .map_while(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect();
        let candidates = self.by_name.get(*wanted.first()?)?;
        let shared =
            |candidate: &str| candidate.rsplit('/').zip(&wanted).take_while(|(have, want)| have == *want).count();
        let best = candidates.iter().map(|candidate| shared(candidate)).max()?;
        let mut matching = candidates.iter().filter(|candidate| shared(candidate) == best);
        let found = matching.next()?;
        // A bare file name shared by chance is not a match; two equally good ones are a guess.
        (matching.next().is_none() && (best > 1 || wanted.len() == 1)).then_some(found.as_str())
    }

    /// Where the machine that wrote `name` had the repository, given the file `name` turned out
    /// to be: `name` less the components of that file's place under the root. A rooted name
    /// counts though it has no drive: on Windows, `/home/runner/...` from a Linux report.
    pub(crate) fn root_of(&self, name: &Path, found: &Path) -> Option<PathBuf> {
        if !name.has_root() {
            return None;
        }
        let relative = self.relative(found)?;
        let mut root = normalize(name);
        for part in relative.rsplit('/') {
            if root.file_name()?.to_str()? != part {
                return None;
            }
            root.pop();
        }
        Some(root)
    }

    /// The existing file `name` is under the longest of `roots` that holds it.
    pub(crate) fn under(&self, name: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
        let name = normalize(name);
        let rest = roots
            .iter()
            .filter_map(|root| name.strip_prefix(root).ok().map(|rest| (root.components().count(), rest)))
            .max_by_key(|(depth, _)| *depth)?
            .1;
        if rest.as_os_str().is_empty() || !rest.components().all(|component| matches!(component, Component::Normal(_)))
        {
            return None;
        }
        let path = self.root.join(rest);
        path.is_file().then(|| dunce::canonicalize(path).ok()).flatten().filter(|path| path.starts_with(&self.root))
    }

    /// `path` relative to the root with forward slashes, or `None` outside it.
    pub(crate) fn relative(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(&self.root).ok()?;
        let parts: Option<Vec<&str>> = relative.components().map(|component| component.as_os_str().to_str()).collect();
        Some(parts?.join("/"))
    }

    /// The name a file is reported under.
    pub(crate) fn display(&self, path: &Path) -> String {
        self.relative(path).unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Resolver, from_url, normalize};

    #[test]
    fn file_urls_decode_and_other_schemes_do_not() {
        assert_eq!(from_url("file:///a/b%20c/d.ts"), Some(PathBuf::from("/a/b c/d.ts")));
        assert_eq!(from_url("file:///C:/a/b.ts"), Some(PathBuf::from("C:/a/b.ts")));
        assert_eq!(from_url("file:///a/%C3%A9.ts?x=1"), Some(PathBuf::from("/a/é.ts")));
        assert_eq!(from_url("src/a.ts"), Some(PathBuf::from("src/a.ts")));
        assert_eq!(from_url("node:internal/modules/cjs/loader"), None);
        assert_eq!(from_url("https://example.test/a.js"), None);
        assert_eq!(from_url("file://host/a.js"), None);
    }

    #[test]
    fn dots_resolve_without_the_disk() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize(Path::new("../a")), PathBuf::from("../a"));
    }

    #[test]
    fn a_path_from_another_machine_matches_by_its_longest_unique_tail() {
        let known = ["packages/a/src/index.ts", "packages/b/src/index.ts", "packages/a/src/only.ts"].map(String::from);
        let resolver = Resolver::new(PathBuf::from("/repo"), PathBuf::from("/repo"), &known);
        assert_eq!(resolver.by_suffix(Path::new("/ci/work/packages/b/src/index.ts")), Some("packages/b/src/index.ts"));
        assert_eq!(resolver.by_suffix(Path::new("/ci/work/src/index.ts")), None);
        assert_eq!(resolver.by_suffix(Path::new("/elsewhere/only.ts")), None);
        assert_eq!(resolver.by_suffix(Path::new("only.ts")), Some("packages/a/src/only.ts"));
        assert_eq!(resolver.by_suffix(Path::new("missing.ts")), None);
    }
}
