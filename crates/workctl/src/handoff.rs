//! `finish` and `reopen`, and the commit that a submission is pinned to.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::db::{TaskRecord, append_event, fetch_task, held_task, now_epoch_secs, open_ledger};
use crate::integration_identity::ReviewArg;
use crate::lease::{ClaimIdentity, IdentityArg};
use crate::output::say;

#[derive(Debug, clap::Args)]
pub struct FinishArgs {
    /// Task ID to finish.
    id: String,
    /// Agent identifier holding the lease.
    #[arg(long)]
    agent: String,
    /// Concise handoff summary.
    #[arg(long)]
    summary: String,
    #[command(flatten)]
    identity: IdentityArg,
    /// Submit although the checkout has uncommitted changes. The event records what was left out.
    #[expect(dead_code, reason = "HARD-LEDGER implements WCTL-HAND-001 with it")]
    #[arg(long, default_value_t = false, hide = true)]
    allow_dirty: bool,
    /// Submit although the target branch already contains the commit, for work that needs none.
    #[expect(dead_code, reason = "HARD-LEDGER implements WCTL-HAND-002 with it")]
    #[arg(long, default_value_t = false, hide = true)]
    allow_empty: bool,
}

#[derive(Debug, clap::Args)]
pub struct ReopenArgs {
    /// Task ID to reopen.
    id: String,
    /// Optional reason recorded in the `task_reopened` audit event.
    #[arg(long, default_value = "")]
    reason: String,
    /// Reopen although someone else is reviewing the task. Needs a reason.
    #[expect(dead_code, reason = "HARD-LEDGER implements WCTL-HAND-004 with it")]
    #[arg(long, default_value_t = false, hide = true)]
    force: bool,
    #[expect(dead_code, reason = "HARD-LEDGER implements WCTL-HAND-004 with it")]
    #[command(flatten)]
    review: ReviewArg,
}

/// Runs `workctl finish`.
pub fn run_finish(args: &FinishArgs) -> Result<()> {
    let identity = args.identity.read()?;
    finish_task(
        &mut open_ledger()?,
        &args.id,
        &args.agent,
        &identity,
        &args.summary,
    )?;
    say!("Marked {} as in_review", args.id)
}

/// Runs `workctl reopen`.
pub fn run_reopen(args: &ReopenArgs) -> Result<()> {
    let (id, reason) = (&args.id, &args.reason);
    reopen_task(&mut open_ledger()?, id, reason)?;
    if reason.trim().is_empty() {
        say!("Reopened {id} to ready")
    } else {
        say!("Reopened {id} to ready (reason={reason})")
    }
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
fn finish_task(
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
fn reopen_task(conn: &mut Connection, id: &str, reason: &str) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout::Checkout;
    use crate::config::ClaimRules;
    use crate::db::{Grant, NewTaskSpec, add_task, commit_grant, get_task_context, init_schema};
    use crate::lease::WorktreeLease;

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
