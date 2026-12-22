//! Looks up a claim identity in a fixture ledger, for suites that are not about identity.
//! A real client only ever receives it from `claim` or `recover --resume`.

use std::path::Path;

use anyhow::{Context, Result};

pub fn of(repo: &Path, id: &str) -> Result<String> {
    let conn = rusqlite::Connection::open(repo.join(".git").join("workctl.db"))?;
    conn.query_row("SELECT claim_token FROM tasks WHERE id = ?1", [id], |row| {
        row.get::<_, Option<String>>(0)
    })?
    .with_context(|| format!("task {id} has no claim identity"))
}
