//! Output that other programs read and that needs no task: the version and the settings.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

/// Tells a copy of this suite which part of a test it plays.
const STEP: &str = "CLI_TEST_STEP";

struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self> {
        Ok(Self(folder::create("workctl-cli")?))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ok(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let out = command::at(Some(dir), program)
        .args(args)
        // A repository around the temporary directory must not be found.
        .env("GIT_CEILING_DIRECTORIES", std::env::temp_dir())
        .output()?;
    ensure!(out.status.success(), "{program} {args:?}: {out:?}");
    Ok(String::from_utf8(out.stdout)?)
}

/// A copy of this suite that runs one test, as a session or a Git hook would start it.
fn again(mut program: Command, test: &str, step: &str) -> Result<()> {
    let out = program
        .args(["--exact", test, "--nocapture"])
        .env(STEP, step)
        .output()?;
    let shown = String::from_utf8_lossy(&out.stdout);
    ensure!(
        out.status.success() && shown.contains("1 passed"),
        "step {step}: {out:?}"
    );
    Ok(())
}

/// The test starts itself with the variables of a session, starts itself again through the shared
/// helper, and looks at what arrived there. A process cannot change its own variables safely.
// @spec WCTL-SELF-002
#[test]
fn child_processes_do_not_see_the_session_that_runs_the_tests() -> Result<()> {
    const TEST: &str = "child_processes_do_not_see_the_session_that_runs_the_tests";
    const SESSION: [&str; 9] = [
        "WORKCTL_CLAIM",
        "WORKCTL_REVIEW",
        "WORKCTL_RELEASE_URL",
        "WORKCTL_HOME",
        "WORKCTL_NOT_INVENTED_YET",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "git_config_global",
    ];
    let own = std::env::current_exe()?;
    match std::env::var(STEP).as_deref() {
        Err(_) => {
            let mut session = command::at(None, &own.to_string_lossy());
            session.envs(SESSION.map(|name| (name, "missing/place")));
            again(session, TEST, "session")
        }
        Ok("session") => {
            for name in SESSION {
                ensure!(std::env::var_os(name).is_some(), "{name} is not set");
            }
            let mut child = command::at(None, &own.to_string_lossy());
            child.env("WORKCTL_FROM_THE_TEST", "1");
            again(child, TEST, "child")
        }
        Ok(_) => {
            let left: Vec<String> = std::env::vars_os()
                .map(|(name, _)| name.to_string_lossy().to_uppercase())
                .filter(|name| name.starts_with("WORKCTL_") || name.starts_with("GIT_"))
                .collect();
            ensure!(left == ["WORKCTL_FROM_THE_TEST"], "{left:?}");
            Ok(())
        }
    }
}

/// Later work gives these options their effect. Whoever passes them already must not be stopped by
/// the parser. Whether `--help` shows them is up to the command that implements them.
// @spec WCTL-INT-006, WCTL-INT-008, WCTL-HAND-001, WCTL-HAND-002, WCTL-HAND-004
// @spec WCTL-LEASE-007, WCTL-GC-005, WCTL-HOOK-001, WCTL-HOOK-002
#[test]
fn every_override_and_identity_option_is_accepted() -> Result<()> {
    const MISUSE: Option<i32> = Some(2);
    let folder = Folder::new()?;
    let code = |line: &str| -> Result<Option<i32>> {
        let out = command::at(Some(&folder.0), WORKCTL)
            .args(line.split(' '))
            .env("GIT_CEILING_DIRECTORIES", std::env::temp_dir())
            .output()?;
        Ok(out.status.code())
    };
    for (command, option) in [
        (
            "integrate heartbeat T-1 --agent a --fence 1",
            "--review r1-ab",
        ),
        (
            "integrate release T-1 --agent a --fence 1",
            "--review r1-ab",
        ),
        (
            "integrate publish T-1 --agent a --fence 1",
            "--review r1-ab",
        ),
        ("integrate verify T-1 --agent a --fence 1", "--review r1-ab"),
        (
            "integrate verify T-1 --agent a --fence 1",
            "--allow-out-of-scope why",
        ),
        ("finish T-1 --agent a --summary s", "--allow-dirty"),
        ("finish T-1 --agent a --summary s", "--allow-empty"),
        ("reopen T-1 --reason why", "--force"),
        ("reopen T-1 --reason why", "--review r1-ab"),
        ("claim T-1 --agent a", "--adopt-branch"),
        ("gc-worktrees", "--include-ignored"),
        ("init", "--hook"),
        ("verify-write", "--hook"),
    ] {
        // There is no repository here, so nothing happens after the options are read.
        ensure!(code(&format!("{command} {option}"))? != MISUSE, "{option}");
        ensure!(
            code(&format!("{command} --no-such-option"))? == MISUSE,
            "{command}"
        );
    }
    ensure!(!folder.0.join(".git").exists());
    Ok(())
}

// @spec WCTL-VER-001
#[test]
fn the_version_and_ledger_format_are_readable_outside_a_repository() -> Result<()> {
    let folder = Folder::new()?;
    let version = env!("CARGO_PKG_VERSION");
    let doc: Value = serde_json::from_str(&ok(&folder.0, WORKCTL, &["version", "--json"])?)?;
    ensure!(doc["version"] == version, "{doc}");
    ensure!(
        doc["ledger_format"].as_i64().is_some_and(|f| f >= 1),
        "{doc}"
    );
    // The updater of earlier versions compares this line.
    for args in ["version", "--version"] {
        ensure!(ok(&folder.0, WORKCTL, &[args])?.trim() == format!("workctl {version}"));
    }
    ensure!(!folder.0.join(".git").exists());
    Ok(())
}

// @spec WCTL-CFG-008, WCTL-CFG-011, WCTL-CFG-012
#[test]
fn review_and_cleanup_settings_are_shown_with_their_origin() -> Result<()> {
    let folder = Folder::new()?;
    let repo = folder.0.as_path();
    ok(repo, "git", &["init", "-q", "-b", "main"])?;
    ok(repo, WORKCTL, &["init"])?;
    let settings = || -> Result<Value> {
        let doc: Value = serde_json::from_str(&ok(repo, WORKCTL, &["config", "--json"])?)?;
        Ok(doc["settings"].clone())
    };
    let shown = settings()?;
    ensure!(shown["self_review"] == json!({"value": true, "source": "profile"}));
    ensure!(shown["disposable_files"] == json!({"value": ["target/**"], "source": "profile"}));

    fs::write(
        repo.join("workctl.toml"),
        "schema_version = 1\nprofile = \"generic\"\nself_review = false\ndisposable_files = []\n",
    )?;
    ok(repo, "git", &["add", "."])?;
    ok(
        repo,
        "git",
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "rules",
        ],
    )?;
    let shown = settings()?;
    ensure!(shown["self_review"] == json!({"value": false, "source": "file"}));
    ensure!(shown["disposable_files"] == json!({"value": [], "source": "file"}));
    let text = ok(repo, WORKCTL, &["config"])?;
    ensure!(
        text.contains("self_review      false  [workctl.toml]"),
        "{text}"
    );
    ensure!(
        text.contains("disposable_files none  [workctl.toml]"),
        "{text}"
    );
    Ok(())
}
