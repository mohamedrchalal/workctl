//! CLI coverage for the read-only `workctl summary` dashboard.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Output;

use anyhow::{Context, Result, ensure};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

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

fn temp_repo(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let root = folder::create("workctl-summary")?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "Summary test"),
        ("user.email", "summary-tests@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        ok(&repo, "git", &["config", "--local", key, val])?;
    }
    write_file(&repo, ".gitignore", ".worktree-lease.json\n")?;
    write_file(&repo, "base.txt", "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "initial base"])?;
    ok(&repo, WORKCTL, &["init"])?;
    let result = test(&repo);
    let _cleanup = fs::remove_dir_all(&root);
    result
}

// @spec WCTL-SUM-001
#[test]
fn summary_command_reports_counts_leases_and_the_ready_queue() -> Result<()> {
    temp_repo(|repo| {
        ok(
            repo,
            WORKCTL,
            &[
                "add",
                "T-A",
                "--segment",
                "canon",
                "--title",
                "Record the ledger",
                "--scope",
                "crates/canon/**",
            ],
        )?;
        ok(
            repo,
            WORKCTL,
            &[
                "add",
                "T-B",
                "--segment",
                "workctl",
                "--title",
                "Hold the lease",
                "--scope",
                "crates/workctl/**",
            ],
        )?;
        ok(repo, WORKCTL, &["claim", "T-B", "--agent", "worker"])?;
        let before = ok(repo, WORKCTL, &["context", "T-A"])?;
        let out = ok(repo, WORKCTL, &["summary"])?;
        let after = ok(repo, WORKCTL, &["context", "T-A"])?;
        ensure!(before == after, "summary mutated task context:\n{after}");
        ensure!(
            out.contains(
                "states | ready=1 | claimed=1 | in_review=0 | done=0 | blocked=0 | total=2\n"
            ),
            "unexpected state counts:\n{out}"
        );
        ensure!(
            out.lines().any(|line| {
                line.starts_with("lease | T-B | agent=worker | fence=1 | ttl=")
                    && line.contains("s | branch=task/t-b | worktree=")
            }),
            "missing active lease:\n{out}"
        );
        ensure!(
            out.contains("integrate | (none)\n"),
            "expected no open integration leases:\n{out}"
        );
        ensure!(
            out.contains("queue | T-A | READY | segment=canon | Record the ledger\n"),
            "missing ready queue row:\n{out}"
        );
        ensure!(
            !out.lines().any(|line| line.starts_with("queue | T-B |")),
            "active lease must stay out of the ready queue:\n{out}"
        );
        ensure!(
            !out.contains("checks | "),
            "built-in checks need no approval:\n{out}"
        );
        Ok(())
    })
}

/// The line never costs the summary: not with a ledger from before settings, not with a file that
/// cannot be used, and it writes to none of them.
// @spec WCTL-SUM-001, WCTL-TRUST-001
#[test]
fn unapproved_checks_are_reported_without_running_or_writing_anything() -> Result<()> {
    const CHECKS: &str = "checks = [[\"git\", \"config\", \"ran.check\", \"yes\"]]\n";
    temp_repo(|repo| {
        let reported = |config: &str| -> Result<Vec<String>> {
            write_file(repo, "workctl.toml", config)?;
            ok(repo, "git", &["add", "workctl.toml"])?;
            ok(repo, "git", &["commit", "-qm", "configure"])?;
            let out = ok(repo, WORKCTL, &["summary"])?;
            ensure!(out.starts_with("states | "), "{out}");
            let found = out.lines().filter(|line| line.starts_with("checks | "));
            Ok(found.map(str::to_owned).collect())
        };
        let generic = "schema_version = 1\nprofile = \"generic\"\n";
        let own = format!("{generic}{CHECKS}");
        ensure!(reported(generic)?.is_empty(), "there is nothing to approve");
        let lines = reported(&own)?;
        ensure!(
            lines.len() == 1 && lines[0].contains("`workctl trust`"),
            "{lines:?}"
        );

        let ledger = repo.join(".git/workctl.db");
        let settings = || -> Result<i64> {
            let conn = rusqlite::Connection::open(&ledger)?;
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'settings'",
                [],
                |row| row.get(0),
            )?)
        };
        rusqlite::Connection::open(&ledger)?.execute_batch("DROP TABLE settings")?;
        ensure!(reported(&format!("{own}lease_minutes = 5\n"))?.len() == 1);
        ensure!(settings()? == 0, "summary upgraded the ledger");
        ensure!(reported("schema_version = 1\nprofile = \"none\"\n")?.is_empty());
        let ran = run(repo, "git", &["config", "--get", "ran.check"])?;
        ensure!(!ran.status.success(), "summary ran a check");

        fs::remove_file(&ledger)?;
        let out = run(repo, WORKCTL, &["summary"])?;
        ensure!(!out.status.success() && !ledger.exists(), "{out:?}");
        Ok(())
    })
}
