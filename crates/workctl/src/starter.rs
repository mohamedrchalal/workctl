//! The first `workctl.toml` of a project: which checks `init` suggests, and how it records the answer.
//!
//! Without the file, a review runs `just check` and `just test`, which few projects have. The checks
//! are commands that run with the permissions of the person, so that person names them: at a prompt,
//! or with `--check`. Finding a likely command in the project never runs or approves it.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::Connection;
use serde_json::Value;

use crate::checkout::operation_at;
use crate::config::{CONFIG_FILE, Checks, Config, Profile, show_command};
use crate::git::{git_bytes, run_git, run_git_with_input, show_path};
use crate::integration_git::pending_publication;
use crate::lease::LeaseLock;
use crate::output::{complain, say};
use crate::prompt;
use crate::rules::{self, Rules, Target};
use crate::setup;
use crate::trust::{self, TrustStatus};

/// Programs with their arguments, in the order in which a review runs them.
pub type Commands = Vec<Vec<String>>;

const MESSAGE: &str = "Set up workctl\n\nReviews run the checks in `workctl.toml` before they publish. Written by `workctl init`.\n";
/// What a shell would act on. workctl starts programs without one, so it would pass these on as text.
const SHELL_ONLY: &[char] = &['|', ';', '<', '>', '&', '$', '`', '*', '?', '(', ')'];

/// Reads commands as somebody would type them, joined by `&&`, into programs with exact arguments.
// @spec WCTL-SETUP-009
pub fn parse(text: &str) -> Result<Commands, String> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '&') if chars.next_if_eq(&'&').is_some() => {
                words.extend(word.take());
                commands.push(std::mem::take(&mut words));
            }
            (None, _) if c.is_whitespace() => words.extend(word.take()),
            (None, _) if SHELL_ONLY.contains(&c) => {
                return Err(format!(
                    "`{c}` needs a shell, and checks run without one; put the command in a script and name that, or quote the argument if it is meant literally"
                ));
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("a quotation mark is not closed".to_owned());
    }
    words.extend(word);
    commands.push(words);
    for command in &commands {
        match command.first() {
            None => return Err("a command is missing".to_owned()),
            Some(program) if program.contains('=') => {
                return Err(format!(
                    "`{program}` sets a variable, which needs a shell; put the command in a script and name that"
                ));
            }
            Some(_) => {}
        }
    }
    Ok(commands)
}

/// Shows commands in the form that [`parse`] reads.
fn show(commands: &[Vec<String>]) -> String {
    commands
        .iter()
        .map(|command| show_command(command))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// The files at the top of one commit. Agents and reviews see only what is committed.
struct Project<'a> {
    root: &'a Path,
    commit: &'a str,
    names: Vec<String>,
}

impl<'a> Project<'a> {
    fn read(root: &'a Path, commit: &'a str) -> Result<Self> {
        let names = git_bytes(Some(root), &["ls-tree", "-z", "--name-only", commit])?;
        Ok(Self {
            root,
            commit,
            names: String::from_utf8_lossy(&names)
                .split_terminator('\0')
                .map(str::to_owned)
                .collect(),
        })
    }

    fn has(&self, name: &str) -> bool {
        self.names.iter().any(|own| own == name)
    }

    /// Content of the first of these files that exists, or nothing if it cannot be read. A
    /// suggestion is not worth an error.
    fn text(&self, names: &[&str]) -> String {
        let Some(name) = names.iter().find(|name| self.has(name)) else {
            return String::new();
        };
        let blob = format!("{}:{name}", self.commit);
        git_bytes(Some(self.root), &["cat-file", "blob", &blob])
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    }

    /// Whether `just check` and `just test`, which run without a `workctl.toml`, exist.
    fn has_builtin_checks(&self) -> bool {
        let recipes = self.text(&["justfile", "Justfile", ".justfile"]);
        has_recipe(&recipes, "check") && has_recipe(&recipes, "test")
    }

    fn profile(&self) -> Profile {
        if self.has("Cargo.toml") {
            Profile::Rust
        } else {
            Profile::Generic
        }
    }

    /// A command that probably tests this project. A review runs in a checkout of its own, without
    /// the packages that were installed elsewhere, so the installation comes first where it matters.
    // @spec WCTL-SETUP-010
    fn suggestion(&self) -> Option<Commands> {
        let typed = if self.has("package.json") {
            self.node_checks()?
        } else if self.has("Cargo.toml") {
            "cargo test"
        } else if self.has("go.mod") {
            "go test ./..."
        } else if self.has("uv.lock") {
            "uv run pytest"
        } else if has_recipe(&self.text(&["Makefile", "makefile", "GNUmakefile"]), "test") {
            "make test"
        } else {
            return None;
        };
        parse(typed).ok()
    }

    fn node_checks(&self) -> Option<&'static str> {
        let package: Value = serde_json::from_str(&self.text(&["package.json"])).ok()?;
        let test = package["scripts"]["test"].as_str()?;
        // What `npm init` writes. It always fails.
        if test.trim().is_empty() || test.contains("no test specified") {
            return None;
        }
        let installs = ["dependencies", "devDependencies"]
            .iter()
            .any(|kind| package[kind].as_object().is_some_and(|all| !all.is_empty()));
        let (with_install, alone) = if self.has("pnpm-lock.yaml") {
            ("pnpm install --frozen-lockfile && pnpm test", "pnpm test")
        } else if self.has("yarn.lock") {
            ("yarn install && yarn test", "yarn test")
        } else if self.has("bun.lock") || self.has("bun.lockb") {
            (
                "bun install --frozen-lockfile && bun run test",
                "bun run test",
            )
        } else if self.has("package-lock.json") || self.has("npm-shrinkwrap.json") {
            ("npm ci && npm test", "npm test")
        } else {
            ("npm install --no-package-lock && npm test", "npm test")
        };
        Some(if installs { with_install } else { alone })
    }
}

/// Whether a justfile or makefile has a recipe of this name.
fn has_recipe(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        let line = line.strip_prefix('@').unwrap_or(line);
        line.strip_prefix(name)
            .filter(|rest| rest.starts_with([':', ' ', '\t']))
            .and_then(|rest| rest.split_once(':'))
            .is_some_and(|(_, after)| !after.starts_with('='))
    })
}

/// What somebody typed when they were asked for the checks.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Use(Commands),
    Later,
    Unclear(String),
}

/// No answer at all means "later": running a command takes somebody who said so.
// @spec WCTL-SETUP-010
fn read_answer(typed: Option<&str>, suggested: Option<&Commands>) -> Answer {
    let Some(typed) = typed else {
        return Answer::Later;
    };
    match typed.to_lowercase().as_str() {
        "n" | "no" => Answer::Later,
        "" => suggested.map_or(Answer::Later, |commands| Answer::Use(commands.clone())),
        "y" | "yes" => suggested.map_or_else(
            || Answer::Unclear("type the command itself".to_owned()),
            |commands| Answer::Use(commands.clone()),
        ),
        _ => match parse(typed) {
            Ok(commands) => Answer::Use(commands),
            Err(why) => Answer::Unclear(why),
        },
    }
}

fn ask_for_checks(branch: &str, suggested: Option<&Commands>) -> Result<Option<Commands>> {
    let offer = suggested.map_or_else(
        || "Type it, such as `npm test`, or press Enter to decide later:".to_owned(),
        |commands| {
            format!(
                "Press Enter for `{}`, type another command, or `n` to decide later:",
                show(commands)
            )
        },
    );
    let mut question = format!(
        "\nWhich command proves that this project works? Every review runs it, with your permissions, before it publishes.\nworkctl commits your answer to `{branch}`, in `{CONFIG_FILE}`.\n{offer}"
    );
    loop {
        match read_answer(prompt::ask(&question)?.as_deref(), suggested) {
            Answer::Use(commands) => return Ok(Some(commands)),
            Answer::Later => return Ok(None),
            Answer::Unclear(why) => question = format!("{why}. {offer}"),
        }
    }
}

/// Writes the file for these checks, and makes sure that workctl accepts it.
fn file_text(profile: Profile, commands: &[Vec<String>]) -> Result<String> {
    let mut text = format!(
        "# Settings of workctl. The copy on the target branch counts.\n\
         schema_version = 1\n\
         profile = \"{}\"\n\n\
         # Every review runs these before it publishes. A change needs a new approval: `workctl trust`.\n\
         checks = [\n",
        profile.as_str()
    );
    for command in commands {
        // The escapes of a JSON string mean the same in a basic string of TOML.
        let words = command
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?;
        text.push_str("    [");
        text.push_str(&words.join(", "));
        text.push_str("],\n");
    }
    text.push_str("]\n");
    let written = Config::parse(text.as_bytes())
        .map_err(|why| anyhow::anyhow!("these checks cannot be used: {why}"))?;
    ensure!(
        matches!(&written.checks, Checks::Repository(read) if read == commands),
        "these checks cannot be written to `{CONFIG_FILE}`"
    );
    Ok(text)
}

/// Says why `init` cannot put the file on the target branch from here, or `None` if it can.
///
/// The commit moves the branch and adds the file to this checkout, so both must be the user's own
/// and at rest.
// @spec WCTL-SETUP-009
fn obstacle(root: &Path, target: &Target) -> Result<Option<String>> {
    if fs::symlink_metadata(root.join(CONFIG_FILE)).is_ok() {
        return Ok(Some(format!(
            "`{CONFIG_FILE}` is here but not committed on `{}`. Commit it there, then run `workctl init` again",
            target.branch
        )));
    }
    let current = run_git(Some(root), &["branch", "--show-current"])?;
    if current != target.branch {
        return Ok(Some(format!(
            "`{0}` is not checked out here. Run `git switch {0}`, then `workctl init` again",
            target.branch
        )));
    }
    if operation_at(root)?.is_some() || pending_publication(root)? {
        return Ok(Some(
            "Git is in the middle of something in this repository. Finish that, then run `workctl init` again"
                .to_owned(),
        ));
    }
    Ok(None)
}

/// Commits the file on top of `tip` and adds it to this checkout. Staged, changed and untracked
/// files stay as they are, and the hooks of `git commit` do not run.
// @spec WCTL-SETUP-009
fn commit_file(root: &Path, target: &Target, tip: &str, text: &str) -> Result<()> {
    let blob = run_git_with_input(root, &["hash-object", "-w", "--stdin"], text.as_bytes())?;
    let mut entries = git_bytes(Some(root), &["ls-tree", "-z", tip])?;
    entries.extend(format!("100644 blob {blob}\t{CONFIG_FILE}\0").into_bytes());
    // `--missing`, because a partial clone does not have every file.
    let tree = run_git_with_input(root, &["mktree", "-z", "--missing"], &entries)?;
    let (commit, _) = setup::commit_tree(root, &tree, Some(tip), MESSAGE)?;

    let path = root.join(CONFIG_FILE);
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .with_context(|| format!("failed to write {}", show_path(&path)))?;
    // The old value makes Git refuse if somebody published in the meantime.
    let moved = run_git(
        Some(root),
        &[
            "update-ref",
            "-m",
            "workctl init: add workctl.toml",
            &target.full_ref(),
            &commit,
            tip,
        ],
    );
    if let Err(error) = moved {
        // Written a moment ago, and in no commit.
        let _ = fs::remove_file(&path);
        return Err(error).with_context(|| format!("nothing was committed to `{}`", target.branch));
    }
    let entry = format!("100644,{blob},{CONFIG_FILE}");
    if let Err(error) = run_git(
        Some(root),
        &["update-index", "--add", "--cacheinfo", &entry],
    ) {
        complain!(
            "note: `{CONFIG_FILE}` is committed, but Git's index could not be updated: run `git add {CONFIG_FILE}` ({error:#})"
        );
    }
    Ok(())
}

/// Gives the project its checks, if it has none yet and somebody names them. Whoever names a command
/// here has approved it.
// @spec WCTL-SETUP-009, WCTL-SETUP-010
pub fn run(
    conn: &mut Connection,
    common_dir: &Path,
    root: &Path,
    named: Option<Commands>,
) -> Result<()> {
    let rules = match rules::load(Some(conn), root) {
        Ok(rules) => rules,
        Err(error) if named.is_none() => {
            complain!("note: {error:#}");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let branch = &rules.target.branch;
    let Some(tip) = rules.commit.as_deref() else {
        // `init` has pointed out the missing branch already.
        ensure!(
            named.is_none(),
            "there is no local branch `{branch}` for `{CONFIG_FILE}`; name yours with `--target <BRANCH>`"
        );
        return Ok(());
    };
    if rules.blob.is_some() {
        return approve(conn, root, &rules, named);
    }
    let project = Project::read(root, tip)?;
    if named.is_none() && project.has_builtin_checks() {
        return Ok(());
    }
    let obstacle = obstacle(root, &rules.target)?;
    let commands = match (named, obstacle) {
        (Some(_), Some(why)) => bail!("{why}"),
        (None, Some(why)) => {
            complain!("note: reviews have no check for this project yet. {why}");
            return Ok(());
        }
        (Some(commands), None) => commands,
        (None, None) => {
            let suggested = project.suggestion();
            if !prompt::attended() {
                let example = suggested
                    .as_ref()
                    .map_or_else(|| "<COMMAND>".to_owned(), |commands| show(commands));
                complain!(
                    "note: reviews have no check for this project yet. Ask the user which command proves that it works, then run `workctl init --check \"{example}\"`"
                );
                return Ok(());
            }
            let Some(commands) = ask_for_checks(branch, suggested.as_ref())? else {
                complain!(
                    "note: nothing can be reviewed until you name a check. `workctl init` asks again"
                );
                return Ok(());
            };
            commands
        }
    };
    let text = file_text(project.profile(), &commands)?;
    {
        // Claims and publications start from the target branch.
        let _lock = LeaseLock::acquire(common_dir)?;
        commit_file(root, &rules.target, tip, &text)?;
    }
    trust::approve(conn, root, &commands)?;
    say!(
        "Committed `{CONFIG_FILE}` to `{branch}`. Every review runs: {}",
        show(&commands)
    )
}

/// The project has its settings already, and this clone may still have to approve the checks.
// @spec WCTL-SETUP-010, WCTL-TRUST-001
fn approve(
    conn: &mut Connection,
    root: &Path,
    rules: &Rules,
    named: Option<Commands>,
) -> Result<()> {
    let branch = &rules.target.branch;
    let commands = rules.config.checks.commands();
    if let Some(named) = named {
        ensure!(
            named == commands,
            "`{CONFIG_FILE}` on `{branch}` already has settings, and its checks are not the ones you named; change them in the file, commit it, and approve them with `workctl trust`"
        );
        trust::approve(conn, root, &commands)?;
        return say!("Approved for this clone: {}", show(&commands));
    }
    let status = trust::status(Some(conn), &rules.config.checks)?;
    if status == TrustStatus::Missing {
        complain!(
            "note: nothing can be reviewed yet: add `checks` to `{CONFIG_FILE}` on `{branch}`"
        );
    }
    if status != TrustStatus::Untrusted {
        return Ok(());
    }
    if prompt::attended() {
        let question = format!(
            "\nEvery review in this project runs these commands, with your permissions:\n\n  {}\n\nThey come from `{CONFIG_FILE}` on `{branch}`. May they run on this computer? [y/N]",
            commands
                .iter()
                .map(|command| show_command(command))
                .collect::<Vec<_>>()
                .join("\n  ")
        );
        if prompt::agrees(prompt::ask(&question)?.as_deref(), false) {
            trust::approve(conn, root, &commands)?;
            return say!("Approved for this clone. Any change needs approval again");
        }
    }
    if let Some(why) = trust::unapproved(conn, root) {
        complain!("note: {why}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(list: &[&[&str]]) -> Commands {
        list.iter()
            .map(|words| words.iter().map(|word| (*word).to_owned()).collect())
            .collect()
    }

    // @spec WCTL-SETUP-009
    #[test]
    fn typed_commands_become_programs_with_exact_arguments() {
        let read = parse("  npm ci&&npm  test -- --name \"round up\" '' 'a*b' ");
        let wanted: &[&[&str]] = &[
            &["npm", "ci"],
            &["npm", "test", "--", "--name", "round up", "", "a*b"],
        ];
        assert_eq!(read, Ok(commands(wanted)));
        for (typed, part) in [
            ("npm test | cat", "`|` needs a shell"),
            ("npm test & npm run lint", "`&` needs a shell"),
            ("pytest tests/*.py", "`*` needs a shell"),
            ("echo $HOME", "`$` needs a shell"),
            ("CI=1 npm test", "sets a variable"),
            ("npm test &&", "a command is missing"),
            ("", "a command is missing"),
            ("echo \"open", "not closed"),
        ] {
            let refused = parse(typed).err().unwrap_or_default();
            assert!(refused.contains(part), "{typed}: {refused}");
        }
    }

    // @spec WCTL-SETUP-010
    #[test]
    fn only_an_answer_makes_a_suggestion_count() {
        let suggested = commands(&[&["npm", "test"]]);
        let offer = Some(&suggested);
        for later in [None, Some("n"), Some("No")] {
            assert_eq!(read_answer(later, offer), Answer::Later);
            assert_eq!(read_answer(later, None), Answer::Later);
        }
        for yes in ["", "y", "YES"] {
            assert_eq!(
                read_answer(Some(yes), offer),
                Answer::Use(suggested.clone())
            );
        }
        assert_eq!(read_answer(Some(""), None), Answer::Later);
        assert!(matches!(read_answer(Some("yes"), None), Answer::Unclear(_)));
        assert!(matches!(
            read_answer(Some("a | b"), offer),
            Answer::Unclear(_)
        ));
        assert_eq!(
            read_answer(Some("make check"), offer),
            Answer::Use(commands(&[&["make", "check"]]))
        );
    }

    // @spec WCTL-SETUP-010
    #[test]
    fn a_recipe_is_a_line_that_starts_with_its_name() {
        let text = "flags := -v\n@check:\n    cargo check\ntest filter='': check\n    x\nlint:=1\n";
        assert!(has_recipe(text, "check"));
        assert!(has_recipe(text, "test"));
        for name in ["flags", "lint", "tes", "cargo", "x"] {
            assert!(!has_recipe(text, name), "{name}");
        }
    }

    // @spec WCTL-SETUP-009
    #[test]
    fn the_written_file_means_what_was_typed() -> Result<()> {
        let odd = commands(&[
            &["tool", "a \"b\" \\ c", "tab\there", "é"],
            &["npm", "test"],
        ]);
        let text = file_text(Profile::Generic, &odd)?;
        assert!(text.contains("    [\"npm\", \"test\"],\n"), "{text}");
        // A program that workctl would refuse later is refused now.
        let outside = commands(&[&["../tool"]]);
        assert!(file_text(Profile::Rust, &outside).is_err());
        Ok(())
    }
}
