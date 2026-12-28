//! Looks at every entry of a checkout before it is deleted.
//!
//! `git status` says nothing about ignored files, and `git worktree remove` deletes them together
//! with any repository that lies in an ignored folder. On Windows it can also follow a junction and
//! delete what is behind it. Whatever cannot be explained here therefore keeps the checkout.
//!
//! The search reads every folder once, build output included, and no file. On Windows, 100,000 files
//! in 2,000 folders take about two seconds. `--apply` searches twice, and deleting them takes far
//! longer.

use std::collections::{HashMap, HashSet};
use std::fs::{self, DirEntry, Metadata};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::checkout::{LEASE_FILE, LEASE_TEMP_FILE};
use crate::git::complete_git_output;
use crate::scope::{is_in_scope, matches_glob, normalize_path};

/// Lists the ignored files that nobody declared disposable, sorted. Fails with the reason if the
/// checkout must not be deleted whatever its files are.
// @spec WCTL-GC-005, WCTL-GC-006
pub fn ignored_files(root: &Path, disposable: &[String]) -> Result<Vec<String>> {
    let device = fs::symlink_metadata(root).context("cannot be read completely")?;
    let own = fs::symlink_metadata(root.join(".git")).context("cannot be read completely")?;
    ensure!(
        is_plain_folder(root) && own.is_file(),
        "is not an ordinary worktree folder"
    );
    let mut search = Search {
        device,
        index: Index::read(root)?,
        ignored: read_ignored(root)?,
        disposable,
        pending: vec![Folder::root(root)],
        found: Vec::new(),
    };
    while let Some(folder) = search.pending.pop() {
        search.visit(&folder)?;
    }
    search.found.sort();
    Ok(search.found)
}

/// Returns `true` for a folder that is not a link, a junction or a place where a volume is mounted.
pub fn is_plain_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && leads_away(&meta, &meta).is_none())
}

/// Says why an entry must not be entered or deleted.
#[cfg(windows)]
fn leads_away(meta: &Metadata, _root: &Metadata) -> Option<&'static str> {
    use std::os::windows::fs::MetadataExt;
    const DIRECTORY: u32 = 0x10;
    const REPARSE_POINT: u32 = 0x400;
    // Any folder with a reparse point counts, also a kind that the standard library does not call
    // a link. Links to files do not have the directory flag.
    let both = DIRECTORY | REPARSE_POINT;
    (meta.file_attributes() & both == both).then_some("a junction or a link to a directory")
}

/// Says why an entry must not be entered or deleted. Git removes symbolic links as links here. A
/// folder mounted from the same file system cannot be told apart.
#[cfg(unix)]
fn leads_away(meta: &Metadata, root: &Metadata) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_dir() && meta.dev() != root.dev()).then_some("a mount point")
}

/// Tracked files, with `false` for those that Git was told not to compare. Letter case is ignored,
/// because a folder on disk can be spelled differently from the index.
struct Index(HashMap<String, bool>);

impl Index {
    fn read(root: &Path) -> Result<Self> {
        let mut files = HashMap::new();
        for record in list_files(root, &["--cached", "--stage", "-v"])? {
            // `<tag> <mode> <object> <stage>\t<path>`
            let (fields, path) = record
                .split_once('\t')
                .context("unexpected output from git ls-files")?;
            let mut fields = fields.split(' ');
            let tag = fields.next().unwrap_or_default();
            // `git worktree remove` refuses these, so a preview must not promise a removal.
            ensure!(
                fields.next() != Some("160000"),
                "contains a submodule at `{path}`"
            );
            // Lower case stands for assume-unchanged and `S` for skip-worktree.
            let compared = tag != "S" && !tag.chars().any(char::is_lowercase);
            files.insert(path.to_lowercase(), compared);
        }
        Ok(Self(files))
    }
}

/// Reads ignored files and folders. A folder that is ignored as a whole is one entry.
fn read_ignored(root: &Path) -> Result<HashSet<String>> {
    let options = ["--others", "--ignored", "--exclude-standard", "--directory"];
    let records = list_files(root, &options)?;
    Ok(records
        .iter()
        .map(|path| path.trim_end_matches('/').to_owned())
        .collect())
}

/// Runs `git ls-files` without helpers that the repository configures.
fn list_files(root: &Path, options: &[&str]) -> Result<Vec<String>> {
    let mut args = vec!["-c", "core.fsmonitor=false", "ls-files", "-z"];
    args.extend_from_slice(options);
    let output = complete_git_output(root, &args).context("cannot be read completely")?;
    let text = String::from_utf8(output)
        .context("cannot be read completely: a path is not valid Unicode")?;
    Ok(text
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(str::to_owned)
        .collect())
}

struct Folder {
    path: PathBuf,
    /// Path as Git writes it. Empty for the checkout itself.
    name: String,
    ignored: bool,
    disposable: bool,
}

impl Folder {
    fn root(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            name: String::new(),
            ignored: false,
            disposable: false,
        }
    }

    fn shown(&self) -> &str {
        if self.name.is_empty() {
            "."
        } else {
            &self.name
        }
    }
}

struct Search<'a> {
    device: Metadata,
    index: Index,
    ignored: HashSet<String>,
    disposable: &'a [String],
    pending: Vec<Folder>,
    found: Vec<String>,
}

impl Search<'_> {
    fn visit(&mut self, folder: &Folder) -> Result<()> {
        let unreadable = || format!("cannot be read completely: `{}`", folder.shown());
        // A repository without a working tree has no `.git`, only these three.
        let mut parts = ["HEAD", "objects", "refs"].map(|name| (name, false));
        for entry in fs::read_dir(&folder.path).with_context(unreadable)? {
            let entry = entry.with_context(unreadable)?;
            let Ok(name) = entry.file_name().into_string() else {
                bail!("{}: a name is not valid Unicode", unreadable());
            };
            for (part, present) in &mut parts {
                *present |= name.eq_ignore_ascii_case(part);
            }
            let is_own = folder.name.is_empty() && name == ".git";
            ensure!(
                is_own || !name.eq_ignore_ascii_case(".git"),
                "contains another Git repository or worktree at `{}`",
                folder.shown()
            );
            if !is_own {
                self.enter(folder, &entry, &name)?;
            }
        }
        ensure!(
            parts.iter().any(|(_, present)| !present),
            "contains another Git repository or worktree at `{}`",
            folder.shown()
        );
        Ok(())
    }

    /// Queues a folder or judges a file.
    fn enter(&mut self, parent: &Folder, entry: &DirEntry, name: &str) -> Result<()> {
        let path = if parent.name.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", parent.name)
        };
        let unreadable = || format!("cannot be read completely: `{path}`");
        let kind = entry.file_type().with_context(unreadable)?;
        if !kind.is_file() {
            // This does not follow links either.
            let meta = entry.metadata().with_context(unreadable)?;
            if let Some(what) = leads_away(&meta, &self.device) {
                bail!("contains {what} at `{path}`");
            }
        }
        let ignored = parent.ignored || self.ignored.contains(&path);
        if kind.is_dir() {
            let disposable = parent.disposable || (ignored && covers(self.disposable, &path));
            self.pending.push(Folder {
                path: entry.path(),
                name: path,
                ignored,
                disposable,
            });
            return Ok(());
        }
        if parent.disposable || path == LEASE_FILE || path == LEASE_TEMP_FILE {
            return Ok(());
        }
        if ignored {
            if !is_in_scope(&path, self.disposable) {
                self.found.push(path);
            }
            return Ok(());
        }
        match self.index.0.get(&path.to_lowercase()) {
            Some(true) => Ok(()),
            Some(false) => bail!(
                "Git was told not to compare `{path}` (assume-unchanged or skip-worktree), so a change may be hidden"
            ),
            None => bail!("contains `{path}`, which Git reports neither as tracked nor as ignored"),
        }
    }
}

/// Returns `true` if a glob matches everything below `folder`, so that its files need no comparison.
fn covers(globs: &[String], folder: &str) -> bool {
    globs.iter().any(|glob| {
        let glob = normalize_path(glob);
        (glob == "**" || glob.ends_with("/**")) && matches_glob(&glob, folder)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::run_git;

    /// Creates a linked worktree with one commit in a new temporary directory.
    fn worktree(name: &str) -> Result<(PathBuf, PathBuf)> {
        let stamp = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
        let name = format!("workctl-contents-{name}-{}-{stamp}", std::process::id());
        let base = std::env::temp_dir().join(name);
        let tree = base.join("tree");
        fs::create_dir_all(base.join("repo"))?;
        let repo = base.join("repo");
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.name", "Contents test"],
            &["config", "user.email", "contents-tests@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            run_git(Some(&repo), args)?;
        }
        fs::write(repo.join(".gitignore"), "target/\n*.log\n")?;
        run_git(Some(&repo), &["add", "."])?;
        run_git(Some(&repo), &["commit", "-m", "base"])?;
        let path = tree.to_str().context("UTF-8 fixture path")?;
        run_git(Some(&repo), &["worktree", "add", "-b", "task/t", path])?;
        Ok((base, tree))
    }

    fn reason(root: &Path) -> String {
        ignored_files(root, &["**".to_owned()])
            .err()
            .map(|error| format!("{error:#}"))
            .unwrap_or_default()
    }

    // @spec WCTL-GC-005, WCTL-CFG-012
    #[test]
    fn only_ignored_files_outside_the_disposable_ones_are_listed() -> Result<()> {
        let (base, tree) = worktree("listed")?;
        fs::create_dir_all(tree.join("target/debug"))?;
        fs::create_dir_all(tree.join("logs/old"))?;
        for file in [
            ".worktree-lease.json",
            "target/notes.txt",
            "target/debug/app.log",
            "logs/old/a.log",
            "b.log",
        ] {
            fs::write(tree.join(file), "x")?;
        }
        let exclude = base.join("repo/.git/info/exclude");
        fs::write(exclude, "/.worktree-lease.json\n")?;
        let listed = |globs: &[&str]| {
            let globs: Vec<String> = globs.iter().map(|glob| (*glob).to_owned()).collect();
            ignored_files(&tree, &globs)
        };
        let all = ["b.log", "logs/old/a.log", "target/debug/app.log"];
        assert_eq!(listed(&[])?, [&all[..], &["target/notes.txt"]].concat());
        assert_eq!(listed(&["target/**"])?, all[..2]);
        assert_eq!(listed(&["**/*.log"])?, ["target/notes.txt"]);
        assert_eq!(listed(&["target/debug/**", "logs/*"])?.len(), 3);
        assert_eq!(listed(&["**"])?.len(), 0);

        // A new file that is not ignored cannot be explained, whatever is disposable.
        fs::write(tree.join("draft.txt"), "x")?;
        assert!(reason(&tree).contains("`draft.txt`"), "{}", reason(&tree));
        fs::remove_dir_all(base)?;
        Ok(())
    }

    /// Git refuses to remove a worktree with a submodule, so a preview must not promise it.
    // @spec WCTL-GC-001, WCTL-GC-006
    #[test]
    fn submodules_and_copies_of_git_directories_are_obstacles() -> Result<()> {
        let (base, tree) = worktree("obstacles")?;
        let store = tree.join("target/backup");
        fs::create_dir_all(store.join("objects"))?;
        fs::create_dir_all(store.join("refs"))?;
        assert_eq!(reason(&tree), "");
        fs::write(store.join("HEAD"), "ref: refs/heads/main\n")?;
        assert!(reason(&tree).contains("Git repository or worktree at `target/backup`"));
        fs::remove_dir_all(&store)?;

        let head = run_git(Some(&tree), &["rev-parse", "HEAD"])?;
        let link = format!("160000,{head},vendor/lib");
        run_git(
            Some(&tree),
            &["update-index", "--add", "--cacheinfo", &link],
        )?;
        assert_eq!(reason(&tree), "contains a submodule at `vendor/lib`");
        fs::remove_dir_all(base)?;
        Ok(())
    }

    /// Only the verdict is tested. Nothing here deletes a checkout.
    // @spec WCTL-GC-004, WCTL-GC-006
    #[cfg(windows)]
    #[test]
    fn a_checkout_that_is_itself_a_junction_is_refused() -> Result<()> {
        let (base, tree) = worktree("junction")?;
        let link = base.join("link");
        let made = crate::command::at(None, "cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&tree)
            .output()?;
        ensure!(made.status.success(), "{made:?}");
        assert!(is_plain_folder(&tree) && !is_plain_folder(&link));
        assert_eq!(reason(&tree), "");
        assert_eq!(reason(&link), "is not an ordinary worktree folder");
        fs::remove_dir(&link)?;
        assert!(tree.join(".gitignore").is_file());
        fs::remove_dir_all(base)?;
        Ok(())
    }
}
