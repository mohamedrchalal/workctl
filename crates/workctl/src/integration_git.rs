//! Git operations for verified local integration.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::build_target::CARGO_TARGET_DIR_ENV;
use crate::git::{
    checked_git_output, git_output, repo_root, run_git, run_git_input, spawn_inherited_with_env,
};

const MAIN: &str = "refs/heads/main";
const PENDING: &str = "refs/workctl/pending-main/";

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

fn ensure_clean(root: &Path) -> Result<()> {
    let status = run_git(
        Some(root),
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?;
    ensure!(
        status.is_empty(),
        "worktree {} must be clean",
        root.display()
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

fn ensure_candidate(root: &Path, candidate: &str) -> Result<()> {
    ensure!(
        run_git(Some(root), &["rev-parse", "--verify", "HEAD"])? == candidate,
        "checkout is not the pinned candidate {candidate}"
    );
    ensure_clean(root)
}

/// Runs both repository checks from the clean, pinned candidate worktree with an explicit
/// checkout-isolated `CARGO_TARGET_DIR`.
// @spec WCTL-INT-002, WCTL-BUILD-001, WCTL-BUILD-002
pub fn check_candidate(root: &Path, oid: &str, target_dir: &Path) -> Result<()> {
    ensure_candidate(root, oid)?;
    let envs = [(CARGO_TARGET_DIR_ENV, target_dir.as_os_str())];
    for recipe in ["check", "test"] {
        let args = [
            "--justfile".to_owned(),
            "justfile".to_owned(),
            recipe.to_owned(),
        ];
        let status = spawn_inherited_with_env(Some(root), "just", &args, &envs)?;
        ensure!(
            status.success(),
            "just {recipe} failed ({status}, cargo_target_dir={})",
            target_dir.display()
        );
        ensure_candidate(root, oid)?;
    }
    Ok(())
}

/// Fast-forwards only local main against its verified old object ID.
// @spec WCTL-INT-003
pub fn publish_local(
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
) -> Result<()> {
    publish_at(&repo_root()?, base, candidate, source_ref, source_oid)
}

fn publish_at(
    root: &Path,
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
) -> Result<()> {
    recover_pending(root)?;
    ensure!(
        run_git(Some(root), &["rev-parse", "--verify", MAIN])? == base,
        "local main moved from pinned base {base}"
    );
    ensure!(
        ancestor_at(Some(root), base, candidate)?,
        "candidate does not fast-forward local main"
    );
    for tree in main_checkouts(root)? {
        ensure_clean(&tree)?;
        protect_untracked(&tree, base, candidate)?;
    }
    land_refs(
        root,
        base,
        candidate,
        source_ref,
        source_oid,
        &format!("{PENDING}{base}"),
    )?;
    recover_pending(root)
}

fn main_checkouts(root: &Path) -> Result<Vec<PathBuf>> {
    let args = ["worktree", "list", "--porcelain", "-z"];
    let out = git_output(Some(root), &args)?;
    checked_git_output(&out, &args)?;
    let records = std::str::from_utf8(&out.stdout)?.split("\0\0");
    let mut trees = Vec::new();
    for record in records {
        if record
            .split('\0')
            .any(|field| field == "branch refs/heads/main")
        {
            let path = record
                .split('\0')
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                .context("missing checked-out main path")?;
            trees.push(PathBuf::from(path));
        }
    }
    Ok(trees)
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
    let out = git_output(Some(root), &args)?;
    checked_git_output(&out, &args)?;
    for name in std::str::from_utf8(&out.stdout)?.split_terminator('\0') {
        let mut prefix = PathBuf::new();
        for part in Path::new(name).components() {
            prefix.push(part);
            let metadata = match fs::symlink_metadata(root.join(&prefix)) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(err.into()),
            };
            if !metadata.is_dir() || prefix == Path::new(name) {
                let arg = prefix.to_str().context("non-UTF-8 checkout path")?;
                let others = run_git(
                    Some(root),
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

fn land_refs(
    root: &Path,
    base: &str,
    candidate: &str,
    source_ref: &str,
    source_oid: &str,
    marker: &str,
) -> Result<()> {
    run_git(Some(root), &["check-ref-format", source_ref])?;
    ensure!(
        source_ref.starts_with("refs/heads/") && source_ref != MAIN,
        "expected a submission branch"
    );
    ensure!(
        [base, candidate, source_oid]
            .iter()
            .all(|oid| is_object_id(oid)),
        "invalid pinned Git object ID"
    );
    let transaction = format!(
        "start\nverify {source_ref} {source_oid}\nupdate {MAIN} {candidate} {base}\ncreate {marker} {candidate}\nprepare\ncommit\n"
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

fn is_object_id(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Finishes an interrupted local checkout before the queue records completion.
// @spec WCTL-INT-003, WCTL-INT-004
pub fn recover_local_checkout() -> Result<()> {
    recover_pending(&repo_root()?)
}

fn recover_pending(root: &Path) -> Result<()> {
    let listing = run_git(
        Some(root),
        &["for-each-ref", "--format=%(refname) %(objectname)", PENDING],
    )?;
    if listing.is_empty() {
        return Ok(());
    }
    let (marker, candidate) = listing
        .split_once(' ')
        .context("malformed pending-checkout marker")?;
    let base = marker
        .strip_prefix(PENDING)
        .context("invalid pending-checkout ref")?;
    ensure!(
        is_object_id(base) && is_object_id(candidate),
        "ambiguous pending-checkout marker"
    );
    for tree in main_checkouts(root)? {
        materialize_main(&tree, base, candidate)?;
    }
    run_git(Some(root), &["update-ref", "-d", marker, candidate])?;
    Ok(())
}

fn materialize_main(tree: &Path, base: &str, candidate: &str) -> Result<()> {
    ensure!(
        run_git(Some(tree), &["symbolic-ref", "-q", "HEAD"])? == MAIN,
        "main checkout changed during integration"
    );
    let head = run_git(Some(tree), &["rev-parse", "--verify", MAIN])?;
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
        "main moved while a checkout was pending; preserve and reconcile the current checkout"
    );
    let base_tree = run_git(
        Some(tree),
        &["rev-parse", "--verify", &format!("{base}^{{tree}}")],
    )?;
    ensure!(
        index == base_tree,
        "main index has staged edits; pending checkout preserved"
    );
    let diff = run_git(
        Some(tree),
        &["diff", "--name-only", "--ignore-submodules=none", "--"],
    )?;
    ensure!(
        diff.is_empty(),
        "main has unstaged edits; pending checkout preserved"
    );
    protect_untracked(tree, base, candidate)?;
    run_git(Some(tree), &["read-tree", "-u", "-m", base, candidate])?;
    ensure_clean(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::write_text_file;
    use std::time::{SystemTime, UNIX_EPOCH};

    // @spec WCTL-INT-003
    #[test]
    fn protects_checkout_through_hook_rejection_and_interrupted_publication() -> Result<()> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root =
            std::env::temp_dir().join(format!("workctl-receiver-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&root)?;
        let result = receiver_fixture(&root);
        std::fs::remove_dir_all(&root)?;
        result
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
        let publish = || publish_at(root, &base, &candidate, "refs/heads/candidate", &candidate);
        assert!(publish().is_err());
        assert_eq!(std::fs::read(&artifact)?, b"operator data");
        std::fs::remove_file(&artifact)?;

        let hook = hooks.join("reference-transaction");
        write_text_file(&hook, "#!/bin/sh\ntest \"$1\" != prepared\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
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
        let marker = format!("{PENDING}{base}");
        assert!(
            land_refs(
                root,
                &base,
                &candidate,
                "refs/heads/candidate",
                &base,
                &marker
            )
            .is_err()
        );
        assert_eq!(git(&["rev-parse", "HEAD"])?, base);
        land_refs(
            root,
            &base,
            &candidate,
            "refs/heads/candidate",
            &candidate,
            &marker,
        )?;
        write_text_file(&artifact, "edit during interruption")?;
        assert!(recover_pending(root).is_err());
        assert_eq!(std::fs::read(&artifact)?, b"edit during interruption");
        assert_eq!(git(&["rev-parse", &marker])?, candidate);
        fs::remove_file(&artifact)?;
        recover_pending(root)?;
        assert_eq!(std::fs::read(&artifact)?, b"reviewed");
        assert_eq!(git(&["for-each-ref", PENDING])?, "");
        assert_eq!(git(&["status", "--porcelain"])?, "");
        recover_pending(root)?;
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
