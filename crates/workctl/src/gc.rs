//! Safe dry-run and apply garbage collection for merged `done` task worktrees.

mod contents;
pub(crate) mod ownership;
mod removal;

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;

use crate::checkout::{LEASE_FILE, LEASE_TEMP_FILE, status_output};
use crate::db::{TaskRecord, list_tasks, open_db_readonly, open_ledger, table_exists};
use crate::git::{checked_git_output, git_common_dir, git_output, repo_root, run_git};
use crate::integration;
use crate::output;
use crate::rules::{self, Target};

#[derive(Debug, clap::Args)]
pub struct GcArgs {
    /// Remove eligible worktrees, delete merged local branches, and append `worktree_gc` events.
    #[arg(long, default_value_t = false)]
    apply: bool,
    /// Also collect checkouts that contain ignored files, which are deleted with them. Run it
    /// without `--apply` first to see which files these are.
    // @spec WCTL-GC-005
    #[arg(long, default_value_t = false)]
    include_ignored: bool,
}

/// Runs `workctl gc-worktrees`.
pub fn run(args: &GcArgs) -> Result<()> {
    let cleanup = Cleanup {
        common_dir: git_common_dir()?,
        current_root: repo_root()?,
        include_ignored: args.include_ignored,
    };
    let report = run_gc_worktrees(&cleanup, args.apply)?;
    output::report(&format_gc_report(&report))?;
    let unfinished = report.unfinished();
    ensure!(
        unfinished == 0,
        "{unfinished} checkout(s) could not be cleaned up completely; the report says what is left"
    );
    Ok(())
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
struct EligibleWorktree {
    task_id: String,
    fence_token: i64,
    branch: String,
    /// Commit of the branch that was found merged.
    tip: String,
    path: PathBuf,
    /// Files that Git ignores and nobody declared disposable. They are deleted with the checkout.
    ignored_files: Vec<String>,
}

/// Why a worktree is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Skip {
    reason: String,
    /// Ignored files, if they are the reason.
    ignored_files: Vec<String>,
}

impl From<String> for Skip {
    fn from(reason: String) -> Self {
        Self {
            reason,
            ignored_files: Vec::new(),
        }
    }
}

/// Worktree skipped by GC safety checks, with its exact skip reason.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SkippedWorktree {
    branch: Option<String>,
    path: PathBuf,
    skip: Skip,
}

/// Worktree that is gone, with anything that went wrong afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemovedWorktree {
    worktree: EligibleWorktree,
    problem: Option<String>,
}

/// Worktree that could not be removed, or only in part.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FailedWorktree {
    worktree: EligibleWorktree,
    problem: String,
}

/// Structured result of `workctl gc-worktrees [--apply]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GcReport {
    applied: bool,
    eligible: Vec<EligibleWorktree>,
    removed: Vec<RemovedWorktree>,
    failed: Vec<FailedWorktree>,
    skipped: Vec<SkippedWorktree>,
    notes: Vec<String>,
}

impl GcReport {
    /// Counts the checkouts that need a person now.
    fn unfinished(&self) -> usize {
        let partly = self.removed.iter().filter(|item| item.problem.is_some());
        self.failed.len() + partly.count()
    }
}

struct DbSnapshot {
    tasks_by_branch: BTreeMap<String, TaskRecord>,
    open_leases: BTreeMap<String, (String, String)>,
}

/// One request for cleanup. It holds nothing that can change while it runs.
struct Cleanup {
    common_dir: PathBuf,
    current_root: PathBuf,
    include_ignored: bool,
}

/// Everything that decides about a worktree, read at one moment.
struct EvalContext<'a> {
    cleanup: &'a Cleanup,
    worktrees: Vec<WorktreeEntry>,
    git_cwd: PathBuf,
    target: Target,
    snapshot: DbSnapshot,
    /// Globs of ignored files that can be produced again.
    disposable: Vec<String>,
    /// Why no glob is known.
    rules_problem: Option<String>,
}

impl Cleanup {
    /// Reads Git, the ledger and the rules again.
    // @spec WCTL-GC-005, WCTL-GC-007
    fn observe(&self, ledger: Option<&Connection>) -> Result<EvalContext<'_>> {
        let worktrees = list_worktrees(&self.current_root)?;
        let target = rules::target(ledger)?;
        rules::target_tip(&self.current_root, &target)?;
        let snapshot = match ledger {
            Some(conn) => load_db_state(conn)?,
            None => DbSnapshot {
                tasks_by_branch: BTreeMap::new(),
                open_leases: BTreeMap::new(),
            },
        };
        let (disposable, rules_problem) = match rules::load(ledger, &self.current_root) {
            Ok(rules) => (rules.config.disposable_files, None),
            Err(error) => (Vec::new(), Some(format!("{error:#}"))),
        };
        Ok(EvalContext {
            cleanup: self,
            git_cwd: self.select_git_cwd(&worktrees, &target.branch),
            worktrees,
            target,
            snapshot,
            disposable,
            rules_problem,
        })
    }

    /// Prefers the checkout of the target branch, because `git branch -d` compares with `HEAD`.
    ///
    /// Another repository can occupy the folder of a listed worktree. A command there would compare
    /// and delete branches of the same name in that repository. The caller's own checkout is the one
    /// that `common_dir` came from, and it is never removed.
    // @spec WCTL-GC-003
    fn select_git_cwd(&self, worktrees: &[WorktreeEntry], target: &str) -> PathBuf {
        worktrees
            .iter()
            .filter(|entry| entry.branch_name() == Some(target))
            .find(|entry| ownership::is_ours(&entry.path, &self.common_dir))
            .map_or_else(|| self.current_root.clone(), |entry| entry.path.clone())
    }
}

/// Evaluates worktrees in dry-run mode or removes eligible merged `done` worktrees with `--apply`.
// @spec WCTL-GC-001, WCTL-GC-002, WCTL-GC-003
fn run_gc_worktrees(cleanup: &Cleanup, apply: bool) -> Result<GcReport> {
    if apply {
        let mut conn = open_ledger()?;
        let mut report = evaluate_worktrees(&cleanup.observe(Some(&conn))?);
        removal::apply(cleanup, &mut conn, &mut report);
        return Ok(report);
    }
    let preview = open_db_readonly(&cleanup.common_dir)?;
    Ok(evaluate_worktrees(&cleanup.observe(preview.as_ref())?))
}

/// Formats a [`GcReport`] for human- and script-readable CLI output.
// @spec WCTL-GC-001, WCTL-GC-003, WCTL-GC-005
#[must_use]
fn format_gc_report(report: &GcReport) -> String {
    let mut out = String::new();
    for note in &report.notes {
        let _ = writeln!(out, "note: {}", one_line(note));
    }
    for item in &report.eligible {
        let _ = writeln!(out, "ELIGIBLE | {}", describe(item));
        list_ignored(&mut out, &item.ignored_files);
    }
    for item in &report.removed {
        let _ = writeln!(out, "REMOVED  | {}", describe(&item.worktree));
        if let Some(problem) = &item.problem {
            let _ = writeln!(out, "  problem | {}", one_line(problem));
        }
        list_ignored(&mut out, &item.worktree.ignored_files);
    }
    for item in &report.failed {
        let place = describe(&item.worktree);
        let _ = writeln!(
            out,
            "FAILED   | {place} | reason={}",
            one_line(&item.problem)
        );
        list_ignored(&mut out, &item.worktree.ignored_files);
    }
    for item in &report.skipped {
        let _ = writeln!(
            out,
            "SKIPPED  | branch={} | path={} | reason={}",
            item.branch.as_deref().unwrap_or("-"),
            item.path.display(),
            one_line(&item.skip.reason)
        );
        list_ignored(&mut out, &item.skip.ignored_files);
    }
    let skipped = report.skipped.len();
    if report.applied {
        let _ = write!(
            out,
            "GC complete: {} removed, {skipped} skipped",
            report.removed.len()
        );
        if !report.failed.is_empty() {
            let _ = write!(out, ", {} failed", report.failed.len());
        }
        out.push('\n');
    } else {
        let _ = writeln!(
            out,
            "Dry-run complete: {} eligible, {skipped} skipped (re-run with --apply to remove eligible worktrees)",
            report.eligible.len()
        );
    }
    out
}

fn describe(item: &EligibleWorktree) -> String {
    format!(
        "task={} | branch={} | path={}",
        item.task_id,
        item.branch,
        item.path.display()
    )
}

/// Lists every file by name, because a number does not tell anybody what they would lose.
fn list_ignored(out: &mut String, files: &[String]) {
    for file in files {
        let _ = writeln!(out, "  ignored | {}", visible(file));
    }
}

/// Escapes control characters. A line break in a name must not look like another line of the report.
fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

/// Puts a message, such as several lines from Git, on one line.
fn one_line(message: &str) -> String {
    visible(&message.lines().collect::<Vec<_>>().join("; "))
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

fn evaluate_worktrees(ctx: &EvalContext<'_>) -> GcReport {
    let mut report = GcReport::default();
    if let Some(problem) = &ctx.rules_problem {
        report.notes.push(format!(
            "no ignored file counts as disposable, because the rules cannot be read: {problem}"
        ));
    }
    for wt in &ctx.worktrees {
        match classify_worktree(wt, ctx) {
            Ok(item) => report.eligible.push(item),
            Err(skip) => report.skipped.push(SkippedWorktree {
                branch: wt.branch_name().map(ToOwned::to_owned),
                path: wt.path.clone(),
                skip,
            }),
        }
    }
    report
}

/// Applies every check to one worktree. Whatever cannot be determined is a reason to keep it.
// @spec WCTL-GC-002
fn classify_worktree(wt: &WorktreeEntry, ctx: &EvalContext<'_>) -> Result<EligibleWorktree, Skip> {
    let branch = check_worktree_structure(wt, ctx)?;
    let task = check_task_and_lease(branch, &ctx.snapshot)?;
    check_recorded_path(wt, task, ctx)?;
    // Until this succeeds, Git commands in the folder may speak for another repository.
    let git_dir = ownership::own_git_dir(&wt.path, &ctx.cleanup.common_dir)
        .map_err(|error| format!("{error:#}"))?;
    let tip = check_git_clean_and_merged(&wt.path, ctx, branch)?;
    let ignored_files = contents::ignored_files(&wt.path, &git_dir, &ctx.disposable)
        .map_err(|error| format!("{error:#}"))?;
    if !ignored_files.is_empty() && !ctx.cleanup.include_ignored {
        return Err(Skip {
            reason: format!("contains {} ignored file(s)", ignored_files.len()),
            ignored_files,
        });
    }
    Ok(EligibleWorktree {
        task_id: task.id.clone(),
        fence_token: task.fence_token,
        branch: branch.to_owned(),
        tip,
        path: wt.path.clone(),
        ignored_files,
    })
}

fn check_worktree_structure<'a>(
    wt: &'a WorktreeEntry,
    ctx: &EvalContext<'_>,
) -> Result<&'a str, String> {
    if wt.role == WorktreeRole::Primary {
        return Err("primary worktree".to_owned());
    }
    if wt.is_locked {
        return Err("worktree is locked".to_owned());
    }
    if wt.is_prunable || !wt.path.exists() {
        return Err("worktree path missing or prunable".to_owned());
    }
    if same_path(&wt.path, &ctx.cleanup.current_root) {
        return Err("active current worktree".to_owned());
    }
    check_branch_eligibility(&wt.head, &ctx.target)
}

fn check_branch_eligibility<'a>(
    head: &'a WorktreeHead,
    target: &Target,
) -> Result<&'a str, String> {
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
) -> Result<&'a TaskRecord, String> {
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

/// Accepts only the checkout that workctl made. Anybody can add a worktree for a task branch.
// @spec WCTL-GC-004
fn check_recorded_path(
    wt: &WorktreeEntry,
    task: &TaskRecord,
    ctx: &EvalContext<'_>,
) -> Result<(), String> {
    let recorded = task
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let primary = ctx.worktrees.first();
    let is_recorded = recorded.zip(primary).is_some_and(|(recorded, primary)| {
        // Older ledgers hold paths relative to the primary checkout. A link at the recorded place
        // may lead to a checkout that somebody else made.
        let recorded = primary.path.join(recorded);
        contents::is_plain_folder(&recorded) && same_path(&recorded, &wt.path)
    });
    if !is_recorded {
        return Err(format!("not the checkout recorded for task {}", task.id));
    }
    // After a folder was renamed by hand and repaired, two entries can name it. Only one of them
    // describes what is there, and it may be the checkout of another task.
    let same = |entry: &&WorktreeEntry| same_path(&entry.path, &wt.path);
    if ctx.worktrees.iter().filter(same).count() > 1 {
        return Err("Git lists more than one worktree at this path".to_owned());
    }
    Ok(())
}

/// Returns the branch commit if its work is committed and merged, or the reason to keep it.
fn check_git_clean_and_merged(
    wt_path: &Path,
    ctx: &EvalContext<'_>,
    branch: &str,
) -> Result<String, String> {
    match is_worktree_clean_except_lease(wt_path) {
        Ok(true) => {}
        Ok(false) => {
            return Err("dirty working tree (uncommitted or untracked changes)".to_owned());
        }
        Err(error) => {
            return Err(format!("working tree cannot be inspected: {error:#}"));
        }
    }
    let unknown = |error| format!("branch {branch} cannot be compared: {error:#}");
    let revision = format!("refs/heads/{branch}^{{commit}}");
    let tip =
        run_git(Some(&ctx.git_cwd), &["rev-parse", "--verify", &revision]).map_err(unknown)?;
    if !is_merged(&ctx.git_cwd, &tip, &ctx.target.full_ref()).map_err(unknown)? {
        return Err(format!(
            "branch {branch} is not merged into {}",
            ctx.target.branch
        ));
    }
    Ok(tip)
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

    // @spec WCTL-GC-005
    #[test]
    fn a_name_or_message_cannot_add_a_line_to_the_report() {
        assert_eq!(visible("a\nREMOVED  | x"), "a\\nREMOVED  | x");
        assert_eq!(visible("caf\u{e9} b"), "caf\u{e9} b");
        assert_eq!(
            one_line("error: one\r\nerror: two\n"),
            "error: one; error: two"
        );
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
