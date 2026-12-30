//! Decides which copy of the configuration is in force, and which branch it is read from.
//!
//! Rules come from the commit at the tip of the target branch, out of Git's object store. A working
//! tree, a task branch or a review candidate is written by the agent whose work is being judged, so
//! none of them can supply a rule. The operator's choice of target lives in the local ledger.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::config::{CONFIG_FILE, Config, DEFAULT_TARGET, check_branch_name, show_command};
use crate::db::{begin, now_epoch_secs, open_db_readonly, table_exists};
use crate::git::{find_revision, git_bytes, git_common_dir, repo_root, run_git};
use crate::integration_git::{is_object_id, pending_publication};
use crate::lease::LeaseLock;
use crate::output::{self, complain, say};
use crate::readiness::load_open_integration_leases;
use crate::trust;

const TARGET_KEY: &str = "target_branch";

/// Object ID and content of the file in one commit, or `None` if the commit has no such file.
type CommittedFile = Option<(String, Vec<u8>)>;

/// The commit that was read last, and its file. A command needs the rules of one commit several times.
/// The key is an object ID, so what it names cannot change. Which commit the target branch is at is
/// never kept: somebody can publish while a command runs, and the dashboard runs for days.
static LAST_READ: Mutex<Option<(String, CommittedFile)>> = Mutex::new(None);

#[derive(Debug, clap::Args)]
pub struct ConfigArgs {
    /// Validate the `workctl.toml` in this checkout before you commit it.
    #[arg(long, default_value_t = false)]
    check: bool,
    /// Emit versioned machine-readable JSON output.
    #[arg(long, default_value_t = false, conflicts_with = "check")]
    json: bool,
}

/// Branch that work is published to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub branch: String,
    /// Whether the operator chose it with `init --target`.
    pub recorded: bool,
}

impl Target {
    /// Returns `true` for branches that never take direct writes and are never collected.
    // @spec WCTL-CFG-004
    #[must_use]
    pub fn protects(&self, branch: &str) -> bool {
        branch == self.branch || matches!(branch, "main" | "master")
    }

    /// Full name of the branch, which no tag or remote branch can shadow.
    #[must_use]
    pub fn full_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }
}

/// Configuration in force, with its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub target: Target,
    /// Commit the file was read from. Absent when the default target does not exist.
    pub commit: Option<String>,
    /// Object ID of the file, or `None` for built-in rules.
    pub blob: Option<String>,
    pub config: Config,
}

impl Rules {
    /// Start point of new task branches: the target, or HEAD when nobody chose one and there is no
    /// `main`.
    // @spec WCTL-CFG-004
    #[must_use]
    pub fn base(&self) -> String {
        if self.commit.is_some() {
            self.target.full_ref()
        } else {
            "HEAD".to_owned()
        }
    }
}

/// Reads one ledger setting. Ledgers from older versions have none.
pub fn setting(conn: &Connection, key: &str) -> Result<Option<String>> {
    if !table_exists(conn, "settings")? {
        return Ok(None);
    }
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

/// Stores one ledger setting, or removes it.
pub fn store_setting(conn: &Connection, key: &str, value: Option<&str>) -> Result<()> {
    match value {
        Some(value) => conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?,
        None => conn.execute("DELETE FROM settings WHERE key = ?1", [key])?,
    };
    Ok(())
}

/// Returns the branch chosen by the operator, or `main`.
// @spec WCTL-CFG-004
pub fn target(conn: Option<&Connection>) -> Result<Target> {
    let recorded = match conn {
        Some(conn) => setting(conn, TARGET_KEY)?,
        None => None,
    };
    Ok(Target {
        recorded: recorded.is_some(),
        branch: recorded.unwrap_or_else(|| DEFAULT_TARGET.to_owned()),
    })
}

/// Returns the commit at the tip of the target, or `None` when nobody chose one and `main` is absent.
// @spec WCTL-CFG-004
pub fn target_tip(cwd: &Path, target: &Target) -> Result<Option<String>> {
    let tip = branch_tip(cwd, &target.branch)?;
    ensure!(
        tip.is_some() || !target.recorded,
        "the target branch `{}` does not exist; restore it, or choose another with `workctl init --target <BRANCH>`",
        target.branch
    );
    Ok(tip)
}

fn branch_tip(cwd: &Path, branch: &str) -> Result<Option<String>> {
    find_revision(cwd, &format!("refs/heads/{branch}^{{commit}}"))
}

/// Loads the configuration in force.
// @spec WCTL-CFG-001, WCTL-CFG-003
pub fn load(conn: Option<&Connection>, cwd: &Path) -> Result<Rules> {
    let target = target(conn)?;
    let tip = target_tip(cwd, &target)?;
    at_tip(cwd, target, tip)
}

/// Loads the configuration in force for a caller that has just looked up the tip with
/// [`target_tip`].
// @spec WCTL-CFG-001, WCTL-CFG-003
pub fn at_tip(cwd: &Path, target: Target, tip: Option<String>) -> Result<Rules> {
    let Some(commit) = tip else {
        return Ok(Rules {
            target,
            commit: None,
            blob: None,
            config: Config::builtin(),
        });
    };
    at_commit(cwd, target, commit)
}

/// Loads the configuration of one commit on the target branch.
// @spec WCTL-CFG-002, WCTL-CFG-003
pub fn at_commit(cwd: &Path, target: Target, commit: String) -> Result<Rules> {
    let place = format!("`{CONFIG_FILE}` on `{}`", target.branch);
    let found = read_committed(cwd, &commit).with_context(|| place.clone())?;
    let (blob, config) = match found {
        Some((blob, bytes)) => {
            let config = Config::parse(&bytes).map_err(|why| anyhow::anyhow!("{place}: {why}"))?;
            (Some(blob), config)
        }
        None => (None, Config::builtin()),
    };
    if let Some(named) = config
        .target_branch
        .as_deref()
        .filter(|named| *named != target.branch)
    {
        bail!(
            "{place}: target_branch is {named:?}, but workctl follows `{}`; run `{}` or correct the file",
            target.branch,
            init_command(named)
        );
    }
    Ok(Rules {
        target,
        commit: Some(commit),
        blob,
        config,
    })
}

/// Loads the configuration of one commit on the branch that the operator chose as the target.
pub fn on_target(cwd: &Path, branch: &str, commit: &str) -> Result<Rules> {
    let target = Target {
        branch: branch.to_owned(),
        recorded: true,
    };
    at_commit(cwd, target, commit.to_owned())
}

/// Suggests a command that is safe to paste, whatever the file contained.
fn init_command(branch: &str) -> String {
    let plain = show_command(&[branch.to_owned()]) == branch;
    let shown = if plain { branch } else { "<BRANCH>" };
    format!("workctl init --target {shown}")
}

/// Refuses a candidate that would leave the target without usable rules.
// @spec WCTL-CFG-003
pub fn check_candidate_file(cwd: &Path, rules: &Rules, candidate: &str) -> Result<()> {
    let place = format!("the candidate's `{CONFIG_FILE}`");
    let Some((_, bytes)) = read_committed(cwd, candidate).with_context(|| place.clone())? else {
        ensure!(
            rules.blob.is_none(),
            "the candidate removes `{CONFIG_FILE}`, which would silently return this repository to built-in rules; remove it on `{}` directly if that is intended",
            rules.target.branch
        );
        return Ok(());
    };
    let config = Config::parse(&bytes).map_err(|why| anyhow::anyhow!("{place}: {why}"))?;
    if let Some(named) = config
        .target_branch
        .filter(|named| *named != rules.target.branch)
    {
        bail!(
            "{place}: target_branch is {named:?}, but this review targets `{}`",
            rules.target.branch
        );
    }
    Ok(())
}

/// Reads the file from a commit, without filters, links or the working tree. Asks Git only for what
/// [`LAST_READ`] does not have. A failure is not kept.
// @spec WCTL-GIT-001
fn read_committed(cwd: &Path, commit: &str) -> Result<CommittedFile> {
    let last = LAST_READ.lock().ok().and_then(|last| last.clone());
    let last_file = match last {
        Some((known, file)) if known == commit => return Ok(file),
        Some((_, file)) => file,
        None => None,
    };
    let file = match find_committed(cwd, commit)? {
        None => None,
        Some(blob) => Some(match last_file {
            Some(file) if file.0 == blob => file,
            _ => {
                let bytes = git_bytes(Some(cwd), &["cat-file", "blob", &blob])?;
                (blob, bytes)
            }
        }),
    };
    if is_object_id(commit)
        && let Ok(mut last) = LAST_READ.lock()
    {
        *last = Some((commit.to_owned(), file.clone()));
    }
    Ok(file)
}

/// Returns the object ID of the file in a commit, which must be a regular file.
fn find_committed(cwd: &Path, commit: &str) -> Result<Option<String>> {
    let entry = run_git(
        Some(cwd),
        &["ls-tree", "-z", "--full-tree", commit, "--", CONFIG_FILE],
    )?;
    let entry = entry.trim_end_matches('\0');
    if entry.is_empty() {
        return Ok(None);
    }
    let fields: Vec<&str> = entry.split([' ', '\t']).collect();
    let [mode, "blob", blob, CONFIG_FILE] = fields[..] else {
        bail!("it is not a regular file");
    };
    ensure!(
        matches!(mode, "100644" | "100755"),
        "it is not a regular file"
    );
    Ok(Some(blob.to_owned()))
}

/// Validates the copy in a working tree before it is committed. Returns `None` if there is none.
// @spec WCTL-CFG-008
pub fn read_working_copy(root: &Path) -> Result<Option<Config>> {
    let path = root.join(CONFIG_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other.with_context(|| format!("`{CONFIG_FILE}` cannot be read"))?,
    };
    ensure!(meta.is_file(), "`{CONFIG_FILE}`: it is not a regular file");
    let bytes = std::fs::read(&path).with_context(|| format!("`{CONFIG_FILE}` cannot be read"))?;
    Config::parse(&bytes)
        .map(Some)
        .map_err(|why| anyhow::anyhow!("`{CONFIG_FILE}` in this checkout: {why}"))
}

fn has_working_copy(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(CONFIG_FILE)).is_ok()
}

/// Explains that a file in this checkout is ignored because the target has none.
// @spec WCTL-CFG-008
#[must_use]
pub fn unlanded_note(rules: &Rules, root: &Path) -> Option<String> {
    (rules.blob.is_none() && has_working_copy(root)).then(|| {
        format!(
            "note: `{CONFIG_FILE}` in this checkout is not in effect; rules come from the tip of `{}`, which has no such file",
            rules.target.branch
        )
    })
}

/// Records the branch that work is published to.
// @spec WCTL-CFG-004
pub fn set_target(
    conn: &mut Connection,
    common_dir: &Path,
    root: &Path,
    branch: &str,
) -> Result<()> {
    check_branch_name(branch).map_err(|why| anyhow::anyhow!("--target {why}"))?;
    // Claims read the target while they hold this lock.
    let _lock = LeaseLock::acquire(common_dir)?;
    let commit = branch_tip(root, branch)?
        .with_context(|| format!("the local branch `{branch}` does not exist"))?;
    on_target(root, branch, &commit)?;
    let tx = begin(conn)?;
    let current = target(Some(&tx))?;
    if current.branch != branch {
        let now = now_epoch_secs()?;
        if let Some(lease) = load_open_integration_leases(&tx)?
            .into_iter()
            .find(|lease| lease.expires_at > now)
        {
            bail!(
                "`{}` is under review by {} for `{}`; finish or release that review before changing the target",
                lease.task_id,
                lease.agent,
                current.branch
            );
        }
        ensure!(
            !pending_publication(root)?,
            "a publication to `{}` has not finished updating its checkout; repeat `workctl integrate publish` or run `workctl mark-done` before changing the target",
            current.branch
        );
    }
    store_setting(&tx, TARGET_KEY, Some(branch))?;
    tx.commit()?;
    Ok(())
}

/// Builds the document printed by `config --json`.
// @spec WCTL-CFG-008
pub fn to_json(conn: Option<&Connection>, rules: &Rules) -> Result<Value> {
    let config = &rules.config;
    let mut settings = serde_json::Map::new();
    for (name, value) in [
        ("worktree_path", json!(config.worktree_path)),
        ("lease_minutes", json!(config.lease_minutes)),
        ("protected_files", json!(all_protected(config))),
        ("checks", json!(config.checks.commands())),
        ("spec_check", json!(config.spec_check)),
        ("self_review", json!(config.self_review)),
        ("disposable_files", json!(config.disposable_files)),
    ] {
        settings.insert(
            name.to_owned(),
            json!({"value": value, "source": config.source(name)}),
        );
    }
    Ok(json!({
        "schema_version": 1,
        "target_branch": rules.target.branch,
        "target_source": if rules.target.recorded { "recorded" } else { "default" },
        "commit": rules.commit,
        "file": rules.blob,
        "profile": config.profile.as_str(),
        "settings": settings,
        "checks_status": trust::status(conn, &config.checks)?.as_str(),
    }))
}

fn all_protected(config: &Config) -> Vec<String> {
    let mut all = vec![CONFIG_FILE.to_owned()];
    all.extend(
        config
            .protected_files
            .iter()
            .filter(|glob| *glob != CONFIG_FILE)
            .cloned(),
    );
    all
}

/// Renders the configuration for people.
// @spec WCTL-CFG-008
pub fn to_text(conn: Option<&Connection>, rules: &Rules) -> Result<String> {
    use std::fmt::Write;
    let config = &rules.config;
    let mut out = String::new();
    let chosen = if rules.target.recorded {
        "chosen with `workctl init --target`"
    } else {
        "default"
    };
    writeln!(out, "target branch    {} ({chosen})", rules.target.branch)?;
    let short = |oid: &str| oid.chars().take(12).collect::<String>();
    match (&rules.blob, &rules.commit) {
        (Some(_), Some(commit)) => {
            writeln!(out, "rules            {CONFIG_FILE} at {}", short(commit))?;
        }
        _ => writeln!(
            out,
            "rules            built in; the target has no {CONFIG_FILE}"
        )?,
    }
    writeln!(out, "profile          {}\n", config.profile.as_str())?;
    let mut row = |name: &str, value: &str| {
        let source = match config.source(name) {
            "file" => CONFIG_FILE,
            _ => "default",
        };
        writeln!(out, "{name:<16} {value}  [{source}]")
    };
    row("worktree_path", &config.worktree_path)?;
    row("lease_minutes", &config.lease_minutes.to_string())?;
    row("protected_files", &show_command(&all_protected(config)))?;
    row("spec_check", &config.spec_check.to_string())?;
    row("self_review", &config.self_review.to_string())?;
    let disposable = show_command(&config.disposable_files);
    row(
        "disposable_files",
        if disposable.is_empty() {
            "none"
        } else {
            &disposable
        },
    )?;
    let commands = config.checks.commands();
    let status = trust::status(conn, &config.checks)?;
    row("checks", status.describe())?;
    for command in commands {
        writeln!(out, "  {}", show_command(&command))?;
    }
    Ok(out)
}

/// Loads the rules in force and points out a file in this checkout that is not.
// @spec WCTL-CFG-008
pub fn load_with_note(conn: Option<&Connection>, root: &Path) -> Result<Rules> {
    let rules = load(conn, root)?;
    if let Some(note) = unlanded_note(&rules, root) {
        complain!("{note}");
    }
    Ok(rules)
}

/// Prints the same note for commands that load the rules themselves and report their own errors.
// @spec WCTL-CFG-008
pub fn note_unlanded_file(conn: &Connection) -> Result<()> {
    let root = repo_root()?;
    // Without a file there is nothing to point out, whatever the rules are.
    if has_working_copy(&root)
        && let Ok(rules) = load(Some(conn), &root)
        && let Some(note) = unlanded_note(&rules, &root)
    {
        complain!("{note}");
    }
    Ok(())
}

/// Runs `workctl config`.
// @spec WCTL-CFG-008
pub fn run(args: &ConfigArgs) -> Result<()> {
    let root = repo_root()?;
    let conn = open_db_readonly(&git_common_dir()?)?;
    if args.check {
        let config = read_working_copy(&root)?
            .with_context(|| format!("this checkout has no `{CONFIG_FILE}`"))?;
        say!(
            "`{CONFIG_FILE}` in this checkout is valid (profile {})",
            config.profile.as_str()
        )?;
        let target = target(conn.as_ref())?.branch;
        if let Some(named) = config.target_branch.filter(|named| *named != target) {
            say!(
                "It names `{named}` as the target, but workctl follows `{target}` until you run `workctl init --target`"
            )?;
        }
        return Ok(());
    }
    let rules = load_with_note(conn.as_ref(), &root)?;
    if args.json {
        let doc = to_json(conn.as_ref(), &rules)?;
        say!("{}", serde_json::to_string_pretty(&doc)?)?;
    } else {
        output::report(&to_text(conn.as_ref(), &rules)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{in_temp_dir, make_repo, write_text_file};

    fn land(repo: &Path, minutes: u32) -> Result<()> {
        let text =
            format!("schema_version = 1\nprofile = \"generic\"\nlease_minutes = {minutes}\n");
        write_text_file(&repo.join(CONFIG_FILE), &text)?;
        run_git(Some(repo), &["add", "."])?;
        run_git(Some(repo), &["commit", "-qm", "rules"])?;
        Ok(())
    }

    /// The commits stay the same, but the branch goes from one to another.
    // @spec WCTL-CFG-003, WCTL-GIT-001
    #[test]
    fn one_process_follows_the_target_to_every_commit() -> Result<()> {
        in_temp_dir("rules", |base| {
            let repo = make_repo(base)?;
            let minutes = || load(None, &repo).map(|rules| rules.config.lease_minutes);
            let built_in = load(None, &repo)?;
            assert_eq!(built_in.blob, None);
            land(&repo, 41)?;
            assert_eq!(minutes()?, 41);
            assert_eq!(minutes()?, 41, "asked again");
            land(&repo, 42)?;
            assert_eq!(minutes()?, 42);
            // The file stays the same, and the commit is another one.
            run_git(Some(&repo), &["commit", "-qm", "x", "--allow-empty"])?;
            assert_eq!(minutes()?, 42);
            run_git(Some(&repo), &["reset", "-q", "--hard", "HEAD~2"])?;
            assert_eq!(minutes()?, 41, "back to a commit from before");
            run_git(Some(&repo), &["reset", "-q", "--hard", "HEAD~1"])?;
            assert_eq!(load(None, &repo)?, built_in);
            Ok(())
        })
    }

    // @spec WCTL-CFG-002, WCTL-GIT-001
    #[test]
    fn a_file_that_could_not_be_read_is_read_again() -> Result<()> {
        in_temp_dir("reread", |base| {
            let repo = make_repo(base)?;
            land(&repo, 43)?;
            let blob = run_git(Some(&repo), &["rev-parse", "HEAD:workctl.toml"])?;
            let (folder, name) = blob.split_at(2);
            let object = repo.join(".git/objects").join(folder).join(name);
            let aside = base.join("object");
            std::fs::rename(&object, &aside)?;
            assert!(load(None, &repo).is_err(), "Git found the object");
            assert!(
                load(None, &repo).is_err(),
                "only the failure was there to keep"
            );
            std::fs::rename(&aside, &object)?;
            assert_eq!(load(None, &repo)?.config.lease_minutes, 43);
            Ok(())
        })
    }
}
