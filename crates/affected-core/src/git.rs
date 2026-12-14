use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use crate::Error;

/// Upper bound for one blob read through `cat-file`; larger files are not source code.
const MAX_BLOB_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Git {
    root: PathBuf,
}

pub(crate) struct TreeBlob {
    pub path: PathBuf,
    pub oid: Box<str>,
    pub link: bool,
    /// A submodule pointer: `oid` names a commit of another repository, not a blob.
    pub gitlink: bool,
}

impl Git {
    /// The repository containing `cwd`, or `None` outside a work tree.
    pub(crate) fn discover(cwd: &Path) -> Option<Self> {
        let output = Command::new("git").arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let root = String::from_utf8(output.stdout).ok()?;
        let root = dunce::canonicalize(root.trim_end()).ok()?;
        Some(Self { root })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .output()
            .map_err(|source| Error::Io { path: PathBuf::from("git"), source })?;
        if !output.status.success() {
            return Err(Error::Git {
                command: args.join(" "),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        Ok(output.stdout)
    }

    fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
        bytes.split(|byte| *byte == 0).filter(|part| !part.is_empty())
    }

    /// The NUL-separated paths git prints, each joined to the repository root.
    fn paths(&self, bytes: &[u8]) -> Result<Vec<PathBuf>, Error> {
        Self::records(bytes).map(|record| path_of(record).map(|path| self.root.join(path))).collect()
    }

    /// The commit both `base` and `HEAD` descend from: the point a branch forked.
    pub(crate) fn merge_base(&self, base: &str) -> Result<String, Error> {
        match self.run(&["merge-base", base, "HEAD"]) {
            Ok(output) => Ok(String::from_utf8_lossy(&output).trim().to_owned()),
            Err(error) => {
                let shallow =
                    self.run(&["rev-parse", "--is-shallow-repository"]).is_ok_and(|out| out.starts_with(b"true"));
                Err(if shallow { Error::ShallowClone(base.to_owned()) } else { error })
            }
        }
    }

    /// The commit `revision` names.
    pub(crate) fn resolve(&self, revision: &str) -> Result<String, Error> {
        let output = self.run(&["rev-parse", "--verify", "--quiet", &format!("{revision}^{{commit}}")])?;
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    /// Of `since_fork`, the paths that also differ from `base` itself. A path that differs
    /// from the fork point but not from `base` came in with `base`, not with this branch:
    /// a squash-merged lower layer of a stack keeps the old fork point and would otherwise
    /// count every file that layer touched.
    pub(crate) fn still_different(
        &self,
        base: &str,
        fork: &str,
        since_fork: Vec<PathBuf>,
        uncommitted: bool,
    ) -> Result<Vec<PathBuf>, Error> {
        let tip = self.resolve(base)?;
        if tip == fork {
            return Ok(since_fork);
        }
        let since_tip = self.changed_since(&tip, uncommitted)?;
        Ok(since_fork.into_iter().filter(|path| since_tip.binary_search(path).is_ok()).collect())
    }

    /// Paths changed between `commit` and the working tree, plus untracked files.
    pub(crate) fn changed_since(&self, commit: &str, uncommitted: bool) -> Result<Vec<PathBuf>, Error> {
        let mut changed: Vec<PathBuf> = if uncommitted {
            let diff = self.run(&["diff", "--name-only", "--no-renames", "-z", commit, "--"])?;
            let untracked = self.run(&["ls-files", "-z", "--others", "--exclude-standard"])?;
            let mut changed = self.paths(&diff)?;
            changed.extend(self.paths(&untracked)?);
            changed
        } else {
            let diff = self.run(&["diff", "--name-only", "--no-renames", "-z", commit, "HEAD", "--"])?;
            self.paths(&diff)?
        };
        changed.sort();
        changed.dedup();
        Ok(changed)
    }

    /// Tracked and untracked files under `dir` that git does not ignore, as absolute paths.
    pub(crate) fn files(&self, dir: &Path) -> Result<Vec<PathBuf>, Error> {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--full-name", "--", "."])
            .output()
            .map_err(|source| Error::Io { path: PathBuf::from("git"), source })?;
        if !output.status.success() {
            return Err(Error::Git {
                command: "ls-files".to_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        let mut files = self.paths(&output.stdout)?;
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Of `paths`, those `.gitignore` rules exclude; tracked paths never count as ignored.
    pub(crate) fn ignored(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>, Error> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let failed = |source| Error::Io { path: PathBuf::from("git"), source };
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(&path_bytes(path.strip_prefix(&self.root).unwrap_or(path)));
            input.push(0);
        }
        let stdin = child.stdin.take();
        // Written beside the read, so a full stdout pipe cannot stall the write.
        let output = std::thread::scope(|scope| {
            let writer = scope.spawn(move || stdin.map_or(Ok(()), |mut stdin| stdin.write_all(&input)));
            let output = child.wait_with_output();
            let written = writer.join().unwrap_or_else(|_| Err(io::Error::other("stdin writer panicked")));
            output.and_then(|output| written.map(|()| output))
        })
        .map_err(failed)?;
        // `check-ignore` exits 1 when nothing is ignored.
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err(Error::Git {
                command: "check-ignore".to_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        self.paths(&output.stdout)
    }

    /// Every blob and gitlink in `revision` as (repository-relative path, object id).
    pub(crate) fn ls_tree(&self, revision: &str) -> Result<Vec<TreeBlob>, Error> {
        let output = self.run(&["ls-tree", "-r", "-z", "--full-tree", revision])?;
        let mut blobs = Vec::new();
        for record in Self::records(&output) {
            let Some(tab) = record.iter().position(|byte| *byte == b'\t') else { continue };
            let (Some(meta), Some(path)) = (record.get(..tab), record.get(tab + 1..)) else { continue };
            let Ok(meta) = std::str::from_utf8(meta) else { continue };
            let path = path_of(path)?;
            let mut fields = meta.split(' ');
            let (Some(mode), Some(kind), Some(object)) = (fields.next(), fields.next(), fields.next()) else {
                continue;
            };
            if kind == "blob" || kind == "commit" {
                let (link, gitlink) = (mode == "120000", kind == "commit");
                blobs.push(TreeBlob { path: path.into(), oid: object.into(), link, gitlink });
            }
        }
        Ok(blobs)
    }

    /// One `cat-file --batch` slot per parsing thread, so blob reads never queue.
    pub(crate) fn cat_file(&self) -> CatFile {
        let workers = rayon::current_num_threads().max(1);
        CatFile { root: self.root.clone(), pipes: (0..workers).map(|_| Mutex::new(None)).collect() }
    }
}

/// A path as git prints it with `-z`: its raw bytes, which on Unix are the path itself, so a
/// name that is not UTF-8 stays in the diff. Elsewhere git prints UTF-8; anything else fails
/// the analysis rather than dropping a changed file.
#[cfg(unix)]
fn path_of(bytes: &[u8]) -> Result<&Path, Error> {
    use std::os::unix::ffi::OsStrExt;
    Ok(Path::new(std::ffi::OsStr::from_bytes(bytes)))
}

/// A path as git reads it on stdin.
#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().replace('\\', "/").into_bytes()
}

#[cfg(not(unix))]
fn path_of(bytes: &[u8]) -> Result<&Path, Error> {
    std::str::from_utf8(bytes).map(Path::new).map_err(|_| Error::Git {
        command: "diff".to_owned(),
        stderr: format!("path is not UTF-8: {}", String::from_utf8_lossy(bytes)),
    })
}

impl Pipe {
    fn spawn(root: &Path) -> io::Result<Self> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("git cat-file has no pipes"));
        };
        Ok(Self { stdin, stdout: BufReader::new(stdout), child })
    }
}

struct Pipe {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    child: Child,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // kill() fails only when the process already exited; wait() reaps it either way.
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// Long-lived `git cat-file --batch` processes, one per rayon worker, started on first use.
pub(crate) struct CatFile {
    root: PathBuf,
    pipes: Vec<Mutex<Option<Pipe>>>,
}

impl CatFile {
    /// The contents of one object, read through the calling worker's own process.
    pub(crate) fn read(&self, object: &str) -> io::Result<Vec<u8>> {
        let slot = rayon::current_thread_index().unwrap_or(0) % self.pipes.len().max(1);
        let pipe = self.pipes.get(slot).ok_or_else(|| io::Error::other("no cat-file process"))?;
        // Poison only means a reader panicked mid-response; the next read then fails with an error.
        let mut slot = pipe.lock().unwrap_or_else(PoisonError::into_inner);
        let pipe = match &mut *slot {
            Some(pipe) => pipe,
            empty => empty.insert(Pipe::spawn(&self.root)?),
        };
        writeln!(pipe.stdin, "{object}")?;
        pipe.stdin.flush()?;
        let mut header = String::new();
        pipe.stdout.read_line(&mut header)?;
        let size = header
            .trim_end()
            .rsplit(' ')
            .next()
            .and_then(|size| size.parse::<usize>().ok())
            .filter(|size| *size <= MAX_BLOB_BYTES)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("cat-file: {}", header.trim_end())))?;
        let mut contents = vec![0; size];
        pipe.stdout.read_exact(&mut contents)?;
        let mut newline = [0; 1];
        pipe.stdout.read_exact(&mut newline)?;
        Ok(contents)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn paths_that_are_not_utf8_are_kept() -> Result<(), Error> {
        let git = Git { root: PathBuf::from("/repo") };
        let paths = git.paths(b"a.ts\0caf\xe9.ts\0")?;
        assert_eq!(paths.len(), 2);
        assert_eq!(paths.last().map(|path| path.as_os_str().len()), Some("/repo/caf_.ts".len()));
        Ok(())
    }
}
