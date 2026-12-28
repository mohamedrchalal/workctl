//! End-to-end CLI integration tests for read-only `workctl doctor [--json] [--strict]`.

#[path = "support/command.rs"]
mod command;
#[path = "support/identity.rs"]
mod identity;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::Value;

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
        "workctl-doctor-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir(&root)?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "Doctor test"),
        ("user.email", "doctor-tests@example.invalid"),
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

fn add_task(repo: &Path, id: &str, scope: &str, depends: &str) -> Result<()> {
    let mut args = vec![
        "add",
        id,
        "--segment",
        "workctl",
        "--title",
        id,
        "--scope",
        scope,
    ];
    if !depends.is_empty() {
        args.extend(["--depends", depends]);
    }
    ok(repo, WORKCTL, &args)?;
    Ok(())
}

fn commit_task_file(tree: &Path, id: &str, body: &str) -> Result<()> {
    let file_name = format!("{}.txt", id.to_lowercase());
    write_file(tree, &file_name, body)?;
    ok(tree, "git", &["add", &file_name])?;
    ok(tree, "git", &["commit", "-m", &format!("work for {id}")])?;
    Ok(())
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
    let event_count: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
    Ok(format!("{}\nevents={event_count}", tasks.join("\n")))
}

fn parse_doctor_json(raw: &str) -> Result<Value> {
    serde_json::from_str(raw).with_context(|| format!("invalid doctor JSON:\n{raw}"))
}

// @spec WCTL-DOC-001
// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
#[test]
fn healthy_repo_passes_doctor_text_json_and_strict_mode() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-BASE", "t-base.txt", "")?;
        add_task(repo, "T-NEXT", "t-next.txt", "T-BASE")?;
        ok(repo, WORKCTL, &["claim", "T-BASE", "--agent", "alpha"])?;

        let text = ok(repo, WORKCTL, &["doctor", "--strict"])?;
        ensure!(
            text.contains("workctl doctor: HEALTHY (errors=0, warnings=0)"),
            "expected healthy text output:\n{text}"
        );
        ensure!(text.contains("  dag: ok"));
        ensure!(text.contains("  worktrees: ok"));
        ensure!(text.contains("  leases: ok"));

        let json = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json", "--strict"])?)?;
        ensure!(json["healthy"] == true, "expected healthy JSON:\n{json}");
        ensure!(json["error_count"] == 0);
        ensure!(json["warning_count"] == 0);
        ensure!(json["findings"].as_array().is_some_and(Vec::is_empty));
        Ok(())
    })
}

// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
#[test]
fn dag_cycles_missing_deps_and_done_incomplete_deps_fail_strict_mode() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-A", "a.txt", "T-B")?;
        add_task(repo, "T-B", "b.txt", "T-A")?;
        add_task(repo, "T-MISS", "m.txt", "T-GHOST")?;
        add_task(repo, "T-OPEN", "open.txt", "")?;
        add_task(repo, "T-DONE-BAD", "done.txt", "T-OPEN")?;

        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute(
            "UPDATE tasks SET state = 'done' WHERE id = 'T-DONE-BAD'",
            [],
        )?;
        drop(conn);

        // Without --strict, doctor still prints report and exits 0.
        let non_strict = run(repo, WORKCTL, &["doctor", "--json"])?;
        ensure!(
            non_strict.status.success(),
            "non-strict doctor must exit 0 even with errors"
        );

        // With --strict, doctor prints valid JSON and exits non-zero.
        let strict = run(repo, WORKCTL, &["doctor", "--json", "--strict"])?;
        ensure!(
            !strict.status.success(),
            "strict doctor must exit non-zero when error_count > 0"
        );
        ensure!(
            strict.stderr.is_empty(),
            "strict doctor JSON should not pollute stderr: {}",
            String::from_utf8_lossy(&strict.stderr)
        );
        let json = parse_doctor_json(&String::from_utf8(strict.stdout)?)?;
        ensure!(json["healthy"] == false);
        ensure!(json["error_count"] == 3, "got:\n{json}");
        ensure!(json["warning_count"] == 0);
        ensure!(json["dag"]["missing_dependencies"][0]["task_id"] == "T-MISS");
        ensure!(json["dag"]["missing_dependencies"][0]["missing_dependency_id"] == "T-GHOST");
        ensure!(json["dag"]["dependency_cycles"][0] == serde_json::json!(["T-A", "T-B", "T-A"]));
        ensure!(json["dag"]["done_with_incomplete_dependencies"][0]["task_id"] == "T-DONE-BAD");
        ensure!(json["dag"]["done_with_incomplete_dependencies"][0]["dependency_id"] == "T-OPEN");
        Ok(())
    })
}

// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
#[test]
fn detects_prunable_done_dirty_and_missing_active_worktrees() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-DONE", "t-done.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-DONE", "--agent", "worker"])?;
        let wt_done = repo.with_file_name("wt-t-done");
        commit_task_file(&wt_done, "T-DONE", "done work\n")?;
        ok(
            repo,
            WORKCTL,
            &[
                "finish",
                "T-DONE",
                "--agent",
                "worker",
                "--summary",
                "done",
                "--claim",
                &identity::of(repo, "T-DONE")?,
            ],
        )?;
        ok(
            repo,
            "git",
            &["merge", "--no-ff", "-m", "merge T-DONE", "task/t-done"],
        )?;
        ok(repo, WORKCTL, &["mark-done", "T-DONE"])?;

        add_task(repo, "T-DIRTY", "t-dirty.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-DIRTY", "--agent", "worker"])?;
        let wt_dirty = repo.with_file_name("wt-t-dirty");
        write_file(&wt_dirty, "scratch.txt", "uncommitted\n")?;

        // Warnings only -> strict mode still exits 0.
        let warn_out = run(repo, WORKCTL, &["doctor", "--json", "--strict"])?;
        ensure!(
            warn_out.status.success(),
            "warning-only report must exit 0 in strict mode: {}",
            String::from_utf8_lossy(&warn_out.stdout)
        );
        let warn_json = parse_doctor_json(&String::from_utf8(warn_out.stdout)?)?;
        ensure!(warn_json["healthy"] == false);
        ensure!(warn_json["error_count"] == 0);
        ensure!(warn_json["warning_count"] == 2, "got:\n{warn_json}");
        ensure!(warn_json["worktrees"]["prunable_done_worktrees"][0]["task_id"] == "T-DONE");
        // The command that is suggested only reports until it gets this option.
        ensure!(
            warn_json["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|finding| finding["code"] == "worktree_prunable_done"
                    && finding["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("--apply"))),
            "got:\n{warn_json}"
        );
        ensure!(warn_json["worktrees"]["dirty_worktrees"][0]["task_id"] == "T-DIRTY");

        // Now remove an active claimed worktree from disk -> error & strict exit non-zero.
        add_task(repo, "T-LOST", "t-lost.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-LOST", "--agent", "worker"])?;
        let wt_lost: PathBuf = repo.with_file_name("wt-t-lost");
        fs::remove_dir_all(&wt_lost)?;

        let err_out = run(repo, WORKCTL, &["doctor", "--json", "--strict"])?;
        ensure!(
            !err_out.status.success(),
            "missing active worktree must fail strict mode"
        );
        let err_json = parse_doctor_json(&String::from_utf8(err_out.stdout)?)?;
        ensure!(err_json["error_count"] == 1, "got:\n{err_json}");
        ensure!(err_json["worktrees"]["missing_active_worktrees"][0]["task_id"] == "T-LOST");
        ensure!(err_json["worktrees"]["missing_active_worktrees"][0]["state"] == "claimed");
        Ok(())
    })
}

// @spec WCTL-DOC-002
// @spec WCTL-DOC-003
#[test]
fn detects_expired_claimed_leases_unintegrated_reviews_and_expired_integrations() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-EXP", "t-exp.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-EXP", "--agent", "stale"])?;

        add_task(repo, "T-ORPHAN", "t-orphan.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-ORPHAN", "--agent", "author"])?;
        commit_task_file(&repo.with_file_name("wt-t-orphan"), "T-ORPHAN", "rev\n")?;
        ok(
            repo,
            WORKCTL,
            &[
                "finish",
                "T-ORPHAN",
                "--agent",
                "author",
                "--summary",
                "rev",
                "--claim",
                &identity::of(repo, "T-ORPHAN")?,
            ],
        )?;

        add_task(repo, "T-INT-EXP", "t-int-exp.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-INT-EXP", "--agent", "author"])?;
        commit_task_file(&repo.with_file_name("wt-t-int-exp"), "T-INT-EXP", "rev2\n")?;
        ok(
            repo,
            WORKCTL,
            &[
                "finish",
                "T-INT-EXP",
                "--agent",
                "author",
                "--summary",
                "rev2",
                "--claim",
                &identity::of(repo, "T-INT-EXP")?,
            ],
        )?;
        ok(
            repo,
            WORKCTL,
            &["integrate", "claim", "T-INT-EXP", "--agent", "rev-1"],
        )?;

        add_task(repo, "T-INT-OK", "t-int-ok.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-INT-OK", "--agent", "author"])?;
        commit_task_file(&repo.with_file_name("wt-t-int-ok"), "T-INT-OK", "rev3\n")?;
        ok(
            repo,
            WORKCTL,
            &[
                "finish",
                "T-INT-OK",
                "--agent",
                "author",
                "--summary",
                "rev3",
                "--claim",
                &identity::of(repo, "T-INT-OK")?,
            ],
        )?;
        ok(
            repo,
            WORKCTL,
            &["integrate", "claim", "T-INT-OK", "--agent", "rev-2"],
        )?;

        // Expire T-EXP claim lease and T-INT-EXP integration lease.
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute(
            "UPDATE tasks SET lease_expires_at = 1 WHERE id = 'T-EXP'",
            [],
        )?;
        conn.execute(
            "UPDATE integration_leases SET expires_at = 1 WHERE task_id = 'T-INT-EXP'",
            [],
        )?;
        drop(conn);

        let json = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        ensure!(json["healthy"] == false);
        ensure!(json["error_count"] == 0, "got:\n{json}");

        let exp_claims = json["leases"]["expired_claimed_leases"]
            .as_array()
            .context("expired_claimed_leases array")?;
        ensure!(exp_claims.len() == 1 && exp_claims[0]["task_id"] == "T-EXP");
        ensure!(exp_claims[0]["reclaimable"] == true);

        let unintegrated: Vec<&str> = json["leases"]["unintegrated_in_review_tasks"]
            .as_array()
            .context("unintegrated_in_review_tasks array")?
            .iter()
            .filter_map(|v| v["task_id"].as_str())
            .collect();
        ensure!(
            unintegrated == vec!["T-INT-EXP", "T-ORPHAN"],
            "expected T-INT-EXP and T-ORPHAN (not live T-INT-OK), got {unintegrated:?}"
        );

        let exp_int = json["leases"]["expired_integration_leases"]
            .as_array()
            .context("expired_integration_leases array")?;
        ensure!(exp_int.len() == 1 && exp_int[0]["task_id"] == "T-INT-EXP");
        Ok(())
    })
}

/// Every finished task waits for a while, so that is nothing to warn about.
// @spec WCTL-DOC-002, WCTL-DOC-003
#[test]
fn a_task_that_only_waits_for_a_review_is_listed_without_a_warning() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-1", "t-1.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-1", "--agent", "author"])?;
        commit_task_file(&repo.with_file_name("wt-t-1"), "T-1", "rev\n")?;
        let claim = identity::of(repo, "T-1")?;
        let finish = ["finish", "T-1", "--agent", "author", "--summary", "done"];
        ok(repo, WORKCTL, &[&finish[..], &["--claim", &claim]].concat())?;

        let json = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json", "--strict"])?)?;
        ensure!(json["schema_version"] == 2, "{json:#}");
        ensure!(
            json["healthy"] == true && json["warning_count"] == 0,
            "{json:#}"
        );
        let waiting = &json["leases"]["unintegrated_in_review_tasks"];
        ensure!(waiting[0]["task_id"] == "T-1", "{json:#}");
        Ok(())
    })
}

// @spec WCTL-DOC-001
#[test]
fn doctor_is_strictly_read_only_preserving_db_mtime_contents_and_missing_db() -> Result<()> {
    temp_repo(false, |repo| {
        let db_path = repo.join(".git").join("workctl.db");
        ensure!(!db_path.exists());
        let out = run(repo, WORKCTL, &["doctor", "--json"])?;
        ensure!(!out.status.success(), "doctor should fail before init");
        let stderr = String::from_utf8(out.stderr)?;
        ensure!(
            stderr.contains("workctl init"),
            "expected init hint, got: {stderr}"
        );
        ensure!(
            !db_path.exists(),
            "doctor must never create a missing workctl.db"
        );
        Ok(())
    })?;

    temp_repo(true, |repo| {
        add_task(repo, "T-RO", "t-ro.txt", "")?;
        ok(repo, WORKCTL, &["claim", "T-RO", "--agent", "alpha"])?;

        // Checkpoint WAL and drop optional table to also prove zero schema migration.
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute("DROP TABLE integration_leases", [])?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        drop(conn);

        let db_path = repo.join(".git").join("workctl.db");
        let meta_before = fs::metadata(&db_path)?;
        let mtime_before = meta_before.modified()?;
        let len_before = meta_before.len();
        let fp_before = db_fingerprint(repo)?;

        let json_a = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        let json_b = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        ensure!(json_a["findings"] == json_b["findings"]);
        ensure!(json_a["dag"] == json_b["dag"]);
        ensure!(json_a["worktrees"] == json_b["worktrees"]);
        ensure!(json_a["leases"] == json_b["leases"]);

        let meta_after = fs::metadata(&db_path)?;
        ensure!(
            meta_after.modified()? == mtime_before,
            "workctl doctor must not modify workctl.db mtime"
        );
        ensure!(
            meta_after.len() == len_before,
            "workctl doctor must not modify workctl.db size"
        );
        ensure!(
            db_fingerprint(repo)? == fp_before,
            "workctl doctor must not mutate tasks or events"
        );

        let conn = Connection::open(&db_path)?;
        let table_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params!["integration_leases"],
            |r| r.get(0),
        )?;
        ensure!(
            table_count == 0,
            "doctor must not migrate missing integration_leases table"
        );
        Ok(())
    })
}

/// Git keeps a new checkout locked until its files are there, and writes the index last. A claim holds
/// the lease lock meanwhile. Without one, only looking again shows whether anybody is still at it.
// @spec WCTL-DOC-005
#[test]
fn a_checkout_without_an_index_is_not_called_changed() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = repo.with_file_name("by-hand");
        let place = tree.to_string_lossy();
        let add = ["worktree", "add", "-b", "by-hand", "--no-checkout", &place];
        ok(repo, "git", &add)?;
        write_file(repo, ".git/worktrees/by-hand/locked", "initializing\n")?;

        let seen = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        ensure!(seen["worktrees"]["dirty_worktrees"] == serde_json::json!([]));
        let reason = seen["worktrees"]["unreadable_worktrees"][0]["reason"]
            .as_str()
            .with_context(|| format!("{seen:#}"))?;
        ensure!(
            reason.contains("look again") && reason.contains("--no-checkout"),
            "{reason}"
        );

        let lock = File::open(repo.join(".git/workctl-lease.lock"))?;
        lock.lock()?;
        let seen = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        lock.unlock()?;
        ensure!(
            seen["worktrees"]["unreadable_worktrees"] == serde_json::json!([]),
            "{seen:#}"
        );

        // Somebody can lock a complete checkout too. Then its changes are real.
        ok(&tree, "git", &["reset", "--hard"])?;
        write_file(&tree, "base.txt", "changed\n")?;
        let seen = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
        ensure!(
            seen["worktrees"]["dirty_worktrees"][0]["branch"] == "by-hand",
            "{seen:#}"
        );
        Ok(())
    })
}

/// A checkout can disappear after `doctor` has looked into it. Here it does so while Git looks into the
/// next one: Git asks a filter there whether a file with a new time has changed.
// @spec WCTL-DOC-005
#[test]
fn a_checkout_that_disappears_while_doctor_looks_is_left_out() -> Result<()> {
    temp_repo(true, |repo| {
        let root = repo.parent().context("no parent")?;
        for name in ["a-leaving", "b-staying"] {
            let place = root.join(name).to_string_lossy().into_owned();
            ok(repo, "git", &["worktree", "add", "-b", name, &place])?;
        }
        let leaving = root.join("a-leaving");
        let staying = root.join("b-staying");
        commit_task_file(&staying, "T-1", "same\n")?;
        write_file(&leaving, "new.txt", "new\n")?;
        let dirty = || -> Result<Value> {
            let seen = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
            ensure!(
                seen["worktrees"]["unreadable_worktrees"] == serde_json::json!([]),
                "{seen:#}"
            );
            Ok(seen["worktrees"]["dirty_worktrees"].clone())
        };
        let before = dirty()?;
        ensure!(before[0]["branch"] == "a-leaving", "{before:#}");

        write_file(
            root,
            "leave.sh",
            "cd \"$(dirname \"$0\")\" && [ -d a-leaving ] && mv a-leaving left\ncat\n",
        )?;
        let script = root.join("leave.sh").to_string_lossy().replace('\\', "/");
        let clean = format!("sh '{script}'");
        ok(repo, "git", &["config", "filter.leave.clean", &clean])?;
        write_file(repo, ".git/info/attributes", "t-1.txt filter=leave\n")?;
        let file = File::options().write(true).open(staying.join("t-1.txt"))?;
        file.set_modified(SystemTime::now() - std::time::Duration::from_secs(3600))?;
        drop(file);

        let after = dirty()?;
        ensure!(root.join("left").is_dir(), "the filter did not run");
        ensure!(after == serde_json::json!([]), "{after:#}");
        Ok(())
    })
}

/// A publication moves the target branch first and updates its checkout right after that.
// @spec WCTL-DOC-005
#[test]
fn a_target_checkout_that_a_publication_updates_is_explained() -> Result<()> {
    temp_repo(true, |repo| {
        let base = ok(repo, "git", &["rev-parse", "HEAD"])?;
        ok(repo, "git", &["switch", "-c", "candidate"])?;
        commit_task_file(repo, "T-1", "new\n")?;
        ok(repo, "git", &["switch", "main"])?;
        let marker = format!("refs/workctl/pending-main/{}", base.trim());
        for name in ["refs/heads/main", &marker] {
            ok(repo, "git", &["update-ref", name, "candidate"])?;
        }
        let detail = || -> Result<String> {
            let seen = parse_doctor_json(&ok(repo, WORKCTL, &["doctor", "--json"])?)?;
            let findings = seen["findings"].as_array().context("findings")?;
            let found = findings.iter().find(|one| one["code"] == "worktree_dirty");
            let detail = found.and_then(|one| one["detail"].as_str());
            Ok(detail.with_context(|| format!("{seen:#}"))?.to_owned())
        };
        let shown = detail()?;
        ensure!(
            shown.contains("a publication is updating it") && shown.contains("look again"),
            "{shown}"
        );
        ok(repo, "git", &["update-ref", "-d", &marker])?;
        let shown = detail()?;
        ensure!(shown.ends_with("has uncommitted changes"), "{shown}");
        Ok(())
    })
}
