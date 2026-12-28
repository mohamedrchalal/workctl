//! Programs that a test puts in place and then starts.

use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};

use crate::command;

/// Copies a program so that it can be started at once. The copy of a script works the same way.
///
/// Unix does not start a file that some process has open for writing. If this process wrote the
/// copy, a program that another test starts in that moment would inherit the open file and hold it
/// until its own code runs, which can be after this function has returned. So on Unix `cp` writes
/// the copy: nobody else ever has it open, and `cp` has ended.
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    if cfg!(windows) {
        fs::copy(from, to)?;
        return Ok(());
    }
    let out = command::at(None, "cp").args([from, to]).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}
