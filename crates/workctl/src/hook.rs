//! `workctl verify-write`, run by hand or by a Git hook, and the `pre-commit` hook that runs it.
//!
//! One clone has one hook folder, so the hook also runs for commits that have nothing to do with
//! a task. Hook mode lets those pass. In a checkout that belongs to a task it checks as strictly
//! as `verify-write` does by hand, and refuses whatever it cannot decide.
//!
//! An integrator prepares a merge candidate in the same checkout, on a detached HEAD. Such a commit
//! moves no branch, and it lands only if a review pins it and finds its files in the task's scope.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::Connection;

use crate::checkout::{
    LEASE_FILE, LeaseFile, Operation, operation_at, paused_branch_at, peek_lease_file, same_branch,
};
use crate::db::{
    TaskRecord, fetch_task, next_step, now_epoch_secs, open_db_readonly, read_ledger,
    recorded_checkout, verify_write,
};
use crate::git::{
    git_common_dir, git_output, hash_bytes, make_executable, merge_head, repo_root, run_git,
    show_path,
};
use crate::handoff::reviewed_source;
use crate::integration_git::is_ancestor;
use crate::integration_identity::ReviewArg;
use crate::lease::{IdentityArg, LeaseLock};
use crate::output::say;
use crate::prompt;
use crate::readiness::find_live_review;
use crate::worktrees::{ResolvedPath, list_worktrees, primary};

/// First lines of a hook that workctl wrote. The digest of everything after them follows, so that a
/// later version recognizes a hook that nobody has edited since, whatever it says.
const HOOK_HEAD: &str = "#!/bin/sh\n# Written by `workctl init --hook`: ";
/// For a hook that other people or repositories use too. Without workctl it stops only commits in a
/// checkout with a lease file.
const SHARED_LINE: &str = "if command -v workctl >/dev/null || [ -e .worktree-lease.json ]; then workctl verify-write --hook || exit 1; fi";

#[derive(Debug, clap::Args)]
pub struct VerifyWriteArgs {
    /// From earlier versions, where it was always on. Staged files are all that is ever checked.
    #[arg(long, hide = true)]
    #[expect(dead_code, reason = "older hooks and instructions still pass it")]
    staged: bool,
    #[command(flatten)]
    identity: IdentityArg,
    #[command(flatten)]
    review: ReviewArg,
    /// Run as a `pre-commit` hook: checkouts that belong to no task pass.
    #[arg(long, default_value_t = false)]
    hook: bool,
}

/// Runs `workctl verify-write`.
pub fn run(args: &VerifyWriteArgs) -> Result<()> {
    if !args.hook {
        let ledger = read_ledger()?;
        return check(args, &ledger, checked_out_branch()?.as_deref());
    }
    match task_checkout()? {
        // The reason comes first, because that is what somebody has to act on.
        Some(found) => check(args, &found.ledger, found.branch.as_deref())
            .map_err(|why| anyhow!("commit refused: {why:#}\n{}", found.note)),
        None => Ok(()),
    }
}

/// A checkout that belongs to a task, and what the hook had to read to find that out.
struct TaskCheckout {
    ledger: Connection,
    /// `None` for a detached HEAD.
    branch: Option<String>,
    /// Names the task, for a refusal.
    note: String,
}

// @spec WCTL-VER-003
fn check(args: &VerifyWriteArgs, conn: &Connection, branch: Option<&str>) -> Result<()> {
    if branch.is_none() {
        let task = check_candidate(conn, &args.review)?;
        return say!(
            "verify-write passed for a merge candidate of `{task}`; `workctl integrate verify` and `workctl integrate publish` compare it with the scope"
        );
    }
    let count = verify_write(conn, args.identity.claim.as_deref())?;
    say!("verify-write passed ({count} file(s) validated)")
}

/// Allows a commit on a detached HEAD if it can become the merge candidate of the task that this
/// checkout belongs to, and returns that task.
///
/// The files are not compared with the scope here, because a candidate also has what landed on the
/// target since. The review compares it with its base. So this only sees to it that nobody uses a
/// detached HEAD to work on a task that is not submitted, or takes part in the review of another.
/// Git does not say that a commit replaces the one before it (`--amend`). Whoever replaces the
/// submission that way gets a commit without it, which `integrate claim` refuses.
// @spec WCTL-HOOK-002, WCTL-INT-005, WCTL-INT-008
fn check_candidate(conn: &Connection, caller: &ReviewArg) -> Result<String> {
    let root = repo_root()?;
    let common_dir = git_common_dir()?;
    let id = find_task(conn, &common_dir, &root, None, peek_lease_file(&root))?
        .context("HEAD is detached, and this checkout belongs to no task; claim one first")?;
    let task = fetch_task(conn, &id)?.with_context(|| format!("task `{id}` not found"))?;
    if task.state != "in_review" {
        bail!("{}", explain_detached(&task, &root)?);
    }
    if let Some(branch) = paused_branch_at(&root)?
        && let Some(submitted) = &task.branch
        && same_branch(&common_dir, &branch, submitted)?
    {
        bail!(
            "a rebase or bisect of `{branch}` is in progress, and a rebase would replace what was submitted; end it with `git rebase --abort` or `git bisect reset`"
        );
    }
    check_reviewer(conn, &task, caller)?;
    let submission = reviewed_source(conn, &task)?;
    let contained = is_ancestor(&submission, "HEAD")?
        || match merge_head()? {
            Some(merged) => is_ancestor(&submission, &merged)?,
            None => false,
        };
    if !contained {
        // `git switch` would refuse in the middle of one.
        let start = match operation_at(&root)? {
            None | Some(Operation::Bisect) => "start".to_owned(),
            Some(operation) => format!(
                "end the {operation} with `{}`, start again",
                operation.abort_command()
            ),
        };
        bail!(
            "HEAD is detached, and this commit does not contain {submission}, which was submitted for `{id}`; {start} with `git switch --detach {submission}` and merge the target branch into it"
        );
    }
    Ok(id)
}

/// Says why a detached HEAD is no place for work on a task that is not in review.
///
/// `git switch` refuses to leave a merge, `git am`, cherry-pick or revert. `--quit` would let it, and
/// keep what is staged. But it forgets the other commits of a cherry-pick of several, and leaves
/// those behind that were copied already.
// @spec WCTL-HOOK-002
fn explain_detached(task: &TaskRecord, root: &Path) -> Result<String> {
    let id = &task.id;
    let branch = task.branch.as_deref().unwrap_or("<BRANCH>");
    let back = match operation_at(root)? {
        Some(operation) if operation.detaches_head() => {
            "finish the rebase or bisect in progress, or end it with `git rebase --abort` or `git bisect reset`".to_owned()
        }
        Some(operation) => format!(
            "keep a copy of the files that you resolved, end the {operation} with `{}`, go back with `git switch {branch}` and repeat the {operation} there",
            operation.abort_command()
        ),
        None => format!("go back with `git switch {branch}`, which keeps your staged changes"),
    };
    Ok(if task.state == "claimed" {
        format!(
            "HEAD is detached, but `{id}` is claimed by `{}`, so its commits belong on its branch\nIf you hold the claim, {back}.",
            task.agent.as_deref().unwrap_or("-")
        )
    } else {
        format!(
            "HEAD is detached, and `{id}` is in state `{}`, so there is nothing to prepare a candidate for\nTo work on it, {back}. Then {}.",
            task.state,
            next_step(task)
        )
    })
}

/// Keeps everybody else out of a review while it is live. Before that, a candidate can be prepared
/// by anybody, because the review pins it when it is claimed.
// @spec WCTL-INT-008, WCTL-INT-009
fn check_reviewer(conn: &Connection, task: &TaskRecord, caller: &ReviewArg) -> Result<()> {
    let id = &task.id;
    let Some(review) = find_live_review(conn, task, now_epoch_secs()?)? else {
        return Ok(());
    };
    let proven = caller
        .check(conn, id)
        .with_context(|| format!("`{id}` is being reviewed by `{}`", review.agent))?;
    ensure!(
        proven,
        "the review of `{id}` was claimed by an older version and has no identity; release it with `workctl integrate release {id} --agent {} --fence {}`, or let it expire",
        review.agent,
        review.fence
    );
    Ok(())
}

/// Describes the current checkout if it belongs to a task, whatever state the task is in. Creates
/// nothing.
///
/// Git runs a hook with variables such as `GIT_DIR` that select the repository, so they stay in
/// force here.
// @spec WCTL-HOOK-002
fn task_checkout() -> Result<Option<TaskCheckout>> {
    let common_dir = git_common_dir()?;
    let root = repo_root()?;
    let lease = peek_lease_file(&root);
    let ledger = open_db_readonly(&common_dir).with_context(undecided)?;
    let Some(ledger) = ledger else {
        if lease == LeaseFile::Missing {
            return Ok(None);
        }
        bail!(
            "commit refused, because this checkout has a lease file but the clone has no task ledger in {}; restore the ledger, or delete `{LEASE_FILE}` if this checkout belongs to no task",
            show_path(&common_dir)
        );
    };
    let unreadable = lease == LeaseFile::Unreadable;
    let branch = checked_out_branch().with_context(undecided)?;
    let task =
        find_task(&ledger, &common_dir, &root, branch.as_deref(), lease).with_context(undecided)?;
    let note = match task {
        Some(id) => format!(
            "This is the checkout of task `{id}`. `workctl recover {id}` shows who holds it and changes nothing."
        ),
        None if unreadable => format!("This checkout has a lease file (`{LEASE_FILE}`)."),
        None => return Ok(None),
    };
    Ok(Some(TaskCheckout {
        ledger,
        branch,
        note,
    }))
}

fn undecided() -> &'static str {
    "commit refused, because workctl cannot tell whether this checkout belongs to a task; if it does not, `git commit --no-verify` skips this check"
}

/// Finds the task that a checkout belongs to. What the ledger says counts more than the lease file,
/// which everybody can edit. `branch` is the one that is checked out, or `None` for a detached HEAD.
pub(crate) fn find_task(
    ledger: &Connection,
    common_dir: &Path,
    root: &Path,
    branch: Option<&str>,
    lease: LeaseFile,
) -> Result<Option<String>> {
    let recorded = recorded_task(ledger, common_dir, root, branch)?;
    Ok(recorded.or(match lease {
        LeaseFile::Present(lease) => Some(lease.task_id),
        LeaseFile::Missing | LeaseFile::Unreadable => None,
    }))
}

/// Finds the task whose recorded checkout or branch is the current one. It reads nothing else, so
/// that a damaged entry in another column stops no commit.
fn recorded_task(
    ledger: &Connection,
    common_dir: &Path,
    root: &Path,
    branch: Option<&str>,
) -> Result<Option<String>> {
    let here = ResolvedPath::of(root);
    let mut primary = None;
    let mut stmt = ledger.prepare("SELECT id, branch, worktree_path FROM tasks ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let on_branch = match (row.get::<_, Option<String>>(1)?, branch) {
            (Some(recorded), Some(current)) => same_branch(common_dir, &recorded, current)?,
            _ => false,
        };
        if on_branch {
            return Ok(Some(row.get(0)?));
        }
        let path: Option<String> = row.get(2)?;
        let recorded = recorded_place(path.as_deref(), common_dir, &mut primary)?;
        if recorded.is_some_and(|path| here.is(&path)) {
            return Ok(Some(row.get(0)?));
        }
    }
    Ok(None)
}

/// Returns the full path that a recorded one stands for. Only older ledgers have relative ones, so
/// Git is asked for the primary checkout when the first of these comes up, and never otherwise.
// @spec WCTL-HOOK-004
fn recorded_place(
    path: Option<&str>,
    common_dir: &Path,
    primary: &mut Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    let as_written = recorded_checkout(path, Path::new(""));
    if as_written.as_deref().is_none_or(Path::is_absolute) {
        return Ok(as_written);
    }
    let primary = match primary {
        Some(known) => known,
        None => primary.insert(primary_root(common_dir)?),
    };
    Ok(recorded_checkout(path, primary))
}

/// Branch that a commit would go to, also if it has no commit yet. `None` for a detached HEAD.
pub(crate) fn checked_out_branch() -> Result<Option<String>> {
    let name = run_git(None, &["branch", "--show-current"])?;
    Ok(Some(name).filter(|name| !name.is_empty()))
}

/// Asks the Git directory, because a commit can name one (`--git-dir`) that Git would not find from
/// the files that it commits. It is named here too: Git can be told not to look for one itself.
fn primary_root(common_dir: &Path) -> Result<PathBuf> {
    let git_dir = format!("--git-dir={}", common_dir.display());
    let worktrees = list_worktrees(common_dir, &[&git_dir])?;
    let primary = primary(&worktrees).context("Git reported no primary worktree")?;
    Ok(primary.to_path_buf())
}

/// The place where Git looks for this clone's `pre-commit` hook.
struct Place {
    file: PathBuf,
    /// The folder is in this clone's Git directory, so it belongs to nobody else.
    private: bool,
    /// `core.hooksPath` if it is relative. Git then looks in each checkout.
    relative: Option<Setting>,
}

struct Setting {
    value: String,
    /// Which configuration it comes from, in Git's words: `local`, `global` and so on.
    scope: String,
    /// Another configuration has a value too, which would count if this one were removed.
    hides_another: bool,
}

impl Place {
    fn find(common_dir: &Path) -> Result<Self> {
        let primary = primary_root(common_dir)?;
        let folder = run_git(
            Some(&primary),
            &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
        )?;
        let folder = PathBuf::from(folder);
        let settings = git_output(
            Some(&primary),
            &[
                "config",
                "--type=path",
                "--show-scope",
                "--get-all",
                "core.hooksPath",
            ],
        )?;
        let settings = String::from_utf8_lossy(&settings.stdout);
        // The last value counts.
        let mut settings = settings
            .lines()
            .rev()
            .filter_map(|line| line.split_once('\t'));
        let relative = settings
            .next()
            .filter(|(_, value)| !Path::new(value).has_root() && !Path::new(value).is_absolute())
            .map(|(scope, value)| Setting {
                value: value.to_owned(),
                scope: scope.to_owned(),
                hides_another: settings.any(|(other, _)| other != scope),
            });
        Ok(Self {
            private: is_inside(&folder, common_dir),
            file: folder.join("pre-commit"),
            relative,
        })
    }

    /// The file to edit by hand. husky generates the folder that Git uses, and starts the hooks
    /// that people write from the folder above it.
    fn editable(&self) -> PathBuf {
        let folder = self.file.parent();
        let husky = folder
            .filter(|folder| folder.ends_with(".husky/_"))
            .and_then(Path::parent);
        husky.map_or_else(|| self.file.clone(), |husky| husky.join("pre-commit"))
    }

    fn state(&self, root: &Path) -> Result<Hook> {
        if self.private {
            match fs::symlink_metadata(&self.file) {
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Hook::Missing),
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("failed to read {}", show_path(&self.file)));
                }
                // A link leads to a file that has another owner, even if workctl wrote the text.
                Ok(meta) if meta.is_file() => {
                    let text = fs::read(&self.file)
                        .with_context(|| format!("failed to read {}", show_path(&self.file)))?;
                    let text = String::from_utf8_lossy(&text).into_owned();
                    if is_unedited(&text, root)? {
                        return Ok(Hook::Ours(text));
                    }
                }
                Ok(_) => {}
            }
        }
        let calls = fs::read(self.editable())
            .is_ok_and(|text| calls_workctl(&String::from_utf8_lossy(&text)));
        Ok(if calls { Hook::Calls } else { Hook::Foreign })
    }

    /// Whether commits in every checkout of this clone run a hook that calls workctl.
    fn is_active(&self, root: &Path) -> Result<bool> {
        if self.private && self.relative.is_some() {
            return Ok(false);
        }
        Ok(match self.state(root)? {
            Hook::Ours(_) => is_executable(&self.file),
            Hook::Calls => is_executable(&self.editable()) || self.editable() != self.file,
            Hook::Missing | Hook::Foreign => false,
        })
    }
}

/// What is at the place of the hook.
enum Hook {
    Missing,
    /// Written by some version of workctl and unchanged since.
    Ours(String),
    /// Somebody else's, or edited since, and it runs `verify-write --hook`.
    Calls,
    /// Not ours to change. Outside the Git directory there may also be nothing.
    Foreign,
}

/// Compares the real locations, because the hook folder can be a link to one that is shared.
fn is_inside(folder: &Path, common_dir: &Path) -> bool {
    let Ok(common) = fs::canonicalize(common_dir) else {
        return false;
    };
    // Whatever does not exist yet will be created below the part that does.
    let existing = folder
        .ancestors()
        .find(|part| fs::symlink_metadata(part).is_ok());
    existing
        .and_then(|part| fs::canonicalize(part).ok())
        .is_some_and(|part| part.starts_with(common))
}

fn is_unedited(text: &str, root: &Path) -> Result<bool> {
    let Some((digest, body)) = text
        .strip_prefix(HOOK_HEAD)
        .and_then(|rest| rest.split_once('\n'))
    else {
        return Ok(false);
    };
    Ok(hash_bytes(root, body.as_bytes())? == digest)
}

fn calls_workctl(text: &str) -> bool {
    text.lines()
        .any(|line| !line.trim_start().starts_with('#') && line.contains("verify-write --hook"))
}

/// Builds the hook. It is plain `sh`, which Git for Windows brings along.
///
/// Without any workctl nothing can be checked. A task's checkout must not commit then, but the hook
/// also runs in the checkouts of people, who may not even know workctl. The script can only look at
/// the lease file and the name of the branch, because the ledger needs workctl.
// @spec WCTL-HOOK-001, WCTL-HOOK-002
fn hook_text(program: &str, root: &Path) -> Result<String> {
    let body = format!(
        r#"# It checks commits in task checkouts and lets all others pass. `workctl init --hook` updates
# it, unless you edit it: then workctl leaves it alone.
program={program}
if ! [ -f "$program" ] || ! [ -x "$program" ]; then
    found="$(command -v workctl)" || {{
        gone="The copy that installed this hook is gone ($program) and there is no other on PATH.
Install workctl and run 'workctl init --hook' again, or delete $0 if this clone no longer uses workctl."
        branch="$(git symbolic-ref -q --short HEAD)"
        if [ -e .worktree-lease.json ] || [ "$branch" != "${{branch#task/}}" ]; then
            printf '%s\n' "workctl: this commit was not checked and therefore refused, because this is the checkout of a task." "$gone" >&2
            exit 1
        fi
        printf '%s\n' "workctl: note: nobody checks commits in this clone any more." "$gone" >&2
        exit 0
    }}
    program="$found"
fi
exec "$program" verify-write --hook
"#
    );
    let digest = hash_bytes(root, body.as_bytes())?;
    Ok(format!("{HOOK_HEAD}{digest}\n{body}"))
}

/// Path of the running copy, quoted for `sh`.
fn quoted_program() -> Result<String> {
    let exe = std::env::current_exe().context("the path of this program is unknown")?;
    ensure!(
        exe.to_str().is_some(),
        "the path of this copy of workctl is not valid UTF-8, so a hook cannot name it"
    );
    // The `sh` of Git for Windows accepts drive letters with either slash.
    Ok(format!("'{}'", show_path(&exe).replace('\'', r"'\''")))
}

/// Installs or updates the `pre-commit` hook, or says which line to add to one that is not ours.
// @spec WCTL-HOOK-001
pub fn install(common_dir: &Path, root: &Path) -> Result<()> {
    // Another `init` could write the hook between the look at it and the change.
    let _lock = LeaseLock::acquire(common_dir)?;
    let place = Place::find(common_dir)?;
    let shown = show_path(&place.file);
    let program = quoted_program()?;
    let state = place.state(root)?;
    let before = match &state {
        Hook::Calls | Hook::Foreign => return explain_line(&place, &state, &program),
        Hook::Missing => None,
        Hook::Ours(text) => Some(text),
    };
    let text = hook_text(&program, root)?;
    if before == Some(&text) && is_executable(&place.file) {
        say!("The commit hook is already installed: {shown}")?;
    } else {
        write_hook(&place.file, &text)?;
        let verb = before.map_or("Installed", |_| "Updated");
        say!(
            "{verb} the commit hook {shown}\nIt starts {program}, checks commits in task checkouts and lets all others pass."
        )?;
    }
    if let Some(setting) = &place.relative {
        say!(
            "It does not run in task checkouts yet: core.hooksPath is `{}`, so Git looks for that folder in each checkout. {}",
            setting.value,
            way_to_one_folder(&place, setting)
        )?;
    }
    Ok(())
}

/// Says how all checkouts get the folder in the Git directory. A setting that other repositories
/// use too is overridden, not removed.
fn way_to_one_folder(place: &Place, setting: &Setting) -> String {
    let folder = show_path(place.file.parent().unwrap_or(&place.file));
    match setting.scope.as_str() {
        "local" if !setting.hides_another => {
            "`git config --unset core.hooksPath` makes them all use this one.".to_owned()
        }
        "local" => format!(
            "`git config core.hooksPath \"{folder}\"` makes them all use this one. Do not just remove the setting: your global or system configuration has another one, which would count then."
        ),
        scope @ ("global" | "system") => format!(
            "The setting is in your {scope} configuration. `git config core.hooksPath \"{folder}\"` overrides it for this clone, so that all its checkouts use this one."
        ),
        scope => format!(
            "The setting comes from the {scope} configuration. Remove it there, or set it to {folder}, so that all checkouts use this one."
        ),
    }
}

/// Says what to do about a hook that workctl must not change.
fn explain_line(place: &Place, state: &Hook, program: &str) -> Result<()> {
    let file = place.editable();
    let shown = show_path(&file);
    if matches!(state, Hook::Calls) {
        say!("{shown} already calls workctl. It is not only workctl's, so it stays as it is.")?;
    } else {
        let line = if place.private {
            say!(
                "The commit hook was not installed: {shown} exists already and is not workctl's, so it stays as it is."
            )?;
            // Like the installed hook: this copy, or the one on PATH if it is gone. If there is
            // neither, only a checkout with a lease file is stopped.
            format!(
                "if [ -x {program} ]; then {program} verify-write --hook; elif command -v workctl >/dev/null || [ -e .worktree-lease.json ]; then workctl verify-write --hook; fi || exit 1"
            )
        } else {
            say!(
                "The commit hook was not installed: Git looks for hooks in {}, outside this clone's Git directory. That folder may be tracked or shared with other repositories, so workctl writes nothing there.",
                show_path(place.file.parent().unwrap_or(&place.file))
            )?;
            SHARED_LINE.to_owned()
        };
        say!(
            "To check commits in task checkouts, add this line to {shown}, near the top, below a `#!` line if it has one. It is for a shell script:\n  {line}"
        )?;
        if !place.private {
            say!(
                "It needs workctl on PATH. Without it, only commits in a checkout with a lease file are refused, and all others pass unchecked."
            )?;
        }
    }
    if file.exists() && file == place.file && !is_executable(&file) {
        say!("Git ignores {shown} until it is executable: `chmod +x` changes that.")?;
    }
    if let Some(setting) = &place.relative {
        say!(
            "core.hooksPath is `{}`, so every checkout has its own copy of that folder. The hook works in a task checkout only if the folder is there.",
            setting.value
        )?;
    }
    Ok(())
}

/// Whether commits in task checkouts are checked. Hook settings that cannot be read are no reason for
/// a command to fail.
pub fn is_active(common_dir: &Path, root: &Path) -> bool {
    Place::find(common_dir)
        .and_then(|place| place.is_active(root))
        .unwrap_or(false)
}

/// Offers the hook to somebody at a terminal, and says that nobody checks commits if there is none.
// @spec WCTL-HOOK-003, WCTL-SETUP-011
pub fn offer(common_dir: &Path, root: &Path) -> Result<()> {
    if is_active(common_dir, root) {
        return Ok(());
    }
    if prompt::attended() {
        let question = "\nCheck the commits that agents make, with a Git hook? Commits outside of task checkouts are not affected. [Y/n]";
        if prompt::agrees(prompt::ask(question)?.as_deref(), true) {
            return install(common_dir, root);
        }
    }
    say!(
        "Commits are not checked: agents have to run `workctl verify-write` themselves. `workctl init --hook` installs a commit hook that does it in task checkouts."
    )
}

/// Replaces the hook in one step, so that a commit at the same moment never runs half of it.
fn write_hook(path: &Path, text: &str) -> Result<()> {
    let folder = path.parent().context("the hook has no folder")?;
    fs::create_dir_all(folder)
        .with_context(|| format!("failed to create {}", show_path(folder)))?;
    let temp = folder.join(format!("pre-commit.workctl-{}", std::process::id()));
    let written = fs::File::create(&temp)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| make_executable(&temp))
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.with_context(|| format!("failed to write {}", show_path(path)))
}

/// Git skips a hook that is not executable. Windows has no such permission.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
const fn is_executable(_path: &Path) -> bool {
    true
}
