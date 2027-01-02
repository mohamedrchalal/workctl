//! What a review guarantees: only its holder can act on it, a candidate changes only what its task
//! may change, and a publication does not get in the way of other agents.
//!
//! The identities here are the printed ones, and nobody runs `verify-write`, as after
//! `git commit --no-verify`.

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

use std::fs;
use std::io::{Write, pipe};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

use folder::Folder;
use repository::git;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
/// The one check leaves a trace, so a test can tell whether anything ran.
const CONFIG: &str = "schema_version = 1\nprofile = \"generic\"\nprotected_files = [\"guarded/**\"]\nchecks = [[\"git\", \"config\", \"ran.check\", \"yes\"]]\n";

/// A disposable repository on `main` with trusted checks.
struct Desk {
    root: Folder,
    repo: PathBuf,
}

fn succeeded(out: &Output, what: &str) -> Result<String> {
    ensure!(
        out.status.success(),
        "{what}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs Git with `input` on its standard input.
fn git_with(dir: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let mut child = command::at(Some(dir), "git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.take().context("stdin")?.write_all(input)?;
    let out = child.wait_with_output()?;
    Ok(succeeded(&out, &format!("git {args:?}"))?.trim().to_owned())
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

fn workctl(dir: &Path, args: &[&str]) -> Command {
    let mut command = command::at(Some(dir), WORKCTL);
    command.args(args);
    command
}

/// Runs a command that must succeed without a word on standard error.
fn ok(mut command: Command) -> Result<String> {
    let out = command.output()?;
    let shown = succeeded(&out, &format!("{command:?}"))?;
    ensure!(out.stderr.is_empty(), "{command:?}: {out:?}");
    Ok(shown)
}

fn refused(mut command: Command, parts: &[&str]) -> Result<String> {
    let out = command.output()?;
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    ensure!(out.status.code() == Some(1), "{command:?}: {out:?}");
    for part in parts {
        ensure!(error.contains(part), "missing `{part}` in: {error}");
    }
    Ok(error)
}

fn identity_in(shown: &str, name: &str) -> Result<String> {
    let lines: Vec<&str> = shown
        .lines()
        .filter_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
        .collect();
    ensure!(lines.len() == 1, "expected one {name} in: {shown}");
    Ok(lines[0].to_owned())
}

/// A claimed review as its holder knows it.
#[derive(Debug, Clone)]
struct Review<'a> {
    id: &'a str,
    agent: &'a str,
    identity: String,
}

impl Review<'_> {
    fn command(&self, dir: &Path, verb: &str) -> Command {
        let mut command = workctl(dir, &["integrate", verb, self.id, "--agent", self.agent]);
        command.env("WORKCTL_REVIEW", &self.identity);
        command
    }

    fn allowing(&self, dir: &Path, reason: &str) -> Command {
        let mut command = self.command(dir, "verify");
        command.args(["--allow-out-of-scope", reason]);
        command
    }
}

impl Desk {
    fn new(config: &str) -> Result<Self> {
        let root = folder::create("workctl review rules")?;
        let desk = Self {
            repo: root.join("repo"),
            root,
        };
        let repo = &desk.repo;
        repository::create(repo, "main", "[core]\nautocrlf = false\n")?;
        write(&repo.join("workctl.toml"), config)?;
        write(&repo.join("docs/a.txt"), "docs\n")?;
        write(&repo.join("other/a.txt"), "a file that moves as a whole\n")?;
        write(&repo.join("guarded/a.txt"), "guarded\n")?;
        write(&repo.join(".gitignore"), "*.local\n/build/\n")?;
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-qm", "base"])?;
        ok(workctl(repo, &["init"]))?;
        let shown = ok(workctl(repo, &["trust"]))?;
        let digest = shown
            .split_whitespace()
            .find(|word| word.len() >= 40 && word.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("digest")?;
        ok(workctl(repo, &["trust", "--accept", digest]))?;
        Ok(desk)
    }

    fn add(&self, id: &str, scope: &str, hotspot: bool) -> Result<()> {
        let mut command = workctl(&self.repo, &["add", id, "--segment", "s", "--title", id]);
        command.args(["--scope", scope]);
        if hotspot {
            command.arg("--hotspot");
        }
        ok(command).map(|_| ())
    }

    /// Claims a task for `ada`, lets `edit` change its checkout, commits that and submits it.
    fn submit(&self, id: &str, edit: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
        let shown = ok(workctl(&self.repo, &["claim", id, "--agent", "ada"]))?;
        let tree = self.checkout(id);
        edit(&tree)?;
        self.finish(id, "ada", &identity_in(&shown, "WORKCTL_CLAIM")?)?;
        Ok(tree)
    }

    fn checkout(&self, id: &str) -> PathBuf {
        self.root.join(format!("wt-{}", id.to_lowercase()))
    }

    /// Commits everything in the checkout of a claimed task and submits it.
    fn finish(&self, id: &str, agent: &str, claim: &str) -> Result<()> {
        let tree = self.checkout(id);
        git(&tree, &["add", "-A"])?;
        git(&tree, &["commit", "-qm", id])?;
        let mut finish = workctl(&self.repo, &["finish", id, "--agent", agent]);
        finish.args(["--summary", "done", "--claim", claim]);
        ok(finish).map(|_| ())
    }

    fn review<'a>(
        &self,
        id: &'a str,
        agent: &'a str,
        candidate: Option<&str>,
    ) -> Result<Review<'a>> {
        let mut command = workctl(&self.repo, &["integrate", "claim", id, "--agent", agent]);
        if let Some(candidate) = candidate {
            command.args(["--candidate", candidate]);
        }
        Ok(Review {
            id,
            agent,
            identity: identity_in(&ok(command)?, "WORKCTL_REVIEW")?,
        })
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo.join(".git/workctl.db"))?)
    }

    fn sql(&self, statement: &str) -> Result<()> {
        Ok(self.db()?.execute_batch(statement)?)
    }

    /// The review row and every event, to show that a refusal changed neither.
    fn ledger(&self) -> Result<String> {
        Ok(self.db()?.query_row(
            "SELECT (SELECT json_group_array(json_array(task_id, agent, fence, phase, attempt,
                       expires_at, allowed_reason, allowed_paths)) FROM integration_leases)
                 || (SELECT json_group_array(payload) FROM events)
                 || (SELECT json_group_array(state) FROM tasks)",
            [],
            |row| row.get(0),
        )?)
    }

    /// Payload of the newest event of one type.
    fn event(&self, kind: &str) -> Result<Value> {
        let payload: String = self
            .db()?
            .query_row(
                "SELECT payload FROM events WHERE event_type = ?1 ORDER BY id DESC LIMIT 1",
                [kind],
                |row| row.get(0),
            )
            .with_context(|| format!("no event {kind}"))?;
        Ok(serde_json::from_str(&payload)?)
    }

    fn main(&self) -> Result<String> {
        git(&self.repo, &["rev-parse", "refs/heads/main"])
    }

    fn checks_ran(&self) -> bool {
        git(&self.repo, &["config", "--get", "ran.check"]).is_ok()
    }

    /// Refuses a verification and proves that nothing ran and nothing was recorded.
    fn refused_unchanged(&self, command: Command, parts: &[&str]) -> Result<String> {
        let before = self.ledger()?;
        let ran = self.checks_ran();
        let error = refused(command, parts)?;
        ensure!(self.ledger()? == before, "a refusal changed the ledger");
        ensure!(self.checks_ran() == ran, "a check ran");
        Ok(error)
    }

    /// Stores a folder without a checkout: `kept` as `git ls-tree -z` prints it, a small file for
    /// each name in `files`, and `folders` that are stored already.
    fn tree(&self, kept: &str, files: &[&str], folders: &[(&str, &str)]) -> Result<String> {
        let blob = git_with(&self.repo, &["hash-object", "-w", "--stdin"], b"text\n")?;
        let files = files
            .iter()
            .map(|name| format!("100644 blob {blob}\t{name}\0"));
        let folders = folders
            .iter()
            .map(|(name, tree)| format!("040000 tree {tree}\t{name}\0"));
        let listing: String = std::iter::once(kept.to_owned())
            .chain(files)
            .chain(folders)
            .collect();
        git_with(&self.repo, &["mktree", "-z"], listing.as_bytes())
    }
}

// @spec WCTL-INT-005
#[test]
fn a_candidate_that_leaves_the_scope_is_refused_before_anything_runs() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| {
        write(&tree.join("docs/new.txt"), "fine\n")?;
        write(&tree.join("stray.txt"), "not agreed\n")?;
        // A rename takes the file away from its old place.
        git(tree, &["mv", "other/a.txt", "docs/moved.txt"]).map(|_| ())
    })?;
    // Settings that change what `git diff` shows must not hide anything.
    for (key, value) in [("diff.renames", "copies"), ("diff.relative", "true")] {
        git(&desk.repo, &["config", key, value])?;
    }
    let review = desk.review("T-1", "rita", None)?;
    let error = desk.refused_unchanged(
        review.command(&tree, "verify"),
        &["`stray.txt`", "`other/a.txt`", "--allow-out-of-scope"],
    )?;
    ensure!(!error.contains("docs/new.txt") && !error.contains("docs/moved.txt"));
    ensure!(!desk.checks_ran());
    refused(review.command(&desk.repo, "publish"), &["verified"])?;
    Ok(())
}

// @spec WCTL-INT-005, WCTL-INT-006
#[test]
fn protected_files_need_a_hotspot_task_and_have_no_override() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    for (id, file, text) in [
        ("T-1", "guarded/a.txt", "changed\n".to_owned()),
        // The candidate's own copy protects nothing, and that does not matter.
        (
            "T-2",
            "workctl.toml",
            CONFIG.replace("guarded/**", "nothing"),
        ),
    ] {
        desk.add(id, "**", false)?;
        let tree = desk.submit(id, |tree| write(&tree.join(file), &text))?;
        let review = desk.review(id, "rita", None)?;
        let name = format!("`{file}`");
        for command in [
            review.command(&tree, "verify"),
            review.allowing(&tree, "I say so"),
        ] {
            desk.refused_unchanged(command, &[&name, "--hotspot"])?;
        }
        ok(review.command(&desk.repo, "release"))?;
        ok(workctl(&desk.repo, &["reopen", id]))?;
    }

    desk.add("T-3", "guarded/**", true)?;
    let tree = desk.submit("T-3", |tree| write(&tree.join("guarded/a.txt"), "agreed\n"))?;
    let review = desk.review("T-3", "rita", None)?;
    ok(review.command(&tree, "verify"))?;
    ok(review.command(&desk.repo, "publish"))?;
    ensure!(fs::read(desk.repo.join("guarded/a.txt"))? == b"agreed\n");
    Ok(())
}

/// A version that did not compare scopes can leave a review `verified` in the same ledger. Then
/// publication is the only place that sees the protected files.
// @spec WCTL-INT-003, WCTL-INT-005, WCTL-INT-006
#[test]
fn publication_refuses_protected_files_whatever_the_review_says() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    let unprotected = CONFIG.replace("guarded/**", "nothing");
    let listed = "phase = 'verified', allowed_reason = 'I say so',
                  allowed_paths = '[\"guarded/a.txt\",\"workctl.toml\"]'";
    for (id, config, stored) in [
        ("T-1", CONFIG, "phase = 'verified'"),
        ("T-2", CONFIG, listed),
        // The candidate's own copy protects nothing, and that does not matter.
        ("T-3", unprotected.as_str(), "phase = 'verified'"),
        ("T-4", unprotected.as_str(), listed),
    ] {
        desk.add(id, "**", false)?;
        desk.submit(id, |tree| {
            write(&tree.join("workctl.toml"), config)?;
            write(&tree.join("guarded/a.txt"), "changed\n")
        })?;
        let review = desk.review(id, "rita", None)?;
        desk.sql(&format!(
            "UPDATE integration_leases SET {stored} WHERE task_id = '{id}'"
        ))?;
        let main = desk.main()?;
        let error = desk.refused_unchanged(
            review.command(&desk.repo, "publish"),
            &["`guarded/a.txt`", "--hotspot"],
        )?;
        ensure!(
            error.contains("`workctl.toml`") == (config != CONFIG),
            "{id}: {error}"
        );
        ensure!(desk.main()? == main, "{id} moved the target");
        ensure!(
            fs::read(desk.repo.join("guarded/a.txt"))? == b"guarded\n",
            "{id} changed the checkout of the target"
        );
        // A live review would keep the next task from being claimed.
        ok(review.command(&desk.repo, "release"))?;
    }
    Ok(())
}

/// Git shows a replacement object instead of the real commit, but publication lands the real one.
// @spec WCTL-INT-005
#[test]
fn a_replacement_object_cannot_hide_a_change() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| {
        write(&tree.join("docs/a.txt"), "new\n")?;
        write(&tree.join("stray.txt"), "not agreed\n")
    })?;
    let harmless = git(
        &desk.repo,
        &["commit-tree", "main^{tree}", "-p", "main", "-m", "harmless"],
    )?;
    git(&desk.repo, &["replace", "task/t-1", &harmless])?;
    ensure!(
        git(
            &desk.repo,
            &["diff-tree", "-r", "--name-only", "main", "task/t-1"]
        )?
        .is_empty(),
        "the replacement hides nothing"
    );
    let review = desk.review("T-1", "rita", None)?;
    desk.refused_unchanged(review.command(&tree, "verify"), &["`stray.txt`"])?;
    Ok(())
}

/// The rules come from the base of the review. A replacement for that commit could name none.
// @spec WCTL-INT-005, WCTL-CFG-003
#[test]
fn a_replacement_object_cannot_change_the_rules() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "**", false)?;
    let tree = desk.submit("T-1", |tree| {
        write(&tree.join("guarded/a.txt"), "changed\n")
    })?;
    git(&desk.repo, &["switch", "-qc", "weak"])?;
    let weak = CONFIG.replace("guarded/**", "nothing");
    write(&desk.repo.join("workctl.toml"), &weak)?;
    git(&desk.repo, &["commit", "-qam", "weak rules"])?;
    git(&desk.repo, &["switch", "-q", "main"])?;
    let weak = git(&desk.repo, &["commit-tree", "weak^{tree}", "-m", "weak"])?;
    git(&desk.repo, &["replace", "main", &weak])?;
    ensure!(
        git(&desk.repo, &["show", "main:workctl.toml"])?.contains("nothing"),
        "the replacement changes nothing"
    );
    let review = desk.review("T-1", "rita", None)?;
    desk.refused_unchanged(review.command(&tree, "verify"), &["`guarded/a.txt`"])?;
    Ok(())
}

/// A graft changes the parents that Git sees. A candidate without the newest work of the target would
/// look like its descendant, and the publication would drop that work.
// @spec WCTL-INT-001, WCTL-INT-003
#[test]
fn a_graft_cannot_make_a_candidate_contain_the_target() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    git(
        &desk.repo,
        &["commit", "-q", "--allow-empty", "-m", "newer work"],
    )?;
    let (main, source) = (desk.main()?, git(&desk.repo, &["rev-parse", "task/t-1"])?);
    let grafts = desk.repo.join(".git/info/grafts");
    write(&grafts, &format!("{source} {main}\n"))?;
    let contains = ["merge-base", "--is-ancestor", "main", "task/t-1"];
    ensure!(
        git(&desk.repo, &contains).is_ok(),
        "the graft changes nothing"
    );
    let claim = ["integrate", "claim", "T-1", "--agent", "rita"];
    refused(
        workctl(&desk.repo, &claim),
        &["candidate does not contain current main"],
    )?;
    ensure!(desk.main()? == main);
    Ok(())
}

/// A check runs the candidate's code, which must not act in the name of whoever started it.
// @spec WCTL-CHECK-001, WCTL-LOCK-001
#[test]
fn checks_and_builds_cannot_read_the_identities() -> Result<()> {
    // Git runs an alias with `!` in a shell, on every system.
    const SHOW: [&str; 4] = ["git", "-c", "alias.probe=!env", "probe"];
    let checks = format!("checks = [{SHOW:?}]\n");
    let desk = Desk::new(&format!(
        "schema_version = 1\nprofile = \"generic\"\n{checks}"
    ))?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let review = desk.review("T-1", "rita", None)?;
    let mut build = workctl(&tree, &["exec-build", "--"]);
    build.args(SHOW).env("WORKCTL_REVIEW", &review.identity);
    for mut command in [review.command(&tree, "verify"), build] {
        command
            .env("WORKCTL_CLAIM", "f1-secret")
            .env("WORKCTL_FROM_THE_TEST", "1");
        let shown = succeeded(&command.output()?, "show the environment")?;
        ensure!(shown.contains("WORKCTL_FROM_THE_TEST=1"), "{shown}");
        for secret in [
            "WORKCTL_CLAIM",
            "WORKCTL_REVIEW",
            "f1-secret",
            &review.identity,
        ] {
            ensure!(!shown.contains(secret), "a child reads `{secret}`");
        }
    }
    Ok(())
}

// @spec WCTL-NEXT-001, WCTL-NEXT-002, WCTL-NEXT-003
#[test]
fn next_walks_a_task_from_claim_through_publication() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.checkout("T-1");
    let next = |key: &str, identity: &str| -> Result<String> {
        let before = desk.ledger()?;
        let mut cmd = workctl(&tree, &["next"]);
        cmd.env(key, identity);
        let out = cmd.output()?;
        let text = String::from_utf8(out.stdout)?;
        ensure!(out.status.success() && out.stderr.is_empty());
        if let Some((_, secret)) = identity.split_once('-') {
            ensure!(!text.contains(secret));
        }
        ensure!(before == desk.ledger()?);
        Ok(text)
    };
    // Use the suggested argv, replacing only the blanks that a person must fill in.
    let run = |shown: &str, identity: &str| -> Result<String> {
        let line = shown
            .lines()
            .last()
            .context("command")?
            .trim()
            .strip_prefix("workctl ")
            .context("workctl command")?;
        let words: Vec<_> = line
            .split_ascii_whitespace()
            .map(|s| match s.trim_matches('"') {
                "<AGENT>" => "rita",
                "<SUMMARY>" => "finished",
                "<IDENTITY>" => identity,
                word => word,
            })
            .collect();
        ok(workctl(&tree, &words))
    };
    let claim = identity_in(
        &ok(workctl(&desk.repo, &["claim", "T-1", "--agent", "ada"]))?,
        "WORKCTL_CLAIM",
    )?;
    let mine = || next("WORKCTL_CLAIM", &claim);
    ensure!(mine()?.contains("Start work"));
    write(&tree.join("docs/a.txt"), "new\n")?;
    git(&tree, &["add", "docs/a.txt"])?;
    ensure!(mine()?.trim_end().ends_with("git commit"));
    git(&tree, &["commit", "-qm", "change"])?;
    let submit = mine()?;
    ensure!(submit.contains("1 commit that main lacks"));
    run(&submit, &claim)?;
    let open = || next("WORKCTL_REVIEW", "");
    let review = identity_in(&run(&open()?, "")?, "WORKCTL_REVIEW")?;
    let other = next("WORKCTL_REVIEW", "f1-badproof")?;
    ensure!(
        other.contains("rita")
            && other.contains("wait for the reviewer")
            && other.contains("WORKCTL_REVIEW")
            && !other.contains("integrate verify")
    );
    let reviewing = || next("WORKCTL_REVIEW", &review);
    let advice = reviewing()?;
    ensure!(
        advice.contains("Read the change") && advice.contains("git diff "),
        "{advice}"
    );
    desk.sql("UPDATE integration_leases SET phase='checking'")?;
    let checking = reviewing()?;
    ensure!(checking.contains("Wait for the checks") && checking.contains("integrate verify"));
    desk.sql("UPDATE integration_leases SET phase='claimed'")?;
    run(&reviewing()?, &review)?;
    run(&reviewing()?, &review)?;
    ensure!(open()?.contains("workctl ready"));
    Ok(())
}

// @spec WCTL-NEXT-002
#[test]
fn next_does_not_send_a_reviewer_back_to_a_stale_candidate() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |dir| write(&dir.join("docs/a.txt"), "edit\n"))?;
    let review = desk.review("T-1", "rita", None)?;
    ok(review.command(&tree, "verify"))?;
    git(
        &desk.repo,
        &["commit", "-qm", "another task", "--allow-empty"],
    )?;
    let before = desk.ledger()?;
    let mut cmd = workctl(&tree, &["next"]);
    cmd.args(["--review", &review.identity]);
    let advice = ok(cmd)?;
    ensure!(
        advice.contains("integrate release T-1")
            && advice.contains("fresh candidate")
            && !advice.contains("integrate publish"),
        "{advice}"
    );
    ensure!(before == desk.ledger()?);
    ok(review.command(&tree, "release"))?;
    Ok(())
}

// @spec WCTL-INT-001
#[test]
fn a_review_claim_names_what_it_pinned_and_the_next_command() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let (base, source) = (desk.main()?, git(&tree, &["rev-parse", "HEAD"])?);
    let claim = ["integrate", "claim", "T-1", "--agent", "rita"];
    let shown = ok(workctl(&desk.repo, &claim))?;
    for part in [
        format!("source:    {source} (task/t-1)"),
        format!("base:      {base} (main)"),
        format!("candidate: {source}"),
        "workctl integrate verify T-1 --agent rita".to_owned(),
    ] {
        ensure!(shown.contains(&part), "missing `{part}` in: {shown}");
    }
    Ok(())
}

// @spec WCTL-INT-001
#[test]
fn the_status_of_reviews_starts_with_what_is_open() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    let status = |id: &[&str]| {
        ok(workctl(
            &desk.repo,
            &[&["integrate", "status"], id].concat(),
        ))
    };
    ensure!(status(&[])? == "No integration reviews.\n");
    for id in ["T-1", "T-2", "T-3", "T-4"] {
        desk.add(id, &format!("{id}/**"), false)?;
    }
    for id in ["T-1", "T-2", "T-3"] {
        let file = format!("{id}/a.txt");
        desk.submit(id, |tree| write(&tree.join(file), "new\n"))?;
    }
    git(&desk.repo, &["merge", "-q", "--no-ff", "task/t-1"])?;
    let review = desk.review("T-1", "rita", Some("main"))?;
    ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
    refused(review.command(&desk.repo, "heartbeat"), &[])?;
    desk.review("T-3", "rita", Some("task/t-3"))
        .err()
        .context("the target has moved on")?;
    git(&desk.checkout("T-3"), &["merge", "-q", "--no-ff", "main"])?;
    let candidate = git(&desk.checkout("T-3"), &["rev-parse", "HEAD"])?;
    git(&desk.checkout("T-3"), &["reset", "-q", "--hard", "HEAD~1"])?;
    desk.review("T-3", "rita", Some(&candidate))?;

    let shown = status(&[])?;
    let order: Vec<&str> = shown.lines().filter_map(|line| line.get(..3)).collect();
    ensure!(order == ["T-3", "T-2", "T-1"], "{shown}");
    let open = status(&["T-3"])?;
    ensure!(
        open.lines().count() == 1 && open.contains("T-3 |"),
        "{open}"
    );
    ensure!(
        open.contains(" | ends=20") && open.contains("Z (in "),
        "{open}"
    );
    ensure!(status(&["T-1"])?.contains(" | ended=20"));

    // Nobody works on a review whose time is over, so the task waits like any other. A reopened one
    // does not even wait, and its review does not end in the future.
    desk.sql("UPDATE integration_leases SET expires_at = 1000 WHERE task_id = 'T-3'")?;
    desk.review("T-2", "rita", None).err().context("too old")?;
    let order = |shown: &str| -> Vec<String> {
        let ids = shown.lines().filter_map(|line| line.get(..3));
        ids.map(str::to_owned).collect()
    };
    let shown = status(&[])?;
    ensure!(order(&shown) == ["T-2", "T-3", "T-1"], "{shown}");
    ensure!(shown.contains("lease=expired") && shown.contains(" | ended=1970-01-01T00:16:40Z"));
    desk.review("T-3", "rita", Some(&candidate))?;
    ensure!(order(&status(&[])?) == ["T-3", "T-2", "T-1"]);
    ok(workctl(
        &desk.repo,
        &["reopen", "T-3", "--force", "--reason", "more to do"],
    ))?;
    let shown = status(&[])?;
    ensure!(order(&shown) == ["T-2", "T-1", "T-3"], "{shown}");
    let reopened = status(&["T-3"])?;
    ensure!(
        reopened.contains("lease=stale") && reopened.trim_end().ends_with(" | ended=-"),
        "{reopened}"
    );
    ensure!(status(&["T-4"])?.contains("No integration review of T-4, which is ready"));
    refused(
        workctl(&desk.repo, &["integrate", "status", "T-9"]),
        &["`T-9` not found"],
    )?;
    Ok(())
}

/// Whoever takes a task again has to know first why it came back.
// @spec WCTL-LEASE-003
#[test]
fn the_context_starts_with_the_reason_and_the_handoff() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let context = || ok(workctl(&desk.repo, &["context", "T-1"]));
    ensure!(!context()?.contains("reopened:"));
    ok(workctl(
        &desk.repo,
        &["reopen", "T-1", "--reason", "the title is wrong"],
    ))?;
    let shown = context()?;
    let top: Vec<&str> = shown.lines().skip(1).take(3).map(str::trim).collect();
    ensure!(
        top == [
            "state:         ready",
            "reopened:      the title is wrong",
            "summary:       done"
        ],
        "{shown}"
    );
    ensure!(ok(workctl(&desk.repo, &["show", "T-1"]))? == shown);

    // A new submission answers it.
    desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "newer\n"))?;
    ensure!(!context()?.contains("reopened:"));
    Ok(())
}

// @spec WCTL-INT-003, WCTL-INT-005, WCTL-INT-006
#[test]
fn an_override_is_recorded_and_covers_exactly_the_stored_paths() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| {
        write(&tree.join("docs/a.txt"), "new\n")?;
        write(&tree.join("one.txt"), "1\n")?;
        write(&tree.join("two.txt"), "2\n")
    })?;
    let review = desk.review("T-1", "rita", None)?;
    for reason in ["", "  "] {
        desk.refused_unchanged(review.allowing(&tree, reason), &["reason"])?;
    }
    ok(review.allowing(&tree, "agreed with bob"))?;
    let expected = json!({"reason": "agreed with bob", "paths": ["one.txt", "two.txt"]});
    for kind in ["integration_verify_started", "integration_verified"] {
        ensure!(desk.event(kind)?["out_of_scope"] == expected, "{kind}");
    }

    // The refusal leaves the receipt and the accepted paths alone.
    desk.refused_unchanged(review.command(&tree, "verify"), &["`one.txt`", "`two.txt`"])?;
    let main = desk.main()?;
    desk.sql("UPDATE integration_leases SET allowed_paths = '[\"one.txt\"]'")?;
    let error = desk.refused_unchanged(review.command(&desk.repo, "publish"), &["`two.txt`"])?;
    ensure!(!error.contains("`one.txt`"), "{error}");
    ensure!(desk.main()? == main && !desk.repo.join("one.txt").exists());
    desk.sql("UPDATE integration_leases SET allowed_paths = '[\"one.txt\",\"two.txt\"]'")?;
    ok(review.command(&desk.repo, "publish"))?;
    ensure!(desk.repo.join("two.txt").is_file());

    // An override that nothing needed leaves no trace.
    desk.add("T-2", "docs/**", false)?;
    let tree = desk.submit("T-2", |tree| write(&tree.join("docs/b.txt"), "b\n"))?;
    let review = desk.review("T-2", "rita", None)?;
    ok(review.allowing(&tree, "just in case"))?;
    ensure!(
        desk.event("integration_verified")?
            .get("out_of_scope")
            .is_none()
    );
    Ok(())
}

// @spec WCTL-INT-006
#[test]
fn a_new_review_starts_without_the_override_of_the_last_one() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("one.txt"), "1\n"))?;
    let first = desk.review("T-1", "rita", None)?;
    ok(first.allowing(&tree, "agreed"))?;
    ok(first.command(&tree, "release"))?;
    let second = desk.review("T-1", "sam", None)?;
    let left: i64 = desk.db()?.query_row(
        "SELECT COUNT(*) FROM integration_leases
         WHERE allowed_reason IS NOT NULL OR allowed_paths IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    ensure!(left == 0);
    desk.refused_unchanged(second.command(&tree, "verify"), &["`one.txt`"])?;
    Ok(())
}

// @spec WCTL-INT-005
#[test]
fn a_merge_candidate_is_judged_by_what_it_adds_to_the_target() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("docs/new.txt"), "new\n"))?;
    write(&desk.repo.join("guarded/a.txt"), "landed since\n")?;
    write(&desk.repo.join("elsewhere.txt"), "landed since\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "other work"])?;

    let merged = desk.root.join("merged");
    let path = merged.to_str().context("UTF-8 fixture")?;
    git(
        &desk.repo,
        &["worktree", "add", "-qb", "merged", path, "main"],
    )?;
    git(&merged, &["merge", "-q", "--no-ff", "task/t-1"])?;
    // Something that is in neither parent, as a careless conflict resolution would leave it.
    write(&merged.join("extra.txt"), "added while merging\n")?;
    git(&merged, &["add", "."])?;
    git(&merged, &["commit", "-q", "--amend", "--no-edit"])?;
    let review = desk.review("T-1", "rita", Some("merged"))?;
    let error = desk.refused_unchanged(review.command(&merged, "verify"), &["`extra.txt`"])?;
    ensure!(
        !error.contains("guarded") && !error.contains("elsewhere"),
        "{error}"
    );
    ok(review.command(&merged, "release"))?;

    git(&merged, &["rm", "-q", "extra.txt"])?;
    git(&merged, &["commit", "-q", "--amend", "--no-edit"])?;
    let review = desk.review("T-1", "rita", Some("merged"))?;
    ok(review.command(&merged, "verify"))?;
    ok(review.command(&desk.repo, "publish"))?;
    ensure!(desk.repo.join("docs/new.txt").is_file());
    Ok(())
}

// @spec WCTL-INT-005, WCTL-SCOPE-002
#[test]
fn unusual_paths_are_compared_and_listed_as_they_are() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    // No disk has to hold these names: the comparison reads commits only.
    let inside = [
        "two words.txt",
        " x",
        "x ",
        "b\\c",
        "line\nbreak",
        "\u{e9}t\u{e9}",
    ];
    let docs = desk.tree("", &inside, &[])?;
    let one = desk.tree("", &["a"], &[])?;
    let outside = ["docs\\a", "docs\nb", "\u{e9}.txt"];
    // Everything else stays, so that only these names are at issue.
    let kept: String = git(&desk.repo, &["ls-tree", "-z", "main"])?
        .split_inclusive('\0')
        .filter(|entry| !entry.ends_with("\tdocs\0"))
        .collect();
    let tree = desk.tree(
        &kept,
        &outside,
        &[("docs", &docs), (" docs", &one), ("docs ", &one)],
    )?;
    let candidate = git(
        &desk.repo,
        &["commit-tree", &tree, "-m", "odd", "-p", "task/t-1"],
    )?;

    let review = desk.review("T-1", "rita", Some(&candidate))?;
    let error = desk.refused_unchanged(
        review.command(&desk.repo, "verify"),
        &[
            "` docs/a`",
            "`docs /a`",
            "`docs\\a`",
            "`docs\nb`",
            "`\u{e9}.txt`",
        ],
    )?;
    ensure!(error.matches("out-of-scope file").count() == 5, "{error}");
    Ok(())
}

// @spec WCTL-INT-008
#[test]
fn only_the_printed_identity_proves_who_holds_a_review() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let old = desk.review("T-1", "rita", None)?;
    ok(old.command(&tree, "release"))?;
    let review = desk.review("T-1", "rita", None)?;
    let (fence, secret) = review.identity.split_once('-').context("identity")?;
    ensure!(fence == "r2" && secret.len() == 32, "{}", review.identity);
    ensure!(secret.bytes().all(|b| b.is_ascii_hexdigit()));

    // Everything that `integrate status` shows is not enough.
    for verb in ["heartbeat", "release", "verify", "publish"] {
        let copied = |identity: Option<&str>| {
            let mut command = workctl(&tree, &["integrate", verb, "T-1", "--agent", "rita"]);
            command.args(["--fence", "2"]);
            if let Some(identity) = identity {
                command.env("WORKCTL_REVIEW", identity);
            }
            command
        };
        desk.refused_unchanged(copied(None), &["--review", "WORKCTL_REVIEW"])?;
        for wrong in [old.identity.as_str(), "r2-", "nonsense", &secret[1..]] {
            desk.refused_unchanged(copied(Some(wrong)), &["does not belong"])?;
        }
        let mut fence = review.command(&tree, verb);
        fence.args(["--fence", "1"]);
        desk.refused_unchanged(fence, &["fence"])?;
        let someone = Review {
            agent: "sam",
            ..review.clone()
        };
        desk.refused_unchanged(someone.command(&tree, verb), &["`rita`", "`sam`"])?;
    }

    // The option works like the variable, and a matching fence is fine.
    let mut renew = workctl(&tree, &["integrate", "heartbeat", "T-1"]);
    renew.args(["--agent", "rita", "--fence", "2", "--review"]);
    renew.arg(&review.identity);
    ok(renew)?;
    ok(review.command(&tree, "verify"))?;
    ok(review.command(&desk.repo, "publish"))?;
    let before = desk.ledger()?;
    ok(review.command(&desk.repo, "publish"))?;
    ensure!(
        desk.ledger()? == before,
        "repeating a publication changed it"
    );

    for args in [
        &["integrate", "status"][..],
        &["context", "T-1"],
        &["timeline"],
        &["summary"],
        &["status"],
        &["doctor", "--json"],
        &["explain", "T-1", "--json"],
    ] {
        let shown = ok(workctl(&desk.repo, args))?;
        ensure!(!shown.contains(secret), "{args:?} shows the identity");
    }
    Ok(())
}

// @spec WCTL-INT-008, WCTL-OUT-002
#[test]
fn a_review_claim_that_cannot_print_its_identity_says_so() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let (reader, writer) = pipe()?;
    drop(reader);
    let out = workctl(
        &desk.repo,
        &["integrate", "claim", "T-1", "--agent", "rita"],
    )
    .stdout(Stdio::from(writer))
    .stderr(Stdio::piped())
    .spawn()?
    .wait_with_output()?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.code() == Some(1), "{out:?}");
    ensure!(
        error.contains("could not be printed") && error.contains("wait for the lease to expire"),
        "{error}"
    );
    ensure!(!error.contains("r1-"), "the identity leaked: {error}");
    // Following the advice works.
    desk.sql("UPDATE integration_leases SET expires_at = 1")?;
    desk.review("T-1", "rita", None)?;
    Ok(())
}

// @spec WCTL-INT-009
#[test]
fn a_review_of_an_older_version_can_only_be_released() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    // It has no identity at all, or the one of an earlier review that it replaced.
    for stored in ["NULL", "'r0-0123456789abcdef0123456789abcdef'"] {
        let review = desk.review("T-1", "rita", None)?;
        desk.sql(&format!(
            "UPDATE integration_leases SET review_token = {stored}, self_review = 1"
        ))?;
        let status = ok(workctl(&desk.repo, &["integrate", "status"]))?;
        ensure!(status.contains("self_review=-"), "{status}");
        for verb in ["heartbeat", "verify", "publish"] {
            let mut command = review.command(&tree, verb);
            let fence = review.identity[1..].split('-').next().context("fence")?;
            command.args(["--fence", fence]);
            desk.refused_unchanged(command, &["--fence", "expire"])?;
        }
        let without = workctl(&tree, &["integrate", "release", "T-1", "--agent", "rita"]);
        desk.refused_unchanged(without, &["--fence"])?;
        let release = |fence: &str| {
            let mut command = workctl(&tree, &["integrate", "release", "T-1"]);
            command.args(["--agent", "rita", "--fence", fence]);
            command
        };
        desk.refused_unchanged(release("9"), &["fence"])?;
        let fence = review.identity[1..].split('-').next().context("fence")?;
        ok(release(fence))?;
    }
    Ok(())
}

// @spec WCTL-INT-010
#[test]
fn a_reviewer_who_held_the_task_is_recorded_and_can_be_refused() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    for (agent, expected) in [("rita", false), ("ada", true)] {
        let review = desk.review("T-1", agent, None)?;
        let status = ok(workctl(&desk.repo, &["integrate", "status"]))?;
        let shown = if expected { "yes" } else { "no" };
        ensure!(status.contains(&format!("self_review={shown}")), "{status}");
        ok(review.command(&tree, "heartbeat"))?;
        ok(review.command(&tree, "verify"))?;
        ok(review.command(&tree, "release"))?;
        for kind in [
            "claimed",
            "heartbeat",
            "verify_started",
            "verified",
            "released",
        ] {
            let event = desk.event(&format!("integration_{kind}"))?;
            ensure!(event["self_review"] == expected, "{kind}: {event}");
        }
    }

    // The setting counts from the target branch, not from this task.
    write(
        &desk.repo.join("workctl.toml"),
        &format!("self_review = false\n{CONFIG}"),
    )?;
    git(&desk.repo, &["commit", "-qam", "review by others"])?;
    let candidate = desk.root.join("candidate");
    let path = candidate.to_str().context("UTF-8 fixture")?;
    git(
        &desk.repo,
        &["worktree", "add", "-qb", "candidate", path, "main"],
    )?;
    git(&candidate, &["merge", "-q", "--no-ff", "task/t-1"])?;
    let mut own = workctl(&desk.repo, &["integrate", "claim", "T-1", "--agent", "ada"]);
    own.args(["--candidate", "candidate"]);
    desk.refused_unchanged(own, &["self_review", "`ada`"])?;
    desk.review("T-1", "rita", Some("candidate"))?;
    Ok(())
}

// @spec WCTL-INT-010
#[test]
fn an_agent_who_took_the_task_over_reviews_its_own_work() -> Result<()> {
    for allowed in [true, false] {
        let desk = Desk::new(&format!("self_review = {allowed}\n{CONFIG}"))?;
        desk.add("T-1", "docs/**", false)?;
        ok(workctl(&desk.repo, &["claim", "T-1", "--agent", "ada"]))?;
        write(&desk.checkout("T-1").join("docs/a.txt"), "unfinished\n")?;
        desk.sql("UPDATE tasks SET lease_expires_at = 1")?;
        let shown = ok(workctl(&desk.repo, &["recover", "T-1", "--json"]))?;
        let inspection: Value = serde_json::from_str(&shown)?;
        let state = inspection["state_digest"].as_str().context("digest")?;
        let mut resume = workctl(&desk.repo, &["recover", "T-1", "--resume"]);
        resume.args(["--agent", "bob", "--fence", "1", "--state", state]);
        resume.args(["--reason", "ada stopped"]);
        let claim = identity_in(&ok(resume)?, "WORKCTL_CLAIM")?;
        desk.finish("T-1", "bob", &claim)?;

        if allowed {
            desk.review("T-1", "bob", None)?;
            let status = ok(workctl(&desk.repo, &["integrate", "status"]))?;
            ensure!(status.contains("self_review=yes"), "{status}");
            ensure!(desk.event("integration_claimed")?["self_review"] == true);
        } else {
            let own = workctl(&desk.repo, &["integrate", "claim", "T-1", "--agent", "bob"]);
            desk.refused_unchanged(own, &["self_review", "`bob`"])?;
            desk.review("T-1", "rita", None)?;
        }
    }
    Ok(())
}

// @spec WCTL-INT-011
#[test]
fn ignored_files_that_the_checks_can_see_are_counted_and_not_refused() -> Result<()> {
    let desk = Desk::new(&format!("disposable_files = [\"build/**\"]\n{CONFIG}"))?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    write(&tree.join("build/cache/output"), "disposable\n")?;
    let review = desk.review("T-1", "rita", None)?;
    let shown = ok(review.command(&tree, "verify"))?;
    ensure!(!shown.contains("ignored"), "{shown}");
    ensure!(desk.event("integration_verified")?["ignored_files"] == 0);

    write(&tree.join("secrets.local"), "only here\n")?;
    write(&tree.join("deep/down/more.local"), "only here\n")?;
    let shown = ok(review.command(&tree, "verify"))?;
    let note = shown.find("2 ignored file(s)").context("no note")?;
    let check = shown.find("Check 1 of 1").context("no check")?;
    ensure!(note < check, "{shown}");
    ensure!(desk.event("integration_verified")?["ignored_files"] == 2);
    Ok(())
}

// @spec WCTL-INT-002, WCTL-INT-003
#[test]
fn verification_names_its_checks_and_publication_says_where_the_target_is() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let review = desk.review("T-1", "rita", None)?;
    let shown = ok(review.command(&tree, "verify"))?;
    ensure!(
        shown.contains("Check 1 of 1: git config ran.check yes"),
        "{shown}"
    );
    let base = desk.main()?;
    let shown = ok(review.command(&desk.repo, "publish"))?;
    let tip = desk.main()?;
    ensure!(
        shown.contains(&format!("main is now at {tip}, fast-forward from {base}")),
        "{shown}"
    );
    let shown = ok(review.command(&desk.repo, "publish"))?;
    ensure!(
        shown.contains(&format!("main is at {tip} and already contained it")),
        "{shown}"
    );
    Ok(())
}

/// Submits a change that leaves the scope and touches a protected file, on an older target than
/// the one it lands on.
fn stray_submission(desk: &Desk, id: &str) -> Result<()> {
    let folder = id.to_lowercase();
    desk.add(id, &format!("{folder}/**"), false)?;
    desk.submit(id, |tree| {
        write(&tree.join(&folder).join("fine.txt"), "fine\n")?;
        write(&tree.join(format!("{folder}.txt")), "stray\n")?;
        write(&tree.join("guarded").join(&folder), "protected\n")
    })?;
    write(&desk.repo.join(format!("since-{folder}.txt")), "other\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "other work"])?;
    Ok(())
}

// @spec WCTL-INT-004, WCTL-INT-007
#[test]
fn mark_done_reports_what_a_manual_merge_brought_in() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    let expected = |folder: &str| {
        json!({
            "protected": [format!("guarded/{folder}")],
            "out_of_scope": [format!("guarded/{folder}"), format!("{folder}.txt")],
        })
    };
    let merge = |branch: &str| git(&desk.repo, &["merge", "-q", "--no-ff", branch]);

    // Merged without a review, and other merges followed.
    stray_submission(&desk, "T-1")?;
    merge("task/t-1")?;
    git(&desk.repo, &["switch", "-qc", "side", "HEAD~1"])?;
    write(&desk.repo.join("side.txt"), "side\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "side"])?;
    git(&desk.repo, &["switch", "-q", "main"])?;
    merge("side")?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
    ensure!(
        shown.contains("Marked T-1 as done")
            && shown.contains("`guarded/t-1`")
            && shown.contains("`t-1.txt`"),
        "{shown}"
    );
    ensure!(
        !shown.contains("since-") && !shown.contains("fine.txt"),
        "{shown}"
    );
    let done = desk.event("task_done")?;
    ensure!(done["violations"] == expected("t-1"), "{done}");
    ensure!(done["scope_check"] == "compared", "{done}");
    // Repeating it says nothing new.
    let before = desk.ledger()?;
    ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
    ensure!(desk.ledger()? == before);

    // A review was open, and the merge was a fast-forward, which leaves no other trace.
    desk.add("T-2", "t-2/**", false)?;
    desk.submit("T-2", |tree| {
        write(&tree.join("t-2.txt"), "stray\n")?;
        write(&tree.join("guarded/t-2"), "protected\n")
    })?;
    desk.review("T-2", "rita", None)?;
    git(&desk.repo, &["merge", "-q", "--ff-only", "task/t-2"])?;
    ok(workctl(&desk.repo, &["mark-done", "T-2"]))?;
    let done = desk.event("task_done")?;
    ensure!(done["violations"] == expected("t-2"), "{done}");

    // The review came after the merge, so its base already had the work.
    stray_submission(&desk, "T-3")?;
    merge("task/t-3")?;
    desk.review("T-3", "rita", Some("main"))?;
    ok(workctl(&desk.repo, &["mark-done", "T-3"]))?;
    let done = desk.event("task_done")?;
    ensure!(done["violations"] == expected("t-3"), "{done}");

    // The review was verified with an override, and somebody merged by hand instead of publishing.
    desk.add("T-4", "t-4/**", false)?;
    let tree = desk.submit("T-4", |tree| write(&tree.join("t-4.txt"), "stray\n"))?;
    let review = desk.review("T-4", "rita", None)?;
    ok(review.allowing(&tree, "agreed with bob"))?;
    git(&desk.repo, &["merge", "-q", "--ff-only", "task/t-4"])?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-4"]))?;
    ensure!(shown.contains("`t-4.txt`"), "{shown}");
    let published = desk.event("integration_published")?;
    ensure!(
        published["detail"] == "reconciled by mark-done",
        "{published}"
    );
    let done = desk.event("task_done")?;
    ensure!(done["scope_check"] == "compared", "{done}");
    ensure!(
        done["violations"] == json!({"protected": [], "out_of_scope": ["t-4.txt"]}),
        "{done}"
    );
    Ok(())
}

/// Each of these reviews started from a base that has nothing to do with the landing. A comparison
/// with it would blame the task for the work of others.
// @spec WCTL-INT-004, WCTL-INT-007
#[test]
fn mark_done_ignores_the_review_of_another_submission_or_target() -> Result<()> {
    for case in ["submission", "target"] {
        let desk = Desk::new(CONFIG)?;
        desk.add("T-1", "docs/**", false)?;
        git(&desk.repo, &["branch", "develop"])?;
        let landing = if case == "target" { "develop" } else { "main" };
        let others_land = || -> Result<()> {
            git(&desk.repo, &["switch", "-q", landing])?;
            write(&desk.repo.join("others.txt"), "others\n")?;
            git(&desk.repo, &["add", "."])?;
            git(&desk.repo, &["commit", "-qm", "others"])?;
            Ok(())
        };
        let edit = |tree: &Path| -> Result<()> {
            git(tree, &["merge", "-q", landing])?;
            write(&tree.join("docs/b.txt"), "mine\n")
        };
        if case == "target" {
            others_land()?;
            desk.submit("T-1", edit)?;
        } else {
            desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "first\n"))?;
        }
        let review = desk.review("T-1", "rita", None)?;
        ok(review.command(&desk.repo, "release"))?;
        if case == "target" {
            ok(workctl(&desk.repo, &["init", "--target", "develop"]))?;
        } else {
            ok(workctl(&desk.repo, &["reopen", "T-1", "--reason", "more"]))?;
            others_land()?;
            desk.submit("T-1", edit)?;
        }
        git(&desk.repo, &["merge", "-q", "--no-ff", "task/t-1"])?;
        let shown = ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
        ensure!(shown.trim() == "Marked T-1 as done", "{case}: {shown}");
        let done = desk.event("task_done")?;
        ensure!(
            done["scope_check"] == "compared"
                && done["violations"] == json!({"protected": [], "out_of_scope": []}),
            "{case}: {done}"
        );
    }
    Ok(())
}

// @spec WCTL-INT-007
#[test]
fn mark_done_uses_the_protected_files_from_before_the_landing() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "**", false)?;
    desk.submit("T-1", |tree| {
        write(
            &tree.join("workctl.toml"),
            &CONFIG.replace("guarded/**", "nothing"),
        )?;
        write(&tree.join("guarded/a.txt"), "changed\n")
    })?;
    git(&desk.repo, &["merge", "-q", "--no-ff", "task/t-1"])?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
    ensure!(shown.contains("`guarded/a.txt`"), "{shown}");
    let done = desk.event("task_done")?;
    ensure!(
        done["violations"]
            == json!({"protected": ["guarded/a.txt", "workctl.toml"], "out_of_scope": []}),
        "{done}"
    );
    Ok(())
}

// @spec WCTL-INT-007
#[test]
fn mark_done_says_when_there_is_nothing_to_compare_with() -> Result<()> {
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    desk.submit("T-1", |tree| write(&tree.join("stray.txt"), "stray\n"))?;
    git(&desk.repo, &["merge", "-q", "--ff-only", "task/t-1"])?;
    // A later merge did not bring the work in.
    git(&desk.repo, &["switch", "-qc", "side"])?;
    write(&desk.repo.join("side.txt"), "side\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "side"])?;
    git(&desk.repo, &["switch", "-q", "main"])?;
    git(&desk.repo, &["merge", "-q", "--no-ff", "side"])?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-1"]))?;
    ensure!(shown.contains("could not be compared"), "{shown}");
    let done = desk.event("task_done")?;
    ensure!(done["scope_check"] == "unknown", "{done}");
    ensure!(done.get("violations").is_none(), "{done}");

    // A merge commit exists, but the target was not its first parent.
    desk.add("T-3", "docs/**", false)?;
    let tree = desk.submit("T-3", |tree| write(&tree.join("third.txt"), "stray\n"))?;
    write(&desk.repo.join("since.txt"), "other\n")?;
    git(&desk.repo, &["add", "."])?;
    git(&desk.repo, &["commit", "-qm", "other work"])?;
    git(&tree, &["switch", "-q", "--detach"])?;
    git(&tree, &["merge", "-q", "--no-ff", "main"])?;
    let merge = git(&tree, &["rev-parse", "HEAD"])?;
    git(&desk.repo, &["merge", "-q", "--ff-only", &merge])?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-3"]))?;
    ensure!(
        shown.contains("neither a review nor a merge commit shows the target"),
        "{shown}"
    );
    ensure!(desk.event("task_done")?["scope_check"] == "unknown");

    // Work within the scope is reported as compared, without a message.
    desk.add("T-2", "docs/**", false)?;
    desk.submit("T-2", |tree| write(&tree.join("docs/b.txt"), "b\n"))?;
    git(&desk.repo, &["merge", "-q", "--no-ff", "task/t-2"])?;
    let shown = ok(workctl(&desk.repo, &["mark-done", "T-2"]))?;
    ensure!(shown.trim() == "Marked T-2 as done", "{shown}");
    let done = desk.event("task_done")?;
    ensure!(
        done["scope_check"] == "compared"
            && done["violations"] == json!({"protected": [], "out_of_scope": []}),
        "{done}"
    );
    Ok(())
}

/// A hook stops the publication for longer than the ledger used to wait.
// @spec WCTL-INT-012
#[test]
fn a_renewal_waits_for_a_slow_publication_and_succeeds() -> Result<()> {
    const HOOK_SECONDS: u64 = 8;
    let desk = Desk::new(CONFIG)?;
    desk.add("T-1", "docs/**", false)?;
    let tree = desk.submit("T-1", |tree| write(&tree.join("docs/a.txt"), "new\n"))?;
    let review = desk.review("T-1", "rita", None)?;
    ok(review.command(&tree, "verify"))?;
    desk.add("T-2", "other/**", false)?;
    let shown = ok(workctl(&desk.repo, &["claim", "T-2", "--agent", "bob"]))?;
    let claim = identity_in(&shown, "WORKCTL_CLAIM")?;

    let started = desk.root.join("started");
    let mark = started.to_string_lossy().replace('\\', "/");
    let hook = desk.repo.join(".git/hooks/reference-transaction");
    executable::write(
        &hook,
        format!(
            "#!/bin/sh\nif test \"$1\" = prepared && ! test -e '{mark}'; then\n  : > '{mark}'\n  sleep {HOOK_SECONDS}\nfi\n"
        ),
    )?;
    let publisher = review
        .command(&desk.repo, "publish")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(180);
    while !started.exists() {
        ensure!(Instant::now() < deadline, "the hook never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let asked = Instant::now();
    let mut renew = workctl(&desk.repo, &["heartbeat", "T-2", "--agent", "bob"]);
    renew.env("WORKCTL_CLAIM", claim);
    let renewed = ok(renew);
    let waited = asked.elapsed();
    succeeded(&publisher.wait_with_output()?, "publish")?;
    renewed?;
    ensure!(
        waited > Duration::from_secs(5),
        "the publication did not hold the lock: {waited:?}"
    );
    // The renewal could not slip in between the parts of the publication.
    let order: String = desk.db()?.query_row(
        "SELECT group_concat(event_type) FROM (SELECT event_type FROM events ORDER BY id DESC LIMIT 3)",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        order == "lease_heartbeat,task_done,integration_published",
        "{order}"
    );
    Ok(())
}
