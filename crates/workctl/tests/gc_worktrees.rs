//! Isolated temporary-repository integration tests for `workctl gc-worktrees`.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;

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
    let root = folder::create("workctl-gc")?;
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

/// Creates a task whose checkout is finished, merged and collectable.
fn finished(repo: &Path, id: &str) -> Result<PathBuf> {
    let tree = add_and_claim(repo, id)?;
    commit_task_file(&tree, id, "completed work\n")?;
    finish_merge_and_mark_done(repo, id)?;
    Ok(tree)
}

/// Lets Git ignore more paths in every checkout of the fixture.
fn ignore(repo: &Path, patterns: &[&str]) -> Result<()> {
    let file = repo.join(".git/info/exclude");
    let mut text = fs::read_to_string(&file)?;
    for pattern in patterns {
        text.push('\n');
        text.push_str(pattern);
    }
    text.push('\n');
    Ok(fs::write(file, text)?)
}

fn put(tree: &Path, name: &str, contents: &str) -> Result<PathBuf> {
    let file = tree.join(name);
    fs::create_dir_all(file.parent().context("a file has a parent")?)?;
    fs::write(&file, contents)?;
    Ok(file)
}

/// Replaces `workctl.toml` on the target branch.
fn land_rules(repo: &Path, text: &str) -> Result<()> {
    write_file(repo, "workctl.toml", text)?;
    ok(repo, "git", &["add", "workctl.toml"])?;
    ok(repo, "git", &["commit", "-m", "change the rules"])?;
    Ok(())
}

/// Returns the report line about a branch, followed by its indented details.
fn entry(report: &str, branch: &str) -> Vec<String> {
    let needle = format!("branch={branch} ");
    let mut lines = report.lines().skip_while(|line| !line.contains(&needle));
    let mut found: Vec<String> = lines.next().into_iter().map(str::to_owned).collect();
    found.extend(
        lines
            .take_while(|line| line.starts_with("  "))
            .map(str::to_owned),
    );
    found
}

fn ensure_kept(report: &str, branch: &str, reason: &str) -> Result<()> {
    let found = entry(report, branch);
    ensure!(
        found
            .first()
            .is_some_and(|line| line.starts_with("SKIPPED ") && line.contains(reason)),
        "expected `{reason}` for {branch} in:\n{report}"
    );
    Ok(())
}

// @spec WCTL-GC-005
#[test]
fn ignored_files_keep_a_checkout_until_someone_includes_them() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &[".env", "local/", "target/"])?;
        let tree = finished(repo, "T-1")?;
        let secret = put(&tree, ".env", "KEY=1\n")?;
        let database = put(&tree, "local/db/a b.sqlite", "rows\n")?;
        put(&tree, "target/debug/app", "binary\n")?;
        let shown = ["  ignored | .env", "  ignored | local/db/a b.sqlite"];

        for args in [&["gc-worktrees"][..], &["gc-worktrees", "--apply"]] {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "reason=contains 2 ignored file(s)")?;
            ensure!(entry(&out, "task/t-1")[1..] == shown, "{out}");
        }
        let before = ok(repo, WORKCTL, &["context", "T-1"])?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--include-ignored"])?;
        let found = entry(&out, "task/t-1");
        ensure!(found[0].starts_with("ELIGIBLE | task=T-1"), "{out}");
        ensure!(found[1..] == shown, "{out}");
        ensure!(fs::read(&secret)? == b"KEY=1\n" && fs::read(&database)? == b"rows\n");
        ensure!(tree.join(".worktree-lease.json").is_file());
        ensure!(ok(repo, WORKCTL, &["context", "T-1"])? == before);

        let out = ok(
            repo,
            WORKCTL,
            &["gc-worktrees", "--apply", "--include-ignored"],
        )?;
        let found = entry(&out, "task/t-1");
        ensure!(found[0].starts_with("REMOVED  | task=T-1"), "{out}");
        ensure!(found[1..] == shown && !tree.exists(), "{out}");
        let context = ok(repo, WORKCTL, &["context", "T-1"])?;
        ensure!(
            context.contains(r#""ignored_files":[".env","local/db/a b.sqlite"]"#),
            "{context}"
        );
        Ok(())
    })
}

// @spec WCTL-GC-005, WCTL-CFG-012
#[test]
fn only_the_rules_in_force_say_which_ignored_files_are_disposable() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &["node_modules/", "target/"])?;
        let tree = finished(repo, "T-1")?;
        put(&tree, "node_modules/left/index.js", "x\n")?;
        let generic = "schema_version = 1\nprofile = \"generic\"\n";
        land_rules(repo, generic)?;

        let out = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure_kept(&out, "task/t-1", "contains 1 ignored file(s)")?;
        ensure!(out.contains("  ignored | node_modules/left/index.js"));

        land_rules(
            repo,
            &format!("{generic}disposable_files = [\"node_modules/**\"]\n"),
        )?;
        let out = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("ELIGIBLE"), "{out}");

        // Nobody can say what is disposable while the rules are unusable, not even `target/`.
        land_rules(repo, "schema_version = 99\n")?;
        fs::remove_dir_all(tree.join("node_modules"))?;
        put(&tree, "target/app", "binary\n")?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure_kept(&out, "task/t-1", "contains 1 ignored file(s)")?;
        ensure!(
            out.contains("  ignored | target/app") && out.contains("no ignored file counts"),
            "{out}"
        );
        ensure!(tree.join("target/app").is_file());
        Ok(())
    })
}

// @spec WCTL-GC-004
#[test]
fn only_the_checkout_that_the_ledger_recorded_is_collected() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        let by_hand = repo.with_file_name("by-hand");
        let target = by_hand.to_str().context("UTF-8 fixture path")?;
        ok(
            repo,
            "git",
            &["worktree", "move", tree.to_str().context("UTF-8")?, target],
        )?;
        let unrecorded = finished(repo, "T-2")?;
        Connection::open(repo.join(".git/workctl.db"))?
            .execute("UPDATE tasks SET worktree_path = NULL WHERE id = 'T-2'", [])?;
        for args in [
            &["gc-worktrees"][..],
            &["gc-worktrees", "--apply", "--include-ignored"],
        ] {
            let out = ok(repo, WORKCTL, args)?;
            for (branch, id) in [("task/t-1", "T-1"), ("task/t-2", "T-2")] {
                let reason = format!("reason=not the checkout recorded for task {id}");
                ensure_kept(&out, branch, &reason)?;
            }
        }
        ensure!(by_hand.join("t-1.txt").is_file() && unrecorded.join("t-2.txt").is_file());
        ensure!(branch_exists(repo, "task/t-1")? && branch_exists(repo, "task/t-2")?);
        Ok(())
    })
}

// @spec WCTL-GC-006
#[test]
fn repositories_inside_a_checkout_are_found_in_disposable_folders_too() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &["target/"])?;
        let mut kept = Vec::new();
        for (id, inner) in [
            ("T-1", &["worktree", "add", "-b", "other"][..]),
            ("T-2", &["init"]),
            ("T-3", &["init", "--bare"]),
        ] {
            let tree = finished(repo, id)?;
            let nested = tree.join("target/deep/inner");
            fs::create_dir_all(tree.join("target/deep"))?;
            let mut args = inner.to_vec();
            args.push(nested.to_str().context("UTF-8 fixture path")?);
            ok(repo, "git", &args)?;
            kept.push(put(&nested, "work.txt", "work of someone else\n")?);
        }
        for args in [
            &["gc-worktrees"][..],
            &["gc-worktrees", "--include-ignored"],
            &["gc-worktrees", "--apply"],
            &["gc-worktrees", "--apply", "--include-ignored"],
        ] {
            let out = ok(repo, WORKCTL, args)?;
            for branch in ["task/t-1", "task/t-2", "task/t-3"] {
                ensure_kept(&out, branch, "Git repository or worktree")?;
                ensure_kept(&out, branch, "`target/deep/inner`")?;
            }
        }
        for file in kept {
            ensure!(fs::read(file)? == b"work of someone else\n");
        }
        Ok(())
    })
}

/// Links a folder the way that needs no rights: a junction on Windows, a symbolic link elsewhere.
#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) -> Result<()> {
    let out = command::at(None, "cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()?;
    ensure!(out.status.success(), "{out:?}");
    Ok(())
}

/// Only the dry run is tested here. If a safeguard broke, `--apply` could delete what is behind the
/// link, so no test may ask for that.
// @spec WCTL-GC-006
#[cfg(windows)]
#[test]
fn a_junction_keeps_the_checkout_and_is_not_followed() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &["target/"])?;
        let tree = finished(repo, "T-1")?;
        let elsewhere = repo.with_file_name("elsewhere");
        // A repository behind the link would be reported if the search went there.
        let file = put(&elsewhere, "inner/.git/precious.txt", "precious\n")?;
        fs::create_dir(tree.join("target"))?;
        let link = tree.join("target").join("shared");
        link_dir(&elsewhere, &link)?;
        for args in [
            &["gc-worktrees"][..],
            &["gc-worktrees", "--include-ignored"],
        ] {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "link to a directory at `target/shared`")?;
        }
        ensure!(fs::read(&file)? == b"precious\n");
        // Removes the link itself, so the cleanup of the fixture does not meet it.
        fs::remove_dir(&link)?;
        ensure!(fs::read(&file)? == b"precious\n");
        Ok(())
    })
}

// @spec WCTL-GC-006
#[cfg(unix)]
#[test]
fn a_symbolic_link_does_not_keep_a_checkout() -> Result<()> {
    use std::os::unix::fs::symlink;
    temp_repo(true, |repo| {
        ignore(repo, &["target/"])?;
        let tree = finished(repo, "T-1")?;
        let file = put(&repo.with_file_name("elsewhere"), "a/precious.txt", "x\n")?;
        fs::create_dir(tree.join("target"))?;
        // A link to a folder is only looked at. Removal is tested with a link to a file.
        let folder = tree.join("target/folder");
        symlink(file.parent().context("a file has a parent")?, &folder)?;
        let out = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("ELIGIBLE"), "{out}");
        fs::remove_file(&folder)?;

        symlink(&file, tree.join("target/file"))?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("REMOVED"), "{out}");
        ensure!(!tree.exists() && fs::read(&file)? == b"x\n");
        Ok(())
    })
}

/// `git status` is silent about a file that it was told not to compare.
// @spec WCTL-GC-002
#[test]
fn a_change_that_git_was_told_to_overlook_keeps_the_checkout() -> Result<()> {
    temp_repo(true, |repo| {
        for (id, flag) in [("T-1", "--assume-unchanged"), ("T-2", "--skip-worktree")] {
            let tree = finished(repo, id)?;
            ok(&tree, "git", &["update-index", flag, "base.txt"])?;
            write_file(&tree, "base.txt", "local change\n")?;
            ensure!(ok(&tree, "git", &["status", "--porcelain"])?.is_empty());
        }
        let out = ok(
            repo,
            WORKCTL,
            &["gc-worktrees", "--apply", "--include-ignored"],
        )?;
        for branch in ["task/t-1", "task/t-2"] {
            ensure_kept(&out, branch, "`base.txt`")?;
        }
        for tree in ["wt-t-1", "wt-t-2"] {
            let file = repo.with_file_name(tree).join("base.txt");
            ensure!(fs::read(file)? == b"local change\n");
        }
        Ok(())
    })
}

/// Git deletes with short paths by default on Windows. It would stop halfway in a deep build folder.
// @spec WCTL-GC-003
#[test]
fn a_deep_build_folder_is_removed_completely() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &["target/"])?;
        ok(repo, "git", &["config", "core.longpaths", "false"])?;
        let tree = finished(repo, "T-1")?;
        let deep = std::iter::repeat_n("d".repeat(40), 6).collect::<PathBuf>();
        let deep = tree.join("target").join(deep);
        fs::create_dir_all(&deep)?;
        fs::write(deep.join("object.o"), "x")?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("REMOVED"), "{out}");
        ensure!(!tree.exists());
        Ok(())
    })
}

/// Keeps a folder from being deleted until the result is dropped.
#[cfg(windows)]
fn hold(folder: &Path) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Nobody else may open or delete the file, like a program that is running.
    Ok(fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(folder.join("busy"))?)
}

#[cfg(unix)]
struct Held(PathBuf);

#[cfg(unix)]
impl Drop for Held {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[cfg(unix)]
fn hold(folder: &Path) -> Result<Held> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder, fs::Permissions::from_mode(0o555))?;
    Ok(Held(folder.to_path_buf()))
}

// @spec WCTL-GC-003, WCTL-GC-007
#[test]
fn a_removal_that_fails_halfway_is_reported_and_does_not_stop_the_others() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &["target/"])?;
        let broken = finished(repo, "T-1")?;
        let busy = put(&broken, "target/run/busy", "x")?;
        let other = finished(repo, "T-2")?;
        let guard = hold(busy.parent().context("a file has a parent")?)?;
        let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        drop(guard);
        if !busy.exists() {
            // Root can delete everything on Unix.
            return Ok(());
        }
        let report = String::from_utf8(out.stdout)?;
        ensure!(out.status.code() == Some(1), "{report}");
        let failed = entry(&report, "task/t-1");
        ensure!(
            failed[0].starts_with("FAILED   | task=T-1") && failed[0].contains("only in part"),
            "{report}"
        );
        ensure!(
            entry(&report, "task/t-2")[0].starts_with("REMOVED  | task=T-2"),
            "{report}"
        );
        ensure!(
            report.contains("GC complete: 1 removed, 1 skipped, 1 failed"),
            "{report}"
        );
        ensure!(!other.exists() && !branch_exists(repo, "task/t-2")?);
        // Files are gone although the checkout is not, so the history says so. The branch stays.
        let context = ok(repo, WORKCTL, &["context", "T-1"])?;
        ensure!(
            context.contains("worktree_gc") && context.contains(r#""incomplete":true"#),
            "{context}"
        );
        ensure!(branch_exists(repo, "task/t-1")?);
        Ok(())
    })
}

// @spec WCTL-GC-003
#[test]
fn a_branch_that_cannot_be_deleted_does_not_hide_the_removal() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        // Git deletes a branch only by taking this lock.
        let lock = put(repo, ".git/refs/heads/task/t-1.lock", "")?;
        let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        fs::remove_file(lock)?;
        let report = String::from_utf8(out.stdout)?;
        ensure!(out.status.code() == Some(1), "{report}");
        let found = entry(&report, "task/t-1");
        ensure!(
            found[0].starts_with("REMOVED") && found[1].contains("branch was not deleted"),
            "{report}"
        );
        ensure!(!tree.exists() && branch_exists(repo, "task/t-1")?);
        let context = ok(repo, WORKCTL, &["context", "T-1"])?;
        ensure!(context.contains("worktree_gc"), "{context}");
        Ok(())
    })
}

/// The removal waits for a running claim and then looks again.
// @spec WCTL-GC-007
#[test]
fn removal_waits_for_the_lease_lock_and_then_looks_again() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &[".env"])?;
        let tree = finished(repo, "T-1")?;
        let lock = File::create(repo.join(".git/workctl-lease.lock"))?;
        lock.lock()?;
        // The dry run needs no lock.
        let out = ok(repo, WORKCTL, &["gc-worktrees"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("ELIGIBLE"), "{out}");

        let mut child = command::at(Some(repo), WORKCTL)
            .args(["gc-worktrees", "--apply"])
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        std::thread::sleep(std::time::Duration::from_secs(2));
        ensure!(child.try_wait()?.is_none(), "cleanup did not wait");
        ensure!(tree.join(".worktree-lease.json").is_file());
        let secret = put(&tree, ".env", "KEY=1\n")?;
        drop(lock);
        let out = child.wait_with_output()?;
        let report = String::from_utf8(out.stdout)?;
        ensure!(out.status.success(), "{report}");
        ensure_kept(&report, "task/t-1", "contains 1 ignored file(s)")?;
        ensure!(fs::read(secret)? == b"KEY=1\n");
        Ok(())
    })
}
