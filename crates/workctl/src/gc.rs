//! Safe dry-run and apply garbage collection for merged `done` task worktrees.

mod contents;
pub(crate) mod ownership;
mod removal;

use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;

use crate::checkout::{Operation, is_worktree_clean_except_lease, operation_at};
use crate::db::{TaskRecord, list_tasks, open_db_readonly, open_ledger, task_on_branch};
use crate::git::{checked_git_output, git_common_dir, git_output, repo_root, run_git};
use crate::output::{self, visible};
use crate::readiness::{OpenIntegrationLease, load_open_integration_leases};
use crate::rules::{self, Target};
use crate::worktrees::{
    WorktreeEntry, WorktreeHead, WorktreeRole, list_worktrees, primary, same_path,
};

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
    tasks: Vec<TaskRecord>,
    open_reviews: Vec<OpenIntegrationLease>,
    /// Globs of ignored files that can be produced again.
    disposable: Vec<String>,
    /// Why no glob is known.
    rules_problem: Option<String>,
}

impl Cleanup {
    /// Reads Git, the ledger and the rules again.
    // @spec WCTL-GC-005, WCTL-GC-007
    fn observe(&self, ledger: Option<&Connection>) -> Result<EvalContext<'_>> {
        let worktrees = list_worktrees(&self.current_root, &[])?;
        let target = rules::target(ledger)?;
        let tip = rules::target_tip(&self.current_root, &target)?;
        let (tasks, open_reviews) = match ledger {
            Some(conn) => (list_tasks(conn)?, load_open_integration_leases(conn)?),
            None => (Vec::new(), Vec::new()),
        };
        let (disposable, rules_problem) =
            match rules::at_tip(&self.current_root, target.clone(), tip) {
                Ok(rules) => (rules.config.disposable_files, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            };
        Ok(EvalContext {
            cleanup: self,
            git_cwd: self.select_git_cwd(&worktrees, &target.branch),
            worktrees,
            target,
            tasks,
            open_reviews,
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

/// Puts a message, such as several lines from Git, on one line.
fn one_line(message: &str) -> String {
    visible(&message.lines().collect::<Vec<_>>().join("; "))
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
    let task = check_task_and_lease(branch, ctx)?;
    check_recorded_path(wt, task, ctx)?;
    // Until this succeeds, Git commands in the folder may speak for another repository.
    let git_dir = ownership::own_git_dir(&wt.path, &ctx.cleanup.common_dir)
        .map_err(|error| format!("{error:#}"))?;
    let tip = check_git_clean_and_merged(&wt.path, ctx, branch)?;
    check_nothing_set_aside(&wt.path, &git_dir)?;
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
    ctx: &'a EvalContext<'_>,
) -> Result<&'a TaskRecord, String> {
    let Some(task) = task_on_branch(&ctx.tasks, branch) else {
        return Err(format!("unregistered task branch ({branch})"));
    };
    if task.state != "done" {
        return Err(format!("task {} is {} (not done)", task.id, task.state));
    }
    let mut reviews = ctx.open_reviews.iter();
    if let Some(review) = reviews.find(|review| review.task_id == task.id) {
        return Err(format!(
            "task {} has open integration lease (phase={}, agent={})",
            task.id, review.phase, review.agent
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
    let recorded = primary(&ctx.worktrees).and_then(|primary| task.recorded_checkout(primary));
    // A link at the recorded place may lead to a checkout that somebody else made.
    let is_recorded = recorded.is_some_and(|recorded| {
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

/// References in the Git folder of one checkout that can be all that is left of somebody's work, and
/// how to save it. They are deleted with the checkout.
///
/// `git reset` succeeds and drops the reference even if it could not store the edits, so they are
/// stored first and looked for.
const SET_ASIDE: [(&str, &str); 3] = [
    (
        "MERGE_AUTOSTASH",
        "Git has set edits aside for a merge; save them there with `git stash store MERGE_AUTOSTASH`, and only if `git rev-parse refs/stash MERGE_AUTOSTASH` then prints the same ID twice, end the merge with `git reset`",
    ),
    (
        "CHECKOUT_AUTOSTASH_HEAD",
        "Git has set edits aside for a change of branch; save them there with `git stash store CHECKOUT_AUTOSTASH_HEAD`, and only if `git rev-parse refs/stash CHECKOUT_AUTOSTASH_HEAD` then prints the same ID twice, run `git update-ref -d CHECKOUT_AUTOSTASH_HEAD`",
    ),
    (
        "NOTES_MERGE_PARTIAL",
        "a merge of notes is in progress; end it there with `git notes merge --commit` or `git notes merge --abort`",
    ),
];

/// Refuses an unfinished merge or another operation, although the files are clean. Git is asked for
/// the references, because only the older format keeps each in a file.
// @spec WCTL-GC-002
fn check_nothing_set_aside(wt_path: &Path, git_dir: &Path) -> Result<(), String> {
    let unknown = |error| format!("unfinished work cannot be ruled out: {error:#}");
    let exists = |name: &str| has_reference(wt_path, git_dir, name);
    for (name, reason) in SET_ASIDE {
        if exists(name).map_err(unknown)? {
            return Err(reason.to_owned());
        }
    }
    if has_merged_notes(git_dir).map_err(unknown)? {
        let name = git_dir.file_name().unwrap_or_default();
        return Err(format!(
            "an interrupted merge of notes left files in `worktrees/{}/NOTES_MERGE_WORKTREE` in the Git directory; copy what you need, then run `git notes merge --abort` in the checkout",
            name.display()
        ));
    }
    let mut operation = operation_at(wt_path).map_err(unknown)?;
    for (name, started) in [
        ("CHERRY_PICK_HEAD", Operation::CherryPick),
        ("REVERT_HEAD", Operation::Revert),
    ] {
        if operation.is_none() && exists(name).map_err(unknown)? {
            operation = Some(started);
        }
    }
    operation.map_or(Ok(()), |operation| {
        Err(format!(
            "a {operation} is in progress; finish it there, or go back with `{}`",
            operation.abort_command()
        ))
    })
}

/// Looks for a reference of this checkout under its exact name. `git rev-parse` would also find a
/// branch or tag of that name.
// @spec WCTL-GC-002
fn has_reference(wt_path: &Path, git_dir: &Path, name: &str) -> Result<bool> {
    // To Git, a file that it cannot make sense of is no reference.
    if git_dir.join(name).try_exists()? {
        return Ok(true);
    }
    let args = ["show-ref", "--exists", name];
    let output = git_output(Some(wt_path), &args)?;
    match output.status.code() {
        // Git before 2.43 does not know the option, and keeps every reference in a file.
        Some(2 | 129) => Ok(false),
        _ => checked_git_output(&output, &args).map(|_| true),
    }
}

/// Says whether a merge of notes left files, which can be somebody's work even before Git has made
/// its reference. The empty folder stays after every such merge.
// @spec WCTL-GC-002
fn has_merged_notes(git_dir: &Path) -> Result<bool> {
    match fs::read_dir(git_dir.join("NOTES_MERGE_WORKTREE")) {
        Ok(mut files) => Ok(files.next().transpose()?.is_some()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("NOTES_MERGE_WORKTREE cannot be read"),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
