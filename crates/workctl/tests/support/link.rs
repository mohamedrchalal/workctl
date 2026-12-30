//! Links to folders.

use std::path::Path;

use anyhow::Result;

/// Makes `link` lead to the folder `target`. On Windows this is a junction, because everybody may
/// create one. A symbolic link needs a right there.
pub fn folder(target: &Path, link: &Path) -> Result<()> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link)?;
    #[cfg(windows)]
    {
        let out = crate::command::at(None, "cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .args([link, target])
            .output()?;
        anyhow::ensure!(out.status.success(), "{out:?}");
    }
    Ok(())
}
