//! `workctl version`, which other programs can read.

use anyhow::Result;
use serde_json::json;

use crate::db::LEDGER_FORMAT;
use crate::output::say;

#[derive(Debug, clap::Args)]
pub struct VersionArgs {
    /// Emit machine-readable JSON output, with the ledger format that this copy writes.
    #[arg(long, default_value_t = false)]
    json: bool,
}

/// Runs `workctl version`. Needs no repository, because an updater asks a copy that it has just
/// downloaded.
// @spec WCTL-VER-001
pub fn run(args: &VersionArgs) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    if args.json {
        let doc = json!({"version": version, "ledger_format": LEDGER_FORMAT});
        say!("{}", serde_json::to_string_pretty(&doc)?)
    } else {
        say!("workctl {version}")
    }
}
