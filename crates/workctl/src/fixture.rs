//! Deterministic clock and fault points for tests. Release builds compile both to nothing,
//! and so do unit tests, which cannot clear a variable that their own process was given.

use anyhow::Result;

/// Exit status used by an injected fault, distinct from ordinary failures.
#[cfg(all(debug_assertions, not(test)))]
const FAULT_EXIT: i32 = 86;

/// Places where a claim or transfer can be interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    WorktreeProvisioned,
    LeaseTempWritten,
    LeaseInstalled,
    BeforeCommit,
    AfterCommit,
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
    };
    if std::env::var_os("WORKCTL_FIXTURE_FAULT").is_some_and(|wanted| wanted == name) {
        std::process::exit(FAULT_EXIT);
    }
}

#[cfg(any(not(debug_assertions), test))]
pub const fn fault(_point: FaultPoint) {}
