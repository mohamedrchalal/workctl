//! Output that other programs read and that needs no task: the version and the settings.

#[path = "support/command.rs"]
mod command;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!("workctl-cli-{}-{stamp}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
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
