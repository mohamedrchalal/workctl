//! CLI coverage for the read-only `workctl summary` dashboard.

#[path = "../src/command.rs"]
mod command;

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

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
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("workctl-summary-{}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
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
        Ok(())
    })
}
