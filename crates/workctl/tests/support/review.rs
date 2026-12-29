//! Supplies the review identity that a reviewer would copy from `integrate claim`, for suites that
//! are not about identity.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// Sets `WORKCTL_REVIEW` if `args` is an `integrate` command that acts on a claimed review, and the
/// review has an identity.
pub fn lend(command: &mut Command, dir: &Path, args: &[&str]) -> Result<()> {
    let [
        "integrate",
        "heartbeat" | "release" | "verify" | "publish",
        id,
        ..,
    ] = args
    else {
        return Ok(());
    };
    let ledger = rusqlite::Connection::open(git_dir(dir)?.join("workctl.db"))?;
    // A ledger from an older version has no such column, and its reviews have no identity.
    let stored = ledger.query_row(
        "SELECT review_token FROM integration_leases WHERE task_id = ?1",
        [id],
        |row| row.get::<_, Option<String>>(0),
    );
    if let Ok(Some(identity)) = stored {
        command.env("WORKCTL_REVIEW", identity);
    }
    Ok(())
}

/// Finds the shared Git directory from a primary checkout or a linked worktree.
fn git_dir(checkout: &Path) -> Result<PathBuf> {
    let place = checkout.join(".git");
    if place.is_dir() {
        return Ok(place);
    }
    let link = fs::read_to_string(&place)?;
    link.trim()
        .strip_prefix("gitdir: ")
        .and_then(|own| Path::new(own).ancestors().nth(2))
        .map(Path::to_path_buf)
        .with_context(|| format!("{} is not a checkout", checkout.display()))
}
