//! Updates, pins, rollbacks and repairs in a disposable install directory. The release is a local
//! folder, so nothing here uses the network.

#[path = "support/command.rs"]
mod command;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/program.rs"]
mod program;
#[path = "support/running.rs"]
mod running;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(debug_assertions)]
use std::time::Instant;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
#[cfg(debug_assertions)]
use minisign::KeyAlgorithm;
use minisign::KeyPair;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use folder::Folder;
use running::Running;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const INSTALLED: &str = env!("CARGO_PKG_VERSION");
const EXE: &str = std::env::consts::EXE_SUFFIX;
/// A release build with the owner's key installs nothing that a test can make.
const CAN_INSTALL: bool = cfg!(debug_assertions) || include_str!("../release-key.pub").is_empty();

/// What `rustc` made of each program, or nothing yet. Many tests publish the same ones. They share
/// the bytes and no file, because Windows does not delete a file that another test is running.
static COMPILED: Mutex<BTreeMap<String, Arc<Mutex<Vec<u8>>>>> = Mutex::new(BTreeMap::new());

struct Shelf {
    root: Folder,
    /// Signs what is published from now on, and is the key that the copies trust.
    key: Option<KeyPair>,
}

/// A version that automatic updates may install.
#[cfg(debug_assertions)]
fn next_in_series() -> Result<String> {
    let (series, _) = INSTALLED.rsplit_once('.').context("three numbers")?;
    Ok(format!("{series}.999"))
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
        // The path becomes part of a URL, so it has no spaces.
        let root = folder::create("workctl-update")?;
        let shelf = Self { root, key: None };
        fs::create_dir(shelf.root.join("bin"))?;
        program::copy(WORKCTL.as_ref(), &shelf.bin("workctl"))?;
        shelf.set(&json!({}))?;
        Ok(shelf)
    }

    /// The same, for copies that trust a key. Release builds do not listen to it.
    #[cfg(debug_assertions)]
    fn signed() -> Result<Self> {
        let mut shelf = Self::new()?;
        shelf.key = Some(KeyPair::generate_unencrypted_keypair(
            KeyAlgorithm::Ed25519,
        )?);
        Ok(shelf)
    }

    /// Makes the install directory as it is after the first installation, once more.
    ///
    /// With a link to one copy for each shelf, because Windows scans every new copy for viruses when
    /// it starts, which is most of the time that such a test takes. An update never writes into an
    /// existing binary.
    fn reset(&self) -> Result<()> {
        let original = self.root.join("installed");
        if !original.exists() {
            program::copy(WORKCTL.as_ref(), &original)?;
        }
        fs::remove_dir_all(self.root.join("bin"))?;
        fs::create_dir(self.root.join("bin"))?;
        fs::hard_link(&original, self.bin("workctl"))?;
        self.set(&json!({}))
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

    /// Makes the version that was installed before the copy under test.
    #[cfg(debug_assertions)]
    fn older(&self, to: &Path) -> Result<()> {
        self.compile("println!(\"workctl 0.0.1\");", to)
    }

    /// Puts a program in place, made from the body of its `main`.
    fn compile(&self, body: &str, to: &Path) -> Result<()> {
        let known = Arc::clone(
            COMPILED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(body.to_owned())
                .or_default(),
        );
        // Whoever needs the same program waits here for the compiler.
        let mut program = known.lock().unwrap_or_else(PoisonError::into_inner);
        if program.is_empty() {
            *program = self.build(body)?;
        }
        executable::write(to, &*program)
    }

    fn build(&self, body: &str) -> Result<Vec<u8>> {
        // Windows compilers put a file for debuggers beside the program.
        let source = self.root.join("program.rs");
        let built = self.root.join(format!("program{EXE}"));
        fs::write(&source, format!("fn main() {{ {body} }}"))?;
        let out = command::at(Some(&self.root), "rustc")
            .args(["--edition", "2024", "-o"])
            .args([&built, &source])
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(fs::read(built)?)
    }

    /// Publishes a small program that calls itself `named` as release `version`, the latest one.
    fn publish(&self, version: &str, named: &str) -> Result<()> {
        self.publish_program(version, &format!("println!(\"workctl {named}\");"))
    }

    fn publish_program(&self, version: &str, body: &str) -> Result<()> {
        let release = self.release(version);
        fs::create_dir_all(&release)?;
        let program = release.join(asset(version));
        self.compile(body, &program)?;
        let sums = format!("{}  {}\n", hash(&fs::read(&program)?), asset(version));
        fs::write(release.join("SHA256SUMS"), &sums)?;
        if let Some(key) = &self.key {
            self.sign(version, key, &sums)?;
        }
        fs::create_dir_all(self.root.join("release/latest/download"))?;
        fs::write(self.root.join("release/latest/download/SHA256SUMS"), sums)?;
        Ok(())
    }

    fn release(&self, version: &str) -> PathBuf {
        self.root.join(format!("release/download/v{version}"))
    }

    /// Puts a signature of `sums` into a release.
    fn sign(&self, version: &str, key: &KeyPair, sums: &str) -> Result<()> {
        let signature = minisign::sign(None, &key.sk, sums.as_bytes(), None, None)?;
        Ok(fs::write(
            self.release(version).join("SHA256SUMS.minisig"),
            signature.to_string(),
        )?)
    }

    /// Prepares an installed copy that knows only the local release.
    fn command(&self, name: &str) -> Command {
        let release = self
            .root
            .join("release")
            .to_string_lossy()
            .replace('\\', "/");
        let url = format!("file:///{}", release.trim_start_matches('/'));
        let program = self.bin(name);
        let key = self.key.as_ref().map(|key| key.pk.to_base64());
        let mut command = command::at(Some(&self.root), &program.to_string_lossy());
        command
            .env("WORKCTL_RELEASE_URL", url)
            // Whatever key this was built with. Only debug builds listen to it.
            .env("WORKCTL_FIXTURE_RELEASE_KEY", key.unwrap_or_default())
            .env("GIT_CEILING_DIRECTORIES", &*self.root);
        command
    }

    fn run(&self, name: &str, args: &[&str]) -> Result<Output> {
        Ok(self.command(name).args(args).output()?)
    }

    /// Runs a command that a crash ends at `point`. Returns whether it got there.
    #[cfg(debug_assertions)]
    fn crash(&self, name: &str, args: &[&str], point: &str) -> Result<bool> {
        let mut command = self.command(name);
        let out = command
            .args(args)
            .env("WORKCTL_FIXTURE_FAULT", point)
            .output()?;
        ensure!(
            matches!(out.status.code(), Some(0 | 86)),
            "{point}: {out:?}"
        );
        Ok(out.status.code() == Some(86))
    }

    /// Repeats a command until it says that it is done, as a person would. Before that, each run
    /// ends at `point`, if it gets there. Returns what the last one printed.
    #[cfg(debug_assertions)]
    fn insist(&self, args: &[&str], point: &str) -> Result<String> {
        for _ in 0..8 {
            let mut command = self.command(self.survivor()?);
            let out = command
                .args(args)
                .env("WORKCTL_FIXTURE_FAULT", point)
                .output()?;
            ensure!(matches!(out.status.code(), Some(0 | 86)), "{out:?}");
            let shown = String::from_utf8(out.stdout)?;
            let said = ["is finished: ", "is back to ", "is now ", "Updated "];
            if out.status.success() || said.iter().any(|part| shown.contains(part)) {
                return Ok(shown);
            }
        }
        anyhow::bail!("{args:?} never ends with stops at {point}")
    }

    /// Makes `update.json` what a version leaves that does not record its changes.
    #[cfg(debug_assertions)]
    fn forget_change(&self) -> Result<()> {
        let mut settings = self.settings()?;
        let known = settings.as_object_mut().context("an object")?;
        ensure!(known.remove("change").is_some(), "no change is on record");
        self.set(&settings)
    }

    /// Names a binary that is the copy under test, whichever name it has at the moment.
    #[cfg(debug_assertions)]
    fn survivor(&self) -> Result<&'static str> {
        for name in ["workctl", "workctl-previous", "workctl-older"] {
            if self.bin(name).exists() && self.version(name)? == INSTALLED {
                return Ok(name);
            }
        }
        anyhow::bail!("no copy of {INSTALLED} is left")
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        self.ok_by("workctl", args)
    }

    fn ok_by(&self, name: &str, args: &[&str]) -> Result<String> {
        let out = self.run(name, args)?;
        ensure!(out.status.success(), "{args:?}: {out:?}");
        Ok(String::from_utf8(out.stdout)? + &String::from_utf8_lossy(&out.stderr))
    }

    fn refused(&self, args: &[&str], part: &str) -> Result<()> {
        self.refused_by("workctl", args, part)
    }

    fn refused_by(&self, name: &str, args: &[&str], part: &str) -> Result<()> {
        let out = self.run(name, args)?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(
            out.status.code() == Some(1) && error.contains(part),
            "{args:?} should be refused with `{part}`: {error}"
        );
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(self.root.join("bin"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            found.push(name.trim_end_matches(EXE).to_owned());
        }
        found.sort();
        Ok(found)
    }

    fn version(&self, name: &str) -> Result<String> {
        let out = self.run(name, &["--version"])?;
        Ok(String::from_utf8(out.stdout)?
            .trim()
            .replace("workctl ", ""))
    }

    /// Nothing but these files may be left in the install directory.
    fn holds(&self, expected: &[&str]) -> Result<()> {
        let mut found = self.names()?;
        // Windows keeps a binary that was running until the next update.
        found.retain(|name| !name.starts_with("workctl-old-"));
        ensure!(found == expected, "{found:?}");
        Ok(())
    }
}

/// The tests of this file run at the same time, and each one starts copies that it has just made.
#[cfg(unix)]
#[test]
fn a_new_copy_starts_while_other_tests_start_programs() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let shelf = Shelf::new()?;
    let copy = shelf.bin("copy");
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = command::at(None, "true").status();
                }
            });
        }
        let result = (0..200).try_for_each(|_| -> Result<()> {
            program::copy("/bin/sh".as_ref(), &copy)?;
            let status = command::at(None, &copy.to_string_lossy())
                .args(["-c", "exit 0"])
                .status()?;
            ensure!(status.success(), "{status}");
            Ok(fs::remove_file(&copy)?)
        });
        done.store(true, Ordering::Relaxed);
        result
    })
}

// @spec WCTL-UPD-001, WCTL-UPD-002, WCTL-UPD-003
#[test]
fn an_update_keeps_the_previous_version_and_can_be_undone() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let shown = shelf.ok(&["update", "--check"])?;
    ensure!(shown.contains("latest     9.9.9"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);

    shelf.ok(&["update"])?;
    ensure!(shelf.version("workctl")? == "9.9.9");
    ensure!(shelf.version("workctl-previous")? == INSTALLED);

    // Also from the previous version, an installed one is not installed again.
    let out = shelf.run("workctl-previous", &["update"])?;
    let shown = String::from_utf8_lossy(&out.stdout);
    ensure!(shown.contains("9.9.9 is up to date"), "{out:?}");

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
    if !CAN_INSTALL {
        return Ok(());
    }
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

// @spec WCTL-UPD-003, WCTL-UPD-007
#[test]
fn a_chosen_version_is_installed_and_kept() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    shelf.publish("0.0.1", "0.0.1")?;
    shelf.publish("9.9.9", "9.9.9")?;
    shelf.refused(&["update", "--to", "7.7.7"], "could not be downloaded")?;
    ensure!(shelf.settings()?["pin"].is_null());
    let shown = shelf.ok(&["update", "--to", "v0.0.1"])?;
    ensure!(
        shown.contains("0.0.1 does not report a ledger format"),
        "{shown}"
    );
    ensure!(shelf.version("workctl")? == "0.0.1");
    ensure!(shelf.settings()?["pin"] == "0.0.1");

    // Going back is also a change of version. The same format needs no word.
    shelf.reset()?;
    let format = shelf.ok(&["version", "--json"])?;
    let format: Value = serde_json::from_str(&format)?;
    let format = format["ledger_format"].as_i64().context("a format")?;
    for (reports, part) in [(format, None), (format + 1, Some("raises the format"))] {
        let report = json!({"version": "9.9.8", "ledger_format": reports}).to_string();
        let body = format!(
            "if std::env::args().nth(1).as_deref() == Some(\"version\") {{ println!(\"{{}}\", {report:?}); }} else {{ println!(\"workctl 9.9.8\"); }}"
        );
        shelf.compile(&body, &shelf.bin("workctl-previous"))?;
        let shown = shelf.ok(&["update", "--rollback"])?;
        ensure!(
            part.map_or_else(|| !shown.contains("Note"), |part| shown.contains(part)),
            "{shown}"
        );
        ensure!(shelf.version("workctl")? == "9.9.8", "it is not refused");
        shelf.reset()?;
    }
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
#[cfg(debug_assertions)] // Automatic updates need a signature, and only debug builds accept ours.
#[test]
fn automatic_updates_are_opt_in_daily_and_stay_in_the_series() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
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
#[cfg(debug_assertions)]
#[test]
fn a_failed_automatic_update_does_not_fail_the_command() -> Result<()> {
    let shelf = Shelf::signed()?;
    shelf.set(&json!({"auto": true}))?;
    let shown = shelf.ok(&["init", "--create-repo"])?;
    ensure!(shown.contains("automatic update did not happen"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    Ok(())
}

// @spec WCTL-UPD-011
#[cfg(debug_assertions)]
#[test]
fn a_copy_with_a_key_installs_only_signed_releases() -> Result<()> {
    let shelf = Shelf::signed()?;
    let key = shelf.key.as_ref().context("a key")?;
    let next = next_in_series()?;
    shelf.publish(&next, &next)?;
    let sums = fs::read_to_string(shelf.release(&next).join("SHA256SUMS"))?;
    let shown = shelf.ok(&["update", "--check"])?;
    ensure!(shown.contains("signature  valid"), "{shown}");

    let unchanged = |part: &str| -> Result<()> {
        shelf.refused(&["update"], part)?;
        shelf.refused(&["update", "--to", &next], part)?;
        ensure!(shelf.settings()?["pin"].is_null());
        shelf.set(&json!({"auto": true}))?;
        let shown = shelf.ok(&["init", "--create-repo"])?;
        ensure!(shown.contains("no valid signature"), "{shown}");
        shelf.set(&json!({}))?;
        let shown = shelf.ok(&["update", "--check"])?;
        ensure!(shown.contains("signature  refused"), "{shown}");
        ensure!(shelf.version("workctl")? == INSTALLED);
        shelf.holds(&["update.json", "update.lock", "workctl"])
    };
    let other = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)?;
    shelf.sign(&next, &other, &sums)?;
    unchanged("another key")?;
    shelf.sign(&next, key, "the list of another release")?;
    unchanged("does not belong")?;
    fs::write(shelf.release(&next).join("SHA256SUMS.minisig"), "<html>")?;
    unchanged("not one that minisign makes")?;
    fs::remove_file(shelf.release(&next).join("SHA256SUMS.minisig"))?;
    unchanged("no valid signature")?;

    // A version of another series is only announced, and that needs a signature as well.
    shelf.publish("9.9.9", "9.9.9")?;
    fs::remove_file(shelf.release("9.9.9").join("SHA256SUMS.minisig"))?;
    shelf.set(&json!({"auto": true}))?;
    let shown = shelf.ok(&["init", "--create-repo"])?;
    ensure!(shown.contains("no valid signature"), "{shown}");
    ensure!(!shown.contains("is available"), "{shown}");
    shelf.set(&json!({}))?;

    shelf.publish(&next, &next)?;
    let shown = shelf.ok(&["update"])?;
    ensure!(!shown.contains("damage only"), "{shown}");
    ensure!(shelf.version("workctl")? == next);
    Ok(())
}

// @spec WCTL-UPD-012
#[test]
fn a_copy_without_a_key_checks_for_damage_only_and_never_updates_by_itself() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    let (series, _) = INSTALLED.rsplit_once('.').context("three numbers")?;
    let next = format!("{series}.999");
    shelf.publish(&next, &next)?;
    shelf.refused(&["update", "--auto", "on"], "has no signing key")?;
    ensure!(shelf.settings()?["auto"].is_null());

    // Turned on by an earlier version.
    shelf.set(&json!({"auto": true}))?;
    let init = ["init", "--create-repo"];
    let shown = shelf.ok(&init)?;
    ensure!(shown.contains("has no signing key"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    let shown = shelf.ok(&init)?;
    ensure!(!shown.contains("signing key"), "once a day: {shown}");
    let shown = shelf.ok(&["update", "--check"])?;
    ensure!(shown.contains("on, but idle"), "{shown}");
    shelf.ok(&["update", "--auto", "off"])?;

    let shown = shelf.ok(&["update"])?;
    ensure!(shown.contains("checked for damage only"), "{shown}");
    ensure!(shelf.version("workctl")? == next);
    Ok(())
}

// @spec WCTL-UPD-010
#[test]
fn a_damaged_settings_file_names_the_way_out_and_affects_only_updates() -> Result<()> {
    let shelf = Shelf::new()?;
    let settings = shelf.root.join("bin").join("update.json");
    fs::write(&settings, "{\"auto\": tru")?;
    let actions: [&[&str]; 6] = [
        &[],
        &["--check"],
        &["--to", INSTALLED],
        &["--rollback"],
        &["--unpin"],
        &["--auto", "off"],
    ];
    for action in actions {
        let args = [&["update"], action].concat();
        shelf.refused(&args, "update.json is damaged: ")?;
        shelf.refused(&args, "run the installer again")?;
    }
    shelf.ok(&["init", "--create-repo"])?;

    // The way out that the message names.
    fs::write(&settings, "{}")?;
    shelf.ok(&["update", "--unpin"])?;
    fs::remove_file(&settings)?;
    fs::create_dir(&settings)?;
    shelf.refused(&["update", "--unpin"], "update.json cannot be read")
}

/// Stops an update after every step, and the repair as well, on the first and on later updates.
// @spec WCTL-UPD-005, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_update_stopped_at_any_step_is_repaired_by_whichever_copy_is_left() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let before = shelf.root.join("before");
    shelf.older(&before)?;
    for point in [
        "update-previous-aside",
        "update-current-kept",
        "update-installed",
    ] {
        for (later, stop_repair) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("{point}, later {later}, repair stopped {stop_repair}");
            shelf.reset()?;
            if later {
                program::copy(&before, &shelf.bin("workctl-previous"))?;
            }
            ensure!(shelf.crash("workctl", &["update"], point)?, "{case}");
            let finished = point == "update-installed";
            let open = later || point == "update-current-kept";
            if stop_repair {
                let args = ["update", "--check"];
                let stopped = shelf.crash(shelf.survivor()?, &args, "update-repair-step")?;
                ensure!(stopped == open, "{case}");
            }

            let out = shelf.run(shelf.survivor()?, &["update", "--check"])?;
            let shown = String::from_utf8_lossy(&out.stdout);
            ensure!(out.status.success(), "{case}: {out:?}");
            if open && !stop_repair {
                let outcome = if finished { "finished" } else { "undone" };
                let expected = format!("An interrupted update was {outcome}");
                ensure!(shown.contains(&expected), "{case}: {shown}");
            }
            let (now, previous) = match (finished, later) {
                (true, _) => ("9.9.9", Some(INSTALLED)),
                (false, true) => (INSTALLED, Some("0.0.1")),
                (false, false) => (INSTALLED, None),
            };
            ensure!(shelf.version("workctl")? == now, "{case}");
            let mut expected = vec!["update.json", "update.lock", "workctl"];
            if let Some(previous) = previous {
                ensure!(shelf.version("workctl-previous")? == previous, "{case}");
                expected.push("workctl-previous");
            }
            shelf.holds(&expected).context(case)?;
        }
    }
    Ok(())
}

// @spec WCTL-UPD-002, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_rollback_does_not_go_back_twice_after_a_repair() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let rollback = ["update", "--rollback"];
    shelf.crash("workctl", &["update"], "update-current-kept")?;
    shelf.refused_by(
        "workctl-previous",
        &rollback,
        "there is no previous version",
    )?;
    ensure!(shelf.version("workctl")? == INSTALLED);
    shelf.refused(&rollback, "no previous version")?;

    shelf.older(&shelf.bin("workctl-previous"))?;
    shelf.crash("workctl", &["update"], "update-current-kept")?;
    shelf.refused_by("workctl-previous", &rollback, "to go back further")?;
    ensure!(shelf.version("workctl")? == INSTALLED);
    shelf.ok(&rollback)?;
    ensure!(shelf.version("workctl")? == "0.0.1");
    ensure!(shelf.version("workctl-previous")? == INSTALLED);

    // The new version is in place here, so there is something to go back from.
    shelf.reset()?;
    shelf.older(&shelf.bin("workctl-previous"))?;
    shelf.crash("workctl", &["update"], "update-installed")?;
    let out = shelf.run("workctl-previous", &rollback)?;
    ensure!(out.status.success(), "{out:?}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    ensure!(shelf.version("workctl-previous")? == "9.9.9");
    Ok(())
}

/// Every place where a change of version can stop, in order.
#[cfg(debug_assertions)]
const STOPS: [&str; 6] = [
    "update-change-recorded",
    "update-previous-aside",
    "update-current-kept",
    "update-installed",
    "update-swapped",
    "update-change-closed",
];

/// Tests an install directory after two updates, for each place where a change can stop and each of
/// the places where the command after it stops.
#[cfg(debug_assertions)]
fn after_each_stop(
    shelf: &Shelf,
    args: &[&str],
    seconds: &[&str],
    mut test: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let before = shelf.root.join("before");
    if !before.exists() {
        shelf.older(&before)?;
    }
    for point in STOPS {
        for second in seconds {
            shelf.reset()?;
            fs::hard_link(&before, shelf.bin("workctl-previous"))?;
            ensure!(shelf.crash("workctl", args, point)?, "{point}");
            test(second).with_context(|| format!("{args:?}, {point}, then {second}"))?;
            shelf.holds(&["update.json", "update.lock", "workctl", "workctl-previous"])?;
            let settings = shelf.settings()?;
            ensure!(settings["change"].is_null(), "{point}: {settings}");
        }
    }
    Ok(())
}

/// Whoever repeats a command until it says that it worked has the version that it was for, with the
/// pin that belongs to it.
#[cfg(debug_assertions)]
fn reaches_its_version(args: &[&str], version: &str, pin: Option<&str>) -> Result<()> {
    let seconds = ["", "update-repair-step", "update-change-closed"];
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    after_each_stop(&shelf, args, &seconds, |second| {
        // At the last stop, the first run had already said so.
        if shelf.settings()?.get("change").is_some() {
            shelf.insist(args, second)?;
        }
        let found = shelf.version("workctl")?;
        ensure!(found == version, "{found}");
        ensure!(shelf.version("workctl-previous")? == INSTALLED);
        ensure!(shelf.settings()?["pin"].as_str() == pin);
        Ok(())
    })
}

/// Checks what other commands left of a change that is `open`, and then repeats it.
#[cfg(debug_assertions)]
fn still_reaches(shelf: &Shelf, args: &[&str], version: &str, open: bool) -> Result<()> {
    let (now, settings) = (shelf.version("workctl")?, shelf.settings()?);
    ensure!(
        now == version || (open && now == INSTALLED),
        "{now}, {settings}"
    );
    let pin = (now == version).then_some(version);
    ensure!(settings["pin"].as_str() == pin, "{now}, {settings}");
    ensure!(settings.get("change").is_some() == open, "{settings}");
    // The user knows how it ended if it is not open.
    if open {
        shelf.insist(args, "")?;
    }
    ensure!(shelf.version("workctl")? == version);
    ensure!(shelf.version("workctl-previous")? == INSTALLED);
    ensure!(shelf.settings()?["pin"] == version);
    Ok(())
}

/// In particular, it does not lead back to the version that the user wanted to leave.
// @spec WCTL-UPD-002, WCTL-UPD-003, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_rollback_repeated_after_any_stop_reaches_its_version_and_pin() -> Result<()> {
    reaches_its_version(&["update", "--rollback"], "0.0.1", Some("0.0.1"))
}

// @spec WCTL-UPD-003, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_chosen_version_repeated_after_any_stop_is_reached_and_kept() -> Result<()> {
    reaches_its_version(&["update", "--to", "9.9.9"], "9.9.9", Some("9.9.9"))
}

// @spec WCTL-UPD-003, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_update_repeated_after_any_stop_is_reached_without_a_pin() -> Result<()> {
    reaches_its_version(&["update"], "9.9.9", None)
}

/// Another terminal can look, or turn automatic updates off, before the user repeats the command.
/// The version and the pin belong together then, and the repeated command still does what it is for.
// @spec WCTL-UPD-003, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_command_that_chooses_no_version_leaves_the_interrupted_one_open() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let cases: [(&[&str], &str); 2] = [
        (&["update", "--rollback"], "0.0.1"),
        (&["update", "--to", "9.9.9"], "9.9.9"),
    ];
    for (args, version) in cases {
        after_each_stop(&shelf, args, &["update-repair-step"], |second| {
            let open = shelf.settings()?.get("change").is_some();
            for point in [second, second, second, ""] {
                shelf.crash(shelf.survivor()?, &["update", "--check"], point)?;
            }
            shelf.ok_by(shelf.survivor()?, &["update", "--auto", "off"])?;
            if shelf.settings()?["pin"].is_string() {
                shelf.refused_by(shelf.survivor()?, &["update"], "is pinned to")?;
            }
            still_reaches(&shelf, args, version, open)
        })?;
    }
    Ok(())
}

/// Repeats `update --rollback` until it says how it ended, as a person would. Before that, each run
/// ends at `point`, if it gets there. Returns whether it went back.
#[cfg(debug_assertions)]
fn roll_back_once(shelf: &Shelf, point: &str) -> Result<bool> {
    for _ in 0..8 {
        let mut command = shelf.command(shelf.survivor()?);
        command.args(["update", "--rollback"]);
        let out = command.env("WORKCTL_FIXTURE_FAULT", point).output()?;
        let shown = String::from_utf8_lossy(&out.stdout);
        let error = String::from_utf8_lossy(&out.stderr);
        if shown.contains(&format!("is back to {INSTALLED}")) {
            return Ok(true);
        }
        let state = format!("nothing was rolled back, because `workctl` is {INSTALLED}");
        if error.contains(&state) {
            let state = format!("has not installed workctl 9.9.9. `workctl` is {INSTALLED}");
            ensure!(shown.contains(&state), "{shown}");
            return Ok(false);
        }
        ensure!(out.status.code() == Some(86), "{out:?}");
    }
    anyhow::bail!("the rollback never ends with stops at {point}")
}

/// A rollback after an interrupted update goes back exactly one version, or says why it does not.
/// If it is interrupted before it has said either, the repeated one does not go further.
// @spec WCTL-UPD-002, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_rollback_after_an_update_stopped_anywhere_never_goes_too_far() -> Result<()> {
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let seconds = ["", "update-repair-step", "update-change-closed"];
    for args in [&["update"][..], &["update", "--to", "9.9.9"]] {
        after_each_stop(&shelf, args, &seconds, |second| {
            let (previous, pin) = if roll_back_once(&shelf, second)? {
                ("9.9.9", Some(INSTALLED))
            } else {
                ("0.0.1", None)
            };
            let found = shelf.version("workctl")?;
            ensure!(found == INSTALLED, "{found}");
            ensure!(shelf.version("workctl-previous")? == previous);
            ensure!(shelf.settings()?["pin"].as_str() == pin);
            Ok(())
        })?;
    }
    Ok(())
}

/// The version before this one left no record, so the files are all there is. They do not tell a
/// rollback from an update, and a repeated rollback must still not swap back.
// @spec WCTL-UPD-002, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn a_rollback_that_was_interrupted_without_a_record_is_left_to_the_user() -> Result<()> {
    let shelf = Shelf::new()?;
    let rollback = ["update", "--rollback"];
    shelf.older(&shelf.bin("workctl-previous"))?;
    shelf.set(&json!({"auto": false, "pin": null, "checked_at": 12}))?;
    ensure!(shelf.crash("workctl", &rollback, "update-installed")?);
    ensure!(shelf.version("workctl")? == "0.0.1");
    shelf.forget_change()?;

    shelf.refused_by("workctl-previous", &rollback, "`workctl` is 0.0.1")?;
    ensure!(shelf.version("workctl")? == "0.0.1");
    ensure!(shelf.version("workctl-previous")? == INSTALLED);
    ensure!(shelf.settings()?["pin"].is_null());

    // It may have been an update to a version that was rolled back before, so this is possible.
    let out = shelf.run("workctl-previous", &rollback)?;
    ensure!(out.status.success(), "{out:?}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    ensure!(shelf.settings()?["checked_at"] == 12);
    Ok(())
}

/// Any agent can run `init` or `finish` before the user repeats an interrupted command. The update
/// after it keeps the pin, installs nothing, and leaves the command to be repeated.
// @spec WCTL-UPD-003, WCTL-UPD-004, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_automatic_update_leaves_an_interrupted_choice_to_the_user() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    shelf.publish("0.0.2", "0.0.2")?;
    shelf.publish(&next, &next)?;
    let cases: [(&[&str], &str); 2] = [
        (&["update", "--rollback"], "0.0.1"),
        (&["update", "--to", "0.0.2"], "0.0.2"),
    ];
    for (args, version) in cases {
        after_each_stop(&shelf, args, &[""], |_| {
            let open = shelf.settings()?.get("change").is_some();
            // On two days.
            for _ in 0..2 {
                let mut settings = shelf.settings()?;
                settings["auto"] = json!(true);
                settings["checked_at"] = json!(0);
                let pinned = settings["pin"].is_string();
                shelf.set(&settings)?;
                let shown = shelf.ok_by(shelf.survivor()?, &["init", "--create-repo"])?;
                let finished = format!("is finished: `workctl` is {version}");
                let waits = "Repeat the command to get that version and stay on it";
                let told = shown.contains(&finished) || shown.contains(waits);
                ensure!(told != pinned, "{shown}");
            }
            still_reaches(&shelf, args, version, open)
        })?;
    }
    Ok(())
}

/// Whoever does not want the interrupted version after all is not stuck with it.
// @spec WCTL-UPD-003, WCTL-UPD-004, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn unpin_drops_an_interrupted_rollback_and_automatic_updates_go_on() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    shelf.publish(&next, &next)?;
    shelf.set(&json!({"auto": true}))?;
    shelf.older(&shelf.bin("workctl-previous"))?;
    let rollback = ["update", "--rollback"];
    ensure!(shelf.crash("workctl", &rollback, "update-previous-aside")?);
    let shown = shelf.ok_by("workctl", &["init", "--create-repo"])?;
    ensure!(
        shown.contains("or run `workctl update --unpin`. Until then"),
        "{shown}"
    );
    ensure!(shelf.version("workctl")? == INSTALLED);

    shelf.ok(&["update", "--unpin"])?;
    ensure!(shelf.settings()?.get("change").is_none());
    shelf.set(&json!({"auto": true}))?;
    let shown = shelf.ok(&["init", "--create-repo"])?;
    ensure!(!shown.contains("interrupted"), "{shown}");
    ensure!(shelf.version("workctl")? == next);
    Ok(())
}

/// Nobody has to have run a command for it, so the note names none.
// @spec WCTL-UPD-004, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_interrupted_automatic_update_is_not_reported_as_a_command() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    shelf.publish(&next, &next)?;
    shelf.set(&json!({"auto": true}))?;
    let init = ["init", "--create-repo"];
    ensure!(shelf.crash("workctl", &init, "update-installed")?);
    let shown = shelf.ok_by("workctl-previous", &["update", "--check"])?;
    let expected = format!("The interrupted update is finished: `workctl` is {next}");
    ensure!(shown.contains(&expected), "{shown}");
    ensure!(shelf.settings()?.get("change").is_none());
    Ok(())
}

/// Without the repair, a swap would begin by replacing the only copy of the version before.
// @spec WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_automatic_update_first_repairs_an_interrupted_one() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    let latest = shelf.root.join("release/latest");
    let hidden = shelf.root.join("release/hidden");
    let init = |name: &str| -> Result<String> {
        shelf.set(&json!({"auto": true}))?;
        let out = shelf.run(name, &["init", "--create-repo"])?;
        ensure!(out.status.success(), "{out:?}");
        Ok(String::from_utf8(out.stderr)?)
    };
    shelf.publish(&next, &next)?;
    let before = shelf.root.join("before");
    shelf.older(&before)?;
    // The last state is what Unix leaves at `update-current-kept`: all three, and two are the same.
    for point in ["update-previous-aside", "update-current-kept", "all three"] {
        shelf.reset()?;
        if point == "all three" {
            program::copy(&shelf.bin("workctl"), &shelf.bin("workctl-previous"))?;
            program::copy(&before, &shelf.bin("workctl-older"))?;
        } else {
            program::copy(&before, &shelf.bin("workctl-previous"))?;
            ensure!(shelf.crash("workctl", &["update"], point)?, "{point}");
        }

        // Nothing can be downloaded, so only the repair changes the files.
        fs::rename(&latest, &hidden)?;
        let shown = init(shelf.survivor()?)?;
        fs::rename(&hidden, &latest)?;
        let repaired = shown.contains("note: An interrupted update was undone");
        ensure!(repaired, "{point}: {shown}");
        ensure!(shown.contains("did not happen"), "{point}: {shown}");
        ensure!(shelf.version("workctl")? == INSTALLED, "{point}");
        ensure!(shelf.version("workctl-previous")? == "0.0.1", "{point}");

        let shown = init("workctl")?;
        ensure!(!shown.contains("interrupted"), "{point}: {shown}");
        ensure!(shelf.version("workctl")? == next, "{point}: {shown}");
        ensure!(shelf.version("workctl-previous")? == INSTALLED, "{point}");
        shelf.holds(&["update.json", "update.lock", "workctl", "workctl-previous"])?;
    }
    Ok(())
}

/// The usual case: one command repairs and updates.
// @spec WCTL-UPD-004, WCTL-UPD-006
#[cfg(debug_assertions)]
#[test]
fn an_automatic_update_goes_on_after_the_repair() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    shelf.publish(&next, &next)?;
    shelf.older(&shelf.bin("workctl-previous"))?;
    shelf.crash("workctl", &["update"], "update-current-kept")?;
    shelf.set(&json!({"auto": true}))?;
    let out = shelf.run(shelf.survivor()?, &["init", "--create-repo"])?;
    let shown = String::from_utf8_lossy(&out.stderr);
    ensure!(
        shown.contains("An interrupted update was undone"),
        "{out:?}"
    );
    ensure!(shelf.version("workctl")? == next);
    ensure!(shelf.version("workctl-previous")? == INSTALLED);
    Ok(())
}

// @spec WCTL-UPD-006
#[test]
fn a_check_does_not_repair_what_another_process_may_be_doing() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    fs::rename(shelf.bin("workctl"), shelf.bin("workctl-previous"))?;
    let lock = fs::File::create(shelf.root.join("bin/update.lock"))?;
    lock.lock()?;
    let check = ["update", "--check"];
    let out = shelf.run("workctl-previous", &check)?;
    ensure!(out.status.success(), "{out:?}");
    ensure!(!shelf.bin("workctl").exists());
    shelf.refused_by("workctl-previous", &["update"], "another update is running")?;
    drop(lock);
    let out = shelf.run("workctl-previous", &check)?;
    let shown = String::from_utf8_lossy(&out.stdout);
    ensure!(shown.contains("workctl-previous became workctl"), "{out:?}");
    shelf.holds(&["update.json", "update.lock", "workctl"])
}

/// A dashboard can run for days, and an update must not wait for it.
// @spec WCTL-UPD-005, WCTL-UPD-006
#[test]
fn a_replaced_copy_that_is_still_running_does_not_block_updates() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    shelf.compile(
        "if std::env::args().count() > 1 { std::thread::sleep(std::time::Duration::from_secs(600)); }",
        &shelf.bin("workctl-previous"),
    )?;
    let mut dashboard = shelf.command("workctl-previous");
    let running = Running(dashboard.arg("wait").spawn()?);
    // Without fault points, in a release build, this is an update that nothing interrupts.
    let mut update = shelf.command("workctl");
    update
        .arg("update")
        .env("WORKCTL_FIXTURE_FAULT", "update-installed");
    let out = update.output()?;
    ensure!(
        shelf.bin("workctl-older").exists() == cfg!(debug_assertions),
        "{out:?}"
    );
    for _ in 0..2 {
        let out = shelf.run("workctl-previous", &["update", "--rollback"])?;
        ensure!(out.status.success(), "{out:?}");
        shelf.ok(&["update", "--unpin"])?;
        shelf.ok(&["update"])?;
        ensure!(shelf.version("workctl")? == "9.9.9");
        ensure!(shelf.version("workctl-previous")? == INSTALLED);
        shelf.holds(&["update.json", "update.lock", "workctl", "workctl-previous"])?;
    }
    let aside = shelf.names()?.len() - 4;
    ensure!(aside == usize::from(cfg!(windows)), "{:?}", shelf.names()?);

    drop(running);
    shelf.run("workctl-previous", &["update", "--unpin"])?;
    ensure!(shelf.names()?.len() == 4, "{:?}", shelf.names()?);
    Ok(())
}

// @spec WCTL-UPD-009
#[test]
fn update_actions_at_the_same_time_do_not_share_files() -> Result<()> {
    if !CAN_INSTALL {
        return Ok(());
    }
    let shelf = Shelf::new()?;
    shelf.publish("9.9.9", "9.9.9")?;
    let bin = shelf.root.join("bin");
    // From a check that is running, and from two processes that died.
    for name in ["update-1.sums", "update-2.sums"] {
        fs::write(bin.join(name), "busy")?;
    }
    let old = SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    fs::File::options()
        .write(true)
        .open(bin.join("update-2.sums"))?
        .set_modified(old)?;
    fs::write(shelf.bin("workctl-new-3"), "half a download")?;

    let mut checks = Vec::new();
    for _ in 0..6 {
        let mut check = shelf.command("workctl");
        check.args(["update", "--check"]);
        checks.push(std::thread::spawn(move || check.output()));
    }
    shelf.ok(&["update"])?;
    for check in checks {
        let out = check.join().ok().context("a check panicked")??;
        ensure!(out.status.success(), "{out:?}");
    }
    ensure!(shelf.version("workctl")? == "9.9.9");
    ensure!(fs::read(bin.join("update-1.sums"))? == b"busy");
    shelf.holds(&[
        "update-1.sums",
        "update.json",
        "update.lock",
        "workctl",
        "workctl-previous",
    ])
}

// @spec WCTL-UPD-008
#[cfg(debug_assertions)]
#[test]
fn an_automatic_update_that_takes_too_long_leaves_the_installed_version() -> Result<()> {
    let shelf = Shelf::signed()?;
    let next = next_in_series()?;
    shelf.publish_program(
        &next,
        "std::thread::sleep(std::time::Duration::from_secs(600));",
    )?;
    shelf.set(&json!({"auto": true}))?;
    let mut init = shelf.command("workctl");
    init.args(["init", "--create-repo"])
        .env("WORKCTL_FIXTURE_UPDATE_SECS", "6");
    let out = init.output()?;
    let shown = String::from_utf8_lossy(&out.stderr);
    ensure!(out.status.success(), "{out:?}");
    ensure!(shown.contains("automatic update did not happen"), "{shown}");
    // Not the 30 seconds that the start of a program may take when a person waits for it. How long
    // the command took says little here, because other tests keep the machine busy.
    let within = (1..=6).any(|secs| shown.contains(&format!("no answer within {secs} seconds")));
    ensure!(within || shown.contains("it took too long"), "{shown}");
    ensure!(shelf.version("workctl")? == INSTALLED);
    shelf.holds(&["update.json", "update.lock", "workctl"])?;
    // Not again with the next command.
    ensure!(shelf.settings()?["checked_at"] != 0);
    let shown = shelf.ok(&["init", "--create-repo"])?;
    ensure!(!shown.contains("automatic update"), "{shown}");
    Ok(())
}

/// `gh` can start other programs, such as a helper for the login. They must end as well.
// @spec WCTL-UPD-008
#[cfg(debug_assertions)]
#[test]
fn the_time_limit_also_ends_what_the_github_cli_started() -> Result<()> {
    let shelf = Shelf::signed()?;
    // Windows looks for programs beside workctl first, and `PATH` does the same here for Unix.
    shelf.compile("std::process::exit(1);", &shelf.bin("curl"))?;
    // The helper writes for as long as it lives.
    let gh = "let place = std::env::var_os(\"FAKE_GH_SIGN\").unwrap();
        if std::env::args().nth(1).as_deref() == Some(\"helper\") {
            for beat in 1..6000 {
                std::fs::write(&place, format!(\"{beat}\")).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        } else {
            let me = std::env::current_exe().unwrap();
            std::process::Command::new(me).arg(\"helper\").spawn().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(600));
        }";
    shelf.compile(gh, &shelf.bin("gh"))?;
    shelf.set(&json!({"auto": true}))?;
    let mut path = vec![shelf.root.join("bin")];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").context("PATH")?,
    ));
    let sign = shelf.root.join("sign-of-life");
    let mut init = shelf.command("workctl");
    init.args(["init", "--create-repo"])
        .env_remove("WORKCTL_RELEASE_URL")
        .env("PATH", std::env::join_paths(path)?)
        // Nothing would answer, should the real `curl` run after all.
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("FAKE_GH_SIGN", &sign)
        .env("WORKCTL_FIXTURE_UPDATE_SECS", "10");
    // Into files. With pipes this would wait for a helper that is left, and see it only when it has
    // ended by itself.
    let (stdout, stderr) = (shelf.root.join("stdout"), shelf.root.join("stderr"));
    let started = Instant::now();
    let status = init
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?)
        .status()?;
    let took = started.elapsed();
    let shown = fs::read_to_string(&stderr)?;
    ensure!(status.success(), "{shown}");
    ensure!(shown.contains("with the GitHub CLI (no answer"), "{shown}");
    // Far more than the limit, for a busy machine, and far less than the helper would live.
    ensure!(took < Duration::from_secs(90), "it took {took:?}");
    std::thread::sleep(Duration::from_millis(500));
    let last = fs::read(&sign).context("the helper never ran")?;
    std::thread::sleep(Duration::from_secs(3));
    ensure!(fs::read(&sign)? == last, "the helper is still running");
    Ok(())
}
