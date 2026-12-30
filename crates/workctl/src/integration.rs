//! Fenced integration reviews pin a task submission, its candidate and the local target revision.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde_json::{Value, json};

use crate::build_target::{TargetResolutionPolicy, resolve_for_checkout};
use crate::config::{CONFIG_FILE, ClaimRules, DEFAULT_TARGET, Profile};
use crate::db::{
    TaskRecord, add_missing_columns, append_event, begin, fetch_task, missing_columns,
    now_epoch_secs, table_exists,
};
use crate::git::repo_root;
use crate::handoff::{pin_legacy_submission, reviewed_source};
use crate::integration_git::{
    check_candidate, is_ancestor, publish_local, recover_local_checkout, resolve,
};
use crate::integration_identity::{ReviewArg, belongs_to, issue};
use crate::integration_scope::{Accepted, Change, Landed, Landing, read_reason};
use crate::output::say;
use crate::rules::{self, Rules};
use crate::trust;

/// Columns that reviews of older versions lack.
const LATER_COLUMNS: [(&str, &str); 6] = [
    ("target_branch", "TEXT"),
    ("lease_secs", "INTEGER"),
    ("review_token", "TEXT"),
    ("self_review", "INTEGER"),
    ("allowed_reason", "TEXT"),
    ("allowed_paths", "TEXT"),
];

/// Creates or upgrades the table of reviews.
// @spec WCTL-INT-001, WCTL-INT-008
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
            review_token TEXT,
            self_review INTEGER,
            allowed_reason TEXT,
            allowed_paths TEXT
        );"
    )?;
    add_missing_columns(conn, "integration_leases", &LATER_COLUMNS)
}

/// Returns `true` for the phases in which a review can still be used, until it expires.
#[must_use]
pub fn is_open(phase: &str) -> bool {
    matches!(phase, "claimed" | "checking" | "verified")
}

/// Returns `true` for the phases of a review that has ended. There are no others than these and
/// those of [`is_open`], so any other word in the ledger is damage.
#[must_use]
pub fn is_closed(phase: &str) -> bool {
    matches!(phase, "released" | "published")
}

/// The caller of a command that acts on a claimed review.
#[derive(Debug, Clone, Copy)]
pub struct Reviewer<'a> {
    pub agent: &'a str,
    /// Must match if it is given. It proves nothing, because `integrate status` prints it.
    pub fence: Option<i64>,
    pub review: &'a ReviewArg,
}

impl Reviewer<'_> {
    /// Loads the review of `id` and proves that this caller holds it.
    // @spec WCTL-INT-008, WCTL-INT-009
    fn held(self, conn: &Connection, id: &str) -> Result<Lease> {
        let (lease, proven) = self.named(conn, id)?;
        ensure!(
            proven || !lease.closed(),
            "the review of `{id}` is already {}",
            lease.phase
        );
        ensure!(
            proven,
            "the review of `{id}` was claimed by an older version and has no identity; release it with `workctl integrate release {id} --agent {} --fence {}`, or let it expire, and claim it again",
            lease.agent,
            lease.fence
        );
        Ok(lease)
    }

    /// Like [`Self::held`], but the fence is enough for a review from before review identities.
    // @spec WCTL-INT-009
    fn releasable(self, conn: &Connection, id: &str) -> Result<Lease> {
        let (lease, proven) = self.named(conn, id)?;
        ensure!(
            proven || self.fence.is_some(),
            "the review of `{id}` was claimed by an older version and has no identity; pass --fence as shown by `workctl integrate status`"
        );
        Ok(lease)
    }

    /// Returns the review and whether the caller proved to hold it.
    fn named(self, conn: &Connection, id: &str) -> Result<(Lease, bool)> {
        let lease = lookup(conn, id)?.with_context(|| format!("no integration lease for {id}"))?;
        let proven = self.review.check(conn, id)?;
        ensure!(
            lease.agent == self.agent,
            "the review of `{id}` is held by `{}`, not `{}`",
            lease.agent,
            self.agent
        );
        ensure!(
            self.fence.is_none_or(|fence| fence == lease.fence),
            "integration fence mismatch for `{id}`: the review has fence {}",
            lease.fence
        );
        Ok((lease, proven))
    }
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
    /// Whether the reviewer has held the task. Unknown for reviews of older versions.
    self_review: Option<bool>,
    /// What the latest verification accepted outside the scope.
    accepted: Option<Accepted>,
}

/// What a verification runs, decided before it starts.
#[derive(Debug)]
struct Plan {
    rules: Rules,
    accepted: Option<Accepted>,
    cargo_target_dir: Option<PathBuf>,
}

impl Plan {
    /// Reads the rules from the pinned base, never from the candidate. Requires that the task may
    /// change what the candidate changes, and that the checks are trusted.
    // @spec WCTL-CFG-003, WCTL-TRUST-001, WCTL-CFG-010, WCTL-INT-005
    fn load(
        conn: &Connection,
        root: &Path,
        task: &TaskRecord,
        lease: &Lease,
        reason: Option<&str>,
    ) -> Result<Self> {
        let rules = rules::on_target(root, &lease.target, &lease.base)?;
        let accepted =
            Change::between(root, &rules, &lease.base, &lease.candidate)?.judge(task, reason)?;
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
            accepted,
            cargo_target_dir,
        })
    }

    /// Runs the checks and returns how many ignored files they could see.
    fn run(&self, root: &Path, candidate: &str) -> Result<usize> {
        rules::check_candidate_file(root, &self.rules, candidate)?;
        if self.changes_checks(root, candidate) {
            say!(
                "note: the candidate changes the list of checks; this verification runs the list from the pinned base of `{}`",
                self.rules.target.branch
            )?;
        }
        check_candidate(
            root,
            candidate,
            &self.rules.config.checks,
            self.cargo_target_dir.as_deref(),
            &self.rules.config.disposable_files,
        )
    }

    /// Whether the candidate has another list of checks than the one that runs. An unusable file is
    /// refused elsewhere.
    // @spec WCTL-TRUST-001, WCTL-CFG-003
    fn changes_checks(&self, root: &Path, candidate: &str) -> bool {
        rules::at_commit(root, self.rules.target.clone(), candidate.to_owned())
            .is_ok_and(|proposed| proposed.config.checks != self.rules.config.checks)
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
        if let Some(accepted) = &self.accepted {
            fields["out_of_scope"] = accepted.evidence();
        }
        fields
    }
}

impl Lease {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        // These columns say nothing about a review that an older version claimed.
        let current = row
            .get::<_, Option<String>>("review_token")?
            .is_some_and(|identity| belongs_to(&identity, row.get("fence").unwrap_or_default()));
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
            self_review: row
                .get::<_, Option<bool>>("self_review")?
                .filter(|_| current),
            accepted: read_accepted(row)?.filter(|_| current),
        })
    }

    fn closed(&self) -> bool {
        !is_open(&self.phase)
    }

    fn live(&self, now: i64) -> bool {
        self.expires_at > now && !self.closed()
    }

    fn matches_task(&self, task: &TaskRecord) -> bool {
        self.task_fence == task.fence_token && task.branch.as_deref() == Some(&self.branch)
    }

    fn is_attempt(&self, prior: &Self) -> bool {
        self.phase == "checking" && self.fence == prior.fence && self.attempt == prior.attempt
    }

    /// Says why nobody works on the review any more, or nothing if somebody may. A review that
    /// expired, or whose task was reopened or submitted again, keeps its phase.
    fn ended(&self, task_state: &str, task_fence: i64, now: i64) -> Option<&'static str> {
        if self.closed() {
            Some("closed")
        } else if task_state != "in_review" || task_fence != self.task_fence {
            Some("stale")
        } else if self.expires_at <= now {
            Some("expired")
        } else {
            None
        }
    }

    /// Says whether the branch still is what a review that has not ended is about.
    fn source_state(&self) -> &'static str {
        match branch_tip(&self.branch) {
            Ok(oid) if oid == self.source => "live",
            Ok(_) => "stale",
            Err(_) => "source-unavailable",
        }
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
            "expires_at":self.expires_at,"detail":detail,"target_branch":self.target,
            "self_review":self.self_review});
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
        let (reason, paths) = match &self.accepted {
            Some(accepted) => (
                Some(&accepted.reason),
                Some(serde_json::to_string(&accepted.paths)?),
            ),
            None => (None, None),
        };
        let changed = tx.execute(
            "UPDATE integration_leases SET phase=?3, expires_at=?4, attempt=?5,
             allowed_reason=?6, allowed_paths=?7
             WHERE task_id=?1 AND fence=?2",
            params![
                self.id,
                self.fence,
                self.phase,
                self.expires_at,
                self.attempt,
                reason,
                paths
            ],
        )?;
        ensure!(changed == 1, "integration lease changed for {}", self.id);
        self.log_with(tx, event, detail, extra, now)
    }
}

fn read_accepted(row: &Row<'_>) -> rusqlite::Result<Option<Accepted>> {
    let reason: Option<String> = row.get("allowed_reason")?;
    let paths: Option<String> = row.get("allowed_paths")?;
    let (Some(reason), Some(paths)) = (reason, paths) else {
        return Ok(None);
    };
    let paths = serde_json::from_str(&paths).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(Some(Accepted { reason, paths }))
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

/// Returns `true` if a claim on the task was ever made under this name. Names are statements, so
/// `false` does not prove that somebody else did the work.
// @spec WCTL-INT-010
fn has_held(conn: &Connection, id: &str, agent: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE task_id = ?1 AND agent = ?2
         AND event_type IN ('task_claimed', 'task_recovered'))",
        [id, agent],
        |row| row.get(0),
    )?)
}

/// Gives the review to `agent` and returns it with its new identity.
// @spec WCTL-INT-001, WCTL-INT-008, WCTL-INT-010, WCTL-CFG-006
fn grant(
    tx: &Transaction<'_>,
    task: &TaskRecord,
    pins: Pins<'_>,
    agent: &str,
    now: i64,
) -> Result<(Lease, String)> {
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
        self_review: Some(has_held(tx, &task.id, agent)?),
        accepted: None,
    };
    let identity = issue(tx, fence)?;
    tx.execute("INSERT INTO integration_leases
        (task_id,agent,fence,task_fence,source_branch,source_oid,base_oid,candidate_oid,expires_at,phase,attempt,target_branch,lease_secs,
        review_token,self_review)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'claimed',0,?10,?11,?12,?13)
        ON CONFLICT(task_id) DO UPDATE SET agent=excluded.agent,fence=excluded.fence,
        task_fence=excluded.task_fence,source_branch=excluded.source_branch,source_oid=excluded.source_oid,
        base_oid=excluded.base_oid,candidate_oid=excluded.candidate_oid,expires_at=excluded.expires_at,
        phase='claimed',attempt=0,target_branch=excluded.target_branch,lease_secs=excluded.lease_secs,
        review_token=excluded.review_token,self_review=excluded.self_review,allowed_reason=NULL,allowed_paths=NULL",
        params![lease.id,lease.agent,fence,lease.task_fence,lease.branch,lease.source,lease.base,lease.candidate,lease.expires_at,lease.target,lease.duration_secs,
        identity,lease.self_review])?;
    lease.log(tx, "integration_claimed", None, now)?;
    Ok((lease, identity))
}

/// A granted review. The identity exists nowhere else outside the ledger, so this has no `Debug`.
pub struct ClaimedReview {
    pub fence: i64,
    pub self_review: bool,
    pub identity: String,
    /// Submitted branch and the commit that is pinned from it.
    pub branch: String,
    pub source: String,
    /// Branch that the review publishes to, and its pinned commit.
    pub target: String,
    pub base: String,
    pub candidate: String,
}

// @spec WCTL-INT-001, WCTL-INT-010, WCTL-CFG-002, WCTL-CFG-004
pub fn claim(
    conn: &mut Connection,
    id: &str,
    agent: &str,
    candidate: Option<&str>,
) -> Result<ClaimedReview> {
    ensure!(!agent.trim().is_empty(), "integration agent is required");
    pin_legacy_submission(conn, id)?;
    let tx = begin(conn)?;
    let task = submission(&tx, id)?;
    let source = reviewed_source(&tx, &task)?;
    let rules = rules::load(Some(&tx), &repo_root()?)?;
    let branch_name = rules.target.branch.as_str();
    ensure!(
        rules.config.self_review || !has_held(&tx, id, agent)?,
        "`{agent}` has held `{id}`, and `self_review = false` in `{CONFIG_FILE}` on `{branch_name}` requires another reviewer"
    );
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
    let (lease, identity) = grant(&tx, &task, pins, agent, now_epoch_secs()?)?;
    tx.commit()?;
    Ok(ClaimedReview {
        fence: lease.fence,
        self_review: lease.self_review == Some(true),
        identity,
        branch: lease.branch,
        source: lease.source,
        target: lease.target,
        base: lease.base,
        candidate: lease.candidate,
    })
}

fn owned(conn: &Connection, id: &str, caller: Reviewer<'_>, now: i64) -> Result<Lease> {
    let task = submission(conn, id)?;
    active(caller.held(conn, id)?, &task, now)
}

fn active(lease: Lease, task: &TaskRecord, now: i64) -> Result<Lease> {
    let id = &task.id;
    ensure!(
        lease.live(now),
        "integration lease for {id} expired or inactive"
    );
    ensure!(
        lease.matches_task(task),
        "task {id} was resubmitted after review claim"
    );
    Ok(lease)
}

// @spec WCTL-INT-001, WCTL-INT-008
pub fn heartbeat(conn: &mut Connection, id: &str, caller: Reviewer<'_>) -> Result<()> {
    let tx = begin(conn)?;
    let now = now_epoch_secs()?;
    let mut lease = owned(&tx, id, caller, now)?;
    lease.check_source()?;
    lease.expires_at = now + lease.duration_secs;
    lease.save(&tx, "integration_heartbeat", None, now)?;
    tx.commit()?;
    Ok(())
}

// @spec WCTL-INT-001, WCTL-INT-008, WCTL-INT-009
pub fn release(conn: &mut Connection, id: &str, caller: Reviewer<'_>) -> Result<()> {
    let tx = begin(conn)?;
    let now = now_epoch_secs()?;
    let task = submission(&tx, id)?;
    let mut lease = active(caller.releasable(&tx, id)?, &task, now)?;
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
    caller: Reviewer<'_>,
    accepted: Option<Accepted>,
    evidence: Option<&Value>,
    now: i64,
) -> Result<Lease> {
    let mut lease = owned(tx, id, caller, now)?;
    lease.phase = "checking".into();
    lease.accepted = accepted;
    lease.attempt = lease
        .attempt
        .checked_add(1)
        .context("integration attempt overflow")?;
    lease.save_with(tx, "integration_verify_started", None, evidence, now)?;
    Ok(lease)
}

/// Compares a pinned candidate with the scope of its task, runs the checks for it, and returns the
/// Cargo target directory it used, if any. `allow` is the reason for accepting files outside the
/// scope.
// @spec WCTL-INT-002, WCTL-INT-005, WCTL-INT-006, WCTL-BUILD-001, WCTL-BUILD-002, WCTL-TRUST-001
pub fn verify(
    conn: &mut Connection,
    id: &str,
    caller: Reviewer<'_>,
    allow: Option<&str>,
) -> Result<Option<PathBuf>> {
    let reason = read_reason(allow)?;
    let root = repo_root()?;
    // The pins of a review never change under one identity, so they can be read ahead.
    let pinned = owned(conn, id, caller, now_epoch_secs()?)?;
    let plan = Plan::load(conn, &root, &submission(conn, id)?, &pinned, reason)?;
    let mut evidence = plan.evidence();

    let tx = begin(conn)?;
    let attempt = start_attempt(
        &tx,
        id,
        caller,
        plan.accepted.clone(),
        Some(&evidence),
        now_epoch_secs()?,
    )?;
    tx.commit()?;

    let checks = attempt
        .check_source()
        .and_then(|()| attempt.check_base())
        .and_then(|()| plan.run(&root, &attempt.candidate));

    let tx = begin(conn)?;
    let now = now_epoch_secs()?;
    let mut current = owned(&tx, id, caller, now)?;
    ensure!(
        current.is_attempt(&attempt),
        "integration verification attempt for {id} was superseded"
    );
    let result = checks.and_then(|ignored| {
        current.check_source()?;
        current.check_base()?;
        Ok(ignored)
    });
    let now = now_epoch_secs()?;
    ensure!(
        current.live(now),
        "integration lease expired during verification for {id}"
    );
    match &result {
        Ok(ignored) => {
            evidence["ignored_files"] = json!(ignored);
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
    result.map(|_| plan.cargo_target_dir)
}

fn complete(
    tx: &Transaction<'_>,
    task: &TaskRecord,
    agent: Option<&str>,
    source: &str,
    main: &str,
    extra: Option<&Value>,
    now: i64,
) -> Result<()> {
    let mut payload = json!({"previous_state":"in_review","source_oid":source,"main_oid":main});
    if let (Some(Value::Object(extra)), Some(fields)) = (extra, payload.as_object_mut()) {
        fields.extend(extra.clone());
    }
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
        &payload.to_string(),
        now,
    )
}

fn record_publication(
    tx: &Transaction<'_>,
    lease: &mut Lease,
    task: &TaskRecord,
    main: &str,
    detail: &str,
    extra: Option<&Value>,
    now: i64,
) -> Result<()> {
    lease.phase = "published".into();
    lease.expires_at = now;
    lease.save(tx, "integration_published", Some(detail), now)?;
    let agent = Some(lease.agent.as_str());
    complete(tx, task, agent, &lease.source, main, extra, now)
}

/// Where a publication left the target branch.
#[derive(Debug)]
pub struct Published {
    pub target: String,
    pub tip: String,
    /// The commit that the target was forwarded from, unless it already had the candidate.
    pub forwarded_from: Option<String>,
}

/// Lands a verified candidate and completes its task, or finishes a publication that was
/// interrupted.
///
/// Others wait for the write lock of this transaction, so it holds only what must be one step with
/// the ledger. The files are compared with the scope from commits that cannot change, before it
/// starts. Inside, the result is judged against the task and the review as they are then.
// @spec WCTL-INT-003, WCTL-INT-005, WCTL-INT-012
pub fn publish(conn: &mut Connection, id: &str, caller: Reviewer<'_>) -> Result<Published> {
    let seen = caller.held(conn, id)?;
    let change = if seen.phase == "published" {
        None
    } else {
        let root = repo_root()?;
        Some(Change::pinned(
            &root,
            &seen.target,
            &seen.base,
            &seen.candidate,
        )?)
    };

    let tx = begin(conn)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("unknown task {id}"))?;
    let mut lease = caller.held(&tx, id)?;
    let target = lease.target.clone();
    let main = branch_tip(&target)?;
    if task.state == "done" && lease.phase == "published" {
        ensure!(
            is_ancestor(&lease.candidate, &main)?,
            "published revision is no longer reachable from {target}"
        );
        return Ok(Published {
            target,
            tip: main,
            forwarded_from: None,
        });
    }
    lease.check_source()?;
    let already_landed = is_ancestor(&lease.candidate, &main)?;
    // Admission occurs under BEGIN IMMEDIATE. No owner or task fence can change
    // before commit, including when the clock crosses the deadline during Git's CAS.
    lease.admit(&task, now_epoch_secs()?)?;
    change
        .filter(|change| change.is_between(&lease.base, &lease.candidate))
        .with_context(|| format!("the review of {id} changed; nothing was published, try again"))?
        .confirm(&task, lease.accepted.as_ref())?;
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
    record_publication(&tx, &mut lease, &task, &main, &detail, None, now)?;
    tx.commit()?;
    Ok(Published {
        target,
        tip: main,
        forwarded_from: (!already_landed).then_some(lease.base),
    })
}

/// Completes a task that somebody merged by hand. Returns what a person should know about it.
///
/// The comparison with the scope uses the submission, the review and the target that this
/// transaction has read. Otherwise the task could be resubmitted in between, and its history would
/// name the files of another submission.
// @spec WCTL-INT-004, WCTL-INT-003, WCTL-INT-007
pub fn mark_done(conn: &mut Connection, id: &str) -> Result<Option<String>> {
    pin_legacy_submission(conn, id)?;
    let tx = begin(conn)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("unknown task {id}"))?;
    if task.state == "done" {
        return Ok(None);
    }
    ensure!(
        task.state == "in_review",
        "mark-done requires an in_review task, found {}",
        task.state
    );
    let branch = branch(&task)?;
    let source = reviewed_source(&tx, &task)?;
    let root = repo_root()?;
    let chosen = rules::target(Some(&tx))?;
    rules::target_tip(&root, &chosen)?;
    let target = chosen.branch;
    let main = branch_tip(&target)?;
    ensure!(
        is_ancestor(&source, &main)?,
        "submitted revision {source} is not reachable from {target}"
    );
    recover_local_checkout(&target)?;
    let mut recorded = lookup(&tx, id)?;
    let reviewed = recorded
        .as_ref()
        .filter(|lease| lease.matches_task(&task) && lease.target == target)
        .map(|lease| lease.base.as_str());
    let landing = Landing {
        source: &source,
        target: &target,
        tip: &main,
        reviewed,
    };
    let landed = Landed::compare(&root, &task, landing);
    let evidence = landed.evidence();
    let now = now_epoch_secs()?;
    let reconciled = if let Some(lease) = &mut recorded {
        let matches = lease.phase == "verified"
            && lease.matches_task(&task)
            && lease.source == source
            && lease.target == target;
        if matches && is_ancestor(&lease.candidate, &main)? {
            let detail = "reconciled by mark-done";
            record_publication(&tx, lease, &task, &main, detail, Some(&evidence), now)?;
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
        complete(&tx, &task, None, &source, &main, Some(&evidence), now)?;
    }
    ensure!(
        branch_tip(branch)? == source && branch_tip(&target)? == main,
        "submission or {target} changed during mark-done"
    );
    tx.commit()?;
    Ok(landed.message(&task))
}

/// Builds the query for [`status`]. An older ledger has no table of reviews or lacks some of its
/// columns, and is read without upgrading it.
// @spec WCTL-VER-003
fn status_query(conn: &Connection) -> Result<String> {
    let mut absent = String::new();
    for (name, _) in missing_columns(conn, "integration_leases", &LATER_COLUMNS)? {
        write!(absent, ",NULL AS {name}")?;
    }
    let reviews = if table_exists(conn, "integration_leases")? {
        "integration_leases"
    } else {
        "(SELECT NULL AS task_id, NULL AS expires_at)"
    };
    Ok(format!(
        "SELECT t.id AS id,t.state AS task_state,t.fence_token AS current_fence,l.*{absent},
            strftime('%Y-%m-%dT%H:%M:%SZ',l.expires_at,'unixepoch') AS ends
        FROM tasks t LEFT JOIN {reviews} l ON l.task_id=t.id
        WHERE (t.state='in_review' OR l.task_id IS NOT NULL) AND t.id=ifnull(?1,t.id)
        ORDER BY t.id"
    ))
}

/// Lists all reviews, or only the one of `id`, one per line. First comes what somebody works on,
/// then what waits for a reviewer, then what is over.
// @spec WCTL-INT-001, WCTL-INT-010, WCTL-VER-003
pub fn status(conn: &Connection, id: Option<&str>) -> Result<String> {
    let mut lines = Vec::new();
    let now = now_epoch_secs()?;
    let mut stmt = conn.prepare(&status_query(conn)?)?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let task_state: String = row.get("task_state")?;
        let waiting = if task_state == "in_review" { 1 } else { 2 };
        if row.get::<_, Option<String>>("task_id")?.is_none() {
            lines.push((
                waiting,
                format!("{id} | task={task_state} | phase=unclaimed\n"),
            ));
            continue;
        }
        let lease = Lease::read(row)?;
        let ended = lease.ended(&task_state, row.get("current_fence")?, now);
        let availability = ended.unwrap_or_else(|| lease.source_state());
        let line = format!(
            "{id} | task={task_state} | phase={} | lease={availability} | agent={} | fence={} | task_fence={} | branch={} | source={} | base={} | candidate={} | expires_at={} | self_review={} | {}\n",
            lease.phase,
            lease.agent,
            lease.fence,
            lease.task_fence,
            lease.branch,
            lease.source,
            lease.base,
            lease.candidate,
            lease.expires_at,
            match lease.self_review {
                Some(true) => "yes",
                Some(false) => "no",
                None => "-",
            },
            describe_end(
                row.get::<_, Option<String>>("ends")?.as_deref(),
                ended.is_none(),
                lease.expires_at.saturating_sub(now)
            )
        );
        lines.push((ended.map_or(0, |_| waiting), line));
    }
    if !lines.is_empty() {
        // The query sorts by task, and this keeps that order among equals.
        lines.sort_by_key(|(rank, _)| *rank);
        return Ok(lines.into_iter().map(|(_, line)| line).collect());
    }
    let Some(id) = id else {
        return Ok("No integration reviews.\n".to_owned());
    };
    let task = fetch_task(conn, id)?.with_context(|| format!("task `{id}` not found"))?;
    Ok(format!(
        "No integration review of {id}, which is {}.\n",
        task.state
    ))
}

/// Shows when a review ends or ended, for people. `expires_at` has the same time for programs. A
/// review that something else ended before its time has no known end.
fn describe_end(ends: Option<&str>, open: bool, remaining: i64) -> String {
    let ends = ends.unwrap_or("-");
    if open {
        format!("ends={ends} (in {} min)", remaining.saturating_add(59) / 60)
    } else if remaining > 0 {
        "ended=-".to_owned()
    } else {
        format!("ended={ends}")
    }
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

    /// Proof of the review with `identity`, as its holder would pass it.
    fn proof(identity: &str) -> ReviewArg {
        ReviewArg {
            review: Some(identity.to_owned()),
        }
    }

    fn reviewer<'a>(agent: &'a str, review: &'a ReviewArg) -> Reviewer<'a> {
        Reviewer {
            agent,
            fence: None,
            review,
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
        let tx = begin(&mut conn)?;
        let a = submission(&tx, "T-A")?;
        let b = submission(&tx, "T-B")?;
        let (first, identity) = grant(&tx, &a, pins("a"), "alice", 1)?;
        let alice = proof(&identity);
        assert_eq!(first.fence, 1);
        owned(&tx, "T-A", reviewer("alice", &alice), 2)?;
        assert!(grant(&tx, &a, pins("a"), "bob", 2).is_err());
        assert_eq!(grant(&tx, &b, pins("b"), "bob", 2)?.0.fence, 1);
        let (second, _) = grant(&tx, &a, pins("a"), "bob", first.expires_at)?;
        assert_eq!(second.fence, 2);
        assert!(owned(&tx, "T-A", reviewer("alice", &alice), first.expires_at).is_err());
        assert!(grant(&tx, &a, pins("revised"), "alice", second.expires_at).is_err());
        tx.execute("UPDATE tasks SET fence_token=2 WHERE id='T-A'", [])?;
        let (replacement, _) = grant(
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
        let tx = begin(&mut conn)?;
        let task = submission(&tx, "T-A")?;
        let (mut prior, identity) = grant(&tx, &task, pins("a"), "alice", 1)?;
        let proof = proof(&identity);
        let alice = reviewer("alice", &proof);
        prior.phase = "verified".into();
        prior.save(&tx, "integration_verified", None, 2)?;
        let accepted = Accepted {
            reason: "agreed".into(),
            paths: vec!["b".into()],
        };
        let first = start_attempt(&tx, "T-A", alice, Some(accepted.clone()), None, 5)?;
        assert_eq!(
            lookup(&tx, "T-A")?.context("lease")?.accepted,
            Some(accepted)
        );
        let second = start_attempt(&tx, "T-A", alice, None, None, 6)?;
        // An override belongs to one attempt.
        assert_eq!(lookup(&tx, "T-A")?.context("lease")?.accepted, None);
        assert!(second.attempt > first.attempt);
        assert_eq!(second.phase, "checking");
        assert!(!second.is_attempt(&first));
        tx.execute("UPDATE tasks SET state='ready' WHERE id='T-A'", [])?;
        assert!(owned(&tx, "T-A", alice, 7).is_err());
        tx.execute(
            "UPDATE tasks SET state='in_review', fence_token=2 WHERE id='T-A'",
            [],
        )?;
        assert!(owned(&tx, "T-A", alice, 8).is_err());
        let current = submission(&tx, "T-A")?;
        assert_eq!(grant(&tx, &current, pins("a"), "bob", 8)?.0.fence, 2);
        tx.commit()?;
        Ok(())
    }

    /// First what somebody works on, then what waits for a reviewer, then what is over.
    // @spec WCTL-INT-010
    #[test]
    fn the_status_lists_live_reviews_first_and_ended_ones_last() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        crate::db::init_schema(&conn)?;
        init_schema(&conn)?;
        let future = i64::MAX;
        for (id, state, fence, review) in [
            ("T-1", "ready", 1, Some(("released", 1))),
            ("T-2", "in_review", 1, None),
            ("T-3", "in_review", 1, Some(("verified", future))),
            ("T-4", "in_review", 1, Some(("claimed", 1))),
            ("T-5", "in_review", 2, Some(("claimed", future))),
            ("T-6", "done", 1, Some(("published", 1))),
            ("T-7", "in_review", 1, Some(("checking", future))),
            ("T-8", "ready", 1, Some(("claimed", future))),
            ("T-9", "in_review", 1, Some(("released", 1))),
        ] {
            conn.execute(
                "INSERT INTO tasks (id,segment,title,state,scope_paths,depends_on,fence_token,created_at,updated_at)
                 VALUES (?1,'s','t',?2,'[]','[]',?3,1,1)",
                params![id, state, fence],
            )?;
            if let Some((phase, expires_at)) = review {
                conn.execute(
                    "INSERT INTO integration_leases (task_id,agent,fence,task_fence,source_branch,
                        source_oid,base_oid,candidate_oid,expires_at,phase,attempt)
                     VALUES (?1,'rita',1,1,'task/none','s','b','c',?2,?3,0)",
                    params![id, expires_at, phase],
                )?;
            }
        }
        let shown = status(&conn, None)?;
        let order: Vec<&str> = shown.lines().filter_map(|line| line.get(..3)).collect();
        let expected = [
            "T-3", "T-7", "T-2", "T-4", "T-5", "T-9", "T-1", "T-6", "T-8",
        ];
        assert_eq!(order, expected, "{shown}");
        Ok(())
    }

    // @spec WCTL-INT-003
    #[test]
    fn a_publication_admitted_before_expiry_can_finish_under_its_write_lock() -> Result<()> {
        let mut conn = fixture()?;
        let tx = begin(&mut conn)?;
        let task = submission(&tx, "T-A")?;
        let (mut lease, _) = grant(&tx, &task, pins("a"), "alice", 1)?;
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
            None,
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
