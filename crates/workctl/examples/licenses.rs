//! Writes `crates/workctl/src/licenses/notices.txt`, the text that `workctl licenses` prints and that
//! a release contains: the licenses of workctl and of everything that is in the released programs.
//!
//! Run `cargo run --locked --example licenses` after a change to the dependencies, to the fonts or to
//! the Rust version of the release workflow. It needs that Rust version, and changes no other file.
//!
//! The texts come from the sources of the locked dependencies, which Cargo keeps, and from the Rust
//! toolchain. Only the one of musl is in neither, so it is in the repository.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

#[path = "../tests/support/command.rs"]
pub(crate) mod command;

const MUSL: &str = "crates/workctl/src/licenses/musl.txt";
const FONTS: &str = "crates/workctl/src/dashboard/assets/fonts";
const WORKFLOW: &str = ".github/workflows/release.yml";

/// Start the part about the Rust standard library, and the one after it.
pub(crate) const RUST: &str = "5. The Rust standard library";
pub(crate) const AFTER_RUST: &str = "6. musl, in the programs for Linux";

/// A crate in the released programs, with the systems whose program contains it.
type Shipped = BTreeMap<(String, String), BTreeSet<String>>;

// The suite for this file has a `main` of its own.
#[cfg(not(test))]
fn main() -> Result<()> {
    let version = rust_version()?;
    let running = tool("rustc", &["--version"])?;
    ensure!(
        running.starts_with(&format!("rustc {version} ")),
        "the release is built with Rust {version}, but this is {running}"
    );
    let path = root().join("crates/workctl/src/licenses/notices.txt");
    fs::write(&path, document(&standard_library(&version)?)?)?;
    println!("Wrote {}", path.display());
    Ok(())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Reads a text as it is on every system: with plain line ends, and without blanks around it.
fn read(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    Ok(tidy(&text))
}

fn tidy(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

pub(crate) fn tool(program: &str, args: &[&str]) -> Result<String> {
    let out = command::at(Some(&root()), program).args(args).output()?;
    ensure!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

/// The Rust version that the release workflow builds with.
pub(crate) fn rust_version() -> Result<String> {
    let workflow = read(&root().join(WORKFLOW))?;
    let line = workflow
        .lines()
        .find_map(|line| line.trim().strip_prefix("RUST_VERSION: "));
    let version = line.with_context(|| format!("{WORKFLOW} names no RUST_VERSION"))?;
    Ok(version.trim_matches('"').to_owned())
}

/// The systems that the release workflow builds for, with the names that Rust has for them.
pub(crate) fn systems() -> Result<Vec<(String, String)>> {
    let workflow = read(&root().join(WORKFLOW))?;
    let field = |line: &str, name: &str| -> Option<String> {
        let rest = line.split_once(name)?.1;
        Some(rest.split([',', ' ']).next()?.to_owned())
    };
    let found: Vec<_> = workflow
        .lines()
        .filter_map(|line| Some((field(line, "{ system: ")?, field(line, " target: ")?)))
        .collect();
    ensure!(!found.is_empty(), "{WORKFLOW} builds for no system");
    Ok(found)
}

/// Asks Cargo which crates each released program contains. Build tools, macros that only run in the
/// compiler, and what only tests need are not among them.
fn shipped() -> Result<Shipped> {
    let mut shipped = Shipped::new();
    for (system, target) in systems()? {
        let tree = tool(
            env!("CARGO"),
            &[
                "tree",
                "--locked",
                "--package=workctl",
                "--edges=normal,no-proc-macro",
                "--prefix=none",
                "--format={p}",
                "--target",
                &target,
            ],
        )?;
        for line in tree.lines() {
            let mut words = line.split(' ');
            let (Some(name), Some(version)) = (words.next(), words.next()) else {
                continue;
            };
            if name != "workctl" && !name.is_empty() {
                let version = version.trim_start_matches('v').to_owned();
                let systems = shipped.entry((name.to_owned(), version)).or_default();
                systems.insert(system.clone());
            }
        }
    }
    Ok(shipped)
}

/// Collects texts, each of them once, with everything that it applies to.
#[derive(Default)]
struct Texts(Vec<(String, String, BTreeSet<String>)>);

impl Texts {
    fn add(&mut self, owner: &str, text: &str) {
        let text = tidy(text);
        // Copies of one license differ in how their lines are broken.
        let words: Vec<&str> = text.split_whitespace().collect();
        let words = words.join(" ");
        let known = self.0.iter_mut().find(|(known, ..)| *known == words);
        if let Some((.., owners)) = known {
            owners.insert(owner.to_owned());
        } else {
            self.0
                .push((words, text, BTreeSet::from([owner.to_owned()])));
        }
    }

    fn print(&self) -> String {
        let mut out = String::new();
        for (_, text, owners) in &self.0 {
            out += "\n--- For ";
            let mut width = 8;
            for (index, owner) in owners.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                    if width + owner.len() > 95 {
                        out += "\n    ";
                        width = 4;
                    } else {
                        out.push(' ');
                    }
                }
                out += owner;
                width += owner.len() + 2;
            }
            out += ":\n\n";
            out += text;
            out.push('\n');
        }
        out
    }
}

/// Which of the texts that come with a crate have to be shown. Where MIT is one of the licenses to
/// choose from, it is the one that workctl uses. Notices are shown in any case.
fn chosen(license: &str, names: &[String]) -> Vec<String> {
    let has = |name: &str, part: &str| name.to_lowercase().contains(part);
    let choice = !license.contains(" AND ")
        && license
            .split('/')
            .flat_map(|part| part.split(" OR "))
            .any(|option| option.trim() == "MIT");
    let mit = names.iter().any(|name| has(name, "mit"));
    names
        .iter()
        .filter(|name| !(choice && mit) || has(name, "mit") || has(name, "notice"))
        .cloned()
        .collect()
}

/// Lines in a source file that name an owner. Not every one of them is in the license of its crate.
fn owners_in_sources(dir: &Path, found: &mut BTreeSet<String>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            owners_in_sources(&path, found)?;
        } else if path.extension().is_some_and(|ending| ending == "rs") {
            for line in String::from_utf8_lossy(&fs::read(&path)?).lines() {
                let Some(line) = line.trim().strip_prefix("// ") else {
                    continue;
                };
                if line.contains("Copyright ") || line.starts_with("copyright ") {
                    found.insert(line.trim().to_owned());
                }
            }
        }
    }
    Ok(())
}

fn crates() -> Result<String> {
    let metadata = tool(
        env!("CARGO"),
        &["metadata", "--locked", "--format-version=1"],
    )?;
    let metadata: Value = serde_json::from_str(&metadata)?;
    let packages = metadata["packages"].as_array().context("packages")?;
    let all = systems()?.len();
    let mut list = String::new();
    let mut in_sources = String::new();
    let mut texts = Texts::default();
    let mut sqlite = None;
    for ((name, version), systems) in shipped()? {
        let package = packages
            .iter()
            .find(|package| package["name"] == *name && package["version"] == *version)
            .with_context(|| format!("Cargo does not describe {name} {version}"))?;
        let license = package["license"].as_str().context("license")?;
        let manifest = package["manifest_path"].as_str().context("manifest")?;
        let dir = Path::new(manifest).parent().context("folder")?;

        let owner = format!("{name} {version}");
        write!(list, "\n{owner}: {license}")?;
        if systems.len() < all {
            let systems: Vec<String> = systems.into_iter().collect();
            write!(list, " (only in {})", systems.join(", "))?;
        }
        let names = license_files(dir)?;
        let names = chosen(license, &names);
        ensure!(!names.is_empty(), "{owner} comes without a license text");
        for name in names {
            texts.add(&owner, &read(&dir.join(name))?);
        }
        let mut lines = BTreeSet::new();
        owners_in_sources(&dir.join("src"), &mut lines)?;
        for line in lines {
            write!(in_sources, "\n{owner}: {line}")?;
        }
        if name == "libsqlite3-sys" {
            let header = read(&dir.join("sqlite3/sqlite3.h"))?;
            let version = header
                .lines()
                .find_map(|line| line.strip_prefix("#define SQLITE_VERSION "));
            sqlite = Some(version.context("version of SQLite")?.trim().to_owned());
        }
    }
    let sqlite = sqlite.context("SQLite is not in the program")?;
    Ok(format!(
        "{}\nEach line names the crate, its version and the license that it declares. Where that is a
choice and MIT is part of it, workctl uses the crate under MIT, so that text follows.
{list}

Some of their source files name owners as well:
{in_sources}
{}{}\nSQLite {} is part of libsqlite3-sys. Its authors have dedicated it to the public domain:
https://sqlite.org/copyright.html\n",
        heading("2. Rust crates"),
        texts.print(),
        heading("3. SQLite"),
        sqlite.trim_matches('"')
    ))
}

fn license_files(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_lowercase();
        let known = ["license", "licence", "copying", "copyright", "notice"];
        if entry.path().is_file() && known.iter().any(|part| lower.contains(part)) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

pub(crate) fn heading(title: &str) -> String {
    let line = "=".repeat(80);
    format!("\n{line}\n{title}\n{line}\n")
}

/// Puts everything together. Only the part about the standard library needs one certain toolchain,
/// so the caller supplies it.
pub(crate) fn document(standard_library: &str) -> Result<String> {
    let root = root();
    let mut fonts = Texts::default();
    for name in license_files(&root.join(FONTS))? {
        let font = name.trim_end_matches("-LICENSE.txt").replace('-', " ");
        fonts.add(&font, &read(&root.join(FONTS).join(name))?);
    }
    ensure!(!fonts.0.is_empty(), "{FONTS} has no license");
    Ok(format!(
        "Licenses of workctl and of everything in it

workctl is licensed under MIT or Apache-2.0, as you choose. The released programs also contain
work of others. This text has the notices for all of them, for every system that workctl is
released for:

1. workctl
2. Rust crates
3. SQLite
4. Fonts of the dashboard
{RUST}
{AFTER_RUST}
{}\n{}\n\n{}\n\n{}\n{}{}{}{standard_library}{}\n{}\n",
        heading("1. workctl"),
        read(&root.join("LICENSE-MIT"))?,
        "-".repeat(80),
        read(&root.join("LICENSE-APACHE"))?,
        crates()?,
        heading("4. Fonts of the dashboard"),
        fonts.print(),
        heading(AFTER_RUST),
        read(&root.join(MUSL))?,
    ))
}

/// Turns the page that comes with the toolchain into plain text. It covers the library on every
/// system, with the crates that the Rust project uses to build and test it.
pub(crate) fn standard_library(version: &str) -> Result<String> {
    let sysroot = tool("rustc", &["--print=sysroot"])?;
    let docs = Path::new(sysroot.trim()).join("share/doc/rust");
    let page = read(&docs.join("COPYRIGHT-library.html"))?;
    let (_, page) = page
        .split_once("<h2 id=\"in-tree-files\">")
        .context("in-tree files")?;
    let (own, others) = page
        .split_once("<h2 id=\"out-of-tree-dependencies\">")
        .context("dependencies")?;
    let own: Vec<String> = plain(own)
        .lines()
        .skip(2)
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty() && line != "Exceptions:")
        .map(|line| match line.strip_prefix("File/Directory:") {
            Some("") => "\n(The page names no files here.)".to_owned(),
            Some(path) => format!("\n{}", path.trim()),
            None => format!("  {line}"),
        })
        .collect();

    let mut texts = Texts::default();
    for (owner, name) in [
        (
            "the library itself, whose copyright holders are named above",
            "MIT",
        ),
        ("the tables in library/core/src/unicode", "Unicode-3.0"),
        (
            "fuchsia.rs, which is in no program of workctl",
            "BSD-2-Clause",
        ),
        (
            "the parts from LLVM, with Apache-2.0 as in part 1",
            "LLVM-exception",
        ),
    ] {
        texts.add(owner, &read(&docs.join(format!("licenses/{name}.txt")))?);
    }
    let mut list = String::new();
    for entry in others.split("<h3>").skip(1) {
        library_crate(entry, &mut list, &mut texts)?;
    }
    Ok(format!(
        "{}\nEvery program contains parts of the standard library of Rust {version}. This is what the Rust
project says about its files:
{}

These crates are used to build and test the library. Not all of them are in a program of workctl.
Where MIT is one of the licenses to choose from, only that text follows.
{list}\n{}",
        heading(RUST),
        own.join("\n"),
        texts.print()
    ))
}

fn library_crate(entry: &str, list: &mut String, texts: &mut Texts) -> Result<()> {
    let (name, rest) = entry.split_once("</h3>").context("name of a crate")?;
    let name = plain(name).trim_start_matches('📦').trim().to_owned();
    let (_, license) = rest
        .split_once("<b>License:</b>")
        .with_context(|| format!("license of {name}"))?;
    let license = plain(license.split("</p>").next().unwrap_or_default());
    let license = license.trim();
    write!(list, "\n{name}: {license}")?;

    let mut files = BTreeMap::new();
    for part in rest.split("<summary><code>").skip(1) {
        let (file, part) = part.split_once("</code>").context("name of a text")?;
        let text = part
            .split_once("<pre>")
            .and_then(|(_, text)| text.split_once("</pre>"));
        let Some((text, _)) = text else {
            bail!("{name} has no text in {file}");
        };
        files.insert(file.to_owned(), plain(text));
    }
    if files.is_empty() {
        *list += " (comes without a text)";
    }
    let names: Vec<String> = files.keys().cloned().collect();
    for file in chosen(license, &names) {
        texts.add(&name, &files[&file]);
    }
    Ok(())
}

/// Removes the tags of a page and puts the characters back that it cannot show directly.
fn plain(page: &str) -> String {
    let mut text = String::new();
    let mut rest = page;
    while let Some((before, tag)) = rest.split_once('<') {
        text += before;
        rest = tag.split_once('>').map_or("", |(_, after)| after);
    }
    text += rest;
    for (code, character) in [
        ("&#34;", "\""),
        ("&#39;", "'"),
        ("&#60;", "<"),
        ("&#62;", ">"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#38;", "&"),
        ("&amp;", "&"),
    ] {
        text = text.replace(code, character);
    }
    text
}
