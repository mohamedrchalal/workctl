//! Isolated temporary-repository integration tests for `workctl gc-worktrees`.

#[path = "support/command.rs"]
mod command;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/link.rs"]
mod link;
#[path = "support/program.rs"]
mod program;
#[path = "support/repository.rs"]
mod repository;
#[path = "support/review.rs"]
mod review;
#[path = "support/runner.rs"]
mod runner;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;

use runner::run;
use unreadable::Unreadable;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn ok(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    Ok(runner::ok(dir, program, args)?.trim().to_owned())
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
    create_repo(&repo, ignore_lease_file)?;
    test(&repo)
}

fn create_repo(repo: &Path, ignore_lease_file: bool) -> Result<()> {
    repository::create(repo, "main", "")?;
    fill_repo(repo, ignore_lease_file)
}

fn fill_repo(repo: &Path, ignore_lease_file: bool) -> Result<()> {
    if ignore_lease_file {
        fs::write(repo.join(".gitignore"), ".worktree-lease.json\n")?;
    }
    fs::write(repo.join("base.txt"), "base\n")?;
    ok(repo, "git", &["add", "."])?;
    ok(repo, "git", &["commit", "-m", "initial base"])?;
    ok(repo, WORKCTL, &["init"])?;
    Ok(())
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
    fs::write(tree.join(&file_name), body)?;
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
    fs::write(dirty_edit.join("t-dirty-edit.txt"), "unsaved local edit\n")?;

    let dirty_untracked = add_and_claim(repo, "T-DIRTY-NEW")?;
    commit_task_file(&dirty_untracked, "T-DIRTY-NEW", "clean commit\n")?;
    finish_merge_and_mark_done(repo, "T-DIRTY-NEW")?;
    fs::write(dirty_untracked.join("scratch.tmp"), "untracked notes\n")?;

    let unmerged = add_and_claim(repo, "T-UNMERGED")?;
    commit_task_file(&unmerged, "T-UNMERGED", "merged part\n")?;
    finish_merge_and_mark_done(repo, "T-UNMERGED")?;
    fs::write(unmerged.join("t-unmerged.txt"), "extra unmerged commit\n")?;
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
    fs::write(repo.join("workctl.toml"), text)?;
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

// @spec WCTL-GC-002, WCTL-LEASE-009
#[test]
fn a_tracked_file_named_like_the_temporary_lease_is_cleaned_up_like_any_other() -> Result<()> {
    const TEMP: &str = ".worktree-lease.json.tmp";
    temp_repo(true, |repo| {
        // Where the disk ignores letter case, the tracked name can have other letters.
        for (id, tracked) in [("T-1", TEMP.to_owned()), ("T-2", TEMP.to_uppercase())] {
            let branch = format!("task/{}", id.to_lowercase());
            let tree = add_and_claim(repo, id)?;
            fs::write(tree.join(&tracked), "committed\n")?;
            if !tree.join(TEMP).exists() {
                return Ok(());
            }
            ok(&tree, "git", &["add", "-f", &tracked])?;
            commit_task_file(&tree, id, "work\n")?;
            finish_merge_and_mark_done(repo, id)?;
            fs::rename(tree.join(&tracked), tree.join(TEMP))?;
            fs::write(tree.join(TEMP), "edited\n")?;

            let kept = |reason: &str| -> Result<()> {
                for args in [&["gc-worktrees"][..], &["gc-worktrees", "--apply"]] {
                    let out = ok(repo, WORKCTL, args)?;
                    ensure_kept(&out, &branch, reason)?;
                    ensure!(fs::read(tree.join(TEMP))? == b"edited\n");
                    ensure!(tree.join(".worktree-lease.json").is_file());
                }
                Ok(())
            };
            kept("uncommitted")?;
            for flag in ["assume-unchanged", "skip-worktree"] {
                let (set, unset) = (format!("--{flag}"), format!("--no-{flag}"));
                ok(&tree, "git", &["update-index", &set, &tracked])?;
                kept("(assume-unchanged or skip-worktree)")?;
                ok(&tree, "git", &["update-index", &unset, &tracked])?;
            }

            ok(&tree, "git", &["checkout", "--", &tracked])?;
            let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
            ensure!(entry(&out, &branch)[0].starts_with("REMOVED"), "{out}");
            ensure!(!tree.exists(), "{out}");
            // The next checkout must not get the file from the target branch.
            ok(repo, "git", &["rm", "-q", &tracked])?;
            ok(repo, "git", &["commit", "-qm", "take it out"])?;
        }
        Ok(())
    })
}

/// Where the disk ignores letter case and Git was told that it does not, Git calls a tracked file
/// ignored once its name has other letters on disk. It does not mention a hidden change then.
// @spec WCTL-GC-006, WCTL-LEASE-009
#[test]
fn a_hidden_change_is_found_under_a_name_that_git_ignores() -> Result<()> {
    temp_repo(true, |repo| {
        ignore(repo, &[".WORKTREE-LEASE.JSON.TMP", "NOTES.TXT", "TARGET/"])?;
        ok(repo, "git", &["config", "core.ignorecase", "false"])?;
        let flags = ["--assume-unchanged", "--skip-worktree"];
        // The second one is in a folder that counts as disposable. No claim works after the last one.
        let names = ["notes.txt", "target/notes.txt", ".worktree-lease.json.tmp"];
        land_rules(
            repo,
            "schema_version = 1\nprofile = \"generic\"\ndisposable_files = [\"TARGET/**\"]\n",
        )?;
        for (at, name) in names.iter().enumerate() {
            let id = format!("T-{at}");
            let tree = add_and_claim(repo, &id)?;
            put(&tree, name, "committed\n")?;
            let shown = tree.join(name.to_uppercase());
            if !shown.exists() {
                return Ok(());
            }
            ok(&tree, "git", &["add", "-f", name])?;
            commit_task_file(&tree, &id, "work\n")?;
            finish_merge_and_mark_done(repo, &id)?;
            // One after the other, because a rename that only changes letters may do nothing.
            let first = name.split('/').next().unwrap_or(name);
            fs::rename(tree.join(first), tree.join("aside"))?;
            fs::rename(tree.join("aside"), tree.join(first.to_uppercase()))?;
            fs::write(&shown, "edited\n")?;
            for flag in flags {
                ok(&tree, "git", &["update-index", flag, name])?;
                ensure!(ok(&tree, "git", &["status", "--porcelain"])?.is_empty());
                for args in [
                    &[][..],
                    &["--include-ignored"],
                    &["--include-ignored", "--apply"],
                ] {
                    let out = ok(repo, WORKCTL, &[&["gc-worktrees"], args].concat())?;
                    let branch = format!("task/t-{at}");
                    ensure_kept(&out, &branch, "(assume-unchanged or skip-worktree)")?;
                }
                ensure!(fs::read(&shown)? == b"edited\n", "{name}");
                ok(
                    &tree,
                    "git",
                    &["update-index", &flag.replace("--", "--no-"), name],
                )?;
            }
        }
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

const EVERY_WAY: [&[&str]; 4] = [
    &["gc-worktrees"],
    &["gc-worktrees", "--include-ignored"],
    &["gc-worktrees", "--apply"],
    &["gc-worktrees", "--apply", "--include-ignored"],
];

/// Two clones side by side use the same path for the same task ID. Git goes on listing the deleted
/// checkout of the first one, because the second one has a `.git` there.
// @spec WCTL-GC-001, WCTL-GC-004, WCTL-GC-006
#[test]
fn a_checkout_of_another_repository_at_the_recorded_path_is_kept() -> Result<()> {
    temp_repo(true, |repo| {
        let old = finished(repo, "T-1")?;
        fs::remove_dir_all(&old)?;
        let other = repo.with_file_name("other");
        create_repo(&other, true)?;
        let live = add_and_claim(&other, "T-1")?;
        ensure!(live == old, "{} and {}", live.display(), old.display());
        let list = ok(repo, "git", &["worktree", "list", "--porcelain"])?;
        ensure!(
            list.contains("wt-t-1") && !list.contains("prunable"),
            "{list}"
        );

        for args in EVERY_WAY {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "reason=belongs to another repository")?;
            ensure!(live.join(".worktree-lease.json").is_file(), "{args:?}");
        }
        // The agent there can go on.
        let claim = identity::of(&other, "T-1")?;
        ok(&live, WORKCTL, &["verify-write", "--claim", &claim])?;
        ensure!(branch_exists(repo, "task/t-1")? && branch_exists(&other, "task/t-1")?);

        // The same place can also hold a whole repository.
        fs::remove_dir_all(&live)?;
        create_repo(&live, true)?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure_kept(&out, "task/t-1", "reason=belongs to another repository")?;
        ensure!(live.join("base.txt").is_file());
        Ok(())
    })
}

/// The folder was renamed by hand and repaired, so the entry of the finished task describes a
/// checkout that belongs to a claimed one.
// @spec WCTL-GC-002, WCTL-GC-004
#[test]
fn a_folder_that_two_entries_name_is_kept() -> Result<()> {
    temp_repo(true, |repo| {
        let old = finished(repo, "T-1")?;
        let moved = add_and_claim(repo, "T-2")?;
        fs::remove_dir_all(&old)?;
        fs::rename(&moved, &old)?;
        let path = old.to_str().context("UTF-8 fixture path")?;
        ok(repo, "git", &["worktree", "repair", path])?;
        for args in EVERY_WAY {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "more than one worktree at this path")?;
            ensure_kept(&out, "task/t-2", "task T-2 is claimed")?;
        }
        ensure!(old.join(".worktree-lease.json").is_file() && old.join("base.txt").is_file());

        // A copy names the Git directory of the original.
        let copied = finished(repo, "T-3")?;
        let file = fs::read(old.join(".git"))?;
        fs::write(copied.join(".git"), file)?;
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure_kept(&out, "task/t-3", "not the checkout that Git registered")?;
        ensure!(copied.join(".worktree-lease.json").is_file());
        Ok(())
    })
}

/// Branches are compared and deleted from the checkout of the target branch, if there is one.
// @spec WCTL-GC-003
#[test]
fn a_foreign_checkout_of_the_target_branch_is_not_asked() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        ok(repo, "git", &["switch", "-c", "elsewhere"])?;
        let target = repo.with_file_name("target-tree");
        let path = target.to_str().context("UTF-8 fixture path")?;
        ok(repo, "git", &["worktree", "add", path, "main"])?;
        fs::remove_dir_all(&target)?;
        let other = repo.with_file_name("other");
        create_repo(&other, true)?;
        ok(&other, "git", &["branch", "task/t-1"])?;
        ok(&other, "git", &["worktree", "add", "-b", "x", path])?;

        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("REMOVED"), "{out}");
        ensure!(!tree.exists() && !branch_exists(repo, "task/t-1")?);
        ensure!(branch_exists(&other, "task/t-1")? && target.join("base.txt").is_file());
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
        for args in EVERY_WAY {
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

/// Removes the link itself and nothing behind it.
fn unlink_dir(link: &Path) -> Result<()> {
    if cfg!(windows) {
        fs::remove_dir(link)?;
    } else {
        fs::remove_file(link)?;
    }
    Ok(())
}

/// The recorded path leads to a checkout that was moved. Only the dry run is tested here, because
/// no test may ask for a removal through a link.
// @spec WCTL-GC-004
#[test]
fn a_link_at_the_recorded_path_is_not_the_recorded_checkout() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        let moved = repo.with_file_name("moved");
        let paths = [&tree, &moved].map(|path| path.to_str().unwrap_or_default());
        ok(repo, "git", &["worktree", "move", paths[0], paths[1]])?;
        link::folder(&moved, &tree)?;
        ensure!(tree.join("t-1.txt").is_file(), "the link leads nowhere");
        for args in [
            &["gc-worktrees"][..],
            &["gc-worktrees", "--include-ignored"],
        ] {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "not the checkout recorded for task T-1")?;
        }
        unlink_dir(&tree)?;
        ensure!(moved.join("t-1.txt").is_file());
        Ok(())
    })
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
        link::folder(&elsewhere, &link)?;
        for args in [
            &["gc-worktrees"][..],
            &["gc-worktrees", "--include-ignored"],
        ] {
            let out = ok(repo, WORKCTL, args)?;
            ensure_kept(&out, "task/t-1", "link to a directory at `target/shared`")?;
        }
        ensure!(fs::read(&file)? == b"precious\n");
        // Removes the link itself, so the cleanup of the fixture does not meet it.
        unlink_dir(&link)?;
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

/// Git can set edits aside for a merge. The files then look clean, and only a reference of that
/// checkout still names the edits.
// @spec WCTL-GC-002
#[test]
fn edits_that_git_set_aside_keep_the_checkout() -> Result<()> {
    temp_repo(true, set_edits_aside)
}

/// Git has a second format for references, in which none has a file of its own.
// @spec WCTL-GC-002
#[test]
fn edits_set_aside_keep_the_checkout_with_reftable_too() -> Result<()> {
    let root = folder::create("workctl-gc")?;
    let init = ["init", "-q", "-b", "main", "--ref-format=reftable", "repo"];
    let out = run(&root, "git", &init)?;
    if out.status.code() == Some(129) {
        unreadable::skipped("this Git does not know the option for reftable");
        return Ok(());
    }
    let repo = root.join("repo");
    for (name, value) in [("name", "Test"), ("email", "test@example.invalid")] {
        ok(&repo, "git", &["config", &format!("user.{name}"), value])?;
    }
    ok(&repo, "git", &["config", "commit.gpgsign", "false"])?;
    fill_repo(&repo, true)?;
    ensure!(ok(&repo, "git", &["rev-parse", "--show-ref-format"])? == "reftable");
    set_edits_aside(&repo)
}

/// Runs the commands that a report names for a branch, as it says: each only after the one before
/// succeeded, and what follows two IDs only if they are the same. Returns whether it got to the end.
fn follow(report: &str, branch: &str, tree: &Path) -> Result<bool> {
    let line = entry(report, branch).swap_remove(0);
    let commands = line.split('`').skip(1).step_by(2);
    for command in commands.filter(|text| text.starts_with("git ")) {
        let words: Vec<&str> = command.split(' ').collect();
        let out = run(tree, words[0], &words[1..])?;
        let shown = String::from_utf8(out.stdout)?;
        let ids: Vec<&str> = shown.lines().collect();
        if !out.status.success() || (words[1] == "rev-parse" && ids[0] != ids[1]) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn set_edits_aside(repo: &Path) -> Result<()> {
    let sweep = |branch: &str, reason: &str| -> Result<()> {
        for args in [&["gc-worktrees"][..], &["gc-worktrees", "--apply"]] {
            ensure_kept(&ok(repo, WORKCTL, args)?, branch, reason)?;
        }
        Ok(())
    };
    ok(repo, "git", &["checkout", "-q", "-b", "side"])?;
    fs::write(repo.join("side.txt"), "side\n")?;
    ok(repo, "git", &["add", "side.txt"])?;
    ok(repo, "git", &["commit", "-qm", "side"])?;
    ok(repo, "git", &["checkout", "-q", "main"])?;
    for (id, reference) in [
        ("T-1", ""),
        ("T-2", "MERGE_AUTOSTASH"),
        ("T-3", "CHECKOUT_AUTOSTASH_HEAD"),
    ] {
        let tree = finished(repo, id)?;
        let branch = format!("task/{}", id.to_lowercase());
        fs::write(tree.join("base.txt"), format!("{id} staged\n"))?;
        ok(&tree, "git", &["add", "base.txt"])?;
        fs::write(tree.join("base.txt"), format!("{id} not staged\n"))?;
        if reference.is_empty() {
            let merge = ["merge", "--autostash", "--no-commit", "-s", "ours", "side"];
            ok(&tree, "git", &merge)?;
        } else {
            // What `git merge --squash --autostash` leaves since Git 2.38 if nothing changes, and
            // what a newer Git leaves if `git switch --merge` is interrupted.
            let aside = ok(&tree, "git", &["stash", "create"])?;
            ok(&tree, "git", &["update-ref", reference, aside.trim()])?;
            let undo = ["restore", "--staged", "--worktree", "base.txt"];
            ok(&tree, "git", &undo)?;
        }
        ensure!(ok(&tree, "git", &["status", "--porcelain"])?.is_empty());
        sweep(&branch, "Git has set edits aside")?;

        // Somebody follows the message while Git cannot write the stash.
        let said = ok(repo, WORKCTL, &["gc-worktrees"])?;
        if !repo.join(".git/reftable").exists() {
            let lock = put(repo, ".git/refs/stash.lock", "")?;
            ensure!(!follow(&said, &branch, &tree)?, "{said}");
            fs::remove_file(lock)?;
            sweep(&branch, "Git has set edits aside")?;
        }
        ensure!(follow(&said, &branch, &tree)?, "{said}");
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(entry(&out, &branch)[0].starts_with("REMOVED"), "{out}");
        for (at, expected) in [("stash@{0}", "not staged"), ("stash@{0}^2", "staged")] {
            let kept = ok(repo, "git", &["show", &format!("{at}:base.txt")])?;
            ensure!(
                kept.trim_end() == format!("{id} {expected}"),
                "{at}: {kept}"
            );
        }
    }
    // The files can also be clean in an operation that has set nothing aside.
    let tree = finished(repo, "T-4")?;
    for (name, reason) in [
        ("CHERRY_PICK_HEAD", "a cherry-pick is in progress"),
        ("REVERT_HEAD", "a revert is in progress"),
        ("NOTES_MERGE_PARTIAL", "a merge of notes is in progress"),
        ("CHECKOUT_AUTOSTASH_HEAD", "for a change of branch"),
    ] {
        ok(&tree, "git", &["update-ref", name, "HEAD"])?;
        sweep("task/t-4", reason)?;
        ok(&tree, "git", &["update-ref", "-d", name])?;
    }
    // The reference is there, although it leads nowhere.
    let name = "MERGE_AUTOSTASH";
    ok(&tree, "git", &["symbolic-ref", name, "refs/heads/none"])?;
    sweep("task/t-4", "Git has set edits aside")?;
    ok(&tree, "git", &["symbolic-ref", "-d", name])?;
    let git_dir = ok(&tree, "git", &["rev-parse", "--absolute-git-dir"])?;
    let damaged = Path::new(git_dir.trim()).join("MERGE_AUTOSTASH");
    fs::write(&damaged, "")?;
    sweep("task/t-4", "Git has set edits aside")?;
    fs::remove_file(&damaged)?;

    // Git writes these files before it makes a reference.
    let notes = Path::new(git_dir.trim()).join("NOTES_MERGE_WORKTREE");
    put(&notes, "0123", "resolved by hand\n")?;
    sweep("task/t-4", "merge of notes left files")?;
    let said = ok(repo, WORKCTL, &["gc-worktrees"])?;
    ensure!(follow(&said, "task/t-4", &tree)? && notes.is_dir());

    // Branches and tags belong to every checkout, whatever their names are.
    ok(repo, "git", &["tag", "MERGE_AUTOSTASH"])?;
    ok(repo, "git", &["branch", "CHERRY_PICK_HEAD"])?;
    let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
    ensure!(entry(&out, "task/t-4")[0].starts_with("REMOVED"), "{out}");
    Ok(())
}

/// `git status` is silent about a file that it was told not to compare.
// @spec WCTL-GC-002
#[test]
fn a_change_that_git_was_told_to_overlook_keeps_the_checkout() -> Result<()> {
    temp_repo(true, |repo| {
        for (id, flag) in [("T-1", "--assume-unchanged"), ("T-2", "--skip-worktree")] {
            let tree = finished(repo, id)?;
            ok(&tree, "git", &["update-index", flag, "base.txt"])?;
            fs::write(tree.join("base.txt"), "local change\n")?;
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

/// Two tracked names that differ only in letter case, and only one has a hidden change. The unit
/// tests cover the comparison where the file system cannot hold both.
// @spec WCTL-GC-002, WCTL-GC-006
#[test]
fn names_that_differ_only_in_letter_case_are_not_mixed_up() -> Result<()> {
    temp_repo(true, |repo| {
        fs::write(repo.join("Notes.txt"), "one\n")?;
        fs::write(repo.join("notes.txt"), "two\n")?;
        if fs::read(repo.join("Notes.txt"))? != b"one\n" {
            return Ok(());
        }
        fs::write(repo.join("readme.md"), "tracked\n")?;
        ok(repo, "git", &["add", "."])?;
        ok(repo, "git", &["commit", "-m", "similar names"])?;
        for (id, name) in [("T-1", "Notes.txt"), ("T-2", "notes.txt")] {
            let tree = finished(repo, id)?;
            ok(&tree, "git", &["update-index", "--assume-unchanged", name])?;
            fs::write(tree.join(name), "local change\n")?;
        }
        // These two come before the setting below. With it, Git for Windows can report the change
        // itself, which is just as safe but another reason.
        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure_kept(&out, "task/t-1", "`Notes.txt` (assume-unchanged")?;
        ensure_kept(&out, "task/t-2", "`notes.txt` (assume-unchanged")?;

        // With this setting Git takes the second file for the tracked one.
        ok(repo, "git", &["config", "core.ignorecase", "true"])?;
        let extra = finished(repo, "T-3")?;
        fs::write(extra.join("README.md"), "not tracked\n")?;
        ensure!(ok(&extra, "git", &["status", "--porcelain"])?.is_empty());

        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure_kept(&out, "task/t-3", "more than one spelling of `readme.md`")?;
        ensure!(fs::read(extra.join("README.md"))? == b"not tracked\n");
        for (tree, name) in [("wt-t-1", "Notes.txt"), ("wt-t-2", "notes.txt")] {
            let file = repo.with_file_name(tree).join(name);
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
        if cfg!(unix) && !busy.exists() {
            unreadable::skipped("this user can delete everything, as root can");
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

/// Keeps Git from deleting what it knows about a checkout, but not from reading it.
#[cfg(windows)]
fn hold_record(git_dir: &Path) -> Result<Vec<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ_WRITE: u32 = 3;
    ["gitdir", "HEAD", "commondir", "index"]
        .iter()
        .map(|name| {
            let mut options = fs::OpenOptions::new();
            options.read(true).share_mode(FILE_SHARE_READ_WRITE);
            Ok(options.open(git_dir.join(name))?)
        })
        .collect()
}

#[cfg(unix)]
fn hold_record(git_dir: &Path) -> Result<Held> {
    hold(git_dir)
}

/// Git deletes the folder first and its own record of the checkout after that.
// @spec WCTL-GC-003
#[test]
fn a_checkout_that_git_still_lists_is_not_reported_as_removed() -> Result<()> {
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        let tip = ok(repo, "git", &["rev-parse", "task/t-1"])?;
        // With the target checked out, Git itself would refuse to delete the branch.
        ok(repo, "git", &["switch", "-qc", "elsewhere"])?;
        let git_dir = ok(&tree, "git", &["rev-parse", "--absolute-git-dir"])?;
        let guard = hold_record(Path::new(&git_dir))?;
        let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        drop(guard);
        if cfg!(unix) && !Path::new(&git_dir).exists() {
            unreadable::skipped("this user can delete everything, as root can");
            return Ok(());
        }
        let report = String::from_utf8(out.stdout)?;
        ensure!(out.status.code() == Some(1) && !tree.exists(), "{report}");
        let failed = entry(&report, "task/t-1");
        ensure!(
            failed[0].starts_with("FAILED") && failed[0].contains("Git still lists the checkout"),
            "{report}"
        );
        ensure!(ok(repo, "git", &["rev-parse", "task/t-1"])? == tip);
        let context = ok(repo, WORKCTL, &["context", "T-1"])?;
        ensure!(context.contains(r#""incomplete":true"#), "{context}");

        // As the message says.
        let path = tree.to_str().context("path")?;
        ok(repo, "git", &["worktree", "remove", path])?;
        ok(repo, "git", &["branch", "-d", "task/t-1"])?;
        Ok(())
    })
}

/// Git keeps the index of a checkout, and what leads to it, outside of its folder. While the folder
/// is moved or its drive is not there, Git could drop them.
// @spec WCTL-GC-003
#[test]
fn a_checkout_that_is_missing_for_now_can_still_be_repaired() -> Result<()> {
    temp_repo(true, |repo| {
        finished(repo, "T-1")?;
        let tree = add_and_claim(repo, "T-2")?;
        fs::write(tree.join("t-2.txt"), "staged\n")?;
        ok(&tree, "git", &["add", "t-2.txt"])?;
        let moved = tree.with_file_name("moved");
        fs::rename(&tree, &moved)?;

        let out = ok(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        ensure!(entry(&out, "task/t-1")[0].starts_with("REMOVED"), "{out}");
        ensure!(entry(&out, "task/t-2")[0].starts_with("SKIPPED"), "{out}");

        fs::rename(&moved, &tree)?;
        let staged = ok(&tree, "git", &["diff", "--cached", "--name-only"])?;
        ensure!(staged.trim() == "t-2.txt", "{staged}");
        Ok(())
    })
}

/// Git refuses to delete a branch that a worktree uses. That must also hold where the target branch
/// is not checked out and the branch is deleted without `git branch`.
// @spec WCTL-GC-003
#[test]
fn a_branch_that_another_worktree_uses_is_kept() -> Result<()> {
    temp_repo(true, |repo| {
        ok(repo, "git", &["branch", "elsewhere"])?;
        for (id, checked_out) in [("T-1", "main"), ("T-2", "elsewhere")] {
            ok(repo, "git", &["switch", "main"])?;
            finished(repo, id)?;
            let slug = id.to_lowercase();
            let branch = format!("task/{slug}");
            let by_hand = repo.with_file_name(format!("hand-{slug}"));
            let path = by_hand.to_str().context("UTF-8 fixture path")?;
            ok(repo, "git", &["worktree", "add", "-f", path, &branch])?;
            let commit = ok(&by_hand, "git", &["rev-parse", "HEAD"])?;
            ok(repo, "git", &["switch", checked_out])?;

            let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
            let report = String::from_utf8(out.stdout)?;
            ensure!(out.status.code() == Some(1), "{report}");
            let found = entry(&report, &branch);
            ensure!(
                found[0].starts_with("REMOVED")
                    && found[1].contains("branch was not deleted")
                    && found[1].contains(&format!("hand-{slug}")),
                "{report}"
            );
            ensure!(ok(&by_hand, "git", &["rev-parse", "HEAD"])? == commit);
            ensure!(ok(&by_hand, "git", &["status", "--porcelain"])?.is_empty());
        }
        Ok(())
    })
}

/// A rebase or bisect detaches HEAD and returns to the branch at the end, so the list of worktrees
/// does not show that the branch is in use.
// @spec WCTL-GC-003
#[test]
fn a_branch_that_a_paused_rebase_or_bisect_needs_is_kept() -> Result<()> {
    temp_repo(true, |repo| {
        ok(repo, "git", &["branch", "elsewhere"])?;
        for (id, checked_out, operation) in [
            ("T-1", "main", "rebase"),
            ("T-2", "elsewhere", "rebase"),
            ("T-3", "main", "bisect"),
            ("T-4", "elsewhere", "bisect"),
            // A rebase of a branch above it takes the task's branch along, unless that is checked
            // out when the rebase starts.
            ("T-5", "elsewhere", "stack"),
        ] {
            ok(repo, "git", &["switch", "main"])?;
            let tree = finished(repo, id)?;
            let slug = id.to_lowercase();
            let branch = format!("task/{slug}");
            let by_hand = repo.with_file_name(format!("hand-{slug}"));
            let path = by_hand.to_str().context("UTF-8 fixture path")?;
            ok(repo, "git", &["worktree", "add", "-f", path, &branch])?;
            // The last step of these rebases fails, so they stop there.
            let rebase = ["rebase", "--force-rebase", "--exec", "false"];
            match operation {
                "rebase" => {
                    let out = run(&by_hand, "git", &[&rebase[..], &["HEAD~1"]].concat())?;
                    ensure!(!out.status.success(), "{out:?}");
                }
                "bisect" => {
                    ok(&by_hand, "git", &["bisect", "start", "HEAD", "HEAD~1"])?;
                    ok(&by_hand, "git", &["checkout", "--detach"])?;
                }
                _ => {
                    ok(&by_hand, "git", &["switch", "-c", "above"])?;
                    fs::write(by_hand.join("above.txt"), "above\n")?;
                    ok(&by_hand, "git", &["add", "above.txt"])?;
                    ok(&by_hand, "git", &["commit", "-m", "above"])?;
                    ok(&tree, "git", &["checkout", "--detach"])?;
                    let above = [&rebase[..], &["--update-refs", "HEAD~2"]].concat();
                    let out = run(&by_hand, "git", &above)?;
                    ensure!(!out.status.success(), "{out:?}");
                    let back = ["checkout", "--ignore-other-worktrees", &branch];
                    ok(&tree, "git", &back)?;
                }
            }
            ok(repo, "git", &["switch", checked_out])?;

            let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
            let report = String::from_utf8(out.stdout)?;
            ensure!(out.status.code() == Some(1), "{report}");
            let found = entry(&report, &branch);
            ensure!(
                found[0].starts_with("REMOVED")
                    && found[1].contains("branch was not deleted")
                    && found[1].contains(&format!("hand-{slug}")),
                "{operation} with {checked_out}: {report}"
            );
            ensure!(branch_exists(repo, &branch)?);
        }
        Ok(())
    })
}

/// Once `task/t-1` is packed, Git lets somebody create `Task/t-1` beside it. On a disk without letter
/// case, deleting the first one would take the file of the second one.
// @spec WCTL-GC-003
#[test]
fn a_branch_in_other_letter_case_that_is_checked_out_is_kept() -> Result<()> {
    temp_repo(true, |repo| {
        finished(repo, "T-1")?;
        ok(repo, "git", &["pack-refs", "--all", "--prune"])?;
        let by_hand = repo.with_file_name("hand-t-1");
        let path = by_hand.to_str().context("UTF-8 fixture path")?;
        ok(
            repo,
            "git",
            &["worktree", "add", "-b", "Task/t-1", path, "main"],
        )?;
        let shared = repo.join(".git/REFS").exists();
        ensure!(shared || !cfg!(windows), "nothing is tested here");

        let out = run(repo, WORKCTL, &["gc-worktrees", "--apply"])?;
        let report = String::from_utf8(out.stdout)?;
        let found = entry(&report, "task/t-1");
        ensure!(found[0].starts_with("REMOVED"), "{report}");
        ensure!(out.status.success() != shared, "{report}");
        if shared {
            ensure!(
                found[1].contains("branch was not deleted") && found[1].contains("hand-t-1"),
                "{report}"
            );
        }
        ensure!(branch_exists(repo, "Task/t-1")?);
        ok(&by_hand, "git", &["rev-parse", "--verify", "HEAD"])?;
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

/// The branch is deleted after the files, so a lock that is held then was held during the removal.
/// A hook of the fixture stops Git at that moment.
// @spec WCTL-GC-007
#[test]
fn the_lease_lock_is_held_until_the_checkout_and_its_branch_are_gone() -> Result<()> {
    use std::time::{Duration, Instant};
    temp_repo(true, |repo| {
        let tree = finished(repo, "T-1")?;
        let hooks = repo.with_file_name("hooks");
        let [reached, go] = ["reached", "go"].map(|name| repo.with_file_name(name));
        let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let script = format!(
            "#!/bin/sh\n\
             [ \"$1\" = prepared ] || exit 0\n\
             grep -q refs/heads/task/ || exit 0\n\
             : > '{}'\n\
             tries=0\n\
             while [ ! -e '{}' ] && [ $tries -lt 300 ]; do sleep 0.1; tries=$((tries+1)); done\n",
            shown(&reached),
            shown(&go)
        );
        executable::write(&hooks.join("reference-transaction"), &script)?;
        ok(repo, "git", &["config", "core.hooksPath", &shown(&hooks)])?;

        let child = command::at(Some(repo), WORKCTL)
            .args(["gc-worktrees", "--apply"])
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let started = Instant::now();
        while !reached.exists() && started.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let stopped = reached.exists();
        let gone = !tree.exists();
        let lock = File::options()
            .write(true)
            .open(repo.join(".git/workctl-lease.lock"))?;
        let during = lock.try_lock();
        // Lets the child end before anything can fail here.
        fs::write(&go, "")?;
        let report = String::from_utf8(child.wait_with_output()?.stdout)?;
        ensure!(stopped && gone, "the hook did not run:\n{report}");
        ensure!(
            matches!(during, Err(fs::TryLockError::WouldBlock)),
            "the lock was free during the removal: {during:?}"
        );
        ensure!(
            entry(&report, "task/t-1")[0].starts_with("REMOVED"),
            "{report}"
        );
        lock.try_lock()?;
        Ok(())
    })
}
