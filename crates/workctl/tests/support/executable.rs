//! Scripts and other programs that a test writes and somebody then starts, for example Git as its
//! hook.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::program;

/// Writes a program that can be started at once, and its folder if there is none.
pub fn write(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    fs::create_dir_all(path.parent().context("a program is in a folder")?)?;
    let draft = path.with_extension("draft");
    fs::write(&draft, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o755))?;
    }
    program::copy(&draft, path)?;
    Ok(fs::remove_file(draft)?)
}
