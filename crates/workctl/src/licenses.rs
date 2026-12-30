//! `workctl licenses`: the notices that every copy of the program has to come with.

use anyhow::Result;

use crate::output::report;

/// Written by `cargo run --locked --example licenses`. A release contains it as `LICENSES.txt`.
const NOTICES: &str = include_str!("licenses/notices.txt");

/// Runs `workctl licenses`. Needs no repository, because every copy has to be able to show them.
// @spec WCTL-LIC-001
pub fn run() -> Result<()> {
    report(NOTICES)
}
