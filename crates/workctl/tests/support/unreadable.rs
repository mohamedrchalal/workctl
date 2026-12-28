//! A folder with unfinished work that Git cannot open: too deep on Windows, without permission on
//! Unix. `git status` only warns about it and still succeeds.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};

/// Bytes that must survive whatever workctl does.
pub const WORK: &[u8] = b"unfinished work\n";

/// Work inside a folder that Git cannot open. Dropping it lets the test directory be deleted.
#[derive(Debug)]
pub struct Unreadable {
    folder: PathBuf,
    file: PathBuf,
}

impl Unreadable {
    /// Returns `None` and says so if this user can open every folder, as root can.
    pub fn inside(parent: &Path) -> Result<Option<Self>> {
        let folder = parent.join("deep");
        let file = if cfg!(windows) {
            // Every part is short, so only the whole path exceeds what Git accepts by default.
            let nested = std::iter::repeat_n("d".repeat(40), 6).collect::<PathBuf>();
            folder.join(nested).join("work.txt")
        } else {
            folder.join("work.txt")
        };
        fs::create_dir_all(file.parent().unwrap_or(&folder))?;
        fs::write(&file, WORK)?;
        let hidden = Self { folder, file };
        hidden.allow(false)?;
        if cfg!(unix) && fs::read_dir(&hidden.folder).is_ok() {
            skipped("this user can open every folder, as root can");
            return Ok(None);
        }
        Ok(Some(hidden))
    }

    #[cfg(unix)]
    fn allow(&self, open: bool) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mode = if open { 0o755 } else { 0 };
        fs::set_permissions(&self.folder, fs::Permissions::from_mode(mode))?;
        Ok(())
    }

    #[cfg(windows)]
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the length of the path, not a permission, hides the folder"
    )]
    const fn allow(&self, _open: bool) -> Result<()> {
        Ok(())
    }

    /// Fails unless the work is still there, byte for byte.
    pub fn check(&self) -> Result<()> {
        self.allow(true)?;
        let found = fs::read(&self.file);
        self.allow(false)?;
        ensure!(found? == WORK, "work in {} changed", self.folder.display());
        Ok(())
    }
}

/// Says that the running test leaves something out, and why. A test that passes shows nothing that
/// `eprintln!` prints, so this writes to standard error itself.
pub fn skipped(why: &str) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("a test");
    let line = format!("SKIPPED in {name}: {why}\n");
    let _ = std::io::stderr().write_all(line.as_bytes());
}

impl Drop for Unreadable {
    fn drop(&mut self) {
        let _ = self.allow(true);
    }
}
