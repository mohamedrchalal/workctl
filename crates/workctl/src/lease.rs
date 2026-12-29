//! Claim identities, the lease file, and the ordered sequence shared by claims and transfers.
//!
//! The ledger changes last. Until its transaction commits, the previous claim stays in force and
//! repeating the same command is safe. The design document describes every interruption point.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::checkout::{
    Checkout, CheckoutStatus, LEASE_FILE, LEASE_TEMP_FILE, RepoLayout, UnrecordedCommits,
};
use crate::db::{
    Grant, TaskRecord, commit_grant, evaluate_in_ledger, heartbeat_task, list_tasks,
    new_claim_secret, now_epoch_secs, open_ledger,
};
use crate::fixture::{FaultPoint, fault};
use crate::git::{git_common_dir, provision_worktree, repo_root, show_path};
use crate::output::{self, say};
use crate::readiness::{
    ReadinessWarning, TaskReadiness, format_claim_rejection, format_warning_line,
};
use crate::rules::note_unlanded_file;
use crate::setup;

/// How long a claim waits for another claim or transfer before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(60);
const LOCK_POLL: Duration = Duration::from_millis(25);
const SECRET_LEN: usize = 32;
/// Version of the JSON documents printed by `claim --json` and `recover --json`.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, clap::Args)]
pub struct ClaimArgs {
    /// Task ID to claim.
    id: String,
    /// Agent identifier claiming the lease.
    #[arg(long)]
    agent: String,
    /// Use the task's existing branch although workctl did not make it and it has commits that the
    /// target branch lacks. They become part of the submission.
    #[arg(long, default_value_t = false)]
    adopt_branch: bool,
    /// Emit versioned machine-readable JSON output.
    #[arg(long, default_value_t = false)]
    json: bool,
}

#[derive(Debug, clap::Args)]
pub struct HeartbeatArgs {
    /// Task ID to renew.
    id: String,
    /// Agent identifier holding the lease.
    #[arg(long)]
    agent: String,
    #[command(flatten)]
    identity: IdentityArg,
}

#[derive(Debug, clap::Args)]
pub struct IdentityArg {
    /// Claim identity printed when you claimed or recovered the task.
    #[arg(
        long,
        value_name = "IDENTITY",
        env = "WORKCTL_CLAIM",
        hide_env_values = true
    )]
    pub claim: Option<String>,
}

impl IdentityArg {
    pub fn read(&self) -> Result<ClaimIdentity> {
        ClaimIdentity::from_caller(self.claim.as_deref())
    }
}

/// Lease file written into each claimed worktree root as `.worktree-lease.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeLease {
    /// Claimed task identifier.
    pub task_id: String,
    /// Agent holding the lease.
    pub agent: String,
    /// Monotonic fencing token preventing zombie worktree commits.
    pub fence_token: i64,
    /// Dedicated task branch name (`task/<id-lowercase>`).
    pub branch: String,
}

/// Proof that a caller holds one particular claim, printed only to the claimant.
// @spec WCTL-LEASE-004
#[derive(Clone, PartialEq, Eq)]
pub struct ClaimIdentity {
    fence: i64,
    secret: String,
}

impl std::fmt::Debug for ClaimIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClaimIdentity(fence {})", self.fence)
    }
}

impl std::fmt::Display for ClaimIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "f{}-{}", self.fence, self.secret)
    }
}

impl ClaimIdentity {
    /// Issues a fresh identity for `fence`.
    pub fn issue(conn: &Connection, fence: i64) -> Result<Self> {
        Ok(Self {
            fence,
            secret: new_claim_secret(conn)?,
        })
    }

    /// Reads the caller's identity from `--claim` or `WORKCTL_CLAIM`.
    pub fn from_caller(raw: Option<&str>) -> Result<Self> {
        let raw = raw.map(str::trim).filter(|raw| !raw.is_empty()).context(
            "this command needs your claim identity; pass --claim or set WORKCTL_CLAIM to the value printed when you claimed the task",
        )?;
        Self::parse(raw).context(
            "malformed claim identity; expected the value printed when you claimed the task",
        )
    }

    fn parse(raw: &str) -> Option<Self> {
        let (fence, secret) = raw.strip_prefix('f')?.split_once('-')?;
        let fence = fence.parse().ok().filter(|fence| *fence > 0)?;
        let valid =
            secret.len() == SECRET_LEN && secret.bytes().all(|byte| byte.is_ascii_hexdigit());
        valid.then(|| Self {
            fence,
            secret: secret.to_owned(),
        })
    }

    /// Rejects this identity unless it is the one stored for the current claim on `task`.
    pub fn check(&self, task: &TaskRecord, stored: Option<&str>) -> Result<()> {
        let holder = task.agent.as_deref().unwrap_or("-");
        if self.fence != task.fence_token {
            bail!(
                "stale claim on `{}`: you hold fence {}, but fence {} now belongs to `{holder}`; stop writing in this checkout",
                task.id,
                self.fence,
                task.fence_token
            );
        }
        let stored = stored.with_context(|| {
            format!(
                "the claim on `{}` was made by an older version and has no identity; wait for it to expire, then run `workctl recover {}`",
                task.id, task.id
            )
        })?;
        ensure!(
            stored == self.to_string(),
            "this claim identity does not belong to the current claim on `{}` (fence {}, held by `{holder}`)",
            task.id,
            task.fence_token
        );
        Ok(())
    }
}

/// Exclusive lock over every claim and transfer in one repository.
#[derive(Debug)]
pub struct LeaseLock {
    _file: File,
}

impl LeaseLock {
    /// Waits for the lock. The operating system releases it if the holder dies.
    // @spec WCTL-LEASE-002, WCTL-REC-003, WCTL-OUT-003
    pub fn acquire(common_dir: &Path) -> Result<Self> {
        let path = common_dir.join("workctl-lease.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", show_path(&path)))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(LOCK_POLL);
                }
                Err(TryLockError::WouldBlock) => bail!(
                    "another claim or transfer has been running for {}s; nothing was changed, try again",
                    LOCK_WAIT.as_secs()
                ),
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("failed to lock workctl-lease.lock");
                }
            }
        }
    }

    /// Returns `true` if somebody holds the lock at this moment. Commands that only read ask this,
    /// so it neither waits nor creates the file.
    // @spec WCTL-READY-005
    pub fn is_held(common_dir: &Path) -> bool {
        let Ok(file) = File::open(common_dir.join("workctl-lease.lock")) else {
            return false;
        };
        let held = matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock));
        // Windows can release a lock some time after the file was closed.
        let _ = file.unlock();
        held
    }
}

/// Claim or transfer returned to the CLI.
#[derive(Debug, Clone)]
pub struct ClaimOutcome {
    pub lease: WorktreeLease,
    pub identity: ClaimIdentity,
    pub worktree_path: PathBuf,
    pub lease_expires_at: i64,
    pub warnings: Vec<ReadinessWarning>,
}

/// Replaces the lease file by rename and remembers what it held before.
struct LeaseInstall {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}

impl LeaseInstall {
    fn write(root: &Path, lease: &WorktreeLease) -> Result<Self> {
        let path = root.join(LEASE_FILE);
        let previous = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("failed to read the current lease file"),
        };
        replace_file(root, serde_json::to_string_pretty(lease)?.as_bytes(), true)?;
        fault(FaultPoint::LeaseInstalled);
        Ok(Self { path, previous })
    }

    fn undo(self, root: &Path) -> Result<()> {
        match self.previous {
            Some(bytes) => replace_file(root, &bytes, false),
            None => fs::remove_file(&self.path).context("failed to remove the unused lease file"),
        }
    }
}

/// Writes beside the lease file, then renames over it. A link at either name is replaced, not
/// followed.
fn replace_file(root: &Path, bytes: &[u8], injectable: bool) -> Result<()> {
    let temp = root.join(LEASE_TEMP_FILE);
    match fs::remove_file(&temp) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("failed to replace {}", show_path(&temp)));
        }
        _ => {}
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .with_context(|| format!("failed to create {}", show_path(&temp)))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    if injectable {
        fault(FaultPoint::LeaseTempWritten);
    }
    fs::rename(&temp, root.join(LEASE_FILE)).context("failed to install the lease file")
}

/// Everything decided before the lease file is touched.
#[derive(Debug)]
pub struct Transfer<'a> {
    pub layout: &'a RepoLayout,
    pub task: &'a TaskRecord,
    pub agent: &'a str,
    pub root: &'a Path,
    pub branch: &'a str,
    /// Observation that must still hold inside the ledger transaction.
    pub observed: &'a Checkout,
    /// Commits on an unrecorded branch that the caller accepted. Any other stops the claim.
    pub adopted: &'a [String],
    /// What the evaluation warned about, for the new owner.
    pub warnings: Vec<ReadinessWarning>,
    pub event: &'a str,
    pub detail: serde_json::Value,
}

/// Installs the next lease file, then moves ownership in one ledger transaction.
// @spec WCTL-LEASE-002, WCTL-LEASE-007, WCTL-REC-003, WCTL-REC-005
pub fn transfer(conn: &mut Connection, plan: Transfer<'_>) -> Result<ClaimOutcome> {
    let fence = plan
        .task
        .fence_token
        .checked_add(1)
        .context("fence overflow")?;
    let identity = ClaimIdentity::issue(conn, fence)?;
    let lease = WorktreeLease {
        task_id: plan.task.id.clone(),
        agent: plan.agent.to_owned(),
        fence_token: fence,
        branch: plan.branch.to_owned(),
    };
    let rules = plan.layout.rules()?.config.claim_rules();
    setup::ignore_lease_files(plan.layout.common_dir());
    let install = LeaseInstall::write(plan.root, &lease)?;
    let grant = Grant {
        rules: &rules,
        lease: &lease,
        identity: &identity,
        worktree: &plan.root.to_string_lossy(),
        previous: plan.task,
        event: plan.event,
        detail: plan.detail,
    };
    let (layout, observed, adopted) = (plan.layout, plan.observed, plan.adopted);
    let mut late = None;
    let committed = commit_grant(conn, grant, |task, all| {
        let now = layout.inspect(task, all);
        ensure!(
            now.same_observation(observed),
            "the checkout for `{}` changed since it was inspected; inspect it again",
            task.id
        );
        let now = now.adopting(adopted);
        late.clone_from(&now.unrecorded);
        Ok(now)
    });
    // The first inspection did not see these commits, so the refusal is the first to show them.
    let committed = committed.map_err(|error| match &late {
        Some(found) => anyhow!(
            "{error:#}\n{}\nThe branch changed while this command was running. The checkout at `{}` stays.",
            name_commits(layout, found),
            layout.display(plan.root)
        ),
        None => error,
    });
    match committed {
        Ok(lease_expires_at) => {
            fault(FaultPoint::AfterCommit);
            layout.forget_checkout_note(&plan.task.id);
            Ok(ClaimOutcome {
                lease,
                identity,
                worktree_path: plan.root.to_path_buf(),
                lease_expires_at,
                warnings: plan.warnings,
            })
        }
        Err(error) => match install.undo(plan.root) {
            Ok(()) => Err(error),
            Err(undo) => Err(error.context(format!(
                "ownership is unchanged, but the previous lease file could not be restored ({undo:#}); run the same command again"
            ))),
        },
    }
}

/// Claims a task: verifies or creates its worktree, installs the lease file, then commits.
///
/// `adopt` accepts the commits on a branch that the ledger never recorded, and nothing else.
// @spec WCTL-LEASE-002, WCTL-LEASE-007, WCTL-READY-001, WCTL-REC-002, WCTL-CFG-005
pub fn claim_task(
    conn: &mut Connection,
    id: &str,
    agent: &str,
    adopt: bool,
) -> Result<ClaimOutcome> {
    ensure!(!agent.trim().is_empty(), "--agent cannot be empty");
    let root = repo_root()?;
    setup::require_commit(&root)?;
    let _lock = LeaseLock::acquire(&git_common_dir()?)?;
    let layout = RepoLayout::discover(&root, conn)?;
    let tasks = list_tasks(conn)?;
    let task = tasks
        .iter()
        .find(|task| task.id == id)
        .with_context(|| format!("task `{id}` not found"))?;
    let mut checkout = layout.inspect(task, &tasks);
    let mut adopted = Vec::new();
    if adopt && let Some(found) = checkout.unrecorded.take() {
        adopted = found.ids;
    }
    let verdict = evaluate_in_ledger(conn, id, Some(&checkout), now_epoch_secs()?)?;
    ensure!(
        verdict.claimable,
        "{}",
        explain_refusal(&layout, &checkout, &verdict)
    );

    let path = checkout
        .expected_path
        .clone()
        .context("a claimable task has no checkout path")?;
    let branch = checkout.expected_branch.clone();
    let (layout, observed) = if checkout.status == CheckoutStatus::Absent {
        layout.note_checkout(id, &path)?;
        // Git may list an adopted branch only in other letter case, and then creates this one. It
        // has to start at the newest accepted commit.
        let base = layout.rules()?.base();
        let start = adopted.first().unwrap_or(&base);
        provision_worktree(&root, &branch, start, &path)?;
        fault(FaultPoint::WorktreeProvisioned);
        let layout = layout.refreshed(&root)?;
        let created = layout.inspect(task, &tasks);
        if let Some(problem) = created
            .problem
            .as_ref()
            .filter(|_| created.status != CheckoutStatus::Dirty)
        {
            bail!("the new worktree cannot be used: {}", problem.detail);
        }
        (layout, created)
    } else {
        (layout, checkout)
    };
    let detail = if adopted.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::json!({ "adopted_commits": adopted })
    };
    transfer(
        conn,
        Transfer {
            layout: &layout,
            task,
            agent,
            root: observed.verified_root()?,
            branch: &branch,
            observed: &observed,
            adopted: &adopted,
            warnings: verdict.warnings,
            event: "task_claimed",
            detail,
        },
    )
}

/// Words a refused claim, and names the commits that somebody has to decide about.
// @spec WCTL-LEASE-007
fn explain_refusal(layout: &RepoLayout, checkout: &Checkout, verdict: &TaskReadiness) -> String {
    let refusal = format_claim_rejection(verdict);
    match &checkout.unrecorded {
        Some(found) => format!("{refusal}\n{}", name_commits(layout, found)),
        None => refusal,
    }
}

/// Lists the commits and says what can be done about them.
fn name_commits(layout: &RepoLayout, found: &UnrecordedCommits) -> String {
    let list = layout
        .list_commits(found)
        .unwrap_or_else(|error| format!("  they cannot be listed: {error:#}"));
    format!(
        "Branch `{0}` has {1}, newest first:\n{list}\nIf they belong to this task, claim it with `--adopt-branch` and they become part of the submission. If not, rename the branch with `git branch -m {0} <NEW-NAME>`, and also move or remove the checkout that has it, if there is one.",
        found.branch,
        found.describe()
    )
}

/// Runs `workctl claim`.
pub fn run_claim(args: &ClaimArgs) -> Result<()> {
    let mut conn = open_ledger()?;
    note_unlanded_file(&conn)?;
    let outcome = claim_task(&mut conn, &args.id, &args.agent, args.adopt_branch)?;
    print_outcome("claim", "Claimed", &outcome, args.json)
}

/// Runs `workctl heartbeat`.
pub fn run_heartbeat(args: &HeartbeatArgs) -> Result<()> {
    let (id, agent) = (&args.id, &args.agent);
    let identity = args.identity.read()?;
    let exp = heartbeat_task(&mut open_ledger()?, id, agent, &identity)?;
    say!("Renewed lease for {id} (agent={agent}, expires_epoch={exp})")
}

/// Prints the only copy of the claim identity, and the warnings.
// @spec WCTL-LEASE-004, WCTL-OUT-002, WCTL-OUT-003, WCTL-READY-004
pub fn print_outcome(kind: &str, verb: &str, outcome: &ClaimOutcome, json: bool) -> Result<()> {
    let lease = &outcome.lease;
    let text = if json {
        let doc = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "kind": kind,
            "task_id": lease.task_id,
            "agent": lease.agent,
            "fence_token": lease.fence_token,
            "claim": outcome.identity.to_string(),
            "branch": lease.branch,
            "worktree_path": outcome.worktree_path,
            "lease_expires_at": outcome.lease_expires_at,
            "warnings": outcome.warnings,
        });
        format!("{}\n", serde_json::to_string_pretty(&doc)?)
    } else {
        let mut text = format!(
            "{verb} {} (agent={}, fence_token={}, branch={}, worktree={}, expires_epoch={})\n\
             Your claim identity, shown once. heartbeat, verify-write and finish need it:\n  \
             WORKCTL_CLAIM={}\n",
            lease.task_id,
            lease.agent,
            lease.fence_token,
            lease.branch,
            show_path(&outcome.worktree_path),
            outcome.lease_expires_at,
            outcome.identity
        );
        for warning in &outcome.warnings {
            writeln!(text, "Warning: {}", format_warning_line(warning))?;
        }
        text
    };
    output::deliver(&text).with_context(|| {
        format!(
            "`{}` is claimed by `{}`, but its identity could not be printed and cannot be shown again; wait for the lease to expire, then run `workctl recover {}`",
            lease.task_id, lease.agent, lease.task_id
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewTaskSpec, add_task, fetch_task, init_schema};
    use crate::git::{run_git, write_text_file};

    // @spec WCTL-REC-003, WCTL-REC-005
    #[test]
    fn a_change_between_inspection_and_commit_is_caught_inside_the_transaction() -> Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let base =
            std::env::temp_dir().join(format!("workctl-lease-{}-{stamp}", std::process::id()));
        let result = change_during_transfer(&base);
        fs::remove_dir_all(&base)?;
        result
    }

    fn change_during_transfer(base: &Path) -> Result<()> {
        let repo = base.join("repo");
        write_text_file(&repo.join("a.txt"), "base")?;
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            run_git(Some(&repo), args)?;
        }
        let mut conn = Connection::open_in_memory()?;
        init_schema(&conn)?;
        add_task(
            &mut conn,
            &NewTaskSpec {
                id: "T-1".to_owned(),
                segment: "s".to_owned(),
                title: "t".to_owned(),
                scope_paths: vec!["**".to_owned()],
                depends_on: Vec::new(),
                allow_hotspot: false,
            },
        )?;
        let before = RepoLayout::discover(&repo, &conn)?;
        let root = before.primary_root_for_test().with_file_name("wt-t-1");
        provision_worktree(&repo, "task/t-1", "main", &root)?;
        write_text_file(&root.join("a.txt"), "unfinished")?;
        write_text_file(&root.join(LEASE_FILE), "previous lease")?;

        let layout = RepoLayout::discover(&repo, &conn)?;
        let tasks = list_tasks(&conn)?;
        let observed = layout.inspect(&tasks[0], &tasks);
        let plan = |observed| Transfer {
            layout: &layout,
            task: &tasks[0],
            agent: "b",
            root: &root,
            branch: "task/t-1",
            observed,
            adopted: &[],
            warnings: Vec::new(),
            event: "task_recovered",
            detail: serde_json::json!({}),
        };
        // The digest was already checked. The old process now writes once more.
        write_text_file(&root.join("a.txt"), "one more write")?;
        let error = transfer(&mut conn, plan(&observed))
            .err()
            .context("a changed checkout was transferred")?;
        assert!(format!("{error:#}").contains("changed since"), "{error:#}");
        assert_eq!(fs::read(root.join(LEASE_FILE))?, b"previous lease");
        let task = fetch_task(&conn, "T-1")?.context("task")?;
        assert_eq!((task.state.as_str(), task.fence_token), ("ready", 0));

        let fresh = layout.inspect(&tasks[0], &tasks);
        assert_eq!(transfer(&mut conn, plan(&fresh))?.lease.fence_token, 1);
        Ok(())
    }

    // @spec WCTL-LEASE-007
    #[test]
    fn a_commit_that_nobody_accepted_stops_an_adoption() {
        let ids = |all: &[&str]| all.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let mut found = Checkout::absent("task/t-1");
        found.unrecorded = Some(UnrecordedCommits {
            branch: "task/t-1".to_owned(),
            base: "main".to_owned(),
            ids: ids(&["b", "a"]),
        });
        // Some of the accepted commits may have landed in the meantime.
        assert_eq!(
            found.clone().adopting(&ids(&["c", "b", "a"])).unrecorded,
            None
        );
        for accepted in [ids(&[]), ids(&["a"])] {
            assert_eq!(found.clone().adopting(&accepted), found);
        }
    }

    // @spec WCTL-LEASE-004
    #[test]
    fn identities_round_trip_and_never_appear_in_debug_output() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let one = ClaimIdentity::issue(&conn, 7)?;
        let two = ClaimIdentity::issue(&conn, 7)?;
        assert_ne!(one, two);
        assert_eq!(ClaimIdentity::from_caller(Some(&one.to_string()))?, one);
        assert_eq!(format!("{one:?}"), "ClaimIdentity(fence 7)");
        for bad in [
            "", " ", "f", "f1", "f1-", "f0-", "7-abc", "f-1", "f1-xyz", "fé-é",
        ] {
            assert!(ClaimIdentity::from_caller(Some(bad)).is_err(), "{bad}");
        }
        assert!(ClaimIdentity::from_caller(None).is_err());
        Ok(())
    }
}
