//! Finds coverage reports and tells what wrote them, so nobody has to say.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Kind {
    V8,
    Istanbul,
    Lcov,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::V8 => "v8",
            Self::Istanbul => "istanbul",
            Self::Lcov => "lcov",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Input {
    pub kind: Kind,
    pub path: PathBuf,
}

/// How much of a file says what it is.
const SNIFF_BYTES: u64 = 64 * 1024;
/// How far below the working directory reports are looked for.
const SEARCH_DEPTH: usize = 5;
const NEVER_SEARCHED: &[&str] = &["node_modules", ".git", "dist", "build", "target", ".next", ".turbo", ".cache"];
const REPORT_DIRECTORIES: &[&str] = &["coverage", ".nyc_output", ".v8-coverage"];

/// What wrote `path`, from how it starts.
pub(crate) fn sniff(path: &Path) -> Option<Kind> {
    let mut head = Vec::new();
    fs::File::open(path).ok()?.take(SNIFF_BYTES).read_to_end(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head);
    let text = head.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with('[') {
        return text.contains("\"functions\"").then_some(Kind::V8);
    }
    if text.starts_with('{') {
        // V8 opens with `result`, but a source map cache can come first in a hand-merged file.
        if text.contains("\"statementMap\"") {
            return Some(Kind::Istanbul);
        }
        let v8 = text.contains("\"result\"") && (text.contains("\"functions\"") || text.contains("\"scriptId\""));
        return (v8 || text.contains("\"source-map-cache\"")).then_some(Kind::V8);
    }
    let record = |line: &str| ["TN:", "SF:", "DA:", "FN:", "FNDA:", "BRDA:"].iter().any(|key| line.starts_with(key));
    text.lines().take(8).any(|line| record(line.trim())).then_some(Kind::Lcov)
}

fn files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
    let mut files: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_file()).collect();
    files.sort_unstable();
    files
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extensions.contains(&extension))
}

fn of_kind(candidates: Vec<PathBuf>, kind: Kind) -> Vec<Input> {
    candidates.into_iter().filter(|path| sniff(path) == Some(kind)).map(|path| Input { kind, path }).collect()
}

/// The reports in one directory. A directory often holds the same run several times over:
/// the most exact account wins, raw V8 before Istanbul before lcov.
pub(crate) fn directory(directory: &Path) -> Vec<Input> {
    let here = files(directory);
    let json =
        |files: &[PathBuf]| files.iter().filter(|path| has_extension(path, &["json"])).cloned().collect::<Vec<_>>();
    // c8 keeps the raw output in `tmp`; Node writes it wherever NODE_V8_COVERAGE points.
    for raw in [json(&here), json(&files(&directory.join("tmp")))] {
        let found = of_kind(raw, Kind::V8);
        if !found.is_empty() {
            return found;
        }
    }
    let named =
        |name: &str| here.iter().filter(|path| path.file_name().is_some_and(|file| file == name)).cloned().collect();
    let merged = of_kind(named("coverage-final.json"), Kind::Istanbul);
    if !merged.is_empty() {
        return merged;
    }
    let found = of_kind(json(&here), Kind::Istanbul);
    if !found.is_empty() {
        return found;
    }
    let traces = here.iter().filter(|path| has_extension(path, &["info", "lcov"])).cloned().collect();
    of_kind(traces, Kind::Lcov)
}

/// The reports `path` stands for: itself, or what its directory and the directories below it hold.
pub(crate) fn explicit(path: &Path) -> Result<Vec<Input>, String> {
    if path.is_dir() {
        let mut found = Vec::new();
        tree(path, SEARCH_DEPTH, &mut found);
        return if found.is_empty() { Err(format!("no coverage reports in '{}'", path.display())) } else { Ok(found) };
    }
    if !path.is_file() {
        return Err(format!("no such file or directory: '{}'", path.display()));
    }
    match sniff(path) {
        Some(kind) => Ok(vec![Input { kind, path: path.to_owned() }]),
        None => Err(format!("'{}' is not V8, Istanbul or lcov coverage", path.display())),
    }
}

/// Reports where tools leave them, when none are named: where `NODE_V8_COVERAGE` points,
/// else the report directories at and below `cwd`.
pub(crate) fn discover(cwd: &Path, node_v8_coverage: Option<&str>) -> Vec<Input> {
    if let Some(configured) = node_v8_coverage.filter(|configured| !configured.is_empty()) {
        let found = directory(&cwd.join(configured));
        if !found.is_empty() {
            return found;
        }
    }
    let mut found = Vec::new();
    search(cwd, SEARCH_DEPTH, &mut found);
    found
}

/// The reports at and below `cwd` written at or after `since`.
pub(crate) fn written_since(cwd: &Path, since: SystemTime) -> Vec<PathBuf> {
    let fresh = |path: &PathBuf| fs::metadata(path).and_then(|file| file.modified()).is_ok_and(|at| at >= since);
    discover(cwd, None).into_iter().map(|input| input.path).filter(fresh).collect()
}

/// The reports of a directory someone named, such as downloaded CI artifacts with one directory per
/// job: a directory's own reports, else those of the directories below it.
fn tree(directory_path: &Path, depth: usize, found: &mut Vec<Input>) {
    let here = directory(directory_path);
    if !here.is_empty() {
        found.extend(here);
        return;
    }
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(directory_path) else { return };
    let mut below: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    below.sort_unstable();
    for path in below {
        if path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !NEVER_SEARCHED.contains(&name)) {
            tree(&path, depth - 1, found);
        }
    }
}

fn search(directory_path: &Path, depth: usize, found: &mut Vec<Input>) {
    let Ok(entries) = fs::read_dir(directory_path) else { return };
    let mut below: Vec<PathBuf> =
        entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    below.sort_unstable();
    for path in below {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        if REPORT_DIRECTORIES.contains(&name) {
            found.extend(directory(&path));
        } else if depth > 0 && !NEVER_SEARCHED.contains(&name) {
            search(&path, depth - 1, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{Kind, directory, discover, explicit, sniff};

    #[test]
    fn reports_are_told_apart_by_how_they_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            fs::write(&path, text).expect("write");
            path
        };
        assert_eq!(
            sniff(&write("a.json", r#"{"result":[{"scriptId":"1","url":"x","functions":[]}]}"#)),
            Some(Kind::V8)
        );
        assert_eq!(sniff(&write("b.json", r#"[{"url":"x","functions":[]}]"#)), Some(Kind::V8));
        assert_eq!(sniff(&write("c.json", r#"{"/a.js":{"path":"/a.js","statementMap":{}}}"#)), Some(Kind::Istanbul));
        assert_eq!(sniff(&write("d.info", "TN:\nSF:a.js\nend_of_record\n")), Some(Kind::Lcov));
        assert_eq!(sniff(&write("e.json", r#"{"name":"package"}"#)), None);
        assert_eq!(sniff(&write("f.txt", "hello")), None);
    }

    #[test]
    fn the_most_exact_report_in_a_directory_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let coverage = dir.path().join("packages/a/coverage");
        fs::create_dir_all(coverage.join("tmp")).expect("mkdir");
        fs::write(coverage.join("lcov.info"), "SF:a.js\nend_of_record\n").expect("write");
        fs::write(coverage.join("coverage-final.json"), r#"{"/a.js":{"statementMap":{}}}"#).expect("write");
        let kinds = |found: Vec<super::Input>| found.into_iter().map(|input| input.kind).collect::<Vec<_>>();
        assert_eq!(kinds(directory(&coverage)), [Kind::Istanbul]);
        fs::write(coverage.join("tmp/coverage-1.json"), r#"{"result":[{"url":"x","functions":[]}]}"#).expect("write");
        assert_eq!(kinds(directory(&coverage)), [Kind::V8]);
        assert_eq!(kinds(discover(dir.path(), None)), [Kind::V8]);

        fs::create_dir_all(dir.path().join("node_modules/x/coverage")).expect("mkdir");
        fs::write(dir.path().join("node_modules/x/coverage/lcov.info"), "SF:a.js\n").expect("write");
        assert_eq!(discover(dir.path(), None).len(), 1);
    }

    #[test]
    fn a_named_directory_reads_the_reports_below_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        for shard in ["coverage-1/server", "coverage-1/web", "coverage-2/web"] {
            fs::create_dir_all(dir.path().join(shard)).expect("mkdir");
            fs::write(dir.path().join(shard).join("coverage-final.json"), r#"{"/a.js":{"statementMap":{}}}"#)
                .expect("write");
        }
        fs::create_dir_all(dir.path().join("coverage-2/node_modules/x")).expect("mkdir");
        fs::write(dir.path().join("coverage-2/node_modules/x/lcov.info"), "SF:a.js\n").expect("write");
        let found = explicit(dir.path()).expect("reports");
        assert_eq!(found.len(), 3);
        assert!(found.iter().all(|input| input.kind == Kind::Istanbul));
        assert!(explicit(&dir.path().join("coverage-2/node_modules/missing")).is_err());
    }
}
