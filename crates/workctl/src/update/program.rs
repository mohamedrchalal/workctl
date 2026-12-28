//! Programs that an update starts: `curl`, `gh` and other copies of workctl. None of them may keep
//! the user waiting for longer than the update has.

use std::fs::{self, File};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::install::Install;

/// How long a program that was stopped may take to disappear.
const STOP_LIMIT: Duration = Duration::from_secs(1);

/// The time that one action may take in total, next to the limits of its steps.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    end: Option<Instant>,
}

impl Budget {
    /// For an action that a person asked for, and can stop.
    pub const UNLIMITED: Self = Self { end: None };

    pub fn of(limit: Duration) -> Self {
        Self {
            end: Instant::now().checked_add(limit),
        }
    }

    /// Returns the time for a step: `limit`, or what is left if that is less.
    pub fn cap(self, limit: Duration) -> Result<Duration> {
        let Some(end) = self.end else {
            return Ok(limit);
        };
        let left = end.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "it took too long");
        Ok(limit.min(left))
    }
}

/// Runs a program without a terminal and stops it, with everything that it started, after `limit`.
/// Returns its output, or why it failed. Output goes through files, so a full pipe cannot block it.
// @spec WCTL-UPD-008, WCTL-UPD-009
pub fn run(
    install: &Install,
    mut program: Command,
    limit: Duration,
    budget: Budget,
) -> Result<String> {
    let limit = budget.cap(limit)?;
    let (out, err) = (install.temporary("out"), install.temporary("err"));
    program
        .stdin(Stdio::null())
        .stdout(File::create(&out)?)
        .stderr(File::create(&err)?);
    #[cfg(unix)]
    {
        // A group of its own, so that all of it can be stopped.
        use std::os::unix::process::CommandExt;
        program.process_group(0);
    }
    let ended = program
        .spawn()
        .context("it could not be started")
        .and_then(|mut child| {
            let status = wait(&mut child, limit)?;
            if status.is_none() {
                stop(&mut child);
            }
            Ok(status)
        });
    let read = |path| -> Result<String> {
        Ok(String::from_utf8_lossy(&fs::read(path)?).trim().to_owned())
    };
    let (printed, complaint) = (read(&out), read(&err));
    let _ = fs::remove_file(&out);
    let _ = fs::remove_file(&err);
    match ended? {
        Some(status) if status.success() => printed,
        Some(_) => bail!("{}", complaint?.lines().next().unwrap_or("it failed")),
        None => bail!("no answer within {} seconds", limit.as_secs().max(1)),
    }
}

/// Returns `None` if the program is still running after `limit`.
fn wait(child: &mut Child, limit: Duration) -> Result<Option<ExitStatus>> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if started.elapsed() >= limit {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ends a program and what it started. `Child::kill` alone would leave, for example, the helper
/// that `gh` asks for a login.
fn stop(child: &mut Child) {
    let mut killer = killer(child.id());
    killer
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut killer) = killer.spawn() {
        let _ = wait(&mut killer, STOP_LIMIT);
        let _ = killer.kill();
    }
    let _ = child.kill();
    let _ = wait(child, STOP_LIMIT);
}

#[cfg(windows)]
fn killer(id: u32) -> Command {
    // By its full path: `PATH` is not needed for a program of the system.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(std::path::Path::new(&root).join(r"System32\taskkill.exe"));
    command.args(["/T", "/F", "/PID", &id.to_string()]);
    command
}

#[cfg(not(windows))]
fn killer(id: u32) -> Command {
    // The number of the group is that of its first process.
    let mut command = Command::new("/bin/sh");
    command.args(["-c", r#"kill -KILL "-$1""#, "sh", &id.to_string()]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-UPD-008
    #[test]
    fn all_steps_together_stay_within_the_budget() -> Result<()> {
        let step = Duration::from_secs(120);
        assert_eq!(Budget::UNLIMITED.cap(step)?, step);
        let budget = Budget::of(Duration::from_secs(5));
        assert!(budget.cap(step)? <= Duration::from_secs(5));
        assert_eq!(budget.cap(Duration::ZERO)?, Duration::ZERO);
        assert!(Budget::of(Duration::ZERO).cap(step).is_err());
        Ok(())
    }
}
