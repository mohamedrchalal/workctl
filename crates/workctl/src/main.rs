//! `workctl` — SQLite WAL multi-agent task queue, worktree lease manager, and guardrail verifier.

mod build_lock;
mod build_target;
mod checkout;
mod checks;
mod command;
mod config;
mod dashboard;
mod db;
mod doctor;
mod fixture;
mod gc;
mod git;
mod integration;
mod integration_git;
mod lease;
mod output;
mod readiness;
mod recovery;
mod rules;
mod scope;
mod setup;
mod spec_check;
mod summary;
mod timeline;
mod trust;
mod update;

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};

use crate::build_lock::exec_with_build_lock;
use crate::config::{CONFIG_FILE, DEFAULT_TARGET, Profile};
use crate::db::{
    NewTaskSpec, add_task, finish_task, get_task_context, heartbeat_task, init_schema, open_db,
    open_db_readonly, reopen_task, verify_write,
};
use crate::git::{git_common_dir, repo_root};
use crate::lease::{ClaimIdentity, ClaimOutcome, claim_task};
use crate::output::{complain, say};
use crate::readiness::{ReadinessStatus, TaskReadiness};
use crate::recovery::{ResumeRequest, SCHEMA_VERSION};
use crate::rules::Rules;
use crate::scope::{parse_csv, parse_scope_csv};
use crate::spec_check::run_spec_check;

#[derive(Debug, Parser)]
#[command(
    name = "workctl",
    about = "Coordinates coding agents that share one Git repository: tasks, worktree leases, recovery and verified merges",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Set up this clone: the task ledger, the ignore rule for lease files, and an empty first
    /// commit if there is none. Safe to repeat.
    Init {
        /// Local branch that work is published to and whose `workctl.toml` is in force.
        /// Stays `main` until set.
        #[arg(long, value_name = "BRANCH")]
        target: Option<String>,
        /// Create a Git repository here if there is none. Without this, `init` asks, or stops when
        /// nobody can answer.
        #[arg(long, default_value_t = false)]
        create_repo: bool,
    },
    /// Show the configuration in force and where each setting comes from (read-only).
    Config {
        /// Validate the `workctl.toml` in this checkout before you commit it.
        #[arg(long, default_value_t = false)]
        check: bool,
        /// Emit versioned machine-readable JSON output.
        #[arg(long, default_value_t = false, conflicts_with = "check")]
        json: bool,
    },
    /// Review the commands that `workctl.toml` asks verification to run, and approve them.
    Trust {
        /// Approve the commands shown with this digest.
        #[arg(long, value_name = "DIGEST")]
        accept: Option<String>,
        /// Withdraw approval.
        #[arg(long, default_value_t = false, conflicts_with = "accept")]
        revoke: bool,
    },
    /// Register a new task in the shared queue.
    Add(AddArgs),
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
    /// Claim a task in its own worktree, `../wt-<id>` by default, and print your claim identity.
    Claim {
        /// Task ID to claim.
        id: String,
        /// Agent identifier claiming the lease.
        #[arg(long)]
        agent: String,
        /// Emit versioned machine-readable JSON output.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Extend your lease by the length it was claimed with, 30 minutes by default.
    Heartbeat {
        /// Task ID to renew.
        id: String,
        /// Agent identifier holding the lease.
        #[arg(long)]
        agent: String,
        #[command(flatten)]
        identity: IdentityArg,
    },
    /// Inspect interrupted work (read-only), or resume it in place under a new owner.
    Recover(RecoverArgs),
    /// Verify branch protection, active fenced lease, Hotspot rules, and staged file scopes.
    VerifyWrite {
        /// Check staged files from the Git index.
        #[arg(long, default_value_t = true)]
        staged: bool,
        #[command(flatten)]
        identity: IdentityArg,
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
        #[command(flatten)]
        identity: IdentityArg,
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
    /// Coordinate reviews and publish verified candidates to the local target branch.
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
    /// Update this copy of workctl, pin it to a version, or go back to the previous one.
    /// Only for copies made by the installer.
    Update(update::UpdateArgs),
}

#[derive(Debug, clap::Args)]
struct AddArgs {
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
}

#[derive(Debug, clap::Args)]
struct IdentityArg {
    /// Claim identity printed when you claimed or recovered the task.
    #[arg(
        long,
        value_name = "IDENTITY",
        env = "WORKCTL_CLAIM",
        hide_env_values = true
    )]
    claim: Option<String>,
}

impl IdentityArg {
    fn read(&self) -> Result<ClaimIdentity> {
        ClaimIdentity::from_caller(self.claim.as_deref())
    }
}

#[derive(Debug, clap::Args)]
struct RecoverArgs {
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
    /// Pin a review submission, a candidate containing it, and the current target branch.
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
    /// Run the configured checks, `just check` and `just test` by default, from the pinned candidate.
    Verify(IntegrationOwner),
    /// Fast-forward the local target branch and complete the task, or reconcile a completed publication.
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
            note_unlanded_file(&conn)?;
            let fence = integration::claim(&mut conn, &id, &agent, candidate.as_deref())?;
            say!("Claimed review {id} (agent={agent}, fence={fence})")?;
        }
        IntegrationCommand::Status => say!("{}", integration::status(&conn)?)?,
        IntegrationCommand::Heartbeat(o) => {
            integration::heartbeat(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Renewed review {} (agent={})", o.id, o.agent)?;
        }
        IntegrationCommand::Release(o) => {
            integration::release(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Released review {}", o.id)?;
        }
        IntegrationCommand::Verify(o) => {
            match integration::verify(&mut conn, &o.id, &o.agent, o.fence)? {
                Some(dir) => say!(
                    "Verified candidate for {} (cargo_target_dir={})",
                    o.id,
                    dir.display()
                )?,
                None => say!("Verified candidate for {}", o.id)?,
            }
        }
        IntegrationCommand::Publish(o) => {
            integration::publish(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Published candidate for {}", o.id)?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            complain!("workctl error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Command::Init {
            target,
            create_repo,
        } => {
            run_init(target.as_deref(), create_repo)?;
            update::run_automatic();
        }
        Command::Config { check, json } => run_config(check, json)?,
        Command::Trust { accept, revoke } => run_trust(accept.as_deref(), revoke)?,
        Command::Add(args) => run_add(args)?,
        Command::Ready { all, task, json } => print_ready(all, task.as_deref(), json)?,
        Command::Explain { id, json } => print_explain(&id, json)?,
        Command::Status => print_status()?,
        Command::Summary => print_summary()?,
        Command::Dashboard { bind } => dashboard::serve(bind)?,
        Command::Context { id } => print_context(&id)?,
        Command::Claim { id, agent, json } => run_claim(&id, &agent, json)?,
        Command::Recover(args) => run_recover(&args)?,
        Command::Heartbeat {
            id,
            agent,
            identity,
        } => {
            let identity = identity.read()?;
            let exp = heartbeat_task(&mut open_initialized_db()?, &id, &agent, &identity)?;
            say!("Renewed lease for {id} (agent={agent}, expires_epoch={exp})")?;
        }
        Command::VerifyWrite { staged, identity } => {
            let conn = open_initialized_db()?;
            let count = verify_write(&conn, staged, identity.claim.as_deref())?;
            say!("verify-write passed ({count} file(s) validated)")?;
        }
        Command::Finish {
            id,
            agent,
            summary,
            identity,
        } => {
            let identity = identity.read()?;
            finish_task(
                &mut open_initialized_db()?,
                &id,
                &agent,
                &identity,
                &summary,
            )?;
            say!("Marked {id} as in_review")?;
            update::run_automatic();
        }
        Command::Reopen { id, reason } => {
            let mut conn = open_initialized_db()?;
            reopen_task(&mut conn, &id, &reason)?;
            if reason.trim().is_empty() {
                say!("Reopened {id} to ready")?;
            } else {
                say!("Reopened {id} to ready (reason={reason})")?;
            }
        }
        Command::MarkDone { id } => {
            integration::mark_done(&mut open_initialized_db()?, &id)?;
            say!("Marked {id} as done")?;
        }
        Command::Integrate { action } => run_integration(action)?,
        Command::SpecCheck => run_spec_command()?,
        Command::ExecBuild { command } => {
            let common_dir = git_common_dir()?;
            let root = repo_root()?;
            let profile = load_rules(open_db_readonly(&common_dir)?.as_ref(), &root)?
                .config
                .profile;
            let code = exec_with_build_lock(&common_dir, &root, profile, &command)?;
            let byte_code = u8::try_from(code).unwrap_or(1);
            return Ok(ExitCode::from(byte_code));
        }
        Command::GcWorktrees { apply } => {
            let report = gc::run_gc_worktrees(apply)?;
            output::report(&gc::format_gc_report(&report))?;
        }
        Command::Doctor { json, strict } => {
            return run_doctor_command(json, strict);
        }
        Command::Timeline(args) => run_timeline_command(&args)?,
        Command::Update(args) => update::run(&args)?,
    }
    Ok(ExitCode::SUCCESS)
}

// @spec WCTL-CFG-004, WCTL-SETUP-001, WCTL-SETUP-002, WCTL-SETUP-003, WCTL-SETUP-004
fn run_init(target: Option<&str>, create_repo: bool) -> Result<()> {
    setup::require_repository(target, create_repo)?;
    let common_dir = git_common_dir()?;
    let root = repo_root()?;
    let created = setup::first_commit(&common_dir, &root, target)?;
    setup::ignore_lease_files(&common_dir);
    let mut conn = open_initialized_db()?;
    say!(
        "Initialized workctl DB at {}",
        common_dir.join("workctl.db").display()
    )?;
    // A branch that was just created under another name is the only one there is to publish to.
    let only = created
        .as_deref()
        .filter(|branch| *branch != DEFAULT_TARGET);
    if let Some(branch) = target.or(only) {
        rules::set_target(&mut conn, &common_dir, &root, branch)?;
        say!("Target branch: {branch}")?;
    } else if rules::target_tip(&root, &rules::target(Some(&conn))?)?.is_none() {
        setup::note_missing_target(&root)?;
    }
    Ok(())
}

/// Loads the rules in force and points out a file in this checkout that is not.
// @spec WCTL-CFG-008
fn load_rules(conn: Option<&rusqlite::Connection>, root: &Path) -> Result<Rules> {
    let rules = rules::load(conn, root)?;
    if let Some(note) = rules::unlanded_note(&rules, root) {
        complain!("{note}");
    }
    Ok(rules)
}

/// Prints the same note for commands that load the rules themselves and report their own errors.
// @spec WCTL-CFG-008
fn note_unlanded_file(conn: &rusqlite::Connection) -> Result<()> {
    let root = repo_root()?;
    if let Ok(rules) = rules::load(Some(conn), &root)
        && let Some(note) = rules::unlanded_note(&rules, &root)
    {
        complain!("{note}");
    }
    Ok(())
}

// @spec WCTL-CFG-008
fn run_config(check: bool, json: bool) -> Result<()> {
    let root = repo_root()?;
    let conn = open_db_readonly(&git_common_dir()?)?;
    if check {
        let config = rules::read_working_copy(&root)?
            .with_context(|| format!("this checkout has no `{CONFIG_FILE}`"))?;
        say!(
            "`{CONFIG_FILE}` in this checkout is valid (profile {})",
            config.profile.as_str()
        )?;
        let target = rules::target(conn.as_ref())?.branch;
        if let Some(named) = config.target_branch.filter(|named| *named != target) {
            say!(
                "It names `{named}` as the target, but workctl follows `{target}` until you run `workctl init --target`"
            )?;
        }
        return Ok(());
    }
    let rules = load_rules(conn.as_ref(), &root)?;
    if json {
        let doc = rules::to_json(conn.as_ref(), &rules)?;
        say!("{}", serde_json::to_string_pretty(&doc)?)?;
    } else {
        output::report(&rules::to_text(conn.as_ref(), &rules)?)?;
    }
    Ok(())
}

// @spec WCTL-TRUST-002
fn run_trust(accept: Option<&str>, revoke: bool) -> Result<()> {
    let root = repo_root()?;
    if revoke {
        trust::revoke(&open_initialized_db()?)?;
        say!("Approval withdrawn. Verification will not run repository commands")?;
    } else if let Some(digest) = accept {
        let count = trust::accept(&mut open_initialized_db()?, &root, digest)?;
        say!("Approved {count} command(s) for this clone. Any change needs approval again")?;
    } else {
        let conn = open_db_readonly(&git_common_dir()?)?;
        let rules = load_rules(conn.as_ref(), &root)?;
        output::report(&trust::show(conn.as_ref(), &root, &rules)?)?;
    }
    Ok(())
}

// @spec WCTL-SPEC-001, WCTL-CFG-010
fn run_spec_command() -> Result<()> {
    let root = repo_root()?;
    let conn = open_db_readonly(&git_common_dir()?)?;
    let config = load_rules(conn.as_ref(), &root)?.config;
    if config.profile == Profile::Generic {
        bail!(
            "spec-check reads Rust sources; the `generic` profile in `{CONFIG_FILE}` does not include it"
        );
    }
    ensure!(
        config.spec_check,
        "spec-check is turned off by `spec_check = false` in `{CONFIG_FILE}`"
    );
    let verified = run_spec_check(&root)?;
    say!("spec-check passed ({verified} @spec annotation(s) verified)")?;
    Ok(())
}

fn run_add(args: AddArgs) -> Result<()> {
    let spec = NewTaskSpec {
        id: args.id,
        segment: args.segment,
        title: args.title,
        scope_paths: parse_scope_csv(&args.scope),
        depends_on: parse_csv(&args.depends),
        allow_hotspot: args.hotspot,
    };
    add_task(&mut open_initialized_db()?, &spec)?;
    say!("Added task {}", spec.id)?;
    Ok(())
}

fn run_claim(id: &str, agent: &str, json: bool) -> Result<()> {
    let mut conn = open_initialized_db()?;
    note_unlanded_file(&conn)?;
    let outcome = claim_task(&mut conn, id, agent)?;
    print_outcome("claim", "Claimed", &outcome, json)
}

// @spec WCTL-REC-001, WCTL-REC-003
fn run_recover(args: &RecoverArgs) -> Result<()> {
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
        let mut conn = open_initialized_db()?;
        note_unlanded_file(&conn)?;
        let outcome = recovery::resume(&mut conn, request)?;
        return print_outcome("recovery", "Recovered", &outcome, args.json);
    }
    let report = recovery::inspect(&open_readonly_ledger()?, &repo_root()?, &args.id)?;
    if args.json {
        say!("{}", serde_json::to_string_pretty(&report)?)?;
    } else {
        output::report(&recovery::format_text(&report)?)?;
    }
    Ok(())
}

/// Prints the only copy of the claim identity.
// @spec WCTL-LEASE-004, WCTL-OUT-002
fn print_outcome(kind: &str, verb: &str, outcome: &ClaimOutcome, json: bool) -> Result<()> {
    let lease = &outcome.lease;
    let text = if json {
        let doc = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "kind": kind,
            "task_id": lease.task_id,
            "agent": lease.agent,
            "fence_token": lease.fence_token,
            "claim": outcome.identity.to_string(),
            "branch": lease.branch,
            "worktree_path": outcome.worktree_path,
            "lease_expires_at": outcome.lease_expires_at,
        });
        format!("{}\n", serde_json::to_string_pretty(&doc)?)
    } else {
        format!(
            "{verb} {} (agent={}, fence_token={}, branch={}, worktree={}, expires_epoch={})\n\
             Your claim identity, shown once. heartbeat, verify-write and finish need it:\n  \
             WORKCTL_CLAIM={}\n",
            lease.task_id,
            lease.agent,
            lease.fence_token,
            lease.branch,
            outcome.worktree_path.display(),
            outcome.lease_expires_at,
            outcome.identity
        )
    };
    output::deliver(&text).with_context(|| {
        format!(
            "`{}` is claimed by `{}`, but its identity could not be printed and cannot be shown again; wait for the lease to expire, then run `workctl recover {}`",
            lease.task_id, lease.agent, lease.task_id
        )
    })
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
    let (now, evaluations) = readiness::evaluate_queue(&conn, &repo_root()?)?;
    let rendered = if json_output {
        readiness::format_ready_json(evaluations, now, include_all)?
    } else {
        readiness::format_ready_text(&evaluations, include_all)?
    };
    output::report(&rendered)?;
    Ok(())
}

// @spec WCTL-READY-001, WCTL-READY-002
fn print_explain(id: &str, json_output: bool) -> Result<()> {
    let conn = open_readonly_ledger()?;
    let eval = readiness::explain_task(&conn, &repo_root()?, id)?;
    let rendered = if json_output {
        readiness::format_explain_json(&eval)?
    } else {
        readiness::format_explain_text(&eval)?
    };
    output::report(&rendered)?;
    Ok(())
}

fn print_summary() -> Result<()> {
    let conn = open_readonly_ledger()?;
    output::report(&summary::render(&conn, &repo_root()?)?)?;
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
    output::report(&rendered)?;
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
    output::report(&rendered)?;
    Ok(())
}

fn lease_label(task: &TaskReadiness) -> String {
    match (task.status, task.lease_remaining_seconds) {
        (ReadinessStatus::RecoveryRequired, _) => "RECOVERY".to_owned(),
        (ReadinessStatus::ActiveLease, Some(ttl)) => format!("ttl={ttl}s"),
        _ if task.expired => "EXPIRED".to_owned(),
        _ => "-".to_owned(),
    }
}

fn print_status() -> Result<()> {
    let conn = open_initialized_db()?;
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

fn print_context(id: &str) -> Result<()> {
    let conn = open_initialized_db()?;
    let (task, events) = get_task_context(&conn, id)?;
    say!("Task: {} — {}", task.id, task.title)?;
    say!("  segment:       {}", task.segment)?;
    say!("  state:         {}", task.state)?;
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
    if let Some(summary) = &task.summary {
        say!("  summary:       {summary}")?;
    }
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
