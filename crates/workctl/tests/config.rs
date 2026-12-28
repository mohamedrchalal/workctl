//! End-to-end tests for repository configuration and command trust.
//! Every repository here is disposable, has no Rust in it, and is driven with a `PATH` that holds
//! only Git and the project's own tool. Neither `cargo` nor `just` can be found.
#![cfg(debug_assertions)] // The fixture clock and fault points exist only in debug builds.

#[path = "support/command.rs"]
mod command;
#[cfg(unix)]
#[path = "support/program.rs"]
mod program;
#[path = "support/review.rs"]
mod review;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

use unreadable::Unreadable;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const T0: i64 = 1_800_000_000;
const HOUR: i64 = 3600;
const GENERIC: &str = "schema_version = 1\nprofile = \"generic\"\n";

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A web project with its own `lint` tool, kept in a directory of its own on `PATH`.
struct Shop {
    root: PathBuf,
    repo: PathBuf,
    path: OsString,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = command::at(Some(dir), "git").args(args).output()?;
    ensure!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn on_path(name: &str, path: &OsString) -> Option<PathBuf> {
    std::env::split_paths(path)
        .flat_map(|dir| ["", ".exe", ".cmd", ".bat"].map(|ext| dir.join(format!("{name}{ext}"))))
        .find(|candidate| candidate.is_file())
}

/// Installs a tool that appends a label, its second argument, its directory and
/// `CARGO_TARGET_DIR` to the file named by its first argument.
#[cfg(windows)]
fn install_tool(dir: &Path, name: &str, label: &str) -> Result<()> {
    write(
        &dir.join(format!("{name}.cmd")),
        &format!("@>>\"%~1\" echo {label} %~2 cwd=%CD% target=[%CARGO_TARGET_DIR%]\r\n"),
    )
}

#[cfg(unix)]
fn install_tool(dir: &Path, name: &str, label: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let draft = dir.join("draft");
    write(
        &draft,
        &format!(
            "#!/bin/sh\nprintf '%s %s cwd=%s target=[%s]\\n' '{label}' \"$2\" \"$PWD\" \"$CARGO_TARGET_DIR\" >> \"$1\"\n"
        ),
    )?;
    fs::set_permissions(&draft, fs::Permissions::from_mode(0o755))?;
    program::copy(&draft, &dir.join(name))?;
    Ok(fs::remove_file(draft)?)
}

/// Builds a `PATH` that can find Git and nothing from a Rust toolchain.
fn bare_path(tools: &Path) -> Result<OsString> {
    let ambient = std::env::var_os("PATH").context("PATH")?;
    let git = on_path("git", &ambient).context("git is not installed")?;
    #[cfg(windows)]
    let dirs = [tools, git.parent().context("git directory")?];
    #[cfg(unix)]
    let dirs = {
        std::os::unix::fs::symlink(git, tools.join("git"))?;
        [tools]
    };
    let path = std::env::join_paths(dirs)?;
    for missing in ["cargo", "just", "rustc"] {
        ensure!(on_path(missing, &path).is_none(), "{missing} is on PATH");
    }
    Ok(path)
}

/// One CLI call with an explicit clock, optional identity and optional fault point.
#[derive(Clone, Copy)]
struct Call<'a> {
    shop: &'a Shop,
    dir: &'a Path,
    now: i64,
    claim: Option<&'a str>,
    fault: Option<&'a str>,
}

impl<'a> Call<'a> {
    fn dir(self, dir: &'a Path) -> Self {
        Self { dir, ..self }
    }

    fn claim(self, claim: &'a str) -> Self {
        Self {
            claim: Some(claim),
            ..self
        }
    }

    fn run(self, args: &[&str]) -> Result<Output> {
        let mut cmd = command::at(Some(self.dir), WORKCTL);
        cmd.args(args)
            .env("PATH", &self.shop.path)
            .env("WORKCTL_FIXTURE_NOW", self.now.to_string())
            .env_remove("CARGO_TARGET_DIR");
        review::lend(&mut cmd, self.dir, args)?;
        if let Some(claim) = self.claim {
            cmd.env("WORKCTL_CLAIM", claim);
        }
        if let Some(fault) = self.fault {
            cmd.env("WORKCTL_FIXTURE_FAULT", fault);
        }
        cmd.output().with_context(|| format!("launch {args:?}"))
    }

    fn ok(self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        ensure!(
            out.status.success(),
            "{args:?} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    fn json(self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.ok(args)?)?)
    }

    fn refused(self, args: &[&str], parts: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        let error = String::from_utf8_lossy(&out.stderr).into_owned();
        ensure!(
            out.status.code() == Some(1),
            "{args:?} should be refused, got {:?}: {}{error}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
        );
        for part in parts {
            ensure!(
                error.contains(part),
                "{args:?}: missing `{part}` in: {error}"
            );
        }
        Ok(error)
    }

    fn review(self, verb: &str, id: &str, fence: &str) -> Result<String> {
        self.ok(&review(verb, id, fence))
    }
}

const fn review<'a>(verb: &'a str, id: &'a str, fence: &'a str) -> [&'a str; 7] {
    ["integrate", verb, id, "--agent", "rita", "--fence", fence]
}

impl Shop {
    /// A repository on `develop`, with `main` at the same commit, and no configuration.
    fn new() -> Result<Self> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let slot = NEXT.fetch_add(1, Ordering::Relaxed);
        // The space keeps quoting mistakes visible.
        let root = std::env::temp_dir().join(format!(
            "workctl config {}-{slot}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        #[cfg(windows)]
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let tools = root.join("tools");
        fs::create_dir(&tools)?;
        install_tool(&tools, "lint", "tool")?;
        let shop = Self {
            repo: root.join("shop"),
            path: bare_path(&tools)?,
            root,
        };
        fs::create_dir(&shop.repo)?;
        let repo = &shop.repo;
        git(repo, &["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Config test"),
            ("user.email", "config@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            git(repo, &["config", "--local", key, value])?;
        }
        write(&repo.join(".gitignore"), ".worktree-lease.json\n")?;
        write(&repo.join("package.json"), "{ \"name\": \"shop\" }\n")?;
        write(&repo.join("src/cart.js"), "export const total = () => 0;\n")?;
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-qm", "shop"])?;
        git(repo, &["switch", "-qc", "develop"])?;
        Ok(shop)
    }

    /// A shop whose `develop` branch carries `config` and is the recorded target.
    fn with(config: &str) -> Result<Self> {
        let shop = Self::new()?;
        shop.land(config)?;
        shop.at(T0).ok(&["init", "--target", "develop"])?;
        Ok(shop)
    }

    /// Commits a configuration directly to the checked-out target, as an operator would.
    fn land(&self, config: &str) -> Result<()> {
        write(&self.repo.join("workctl.toml"), config)?;
        git(&self.repo, &["add", "workctl.toml"])?;
        git(&self.repo, &["commit", "-qm", "configure"])?;
        Ok(())
    }

    fn log(&self) -> PathBuf {
        self.root.join("checks.log")
    }

    /// What the project tool logged. `cmd.exe` writes the directory in the console's code page, so
    /// the log need not be UTF-8. Only a missing log means that nothing ran.
    fn logged(&self) -> String {
        match fs::read(self.log()) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => format!("unreadable log: {error}"),
        }
    }

    /// A `checks` line that runs the project tool once per label.
    fn checks(&self, labels: &[&str]) -> String {
        let log = self.log();
        let runs: Vec<String> = labels
            .iter()
            .map(|label| format!("[\"lint\", {:?}, {label:?}]", log.to_string_lossy()))
            .collect();
        format!("checks = [{}]\n", runs.join(", "))
    }

    fn at(&self, now: i64) -> Call<'_> {
        Call {
            shop: self,
            dir: &self.repo,
            now,
            claim: None,
            fault: None,
        }
    }

    fn add(&self, id: &str, scope: &str, hotspot: bool) -> Result<()> {
        let mut args = vec![
            "add",
            id,
            "--segment",
            "web",
            "--title",
            id,
            "--scope",
            scope,
        ];
        if hotspot {
            args.push("--hotspot");
        }
        self.at(T0).ok(&args)?;
        Ok(())
    }

    fn claim(&self, id: &str, now: i64) -> Result<(String, PathBuf, i64)> {
        let doc = self
            .at(now)
            .json(&["claim", id, "--agent", "ada", "--json"])?;
        Ok((
            doc["claim"].as_str().context("identity")?.to_owned(),
            PathBuf::from(doc["worktree_path"].as_str().context("worktree")?),
            doc["lease_expires_at"].as_i64().context("expiry")?,
        ))
    }

    /// Claims a task, commits `files` in its checkout and submits it for review.
    fn submit(&self, id: &str, files: &[(&str, &str)]) -> Result<PathBuf> {
        let (identity, tree, _) = self.claim(id, T0)?;
        for (name, text) in files {
            write(&tree.join(name), text)?;
        }
        git(&tree, &["add", "-A"])?;
        self.at(T0)
            .dir(&tree)
            .claim(&identity)
            .ok(&["verify-write"])?;
        git(&tree, &["commit", "-qm", id])?;
        self.finish(id, &identity)?;
        Ok(tree)
    }

    fn finish(&self, id: &str, identity: &str) -> Result<()> {
        self.at(T0)
            .claim(identity)
            .ok(&["finish", id, "--agent", "ada", "--summary", "done"])?;
        Ok(())
    }

    fn review_claim(&self, id: &str) -> Result<()> {
        self.at(T0)
            .ok(&["integrate", "claim", id, "--agent", "rita"])?;
        Ok(())
    }

    fn digest(&self) -> Result<String> {
        let shown = self.at(T0).ok(&["trust"])?;
        shown
            .split_whitespace()
            .find(|word| word.len() >= 40 && word.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
            .with_context(|| format!("no digest in {shown}"))
    }

    fn trust(&self) -> Result<()> {
        let digest = self.digest()?;
        self.at(T0).ok(&["trust", "--accept", &digest])?;
        Ok(())
    }

    fn checks_status(&self) -> Result<String> {
        let doc = self.at(T0).json(&["config", "--json"])?;
        Ok(doc["checks_status"].as_str().context("status")?.to_owned())
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo.join(".git/workctl.db"))?)
    }

    fn tip(&self, branch: &str) -> Result<String> {
        git(&self.repo, &["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn phase(&self, id: &str) -> Result<(String, i64)> {
        Ok(self.db()?.query_row(
            "SELECT phase, attempt FROM integration_leases WHERE task_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }
}

fn has_finding(doctor: &Value, code: &str, severity: &str) -> bool {
    doctor["findings"].as_array().is_some_and(|all| {
        all.iter()
            .any(|f| f["code"] == code && f["severity"] == severity)
    })
}

// @spec WCTL-CFG-001, WCTL-CFG-003, WCTL-CFG-004, WCTL-CFG-005, WCTL-CFG-006, WCTL-CFG-010
// @spec WCTL-TRUST-001, WCTL-TRUST-002, WCTL-CHECK-001, WCTL-INT-002, WCTL-INT-003
#[test]
fn a_repository_without_rust_goes_from_claim_to_publication() -> Result<()> {
    let shop = Shop::new()?;
    let main = shop.tip("main")?;
    shop.land(&format!(
        "{GENERIC}target_branch = \"develop\"\nworktree_path = \"../trees/{{id}}-work\"\nlease_minutes = 45\nprotected_files = [\"package.json\"]\n{}",
        shop.checks(&["style", "unit"])
    ))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.add("CART-1", "src/**", false)?;

    // Claim and work.
    let (identity, tree, expires) = shop.claim("CART-1", T0)?;
    ensure!(
        tree == shop.root.join("trees").join("cart-1-work"),
        "{tree:?}"
    );
    ensure!(expires == T0 + 45 * 60);
    ensure!(git(&tree, &["rev-parse", "HEAD"])? == shop.tip("develop")?);
    let holder = shop.at(T0 + 60).dir(&tree).claim(&identity);
    write(&tree.join("package.json"), "{}\n")?;
    git(&tree, &["add", "."])?;
    holder.refused(&["verify-write"], &["package.json", "hotspot"])?;
    git(
        &tree,
        &["restore", "--staged", "--worktree", "package.json"],
    )?;
    write(&tree.join("src/cart.js"), "export const total = () => 1;\n")?;
    git(&tree, &["add", "."])?;
    holder.ok(&["verify-write"])?;
    git(&tree, &["commit", "-qm", "Round totals"])?;
    shop.finish("CART-1", &identity)?;

    // Verify: nothing runs until the operator has approved the commands.
    shop.review_claim("CART-1")?;
    let review_expires = || -> Result<i64> {
        Ok(shop.db()?.query_row(
            "SELECT expires_at FROM integration_leases WHERE task_id = 'CART-1'",
            [],
            |row| row.get(0),
        )?)
    };
    ensure!(review_expires()? == T0 + 45 * 60);
    shop.at(T0 + 60).review("heartbeat", "CART-1", "1")?;
    ensure!(review_expires()? == T0 + 60 + 45 * 60);
    let reviewer = shop.at(T0).dir(&tree);
    reviewer.refused(&review("verify", "CART-1", "1"), &["workctl trust"])?;
    ensure!(
        shop.logged().is_empty(),
        "an untrusted command ran: {}",
        shop.logged()
    );
    ensure!(shop.phase("CART-1")? == ("claimed".to_owned(), 0));
    shop.trust()?;
    let output = reviewer.review("verify", "CART-1", "1")?;
    ensure!(!output.contains("cargo"), "{output}");
    let log = shop.logged();
    let lines: Vec<&str> = log.lines().map(str::trim_end).collect();
    ensure!(lines.len() == 2, "{log}");
    for (line, label) in lines.iter().zip(["style", "unit"]) {
        ensure!(line.starts_with(&format!("tool {label} cwd=")), "{line}");
        ensure!(line.contains("cart-1-work"), "{line}");
        ensure!(line.ends_with("target=[]"), "{line}");
    }
    let payload: String = shop.db()?.query_row(
        "SELECT payload FROM events WHERE event_type = 'integration_verified'",
        [],
        |row| row.get(0),
    )?;
    let receipt: Value = serde_json::from_str(&payload)?;
    ensure!(receipt.get("cargo_target_dir").is_none(), "{receipt}");
    ensure!(
        receipt["checks"][1][2] == "unit" && receipt["config_oid"].is_string(),
        "{receipt}"
    );

    // Publish: develop moves, main does not.
    shop.at(T0).review("publish", "CART-1", "1")?;
    ensure!(shop.tip("develop")? == git(&tree, &["rev-parse", "HEAD"])?);
    ensure!(shop.tip("main")? == main, "main moved");
    let published = fs::read_to_string(shop.repo.join("src/cart.js"))?;
    ensure!(published == "export const total = () => 1;\n");
    ensure!(git(&shop.repo, &["status", "--porcelain"])?.is_empty());

    let collected = shop.at(T0).ok(&["gc-worktrees", "--apply"])?;
    ensure!(
        collected.contains("REMOVED") && !tree.exists(),
        "{collected}"
    );
    ensure!(shop.at(T0).json(&["doctor", "--json"])?["healthy"] == true);
    Ok(())
}

// @spec WCTL-CFG-001, WCTL-CFG-007, WCTL-CFG-008
#[test]
fn without_a_file_the_built_in_rules_apply() -> Result<()> {
    let shop = Shop::new()?;
    shop.at(T0).ok(&["init"])?;
    let doc = shop.at(T0).json(&["config", "--json"])?;
    ensure!(
        doc["target_branch"] == "main" && doc["file"].is_null(),
        "{doc:#}"
    );
    ensure!(doc["profile"] == "rust" && doc["checks_status"] == "built_in");
    let settings = &doc["settings"];
    ensure!(settings["worktree_path"]["value"] == "../wt-{id}");
    ensure!(settings["lease_minutes"]["value"] == 30);
    ensure!(settings["spec_check"]["value"] == true);
    ensure!(settings["checks"]["value"] == json!([["just", "check"], ["just", "test"]]));
    let protected = settings["protected_files"]["value"]
        .as_array()
        .context("protected files")?;
    for name in ["Cargo.toml", "contracts/**", "workctl.toml"] {
        ensure!(protected.iter().any(|p| p == name), "{name}: {doc:#}");
    }

    shop.add("CART-1", "**", false)?;
    let (identity, tree, expires) = shop.claim("CART-1", T0)?;
    ensure!(tree == shop.root.join("wt-cart-1") && expires == T0 + 30 * 60);
    ensure!(git(&tree, &["rev-parse", "HEAD"])? == shop.tip("main")?);
    // The configuration file is protected even before a repository has one.
    for name in ["Cargo.toml", "workctl.toml"] {
        write(&tree.join(name), GENERIC)?;
        git(&tree, &["add", name])?;
        shop.at(T0)
            .dir(&tree)
            .claim(&identity)
            .refused(&["verify-write"], &["hotspot", name])?;
        git(&tree, &["rm", "-qf", "--cached", name])?;
    }
    // A copy that never landed is not in effect, and workctl says so.
    let out = shop.at(T0).dir(&tree).run(&["config", "--json"])?;
    let note = String::from_utf8_lossy(&out.stderr).into_owned();
    ensure!(note.contains("not in effect"), "{note}");
    let doc: Value = serde_json::from_slice(&out.stdout)?;
    ensure!(doc["profile"] == "rust");
    Ok(())
}

/// Broken settings, appended to a valid header, and what the error must name.
const BROKEN_SETTINGS: &[(&str, &[&str])] = &[
    ("lease_minute = 5", &["line 3", "lease_minute"]),
    ("profile = \"rust\"", &["line 3", "profile"]),
    ("[checks]\nlint = \"x\"", &["line 3"]),
    ("lease_minutes = 0", &["lease_minutes"]),
    ("lease_minutes = 1441", &["lease_minutes"]),
    ("lease_minutes = \"45\"", &["line 3"]),
    ("worktree_path = \"../wt\"", &["worktree_path", "{id}"]),
    ("worktree_path = \"../{id}/wt\"", &["worktree_path"]),
    ("worktree_path = \"/wt-{id}\"", &["worktree_path"]),
    ("worktree_path = \"C:/wt-{id}\"", &["worktree_path"]),
    ("worktree_path = '..\\wt-{id}'", &["worktree_path"]),
    ("worktree_path = \"a/../../wt-{id}\"", &["worktree_path"]),
    ("worktree_path = \".git/wt-{id}\"", &["worktree_path"]),
    ("target_branch = \"task/x\"", &["target_branch"]),
    ("protected_files = [\"../x\"]", &["protected_files"]),
    ("protected_files = [\"\"]", &["protected_files"]),
    ("checks = []", &["checks"]),
    ("checks = [[]]", &["checks"]),
    ("checks = [\"npm test\"]", &["line 3"]),
    ("checks = [[\"../x\"]]", &["checks"]),
    ("spec_check = true", &["spec_check"]),
];

/// Files that are broken from the start.
const BROKEN_HEADERS: &[(&str, &[&str])] = &[
    ("", &["schema_version"]),
    ("schema_version = 1\n", &["profile"]),
    (
        "schema_version = 2\nprofile = \"generic\"\nfuture = 1\n",
        &["schema_version", "2"],
    ),
    (
        "schema_version = \"1\"\nprofile = \"generic\"\n",
        &["schema_version"],
    ),
    (
        "schema_version = 1\nprofile = \"python\"\n",
        &["line 2", "python"],
    ),
    ("schema_version = 1\nprofile = generic\n", &["line 2"]),
];

// @spec WCTL-CFG-002, WCTL-CFG-008
#[test]
fn broken_files_are_refused_with_the_setting_named() -> Result<()> {
    let shop = Shop::with(GENERIC)?;
    let settings = BROKEN_SETTINGS
        .iter()
        .map(|(line, parts)| (format!("{GENERIC}{line}\n"), *parts));
    let headers = BROKEN_HEADERS
        .iter()
        .map(|(text, parts)| ((*text).to_owned(), *parts));
    for (text, parts) in headers.chain(settings) {
        // The operator can check a file before committing it.
        write(&shop.repo.join("workctl.toml"), &text)?;
        let error = shop.at(T0).refused(&["config", "--check"], parts)?;
        ensure!(error.contains("workctl.toml"), "{error}");
        // A committed one is refused too, never replaced by a default.
        git(&shop.repo, &["commit", "-qam", "break"])?;
        let error = shop.at(T0).refused(&["config"], parts)?;
        ensure!(error.contains("develop"), "{error}");
        ensure!(error.trim_end().lines().count() == 1, "one line: {error}");
    }
    write(&shop.repo.join("workctl.toml"), GENERIC)?;
    shop.at(T0).ok(&["config", "--check"])?;
    fs::write(shop.repo.join("workctl.toml"), b"profile = \"\xff\"\n")?;
    shop.at(T0).refused(&["config", "--check"], &["UTF-8"])?;
    Ok(())
}

// @spec WCTL-CFG-002, WCTL-CFG-003
#[test]
fn a_configuration_that_is_not_a_regular_file_is_refused() -> Result<()> {
    let shop = Shop::with(GENERIC)?;
    let target = shop.root.join("elsewhere.toml");
    write(&target, GENERIC)?;
    let link = shop.root.join("link");
    write(&link, &target.to_string_lossy())?;
    let blob = git(&shop.repo, &["hash-object", "-w", &link.to_string_lossy()])?;
    let entry = format!("120000,{blob},workctl.toml");
    git(&shop.repo, &["update-index", "--cacheinfo", &entry])?;
    git(&shop.repo, &["commit", "-qm", "link"])?;
    shop.at(T0).refused(&["config"], &["regular file"])?;

    git(&shop.repo, &["rm", "-q", "--cached", "workctl.toml"])?;
    fs::remove_file(shop.repo.join("workctl.toml"))?;
    write(&shop.repo.join("workctl.toml/x"), "")?;
    git(&shop.repo, &["add", "."])?;
    git(&shop.repo, &["commit", "-qm", "directory"])?;
    shop.at(T0).refused(&["config"], &["regular file"])?;
    Ok(())
}

struct Server {
    child: Child,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(shop: &Shop) -> Result<Self> {
        let mut child = command::at(Some(&shop.repo), WORKCTL)
            .args(["dashboard", "--bind", "127.0.0.1:0"])
            .env("PATH", &shop.path)
            .env("WORKCTL_FIXTURE_NOW", T0.to_string())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().context("stdout")?;
        let mut server = Self {
            child,
            address: String::new(),
        };
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line)?;
        let address = line.trim().rsplit("//").next().context("address")?;
        address.clone_into(&mut server.address);
        Ok(server)
    }

    fn state(&self) -> Result<Value> {
        let mut stream = TcpStream::connect(&self.address)?;
        let host = &self.address;
        write!(stream, "GET /api/state HTTP/1.1\r\nHost: {host}\r\n\r\n")?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw)?;
        let body = raw.split_once("\r\n\r\n").context("no body")?.1;
        Ok(serde_json::from_str(body)?)
    }

    fn task(&self, id: &str) -> Result<Value> {
        let state = self.state()?;
        let tasks = state["tasks"].as_array().context("tasks")?;
        let found = tasks.iter().find(|task| task["id"] == id);
        Ok(found.with_context(|| id.to_owned())?.clone())
    }
}

/// Asserts that every surface gives the same reason why `FREE-1` cannot be claimed.
fn check_one_answer(shop: &Shop, server: &Server) -> Result<()> {
    let now = shop.at(T0 + 60);
    let explain = now.json(&["explain", "FREE-1", "--json"])?;
    let blocker = &explain["blockers"][0];
    ensure!(
        blocker["kind"] == "config" && explain["claimable"] == false,
        "{explain:#}"
    );
    let detail = blocker["detail"].as_str().context("detail")?;
    ensure!(
        detail.contains("lease_minuts") && detail.contains("line 3"),
        "{detail}"
    );
    now.refused(&["claim", "FREE-1", "--agent", "bob"], &[detail])?;
    ensure!(!shop.root.join("wt-free-1").exists());
    let ready = now.ok(&["ready"])?;
    ensure!(
        ready.starts_with("No ready tasks.\n") && ready.contains("`workctl ready --all` says why"),
        "{ready}"
    );
    ensure!(now.ok(&["ready", "--all"])?.contains(detail));
    ensure!(now.ok(&["summary"])?.contains("config | "));
    let task = server.task("FREE-1")?;
    ensure!(
        task["claimable"] == false && task["blockers"][0]["detail"] == *detail,
        "{task:#}"
    );
    ensure!(has_finding(
        &now.json(&["doctor", "--json"])?,
        "config_invalid",
        "error"
    ));
    Ok(())
}

// @spec WCTL-CFG-002, WCTL-CFG-006, WCTL-CFG-009, WCTL-DASH-001
#[test]
fn a_broken_file_stops_new_ownership_with_one_answer_and_strands_nobody() -> Result<()> {
    let shop = Shop::with(&format!("{GENERIC}lease_minutes = 45\n"))?;
    for (id, scope) in [
        ("HELD-1", "src/**"),
        ("FREE-1", "other/**"),
        ("LEFT-1", "left/**"),
    ] {
        shop.add(id, scope, false)?;
    }
    let (identity, tree, _) = shop.claim("HELD-1", T0)?;
    // LEFT-1 stopped long ago with unfinished work.
    let (_, left, _) = shop.claim("LEFT-1", T0 - 2 * HOUR)?;
    write(&left.join("left/note.txt"), "unfinished\n")?;
    let server = Server::start(&shop)?;
    ensure!(server.state()?["repository"]["target_branch"] == "develop");
    ensure!(server.task("FREE-1")?["claimable"] == true);

    shop.land(&format!("{GENERIC}lease_minuts = 45\n"))?;
    check_one_answer(&shop, &server)?;
    // Unfinished work can still be inspected. Only the transfer waits.
    let now = shop.at(T0 + 60);
    let report = now.json(&["recover", "LEFT-1", "--json"])?;
    ensure!(
        report["status"] == "recovery_required" && report["checkout"]["status"] == "dirty",
        "{report:#}"
    );
    ensure!(report["resumable"] == false);

    // The holder carries on with the rules of its claim.
    let holder = now.dir(&tree).claim(&identity);
    let renewed = holder.ok(&["heartbeat", "HELD-1", "--agent", "ada"])?;
    let expected = (T0 + 60 + 45 * 60).to_string();
    ensure!(renewed.contains(&expected), "{renewed}");
    write(&tree.join("src/new.js"), "1\n")?;
    git(&tree, &["add", "."])?;
    holder.ok(&["verify-write"])?;
    git(&tree, &["commit", "-qm", "held"])?;
    shop.finish("HELD-1", &identity)?;
    now.refused(
        &["integrate", "claim", "HELD-1", "--agent", "rita"],
        &["lease_minuts"],
    )?;
    // Commands that depend on the profile do not guess one.
    now.refused(&["spec-check"], &["lease_minuts"])?;
    let command = ["exec-build", "--", "git", "config", "ran.anyway", "yes"];
    now.refused(&command, &["lease_minuts"])?;
    ensure!(git(&shop.repo, &["config", "--get", "ran.anyway"]).is_err());

    // Repairing the target restores everything, including the interrupted task.
    shop.land(GENERIC)?;
    ensure!(now.json(&["explain", "FREE-1", "--json"])?["claimable"] == true);
    ensure!(server.task("FREE-1")?["claimable"] == true);
    ensure!(now.json(&["recover", "LEFT-1", "--json"])?["resumable"] == true);
    ensure!(fs::read_to_string(left.join("left/note.txt"))? == "unfinished\n");
    Ok(())
}

// @spec WCTL-CFG-003, WCTL-CFG-007, WCTL-TRUST-001, WCTL-TRUST-003, WCTL-INT-005
#[test]
fn a_task_branch_cannot_change_its_own_rules() -> Result<()> {
    let shop = Shop::new()?;
    let old = shop.checks(&["old"]);
    shop.land(&format!(
        "{GENERIC}protected_files = [\"package.json\"]\n{old}"
    ))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    shop.add("SNEAK-1", "**", false)?;
    shop.add("RULES-1", "**", true)?;
    let lax = format!("{GENERIC}lease_minutes = 999\n{}", shop.checks(&["new"]));

    // Staged, committed and uncommitted copies in the task's own checkout are all ignored.
    let (identity, tree, _) = shop.claim("SNEAK-1", T0)?;
    let holder = shop.at(T0).dir(&tree).claim(&identity);
    write(&tree.join("workctl.toml"), &lax)?;
    write(&tree.join("package.json"), "{}\n")?;
    git(&tree, &["add", "."])?;
    holder.refused(&["verify-write"], &["`package.json`", "`workctl.toml`"])?;
    git(&tree, &["commit", "-qm", "sneak"])?;
    let doc = holder.json(&["config", "--json"])?;
    ensure!(
        doc["settings"]["lease_minutes"]["value"] == 30,
        "a task branch supplied its own rules"
    );
    let renewed = holder.ok(&["heartbeat", "SNEAK-1", "--agent", "ada"])?;
    ensure!(!renewed.contains(&(T0 + 999 * 60).to_string()), "{renewed}");
    shop.finish("SNEAK-1", &identity)?;
    // The review compares the commit with the target's rules, so nothing of it is even checked.
    shop.review_claim("SNEAK-1")?;
    shop.at(T0).dir(&tree).refused(
        &review("verify", "SNEAK-1", "1"),
        &["`package.json`", "`workctl.toml`"],
    )?;
    ensure!(shop.logged().is_empty(), "{}", shop.logged());
    shop.at(T0).review("release", "SNEAK-1", "1")?;

    // An allowed change is reviewed under the old rules. The new ones start once it lands.
    let tree = shop.submit("RULES-1", &[("workctl.toml", &lax)])?;
    shop.review_claim("RULES-1")?;
    shop.at(T0).dir(&tree).review("verify", "RULES-1", "1")?;
    ensure!(shop.logged().contains("tool old") && !shop.logged().contains("tool new"));
    shop.at(T0).review("publish", "RULES-1", "1")?;
    let doc = shop.at(T0).json(&["config", "--json"])?;
    ensure!(doc["settings"]["lease_minutes"]["value"] == 999);
    ensure!(doc["checks_status"] == "untrusted", "{doc:#}");
    Ok(())
}

// @spec WCTL-CFG-003
#[test]
fn a_candidate_that_would_break_or_remove_the_file_is_refused() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["unit"])))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    let elsewhere = format!("{GENERIC}target_branch = \"main\"\n");
    for (id, text, part) in [
        ("BAD-1", "schema_version = 1\nprofile = \"x\"\n", "line 2"),
        ("BAD-2", elsewhere.as_str(), "target_branch"),
        ("BAD-3", "", "removes"),
    ] {
        shop.add(id, "**", true)?;
        let (identity, tree, _) = shop.claim(id, T0)?;
        if text.is_empty() {
            git(&tree, &["rm", "-q", "workctl.toml"])?;
        } else {
            write(&tree.join("workctl.toml"), text)?;
        }
        git(&tree, &["commit", "-qam", id])?;
        shop.finish(id, &identity)?;
        shop.review_claim(id)?;
        shop.at(T0)
            .dir(&tree)
            .refused(&review("verify", id, "1"), &["candidate", part])?;
        shop.at(T0).refused(&review("publish", id, "1"), &[])?;
        shop.at(T0).review("release", id, "1")?;
    }
    ensure!(shop.logged().is_empty(), "checked an unusable candidate");
    Ok(())
}

// @spec WCTL-TRUST-001, WCTL-TRUST-002, WCTL-TRUST-003
#[test]
fn commands_run_only_while_exactly_they_are_trusted() -> Result<()> {
    let shop = Shop::new()?;
    let config = |labels: &[&str]| format!("{GENERIC}{}", shop.checks(labels));
    shop.land(&config(&["one", "two"]))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;

    // Looking is not approving, and a digest approves only what it was computed from.
    let first = shop.digest()?;
    ensure!(shop.checks_status()? == "untrusted");
    let wrong = "0".repeat(40);
    shop.at(T0)
        .refused(&["trust", "--accept", &wrong], &["digest"])?;
    shop.land(&config(&["one", "three"]))?;
    shop.at(T0)
        .refused(&["trust", "--accept", &first], &["digest"])?;
    ensure!(shop.checks_status()? == "untrusted");
    shop.trust()?;
    ensure!(shop.checks_status()? == "trusted");
    ensure!(shop.logged().is_empty(), "trust ran a command");

    // A changed argument, a changed order and a shorter list each need approval.
    for labels in [&["one", "four"][..], &["three", "one"], &["one"]] {
        shop.land(&config(labels))?;
        ensure!(shop.checks_status()? == "untrusted", "{labels:?}");
    }
    shop.trust()?;
    shop.land(&config(&["one", "three"]))?;
    ensure!(
        shop.checks_status()? == "untrusted",
        "an old approval came back"
    );
    // A change to anything else does not.
    shop.trust()?;
    shop.land(&format!("{}lease_minutes = 5\n", config(&["one", "three"])))?;
    ensure!(shop.checks_status()? == "trusted");

    // Approval lives in the ledger, not in anything Git tracks or clones.
    ensure!(git(&shop.repo, &["status", "--porcelain"])?.is_empty());
    git(
        &shop.root,
        &["clone", "-q", "-b", "develop", "shop", "clone"],
    )?;
    let clone = shop.root.join("clone");
    let there = shop.at(T0).dir(&clone);
    there.ok(&["init", "--target", "develop"])?;
    ensure!(there.json(&["config", "--json"])?["checks_status"] == "untrusted");
    Ok(())
}

// @spec WCTL-TRUST-001, WCTL-TRUST-002, WCTL-CFG-009
#[test]
fn a_refusal_for_lack_of_trust_keeps_an_earlier_receipt() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["unit"])))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    let reviewer = shop.at(T0).dir(&tree);
    reviewer.review("verify", "CART-1", "1")?;
    let ran = shop.logged();
    shop.at(T0).ok(&["trust", "--revoke"])?;
    let doctor = shop.at(T0).json(&["doctor", "--json"])?;
    ensure!(
        has_finding(&doctor, "checks_untrusted", "warning"),
        "{doctor:#}"
    );
    reviewer.refused(&review("verify", "CART-1", "1"), &["workctl trust"])?;
    ensure!(shop.logged() == ran, "a command ran without trust");
    ensure!(shop.phase("CART-1")? == ("verified".to_owned(), 1));
    shop.at(T0).review("publish", "CART-1", "1")?;
    Ok(())
}

/// Somebody can stop the command at any time. The review is claimed by then, so nothing else may
/// run before its identity is out. Git writes each call into the file that gets the output.
// @spec WCTL-INT-008, WCTL-TRUST-001
#[test]
fn a_review_identity_is_printed_before_the_look_at_the_approval() -> Result<()> {
    let shop = Shop::with(&format!("{GENERIC}checks = [[\"lint\", \"unit\"]]\n"))?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    let log = shop.root.join("output.log");
    let output = fs::File::options().create(true).append(true).open(&log)?;
    let status = command::at(Some(&tree), WORKCTL)
        .args(["integrate", "claim", "CART-1", "--agent", "rita"])
        .env("PATH", &shop.path)
        .env("WORKCTL_FIXTURE_NOW", T0.to_string())
        .env("GIT_TRACE", &log)
        .stdout(output)
        .status()?;
    let shown = fs::read_to_string(&log)?;
    ensure!(status.success(), "{shown}");
    let (before, after) = shown.split_once("WORKCTL_REVIEW=").context("identity")?;
    ensure!(before.contains("trace: "), "{shown}");
    let (look, note) = after.split_once("\nnote: ").context("note")?;
    ensure!(look.contains("trace: "), "{shown}");
    ensure!(note.contains("`workctl trust`"), "{shown}");
    ensure!(!note.contains("trace: "), "{shown}");
    Ok(())
}

/// A merge that changes the checks ends their approval. Everybody who comes across that is told,
/// and nobody has to prepare another candidate to find out.
// @spec WCTL-TRUST-001, WCTL-TRUST-003, WCTL-CFG-003
#[test]
fn changed_checks_are_announced_before_the_next_verification() -> Result<()> {
    const APPROVE: &str = "`workctl trust`";
    const CHANGED: &str = "note: the candidate changes the list of checks";
    let lines = |text: &str, part: &str| text.lines().filter(|line| line.contains(part)).count();
    let shop = Shop::with(GENERIC)?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["old"])))?;
    shop.trust()?;
    let desk = shop.at(T0);
    shop.add("RULES-1", "**", true)?;
    shop.add("CART-1", "src/**", false)?;
    let cart = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    let new = format!("{GENERIC}{}", shop.checks(&["new"]));
    let rules = shop.submit("RULES-1", &[("workctl.toml", &new)])?;

    // While the approval fits, nobody mentions it. The reviewer learns which list runs.
    let claimed = desk.ok(&["integrate", "claim", "RULES-1", "--agent", "rita"])?;
    ensure!(lines(&claimed, APPROVE) == 0, "{claimed}");
    ensure!(lines(&desk.ok(&["summary"])?, APPROVE) == 0);
    let verified = desk.dir(&rules).review("verify", "RULES-1", "1")?;
    ensure!(lines(&verified, CHANGED) == 1, "{verified}");
    let ran = shop.logged();
    ensure!(ran.contains("tool old") && !ran.contains("tool new"));

    let published = desk.review("publish", "RULES-1", "1")?;
    let told: Vec<&str> = published.lines().collect();
    ensure!(told.len() == 2, "{published}");
    ensure!(told[0].starts_with("Published candidate for RULES-1"));
    ensure!(
        told[1].starts_with("note: ") && told[1].contains(APPROVE),
        "{published}"
    );
    let summary = desk.ok(&["summary"])?;
    ensure!(lines(&summary, APPROVE) == 1, "{summary}");
    ensure!(lines(&summary, "checks | ") == 1, "{summary}");

    // The next reviewer gets the review, its identity and the same line.
    git(&cart, &["switch", "-q", "--detach"])?;
    git(&cart, &["merge", "-q", "--no-edit", "develop"])?;
    let reviewer = desk.dir(&cart);
    let claim = [
        &review("claim", "CART-1", "")[..5],
        &["--candidate", "HEAD"],
    ]
    .concat();
    let claimed = reviewer.ok(&claim)?;
    ensure!(lines(&claimed, APPROVE) == 1, "{claimed}");
    ensure!(lines(&claimed, "WORKCTL_REVIEW=") == 1, "{claimed}");
    let last = claimed.lines().last().unwrap_or_default();
    ensure!(
        last.starts_with("note: ") && last.contains(APPROVE),
        "{claimed}"
    );
    ensure!(shop.checks_status()? == "untrusted", "a line approved them");
    ensure!(shop.logged() == ran, "a line ran a command");

    shop.trust()?;
    reviewer.review("release", "CART-1", "1")?;
    let quiet = [
        reviewer.ok(&claim)?,
        reviewer.review("verify", "CART-1", "2")?,
        reviewer.review("publish", "CART-1", "2")?,
        reviewer.ok(&["summary"])?,
    ]
    .concat();
    ensure!(
        lines(&quiet, APPROVE) == 0 && lines(&quiet, CHANGED) == 0,
        "{quiet}"
    );
    Ok(())
}

// @spec WCTL-TRUST-002, WCTL-CHECK-001
#[test]
fn commands_are_shown_escaped_and_run_without_a_shell() -> Result<()> {
    let shop = Shop::new()?;
    let odd = "a b; $HOME && x > y 'q'";
    let set = |key: &str, value: &str| format!("[\"git\", \"config\", {key:?}, {value}]");
    shop.land(&format!(
        "{GENERIC}checks = [{}, {}, [\"git\", \"config\", \"--get\", \"no.such\"], {}]\n",
        set("ran.args", &format!("{odd:?}")),
        set("ran.escape", "\"\\u001b[2Jhidden\""),
        set("ran.after", "\"yes\""),
    ))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    for args in [&["trust"][..], &["config"]] {
        let shown = shop.at(T0).ok(args)?;
        ensure!(
            !shown.contains('\u{1b}') && shown.contains("hidden"),
            "{shown:?}"
        );
    }
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    // The third command fails, so the fourth never starts.
    shop.at(T0)
        .dir(&tree)
        .refused(&review("verify", "CART-1", "1"), &["no.such"])?;
    ensure!(git(&shop.repo, &["config", "--get", "ran.args"])? == odd);
    ensure!(git(&shop.repo, &["config", "--get", "ran.after"]).is_err());
    ensure!(shop.phase("CART-1")?.0 == "claimed");
    Ok(())
}

// @spec WCTL-CHECK-001
#[test]
fn programs_come_from_path_or_an_explicit_place_in_the_checkout() -> Result<()> {
    let shop = Shop::new()?;
    // A tool of the same name planted in the project must not win over the one on PATH.
    install_tool(&shop.repo, "lint", "planted")?;
    install_tool(&shop.repo.join("scripts"), "local", "script")?;
    git(&shop.repo, &["add", "."])?;
    let local = if cfg!(windows) {
        "scripts/local.cmd"
    } else {
        "scripts/local"
    };
    let log = shop.log();
    let config = |program: &str| {
        let log = log.to_string_lossy();
        format!("{GENERIC}checks = [[\"lint\", {log:?}, \"x\"], [{program:?}, {log:?}, \"y\"]]\n")
    };
    shop.land(&config(local))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    shop.at(T0).dir(&tree).review("verify", "CART-1", "1")?;
    let ran = shop.logged();
    ensure!(
        ran.contains("tool x") && ran.contains("script y") && !ran.contains("planted"),
        "{ran}"
    );
    shop.at(T0).review("publish", "CART-1", "1")?;

    shop.land(&config("no-such-tool"))?;
    shop.trust()?;
    shop.add("CART-2", "src/**", false)?;
    let tree = shop.submit("CART-2", &[("src/b.js", "b\n")])?;
    shop.review_claim("CART-2")?;
    shop.at(T0)
        .dir(&tree)
        .refused(&review("verify", "CART-2", "1"), &["no-such-tool", "PATH"])?;
    Ok(())
}

// @spec WCTL-LOCK-001
#[test]
fn exec_build_finds_the_same_programs_as_a_check() -> Result<()> {
    let shop = Shop::with(GENERIC)?;
    install_tool(&shop.repo, "lint", "planted")?;
    install_tool(&shop.repo.join("scripts"), "local", "script")?;
    let log = shop.log();
    let log = log.to_string_lossy();
    for (program, label) in [
        ("lint", "tool"),
        ("scripts/local", "script"),
        ("./scripts/local", "script"),
    ] {
        shop.at(T0)
            .ok(&["exec-build", "--", program, &log, program])?;
        ensure!(
            shop.logged().contains(&format!("{label} {program} ")),
            "{program}: {}",
            shop.logged()
        );
    }
    ensure!(!shop.logged().contains("planted"), "{}", shop.logged());
    shop.at(T0)
        .refused(&["exec-build", "--", "no-such-tool"], &["no-such-tool"])?;

    // Programs that already started keep working, and their exit status is passed on.
    shop.at(T0).ok(&["exec-build", "--", "git", "--version"])?;
    let refused = shop
        .at(T0)
        .run(&["exec-build", "--", "git", "rev-parse", "--verify", "gone"])?;
    ensure!(refused.status.code() == Some(128), "{refused:?}");
    Ok(())
}

/// Submits `files` for review and verifies them, ready to be published.
fn verified(shop: &Shop, id: &str, files: &[(&str, &str)]) -> Result<PathBuf> {
    shop.add(id, "**", false)?;
    let (identity, tree, _) = shop.claim(id, T0)?;
    for (name, text) in files {
        write(&tree.join(name), text)?;
        git(&tree, &["add", "--force", name])?;
    }
    shop.at(T0)
        .dir(&tree)
        .claim(&identity)
        .ok(&["verify-write"])?;
    git(&tree, &["commit", "-qm", id])?;
    shop.finish(id, &identity)?;
    shop.review_claim(id)?;
    shop.at(T0).dir(&tree).review("verify", id, "1")?;
    Ok(tree)
}

/// A shop that ignores `*.local` files, with trusted checks.
fn shop_with_local_files() -> Result<Shop> {
    let shop = Shop::new()?;
    write(
        &shop.repo.join(".gitignore"),
        ".worktree-lease.json\n*.local\n",
    )?;
    git(&shop.repo, &["commit", "-qam", "ignore local files"])?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["unit"])))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    Ok(shop)
}

// @spec WCTL-INT-003
#[test]
fn publication_never_replaces_an_ignored_file_under_any_spelling() -> Result<()> {
    for (mine, theirs) in [
        ("secrets.local", "secrets.local"),
        ("secrets.local", "Secrets.local"),
        ("conf/secrets.local", "Conf/Secrets.local"),
        ("conf.local", "Conf.local/inner.txt"),
        ("\u{e9}t\u{e9}.local", "\u{c9}T\u{c9}.local"),
        // One accent as a single character and as a letter with a combining mark, as on macOS.
        ("caf\u{e9}.local", "cafe\u{301}.local"),
        // The short name that Windows may give to the same file.
        ("secrets-of-mine.local", "SECRET~1.LOC"),
    ] {
        let shop = shop_with_local_files()?;
        let precious = shop.repo.join(mine);
        write(&precious, "operator data\n")?;
        let shared = theirs.starts_with("Conf.local") && shop.repo.join("Conf.local").exists()
            || shop.repo.join(theirs).exists();
        verified(&shop, "CART-1", &[(theirs, "candidate\n")])?;
        let before = shop.tip("develop")?;
        let publish = review("publish", "CART-1", "1");

        if shared {
            let error = shop
                .at(T0)
                .refused(&publish, &["overwrite untracked data"])?;
            ensure!(shop.tip("develop")? == before, "{theirs}: {error}");
            ensure!(
                fs::read(&precious)? == b"operator data\n",
                "{theirs} replaced {mine}"
            );
            ensure!(git(&shop.repo, &["for-each-ref", "refs/workctl"])?.is_empty());
            // The receipt stays valid, so moving the file away is enough.
            fs::rename(&precious, shop.root.join("kept"))?;
        }
        shop.at(T0).ok(&publish)?;
        ensure!(
            fs::read(shop.repo.join(theirs))? == b"candidate\n",
            "{theirs}"
        );
        if !shared {
            ensure!(fs::read(&precious)? == b"operator data\n", "{mine}");
        }
    }
    Ok(())
}

// @spec WCTL-INT-003
#[test]
fn a_tracked_file_can_still_change_case_or_become_a_folder() -> Result<()> {
    let shop = shop_with_local_files()?;
    shop.add("CART-1", "**", false)?;
    let (identity, tree, _) = shop.claim("CART-1", T0)?;
    git(&tree, &["mv", "src/cart.js", "src/Cart.js"])?;
    git(&tree, &["rm", "-q", "package.json"])?;
    write(&tree.join("package.json/index.txt"), "folder\n")?;
    git(&tree, &["add", "-A"])?;
    git(&tree, &["commit", "-qm", "rename"])?;
    shop.finish("CART-1", &identity)?;
    shop.review_claim("CART-1")?;
    let reviewer = shop.at(T0).dir(&tree);
    reviewer.review("verify", "CART-1", "1")?;
    shop.at(T0).review("publish", "CART-1", "1")?;
    let names: Vec<_> = fs::read_dir(shop.repo.join("src"))?
        .map(|entry| Ok(entry?.file_name()))
        .collect::<Result<_>>()?;
    ensure!(names == ["Cart.js"], "{names:?}");
    ensure!(shop.repo.join("package.json/index.txt").is_file());
    ensure!(git(&shop.repo, &["status", "--porcelain"])?.is_empty());
    Ok(())
}

// @spec WCTL-INT-002, WCTL-INT-003
#[test]
fn a_checkout_that_git_cannot_read_is_neither_verified_nor_published_into() -> Result<()> {
    let shop = shop_with_local_files()?;
    git(&shop.repo, &["config", "core.longpaths", "false"])?;
    let tree = verified(&shop, "CART-1", &[("src/a.js", "a\n")])?;
    let before = shop.tip("develop")?;
    if let Some(hidden) = Unreadable::inside(&shop.repo.join("src"))? {
        shop.at(T0).refused(
            &review("publish", "CART-1", "1"),
            &["could not inspect", "deep"],
        )?;
        ensure!(shop.tip("develop")? == before && !shop.repo.join("src/a.js").exists());
        hidden.check()?;
    }
    if let Some(hidden) = Unreadable::inside(&tree.join("src"))? {
        shop.at(T0).dir(&tree).refused(
            &review("verify", "CART-1", "1"),
            &["could not inspect", "deep"],
        )?;
        hidden.check()?;
    }
    Ok(())
}

// @spec WCTL-CHECK-001, WCTL-BUILD-002, WCTL-TRUST-001
#[test]
fn a_rust_repository_keeps_cargo_isolation_for_its_own_checks() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!(
        "schema_version = 1\nprofile = \"rust\"\n{}",
        shop.checks(&["unit"])
    ))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    let reviewer = shop.at(T0).dir(&tree);
    // The profile does not make a repository's commands trusted.
    reviewer.refused(&review("verify", "CART-1", "1"), &["workctl trust"])?;
    ensure!(shop.logged().is_empty());
    shop.trust()?;
    reviewer.review("verify", "CART-1", "1")?;
    let log = shop.logged().replace('\\', "/");
    ensure!(log.contains("wt-cart-1/target]"), "{log}");
    Ok(())
}

// @spec WCTL-CHECK-001, WCTL-INT-002
#[test]
fn a_check_that_changes_the_candidate_proves_nothing() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!(
        "{GENERIC}checks = [[\"git\", \"mv\", \"src/a.js\", \"src/b.js\"], [\"git\", \"config\", \"ran.after\", \"yes\"]]\n"
    ))?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    shop.at(T0)
        .dir(&tree)
        .refused(&review("verify", "CART-1", "1"), &["clean"])?;
    ensure!(
        tree.join("src/b.js").exists(),
        "the first check did not run"
    );
    ensure!(git(&shop.repo, &["config", "--get", "ran.after"]).is_err());
    ensure!(shop.phase("CART-1")?.0 == "claimed");
    Ok(())
}

// @spec WCTL-CHECK-001, WCTL-CFG-009, WCTL-CFG-010, WCTL-SPEC-001
#[test]
fn a_generic_repository_has_no_rust_steps_and_no_silent_ones() -> Result<()> {
    let shop = Shop::with(GENERIC)?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    shop.at(T0).dir(&tree).refused(
        &review("verify", "CART-1", "1"),
        &["checks", "workctl.toml"],
    )?;
    ensure!(shop.phase("CART-1")? == ("claimed".to_owned(), 0));
    shop.at(T0).refused(&["spec-check"], &["generic"])?;
    let doctor = shop.at(T0).json(&["doctor", "--json"])?;
    ensure!(
        has_finding(&doctor, "checks_missing", "warning"),
        "{doctor:#}"
    );

    // `exec-build` still serializes, and leaves the environment alone.
    let status = command::at(Some(&shop.repo), WORKCTL)
        .args(["exec-build", "--", "lint"])
        .arg(shop.log())
        .arg("ambient")
        .env("PATH", &shop.path)
        .env("CARGO_TARGET_DIR", "elsewhere")
        .status()?;
    ensure!(status.success());
    ensure!(
        shop.logged().contains("target=[elsewhere]"),
        "{}",
        shop.logged()
    );

    // The same switch exists for a Rust repository.
    shop.land("schema_version = 1\nprofile = \"rust\"\nspec_check = false\n")?;
    shop.at(T0).refused(&["spec-check"], &["spec_check"])?;
    let doc = shop.at(T0).json(&["config", "--json"])?;
    ensure!(
        doc["checks_status"] == "built_in" && doc["settings"]["checks"]["source"] == "profile",
        "{doc:#}"
    );
    Ok(())
}

// @spec WCTL-CFG-005, WCTL-CFG-006
#[test]
fn changing_the_file_strands_no_claim_and_no_checkout() -> Result<()> {
    let shop = Shop::with(&format!("{GENERIC}lease_minutes = 60\n"))?;
    for (id, scope) in [
        ("HELD-1", "held/**,package.json"),
        ("LEFT-1", "left/**"),
        ("BACK-1", "back/**"),
        ("CRASH-1", "crash/**"),
        ("NEW-1", "new/**"),
        ("LATE-1", "package.json"),
    ] {
        shop.add(id, scope, false)?;
    }
    let (identity, held, _) = shop.claim("HELD-1", T0)?;
    let (_, left, _) = shop.claim("LEFT-1", T0 - 2 * HOUR)?;
    write(&left.join("left/note.txt"), "unfinished\n")?;
    let back = shop.submit("BACK-1", &[("back/a.js", "a\n")])?;
    shop.at(T0).ok(&["reopen", "BACK-1"])?;
    let crash = Call {
        fault: Some("worktree-provisioned"),
        ..shop.at(T0)
    };
    let died = crash.run(&["claim", "CRASH-1", "--agent", "ada"])?;
    ensure!(died.status.code() == Some(86));
    let crashed = shop.root.join("wt-crash-1");
    ensure!(crashed.is_dir());

    shop.land(&format!(
        "{GENERIC}lease_minutes = 5\nworktree_path = \"../elsewhere/{{id}}\"\nprotected_files = [\"package.json\"]\n"
    ))?;

    // An active claim keeps its place, its lease length and its protected files.
    let holder = shop.at(T0 + 60).dir(&held).claim(&identity);
    let renewed = holder.ok(&["heartbeat", "HELD-1", "--agent", "ada"])?;
    let expected = (T0 + 60 + HOUR).to_string();
    ensure!(renewed.contains(&expected), "{renewed}");
    write(&held.join("package.json"), "{ \"name\": \"held\" }\n")?;
    git(&held, &["add", "."])?;
    holder.ok(&["verify-write"])?;
    git(&held, &["commit", "-qm", "held"])?;
    shop.finish("HELD-1", &identity)?;

    // Interrupted, reopened and half-created checkouts are all found where they are, and a note that
    // was left behind cannot hide the checkout that the ledger names.
    fs::write(
        shop.repo.join(".git/workctl-provision/wt-back-1"),
        shop.root.to_string_lossy().as_bytes(),
    )?;
    let doc = shop.at(T0).json(&["recover", "LEFT-1", "--json"])?;
    ensure!(
        doc["checkout"]["expected_path"] == "../wt-left-1" && doc["resumable"] == true,
        "{doc:#}"
    );
    ensure!(shop.claim("BACK-1", T0)?.1 == back);
    ensure!(shop.claim("CRASH-1", T0)?.1 == crashed);
    ensure!(!shop.root.join("elsewhere").exists());

    // New claims follow the new file.
    let (_, tree, expires) = shop.claim("NEW-1", T0)?;
    ensure!(tree == shop.root.join("elsewhere").join("new-1") && expires == T0 + 5 * 60);
    let (identity, late, _) = shop.claim("LATE-1", T0)?;
    write(&late.join("package.json"), "{}\n")?;
    git(&late, &["add", "."])?;
    shop.at(T0)
        .dir(&late)
        .claim(&identity)
        .refused(&["verify-write"], &["hotspot"])?;
    Ok(())
}

// @spec WCTL-CFG-006
#[test]
fn claims_and_reviews_from_an_older_ledger_keep_the_built_in_rules() -> Result<()> {
    let shop = Shop::new()?;
    git(&shop.repo, &["switch", "-q", "main"])?;
    shop.at(T0).ok(&["init"])?;
    shop.add("OLD-1", "src/**", false)?;
    shop.add("OLD-2", "old/**,Cargo.toml", false)?;
    // One task under review and one held, from before the upgrade.
    shop.submit("OLD-1", &[("src/a.js", "a\n")])?;
    let (identity, tree, _) = shop.claim("OLD-2", T0)?;
    shop.review_claim("OLD-1")?;
    shop.db()?.execute_batch(
        "ALTER TABLE tasks DROP COLUMN claim_rules;
         ALTER TABLE integration_leases DROP COLUMN target_branch;
         ALTER TABLE integration_leases DROP COLUMN lease_secs;
         DROP TABLE settings;",
    )?;
    shop.land(&format!(
        "{GENERIC}lease_minutes = 5\nprotected_files = []\n"
    ))?;
    for args in [
        &["ready", "--all"][..],
        &["summary"],
        &["doctor"],
        &["config"],
        &["gc-worktrees"],
        &["explain", "OLD-2"],
    ] {
        shop.at(T0).ok(args)?;
    }
    let settings: i64 = shop.db()?.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'settings'",
        [],
        |row| row.get(0),
    )?;
    ensure!(settings == 0, "a read-only command migrated the ledger");

    let expected = T0 + 60 + 30 * 60;
    let holder = shop.at(T0 + 60).dir(&tree).claim(&identity);
    let renewed = holder.ok(&["heartbeat", "OLD-2", "--agent", "ada"])?;
    ensure!(renewed.contains(&expected.to_string()), "{renewed}");
    write(&tree.join("Cargo.toml"), "\n")?;
    git(&tree, &["add", "."])?;
    holder.refused(&["verify-write"], &["hotspot file `Cargo.toml`"])?;
    // An old binary that claims a task again leaves the rules of the earlier claim behind.
    shop.db()?.execute(
        "UPDATE tasks SET claim_rules = ?1 WHERE id = 'OLD-2'",
        [r#"{"fence":0,"lease_secs":60,"protected_files":[]}"#],
    )?;
    let renewed = holder.ok(&["heartbeat", "OLD-2", "--agent", "ada"])?;
    ensure!(renewed.contains(&expected.to_string()), "{renewed}");
    holder.refused(&["verify-write"], &["hotspot file `Cargo.toml`"])?;
    shop.at(T0 + 60).review("heartbeat", "OLD-1", "1")?;
    let expires: i64 = shop.db()?.query_row(
        "SELECT expires_at FROM integration_leases WHERE task_id = 'OLD-1'",
        [],
        |row| row.get(0),
    )?;
    ensure!(expires == expected);
    Ok(())
}

// @spec WCTL-CFG-004
#[test]
fn the_target_branch_is_chosen_explicitly_and_never_guessed() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!("{GENERIC}target_branch = \"develop\"\n"))?;
    // The file reached main by a merge, but nobody has said which branch to follow.
    git(&shop.repo, &["branch", "-f", "main", "develop"])?;
    shop.at(T0).ok(&["init"])?;
    shop.add("CART-1", "src/**", false)?;
    // A task branch that exists is still not a target.
    git(&shop.repo, &["branch", "task/x", "develop"])?;
    let hint = "workctl init --target develop";
    shop.at(T0).refused(&["config"], &[hint])?;
    shop.at(T0)
        .refused(&["claim", "CART-1", "--agent", "ada"], &[hint])?;

    for (branch, part) in [
        ("nope", "does not exist"),
        ("main", "develop"),
        ("task/x", "is a task branch"),
        ("-x", ""),
        ("a..b", ""),
        ("", ""),
    ] {
        let target = format!("--target={branch}");
        shop.at(T0).refused(&["init", &target], &[part])?;
    }
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    let doc = shop.at(T0).json(&["config", "--json"])?;
    ensure!(doc["target_source"] == "recorded", "{doc:#}");
    let (identity, tree, _) = shop.claim("CART-1", T0)?;

    // Neither the target nor a conventional main branch accepts direct writes.
    for branch in ["develop", "main"] {
        git(&shop.repo, &["switch", "-q", branch])?;
        shop.at(T0)
            .claim(&identity)
            .refused(&["verify-write"], &["forbidden", branch])?;
    }

    // Losing the target is an error, not a reason to fall back to main.
    write(&tree.join("src/a.js"), "a\n")?;
    git(&tree, &["add", "."])?;
    git(&tree, &["commit", "-qm", "a"])?;
    shop.finish("CART-1", &identity)?;
    git(&shop.repo, &["branch", "-m", "develop", "renamed"])?;
    for args in [
        &["config"][..],
        &["integrate", "claim", "CART-1", "--agent", "rita"],
        &["mark-done", "CART-1"],
        &["gc-worktrees"],
    ] {
        shop.at(T0)
            .refused(args, &["`develop` does not exist", "init --target"])?;
    }
    Ok(())
}

// @spec WCTL-CFG-004, WCTL-INT-003
#[test]
fn the_target_cannot_move_under_a_review_or_an_unfinished_publication() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["unit"])))?;
    git(&shop.repo, &["branch", "-f", "main", "develop"])?;
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    shop.at(T0).dir(&tree).review("verify", "CART-1", "1")?;
    let switch = ["init", "--target", "main"];
    shop.at(T0).refused(&switch, &["CART-1", "rita"])?;
    shop.at(T0).ok(&["init", "--target", "develop"])?; // The same target is no change.

    // Once the review lease has run out it no longer holds the target, and cannot publish either.
    let base = shop.tip("develop")?;
    let later = shop.at(T0 + HOUR);
    later.ok(&switch)?;
    later.refused(&review("publish", "CART-1", "1"), &[])?;
    ensure!(shop.tip("main")? == base && shop.tip("develop")? == base);
    later.ok(&["init", "--target", "develop"])?;

    // A publication stopped between moving the branch and updating the checkout.
    let candidate = git(&tree, &["rev-parse", "HEAD"])?;
    let marker = format!("refs/workctl/pending/develop/{base}");
    git(&shop.repo, &["update-ref", &marker, &candidate])?;
    git(
        &shop.repo,
        &["update-ref", "refs/heads/develop", &candidate],
    )?;
    later.refused(&switch, &["publication"])?;
    later.ok(&["integrate", "claim", "CART-1", "--agent", "rita"])?;
    later.dir(&tree).review("verify", "CART-1", "2")?;
    later.review("publish", "CART-1", "2")?;
    ensure!(shop.repo.join("src/a.js").is_file());
    ensure!(git(&shop.repo, &["status", "--porcelain"])?.is_empty());
    ensure!(git(&shop.repo, &["for-each-ref", "refs/workctl"])?.is_empty());
    later.ok(&switch)?;
    Ok(())
}

// @spec WCTL-CFG-005
#[test]
fn checkouts_inside_the_repository_must_be_ignored_by_git() -> Result<()> {
    let shop = Shop::with(&format!("{GENERIC}worktree_path = \".trees/{{id}}\"\n"))?;
    shop.add("CART-1", "src/**", false)?;
    let explain = shop.at(T0).json(&["explain", "CART-1", "--json"])?;
    ensure!(
        explain["claimable"] == false && explain["blockers"][0]["kind"] == "config",
        "{explain:#}"
    );
    shop.at(T0)
        .refused(&["claim", "CART-1", "--agent", "ada"], &[".gitignore"])?;
    ensure!(!shop.repo.join(".trees").exists());
    write(
        &shop.repo.join(".gitignore"),
        ".worktree-lease.json\n/.trees/\n",
    )?;
    git(&shop.repo, &["commit", "-qam", "ignore checkouts"])?;
    let (_, tree, _) = shop.claim("CART-1", T0)?;
    ensure!(tree == shop.repo.join(".trees").join("cart-1"));
    ensure!(git(&shop.repo, &["status", "--porcelain"])?.is_empty());
    Ok(())
}

// @spec WCTL-CFG-004, WCTL-INT-004
#[test]
fn a_review_for_one_target_is_never_credited_to_another() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!("{GENERIC}{}", shop.checks(&["unit"])))?;
    git(&shop.repo, &["branch", "-f", "main", "develop"])?;
    shop.at(T0).ok(&["init"])?;
    shop.trust()?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    shop.review_claim("CART-1")?;
    shop.at(T0).dir(&tree).review("verify", "CART-1", "1")?;

    // The review for main expires, the operator moves on, and the work lands on develop by hand.
    let later = shop.at(T0 + HOUR);
    later.ok(&["init", "--target", "develop"])?;
    git(&shop.repo, &["merge", "-q", "--ff-only", "task/cart-1"])?;
    later.ok(&["mark-done", "CART-1"])?;
    ensure!(later.json(&["doctor", "--json"])?["error_count"] == 0);
    // Closed as a manual completion, not as `published`.
    ensure!(shop.phase("CART-1")? == ("released".to_owned(), 1));
    Ok(())
}

// @spec WCTL-CFG-004, WCTL-GC-003
#[test]
fn collection_and_new_work_follow_a_target_that_is_not_checked_out() -> Result<()> {
    let shop = Shop::with(GENERIC)?;
    shop.add("CART-1", "src/**", false)?;
    let tree = shop.submit("CART-1", &[("src/a.js", "a\n")])?;
    git(&shop.repo, &["merge", "-q", "--ff-only", "task/cart-1"])?;
    shop.at(T0).ok(&["mark-done", "CART-1"])?;
    // Only main is checked out, and main does not contain the work.
    git(&shop.repo, &["switch", "-q", "main"])?;
    // While someone uses the finished checkout for the target itself, nobody suggests removing it.
    for (branch, collectable) in [("develop", 0), ("task/cart-1", 1)] {
        git(&tree, &["switch", "-q", branch])?;
        let doctor = shop.at(T0).json(&["doctor", "--json"])?;
        let listed = doctor["worktrees"]["prunable_done_worktrees"].as_array();
        ensure!(listed.map(Vec::len) == Some(collectable), "{doctor:#}");
        let preview = shop.at(T0).ok(&["gc-worktrees"])?;
        ensure!(preview.contains("protected branch (develop)") == (collectable == 0));
    }
    let report = shop.at(T0).ok(&["gc-worktrees", "--apply"])?;
    ensure!(report.contains("REMOVED") && !tree.exists(), "{report}");
    ensure!(git(&shop.repo, &["branch", "--list", "task/*"])?.is_empty());
    let recorded: i64 = shop.db()?.query_row(
        "SELECT COUNT(*) FROM events WHERE event_type = 'worktree_gc'",
        [],
        |row| row.get(0),
    )?;
    ensure!(recorded == 1);

    // New work starts from the target as well, not from what is checked out here.
    shop.add("CART-2", "src/**", false)?;
    let (_, tree, _) = shop.claim("CART-2", T0)?;
    ensure!(git(&tree, &["rev-parse", "HEAD"])? == shop.tip("develop")?);
    ensure!(shop.tip("develop")? != shop.tip("main")?);
    Ok(())
}

// @spec WCTL-CFG-008
#[test]
fn showing_the_configuration_changes_nothing() -> Result<()> {
    let shop = Shop::new()?;
    shop.land(&format!(
        "{GENERIC}lease_minutes = 45\n{}",
        shop.checks(&["unit"])
    ))?;
    // It works before `init` and creates no ledger.
    shop.at(T0).ok(&["config", "--check"])?;
    shop.at(T0).ok(&["config"])?;
    ensure!(!shop.repo.join(".git/workctl.db").exists());
    shop.at(T0).ok(&["init", "--target", "develop"])?;
    let before = fs::read(shop.repo.join(".git/workctl.db"))?;
    let text = shop.at(T0).ok(&["config"])?;
    for part in ["develop", "generic", "45", "workctl.toml", "not trusted"] {
        ensure!(text.contains(part), "missing `{part}` in {text}");
    }
    let doc = shop.at(T0).json(&["config", "--json"])?;
    ensure!(doc["schema_version"] == 1 && doc["commit"] == shop.tip("develop")?);
    ensure!(doc["settings"]["lease_minutes"] == json!({"value": 45, "source": "file"}));
    ensure!(doc["settings"]["worktree_path"]["source"] == "profile");
    ensure!(fs::read(shop.repo.join(".git/workctl.db"))? == before);
    ensure!(shop.logged().is_empty());
    Ok(())
}
