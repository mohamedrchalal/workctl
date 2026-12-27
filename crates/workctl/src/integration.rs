//! Fenced integration reviews pin a task submission, its candidate and the local target revision.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::build_target::{TargetResolutionPolicy, resolve_for_checkout};
use crate::config::{ClaimRules, DEFAULT_TARGET, Profile};
use crate::db::{TaskRecord, add_missing_columns, append_event, fetch_task, now_epoch_secs};
use crate::git::repo_root;
use crate::handoff::{pin_legacy_submission, reviewed_source};
use crate::integration_git::{
    check_candidate, is_ancestor, publish_local, recover_local_checkout, resolve,
};
use crate::rules::{self, Rules, Target};
use crate::trust;

pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS integration_leases (
            task_id TEXT PRIMARY KEY REFERENCES tasks(id),
            agent TEXT NOT NULL, fence INTEGER NOT NULL, task_fence INTEGER NOT NULL,
            source_branch TEXT NOT NULL, source_oid TEXT NOT NULL,
            base_oid TEXT NOT NULL, candidate_oid TEXT NOT NULL, expires_at INTEGER NOT NULL,
            phase TEXT NOT NULL CHECK (phase IN ('claimed','checking','verified','released','published')),
            attempt INTEGER NOT NULL,
            target_branch TEXT,
            lease_secs INTEGER,
            review_token TEXT
        );"
    )?;
    add_missing_columns(
        conn,
        "integration_leases",
        &[
            ("target_branch", "TEXT"),
            ("lease_secs", "INTEGER"),
            ("review_token", "TEXT"),
        ],
    )
}

#[derive(Debug)]
struct Lease {
    id: String,
    agent: String,
    fence: i64,
    task_fence: i64,
    branch: String,
    source: String,
    base: String,
    candidate: String,
    expires_at: i64,
    phase: String,
    attempt: i64,
    /// Branch that this review publishes to.
    target: String,
    duration_secs: i64,
}

/// What a verification runs, decided before it starts.
#[derive(Debug)]
struct Plan {
    rules: Rules,
    cargo_target_dir: Option<PathBuf>,
}

impl Plan {
    /// Reads the rules from the pinned base, never from the candidate, and requires trust.
    // @spec WCTL-CFG-003, WCTL-TRUST-001, WCTL-CFG-010
    fn load(conn: &Connection, root: &Path, lease: &Lease) -> Result<Self> {
        let target = Target {
            branch: lease.target.clone(),
            recorded: true,
        };
        let rules = rules::at_commit(root, target, lease.base.clone())?;
        trust::require(conn, &rules)?;
        let cargo_target_dir = match rules.config.profile {
            Profile::Rust => Some(
                resolve_for_checkout(root, Some(root), TargetResolutionPolicy::StrictCheckoutBase)?
                    .target_dir,
            ),
            Profile::Generic => None,
        };
        Ok(Self {
            rules,
            cargo_target_dir,
        })
    }

    fn run(&self, root: &Path, candidate: &str) -> Result<()> {
        rules::check_candidate_file(root, &self.rules, candidate)?;
        check_candidate(
            root,
            candidate,
            &self.rules.config.checks,
            self.cargo_target_dir.as_deref(),
        )
    }

    /// Fields that verification events add to the audit record.
    fn evidence(&self) -> Value {
        let mut fields = json!({
            "checks": self.rules.config.checks.commands(),
            "config_oid": self.rules.blob,
        });
        if let Some(dir) = &self.cargo_target_dir {
            fields["cargo_target_dir"] = json!(dir.display().to_string());
        }
        fields
    }
}

impl Lease {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("task_id")?,
            agent: row.get("agent")?,
            fence: row.get("fence")?,
            task_fence: row.get("task_fence")?,
            branch: row.get("source_branch")?,
            source: row.get("source_oid")?,
            base: row.get("base_oid")?,
            candidate: row.get("candidate_oid")?,
            expires_at: row.get("expires_at")?,
            phase: row.get("phase")?,
            attempt: row.get("attempt")?,
            // Reviews from before targets and lease lengths were stored had the built-in ones.
            target: row
                .get::<_, Option<String>>("target_branch")?
                .unwrap_or_else(|| DEFAULT_TARGET.to_owned()),
            duration_secs: row
                .get::<_, Option<i64>>("lease_secs")?
                .unwrap_or_else(|| ClaimRules::builtin().lease_secs),
        })
    }

    fn live(&self, now: i64) -> bool {
        self.expires_at > now && matches!(self.phase.as_str(), "claimed" | "checking" | "verified")
    }

    fn matches_task(&self, task: &TaskRecord) -> bool {
        self.task_fence == task.fence_token && task.branch.as_deref() == Some(&self.branch)
    }

    fn is_attempt(&self, prior: &Self) -> bool {
        self.phase == "checking" && self.fence == prior.fence && self.attempt == prior.attempt
    }

    fn availability(&self, task_state: &str, task_fence: i64, now: i64) -> &'static str {
        if matches!(self.phase.as_str(), "released" | "published") {
            return "closed";
        }
        if task_state != "in_review" || task_fence != self.task_fence {
            return "stale";
        }
        if self.expires_at <= now {
            return "expired";
        }
        match branch_tip(&self.branch) {
            Ok(oid) if oid == self.source => "live",
            Ok(_) => "stale",
            Err(_) => "source-unavailable",
        }
    }

    fn check_owner(&self, agent: &str, fence: i64) -> Result<()> {
        ensure!(
            self.agent == agent && self.fence == fence,
            "integration owner or fence mismatch for {}",
            self.id
        );
        Ok(())
    }

    fn admit(&self, task: &TaskRecord, now: i64) -> Result<()> {
        ensure!(
            task.state == "in_review" && self.matches_task(task),
            "task {} changed after review claim",
            task.id
        );
        ensure!(
            self.live(now) && self.phase == "verified",
            "publishing {} requires a live verified lease",
            task.id
        );
        Ok(())
    }

    fn check_source(&self) -> Result<()> {
        ensure!(
            branch_tip(&self.branch)? == self.source,
            "task branch {} moved since review claim",
            self.branch
        );
        Ok(())
    }

    fn check_base(&self) -> Result<()> {
        ensure!(
            branch_tip(&self.target)? == self.base,
            "{} moved since review claim for {}; release and prepare a fresh candidate",
            self.target,
            self.id
        );
        Ok(())
    }

    fn log(&self, tx: &Transaction<'_>, event: &str, detail: Option<&str>, now: i64) -> Result<()> {
        self.log_with(tx, event, detail, None, now)
    }

    fn log_with(
        &self,
        tx: &Transaction<'_>,
        event: &str,
        detail: Option<&str>,
        extra: Option<&Value>,
        now: i64,
    ) -> Result<()> {
        let mut evidence = json!({"integration_fence":self.fence,"task_fence":self.task_fence,
            "source_branch":self.branch,"source_oid":self.source,"base_oid":self.base,
            "candidate_oid":self.candidate,"phase":self.phase,"attempt":self.attempt,
            "expires_at":self.expires_at,"detail":detail,"target_branch":self.target});
        if let (Some(Value::Object(extra)), Some(fields)) = (extra, evidence.as_object_mut()) {
            fields.extend(extra.clone());
        }
        append_event(
            tx,
            &self.id,
            event,
            Some(&self.agent),
            Some(self.fence),
            &evidence.to_string(),
            now,
        )
    }

    fn save(
        &self,
        tx: &Transaction<'_>,
        event: &str,
        detail: Option<&str>,
        now: i64,
    ) -> Result<()> {
        self.save_with(tx, event, detail, None, now)
    }

    fn save_with(
        &self,
        tx: &Transaction<'_>,
        event: &str,
        detail: Option<&str>,
        extra: Option<&Value>,
        now: i64,
    ) -> Result<()> {
        let changed = tx.execute(
            "UPDATE integration_leases SET phase=?3, expires_at=?4, attempt=?5
             WHERE task_id=?1 AND fence=?2",
            params![
                self.id,
                self.fence,
                self.phase,
                self.expires_at,
                self.attempt
            ],
        )?;
        ensure!(changed == 1, "integration lease changed for {}", self.id);
        self.log_with(tx, event, detail, extra, now)
    }
}

fn lookup(conn: &Connection, id: &str) -> Result<Option<Lease>> {
    Ok(conn
        .query_row(
            "SELECT * FROM integration_leases WHERE task_id=?1",
            [id],
            Lease::read,
        )
        .optional()?)
}

fn submission(conn: &Connection, id: &str) -> Result<TaskRecord> {
    let task = fetch_task(conn, id)?.with_context(|| format!("unknown task {id}"))?;
    ensure!(
        task.state == "in_review",
        "task {id} must be in_review (currently {})",
        task.state
    );
    Ok(task)
}

fn branch(task: &TaskRecord) -> Result<&str> {
    task.branch
        .as_deref()
        .filter(|name| !name.is_empty())
        .context("review task has no submitted branch")
}

fn branch_tip(name: &str) -> Result<String> {
    resolve(&format!("refs/heads/{name}"))
}

/// Revisions and terms pinned by a review claim.
#[derive(Debug, Clone, Copy)]
struct Pins<'a> {
    source: &'a str,
    base: &'a str,
    candidate: &'a str,
    target: &'a str,
    lease_secs: i64,
}

// @spec WCTL-INT-001, WCTL-CFG-006
fn grant(
    tx: &Transaction<'_>,
    task: &TaskRecord,
    pins: Pins<'_>,
    agent: &str,
    now: i64,
) -> Result<Lease> {
    let previous = lookup(tx, &task.id)?;
    if let Some(old) = previous.as_ref().filter(|old| old.matches_task(task)) {
        ensure!(
            old.source == pins.source,
            "task {} has a different source at the same task fence; reopen and resubmit",
            task.id
        );
        ensure!(
            !old.live(now),
            "task {} already has a live integration lease held by {} at fence {}",
            task.id,
            old.agent,
            old.fence
        );
    }
    let fence = previous
        .map_or(0, |lease| lease.fence)
        .checked_add(1)
        .context("integration fence overflow")?;
    let lease = Lease {
        id: task.id.clone(),
        agent: agent.to_owned(),
        fence,
        task_fence: task.fence_token,
        branch: branch(task)?.to_owned(),
        source: pins.source.to_owned(),
        base: pins.base.to_owned(),
        candidate: pins.candidate.to_owned(),
        expires_at: now + pins.lease_secs,
        phase: "claimed".to_owned(),
        attempt: 0,
        target: pins.target.to_owned(),
        duration_secs: pins.lease_secs,
    };
    tx.execute("INSERT INTO integration_leases
        (task_id,agent,fence,task_fence,source_branch,source_oid,base_oid,candidate_oid,expires_at,phase,attempt,target_branch,lease_secs)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'claimed',0,?10,?11)
        ON CONFLICT(task_id) DO UPDATE SET agent=excluded.agent,fence=excluded.fence,
        task_fence=excluded.task_fence,source_branch=excluded.source_branch,source_oid=excluded.source_oid,
        base_oid=excluded.base_oid,candidate_oid=excluded.candidate_oid,expires_at=excluded.expires_at,
        phase='claimed',attempt=0,target_branch=excluded.target_branch,lease_secs=excluded.lease_secs",
        params![lease.id,lease.agent,fence,lease.task_fence,lease.branch,lease.source,lease.base,lease.candidate,lease.expires_at,lease.target,lease.duration_secs])?;
    lease.log(tx, "integration_claimed", None, now)?;
    Ok(lease)
}

// @spec WCTL-INT-001, WCTL-CFG-002, WCTL-CFG-004
pub fn claim(conn: &mut Connection, id: &str, agent: &str, candidate: Option<&str>) -> Result<i64> {
    ensure!(!agent.trim().is_empty(), "integration agent is required");
    pin_legacy_submission(conn, id)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = submission(&tx, id)?;
    let source = reviewed_source(&tx, &task)?;
    let rules = rules::load(Some(&tx), &repo_root()?)?;
    let branch_name = rules.target.branch.as_str();
    let base = match rules.commit {
        Some(commit) => commit,
        None => branch_tip(branch_name)?,
    };
    let revision = match candidate {
        Some(revision) => resolve(revision)?,
        None => source.clone(),
    };
    ensure!(
        is_ancestor(&source, &revision)?,
        "candidate does not contain submitted task {id}"
    );
    ensure!(
        is_ancestor(&base, &revision)?,
        "candidate does not contain current {branch_name}; prepare a candidate on {base}"
    );
    ensure!(
        branch_tip(branch(&task)?)? == source && branch_tip(branch_name)? == base,
        "submission or {branch_name} changed while claiming {id}"
    );
    let pins = Pins {
        source: &source,
        base: &base,
        candidate: &revision,
        target: branch_name,
        lease_secs: rules.config.lease_secs(),
    };
    let lease = grant(&tx, &task, pins, agent, now_epoch_secs()?)?;
    tx.commit()?;
    Ok(lease.fence)
}

fn owned(conn: &Connection, id: &str, agent: &str, fence: i64, now: i64) -> Result<Lease> {
    let task = submission(conn, id)?;
    let lease = lookup(conn, id)?.with_context(|| format!("no integration lease for {id}"))?;
    lease.check_owner(agent, fence)?;
    ensure!(
        lease.live(now),
        "integration lease for {id} expired or inactive"
    );
    ensure!(
        lease.matches_task(&task),
        "task {id} was resubmitted after review claim"
    );
    Ok(lease)
}

// @spec WCTL-INT-001
pub fn heartbeat(conn: &mut Connection, id: &str, agent: &str, fence: i64) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_epoch_secs()?;
    let mut lease = owned(&tx, id, agent, fence, now)?;
    lease.check_source()?;
    lease.expires_at = now + lease.duration_secs;
    lease.save(&tx, "integration_heartbeat", None, now)?;
    tx.commit()?;
    Ok(())
}

// @spec WCTL-INT-001
pub fn release(conn: &mut Connection, id: &str, agent: &str, fence: i64) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_epoch_secs()?;
    let mut lease = owned(&tx, id, agent, fence, now)?;
    lease.check_source()?;
    lease.phase = "released".into();
    lease.expires_at = now;
    lease.save(&tx, "integration_released", None, now)?;
    tx.commit()?;
    Ok(())
}

fn start_attempt(
    tx: &Transaction<'_>,
    id: &str,
    agent: &str,
    fence: i64,
    evidence: Option<&Value>,
    now: i64,
) -> Result<Lease> {
    let mut lease = owned(tx, id, agent, fence, now)?;
    lease.phase = "checking".into();
    lease.attempt = lease
        .attempt
        .checked_add(1)
        .context("integration attempt overflow")?;
    lease.save_with(tx, "integration_verify_started", None, evidence, now)?;
    Ok(lease)
}

/// Runs the checks for a pinned candidate and returns the Cargo target directory it used, if any.
// @spec WCTL-INT-002, WCTL-BUILD-001, WCTL-BUILD-002, WCTL-TRUST-001
pub fn verify(conn: &mut Connection, id: &str, agent: &str, fence: i64) -> Result<Option<PathBuf>> {
    let root = repo_root()?;
    // A review's base and target never change under one fence, so they can be read ahead.
    let pinned = owned(conn, id, agent, fence, now_epoch_secs()?)?;
    let plan = Plan::load(conn, &root, &pinned)?;
    let evidence = plan.evidence();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let attempt = start_attempt(&tx, id, agent, fence, Some(&evidence), now_epoch_secs()?)?;
    tx.commit()?;

    let checks = attempt
        .check_source()
        .and_then(|()| attempt.check_base())
        .and_then(|()| plan.run(&root, &attempt.candidate));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_epoch_secs()?;
    let mut current = owned(&tx, id, agent, fence, now)?;
    ensure!(
        current.is_attempt(&attempt),
        "integration verification attempt for {id} was superseded"
    );
    let result = checks
        .and_then(|()| current.check_source())
        .and_then(|()| current.check_base());
    let now = now_epoch_secs()?;
    ensure!(
        current.live(now),
        "integration lease expired during verification for {id}"
    );
    match &result {
        Ok(()) => {
            current.phase = "verified".into();
            current.save_with(&tx, "integration_verified", None, Some(&evidence), now)?;
        }
        Err(error) => {
            current.phase = "claimed".into();
            current.save_with(
                &tx,
                "integration_verify_failed",
                Some(&error.to_string()),
                Some(&evidence),
                now,
            )?;
        }
    }
    tx.commit()?;
    result.map(|()| plan.cargo_target_dir)
}

fn complete(
    tx: &Transaction<'_>,
    task: &TaskRecord,
    agent: Option<&str>,
    source: &str,
    main: &str,
    now: i64,
) -> Result<()> {
    let changed = tx.execute(
        "UPDATE tasks SET state='done', lease_expires_at=NULL, updated_at=?3
        WHERE id=?1 AND state='in_review' AND fence_token=?2",
        params![task.id, task.fence_token, now],
    )?;
    ensure!(changed == 1, "task {} changed during publication", task.id);
    append_event(
        tx,
        &task.id,
        "task_done",
        agent,
        Some(task.fence_token),
        &json!({"previous_state":"in_review","source_oid":source,"main_oid":main}).to_string(),
        now,
    )
}

fn record_publication(
    tx: &Transaction<'_>,
    lease: &mut Lease,
    task: &TaskRecord,
    main: &str,
    detail: &str,
    now: i64,
) -> Result<()> {
    lease.phase = "published".into();
    lease.expires_at = now;
    lease.save(tx, "integration_published", Some(detail), now)?;
    complete(tx, task, Some(&lease.agent), &lease.source, main, now)
}

// @spec WCTL-INT-003
pub fn publish(conn: &mut Connection, id: &str, agent: &str, fence: i64) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("unknown task {id}"))?;
    let mut lease = lookup(&tx, id)?.with_context(|| format!("no integration lease for {id}"))?;
    lease.check_owner(agent, fence)?;
    let target = lease.target.clone();
    let main = branch_tip(&target)?;
    if task.state == "done" && lease.phase == "published" {
        ensure!(
            is_ancestor(&lease.candidate, &main)?,
            "published revision is no longer reachable from {target}"
        );
        return Ok(());
    }
    lease.check_source()?;
    let already_landed = is_ancestor(&lease.candidate, &main)?;
    // Admission occurs under BEGIN IMMEDIATE. No owner or task fence can change
    // before commit, including when the clock crosses the deadline during Git's CAS.
    lease.admit(&task, now_epoch_secs()?)?;
    if already_landed {
        recover_local_checkout(&target)?;
    } else {
        ensure!(
            main == lease.base,
            "{target} moved since review claim; release and verify a fresh candidate"
        );
        publish_local(
            &target,
            &lease.base,
            &lease.candidate,
            &format!("refs/heads/{}", lease.branch),
            &lease.source,
        )?;
    }
    let main = branch_tip(&target)?;
    ensure!(
        is_ancestor(&lease.candidate, &main)?,
        "verified candidate is not in {target} after publication"
    );
    lease.check_source()?;
    let now = now_epoch_secs()?;
    let detail = if already_landed {
        format!("already reachable in {target}")
    } else {
        "fast-forward".to_owned()
    };
    record_publication(&tx, &mut lease, &task, &main, &detail, now)?;
    tx.commit()?;
    Ok(())
}

// @spec WCTL-INT-004, WCTL-INT-003
pub fn mark_done(conn: &mut Connection, id: &str) -> Result<()> {
    pin_legacy_submission(conn, id)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("unknown task {id}"))?;
    if task.state == "done" {
        return Ok(());
    }
    ensure!(
        task.state == "in_review",
        "mark-done requires an in_review task, found {}",
        task.state
    );
    let branch = branch(&task)?;
    let source = reviewed_source(&tx, &task)?;
    let chosen = rules::target(Some(&tx))?;
    rules::target_tip(&repo_root()?, &chosen)?;
    let target = chosen.branch;
    let main = branch_tip(&target)?;
    ensure!(
        is_ancestor(&source, &main)?,
        "submitted revision {source} is not reachable from {target}"
    );
    recover_local_checkout(&target)?;
    let now = now_epoch_secs()?;
    let mut recorded = lookup(&tx, id)?;
    let reconciled = if let Some(lease) = &mut recorded {
        let matches = lease.phase == "verified"
            && lease.matches_task(&task)
            && lease.source == source
            && lease.target == target;
        if matches && is_ancestor(&lease.candidate, &main)? {
            record_publication(&tx, lease, &task, &main, "reconciled by mark-done", now)?;
            true
        } else {
            lease.phase = "released".into();
            lease.expires_at = now;
            lease.save(&tx, "integration_closed", Some("manual completion"), now)?;
            false
        }
    } else {
        false
    };
    if !reconciled {
        complete(&tx, &task, None, &source, &main, now)?;
    }
    ensure!(
        branch_tip(branch)? == source && branch_tip(&target)? == main,
        "submission or {target} changed during mark-done"
    );
    tx.commit()?;
    Ok(())
}

// @spec WCTL-INT-001
pub fn status(conn: &Connection) -> Result<String> {
    let mut result = String::new();
    let now = now_epoch_secs()?;
    let mut stmt = conn.prepare(
        "SELECT t.id AS id,t.state AS task_state,t.fence_token AS current_fence,l.*
        FROM tasks t LEFT JOIN integration_leases l ON l.task_id=t.id
        WHERE t.state='in_review' OR l.task_id IS NOT NULL ORDER BY t.id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let task_state: String = row.get("task_state")?;
        if row.get::<_, Option<String>>("task_id")?.is_none() {
            writeln!(result, "{id} | task={task_state} | phase=unclaimed")?;
            continue;
        }
        let lease = Lease::read(row)?;
        let availability = lease.availability(&task_state, row.get("current_fence")?, now);
        writeln!(
            result,
            "{id} | task={task_state} | phase={} | lease={availability} | agent={} | fence={} | task_fence={} | branch={} | source={} | base={} | candidate={} | expires_at={}",
            lease.phase,
            lease.agent,
            lease.fence,
            lease.task_fence,
            lease.branch,
            lease.source,
            lease.base,
            lease.candidate,
            lease.expires_at
        )?;
    }
    if result.is_empty() {
        result.push_str("No integration reviews.\n");
    }
    Ok(result)
}

/// Returns tasks that currently have an open integration lease (`claimed`, `checking`, or `verified`).
// @spec WCTL-GC-002
pub fn open_leases_by_task(conn: &Connection) -> Result<BTreeMap<String, (String, String)>> {
    if !crate::db::table_exists(conn, "integration_leases")? {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn.prepare(
        "SELECT task_id, agent, phase
         FROM integration_leases
         WHERE phase IN ('claimed', 'checking', 'verified')
         ORDER BY task_id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut active = BTreeMap::new();
    for row in rows {
        let (task_id, agent, phase) = row?;
        active.insert(task_id, (agent, phase));
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task};

    fn pins(source: &str) -> Pins<'_> {
        Pins {
            source,
            base: "base",
            candidate: "candidate",
            target: "main",
            lease_secs: 1800,
        }
    }

    fn fixture() -> Result<Connection> {
        let mut conn = Connection::open_in_memory()?;
        crate::db::init_schema(&conn)?;
        init_schema(&conn)?;
        for id in ["T-A", "T-B"] {
            add_task(
                &mut conn,
                &NewTaskSpec {
                    id: id.into(),
                    segment: "test".into(),
                    title: "Test".into(),
                    scope_paths: vec![id.into()],
                    depends_on: vec![],
                    allow_hotspot: false,
                },
            )?;
            conn.execute(
                "UPDATE tasks SET state='in_review', branch=?1, fence_token=1 WHERE id=?2",
                params![format!("task/{id}"), id],
            )?;
        }
        Ok(conn)
    }

    // @spec WCTL-INT-001
    #[test]
    fn grants_are_per_task_and_expired_or_changed_submissions_get_new_fences() -> Result<()> {
        let mut conn = fixture()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let a = submission(&tx, "T-A")?;
        let b = submission(&tx, "T-B")?;
        let first = grant(&tx, &a, pins("a"), "alice", 1)?;
        assert_eq!(first.fence, 1);
        assert!(grant(&tx, &a, pins("a"), "bob", 2).is_err());
        assert_eq!(grant(&tx, &b, pins("b"), "bob", 2)?.fence, 1);
        let second = grant(&tx, &a, pins("a"), "bob", first.expires_at)?;
        assert_eq!(second.fence, 2);
        assert!(owned(&tx, "T-A", "alice", first.fence, first.expires_at).is_err());
        assert!(grant(&tx, &a, pins("revised"), "alice", second.expires_at).is_err());
        tx.execute("UPDATE tasks SET fence_token=2 WHERE id='T-A'", [])?;
        let replacement = grant(
            &tx,
            &submission(&tx, "T-A")?,
            pins("revised"),
            "alice",
            first.expires_at,
        )?;
        assert_eq!(replacement.fence, 3);
        tx.commit()?;
        Ok(())
    }

    // @spec WCTL-INT-001, WCTL-INT-002
    #[test]
    fn repeated_checks_supersede_receipts_and_reopened_tasks_reject_owners() -> Result<()> {
        let mut conn = fixture()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = submission(&tx, "T-A")?;
        let mut prior = grant(&tx, &task, pins("a"), "alice", 1)?;
        prior.phase = "verified".into();
        prior.save(&tx, "integration_verified", None, 2)?;
        let first = start_attempt(&tx, "T-A", "alice", 1, None, 5)?;
        let second = start_attempt(&tx, "T-A", "alice", 1, None, 6)?;
        assert!(second.attempt > first.attempt);
        assert_eq!(second.phase, "checking");
        assert!(!second.is_attempt(&first));
        tx.execute("UPDATE tasks SET state='ready' WHERE id='T-A'", [])?;
        assert!(owned(&tx, "T-A", "alice", 1, 7).is_err());
        tx.execute(
            "UPDATE tasks SET state='in_review', fence_token=2 WHERE id='T-A'",
            [],
        )?;
        assert!(owned(&tx, "T-A", "alice", 1, 8).is_err());
        let current = submission(&tx, "T-A")?;
        assert_eq!(grant(&tx, &current, pins("a"), "bob", 8)?.fence, 2);
        tx.commit()?;
        Ok(())
    }

    // @spec WCTL-INT-003
    #[test]
    fn a_publication_admitted_before_expiry_can_finish_under_its_write_lock() -> Result<()> {
        let mut conn = fixture()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let task = submission(&tx, "T-A")?;
        let mut lease = grant(&tx, &task, pins("a"), "alice", 1)?;
        assert!(lease.admit(&task, 2).is_err());
        lease.phase = "verified".into();
        lease.save(&tx, "integration_verified", None, 2)?;
        let deadline = lease.expires_at;
        assert!(lease.admit(&task, deadline).is_err());
        lease.admit(&task, deadline - 1)?;
        record_publication(
            &tx,
            &mut lease,
            &task,
            "candidate",
            "fast-forward",
            deadline + 1,
        )?;
        tx.commit()?;
        assert_eq!(
            fetch_task(&conn, "T-A")?.context("missing task")?.state,
            "done"
        );
        Ok(())
    }
}
