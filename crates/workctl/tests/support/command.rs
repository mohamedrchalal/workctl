//! Child processes that see nothing of the session that started the tests.
//!
//! The suites also run from inside a claimed task, from a Git hook and under `integrate verify`.
//! There the environment names a real claim, review or repository, and a test would act on it.

use std::path::Path;
use std::process::Command;

/// Constructs a child command without the `WORKCTL_*` and `GIT_*` variables of this process. A test
/// adds the ones it needs to the result.
// @spec WCTL-SELF-002
pub fn at(cwd: Option<&Path>, program: &str) -> Command {
    let mut command = Command::new(program);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    for (name, _) in std::env::vars_os() {
        // Windows ignores the case of variable names.
        let upper = name.to_string_lossy().to_uppercase();
        if upper.starts_with("WORKCTL_") || upper.starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
}
