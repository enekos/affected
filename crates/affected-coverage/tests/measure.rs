#![expect(clippy::unwrap_used, reason = "fixture helpers fail the test on any setup error")]

//! Measures what a real `node` recorded, so the reading of V8's output is held against V8.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use affected_coverage::cli::{Env, Outcome, run};
use affected_coverage::{Base, DiffFile, FileReport, Options, Report, Unknown, measure};
use tempfile::TempDir;

const MATH: &str = "\
export function add(a, b) {
  return a + b;
}

export function sign(n) {
  if (n > 0) {
    return 'positive';
  } else if (n < 0) {
    return 'negative';
  }
  return n === 0 ? 'zero' : 'nan';
}

export const unused = () => {
  return 'never';
};

// a comment
export const pick = (value) => value ?? 'fallback';
";

const DRIVER: &str = "\
import { add, sign, pick } from '../src/math.js';
add(1, 2);
add(1, 2);
sign(1);
sign(0);
pick(1);
";

struct Project {
    dir: TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self { dir: tempfile::tempdir().unwrap() };
        project.git(&["init", "-q", "-b", "main"]);
        project.git(&["config", "user.email", "test@localhost"]);
        project.git(&["config", "user.name", "Test"]);
        project.write("package.json", "{\"type\":\"module\"}\n");
        project.write(".gitignore", "cov/\n");
        project.write("src/math.js", MATH);
        project.write("test/run.mjs", DRIVER);
        project
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(self.path()).args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "commit"]);
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// Dates the file after any report written so far, whatever the clock's resolution.
    fn touch(&self, relative: &str) {
        let file = fs::File::options().write(true).open(self.path().join(relative)).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
    }

    /// Runs `node <script>` recording raw V8 coverage into `cov/`.
    fn node(&self, script: &str) {
        let status = Command::new("node")
            .arg(script)
            .current_dir(self.path())
            .env("NODE_V8_COVERAGE", self.path().join("cov"))
            .env_remove("NODE_OPTIONS")
            .status()
            .unwrap();
        assert!(status.success(), "node {script}");
    }

    fn options(&self) -> Options {
        Options { cwd: self.path().to_owned(), inputs: vec![PathBuf::from("cov")], ..Options::default() }
    }

    fn measure(&self, options: &Options) -> Report {
        measure(options).unwrap()
    }

    fn cli(&self, line: &str) -> Outcome {
        let arguments: Vec<OsString> = line.split(' ').map(OsString::from).collect();
        run(arguments, &Env { cwd: self.path().to_owned(), var: &|_| None, base: &|| "main".to_owned() }).unwrap()
    }
}

fn file<'a>(report: &'a Report, path: &str) -> &'a FileReport {
    report.files.iter().find(|file| file.path == path).unwrap_or_else(|| panic!("{path} is not in the report"))
}

fn paths(report: &Report) -> Vec<&str> {
    report.files.iter().map(|file| file.path.as_str()).collect()
}

fn lines(file: &FileReport) -> Vec<(u32, u64)> {
    file.lines.iter().map(|line| (line.line, line.hits)).collect()
}

fn functions(file: &FileReport) -> Vec<(&str, u64)> {
    file.functions.iter().map(|function| (function.name.as_str(), function.hits)).collect()
}

fn branches(file: &FileReport) -> Vec<(u32, &str, &[u64])> {
    file.branches.iter().map(|branch| (branch.line, branch.kind.as_str(), branch.arms.as_slice())).collect()
}

fn changed<'a>(report: &'a Report, path: &str) -> &'a DiffFile {
    let diff = report.diff.as_ref().unwrap();
    diff.files.iter().find(|file| file.path == path).unwrap_or_else(|| panic!("{path} is not in the diff"))
}

/// Node's major and minor version.
fn node_version() -> (u32, u32) {
    let output = Command::new("node").arg("--version").output().unwrap();
    let version = String::from_utf8(output.stdout).unwrap();
    let mut parts = version.trim().trim_start_matches('v').split('.').map(|part| part.parse().unwrap());
    (parts.next().unwrap(), parts.next().unwrap())
}

#[test]
fn counts_lines_functions_and_branch_arms_from_raw_v8_output() {
    let project = Project::new();
    project.node("test/run.mjs");
    let report = project.measure(&project.options());

    // The driver ran too, and is not what is under test.
    assert_eq!(paths(&report), ["src/math.js"]);
    let math = file(&report, "src/math.js");
    assert_eq!(
        lines(math),
        [(1, 2), (2, 2), (5, 2), (6, 2), (7, 1), (8, 1), (9, 0), (11, 1), (14, 1), (15, 0), (19, 1)]
    );
    assert_eq!(functions(math), [("add", 2), ("sign", 2), ("unused", 0), ("pick", 1)]);
    assert_eq!(
        branches(math),
        [
            (6, "if", &[1, 1][..]),
            (8, "if", &[0, 1][..]),
            (11, "cond-expr", &[1, 0][..]),
            (19, "binary-expr", &[1, 0][..])
        ]
    );
    assert_eq!(math.partial, [8, 11, 19]);
    assert_eq!(math.uncovered(), [(9, 9), (15, 15)]);
    assert_eq!((report.totals.lines.covered, report.totals.lines.total), (9, 11));
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(report.diff.is_none());
}

#[test]
fn processes_that_loaded_the_same_file_add_up() {
    let project = Project::new();
    project.write("test/negative.mjs", "import { sign, unused } from '../src/math.js';\nsign(-1);\nunused();\n");
    project.node("test/run.mjs");
    project.node("test/negative.mjs");
    let report = project.measure(&project.options());

    let math = file(&report, "src/math.js");
    assert_eq!(math.uncovered(), []);
    assert_eq!(functions(math), [("add", 2), ("sign", 3), ("unused", 1), ("pick", 1)]);
    // `add` ran in one process only: the other still knows the function, with a count of 0.
    assert_eq!(lines(math).first().copied(), Some((1, 2)));
    assert_eq!(math.partial, [11, 19]);
}

#[test]
fn reads_typescript_that_node_stripped_the_types_from() {
    if node_version() < (23, 6) {
        eprintln!("skipped: this node does not run TypeScript unflagged");
        return;
    }
    let project = Project::new();
    project.write(
        "src/shape.ts",
        "\
interface Shape {
  sides: number;
}

type Named = Shape & { name: string };

export function area(shape: Shape, size: number): number {
  if (shape.sides === 4) {
    return size * size;
  }
  return (size * size) / 2;
}

export const describe = (shape: Named): string =>
  shape.name.length > 0 ? shape.name : 'unnamed';
",
    );
    // A field with a type and no value is all V8 sees of the class's initialiser.
    project.write(
        "src/box.ts",
        "\
export class Box<T>
  implements Iterable<T>
{
  private value: T;
  constructor(value: T) {
    this.value = value;
  }
  [Symbol.iterator](): Iterator<
    T
  > {
    return [this.value][Symbol.iterator]();
  }
}

export const TABLE = {
  one: 1,
} as const satisfies Record<string, number>;
",
    );
    project.write(
        "test/shape.mjs",
        "import { area } from '../src/shape.ts';\nimport { Box } from '../src/box.ts';\narea({ sides: 4 }, 2);\nnew Box(1);\n",
    );
    project.node("test/shape.mjs");
    let report = project.measure(&project.options());

    let boxed = file(&report, "src/box.ts");
    assert_eq!(boxed.stale, None);
    assert_eq!(lines(boxed), [(1, 1), (3, 1), (5, 1), (6, 1), (8, 0), (10, 0), (11, 0), (15, 1), (16, 1)]);
    assert_eq!(functions(boxed), [("constructor", 1), ("(anonymous)", 0)]);

    let shape = file(&report, "src/shape.ts");
    assert_eq!(shape.stale, None);
    assert_eq!(lines(shape), [(7, 1), (8, 1), (9, 1), (11, 0), (14, 1), (15, 0)]);
    assert_eq!(functions(shape), [("area", 1), ("describe", 0)]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn follows_source_maps_back_to_the_source() {
    let project = Project::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mapped");
    // The fixture keeps the compiled output under `compiled/`: the repository ignores `dist`.
    for (from, to) in
        [("src/lib.ts", "src/lib.ts"), ("compiled/lib.js", "dist/lib.js"), ("compiled/lib.js.map", "dist/lib.js.map")]
    {
        project.write(&format!("mapped/{to}"), &fs::read_to_string(fixture.join(from)).unwrap());
    }
    project.write("mapped/package.json", "{\"type\":\"commonjs\"}\n");
    project.write(
        "mapped/test/run.cjs",
        "const { Greeter } = require('../dist/lib.js');\nnew Greeter({ name: 'x' }).greet();\n",
    );
    project.node("mapped/test/run.cjs");
    let report = project.measure(&project.options());

    // The compiled file is how the source ran, not a file of its own.
    assert_eq!(paths(&report), ["mapped/src/lib.ts"]);
    let lib = file(&report, "mapped/src/lib.ts");
    assert_eq!(lib.stale, None);
    assert_eq!(lib.uncovered(), [(18, 18), (23, 25), (29, 32), (34, 34)]);
    let hit: Vec<u32> = lib.lines.iter().filter(|line| line.hits > 0).map(|line| line.line).collect();
    assert_eq!(hit, [1, 2, 3, 11, 12, 13, 15, 16, 17, 20]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn reads_a_bundle_where_tokens_are_mapped_to_the_blank_before_them() {
    let project = Project::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bundled");
    for (from, to) in [
        ("src/loop.js", "src/loop.js"),
        ("src/main.js", "src/main.js"),
        ("compiled/main.mjs", "dist/main.mjs"),
        ("compiled/main.mjs.map", "dist/main.mjs.map"),
    ] {
        project.write(&format!("bundled/{to}"), &fs::read_to_string(fixture.join(from)).unwrap());
    }
    project.node("bundled/dist/main.mjs");
    let report = project.measure(&project.options());

    assert_eq!(paths(&report), ["bundled/src/loop.js", "bundled/src/main.js"]);
    let looped = file(&report, "bundled/src/loop.js");
    assert_eq!(looped.stale, None);
    // What the bundler shook out never ran and is not held against the run.
    assert_eq!(lines(looped), [(1, 1), (2, 1), (3, 1), (4, 3), (5, 2), (7, 1)]);
    assert_eq!(branches(looped), [(4, "if", &[1, 2][..]), (7, "cond-expr", &[0, 1][..])]);
    assert_eq!(functions(looped), [("evens", 1)]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}

#[test]
fn a_command_whose_runner_hides_its_code_from_node_is_read_from_its_own_report() {
    let project = Project::new();
    project.commit();
    // Nothing of the project is loaded, as under a runner that keeps the code in its own workers.
    project.write("test/quiet.mjs", "console.log('ran');\n");
    let unseen = project.cli("--base none -- node test/quiet.mjs");
    assert_eq!(unseen.code, 0, "{}", unseen.stderr);
    assert!(unseen.stdout.contains("Coverage of 0 files"), "{}", unseen.stdout);
    assert!(unseen.stdout.contains("turn on the runner's coverage"), "{}", unseen.stdout);
    assert!(!unseen.stdout.contains("check the paths"), "{}", unseen.stdout);

    project.write(
        "test/reports.mjs",
        "import { mkdirSync, writeFileSync } from 'node:fs';\n\
         mkdirSync('coverage', { recursive: true });\n\
         writeFileSync('coverage/lcov.info', 'SF:src/math.js\\nDA:2,4\\nDA:15,0\\nend_of_record\\n');\n",
    );
    let read = project.cli("--base none --format json -- node test/reports.mjs");
    assert_eq!(read.code, 0, "{}", read.stderr);
    let json: serde_json::Value = serde_json::from_str(&read.stdout).unwrap();
    assert_eq!(json["files"][0]["path"], "src/math.js");
    assert_eq!(json["totals"]["lines"], serde_json::json!({ "covered": 1, "total": 2 }));
    assert!(read.stderr.contains("read the reports the command wrote"), "{}", read.stderr);

    // A report from an earlier run says nothing of this one.
    let old = fs::File::options().write(true).open(project.path().join("coverage/lcov.info")).unwrap();
    old.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    let stale = project.cli("--base none -- node test/quiet.mjs");
    assert!(stale.stdout.contains("Coverage of 0 files"), "{}", stale.stdout);

    // Jest's way: the file is loaded, but as text the runner rewrote in memory.
    project.write(
        "test/rewrites.mjs",
        "import { readFileSync } from 'node:fs';\n\
         import { Script } from 'node:vm';\n\
         import { fileURLToPath } from 'node:url';\n\
         const file = fileURLToPath(new URL('../src/plain.cjs', import.meta.url));\n\
         const text = '(function (module) {' + readFileSync(file, 'utf8') + '\\n})';\n\
         new Script(text, { filename: file }).runInThisContext()({});\n",
    );
    project.write("src/plain.cjs", "function one() {\n  return 1;\n}\nmodule.exports = { one };\n");
    let rewritten = project.cli("--base none -- node test/rewrites.mjs");
    assert!(rewritten.stdout.contains("ran compiled without a source map"), "{}", rewritten.stdout);
    assert!(rewritten.stdout.contains("turn on the runner's coverage"), "{}", rewritten.stdout);
}

#[test]
fn holds_changed_lines_against_what_ran() {
    let project = Project::new();
    project.commit();
    project.git(&["switch", "-qc", "feature"]);
    project.write(
        "src/math.js",
        &MATH.replace("// a comment\n", "// a longer comment\n").replace(
            "export const unused",
            "export function double(n) {\n  return add(\n    n,\n    n,\n  );\n}\n\nexport const unused",
        ),
    );
    project.write("src/fresh.js", "export function fresh() {\n  return 1;\n}\n");
    project.write("src/types.d.ts", "export type Fresh = number;\n");
    project.write("README.md", "# readme\n");
    project.write("test/run.mjs", &DRIVER.replace("pick(1);", "pick(null);"));
    project.node("test/run.mjs");

    let options = Options { base: Base::Named("main".to_owned()), ..project.options() };
    let report = project.measure(&options);
    let diff = report.diff.as_ref().unwrap();
    assert_eq!(diff.base, "main");
    // `double` is four changed lines nothing ran and one of closing punctuation, `fresh.js` two
    // nothing loaded; the comment, the declaration file and the readme hold nothing to run.
    assert_eq!((diff.lines.covered, diff.lines.total), (0, 6));
    assert_eq!(changed(&report, "src/math.js").uncovered, [(14, 17)]);
    assert_eq!(changed(&report, "src/math.js").unknown, None);
    let fresh = changed(&report, "src/fresh.js");
    assert_eq!((fresh.unknown, fresh.uncovered.as_slice()), (Some(Unknown::NeverLoaded), &[(1, 2)][..]));
    assert_eq!(diff.files.len(), 2);
    assert!(diff.unmeasured.is_empty(), "{:?}", diff.unmeasured);
    // Without `--all` a file nothing loaded stays out of the totals.
    assert_eq!(paths(&report), ["src/math.js"]);

    let all = project.measure(&Options { all: true, ..options.clone() });
    assert_eq!(paths(&all), ["src/fresh.js", "src/math.js"]);
    assert!(file(&all, "src/fresh.js").unloaded);
    assert_eq!(changed(&all, "src/fresh.js").unknown, Some(Unknown::NeverLoaded));

    // Committed, the same lines are still the change; the working tree no longer matters.
    project.commit();
    let committed = project.measure(&Options { committed: true, ..options });
    assert_eq!(committed.diff.as_ref().unwrap().lines.total, 6);
}

#[test]
fn a_checkout_of_an_older_commit_after_the_run_makes_the_counts_stale() {
    let project = Project::new();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let git_at = |at: u64, args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(project.path())
            .args(args)
            .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    project.git(&["add", "-A"]);
    git_at(now - 7200, &["commit", "-qm", "old"]);
    project.write("src/math.js", &MATH.replace("return a + b;", "return b + a;"));
    project.git(&["add", "-A"]);
    git_at(now - 7100, &["commit", "-qm", "new"]);
    project.write("cov.info", "SF:src/math.js\nDA:1,1\nDA:2,1\nend_of_record\n");
    let report = fs::File::options().write(true).open(project.path().join("cov.info")).unwrap();
    report.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    let options = Options { inputs: vec![PathBuf::from("cov.info")], ..project.options() };
    assert_eq!(file(&project.measure(&options), "src/math.js").stale, None);

    // The file is as `HEAD` has it and no commit came after the run, but it is not what ran.
    git_at(now, &["checkout", "-q", "HEAD~1"]);
    project.touch("src/math.js");
    assert!(file(&project.measure(&options), "src/math.js").stale.is_some());

    // Back where the run was, the counts stand again.
    git_at(now, &["checkout", "-q", "main"]);
    project.touch("src/math.js");
    assert_eq!(file(&project.measure(&options), "src/math.js").stale, None);
}

#[test]
fn refuses_to_place_counts_on_a_file_edited_after_the_run() {
    let project = Project::new();
    project.commit();
    project.git(&["switch", "-qc", "feature"]);
    project.node("test/run.mjs");
    let options = Options { base: Base::Named("main".to_owned()), ..project.options() };

    // Rewritten without a change, as a checkout does: the counts still stand.
    project.touch("src/math.js");
    assert_eq!(file(&project.measure(&options), "src/math.js").stale, None);

    // A line moved everything below it.
    project.write("src/math.js", &MATH.replace("export function add", "// moved down a line\nexport function add"));
    let report = project.measure(&options);
    let math = file(&report, "src/math.js");
    assert!(math.stale.is_some());
    assert!(math.lines.is_empty());
    // A comment is all that changed: nothing in the diff can run, so nothing is unknown.
    assert_eq!(report.diff.as_ref().unwrap().lines.total, 0);

    // An edit that moves nothing is still not what ran.
    project.write("src/math.js", &MATH.replace("return a + b;", "return b + a;"));
    project.touch("src/math.js");
    let report = project.measure(&options);
    assert!(file(&report, "src/math.js").stale.is_some());
    assert_eq!(changed(&report, "src/math.js").unknown, Some(Unknown::Stale));
    assert_eq!(report.diff.as_ref().unwrap().lines.covered, 0);

    // Committing the edit does not make the counts its own.
    project.git(&["add", "-A"]);
    let later = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() + 5;
    let status = Command::new("git")
        .arg("-C")
        .arg(project.path())
        .args(["commit", "-qm", "edit"])
        .env("GIT_COMMITTER_DATE", format!("@{later} +0000"))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(file(&project.measure(&options), "src/math.js").stale.is_some());

    let allowed = project.measure(&Options { allow_stale: true, ..options });
    assert_eq!(file(&allowed, "src/math.js").stale, None);
    assert_eq!(changed(&allowed, "src/math.js").covered, 1);
}

#[test]
fn honours_ignore_comments_and_filters() {
    let project = Project::new();
    project.write("src/math.js", &MATH.replace("export const unused", "/* c8 ignore next 3 */\nexport const unused"));
    project.write("src/other.js", "export const other = () => 1;\n");
    project.write("test/run.mjs", &format!("import '../src/other.js';\n{DRIVER}"));
    project.node("test/run.mjs");

    let report = project.measure(&project.options());
    assert_eq!(paths(&report), ["src/math.js", "src/other.js"]);
    let math = file(&report, "src/math.js");
    assert_eq!(math.uncovered(), [(9, 9)]);
    assert_eq!(functions(math), [("add", 2), ("sign", 2), ("pick", 1)]);

    let only = project.measure(&Options { exclude: vec!["**/other.*".to_owned()], ..project.options() });
    assert_eq!(paths(&only), ["src/math.js"]);
    let tests = project.measure(&Options { include: vec!["test/**".to_owned()], ..project.options() });
    assert_eq!(paths(&tests), ["test/run.mjs"]);
}

#[test]
fn diff_coverage_counts_runtime_re_exports_in_a_barrel() {
    let project = Project::new();
    project.commit();
    project.write("src/index.ts", "export * from './math.js'\nexport { sign } from './math.js'\n");
    project.write("src/types.ts", "export type * from './other'\nexport { type Result } from './other'\n");
    project.write("coverage/lcov.info", "SF:src/index.ts\nDA:1,1\nDA:2,0\nend_of_record\n");
    let report = project.measure(&Options {
        inputs: vec!["coverage/lcov.info".into()],
        base: Base::Named("HEAD".to_owned()),
        ..project.options()
    });
    let changes = report.diff.unwrap();
    assert!(!changes.files.iter().any(|f| f.path == "src/types.ts"));
    let file = changes.files.iter().find(|f| f.path == "src/index.ts").unwrap();
    assert_eq!(file.covered, 1);
    assert_eq!(file.uncovered, [(2, 2)]);
}

#[test]
fn reads_lcov_and_istanbul_reports() {
    let project = Project::new();
    project.write(
        "coverage/lcov.info",
        "TN:\nSF:src/math.js\nFN:1,add\nFNDA:3,add\nDA:1,1\nDA:2,3\nDA:5,1\nDA:6,0\nBRDA:6,0,0,0\nBRDA:6,0,1,-\nend_of_record\n",
    );
    let options = Options { inputs: vec![PathBuf::from("coverage/lcov.info")], ..project.options() };
    let math = project.measure(&options);
    let math = file(&math, "src/math.js");
    let hit = |line: u32| math.lines.iter().find(|hits| hits.line == line).map(|hits| hits.hits);
    assert_eq!((hit(1), hit(2), hit(6)), (Some(1), Some(3), Some(0)));
    // The lines a report counts are the report's to choose.
    assert_eq!((hit(5), hit(7), hit(11)), (Some(1), None, None));
    assert_eq!(functions(math).first().copied(), Some(("add", 3)));

    let absolute = project.path().join("src/math.js");
    let istanbul = serde_json::json!({
        absolute.to_string_lossy(): {
            "path": absolute.to_string_lossy(),
            "statementMap": {
                "0": { "start": { "line": 2, "column": 2 }, "end": { "line": 2, "column": 15 } },
                "1": { "start": { "line": 6, "column": 2 }, "end": { "line": 10, "column": 3 } },
                "2": { "start": { "line": 7, "column": 4 }, "end": { "line": 7, "column": 22 } },
            },
            "fnMap": {
                "0": { "name": "add", "decl": { "start": { "line": 1, "column": 16 }, "end": { "line": 1, "column": 19 } },
                       "loc": { "start": { "line": 1, "column": 26 }, "end": { "line": 3, "column": 1 } }, "line": 1 },
            },
            "branchMap": {
                "0": { "type": "if", "line": 6, "loc": { "start": { "line": 6, "column": 2 }, "end": { "line": 10, "column": -1 } },
                       "locations": [
                           { "start": { "line": 6, "column": 2 }, "end": { "line": 10, "column": 3 } },
                           { "start": { "line": 8, "column": 9 }, "end": { "line": 10, "column": 3 } },
                       ] },
            },
            "s": { "0": 4, "1": 2, "2": 0 },
            "f": { "0": 4 },
            "b": { "0": [0, 2] },
        }
    });
    project.write("coverage/coverage-final.json", &istanbul.to_string());
    let options = Options { inputs: vec![PathBuf::from("coverage/coverage-final.json")], ..project.options() };
    let report = project.measure(&options);
    let math = file(&report, "src/math.js");
    let hit = |line: u32| math.lines.iter().find(|hits| hits.line == line).map(|hits| hits.hits);
    assert_eq!((hit(2), hit(6), hit(7)), (Some(4), Some(2), Some(0)));
    assert_eq!(functions(math).first().copied(), Some(("add", 4)));
    assert!(math.branches.iter().any(|branch| branch.line == 6 && branch.arms == [0, 2]));
}

#[test]
fn filters_apply_to_files_a_report_names_that_are_not_here() {
    let project = Project::new();
    project.write(
        "coverage/lcov.info",
        "SF:src/math.js\nDA:2,1\nend_of_record\nSF:/ci/work/node_modules/dep/index.js\nDA:1,0\nend_of_record\n\
         SF:gone/old.js\nDA:1,0\nend_of_record\n",
    );
    let options = Options { inputs: vec![PathBuf::from("coverage/lcov.info")], ..project.options() };
    assert_eq!(paths(&project.measure(&options)), ["/ci/work/node_modules/dep/index.js", "gone/old.js", "src/math.js"]);
    let included = project.measure(&Options { include: vec!["src".to_owned()], ..options.clone() });
    assert_eq!(paths(&included), ["src/math.js"]);
    let excluded =
        project.measure(&Options { exclude: vec!["**/node_modules/**".to_owned(), "gone".to_owned()], ..options });
    assert_eq!(paths(&excluded), ["src/math.js"]);
}

#[test]
fn a_line_far_past_the_end_of_a_missing_file_costs_nothing() {
    let project = Project::new();
    project.write("cov.info", "SF:gone.js\nDA:2,0\nDA:3000000000,1\nend_of_record\n");
    let report = project.measure(&Options { inputs: vec![PathBuf::from("cov.info")], ..project.options() });
    assert_eq!(lines(file(&report, "gone.js")), [(2, 0), (3_000_000_000, 1)]);
}

#[test]
fn a_report_from_another_checkout_places_a_file_at_the_top_by_its_siblings() {
    let project = Project::new();
    project.write("index.js", "export const top = 1;\n");
    project.commit();
    project.write(
        "coverage/lcov.info",
        "SF:/home/runner/work/r/r/index.js\nDA:1,1\nend_of_record\n\
         SF:/home/runner/work/r/r/src/math.js\nDA:2,1\nend_of_record\n\
         SF:/elsewhere/index.js\nDA:1,1\nend_of_record\n",
    );
    let report = project.measure(&Options { inputs: vec![PathBuf::from("coverage/lcov.info")], ..project.options() });
    // A bare name under some other root is still a guess.
    assert_eq!(paths(&report), ["/elsewhere/index.js", "index.js", "src/math.js"]);
    assert_eq!(lines(file(&report, "index.js")), [(1, 1)]);
}

#[test]
fn finds_reports_where_tools_leave_them() {
    let project = Project::new();
    project.write("coverage/lcov.info", "SF:src/math.js\nDA:2,1\nend_of_record\n");
    let report = project.measure(&Options { inputs: Vec::new(), ..project.options() });
    assert_eq!(report.inputs, ["lcov coverage/lcov.info"]);

    let empty = Project::new();
    assert!(matches!(
        measure(&Options { inputs: Vec::new(), ..empty.options() }),
        Err(affected_coverage::Error::NoInput)
    ));
    assert!(measure(&Options { inputs: vec![PathBuf::from("package.json")], ..empty.options() }).is_err());
}

#[test]
fn the_command_line_records_reports_and_gates() {
    let project = Project::new();
    project.commit();

    let outcome = project.cli("--base none --format json -- node test/run.mjs");
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let json: serde_json::Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert_eq!(json["totals"]["lines"], serde_json::json!({ "covered": 9, "total": 11 }));
    assert_eq!(json["files"][0]["path"], "src/math.js");
    assert_eq!(json["files"][0]["uncovered"], serde_json::json!([[9, 9], [15, 15]]));
    assert_eq!(json["files"][0]["uncalled"][0]["name"], "unused");

    let gated = project.cli("--base none --min-lines 90 --min-functions 70 -- node test/run.mjs");
    assert_eq!(gated.code, 1);
    assert!(gated.stderr.contains("line coverage 81.8% is under the minimum 90%"), "{}", gated.stderr);
    assert!(!gated.stderr.contains("function coverage"), "{}", gated.stderr);
    assert!(gated.stdout.contains("81.8%"), "{}", gated.stdout);

    // The command's own failure is the exit code, and what it recorded is still reported.
    project.write("test/fails.mjs", &format!("{DRIVER}process.exit(3);\n"));
    let failed = project.cli("--base none -- node test/fails.mjs");
    assert_eq!(failed.code, 3);
    assert!(failed.stdout.contains("81.8%"), "{}", failed.stdout);

    project.write("src/math.js", &MATH.replace("return 'never';", "return 'still never';"));
    let lcov = project.cli("--min-diff 50 --format github --lcov-out out.info -- node test/run.mjs");
    assert_eq!(lcov.code, 1);
    assert!(lcov.stdout.contains("file=src/math.js,line=15"), "{}", lcov.stdout);
    assert!(lcov.stderr.contains("coverage of changed lines 0.0% is under the minimum 50%"), "{}", lcov.stderr);
    let tracefile = fs::read_to_string(project.path().join("out.info")).unwrap();
    assert!(tracefile.contains("SF:src/math.js") && tracefile.contains("DA:15,0"), "{tracefile}");
}
