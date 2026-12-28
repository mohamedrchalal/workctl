//! Deterministic clock, fault points and stand-ins for the updater's key and time limit, all for
//! tests. Release builds compile them to nothing, and so do unit tests, which cannot clear a
//! variable that their own process was given.

use std::time::Duration;

use anyhow::Result;

/// Exit status used by an injected fault, distinct from ordinary failures.
#[cfg(all(debug_assertions, not(test)))]
const FAULT_EXIT: i32 = 86;

/// Places where a claim, a transfer or an update can be interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    WorktreeProvisioned,
    LeaseTempWritten,
    LeaseInstalled,
    BeforeCommit,
    AfterCommit,
    /// The change is on record in `update.json`, and no binary has been touched.
    UpdateChangeRecorded,
    UpdatePreviousAside,
    UpdateCurrentKept,
    UpdateInstalled,
    /// All steps of the swap are done, and the change is still on record.
    UpdateSwapped,
    /// The change is no longer on record.
    UpdateChangeClosed,
    UpdateRepairStep,
}

/// Returns the fixture clock from `WORKCTL_FIXTURE_NOW`, if a debug build was given one.
#[cfg(all(debug_assertions, not(test)))]
pub fn now_override() -> Result<Option<i64>> {
    use anyhow::Context;
    match std::env::var("WORKCTL_FIXTURE_NOW") {
        Ok(raw) => raw
            .parse()
            .map(Some)
            .with_context(|| format!("WORKCTL_FIXTURE_NOW is not an epoch second: `{raw}`")),
        Err(_) => Ok(None),
    }
}

#[cfg(any(not(debug_assertions), test))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "keeps one signature for debug and release builds"
)]
pub const fn now_override() -> Result<Option<i64>> {
    Ok(None)
}

/// Ends the process at once when `WORKCTL_FIXTURE_FAULT` names `point`, as a crash would.
#[cfg(all(debug_assertions, not(test)))]
pub fn fault(point: FaultPoint) {
    let name = match point {
        FaultPoint::WorktreeProvisioned => "worktree-provisioned",
        FaultPoint::LeaseTempWritten => "lease-temp-written",
        FaultPoint::LeaseInstalled => "lease-installed",
        FaultPoint::BeforeCommit => "before-commit",
        FaultPoint::AfterCommit => "after-commit",
        FaultPoint::UpdateChangeRecorded => "update-change-recorded",
        FaultPoint::UpdatePreviousAside => "update-previous-aside",
        FaultPoint::UpdateCurrentKept => "update-current-kept",
        FaultPoint::UpdateInstalled => "update-installed",
        FaultPoint::UpdateSwapped => "update-swapped",
        FaultPoint::UpdateChangeClosed => "update-change-closed",
        FaultPoint::UpdateRepairStep => "update-repair-step",
    };
    if std::env::var_os("WORKCTL_FIXTURE_FAULT").is_some_and(|wanted| wanted == name) {
        std::process::exit(FAULT_EXIT);
    }
}

#[cfg(any(not(debug_assertions), test))]
pub const fn fault(_point: FaultPoint) {}

/// Returns the public key from `WORKCTL_FIXTURE_RELEASE_KEY`, which replaces the one that was
/// compiled in. An empty value stands for a build without a key.
#[cfg(all(debug_assertions, not(test)))]
pub fn release_key() -> Option<String> {
    std::env::var("WORKCTL_FIXTURE_RELEASE_KEY").ok()
}

#[cfg(any(not(debug_assertions), test))]
pub const fn release_key() -> Option<String> {
    None
}

/// Returns the time that an automatic update may take from `WORKCTL_FIXTURE_UPDATE_SECS`, so that
/// a test does not have to wait for the real limit.
#[cfg(all(debug_assertions, not(test)))]
pub fn update_limit() -> Option<Duration> {
    let raw = std::env::var("WORKCTL_FIXTURE_UPDATE_SECS").ok()?;
    raw.parse().ok().map(Duration::from_secs)
}

#[cfg(any(not(debug_assertions), test))]
pub const fn update_limit() -> Option<Duration> {
    None
}
