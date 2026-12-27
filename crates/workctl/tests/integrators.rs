//! End-to-end publication tests. Each test owns its repository, queue and worktrees.

#[path = "support/command.rs"]
mod command;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/review.rs"]
mod review;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Barrier;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn run(dir: &Path, bin: &str, args: &[&str]) -> Result<Output> {
    let mut command = command::at(Some(dir), bin);
    review::lend(&mut command, dir, args)?;
    command
        .args(args)
        .output()
        .with_context(|| format!("launch {bin} {args:?}"))
}

fn ok(dir: &Path, bin: &str, args: &[&str]) -> Result<String> {
    let out = run(dir, bin, args)?;
    ensure!(
        out.status.success(),
        "{bin} {args:?}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn write(dir: &Path, name: &str, contents: &str) -> Result<()> {
    File::create(dir.join(name))?.write_all(contents.as_bytes())?;
    Ok(())
}

fn repository(test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("workctl review {}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "Local integration test"),
        ("user.email", "tests@example.invalid"),
        ("commit.gpgsign", "false"),
        ("review.check", "ok"),
        ("review.test", "ok"),
    ] {
        ok(&repo, "git", &["config", "--local", key, val])?;
    }
    write(&repo, ".gitignore", ".worktree-lease.json\n")?;
    write(
        &repo,
        "justfile",
        "set windows-shell := [\"C:/Program Files/Git/bin/bash.exe\", \"-c\"]\ncheck:\n    @git config --get review.check\ntest:\n    @git config --get review.test\n",
    )?;
    write(&repo, "base.txt", "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "base"])?;
    let result = test(&repo);
    fs::remove_dir_all(&root)?;
    result
}

fn submit(repo: &Path, id: &str) -> Result<PathBuf> {
    let name = format!("{id}.txt");
    ok(
        repo,
        WORKCTL,
        &[
            "add",
            id,
            "--segment",
            "test",
            "--title",
            id,
            "--scope",
            &name,
        ],
    )?;
    ok(repo, WORKCTL, &["claim", id, "--agent", "author"])?;
    let tree = repo.with_file_name(format!("wt-{}", id.to_lowercase()));
    write(&tree, &name, id)?;
    ok(&tree, "git", &["add", &name])?;
    ok(&tree, "git", &["commit", "-m", id])?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            id,
            "--agent",
            "author",
            "--summary",
            "ready",
            "--claim",
            &identity::of(repo, id)?,
        ],
    )?;
    Ok(tree)
}

#[derive(Clone, Copy, Debug)]
struct Reviewer {
    id: &'static str,
    agent: &'static str,
    fence: &'static str,
}

impl Reviewer {
    fn claim(self, dir: &Path, candidate: Option<&str>) -> Result<String> {
        let mut args = vec!["integrate", "claim", self.id, "--agent", self.agent];
        if let Some(candidate) = candidate {
            args.extend(["--candidate", candidate]);
        }
        ok(dir, WORKCTL, &args)
    }

    fn action(self, dir: &Path, verb: &str) -> Result<String> {
        ok(
            dir,
            WORKCTL,
            &[
                "integrate",
                verb,
                self.id,
                "--agent",
                self.agent,
                "--fence",
                self.fence,
            ],
        )
    }
}

const ALICE: Reviewer = Reviewer {
    id: "A",
    agent: "alice",
    fence: "1",
};
const BOB: Reviewer = Reviewer {
    id: "B",
    agent: "bob",
    fence: "1",
};

// @spec WCTL-INT-002
#[test]
fn wrapper_common_dir_does_not_override_a_verification_recipes_nested_repository() -> Result<()> {
    repository(|repo| {
        write(repo, ".gitignore", ".worktree-lease.json\nindependent/\n")?;
        write(
            repo,
            "justfile",
            concat!(
                "set windows-shell := [\"C:/Program Files/Git/bin/bash.exe\", \"-c\"]\n",
                "check:\n    @git -C independent config --local --get review.identity\n",
                "test:\n    @git -C independent log -1 --format=nested-head-%H\n",
            ),
        )?;
        ok(repo, "git", &["add", ".gitignore", "justfile"])?;
        ok(
            repo,
            "git",
            &["commit", "-m", "check an independent repository"],
        )?;
        let tree = submit(repo, "A")?;
        let nested = tree.join("independent");
        fs::create_dir(&nested)?;
        ok(&nested, "git", &["init", "-b", "inner"])?;
        ok(
            &nested,
            "git",
            &["config", "--local", "review.identity", "nested-check"],
        )?;
        ok(
            &nested,
            "git",
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "independent head",
            ],
        )?;
        let head = ok(&nested, "git", &["rev-parse", "HEAD"])?;
        ALICE.claim(&tree, None)?;
        let verify = [
            "integrate",
            "verify",
            ALICE.id,
            "--agent",
            ALICE.agent,
            "--fence",
            ALICE.fence,
        ];
        let mut wrapped = command::at(Some(&tree), WORKCTL);
        review::lend(&mut wrapped, &tree, &verify)?;
        let out = wrapped
            // workctl.cmd computes this from the outer repository and exports it to the child.
            .env("GIT_COMMON_DIR", repo.join(".git"))
            .args(verify)
            .output()?;
        ensure!(
            out.status.success(),
            "wrapper verification failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout)?;
        ensure!(
            stdout.lines().any(|line| line == "nested-check"),
            "check missed nested config: {stdout}"
        );
        let expected = format!("nested-head-{head}");
        ensure!(
            stdout.lines().any(|line| line == expected),
            "test missed nested HEAD: {stdout}"
        );
        Ok(())
    })
}

// @spec WCTL-INT-001, WCTL-INT-002, WCTL-INT-003
#[test]
fn competing_integrators_publish_one_candidate_then_retest_the_other() -> Result<()> {
    repository(|repo| {
        for owner in [ALICE, BOB] {
            let tree = submit(repo, owner.id)?;
            owner.claim(&tree, None)?;
        }
        std::thread::scope(|scope| -> Result<()> {
            let verify = |owner: Reviewer| {
                let tree = repo.with_file_name(format!("wt-{}", owner.id.to_lowercase()));
                owner.action(&tree, "verify")
            };
            let left = scope.spawn(move || verify(ALICE));
            verify(BOB)?;
            left.join()
                .map_err(|_| anyhow::anyhow!("verifier thread failed"))??;
            Ok(())
        })?;
        let barrier = Barrier::new(2);
        let publish = |owner: Reviewer| {
            barrier.wait();
            owner.action(repo, "publish")
        };
        let (left, right) = std::thread::scope(|scope| -> Result<_> {
            let left = scope.spawn(|| publish(ALICE));
            let right = publish(BOB);
            Ok((
                left.join()
                    .map_err(|_| anyhow::anyhow!("publisher thread failed"))?,
                right,
            ))
        })?;
        ensure!(
            left.is_ok() != right.is_ok(),
            "expected one winner, received {left:?} and {right:?}"
        );
        let (won, lost) = if left.is_ok() {
            (ALICE, BOB)
        } else {
            (BOB, ALICE)
        };
        ensure!(
            repo.join(format!("{}.txt", won.id)).is_file()
                && !repo.join(format!("{}.txt", lost.id)).exists()
        );
        ensure!(ok(repo, "git", &["status", "--porcelain"])?.is_empty());
        lost.action(repo, "release")?;

        let retry = repo.with_file_name("updated-candidate");
        ok(
            repo,
            "git",
            &[
                "worktree",
                "add",
                "-b",
                "combined",
                retry.to_str().context("UTF-8 fixture")?,
                "main",
            ],
        )?;
        ok(
            &retry,
            "git",
            &[
                "merge",
                "--no-ff",
                "-m",
                "combine",
                &format!("task/{}", lost.id.to_lowercase()),
            ],
        )?;
        let owner = Reviewer { fence: "2", ..lost };
        owner.claim(&retry, Some("combined"))?;
        owner.action(&retry, "verify")?;
        owner.action(&retry, "publish")?;
        ensure!(repo.join("A.txt").is_file() && repo.join("B.txt").is_file());
        ensure!(ok(repo, "git", &["status", "--porcelain"])?.is_empty());
        Ok(())
    })
}

// @spec WCTL-INT-001, WCTL-INT-004
#[test]
fn changed_submission_cannot_be_claimed_or_closed_as_already_landed() -> Result<()> {
    repository(|repo| {
        let tree = submit(repo, "A")?;
        let original = ok(&tree, "git", &["rev-parse", "HEAD"])?;
        // Both refs now point to main. Only the immutable finish receipt distinguishes
        // this reset from a task legitimately submitted at the current main commit.
        ok(&tree, "git", &["reset", "--hard", "main"])?;
        ensure!(ALICE.claim(repo, None).is_err());
        ensure!(ok(repo, WORKCTL, &["mark-done", "A"]).is_err());
        ok(&tree, "git", &["reset", "--hard", &original])?;
        ALICE.claim(&tree, None)?;
        Ok(())
    })
}

// @spec WCTL-INT-001, WCTL-INT-002, WCTL-INT-003, WCTL-INT-004
#[test]
fn review_fences_failed_reverification_and_recovery_preserve_task_state() -> Result<()> {
    repository(|repo| {
        let tree = submit(repo, "A")?;
        let new_owner = Reviewer {
            id: "A",
            agent: "bob",
            fence: "2",
        };
        ensure!(ok(repo, WORKCTL, &["mark-done", "A"]).is_err());
        ALICE.claim(repo, None)?;
        ensure!(new_owner.claim(repo, None).is_err());
        ALICE.action(repo, "release")?;
        new_owner.claim(repo, None)?;
        ensure!(ALICE.action(&tree, "verify").is_err());
        ensure!(new_owner.action(repo, "verify").is_err());
        new_owner.action(&tree, "verify")?;

        ok(repo, "git", &["config", "--unset", "review.test"])?;
        ensure!(new_owner.action(&tree, "verify").is_err());
        ensure!(new_owner.action(repo, "publish").is_err());
        ok(repo, "git", &["config", "review.test", "ok"])?;
        new_owner.action(&tree, "verify")?;
        write(repo, "base.txt", "operator edit\n")?;
        ensure!(new_owner.action(repo, "publish").is_err());
        ensure!(fs::read(repo.join("base.txt"))? == b"operator edit\n");
        ok(repo, "git", &["restore", "base.txt"])?;

        // Recreate the crash boundary after Git advanced and before the queue transaction committed.
        ok(repo, "git", &["merge", "--ff-only", "task/a"])?;
        new_owner.action(repo, "publish")?;
        let context = ok(repo, WORKCTL, &["context", "A"])?;
        new_owner.action(repo, "publish")?;
        ensure!(
            ok(repo, WORKCTL, &["context", "A"])? == context,
            "replay added duplicate task history"
        );
        ok(repo, WORKCTL, &["mark-done", "A"])?;
        Ok(())
    })
}
