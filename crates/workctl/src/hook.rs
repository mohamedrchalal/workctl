//! `workctl verify-write`, run by hand or by a Git hook.

use anyhow::Result;

use crate::db::{open_ledger, verify_write};
use crate::lease::IdentityArg;
use crate::output::say;

#[derive(Debug, clap::Args)]
pub struct VerifyWriteArgs {
    /// Check staged files from the Git index.
    #[arg(long, default_value_t = true)]
    staged: bool,
    #[command(flatten)]
    identity: IdentityArg,
    /// Run as a `pre-commit` hook: checkouts that belong to no task pass.
    #[expect(dead_code, reason = "HARD-SETUP implements WCTL-HOOK-002 with it")]
    #[arg(long, default_value_t = false, hide = true)]
    hook: bool,
}

/// Runs `workctl verify-write`.
pub fn run(args: &VerifyWriteArgs) -> Result<()> {
    let conn = open_ledger()?;
    let count = verify_write(&conn, args.staged, args.identity.claim.as_deref())?;
    say!("verify-write passed ({count} file(s) validated)")
}
