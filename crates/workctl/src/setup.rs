//! First-time setup: the repository, its first commit, the ignore rule for lease files, the checks
//! and the commit hook.
//!
//! Nothing here stages, commits or edits a file that belongs to the user. A repository, the checks
//! and the hook are added only after someone said so, and the first commit is empty.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::checkout::{LEASE_FILE, OWN_FILES};
use crate::command;
use crate::config::{DEFAULT_TARGET, check_branch_name};
use crate::db::open_ledger;
use crate::git::{
    checked_git_output, git_common_dir, git_output, in_repository, repo_root, run_git,
    run_git_with_input, show_path,
};
use crate::guide;
use crate::hook;
use crate::lease::LeaseLock;
use crate::output::{complain, say};
use crate::prompt;
use crate::rules;
use crate::starter;

const FIRST_COMMIT_MESSAGE: &str = "Start repository\n\nAn empty commit made by `workctl init`, so that task branches have a starting point.\n";
/// Author of the first commit when Git does not know the user.
const FALLBACK_NAME: &str = "workctl";
const FALLBACK_EMAIL: &str = "workctl@localhost";

#[derive(Debug, clap::Args)]
pub struct InitArgs {
    /// Local branch that work is published to and whose `workctl.toml` is in force.
    /// Stays `main` until set.
    #[arg(long, value_name = "BRANCH")]
    target: Option<String>,
    /// Create a Git repository here if there is none. Without this, `init` asks, or stops when
    /// nobody can answer.
    #[arg(long, default_value_t = false)]
    create_repo: bool,
    /// Command that proves that the project works, such as "npm test". Every review runs it with your
    /// permissions. Repeat the option, or join commands with `&&`. Writes and commits `workctl.toml`.
    #[arg(long, value_name = "COMMAND")]
    check: Vec<String>,
    /// Install a `pre-commit` hook that checks commits in task checkouts and lets all others pass.
    #[arg(long, default_value_t = false)]
    hook: bool,
}

/// Runs `workctl init`.
// @spec WCTL-CFG-004, WCTL-SETUP-001, WCTL-SETUP-002, WCTL-SETUP-003, WCTL-SETUP-004
// @spec WCTL-SETUP-009, WCTL-SETUP-011, WCTL-HOOK-001, WCTL-HOOK-003
pub fn run(args: &InitArgs) -> Result<()> {
    let target = args.target.as_deref();
    // A mistake here must not leave half of a setup behind.
    let checks = (!args.check.is_empty())
        .then(|| starter::parse_all(&args.check))
        .transpose()
        .map_err(|why| anyhow::anyhow!("--check: {why}"))?;
    require_repository(target, args.create_repo)?;
    let common_dir = git_common_dir()?;
    let root = repo_root()?;
    let created = first_commit(&common_dir, &root, target)?;
    ignore_lease_files(&common_dir);
    let mut conn = open_ledger()?;
    say!(
        "Initialized workctl DB at {}",
        show_path(&common_dir.join("workctl.db"))
    )?;
    // A branch that was just created under another name is the only one there is to publish to.
    let only = created
        .as_deref()
        .filter(|branch| *branch != DEFAULT_TARGET);
    if let Some(branch) = target.or(only) {
        rules::set_target(&mut conn, &common_dir, &root, branch)?;
        say!("Target branch: {branch}")?;
    } else if rules::target_tip(&root, &rules::target(Some(&conn))?)?.is_none()
        && let Some(branch) = choose_target(&root)?
    {
        rules::set_target(&mut conn, &common_dir, &root, &branch)?;
        say!("Target branch: {branch}")?;
    }
    starter::run(&mut conn, &common_dir, &root, checks)?;
    if args.hook {
        hook::install(&common_dir, &root)?;
    } else {
        hook::offer(&common_dir, &root)?;
    }
    say!("Tell each agent that works here: run `workctl guide` and follow it.")
}

/// Makes sure that the current directory is in a repository, and creates one if the user agrees.
// @spec WCTL-SETUP-001
fn require_repository(target: Option<&str>, create: bool) -> Result<()> {
    if in_repository()? {
        return if create { require_top() } else { Ok(()) };
    }
    let branch = target.unwrap_or(DEFAULT_TARGET);
    check_branch_name(branch).map_err(|why| anyhow::anyhow!("--target {why}"))?;
    let here = std::env::current_dir().context("the current directory cannot be read")?;
    let shown = show_path(&here);
    if !create {
        ensure!(
            prompt::attended(),
            "`{shown}` is not in a Git repository. Ask the user whether to create one there; if they agree, run `workctl init --create-repo`"
        );
        let question = format!("`{shown}` is not in a Git repository. Create one there? [y/N]");
        ensure!(
            prompt::agrees(prompt::ask(&question)?.as_deref(), false),
            "no repository was created"
        );
    }
    let first = format!("--initial-branch={branch}");
    run_git(Some(&here), &["init", "--quiet", &first])?;
    say!("Created a Git repository in {shown}")?;
    Ok(())
}

/// Refuses to set up a surrounding repository for someone who asked for a new one here.
// @spec WCTL-SETUP-008
fn require_top() -> Result<()> {
    // Empty at the top. Git resolves links and letter case itself.
    let below = run_git(None, &["rev-parse", "--show-prefix"])?;
    ensure!(
        below.is_empty(),
        "this folder is inside the Git repository `{}`, so no repository was created; `workctl init` without --create-repo sets up that one",
        show_path(&repo_root()?)
    );
    Ok(())
}

/// Returns `true` if neither HEAD nor any branch, tag or remote branch has a commit.
///
/// `--all` alone also reads the HEAD of every other checkout and fails if one names no commit. Git
/// leaves it like that for a moment while it creates a checkout, and a damaged one stays like that.
/// Neither says anything about this question, so it must not stop somebody else.
// @spec WCTL-SETUP-002, WCTL-LEASE-008
fn has_no_commits(root: &Path) -> Result<bool> {
    let args = ["rev-list", "--max-count=1", "--single-worktree", "--all"];
    Ok(run_git(Some(root), &args)?.is_empty())
}

/// Gives a repository without any commit an empty first one, and returns the branch it is on.
///
/// It is made from the empty tree, so staged and untracked files stay exactly as they are. The hooks
/// of `git commit` do not run. A `reference-transaction` hook does, as for every new branch.
// @spec WCTL-SETUP-002
fn first_commit(common_dir: &Path, root: &Path, target: Option<&str>) -> Result<Option<String>> {
    // Two agents can start at the same moment.
    let _lock = LeaseLock::acquire(common_dir)?;
    if !has_no_commits(root)? {
        return Ok(None);
    }
    let current = run_git(Some(root), &["symbolic-ref", "--short", "HEAD"])?;
    let branch = target.unwrap_or(&current);
    check_branch_name(branch).map_err(|why| {
        anyhow::anyhow!("the first commit cannot go on the branch `{branch}`: {why}")
    })?;

    let tree = run_git_with_input(root, &["hash-object", "-w", "-t", "tree", "--stdin"], b"")?;
    let (commit, known) = commit_tree(root, &tree, None, FIRST_COMMIT_MESSAGE)?;

    let full = format!("refs/heads/{branch}");
    if branch != current {
        run_git(Some(root), &["symbolic-ref", "HEAD", &full])?;
    }
    // The empty old value makes Git refuse if the branch appeared in the meantime.
    run_git(Some(root), &["update-ref", &full, &commit, ""])?;

    say!("Created an empty first commit on `{branch}`")?;
    if !run_git(Some(root), &["status", "--porcelain"])?.is_empty() {
        complain!(
            "note: the files already here are not committed. Agents start from the last commit on `{branch}`, so commit what they need before you add tasks"
        );
    }
    if !known {
        complain!(
            "note: Git does not know your name and email. Agents need them to commit: set `git config user.name` and `git config user.email`"
        );
    }
    Ok(Some(branch.to_owned()))
}

/// Makes a commit without `git commit`, so that nothing staged is swept in and no hook runs. Returns
/// it, and whether Git knows the user. If not, workctl is the author.
// @spec WCTL-SETUP-002, WCTL-SETUP-009
pub fn commit_tree(
    root: &Path,
    tree: &str,
    parent: Option<&str>,
    message: &str,
) -> Result<(String, bool)> {
    let known = git_output(Some(root), &["var", "GIT_AUTHOR_IDENT"])?
        .status
        .success()
        && git_output(Some(root), &["var", "GIT_COMMITTER_IDENT"])?
            .status
            .success();
    let mut args = vec!["commit-tree", tree, "-m", message];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let mut git = command::at(Some(root), "git");
    git.args(&args);
    if !known {
        for role in ["AUTHOR", "COMMITTER"] {
            git.env(format!("GIT_{role}_NAME"), FALLBACK_NAME);
            git.env(format!("GIT_{role}_EMAIL"), FALLBACK_EMAIL);
        }
    }
    let output = git.output().context("failed to execute git commit-tree")?;
    Ok((checked_git_output(&output, &args)?, known))
}

/// Asks whether the current branch is the one to publish to, if there is no `main`. Without an answer
/// it points that out, before a claim or review runs into it.
// @spec WCTL-SETUP-004
fn choose_target(root: &Path) -> Result<Option<String>> {
    // Empty when HEAD is detached. A branch without commits cannot be a target.
    let current = run_git(Some(root), &["branch", "--show-current"])?;
    let full = format!("refs/heads/{current}");
    let usable = check_branch_name(&current).is_ok()
        && git_output(Some(root), &["rev-parse", "--verify", "--quiet", &full])?
            .status
            .success();
    if usable && prompt::attended() {
        let question = format!(
            "\nThere is no branch `{DEFAULT_TARGET}` here. Publish finished work to `{current}`? [Y/n]"
        );
        if prompt::agrees(prompt::ask(&question)?.as_deref(), true) {
            return Ok(Some(current));
        }
    }
    let suggestion = guide::command_word(&current)
        .filter(|_| usable)
        .unwrap_or("<BRANCH>");
    complain!(
        "note: there is no local branch `{DEFAULT_TARGET}` to publish to. Choose another with `workctl init --target {suggestion}`"
    );
    Ok(None)
}

/// Refuses a claim that has nothing to start from.
// @spec WCTL-SETUP-002
pub fn require_commit(root: &Path) -> Result<()> {
    if has_no_commits(root)? {
        bail!(
            "this repository has no commits, so there is nothing to start a task from; `workctl init` creates an empty first one"
        );
    }
    Ok(())
}

/// Hides lease files from Git in every checkout of this clone, without touching a tracked file.
///
/// A failure is reported but does not stop the command: a visible lease file is an inconvenience,
/// and workctl never counts it as work.
// @spec WCTL-SETUP-003
pub fn ignore_lease_files(common_dir: &Path) {
    if let Err(error) = add_ignore_rules(common_dir) {
        complain!("note: `{LEASE_FILE}` could not be ignored, so do not commit it: {error:#}");
    }
}

fn add_ignore_rules(common_dir: &Path) -> Result<()> {
    let path = common_dir.join("info").join("exclude");
    let current = match fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", show_path(&path)));
        }
    };
    let missing: Vec<String> = OWN_FILES
        .iter()
        .map(|name| format!("/{name}"))
        .filter(|rule| !current.lines().any(|line| line.trim_end() == rule))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    if !current.is_empty() && !current.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# Written by workctl. Every task checkout has its own lease file.\n");
    for rule in missing {
        text.push_str(&rule);
        text.push('\n');
    }
    fs::create_dir_all(common_dir.join("info"))?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .with_context(|| format!("failed to write {}", show_path(&path)))
}
