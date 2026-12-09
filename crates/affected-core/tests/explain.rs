#![expect(clippy::unwrap_used, reason = "fixture helpers fail the test on any setup error")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use affected_core::{Entry, KeepGraphs, Options, Report, Side, analyze};
use tempfile::TempDir;

struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        let repo = Self { dir: tempfile::tempdir().unwrap() };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.email", "test@localhost"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.write(files);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "base"]);
        repo.git(&["switch", "-qc", "change"]);
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(self.path()).args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn write(&self, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let full = self.path().join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, contents).unwrap();
        }
    }

    fn analyze(&self, graphs: KeepGraphs) -> Report {
        let options = Options::new(self.path())
            .entry("app", Entry::Files(vec![PathBuf::from("index.ts")]))
            .entry("other", Entry::Files(vec![PathBuf::from("other.ts")]))
            .base("main")
            .graphs(graphs);
        analyze(&options).unwrap()
    }
}

fn chains(report: &Report, limit: usize) -> (Vec<(Side, Vec<String>)>, bool) {
    let explanation = report.explain("app", limit).unwrap();
    assert_eq!(explanation.entry, "app");
    (explanation.chains.into_iter().map(|chain| (chain.side, chain.files)).collect(), explanation.truncated)
}

fn files(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| (*path).to_owned()).collect()
}

fn diamond() -> Repo {
    Repo::new(&[
        ("index.ts", "import './a'\nimport './b'\nimport './c'"),
        ("a.ts", "import './shared'"),
        ("b.ts", "import './shared'"),
        ("c.ts", "import './a'"),
        ("shared.ts", "export const s = 1"),
        ("other.ts", "export const o = 1"),
    ])
}

#[test]
fn every_chain_is_listed_shortest_first() {
    let repo = diamond();
    repo.write(&[("shared.ts", "export const s = 2")]);
    let report = repo.analyze(KeepGraphs::Entries(vec!["app".into()]));
    let (found, truncated) = chains(&report, 20);
    assert_eq!(
        found,
        [
            (Side::Head, files(&["index.ts", "a.ts", "shared.ts"])),
            (Side::Head, files(&["index.ts", "b.ts", "shared.ts"])),
            (Side::Head, files(&["index.ts", "c.ts", "a.ts", "shared.ts"])),
        ]
    );
    assert!(!truncated);
    assert_eq!(report.explain("other", 20), None, "only the kept entries can be explained");
    assert_eq!(report.explain("missing", 20), None);
}

#[test]
fn the_limit_truncates_explicitly() {
    let repo = diamond();
    repo.write(&[("shared.ts", "export const s = 2")]);
    let report = repo.analyze(KeepGraphs::All);
    let (found, truncated) = chains(&report, 2);
    assert_eq!(found.len(), 2);
    assert!(truncated);
    assert!(found.iter().all(|(_, chain)| chain.len() == 3), "the shortest chains survive the cap");
}

#[test]
fn combinatorial_graphs_stay_bounded() {
    // Twelve layers of two files each: 4096 chains to the bottom.
    let mut sources: Vec<(String, String)> = vec![("index.ts".into(), "import './l0a'\nimport './l0b'".into())];
    for layer in 0..12 {
        let next = if layer == 11 {
            "import './leaf'".to_owned()
        } else {
            format!("import './l{n}a'\nimport './l{n}b'", n = layer + 1)
        };
        sources.push((format!("l{layer}a.ts"), next.clone()));
        sources.push((format!("l{layer}b.ts"), next));
    }
    sources.push(("leaf.ts".into(), "export const x = 1".into()));
    sources.push(("other.ts".into(), String::new()));
    let borrowed: Vec<(&str, &str)> = sources.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let repo = Repo::new(&borrowed);
    repo.write(&[("leaf.ts", "export const x = 2")]);
    let report = repo.analyze(KeepGraphs::All);
    let (found, truncated) = chains(&report, 20);
    assert_eq!(found.len(), 20);
    assert!(truncated);
    assert!(found.iter().all(|(_, chain)| chain.len() == 14 && chain.last().unwrap() == "leaf.ts"));
}

#[test]
fn a_chain_only_at_the_fork_point_is_a_removed_import() {
    let repo = Repo::new(&[
        ("index.ts", "import './old'\nimport './a'"),
        ("old.ts", "import './shared'"),
        ("a.ts", "import './shared'"),
        ("shared.ts", "export const s = 1"),
        ("other.ts", ""),
    ]);
    repo.write(&[("index.ts", "import './a'"), ("shared.ts", "export const s = 2")]);
    let report = repo.analyze(KeepGraphs::All);
    let (found, truncated) = chains(&report, 20);
    assert_eq!(
        found,
        [
            (Side::Head, files(&["index.ts"])),
            (Side::Head, files(&["index.ts", "a.ts", "shared.ts"])),
            (Side::Base, files(&["index.ts", "old.ts", "shared.ts"])),
        ],
        "a chain on both sides is listed once, as head"
    );
    assert!(!truncated);
    let (limited, truncated) = chains(&report, 1);
    assert_eq!(
        limited,
        [
            (Side::Head, files(&["index.ts"])),
            (Side::Head, files(&["index.ts", "a.ts", "shared.ts"])),
            (Side::Base, files(&["index.ts", "old.ts", "shared.ts"])),
        ],
        "chains head already lists do not use up the base limit"
    );
    assert!(!truncated);
    let explanation = report.explain("app", 20).unwrap();
    assert_eq!(
        explanation.to_json(),
        serde_json::json!({
            "entry": "app",
            "chains": [
                { "side": "head", "files": ["index.ts"] },
                { "side": "head", "files": ["index.ts", "a.ts", "shared.ts"] },
                { "side": "base", "files": ["index.ts", "old.ts", "shared.ts"] },
            ],
            "truncated": false,
        })
    );
    assert_eq!(
        explanation.text(),
        "app  3 chains\n  head  index.ts\n  head  index.ts → a.ts → shared.ts\n  base  index.ts → old.ts → shared.ts  (removed import)"
    );
}

#[test]
fn graphs_are_kept_only_on_request() {
    let repo = diamond();
    repo.write(&[("shared.ts", "export const s = 2")]);
    let report = repo.analyze(KeepGraphs::None);
    assert_eq!(report.explain("app", 20), None);
    assert_eq!(report.graph().to_json(), serde_json::json!({ "entries": [], "nodes": [], "edges": [] }));
}

#[test]
fn graph_exports_mark_entries_changes_and_sides() {
    let repo = Repo::new(&[
        ("index.ts", "import './old'\nimport './a'"),
        ("old.ts", ""),
        ("a.ts", "export const a = 1"),
        ("other.ts", "import './a'"),
    ]);
    repo.write(&[("index.ts", "import './a'\nimport './new'"), ("new.ts", ""), ("a.ts", "export const a = 2")]);
    let report = repo.analyze(KeepGraphs::All);
    let json = report.graph().to_json();
    assert_eq!(
        json["entries"],
        serde_json::json!([{ "name": "app", "roots": ["index.ts"] }, { "name": "other", "roots": ["other.ts"] }])
    );
    assert_eq!(
        json["nodes"],
        serde_json::json!([
            { "path": "a.ts", "kind": "file", "changed": true },
            { "path": "index.ts", "kind": "entry", "changed": true },
            { "path": "new.ts", "kind": "file", "changed": true },
            { "path": "old.ts", "kind": "file", "changed": false },
            { "path": "other.ts", "kind": "entry", "changed": false },
        ])
    );
    assert_eq!(
        json["edges"],
        serde_json::json!([
            { "from": "index.ts", "to": "a.ts", "kind": "import", "side": "both" },
            { "from": "index.ts", "to": "new.ts", "kind": "import", "side": "head" },
            { "from": "index.ts", "to": "old.ts", "kind": "import", "side": "base" },
            { "from": "other.ts", "to": "a.ts", "kind": "import", "side": "both" },
        ])
    );
    let dot = report.dot();
    assert!(dot.starts_with("digraph affected {\n"), "{dot}");
    assert!(dot.contains("  n0 [label=\"a.ts\", style=filled, fillcolor=\"#f8d7da\", color=\"#b02a37\"];"), "{dot}");
    assert!(dot.contains("  n3 [label=\"old.ts\"];"), "{dot}");
    assert!(dot.contains("  n1 -> n3 [style=dashed];"), "{dot}");
    assert!(dot.contains("  n1 -> n2 [style=bold];"), "{dot}");
    assert!(dot.contains("  n1 -> n0;"), "{dot}");
    assert!(dot.contains("  e1 [label=\"other\", shape=octagon];\n  e1 -> n4 [style=dotted];"), "{dot}");
    assert!(dot.ends_with('}'));
}
