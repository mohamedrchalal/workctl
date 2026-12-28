//! Proves that a folder is a checkout that this repository registered there.
//!
//! Git goes on listing a worktree whose folder was deleted when something else with a `.git` appears
//! in its place, such as the checkout of another clone with the same `worktree_path`. Every Git
//! command in that folder then answers for the other repository. These functions therefore only read
//! files, and they come before any Git command in the folder.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// Returns the Git directory of the linked worktree at `path`, or why it is not one of the
/// repository with `common_dir`. Both must name each other, as Git also requires for a removal.
// @spec WCTL-GC-004, WCTL-GC-006
pub fn own_git_dir(path: &Path, common_dir: &Path) -> Result<PathBuf> {
    let link = path.join(".git");
    let kind = fs::symlink_metadata(&link).context("cannot be read completely: `.git`")?;
    ensure!(!kind.is_dir(), "belongs to another repository");
    ensure!(kind.is_file(), "is not an ordinary worktree folder");
    let text = fs::read_to_string(&link).context("cannot be read completely: `.git`")?;
    let target = text
        .strip_prefix("gitdir: ")
        .context("is not an ordinary worktree folder")?
        .trim_end_matches(['\r', '\n']);
    let unknown = || format!("cannot be identified: `.git` names `{target}`");
    let git_dir = fs::canonicalize(path.join(target)).with_context(unknown)?;
    // Without this folder there is no linked worktree here at all.
    let ours = fs::canonicalize(common_dir.join("worktrees")).with_context(unknown)?;
    ensure!(
        git_dir.parent() == Some(ours.as_path()),
        "belongs to another repository: `.git` names `{target}`"
    );
    // A copied or renamed folder still names the Git directory of the original.
    let back = fs::read_to_string(git_dir.join("gitdir")).with_context(unknown)?;
    let back = fs::canonicalize(git_dir.join(back.trim_end_matches(['\r', '\n'])));
    let link = fs::canonicalize(&link).context("cannot be read completely: `.git`")?;
    ensure!(
        back.is_ok_and(|back| back == link),
        "is not the checkout that Git registered: `.git` names `{target}`"
    );
    Ok(git_dir)
}

/// Returns `true` if Git commands in the checkout at `path` act on the repository with `common_dir`.
pub fn is_ours(path: &Path, common_dir: &Path) -> bool {
    let git_dir = fs::canonicalize(path.join(".git"));
    let is_primary = git_dir
        .and_then(|git_dir| Ok(git_dir == fs::canonicalize(common_dir)?))
        .unwrap_or(false);
    is_primary || own_git_dir(path, common_dir).is_ok()
}
