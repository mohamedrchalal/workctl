//! Global OS file lock serializing heavy Cargo commands across parallel worktrees.

use std::fs::OpenOptions;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::build_target::{CARGO_TARGET_DIR_ENV, TargetResolutionPolicy, resolve_for_checkout};
use crate::checks;
use crate::config::Profile;
use crate::git::spawn_inherited_with_env;

/// Acquires `<git-common-dir>/workctl-build.lock` exclusively and runs `command`, in the `rust`
/// profile with a checkout-isolated `CARGO_TARGET_DIR`.
// @spec WCTL-LOCK-001, WCTL-BUILD-001, WCTL-BUILD-002, WCTL-CFG-010
pub fn exec_with_build_lock(
    git_common_dir: &Path,
    checkout_root: &Path,
    profile: Profile,
    command: &[String],
) -> Result<i32> {
    let Some((program, args)) = command.split_first() else {
        bail!("exec-build requires a command after `--`");
    };

    let target_dir = match profile {
        Profile::Rust => Some(
            resolve_for_checkout(
                checkout_root,
                None,
                TargetResolutionPolicy::AllowCheckoutScopedSubdir,
            )?
            .target_dir,
        ),
        Profile::Generic => None,
    };

    let lock_path = git_common_dir.join("workctl-build.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("failed to open build lock {}", lock_path.display()))?;

    lock_file
        .lock()
        .with_context(|| format!("failed to acquire build lock {}", lock_path.display()))?;

    let envs: Vec<_> = target_dir
        .iter()
        .map(|dir| (CARGO_TARGET_DIR_ENV, dir.as_os_str()))
        .collect();
    let found = checks::find_command(program);
    let program = found
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or(program.as_str());
    let status = spawn_inherited_with_env(None, program, args, &envs)?;
    drop(lock_file);
    Ok(status.code().unwrap_or(1))
}
