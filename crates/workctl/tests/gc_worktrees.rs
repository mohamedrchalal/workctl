//! Isolated temporary-repository integration tests for `workctl gc-worktrees`.

#[path = "support/command.rs"]
mod command;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;

use unreadable::Unreadable;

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
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn write_file(dir: &Path, name: &str, contents: &str) -> Result<()> {
    File::create(dir.join(name))?.write_all(contents.as_bytes())?;
    Ok(())
}

fn branch_exists(repo: &Path, branch: &str) -> Result<bool> {
    let out = run(
        repo,
        "git",
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    Ok(out.status.success())
}

fn temp_repo(ignore_lease_file: bool, test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("workctl-gc-{}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "GC test"),
        ("user.email", "gc-tests@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        ok(&repo, "git", &["config", "--local", key, val])?;
    }
    if ignore_lease_file {
        write_file(&repo, ".gitignore", ".worktree-lease.json\n")?;
    }
    write_file(&repo, "base.txt", "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "initial base"])?;
    ok(&repo, WORKCTL, &["init"])?;

    let result = test(&repo);
    let _cleanup = fs::remove_dir_all(&root);
    result
}

fn add_and_claim(repo: &Path, id: &str) -> Result<PathBuf> {
    let file_name = format!("{}.txt", id.to_lowercase());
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
            &file_name,
        ],
    )?;
    ok(repo, WORKCTL, &["claim", id, "--agent", "worker"])?;
    Ok(repo.with_file_name(format!("wt-{}", id.to_lowercase())))
}

fn commit_task_file(tree: &Path, id: &str, body: &str) -> Result<()> {
    let file_name = format!("{}.txt", id.to_lowercase());
    write_file(tree, &file_name, body)?;
    ok(tree, "git", &["add", &file_name])?;
    ok(tree, "git", &["commit", "-m", &format!("work for {id}")])?;
    Ok(())
}

fn finish_merge_and_mark_done(repo: &Path, id: &str) -> Result<()> {
    let branch = format!("task/{}", id.to_lowercase());
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            id,
            "--agent",
            "worker",
            "--summary",
            "done",
            "--claim",
            &identity::of(repo, id)?,
        ],
    )?;
    ok(
        repo,
        "git",
        &["merge", "--no-ff", "-m", &format!("merge {id}"), &branch],
    )?;
    ok(repo, WORKCTL, &["mark-done", id])?;
    Ok(())
}

// @spec WCTL-GC-001, WCTL-GC-002
#[test]
fn dry_run_reports_eligible_done_merged_worktree_without_mutating() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = add_and_claim(repo, "T-DONE")?;
        commit_task_file(&tree, "T-DONE", "completed work\n")?;
        finish_merge_and_mark_done(repo, "T-DONE")?;

        let lease_file = tree.join(".worktree-lease.json");
        ensure!(lease_file.is_file(), "expected lease file before dry-run");
        let context_before = ok(repo, WORKCTL, &["context", "T-DONE"])?;

        let out = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure!(
            out.contains("ELIGIBLE | task=T-DONE | branch=task/t-done"),
            "dry-run should report T-DONE eligible, got:\n{out}"
        );
        ensure!(
            out.contains("SKIPPED") && out.contains("primary worktree"),
            "dry-run should report primary worktree skipped, got:\n{out}"
        );
        ensure!(
            out.contains("Dry-run complete: 1 eligible, 1 skipped"),
            "unexpected dry-run summary:\n{out}"
        );

        ensure!(tree.is_dir(), "dry-run must not remove eligible worktree");
        ensure!(
            lease_file.is_file(),
            "dry-run must not remove .worktree-lease.json"
        );
        ensure!(
            branch_exists(repo, "task/t-done")?,
            "dry-run must not delete local branch"
        );
        let context_after = ok(repo, WORKCTL, &["context", "T-DONE"])?;
        ensure!(
            context_after == context_before,
            "dry-run must not append events or mutate workctl.db"
        );
        Ok(())
    })
}

// @spec WCTL-GC-002, WCTL-GC-003
#[test]
fn apply_removes_eligible_done_merged_worktree_deletes_branch_and_records_event() -> Result<()> {
    // Deliberately do NOT put `.worktree-lease.json` in `.gitignore` so we prove
    // untracked `.worktree-lease.json` is ignored during clean checks and removed
    // before `git worktree remove` without requiring `--force`.
    temp_repo(false, |repo| {
        let tree = add_and_claim(repo, "T-DONE")?;
        commit_task_file(&tree, "T-DONE", "completed work\n")?;
        finish_merge_and_mark_done(repo, "T-DONE")?;
        ensure!(tree.join(".worktree-lease.json").is_file());

        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(
            out.contains("REMOVED  | task=T-DONE | branch=task/t-done"),
            "apply should report T-DONE removed, got:\n{out}"
        );
        ensure!(
            out.contains("GC complete: 1 removed, 1 skipped"),
            "unexpected apply summary:\n{out}"
        );

        ensure!(
            !tree.exists(),
            "eligible worktree directory must be removed"
        );
        ensure!(
            !branch_exists(repo, "task/t-done")?,
            "merged local task branch must be deleted"
        );
        let wt_list = ok(repo, "git", &["worktree", "list", "--porcelain"])?;
        ensure!(
            !wt_list.contains("wt-t-done"),
            "removed worktree must not remain in git worktree list:\n{wt_list}"
        );

        let context = ok(repo, WORKCTL, &["context", "T-DONE"])?;
        ensure!(
            context.contains("worktree_gc")
                && context.contains("task/t-done")
                && context.contains("wt-t-done"),
            "expected worktree_gc audit event recording path and branch:\n{context}"
        );

        let rerun = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(
            rerun.contains("GC complete: 0 removed, 1 skipped"),
            "re-running apply should be idempotent:\n{rerun}"
        );
        Ok(())
    })
}

struct SafetyFixture {
    claimed: PathBuf,
    review: PathBuf,
    dirty_edit: PathBuf,
    dirty_untracked: PathBuf,
    unmerged: PathBuf,
    lease: PathBuf,
    manual: PathBuf,
    eligible: PathBuf,
}

fn setup_safety_fixture(repo: &Path) -> Result<SafetyFixture> {
    let claimed = add_and_claim(repo, "T-CLAIMED")?;

    let review = add_and_claim(repo, "T-REVIEW")?;
    commit_task_file(&review, "T-REVIEW", "review work\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-REVIEW",
            "--agent",
            "worker",
            "--summary",
            "rev",
            "--claim",
            &identity::of(repo, "T-REVIEW")?,
        ],
    )?;

    let dirty_edit = add_and_claim(repo, "T-DIRTY-EDIT")?;
    commit_task_file(&dirty_edit, "T-DIRTY-EDIT", "clean commit\n")?;
    finish_merge_and_mark_done(repo, "T-DIRTY-EDIT")?;
    write_file(&dirty_edit, "t-dirty-edit.txt", "unsaved local edit\n")?;

    let dirty_untracked = add_and_claim(repo, "T-DIRTY-NEW")?;
    commit_task_file(&dirty_untracked, "T-DIRTY-NEW", "clean commit\n")?;
    finish_merge_and_mark_done(repo, "T-DIRTY-NEW")?;
    write_file(&dirty_untracked, "scratch.tmp", "untracked notes\n")?;

    let unmerged = add_and_claim(repo, "T-UNMERGED")?;
    commit_task_file(&unmerged, "T-UNMERGED", "merged part\n")?;
    finish_merge_and_mark_done(repo, "T-UNMERGED")?;
    write_file(&unmerged, "t-unmerged.txt", "extra unmerged commit\n")?;
    ok(&unmerged, "git", &["add", "t-unmerged.txt"])?;
    ok(&unmerged, "git", &["commit", "-m", "unmerged follow-up"])?;

    let lease = add_and_claim(repo, "T-LEASE")?;
    commit_task_file(&lease, "T-LEASE", "lease work\n")?;
    ok(
        repo,
        WORKCTL,
        &[
            "finish",
            "T-LEASE",
            "--agent",
            "worker",
            "--summary",
            "rev",
            "--claim",
            &identity::of(repo, "T-LEASE")?,
        ],
    )?;
    ok(
        repo,
        WORKCTL,
        &["integrate", "claim", "T-LEASE", "--agent", "reviewer"],
    )?;
    ok(
        repo,
        "git",
        &["merge", "--no-ff", "-m", "merge T-LEASE", "task/t-lease"],
    )?;
    ok(repo, WORKCTL, &["mark-done", "T-LEASE"])?;
    let conn = Connection::open(repo.join(".git").join("workctl.db"))?;
    conn.execute(
        "UPDATE integration_leases SET phase = 'claimed' WHERE task_id = 'T-LEASE'",
        [],
    )?;
    drop(conn);

    let manual = repo.with_file_name("wt-manual");
    ok(
        repo,
        "git",
        &[
            "worktree",
            "add",
            "-b",
            "feature/manual",
            manual.to_str().context("UTF-8 fixture path")?,
            "main",
        ],
    )?;

    let eligible = add_and_claim(repo, "T-OK")?;
    commit_task_file(&eligible, "T-OK", "ready for gc\n")?;
    finish_merge_and_mark_done(repo, "T-OK")?;

    Ok(SafetyFixture {
        claimed,
        review,
        dirty_edit,
        dirty_untracked,
        unmerged,
        lease,
        manual,
        eligible,
    })
}

// @spec WCTL-GC-001, WCTL-GC-002, WCTL-GC-003
#[test]
fn safety_guards_skip_claimed_in_review_dirty_unmerged_open_lease_and_main() -> Result<()> {
    temp_repo(true, |repo| {
        let fx = setup_safety_fixture(repo)?;

        let dry = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure!(
            dry.contains("ELIGIBLE | task=T-OK | branch=task/t-ok"),
            "T-OK should be eligible:\n{dry}"
        );
        ensure!(
            dry.contains("Dry-run complete: 1 eligible, 8 skipped"),
            "expected exactly 1 eligible and 8 skipped:\n{dry}"
        );
        for expected_reason in [
            "primary worktree",
            "task T-CLAIMED is claimed (not done)",
            "task T-REVIEW is in_review (not done)",
            "dirty working tree",
            "branch task/t-unmerged is not merged into main",
            "task T-LEASE has open integration lease",
            "non-task branch (feature/manual)",
        ] {
            ensure!(
                dry.contains(expected_reason),
                "missing expected skip reason `{expected_reason}` in:\n{dry}"
            );
        }

        let applied = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(
            applied.contains("REMOVED  | task=T-OK | branch=task/t-ok"),
            "T-OK should be removed on --apply:\n{applied}"
        );
        ensure!(
            applied.contains("GC complete: 1 removed, 8 skipped"),
            "expected 1 removed and 8 skipped:\n{applied}"
        );

        ensure!(!fx.eligible.exists(), "T-OK worktree should be deleted");
        ensure!(
            !branch_exists(repo, "task/t-ok")?,
            "task/t-ok should be deleted"
        );

        for (label, path, branch) in [
            ("main", repo.to_path_buf(), "main"),
            ("T-CLAIMED", fx.claimed, "task/t-claimed"),
            ("T-REVIEW", fx.review, "task/t-review"),
            ("T-DIRTY-EDIT", fx.dirty_edit.clone(), "task/t-dirty-edit"),
            ("T-DIRTY-NEW", fx.dirty_untracked, "task/t-dirty-new"),
            ("T-UNMERGED", fx.unmerged, "task/t-unmerged"),
            ("T-LEASE", fx.lease, "task/t-lease"),
            ("manual", fx.manual, "feature/manual"),
        ] {
            ensure!(path.is_dir(), "{label} worktree must remain intact");
            ensure!(
                branch_exists(repo, branch)?,
                "{label} branch `{branch}` must remain intact"
            );
        }
        ensure!(
            fs::read(fx.dirty_edit.join("t-dirty-edit.txt"))? == b"unsaved local edit\n",
            "dirty edit contents must be preserved"
        );
        Ok(())
    })
}

// @spec WCTL-GC-002, WCTL-GC-003
#[test]
fn a_worktree_that_git_cannot_read_is_kept_and_does_not_stop_the_others() -> Result<()> {
    temp_repo(true, |repo| {
        ok(repo, "git", &["config", "core.longpaths", "false"])?;
        let mut trees = Vec::new();
        for id in ["T-1", "T-2"] {
            let tree = add_and_claim(repo, id)?;
            commit_task_file(&tree, id, "completed work\n")?;
            finish_merge_and_mark_done(repo, id)?;
            trees.push(tree);
        }
        let Some(hidden) = Unreadable::inside(&trees[0])? else {
            return Ok(());
        };
        for (args, other) in [
            (&["gc-worktrees"][..], "ELIGIBLE"),
            (&["gc-worktrees", "--apply"], "REMOVED"),
        ] {
            let out = ok(repo, WORKCTL, args)?;
            ensure!(
                out.lines()
                    .any(|line| line.contains("task/t-1") && line.contains("cannot be inspected")),
                "{out}"
            );
            ensure!(
                out.lines()
                    .any(|line| line.contains("task/t-2") && line.contains(other)),
                "{out}"
            );
        }
        hidden.check()?;
        ensure!(trees[0].join(".worktree-lease.json").is_file() && !trees[1].exists());
        ensure!(branch_exists(repo, "task/t-1")? && !branch_exists(repo, "task/t-2")?);
        Ok(())
    })
}
