//! The command that refreshes the coordinating copy, run in repositories that a test has just made.
//!
//! Cargo really builds the target branch here, but what it builds is a small stand-in for workctl.
//! So no test shows that this repository itself builds in a temporary folder, that the real program
//! migrates a ledger there, or how long that takes.

#[path = "../examples/self_install.rs"]
mod self_install;

use std::env::consts::EXE_SUFFIX;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use self_install::{command, folder};

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
/// Names the folder of the test for the copy of this suite that plays the command.
const PLACE: &str = "SELF_INSTALL_TEST_PLACE";

const MANIFEST: &str = "[package]\nname = \"workctl\"\nversion = \"0.0.1\"\nedition = \"2024\"\n";
const LOCK: &str = "version = 4\n\n[[package]]\nname = \"workctl\"\nversion = \"0.0.1\"\n";
/// Stands in for workctl. `NAME` and `FORMAT` tell the versions apart.
const PROGRAM: &str = r#"
fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.join(" ").as_str() {
        "version --json" => println!("{{\"version\": \"NAME\", \"ledger_format\": FORMAT}}"),
        "init --hook" => {
            let bin = std::env::current_exe()?;
            std::fs::write(bin.with_file_name("hook-refreshed"), "NAME")?;
        }
        "wait" => {
            println!("NAME runs");
            std::io::stdin().read_line(&mut String::new())?;
        }
        _ => println!("NAME"),
    }
    Ok(())
}
"#;

/// Runs the command as a process of its own, as the example does. If a thread of the suite ran it,
/// a program that another test starts in that moment could keep the new copy open for writing, and
/// Unix would not start it.
#[test]
fn one_run() -> Result<()> {
    let Some(place) = std::env::var_os(PLACE) else {
        return Ok(());
    };
    // It must never find the repository that these tests belong to.
    let here = fs::canonicalize(std::env::current_dir()?)?;
    ensure!(here.starts_with(fs::canonicalize(place)?));
    self_install::main()
}

/// A repository with the stand-in on `main`, and a folder for temporary files.
struct Bench {
    root: PathBuf,
    repo: PathBuf,
    temp: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn shown(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn program(name: &str, format: i64) -> String {
    PROGRAM
        .replace("NAME", name)
        .replace("FORMAT", &format.to_string())
}

impl Bench {
    fn new() -> Result<Self> {
        let root = folder::create("workctl self install")?;
        let bench = Self {
            repo: root.join("project"),
            temp: root.join("temp"),
            root,
        };
        fs::create_dir_all(bench.repo.join("src"))?;
        fs::create_dir(&bench.temp)?;
        bench.git(&["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Self install test"),
            ("user.email", "self@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            bench.git(&["config", "--local", key, value])?;
        }
        fs::write(bench.repo.join("Cargo.toml"), MANIFEST)?;
        fs::write(bench.repo.join("Cargo.lock"), LOCK)?;
        bench.commit(&program("one", 1))?;
        Ok(bench)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let out = command::at(Some(&self.repo), "git").args(args).output()?;
        ensure!(out.status.success(), "git {args:?}: {}", shown(&out));
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    /// Commits another version of the program on the current branch.
    fn commit(&self, source: &str) -> Result<String> {
        fs::write(self.repo.join("src/main.rs"), source)?;
        self.git(&["add", "Cargo.toml", "Cargo.lock", "src"])?;
        self.git(&["commit", "-q", "--no-verify", "-m", "program"])?;
        self.git(&["rev-parse", "HEAD"])
    }

    fn workctl(&self, args: &[&str]) -> Result<()> {
        let out = command::at(Some(&self.repo), WORKCTL).args(args).output()?;
        ensure!(out.status.success(), "{args:?}: {}", shown(&out));
        Ok(())
    }

    fn refresh_from(&self, dir: &Path) -> Result<Output> {
        let own = std::env::current_exe()?;
        let mut run = command::at(Some(dir), &own.to_string_lossy());
        for name in ["TMPDIR", "TEMP", "TMP"] {
            run.env(name, &self.temp);
        }
        Ok(run
            .args(["--exact", "one_run", "--nocapture"])
            .env(PLACE, &self.root)
            // Settings that would change where Cargo puts the result.
            .env("CARGO_TARGET_DIR", self.root.join("elsewhere"))
            .env("CARGO_BUILD_TARGET", "no-such-target")
            .env("CARGO_NET_OFFLINE", "true")
            .output()?)
    }

    fn refresh(&self) -> Result<String> {
        let out = self.refresh_from(&self.repo)?;
        ensure!(out.status.success(), "{}", shown(&out));
        self.left_nothing()?;
        Ok(shown(&out))
    }

    /// Refreshes, and fails if the place of the copy was empty at any moment.
    fn refresh_watched(&self) -> Result<()> {
        let (copy, done) = (self.bin("workctl"), AtomicBool::new(false));
        std::thread::scope(|scope| {
            let watch = scope.spawn(|| {
                let mut there = true;
                while !done.load(Ordering::Relaxed) {
                    there &= copy.exists();
                }
                there
            });
            let result = self.refresh();
            done.store(true, Ordering::Relaxed);
            let there = watch.join().unwrap_or(false);
            result?;
            ensure!(there, "there was no copy for a moment");
            Ok(())
        })
    }

    fn refused(&self, part: &str) -> Result<()> {
        let before = self.files()?;
        let out = self.refresh_from(&self.repo)?;
        let text = shown(&out);
        ensure!(
            !out.status.success() && text.contains(part),
            "`{part}` missing: {text}"
        );
        ensure!(self.files()? == before, "{text}");
        self.left_nothing()
    }

    fn left_nothing(&self) -> Result<()> {
        ensure!(
            fs::read_dir(&self.temp)?.next().is_none(),
            "temporary files"
        );
        ensure!(self.git(&["worktree", "list"])?.lines().count() <= 2);
        ensure!(!self.repo.join(".git/index.lock").exists());
        Ok(())
    }

    fn bin(&self, name: &str) -> PathBuf {
        let name = format!("{name}{EXE_SUFFIX}");
        self.repo.join(".git/bin").join(name)
    }

    /// Asks an installed copy which one it is.
    fn name_of(&self, copy: &str) -> Result<String> {
        let copy = self.bin(copy);
        let out = command::at(None, &copy.to_string_lossy()).output()?;
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    fn files(&self) -> Result<Vec<String>> {
        let bin = self.repo.join(".git/bin");
        if !bin.exists() {
            return Ok(Vec::new());
        }
        let mut names = fs::read_dir(bin)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    /// Starts the installed copy, which then runs until its input ends.
    fn start(&self) -> Result<Running> {
        let mut program: Command = command::at(None, &self.bin("workctl").to_string_lossy());
        let mut child = program
            .arg("wait")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut first = [0];
        let stdout = child.stdout.as_mut().context("output")?;
        std::io::Read::read_exact(stdout, &mut first)?;
        Ok(Running(child))
    }
}

struct Running(Child);

impl Running {
    fn is_alive(&mut self) -> Result<bool> {
        Ok(self.0.try_wait()?.is_none())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// @spec WCTL-SELF-001
#[test]
fn the_first_run_needs_neither_a_copy_nor_a_ledger() -> Result<()> {
    let bench = Bench::new()?;
    let commit = bench.git(&["rev-parse", "main"])?;
    let text = bench.refresh()?;
    for part in [commit.as_str(), "first copy", "scripts/workctl init"] {
        ensure!(text.contains(part), "`{part}` missing: {text}");
    }
    ensure!(bench.name_of("workctl")? == "one");
    // No hook of workctl is installed, so none may appear.
    ensure!(bench.files()? == [format!("workctl{EXE_SUFFIX}")]);
    ensure!(!bench.repo.join(".git/workctl.db").exists());
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn only_what_is_committed_on_the_target_is_built() -> Result<()> {
    let bench = Bench::new()?;
    bench.git(&["switch", "-qc", "next"])?;
    let commit = bench.commit(&program("two", 1))?;
    bench.workctl(&["init", "--target", "next", "--hook"])?;
    // Nobody has the target checked out now. Git would show another commit in its place, and leave
    // out files, if the command let it.
    bench.git(&["switch", "-q", "main"])?;
    bench.git(&["replace", &commit, "main"])?;
    bench.git(&["config", "core.sparseCheckout", "true"])?;
    fs::write(
        bench.repo.join(".git/info/sparse-checkout"),
        "/Cargo.toml\n",
    )?;
    let side = bench.root.join("side");
    bench.git(&["worktree", "add", "-q", "--detach", &side.to_string_lossy()])?;
    bench.git(&["config", "filter.broken.smudge", "echo broken"])?;
    // Neither the caller's checkout nor the primary one counts, staged or not.
    for dir in [&bench.repo, &side] {
        fs::create_dir_all(dir.join("src"))?;
        fs::write(dir.join("src/main.rs"), "not a program")?;
        fs::write(dir.join(".gitattributes"), "* filter=broken\n")?;
    }
    bench.git(&["add", "--sparse", "."])?;
    let status = bench.git(&["status", "--porcelain"])?;

    let out = bench.refresh_from(&side)?;
    let text = shown(&out);
    ensure!(out.status.success(), "{text}");
    bench.left_nothing()?;
    ensure!(text.contains(&commit) && text.contains("`next`"), "{text}");
    ensure!(bench.name_of("workctl")? == "two");
    ensure!(bench.git(&["status", "--porcelain"])? == status);
    // The hook of the real workctl was recognized, and the new copy refreshed it.
    let refreshed = bench.repo.join(".git/bin/hook-refreshed");
    ensure!(fs::read_to_string(refreshed)? == "two");
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn copies_that_run_are_replaced_and_go_on() -> Result<()> {
    let bench = Bench::new()?;
    bench.refresh()?;
    let mut running = vec![bench.start()?];
    for (name, before) in [("two", "one"), ("three", "two"), ("four", "three")] {
        bench.commit(&program(name, 1))?;
        bench.refresh_watched()?;
        ensure!(bench.name_of("workctl")? == name);
        ensure!(bench.name_of("workctl-previous")? == before);
        for copy in &mut running {
            ensure!(copy.is_alive()?, "a running copy ended");
        }
        running.push(bench.start()?);
    }
    drop(running);
    // Whatever Windows had to keep goes away now.
    bench.refresh()?;
    let expected = ["workctl-previous", "workctl"].map(|name| format!("{name}{EXE_SUFFIX}"));
    let mut expected = expected.to_vec();
    expected.sort();
    ensure!(bench.files()? == expected, "{:?}", bench.files()?);
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn nothing_changes_if_the_new_program_is_no_good() -> Result<()> {
    let bench = Bench::new()?;
    bench.workctl(&["init"])?;
    bench.refresh()?;
    for (source, part) in [
        ("not a program".to_owned(), "the build of"),
        (
            "fn main() { std::process::exit(3) }".to_owned(),
            "does not answer `version --json`",
        ),
        (
            "fn main() { println!(\"workctl 0.1.0\") }".to_owned(),
            "does not answer `version --json`",
        ),
        (program("old", 0), "the ledger has format 1 already"),
    ] {
        bench.commit(&source)?;
        bench.refused(part)?;
        ensure!(bench.name_of("workctl")? == "one", "{part}");
    }
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn a_ledger_that_would_change_is_backed_up_with_its_newest_entries() -> Result<()> {
    let bench = Bench::new()?;
    bench.workctl(&["init"])?;
    let ledger = Connection::open(bench.repo.join(".git/workctl.db"))?;
    // As long as this connection is open, the entry stays in the log next to the ledger.
    ledger.execute(
        "INSERT INTO settings (key, value) VALUES ('note', 'newest')",
        [],
    )?;
    bench.refresh()?;
    let backups = || -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(bench.repo.join(".git"))? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("workctl-format-") {
                found.push(entry.path());
            }
        }
        Ok(found)
    };
    ensure!(backups()?.is_empty(), "the format is the same");

    bench.commit(&program("two", 2))?;
    let text = bench.refresh()?;
    let [backup] = &backups()?[..] else {
        anyhow::bail!("one backup expected: {text}");
    };
    let name = backup.file_name().context("name")?.to_string_lossy();
    ensure!(text.contains(&*name), "{text}");
    let copy = Connection::open(backup)?;
    let note: String =
        copy.query_row("SELECT value FROM settings WHERE key = 'note'", [], |row| {
            row.get(0)
        })?;
    let format: i64 = copy.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(note == "newest" && format == 1);
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn one_run_at_a_time_cleans_up_after_one_that_was_stopped() -> Result<()> {
    let bench = Bench::new()?;
    let path = bench.repo.join(".git/workctl-self-install.lock");
    let other = File::create(&path)?;
    other.lock()?;
    bench.refused("another run")?;
    drop(other);

    let left = bench.temp.join("workctl-self-install-1");
    fs::create_dir_all(left.join("source"))?;
    fs::write(&path, left.to_string_lossy().as_bytes())?;
    bench.refresh()?;

    // Only a folder that such a run can have made is removed.
    let foreign = bench.root.join("workctl-self-install-1");
    fs::create_dir(&foreign)?;
    fs::write(&path, foreign.to_string_lossy().as_bytes())?;
    bench.refresh()?;
    ensure!(foreign.exists());
    Ok(())
}
