//! Read-only identification and inspection of the Git worktree that belongs to a task.
//!
//! Nothing here writes to the repository. Identity is established with `git rev-parse` before
//! `git status` runs, so configuration from an unrelated repository is never exercised.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde::Serialize;

use crate::command;
use crate::config::printable;
use crate::db::{TaskRecord, fetch_task, open_db_readonly};
use crate::git::{
    checked_git_output, complete_git_output, current_branch, find_revision, git_output, hash_bytes,
    run_git, show_path,
};
use crate::lease::{LeaseLock, WorktreeLease};
use crate::readiness::is_active_task_claim;
use crate::rules::{self, Rules};
use crate::worktrees::{
    WorktreeEntry, WorktreeHead, WorktreeRole, list_worktrees, primary, same_path,
};

/// Lease file at the root of a claimed worktree.
pub const LEASE_FILE: &str = ".worktree-lease.json";
/// Partially written lease, renamed over [`LEASE_FILE`] once complete.
pub const LEASE_TEMP_FILE: &str = ".worktree-lease.json.tmp";
/// Everything that workctl itself puts into a checkout. It is never work, and goes with the checkout.
pub const OWN_FILES: [&str; 2] = [LEASE_FILE, LEASE_TEMP_FILE];

/// Code of the problem that several branches of a task are one to the disk.
pub const AMBIGUOUS_BRANCH: &str = "ambiguous_branch";
/// Code of the problem that Git cannot read the branch of a task.
pub const UNREADABLE_BRANCH: &str = "unreadable_branch";
/// Code for a checkout that nobody can judge, because the task is changing hands at this moment.
pub const BEING_CLAIMED: &str = "being_claimed";
/// Code for a checkout that Git has registered, but that is not there.
const MISSING_CHECKOUT: &str = "missing_checkout";
/// Code for a checkout that is on no branch.
const DETACHED_HEAD: &str = "detached_head";

/// Longest accepted task ID. Keeps worktree paths usable on Windows.
const MAX_ID_LEN: usize = 100;
/// Commits of an unrecorded branch that a refusal lists.
const MAX_LISTED_COMMITS: usize = 10;
/// Characters of a commit subject that are shown.
const MAX_SUBJECT_CHARS: usize = 72;
/// Paths passed to one `git hash-object` call, kept below the Windows command-line limit.
const HASH_ARG_BYTES: usize = 16 * 1024;

/// What was found at a task's expected checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutStatus {
    /// Nothing exists there and Git has no record of it.
    Absent,
    /// This task's own worktree without unfinished work.
    Clean,
    /// This task's own worktree with unfinished work.
    Dirty,
    /// Something that must not be claimed, resumed or written.
    Unsafe,
}

/// Specific reason why a checkout blocks an ordinary claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub detail: String,
}

impl Problem {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

// Lets a reason keep its code on the way through functions that also fail in other ways.
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for Problem {}

/// Counts of unfinished changes. One file can be both staged and unstaged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ChangeCounts {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub unmerged: usize,
}

impl ChangeCounts {
    const fn add(&mut self, kind: ChangeKind) {
        match kind {
            ChangeKind::Staged => self.staged += 1,
            ChangeKind::Unstaged => self.unstaged += 1,
            ChangeKind::Untracked => self.untracked += 1,
            ChangeKind::Unmerged => self.unmerged += 1,
        }
    }

    /// Renders the nonzero counts, such as `1 staged, 2 untracked`.
    #[must_use]
    pub fn describe(self) -> String {
        let parts: Vec<String> = [
            (self.staged, "staged"),
            (self.unstaged, "unstaged"),
            (self.untracked, "untracked"),
            (self.unmerged, "unmerged"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect();
        if parts.is_empty() {
            "no changed files".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// One way in which a path differs from HEAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Staged,
    Unstaged,
    Untracked,
    Unmerged,
}

impl ChangeKind {
    /// Lowercase name used by text output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
            Self::Untracked => "untracked",
            Self::Unmerged => "unmerged",
        }
    }
}

/// One changed path and the ways in which it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub changes: Vec<ChangeKind>,
}

/// What Git is in the middle of in a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Am,
    Rebase,
    Merge,
    CherryPick,
    Revert,
    Bisect,
}

impl Operation {
    /// Returns `true` if it detaches HEAD and notes the branch that it started on.
    #[must_use]
    pub const fn detaches_head(self) -> bool {
        matches!(self, Self::Rebase | Self::Bisect)
    }

    /// The command that ends it and goes back to where it began.
    #[must_use]
    pub const fn abort_command(self) -> &'static str {
        match self {
            Self::Am => "git am --abort",
            Self::Rebase => "git rebase --abort",
            Self::Merge => "git merge --abort",
            Self::CherryPick => "git cherry-pick --abort",
            Self::Revert => "git revert --abort",
            Self::Bisect => "git bisect reset",
        }
    }
}

/// The name in messages, JSON, the event history and the state digest. That of `git am` has two words
/// because messages say "a git am in progress".
impl std::fmt::Display for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Am => "git am",
            Self::Rebase => "rebase",
            Self::Merge => "merge",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Bisect => "bisect",
        })
    }
}

impl Serialize for Operation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Contents of the lease file, as far as they could be read safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseFile {
    Missing,
    Unreadable,
    Present(WorktreeLease),
}

/// Commits that somebody else put on a task's branch before workctl ever used it. A claim would make
/// them part of the submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrecordedCommits {
    /// The branch as Git spells it, which can differ from the task's name for it in letter case. Git
    /// finds a branch that it keeps in a list only by this name.
    pub branch: String,
    /// Branch or revision that lacks them.
    pub base: String,
    /// Their object IDs, newest first.
    pub ids: Vec<String>,
}

impl UnrecordedCommits {
    /// Renders the number of commits and what lacks them.
    #[must_use]
    pub fn describe(&self) -> String {
        let count = self.ids.len();
        let noun = if count == 1 { "commit" } else { "commits" };
        format!("{count} {noun} that `{}` lacks", self.base)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawChange {
    path: PathBuf,
    display: String,
    kinds: Vec<ChangeKind>,
}

/// Complete observation of one task's checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub expected_path: Option<PathBuf>,
    pub observed_path: Option<PathBuf>,
    pub expected_branch: String,
    pub observed_branch: Option<String>,
    pub head: Option<String>,
    pub status: CheckoutStatus,
    pub problem: Option<Problem>,
    /// Why the repository's configuration does not allow new ownership of this task.
    pub config_problem: Option<Problem>,
    /// Commits that nobody has accepted, if the ledger never recorded the branch.
    pub unrecorded: Option<UnrecordedCommits>,
    pub changes: ChangeCounts,
    pub operation: Option<Operation>,
    pub lease_file: LeaseFile,
    entries: Vec<u8>,
    raw: Vec<RawChange>,
    stamps: Vec<Stamp>,
}

impl Checkout {
    const fn new(expected_path: Option<PathBuf>, expected_branch: String) -> Self {
        Self {
            expected_path,
            observed_path: None,
            expected_branch,
            observed_branch: None,
            head: None,
            status: CheckoutStatus::Absent,
            problem: None,
            config_problem: None,
            unrecorded: None,
            changes: ChangeCounts {
                staged: 0,
                unstaged: 0,
                untracked: 0,
                unmerged: 0,
            },
            operation: None,
            lease_file: LeaseFile::Missing,
            entries: Vec::new(),
            raw: Vec::new(),
            stamps: Vec::new(),
        }
    }

    /// A checkout that does not exist yet, for ledger tests without a repository.
    #[cfg(test)]
    pub fn absent(branch: &str) -> Self {
        Self::new(None, branch.to_owned())
    }

    fn refuse(mut self, problem: Problem) -> Self {
        self.status = CheckoutStatus::Unsafe;
        self.problem = Some(problem);
        self
    }

    /// Accepts the commits in `ids`. If the branch has any other, none is accepted, because nobody
    /// has seen it.
    // @spec WCTL-LEASE-007
    #[must_use]
    pub fn adopting(mut self, ids: &[String]) -> Self {
        let accepted: BTreeSet<&String> = ids.iter().collect();
        self.unrecorded = self
            .unrecorded
            .filter(|found| !found.ids.iter().all(|id| accepted.contains(id)));
        self
    }

    /// Returns `true` when the work here can be handed to a new owner in place.
    #[must_use]
    pub const fn resumable(&self) -> bool {
        matches!(self.status, CheckoutStatus::Clean | CheckoutStatus::Dirty)
    }

    /// Returns the verified worktree root.
    pub fn verified_root(&self) -> Result<&Path> {
        ensure!(self.resumable(), "the task has no verified checkout");
        self.expected_path
            .as_deref()
            .context("a verified checkout has no path")
    }

    fn has_problem(&self, code: &str) -> bool {
        self.problem
            .as_ref()
            .is_some_and(|problem| problem.code == code)
    }

    /// Tells a deleted checkout that Git still has registered from one that is out of reach. A
    /// missing parent folder can be a drive that is not connected.
    // @spec WCTL-HAND-001
    #[must_use]
    pub fn is_missing(&self) -> bool {
        let parent = self.expected_path.as_deref().and_then(Path::parent);
        self.has_problem(MISSING_CHECKOUT) && parent.is_some_and(Path::is_dir)
    }

    /// Returns `true` if the caller stands in this checkout of the task `id`, although `here` is not
    /// where it belongs.
    ///
    /// The branch alone does not show that, because a rebase detaches HEAD. Git's registration names
    /// the old place until `git worktree repair` runs, and the lease file moves with the folder.
    // @spec WCTL-HAND-001
    pub fn is_moved_to(&self, here: &Path, id: &str) -> Result<bool> {
        if current_branch()? == self.expected_branch || lease_names(here, id) {
            return Ok(true);
        }
        let git_dir = git_dir_at(here)?;
        // The primary checkout has no such file.
        let Ok(Some(registered)) = read_note(&git_dir.join("gitdir")) else {
            return Ok(false);
        };
        let expected = self.expected_path.as_deref();
        Ok(expected.is_some_and(|expected| names_missing(&git_dir, &registered, expected)))
    }

    /// A rebase or bisect detaches HEAD and notes the branch it started on. If that is the task's
    /// branch, this is still the task's checkout, with an operation in progress.
    // @spec WCTL-HAND-001
    pub fn is_detached_for_now(&self) -> Result<bool> {
        let paused = self.operation.is_some_and(Operation::detaches_head);
        match &self.observed_path {
            Some(root) if paused && self.has_problem(DETACHED_HEAD) => {
                paused_on(root, &self.expected_branch)
            }
            _ => Ok(false),
        }
    }

    /// Lists changed files in Git's order.
    #[must_use]
    pub fn files(&self) -> Vec<ChangedFile> {
        self.raw
            .iter()
            .map(|change| ChangedFile {
                path: change.display.clone(),
                changes: change.kinds.clone(),
            })
            .collect()
    }

    /// Cheap comparison used inside the ledger transaction. File sizes and timestamps stand in for
    /// content that [`Self::state_digest`] already hashed.
    #[must_use]
    pub fn same_observation(&self, other: &Self) -> bool {
        self.status == other.status
            && self.expected_path == other.expected_path
            && self.head == other.head
            && self.observed_branch == other.observed_branch
            && self.operation == other.operation
            && self.entries == other.entries
            && self.stamps == other.stamps
    }

    /// Digest of HEAD, branch, index entries, the operation in progress and the content of every
    /// changed or untracked file. The lease file is excluded, so an interrupted transfer does not
    /// alter it.
    // @spec WCTL-REC-001, WCTL-REC-003
    pub fn state_digest(&self) -> Result<String> {
        let root = self.verified_root()?;
        let mut manifest = format!(
            "workctl-state-1\0{}\0{}\0{}\0",
            self.head.as_deref().unwrap_or("-"),
            self.observed_branch.as_deref().unwrap_or("-"),
            self.operation
                .map_or_else(|| "-".to_owned(), |operation| operation.to_string())
        )
        .into_bytes();
        manifest.extend_from_slice(&self.entries);
        for content in self.content_ids(root)? {
            manifest.push(0);
            manifest.extend_from_slice(content.as_bytes());
        }
        let digest = hash_bytes(root, &manifest)?;
        Ok(digest.chars().take(16).collect())
    }

    fn content_ids(&self, root: &Path) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let mut batch: Vec<&Path> = Vec::new();
        let mut size = 0;
        // Purely staged content is already identified by its index entry.
        let in_tree = |change: &&RawChange| change.kinds != [ChangeKind::Staged];
        for change in self.raw.iter().filter(in_tree) {
            let full = root.join(&change.path);
            let kind = fs::symlink_metadata(&full).map(|meta| meta.file_type());
            let marker = match kind {
                Ok(kind) if kind.is_file() => None,
                Ok(kind) if kind.is_symlink() => {
                    Some(format!("link:{}", fs::read_link(&full)?.to_string_lossy()))
                }
                Ok(_) => Some("directory".to_owned()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Some("absent".to_owned())
                }
                Err(error) => {
                    return Err(error).context("a changed file could not be read");
                }
            };
            if let Some(marker) = marker {
                hash_files(root, &mut batch, &mut ids)?;
                size = 0;
                ids.push(marker);
                continue;
            }
            size += change.path.as_os_str().len() + 1;
            if size > HASH_ARG_BYTES {
                hash_files(root, &mut batch, &mut ids)?;
                size = change.path.as_os_str().len() + 1;
            }
            batch.push(&change.path);
        }
        hash_files(root, &mut batch, &mut ids)?;
        Ok(ids)
    }
}

fn hash_files(root: &Path, batch: &mut Vec<&Path>, ids: &mut Vec<String>) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let args = ["hash-object", "--no-filters", "--"];
    let output = command::at(Some(root), "git")
        .args(args)
        .args(batch.iter())
        .output()
        .context("failed to execute git hash-object")?;
    let text = checked_git_output(&output, &args)
        .context("the checkout changed while it was being inspected; inspect it again")?;
    let before = ids.len();
    ids.extend(text.lines().map(str::to_owned));
    ensure!(
        ids.len() - before == batch.len(),
        "git hash-object returned an unexpected number of results"
    );
    batch.clear();
    Ok(())
}

/// Checkouts observed for tasks that could be claimed, keyed by task ID.
pub type Observations = BTreeMap<String, Checkout>;

/// Repository facts shared by every checkout inspection in one command.
#[derive(Debug, Clone)]
pub struct RepoLayout {
    common_dir: PathBuf,
    primary_root: PathBuf,
    /// Where the command runs. Without a target branch, new task branches start at its HEAD.
    start: PathBuf,
    worktrees: Vec<WorktreeEntry>,
    /// Full names of the branches below `task/`, without letter case.
    task_branches: BTreeSet<String>,
    /// Rules in force, or why there are none that can be used.
    rules: Result<Rules, String>,
}

impl RepoLayout {
    /// Reads Git's worktree registrations and the configuration from any checkout.
    pub fn discover(cwd: &Path, ledger: &Connection) -> Result<Self> {
        let common = run_git(
            Some(cwd),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let worktrees = list_worktrees(cwd, &[])?;
        let primary_root = primary(&worktrees)
            .context("Git reported no primary worktree")?
            .to_path_buf();
        Ok(Self {
            common_dir: PathBuf::from(common),
            primary_root,
            start: cwd.to_path_buf(),
            worktrees,
            task_branches: list_task_branches(cwd)?,
            rules: rules::load(Some(ledger), cwd).map_err(|error| format!("{error:#}")),
        })
    }

    /// Reads the worktree registrations and branches again under the same rules.
    pub fn refreshed(self, cwd: &Path) -> Result<Self> {
        Ok(Self {
            worktrees: list_worktrees(cwd, &[])?,
            task_branches: list_task_branches(cwd)?,
            ..self
        })
    }

    /// Returns the rules in force. An evaluated claimable task always has them.
    // @spec WCTL-CFG-002
    pub fn rules(&self) -> Result<&Rules> {
        self.rules.as_ref().map_err(|why| anyhow::anyhow!("{why}"))
    }

    /// Git directory shared by every checkout of this repository.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    #[cfg(test)]
    pub fn primary_root_for_test(&self) -> &Path {
        &self.primary_root
    }

    /// Checkout that the configuration assigns to a task without one.
    // @spec WCTL-CFG-005
    fn derived_path(&self, slug: &str) -> Result<PathBuf, Problem> {
        let unusable = |why: String| Problem::new("config_invalid", why);
        let config = &self
            .rules
            .as_ref()
            .map_err(|why| unusable(why.clone()))?
            .config;
        config
            .checkout_path(&self.primary_root, slug)
            .ok_or_else(|| {
                unusable(format!(
                    "worktree_path `{}` leaves the file system from `{}`",
                    config.worktree_path,
                    show_path(&self.primary_root)
                ))
            })
    }

    /// Refuses a new checkout that would show up as untracked files in the primary checkout.
    // @spec WCTL-CFG-005
    fn check_location(&self, path: &Path) -> Result<(), Problem> {
        // Resolves links and letter case in whatever part of the path exists already.
        let existing = path.ancestors().find_map(|dir| fs::canonicalize(dir).ok());
        let primary = fs::canonicalize(&self.primary_root).ok();
        let inside =
            matches!((&existing, &primary), (Some(at), Some(root)) if at.starts_with(root));
        if !inside {
            return Ok(());
        }
        let shown = self.display(path);
        let ignored = path.to_str().map(|name| {
            git_output(
                Some(&self.primary_root),
                &["check-ignore", "--quiet", "--", name],
            )
        });
        if matches!(ignored, Some(Ok(output)) if output.status.success()) {
            return Ok(());
        }
        Err(Problem::new(
            "worktree_path_not_ignored",
            format!(
                "checkouts would be created inside the repository at `{shown}`, which Git does not ignore; add the directory to .gitignore or change worktree_path"
            ),
        ))
    }

    fn note_path(&self, slug: &str) -> PathBuf {
        self.common_dir
            .join("workctl-provision")
            .join(format!("wt-{slug}"))
    }

    /// Remembers where a new checkout is about to be created, in case this process dies before the
    /// ledger records it and the configured location changes. It only says where to look.
    // @spec WCTL-CFG-005
    pub fn note_checkout(&self, id: &str, path: &Path) -> Result<()> {
        let note = self.note_path(&id.to_lowercase());
        fs::create_dir_all(self.common_dir.join("workctl-provision"))?;
        let text = path.to_str().context("worktree path is not valid UTF-8")?;
        fs::write(&note, text).with_context(|| format!("failed to write {}", show_path(&note)))
    }

    /// Drops the note once the ledger records the checkout. A leftover note does no harm.
    pub fn forget_checkout_note(&self, id: &str) {
        let _ = fs::remove_file(self.note_path(&id.to_lowercase()));
    }

    fn noted_checkout(&self, slug: &str) -> Option<PathBuf> {
        let path = PathBuf::from(fs::read_to_string(self.note_path(slug)).ok()?);
        (path.is_absolute() && fs::symlink_metadata(&path).is_ok()).then_some(path)
    }

    /// Finds a checkout of `task` that is registered at an unexpected place and has a detached
    /// HEAD, so that its branch does not give it away. The lease file moves with the folder, and a
    /// rebase or bisect notes the branch that it started on.
    // @spec WCTL-HAND-001
    pub fn detached_elsewhere(&self, task: &TaskRecord, branch: &str) -> Option<&Path> {
        let belongs =
            |root: &Path| lease_names(root, &task.id) || paused_on(root, branch).unwrap_or(false);
        self.worktrees
            .iter()
            .filter(|entry| entry.role == WorktreeRole::Linked)
            .filter(|entry| entry.head == WorktreeHead::Detached)
            .map(|entry| entry.path.as_path())
            .find(|root| belongs(root))
    }

    /// Formats `path` relative to the primary checkout when it is a sibling or inside it. The
    /// primary checkout itself is `.`.
    #[must_use]
    pub fn display(&self, path: &Path) -> String {
        let shown = if path == self.primary_root {
            PathBuf::from(".")
        } else if let Ok(inside) = path.strip_prefix(&self.primary_root) {
            inside.to_path_buf()
        } else if let Some(beside) = self
            .primary_root
            .parent()
            .and_then(|parent| path.strip_prefix(parent).ok())
        {
            Path::new("..").join(beside)
        } else {
            path.to_path_buf()
        };
        shown.to_string_lossy().replace('\\', "/")
    }

    /// Observes the checkout of one task. Failures become an unsafe checkout with a reason.
    // @spec WCTL-REC-001, WCTL-REC-004, WCTL-LEASE-006, WCTL-CFG-009
    #[must_use]
    pub fn inspect(&self, task: &TaskRecord, all: &[TaskRecord]) -> Checkout {
        let slug = task.id.to_lowercase();
        let branch = task.branch_name();
        if let Err(problem) = check_id(&task.id, all) {
            return Checkout::new(None, branch).refuse(problem);
        }
        let mut checkout = self.locate(task, &slug, &branch);
        if let Err(why) = &self.rules {
            checkout.config_problem = Some(Problem::new("config_invalid", why.clone()));
        }
        if task.branch.is_some() {
            return checkout;
        }
        match self.unrecorded_commits(&branch) {
            Ok(found) => checkout.unrecorded = found,
            Err(error) if checkout.status != CheckoutStatus::Unsafe => {
                let problem = error.downcast().unwrap_or_else(|error| {
                    let detail =
                        format!("the commits on the task's branch cannot be listed: {error:#}");
                    Problem::new(UNREADABLE_BRANCH, detail)
                });
                return checkout.refuse(problem);
            }
            Err(_) => {}
        }
        checkout
    }

    /// Observes the checkout of one task for a command that does not hold `workctl-lease.lock`.
    ///
    /// Somebody else can claim the task meanwhile. Until Git has written every file, a new checkout
    /// looks like one with unfinished work, and so does the one of a new owner who has started. Both
    /// are no reason for a recovery, so the caller only learns to look again.
    // @spec WCTL-READY-005
    #[must_use]
    pub fn inspect_unlocked(&self, task: &TaskRecord, all: &[TaskRecord]) -> Checkout {
        let checkout = self.inspect(task, all);
        let sound = checkout.problem.is_none() && checkout.unrecorded.is_none();
        if sound || !self.is_changing_hands(task) {
            return checkout;
        }
        Checkout::new(checkout.expected_path, checkout.expected_branch).refuse(Problem::new(
            BEING_CLAIMED,
            "somebody is claiming this task right now, so its checkout cannot be judged; look again in a moment",
        ))
    }

    /// Returns `true` if somebody is creating the checkout of `task`, or has claimed it since `task`
    /// was read.
    ///
    /// The order matters. A claim removes its note after the ledger has the new owner, and releases
    /// the lock last. So one that is not seen running any more is in the ledger. The note of an
    /// interrupted claim stays, but nobody holds the lock then.
    // @spec WCTL-READY-005
    fn is_changing_hands(&self, task: &TaskRecord) -> bool {
        let creating = LeaseLock::is_held(&self.common_dir)
            && self.note_path(&task.id.to_lowercase()).is_file();
        creating || has_moved_on(&self.common_dir, task)
    }

    /// Finds commits on a branch that workctl did not make. An interrupted first claim leaves a
    /// branch without any, also when the target has moved on since. Without usable rules there is no
    /// target to compare with, and the configuration blocks the task already.
    // @spec WCTL-LEASE-007
    fn unrecorded_commits(&self, branch: &str) -> Result<Option<UnrecordedCommits>> {
        let full = format!("refs/heads/{branch}");
        let Ok(rules) = &self.rules else {
            return Ok(None);
        };
        // Most tasks have no branch yet, and this answers them without starting Git. It may only say
        // no if Git would, so a name that might be the same is left to Git.
        if !self.task_branches.contains(&without_case(&full)) {
            return Ok(None);
        }
        let base = rules.base();
        let Some((stored, tip)) = self.find_in_any_case(&full, &base)? else {
            return Ok(None);
        };
        let found = run_git(
            Some(&self.start),
            &["rev-list", "--date-order", &tip, "--not", &base, "--"],
        )?;
        let ids: Vec<String> = found.lines().map(str::to_owned).collect();
        Ok((!ids.is_empty()).then(|| UnrecordedCommits {
            branch: short_name(&stored).to_owned(),
            base: if rules.commit.is_some() {
                rules.target.branch.clone()
            } else {
                base
            },
            ids,
        }))
    }

    /// Returns the full name that Git has for a branch, and its commit. A branch in other letter case
    /// that would share its file counts, because creating the branch would hide the commits of the
    /// other one.
    ///
    /// All spellings are listed first: Git answers for the exact name even if its list has another
    /// one with other commits. That is refused only if commits would be hidden, which neither the
    /// target nor the branch that a claim continues has. A claim itself leaves two spellings when it
    /// creates its branch beside one from the list, and may be interrupted then.
    // @spec WCTL-LEASE-007
    fn find_in_any_case(&self, full: &str, base: &str) -> Result<Option<(String, String)>> {
        let opened = find_revision(&self.common_dir, full)?;
        if !branch_files_ignore_case(&self.common_dir)? {
            return Ok(opened.map(|tip| (full.to_owned(), tip)));
        }
        let args = [
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads/",
        ];
        let stored = run_git(Some(&self.common_dir), &args)?;
        let mut similar: Vec<(&str, &str)> = stored
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(_, name)| without_case(name) == without_case(full))
            .collect();
        // What the name leads to comes first. A claim continues that and nothing else.
        similar.sort_by_key(|(tip, name)| (opened.as_deref() != Some(*tip), *name != full));
        let usable = match &opened {
            Some(tip) => {
                ensure!(
                    similar.first().is_some_and(|(first, _)| first == tip),
                    "`{}` changed while it was being read; try again",
                    short_name(full)
                );
                1
            }
            None => similar.len(),
        };
        for (tip, name) in similar.iter().take(usable) {
            if !self.hides_commits(&similar, tip, base)? {
                return Ok(Some(((*name).to_owned(), (*tip).to_owned())));
            }
        }
        ensure!(similar.is_empty(), explain_mix_up(&similar, full));
        Ok(None)
    }

    /// Returns `true` if a branch in `similar` has commits that neither `kept` nor `base` has.
    // @spec WCTL-LEASE-007
    fn hides_commits(&self, similar: &[(&str, &str)], kept: &str, base: &str) -> Result<bool> {
        let others = similar.iter().map(|(tip, _)| *tip);
        let others: Vec<&str> = others.filter(|tip| *tip != kept).collect();
        if others.is_empty() {
            return Ok(false);
        }
        let mut args = vec!["rev-list", "--max-count=1"];
        args.extend(others);
        args.extend(["--not", base, kept, "--"]);
        Ok(!run_git(Some(&self.start), &args)?.is_empty())
    }

    /// Lists the newest commits for a refusal. Subjects are other people's text, so they are cut
    /// short and escaped.
    // @spec WCTL-LEASE-007
    pub fn list_commits(&self, found: &UnrecordedCommits) -> Result<String> {
        let newest = found.ids.iter().take(MAX_LISTED_COMMITS);
        let mut args = vec![
            "rev-list",
            "--no-walk=unsorted",
            "--encoding=UTF-8",
            "--format=%h %s",
        ];
        args.extend(newest.map(String::as_str));
        args.push("--");
        let shown = run_git(Some(&self.start), &args)?;
        // Git puts a line `commit <ID>` before each formatted one.
        let mut lines: Vec<String> = shown
            .lines()
            .skip(1)
            .step_by(2)
            .map(|line| format!("  {}", shorten(line)))
            .collect();
        let older = found.ids.len().saturating_sub(MAX_LISTED_COMMITS);
        if older > 0 {
            lines.push(format!("  and {older} older"));
        }
        Ok(lines.join("\n"))
    }

    /// Looks where the task's checkout is known to be before looking where a new one would go.
    // @spec WCTL-CFG-005
    fn locate(&self, task: &TaskRecord, slug: &str, branch: &str) -> Checkout {
        let recorded = task.recorded_checkout(&self.primary_root);
        // A note matters only for a checkout that the ledger never heard of.
        let present = recorded
            .clone()
            .filter(|path| fs::symlink_metadata(path).is_ok());
        let known = present.or_else(|| self.noted_checkout(slug));
        for known in known.into_iter().chain(recorded) {
            let found = self.inspect_path(&known, branch);
            if found.status != CheckoutStatus::Absent {
                return found;
            }
        }
        let derived = match self.derived_path(slug) {
            Ok(path) => path,
            Err(problem) => {
                let mut nowhere = Checkout::new(None, branch.to_owned());
                nowhere.config_problem = Some(problem);
                return nowhere;
            }
        };
        let mut found = self.inspect_path(&derived, branch);
        if found.status == CheckoutStatus::Absent {
            found.config_problem = self.check_location(&derived).err();
        }
        found
    }

    fn inspect_path(&self, path: &Path, branch: &str) -> Checkout {
        let mut checkout = Checkout::new(Some(path.to_path_buf()), branch.to_owned());
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return self.explain_absence(checkout, path);
            }
            Err(error) => {
                let detail = format!("`{}` cannot be read: {error}", self.display(path));
                return checkout.refuse(Problem::new("unreadable_checkout", detail));
            }
            Ok(_) => checkout.observed_path = Some(path.to_path_buf()),
        }
        let git_dir = match self.verify_identity(path) {
            Ok(git_dir) => git_dir,
            Err(problem) => return checkout.refuse(problem),
        };
        if let Err(error) = read_status(&mut checkout, path, &git_dir) {
            let detail = format!("Git status failed in `{}`: {error:#}", self.display(path));
            return checkout.refuse(Problem::new("unreadable_checkout", detail));
        }
        self.classify(checkout, path)
    }

    fn classify(&self, mut checkout: Checkout, path: &Path) -> Checkout {
        let shown = self.display(path);
        let expected = checkout.expected_branch.clone();
        match checkout.observed_branch.as_deref() {
            Some(branch) if branch == expected => {}
            Some(branch) => {
                let detail = format!("`{shown}` is on branch `{branch}`, expected `{expected}`");
                return checkout.refuse(Problem::new("wrong_branch", detail));
            }
            None => {
                let during = checkout
                    .operation
                    .map_or_else(String::new, |name| format!(" during a {name}"));
                let detail =
                    format!("`{shown}` has a detached HEAD{during}, expected branch `{expected}`");
                return checkout.refuse(Problem::new(DETACHED_HEAD, detail));
            }
        }
        match read_lease_file(path) {
            Ok(found) => checkout.lease_file = found,
            Err(problem) => return checkout.refuse(problem),
        }
        if !checkout.raw.is_empty() {
            checkout.status = CheckoutStatus::Dirty;
            let detail = format!(
                "`{shown}` holds unfinished work ({})",
                checkout.changes.describe()
            );
            checkout.problem = Some(Problem::new("dirty_checkout", detail));
        } else if let Some(operation) = checkout.operation {
            checkout.status = CheckoutStatus::Dirty;
            let detail = format!("`{shown}` has a {operation} in progress");
            checkout.problem = Some(Problem::new("operation_in_progress", detail));
        } else {
            checkout.status = CheckoutStatus::Clean;
        }
        checkout
    }

    fn explain_absence(&self, checkout: Checkout, path: &Path) -> Checkout {
        if self.worktrees.iter().any(|entry| entry.path == path) {
            let detail = format!(
                "Git has a worktree registered at `{}`, but the directory is missing. {}",
                self.display(path),
                advice_when_missing(&self.common_dir, path)
            );
            return checkout.refuse(Problem::new(MISSING_CHECKOUT, detail));
        }
        for entry in &self.worktrees {
            let Some(held) = entry.branch_name() else {
                continue;
            };
            match same_branch(&self.common_dir, held, &checkout.expected_branch) {
                Ok(true) => return self.held_elsewhere(checkout, path, entry, held),
                Ok(false) => {}
                Err(error) => {
                    let detail = format!(
                        "it is not known whether `{held}`, which is checked out at `{}`, is the branch `{}`: {error:#}",
                        self.display(&entry.path),
                        checkout.expected_branch
                    );
                    return checkout.refuse(Problem::new(UNREADABLE_BRANCH, detail));
                }
            }
        }
        checkout
    }

    fn held_elsewhere(
        &self,
        mut checkout: Checkout,
        path: &Path,
        entry: &WorktreeEntry,
        held: &str,
    ) -> Checkout {
        let spelled = if held == checkout.expected_branch {
            String::new()
        } else {
            format!(", the same as `{}` on this disk,", checkout.expected_branch)
        };
        let detail = format!(
            "branch `{held}`{spelled} is checked out at `{}`, expected `{}`",
            self.display(&entry.path),
            self.display(path)
        );
        checkout.observed_path = Some(entry.path.clone());
        checkout.observed_branch = Some(held.to_owned());
        checkout.refuse(Problem::new("branch_checked_out_elsewhere", detail))
    }

    /// Proves that `path` is a linked worktree of this repository and returns its Git directory.
    // @spec WCTL-REC-004
    fn verify_identity(&self, path: &Path) -> Result<PathBuf, Problem> {
        let shown = self.display(path);
        let unreadable = |error: &dyn std::fmt::Display| {
            Problem::new("unreadable_checkout", format!("`{shown}`: {error}"))
        };
        let kind = fs::symlink_metadata(path)
            .map_err(|error| unreadable(&error))?
            .file_type();
        if kind.is_symlink() {
            return Err(Problem::new(
                "path_is_link",
                format!("`{shown}` is a link, not a worktree directory"),
            ));
        }
        if !kind.is_dir() {
            return Err(Problem::new(
                "not_a_directory",
                format!("`{shown}` exists but is not a directory"),
            ));
        }
        let unregistered = || {
            Problem::new(
                "unregistered_checkout",
                format!("`{shown}` exists but is not a worktree that Git registered there"),
            )
        };
        let foreign = || {
            Problem::new(
                "foreign_repository",
                format!("`{shown}` belongs to a different Git repository"),
            )
        };
        match fs::symlink_metadata(path.join(".git")) {
            Ok(meta) if meta.is_file() => {}
            Ok(meta) if meta.is_dir() => return Err(foreign()),
            Ok(_) => return Err(unregistered()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(unregistered());
            }
            Err(error) => return Err(unreadable(&error)),
        }
        let found = run_git(
            Some(path),
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
        )
        .map_err(|error| unreadable(&format!("{error:#}")))?;
        let mut lines = found.lines().map(PathBuf::from);
        let (Some(top), Some(git_dir), Some(common)) = (lines.next(), lines.next(), lines.next())
        else {
            return Err(unreadable(&"unexpected output from git rev-parse"));
        };
        if !same_path(&common, &self.common_dir) {
            return Err(foreign());
        }
        let registered = self
            .worktrees
            .iter()
            .any(|entry| entry.role == WorktreeRole::Linked && same_path(&entry.path, path));
        let back_pointer = fs::read_to_string(git_dir.join("gitdir"))
            .map(|raw| git_dir.join(raw.trim()))
            .is_ok_and(|target| same_path(&target, &path.join(".git")));
        if !registered || !back_pointer || !same_path(&top, path) {
            return Err(unregistered());
        }
        Ok(git_dir)
    }
}

/// Lists the branches that Git may open when it is asked for one below `task/`. On Windows and
/// macOS that includes `Task/app-1`. A pattern for `task/` would miss it, because Git compares
/// patterns with letter case.
// @spec WCTL-LEASE-007
fn list_task_branches(cwd: &Path) -> Result<BTreeSet<String>> {
    Ok(list_branches(cwd)?
        .lines()
        .map(without_case)
        .filter(|name| name.starts_with("refs/heads/task/"))
        .collect())
}

/// Full names of all branches as Git stores them, one per line.
fn list_branches(cwd: &Path) -> Result<String> {
    let args = ["for-each-ref", "--format=%(refname)", "refs/heads/"];
    run_git(Some(cwd), &args)
}

/// Shortens the full name of a branch to the one that people use.
fn short_name(full: &str) -> &str {
    full.strip_prefix("refs/heads/").unwrap_or(full)
}

/// Says how to untangle branches that share a file. Git can take one for the other there: renaming
/// or deleting the one in its list also moves the file of the other, and the commits that nobody
/// named are lost. So each gets a new name by its commit first. The branch that Git opens leads the
/// list, because then it can delete both.
///
/// The first line is the reason. The last one is a step too, because `doctor` adds the command that
/// looks at the task again.
// @spec WCTL-LEASE-007
fn explain_mix_up(similar: &[(&str, &str)], full: &str) -> Problem {
    let names: Vec<String> = similar
        .iter()
        .map(|(_, name)| format!("`{}`", short_name(name)))
        .collect();
    let mut lines = vec![format!(
        "{} are the same branch on this disk, and one has commits that another lacks",
        names.join(" and ")
    )];
    let mut step = |text: String| lines.push(format!("      {text}"));
    step("Do not rename or delete them yet, because that can lose commits.".to_owned());
    step("1. Keep the commits under new names:".to_owned());
    for (at, (tip, name)) in similar.iter().enumerate() {
        let (at, name) = (at + 1, short_name(name));
        step(format!(
            "   `git branch <NEW-NAME-{at}> {tip}` for `{name}`"
        ));
    }
    step("2. Move or remove the checkout that has an old name, if there is one.".to_owned());
    step("3. Delete the old names, one at a time and in this order:".to_owned());
    for (_, name) in similar {
        step(format!("   `git branch -D {}`", short_name(name)));
    }
    step(format!(
        "4. If one was the work for this task, give it back: `git branch -m <NEW-NAME> {}`",
        short_name(full)
    ));
    step("5. Look at the task again".to_owned());
    Problem::new(AMBIGUOUS_BRANCH, lines.join("\n"))
}

/// Makes names equal that a file system without letter case could take for the same one. Going
/// through upper case also covers the few letters outside ASCII that have an ASCII counterpart.
fn without_case(name: &str) -> String {
    name.to_uppercase().to_lowercase()
}

/// Returns `true` if both names can lead to one branch in this repository.
///
/// Git keeps a branch in a file of the same name. Where file names ignore letter case, `Task/app-1`
/// and `task/app-1` share that file, and whoever writes one of them moves the other. That is so
/// even while neither name leads to the other: `git gc` packs branches into a list that is compared
/// with letter case, but the next write creates the file, which counts more than the list.
// @spec WCTL-LEASE-007, WCTL-GC-003
pub fn same_branch(common_dir: &Path, left: &str, right: &str) -> Result<bool> {
    if left == right {
        return Ok(true);
    }
    if without_case(left) != without_case(right) {
        return Ok(false);
    }
    if branch_files_ignore_case(common_dir)? {
        return Ok(true);
    }
    // One folder can differ from the rest. Two branches that are both listed are two, even with
    // the same commit.
    let names = [left, right].map(|name| format!("refs/heads/{name}"));
    let stored = list_branches(common_dir)?;
    if names
        .iter()
        .all(|name| stored.lines().any(|one| one == name))
    {
        return Ok(false);
    }
    let [left, right] = names;
    let tip = find_revision(common_dir, &left)?;
    Ok(tip.is_some() && tip == find_revision(common_dir, &right)?)
}

/// Returns `true` if two branch names that differ only in letter case share a file. A Git directory
/// always has a folder `refs`, so the disk itself can answer. `core.ignorecase` could be wrong.
// @spec WCTL-LEASE-007
fn branch_files_ignore_case(common_dir: &Path) -> Result<bool> {
    // The newer reftable format keeps no file per branch, and this one only marks it.
    if common_dir.join("refs/heads").is_file() {
        return Ok(false);
    }
    common_dir
        .join("REFS")
        .try_exists()
        .context("Git's folder of branches cannot be read")
}

/// Cuts a line short and escapes what could control a terminal. Quotes and backslashes are harmless.
fn shorten(line: &str) -> String {
    let start: String = line.chars().take(MAX_SUBJECT_CHARS).collect();
    let mut shown = printable(&start);
    if line.chars().nth(MAX_SUBJECT_CHARS).is_some() {
        shown.push_str("...");
    }
    shown
}

/// Observes every task whose claimability depends on its checkout.
// @spec WCTL-REC-002
#[must_use]
pub fn observe(cwd: &Path, ledger: &Connection, tasks: &[TaskRecord], now: i64) -> Observations {
    observe_some(cwd, ledger, tasks, tasks, now)
}

/// Observes like [`observe`], but only the tasks that are `wanted`. `all` are the tasks in the ledger,
/// because two IDs must not differ only by case.
// @spec WCTL-REC-002, WCTL-READY-006
#[must_use]
pub fn observe_some(
    cwd: &Path,
    ledger: &Connection,
    wanted: &[TaskRecord],
    all: &[TaskRecord],
    now: i64,
) -> Observations {
    let candidates: Vec<&TaskRecord> = wanted
        .iter()
        .filter(|task| {
            task.state == "ready" || (task.state == "claimed" && !is_active_task_claim(task, now))
        })
        .collect();
    if candidates.is_empty() {
        return Observations::new();
    }
    match RepoLayout::discover(cwd, ledger) {
        Ok(layout) => candidates
            .into_iter()
            .map(|task| (task.id.clone(), layout.inspect_unlocked(task, all)))
            .collect(),
        Err(error) => candidates
            .into_iter()
            .map(|task| {
                let detail = format!("the repository's worktrees cannot be read: {error:#}");
                let checkout = Checkout::new(None, String::new())
                    .refuse(Problem::new("unreadable_checkout", detail));
                (task.id.clone(), checkout)
            })
            .collect(),
    }
}

/// Returns `true` if the task has had another owner or state since `task` was read. The ledger is
/// opened again, because the caller may still be in the transaction that read `task`.
// @spec WCTL-READY-005
#[must_use]
pub fn has_moved_on(common_dir: &Path, task: &TaskRecord) -> bool {
    let read = || {
        fetch_task(
            &open_db_readonly(common_dir)?.context("no ledger")?,
            &task.id,
        )
    };
    matches!(read(), Ok(Some(now)) if now.fence_token != task.fence_token || now.state != task.state)
}

fn check_id(id: &str, all: &[TaskRecord]) -> Result<(), Problem> {
    validate_task_id(id).map_err(|reason| Problem::new("unsafe_task_id", reason))?;
    let clash = all
        .iter()
        .find(|other| other.id != id && other.id.eq_ignore_ascii_case(id));
    clash.map_or(Ok(()), |other| {
        Err(Problem::new(
            "ambiguous_task_id",
            format!("tasks `{id}` and `{}` map to the same checkout", other.id),
        ))
    })
}

/// Accepts IDs that are one safe path segment and one safe Git ref component on every platform.
// @spec WCTL-LEASE-006
pub fn validate_task_id(id: &str) -> Result<(), String> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
    let starts_well = id.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric());
    let reserved = id.ends_with('.') || id.to_lowercase().ends_with(".lock") || id.contains("..");
    if starts_well && id.len() <= MAX_ID_LEN && !reserved && id.bytes().all(allowed) {
        return Ok(());
    }
    Err(format!(
        "task ID `{}` is not safe to use in a path; use letters, digits, `-`, `_` and single `.` characters, starting with a letter or digit",
        id.escape_debug()
    ))
}

fn read_lease_file(root: &Path) -> Result<LeaseFile, Problem> {
    let path = root.join(LEASE_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(LeaseFile::Missing),
        Ok(meta) if meta.is_file() => Ok(fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .map_or(LeaseFile::Unreadable, LeaseFile::Present)),
        _ => Err(Problem::new(
            "lease_file_unsafe",
            format!("`{LEASE_FILE}` is not a regular file"),
        )),
    }
}

/// Returns `true` for one of [`OWN_FILES`], given as Git prints a path below the checkout.
#[must_use]
pub fn is_own_file(path: &[u8]) -> bool {
    OWN_FILES.iter().any(|name| name.as_bytes() == path)
}

/// Reads a live task's lease file for diagnostics, without judging the rest of the checkout.
#[must_use]
pub fn peek_lease_file(root: &Path) -> LeaseFile {
    read_lease_file(root).unwrap_or(LeaseFile::Unreadable)
}

/// Returns `true` if the lease file in `root` is that of the task `id`.
fn lease_names(root: &Path, id: &str) -> bool {
    matches!(peek_lease_file(root), LeaseFile::Present(lease) if lease.task_id == id)
}

/// Returns `true` for a change to one of [`OWN_FILES`]. A project can track a file with the name
/// [`LEASE_TEMP_FILE`], and then it is not workctl's.
// @spec WCTL-LEASE-009
fn is_own_change(path: &[u8], untracked: bool) -> bool {
    is_own_file(path) && (untracked || path != LEASE_TEMP_FILE.as_bytes())
}

/// What is at [`LEASE_TEMP_FILE`] in a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempFile {
    Missing,
    /// A lease that was not installed.
    Own,
    /// Git tracks the name, so the file belongs to the project. A file that was taken out of the
    /// index still does until that is committed.
    Project,
}

/// Looks at [`LEASE_TEMP_FILE`]. Has to be asked before the file is replaced or deleted.
// @spec WCTL-LEASE-009
pub fn find_temp_file(root: &Path) -> Result<TempFile> {
    let path = root.join(LEASE_TEMP_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(TempFile::Missing),
        found => found.with_context(|| format!("failed to look at {}", path.display()))?,
    };
    // Without a path, because settings in the environment change how Git reads one.
    let args = [
        "-c",
        "core.fsmonitor=false",
        "ls-files",
        "-z",
        "--with-tree=HEAD",
    ];
    let tracked = complete_git_output(root, &args)?;
    let mut names = tracked
        .split(|byte| *byte == 0)
        .filter(|path| path.eq_ignore_ascii_case(LEASE_TEMP_FILE.as_bytes()))
        .peekable();
    if names.peek().is_none() {
        return Ok(TempFile::Own);
    }
    // Where the disk ignores letter case, a file with other letters is the same one. There are two
    // files only if the folder lists both names.
    let mut listed = Vec::new();
    for entry in fs::read_dir(root)? {
        listed.push(entry?.file_name().into_encoded_bytes());
    }
    let has = |name: &[u8]| listed.iter().any(|entry| entry == name);
    let own = LEASE_TEMP_FILE.as_bytes();
    Ok(if has(own) && names.all(|name| name != own && has(name)) {
        TempFile::Own
    } else {
        TempFile::Project
    })
}

/// Runs `git status` without refreshing the index and without repository-supplied helpers. Fails
/// if Git could not look into every folder.
// @spec WCTL-REC-001, WCTL-DOC-004
pub fn status_output(root: &Path, format: &[&str]) -> Result<Vec<u8>> {
    let mut args = vec![
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "status",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    args.extend_from_slice(format);
    complete_git_output(root, &args)
}

/// Returns `true` if nothing but workctl's own files is new or changed.
pub fn is_worktree_clean_except_lease(wt_path: &Path) -> Result<bool> {
    let output = status_output(wt_path, &["--porcelain=v1"])?;
    Ok(!has_non_lease_changes(&output))
}

fn has_non_lease_changes(porcelain_z: &[u8]) -> bool {
    let mut iter = porcelain_z.split(|byte| *byte == 0);
    while let Some(entry) = iter.next() {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 {
            return true;
        }
        let x = entry[0];
        let y = entry[1];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = iter.next();
            return true;
        }
        let path = &entry[3..];
        if !is_own_change(path, x == b'?') {
            return true;
        }
    }
    false
}

fn read_status(checkout: &mut Checkout, root: &Path, git_dir: &Path) -> Result<()> {
    checkout.operation = operation_in_progress(git_dir);
    let output = status_output(root, &["--porcelain=v2", "--branch", "--no-renames"])?;
    for record in output.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
        if let Some(header) = record.strip_prefix(b"# ") {
            read_header(checkout, &String::from_utf8_lossy(header));
            continue;
        }
        let (change, path) = parse_record(record)?;
        if is_own_change(path, change.kinds == [ChangeKind::Untracked]) {
            continue;
        }
        for kind in &change.kinds {
            checkout.changes.add(*kind);
        }
        checkout.entries.extend_from_slice(record);
        checkout.entries.push(0);
        if let Ok(meta) = fs::symlink_metadata(root.join(&change.path)) {
            checkout.stamps.push(Stamp {
                path: change.path.clone(),
                len: meta.len(),
                modified: meta.modified().ok(),
            });
        }
        checkout.raw.push(change);
    }
    Ok(())
}

fn read_header(checkout: &mut Checkout, header: &str) {
    if let Some(oid) = header.strip_prefix("branch.oid ") {
        checkout.head = (oid != "(initial)").then(|| oid.to_owned());
    } else if let Some(branch) = header.strip_prefix("branch.head ") {
        checkout.observed_branch = (branch != "(detached)").then(|| branch.to_owned());
    }
}

/// Parses one porcelain v2 entry. Renames are disabled, so every record has a single path.
fn parse_record(record: &[u8]) -> Result<(RawChange, &[u8])> {
    let kind = record.first().copied().unwrap_or_default();
    // Fields before the path: see "Changed Tracked Entries" in git-status(1).
    let skipped = match kind {
        b'?' => 1,
        b'1' => 8,
        b'u' => 10,
        _ => anyhow::bail!("unexpected entry in git status output"),
    };
    let path = record
        .splitn(skipped + 1, |byte| *byte == b' ')
        .nth(skipped)
        .context("git status entry has no path")?;
    let changed = |at: usize| record.get(at).is_some_and(|code| *code != b'.');
    let kinds = match kind {
        b'?' => vec![ChangeKind::Untracked],
        b'u' => vec![ChangeKind::Unmerged],
        _ => [(2, ChangeKind::Staged), (3, ChangeKind::Unstaged)]
            .into_iter()
            .filter_map(|(at, kind)| changed(at).then_some(kind))
            .collect(),
    };
    Ok((
        RawChange {
            path: bytes_to_path(path)?,
            display: String::from_utf8_lossy(path).into_owned(),
            kinds,
        },
        path,
    ))
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "other platforms can reject a path that is not UTF-8"
)]
fn bytes_to_path(bytes: &[u8]) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::str::from_utf8(bytes).context("Git reported a path that is not UTF-8")?,
    ))
}

/// Returns the merge, rebase, `git am`, cherry-pick, revert or bisect that the checkout at `root` is
/// in.
// @spec WCTL-HOOK-002
pub fn operation_at(root: &Path) -> Result<Option<Operation>> {
    Ok(operation_in_progress(&git_dir_at(root)?))
}

fn git_dir_at(root: &Path) -> Result<PathBuf> {
    run_git(Some(root), &["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)
}

/// `git am` uses the same folder as `git rebase --apply`, and only a file in it tells them apart.
// @spec WCTL-REC-001
fn operation_in_progress(git_dir: &Path) -> Option<Operation> {
    [
        ("rebase-apply/applying", Operation::Am),
        ("rebase-merge", Operation::Rebase),
        ("rebase-apply", Operation::Rebase),
        ("MERGE_HEAD", Operation::Merge),
        ("CHERRY_PICK_HEAD", Operation::CherryPick),
        ("REVERT_HEAD", Operation::Revert),
        ("BISECT_LOG", Operation::Bisect),
    ]
    .into_iter()
    .find(|(marker, _)| git_dir.join(marker).exists())
    .map(|(_, operation)| operation)
    .or_else(|| paused_sequence(git_dir))
}

/// A cherry-pick or revert of several commits that stopped at a conflict leaves no other trace once
/// that conflict is committed. The commits that are still to come are on Git's list. One that cannot
/// be read is still a list.
// @spec WCTL-REC-001, WCTL-HAND-001
fn paused_sequence(git_dir: &Path) -> Option<Operation> {
    match fs::read_to_string(git_dir.join("sequencer/todo")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Ok(todo) if todo.trim_start().starts_with("revert") => Some(Operation::Revert),
        Ok(_) | Err(_) => Some(Operation::CherryPick),
    }
}

/// Returns the branch that a rebase or bisect in the checkout at `root` detached HEAD from.
// @spec WCTL-HAND-001
pub fn paused_branch_at(root: &Path) -> Result<Option<String>> {
    paused_branch(&git_dir_at(root)?)
}

/// Returns `true` if a rebase or bisect in the checkout at `root` started on `branch`.
fn paused_on(root: &Path, branch: &str) -> Result<bool> {
    Ok(paused_branch_at(root)?.as_deref() == Some(branch))
}

fn paused_branch(git_dir: &Path) -> Result<Option<String>> {
    for (note, prefix) in [
        ("rebase-merge/head-name", "refs/heads/"),
        ("rebase-apply/head-name", "refs/heads/"),
        ("BISECT_START", ""),
    ] {
        if let Some(text) = read_note(&git_dir.join(note))? {
            return Ok(text.trim().strip_prefix(prefix).map(str::to_owned));
        }
    }
    Ok(None)
}

/// Finds a checkout with a rebase or bisect in progress that needs `branch` later, to return to it
/// or to move it along. Git's own notes are read, so a checkout that cannot be reached counts too.
// @spec WCTL-GC-003
pub fn paused_user(common_dir: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let mut git_dirs = vec![common_dir.to_path_buf()];
    match fs::read_dir(common_dir.join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                git_dirs.push(entry?.path());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Git's list of worktrees cannot be read"),
    }
    for git_dir in git_dirs {
        let mut needed: Vec<String> = paused_branch(&git_dir)?.into_iter().collect();
        // With `--update-refs`, a rebase also moves the branches below the one it rebases.
        let others = read_note(&git_dir.join("rebase-merge/update-refs"))?.unwrap_or_default();
        needed.extend(
            others
                .lines()
                .filter_map(|line| line.strip_prefix("refs/heads/"))
                .map(str::to_owned),
        );
        for name in needed {
            if same_branch(common_dir, &name, branch)? {
                let link = read_note(&git_dir.join("gitdir"))?;
                let root = link.as_deref().map(|link| Path::new(link.trim()));
                return Ok(Some(
                    root.and_then(Path::parent)
                        .map_or(git_dir, Path::to_path_buf),
                ));
            }
        }
    }
    Ok(None)
}

/// Returns `true` if `note`, the file `gitdir` in the Git directory of a checkout, names `path`. The
/// folder itself does not exist, so only its parent can be compared as a path.
fn names_missing(git_dir: &Path, note: &str, path: &Path) -> bool {
    let link = git_dir.join(note.trim());
    link.parent().is_some_and(|root| {
        root.file_name() == path.file_name()
            && matches!((root.parent(), path.parent()), (Some(a), Some(b)) if same_path(a, b))
    })
}

/// Says how to get a checkout back that Git has registered at `path` and whose folder is missing, or
/// how to give it up. Git keeps its index, and staged work in it, until then. The commands work in
/// every folder of the repository. No full stop at the end.
// @spec WCTL-REC-004, WCTL-SETUP-009
pub fn advice_when_missing(common_dir: &Path, path: &Path) -> String {
    let moved = "If it was moved, move it back and run `git worktree repair` in it";
    let git_dir = fs::read_dir(common_dir.join("worktrees"))
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|git_dir| {
            let note = read_note(&git_dir.join("gitdir")).ok().flatten();
            note.is_some_and(|note| names_missing(git_dir, &note, path))
        });
    let git_dir = git_dir.and_then(|git_dir| quote_literally(&show_path(&git_dir)));
    match (git_dir, quote_literally(&show_path(path))) {
        (Some(git_dir), Some(path)) => format!(
            "{moved}. If it is gone for good, look for staged work first: `git --git-dir {git_dir} diff --cached` still shows it. `git worktree remove {path}` deletes that too, and any unfinished merge or rebase there"
        ),
        _ => format!(
            "{moved}. If it is gone for good, use `git worktree remove` with its full path, quoted so that your shell changes nothing in it. That also deletes work that is only staged there, and any unfinished merge or rebase"
        ),
    }
}

/// Quotes a path so that sh and PowerShell both leave every character as it is. Returns `None` if no
/// way does that in both. Double quotes come first, because `cmd` knows no others.
fn quote_literally(path: &str) -> Option<String> {
    // PowerShell takes curly quotation marks for straight ones.
    const DOUBLE: [char; 9] = [
        '"', '$', '`', '\\', '!', '%', '\u{201c}', '\u{201d}', '\u{201e}',
    ];
    const SINGLE: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'];
    if path.contains(char::is_control) {
        None
    } else if !path.contains(DOUBLE) {
        Some(format!("\"{path}\""))
    } else if !path.contains(SINGLE) {
        Some(format!("'{path}'"))
    } else {
        None
    }
}

/// Reads one of the small files in which Git remembers something, if it is there.
fn read_note(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", show_path(path))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, init_schema, list_tasks, open_db};
    use crate::git::{in_temp_dir, make_repo, provision_worktree, write_text_file};

    // @spec WCTL-REC-004, WCTL-SETUP-009
    #[test]
    fn a_path_is_quoted_only_in_a_way_that_every_shell_reads_the_same() {
        for (path, quoted) in [
            ("C:/a b/it's", Some("\"C:/a b/it's\"")),
            ("/a/$HOME", Some("'/a/$HOME'")),
            ("/a/`id`!%\\", Some("'/a/`id`!%\\'")),
            ("/a/\u{201c}b", Some("'/a/\u{201c}b'")),
            ("/a/it's $5", None),
            ("/a/it\u{2019}s $5", None),
            ("/a/two\nlines", None),
        ] {
            assert_eq!(quote_literally(path).as_deref(), quoted, "{path}");
        }
    }

    /// The changes of a new owner are no unfinished work of the task that was read before.
    // @spec WCTL-READY-005
    #[test]
    fn work_that_began_after_the_ledger_was_read_needs_no_recovery() -> Result<()> {
        in_temp_dir("late", look_too_late)
    }

    fn look_too_late(base: &Path) -> Result<()> {
        let repo = make_repo(base)?;
        let mut conn = open_db(&repo.join(".git"))?;
        init_schema(&conn)?;
        let spec = NewTaskSpec {
            id: "T-1".to_owned(),
            segment: "s".to_owned(),
            title: "t".to_owned(),
            scope_paths: vec!["**".to_owned()],
            depends_on: Vec::new(),
            allow_hotspot: false,
        };
        add_task(&mut conn, &spec)?;
        let before = list_tasks(&conn)?;
        let root = RepoLayout::discover(&repo, &conn)?
            .primary_root
            .with_file_name("wt-t-1");
        provision_worktree(&repo, "task/t-1", "main", &root)?;
        write_text_file(&root.join("a.txt"), "work of the new owner")?;

        // Without a claim the work is unfinished, and stays so.
        let layout = RepoLayout::discover(&repo, &conn)?;
        let seen = layout.inspect_unlocked(&before[0], &before);
        assert_eq!(seen.status, CheckoutStatus::Dirty);

        conn.execute("UPDATE tasks SET state = 'claimed', fence_token = 1", [])?;
        let seen = layout.inspect_unlocked(&before[0], &before);
        let code = seen.problem.context("no problem")?.code;
        assert_eq!((seen.status, code), (CheckoutStatus::Unsafe, BEING_CLAIMED));
        let now = list_tasks(&conn)?;
        let seen = layout.inspect_unlocked(&now[0], &now);
        assert_eq!(seen.status, CheckoutStatus::Dirty);
        Ok(())
    }

    // @spec WCTL-REC-001
    #[test]
    fn parses_each_kind_of_status_entry_with_spaces_in_the_path() -> Result<()> {
        let zero = "0000000000000000000000000000000000000000";
        let both = format!("1 MM N... 100644 100644 100644 {zero} {zero} a dir/a file.txt");
        let (change, path) = parse_record(both.as_bytes())?;
        assert_eq!(path, b"a dir/a file.txt");
        assert_eq!(change.kinds, [ChangeKind::Staged, ChangeKind::Unstaged]);

        let deleted = format!("1 .D N... 100644 100644 000000 {zero} {zero} gone");
        let (change, _) = parse_record(deleted.as_bytes())?;
        assert_eq!(change.kinds, [ChangeKind::Unstaged]);

        let conflict =
            format!("u UU N... 100644 100644 100644 100644 {zero} {zero} {zero} both sides");
        let (change, path) = parse_record(conflict.as_bytes())?;
        assert_eq!(path, b"both sides");
        assert_eq!(change.kinds, [ChangeKind::Unmerged]);

        let (change, path) = parse_record(b"? new file")?;
        assert_eq!(path, b"new file");
        assert_eq!(change.kinds, [ChangeKind::Untracked]);
        assert!(parse_record(b"x nonsense").is_err());
        assert!(parse_record(b"1 M.").is_err());
        Ok(())
    }

    // @spec WCTL-GC-002
    #[test]
    fn porcelain_clean_check_ignores_only_worktree_lease_file() {
        assert!(!has_non_lease_changes(b""));
        assert!(!has_non_lease_changes(b"?? .worktree-lease.json\0"));
        assert!(has_non_lease_changes(
            b"?? .worktree-lease.json\0 M src/lib.rs\0"
        ));
        assert!(has_non_lease_changes(b"?? scratch.txt\0"));
        assert!(has_non_lease_changes(b"R  new.rs\0old.rs\0"));
    }

    // @spec WCTL-REC-001
    #[test]
    fn describes_only_the_changes_that_exist() {
        let counts = ChangeCounts {
            staged: 1,
            untracked: 2,
            ..ChangeCounts::default()
        };
        assert_eq!(counts.describe(), "1 staged, 2 untracked");
        assert_eq!(ChangeCounts::default().describe(), "no changed files");
    }

    // @spec WCTL-LEASE-007
    #[test]
    fn names_that_a_file_system_could_confuse_fold_to_the_same_text() {
        for name in [
            "task/sk-1",
            "Task/SK-1",
            "TASK/s\u{212a}-1",
            "ta\u{17f}k/sk-1",
        ] {
            assert_eq!(without_case(name), "task/sk-1", "{name}");
        }
        assert_ne!(without_case("task/sk-10"), "task/sk-1");
    }

    /// A disk with letter case and a Git directory without one file per branch keep them apart.
    // @spec WCTL-LEASE-007
    #[test]
    fn only_branches_in_files_of_their_own_can_be_mixed_up_by_the_disk() -> Result<()> {
        in_temp_dir("branch-files", |dir| {
            fs::create_dir_all(dir.join("refs/heads"))?;
            fs::write(dir.join("probe"), "")?;
            let ignores = dir.join("PROBE").exists();
            assert_eq!(branch_files_ignore_case(dir)?, ignores);
            fs::remove_dir(dir.join("refs/heads"))?;
            fs::write(dir.join("refs/heads"), "this repository uses reftable\n")?;
            assert!(!branch_files_ignore_case(dir)?);
            Ok(())
        })
    }

    // @spec WCTL-LEASE-006
    #[test]
    fn accepts_only_ids_that_stay_inside_one_path_segment() {
        for id in ["T-1", "a", "Fix_42.b", &"x".repeat(MAX_ID_LEN)] {
            assert!(validate_task_id(id).is_ok(), "{id}");
        }
        for id in [
            "", ".", "..", "a/b", "a\\b", "-a", "a..b", "a.LOCK", "a.", "a b", "\u{e9}",
        ] {
            assert!(validate_task_id(id).is_err(), "{id}");
        }
        assert!(validate_task_id(&"x".repeat(MAX_ID_LEN + 1)).is_err());
    }
}
