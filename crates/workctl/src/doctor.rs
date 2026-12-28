//! Read-only diagnostics for dependency DAG integrity, worktree hygiene, and lease health.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow};
use rusqlite::Connection;
use serde::Serialize;

use crate::checkout::{
    ChangeCounts, LeaseFile, Observations, has_moved_on, observe, peek_lease_file,
};
use crate::db::{TaskRecord, list_tasks, now_epoch_secs, read_ledger};
use crate::gc::{
    WorktreeEntry, WorktreeHead, WorktreeRole, is_worktree_clean_except_lease, list_worktrees,
    ownership, same_path,
};
use crate::git::{git_common_dir, repo_root};
use crate::integration_git::pending_publication;
use crate::lease::LeaseLock;
use crate::output;
use crate::readiness::{
    OpenIntegrationLease, ReadinessBlocker, ReadinessWarning, ScopeOverlap, TaskReadiness,
    evaluate_all, in_read_snapshot, is_active_task_claim, live_integration_for_task,
    load_open_integration_leases,
};
use crate::rules::{self, Target};
use crate::trust::{self, TrustStatus};

#[derive(Debug, clap::Args)]
pub struct DoctorArgs {
    /// Emit deterministic machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
    /// Exit non-zero when one or more error-severity findings are detected.
    #[arg(long, default_value_t = false)]
    strict: bool,
}

/// Diagnostic finding severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

impl DiagnosticSeverity {
    const fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN",
        }
    }
}

/// High-level diagnostic category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    Dag,
    Worktree,
    Lease,
    Config,
}

/// Flat structured diagnostic entry included in [`DoctorReport`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DiagnosticFinding {
    pub severity: DiagnosticSeverity,
    pub category: DiagnosticCategory,
    pub code: String,
    pub task_id: Option<String>,
    pub path: Option<String>,
    pub detail: String,
}

/// Missing or unregistered dependency referenced by a task.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct MissingDependency {
    pub task_id: String,
    pub missing_dependency_id: String,
}

/// Completed (`done`) task whose existing declared dependency is not `done`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DoneIncompleteDependency {
    pub task_id: String,
    pub dependency_id: String,
    pub dependency_state: String,
}

/// Dependency DAG integrity findings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DagDiagnostics {
    pub missing_dependencies: Vec<MissingDependency>,
    pub dependency_cycles: Vec<Vec<String>>,
    pub done_with_incomplete_dependencies: Vec<DoneIncompleteDependency>,
}

/// Clean linked worktree belonging to a `done` task that can be pruned.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct PrunableDoneWorktree {
    pub task_id: String,
    pub branch: Option<String>,
    pub path: String,
}

/// Existing worktree containing uncommitted or untracked changes (excluding `.worktree-lease.json`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DirtyWorktree {
    pub task_id: Option<String>,
    pub branch: Option<String>,
    pub path: String,
    /// Whether a publication is bringing it up to date. Only the finding says so.
    #[serde(skip)]
    pub being_published: bool,
}

/// Existing worktree that Git could not inspect completely, so it may hold unfinished work.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct UnreadableWorktree {
    pub task_id: Option<String>,
    pub branch: Option<String>,
    pub path: String,
    pub reason: String,
}

/// Active (`claimed` or `in_review`) task whose recorded `worktree_path` does not exist on disk.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct MissingActiveWorktree {
    pub task_id: String,
    pub state: String,
    pub agent: Option<String>,
    pub worktree_path: String,
}

/// Git worktree hygiene findings.
#[expect(
    clippy::struct_field_names,
    reason = "explicit diagnostic schema keys match workctl doctor JSON contract"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorktreeDiagnostics {
    pub prunable_done_worktrees: Vec<PrunableDoneWorktree>,
    pub dirty_worktrees: Vec<DirtyWorktree>,
    pub unreadable_worktrees: Vec<UnreadableWorktree>,
    pub missing_active_worktrees: Vec<MissingActiveWorktree>,
}

/// Claimed task whose lease has expired (`lease_expires_at <= now` or missing).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExpiredClaimedLease {
    pub task_id: String,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub lease_expires_at: Option<i64>,
    pub expired_seconds: Option<i64>,
    pub reclaimable: bool,
}

/// `in_review` task that currently has no live open integration lease.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct UnintegratedInReviewTask {
    pub task_id: String,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub branch: Option<String>,
}

/// Open integration lease (`claimed`, `checking`, or `verified`) whose expiry is `<= now`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ExpiredIntegrationLease {
    pub task_id: String,
    pub agent: String,
    pub fence: i64,
    pub task_fence: i64,
    pub phase: String,
    pub expires_at: i64,
    pub expired_seconds: i64,
}

/// Task whose checkout must be inspected before anyone can claim it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryRequired {
    pub task_id: String,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub code: String,
    pub resumable: bool,
    pub changes: ChangeCounts,
    pub detail: String,
}

/// Claimed task whose lease file does not name the claim recorded in the ledger.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct LeaseFileMismatch {
    pub task_id: String,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub lease_file: String,
}

/// Task whose scope overlaps one that waits for a review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InReviewOverlap {
    pub task_id: String,
    pub in_review_task_id: String,
    pub in_review_agent: Option<String>,
    pub overlaps: Vec<ScopeOverlap>,
    pub detail: String,
}

/// Task and integration lease health findings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LeaseDiagnostics {
    pub expired_claimed_leases: Vec<ExpiredClaimedLease>,
    /// Submitted tasks that nobody reviews at the moment. For information only.
    pub unintegrated_in_review_tasks: Vec<UnintegratedInReviewTask>,
    pub expired_integration_leases: Vec<ExpiredIntegrationLease>,
    pub recovery_required: Vec<RecoveryRequired>,
    pub lease_file_mismatches: Vec<LeaseFileMismatch>,
    pub in_review_overlap: Vec<InReviewOverlap>,
}

/// Usability of the repository configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConfigDiagnostics {
    /// Why the configuration cannot be used.
    pub error: Option<String>,
    /// Whether verification may run the checks. Absent when the configuration cannot be used.
    pub checks_status: Option<&'static str>,
}

/// Deterministic read-only diagnostic report emitted by `workctl doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// Reports without this field are version 1. They had a warning, `lease_unintegrated_in_review`,
    /// for every task in `leases.unintegrated_in_review_tasks`.
    pub schema_version: u32,
    pub now_epoch: i64,
    pub healthy: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub dag: DagDiagnostics,
    pub worktrees: WorktreeDiagnostics,
    pub leases: LeaseDiagnostics,
    pub config: ConfigDiagnostics,
    pub findings: Vec<DiagnosticFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedWorktree {
    entry: WorktreeEntry,
    exists_on_disk: bool,
    is_clean: Option<bool>,
    /// Why Git could not tell whether it is clean.
    unreadable: Option<String>,
    being_published: bool,
    /// Whether it has the target branch, `main` or `master` checked out.
    is_protected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

/// Runs read-only diagnostics against `conn` and the repository rooted at `current_root`.
// @spec WCTL-DOC-001
// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
pub fn run_doctor(conn: &Connection, current_root: &Path) -> Result<DoctorReport> {
    let now = now_epoch_secs()?;
    run_doctor_at(conn, current_root, now)
}

/// Runs read-only diagnostics at an explicit observation epoch `now`.
// @spec WCTL-DOC-001
// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
pub fn run_doctor_at(conn: &Connection, current_root: &Path, now: i64) -> Result<DoctorReport> {
    let (tasks, integrations) = in_read_snapshot(conn, || {
        let tasks = list_tasks(conn)?;
        let integrations = load_open_integration_leases(conn)?;
        Ok((tasks, integrations))
    })?;
    let common_dir = git_common_dir()?;
    let checkouts = observe(current_root, conn, &tasks, now);
    let raw_worktrees = list_worktrees(current_root)?;
    let primary_root = select_primary_root(&raw_worktrees, current_root);
    let target = rules::target(Some(conn))?;
    let observed = observe_worktrees(raw_worktrees, &target, &common_dir);
    let mut report_leases = diagnose_leases(&tasks, &integrations, &checkouts, now);
    report_leases.lease_file_mismatches = compare_lease_files(&tasks, &primary_root, &common_dir);
    let mut report = evaluate_report(
        &tasks,
        report_leases,
        &observed,
        &primary_root,
        now,
        Path::is_dir,
    );
    report.config = diagnose_config(conn, current_root)?;
    count_findings(&mut report);
    Ok(report)
}

// @spec WCTL-CFG-009
fn diagnose_config(conn: &Connection, root: &Path) -> Result<ConfigDiagnostics> {
    Ok(match rules::load(Some(conn), root) {
        Ok(rules) => ConfigDiagnostics {
            error: None,
            checks_status: Some(trust::status(Some(conn), &rules.config.checks)?.as_str()),
        },
        Err(error) => ConfigDiagnostics {
            error: Some(format!("{error:#}")),
            checks_status: None,
        },
    })
}

fn config_finding(config: &ConfigDiagnostics) -> Option<DiagnosticFinding> {
    let status = config.checks_status;
    let (severity, code, detail) = if let Some(error) = &config.error {
        (
            DiagnosticSeverity::Error,
            "config_invalid",
            format!(
                "{error}. New claims, reviews and verification are stopped until it is repaired"
            ),
        )
    } else if status == Some(TrustStatus::Untrusted.as_str()) {
        (
            DiagnosticSeverity::Warning,
            "checks_untrusted",
            "verification will not run the configured checks until you approve them with `workctl trust`".to_owned(),
        )
    } else if status == Some(TrustStatus::Missing.as_str()) {
        (
            DiagnosticSeverity::Warning,
            "checks_missing",
            "no checks are configured, so nothing can be verified or published".to_owned(),
        )
    } else {
        return None;
    };
    Some(DiagnosticFinding {
        severity,
        category: DiagnosticCategory::Config,
        code: code.to_owned(),
        task_id: None,
        path: None,
        detail,
    })
}

fn select_primary_root(worktrees: &[WorktreeEntry], fallback: &Path) -> PathBuf {
    worktrees
        .iter()
        .find(|wt| wt.role == WorktreeRole::Primary)
        .map_or_else(|| fallback.to_path_buf(), |wt| wt.path.clone())
}

fn observe_worktrees(
    entries: Vec<WorktreeEntry>,
    target: &Target,
    common_dir: &Path,
) -> Vec<ObservedWorktree> {
    let mut observed = Vec::with_capacity(entries.len());
    for entry in entries {
        let exists_on_disk = entry.path.is_dir();
        let (mut is_clean, unreadable) =
            if entry.is_prunable || !exists_on_disk || entry.head == WorktreeHead::Bare {
                (None, None)
            } else {
                match inspect_when_complete(&entry, common_dir) {
                    None => (None, None),
                    Some(Ok(clean)) => (Some(clean), None),
                    Some(Err(error)) => (None, Some(format!("{error:#}"))),
                }
            };
        let mut being_published = false;
        if is_clean == Some(false) && entry.branch_name() == Some(target.branch.as_str()) {
            let (clean, publishing) = look_past_publication(&entry.path);
            is_clean = Some(clean);
            being_published = publishing;
        }
        observed.push(ObservedWorktree {
            being_published,
            is_protected: entry
                .branch_name()
                .is_some_and(|branch| target.protects(branch)),
            entry,
            exists_on_disk,
            is_clean,
            unreadable,
        });
    }
    forget_removed(&mut observed);
    observed
}

/// Drops what was found in checkouts that are gone now. Somebody was removing them, and a folder that
/// is half empty looks changed.
// @spec WCTL-DOC-005
fn forget_removed(observed: &mut [ObservedWorktree]) {
    for worktree in observed {
        let suspicious = worktree.unreadable.is_some() || worktree.is_clean == Some(false);
        if suspicious && !worktree.entry.path.is_dir() {
            worktree.exists_on_disk = false;
            worktree.is_clean = None;
            worktree.unreadable = None;
        }
    }
}

/// Asks Git whether a checkout is clean. Returns `None` if a claim is still creating it, or if it was
/// completed after `entry` was read: work that began since then is not what the caller looks at.
///
/// Until Git has written every file it keeps a new checkout locked, and the index comes last. Before
/// that, the checkout cannot be read or looks as if everything had changed. A claim holds the lease
/// lock during that time. If nobody does and the index is still missing, then somebody works without
/// workctl, or the creation was interrupted. Nobody can tell these apart by looking once. A checkout
/// made with `git worktree add --no-checkout --lock` stays like that on purpose.
// @spec WCTL-DOC-005
fn inspect_when_complete(entry: &WorktreeEntry, common_dir: &Path) -> Option<Result<bool>> {
    let found = is_worktree_clean_except_lease(&entry.path);
    if !entry.is_locked || matches!(found, Ok(true)) {
        return Some(found);
    }
    // A claim can end between the two questions. Then the index is there the second time.
    for _ in 0..2 {
        let git_dir = ownership::own_git_dir(&entry.path, common_dir).ok();
        if let Some(git_dir) = git_dir.filter(|dir| dir.join("index").is_file()) {
            let locked = git_dir.join("locked").is_file();
            return locked.then(|| is_worktree_clean_except_lease(&entry.path));
        }
        if LeaseLock::is_held(common_dir) {
            return None;
        }
    }
    Some(Err(anyhow!(
        "Git has not written the files of this checkout yet; look again in a moment, and if this stays, its creation was interrupted, or it was made with `--no-checkout --lock`"
    )))
}

/// Looks again at a checkout of the target branch with changes. Returns whether it is clean now, and
/// whether a publication has yet to update it. That one moves the branch first, so the files are
/// behind for a moment, and stay behind if it is interrupted.
// @spec WCTL-DOC-005
fn look_past_publication(root: &Path) -> (bool, bool) {
    if pending_publication(root).unwrap_or(false) {
        return (false, true);
    }
    // One that ended in the meantime has left the checkout clean.
    let clean = is_worktree_clean_except_lease(root).unwrap_or(false);
    (clean, false)
}

// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
fn evaluate_report(
    tasks: &[TaskRecord],
    leases: LeaseDiagnostics,
    worktrees: &[ObservedWorktree],
    primary_root: &Path,
    now: i64,
    path_exists: impl Fn(&Path) -> bool,
) -> DoctorReport {
    let by_id: BTreeMap<&str, &TaskRecord> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let dag = diagnose_dag(&by_id);
    let wt_diag = diagnose_worktrees(&by_id, worktrees, primary_root, path_exists);
    assemble_report(now, dag, wt_diag, leases)
}

// @spec WCTL-DOC-002
fn diagnose_dag(by_id: &BTreeMap<&str, &TaskRecord>) -> DagDiagnostics {
    let mut missing = BTreeSet::new();
    let mut done_incomplete = BTreeSet::new();

    for task in by_id.values() {
        let unique_deps: BTreeSet<&str> = task.depends_on.iter().map(String::as_str).collect();
        for dep_id in unique_deps {
            match by_id.get(dep_id).copied() {
                None => {
                    missing.insert(MissingDependency {
                        task_id: task.id.clone(),
                        missing_dependency_id: dep_id.to_owned(),
                    });
                }
                Some(dep) if task.state == "done" && dep.state != "done" => {
                    done_incomplete.insert(DoneIncompleteDependency {
                        task_id: task.id.clone(),
                        dependency_id: dep.id.clone(),
                        dependency_state: dep.state.clone(),
                    });
                }
                Some(_) => {}
            }
        }
    }

    let dependency_cycles = detect_cycles(by_id);
    DagDiagnostics {
        missing_dependencies: missing.into_iter().collect(),
        dependency_cycles,
        done_with_incomplete_dependencies: done_incomplete.into_iter().collect(),
    }
}

fn detect_cycles(by_id: &BTreeMap<&str, &TaskRecord>) -> Vec<Vec<String>> {
    let mut state: BTreeMap<&str, VisitState> = BTreeMap::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut cycles: BTreeSet<Vec<String>> = BTreeSet::new();

    for &node in by_id.keys() {
        if !state.contains_key(node) {
            dfs_cycles(node, by_id, &mut state, &mut stack, &mut cycles);
        }
    }
    cycles.into_iter().collect()
}

fn dfs_cycles<'a>(
    node: &'a str,
    by_id: &BTreeMap<&'a str, &'a TaskRecord>,
    state: &mut BTreeMap<&'a str, VisitState>,
    stack: &mut Vec<&'a str>,
    cycles: &mut BTreeSet<Vec<String>>,
) {
    state.insert(node, VisitState::Visiting);
    stack.push(node);

    if let Some(task) = by_id.get(node).copied() {
        let deps: BTreeSet<&str> = task.depends_on.iter().map(String::as_str).collect();
        for dep in deps {
            let Some(&dep_key) = by_id.get_key_value(dep).map(|(key, _)| key) else {
                continue;
            };
            match state.get(dep_key).copied() {
                Some(VisitState::Visiting) => record_canonical_cycle(stack, dep_key, cycles),
                Some(VisitState::Visited) => {}
                None => dfs_cycles(dep_key, by_id, state, stack, cycles),
            }
        }
    }

    stack.pop();
    state.insert(node, VisitState::Visited);
}

fn record_canonical_cycle(stack: &[&str], target: &str, cycles: &mut BTreeSet<Vec<String>>) {
    let Some(start_idx) = stack.iter().position(|&id| id == target) else {
        return;
    };
    let slice = &stack[start_idx..];
    let Some((min_idx, _)) = slice.iter().enumerate().min_by_key(|(_, id)| **id) else {
        return;
    };
    let mut canonical: Vec<String> = slice[min_idx..]
        .iter()
        .chain(slice[..min_idx].iter())
        .map(|id| (*id).to_owned())
        .collect();
    if let Some(first) = canonical.first().cloned() {
        canonical.push(first);
    }
    cycles.insert(canonical);
}

// @spec WCTL-DOC-002
fn diagnose_worktrees(
    by_id: &BTreeMap<&str, &TaskRecord>,
    worktrees: &[ObservedWorktree],
    primary_root: &Path,
    path_exists: impl Fn(&Path) -> bool,
) -> WorktreeDiagnostics {
    let tasks_by_branch = index_tasks_by_branch(by_id);
    let mut prunable_done = BTreeSet::new();
    let mut dirty = BTreeSet::new();
    let mut unreadable = BTreeSet::new();

    for observed in worktrees {
        let matched_task =
            match_worktree_to_task(&observed.entry, &tasks_by_branch, by_id, primary_root);
        let path_str = observed.entry.path.to_string_lossy().into_owned();
        let branch = observed.entry.branch_name().map(ToOwned::to_owned);

        if let Some(reason) = &observed.unreadable {
            unreadable.insert(UnreadableWorktree {
                task_id: matched_task.map(|task| task.id.clone()),
                branch,
                path: path_str,
                reason: reason.clone(),
            });
            continue;
        }
        if observed.is_clean == Some(false) {
            dirty.insert(DirtyWorktree {
                task_id: matched_task.map(|task| task.id.clone()),
                branch,
                path: path_str,
                being_published: observed.being_published,
            });
            continue;
        }

        if let Some(task) = matched_task
            && is_prunable_done_candidate(observed, task)
        {
            prunable_done.insert(PrunableDoneWorktree {
                task_id: task.id.clone(),
                branch,
                path: path_str,
            });
        }
    }

    let missing_active = collect_missing_active_worktrees(by_id, primary_root, path_exists);
    WorktreeDiagnostics {
        prunable_done_worktrees: prunable_done.into_iter().collect(),
        dirty_worktrees: dirty.into_iter().collect(),
        unreadable_worktrees: unreadable.into_iter().collect(),
        missing_active_worktrees: missing_active,
    }
}

fn index_tasks_by_branch<'a>(
    by_id: &BTreeMap<&'a str, &'a TaskRecord>,
) -> BTreeMap<String, &'a TaskRecord> {
    let mut index = BTreeMap::new();
    for &task in by_id.values() {
        let default_branch = format!("task/{}", task.id.to_lowercase());
        index.insert(default_branch, task);
        if let Some(branch) = &task.branch {
            index.insert(branch.clone(), task);
        }
    }
    index
}

fn match_worktree_to_task<'a>(
    entry: &WorktreeEntry,
    tasks_by_branch: &BTreeMap<String, &'a TaskRecord>,
    by_id: &BTreeMap<&'a str, &'a TaskRecord>,
    primary_root: &Path,
) -> Option<&'a TaskRecord> {
    if let Some(branch) = entry.branch_name()
        && let Some(&task) = tasks_by_branch.get(branch)
    {
        return Some(task);
    }
    for &task in by_id.values() {
        if let Some(recorded) = non_empty_path(task.worktree_path.as_deref()) {
            let resolved = resolve_worktree_path(primary_root, recorded);
            if same_path(&entry.path, &resolved) {
                return Some(task);
            }
        }
    }
    None
}

fn is_prunable_done_candidate(observed: &ObservedWorktree, task: &TaskRecord) -> bool {
    task.state == "done"
        && observed.entry.role == WorktreeRole::Linked
        && !observed.entry.is_locked
        && !observed.entry.is_prunable
        && observed.exists_on_disk
        && observed.is_clean == Some(true)
        && !observed.is_protected
}

fn collect_missing_active_worktrees(
    by_id: &BTreeMap<&str, &TaskRecord>,
    primary_root: &Path,
    path_exists: impl Fn(&Path) -> bool,
) -> Vec<MissingActiveWorktree> {
    let mut missing = BTreeSet::new();
    for &task in by_id.values() {
        if task.state != "claimed" && task.state != "in_review" {
            continue;
        }
        let Some(recorded) = non_empty_path(task.worktree_path.as_deref()) else {
            continue;
        };
        let resolved = resolve_worktree_path(primary_root, recorded);
        if !path_exists(&resolved) {
            missing.insert(MissingActiveWorktree {
                task_id: task.id.clone(),
                state: task.state.clone(),
                agent: task.agent.clone(),
                worktree_path: recorded.to_owned(),
            });
        }
    }
    missing.into_iter().collect()
}

fn non_empty_path(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|value| !value.is_empty())
}

fn resolve_worktree_path(primary_root: &Path, recorded: &str) -> PathBuf {
    let path = Path::new(recorded);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        primary_root.join(path)
    }
}

// @spec WCTL-DOC-002, WCTL-READY-004
fn diagnose_leases(
    tasks: &[TaskRecord],
    integrations: &[OpenIntegrationLease],
    checkouts: &Observations,
    now: i64,
) -> LeaseDiagnostics {
    let by_id: BTreeMap<&str, &TaskRecord> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let open_by_task: BTreeMap<&str, &OpenIntegrationLease> = integrations
        .iter()
        .map(|il| (il.task_id.as_str(), il))
        .collect();
    let evaluated = evaluate_all(tasks, integrations, checkouts, now);
    let recovery_required = evaluated.iter().flat_map(recovery_findings).collect();
    let in_review_overlap = evaluated.iter().flat_map(review_overlaps).collect();
    let readiness_by_id: BTreeMap<String, bool> = evaluated
        .into_iter()
        .map(|eval| (eval.id, eval.claimable))
        .collect();

    let mut expired_claimed = BTreeSet::new();
    let mut unintegrated = BTreeSet::new();

    for &task in by_id.values() {
        if task.state == "claimed" && !is_active_task_claim(task, now) {
            let expired_seconds = task
                .lease_expires_at
                .map(|exp| now.saturating_sub(exp).max(0));
            expired_claimed.insert(ExpiredClaimedLease {
                task_id: task.id.clone(),
                agent: task.agent.clone(),
                fence_token: task.fence_token,
                lease_expires_at: task.lease_expires_at,
                expired_seconds,
                reclaimable: readiness_by_id.get(&task.id).copied().unwrap_or(false),
            });
        } else if task.state == "in_review"
            && live_integration_for_task(task, &open_by_task, now).is_none()
        {
            unintegrated.insert(UnintegratedInReviewTask {
                task_id: task.id.clone(),
                agent: task.agent.clone(),
                fence_token: task.fence_token,
                branch: task.branch.clone(),
            });
        }
    }

    let expired_integration = collect_expired_integration_leases(integrations, now);
    LeaseDiagnostics {
        expired_claimed_leases: expired_claimed.into_iter().collect(),
        unintegrated_in_review_tasks: unintegrated.into_iter().collect(),
        expired_integration_leases: expired_integration,
        recovery_required,
        lease_file_mismatches: Vec::new(),
        in_review_overlap,
    }
}

fn review_overlaps(eval: &TaskReadiness) -> impl Iterator<Item = InReviewOverlap> {
    eval.warnings.iter().map(|warning| {
        let ReadinessWarning::InReviewOverlap {
            task_id,
            agent,
            overlaps,
            detail,
        } = warning;
        InReviewOverlap {
            task_id: eval.id.clone(),
            in_review_task_id: task_id.clone(),
            in_review_agent: agent.clone(),
            overlaps: overlaps.clone(),
            detail: detail.clone(),
        }
    })
}

fn recovery_findings(eval: &TaskReadiness) -> impl Iterator<Item = RecoveryRequired> {
    eval.blockers.iter().filter_map(|blocker| {
        let ReadinessBlocker::Recovery {
            code,
            resumable,
            changes,
            detail,
        } = blocker
        else {
            return None;
        };
        Some(RecoveryRequired {
            task_id: eval.id.clone(),
            agent: eval.agent.clone(),
            fence_token: eval.fence_token,
            code: code.clone(),
            resumable: *resumable,
            changes: *changes,
            detail: detail.clone(),
        })
    })
}

/// Compares each claimed task's lease file with the ledger. A missing checkout is reported elsewhere.
// @spec WCTL-DOC-004, WCTL-DOC-005, WCTL-REC-005
fn compare_lease_files(
    tasks: &[TaskRecord],
    primary_root: &Path,
    common_dir: &Path,
) -> Vec<LeaseFileMismatch> {
    // A new owner gets the lease file first and the ledger entry after it.
    let in_transfer = |standing: &str, task: &TaskRecord| {
        let replaced = matches!(standing, "ahead" | "unreadable");
        (replaced && LeaseLock::is_held(common_dir)) || has_moved_on(common_dir, task)
    };
    tasks
        .iter()
        .filter(|task| task.state == "claimed")
        .filter_map(|task| {
            let recorded = non_empty_path(task.worktree_path.as_deref())?;
            let root = resolve_worktree_path(primary_root, recorded);
            if !root.is_dir() {
                return None;
            }
            let standing = lease_file_standing(&peek_lease_file(&root), task);
            (standing != "current" && !in_transfer(standing, task)).then(|| LeaseFileMismatch {
                task_id: task.id.clone(),
                agent: task.agent.clone(),
                fence_token: task.fence_token,
                lease_file: standing.to_owned(),
            })
        })
        .collect()
}

/// Names how a lease file relates to the claim in the ledger.
// @spec WCTL-REC-001, WCTL-REC-005
#[must_use]
pub fn lease_file_standing(found: &LeaseFile, task: &TaskRecord) -> &'static str {
    match found {
        LeaseFile::Missing => "missing",
        LeaseFile::Unreadable => "unreadable",
        LeaseFile::Present(lease) if lease.task_id != task.id => "other_task",
        LeaseFile::Present(lease) if lease.fence_token > task.fence_token => "ahead",
        LeaseFile::Present(lease) if lease.fence_token < task.fence_token => "behind",
        LeaseFile::Present(lease)
            if task
                .agent
                .as_deref()
                .is_none_or(|agent| agent == lease.agent) =>
        {
            "current"
        }
        LeaseFile::Present(_) => "other_agent",
    }
}

fn collect_expired_integration_leases(
    integrations: &[OpenIntegrationLease],
    now: i64,
) -> Vec<ExpiredIntegrationLease> {
    let mut expired = BTreeSet::new();
    for il in integrations {
        if il.expires_at <= now {
            expired.insert(ExpiredIntegrationLease {
                task_id: il.task_id.clone(),
                agent: il.agent.clone(),
                fence: il.fence,
                task_fence: il.task_fence,
                phase: il.phase.clone(),
                expires_at: il.expires_at,
                expired_seconds: now.saturating_sub(il.expires_at).max(0),
            });
        }
    }
    expired.into_iter().collect()
}

// @spec WCTL-DOC-003
fn assemble_report(
    now_epoch: i64,
    dag: DagDiagnostics,
    worktrees: WorktreeDiagnostics,
    leases: LeaseDiagnostics,
) -> DoctorReport {
    let mut findings = BTreeSet::new();
    append_dag_findings(&dag, &mut findings);
    append_worktree_findings(&worktrees, &mut findings);
    append_lease_findings(&leases, &mut findings);

    let mut report = DoctorReport {
        schema_version: 2,
        now_epoch,
        healthy: true,
        error_count: 0,
        warning_count: 0,
        dag,
        worktrees,
        leases,
        config: ConfigDiagnostics::default(),
        findings: findings.into_iter().collect(),
    };
    count_findings(&mut report);
    report
}

/// Adds the configuration finding, if any, and derives the totals from the findings.
fn count_findings(report: &mut DoctorReport) {
    report.findings.extend(config_finding(&report.config));
    report.findings.sort();
    let count = |severity| {
        let matching = |finding: &&DiagnosticFinding| finding.severity == severity;
        report.findings.iter().filter(matching).count()
    };
    let (errors, warnings) = (
        count(DiagnosticSeverity::Error),
        count(DiagnosticSeverity::Warning),
    );
    report.error_count = errors;
    report.warning_count = warnings;
    report.healthy = errors == 0 && warnings == 0;
}

fn append_dag_findings(dag: &DagDiagnostics, findings: &mut BTreeSet<DiagnosticFinding>) {
    for item in &dag.missing_dependencies {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Dag,
            code: "dag_missing_dependency".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "task `{}` depends on unknown task `{}`",
                item.task_id, item.missing_dependency_id
            ),
        });
    }
    for cycle in &dag.dependency_cycles {
        let chain = cycle.join(" -> ");
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Dag,
            code: "dag_dependency_cycle".to_owned(),
            task_id: cycle.first().cloned(),
            path: None,
            detail: format!("dependency cycle detected: {chain}"),
        });
    }
    for item in &dag.done_with_incomplete_dependencies {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Dag,
            code: "dag_done_incomplete_dependency".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "done task `{}` depends on `{}` which is `{}` (not done)",
                item.task_id, item.dependency_id, item.dependency_state
            ),
        });
    }
}

fn append_worktree_findings(
    worktrees: &WorktreeDiagnostics,
    findings: &mut BTreeSet<DiagnosticFinding>,
) {
    for item in &worktrees.missing_active_worktrees {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Worktree,
            code: "worktree_missing_active".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: Some(item.worktree_path.clone()),
            detail: format!(
                "{} task `{}` (agent={}) references missing worktree `{}`",
                item.state,
                item.task_id,
                item.agent.as_deref().unwrap_or("-"),
                item.worktree_path
            ),
        });
    }
    for item in &worktrees.unreadable_worktrees {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Worktree,
            code: "worktree_unreadable".to_owned(),
            task_id: item.task_id.clone(),
            path: Some(item.path.clone()),
            detail: format!("worktree `{}`: {}", item.path, item.reason),
        });
    }
    for item in &worktrees.prunable_done_worktrees {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Worktree,
            code: "worktree_prunable_done".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: Some(item.path.clone()),
            detail: format!(
                "clean worktree for done task `{}` at `{}` (`workctl gc-worktrees` shows whether it can be removed, and removes it only with `--apply`)",
                item.task_id, item.path
            ),
        });
    }
    for item in &worktrees.dirty_worktrees {
        let owner = item
            .task_id
            .as_deref()
            .map_or_else(|| "unmanaged".to_owned(), |id| format!("task `{id}`"));
        let hint = if item.being_published {
            "; a publication is updating it, so look again in a moment. If this stays, the publication was interrupted, and the next `integrate publish` or `mark-done` finishes it"
        } else {
            ""
        };
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Worktree,
            code: "worktree_dirty".to_owned(),
            task_id: item.task_id.clone(),
            path: Some(item.path.clone()),
            detail: format!(
                "worktree `{}` ({owner}, branch={}) has uncommitted changes{hint}",
                item.path,
                item.branch.as_deref().unwrap_or("-")
            ),
        });
    }
}

fn append_recovery_findings(leases: &LeaseDiagnostics, findings: &mut BTreeSet<DiagnosticFinding>) {
    for item in &leases.recovery_required {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Lease,
            code: "lease_recovery_required".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "task `{}` needs recovery ({}): {} (run `workctl recover {}`)",
                item.task_id, item.code, item.detail, item.task_id
            ),
        });
    }
    for item in &leases.lease_file_mismatches {
        let hint = if item.lease_file == "ahead" {
            "a claim or transfer was interrupted; run the same command again"
        } else {
            "write checks will be refused until the task is claimed or recovered again"
        };
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Lease,
            code: "lease_file_mismatch".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "lease file for `{}` is `{}` compared with ledger fence {}: {hint}",
                item.task_id, item.lease_file, item.fence_token
            ),
        });
    }
}

fn append_lease_findings(leases: &LeaseDiagnostics, findings: &mut BTreeSet<DiagnosticFinding>) {
    append_recovery_findings(leases, findings);
    for item in &leases.in_review_overlap {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Lease,
            code: "in_review_overlap".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!("task `{}` has a {}", item.task_id, item.detail),
        });
    }
    for item in &leases.expired_claimed_leases {
        let elapsed = item
            .expired_seconds
            .map_or_else(|| "unknown".to_owned(), |secs| format!("{secs}s"));
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Lease,
            code: "lease_expired_claimed".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "claimed task `{}` lease expired {elapsed} ago (agent={}, fence={}, reclaimable={})",
                item.task_id,
                item.agent.as_deref().unwrap_or("-"),
                item.fence_token,
                item.reclaimable
            ),
        });
    }
    // A task that waits for a reviewer is no finding: nothing is wrong, and every task does.
    for item in &leases.expired_integration_leases {
        findings.insert(DiagnosticFinding {
            severity: DiagnosticSeverity::Warning,
            category: DiagnosticCategory::Lease,
            code: "lease_expired_integration".to_owned(),
            task_id: Some(item.task_id.clone()),
            path: None,
            detail: format!(
                "integration lease for `{}` expired {}s ago (agent={}, fence={}, phase={})",
                item.task_id, item.expired_seconds, item.agent, item.fence, item.phase
            ),
        });
    }
}

/// Formats [`DoctorReport`] as a deterministic human-readable summary.
// @spec WCTL-DOC-003
pub fn format_doctor_text(report: &DoctorReport) -> Result<String> {
    let mut out = String::new();
    let status = if report.healthy {
        "HEALTHY"
    } else if report.error_count > 0 {
        "UNHEALTHY"
    } else {
        "WARNINGS"
    };
    writeln!(
        out,
        "workctl doctor: {status} (errors={}, warnings={})",
        report.error_count, report.warning_count
    )
    .context("failed to format doctor header")?;

    write_category_section(&mut out, "dag", DiagnosticCategory::Dag, &report.findings)?;
    write_category_section(
        &mut out,
        "worktrees",
        DiagnosticCategory::Worktree,
        &report.findings,
    )?;
    write_category_section(
        &mut out,
        "leases",
        DiagnosticCategory::Lease,
        &report.findings,
    )?;
    write_category_section(
        &mut out,
        "config",
        DiagnosticCategory::Config,
        &report.findings,
    )?;
    Ok(out)
}

fn write_category_section(
    out: &mut String,
    label: &str,
    category: DiagnosticCategory,
    findings: &[DiagnosticFinding],
) -> Result<()> {
    let items: Vec<&DiagnosticFinding> = findings
        .iter()
        .filter(|finding| finding.category == category)
        .collect();
    if items.is_empty() {
        writeln!(out, "  {label}: ok").context("failed to format ok doctor section")?;
        return Ok(());
    }
    let errors = items
        .iter()
        .filter(|finding| finding.severity == DiagnosticSeverity::Error)
        .count();
    let warnings = items.len().saturating_sub(errors);
    writeln!(out, "  {label}: {errors} error(s), {warnings} warning(s)")
        .context("failed to format doctor section summary")?;
    for item in items {
        let target = item.task_id.as_deref().unwrap_or("-");
        writeln!(
            out,
            "    [{}] {} | task={target} | {}",
            item.severity.label(),
            item.code,
            item.detail
        )
        .context("failed to format doctor finding")?;
    }
    Ok(())
}

/// Formats [`DoctorReport`] as deterministic pretty-printed JSON.
// @spec WCTL-DOC-003
pub fn format_doctor_json(report: &DoctorReport) -> Result<String> {
    let mut rendered = serde_json::to_string_pretty(report)?;
    rendered.push('\n');
    Ok(rendered)
}

/// Runs `workctl doctor`.
// @spec WCTL-DOC-001
// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
pub fn run(args: &DoctorArgs) -> Result<ExitCode> {
    let conn = read_ledger()?;
    let root = repo_root()?;
    let report = run_doctor(&conn, &root)?;
    let rendered = if args.json {
        format_doctor_json(&report)?
    } else {
        format_doctor_text(&report)?
    };
    output::report(&rendered)?;
    if args.strict && report.error_count > 0 {
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, init_schema, open_db};
    use crate::git::{run_git, write_text_file};
    use crate::integration;
    use rusqlite::params;

    const NOW: i64 = 1_700_000_000;

    fn open_test_db() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        integration::init_schema(&conn)?;
        Ok(conn)
    }

    fn seed(conn: &mut Connection, id: &str, deps: &[&str]) -> Result<()> {
        add_task(
            conn,
            &NewTaskSpec {
                id: id.to_owned(),
                segment: "workctl".to_owned(),
                title: format!("Task {id}"),
                scope_paths: vec![format!("crates/{}/**", id.to_lowercase())],
                depends_on: deps.iter().copied().map(str::to_owned).collect(),
                allow_hotspot: false,
            },
        )
    }

    fn evaluate_db(
        conn: &Connection,
        worktrees: &[ObservedWorktree],
        now: i64,
        existing_paths: &BTreeSet<PathBuf>,
    ) -> Result<DoctorReport> {
        let (tasks, integrations) = in_read_snapshot(conn, || {
            Ok((list_tasks(conn)?, load_open_integration_leases(conn)?))
        })?;
        Ok(evaluate_report(
            &tasks,
            diagnose_leases(&tasks, &integrations, &Observations::new(), now),
            worktrees,
            Path::new("/repo"),
            now,
            |path| existing_paths.contains(path),
        ))
    }

    // @spec WCTL-DOC-002
    // @spec WCTL-DOC-003
    #[test]
    fn diamond_dag_and_clean_workspace_report_healthy() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-1", &[])?;
        seed(&mut conn, "T-2", &["T-1"])?;
        seed(&mut conn, "T-3", &["T-1"])?;
        seed(&mut conn, "T-4", &["T-2", "T-3"])?;
        conn.execute("UPDATE tasks SET state = 'done' WHERE id = 'T-1'", [])?;

        let primary = ObservedWorktree {
            entry: WorktreeEntry {
                path: PathBuf::from("/repo"),
                role: WorktreeRole::Primary,
                head: WorktreeHead::Branch("main".to_owned()),
                is_locked: false,
                is_prunable: false,
            },
            exists_on_disk: true,
            is_clean: Some(true),
            unreadable: None,
            being_published: false,
            is_protected: false,
        };
        let report = evaluate_db(&conn, &[primary], NOW, &BTreeSet::new())?;
        assert!(report.healthy);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.warning_count, 0);
        assert_eq!(report.findings, Vec::new());

        let text = format_doctor_text(&report)?;
        assert!(text.contains("workctl doctor: HEALTHY (errors=0, warnings=0)"));
        Ok(())
    }

    // @spec WCTL-DOC-002
    // @spec WCTL-DOC-003
    #[test]
    fn dag_detects_missing_deps_cycles_and_done_incomplete_deps_deterministically() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-SELF", &["T-SELF"])?;
        seed(&mut conn, "T-CYC-B", &["T-CYC-A"])?;
        seed(&mut conn, "T-CYC-A", &["T-CYC-C"])?;
        seed(&mut conn, "T-CYC-C", &["T-CYC-B"])?;
        seed(&mut conn, "T-MISS", &["T-UNKNOWN-2", "T-UNKNOWN-1"])?;
        seed(&mut conn, "T-UP", &[])?;
        seed(&mut conn, "T-DONE-BAD", &["T-UP"])?;
        conn.execute(
            "UPDATE tasks SET state = 'done' WHERE id = 'T-DONE-BAD'",
            [],
        )?;

        let report = evaluate_db(&conn, &[], NOW, &BTreeSet::new())?;
        assert!(!report.healthy);
        assert_eq!(report.warning_count, 0);
        assert_eq!(
            report.dag.missing_dependencies,
            vec![
                MissingDependency {
                    task_id: "T-MISS".to_owned(),
                    missing_dependency_id: "T-UNKNOWN-1".to_owned(),
                },
                MissingDependency {
                    task_id: "T-MISS".to_owned(),
                    missing_dependency_id: "T-UNKNOWN-2".to_owned(),
                },
            ]
        );
        assert_eq!(
            report.dag.dependency_cycles,
            vec![
                vec![
                    "T-CYC-A".to_owned(),
                    "T-CYC-C".to_owned(),
                    "T-CYC-B".to_owned(),
                    "T-CYC-A".to_owned(),
                ],
                vec!["T-SELF".to_owned(), "T-SELF".to_owned()],
            ]
        );
        assert_eq!(
            report.dag.done_with_incomplete_dependencies,
            vec![DoneIncompleteDependency {
                task_id: "T-DONE-BAD".to_owned(),
                dependency_id: "T-UP".to_owned(),
                dependency_state: "ready".to_owned(),
            }]
        );
        assert_eq!(report.error_count, 5);
        Ok(())
    }

    // @spec WCTL-DOC-005
    #[test]
    fn a_checkout_that_was_being_removed_is_forgotten() {
        let here = std::env::temp_dir();
        let seen = |path: PathBuf| ObservedWorktree {
            entry: WorktreeEntry {
                path,
                role: WorktreeRole::Linked,
                head: WorktreeHead::Detached,
                is_locked: false,
                is_prunable: false,
            },
            exists_on_disk: true,
            is_clean: Some(false),
            unreadable: None,
            being_published: false,
            is_protected: false,
        };
        let gone = here.join("workctl-no-such-checkout");
        let mut observed = [seen(here), seen(gone)];
        forget_removed(&mut observed);
        assert_eq!(observed[0].is_clean, Some(false));
        assert_eq!(
            (observed[1].is_clean, observed[1].exists_on_disk),
            (None, false)
        );
    }

    /// What ended after `doctor` had read the worktrees and the ledger is no fault.
    // @spec WCTL-DOC-005
    #[test]
    fn work_that_ended_while_doctor_looked_is_no_fault() -> Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let base =
            std::env::temp_dir().join(format!("workctl-ended-{}-{stamp}", std::process::id()));
        let result = look_after_the_end(&base);
        std::fs::remove_dir_all(&base)?;
        result
    }

    fn look_after_the_end(base: &Path) -> Result<()> {
        let repo = base.join("repo");
        let common_dir = repo.join(".git");
        write_text_file(&repo.join("a.txt"), "base")?;
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["add", "."],
            &["commit", "-qm", "base"],
            &["worktree", "add", "-q", "--detach", "../wt-t-1"],
        ] {
            run_git(Some(&repo), args)?;
        }
        let tree = base.join("wt-t-1");
        write_text_file(&tree.join("a.txt"), "work of the new owner")?;

        // A publication that is over has left the checkout of the target branch clean.
        assert_eq!(look_past_publication(&repo), (true, false));
        assert_eq!(look_past_publication(&tree), (false, false));

        // Changes in a checkout that was still locked when Git listed it began after that.
        let mut entry = list_worktrees(&repo)?.pop().context("no worktree")?;
        let is_clean = |entry: &WorktreeEntry| {
            let found = inspect_when_complete(entry, &common_dir);
            found.transpose()
        };
        assert_eq!(is_clean(&entry)?, Some(false));
        entry.is_locked = true;
        assert_eq!(is_clean(&entry)?, None);

        // The lease file is missing. That is a fault only for the owner whom the ledger still names.
        let mut conn = open_db(&common_dir)?;
        init_schema(&conn)?;
        seed(&mut conn, "T-1", &[])?;
        conn.execute(
            "UPDATE tasks SET state = 'claimed', fence_token = 1, worktree_path = '../wt-t-1'",
            [],
        )?;
        let tasks = list_tasks(&conn)?;
        let found = compare_lease_files(&tasks, &repo, &common_dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lease_file, "missing");
        conn.execute("UPDATE tasks SET fence_token = 2", [])?;
        let found = compare_lease_files(&tasks, &repo, &common_dir);
        assert_eq!(found, []);
        Ok(())
    }

    // @spec WCTL-DOC-002
    // @spec WCTL-DOC-003
    #[test]
    fn worktree_hygiene_classifies_prunable_done_dirty_and_missing_active() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-DONE", &[])?;
        seed(&mut conn, "T-DIRTY", &[])?;
        seed(&mut conn, "T-MISSING-WT", &[])?;
        seed(&mut conn, "T-OK-WT", &[])?;

        conn.execute(
            "UPDATE tasks SET state = 'done', branch = 'task/t-done', worktree_path = '/wt-t-done' WHERE id = 'T-DONE'",
            [],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'done', branch = 'task/t-dirty', worktree_path = '/wt-t-dirty' WHERE id = 'T-DIRTY'",
            [],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'claimed', agent = 'ghost', fence_token = 1, lease_expires_at = ?1, branch = 'task/t-missing-wt', worktree_path = '/wt-missing' WHERE id = 'T-MISSING-WT'",
            params![NOW + 600],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'claimed', agent = 'live', fence_token = 1, lease_expires_at = ?1, branch = 'task/t-ok-wt', worktree_path = '/wt-ok' WHERE id = 'T-OK-WT'",
            params![NOW + 600],
        )?;

        let worktrees = vec![
            ObservedWorktree {
                entry: WorktreeEntry {
                    path: PathBuf::from("/wt-t-done"),
                    role: WorktreeRole::Linked,
                    head: WorktreeHead::Branch("task/t-done".to_owned()),
                    is_locked: false,
                    is_prunable: false,
                },
                exists_on_disk: true,
                is_clean: Some(true),
                unreadable: None,
                being_published: false,
                is_protected: false,
            },
            ObservedWorktree {
                entry: WorktreeEntry {
                    path: PathBuf::from("/wt-t-dirty"),
                    role: WorktreeRole::Linked,
                    head: WorktreeHead::Branch("task/t-dirty".to_owned()),
                    is_locked: false,
                    is_prunable: false,
                },
                exists_on_disk: true,
                is_clean: Some(false),
                unreadable: None,
                being_published: false,
                is_protected: false,
            },
        ];
        let existing = BTreeSet::from([PathBuf::from("/wt-ok")]);
        let report = evaluate_db(&conn, &worktrees, NOW, &existing)?;

        assert!(!report.healthy);
        assert_eq!(report.error_count, 1);
        assert_eq!(report.warning_count, 2);
        assert_eq!(report.worktrees.prunable_done_worktrees.len(), 1);
        assert_eq!(
            report.worktrees.prunable_done_worktrees[0].task_id,
            "T-DONE"
        );
        assert_eq!(report.worktrees.dirty_worktrees.len(), 1);
        assert_eq!(
            report.worktrees.dirty_worktrees[0].task_id.as_deref(),
            Some("T-DIRTY")
        );
        assert_eq!(report.worktrees.missing_active_worktrees.len(), 1);
        assert_eq!(
            report.worktrees.missing_active_worktrees[0].task_id,
            "T-MISSING-WT"
        );
        Ok(())
    }

    // @spec WCTL-DOC-002
    // @spec WCTL-DOC-003
    #[test]
    fn lease_health_reports_expired_claims_unintegrated_reviews_and_expired_integrations()
    -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-EXP-CLAIM", &[])?;
        seed(&mut conn, "T-ORPHAN-REV", &[])?;
        seed(&mut conn, "T-LIVE-REV", &[])?;
        seed(&mut conn, "T-EXP-INT", &[])?;

        conn.execute(
            "UPDATE tasks SET state = 'claimed', agent = 'stale', fence_token = 2, lease_expires_at = ?1 WHERE id = 'T-EXP-CLAIM'",
            params![NOW - 120],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'in_review', agent = 'author-1', fence_token = 1, branch = 'task/t-orphan-rev' WHERE id = 'T-ORPHAN-REV'",
            [],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'in_review', agent = 'author-2', fence_token = 3, branch = 'task/t-live-rev' WHERE id = 'T-LIVE-REV'",
            [],
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'in_review', agent = 'author-3', fence_token = 1, branch = 'task/t-exp-int' WHERE id = 'T-EXP-INT'",
            [],
        )?;
        conn.execute(
            "INSERT INTO integration_leases (
                task_id, agent, fence, task_fence, source_branch, source_oid,
                base_oid, candidate_oid, expires_at, phase, attempt
             ) VALUES
             ('T-LIVE-REV', 'rev-ok', 1, 3, 'task/t-live-rev', 's', 'b', 'c', ?1, 'checking', 1),
             ('T-EXP-INT', 'rev-stale', 2, 1, 'task/t-exp-int', 's', 'b', 'c', ?2, 'claimed', 1)",
            params![NOW + 500, NOW - 45],
        )?;

        let report = evaluate_db(&conn, &[], NOW, &BTreeSet::new())?;
        assert!(!report.healthy);
        assert_eq!(report.error_count, 0);
        assert_eq!(report.leases.expired_claimed_leases.len(), 1);
        assert_eq!(
            report.leases.expired_claimed_leases[0].task_id,
            "T-EXP-CLAIM"
        );
        assert_eq!(
            report.leases.expired_claimed_leases[0].expired_seconds,
            Some(120)
        );
        assert!(report.leases.expired_claimed_leases[0].reclaimable);

        let unintegrated_ids: Vec<&str> = report
            .leases
            .unintegrated_in_review_tasks
            .iter()
            .map(|item| item.task_id.as_str())
            .collect();
        assert_eq!(unintegrated_ids, vec!["T-EXP-INT", "T-ORPHAN-REV"]);

        assert_eq!(report.leases.expired_integration_leases.len(), 1);
        assert_eq!(
            report.leases.expired_integration_leases[0].task_id,
            "T-EXP-INT"
        );
        assert_eq!(
            report.leases.expired_integration_leases[0].expired_seconds,
            45
        );
        // The expired claim and the expired review. Waiting for a reviewer is no reason to worry.
        let codes: Vec<&str> = report.findings.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(
            codes,
            ["lease_expired_claimed", "lease_expired_integration"]
        );
        assert_eq!(report.warning_count, 2);
        Ok(())
    }

    // @spec WCTL-DOC-001
    #[test]
    fn legacy_database_without_integration_leases_runs_doctor_without_migration() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        seed(&mut conn, "T-REV", &[])?;
        conn.execute(
            "UPDATE tasks SET state = 'in_review' WHERE id = 'T-REV'",
            [],
        )?;

        let report = evaluate_db(&conn, &[], NOW, &BTreeSet::new())?;
        // The task only waits for a reviewer.
        assert!(report.healthy && report.findings.is_empty());
        assert_eq!(report.leases.unintegrated_in_review_tasks.len(), 1);
        assert_eq!(
            report.leases.unintegrated_in_review_tasks[0].task_id,
            "T-REV"
        );
        assert!(!crate::db::table_exists(&conn, "integration_leases")?);
        Ok(())
    }
}
