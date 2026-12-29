//! Programs that an update starts: `curl`, `gh` and other copies of workctl. None of them may keep
//! the user waiting for longer than the update has.

use std::fs::{self, File};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::install::Install;

/// How long [`run`] may take after its limit to end the program and what it started. This is much
/// longer than an idle machine needs. A busy one can take seconds just to start `taskkill`.
pub const STOP_LIMIT: Duration = Duration::from_secs(7);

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

    /// Fails if the time is over.
    pub fn check(self) -> Result<()> {
        self.cap(Duration::MAX).map(drop)
    }
}

/// Runs a program without a terminal and stops it, with everything that it started, after `limit`.
/// Returns its output, or why it failed. Output goes through files, so a full pipe cannot block it.
///
/// On Windows the program still inherits the output handles of workctl, and safe Rust cannot
/// prevent that. Whoever reads the output of workctl through a pipe therefore waits for every
/// program that is left, which is one more reason for [`stop`] to be thorough.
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
    let tree = budget.end.is_some() || cfg!(windows);
    if tree {
        separate(&mut program);
    }
    let ended = program
        .spawn()
        .context("it could not be started")
        .and_then(|mut child| {
            let status = wait(&mut child, limit)?;
            if status.is_none() {
                if tree {
                    stop(&mut child, killer);
                } else {
                    let _ = child.kill();
                    let _ = wait(&mut child, STOP_LIMIT);
                }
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
///
/// The program itself must live until `killer` is done, because what it started is found through
/// it. Nothing here gives up on a `killer` that is still at work: at the limit it is left to finish
/// by itself.
// @spec WCTL-UPD-008
fn stop(child: &mut Child, mut killer: impl FnMut(u32) -> Command) {
    let started = Instant::now();
    let left = || STOP_LIMIT.saturating_sub(started.elapsed());
    loop {
        let mut killer = killer(child.id());
        killer
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let ended = killer
            .spawn()
            .map_err(anyhow::Error::from)
            .and_then(|mut killer| wait(&mut killer, left()));
        match ended {
            Ok(None) => return,
            Ok(Some(status)) if status.success() => break,
            _ => {}
        }
        // Without the program there is no way to find the rest.
        if left().is_zero() || !matches!(child.try_wait(), Ok(None)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = wait(child, left());
}

/// Gives a program a group of its own, so that all of it can be stopped.
///
/// Ctrl+C then ends workctl but not the program. That is accepted only for an update with a time
/// limit. When a person started the update, the program stays in the group of the terminal.
#[cfg(unix)]
fn separate(program: &mut Command) {
    use std::os::unix::process::CommandExt;
    program.process_group(0);
}

/// Windows finds what a program started without any preparation.
#[cfg(not(unix))]
const fn separate(_program: &mut Command) {}

#[cfg(windows)]
fn killer(id: u32) -> Command {
    use std::os::windows::process::CommandExt;
    const HIGH_PRIORITY_CLASS: u32 = 0x80;
    // By its full path: `PATH` is not needed for a program of the system.
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(std::path::Path::new(&root).join(r"System32\taskkill.exe"));
    command
        .args(["/T", "/F", "/PID", &id.to_string()])
        // The update is late already, and often because the machine is busy.
        .creation_flags(HIGH_PRIORITY_CLASS);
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
        assert!(Budget::of(Duration::ZERO).check().is_err());
        budget.check()?;
        Budget::UNLIMITED.check()
    }

    /// Runs a line in the shell of the system.
    fn shell(line: &str) -> Command {
        let (program, option) = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("/bin/sh", "-c")
        };
        let mut command = Command::new(program);
        command.args([option, line]);
        command
    }

    // @spec WCTL-UPD-008
    #[test]
    fn a_program_is_ended_with_what_it_started_even_if_that_fails_once_and_is_slow() -> Result<()> {
        // The shell waits for a second program, which holds the pipe for as long as it lives.
        let mut program = shell(if cfg!(windows) {
            "ping -n 60 127.0.0.1 & exit"
        } else {
            "sleep 60; exit"
        });
        separate(&mut program);
        let mut child = program.stdout(Stdio::piped()).spawn()?;
        let mut pipe = child.stdout.take().context("a pipe")?;
        std::thread::sleep(Duration::from_secs(1));

        let mut attempts = 0;
        let started = Instant::now();
        stop(&mut child, |id| {
            attempts += 1;
            if attempts == 1 {
                shell("exit 1")
            } else if cfg!(windows) {
                shell(&format!(
                    "ping -n 4 127.0.0.1 >nul & taskkill /T /F /PID {id}"
                ))
            } else {
                shell(&format!("sleep 3; kill -KILL -{id}"))
            }
        });
        std::io::copy(&mut pipe, &mut std::io::sink())?;
        let took = started.elapsed();
        assert_eq!(attempts, 2);
        assert!(took < Duration::from_secs(40), "it was left: {took:?}");
        child.wait()?;
        Ok(())
    }
}
