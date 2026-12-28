//! Places where a test can stop an update, besides those in `fixture.rs`. They are around the
//! record of a change in `update.json`. Like the others, they exist only in debug builds.

/// Exit status of a program that stopped here. The same as for the points in `fixture.rs`.
#[cfg(all(debug_assertions, not(test)))]
const STOPPED: i32 = 86;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The change is on record, and no binary has been touched.
    ChangeRecorded,
    /// All steps of the swap are done, and the change is still on record.
    Swapped,
    /// The change is no longer on record.
    ChangeClosed,
}

/// Ends the process at once when `WORKCTL_FIXTURE_FAULT` names `point`, as a crash would.
#[cfg(all(debug_assertions, not(test)))]
pub fn stop(point: Stop) {
    let name = match point {
        Stop::ChangeRecorded => "update-change-recorded",
        Stop::Swapped => "update-swapped",
        Stop::ChangeClosed => "update-change-closed",
    };
    if std::env::var_os("WORKCTL_FIXTURE_FAULT").is_some_and(|wanted| wanted == name) {
        std::process::exit(STOPPED);
    }
}

#[cfg(any(not(debug_assertions), test))]
pub const fn stop(_point: Stop) {}
