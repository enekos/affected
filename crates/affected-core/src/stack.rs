//! The branch a stacked pull request is reviewed against, from `gh stack`'s own record.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// The ref below the checked-out branch when `gh stack` tracks it, else `None`.
///
/// `gh stack` keeps its stacks in `<git common dir>/gh-stack`, trunk first. The layer below
/// is the local branch when it exists, else its `origin/` copy. A layer gone from both was
/// merged and deleted, so the search moves one further down, ending at `origin/<trunk>`.
#[must_use]
pub fn stack_parent(cwd: &Path) -> Option<String> {
    let common = git(cwd, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let branch = git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let record: Value = serde_json::from_slice(&std::fs::read(Path::new(&common).join("gh-stack")).ok()?).ok()?;
    let (trunk, below) = record.get("stacks")?.as_array()?.iter().find_map(|stack| {
        let layers: Vec<&str> = stack.get("branches")?.as_array()?.iter().filter_map(name).collect();
        let at = layers.iter().position(|layer| *layer == branch)?;
        Some((name(stack.get("trunk")?)?, layers.get(..at)?.to_vec()))
    })?;
    Some(below.iter().rev().find_map(|layer| existing(cwd, layer)).unwrap_or_else(|| format!("origin/{trunk}")))
}

/// `branch` when it exists locally, else `origin/<branch>` when that does.
fn existing(cwd: &Path, branch: &str) -> Option<String> {
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/origin/{branch}");
    if git(cwd, &["rev-parse", "--verify", "--quiet", &local]).is_some() {
        Some(branch.to_owned())
    } else {
        git(cwd, &["rev-parse", "--verify", "--quiet", &remote]).map(|_| format!("origin/{branch}"))
    }
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn name(value: &Value) -> Option<&str> {
    value.get("branch").and_then(Value::as_str)
}
