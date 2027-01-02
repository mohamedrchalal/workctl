//! Single authoritative read-only readiness and blocker evaluator shared across
//! `claim`, `ready`, `explain`, `summary`, and `dashboard`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde::Serialize;

use crate::checkout::{
    BEING_CLAIMED, ChangeCounts, Checkout, CheckoutStatus, Observations, observe, observe_some,
};
use crate::db::{TaskRecord, list_tasks, now_epoch_secs, read_ledger, table_exists};
use crate::git::{repo_root, show_path};
use crate::integration::{is_closed, is_open};
use crate::output;
use crate::scope::find_all_scope_overlaps;

#[derive(Debug, clap::Args)]
pub struct ReadyArgs {
    /// Include all tasks (claimable and blocked/non-claimable) with blocker explanations.
    #[arg(long, default_value_t = false, conflicts_with = "task")]
    all: bool,
    /// Explain readiness and blockers for a single task ID.
    #[arg(long)]
    task: Option<String>,
    /// Emit deterministic machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[derive(Debug, clap::Args)]
pub struct ExplainArgs {
    /// Task ID to explain.
    id: String,
    /// Emit deterministic machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

/// Code of the `recovery` blocker for commits on a branch that the ledger never recorded.
pub const UNRECORDED_BRANCH: &str = "unrecorded_branch";

/// Open integration lease row observed from `integration_leases`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenIntegrationLease {
    pub task_id: String,
    pub agent: String,
    pub fence: i64,
    pub task_fence: i64,
    pub phase: String,
    pub expires_at: i64,
}

/// Kind of active lease holding a conflicting scope or hotspot lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    Task,
    Integration,
}

impl LeaseKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Integration => "integration",
        }
    }
}

/// Overall claimability classification for a task at a single observation epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    ExpiredReclaimable,
    RecoveryRequired,
    Blocked,
    ActiveLease,
    InReview,
    Done,
}

impl ReadinessStatus {
    /// Uppercase label used by text output.
    pub const fn as_label(self) -> &'static str {
        match self {
            Self::Ready => "READY",
            Self::ExpiredReclaimable => "EXPIRED-RECLAIMABLE",
            Self::RecoveryRequired => "RECOVERY-REQUIRED",
            Self::Blocked => "BLOCKED",
            Self::ActiveLease => "ACTIVE-LEASE",
            Self::InReview => "IN-REVIEW",
            Self::Done => "DONE",
        }
    }

    const fn as_snake(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::ExpiredReclaimable => "expired_reclaimable",
            Self::RecoveryRequired => "recovery_required",
            Self::Blocked => "blocked",
            Self::ActiveLease => "active_lease",
            Self::InReview => "in_review",
            Self::Done => "done",
        }
    }
}

/// Overlapping glob pair between a target task and an active lease holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeOverlap {
    pub task_scope: String,
    pub conflicting_scope: String,
}

/// Authoritative blocker explaining why a task cannot currently be claimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadinessBlocker {
    State {
        state: String,
        agent: Option<String>,
        fence_token: Option<i64>,
        lease_expires_at: Option<i64>,
        lease_remaining_seconds: Option<i64>,
        detail: String,
    },
    Dependency {
        task_id: String,
        state: String,
        agent: Option<String>,
        detail: String,
    },
    Scope {
        task_id: String,
        lease_kind: LeaseKind,
        agent: Option<String>,
        fence_token: i64,
        lease_expires_at: i64,
        lease_remaining_seconds: i64,
        integration_phase: Option<String>,
        overlaps: Vec<ScopeOverlap>,
        detail: String,
    },
    Hotspot {
        task_id: String,
        lease_kind: LeaseKind,
        agent: Option<String>,
        fence_token: i64,
        lease_expires_at: i64,
        lease_remaining_seconds: i64,
        integration_phase: Option<String>,
        detail: String,
    },
    /// The task's checkout must be inspected with `workctl recover` before anyone claims it.
    Recovery {
        code: String,
        resumable: bool,
        changes: ChangeCounts,
        detail: String,
    },
    /// The repository's configuration must be repaired before anyone takes a task.
    Config { code: String, detail: String },
}

/// Something to know before working on a task. It never decides whether the task can be claimed.
// @spec WCTL-READY-004
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadinessWarning {
    /// Another task that waits for a review changes the same files. It holds no lease, so whichever
    /// lands second may have to be merged by hand.
    InReviewOverlap {
        task_id: String,
        agent: Option<String>,
        overlaps: Vec<ScopeOverlap>,
        detail: String,
    },
}

/// Complete read-only readiness evaluation for one task at a single observation epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskReadiness {
    pub now_epoch: i64,
    pub id: String,
    pub segment: String,
    pub title: String,
    pub state: String,
    pub status: ReadinessStatus,
    pub claimable: bool,
    pub expired: bool,
    pub allow_hotspot: bool,
    pub scope_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub lease_expires_at: Option<i64>,
    pub lease_remaining_seconds: Option<i64>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub blockers: Vec<ReadinessBlocker>,
    pub warnings: Vec<ReadinessWarning>,
}

/// Deterministic JSON envelope emitted by `workctl ready [--all] --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadyReport {
    pub now_epoch: i64,
    pub include_all: bool,
    pub tasks: Vec<TaskReadiness>,
}

#[derive(Debug, Clone, Copy)]
struct ActiveHolder<'a> {
    task: &'a TaskRecord,
    lease_kind: LeaseKind,
    agent: Option<&'a str>,
    fence_token: i64,
    expires_at: i64,
    integration_phase: Option<&'a str>,
}

/// Returns `true` when `task` holds an active unexpired claim lease at `now`.
// @spec WCTL-READY-001, WCTL-READY-003
#[must_use]
pub fn is_active_task_claim(task: &TaskRecord, now: i64) -> bool {
    task.state == "claimed" && task.lease_expires_at.is_some_and(|exp| exp > now)
}

/// Loads open integration leases without mutating the database, whether or not they have expired.
/// Returns an empty list if `integration_leases` does not exist yet.
// @spec WCTL-READY-001, WCTL-READY-002, WCTL-READY-003
pub fn load_open_integration_leases(conn: &Connection) -> Result<Vec<OpenIntegrationLease>> {
    if !table_exists(conn, "integration_leases")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT task_id, agent, fence, task_fence, phase, expires_at
         FROM integration_leases
         ORDER BY task_id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut open = Vec::new();
    while let Some(row) = rows.next()? {
        // A review can still be live if nobody can tell its phase, so it is not left out.
        let unclear = || {
            let task = row.get::<_, String>(0).unwrap_or_default();
            format!(
                "the ledger is damaged: it is not known whether the review of `{task}` is still open"
            )
        };
        let phase: String = row.get(4).with_context(unclear)?;
        // Nothing else of a closed review is read, so damage in it stops nobody.
        if is_closed(&phase) {
            continue;
        }
        if !is_open(&phase) {
            bail!("{}: there is no phase `{phase}`", unclear());
        }
        open.push(OpenIntegrationLease {
            task_id: row.get(0)?,
            agent: row.get(1)?,
            fence: row.get(2)?,
            task_fence: row.get(3)?,
            phase,
            expires_at: row.get(5)?,
        });
    }
    Ok(open)
}

/// Evaluates readiness for all tasks at the current epoch second, including their checkouts.
// @spec WCTL-READY-001, WCTL-READY-002, WCTL-REC-002
pub fn evaluate_queue(conn: &Connection, cwd: &Path) -> Result<(i64, Vec<TaskReadiness>)> {
    let now = now_epoch_secs()?;
    let (tasks, integrations) = read_queue(conn)?;
    let checkouts = observe(cwd, conn, &tasks, now);
    Ok((now, evaluate_all(&tasks, &integrations, &checkouts, now)))
}

/// Reads all tasks and open reviews as they were at one moment.
fn read_queue(conn: &Connection) -> Result<(Vec<TaskRecord>, Vec<OpenIntegrationLease>)> {
    in_read_snapshot(conn, || {
        Ok((list_tasks(conn)?, load_open_integration_leases(conn)?))
    })
}

/// Evaluates ledger rows at `now` inside one consistent read snapshot, without any checkout.
// @spec WCTL-READY-001, WCTL-READY-002
#[cfg(test)]
pub fn evaluate_queue_at(conn: &Connection, now: i64) -> Result<Vec<TaskReadiness>> {
    in_read_snapshot(conn, || {
        let tasks = list_tasks(conn)?;
        let integrations = load_open_integration_leases(conn)?;
        Ok(evaluate_all(
            &tasks,
            &integrations,
            &Observations::new(),
            now,
        ))
    })
}

/// Evaluates readiness for one task by ID at the current epoch second, including its checkout. The
/// checkouts of the others say nothing about it, so nobody waits for a look at them.
// @spec WCTL-READY-001, WCTL-READY-002, WCTL-READY-006
pub fn explain_task(conn: &Connection, cwd: &Path, id: &str) -> Result<TaskReadiness> {
    let now = now_epoch_secs()?;
    let (tasks, integrations) = read_queue(conn)?;
    let task = tasks
        .iter()
        .find(|task| task.id == id)
        .with_context(|| format!("task `{id}` not found"))?;
    let checkouts = observe_some(cwd, conn, std::slice::from_ref(task), &tasks, now);
    Ok(evaluate_task(task, &tasks, &integrations, &checkouts, now))
}

/// Evaluates one ledger row by ID at `now`, without its checkout.
// @spec WCTL-READY-001, WCTL-READY-002
#[cfg(test)]
pub fn explain_task_at(conn: &Connection, id: &str, now: i64) -> Result<TaskReadiness> {
    let all = evaluate_queue_at(conn, now)?;
    all.into_iter()
        .find(|eval| eval.id == id)
        .with_context(|| format!("task `{id}` not found"))
}

/// Evaluates all tasks deterministically ordered by `id ASC`.
// @spec WCTL-READY-001, WCTL-READY-003
#[must_use]
pub fn evaluate_all(
    tasks: &[TaskRecord],
    integrations: &[OpenIntegrationLease],
    checkouts: &Observations,
    now: i64,
) -> Vec<TaskReadiness> {
    let by_id: BTreeMap<&str, &TaskRecord> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let open_by_task: BTreeMap<&str, &OpenIntegrationLease> = integrations
        .iter()
        .map(|il| (il.task_id.as_str(), il))
        .collect();
    let holders = collect_active_holders(&by_id, &open_by_task, now);
    by_id
        .values()
        .map(|task| {
            let checkout = checkouts.get(&task.id);
            evaluate_one(task, &by_id, &open_by_task, &holders, checkout, now)
        })
        .collect()
}

/// Evaluates a single task against the full queue snapshot at `now`.
// @spec WCTL-READY-001, WCTL-READY-003
#[must_use]
pub fn evaluate_task(
    task: &TaskRecord,
    all_tasks: &[TaskRecord],
    integrations: &[OpenIntegrationLease],
    checkouts: &Observations,
    now: i64,
) -> TaskReadiness {
    let by_id: BTreeMap<&str, &TaskRecord> = all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let open_by_task: BTreeMap<&str, &OpenIntegrationLease> = integrations
        .iter()
        .map(|il| (il.task_id.as_str(), il))
        .collect();
    let holders = collect_active_holders(&by_id, &open_by_task, now);
    let checkout = checkouts.get(&task.id);
    evaluate_one(task, &by_id, &open_by_task, &holders, checkout, now)
}

pub(crate) fn in_read_snapshot<T>(
    conn: &Connection,
    read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if !conn.is_autocommit() {
        return read();
    }
    let tx = conn.unchecked_transaction()?;
    let value = read()?;
    tx.commit()?;
    Ok(value)
}

fn collect_active_holders<'a>(
    by_id: &BTreeMap<&'a str, &'a TaskRecord>,
    open_by_task: &BTreeMap<&'a str, &'a OpenIntegrationLease>,
    now: i64,
) -> Vec<ActiveHolder<'a>> {
    let mut holders = Vec::new();
    for task in by_id.values() {
        if let Some(holder) = active_holder_for_task(task, open_by_task, now) {
            holders.push(holder);
        }
    }
    holders
}

fn active_holder_for_task<'a>(
    task: &'a TaskRecord,
    open_by_task: &BTreeMap<&'a str, &'a OpenIntegrationLease>,
    now: i64,
) -> Option<ActiveHolder<'a>> {
    if is_active_task_claim(task, now) {
        let expires_at = task.lease_expires_at?;
        return Some(ActiveHolder {
            task,
            lease_kind: LeaseKind::Task,
            agent: task.agent.as_deref(),
            fence_token: task.fence_token,
            expires_at,
            integration_phase: None,
        });
    }
    let il = live_integration_for_task(task, open_by_task, now)?;
    Some(ActiveHolder {
        task,
        lease_kind: LeaseKind::Integration,
        agent: Some(il.agent.as_str()),
        fence_token: il.fence,
        expires_at: il.expires_at,
        integration_phase: Some(il.phase.as_str()),
    })
}

/// Returns the review of `task` that somebody is working on at `now`.
// @spec WCTL-INT-008
pub fn find_live_review(
    conn: &Connection,
    task: &TaskRecord,
    now: i64,
) -> Result<Option<OpenIntegrationLease>> {
    let open = load_open_integration_leases(conn)?;
    let by_task = open.iter().map(|il| (il.task_id.as_str(), il)).collect();
    Ok(live_integration_for_task(task, &by_task, now).cloned())
}

/// Picks the review of `task` that is live at `now`. One of an earlier submission does not count.
pub(crate) fn live_integration_for_task<'a>(
    task: &TaskRecord,
    open_by_task: &BTreeMap<&'a str, &'a OpenIntegrationLease>,
    now: i64,
) -> Option<&'a OpenIntegrationLease> {
    if task.state != "in_review" {
        return None;
    }
    open_by_task
        .get(task.id.as_str())
        .copied()
        .filter(|il| il.task_fence == task.fence_token && il.expires_at > now)
}

fn evaluate_one(
    task: &TaskRecord,
    by_id: &BTreeMap<&str, &TaskRecord>,
    open_by_task: &BTreeMap<&str, &OpenIntegrationLease>,
    holders: &[ActiveHolder<'_>],
    checkout: Option<&Checkout>,
    now: i64,
) -> TaskReadiness {
    let expired = task.state == "claimed" && !is_active_task_claim(task, now);
    let mut blockers = Vec::new();
    let eligible_state = task.state == "ready" || expired;

    if !eligible_state {
        blockers.push(build_state_blocker(task, open_by_task, now));
    }
    if eligible_state {
        blockers.extend(checkout.and_then(build_config_blocker));
        blockers.extend(checkout.and_then(|found| build_claim_blocker(task, found)));
        blockers.extend(checkout.and_then(build_recovery_blocker));
        blockers.extend(checkout.and_then(build_branch_blocker));
    }
    if eligible_state || task.state == "blocked" {
        append_dependency_blockers(task, by_id, &mut blockers);
        append_lease_conflict_blockers(task, holders, now, &mut blockers);
    }

    let claimable = eligible_state && blockers.is_empty();
    let status = classify_status(task, expired, claimable, &blockers);
    let lease_remaining_seconds = task
        .lease_expires_at
        .map(|exp| exp.saturating_sub(now).max(0));

    TaskReadiness {
        now_epoch: now,
        id: task.id.clone(),
        segment: task.segment.clone(),
        title: task.title.clone(),
        state: task.state.clone(),
        status,
        claimable,
        expired,
        allow_hotspot: task.allow_hotspot,
        scope_paths: task.scope_paths.clone(),
        depends_on: task.depends_on.clone(),
        agent: task.agent.clone(),
        fence_token: task.fence_token,
        lease_expires_at: task.lease_expires_at,
        lease_remaining_seconds,
        branch: task.branch.clone(),
        worktree_path: task.worktree_path.clone(),
        blockers,
        warnings: find_review_overlaps(task, by_id, open_by_task, now),
    }
}

/// Finds tasks that wait for a review and change the same files as `task`. A live review is a
/// blocker instead, and a task that depends on the one in review starts after it anyway.
// @spec WCTL-READY-004
fn find_review_overlaps(
    task: &TaskRecord,
    by_id: &BTreeMap<&str, &TaskRecord>,
    open_by_task: &BTreeMap<&str, &OpenIntegrationLease>,
    now: i64,
) -> Vec<ReadinessWarning> {
    if !matches!(task.state.as_str(), "ready" | "claimed") {
        return Vec::new();
    }
    by_id
        .values()
        .filter(|other| other.state == "in_review" && other.id != task.id)
        .filter(|other| live_integration_for_task(other, open_by_task, now).is_none())
        .filter_map(|other| {
            let pairs = find_all_scope_overlaps(&task.scope_paths, &other.scope_paths);
            (!pairs.is_empty() && !depends_on(task, &other.id, by_id))
                .then(|| build_review_warning(other, to_overlaps(pairs)))
        })
        .collect()
}

/// Returns `true` if `task` waits for `wanted`, directly or through other tasks.
fn depends_on(task: &TaskRecord, wanted: &str, by_id: &BTreeMap<&str, &TaskRecord>) -> bool {
    let mut seen = BTreeSet::new();
    let mut open: Vec<&str> = task.depends_on.iter().map(String::as_str).collect();
    while let Some(id) = open.pop() {
        if id == wanted {
            return true;
        }
        if seen.insert(id)
            && let Some(next) = by_id.get(id)
        {
            open.extend(next.depends_on.iter().map(String::as_str));
        }
    }
    false
}

fn build_review_warning(other: &TaskRecord, overlaps: Vec<ScopeOverlap>) -> ReadinessWarning {
    ReadinessWarning::InReviewOverlap {
        task_id: other.id.clone(),
        agent: other.agent.clone(),
        detail: format!(
            "scope overlap with {}, which waits for a review (agent={}): {}",
            other.id,
            other.agent.as_deref().unwrap_or("-"),
            format_overlap_pairs(&overlaps)
        ),
        overlaps,
    }
}

/// Reports a configuration that cannot be used, before anything else about the task.
// @spec WCTL-CFG-009
fn build_config_blocker(checkout: &Checkout) -> Option<ReadinessBlocker> {
    let problem = checkout.config_problem.as_ref()?;
    Some(ReadinessBlocker::Config {
        code: problem.code.to_owned(),
        detail: problem.detail.clone(),
    })
}

/// Reports a task that somebody was claiming while this command looked. Nothing is wrong with it.
// @spec WCTL-READY-005
fn build_claim_blocker(task: &TaskRecord, checkout: &Checkout) -> Option<ReadinessBlocker> {
    let problem = checkout.problem.as_ref()?;
    (problem.code == BEING_CLAIMED).then(|| ReadinessBlocker::State {
        state: task.state.clone(),
        // Whoever claims it is not in the ledger that was read.
        agent: None,
        fence_token: Some(task.fence_token),
        lease_expires_at: None,
        lease_remaining_seconds: None,
        detail: problem.detail.clone(),
    })
}

/// Turns an observed checkout into a blocker, unless an ordinary claim can use it safely.
// @spec WCTL-REC-002, WCTL-REC-004
fn build_recovery_blocker(checkout: &Checkout) -> Option<ReadinessBlocker> {
    if matches!(
        checkout.status,
        CheckoutStatus::Absent | CheckoutStatus::Clean
    ) {
        return None;
    }
    let problem = checkout.problem.as_ref()?;
    if problem.code == BEING_CLAIMED {
        return None;
    }
    Some(ReadinessBlocker::Recovery {
        code: problem.code.to_owned(),
        resumable: checkout.resumable(),
        changes: checkout.changes,
        detail: problem.detail.clone(),
    })
}

/// Reports commits that a claim would silently make part of the submission.
// @spec WCTL-LEASE-007
fn build_branch_blocker(checkout: &Checkout) -> Option<ReadinessBlocker> {
    let found = checkout.unrecorded.as_ref()?;
    let place = checkout
        .observed_path
        .as_ref()
        .map_or_else(String::new, |path| {
            format!(" and is checked out at `{}`", show_path(path))
        });
    let alias = if found.branch == checkout.expected_branch {
        String::new()
    } else {
        format!(
            "is the same as `{}` on this disk and ",
            checkout.expected_branch
        )
    };
    Some(ReadinessBlocker::Recovery {
        code: UNRECORDED_BRANCH.to_owned(),
        resumable: false,
        changes: checkout.changes,
        detail: format!(
            "the ledger has no record of branch `{}`, which {alias}has {}{place}",
            found.branch,
            found.describe()
        ),
    })
}

fn classify_status(
    task: &TaskRecord,
    expired: bool,
    claimable: bool,
    blockers: &[ReadinessBlocker],
) -> ReadinessStatus {
    if claimable {
        if expired {
            return ReadinessStatus::ExpiredReclaimable;
        }
        return ReadinessStatus::Ready;
    }
    if blockers
        .iter()
        .any(|blocker| matches!(blocker, ReadinessBlocker::Recovery { .. }))
    {
        return ReadinessStatus::RecoveryRequired;
    }
    match task.state.as_str() {
        "claimed" if !expired => ReadinessStatus::ActiveLease,
        "in_review" => ReadinessStatus::InReview,
        "done" => ReadinessStatus::Done,
        _ => ReadinessStatus::Blocked,
    }
}

fn build_state_blocker(
    task: &TaskRecord,
    open_by_task: &BTreeMap<&str, &OpenIntegrationLease>,
    now: i64,
) -> ReadinessBlocker {
    match task.state.as_str() {
        "claimed" => {
            let ttl = task
                .lease_expires_at
                .map(|exp| exp.saturating_sub(now).max(0));
            let agent = task.agent.as_deref().unwrap_or("-");
            let ttl_text = ttl.map_or_else(|| "-".to_owned(), |secs| format!("{secs}s"));
            ReadinessBlocker::State {
                state: task.state.clone(),
                agent: task.agent.clone(),
                fence_token: Some(task.fence_token),
                lease_expires_at: task.lease_expires_at,
                lease_remaining_seconds: ttl,
                detail: format!(
                    "task has active lease held by {agent} (fence={}, ttl={ttl_text})",
                    task.fence_token
                ),
            }
        }
        "in_review" => build_in_review_state_blocker(task, open_by_task, now),
        "done" => ReadinessBlocker::State {
            state: task.state.clone(),
            agent: task.agent.clone(),
            fence_token: Some(task.fence_token),
            lease_expires_at: None,
            lease_remaining_seconds: None,
            detail: "task is already done".to_owned(),
        },
        "blocked" => ReadinessBlocker::State {
            state: task.state.clone(),
            agent: task.agent.clone(),
            fence_token: Some(task.fence_token),
            lease_expires_at: None,
            lease_remaining_seconds: None,
            // @spec WCTL-HAND-005, WCTL-HAND-006
            detail: format!(
                "blocked by {}: {}. {}",
                crate::output::visible(task.agent.as_deref().unwrap_or("-")),
                crate::output::visible(task.summary.as_deref().unwrap_or("no reason recorded")),
                crate::db::next_step(task)
            ),
        },
        other => ReadinessBlocker::State {
            state: other.to_owned(),
            agent: task.agent.clone(),
            fence_token: Some(task.fence_token),
            lease_expires_at: task.lease_expires_at,
            lease_remaining_seconds: None,
            detail: format!("task is in non-claimable state `{other}`"),
        },
    }
}

fn build_in_review_state_blocker(
    task: &TaskRecord,
    open_by_task: &BTreeMap<&str, &OpenIntegrationLease>,
    now: i64,
) -> ReadinessBlocker {
    if let Some(il) = live_integration_for_task(task, open_by_task, now) {
        let ttl = il.expires_at.saturating_sub(now).max(0);
        return ReadinessBlocker::State {
            state: task.state.clone(),
            agent: Some(il.agent.clone()),
            fence_token: Some(il.fence),
            lease_expires_at: Some(il.expires_at),
            lease_remaining_seconds: Some(ttl),
            detail: format!(
                "task is in_review under integration lease (phase={}, agent={}, fence={}, ttl={ttl}s)",
                il.phase, il.agent, il.fence
            ),
        };
    }
    ReadinessBlocker::State {
        state: task.state.clone(),
        agent: task.agent.clone(),
        fence_token: Some(task.fence_token),
        lease_expires_at: None,
        lease_remaining_seconds: None,
        detail: "task is in_review awaiting integration".to_owned(),
    }
}

fn append_dependency_blockers(
    task: &TaskRecord,
    by_id: &BTreeMap<&str, &TaskRecord>,
    blockers: &mut Vec<ReadinessBlocker>,
) {
    let unique_deps: BTreeSet<&str> = task.depends_on.iter().map(String::as_str).collect();
    for dep_id in unique_deps {
        match by_id.get(dep_id).copied() {
            None => blockers.push(ReadinessBlocker::Dependency {
                task_id: dep_id.to_owned(),
                state: "missing".to_owned(),
                agent: None,
                detail: format!("dependency `{dep_id}` is missing"),
            }),
            Some(dep) if dep.state != "done" => blockers.push(ReadinessBlocker::Dependency {
                task_id: dep.id.clone(),
                state: dep.state.clone(),
                agent: dep.agent.clone(),
                detail: format!("dependency `{}` is {}", dep.id, dep.state),
            }),
            Some(_) => {}
        }
    }
}

fn append_lease_conflict_blockers(
    task: &TaskRecord,
    holders: &[ActiveHolder<'_>],
    now: i64,
    blockers: &mut Vec<ReadinessBlocker>,
) {
    for holder in holders {
        if holder.task.id == task.id {
            continue;
        }
        let ttl = holder.expires_at.saturating_sub(now).max(0);
        let pairs = find_all_scope_overlaps(&task.scope_paths, &holder.task.scope_paths);
        if !pairs.is_empty() {
            blockers.push(build_scope_blocker(holder, ttl, pairs));
        }
        if task.allow_hotspot && holder.task.allow_hotspot {
            blockers.push(build_hotspot_blocker(holder, ttl));
        }
    }
}

fn to_overlaps(pairs: Vec<(String, String)>) -> Vec<ScopeOverlap> {
    pairs
        .into_iter()
        .map(|(task_scope, conflicting_scope)| ScopeOverlap {
            task_scope,
            conflicting_scope,
        })
        .collect()
}

fn build_scope_blocker(
    holder: &ActiveHolder<'_>,
    ttl: i64,
    pairs: Vec<(String, String)>,
) -> ReadinessBlocker {
    let overlaps = to_overlaps(pairs);
    let pairs_desc = format_overlap_pairs(&overlaps);
    let agent = holder.agent.unwrap_or("-");
    let lease_label = holder.lease_kind.as_str();
    let detail = format!(
        "scope overlap with active {lease_label} lease on {} (agent={agent}, ttl={ttl}s): {pairs_desc}",
        holder.task.id
    );
    ReadinessBlocker::Scope {
        task_id: holder.task.id.clone(),
        lease_kind: holder.lease_kind,
        agent: holder.agent.map(str::to_owned),
        fence_token: holder.fence_token,
        lease_expires_at: holder.expires_at,
        lease_remaining_seconds: ttl,
        integration_phase: holder.integration_phase.map(str::to_owned),
        overlaps,
        detail,
    }
}

fn build_hotspot_blocker(holder: &ActiveHolder<'_>, ttl: i64) -> ReadinessBlocker {
    let agent = holder.agent.unwrap_or("-");
    let lease_label = holder.lease_kind.as_str();
    let detail = format!(
        "hotspot lock held by active {lease_label} lease on {} (agent={agent}, ttl={ttl}s)",
        holder.task.id
    );
    ReadinessBlocker::Hotspot {
        task_id: holder.task.id.clone(),
        lease_kind: holder.lease_kind,
        agent: holder.agent.map(str::to_owned),
        fence_token: holder.fence_token,
        lease_expires_at: holder.expires_at,
        lease_remaining_seconds: ttl,
        integration_phase: holder.integration_phase.map(str::to_owned),
        detail,
    }
}

/// Formats overlapping scope glob pairs as `left <-> right, ...`.
#[must_use]
pub fn format_overlap_pairs(overlaps: &[ScopeOverlap]) -> String {
    overlaps
        .iter()
        .map(|pair| format!("{} overlaps {}", pair.task_scope, pair.conflicting_scope))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Formats a concise authoritative rejection reason for `workctl claim` and `workctl recover`.
// @spec WCTL-READY-001, WCTL-READY-003
#[must_use]
pub fn format_claim_rejection(eval: &TaskReadiness) -> String {
    let Some(first) = eval.blockers.first() else {
        return format!("task `{}` is not claimable", eval.id);
    };
    match first {
        ReadinessBlocker::State { state, agent, .. } => format!(
            "task `{}` is not claimable (state=`{state}`, agent=`{}`)",
            eval.id,
            agent.as_deref().unwrap_or("-")
        ),
        ReadinessBlocker::Dependency { task_id, state, .. } if state == "missing" => {
            format!("task `{}` depends on unknown task `{task_id}`", eval.id)
        }
        ReadinessBlocker::Dependency { task_id, state, .. } => {
            format!(
                "task `{}` blocked by dependency `{task_id}` (state=`{state}`)",
                eval.id
            )
        }
        ReadinessBlocker::Scope {
            task_id,
            lease_kind,
            agent,
            lease_remaining_seconds,
            overlaps,
            ..
        } => {
            let pair = overlaps.first().map_or_else(
                || "scope overlap".to_owned(),
                |ov| format!("{} overlaps {}", ov.task_scope, ov.conflicting_scope),
            );
            format!(
                "scope conflict: `{}` blocked by active {} lease on `{task_id}` ({pair}, agent=`{}`, ttl={lease_remaining_seconds}s)",
                eval.id,
                lease_kind.as_str(),
                agent.as_deref().unwrap_or("-")
            )
        }
        ReadinessBlocker::Hotspot {
            task_id,
            lease_kind,
            agent,
            lease_remaining_seconds,
            ..
        } => format!(
            "hotspot lock conflict: `{}` blocked by active {} hotspot lease on `{task_id}` (agent=`{}`, ttl={lease_remaining_seconds}s)",
            eval.id,
            lease_kind.as_str(),
            agent.as_deref().unwrap_or("-")
        ),
        ReadinessBlocker::Recovery { code, detail, .. } if code == UNRECORDED_BRANCH => format!(
            "task `{}` cannot be claimed yet: {detail}. The ledger was not changed",
            eval.id
        ),
        ReadinessBlocker::Recovery { detail, .. } => {
            // Steps, if there are any, are on the lines below the reason.
            let (reason, steps) = match detail.split_once('\n') {
                Some((reason, steps)) => (reason, format!("\n{steps}")),
                None => (detail.as_str(), String::new()),
            };
            format!(
                "task `{}` needs recovery: {reason}. Nothing was changed. Inspect it with `workctl recover {}`{steps}",
                eval.id, eval.id
            )
        }
        ReadinessBlocker::Config { detail, .. } => format!(
            "task `{}` cannot be claimed until the configuration is repaired: {detail}",
            eval.id
        ),
    }
}

/// Tells which tasks nobody reviews at the moment, although they were submitted.
// @spec WCTL-SUM-001, WCTL-READY-002
#[must_use]
pub fn awaiting_review(tasks: &[TaskReadiness]) -> Vec<&TaskReadiness> {
    let waits = |task: &&TaskReadiness| {
        task.state == "in_review"
            && !task.blockers.iter().any(|blocker| {
                matches!(
                    blocker,
                    ReadinessBlocker::State {
                        lease_expires_at: Some(_),
                        ..
                    }
                )
            })
    };
    tasks.iter().filter(waits).collect()
}

impl TaskReadiness {
    /// The ledger state alone does not say whether a task can be claimed right now.
    // @spec WCTL-READY-002
    pub(crate) fn is_blocked_ready(&self) -> bool {
        self.state == "ready" && !self.claimable
    }
}

/// Counts tasks that are queued but cannot be claimed now.
// @spec WCTL-SUM-001, WCTL-READY-002
#[must_use]
pub fn count_blocked_ready(tasks: &[TaskReadiness]) -> usize {
    tasks.iter().filter(|task| task.is_blocked_ready()).count()
}

/// Formats `workctl ready [--all]` text output.
/// When `include_all` is `false`, preserves the legacy claimable-only line format verbatim.
// @spec WCTL-READY-002
pub fn format_ready_text(tasks: &[TaskReadiness], include_all: bool) -> Result<String> {
    if !include_all {
        return format_claimable_only_text(tasks);
    }
    if tasks.is_empty() {
        return Ok("No tasks registered.\n".to_owned());
    }
    let mut out = String::new();
    for eval in tasks {
        let hotspot = if eval.allow_hotspot { " [hotspot]" } else { "" };
        writeln!(
            out,
            "{} | {} | segment={}{} | {} | scope={}",
            eval.id,
            eval.status.as_label(),
            eval.segment,
            hotspot,
            eval.title,
            eval.scope_paths.join(",")
        )
        .context("failed to format readiness row")?;
        for blocker in &eval.blockers {
            writeln!(out, "  blocker {}", format_blocker_line(blocker))
                .context("failed to format blocker row")?;
        }
        write_warning_rows(&mut out, eval)?;
    }
    Ok(out)
}

fn format_claimable_only_text(tasks: &[TaskReadiness]) -> Result<String> {
    let claimable: Vec<&TaskReadiness> = tasks.iter().filter(|eval| eval.claimable).collect();
    if claimable.is_empty() {
        return format_nothing_claimable(tasks);
    }
    let mut out = String::new();
    for eval in claimable {
        let tag = if eval.expired {
            "EXPIRED-RECLAIMABLE"
        } else {
            "READY"
        };
        let hotspot = if eval.allow_hotspot { " [hotspot]" } else { "" };
        writeln!(
            out,
            "{} | {} | segment={}{} | {} | scope={}",
            eval.id,
            tag,
            eval.segment,
            hotspot,
            eval.title,
            eval.scope_paths.join(",")
        )
        .context("failed to format ready row")?;
        write_warning_rows(&mut out, eval)?;
    }
    Ok(out)
}

/// Says what an agent without a claimable task can do instead: remove what blocks one, or review.
// @spec WCTL-READY-002
fn format_nothing_claimable(tasks: &[TaskReadiness]) -> Result<String> {
    let mut out = "No ready tasks.\n".to_owned();
    let blocked = count_blocked_ready(tasks);
    match blocked {
        0 => {}
        1 => writeln!(
            out,
            "1 task in state ready is blocked. `workctl ready --all` says why."
        )?,
        count => writeln!(
            out,
            "{count} tasks in state ready are blocked. `workctl ready --all` says why."
        )?,
    }
    let waiting: Vec<&str> = awaiting_review(tasks)
        .iter()
        .map(|task| task.id.as_str())
        .collect();
    if !waiting.is_empty() {
        writeln!(out, "Waiting for a review: {}", waiting.join(", "))?;
    }
    if blocked > 0 {
        writeln!(
            out,
            "In `workctl status`, ready means queued. `workctl ready` lists only tasks you can claim now."
        )?;
    }
    Ok(out)
}

fn write_warning_rows(out: &mut String, eval: &TaskReadiness) -> Result<()> {
    for warning in &eval.warnings {
        writeln!(out, "  warning {}", format_warning_line(warning))
            .context("failed to format warning row")?;
    }
    Ok(())
}

/// Formats a single-task readiness explanation for `workctl explain <ID>` / `workctl ready --task <ID>`.
// @spec WCTL-READY-002
pub fn format_explain_text(eval: &TaskReadiness) -> Result<String> {
    let mut out = String::new();
    let deps = if eval.depends_on.is_empty() {
        "-".to_owned()
    } else {
        eval.depends_on.join(", ")
    };
    let lease_ttl = match (eval.state.as_str(), eval.lease_remaining_seconds) {
        ("claimed", Some(secs)) if !eval.expired => format!("{secs}s"),
        ("claimed", _) => "EXPIRED".to_owned(),
        _ => "-".to_owned(),
    };
    writeln!(out, "Task: {} — {}", eval.id, eval.title)?;
    writeln!(out, "  segment:       {}", eval.segment)?;
    writeln!(out, "  state:         {}", eval.state)?;
    writeln!(out, "  status:        {}", eval.status.as_snake())?;
    writeln!(out, "  claimable:     {}", eval.claimable)?;
    writeln!(out, "  expired:       {}", eval.expired)?;
    writeln!(out, "  allow_hotspot: {}", eval.allow_hotspot)?;
    writeln!(out, "  scope_paths:   {}", eval.scope_paths.join(", "))?;
    writeln!(out, "  depends_on:    {deps}")?;
    writeln!(
        out,
        "  agent:         {}",
        eval.agent.as_deref().unwrap_or("-")
    )?;
    writeln!(out, "  fence_token:   {}", eval.fence_token)?;
    writeln!(out, "  lease_ttl:     {lease_ttl}")?;
    writeln!(
        out,
        "  branch:        {}",
        eval.branch.as_deref().unwrap_or("-")
    )?;
    writeln!(
        out,
        "  worktree_path: {}",
        eval.worktree_path.as_deref().unwrap_or("-")
    )?;
    writeln!(out, "Blockers ({}):", eval.blockers.len())?;
    if eval.blockers.is_empty() {
        writeln!(out, "  (none — immediately claimable)")?;
    } else {
        for blocker in &eval.blockers {
            writeln!(out, "  - {}", format_blocker_line(blocker))?;
        }
    }
    if !eval.warnings.is_empty() {
        writeln!(out, "Warnings ({}):", eval.warnings.len())?;
        for warning in &eval.warnings {
            writeln!(out, "  - {}", format_warning_line(warning))?;
        }
    }
    Ok(out)
}

/// Formats one warning for text output.
// @spec WCTL-READY-004
#[must_use]
pub fn format_warning_line(warning: &ReadinessWarning) -> String {
    let ReadinessWarning::InReviewOverlap {
        task_id,
        agent,
        overlaps,
        ..
    } = warning;
    format!(
        "[in_review_overlap] {task_id} (agent={}) waits for a review: {}",
        agent.as_deref().unwrap_or("-"),
        format_overlap_pairs(overlaps)
    )
}

/// Formats one blocker for text output.
#[must_use]
pub fn format_blocker_line(blocker: &ReadinessBlocker) -> String {
    match blocker {
        ReadinessBlocker::State { detail, .. } => format!("[state] {detail}"),
        ReadinessBlocker::Config { detail, .. } => format!("[config] {detail}"),
        ReadinessBlocker::Dependency {
            task_id,
            state,
            agent,
            ..
        } => {
            let holder = agent
                .as_deref()
                .map_or_else(String::new, |name| format!(", agent={name}"));
            format!("[dependency] {task_id} (state={state}{holder})")
        }
        ReadinessBlocker::Scope {
            task_id,
            lease_kind,
            agent,
            fence_token,
            lease_remaining_seconds,
            integration_phase,
            overlaps,
            ..
        } => {
            let phase = integration_phase
                .as_deref()
                .map_or_else(String::new, |p| format!(", phase={p}"));
            format!(
                "[scope] {task_id} (lease={}, agent={}, fence={fence_token}{phase}, ttl={lease_remaining_seconds}s): {}",
                lease_kind.as_str(),
                agent.as_deref().unwrap_or("-"),
                format_overlap_pairs(overlaps)
            )
        }
        ReadinessBlocker::Hotspot {
            task_id,
            lease_kind,
            agent,
            fence_token,
            lease_remaining_seconds,
            integration_phase,
            ..
        } => {
            let phase = integration_phase
                .as_deref()
                .map_or_else(String::new, |p| format!(", phase={p}"));
            format!(
                "[hotspot] {task_id} (lease={}, agent={}, fence={fence_token}{phase}, ttl={lease_remaining_seconds}s)",
                lease_kind.as_str(),
                agent.as_deref().unwrap_or("-")
            )
        }
        ReadinessBlocker::Recovery { code, detail, .. } => {
            format!("[recovery] {code}: {detail}")
        }
    }
}

/// Formats `workctl ready [--all] --json` output deterministically.
// @spec WCTL-READY-002
pub fn format_ready_json(
    tasks: Vec<TaskReadiness>,
    now_epoch: i64,
    include_all: bool,
) -> Result<String> {
    let filtered = if include_all {
        tasks
    } else {
        tasks.into_iter().filter(|eval| eval.claimable).collect()
    };
    let report = ReadyReport {
        now_epoch,
        include_all,
        tasks: filtered,
    };
    let mut rendered = serde_json::to_string_pretty(&report)?;
    rendered.push('\n');
    Ok(rendered)
}

/// Formats `workctl explain <ID> --json` / `workctl ready --task <ID> --json` deterministically.
// @spec WCTL-READY-002
pub fn format_explain_json(eval: &TaskReadiness) -> Result<String> {
    let mut rendered = serde_json::to_string_pretty(eval)?;
    rendered.push('\n');
    Ok(rendered)
}

/// Runs `workctl ready`.
// @spec WCTL-READY-001, WCTL-READY-002
pub fn run_ready(args: &ReadyArgs) -> Result<()> {
    if let Some(id) = &args.task {
        return print_explain(id, args.json);
    }
    let conn = read_ledger()?;
    let (now, evaluations) = evaluate_queue(&conn, &repo_root()?)?;
    let rendered = if args.json {
        format_ready_json(evaluations, now, args.all)?
    } else {
        format_ready_text(&evaluations, args.all)?
    };
    output::report(&rendered)?;
    Ok(())
}

/// Runs `workctl explain`.
pub fn run_explain(args: &ExplainArgs) -> Result<()> {
    print_explain(&args.id, args.json)
}

// @spec WCTL-READY-001, WCTL-READY-002
fn print_explain(id: &str, json_output: bool) -> Result<()> {
    let conn = read_ledger()?;
    let eval = explain_task(&conn, &repo_root()?, id)?;
    let rendered = if json_output {
        format_explain_json(&eval)?
    } else {
        format_explain_text(&eval)?
    };
    output::report(&rendered)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, init_schema};
    use crate::integration;
    use rusqlite::params;

    const NOW: i64 = 1_700_000_000;

    fn open_test_db() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        integration::init_schema(&conn)?;
        Ok(conn)
    }

    fn seed(
        conn: &mut Connection,
        id: &str,
        scopes: &[&str],
        deps: &[&str],
        hotspot: bool,
    ) -> Result<()> {
        add_task(
            conn,
            &NewTaskSpec {
                id: id.to_owned(),
                segment: "workctl".to_owned(),
                title: format!("Task {id}"),
                scope_paths: scopes.iter().copied().map(str::to_owned).collect(),
                depends_on: deps.iter().copied().map(str::to_owned).collect(),
                allow_hotspot: hotspot,
            },
        )
    }

    fn set_claimed(
        conn: &Connection,
        id: &str,
        agent: &str,
        fence: i64,
        expires_at: i64,
    ) -> Result<()> {
        conn.execute(
            "UPDATE tasks
             SET state = 'claimed', agent = ?1, fence_token = ?2, lease_expires_at = ?3
             WHERE id = ?4",
            params![agent, fence, expires_at, id],
        )?;
        Ok(())
    }

    fn set_in_review_with_lease(
        conn: &Connection,
        id: &str,
        task_fence: i64,
        reviewer: &str,
        review_fence: i64,
        phase: &str,
        expires_at: i64,
    ) -> Result<()> {
        conn.execute(
            "UPDATE tasks SET state = 'in_review', fence_token = ?1 WHERE id = ?2",
            params![task_fence, id],
        )?;
        conn.execute(
            "INSERT INTO integration_leases (
                task_id, agent, fence, task_fence, source_branch, source_oid,
                base_oid, candidate_oid, expires_at, phase, attempt
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'src', 'base', 'cand', ?6, ?7, 1)",
            params![
                id,
                reviewer,
                review_fence,
                task_fence,
                format!("task/{}", id.to_lowercase()),
                expires_at,
                phase
            ],
        )?;
        Ok(())
    }

    // @spec WCTL-READY-001, WCTL-READY-002
    #[test]
    fn truly_ready_task_reports_claimable_with_empty_blockers() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-DONE", &["crates/done/**"], &[], false)?;
        conn.execute("UPDATE tasks SET state = 'done' WHERE id = 'T-DONE'", [])?;
        seed(
            &mut conn,
            "T-READY",
            &["crates/workctl/**"],
            &["T-DONE"],
            false,
        )?;

        let eval = explain_task_at(&conn, "T-READY", NOW)?;
        assert!(eval.claimable);
        assert!(!eval.expired);
        assert_eq!(eval.status, ReadinessStatus::Ready);
        assert_eq!(eval.blockers, Vec::new());
        Ok(())
    }

    // @spec WCTL-READY-001, WCTL-READY-002
    #[test]
    fn incomplete_and_missing_dependencies_report_exact_blocker_ids_and_states() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-DEP-A", &["crates/a/**"], &[], false)?;
        set_claimed(&conn, "T-DEP-A", "worker-a", 1, NOW + 300)?;
        seed(&mut conn, "T-DEP-B", &["crates/b/**"], &[], false)?;
        conn.execute(
            "UPDATE tasks SET state = 'in_review' WHERE id = 'T-DEP-B'",
            [],
        )?;
        seed(
            &mut conn,
            "T-TARGET",
            &["crates/target/**"],
            &["T-DEP-B", "T-MISSING", "T-DEP-A"],
            false,
        )?;

        let eval = explain_task_at(&conn, "T-TARGET", NOW)?;
        assert!(!eval.claimable);
        assert_eq!(eval.status, ReadinessStatus::Blocked);
        assert_eq!(eval.blockers.len(), 3);
        // Sorted deterministically by dependency task ID.
        assert_eq!(
            eval.blockers,
            vec![
                ReadinessBlocker::Dependency {
                    task_id: "T-DEP-A".to_owned(),
                    state: "claimed".to_owned(),
                    agent: Some("worker-a".to_owned()),
                    detail: "dependency `T-DEP-A` is claimed".to_owned(),
                },
                ReadinessBlocker::Dependency {
                    task_id: "T-DEP-B".to_owned(),
                    state: "in_review".to_owned(),
                    agent: None,
                    detail: "dependency `T-DEP-B` is in_review".to_owned(),
                },
                ReadinessBlocker::Dependency {
                    task_id: "T-MISSING".to_owned(),
                    state: "missing".to_owned(),
                    agent: None,
                    detail: "dependency `T-MISSING` is missing".to_owned(),
                },
            ]
        );
        Ok(())
    }

    // @spec WCTL-READY-001, WCTL-READY-002
    #[test]
    fn active_scope_lease_blocks_with_holder_overlaps_and_ttl() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(
            &mut conn,
            "T-HOLD",
            &["crates/workctl/**", "docs/intent/workctl/**"],
            &[],
            true,
        )?;
        set_claimed(&conn, "T-HOLD", "builder-1", 2, NOW + 900)?;
        seed(
            &mut conn,
            "T-SCOPE",
            &["crates/workctl/src/*.rs", "docs/intent/workctl/**"],
            &[],
            false,
        )?;

        let scope_eval = explain_task_at(&conn, "T-SCOPE", NOW)?;
        assert!(!scope_eval.claimable);
        assert_eq!(scope_eval.status, ReadinessStatus::Blocked);
        assert_eq!(
            scope_eval.blockers,
            vec![ReadinessBlocker::Scope {
                task_id: "T-HOLD".to_owned(),
                lease_kind: LeaseKind::Task,
                agent: Some("builder-1".to_owned()),
                fence_token: 2,
                lease_expires_at: NOW + 900,
                lease_remaining_seconds: 900,
                integration_phase: None,
                overlaps: vec![
                    ScopeOverlap {
                        task_scope: "crates/workctl/src/*.rs".to_owned(),
                        conflicting_scope: "crates/workctl/**".to_owned(),
                    },
                    ScopeOverlap {
                        task_scope: "docs/intent/workctl/**".to_owned(),
                        conflicting_scope: "docs/intent/workctl/**".to_owned(),
                    },
                ],
                detail: "scope overlap with active task lease on T-HOLD (agent=builder-1, ttl=900s): crates/workctl/src/*.rs overlaps crates/workctl/**, docs/intent/workctl/** overlaps docs/intent/workctl/**".to_owned(),
            }]
        );
        Ok(())
    }

    // @spec WCTL-READY-001, WCTL-READY-002
    #[test]
    fn active_hotspot_lease_blocks_disjoint_hotspot_task_with_holder_and_ttl() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-HOLD", &["crates/workctl/**"], &[], true)?;
        set_claimed(&conn, "T-HOLD", "builder-1", 2, NOW + 900)?;
        seed(&mut conn, "T-HOTSPOT", &["Cargo.toml"], &[], true)?;

        let hotspot_eval = explain_task_at(&conn, "T-HOTSPOT", NOW)?;
        assert!(!hotspot_eval.claimable);
        assert_eq!(hotspot_eval.status, ReadinessStatus::Blocked);
        assert_eq!(
            hotspot_eval.blockers,
            vec![ReadinessBlocker::Hotspot {
                task_id: "T-HOLD".to_owned(),
                lease_kind: LeaseKind::Task,
                agent: Some("builder-1".to_owned()),
                fence_token: 2,
                lease_expires_at: NOW + 900,
                lease_remaining_seconds: 900,
                integration_phase: None,
                detail:
                    "hotspot lock held by active task lease on T-HOLD (agent=builder-1, ttl=900s)"
                        .to_owned(),
            }]
        );
        Ok(())
    }

    // @spec WCTL-READY-001, WCTL-READY-003
    #[test]
    fn active_integration_lease_blocks_overlapping_scope_and_hotspot_until_expired_or_closed()
    -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-REV", &["crates/canon/**"], &[], true)?;
        set_in_review_with_lease(&conn, "T-REV", 1, "integrator-1", 4, "checking", NOW + 450)?;

        seed(&mut conn, "T-NEXT", &["crates/canon/src/**"], &[], false)?;
        seed(&mut conn, "T-HOT", &["AGENTS.md"], &[], true)?;

        let next_eval = explain_task_at(&conn, "T-NEXT", NOW)?;
        assert!(!next_eval.claimable);
        assert!(matches!(
            next_eval.blockers.as_slice(),
            [ReadinessBlocker::Scope {
                task_id,
                lease_kind: LeaseKind::Integration,
                agent: Some(agent),
                fence_token: 4,
                lease_remaining_seconds: 450,
                integration_phase: Some(phase),
                ..
            }] if task_id == "T-REV" && agent == "integrator-1" && phase == "checking"
        ));

        let hot_eval = explain_task_at(&conn, "T-HOT", NOW)?;
        assert!(!hot_eval.claimable);
        assert!(matches!(
            hot_eval.blockers.as_slice(),
            [ReadinessBlocker::Hotspot {
                task_id,
                lease_kind: LeaseKind::Integration,
                agent: Some(agent),
                lease_remaining_seconds: 450,
                ..
            }] if task_id == "T-REV" && agent == "integrator-1"
        ));

        // At exact expiry timestamp (expires_at <= now), integration lease no longer blocks.
        let at_expiry = explain_task_at(&conn, "T-NEXT", NOW + 450)?;
        assert!(at_expiry.claimable);
        assert_eq!(at_expiry.blockers, Vec::new());
        let hot_at_expiry = explain_task_at(&conn, "T-HOT", NOW + 450)?;
        assert!(hot_at_expiry.claimable);
        assert_eq!(hot_at_expiry.blockers, Vec::new());
        Ok(())
    }

    // @spec WCTL-READY-003
    #[test]
    fn expired_conflicting_task_lease_does_not_falsely_block_ready_task() -> Result<()> {
        let mut conn = open_test_db()?;
        seed(&mut conn, "T-EXP", &["crates/shared/**"], &[], true)?;
        set_claimed(&conn, "T-EXP", "zombie-agent", 1, NOW)?;

        seed(&mut conn, "T-READY", &["crates/shared/**"], &[], true)?;

        let ready_eval = explain_task_at(&conn, "T-READY", NOW)?;
        assert!(ready_eval.claimable);
        assert_eq!(ready_eval.blockers, Vec::new());

        let exp_eval = explain_task_at(&conn, "T-EXP", NOW)?;
        assert!(exp_eval.claimable);
        assert!(exp_eval.expired);
        assert_eq!(exp_eval.status, ReadinessStatus::ExpiredReclaimable);
        assert_eq!(exp_eval.blockers, Vec::new());
        Ok(())
    }

    // @spec WCTL-READY-002
    #[test]
    fn legacy_database_without_integration_leases_table_evaluates_cleanly() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        seed(&mut conn, "T-LEGACY", &["crates/workctl/**"], &[], false)?;

        let all = evaluate_queue_at(&conn, NOW)?;
        assert_eq!(all.len(), 1);
        assert!(all[0].claimable);
        assert_eq!(all[0].blockers, Vec::new());
        Ok(())
    }
}
