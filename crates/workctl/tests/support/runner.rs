//! Runs workctl, Git and other programs in a folder.

use std::path::Path;
use std::process::Output;

use anyhow::{Context, Result, ensure};

use crate::{command, review};

/// Runs a program to its end, with the review identity if it acts on a claimed review.
pub fn run(dir: &Path, program: &str, args: &[&str]) -> Result<Output> {
    let mut command = command::at(Some(dir), program);
    review::lend(&mut command, dir, args)?;
    command
        .args(args)
        .output()
        .with_context(|| format!("launch {program} {args:?}"))
}

/// Runs a program that must succeed, and returns its standard output.
pub fn ok(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let out = run(dir, program, args)?;
    ensure!(
        out.status.success(),
        "{program} {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}
