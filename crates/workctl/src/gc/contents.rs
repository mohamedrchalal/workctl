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
use std::fs::{self, DirEntry, Metadata, ReadDir};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::checkout::is_own_file;
use crate::git::complete_git_output;
use crate::scope::{is_in_scope, matches_glob, normalize_path};

/// Lists the ignored files that nobody declared disposable, sorted. Fails with the reason if the
/// checkout must not be deleted whatever its files are. `git_dir` belongs to this checkout.
// @spec WCTL-GC-005, WCTL-GC-006
pub fn ignored_files(root: &Path, git_dir: &Path, disposable: &[String]) -> Result<Vec<String>> {
    search(root, git_dir, disposable, |folder| fs::read_dir(folder))
}

/// Opens a folder. A parameter, because root on Unix opens every folder, so a test cannot make one
/// that fails everywhere.
type Open = fn(&Path) -> std::io::Result<ReadDir>;

/// Does the work of [`ignored_files`].
fn search(root: &Path, git_dir: &Path, disposable: &[String], open: Open) -> Result<Vec<String>> {
    let device = fs::symlink_metadata(root).context("cannot be read completely")?;
    let own = fs::symlink_metadata(root.join(".git")).context("cannot be read completely")?;
    ensure!(
        is_plain_folder(root) && own.is_file(),
        "is not an ordinary worktree folder"
    );
    check_submodule_data(git_dir)?;
    let mut search = Search {
        open,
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

/// Refuses a checkout that had a submodule. The repository of a submodule stays in the Git directory
/// when the submodule is gone from the index. Git then refuses to remove the worktree, even if only
/// the empty folder is left, so a preview must not promise it.
// @spec WCTL-GC-001, WCTL-GC-006
fn check_submodule_data(git_dir: &Path) -> Result<()> {
    let modules = git_dir.join("modules");
    match fs::symlink_metadata(&modules) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("cannot be read completely: its Git directory"),
        Ok(_) => {
            // The full path would be in the verbatim form that Windows gives for a resolved path.
            let name = git_dir.file_name().unwrap_or_default();
            bail!(
                "holds the repository of a submodule at `worktrees/{}/modules` in the Git directory",
                name.display()
            )
        }
    }
}

/// Returns `true` for a folder that is not a link. On Windows, junctions and mounted volumes are no
/// plain folders either.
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

/// Tracked files under the exact names that Git has for them.
///
/// Two of them can differ only in letter case, and only one may have a hidden change. A name on disk
/// can also be spelled differently from the index, because Windows and macOS keep the old spelling
/// of a renamed folder.
struct Index {
    files: HashMap<String, Tracked>,
    /// The exact name for each lower-case form, or `None` if several have the same.
    spellings: HashMap<String, Option<String>>,
}

struct Tracked {
    /// `false` if Git was told not to compare the file.
    compared: bool,
    /// An entry on disk was already found for it.
    found: bool,
}

impl Index {
    fn read(root: &Path) -> Result<Self> {
        Self::parse(&list_files(root, &["--cached", "--stage", "-v"])?)
    }

    fn parse(records: &[String]) -> Result<Self> {
        let mut index = Self {
            files: HashMap::new(),
            spellings: HashMap::new(),
        };
        for record in records {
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
            index.add(path, tag != "S" && !tag.chars().any(char::is_lowercase));
        }
        Ok(index)
    }

    fn add(&mut self, path: &str, compared: bool) {
        // A file with a merge conflict has several records.
        if let Some(known) = self.files.get_mut(path) {
            known.compared &= compared;
            return;
        }
        let file = Tracked {
            compared,
            found: false,
        };
        self.files.insert(path.to_owned(), file);
        self.spellings
            .entry(path.to_lowercase())
            .and_modify(|name| *name = None)
            .or_insert_with(|| Some(path.to_owned()));
    }

    /// Finds the tracked file for an entry on disk and says whether Git compares it. Returns `None`
    /// if the entry is not tracked, and fails if that cannot be decided.
    fn find(&mut self, path: &str) -> Result<Option<bool>> {
        let name = if self.files.contains_key(path) {
            path
        } else {
            match self.spellings.get(&path.to_lowercase()) {
                None => return Ok(None),
                Some(Some(name)) => name,
                Some(None) => bail!(
                    "contains `{path}`, which differs from several tracked files only in letter case"
                ),
            }
        };
        let Some(file) = self.files.get_mut(name) else {
            return Ok(None);
        };
        // The search can meet the one that Git does not track first, so the second one is refused,
        // whichever it is.
        ensure!(
            !file.found,
            "contains more than one spelling of `{name}`, and Git tracks only one"
        );
        file.found = true;
        Ok(Some(file.compared))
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
    open: Open,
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
        for entry in (self.open)(&folder.path).with_context(unreadable)? {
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
        // The index comes first. A project can track a file named like a lease, and Git can call a
        // tracked file ignored if the disk has its name in other letters.
        match self.index.find(&path)? {
            Some(true) => Ok(()),
            Some(false) => bail!(
                "Git was told not to compare `{path}` (assume-unchanged or skip-worktree), so a change may be hidden"
            ),
            None if parent.disposable || is_own_file(path.as_bytes()) => Ok(()),
            None if ignored => {
                if !is_in_scope(&path, self.disposable) {
                    self.found.push(path);
                }
                Ok(())
            }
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

    fn git_dir(tree: &Path) -> PathBuf {
        tree.with_file_name("repo").join(".git/worktrees/tree")
    }

    fn reason(root: &Path) -> String {
        ignored_files(root, &git_dir(root), &["**".to_owned()])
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
            ignored_files(&tree, &git_dir(&tree), &globs)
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

        // Git also refuses after the submodule is gone, as long as it has its folder.
        run_git(
            Some(&tree),
            &["update-index", "--force-remove", "vendor/lib"],
        )?;
        assert_eq!(reason(&tree), "");
        let path = tree.to_str().context("UTF-8 fixture path")?;
        fs::create_dir(git_dir(&tree).join("modules"))?;
        assert!(run_git(Some(&base.join("repo")), &["worktree", "remove", path]).is_err());
        let found = reason(&tree);
        assert_eq!(
            found,
            "holds the repository of a submodule at `worktrees/tree/modules` in the Git directory"
        );
        fs::remove_dir_all(base)?;
        Ok(())
    }

    /// A case-sensitive file system can hold all of these at once. The order in which the search
    /// meets them must not matter.
    // @spec WCTL-GC-002, WCTL-GC-006
    #[test]
    fn tracked_names_that_differ_only_in_letter_case_are_kept_apart() -> Result<()> {
        let index = |tags: [(&str, &str); 2]| {
            let record = |(tag, name): (&str, &str)| format!("{tag} 100644 0 0\t{name}");
            Index::parse(&tags.map(record))
        };
        for tags in [
            [("h", "Notes.txt"), ("H", "notes.txt")],
            [("H", "notes.txt"), ("S", "Notes.txt")],
        ] {
            let mut both = index(tags)?;
            assert_eq!(both.find("notes.txt")?, Some(true));
            assert_eq!(both.find("Notes.txt")?, Some(false));
            assert!(both.find("NOTES.txt").is_err());
        }
        // One file that is not tracked, next to one that is.
        for (first, second) in [("README.md", "readme.md"), ("readme.md", "README.md")] {
            let mut one = index([("H", "readme.md"), ("H", "src/lib.rs")])?;
            assert_eq!(one.find(first)?, Some(true));
            assert!(one.find(second).is_err());
            // A renamed folder alone is no doubt.
            assert_eq!(one.find("SRC/lib.rs")?, Some(true));
            assert_eq!(one.find("other")?, None);
        }
        // Several records of one file, as during a merge conflict. One flag is enough.
        let mut conflict = index([("h", "a"), ("M", "a")])?;
        assert_eq!(conflict.find("a")?, Some(false));
        Ok(())
    }

    /// Keeps everybody else from listing a folder until the result is dropped. A handle that shares
    /// nothing also stops an administrator, whose backup rights open a folder despite a denied
    /// permission.
    #[cfg(windows)]
    fn close(folder: &Path) -> Result<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        Ok(fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            // Without this, Windows opens files only.
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)?)
    }

    /// A folder without permissions. Dropping it makes it readable again.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    /// Keeps everybody but root from listing a folder until the result is dropped.
    #[cfg(unix)]
    fn close(folder: &Path) -> Result<Closed> {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o000))?;
        Ok(Closed(folder.to_path_buf()))
    }

    /// Git reports an ignored folder as a whole and does not look inside, so it gives no warning and
    /// only the search can notice. Only the verdict is tested. Nothing here deletes a checkout.
    // @spec WCTL-GC-006
    #[test]
    fn an_unreadable_folder_inside_a_disposable_one_keeps_the_checkout() -> Result<()> {
        let (base, tree) = worktree("unreadable")?;
        let secret = tree.join("target/secret");
        fs::create_dir_all(&secret)?;
        fs::write(secret.join("work.txt"), "x")?;
        let closed = close(&secret)?;
        let refused: Open = |folder| {
            if folder.ends_with("target/secret") {
                return Err(ErrorKind::PermissionDenied.into());
            }
            fs::read_dir(folder)
        };
        // Root on Unix can open every folder, so only the error that is made up is left there.
        let real: Option<Open> = match fs::read_dir(&secret) {
            Err(_) => Some(|folder| fs::read_dir(folder)),
            Ok(_) if cfg!(unix) => None,
            Ok(_) => bail!("the folder can be listed"),
        };
        assert_eq!(read_ignored(&tree)?, HashSet::from(["target".to_owned()]));
        for open in real.into_iter().chain([refused]) {
            for disposable in [&["target/**".to_owned()][..], &[]] {
                let found = search(&tree, &git_dir(&tree), disposable, open)
                    .err()
                    .map(|error| format!("{error:#}"))
                    .unwrap_or_default();
                assert!(
                    found.starts_with("cannot be read completely: `target/secret`"),
                    "{disposable:?}: {found}"
                );
            }
        }
        // The same folder is no obstacle once it can be read.
        drop(closed);
        assert_eq!(reason(&tree), "");
        fs::remove_dir_all(base)?;
        Ok(())
    }

    /// Only the verdict is tested. Nothing is mounted or deleted.
    // @spec WCTL-GC-006
    #[cfg(unix)]
    #[test]
    fn a_folder_on_another_device_is_a_mount_point() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let root = fs::symlink_metadata("/")?;
        let mounted = ["/proc", "/dev"]
            .iter()
            .filter_map(|path| fs::symlink_metadata(path).ok())
            .find(|meta| meta.is_dir() && meta.dev() != root.dev())
            .context("neither /proc nor /dev is mounted here")?;
        assert_eq!(leads_away(&mounted, &root), Some("a mount point"));
        assert_eq!(leads_away(&mounted, &mounted), None);
        assert_eq!(leads_away(&root, &root), None);
        // Git removes a link as a link, whatever is behind it.
        let (base, tree) = worktree("mounted")?;
        let link = tree.join("link");
        std::os::unix::fs::symlink(&base, &link)?;
        assert_eq!(leads_away(&fs::symlink_metadata(&link)?, &mounted), None);
        assert!(is_plain_folder(&tree) && !is_plain_folder(&link));
        fs::remove_file(link)?;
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
