//! `workctl guide`: what an agent has to know to work in this repository.
//!
//! A person tells each agent one sentence, to run this command. The text comes from the same copy of
//! workctl that the agent will use, so it cannot describe another version.

use anyhow::Result;

use crate::config::{Checks, show_command};
use crate::db::read_ledger;
use crate::git::{git_common_dir, repo_root};
use crate::hook;
use crate::output;
use crate::rules::{self, Rules};

const GUIDE: &str = include_str!("guide.md");

/// A branch name as one word of a command. Git allows `;` and `$` in it, and an agent runs what it
/// reads here.
fn shell_word(name: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_./".contains(c);
    if name.chars().all(plain) {
        name.to_owned()
    } else {
        format!("'{}'", name.replace('\'', r"'\''"))
    }
}

/// Fills in what differs between repositories.
fn text(rules: &Rules, hooked: bool) -> String {
    let config = &rules.config;
    let checks = if config.checks == Checks::Missing {
        "None yet, so nothing can be reviewed. Ask the user which command proves that the project works."
            .to_owned()
    } else {
        config
            .checks
            .commands()
            .iter()
            .map(|command| format!("- `{}`", show_command(command)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let commits = if hooked {
        "A Git hook compares each commit with the scope."
    } else {
        "Run `workctl verify-write` before each commit, in the same way. It compares the staged files with the scope, and nothing else does that here before the review."
    };
    GUIDE
        .replace("{target}", &rules.target.branch)
        .replace("{target_word}", &shell_word(&rules.target.branch))
        .replace("{minutes}", &config.lease_minutes.to_string())
        .replace("{renew}", &(config.lease_minutes / 2).max(1).to_string())
        .replace("{commits}", commits)
        .replace("{checks}", &checks)
}

/// Runs `workctl guide`.
// @spec WCTL-GUIDE-001
pub fn run() -> Result<()> {
    let conn = read_ledger()?;
    let root = repo_root()?;
    let rules = rules::load(Some(&conn), &root)?;
    let hooked = hook::is_active(&git_common_dir()?, &root);
    output::report(&text(&rules, hooked))
}
