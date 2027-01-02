//! `workctl` — SQLite WAL multi-agent task queue, worktree lease manager, and guardrail verifier.
//!
//! This file only lists the commands. Each one has its arguments and its `run` function in the
//! module that implements it.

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
mod guide;
mod handoff;
mod hook;
mod integration;
mod integration_cli;
mod integration_git;
mod integration_identity;
mod integration_scope;
mod lease;
mod licenses;
mod next;
mod output;
mod prompt;
mod readiness;
mod recovery;
mod rules;
mod scope;
mod setup;
mod spec_check;
mod starter;
mod summary;
mod tasks;
mod timeline;
mod trust;
mod update;
mod version;
mod worktrees;

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::output::complain;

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
    /// Set up this project and clone: a repository and first commit if there are none, the task
    /// ledger, the checks that reviews run and the commit hook. Asks first. Safe to repeat.
    Init(setup::InitArgs),
    /// Print what an agent needs to know to work here. Tell your agents to run it (read-only).
    Guide,
    /// Find the task in this folder and suggest one next step (read-only).
    Next(next::NextArgs),
    /// Show the configuration in force and where each setting comes from (read-only).
    Config(rules::ConfigArgs),
    /// Review the commands that `workctl.toml` asks verification to run, and approve them.
    Trust(trust::TrustArgs),
    /// Register a new task in the shared queue.
    Add(tasks::AddArgs),
    /// List claimable tasks, or inspect full-queue / single-task readiness blockers (read-only).
    Ready(readiness::ReadyArgs),
    /// Explain read-only claimability and blockers for a specific task ID.
    Explain(readiness::ExplainArgs),
    /// Display all tasks and active lease metadata.
    Status,
    /// Print a read-only compact dashboard of counts, leases, open reviews, and the ready queue.
    Summary,
    /// Serve a read-only supervisor dashboard on loopback.
    Dashboard(dashboard::DashboardArgs),
    /// Inspect full metadata and event history for a task. `show` is the same command.
    #[command(alias = "show")]
    Context(tasks::ContextArgs),
    /// Claim a task in its own worktree, `../wt-<id>` by default, and print your claim identity.
    Claim(lease::ClaimArgs),
    /// Extend your lease by the length it was claimed with, 30 minutes by default.
    Heartbeat(lease::HeartbeatArgs),
    /// Inspect interrupted work (read-only), or resume it in place under a new owner.
    Recover(recovery::RecoverArgs),
    /// Verify branch protection, active fenced lease, Hotspot rules, and staged file scopes.
    VerifyWrite(hook::VerifyWriteArgs),
    /// Transition a claimed task to `in_review` with a handoff summary.
    Finish(handoff::FinishArgs),
    /// Free a task's files while waiting for an answer. Leaves the checkout untouched.
    Block(handoff::BlockArgs),
    /// Transition an `in_review` or `blocked` task back to `ready` for re-claim.
    Reopen(handoff::ReopenArgs),
    /// Mark a task as `done` after review/merge.
    MarkDone(integration_cli::MarkDoneArgs),
    /// Coordinate reviews and publish verified candidates to the local target branch.
    Integrate {
        #[command(subcommand)]
        action: integration_cli::IntegrationCommand,
    },
    /// Verify every `// @spec <ID>` in `crates/**/*.rs` resolves to `docs/intent/**/*-specs.md`.
    SpecCheck,
    /// Execute a heavy build/test command while holding `<git-common-dir>/workctl-build.lock`.
    ExecBuild(build_lock::ExecBuildArgs),
    /// Safely inspect or prune merged `done` task worktrees (read-only dry-run by default).
    GcWorktrees(gc::GcArgs),
    /// Run read-only diagnostics for dependency DAG integrity, worktree hygiene, and lease health.
    Doctor(doctor::DoctorArgs),
    /// Query read-only event timeline history and per-agent throughput statistics.
    Timeline(timeline::TimelineArgs),
    /// Update this copy of workctl, pin it to a version, or go back to the previous one.
    /// Only for copies made by the installer.
    Update(update::UpdateArgs),
    /// Print the licenses of workctl and of everything in it.
    Licenses,
    /// Print the version, or with `--json` also the ledger format it writes.
    Version(version::VersionArgs),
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
    match Cli::parse().command {
        Command::Init(args) => {
            setup::run(&args)?;
            update::run_automatic();
        }
        Command::Guide => guide::run()?,
        Command::Next(args) => next::run(&args)?,
        Command::Config(args) => rules::run(&args)?,
        Command::Trust(args) => trust::run(&args)?,
        Command::Add(args) => tasks::run_add(args)?,
        Command::Ready(args) => readiness::run_ready(&args)?,
        Command::Explain(args) => readiness::run_explain(&args)?,
        Command::Status => tasks::run_status()?,
        Command::Summary => summary::run()?,
        Command::Dashboard(args) => dashboard::run(&args)?,
        Command::Context(args) => tasks::run_context(&args)?,
        Command::Claim(args) => lease::run_claim(&args)?,
        Command::Heartbeat(args) => lease::run_heartbeat(&args)?,
        Command::Recover(args) => recovery::run(&args)?,
        Command::VerifyWrite(args) => hook::run(&args)?,
        Command::Finish(args) => {
            handoff::run_finish(&args)?;
            update::run_automatic();
        }
        Command::Block(args) => handoff::run_block(&args)?,
        Command::Reopen(args) => handoff::run_reopen(&args)?,
        Command::MarkDone(args) => integration_cli::run_mark_done(&args)?,
        Command::Integrate { action } => integration_cli::run(action)?,
        Command::SpecCheck => spec_check::run()?,
        Command::ExecBuild(args) => return build_lock::run(&args),
        Command::GcWorktrees(args) => gc::run(&args)?,
        Command::Doctor(args) => return doctor::run(&args),
        Command::Timeline(args) => timeline::run(&args)?,
        Command::Update(args) => update::run(&args)?,
        Command::Licenses => licenses::run()?,
        Command::Version(args) => version::run(&args)?,
    }
    Ok(ExitCode::SUCCESS)
}
