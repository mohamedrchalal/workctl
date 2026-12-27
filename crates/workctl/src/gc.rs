//! Safe dry-run and apply garbage collection for merged `done` task worktrees.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, TransactionBehavior};

use crate::checkout::{LEASE_FILE, LEASE_TEMP_FILE, status_output};
use crate::db::{
    TaskRecord, append_event, list_tasks, now_epoch_secs, open_db_readonly, open_ledger,
    table_exists,
};
use crate::git::{checked_git_output, git_common_dir, git_output, repo_root, run_git};
use crate::integration;
use crate::output;
use crate::rules::{self, Target};

#[derive(Debug, clap::Args)]
pub struct GcArgs {
    /// Remove eligible worktrees, delete merged local branches, and append `worktree_gc` events.
    #[arg(long, default_value_t = false)]
    apply: bool,
    /// Also collect checkouts that contain ignored files, which are deleted with them.
    #[expect(dead_code, reason = "HARD-GC implements WCTL-GC-005 with it")]
    #[arg(long, default_value_t = false, hide = true)]
    include_ignored: bool,
}

/// Runs `workctl gc-worktrees`.
pub fn run(args: &GcArgs) -> Result<()> {
    output::report(&format_gc_report(&run_gc_worktrees(args.apply)?))
}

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
    pub(crate) fn branch_name(&self) -> Option<&str> {
        match &self.head {
            WorktreeHead::Branch(name) => Some(name.as_str()),
            WorktreeHead::Detached | WorktreeHead::Bare => None,
        }
    }
}

/// Worktree that satisfies every GC safety invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleWorktree {
    pub task_id: String,
    pub fence_token: i64,
    pub branch: String,
    /// Commit of the branch that was found merged.
    pub tip: String,
    pub path: PathBuf,
}

/// Worktree skipped by GC safety checks, with its exact skip reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedWorktree {
    pub branch: Option<String>,
    pub path: PathBuf,
    pub reason: String,
}

/// Structured result of `workctl gc-worktrees [--apply]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub applied: bool,
    pub eligible: Vec<EligibleWorktree>,
    pub removed: Vec<EligibleWorktree>,
    pub skipped: Vec<SkippedWorktree>,
}

struct DbSnapshot {
    tasks_by_branch: BTreeMap<String, TaskRecord>,
    open_leases: BTreeMap<String, (String, String)>,
}

struct EvalContext {
    current_root: PathBuf,
    git_cwd: PathBuf,
    target: Target,
    snapshot: DbSnapshot,
}

/// Evaluates worktrees in dry-run mode or removes eligible merged `done` worktrees with `--apply`.
// @spec WCTL-GC-001, WCTL-GC-002, WCTL-GC-003
fn run_gc_worktrees(apply: bool) -> Result<GcReport> {
    let common_dir = git_common_dir()?;
    let current_root = repo_root()?;
    let worktrees = list_worktrees(&current_root)?;

    let mut rw_conn = if apply { Some(open_ledger()?) } else { None };

    let preview = if apply {
        None
    } else {
        open_db_readonly(&common_dir)?
    };
    let ledger = rw_conn.as_ref().or(preview.as_ref());
    let target = rules::target(ledger)?;
    rules::target_tip(&current_root, &target)?;
    let snapshot = match ledger {
        Some(conn) => load_db_state(conn)?,
        None => DbSnapshot {
            tasks_by_branch: BTreeMap::new(),
            open_leases: BTreeMap::new(),
        },
    };
    let git_cwd = select_git_cwd(&worktrees, &target.branch, &current_root);

    let ctx = EvalContext {
        current_root,
        git_cwd,
        target,
        snapshot,
    };

    let (eligible, skipped) = evaluate_worktrees(&worktrees, &ctx)?;
    if !apply {
        return Ok(GcReport {
            applied: false,
            eligible,
            removed: Vec::new(),
            skipped,
        });
    }

    let conn = rw_conn
        .as_mut()
        .context("missing read-write workctl database connection")?;
    let removed = apply_removals(conn, &ctx, eligible)?;
    Ok(GcReport {
        applied: true,
        eligible: Vec::new(),
        removed,
        skipped,
    })
}

/// Formats a [`GcReport`] for human- and script-readable CLI output.
// @spec WCTL-GC-001, WCTL-GC-003
#[must_use]
fn format_gc_report(report: &GcReport) -> String {
    let mut out = String::new();
    if report.applied {
        for item in &report.removed {
            let _ = writeln!(
                out,
                "REMOVED  | task={} | branch={} | path={}",
                item.task_id,
                item.branch,
                item.path.display()
            );
        }
    } else {
        for item in &report.eligible {
            let _ = writeln!(
                out,
                "ELIGIBLE | task={} | branch={} | path={}",
                item.task_id,
                item.branch,
                item.path.display()
            );
        }
    }
    for item in &report.skipped {
        let _ = writeln!(
            out,
            "SKIPPED  | branch={} | path={} | reason={}",
            item.branch.as_deref().unwrap_or("-"),
            item.path.display(),
            item.reason
        );
    }
    if report.applied {
        let _ = writeln!(
            out,
            "GC complete: {} removed, {} skipped",
            report.removed.len(),
            report.skipped.len()
        );
    } else {
        let _ = writeln!(
            out,
            "Dry-run complete: {} eligible, {} skipped (re-run with --apply to remove eligible worktrees)",
            report.eligible.len(),
            report.skipped.len()
        );
    }
    out
}

fn load_db_state(conn: &Connection) -> Result<DbSnapshot> {
    let mut tasks_by_branch = BTreeMap::new();
    if table_exists(conn, "tasks")? {
        for task in list_tasks(conn)? {
            let default_branch = format!("task/{}", task.id.to_lowercase());
            tasks_by_branch.insert(default_branch, task.clone());
            if let Some(branch) = &task.branch {
                tasks_by_branch.insert(branch.clone(), task);
            }
        }
    }
    let open_leases = integration::open_leases_by_task(conn)?;
    Ok(DbSnapshot {
        tasks_by_branch,
        open_leases,
    })
}

fn select_git_cwd(worktrees: &[WorktreeEntry], target: &str, fallback: &Path) -> PathBuf {
    if let Some(main_wt) = worktrees
        .iter()
        .find(|wt| wt.branch_name() == Some(target) && wt.path.exists())
    {
        return main_wt.path.clone();
    }
    if let Some(primary) = worktrees
        .iter()
        .find(|wt| wt.role == WorktreeRole::Primary && wt.path.exists())
    {
        return primary.path.clone();
    }
    fallback.to_path_buf()
}

fn evaluate_worktrees(
    worktrees: &[WorktreeEntry],
    ctx: &EvalContext,
) -> Result<(Vec<EligibleWorktree>, Vec<SkippedWorktree>)> {
    let mut eligible = Vec::new();
    let mut skipped = Vec::new();
    for wt in worktrees {
        match classify_worktree(wt, ctx)? {
            Ok(item) => eligible.push(item),
            Err(reason) => skipped.push(SkippedWorktree {
                branch: wt.branch_name().map(ToOwned::to_owned),
                path: wt.path.clone(),
                reason,
            }),
        }
    }
    Ok((eligible, skipped))
}

// @spec WCTL-GC-002
fn classify_worktree(
    wt: &WorktreeEntry,
    ctx: &EvalContext,
) -> Result<std::result::Result<EligibleWorktree, String>> {
    let branch = match check_worktree_structure(wt, ctx) {
        Ok(branch) => branch,
        Err(reason) => return Ok(Err(reason)),
    };
    let task = match check_task_and_lease(branch, &ctx.snapshot) {
        Ok(task) => task,
        Err(reason) => return Ok(Err(reason)),
    };
    let tip = match check_git_clean_and_merged(&wt.path, ctx, branch)? {
        Ok(tip) => tip,
        Err(reason) => return Ok(Err(reason)),
    };
    Ok(Ok(EligibleWorktree {
        task_id: task.id.clone(),
        fence_token: task.fence_token,
        branch: branch.to_owned(),
        tip,
        path: wt.path.clone(),
    }))
}

fn check_worktree_structure<'a>(
    wt: &'a WorktreeEntry,
    ctx: &EvalContext,
) -> std::result::Result<&'a str, String> {
    if wt.role == WorktreeRole::Primary {
        return Err("primary worktree".to_owned());
    }
    if wt.is_locked {
        return Err("worktree is locked".to_owned());
    }
    if wt.is_prunable || !wt.path.exists() {
        return Err("worktree path missing or prunable".to_owned());
    }
    if same_path(&wt.path, &ctx.current_root) {
        return Err("active current worktree".to_owned());
    }
    check_branch_eligibility(&wt.head, &ctx.target)
}

fn check_branch_eligibility<'a>(
    head: &'a WorktreeHead,
    target: &Target,
) -> std::result::Result<&'a str, String> {
    let branch = match head {
        WorktreeHead::Bare => return Err("bare worktree".to_owned()),
        WorktreeHead::Detached => return Err("detached HEAD".to_owned()),
        WorktreeHead::Branch(name) => name.as_str(),
    };
    if target.protects(branch) {
        return Err(format!("protected branch ({branch})"));
    }
    if !branch.starts_with("task/") {
        return Err(format!("non-task branch ({branch})"));
    }
    Ok(branch)
}

fn check_task_and_lease<'a>(
    branch: &str,
    snapshot: &'a DbSnapshot,
) -> std::result::Result<&'a TaskRecord, String> {
    let Some(task) = snapshot.tasks_by_branch.get(branch) else {
        return Err(format!("unregistered task branch ({branch})"));
    };
    if task.state != "done" {
        return Err(format!("task {} is {} (not done)", task.id, task.state));
    }
    if let Some((agent, phase)) = snapshot.open_leases.get(&task.id) {
        return Err(format!(
            "task {} has open integration lease (phase={phase}, agent={agent})",
            task.id
        ));
    }
    Ok(task)
}

/// Returns the branch commit if its work is committed and merged, or the reason to keep it.
fn check_git_clean_and_merged(
    wt_path: &Path,
    ctx: &EvalContext,
    branch: &str,
) -> Result<std::result::Result<String, String>> {
    match is_worktree_clean_except_lease(wt_path) {
        Ok(true) => {}
        Ok(false) => {
            return Ok(Err(
                "dirty working tree (uncommitted or untracked changes)".to_owned()
            ));
        }
        Err(error) => {
            return Ok(Err(format!("working tree cannot be inspected: {error:#}")));
        }
    }
    let tip = run_git(
        Some(&ctx.git_cwd),
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?;
    if !is_merged(&ctx.git_cwd, &tip, &ctx.target.full_ref())? {
        return Ok(Err(format!(
            "branch {branch} is not merged into {}",
            ctx.target.branch
        )));
    }
    Ok(Ok(tip))
}

// @spec WCTL-GC-003
fn apply_removals(
    conn: &mut Connection,
    ctx: &EvalContext,
    eligible: Vec<EligibleWorktree>,
) -> Result<Vec<EligibleWorktree>> {
    let mut removed = Vec::new();
    for item in eligible {
        remove_single_worktree(conn, ctx, &item)?;
        removed.push(item);
    }
    if !removed.is_empty() {
        run_git(Some(&ctx.git_cwd), &["worktree", "prune"])?;
    }
    Ok(removed)
}

fn remove_single_worktree(
    conn: &mut Connection,
    ctx: &EvalContext,
    item: &EligibleWorktree,
) -> Result<()> {
    let git_cwd = ctx.git_cwd.as_path();
    for name in [LEASE_FILE, LEASE_TEMP_FILE] {
        let lease_path = item.path.join(name);
        if lease_path.exists() {
            fs::remove_file(&lease_path)
                .with_context(|| format!("failed to remove {}", lease_path.display()))?;
        }
    }
    let wt_str = item
        .path
        .to_str()
        .context("eligible worktree path is not valid UTF-8")?;
    run_git(Some(git_cwd), &["worktree", "remove", wt_str])?;
    let checked_out = run_git(Some(git_cwd), &["branch", "--show-current"])?;
    if checked_out == ctx.target.branch {
        run_git(Some(git_cwd), &["branch", "-d", &item.branch])?;
    } else {
        // `git branch -d` compares with HEAD, which is not the target here. Deleting the exact
        // commit that was found merged refuses a branch that has moved since.
        let branch_ref = format!("refs/heads/{}", item.branch);
        run_git(Some(git_cwd), &["update-ref", "-d", &branch_ref, &item.tip])?;
    }
    record_worktree_gc_event(
        conn,
        &item.task_id,
        item.fence_token,
        &item.path,
        &item.branch,
    )?;
    Ok(())
}

/// Appends an auditable `worktree_gc` event inside a `BEGIN IMMEDIATE` transaction.
// @spec WCTL-GC-003
fn record_worktree_gc_event(
    conn: &mut Connection,
    task_id: &str,
    fence_token: i64,
    worktree_path: &Path,
    branch: &str,
) -> Result<()> {
    let now = now_epoch_secs()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    append_event(
        &tx,
        task_id,
        "worktree_gc",
        None,
        Some(fence_token),
        &serde_json::json!({
            "worktree_path": worktree_path.to_string_lossy(),
            "branch": branch,
        })
        .to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn list_worktrees(root: &Path) -> Result<Vec<WorktreeEntry>> {
    let args = ["worktree", "list", "--porcelain", "-z"];
    let output = git_output(Some(root), &args)?;
    checked_git_output(&output, &args)?;
    let stdout = std::str::from_utf8(&output.stdout)
        .context("git worktree list output is not valid UTF-8")?;
    parse_worktree_list_porcelain(stdout)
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

pub(crate) fn is_worktree_clean_except_lease(wt_path: &Path) -> Result<bool> {
    let output = status_output(wt_path, &["--porcelain=v1"])?;
    Ok(!has_non_lease_changes(&output))
}

fn has_non_lease_changes(porcelain_z: &[u8]) -> bool {
    let mut iter = porcelain_z.split(|byte| *byte == 0);
    while let Some(entry) = iter.next() {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 {
            return true;
        }
        let x = entry[0];
        let y = entry[1];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = iter.next();
            return true;
        }
        let path = &entry[3..];
        if path != LEASE_FILE.as_bytes() && path != LEASE_TEMP_FILE.as_bytes() {
            return true;
        }
    }
    false
}

fn is_merged(git_cwd: &Path, commit: &str, target_ref: &str) -> Result<bool> {
    let args = ["merge-base", "--is-ancestor", "--", commit, target_ref];
    let output = git_output(Some(git_cwd), &args)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base --is-ancestor {commit} {target_ref} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(l), Ok(r)) => l == r,
        _ => left == right,
    }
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

    // @spec WCTL-GC-002
    #[test]
    fn porcelain_clean_check_ignores_only_worktree_lease_file() {
        assert!(!has_non_lease_changes(b""));
        assert!(!has_non_lease_changes(b"?? .worktree-lease.json\0"));
        assert!(has_non_lease_changes(
            b"?? .worktree-lease.json\0 M src/lib.rs\0"
        ));
        assert!(has_non_lease_changes(b"?? scratch.txt\0"));
        assert!(has_non_lease_changes(b"R  new.rs\0old.rs\0"));
    }
}
