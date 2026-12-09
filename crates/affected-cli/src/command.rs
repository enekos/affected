//! The command after `--`: placeholder substitution and finding the program to start.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

const FILES: &str = "{files}";
const NAMES: &str = "{names}";

/// `command` with `{files}` and `{names}` replaced; the files go last when neither appears. An
/// argument that only contains a placeholder, such as `--include={files}`, repeats once per item.
/// `files` is `None` when nothing should be appended, as the Node CLI's `affected tests` does.
#[must_use]
pub fn substitute(command: &[OsString], files: Option<&[String]>, names: &[String]) -> Vec<OsString> {
    let text = |arg: &OsStr| arg.to_str().map(str::to_owned);
    let holds = |arg: &OsString, placeholder: &str| text(arg).is_some_and(|arg| arg.contains(placeholder));
    let placeholder = command.iter().any(|arg| holds(arg, FILES) || holds(arg, NAMES));
    let repeat = |arg: &str, placeholder: &str, items: &[String]| -> Vec<OsString> {
        items.iter().map(|item| OsString::from(arg.replace(placeholder, item))).collect()
    };
    let mut out: Vec<OsString> = Vec::with_capacity(command.len());
    for arg in command {
        match text(arg) {
            Some(arg) if arg.contains(FILES) => out.extend(repeat(&arg, FILES, files.unwrap_or_default())),
            Some(arg) if arg.contains(NAMES) => out.extend(repeat(&arg, NAMES, names)),
            _ => out.push(arg.clone()),
        }
    }
    if let (false, Some(files)) = (placeholder, files) {
        out.extend(files.iter().map(OsString::from));
    }
    out
}

/// The file Windows starts for `program`: with no directory or extension, the first `PATH`
/// directory holding it with a `PATHEXT` extension, so `pnpm` finds `pnpm.cmd`, which
/// [`std::process::Command`] then quotes for cmd.exe. Elsewhere, or when nothing matches, `program`
/// itself. The working directory is not searched.
#[must_use]
pub fn resolve_program(
    program: &OsStr,
    windows: bool,
    var: &dyn Fn(&str) -> Option<OsString>,
    exists: &dyn Fn(&Path) -> bool,
) -> PathBuf {
    let path = Path::new(program);
    if !windows || path.extension().is_some() || path.components().count() != 1 {
        return path.to_path_buf();
    }
    let extensions = var("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let extensions: Vec<&str> =
        extensions.to_str().unwrap_or_default().split(';').filter(|ext| !ext.is_empty()).collect();
    let dirs = var("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&dirs) {
        for ext in &extensions {
            let mut name = program.to_os_string();
            name.push(ext);
            let candidate = dir.join(name);
            if exists(&candidate) {
                return candidate;
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{resolve_program, substitute};

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn placeholders_expand_in_place_and_files_go_last_without_one() {
        let files = strings(&["a.ts", "b c.ts"]);
        let names = strings(&["x"]);
        assert_eq!(
            substitute(&os(&["run", "{files}", "-v"]), Some(&files), &names),
            os(&["run", "a.ts", "b c.ts", "-v"])
        );
        assert_eq!(substitute(&os(&["run"]), Some(&files), &names), os(&["run", "a.ts", "b c.ts"]));
        assert_eq!(substitute(&os(&["run", "{names}"]), Some(&files), &names), os(&["run", "x"]));
        assert_eq!(
            substitute(&os(&["--f={files}", "-n"]), Some(&files), &names),
            os(&["--f=a.ts", "--f=b c.ts", "-n"])
        );
        assert_eq!(substitute(&os(&["run", "--f={files}"]), None, &names), os(&["run"]));
        assert_eq!(substitute(&os(&["run"]), None, &names), os(&["run"]));
    }

    #[test]
    fn windows_finds_cmd_shims_on_path() {
        let path = std::env::join_paths([PathBuf::from("bin"), PathBuf::from("node")]).unwrap_or_default();
        let var = move |name: &str| match name {
            "PATH" => Some(path.clone()),
            "PATHEXT" => Some(".EXE;.CMD".into()),
            _ => None,
        };
        let exists = |candidate: &Path| candidate == Path::new("node").join("pnpm.CMD");
        assert_eq!(resolve_program("pnpm".as_ref(), true, &var, &exists), Path::new("node").join("pnpm.CMD"));
        assert_eq!(resolve_program("pnpm".as_ref(), false, &var, &exists), PathBuf::from("pnpm"));
        assert_eq!(resolve_program("pnpm.exe".as_ref(), true, &var, &exists), PathBuf::from("pnpm.exe"));
        assert_eq!(resolve_program("git".as_ref(), true, &var, &exists), PathBuf::from("git"));
    }
}
