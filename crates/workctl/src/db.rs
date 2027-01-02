//! SQLite WAL task queue, fenced worktree leases, and write verification for `workctl`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::config::DbConfig;
use rusqlite::ffi::SQLITE_READONLY_ROLLBACK;
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
    params,
};
use serde::{Deserialize, Serialize};

use crate::checkout::{Checkout, LEASE_FILE, Observations, validate_task_id};
use crate::config::ClaimRules;
use crate::fixture::{FaultPoint, fault};
use crate::git::{
    current_branch, git_common_dir, merge_head, read_text_file, repo_root, show_path,
    staged_against, staged_files,
};
use crate::integration;
use crate::integration_git::is_ancestor;
use crate::lease::{ClaimIdentity, WorktreeLease};
use crate::readiness::{
    ReadinessBlocker, TaskReadiness, evaluate_task, format_blocker_line, format_claim_rejection,
    is_active_task_claim, load_open_integration_leases,
};
use crate::rules;
use crate::scope::{check_scopes, list_violations, violations};

/// Format of the ledger that this version reads and writes. It rises when an older version would
/// misread or damage a ledger, and `workctl version --json` prints it.
// @spec WCTL-VER-001
pub const LEDGER_FORMAT: i64 = 1;

/// How long a command waits for another one that is writing, as long as for the lease lock.
///
/// A publication holds the write lock while Git moves the branch and updates its checkout. With a
/// slow hook or a large checkout that takes many seconds, and a short wait would make the renewal
/// of another agent fail although nothing is wrong with its claim.
// @spec WCTL-INT-012
const WRITE_WAIT: Duration = Duration::from_secs(60);
/// Pause between two attempts to switch a new ledger to WAL mode.
const SWITCH_PAUSE: Duration = Duration::from_millis(10);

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

impl TaskRecord {
    /// Branch of the task. Until the first claim records one, it is the branch that a claim creates.
    #[must_use]
    pub fn branch_name(&self) -> String {
        let recorded = self.branch.clone();
        recorded.unwrap_or_else(|| self.default_branch())
    }

    fn default_branch(&self) -> String {
        format!("task/{}", self.id.to_lowercase())
    }

    /// Place that the ledger recorded for the task's checkout.
    #[must_use]
    pub fn recorded_checkout(&self, primary_root: &Path) -> Option<PathBuf> {
        recorded_checkout(self.worktree_path.as_deref(), primary_root)
    }
}

/// Reads a recorded place. Older ledgers hold paths relative to the primary checkout.
#[must_use]
pub fn recorded_checkout(worktree_path: Option<&str>, primary_root: &Path) -> Option<PathBuf> {
    let recorded = worktree_path.map(str::trim);
    recorded
        .filter(|path| !path.is_empty())
        .map(|path| primary_root.join(path))
}

/// Returns the task that `branch` is the recorded or the default branch of. If there are several, the
/// last one counts.
#[must_use]
pub fn task_on_branch<'a>(tasks: &'a [TaskRecord], branch: &str) -> Option<&'a TaskRecord> {
    tasks
        .iter()
        .rfind(|task| task.branch.as_deref() == Some(branch) || task.default_branch() == branch)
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

/// Returns the format number of a ledger. 0 means that it is new, or older than the number.
fn ledger_format(conn: &Connection) -> Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .context("the ledger's format number cannot be read")
}

/// Refuses a ledger that a newer version wrote. This version would miss the rules behind columns
/// that it does not know.
// @spec WCTL-VER-002
pub fn check_format(conn: &Connection) -> Result<()> {
    let found = ledger_format(conn)?;
    ensure!(
        found <= LEDGER_FORMAT,
        "this repository's ledger has format {found}, but this copy of workctl supports format {LEDGER_FORMAT} at most; run `workctl update`"
    );
    Ok(())
}

/// Opens `<git-common-dir>/workctl.db` configured for WAL concurrency.
///
/// Nothing is written before the format is known, not even the journal mode. SQLite also copies the
/// log into the ledger when the last connection closes, so that waits until the ledger is accepted.
// @spec WCTL-VER-002
pub fn open_db(git_common_dir: &Path) -> Result<Connection> {
    let db_path = git_common_dir.join("workctl.db");
    let conn = Connection::open(&db_path)
        .with_context(|| format!("failed to open {}", show_path(&db_path)))?;
    // Before anything else, so that the first upgrade of an older ledger waits as long as any other
    // change.
    conn.busy_timeout(WRITE_WAIT)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    check_format(&conn)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
    use_wal(&conn, WRITE_WAIT).context("failed to switch the ledger to WAL mode")?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

/// Switches a new ledger to WAL mode and waits up to `wait` for others that do the same. Nothing
/// happens if the ledger is in that mode already.
///
/// The busy timeout is not enough. For the switch, SQLite reads the ledger first and asks for the
/// write lock while it still holds the read lock. If somebody else has the write lock then, two
/// connections could wait for each other, so SQLite fails at once instead of waiting. A failed
/// attempt gives up the read lock, so the other one can go on and it is safe to try again.
// @spec WCTL-VER-004
fn use_wal(conn: &Connection, wait: Duration) -> Result<()> {
    let started = Instant::now();
    loop {
        // SQLite does wait for some of the locks, but no attempt may do so beyond the end.
        conn.busy_timeout(wait.saturating_sub(started.elapsed()))?;
        match conn.execute_batch("PRAGMA journal_mode = WAL;") {
            Ok(()) => break,
            Err(error) if is_busy(&error) && started.elapsed() < wait => {
                std::thread::sleep(SWITCH_PAUSE);
            }
            Err(error) => return Err(explain_wait(error, started)),
        }
    }
    conn.busy_timeout(wait)?;
    Ok(())
}

/// Starts a transaction that writes, and says in plain words if the wait for another one was too
/// long.
// @spec WCTL-INT-012
pub fn begin(conn: &mut Connection) -> Result<Transaction<'_>> {
    let started = Instant::now();
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| explain_wait(error, started))
}

/// Like [`begin`] for an upgrade, which runs before anything else can have started a transaction on
/// this connection.
fn begin_upgrade(conn: &Connection) -> Result<Transaction<'_>> {
    let started = Instant::now();
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|error| explain_wait(error, started))
}

fn is_busy(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
}

/// Names the time that really passed since `started`, because SQLite can also refuse without
/// waiting.
// @spec WCTL-INT-012
fn explain_wait(error: rusqlite::Error, started: Instant) -> anyhow::Error {
    if !is_busy(&error) {
        return error.into();
    }
    match started.elapsed().as_secs() {
        0 => anyhow!("another workctl command is still writing to the ledger; try again"),
        waited => anyhow!(
            "another workctl command is still writing to the ledger after {waited}s, probably a publication that waits for Git; try again"
        ),
    }
}

/// Opens `<git-common-dir>/workctl.db` in strictly read-only mode if it already exists. An older
/// ledger is read as it is.
///
/// A ledger without tables counts as none. Somebody is just creating it, or could not finish.
// @spec WCTL-GC-001, WCTL-VER-002, WCTL-VER-003, WCTL-VER-004
pub fn open_db_readonly(git_common_dir: &Path) -> Result<Option<Connection>> {
    let db_path = git_common_dir.join("workctl.db");
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("failed to open {} read-only", show_path(&db_path)))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA query_only = ON;",
    )
    .context("failed to configure SQLite read-only pragmas")?;
    check_format(&conn).map_err(explain_interruption)?;
    Ok(table_exists(&conn, "tasks")?.then_some(conn))
}

/// Names the way out if a command died during the first write to a new ledger. Its journal has to
/// be rolled back first, and a connection that only reads cannot do that.
// @spec WCTL-VER-004
fn explain_interruption(error: anyhow::Error) -> anyhow::Error {
    let unfinished = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error)
        .is_some_and(|found| found.extended_code == SQLITE_READONLY_ROLLBACK);
    if unfinished {
        error.context("a command was interrupted while it was writing to the ledger; run `workctl init`, which repairs it")
    } else {
        error
    }
}

/// Opens this clone's ledger for a command that may write, and creates or upgrades its tables.
pub fn open_ledger() -> Result<Connection> {
    let conn = open_db(&git_common_dir()?)?;
    upgrade(&conn)?;
    Ok(conn)
}

/// Brings a new or older ledger to this version's format, completely or not at all.
///
/// A column can be new without a new format number, so a ledger with the current number is looked at
/// as well. That takes no write lock unless something is missing.
// @spec WCTL-VER-003
fn upgrade(conn: &Connection) -> Result<()> {
    if ledger_format(conn)? == LEDGER_FORMAT {
        return create_tables(conn);
    }
    let tx = begin_upgrade(conn)?;
    // Another process may have upgraded the ledger while this one waited for the write lock.
    check_format(&tx)?;
    create_tables(&tx)?;
    tx.pragma_update(None, "user_version", LEDGER_FORMAT)?;
    tx.commit()?;
    Ok(())
}

fn create_tables(conn: &Connection) -> Result<()> {
    init_schema(conn)?;
    integration::init_schema(conn)
}

/// Opens this clone's ledger for a command that only reads. The ledger must exist.
pub fn read_ledger() -> Result<Connection> {
    open_db_readonly(&git_common_dir()?)?
        .context("task ledger is unavailable; initialize it with workctl init")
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

/// Upgrades a table written by an older version, in the caller's transaction if there is one.
// @spec WCTL-LEASE-004, WCTL-CFG-006, WCTL-VER-003
pub fn add_missing_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    if missing_columns(conn, table, columns)?.is_empty() {
        return Ok(());
    }
    if !conn.is_autocommit() {
        return add_columns(conn, table, columns);
    }
    let tx = begin_upgrade(conn)?;
    check_format(&tx)?;
    add_columns(&tx, table, columns)?;
    tx.commit()?;
    Ok(())
}

/// Adds what is still missing. Another process may have added it while this one waited for the
/// write lock.
fn add_columns(conn: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    for (name, kind) in missing_columns(conn, table, columns)? {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))?;
    }
    Ok(())
}

/// Returns those of `columns` that `table` lacks. A table that does not exist lacks all of them.
pub fn missing_columns<'a>(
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
    check_scopes(&spec.id, &spec.scope_paths)?;
    let now = now_epoch_secs()?;
    let scopes_json = serde_json::to_string(&spec.scope_paths)?;
    let deps_json = serde_json::to_string(&spec.depends_on)?;
    let tx = begin(conn)?;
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
/// A ready task has no holder. For a blocked one, show who set it aside without
/// changing the agent recorded on the task.
// @spec WCTL-HAND-005
pub fn list_tasks(conn: &Connection) -> Result<Vec<TaskRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, segment, title, state, scope_paths, depends_on, allow_hotspot,
                CASE WHEN state='blocked' AND agent IS NULL THEN
                    (SELECT e.agent FROM events e WHERE e.task_id=tasks.id
                     AND e.event_type='task_blocked' ORDER BY e.id DESC LIMIT 1)
                ELSE agent END, fence_token, lease_expires_at, branch, worktree_path, summary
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
pub(crate) fn claim_rules(conn: &Connection, task: &TaskRecord) -> Result<ClaimRules> {
    let Some(raw) = claim_column(conn, "claim_rules", &task.id)? else {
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
    let tx = begin(conn)?;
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
pub(super) fn held_task(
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

pub(crate) fn check_identity(
    conn: &Connection,
    task: &TaskRecord,
    identity: &ClaimIdentity,
) -> Result<()> {
    let stored = claim_column(conn, "claim_token", &task.id)?;
    identity.check(task, stored.as_deref())
}

/// Reads what a claim stored in a column that an older ledger lacks. There, no claim stored it.
/// `verify-write` can therefore check a commit without upgrading the ledger.
// @spec WCTL-VER-003
fn claim_column(conn: &Connection, column: &str, id: &str) -> Result<Option<String>> {
    if !missing_columns(conn, "tasks", &[(column, "TEXT")])?.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {column} FROM tasks WHERE id = ?1");
    Ok(conn.query_row(&sql, params![id], |row| row.get(0))?)
}

/// Returns what stops the holder of an expired lease from going on, or nothing while the lease is
/// live. Another task may have been claimed since it ran out, so only an answer from inside the
/// transaction that acts on it counts.
// @spec WCTL-LEASE-005, WCTL-HAND-003
pub(super) fn blockers_since_expiry(
    conn: &Connection,
    task: &TaskRecord,
    now: i64,
) -> Result<Vec<ReadinessBlocker>> {
    if is_active_task_claim(task, now) {
        return Ok(Vec::new());
    }
    Ok(evaluate_in_ledger(conn, &task.id, None, now)?.blockers)
}

/// Extends a lease by the length it was claimed with, for the caller that holds it.
// @spec WCTL-LEASE-004, WCTL-LEASE-005, WCTL-CFG-006
pub fn heartbeat_task(
    conn: &mut Connection,
    id: &str,
    agent: &str,
    identity: &ClaimIdentity,
) -> Result<i64> {
    let tx = begin(conn)?;
    let now = now_epoch_secs()?;
    let task = held_task(&tx, "heartbeat", id, agent, identity)?;
    let expires_at = now + claim_rules(&tx, &task)?.lease_secs;
    if let Some(blocker) = blockers_since_expiry(&tx, &task, now)?.first() {
        bail!(
            "the lease on `{id}` expired and can no longer be renewed: {}",
            format_blocker_line(blocker)
        );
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

/// Verifies branch protection, the caller's claim, Hotspot rules, and scope containment of what is
/// staged on a branch. Only reads the ledger.
// @spec WCTL-LEASE-001, WCTL-LEASE-004, WCTL-SCOPE-002, WCTL-HOTSPOT-001, WCTL-CFG-004
pub fn verify_write(conn: &Connection, claim: Option<&str>) -> Result<usize> {
    let branch = current_branch()?;
    let target = rules::target(Some(conn))?;
    if target.protects(&branch) {
        bail!(
            "direct commits or pushes to `{branch}` are forbidden; claim a task via `workctl claim <ID> --agent <name>`"
        );
    }

    let root = repo_root()?;
    let lease_path = root.join(LEASE_FILE);
    let raw_lease = read_text_file(&lease_path).with_context(|| {
        format!(
            "missing or unreadable {}; claim a task before committing",
            show_path(&lease_path)
        )
    })?;
    let lease: WorktreeLease =
        serde_json::from_str(&raw_lease).context("invalid JSON in .worktree-lease.json")?;

    let task = validate_active_lease(conn, &lease, &branch, claim)?;
    let mut files = staged_files()?;
    if let Some(landed) = merged_from_target(&root, &target)? {
        // Whatever is the same there was changed by others, reviewed and published.
        let own: BTreeSet<String> = staged_against(&landed)?.into_iter().collect();
        files.retain(|file| own.contains(file));
    }
    validate_file_scopes(&task, &claim_rules(conn, &task)?, &files)?;
    Ok(files.len())
}

/// Returns the commit that is being merged if it has landed on the target branch.
///
/// A commit that this branch has already is not one that Git would merge. Somebody could name one to
/// bring back old versions of files that are not theirs.
// @spec WCTL-SCOPE-002
fn merged_from_target(root: &Path, target: &rules::Target) -> Result<Option<String>> {
    let Some(merged) = merge_head()? else {
        return Ok(None);
    };
    let Some(tip) = rules::target_tip(root, target)? else {
        return Ok(None);
    };
    let landed = is_ancestor(&merged, &tip)? && !is_ancestor(&merged, "HEAD")?;
    Ok(landed.then_some(merged))
}

// @spec WCTL-LEASE-005, WCTL-HOOK-002
fn validate_active_lease(
    conn: &Connection,
    lease: &WorktreeLease,
    current_branch_name: &str,
    claim: Option<&str>,
) -> Result<TaskRecord> {
    let now = now_epoch_secs()?;
    let task = fetch_task(conn, &lease.task_id)?.with_context(|| {
        format!(
            "leased task `{}` does not exist in workctl.db",
            lease.task_id
        )
    })?;

    // Nobody has an identity for such a task, so asking for one would hide the reason.
    if task.state != "claimed" {
        bail!("{}", explain_unclaimed(&task)?);
    }
    check_identity(conn, &task, &ClaimIdentity::from_caller(claim)?)?;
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
        if let Some(blocker) = blockers_since_expiry(conn, &task, now)?.first() {
            bail!(
                "lease expired for `{}`. Stop writing. Renewal is blocked by {}",
                task.id,
                crate::output::visible(&format_blocker_line(blocker))
            );
        }
        bail!(
            "lease expired for `{}`; renew it with `workctl heartbeat {} --agent {}`",
            task.id,
            task.id,
            lease.agent
        );
    }
    Ok(task)
}

/// Says why nobody may commit to the branch of a task that is not claimed, and what to do instead.
// @spec WCTL-HOOK-002
fn explain_unclaimed(task: &TaskRecord) -> Result<String> {
    let id = &task.id;
    let next = next_step(task);
    let state = format!("task `{id}` is in state `{}`, not `claimed`", task.state);
    if task.state != "in_review" {
        return Ok(format!("{state}; {next}"));
    }
    // `git switch` refuses to leave a merge, and `git checkout` forgets it.
    let detach = if merge_head()?.is_some() {
        "`git update-ref --no-deref HEAD HEAD`, which keeps the merge in progress"
    } else {
        "`git switch --detach`, which keeps your staged changes"
    };
    Ok(format!(
        "{state}, and a commit here would change what was submitted\nTo prepare a merge candidate, leave the branch with {detach}. Commit there, then pin the result with `workctl integrate claim {id} --agent <NAME> --candidate HEAD`.\nTo change the submission itself, {next}."
    ))
}

/// How somebody gets to work on a task that nobody holds.
#[must_use]
pub fn next_step(task: &TaskRecord) -> String {
    let id = &task.id;
    match task.state.as_str() {
        "ready" => format!("claim it with `workctl claim {id} --agent <NAME>`"),
        "done" => "add a new task for more work".to_owned(),
        "blocked" => {
            format!("run `workctl reopen {id} --reason \"<ANSWER>\"` and claim the task again")
        }
        _ => format!("run `workctl reopen {id}` and claim the task again"),
    }
}

fn validate_file_scopes(task: &TaskRecord, rules: &ClaimRules, files: &[String]) -> Result<()> {
    let found = violations(task, rules, files);
    if found.is_empty() {
        return Ok(());
    }
    let hint = if merge_head()?.is_some() {
        "\nThis commit completes a merge, and only files that are exactly as on the target branch are left out of the check. Take the target's version of a file that is not yours, or use `git merge --abort` if you merged another branch, whose work has to land on the target first."
    } else {
        ""
    };
    bail!(
        "verify-write failed with {} violation(s):{}{hint}",
        found.len(),
        list_violations(task, &found)
    );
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

/// Appends to the history in the transaction of the change that it describes.
///
/// A command can run for a long time after it opened the ledger, such as a verification. If a newer
/// version upgraded the ledger meanwhile, this fails and the transaction changes nothing.
// @spec WCTL-VER-002
pub(super) fn append_event(
    tx: &Transaction<'_>,
    task_id: &str,
    event_type: &str,
    agent: Option<&str>,
    fence_token: Option<i64>,
    payload: &str,
    now: i64,
) -> Result<()> {
    check_format(tx)?;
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
    use crate::git::in_temp_dir;

    fn columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let names = stmt.query_map([table], |row| row.get(0))?;
        Ok(names.collect::<rusqlite::Result<_>>()?)
    }

    // @spec WCTL-VER-003
    #[test]
    fn an_upgrade_that_fails_leaves_the_old_ledger() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        create_tables(&conn)?;
        // The review table cannot be upgraded, because a view has its name.
        conn.execute_batch(
            "ALTER TABLE tasks DROP COLUMN claim_rules;
             DROP TABLE integration_leases;
             CREATE VIEW integration_leases AS SELECT id AS task_id FROM tasks;",
        )?;
        assert!(upgrade(&conn).is_err());
        assert!(!columns(&conn, "tasks")?.contains(&"claim_rules".to_owned()));
        assert_eq!(ledger_format(&conn)?, 0);

        conn.execute_batch("DROP VIEW integration_leases")?;
        upgrade(&conn)?;
        assert!(columns(&conn, "tasks")?.contains(&"claim_rules".to_owned()));
        assert_eq!(ledger_format(&conn)?, LEDGER_FORMAT);
        Ok(())
    }

    // @spec WCTL-VER-003
    #[test]
    fn a_column_without_a_new_number_is_added_too() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        upgrade(&conn)?;
        conn.execute_batch("ALTER TABLE integration_leases DROP COLUMN review_token")?;
        upgrade(&conn)?;
        assert!(columns(&conn, "integration_leases")?.contains(&"review_token".to_owned()));
        Ok(())
    }

    // @spec WCTL-VER-003, WCTL-CFG-006
    #[test]
    fn a_claim_in_an_older_ledger_is_read_without_its_columns() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        create_tables(&conn)?;
        conn.execute_batch(
            "INSERT INTO tasks (id, segment, title, state, scope_paths, depends_on, agent, fence_token, created_at, updated_at)
             VALUES ('T-1', 's', 't', 'claimed', '[]', '[]', 'a', 1, 1, 1);
             ALTER TABLE tasks DROP COLUMN claim_token;
             ALTER TABLE tasks DROP COLUMN claim_rules;",
        )?;
        let task = fetch_task(&conn, "T-1")?.context("task")?;
        assert_eq!(claim_rules(&conn, &task)?, ClaimRules::builtin());
        let identity = ClaimIdentity::from_caller(Some("f1-00000000000000000000000000000000"))?;
        let refused = check_identity(&conn, &task, &identity).map_err(|error| error.to_string());
        assert!(refused.is_err_and(|why| why.contains("older version")));
        Ok(())
    }

    // @spec WCTL-VER-002
    #[test]
    fn a_connection_from_before_an_upgrade_can_no_longer_write() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        upgrade(&conn)?;
        let spec = |id: &str| NewTaskSpec {
            id: id.to_owned(),
            segment: "s".to_owned(),
            title: "t".to_owned(),
            scope_paths: vec!["a/**".to_owned()],
            depends_on: Vec::new(),
            allow_hotspot: false,
        };
        add_task(&mut conn, &spec("T-1"))?;
        conn.pragma_update(None, "user_version", LEDGER_FORMAT + 1)?;
        assert!(add_task(&mut conn, &spec("T-2")).is_err());
        assert!(fetch_task(&conn, "T-2")?.is_none());
        assert!(upgrade(&conn).is_err());
        assert_eq!(ledger_format(&conn)?, LEDGER_FORMAT + 1);
        Ok(())
    }

    /// The first of two connections has the write lock of a ledger that is not in WAL mode yet, as
    /// while it is being created.
    // @spec WCTL-VER-004, WCTL-INT-012
    #[test]
    fn the_switch_to_wal_waits_as_long_as_it_says_and_can_be_repeated() -> Result<()> {
        in_temp_dir("switch", switch_while_locked)
    }

    fn switch_while_locked(dir: &Path) -> Result<()> {
        let path = dir.join("workctl.db");
        let creating = Connection::open(&path)?;
        creating.execute_batch("BEGIN IMMEDIATE")?;
        for (wait, claimed) in [(Duration::ZERO, None), (Duration::from_secs(1), Some(1))] {
            let waiting = Connection::open(&path)?;
            let started = Instant::now();
            let refused = use_wal(&waiting, wait).err().context("the lock is held")?;
            assert!(started.elapsed() >= wait);
            // The machine may be slow, so the time can be longer than the wait but never shorter.
            let text = refused.to_string();
            let named = text
                .split_once("ledger after ")
                .and_then(|(_, rest)| rest.split_once("s,"))
                .map(|(seconds, _)| seconds.parse::<u64>())
                .transpose()?;
            assert!(text.contains("still writing"), "{text}");
            assert!(named >= claimed, "{text}");
            assert!(named.unwrap_or(0) <= started.elapsed().as_secs(), "{text}");
        }
        creating.execute_batch("ROLLBACK")?;
        let next = open_db(dir)?;
        upgrade(&next)?;
        let mode: String = next.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
        assert_eq!(
            (mode.as_str(), ledger_format(&next)?),
            ("wal", LEDGER_FORMAT)
        );
        Ok(())
    }

    /// The upgrade of an older ledger comes before any other change, so it needs the same patience.
    // @spec WCTL-INT-012, WCTL-VER-003
    #[test]
    fn a_ledger_that_stays_locked_is_explained_also_during_an_upgrade() -> Result<()> {
        in_temp_dir("locked", |dir| {
            let (wait_millis, refusals) = refusals_while_locked(dir)?;
            assert_eq!(u128::try_from(wait_millis)?, WRITE_WAIT.as_millis());
            for refusal in refusals {
                let refusal = refusal.context("two transactions held the write lock")?;
                assert!(refusal.contains("still writing"), "{refusal}");
            }
            Ok(())
        })
    }

    /// Returns how long a new connection waits, and how it explains that it waited too long.
    fn refusals_while_locked(dir: &Path) -> Result<(i64, [Option<String>; 2])> {
        let mut writer = open_db(dir)?;
        let mut waiting = open_db(dir)?;
        let wait = waiting.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        waiting.busy_timeout(Duration::ZERO)?;
        let _held = begin(&mut writer)?;
        let text = |error: anyhow::Error| error.to_string();
        Ok((
            wait,
            [
                begin(&mut waiting).err().map(text),
                upgrade(&waiting).err().map(text),
            ],
        ))
    }
}
