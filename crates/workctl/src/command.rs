//! Shared process boundary for Git, build commands and disposable CLI tests.

use std::path::Path;
use std::process::Command;

/// Constructs a child command in the selected checkout or the current directory.
#[expect(
    clippy::disallowed_methods,
    reason = "workctl owns the process boundary for its Git and build commands"
)]
pub fn at(cwd: Option<&Path>, program: &str) -> Command {
    let mut command = Command::new(program);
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
    command
}
