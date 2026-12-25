#![expect(clippy::unwrap_used, reason = "fixture helpers fail the test on any setup error")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use affected_core::{
    Entry, EntryReport, Link, LinkFrom, Options, Repo as Checkout, analyze, expand, expand_entry_paths, stack_parent,
};
use tempfile::TempDir;

struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Self {
        Self::init(tempfile::tempdir().unwrap(), files)
    }

    fn init(dir: TempDir, files: &[(&str, &str)]) -> Self {
        let repo = Self { dir };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.email", "test@localhost"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.write(files);
        repo.commit("base");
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

    fn remove(&self, path: &str) {
        fs::remove_file(self.path().join(path)).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
    }

    fn branch(&self, name: &str) {
        self.git(&["switch", "-qc", name]);
    }

    fn analyze(&self, entry: Entry) -> EntryReport {
        let options = Options::new(self.path()).entry("app", entry).base("main");
        analyze(&options).unwrap().entries.remove(0)
    }
}

fn tsconfig(include: &str) -> String {
    format!(
        r#"{{ "compilerOptions": {{ "strict": true, }}, // comment
        "include": [{include}] }}"#
    )
}

fn config(path: &str) -> Entry {
    Entry::Tsconfig(PathBuf::from(path))
}

#[test]
fn a_deep_dependency_change_hits_with_the_shortest_chain() {
    let repo = Repo::new(&[
        ("app/tsconfig.json", &tsconfig(r#""index.ts""#)),
        ("app/index.ts", "import { a } from './a.js'\nexport const x = a"),
        ("app/a.ts", "export { b as a } from './lib/b'"),
        ("app/lib/b.ts", "import { c } from '../../shared/c'\nexport const b = c"),
        ("shared/c.ts", "export const c = 1"),
        ("shared/unrelated.ts", "export const u = 1"),
    ]);
    repo.branch("change");
    repo.write(&[("shared/c.ts", "export const c = 2"), ("shared/unrelated.ts", "export const u = 2")]);

    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["shared/c.ts"]);
    assert_eq!(report.chain, ["app/index.ts", "app/a.ts", "app/lib/b.ts", "shared/c.ts"]);
    assert!(report.files.contains(&"app/tsconfig.json".to_owned()));
    assert!(!report.files.contains(&"shared/unrelated.ts".to_owned()));
}

#[test]
fn unrelated_changes_do_not_hit() {
    let repo = Repo::new(&[
        ("app/tsconfig.json", &tsconfig(r#""src""#)),
        ("app/src/index.ts", "export const x = 1"),
        ("other/index.ts", "export const y = 1"),
    ]);
    repo.write(&[("other/index.ts", "export const y = 2")]);
    let report = repo.analyze(config("app/tsconfig.json"));
    assert!(!report.is_hit());
    assert_eq!(report.files, ["app/src/index.ts", "app/tsconfig.json"]);
}

#[test]
fn an_import_removed_by_the_change_still_counts() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{ "files": ["index.ts"] }"#),
        ("index.ts", "import './old'"),
        ("old.ts", "export {}"),
    ]);
    repo.branch("change");
    repo.write(&[("index.ts", "import './new'"), ("new.ts", "export {}")]);
    repo.remove("old.ts");
    repo.commit("swap helper");

    let report = repo.analyze(config("tsconfig.json"));
    assert_eq!(report.hits, ["index.ts", "new.ts", "old.ts"]);
    assert_eq!(report.chain, ["index.ts"]);
}

#[test]
fn a_deleted_file_reached_only_at_the_fork_point_hits() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{ "files": ["index.ts"] }"#),
        ("index.ts", "import './helper'"),
        ("helper.ts", "import './gone'"),
        ("gone.ts", "export {}"),
    ]);
    repo.branch("change");
    repo.write(&[("helper.ts", "export {}")]);
    repo.remove("gone.ts");
    repo.commit("drop");
    let report = repo.analyze(config("tsconfig.json"));
    assert_eq!(report.hits, ["gone.ts", "helper.ts"]);
    assert_eq!(report.chain, ["index.ts", "helper.ts"]);
}

#[test]
fn a_submodule_bump_hits_every_file_imported_from_it() {
    let lib = Repo::new(&[("index.ts", "export const x = 1")]);
    let repo = Repo::new(&[
        ("app/tsconfig.json", &tsconfig(r#""src""#)),
        ("app/src/index.ts", "import { x } from '../../vendor/lib/index'"),
        ("other/tsconfig.json", &tsconfig(r#""src""#)),
        ("other/src/index.ts", "export const y = 1"),
    ]);
    let source = lib.path().to_string_lossy().replace('\\', "/");
    repo.git(&["-c", "protocol.file.allow=always", "submodule", "add", "-q", &source, "vendor/lib"]);
    repo.commit("add submodule");
    repo.branch("bump");
    let identity = ["-c", "user.email=test@localhost", "-c", "user.name=Test"];
    fs::write(repo.path().join("vendor/lib/index.ts"), "export const x = 2").unwrap();
    repo.git(&[&["-C", "vendor/lib"][..], &identity, &["commit", "-qam", "bump"]].concat());
    repo.commit("bump submodule");

    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["vendor/lib"]);
    assert_eq!(report.chain, ["app/src/index.ts", "vendor/lib/index.ts", "vendor/lib"]);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert!(!repo.analyze(config("other/tsconfig.json")).is_hit());
}

#[test]
fn follows_tsconfig_paths_and_package_imports_with_custom_conditions() {
    let repo = Repo::new(&[
        (
            "tsconfig.json",
            r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@lib/*": ["lib/*"] },
                 "customConditions": ["source"], "module": "nodenext", "moduleResolution": "nodenext" },
                 "files": ["index.ts"] }"#,
        ),
        (
            "package.json",
            r##"{ "type": "module", "imports": { "#util/*": { "source": "./util/*.ts", "default": "./dist/*.js" } } }"##,
        ),
        ("index.ts", "import { a } from '@lib/a'\nimport { u } from '#util/u'\nexport const x = a + u"),
        ("lib/a.ts", "export const a = 1"),
        ("util/u.ts", "export const u = 1"),
    ]);
    repo.write(&[("util/u.ts", "export const u = 2"), ("lib/a.ts", "export const a = 2")]);
    let report = repo.analyze(config("tsconfig.json"));
    assert_eq!(report.hits, ["lib/a.ts", "util/u.ts"]);
}

#[test]
fn type_only_imports_are_optional() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{ "files": ["index.ts"] }"#),
        ("index.ts", "import type { T } from './types'\nexport const x: T = 1"),
        ("types.ts", "export type T = number"),
    ]);
    repo.write(&[("types.ts", "export type T = 1")]);
    assert!(repo.analyze(config("tsconfig.json")).is_hit());
    let options = Options::new(repo.path()).entry("app", config("tsconfig.json")).base("main").types(false);
    assert!(!analyze(&options).unwrap().entries[0].is_hit());
}

#[test]
fn a_config_change_hits_through_the_extends_chain() {
    let repo = Repo::new(&[
        ("tsconfig.base.json", r#"{ "compilerOptions": { "strict": true } }"#),
        ("app/tsconfig.json", r#"{ "extends": "../tsconfig.base", "include": ["*.ts"] }"#),
        ("app/index.ts", "export {}"),
    ]);
    repo.write(&[("tsconfig.base.json", r#"{ "compilerOptions": { "strict": false } }"#)]);
    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["tsconfig.base.json"]);
    assert_eq!(report.chain, ["tsconfig.base.json"]);
}

#[test]
fn file_entries_see_uncommitted_and_untracked_changes() {
    let repo = Repo::new(&[("src/main.ts", "export {}"), ("src/a.ts", "export {}")]);
    repo.write(&[("src/main.ts", "import './a'\nimport './fresh'"), ("src/fresh.ts", "export {}")]);
    let report = repo.analyze(Entry::Files(vec!["src/main.ts".into()]));
    assert_eq!(report.hits, ["src/fresh.ts", "src/main.ts"]);
    let committed = Options::new(repo.path())
        .entry("app", Entry::Files(vec!["src/main.ts".into()]))
        .base("main")
        .uncommitted(false);
    assert!(!analyze(&committed).unwrap().entries[0].is_hit());
}

#[test]
fn packages_in_node_modules_are_not_followed() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("index.ts", "import { x } from 'dep'\nimport { readFileSync } from 'node:fs'\nexport const y = x"),
        ("node_modules/dep/package.json", r#"{ "name": "dep", "main": "index.js" }"#),
        ("node_modules/dep/index.js", "exports.x = 1"),
    ]);
    let report = repo.analyze(Entry::Files(vec!["index.ts".into()]));
    assert_eq!(report.files, ["index.ts"]);
}

#[test]
fn an_entry_added_by_the_change_has_no_fork_point_graph() {
    let repo = Repo::new(&[("readme.md", "hi")]);
    repo.branch("change");
    repo.write(&[("tsconfig.json", r#"{ "files": ["index.ts"] }"#), ("index.ts", "export {}")]);
    repo.commit("add app");
    assert_eq!(repo.analyze(config("tsconfig.json")).hits, ["index.ts", "tsconfig.json"]);
}

#[test]
fn explicit_changes_work_without_git() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("index.ts"), "import './a'").unwrap();
    fs::write(dir.path().join("a.ts"), "export {}").unwrap();
    let options =
        Options::new(dir.path()).entry("app", Entry::Files(vec!["index.ts".into()])).changed(vec!["a.ts".into()]);
    let report = analyze(&options).unwrap();
    assert_eq!(report.changed, ["a.ts"]);
    assert_eq!(report.entries[0].chain, ["index.ts", "a.ts"]);
}

#[test]
fn reports_missing_inputs() {
    let repo = Repo::new(&[("index.ts", "export {}")]);
    let missing = Options::new(repo.path()).entry("app", config("nope/tsconfig.json")).base("main");
    assert!(matches!(analyze(&missing), Err(affected_core::Error::EntryNotFound(_))));
    let no_changes = Options::new(repo.path()).entry("app", Entry::Files(vec!["index.ts".into()]));
    assert!(matches!(analyze(&no_changes), Err(affected_core::Error::NoChanges)));
}

#[test]
fn a_tsconfig_extending_generated_config_still_resolves_relative_imports() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{ "extends": "./.svelte-kit/tsconfig.json" }"#),
        ("src/routes/page.ts", "import { a } from '../gen/a_pb';"),
        ("src/gen/a_pb.ts", "export const a = 1;"),
    ]);
    repo.branch("change");
    repo.write(&[("src/gen/a_pb.ts", "export const a = 2;")]);
    let files = Options::new(repo.path()).entry("page", Entry::Files(vec!["src/routes/page.ts".into()])).base("main");
    let report = analyze(&files).unwrap();
    assert_eq!(report.entries[0].chain, ["src/routes/page.ts", "src/gen/a_pb.ts"]);
    assert!(report.entries[0].diagnostics.iter().any(|d| d.expression.contains("svelte-kit sync")));

    let project = Options::new(repo.path()).entry("app", config("tsconfig.json")).base("main");
    let error = analyze(&project).unwrap_err();
    assert!(matches!(error, affected_core::Error::MissingExtends { .. }), "{error}");
}

#[test]
fn a_solution_tsconfig_reaches_its_referenced_projects() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{ "files": [], "references": [{ "path": "./tsconfig.app.json" }, { "path": "lib" }] }"#),
        ("tsconfig.app.json", r#"{ "include": ["src"] }"#),
        ("src/index.ts", "export {}"),
        ("lib/tsconfig.json", r#"{ "include": ["*.ts"] }"#),
        ("lib/a.ts", "export {}"),
    ]);
    repo.write(&[("lib/a.ts", "export const a = 1")]);
    let report = repo.analyze(config("tsconfig.json"));
    assert_eq!(report.hits, ["lib/a.ts"]);
    assert!(report.files.contains(&"src/index.ts".to_owned()));
}

#[test]
fn a_package_extends_is_followed_through_node_modules() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("config/package.json", r#"{ "name": "@ws/config" }"#),
        ("config/base.json", r#"{ "compilerOptions": { "allowJs": true } }"#),
        ("app/tsconfig.json", r#"{ "extends": "@ws/config/base.json", "include": ["src"] }"#),
        ("app/src/index.js", "export {}"),
    ]);
    fs::create_dir_all(repo.path().join("app/node_modules/@ws")).unwrap();
    symlink_dir(&repo.path().join("config"), &repo.path().join("app/node_modules/@ws/config"));
    repo.write(&[("config/base.json", r#"{ "compilerOptions": { "allowJs": true, "strict": true } }"#)]);
    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["config/base.json"]);
    assert!(report.files.contains(&"app/src/index.js".to_owned()));
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

#[test]
fn a_dependency_bump_hits_the_files_importing_it() {
    let repo = Repo::new(&[
        ("package.json", r#"{ "dependencies": { "zod": "^3.0.0", "left-pad": "1.0.0" } }"#),
        ("a.ts", "import { z } from 'zod'"),
        ("b.ts", "import pad from 'left-pad'"),
    ]);
    repo.write(&[("package.json", r#"{ "dependencies": { "zod": "^3.1.0", "left-pad": "1.0.0" }, "scripts": {} }"#)]);
    let options = Options::new(repo.path())
        .entry("a", Entry::Files(vec!["a.ts".into()]))
        .entry("b", Entry::Files(vec!["b.ts".into()]))
        .base("main");
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].hits, ["package.json#zod"]);
    assert_eq!(report.entries[0].chain, ["a.ts", "package.json#zod"]);
    assert_eq!(report.entries[0].files, ["a.ts"]);
    assert!(!report.entries[1].is_hit());
    assert_eq!(report.changed, ["package.json"]);
}

#[test]
fn globs_and_asset_paths_are_edges() {
    let repo = Repo::new(&[
        ("main.ts", "import.meta.glob('./pages/*.ts')\nreadFileSync(join(__dirname, 'prompts', 'a.md'))"),
        ("pages/a.ts", "export {}"),
        ("prompts/a.md", "hi"),
    ]);
    repo.write(&[("pages/b.ts", "export {}"), ("prompts/a.md", "hello")]);
    let report = repo.analyze(Entry::Files(vec!["main.ts".into()]));
    assert_eq!(report.hits, ["pages/b.ts", "prompts/a.md"]);
}

#[test]
fn an_entry_deleted_by_the_change_hits_through_the_fork_point() {
    let repo = Repo::new(&[("main.ts", "import './a'"), ("a.ts", "export {}")]);
    repo.branch("change");
    repo.remove("main.ts");
    repo.commit("drop entry");
    assert_eq!(repo.analyze(Entry::Files(vec!["main.ts".into()])).hits, ["main.ts"]);
}

#[test]
fn global_and_entry_inputs_hit_without_an_import() {
    let repo =
        Repo::new(&[("a.ts", "export {}"), ("b.ts", "export {}"), ("global.yml", "v1"), ("templates/a.hbs", "hi")]);
    repo.write(&[("global.yml", "v2"), ("templates/a.hbs", "hello")]);
    let entries = Options::new(repo.path())
        .entry("a", Entry::Files(vec!["a.ts".into()]))
        .entry("b", Entry::Files(vec!["b.ts".into()]))
        .base("main");
    let report = analyze(&entries.clone().inputs("a", vec!["templates/**".into()])).unwrap();
    assert_eq!(report.entries[0].hits, ["templates/a.hbs"]);
    assert!(!report.entries[1].is_hit());
    let report = analyze(&entries.globals(vec!["global.yml".into()])).unwrap();
    assert_eq!(report.entries[1].chain, ["global.yml"]);
}

#[test]
fn resolves_value_and_declaration_exports_in_the_callers_mode() {
    let repo = Repo::new(&[
        (
            "package.json",
            r#"{"name":"dual","exports":{"types":"./types.d.ts","import":"./esm.mjs","require":"./cjs.cjs"}}"#,
        ),
        ("types.d.ts", "export declare const n: number"),
        ("esm.mjs", "export const n = 1"),
        ("cjs.cjs", "exports.n = 1"),
        ("e.mjs", "import /* lazy */ ('dual')"),
        ("c.cjs", "require('dual')"),
    ]);
    let entries = Options::new(repo.path())
        .entry("esm", Entry::Files(vec!["e.mjs".into()]))
        .entry("cjs", Entry::Files(vec!["c.cjs".into()]))
        .base("main");
    let runtime = analyze(&entries.clone().types(false).changed(vec!["cjs.cjs".into()])).unwrap();
    assert!(!runtime.entries[0].is_hit());
    assert_eq!(runtime.entries[1].hits, ["cjs.cjs"]);
    let types = analyze(&entries.changed(vec!["types.d.ts".into(), "esm.mjs".into()])).unwrap();
    assert_eq!(types.entries[0].hits, ["esm.mjs", "types.d.ts"]);
    assert_eq!(types.entries[1].hits, ["types.d.ts"]);
}

#[test]
fn file_entries_track_their_config_and_last_parent_precedence() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{"extends":["./first.json","./last.json"]}"#),
        ("first.json", r#"{"files":["a.ts"]}"#),
        ("last.json", r#"{"files":["b.ts"]}"#),
        ("a.ts", ""),
        ("b.ts", "export const value = 1"),
    ]);
    repo.write(&[("b.ts", "export const value = 2")]);
    assert_eq!(repo.analyze(config("tsconfig.json")).hits, ["b.ts"]);
    repo.write(&[("last.json", r#"{"files":["b.ts"],"compilerOptions":{"strict":true}}"#)]);
    assert!(repo.analyze(Entry::Files(vec!["a.ts".into()])).hits.contains(&"last.json".to_owned()));
}

#[test]
fn committed_graph_ignores_a_dirty_importer() {
    let repo = Repo::new(&[("entry.mjs", "import('./plugin.mjs').catch(() => {})")]);
    repo.branch("new-plugin");
    repo.write(&[("plugin.mjs", "export default 2")]);
    repo.commit("install plugin");
    repo.write(&[("entry.mjs", "export {}")]);
    let options =
        Options::new(repo.path()).entry("app", Entry::Files(vec!["entry.mjs".into()])).base("main").uncommitted(false);
    let report = analyze(&options).unwrap();
    assert_eq!(report.changed, ["plugin.mjs"]);
    assert_eq!(report.entries[0].chain, ["entry.mjs", "plugin.mjs"]);
}

#[test]
fn negative_globs_apply_only_to_their_own_call() {
    let repo = Repo::new(&[
        ("entry.ts", "import.meta.glob(['./pages/*.ts','!./pages/draft.ts'])"),
        ("pages/draft.ts", ""),
        ("pages/live.ts", ""),
    ]);
    repo.write(&[("pages/draft.ts", "export default 1")]);
    let entry = Entry::Files(vec!["entry.ts".into()]);
    assert!(!repo.analyze(entry.clone()).is_hit());
    repo.write(&[("entry.ts", "import.meta.glob(['./pages/*.ts','!./pages/draft.ts']); import './pages/draft.ts'")]);
    assert!(repo.analyze(entry).hits.contains(&"pages/draft.ts".to_owned()));
}

#[cfg(unix)]
#[test]
fn retargeting_a_link_keeps_both_implementations() {
    let repo = Repo::new(&[("main.mjs", "import './alias.mjs'"), ("a.mjs", ""), ("b.mjs", "")]);
    std::os::unix::fs::symlink("a.mjs", repo.path().join("alias.mjs")).unwrap();
    repo.commit("first target");
    repo.remove("alias.mjs");
    std::os::unix::fs::symlink("b.mjs", repo.path().join("alias.mjs")).unwrap();
    let report = repo.analyze(Entry::Files(vec!["main.mjs".into()]));
    assert_eq!(report.hits, ["alias.mjs"]);
    assert!(report.files.contains(&"a.mjs".to_owned()) && report.files.contains(&"b.mjs".to_owned()));
}

#[test]
fn npm_lockfile_follows_transitive_consumers_and_falls_back_without_a_comparable_snapshot() {
    let old = r#"{"lockfileVersion":3,"packages":{"":{"dependencies":{"a":"1","b":"1"}},
        "node_modules/a":{"version":"1","dependencies":{"@s/leaf":"*"}},"node_modules/b":{"version":"1"},
        "node_modules/@s/leaf":{"version":"1"},"node_modules/a/node_modules/@s/leaf":{"version":"2"}}}"#;
    let repo = Repo::new(&[
        ("package.json", r#"{"dependencies":{"a":"1","b":"1"}}"#),
        ("package-lock.json", old),
        ("a.mjs", "import 'a'"),
        ("b.mjs", "import 'b'"),
    ]);
    let options = Options::new(repo.path())
        .entry("a", Entry::Files(vec!["a.mjs".into()]))
        .entry("b", Entry::Files(vec!["b.mjs".into()]))
        .base("main");
    repo.write(&[("package-lock.json", &old.replace("\"version\":\"2\"", "\"version\":\"3\""))]);
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].chain, ["a.mjs", "package.json#a", "package-lock.json"]);
    assert!(!report.entries[1].is_hit());
    repo.write(&[("package-lock.json", "{}")]);
    assert!(analyze(&options).unwrap().entries.iter().all(EntryReport::is_hit));
    assert!(analyze(&options.changed(vec!["yarn.lock".into()])).unwrap().entries.iter().all(EntryReport::is_hit));
}

#[test]
fn added_or_removed_standalone_npm_lock_selects_entries_reaching_its_package() {
    let lock = "tools/package-lock.json";
    let contents =
        r#"{"lockfileVersion":3,"packages":{"":{"dependencies":{"a":"1"}},"node_modules/a":{"version":"1"}}}"#;
    let repo = Repo::new(&[
        ("tools/package.json", r#"{"dependencies":{"a":"1"}}"#),
        ("tools/run.js", "import 'a'"),
        ("caller.js", "import './tools/run.js'"),
        ("unrelated.js", "export const version = 1"),
    ]);
    let options = Options::new(repo.path())
        .entry("caller", Entry::Files(vec!["caller.js".into()]))
        .entry("unrelated", Entry::Files(vec!["unrelated.js".into()]))
        .base("main");
    let check = || {
        let report = analyze(&options).unwrap();
        assert_eq!(report.entries[0].hits, [lock]);
        assert!(!report.entries[1].is_hit(), "changed {:?}: {:?}", report.changed, report.entries[1]);
    };
    repo.write(&[(lock, contents)]);
    check();
    repo.commit("add nested lock");
    repo.remove(lock);
    check();
    // Workspace installs can resolve outside this directory. Retain the broad fallback.
    let workspace_lock = contents.replace(r#""dependencies":"#, r#""workspaces":["../shared"],"dependencies":"#);
    repo.write(&[(lock, &workspace_lock)]);
    repo.commit("workspace lock");
    repo.remove(lock);
    assert!(analyze(&options).unwrap().entries.iter().all(EntryReport::is_hit));
    repo.write(&[(lock, "invalid")]);
    assert!(analyze(&options).unwrap().entries.iter().all(EntryReport::is_hit));
}

#[test]
fn expand_lists_unignored_files_relative_to_cwd() {
    let repo = Repo::new(&[
        (".gitignore", "dist/\n"),
        ("pkg/src/a.test.ts", ""),
        ("pkg/src/b.test.ts", ""),
        ("pkg/dist/a.test.ts", ""),
        ("other/c.test.ts", ""),
    ]);
    repo.write(&[("pkg/src/new.test.ts", "")]);
    let globs = |patterns: &[&str]| patterns.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
    let cwd = repo.path().join("pkg");
    assert_eq!(
        expand(&cwd, &globs(&["**/*.test.ts"]), &[]).unwrap(),
        ["src/a.test.ts", "src/b.test.ts", "src/new.test.ts"]
    );
    assert_eq!(
        expand(&cwd, &globs(&["src/*.ts"]), &globs(&["src/b.*"])).unwrap(),
        ["src/a.test.ts", "src/new.test.ts"]
    );
    assert!(expand(&cwd, &globs(&["["]), &[]).is_err());
}

#[test]
fn entry_globs_expand_but_existing_paths_stay_literal() {
    let repo = Repo::new(&[("src/a.ts", ""), ("src/[id].ts", ""), ("src/i.ts", "")]);
    let paths = |list: &[&str]| list.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
    let cwd = repo.path();
    assert_eq!(expand_entry_paths(cwd, paths(&["src/*.ts"])).unwrap(), ["src/[id].ts", "src/a.ts", "src/i.ts"]);
    assert_eq!(expand_entry_paths(cwd, paths(&["src/[id].ts", "src/a.ts"])).unwrap(), ["src/[id].ts", "src/a.ts"]);
    assert_eq!(
        expand_entry_paths(cwd, paths(&["gone/*.ts"])).unwrap(),
        ["gone/*.ts"],
        "no match stays a missing entry"
    );
    let options = Options::new(cwd).changed(vec!["src/a.ts".into()]).entry(
        "all",
        Entry::from_paths(
            expand_entry_paths(cwd, paths(&["src/*.ts"])).unwrap().into_iter().map(PathBuf::from).collect(),
        ),
    );
    assert!(analyze(&options).unwrap().entries[0].is_hit());
}

const PNPM_V9: &str = include_str!("fixtures/pnpm-lock.v9.yaml");
const PNPM_V6: &str = include_str!("fixtures/pnpm-lock.v6.yaml");
const YARN_BERRY: &str = include_str!("fixtures/yarn.berry.lock");

/// The workspace the lockfile fixtures were installed from: the root and `packages/{a,b,c}`,
/// one entry per file importing a dependency.
fn workspace(lockfile: &str, contents: &str) -> (Repo, Options) {
    let repo = Repo::new(&[
        ("package.json", r#"{"private":true,"workspaces":["packages/*"],"devDependencies":{"is-number":"7.0.0"}}"#),
        ("packages/a/package.json", r#"{"name":"@ws/a","dependencies":{"debug":"4.3.4","@ws/b":"workspace:*"}}"#),
        ("packages/b/package.json", r#"{"name":"@ws/b","dependencies":{"is-odd":"3.0.1"}}"#),
        (
            "packages/c/package.json",
            r#"{"name":"@ws/c","dependencies":{"use-sync-external-store":"1.2.0","react":"18.2.0"}}"#,
        ),
        (lockfile, contents),
        ("root.mjs", "import 'is-number'"),
        ("packages/a/a.mjs", "import 'debug'"),
        ("packages/a/link.mjs", "import '@ws/b'"),
        ("packages/b/b.mjs", "import 'is-odd'"),
        ("packages/c/c.mjs", "import 'use-sync-external-store'"),
    ]);
    let mut options = Options::new(repo.path()).base("main");
    for (name, file) in [
        ("root", "root.mjs"),
        ("a", "packages/a/a.mjs"),
        ("link", "packages/a/link.mjs"),
        ("b", "packages/b/b.mjs"),
        ("c", "packages/c/c.mjs"),
    ] {
        options = options.entry(name, Entry::Files(vec![file.into()]));
    }
    (repo, options)
}

/// The entries selected after `lockfile` becomes `contents`.
fn selected(repo: &Repo, options: &Options, lockfile: &str, contents: &str) -> Vec<String> {
    repo.write(&[(lockfile, contents)]);
    analyze(options).unwrap().entries.into_iter().filter(EntryReport::is_hit).map(|e| e.name).collect()
}

const EVERY_ENTRY: [&str; 5] = ["root", "a", "link", "b", "c"];

#[test]
fn pnpm_v9_lockfile_selects_the_importers_reaching_a_changed_snapshot() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V9);
    let deep = PNPM_V9.replace("ms@2.1.2", "ms@2.1.3").replace("ms: 2.1.2", "ms: 2.1.3");
    assert_eq!(selected(&repo, &options, lock, &deep), ["a"]);
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[1].chain, ["packages/a/a.mjs", "packages/a/package.json#debug", lock]);
    assert_eq!(report.changed, [lock]);
    // is-odd's dependency changes b, and a through its `link:` to b.
    assert_eq!(selected(&repo, &options, lock, &PNPM_V9.replace("sha512-Wu1VHeILBK8K", "sha512-x")), ["link", "b"]);
    // react's dependency reaches use-sync-external-store through its peer-suffixed snapshot.
    assert_eq!(selected(&repo, &options, lock, &PNPM_V9.replace("sha512-lyuxPGr/Wfhr", "sha512-x")), ["c"]);
    assert_eq!(selected(&repo, &options, lock, &PNPM_V9.replace("sha512-41Cifkg6e8Ty", "sha512-x")), ["root"]);
}

#[test]
fn pnpm_v6_lockfile_selects_transitive_consumers() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V6);
    let deep = PNPM_V6.replace("/ms@2.1.2", "/ms@2.1.3").replace("ms: 2.1.2", "ms: 2.1.3");
    assert_eq!(selected(&repo, &options, lock, &deep), ["a"]);
    assert_eq!(selected(&repo, &options, lock, &PNPM_V6.replace("sha512-lyuxPGr/Wfhr", "sha512-x")), ["c"]);
    // A package now reached only by dev dependencies is the same package.
    assert!(
        selected(&repo, &options, lock, &PNPM_V6.replace("    dev: false\n\n  /ms", "    dev: true\n\n  /ms"))
            .is_empty()
    );
}

#[test]
fn pnpm_dev_and_optional_changes_propagate_through_untraced_links() {
    let lock = "pnpm-lock.yaml";
    for fixture in [PNPM_V6, PNPM_V9] {
        for section in ["devDependencies", "optionalDependencies"] {
            let contents = fixture.replace("packages/b:\n    dependencies:", &format!("packages/b:\n    {section}:"));
            let (repo, options) = workspace(lock, &contents);
            let manifest = format!(r#"{{"name":"@ws/b","{section}":{{"is-odd":"3.0.1"}}}}"#);
            repo.write(&[("packages/b/package.json", &manifest)]);
            repo.commit("match the lockfile section");
            // Nothing maps @ws/b to source, so its consumers keep every kind of dependency.
            let transitive = contents.replace("sha512-Wu1VHeILBK8K", "sha512-x");
            assert_eq!(selected(&repo, &options, lock, &transitive), ["link", "b"]);
            let direct = contents.replace("3.0.1", "3.0.2");
            assert_eq!(selected(&repo, &options, lock, &direct), ["link", "b"]);
        }
    }
}

#[test]
fn pnpm_dev_peer_changes_reach_untraced_link_consumers() {
    let lock = "pnpm-lock.yaml";
    let contents = PNPM_V9.replace("packages/b:\n    dependencies:", "packages/b:\n    devDependencies:");
    let (repo, options) = workspace(lock, &contents);
    // A library declares its peer as a dev dependency. Its built code loads that copy
    // through the link's real path, so a consumer that can't be traced to source uses it.
    repo.write(&[(
        "packages/b/package.json",
        r#"{"name":"@ws/b","main":"./dist/index.js","peerDependencies":{"is-odd":"^3"},"devDependencies":{"is-odd":"3.0.1"}}"#,
    )]);
    repo.commit("b peers on is-odd and ships only build output");
    let transitive = contents.replace("sha512-Wu1VHeILBK8K", "sha512-x");
    assert_eq!(selected(&repo, &options, lock, &transitive), ["link", "b"]);

    // Once the import reaches source that doesn't load the dependency, the link is skipped.
    repo.write(&[(lock, &contents)]);
    repo.write(&[
        (
            "packages/b/package.json",
            r#"{"name":"@ws/b","exports":{".":"./src/index.ts"},"devDependencies":{"is-odd":"3.0.1"}}"#,
        ),
        ("packages/b/src/index.ts", "export const b = 1"),
    ]);
    repo.commit("b maps to source");
    assert_eq!(selected(&repo, &options, lock, &transitive), ["b"]);
}

#[test]
fn pnpm_changes_cross_dev_links_for_untraced_consumers() {
    let lock = "pnpm-lock.yaml";
    // a reaches b only through a dev link; d consumes a's build output at runtime.
    let contents = PNPM_V9
        .replace("  packages/a:\n    dependencies:\n      '@ws/b':", "  packages/a:\n    devDependencies:\n      '@ws/b':")
        .replace(
            "      debug:\n        specifier: 4.3.4\n        version: 4.3.4\n",
            "    dependencies:\n      debug:\n        specifier: 4.3.4\n        version: 4.3.4\n\n  packages/d:\n    dependencies:\n      '@ws/a':\n        specifier: workspace:*\n        version: link:../a\n",
        );
    let (repo, options) = workspace(lock, &contents);
    repo.write(&[
        (
            "packages/a/package.json",
            r#"{"name":"@ws/a","main":"./dist/index.js","dependencies":{"debug":"4.3.4"},"peerDependencies":{"@ws/b":"*"},"devDependencies":{"@ws/b":"workspace:*"}}"#,
        ),
        ("packages/d/package.json", r#"{"name":"@ws/d","dependencies":{"@ws/a":"workspace:*"}}"#),
        ("packages/d/d.mjs", "import '@ws/a'"),
    ]);
    repo.commit("d consumes a, which peers on b");
    let options = options.entry("d", Entry::Files(vec!["packages/d/d.mjs".into()]));
    let transitive = contents.replace("sha512-Wu1VHeILBK8K", "sha512-x");
    assert_eq!(selected(&repo, &options, lock, &transitive), ["link", "b", "d"]);
}

#[test]
fn pnpm_checks_the_imported_subpath_before_skipping_a_link() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V9);
    repo.write(&[
        (
            "packages/b/package.json",
            r#"{"name":"@ws/b","exports":{"./*":"./dist/*.js"},"dependencies":{"is-odd":"3.0.1"}}"#,
        ),
        ("packages/b/src/button.ts", "export const button = 1"),
        ("packages/b/src/chat.ts", "import 'is-odd'"),
        ("packages/a/button.ts", "import '@ws/b/button'"),
        ("packages/a/chat.ts", "import '@ws/b/chat'"),
        ("packages/a/link.mjs", "import '@ws/b/legacy'"),
        ("packages/a/both.ts", "import '@ws/b/button'; import './link.mjs'"),
    ]);
    repo.commit("workspace with a partially built wildcard export");
    let options = options
        .entry("button", Entry::Files(vec!["packages/a/button.ts".into()]))
        .entry("chat", Entry::Files(vec!["packages/a/chat.ts".into()]))
        .entry("both", Entry::Files(vec!["packages/a/both.ts".into()]));
    let deep = PNPM_V9.replace("sha512-Wu1VHeILBK8K", "sha512-x");
    assert_eq!(selected(&repo, &options, lock, &deep), ["link", "b", "chat", "both"]);
    let report = analyze(&options).unwrap();
    let chain = |name| &report.entries.iter().find(|e| e.name == name).unwrap().chain;
    assert_eq!(
        chain("chat"),
        &["packages/a/chat.ts", "packages/b/src/chat.ts", "packages/b/package.json#is-odd", lock]
    );
    // The fallback belongs to the legacy import, even with a shorter path via button.
    assert_eq!(chain("both"), &["packages/a/both.ts", "packages/a/link.mjs", "packages/a/package.json#@ws/b", lock]);

    // A change to the link itself still affects every subpath.
    let moved = PNPM_V9.replace("link:../b", "link:../c");
    assert_eq!(selected(&repo, &options, lock, &moved), ["link", "button", "chat", "both"]);
}

#[test]
fn pnpm_keeps_the_link_when_one_condition_is_unmapped_on_either_revision() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V9);
    repo.write(&[
        (
            "packages/b/package.json",
            r#"{
                "name":"@ws/b",
                "exports":{"browser":"./dist/browser.js","default":"./src/index.ts"},
                "dependencies":{"is-odd":"3.0.1"}
            }"#,
        ),
        ("packages/b/src/index.ts", "export const b = 1"),
    ]);
    repo.commit("only the default export maps to source");
    // Limit the changed inputs to the lockfile so the new source can't cause a graph hit.
    let options = options.changed(vec![lock.into()]);
    let deep = PNPM_V9.replace("sha512-Wu1VHeILBK8K", "sha512-x");
    let browser = "packages/b/src/browser.ts";
    repo.write(&[(browser, "export const browser = 1")]);
    assert_eq!(selected(&repo, &options, lock, &deep), ["link", "b"]);
    assert_eq!(analyze(&options).unwrap().entries[2].revision.as_deref(), Some("base"));
    repo.write(&[(lock, PNPM_V9)]);
    repo.commit("both conditions map to source");
    assert_eq!(selected(&repo, &options, lock, &deep), ["b"]);
    repo.remove(browser);
    assert_eq!(selected(&repo, &options, lock, &deep), ["link", "b"]);
    assert_eq!(analyze(&options).unwrap().entries[2].revision.as_deref(), Some("head"));
}

#[test]
fn pnpm_declarations_alone_do_not_prove_runtime_source_is_followed() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V9);
    repo.write(&[
        ("packages/b/package.json", r#"{"name":"@ws/b","types":"./index.d.ts","dependencies":{"is-odd":"3.0.1"}}"#),
        ("packages/b/index.d.ts", "export declare const b: number"),
    ]);
    repo.commit("only declarations are checked in");
    let deep = PNPM_V9.replace("sha512-Wu1VHeILBK8K", "sha512-x");
    assert_eq!(selected(&repo, &options, lock, &deep), ["link", "b"]);
}

#[test]
fn yarn_keeps_workspace_propagation_even_when_source_is_available() {
    let lock = "yarn.lock";
    let (repo, options) = workspace(lock, YARN_BERRY);
    repo.write(&[("packages/b/src/index.ts", "export const b = 1")]);
    repo.commit("workspace with source");
    assert_eq!(selected(&repo, &options, lock, &YARN_BERRY.replace("10c0/5da4c6840152", "10c0/x")), ["link", "b"]);
}

#[test]
fn pnpm_lockfiles_it_cannot_compare_select_every_entry() {
    let lock = "pnpm-lock.yaml";
    let (repo, options) = workspace(lock, PNPM_V9);
    for broken in [
        PNPM_V9.replace("lockfileVersion: '9.0'", "lockfileVersion: '5.4'"),
        PNPM_V9.replace("importers:", "overrides:\n  ms: 2.1.3\n\nimporters:"),
        PNPM_V9.replace("autoInstallPeers: true", "autoInstallPeers: false"),
        PNPM_V9.replace("  ms@2.1.2: {}\n", ""),
        PNPM_V9.replace("importers:", "importerz:"),
        "lockfileVersion: '9.0'\nimporters: [".to_owned(),
    ] {
        assert_eq!(selected(&repo, &options, lock, &broken), EVERY_ENTRY);
    }
    // Moving from v6 to v9 rewrites every key.
    assert_eq!(selected(&repo, &options, lock, PNPM_V6), EVERY_ENTRY);
}

#[test]
fn a_pnpm_lockfile_in_a_subdirectory_maps_importers_relative_to_it() {
    let lock = "app/pnpm-lock.yaml";
    let single = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      react:\n        \
                  specifier: 18.2.0\n        version: 18.2.0\n\npackages:\n\n  react@18.2.0:\n    \
                  resolution: {integrity: sha512-a}\n\nsnapshots:\n\n  react@18.2.0: {}\n";
    let manifest = r#"{"dependencies":{"react":"18.2.0"}}"#;
    let repo = Repo::new(&[
        ("package.json", manifest),
        ("app/package.json", manifest),
        (lock, single),
        ("app/index.mjs", "import 'react'"),
        ("index.mjs", "import 'react'"),
    ]);
    repo.write(&[(lock, &single.replace("sha512-a", "sha512-b"))]);
    let options = Options::new(repo.path())
        .entry("app", Entry::Files(vec!["app/index.mjs".into()]))
        .entry("root", Entry::Files(vec!["index.mjs".into()]))
        .base("main");
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].chain, ["app/index.mjs", "app/package.json#react", lock]);
    assert!(!report.entries[1].is_hit());
}

#[test]
fn yarn_berry_lockfile_selects_transitive_and_peer_consumers() {
    let lock = "yarn.lock";
    let (repo, options) = workspace(lock, YARN_BERRY);
    assert_eq!(selected(&repo, &options, lock, &YARN_BERRY.replace("10c0/a437714e2f90", "10c0/x")), ["a"]);
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[1].chain, ["packages/a/a.mjs", "packages/a/package.json#debug", lock]);
    assert_eq!(selected(&repo, &options, lock, &YARN_BERRY.replace("10c0/5da4c6840152", "10c0/x")), ["link", "b"]);
    // use-sync-external-store's peer on react is resolved at install time: any locked react counts.
    assert_eq!(selected(&repo, &options, lock, &YARN_BERRY.replace("10c0/655d11022098", "10c0/x")), ["c"]);
    assert_eq!(selected(&repo, &options, lock, &YARN_BERRY.replace("10c0/b4686d0d3053", "10c0/x")), ["root"]);
}

#[test]
fn yarn_lockfiles_it_cannot_compare_select_every_entry() {
    let lock = "yarn.lock";
    let (repo, options) = workspace(lock, YARN_BERRY);
    let classic = "# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.\n# yarn lockfile v1\n\n\nms@2.1.2:\n  version \"2.1.2\"\n";
    for broken in [
        YARN_BERRY.replace("cacheKey: 10c0", "cacheKey: 10c1"),
        YARN_BERRY.replace("version: 8\n", "version: 99\n"),
        YARN_BERRY.replace("    ms: \"npm:2.1.2\"\n", "    ms: \"npm:9.9.9\"\n"),
        classic.to_owned(),
    ] {
        assert_eq!(selected(&repo, &options, lock, &broken), EVERY_ENTRY);
    }
}

#[test]
fn named_barrel_consumers_follow_aliases_and_keep_opaque_edges() {
    let repo = Repo::new(&[
        ("ui/search.ts", "export class Search { title() { return 'old' } }"),
        ("ui/editor.ts", "export class Editor {}"),
        ("ui/index.ts", "export * from './search'; export * from './editor'"),
        ("alias.ts", "export { Search as Find, Editor } from './ui'"),
        ("search.spec.ts", "import { Find } from './alias'; new Find()"),
        ("editor.spec.ts", "import { Editor } from './alias'; new Editor()"),
        ("namespace.spec.ts", "import * as all from './ui'; use(all)"),
        ("side-effect.spec.ts", "import './ui'"),
        ("alternate.spec.ts", "import { Editor } from './alias'; import './bridge'"),
        ("bridge.ts", "import { Search } from './ui'; use(Search)"),
    ]);
    let options = ["search", "editor", "namespace", "side-effect", "alternate"]
        .into_iter()
        .fold(Options::new(repo.path()).types(false).base("main"), |o, name| {
            o.entry(name, Entry::Files(vec![format!("{name}.spec.ts").into()]))
        });
    repo.write(&[("ui/search.ts", "export class Search { title() { return 'new' } }")]);
    let run = || analyze(&options).unwrap().entries;
    let entries = run();
    assert_eq!(
        entries.iter().filter(|e| e.selected).map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["search", "namespace", "side-effect", "alternate"]
    );
    assert!(entries[1].files.contains(&"ui/search.ts".to_owned()));
    assert_eq!(entries[0].chain, ["search.spec.ts", "alias.ts", "ui/index.ts", "ui/search.ts"]);
    for effect in [
        "register(); export class Search {}",
        "export class Search { static value = register() }",
        "import './setup'; export class Search {}",
    ] {
        repo.write(&[("ui/search.ts", effect)]);
        assert!(run().iter().all(|e| e.selected));
    }
    // Removing module-load effects must also select all consumers.
    repo.commit("effectful");
    repo.write(&[("ui/search.ts", "export class Search {}")]);
    assert!(run().iter().all(|e| e.selected));
}

#[test]
fn runtime_bindings_union_revisions_and_widen_when_typescript_could_start_loading_a_value_import() {
    let repo = Repo::new(&[
        ("page.ts", "import { activate } from './plugin'; export function page() { return 'old'; }"),
        ("plugin.ts", "console.log('loaded'); export function activate() {}"),
        ("other.ts", "export const other = 1"),
        ("index.ts", "export * from './page'; export * from './other'"),
        ("prior.spec.ts", "import { page } from './index'; page()"),
        ("unrelated.spec.ts", "import { other } from './index'; use(other)"),
    ]);
    let options = Options::new(repo.path())
        .types(false)
        .base("main")
        .changed(vec!["page.ts".into()])
        .entry("prior", Entry::Files(vec!["prior.spec.ts".into()]))
        .entry("unrelated", Entry::Files(vec!["unrelated.spec.ts".into()]));
    repo.write(&[
        ("prior.spec.ts", "import { other } from './index'"),
        ("page.ts", "import { activate } from './plugin'; export function page() { return 'new'; }"),
    ]);
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].revision.as_deref(), Some("base"));
    assert!(!report.entries[1].selected);
    repo.write(&[("page.ts", "import { activate } from './plugin'; export function page() { activate(); }")]);
    assert!(analyze(&options).unwrap().entries.iter().all(|e| e.selected));
}

fn linked(repo: &Repo, links: &[Link]) -> EntryReport {
    let options = Options::new(repo.path()).entry("app", Entry::Files(vec!["src/app.ts".into()])).base("main");
    let options = links.iter().cloned().fold(options, Options::link);
    analyze(&options).unwrap().entries.remove(0)
}

#[test]
fn generated_code_depends_on_the_schema_a_link_names() {
    let repo = Repo::new(&[
        ("src/app.ts", "import './generated/proto/OrderItem';"),
        ("src/generated/proto/OrderItem.ts", "export const a = 1;"),
        ("proto/order_item.proto", "message A {}"),
        ("proto/other.proto", "message B {}"),
    ]);
    let links = [Link::new(LinkFrom::Files("src/generated/proto/<name>.ts".into()), ["proto/<name|snake>.proto"])];
    repo.branch("change");
    repo.write(&[("proto/other.proto", "message B { string b = 1; }")]);
    assert!(!linked(&repo, &links).is_hit());

    repo.write(&[("proto/order_item.proto", "message A { string a = 1; }")]);
    let report = linked(&repo, &links);
    assert_eq!(report.chain, ["src/app.ts", "src/generated/proto/OrderItem.ts", "proto/order_item.proto"]);
    assert_eq!(report.reason.as_deref(), Some("link"));
    assert!(!linked(&repo, &[]).is_hit());
}

#[test]
fn a_linked_import_needs_no_file_behind_it() {
    let repo = Repo::new(&[
        ("src/app.ts", "import { Created } from '#gen/events';"),
        ("schemas/events/created.json", "{}"),
        ("schemas/commands/create.avdl", "record Create {}"),
    ]);
    let links = [Link::new(LinkFrom::Import("#gen/<kind>".into()), ["schemas/<kind>/**"])];
    assert_eq!(linked(&repo, &[]).diagnostics.len(), 2, "unresolved on both revisions");
    repo.branch("change");
    repo.write(&[("schemas/commands/create.avdl", "record Create { string id; }")]);
    let report = linked(&repo, &links);
    assert!(!report.is_hit());
    assert!(report.diagnostics.is_empty());

    repo.write(&[("schemas/events/created.avdl", "record Created { string id; }")]);
    assert_eq!(linked(&repo, &links).hits, ["schemas/events/created.avdl"]);
}

#[test]
fn content_links_follow_names_through_files_that_are_not_code() {
    let repo = Repo::new(&[
        ("src/app.ts", "export const path = template('users/welcome');"),
        ("emails/users/welcome/index.ejs", "<%- include('../../layout/header') %>"),
        ("emails/layout/header.ejs", "<h1>Acme</h1>"),
        ("emails/layout/footer.ejs", "<p>bye</p>"),
    ]);
    let links = [
        Link::new(
            LinkFrom::Content { files: "src/**/*.ts".into(), pattern: r"template\('([^']+)'\)".into() },
            ["emails/$1/index.ejs"],
        ),
        Link::new(
            LinkFrom::Content { files: "emails/**/*.ejs".into(), pattern: r"include\('(?<partial>[^']+)'\)".into() },
            ["./<partial>.ejs"],
        ),
    ];
    repo.branch("change");
    repo.write(&[("emails/layout/footer.ejs", "<p>goodbye</p>")]);
    assert!(!linked(&repo, &links).is_hit());

    repo.write(&[("emails/layout/header.ejs", "<h1>Acme Inc.</h1>")]);
    let report = linked(&repo, &links);
    assert_eq!(report.chain, ["src/app.ts", "emails/users/welcome/index.ejs", "emails/layout/header.ejs"]);

    repo.commit("header");
    repo.remove("emails/users/welcome/index.ejs");
    assert_eq!(linked(&repo, &links).revision.as_deref(), Some("base"));
}

#[test]
fn a_link_reaches_the_changes_of_another_repository() {
    let api = Repo::new(&[("proto/user.proto", "message User {}"), ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n")]);
    let repo = Repo::new(&[("src/app.ts", "import { User } from '@acme/api-client';")]);
    let options = Options::new(repo.path())
        .entry("app", Entry::Files(vec!["src/app.ts".into()]))
        .base("main")
        .link(Link::new(LinkFrom::Import("@acme/api-client{,/**}".into()), ["api:proto/**"]))
        .repo(Checkout::new("api", api.path()));
    let run = |options: &Options| analyze(options).unwrap();

    api.branch("change");
    api.write(&[("pnpm-lock.yaml", "lockfileVersion: '9.1'\n"), ("README.md", "api")]);
    let report = run(&options);
    assert!(!report.entries[0].is_hit());
    assert_eq!(report.changed.len(), 2);

    api.write(&[("proto/user.proto", "message User { string id = 1; }")]);
    let report = run(&options);
    let entry = &report.entries[0];
    assert_eq!(entry.reason.as_deref(), Some("link"));
    assert_eq!(entry.chain.len(), 2);
    assert!(entry.hits[0].starts_with("../") && entry.hits[0].ends_with("/proto/user.proto"), "{:?}", entry.hits);

    let mut explicit = options.clone();
    explicit.repos[0].changed = Some(vec!["README.md".into()]);
    assert!(!run(&explicit).entries[0].is_hit());
    explicit.repos[0].changed = Some(vec!["proto/user.proto".into()]);
    assert!(run(&explicit).entries[0].is_hit());

    let mut unknown = options;
    unknown.repos[0].base = Some("no-such-branch".into());
    assert!(analyze(&unknown).is_err());
}

#[test]
fn a_nested_checkout_uses_its_own_changes_and_stays_a_leaf() {
    let repo = Repo::new(&[("src/app.ts", "import '#client';"), (".gitignore", "vendor/\n")]);
    fs::create_dir(repo.path().join("vendor")).unwrap();
    let vendored = Repo::init(
        tempfile::tempdir_in(repo.path().join("vendor")).unwrap(),
        &[("schema.ts", "import './detail';"), ("detail.ts", "export {};")],
    );
    let mut options = Options::new(repo.path())
        .entry("app", Entry::Files(vec!["src/app.ts".into()]))
        .base("main")
        .repo(Checkout::new("d", vendored.path()))
        .link(Link::new(LinkFrom::Import("#client".into()), ["d:schema.*"]));
    options.strict = true;
    vendored.branch("feature");
    vendored.write(&[("schema.ts", "import './detail';\nexport {};")]);
    vendored.commit("edit the schema");
    let committed = options.clone().uncommitted(false);
    for opts in [&committed, &options] {
        let report = analyze(opts).unwrap();
        assert_eq!(report.entries[0].hits, report.changed);
        assert_eq!(report.entries[0].reason.as_deref(), Some("link"));
        assert!(!report.entries[0].files.iter().any(|file| file.ends_with("/detail.ts")));
    }
    vendored.remove("schema.ts");
    let report = analyze(&options).unwrap();
    assert_eq!(report.changed.len(), 1);
    assert_eq!(report.entries[0].hits, report.changed);

    let nested = vendored.path().strip_prefix(repo.path()).unwrap();
    let mut explicit = options.clone().changed(vec![nested.join("schema.ts")]);
    explicit.repos[0].changed = Some(Vec::new());
    let report = analyze(&explicit).unwrap();
    assert_eq!(report.entries[0].reason.as_deref(), Some("link"));

    let mut by_path = options.changed(vec![nested.join("pnpm-lock.yaml")]);
    by_path.repos[0].changed = Some(Vec::new());
    let report = analyze(&by_path).unwrap();
    assert_eq!(report.changed.len(), 1);
    assert!(!report.entries[0].is_hit());
}

#[test]
fn literal_importer_directories_and_explicit_directory_targets() {
    let repo =
        Repo::new(&[("routes/[id]/app.ts", ""), ("routes/[id]/fixtures/a.txt", ""), ("routes/i/fixtures/b.txt", "")]);
    let files = ["routes/[id]/fixtures/a.txt", "routes/i/fixtures/b.txt"];
    for target in ["./fixtures/*.txt", "./"] {
        let options = Options::new(repo.path())
            .entry("app", Entry::Files(vec!["routes/[id]/app.ts".into()]))
            .changed(files.iter().map(PathBuf::from).collect())
            .link(Link::new(LinkFrom::Files("**/app.ts".into()), [target]));
        assert_eq!(analyze(&options).unwrap().entries[0].hits, ["routes/[id]/fixtures/a.txt"]);
    }
}

#[test]
fn tsconfig_roots_follow_links_on_both_revisions() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{"extends":"./base.json","files":["app.ts"]}"#),
        ("base.json", "{}"),
        ("app.ts", ""),
        ("schema.txt", ""),
    ]);
    let options = Options::new(repo.path())
        .entry("app", config("tsconfig.json"))
        .base("main")
        .link(Link::new(LinkFrom::Files("base.json".into()), ["schema.txt"]));
    repo.remove("schema.txt");
    let entry = analyze(&options).unwrap().entries.remove(0);
    assert_eq!(entry.chain, ["base.json", "schema.txt"]);
    assert_eq!(entry.revision.as_deref(), Some("base"));
}

#[test]
fn a_content_read_error_preserves_known_links_and_marks_the_entry_uncertain() {
    let repo = Repo::new(&[("src/app.ts", ""), ("view.ejs", ""), ("known.txt", "")]);
    fs::write(repo.path().join("view.ejs"), [0xff]).unwrap();
    let mut options = Options::new(repo.path())
        .entry("app", Entry::Files(vec!["src/app.ts".into()]))
        .link(Link::new(LinkFrom::Files("src/app.ts".into()), ["view.ejs"]))
        .link(Link::new(LinkFrom::Content { files: "*.ejs".into(), pattern: "include (.*)".into() }, ["$1"]))
        .link(Link::new(LinkFrom::Files("*.ejs".into()), ["known.txt"]));
    options.strict = true;
    let report = analyze(&options.clone().changed(vec!["other.txt".into()])).unwrap();
    assert_eq!(report.entries[0].reason.as_deref(), Some("unknown"));
    assert_eq!(report.entries[0].diagnostics.len(), 1);
    assert_eq!(report.entries[0].diagnostics[0].file, "view.ejs");
    assert_eq!(analyze(&options.changed(vec!["known.txt".into()])).unwrap().entries[0].hits, ["known.txt"]);
}

#[cfg(unix)]
#[test]
fn linked_template_symlinks_reach_their_contents() {
    let repo = Repo::new(&[("src/app.ts", ""), ("base.ejs", "")]);
    fs::create_dir(repo.path().join("templates")).unwrap();
    std::os::unix::fs::symlink("../base.ejs", repo.path().join("templates/view.ejs")).unwrap();
    for target in ["templates/view.ejs", "templates/*.ejs"] {
        let options = Options::new(repo.path())
            .entry("app", Entry::Files(vec!["src/app.ts".into()]))
            .changed(vec!["base.ejs".into()])
            .link(Link::new(LinkFrom::Files("src/app.ts".into()), [target]));
        assert_eq!(analyze(&options).unwrap().entries[0].chain, ["src/app.ts", "templates/view.ejs", "base.ejs"]);
    }
}

#[test]
fn a_squash_merged_lower_layer_does_not_count_as_changed() {
    let repo = Repo::new(&[
        ("app/tsconfig.json", &tsconfig(r#""src""#)),
        ("app/src/index.ts", "export const x = 1"),
        ("other/index.ts", "export const y = 1"),
    ]);
    repo.branch("lower");
    repo.write(&[("app/src/index.ts", "export const x = 2")]);
    repo.commit("lower");
    repo.branch("upper");
    repo.write(&[("other/index.ts", "export const y = 2")]);
    repo.commit("upper");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--squash", "lower"]);
    repo.commit("lower, squashed");
    repo.git(&["switch", "-q", "upper"]);

    let options = Options::new(repo.path()).entry("app", config("app/tsconfig.json")).base("main");
    let report = analyze(&options).unwrap();
    assert_eq!(report.changed, ["other/index.ts"]);
    assert!(!report.entries[0].is_hit());
}

#[test]
fn changes_that_landed_on_the_base_after_the_fork_do_not_count() {
    let repo = Repo::new(&[
        ("app/tsconfig.json", &tsconfig(r#""src""#)),
        ("app/src/index.ts", "export const x = 1"),
        ("app/src/shared.ts", "export const s = 1"),
    ]);
    repo.branch("feature");
    repo.write(&[("app/src/shared.ts", "export const s = 2")]);
    repo.commit("feature");
    repo.git(&["switch", "-q", "main"]);
    repo.write(&[("app/src/index.ts", "export const x = 2"), ("app/src/shared.ts", "export const s = 3")]);
    repo.commit("main moves on");
    repo.git(&["switch", "-q", "feature"]);

    let options = Options::new(repo.path()).entry("app", config("app/tsconfig.json")).base("main");
    assert_eq!(analyze(&options).unwrap().changed, ["app/src/shared.ts"]);
}

#[test]
fn the_stack_parent_is_the_nearest_layer_below_that_still_exists() {
    let repo = Repo::new(&[("a.ts", "export const a = 1")]);
    let record = r#"{ "schemaVersion": 1, "stacks": [
        { "trunk": { "branch": "main" }, "branches": [{ "branch": "other" }] },
        { "trunk": { "branch": "main" }, "branches": [{ "branch": "one" }, { "branch": "two" }, { "branch": "three" }] }
    ] }"#;
    fs::write(repo.path().join(".git/gh-stack"), record).unwrap();
    for layer in ["one", "two", "three"] {
        repo.branch(layer);
    }
    assert_eq!(stack_parent(repo.path()).as_deref(), Some("two"));

    repo.git(&["branch", "-qD", "two"]);
    assert_eq!(stack_parent(repo.path()).as_deref(), Some("one"), "a merged and deleted layer is skipped");

    repo.git(&["switch", "-q", "one"]);
    assert_eq!(stack_parent(repo.path()).as_deref(), Some("origin/main"));

    repo.git(&["switch", "-q", "main"]);
    assert_eq!(stack_parent(repo.path()), None, "the trunk is not in a stack");
}

#[test]
fn a_wildcard_free_include_names_a_file_or_a_directory() {
    let repo = Repo::new(&[
        ("my.app/tsconfig.json", r#"{ "include": ["src/lib.v2"] }"#),
        ("my.app/tsconfig.dot.json", r#"{ "include": ["."] }"#),
        ("my.app/tsconfig.file.json", r#"{ "include": ["src/one.ts"] }"#),
        ("my.app/src/lib.v2/a.ts", "export const a = 1"),
        ("my.app/src/one.ts", "export const one = 1"),
    ]);
    repo.write(&[("my.app/src/lib.v2/a.ts", "export const a = 2"), ("my.app/src/one.ts", "export const one = 2")]);
    assert_eq!(repo.analyze(config("my.app/tsconfig.json")).hits, ["my.app/src/lib.v2/a.ts"]);
    assert_eq!(repo.analyze(config("my.app/tsconfig.dot.json")).hits, ["my.app/src/lib.v2/a.ts", "my.app/src/one.ts"]);
    assert_eq!(repo.analyze(config("my.app/tsconfig.file.json")).hits, ["my.app/src/one.ts"]);
}

#[test]
fn config_dir_in_an_extended_config_is_the_extending_configs_directory() {
    let repo = Repo::new(&[
        ("base/tsconfig.json", r#"{ "include": ["${configDir}/src"], "exclude": ["${configDir}/src/skip"] }"#),
        ("app/tsconfig.json", r#"{ "extends": "../base/tsconfig.json" }"#),
        ("app/src/a.ts", "export const a = 1"),
        ("app/src/skip/b.ts", "export const b = 1"),
    ]);
    repo.write(&[("app/src/a.ts", "export const a = 2"), ("app/src/skip/b.ts", "export const b = 2")]);
    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["app/src/a.ts"]);
}

#[test]
fn a_tsconfig_extends_a_package_subpath_through_its_exports() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("config/package.json", r#"{ "name": "@ws/config", "exports": { "./base": "./configs/base.json" } }"#),
        ("config/configs/base.json", r#"{ "include": ["${configDir}/src"] }"#),
        ("app/tsconfig.json", r#"{ "extends": "@ws/config/base" }"#),
        ("app/src/a.ts", "export const a = 1"),
        ("app/other/b.ts", "export const b = 1"),
    ]);
    fs::create_dir_all(repo.path().join("app/node_modules/@ws")).unwrap();
    symlink_dir(&repo.path().join("config"), &repo.path().join("app/node_modules/@ws/config"));
    repo.write(&[("config/configs/base.json", r#"{ "include": ["${configDir}/src"], "compilerOptions": {} }"#)]);
    let report = repo.analyze(config("app/tsconfig.json"));
    assert_eq!(report.hits, ["config/configs/base.json"]);
    assert_eq!(report.files, ["app/src/a.ts", "app/tsconfig.json", "config/configs/base.json"]);
}

#[test]
fn a_lockfile_change_reaches_importers_of_an_undeclared_hoisted_package() {
    let lock = |version: &str| {
        format!(
            r#"{{"lockfileVersion":3,"packages":{{"":{{"dependencies":{{"parent":"^1.0.0"}}}},
            "node_modules/parent":{{"version":"1.0.0","dependencies":{{"hoisted":"^1.0.0"}}}},
            "node_modules/hoisted":{{"version":"{version}"}},"node_modules/other":{{"version":"1.0.0"}}}}}}"#
        )
    };
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("package.json", r#"{ "dependencies": { "parent": "^1.0.0" } }"#),
        ("package-lock.json", &lock("1.1.0")),
        ("phantom.ts", "import 'hoisted'"),
        ("other.ts", "import 'other'"),
        ("node_modules/hoisted/package.json", r#"{ "name": "hoisted", "main": "i.js" }"#),
        ("node_modules/hoisted/i.js", ""),
        ("node_modules/other/package.json", r#"{ "name": "other", "main": "i.js" }"#),
        ("node_modules/other/i.js", ""),
    ]);
    repo.write(&[("package-lock.json", &lock("1.2.0"))]);
    let options = Options::new(repo.path())
        .entry("phantom", Entry::Files(vec!["phantom.ts".into()]))
        .entry("other", Entry::Files(vec!["other.ts".into()]))
        .base("main");
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].chain, ["phantom.ts", "package.json#hoisted:hoisted", "package-lock.json"]);
    assert!(!report.entries[1].is_hit());
}

#[test]
fn the_automatic_jsx_runtime_is_an_import_of_every_jsx_file() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("package.json", r#"{ "dependencies": { "react": "19.0.0", "preact": "10.0.0" } }"#),
        ("tsconfig.json", r#"{ "compilerOptions": { "jsx": "react-jsx" } }"#),
        ("Btn.tsx", "export const Btn = () => <button />"),
        ("P.tsx", "/** @jsxImportSource preact */\nexport const P = () => <p />"),
        ("plain.ts", "export const x = 1"),
        ("node_modules/react/package.json", r#"{ "name": "react", "exports": { "./jsx-runtime": "./j.js" } }"#),
        ("node_modules/react/j.js", ""),
        ("node_modules/preact/package.json", r#"{ "name": "preact", "exports": { "./jsx-runtime": "./j.js" } }"#),
        ("node_modules/preact/j.js", ""),
    ]);
    repo.write(&[("package.json", r#"{ "dependencies": { "react": "19.1.0", "preact": "10.1.0" } }"#)]);
    let options = Options::new(repo.path())
        .entry("btn", Entry::Files(vec!["Btn.tsx".into()]))
        .entry("p", Entry::Files(vec!["P.tsx".into()]))
        .entry("plain", Entry::Files(vec!["plain.ts".into()]))
        .base("main");
    let report = analyze(&options).unwrap();
    assert_eq!(report.entries[0].hits, ["package.json#react"]);
    assert_eq!(report.entries[1].hits, ["package.json#preact"]);
    assert!(!report.entries[2].is_hit());
    assert!(report.entries.iter().all(|entry| entry.diagnostics.is_empty()));
}

#[test]
fn module_relative_requests_are_edges_or_uncertain() {
    let repo = Repo::new(&[
        (
            "main.ts",
            "import { createRequire } from 'node:module'\n\
             const req = createRequire(import.meta.url)\n\
             req('./lib/a')\n\
             import.meta.resolve('./lib/b.ts')\n\
             new Worker(new URL('lib/c.ts', import.meta.url))\n\
             new Worker(new URL(`./w/${n}.ts`, import.meta.url))",
        ),
        ("e8.cjs", "module.require('./lib/e')"),
        ("alias.cjs", "const r = require\nr('./lib/e')"),
        ("dynamic.ts", "import { createRequire } from 'node:module'\ncreateRequire(import.meta.url)(name)"),
        ("lib/a.ts", "export {}"),
        ("lib/b.ts", "export {}"),
        ("lib/c.ts", "export {}"),
        ("lib/e.ts", "export {}"),
        ("w/x.ts", "export {}"),
    ]);
    repo.write(&[
        ("lib/a.ts", "export const a = 1"),
        ("lib/b.ts", "export const b = 1"),
        ("lib/c.ts", "export const c = 1"),
        ("lib/e.ts", "export const e = 1"),
        ("w/x.ts", "export const x = 1"),
    ]);
    let report = repo.analyze(Entry::Files(vec!["main.ts".into()]));
    assert_eq!(report.hits, ["lib/a.ts", "lib/b.ts", "lib/c.ts", "w/x.ts"]);
    assert_eq!(repo.analyze(Entry::Files(vec!["e8.cjs".into()])).hits, ["lib/e.ts"]);
    assert_eq!(repo.analyze(Entry::Files(vec!["alias.cjs".into()])).hits, ["lib/e.ts"]);
    let dynamic = repo.analyze(Entry::Files(vec!["dynamic.ts".into()]));
    assert!(!dynamic.is_hit());
    assert_eq!(dynamic.diagnostics.len(), 2);
}

#[test]
fn alias_globs_expand_through_tsconfig_paths() {
    let paths = r#"{"compilerOptions":{"paths":{"@/*":["src/*"],"~shared/*":["src/a/*","src/b/*"]}}}"#;
    let repo = Repo::new(&[
        ("tsconfig.json", paths),
        ("src/main.ts", "import.meta.glob('@/pages/*.ts')"),
        ("src/both.ts", "import.meta.glob(['~shared/*.ts', '!~shared/skip.ts'])"),
        ("src/pages/one.ts", "export {}"),
        ("src/a/x.ts", "export {}"),
        ("src/b/skip.ts", "export {}"),
    ]);
    repo.write(&[
        ("src/pages/one.ts", "export const one = 1"),
        ("src/pages/two.ts", "export {}"),
        ("src/a/x.ts", "export const x = 1"),
        ("src/b/y.ts", "export {}"),
        ("src/b/skip.ts", "export const skip = 1"),
    ]);
    let main = repo.analyze(Entry::Files(vec!["src/main.ts".into()]));
    assert_eq!(main.hits, ["src/pages/one.ts", "src/pages/two.ts"]);
    assert!(main.diagnostics.is_empty(), "{:?}", main.diagnostics);
    let both = repo.analyze(Entry::Files(vec!["src/both.ts".into()]));
    assert_eq!(both.hits, ["src/a/x.ts", "src/b/y.ts"]);
    assert!(both.diagnostics.is_empty(), "{:?}", both.diagnostics);
}

#[test]
fn an_alias_glob_no_paths_key_maps_is_a_diagnostic() {
    let repo = Repo::new(&[
        ("tsconfig.json", r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#),
        ("src/main.ts", "import.meta.glob('~/pages/*.ts')"),
        ("src/pages/one.ts", "export {}"),
    ]);
    repo.write(&[("src/pages/one.ts", "export const one = 1")]);
    let report = repo.analyze(Entry::Files(vec!["src/main.ts".into()]));
    assert!(!report.is_hit());
    assert_eq!(report.diagnostics.len(), 2, "unresolved on both revisions: {:?}", report.diagnostics);
    assert!(report.diagnostics.iter().all(|d| d.expression.contains("~/pages/*.ts")));
}

#[test]
fn import_meta_glob_bases_project_roots_and_aliases() {
    let repo = Repo::new(&[
        ("app/tsconfig.json", "{}"),
        ("app/src/root.ts", "import.meta.glob('/src/pages/*.ts')"),
        ("app/src/based.ts", "import.meta.glob('./*.ts', { base: './pages' })"),
        ("app/src/alias.ts", "import.meta.glob('@/pages/*.ts')"),
        ("app/src/pages/one.ts", "export {}"),
    ]);
    repo.write(&[("app/src/pages/one.ts", "export const one = 1")]);
    let entry = |file: &str| repo.analyze(Entry::Files(vec![format!("app/src/{file}").into()]));
    assert_eq!(entry("root.ts").hits, ["app/src/pages/one.ts"]);
    let based = entry("based.ts");
    assert_eq!(based.hits, ["app/src/pages/one.ts"]);
    assert!(!based.files.contains(&"app/src/alias.ts".to_owned()));
    let alias = entry("alias.ts");
    assert!(!alias.is_hit());
    assert_eq!(alias.diagnostics.len(), 2);
}

#[test]
fn computed_requests_reach_nested_directories() {
    let repo = Repo::new(&[
        ("d1.ts", "import('./locales/' + l + '.json')"),
        ("d3.ts", "import(`./pages/${p}.ts`)"),
        ("locales/sub/x.json", "{}"),
        ("pages/a/b.ts", "export {}"),
    ]);
    repo.write(&[("locales/sub/x.json", "{ \"x\": 1 }"), ("pages/a/b.ts", "export const b = 1")]);
    assert_eq!(repo.analyze(Entry::Files(vec!["d1.ts".into()])).hits, ["locales/sub/x.json"]);
    assert_eq!(repo.analyze(Entry::Files(vec!["d3.ts".into()])).hits, ["pages/a/b.ts"]);
}

#[test]
fn vue_script_src_and_generic_attributes_are_followed() {
    let repo = Repo::new(&[
        ("S.vue", "<template><div/></template>\n<script lang=\"ts\" src=\"./a.ts\"></script>"),
        (
            "G.vue",
            "<script setup lang=\"ts\" generic=\"T extends Record<string, number>\">\nimport { b } from './b'\n</script>",
        ),
        ("a.ts", "export const a = 1"),
        ("b.ts", "export const b = 1"),
    ]);
    repo.write(&[("a.ts", "export const a = 2"), ("b.ts", "export const b = 2")]);
    assert_eq!(repo.analyze(Entry::Files(vec!["S.vue".into()])).hits, ["a.ts"]);
    let generic = repo.analyze(Entry::Files(vec!["G.vue".into()]));
    assert_eq!(generic.hits, ["b.ts"]);
    assert!(generic.diagnostics.is_empty());
}

#[test]
fn every_export_condition_the_mode_allows_is_an_edge() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        (
            "pkgs/b/package.json",
            r#"{ "name": "b", "exports": { ".": { "browser": "./br.ts", "default": "./n.ts" } } }"#,
        ),
        ("pkgs/b/br.ts", "export {}"),
        ("pkgs/b/n.ts", "export {}"),
        (
            "package.json",
            r##"{ "imports": { "#cfg": { "node": "./cfg-node.ts", "default": "./cfg.ts" } }, "dependencies": { "b": "*" } }"##,
        ),
        ("cfg-node.ts", "export {}"),
        ("cfg.ts", "export {}"),
        ("i.ts", "import 'b'\nimport '#cfg'"),
    ]);
    fs::create_dir_all(repo.path().join("node_modules")).unwrap();
    symlink_dir(&repo.path().join("pkgs/b"), &repo.path().join("node_modules/b"));
    repo.write(&[("pkgs/b/br.ts", "export const br = 1"), ("cfg.ts", "export const cfg = 1")]);
    assert_eq!(repo.analyze(Entry::Files(vec!["i.ts".into()])).hits, ["cfg.ts", "pkgs/b/br.ts"]);
}

fn strict(repo: &Repo, entry: &str, links: &[Link]) -> EntryReport {
    let mut options = Options::new(repo.path()).entry("app", Entry::Files(vec![entry.into()])).base("main");
    options.strict = true;
    let options = links.iter().cloned().fold(options, Options::link);
    analyze(&options).unwrap().entries.remove(0)
}

#[test]
fn a_pnpm_workspace_package_before_install_is_followed_to_its_source() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n  - '!packages/ignored'\n"),
        ("package.json", r#"{ "private": true }"#),
        ("app/package.json", r#"{ "name": "app", "dependencies": { "@ws/lib": "workspace:*" } }"#),
        ("app/index.ts", "import { util } from '@ws/lib'\nexport const x = util"),
        ("packages/lib/package.json", r#"{ "name": "@ws/lib", "main": "./src/index.ts" }"#),
        ("packages/lib/src/index.ts", "export { util } from './util'"),
        ("packages/lib/src/util.ts", "export const util = 1"),
    ]);
    repo.branch("change");
    repo.write(&[("packages/lib/src/util.ts", "export const util = 2")]);
    let report = strict(&repo, "app/index.ts", &[]);
    assert_eq!(report.hits, ["packages/lib/src/util.ts"]);
    assert_eq!(report.chain, ["app/index.ts", "packages/lib/src/index.ts", "packages/lib/src/util.ts"]);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
}

#[test]
fn a_workspace_package_whose_main_is_unbuilt_output_is_followed_to_its_source() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\ndist\n"),
        ("package.json", r#"{ "private": true, "workspaces": ["packages/*"] }"#),
        ("app.ts", "import { util } from '@ws/lib'\nexport const x = util"),
        ("packages/lib/package.json", r#"{ "name": "@ws/lib", "main": "dist/index.js", "types": "dist/index.d.ts" }"#),
        ("packages/lib/tsconfig.json", r#"{ "compilerOptions": { "outDir": "dist" }, "include": ["src"] }"#),
        ("packages/lib/src/index.ts", "export { util } from './util'"),
        ("packages/lib/src/util.ts", "export const util = 1"),
    ]);
    fs::create_dir_all(repo.path().join("node_modules/@ws")).unwrap();
    symlink_dir(&repo.path().join("packages/lib"), &repo.path().join("node_modules/@ws/lib"));
    repo.branch("change");
    repo.write(&[("packages/lib/src/util.ts", "export const util = 2")]);
    let unbuilt = strict(&repo, "app.ts", &[]);
    assert_eq!(unbuilt.hits, ["packages/lib/src/util.ts"]);
    assert!(unbuilt.diagnostics.is_empty(), "{:?}", unbuilt.diagnostics);

    // Built locally, the ignored output resolves but stands for its source.
    repo.write(&[("packages/lib/dist/index.js", "exports.util = 1"), ("packages/lib/dist/index.d.ts", "export {}")]);
    let built = strict(&repo, "app.ts", &[]);
    assert_eq!(built.hits, ["packages/lib/src/util.ts"]);
    assert!(!built.files.iter().any(|file| file.contains("dist")), "{:?}", built.files);
}

#[test]
fn a_workspace_exports_source_condition_names_the_source() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\ndist\n"),
        ("pnpm-workspace.yaml", "packages: [libs/**]\n"),
        ("app.ts", "import '@ws/ui'\nimport '@ws/ui/button'"),
        (
            "libs/web/ui/package.json",
            r#"{ "name": "@ws/ui", "exports": {
                ".": { "source": "./lib/main.ts", "types": "./dist/index.d.ts", "default": "./dist/index.js" },
                "./*": { "types": "./dist/*.d.ts", "default": "./dist/*.js" } } }"#,
        ),
        ("libs/web/ui/lib/main.ts", "export const main = 1"),
        ("libs/web/ui/src/button.tsx", "export const button = 1"),
    ]);
    repo.branch("change");
    repo.write(&[("libs/web/ui/lib/main.ts", "export const main = 2")]);
    let report = strict(&repo, "app.ts", &[]);
    assert_eq!(report.hits, ["libs/web/ui/lib/main.ts"]);
    assert!(report.files.contains(&"libs/web/ui/src/button.tsx".to_owned()), "{:?}", report.files);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
}

#[test]
fn a_workspace_package_renamed_by_the_change_resolves_on_each_side_from_its_own_globs() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\n"),
        ("pnpm-workspace.yaml", "packages:\n  - packages/*\n"),
        ("app/index.ts", "import { v } from './use'\nexport const x = v"),
        ("app/use.ts", "export { v } from '@ws/old'"),
        ("packages/old/package.json", r#"{ "name": "@ws/old", "main": "dist/index.js" }"#),
        ("packages/old/src/index.ts", "export const v = 1"),
    ]);
    // The working tree's install only knows the new layout.
    fs::create_dir_all(repo.path().join("node_modules/@ws")).unwrap();
    repo.branch("change");
    fs::create_dir_all(repo.path().join("libs")).unwrap();
    repo.git(&["mv", "packages/old", "libs/new"]);
    repo.write(&[
        ("pnpm-workspace.yaml", "packages:\n  - libs/*\n"),
        ("libs/new/package.json", r#"{ "name": "@ws/new", "main": "dist/index.js" }"#),
        ("app/use.ts", "export { v } from '@ws/new'"),
    ]);
    symlink_dir(&repo.path().join("libs/new"), &repo.path().join("node_modules/@ws/new"));
    repo.commit("rename");
    let report = strict(&repo, "app/index.ts", &[]);
    assert!(report.files.contains(&"packages/old/src/index.ts".to_owned()), "{:?}", report.files);
    assert!(report.files.contains(&"libs/new/src/index.ts".to_owned()), "{:?}", report.files);
    assert!(report.hits.contains(&"packages/old/src/index.ts".to_owned()), "{:?}", report.hits);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
}

#[test]
fn an_unmappable_workspace_package_is_a_diagnostic_unless_a_link_names_its_source() {
    let repo = Repo::new(&[
        (".gitignore", "node_modules\ndist\n"),
        ("package.json", r#"{ "private": true, "workspaces": { "packages": ["gen"] } }"#),
        ("app.ts", "import '@ws/gen'"),
        ("gen/package.json", r#"{ "name": "@ws/gen", "main": "dist/index.js" }"#),
        ("gen/schema.graphql", "type Q { a: Int }"),
        ("other.ts", "export {}"),
    ]);
    repo.branch("change");
    repo.write(&[("other.ts", "export const o = 1")]);
    let report = strict(&repo, "app.ts", &[]);
    assert!(report.is_hit(), "incomplete analysis selects under --strict");
    assert_eq!(report.reason.as_deref(), Some("unknown"));
    assert!(report.diagnostics.iter().any(|d| d.expression.contains("workspace package @ws/gen")), "{report:?}");

    let link = Link::new(LinkFrom::Import("@ws/gen".into()), ["gen/*.graphql"]);
    let linked = strict(&repo, "app.ts", &[link]);
    assert!(!linked.is_hit());
    assert!(linked.diagnostics.is_empty(), "{:?}", linked.diagnostics);
}

/// Whether `dir` opens a file under a name that differs only in letter case, as macOS and
/// Windows do by default.
fn folds_case(dir: &Path) -> bool {
    fs::write(dir.join("case-probe"), "").unwrap();
    let folds = dir.join("CASE-PROBE").exists();
    fs::remove_file(dir.join("case-probe")).unwrap();
    folds
}

#[test]
fn an_import_spelled_in_another_case_hits_the_tracked_file_with_a_diagnostic() {
    let repo = Repo::new(&[
        ("app.ts", "import { foo } from './lib/Foo'\nexport const x = foo"),
        ("lib/foo.ts", "export const foo = 1"),
    ]);
    if !folds_case(repo.path()) {
        return;
    }
    repo.branch("change");
    repo.write(&[("lib/foo.ts", "export const foo = 2")]);
    let report = repo.analyze(Entry::Files(vec!["app.ts".into()]));
    assert_eq!(report.hits, ["lib/foo.ts"], "{report:?}");
    assert_eq!(report.chain, ["app.ts", "lib/foo.ts"]);
    assert!(!report.files.contains(&"lib/Foo.ts".to_owned()), "{:?}", report.files);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.revision == "head" && d.file == "app.ts" && d.expression.contains("lib/foo.ts")),
        "{:?}",
        report.diagnostics
    );
}
