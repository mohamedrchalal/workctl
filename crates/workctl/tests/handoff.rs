//! End-to-end tests for `finish` and `reopen`. Every test owns a disposable repository.
#![cfg(debug_assertions)] // The fixture clock exists only in debug builds.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/repository.rs"]
mod repository;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Barrier;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

use folder::Folder;
use repository::git;
use unreadable::Unreadable;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const T0: i64 = 1_800_000_000;
/// One second after a lease granted at `T0` ends.
const LATER: i64 = T0 + 30 * 60 + 1;

struct Lab {
    root: PathBuf,
    _folder: Folder,
    repo: PathBuf,
}

/// Writes a file and commits it.
fn commit(dir: &Path, name: &str, text: &str) -> Result<()> {
    write(dir, name, text)?;
    git(dir, &["add", name])?;
    git(dir, &["commit", "-qm", name])?;
    Ok(())
}

fn write(dir: &Path, name: &str, text: &str) -> Result<()> {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().context("parent")?)?;
    fs::write(path, text)?;
    Ok(())
}

fn error_of(out: &Output) -> Result<String> {
    ensure!(out.status.code() == Some(1), "should be refused: {out:?}");
    Ok(String::from_utf8_lossy(&out.stderr).into_owned())
}

fn check_ok(out: &Output) -> Result<String> {
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn check_parts(text: &str, parts: &[&str]) -> Result<()> {
    for part in parts {
        ensure!(text.contains(part), "missing `{part}` in: {text}");
    }
    Ok(())
}

fn call(dir: &Path, now: i64, envs: &[(&str, &str)], args: &[&str]) -> Result<Output> {
    let mut cmd = command::at(Some(dir), WORKCTL);
    cmd.args(args)
        .env("WORKCTL_FIXTURE_NOW", now.to_string())
        .envs(envs.iter().copied());
    cmd.output().with_context(|| format!("launch {args:?}"))
}

// @spec WCTL-HAND-005, WCTL-SUM-001, WCTL-DOC-002, WCTL-GUIDE-001
#[test]
fn a_block_explains_the_wait_and_releases_the_scope() -> Result<()> {
    let (lab, claim) = Lab::claimed()?;
    lab.add("DEMO-2", "demo/**")?;
    let reason = "Need\ninput\u{1b}";
    let args = [
        "block", "DEMO-1", "--agent", "agent-a", "--reason", reason, "--claim", &claim,
    ];
    check_ok(&lab.at(T0, &args)?)?;
    ensure!(lab.payload("task_blocked")? == json!({"previous_state":"claimed","reason":reason}));
    let sql = "SELECT claim_token IS NULL AND lease_expires_at IS NULL AND branch='task/demo-1' AND worktree_path IS NOT NULL FROM tasks WHERE id='DEMO-1'";
    ensure!(lab.db()?.query_row(sql, [], |row| row.get::<_, bool>(0))?);
    let shown = r"Need\ninput\u{1b}";
    for command in [
        ["explain", "DEMO-1"],
        ["recover", "DEMO-1"],
        ["ready", "--all"],
    ] {
        let text = check_ok(&lab.at(T0, &command)?)?;
        check_parts(&text, &[shown, "agent-a", "workctl reopen DEMO-1 --reason"])?;
    }
    let summary = check_ok(&lab.at(T0, &["summary"])?)?;
    ensure!(
        summary.contains(&format!("waiting | DEMO-1 | agent=agent-a | {shown}")),
        "{summary}"
    );
    let guide = check_ok(&lab.at(T0, &["guide"])?)?;
    check_parts(&guide, &["workctl block", "workctl reopen", "--reason"])?;
    lab.claim("DEMO-2", "agent-b", T0)?;
    fs::rename(lab.tree(), lab.root.join("moved"))?;
    let doc: Value = serde_json::from_str(&check_ok(&lab.at(T0, &["doctor", "--json"])?)?)?;
    ensure!(
        doc["worktrees"]["missing_active_worktrees"][0]["task_id"] == "DEMO-1",
        "{doc}"
    );
    Ok(())
}

// @spec WCTL-HAND-005, WCTL-HAND-006
#[test]
fn blocking_ready_and_expired_tasks_respects_the_latest_claim() -> Result<()> {
    let lab = Lab::on_branch("main")?;
    lab.add("DEMO-1", "demo/**")?;
    let block = ["block", "DEMO-1", "--agent", "ada", "--reason", "duplicate"];
    check_ok(&lab.at(T0, &block)?)?;
    ensure!(!lab.tree().exists() && lab.payload("task_blocked")?["previous_state"] == "ready");
    let text = check_ok(&lab.at(T0, &["explain", "DEMO-1"])?)?;
    check_parts(&text, &["ada", "duplicate"])?;
    check_ok(&lab.at(T0, &["reopen", "DEMO-1", "--reason", "different scope"])?)?;
    let old = lab.claim("DEMO-1", "ada", T0)?;
    let next = lab.claim("DEMO-1", "ada", LATER)?;
    let n = lab.events()?;
    error_of(&call(&lab.repo, LATER, &[("WORKCTL_CLAIM", &old)], &block)?)?;
    ensure!(lab.events()? == n && lab.state("DEMO-1")? == "claimed");
    lab.add("DEMO-2", "demo/**")?;
    let later = LATER + 1801;
    lab.claim("DEMO-2", "other", later)?;
    check_ok(&call(
        &lab.repo,
        later,
        &[("WORKCTL_CLAIM", &next)],
        &block,
    )?)?;
    for state in ["in_review", "done"] {
        lab.db()?
            .execute("UPDATE tasks SET state=?1 WHERE id='DEMO-1'", [state])?;
        let n = lab.events()?;
        check_parts(&error_of(&lab.at(later, &block)?)?, &[state, "workctl"])?;
        ensure!(lab.state("DEMO-1")? == state && lab.events()? == n);
    }
    Ok(())
}

// @spec WCTL-HAND-005
#[test]
fn a_claim_and_a_block_of_a_ready_task_have_one_winner() -> Result<()> {
    let lab = Lab::on_branch("main")?;
    for slot in 0..4 {
        let id = format!("T-{slot}");
        lab.add(&id, &format!("{slot}/**"))?;
        let barrier = Barrier::new(2);
        let (claim, block) = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                barrier.wait();
                lab.at(T0, &["claim", &id, "--agent", "amy"])
            });
            barrier.wait();
            let b = lab.at(T0, &["block", &id, "--agent", "bob", "--reason", "wait"]);
            (a.join(), b)
        });
        let claimed = claim
            .map_err(|_| anyhow::anyhow!("claim thread failed"))??
            .status
            .success();
        ensure!(claimed != block?.status.success());
        let file = lab.root.join(format!("wt-t-{slot}/.worktree-lease.json"));
        ensure!(file.exists() == claimed);
        ensure!(lab.state(&id)? == if claimed { "claimed" } else { "blocked" });
    }
    Ok(())
}

impl Lab {
    fn on_branch(branch: &str) -> Result<Self> {
        let folder = folder::create("workctl handoff")?;
        let root = folder.canonicalize()?;
        #[cfg(windows)]
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let lab = Self {
            repo: root.join("project"),
            root,
            _folder: folder,
        };
        // The user's own settings may allow long paths.
        repository::create(
            &lab.repo,
            branch,
            "[core]\nautocrlf = false\nlongpaths = false\n",
        )?;
        commit(&lab.repo, ".gitignore", "/build/\n")?;
        commit(&lab.repo, "demo/greeting.txt", "hello\n")?;
        check_ok(&lab.at(T0, &["init"])?)?;
        Ok(lab)
    }

    /// A repository with the claimed task DEMO-1, and the claim identity.
    fn claimed() -> Result<(Self, String)> {
        let lab = Self::on_branch("main")?;
        lab.add("DEMO-1", "demo/**")?;
        let identity = lab.claim("DEMO-1", "agent-a", T0)?;
        Ok((lab, identity))
    }

    /// DEMO-1 is under review by rita, whose review identity is `r1-ab`.
    fn reviewed() -> Result<Self> {
        let (lab, identity) = Self::claimed()?;
        commit(&lab.tree(), "demo/new.txt", "new\n")?;
        check_ok(&lab.finish(&identity, T0, &[])?)?;
        check_ok(&lab.at(T0, &["integrate", "claim", "DEMO-1", "--agent", "rita"])?)?;
        lab.db()?.execute(
            "UPDATE integration_leases SET review_token = 'r' || fence || '-ab'",
            [],
        )?;
        Ok(lab)
    }

    fn at(&self, now: i64, args: &[&str]) -> Result<Output> {
        call(&self.repo, now, &[], args)
    }

    fn add(&self, id: &str, scope: &str) -> Result<()> {
        let args = [
            "add",
            id,
            "--segment",
            "demo",
            "--title",
            id,
            "--scope",
            scope,
        ];
        check_ok(&self.at(T0, &args)?)?;
        Ok(())
    }

    fn claim(&self, id: &str, agent: &str, now: i64) -> Result<String> {
        let out = self.at(now, &["claim", id, "--agent", agent, "--json"])?;
        let doc: Value = serde_json::from_str(&check_ok(&out)?)?;
        Ok(doc["claim"].as_str().context("identity")?.to_owned())
    }

    /// Finishes DEMO-1 from the primary checkout.
    fn finish(&self, identity: &str, now: i64, options: &[&str]) -> Result<Output> {
        Self::finish_in(&self.repo, identity, now, options)
    }

    fn finish_in(dir: &Path, identity: &str, now: i64, extra: &[&str]) -> Result<Output> {
        let mut args = vec![
            "finish",
            "DEMO-1",
            "--agent",
            "agent-a",
            "--summary",
            "done",
        ];
        args.extend_from_slice(extra);
        call(dir, now, &[("WORKCTL_CLAIM", identity)], &args)
    }

    /// Checkout of DEMO-1.
    fn tree(&self) -> PathBuf {
        self.root.join("wt-demo-1")
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo.join(".git/workctl.db"))?)
    }

    fn state(&self, id: &str) -> Result<String> {
        let sql = "SELECT state FROM tasks WHERE id = ?1";
        Ok(self.db()?.query_row(sql, [id], |row| row.get(0))?)
    }

    fn events(&self) -> Result<i64> {
        let sql = "SELECT count(*) FROM events";
        Ok(self.db()?.query_row(sql, [], |row| row.get(0))?)
    }

    /// Payload of the newest event of this kind for DEMO-1.
    fn payload(&self, kind: &str) -> Result<Value> {
        let raw: String = self.db()?.query_row(
            "SELECT payload FROM events WHERE task_id = 'DEMO-1' AND event_type = ?1
             ORDER BY id DESC LIMIT 1",
            [kind],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    /// Runs `finish` with these options, which must be refused without a trace in the ledger.
    fn refuse(&self, identity: &str, now: i64, options: &[&str]) -> Result<String> {
        let events = self.events()?;
        let error = error_of(&self.finish(identity, now, options)?)?;
        ensure!(self.state("DEMO-1")? == "claimed" && self.events()? == events);
        Ok(error)
    }
}

// @spec WCTL-HAND-001
#[test]
fn uncommitted_changes_are_listed_and_recorded() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    commit(&tree, "demo/gone.txt", "gone\n")?;
    write(&tree, "demo/greeting.txt", "staged\n")?;
    git(&tree, &["add", "demo"])?;
    write(&tree, "demo/greeting.txt", "staged and edited\n")?;
    fs::remove_file(tree.join("demo/gone.txt"))?;
    write(&tree, "demo/not added.txt", "new\n")?;

    let error = lab.refuse(&identity, T0, &[])?;
    let listed = [
        "../wt-demo-1",
        "demo/greeting.txt (staged, unstaged)",
        "demo/gone.txt (unstaged)",
        "demo/not added.txt (untracked)",
    ];
    check_parts(&error, &listed)?;
    ensure!(error.matches("demo/greeting.txt").count() == 1, "{error}");
    check_parts(&error, &["--allow-dirty"])?;

    let text = check_ok(&lab.finish(&identity, T0, &["--allow-dirty"])?)?;
    check_parts(&text, &listed[1..])?;
    let payload = lab.payload("task_finished")?;
    ensure!(
        payload["uncommitted"]
            == json!([
                {"path": "demo/gone.txt", "changes": ["unstaged"]},
                {"path": "demo/greeting.txt", "changes": ["staged", "unstaged"]},
                {"path": "demo/not added.txt", "changes": ["untracked"]},
            ]),
        "{payload:#}"
    );
    ensure!(payload["submitted_oid"] == git(&tree, &["rev-parse", "HEAD"])?);
    ensure!(payload.get("empty").is_none(), "{payload:#}");
    ensure!(fs::read(tree.join("demo/not added.txt"))? == b"new\n");
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn lease_files_and_ignored_files_are_not_unfinished_work() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    commit(&tree, "demo/new.txt", "new\n")?;
    // Without this rule, Git reports the lease files as untracked.
    fs::remove_file(lab.repo.join(".git/info/exclude"))?;
    write(&tree, ".worktree-lease.json.tmp", "half a lease")?;
    write(&tree, "build/output.bin", "built")?;
    let status = git(&tree, &["status", "--porcelain", "--ignored"])?;
    ensure!(status.lines().count() == 3, "{status}");
    // An override that had nothing to let through leaves no trace.
    let options = ["--allow-dirty", "--allow-empty"];
    let text = check_ok(&lab.finish(&identity, T0, &options)?)?;
    ensure!(text.trim() == "Marked DEMO-1 as in_review", "{text}");
    let payload = lab.payload("task_finished")?;
    for field in ["uncommitted", "operation", "empty"] {
        ensure!(payload.get(field).is_none(), "{payload:#}");
    }
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn an_operation_in_progress_is_unfinished_work() -> Result<()> {
    for operation in ["merge", "rebase", "cherry-pick", "revert", "bisect"] {
        let (lab, identity) = Lab::claimed()?;
        let tree = lab.tree();
        commit(&lab.repo, "demo/greeting.txt", "theirs\n")?;
        commit(&tree, "demo/greeting.txt", "ours\n")?;
        let tip = git(&tree, &["rev-parse", "HEAD"])?;
        let conflict = match operation {
            "merge" => vec!["merge", "main"],
            "rebase" => vec!["rebase", "main"],
            "cherry-pick" => vec!["cherry-pick", "main"],
            // The last commit but one wrote a different greeting.
            "revert" => vec!["revert", "--no-edit", "HEAD~1"],
            _ => vec!["bisect", "start", "HEAD", "HEAD~2"],
        };
        let out = command::at(Some(&tree), "git").args(&conflict).output()?;
        ensure!(out.status.success() == (operation == "bisect"), "{out:?}");

        let shown = format!("a {operation} in progress");
        let error = lab.refuse(&identity, T0, &[])?;
        check_parts(&error, &[&shown, "--allow-dirty"])?;
        check_ok(&lab.finish(&identity, T0, &["--allow-dirty"])?)
            .with_context(|| operation.to_owned())?;
        let payload = lab.payload("task_finished")?;
        ensure!(payload["operation"] == operation, "{payload:#}");
        let files = if operation == "bisect" {
            json!([])
        } else {
            json!([{"path": "demo/greeting.txt", "changes": ["unmerged"]}])
        };
        ensure!(payload["uncommitted"] == files, "{payload:#}");
        // The branch moves only when the operation is completed.
        ensure!(payload["submitted_oid"] == tip, "{payload:#}");
    }
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn a_sequence_that_paused_between_two_commits_is_unfinished_work() -> Result<()> {
    for operation in ["cherry-pick", "revert"] {
        let (lab, identity) = Lab::claimed()?;
        let tree = lab.tree();
        // The first commit of the sequence conflicts and the second one would apply.
        let source = if operation == "revert" {
            &tree
        } else {
            commit(&tree, "demo/greeting.txt", "ours\n")?;
            &lab.repo
        };
        commit(source, "demo/second.txt", "second\n")?;
        commit(source, "demo/greeting.txt", "theirs\n")?;
        let oid = |rev: &str| git(source, &["rev-parse", rev]);
        let (greeting, second) = (oid("HEAD")?, oid("HEAD~1")?);
        if operation == "revert" {
            commit(&tree, "demo/greeting.txt", "ours\n")?;
        }
        let out = command::at(Some(&tree), "git")
            .args([operation, &greeting, &second])
            .output()?;
        ensure!(!out.status.success(), "{out:?}");
        write(&tree, "demo/greeting.txt", "both\n")?;
        git(&tree, &["commit", "-qam", "resolved"])?;
        ensure!(git(&tree, &["status", "--porcelain", "--untracked-files=no"])?.is_empty());

        let error = lab.refuse(&identity, T0, &[])?;
        let shown = format!("a {operation} in progress");
        check_parts(&error, &[&shown, "--allow-dirty"])?;
        check_ok(&lab.finish(&identity, T0, &["--allow-dirty"])?)?;
        ensure!(lab.payload("task_finished")?["operation"] == operation);
    }
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn a_checkout_that_is_not_on_the_tasks_branch_cannot_be_overridden() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    commit(&tree, "demo/greeting.txt", "ours\n")?;
    git(&tree, &["checkout", "-q", "--detach"])?;
    let error = lab.refuse(&identity, T0, &["--allow-dirty"])?;
    check_parts(&error, &["detached HEAD", "No option skips this"])?;

    git(&tree, &["checkout", "-qb", "other"])?;
    let error = lab.refuse(&identity, T0, &["--allow-dirty"])?;
    check_parts(&error, &["`other`", "`task/demo-1`"])?;

    // A rebase of another branch says nothing about the task's branch.
    commit(&lab.repo, "demo/greeting.txt", "theirs\n")?;
    let out = command::at(Some(&tree), "git")
        .args(["rebase", "main"])
        .output()?;
    ensure!(!out.status.success());
    let error = lab.refuse(&identity, T0, &["--allow-dirty"])?;
    check_parts(&error, &["during a rebase", "No option skips this"])
}

// @spec WCTL-HAND-001, WCTL-REC-004
#[test]
fn a_folder_that_git_cannot_read_stops_every_finish() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    commit(&tree, "demo/new.txt", "new\n")?;
    let Some(hidden) = Unreadable::inside(&tree.join("demo"))? else {
        return Ok(());
    };
    for options in [
        &[][..],
        &["--allow-dirty"],
        &["--allow-dirty", "--allow-empty"],
    ] {
        let error = lab.refuse(&identity, T0, options)?;
        check_parts(&error, &["deep", "No option skips this"])?;
    }
    hidden.check()
}

// @spec WCTL-HAND-001
#[test]
fn a_removed_checkout_has_nothing_uncommitted() -> Result<()> {
    for registered in [false, true] {
        let (lab, identity) = Lab::claimed()?;
        let tree = lab.tree();
        commit(&tree, "demo/new.txt", "new\n")?;
        if registered {
            fs::remove_dir_all(&tree)?;
        } else {
            fs::remove_file(tree.join(".worktree-lease.json"))?;
            git(&lab.repo, &["worktree", "remove", &tree.to_string_lossy()])?;
        }
        // Git cannot tell a deleted folder from one that somebody moved, so the holder hears of it.
        let text = check_ok(&lab.finish(&identity, T0, &[])?)?;
        ensure!(
            text.contains("`../wt-demo-1` is gone") == registered,
            "{text}"
        );
    }
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn a_checkout_that_is_only_out_of_reach_is_not_taken_for_a_removed_one() -> Result<()> {
    // Somebody moved the folder and works in it.
    let (lab, identity) = Lab::claimed()?;
    commit(&lab.tree(), "demo/new.txt", "new\n")?;
    let moved = lab.root.join("moved");
    fs::rename(lab.tree(), &moved)?;
    write(&moved, "demo/forgotten.txt", "forgotten\n")?;
    let error = error_of(&Lab::finish_in(&moved, &identity, T0, &["--allow-dirty"])?)?;
    check_parts(&error, &["git worktree repair"])?;
    ensure!(lab.state("DEMO-1")? == "claimed");

    // The folder that holds the checkouts is gone, like a drive that is not connected.
    let lab = Lab::on_branch("main")?;
    commit(
        &lab.repo,
        "workctl.toml",
        "schema_version = 1\nprofile = \"generic\"\nworktree_path = \"../drive/{id}\"\n",
    )?;
    fs::create_dir(lab.root.join("drive"))?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    commit(&lab.root.join("drive/demo-1"), "demo/new.txt", "new\n")?;
    fs::rename(lab.root.join("drive"), lab.root.join("unplugged"))?;
    lab.refuse(&identity, T0, &["--allow-dirty"])?;
    fs::rename(lab.root.join("unplugged"), lab.root.join("drive"))?;
    check_ok(&lab.finish(&identity, T0, &[])?)?;
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn a_moved_checkout_is_recognized_without_its_branch() -> Result<()> {
    for case in ["rebase", "no lease file", "repaired"] {
        let (lab, identity) = Lab::claimed()?;
        let tree = lab.tree();
        commit(&tree, "demo/greeting.txt", "ours\n")?;
        if case == "rebase" {
            commit(&lab.repo, "demo/greeting.txt", "theirs\n")?;
            let out = command::at(Some(&tree), "git")
                .args(["rebase", "main"])
                .output()?;
            ensure!(!out.status.success(), "{out:?}");
        } else {
            git(&tree, &["checkout", "-q", "--detach"])?;
        }
        write(&tree, "demo/forgotten.txt", "forgotten\n")?;
        let moved = lab.root.join("moved");
        fs::rename(&tree, &moved)?;
        match case {
            "no lease file" => fs::remove_file(moved.join(".worktree-lease.json"))?,
            // Git knows the new place now, but the ledger does not.
            "repaired" => drop(git(&moved, &["worktree", "repair"])?),
            _ => {}
        }
        let options = ["--allow-dirty", "--allow-empty"];
        let error = error_of(&Lab::finish_in(&moved, &identity, T0, &options)?)
            .with_context(|| case.to_owned())?;
        check_parts(&error, &["`../wt-demo-1`", "git worktree repair"])?;
        ensure!(lab.state("DEMO-1")? == "claimed");

        // The advice works, and the forgotten file is seen again.
        fs::rename(&moved, &tree)?;
        git(&tree, &["worktree", "repair"])?;
        if case != "rebase" {
            git(&tree, &["checkout", "-q", "task/demo-1"])?;
        }
        let error = lab.refuse(&identity, T0, &[])?;
        check_parts(&error, &["demo/forgotten.txt"])?;
    }
    Ok(())
}

/// Git knows the new place, but nothing that Git lists connects it with the task.
// @spec WCTL-HAND-001
#[test]
fn a_moved_checkout_with_a_detached_head_is_mentioned_from_elsewhere() -> Result<()> {
    for case in ["detached", "rebase without a lease file"] {
        let (lab, identity) = Lab::claimed()?;
        let tree = lab.tree();
        commit(&tree, "demo/greeting.txt", "ours\n")?;
        if case == "detached" {
            git(&tree, &["checkout", "-q", "--detach"])?;
        } else {
            commit(&lab.repo, "demo/greeting.txt", "theirs\n")?;
            let out = command::at(Some(&tree), "git")
                .args(["rebase", "main"])
                .output()?;
            ensure!(!out.status.success(), "{out:?}");
            fs::remove_file(tree.join(".worktree-lease.json"))?;
        }
        write(&tree, "demo/forgotten.txt", "forgotten\n")?;
        let moved = lab.root.join("moved");
        fs::rename(&tree, &moved)?;
        git(&moved, &["worktree", "repair"])?;
        // Somebody else's worktree with a detached HEAD is not taken for it.
        let other = lab.root.join("another");
        git(
            &lab.repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &other.to_string_lossy(),
            ],
        )?;
        let text = check_ok(&lab.finish(&identity, T0, &[])?).with_context(|| case.to_owned())?;
        check_parts(&text, &["Note: `../moved`", "was not inspected"])?;
        ensure!(!text.contains("another"), "{text}");
    }
    Ok(())
}

// @spec WCTL-HAND-002
#[test]
fn a_commit_that_the_target_already_has_needs_an_override() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    let error = lab.refuse(&identity, T0, &[])?;
    check_parts(&error, &["already in `main`", "--allow-empty"])?;

    // Merged by hand, and the target has moved on.
    commit(&tree, "demo/new.txt", "new\n")?;
    git(
        &lab.repo,
        &["merge", "-q", "--no-ff", "-m", "by hand", "task/demo-1"],
    )?;
    commit(&lab.repo, "demo/later.txt", "later\n")?;
    lab.refuse(&identity, T0, &[])?;

    // Each override lets through only what it names.
    write(&tree, "demo/forgotten.txt", "forgotten\n")?;
    let error = lab.refuse(&identity, T0, &["--allow-empty"])?;
    check_parts(&error, &["demo/forgotten.txt", "--allow-dirty"])?;
    let error = lab.refuse(&identity, T0, &["--allow-dirty"])?;
    check_parts(&error, &["--allow-empty"])?;
    check_ok(&lab.finish(&identity, T0, &["--allow-dirty", "--allow-empty"])?)?;
    let payload = lab.payload("task_finished")?;
    ensure!(payload["empty"] == true, "{payload:#}");
    ensure!(
        payload["uncommitted"][0]["path"] == "demo/forgotten.txt",
        "{payload:#}"
    );
    Ok(())
}

// @spec WCTL-HAND-002
#[test]
fn without_a_target_branch_nothing_is_compared() -> Result<()> {
    let lab = Lab::on_branch("trunk")?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    check_ok(&lab.finish(&identity, T0, &[])?)?;
    ensure!(lab.payload("task_finished")?.get("empty").is_none());
    Ok(())
}

// @spec WCTL-HAND-001
#[test]
fn a_commit_during_the_inspection_is_noticed() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    write(&tree, ".gitattributes", "demo/greeting.txt filter=race\n")?;
    git(&tree, &["add", ".gitattributes"])?;
    git(&tree, &["commit", "-qm", "attributes"])?;
    let late = git(
        &tree,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "late"],
    )?;
    // Git runs this filter while `finish` inspects the checkout, because the file looks touched.
    let script = format!("cat; git update-ref refs/heads/task/demo-1 {late}");
    git(&tree, &["config", "filter.race.clean", &script])?;
    write(&tree, "demo/greeting.txt", "hello\n")?;

    let error = lab.refuse(&identity, T0, &[])?;
    check_parts(&error, &["moved while", "run the same command again"])?;
    check_ok(&lab.finish(&identity, T0, &[])?)?;
    ensure!(lab.payload("task_finished")?["submitted_oid"] == late);
    Ok(())
}

// @spec WCTL-HAND-003
#[test]
fn an_expired_claim_finishes_only_if_nothing_blocks_it() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    commit(&lab.tree(), "demo/new.txt", "new\n")?;
    lab.add("DEMO-2", "demo/greeting.txt")?;
    lab.claim("DEMO-2", "agent-b", LATER)?;
    let error = lab.refuse(&identity, LATER, &["--allow-dirty", "--allow-empty"])?;
    check_parts(
        &error,
        &[
            "expired",
            "[scope] DEMO-2",
            "agent-b",
            "workctl recover DEMO-1",
        ],
    )?;
    // Nobody took the task over and the other lease has expired as well.
    check_ok(&lab.finish(&identity, 2 * LATER - T0, &[])?)?;
    ensure!(lab.state("DEMO-1")? == "in_review");
    Ok(())
}

// @spec WCTL-HAND-003
#[test]
fn a_claim_during_the_inspection_stops_an_expired_finish() -> Result<()> {
    let (lab, identity) = Lab::claimed()?;
    let tree = lab.tree();
    commit(&tree, ".gitattributes", "demo/greeting.txt filter=race\n")?;
    lab.add("DEMO-2", "demo/greeting.txt")?;
    // Git runs this filter while `finish` inspects the checkout, because the file looks touched.
    // Nothing blocked DEMO-1 before that, so only a decision inside the transaction can refuse.
    let script = format!(
        "cat; unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX; cd '{}' && '{}' claim DEMO-2 --agent agent-b >/dev/null 2>&1",
        lab.repo.display(),
        Path::new(WORKCTL).display()
    )
    .replace('\\', "/");
    git(&tree, &["config", "filter.race.clean", &script])?;
    write(&tree, "demo/greeting.txt", "hello\n")?;
    ensure!(lab.state("DEMO-2")? == "ready");

    let error = error_of(&lab.finish(&identity, LATER, &[])?)?;
    check_parts(&error, &["expired", "[scope] DEMO-2", "agent-b"])?;
    ensure!(lab.state("DEMO-1")? == "claimed" && lab.state("DEMO-2")? == "claimed");
    Ok(())
}

// @spec WCTL-HAND-003
#[test]
fn an_expired_finish_never_passes_a_newer_overlapping_claim() -> Result<()> {
    for _ in 0..4 {
        let (lab, identity) = Lab::claimed()?;
        commit(&lab.tree(), "demo/new.txt", "new\n")?;
        lab.add("DEMO-2", "demo/greeting.txt")?;
        let barrier = Barrier::new(2);
        let (finished, claimed) = std::thread::scope(|scope| {
            let finish = scope.spawn(|| {
                barrier.wait();
                lab.finish(&identity, LATER, &[])
            });
            barrier.wait();
            let claimed = lab.at(LATER, &["claim", "DEMO-2", "--agent", "agent-b"]);
            (finish.join(), claimed)
        });
        let finished = finished.map_err(|_| anyhow::anyhow!("a thread failed"))??;
        check_ok(&claimed?)?;
        if finished.status.success() {
            // Then it came first. A task that waits for its review blocks nobody.
            let sql = "SELECT group_concat(task_id) FROM (SELECT task_id FROM events
                 WHERE event_type = 'task_finished'
                    OR (event_type = 'task_claimed' AND task_id = 'DEMO-2') ORDER BY id)";
            let order: String = lab.db()?.query_row(sql, [], |row| row.get(0))?;
            ensure!(order == "DEMO-1,DEMO-2", "{order}");
        } else {
            check_parts(&error_of(&finished)?, &["DEMO-2"])?;
            ensure!(lab.state("DEMO-1")? == "claimed");
        }
    }
    Ok(())
}

// @spec WCTL-HAND-004, WCTL-LEASE-003
#[test]
fn a_live_review_ends_only_with_its_identity_or_a_forced_reason() -> Result<()> {
    let reopen = ["reopen", "DEMO-1"];
    let with = |options: &[&'static str]| [&reopen, options].concat();

    let lab = Lab::reviewed()?;
    let events = lab.events()?;
    for options in [
        &[][..],
        &["--reason", "mine"],
        &["--review", "r1-ac"],
        &["--force"],
        &["--force", "--reason", "  "],
        &["--force", "--review", "r2-ab"],
    ] {
        let error = error_of(&lab.at(T0 + 60, &with(options))?)?;
        check_parts(&error, &["`rita`", "1740s", "--force", "--reason"])?;
        ensure!(!error.contains("r1-ab"), "leaked the identity: {error}");
        ensure!(lab.state("DEMO-1")? == "in_review" && lab.events()? == events);
    }

    // The reviewer may, from the environment too, and then nothing is forced.
    let envs = [("WORKCTL_REVIEW", "r1-ab")];
    check_ok(&call(&lab.repo, T0 + 60, &envs, &with(&["--force"]))?)?;
    ensure!(
        lab.payload("task_reopened")?
            == json!({"previous_state": "in_review", "reason": "", "review_fence": 1,
                      "reviewer": "rita", "forced": false})
    );
    ensure!(lab.state("DEMO-1")? == "ready");

    let lab = Lab::reviewed()?;
    let forced = with(&["--force", "--reason", "rita left"]);
    check_ok(&lab.at(T0 + 60, &forced)?)?;
    ensure!(
        lab.payload("task_reopened")?
            == json!({"previous_state": "in_review", "reason": "rita left", "review_fence": 1,
                      "reviewer": "rita", "forced": true})
    );
    Ok(())
}

// @spec WCTL-HAND-004
#[test]
fn a_live_review_without_an_identity_needs_force() -> Result<()> {
    let lab = Lab::reviewed()?;
    lab.db()?
        .execute("UPDATE integration_leases SET review_token = NULL", [])?;
    let error = error_of(&lab.at(T0, &["reopen", "DEMO-1", "--review", "r1-ab"])?)?;
    check_parts(&error, &["`rita`", "older version", "--force"])?;
    let forced = ["reopen", "DEMO-1", "--force", "--reason", "stuck"];
    check_ok(&lab.at(T0, &forced)?)?;
    ensure!(lab.payload("task_reopened")?["forced"] == true);
    Ok(())
}

// @spec WCTL-HAND-004
#[test]
fn a_review_that_is_over_protects_nothing() -> Result<()> {
    for sql in [
        // It expires at the moment of the call.
        "UPDATE integration_leases SET expires_at = 1800000000",
        "UPDATE integration_leases SET phase = 'released'",
        "UPDATE integration_leases SET task_fence = 0",
        "DELETE FROM integration_leases",
    ] {
        let lab = Lab::reviewed()?;
        lab.db()?.execute(sql, [])?;
        check_ok(&lab.at(T0, &["reopen", "DEMO-1"])?)?;
        ensure!(
            lab.payload("task_reopened")? == json!({"previous_state": "in_review", "reason": ""}),
            "{sql}"
        );
    }
    Ok(())
}
