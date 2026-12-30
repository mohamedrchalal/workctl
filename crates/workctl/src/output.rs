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

/// Escapes the control characters in a name, and those that turn the direction of writing. A line
/// break must not look like another line of the report, and no name may act on the terminal.
pub fn visible(text: &str) -> String {
    let turns = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || turns(c) {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::visible;

    // @spec WCTL-CHECK-001
    #[test]
    fn a_name_cannot_act_on_the_terminal() {
        assert_eq!(
            visible("über\u{9b}2J\u{202e}gpj.a"),
            "über\\u{9b}2J\\u{202e}gpj.a"
        );
        assert_eq!(visible("a\nb"), "a\\nb");
    }
}
