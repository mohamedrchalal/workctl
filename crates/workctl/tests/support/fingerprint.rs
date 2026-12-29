//! What a read-only command must leave as it is.

use std::path::Path;

use anyhow::Result;
use rusqlite::Connection;

/// Returns the state of every task and the number of events.
pub fn of(repo: &Path) -> Result<String> {
    let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
    let mut task_stmt = conn.prepare(
        "SELECT id, state, COALESCE(agent, ''), fence_token, COALESCE(lease_expires_at, -1), updated_at
         FROM tasks ORDER BY id",
    )?;
    let tasks: Vec<String> = task_stmt
        .query_map([], |row| {
            Ok(format!(
                "{}:{}:{}:{}:{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let event_count: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
    Ok(format!("{}\nevents={event_count}", tasks.join("\n")))
}
