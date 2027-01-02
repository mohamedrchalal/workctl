//! End-to-end CLI integration tests for authoritative read-only readiness explanations
//! (`workctl ready`, `workctl explain`) and 1-to-1 parity with `workctl claim` and `workctl summary`.

#[path = "support/command.rs"]
mod command;
#[path = "support/fingerprint.rs"]
mod fingerprint;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/repository.rs"]
mod repository;
#[path = "support/review.rs"]
mod review;
#[path = "support/runner.rs"]
mod runner;

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::Value;

use runner::{ok, run};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn fail(dir: &Path, bin: &str, args: &[&str]) -> Result<String> {
    let out = run(dir, bin, args)?;
    ensure!(
        !out.status.success(),
        "{bin} {args:?} unexpectedly succeeded: stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(String::from_utf8(out.stderr)?)
}

fn temp_repo(init_db: bool, test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let root = folder::create("workctl-readiness")?;
    let repo = root.join("repo");
    repository::create(&repo, "main", "")?;
    fs::write(repo.join(".gitignore"), ".worktree-lease.json\n")?;
    fs::write(repo.join("base.txt"), "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "initial base"])?;
    if init_db {
        ok(&repo, WORKCTL, &["init"])?;
    }
    test(&repo)
}

fn add_task(repo: &Path, id: &str, scope: &str, depends: &str, hotspot: bool) -> Result<()> {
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
    if hotspot {
        args.push("--hotspot");
    }
    ok(repo, WORKCTL, &args)?;
    Ok(())
}

// @spec WCTL-READY-001, WCTL-READY-002
#[test]
fn ready_and_explain_are_strictly_read_only_and_do_not_create_missing_db() -> Result<()> {
    temp_repo(false, |repo| {
        let db_path = repo.join(".git").join("workctl.db");
        ensure!(!db_path.exists());
        let err_ready = fail(repo, WORKCTL, &["ready", "--json"])?;
        ensure!(
            err_ready.contains("workctl init"),
            "expected init hint, got: {err_ready}"
        );
        let err_explain = fail(repo, WORKCTL, &["explain", "T-001", "--json"])?;
        ensure!(
            err_explain.contains("workctl init"),
            "expected init hint, got: {err_explain}"
        );
        ensure!(
            !db_path.exists(),
            "read-only commands must never create workctl.db"
        );
        Ok(())
    })
}

fn verify_ready_and_summary_parity(repo: &Path) -> Result<()> {
    let legacy_ready = ok(repo, WORKCTL, &["ready"])?;
    ensure!(
        legacy_ready == "T-READY | READY | segment=workctl | T-READY | scope=crates/ready/**\n",
        "unexpected legacy ready output:\n{legacy_ready}"
    );
    let summary_out = ok(repo, WORKCTL, &["summary"])?;
    ensure!(
        summary_out.contains("queue | T-READY | READY | segment=workctl | T-READY\n"),
        "summary queue mismatch:\n{summary_out}"
    );
    for blocked_id in ["T-DEP-BLOCKED", "T-SCOPE-BLOCKED", "T-HOTSPOT-BLOCKED"] {
        ensure!(
            !summary_out.contains(&format!("queue | {blocked_id} |")),
            "{blocked_id} must not appear in summary queue:\n{summary_out}"
        );
    }
    Ok(())
}

fn verify_individual_blocker_explanations(repo: &Path) -> Result<()> {
    let ready_json: Value =
        serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-READY", "--json"])?)?;
    ensure!(ready_json["claimable"] == true && ready_json["status"] == "ready");
    ensure!(ready_json["blockers"].as_array().is_some_and(Vec::is_empty));

    let dep_json: Value = serde_json::from_str(&ok(
        repo,
        WORKCTL,
        &["ready", "--task", "T-DEP-BLOCKED", "--json"],
    )?)?;
    ensure!(dep_json["claimable"] == false);
    ensure!(dep_json["blockers"][0]["kind"] == "dependency");
    ensure!(dep_json["blockers"][0]["task_id"] == "T-HOLDER");
    ensure!(dep_json["blockers"][0]["state"] == "claimed");
    ensure!(dep_json["blockers"][0]["agent"] == "alpha");

    let scope_json: Value = serde_json::from_str(&ok(
        repo,
        WORKCTL,
        &["explain", "T-SCOPE-BLOCKED", "--json"],
    )?)?;
    ensure!(scope_json["claimable"] == false);
    ensure!(scope_json["blockers"][0]["kind"] == "scope");
    ensure!(scope_json["blockers"][0]["task_id"] == "T-HOLDER");
    ensure!(scope_json["blockers"][0]["lease_kind"] == "task");
    ensure!(scope_json["blockers"][0]["agent"] == "alpha");
    ensure!(
        scope_json["blockers"][0]["lease_remaining_seconds"]
            .as_i64()
            .is_some_and(|ttl| ttl > 0)
    );
    ensure!(scope_json["blockers"][0]["overlaps"][0]["task_scope"] == "crates/shared/src/*.rs");
    ensure!(scope_json["blockers"][0]["overlaps"][0]["conflicting_scope"] == "crates/shared/**");

    let hotspot_json: Value = serde_json::from_str(&ok(
        repo,
        WORKCTL,
        &["explain", "T-HOTSPOT-BLOCKED", "--json"],
    )?)?;
    ensure!(hotspot_json["claimable"] == false);
    ensure!(hotspot_json["blockers"][0]["kind"] == "hotspot");
    ensure!(hotspot_json["blockers"][0]["task_id"] == "T-HOLDER");
    ensure!(hotspot_json["blockers"][0]["agent"] == "alpha");
    Ok(())
}

fn verify_deterministic_all_output(repo: &Path) -> Result<()> {
    let all_json_a: Value =
        serde_json::from_str(&ok(repo, WORKCTL, &["ready", "--all", "--json"])?)?;
    let all_json_b: Value =
        serde_json::from_str(&ok(repo, WORKCTL, &["ready", "--all", "--json"])?)?;
    let extract_ids = |val: &Value| -> Result<Vec<String>> {
        Ok(val["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .filter_map(|t| t["id"].as_str().map(str::to_owned))
            .collect())
    };
    let ids_a = extract_ids(&all_json_a)?;
    let ids_b = extract_ids(&all_json_b)?;
    ensure!(
        ids_a
            == vec![
                "T-DEP-BLOCKED",
                "T-HOLDER",
                "T-HOTSPOT-BLOCKED",
                "T-READY",
                "T-SCOPE-BLOCKED",
            ],
        "unexpected sorted IDs: {ids_a:?}"
    );
    ensure!(ids_a == ids_b && all_json_a["include_all"] == true);

    let all_text = ok(repo, WORKCTL, &["ready", "--all"])?;
    ensure!(all_text.contains("T-SCOPE-BLOCKED | BLOCKED"));
    ensure!(all_text.contains("[scope] T-HOLDER"));
    ensure!(all_text.contains("[hotspot] T-HOLDER"));
    let explain_text = ok(repo, WORKCTL, &["explain", "T-SCOPE-BLOCKED"])?;
    ensure!(explain_text.contains("claimable:     false"));
    ensure!(explain_text.contains("crates/shared/src/*.rs overlaps crates/shared/**"));
    Ok(())
}

// @spec WCTL-READY-001, WCTL-READY-002, WCTL-READY-003
#[test]
fn ready_explain_and_claim_agree_on_ready_dependency_scope_and_hotspot_blockers() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-READY", "crates/ready/**", "", false)?;
        add_task(repo, "T-HOLDER", "crates/shared/**", "", true)?;
        add_task(repo, "T-DEP-BLOCKED", "crates/dep/**", "T-HOLDER", false)?;
        add_task(repo, "T-SCOPE-BLOCKED", "crates/shared/src/*.rs", "", false)?;
        add_task(repo, "T-HOTSPOT-BLOCKED", "Cargo.toml", "", true)?;

        ok(repo, WORKCTL, &["claim", "T-HOLDER", "--agent", "alpha"])?;
        let before = fingerprint::of(repo)?;

        verify_ready_and_summary_parity(repo)?;
        verify_individual_blocker_explanations(repo)?;
        verify_deterministic_all_output(repo)?;

        ensure!(
            fingerprint::of(repo)? == before,
            "read-only commands mutated workctl.db"
        );
        ensure!(
            !repo.with_file_name("wt-t-ready").exists(),
            "read-only commands must not create worktrees"
        );

        for blocked_id in [
            "T-HOLDER",
            "T-DEP-BLOCKED",
            "T-SCOPE-BLOCKED",
            "T-HOTSPOT-BLOCKED",
        ] {
            let err = fail(repo, WORKCTL, &["claim", blocked_id, "--agent", "beta"])?;
            ensure!(!err.is_empty());
        }
        ok(repo, WORKCTL, &["claim", "T-READY", "--agent", "beta"])?;
        Ok(())
    })
}

// @spec WCTL-READY-001, WCTL-READY-003
#[test]
fn expired_conflicting_lease_is_not_reported_as_blocked_and_matches_claim() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-OLD", "crates/overlap/**", "", true)?;
        add_task(repo, "T-NEW", "crates/overlap/src/**", "", true)?;

        ok(repo, WORKCTL, &["claim", "T-OLD", "--agent", "stale-agent"])?;

        // Force T-OLD's lease into the past so it is expired.
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute(
            "UPDATE tasks SET lease_expires_at = 1 WHERE id = 'T-OLD'",
            [],
        )?;
        drop(conn);

        let before = fingerprint::of(repo)?;

        // T-NEW must NOT be falsely blocked by T-OLD's expired scope/hotspot lease.
        let new_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-NEW", "--json"])?)?;
        ensure!(new_json["claimable"] == true, "got:\n{new_json}");
        ensure!(new_json["blockers"].as_array().is_some_and(Vec::is_empty));

        // T-OLD itself is expired-reclaimable.
        let old_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-OLD", "--json"])?)?;
        ensure!(old_json["claimable"] == true);
        ensure!(old_json["expired"] == true);
        ensure!(old_json["status"] == "expired_reclaimable");

        // DB was not mutated (expired lease row stays untouched by read-only explain).
        ensure!(fingerprint::of(repo)? == before);

        // Matches `claim` 1-to-1: claiming T-NEW succeeds!
        ok(repo, WORKCTL, &["claim", "T-NEW", "--agent", "fresh-agent"])?;
        Ok(())
    })
}

// @spec WCTL-READY-001, WCTL-READY-003
#[test]
fn open_integration_lease_blocks_overlapping_scope_until_released_matching_claim() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-REV", "rev.txt", "", false)?;
        add_task(repo, "T-WAIT", "rev.txt", "", false)?;

        ok(repo, WORKCTL, &["claim", "T-REV", "--agent", "author"])?;
        let wt = repo.with_file_name("wt-t-rev");
        fs::write(wt.join("rev.txt"), "review commit\n")?;
        ok(&wt, "git", &["add", "rev.txt"])?;
        ok(&wt, "git", &["commit", "-m", "rev change"])?;
        ok(
            repo,
            WORKCTL,
            &[
                "finish",
                "T-REV",
                "--agent",
                "author",
                "--summary",
                "done",
                "--claim",
                &identity::of(repo, "T-REV")?,
            ],
        )?;
        ok(
            repo,
            WORKCTL,
            &["integrate", "claim", "T-REV", "--agent", "reviewer-1"],
        )?;

        let blocked_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-WAIT", "--json"])?)?;
        ensure!(blocked_json["claimable"] == false);
        ensure!(blocked_json["blockers"][0]["kind"] == "scope");
        ensure!(blocked_json["blockers"][0]["task_id"] == "T-REV");
        ensure!(blocked_json["blockers"][0]["lease_kind"] == "integration");
        ensure!(blocked_json["blockers"][0]["agent"] == "reviewer-1");
        ensure!(blocked_json["blockers"][0]["integration_phase"] == "claimed");

        // Claim rejects identically while the integration lease is live.
        let err = fail(repo, WORKCTL, &["claim", "T-WAIT", "--agent", "author-2"])?;
        ensure!(
            err.contains("scope conflict") && err.contains("integration"),
            "unexpected claim error: {err}"
        );

        // Releasing the integration lease unblocks T-WAIT in both explain and claim.
        ok(
            repo,
            WORKCTL,
            &[
                "integrate",
                "release",
                "T-REV",
                "--agent",
                "reviewer-1",
                "--fence",
                "1",
            ],
        )?;
        let unblocked_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-WAIT", "--json"])?)?;
        ensure!(unblocked_json["claimable"] == true);
        ensure!(
            unblocked_json["blockers"]
                .as_array()
                .is_some_and(Vec::is_empty)
        );
        ok(repo, WORKCTL, &["claim", "T-WAIT", "--agent", "author-2"])?;
        Ok(())
    })
}

/// workctl writes no such values itself. A damaged ledger can hold them.
// @spec WCTL-READY-003
#[test]
fn a_damaged_review_stops_the_others_unless_it_is_closed() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-REV", "rev.txt", "", false)?;
        add_task(repo, "T-NEXT", "next.txt", "", false)?;
        ok(repo, WORKCTL, &["claim", "T-REV", "--agent", "author"])?;
        let wt = repo.with_file_name("wt-t-rev");
        fs::write(wt.join("rev.txt"), "review commit\n")?;
        ok(&wt, "git", &["add", "rev.txt"])?;
        ok(&wt, "git", &["commit", "-m", "rev change"])?;
        let claim = identity::of(repo, "T-REV")?;
        let finish = ["finish", "T-REV", "--agent", "author", "--summary", "done"];
        ok(repo, WORKCTL, &[&finish[..], &["--claim", &claim]].concat())?;
        let review = ["integrate", "claim", "T-REV", "--agent", "rita"];
        ok(repo, WORKCTL, &review)?;

        let ledger = Connection::open(repo.join(".git").join("workctl.db"))?;
        ledger.pragma_update(None, "ignore_check_constraints", true)?;
        ledger.execute("UPDATE integration_leases SET expires_at = 'damaged'", [])?;
        let enter = |phase: &str| {
            let set = format!("UPDATE integration_leases SET phase = {phase}");
            ledger.execute(&set, [])
        };
        let look: [&[&str]; 5] = [
            &["summary"],
            &["ready", "--all"],
            &["explain", "T-NEXT"],
            &["doctor"],
            &["gc-worktrees"],
        ];
        let claim_next = ["claim", "T-NEXT", "--agent", "bob"];
        // Nobody can tell whether the review still blocks the others.
        let unclear = "not known whether the review of `T-REV` is still open";
        for (phase, says) in [
            ("'claimed'", "expires_at"),
            ("'checking'", "expires_at"),
            ("'verified'", "expires_at"),
            ("'claiXed'", unclear),
            ("CAST('released' AS BLOB)", unclear),
        ] {
            enter(phase)?;
            for args in look.into_iter().chain([&claim_next[..]]) {
                let error = fail(repo, WORKCTL, args)?;
                ensure!(error.contains(says), "{phase} {args:?}: {error}");
            }
        }
        ensure!(!repo.with_file_name("wt-t-next").exists());
        for phase in ["'released'", "'published'"] {
            enter(phase)?;
            for args in look {
                ok(repo, WORKCTL, args).with_context(|| phase)?;
            }
        }
        ok(repo, WORKCTL, &claim_next)?;
        Ok(())
    })
}

// @spec WCTL-READY-002
#[test]
fn ready_state_is_distinct_from_being_able_to_claim_now() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-HOLD", "src/**", "", false)?;
        add_task(repo, "T-WAIT", "src/a.rs", "", false)?;
        let fields = || -> Result<Vec<String>> {
            let status = ok(repo, WORKCTL, &["status"])?;
            let row = status
                .lines()
                .find(|line| line.starts_with("T-WAIT |"))
                .context("missing T-WAIT")?;
            Ok(row
                .split('|')
                .map(|field| field.trim().to_owned())
                .collect())
        };
        let free = fields()?;
        ensure!(
            free.len() == 9 && free[1] == "ready" && free[5] == "-",
            "{free:?}"
        );
        ok(repo, WORKCTL, &["claim", "T-HOLD", "--agent", "ben"])?;
        let mut blocked = free.clone();
        blocked[5] = "BLOCKED".to_owned();
        ensure!(
            fields()? == blocked,
            "status still makes T-WAIT look available"
        );
        let text = ok(repo, WORKCTL, &["ready"])?;
        ensure!(
            text.starts_with("No ready tasks.\n1 task in state ready is blocked."),
            "{text}"
        );
        ensure!(
            text.contains("ready means queued")
                && text.contains("only tasks you can claim now")
                && !text.contains("T-WAIT")
                && !text.contains("T-HOLD"),
            "{text}"
        );
        let all = ok(repo, WORKCTL, &["ready", "--all"])?;
        ensure!(
            all.contains("T-WAIT | BLOCKED") && all.contains("[scope] T-HOLD"),
            "{all}"
        );
        let json: Value = serde_json::from_str(&ok(repo, WORKCTL, &["ready", "--json"])?)?;
        ensure!(json["tasks"] == serde_json::json!([]));
        let one: Value = serde_json::from_str(&ok(
            repo,
            WORKCTL,
            &["ready", "--task", "T-WAIT", "--json"],
        )?)?;
        ensure!(one["state"] == "ready" && one["status"] == "blocked" && one["claimable"] == false);

        let claim = identity::of(repo, "T-HOLD")?;
        ok(
            repo,
            WORKCTL,
            &[
                "block", "T-HOLD", "--agent", "ben", "--claim", &claim, "--reason", "waiting",
            ],
        )?;
        ensure!(fields()? == free);
        ensure!(
            ok(repo, WORKCTL, &["ready"])?
                == "T-WAIT | READY | segment=workctl | T-WAIT | scope=src/a.rs\n"
        );
        Ok(())
    })
}

// @spec WCTL-READY-002, WCTL-SUM-001
#[test]
fn an_empty_queue_says_what_is_blocked_and_what_waits_for_a_review() -> Result<()> {
    temp_repo(true, |repo| {
        ensure!(ok(repo, WORKCTL, &["ready"])?.trim() == "No ready tasks.");
        add_task(repo, "T-REV", "rev.txt", "", false)?;
        add_task(repo, "T-NEXT", "next.txt", "T-REV", false)?;
        add_task(repo, "T-LAST", "last.txt", "T-NEXT", false)?;
        ok(repo, WORKCTL, &["claim", "T-REV", "--agent", "author"])?;
        let wt = repo.with_file_name("wt-t-rev");
        fs::write(wt.join("rev.txt"), "review commit\n")?;
        ok(&wt, "git", &["add", "rev.txt"])?;
        ok(&wt, "git", &["commit", "-m", "rev change"])?;
        let blocked = "2 tasks in state ready are blocked. `workctl ready --all` says why.";
        let meaning = "In `workctl status`, ready means queued. `workctl ready` lists only tasks you can claim now.";
        ensure!(
            ok(repo, WORKCTL, &["ready"])?.trim()
                == format!("No ready tasks.\n{blocked}\n{meaning}")
        );

        let claim = identity::of(repo, "T-REV")?;
        let finish = ["finish", "T-REV", "--agent", "author", "--summary", "done"];
        ok(repo, WORKCTL, &[&finish[..], &["--claim", &claim]].concat())?;
        let waiting = "Waiting for a review: T-REV";
        let shown = ok(repo, WORKCTL, &["ready"])?;
        ensure!(
            shown.trim() == format!("No ready tasks.\n{blocked}\n{waiting}\n{meaning}"),
            "{shown}"
        );
        let summary = ok(repo, WORKCTL, &["summary"])?;
        ensure!(
            summary.contains("review | T-REV | WAITING |")
                && summary.contains("blocked | 2 of 2 ready cannot be claimed now"),
            "{summary}"
        );

        // Somebody reviews it now.
        let review = ["integrate", "claim", "T-REV", "--agent", "rita"];
        ok(repo, WORKCTL, &review)?;
        ensure!(!ok(repo, WORKCTL, &["ready"])?.contains("Waiting"));
        ensure!(!ok(repo, WORKCTL, &["summary"])?.contains("WAITING"));
        Ok(())
    })
}

// @spec WCTL-READY-001, WCTL-READY-002
#[test]
fn non_claimable_states_explain_state_and_blocked_queue_conflicts() -> Result<()> {
    temp_repo(true, |repo| {
        add_task(repo, "T-DONE", "crates/done/**", "", false)?;
        add_task(repo, "T-BLK", "crates/blk/**", "T-MISSING", false)?;

        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute("UPDATE tasks SET state = 'done' WHERE id = 'T-DONE'", [])?;
        conn.execute("UPDATE tasks SET state = 'blocked' WHERE id = 'T-BLK'", [])?;
        drop(conn);

        let done_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-DONE", "--json"])?)?;
        ensure!(done_json["claimable"] == false);
        ensure!(done_json["status"] == "done");
        ensure!(done_json["blockers"][0]["kind"] == "state");
        ensure!(done_json["blockers"][0]["state"] == "done");

        let blk_json: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["explain", "T-BLK", "--json"])?)?;
        ensure!(blk_json["claimable"] == false);
        ensure!(blk_json["status"] == "blocked");
        ensure!(blk_json["blockers"][0]["kind"] == "state");
        ensure!(blk_json["blockers"][0]["state"] == "blocked");
        ensure!(blk_json["blockers"][1]["kind"] == "dependency");
        ensure!(blk_json["blockers"][1]["task_id"] == "T-MISSING");
        ensure!(blk_json["blockers"][1]["state"] == "missing");

        // Verify legacy DB without integration_leases table stays readable without migration.
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        conn.execute("DROP TABLE integration_leases", [])?;
        drop(conn);

        let ready_out: Value =
            serde_json::from_str(&ok(repo, WORKCTL, &["ready", "--all", "--json"])?)?;
        ensure!(ready_out["tasks"].as_array().map(Vec::len) == Some(2));
        let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
        let table_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params!["integration_leases"],
            |r| r.get(0),
        )?;
        ensure!(
            table_count == 0,
            "ready must not migrate missing integration_leases table"
        );
        Ok(())
    })
}
