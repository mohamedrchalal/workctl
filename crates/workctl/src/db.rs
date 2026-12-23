//! SQLite WAL task queue, fenced worktree leases, and write verification for `workctl`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};

use crate::checkout::{Checkout, LEASE_FILE, Observations, validate_task_id};
use crate::config::ClaimRules;
use crate::fixture::{FaultPoint, fault};
use crate::git::{changed_files, current_branch, read_text_file, repo_root};
use crate::lease::{ClaimIdentity, WorktreeLease};
use crate::readiness::{
    ReadinessBlocker, TaskReadiness, evaluate_task, format_blocker_line, format_claim_rejection,
    is_active_task_claim, load_open_integration_leases,
};
use crate::rules;
use crate::scope::is_in_scope;

/// Task row stored in `<git-common-dir>/workctl.db`.
#[derive(Debug, Clone)]
pub struct TaskRecord {
    pub id: String,
    pub segment: String,
    pub title: String,
    pub state: String,
    pub scope_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub allow_hotspot: bool,
    pub agent: Option<String>,
    pub fence_token: i64,
    pub lease_expires_at: Option<i64>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub summary: Option<String>,
}

/// Append-only audit event stored in `<git-common-dir>/workctl.db`.
#[derive(Debug, Clone)]
pub struct EventRecord {
    pub id: i64,
    pub event_type: String,
    pub agent: Option<String>,
    pub fence_token: Option<i64>,
    pub payload: String,
    pub created_at: i64,
}

/// Parameters for registering a new task.
#[derive(Debug, Clone)]
pub struct NewTaskSpec {
    pub id: String,
    pub segment: String,
    pub title: String,
    pub scope_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub allow_hotspot: bool,
}

/// Returns current Unix epoch seconds.
pub fn now_epoch_secs() -> Result<i64> {
    if let Some(now) = crate::fixture::now_override()? {
        return Ok(now);
    }
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock precedes Unix epoch")?;
    i64::try_from(dur.as_secs()).context("epoch timestamp overflowed i64")
}

/// Opens `<git-common-dir>/workctl.db` configured for WAL concurrency.
pub fn open_db(git_common_dir: &Path) -> Result<Connection> {
    let db_path = git_common_dir.join("workctl.db");
    let conn = Connection::open(&db_path)
        .with_context(|| format!("failed to open {}", db_path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = ON;",
    )
    .context("failed to configure SQLite WAL pragmas")?;
    Ok(conn)
}

/// Opens `<git-common-dir>/workctl.db` in strictly read-only mode if it already exists.
// @spec WCTL-GC-001
pub fn open_db_readonly(git_common_dir: &Path) -> Result<Option<Connection>> {
    let db_path = git_common_dir.join("workctl.db");
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("failed to open {} read-only", db_path.display()))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA query_only = ON;",
    )
    .context("failed to configure SQLite read-only pragmas")?;
    Ok(Some(conn))
}

/// Returns true when the named SQLite table exists in `conn`.
pub fn table_exists(conn: &Connection, table_name: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table_name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Appends an auditable `worktree_gc` event inside a `BEGIN IMMEDIATE` transaction.
// @spec WCTL-GC-003
pub fn record_worktree_gc_event(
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

/// Creates `tasks` and append-only `events` tables if absent.
pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS tasks (
            id TEXT PRIMARY KEY,
            segment TEXT NOT NULL,
            title TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('ready','claimed','in_review','done','blocked')),
            scope_paths TEXT NOT NULL,
            depends_on TEXT NOT NULL,
            allow_hotspot INTEGER NOT NULL DEFAULT 0,
            agent TEXT,
            fence_token INTEGER NOT NULL DEFAULT 0,
            lease_expires_at INTEGER,
            branch TEXT,
            worktree_path TEXT,
            summary TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            claim_token TEXT,
            claim_rules TEXT
        );
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id TEXT NOT NULL,
            event_type TEXT NOT NULL,
            agent TEXT,
            fence_token INTEGER,
            payload TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_events_task_id ON events(task_id, id);",
    )
    .context("failed to initialize workctl SQLite schema")?;
    add_missing_columns(
        conn,
        "tasks",
        &[("claim_token", "TEXT"), ("claim_rules", "TEXT")],
    )
}

/// Upgrades a table written by an older version. Older binaries ignore the new columns.
// @spec WCTL-LEASE-004, WCTL-CFG-006
pub fn add_missing_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    if missing_columns(conn, table, columns)?.is_empty() {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // Another process may have upgraded the ledger while this one waited for the write lock.
    for (name, kind) in missing_columns(&tx, table, columns)? {
        tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))?;
    }
    tx.commit()?;
    Ok(())
}

fn missing_columns<'a>(
    conn: &Connection,
    table: &str,
    columns: &[(&'a str, &'a str)],
) -> Result<Vec<(&'a str, &'a str)>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let present = stmt
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(columns
        .iter()
        .filter(|(name, _)| !present.iter().any(|found| found == name))
        .copied()
        .collect())
}

/// Registers a new task inside `BEGIN IMMEDIATE`.
// @spec WCTL-LEASE-006
pub fn add_task(conn: &mut Connection, spec: &NewTaskSpec) -> Result<()> {
    validate_task_id(&spec.id).map_err(anyhow::Error::msg)?;
    if spec.scope_paths.is_empty() {
        bail!("task `{}` must declare at least one scope glob", spec.id);
    }
    let now = now_epoch_secs()?;
    let scopes_json = serde_json::to_string(&spec.scope_paths)?;
    let deps_json = serde_json::to_string(&spec.depends_on)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let clash: Option<String> = tx
        .query_row(
            "SELECT id FROM tasks WHERE lower(id) = lower(?1) ORDER BY id <> ?1 LIMIT 1",
            params![spec.id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(other) = clash {
        ensure!(
            other != spec.id,
            "task `{other}` already exists; choose another ID"
        );
        bail!(
            "task ID `{}` differs from `{other}` only by case; both would use the same checkout",
            spec.id
        );
    }
    tx.execute(
        "INSERT INTO tasks (
            id, segment, title, state, scope_paths, depends_on,
            allow_hotspot, fence_token, created_at, updated_at
        ) VALUES (?1, ?2, ?3, 'ready', ?4, ?5, ?6, 0, ?7, ?7)",
        params![
            spec.id,
            spec.segment,
            spec.title,
            scopes_json,
            deps_json,
            i64::from(spec.allow_hotspot),
            now
        ],
    )
    .with_context(|| format!("failed to add task `{}`", spec.id))?;
    append_event(
        &tx,
        &spec.id,
        "task_added",
        None,
        Some(0),
        &serde_json::json!({
            "segment": spec.segment,
            "title": spec.title,
            "scope_paths": spec.scope_paths,
            "depends_on": spec.depends_on,
            "allow_hotspot": spec.allow_hotspot,
        })
        .to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

/// Returns all registered tasks ordered deterministically by ID.
pub fn list_tasks(conn: &Connection) -> Result<Vec<TaskRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, segment, title, state, scope_paths, depends_on, allow_hotspot,
                agent, fence_token, lease_expires_at, branch, worktree_path, summary
         FROM tasks
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], decode_task_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Returns tasks that are immediately claimable at the supplied epoch second using the shared evaluator.
#[cfg(test)]
pub(crate) fn list_ready_tasks_at(conn: &Connection, now: i64) -> Result<Vec<(TaskRecord, bool)>> {
    let tasks = list_tasks(conn)?;
    let by_id: std::collections::BTreeMap<&str, &TaskRecord> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let evaluated = crate::readiness::evaluate_queue_at(conn, now)?;
    let mut ready = Vec::new();
    for eval in evaluated {
        if eval.claimable
            && let Some(&task) = by_id.get(eval.id.as_str())
        {
            ready.push((task.clone(), eval.expired));
        }
    }
    Ok(ready)
}

/// Loads a task and its full append-only event history.
pub fn get_task_context(conn: &Connection, id: &str) -> Result<(TaskRecord, Vec<EventRecord>)> {
    let task = fetch_task(conn, id)?.with_context(|| format!("task `{id}` not found"))?;
    let mut stmt = conn.prepare(
        "SELECT id, event_type, agent, fence_token, payload, created_at
         FROM events
         WHERE task_id = ?1
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![id], |row| {
        Ok(EventRecord {
            id: row.get(0)?,
            event_type: row.get(1)?,
            agent: row.get(2)?,
            fence_token: row.get(3)?,
            payload: row.get(4)?,
            created_at: row.get(5)?,
        })
    })?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    Ok((task, events))
}

/// Ownership change prepared by the claim and transfer sequence.
#[derive(Debug)]
pub struct Grant<'a> {
    pub lease: &'a WorktreeLease,
    pub identity: &'a ClaimIdentity,
    pub worktree: &'a str,
    /// Ledger row that the caller evaluated.
    pub previous: &'a TaskRecord,
    pub event: &'a str,
    /// Lease length and protected files that stay with this claim.
    pub rules: &'a ClaimRules,
    /// Extra fields for the audit event.
    pub detail: serde_json::Value,
}

/// Evaluates one task against the current ledger with an already observed checkout.
// @spec WCTL-READY-001, WCTL-READY-003, WCTL-REC-002
pub fn evaluate_in_ledger(
    conn: &Connection,
    id: &str,
    checkout: Option<&Checkout>,
    now: i64,
) -> Result<TaskReadiness> {
    let all = list_tasks(conn)?;
    let open_integrations = load_open_integration_leases(conn)?;
    let task = all
        .iter()
        .find(|task| task.id == id)
        .with_context(|| format!("task `{id}` not found"))?;
    let observations: Observations = checkout
        .map(|found| (id.to_owned(), found.clone()))
        .into_iter()
        .collect();
    Ok(evaluate_task(
        task,
        &all,
        &open_integrations,
        &observations,
        now,
    ))
}

/// Claim rules as stored, with the fence they belong to.
#[derive(Debug, Serialize, Deserialize)]
struct StoredRules {
    fence: i64,
    #[serde(flatten)]
    rules: ClaimRules,
}

/// Returns the rules that the current claim on `task` started with.
///
/// A claim made by an older version stored none, and one it made over a newer claim left rules with
/// an earlier fence behind. Both had the built-in rules.
// @spec WCTL-CFG-006
fn claim_rules(conn: &Connection, task: &TaskRecord) -> Result<ClaimRules> {
    let raw: Option<String> = conn.query_row(
        "SELECT claim_rules FROM tasks WHERE id = ?1",
        params![task.id],
        |row| row.get(0),
    )?;
    let Some(raw) = raw else {
        return Ok(ClaimRules::builtin());
    };
    let stored: StoredRules = serde_json::from_str(&raw)
        .with_context(|| format!("the stored rules of the claim on `{}` are damaged", task.id))?;
    Ok(if stored.fence == task.fence_token {
        stored.rules
    } else {
        ClaimRules::builtin()
    })
}

/// Moves ownership to the prepared lease, or changes nothing.
///
/// `recheck` observes the checkout again inside the transaction and fails if it moved on.
// @spec WCTL-LEASE-002, WCTL-REC-003, WCTL-REC-006
pub fn commit_grant(
    conn: &mut Connection,
    grant: Grant<'_>,
    recheck: impl FnOnce(&TaskRecord, &[TaskRecord]) -> Result<Checkout>,
) -> Result<i64> {
    let id = &grant.lease.task_id;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_epoch_secs()?;
    let all = list_tasks(&tx)?;
    let task = all
        .iter()
        .find(|task| task.id == *id)
        .with_context(|| format!("task `{id}` not found"))?;
    if task.fence_token != grant.previous.fence_token || task.state != grant.previous.state {
        bail!("{}", describe_stale_fence(task, grant.previous.fence_token));
    }
    let checkout = recheck(task, &all)?;
    let verdict = evaluate_in_ledger(&tx, id, Some(&checkout), now)?;
    // Only an inspected transfer may proceed over unfinished work.
    let blocker = verdict.blockers.iter().find(
        |blocker| !matches!(blocker, ReadinessBlocker::Recovery { resumable, .. } if *resumable),
    );
    if blocker.is_some() {
        bail!("{}", format_claim_rejection(&verdict));
    }
    let expires_at = now + grant.rules.lease_secs;
    let kept = StoredRules {
        fence: grant.lease.fence_token,
        rules: grant.rules.clone(),
    };
    let changed = tx.execute(
        "UPDATE tasks
         SET state = 'claimed', agent = ?1, fence_token = ?2, lease_expires_at = ?3,
             branch = ?4, worktree_path = ?5, claim_token = ?6, updated_at = ?7,
             claim_rules = ?10
         WHERE id = ?8 AND fence_token = ?9",
        params![
            grant.lease.agent,
            grant.lease.fence_token,
            expires_at,
            grant.lease.branch,
            grant.worktree,
            grant.identity.to_string(),
            now,
            id,
            grant.previous.fence_token,
            serde_json::to_string(&kept)?
        ],
    )?;
    if changed != 1 {
        bail!("the claim on `{id}` changed; nothing was transferred");
    }
    let mut payload = serde_json::json!({
        "branch": grant.lease.branch,
        "worktree_path": grant.worktree,
        "lease_expires_at": expires_at,
    });
    if let (Some(fields), serde_json::Value::Object(extra)) =
        (payload.as_object_mut(), grant.detail)
    {
        fields.extend(extra);
    }
    append_event(
        &tx,
        id,
        grant.event,
        Some(&grant.lease.agent),
        Some(grant.lease.fence_token),
        &payload.to_string(),
        now,
    )?;
    fault(FaultPoint::BeforeCommit);
    tx.commit()?;
    Ok(expires_at)
}

/// Explains why an expected fence no longer applies.
#[must_use]
pub fn describe_stale_fence(task: &TaskRecord, expected: i64) -> String {
    format!(
        "stale state for `{}`: expected fence {expected}, but the task is `{}` at fence {} (agent=`{}`); inspect it again",
        task.id,
        task.state,
        task.fence_token,
        task.agent.as_deref().unwrap_or("-")
    )
}

/// Draws 128 random bits from SQLite, which seeds its generator from the operating system.
pub fn new_claim_secret(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?)
}

/// Returns the agent that most recently claimed or recovered a task, even after it was released.
pub fn last_holder(conn: &Connection, id: &str) -> Result<Option<String>> {
    if !table_exists(conn, "events")? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT agent FROM events
             WHERE task_id = ?1 AND event_type IN ('task_claimed', 'task_recovered')
             ORDER BY id DESC LIMIT 1",
            params![id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Loads a claimed task and proves that the caller holds its current claim.
// @spec WCTL-LEASE-004
fn held_task(
    conn: &Connection,
    action: &str,
    id: &str,
    agent: &str,
    identity: &ClaimIdentity,
) -> Result<TaskRecord> {
    let task = fetch_task(conn, id)?.with_context(|| format!("task `{id}` not found"))?;
    if task.state != "claimed" {
        bail!(
            "cannot {action} `{id}`: expected state=`claimed`, found state=`{}` agent=`{}`",
            task.state,
            task.agent.as_deref().unwrap_or("-")
        );
    }
    check_identity(conn, &task, identity)?;
    if task.agent.as_deref() != Some(agent) {
        bail!(
            "cannot {action} `{id}`: this claim was made by agent=`{}`, not `{agent}`",
            task.agent.as_deref().unwrap_or("-")
        );
    }
    Ok(task)
}

fn check_identity(conn: &Connection, task: &TaskRecord, identity: &ClaimIdentity) -> Result<()> {
    let stored: Option<String> = conn.query_row(
        "SELECT claim_token FROM tasks WHERE id = ?1",
        params![task.id],
        |row| row.get(0),
    )?;
    identity.check(task, stored.as_deref())
}

/// Extends a lease by the length it was claimed with, for the caller that holds it.
// @spec WCTL-LEASE-004, WCTL-LEASE-005, WCTL-CFG-006
pub fn heartbeat_task(
    conn: &mut Connection,
    id: &str,
    agent: &str,
    identity: &ClaimIdentity,
) -> Result<i64> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_epoch_secs()?;
    let task = held_task(&tx, "heartbeat", id, agent, identity)?;
    let expires_at = now + claim_rules(&tx, &task)?.lease_secs;
    if !is_active_task_claim(&task, now) {
        // Another task may have been claimed since this lease ran out.
        let verdict = evaluate_in_ledger(&tx, id, None, now)?;
        if let Some(blocker) = verdict.blockers.first() {
            bail!(
                "the lease on `{id}` expired and can no longer be renewed: {}",
                format_blocker_line(blocker)
            );
        }
    }
    tx.execute(
        "UPDATE tasks SET lease_expires_at = ?1, updated_at = ?2 WHERE id = ?3",
        params![expires_at, now, id],
    )?;
    append_event(
        &tx,
        id,
        "lease_heartbeat",
        Some(agent),
        Some(task.fence_token),
        &serde_json::json!({ "lease_expires_at": expires_at }).to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(expires_at)
}

/// Verifies branch protection, the caller's claim, Hotspot rules, and scope containment.
// @spec WCTL-LEASE-001, WCTL-LEASE-004, WCTL-SCOPE-002, WCTL-HOTSPOT-001, WCTL-CFG-004
pub fn verify_write(conn: &Connection, staged: bool, claim: Option<&str>) -> Result<usize> {
    let branch = current_branch()?;
    if rules::target(Some(conn))?.protects(&branch) {
        bail!(
            "direct commits or pushes to `{branch}` are forbidden; claim a task via `workctl claim <ID> --agent <name>`"
        );
    }
    if branch == "HEAD" {
        bail!(
            "detached HEAD is not permitted for leased writes; work inside a claimed worktree branch"
        );
    }

    let root = repo_root()?;
    let lease_path = root.join(LEASE_FILE);
    let raw_lease = read_text_file(&lease_path).with_context(|| {
        format!(
            "missing or unreadable {}; claim a task before committing",
            lease_path.display()
        )
    })?;
    let lease: WorktreeLease =
        serde_json::from_str(&raw_lease).context("invalid JSON in .worktree-lease.json")?;

    let identity = ClaimIdentity::from_caller(claim)?;
    let task = validate_active_lease(conn, &lease, &branch, &identity)?;
    let files = changed_files(staged)?;
    validate_file_scopes(&task, &claim_rules(conn, &task)?, &files)?;
    Ok(files.len())
}

fn validate_active_lease(
    conn: &Connection,
    lease: &WorktreeLease,
    current_branch_name: &str,
    identity: &ClaimIdentity,
) -> Result<TaskRecord> {
    let now = now_epoch_secs()?;
    let task = fetch_task(conn, &lease.task_id)?.with_context(|| {
        format!(
            "leased task `{}` does not exist in workctl.db",
            lease.task_id
        )
    })?;

    if task.state != "claimed" {
        bail!(
            "task `{}` is in state `{}`, not `claimed`",
            task.id,
            task.state
        );
    }
    check_identity(conn, &task, identity)?;
    if task.agent.as_deref() != Some(lease.agent.as_str()) {
        bail!(
            "lease agent mismatch for `{}`: lease=`{}`, db=`{}`",
            task.id,
            lease.agent,
            task.agent.as_deref().unwrap_or("-")
        );
    }
    if task.fence_token != lease.fence_token {
        bail!(
            "stale fence_token for `{}`: worktree has {}, db has {} (zombie write blocked)",
            task.id,
            lease.fence_token,
            task.fence_token
        );
    }
    if lease.branch != current_branch_name || task.branch.as_deref() != Some(current_branch_name) {
        bail!(
            "branch mismatch for `{}`: current=`{current_branch_name}`, lease=`{}`, db=`{}`",
            task.id,
            lease.branch,
            task.branch.as_deref().unwrap_or("-")
        );
    }
    if !is_active_task_claim(&task, now) {
        bail!(
            "lease expired for `{}`; renew it with `workctl heartbeat {} --agent {}`",
            task.id,
            task.id,
            lease.agent
        );
    }
    Ok(task)
}

fn validate_file_scopes(task: &TaskRecord, rules: &ClaimRules, files: &[String]) -> Result<()> {
    let mut violations = Vec::new();
    for file in files {
        if rules.protects(file) && !task.allow_hotspot {
            violations.push(format!(
                "hotspot file `{file}` blocked (task `{}` does not have allow_hotspot)",
                task.id
            ));
        }
        if !is_in_scope(file, &task.scope_paths) {
            violations.push(format!(
                "out-of-scope file `{file}` (allowed: {})",
                task.scope_paths.join(", ")
            ));
        }
    }
    if !violations.is_empty() {
        bail!(
            "verify-write failed with {} violation(s):\n  - {}",
            violations.len(),
            violations.join("\n  - ")
        );
    }
    Ok(())
}

fn task_branch_oid(task: &TaskRecord) -> Result<String> {
    let branch = task
        .branch
        .as_deref()
        .context("task has no submitted branch")?;
    crate::integration_git::resolve(&format!("refs/heads/{branch}"))
}

fn submission_pin(conn: &Connection, task: &TaskRecord) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT json_extract(payload, '$.submitted_oid') FROM events
         WHERE task_id=?1 AND fence_token=?2 AND event_type IN ('task_finished','task_submission_pinned')
           AND json_type(payload, '$.submitted_oid')='text'
         ORDER BY id LIMIT 1",
        params![task.id, task.fence_token],
        |row| row.get(0),
    ).optional()?)
}

fn check_submission_tip(conn: &Connection, task: &TaskRecord, observed: &str) -> Result<()> {
    let pinned = submission_pin(conn, task)?.with_context(|| {
        format!(
            "no submission pin for task {} at fence {}; retry review",
            task.id, task.fence_token
        )
    })?;
    if pinned != observed {
        bail!(
            "submitted task {} moved: expected {pinned}, found {observed}; reopen and finish the revision",
            task.id
        );
    }
    Ok(())
}

/// Returns the submitted branch tip after checking the immutable receipt at this task fence.
// @spec WCTL-INT-001, WCTL-INT-004
pub(super) fn reviewed_source(conn: &Connection, task: &TaskRecord) -> Result<String> {
    let observed = task_branch_oid(task)?;
    check_submission_tip(conn, task, &observed)?;
    Ok(observed)
}

/// Migrates one legacy submission before the review transaction so a later failure cannot
/// roll back its first observation. The normal finish path already supplies this receipt.
// @spec WCTL-INT-001, WCTL-INT-004
pub(super) fn pin_legacy_submission(conn: &mut Connection, id: &str) -> Result<()> {
    observe_legacy_submission(conn, id, task_branch_oid)
}

fn observe_legacy_submission(
    conn: &mut Connection,
    id: &str,
    current_tip: impl FnOnce(&TaskRecord) -> Result<String>,
) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("unknown task {id}"))?;
    if task.state == "in_review" && submission_pin(&tx, &task)?.is_none() {
        // A preexisting reviewer may already have observed a tip before the branch moved.
        // integration_claimed records the task fence in its payload and the review fence in its column.
        let prior: Option<String> = tx.query_row(
            "SELECT json_extract(payload,'$.source_oid') FROM events
             WHERE task_id=?1 AND event_type='integration_claimed'
               AND json_extract(payload,'$.task_fence')=?2 AND json_extract(payload,'$.source_branch')=?3
               AND json_type(payload,'$.source_oid')='text'
             ORDER BY id LIMIT 1",
            params![id, task.fence_token, task.branch],
            |row| row.get(0),
        ).optional()?;
        let oid = match prior {
            Some(previous) => previous,
            None => current_tip(&task)?,
        };
        append_event(
            &tx,
            id,
            "task_submission_pinned",
            None,
            Some(task.fence_token),
            &serde_json::json!({"source_branch":task.branch,"submitted_oid":oid}).to_string(),
            now_epoch_secs()?,
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Transitions a claimed task to `in_review`, pinning the submitted branch and commit.
// @spec WCTL-INT-001, WCTL-INT-004, WCTL-LEASE-004
pub fn finish_task(
    conn: &mut Connection,
    id: &str,
    agent: &str,
    identity: &ClaimIdentity,
    summary: &str,
) -> Result<()> {
    let now = now_epoch_secs()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = held_task(&tx, "finish", id, agent, identity)?;
    let submitted_oid = task_branch_oid(&task)?;
    tx.execute(
        "UPDATE tasks SET state = 'in_review', summary = ?1, claim_token = NULL, updated_at = ?2
         WHERE id = ?3",
        params![summary, now, id],
    )?;
    append_event(
        &tx,
        id,
        "task_finished",
        Some(agent),
        Some(task.fence_token),
        &serde_json::json!({ "summary": summary, "source_branch": task.branch, "submitted_oid": submitted_oid }).to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

/// Transitions an `in_review` or `blocked` task back to `ready` for a sanctioned re-claim.
// @spec WCTL-LEASE-003
pub fn reopen_task(conn: &mut Connection, id: &str, reason: &str) -> Result<()> {
    let now = now_epoch_secs()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("task `{id}` not found"))?;
    if task.state != "in_review" && task.state != "blocked" {
        bail!(
            "cannot reopen `{id}`: expected state=`in_review` or `blocked`, found state=`{}`",
            task.state
        );
    }
    tx.execute(
        "UPDATE tasks
         SET state = 'ready', agent = NULL, lease_expires_at = NULL, updated_at = ?1
         WHERE id = ?2",
        params![now, id],
    )?;
    append_event(
        &tx,
        id,
        "task_reopened",
        task.agent.as_deref(),
        Some(task.fence_token),
        &serde_json::json!({
            "previous_state": task.state,
            "reason": reason,
        })
        .to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn fetch_task(conn: &Connection, id: &str) -> Result<Option<TaskRecord>> {
    conn.query_row(
        "SELECT id, segment, title, state, scope_paths, depends_on, allow_hotspot,
                agent, fence_token, lease_expires_at, branch, worktree_path, summary
         FROM tasks
         WHERE id = ?1",
        params![id],
        decode_task_row,
    )
    .optional()
    .map_err(Into::into)
}

fn decode_task_row(row: &Row<'_>) -> rusqlite::Result<TaskRecord> {
    let scopes_raw: String = row.get(4)?;
    let deps_raw: String = row.get(5)?;
    let scope_paths: Vec<String> = serde_json::from_str(&scopes_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let depends_on: Vec<String> = serde_json::from_str(&deps_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let allow_hotspot_int: i64 = row.get(6)?;
    Ok(TaskRecord {
        id: row.get(0)?,
        segment: row.get(1)?,
        title: row.get(2)?,
        state: row.get(3)?,
        scope_paths,
        depends_on,
        allow_hotspot: allow_hotspot_int != 0,
        agent: row.get(7)?,
        fence_token: row.get(8)?,
        lease_expires_at: row.get(9)?,
        branch: row.get(10)?,
        worktree_path: row.get(11)?,
        summary: row.get(12)?,
    })
}

pub(super) fn append_event(
    tx: &Transaction<'_>,
    task_id: &str,
    event_type: &str,
    agent: Option<&str>,
    fence_token: Option<i64>,
    payload: &str,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO events (task_id, event_type, agent, fence_token, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![task_id, event_type, agent, fence_token, payload, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_test_db() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        Ok(conn)
    }

    fn claim_task_in_db(
        conn: &mut Connection,
        id: &str,
        agent: &str,
        branch: &str,
        worktree: &str,
    ) -> Result<(WorktreeLease, i64)> {
        let previous = fetch_task(conn, id)?.context("missing test task")?;
        let lease = WorktreeLease {
            task_id: id.to_owned(),
            agent: agent.to_owned(),
            fence_token: previous.fence_token + 1,
            branch: branch.to_owned(),
        };
        let identity = ClaimIdentity::issue(conn, lease.fence_token)?;
        let grant = Grant {
            lease: &lease,
            identity: &identity,
            worktree,
            previous: &previous,
            event: "task_claimed",
            rules: &ClaimRules::builtin(),
            detail: serde_json::json!({}),
        };
        let expires_at = commit_grant(conn, grant, |_, _| Ok(Checkout::absent(branch)))?;
        Ok((lease, expires_at))
    }

    fn seed_task(conn: &mut Connection, id: &str) -> Result<()> {
        add_task(
            conn,
            &NewTaskSpec {
                id: id.to_owned(),
                segment: "video".to_owned(),
                title: "Test task".to_owned(),
                scope_paths: vec![
                    "docs/intent/video/**".to_owned(),
                    "crates/video/**".to_owned(),
                ],
                depends_on: Vec::new(),
                allow_hotspot: false,
            },
        )
    }

    // @spec WCTL-LEASE-003
    #[test]
    fn reopen_transitions_in_review_and_blocked_to_ready_preserving_fence_and_worktree()
    -> Result<()> {
        let mut conn = open_test_db()?;
        seed_task(&mut conn, "T-006")?;

        let (lease, _) = claim_task_in_db(
            &mut conn,
            "T-006",
            "video-dev",
            "task/t-006",
            "C:/demo/work/wt-t-006",
        )?;
        assert_eq!(lease.fence_token, 1);

        conn.execute("UPDATE tasks SET state='in_review' WHERE id='T-006'", [])?;
        reopen_task(
            &mut conn,
            "T-006",
            "fix 1-line LLD mismatch from verifier-2",
        )?;

        let (task, events) = get_task_context(&conn, "T-006")?;
        assert_eq!(task.state, "ready");
        assert_eq!(task.agent, None);
        assert_eq!(task.lease_expires_at, None);
        assert_eq!(task.fence_token, 1);
        assert_eq!(task.branch.as_deref(), Some("task/t-006"));
        assert_eq!(task.worktree_path.as_deref(), Some("C:/demo/work/wt-t-006"));

        let reopen_event = events
            .last()
            .context("expected task_reopened event in audit log")?;
        assert_eq!(reopen_event.event_type, "task_reopened");
        assert_eq!(reopen_event.fence_token, Some(1));
        assert!(reopen_event.payload.contains("in_review"));
        assert!(
            reopen_event
                .payload
                .contains("fix 1-line LLD mismatch from verifier-2")
        );

        // Re-claiming after reopen increments fence_token monotonically.
        let (reclaimed, _) = claim_task_in_db(
            &mut conn,
            "T-006",
            "video-dev",
            "task/t-006",
            "C:/demo/work/wt-t-006",
        )?;
        assert_eq!(reclaimed.fence_token, 2);

        // Blocked tasks can also be reopened back to ready.
        conn.execute("UPDATE tasks SET state = 'blocked' WHERE id = 'T-006'", [])?;
        reopen_task(&mut conn, "T-006", "unblocked upstream")?;
        let (unblocked, _) = get_task_context(&conn, "T-006")?;
        assert_eq!(unblocked.state, "ready");
        assert_eq!(unblocked.fence_token, 2);
        Ok(())
    }

    // @spec WCTL-INT-001, WCTL-INT-004
    #[test]
    fn legacy_pin_survives_a_failed_review_and_a_new_fence_uses_its_own_pin() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_task(&mut conn, "T-review")?;
        conn.execute(
            "UPDATE tasks SET state='in_review', fence_token=1, branch='task/review' WHERE id='T-review'",
            [],
        )?;
        {
            let tx = conn.transaction()?;
            append_event(
                &tx,
                "T-review",
                "task_finished",
                Some("author"),
                Some(1),
                r#"{"summary":"legacy"}"#,
                1,
            )?;
            tx.commit()?;
        }
        observe_legacy_submission(&mut conn, "T-review", |_| Ok("first".into()))?;
        let task = fetch_task(&conn, "T-review")?.context("missing test task")?;
        assert!(check_submission_tip(&conn, &task, "changed").is_err());
        observe_legacy_submission(&mut conn, "T-review", |_| Ok("changed".into()))?;
        check_submission_tip(&conn, &task, "first")?;

        conn.execute("UPDATE tasks SET fence_token=2 WHERE id='T-review'", [])?;
        let tx = conn.transaction()?;
        append_event(
            &tx,
            "T-review",
            "task_finished",
            Some("author"),
            Some(2),
            r#"{"summary":"revised","submitted_oid":"second"}"#,
            3,
        )?;
        tx.commit()?;
        let revised = fetch_task(&conn, "T-review")?.context("missing revised test task")?;
        assert!(check_submission_tip(&conn, &revised, "first").is_err());
        check_submission_tip(&conn, &revised, "second")?;
        Ok(())
    }

    // @spec WCTL-INT-001, WCTL-INT-004
    #[test]
    fn legacy_migration_uses_the_existing_review_evidence_before_the_moving_branch() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_task(&mut conn, "T-existing")?;
        conn.execute(
            "UPDATE tasks SET state='in_review', fence_token=2, branch='task/existing' WHERE id='T-existing'", [])?;
        let tx = conn.transaction()?;
        append_event(
            &tx,
            "T-existing",
            "integration_claimed",
            Some("reviewer"),
            Some(4),
            r#"{"task_fence":2,"source_branch":"task/existing","source_oid":"reviewed"}"#,
            1,
        )?;
        tx.commit()?;
        observe_legacy_submission(&mut conn, "T-existing", |_| Ok("moved".into()))?;
        let task = fetch_task(&conn, "T-existing")?.context("missing test task")?;
        check_submission_tip(&conn, &task, "reviewed")?;
        assert!(check_submission_tip(&conn, &task, "moved").is_err());
        Ok(())
    }

    // @spec WCTL-LEASE-003
    #[test]
    fn reopen_rejects_done_claimed_ready_and_missing_tasks() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_task(&mut conn, "T-900")?;

        // Ready -> rejected
        assert!(reopen_task(&mut conn, "T-900", "already ready").is_err());

        // Claimed -> rejected
        let _ = claim_task_in_db(
            &mut conn,
            "T-900",
            "agent-a",
            "task/t-900",
            "C:/demo/work/wt-t-900",
        )?;
        assert!(reopen_task(&mut conn, "T-900", "currently claimed").is_err());

        // Done -> rejected
        conn.execute("UPDATE tasks SET state = 'done' WHERE id = 'T-900'", [])?;
        assert!(reopen_task(&mut conn, "T-900", "already done").is_err());

        // Missing -> rejected
        assert!(reopen_task(&mut conn, "T-MISSING", "missing").is_err());
        Ok(())
    }
}
