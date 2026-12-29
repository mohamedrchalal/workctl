//! Global OS file lock serializing heavy Cargo commands across parallel worktrees.

use std::fs::OpenOptions;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use crate::build_target::{CARGO_TARGET_DIR_ENV, TargetResolutionPolicy, resolve_for_checkout};
use crate::checks;
use crate::config::Profile;
use crate::db::open_db_readonly;
use crate::git::{git_common_dir, repo_root, spawn_inherited_with_env};
use crate::rules::load_with_note;

#[derive(Debug, clap::Args)]
pub struct ExecBuildArgs {
    /// Command and arguments to execute after `--`.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

/// Runs `workctl exec-build` and passes on the exit status of the command.
pub fn run(args: &ExecBuildArgs) -> Result<ExitCode> {
    let common_dir = git_common_dir()?;
    let root = repo_root()?;
    let profile = load_with_note(open_db_readonly(&common_dir)?.as_ref(), &root)?
        .config
        .profile;
    let code = exec_with_build_lock(&common_dir, &root, profile, &args.command)?;
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

/// Acquires `<git-common-dir>/workctl-build.lock` exclusively and runs `command`, in the `rust`
/// profile with a checkout-isolated `CARGO_TARGET_DIR`.
// @spec WCTL-LOCK-001, WCTL-BUILD-001, WCTL-BUILD-002, WCTL-CFG-010
fn exec_with_build_lock(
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
