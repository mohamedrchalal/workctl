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
use crate::output::{complain, say};
use install::{CURRENT, Install, PREVIOUS, Repair, Settings};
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
    let settings = install.settings()?;
    let source = Source {
        install: &install,
        budget: Budget::UNLIMITED,
    };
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
        ensure_one_step(source, repair.as_ref())?;
        return roll_back(&install, settings);
    }
    if let Some(wanted) = args.to {
        return install_version(source, settings, wanted);
    }
    install_latest(source, &settings)
}

/// Repairs an interrupted update and removes what earlier ones left. Needs the lock.
fn tidy(install: &Install) -> Result<Option<Repair>> {
    let repair = install.repair()?;
    install.sweep();
    Ok(repair)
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
    install.save(&settings)?;
    say!("No longer pinned. Run `workctl update` to get the latest version")
}

/// Runs `workctl update` without an option.
fn install_latest(source: Source<'_>, settings: &Settings) -> Result<()> {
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
    apply(source, &offer, key.as_ref(), false)?;
    if key.is_none() {
        say!("{DAMAGE_ONLY}")?;
    }
    let from = installed.map_or_else(String::new, |version| format!(" from {version}"));
    say!(
        "Updated workctl{from} to {}. `workctl update --rollback` goes back",
        offer.version
    )
}

/// Runs `workctl update --to`.
// @spec WCTL-UPD-003
fn install_version(source: Source<'_>, mut settings: Settings, wanted: Version) -> Result<()> {
    let key = trusted_key()?;
    let offer = source.look_up(Some(wanted))?;
    if version_of(source, &source.install.file(CURRENT)).ok() != Some(wanted) {
        apply(source, &offer, key.as_ref(), true)?;
        if key.is_none() {
            say!("{DAMAGE_ONLY}")?;
        }
    }
    settings.pin = Some(wanted.to_string());
    source.install.save(&settings)?;
    say!("workctl is now {wanted}, and stays there until `workctl update --unpin`")
}

/// Downloads, checks and installs one version. A failure leaves the current one in place.
/// `compare_format` says how the ledgers of the new version differ, before it is installed.
// @spec WCTL-UPD-001, WCTL-UPD-008, WCTL-UPD-011
fn apply(
    source: Source<'_>,
    offer: &Offer,
    key: Option<&PublicKey>,
    compare_format: bool,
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
        if compare_format {
            announce_format(source, &incoming, offer.version)?;
        }
        Ok(())
    };
    let result = prepare()
        .context("nothing was changed")
        .and_then(|()| source.install.swap(&incoming, source.budget));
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

/// Refuses a rollback if the repair shows that it could be one step more than was asked for:
///
/// - The repair undid a swap, so `workctl` is the version from before it.
/// - The swap was finished and had already put the previous version back. That can be the rollback
///   that is repeated now, or an update to a version that was rolled back earlier.
///
/// The files do not tell a rollback from an update, so the user decides.
// @spec WCTL-UPD-002, WCTL-UPD-006
fn ensure_one_step(source: Source<'_>, repair: Option<&Repair>) -> Result<()> {
    let Some(repair) = repair else {
        return Ok(());
    };
    if repair.went_back {
        let state = version_of(source, &source.install.file(CURRENT)).map_or_else(
            |_| "a version that does not start".to_owned(),
            |version| {
                format!("{version}, and `workctl update --to {version}` makes it stay on that")
            },
        );
        bail!(
            "nothing was rolled back now, because the interrupted command may have been this rollback. `workctl` is {state}. To change to `workctl-previous` instead, run `workctl update --rollback` again"
        );
    }
    if !repair.undone {
        return Ok(());
    }
    let next = if source.install.file(PREVIOUS).exists() {
        "; to go back further, run `workctl update --rollback` again"
    } else {
        ", and there is no previous version to go back to"
    };
    bail!(
        "nothing was rolled back, because `workctl` is again the version from before the interrupted update{next}"
    )
}

// @spec WCTL-UPD-002, WCTL-UPD-003, WCTL-UPD-007
fn roll_back(install: &Install, mut settings: Settings) -> Result<()> {
    let source = Source {
        install,
        budget: Budget::UNLIMITED,
    };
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
        .and_then(|_| install.swap(&incoming, source.budget));
    if result.is_err() {
        let _ = fs::remove_file(&incoming);
    }
    result?;
    settings.pin = Some(version.to_string());
    install.save(&settings)?;
    say!("workctl is back to {version}, and stays there until `workctl update --unpin`")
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
    let limit = crate::fixture::update_limit().unwrap_or(AUTOMATIC_LIMIT);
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
    let Some(key) = trusted_key()? else {
        notes.push(format!("automatic updates are on, but {NOT_AUTOMATIC}"));
        return Ok(());
    };

    let source = Source {
        install: &install,
        budget,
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
    apply(source, &offer, Some(&key), false)?;
    notes.push(format!(
        "workctl was updated from {installed} to {}. `workctl update --rollback` goes back",
        offer.version
    ));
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
