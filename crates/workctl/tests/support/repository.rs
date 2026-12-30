//! Repositories that a test makes, and Git commands in them.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use anyhow::{Result, ensure};

use crate::command;

/// An author, and no signatures, whatever the person who runs the tests has set. Git would also
/// start one more process after each commit to look for maintenance.
const SETTINGS: &str = "\
[user]
    name = Test
    email = test@example.invalid
[commit]
    gpgsign = false
[maintenance]
    auto = false
";

/// Runs Git, which must succeed, and returns what it says.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command::at(Some(dir), "git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// Creates a repository without a commit, on `branch`. Its own configuration gets [`SETTINGS`] and
/// then `more`, which is text in the same form.
pub fn create(repo: &Path, branch: &str, more: &str) -> Result<()> {
    fs::create_dir_all(repo)?;
    git(repo, &["init", "-q", "-b", branch])?;
    let mut settings = File::options()
        .append(true)
        .open(repo.join(".git/config"))?;
    Ok(settings.write_all(format!("{SETTINGS}{more}").as_bytes())?)
}
