//! What `init` does for someone who starts from nothing, and what it leaves alone.

#[path = "../src/command.rs"]
mod command;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

/// An empty directory inside a disposable one, with Git settings of its own.
struct Place {
    root: PathBuf,
    dir: PathBuf,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Place {
    fn new(identity: bool) -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root =
            std::env::temp_dir().join(format!("workctl setup {}-{stamp}", std::process::id()));
        let place = Self {
            dir: root.join("shop"),
            root,
        };
        fs::create_dir(&place.root)?;
        fs::create_dir(&place.dir)?;
        let user = if identity {
            "[user]\n\tname = Setup test\n\temail = setup@example.invalid\n"
        } else {
            "[user]\n\tuseConfigOnly = true\n"
        };
        fs::write(place.root.join("gitconfig"), user)?;
        Ok(place)
    }

    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<Output> {
        let mut command = command::at(Some(dir), program);
        for name in ["AUTHOR", "COMMITTER"] {
            command.env_remove(format!("GIT_{name}_NAME"));
            command.env_remove(format!("GIT_{name}_EMAIL"));
        }
        Ok(command
            .args(args)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // A repository around the temporary directory must not be found.
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("EMAIL")
            .env_remove("WORKCTL_CLAIM")
            .output()?)
    }

    /// Runs workctl and returns both of its outputs.
    fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(&self.dir, WORKCTL, args)?;
        let shown = text(&out.stdout) + &text(&out.stderr);
        ensure!(out.status.success(), "{args:?}: {shown}");
        Ok(shown)
    }

    fn refused(&self, args: &[&str], part: &str) -> Result<()> {
        let out = self.run(&self.dir, WORKCTL, args)?;
        let error = text(&out.stderr);
        ensure!(
            out.status.code() == Some(1) && error.contains(part),
            "{args:?} should be refused with `{part}`: {error}"
        );
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.git_in(&self.dir, args)
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.run(dir, "git", args)?;
        ensure!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        Ok(text(&out.stdout).trim().to_owned())
    }

    fn add_and_claim(&self) -> Result<PathBuf> {
        let add = [
            "add",
            "APP-1",
            "--segment",
            "a",
            "--title",
            "T",
            "--scope",
            "**",
        ];
        self.ok(&add)?;
        self.ok(&["claim", "APP-1", "--agent", "ada"])?;
        Ok(self.root.join("wt-app-1"))
    }
}

// @spec WCTL-SETUP-001
#[test]
fn a_repository_is_never_created_without_consent() -> Result<()> {
    let place = Place::new(true)?;
    // Tests have no terminal, like most agents, so there is nobody to ask.
    place.refused(&["init"], "Ask the user whether to create one")?;
    place.refused(&["status"], "`workctl init` can set one up")?;
    ensure!(fs::read_dir(&place.dir)?.next().is_none());

    place.refused(&["init", "--create-repo", "--target", "task/x"], "--target")?;
    ensure!(fs::read_dir(&place.dir)?.next().is_none());

    // A checkout whose repository is gone is a problem to look at, not a place for a new one.
    fs::write(place.dir.join(".git"), "gitdir: ./gone\n")?;
    place.refused(&["init", "--create-repo"], "not a git repository")?;
    ensure!(fs::read_to_string(place.dir.join(".git"))? == "gitdir: ./gone\n");
    Ok(())
}

// @spec WCTL-SETUP-001, WCTL-SETUP-002, WCTL-SETUP-003
#[test]
fn an_empty_directory_is_ready_for_a_claim_after_one_command() -> Result<()> {
    let place = Place::new(true)?;
    place.ok(&["init", "--create-repo"])?;
    ensure!(place.git(&["log", "--format=%an %s"])? == "Setup test Start repository");
    ensure!(place.git(&["symbolic-ref", "HEAD"])? == "refs/heads/main");

    let tree = place.add_and_claim()?;
    ensure!(tree.join(".worktree-lease.json").is_file());
    fs::write(tree.join("a.txt"), "a\n")?;
    place.git_in(&tree, &["add", "."])?;
    let staged = place.git_in(&tree, &["diff", "--cached", "--name-only"])?;
    ensure!(staged == "a.txt", "{staged}");
    ensure!(place.git(&["status", "--porcelain"])?.is_empty());

    let commits = place.git(&["rev-parse", "HEAD"])?;
    let exclude = fs::read(place.dir.join(".git/info/exclude"))?;
    place.ok(&["init", "--create-repo"])?;
    ensure!(place.git(&["rev-parse", "HEAD"])? == commits);
    ensure!(fs::read(place.dir.join(".git/info/exclude"))? == exclude);
    Ok(())
}

// @spec WCTL-SETUP-002
#[test]
fn the_first_commit_takes_nothing_that_is_already_there() -> Result<()> {
    let place = Place::new(false)?;
    place.git(&["init", "-q", "-b", "trunk"])?;
    fs::write(place.dir.join("staged.txt"), "staged\n")?;
    fs::write(place.dir.join(".env"), "SECRET=1\n")?;
    place.git(&["add", "staged.txt"])?;
    let before = place.git(&["status", "--porcelain"])?;

    place.refused(&["claim", "APP-1", "--agent", "ada"], "no commits")?;
    let shown = place.ok(&["init"])?;
    for part in [
        "first commit on `trunk`",
        "Target branch: trunk",
        "are not committed",
        "does not know your name",
    ] {
        ensure!(shown.contains(part), "`{part}` missing: {shown}");
    }
    ensure!(place.git(&["ls-tree", "-r", "HEAD"])?.is_empty());
    ensure!(place.git(&["status", "--porcelain"])? == before);
    ensure!(place.git(&["log", "--format=%an <%ae>"])? == "workctl <workctl@localhost>");
    place.add_and_claim()?;
    Ok(())
}

// @spec WCTL-SETUP-002, WCTL-SETUP-004
#[test]
fn a_repository_with_commits_gets_no_new_ones() -> Result<()> {
    let place = Place::new(true)?;
    place.git(&["init", "-q", "-b", "trunk"])?;
    place.git(&["commit", "-q", "--allow-empty", "-m", "base"])?;
    let head = place.git(&["rev-parse", "HEAD"])?;
    let shown = place.ok(&["init"])?;
    ensure!(shown.contains("workctl init --target trunk"), "{shown}");
    // An orphan branch has no commits, but the repository does.
    place.git(&["symbolic-ref", "HEAD", "refs/heads/fresh"])?;
    place.ok(&["init"])?;
    ensure!(place.git(&["rev-list", "--all"])? == head);
    ensure!(place.git(&["symbolic-ref", "HEAD"])? == "refs/heads/fresh");
    Ok(())
}

// @spec WCTL-SETUP-003
#[test]
fn ignore_rules_are_added_to_what_is_there_and_reach_older_clones() -> Result<()> {
    let place = Place::new(true)?;
    place.ok(&["init", "--create-repo"])?;
    let exclude = place.dir.join(".git/info/exclude");
    // A clone that an older version set up, with rules of its own and no final newline.
    fs::write(&exclude, "*.local")?;
    let tree = place.add_and_claim()?;
    let rules = fs::read_to_string(&exclude)?;
    ensure!(rules.starts_with("*.local\n"), "{rules}");
    ensure!(place.git_in(&tree, &["status", "--porcelain"])?.is_empty());
    ensure!(!place.dir.join(".gitignore").exists());
    Ok(())
}
