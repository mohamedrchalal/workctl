//! What callers see: a reader that stops early, such as `head`, and messages that scripts rely on.

#[path = "support/command.rs"]
mod command;
#[path = "support/review.rs"]
mod review;

use std::fs;
use std::io::pipe;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

/// A disposable repository with two branches and one task, `APP-1`.
struct Desk {
    root: PathBuf,
    repo: PathBuf,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let out = command::at(Some(dir), "git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

impl Desk {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root =
            std::env::temp_dir().join(format!("workctl output {}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let desk = Self {
            repo: root.join("repo"),
            root,
        };
        fs::create_dir(&desk.repo)?;
        git(&desk.repo, &["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Output test"),
            ("user.email", "output@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            git(&desk.repo, &["config", "--local", key, value])?;
        }
        fs::write(desk.repo.join(".gitignore"), ".worktree-lease.json\n")?;
        git(&desk.repo, &["add", "."])?;
        git(&desk.repo, &["commit", "-qm", "base"])?;
        git(&desk.repo, &["branch", "develop"])?;
        desk.ok(&["init"])?;
        desk.ok(&[
            "add",
            "APP-1",
            "--segment",
            "a",
            "--title",
            "T",
            "--scope",
            "a/**",
        ])?;
        Ok(desk)
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        let mut command = command::at(Some(&self.repo), WORKCTL);
        review::lend(&mut command, &self.repo, args)?;
        Ok(command.args(args).output()?)
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        ensure!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    /// Runs a command whose reader is gone before it starts. Returns its exit code and errors.
    fn unread(&self, args: &[&str]) -> Result<(Option<i32>, String)> {
        let (reader, writer) = pipe()?;
        drop(reader);
        let out = command::at(Some(&self.repo), WORKCTL)
            .args(args)
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .spawn()?
            .wait_with_output()?;
        Ok((
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }
}

// @spec WCTL-OUT-001
#[test]
fn a_reader_that_stops_early_does_not_fail_a_command() -> Result<()> {
    let desk = Desk::new()?;
    for args in [
        &["summary"][..],
        &["status"],
        &["ready", "--all"],
        &["ready", "--json"],
        &["explain", "APP-1"],
        &["context", "APP-1"],
        &["config"],
        &["config", "--json"],
        &["trust"],
        &["timeline"],
        &["doctor"],
        &["recover", "APP-1"],
        &["gc-worktrees"],
        &["integrate", "status"],
    ] {
        let (code, errors) = desk.unread(args)?;
        ensure!(
            code == Some(0) && errors.is_empty(),
            "{args:?}: {code:?} {errors}"
        );
    }
    Ok(())
}

/// `init` prints before it sets the target, so stopping at the first line used to skip the rest.
// @spec WCTL-OUT-001
#[test]
fn a_command_finishes_its_work_when_nobody_reads_the_output() -> Result<()> {
    let desk = Desk::new()?;
    let (code, errors) = desk.unread(&["init", "--target", "develop"])?;
    let shown: Value = serde_json::from_str(&desk.ok(&["config", "--json"])?)?;
    ensure!(shown["target_branch"] == "develop", "{shown:#}");
    ensure!(code == Some(0) && errors.is_empty(), "{code:?} {errors}");
    Ok(())
}

/// The identity is printed once, so losing it must not look like success.
// @spec WCTL-OUT-002
#[test]
fn a_claim_that_cannot_print_its_identity_says_so() -> Result<()> {
    for json in [false, true] {
        let desk = Desk::new()?;
        let mut args = vec!["claim", "APP-1", "--agent", "ada"];
        if json {
            args.push("--json");
        }
        let (code, errors) = desk.unread(&args)?;
        ensure!(code == Some(1), "{code:?} {errors}");
        ensure!(
            errors.contains("`APP-1` is claimed by `ada`")
                && errors.contains("identity could not be printed"),
            "{errors}"
        );
        ensure!(!errors.contains("f1-"), "the identity leaked: {errors}");
        ensure!(desk.ok(&["status"])?.contains("claimed"));
    }
    Ok(())
}

// @spec WCTL-OUT-001
#[test]
fn an_error_nobody_reads_keeps_its_exit_code() -> Result<()> {
    let desk = Desk::new()?;
    let (reader, writer) = pipe()?;
    drop(reader);
    let status = command::at(Some(&desk.repo), WORKCTL)
        .args(["explain", "NOPE-1"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(writer))
        .status()?;
    ensure!(status.code() == Some(1), "{status:?}");
    Ok(())
}

// @spec WCTL-LEASE-006
#[test]
fn a_used_task_id_is_refused_in_plain_words() -> Result<()> {
    let desk = Desk::new()?;
    let out = desk.run(&[
        "add",
        "APP-1",
        "--segment",
        "a",
        "--title",
        "Other",
        "--scope",
        "b/**",
    ])?;
    let errors = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.code() == Some(1), "{out:?}");
    ensure!(
        errors.contains("task `APP-1` already exists") && !errors.contains("constraint"),
        "{errors}"
    );
    ensure!(desk.ok(&["context", "APP-1"])?.contains("a/**"));
    Ok(())
}

/// A path with both kinds of slash breaks in a shell that treats `\` as an escape.
#[test]
fn a_claim_prints_a_path_with_one_kind_of_slash() -> Result<()> {
    let desk = Desk::new()?;
    let shown = desk.ok(&["claim", "APP-1", "--agent", "ada", "--json"])?;
    let doc: Value = serde_json::from_str(&shown)?;
    let path = doc["worktree_path"].as_str().context("path")?;
    ensure!(!path.contains('\\'), "{path}");
    ensure!(Path::new(path).join(".gitignore").is_file(), "{path}");
    ensure!(desk.ok(&["context", "APP-1"])?.contains(path));
    Ok(())
}

// @spec WCTL-INT-001
#[test]
fn releasing_and_renewing_a_review_are_confirmed() -> Result<()> {
    let desk = Desk::new()?;
    let shown = desk.ok(&["claim", "APP-1", "--agent", "ada", "--json"])?;
    let doc: Value = serde_json::from_str(&shown)?;
    let identity = doc["claim"].as_str().context("identity")?;
    let tree = PathBuf::from(doc["worktree_path"].as_str().context("path")?);
    fs::create_dir(tree.join("a"))?;
    fs::write(tree.join("a/file.txt"), "one\n")?;
    git(&tree, &["add", "a"])?;
    git(&tree, &["commit", "-qm", "edit"])?;
    desk.ok(&[
        "finish",
        "APP-1",
        "--agent",
        "ada",
        "--claim",
        identity,
        "--summary",
        "done",
    ])?;
    desk.ok(&["integrate", "claim", "APP-1", "--agent", "rita"])?;
    for (verb, part) in [
        ("heartbeat", "Renewed review APP-1"),
        ("release", "Released review APP-1"),
    ] {
        let shown = desk.ok(&[
            "integrate",
            verb,
            "APP-1",
            "--agent",
            "rita",
            "--fence",
            "1",
        ])?;
        ensure!(shown.contains(part), "{verb}: {shown}");
    }
    Ok(())
}
