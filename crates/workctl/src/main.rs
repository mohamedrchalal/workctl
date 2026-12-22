//! `workctl` — SQLite WAL multi-agent task queue, worktree lease manager, and guardrail verifier.

mod build_lock;
mod build_target;
mod command;
mod dashboard;
mod db;
mod doctor;
mod gc;
mod git;
mod integration;
mod integration_git;
mod readiness;
mod scope;
mod spec_check;
mod summary;
mod timeline;

use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use crate::build_lock::exec_with_build_lock;
use crate::db::{
    NewTaskSpec, add_task, claim_task, finish_task, get_task_context, heartbeat_task, init_schema,
    list_tasks, now_epoch_secs, open_db, open_db_readonly, reopen_task, verify_write,
};
use crate::git::{git_common_dir, repo_root};
use crate::scope::{parse_csv, parse_scope_csv};
use crate::spec_check::run_spec_check;

#[derive(Debug, Parser)]
#[command(
    name = "workctl",
    about = "Multi-agent SQLite WAL workstream lock & LID guardrail CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize `<git-common-dir>/workctl.db` in WAL mode.
    Init,
    /// Register a new task in the shared queue.
    Add {
        /// Unique task ID (e.g. T-001).
        id: String,
        /// Target architecture segment (e.g. contracts, canon).
        #[arg(long)]
        segment: String,
        /// Short task title.
        #[arg(long)]
        title: String,
        /// Comma-separated allowed scope globs.
        #[arg(long)]
        scope: String,
        /// Comma-separated upstream task IDs that must be `done` first.
        #[arg(long, default_value = "")]
        depends: String,
        /// Allow editing protected Hotspot files.
        #[arg(long, default_value_t = false)]
        hotspot: bool,
    },
    /// List claimable tasks, or inspect full-queue / single-task readiness blockers (read-only).
    Ready {
        /// Include all tasks (claimable and blocked/non-claimable) with blocker explanations.
        #[arg(long, default_value_t = false, conflicts_with = "task")]
        all: bool,
        /// Explain readiness and blockers for a single task ID.
        #[arg(long)]
        task: Option<String>,
        /// Emit deterministic machine-readable JSON output.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Explain read-only claimability and blockers for a specific task ID.
    Explain {
        /// Task ID to explain.
        id: String,
        /// Emit deterministic machine-readable JSON output.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Display all tasks and active lease metadata.
    Status,
    /// Print a read-only compact dashboard of counts, leases, open reviews, and the ready queue.
    Summary,
    /// Serve a read-only supervisor dashboard on loopback.
    Dashboard {
        /// Local address for the embedded dashboard.
        #[arg(long, default_value = "127.0.0.1:4317")]
        bind: std::net::SocketAddr,
    },
    /// Inspect full metadata and event history for a task.
    Context {
        /// Task ID to inspect.
        id: String,
    },
    /// Atomically claim a task, create sibling worktree `../wt-<id>`, and write `.worktree-lease.json`.
    Claim {
        /// Task ID to claim.
        id: String,
        /// Agent identifier claiming the lease.
        #[arg(long)]
        agent: String,
    },
    /// Extend an active lease TTL by 30 minutes.
    Heartbeat {
        /// Task ID to renew.
        id: String,
        /// Agent identifier holding the lease.
        #[arg(long)]
        agent: String,
    },
    /// Verify branch protection, active fenced lease, Hotspot rules, and staged file scopes.
    VerifyWrite {
        /// Check staged files from the Git index.
        #[arg(long, default_value_t = true)]
        staged: bool,
    },
    /// Transition a claimed task to `in_review` with a handoff summary.
    Finish {
        /// Task ID to finish.
        id: String,
        /// Agent identifier holding the lease.
        #[arg(long)]
        agent: String,
        /// Concise handoff summary.
        #[arg(long)]
        summary: String,
    },
    /// Transition an `in_review` or `blocked` task back to `ready` for re-claim.
    Reopen {
        /// Task ID to reopen.
        id: String,
        /// Optional reason recorded in the `task_reopened` audit event.
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Mark a task as `done` after review/merge.
    MarkDone {
        /// Task ID to mark done.
        id: String,
    },
    /// Coordinate reviews and publish verified candidates to the local main branch.
    Integrate {
        #[command(subcommand)]
        action: IntegrationCommand,
    },
    /// Verify every `// @spec <ID>` in `crates/**/*.rs` resolves to `docs/intent/**/*-specs.md`.
    SpecCheck,
    /// Execute a heavy build/test command while holding `<git-common-dir>/workctl-build.lock`.
    ExecBuild {
        /// Command and arguments to execute after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Safely inspect or prune merged `done` task worktrees (read-only dry-run by default).
    GcWorktrees {
        /// Remove eligible worktrees, delete merged local branches, and append `worktree_gc` events.
        #[arg(long, default_value_t = false)]
        apply: bool,
    },
    /// Run read-only diagnostics for dependency DAG integrity, worktree hygiene, and lease health.
    Doctor {
        /// Emit deterministic machine-readable JSON output.
        #[arg(long, default_value_t = false)]
        json: bool,
        /// Exit non-zero when one or more error-severity findings are detected.
        #[arg(long, default_value_t = false)]
        strict: bool,
    },
    /// Query read-only event timeline history and per-agent throughput statistics.
    Timeline(TimelineArgs),
}

#[derive(Debug, clap::Args)]
struct TimelineArgs {
    /// Filter events to a specific task ID.
    #[arg(long)]
    task: Option<String>,
    /// Filter events to a specific agent name.
    #[arg(long)]
    agent: Option<String>,
    /// Filter events to a specific event type (e.g. `task_claimed`, `task_finished`).
    #[arg(long)]
    event: Option<String>,
    /// Maximum number of most recent matching events to return (must be >= 1).
    #[arg(long)]
    limit: Option<usize>,
    /// Include per-agent throughput and handoff statistics in text output.
    #[arg(long, default_value_t = false)]
    stats: bool,
    /// Emit deterministic machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[derive(Debug, clap::Args)]
struct IntegrationOwner {
    /// In-review task ID.
    id: String,
    /// Integrator holding the review lease.
    #[arg(long)]
    agent: String,
    /// Integration fence printed by integrate claim.
    #[arg(long)]
    fence: i64,
}

#[derive(Debug, Subcommand)]
enum IntegrationCommand {
    /// Pin a review submission, a candidate containing it, and current main.
    Claim {
        id: String,
        #[arg(long)]
        agent: String,
        /// Local candidate commit or ref. Defaults to the submitted task branch.
        #[arg(long)]
        candidate: Option<String>,
    },
    /// List pinned revisions, lease holders, fences and verification state.
    Status,
    /// Extend an active integration lease.
    Heartbeat(IntegrationOwner),
    /// Release this review so another integrator can claim it.
    Release(IntegrationOwner),
    /// Run just check and just test from the clean pinned candidate checkout.
    Verify(IntegrationOwner),
    /// Fast-forward local main and complete the task, or reconcile a completed publication.
    Publish(IntegrationOwner),
}

// @spec WCTL-INT-001, WCTL-INT-002, WCTL-INT-003
fn run_integration(action: IntegrationCommand) -> Result<()> {
    let mut conn = open_initialized_db()?;
    match action {
        IntegrationCommand::Claim {
            id,
            agent,
            candidate,
        } => {
            let fence = integration::claim(&mut conn, &id, &agent, candidate.as_deref())?;
            println!("Claimed review {id} (agent={agent}, fence={fence})");
        }
        IntegrationCommand::Status => println!("{}", integration::status(&conn)?),
        IntegrationCommand::Heartbeat(o) => {
            integration::heartbeat(&mut conn, &o.id, &o.agent, o.fence)?;
        }
        IntegrationCommand::Release(o) => {
            integration::release(&mut conn, &o.id, &o.agent, o.fence)?;
        }
        IntegrationCommand::Verify(o) => {
            let target_dir = integration::verify(&mut conn, &o.id, &o.agent, o.fence)?;
            println!(
                "Verified candidate for {} (cargo_target_dir={})",
                o.id,
                target_dir.display()
            );
        }
        IntegrationCommand::Publish(o) => {
            integration::publish(&mut conn, &o.id, &o.agent, o.fence)?;
            println!("Published candidate for {}", o.id);
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("workctl error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Init => {
            let common_dir = git_common_dir()?;
            let conn = open_db(&common_dir)?;
            init_schema(&conn)?;
            integration::init_schema(&conn)?;
            println!(
                "Initialized workctl DB at {}",
                common_dir.join("workctl.db").display()
            );
        }
        Command::Add {
            id,
            segment,
            title,
            scope,
            depends,
            hotspot,
        } => {
            let mut conn = open_initialized_db()?;
            let spec = NewTaskSpec {
                id: id.clone(),
                segment,
                title,
                scope_paths: parse_scope_csv(&scope),
                depends_on: parse_csv(&depends),
                allow_hotspot: hotspot,
            };
            add_task(&mut conn, &spec)?;
            println!("Added task {id}");
        }
        Command::Ready { all, task, json } => print_ready(all, task.as_deref(), json)?,
        Command::Explain { id, json } => print_explain(&id, json)?,
        Command::Status => print_status()?,
        Command::Summary => print_summary()?,
        Command::Dashboard { bind } => dashboard::serve(bind)?,
        Command::Context { id } => print_context(&id)?,
        Command::Claim { id, agent } => run_claim(&id, &agent)?,
        Command::Heartbeat { id, agent } => {
            let mut conn = open_initialized_db()?;
            let exp = heartbeat_task(&mut conn, &id, &agent)?;
            println!("Renewed lease for {id} (agent={agent}, expires_epoch={exp})");
        }
        Command::VerifyWrite { staged } => {
            let conn = open_initialized_db()?;
            let count = verify_write(&conn, staged)?;
            println!("verify-write passed ({count} file(s) validated)");
        }
        Command::Finish { id, agent, summary } => {
            let mut conn = open_initialized_db()?;
            finish_task(&mut conn, &id, &agent, &summary)?;
            println!("Marked {id} as in_review");
        }
        Command::Reopen { id, reason } => {
            let mut conn = open_initialized_db()?;
            reopen_task(&mut conn, &id, &reason)?;
            if reason.trim().is_empty() {
                println!("Reopened {id} to ready");
            } else {
                println!("Reopened {id} to ready (reason={reason})");
            }
        }
        Command::MarkDone { id } => {
            let mut conn = open_initialized_db()?;
            integration::mark_done(&mut conn, &id)?;
            println!("Marked {id} as done");
        }
        Command::Integrate { action } => run_integration(action)?,
        Command::SpecCheck => {
            let root = repo_root()?;
            let verified = run_spec_check(&root)?;
            println!("spec-check passed ({verified} @spec annotation(s) verified)");
        }
        Command::ExecBuild { command } => {
            let common_dir = git_common_dir()?;
            let root = repo_root()?;
            let code = exec_with_build_lock(&common_dir, &root, &command)?;
            let byte_code = u8::try_from(code).unwrap_or(1);
            return Ok(ExitCode::from(byte_code));
        }
        Command::GcWorktrees { apply } => {
            let report = gc::run_gc_worktrees(apply)?;
            print!("{}", gc::format_gc_report(&report));
        }
        Command::Doctor { json, strict } => {
            return run_doctor_command(json, strict);
        }
        Command::Timeline(args) => run_timeline_command(&args)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn run_claim(id: &str, agent: &str) -> Result<()> {
    let mut conn = open_initialized_db()?;
    let outcome = claim_task(&mut conn, id, agent)?;
    println!(
        "Claimed {} (agent={}, fence_token={}, branch={}, worktree={}, expires_epoch={})",
        outcome.lease.task_id,
        outcome.lease.agent,
        outcome.lease.fence_token,
        outcome.lease.branch,
        outcome.worktree_path.display(),
        outcome.lease_expires_at
    );
    Ok(())
}

fn open_initialized_db() -> Result<rusqlite::Connection> {
    let common_dir = git_common_dir()?;
    let conn = open_db(&common_dir)?;
    init_schema(&conn)?;
    integration::init_schema(&conn)?;
    Ok(conn)
}

fn open_readonly_ledger() -> Result<rusqlite::Connection> {
    open_db_readonly(&git_common_dir()?)?
        .context("task ledger is unavailable; initialize it with workctl init")
}

// @spec WCTL-READY-001, WCTL-READY-002
fn print_ready(include_all: bool, task_id: Option<&str>, json_output: bool) -> Result<()> {
    if let Some(id) = task_id {
        return print_explain(id, json_output);
    }
    let conn = open_readonly_ledger()?;
    let (now, evaluations) = readiness::evaluate_queue(&conn)?;
    let rendered = if json_output {
        readiness::format_ready_json(evaluations, now, include_all)?
    } else {
        readiness::format_ready_text(&evaluations, include_all)?
    };
    print!("{rendered}");
    Ok(())
}

// @spec WCTL-READY-001, WCTL-READY-002
fn print_explain(id: &str, json_output: bool) -> Result<()> {
    let conn = open_readonly_ledger()?;
    let eval = readiness::explain_task(&conn, id)?;
    let rendered = if json_output {
        readiness::format_explain_json(&eval)?
    } else {
        readiness::format_explain_text(&eval)?
    };
    print!("{rendered}");
    Ok(())
}

fn print_summary() -> Result<()> {
    let conn = open_readonly_ledger()?;
    print!("{}", summary::render(&conn)?);
    Ok(())
}

// @spec WCTL-DOC-001
// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
fn run_doctor_command(json_output: bool, strict: bool) -> Result<ExitCode> {
    let conn = open_readonly_ledger()?;
    let root = repo_root()?;
    let report = doctor::run_doctor(&conn, &root)?;
    let rendered = if json_output {
        doctor::format_doctor_json(&report)?
    } else {
        doctor::format_doctor_text(&report)?
    };
    print!("{rendered}");
    if strict && report.error_count > 0 {
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

// @spec WCTL-LOG-001
// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
fn run_timeline_command(args: &TimelineArgs) -> Result<()> {
    let filter = timeline::TimelineFilter {
        task_id: args.task.clone(),
        agent: args.agent.clone(),
        event_type: args.event.clone(),
        limit: args.limit,
    };
    filter.validate()?;
    let conn = open_readonly_ledger()?;
    let report = timeline::query_timeline(&conn, &filter)?;
    let rendered = if args.json {
        timeline::format_timeline_json(&report)?
    } else {
        timeline::format_timeline_text(&report, args.stats)?
    };
    print!("{rendered}");
    Ok(())
}

fn print_status() -> Result<()> {
    let conn = open_initialized_db()?;
    let now = now_epoch_secs()?;
    let tasks = list_tasks(&conn)?;
    if tasks.is_empty() {
        println!("No tasks registered.");
        return Ok(());
    }
    for task in tasks {
        let lease_info = match (task.state.as_str(), task.lease_expires_at) {
            ("claimed", Some(exp)) if exp > now => format!("ttl={}s", exp - now),
            ("claimed", Some(_)) => "EXPIRED".to_owned(),
            _ => "-".to_owned(),
        };
        let deps = if task.depends_on.is_empty() {
            "-".to_owned()
        } else {
            task.depends_on.join(",")
        };
        let hotspot = if task.allow_hotspot { "yes" } else { "no" };
        println!(
            "{} | {:<9} | {:<9} | agent={:<10} | fence={} | {:<10} | hotspot={:<3} | deps={} | {}",
            task.id,
            task.state,
            task.segment,
            task.agent.as_deref().unwrap_or("-"),
            task.fence_token,
            lease_info,
            hotspot,
            deps,
            task.title
        );
    }
    Ok(())
}

fn print_context(id: &str) -> Result<()> {
    let conn = open_initialized_db()?;
    let (task, events) = get_task_context(&conn, id)?;
    println!("Task: {} — {}", task.id, task.title);
    println!("  segment:       {}", task.segment);
    println!("  state:         {}", task.state);
    println!("  allow_hotspot: {}", task.allow_hotspot);
    println!("  scope_paths:   {}", task.scope_paths.join(", "));
    println!(
        "  depends_on:    {}",
        if task.depends_on.is_empty() {
            "-".to_owned()
        } else {
            task.depends_on.join(", ")
        }
    );
    println!("  agent:         {}", task.agent.as_deref().unwrap_or("-"));
    println!("  fence_token:   {}", task.fence_token);
    println!("  branch:        {}", task.branch.as_deref().unwrap_or("-"));
    println!(
        "  worktree_path: {}",
        task.worktree_path.as_deref().unwrap_or("-")
    );
    if let Some(summary) = &task.summary {
        println!("  summary:       {summary}");
    }
    println!("Events ({}):", events.len());
    for ev in events {
        println!(
            "  #{} [{}] {} agent={} fence={} {}",
            ev.id,
            ev.created_at,
            ev.event_type,
            ev.agent.as_deref().unwrap_or("-"),
            ev.fence_token
                .map_or_else(|| "-".to_owned(), |f| f.to_string()),
            ev.payload
        );
    }
    Ok(())
}
