//! Operator approval of commands that a repository supplies.
//!
//! Approval is stored in the ledger, inside the Git directory, as the approved commands themselves.
//! Nothing that Git tracks, pushes or clones can grant it.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Result, bail, ensure};
use rusqlite::{Connection, TransactionBehavior};

use crate::config::{CONFIG_FILE, Checks, show_command};
use crate::db::{open_db_readonly, open_ledger};
use crate::git::{git_common_dir, hash_bytes, repo_root};
use crate::output::{self, say};
use crate::rules::{self, Rules, setting, store_setting};

const TRUST_KEY: &str = "trusted_checks";

#[derive(Debug, clap::Args)]
pub struct TrustArgs {
    /// Approve the commands shown with this digest.
    #[arg(long, value_name = "DIGEST")]
    accept: Option<String>,
    /// Withdraw approval.
    #[arg(long, default_value_t = false, conflicts_with = "accept")]
    revoke: bool,
}

/// Whether verification may run the configured checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    /// The commands come from workctl and need no approval.
    BuiltIn,
    Trusted,
    Untrusted,
    /// There are no commands.
    Missing,
}

impl TrustStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BuiltIn => "built_in",
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
            Self::Missing => "missing",
        }
    }

    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::BuiltIn => "built in",
            Self::Trusted => "trusted",
            Self::Untrusted => "not trusted, will not run; review them with `workctl trust`",
            Self::Missing => "none, so nothing can be verified",
        }
    }
}

fn encode(commands: &[Vec<String>]) -> Result<String> {
    Ok(serde_json::to_string(commands)?)
}

/// Compares the commands with the latest approval, argument by argument.
// @spec WCTL-TRUST-001, WCTL-TRUST-003
pub fn status(conn: Option<&Connection>, checks: &Checks) -> Result<TrustStatus> {
    let commands = match checks {
        Checks::BuiltIn => return Ok(TrustStatus::BuiltIn),
        Checks::Missing => return Ok(TrustStatus::Missing),
        Checks::Repository(commands) => commands,
    };
    let approved = match conn {
        Some(conn) => setting(conn, TRUST_KEY)?,
        None => None,
    };
    Ok(if approved == Some(encode(commands)?) {
        TrustStatus::Trusted
    } else {
        TrustStatus::Untrusted
    })
}

/// Fails unless verification may run these checks.
// @spec WCTL-TRUST-001, WCTL-CHECK-001
pub fn require(conn: &Connection, rules: &Rules) -> Result<()> {
    let branch = &rules.target.branch;
    match status(Some(conn), &rules.config.checks)? {
        TrustStatus::BuiltIn | TrustStatus::Trusted => Ok(()),
        TrustStatus::Untrusted => bail!(
            "the checks in `{CONFIG_FILE}` on `{branch}` are not trusted, so none of them ran; the operator can review and approve them with `workctl trust`"
        ),
        TrustStatus::Missing => {
            bail!("there is nothing to verify with: add `checks` to `{CONFIG_FILE}` on `{branch}`")
        }
    }
}

/// Fingerprint that ties an approval to what the operator was shown.
fn digest(root: &Path, commands: &[Vec<String>]) -> Result<String> {
    hash_bytes(
        root,
        format!("workctl-checks-1\n{}", encode(commands)?).as_bytes(),
    )
}

/// Shows the commands in force without running or approving them.
// @spec WCTL-TRUST-002
pub fn show(conn: Option<&Connection>, root: &Path, rules: &Rules) -> Result<String> {
    let mut out = String::new();
    let branch = &rules.target.branch;
    let Checks::Repository(commands) = &rules.config.checks else {
        let status = status(conn, &rules.config.checks)?;
        writeln!(
            out,
            "Checks: {}. There is nothing to approve.",
            status.describe()
        )?;
        return Ok(out);
    };
    writeln!(
        out,
        "`workctl integrate verify` would run these commands from `{CONFIG_FILE}` on `{branch}`, in this order, with your permissions:\n"
    )?;
    for (at, command) in commands.iter().enumerate() {
        writeln!(out, "  {}. {}", at + 1, show_command(command))?;
    }
    let digest = digest(root, commands)?;
    writeln!(out, "\ndigest {digest}")?;
    if status(conn, &rules.config.checks)? == TrustStatus::Trusted {
        writeln!(out, "\nTrusted. Withdraw with `workctl trust --revoke`.")?;
    } else {
        writeln!(out, "\nNot trusted. If you accept them, run:")?;
        writeln!(out, "  workctl trust --accept {digest}")?;
    }
    Ok(out)
}

/// Approves the commands in force if they are still the ones behind `expected`.
// @spec WCTL-TRUST-002, WCTL-TRUST-003
pub fn accept(conn: &mut Connection, root: &Path, expected: &str) -> Result<usize> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let rules = rules::load(Some(&tx), root)?;
    let Checks::Repository(commands) = &rules.config.checks else {
        bail!("this repository supplies no commands, so there is nothing to approve");
    };
    ensure!(
        digest(root, commands)? == expected.trim(),
        "that digest does not match the commands on `{}`; nothing was approved. Review them again with `workctl trust`",
        rules.target.branch
    );
    store_setting(&tx, TRUST_KEY, Some(&encode(commands)?))?;
    tx.commit()?;
    Ok(commands.len())
}

/// Withdraws approval.
// @spec WCTL-TRUST-002
pub fn revoke(conn: &Connection) -> Result<()> {
    store_setting(conn, TRUST_KEY, None)
}

/// Runs `workctl trust`.
// @spec WCTL-TRUST-002
pub fn run(args: &TrustArgs) -> Result<()> {
    let root = repo_root()?;
    if args.revoke {
        revoke(&open_ledger()?)?;
        say!("Approval withdrawn. Verification will not run repository commands")?;
    } else if let Some(digest) = args.accept.as_deref() {
        let count = accept(&mut open_ledger()?, &root, digest)?;
        say!("Approved {count} command(s) for this clone. Any change needs approval again")?;
    } else {
        let conn = open_db_readonly(&git_common_dir()?)?;
        let rules = rules::load_with_note(conn.as_ref(), &root)?;
        output::report(&show(conn.as_ref(), &root, &rules)?)?;
    }
    Ok(())
}
