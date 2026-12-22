//! Claims a task through the CLI and returns the identity that only the claimant receives.

use std::path::Path;

use anyhow::{Context, Result, ensure};

pub fn claim(workctl: &str, dir: &Path, id: &str, agent: &str) -> Result<String> {
    let out = super::command::at(Some(dir), workctl)
        .args(["claim", id, "--agent", agent, "--json"])
        .output()
        .with_context(|| format!("launch claim {id}"))?;
    ensure!(
        out.status.success(),
        "claim {id} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    Ok(doc["claim"]
        .as_str()
        .context("claim --json returned no claim identity")?
        .to_owned())
}
