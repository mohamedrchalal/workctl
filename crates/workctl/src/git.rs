//! Minimal Git, filesystem, and process helpers isolated to `workctl`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};

use anyhow::{Context, Result, bail};

use crate::command;
use crate::scope::normalize_path;

/// Runs Git and preserves its exit status for commands with meaningful nonzero codes.
pub fn git_output(cwd: Option<&Path>, args: &[&str]) -> Result<Output> {
    command::at(cwd, "git")
        .args(args)
        .output()
        .with_context(|| format!("failed to execute git {}", args.join(" ")))
}

/// Returns trimmed stdout on success and preserves Git's diagnostic on failure.
pub fn checked_git_output(output: &Output, args: &[&str]) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            output.status.code(),
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs `git` with `args` and returns trimmed stdout.
pub fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<String> {
    checked_git_output(&git_output(cwd, args)?, args)
}

/// Supplies a batch of commands to Git's stdin and returns its final status.
pub fn run_git_input(root: &Path, args: &[&str], input: &[u8]) -> Result<()> {
    let mut child = command::at(Some(root), "git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .context("missing Git stdin")?
        .write_all(input);
    checked_git_output(&child.wait_with_output()?, args)?;
    sent.context("writing Git transaction")
}

/// Returns the absolute `<git-common-dir>` shared across all worktrees.
pub fn git_common_dir() -> Result<PathBuf> {
    let raw = run_git(
        None,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(raw))
}

/// Returns the current worktree root directory.
pub fn repo_root() -> Result<PathBuf> {
    let raw = run_git(None, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(raw))
}

/// Returns the current Git branch name (`HEAD` when detached).
pub fn current_branch() -> Result<String> {
    run_git(None, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// Lists staged file paths (or working-tree changed files if `staged` is false), normalized to POSIX slashes.
pub fn changed_files(staged: bool) -> Result<Vec<String>> {
    let args: &[&str] = if staged {
        &["diff", "--cached", "--name-only", "--diff-filter=ACMRD"]
    } else {
        &["diff", "--name-only", "--diff-filter=ACMRD"]
    };
    let output = run_git(None, args)?;
    let files = output
        .lines()
        .map(normalize_path)
        .filter(|line| !line.is_empty())
        .collect();
    Ok(files)
}

/// Creates or reuses a sibling Git worktree on `branch`.
pub fn provision_worktree(repo_root: &Path, branch: &str, worktree_path: &Path) -> Result<()> {
    if worktree_path.exists() {
        return Ok(());
    }
    let wt_str = worktree_path
        .to_str()
        .context("worktree path is not valid UTF-8")?;
    let branch_exists = run_git(Some(repo_root), &["rev-parse", "--verify", branch]).is_ok();
    if branch_exists {
        run_git(Some(repo_root), &["worktree", "add", wt_str, branch])?;
    } else {
        let base_ref = if run_git(Some(repo_root), &["rev-parse", "--verify", "main"]).is_ok() {
            "main"
        } else {
            "HEAD"
        };
        run_git(
            Some(repo_root),
            &["worktree", "add", "-b", branch, wt_str, base_ref],
        )?;
    }
    Ok(())
}

/// Reads a UTF-8 file from disk.
#[expect(
    clippy::disallowed_methods,
    reason = "workctl reads lease files and spec/source files directly"
)]
pub fn read_text_file(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))
}

/// Writes UTF-8 text to disk, creating parent directories as needed.
#[expect(
    clippy::disallowed_methods,
    reason = "workctl writes .worktree-lease.json directly"
)]
pub fn write_text_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

/// Runs a visible child process in an optional worktree with explicit environment overrides.
pub fn spawn_inherited_with_env(
    cwd: Option<&Path>,
    program: &str,
    args: &[String],
    envs: &[(&str, &OsStr)],
) -> Result<ExitStatus> {
    let mut cmd = command::at(cwd, program);
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.status()
        .with_context(|| format!("failed to launch `{program}`"))
}

/// Recursively collects files under `root` whose filename ends with `suffix`, sorted deterministically.
pub fn collect_files_with_suffix(root: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    let mut found = BTreeSet::new();
    if root.exists() {
        walk_dir(root, suffix, &mut found)?;
    }
    Ok(found.into_iter().collect())
}

fn walk_dir(dir: &Path, suffix: &str, found: &mut BTreeSet<PathBuf>) -> Result<()> {
    let entries =
        fs::read_dir(dir).with_context(|| format!("failed to read directory {}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if path.is_dir() {
            if name == ".git" || name == "target" {
                continue;
            }
            walk_dir(&path, suffix, found)?;
        } else if name.ends_with(suffix) {
            found.insert(path);
        }
    }
    Ok(())
}
