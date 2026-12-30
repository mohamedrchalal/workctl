//! Questions to the person at the terminal.
//!
//! Agents usually have none. A command that needs an answer must work without this module too, with
//! an option that carries the answer.

use std::io::{IsTerminal, stderr, stdin};

use anyhow::{Context, Result};

use crate::output::complain;

/// Whether somebody is there who can both see the question and answer it.
pub fn attended() -> bool {
    stdin().is_terminal() && stderr().is_terminal()
}

/// Prints a question and returns the line that was typed, or `None` if the input ended without one.
/// No answer is never consent.
pub fn ask(question: &str) -> Result<Option<String>> {
    complain!("{question}");
    let mut line = String::new();
    let read = stdin()
        .read_line(&mut line)
        .context("the answer cannot be read")?;
    Ok((read > 0).then(|| line.trim().to_owned()))
}

/// Reads the answer to a yes-or-no question. `enter` is what an empty line means.
#[must_use]
pub fn agrees(answer: Option<&str>, enter: bool) -> bool {
    match answer {
        None => false,
        Some("") => enter,
        Some(text) => matches!(text.to_lowercase().as_str(), "y" | "yes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-SETUP-001, WCTL-SETUP-010, WCTL-SETUP-011
    #[test]
    fn only_a_clear_yes_or_an_empty_line_can_agree() {
        for enter in [false, true] {
            assert!(!agrees(None, enter));
            assert!(!agrees(Some("no"), enter));
            assert!(!agrees(Some("yess"), enter));
            assert!(agrees(Some("Y"), enter));
            assert!(agrees(Some("yes"), enter));
        }
        assert!(agrees(Some(""), true));
        assert!(!agrees(Some(""), false));
    }
}
