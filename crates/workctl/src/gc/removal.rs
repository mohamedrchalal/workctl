//! Removes the checkouts that an evaluation found eligible, one at a time.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::json;

use super::{
    Cleanup, EligibleWorktree, EvalContext, FailedWorktree, GcReport, RemovedWorktree, Skip,
    SkippedWorktree, classify_worktree, list_worktrees,
};
use crate::checkout::{LEASE_FILE, LEASE_TEMP_FILE};
use crate::db::{append_event, now_epoch_secs};
use crate::git::run_git;
use crate::lease::LeaseLock;

/// Removes every eligible worktree of `report` and moves it to where it belongs in the report. One
/// that fails does not stop the others.
// @spec WCTL-GC-003, WCTL-GC-007
pub fn apply(cleanup: &Cleanup, conn: &mut Connection, report: &mut GcReport) {
    report.applied = true;
    for item in std::mem::take(&mut report.eligible) {
        remove_one(cleanup, conn, item, report);
    }
    if !report.removed.is_empty()
        && let Err(error) = run_git(Some(&cleanup.current_root), &["worktree", "prune"])
    {
        report.notes.push(format!("{error:#}"));
    }
}

/// Looks at one worktree again and removes it. The lock is held only that long, so that claims do
/// not have to wait until every large build folder is deleted.
fn remove_one(
    cleanup: &Cleanup,
    conn: &mut Connection,
    item: EligibleWorktree,
    report: &mut GcReport,
) {
    let lock = LeaseLock::acquire(&cleanup.common_dir);
    let checked = match &lock {
        Ok(_) => inspect_again(cleanup, conn, &item),
        Err(error) => Err(format!("{error:#}").into()),
    };
    let ctx = match checked {
        Ok(ctx) => ctx,
        Err(skip) => {
            report.skipped.push(SkippedWorktree {
                branch: Some(item.branch),
                path: item.path,
                skip,
            });
            return;
        }
    };
    let (extent, mut problems) = remove_checkout(&ctx.git_cwd, &item);
    if extent == Extent::Gone
        && let Err(error) = delete_branch(&ctx, &item)
    {
        problems.push(format!("the branch was not deleted: {error:#}"));
    }
    if extent != Extent::Untouched
        && let Err(error) = record_event(conn, &item, extent, &problems)
    {
        problems.push(format!("the history does not show this: {error:#}"));
    }
    let problem = problems.join("; ");
    if extent == Extent::Gone {
        report.removed.push(RemovedWorktree {
            worktree: item,
            problem: (!problem.is_empty()).then_some(problem),
        });
    } else {
        report.failed.push(FailedWorktree {
            worktree: item,
            problem,
        });
    }
}

/// Repeats every check with fresh data. The caller holds the lease lock.
// @spec WCTL-GC-007
fn inspect_again<'a>(
    cleanup: &'a Cleanup,
    conn: &Connection,
    item: &EligibleWorktree,
) -> Result<EvalContext<'a>, Skip> {
    let ctx = cleanup
        .observe(Some(conn))
        .map_err(|error| format!("cannot be checked again: {error:#}"))?;
    let entry = ctx
        .worktrees
        .iter()
        .find(|entry| entry.path == item.path)
        .ok_or_else(|| "Git no longer lists it".to_owned())?;
    let now = classify_worktree(entry, &ctx)?;
    if now != *item {
        // Still collectable, but not what the evaluation described. For example, there is another
        // ignored file, which nobody has been shown.
        return Err("changed while cleanup was running; run it again"
            .to_owned()
            .into());
    }
    Ok(ctx)
}

/// How much of a checkout was deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    Gone,
    Part,
    Untouched,
}

/// Deletes the checkout and finds out what is left if Git reports a failure.
///
/// Git first checks whether it may delete a worktree, then deletes its files and always
/// unregisters it, even if a file could not be deleted.
fn remove_checkout(git_cwd: &Path, item: &EligibleWorktree) -> (Extent, Vec<String>) {
    let Err(error) = delete_files(git_cwd, item) else {
        return (Extent::Gone, Vec::new());
    };
    let missing =
        fs::symlink_metadata(&item.path).is_err_and(|error| error.kind() == ErrorKind::NotFound);
    let registered = list_worktrees(git_cwd)
        .is_ok_and(|worktrees| worktrees.iter().any(|entry| entry.path == item.path));
    if missing {
        let problem = format!("the checkout is gone, but Git reported: {error:#}");
        (Extent::Gone, vec![problem])
    } else if registered {
        let problem = format!("the checkout was not removed: {error:#}");
        (Extent::Untouched, vec![problem])
    } else {
        let problem = format!(
            "the checkout may be removed only in part and Git no longer lists it; delete what is left and then the branch yourself: {error:#}"
        );
        (Extent::Part, vec![problem])
    }
}

fn delete_files(git_cwd: &Path, item: &EligibleWorktree) -> Result<()> {
    for name in [LEASE_FILE, LEASE_TEMP_FILE] {
        let lease_path = item.path.join(name);
        match fs::remove_file(&lease_path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error)
                    .with_context(|| format!("failed to remove {}", lease_path.display()));
            }
            _ => {}
        }
    }
    let path = item
        .path
        .to_str()
        .context("eligible worktree path is not valid UTF-8")?;
    // With short paths, which are the default on Windows, Git would stop halfway in a deep folder.
    let args = ["-c", "core.longpaths=true", "worktree", "remove", path];
    run_git(Some(git_cwd), &args)?;
    Ok(())
}

fn delete_branch(ctx: &EvalContext<'_>, item: &EligibleWorktree) -> Result<()> {
    let git_cwd = Some(ctx.git_cwd.as_path());
    let checked_out = run_git(git_cwd, &["branch", "--show-current"])?;
    if checked_out == ctx.target.branch {
        run_git(git_cwd, &["branch", "-d", &item.branch])?;
    } else {
        // `git branch -d` compares with HEAD, which is not the target here. Deleting the exact
        // commit that was found merged refuses a branch that has moved since.
        let branch_ref = format!("refs/heads/{}", item.branch);
        run_git(git_cwd, &["update-ref", "-d", &branch_ref, &item.tip])?;
    }
    Ok(())
}

/// Appends an auditable `worktree_gc` event inside a `BEGIN IMMEDIATE` transaction.
// @spec WCTL-GC-003, WCTL-GC-005
fn record_event(
    conn: &mut Connection,
    item: &EligibleWorktree,
    extent: Extent,
    problems: &[String],
) -> Result<()> {
    let mut payload = json!({
        "worktree_path": item.path.to_string_lossy(),
        "branch": item.branch,
    });
    if !item.ignored_files.is_empty() {
        payload["ignored_files"] = json!(item.ignored_files);
    }
    if extent == Extent::Part {
        payload["incomplete"] = json!(true);
    }
    if !problems.is_empty() {
        payload["problems"] = json!(problems);
    }
    let now = now_epoch_secs()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    append_event(
        &tx,
        &item.task_id,
        "worktree_gc",
        None,
        Some(item.fence_token),
        &payload.to_string(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::evaluate_worktrees;
    use super::*;
    use crate::db::{NewTaskSpec, add_task, get_task_context, init_schema, open_db};

    struct Fixture {
        base: PathBuf,
        repo: PathBuf,
        conn: Connection,
        cleanup: Cleanup,
    }

    impl Fixture {
        /// Creates a repository with one collectable checkout for each task.
        fn new(ids: &[&str]) -> Result<Self> {
            let stamp = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
            let name = format!("workctl-removal-{}-{stamp}", std::process::id());
            let base = std::env::temp_dir().join(name);
            let repo = base.join("repo");
            fs::create_dir_all(&repo)?;
            for args in [
                &["init", "-b", "main"][..],
                &["config", "user.name", "Removal test"],
                &["config", "user.email", "removal-tests@example.invalid"],
                &["config", "commit.gpgsign", "false"],
            ] {
                run_git(Some(&repo), args)?;
            }
            fs::write(repo.join(".gitignore"), "target/\n.env*\n")?;
            fs::write(repo.join("base.txt"), "base\n")?;
            run_git(Some(&repo), &["add", "."])?;
            run_git(Some(&repo), &["commit", "-m", "base"])?;
            let common_dir = repo.join(".git");
            let mut conn = open_db(&common_dir)?;
            init_schema(&conn)?;
            for &id in ids {
                let spec = NewTaskSpec {
                    id: id.to_owned(),
                    segment: "s".to_owned(),
                    title: id.to_owned(),
                    scope_paths: vec!["x/**".to_owned()],
                    depends_on: Vec::new(),
                    allow_hotspot: false,
                };
                add_task(&mut conn, &spec)?;
                let tree = base.join(id);
                let path = tree.to_str().context("UTF-8 fixture path")?;
                let branch = format!("task/{id}");
                run_git(Some(&repo), &["worktree", "add", "-b", &branch, path])?;
                conn.execute(
                    "UPDATE tasks SET state = 'done', branch = ?2, worktree_path = ?3 WHERE id = ?1",
                    [id, branch.as_str(), path],
                )?;
            }
            let cleanup = Cleanup {
                common_dir,
                current_root: repo.clone(),
                include_ignored: true,
            };
            Ok(Self {
                base,
                repo,
                conn,
                cleanup,
            })
        }
    }

    type Change = fn(&Fixture, &Path) -> Result<()>;

    /// Something happens to every checkout but one after the evaluation. They stay, the report says
    /// why, and the last one is removed all the same.
    // @spec WCTL-GC-007
    #[test]
    fn whatever_changes_after_the_evaluation_keeps_the_checkout() -> Result<()> {
        let changes: [(&str, &str, Change); 7] = [
            // Also with `--include-ignored`: nobody has been shown this file.
            ("t-env", "changed while cleanup was running", |_, tree| {
                Ok(fs::write(tree.join(".env"), "KEY=1\n")?)
            }),
            ("t-untracked", "dirty working tree", |_, tree| {
                Ok(fs::write(tree.join("draft.txt"), "draft\n")?)
            }),
            ("t-nested", "another Git repository", |_, tree| {
                fs::create_dir_all(tree.join("target/inner"))?;
                run_git(Some(&tree.join("target/inner")), &["init"]).map(|_| ())
            }),
            ("t-unmerged", "is not merged", |_, tree| {
                run_git(Some(tree), &["commit", "--allow-empty", "-m", "more"]).map(|_| ())
            }),
            ("t-reopened", "is ready (not done)", |fixture, _| {
                let sql = "UPDATE tasks SET state = 'ready' WHERE id = 't-reopened'";
                fixture.conn.execute(sql, [])?;
                Ok(())
            }),
            ("t-locked", "worktree is locked", |fixture, tree| {
                let path = tree.to_str().context("UTF-8 fixture path")?;
                run_git(Some(&fixture.repo), &["worktree", "lock", path]).map(|_| ())
            }),
            ("t-moved", "Git no longer lists it", |fixture, tree| {
                let path = tree.to_str().context("UTF-8 fixture path")?;
                let to = fixture.base.join("moved");
                let to = to.to_str().context("UTF-8 fixture path")?;
                run_git(Some(&fixture.repo), &["worktree", "move", path, to]).map(|_| ())
            }),
        ];
        let mut ids: Vec<&str> = changes.iter().map(|(id, ..)| *id).collect();
        ids.push("t-unchanged");
        let mut fixture = Fixture::new(&ids)?;
        let mut report = evaluate_worktrees(&fixture.cleanup.observe(Some(&fixture.conn))?);
        assert_eq!(report.eligible.len(), ids.len(), "{report:#?}");
        for (id, _, change) in &changes {
            change(&fixture, &fixture.base.join(id)).with_context(|| (*id).to_owned())?;
        }
        apply(&fixture.cleanup, &mut fixture.conn, &mut report);

        assert_eq!(report.unfinished(), 0, "{report:#?}");
        for (id, reason, _) in changes {
            let branch = format!("task/{id}");
            let kept = report
                .skipped
                .iter()
                .any(|s| s.branch.as_ref() == Some(&branch) && s.skip.reason.contains(reason));
            assert!(kept, "{id}: {report:#?}");
            let place = if id == "t-moved" { "moved" } else { id };
            assert!(fixture.base.join(place).join("base.txt").is_file(), "{id}");
            run_git(Some(&fixture.repo), &["rev-parse", "--verify", &branch])?;
        }
        let removed: Vec<_> = report.removed.iter().map(|r| &r.worktree.task_id).collect();
        assert_eq!(removed, ["t-unchanged"]);
        assert!(!fixture.base.join("t-unchanged").exists());
        for id in ids {
            let (_, history) = get_task_context(&fixture.conn, id)?;
            let recorded = history.iter().any(|e| e.event_type == "worktree_gc");
            assert_eq!(recorded, id == "t-unchanged", "{id}");
        }
        let Fixture { base, conn, .. } = fixture;
        drop(conn);
        fs::remove_dir_all(base)?;
        Ok(())
    }
}
