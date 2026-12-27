//! Updates, pins and rollbacks in a disposable install directory. The release is a local folder,
//! so nothing here uses the network.

#[path = "support/command.rs"]
mod command;

use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const INSTALLED: &str = env!("CARGO_PKG_VERSION");
const EXE: &str = std::env::consts::EXE_SUFFIX;

struct Shelf {
    root: PathBuf,
}

impl Drop for Shelf {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn asset(version: &str) -> String {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    format!("workctl-{version}-{os}-{arch}{EXE}")
}

fn hash(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

impl Shelf {
    /// Copies the binary under test into an install directory, as the installer would.
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        // The path becomes part of a URL, so it has no spaces.
        let root =
            std::env::temp_dir().join(format!("workctl-update-{}-{stamp}", std::process::id()));
        fs::create_dir(&root)?;
        let shelf = Self { root };
        fs::create_dir(shelf.root.join("bin"))?;
        fs::copy(WORKCTL, shelf.bin("workctl"))?;
        shelf.set(&json!({}))?;
        Ok(shelf)
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.root.join("bin").join(format!("{name}{EXE}"))
    }

    fn set(&self, settings: &Value) -> Result<()> {
        Ok(fs::write(
            self.root.join("bin/update.json"),
            settings.to_string(),
        )?)
    }

    fn settings(&self) -> Result<Value> {
        let text = fs::read(self.root.join("bin/update.json"))?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// Publishes a small program that calls itself `named` as release `version`, the latest one.
    fn publish(&self, version: &str, named: &str) -> Result<()> {
        let source = self.root.join("program.rs");
        fs::write(
            &source,
            format!("fn main() {{ println!(\"workctl {named}\"); }}"),
        )?;
        let release = self.root.join(format!("release/download/v{version}"));
        fs::create_dir_all(&release)?;
        let program = release.join(asset(version));
        let out = command::at(Some(&self.root), "rustc")
            .args(["--edition", "2024", "-o"])
            .args([&program, &source])
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let sums = format!("{}  {}\n", hash(&fs::read(&program)?), asset(version));
        fs::write(release.join("SHA256SUMS"), &sums)?;
        fs::create_dir_all(self.root.join("release/latest/download"))?;
        fs::write(self.root.join("release/latest/download/SHA256SUMS"), sums)?;
        Ok(())
    }

    fn run(&self, name: &str, args: &[&str]) -> Result<Output> {
        let release = self
            .root
            .join("release")
            .to_string_lossy()
            .replace('\\', "/");
        let url = format!("file:///{}", release.trim_start_matches('/'));
        let program = self.bin(name);
        command::at(Some(&self.root), &program.to_string_lossy())
            .args(args)
            .env("WORKCTL_RELEASE_URL", url)
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .output()
            .with_context(|| format!("launch {name} {args:?}"))
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run("workctl", args)?;
        ensure!(out.status.success(), "{args:?}: {out:?}");
        Ok(String::from_utf8(out.stdout)? + &String::from_utf8_lossy(&out.stderr))
    }

    fn refused(&self, args: &[&str], part: &str) -> Result<()> {
        let out = self.run("workctl", args)?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(
            out.status.code() == Some(1) && error.contains(part),
            "{args:?} should be refused with `{part}`: {error}"
        );
        Ok(())
    }

    fn version(&self, name: &str) -> Result<String> {
        let out = self.run(name, &["--version"])?;
        Ok(String::from_utf8(out.stdout)?
            .trim()
            .replace("workctl ", ""))
    }

    /// Nothing but these files may be left in the install directory.
    fn holds(&self, expected: &[&str]) -> Result<()> {
        let mut found = Vec::new();
        for entry in fs::read_dir(self.root.join("bin"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            // Windows keeps a binary that was running until the next update.
            if !name.starts_with("workctl-old-") {
                found.push(name.trim_end_matches(EXE).to_owned());
            }
        }
        found.sort();
        ensure!(found == expected, "{found:?}");
        Ok(())
    }
}

// @spec WCTL-UPD-001, WCTL-UPD-002, WCTL-UPD-003
#[test]
fn an_update_keeps_the_previous_version_and_can_be_undone() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let shown = shelf.ok(&["update", "--check"])?;
    ensure!(shown.contains("latest     9.9.9"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);

    shelf.ok(&["update"])?;
    ensure!(shelf.version("workctl")? == "9.9.9");
    ensure!(shelf.version("workctl-previous")? == INSTALLED);

    // The new version may be too broken to undo itself, so the previous one can do it.
    let out = shelf.run("workctl-previous", &["update", "--rollback"])?;
    ensure!(out.status.success(), "{out:?}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    ensure!(shelf.version("workctl-previous")? == "9.9.9");
    ensure!(shelf.settings()?["pin"] == INSTALLED);
    shelf.refused(&["update"], "pinned")?;
    ensure!(shelf.version("workctl")? == INSTALLED);

    shelf.ok(&["update", "--unpin"])?;
    shelf.ok(&["update"])?;
    ensure!(shelf.version("workctl")? == "9.9.9");
    shelf.holds(&["update.json", "update.lock", "workctl", "workctl-previous"])
}

// @spec WCTL-UPD-001
#[test]
fn a_download_that_is_not_what_the_release_says_is_never_installed() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.8", "1.2.3")?;
    shelf.refused(&["update"], "calls itself 1.2.3")?;

    shelf.publish("9.9.9", "9.9.9")?;
    let program = shelf
        .root
        .join("release/download/v9.9.9")
        .join(asset("9.9.9"));
    let mut bytes = fs::read(&program)?;
    bytes.push(0);
    fs::write(&program, &bytes)?;
    shelf.refused(&["update"], "does not match its checksum")?;

    // The right checksum of something that is not a program.
    fs::write(&program, "<html>")?;
    let sums = format!("{}  {}\n", hash(b"<html>"), asset("9.9.9"));
    fs::write(shelf.root.join("release/latest/download/SHA256SUMS"), sums)?;
    shelf.refused(&["update"], "does not start")?;

    fs::remove_file(&program)?;
    shelf.refused(&["update"], "could not be downloaded")?;
    shelf.refused(&["update", "--rollback"], "no previous version")?;
    ensure!(shelf.version("workctl")? == INSTALLED);
    shelf.holds(&["update.json", "update.lock", "workctl"])
}

// @spec WCTL-UPD-003
#[test]
fn a_chosen_version_is_installed_and_kept() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("0.0.1", "0.0.1")?;
    shelf.publish("9.9.9", "9.9.9")?;
    shelf.refused(&["update", "--to", "7.7.7"], "could not be downloaded")?;
    ensure!(shelf.settings()?["pin"].is_null());
    shelf.ok(&["update", "--to", "v0.0.1"])?;
    ensure!(shelf.version("workctl")? == "0.0.1");
    ensure!(shelf.settings()?["pin"] == "0.0.1");
    Ok(())
}

// @spec WCTL-UPD-001
#[test]
fn a_copy_that_the_installer_did_not_make_is_left_alone() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    fs::remove_file(shelf.root.join("bin/update.json"))?;
    shelf.refused(&["update"], "not made by the installer")?;
    shelf.holds(&["workctl"])
}

// @spec WCTL-UPD-004
#[test]
fn automatic_updates_are_opt_in_daily_and_stay_in_the_series() -> Result<()> {
    let shelf = Shelf::new()?;
    let mut parts = INSTALLED.split('.');
    let (major, minor) = (
        parts.next().context("major")?,
        parts.next().context("minor")?,
    );
    let next = format!("{major}.{minor}.999");
    let init = ["init", "--create-repo"];

    shelf.publish(&next, &next)?;
    shelf.ok(&init)?;
    ensure!(shelf.version("workctl")? == INSTALLED, "off by default");

    shelf.publish("9.9.9", "9.9.9")?;
    shelf.ok(&["update", "--auto", "on"])?;
    let shown = shelf.ok(&init)?;
    ensure!(shown.contains("9.9.9 is available"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED, "another series");

    shelf.publish(&next, &next)?;
    shelf.ok(&init)?;
    ensure!(shelf.version("workctl")? == INSTALLED, "once a day");

    shelf.set(&json!({"auto": true, "pin": INSTALLED}))?;
    shelf.ok(&init)?;
    ensure!(shelf.version("workctl")? == INSTALLED, "pinned");

    shelf.set(&json!({"auto": true}))?;
    let shown = shelf.ok(&init)?;
    ensure!(shown.contains("--rollback"), "{shown}");
    ensure!(shelf.version("workctl")? == next);
    Ok(())
}

// @spec WCTL-UPD-004
#[test]
fn a_failed_automatic_update_does_not_fail_the_command() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.set(&json!({"auto": true}))?;
    let shown = shelf.ok(&["init", "--create-repo"])?;
    ensure!(shown.contains("automatic update did not happen"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    Ok(())
}
