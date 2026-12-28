//! End-to-end CLI integration tests for read-only `workctl timeline`.

#[path = "support/command.rs"]
mod command;
#[path = "support/identity.rs"]
mod identity;

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn run(dir: &Path, bin: &str, args: &[&str]) -> Result<Output> {
    command::at(Some(dir), bin)
        .args(args)
        .output()
        .with_context(|| format!("launch {bin} {args:?}"))
}

fn ok(dir: &Path, bin: &str, args: &[&str]) -> Result<String> {
    let out = run(dir, bin, args)?;
    ensure!(
        out.status.success(),
        "{bin} {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn write_file(dir: &Path, name: &str, contents: &str) -> Result<()> {
    File::create(dir.join(name))?.write_all(contents.as_bytes())?;
    Ok(())
}

fn temp_repo(init_db: bool, test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "workctl-timeline-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir(&root)?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "Timeline test"),
        ("user.email", "timeline-tests@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        ok(&repo, "git", &["config", "--local", key, val])?;
    }
    write_file(&repo, "base.txt", "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "initial base"])?;
    if init_db {
        ok(&repo, WORKCTL, &["init"])?;
    }
    let result = test(&repo);
    let _cleanup = fs::remove_dir_all(&root);
    result
}

fn add_task(repo: &Path, id: &str, scope: &str) -> Result<()> {
    ok(
        repo,
        WORKCTL,
        &[
            "add",
            id,
            "--segment",
            "workctl",
            "--title",
            id,
            "--scope",
            scope,
        ],
    )?;
    Ok(())
}

fn commit_task_file(tree: &Path, id: &str, body: &str) -> Result<()> {
    let file_name = format!("{}.txt", id.to_lowercase());
    write_file(tree, &file_name, body)?;
    ok(tree, "git", &["add", &file_name])?;
    ok(tree, "git", &["commit", "-m", &format!("work for {id}")])?;
    Ok(())
}

fn parse_json(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).with_context(|| format!("invalid timeline JSON:\n{raw}"))
}

fn event_ids(doc: &Value) -> Result<Vec<i64>> {
    let arr = doc["events"]
        .as_array()
        .context("timeline JSON missing events array")?;
    arr.iter()
        .map(|ev| ev["id"].as_i64().context("event missing integer id"))
        .collect()
}

fn find_agent_stat<'a>(doc: &'a Value, agent: &str) -> Result<&'a Value> {
    doc["agent_stats"]
        .as_array()
        .context("timeline JSON missing agent_stats array")?
        .iter()
        .find(|entry| entry["agent"] == agent)
        .with_context(|| format!("missing agent_stats entry for `{agent}` in:\n{doc}"))
}

fn db_fingerprint(repo: &Path) -> Result<String> {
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
    let mut event_stmt = conn.prepare(
        "SELECT id, task_id, event_type, COALESCE(agent, ''), COALESCE(fence_token, -1), payload, created_at
         FROM events ORDER BY id",
    )?;
    let events: Vec<String> = event_stmt
        .query_map([], |row| {
            Ok(format!(
                "{}:{}:{}:{}:{}:{}:{}",
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(format!("{}\n--\n{}", tasks.join("\n"), events.join("\n")))
}

fn assert_events_match(doc: &Value, expected_len: usize, field: &str, value: &str) -> Result<()> {
    let arr = doc["events"].as_array().context("events array")?;
    ensure!(
        arr.len() == expected_len,
        "expected {expected_len} events, got {}",
        arr.len()
    );
    ensure!(arr.iter().all(|ev| ev[field] == value));
    Ok(())
}

fn assert_fails_with(repo: &Path, args: &[&str], expected_stderr: &str) -> Result<()> {
    let out = run(repo, WORKCTL, args)?;
    ensure!(
        !out.status.success(),
        "expected {args:?} to fail, stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    ensure!(out.stdout.is_empty(), "expected empty stdout on failure");
    let stderr = String::from_utf8(out.stderr)?;
    ensure!(
        stderr.contains(expected_stderr),
        "expected stderr containing `{expected_stderr}`, got: {stderr}"
    );
    Ok(())
}

fn seed_filter_fixture(repo: &Path) -> Result<()> {
    add_task(repo, "T-1", "t-1.txt")?;
    add_task(repo, "T-2", "t-2.txt")?;
    ok(repo, WORKCTL, &["claim", "T-1", "--agent", "alpha"])?;
    ok(
        repo,
        WORKCTL,
        &[
            "heartbeat",
            "T-1",
            "--agent",
            "alpha",
            "--claim",
            &identity::of(repo, "T-1")?,
        ],
    )?;
    commit_task_file(&repo.with_file_name("wt-t-1"), "T-1", "v1\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-1",
            "--agent",
            "alpha",
            "--summary",
            "done t1",
            "--claim",
            &identity::of(repo, "T-1")?,
        ],
    )?;
    ok(repo, WORKCTL, &["claim", "T-2", "--agent", "beta"])?;
    Ok(())
}

// @spec WCTL-LOG-002
#[test]
fn filters_chronologically_by_task_agent_event_and_limit() -> Result<()> {
    temp_repo(true, |repo| {
        seed_filter_fixture(repo)?;

        let all = parse_json(&ok(repo, WORKCTL, &["timeline", "--json"])?)?;
        let all_ids = event_ids(&all)?;
        ensure!(all_ids.len() == 6 && all_ids.windows(2).all(|pair| pair[0] < pair[1]));
        ensure!(all["truncated"] == false && all["total_matching_events"] == 6);

        let limited = parse_json(&ok(repo, WORKCTL, &["timeline", "--limit", "2", "--json"])?)?;
        ensure!(event_ids(&limited)? == all_ids[4..]);
        ensure!(limited["truncated"] == true && limited["total_matching_events"] == 6);
        ensure!(limited["filters"]["limit"] == 2);

        let limited_text = ok(repo, WORKCTL, &["timeline", "--limit", "2"])?;
        ensure!(limited_text.contains("Events (showing 2 of 6, newest window):"));

        let t1 = parse_json(&ok(
            repo,
            WORKCTL,
            &["timeline", "--task", "T-1", "--json"],
        )?)?;
        assert_events_match(&t1, 4, "task_id", "T-1")?;
        let short = parse_json(&ok(repo, WORKCTL, &["timeline", "T-1", "--json"])?)?;
        ensure!(short == t1, "{short:#}");
        let both = run(repo, WORKCTL, &["timeline", "T-1", "--task", "T-2"])?;
        ensure!(both.status.code() == Some(2), "{both:?}");

        let alpha = parse_json(&ok(
            repo,
            WORKCTL,
            &["timeline", "--agent", "alpha", "--json"],
        )?)?;
        assert_events_match(&alpha, 3, "agent", "alpha")?;

        let claimed = parse_json(&ok(
            repo,
            WORKCTL,
            &["timeline", "--event", "task_claimed", "--json"],
        )?)?;
        assert_events_match(&claimed, 2, "event_type", "task_claimed")?;

        let combo = parse_json(&ok(
            repo,
            WORKCTL,
            &[
                "timeline",
                "--task",
                "T-1",
                "--agent",
                "alpha",
                "--event",
                "lease_heartbeat",
                "--json",
            ],
        )?)?;
        assert_events_match(&combo, 1, "event_type", "lease_heartbeat")?;
        Ok(())
    })
}

fn seed_throughput_fixture(repo: &Path) -> Result<()> {
    add_task(repo, "T-A", "t-a.txt")?;
    ok(repo, WORKCTL, &["claim", "T-A", "--agent", "alpha"])?;
    commit_task_file(&repo.with_file_name("wt-t-a"), "T-A", "alpha a\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-A",
            "--agent",
            "alpha",
            "--summary",
            "a ready",
            "--claim",
            &identity::of(repo, "T-A")?,
        ],
    )?;
    ok(
        repo,
        "git",
        &["merge", "--no-ff", "-m", "merge T-A", "task/t-a"],
    )?;
    ok(repo, WORKCTL, &["mark-done", "T-A"])?;

    add_task(repo, "T-B", "t-b.txt")?;
    ok(repo, WORKCTL, &["claim", "T-B", "--agent", "alpha"])?;
    commit_task_file(&repo.with_file_name("wt-t-b"), "T-B", "alpha b\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-B",
            "--agent",
            "alpha",
            "--summary",
            "b v1",
            "--claim",
            &identity::of(repo, "T-B")?,
        ],
    )?;
    ok(repo, WORKCTL, &["reopen", "T-B", "--reason", "handoff"])?;
    ok(repo, WORKCTL, &["claim", "T-B", "--agent", "beta"])?;
    commit_task_file(&repo.with_file_name("wt-t-b"), "T-B", "beta b\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-B",
            "--agent",
            "beta",
            "--summary",
            "b v2",
            "--claim",
            &identity::of(repo, "T-B")?,
        ],
    )?;
    ok(
        repo,
        WORKCTL,
        &["integrate", "claim", "T-B", "--agent", "integrator"],
    )?;
    ok(
        repo,
        "git",
        &["merge", "--no-ff", "-m", "merge T-B", "task/t-b"],
    )?;
    ok(repo, WORKCTL, &["mark-done", "T-B"])?;

    add_task(repo, "T-C", "t-c.txt")?;
    ok(repo, WORKCTL, &["claim", "T-C", "--agent", "beta"])?;
    Ok(())
}

fn verify_throughput_json(doc: &Value) -> Result<()> {
    let agent_names: Vec<&str> = doc["agent_stats"]
        .as_array()
        .context("agent_stats array")?
        .iter()
        .filter_map(|row| row["agent"].as_str())
        .collect();
    ensure!(agent_names == vec!["alpha", "beta", "integrator"]);

    let alpha = find_agent_stat(doc, "alpha")?;
    ensure!(alpha["total_events"] == 5 && alpha["tasks_done_owned"] == 1);
    ensure!(alpha["event_counts"]["task_claimed"] == 2);
    ensure!(alpha["event_counts"]["task_finished"] == 2);
    ensure!(alpha["event_counts"]["task_reopened"] == 1);
    ensure!(alpha["tasks_touched"] == json!(["T-A", "T-B"]));

    let beta = find_agent_stat(doc, "beta")?;
    ensure!(beta["total_events"] == 3 && beta["tasks_done_owned"] == 1);
    ensure!(beta["event_counts"]["task_claimed"] == 2);
    ensure!(beta["event_counts"]["task_finished"] == 1);
    ensure!(beta["tasks_touched"] == json!(["T-B", "T-C"]));

    let integrator = find_agent_stat(doc, "integrator")?;
    ensure!(integrator["total_events"] == 2 && integrator["tasks_done_owned"] == 0);
    ensure!(integrator["event_counts"]["integration_claimed"] == 1);
    ensure!(integrator["event_counts"]["integration_closed"] == 1);
    ensure!(integrator["tasks_touched"] == json!(["T-B"]));
    Ok(())
}

// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
#[test]
fn computes_accurate_per_agent_throughput_stats_and_tasks_done_owned() -> Result<()> {
    temp_repo(true, |repo| {
        seed_throughput_fixture(repo)?;

        let doc = parse_json(&ok(repo, WORKCTL, &["timeline", "--limit", "1", "--json"])?)?;
        ensure!(doc["events"].as_array().is_some_and(|arr| arr.len() == 1));
        ensure!(doc["truncated"] == true);
        verify_throughput_json(&doc)?;

        let tb_doc = parse_json(&ok(
            repo,
            WORKCTL,
            &["timeline", "--task", "T-B", "--json"],
        )?)?;
        ensure!(find_agent_stat(&tb_doc, "alpha")?["tasks_done_owned"] == 0);
        ensure!(find_agent_stat(&tb_doc, "beta")?["tasks_done_owned"] == 1);
        ensure!(find_agent_stat(&tb_doc, "integrator")?["tasks_done_owned"] == 0);

        let text = ok(repo, WORKCTL, &["timeline", "--stats"])?;
        ensure!(text.contains("Agent Throughput Stats (3):"), "{text}");
        ensure!(
            text.contains("alpha | events=5 | tasks_touched=2 (T-A,T-B) | tasks_done_owned=1"),
            "{text}"
        );
        ensure!(
            text.contains("beta | events=3 | tasks_touched=2 (T-B,T-C) | tasks_done_owned=1"),
            "{text}"
        );
        ensure!(
            text.contains("integrator | events=2 | tasks_touched=1 (T-B) | tasks_done_owned=0"),
            "{text}"
        );
        Ok(())
    })
}

// @spec WCTL-LOG-002
// @spec WCTL-LOG-003
#[test]
fn deterministic_json_output_and_empty_match_handling() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-DET", "t-det.txt")?;
        ok(repo, WORKCTL, &["claim", "T-DET", "--agent", "alpha"])?;

        let raw_a = ok(repo, WORKCTL, &["timeline", "--json"])?;
        let raw_b = ok(repo, WORKCTL, &["timeline", "--json"])?;
        ensure!(
            raw_a == raw_b,
            "repeated timeline --json runs must be byte-for-byte identical"
        );

        let empty_text = ok(
            repo,
            WORKCTL,
            &["timeline", "--task", "T-UNKNOWN", "--stats"],
        )?;
        ensure!(empty_text.contains("No matching events."), "{empty_text}");
        ensure!(
            empty_text.contains("Agent Throughput Stats (0):\n  (none)\n"),
            "{empty_text}"
        );

        let empty_json = parse_json(&ok(
            repo,
            WORKCTL,
            &["timeline", "--task", "T-UNKNOWN", "--json"],
        )?)?;
        ensure!(empty_json["total_matching_events"] == 0 && empty_json["truncated"] == false);
        ensure!(empty_json["events"].as_array().is_some_and(Vec::is_empty));
        ensure!(
            empty_json["agent_stats"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        Ok(())
    })
}

// @spec WCTL-LOG-001
#[test]
fn rejects_zero_limit_and_missing_or_uninitialized_db_fail_closed() -> Result<()> {
    temp_repo(false, |repo| {
        let db_path = repo.join(".git").join("workctl.db");
        ensure!(!db_path.exists());

        assert_fails_with(repo, &["timeline", "--json"], "workctl init")?;
        ensure!(!db_path.exists(), "timeline must never create workctl.db");

        assert_fails_with(
            repo,
            &["timeline", "--limit", "0"],
            "--limit must be at least 1",
        )?;
        ensure!(!db_path.exists());

        File::create(&db_path)?;
        assert_fails_with(repo, &["timeline", "--stats"], "workctl init")?;
        ensure!(fs::metadata(&db_path)?.len() == 0);
        Ok(())
    })?;

    temp_repo(true, |repo| {
        assert_fails_with(
            repo,
            &["timeline", "--limit", "0", "--stats", "--json"],
            "--limit must be at least 1",
        )
    })
}

// @spec WCTL-LOG-001
#[test]
fn timeline_is_strictly_read_only_preserving_db_mtime_size_and_contents() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-RO", "t-ro.txt")?;
        ok(repo, WORKCTL, &["claim", "T-RO", "--agent", "alpha"])?;

        // Checkpoint WAL and drop optional table to prove zero writes or schema migrations.
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute("DROP TABLE integration_leases", [])?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        drop(conn);

        let db_path = repo.join(".git").join("workctl.db");
        let meta_before = fs::metadata(&db_path)?;
        let mtime_before = meta_before.modified()?;
        let len_before = meta_before.len();
        let fp_before = db_fingerprint(repo)?;

        ok(repo, WORKCTL, &["timeline"])?;
        ok(repo, WORKCTL, &["timeline", "--stats"])?;
        ok(repo, WORKCTL, &["timeline", "--json"])?;
        ok(
            repo,
            WORKCTL,
            &["timeline", "--limit", "1", "--stats", "--json"],
        )?;

        let meta_after = fs::metadata(&db_path)?;
        ensure!(
            meta_after.modified()? == mtime_before,
            "workctl timeline must not modify workctl.db mtime"
        );
        ensure!(
            meta_after.len() == len_before,
            "workctl timeline must not modify workctl.db size"
        );
        ensure!(
            db_fingerprint(repo)? == fp_before,
            "workctl timeline must not mutate tasks or events"
        );

        let conn = Connection::open(&db_path)?;
        let table_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params!["integration_leases"],
            |row| row.get(0),
        )?;
        ensure!(
            table_count == 0,
            "workctl timeline must not migrate missing optional tables"
        );
        Ok(())
    })
}
