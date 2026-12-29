//! What Git says about the worktrees of a repository.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::git::{git_bytes, try_again};

/// Whether a worktree is the primary checkout or a linked worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeRole {
    Primary,
    Linked,
}

/// Checked-out HEAD state parsed from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeHead {
    Branch(String),
    Detached,
    Bare,
}

/// Parsed entry from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub role: WorktreeRole,
    pub head: WorktreeHead,
    pub is_locked: bool,
    pub is_prunable: bool,
}

impl WorktreeEntry {
    pub fn branch_name(&self) -> Option<&str> {
        match &self.head {
            WorktreeHead::Branch(name) => Some(name.as_str()),
            WorktreeHead::Detached | WorktreeHead::Bare => None,
        }
    }
}

/// Lists the worktrees that Git has registered, the primary checkout first. `global` are options for
/// Git itself.
///
/// Git reads its notes about every checkout for this. It stops if one is still empty, or if the lock
/// that a new checkout has until it is complete disappears just then. So creating one can make this
/// fail in the whole repository, and the next try succeeds. The message can be translated, so any
/// failure gets another try.
// @spec WCTL-LEASE-008
pub fn list_worktrees(cwd: &Path, global: &[&str]) -> Result<Vec<WorktreeEntry>> {
    let args = [global, &["worktree", "list", "--porcelain", "-z"]].concat();
    let listed = String::from_utf8(try_again(|| git_bytes(Some(cwd), &args), || true)?)
        .context("git worktree list output is not valid UTF-8")?;
    parse_worktree_list_porcelain(&listed)
}

/// Returns the primary checkout, from which older ledgers count relative paths.
pub fn primary(worktrees: &[WorktreeEntry]) -> Option<&Path> {
    let mut entries = worktrees.iter();
    let primary = entries.find(|entry| entry.role == WorktreeRole::Primary)?;
    Some(&primary.path)
}

/// Returns `true` if both paths lead to the same place. Paths that do not exist are compared as text.
pub fn same_path(left: &Path, right: &Path) -> bool {
    ResolvedPath::of(left).is(right)
}

/// A path that is compared with many others, looked up on the disk only once.
pub struct ResolvedPath<'a> {
    path: &'a Path,
    resolved: Option<PathBuf>,
}

impl<'a> ResolvedPath<'a> {
    pub fn of(path: &'a Path) -> Self {
        Self {
            path,
            resolved: fs::canonicalize(path).ok(),
        }
    }

    /// Compares like [`same_path`].
    pub fn is(&self, other: &Path) -> bool {
        match (&self.resolved, fs::canonicalize(other)) {
            (Some(resolved), Ok(other)) => *resolved == other,
            _ => self.path == other,
        }
    }
}

fn parse_worktree_list_porcelain(stdout: &str) -> Result<Vec<WorktreeEntry>> {
    let mut entries = Vec::new();
    for record in stdout.split("\0\0") {
        if record.is_empty() {
            continue;
        }
        let role = if entries.is_empty() {
            WorktreeRole::Primary
        } else {
            WorktreeRole::Linked
        };
        entries.push(parse_single_worktree_record(record, role)?);
    }
    Ok(entries)
}

fn parse_single_worktree_record(record: &str, role: WorktreeRole) -> Result<WorktreeEntry> {
    let mut path: Option<PathBuf> = None;
    let mut head = WorktreeHead::Detached;
    let mut is_locked = false;
    let mut is_prunable = false;

    for field in record.split('\0') {
        if field.is_empty() {
            continue;
        }
        if let Some(raw_path) = field.strip_prefix("worktree ") {
            path = Some(PathBuf::from(raw_path));
        } else if let Some(local_branch) = field.strip_prefix("branch refs/heads/") {
            head = WorktreeHead::Branch(local_branch.to_owned());
        } else if field == "bare" {
            head = WorktreeHead::Bare;
        } else if field == "detached" {
            head = WorktreeHead::Detached;
        } else if field == "locked" || field.starts_with("locked ") {
            is_locked = true;
        } else if field == "prunable" || field.starts_with("prunable ") {
            is_prunable = true;
        }
    }

    let path = path.context("worktree porcelain record missing `worktree` path")?;
    Ok(WorktreeEntry {
        path,
        role,
        head,
        is_locked,
        is_prunable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-GC-002
    #[test]
    fn parses_worktree_porcelain_records() -> Result<()> {
        let raw = concat!(
            "worktree /repo\0HEAD 1111\0branch refs/heads/main\0\0",
            "worktree /wt-a\0HEAD 2222\0branch refs/heads/task/t-001\0\0",
            "worktree /wt-b\0HEAD 3333\0detached\0locked busy\0\0",
            "worktree /wt-c\0HEAD 4444\0branch refs/heads/task/t-002\0prunable gitdir missing\0\0",
        );
        let parsed = parse_worktree_list_porcelain(raw)?;
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].role, WorktreeRole::Primary);
        assert_eq!(parsed[0].branch_name(), Some("main"));
        assert_eq!(parsed[1].role, WorktreeRole::Linked);
        assert_eq!(parsed[1].branch_name(), Some("task/t-001"));
        assert_eq!(parsed[2].head, WorktreeHead::Detached);
        assert!(parsed[2].is_locked);
        assert!(parsed[3].is_prunable);
        Ok(())
    }
}
