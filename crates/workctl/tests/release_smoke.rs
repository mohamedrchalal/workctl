//! The main flows with the real clock and no fault points, so that `cargo test --release` covers
//! the binary that people would install. The larger suites need a debug build.

#[path = "../src/command.rs"]
mod command;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const CONFIG: &str = "schema_version = 1\nprofile = \"generic\"\nchecks = [[\"git\", \"config\", \"ran.check\", \"yes\"]]\n";

/// A disposable repository with one configured check and one task.
struct Bench {
    root: PathBuf,
    repo: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command::at(Some(dir), "git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn run(dir: &Path, claim: Option<&str>, args: &[&str]) -> Result<Output> {
    let mut cmd = command::at(Some(dir), WORKCTL);
    cmd.args(args)
        .env_remove("WORKCTL_CLAIM")
        .env_remove("WORKCTL_FIXTURE_NOW")
        .env_remove("WORKCTL_FIXTURE_FAULT");
    if let Some(claim) = claim {
        cmd.env("WORKCTL_CLAIM", claim);
    }
    cmd.output().with_context(|| format!("launch {args:?}"))
}

fn ok(dir: &Path, claim: Option<&str>, args: &[&str]) -> Result<String> {
    let out = run(dir, claim, args)?;
    ensure!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn refused(dir: &Path, claim: Option<&str>, args: &[&str], part: &str) -> Result<()> {
    let out = run(dir, claim, args)?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.code() == Some(1) && error.contains(part),
        "{args:?} should be refused with `{part}`, got {:?}: {error}",
        out.status.code()
    );
    Ok(())
}

impl Bench {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root =
            std::env::temp_dir().join(format!("workctl smoke {}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let bench = Self {
            repo: root.join("repo"),
            root,
        };
        let repo = &bench.repo;
        fs::create_dir(repo)?;
        git(repo, &["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Smoke test"),
            ("user.email", "smoke@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(repo, &["config", "--local", key, value])?;
        }
        fs::write(repo.join(".gitignore"), ".worktree-lease.json\n")?;
        fs::write(repo.join("app.txt"), "one\n")?;
        fs::write(repo.join("workctl.toml"), CONFIG)?;
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-qm", "base"])?;
        ok(repo, None, &["init", "--target", "main"])?;
        ok(
            repo,
            None,
            &[
                "add",
                "APP-1",
                "--segment",
                "app",
                "--title",
                "Edit",
                "--scope",
                "app.txt",
            ],
        )?;
        Ok(bench)
    }

    /// Claims `APP-1` for `ada` and returns the identity and the checkout.
    fn claim(&self) -> Result<(String, PathBuf)> {
        let args = ["claim", "APP-1", "--agent", "ada", "--json"];
        let doc: Value = serde_json::from_str(&ok(&self.repo, None, &args)?)?;
        let identity = doc["claim"].as_str().context("identity")?;
        let tree = doc["worktree_path"].as_str().context("worktree")?;
        Ok((identity.to_owned(), PathBuf::from(tree)))
    }

    fn inspect(&self) -> Result<Value> {
        let shown = ok(&self.repo, None, &["recover", "APP-1", "--json"])?;
        Ok(serde_json::from_str(&shown)?)
    }

    /// Commits the edit, submits it, and takes it through review to publication.
    fn deliver(&self, agent: &str, identity: &str, tree: &Path) -> Result<()> {
        git(tree, &["add", "app.txt"])?;
        ok(tree, Some(identity), &["verify-write"])?;
        git(tree, &["commit", "-qm", "edit"])?;
        let finish = ["finish", "APP-1", "--agent", agent, "--summary", "done"];
        ok(&self.repo, Some(identity), &finish)?;
        let shown = ok(
            &self.repo,
            None,
            &["integrate", "claim", "APP-1", "--agent", "rita"],
        )?;
        ensure!(shown.contains("APP-1"), "{shown}");

        let review = |verb| {
            [
                "integrate",
                verb,
                "APP-1",
                "--agent",
                "rita",
                "--fence",
                "1",
            ]
        };
        refused(tree, None, &review("verify"), "workctl trust")?;
        ensure!(git(&self.repo, &["config", "--get", "ran.check"]).is_err());
        let shown = ok(&self.repo, None, &["trust"])?;
        let digest = shown
            .split_whitespace()
            .find(|word| word.len() >= 40 && word.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("digest")?;
        ok(&self.repo, None, &["trust", "--accept", digest])?;
        ok(tree, None, &review("verify"))?;
        ensure!(git(&self.repo, &["config", "--get", "ran.check"])? == "yes");
        ok(&self.repo, None, &review("publish"))?;

        ensure!(fs::read(self.repo.join("app.txt"))? == b"two\n");
        ensure!(git(&self.repo, &["status", "--porcelain"])?.is_empty());
        ensure!(git(&self.repo, &["log", "-1", "--format=%s"])? == "edit");
        ok(&self.repo, None, &["doctor", "--strict"])?;
        Ok(())
    }
}

// @spec WCTL-LEASE-002, WCTL-INT-002, WCTL-INT-003, WCTL-TRUST-001
#[test]
fn a_task_goes_from_claim_to_publication() -> Result<()> {
    let bench = Bench::new()?;
    let (identity, tree) = bench.claim()?;
    fs::write(tree.join("app.txt"), "two\n")?;
    refused(&tree, None, &["verify-write"], "WORKCTL_CLAIM")?;
    bench.deliver("ada", &identity, &tree)
}

// @spec WCTL-REC-002, WCTL-REC-003, WCTL-LEASE-004
#[test]
fn interrupted_work_is_kept_and_delivered_by_the_next_owner() -> Result<()> {
    let bench = Bench::new()?;
    let (old, tree) = bench.claim()?;
    fs::write(tree.join("app.txt"), "two\n")?;
    // There is no fixture clock here, so the lease is made to have expired.
    let changed = Connection::open(bench.repo.join(".git/workctl.db"))?.execute(
        "UPDATE tasks SET lease_expires_at = 1 WHERE id = 'APP-1'",
        [],
    )?;
    ensure!(changed == 1);

    let claim = ["claim", "APP-1", "--agent", "bob"];
    refused(&bench.repo, None, &claim, "unfinished work")?;
    let doc = bench.inspect()?;
    ensure!(doc["status"] == "recovery_required", "{doc:#}");
    let state = doc["state_digest"].as_str().context("state")?;
    let resumed = ok(
        &bench.repo,
        None,
        &[
            "recover", "APP-1", "--resume", "--agent", "bob", "--fence", "1", "--state", state,
            "--reason", "stopped", "--json",
        ],
    )?;
    let doc: Value = serde_json::from_str(&resumed)?;
    let new = doc["claim"].as_str().context("identity")?;
    ensure!(fs::read(tree.join("app.txt"))? == b"two\n");
    let renew = ["heartbeat", "APP-1", "--agent", "ada"];
    refused(&bench.repo, Some(&old), &renew, "stale claim")?;
    bench.deliver("bob", new, &tree)
}

/// Test switches in the environment must not reach a binary that people use.
#[cfg(not(debug_assertions))]
#[test]
fn a_release_build_ignores_the_fixture_clock_and_fault_points() -> Result<()> {
    let bench = Bench::new()?;
    let out = command::at(Some(&bench.repo), WORKCTL)
        .args(["claim", "APP-1", "--agent", "ada", "--json"])
        .env("WORKCTL_FIXTURE_NOW", "1")
        .env("WORKCTL_FIXTURE_FAULT", "before-commit")
        .output()?;
    ensure!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout)?;
    let expires = doc["lease_expires_at"].as_u64().context("expiry")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    ensure!(
        expires > now,
        "the lease expires at {expires}, now is {now}"
    );
    Ok(())
}
