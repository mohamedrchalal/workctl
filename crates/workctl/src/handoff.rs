//! `finish` and `reopen`, and the commit that a submission is pinned to.

use std::fmt::Write;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::checkout::{ChangedFile, CheckoutStatus, Operation, RepoLayout};
use crate::db::{
    TaskRecord, append_event, begin, blockers_since_expiry, fetch_task, held_task, list_tasks,
    now_epoch_secs, open_ledger,
};
use crate::git::repo_root;
use crate::integration_git::is_ancestor;
use crate::integration_identity::ReviewArg;
use crate::lease::{ClaimIdentity, IdentityArg};
use crate::output::{say, visible};
use crate::readiness::{OpenIntegrationLease, find_live_review, format_blocker_line};
use crate::rules;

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
    #[arg(long, default_value_t = false)]
    allow_dirty: bool,
    /// Submit although the target branch already contains the commit, for work that needs none.
    #[arg(long, default_value_t = false)]
    allow_empty: bool,
}

#[derive(Debug, clap::Args)]
pub struct BlockArgs {
    /// Task to set aside.
    id: String,
    /// Holder of the claim, or the agent setting aside a ready task.
    #[arg(long)]
    agent: String,
    /// What prevents progress. Start with Question: to ask for input on the dashboard.
    #[arg(long)]
    reason: String,
    #[command(flatten)]
    identity: IdentityArg,
}

#[derive(Debug, clap::Args)]
pub struct ReopenArgs {
    /// Task ID to reopen.
    id: String,
    /// Answer or change requested. Required for a blocked task.
    #[arg(long, default_value = "")]
    reason: String,
    /// Reopen although someone else is reviewing the task. Needs a reason.
    #[arg(long, default_value_t = false)]
    force: bool,
    #[command(flatten)]
    review: ReviewArg,
}

/// The checkout and its lease file remain evidence for the next claim or recovery.
/// Only the ledger grants authority. Decide who holds it under the same lock as a claim.
// @spec WCTL-HAND-005, WCTL-LEASE-004
pub fn run_block(args: &BlockArgs) -> Result<()> {
    let id = &args.id;
    ensure!(
        !args.reason.trim().is_empty(),
        "block needs a non-empty --reason"
    );
    ensure!(!args.agent.trim().is_empty(), "block needs an --agent");
    let mut conn = open_ledger()?;
    let tx = begin(&mut conn)?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("task `{id}` not found"))?;
    match task.state.as_str() {
        "claimed" => {
            held_task(&tx, "block", id, &args.agent, &args.identity.read()?)?;
        }
        "ready" => {}
        "done" => bail!("task `{id}` is done. Use `workctl add` for new work"),
        "in_review" => bail!("task `{id}` is in_review. Use `workctl reopen {id}` to send it back"),
        state => bail!(
            "cannot block `{id}` in state `{state}`. {}",
            crate::db::next_step(&task)
        ),
    }
    let now = now_epoch_secs()?;
    tx.execute(
        "UPDATE tasks SET state='blocked', summary=?1, claim_token=NULL,
         lease_expires_at=NULL, updated_at=?2 WHERE id=?3",
        params![visible(&args.reason), now, id],
    )?;
    let payload = json!({"previous_state":task.state, "reason":args.reason});
    append_event(
        &tx,
        id,
        "task_blocked",
        Some(&args.agent),
        Some(task.fence_token),
        &payload.to_string(),
        now,
    )?;
    tx.commit()?;
    say!("Blocked {id}. Its scope is free. Stop editing until it is claimed again.")?;
    if let Some(folder) = task.worktree_path {
        say!("Work left in {}", visible(&folder))?;
    }
    say!(
        "With the answer, run `workctl reopen {id} --reason \"<ANSWER>\"`, then `workctl recover {id}`."
    )
}

/// Runs `workctl finish`.
pub fn run_finish(args: &FinishArgs) -> Result<()> {
    let identity = args.identity.read()?;
    let found = finish_task(&mut open_ledger()?, args, &identity)?;
    say!("Marked {} as in_review", args.id)?;
    match found {
        Inspection::Complete => Ok(()),
        Inspection::Unfinished(left) => {
            say!("Not part of the submission:{}", left.describe()?)
        }
        Inspection::Missing(place) => say!(
            "Note: `{place}` is gone, but Git still has it registered as a worktree. If somebody moved it, changes that are not committed there are not part of the submission"
        ),
        Inspection::Elsewhere(place) => say!(
            "Note: `{place}` looks like the checkout of `{}`, but it is not where it belongs and has a detached HEAD, so it was not inspected. Changes that are not committed to the task's branch are not part of the submission",
            args.id
        ),
    }
}

/// Runs `workctl reopen`.
pub fn run_reopen(args: &ReopenArgs) -> Result<()> {
    let (id, reason) = (&args.id, &args.reason);
    reopen_task(&mut open_ledger()?, args)?;
    if reason.trim().is_empty() {
        say!("Reopened {id} to ready")
    } else {
        say!("Reopened {id} to ready (reason={})", visible(reason))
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

/// Compares the branch with what was submitted. An older version did not record that. Claiming a
/// review does so first, also if the claim is then refused because there is no candidate yet.
// @spec WCTL-INT-001
fn check_submission_tip(conn: &Connection, task: &TaskRecord, observed: &str) -> Result<()> {
    let pinned = submission_pin(conn, task)?.with_context(|| {
        format!(
            "the commit that was submitted for `{id}` is not recorded, because an older version finished the task\nRun `workctl integrate claim {id} --agent <NAME>` once. That records it, even if the claim is refused because the target branch has moved on. Then commit again.",
            id = task.id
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
    let tx = begin(conn)?;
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

/// What `finish` found where the task's checkout should be.
#[derive(Debug)]
enum Inspection {
    /// Nothing that a commit could still add.
    Complete,
    /// The folder at this place is gone, but Git still has it registered.
    Missing(String),
    /// Somebody moved the checkout to this place, and its HEAD is detached.
    Elsewhere(String),
    Unfinished(Unfinished),
}

/// Work in the task's checkout that the submitted commit does not contain.
#[derive(Debug)]
struct Unfinished {
    place: String,
    files: Vec<ChangedFile>,
    operation: Option<Operation>,
}

impl Unfinished {
    /// Lists everything, one entry per line. Escaping keeps control characters in a file name from
    /// reaching the terminal.
    fn describe(&self) -> Result<String> {
        let mut out = String::new();
        for file in &self.files {
            let kinds: Vec<&str> = file.changes.iter().map(|kind| kind.as_str()).collect();
            write!(
                out,
                "\n  - {} ({})",
                file.path.escape_debug(),
                kinds.join(", ")
            )?;
        }
        if let Some(operation) = self.operation {
            write!(out, "\n  - a {operation} in progress")?;
        }
        Ok(out)
    }
}

/// Inspects the task's checkout, and fails if nobody can say what it holds.
// @spec WCTL-HAND-001
fn inspect_checkout(conn: &Connection, task: &TaskRecord) -> Result<Inspection> {
    let here = repo_root()?;
    let layout = RepoLayout::discover(&here, conn)?;
    let checkout = layout.inspect(task, &list_tasks(conn)?);
    let place = checkout
        .expected_path
        .as_deref()
        .map_or_else(String::new, |path| layout.display(path));
    let missing = checkout.is_missing();
    if missing || checkout.status == CheckoutStatus::Absent {
        ensure!(
            !checkout.is_moved_to(&here, &task.id)?,
            "cannot finish `{0}` from this folder. It is the checkout of `{0}`, which belongs at `{place}`. Move it back and run `git worktree repair` in it. No option skips this",
            task.id
        );
        if missing {
            return Ok(Inspection::Missing(place));
        }
        let moved = layout.detached_elsewhere(task, &checkout.expected_branch);
        return Ok(moved.map_or(Inspection::Complete, |root| {
            Inspection::Elsewhere(layout.display(root))
        }));
    }
    ensure!(
        checkout.resumable() || checkout.is_detached_for_now()?,
        "cannot finish `{}`, because its checkout cannot be checked for uncommitted work: {}. No option skips this",
        task.id,
        checkout
            .problem
            .as_ref()
            .map_or("unknown state", |problem| problem.detail.as_str())
    );
    let left = Unfinished {
        place,
        files: checkout.files(),
        operation: checkout.operation,
    };
    Ok(if left.files.is_empty() && left.operation.is_none() {
        Inspection::Complete
    } else {
        Inspection::Unfinished(left)
    })
}

/// Loads the task for its holder, who may finish it after the lease expired only if nothing is in
/// the way now.
// @spec WCTL-HAND-003, WCTL-LEASE-004, WCTL-LEASE-005
fn finishable(
    conn: &Connection,
    args: &FinishArgs,
    identity: &ClaimIdentity,
    now: i64,
) -> Result<TaskRecord> {
    let id = &args.id;
    let task = held_task(conn, "finish", id, &args.agent, identity)?;
    let blockers = blockers_since_expiry(conn, &task, now)?;
    if !blockers.is_empty() {
        let lines: Vec<String> = blockers.iter().map(format_blocker_line).collect();
        bail!(
            "the lease on `{id}` expired and it can no longer be finished:\n  - {}\nThe task stays claimed. Try again when nothing blocks it, or run `workctl recover {id}` to see its state",
            lines.join("\n  - ")
        );
    }
    Ok(task)
}

/// Returns the target branch if it contains the commit already. Without a target branch there is
/// nothing to compare with.
// @spec WCTL-HAND-002
fn landed_in(conn: &Connection, oid: &str) -> Result<Option<String>> {
    let target = rules::target(Some(conn))?;
    let Some(tip) = rules::target_tip(&repo_root()?, &target)? else {
        return Ok(None);
    };
    Ok(is_ancestor(oid, &tip)?.then_some(target.branch))
}

/// Transitions a claimed task to `in_review`, pinning the submitted branch and commit. Returns
/// what the caller should know about its checkout.
///
/// The checkout is inspected before the transaction, because Git can take long and every other
/// agent would wait. A file that is written after the inspection is therefore not noticed, as if it
/// had been written after `finish`. A commit in between is noticed, and everything else is decided
/// inside the transaction: who holds the task, what blocks it, and what the target branch contains.
// @spec WCTL-INT-001, WCTL-INT-004, WCTL-LEASE-004
// @spec WCTL-HAND-001, WCTL-HAND-002, WCTL-HAND-003
fn finish_task(
    conn: &mut Connection,
    args: &FinishArgs,
    identity: &ClaimIdentity,
) -> Result<Inspection> {
    let id = &args.id;
    // Somebody else's checkout is not inspected for a caller who does not hold the task.
    let task = finishable(conn, args, identity, now_epoch_secs()?)?;
    let inspected_oid = task_branch_oid(&task)?;
    let found = inspect_checkout(conn, &task)?;
    if let Inspection::Unfinished(left) = &found
        && !args.allow_dirty
    {
        bail!(
            "`{id}` has work in `{}` that is not committed:{}\nCommit it and finish again, or pass --allow-dirty to submit without it",
            left.place,
            left.describe()?
        );
    }

    let tx = begin(conn)?;
    let now = now_epoch_secs()?;
    let task = finishable(&tx, args, identity, now)?;
    let submitted_oid = task_branch_oid(&task)?;
    ensure!(
        submitted_oid == inspected_oid,
        "the branch of `{id}` moved while its checkout was being inspected; nothing was submitted, run the same command again"
    );
    let landed = landed_in(&tx, &submitted_oid)?;
    if let Some(target) = landed.as_deref().filter(|_| !args.allow_empty) {
        bail!(
            "there is nothing to review in `{id}`: its commit {submitted_oid} is already in `{target}`. Commit your work to the task's branch, or pass --allow-empty if the task needs no commit"
        );
    }
    let mut payload = json!({
        "summary": args.summary,
        "source_branch": task.branch,
        "submitted_oid": submitted_oid,
    });
    if let Inspection::Unfinished(left) = &found {
        payload["uncommitted"] = json!(left.files);
        if let Some(operation) = left.operation {
            payload["operation"] = json!(operation);
        }
    }
    if landed.is_some() {
        payload["empty"] = json!(true);
    }
    tx.execute(
        "UPDATE tasks SET state = 'in_review', summary = ?1, claim_token = NULL, updated_at = ?2
         WHERE id = ?3",
        params![args.summary, now, id],
    )?;
    append_event(
        &tx,
        id,
        "task_finished",
        Some(&args.agent),
        Some(task.fence_token),
        &payload.to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(found)
}

/// Lets the reviewer reopen the task, or somebody who forces it and says why. Returns whether it
/// was forced.
// @spec WCTL-HAND-004
fn take_from_reviewer(
    conn: &Connection,
    args: &ReopenArgs,
    review: &OpenIntegrationLease,
    now: i64,
) -> Result<bool> {
    let id = &args.id;
    let why = match args.review.check(conn, id) {
        Ok(true) => None,
        Ok(false) => Some("the review was claimed by an older version and has no identity".into()),
        Err(error) => Some(format!("{error:#}")),
    };
    if let Some(why) = &why {
        let refusal = format!(
            "`{id}` is being reviewed by `{}` for another {}s",
            review.agent,
            review.expires_at - now
        );
        ensure!(
            args.force,
            "{refusal}: {why}. To take the task away from its reviewer, pass --force and a --reason"
        );
        ensure!(
            !args.reason.trim().is_empty(),
            "{refusal}. --force needs a --reason that tells the reviewer why"
        );
    }
    Ok(why.is_some())
}

/// Transitions an `in_review` or `blocked` task back to `ready` for a sanctioned re-claim.
// @spec WCTL-LEASE-003, WCTL-HAND-004, WCTL-HAND-006
fn reopen_task(conn: &mut Connection, args: &ReopenArgs) -> Result<()> {
    let id = &args.id;
    let tx = begin(conn)?;
    // A review can expire while this waits for the write lock.
    let now = now_epoch_secs()?;
    let task = fetch_task(&tx, id)?.with_context(|| format!("task `{id}` not found"))?;
    if task.state != "in_review" && task.state != "blocked" {
        bail!(
            "cannot reopen `{id}`: expected state=`in_review` or `blocked`, found state=`{}`",
            task.state
        );
    }
    ensure!(
        task.state != "blocked" || !args.reason.trim().is_empty(),
        "reopening a blocked task needs an answer. Run `workctl reopen {id} --reason \"<ANSWER>\"`"
    );
    let mut payload = json!({
        "previous_state": task.state,
        "reason": if task.state == "blocked" { visible(&args.reason) } else { args.reason.clone() },
    });
    if let Some(review) = find_live_review(&tx, &task, now)? {
        payload["forced"] = json!(take_from_reviewer(&tx, args, &review, now)?);
        payload["review_fence"] = json!(review.fence);
        payload["reviewer"] = json!(review.agent);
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
        &payload.to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::checkout::Checkout;
    use crate::config::ClaimRules;
    use crate::db::{Grant, NewTaskSpec, add_task, commit_grant, get_task_context, init_schema};
    use crate::lease::WorktreeLease;

    #[derive(Debug, clap::Parser)]
    struct Reopen {
        #[command(flatten)]
        args: ReopenArgs,
    }

    fn reopen_task(conn: &mut Connection, id: &str, reason: &str) -> Result<()> {
        let line = ["reopen", id, "--reason", reason];
        super::reopen_task(conn, &Reopen::try_parse_from(line)?.args)
    }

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
        let task = fetch_task(&conn, "T-review")?.context("missing test task")?;
        let unpinned = check_submission_tip(&conn, &task, "first")
            .err()
            .context("a submission without a pin was accepted")?
            .to_string();
        let way_out = "`workctl integrate claim T-review --agent <NAME>`";
        assert!(unpinned.contains(way_out), "{unpinned}");
        observe_legacy_submission(&mut conn, "T-review", |_| Ok("first".into()))?;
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
