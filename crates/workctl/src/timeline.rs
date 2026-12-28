//! Read-only append-only event timeline query and deterministic per-agent throughput statistics.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;

use crate::db::{read_ledger, table_exists};
use crate::output;
use crate::readiness::in_read_snapshot;

#[derive(Debug, clap::Args)]
pub struct TimelineArgs {
    /// Show only the events of this task, like `--task`.
    id: Option<String>,
    /// Filter events to a specific task ID.
    #[arg(long, conflicts_with = "id")]
    task: Option<String>,
    /// Filter events to a specific agent name.
    #[arg(long)]
    agent: Option<String>,
    /// Filter events to a specific event type (e.g. `task_claimed`, `task_finished`).
    #[arg(long)]
    event: Option<String>,
    /// Maximum number of most recent matching events to return (must be >= 1).
    #[arg(long)]
    limit: Option<usize>,
    /// Include per-agent throughput and handoff statistics in text output.
    #[arg(long, default_value_t = false)]
    stats: bool,
    /// Emit deterministic machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

/// Filter criteria for querying the authoritative `events` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TimelineFilter {
    pub task_id: Option<String>,
    pub agent: Option<String>,
    pub event_type: Option<String>,
    pub limit: Option<usize>,
}

impl TimelineFilter {
    /// Validates CLI/API filter invariants before querying the database.
    // @spec WCTL-LOG-001
    // @spec WCTL-LOG-002
    pub fn validate(&self) -> Result<()> {
        if self.limit == Some(0) {
            bail!("--limit must be at least 1");
        }
        Ok(())
    }
}

/// One append-only audit event loaded from `events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimelineEvent {
    pub id: i64,
    pub task_id: String,
    pub event_type: String,
    pub agent: Option<String>,
    pub fence_token: Option<i64>,
    pub payload: Value,
    pub created_at: i64,
}

/// Deterministic per-agent throughput and handoff statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentThroughputStats {
    pub agent: String,
    pub total_events: usize,
    pub event_counts: BTreeMap<String, usize>,
    pub tasks_touched: BTreeSet<String>,
    pub tasks_done_owned: usize,
}

/// Deterministic read-only timeline report emitted by `workctl timeline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimelineReport {
    pub filters: TimelineFilter,
    pub total_matching_events: usize,
    pub truncated: bool,
    pub events: Vec<TimelineEvent>,
    pub agent_stats: Vec<AgentThroughputStats>,
}

/// Queries matching audit events and per-agent throughput statistics in one read-only snapshot.
// @spec WCTL-LOG-001
// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
pub fn query_timeline(conn: &Connection, filter: &TimelineFilter) -> Result<TimelineReport> {
    filter.validate()?;
    in_read_snapshot(conn, || {
        if !table_exists(conn, "events")? || !table_exists(conn, "tasks")? {
            bail!("task ledger is uninitialized; initialize it with workctl init");
        }
        let all_events = load_matching_events(conn, filter)?;
        let done_owned = load_done_owned_counts(conn, filter)?;
        let agent_stats =
            compute_agent_stats(&all_events, &done_owned, filter.event_type.is_some());
        let total_matching_events = all_events.len();
        let (events, truncated) = apply_recent_limit(all_events, filter.limit);
        Ok(TimelineReport {
            filters: filter.clone(),
            total_matching_events,
            truncated,
            events,
            agent_stats,
        })
    })
}

// @spec WCTL-LOG-002
fn load_matching_events(conn: &Connection, filter: &TimelineFilter) -> Result<Vec<TimelineEvent>> {
    let mut stmt = conn.prepare(
        "SELECT id, task_id, event_type, agent, fence_token, payload, created_at
         FROM events
         WHERE (?1 IS NULL OR task_id = ?1)
           AND (?2 IS NULL OR agent = ?2)
           AND (?3 IS NULL OR event_type = ?3)
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(
        params![
            filter.task_id.as_deref(),
            filter.agent.as_deref(),
            filter.event_type.as_deref(),
        ],
        |row| {
            let raw_payload: String = row.get(5)?;
            let payload =
                serde_json::from_str::<Value>(&raw_payload).unwrap_or(Value::String(raw_payload));
            Ok(TimelineEvent {
                id: row.get(0)?,
                task_id: row.get(1)?,
                event_type: row.get(2)?,
                agent: row.get(3)?,
                fence_token: row.get(4)?,
                payload,
                created_at: row.get(6)?,
            })
        },
    )?;
    let mut events = Vec::new();
    for row in rows {
        events.push(row?);
    }
    Ok(events)
}

// @spec WCTL-LOG-003
fn load_done_owned_counts(
    conn: &Connection,
    filter: &TimelineFilter,
) -> Result<BTreeMap<String, usize>> {
    let mut stmt = conn.prepare(
        "SELECT agent
         FROM tasks
         WHERE state = 'done'
           AND agent IS NOT NULL
           AND TRIM(agent) != ''
           AND (?1 IS NULL OR id = ?1)
           AND (?2 IS NULL OR agent = ?2)
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(
        params![filter.task_id.as_deref(), filter.agent.as_deref()],
        |row| row.get::<_, String>(0),
    )?;
    let mut counts = BTreeMap::new();
    for row in rows {
        let agent = row?;
        *counts.entry(agent).or_insert(0) += 1;
    }
    Ok(counts)
}

// @spec WCTL-LOG-003
fn compute_agent_stats(
    events: &[TimelineEvent],
    done_owned: &BTreeMap<String, usize>,
    has_event_filter: bool,
) -> Vec<AgentThroughputStats> {
    let mut stats: BTreeMap<String, AgentThroughputStats> = BTreeMap::new();
    for event in events {
        let Some(agent) = non_empty_agent(event.agent.as_deref()) else {
            continue;
        };
        let entry = stats
            .entry(agent.to_owned())
            .or_insert_with(|| AgentThroughputStats {
                agent: agent.to_owned(),
                total_events: 0,
                event_counts: BTreeMap::new(),
                tasks_touched: BTreeSet::new(),
                tasks_done_owned: 0,
            });
        entry.total_events += 1;
        *entry
            .event_counts
            .entry(event.event_type.clone())
            .or_insert(0) += 1;
        entry.tasks_touched.insert(event.task_id.clone());
    }

    for (agent, &done_count) in done_owned {
        if let Some(entry) = stats.get_mut(agent) {
            entry.tasks_done_owned = done_count;
        } else if !has_event_filter {
            stats.insert(
                agent.clone(),
                AgentThroughputStats {
                    agent: agent.clone(),
                    total_events: 0,
                    event_counts: BTreeMap::new(),
                    tasks_touched: BTreeSet::new(),
                    tasks_done_owned: done_count,
                },
            );
        }
    }

    stats.into_values().collect()
}

fn non_empty_agent(raw: Option<&str>) -> Option<&str> {
    raw.filter(|name| !name.trim().is_empty())
}

// @spec WCTL-LOG-002
fn apply_recent_limit(
    mut events: Vec<TimelineEvent>,
    limit: Option<usize>,
) -> (Vec<TimelineEvent>, bool) {
    let Some(max_events) = limit else {
        return (events, false);
    };
    if events.len() <= max_events {
        return (events, false);
    }
    let drop_count = events.len() - max_events;
    let recent = events.split_off(drop_count);
    (recent, true)
}

/// Formats [`TimelineReport`] as deterministic human-readable text.
// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
pub fn format_timeline_text(report: &TimelineReport, include_stats: bool) -> Result<String> {
    let mut out = String::new();
    write_events_section(&mut out, report)?;
    if include_stats {
        write_stats_section(&mut out, &report.agent_stats)?;
    }
    Ok(out)
}

fn write_events_section(out: &mut String, report: &TimelineReport) -> Result<()> {
    if report.events.is_empty() {
        writeln!(out, "No matching events.").context("failed to format empty timeline header")?;
        return Ok(());
    }
    if report.truncated {
        writeln!(
            out,
            "Events (showing {} of {}, newest window):",
            report.events.len(),
            report.total_matching_events
        )
        .context("failed to format truncated timeline header")?;
    } else {
        writeln!(out, "Events ({}):", report.events.len())
            .context("failed to format timeline header")?;
    }
    for event in &report.events {
        let payload =
            serde_json::to_string(&event.payload).context("failed to format event payload JSON")?;
        let fence = event
            .fence_token
            .map_or_else(|| "-".to_owned(), |token| token.to_string());
        writeln!(
            out,
            "  #{} [{}] {} | {} | agent={} | fence={fence} | {payload}",
            event.id,
            event.created_at,
            event.task_id,
            event.event_type,
            event.agent.as_deref().unwrap_or("-"),
        )
        .context("failed to format timeline event row")?;
    }
    Ok(())
}

fn write_stats_section(out: &mut String, stats: &[AgentThroughputStats]) -> Result<()> {
    writeln!(out, "Agent Throughput Stats ({}):", stats.len())
        .context("failed to format throughput stats header")?;
    if stats.is_empty() {
        writeln!(out, "  (none)").context("failed to format empty throughput stats")?;
        return Ok(());
    }
    for item in stats {
        let tasks = if item.tasks_touched.is_empty() {
            "-".to_owned()
        } else {
            item.tasks_touched
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        };
        let breakdown = if item.event_counts.is_empty() {
            "-".to_owned()
        } else {
            item.event_counts
                .iter()
                .map(|(kind, count)| format!("{kind}={count}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        writeln!(
            out,
            "  {} | events={} | tasks_touched={} ({tasks}) | tasks_done_owned={} | breakdown={breakdown}",
            item.agent,
            item.total_events,
            item.tasks_touched.len(),
            item.tasks_done_owned,
        )
        .context("failed to format agent throughput row")?;
    }
    Ok(())
}

/// Formats [`TimelineReport`] as deterministic pretty-printed JSON.
// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
pub fn format_timeline_json(report: &TimelineReport) -> Result<String> {
    let mut rendered =
        serde_json::to_string_pretty(report).context("failed to serialize timeline JSON")?;
    rendered.push('\n');
    Ok(rendered)
}

/// Runs `workctl timeline`.
// @spec WCTL-LOG-001
// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
pub fn run(args: &TimelineArgs) -> Result<()> {
    let filter = TimelineFilter {
        task_id: args.id.as_ref().or(args.task.as_ref()).cloned(),
        agent: args.agent.clone(),
        event_type: args.event.clone(),
        limit: args.limit,
    };
    filter.validate()?;
    let conn = read_ledger()?;
    let report = query_timeline(&conn, &filter)?;
    let rendered = if args.json {
        format_timeline_json(&report)?
    } else {
        format_timeline_text(&report, args.stats)?
    };
    output::report(&rendered)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, init_schema};
    use rusqlite::params;

    fn open_test_db() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        Ok(conn)
    }

    fn seed_task(conn: &mut Connection, id: &str) -> Result<()> {
        add_task(
            conn,
            &NewTaskSpec {
                id: id.to_owned(),
                segment: "workctl".to_owned(),
                title: format!("Task {id}"),
                scope_paths: vec![format!("crates/{id}/**")],
                depends_on: Vec::new(),
                allow_hotspot: false,
            },
        )
    }

    fn insert_event(
        conn: &Connection,
        task_id: &str,
        event_type: &str,
        agent: Option<&str>,
        fence_token: Option<i64>,
        payload: &str,
        created_at: i64,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO events (task_id, event_type, agent, fence_token, payload, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![task_id, event_type, agent, fence_token, payload, created_at],
        )?;
        Ok(())
    }

    // @spec WCTL-LOG-001
    #[test]
    fn rejects_zero_limit_and_uninitialized_db() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let err = query_timeline(
            &conn,
            &TimelineFilter {
                limit: Some(0),
                ..TimelineFilter::default()
            },
        )
        .err()
        .context("expected error for --limit 0")?;
        assert!(err.to_string().contains("--limit must be at least 1"));

        let uninit_err = query_timeline(&conn, &TimelineFilter::default())
            .err()
            .context("expected error for uninitialized db")?;
        assert!(uninit_err.to_string().contains("workctl init"));
        Ok(())
    }

    fn seed_multi_agent_ledger(conn: &mut Connection) -> Result<()> {
        seed_task(conn, "T-1")?;
        seed_task(conn, "T-2")?;
        insert_event(
            conn,
            "T-1",
            "task_claimed",
            Some("alpha"),
            Some(1),
            r#"{"z":1,"a":2}"#,
            100,
        )?;
        insert_event(
            conn,
            "T-1",
            "task_finished",
            Some("alpha"),
            Some(1),
            r#"{"summary":"ok"}"#,
            110,
        )?;
        insert_event(
            conn,
            "T-1",
            "integration_published",
            Some("integrator"),
            Some(1),
            "non-json legacy",
            120,
        )?;
        insert_event(
            conn,
            "T-2",
            "task_claimed",
            Some("alpha"),
            Some(1),
            r#"{"branch":"task/t-2"}"#,
            130,
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'done', agent = 'alpha' WHERE id = 'T-1'",
            [],
        )?;
        Ok(())
    }

    // @spec WCTL-LOG-002
    // @spec WCTL-LOG-003
    #[test]
    fn filters_limits_chronologically_and_computes_stats_across_full_match() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_multi_agent_ledger(&mut conn)?;

        let report = query_timeline(
            &conn,
            &TimelineFilter {
                agent: Some("alpha".to_owned()),
                limit: Some(2),
                ..TimelineFilter::default()
            },
        )?;
        assert_eq!(report.total_matching_events, 3);
        assert!(report.truncated);
        assert_eq!(report.events.len(), 2);
        assert_eq!(report.events[0].event_type, "task_finished");
        assert_eq!(report.events[1].event_type, "task_claimed");
        assert!(report.events[0].id < report.events[1].id);

        assert_eq!(report.agent_stats.len(), 1);
        let alpha = &report.agent_stats[0];
        assert_eq!(alpha.agent, "alpha");
        assert_eq!(alpha.total_events, 3);
        assert_eq!(alpha.event_counts.get("task_claimed"), Some(&2));
        assert_eq!(alpha.event_counts.get("task_finished"), Some(&1));
        assert_eq!(
            alpha.tasks_touched,
            BTreeSet::from(["T-1".to_owned(), "T-2".to_owned()])
        );
        assert_eq!(alpha.tasks_done_owned, 1);
        Ok(())
    }

    // @spec WCTL-LOG-002
    // @spec WCTL-LOG-003
    #[test]
    fn preserves_legacy_non_json_payload_and_separates_integrator_ownership() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_multi_agent_ledger(&mut conn)?;

        let full = query_timeline(&conn, &TimelineFilter::default())?;
        assert!(!full.truncated);
        assert_eq!(full.agent_stats.len(), 2);
        assert_eq!(full.agent_stats[0].agent, "alpha");
        assert_eq!(full.agent_stats[1].agent, "integrator");
        assert_eq!(full.agent_stats[1].tasks_done_owned, 0);
        assert_eq!(
            full.agent_stats[1].tasks_touched,
            BTreeSet::from(["T-1".to_owned()])
        );
        let legacy = full
            .events
            .iter()
            .find(|ev| ev.event_type == "integration_published")
            .context("missing integration_published event")?;
        assert_eq!(legacy.payload, Value::String("non-json legacy".to_owned()));
        Ok(())
    }

    // @spec WCTL-LOG-003
    #[test]
    fn reopen_handoff_credits_tasks_done_owned_only_to_final_owner() -> Result<()> {
        let mut conn = open_test_db()?;
        seed_task(&mut conn, "T-H")?;
        insert_event(
            &conn,
            "T-H",
            "task_claimed",
            Some("alpha"),
            Some(1),
            "{}",
            200,
        )?;
        insert_event(
            &conn,
            "T-H",
            "task_reopened",
            Some("alpha"),
            Some(1),
            "{}",
            210,
        )?;
        insert_event(
            &conn,
            "T-H",
            "task_claimed",
            Some("beta"),
            Some(2),
            "{}",
            220,
        )?;
        insert_event(
            &conn,
            "T-H",
            "task_finished",
            Some("beta"),
            Some(2),
            "{}",
            230,
        )?;
        conn.execute(
            "UPDATE tasks SET state = 'done', agent = 'beta' WHERE id = 'T-H'",
            [],
        )?;

        let report = query_timeline(&conn, &TimelineFilter::default())?;
        assert_eq!(report.agent_stats.len(), 2);
        assert_eq!(report.agent_stats[0].agent, "alpha");
        assert_eq!(report.agent_stats[0].tasks_done_owned, 0);
        assert_eq!(report.agent_stats[1].agent, "beta");
        assert_eq!(report.agent_stats[1].tasks_done_owned, 1);

        let text = format_timeline_text(&report, true)?;
        assert!(text.contains("Agent Throughput Stats (2):"));
        assert!(text.contains("beta | events=2 | tasks_touched=1 (T-H) | tasks_done_owned=1"));
        Ok(())
    }
}
