//! `workctl recover`: inspects interrupted work and hands it to a new owner in place.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use serde::Serialize;

use crate::checkout::{
    AMBIGUOUS_BRANCH, ChangeCounts, ChangedFile, Checkout, CheckoutStatus, Observations, Operation,
    RepoLayout, UNREADABLE_BRANCH,
};
use crate::db::{
    TaskRecord, describe_stale_fence, evaluate_in_ledger, last_holder, list_tasks, now_epoch_secs,
    open_ledger, read_ledger,
};
use crate::doctor::lease_file_standing;
use crate::git::{git_common_dir, repo_root, show_path};
use crate::lease::{ClaimOutcome, LeaseLock, SCHEMA_VERSION, Transfer, print_outcome, transfer};
use crate::output::{self, say};
use crate::readiness::{
    ReadinessBlocker, ReadinessStatus, ReadinessWarning, TaskReadiness, evaluate_task,
    format_blocker_line, format_claim_rejection, format_warning_line, in_read_snapshot,
    load_open_integration_leases,
};
use crate::rules::note_unlanded_file;

/// Changed files listed in JSON before the list is cut short. Counts are always complete.
const MAX_JSON_FILES: usize = 200;
const MAX_TEXT_FILES: usize = 12;

#[derive(Debug, clap::Args)]
pub struct RecoverArgs {
    /// Task ID to inspect or resume.
    id: String,
    /// Take over the inspected checkout in place. Nothing in it is reset, cleaned or committed.
    #[arg(long, default_value_t = false, requires_all = ["agent", "fence", "state", "reason"])]
    resume: bool,
    /// New owner of the task.
    #[arg(long, requires = "resume")]
    agent: Option<String>,
    /// Fence shown by the inspection.
    #[arg(long, requires = "resume")]
    fence: Option<i64>,
    /// State digest shown by the inspection.
    #[arg(long, requires = "resume")]
    state: Option<String>,
    /// Why the task is changing hands. Recorded in the task history.
    #[arg(long, requires = "resume")]
    reason: Option<String>,
    /// Emit versioned machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

/// Who held the task before, and until when.
#[derive(Debug, Clone, Serialize)]
pub struct PreviousClaim {
    pub agent: Option<String>,
    pub fence: i64,
    pub lease_expires_at: Option<i64>,
    pub expired: bool,
    pub expired_seconds: Option<i64>,
}

/// Expected and observed checkout, with paths relative to the primary checkout.
#[derive(Debug, Clone, Serialize)]
pub struct CheckoutReport {
    pub status: CheckoutStatus,
    pub expected_path: Option<String>,
    pub observed_path: Option<String>,
    pub expected_branch: String,
    pub observed_branch: Option<String>,
    pub head: Option<String>,
    pub operation: Option<Operation>,
    pub lease_file: &'static str,
    pub changes: ChangeCounts,
    pub files: Vec<ChangedFile>,
    pub files_truncated: bool,
}

/// What the operator should do next. `command` is an argument vector with `<PLACEHOLDERS>`.
#[derive(Debug, Clone, Serialize)]
pub struct SuggestedAction {
    pub code: &'static str,
    pub detail: String,
    pub command: Vec<String>,
}

/// Read-only report printed by `workctl recover <ID>`.
#[derive(Debug, Clone, Serialize)]
pub struct Inspection {
    pub schema_version: u32,
    pub kind: &'static str,
    pub now_epoch: i64,
    pub task_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reopened: Option<String>,
    pub state: String,
    pub status: ReadinessStatus,
    pub previous_claim: PreviousClaim,
    pub checkout: CheckoutReport,
    pub state_digest: Option<String>,
    pub resumable: bool,
    pub blockers: Vec<ReadinessBlocker>,
    pub warnings: Vec<ReadinessWarning>,
    pub suggested_action: SuggestedAction,
}

/// Arguments of `workctl recover <ID> --resume`.
#[derive(Debug, Clone, Copy)]
pub struct ResumeRequest<'a> {
    pub id: &'a str,
    pub agent: &'a str,
    pub fence: i64,
    pub state: &'a str,
    pub reason: &'a str,
}

/// Returns `true` if nothing but unfinished work in a verified checkout stands in the way.
fn may_resume(verdict: &TaskReadiness, checkout: &Checkout) -> bool {
    checkout.resumable()
        && verdict.blockers.iter().all(
            |blocker| matches!(blocker, ReadinessBlocker::Recovery { resumable, .. } if *resumable),
        )
}

/// Inspects one task without changing the ledger, the index, the working tree or any ref.
// @spec WCTL-REC-001, WCTL-REC-004, WCTL-READY-004, WCTL-READY-005
pub fn inspect(conn: &Connection, cwd: &Path, id: &str) -> Result<Inspection> {
    let now = now_epoch_secs()?;
    let (tasks, integrations, holder, reopened) = in_read_snapshot(conn, || {
        Ok((
            list_tasks(conn)?,
            load_open_integration_leases(conn)?,
            last_holder(conn, id)?,
            crate::tasks::current_answer(conn, id)?,
        ))
    })?;
    let task = find(&tasks, id)?;
    let layout = RepoLayout::discover(cwd, conn)?;
    let checkout = layout.inspect_unlocked(task, &tasks);
    let observations = Observations::from([(id.to_owned(), checkout.clone())]);
    let verdict = evaluate_task(task, &tasks, &integrations, &observations, now);
    let resumable = may_resume(&verdict, &checkout);
    let state_digest = if resumable {
        Some(checkout.state_digest()?)
    } else {
        None
    };
    Ok(Inspection {
        schema_version: SCHEMA_VERSION,
        kind: "recovery_inspection",
        now_epoch: now,
        task_id: task.id.clone(),
        title: task.title.clone(),
        reopened,
        state: task.state.clone(),
        status: verdict.status,
        previous_claim: PreviousClaim {
            agent: task.agent.clone().or(holder),
            fence: task.fence_token,
            lease_expires_at: task.lease_expires_at,
            expired: verdict.expired,
            expired_seconds: task
                .lease_expires_at
                .filter(|_| verdict.expired)
                .map(|end| now.saturating_sub(end)),
        },
        suggested_action: suggest(task, &verdict, &checkout, state_digest.as_deref()),
        checkout: report_checkout(&layout, task, &checkout),
        state_digest,
        resumable,
        blockers: verdict.blockers,
        warnings: verdict.warnings,
    })
}

fn find<'a>(tasks: &'a [TaskRecord], id: &str) -> Result<&'a TaskRecord> {
    tasks
        .iter()
        .find(|task| task.id == id)
        .with_context(|| format!("task `{id}` not found"))
}

fn report_checkout(layout: &RepoLayout, task: &TaskRecord, checkout: &Checkout) -> CheckoutReport {
    let mut files = checkout.files();
    let files_truncated = files.len() > MAX_JSON_FILES;
    files.truncate(MAX_JSON_FILES);
    CheckoutReport {
        status: checkout.status,
        expected_path: checkout.expected_path.as_deref().map(|p| layout.display(p)),
        observed_path: checkout.observed_path.as_deref().map(|p| layout.display(p)),
        expected_branch: checkout.expected_branch.clone(),
        observed_branch: checkout.observed_branch.clone(),
        head: checkout.head.clone(),
        operation: checkout.operation,
        lease_file: if checkout.resumable() {
            lease_file_standing(&checkout.lease_file, task)
        } else {
            "not_checked"
        },
        changes: checkout.changes,
        files,
        files_truncated,
    }
}

/// Whether somebody has to repair a branch, for the reason `wanted`. That says nothing about the
/// checkout.
fn has_branch_problem(blockers: &[ReadinessBlocker], wanted: &str) -> bool {
    blockers
        .iter()
        .any(|blocker| matches!(blocker, ReadinessBlocker::Recovery { code, .. } if code == wanted))
}

/// Advises on a branch that stands in the way. The advice for a checkout would not help there.
// @spec WCTL-LEASE-007
fn suggest_for_branch(id: &str, blockers: &[ReadinessBlocker]) -> Option<SuggestedAction> {
    let (code, detail) = if has_branch_problem(blockers, AMBIGUOUS_BRANCH) {
        (
            "separate_branches",
            "Follow the steps in the blocker, then inspect the task again.",
        )
    } else if has_branch_problem(blockers, UNREADABLE_BRANCH) {
        (
            "repair_branch",
            "Git cannot read a branch, and the blocker says why. Inspect the task again, and repair the branch if that does not help. The checkout is not the reason.",
        )
    } else {
        return None;
    };
    Some(SuggestedAction {
        code,
        detail: detail.to_owned(),
        command: ["workctl", "recover", id].map(str::to_owned).to_vec(),
    })
}

fn suggest(
    task: &TaskRecord,
    verdict: &TaskReadiness,
    checkout: &Checkout,
    state: Option<&str>,
) -> SuggestedAction {
    let argv = |parts: &[&str]| parts.iter().map(|part| (*part).to_owned()).collect();
    let id = task.id.as_str();
    // @spec WCTL-HAND-005, WCTL-HAND-006
    if task.state == "blocked" {
        return SuggestedAction {
            code: "reopen",
            detail: "Ask the user for an answer. Change nothing until the task is reopened with their answer.".to_owned(),
            command: argv(&["workctl", "reopen", id, "--reason", "<ANSWER>"]),
        };
    }
    if verdict.claimable {
        return SuggestedAction {
            code: "claim",
            detail: "Nothing unfinished to protect. Claim the task as usual.".to_owned(),
            command: argv(&["workctl", "claim", id, "--agent", "<AGENT>"]),
        };
    }
    if let Some(state) = state {
        let fence = task.fence_token.to_string();
        return SuggestedAction {
            code: "resume",
            detail: "Ask the user before taking over. With their approval, review the changes and resume in place.".to_owned(),
            command: argv(&[
                "workctl", "recover", id, "--resume", "--agent", "<AGENT>", "--fence", &fence,
                "--state", state, "--reason", "<REASON>",
            ]),
        };
    }
    if checkout.config_problem.is_some() && matches!(task.state.as_str(), "ready" | "claimed") {
        return SuggestedAction {
            code: "fix_config",
            detail:
                "Repair the configuration, then inspect the task again. Nothing here was changed."
                    .to_owned(),
            command: argv(&["workctl", "config"]),
        };
    }
    if let Some(action) = suggest_for_branch(id, &verdict.blockers) {
        return action;
    }
    if let ([ReadinessBlocker::Recovery { .. }], Some(found)) =
        (verdict.blockers.as_slice(), &checkout.unrecorded)
    {
        // The task's own checkout would go to the same place, and a renamed branch stays in it.
        let place = checkout
            .observed_path
            .as_ref()
            .map_or_else(String::new, |path| {
                format!(
                    " and move or remove its checkout at `{}`, which is in the way as well",
                    show_path(path)
                )
            });
        return SuggestedAction {
            code: "adopt_branch",
            detail: format!(
                "Look at the commits on `{0}` first. If they belong to this task, claim it with them. If not, rename `{0}`{place}.",
                found.branch
            ),
            command: argv(&[
                "workctl",
                "claim",
                id,
                "--agent",
                "<AGENT>",
                "--adopt-branch",
            ]),
        };
    }
    if checkout.status == CheckoutStatus::Dirty && checkout.unrecorded.is_some() {
        return SuggestedAction {
            code: "fix_checkout",
            detail:
                "Commit or remove the changes by hand, then inspect it again. Its branch also has commits that nobody has accepted, so workctl will not hand it over."
                    .to_owned(),
            command: Vec::new(),
        };
    }
    if checkout.status == CheckoutStatus::Unsafe
        && verdict.status == ReadinessStatus::RecoveryRequired
    {
        return SuggestedAction {
            code: "fix_checkout",
            detail:
                "Fix the checkout by hand, then inspect it again. workctl will not write to it."
                    .to_owned(),
            command: Vec::new(),
        };
    }
    if matches!(task.state.as_str(), "ready" | "claimed") {
        return SuggestedAction {
            code: "wait",
            detail: "Wait until the blockers clear, then inspect the task again.".to_owned(),
            command: argv(&["workctl", "recover", id]),
        };
    }
    SuggestedAction {
        code: "none",
        detail: format!("The task is `{}`. There is nothing to recover.", task.state),
        command: Vec::new(),
    }
}

/// Hands an inspected checkout to a new owner without touching the work inside it.
// @spec WCTL-REC-003, WCTL-REC-005, WCTL-REC-006
pub fn resume(conn: &mut Connection, request: ResumeRequest<'_>) -> Result<ClaimOutcome> {
    let id = request.id;
    ensure!(!request.agent.trim().is_empty(), "--agent cannot be empty");
    ensure!(
        !request.reason.trim().is_empty(),
        "--reason cannot be empty"
    );
    let _lock = LeaseLock::acquire(&git_common_dir()?)?;
    let layout = RepoLayout::discover(&repo_root()?, conn)?;
    let tasks = list_tasks(conn)?;
    let task = find(&tasks, id)?;
    if task.fence_token != request.fence {
        bail!("{}", describe_stale_fence(task, request.fence));
    }
    let checkout = layout.inspect(task, &tasks);
    let verdict = evaluate_in_ledger(conn, id, Some(&checkout), now_epoch_secs()?)?;
    if let Some(ReadinessBlocker::State { detail, .. }) = verdict.blockers.first() {
        bail!("cannot recover `{id}`: {detail}");
    }
    if !may_resume(&verdict, &checkout) {
        let blocker = verdict
            .blockers
            .iter()
            .find(|b| !matches!(b, ReadinessBlocker::Recovery { resumable, .. } if *resumable));
        match blocker {
            Some(blocker) => bail!("cannot recover `{id}`: {}", format_blocker_line(blocker)),
            None if verdict.claimable => {
                bail!("`{id}` has no checkout to resume; claim it as usual")
            }
            None => bail!("{}", format_claim_rejection(&verdict)),
        }
    }
    let state = checkout.state_digest()?;
    ensure!(
        state == request.state.trim(),
        "the checkout for `{id}` changed since it was inspected; inspect it again with `workctl recover {id}`"
    );
    let previous_agent = task.agent.clone().or(last_holder(conn, id)?);
    transfer(
        conn,
        Transfer {
            layout: &layout,
            task,
            agent: request.agent,
            root: checkout.verified_root()?,
            branch: &checkout.expected_branch,
            observed: &checkout,
            adopted: &[],
            warnings: verdict.warnings,
            event: "task_recovered",
            detail: serde_json::json!({
                "previous_agent": previous_agent,
                "previous_fence": task.fence_token,
                "previous_lease_expires_at": task.lease_expires_at,
                "new_fence": task.fence_token + 1,
                "reason": request.reason.trim(),
                "head": checkout.head,
                "state_digest": state,
                "operation": checkout.operation,
                "changes": checkout.changes,
            }),
        },
    )
}

/// Renders a duration such as `4m` or `2h 5m`.
pub(crate) fn duration(seconds: i64) -> String {
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m"),
        (_, 0) => format!("{hours}h"),
        _ => format!("{hours}h {minutes}m"),
    }
}

/// Quotes one argument so that it can be pasted into sh or PowerShell.
pub(crate) fn quote(argument: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if !argument.is_empty() && argument.chars().all(plain) {
        argument.to_owned()
    } else {
        format!("\"{argument}\"")
    }
}

/// Formats an inspection for people.
// @spec WCTL-REC-001
pub fn format_text(report: &Inspection) -> Result<String> {
    let mut out = String::new();
    let checkout = &report.checkout;
    let claim = &report.previous_claim;
    writeln!(
        out,
        "{} | {} | {}",
        report.task_id,
        report.status.as_label(),
        report.title
    )?;
    if let Some(answer) = &report.reopened {
        writeln!(out, "  reopened:   {}", output::visible(answer))?;
    }
    let ended = match (claim.expired, claim.expired_seconds, claim.lease_expires_at) {
        (true, Some(seconds), _) => format!("lease expired {} ago", duration(seconds)),
        (true, None, _) => "lease expired".to_owned(),
        (false, _, Some(end)) if report.state == "claimed" => {
            format!("lease active for {}", duration(end - report.now_epoch))
        }
        _ => format!("task is {}", report.state),
    };
    writeln!(
        out,
        "  held by:    {} (fence {}), {ended}",
        claim.agent.as_deref().unwrap_or("-"),
        claim.fence
    )?;
    let place = checkout
        .observed_path
        .as_deref()
        .or(checkout.expected_path.as_deref())
        .unwrap_or("-");
    let head = checkout
        .head
        .as_deref()
        .map_or_else(|| "-".to_owned(), |oid| oid.chars().take(12).collect());
    let branch_only = [AMBIGUOUS_BRANCH, UNREADABLE_BRANCH]
        .iter()
        .any(|code| has_branch_problem(&report.blockers, code));
    let none = checkout.observed_path.is_none() && branch_only;
    if checkout.status == CheckoutStatus::Absent || none {
        writeln!(out, "  checkout:   none")?;
    } else {
        writeln!(
            out,
            "  checkout:   {place} on {} at {head}",
            checkout.observed_branch.as_deref().unwrap_or("-")
        )?;
    }
    if checkout.status == CheckoutStatus::Dirty {
        write!(out, "  unfinished: {}", checkout.changes.describe())?;
        if let Some(operation) = checkout.operation {
            write!(out, ", {operation} in progress")?;
        }
        writeln!(out)?;
        write_files(&mut out, &checkout.files, checkout.files_truncated)?;
    }
    if !matches!(checkout.lease_file, "current" | "not_checked") {
        writeln!(out, "  lease file: {}", checkout.lease_file)?;
    }
    if let Some(state) = &report.state_digest {
        writeln!(out, "  state:      {state}")?;
    }
    // Resumable work is already described above.
    let others = report
        .blockers
        .iter()
        .filter(|b| !matches!(b, ReadinessBlocker::Recovery { resumable, .. } if *resumable));
    for blocker in others {
        writeln!(out, "  blocker     {}", format_blocker_line(blocker))?;
    }
    // @spec WCTL-READY-004
    for warning in &report.warnings {
        writeln!(
            out,
            "  warning     {}",
            output::visible(&format_warning_line(warning))
        )?;
    }
    writeln!(out, "\n{}", report.suggested_action.detail)?;
    let command = &report.suggested_action.command;
    if !command.is_empty() {
        let line: Vec<String> = command.iter().map(|part| quote(part)).collect();
        writeln!(out, "  {}", line.join(" "))?;
    }
    Ok(out)
}

fn write_files(out: &mut String, files: &[ChangedFile], truncated: bool) -> Result<()> {
    for file in files.iter().take(MAX_TEXT_FILES) {
        let kinds: Vec<&str> = file.changes.iter().map(|kind| kind.as_str()).collect();
        // Escaping keeps control characters in a file name from reaching the terminal.
        writeln!(
            out,
            "              {} ({})",
            file.path.escape_debug(),
            kinds.join(", ")
        )?;
    }
    if files.len() > MAX_TEXT_FILES || truncated {
        writeln!(out, "              and more; use --json for the list")?;
    }
    Ok(())
}

/// Runs `workctl recover`.
// @spec WCTL-REC-001, WCTL-REC-003
pub fn run(args: &RecoverArgs) -> Result<()> {
    if let (true, Some(agent), Some(fence), Some(state), Some(reason)) = (
        args.resume,
        &args.agent,
        args.fence,
        &args.state,
        &args.reason,
    ) {
        let request = ResumeRequest {
            id: &args.id,
            agent,
            fence,
            state,
            reason,
        };
        let mut conn = open_ledger()?;
        note_unlanded_file(&conn)?;
        let outcome = resume(&mut conn, request)?;
        return print_outcome("recovery", "Recovered", &outcome, args.json);
    }
    let report = inspect(&read_ledger()?, &repo_root()?, &args.id)?;
    if args.json {
        say!("{}", serde_json::to_string_pretty(&report)?)?;
    } else {
        output::report(&format_text(&report)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-REC-001
    #[test]
    fn durations_and_arguments_read_naturally() {
        for (seconds, expected) in [(9, "9s"), (240, "4m"), (7_200, "2h"), (7_505, "2h 5m")] {
            assert_eq!(duration(seconds), expected);
        }
        assert_eq!(quote("DEMO-1"), "DEMO-1");
        assert_eq!(quote("<REASON>"), "\"<REASON>\"");
    }
}
