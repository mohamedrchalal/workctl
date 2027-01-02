//! What `claim` says about work that is already there: commits on a branch that workctl never made,
//! and a task in review whose scope overlaps.
#![cfg(debug_assertions)] // The fixture clock and fault points exist only in debug builds.

#[path = "support/command.rs"]
mod command;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/program.rs"]
mod program;
#[path = "support/repository.rs"]
mod repository;
#[path = "support/resolved.rs"]
mod resolved;
#[path = "support/review.rs"]
mod review;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

use folder::Folder;
use repository::git;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const NOW: i64 = 1_800_000_000;
/// A moment when every lease granted at `NOW` has ended.
const LATER: i64 = NOW + 24 * 3600;
const FAULT_EXIT: i32 = 86;

/// A disposable repository with one commit on `main` and an empty ledger.
struct Desk {
    root: Folder,
    repo: PathBuf,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn refused(out: &Output) -> Result<String> {
    ensure!(out.status.code() == Some(1), "should be refused: {out:?}");
    Ok(text(&out.stderr))
}

impl Desk {
    fn new() -> Result<Self> {
        Self::on("main")
    }

    fn on(branch: &str) -> Result<Self> {
        let root = folder::create("workctl claim")?;
        let desk = Self {
            repo: root.join("repo"),
            root,
        };
        repository::create(&desk.repo, branch, "")?;
        fs::write(desk.repo.join("base.txt"), "base\n")?;
        git(&desk.repo, &["add", "."])?;
        git(&desk.repo, &["commit", "-qm", "base"])?;
        // Without a `main`, this also prints a note about the target branch.
        let out = desk.run(&["init"])?;
        ensure!(out.status.success(), "{out:?}");
        Ok(desk)
    }

    fn call(&self, dir: &Path, now: i64, args: &[&str], fault: Option<&str>) -> Result<Output> {
        let mut command = command::at(Some(dir), WORKCTL);
        review::lend(&mut command, dir, args)?;
        command
            .args(args)
            .env("WORKCTL_FIXTURE_NOW", now.to_string());
        if let Some(fault) = fault {
            command.env("WORKCTL_FIXTURE_FAULT", fault);
        }
        command
            .output()
            .with_context(|| format!("launch {args:?} for {}", self.repo.display()))
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        self.call(&self.repo, NOW, args, None)
    }

    fn ok_at(&self, now: i64, args: &[&str]) -> Result<String> {
        let out = self.call(&self.repo, now, args, None)?;
        ensure!(
            out.status.success() && out.stderr.is_empty(),
            "{args:?}: {out:?}"
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        self.ok_at(NOW, args)
    }

    fn json(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.ok(args)?)?)
    }

    fn add(&self, id: &str, scope: &str, depends: &str) -> Result<()> {
        let mut args = vec!["add", id, "--segment", "a", "--title", id, "--scope", scope];
        if !depends.is_empty() {
            args.extend(["--depends", depends]);
        }
        self.ok(&args)?;
        Ok(())
    }

    fn tree(&self, id: &str) -> PathBuf {
        self.root.join(format!("wt-{}", id.to_lowercase()))
    }

    /// Adds empty commits to `branch`, which starts at `from`, without checking it out for good.
    fn commits(&self, branch: &str, from: &str, subjects: &[String]) -> Result<()> {
        let scratch = self.root.join("scratch");
        let place = scratch.to_string_lossy().into_owned();
        git(
            &self.repo,
            &["worktree", "add", "-q", "-b", branch, &place, from],
        )?;
        for subject in subjects {
            git(&scratch, &["commit", "-q", "--allow-empty", "-m", subject])?;
        }
        git(&self.repo, &["worktree", "remove", "--force", &place])?;
        Ok(())
    }

    /// Makes every new checkout of this fixture start with one more commit. The hook folder is set
    /// locally, so one that the person running the tests has configured is not used.
    fn commit_on_checkout(&self, subject: &str) -> Result<()> {
        let hooks = self.root.join("fixture-hooks");
        let script = format!("#!/bin/sh\ngit commit -q --allow-empty -m '{subject}'\n");
        executable::write(&hooks.join("post-checkout"), &script)?;
        let place = hooks.to_string_lossy().into_owned();
        git(&self.repo, &["config", "--local", "core.hooksPath", &place])?;
        Ok(())
    }

    /// Claims a task, commits one file and submits it.
    fn submit(&self, id: &str, file: &str) -> Result<()> {
        let doc = self.json(&["claim", id, "--agent", "ada", "--json"])?;
        let identity = doc["claim"].as_str().context("identity")?;
        let tree = self.tree(id);
        let path = tree.join(file);
        fs::create_dir_all(path.parent().context("folder")?)?;
        fs::write(path, "work\n")?;
        git(&tree, &["add", "."])?;
        git(&tree, &["commit", "-qm", "work"])?;
        self.ok(&[
            "finish",
            id,
            "--agent",
            "ada",
            "--claim",
            identity,
            "--summary",
            "done",
        ])?;
        Ok(())
    }

    /// Changes where the ledger says that the checkout of a finished task is.
    fn record_place(&self, id: &str, path: &str) -> Result<()> {
        let conn = Connection::open(self.repo.join(".git/workctl.db"))?;
        let set = "UPDATE tasks SET worktree_path = ?2, state = 'done' WHERE id = ?1";
        ensure!(conn.execute(set, [id, path])? == 1, "{id} is missing");
        Ok(())
    }

    fn ledger(&self) -> Result<Vec<String>> {
        let conn = Connection::open(self.repo.join(".git/workctl.db"))?;
        let mut all = Vec::new();
        for query in [
            "SELECT id || state || fence_token || COALESCE(branch, '-') FROM tasks ORDER BY id",
            "SELECT id || event_type || payload FROM events ORDER BY id",
        ] {
            let mut statement = conn.prepare(query)?;
            let rows = statement.query_map([], |row| row.get(0))?;
            all.extend(rows.collect::<rusqlite::Result<Vec<String>>>()?);
        }
        Ok(all)
    }

    /// Returns the payload of the newest `task_claimed` event.
    fn claimed_event(&self, id: &str) -> Result<Value> {
        let conn = Connection::open(self.repo.join(".git/workctl.db"))?;
        let raw: String = conn.query_row(
            "SELECT payload FROM events WHERE task_id = ?1 AND event_type = 'task_claimed'
             ORDER BY id DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }
}

fn numbered(count: usize) -> Vec<String> {
    (1..=count).map(|n| format!("step {n:02}")).collect()
}

/// Returns the codes of the `recovery` blockers of a task in `explain --json`.
fn recovery_codes(task: &Value) -> Vec<&str> {
    task["blockers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|blocker| blocker["kind"] == "recovery")
        .filter_map(|blocker| blocker["code"].as_str())
        .collect()
}

// @spec WCTL-LEASE-007, WCTL-READY-001
#[test]
fn commits_on_an_unrecorded_branch_need_an_explicit_decision() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.commits("task/app-1", "main", &numbered(12))?;
    let before = desk.ledger()?;

    let shown = desk.json(&["explain", "APP-1", "--json"])?;
    ensure!(shown["claimable"] == false && shown["status"] == "recovery_required");
    ensure!(recovery_codes(&shown) == ["unrecorded_branch"], "{shown:#}");
    ensure!(shown["blockers"][0]["resumable"] == false, "{shown:#}");
    ensure!(
        desk.ok(&["ready"])?
            == concat!(
                "No ready tasks.\n1 task in state ready is blocked. `workctl ready --all` says why.\n",
                "In `workctl status`, ready means queued. `workctl ready` lists only tasks you can claim now.\n"
            )
    );
    let summary = desk.ok(&["summary"])?;
    ensure!(
        summary.contains("recover | APP-1 | unrecorded_branch |"),
        "{summary}"
    );
    ensure!(
        desk.ok(&["doctor"])?
            .contains("lease_recovery_required | task=APP-1")
    );
    let inspected = desk.json(&["recover", "APP-1", "--json"])?;
    ensure!(
        inspected["resumable"] == false && inspected["suggested_action"]["code"] == "adopt_branch",
        "{inspected:#}"
    );

    let errors = refused(&desk.run(&["claim", "APP-1", "--agent", "ada"])?)?;
    ensure!(
        errors.contains("12 commits") && errors.contains("--adopt-branch"),
        "{errors}"
    );
    let listed: Vec<usize> = (1..=12)
        .filter(|n| errors.contains(&format!("step {n:02}")))
        .collect();
    ensure!(listed == (3..=12).collect::<Vec<_>>(), "{errors}");
    ensure!(
        errors.find("step 12") < errors.find("step 03"),
        "newest first: {errors}"
    );
    ensure!(desk.ledger()? == before && !desk.tree("APP-1").exists());

    let doc = desk.json(&[
        "claim",
        "APP-1",
        "--agent",
        "ada",
        "--adopt-branch",
        "--json",
    ])?;
    ensure!(doc["fence_token"] == 1, "{doc:#}");
    let every = git(&desk.repo, &["rev-list", "main..task/app-1"])?;
    let every: Vec<&str> = every.lines().collect();
    ensure!(every.len() == 12);
    ensure!(desk.claimed_event("APP-1")?["adopted_commits"] == json!(every));
    ensure!(git(&desk.tree("APP-1"), &["rev-parse", "HEAD"])? == every[0]);
    Ok(())
}

/// Renaming the branch would not help: its checkout is where the task's own would go.
// @spec WCTL-LEASE-007
#[test]
fn an_unrecorded_branch_in_a_checkout_is_named_with_its_place() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.commits("task/app-1", "main", &numbered(2))?;
    let tree = desk.tree("APP-1");
    let place = tree.to_string_lossy().into_owned();
    git(&desk.repo, &["worktree", "add", "-q", &place, "task/app-1"])?;

    // Git knows the checkout by its resolved name.
    let known = format!("`{}`", resolved::name(&tree)?);
    let errors = refused(&desk.run(&["claim", "APP-1", "--agent", "ada"])?)?;
    ensure!(
        errors.contains(&known) && errors.contains("move or remove the checkout"),
        "{errors}"
    );
    let inspected = desk.json(&["recover", "APP-1", "--json"])?;
    let advice = &inspected["suggested_action"];
    let detail = advice["detail"].as_str().context("detail")?;
    ensure!(
        advice["code"] == "adopt_branch"
            && detail.contains(&known)
            && detail.contains("move or remove"),
        "{inspected:#}"
    );

    // Both parts of the advice together make way.
    git(&desk.repo, &["branch", "-m", "task/app-1", "theirs"])?;
    refused(&desk.run(&["claim", "APP-1", "--agent", "ada"])?)?;
    git(&desk.repo, &["worktree", "remove", &place])?;
    desk.ok(&["claim", "APP-1", "--agent", "ada"])?;
    Ok(())
}

// @spec WCTL-LEASE-007
#[test]
fn listed_commit_subjects_cannot_control_the_terminal_or_flood_it() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    let subject = format!(
        "it's \"evil\" \u{1b}[2J\u{202e}\u{7} {}",
        "long ".repeat(400)
    );
    desk.commits("task/app-1", "main", &[subject])?;
    let errors = refused(&desk.run(&["claim", "APP-1", "--agent", "ada"])?)?;
    ensure!(errors.contains("it's \"evil\" \\u{1b}[2J"), "{errors:?}");
    ensure!(
        !errors
            .chars()
            .any(|c| (c.is_control() && c != '\n' && c != '\r') || c == '\u{202e}'),
        "{errors:?}"
    );
    ensure!(errors.contains("1 commit ") && errors.len() < 1000);
    Ok(())
}

// @spec WCTL-LEASE-007
#[test]
fn a_branch_without_commits_of_its_own_is_used_as_before() -> Result<()> {
    let desk = Desk::new()?;
    for (id, scope) in [("APP-1", "a/**"), ("APP-2", "b/**")] {
        desk.add(id, scope, "")?;
        git(
            &desk.repo,
            &["branch", &format!("task/{}", id.to_lowercase())],
        )?;
    }
    git(
        &desk.repo,
        &["commit", "-q", "--allow-empty", "-m", "newer"],
    )?;
    // The option has nothing to accept in the second case, so nothing is recorded.
    desk.ok(&["claim", "APP-1", "--agent", "ada"])?;
    desk.ok(&["claim", "APP-2", "--agent", "bob", "--adopt-branch"])?;
    for id in ["APP-1", "APP-2"] {
        ensure!(
            desk.claimed_event(id)?.get("adopted_commits").is_none(),
            "{id}"
        );
    }

    // Commits of an earlier claim belong to the task.
    let tree = desk.tree("APP-1");
    git(&tree, &["commit", "-q", "--allow-empty", "-m", "own"])?;
    desk.ok_at(LATER, &["claim", "APP-1", "--agent", "cat"])?;
    Ok(())
}

// @spec WCTL-LEASE-007, WCTL-REC-005
#[test]
fn an_interrupted_first_claim_needs_no_adoption_even_after_the_target_moved() -> Result<()> {
    for fault in [
        "worktree-provisioned",
        "lease-temp-written",
        "lease-installed",
        "before-commit",
    ] {
        let desk = Desk::new()?;
        desk.add("APP-1", "a/**", "")?;
        desk.add("APP-2", "b/**", "")?;
        let plain = ["claim", "APP-1", "--agent", "ada"];
        let out = desk.call(&desk.repo, NOW, &plain, Some(fault))?;
        ensure!(out.status.code() == Some(FAULT_EXIT), "{fault}: {out:?}");
        git(
            &desk.repo,
            &["commit", "-q", "--allow-empty", "-m", "newer"],
        )?;
        desk.ok(&["claim", "APP-1", "--agent", "bob"])?;

        // An adoption that was cut short still has to be asked for.
        desk.commits("task/app-2", "main", &numbered(1))?;
        let adopt = ["claim", "APP-2", "--agent", "ada", "--adopt-branch"];
        let out = desk.call(&desk.repo, NOW, &adopt, Some(fault))?;
        ensure!(out.status.code() == Some(FAULT_EXIT), "{fault}: {out:?}");
        refused(&desk.run(&["claim", "APP-2", "--agent", "ada"])?)?;
        desk.ok(&adopt)?;
        let event = desk.claimed_event("APP-2")?;
        ensure!(
            event["adopted_commits"].as_array().map(Vec::len) == Some(1),
            "{event}"
        );
    }
    Ok(())
}

/// Without a target branch, a new task branch starts at the commit that is checked out where the
/// command runs. Repeating the command there must work.
// @spec WCTL-LEASE-007, WCTL-CFG-004
#[test]
fn an_interrupted_first_claim_is_repeatable_without_a_target_branch() -> Result<()> {
    let desk = Desk::on("trunk")?;
    desk.add("APP-1", "a/**", "")?;
    let side = desk.root.join("side");
    git(
        &desk.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            &side.to_string_lossy(),
        ],
    )?;
    git(&side, &["commit", "-q", "--allow-empty", "-m", "ahead"])?;
    let args = ["claim", "APP-1", "--agent", "ada"];
    let out = desk.call(&side, NOW, &args, Some("worktree-provisioned"))?;
    ensure!(out.status.code() == Some(FAULT_EXIT), "{out:?}");
    let out = desk.call(&side, NOW, &args, None)?;
    ensure!(out.status.success(), "{out:?}");
    Ok(())
}

// @spec WCTL-LEASE-007, WCTL-CFG-004
#[test]
fn the_configured_target_decides_which_commits_are_foreign() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.commits("develop", "main", &numbered(2))?;
    git(&desk.repo, &["branch", "task/app-1", "develop"])?;
    let args = ["claim", "APP-1", "--agent", "ada"];
    let errors = refused(&desk.run(&args)?)?;
    ensure!(
        errors.contains("2 commits") && errors.contains("`main`"),
        "{errors}"
    );
    desk.ok(&["init", "--target", "develop"])?;
    desk.ok(&args)?;
    Ok(())
}

/// Says whether two branch names that differ only in letter case share a file here, as on Windows
/// and usually on macOS. A folder that Git always has answers it for the whole Git directory.
fn case_is_ignored(desk: &Desk) -> Result<bool> {
    let ignored = desk.repo.join(".git/REFS").exists();
    ensure!(ignored || !cfg!(windows), "nothing is tested here");
    Ok(ignored)
}

/// Moves every branch into one list, as Git also does by itself. Until something writes the branch
/// again, its name leads to it only in the exact letter case.
fn pack(desk: &Desk) -> Result<()> {
    git(&desk.repo, &["pack-refs", "--all", "--prune"])?;
    let asked = ["rev-parse", "--verify", "--quiet", "refs/heads/task/app-1"];
    ensure!(git(&desk.repo, &asked).is_err(), "nothing is tested here");
    Ok(())
}

/// Windows and macOS can open `Task/APP-1` when asked for `task/app-1`. Linux keeps them apart, and
/// the claim then gets a branch of its own.
// @spec WCTL-LEASE-007, WCTL-READY-001
#[test]
fn a_branch_in_other_letter_case_is_never_adopted_silently() -> Result<()> {
    for (branch, packed) in [
        ("task/APP-1", false),
        ("Task/app-1", false),
        ("TASK/APP-1", false),
        ("task/APP-1", true),
        ("Task/app-1", true),
    ] {
        let desk = Desk::new()?;
        let same = case_is_ignored(&desk)?;
        desk.add("APP-1", "a/**", "")?;
        desk.commits(branch, "main", &numbered(2))?;
        let tip = git(&desk.repo, &["rev-parse", branch])?;
        if packed {
            pack(&desk)?;
        }

        let shown = desk.json(&["explain", "APP-1", "--json"])?;
        ensure!(shown["claimable"] == !same, "{branch}: {shown:#}");
        let queue = desk.ok(&["ready"])?;
        ensure!(queue.contains("APP-1") != same, "{branch}: {queue}");
        let plain = ["claim", "APP-1", "--agent", "ada"];
        let out = desk.run(&plain)?;
        let head = || git(&desk.tree("APP-1"), &["rev-parse", "HEAD"]);
        if same {
            ensure!(recovery_codes(&shown) == ["unrecorded_branch"], "{shown:#}");
            let errors = refused(&out)?;
            ensure!(errors.contains("step 01"), "{branch}: {errors}");
            ensure!(!desk.tree("APP-1").exists());

            // Git may know the branch only by the name that it has, so the advice uses that one.
            let rename = format!("`git branch -m {branch} <NEW-NAME>`");
            ensure!(errors.contains(&rename), "{branch}: {errors}");
            ensure!(errors.contains(&format!("Branch `{branch}` has")));
            let detail = shown["blockers"][0]["detail"].as_str().context("detail")?;
            ensure!(detail.contains(&format!("no record of branch `{branch}`")));
            let inspected = desk.json(&["recover", "APP-1", "--json"])?;
            let advice = &inspected["suggested_action"]["detail"];
            let advice = advice.as_str().context("advice")?;
            ensure!(
                advice.contains(&format!("commits on `{branch}`")),
                "{advice}"
            );
            ensure!(advice.contains(&format!("rename `{branch}`")), "{advice}");

            // Adopting it takes over all of its commits, whichever way Git stores them. An
            // interruption can leave the task's own branch beside the one in the list.
            let adopt = [&plain[..], &["--adopt-branch"]].concat();
            let out = desk.call(&desk.repo, NOW, &adopt, Some("worktree-provisioned"))?;
            ensure!(out.status.code() == Some(FAULT_EXIT), "{branch}: {out:?}");
            desk.ok(&adopt)?;
            ensure!(head()? == tip, "{branch}: adopted without its commits");
            let commits = desk.claimed_event("APP-1")?["adopted_commits"].clone();
            ensure!(commits.as_array().is_some_and(|all| all.len() == 2));
        } else {
            ensure!(out.status.success(), "{branch}: {out:?}");
            ensure!(head()? == git(&desk.repo, &["rev-parse", "main"])?);
        }
        // Whoever made the branch still finds the work under its name.
        ensure!(git(&desk.repo, &["rev-parse", branch])? == tip, "{branch}");
    }
    Ok(())
}

/// The commands that a refusal gives, in their order, with a name for each `<NEW-NAME-…>`.
fn commands(errors: &str) -> Vec<String> {
    let quoted = errors.split('`').skip(1).step_by(2);
    quoted
        .filter(|text| text.starts_with("git ") && !text.contains("<NEW-NAME>"))
        .map(|text| text.replace("<NEW-NAME-", "kept-").replace('>', ""))
        .collect()
}

/// The reason comes first and is short, and each command has a line of its own.
fn check_mix_up(shown: &str, branches: &[(&str, &str)]) -> Result<()> {
    let reason = "are the same branch on this disk";
    let (at, first) = shown
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(reason))
        .with_context(|| format!("no reason: {shown}"))?;
    ensure!(!shown.contains("cannot be listed"), "{shown}");
    let steps: Vec<&str> = shown.lines().skip(at + 1).collect();
    for (branch, tip) in branches {
        ensure!(first.contains(&format!("`{branch}`")), "{shown}");
        for wanted in [format!("> {tip}`"), format!("`git branch -D {branch}`")] {
            let lines = steps.iter().filter(|line| line.contains(&wanted));
            ensure!(lines.count() == 1, "`{wanted}`: {shown}");
        }
    }
    for line in steps {
        ensure!(line.matches("`git ").count() <= 1, "{shown}");
    }
    Ok(())
}

/// There is no checkout to fix here, so `recover` sends nobody to one.
fn check_mix_up_advice(desk: &Desk) -> Result<()> {
    let action = &desk.json(&["recover", "APP-1", "--json"])?["suggested_action"];
    ensure!(
        action["code"] == "separate_branches"
            && action["command"] == json!(["workctl", "recover", "APP-1"]),
        "{action:#}"
    );
    let shown = desk.ok(&["recover", "APP-1"])?;
    ensure!(shown.contains("  checkout:   none\n"), "{shown}");
    ensure!(!shown.contains("Fix the checkout"), "{shown}");
    ensure!(shown.ends_with("  workctl recover APP-1\n"), "{shown}");
    Ok(())
}

/// Nobody can say which of the two the claim would hide or continue. Whoever follows the advice
/// loses neither, although Git can take one branch for the other when it renames or deletes them.
// @spec WCTL-LEASE-007
#[test]
fn two_branches_that_the_disk_would_mix_up_stop_a_claim() -> Result<()> {
    for (first, second, own, packed) in [
        ("Task/app-1", "task/APP-1", 1, true),
        ("Task/app-1", "task/APP-1", 1, false),
        // The name that the claim would use exists itself, and Git finds it first.
        ("Task/app-1", "task/app-1", 1, true),
        ("Task/app-1", "task/app-1", 1, false),
        ("task/APP-1", "task/app-1", 1, false),
        // It hides the other one also if it has nothing of its own.
        ("Task/app-1", "task/app-1", 0, false),
    ] {
        let case = format!("{first}, {second} with {own}, packed: {packed}");
        let desk = Desk::new()?;
        if !case_is_ignored(&desk)? {
            return Ok(());
        }
        desk.add("APP-1", "a/**", "")?;
        desk.commits(first, "main", &numbered(1))?;
        let precious = git(&desk.repo, &["rev-parse", first])?;
        pack(&desk)?;
        desk.commits(second, "main", &vec!["other work".to_owned(); own])?;
        if packed {
            git(&desk.repo, &["pack-refs", "--all", "--prune"])?;
        }
        let other = git(&desk.repo, &["rev-parse", second])?;
        let mut advice = Vec::new();
        for more in [&[][..], &["--adopt-branch"]] {
            let args = [&["claim", "APP-1", "--agent", "ada"], more].concat();
            let errors = refused(&desk.run(&args)?)?;
            check_mix_up(&errors, &[(first, &precious), (second, &other)])
                .with_context(|| case.clone())?;
            advice = commands(&errors);
        }
        let shown = desk.json(&["explain", "APP-1", "--json"])?;
        ensure!(
            recovery_codes(&shown) == ["ambiguous_branch"],
            "{case}: {shown:#}"
        );
        for look in ["explain", "recover", "doctor"] {
            let id = (look != "doctor").then_some("APP-1");
            let args: Vec<&str> = [look].into_iter().chain(id).collect();
            check_mix_up(&desk.ok(&args)?, &[(first, &precious), (second, &other)])
                .with_context(|| format!("{case}: {look}"))?;
        }
        check_mix_up_advice(&desk).with_context(|| case.clone())?;
        ensure!(!desk.tree("APP-1").exists(), "{case}");

        ensure!(advice.len() == 4, "{case}: {advice:?}");
        for command in &advice {
            let words: Vec<&str> = command.split(' ').skip(1).collect();
            git(&desk.repo, &words).with_context(|| case.clone())?;
        }
        for tip in [&precious, &other] {
            let kept = git(
                &desk.repo,
                &["branch", "--list", "kept-*", "--contains", tip],
            )?;
            ensure!(!kept.is_empty(), "{case}: {tip} is lost");
        }
        desk.ok(&["claim", "APP-1", "--agent", "ada"])?;
    }
    Ok(())
}

/// A branch whose commits all landed hides nothing and loses nothing, however it is spelled. The
/// claim makes its own branch beside it, and an interruption there can be repeated.
// @spec WCTL-LEASE-007, WCTL-REC-005
#[test]
fn landed_branches_in_other_letter_case_do_not_stop_a_first_claim() -> Result<()> {
    let newer = ["commit", "-q", "--allow-empty", "-m", "newer"];
    for landed in [
        &["Task/app-1"][..],
        &["task/APP-1"],
        &["Task/app-1", "task/APP-1"],
    ] {
        for more in [&[][..], &["--adopt-branch"]] {
            for fault in [
                None,
                Some("worktree-provisioned"),
                Some("lease-installed"),
                Some("before-commit"),
            ] {
                let case = format!("{landed:?}, {more:?}, {fault:?}");
                let desk = Desk::new()?;
                desk.add("APP-1", "a/**", "")?;
                for branch in landed {
                    git(&desk.repo, &["branch", branch])?;
                    pack(&desk)?;
                    git(&desk.repo, &newer)?;
                }
                let start = git(&desk.repo, &["rev-parse", "main"])?;
                let args = [&["claim", "APP-1", "--agent", "ada"], more].concat();
                if fault.is_some() {
                    let out = desk.call(&desk.repo, NOW, &args, fault)?;
                    ensure!(out.status.code() == Some(FAULT_EXIT), "{case}: {out:?}");
                    git(&desk.repo, &newer)?;
                }
                desk.ok(&args).with_context(|| case.clone())?;
                let head = git(&desk.tree("APP-1"), &["rev-parse", "HEAD"])?;
                ensure!(head == start, "{case}");
                let event = desk.claimed_event("APP-1")?;
                ensure!(event.get("adopted_commits").is_none(), "{case}: {event}");
            }
        }
    }
    Ok(())
}

/// If one of the branches has everything that the others have, that is the one to decide about.
// @spec WCTL-LEASE-007
#[test]
fn a_branch_that_contains_the_other_spelling_can_be_adopted() -> Result<()> {
    let desk = Desk::new()?;
    if !case_is_ignored(&desk)? {
        return Ok(());
    }
    desk.add("APP-1", "a/**", "")?;
    desk.commits("Task/app-1", "main", &numbered(1))?;
    pack(&desk)?;
    desk.commits("task/APP-1", "Task/app-1", &["on top".to_owned()])?;
    let tip = git(&desk.repo, &["rev-parse", "task/APP-1"])?;
    pack(&desk)?;
    let plain = ["claim", "APP-1", "--agent", "ada"];
    let errors = refused(&desk.run(&plain)?)?;
    ensure!(
        errors.contains("Branch `task/APP-1` has 2 commits"),
        "{errors}"
    );
    let adopt = [&plain[..], &["--adopt-branch"]].concat();
    let out = desk.call(&desk.repo, NOW, &adopt, Some("worktree-provisioned"))?;
    ensure!(out.status.code() == Some(FAULT_EXIT), "{out:?}");
    desk.ok(&adopt)?;
    ensure!(git(&desk.tree("APP-1"), &["rev-parse", "HEAD"])? == tip);
    Ok(())
}

/// Git opens the file for every spelling. A longer branch in its list does not change that, so a
/// claim must not say that it continues the longer one.
// @spec WCTL-LEASE-007
#[test]
fn a_longer_branch_that_git_would_not_open_is_not_adopted() -> Result<()> {
    let desk = Desk::new()?;
    if !case_is_ignored(&desk)? {
        return Ok(());
    }
    desk.add("APP-1", "a/**", "")?;
    desk.commits("Task/app-1", "main", &numbered(2))?;
    pack(&desk)?;
    desk.commits("task/APP-1", "Task/app-1~1", &[])?;
    let args = ["claim", "APP-1", "--agent", "ada", "--adopt-branch"];
    let errors = refused(&desk.run(&args)?)?;
    ensure!(errors.contains("`git branch -D Task/app-1`"), "{errors}");
    ensure!(!desk.tree("APP-1").exists());
    Ok(())
}

/// Two checkouts must not share a branch, with or without commits of its own. Git may store the
/// branch in a list, where the other name does not lead to it until the claim creates its file.
// @spec WCTL-LEASE-007, WCTL-REC-004
#[test]
fn a_branch_in_other_letter_case_is_found_in_another_checkout() -> Result<()> {
    for (branch, packed, commits) in [
        ("task/APP-1", false, 0),
        ("Task/app-1", false, 0),
        ("Task/app-1", false, 1),
        ("task/APP-1", true, 0),
        ("Task/app-1", true, 0),
        ("Task/app-1", true, 1),
    ] {
        let case = format!("{branch}, packed: {packed}, commits: {commits}");
        let desk = Desk::new()?;
        let same = case_is_ignored(&desk)?;
        desk.add("APP-1", "a/**", "")?;
        let elsewhere = desk.tree("elsewhere");
        let place = elsewhere.to_string_lossy();
        git(
            &desk.repo,
            &["worktree", "add", "-q", "-b", branch, &place, "main"],
        )?;
        for subject in numbered(commits) {
            git(
                &elsewhere,
                &["commit", "-q", "--allow-empty", "-m", &subject],
            )?;
        }
        let tip = git(&elsewhere, &["rev-parse", "HEAD"])?;
        if packed {
            pack(&desk)?;
        }

        let shown = desk.json(&["explain", "APP-1", "--json"])?;
        let out = desk.run(&["claim", "APP-1", "--agent", "ada"])?;
        if same {
            let codes = recovery_codes(&shown);
            ensure!(
                codes.contains(&"branch_checked_out_elsewhere"),
                "{case}: {shown:#}"
            );
            let errors = refused(&out)?;
            ensure!(
                errors.contains(&format!("branch `{branch}`, the same as `task/app-1`"))
                    && errors.contains("checked out at `../wt-elsewhere`"),
                "{case}: {errors}"
            );
            refused(&desk.run(&["claim", "APP-1", "--agent", "ada", "--adopt-branch"])?)?;
            ensure!(!desk.tree("APP-1").exists(), "{case}");
        } else {
            // The same commit does not make them the same branch.
            ensure!(shown["claimable"] == true, "{case}: {shown:#}");
            ensure!(out.status.success(), "{case}: {out:?}");
        }
        let now = git(&elsewhere, &["rev-parse", "HEAD"])?;
        ensure!(now == tip, "{case}: the claim moved the other checkout");
    }
    Ok(())
}

/// The primary checkout has the place `.`, not an empty one.
// @spec WCTL-REC-001, WCTL-REC-004
#[test]
fn a_task_branch_in_the_primary_checkout_is_named_with_its_place() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    git(&desk.repo, &["switch", "-qc", "task/app-1"])?;
    let errors = refused(&desk.run(&["claim", "APP-1", "--agent", "ada"])?)?;
    ensure!(
        errors.contains("branch `task/app-1` is checked out at `.`, expected `../wt-app-1`"),
        "{errors}"
    );
    let inspected = desk.json(&["recover", "APP-1", "--json"])?;
    ensure!(
        inspected["checkout"]["observed_path"] == ".",
        "{inspected:#}"
    );
    Ok(())
}

/// The first inspection finds nothing wrong here. Only the one inside the ledger transaction can
/// notice the commit, which a hook of the fixture makes while Git creates the checkout.
// @spec WCTL-LEASE-007, WCTL-LEASE-002
#[test]
fn a_commit_that_appears_during_the_claim_stops_it_and_is_listed() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "b/**", "")?;
    desk.commits("task/app-2", "main", &numbered(1))?;
    desk.commit_on_checkout("late work")?;
    let before = desk.ledger()?;

    let plain = ["claim", "APP-1", "--agent", "ada"];
    let adopt = ["claim", "APP-2", "--agent", "ada", "--adopt-branch"];
    for (id, args, count, listed) in [
        ("APP-1", &plain[..], "1 commit ", &["late work"][..]),
        ("APP-2", &adopt[..], "2 commits ", &["late work", "step 01"]),
    ] {
        let errors = refused(&desk.run(args)?)?;
        ensure!(
            errors.contains(count) && errors.contains("while this command was running"),
            "{id}: {errors}"
        );
        for subject in listed {
            ensure!(errors.matches(subject).count() == 1, "{id}: {errors}");
        }
        // The message says that the checkout stays. The lease file in it does not.
        ensure!(errors.contains(&format!("../wt-{}", id.to_lowercase())));
        ensure!(desk.tree(id).join("base.txt").exists());
        ensure!(!desk.tree(id).join(".worktree-lease.json").exists());
        ensure!(desk.ledger()? == before, "{id}");
    }

    // Once they have been shown, the same rule as for any other foreign commit applies.
    let errors = refused(&desk.run(&plain)?)?;
    ensure!(errors.contains("late work"), "{errors}");
    for (id, count) in [("APP-1", 1), ("APP-2", 2)] {
        desk.ok(&["claim", id, "--agent", "ada", "--adopt-branch"])?;
        let event = desk.claimed_event(id)?;
        ensure!(
            event["adopted_commits"].as_array().map(Vec::len) == Some(count),
            "{event}"
        );
    }
    Ok(())
}

// @spec WCTL-LEASE-007
#[test]
fn adopting_a_branch_accepts_no_other_blocker() -> Result<()> {
    let desk = Desk::new()?;
    for (id, scope, depends) in [
        ("HELD-1", "a/**", ""),
        ("SCOPE-1", "a/b/**", ""),
        ("DEP-1", "b/**", "HELD-1"),
        ("DIRTY-1", "c/**", ""),
    ] {
        desk.add(id, scope, depends)?;
    }
    desk.ok(&["claim", "HELD-1", "--agent", "ada"])?;
    for id in ["SCOPE-1", "DEP-1", "DIRTY-1"] {
        let branch = format!("task/{}", id.to_lowercase());
        desk.commits(&branch, "main", &numbered(1))?;
    }
    let tree = desk.tree("DIRTY-1");
    let place = tree.to_string_lossy().into_owned();
    git(
        &desk.repo,
        &["worktree", "add", "-q", &place, "task/dirty-1"],
    )?;
    fs::write(tree.join("base.txt"), "unfinished\n")?;

    let before = desk.ledger()?;
    for (id, part) in [
        ("SCOPE-1", "scope conflict"),
        ("DEP-1", "blocked by dependency"),
        ("DIRTY-1", "unfinished work"),
    ] {
        let args = ["claim", id, "--agent", "bob", "--adopt-branch"];
        let errors = refused(&desk.run(&args)?)?;
        ensure!(errors.contains(part), "{id}: {errors}");
        // Without the option, the commits are named as well.
        let errors = refused(&desk.run(&args[..4])?)?;
        ensure!(errors.contains("step 01"), "{id}: {errors}");
    }
    let shown = desk.json(&["explain", "DIRTY-1", "--json"])?;
    ensure!(
        recovery_codes(&shown) == ["dirty_checkout", "unrecorded_branch"],
        "{shown:#}"
    );
    // Taking over in place would adopt the commits without a word.
    let inspected = desk.json(&["recover", "DIRTY-1", "--json"])?;
    ensure!(
        inspected["state_digest"].is_null()
            && inspected["suggested_action"]["code"] == "fix_checkout",
        "{inspected:#}"
    );
    let errors = refused(&desk.run(&[
        "recover", "DIRTY-1", "--resume", "--agent", "bob", "--fence", "0", "--state", "x",
        "--reason", "r",
    ])?)?;
    ensure!(errors.contains("unrecorded_branch"), "{errors}");
    ensure!(desk.ledger()? == before);
    ensure!(fs::read(tree.join("base.txt"))? == b"unfinished\n");
    Ok(())
}

/// Older versions recorded paths with both kinds of separators, and such a checkout stays in use.
// @spec WCTL-OUT-003
#[cfg(windows)]
#[test]
fn a_checkout_recorded_with_mixed_separators_is_shown_with_one() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.ok(&["claim", "APP-1", "--agent", "ada"])?;
    let parent = desk.root.to_string_lossy().replace('\\', "/");
    Connection::open(desk.repo.join(".git/workctl.db"))?.execute(
        "UPDATE tasks SET worktree_path = ?1 WHERE id = 'APP-1'",
        [format!("{parent}\\wt-app-1")],
    )?;
    let shown = desk.ok_at(LATER, &["claim", "APP-1", "--agent", "bob"])?;
    let place = format!("worktree={parent}/wt-app-1,");
    ensure!(shown.contains(&place), "`{place}` missing: {shown}");
    Ok(())
}

/// The warning that `APP-2` gets while `APP-1` waits for a review.
fn expected_warning() -> Value {
    json!([{
        "kind": "in_review_overlap",
        "task_id": "APP-1",
        "agent": "ada",
        "overlaps": [
            {"task_scope": "a/b/**", "conflicting_scope": "a/**"},
            {"task_scope": "a/c.txt", "conflicting_scope": "a/**"},
        ],
    }])
}

/// Compares everything but the wording.
fn check_warning(found: &Value) -> Result<()> {
    let mut plain = found.clone();
    let detail = plain
        .get_mut(0)
        .and_then(Value::as_object_mut)
        .and_then(|warning| warning.remove("detail"))
        .context("no detail")?;
    let detail = detail.as_str().context("detail is not text")?;
    ensure!(
        detail.contains("APP-1") && detail.contains("a/b/** overlaps a/**"),
        "{detail}"
    );
    ensure!(plain == expected_warning(), "{found:#}");
    Ok(())
}

// @spec WCTL-READY-004, WCTL-SUM-001
#[test]
fn every_view_warns_about_an_overlapping_task_that_waits_for_a_review() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "a/b/**,a/c.txt", "")?;
    desk.add("APP-3", "z/**", "")?;
    desk.submit("APP-1", "a/file.txt")?;
    let explain = || desk.json(&["explain", "APP-2", "--json"]);

    let before = desk.ledger()?;
    let shown = explain()?;
    check_warning(&shown["warnings"])?;
    ensure!(shown["claimable"] == true && shown["status"] == "ready");
    ensure!(shown["blockers"] == json!([]));
    let queue = desk.json(&["ready", "--json"])?;
    check_warning(&queue["tasks"][0]["warnings"])?;
    ensure!(queue["tasks"][1]["warnings"] == json!([]), "{queue:#}");
    for args in [&["explain", "APP-2"][..], &["ready"], &["ready", "--all"]] {
        let shown = desk.ok(args)?;
        ensure!(
            shown
                .matches("[in_review_overlap] APP-1 (agent=ada)")
                .count()
                == 1,
            "{args:?}: {shown}"
        );
    }
    let line = "warn | APP-2 | in_review_overlap | task=APP-1 | a/b/** ~ a/**, a/c.txt ~ a/**\n";
    let summary = desk.ok(&["summary"])?;
    ensure!(
        summary.contains(line) && summary.matches("warn |").count() == 1,
        "{summary}"
    );
    let report = desk.json(&["doctor", "--json", "--strict"])?;
    let findings: Vec<&Value> = report["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|finding| finding["code"] == "in_review_overlap")
        .collect();
    ensure!(findings.len() == 1 && findings[0]["severity"] == "warning");
    ensure!(findings[0]["task_id"] == "APP-2", "{report:#}");
    ensure!(report["leases"]["in_review_overlap"][0]["in_review_task_id"] == "APP-1");
    ensure!(desk.ledger()? == before);

    // A live review holds the scope, so there is a blocker instead.
    desk.ok(&["integrate", "claim", "APP-1", "--agent", "rita"])?;
    let shown = explain()?;
    ensure!(shown["claimable"] == false && shown["warnings"] == json!([]));
    ensure!(!desk.ok(&["summary"])?.contains("warn |"));
    desk.ok(&[
        "integrate",
        "release",
        "APP-1",
        "--agent",
        "rita",
        "--fence",
        "1",
    ])?;

    // The claim goes on, and its warning stays visible while it is active.
    let doc = desk.json(&["claim", "APP-2", "--agent", "bob", "--json"])?;
    check_warning(&doc["warnings"])?;
    ensure!(doc["fence_token"] == 1);
    let shown = explain()?;
    ensure!(shown["status"] == "active_lease", "{shown:#}");
    check_warning(&shown["warnings"])?;
    Ok(())
}

// @spec WCTL-READY-004
#[test]
fn claims_and_transfers_carry_their_warnings() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "a/b/**,a/c.txt", "")?;
    desk.add("APP-3", "z/**", "")?;
    let doc = desk.json(&["claim", "APP-3", "--agent", "ada", "--json"])?;
    ensure!(doc["warnings"] == json!([]), "{doc:#}");
    desk.submit("APP-1", "a/file.txt")?;
    let shown = desk.ok(&["claim", "APP-2", "--agent", "bob"])?;
    ensure!(
        shown.contains("WORKCTL_CLAIM=f1-") && shown.contains("[in_review_overlap] APP-1"),
        "{shown}"
    );

    for id in ["APP-2", "APP-3"] {
        fs::write(desk.tree(id).join("base.txt"), "unfinished\n")?;
        let report = desk.ok_at(LATER, &["recover", id, "--json"])?;
        let report: Value = serde_json::from_str(&report)?;
        let state = report["state_digest"].as_str().context("state")?;
        let doc = desk.ok_at(
            LATER,
            &[
                "recover", id, "--resume", "--agent", "cat", "--fence", "1", "--state", state,
                "--reason", "gone", "--json",
            ],
        )?;
        let doc: Value = serde_json::from_str(&doc)?;
        if id == "APP-2" {
            check_warning(&doc["warnings"])?;
        } else {
            ensure!(doc["warnings"] == json!([]), "{doc:#}");
        }
    }
    Ok(())
}

/// Work that has to wait for the review anyway is not told about it twice.
// @spec WCTL-READY-004
#[test]
fn a_task_that_depends_on_the_one_in_review_gets_no_warning() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "a/**", "APP-1")?;
    desk.add("APP-3", "a/**", "APP-2")?;
    desk.add("APP-4", "a/**", "")?;
    desk.submit("APP-1", "a/file.txt")?;
    let queue = desk.json(&["ready", "--all", "--json"])?;
    let warned: Vec<&str> = queue["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|task| task["warnings"] != json!([]))
        .filter_map(|task| task["id"].as_str())
        .collect();
    ensure!(warned == ["APP-4"], "{queue:#}");
    Ok(())
}

/// Git leaves the HEAD of a new checkout without a commit for a moment. A damaged checkout stays like
/// that. Either belongs to somebody else, so a claim and `init` go on, and `doctor` names it.
// @spec WCTL-LEASE-008, WCTL-SETUP-002
#[test]
fn a_checkout_whose_head_names_no_commit_stops_nobody_else() -> Result<()> {
    for missing in ["0".repeat(40), "1".repeat(40)] {
        let desk = Desk::new()?;
        desk.add("APP-1", "a/**", "")?;
        let other = desk.root.join("other");
        let place = other.to_string_lossy();
        git(
            &desk.repo,
            &["worktree", "add", "-q", "-b", "other", &place],
        )?;
        fs::write(
            desk.repo.join(".git/worktrees/other/HEAD"),
            format!("{missing}\n"),
        )?;
        let tip = git(&desk.repo, &["rev-parse", "main"])?;

        desk.ok(&["claim", "APP-1", "--agent", "ada"])?;
        ensure!(desk.tree("APP-1").join("base.txt").exists());
        desk.ok(&["init"])?;
        ensure!(git(&desk.repo, &["rev-parse", "main"])? == tip);
        let doctor = desk.json(&["doctor", "--json"])?;
        let damaged = &doctor["worktrees"]["unreadable_worktrees"];
        ensure!(
            damaged.as_array().is_some_and(|all| all.len() == 1)
                && damaged[0]["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("other")),
            "{doctor:#}"
        );
    }
    Ok(())
}

/// Lets Git stop in the middle of writing a checkout, at `base.txt`, until `go` exists. It goes on by
/// itself after a minute, so a failed test leaves nothing running.
fn stop_halfway(desk: &Desk) -> Result<()> {
    let script = desk.root.join("wait.sh");
    fs::write(
        &script,
        "cd \"$(dirname \"$0\")\" || exit 1\n: > started\nleft=600\nwhile [ ! -e go ] && [ $left -gt 0 ]; do sleep 0.1; left=$((left - 1)); done\ncat\n",
    )?;
    fs::write(desk.repo.join(".gitattributes"), "base.txt filter=wait\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "filter"])?;
    let command = format!("sh '{}'", script.to_string_lossy().replace('\\', "/"));
    git(&desk.repo, &["config", "filter.wait.smudge", &command])?;
    Ok(())
}

/// Until Git has written the last file, a new checkout looks as if everything in it had changed.
/// Nobody has to recover anything then.
// @spec WCTL-READY-005, WCTL-DOC-005
#[test]
fn a_checkout_that_a_claim_is_still_writing_is_not_called_damaged() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "b/**", "")?;
    stop_halfway(&desk)?;
    let claimed = std::thread::scope(|scope| -> Result<Output> {
        let claim = scope.spawn(|| desk.run(&["claim", "APP-1", "--agent", "ada"]));
        let mut tries = 0;
        while !desk.root.join("started").exists() && !claim.is_finished() && tries < 600 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            tries += 1;
        }
        let checked = check_halfway(&desk);
        fs::write(desk.root.join("go"), "")?;
        let claimed = claim
            .join()
            .map_err(|_| anyhow::anyhow!("the claim failed"))??;
        checked?;
        Ok(claimed)
    })?;
    ensure!(claimed.status.success(), "{claimed:?}");
    let doctor = desk.json(&["doctor", "--json"])?;
    ensure!(doctor["worktrees"]["dirty_worktrees"] == json!([]));
    Ok(())
}

fn check_halfway(desk: &Desk) -> Result<()> {
    ensure!(desk.root.join("started").exists(), "no checkout began");
    let status = git(&desk.tree("APP-1"), &["status", "--porcelain"])?;
    ensure!(!status.is_empty(), "the checkout is complete already");

    for args in [
        &["explain", "APP-1", "--json"][..],
        &["recover", "APP-1", "--json"],
    ] {
        let seen = desk.json(args)?;
        let blockers = seen["blockers"].as_array().context("blockers")?;
        ensure!(
            seen["status"] == "blocked" && blockers.len() == 1 && blockers[0]["kind"] == "state",
            "{seen:#}"
        );
        let detail = blockers[0]["detail"].as_str().context("detail")?;
        ensure!(detail.contains("look again in a moment"), "{detail}");
    }
    let recover = desk.json(&["recover", "APP-1", "--json"])?;
    ensure!(recover["suggested_action"]["code"] == "wait");
    ensure!(recover["resumable"] == false && recover["state_digest"].is_null());
    let all = desk.ok(&["ready", "--all"])?;
    ensure!(
        all.contains("APP-1 | BLOCKED") && all.contains("APP-2 | READY"),
        "{all}"
    );
    let summary = desk.ok(&["summary"])?;
    ensure!(
        summary.contains("recover | (none)") && summary.contains("blocked | 1 of 2"),
        "{summary}"
    );
    let doctor = desk.json(&["doctor", "--json"])?;
    let findings = doctor["findings"].as_array().context("findings")?;
    ensure!(
        findings.iter().all(|found| found["category"] == "config"),
        "{doctor:#}"
    );
    Ok(())
}

/// Checks that every view calls APP-1 a task that needs a recovery, or that every one says to look
/// again.
fn check_verdict(desk: &Desk, recovery: bool) -> Result<()> {
    let kind = if recovery { "recovery" } else { "state" };
    let state = "somebody is claiming this task right now";
    for args in [
        &["explain", "APP-1", "--json"][..],
        &["recover", "APP-1", "--json"],
    ] {
        let seen = desk.json(args)?;
        let blockers = seen["blockers"].as_array().context("blockers")?;
        ensure!(
            blockers.len() == 1 && blockers[0]["kind"] == kind,
            "{args:?}, expected {kind}: {seen:#}"
        );
        let detail = blockers[0]["detail"].as_str().context("detail")?;
        ensure!(
            detail.contains(state) != recovery
                && (blockers[0]["code"] == "dirty_checkout") == recovery,
            "{detail}"
        );
    }
    let ready = desk.ok(&["ready", "--all"])?;
    ensure!(
        ready.contains("[recovery] dirty_checkout") == recovery
            && ready.contains(state) != recovery,
        "expected {kind}: {ready}"
    );
    let summary = desk.ok(&["summary"])?;
    ensure!(
        summary.contains("recover | (none)") != recovery,
        "expected {kind}: {summary}"
    );
    let doctor = desk.json(&["doctor", "--json"])?;
    let required = &doctor["leases"]["recovery_required"];
    ensure!(
        required.as_array().map(Vec::len) == Some(usize::from(recovery)),
        "expected {kind}: {doctor:#}"
    );
    Ok(())
}

/// A claim that is running hides nothing but the checkout that it creates. One that was killed leaves
/// its note behind, and then the damage has to be reported, or nobody would ever repair it.
// @spec WCTL-READY-005
#[test]
fn only_the_claim_that_creates_a_checkout_hides_what_is_in_it() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "b/**", "")?;
    let claim = ["claim", "APP-1", "--agent", "ada"];
    let out = desk.call(&desk.repo, NOW, &claim, Some("worktree-provisioned"))?;
    ensure!(out.status.code() == Some(FAULT_EXIT), "{out:?}");
    fs::write(desk.tree("APP-1").join("base.txt"), "half\n")?;
    let notes = desk.repo.join(".git/workctl-provision");
    ensure!(notes.join("wt-app-1").is_file(), "the claim left no note");

    // The claim is over.
    check_verdict(&desk, true)?;

    let lock = fs::File::open(desk.repo.join(".git/workctl-lease.lock"))?;
    lock.lock()?;
    check_verdict(&desk, false)?;

    // Somebody claims another task.
    fs::remove_file(notes.join("wt-app-1"))?;
    let place = desk.tree("APP-2").to_string_lossy().into_owned();
    fs::write(notes.join("wt-app-2"), place)?;
    check_verdict(&desk, true)?;
    lock.unlock()?;
    check_verdict(&desk, true)
}

/// The commits of a branch that Git cannot read are nobody's fault, least of all the checkout's.
// @spec WCTL-LEASE-007
#[test]
fn a_branch_that_git_cannot_read_is_not_blamed_on_the_checkout() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    fs::create_dir_all(desk.repo.join(".git/refs/heads/task"))?;
    fs::write(
        desk.repo.join(".git/refs/heads/task/app-1"),
        format!("{}\n", "1".repeat(40)),
    )?;
    let seen = desk.json(&["recover", "APP-1", "--json"])?;
    ensure!(recovery_codes(&seen) == ["unreadable_branch"], "{seen:#}");
    let action = &seen["suggested_action"];
    ensure!(
        action["code"] == "repair_branch"
            && action["command"] == json!(["workctl", "recover", "APP-1"]),
        "{action:#}"
    );
    let shown = desk.ok(&["recover", "APP-1"])?;
    ensure!(
        shown.contains("  checkout:   none\n") && !shown.contains("Fix the checkout"),
        "{shown}"
    );
    Ok(())
}

/// Removes the folder once Git's own log says that it was asked for the worktrees a second time, so
/// the first try has failed. No fixed time would be long enough for that on a busy computer.
fn remove_after_a_try(lock: &Path, trace: &Path) -> std::io::Result<()> {
    for _ in 0..500 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let again =
            fs::read_to_string(trace).is_ok_and(|log| log.matches("worktree list").count() > 1);
        if again && fs::remove_dir(lock).is_ok() {
            return Ok(());
        }
    }
    fs::remove_dir(lock)
}

/// Git stops listing worktrees if the lock of a new checkout disappears while it looks. A folder in
/// the place of the lock stops it in the same way, for as long as the test needs.
// @spec WCTL-LEASE-008, WCTL-READY-005
#[test]
fn a_lock_that_disappears_while_git_looks_stops_nobody() -> Result<()> {
    let desk = Desk::new()?;
    desk.add("APP-1", "a/**", "")?;
    desk.add("APP-2", "b/**", "")?;
    // An older version recorded this place. Only for such a path the hook needs the list.
    desk.add("OLD-1", "c/**", "")?;
    desk.record_place("OLD-1", "../wt-old-1")?;
    let place = desk.root.join("other").to_string_lossy().into_owned();
    git(&desk.repo, &["worktree", "add", "-q", "--detach", &place])?;
    let lock = desk.repo.join(".git/worktrees/other/locked");
    let list = ["worktree", "list", "--porcelain", "-z"];
    let trace = desk.root.join("trace");
    for args in [
        &["ready", "--all"][..],
        &["claim", "APP-1", "--agent", "ada"],
        &["verify-write", "--hook"],
        &["doctor"],
        &["gc-worktrees"],
        &["recover", "APP-2"],
    ] {
        fs::create_dir(&lock)?;
        ensure!(git(&desk.repo, &list).is_err(), "Git does not mind");
        let out = std::thread::scope(|scope| {
            scope.spawn(|| remove_after_a_try(&lock, &trace));
            command::at(Some(&desk.repo), WORKCTL)
                .args(args)
                .env("WORKCTL_FIXTURE_NOW", NOW.to_string())
                .env("GIT_TRACE", &trace)
                .output()
        })?;
        let shown = text(&out.stdout) + &text(&out.stderr);
        ensure!(
            out.status.success() && !shown.contains("cannot be read"),
            "{args:?}: {shown}"
        );
        let tries = fs::read_to_string(&trace)?;
        let tries = tries.matches("worktree list").count();
        ensure!(tries > 1, "{args:?}: Git was asked {tries} times");
        fs::remove_file(&trace)?;
    }
    // One that stays is reported.
    fs::create_dir(&lock)?;
    let shown = desk.ok(&["ready", "--all"])?;
    ensure!(shown.contains("worktrees cannot be read"), "{shown}");
    let hook = ["verify-write", "--hook"];
    let errors = refused(&desk.run(&hook)?)?;
    ensure!(errors.contains("cannot tell whether"), "{errors}");

    // The hook can judge a full path without the list, for this checkout and for another one.
    let elsewhere = desk.root.join("wt-old-1").to_string_lossy().into_owned();
    desk.record_place("OLD-1", &elsewhere)?;
    ensure!(desk.ok(&hook)?.is_empty(), "the hook should say nothing");
    desk.record_place("OLD-1", &desk.repo.to_string_lossy())?;
    let errors = refused(&desk.run(&hook)?)?;
    ensure!(errors.contains("the checkout of task `OLD-1`"), "{errors}");
    Ok(())
}
