//! The caller's proof that it holds a review.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};

use crate::db::new_claim_secret;

/// Issues the identity of a review, `r<fence>-` and 128 random bits.
// @spec WCTL-INT-008
pub fn issue(conn: &Connection, fence: i64) -> Result<String> {
    Ok(format!("r{fence}-{}", new_claim_secret(conn)?))
}

/// Returns `true` if `identity` was issued for the review with this fence. An older version that
/// claims a review again leaves the identity and the notes of the earlier review in the row.
// @spec WCTL-INT-009
pub fn belongs_to(identity: &str, fence: i64) -> bool {
    identity.starts_with(&format!("r{fence}-"))
}

#[derive(Debug, clap::Args)]
pub struct ReviewArg {
    /// Review identity printed when you claimed the review.
    #[arg(
        long,
        value_name = "IDENTITY",
        env = "WORKCTL_REVIEW",
        hide_env_values = true
    )]
    pub review: Option<String>,
}

impl ReviewArg {
    /// Compares the identity with the one stored for the review of `id`. Returns `false` if that
    /// review has none, because an older version claimed it.
    // @spec WCTL-INT-008, WCTL-INT-009
    pub fn check(&self, conn: &Connection, id: &str) -> Result<bool> {
        let stored: Option<String> = conn
            .query_row(
                // A review that an older version claimed over a newer one keeps a token with an
                // earlier fence. It proves nothing about the current holder.
                "SELECT review_token FROM integration_leases
                 WHERE task_id = ?1 AND review_token LIKE 'r' || fence || '-%'",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let Some(stored) = stored else {
            return Ok(false);
        };
        let given = self
            .review
            .as_deref()
            .map(str::trim)
            .filter(|given| !given.is_empty())
            .context(
                "this command needs your review identity; pass --review or set WORKCTL_REVIEW to the value printed when you claimed the review",
            )?;
        ensure!(
            given == stored,
            "this review identity does not belong to the current review of `{id}`"
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, integration};

    fn arg(review: Option<&str>) -> ReviewArg {
        ReviewArg {
            review: review.map(str::to_owned),
        }
    }

    // @spec WCTL-INT-008, WCTL-INT-009
    #[test]
    fn only_a_stored_identity_is_compared() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        db::init_schema(&conn)?;
        integration::init_schema(&conn)?;
        assert!(!arg(None).check(&conn, "T-1")?);
        conn.execute_batch(
            "INSERT INTO tasks (id, segment, title, state, scope_paths, depends_on, created_at, updated_at)
             VALUES ('T-1', 's', 't', 'in_review', '[]', '[]', 1, 1);
             INSERT INTO integration_leases
             (task_id, agent, fence, task_fence, source_branch, source_oid, base_oid, candidate_oid, expires_at, phase, attempt)
             VALUES ('T-1', 'rita', 1, 1, 'task/t-1', 'a', 'b', 'c', 9, 'claimed', 0);",
        )?;
        assert!(!arg(Some("anything")).check(&conn, "T-1")?);
        conn.execute("UPDATE integration_leases SET review_token = 'r1-ab'", [])?;
        assert!(arg(Some(" r1-ab ")).check(&conn, "T-1")?);
        for wrong in [None, Some(""), Some("r1-ac"), Some("r2-ab")] {
            assert!(arg(wrong).check(&conn, "T-1").is_err(), "{wrong:?}");
        }
        // An older version claimed the review again and left the earlier identity in the row.
        for fence in [2, 11] {
            conn.execute("UPDATE integration_leases SET fence = ?1", [fence])?;
            assert!(!arg(Some("r1-ab")).check(&conn, "T-1")?, "{fence}");
        }
        conn.execute(
            "UPDATE integration_leases SET fence = 1, review_token = 'r11-ab'",
            [],
        )?;
        assert!(!arg(Some("r11-ab")).check(&conn, "T-1")?);
        Ok(())
    }
}
