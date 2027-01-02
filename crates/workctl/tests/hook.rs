//! The commit hook: which commits it checks, and what installing it leaves alone.
//!
//! Every repository, hook folder and copy of workctl here is in the test's own temporary directory.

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
#[path = "support/resolved.rs"]
mod resolved;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;

use folder::Folder;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const EXE: &str = std::env::consts::EXE_SUFFIX;
const PERSON: Option<&str> = None;

/// A repository with one task, `APP-1`, whose scope is `a/**`.
struct Shop {
    root: Folder,
    repo: PathBuf,
}

fn shown(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Makes a copy of workctl that can be started at once.
fn copy_workctl(to: &Path) -> Result<()> {
    program::copy(Path::new(WORKCTL), to)
}

/// `PATH` without the folders that contain a workctl of the person who runs the tests.
fn plain_path() -> Result<OsString> {
    let path = std::env::var_os("PATH").context("PATH is not set")?;
    let clean = std::env::split_paths(&path)
        .filter(|dir| !dir.join("workctl").exists() && !dir.join(format!("workctl{EXE}")).exists());
    Ok(std::env::join_paths(clean)?)
}

impl Shop {
    /// A repository without a ledger.
    fn bare() -> Result<Self> {
        let root = folder::create("workctl hook")?;
        let shop = Self {
            repo: root.join("shop"),
            root,
        };
        fs::create_dir(&shop.repo)?;
        fs::write(
            shop.root.join("gitconfig"),
            "[user]\n\tname = Hook test\n\temail = hook@example.invalid\n[maintenance]\n\tauto = false\n",
        )?;
        shop.git(&["init", "-q", "-b", "main"])?;
        fs::create_dir(shop.repo.join("a"))?;
        shop.write("a/x.txt", "base\n")?;
        shop.write("b.txt", "base\n")?;
        shop.git(&["add", "."])?;
        shop.git(&["commit", "-qm", "base"])?;
        Ok(shop)
    }

    /// The same with the hook, and `APP-1` claimed by `ada`. Returns the task's checkout as well.
    fn claimed() -> Result<(Self, PathBuf)> {
        let shop = Self::bare()?;
        shop.ok(&["init", "--hook"])?;
        shop.ok(&[
            "add",
            "APP-1",
            "--segment",
            "a",
            "--title",
            "T",
            "--scope",
            "a/**",
        ])?;
        shop.ok(&["claim", "APP-1", "--agent", "ada"])?;
        let tree = shop.root.join("wt-app-1");
        Ok((shop, tree))
    }

    fn command(&self, dir: &Path, program: &str) -> Result<Command> {
        let mut command = command::at(Some(dir), program);
        command
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &*self.root)
            .env("GIT_EDITOR", "true")
            .env("PATH", plain_path()?);
        Ok(command)
    }

    fn write(&self, name: &str, text: &str) -> Result<()> {
        Ok(fs::write(self.repo.join(name), text)?)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.git_in(&self.repo, args)
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.command(dir, "git")?.args(args).output()?;
        ensure!(out.status.success(), "git {args:?}: {}", shown(&out));
        Ok(shown(&out).trim().to_owned())
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        self.ok_with(WORKCTL, &self.repo, args)
    }

    fn ok_with(&self, program: &str, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.command(dir, program)?.args(args).output()?;
        ensure!(out.status.success(), "{args:?}: {}", shown(&out));
        ensure!(out.stderr.is_empty(), "{args:?}: {}", shown(&out));
        let shown = String::from_utf8(out.stdout)?;
        if args.first() == Some(&"init") {
            // Git separates folders with `/` on Windows too. A quoted `'` in the line to add has a
            // `\` everywhere.
            let paths = shown.replace(r"'\''", "");
            ensure!(!cfg!(windows) || !paths.contains('\\'), "{shown}");
        }
        Ok(shown)
    }

    /// Starts `git commit` as somebody who holds `claim`.
    fn commit(&self, dir: &Path, claim: Option<&str>, args: &[&str]) -> Result<Output> {
        let mut git = self.command(dir, "git")?;
        git.arg("commit").args(["-m", "work"]).args(args);
        if let Some(claim) = claim {
            git.env("WORKCTL_CLAIM", claim);
        }
        Ok(git.output()?)
    }

    fn passes(&self, dir: &Path, claim: Option<&str>, args: &[&str]) -> Result<String> {
        let before = self.head(dir)?;
        let out = self.commit(dir, claim, args)?;
        ensure!(out.status.success(), "commit {args:?}: {}", shown(&out));
        ensure!(self.head(dir)? != before, "commit {args:?} made nothing");
        Ok(shown(&out))
    }

    fn refused(
        &self,
        dir: &Path,
        claim: Option<&str>,
        args: &[&str],
        parts: &[&str],
    ) -> Result<()> {
        let before = self.head(dir)?;
        let out = self.commit(dir, claim, args)?;
        let shown = shown(&out);
        ensure!(!out.status.success(), "commit {args:?} passed: {shown}");
        ensure!(self.head(dir)? == before, "commit {args:?} was made");
        for part in parts {
            ensure!(shown.contains(part), "`{part}` missing: {shown}");
        }
        Ok(())
    }

    /// The commit that is checked out, or nothing on a branch without one.
    fn head(&self, dir: &Path) -> Result<String> {
        let out = self
            .command(dir, "git")?
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .output()?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn ledger(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo.join(".git/workctl.db"))?)
    }

    /// Lets the claim on `APP-1` be expired while `during` runs. Release builds have no test clock,
    /// so the ledger changes and not the time.
    fn while_expired(&self, during: impl FnOnce() -> Result<()>) -> Result<()> {
        let ledger = self.ledger()?;
        let ends = "SELECT lease_expires_at FROM tasks WHERE id = 'APP-1'";
        let ends: i64 = ledger.query_row(ends, [], |row| row.get(0))?;
        let set = "UPDATE tasks SET lease_expires_at = ?1 WHERE id = 'APP-1'";
        ledger.execute(set, [1])?;
        during()?;
        ledger.execute(set, [ends])?;
        Ok(())
    }

    fn hook(&self) -> PathBuf {
        self.repo.join(".git/hooks/pre-commit")
    }

    fn stage(&self, dir: &Path, name: &str, text: &str) -> Result<()> {
        fs::write(dir.join(name), text)?;
        self.git_in(dir, &["add", name])?;
        Ok(())
    }
}

/// The line that `init --hook` asks people to add.
fn line_to_add(shown: &str) -> Result<&str> {
    shown
        .lines()
        .find(|line| line.starts_with("  ") && line.contains("verify-write --hook"))
        .map(str::trim)
        .with_context(|| format!("no line to add: {shown}"))
}

// @spec WCTL-HOOK-002
#[test]
fn commits_that_belong_to_no_task_pass_in_silence() -> Result<()> {
    let (shop, _tree) = Shop::claimed()?;
    shop.stage(&shop.repo, "b.txt", "mine\n")?;
    let shown = shop.passes(&shop.repo, PERSON, &["-q"])?;
    ensure!(shown.is_empty(), "{shown}");
    fs::write(shop.repo.join("a/x.txt"), "mine\n")?;
    shop.passes(&shop.repo.join("a"), PERSON, &["-qa"])?;
    shop.passes(
        &shop.repo,
        PERSON,
        &["-q", "--amend", "--allow-empty", "-mnew"],
    )?;

    // Somebody's own worktree, on a branch, detached, and on a branch without commits.
    let own = shop.root.join("own");
    let place = own.to_string_lossy();
    shop.git(&["worktree", "add", "-q", "-b", "mine", &place])?;
    shop.stage(&own, "b.txt", "own\n")?;
    shop.passes(&own, PERSON, &["-q"])?;
    shop.git_in(&own, &["checkout", "-q", "--detach"])?;
    shop.stage(&own, "b.txt", "detached\n")?;
    shop.passes(&own, PERSON, &["-q"])?;
    shop.git_in(&own, &["checkout", "-q", "--orphan", "fresh"])?;
    shop.passes(&own, PERSON, &["-q"])?;

    // A merge with a conflict ends in an ordinary commit.
    shop.git(&["checkout", "-q", "-b", "side", "HEAD~2"])?;
    shop.stage(&shop.repo, "b.txt", "side\n")?;
    shop.passes(&shop.repo, PERSON, &["-q"])?;
    let merge = shop
        .command(&shop.repo, "git")?
        .args(["merge", "main"])
        .output()?;
    ensure!(
        !merge.status.success(),
        "no conflict: {}",
        self::shown(&merge)
    );
    shop.stage(&shop.repo, "b.txt", "both\n")?;
    shop.passes(&shop.repo, PERSON, &["-q"])?;
    Ok(())
}

// @spec WCTL-LEASE-004, WCTL-HAND-005, WCTL-HAND-006
#[test]
fn blocking_fences_the_old_writer_immediately_and_after_reclaim() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let old = identity::of(&shop.repo, "APP-1")?;
    shop.ok(&[
        "block", "APP-1", "--agent", "ada", "--claim", &old, "--reason", "wait",
    ])?;
    shop.stage(&tree, "a/x.txt", "edit")?;
    shop.refused(&tree, Some(&old), &[], &["workctl reopen APP-1 --reason"])?;
    shop.git_in(&tree, &["restore", "--staged", "--worktree", "a/x.txt"])?;
    shop.ok(&["reopen", "APP-1", "--reason", "continue"])?;
    shop.ok(&["claim", "APP-1", "--agent", "bob"])?;
    shop.stage(&tree, "a/x.txt", "again")?;
    shop.refused(&tree, Some(&old), &[], &["APP-1"])?;
    shop.passes(&tree, Some(&identity::of(&shop.repo, "APP-1")?), &[])?;
    Ok(())
}

// @spec WCTL-HOOK-002, WCTL-LEASE-005
#[test]
fn an_expired_commit_only_suggests_a_heartbeat_that_can_work() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    shop.stage(&tree, "a/x.txt", "keep this change\n")?;
    shop.ok(&[
        "add",
        "APP-2",
        "--segment",
        "a",
        "--title",
        "T",
        "--scope",
        "a/x.txt",
    ])?;
    shop.while_expired(|| {
        shop.refused(&tree, holder, &[], &["workctl heartbeat APP-1 --agent ada"])?;
        shop.ok(&["claim", "APP-2", "--agent", "ben"])?;
        let before = shop.head(&tree)?;
        let out = shop.commit(&tree, holder, &[])?;
        let message = shown(&out);
        ensure!(
            !out.status.success() && shop.head(&tree)? == before,
            "{message}"
        );
        ensure!(!message.contains("heartbeat"), "{message}");
        for part in [
            "lease expired for `APP-1`",
            "[scope] APP-2",
            "agent=ben",
            "ttl=",
            "a/** overlaps a/x.txt",
            "workctl recover APP-1",
        ] {
            ensure!(message.contains(part), "{part} missing: {message}");
        }
        ensure!(shop.git_in(&tree, &["show", ":a/x.txt"])?.trim() == "keep this change");
        Ok(())
    })
}

// @spec WCTL-HOOK-001, WCTL-HOOK-002, WCTL-LEASE-004, WCTL-SCOPE-003
#[test]
fn a_commit_in_a_task_checkout_is_checked_whatever_way_it_is_made() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    let stranger = "f1-00000000000000000000000000000000";

    shop.stage(&tree, "a/x.txt", "one\n")?;
    shop.refused(&tree, PERSON, &[], &["WORKCTL_CLAIM", "`APP-1`"])?;
    shop.refused(&tree, Some(stranger), &[], &["`APP-1`", "identity"])?;
    shop.passes(&tree, holder, &[])?;
    shop.refused(&tree, PERSON, &["--amend"], &["WORKCTL_CLAIM"])?;
    shop.passes(&tree, holder, &["--amend", "-mbetter"])?;

    // Git gives the hook a temporary index for `-a` and for a path. It must be the one checked.
    fs::write(tree.join("b.txt"), "outside\n")?;
    fs::write(tree.join("a/x.txt"), "two\n")?;
    shop.refused(&tree, holder, &["-a"], &["b.txt"])?;
    shop.refused(&tree, holder, &["b.txt"], &["b.txt"])?;
    shop.passes(&tree, holder, &["a/x.txt"])?;
    shop.git_in(&tree, &["add", "b.txt"])?;
    shop.refused(&tree, holder, &[], &["b.txt"])?;
    fs::write(tree.join("a/x.txt"), "three\n")?;
    shop.passes(&tree.join("a"), holder, &["x.txt"])?;
    let changed = shop.git_in(&tree, &["show", "--format=", "--name-only", "HEAD"])?;
    ensure!(changed == "a/x.txt", "{changed}");

    // Skipping the hook is possible. The review compares the commit with the scope.
    shop.passes(&tree, PERSON, &["--no-verify"])?;
    Ok(())
}

// @spec WCTL-HOOK-002
#[test]
fn an_agent_that_no_longer_holds_the_task_cannot_commit_in_its_checkout() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    shop.stage(&tree, "a/x.txt", "one\n")?;

    shop.while_expired(|| shop.refused(&tree, holder, &[], &["lease expired"]))?;

    // Without its lease file the checkout is still the task's: by its path, and by its branch.
    let lease = tree.join(".worktree-lease.json");
    let kept = fs::read(&lease)?;
    fs::remove_file(&lease)?;
    shop.refused(&tree, holder, &[], &["`APP-1`", ".worktree-lease.json"])?;
    shop.git_in(&tree, &["checkout", "-q", "-b", "elsewhere"])?;
    shop.refused(&tree, holder, &[], &["`APP-1`"])?;
    let moved = shop.root.join("moved");
    shop.git(&[
        "worktree",
        "move",
        &tree.to_string_lossy(),
        &moved.to_string_lossy(),
    ])?;
    shop.git_in(&moved, &["checkout", "-q", "task/app-1"])?;
    shop.refused(&moved, holder, &[], &["`APP-1`"])?;
    // Only the lease file is left as a sign. Nothing in it can be read.
    shop.git_in(&moved, &["checkout", "-q", "elsewhere"])?;
    fs::write(moved.join(".worktree-lease.json"), "{")?;
    shop.refused(&moved, holder, &[], &["lease"])?;

    shop.git_in(&moved, &["checkout", "-q", "task/app-1"])?;
    shop.git(&[
        "worktree",
        "move",
        &moved.to_string_lossy(),
        &tree.to_string_lossy(),
    ])?;
    fs::write(&lease, kept)?;
    shop.passes(&tree, holder, &[])?;
    let finish = [
        "finish",
        "APP-1",
        "--agent",
        "ada",
        "--claim",
        &claim,
        "--summary",
        "done",
    ];
    shop.ok(&finish)?;
    shop.stage(&tree, "a/x.txt", "after\n")?;
    shop.refused(&tree, holder, &[], &["in_review"])?;

    // Another agent takes over in the same checkout. The first one still has its identity.
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;
    shop.ok(&["reopen", "APP-1", "--reason", "more to do"])?;
    shop.ok(&["claim", "APP-1", "--agent", "bob"])?;
    shop.stage(&tree, "a/x.txt", "zombie\n")?;
    shop.refused(&tree, holder, &[], &["`APP-1`"])?;
    let next = identity::of(&shop.repo, "APP-1")?;
    shop.passes(&tree, Some(&next), &[])?;
    Ok(())
}

/// A commit contains only the staged commit of a submodule. Build output and changed files in it do
/// not count. `--staged` is from earlier versions and changes nothing.
// @spec WCTL-SCOPE-002
#[test]
fn a_submodule_counts_only_with_its_staged_commit() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let sub = tree.join("sub");
    fs::create_dir(&sub)?;
    shop.git_in(&sub, &["init", "-q"])?;
    shop.stage(&sub, "lib.txt", "one\n")?;
    shop.git_in(&sub, &["commit", "-qm", "one"])?;
    shop.git_in(&tree, &["-c", "advice.addEmbeddedRepo=false", "add", "sub"])?;
    shop.git_in(&tree, &["commit", "-q", "--no-verify", "-m", "sub"])?;
    // The settings of a repository must not hide a submodule either.
    shop.git(&["config", "diff.ignoreSubmodules", "all"])?;
    let unaffected = || -> Result<()> {
        for more in [&[][..], &["--staged"]] {
            let mut check = shop.command(&tree, WORKCTL)?;
            check.arg("verify-write").args(more);
            let out = check.env("WORKCTL_CLAIM", &claim).output()?;
            ensure!(out.status.success(), "{}", shown(&out));
        }
        Ok(())
    };
    fs::write(sub.join("build.o"), "output\n")?;
    unaffected()?;
    fs::write(sub.join("lib.txt"), "two\n")?;
    unaffected()?;
    shop.git_in(&sub, &["commit", "-qam", "two"])?;
    unaffected()?;
    shop.git_in(&tree, &["add", "sub"])?;
    shop.refused(&tree, Some(&claim), &[], &["`sub`"])?;
    Ok(())
}

/// Files that only the target changed are not the holder's, so they do not count. A merge of
/// anything else brings in work that nobody has reviewed.
// @spec WCTL-HOOK-002, WCTL-SCOPE-002
#[test]
fn the_holder_of_a_task_can_merge_the_target_and_nothing_else() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    shop.stage(&tree, "a/x.txt", "task\n")?;
    shop.passes(&tree, holder, &[])?;
    shop.write("a/x.txt", "others\n")?;
    shop.write("b.txt", "others\n")?;
    shop.passes(&shop.repo, PERSON, &["-a"])?;

    let git = |args: &[&str]| -> Result<Output> {
        let mut git = shop.command(&tree, "git")?;
        Ok(git.args(args).env("WORKCTL_CLAIM", &claim).output()?)
    };
    let merge = |branch: &str| -> Result<()> {
        let merge = git(&["merge", "--no-commit", branch])?;
        ensure!(!merge.status.success(), "{}", shown(&merge));
        shop.stage(&tree, "a/x.txt", "both\n")
    };

    // The same files, but on a branch that has not landed.
    shop.git(&["switch", "-qc", "side"])?;
    shop.write("a/x.txt", "side\n")?;
    shop.passes(&shop.repo, PERSON, &["-a"])?;
    shop.git(&["switch", "-q", "main"])?;
    merge("side")?;
    let parts = ["b.txt", "git merge --abort", "target branch"];
    shop.refused(&tree, holder, &[], &parts)?;
    shop.git_in(&tree, &["merge", "--abort"])?;

    merge("main")?;
    // A file of others with contents that are not theirs either.
    shop.stage(&tree, "b.txt", "changed on the way\n")?;
    shop.refused(&tree, holder, &[], &parts)?;
    shop.git_in(&tree, &["checkout", "-q", "main", "--", "b.txt"])?;
    shop.refused(&tree, PERSON, &[], &["WORKCTL_CLAIM"])?;
    let before = shop.head(&tree)?;
    shop.passes(&tree, holder, &[])?;
    ensure!(shop.git_in(&tree, &["show", "HEAD:b.txt"])? == "others");

    // A commit that the branch has already is not one that Git would merge.
    let first = shop.git(&["rev-list", "--max-parents=0", "HEAD"])?;
    let merge_head = shop.git_in(
        &tree,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "MERGE_HEAD",
        ],
    )?;
    fs::write(&merge_head, format!("{first}\n"))?;
    shop.stage(&tree, "b.txt", "base\n")?;
    shop.refused(&tree, holder, &[], &["b.txt"])?;
    fs::remove_file(&merge_head)?;

    shop.git_in(&tree, &["reset", "-q", "--hard", &before])?;
    let rebase = git(&["rebase", "main"])?;
    ensure!(!rebase.status.success(), "{}", shown(&rebase));
    shop.stage(&tree, "a/x.txt", "both\n")?;
    let rebase = git(&["rebase", "--continue"])?;
    ensure!(rebase.status.success(), "{}", shown(&rebase));
    let changed = shop.git_in(&tree, &["diff", "--name-only", "main...task/app-1"])?;
    ensure!(changed == "a/x.txt", "{changed}");
    Ok(())
}

/// Git starts another hook for a merge without conflicts, `pre-merge-commit`. So work of others that
/// has not landed gets onto the branch unseen, and the review is the first to notice it.
// @spec WCTL-HOOK-002, WCTL-INT-005
#[test]
fn a_clean_merge_of_another_branch_is_noticed_by_the_review_only() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    shop.git(&["switch", "-qc", "side"])?;
    shop.write("b.txt", "side\n")?;
    shop.passes(&shop.repo, PERSON, &["-a"])?;
    shop.git(&["switch", "-q", "main"])?;
    shop.stage(&tree, "a/x.txt", "task\n")?;
    shop.passes(&tree, Some(&claim), &[])?;
    // Nobody needs the claim identity for this one.
    shop.git_in(&tree, &["merge", "-q", "--no-edit", "side"])?;
    shop.finish(&claim)?;

    let pinned = shop.ok(&["integrate", "claim", "APP-1", "--agent", "rita"])?;
    let out = shop
        .command(&tree, WORKCTL)?
        .args(["integrate", "verify", "APP-1", "--agent", "rita"])
        .env("WORKCTL_REVIEW", review_identity(&pinned)?)
        .output()?;
    let text = shown(&out);
    ensure!(!out.status.success() && text.contains("`b.txt`"), "{text}");
    Ok(())
}

/// Text that only a review of `APP-1` by `rita` knows.
fn review_identity(shown: &str) -> Result<String> {
    shown
        .lines()
        .find_map(|line| line.trim().strip_prefix("WORKCTL_REVIEW="))
        .map(str::to_owned)
        .with_context(|| format!("no review identity: {shown}"))
}

impl Shop {
    /// `APP-1` waits for a review, and `main` changed the same file since. Returns the task's
    /// checkout and the submitted commit.
    fn submitted() -> Result<(Self, PathBuf, String)> {
        let (shop, tree) = Self::claimed()?;
        let claim = identity::of(&shop.repo, "APP-1")?;
        shop.stage(&tree, "a/x.txt", "task\n")?;
        shop.passes(&tree, Some(&claim), &[])?;
        shop.finish(&claim)?;
        shop.write("a/x.txt", "others\n")?;
        shop.write("b.txt", "others\n")?;
        shop.passes(&shop.repo, PERSON, &["-a"])?;
        let submission = shop.head(&tree)?;
        Ok((shop, tree, submission))
    }

    fn finish(&self, claim: &str) -> Result<String> {
        self.ok(&[
            "finish",
            "APP-1",
            "--agent",
            "ada",
            "--claim",
            claim,
            "--summary",
            "done",
        ])
    }

    /// Starts a merge that stops at a conflict in `a/x.txt`, and resolves it.
    fn merge_by_hand(&self, tree: &Path, revision: &str) -> Result<()> {
        let mut merge = self.command(tree, "git")?;
        let merge = merge.args(["merge", revision]).output()?;
        ensure!(!merge.status.success(), "no conflict: {}", shown(&merge));
        self.stage(tree, "a/x.txt", "both\n")
    }

    /// Commits in `tree` as a reviewer with this identity.
    fn commit_as_reviewer(&self, tree: &Path, review: &str, args: &[&str]) -> Result<Output> {
        let mut git = self.command(tree, "git")?;
        git.args(["commit", "-m", "candidate"]).args(args);
        Ok(git.env("WORKCTL_REVIEW", review).output()?)
    }
}

/// Git runs the hook for a merge that had conflicts, for a fix and for a new message. None of them
/// moves the submitted branch.
// @spec WCTL-HOOK-002, WCTL-INT-001, WCTL-INT-005
#[test]
fn an_integrator_can_commit_a_candidate_before_and_during_the_review() -> Result<()> {
    for target_first in [false, true] {
        let (shop, tree, submission) = Shop::submitted()?;
        if target_first {
            shop.git_in(&tree, &["switch", "-q", "--detach", "main"])?;
            shop.merge_by_hand(&tree, "task/app-1")?;
        } else {
            shop.git_in(&tree, &["switch", "-q", "--detach"])?;
            shop.merge_by_hand(&tree, "main")?;
        }
        // Nobody has claimed the review yet, because the candidate is pinned by the claim. The ledger
        // knows whose checkout this is, also without the lease file.
        fs::remove_file(tree.join(".worktree-lease.json"))?;
        let shown = shop.passes(&tree, PERSON, &[])?;
        let line = shown
            .lines()
            .find(|line| line.contains("`APP-1`"))
            .with_context(|| format!("nothing about the scope: {shown}"))?;
        for part in ["scope", "integrate verify", "integrate publish"] {
            ensure!(line.contains(part), "`{part}` missing: {shown}");
        }
        shop.passes(&tree, PERSON, &["--amend", "-mbetter words"])?;
        shop.stage(&tree, "a/x.txt", "both, and it works\n")?;
        shop.passes(&tree, PERSON, &["--amend"])?;
        shop.stage(&tree, "a/x.txt", "a commit of its own\n")?;
        shop.passes(&tree, PERSON, &[])?;

        let candidate = shop.head(&tree)?;
        let claim = ["integrate", "claim", "APP-1", "--agent", "rita"];
        let pinned = shop.ok(&[&claim[..], &["--candidate", &candidate]].concat())?;
        let review = review_identity(&pinned)?;
        shop.stage(&tree, "a/x.txt", "during the review\n")?;
        shop.refused(&tree, PERSON, &[], &["`rita`", "WORKCTL_REVIEW"])?;
        let wrong = "r1-00000000000000000000000000000000";
        let out = shop.commit_as_reviewer(&tree, wrong, &[])?;
        let text = self::shown(&out);
        ensure!(
            !out.status.success() && text.contains("does not belong"),
            "{text}"
        );
        for args in [&[][..], &["--amend"]] {
            let out = shop.commit_as_reviewer(&tree, &review, args)?;
            ensure!(out.status.success(), "{}", self::shown(&out));
        }
        shop.git_in(&tree, &["merge-base", "--is-ancestor", "main", "HEAD"])?;
        ensure!(shop.git(&["rev-parse", "task/app-1"])? == submission);

        // Nobody can prove to hold a review that an older version claimed.
        let ledger = shop.ledger()?;
        ledger.execute("UPDATE integration_leases SET review_token = NULL", [])?;
        let out = shop.commit_as_reviewer(&tree, &review, &["--allow-empty"])?;
        let text = self::shown(&out);
        ensure!(
            !out.status.success() && text.contains("integrate release APP-1"),
            "{text}"
        );

        // An expired review has no holder any more.
        let expired = ledger.execute("UPDATE integration_leases SET expires_at = 1", [])?;
        ensure!(expired == 1);
        shop.stage(&tree, "a/x.txt", "after the review\n")?;
        shop.passes(&tree, PERSON, &[])?;
    }
    Ok(())
}

/// The review of `APP-1` can still be a live one. workctl writes no such phase itself,
/// so only damage explains it.
// @spec WCTL-READY-003, WCTL-INT-008
#[test]
fn a_review_with_a_damaged_phase_still_keeps_everybody_else_out() -> Result<()> {
    let (shop, tree, _) = Shop::submitted()?;
    let add = ["add", "APP-2", "--segment", "a", "--title", "T"];
    shop.ok(&[&add[..], &["--scope", "a/x.txt"]].concat())?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.merge_by_hand(&tree, "main")?;
    shop.passes(&tree, PERSON, &[])?;
    let candidate = shop.head(&tree)?;
    let claim = ["integrate", "claim", "APP-1", "--agent", "rita"];
    shop.ok(&[&claim[..], &["--candidate", &candidate]].concat())?;
    shop.stage(&tree, "a/x.txt", "by somebody else\n")?;

    let ledger = shop.ledger()?;
    ledger.pragma_update(None, "ignore_check_constraints", true)?;
    let unclear = "not known whether the review of `APP-1` is still open";
    for (phase, claim_says, commit_says) in [
        ("phase", "scope conflict", "is being reviewed by `rita`"),
        ("CAST(phase AS BLOB)", unclear, unclear),
        ("'claiXed'", unclear, unclear),
    ] {
        let set = format!("UPDATE integration_leases SET phase = {phase}");
        ledger.execute(&set, [])?;
        let mut other = shop.command(&shop.repo, WORKCTL)?;
        let out = other.args(["claim", "APP-2", "--agent", "bob"]).output()?;
        let text = shown(&out);
        ensure!(
            !out.status.success() && text.contains(claim_says),
            "{phase}: {text}"
        );
        let stored = "SELECT state, fence_token FROM tasks WHERE id = 'APP-2'";
        let stored: (String, i64) =
            ledger.query_row(stored, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
        ensure!(stored == ("ready".to_owned(), 0), "{phase}: {stored:?}");
        ensure!(!shop.root.join("wt-app-2").exists(), "{phase}");
        shop.refused(&tree, PERSON, &[], &["commit refused: ", commit_says])?;
    }
    Ok(())
}

/// The hook does not compare such a commit with the scope, so the review has to.
// @spec WCTL-HOOK-002, WCTL-INT-005
#[test]
fn a_candidate_that_leaves_the_scope_is_refused_by_the_review() -> Result<()> {
    let (shop, tree, _) = Shop::submitted()?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.merge_by_hand(&tree, "main")?;
    shop.stage(&tree, "stray.txt", "outside\n")?;
    shop.passes(&tree, PERSON, &[])?;
    let candidate = shop.head(&tree)?;
    let claim = ["integrate", "claim", "APP-1", "--agent", "rita"];
    let pinned = shop.ok(&[&claim[..], &["--candidate", &candidate]].concat())?;
    let out = shop
        .command(&tree, WORKCTL)?
        .args(["integrate", "verify", "APP-1", "--agent", "rita"])
        .env("WORKCTL_REVIEW", review_identity(&pinned)?)
        .output()?;
    let text = shown(&out);
    ensure!(
        !out.status.success() && text.contains("`stray.txt`") && !text.contains("b.txt"),
        "{text}"
    );
    Ok(())
}

/// Detaching HEAD helps nobody who works on the task, whether they hold it or lost it.
// @spec WCTL-HOOK-002, WCTL-LEASE-004
#[test]
fn a_detached_head_frees_nobody_from_the_lease_or_the_scope() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    shop.stage(&tree, "a/x.txt", "task\n")?;
    shop.passes(&tree, holder, &[])?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.stage(&tree, "a/x.txt", "detached\n")?;
    let back = ["is claimed by `ada`", "`git switch task/app-1`"];
    shop.refused(&tree, holder, &[], &back)?;
    shop.refused(&tree, PERSON, &["--amend"], &back)?;
    // An expired claim is still one.
    shop.while_expired(|| shop.refused(&tree, holder, &[], &back))?;

    // Git does not switch branches during a merge, so the merge has to end first.
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;
    shop.write("a/x.txt", "others\n")?;
    shop.passes(&shop.repo, PERSON, &["-a"])?;
    shop.merge_by_hand(&tree, "main")?;
    let back_from_merge = [
        "is claimed by `ada`",
        "`git merge --abort`",
        "`git switch task/app-1`",
    ];
    shop.refused(&tree, holder, &[], &back_from_merge)?;
    shop.git_in(&tree, &["merge", "--abort"])?;
    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    shop.merge_by_hand(&tree, "main")?;
    shop.passes(&tree, holder, &[])?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;

    // The lease file names another task, which is in review. The ledger knows whose checkout it is.
    let lease = tree.join(".worktree-lease.json");
    let kept = fs::read_to_string(&lease)?;
    let add = ["add", "APP-2", "--segment", "a", "--title", "T"];
    shop.ok(&[&add[..], &["--scope", "c/**"]].concat())?;
    shop.ok(&["claim", "APP-2", "--agent", "eve"])?;
    let other = identity::of(&shop.repo, "APP-2")?;
    let hers = shop.root.join("wt-app-2");
    fs::create_dir(hers.join("c"))?;
    shop.stage(&hers, "c/y.txt", "hers\n")?;
    shop.passes(&hers, Some(&other), &[])?;
    let submit = ["finish", "APP-2", "--agent", "eve", "--claim", &other];
    shop.ok(&[&submit[..], &["--summary", "done"]].concat())?;
    fs::write(&lease, kept.replace("APP-1", "APP-2"))?;
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;
    shop.git_in(&tree, &["switch", "-q", "--detach", "task/app-2"])?;
    shop.refused(&tree, holder, &["--allow-empty"], &back)?;
    fs::write(&lease, kept)?;

    // What was made of the task before it was reopened, by whoever takes part.
    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    shop.finish(&claim)?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.ok(&["reopen", "APP-1", "--reason", "more to do"])?;
    shop.stage(&tree, "a/x.txt", "reopened\n")?;
    let parts = ["`ready`", "`git switch task/app-1`", "workctl claim APP-1"];
    shop.refused(&tree, holder, &[], &parts)?;
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;
    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    shop.ok(&["claim", "APP-1", "--agent", "bob"])?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    let theirs = ["is claimed by `bob`"];
    shop.refused(&tree, holder, &["--allow-empty"], &theirs)?;
    Ok(())
}

/// Git switches no branches while it copies or reverts commits, not even between two of several.
/// The steps in the refusal are followed here, and lead to a commit on the task's branch.
// @spec WCTL-HOOK-002
#[test]
fn the_way_back_from_a_cherry_pick_or_revert_works() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    let holder = Some(claim.as_str());
    let conflict = |args: &[&str]| -> Result<()> {
        let out = shop.command(&tree, "git")?.args(args).output()?;
        ensure!(!out.status.success(), "no conflict: {}", shown(&out));
        Ok(())
    };
    // Each commit replaces the text of the one before it, so every copy of the first two conflicts.
    for text in ["one\n", "two\n", "three\n"] {
        shop.stage(&tree, "a/x.txt", text)?;
        shop.passes(&tree, holder, &[])?;
    }
    let start = shop.head(&tree)?;
    let (one, several) = ("HEAD~1", "HEAD~3..HEAD~1");

    for name in ["cherry-pick", "revert"] {
        for (commits, between) in [(one, false), (several, false), (several, true)] {
            let case = || format!("{name} {commits}, between two: {between}");
            shop.git_in(&tree, &["switch", "-q", "--detach"])?;
            conflict(&[name, commits]).with_context(case)?;
            shop.stage(&tree, "a/x.txt", "resolved\n")?;
            if between {
                // Past the hook. Then Git only remembers which commits are left.
                let past = ["commit", "-q", "--no-verify", "-m", "first"];
                shop.git_in(&tree, &past)?;
            }
            let abort = format!("`git {name} --abort`");
            let back = ["is claimed by `ada`", &abort, "`git switch task/app-1`"];
            shop.refused(&tree, holder, &["--allow-empty"], &back)
                .with_context(case)?;
            // The second step alone is what Git refuses.
            conflict(&["switch", "task/app-1"]).with_context(case)?;

            let step = |args: &[&str]| shop.git_in(&tree, args).with_context(case);
            step(&[name, "--abort"])?;
            step(&["switch", "-q", "task/app-1"])?;
            ensure!(shop.head(&tree)? == start, "{}", case());
            conflict(&[name, commits]).with_context(case)?;
            shop.stage(&tree, "a/x.txt", "resolved\n")?;
            shop.passes(&tree, holder, &[]).with_context(case)?;
            if commits == several {
                step(&[name, "--quit"])?;
            }
            step(&["reset", "-q", "--hard", &start])?;
        }
    }

    // Git stores a stopped `git am` like a rebase, but `git rebase --abort` does not end it.
    let patches = shop.root.join("patches").to_string_lossy().into_owned();
    let patch = shop.git_in(&tree, &["format-patch", "-1", "-o", &patches, "HEAD~1"])?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    conflict(&["am", "-q", &patch])?;
    let back = ["`git am --abort`", "`git switch task/app-1`"];
    shop.refused(&tree, holder, &["--allow-empty"], &back)?;
    conflict(&["rebase", "--abort"])?;
    conflict(&["switch", "task/app-1"])?;
    shop.git_in(&tree, &["am", "--abort"])?;
    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    ensure!(shop.head(&tree)? == start);

    // A rebase that started on a detached HEAD does not say to which branch it belongs.
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    conflict(&["rebase", "-q", "--exec", "false", "HEAD~1"])?;
    let parts = ["is claimed by `ada`", "`git rebase --abort`"];
    shop.refused(&tree, holder, &["--allow-empty"], &parts)?;
    Ok(())
}

/// A candidate contains the submission as it was submitted. Anything else could not be reviewed.
// @spec WCTL-HOOK-002, WCTL-INT-001
#[test]
fn a_detached_commit_without_the_submission_is_refused() -> Result<()> {
    let (shop, tree, submission) = Shop::submitted()?;
    let parts = [
        "does not contain",
        submission.as_str(),
        "git switch --detach",
    ];
    shop.git_in(&tree, &["switch", "-q", "--detach", "main"])?;
    shop.stage(&tree, "a/x.txt", "instead\n")?;
    shop.refused(&tree, PERSON, &[], &parts)?;
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;
    // The files are the same as after a merge, but the history would not say where they come from.
    let mut squash = shop.command(&tree, "git")?;
    squash.args(["merge", "--squash", "task/app-1"]).output()?;
    shop.stage(&tree, "a/x.txt", "both\n")?;
    shop.refused(&tree, PERSON, &[], &parts)?;
    shop.git_in(&tree, &["reset", "-q", "--hard"])?;

    // Git does not switch in the middle of this, so it has to end first.
    let mut copy = shop.command(&tree, "git")?;
    let copy = copy.args(["cherry-pick", "task/app-1"]).output()?;
    ensure!(!copy.status.success(), "no conflict: {}", shown(&copy));
    shop.stage(&tree, "a/x.txt", "both\n")?;
    let end_first = [&parts[..], &["`git cherry-pick --abort`"]].concat();
    shop.refused(&tree, PERSON, &[], &end_first)?;
    shop.git_in(&tree, &["cherry-pick", "--abort"])?;
    let patches = shop.root.join("patches").to_string_lossy().into_owned();
    let patch = ["format-patch", "-1", "-o", &patches, "task/app-1"];
    let patch = shop.git_in(&tree, &patch)?;
    let mut mail = shop.command(&tree, "git")?;
    let mail = mail.args(["am", "-q", &patch]).output()?;
    ensure!(!mail.status.success(), "no conflict: {}", shown(&mail));
    let end_first = [&parts[..], &["end the git am with `git am --abort`"]].concat();
    shop.refused(&tree, PERSON, &["--allow-empty"], &end_first)?;
    shop.git_in(&tree, &["am", "--abort"])?;
    shop.git_in(&tree, &["switch", "-q", "--detach", &submission])?;
    shop.merge_by_hand(&tree, "main")?;
    shop.passes(&tree, PERSON, &[])?;

    // Git does not tell a hook that a commit replaces the submission. The review notices it.
    shop.git_in(&tree, &["switch", "-q", "--detach", "task/app-1"])?;
    shop.passes(&tree, PERSON, &["--amend", "-mreplaced"])?;
    let claim = ["integrate", "claim", "APP-1", "--agent", "rita"];
    let out = shop
        .command(&tree, WORKCTL)?
        .args([&claim[..], &["--candidate", "HEAD"]].concat())
        .output()?;
    let text = shown(&out);
    ensure!(
        !out.status.success() && text.contains("does not contain submitted task APP-1"),
        "{text}"
    );

    // A rebase moves the submitted branch when it ends, also if it stopped after the submission.
    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    let mut rebase = shop.command(&tree, "git")?;
    let rebase = rebase
        .args(["rebase", "-q", "--exec", "false", "HEAD~1"])
        .output()?;
    ensure!(!rebase.status.success(), "{}", shown(&rebase));
    ensure!(shop.head(&tree)? == submission);
    let parts = ["`task/app-1`", "`git rebase --abort`"];
    shop.refused(&tree, PERSON, &["--allow-empty"], &parts)?;
    shop.git_in(&tree, &["rebase", "--abort"])?;
    // On some disks the branch has more than one spelling, and a rebase of any moves it.
    if shop.repo.join(".git/REFS").exists() {
        shop.git_in(&tree, &["switch", "-q", "Task/APP-1"])?;
        let mut rebase = shop.command(&tree, "git")?;
        let rebase = rebase
            .args(["rebase", "-q", "--exec", "false", "HEAD~1"])
            .output()?;
        ensure!(!rebase.status.success(), "{}", shown(&rebase));
        let parts = ["`Task/APP-1`", "`git rebase --abort`"];
        shop.refused(&tree, PERSON, &["--allow-empty"], &parts)?;
        shop.git_in(&tree, &["rebase", "--abort"])?;
        shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    }

    // By hand, the check is as strict where no task is.
    shop.git(&["switch", "-q", "--detach"])?;
    let out = shop
        .command(&shop.repo, WORKCTL)?
        .arg("verify-write")
        .output()?;
    ensure!(!out.status.success() && self::shown(&out).contains("no task"));

    // The branch no longer names what was submitted.
    shop.git_in(
        &tree,
        &["commit", "--allow-empty", "--no-verify", "-qm", "late"],
    )?;
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.refused(&tree, PERSON, &["--allow-empty"], &["moved", "reopen"])?;
    Ok(())
}

/// Older versions did not record the submitted commit. The first attempt to claim the review does.
// @spec WCTL-HOOK-002, WCTL-INT-001
#[test]
fn a_submission_from_an_older_version_is_recorded_before_a_candidate() -> Result<()> {
    let (shop, tree, _) = Shop::submitted()?;
    let ledger = shop.ledger()?;
    let removed = ledger.execute(
        "UPDATE events SET payload = json_remove(payload, '$.submitted_oid') WHERE event_type = 'task_finished'",
        [],
    )?;
    ensure!(removed == 1);
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.merge_by_hand(&tree, "main")?;
    let claim = "workctl integrate claim APP-1 --agent <NAME>";
    shop.refused(&tree, PERSON, &[], &["older version", claim])?;
    // The target has moved on, so this grants nothing.
    let args = ["integrate", "claim", "APP-1", "--agent", "rita"];
    let out = shop.command(&shop.repo, WORKCTL)?.args(args).output()?;
    ensure!(!out.status.success(), "{}", shown(&out));
    shop.passes(&tree, PERSON, &[])?;
    Ok(())
}

/// On the branch, the commit would change what was submitted. The advice must not do that either,
/// and it must keep a merge that somebody has resolved.
// @spec WCTL-HOOK-002
#[test]
fn a_refusal_on_a_submitted_branch_says_how_to_make_a_candidate() -> Result<()> {
    let (shop, tree, submission) = Shop::submitted()?;
    shop.stage(&tree, "a/x.txt", "fix\n")?;
    let out = shop.commit(&tree, PERSON, &[])?;
    let text = shown(&out);
    let first = text.lines().next().unwrap_or_default();
    ensure!(first.contains("`APP-1` is in state `in_review`"), "{text}");
    for part in ["`git switch --detach`", "workctl reopen APP-1"] {
        ensure!(text.contains(part), "`{part}` missing: {text}");
    }
    shop.git_in(&tree, &["switch", "-q", "--detach"])?;
    shop.passes(&tree, PERSON, &[])?;

    shop.git_in(&tree, &["switch", "-q", "task/app-1"])?;
    shop.merge_by_hand(&tree, "main")?;
    let out = shop.commit(&tree, PERSON, &[])?;
    let text = shown(&out);
    ensure!(!out.status.success() && !text.contains("--abort"), "{text}");
    let detach = "git update-ref --no-deref HEAD HEAD";
    ensure!(text.contains(detach), "{text}");
    let words: Vec<&str> = detach.split(' ').skip(1).collect();
    shop.git_in(&tree, &words)?;
    shop.passes(&tree, PERSON, &[])?;
    let parents = shop.git_in(&tree, &["rev-parse", "HEAD^1", "HEAD^2"])?;
    let target = shop.git(&["rev-parse", "main"])?;
    ensure!(parents == format!("{submission}\n{target}"), "{parents}");
    ensure!(shop.git(&["rev-parse", "task/app-1"])? == submission);
    Ok(())
}

// @spec WCTL-HOOK-002
#[test]
fn a_commit_that_names_its_git_directory_is_told_apart_too() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let files = shop.root.join("files elsewhere");
    fs::create_dir(&files)?;
    let from_there = |git_dir: &Path| -> Result<Output> {
        let mut git = shop.command(&files, "git")?;
        // The strictest setting: Git then uses only a Git directory that it is told.
        git.args(["-c", "safe.bareRepository=explicit"])
            .arg(format!("--git-dir={}", git_dir.display()))
            .args(["--work-tree=.", "commit", "--allow-empty", "-qm", "far"]);
        Ok(git.output()?)
    };
    let out = from_there(&shop.repo.join(".git"))?;
    ensure!(
        out.status.success() && shown(&out).is_empty(),
        "{}",
        shown(&out)
    );

    let own = shop.git_in(&tree, &["rev-parse", "--absolute-git-dir"])?;
    let out = from_there(Path::new(&own))?;
    ensure!(!out.status.success() && shown(&out).contains("`APP-1`"));
    Ok(())
}

// @spec WCTL-HOOK-002
#[test]
fn a_clone_without_a_ledger_gets_none_from_a_commit() -> Result<()> {
    let shop = Shop::bare()?;
    let ledger = shop.repo.join(".git/workctl.db");
    shop.ok(&["verify-write", "--hook"])?;
    ensure!(!ledger.exists());

    // A lease file says that the checkout is a task's, so it is not a case to wave through.
    shop.write(".worktree-lease.json", "{}")?;
    let out = shop
        .command(&shop.repo, WORKCTL)?
        .args(["verify-write", "--hook"])
        .output()?;
    let text = shown(&out);
    ensure!(
        !out.status.success() && text.contains("no task ledger"),
        "{text}"
    );
    ensure!(!ledger.exists());

    // A ledger that cannot be read could name this checkout.
    fs::remove_file(shop.repo.join(".worktree-lease.json"))?;
    fs::write(
        &ledger,
        "this is not a database, but it is long enough to be read\n",
    )?;
    let out = shop
        .command(&shop.repo, WORKCTL)?
        .args(["verify-write", "--hook"])
        .output()?;
    let text = shown(&out);
    ensure!(
        !out.status.success() && text.contains("cannot tell"),
        "{text}"
    );
    ensure!(text.contains("--no-verify"), "{text}");
    Ok(())
}

// @spec WCTL-HOOK-001, WCTL-HOOK-003
#[test]
fn init_says_whether_commits_are_checked_and_installs_one_hook() -> Result<()> {
    let shop = Shop::bare()?;
    let shown = shop.ok(&["init"])?;
    ensure!(shown.contains("Commits are not checked"), "{shown}");
    ensure!(shown.contains("`workctl init --hook`"), "{shown}");
    ensure!(!shop.hook().exists());

    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("Installed the commit hook"), "{shown}");
    let text = fs::read_to_string(shop.hook())?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("already installed"), "{shown}");
    ensure!(fs::read_to_string(shop.hook())? == text);
    let shown = shop.ok(&["init"])?;
    ensure!(!shown.contains("not checked"), "{shown}");
    let left: Vec<_> = fs::read_dir(shop.repo.join(".git/hooks"))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("pre-commit") && !name.contains("sample"))
        .collect();
    ensure!(left == ["pre-commit"], "{left:?}");

    // From a linked worktree it is the same hook.
    let own = shop.root.join("own");
    shop.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "mine",
        &own.to_string_lossy(),
    ])?;
    let shown = shop.ok_with(WORKCTL, &own, &["init", "--hook"])?;
    ensure!(shown.contains("already installed"), "{shown}");
    Ok(())
}

// @spec WCTL-HOOK-001
#[test]
fn a_hook_of_an_earlier_version_is_updated_but_not_one_that_was_edited() -> Result<()> {
    let shop = Shop::bare()?;
    shop.ok(&["init", "--hook"])?;
    let current = fs::read_to_string(shop.hook())?;

    // What an earlier version could have written: another body with a digest that fits.
    let body = "exec /gone/workctl verify-write --hook\n";
    fs::write(shop.root.join("body"), body)?;
    let digest = shop.git(&["hash-object", "--no-filters", "../body"])?;
    let mut lines = current.lines();
    let shebang = lines.next().context("no first line")?;
    let marker = lines.next().context("no second line")?;
    let (words, _) = marker.rsplit_once(' ').context("no digest")?;
    executable::write(&shop.hook(), format!("{shebang}\n{words} {digest}\n{body}"))?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("Updated the commit hook"), "{shown}");
    ensure!(fs::read_to_string(shop.hook())? == current);

    let edited = current.replace("exec ", "echo checking\nexec ");
    ensure!(edited != current);
    executable::write(&shop.hook(), &edited)?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("already calls workctl"), "{shown}");
    ensure!(fs::read_to_string(shop.hook())? == edited);
    ensure!(!shop.ok(&["init"])?.contains("not checked"));
    Ok(())
}

// @spec WCTL-HOOK-001, WCTL-HOOK-003
#[test]
fn a_hook_of_somebody_else_stays_and_works_with_the_line_to_add() -> Result<()> {
    let shop = Shop::bare()?;
    let theirs = "#!/bin/sh\necho theirs\nexit 0\n";
    executable::write(&shop.hook(), theirs)?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("was not installed"), "{shown}");
    ensure!(fs::read_to_string(shop.hook())? == theirs);
    ensure!(shop.ok(&["init"])?.contains("Commits are not checked"));

    let line = line_to_add(&shown)?;
    executable::write(
        &shop.hook(),
        theirs.replacen('\n', &format!("\n{line}\n"), 1),
    )?;
    ensure!(
        shop.ok(&["init", "--hook"])?
            .contains("already calls workctl")
    );
    ensure!(!shop.ok(&["init"])?.contains("not checked"));
    check_that_it_runs(&shop)
}

// @spec WCTL-HOOK-001
#[test]
fn the_line_to_add_uses_the_copy_on_path_if_its_own_is_gone() -> Result<()> {
    let shop = Shop::bare()?;
    executable::write(&shop.hook(), "#!/bin/sh\n")?;
    let place = shop.root.join("ada's copy");
    fs::create_dir(&place)?;
    let own = place.join(format!("workctl{EXE}"));
    copy_workctl(&own)?;
    let shown = shop.ok_with(&own.to_string_lossy(), &shop.repo, &["init", "--hook"])?;
    // The hook of somebody else may go on after the line.
    let hook = format!("#!/bin/sh\n{}\necho went on\n", line_to_add(&shown)?);
    executable::write(&shop.hook(), &hook)?;
    check_that_it_runs(&shop)?;

    let on_path = shop.root.join("tools");
    fs::rename(&place, &on_path)?;
    let path = std::env::split_paths(&plain_path()?)
        .chain([on_path])
        .collect::<Vec<_>>();
    let path = std::env::join_paths(path)?;
    let commit = |dir: &Path| -> Result<Output> {
        let mut git = shop.command(dir, "git")?;
        git.args(["commit", "--allow-empty", "-m", "work"]);
        Ok(git.env("PATH", &path).output()?)
    };
    let person = commit(&shop.repo)?;
    let text = self::shown(&person);
    ensure!(
        person.status.success() && text.contains("went on"),
        "{text}"
    );
    let agent = commit(&shop.root.join("wt-app-1"))?;
    let text = self::shown(&agent);
    ensure!(
        !agent.status.success() && text.contains("WORKCTL_CLAIM"),
        "{text}"
    );

    // With no copy at all nothing was checked, so no commit is made for a task.
    let tree = shop.root.join("wt-app-1");
    shop.refused(&tree, PERSON, &["--allow-empty"], &["workctl"])?;
    let shown = shop.passes(&shop.repo, PERSON, &["--allow-empty"])?;
    ensure!(shown.contains("went on"), "{shown}");
    Ok(())
}

/// Claims `APP-1` and sees that commits are checked there and nowhere else.
fn check_that_it_runs(shop: &Shop) -> Result<()> {
    let add = [
        "add",
        "APP-1",
        "--segment",
        "a",
        "--title",
        "T",
        "--scope",
        "a/**",
    ];
    shop.ok(&add)?;
    shop.ok(&["claim", "APP-1", "--agent", "ada"])?;
    let tree = shop.root.join("wt-app-1");
    let claim = identity::of(&shop.repo, "APP-1")?;
    shop.stage(&tree, "a/x.txt", "task\n")?;
    shop.refused(&tree, PERSON, &[], &[])?;
    shop.passes(&tree, Some(&claim), &[])?;
    shop.stage(&shop.repo, "b.txt", "person\n")?;
    shop.passes(&shop.repo, PERSON, &[])?;
    Ok(())
}

// @spec WCTL-HOOK-001
#[test]
fn a_linked_hook_folder_is_not_written_to() -> Result<()> {
    let shop = Shop::bare()?;
    let hooks = shop.repo.join(".git/hooks");
    let shared = shop.root.join("shared hooks");
    fs::rename(&hooks, &shared)?;
    link::folder(&shared, &hooks)?;
    let count = || -> Result<usize> { Ok(fs::read_dir(&shared)?.count()) };
    let before = count()?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("was not installed"), "{shown}");
    line_to_add(&shown)?;
    ensure!(count()? == before && !shared.join("pre-commit").exists());

    // Not even if workctl wrote the hook there, for a clone that has the folder to itself.
    let other = Shop::bare()?;
    other.ok(&["init", "--hook"])?;
    let text = fs::read_to_string(other.hook())?;
    let hook = shared.join("pre-commit");
    executable::write(&hook, &text)?;
    let program = shop.root.join(format!("another{EXE}"));
    copy_workctl(&program)?;
    let shown = shop.ok_with(&program.to_string_lossy(), &shop.repo, &["init", "--hook"])?;
    ensure!(shown.contains("already calls workctl"), "{shown}");
    ensure!(fs::read_to_string(&hook)? == text);
    Ok(())
}

// Creating a link to a file needs a special right on Windows.
// @spec WCTL-HOOK-001
#[cfg(unix)]
#[test]
fn a_linked_hook_stays_a_link() -> Result<()> {
    let shop = Shop::bare()?;
    shop.ok(&["init", "--hook"])?;
    let shared = shop.root.join("shared hook");
    fs::rename(shop.hook(), &shared)?;
    std::os::unix::fs::symlink(&shared, shop.hook())?;
    let text = fs::read_to_string(&shared)?;
    let program = shop.root.join("another");
    copy_workctl(&program)?;
    let shown = shop.ok_with(&program.to_string_lossy(), &shop.repo, &["init", "--hook"])?;
    ensure!(shown.contains("already calls workctl"), "{shown}");
    ensure!(fs::symlink_metadata(shop.hook())?.is_symlink());
    ensure!(fs::read_to_string(&shared)? == text);
    Ok(())
}

// @spec WCTL-HOOK-001
#[test]
fn a_hook_folder_that_others_share_is_not_written_to() -> Result<()> {
    let shop = Shop::bare()?;
    let shared = shop.root.join("everyone");
    let absolute = shared.to_string_lossy().replace('\\', "/");
    // Git answers with the resolved name of a folder, also if the setting has another one.
    let root = resolved::name(&shop.root)?;
    for (setting, name) in [
        (absolute.as_str(), "everyone/pre-commit"),
        (".githooks", "shop/.githooks/pre-commit"),
        // husky generates `_` and starts the hooks beside it.
        (".husky/_", "shop/.husky/pre-commit"),
    ] {
        let file = shop.root.join(name);
        shop.git(&["config", "core.hooksPath", setting])?;
        let shown = shop.ok(&["init", "--hook"])?;
        ensure!(shown.contains("was not installed"), "{shown}");
        let wanted = format!(" {root}/{name}, near the top");
        ensure!(shown.contains(&wanted), "`{wanted}` missing: {shown}");
        ensure!(shown.contains("every checkout has its own") == (setting != absolute));
        ensure!(!file.exists() && !shop.hook().exists());
        ensure!(!shared.exists() && !shop.repo.join(".husky").exists());
        ensure!(shop.ok(&["init"])?.contains("Commits are not checked"));
    }

    shop.git(&["config", "core.hooksPath", &absolute])?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(shown.contains("It needs workctl on PATH"), "{shown}");
    let line = line_to_add(&shown)?;
    let hook = shared.join("pre-commit");
    executable::write(&hook, format!("#!/bin/sh\n{line}\necho shared\n"))?;
    ensure!(!shop.ok(&["init"])?.contains("not checked"));

    // People without workctl can commit, but nobody can in a task's checkout.
    shop.stage(&shop.repo, "b.txt", "without\n")?;
    shop.passes(&shop.repo, PERSON, &[])?;
    shop.write(".worktree-lease.json", "{}")?;
    shop.stage(&shop.repo, "b.txt", "with a lease\n")?;
    shop.refused(&shop.repo, PERSON, &[], &["workctl"])?;
    fs::remove_file(shop.repo.join(".worktree-lease.json"))?;
    Ok(())
}

// @spec WCTL-HOOK-001, WCTL-HOOK-003
#[test]
fn a_configured_folder_inside_the_git_directory_is_used() -> Result<()> {
    let shop = Shop::bare()?;
    let folder = shop.repo.join(".git/own hooks");
    let setting = folder.to_string_lossy().replace('\\', "/");
    shop.git(&["config", "core.hooksPath", &setting])?;
    shop.ok(&["init", "--hook"])?;
    ensure!(folder.join("pre-commit").is_file() && !shop.hook().exists());
    check_that_it_runs(&shop)?;

    // A relative folder is looked up in each checkout, and a linked one has no `.git` folder.
    shop.git(&["config", "core.hooksPath", ".git/hooks"])?;
    let shown = shop.ok(&["init", "--hook"])?;
    let way_out = "git config --unset core.hooksPath";
    ensure!(shown.contains(way_out), "{shown}");
    ensure!(shop.ok(&["init"])?.contains("Commits are not checked"));
    shop.git(&["config", "--unset", "core.hooksPath"])?;
    ensure!(!shop.ok(&["init"])?.contains("not checked"));

    // Without it, a value from the global configuration would count, and that is another folder.
    shop.git(&["config", "core.hooksPath", ".git/hooks"])?;
    let global = shop.root.join("gitconfig");
    let mut text = fs::read_to_string(&global)?;
    text.push_str("[core]\n\thooksPath = .shared-hooks\n");
    fs::write(&global, text)?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(!shown.contains("--unset"), "{shown}");
    shop.git(&["config", "core.hooksPath", folder_to_set(&shown)?])?;
    ensure!(!shop.ok(&["init"])?.contains("not checked"));
    Ok(())
}

/// The folder that `init --hook` advises to set for this clone.
fn folder_to_set(shown: &str) -> Result<&str> {
    let folder = shown
        .split("`git config core.hooksPath \"")
        .nth(1)
        .and_then(|rest| rest.split_once("\"`"))
        .with_context(|| format!("no way out: {shown}"))?
        .0;
    Ok(folder)
}

// @spec WCTL-HOOK-001
#[test]
fn a_relative_folder_from_the_global_configuration_is_overridden_for_one_clone() -> Result<()> {
    let shop = Shop::bare()?;
    // This is the test's own file: `GIT_CONFIG_GLOBAL` names it.
    let global = shop.root.join("gitconfig");
    let mut text = fs::read_to_string(&global)?;
    text.push_str("[core]\n\thooksPath = .git/hooks\n");
    fs::write(&global, &text)?;
    let shown = shop.ok(&["init", "--hook"])?;
    ensure!(!shown.contains("--unset"), "{shown}");
    ensure!(shop.ok(&["init"])?.contains("Commits are not checked"));

    shop.git(&["config", "core.hooksPath", folder_to_set(&shown)?])?;
    ensure!(!shop.ok(&["init"])?.contains("not checked"));
    ensure!(fs::read_to_string(&global)? == text);
    check_that_it_runs(&shop)
}

/// Without any copy, only commits for a task are refused. People who share the clone may not even
/// know workctl.
// @spec WCTL-HOOK-001, WCTL-HOOK-002
#[test]
fn the_hook_starts_its_own_copy_then_the_one_on_path_and_else_refuses_for_tasks() -> Result<()> {
    let (shop, tree) = Shop::claimed()?;
    let claim = identity::of(&shop.repo, "APP-1")?;
    // A name that has to be quoted.
    let place = shop.root.join("ada's $HOME `copy`");
    fs::create_dir(&place)?;
    let own = place.join(format!("workctl{EXE}"));
    copy_workctl(&own)?;
    let shown = shop.ok_with(&own.to_string_lossy(), &shop.repo, &["init", "--hook"])?;
    ensure!(shown.contains("Updated the commit hook"), "{shown}");
    shop.stage(&tree, "a/x.txt", "one\n")?;
    shop.refused(&tree, PERSON, &[], &["WORKCTL_CLAIM"])?;
    shop.passes(&tree, Some(&claim), &[])?;

    fs::remove_dir_all(&place)?;
    shop.stage(&tree, "a/x.txt", "two\n")?;
    let parts = ["was not checked", "ada's $HOME `copy`", "init --hook"];
    shop.refused(&tree, Some(&claim), &[], &parts)?;
    // Either sign is enough: the branch, or the lease file.
    let lease = tree.join(".worktree-lease.json");
    let kept = fs::read(&lease)?;
    fs::remove_file(&lease)?;
    shop.refused(&tree, Some(&claim), &[], &parts)?;
    fs::write(&lease, kept)?;
    shop.git_in(&tree, &["checkout", "-q", "--detach"])?;
    shop.refused(&tree, Some(&claim), &[], &parts)?;
    shop.git_in(&tree, &["checkout", "-q", "task/app-1"])?;

    shop.stage(&shop.repo, "b.txt", "person\n")?;
    let shown = shop.passes(&shop.repo, PERSON, &["-q"])?;
    for part in ["note:", "ada's $HOME `copy`", "init --hook"] {
        ensure!(shown.contains(part), "`{part}` missing: {shown}");
    }
    shop.git(&["checkout", "-q", "--detach"])?;
    shop.passes(&shop.repo, PERSON, &["--allow-empty"])?;
    shop.git(&["checkout", "-q", "main"])?;

    let on_path = shop.root.join("tools");
    fs::create_dir(&on_path)?;
    copy_workctl(&on_path.join(format!("workctl{EXE}")))?;
    let path = std::env::split_paths(&plain_path()?)
        .chain([on_path])
        .collect::<Vec<_>>();
    let out = shop
        .command(&tree, "git")?
        .args(["commit", "-qm", "work"])
        .env("PATH", std::env::join_paths(path)?)
        .env("WORKCTL_CLAIM", &claim)
        .output()?;
    ensure!(out.status.success(), "{}", self::shown(&out));
    Ok(())
}
