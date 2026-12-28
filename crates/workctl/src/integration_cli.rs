//! Arguments and output of `workctl integrate` and `workctl mark-done`.

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::config::show_command;
use crate::db::{open_ledger, read_ledger};
use crate::git::repo_root;
use crate::integration::{self, ClaimedReview, Published, Reviewer};
use crate::integration_identity::ReviewArg;
use crate::output::{self, say};
use crate::rules::note_unlanded_file;
use crate::trust;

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
    /// Fence of the review, as shown by `integrate status`. Only needed to release a review that an
    /// older version claimed, but compared whenever it is given.
    #[arg(long)]
    fence: Option<i64>,
    #[command(flatten)]
    review: ReviewArg,
}

impl IntegrationOwner {
    fn caller(&self) -> Reviewer<'_> {
        Reviewer {
            agent: &self.agent,
            fence: self.fence,
            review: &self.review,
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct VerifyArgs {
    #[command(flatten)]
    owner: IntegrationOwner,
    /// Accept changed files outside the task's scope, for this reason. Both are recorded. Protected
    /// files are never accepted.
    #[arg(long, value_name = "REASON")]
    allow_out_of_scope: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
pub enum IntegrationCommand {
    /// Pin a review submission, a candidate containing it, and the current target branch. Prints
    /// your review identity.
    Claim {
        id: String,
        #[arg(long)]
        agent: String,
        /// Local candidate commit or ref. Defaults to the submitted task branch.
        #[arg(long)]
        candidate: Option<String>,
    },
    /// List pinned revisions, lease holders, fences and verification state (read-only). Open
    /// reviews come first, then tasks that wait for a reviewer.
    Status {
        /// Show only this task.
        id: Option<String>,
    },
    /// Extend an active integration lease.
    Heartbeat(IntegrationOwner),
    /// Release this review so another integrator can claim it.
    Release(IntegrationOwner),
    /// Compare the pinned candidate with the task's scope, then run the configured checks from it,
    /// `just check` and `just test` by default.
    Verify(VerifyArgs),
    /// Fast-forward the local target branch and complete the task, or reconcile a completed publication.
    Publish(IntegrationOwner),
}

/// Runs `workctl integrate`.
// @spec WCTL-INT-001, WCTL-INT-002, WCTL-INT-003, WCTL-INT-006, WCTL-INT-008
pub fn run(action: IntegrationCommand) -> Result<()> {
    match action {
        IntegrationCommand::Claim {
            id,
            agent,
            candidate,
        } => {
            let mut conn = open_ledger()?;
            note_unlanded_file(&conn)?;
            let review = integration::claim(&mut conn, &id, &agent, candidate.as_deref())?;
            deliver_identity(&id, &agent, &review, unapproved_checks(&conn))
        }
        IntegrationCommand::Status { id } => {
            output::report(&integration::status(&read_ledger()?, id.as_deref())?)
        }
        IntegrationCommand::Heartbeat(o) => {
            integration::heartbeat(&mut open_ledger()?, &o.id, o.caller())?;
            say!("Renewed review {} (agent={})", o.id, o.agent)
        }
        IntegrationCommand::Release(o) => {
            integration::release(&mut open_ledger()?, &o.id, o.caller())?;
            say!("Released review {}", o.id)
        }
        IntegrationCommand::Verify(args) => {
            let o = &args.owner;
            let reason = args.allow_out_of_scope.as_deref();
            match integration::verify(&mut open_ledger()?, &o.id, o.caller(), reason)? {
                Some(dir) => say!(
                    "Verified candidate for {} (cargo_target_dir={})",
                    o.id,
                    dir.display()
                ),
                None => say!("Verified candidate for {}", o.id),
            }
        }
        IntegrationCommand::Publish(o) => {
            let mut conn = open_ledger()?;
            let published = integration::publish(&mut conn, &o.id, o.caller())?;
            say!("Published candidate for {}: {}", o.id, describe(&published))?;
            match unapproved_checks(&conn) {
                Some(note) => say!("{note}"),
                None => Ok(()),
            }
        }
    }
}

/// Tells whoever claims or publishes that the next verification is going to be refused.
// @spec WCTL-TRUST-001
fn unapproved_checks(conn: &Connection) -> Option<String> {
    let problem = trust::unapproved(conn, &repo_root().ok()?)?;
    Some(format!("note: {problem}"))
}

/// Prints the only copy of the review identity, with what the review is about and what comes next.
// @spec WCTL-INT-001, WCTL-INT-008, WCTL-INT-010, WCTL-OUT-002, WCTL-TRUST-001
fn deliver_identity(
    id: &str,
    agent: &str,
    review: &ClaimedReview,
    unapproved: Option<String>,
) -> Result<()> {
    let unapproved = unapproved.map_or_else(String::new, |note| format!("{note}\n"));
    let note = if review.self_review {
        "This is recorded as a self-review, because the agent has held the task.\n"
    } else {
        ""
    };
    let text = format!(
        "Claimed review {id} (agent={agent}, fence={})\n{note}  \
         source:    {} ({})\n  \
         base:      {} ({})\n  \
         candidate: {}\n\
         Your review identity, shown once. heartbeat, release, verify and publish need it:\n  \
         WORKCTL_REVIEW={}\n\
         {unapproved}Next, in a clean checkout of the candidate and with the identity in the environment:\n  \
         workctl integrate verify {id} --agent {}\n",
        review.fence,
        review.source,
        review.branch,
        review.base,
        review.target,
        review.candidate,
        review.identity,
        show_command(&[agent.to_owned()])
    );
    output::deliver(&text).with_context(|| {
        format!(
            "the review of `{id}` is claimed by `{agent}`, but its identity could not be printed and cannot be shown again; wait for the lease to expire, then claim the review again"
        )
    })
}

/// Says where the target is now and how it got there.
fn describe(published: &Published) -> String {
    let Published {
        target,
        tip,
        forwarded_from,
    } = published;
    match forwarded_from {
        Some(base) => format!("{target} is now at {tip}, fast-forward from {base}"),
        None => format!("{target} is at {tip} and already contained it"),
    }
}

/// Runs `workctl mark-done`.
// @spec WCTL-INT-007
pub fn run_mark_done(args: &MarkDoneArgs) -> Result<()> {
    let message = integration::mark_done(&mut open_ledger()?, &args.id)?;
    say!("Marked {} as done", args.id)?;
    match message {
        Some(message) => say!("{message}"),
        None => Ok(()),
    }
}
