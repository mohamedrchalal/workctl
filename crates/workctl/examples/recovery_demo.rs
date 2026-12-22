//! Walks through interrupted work and its recovery in a disposable repository.
//!
//! Run `cargo build` and then `cargo run --example recovery_demo`. It needs a debug build, because
//! it moves the clock instead of waiting 30 minutes. Everything happens in a new temporary directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const START: i64 = 1_800_000_000;
const EXPIRED: i64 = START + 1_801;

struct Demo {
    workctl: PathBuf,
    root: PathBuf,
    repo: PathBuf,
}

fn main() -> Result<()> {
    let workctl = std::env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .context("cannot locate the build directory")?
        .join(format!("workctl{}", std::env::consts::EXE_SUFFIX));
    ensure!(
        workctl.is_file(),
        "{} is missing; run `cargo build` first",
        workctl.display()
    );
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root = std::env::temp_dir().join(format!("workctl-demo-{stamp}"));
    let demo = Demo {
        workctl,
        repo: root.join("project"),
        root: root.clone(),
    };
    let result = demo.run();
    std::fs::remove_dir_all(&root)?;
    result?;
    println!("\nEvery check passed. The temporary repository was removed.");
    Ok(())
}

impl Demo {
    fn run(&self) -> Result<()> {
        self.set_up()?;
        let (tree, original) = self.interrupt()?;
        let before = evidence(&tree)?;
        let state = self.inspect_and_refuse(&tree, &before)?;
        let (winner, current) = self.race(&tree, &before, &state)?;
        self.fence_out(&tree, &original, &winner, &current)?;
        self.survive_a_crash(&tree)?;
        self.refuse_a_foreign_path(&tree)
    }

    fn set_up(&self) -> Result<()> {
        heading("1. Two agents, overlapping work, and a third with something else to do");
        for (name, text) in [
            (".gitignore", ".worktree-lease.json\n"),
            ("cart/total.js", "export const total = sum;\n"),
            ("search/index.js", "export const rank = [];\n"),
        ] {
            write(&self.repo.join(name), text.as_bytes())?;
        }
        git(&self.repo, &["init", "-q", "-b", "main"])?;
        git(&self.repo, &["config", "user.name", "Demo"])?;
        git(
            &self.repo,
            &["config", "user.email", "demo@example.invalid"],
        )?;
        git(&self.repo, &["config", "commit.gpgsign", "false"])?;
        git(&self.repo, &["config", "core.autocrlf", "false"])?;
        git(&self.repo, &["add", "."])?;
        git(&self.repo, &["commit", "-qm", "Start"])?;
        self.quiet(&["init"])?;
        for (id, title, scope) in [
            ("CART-1", "Round totals", "cart/**"),
            ("CART-2", "Show savings", "cart/total.js"),
            ("SEARCH-1", "Rank exact matches", "search/**"),
        ] {
            self.quiet(&[
                "add",
                id,
                "--segment",
                "demo",
                "--title",
                title,
                "--scope",
                scope,
            ])?;
        }
        Ok(())
    }

    /// Agent A claims, works and stops. Returns its checkout and identity.
    fn interrupt(&self) -> Result<(PathBuf, String)> {
        let claimed = self.json(START, &["claim", "CART-1", "--agent", "agent-a", "--json"])?;
        println!("  agent-a claimed CART-1 at fence 1");
        self.refused(START, None, &["claim", "CART-2", "--agent", "agent-b"])?;
        self.quiet(&["claim", "SEARCH-1", "--agent", "agent-c"])?;
        println!("  agent-c claimed SEARCH-1");

        heading("2. agent-a stops with staged, unstaged and untracked work");
        let tree = self.root.join("wt-cart-1");
        write(
            &tree.join("cart/total.js"),
            b"export const total = round(sum);\n",
        )?;
        git(&tree, &["add", "cart"])?;
        write(
            &tree.join("cart/total.js"),
            b"export const total = round(sum);\n// negative totals next\n",
        )?;
        write(&tree.join("cart/receipt.bin"), b"\x00\x01\xff receipt \x80")?;
        for (name, value) in evidence(&tree)? {
            println!("  {name:<24} {value}");
        }
        Ok((tree, identity(&claimed)?))
    }

    fn inspect_and_refuse(&self, tree: &Path, before: &Evidence) -> Result<String> {
        heading("3. The lease expires. Inspecting and claiming change nothing");
        print!("{}", indent(&self.ok(EXPIRED, &["recover", "CART-1"])?));
        self.refused(EXPIRED, None, &["claim", "CART-1", "--agent", "agent-b"])?;
        ensure!(evidence(tree)? == *before, "the work changed");
        println!("  same hashes, index, branch and HEAD as before");
        let report = self.json(EXPIRED, &["recover", "CART-1", "--json"])?;
        Ok(report["state_digest"]
            .as_str()
            .context("no state digest")?
            .to_owned())
    }

    fn race(&self, tree: &Path, before: &Evidence, state: &str) -> Result<(String, String)> {
        heading("4. agent-b and agent-c resume at the same moment");
        let attempt = |agent: &str| self.call(EXPIRED, None, None, &resume(agent, "1", state));
        let (b, c) = std::thread::scope(|scope| {
            let b = scope.spawn(|| attempt("agent-b"));
            let c = attempt("agent-c");
            (b.join(), c)
        });
        let b = b.map_err(|_| anyhow::anyhow!("demo thread failed"))??;
        let c = c?;
        ensure!(
            b.status.success() != c.status.success(),
            "expected one winner"
        );
        let (winner, won, lost) = if b.status.success() {
            ("agent-b", b, c)
        } else {
            ("agent-c", c, b)
        };
        println!("  {winner} now holds CART-1 at fence 2");
        println!("  the other: {}", stderr(&lost));
        ensure!(evidence(tree)? == *before, "the work changed");
        println!("  all three kinds of unfinished work survived");
        Ok((
            winner.to_owned(),
            identity(&serde_json::from_slice(&won.stdout)?)?,
        ))
    }

    fn fence_out(&self, tree: &Path, original: &str, winner: &str, current: &str) -> Result<()> {
        heading("5. The original agent-a process wakes up");
        let now = EXPIRED + 5;
        self.refused(
            now,
            Some(original),
            &["heartbeat", "CART-1", "--agent", "agent-a"],
        )?;
        self.refused(
            now,
            Some(original),
            &[
                "finish",
                "CART-1",
                "--agent",
                "agent-a",
                "--summary",
                "done",
            ],
        )?;
        let check = |claim| {
            self.command(now, Some(claim), None)
                .current_dir(tree)
                .arg("verify-write")
                .output()
        };
        let stale = check(original)?;
        ensure!(!stale.status.success(), "a stale write was authorized");
        println!("  its write check: {}", stderr(&stale));
        ensure!(check(current)?.status.success());
        println!("  {winner}'s write check: passed");
        Ok(())
    }

    fn survive_a_crash(&self, tree: &Path) -> Result<()> {
        heading("6. The next transfer crashes after replacing the lease file");
        let later = EXPIRED + 1_900;
        let before = evidence(tree)?;
        let report = self.json(later, &["recover", "CART-1", "--json"])?;
        let state = report["state_digest"].as_str().context("state")?;
        let args = resume("agent-d", "2", state);
        let crashed = self.call(later, None, Some("lease-installed"), &args)?;
        ensure!(!crashed.status.success(), "the fault did not fire");
        let report = self.json(later, &["recover", "CART-1", "--json"])?;
        println!(
            "  ledger still says fence {} ({}), lease file is {}",
            report["previous_claim"]["fence"],
            report["previous_claim"]["agent"].as_str().unwrap_or("-"),
            report["checkout"]["lease_file"]
        );
        let retried = self.call(later, None, None, &args)?;
        ensure!(retried.status.success(), "{}", stderr(&retried));
        ensure!(evidence(tree)? == before, "the work changed");
        println!("  the same command again: agent-d holds fence 3, work intact");
        Ok(())
    }

    fn refuse_a_foreign_path(&self, tree: &Path) -> Result<()> {
        heading("7. Something else is now at the expected path");
        std::fs::remove_dir_all(tree)?;
        write(&tree.join("theirs.txt"), b"someone else's file")?;
        git(tree, &["init", "-q", "-b", "main"])?;
        let later = EXPIRED + 9_000;
        self.refused(later, None, &["claim", "CART-1", "--agent", "agent-e"])?;
        let names: Vec<_> = std::fs::read_dir(tree)?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<_>>()?;
        ensure!(names.len() == 2, "a file was written into a foreign path");
        println!("  nothing was written there");
        Ok(())
    }

    fn command(&self, now: i64, claim: Option<&str>, fault: Option<&str>) -> Command {
        let mut command = Command::new(&self.workctl);
        command
            .current_dir(&self.repo)
            .env("WORKCTL_FIXTURE_NOW", now.to_string())
            .env_remove("WORKCTL_CLAIM");
        if let Some(claim) = claim {
            command.env("WORKCTL_CLAIM", claim);
        }
        if let Some(fault) = fault {
            command.env("WORKCTL_FIXTURE_FAULT", fault);
        }
        command
    }

    fn call(
        &self,
        now: i64,
        claim: Option<&str>,
        fault: Option<&str>,
        args: &[&str],
    ) -> Result<Output> {
        Ok(self.command(now, claim, fault).args(args).output()?)
    }

    fn ok(&self, now: i64, args: &[&str]) -> Result<String> {
        let out = self.call(now, None, None, args)?;
        ensure!(out.status.success(), "{args:?}: {}", stderr(&out));
        Ok(String::from_utf8(out.stdout)?)
    }

    fn quiet(&self, args: &[&str]) -> Result<()> {
        self.ok(START, args).map(drop)
    }

    fn json(&self, now: i64, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_str(&self.ok(now, args)?)?)
    }

    fn refused(&self, now: i64, claim: Option<&str>, args: &[&str]) -> Result<()> {
        let out = self.call(now, claim, None, args)?;
        ensure!(!out.status.success(), "{args:?} should have been refused");
        println!("  {}: {}", args[..2].join(" "), stderr(&out));
        Ok(())
    }
}

type Evidence = BTreeMap<&'static str, String>;

fn evidence(tree: &Path) -> Result<Evidence> {
    Ok(BTreeMap::from([
        ("branch", git(tree, &["rev-parse", "--abbrev-ref", "HEAD"])?),
        ("HEAD", git(tree, &["rev-parse", "HEAD"])?),
        (
            "staged total.js",
            git(tree, &["rev-parse", ":cart/total.js"])?,
        ),
        (
            "working total.js",
            git(tree, &["hash-object", "cart/total.js"])?,
        ),
        (
            "untracked receipt.bin",
            git(tree, &["hash-object", "cart/receipt.bin"])?,
        ),
    ]))
}

fn resume<'a>(agent: &'a str, fence: &'a str, state: &'a str) -> [&'a str; 12] {
    [
        "recover",
        "CART-1",
        "--resume",
        "--agent",
        agent,
        "--fence",
        fence,
        "--state",
        state,
        "--reason",
        "previous agent stopped",
        "--json",
    ]
}

fn identity(doc: &Value) -> Result<String> {
    Ok(doc["claim"].as_str().context("no identity")?.to_owned())
}

fn heading(text: &str) {
    println!("\n{text}");
}

fn indent(text: &str) -> String {
    text.lines().fold(String::new(), |out, line| {
        out + if line.is_empty() { "" } else { "  " } + line + "\n"
    })
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_owned()
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(path, bytes)?)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").current_dir(dir).args(args).output()?;
    ensure!(out.status.success(), "git {args:?}: {}", stderr(&out));
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}
