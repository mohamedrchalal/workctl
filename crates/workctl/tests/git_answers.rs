//! Which questions a command asks Git, and that it asks again wherever the answer can change.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/repository.rs"]
mod repository;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

use folder::Folder;
use repository::git;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const RULES: &str = "schema_version = 1\nprofile = \"generic\"\n";

/// A disposable repository whose `main` has a `workctl.toml`, with the ledger and two tasks.
struct Desk {
    root: Folder,
    repo: PathBuf,
}

impl Desk {
    fn new() -> Result<Self> {
        let root = folder::create("workctl answers")?;
        let desk = Self {
            repo: root.join("repo"),
            root,
        };
        repository::create(&desk.repo, "main", "")?;
        fs::write(desk.repo.join("workctl.toml"), RULES)?;
        git(&desk.repo, &["add", "."])?;
        git(&desk.repo, &["commit", "-qm", "base"])?;
        desk.asked(&desk.repo, &["init"], "")?;
        for (id, scope) in [("APP-1", "a/**"), ("APP-2", "b/**")] {
            let add = ["add", id, "--segment", "s", "--title", id, "--scope", scope];
            desk.asked(&desk.repo, &add, "")?;
        }
        Ok(desk)
    }

    fn tree(&self) -> PathBuf {
        self.root.join("wt-app-1")
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        let out = command::at(Some(&self.repo), WORKCTL).args(args).output()?;
        ensure!(out.status.success(), "{args:?}: {out:?}");
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    /// Claims `APP-1` and returns the identity.
    fn claim(&self) -> Result<String> {
        let claim = self.json(&["claim", "APP-1", "--agent", "ada", "--json"])?;
        Ok(claim["claim"].as_str().context("identity")?.to_owned())
    }

    /// Runs a command, which must succeed, and returns the Git commands that it started, one by one
    /// and without `git`.
    fn asked(&self, dir: &Path, args: &[&str], claim: &str) -> Result<Vec<String>> {
        let log = self.root.join("trace");
        let mut workctl = command::at(Some(dir), WORKCTL);
        workctl.args(args).env("GIT_TRACE", &log);
        if !claim.is_empty() {
            workctl.env("WORKCTL_CLAIM", claim);
        }
        let out = workctl.output()?;
        ensure!(out.status.success(), "{args:?}: {out:?}");
        let trace = fs::read_to_string(&log)?;
        fs::remove_file(&log)?;
        let started = trace
            .lines()
            .filter_map(|line| line.split_once("trace: built-in: git "));
        Ok(started.map(|(_, asked)| asked.to_owned()).collect())
    }
}

fn count(asked: &[String], part: &str) -> usize {
    asked.iter().filter(|call| call.contains(part)).count()
}

/// Neither place can change while a command runs. A look at claimable tasks asks for the Git
/// directory itself once, because it ignores the variables that Git sets for a hook.
// @spec WCTL-GIT-001
#[test]
fn a_command_asks_only_once_where_it_is() -> Result<()> {
    const COMMON: &str = "rev-parse --path-format=absolute --git-common-dir";
    let desk = Desk::new()?;
    let check = |dir: &Path, args: &[&str], claim: &str, common: usize| -> Result<()> {
        let asked = desk.asked(dir, args, claim)?;
        ensure!(
            count(&asked, "rev-parse --git-common-dir") == 0
                && count(&asked, COMMON) == common
                && count(&asked, "rev-parse --show-toplevel") <= 1,
            "{args:?}: {asked:#?}"
        );
        Ok(())
    };
    check(&desk.repo, &["context", "APP-1"], "", 1)?;
    check(&desk.repo, &["ready"], "", 2)?;
    check(&desk.repo, &["claim", "APP-2", "--agent", "ada"], "", 2)?;
    let identity = desk.claim()?;
    check(&desk.repo, &["doctor"], "", 1)?;
    check(&desk.tree(), &["verify-write"], &identity, 1)?;
    check(&desk.tree(), &["verify-write", "--hook"], &identity, 1)?;
    let heartbeat = ["heartbeat", "APP-1", "--agent", "ada"];
    check(&desk.tree(), &heartbeat, &identity, 1)
}

// @spec WCTL-GIT-001, WCTL-CFG-003
#[test]
fn the_rules_of_one_commit_are_read_once() -> Result<()> {
    let desk = Desk::new()?;
    for (args, tips) in [
        (&["summary"][..], 2),
        (&["doctor"], 2),
        (&["claim", "APP-1", "--agent", "ada"], 2),
    ] {
        let asked = desk.asked(&desk.repo, args, "")?;
        ensure!(
            count(&asked, "ls-tree") == 1 && count(&asked, "cat-file") == 1,
            "{args:?}: {asked:#?}"
        );
        ensure!(
            count(&asked, "refs/heads/main^{commit}") == tips,
            "{args:?} must ask where the target is each time: {asked:#?}"
        );
    }
    // Without a file in the checkout there is nothing to point out.
    git(&desk.repo, &["rm", "-q", "workctl.toml"])?;
    git(&desk.repo, &["commit", "-qm", "remove"])?;
    let asked = desk.asked(&desk.repo, &["claim", "APP-2", "--agent", "ada"], "")?;
    ensure!(count(&asked, "ls-tree") == 1, "{asked:#?}");
    ensure!(count(&asked, "refs/heads/main^{commit}") == 1, "{asked:#?}");
    Ok(())
}

/// The hook runs for every commit in the clone, so each question costs everybody time.
// @spec WCTL-HOOK-004, WCTL-GIT-001
#[test]
fn the_hook_asks_only_what_it_needs() -> Result<()> {
    let desk = Desk::new()?;
    let identity = desk.claim()?;
    let hook = ["verify-write", "--hook"];
    let place = [
        "rev-parse --path-format=absolute --git-common-dir",
        "rev-parse --show-toplevel",
        "branch --show-current",
    ];
    let outside = desk.asked(&desk.repo, &hook, "")?;
    ensure!(outside == place, "{outside:#?}");
    let inside = desk.asked(&desk.tree(), &hook, &identity)?;
    ensure!(
        inside.starts_with(&place.map(str::to_owned)) && inside.len() == 6,
        "{inside:#?}"
    );
    for once in [
        "branch --show-current",
        "--abbrev-ref HEAD",
        "diff --cached",
    ] {
        ensure!(count(&inside, once) == 1, "{once}: {inside:#?}");
    }
    Ok(())
}

/// Every task here has a checkout that somebody left, so `ready` has to look at both.
// @spec WCTL-READY-006, WCTL-READY-001
#[test]
fn explaining_a_task_looks_at_its_own_checkout_only() -> Result<()> {
    const LOOK: &str = "--show-toplevel --absolute-git-dir";
    let desk = Desk::new()?;
    desk.claim()?;
    desk.asked(&desk.repo, &["claim", "APP-2", "--agent", "bob"], "")?;
    fs::create_dir(desk.tree().join("a"))?;
    fs::write(desk.tree().join("a/left.txt"), "left\n")?;
    let ledger = Connection::open(desk.repo.join(".git/workctl.db"))?;
    ledger.execute("UPDATE tasks SET lease_expires_at = 1", [])?;

    let all = desk.asked(&desk.repo, &["ready"], "")?;
    ensure!(count(&all, LOOK) == 2, "{all:#?}");
    let ready = desk.json(&["ready", "--all", "--json"])?;
    for (at, id, status) in [
        (0, "APP-1", "recovery_required"),
        (1, "APP-2", "expired_reclaimable"),
    ] {
        for args in [&["explain", id][..], &["ready", "--task", id]] {
            let one = desk.asked(&desk.repo, args, "")?;
            ensure!(count(&one, LOOK) == 1, "{args:?}: {one:#?}");
        }
        let mut one = desk.json(&["explain", id, "--json"])?;
        ensure!(one["status"] == status, "{one:#}");
        // The clock may have gone on between the two commands.
        one["now_epoch"] = ready["now_epoch"].clone();
        one["lease_remaining_seconds"] = ready["tasks"][at]["lease_remaining_seconds"].clone();
        ensure!(one == ready["tasks"][at], "{one:#} is not {ready:#}");
    }
    Ok(())
}

/// The names of all other tasks still count, although nobody looks at their checkouts. `add` refuses
/// such a pair, but an older ledger can have one.
// @spec WCTL-READY-006, WCTL-READY-001
#[test]
fn explaining_a_task_still_compares_its_id_with_all_others() -> Result<()> {
    let desk = Desk::new()?;
    let ledger = Connection::open(desk.repo.join(".git/workctl.db"))?;
    ledger.execute("UPDATE tasks SET id = 'app-1' WHERE id = 'APP-2'", [])?;
    let all = desk.json(&["ready", "--all", "--json"])?;
    for (at, id) in [(0, "APP-1"), (1, "app-1")] {
        let mut one = desk.json(&["explain", id, "--json"])?;
        ensure!(one["claimable"] == false, "{one:#}");
        one["now_epoch"] = all["now_epoch"].clone();
        ensure!(one == all["tasks"][at], "{one:#} is not {all:#}");
    }
    Ok(())
}

/// Without `--candidate`, the submission itself is the candidate. It contains itself, but only Git
/// knows whether it contains the target.
// @spec WCTL-GIT-001, WCTL-INT-001
#[test]
fn nobody_asks_whether_a_commit_contains_itself() -> Result<()> {
    let desk = Desk::new()?;
    let identity = desk.claim()?;
    let tree = desk.tree();
    fs::create_dir(tree.join("a"))?;
    fs::write(tree.join("a/work.txt"), "work\n")?;
    git(&tree, &["add", "."])?;
    git(&tree, &["commit", "-qm", "work"])?;
    let finish = ["finish", "APP-1", "--agent", "ada", "--summary", "done"];
    desk.asked(&tree, &finish, &identity)?;

    let claim = ["integrate", "claim", "APP-1", "--agent", "bob"];
    let asked = desk.asked(&tree, &claim, "")?;
    let [base, source] = ["main", "task/app-1"].map(|name| git(&tree, &["rev-parse", name]));
    let (base, source) = (base?, source?);
    ensure!(
        count(&asked, "merge-base") == 1
            && count(&asked, &format!("--is-ancestor -- {base} {source}")) == 1,
        "{asked:#?}"
    );
    Ok(())
}

// @spec WCTL-GIT-001, WCTL-GC-001
#[test]
fn a_preview_of_the_cleanup_looks_up_the_target_once() -> Result<()> {
    let desk = Desk::new()?;
    let asked = desk.asked(&desk.repo, &["gc-worktrees"], "")?;
    ensure!(
        count(&asked, "refs/heads/main^{commit}") == 1 && count(&asked, "ls-tree") == 1,
        "{asked:#?}"
    );
    Ok(())
}
