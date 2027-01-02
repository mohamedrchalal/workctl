//! The directory that the installer made, and the only code that replaces binaries in it.
//!
//! A swap can be interrupted after every step. The steps are chosen so that the files alone tell
//! what happened, and [`Install::repair`] finishes or undoes it. They do not tell what the swap was
//! for, so `update.json` has a [`Change`] from before the first step until everything is done.

use std::cell::Cell;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::program::Budget;
use super::release::{Version, sha256_of};
use crate::fixture::{FaultPoint, fault};

pub const CURRENT: &str = "workctl";
pub const PREVIOUS: &str = "workctl-previous";
/// The copy that was `workctl-previous` until a swap began. Only there while one is open.
const OLDER: &str = "workctl-older";
/// Start of the name of a copy that could not be deleted because it is running.
const RUNNING: &str = "workctl-old-";
const INCOMING: &str = "workctl-new-";
const SETTINGS_FILE: &str = "update.json";

/// A repair takes three steps at most: every one removes a file or puts one in its final place.
const MOST_REPAIR_STEPS: usize = 4;
/// Longer than any `--check` can take. Those work without the lock, so their files need this time.
const ABANDONED: Duration = Duration::from_secs(60 * 60);
/// `--check` holds the lock for a moment only, and nobody should fail because of that.
const LOCK_WAIT: Duration = Duration::from_secs(1);
/// How long one step waits for a file that another program has open.
const IN_USE_WAIT: Duration = Duration::from_secs(1);
/// How long all steps of a command may wait for such files. An automatic update can begin a swap
/// just before its limit, and has ten seconds left then.
const IN_USE_TOTAL: Duration = Duration::from_secs(3);

/// Contents of `update.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Update without being asked, at most once a day.
    pub auto: bool,
    /// Version to stay on.
    pub pin: Option<String>,
    /// When the last automatic check started.
    pub checked_at: i64,
    /// The change that is under way, or was interrupted. Earlier versions neither write nor keep it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
}

/// What a swap is for.
// @spec WCTL-UPD-003, WCTL-UPD-006
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub action: Action,
    /// The version to install.
    pub version: String,
    /// SHA-256 of its binary. `workctl` has this content if the new binary is in place, and only
    /// then, because [`Install::swap`] refuses to replace a binary with itself.
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// `update`, or an automatic update.
    Update,
    /// `update --to`.
    To,
    /// `update --rollback`.
    Rollback,
}

impl Action {
    /// Whether `workctl` stays on the version that this installs.
    pub const fn pins(self) -> bool {
        matches!(self, Self::To | Self::Rollback)
    }
}

#[derive(Debug)]
pub struct Install {
    dir: PathBuf,
    /// Whether a running program can be replaced in one step. Windows can only rename it. This is
    /// a field so that the tests cover both ways on every system.
    replaces_running: bool,
    /// What is left of [`IN_USE_TOTAL`].
    patience: Cell<Duration>,
}

/// The steps of a swap, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapStep {
    PreviousAside,
    CurrentKept,
    Installed,
}

const SWAP: [SwapStep; 3] = [
    SwapStep::PreviousAside,
    SwapStep::CurrentKept,
    SwapStep::Installed,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepairStep {
    Rename(&'static str, &'static str),
    Remove(&'static str),
}

/// What [`Install::repair`] did.
#[derive(Debug, PartialEq, Eq)]
pub struct Repair {
    /// The interrupted swap was undone, so `workctl` is the version from before it.
    pub undone: bool,
    /// The swap was finished, and it had put back the copy that was `workctl-previous` before it.
    /// A rollback does that, and so does an update to a version that was rolled back earlier.
    pub went_back: bool,
    steps: Vec<RepairStep>,
}

impl std::fmt::Display for Repair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let outcome = if self.undone { "undone" } else { "finished" };
        write!(f, "An interrupted update was {outcome}: ")?;
        for (index, step) in self.steps.iter().enumerate() {
            if index > 0 {
                f.write_str(", then ")?;
            }
            match step {
                RepairStep::Rename(from, to) => write!(f, "{from} became {to}")?,
                RepairStep::Remove(name) => write!(f, "{name} was removed")?,
            }
        }
        Ok(())
    }
}

/// Chooses the next step. `found` says whether `workctl`, `workctl-previous` and `workctl-older`
/// exist. `same` says whether the first two have the same content, which means that the new binary
/// is not in place.
///
/// The step after it is chosen from what the first one leaves, so a repair can be interrupted too.
// @spec WCTL-UPD-006
const fn next_step(found: (bool, bool, bool), same: bool) -> Option<RepairStep> {
    match found {
        (true, true, _) if same => Some(RepairStep::Remove(PREVIOUS)),
        (true, true, true) => Some(RepairStep::Remove(OLDER)),
        (true, false, true) => Some(RepairStep::Rename(OLDER, PREVIOUS)),
        (false, true, _) => Some(RepairStep::Rename(PREVIOUS, CURRENT)),
        // No swap leaves this, but it is the only copy there is.
        (false, false, true) => Some(RepairStep::Rename(OLDER, CURRENT)),
        (true, _, false) | (false, false, false) => None,
    }
}

impl Install {
    /// Returns `None` for a copy that the installer did not make.
    pub fn find() -> Result<Option<Self>> {
        let exe = std::env::current_exe().context("the path of this program is unknown")?;
        // A link to the program can be anywhere. On Windows, resolving adds a `\\?\` prefix.
        let exe = if cfg!(windows) {
            exe
        } else {
            fs::canonicalize(exe)?
        };
        let dir = exe.parent().context("this program has no directory")?;
        Ok(dir.join(SETTINGS_FILE).exists().then(|| Self {
            dir: dir.to_path_buf(),
            replaces_running: !cfg!(windows),
            patience: Cell::new(IN_USE_TOTAL),
        }))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of a binary.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// Where a new binary is prepared. Only for the holder of the lock.
    // @spec WCTL-UPD-009
    pub fn incoming(&self) -> PathBuf {
        self.file(&format!("{INCOMING}{}", std::process::id()))
    }

    /// Path of a temporary file that no other process uses.
    // @spec WCTL-UPD-009
    pub fn temporary(&self, kind: &str) -> PathBuf {
        self.dir
            .join(format!("update-{}.{kind}", std::process::id()))
    }

    // @spec WCTL-UPD-010
    pub fn settings(&self) -> Result<Settings> {
        let path = self.dir.join(SETTINGS_FILE);
        let problem = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(settings) => return Ok(settings),
                Err(error) => format!("is damaged: {error}"),
            },
            Err(error) => format!("cannot be read: {error}"),
        };
        bail!(
            "{} {problem}. Correct it, for example by replacing its content with `{{}}`, or delete {} and run the installer again",
            path.display(),
            self.file(CURRENT).display()
        )
    }

    /// Replaces `update.json` in one step, so that an interruption leaves the old or the new one.
    pub fn save(&self, settings: &Settings) -> Result<()> {
        let path = self.dir.join(SETTINGS_FILE);
        let temp = self.temporary("json");
        let text = serde_json::to_string_pretty(settings)?;
        let write = || {
            let mut file = File::create(&temp)?;
            file.write_all(text.as_bytes())?;
            // Without this, a power failure can leave the new name with nothing in it.
            file.sync_all()?;
            drop(file);
            self.when_free(|| fs::rename(&temp, &path))
        };
        write().with_context(|| format!("failed to write {}", path.display()))
    }

    /// Whether a binary is the one that `change` installs.
    pub fn is_result(&self, name: &str, change: &Change) -> Result<bool> {
        let path = self.file(name);
        let found = path.try_exists().map_err(anyhow::Error::from);
        found
            .and_then(|there| Ok(there && sha256_of(&path)? == change.sha256))
            .with_context(|| format!("failed to read {}", path.display()))
    }

    /// One update at a time. Returns `None` while another one runs. The operating system releases
    /// the lock if the process dies.
    pub fn lock(&self) -> Result<Option<File>> {
        let path = self.dir.join("update.lock");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => {
                    return Err(error).context("failed to lock update.lock");
                }
            }
        }
    }

    /// Puts `incoming`, which is `version`, in place and keeps the current binary as
    /// `workctl-previous`. If a step fails, everything is put back.
    ///
    /// The caller holds the lock and has called [`Install::repair`], so no other swap is open.
    /// `settings` are those in `update.json`. The change stays on record there until the caller saves
    /// them again.
    // @spec WCTL-UPD-002, WCTL-UPD-005, WCTL-UPD-008
    pub fn swap(
        &self,
        incoming: &Path,
        budget: Budget,
        settings: &Settings,
        action: Action,
        version: Version,
    ) -> Result<()> {
        // A swap that has begun is never stopped, so it must not begin too late.
        budget.check().context("nothing was changed")?;
        // The repair tells an open swap by two copies with the same content.
        ensure!(
            !same(incoming, &self.file(CURRENT))?,
            "nothing was changed, because the installed copy is the same file"
        );
        let change = Change {
            action,
            version: version.to_string(),
            sha256: sha256_of(incoming).context("nothing was changed")?,
        };
        self.save(&Settings {
            change: Some(change),
            ..settings.clone()
        })
        .context("nothing was changed")?;
        fault(FaultPoint::UpdateChangeRecorded);
        let result = self.replace(incoming);
        if result.is_err() && matches!(self.needed(), Ok(None)) {
            // Everything was put back. If this fails too, the next action finds that out by itself.
            let _ = self.save(settings);
        }
        result
    }

    /// Takes the steps of a swap, and undoes them if one fails.
    // @spec WCTL-UPD-005
    fn replace(&self, incoming: &Path) -> Result<()> {
        for step in SWAP {
            let Err(error) = self.advance(step, incoming) else {
                continue;
            };
            // What a failed step leaves looks like an interrupted swap and is undone the same way.
            return match self.repair() {
                Ok(_) => Err(error).context("nothing was changed"),
                Err(why) => Err(error).with_context(|| {
                    format!(
                        "the update stopped halfway and could not be undone ({why:#}); run `{} update --check` to repair it",
                        if self.file(CURRENT).exists() { CURRENT } else { PREVIOUS }
                    )
                }),
            };
        }
        // The new binary is in place. What cannot be deleted now is deleted by the next repair.
        let _ = self.discard(OLDER);
        fault(FaultPoint::UpdateSwapped);
        Ok(())
    }

    /// Takes one step of a swap. Later ones rely on the earlier ones.
    fn advance(&self, step: SwapStep, incoming: &Path) -> Result<()> {
        let (current, previous) = (self.file(CURRENT), self.file(PREVIOUS));
        match step {
            SwapStep::PreviousAside => {
                if previous.try_exists()? {
                    self.when_free(|| fs::rename(&previous, self.file(OLDER)))
                        .context("failed to set the previous version aside")?;
                }
                fault(FaultPoint::UpdatePreviousAside);
            }
            SwapStep::CurrentKept => {
                self.when_free(|| {
                    if self.replaces_running {
                        fs::hard_link(&current, &previous)
                    } else {
                        fs::rename(&current, &previous)
                    }
                })
                .context("failed to set the current version aside")?;
                fault(FaultPoint::UpdateCurrentKept);
            }
            SwapStep::Installed => {
                self.when_free(|| fs::rename(incoming, &current))
                    .context("failed to install the new version")?;
                fault(FaultPoint::UpdateInstalled);
            }
        }
        Ok(())
    }

    /// Finishes or undoes a swap that was interrupted, so that `workctl` exists and
    /// `workctl-previous` is the copy that ran before it. Returns `None` if there was nothing to do.
    ///
    /// The caller holds the lock: an update that is under way looks like an interrupted one.
    // @spec WCTL-UPD-006
    pub fn repair(&self) -> Result<Option<Repair>> {
        let mut steps = Vec::new();
        let mut went_back = false;
        while let Some(step) = self.needed()? {
            if steps.len() == MOST_REPAIR_STEPS {
                bail!(
                    "the binaries in {} do not stay where they are put",
                    self.dir.display()
                );
            }
            if steps.is_empty() && step == RepairStep::Remove(OLDER) {
                // The last moment to compare them.
                went_back = same(&self.file(CURRENT), &self.file(OLDER))?;
            }
            self.mend(step)
                .context("failed to repair an interrupted update")?;
            steps.push(step);
        }
        Ok(steps.first().copied().map(|first| Repair {
            undone: first != RepairStep::Remove(OLDER),
            went_back,
            steps,
        }))
    }

    /// Looks at the files and returns the next step of a repair.
    fn needed(&self) -> Result<Option<RepairStep>> {
        let exists = |name| {
            let path = self.file(name);
            path.try_exists()
                .with_context(|| format!("failed to look for {}", path.display()))
        };
        let (current, previous) = (exists(CURRENT)?, exists(PREVIOUS)?);
        let same = current && previous && same(&self.file(CURRENT), &self.file(PREVIOUS))?;
        Ok(next_step((current, previous, exists(OLDER)?), same))
    }

    fn mend(&self, step: RepairStep) -> Result<()> {
        match step {
            RepairStep::Rename(from, to) => {
                self.when_free(|| fs::rename(self.file(from), self.file(to)))
                    .with_context(|| format!("failed to rename {from} to {to}"))?;
            }
            RepairStep::Remove(name) => self.discard(name)?,
        }
        fault(FaultPoint::UpdateRepairStep);
        Ok(())
    }

    /// Removes a binary. Windows does not delete one that is running, such as a dashboard, but it
    /// can be renamed. That frees the name for the next swap, and [`Install::sweep`] deletes the
    /// file once the program has ended.
    fn discard(&self, name: &str) -> Result<()> {
        let path = self.file(name);
        let error = match self.when_free(|| fs::remove_file(&path)) {
            Err(error) if error.kind() != ErrorKind::NotFound => error,
            _ => return Ok(()),
        };
        if cfg!(windows) {
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let aside = format!("{RUNNING}{time}-{}", std::process::id());
            if self
                .when_free(|| fs::rename(&path, self.file(&aside)))
                .is_ok()
            {
                return Ok(());
            }
        }
        Err(error).with_context(|| format!("failed to remove {}", path.display()))
    }

    /// Repeats `attempt` for up to [`IN_USE_WAIT`] while Windows refuses it because another program
    /// has the file open. Virus scans and programs that have just ended do that for a moment. No
    /// other failure is repeated.
    // @spec WCTL-UPD-013
    fn when_free<T>(&self, mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let (started, limit) = (Instant::now(), IN_USE_WAIT.min(self.patience.get()));
        let result = loop {
            let result = attempt();
            let in_use = cfg!(windows)
                && matches!(&result, Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION));
            let left = limit.saturating_sub(started.elapsed());
            if !in_use || left.is_zero() {
                break result;
            }
            std::thread::sleep(left.min(Duration::from_millis(50)));
        };
        let left = self.patience.get().saturating_sub(started.elapsed());
        self.patience.set(left);
        result
    }

    /// Deletes what earlier updates left behind: binaries that were running and files of processes
    /// that died. The caller holds the lock.
    // @spec WCTL-UPD-009
    pub fn sweep(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Only the holder of the lock writes these, and that is this process now.
            let ended = name.starts_with(RUNNING) || name.starts_with(INCOMING);
            if ended || (is_temporary(&name) && is_abandoned(&entry)) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Whether two binaries have the same content.
fn same(one: &Path, other: &Path) -> Result<bool> {
    let read =
        |path: &Path| fs::read(path).with_context(|| format!("failed to read {}", path.display()));
    // Two versions rarely have the same size, so the content is seldom needed.
    Ok(fs::metadata(one)?.len() == fs::metadata(other)?.len() && read(one)? == read(other)?)
}

/// Recognizes the names that [`Install::temporary`] makes.
fn is_temporary(name: &str) -> bool {
    name.strip_prefix("update-")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(id, _)| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_abandoned(entry: &fs::DirEntry) -> bool {
    entry
        .metadata()
        .and_then(|found| found.modified())
        .is_ok_and(|time| time.elapsed().is_ok_and(|age| age > ABANDONED))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An install directory whose binaries are short texts.
    struct Lab {
        install: Install,
        incoming: PathBuf,
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.install.dir);
        }
    }

    impl Lab {
        /// `workctl` is version `now`, `incoming` is `new`, and `workctl-previous` is `before`
        /// unless this is the first update.
        fn new(replaces_running: bool, later: bool) -> Result<Self> {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            Self::at_stamp(replaces_running, later, stamp)
        }

        fn at_stamp(replaces_running: bool, later: bool, stamp: u128) -> Result<Self> {
            // The clock can give parallel tests the very same time.
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let slot = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(
                "workctl-swap-{replaces_running}-{later}-{}-{stamp}-{slot}",
                std::process::id()
            );
            let dir = std::env::temp_dir().join(name);
            fs::create_dir(&dir)?;
            let install = Install {
                dir,
                replaces_running,
                patience: Cell::new(IN_USE_TOTAL),
            };
            let incoming = install.incoming();
            let lab = Self { install, incoming };
            fs::write(lab.install.file(CURRENT), "now")?;
            // As long as `now`, so that only the content tells them apart.
            fs::write(&lab.incoming, "new")?;
            if later {
                fs::write(lab.install.file(PREVIOUS), "before")?;
            }
            Ok(lab)
        }

        fn content(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.install.file(name)).ok()
        }

        fn binaries(&self) -> [Option<String>; 3] {
            [CURRENT, PREVIOUS, OLDER].map(|name| self.content(name))
        }
    }

    // @spec WCTL-UPD-005, WCTL-UPD-006
    #[test]
    fn simultaneous_swaps_at_the_same_clock_tick_keep_separate_files() -> Result<()> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let first = Lab::at_stamp(true, false, stamp)?;
        let second = Lab::at_stamp(true, false, stamp)?;
        assert_ne!(first.install.dir, second.install.dir);
        fs::write(&first.incoming, "first")?;
        drop(second);
        assert_eq!(fs::read_to_string(&first.incoming)?, "first");
        Ok(())
    }

    // @spec WCTL-UPD-005, WCTL-UPD-006
    #[test]
    fn a_swap_stopped_after_any_step_is_repaired_even_if_the_repair_is_stopped() -> Result<()> {
        for replaces_running in [true, false] {
            for later in [false, true] {
                for (stop, repair_stop) in
                    (0..=SWAP.len()).flat_map(|s| (0..3).map(move |r| (s, r)))
                {
                    let lab = Lab::new(replaces_running, later)?;
                    let case = format!(
                        "replaces_running {replaces_running}, later {later}, stop {stop}, repair stop {repair_stop}"
                    );
                    for step in &SWAP[..stop] {
                        lab.install.advance(*step, &lab.incoming)?;
                    }
                    // Whatever is left can start the repair.
                    let found = lab.binaries();
                    assert!(found.contains(&Some("now".to_owned())), "{case}: {found:?}");

                    let needed = lab.install.needed()?.is_some();
                    for _ in 0..repair_stop {
                        if let Some(step) = lab.install.needed()? {
                            lab.install.mend(step)?;
                        }
                    }
                    let repair = lab.install.repair()?;
                    let before = later.then_some("before");
                    let expected = if stop == SWAP.len() {
                        [Some("new"), Some("now"), None]
                    } else {
                        [Some("now"), before, None]
                    };
                    assert_eq!(
                        lab.binaries(),
                        expected.map(|text| text.map(str::to_owned)),
                        "{case}"
                    );
                    if repair_stop == 0 {
                        assert_eq!(repair.is_some(), needed, "{case}");
                        let undone = repair.is_some_and(|repair| repair.undone);
                        assert_eq!(undone, needed && stop < SWAP.len(), "{case}");
                    }
                    assert_eq!(lab.install.repair()?, None, "{case}");
                }
            }
        }
        Ok(())
    }

    // @spec WCTL-UPD-002, WCTL-UPD-005
    #[test]
    fn a_swap_that_fails_puts_everything_back() -> Result<()> {
        for replaces_running in [true, false] {
            for later in [false, true] {
                let lab = Lab::new(replaces_running, later)?;
                let before = lab.binaries();
                let refused = |result: Result<()>| {
                    let error = result.err().map(|error| format!("{error:#}"));
                    let error = error.unwrap_or_default();
                    assert!(error.contains("nothing was changed"), "{error}");
                    assert_eq!(lab.binaries(), before);
                };
                let unlimited = Budget::UNLIMITED;
                let settings = Settings {
                    pin: Some("1.2.3".to_owned()),
                    ..Settings::default()
                };
                lab.install.save(&settings)?;
                let version = "9.9.9".parse().map_err(anyhow::Error::msg::<String>)?;
                let swap = |incoming: &Path, budget| {
                    let action = Action::Rollback;
                    lab.install
                        .swap(incoming, budget, &settings, action, version)
                };
                refused(swap(&lab.install.file(CURRENT), unlimited));
                // The time for an automatic update is over.
                refused(swap(&lab.incoming, Budget::of(Duration::ZERO)));
                // Only the last step notices that there is nothing to install.
                refused(lab.install.replace(&lab.install.dir.join("missing")));
                // A folder with the name of the older copy stops the first step. The repair moves it
                // away, which only works on Windows. Then no record may be left either.
                if later && cfg!(windows) {
                    fs::create_dir(lab.install.file(OLDER))?;
                    refused(swap(&lab.incoming, unlimited));
                }
                assert_eq!(lab.install.settings()?, settings);

                swap(&lab.incoming, unlimited)?;
                let expected = [Some("new".to_owned()), Some("now".to_owned()), None];
                assert_eq!(lab.binaries(), expected);
                // It stays on record until the caller has said so.
                let change = lab.install.settings()?.change.context("a record")?;
                assert!(lab.install.is_result(CURRENT, &change)?);
                assert!(!lab.install.is_result(PREVIOUS, &change)?);
                assert!(!lab.install.is_result(OLDER, &change)?);
            }
        }
        Ok(())
    }

    /// Opens a file like a virus scan does that lets nobody rename or delete it.
    #[cfg(windows)]
    fn hold(path: &Path) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let mut options = OpenOptions::new();
        options.read(true).share_mode(FILE_SHARE_READ).open(path)
    }

    // @spec WCTL-UPD-013
    #[cfg(windows)]
    #[test]
    fn a_step_goes_on_once_the_file_is_free() -> Result<()> {
        let lab = Lab::new(false, true)?;
        let (from, to) = (lab.install.file(PREVIOUS), lab.install.file(OLDER));
        let mut held = Some(hold(&from)?);
        let mut tries = 0;
        lab.install.when_free(|| {
            tries += 1;
            let result = fs::rename(&from, &to);
            // The other program is done right after the first try.
            held.take();
            result
        })?;
        assert!(tries > 1);

        // Any other failure counts at once.
        let mut tries = 0;
        let result = lab.install.when_free(|| {
            tries += 1;
            fs::remove_file(&from)
        });
        assert!(result.is_err_and(|error| error.kind() == ErrorKind::NotFound));
        assert_eq!(tries, 1);

        // Both ways to get rid of a copy wait. The second one is for a copy that is running.
        let _held = hold(&to)?;
        let started = Instant::now();
        assert!(lab.install.discard(OLDER).is_err());
        assert!(started.elapsed() >= IN_USE_WAIT * 2);

        // Without any time left, a step is still tried once.
        lab.install.patience.set(Duration::ZERO);
        let mut tries = 0;
        let result = lab.install.when_free(|| {
            tries += 1;
            fs::remove_file(&to)
        });
        assert!(result.is_err());
        assert_eq!(tries, 1);
        Ok(())
    }

    // @spec WCTL-UPD-005, WCTL-UPD-013
    #[cfg(windows)]
    #[test]
    fn a_swap_waits_for_a_file_in_use_but_not_for_long() -> Result<()> {
        let settings = Settings::default();
        let version = "9.9.9".parse().map_err(anyhow::Error::msg::<String>)?;
        for name in [CURRENT, PREVIOUS] {
            let lab = Lab::new(false, true)?;
            let before = lab.binaries();
            let swap = || {
                let (action, budget) = (Action::Rollback, Budget::UNLIMITED);
                lab.install
                    .swap(&lab.incoming, budget, &settings, action, version)
            };
            let held = hold(&lab.install.file(name))?;
            // Every swap uses a second, so the fourth one has no time left.
            for swaps in 1.. {
                assert!(swaps <= 4, "{name}");
                let left = lab.install.patience.get();
                let started = Instant::now();
                let error = swap().err().map(|error| format!("{error:#}"));
                let error = error.unwrap_or_default();
                assert!(error.contains("nothing was changed"), "{name}: {error}");
                assert!(error.contains("os error 32"), "{name}: {error}");
                assert_eq!(lab.binaries(), before, "{name}");
                assert!(started.elapsed() >= left.min(IN_USE_WAIT), "{name}");
                if left.is_zero() {
                    break;
                }
            }
            drop(held);
            lab.install.patience.set(IN_USE_TOTAL);
            swap()?;
            let expected = [Some("new".to_owned()), Some("now".to_owned()), None];
            assert_eq!(lab.binaries(), expected, "{name}");
        }
        Ok(())
    }

    // @spec WCTL-UPD-006
    #[test]
    fn a_repair_says_whether_the_swap_put_the_previous_version_back() -> Result<()> {
        for previous in ["new", "before"] {
            let lab = Lab::new(true, false)?;
            fs::write(lab.install.file(PREVIOUS), previous)?;
            for step in SWAP {
                lab.install.advance(step, &lab.incoming)?;
            }
            let repair = lab.install.repair()?.context("a repair")?;
            assert!(!repair.undone);
            assert_eq!(repair.went_back, previous == "new");
        }
        Ok(())
    }

    // @spec WCTL-UPD-006
    #[test]
    fn the_last_copy_is_used_whatever_its_name() -> Result<()> {
        let lab = Lab::new(true, false)?;
        fs::rename(lab.install.file(CURRENT), lab.install.file(OLDER))?;
        assert!(lab.install.repair()?.is_some_and(|repair| repair.undone));
        assert_eq!(lab.binaries(), [Some("now".to_owned()), None, None]);
        fs::remove_file(lab.install.file(CURRENT))?;
        assert_eq!(lab.install.repair()?, None);
        Ok(())
    }

    // @spec WCTL-UPD-009
    #[test]
    fn only_files_of_ended_processes_are_swept() -> Result<()> {
        let lab = Lab::new(true, true)?;
        let dir = &lab.install.dir;
        let write = |name: &str, old: bool| -> Result<()> {
            let file = File::create(dir.join(name))?;
            if old {
                file.set_modified(SystemTime::now() - ABANDONED * 2)?;
            }
            Ok(())
        };
        write("update-1.sums", true)?;
        write("update-1.out", false)?;
        write("update-notes.txt", true)?;
        write("update.json", true)?;
        write("workctl-old-1-1", false)?;
        lab.install.sweep();
        let mut left = fs::read_dir(dir)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>>>()?;
        left.sort();
        let binary = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let mut expected = [
            "update-1.out".to_owned(),
            "update-notes.txt".to_owned(),
            "update.json".to_owned(),
            binary(PREVIOUS),
            binary(CURRENT),
        ];
        expected.sort();
        assert_eq!(left, expected);
        Ok(())
    }
}
