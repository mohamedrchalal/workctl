//! The notices that every copy of workctl comes with, compared with what is in the program.

#[path = "support/folder.rs"]
mod folder;
#[path = "../examples/licenses.rs"]
mod licenses;

use anyhow::{Context, Result, ensure};
use licenses::command;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const NOTICES: &str = include_str!("../src/licenses/notices.txt");
const REFRESH: &str = "run `cargo run --locked --example licenses` with the Rust version of the release workflow, and read what changed";

/// Fails with the first line that differs, because the whole text is long.
fn same(found: &str, expected: &str) -> Result<()> {
    let mut found = found.lines();
    for (number, expected) in expected.lines().enumerate() {
        let line = found.next().unwrap_or("(the end)");
        ensure!(
            line == expected,
            "line {} of notices.txt is\n    {line}\nand should be\n    {expected}\n{REFRESH}",
            number + 1
        );
    }
    let more = found.next();
    ensure!(
        more.is_none(),
        "notices.txt goes on with {more:?}; {REFRESH}"
    );
    Ok(())
}

/// The part about the standard library.
fn about_rust() -> Result<&'static str> {
    let place = |title| NOTICES.rfind(&licenses::heading(title)).context(title);
    let part = place(licenses::RUST)?..place(licenses::AFTER_RUST)?;
    NOTICES.get(part).context("the parts are mixed up")
}

// @spec WCTL-LIC-001
#[test]
fn a_copy_shows_the_notices_outside_every_repository() -> Result<()> {
    let folder = folder::create("workctl-licenses")?;
    let out = command::at(Some(&folder), WORKCTL)
        .arg("licenses")
        .env("GIT_CEILING_DIRECTORIES", std::env::temp_dir())
        .output()?;
    ensure!(out.status.success(), "{out:?}");
    ensure!(out.stdout == NOTICES.as_bytes());
    for part in [
        include_str!("../../../LICENSE-MIT"),
        include_str!("../../../LICENSE-APACHE"),
        include_str!("../src/dashboard/assets/fonts/azeret-mono-LICENSE.txt"),
        include_str!("../src/dashboard/assets/fonts/barlow-condensed-LICENSE.txt"),
        include_str!("../src/dashboard/assets/fonts/instrument-sans-LICENSE.txt"),
        include_str!("../src/licenses/musl.txt"),
    ] {
        let first = part.lines().next().context("empty")?;
        ensure!(contains(NOTICES, part), "not all of `{first}` is there");
    }
    Ok(())
}

/// Whether a text is there in full, however its lines end.
fn contains(all: &str, part: &str) -> bool {
    let plain = |text: &str| -> String {
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        lines.join("\n").trim().to_owned()
    };
    plain(all).contains(&plain(part))
}

/// Asks Cargo what is in the program for each system of the release workflow, and reads the texts
/// that come with those crates. A crate that is new, gone, or has another version is found here.
// @spec WCTL-LIC-002
#[test]
fn the_notices_are_those_of_the_locked_dependencies() -> Result<()> {
    same(NOTICES, &licenses::document(about_rust()?)?)
}

// @spec WCTL-LIC-002
#[test]
fn the_notices_are_those_of_the_rust_version_of_the_release() -> Result<()> {
    let version = licenses::rust_version()?;
    let start = format!("the standard library of Rust {version}. ");
    ensure!(
        about_rust()?.contains(&start),
        "notices.txt is for another version than Rust {version}; {REFRESH}"
    );
    // The page is the same in the toolchains for Windows and Linux on x86_64. Nobody has compared
    // the others, and another version has another page.
    let compared = cfg!(any(
        windows,
        all(target_os = "linux", target_arch = "x86_64")
    ));
    let running = licenses::tool("rustc", &["--version"])?;
    if compared && running.starts_with(&format!("rustc {version} ")) {
        same(about_rust()?, &licenses::standard_library(&version)?)?;
    }
    Ok(())
}

/// A release has the notices as a file too, and exactly the programs that the workflow builds.
// @spec WCTL-LIC-003
#[test]
fn a_release_has_the_notices_and_every_program() -> Result<()> {
    let workflow = include_str!("../../../.github/workflows/release.yml");
    let place = |part: &str| workflow.find(part).with_context(|| format!("no `{part}`"));
    let copied = place("cp crates/workctl/src/licenses/notices.txt dist/LICENSES.txt")?;
    ensure!(copied < place("sha256sum -- *")?, "it needs a checksum");
    let (_, names) = workflow
        .split_once("printf \"workctl-$VERSION-%s\\n\" ")
        .context("no list of the programs")?;
    let (names, _) = names.split_once(" > ").context("names")?;
    let mut systems: Vec<String> = licenses::systems()?
        .into_iter()
        .map(|(system, _)| {
            let ending = if system.starts_with("windows") {
                ".exe"
            } else {
                ""
            };
            system + ending
        })
        .collect();
    systems.sort();
    ensure!(names.split(' ').eq(&systems), "{names}, not {systems:?}");
    Ok(())
}
