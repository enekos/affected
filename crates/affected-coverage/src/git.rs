//! The little of git that coverage needs: which files exist and which lines changed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use rustc_hash::FxHashMap;

use crate::Error;

#[derive(Debug)]
pub(crate) struct Git {
    pub root: PathBuf,
}

/// Changed line ranges in a file as it is now: 1-based, inclusive.
pub(crate) type Changes = FxHashMap<String, Vec<(u32, u32)>>;

impl Git {
    /// `None` outside a repository or without git.
    pub(crate) fn discover(cwd: &Path) -> Option<Self> {
        let root = run(cwd, &["rev-parse", "--show-toplevel"]).ok()?;
        let root = dunce::canonicalize(root.trim_end_matches(['\n', '\r'])).ok()?;
        Some(Self { root })
    }

    /// Tracked files and untracked ones git does not ignore, relative to the root.
    pub(crate) fn files(&self) -> Result<Vec<String>, Error> {
        let listed = run(&self.root, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"])?;
        Ok(listed.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect())
    }

    /// Lines added or modified since `base` forked: up to the working tree, or to `HEAD` when
    /// `committed`.
    pub(crate) fn changes(&self, base: &str, committed: bool) -> Result<Changes, Error> {
        let fork = run(&self.root, &["merge-base", base, "HEAD"])
            .or_else(|_| run(&self.root, &["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")]))
            .map_err(|_| Error::Git(format!("cannot find base '{base}'")))?;
        let fork = fork.trim();
        let mut arguments =
            vec!["-c", "core.quotePath=false", "diff", "-U0", "--no-ext-diff", "--no-color", "--no-textconv"];
        arguments.extend(["--src-prefix=a/", "--dst-prefix=b/", "--find-renames", "--diff-filter=ACMR", fork]);
        if committed {
            arguments.push("HEAD");
        }
        arguments.push("--");
        let mut changes = hunks(&run(&self.root, &arguments)?);
        if !committed {
            let untracked = run(&self.root, &["ls-files", "-z", "--others", "--exclude-standard"])?;
            for file in untracked.split('\0').filter(|file| !file.is_empty()) {
                changes.insert(file.to_owned(), vec![(1, u32::MAX)]);
            }
        }
        Ok(changes)
    }

    /// Which of `files`, each with the time its coverage was recorded, git knows to have changed
    /// since: they differ from `HEAD`, are untracked, or differ between `HEAD` as it is and as it
    /// was when they were recorded, which the reflog tells. That last one catches a commit, a
    /// checkout of an older commit and a pull alike. A file's own modification time is not enough:
    /// a checkout rewrites files it does not change. Without a reflog entry from before the
    /// recording nothing vouches for a file, and it counts as changed.
    pub(crate) fn edited(&self, files: &[(&str, SystemTime)]) -> Vec<String> {
        let mut edited: Vec<String> = Vec::new();
        // Chunked: a command line only holds so many paths.
        for chunk in files.chunks(CHUNK) {
            let paths = chunk.iter().map(|file| file.0);
            let dirty: Vec<&str> =
                ["diff", "--name-only", "-z", "HEAD", "--"].into_iter().chain(paths.clone()).collect();
            let untracked = ["ls-files", "-z", "--others", "--exclude-standard", "--"].into_iter().chain(paths);
            match (run(&self.root, &dirty), run(&self.root, &untracked.collect::<Vec<_>>())) {
                (Ok(dirty), Ok(untracked)) => {
                    edited.extend(dirty.split('\0').chain(untracked.split('\0')).map(str::to_owned));
                }
                // No `HEAD` to compare with: nothing vouches for the files.
                _ => edited.extend(chunk.iter().map(|file| file.0.to_owned())),
            }
        }
        let moves = self.head_moves();
        let mut by_head: FxHashMap<Option<&str>, Vec<&str>> = FxHashMap::default();
        for (file, recorded) in files {
            // Reflog times are whole seconds: a move in the second of the recording counts as before it.
            let recorded = seconds(*recorded);
            let then = moves.iter().find(|(at, _)| *at <= recorded).map(|(_, head)| head.as_str());
            by_head.entry(then).or_default().push(file);
        }
        for (then, files) in by_head {
            let Some(then) = then else {
                edited.extend(files.iter().map(|file| (*file).to_owned()));
                continue;
            };
            for chunk in files.chunks(CHUNK) {
                let moved: Vec<&str> = ["diff", "--name-only", "-z", then, "HEAD", "--"]
                    .into_iter()
                    .chain(chunk.iter().copied())
                    .collect();
                match run(&self.root, &moved) {
                    Ok(moved) => edited.extend(moved.split('\0').map(str::to_owned)),
                    // The commit is gone: nothing vouches for the files.
                    Err(_) => edited.extend(chunk.iter().map(|file| (*file).to_owned())),
                }
            }
        }
        edited.retain(|file| !file.is_empty());
        edited.sort_unstable();
        edited.dedup();
        edited
    }

    /// Where `HEAD` pointed after each move the reflog keeps, newest first, with the move's time.
    fn head_moves(&self) -> Vec<(u64, String)> {
        let log = run(&self.root, &["reflog", "show", "--date=unix", "--format=%H %gd", "HEAD", "--"]);
        log.unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (head, selector) = line.split_once(' ')?;
                let at = selector.strip_suffix('}')?.rsplit_once('{')?.1.parse().ok()?;
                Some((at, head.to_owned()))
            })
            .collect()
    }
}

/// Paths per command: a command line only holds so many.
const CHUNK: usize = 200;

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn run(cwd: &Path, arguments: &[&str]) -> Result<String, Error> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|error| Error::Git(format!("cannot run git: {error}")))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git {}: {}", arguments.first().copied().unwrap_or(""), message.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Reads the new-side line ranges out of a zero-context diff.
fn hunks(diff: &str) -> Changes {
    let mut changes = Changes::default();
    let mut file: Option<String> = None;
    // Lines left in the current hunk: a changed line may itself start with `+++ `.
    let mut body = 0_u32;
    for line in diff.lines() {
        if body > 0 && line.starts_with(['+', '-']) {
            body -= 1;
        } else if let Some(path) = line.strip_prefix("+++ ") {
            file = unquote(path).strip_prefix("b/").map(str::to_owned);
        } else if line.starts_with("diff --git ") {
            file = None;
        } else if let (Some(file), Some(hunk)) = (&file, line.strip_prefix("@@ ")) {
            let side = |sign: char| {
                let side = hunk.split(' ').find_map(|part| part.strip_prefix(sign))?;
                let (start, count) = side.split_once(',').unwrap_or((side, "1"));
                Some((start.parse::<u32>().ok()?, count.parse::<u32>().ok()?))
            };
            let (Some((_, removed)), Some((start, count))) = (side('-'), side('+')) else { continue };
            body = removed.saturating_add(count);
            if count > 0 {
                changes.entry(file.clone()).or_default().push((start, start.saturating_add(count - 1)));
            }
        }
    }
    changes
}

/// Undoes git's quoting of a path with quotes, backslashes or control characters.
fn unquote(path: &str) -> String {
    let path = path.trim_end_matches('\t');
    let Some(inner) = path.strip_prefix('"').and_then(|path| path.strip_suffix('"')) else {
        return path.to_owned();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut rest = inner.bytes().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match rest.next() {
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(digit) = rest.next_if(|byte| (b'0'..=b'7').contains(byte)) {
                        value = value * 8 + u32::from(digit - b'0');
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => bytes.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{hunks, unquote};

    #[test]
    fn hunks_give_the_new_side_ranges() {
        let diff = "diff --git a/src/a.ts b/src/a.ts\nindex 1..2 100644\n--- a/src/a.ts\n+++ b/src/a.ts\n\
                    @@ -3 +3,2 @@ function f() {\n-w\n+x\n+++ b/not-a-file\n@@ -9,2 +10,0 @@\n-gone\n-gone\n@@ -20,0 +19 @@\n+z\n\
                    diff --git a/old.ts b/new name.ts\nsimilarity index 90%\nrename from old.ts\nrename to new name.ts\n\
                    --- a/old.ts\n+++ b/new name.ts\t\n@@ -1 +1 @@\n-a\n+b\n\
                    diff --git a/gone.ts b/gone.ts\n--- a/gone.ts\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n";
        let changes = hunks(diff);
        assert_eq!(changes.get("src/a.ts"), Some(&vec![(3, 4), (19, 19)]));
        assert_eq!(changes.get("new name.ts"), Some(&vec![(1, 1)]));
        assert_eq!(changes.len(), 2);
    }

    #[test]
    fn quoted_paths_are_restored() {
        assert_eq!(unquote(r#""b/a\"b\\c\tx\303\251""#), "b/a\"b\\c\tx\u{e9}");
        assert_eq!(unquote("b/plain.ts"), "b/plain.ts");
    }
}
