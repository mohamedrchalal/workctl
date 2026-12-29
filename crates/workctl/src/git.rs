//! Minimal Git, filesystem, and process helpers isolated to `workctl`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::command;

/// Pauses in milliseconds before another try, if Git may have met a checkout that somebody is just
/// creating. A failure that lasts is reported after two thirds of a second, plus the time of the
/// attempts.
const PAUSES: [u64; 6] = [10, 20, 40, 80, 160, 320];

/// The Git directory and the checkout that this process works in. Nothing here changes the current
/// directory or the environment, so the first answer stays true for as long as the process lives. A
/// failure is never kept, because `init` creates the repository after it found none.
static COMMON_DIR: OnceLock<PathBuf> = OnceLock::new();
static ROOT: OnceLock<PathBuf> = OnceLock::new();

/// No attempt begins later than this after the first one. Git stops at the notes of another checkout
/// before it does anything slow, so all attempts fit, also on a busy computer. A failure that takes
/// long has another reason, such as a filter that cannot reach its server, and repeating it would hold
/// up every other claim.
const LAST_TRY: Duration = Duration::from_secs(2);

/// Runs Git and preserves its exit status for commands with meaningful nonzero codes.
pub fn git_output(cwd: Option<&Path>, args: &[&str]) -> Result<Output> {
    command::at(cwd, "git")
        .args(args)
        .output()
        .with_context(|| format!("failed to execute git {}", args.join(" ")))
}

/// Returns trimmed stdout on success and preserves Git's diagnostic on failure.
pub fn checked_git_output(output: &Output, args: &[&str]) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            output.status.code(),
            stderr.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Returns the output of an inspection only if Git could inspect everything.
///
/// Git skips a folder that it cannot open, prints a warning and still succeeds. Any message
/// therefore means that the answer may be incomplete, whatever language it is in. Trace output that
/// the user asked for would look the same, so it is turned off here.
// @spec WCTL-REC-004
pub fn complete_git_output(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = command::at(Some(root), "git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_TRACE") {
            command.env_remove(name);
        }
    }
    let output = command
        .args(args)
        .output()
        .with_context(|| format!("failed to execute git {}", args.join(" ")))?;
    checked_git_output(&output, args)?;
    let warning = String::from_utf8_lossy(&output.stderr);
    if !warning.trim().is_empty() {
        bail!(
            "Git could not inspect everything, so unfinished or local work may be hidden: {}",
            warning.trim()
        );
    }
    Ok(output.stdout)
}

/// Runs `git` with `args` and returns stdout exactly as it is.
pub fn git_bytes(cwd: Option<&Path>, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_output(cwd, args)?;
    checked_git_output(&output, args)?;
    Ok(output.stdout)
}

/// Returns the object ID that Git finds for a revision, or `None` if there is no such revision.
pub fn find_revision(cwd: &Path, revision: &str) -> Result<Option<String>> {
    let args = ["rev-parse", "--verify", "--quiet", revision];
    let output = git_output(Some(cwd), &args)?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    checked_git_output(&output, &args).map(Some)
}

/// Runs `git` with `args` and returns trimmed stdout.
pub fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<String> {
    checked_git_output(&git_output(cwd, args)?, args)
}

/// Repeats `attempt` with short pauses until it succeeds, as long as `harmless` says that a failure
/// left nothing behind. Slow failures are not repeated beyond [`LAST_TRY`].
pub fn try_again<T>(
    mut attempt: impl FnMut() -> Result<T>,
    harmless: impl Fn() -> bool,
) -> Result<T> {
    let begin = Instant::now();
    for pause in PAUSES.map(Duration::from_millis) {
        match attempt() {
            Err(_) if begin.elapsed() + pause < LAST_TRY && harmless() => std::thread::sleep(pause),
            result => return result,
        }
    }
    attempt()
}

/// Supplies a batch of commands to Git's stdin and returns its final status.
pub fn run_git_input(root: &Path, args: &[&str], input: &[u8]) -> Result<()> {
    let mut child = command::at(Some(root), "git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .context("missing Git stdin")?
        .write_all(input);
    checked_git_output(&child.wait_with_output()?, args)?;
    sent.context("writing Git transaction")
}

/// Returns the object ID that Git gives to `bytes`, without storing them.
pub fn hash_bytes(root: &Path, bytes: &[u8]) -> Result<String> {
    run_git_with_input(root, &["hash-object", "--stdin"], bytes)
}

/// Runs `git` with `input` on its stdin and returns trimmed stdout.
pub fn run_git_with_input(root: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let mut child = command::at(Some(root), "git")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to execute git {}", args.join(" ")))?;
    child
        .stdin
        .take()
        .context("missing Git stdin")?
        .write_all(input)?;
    checked_git_output(&child.wait_with_output()?, args)
}

/// Returns `false` only when Git says that no repository contains the current directory.
pub fn in_repository() -> Result<bool> {
    Ok(find_common_dir()?.is_some())
}

/// Returns the absolute `<git-common-dir>` shared across all worktrees.
pub fn git_common_dir() -> Result<PathBuf> {
    find_common_dir()?
        .context("this directory is not in a Git repository; `workctl init` can set one up")
}

/// Asks Git for the shared directory, or returns `None` if it says that no repository contains the
/// current directory. A broken or untrusted repository is an error, so nobody is offered a new one in
/// its place.
// @spec WCTL-SETUP-001, WCTL-GIT-001
fn find_common_dir() -> Result<Option<PathBuf>> {
    if let Some(known) = COMMON_DIR.get() {
        return Ok(Some(known.clone()));
    }
    let output = command::at(None, "git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        // The message is compared, so it must not be translated.
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .output()
        .context("failed to execute git; is it installed and on your PATH?")?;
    if String::from_utf8_lossy(&output.stderr).contains("not a git repository (or any") {
        return Ok(None);
    }
    let found = checked_git_output(&output, &["rev-parse", "--git-common-dir"])?;
    let known = COMMON_DIR.get_or_init(|| PathBuf::from(found));
    Ok(Some(known.clone()))
}

/// Returns the current worktree root directory.
// @spec WCTL-GIT-001
pub fn repo_root() -> Result<PathBuf> {
    if let Some(known) = ROOT.get() {
        return Ok(known.clone());
    }
    let found = run_git(None, &["rev-parse", "--show-toplevel"])?;
    Ok(ROOT.get_or_init(|| PathBuf::from(found)).clone())
}

/// Returns the current Git branch name (`HEAD` when detached).
pub fn current_branch() -> Result<String> {
    run_git(None, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// Formats a path for a message, with `/` between folders. Git writes them like that on Windows too,
/// and a name that is added there gets a `\`, so one path would show both. Elsewhere, `\` can be part
/// of a name.
// @spec WCTL-OUT-003
pub fn show_path(path: &Path) -> String {
    let shown = path.to_string_lossy();
    if cfg!(windows) {
        shown.replace('\\', "/")
    } else {
        shown.into_owned()
    }
}

/// Lists staged file paths, exactly as Git reports them. A scope is compared with the literal path.
/// Renames are reported as a removal plus an addition, and every change type counts.
// @spec WCTL-SCOPE-002, WCTL-SCOPE-003
pub fn staged_files() -> Result<Vec<String>> {
    list_staged(&[])
}

/// Lists the paths whose staged version differs from `commit`.
// @spec WCTL-SCOPE-002
pub fn staged_against(commit: &str) -> Result<Vec<String>> {
    list_staged(&[commit, "--"])
}

/// Returns the commit that a merge in progress brings in. Git can merge several at once. Then no
/// single one says what the result should be, so there is no answer.
// @spec WCTL-SCOPE-002
pub fn merge_head() -> Result<Option<String>> {
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "MERGE_HEAD",
    ];
    let heads = match fs::read_to_string(run_git(None, &args)?) {
        Ok(heads) => heads,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("the merge in progress cannot be read"),
    };
    let mut heads = heads.split_whitespace();
    let only = heads.next().map(str::to_owned);
    Ok(only.filter(|_| heads.next().is_none()))
}

/// Settings of the repository can hide submodules or everything outside the current folder, so both
/// are asked for.
fn list_staged(against: &[&str]) -> Result<Vec<String>> {
    let mut args = vec![
        "diff",
        "--cached",
        "--name-only",
        "--no-renames",
        "--no-ext-diff",
        "--no-relative",
        "--ignore-submodules=none",
        "-z",
    ];
    args.extend_from_slice(against);
    git_bytes(None, &args)?
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::str::from_utf8(path)
                .context("a changed path is not valid UTF-8 and cannot be matched to a scope")
                .map(str::to_owned)
        })
        .collect()
}

/// Creates a Git worktree on `branch`, which starts at `base` if it does not exist yet. The caller
/// has verified that nothing is there.
///
/// Git reads its notes about the other checkouts first and can stop there, as in
/// [`crate::worktrees::list_worktrees`]. No claim is creating one now, but a person can.
// @spec WCTL-LEASE-008
pub fn provision_worktree(
    repo_root: &Path,
    branch: &str,
    base: &str,
    worktree_path: &Path,
) -> Result<()> {
    let wt_str = worktree_path
        .to_str()
        .context("worktree path is not valid UTF-8")?;
    let branch_ref = format!("refs/heads/{branch}");
    let create = || {
        // An attempt that stopped may have made the branch already.
        let find = ["rev-parse", "--verify", &branch_ref];
        if run_git(Some(repo_root), &find).is_ok() {
            run_git(Some(repo_root), &["worktree", "add", wt_str, branch])
        } else {
            let args = ["worktree", "add", "-b", branch, wt_str, base];
            run_git(Some(repo_root), &args)
        }
    };
    let nothing_there = || {
        fs::symlink_metadata(worktree_path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
    };
    try_again(create, nothing_there).map(drop)
}

/// Lets the system start a file that workctl wrote. Windows has no such permission.
#[cfg(unix)]
pub fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "keeps one signature for all systems"
)]
pub const fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Reads a UTF-8 file from disk.
pub fn read_text_file(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("failed to read {}", show_path(path)))
}

/// Writes a UTF-8 test fixture, creating parent directories as needed.
#[cfg(test)]
pub fn write_text_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

/// Runs `test` with a new folder of its own and deletes the folder afterwards.
#[cfg(test)]
pub fn in_temp_dir(name: &str, test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let stamp = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
    let base = std::env::temp_dir().join(format!("workctl-{name}-{}-{stamp}", std::process::id()));
    fs::create_dir(&base)?;
    let result = test(&base);
    fs::remove_dir_all(&base)?;
    result
}

/// Makes a repository with one commit in `base`.
#[cfg(test)]
pub fn make_repo(base: &Path) -> Result<PathBuf> {
    let repo = base.join("repo");
    write_text_file(&repo.join("a.txt"), "base")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "t"],
        &["config", "user.email", "t@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "-qm", "base"],
    ] {
        run_git(Some(&repo), args)?;
    }
    Ok(repo)
}

/// Runs a visible child process in an optional worktree with explicit environment overrides.
pub fn spawn_inherited_with_env(
    cwd: Option<&Path>,
    program: &str,
    args: &[String],
    envs: &[(&str, &OsStr)],
) -> Result<ExitStatus> {
    let mut cmd = command::at(cwd, program);
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.status()
        .with_context(|| format!("failed to launch `{program}`"))
}

/// Recursively collects files under `root` whose filename ends with `suffix`, sorted deterministically.
pub fn collect_files_with_suffix(root: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    let mut found = BTreeSet::new();
    if root.exists() {
        walk_dir(root, suffix, &mut found)?;
    }
    Ok(found.into_iter().collect())
}

fn walk_dir(dir: &Path, suffix: &str, found: &mut BTreeSet<PathBuf>) -> Result<()> {
    let entries =
        fs::read_dir(dir).with_context(|| format!("failed to read directory {}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if path.is_dir() {
            if name == ".git" || name == "target" {
                continue;
            }
            walk_dir(&path, suffix, found)?;
        } else if name.ends_with(suffix) {
            found.insert(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Git leaves a note about a new checkout empty for a moment, and then every other
    /// `git worktree add` stops.
    // @spec WCTL-LEASE-008
    #[test]
    fn a_checkout_that_somebody_else_begins_does_not_stop_a_new_one() -> Result<()> {
        in_temp_dir("add", create_beside_an_unfinished_one)
    }

    fn create_beside_an_unfinished_one(base: &Path) -> Result<()> {
        let repo = make_repo(base)?;
        run_git(
            Some(&repo),
            &["worktree", "add", "-q", "--detach", "../other"],
        )?;
        let note = repo.join(".git/worktrees/other/commondir");
        let complete = read_text_file(&note)?;
        write_text_file(&note, "")?;
        let add = ["worktree", "add", "-q", "--detach", "../third"];
        assert!(run_git(Some(&repo), &add).is_err(), "Git does not mind");

        let place = base.join("wt-t-1");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                write_text_file(&note, &complete)
            });
            provision_worktree(&repo, "task/t-1", "main", &place)
        })?;
        assert_eq!(read_text_file(&place.join("a.txt"))?, "base");
        Ok(())
    }

    /// The claim holds the lease lock meanwhile, so a filter that waits for its server and then fails
    /// must not run again and again.
    // @spec WCTL-LEASE-008
    #[test]
    fn a_slow_failure_of_git_is_not_repeated() -> Result<()> {
        in_temp_dir("slow", |base| {
            let repo = make_repo(base)?;
            write_text_file(&repo.join(".gitattributes"), "a.txt filter=slow\n")?;
            run_git(Some(&repo), &["add", "."])?;
            run_git(Some(&repo), &["commit", "-qm", "filter"])?;
            let script = base.join("slow.sh");
            write_text_file(
                &script,
                "echo run >> \"$(dirname \"$0\")/runs\"\nsleep 2\necho no server >&2\nexit 1\n",
            )?;
            let smudge = format!("sh '{}'", show_path(&script));
            run_git(Some(&repo), &["config", "filter.slow.smudge", &smudge])?;
            run_git(Some(&repo), &["config", "filter.slow.required", "true"])?;

            let place = base.join("wt-t-1");
            let error = provision_worktree(&repo, "task/t-1", "main", &place)
                .err()
                .context("the filter did not stop Git")?;
            assert!(format!("{error:#}").contains("no server"), "{error:#}");
            assert!(!place.exists(), "Git left something behind");
            assert_eq!(read_text_file(&base.join("runs"))?.lines().count(), 1);
            Ok(())
        })
    }

    /// Another try in a place that is taken could only fail for that reason, and hide the first one.
    // @spec WCTL-LEASE-008
    #[test]
    fn a_failure_that_left_a_checkout_is_reported_as_it_was() -> Result<()> {
        in_temp_dir("left", |base| {
            let repo = make_repo(base)?;
            let hooks = repo.join(".git/hooks");
            let hook = hooks.join("post-checkout");
            write_text_file(&hook, "#!/bin/sh\necho the hook says no >&2\nexit 1\n")?;
            run_git(
                Some(&repo),
                &["config", "core.hooksPath", &show_path(&hooks)],
            )?;
            make_executable(&hook)?;
            let place = base.join("wt-t-1");
            let error = provision_worktree(&repo, "task/t-1", "main", &place)
                .err()
                .context("the hook did not stop Git")?;
            assert!(place.exists());
            assert!(
                format!("{error:#}").contains("the hook says no"),
                "{error:#}"
            );
            Ok(())
        })
    }
}
