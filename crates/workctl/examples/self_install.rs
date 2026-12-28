//! Builds workctl from the tip of the target branch and installs it as the copy that coordinates
//! the work on this repository, `<git common dir>/bin/workctl`. `scripts/workctl` starts that copy.
//!
//! Run `cargo run --locked --example self_install` in any checkout of the repository. The ledger
//! knows the target branch. A new clone has no ledger, so its first run needs the name:
//! `cargo run --locked --example self_install -- <target branch>`.
//!
//! Everything that can fail happens before the installed copy is touched. The build takes place in
//! a temporary folder that no worktree list knows, so nobody's checkout or branch matters.

use std::env::consts::EXE_SUFFIX;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::backup::Progress;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[path = "../tests/support/command.rs"]
pub(crate) mod command;
#[path = "../tests/support/folder.rs"]
pub(crate) mod folder;

/// Start of the name of the folder that holds the source and the build.
const FOLDER: &str = "workctl-self-install";
/// Start of the names of files next to the copies that are of no use after a run.
const SPARE: &str = "workctl-spare-";
/// The file next to the copies that says which commit `workctl` was built from.
const SOURCE: &str = "workctl-source.txt";
/// The command for a clone that has no ledger yet.
const FIRST_RUN: &str = "cargo run --locked --example self_install -- <target branch>";
/// Every hook that `workctl init --hook` wrote contains this.
const HOOK_MARK: &str = "# Written by `workctl init --hook`: ";

/// Where this clone keeps what all its checkouts share, and the checkout that the caller is in.
struct Repo {
    root: PathBuf,
    common: PathBuf,
}

/// A program that was built and has shown that it starts.
struct Built {
    program: PathBuf,
    version: String,
    ledger_format: i64,
}

// The suite for this file calls `run`, because its own arguments mean something else.
#[cfg(not(test))]
fn main() -> Result<()> {
    run(std::env::args().skip(1).collect())
}

/// Builds and installs the copy. The only argument is the name of the target branch, and only a
/// clone whose ledger names none needs it.
// @spec WCTL-SELF-001
pub(crate) fn run(mut args: Vec<String>) -> Result<()> {
    let named = args.pop();
    ensure!(args.is_empty(), "usage: {FIRST_RUN}");
    let rev_parse = |what| -> Result<PathBuf> {
        let args = ["rev-parse", "--path-format=absolute", what];
        // Git separates folders with `/` on Windows too. Put together again, a path has only `\`.
        Ok(Path::new(&git(Path::new("."), &args)?)
            .components()
            .collect())
    };
    let repo = Repo {
        root: rev_parse("--show-toplevel")?,
        common: rev_parse("--git-common-dir")?,
    };
    // It is released when the process ends, however that happens.
    let mut lock = repo.lock()?;
    remove_leftover(&mut lock)?;

    let ledger = repo.open_ledger()?;
    let recorded = recorded_target(ledger.as_ref())?;
    let branch = choose_target(recorded.as_deref(), named, ledger.is_some())?;
    // Not with `rev-parse`, which would take `next~1` as well.
    let tip = format!("refs/heads/{branch}");
    let commit = git(&repo.root, &["show-ref", "--verify", "--hash", &tip])
        .with_context(|| format!("there is no local branch `{branch}` to build"))?;
    if repo.is_installed(&commit)? {
        sweep(&repo.bin());
        let hook = repo.refresh_hook();
        println!("The copy from {commit}, the tip of `{branch}`, is installed already");
        return hook;
    }
    println!("Building {commit}, the tip of `{branch}`");

    let folder = folder::create(FOLDER)?;
    let result = record(&mut lock, &folder)
        .and_then(|()| repo.build(&folder, &commit))
        .and_then(|built| repo.install(&built, ledger.as_ref(), &commit));
    if let Err(why) = fs::remove_dir_all(&folder) {
        eprintln!(
            "note: {} could not be removed ({why}); the next run tries again",
            folder.display()
        );
    }
    result?;
    if recorded.is_none() && (ledger.is_none() || branch != "main") {
        println!(
            "No ledger names `{branch}` as the target yet. Do that next: scripts/workctl init --hook --target {branch}"
        );
    }
    Ok(())
}

impl Repo {
    /// Lets one run at a time build and replace the copy.
    fn lock(&self) -> Result<File> {
        let path = self.common.join("workctl-self-install.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => bail!("another run is replacing the copy already"),
            Err(TryLockError::Error(why)) => {
                Err(why).with_context(|| format!("failed to lock {}", path.display()))
            }
        }
    }

    fn bin(&self) -> PathBuf {
        self.common.join("bin")
    }

    fn current(&self) -> PathBuf {
        self.bin().join(format!("workctl{EXE_SUFFIX}"))
    }

    /// Whether an earlier run built the present copy from `commit`. Another build of the same commit
    /// would bring nothing new and push out the copy before it, which is the way back.
    fn is_installed(&self, commit: &str) -> Result<bool> {
        let current = self.current();
        if !current.try_exists()? {
            return Ok(false);
        }
        // Somebody can have put another copy there by hand, so the hash has to fit as well.
        let source = fs::read_to_string(self.bin().join(SOURCE)).unwrap_or_default();
        Ok(source == source_of(commit, &current)?)
    }

    fn open_ledger(&self) -> Result<Option<Connection>> {
        let path = self.common.join("workctl.db");
        if !path.try_exists()? {
            return Ok(None);
        }
        let ledger = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("failed to open {}", path.display()))?;
        ledger.busy_timeout(Duration::from_secs(60))?;
        Ok(Some(ledger))
    }

    /// Builds the files of `commit` and nothing else, and starts the result.
    ///
    /// The files are written with an index of their own. So Git records no worktree that would stay
    /// after an interruption, and takes no file, attribute or hook from a checkout.
    fn build(&self, folder: &Path, commit: &str) -> Result<Built> {
        let source = folder.join("source");
        fs::create_dir(&source)?;
        let git_dir = format!("--git-dir={}", self.common.display());
        let written = command::at(Some(&source), "git")
            .env("GIT_INDEX_FILE", folder.join("index"))
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args([&git_dir, "--work-tree=."])
            .args(["-c", "core.hooksPath=/dev/null"])
            // It would start a process that keeps the folder open.
            .args(["-c", "core.fsmonitor=false"])
            .args(["read-tree", "--reset", "-u", "--no-sparse-checkout", commit])
            .status()?;
        ensure!(written.success(), "failed to write the files of {commit}");

        let cargo = cargo();
        let target = folder.join("target");
        // Named here, a target in the caller's variables or Cargo settings does not count. It would
        // move the result, or build a program that does not run on this system.
        let host = host()?;
        let status = command::at(Some(&source), &cargo)
            .args(["build", "--release", "--locked", "--bin", "workctl"])
            .args(["--target", &host])
            .arg("--target-dir")
            .arg(&target)
            .status()
            .with_context(|| format!("failed to start {cargo}"))?;
        ensure!(
            status.success(),
            "the build of {commit} failed; nothing was replaced"
        );
        let program = format!("workctl{EXE_SUFFIX}");
        Built::check(target.join(host).join("release").join(program))
    }

    fn install(&self, built: &Built, ledger: Option<&Connection>, commit: &str) -> Result<()> {
        if let Some(ledger) = ledger {
            self.protect(ledger, built, commit)?;
        }
        let bin = self.bin();
        fs::create_dir_all(&bin)?;
        sweep(&bin);
        let replaced = replace(&bin, &built.program, commit, |next, current| {
            fs::rename(next, current)
        });
        sweep(&bin);
        let previous = replaced?;

        // It prints lines of its own. What was installed comes last, also if this fails.
        let hook = self.refresh_hook();
        println!(
            "Installed workctl {} (ledger format {}) from {commit} as {}",
            built.version,
            built.ledger_format,
            self.current().display()
        );
        match previous {
            Some(path) => println!("The copy before it is {}", path.display()),
            None => println!("It is the first copy in this clone."),
        }
        hook
    }

    /// Refuses a program that could not read the ledger any more, and backs up the ledger as the
    /// replaced copy knew it.
    ///
    /// The backup does not depend on a new format number, because a program can also add a column
    /// without one. For each format, the newest backup stays.
    fn protect(&self, ledger: &Connection, built: &Built, commit: &str) -> Result<()> {
        let present: i64 = ledger.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let new = built.ledger_format;
        ensure!(
            new >= present,
            "{commit} writes ledger format {new}, but the ledger has format {present} already; nothing was replaced"
        );
        let backup = self
            .common
            .join(format!("workctl-format-{present}-backup.db"));
        back_up(ledger, &backup).with_context(|| {
            format!(
                "failed to back up the ledger to {}; nothing was replaced",
                backup.display()
            )
        })?;
        println!(
            "The ledger as it was before this change: {}",
            backup.display()
        );
        if new > present {
            println!("The new copy changes the ledger from format {present} to {new}.");
        }
        Ok(())
    }

    /// Lets the new copy bring its commit hook up to date. Whether a clone has one is not decided
    /// here.
    fn refresh_hook(&self) -> Result<()> {
        let hooks = ["rev-parse", "--path-format=absolute", "--git-path", "hooks"];
        let hook = PathBuf::from(git(&self.root, &hooks)?).join("pre-commit");
        if !fs::read_to_string(hook).is_ok_and(|text| text.contains(HOOK_MARK)) {
            return Ok(());
        }
        let status = command::at(Some(&self.root), &self.current().to_string_lossy())
            .args(["init", "--hook"])
            .status()?;
        ensure!(
            status.success(),
            "the new copy is installed, but it could not refresh the commit hook; run `scripts/workctl init --hook`"
        );
        Ok(())
    }
}

impl Built {
    fn check(program: PathBuf) -> Result<Self> {
        let out = command::at(None, &program.to_string_lossy())
            .args(["version", "--json"])
            .output()
            .context("the new program does not start; nothing was replaced")?;
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let (Some(version), Some(ledger_format), true) = (
            doc["version"].as_str(),
            doc["ledger_format"].as_i64(),
            out.status.success(),
        ) else {
            bail!(
                "the new program does not answer `version --json` ({}); nothing was replaced\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        };
        Ok(Self {
            version: version.to_owned(),
            ledger_format,
            program,
        })
    }
}

/// Writes a complete copy of the ledger to `file`, or leaves `file` as it was.
fn back_up(ledger: &Connection, file: &Path) -> Result<()> {
    let unfinished = file.with_extension("unfinished");
    // Left by a run that was stopped.
    if unfinished.try_exists()? {
        fs::remove_file(&unfinished)?;
    }
    // SQLite makes the copy, because the newest changes can be in another file (`-wal`).
    ledger.backup("main", &unfinished, None::<fn(Progress)>)?;
    Ok(fs::rename(&unfinished, file)?)
}

/// Puts `program` in the place of `workctl` in one step, and returns where the copy before it is.
///
/// Windows does not replace a program that is running, unless its file has a second name. The old
/// copy therefore becomes `workctl-previous` before the swap and not after it. So a run that is
/// stopped anywhere never leaves the old copy under a spare name only.
///
/// `swap` renames its first path to its second. A test looks at the copies in that moment.
// @spec WCTL-SELF-001
pub(crate) fn replace(
    bin: &Path,
    program: &Path,
    commit: &str,
    swap: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<Option<PathBuf>> {
    // Windows keeps the spare file of a program that still runs. With a stamp, no name is taken.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let file = |name: &str| bin.join(format!("{name}{EXE_SUFFIX}"));
    let spare = |name: &str| file(&format!("{SPARE}{name}-{stamp}"));
    let (current, previous) = (file("workctl"), file("workctl-previous"));
    let (next, kept, older) = (spare("next"), spare("kept"), spare("older"));

    fs::copy(program, &next).with_context(|| format!("failed to write {}", next.display()))?;
    // If the run stops before the swap, this does not fit the copy, and the next run builds again.
    fs::write(bin.join(SOURCE), source_of(commit, program)?)?;
    let is_first = !give_second_name(&current, &kept)?;
    if !is_first {
        // The previous copy can be running too, for example as a dashboard.
        give_second_name(&previous, &older)
            .and_then(|_| Ok(fs::rename(&kept, &previous)?))
            .context("failed to keep the present copy; nothing was replaced")?;
    }
    if let Err(why) = swap(&next, &current) {
        // Without an older copy this does nothing.
        let _ = fs::rename(&older, &previous);
        return Err(why).with_context(|| {
            format!(
                "failed to replace {}, which is unchanged",
                current.display()
            )
        });
    }
    Ok((!is_first).then_some(previous))
}

/// Returns the text of [`SOURCE`] for `program`, built from `commit`.
fn source_of(commit: &str, program: &Path) -> Result<String> {
    let mut text = format!("commit {commit}\nsha256 ");
    for byte in Sha256::digest(fs::read(program)?) {
        use std::fmt::Write;
        write!(text, "{byte:02x}")?;
    }
    text.push('\n');
    Ok(text)
}

/// Returns `false` if there is no such file.
fn give_second_name(file: &Path, name: &Path) -> Result<bool> {
    match fs::hard_link(file, name) {
        Ok(()) => Ok(true),
        Err(why) if why.kind() == ErrorKind::NotFound => Ok(false),
        Err(why) => {
            Err(why).with_context(|| format!("failed to give {} a second name", file.display()))
        }
    }
}

/// Deletes spare files, except those of programs that still run on Windows. A later run deletes
/// them.
fn sweep(bin: &Path) {
    let Ok(entries) = fs::read_dir(bin) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(SPARE) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Deletes the folder of a run that was stopped, for example with Ctrl+C. The lock file names it.
fn remove_leftover(lock: &mut File) -> Result<()> {
    let mut text = String::new();
    lock.read_to_string(&mut text)?;
    let folder = Path::new(&text);
    let ours = folder.parent() == Some(&std::env::temp_dir())
        && folder
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(FOLDER));
    if ours && folder.try_exists()? {
        fs::remove_dir_all(folder)
            .with_context(|| format!("failed to remove {}", folder.display()))?;
    }
    Ok(())
}

fn record(lock: &mut File, folder: &Path) -> Result<()> {
    lock.set_len(0)?;
    lock.rewind()?;
    Ok(lock.write_all(folder.to_string_lossy().as_bytes())?)
}

fn cargo() -> String {
    // `cargo run` names the program that it is itself.
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

/// Returns the name that Cargo has for the system it runs on.
pub(crate) fn host() -> Result<String> {
    let cargo = cargo();
    let out = command::at(None, &cargo)
        .args(["version", "--verbose"])
        .output()
        .with_context(|| format!("failed to start {cargo}"))?;
    let text = String::from_utf8(out.stdout)?;
    let host = text.lines().find_map(|line| line.strip_prefix("host: "));
    Ok(host
        .with_context(|| format!("`{cargo} version --verbose` names no host"))?
        .to_owned())
}

/// Returns the target branch that the ledger names.
fn recorded_target(ledger: Option<&Connection>) -> Result<Option<String>> {
    const TABLE: &str = "SELECT count(*) FROM sqlite_master WHERE name = 'settings'";
    const CHOSEN: &str = "SELECT max(value) FROM settings WHERE key = 'target_branch'";
    let Some(ledger) = ledger else {
        return Ok(None);
    };
    if ledger.query_row(TABLE, [], |row| row.get::<_, i64>(0))? == 0 {
        return Ok(None);
    }
    Ok(ledger.query_row(CHOSEN, [], |row| row.get(0))?)
}

/// Chooses the branch to build. A ledger that names none means `main`, as in workctl.
///
/// Without a ledger, `main` would be a guess. It can hold an older workctl than the target.
fn choose_target(
    recorded: Option<&str>,
    named: Option<String>,
    has_ledger: bool,
) -> Result<String> {
    match (recorded, named) {
        (Some(target), Some(named)) if named != target => bail!(
            "the target branch of this clone is `{target}`, not `{named}`; nothing was replaced"
        ),
        (Some(target), _) => Ok(target.to_owned()),
        (None, Some(named)) => Ok(named),
        (None, None) if has_ledger => Ok("main".to_owned()),
        (None, None) => {
            bail!("this clone has no ledger that names the target branch. Name it: {FIRST_RUN}")
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command::at(Some(dir), "git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}
