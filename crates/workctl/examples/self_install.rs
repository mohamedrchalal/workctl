//! Builds workctl from the tip of the target branch and installs it as the copy that coordinates
//! the work on this repository, `<git common dir>/bin/workctl`. `scripts/workctl` starts that copy.
//!
//! Run `cargo run --locked --example self_install` in any checkout of the repository. Everything
//! that can fail happens before the installed copy is touched. The build takes place in a temporary
//! folder that no worktree list knows, so nobody's checkout or branch matters.

use std::env::consts::EXE_SUFFIX;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::backup::Progress;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

#[path = "../tests/support/command.rs"]
pub(crate) mod command;
#[path = "../tests/support/folder.rs"]
pub(crate) mod folder;

/// Start of the name of the folder that holds the source and the build.
const FOLDER: &str = "workctl-self-install";
/// Start of the names of files next to the copies that are of no use after a run.
const SPARE: &str = "workctl-spare-";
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

// @spec WCTL-SELF-001
pub fn main() -> Result<()> {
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
    let branch = target_branch(ledger.as_ref())?;
    let tip = format!("refs/heads/{branch}^{{commit}}");
    let commit = git(&repo.root, &["rev-parse", "--verify", "--quiet", &tip])
        .with_context(|| format!("there is no local branch `{branch}` to build"))?;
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
    result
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

        // `cargo run` names the program that it is itself.
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let target = folder.join("target");
        let status = command::at(Some(&source), &cargo)
            // It would add a level to the place of the result.
            .env_remove("CARGO_BUILD_TARGET")
            .args(["build", "--release", "--locked", "--bin", "workctl"])
            .arg("--target-dir")
            .arg(&target)
            .status()
            .with_context(|| format!("failed to start {cargo}"))?;
        ensure!(
            status.success(),
            "the build of {commit} failed; the installed copy is unchanged"
        );
        Built::check(target.join("release").join(format!("workctl{EXE_SUFFIX}")))
    }

    fn install(&self, built: &Built, ledger: Option<&Connection>, commit: &str) -> Result<()> {
        if let Some(ledger) = ledger {
            self.protect(ledger, built, commit)?;
        }
        let bin = self.common.join("bin");
        fs::create_dir_all(&bin)?;
        sweep(&bin);
        let replaced = replace(&bin, &built.program);
        sweep(&bin);
        let previous = replaced?;

        let current = bin.join(format!("workctl{EXE_SUFFIX}"));
        println!(
            "Installed workctl {} (ledger format {}) from {commit} as {}",
            built.version,
            built.ledger_format,
            current.display()
        );
        match previous {
            Some(path) => println!("The copy before it is {}", path.display()),
            None => println!("It is the first copy in this clone."),
        }
        if ledger.is_none() {
            println!("There is no ledger yet. `scripts/workctl init` creates it.");
        }
        self.refresh_hook(&current)
    }

    /// Refuses a program that could not read the ledger any more, and keeps a copy of a ledger that
    /// the program would change so that the installed copy could not.
    fn protect(&self, ledger: &Connection, built: &Built, commit: &str) -> Result<()> {
        let present: i64 = ledger.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let new = built.ledger_format;
        ensure!(
            new >= present,
            "{commit} writes ledger format {new}, but the ledger has format {present} already; the installed copy is unchanged"
        );
        if new > present {
            let short = commit.get(..12).unwrap_or(commit);
            let copy = self
                .common
                .join(format!("workctl-format-{present}-before-{short}.db"));
            // SQLite makes the copy, because the newest changes can be in another file (`-wal`).
            ledger
                .backup("main", &copy, None::<fn(Progress)>)
                .with_context(|| format!("failed to back up the ledger to {}", copy.display()))?;
            println!(
                "The new copy changes the ledger from format {present} to {new}. The ledger as it is now: {}",
                copy.display()
            );
        }
        Ok(())
    }

    /// Lets the new copy bring its commit hook up to date. Whether a clone has one is not decided
    /// here.
    fn refresh_hook(&self, current: &Path) -> Result<()> {
        let hooks = ["rev-parse", "--path-format=absolute", "--git-path", "hooks"];
        let hook = PathBuf::from(git(&self.root, &hooks)?).join("pre-commit");
        if !fs::read_to_string(hook).is_ok_and(|text| text.contains(HOOK_MARK)) {
            return Ok(());
        }
        let status = command::at(Some(&self.root), &current.to_string_lossy())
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
            .context("the new program does not start; the installed copy is unchanged")?;
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let (Some(version), Some(ledger_format), true) = (
            doc["version"].as_str(),
            doc["ledger_format"].as_i64(),
            out.status.success(),
        ) else {
            bail!(
                "the new program does not answer `version --json` ({}); the installed copy is unchanged\n{}",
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

/// Puts `program` in the place of `workctl` in one step, and returns where the copy before it is.
///
/// Windows does not replace a program that is running, unless its file has a second name. That name
/// is made first, which also keeps the old copy whatever happens after it.
fn replace(bin: &Path, program: &Path) -> Result<Option<PathBuf>> {
    let file = |name: &str| bin.join(format!("{name}{EXE_SUFFIX}"));
    let spare = |name: &str| file(&format!("{SPARE}{name}"));
    let (current, previous) = (file("workctl"), file("workctl-previous"));
    let (next, kept) = (spare("next"), spare("kept"));

    fs::copy(program, &next).with_context(|| format!("failed to write {}", next.display()))?;
    let is_first = !give_second_name(&current, &kept)?;
    fs::rename(&next, &current).with_context(|| {
        format!(
            "failed to replace {}, which is unchanged",
            current.display()
        )
    })?;
    if is_first {
        return Ok(None);
    }
    // The previous copy can be running too, for example as a dashboard.
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    give_second_name(&previous, &spare(&stamp.to_string()))
        .and_then(|_| Ok(fs::rename(&kept, &previous)?))
        .context("the new copy is installed, but the one before it could not be kept")?;
    Ok(Some(previous))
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

/// Returns the branch that the ledger names, or `main` as workctl does.
fn target_branch(ledger: Option<&Connection>) -> Result<String> {
    const TABLE: &str = "SELECT count(*) FROM sqlite_master WHERE name = 'settings'";
    const CHOSEN: &str = "SELECT max(value) FROM settings WHERE key = 'target_branch'";
    let mut chosen = None;
    if let Some(ledger) = ledger
        && ledger.query_row(TABLE, [], |row| row.get::<_, i64>(0))? > 0
    {
        chosen = ledger.query_row(CHOSEN, [], |row| row.get(0))?;
    }
    Ok(chosen.unwrap_or_else(|| "main".to_owned()))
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
