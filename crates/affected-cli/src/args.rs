//! Command-line flags, the same as the Node CLI's.

use std::ffi::OsString;
use std::path::PathBuf;

use lexopt::prelude::*;

use crate::Error;

pub const USAGE: &str = "Usage: affected --entry <name>=<tsconfig.json | file,file…> [options] [-- <command…>]
       affected coverage [reports…] [options] [-- <command…>]   (see affected coverage --help)

After --, the command runs with the selection: {files} and {names} expand to it, and the files go
last without either; an argument such as --x={files} repeats per file. An empty selection skips the
command; a failed analysis runs it on everything.

Options:
  --entry, -e <name>=<paths>  Entry to check: a tsconfig.json, or files and globs, comma-separated
  --entry, -e <glob>          One entry per matching file, named by its path; repeat for several
  --base, -b <ref>            Compare against the fork point of <ref> (default: auto, the CI target branch)
  --changed, -c <file>        A changed file; repeat for several, or pass - to read lines from stdin
  --committed                 With --base, ignore uncommitted and untracked files
  --no-types, --types         Do not follow `import type`, or do despite the config
  --global, -g <glob>         A changed file matching <glob> hits every entry; repeat for several
  --input, -i <name>=<glob>   A changed file matching <glob> hits entry <name>; repeat for several
  --strict                    Select entries with incomplete analysis (default with a command and the
                              paths and runner formats)
  --no-strict                 Do not select entries with incomplete analysis
  --trace <file>              Read traced edges [{from,to,revision?}] from JSON
  --config <file>             Read entries, links, repos and defaults from JSON (default: ./affected.config.json)
  --no-config                 Ignore affected.config.json
  --graph <format>            mermaid: the impact diagram as fenced Markdown; dot or json: every
                              entry's whole import graph, for Graphviz or other tools
  --explain <name>            Every import chain from entry <name> to the changed files, shortest
                              first, on both sides of the diff (text, or JSON with --json)
  --explain-limit <n>         Chains per changed file and side (default: 20)
  --format, -f <format>       text, json, names, paths, vitest, jest, playwright. The runner formats
                              print arguments that run exactly the hit test files
  --json, --names             Short for --format json, --format names
  -z, --null                  With a list format: end each item with NUL instead of a newline
  --github-output             Append affected, any, files, matrix, count and total to $GITHUB_OUTPUT
  --github-summary            Append a Markdown table of hits to $GITHUB_STEP_SUMMARY
  --exit-code                 Exit 0 when an entry is hit, 1 when none is
  --help, -h                  Show this help
  --version, -V               Print the version

`affected tests`, --shadow-out, --compare-shadow and affected.config.ts are only in the Node CLI
(npx @enekos/affected).";

/// What the command line asks for.
#[derive(Debug)]
pub enum Command {
    Help,
    Version,
    Run(Box<Args>),
}

/// One changed-file argument: a path, or `-` for lines on stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    Path(PathBuf),
    Stdin,
}

/// What `--format` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// One line per entry, explaining each.
    #[default]
    Text,
    /// The full report.
    Json,
    /// The hit entry names.
    Names,
    /// Every root of every hit entry.
    Paths,
    /// Arguments that make Vitest run exactly the hit files.
    Vitest,
    /// Arguments that make Jest run exactly the hit files.
    Jest,
    /// Arguments that make Playwright run exactly the hit files.
    Playwright,
}

impl Format {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "text" => Self::Text,
            "json" => Self::Json,
            "names" => Self::Names,
            "paths" => Self::Paths,
            "vitest" => Self::Vitest,
            "jest" => Self::Jest,
            "playwright" => Self::Playwright,
            _ => return None,
        })
    }

    /// Whether it prints a list, one item per line or NUL-terminated with `-z`.
    #[must_use]
    pub const fn is_list(self) -> bool {
        !matches!(self, Self::Text | Self::Json)
    }

    /// Whether it selects files to run, so uncertain entries count as hit by default.
    #[must_use]
    pub const fn runs(self) -> bool {
        matches!(self, Self::Paths | Self::Vitest | Self::Jest | Self::Playwright)
    }
}

/// What `--graph` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Graph {
    /// The fenced PR impact diagram.
    Mermaid,
    /// Every kept entry graph for Graphviz.
    Dot,
    /// Every kept entry graph as nodes and edges.
    Json,
}

/// One `--entry` flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntrySpec {
    /// `name=a,b`, unsplit; each path may be a glob.
    Named(String, String),
    /// A bare glob: one entry per matching file, named by its path.
    Glob(String),
}

/// Whether `path` is a glob rather than a literal path.
#[must_use]
pub fn is_glob(path: &str) -> bool {
    path.contains(['*', '?', '[', ']', '{', '}'])
}

#[derive(Debug, Default)]
pub struct Args {
    /// `--entry` flags, in order.
    pub entries: Vec<EntrySpec>,
    pub base: Option<String>,
    pub changed: Option<Vec<Changed>>,
    pub committed: bool,
    /// `--types` or `--no-types`; the last one wins.
    pub types: Option<bool>,
    pub strict: bool,
    /// `--no-strict`: wins over `--strict`, the config and the defaults.
    pub no_strict: bool,
    pub trace: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub no_config: bool,
    pub globals: Vec<String>,
    /// `--input name=glob`, in order.
    pub inputs: Vec<(String, String)>,
    /// `--format`, `--json` or `--names`; the last one wins.
    pub format: Option<Format>,
    /// `-z`: NUL-terminated list items.
    pub null: bool,
    pub graph: Option<Graph>,
    /// `--explain <name>`.
    pub explain: Option<String>,
    /// `--explain-limit`; needs `--explain`.
    pub explain_limit: Option<usize>,
    pub github_output: bool,
    pub github_summary: bool,
    pub exit_code: bool,
    /// The command after `--`, unsubstituted.
    pub command: Option<Vec<OsString>>,
}

impl Args {
    /// What to print.
    #[must_use]
    pub fn format(&self) -> Format {
        self.format.unwrap_or_default()
    }
}

/// Splits `name=value` at the first `=`; the name must not be empty.
fn pair(spec: String, flag: &str) -> Result<(String, String), Error> {
    match spec.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_owned(), value.to_owned())),
        _ => Err(Error::Usage(format!("expected {flag} <name>=<value>, got \"{spec}\""))),
    }
}

/// Parses the arguments after the program name.
///
/// # Errors
///
/// [`Error::Usage`] for unknown flags, missing values, positionals, conflicting outputs, an empty
/// command after `--`, and what only the Node CLI does.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let usage = |error: lexopt::Error| Error::Usage(error.to_string());
    let mut flags: Vec<OsString> = args.into_iter().collect();
    // Like the Node CLI: everything after the first `--` is the command.
    let command = flags.iter().position(|arg| arg == "--").map(|at| {
        let command = flags.split_off(at);
        command.into_iter().skip(1).collect::<Vec<_>>()
    });
    if flags.first().is_some_and(|first| first == "tests") {
        return Err(Error::Usage(
            "affected tests asks Vitest or Jest for the test files, which needs the Node CLI: npx @enekos/affected tests"
                .into(),
        ));
    }
    let mut parser = lexopt::Parser::from_args(flags);
    let mut args = Args { command, ..Args::default() };
    let mut help = false;
    let mut version = false;
    while let Some(arg) = parser.next().map_err(usage)? {
        match arg {
            Short('e') | Long("entry") => {
                let spec = parser.value().map_err(usage)?.string().map_err(usage)?;
                args.entries.push(if !spec.contains('=') && is_glob(&spec) {
                    EntrySpec::Glob(spec)
                } else {
                    let (name, paths) = pair(spec, "--entry")?;
                    EntrySpec::Named(name, paths)
                });
            }
            Short('b') | Long("base") => args.base = Some(parser.value().map_err(usage)?.string().map_err(usage)?),
            Short('c') | Long("changed") => {
                let value = parser.value().map_err(usage)?;
                let changed = if value == "-" { Changed::Stdin } else { Changed::Path(value.into()) };
                args.changed.get_or_insert_with(Vec::new).push(changed);
            }
            Long("committed") => args.committed = true,
            Long("types") => args.types = Some(true),
            Long("no-types") => args.types = Some(false),
            Long("strict") => args.strict = true,
            Long("no-strict") => args.no_strict = true,
            Long("trace") => args.trace = Some(parser.value().map_err(usage)?.into()),
            Long("config") => args.config = Some(parser.value().map_err(usage)?.into()),
            Long("no-config") => args.no_config = true,
            Short('g') | Long("global") => args.globals.push(parser.value().map_err(usage)?.string().map_err(usage)?),
            Short('i') | Long("input") => {
                args.inputs.push(pair(parser.value().map_err(usage)?.string().map_err(usage)?, "--input")?);
            }
            Long("graph") => {
                args.graph = Some(match parser.value().map_err(usage)?.string().map_err(usage)?.as_str() {
                    "mermaid" => Graph::Mermaid,
                    "dot" => Graph::Dot,
                    "json" => Graph::Json,
                    _ => return Err(Error::Usage("expected --graph mermaid, dot or json".into())),
                });
            }
            Long("explain") => args.explain = Some(parser.value().map_err(usage)?.string().map_err(usage)?),
            Long("explain-limit") => {
                let value = parser.value().map_err(usage)?.string().map_err(usage)?;
                args.explain_limit = Some(value.parse().ok().filter(|limit| *limit > 0).ok_or_else(|| {
                    Error::Usage(format!("expected --explain-limit <positive number>, got \"{value}\""))
                })?);
            }
            Short('f') | Long("format") => {
                let name = parser.value().map_err(usage)?.string().map_err(usage)?;
                args.format =
                    Some(Format::parse(&name).ok_or_else(|| Error::Usage(format!("unknown --format \"{name}\"")))?);
            }
            Long("json") => args.format = Some(Format::Json),
            Long("names") => args.format = Some(Format::Names),
            Short('z') | Long("null") => args.null = true,
            Long("github-output") => args.github_output = true,
            Long("github-summary") => args.github_summary = true,
            Long("exit-code") => args.exit_code = true,
            Short('h') | Long("help") => help = true,
            Short('V') | Long("version") => version = true,
            Long(flag @ ("shadow-out" | "compare-shadow" | "results")) => {
                return Err(Error::Usage(format!("--{flag} is only in the Node CLI (npx @enekos/affected)")));
            }
            _ => return Err(usage(arg.unexpected())),
        }
    }
    if args.graph.is_some() && (args.format.is_some() || args.command.is_some() || args.explain.is_some()) {
        return Err(Error::Usage(
            "--graph cannot be combined with other output formats, --explain or a command".into(),
        ));
    }
    if args.explain.is_some() && (args.command.is_some() || args.format().is_list()) {
        return Err(Error::Usage("--explain prints text or JSON and cannot be combined with a command".into()));
    }
    if args.explain_limit.is_some() && args.explain.is_none() {
        return Err(Error::Usage("--explain-limit needs --explain <name>".into()));
    }
    if args.null && (args.graph.is_some() || !args.format().is_list()) {
        return Err(Error::Usage("-z needs a list format: names, paths, vitest, jest, playwright".into()));
    }
    match &args.command {
        Some(command) if command.is_empty() => return Err(Error::Usage("missing command after --".into())),
        Some(_) if args.exit_code || args.format.is_some() || args.null => {
            return Err(Error::Usage("a command after -- cannot be combined with output flags".into()));
        }
        _ => {}
    }
    Ok(if help {
        Command::Help
    } else if version {
        Command::Version
    } else {
        Command::Run(Box::new(args))
    })
}

#[cfg(test)]
mod tests {
    use super::{Args, Changed, Command, EntrySpec, Format, Graph, parse};
    use crate::Error;

    fn run(args: &[&str]) -> Result<Args, Error> {
        match parse(args.iter().map(Into::into))? {
            Command::Run(args) => Ok(*args),
            other => panic!("expected a run, got {other:?}"),
        }
    }

    #[test]
    fn short_long_and_inline_values() {
        let args = run(&["-e", "a=x.ts,y.ts", "--entry=b=t.json", "-btrunk", "-c", "-", "--changed", "z.ts"]).unwrap();
        assert_eq!(
            args.entries,
            [EntrySpec::Named("a".into(), "x.ts,y.ts".into()), EntrySpec::Named("b".into(), "t.json".into())]
        );
        let globs = run(&["-e", "src/**/*.test.ts", "-e", "x=src/*.ts"]).unwrap();
        assert_eq!(
            globs.entries,
            [EntrySpec::Glob("src/**/*.test.ts".into()), EntrySpec::Named("x".into(), "src/*.ts".into())]
        );
        assert_eq!(args.base.as_deref(), Some("trunk"));
        assert_eq!(args.changed, Some(vec![Changed::Stdin, Changed::Path("z.ts".into())]));
    }

    #[test]
    fn the_last_types_flag_wins() {
        assert_eq!(run(&["--no-types"]).unwrap().types, Some(false));
        assert_eq!(run(&["--no-types", "--types"]).unwrap().types, Some(true));
        assert_eq!(run(&[]).unwrap().types, None);
    }

    #[test]
    fn bad_input_is_a_usage_error() {
        for args in [
            &["--entry", "=x"][..],
            &["-e", "x"],
            &["--nope"],
            &["stray"],
            &["-e"],
            &["--shadow-out", "p.json"],
            &["tests"],
            &["-f", "yaml"],
            &["-z"],
            &["--json", "-z"],
            &["--"],
            &["--names", "--", "echo"],
            &["--graph", "mermaid", "--", "echo"],
            &["--graph", "svg"],
            &["--graph", "dot", "--explain", "a"],
            &["--explain", "a", "--names"],
            &["--explain", "a", "--", "echo"],
            &["--explain-limit", "3"],
            &["--explain", "a", "--explain-limit", "0"],
        ] {
            assert!(matches!(run(args), Err(Error::Usage(_))), "{args:?}");
        }
    }

    #[test]
    fn formats_strictness_and_the_command() {
        let args = run(&["--json", "-f", "paths", "-z", "--no-strict", "--no-config", "--github-summary"]).unwrap();
        assert_eq!(args.format(), Format::Paths, "the last format flag wins");
        assert!(args.null && args.no_strict && args.no_config && args.github_summary);
        assert_eq!(run(&[]).unwrap().format(), Format::Text);

        let args = run(&["-e", "a=x.ts", "--", "vitest", "run", "--", "{files}"]).unwrap();
        assert_eq!(args.entries.len(), 1);
        let command = args.command.unwrap();
        assert_eq!(command, ["vitest", "run", "--", "{files}"], "only the first -- splits");
        assert_eq!(run(&["-e", "a=x.ts"]).unwrap().command, None);
    }

    #[test]
    fn graph_formats_and_explain() {
        assert_eq!(run(&["--graph", "dot"]).unwrap().graph, Some(Graph::Dot));
        assert_eq!(run(&["--graph=json"]).unwrap().graph, Some(Graph::Json));
        let args = run(&["--explain", "web", "--explain-limit", "5", "--json"]).unwrap();
        assert_eq!((args.explain.as_deref(), args.explain_limit), (Some("web"), Some(5)));
    }

    #[test]
    fn help_wins_over_everything_else() {
        assert!(matches!(parse(["-V".into(), "--help".into()]), Ok(Command::Help)));
    }
}
