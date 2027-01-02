//! Read-only compact dashboard of the shared multi-agent queue.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use crate::checkout::{Observations, observe};
use crate::db::{TaskRecord, list_tasks, now_epoch_secs, read_ledger};
use crate::git::repo_root;
use crate::output;
use crate::readiness::{
    OpenIntegrationLease, ReadinessBlocker, ReadinessWarning, TaskReadiness, awaiting_review,
    count_blocked_ready, evaluate_all, in_read_snapshot, is_active_task_claim,
    load_open_integration_leases,
};
use crate::trust;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct StateCounts {
    ready: usize,
    claimed: usize,
    in_review: usize,
    done: usize,
    blocked: usize,
}

impl StateCounts {
    fn total(self) -> Result<usize> {
        self.ready
            .checked_add(self.claimed)
            .and_then(|count| count.checked_add(self.in_review))
            .and_then(|count| count.checked_add(self.done))
            .and_then(|count| count.checked_add(self.blocked))
            .context("task count overflow")
    }
}

/// Runs `workctl summary`.
pub fn run() -> Result<()> {
    output::report(&render(&read_ledger()?, &repo_root()?)?)
}

/// Renders the compact multi-agent dashboard for the open queue.
// @spec WCTL-SUM-001, WCTL-READY-001, WCTL-READY-004, WCTL-REC-002, WCTL-TRUST-001
fn render(conn: &Connection, cwd: &Path) -> Result<String> {
    let now = now_epoch_secs()?;
    let mut out = render_with(conn, now, |tasks| observe(cwd, conn, tasks, now))?;
    if let Some(problem) = trust::unapproved(conn, cwd) {
        writeln!(out, "checks | {problem}")?;
    }
    Ok(out)
}

#[cfg(test)]
fn render_at(conn: &Connection, now: i64) -> Result<String> {
    render_with(conn, now, |_| Observations::new())
}

fn render_with(
    conn: &Connection,
    now: i64,
    observe: impl FnOnce(&[TaskRecord]) -> Observations,
) -> Result<String> {
    let (tasks, open_integrations) = in_read_snapshot(conn, || {
        Ok((list_tasks(conn)?, load_open_integration_leases(conn)?))
    })?;
    let counts = count_states(&tasks)?;
    let leases = format_active_leases(&tasks, now)?;
    let integrations = format_open_integrations(&open_integrations, now)?;
    let evaluated = evaluate_all(&tasks, &open_integrations, &observe(&tasks), now);
    let queue = format_ready_queue(&evaluated);
    let recover = format_recovery(&evaluated);
    let mut out = assemble(&counts, &leases, &integrations, &queue, &recover)?;
    for task in awaiting_review(&evaluated) {
        writeln!(
            out,
            "review | {} | WAITING | segment={} | {}",
            task.id, task.segment, task.title
        )?;
    }
    // @spec WCTL-SUM-001, WCTL-HAND-005
    for task in tasks.iter().filter(|task| task.state == "blocked") {
        writeln!(
            out,
            "waiting | {} | agent={} | {}",
            task.id,
            output::visible(task.agent.as_deref().unwrap_or("-")),
            output::visible(task.summary.as_deref().unwrap_or("no reason recorded"))
        )?;
    }
    let blocked = count_blocked_ready(&evaluated);
    if blocked > 0 {
        writeln!(
            out,
            "blocked | {blocked} of {} ready cannot be claimed now | workctl ready --all",
            counts.ready
        )?;
    }
    if let Some(reason) = config_problem(&evaluated) {
        writeln!(out, "config | {reason}")?;
    }
    for warning in format_warnings(&evaluated) {
        writeln!(out, "warn | {warning}")?;
    }
    Ok(out)
}

// @spec WCTL-SUM-001, WCTL-READY-004
fn format_warnings(evaluated: &[TaskReadiness]) -> Vec<String> {
    evaluated
        .iter()
        .flat_map(|eval| eval.warnings.iter().map(move |warning| (eval, warning)))
        .map(|(eval, warning)| {
            let ReadinessWarning::InReviewOverlap {
                task_id, overlaps, ..
            } = warning;
            let pairs: Vec<String> = overlaps
                .iter()
                .map(|pair| format!("{} ~ {}", pair.task_scope, pair.conflicting_scope))
                .collect();
            format!(
                "{} | in_review_overlap | task={task_id} | {}",
                eval.id,
                pairs.join(", ")
            )
        })
        .collect()
}

/// Returns why the configuration blocks new claims. Every affected task reports the same file.
// @spec WCTL-CFG-009
fn config_problem(evaluated: &[TaskReadiness]) -> Option<&str> {
    evaluated
        .iter()
        .flat_map(|eval| &eval.blockers)
        .find_map(|blocker| match blocker {
            ReadinessBlocker::Config { detail, .. } => Some(detail.as_str()),
            _ => None,
        })
}

fn count_states(tasks: &[TaskRecord]) -> Result<StateCounts> {
    let mut counts = StateCounts::default();
    for task in tasks {
        add_state(&mut counts, &task.state)?;
    }
    Ok(counts)
}

fn add_state(counts: &mut StateCounts, state: &str) -> Result<()> {
    match state {
        "ready" => bump(&mut counts.ready)?,
        "claimed" => bump(&mut counts.claimed)?,
        "in_review" => bump(&mut counts.in_review)?,
        "done" => bump(&mut counts.done)?,
        "blocked" => bump(&mut counts.blocked)?,
        other => bail!("unknown task state `{other}`"),
    }
    Ok(())
}

fn bump(slot: &mut usize) -> Result<()> {
    let next = slot.checked_add(1).context("task count overflow")?;
    *slot = next;
    Ok(())
}

fn format_active_leases(tasks: &[TaskRecord], now: i64) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for task in tasks {
        if let Some(line) = format_one_lease(task, now)? {
            lines.push(line);
        }
    }
    Ok(lines)
}

fn format_one_lease(task: &TaskRecord, now: i64) -> Result<Option<String>> {
    let Some(expires_at) = active_expiry(task, now) else {
        return Ok(None);
    };
    let ttl = expires_at.checked_sub(now).context("lease ttl overflow")?;
    let id = &task.id;
    let agent = task.agent.as_deref().unwrap_or("-");
    let fence = task.fence_token;
    let branch = task.branch.as_deref().unwrap_or("-");
    let worktree = task.worktree_path.as_deref().unwrap_or("-");
    Ok(Some(format!(
        "{id} | agent={agent} | fence={fence} | ttl={ttl}s | branch={branch} | worktree={worktree}"
    )))
}

fn active_expiry(task: &TaskRecord, now: i64) -> Option<i64> {
    if !is_active_task_claim(task, now) {
        return None;
    }
    task.lease_expires_at
}

fn format_open_integrations(open: &[OpenIntegrationLease], now: i64) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for row in open {
        lines.push(format_integration(row, now)?);
    }
    Ok(lines)
}

fn format_integration(row: &OpenIntegrationLease, now: i64) -> Result<String> {
    let ttl = ttl_label(row.expires_at, now)?;
    let task_id = &row.task_id;
    let agent = &row.agent;
    let fence = row.fence;
    let phase = &row.phase;
    Ok(format!(
        "{task_id} | agent={agent} | fence={fence} | phase={phase} | ttl={ttl}"
    ))
}

fn ttl_label(expires_at: i64, now: i64) -> Result<String> {
    if expires_at <= now {
        return Ok("EXPIRED".to_owned());
    }
    let ttl = expires_at
        .checked_sub(now)
        .context("integration ttl overflow")?;
    Ok(format!("{ttl}s"))
}

fn format_ready_queue(evaluated: &[TaskReadiness]) -> Vec<String> {
    evaluated
        .iter()
        .filter(|eval| eval.claimable)
        .map(format_ready)
        .collect()
}

fn format_recovery(evaluated: &[TaskReadiness]) -> Vec<String> {
    evaluated
        .iter()
        .flat_map(|eval| {
            eval.blockers.iter().filter_map(move |blocker| {
                let ReadinessBlocker::Recovery { code, changes, .. } = blocker else {
                    return None;
                };
                Some(format!(
                    "{} | {code} | agent={} | fence={} | staged={} | unstaged={} | untracked={} | unmerged={}",
                    eval.id,
                    eval.agent.as_deref().unwrap_or("-"),
                    eval.fence_token,
                    changes.staged,
                    changes.unstaged,
                    changes.untracked,
                    changes.unmerged
                ))
            })
        })
        .collect()
}

fn format_ready(eval: &TaskReadiness) -> String {
    let id = &eval.id;
    let tag = if eval.expired {
        "EXPIRED-RECLAIMABLE"
    } else {
        "READY"
    };
    let segment = &eval.segment;
    let title = &eval.title;
    format!("{id} | {tag} | segment={segment} | {title}")
}

fn assemble(
    counts: &StateCounts,
    leases: &[String],
    integrations: &[String],
    queue: &[String],
    recover: &[String],
) -> Result<String> {
    let mut out = String::new();
    let total = counts.total()?;
    writeln!(
        out,
        "states | ready={} | claimed={} | in_review={} | done={} | blocked={} | total={total}",
        counts.ready, counts.claimed, counts.in_review, counts.done, counts.blocked
    )
    .context("failed to format state counts")?;
    write_section(&mut out, "lease", leases)?;
    write_section(&mut out, "integrate", integrations)?;
    write_section(&mut out, "queue", queue)?;
    write_section(&mut out, "recover", recover)?;
    Ok(out)
}

fn write_section(out: &mut String, prefix: &str, rows: &[String]) -> Result<()> {
    if rows.is_empty() {
        writeln!(out, "{prefix} | (none)")
            .context("failed to format an empty dashboard section")?;
        return Ok(());
    }
    for row in rows {
        writeln!(out, "{prefix} | {row}").context("failed to format a dashboard row")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, init_schema, table_exists};
    use crate::integration;
    use rusqlite::params;

    const NOW: i64 = 1_700_000_000;

    fn open_test_db() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        Ok(conn)
    }

    fn add(conn: &mut Connection, id: &str, scope: &str, depends: &[&str]) -> Result<()> {
        add_task(
            conn,
            &NewTaskSpec {
                id: id.to_owned(),
                segment: "workctl".to_owned(),
                title: format!("Title {id}"),
                scope_paths: vec![scope.to_owned()],
                depends_on: depends.iter().copied().map(str::to_owned).collect(),
                allow_hotspot: false,
            },
        )
    }

    fn set_state(conn: &Connection, id: &str, state: &str) -> Result<()> {
        let changed = conn.execute(
            "UPDATE tasks SET state = ?1 WHERE id = ?2",
            params![state, id],
        )?;
        anyhow::ensure!(changed == 1, "missing task {id}");
        Ok(())
    }

    struct LeaseSeed<'a> {
        id: &'a str,
        agent: &'a str,
        fence: i64,
        expires_at: i64,
        branch: &'a str,
        worktree: &'a str,
    }

    fn claim_row(conn: &Connection, seed: &LeaseSeed<'_>) -> Result<()> {
        let changed = conn.execute(
            "UPDATE tasks
             SET state = 'claimed', agent = ?1, fence_token = ?2, lease_expires_at = ?3,
                 branch = ?4, worktree_path = ?5
             WHERE id = ?6",
            params![
                seed.agent,
                seed.fence,
                seed.expires_at,
                seed.branch,
                seed.worktree,
                seed.id
            ],
        )?;
        anyhow::ensure!(changed == 1, "missing task {}", seed.id);
        Ok(())
    }

    struct IntegrationSeed<'a> {
        id: &'a str,
        agent: &'a str,
        fence: i64,
        phase: &'a str,
        expires_at: i64,
    }

    fn insert_integration(conn: &Connection, seed: &IntegrationSeed<'_>) -> Result<()> {
        conn.execute(
            "INSERT INTO integration_leases (
                task_id, agent, fence, task_fence, source_branch, source_oid,
                base_oid, candidate_oid, expires_at, phase, attempt
             ) VALUES (?1, ?2, ?3, 1, ?4, 'src', 'base', 'cand', ?5, ?6, 0)",
            params![
                seed.id,
                seed.agent,
                seed.fence,
                format!("task/{}", seed.id.to_lowercase()),
                seed.expires_at,
                seed.phase
            ],
        )?;
        Ok(())
    }

    fn queue_fingerprint(conn: &Connection) -> Result<String> {
        let tasks = fingerprint_tasks(conn)?;
        let events: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))?;
        let leases = fingerprint_leases(conn)?;
        Ok(format!("{tasks}\n{events}\n{leases}"))
    }

    fn fingerprint_tasks(conn: &Connection) -> Result<String> {
        let mut stmt = conn.prepare(
            "SELECT id, state, COALESCE(agent, ''), fence_token,
                    COALESCE(lease_expires_at, -1), updated_at
             FROM tasks ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(format!(
                "{}:{}:{}:{}:{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut tasks = Vec::new();
        for row in rows {
            tasks.push(row?);
        }
        Ok(tasks.join("\n"))
    }

    fn fingerprint_leases(conn: &Connection) -> Result<String> {
        if !table_exists(conn, "integration_leases")? {
            return Ok(String::new());
        }
        let mut stmt = conn.prepare(
            "SELECT task_id, agent, fence, phase, expires_at
             FROM integration_leases ORDER BY task_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(format!(
                "{}:{}:{}:{}:{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut leases = Vec::new();
        for row in rows {
            leases.push(row?);
        }
        Ok(leases.join("\n"))
    }

    // @spec WCTL-SUM-001
    #[test]
    fn empty_queue_prints_zero_counts_and_empty_sections() -> Result<()> {
        let conn = open_test_db()?;
        let rendered = render_at(&conn, NOW)?;
        assert_eq!(
            rendered,
            "\
states | ready=0 | claimed=0 | in_review=0 | done=0 | blocked=0 | total=0
lease | (none)
integrate | (none)
queue | (none)
recover | (none)
"
        );
        Ok(())
    }

    // @spec WCTL-SUM-001
    #[test]
    fn missing_integration_table_leaves_that_section_empty() -> Result<()> {
        let mut conn = open_test_db()?;
        add(&mut conn, "T-01", "crates/t01/**", &[])?;
        let rendered = render_at(&conn, NOW)?;
        assert!(rendered.contains("integrate | (none)\n"), "{rendered}");
        assert!(
            rendered.contains("queue | T-01 | READY | segment=workctl | Title T-01\n"),
            "{rendered}"
        );
        Ok(())
    }

    // @spec WCTL-SUM-001
    #[test]
    fn missing_lease_fields_render_as_dashes() -> Result<()> {
        let mut conn = open_test_db()?;
        add(&mut conn, "T-01", "crates/one/**", &[])?;
        let changed = conn.execute(
            "UPDATE tasks
             SET state = 'claimed', fence_token = 2, lease_expires_at = ?1
             WHERE id = 'T-01'",
            params![NOW + 15],
        )?;
        anyhow::ensure!(changed == 1, "missing task T-01");
        let rendered = render_at(&conn, NOW)?;
        assert!(
            rendered
                .contains("lease | T-01 | agent=- | fence=2 | ttl=15s | branch=- | worktree=-\n"),
            "{rendered}"
        );
        Ok(())
    }

    // @spec WCTL-SUM-001
    #[test]
    fn expiry_at_the_current_second_is_not_an_active_lease() -> Result<()> {
        let mut conn = open_test_db()?;
        integration::init_schema(&conn)?;
        add(&mut conn, "T-01", "crates/one/**", &[])?;
        claim_row(
            &conn,
            &LeaseSeed {
                id: "T-01",
                agent: "ada",
                fence: 1,
                expires_at: NOW,
                branch: "task/t-01",
                worktree: "wt",
            },
        )?;
        insert_integration(
            &conn,
            &IntegrationSeed {
                id: "T-01",
                agent: "ada",
                fence: 1,
                phase: "verified",
                expires_at: NOW,
            },
        )?;
        let rendered = render_at(&conn, NOW)?;
        assert!(rendered.contains("lease | (none)\n"), "{rendered}");
        assert!(
            rendered.contains(
                "integrate | T-01 | agent=ada | fence=1 | phase=verified | ttl=EXPIRED\n"
            ),
            "{rendered}"
        );
        assert!(
            rendered
                .contains("queue | T-01 | EXPIRED-RECLAIMABLE | segment=workctl | Title T-01\n"),
            "{rendered}"
        );
        Ok(())
    }

    // @spec WCTL-SUM-001
    #[test]
    fn dashboard_separates_counts_active_leases_open_reviews_and_the_ready_queue() -> Result<()> {
        let mut conn = open_test_db()?;
        integration::init_schema(&conn)?;
        seed_queue(&mut conn)?;
        let before = queue_fingerprint(&conn)?;
        let rendered = render_at(&conn, NOW)?;
        let again = render_at(&conn, NOW)?;
        assert_eq!(rendered, again);
        assert_eq!(queue_fingerprint(&conn)?, before);
        assert_eq!(
            rendered,
            "\
states | ready=3 | claimed=3 | in_review=5 | done=1 | blocked=1 | total=13
lease | T-02 | agent=builder | fence=4 | ttl=3600s | branch=task/t-02 | worktree=C:/wt/wt-t-02
integrate | T-04 | agent=alice | fence=2 | phase=verified | ttl=400s
integrate | T-08 | agent=bob | fence=1 | phase=claimed | ttl=EXPIRED
integrate | T-10 | agent=cara | fence=7 | phase=checking | ttl=1800s
queue | T-01 | READY | segment=workctl | Title T-01
queue | T-03 | EXPIRED-RECLAIMABLE | segment=workctl | Title T-03
recover | (none)
review | T-08 | WAITING | segment=workctl | Title T-08
review | T-11 | WAITING | segment=workctl | Title T-11
review | T-14 | WAITING | segment=workctl | Title T-14
waiting | T-06 | agent=- | no reason recorded
blocked | 2 of 3 ready cannot be claimed now | workctl ready --all
"
        );
        Ok(())
    }

    fn seed_queue(conn: &mut Connection) -> Result<()> {
        add(conn, "T-01", "crates/t01/**", &["T-05"])?;
        add(conn, "T-02", "crates/shared/**", &[])?;
        add(conn, "T-03", "crates/t03/**", &[])?;
        add(conn, "T-04", "crates/t04/**", &[])?;
        add(conn, "T-05", "crates/t05/**", &[])?;
        add(conn, "T-06", "crates/t06/**", &[])?;
        add(conn, "T-07", "crates/t07/**", &["T-06"])?;
        add(conn, "T-08", "crates/t08/**", &[])?;
        add(conn, "T-09", "crates/shared/**", &[])?;
        add(conn, "T-10", "crates/t10/**", &[])?;
        add(conn, "T-11", "crates/t11/**", &[])?;
        add(conn, "T-12", "crates/shared/**", &[])?;
        add(conn, "T-14", "crates/t14/**", &[])?;
        claim_row(
            conn,
            &LeaseSeed {
                id: "T-02",
                agent: "builder",
                fence: 4,
                expires_at: NOW + 3600,
                branch: "task/t-02",
                worktree: "C:/wt/wt-t-02",
            },
        )?;
        claim_row(
            conn,
            &LeaseSeed {
                id: "T-03",
                agent: "worker",
                fence: 1,
                expires_at: NOW - 3600,
                branch: "task/t-03",
                worktree: "C:/wt/wt-t-03",
            },
        )?;
        claim_row(
            conn,
            &LeaseSeed {
                id: "T-09",
                agent: "worker",
                fence: 1,
                expires_at: NOW - 10,
                branch: "task/t-09",
                worktree: "C:/wt/wt-t-09",
            },
        )?;
        for (id, state) in [
            ("T-04", "in_review"),
            ("T-05", "done"),
            ("T-06", "blocked"),
            ("T-08", "in_review"),
            ("T-10", "in_review"),
            ("T-11", "in_review"),
            ("T-14", "in_review"),
        ] {
            set_state(conn, id, state)?;
        }
        for seed in [
            IntegrationSeed {
                id: "T-04",
                agent: "alice",
                fence: 2,
                phase: "verified",
                expires_at: NOW + 400,
            },
            IntegrationSeed {
                id: "T-08",
                agent: "bob",
                fence: 1,
                phase: "claimed",
                expires_at: NOW - 1000,
            },
            IntegrationSeed {
                id: "T-10",
                agent: "cara",
                fence: 7,
                phase: "checking",
                expires_at: NOW + 1800,
            },
            IntegrationSeed {
                id: "T-11",
                agent: "dan",
                fence: 3,
                phase: "released",
                expires_at: NOW + 10,
            },
            IntegrationSeed {
                id: "T-14",
                agent: "eve",
                fence: 4,
                phase: "published",
                expires_at: NOW + 10,
            },
        ] {
            insert_integration(conn, &seed)?;
        }
        // The reviews are about these submissions, which have the first fence.
        conn.execute(
            "UPDATE tasks SET fence_token = 1 WHERE state = 'in_review'",
            [],
        )?;
        Ok(())
    }
}
