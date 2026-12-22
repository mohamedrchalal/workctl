//! Starts repository checks directly, with exact arguments and no shell of our own.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::build_target::CARGO_TARGET_DIR_ENV;
use crate::command;
use crate::config::{CONFIG_FILE, show_command};

/// Endings that Windows treats as programs, tried in this order.
const WINDOWS_ENDINGS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// Runs one check in `root` and fails unless it succeeds.
// @spec WCTL-CHECK-001, WCTL-CFG-010
pub fn run(root: &Path, check: &[String], cargo_target_dir: Option<&Path>) -> Result<()> {
    let (name, args) = check.split_first().context("a check has no program")?;
    let shown = show_command(check);
    let program = if name.contains('/') {
        let base = name
            .split('/')
            .filter(|part| *part != ".")
            .fold(root.to_path_buf(), |path, part| path.join(part));
        find_file(&base).with_context(|| {
            format!("cannot run `{shown}`: the candidate has no program {name:?}")
        })?
    } else {
        find_on_path(name, std::env::var_os("PATH").as_deref()).with_context(|| {
            format!(
                "cannot run `{shown}` from `{CONFIG_FILE}`: no program {name:?} was found on PATH"
            )
        })?
    };
    let program = program
        .to_str()
        .with_context(|| format!("the path of {name:?} is not valid UTF-8"))?;
    let mut child = command::at(Some(root), program);
    child.args(args);
    if let Some(dir) = cargo_target_dir {
        child.env(CARGO_TARGET_DIR_ENV, dir);
    }
    let status = child
        .status()
        .with_context(|| format!("cannot run `{shown}`"))?;
    ensure!(status.success(), "`{shown}` failed ({status})");
    Ok(())
}

/// Finds the program that a check of the same name would run, for a command typed in the current
/// directory. Windows itself completes a name only with `.exe`, which misses tools such as `npm`.
/// Returns `None` if the system should look for the name as it is.
// @spec WCTL-LOCK-001
pub fn find_command(name: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    if name.contains(['/', '\\', ':']) {
        find_file(&std::env::current_dir().ok()?.join(name))
    } else {
        find_on_path(name, std::env::var_os("PATH").as_deref())
    }
}

/// Looks through absolute `PATH` entries only. An empty or relative entry means the current
/// directory, which belongs to the candidate.
fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| find_file(&dir.join(name)))
}

fn find_file(base: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return is_program(base).then(|| base.to_path_buf());
    }
    let name = base.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    if WINDOWS_ENDINGS.iter().any(|end| lower.ends_with(end)) {
        return base.is_file().then(|| base.to_path_buf());
    }
    WINDOWS_ENDINGS
        .iter()
        .map(|end| base.with_file_name(format!("{name}{end}")))
        .find(|candidate| candidate.is_file())
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-CHECK-001
    #[test]
    fn relative_path_entries_are_never_searched() -> Result<()> {
        // Tests run in the crate directory, where a relative entry would find these programs.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("workctl-path-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let file = if cfg!(windows) { "tool.cmd" } else { "tool" };
        std::fs::write(dir.join(file), "")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o755))?;
        }
        let found = find_on_path("tool", Some(dir.as_os_str()));
        // Reaches the same directory through a relative entry, when both are on one drive.
        let depth = std::env::current_dir()?.components().count();
        let inside: PathBuf = dir
            .components()
            .skip(if cfg!(windows) { 2 } else { 1 })
            .collect();
        let relative = std::iter::repeat_n("..", depth)
            .collect::<PathBuf>()
            .join(inside);
        let missed = find_on_path("tool", Some(relative.as_os_str()));
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(found, Some(dir.join(file)));
        assert_eq!(missed, None);
        assert_eq!(find_on_path("tool", Some(OsStr::new(""))), None);
        assert_eq!(find_on_path("tool", None), None);
        Ok(())
    }
}
