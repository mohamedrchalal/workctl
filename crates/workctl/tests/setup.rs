//! What `init` does for someone who starts from nothing, and what it leaves alone.

#[path = "support/command.rs"]
mod command;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/identity.rs"]
mod identity;
#[path = "support/program.rs"]
mod program;
#[path = "support/resolved.rs"]
mod resolved;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, ensure};

use folder::Folder;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

/// An empty directory inside a disposable one, with Git settings of its own.
struct Place {
    root: Folder,
    dir: PathBuf,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Place {
    fn new(identity: bool) -> Result<Self> {
        let root = folder::create("workctl setup")?;
        let place = Self {
            dir: root.join("shop"),
            root,
        };
        fs::create_dir(&place.dir)?;
        let user = if identity {
            "[user]\n\tname = Setup test\n\temail = setup@example.invalid\n"
        } else {
            "[user]\n\tuseConfigOnly = true\n"
        };
        fs::write(place.root.join("gitconfig"), user)?;
        Ok(place)
    }

    fn command(&self, dir: &Path, program: &str, args: &[&str]) -> Command {
        let mut command = command::at(Some(dir), program);
        command
            .args(args)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // A repository around the temporary directory must not be found.
            .env("GIT_CEILING_DIRECTORIES", &*self.root)
            .env_remove("EMAIL");
        command
    }

    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<Output> {
        Ok(self.command(dir, program, args).output()?)
    }

    /// Git's own words, not translated, about a folder where it finds no usable repository. They
    /// differ between versions, so the test asks instead of knowing them.
    fn complaint(&self) -> Result<String> {
        let out = self
            .command(&self.dir, "git", &["rev-parse", "--git-common-dir"])
            .env("LC_ALL", "C")
            .output()?;
        let words = text(&out.stderr).trim().to_owned();
        ensure!(
            !out.status.success() && words.starts_with("fatal: "),
            "{out:?}"
        );
        Ok(words)
    }

    /// Runs workctl and returns both of its outputs.
    fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(&self.dir, WORKCTL, args)?;
        let shown = text(&out.stdout) + &text(&out.stderr);
        ensure!(out.status.success(), "{args:?}: {shown}");
        Ok(shown)
    }

    fn refused(&self, args: &[&str], part: &str) -> Result<()> {
        let out = self.run(&self.dir, WORKCTL, args)?;
        let error = text(&out.stderr);
        ensure!(
            out.status.code() == Some(1) && error.contains(part),
            "{args:?} should be refused with `{part}`: {error}"
        );
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.git_in(&self.dir, args)
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let out = self.run(dir, "git", args)?;
        ensure!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        Ok(text(&out.stdout).trim().to_owned())
    }

    fn add_and_claim(&self) -> Result<PathBuf> {
        let add = [
            "add",
            "APP-1",
            "--segment",
            "a",
            "--title",
            "T",
            "--scope",
            "**",
        ];
        self.ok(&add)?;
        self.ok(&["claim", "APP-1", "--agent", "ada"])?;
        Ok(self.root.join("wt-app-1"))
    }
}

// @spec WCTL-SETUP-001
#[test]
fn a_repository_is_never_created_without_consent() -> Result<()> {
    let place = Place::new(true)?;
    // Tests have no terminal, like most agents, so there is nobody to ask.
    place.refused(&["init"], "Ask the user whether to create one")?;
    place.refused(&["status"], "`workctl init` can set one up")?;
    ensure!(fs::read_dir(&place.dir)?.next().is_none());

    place.refused(&["init", "--create-repo", "--target", "task/x"], "--target")?;
    ensure!(fs::read_dir(&place.dir)?.next().is_none());

    // A checkout whose repository is gone is a problem to look at, not a place for a new one.
    fs::write(place.dir.join(".git"), "gitdir: ./gone\n")?;
    let wanted = format!("failed (exit Some(128)): {}", place.complaint()?);
    for args in [&["init"][..], &["init", "--create-repo"], &["status"]] {
        place.refused(args, &wanted)?;
    }
    ensure!(fs::read_to_string(place.dir.join(".git"))? == "gitdir: ./gone\n");
    ensure!(fs::read_dir(&place.dir)?.count() == 1);
    Ok(())
}

/// Git writes `/` between folders on Windows too, and the names that workctl adds must not differ.
/// The tests of the hook look at the messages of `init --hook`.
// @spec WCTL-OUT-003
#[test]
fn init_shows_a_path_with_one_kind_of_separator() -> Result<()> {
    let place = Place::new(true)?;
    // Windows keeps the name by which somebody went to a folder. Other systems resolve links.
    let here = if cfg!(windows) {
        place.dir.to_string_lossy().replace('\\', "/")
    } else {
        resolved::name(&place.dir)?
    };
    place.refused(&["init"], &format!("`{here}` is not in a Git repository"))?;
    let shown = place.ok(&["init", "--create-repo"])?;
    for message in [
        format!("Created a Git repository in {here}\n"),
        "/shop/.git/workctl.db\n".to_owned(),
    ] {
        ensure!(shown.contains(&message), "`{message}` missing: {shown}");
    }
    // Nobody can open a folder as the lock file.
    let lock = place.dir.join(".git/workctl-lease.lock");
    fs::remove_file(&lock)?;
    fs::create_dir(&lock)?;
    for args in [&["init"][..], &["init", "--hook"]] {
        place.refused(args, "/shop/.git/workctl-lease.lock")?;
    }
    Ok(())
}

// @spec WCTL-SETUP-001, WCTL-SETUP-002, WCTL-SETUP-003
#[test]
fn an_empty_directory_is_ready_for_a_claim_after_one_command() -> Result<()> {
    let place = Place::new(true)?;
    place.ok(&["init", "--create-repo"])?;
    ensure!(place.git(&["log", "--format=%an %s"])? == "Setup test Start repository");
    ensure!(place.git(&["symbolic-ref", "HEAD"])? == "refs/heads/main");

    let tree = place.add_and_claim()?;
    ensure!(tree.join(".worktree-lease.json").is_file());
    fs::write(tree.join("a.txt"), "a\n")?;
    place.git_in(&tree, &["add", "."])?;
    let staged = place.git_in(&tree, &["diff", "--cached", "--name-only"])?;
    ensure!(staged == "a.txt", "{staged}");
    ensure!(place.git(&["status", "--porcelain"])?.is_empty());

    let commits = place.git(&["rev-parse", "HEAD"])?;
    let exclude = fs::read(place.dir.join(".git/info/exclude"))?;
    place.ok(&["init", "--create-repo"])?;
    ensure!(place.git(&["rev-parse", "HEAD"])? == commits);
    ensure!(fs::read(place.dir.join(".git/info/exclude"))? == exclude);
    Ok(())
}

// @spec WCTL-SETUP-002
#[test]
fn the_first_commit_takes_nothing_that_is_already_there() -> Result<()> {
    let place = Place::new(false)?;
    place.git(&["init", "-q", "-b", "trunk"])?;
    fs::write(place.dir.join("staged.txt"), "staged\n")?;
    fs::write(place.dir.join(".env"), "SECRET=1\n")?;
    place.git(&["add", "staged.txt"])?;
    let before = place.git(&["status", "--porcelain"])?;

    place.refused(&["claim", "APP-1", "--agent", "ada"], "no commits")?;
    let shown = place.ok(&["init"])?;
    for part in [
        "first commit on `trunk`",
        "Target branch: trunk",
        "are not committed",
        "does not know your name",
    ] {
        ensure!(shown.contains(part), "`{part}` missing: {shown}");
    }
    ensure!(place.git(&["ls-tree", "-r", "HEAD"])?.is_empty());
    ensure!(place.git(&["status", "--porcelain"])? == before);
    ensure!(place.git(&["log", "--format=%an <%ae>"])? == "workctl <workctl@localhost>");
    place.add_and_claim()?;
    Ok(())
}

// @spec WCTL-SETUP-002, WCTL-SETUP-004
#[test]
fn a_repository_with_commits_gets_no_new_ones() -> Result<()> {
    let place = Place::new(true)?;
    place.git(&["init", "-q", "-b", "trunk"])?;
    place.git(&["commit", "-q", "--allow-empty", "-m", "base"])?;
    let head = place.git(&["rev-parse", "HEAD"])?;
    let shown = place.ok(&["init"])?;
    ensure!(shown.contains("workctl init --target trunk"), "{shown}");
    // Whoever pastes the command must not run the rest of the name.
    place.git(&["switch", "-q", "-c", "odd;pwd"])?;
    let shown = place.ok(&["init"])?;
    ensure!(shown.contains("workctl init --target <BRANCH>"), "{shown}");
    place.git(&["switch", "-q", "trunk"])?;
    place.git(&["branch", "-q", "-d", "odd;pwd"])?;
    // An orphan branch has no commits, but the repository does.
    place.git(&["symbolic-ref", "HEAD", "refs/heads/fresh"])?;
    place.ok(&["init"])?;
    ensure!(place.git(&["rev-list", "--all"])? == head);
    ensure!(place.git(&["symbolic-ref", "HEAD"])? == "refs/heads/fresh");
    Ok(())
}

// @spec WCTL-SETUP-003
#[test]
fn ignore_rules_are_added_to_what_is_there_and_reach_older_clones() -> Result<()> {
    let place = Place::new(true)?;
    place.ok(&["init", "--create-repo"])?;
    let exclude = place.dir.join(".git/info/exclude");
    // A clone that an older version set up, with rules of its own and no final newline.
    fs::write(&exclude, "*.local")?;
    let tree = place.add_and_claim()?;
    let rules = fs::read_to_string(&exclude)?;
    ensure!(rules.starts_with("*.local\n"), "{rules}");
    ensure!(place.git_in(&tree, &["status", "--porcelain"])?.is_empty());
    ensure!(!place.dir.join(".gitignore").exists());
    Ok(())
}

// @spec WCTL-SETUP-008
#[test]
fn a_repository_is_not_requested_inside_another_one_by_accident() -> Result<()> {
    let place = Place::new(true)?;
    place.git(&["init", "-q", "-b", "trunk"])?;
    let below = place.dir.join("tools/new app");
    fs::create_dir_all(&below)?;
    let out = place.run(&below, WORKCTL, &["init", "--create-repo"])?;
    let error = text(&out.stderr);
    ensure!(out.status.code() == Some(1), "{error}");
    let top = place.git(&["rev-parse", "--show-toplevel"])?;
    ensure!(error.contains(&format!("`{top}`")), "{error}");
    ensure!(error.contains("`workctl init` without"), "{error}");
    // Neither repository changed: no new one, no ledger, no commit and no ignore rule.
    ensure!(fs::read_dir(&below)?.next().is_none());
    ensure!(!place.dir.join(".git/workctl.db").exists());
    ensure!(place.git(&["rev-list", "--all"])?.is_empty());
    let exclude = fs::read_to_string(place.dir.join(".git/info/exclude")).unwrap_or_default();
    ensure!(!exclude.contains("lease"), "{exclude}");

    // Without the option, `init` sets up the surrounding repository from anywhere in it.
    let out = place.run(&below, WORKCTL, &["init"])?;
    ensure!(out.status.success(), "{}", text(&out.stderr));
    ensure!(place.dir.join(".git/workctl.db").is_file());
    // At the top, the option asks for what is there already.
    place.ok(&["init", "--create-repo"])?;
    Ok(())
}

impl Place {
    /// A repository on `main` with these files in its only commit.
    fn with_project(files: &[(&str, &str)]) -> Result<Self> {
        let place = Self::new(true)?;
        place.git(&["init", "-q", "-b", "main"])?;
        for (name, content) in files {
            fs::write(place.dir.join(name), content)?;
        }
        place.git(&["add", "."])?;
        place.git(&["commit", "-q", "--allow-empty", "-m", "base"])?;
        Ok(place)
    }

    /// Does a task, hands it over and returns what `verify` answers.
    fn verify_a_task(&self) -> Result<String> {
        let identity = |shown: &str, name: &str| {
            shown
                .lines()
                .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
                .map(str::to_owned)
                .with_context(|| format!("no {name} in: {shown}"))
        };
        let tree = self.root.join("wt-app-1");
        let add = [
            "add",
            "APP-1",
            "--segment",
            "a",
            "--title",
            "T",
            "--scope",
            "**",
        ];
        self.ok(&add)?;
        let shown = self.ok(&["claim", "APP-1", "--agent", "ada"])?;
        let claim = identity(&shown, "WORKCTL_CLAIM")?;
        fs::write(tree.join("new.txt"), "new\n")?;
        self.git_in(&tree, &["add", "new.txt"])?;
        self.git_in(&tree, &["commit", "-q", "-m", "work"])?;
        self.ok(&[
            "finish",
            "APP-1",
            "--agent",
            "ada",
            "--claim",
            &claim,
            "--summary",
            "S",
        ])?;
        let shown = self.ok(&["integrate", "claim", "APP-1", "--agent", "bo"])?;
        let review = identity(&shown, "WORKCTL_REVIEW")?;
        let verify = [
            "integrate",
            "verify",
            "APP-1",
            "--agent",
            "bo",
            "--review",
            &review,
        ];
        Ok(text(&self.run(&tree, WORKCTL, &verify)?.stderr))
    }

    fn trusted(&self) -> Result<bool> {
        Ok(self.ok(&["trust"])?.contains("\nTrusted."))
    }
}

// @spec WCTL-SETUP-009, WCTL-SETUP-011
#[test]
fn a_named_check_is_committed_alone_and_approved() -> Result<()> {
    let place = Place::with_project(&[("a.txt", "a\n")])?;
    let base = place.git(&["rev-parse", "HEAD"])?;
    // Work of the user in every state, and a hook that refuses every commit.
    fs::write(place.dir.join("a.txt"), "changed\n")?;
    fs::write(place.dir.join("staged.txt"), "staged\n")?;
    fs::write(place.dir.join("new.txt"), "new\n")?;
    place.git(&["add", "staged.txt"])?;
    executable::write(
        &place.dir.join(".git/hooks/pre-commit"),
        "#!/bin/sh\nexit 1\n",
    )?;
    let before = place.git(&["status", "--porcelain"])?;

    let shown = place.ok(&[
        "init",
        "--check",
        "git --version && git status",
        "--check",
        "git log",
    ])?;
    for part in [
        "Committed `workctl.toml` to `main`",
        "git --version && git status && git log",
        "run `workctl guide` and follow it",
    ] {
        ensure!(shown.contains(part), "`{part}` missing: {shown}");
    }
    ensure!(place.git(&["rev-parse", "HEAD^"])? == base);
    ensure!(place.git(&["diff", "--name-only", "HEAD^", "HEAD"])? == "workctl.toml");
    ensure!(place.git(&["status", "--porcelain"])? == before);
    ensure!(place.git(&["symbolic-ref", "HEAD"])? == "refs/heads/main");
    ensure!(place.trusted()?);
    let config = place.ok(&["config"])?;
    ensure!(config.contains("profile          generic"), "{config}");

    // The same answer again changes nothing, and another one is not taken for it.
    let head = place.git(&["rev-parse", "HEAD"])?;
    place.ok(&["trust", "--revoke"])?;
    let again = ["init", "--check", "git --version && git status && git log"];
    place.ok(&again)?;
    ensure!(place.trusted()?);
    place.refused(&["init", "--check", "git log"], "already has settings")?;
    ensure!(place.git(&["rev-parse", "HEAD"])? == head);
    Ok(())
}

// @spec WCTL-SETUP-009
#[test]
fn a_check_that_cannot_be_recorded_changes_nothing() -> Result<()> {
    let place = Place::new(true)?;
    let typed = ["init", "--create-repo", "--check", "npm test | cat"];
    place.refused(&typed, "means something to a shell")?;
    let open = [
        "init",
        "--create-repo",
        "--check",
        "echo 'a",
        "--check",
        "b'",
    ];
    place.refused(&open, "a quotation mark is not closed")?;
    place.refused(&["init", "--create-repo", "--check", "../tool"], "../tool")?;
    ensure!(fs::read_dir(&place.dir)?.next().is_none());

    let place = Place::with_project(&[("Cargo.toml", "")])?;
    let base = place.git(&["rev-parse", "HEAD"])?;
    let check = ["init", "--check", "git log"];
    fs::write(place.dir.join("workctl.toml"), "mine\n")?;
    place.refused(&check, "not committed on `main`")?;
    ensure!(fs::read_to_string(place.dir.join("workctl.toml"))? == "mine\n");
    fs::remove_file(place.dir.join("workctl.toml"))?;

    place.git(&["switch", "-q", "-c", "topic"])?;
    place.refused(&check, "`main` is not checked out here")?;
    place.git(&["switch", "-q", "main"])?;
    fs::write(place.dir.join(".git/MERGE_HEAD"), format!("{base}\n"))?;
    place.refused(&check, "in the middle of something")?;
    fs::remove_file(place.dir.join(".git/MERGE_HEAD"))?;
    // A file that is only staged exists nowhere else.
    fs::write(place.dir.join("workctl.toml"), "staged\n")?;
    place.git(&["add", "workctl.toml"])?;
    fs::remove_file(place.dir.join("workctl.toml"))?;
    place.refused(&check, "not committed on `main`")?;
    ensure!(place.git(&["show", ":workctl.toml"])? == "staged");
    place.git(&["rm", "-q", "--cached", "workctl.toml"])?;
    ensure!(place.git(&["status", "--porcelain"])?.is_empty());

    // Another program holds the index, or a hook refuses that the branch moves. The file stays for
    // the user to commit, and is not mistaken for one that is in force.
    let lock = place.dir.join(".git/index.lock");
    let hook = place.dir.join(".git/hooks/reference-transaction");
    for (obstacle, state) in [(&lock, "?? workctl.toml"), (&hook, "A  workctl.toml")] {
        executable::write(obstacle, "#!/bin/sh\nexit 1\n")?;
        place.refused(&check, "could not be committed to `main`")?;
        fs::remove_file(obstacle)?;
        ensure!(place.git(&["status", "--porcelain"])? == state);
        ensure!(place.git(&["rev-parse", "main"])? == base);
        place.refused(&check, "not committed on `main`")?;
        place.git(&[
            "rm",
            "-q",
            "-f",
            "--cached",
            "--ignore-unmatch",
            "workctl.toml",
        ])?;
        fs::remove_file(place.dir.join("workctl.toml"))?;
    }
    ensure!(place.git(&["rev-parse", "main"])? == base);
    ensure!(place.git(&["status", "--porcelain"])?.is_empty());

    place.ok(&check)?;
    let config = place.ok(&["config"])?;
    ensure!(config.contains("profile          rust"), "{config}");
    Ok(())
}

// @spec WCTL-SETUP-010
#[test]
fn without_a_terminal_init_says_what_to_ask_the_user() -> Result<()> {
    let tested = "{\"scripts\": {\"test\": \"node --test\"}}";
    let packages = "{\"scripts\": {\"test\": \"jest\"}, \"devDependencies\": {\"jest\": \"1\"}}";
    let untested = "{\"scripts\": {\"test\": \"echo \\\"Error: no test specified\\\" && exit 1\"}}";
    let cases: [(&[(&str, &str)], &str); 8] = [
        (&[("package.json", tested)], "npm test"),
        (
            &[("package.json", packages), ("package-lock.json", "{}")],
            "npm ci && npm test",
        ),
        (
            &[("package.json", packages), ("pnpm-lock.yaml", "")],
            "pnpm install --frozen-lockfile && pnpm test",
        ),
        (&[("package.json", untested)], "<COMMAND>"),
        (&[("package.json", "not JSON")], "<COMMAND>"),
        (&[("Cargo.toml", "")], "cargo test"),
        (&[("Makefile", "all:\n\ntest: all\n")], "make test"),
        (&[], "<COMMAND>"),
    ];
    for (files, wanted) in cases {
        let place = Place::with_project(files)?;
        let base = place.git(&["rev-parse", "HEAD"])?;
        let shown = place.ok(&["init"])?;
        let advice = format!(
            "Ask the user which command proves that it works, then run `workctl init --check \"{wanted}\"`"
        );
        ensure!(shown.contains(&advice), "`{advice}` missing: {shown}");
        ensure!(place.git(&["rev-parse", "HEAD"])? == base);
        ensure!(!place.dir.join("workctl.toml").exists());
    }
    let place = Place::with_project(&[("justfile", "check:\n    a\ntest:\n    b\n")])?;
    let shown = place.ok(&["init"])?;
    ensure!(!shown.contains("no check"), "{shown}");
    // A review would not find this one.
    let place = Place::with_project(&[(".justfile", "check:\n    a\ntest:\n    b\n")])?;
    let shown = place.ok(&["init"])?;
    ensure!(shown.contains("no check"), "{shown}");

    // Nothing is committed in a new project, so the files in the folder have to do.
    let place = Place::new(true)?;
    fs::write(place.dir.join("Cargo.toml"), "")?;
    let shown = place.ok(&["init", "--create-repo"])?;
    ensure!(shown.contains("--check \"cargo test\""), "{shown}");
    place.ok(&["init", "--check", "cargo test"])?;
    let written = fs::read_to_string(place.dir.join("workctl.toml"))?;
    ensure!(written.contains("profile = \"rust\""), "{written}");
    ensure!(place.git(&["ls-files"])? == "workctl.toml");

    // Checks that arrive with a project run only after somebody has agreed.
    let settings = "schema_version = 1\nprofile = \"generic\"\nchecks = [[\"git\", \"log\"]]\n";
    let place = Place::with_project(&[("workctl.toml", settings)])?;
    let shown = place.ok(&["init"])?;
    ensure!(shown.contains("`workctl trust`"), "{shown}");
    ensure!(!place.trusted()?);
    Ok(())
}

// @spec WCTL-GUIDE-001
#[test]
fn the_guide_renews_short_claims_before_they_expire() -> Result<()> {
    for (length, lease, interval) in [(1, "1 minute", "30 seconds"), (2, "2 minutes", "minute")] {
        let settings =
            format!("schema_version = 1\nprofile = \"generic\"\nlease_minutes = {length}\n");
        let place = Place::with_project(&[("workctl.toml", &settings)])?;
        place.ok(&["init"])?;
        let guide = place.ok(&["guide"])?;
        let shown = guide
            .lines()
            .find(|line| line.contains("The claim ends"))
            .context("missing lease guidance")?;
        ensure!(shown.contains(&format!("after {lease} unless")), "{shown}");
        ensure!(shown.contains(&format!("every {interval}:")), "{shown}");
    }
    Ok(())
}

// @spec WCTL-GUIDE-001
#[test]
fn the_guide_names_the_settings_of_the_project() -> Result<()> {
    let settings = "schema_version = 1\nprofile = \"generic\"\nlease_minutes = 50\nchecks = [[\"git\", \"log\", \"-1\"]]\n";
    let place = Place::with_project(&[("workctl.toml", settings)])?;
    place.refused(&["guide"], "workctl init")?;
    place.refused(&["next"], "workctl init")?;
    place.git(&["branch", "-m", "main", "odd;pwd"])?;
    place.ok(&["init", "--target", "odd;pwd"])?;
    let shown = place.ok(&["guide"])?;
    for part in [
        "publishes finished work to `odd;pwd`",
        "Run `workctl next` in its folder",
        "read the answer",
        "after 50 minutes",
        "every 25 minutes",
        "\n- `git log -1`\n\n",
        "git merge <TARGET BRANCH> ",
        "git diff <TARGET BRANCH>...HEAD ",
    ] {
        ensure!(shown.contains(part), "`{part}` missing: {shown}");
    }
    ensure!(!shown.contains(['{', '}']), "{shown}");
    let by_hand = "Run `workctl verify-write` before each commit";
    ensure!(shown.contains(by_hand), "{shown}");
    place.ok(&["init", "--hook"])?;
    ensure!(!place.ok(&["guide"])?.contains(by_hand));
    Ok(())
}

// @spec WCTL-CHECK-001, WCTL-GUIDE-001, WCTL-SETUP-009
#[test]
fn a_project_without_a_check_is_told_how_to_name_one() -> Result<()> {
    let hint = "workctl init --check \"<COMMAND>\"";
    let place = Place::with_project(&[])?;
    place.ok(&["init"])?;
    let guide = place.ok(&["guide"])?;
    ensure!(guide.contains("None yet, so nothing can be reviewed"));
    ensure!(guide.contains(hint) && !guide.contains("just check"));
    let error = place.verify_a_task()?;
    ensure!(
        error.contains("no `justfile`") && error.contains(hint),
        "{error}"
    );
    // The folder of a task cannot switch to the target branch.
    let tree = place.root.join("wt-app-1");
    let out = place.run(&tree, WORKCTL, &["init", "--check", "git log"])?;
    let error = text(&out.stderr);
    ensure!(
        error.contains("`main` is checked out in ")
            && error.contains("shop. Run the same command there"),
        "{error}"
    );

    let place = Place::with_project(&[("justfile", "check:\n    a\ntest:\n    b\n")])?;
    place.ok(&["init"])?;
    let guide = place.ok(&["guide"])?;
    ensure!(guide.contains("\n- `just check`\n- `just test`\n"));
    // Only `just` knows what an imported file defines.
    let place = Place::with_project(&[("justfile", "import 'ci.just'\n")])?;
    ensure!(!place.ok(&["init"])?.contains("no check"));
    ensure!(place.ok(&["guide"])?.contains("\n- `just check`\n"));

    // One recipe of the two is not enough, and this one imports data, not recipes.
    let place = Place::with_project(&[("justfile", "test:\n    a\nimport-data:\n    b\n")])?;
    ensure!(place.ok(&["init"])?.contains("no check"));
    ensure!(place.ok(&["guide"])?.contains(hint));

    // Without the target branch nothing can be checked either.
    let place = Place::with_project(&[])?;
    place.git(&["branch", "-m", "main", "master"])?;
    place.ok(&["init"])?;
    ensure!(place.ok(&["guide"])?.contains(hint));
    Ok(())
}

/// The shells in which people paste a command here, with the options that make each run one.
fn shells() -> Result<Vec<Vec<String>>> {
    if !cfg!(windows) {
        return Ok(vec![vec!["sh".to_owned(), "-c".to_owned()]]);
    }
    // Git for Windows brings its shell along, but only Git itself is sure to be on `PATH`.
    let out = command::at(None, "git").arg("--exec-path").output()?;
    let git = PathBuf::from(text(&out.stdout).trim());
    let git = git.ancestors().nth(3).context("layout of Git")?;
    let sh = git.join("usr/bin/sh.exe");
    let sh = sh.to_str().context("path")?;
    let power = [
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
    ];
    let both = [&[sh, "-c"][..], &power];
    Ok(both
        .map(|words| words.iter().map(|word| (*word).to_owned()).collect())
        .into())
}

/// Finds the command in a message that has `part` in it.
fn printed<'a>(message: &'a str, part: &str) -> Result<&'a str> {
    let mut commands = message.split('`').skip(1).step_by(2);
    let found = commands.find(|command| command.contains(part));
    found.with_context(|| format!("no command with `{part}` in: {message}"))
}

impl Place {
    /// Runs a command exactly as it was printed.
    fn paste(&self, shell: &[String], dir: &Path, command: &str) -> Result<String> {
        let words: Vec<&str> = shell.iter().map(String::as_str).collect();
        let out = self.run(dir, words[0], &[&words[1..], &[command]].concat())?;
        ensure!(out.status.success(), "{command}: {}", text(&out.stderr));
        Ok(text(&out.stdout))
    }

    fn stage(&self, dir: &Path, contents: &str) -> Result<()> {
        fs::write(dir.join("new.txt"), contents)?;
        self.git_in(dir, &["add", "new.txt"])?;
        Ok(())
    }
}

/// The folder in which the command runs has another checkout registered at the same relative path.
// @spec WCTL-REC-004
#[test]
fn the_advice_about_a_missing_checkout_touches_that_checkout_alone() -> Result<()> {
    let settings = "schema_version = 1\nprofile = \"generic\"\nworktree_path = \"../wt {id}\"\n";
    for shell in shells()? {
        let place = Place::with_project(&[("workctl.toml", settings)])?;
        place.ok(&["init"])?;
        place.add_and_claim()?;
        let claim = identity::of(&place.dir, "APP-1")?;
        let finish = ["finish", "APP-1", "--agent", "ada", "--summary", "s"];
        place.ok(&[&finish[..], &["--allow-empty", "--claim", &claim]].concat())?;
        place.ok(&["reopen", "APP-1"])?;
        let (tree, aside) = (place.root.join("wt app-1"), place.root.join("aside"));
        place.stage(&tree, "only staged\n")?;
        let deep = place.dir.join("deep");
        fs::create_dir(&deep)?;
        let other = place.dir.join("wt app-1");
        place.git(&["worktree", "add", "-q", "-b", "other", "wt app-1"])?;
        place.stage(&other, "of somebody else\n")?;
        fs::rename(&other, place.root.join("other"))?;

        // It was moved.
        fs::rename(&tree, &aside)?;
        let shown = place.ok(&["recover", "APP-1"])?;
        ensure!(shown.contains("move it back and run"), "{shown}");
        fs::rename(&aside, &tree)?;
        place.paste(&shell, &tree, printed(&shown, "repair")?)?;
        ensure!(!place.ok(&["recover", "APP-1"])?.contains("is missing"));

        // It is gone for good.
        fs::remove_dir_all(&tree)?;
        let shown = place.ok(&["recover", "APP-1"])?;
        let staged = place.paste(&shell, &deep, printed(&shown, "--cached")?)?;
        ensure!(staged.contains("+only staged"), "{staged}");
        place.paste(&shell, &deep, printed(&shown, "worktree remove")?)?;
        ensure!(!place.ok(&["recover", "APP-1"])?.contains("is missing"));
        fs::rename(place.root.join("other"), &other)?;
        let staged = place.git_in(&other, &["diff", "--cached"])?;
        ensure!(staged.contains("+of somebody else"), "{staged}");
    }
    Ok(())
}

/// The folder that has the target branch was deleted, and a shell could read its name differently.
// @spec WCTL-SETUP-009
#[test]
fn a_shell_does_not_change_the_name_of_a_missing_checkout() -> Result<()> {
    let init = ["init", "--check", "git log"];
    for shell in shells()? {
        let place = Place::with_project(&[])?;
        place.ok(&["init"])?;
        place.git(&["switch", "-q", "-c", "topic"])?;
        // Without the variable, the first name turns into the second one.
        for (name, branch) in [("gone $WCTL_NONE-x", "main"), ("gone -x", "other")] {
            place.git(&["branch", "-f", "other"])?;
            place.git(&["worktree", "add", "-q", &format!("../{name}"), branch])?;
            fs::remove_dir_all(place.root.join(name))?;
        }
        let out = place.run(&place.dir, WORKCTL, &init)?;
        let error = text(&out.stderr);
        place.paste(&shell, &place.dir, printed(&error, "worktree remove")?)?;
        let left = place.git(&["worktree", "list"])?;
        ensure!(left.contains("gone -x") && !left.contains("NONE"), "{left}");
        // The message does not leave the check out.
        ensure!(error.contains("run the same command again"), "{error}");
        place.git(&["switch", "-q", "main"])?;
        place.ok(&init)?;
        ensure!(place.dir.join("workctl.toml").is_file());
    }
    // No quotation marks suit both shells, so there is nothing to paste.
    let place = Place::with_project(&[])?;
    place.ok(&["init"])?;
    place.git(&["switch", "-q", "-c", "topic"])?;
    place.git(&["worktree", "add", "-q", "../it's $5", "main"])?;
    fs::remove_dir_all(place.root.join("it's $5"))?;
    place.refused(&init, "use `git worktree remove` with its full path")?;
    Ok(())
}

// @spec WCTL-CHECK-001
#[test]
fn a_check_that_leaves_files_behind_is_named_with_them() -> Result<()> {
    let place = Place::with_project(&[])?;
    place.ok(&["init", "--check", "git archive -o übrig.tar HEAD"])?;
    let error = place.verify_a_task()?;
    for part in ["` passed, but", ": übrig.tar"] {
        ensure!(error.contains(part), "`{part}` missing: {error}");
    }
    // One that commits moves the checkout.
    let place = Place::with_project(&[])?;
    let check = "git commit -q --allow-empty -m moved";
    place.ok(&["init", "--check", check])?;
    let error = place.verify_a_task()?;
    ensure!(
        error.contains("moved` passed, but") && !error.contains("folder of the task"),
        "{error}"
    );
    Ok(())
}
