//! `workctl guide`: what an agent has to know to work in this repository.
//!
//! A person tells each agent one sentence, to run this command. The text comes from the same copy of
//! workctl that the agent will use, so it cannot describe another version.

use anyhow::Result;

use crate::config::show_command;
use crate::db::read_ledger;
use crate::git::{git_common_dir, repo_root};
use crate::hook;
use crate::output;
use crate::rules::{self, Rules};
use crate::starter;

const GUIDE: &str = include_str!("guide.md");

/// The branch, if it can stand in a command as it is. Git allows `;` and `&` in a name, shells disagree
/// about how to quote them, and people and agents run what they read. So an odd name is left for them
/// to fill in.
pub fn command_word(branch: &str) -> Option<&str> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    branch.chars().all(plain).then_some(branch)
}

/// Fills in what differs between repositories.
fn text(rules: &Rules, hooked: bool, unchecked: bool) -> String {
    let config = &rules.config;
    // @spec WCTL-GUIDE-001
    let lease = match config.lease_minutes {
        1 => "1 minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    };
    let renew = match config.lease_minutes / 2 {
        0 => "30 seconds".to_owned(),
        1 => "minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    };
    let checks = if unchecked {
        let place = if rules.blob.is_some() {
            "add it to `checks` in `workctl.toml`"
        } else {
            "run `workctl init --check \"<COMMAND>\"`"
        };
        format!(
            "None yet, so nothing can be reviewed. Ask the user which command proves that the project works, then {place}."
        )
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
        .replace(
            "{target_word}",
            command_word(&rules.target.branch).unwrap_or("<TARGET BRANCH>"),
        )
        .replace("{lease}", &lease)
        .replace("{renew}", &renew)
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
    let unchecked = starter::has_no_check(&root, &rules)?;
    output::report(&text(&rules, hooked, unchecked))
}
