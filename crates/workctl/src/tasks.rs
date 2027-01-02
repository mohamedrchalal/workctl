//! `workctl add`, `status` and `context`: registering tasks and printing them for people.

use anyhow::Result;
use serde_json::Value;

use crate::db::{EventRecord, NewTaskSpec, add_task, get_task_context, open_ledger, read_ledger};
use crate::git::repo_root;
use crate::output::say;
use crate::readiness::{self, ReadinessStatus, TaskReadiness};
use crate::scope::{parse_csv, read_scopes};

#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// Unique task ID (e.g. T-001).
    id: String,
    /// Target architecture segment (e.g. contracts, canon).
    #[arg(long)]
    segment: String,
    /// Short task title.
    #[arg(long)]
    title: String,
    /// Comma-separated allowed scope globs with `*`, `?` and `**`.
    #[arg(long)]
    scope: String,
    /// Comma-separated upstream task IDs that must be `done` first.
    #[arg(long, default_value = "")]
    depends: String,
    /// Allow editing protected Hotspot files.
    #[arg(long, default_value_t = false)]
    hotspot: bool,
}

#[derive(Debug, clap::Args)]
pub struct ContextArgs {
    /// Task ID to inspect.
    id: String,
}

/// Runs `workctl add`.
pub fn run_add(args: AddArgs) -> Result<()> {
    let spec = NewTaskSpec {
        scope_paths: read_scopes(&args.id, &args.scope)?,
        id: args.id,
        segment: args.segment,
        title: args.title,
        depends_on: parse_csv(&args.depends),
        allow_hotspot: args.hotspot,
    };
    add_task(&mut open_ledger()?, &spec)?;
    say!("Added task {}", spec.id)
}

// @spec WCTL-READY-002
fn lease_label(task: &TaskReadiness) -> String {
    match (task.status, task.lease_remaining_seconds) {
        (ReadinessStatus::RecoveryRequired, _) => "RECOVERY".to_owned(),
        (ReadinessStatus::ActiveLease, Some(ttl)) => format!("ttl={ttl}s"),
        _ if task.expired => "EXPIRED".to_owned(),
        _ if task.is_blocked_ready() => "BLOCKED".to_owned(),
        _ => "-".to_owned(),
    }
}

/// Runs `workctl status`.
// @spec WCTL-VER-003
pub fn run_status() -> Result<()> {
    let conn = read_ledger()?;
    let (_, tasks) = readiness::evaluate_queue(&conn, &repo_root()?)?;
    if tasks.is_empty() {
        say!("No tasks registered.")?;
        return Ok(());
    }
    for task in tasks {
        let deps = if task.depends_on.is_empty() {
            "-".to_owned()
        } else {
            task.depends_on.join(",")
        };
        let hotspot = if task.allow_hotspot { "yes" } else { "no" };
        say!(
            "{} | {:<9} | {:<9} | agent={:<10} | fence={} | {:<10} | hotspot={:<3} | deps={} | {}",
            task.id,
            task.state,
            task.segment,
            task.agent.as_deref().unwrap_or("-"),
            task.fence_token,
            lease_label(&task),
            hotspot,
            deps,
            task.title
        )?;
    }
    Ok(())
}

/// A new question or handoff ends the previous conversation.
// @spec WCTL-HAND-006, WCTL-NEXT-002
fn reopen_reason(events: &[EventRecord]) -> Option<String> {
    let last = events.iter().rfind(|event| {
        matches!(
            event.event_type.as_str(),
            "task_reopened" | "task_finished" | "task_blocked"
        )
    })?;
    if last.event_type != "task_reopened" {
        return None;
    }
    let payload: Value = serde_json::from_str(&last.payload).ok()?;
    let reason = payload["reason"].as_str()?.trim();
    (!reason.is_empty()).then(|| reason.to_owned())
}

pub(crate) fn current_answer(conn: &rusqlite::Connection, id: &str) -> Result<Option<String>> {
    if !crate::db::table_exists(conn, "events")? {
        return Ok(None);
    }
    let (_, events) = get_task_context(conn, id)?;
    Ok(reopen_reason(&events))
}

/// Runs `workctl context`. What somebody needs to go on comes first: why the task came back, and
/// what the last holder handed over.
// @spec WCTL-VER-003
pub fn run_context(args: &ContextArgs) -> Result<()> {
    let conn = read_ledger()?;
    let (task, events) = get_task_context(&conn, &args.id)?;
    say!("Task: {} — {}", task.id, task.title)?;
    say!("  state:         {}", task.state)?;
    if let Some(reason) = reopen_reason(&events) {
        say!("  reopened:      {reason}")?;
    }
    if let Some(summary) = &task.summary {
        say!("  summary:       {summary}")?;
    }
    say!("  segment:       {}", task.segment)?;
    say!("  allow_hotspot: {}", task.allow_hotspot)?;
    say!("  scope_paths:   {}", task.scope_paths.join(", "))?;
    say!(
        "  depends_on:    {}",
        if task.depends_on.is_empty() {
            "-".to_owned()
        } else {
            task.depends_on.join(", ")
        }
    )?;
    say!("  agent:         {}", task.agent.as_deref().unwrap_or("-"))?;
    say!("  fence_token:   {}", task.fence_token)?;
    say!("  branch:        {}", task.branch.as_deref().unwrap_or("-"))?;
    say!(
        "  worktree_path: {}",
        task.worktree_path.as_deref().unwrap_or("-")
    )?;
    say!("Events ({}):", events.len())?;
    for ev in events {
        say!(
            "  #{} [{}] {} agent={} fence={} {}",
            ev.id,
            ev.created_at,
            ev.event_type,
            ev.agent.as_deref().unwrap_or("-"),
            ev.fence_token
                .map_or_else(|| "-".to_owned(), |f| f.to_string()),
            ev.payload
        )?;
    }
    Ok(())
}
