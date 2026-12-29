//! Temporary directories that no other test shares.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Creates an empty directory whose name starts with `prefix`. The caller removes it.
///
/// The clock alone is not enough: two tests of one suite can start in the same tick, and then one
/// would remove the other's files. It is in the name because process IDs are used again.
pub fn create(prefix: &str) -> Result<PathBuf> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let slot = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("{prefix}-{}-{slot}-{stamp}", std::process::id());
    let path = std::env::temp_dir().join(name);
    fs::create_dir(&path)?;
    Ok(path)
}
