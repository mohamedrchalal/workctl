//! Names of folders as Git writes them.

use std::path::Path;

use anyhow::{Context, Result};

/// Returns the name of `folder` with links and short names replaced, and with `/` between folders.
///
/// The temporary directory can have two names. On macOS `/var` is a link to `/private/var`, and
/// Windows gives an account with a long name a second, short one. Git and the current directory on
/// Unix answer with the resolved name, whichever one a test used.
pub fn name(folder: &Path) -> Result<String> {
    let folder = folder.canonicalize()?;
    let name = folder.to_str().context("path is not UTF-8")?;
    Ok(if cfg!(windows) {
        name.trim_start_matches(r"\\?\").replace('\\', "/")
    } else {
        name.to_owned()
    })
}
