//! `affected coverage`: the command line over [`crate::measure`].

use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use lexopt::ValueExt as _;
use lexopt::prelude::{Long, Short, Value};

use crate::{Base, Counter, Error, Format, NO_FILE, Options, Report, detect, measure};

pub const USAGE: &str = "\
Usage: affected coverage [reports…] [options] [-- <command>…]

Measures coverage from what a test run left behind: raw V8 output (NODE_V8_COVERAGE, c8),
Istanbul JSON (nyc, jest, vitest) or lcov. With no reports named, it looks where
NODE_V8_COVERAGE points, then in coverage directories at and below the working directory.
With a command after `--`, it runs the command and measures what Node recorded.

Options:
  -b, --base <ref|auto|none>
                           Report coverage of lines changed since the fork from <ref>
                           (default: auto, the base `affected` itself would use)
  --committed              Compare the base with HEAD, not the working tree
  --include <glob>         Only measure matching files (repeatable)
  --exclude <glob>         Leave matching files out (repeatable)
  --all                    Count source files no test loaded as uncovered
  --allow-stale            Place counts on files that changed after they were recorded
  --files                  List every file
  --format <format>        text (default), json, lcov, github, markdown
  --json                   Same as --format json
  --lcov-out <file>        Also write an lcov tracefile
  --github-summary         Also append a summary to $GITHUB_STEP_SUMMARY
  --min-lines <percent>    Fail under this line coverage
  --min-functions <percent>
  --min-branches <percent>
  --min-diff <percent>     Fail under this coverage of changed lines
  --cwd <dir>              Run as if started in <dir>
  -h, --help               Show this help
";

/// Said when a command ran and Node's coverage places nothing on the project's files.
const UNSEEN: &str = "Node's own coverage holds nothing that matches the files here. Vitest and Jest run code \
                      they compile in memory: turn on the runner's coverage with a json or lcov reporter, and its \
                      report is read when the command ends";
const READ: &str = "Node's own coverage holds nothing that matches the files here: read the reports the command wrote";

#[expect(missing_debug_implementations, reason = "holds closures")]
pub struct Env<'a> {
    pub cwd: PathBuf,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    /// The base a diff is taken against when none is named.
    pub base: &'a dyn Fn() -> String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: u8,
}

#[derive(Debug)]
struct Arguments {
    options: Options,
    base: Option<String>,
    command: Vec<OsString>,
    format: Format,
    files: bool,
    lcov_out: Option<PathBuf>,
    github_summary: bool,
    /// Lowest percentages allowed: lines, functions, branches, changed lines.
    minimums: [Option<f64>; 4],
    help: bool,
}

fn usage(error: impl std::fmt::Display) -> Error {
    Error::Usage(error.to_string())
}

fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, Error> {
    let mut parsed = Arguments {
        options: Options::default(),
        base: None,
        command: Vec::new(),
        format: Format::Text,
        files: false,
        lcov_out: None,
        github_summary: false,
        minimums: [None; 4],
        help: false,
    };
    let mut cwd: Option<PathBuf> = None;
    let mut parser = lexopt::Parser::from_args(arguments);
    let text = |parser: &mut lexopt::Parser| -> Result<String, Error> {
        parser.value().map_err(usage)?.string().map_err(usage)
    };
    let percent = |parser: &mut lexopt::Parser, name: &str| -> Result<Option<f64>, Error> {
        let value = text(parser)?;
        match value.trim_end_matches('%').parse::<f64>() {
            Ok(percent) if (0.0..=100.0).contains(&percent) => Ok(Some(percent)),
            _ => Err(Error::Usage(format!("--{name} takes a percentage from 0 to 100, not '{value}'"))),
        }
    };
    loop {
        // Everything after `--` is the command to run, whatever it looks like.
        if let Some(raw) = parser.try_raw_args()
            && raw.peek().is_some_and(|next| next == "--")
        {
            parsed.command = raw.skip(1).collect();
            break;
        }
        let Some(argument) = parser.next().map_err(usage)? else { break };
        match argument {
            Short('h') | Long("help") => parsed.help = true,
            Short('b') | Long("base") => parsed.base = Some(text(&mut parser)?),
            Long("committed") => parsed.options.committed = true,
            Long("include") => parsed.options.include.push(text(&mut parser)?),
            Long("exclude") => parsed.options.exclude.push(text(&mut parser)?),
            Long("all") => parsed.options.all = true,
            Long("allow-stale") => parsed.options.allow_stale = true,
            Long("files") => parsed.files = true,
            Long("json") => parsed.format = Format::Json,
            Long("format") => {
                parsed.format = match text(&mut parser)?.as_str() {
                    "text" => Format::Text,
                    "json" => Format::Json,
                    "lcov" => Format::Lcov,
                    "github" => Format::Github,
                    "markdown" | "md" => Format::Markdown,
                    other => return Err(Error::Usage(format!("unknown format '{other}'"))),
                };
            }
            Long("lcov-out") => parsed.lcov_out = Some(parser.value().map_err(usage)?.into()),
            Long("github-summary") => parsed.github_summary = true,
            Long("min-lines") => parsed.minimums[0] = percent(&mut parser, "min-lines")?,
            Long("min-functions") => parsed.minimums[1] = percent(&mut parser, "min-functions")?,
            Long("min-branches") => parsed.minimums[2] = percent(&mut parser, "min-branches")?,
            Long("min-diff") => parsed.minimums[3] = percent(&mut parser, "min-diff")?,
            Long("cwd") => cwd = Some(parser.value().map_err(usage)?.into()),
            Value(input) => parsed.options.inputs.push(input.into()),
            other => return Err(usage(other.unexpected())),
        }
    }
    parsed.options.cwd = cwd.unwrap_or_default();
    Ok(parsed)
}

/// Runs `command` with Node recording coverage into `directory`.
fn record(command: &[OsString], cwd: &std::path::Path, directory: &std::path::Path) -> Result<u8, Error> {
    let Some((program, arguments)) = command.split_first() else {
        return Err(Error::Usage("nothing to run after `--`".to_owned()));
    };
    // Windows resolves pnpm, npx and friends to .cmd shims, which only a shell can start.
    let mut child = if cfg!(windows) {
        let mut shell = Command::new("cmd");
        shell.arg("/C").arg(program);
        shell
    } else {
        Command::new(program)
    };
    let status = child
        .args(arguments)
        .current_dir(cwd)
        .env("NODE_V8_COVERAGE", directory)
        // Stdout is the report's alone: `--format json` must stay parseable.
        .stdout(std::io::stderr())
        // Named rather than inherited: inside Node these descriptors are close-on-exec and the child would lose them.
        .stdin(stdin())
        .stderr(std::io::stderr())
        .status()
        .map_err(|source| Error::Io { path: PathBuf::from(program), source })?;
    // Killed by a signal counts as failed.
    Ok(status.code().map_or(1, |code| u8::try_from(code).unwrap_or(1)))
}

/// This process's standard input, for a child to read.
fn stdin() -> Stdio {
    #[cfg(unix)]
    let cloned = std::os::fd::AsFd::as_fd(&std::io::stdin()).try_clone_to_owned();
    #[cfg(windows)]
    let cloned = std::os::windows::io::AsHandle::as_handle(&std::io::stdin()).try_clone_to_owned();
    cloned.map_or_else(|_| Stdio::null(), Stdio::from)
}

/// What falls short of the minimums asked for.
fn shortfalls(report: &Report, minimums: [Option<f64>; 4]) -> Vec<String> {
    let [lines, functions, branches, changed] = minimums;
    let measured: [(&str, Option<Counter>, Option<f64>); 4] = [
        ("line coverage", Some(report.totals.lines), lines),
        ("function coverage", Some(report.totals.functions), functions),
        ("branch coverage", Some(report.totals.branches), branches),
        ("coverage of changed lines", report.diff.as_ref().map(|diff| diff.lines), changed),
    ];
    measured
        .iter()
        .filter_map(|(name, counter, minimum)| {
            // Nothing to cover falls short of nothing.
            let (counter, minimum) = ((*counter)?, (*minimum)?);
            (counter.percent()? < minimum)
                .then(|| format!("{name} {} is under the minimum {minimum}%", crate::report::percent(counter)))
        })
        .collect()
}

/// # Errors
///
/// On bad arguments, when no report is found, or when a report or output cannot be read or written.
pub fn run(arguments: impl IntoIterator<Item = OsString>, env: &Env<'_>) -> Result<Outcome, Error> {
    let Arguments { mut options, base, command, format, files, lcov_out, github_summary, minimums, help } =
        parse(arguments)?;
    if help {
        return Ok(Outcome { stdout: USAGE.to_owned(), ..Outcome::default() });
    }
    options.cwd = env.cwd.join(&options.cwd);
    options.node_v8_coverage = (env.var)("NODE_V8_COVERAGE");
    options.base = match base.as_deref() {
        Some("none") => Base::None,
        None | Some("auto") => Base::Guessed((env.base)()),
        Some(named) => Base::Named(named.to_owned()),
    };

    let mut outcome = Outcome::default();
    // Timestamps of files are coarser than the clock.
    let started = SystemTime::now().checked_sub(Duration::from_secs(1));
    let recorded = if command.is_empty() {
        None
    } else {
        if !options.inputs.is_empty() {
            return Err(Error::Usage("name reports or a command to run, not both".to_owned()));
        }
        let directory = tempfile::Builder::new()
            .prefix("affected-coverage-")
            .tempdir()
            .map_err(|source| Error::Io { path: std::env::temp_dir(), source })?;
        outcome.code = record(&command, &options.cwd, directory.path())?;
        if fs::read_dir(directory.path()).is_ok_and(|mut reports| reports.next().is_none()) {
            // A command that failed before Node wrote anything has its own failure to show.
            if outcome.code != 0 {
                return Ok(outcome);
            }
            return Err(Error::Input("the command recorded no coverage: it started no Node process".to_owned()));
        }
        options.inputs.push(directory.path().to_owned());
        Some(directory)
    };
    let report = measure(&options);
    let ran = recorded.is_some();
    drop(recorded);
    let mut report = match report {
        // A command that recorded nothing has its own failure to show.
        Err(Error::Input(_) | Error::NoInput) if outcome.code != 0 => return Ok(outcome),
        report => report?,
    };
    if ran && report.files.iter().all(|file| file.stale.is_some()) {
        // Vitest and Jest run the code under test where Node's own coverage does not see it.
        let written = started.map(|started| detect::written_since(&options.cwd, started)).unwrap_or_default();
        if written.is_empty() {
            report.warnings.retain(|warning| warning != NO_FILE);
            report.warnings.push(UNSEEN.to_owned());
        } else {
            options.inputs = written;
            report = measure(&options)?;
            report.warnings.push(READ.to_owned());
        }
    }

    outcome.stdout = report.render(format, files).map_err(|error| Error::Input(error.to_string()))?;
    if let Some(path) = lcov_out {
        let path = options.cwd.join(path);
        let lcov = report.render(Format::Lcov, true).map_err(|error| Error::Input(error.to_string()))?;
        fs::write(&path, lcov).map_err(|source| Error::Io { path, source })?;
    }
    if github_summary && let Some(path) = (env.var)("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()) {
        let markdown = report.render(Format::Markdown, false).map_err(|error| Error::Input(error.to_string()))?;
        let path = PathBuf::from(path);
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .and_then(|mut file| file.write_all(markdown.as_bytes()))
            .map_err(|source| Error::Io { path, source })?;
    }
    // Machine formats keep stdout to themselves.
    if format != Format::Text {
        for warning in &report.warnings {
            put!(outcome.stderr, "warning: {warning}");
        }
    }
    let short = shortfalls(&report, minimums);
    for shortfall in &short {
        put!(outcome.stderr, "error: {shortfall}");
    }
    if !short.is_empty() && outcome.code == 0 {
        outcome.code = 1;
    }
    Ok(outcome)
}

/// [`run`] with its errors turned into what a command line shows for them: exit code 2,
/// and the usage after a mistake in the arguments.
pub fn main(arguments: impl IntoIterator<Item = OsString>, env: &Env<'_>) -> Outcome {
    match run(arguments, env) {
        Ok(outcome) => outcome,
        Err(Error::Usage(message)) => {
            Outcome { stderr: format!("affected coverage: {message}\n\n{USAGE}"), code: 2, ..Outcome::default() }
        }
        Err(error) => Outcome { stderr: format!("affected coverage: {error}\n"), code: 2, ..Outcome::default() },
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{parse, shortfalls};
    use crate::{Counter, Format, Report, Totals};

    #[test]
    fn a_shortfall_never_reads_as_the_minimum() {
        let lines = Counter { covered: 9996, total: 10000 };
        let report = Report {
            root: String::new(),
            inputs: Vec::new(),
            kinds: Vec::new(),
            totals: Totals { lines, ..Totals::default() },
            diff: None,
            files: Vec::new(),
            warnings: Vec::new(),
        };
        assert_eq!(
            shortfalls(&report, [Some(100.0), None, None, None]),
            ["line coverage 99.9% is under the minimum 100%"]
        );
        assert!(shortfalls(&report, [Some(99.96), None, None, None]).is_empty());
    }

    fn arguments(line: &str) -> Vec<OsString> {
        line.split(' ').map(OsString::from).collect()
    }

    #[test]
    fn the_command_keeps_its_own_flags() {
        let parsed = parse(arguments("--min-diff 80% --format github -- node --test --json")).expect("parse");
        assert_eq!(parsed.command, arguments("node --test --json"));
        assert_eq!(parsed.minimums, [None, None, None, Some(80.0)]);
        assert_eq!(parsed.format, Format::Github);
    }

    #[test]
    fn reports_are_positional_and_bad_values_are_refused() {
        let parsed = parse(arguments("coverage/lcov.info --base none --all")).expect("parse");
        assert_eq!(parsed.options.inputs, [std::path::PathBuf::from("coverage/lcov.info")]);
        assert_eq!(parsed.base.as_deref(), Some("none"));
        assert_eq!(parse(arguments("-b origin/main")).expect("parse").base.as_deref(), Some("origin/main"));
        assert!(parse(arguments("--min-lines 120")).is_err());
        assert!(parse(arguments("--format xml")).is_err());
        assert!(parse(arguments("--nope")).is_err());
    }
}
