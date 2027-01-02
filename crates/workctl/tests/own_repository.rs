//! What this repository promises to the agents who develop workctl with workctl: that its tests stay
//! apart from the session that runs them, that its lists of checks agree, and that `scripts/workctl`
//! finds the coordinating copy.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/program.rs"]
mod program;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use anyhow::{Context, Result, ensure};

use folder::Folder;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> Result<String> {
    // A checkout on Windows can have other line ends.
    let text = fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    Ok(text.replace("\r\n", "\n"))
}

/// Adds every Rust file below `dir`.
fn collect(dir: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, found)?;
        } else if path.extension().is_some_and(|ending| ending == "rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// Unit tests in `src` are looked at too. The program itself starts others through `src/command.rs`,
/// which cleans more when it is part of a test.
///
/// A test that starts a program in another way would pass on the claim, the review or the repository
/// of whoever runs it. That goes well until somebody runs it from a hook or a claimed task.
// @spec WCTL-SELF-002
#[test]
fn programs_are_started_only_through_the_shared_helpers() -> Result<()> {
    // Written in two parts, so that this file does not find itself.
    let direct = [
        concat!("Command", "::new"),
        concat!("Command", " as "),
        concat!("Command", "::from"),
    ];
    // In the source of a program that a test builds and starts, already without those variables.
    let exception = format!("std::process::{}(me).arg(\\\"helper\\\")", direct[0]);

    // The helpers, and the programs of an update, which must also end in time. No other file may.
    let helpers = [
        "tests/support/command.rs",
        "src/command.rs",
        "src/update/program.rs",
    ];

    let home = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for folder in ["tests", "examples", "src"] {
        let before = files.len();
        collect(&home.join(folder), &mut files)?;
        ensure!(files.len() > before, "nothing in {folder}");
    }
    let allowed = helpers.map(|name| home.join(name));
    for helper in &allowed {
        ensure!(files.contains(helper), "{} is gone", helper.display());
    }

    let mut found = Vec::new();
    for file in files {
        if allowed.contains(&file) {
            continue;
        }
        for (number, line) in read(&file)?.lines().enumerate() {
            let direct = direct.iter().any(|start| line.contains(start));
            if direct && !line.contains(&exception) {
                found.push(format!("{}:{}: {line}", file.display(), number + 1));
            }
        }
    }
    ensure!(
        found.is_empty(),
        "start programs with `command::at`, in tests the one from tests/support/command.rs:\n{}",
        found.join("\n")
    );
    Ok(())
}

/// Verification runs the checks of `workctl.toml`, a push runs those of the workflow, and agents read
/// AGENTS.md. A check that is missing in one of them would be found late.
// @spec WCTL-SELF-003
#[test]
fn the_workflow_and_the_instructions_name_every_check() -> Result<()> {
    let root = repository();
    let workflow = read(&root.join(".github/workflows/ci.yml"))?;
    // One run shows every fault, but nothing can work without the tools.
    let condition = "if: ${{ !cancelled() && steps.install.outcome == 'success' }}";
    let mut lines = workflow.lines().map(str::trim);
    let mut steps = Vec::new();
    while let Some(line) = lines.next() {
        if let Some(step) = line.strip_prefix("- run: ") {
            ensure!(
                lines.next() == Some(condition),
                "`{step}` in ci.yml needs `{condition}`"
            );
            steps.push(step);
        }
    }
    let instructions = read(&root.join("AGENTS.md"))?;

    let settings: toml::Table = read(&root.join("workctl.toml"))?.parse()?;
    let checks: Vec<Vec<String>> = settings
        .get("checks")
        .context("workctl.toml has no checks")?
        .clone()
        .try_into()?;
    ensure!(!checks.is_empty());
    for check in checks {
        let check = check.join(" ");
        ensure!(steps.contains(&&*check), "ci.yml does not run `{check}`");
        ensure!(
            instructions.contains(&format!("`{check}`")),
            "AGENTS.md does not name `{check}`"
        );
    }
    for more in [
        "cargo test --locked --release --no-fail-fast",
        "cargo run --locked -- config --check",
    ] {
        ensure!(steps.contains(&more), "ci.yml does not run `{more}`");
    }
    Ok(())
}

/// A repository with the scripts in it, and a folder that is in no repository.
struct Bench {
    root: Folder,
    repo: PathBuf,
    outside: PathBuf,
}

impl Bench {
    fn new() -> Result<Self> {
        let root = folder::create("workctl launcher")?;
        let bench = Self {
            repo: root.join("project"),
            outside: root.join("outside"),
            root,
        };
        fs::create_dir(&bench.outside)?;
        fs::create_dir_all(bench.repo.join("scripts"))?;
        for name in ["workctl", "workctl.cmd"] {
            let script = repository().join("scripts").join(name);
            program::copy(&script, &bench.repo.join("scripts").join(name))?;
        }
        let first = ["init", "-q", "-b", "main"];
        let identity = ["-c", "user.name=T", "-c", "user.email=t@example.invalid"];
        let commit = ["commit", "-q", "--allow-empty", "-m", "base"];
        bench.ok("git", &bench.repo, &first)?;
        bench.ok("git", &bench.repo, &[&identity[..], &commit].concat())?;
        Ok(bench)
    }

    fn run(&self, program: &str, dir: &Path, args: &[&str]) -> Result<Output> {
        Ok(command::at(Some(dir), program)
            .args(args)
            .env("GIT_CEILING_DIRECTORIES", &*self.root)
            .output()?)
    }

    fn ok(&self, program: &str, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.run(program, dir, args)?;
        ensure!(out.status.success(), "{program} {args:?}: {out:?}");
        Ok(String::from_utf8(out.stdout)?)
    }

    fn install(&self) -> Result<()> {
        let bin = self.repo.join(".git/bin");
        fs::create_dir(&bin)?;
        let name = format!("workctl{}", std::env::consts::EXE_SUFFIX);
        program::copy(WORKCTL.as_ref(), &bin.join(name))
    }
}

/// The launchers for this system. A strict shell shows what only some shells would accept.
fn launchers(repo: &Path) -> Result<Vec<(String, Vec<String>)>> {
    let script = |name: &str| -> Result<String> {
        let path = repo.join("scripts").join(name);
        Ok(path.to_str().context("path")?.to_owned())
    };
    let mut found = Vec::new();
    if cfg!(windows) {
        found.push((script("workctl.cmd")?, Vec::new()));
        // Git for Windows brings its shells along, but only Git itself is sure to be on `PATH`.
        let out = command::at(None, "git").arg("--exec-path").output()?;
        let place = PathBuf::from(String::from_utf8(out.stdout)?.trim());
        let git = place.ancestors().nth(3).context("layout of Git")?;
        for shell in ["sh.exe", "dash.exe"] {
            let shell = git.join("usr/bin").join(shell);
            if shell.is_file() {
                let shell = shell.to_str().context("path")?.to_owned();
                found.push((shell, vec![script("workctl")?.replace('\\', "/")]));
            }
        }
    } else {
        found.push((script("workctl")?, Vec::new()));
        if Path::new("/bin/dash").is_file() {
            found.push(("/bin/dash".to_owned(), vec![script("workctl")?]));
        }
    }
    Ok(found)
}

// @spec WCTL-SELF-001
#[cfg(windows)]
#[test]
fn a_mixed_windows_path_uses_the_inner_checkout() -> Result<()> {
    let bench = Bench::new()?;
    let middle = bench.repo.join("a/b");
    let inner = middle.join("inner");
    fs::create_dir_all(inner.join("scripts"))?;
    bench.ok("git", &inner, &["init", "-q", "-b", "main"])?;
    let file = inner.join("scripts").join("workctl");
    program::copy(&bench.repo.join("scripts/workctl"), &file)?;
    fs::create_dir_all(inner.join(".git/bin"))?;
    program::copy(WORKCTL.as_ref(), &inner.join(".git/bin/workctl.exe"))?;
    // Only the inner repository has a program. Splitting on just '/' would run in the outer one.
    let mixed = format!(
        r"{}\inner\scripts\workctl",
        middle.to_str().context("folder")?.replace('\\', "/")
    );
    for (shell, first) in launchers(&bench.repo)? {
        if first.is_empty() {
            continue;
        }
        for name in [
            &mixed[..],
            file.to_str().context("script")?,
            r"..\project\a\b\inner\scripts\workctl",
        ] {
            let out = bench.ok(&shell, &bench.outside, &[name, "--version"])?;
            ensure!(out.starts_with("workctl "), "{out}");
        }
    }
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn the_shell_launcher_needs_only_git_on_path_outside_a_repository() -> Result<()> {
    let bench = Bench::new()?;
    bench.install()?;
    let script = bench.repo.join("scripts").join("workctl");
    #[cfg(unix)]
    let script = {
        // Here a backslash is a literal part of the script's name.
        let literal = bench.repo.join(r"scripts/a\workctl");
        program::copy(&script, &literal)?;
        literal
    };
    #[cfg(windows)]
    let (shells, path) = {
        let place = PathBuf::from(bench.ok("git", &bench.repo, &["--exec-path"])?.trim());
        let git = place.ancestors().nth(3).context("layout of Git")?;
        (
            ["sh.exe", "dash.exe"].map(|s| git.join("usr/bin").join(s)),
            git.join("cmd"),
        )
    };
    #[cfg(unix)]
    let (shells, path) = {
        let path = bench.root.join("tools");
        fs::create_dir(&path)?;
        let git = bench.ok("/bin/sh", &bench.outside, &["-c", "command -v git"])?;
        std::os::unix::fs::symlink(git.trim(), path.join("git"))?;
        ([PathBuf::from("/bin/sh"), PathBuf::from("/bin/dash")], path)
    };
    ensure!(shells[0].is_file());
    for shell in shells.iter().filter(|s| s.is_file()) {
        let out = command::at(Some(&bench.outside), shell.to_str().context("shell")?)
            .arg(&script)
            .arg("--version")
            .env_remove("OS")
            .env("PATH", &path)
            .env("GIT_CEILING_DIRECTORIES", &*bench.root)
            .output()?;
        ensure!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).starts_with("workctl "),
            "{out:?}"
        );
    }
    Ok(())
}

// @spec WCTL-SELF-001
#[test]
fn the_launcher_finds_the_copy_from_anywhere_or_says_how_to_make_one() -> Result<()> {
    const BUILD: &str = "cargo run --locked --example self_install -- <target branch>";
    let bench = Bench::new()?;
    let launchers = launchers(&bench.repo)?;
    for dir in [&bench.repo, &bench.outside] {
        for (program, first) in &launchers {
            let first: Vec<&str> = first.iter().map(String::as_str).collect();
            let out = bench.run(program, dir, &[&first[..], &["status"]].concat())?;
            let error = String::from_utf8_lossy(&out.stderr);
            ensure!(!out.status.success() && error.contains(BUILD), "{out:?}");
        }
    }

    bench.install()?;
    let name = "a title with spaces & more";
    for (index, (program, first)) in launchers.iter().enumerate() {
        let first: Vec<&str> = first.iter().map(String::as_str).collect();
        let call =
            |dir: &Path, args: &[&str]| bench.run(program, dir, &[&first[..], args].concat());
        let id = format!("T-{index}");
        let add = [
            "add",
            &id,
            "--segment",
            "s",
            "--title",
            name,
            "--scope",
            "a",
        ];
        // The second folder is in no repository, and both show the same ledger.
        let out = call(&bench.repo.join("scripts"), &add)?;
        ensure!(out.status.success(), "{program}: {out:?}");
        let out = call(&bench.outside, &["context", &id])?;
        let text = String::from_utf8_lossy(&out.stdout);
        ensure!(out.status.success() && text.contains(name), "{out:?}");
        // The exit status is the one of workctl.
        ensure!(call(&bench.outside, &["no-such-command"])?.status.code() == Some(2));
    }

    // Without any repository there is nothing to find.
    fs::rename(bench.repo.join(".git"), bench.root.join("gone"))?;
    for (program, first) in &launchers {
        let first: Vec<&str> = first.iter().map(String::as_str).collect();
        let out = bench.run(program, &bench.outside, &[&first[..], &["status"]].concat())?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(!out.status.success(), "{out:?}");
        ensure!(error.contains("is in a Git repository"), "{out:?}");
    }
    Ok(())
}

/// In such a folder the launcher once acted on its own checkout, without a word.
// @spec WCTL-SELF-001
#[test]
fn the_launcher_stops_in_a_checkout_that_git_cannot_read() -> Result<()> {
    let bench = Bench::new()?;
    bench.install()?;
    let below = bench.outside.join("a folder/below");
    fs::create_dir_all(&below)?;
    fs::write(bench.outside.join(".git"), "gitdir: /no/such/place\n")?;
    for dir in [&bench.outside, &below] {
        // Git says what is wrong, in words that differ between its versions.
        let out = bench.run("git", dir, &["rev-parse", "--git-common-dir"])?;
        let words = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        ensure!(!out.status.success() && !words.is_empty(), "{out:?}");
        for (program, first) in launchers(&bench.repo)? {
            let first: Vec<&str> = first.iter().map(String::as_str).collect();
            let out = bench.run(&program, dir, &[&first[..], &["init"]].concat())?;
            let error = String::from_utf8_lossy(&out.stderr);
            ensure!(out.status.code() == Some(1), "{program}: {out:?}");
            ensure!(error.contains("Git cannot read"), "{program}: {out:?}");
            ensure!(error.contains(&words), "{program}: no {words}: {out:?}");
        }
    }
    ensure!(!bench.repo.join(".git/workctl.db").exists());
    Ok(())
}
