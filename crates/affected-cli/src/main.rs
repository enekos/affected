use std::io::{self, Read, Write};
use std::process::ExitCode;

use affected_cli::{Command, Config, Context, Error, USAGE, render};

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
        Command::Run(args) => args,
    };
    let cwd = std::env::current_dir().map_err(|error| Error::Failed(format!("working directory: {error}")))?;
    let config = Config::find(args.config.as_deref(), &cwd).map_err(Error::Failed)?;
    let env = |name: &str| std::env::var(name).ok();
    let mut stdin = || {
        let mut text = String::new();
        io::stdin().lock().read_to_string(&mut text).map(|_| text)
    };
    let options = affected_cli::options(&args, config, Context { cwd, env: &env, stdin: &mut stdin })?;
    let report = affected_core::analyze(&options).map_err(|error| Error::Failed(error.to_string()))?;

    let output = if args.mermaid {
        report.mermaid() + "\n"
    } else if args.json {
        render::json(&report).map_err(|error| Error::Failed(error.to_string()))? + "\n"
    } else if args.names {
        render::hit_names(&report).flat_map(|name| [name, "\n"]).collect()
    } else {
        render::text(&report) + "\n"
    };
    print(&output)?;

    if args.github_output {
        let file = std::env::var_os("GITHUB_OUTPUT")
            .filter(|file| !file.is_empty())
            .ok_or_else(|| Error::Usage("--github-output needs $GITHUB_OUTPUT".into()))?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .and_then(|mut out| out.write_all(render::github_output(&report, &options).as_bytes()))
            .map_err(|error| Error::Failed(format!("{}: {error}", file.to_string_lossy())))?;
    }
    let any = render::hit_names(&report).next().is_some();
    Ok(if args.exit_code && !any { 1 } else { 0 })
}

/// Writes to stdout; a closed pipe (`affected … | head`) is not an error.
fn print(text: &str) -> Result<(), Error> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(Error::Failed(format!("stdout: {error}"))),
        _ => Ok(()),
    }
}
