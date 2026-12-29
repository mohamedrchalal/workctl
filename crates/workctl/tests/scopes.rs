//! End-to-end tests for the scopes that `add` accepts and for comparing them without letter case.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/identity.rs"]
mod identity;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::Value;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<Output> {
    command::at(Some(dir), program)
        .args(args)
        .output()
        .with_context(|| format!("launch {program} {args:?}"))
}

fn ok(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let out = run(dir, program, args)?;
    ensure!(
        out.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

/// Runs workctl, requires it to fail and returns its message.
fn refused(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run(dir, WORKCTL, args)?;
    ensure!(!out.status.success(), "{args:?} was accepted");
    Ok(String::from_utf8(out.stderr)?)
}

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Result<Self> {
        let fixture = Self {
            root: folder::create("workctl-scopes")?,
        };
        let repo = fixture.repo();
        fs::create_dir(&repo)?;
        ok(&repo, "git", &["init", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Scope test"),
            ("user.email", "scope-tests@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            ok(&repo, "git", &["config", "--local", key, value])?;
        }
        fs::write(repo.join("base.txt"), "base\n")?;
        ok(&repo, "git", &["add", "."])?;
        ok(&repo, "git", &["commit", "-m", "base"])?;
        ok(&repo, WORKCTL, &["init"])?;
        Ok(fixture)
    }

    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    fn add(&self, id: &str, scope: &str) -> Result<()> {
        ok(&self.repo(), WORKCTL, &add_args(id, scope))?;
        Ok(())
    }

    fn claim(&self, id: &str) -> Result<()> {
        ok(&self.repo(), WORKCTL, &["claim", id, "--agent", id])?;
        Ok(())
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo().join(".git/workctl.db"))?)
    }

    fn stored_scopes(&self, id: &str) -> Result<Vec<String>> {
        let text: String =
            self.db()?
                .query_row("SELECT scope_paths FROM tasks WHERE id = ?1", [id], |row| {
                    row.get(0)
                })?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Gives a task a scope that `add` no longer accepts, as an older version stored it.
    fn store_old_scope(&self, id: &str, scope: &str) -> Result<()> {
        let changed = self.db()?.execute(
            "UPDATE tasks SET scope_paths = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&[scope])?],
        )?;
        ensure!(changed == 1, "there is no task {id}");
        Ok(())
    }

    fn explain(&self, id: &str) -> Result<Value> {
        let text = ok(&self.repo(), WORKCTL, &["explain", id, "--json"])?;
        Ok(serde_json::from_str(&text)?)
    }

    /// Stages exactly one path in a task's checkout. Only the index names it, so that the test does
    /// not depend on whether the file system tells two spellings apart.
    fn stage_only(&self, id: &str, path: &str) -> Result<PathBuf> {
        let tree = self.root.join(format!("wt-{}", id.to_lowercase()));
        ok(&tree, "git", &["read-tree", "HEAD"])?;
        let blob = ok(&tree, "git", &["rev-parse", "HEAD:base.txt"])?;
        let entry = format!("100644,{},{path}", blob.trim());
        ok(
            &tree,
            "git",
            &["update-index", "--add", "--cacheinfo", &entry],
        )?;
        Ok(tree)
    }
}

fn add_args<'a>(id: &'a str, scope: &'a str) -> [&'a str; 8] {
    [
        "add",
        id,
        "--segment",
        "s",
        "--title",
        "t",
        "--scope",
        scope,
    ]
}

// @spec WCTL-SCOPE-004
#[test]
fn add_refuses_scopes_that_do_not_name_files_of_the_repository() -> Result<()> {
    let fixture = Fixture::new()?;
    let repo = fixture.repo();
    for (bad, why) in [
        ("/", "slash"),
        ("/src/**", "slash"),
        (r"\src\**", "slash"),
        ("//server/share/src/**", "slash"),
        (r"\\server\share\src\**", "slash"),
        (r"\\?\C:\work\src\**", "slash"),
        ("C:", "drive"),
        ("C:/work/src/**", "drive"),
        (r"c:\work\src\**", "drive"),
        ("C:src/**", "drive"),
        ("./C:/work/**", "drive"),
        ("..", "`..`"),
        ("../other/**", "`..`"),
        ("src/../docs/**", "`..`"),
        (r"src\..\docs\**", "`..`"),
        ("src/..", "`..`"),
        (".git", ".git"),
        (".git/hooks/**", ".git"),
        (r".GIT\config", ".git"),
        ("./.Git/", ".git"),
        ("vendor/lib/.gIt/config", ".git"),
        ("src/{a}/**", "brace"),
        ("src/{a", "brace"),
        ("b}/**", "brace"),
    ] {
        // A good scope beside it must not hide the bad one.
        for scope in [bad.to_owned(), format!("notes/**, {bad} ,docs/**")] {
            let message = refused(&repo, &add_args("T-1", &scope))?;
            ensure!(message.contains(&format!("scope `{bad}`")), "{message}");
            ensure!(message.contains(why), "{bad}: {message}");
            ensure!(message.contains("such as `src/**`"), "{bad}: {message}");
        }
    }
    // The comma inside the braces ends the scope, so this would become two wrong ones.
    let message = refused(&repo, &add_args("T-1", "docs/**,src/{a,b}/**"))?;
    ensure!(message.contains("scope `src/{a`"), "{message}");
    ensure!(message.contains("list the paths separately"), "{message}");
    for empty in ["", "  ", ",", " , ,"] {
        let message = refused(&repo, &add_args("T-1", empty))?;
        ensure!(message.contains("at least one scope"), "{message}");
        ensure!(message.contains("such as `src/**`"), "{message}");
    }
    let count: i64 = fixture
        .db()?
        .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))?;
    ensure!(count == 0, "a refused task was registered");
    Ok(())
}

// @spec WCTL-SCOPE-001, WCTL-SCOPE-004
#[test]
fn add_accepts_names_that_only_resemble_refused_ones_and_reads_directories() -> Result<()> {
    let fixture = Fixture::new()?;
    for (at, (typed, stored)) in [
        ("a..b/**", "a..b/**"),
        ("..data/x.txt", "..data/x.txt"),
        ("v1../x", "v1../x"),
        (".../x", ".../x"),
        (".github/**", ".github/**"),
        (".gitignore", ".gitignore"),
        ("src/x.git/**", "src/x.git/**"),
        ("ab:c/x", "ab:c/x"),
        (r".\src\web\*.ts", "src/web/*.ts"),
        // A name that ends in a slash is a directory, and its files are what is meant.
        ("docs/", "docs/**"),
        (r"docs\guide\", "docs/guide/**"),
        ("docs/./", "docs/**"),
        ("docs/**/", "docs/**"),
        (".", "**"),
        ("./", "**"),
        ("**", "**"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("T-{at}");
        fixture.add(&id, typed)?;
        let found = fixture.stored_scopes(&id)?;
        ensure!(found == [stored], "{typed} was stored as {found:?}");
    }
    // The whole repository overlaps with everything, so nothing can be claimed beside it.
    fixture.claim("T-13")?;
    let message = refused(&fixture.repo(), &["claim", "T-0", "--agent", "b"])?;
    ensure!(message.contains("T-13"), "{message}");
    Ok(())
}

// @spec WCTL-SCOPE-001, WCTL-SCOPE-005
#[test]
fn scopes_that_differ_only_by_letter_case_cannot_be_claimed_together() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.add("A", "Src/Straße/**,docs/Äpfel.md")?;
    fixture.add("B", "src/STRAßE/lib.rs")?;
    fixture.add("C", "DOCS/äpfel.MD")?;
    fixture.add("D", "src/strand/**")?;
    fixture.claim("A")?;
    for id in ["B", "C"] {
        let message = refused(&fixture.repo(), &["claim", id, "--agent", id])?;
        ensure!(message.contains("overlap"), "{message}");
    }
    // The report keeps the spelling that each task declared.
    let overlap = &fixture.explain("C")?["blockers"][0]["overlaps"][0];
    ensure!(overlap["task_scope"] == "DOCS/äpfel.MD", "{overlap}");
    ensure!(overlap["conflicting_scope"] == "docs/Äpfel.md", "{overlap}");
    fixture.claim("D")
}

// @spec WCTL-SCOPE-002, WCTL-SCOPE-005, WCTL-HOTSPOT-001
#[test]
fn write_checks_ignore_letter_case_for_protected_files_only() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.add("T", "**")?;
    fixture.add("U", "Docs/**")?;
    fixture.claim("T")?;
    let verify = |id: &str, path: &str| -> Result<Output> {
        let tree = fixture.stage_only(id, path)?;
        let claim = identity::of(&fixture.repo(), id)?;
        run(&tree, WORKCTL, &["verify-write", "--claim", &claim])
    };
    for path in [
        "Cargo.toml",
        "cargo.toml",
        "CONTRACTS/api.json",
        "WorkCtl.TOML",
    ] {
        let out = verify("T", path)?;
        let message = String::from_utf8(out.stderr)?;
        ensure!(!out.status.success(), "{path} was accepted");
        ensure!(message.contains(&format!("`{path}` blocked")), "{message}");
    }
    ensure!(verify("T", "crates/cargo.toml")?.status.success());

    fixture.db()?.execute(
        "UPDATE tasks SET state = 'ready', lease_expires_at = NULL WHERE id = 'T'",
        [],
    )?;
    fixture.claim("U")?;
    ensure!(verify("U", "Docs/a.md")?.status.success());
    let out = verify("U", "docs/a.md")?;
    let message = String::from_utf8(out.stderr)?;
    ensure!(!out.status.success(), "another spelling was in scope");
    ensure!(
        message.contains("out-of-scope file `docs/a.md`"),
        "{message}"
    );
    Ok(())
}

// @spec WCTL-SCOPE-006
#[test]
fn old_scopes_with_parent_segments_are_resolved_before_they_are_compared() -> Result<()> {
    let fixture = Fixture::new()?;
    for (id, scope) in [
        ("OLD", "x"),
        ("SAME", "docs/guide.md"),
        ("ELSEWHERE", "src/**"),
    ] {
        fixture.add(id, scope)?;
    }
    fixture.store_old_scope("OLD", "src/../Docs/**")?;
    fixture.claim("OLD")?;

    let blocked = fixture.explain("SAME")?;
    let overlap = &blocked["blockers"][0]["overlaps"][0];
    ensure!(
        overlap["conflicting_scope"] == "src/../Docs/**",
        "{blocked}"
    );
    ensure!(fixture.explain("ELSEWHERE")?["claimable"] == true);
    // The task stays visible as it was registered.
    let shown = ok(&fixture.repo(), WORKCTL, &["context", "OLD"])?;
    ensure!(shown.contains("src/../Docs/**"), "{shown}");

    // Outside the repository, nobody can say what the scope covers.
    fixture.store_old_scope("OLD", "src/../../other/**")?;
    for id in ["SAME", "ELSEWHERE"] {
        let message = refused(&fixture.repo(), &["claim", id, "--agent", id])?;
        ensure!(message.contains("src/../../other/**"), "{message}");
    }
    Ok(())
}

/// `add` once stored what is left of braces after splitting at commas. Such a task goes on.
// @spec WCTL-SCOPE-002, WCTL-SCOPE-004
#[test]
fn old_scopes_with_braces_mean_what_they_did() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.add("OLD", "x")?;
    fixture.add("SAME", "src/**")?;
    fixture.store_old_scope("OLD", "src/{a")?;
    fixture.claim("OLD")?;
    let overlap = &fixture.explain("SAME")?["blockers"][0]["overlaps"][0];
    ensure!(overlap["conflicting_scope"] == "src/{a", "{overlap}");
    let claim = identity::of(&fixture.repo(), "OLD")?;
    for (path, allowed) in [("src/{a", true), ("src/a", false)] {
        let tree = fixture.stage_only("OLD", path)?;
        let out = run(&tree, WORKCTL, &["verify-write", "--claim", &claim])?;
        ensure!(out.status.success() == allowed, "{path}: {out:?}");
    }
    Ok(())
}
