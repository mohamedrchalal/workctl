//! Git operations for verified local integration.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::build_target::CARGO_TARGET_DIR_ENV;
use crate::checkout::is_own_file;
use crate::checks;
use crate::config::{Checks, DEFAULT_TARGET, show_command};
use crate::git::{
    complete_git_output, git_bytes, git_output, repo_root, run_git, run_git_input,
    spawn_inherited_with_env,
};
use crate::output::{say, visible};
use crate::scope::is_in_scope;
use crate::worktrees::list_worktrees;

/// Everything below this prefix marks a publication whose checkout may not be updated yet.
const PENDING: &str = "refs/workctl/pending";

fn full_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// Keeps the marker that earlier versions used for `main`, so that they can finish each other's work.
fn pending_prefix(branch: &str) -> String {
    if branch == DEFAULT_TARGET {
        format!("{PENDING}-{DEFAULT_TARGET}/")
    } else {
        format!("{PENDING}/{branch}/")
    }
}

/// Returns `true` while any publication still has to update a checkout.
// @spec WCTL-CFG-004
pub fn pending_publication(root: &Path) -> Result<bool> {
    let refs = run_git(
        Some(root),
        &["for-each-ref", "--format=%(refname)", "refs/workctl/"],
    )?;
    Ok(refs.lines().any(|name| name.starts_with(PENDING)))
}

/// Resolves a revision to its full commit object ID, including annotated tags.
// @spec WCTL-INT-001
pub fn resolve(revision: &str) -> Result<String> {
    run_git(
        None,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )
}

/// Returns the ancestry relation, propagating missing-object and repository errors.
// @spec WCTL-INT-003, WCTL-INT-004
pub fn is_ancestor(older: &str, newer: &str) -> Result<bool> {
    ancestor_at(None, older, newer)
}

fn ancestor_at(root: Option<&Path>, older: &str, newer: &str) -> Result<bool> {
    // A commit contains itself. Every caller has just resolved one of the two to its ID, so the
    // commit is there. A name has to be resolved, even if both are the same.
    if older == newer && is_object_id(older) {
        return Ok(true);
    }
    let args = ["merge-base", "--is-ancestor", "--", older, newer];
    let output = git_output(root, &args)?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

/// Lists every path that differs between two commits, exactly as Git stores it. A rename counts as
/// a removal and an addition.
///
/// `diff-tree` ignores the settings that change what `git diff` shows. Replacement objects and
/// grafts are off for every Git command here (`command::at`), because publication moves the branch
/// to the real commit.
// @spec WCTL-INT-005
pub fn changed_between(root: &Path, old: &str, new: &str) -> Result<Vec<String>> {
    let args = [
        "diff-tree",
        "-r",
        "--name-only",
        "--no-renames",
        "--no-relative",
        "--ignore-submodules=none",
        "-z",
        old,
        new,
        "--",
    ];
    git_bytes(Some(root), &args)?
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::str::from_utf8(path)
                .map(str::to_owned)
                .with_context(|| {
                    format!(
                        "the changed path {:?} is not valid UTF-8 and cannot be compared with a scope",
                        String::from_utf8_lossy(path)
                    )
                })
        })
        .collect()
}

/// Returns the commit at which two histories parted.
// @spec WCTL-INT-007
pub fn merge_base(root: &Path, left: &str, right: &str) -> Result<String> {
    run_git(Some(root), &["merge-base", "--", left, right])
}

/// Returns the target as it was before a merge brought `source` in, or `None` if no merge on the
/// target did, as after a fast-forward.
// @spec WCTL-INT-007
pub fn base_before_merge(root: &Path, source: &str, tip: &str) -> Result<Option<String>> {
    let range = format!("{source}..{tip}");
    let containing = run_git(Some(root), &["rev-list", "--ancestry-path", &range, "--"])?;
    let containing: BTreeSet<&str> = containing.lines().collect();
    let own = run_git(Some(root), &["rev-list", "--first-parent", &range, "--"])?;
    // The newest commit comes first, so the last one that contains the work brought it in.
    let Some(merge) = own.lines().rfind(|commit| containing.contains(commit)) else {
        return Ok(None);
    };
    let before = run_git(
        Some(root),
        &["rev-parse", "--verify", &format!("{merge}^1")],
    )?;
    Ok((!ancestor_at(Some(root), source, &before)?).then_some(before))
}

fn ensure_clean(root: &Path) -> Result<()> {
    let status = complete_git_output(
        root,
        &[
            // Shows `ü` as it is.
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .with_context(|| format!("worktree {} cannot be inspected", root.display()))?;
    ensure!(
        status.is_empty(),
        "worktree {} must be clean, but has changed or untracked files: {}",
        root.display(),
        name_files(&String::from_utf8_lossy(&status))
    );
    // Status deliberately skips these paths. It cannot certify the bytes that
    // the checks will execute or that an integration will replace.
    let files = run_git(Some(root), &["ls-files", "-v", "-z"])?;
    ensure!(
        !files.split_terminator('\0').any(|entry| entry
            .as_bytes()
            .first()
            .is_some_and(|flag| flag.is_ascii_lowercase() || *flag == b'S')),
        "cannot verify a checkout with assume-unchanged or skip-worktree entries"
    );
    Ok(())
}

/// Names the first files of a short status.
fn name_files(status: &str) -> String {
    const SHOWN: usize = 5;
    let files: Vec<&str> = status.lines().filter_map(|line| line.get(3..)).collect();
    let named = files
        .iter()
        .take(SHOWN)
        .map(|file| visible(file))
        .collect::<Vec<_>>()
        .join(", ");
    match files.len().saturating_sub(SHOWN) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// A check must leave the candidate as it found it, or the next one tests something else.
// @spec WCTL-CHECK-001
fn ensure_untouched(root: &Path, candidate: &str, check: &str) -> Result<()> {
    ensure_candidate(root, candidate).with_context(|| {
        format!(
            "`{check}` passed, but the checkout is not as it was. Commit or ignore what the check writes"
        )
    })
}

fn is_at(root: &Path, commit: &str) -> Result<bool> {
    Ok(run_git(Some(root), &["rev-parse", "--verify", "HEAD"])? == commit)
}

fn ensure_candidate(root: &Path, candidate: &str) -> Result<()> {
    ensure!(
        is_at(root, candidate)?,
        "checkout is not the pinned candidate {candidate}"
    );
    ensure_clean(root)
}

/// Runs the repository checks from the clean, pinned candidate worktree. In the `rust` profile they
/// get an explicit checkout-isolated `CARGO_TARGET_DIR`. Returns how many ignored files they could
/// see, apart from `disposable` ones.
// @spec WCTL-INT-002, WCTL-INT-011, WCTL-BUILD-001, WCTL-BUILD-002, WCTL-CHECK-001
pub fn check_candidate(
    root: &Path,
    oid: &str,
    checks: &Checks,
    target_dir: Option<&Path>,
    disposable: &[String],
) -> Result<usize> {
    ensure!(
        is_at(root, oid)?,
        "checkout is not the pinned candidate {oid}; run this in the folder of the task, or in another checkout of that commit"
    );
    ensure_candidate(root, oid)?;
    let ignored = count_ignored(root, disposable)?;
    if ignored > 0 {
        say!(
            "note: this checkout has {ignored} ignored file(s) that are not part of the candidate; the checks can see them"
        )?;
    }
    match checks {
        Checks::BuiltIn => {
            ensure!(
                root.join("justfile").is_file(),
                "this project has no check yet: reviews would run `just check` and `just test`, but there is no `justfile`. Ask the user which command proves that the project works, and name it with `workctl init --check \"<COMMAND>\"`, or in `checks` if there is a `workctl.toml`"
            );
            let recipes = ["check", "test"];
            for (index, recipe) in recipes.into_iter().enumerate() {
                let shown = format!("just {recipe}");
                announce(index, recipes.len(), &shown)?;
                run_recipe(root, recipe, target_dir)?;
                ensure_untouched(root, oid, &shown)?;
            }
        }
        Checks::Repository(commands) => {
            for (index, command) in commands.iter().enumerate() {
                let shown = show_command(command);
                announce(index, commands.len(), &shown)?;
                checks::run(root, command, target_dir)?;
                ensure_untouched(root, oid, &shown)?;
            }
        }
        Checks::Missing => bail!("no checks are configured"),
    }
    Ok(ignored)
}

/// Names a check before it starts, because a check can be silent for a long time.
fn announce(index: usize, count: usize, check: &str) -> Result<()> {
    say!("Check {} of {count}: {check}", index + 1)
}

/// Counts the files that Git ignores in a checkout, without lease files and `disposable` ones. A
/// repository inside counts as one. A folder that Git cannot open is left out, because the number
/// is a hint and never refuses anything.
// @spec WCTL-INT-011
fn count_ignored(root: &Path, disposable: &[String]) -> Result<usize> {
    let args = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
    ];
    Ok(git_bytes(Some(root), &args)?
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty() && !is_own_file(path))
        .map(String::from_utf8_lossy)
        .filter(|path| !is_in_scope(path.trim_end_matches('/'), disposable))
        .count())
}

fn run_recipe(root: &Path, recipe: &str, target_dir: Option<&Path>) -> Result<()> {
    let args = ["--justfile", "justfile", recipe].map(str::to_owned);
    let envs: Vec<_> = target_dir
        .iter()
        .map(|dir| (CARGO_TARGET_DIR_ENV, dir.as_os_str()))
        .collect();
    let status = spawn_inherited_with_env(Some(root), "just", &args, &envs)?;
    ensure!(
        status.success(),
        "just {recipe} failed ({status}, cargo_target_dir={})",
        target_dir.map_or_else(|| "-".into(), Path::to_string_lossy)
    );
    Ok(())
}

/// Fast-forwards only the local target branch against its verified old object ID.
// @spec WCTL-INT-003, WCTL-CFG-004
pub fn publish_local(
    target: &str,
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
) -> Result<()> {
    publish_at(
        &repo_root()?,
        target,
        base,
        candidate,
        source_ref,
        source_oid,
    )
}

fn publish_at(
    root: &Path,
    target: &str,
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
) -> Result<()> {
    recover_pending(root, target)?;
    ensure!(
        run_git(Some(root), &["rev-parse", "--verify", &full_ref(target)])? == base,
        "local {target} moved from pinned base {base}"
    );
    ensure!(
        ancestor_at(Some(root), base, candidate)?,
        "candidate does not fast-forward local {target}"
    );
    for tree in target_checkouts(root, target)? {
        ensure_clean(&tree)?;
        protect_untracked(&tree, base, candidate)?;
    }
    land_refs(root, target, base, candidate, source_ref, source_oid)?;
    recover_pending(root, target)
}

/// Lists the checkouts that have the target branch checked out.
pub fn target_checkouts(root: &Path, target: &str) -> Result<Vec<PathBuf>> {
    Ok(list_worktrees(root, &[])?
        .into_iter()
        .filter(|entry| entry.branch_name() == Some(target))
        .map(|entry| entry.path)
        .collect())
}

// A two-tree read-tree can overwrite ignored files. Check the exact added
// paths and any filesystem component that must be replaced to create those paths.
fn protect_untracked(root: &Path, old: &str, new: &str) -> Result<()> {
    let args = [
        "diff",
        "--name-only",
        "--no-renames",
        "--diff-filter=AT",
        "-z",
        old,
        new,
        "--",
    ];
    let added = git_bytes(Some(root), &args)?;
    for name in std::str::from_utf8(&added)?.split_terminator('\0') {
        let mut prefix = PathBuf::new();
        for part in Path::new(name).components() {
            prefix.push(part);
            let metadata = match fs::symlink_metadata(root.join(&prefix)) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(err.into()),
            };
            if !metadata.is_dir() || prefix == Path::new(name) {
                let on_disk = stored_name(root, &prefix)?;
                let arg = on_disk.to_str().context("non-UTF-8 checkout path")?;
                let others = complete_git_output(
                    root,
                    &[
                        "--literal-pathspecs",
                        "ls-files",
                        "--others",
                        "--directory",
                        "--no-empty-directory",
                        "-z",
                        "--",
                        arg,
                    ],
                )?;
                ensure!(
                    others.is_empty(),
                    "publication would overwrite untracked data at {arg}"
                );
                break;
            }
        }
    }
    Ok(())
}

/// Returns `path` as the disk spells it. Git compares names exactly, but one file can answer to
/// several: another case, another form of an accent or a short Windows name.
// @spec WCTL-INT-003
fn stored_name(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut stored = PathBuf::new();
    for part in path.components() {
        let wanted = part.as_os_str();
        let mut similar = Vec::new();
        let mut exact = false;
        for entry in fs::read_dir(root.join(&stored))? {
            let name = entry?.file_name();
            exact |= name == wanted;
            if name.to_string_lossy().to_lowercase() == wanted.to_string_lossy().to_lowercase() {
                similar.push(name);
            }
        }
        match similar.as_slice() {
            _ if exact => stored.push(wanted),
            [only] => stored.push(only),
            _ => bail!(
                "publication would overwrite untracked data: {} already exists under another name; move it away first",
                root.join(path).display()
            ),
        }
    }
    Ok(stored)
}

fn land_refs(
    root: &Path,
    target: &str,
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
) -> Result<()> {
    let target_ref = full_ref(target);
    let marker = format!("{}{base}", pending_prefix(target));
    run_git(Some(root), &["check-ref-format", source_ref])?;
    run_git(Some(root), &["check-ref-format", &target_ref])?;
    ensure!(
        source_ref.starts_with("refs/heads/") && source_ref != target_ref,
        "expected a submission branch"
    );
    ensure!(
        [base, candidate, source_oid]
            .iter()
            .all(|oid| is_object_id(oid)),
        "invalid pinned Git object ID"
    );
    let transaction = format!(
        "start\nverify {source_ref} {source_oid}\nupdate {target_ref} {candidate} {base}\ncreate {marker} {candidate}\nprepare\ncommit\n"
    );
    run_git_input(
        root,
        &[
            "update-ref",
            "-m",
            "workctl publish verified candidate",
            "--stdin",
        ],
        transaction.as_bytes(),
    )
}

/// Returns `true` for the full ID of an object. Everything else that Git takes for a revision can name
/// another one tomorrow.
pub fn is_object_id(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Finishes an interrupted local checkout before the queue records completion.
// @spec WCTL-INT-003, WCTL-INT-004
pub fn recover_local_checkout(target: &str) -> Result<()> {
    recover_pending(&repo_root()?, target)
}

fn recover_pending(root: &Path, target: &str) -> Result<()> {
    let prefix = pending_prefix(target);
    let listing = run_git(
        Some(root),
        &["for-each-ref", "--format=%(refname) %(objectname)", &prefix],
    )?;
    if listing.is_empty() {
        return Ok(());
    }
    let (marker, candidate) = listing
        .split_once(' ')
        .context("malformed pending-checkout marker")?;
    let base = marker
        .strip_prefix(&prefix)
        .context("invalid pending-checkout ref")?;
    ensure!(
        is_object_id(base) && is_object_id(candidate),
        "ambiguous pending-checkout marker"
    );
    for tree in target_checkouts(root, target)? {
        materialize(&tree, target, base, candidate)?;
    }
    run_git(Some(root), &["update-ref", "-d", marker, candidate])?;
    Ok(())
}

fn materialize(tree: &Path, target: &str, base: &str, candidate: &str) -> Result<()> {
    let target_ref = full_ref(target);
    ensure!(
        run_git(Some(tree), &["symbolic-ref", "-q", "HEAD"])? == target_ref,
        "{target} checkout changed during integration"
    );
    let head = run_git(Some(tree), &["rev-parse", "--verify", &target_ref])?;
    let index = run_git(Some(tree), &["write-tree"])?;
    let head_tree = run_git(
        Some(tree),
        &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
    )?;
    if index == head_tree {
        // The checkout already landed, possibly before a previous process stopped.
        return ensure_clean(tree);
    }
    ensure!(
        head == candidate,
        "{target} moved while a checkout was pending; preserve and reconcile the current checkout"
    );
    let base_tree = run_git(
        Some(tree),
        &["rev-parse", "--verify", &format!("{base}^{{tree}}")],
    )?;
    ensure!(
        index == base_tree,
        "{target} index has staged edits; pending checkout preserved"
    );
    let diff = run_git(
        Some(tree),
        &["diff", "--name-only", "--ignore-submodules=none", "--"],
    )?;
    ensure!(
        diff.is_empty(),
        "{target} has unstaged edits; pending checkout preserved"
    );
    protect_untracked(tree, base, candidate)?;
    run_git(Some(tree), &["read-tree", "-u", "-m", base, candidate])?;
    ensure_clean(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{in_temp_dir, write_text_file};

    // @spec WCTL-INT-003
    #[test]
    fn protects_checkout_through_hook_rejection_and_interrupted_publication() -> Result<()> {
        in_temp_dir("receiver", receiver_fixture)
    }

    fn receiver_fixture(root: &Path) -> Result<()> {
        let git = |args: &[&str]| run_git(Some(root), args);
        git(&["init", "-q", "-b", "main"])?;
        git(&["config", "user.name", "workctl"])?;
        git(&["config", "user.email", "workctl@example.invalid"])?;
        git(&["config", "commit.gpgSign", "false"])?;
        let hooks = root.join(".git/hooks");
        git(&[
            "config",
            "core.hooksPath",
            hooks.to_str().context("fixture hook path")?,
        ])?;
        write_text_file(&root.join(".gitignore"), "artifact\n")?;
        git(&["add", ".gitignore"])?;
        git(&["commit", "-qm", "base"])?;
        let base = git(&["rev-parse", "HEAD"])?;
        git(&["switch", "-qc", "candidate"])?;
        let artifact = root.join("artifact");
        write_text_file(&artifact, "reviewed")?;
        git(&["add", "-f", "artifact"])?;
        git(&["commit", "-qm", "candidate"])?;
        let candidate = git(&["rev-parse", "HEAD"])?;
        git(&["switch", "-q", "main"])?;

        check_hidden_edit(root, &base)?;

        write_text_file(&artifact, "operator data")?;
        let publish = || {
            publish_at(
                root,
                "main",
                &base,
                &candidate,
                "refs/heads/candidate",
                &candidate,
            )
        };
        assert!(publish().is_err());
        assert_eq!(std::fs::read(&artifact)?, b"operator data");
        std::fs::remove_file(&artifact)?;

        let hook = hooks.join("reference-transaction");
        let script = "#!/bin/sh\ntest \"$1\" != prepared\n";
        #[cfg(windows)]
        write_text_file(&hook, script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A program that another test starts meanwhile can inherit a file that this process has
            // open, and Unix does not start a file that is open for writing. So `cp` writes the hook.
            let draft = root.join(".git/draft");
            write_text_file(&draft, script)?;
            fs::set_permissions(&draft, fs::Permissions::from_mode(0o755))?;
            let copied = crate::command::at(None, "cp")
                .args([&draft, &hook])
                .status()?;
            assert!(copied.success(), "{copied}");
        }
        assert!(publish().is_err());
        assert_eq!(git(&["rev-parse", "HEAD"])?, base);
        assert!(
            !artifact.exists(),
            "rejected receiver left its checkout installed"
        );
        assert_eq!(git(&["status", "--porcelain"])?, "");
        fs::remove_file(hook)?;
        // The checkout marker and main advance are one transaction. Simulate a stop
        // after that transaction, while the primary still has the base index.
        let marker = format!("refs/workctl/pending-main/{base}");
        let land =
            |tip: &str| land_refs(root, "main", &base, &candidate, "refs/heads/candidate", tip);
        assert!(land(&base).is_err());
        assert_eq!(git(&["rev-parse", "HEAD"])?, base);
        land(&candidate)?;
        assert!(pending_publication(root)?);
        for name in ["artifact", "ARTIFACT"] {
            let edit = root.join(name);
            write_text_file(&edit, "edit during interruption")?;
            // Another spelling is another file on a disk that tells them apart.
            if artifact.exists() {
                assert!(recover_pending(root, "main").is_err());
                assert_eq!(std::fs::read(&edit)?, b"edit during interruption");
                assert_eq!(git(&["rev-parse", &marker])?, candidate);
            }
            fs::remove_file(&edit)?;
        }
        recover_pending(root, "main")?;
        assert_eq!(std::fs::read(&artifact)?, b"reviewed");
        assert_eq!(git(&["for-each-ref", "refs/workctl"])?, "");
        assert_eq!(git(&["status", "--porcelain"])?, "");
        recover_pending(root, "main")?;
        Ok(())
    }

    fn check_hidden_edit(root: &Path, base: &str) -> Result<()> {
        run_git(
            Some(root),
            &["update-index", "--assume-unchanged", ".gitignore"],
        )?;
        write_text_file(&root.join(".gitignore"), "artifact\noperator change\n")?;
        assert!(ensure_candidate(root, base).is_err());
        run_git(
            Some(root),
            &["update-index", "--no-assume-unchanged", ".gitignore"],
        )?;
        write_text_file(&root.join(".gitignore"), "artifact\n")
    }
}
