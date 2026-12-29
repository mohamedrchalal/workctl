//! Shared process boundary for Git and build commands. The integration tests have their own in
//! `tests/support/command.rs`, which passes on less.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

/// Variables in which agents and reviewers hand over their identities. See `--claim` and `--review`.
const IDENTITIES: [&str; 2] = ["WORKCTL_CLAIM", "WORKCTL_REVIEW"];

/// A path where no file can be, because `/dev/null` is not a folder. Git reports nothing about a
/// missing graft file, but prints advice about any that it can open, even an empty one.
const NO_FILE: &str = "/dev/null/none";

/// Constructs a child command in the selected checkout or the current directory.
///
/// No child gets the caller's identities. Checks and build commands run code of the candidate, which
/// could otherwise renew, release or publish in the caller's name. The same goes for hooks and
/// filters that Git starts.
///
/// Git reads the objects that a commit really names. Somebody can register a replacement for one
/// (`git replace`), and then Git would show other files than those that a publication lands. The older
/// `info/grafts` does the same to the parents of a commit, and would let work look as if it contained
/// the target branch.
// @spec WCTL-CHECK-001, WCTL-LOCK-001, WCTL-INT-005, WCTL-CFG-003
pub fn at(cwd: Option<&Path>, program: &str) -> Command {
    let mut command = Command::new(program);
    for variable in IDENTITIES {
        command.env_remove(variable);
    }
    if let Some(dir) = cwd {
        command.current_dir(dir);
        // Hooks and the Windows launcher can export the caller's repository paths.
        // An explicitly selected checkout and any Git commands it starts must
        // discover their own repository, index and object store.
        for variable in [
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_SHALLOW_FILE",
            "GIT_GRAFT_FILE",
            "GIT_PREFIX",
        ] {
            command.env_remove(variable);
        }
    }
    if cfg!(test) {
        // Unit tests must not depend on the session that started them, in any directory.
        for (name, _) in std::env::vars_os().filter(|(name, _)| names_session(name)) {
            command.env_remove(name);
        }
    }
    if program == "git" {
        command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", NO_FILE);
    }
    command
}

/// Whether a variable can name the claim, the review or the repository of a session.
fn names_session(name: &OsStr) -> bool {
    // Windows ignores the case of variable names.
    let upper = name.to_string_lossy().to_uppercase();
    upper.starts_with("WORKCTL_") || upper.starts_with("GIT_")
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, ensure};

    use super::*;

    // @spec WCTL-CHECK-001, WCTL-LOCK-001
    #[test]
    fn no_child_gets_an_identity() {
        for (cwd, program) in [(None, "git"), (Some(Path::new(".")), "just")] {
            let child = at(cwd, program);
            for name in IDENTITIES {
                // Without a value, the variable is taken out of the environment.
                let removed = child
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none());
                assert!(removed, "{program} gets {name}");
            }
        }
    }

    // @spec WCTL-SELF-002
    #[test]
    fn letter_case_does_not_hide_a_session_variable() {
        for (name, expected) in [
            ("workctl_Claim", true),
            ("Git_Dir", true),
            ("GITHUB_ACTIONS", false),
            ("PATH", false),
        ] {
            assert_eq!(names_session(OsStr::new(name)), expected, "{name}");
        }
    }

    /// A process cannot safely change its own environment, so this test starts itself again with
    /// variables that a claimed task, a review or a hook would set.
    // @spec WCTL-SELF-002
    #[test]
    fn unit_tests_hide_the_session_from_every_child() -> Result<()> {
        const SESSION: [&str; 3] = ["WORKCTL_FIXTURE_NOW", "GIT_AUTHOR_NAME", "GIT_DIR"];
        if SESSION.iter().any(|name| std::env::var_os(name).is_none()) {
            let test = "command::tests::unit_tests_hide_the_session_from_every_child";
            let out = Command::new(std::env::current_exe()?)
                .args(["--exact", test])
                .envs(SESSION.map(|name| (name, "1")))
                .output()?;
            let shown = String::from_utf8_lossy(&out.stdout);
            ensure!(
                out.status.success() && shown.contains("1 passed"),
                "{shown}"
            );
            return Ok(());
        }
        for cwd in [None, Some(Path::new("."))] {
            let child = at(cwd, "just");
            for name in SESSION {
                let removed = child
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none());
                ensure!(removed, "a child in {cwd:?} gets {name}");
            }
        }
        Ok(())
    }
}
