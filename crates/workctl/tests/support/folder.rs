//! Temporary directories that no other test shares.

use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A directory that is removed with everything in it when this is dropped, also after a failure.
/// Links in it are removed, and nothing behind them.
#[derive(Debug)]
pub struct Folder(PathBuf);

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Folder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Creates an empty directory whose name starts with `prefix`. Keep what this returns for as long
/// as the directory is needed.
///
/// The clock alone is not enough: two tests of one suite can start in the same tick, and then one
/// would remove the other's files. It is in the name because process IDs are used again.
pub fn create(prefix: &str) -> Result<Folder> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("{prefix}-{}-{slot}-{stamp}", std::process::id());
    let path = std::env::temp_dir().join(name);
    fs::create_dir(&path)?;
    Ok(Folder(path))
}
