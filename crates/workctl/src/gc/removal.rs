//! Removes the checkouts that an evaluation found eligible, one at a time.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::json;

use super::{
    Cleanup, EligibleWorktree, EvalContext, FailedWorktree, GcReport, RemovedWorktree, Skip,
    SkippedWorktree, classify_worktree,
};
use crate::checkout::{
    LEASE_TEMP_FILE, OWN_FILES, TempFile, find_temp_file, paused_user, same_branch,
};
use crate::db::{append_event, begin, check_format, now_epoch_secs};
use crate::git::run_git;
use crate::lease::LeaseLock;
use crate::worktrees::list_worktrees;

/// Removes every eligible worktree of `report` and moves it to where it belongs in the report. One
/// that fails does not stop the others.
///
/// `git worktree remove` takes the checkout off Git's list. `git worktree prune` would do that to
/// every other one too whose folder was moved or is on a drive that is not there.
// @spec WCTL-GC-003, WCTL-GC-007
pub fn apply(cleanup: &Cleanup, conn: &mut Connection, report: &mut GcReport) {
    report.applied = true;
    for item in std::mem::take(&mut report.eligible) {
        remove_one(cleanup, conn, item, report);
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
        Ok(lock) => inspect_again(cleanup, conn, &item).map(|ctx| (lock, ctx)),
        Err(error) => Err(format!("{error:#}").into()),
    };
    let (lock, ctx) = match checked {
        Ok(checked) => checked,
        Err(skip) => {
            report.skipped.push(SkippedWorktree {
                branch: Some(item.branch),
                path: item.path,
                skip,
            });
            return;
        }
    };
    let (extent, mut problems) = remove_checkout(lock, &ctx.git_cwd, &item);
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
///
/// Another process can have upgraded the ledger since the last removal. This version might then
/// misread it, and could not record the removal either.
// @spec WCTL-GC-007, WCTL-VER-002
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
    check_format(conn).map_err(|error| format!("{error:#}"))?;
    Ok(ctx)
}

/// How much of a checkout was deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extent {
    Gone,
    Part,
    /// Nothing but perhaps the lease file was deleted.
    Untouched,
    Unknown,
}

/// Deletes the checkout and finds out what is left if that fails. The lock keeps claims away from
/// the checkout between its last inspection and its removal.
// @spec WCTL-GC-003, WCTL-GC-007
fn remove_checkout(
    _held: &LeaseLock,
    git_cwd: &Path,
    item: &EligibleWorktree,
) -> (Extent, Vec<String>) {
    let mut lease_deleted = false;
    let done = delete_lease_files(&item.path, &mut lease_deleted)
        .and_then(|()| delete_files(git_cwd, item));
    let Err(error) = done else {
        return (Extent::Gone, Vec::new());
    };
    let missing =
        fs::symlink_metadata(&item.path).is_err_and(|error| error.kind() == ErrorKind::NotFound);
    let listed = list_worktrees(git_cwd, &[])
        .map(|worktrees| worktrees.iter().any(|entry| entry.path == item.path));
    let (extent, finding) = what_is_left(missing, listed, lease_deleted);
    (extent, vec![format!("{finding}: {error:#}")])
}

/// Explains a failed removal. `listed` says whether Git still lists the worktree.
///
/// Git first checks whether it may delete a worktree, then deletes its files and always
/// unregisters it, even if a file could not be deleted.
fn what_is_left(missing: bool, listed: Result<bool>, lease_deleted: bool) -> (Extent, String) {
    if missing {
        return match listed {
            Ok(false) => (Extent::Gone, "the checkout is gone, but Git reported".to_owned()),
            Ok(true) => (
                Extent::Part,
                "the folder is gone, but Git still lists the checkout, so the branch was kept; run `git worktree remove` for its path, then `git branch -d` for the branch. Git reported".to_owned(),
            ),
            Err(why) => (
                Extent::Unknown,
                format!("the folder is gone, but it is not known whether Git still lists the checkout ({why:#}), so the branch was kept. Git reported"),
            ),
        };
    }
    let (extent, finding) = match listed {
        Ok(true) if lease_deleted => (
            Extent::Untouched,
            "the checkout was not removed, only its lease file, which a done task does not need",
        ),
        Ok(true) => (Extent::Untouched, "the checkout was not removed"),
        Ok(false) => (
            Extent::Part,
            "the checkout may be removed only in part and Git no longer lists it; delete what is left and then the branch yourself",
        ),
        Err(why) => {
            let finding = format!(
                "it is not known how much of the checkout was removed, because Git could not list its worktrees ({why:#}); look at what is left before you delete anything"
            );
            return (Extent::Unknown, finding);
        }
    };
    (extent, finding.to_owned())
}

/// Deletes the files that `git worktree remove` would refuse as untracked. `deleted` also says so
/// if the first one is gone and the second one cannot be deleted.
fn delete_lease_files(checkout: &Path, deleted: &mut bool) -> Result<()> {
    for name in OWN_FILES {
        let lease_path = checkout.join(name);
        // Git deletes a file of the project itself, unless it has changes.
        if name == LEASE_TEMP_FILE && find_temp_file(checkout)? != TempFile::Own {
            continue;
        }
        match fs::remove_file(&lease_path) {
            Ok(()) => *deleted = true,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to remove {}", lease_path.display()));
            }
        }
    }
    Ok(())
}

fn delete_files(git_cwd: &Path, item: &EligibleWorktree) -> Result<()> {
    let path = item
        .path
        .to_str()
        .context("eligible worktree path is not valid UTF-8")?;
    // With short paths, which are the default on Windows, Git would stop halfway in a deep folder.
    let args = ["-c", "core.longpaths=true", "worktree", "remove", path];
    run_git(Some(git_cwd), &args)?;
    Ok(())
}

/// Deletes the merged branch, unless another worktree has it checked out or needs it to finish a
/// rebase or bisect. The worktrees are looked at again, because deleting the files can take minutes.
// @spec WCTL-GC-003
fn delete_branch(ctx: &EvalContext<'_>, item: &EligibleWorktree) -> Result<()> {
    for entry in list_worktrees(&ctx.git_cwd, &[])? {
        if let Some(held) = entry.branch_name()
            && entry.path != item.path
            && same_branch(&ctx.cleanup.common_dir, held, &item.branch)?
        {
            bail!("it is also checked out at {}", entry.path.display());
        }
    }
    if let Some(user) = paused_user(&ctx.cleanup.common_dir, &item.branch)? {
        bail!(
            "a rebase or bisect in progress at {} needs it",
            user.display()
        );
    }
    let git_cwd = Some(ctx.git_cwd.as_path());
    let checked_out = run_git(git_cwd, &["branch", "--show-current"])?;
    if checked_out == ctx.target.branch {
        run_git(git_cwd, &["branch", "-d", &item.branch])?;
    } else {
        // `git branch -d` compares with HEAD, which is not the target here. Deleting the exact
        // commit that was found merged refuses a branch that has moved since. Unlike `branch -d`,
        // it does not refuse a branch that is in use.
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
    match extent {
        Extent::Part => payload["incomplete"] = json!(true),
        Extent::Unknown => payload["unknown"] = json!(true),
        Extent::Gone | Extent::Untouched => {}
    }
    if !problems.is_empty() {
        payload["problems"] = json!(problems);
    }
    let now = now_epoch_secs()?;
    let tx = begin(conn)?;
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
    use crate::checkout::{LEASE_FILE, LEASE_TEMP_FILE};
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
            let first = ids.first().context("a fixture needs a task")?;
            let name = format!("workctl-removal-{first}-{}-{stamp}", std::process::id());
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

    /// The advice to delete something needs proof that Git gave the checkout up.
    // @spec WCTL-GC-003
    #[test]
    fn a_failed_removal_says_only_what_is_known() {
        let (extent, text) = what_is_left(false, Ok(false), true);
        assert!(extent == Extent::Part && text.contains("delete what is left"));
        let (extent, text) = what_is_left(false, Err(anyhow::anyhow!("no answer")), true);
        assert_eq!(extent, Extent::Unknown);
        assert!(text.contains("not known") && text.contains("no answer"));
        assert!(!text.contains("delete what is left"), "{text}");
        let (extent, text) = what_is_left(false, Ok(true), true);
        assert!(extent == Extent::Untouched && text.contains("only its lease file"));
        let (extent, text) = what_is_left(false, Ok(true), false);
        assert!(extent == Extent::Untouched && !text.contains("lease file"));
        // The branch goes only with the last trace of the checkout.
        let (extent, text) = what_is_left(true, Err(anyhow::anyhow!("no answer")), true);
        assert!(extent == Extent::Unknown && text.contains("not known"));
        let (extent, text) = what_is_left(true, Ok(true), true);
        assert!(extent == Extent::Part && text.contains("still lists"));
        let (extent, _) = what_is_left(true, Ok(false), true);
        assert_eq!(extent, Extent::Gone);
    }

    /// The report must not say that nothing was deleted when a lease file was. The removal is refused
    /// first by Git and then because the second lease file cannot be deleted.
    // @spec WCTL-GC-003
    #[test]
    fn a_refused_removal_says_whether_the_lease_file_is_gone() -> Result<()> {
        let fixture = Fixture::new(&["t-kept"])?;
        let report = evaluate_worktrees(&fixture.cleanup.observe(Some(&fixture.conn))?);
        let item = report.eligible.first().context("nothing is eligible")?;
        let lock = LeaseLock::acquire(&fixture.cleanup.common_dir)?;
        let tree = &item.path;
        let refused = |lease_deleted: bool| -> Result<()> {
            let (extent, problems) = remove_checkout(&lock, &fixture.repo, item);
            assert_eq!(extent, Extent::Untouched, "{problems:?}");
            let problem = problems.first().context("no problem was reported")?;
            assert_eq!(
                problem.contains("only its lease file"),
                lease_deleted,
                "{problem}"
            );
            assert!(problem.starts_with("the checkout was not removed"));
            assert!(!tree.join(LEASE_FILE).exists() && tree.join("draft.txt").is_file());
            Ok(())
        };
        fs::write(tree.join("draft.txt"), "draft\n")?;
        refused(false)?;
        // Named here and not taken from `OWN_FILES`, so that a name missing there is noticed.
        for name in [LEASE_FILE, LEASE_TEMP_FILE] {
            fs::write(tree.join(name), "{}")?;
            refused(true)?;
            assert!(!tree.join(name).exists(), "{name} is still there");
        }
        // The first one is deleted before the second one fails.
        fs::write(tree.join(LEASE_FILE), "{}")?;
        fs::create_dir(tree.join(LEASE_TEMP_FILE))?;
        refused(true)?;
        refused(false)?;
        drop(lock);
        let Fixture { base, conn, .. } = fixture;
        drop(conn);
        fs::remove_dir_all(base)?;
        Ok(())
    }

    /// A newer version upgraded the ledger while this one was cleaning up.
    // @spec WCTL-GC-007, WCTL-VER-002
    #[test]
    fn a_ledger_that_was_upgraded_meanwhile_stops_every_removal() -> Result<()> {
        let mut fixture = Fixture::new(&["t-one", "t-two"])?;
        let mut report = evaluate_worktrees(&fixture.cleanup.observe(Some(&fixture.conn))?);
        assert_eq!(report.eligible.len(), 2, "{report:#?}");
        let newer = open_db(&fixture.cleanup.common_dir)?;
        newer.pragma_update(None, "user_version", 99)?;
        apply(&fixture.cleanup, &mut fixture.conn, &mut report);

        assert!(report.removed.is_empty() && report.failed.is_empty());
        for id in ["t-one", "t-two"] {
            let branch = format!("task/{id}");
            let said = report.skipped.iter().any(|s| {
                s.branch.as_ref() == Some(&branch) && s.skip.reason.contains("`workctl update`")
            });
            assert!(said, "{id}: {report:#?}");
            assert!(fixture.base.join(id).join("base.txt").is_file(), "{id}");
        }
        let Fixture { base, conn, .. } = fixture;
        drop((conn, newer));
        fs::remove_dir_all(base)?;
        Ok(())
    }

    type Change = fn(&Fixture, &Path) -> Result<()>;

    /// Something happens to every checkout but one after the evaluation. They stay, the report says
    /// why, and the last one is removed all the same.
    // @spec WCTL-GC-007, WCTL-GIT-001
    #[test]
    fn whatever_changes_after_the_evaluation_keeps_the_checkout() -> Result<()> {
        let changes: [(&str, &str, Change); 8] = [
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
            // The folder `target` was disposable, so nobody has been shown what is in it.
            (
                "t-rules",
                "changed while cleanup was running",
                |fixture, _| {
                    let rules = "schema_version = 1\nprofile = \"generic\"\n";
                    fs::write(fixture.repo.join("workctl.toml"), rules)?;
                    run_git(Some(&fixture.repo), &["add", "workctl.toml"])?;
                    run_git(Some(&fixture.repo), &["commit", "-m", "rules"]).map(|_| ())
                },
            ),
        ];
        let mut ids: Vec<&str> = changes.iter().map(|(id, ..)| *id).collect();
        ids.push("t-unchanged");
        let mut fixture = Fixture::new(&ids)?;
        fs::create_dir(fixture.base.join("t-rules/target"))?;
        fs::write(fixture.base.join("t-rules/target/built"), "")?;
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
