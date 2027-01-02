use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{DashboardContext, data, server};
use crate::db;

const NOW: i64 = 20_000;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        for file in [
            "workctl.db",
            "workctl.db-wal",
            "workctl.db-shm",
            "workctl-build.lock",
        ] {
            if let Err(error) = std::fs::remove_file(self.0.join(file))
                && error.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("dashboard fixture cleanup of {file} failed: {error}");
            }
        }
        if let Err(error) = std::fs::remove_dir(&self.0) {
            eprintln!("dashboard fixture directory cleanup failed: {error}");
        }
    }
}

fn context() -> Result<(Fixture, DashboardContext)> {
    context_in(&std::env::temp_dir())
}

// @spec WCTL-DASH-005
fn context_in(parent: &Path) -> Result<(Fixture, DashboardContext)> {
    for slot in 0..=u32::MAX {
        let root = parent.join(format!("workctl-dashboard-{}-{slot}", std::process::id()));
        if let Err(error) = std::fs::create_dir(&root) {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(error.into());
        }
        let context = DashboardContext {
            common_dir: root.clone(),
            repository: root.clone(),
        };
        return Ok((Fixture(root), context));
    }
    anyhow::bail!("dashboard fixture slots exhausted")
}

// @spec WCTL-DASH-005
#[test]
fn dashboard_fixtures_skip_existing_ledgers_and_release_only_their_own_files() -> Result<()> {
    let (_outer, parent) = context()?;
    let (first, one) = context_in(&parent.common_dir)?;
    let sentinel = one.common_dir.join("workctl.db");
    crate::git::write_text_file(&sentinel, "previous process")?;
    let (second, two) = context_in(&parent.common_dir)?;
    assert_ne!(one.common_dir, two.common_dir);
    assert!(!two.common_dir.join("workctl.db").try_exists()?);
    let conn = db::open_db(&two.common_dir)?;
    db::init_schema(&conn)?;
    drop(conn);
    drop(second);
    assert!(!two.common_dir.try_exists()?);
    assert_eq!(crate::git::read_text_file(&sentinel)?, "previous process");
    assert!(context_in(&sentinel).is_err());
    drop(first);
    assert!(!one.common_dir.try_exists()?);
    Ok(())
}

fn seed(
    conn: &Connection,
    id: &str,
    state: &str,
    scope: &str,
    deps: &[&str],
    expiry: Option<i64>,
) -> Result<()> {
    conn.execute("INSERT INTO tasks (id,segment,title,state,scope_paths,depends_on,agent,fence_token,lease_expires_at,created_at,updated_at) VALUES (?1,'canon',?2,?3,?4,?5,'real-agent',3,?6,10,10)",
        params![id,format!("Title {id}"),state,serde_json::to_string(&[scope])?,serde_json::to_string(deps)?,expiry])?;
    Ok(())
}

fn task<'a>(state: &'a Value, id: &str) -> Result<&'a Value> {
    state["tasks"]
        .as_array()
        .context("missing tasks")?
        .iter()
        .find(|t| t["id"] == id)
        .context("missing task")
}

// @spec WCTL-HAND-005
#[test]
fn a_blocked_task_keeps_its_reason_even_with_another_blocker() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    db::init_schema(&conn)?;
    seed(&conn, "held", "blocked", "demo/**", &["missing"], None)?;
    conn.execute("UPDATE tasks SET summary='waiting for a date'", [])?;
    let state = data::state_at(&conn, NOW)?;
    let held = task(&state, "held")?;
    assert_eq!(held["summary"], "waiting for a date");
    assert_eq!(held["agent"], "real-agent");
    assert_eq!(held["blockers"][0]["kind"], "dependency");
    Ok(())
}

fn local() -> Result<SocketAddr> {
    Ok("127.0.0.1:43199".parse()?)
}

fn request(
    context: &DashboardContext,
    method: &str,
    target: &str,
    host: &str,
    origin: Option<&str>,
) -> Result<server::Response> {
    Ok(server::dispatch(
        method,
        target,
        host,
        origin,
        local()?,
        context,
    ))
}

// @spec WCTL-DASH-001
#[test]
fn dashboard_claimability_matches_the_authoritative_queue_rules() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    db::init_schema(&conn)?;
    seed(&conn, "done", "done", "done/**", &[], None)?;
    seed(&conn, "active", "claimed", "canon/**", &[], Some(NOW + 120))?;
    seed(
        &conn,
        "expired",
        "claimed",
        "video/**",
        &["done"],
        Some(NOW),
    )?;
    seed(
        &conn,
        "blocked-dependency",
        "ready",
        "audio/**",
        &["missing"],
        None,
    )?;
    seed(&conn, "blocked-scope", "ready", "canon/**", &[], None)?;
    seed(&conn, "ready", "ready", "writer/**", &["done"], None)?;
    seed(
        &conn,
        "review",
        "in_review",
        "review/**",
        &[],
        Some(NOW - 1),
    )?;
    let expected: BTreeSet<_> = db::list_ready_tasks_at(&conn, NOW)?
        .into_iter()
        .map(|(t, _)| t.id)
        .collect();
    let state = data::state_at(&conn, NOW)?;
    let actual: BTreeSet<_> = state["tasks"]
        .as_array()
        .context("missing tasks")?
        .iter()
        .filter(|t| t["claimable"] == true)
        .map(|t| t["id"].as_str().context("missing ID").map(str::to_owned))
        .collect::<Result<_>>()?;
    assert_eq!(actual, expected);
    assert_eq!(
        actual,
        BTreeSet::from(["expired".to_owned(), "ready".to_owned()])
    );
    assert_eq!(task(&state, "active")?["agent"], "real-agent");
    assert_eq!(task(&state, "active")?["scope_paths"], json!(["canon/**"]));
    assert_eq!(task(&state, "review")?["claimable"], false);
    assert_eq!(task(&state, "blocked-dependency")?["claimable"], false);
    assert_eq!(task(&state, "blocked-scope")?["claimable"], false);
    assert_eq!(task(&state, "active")?["lease_remaining_seconds"], 120);
    assert_eq!(task(&state, "expired")?["expired"], true);
    assert_eq!(task(&state, "review")?["expired"], false);
    assert_eq!(
        task(&state, "blocked-dependency")?["blockers"][0]["kind"],
        "dependency"
    );
    assert_eq!(
        task(&state, "blocked-dependency")?["blockers"][0]["task_id"],
        "missing"
    );
    assert_eq!(
        task(&state, "blocked-scope")?["blockers"][0]["kind"],
        "scope"
    );
    assert_eq!(
        task(&state, "blocked-scope")?["blockers"][0]["task_id"],
        "active"
    );
    Ok(())
}

// @spec WCTL-DASH-004, WCTL-READY-001
#[test]
fn dashboard_preserves_blocked_task_dependency_scope_and_hotspot_reasons() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    db::init_schema(&conn)?;
    seed(
        &conn,
        "holder",
        "claimed",
        "shared/**",
        &[],
        Some(NOW + 120),
    )?;
    seed(&conn, "blocked", "blocked", "shared/**", &["missing"], None)?;
    conn.execute("UPDATE tasks SET allow_hotspot = 1", [])?;
    let authoritative = crate::readiness::explain_task_at(&conn, "blocked", NOW)?;
    assert!(!authoritative.claimable);
    assert_eq!(authoritative.blockers.len(), 4);
    let state = data::state_at(&conn, NOW)?;
    let blocked = task(&state, "blocked")?;
    assert_eq!(blocked["state"], "blocked");
    assert_eq!(blocked["claimable"], false);
    let blockers = blocked["blockers"].as_array().context("missing blockers")?;
    let identities = blockers
        .iter()
        .map(|blocker| {
            Ok((
                blocker["kind"].as_str().context("missing blocker kind")?,
                blocker["task_id"]
                    .as_str()
                    .context("missing blocker task")?,
            ))
        })
        .collect::<Result<BTreeSet<_>>>()?;
    assert_eq!(
        identities,
        BTreeSet::from([
            ("dependency", "missing"),
            ("scope", "holder"),
            ("hotspot", "holder"),
        ])
    );
    assert!(blockers.iter().all(|blocker| {
        blocker["detail"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty())
    }));
    let detail = data::detail_at(&conn, NOW, "blocked")?.context("missing task detail")?;
    assert_eq!(detail["task"]["blockers"], blocked["blockers"]);
    Ok(())
}

// @spec WCTL-DASH-001
#[test]
fn dashboard_integrations_show_real_phase_and_expiry_independent_of_task_leases() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    db::init_schema(&conn)?;
    conn.execute_batch("CREATE TABLE integration_leases (
        task_id TEXT PRIMARY KEY REFERENCES tasks(id),agent TEXT NOT NULL,fence INTEGER NOT NULL,task_fence INTEGER NOT NULL,
        source_branch TEXT NOT NULL,source_oid TEXT NOT NULL,base_oid TEXT NOT NULL,candidate_oid TEXT NOT NULL,
        expires_at INTEGER NOT NULL,phase TEXT NOT NULL,attempt INTEGER NOT NULL);")?;
    for (id, phase, expiry) in [
        ("live", "checking", NOW + 17),
        ("expired", "verified", NOW),
        ("landed", "published", NOW + 17),
    ] {
        seed(&conn, id, "in_review", "isolated/**", &[], None)?;
        conn.execute("INSERT INTO integration_leases VALUES(?1,'integrator',9,3,'task/x','source','base','candidate',?2,?3,2)",params![id,expiry,phase])?;
    }
    let state = data::state_at(&conn, NOW)?;
    let records = state["integrations"]
        .as_array()
        .context("missing integrations")?;
    let live = records
        .iter()
        .find(|r| r["task_id"] == "live")
        .context("missing live integration")?;
    assert_eq!(live["agent"], "integrator");
    assert_eq!(live["phase"], "checking");
    assert_eq!(live["candidate_oid"], "candidate");
    assert_eq!(live["live"], true);
    assert_eq!(live["lease_remaining_seconds"], 17);
    let expired = records
        .iter()
        .find(|r| r["task_id"] == "expired")
        .context("missing expired integration")?;
    assert_eq!(expired["live"], false);
    assert_eq!(expired["lease_remaining_seconds"], 0);
    assert_eq!(task(&state, "expired")?["expired"], false);
    Ok(())
}

// @spec WCTL-DASH-001, WCTL-DASH-002
#[test]
fn historical_queue_and_encoded_task_details_preserve_all_ledger_rows() -> Result<()> {
    let (_fixture, ctx) = context()?;
    let conn = db::open_db(&ctx.common_dir)?;
    db::init_schema(&conn)?;
    let id = "task /?# +é";
    seed(&conn, id, "ready", "canon/**", &[], None)?;
    let hostile = "</script><img src=x onerror=alert(1)>";
    conn.execute(
        "UPDATE tasks SET title=?1 WHERE id=?2",
        params![hostile, id],
    )?;
    conn.execute("INSERT INTO events(task_id,event_type,agent,fence_token,payload,created_at) VALUES (?1,'claimed','actor',1,?2,19)",params![id,json!({"text":hostile}).to_string()])?;
    let before: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    let detail = data::detail_at(&conn, NOW, id)?.context("missing task detail")?;
    assert_eq!(detail["task"]["title"], hostile);
    assert_eq!(detail["events"].as_array().map(Vec::len), Some(1));
    assert!(data::detail_at(&conn, NOW, "missing")?.is_none());
    let response = request(
        &ctx,
        "GET",
        "/api/tasks/task%20%2F%3F%23%20%2B%C3%A9",
        "127.0.0.1:43199",
        None,
    )?;
    assert_eq!(response.status, 200);
    let remote: Value = serde_json::from_slice(&response.body)?;
    assert_eq!(remote["task"]["id"], id);
    assert_eq!(remote["task"]["title"], hostile);
    let state = request(
        &ctx,
        "GET",
        "/api/state",
        "127.0.0.1:43199",
        Some("http://127.0.0.1:43199"),
    )?;
    assert_eq!(state.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&state.body)?["integrations"]
            .as_array()
            .context("missing optional integrations")?
            .len(),
        0
    );
    let after: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    assert_eq!(before, after);
    let tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE name='integration_leases'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(tables, 0);
    let events: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
    assert_eq!(events, 1);
    assert!(!ctx.common_dir.join("workctl-build.lock").exists());
    Ok(())
}

// @spec WCTL-DASH-002
#[test]
fn dashboard_demo_and_map_assets_work_without_a_ledger() -> Result<()> {
    let (_fixture, ctx) = context()?;
    for target in [
        "/",
        "/?demo",
        "/flow.js",
        "/demo.js",
        "/tokens.css",
        "/flow.css",
        "/favicon.svg",
        "/fonts/instrument-sans-latin-400-normal.woff2",
    ] {
        let response = request(&ctx, "GET", target, "127.0.0.1:43199", None)?;
        assert_eq!(response.status, 200, "{target}");
        assert_ne!(response.body.len(), 0, "{target}");
    }
    assert!(!ctx.common_dir.join("workctl.db").exists());
    Ok(())
}

// @spec WCTL-DASH-002
#[test]
fn dashboard_missing_queue_is_empty_and_requests_cannot_mutate_it() -> Result<()> {
    let (_fixture, ctx) = context()?;
    let state = request(&ctx, "GET", "/api/state", "127.0.0.1:43199", None)?;
    assert_eq!(state.status, 503);
    assert!(!ctx.common_dir.join("workctl.db").exists());
    assert!(!ctx.common_dir.join("workctl-build.lock").exists());
    let conn = db::open_db(&ctx.common_dir)?;
    db::init_schema(&conn)?;
    for (method, target, host, origin, expected) in [
        ("POST", "/api/state", "127.0.0.1:43199", None, 405),
        ("DELETE", "/api/tasks/task", "127.0.0.1:43199", None, 405),
        ("GET", "/api/state", "evil.example", None, 403),
        (
            "GET",
            "/api/state",
            "127.0.0.1:43199",
            Some("https://evil.example"),
            403,
        ),
    ] {
        assert_eq!(
            request(&ctx, method, target, host, origin)?.status,
            expected
        );
    }
    assert!(!ctx.common_dir.join("workctl-build.lock").exists());
    let empty = request(&ctx, "GET", "/api/state", "127.0.0.1:43199", None)?;
    assert_eq!(empty.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&empty.body)?["tasks"],
        json!([])
    );
    assert_eq!(
        request(&ctx, "GET", "/api/tasks/missing", "127.0.0.1:43199", None)?.status,
        404
    );
    Ok(())
}

// @spec WCTL-DASH-002
#[test]
fn an_unlocked_existing_build_lock_has_no_inferred_owner_or_file_changes() -> Result<()> {
    let (_fixture, ctx) = context()?;
    let conn = db::open_db(&ctx.common_dir)?;
    db::init_schema(&conn)?;
    let path = ctx.common_dir.join("workctl-build.lock");
    let sentinel = "previous build metadata is not proof of a live holder";
    crate::git::write_text_file(&path, sentinel)?;
    let response = request(&ctx, "GET", "/api/state", "127.0.0.1:43199", None)?;
    assert_eq!(response.status, 200);
    let state: Value = serde_json::from_slice(&response.body)?;
    assert_eq!(state["build_lock"]["state"], "free");
    assert!(state["build_lock"].get("owner").is_none());
    assert_eq!(crate::git::read_text_file(&path)?, sentinel);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)?;
    held.lock()?;
    let response = request(&ctx, "GET", "/api/state", "127.0.0.1:43199", None)?;
    let state: Value = serde_json::from_slice(&response.body)?;
    assert_eq!(state["build_lock"]["state"], "held");
    assert!(state["build_lock"].get("owner").is_none());
    drop(held);
    assert_eq!(crate::git::read_text_file(&path)?, sentinel);
    Ok(())
}

// @spec WCTL-READY-004, WCTL-DASH-004
#[test]
fn a_task_that_overlaps_unreviewed_work_carries_a_warning_and_stays_claimable() -> Result<()> {
    let (_fixture, ctx) = context()?;
    let conn = db::open_db(&ctx.common_dir)?;
    db::init_schema(&conn)?;
    seed(&conn, "T-1", "in_review", "a/**", &[], None)?;
    seed(&conn, "T-2", "ready", "a/b/**", &[], None)?;
    let state = data::state_at(&conn, NOW)?;
    let (waiting, next) = (&state["tasks"][0], &state["tasks"][1]);
    assert_eq!(waiting["warnings"], json!([]));
    assert_eq!(next["warnings"][0]["kind"], "in_review_overlap");
    assert_eq!(next["warnings"][0]["task_id"], "T-1");
    assert_eq!(
        (&next["claimable"], &next["blockers"]),
        (&json!(true), &json!([]))
    );
    Ok(())
}
