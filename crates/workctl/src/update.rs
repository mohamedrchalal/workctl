//! Updates for copies of workctl that the installer made.
//!
//! The installer puts the binary in a directory of its own, next to `update.json`. Without that
//! file nothing here runs, so a copy from Cargo or a package manager is never replaced.
//!
//! A new binary is used only after its SHA-256 matches the release's `SHA256SUMS` and it has
//! started and named the expected version. With a signing key, that list must also be signed. The
//! replaced binary stays as `workctl-previous`.
//!
//! `install.rs` replaces the binaries and repairs an interrupted swap, `release.rs` knows what a
//! release contains and who signed it, and `program.rs` runs other programs within a time limit.

mod install;
mod program;
mod release;

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use minisign_verify::PublicKey;
use serde_json::Value;

use crate::command;
use crate::db::{LEDGER_FORMAT, now_epoch_secs};
use crate::fixture::{FaultPoint, fault, update_limit};
use crate::output::{complain, say};
use install::{Action, CURRENT, Change, Install, PREVIOUS, Repair, Settings};
use program::Budget;
use release::{Offer, Source, Version, trusted_key};

const AUTOMATIC_INTERVAL_SECS: i64 = 24 * 60 * 60;
/// An automatic update ends within 30 seconds. It stops waiting for programs after this time. The
/// rest is for ending them, which takes up to [`program::STOP_LIMIT`], and for cleaning up.
const AUTOMATIC_LIMIT: Duration = Duration::from_secs(20);
/// Virus scanners can hold a new program for a while when it first starts.
const START_LIMIT: Duration = Duration::from_secs(30);

const DAMAGE_ONLY: &str = "The download was checked for damage only. This copy of workctl has no signing key, so it cannot tell who made the release";
const NOT_AUTOMATIC: &str = "this copy of workctl has no signing key, so it cannot tell who made a release and installs none by itself; run `workctl update` when you want one";

#[derive(Debug, clap::Args)]
#[group(id = "action", multiple = false)]
pub struct UpdateArgs {
    /// Report the installed and the latest version, and install nothing.
    #[arg(long, default_value_t = false)]
    check: bool,
    /// Install exactly this version and stay on it.
    #[arg(long, value_name = "VERSION")]
    to: Option<Version>,
    /// Go back to the binary that the last update replaced, and stay on it.
    #[arg(long, default_value_t = false)]
    rollback: bool,
    /// Stop staying on one version.
    #[arg(long, default_value_t = false)]
    unpin: bool,
    /// Turn automatic updates on or off. They are off until you turn them on, and need a copy that
    /// can check who signed a release.
    #[arg(long, value_name = "WHEN")]
    auto: Option<Switch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Switch {
    On,
    Off,
}

/// Runs `workctl update`.
// @spec WCTL-UPD-001, WCTL-UPD-002, WCTL-UPD-003, WCTL-UPD-006
pub fn run(args: &UpdateArgs) -> Result<()> {
    let install = Install::find()?.context(
        "this copy of workctl was not made by the installer, so it does not update itself; update it the way you installed it",
    )?;
    let lock = install.lock()?;
    ensure!(lock.is_some() || args.check, "another update is running");
    // Before anything that can fail: a missing `workctl` is worse than, say, a damaged setting.
    let repair = match &lock {
        Some(_) => tidy(&install)?,
        None => None,
    };
    if let Some(repair) = &repair {
        say!("{repair}")?;
    }
    let mut settings = install.settings()?;
    let source = Source {
        install: &install,
        budget: Budget::UNLIMITED,
    };
    let interrupted = match &lock {
        Some(_) => settle(source, &mut settings)?,
        None => None,
    };
    if let Some(interrupted) = &interrupted {
        say!("{interrupted}")?;
        if interrupted.is_wanted() || args.rollback {
            // Its pin counts from now on. The record stays for a command that answers it. A rollback
            // needs it until it has said how it ended, or else a repeated one goes too far.
            install.save(&settings)?;
        } else {
            close(&install, &mut settings)?;
        }
    }
    if args.check {
        // Only the repair needs the lock, and another update should not have to wait.
        drop(lock);
        return check(source, &settings);
    }
    if let Some(switch) = args.auto {
        return set_automatic(&install, settings, switch);
    }
    if args.unpin {
        return unpin(&install, settings);
    }
    if args.rollback {
        if interrupted.as_ref().is_some_and(Interrupted::rolled_back) {
            // This is the same rollback again, and it has just been reported.
            return close(&install, &mut settings);
        }
        ensure_one_step(source, &mut settings, repair.as_ref(), interrupted.as_ref())?;
        return roll_back(source, settings);
    }
    if let Some(wanted) = args.to {
        return install_version(source, settings, wanted);
    }
    install_latest(source, settings)
}

/// Repairs an interrupted update and removes what earlier ones left. Needs the lock.
fn tidy(install: &Install) -> Result<Option<Repair>> {
    let repair = install.repair()?;
    install.sweep();
    Ok(repair)
}

/// A change that an earlier process did not bring to its end.
#[derive(Debug, PartialEq, Eq)]
struct Interrupted {
    change: Change,
    /// Whether its binary is in place, so that only the end of the command was missing.
    installed: bool,
    /// The version that `workctl` is now.
    now: String,
}

impl Interrupted {
    fn rolled_back(&self) -> bool {
        self.installed && self.change.action == Action::Rollback
    }

    /// Whether a person chose the version. That person can still repeat the command, so only what
    /// answers it may take the change off the record: the same command, another version, or
    /// `--unpin`. Agents share a copy, and one of them may only look or have automatic updates.
    const fn is_wanted(&self) -> bool {
        self.change.action.pins()
    }
}

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (version, now) = (&self.change.version, &self.now);
        let what = match self.change.action {
            // Nobody may have run a command for this one.
            Action::Update => "update".to_owned(),
            Action::To => format!("`workctl update --to {version}`"),
            Action::Rollback => "`workctl update --rollback`".to_owned(),
        };
        if !self.installed {
            return write!(
                f,
                "The interrupted {what} has not installed workctl {version}. `workctl` is {now}"
            );
        }
        write!(f, "The interrupted {what} is finished: `workctl` is {now}")?;
        if self.change.action.pins() {
            f.write_str(", and stays there until `workctl update --unpin`")?;
        }
        Ok(())
    }
}

/// Looks up how an interrupted change ended. If its binary is in place, its pin counts. The caller
/// saves the settings, and has called [`tidy`], which leaves the old or the new binary.
// @spec WCTL-UPD-003, WCTL-UPD-006
fn settle(source: Source<'_>, settings: &mut Settings) -> Result<Option<Interrupted>> {
    let Some(change) = settings.change.clone() else {
        return Ok(None);
    };
    let installed = source.install.is_result(CURRENT, &change)?;
    if installed && change.action.pins() {
        settings.pin = Some(change.version.clone());
    }
    let now = if installed {
        change.version.clone()
    } else {
        state(source)
    };
    Ok(Some(Interrupted {
        change,
        installed,
        now,
    }))
}

/// Names the version that `workctl` is now.
fn state(source: Source<'_>) -> String {
    version_of(source, &source.install.file(CURRENT)).map_or_else(
        |_| "a version that does not start".to_owned(),
        |version| version.to_string(),
    )
}

/// Says how a change ended and then takes it off the record.
///
/// The order matters for a rollback. Without the record, the next `--rollback` is a new one that
/// takes one more step, so nobody may have a reason to repeat this one.
// @spec WCTL-UPD-003, WCTL-UPD-006
fn conclude(install: &Install, settings: &mut Settings, message: &str) -> Result<()> {
    say!("{message}")?;
    close(install, settings)
}

/// Saves the settings without a change on record.
fn close(install: &Install, settings: &mut Settings) -> Result<()> {
    settings.change = None;
    install.save(settings)?;
    fault(FaultPoint::UpdateChangeClosed);
    Ok(())
}

fn check(source: Source<'_>, settings: &Settings) -> Result<()> {
    let key = trusted_key()?;
    let installed = version_of(source, &source.install.file(CURRENT));
    let offer = source.look_up(None)?;
    match installed {
        Ok(version) => say!("installed  {version}")?,
        Err(error) => say!("installed  a version that does not start: {error:#}")?,
    }
    say!("latest     {}", offer.version)?;
    match key.as_ref().map(|key| source.verify(&offer, key)) {
        None => say!("signature  not checked, because this copy has no signing key")?,
        Some(Ok(())) => say!("signature  valid")?,
        Some(Err(error)) => say!("signature  refused: {error:#}")?,
    }
    say!("pinned     {}", settings.pin.as_deref().unwrap_or("no"))?;
    let automatic = match (settings.auto, &key) {
        (false, _) => "off",
        (true, Some(_)) => "on",
        (true, None) => "on, but idle, because this copy has no signing key",
    };
    say!("automatic  {automatic}")
}

// @spec WCTL-UPD-004, WCTL-UPD-012
fn set_automatic(install: &Install, mut settings: Settings, switch: Switch) -> Result<()> {
    settings.auto = switch == Switch::On;
    ensure!(
        !settings.auto || trusted_key()?.is_some(),
        "{NOT_AUTOMATIC}"
    );
    install.save(&settings)?;
    say!(
        "Automatic updates are {}",
        if settings.auto { "on" } else { "off" }
    )?;
    if let (true, Some(pin)) = (settings.auto, &settings.pin) {
        say!("They stay idle while workctl is pinned to {pin}")?;
    }
    Ok(())
}

// @spec WCTL-UPD-003
fn unpin(install: &Install, mut settings: Settings) -> Result<()> {
    settings.pin = None;
    close(install, &mut settings)?;
    say!("No longer pinned. Run `workctl update` to get the latest version")
}

/// Runs `workctl update` without an option.
fn install_latest(source: Source<'_>, mut settings: Settings) -> Result<()> {
    if let Some(pin) = &settings.pin {
        bail!("workctl is pinned to {pin}; run `workctl update --unpin` first");
    }
    let key = trusted_key()?;
    let offer = source.look_up(None)?;
    // Asked, because `workctl-previous` can run this too. One that does not start gets replaced.
    let installed = version_of(source, &source.install.file(CURRENT)).ok();
    if let Some(installed) = installed.filter(|installed| offer.version <= *installed) {
        return say!("workctl {installed} is up to date");
    }
    apply(source, &offer, key.as_ref(), &settings, Action::Update)?;
    if key.is_none() {
        say!("{DAMAGE_ONLY}")?;
    }
    let from = installed.map_or_else(String::new, |version| format!(" from {version}"));
    let message = format!(
        "Updated workctl{from} to {}. `workctl update --rollback` goes back",
        offer.version
    );
    conclude(source.install, &mut settings, &message)
}

/// Runs `workctl update --to`.
// @spec WCTL-UPD-003
fn install_version(source: Source<'_>, mut settings: Settings, wanted: Version) -> Result<()> {
    let key = trusted_key()?;
    let offer = source.look_up(Some(wanted))?;
    let message =
        format!("workctl is now {wanted}, and stays there until `workctl update --unpin`");
    if version_of(source, &source.install.file(CURRENT)).ok() == Some(wanted) {
        settings.pin = Some(wanted.to_string());
        return conclude(source.install, &mut settings, &message);
    }
    apply(source, &offer, key.as_ref(), &settings, Action::To)?;
    if key.is_none() {
        say!("{DAMAGE_ONLY}")?;
    }
    settings.pin = Some(wanted.to_string());
    conclude(source.install, &mut settings, &message)
}

/// Downloads, checks and installs one version. A failure leaves the current one in place.
/// The change stays on record until `settings` are saved again. If a person chose the version, this
/// says how its ledgers differ, before it is installed.
// @spec WCTL-UPD-001, WCTL-UPD-008, WCTL-UPD-011
fn apply(
    source: Source<'_>,
    offer: &Offer,
    key: Option<&PublicKey>,
    settings: &Settings,
    action: Action,
) -> Result<()> {
    let incoming = source.install.incoming();
    let prepare = || {
        if let Some(key) = key {
            source.verify(offer, key)?;
        }
        source.fetch(offer, &incoming)?;
        let started = version_of(source, &incoming).context("the new version does not start")?;
        ensure!(
            started == offer.version,
            "the binary for {} calls itself {started}",
            offer.version
        );
        if action == Action::To {
            announce_format(source, &incoming, offer.version)?;
        }
        Ok(())
    };
    let result = prepare().context("nothing was changed").and_then(|()| {
        let version = offer.version;
        source
            .install
            .swap(&incoming, source.budget, settings, action, version)
    });
    if result.is_err() {
        let _ = fs::remove_file(&incoming);
    }
    result
}

/// Starts a binary and returns the version it names.
fn version_of(source: Source<'_>, path: &Path) -> Result<Version> {
    let printed = ask(source, path, &["--version"])?;
    printed
        .strip_prefix("workctl ")
        .and_then(|version| version.parse().ok())
        .with_context(|| format!("it calls itself `{printed}`"))
}

fn ask(source: Source<'_>, path: &Path, args: &[&str]) -> Result<String> {
    let mut copy = command::at(Some(source.install.dir()), &path.to_string_lossy());
    copy.args(args);
    program::run(source.install, copy, START_LIMIT, source.budget)
}

/// Says what another binary means for the ledgers that this copy has written.
// @spec WCTL-UPD-007
fn announce_format(source: Source<'_>, path: &Path, version: Version) -> Result<()> {
    // Versions without the command refuse it, which is an answer too.
    let format = ask(source, path, &["version", "--json"])
        .ok()
        .and_then(|printed| serde_json::from_str::<Value>(&printed).ok())
        .and_then(|report| report["ledger_format"].as_i64());
    match format_note(version, format) {
        Some(note) => say!("{note}"),
        None => Ok(()),
    }
}

fn format_note(version: Version, format: Option<i64>) -> Option<String> {
    let running = env!("CARGO_PKG_VERSION");
    let Some(format) = format else {
        return Some(format!(
            "Note: workctl {version} does not report a ledger format. It is older than that number and ignores it, so it can misread or damage a ledger that workctl {running} has written. Use it only for ledgers that it wrote itself"
        ));
    };
    match format.cmp(&LEDGER_FORMAT) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Less => Some(format!(
            "Note: workctl {version} uses ledger format {format}, and workctl {running} uses {LEDGER_FORMAT}. It refuses every ledger that workctl {running} has already written"
        )),
        std::cmp::Ordering::Greater => Some(format!(
            "Note: workctl {version} uses ledger format {format}, and workctl {running} uses {LEDGER_FORMAT}. It can use the ledgers that you have, and raises the format of each one that it writes. Copies of workctl {running} then refuse that ledger"
        )),
    }
}

/// Refuses a rollback that could be one step more than was asked for, after an interrupted change:
///
/// - The change did not happen, so `workctl` is already the version from before it. A rollback that
///   is repeated goes on, because it still has its step to take.
/// - An earlier version of workctl made the change and left no record of it, and the swap had put
///   the previous version back. That can be the rollback that is repeated now, or an update to a
///   version that was rolled back earlier. The files do not tell, so the user decides.
///
/// A refusal answers the interrupted change, so the next rollback is a new one. Like in [`conclude`],
/// the user has to know that before the record is gone.
// @spec WCTL-UPD-002, WCTL-UPD-006
fn ensure_one_step(
    source: Source<'_>,
    settings: &mut Settings,
    repair: Option<&Repair>,
    interrupted: Option<&Interrupted>,
) -> Result<()> {
    let undone = match (interrupted, repair) {
        (
            Some(Interrupted {
                installed: true, ..
            }),
            _,
        ) => false,
        (Some(Interrupted { change, .. }), _) => {
            change.action != Action::Rollback || !source.install.is_result(PREVIOUS, change)?
        }
        (None, Some(repair)) if repair.went_back => bail!(
            "nothing was rolled back now, because the interrupted command may have been this rollback. `workctl` is {}, and `workctl update --to` with that version makes it stay there. To change to `workctl-previous` instead, run `workctl update --rollback` again",
            state(source)
        ),
        (None, repair) => repair.is_some_and(|repair| repair.undone),
    };
    if !undone {
        return Ok(());
    }
    let next = if source.install.file(PREVIOUS).exists() {
        "; to go back further, run `workctl update --rollback` again"
    } else {
        ", and there is no previous version to go back to"
    };
    complain!(
        "nothing was rolled back, because `workctl` is {}, as before the interrupted change{next}",
        state(source)
    );
    close(source.install, settings)?;
    bail!("nothing was rolled back")
}

// @spec WCTL-UPD-002, WCTL-UPD-003, WCTL-UPD-007
fn roll_back(source: Source<'_>, mut settings: Settings) -> Result<()> {
    let install = source.install;
    let (previous, incoming) = (install.file(PREVIOUS), install.incoming());
    ensure!(
        previous.is_file(),
        "there is no previous version to go back to"
    );
    let version = version_of(source, &previous).context("the previous version does not start")?;
    announce_format(source, &previous, version)?;
    // Copied, because `swap` sets the current version aside under the same name.
    let result = fs::copy(&previous, &incoming)
        .context("failed to copy the previous version")
        .and_then(|_| {
            let action = Action::Rollback;
            install.swap(&incoming, source.budget, &settings, action, version)
        });
    if result.is_err() {
        let _ = fs::remove_file(&incoming);
    }
    result?;
    settings.pin = Some(version.to_string());
    let message =
        format!("workctl is back to {version}, and stays there until `workctl update --unpin`");
    conclude(install, &mut settings, &message)
}

/// Updates between tasks if the user turned that on. It never fails the command it follows.
// @spec WCTL-UPD-004, WCTL-UPD-008
pub fn run_automatic() {
    let mut notes = Vec::new();
    let result = try_automatic(&mut notes);
    for note in notes {
        complain!("note: {note}");
    }
    if let Err(error) = result {
        complain!("note: the automatic update did not happen: {error:#}");
    }
}

fn is_idle(settings: &Settings, now: i64) -> bool {
    !settings.auto
        || settings.pin.is_some()
        || (0..AUTOMATIC_INTERVAL_SECS).contains(&(now - settings.checked_at))
}

fn try_automatic(notes: &mut Vec<String>) -> Result<()> {
    let limit = update_limit().unwrap_or(AUTOMATIC_LIMIT);
    let budget = Budget::of(limit);
    let Some(install) = Install::find()? else {
        return Ok(());
    };
    let now = now_epoch_secs()?;
    if is_idle(&install.settings()?, now) {
        return Ok(());
    }
    let Some(_lock) = install.lock()? else {
        return Ok(());
    };
    // Another process may have finished an update while this one waited to start.
    let mut settings = install.settings()?;
    if is_idle(&settings, now) {
        return Ok(());
    }
    settings.checked_at = now;
    install.save(&settings)?;
    if let Some(repair) = tidy(&install)? {
        notes.push(repair.to_string());
    }
    let source = Source {
        install: &install,
        budget,
    };
    if let Some(interrupted) = settle(source, &mut settings)? {
        if interrupted.is_wanted() {
            // The note goes to whoever ran `init` or `finish`, so it answers nothing. And a newer
            // version would replace the one that a repeated rollback goes back to.
            let wait = if interrupted.installed {
                ""
            } else {
                ". Repeat the command to get that version and stay on it, or run `workctl update --unpin`. Until then, nothing is updated automatically"
            };
            notes.push(format!("{interrupted}{wait}"));
            return install.save(&settings);
        }
        notes.push(interrupted.to_string());
        close(&install, &mut settings)?;
    }
    let Some(key) = trusted_key()? else {
        notes.push(format!("automatic updates are on, but {NOT_AUTOMATIC}"));
        return Ok(());
    };

    let installed = version_of(source, &install.file(CURRENT))
        .context("the installed version does not start")?;
    let offer = source.look_up(None)?;
    if offer.version <= installed {
        return Ok(());
    }
    if !offer.version.same_series(installed) {
        source.verify(&offer, &key)?;
        notes.push(format!(
            "workctl {} is available. It may change the ledger or commands, so it is not installed automatically; read its release notes, then run `workctl update`",
            offer.version
        ));
        return Ok(());
    }
    apply(source, &offer, Some(&key), &settings, Action::Update)?;
    notes.push(format!(
        "workctl was updated from {installed} to {}. `workctl update --rollback` goes back",
        offer.version
    ));
    // The update has happened. A record that stays is settled by the next one.
    let _ = install.save(&settings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-UPD-008
    #[test]
    fn an_automatic_update_has_time_left_to_end_its_programs() {
        let longest = AUTOMATIC_LIMIT + program::STOP_LIMIT;
        assert!(longest <= Duration::from_secs(28), "{longest:?}");
        assert!(program::STOP_LIMIT >= Duration::from_secs(5));
    }

    // @spec WCTL-UPD-007
    #[test]
    fn a_different_ledger_format_is_explained() -> Result<()> {
        let version = "1.2.3"
            .parse()
            .map_err(|why: String| anyhow::anyhow!(why))?;
        let note = |format| format_note(version, format).unwrap_or_default();
        assert_eq!(note(Some(LEDGER_FORMAT)), "");
        assert!(note(None).contains("does not report a ledger format"));
        assert!(note(Some(LEDGER_FORMAT - 1)).contains("It refuses every ledger"));
        assert!(note(Some(LEDGER_FORMAT + 1)).contains("then refuse that ledger"));
        Ok(())
    }
}
