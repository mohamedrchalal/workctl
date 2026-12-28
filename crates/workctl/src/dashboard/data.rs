use std::collections::BTreeMap;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::checkout::Observations;
use crate::db::{TaskRecord, list_tasks, table_exists};
use crate::readiness::{
    ReadinessBlocker, TaskReadiness, evaluate_all, format_overlap_pairs,
    load_open_integration_leases,
};

// @spec WCTL-DASH-001
#[cfg(test)]
pub(super) fn state_at(conn: &Connection, now: i64) -> Result<Value> {
    state_with(conn, now, |_| Observations::new())
}

/// Projects the whole queue. `observe` supplies the checkouts of claimable or expired tasks.
// @spec WCTL-DASH-001, WCTL-DASH-006
pub(super) fn state_with(
    conn: &Connection,
    now: i64,
    observe: impl FnOnce(&[TaskRecord]) -> Observations,
) -> Result<Value> {
    snapshot(conn, || build_state(conn, now, observe))
}

// @spec WCTL-DASH-001
#[cfg(test)]
pub(super) fn detail_at(conn: &Connection, now: i64, id: &str) -> Result<Option<Value>> {
    detail_with(conn, now, id, |_| Observations::new())
}

/// Projects one task with its history.
// @spec WCTL-DASH-001, WCTL-DASH-006
pub(super) fn detail_with(
    conn: &Connection,
    now: i64,
    id: &str,
    observe: impl FnOnce(&[TaskRecord]) -> Observations,
) -> Result<Option<Value>> {
    snapshot(conn, || {
        let state = build_state(conn, now, observe)?;
        let task = state["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["id"] == id));
        let Some(task) = task else { return Ok(None) };
        let integration = state["integrations"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["task_id"] == id));
        Ok(Some(
            json!({"task":task,"events":events(conn,Some(id),-1)?,"integration":integration}),
        ))
    })
}

fn snapshot<T>(conn: &Connection, read: impl FnOnce() -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return read();
    }
    let transaction = conn.unchecked_transaction()?;
    let value = read()?;
    transaction.commit()?;
    Ok(value)
}

// @spec WCTL-DASH-001, WCTL-READY-001
fn build_state(
    conn: &Connection,
    now: i64,
    observe: impl FnOnce(&[TaskRecord]) -> Observations,
) -> Result<Value> {
    let tasks = list_tasks(conn)?;
    let open_integrations = load_open_integration_leases(conn)?;
    let checkouts = observe(&tasks);
    let evaluated: BTreeMap<String, TaskReadiness> =
        evaluate_all(&tasks, &open_integrations, &checkouts, now)
            .into_iter()
            .map(|eval| (eval.id.clone(), eval))
            .collect();
    let mut times = conn.prepare("SELECT id,created_at,updated_at FROM tasks")?;
    let times = times
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                (row.get::<_, i64>(1)?, row.get::<_, i64>(2)?),
            ))
        })?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
    let views: Vec<_> = tasks
        .iter()
        .map(|task| {
            let eval = evaluated.get(&task.id);
            let mut view = task_view(task, eval, now);
            if let Some((created, updated)) = times.get(&task.id) {
                view["created_at"] = json!(created);
                view["updated_at"] = json!(updated);
            }
            view
        })
        .collect();
    Ok(
        json!({"now_epoch":now,"tasks":views,"integrations":integrations(conn,now)?,"events":events(conn,None,50)?}),
    )
}

// @spec WCTL-DASH-004, WCTL-READY-001, WCTL-READY-004
fn task_view(task: &TaskRecord, eval: Option<&TaskReadiness>, now: i64) -> Value {
    let claimable = eval.is_some_and(|e| e.claimable);
    let expired = eval.is_some_and(|e| e.expired);
    let blockers: Vec<Value> = if matches!(task.state.as_str(), "ready" | "blocked") || expired {
        eval.map_or_else(Vec::new, |e| {
            e.blockers
                .iter()
                .filter_map(|blocker| dashboard_blocker_json(&task.id, blocker))
                .collect()
        })
    } else {
        Vec::new()
    };
    json!({"id":task.id,"segment":task.segment,"title":task.title,"state":task.state,
        "scope_paths":task.scope_paths,"depends_on":task.depends_on,"allow_hotspot":task.allow_hotspot,
        "agent":task.agent,"fence_token":task.fence_token,"lease_expires_at":task.lease_expires_at,
        "branch":task.branch,"worktree_path":task.worktree_path,"summary":task.summary,
        "claimable":claimable,"expired":expired,"status":eval.map(|e| e.status),
        "lease_remaining_seconds":task.lease_expires_at.map(|expiry|expiry.saturating_sub(now)),
        "blockers":blockers,"warnings":eval.map_or(&[][..], |e| &e.warnings)})
}

fn dashboard_blocker_json(id: &str, blocker: &ReadinessBlocker) -> Option<Value> {
    match blocker {
        ReadinessBlocker::Dependency { task_id, state, .. } => Some(json!({
            "kind": "dependency",
            "task_id": task_id,
            "detail": format!("Dependency is {state}")
        })),
        ReadinessBlocker::Scope {
            task_id, overlaps, ..
        } => Some(json!({
            "kind": "scope",
            "task_id": task_id,
            "detail": format_overlap_pairs(overlaps)
        })),
        ReadinessBlocker::Hotspot {
            task_id, detail, ..
        } => Some(json!({
            "kind": "hotspot",
            "task_id": task_id,
            "detail": detail
        })),
        ReadinessBlocker::Recovery {
            code,
            resumable,
            changes,
            detail,
        } => Some(json!({
            "kind": "recovery",
            "task_id": id,
            "code": code,
            "resumable": resumable,
            "changes": changes,
            "detail": detail
        })),
        ReadinessBlocker::Config { code, detail } => Some(json!({
            "kind": "config",
            "task_id": id,
            "code": code,
            "detail": detail
        })),
        ReadinessBlocker::State { .. } => None,
    }
}

fn integrations(conn: &Connection, now: i64) -> Result<Vec<Value>> {
    if !table_exists(conn, "integration_leases")? {
        return Ok(Vec::new());
    }
    let mut statement=conn.prepare("SELECT task_id,agent,fence,phase,source_oid,base_oid,candidate_oid,expires_at FROM integration_leases ORDER BY task_id")?;
    let rows = statement.query_map([], |row| {
        let phase: String = row.get(3)?;
        let expires_at: i64 = row.get(7)?;
        Ok(
            json!({"task_id":row.get::<_,String>(0)?,"agent":row.get::<_,String>(1)?,
            "fence":row.get::<_,i64>(2)?,"phase":phase,"source_oid":row.get::<_,String>(4)?,
            "base_oid":row.get::<_,String>(5)?,"candidate_oid":row.get::<_,String>(6)?,
            "expires_at":expires_at,"lease_remaining_seconds":expires_at.saturating_sub(now),
            "live":matches!(phase.as_str(),"claimed"|"checking"|"verified") && expires_at>now}),
        )
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn events(conn: &Connection, id: Option<&str>, limit: i64) -> Result<Vec<Value>> {
    if !table_exists(conn, "events")? {
        return Ok(Vec::new());
    }
    let mut statement=conn.prepare("SELECT id,task_id,event_type,agent,fence_token,payload,created_at FROM events WHERE (?1 IS NULL OR task_id=?1) ORDER BY id DESC LIMIT ?2")?;
    let rows=statement.query_map(params![id,limit],|row|{
        let raw:String=row.get(5)?;
        let payload=serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        Ok(json!({"id":row.get::<_,i64>(0)?,"task_id":row.get::<_,String>(1)?,
            "event_type":row.get::<_,String>(2)?,"agent":row.get::<_,Option<String>>(3)?,
            "fence_token":row.get::<_,Option<i64>>(4)?,"payload":payload,"created_at":row.get::<_,i64>(6)?}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
