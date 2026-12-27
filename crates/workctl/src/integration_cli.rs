//! Arguments and output of `workctl integrate` and `workctl mark-done`.

use anyhow::Result;

use crate::db::open_ledger;
use crate::integration;
use crate::integration_identity::ReviewArg;
use crate::output::say;
use crate::rules::note_unlanded_file;

#[derive(Debug, clap::Args)]
pub struct MarkDoneArgs {
    /// Task ID to mark done.
    id: String,
}

#[derive(Debug, clap::Args)]
pub struct IntegrationOwner {
    /// In-review task ID.
    id: String,
    /// Integrator holding the review lease.
    #[arg(long)]
    agent: String,
    /// Integration fence printed by integrate claim.
    // Stays required until every review has an identity: without either, a name would be enough.
    #[arg(long)]
    fence: i64,
    #[command(flatten)]
    review: ReviewArg,
}

#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    #[command(flatten)]
    owner: IntegrationOwner,
    /// Accept changed files outside the task's scope, for this reason. Both are recorded.
    #[expect(dead_code, reason = "HARD-REVIEW implements WCTL-INT-006 with it")]
    #[arg(long, value_name = "REASON", hide = true)]
    allow_out_of_scope: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
pub enum IntegrationCommand {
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
    Verify(VerifyArgs),
    /// Fast-forward the local target branch and complete the task, or reconcile a completed publication.
    Publish(IntegrationOwner),
}

/// Runs `workctl integrate`.
// @spec WCTL-INT-001, WCTL-INT-002, WCTL-INT-003
pub fn run(action: IntegrationCommand) -> Result<()> {
    let mut conn = open_ledger()?;
    match action {
        IntegrationCommand::Claim {
            id,
            agent,
            candidate,
        } => {
            note_unlanded_file(&conn)?;
            let fence = integration::claim(&mut conn, &id, &agent, candidate.as_deref())?;
            say!("Claimed review {id} (agent={agent}, fence={fence})")
        }
        IntegrationCommand::Status => say!("{}", integration::status(&conn)?),
        IntegrationCommand::Heartbeat(o) => {
            o.review.check(&conn, &o.id)?;
            integration::heartbeat(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Renewed review {} (agent={})", o.id, o.agent)
        }
        IntegrationCommand::Release(o) => {
            o.review.check(&conn, &o.id)?;
            integration::release(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Released review {}", o.id)
        }
        IntegrationCommand::Verify(VerifyArgs { owner: o, .. }) => {
            o.review.check(&conn, &o.id)?;
            match integration::verify(&mut conn, &o.id, &o.agent, o.fence)? {
                Some(dir) => say!(
                    "Verified candidate for {} (cargo_target_dir={})",
                    o.id,
                    dir.display()
                ),
                None => say!("Verified candidate for {}", o.id),
            }
        }
        IntegrationCommand::Publish(o) => {
            o.review.check(&conn, &o.id)?;
            integration::publish(&mut conn, &o.id, &o.agent, o.fence)?;
            say!("Published candidate for {}", o.id)
        }
    }
}

/// Runs `workctl mark-done`.
pub fn run_mark_done(args: &MarkDoneArgs) -> Result<()> {
    integration::mark_done(&mut open_ledger()?, &args.id)?;
    say!("Marked {} as done", args.id)
}
