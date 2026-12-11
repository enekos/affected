use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use affected_cli::command::{resolve_program, substitute};
use affected_cli::{Command, Config, Context, Error, Format, Graph, USAGE, config, render};

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1).peekable();
    if arguments.peek().is_some_and(|first| first == "coverage") {
        return coverage(arguments.skip(1));
    }
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(Error::Usage(message)) => {
            eprintln!("affected: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Error::Failed(message)) => {
            eprintln!("affected: {message}");
            ExitCode::from(2)
        }
    }
}

/// `affected coverage …`: its own arguments, its own usage.
fn coverage(arguments: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let var = |name: &str| std::env::var(name).ok();
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(error) => {
            eprintln!("affected coverage: working directory: {error}");
            return ExitCode::from(2);
        }
    };
    let here = cwd.clone();
    let base = || affected_cli::detect_base(var, &here);
    let outcome = affected_coverage::cli::main(arguments, &affected_coverage::cli::Env { cwd, var: &var, base: &base });
    eprint!("{}", outcome.stderr);
    match print(&outcome.stdout) {
        Ok(()) => ExitCode::from(outcome.code),
        Err(_) => ExitCode::from(2),
    }
}

fn run() -> Result<u8, Error> {
    let args = match affected_cli::args::parse(std::env::args_os().skip(1))? {
        Command::Help => return print(&format!("{USAGE}\n")).map(|()| 0),
        Command::Version => return print(&format!("affected {}\n", env!("CARGO_PKG_VERSION"))).map(|()| 0),
        Command::Run(args) => *args,
    };
    let cwd = std::env::current_dir().map_err(|error| Error::Failed(format!("working directory: {error}")))?;
    let config =
        if args.no_config { None } else { Config::find(args.config.as_deref(), &cwd).map_err(Error::Failed)? };
    if config.is_none()
        && args.config.is_none()
        && !args.no_config
        && let Some(name) = config::node_only(&cwd)
    {
        eprintln!(
            "affected: ignoring {name}: this binary reads only {}; npx @enekos/affected reads both",
            config::FILE_NAME
        );
    }
    // Checked before the analysis, so a report is never printed and then abandoned.
    let github_output = args.github_output.then(|| github_file("GITHUB_OUTPUT", "--github-output")).transpose()?;
    let github_summary =
        args.github_summary.then(|| github_file("GITHUB_STEP_SUMMARY", "--github-summary")).transpose()?;
    let env = |name: &str| std::env::var(name).ok();
    let mut stdin = || {
        let mut text = String::new();
        io::stdin().lock().read_to_string(&mut text).map(|_| text)
    };
    let options = affected_cli::options(&args, config, Context { cwd, env: &env, stdin: &mut stdin })?;
    let report = match affected_core::analyze(&options) {
        Ok(report) => report,
        Err(error) => {
            let Some(command) = &args.command else { return Err(Error::Failed(error.to_string())) };
            eprintln!("affected: {error}\naffected: running everything");
            if let Some(file) = &github_output {
                append(file, &render::github_output_everything(&options))?;
            }
            let names: Vec<String> = options.entries.iter().map(|(name, _)| name.clone()).collect();
            let files = render::entry_paths(&options, names.iter().map(String::as_str));
            return exec(&substitute(command, Some(&files), &names));
        }
    };

    if let Some(file) = &github_output {
        append(file, &render::github_output(&report, &options))?;
    }
    if let Some(file) = &github_summary {
        let mut summary = render::github_summary(&report, options.base.as_deref());
        if args.graph == Some(Graph::Mermaid) {
            summary = format!("{summary}\n{}\n", report.mermaid());
        }
        append(file, &summary)?;
    }

    if let Some(command) = &args.command {
        let names: Vec<String> = render::hit_names(&report).map(str::to_owned).collect();
        let total = report.entries.len();
        if names.is_empty() {
            let shown: Vec<_> = command.iter().map(|arg| arg.to_string_lossy()).collect();
            eprintln!("affected: none of {total} entries affected; skipping {}", shown.join(" "));
            return Ok(0);
        }
        eprintln!("affected: {} of {total} entries affected", names.len());
        return exec(&substitute(command, Some(&render::selected_paths(&report, &options)), &names));
    }

    let format = args.format();
    let json = |value: &serde_json::Value| {
        serde_json::to_string_pretty(value).map_err(|error| Error::Failed(error.to_string())).map(|text| text + "\n")
    };
    let explanation = args.explain.as_deref().map(|name| {
        let limit = args.explain_limit.unwrap_or(affected_core::DEFAULT_EXPLAIN_LIMIT);
        report.explain(name, limit).ok_or_else(|| Error::Failed(format!("no graph kept for entry \"{name}\"")))
    });
    let output = if let Some(explanation) = explanation {
        let explanation = explanation?;
        if format == Format::Json { json(&explanation.to_json())? } else { explanation.text() + "\n" }
    } else if let Some(graph) = args.graph {
        match graph {
            Graph::Mermaid => report.mermaid() + "\n",
            Graph::Dot => report.dot() + "\n",
            Graph::Json => json(&report.graph().to_json())?,
        }
    } else if args.null {
        render::list(&report, &options, format).into_iter().flat_map(|item| [item, "\0".to_owned()]).collect()
    } else {
        match format {
            Format::Text => render::text(&report) + "\n",
            Format::Json => render::json(&report).map_err(|error| Error::Failed(error.to_string()))? + "\n",
            _ => render::list(&report, &options, format).into_iter().flat_map(|item| [item, "\n".to_owned()]).collect(),
        }
    };
    print(&output)?;
    let any = render::hit_names(&report).next().is_some();
    Ok(if args.exit_code && !any { 1 } else { 0 })
}

/// The file a `--github-*` flag appends to.
fn github_file(variable: &str, flag: &str) -> Result<PathBuf, Error> {
    std::env::var_os(variable)
        .filter(|file| !file.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error::Failed(format!("{flag} needs ${variable}")))
}

fn append(file: &Path, text: &str) -> Result<(), Error> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut out| out.write_all(text.as_bytes()))
        .map_err(|error| Error::Failed(format!("{}: {error}", file.display())))
}

/// Runs the command after `--` without a shell; its exit code becomes ours.
fn exec(command: &[OsString]) -> Result<u8, Error> {
    let Some((program, args)) = command.split_first() else {
        return Err(Error::Usage("missing command after --".into()));
    };
    let var = |name: &str| std::env::var_os(name);
    let file = resolve_program(program, cfg!(windows), &var, &|path| path.is_file());
    let status = std::process::Command::new(&file)
        .args(args)
        .status()
        .map_err(|error| Error::Failed(format!("{}: {error}", program.to_string_lossy())))?;
    Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1))
}

/// Writes to stdout; a closed pipe (`affected … | head`) is not an error.
fn print(text: &str) -> Result<(), Error> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(Error::Failed(format!("stdout: {error}"))),
        _ => Ok(()),
    }
}
