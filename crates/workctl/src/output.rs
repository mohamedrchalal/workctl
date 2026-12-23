//! Printing for a caller that may stop reading, such as `head`.
//!
//! `println!` panics when the reader has gone. That turns finished work into a failure, and can
//! end a command between two of its steps.

use std::fmt::Arguments;
use std::io::{ErrorKind, Write, stderr, stdout};

use anyhow::{Context, Result};

/// Prints a line, like `println!`, without failing when nobody reads it.
macro_rules! say {
    ($($arg:tt)*) => {
        $crate::output::line(format_args!($($arg)*))
    };
}

/// Prints a line to standard error, like `eprintln!`. It cannot fail.
macro_rules! complain {
    ($($arg:tt)*) => {
        $crate::output::note(format_args!($($arg)*))
    };
}

pub(crate) use {complain, say};

pub fn line(text: Arguments<'_>) -> Result<()> {
    report(&format!("{text}\n"))
}

/// Prints finished text. A reader that has gone is not an error; a full disk is.
// @spec WCTL-OUT-001
pub fn report(text: &str) -> Result<()> {
    match write(text) {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => written.context("failed to write the output"),
    }
}

/// Prints text that exists nowhere else, in one piece. Fails if it could not be delivered.
// @spec WCTL-OUT-002
pub fn deliver(text: &str) -> Result<()> {
    write(text).context("failed to write the output")
}

/// There is nowhere left to report a failure to print an error, so it is dropped.
pub fn note(text: Arguments<'_>) {
    let _ = stderr().write_all(format!("{text}\n").as_bytes());
}

fn write(text: &str) -> std::io::Result<()> {
    let mut out = stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()
}
