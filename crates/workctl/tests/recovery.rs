//! End-to-end tests for claim identity and in-place recovery of interrupted work.
//! Every test owns a disposable repository, ledger and set of worktrees.
#![cfg(debug_assertions)] // The fixture clock and fault points exist only in debug builds.

#[path = "support/command.rs"]
mod command;
#[path = "support/dashboard.rs"]
mod dashboard;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/link.rs"]
mod link;
#[path = "support/repository.rs"]
mod repository;
#[path = "support/review.rs"]
mod review;
#[path = "support/running.rs"]
mod running;
#[path = "support/unreadable.rs"]
mod unreadable;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Barrier;
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::Value;

use dashboard::Dashboard;
use folder::Folder;
use repository::git;
use unreadable::Unreadable;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const T0: i64 = 1_800_000_000;
/// One second after a lease granted at `T0` ends.
const LATER: i64 = T0 + 30 * 60 + 1;
const FAULT_EXIT: i32 = 86;
const BINARY: &[u8] = b"\x00\x01\xfe\xffunfinished\x00binary\r\n\x80";

struct Lab {
    root: PathBuf,
    _folder: Folder,
    repo: PathBuf,
}

/// One CLI call with an explicit clock, optional identity and optional fault point.
#[derive(Clone, Copy)]
struct Call<'a> {
    dir: &'a Path,
    now: i64,
    claim: Option<&'a str>,
    fault: Option<&'a str>,
}

impl<'a> Call<'a> {
    fn claim(self, claim: &'a str) -> Self {
        Self {
            claim: Some(claim),
            ..self
        }
    }

    fn fault(self, fault: &'a str) -> Self {
        Self {
            fault: Some(fault),
            ..self
        }
    }

    fn run(self, args: &[&str]) -> Result<Output> {
        let mut cmd = command::at(Some(self.dir), WORKCTL);
        cmd.args(args)
            .env("WORKCTL_FIXTURE_NOW", self.now.to_string());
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

    fn refused(self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        ensure!(
            out.status.code() == Some(1),
            "{args:?} should be refused, got {:?}: {}{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stderr)?)
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::File::create(path)?.write_all(bytes)?;
    Ok(())
}

fn init_repo(repo: &Path) -> Result<()> {
    repository::create(
        repo,
        "main",
        "[core]\nautocrlf = false\n[review]\ncheck = ok\ntest = ok\n",
    )?;
    write(&repo.join(".gitignore"), b".worktree-lease.json\n")?;
    write(&repo.join("demo/greeting.txt"), b"hello\n")?;
    write(
        &repo.join("other/notes.txt"),
        b"notes\nthat are long enough\nto be detected as a rename\n",
    )?;
    write(
        &repo.join("justfile"),
        b"set windows-shell := [\"C:/Program Files/Git/bin/bash.exe\", \"-c\"]\ncheck:\n    @git config --get review.check\ntest:\n    @git config --get review.test\n",
    )?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-qm", "base"])?;
    Ok(())
}

/// Everything that must survive inspection and a refused claim, plus the ledger.
#[derive(Debug, PartialEq, Eq)]
struct Evidence {
    files: BTreeMap<PathBuf, Vec<u8>>,
    index_entries: String,
    index_file: (Vec<u8>, SystemTime),
    branch: String,
    head: String,
    ledger: String,
}

fn files_under(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != ".git") {
                files_under(root, &path, out)?;
            }
        } else {
            out.insert(path.strip_prefix(root)?.to_owned(), fs::read(&path)?);
        }
    }
    Ok(())
}

impl Lab {
    fn new() -> Result<Self> {
        // The space keeps quoting mistakes visible.
        Self::inside(folder::create("workctl recovery")?)
    }

    fn inside(folder: Folder) -> Result<Self> {
        let root = folder.canonicalize()?;
        #[cfg(windows)]
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let lab = Self {
            repo: root.join("project"),
            root,
            _folder: folder,
        };
        init_repo(&lab.repo)?;
        lab.at(T0).ok(&["init"])?;
        Ok(lab)
    }

    fn at(&self, now: i64) -> Call<'_> {
        Call {
            dir: &self.repo,
            now,
            claim: None,
            fault: None,
        }
    }

    fn add(&self, id: &str, scope: &str) -> Result<()> {
        self.at(T0).ok(&[
            "add",
            id,
            "--segment",
            "demo",
            "--title",
            id,
            "--scope",
            scope,
        ])?;
        Ok(())
    }

    fn claim(&self, id: &str, agent: &str, now: i64) -> Result<String> {
        let doc = self
            .at(now)
            .json(&["claim", id, "--agent", agent, "--json"])?;
        Ok(doc["claim"].as_str().context("identity")?.to_owned())
    }

    fn tree(&self, id: &str) -> PathBuf {
        self.root.join(format!("wt-{}", id.to_lowercase()))
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.repo.join(".git/workctl.db"))?)
    }

    fn owner(&self, id: &str) -> Result<(String, String, i64)> {
        Ok(self.db()?.query_row(
            "SELECT state, COALESCE(agent,'-'), fence_token FROM tasks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    fn ledger(&self) -> Result<String> {
        let conn = self.db()?;
        let mut out = String::new();
        for table in ["tasks", "events"] {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY id"))?;
            let width = stmt.column_count();
            let rows = stmt.query_map([], |row| {
                (0..width)
                    .map(|i| {
                        row.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()
            })?;
            for row in rows {
                out.push_str(&row?.join("|"));
                out.push('\n');
            }
        }
        Ok(out)
    }

    fn evidence(&self, tree: &Path) -> Result<Evidence> {
        let index = PathBuf::from(git(
            tree,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?);
        // Read the raw index first. A later Git command may legitimately refresh it.
        let index_file = (fs::read(&index)?, fs::metadata(&index)?.modified()?);
        let mut files = BTreeMap::new();
        files_under(tree, tree, &mut files)?;
        Ok(Evidence {
            files,
            index_entries: git(tree, &["--no-optional-locks", "ls-files", "--stage"])?,
            index_file,
            branch: git(tree, &["rev-parse", "--abbrev-ref", "HEAD"])?,
            head: git(tree, &["rev-parse", "HEAD"])?,
            ledger: self.ledger()?,
        })
    }

    /// Agent A claims at T0, stages an edit, edits the same file again and adds an untracked binary.
    fn interrupted(&self, id: &str) -> Result<String> {
        self.add(id, "demo/**")?;
        let identity = self.claim(id, "agent-a", T0)?;
        leave_unfinished(&self.tree(id))?;
        Ok(identity)
    }

    fn inspect(&self, id: &str) -> Result<Value> {
        self.at(LATER).json(&["recover", id, "--json"])
    }

    fn state(&self, id: &str) -> Result<String> {
        let doc = self.inspect(id)?;
        Ok(doc["state_digest"]
            .as_str()
            .with_context(|| format!("no state digest in {doc:#}"))?
            .to_owned())
    }
}

fn leave_unfinished(tree: &Path) -> Result<()> {
    write(&tree.join("demo/greeting.txt"), b"hello staged\n")?;
    git(tree, &["add", "demo/greeting.txt"])?;
    write(
        &tree.join("demo/greeting.txt"),
        b"hello staged\nthen unstaged\n",
    )?;
    write(&tree.join("demo/render.bin"), BINARY)?;
    Ok(())
}

fn resume<'a>(id: &'a str, agent: &'a str, fence: &'a str, state: &'a str) -> Vec<&'a str> {
    vec![
        "recover",
        id,
        "--resume",
        "--agent",
        agent,
        "--fence",
        fence,
        "--state",
        state,
        "--reason",
        "agent stopped",
        "--json",
    ]
}

fn check_work_survived(tree: &Path) -> Result<()> {
    ensure!(fs::read(tree.join("demo/greeting.txt"))? == b"hello staged\nthen unstaged\n");
    ensure!(fs::read(tree.join("demo/render.bin"))? == BINARY);
    ensure!(git(tree, &["show", ":demo/greeting.txt"])? == "hello staged");
    ensure!(git(tree, &["show", "HEAD:demo/greeting.txt"])? == "hello");
    Ok(())
}

// @spec WCTL-REC-001, WCTL-READY-004
#[test]
fn recovery_warns_before_resuming_over_another_submission() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    let tree = lab.tree("DEMO-1");
    let digest = lab.state("DEMO-1")?;
    lab.add("DEMO-2", "demo/greeting.txt")?;
    let other = lab.claim("DEMO-2", "agent-b", LATER)?;
    let second = lab.tree("DEMO-2");
    write(&second.join("demo/greeting.txt"), b"another greeting\n")?;
    git(&second, &["commit", "-qam", "edit same file"])?;
    lab.at(LATER).claim(&other).ok(&[
        "finish",
        "DEMO-2",
        "--agent",
        "agent-b",
        "--summary",
        "new greeting",
    ])?;
    let before = lab.evidence(&tree)?;
    let ready = lab
        .at(LATER)
        .json(&["ready", "--task", "DEMO-1", "--json"])?;
    let info = lab.inspect("DEMO-1")?;
    ensure!(ready["warnings"][0]["task_id"] == "DEMO-2");
    ensure!(
        info["warnings"] == ready["warnings"],
        "inspection omitted the overlapping submission"
    );
    ensure!(info["resumable"] == true && info["state_digest"] == digest);
    let shown = lab.at(LATER).ok(&["recover", "DEMO-1"])?;
    let warning = shown
        .find("[in_review_overlap] DEMO-2 (agent=agent-b)")
        .context("missing warning")?;
    ensure!(
        warning
            < shown
                .find("workctl recover DEMO-1 --resume")
                .context("missing resume advice")?
    );
    ensure!(
        shown.contains("demo/** overlaps demo/greeting.txt"),
        "{shown}"
    );
    ensure!(lab.evidence(&tree)? == before);
    let resumed = lab
        .at(LATER)
        .json(&resume("DEMO-1", "agent-a", "1", &digest))?;
    ensure!(resumed["warnings"] == info["warnings"]);
    check_work_survived(&tree)?;
    ensure!(lab.inspect("DEMO-2")?["warnings"] == serde_json::json!([]));
    Ok(())
}

// @spec WCTL-NEXT-001, WCTL-NEXT-002, WCTL-NEXT-003
#[test]
fn next_in_a_subfolder_finds_the_holder_without_changing_anything() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let claim = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    let dir = tree.join("demo");
    let next = |now, proof: Option<&str>| -> Result<String> {
        let call = Call {
            dir: &dir,
            now,
            claim: proof,
            fault: None,
        };
        let out = call.run(&["next"])?;
        let text = String::from_utf8(out.stdout)?;
        let error = String::from_utf8(out.stderr)?;
        ensure!(out.status.success(), "{error}");
        if let Some((_, part)) = proof.and_then(|identity| identity.split_once('-')) {
            ensure!(!text.contains(part) && !error.contains(part));
        }
        Ok(text)
    };
    let queue = lab.at(T0).ok(&["next"])?;
    ensure!(
        queue.contains("workctl ready") && queue.contains("wt-demo-1") && queue.contains("agent-a"),
        "{queue}"
    );
    let before = lab.evidence(&tree)?;
    let missing = next(T0, None)?;
    ensure!(
        missing.contains("agent-a")
            && missing.contains("WORKCTL_CLAIM")
            && missing.contains("workctl recover DEMO-1"),
        "{missing}"
    );
    let wrong = next(T0, Some("f1-0123456789abcdef0123456789abcdef"))?;
    ensure!(
        wrong.contains("Stop writing") && !wrong.contains("git commit"),
        "{wrong}"
    );
    let start = next(T0, Some(&claim))?;
    ensure!(
        start.contains("demo/**") && start.contains("Start work"),
        "{start}"
    );
    let renew = next(T0 + 901, Some(&claim))?;
    ensure!(next(LATER, Some(&claim))?.contains("workctl heartbeat"));
    ensure!(
        renew.contains("workctl heartbeat DEMO-1 --agent agent-a"),
        "{renew}"
    );
    ensure!(lab.evidence(&tree)? == before);
    git(&lab.repo, &["commit", "-qm", "advance", "--allow-empty"])?;
    git(&tree, &["merge", "-q", "--no-commit", "--no-ff", "main"])?;
    leave_unfinished(&tree)?;
    let before = lab.evidence(&tree)?;
    let merge = next(T0, Some(&claim))?;
    ensure!(
        merge.trim_end().ends_with("git commit")
            && !merge.contains("--abort")
            && merge.contains("discard"),
        "{merge}"
    );
    ensure!(lab.evidence(&tree)? == before);
    git(&tree, &["merge", "--quit"])?;
    let before = lab.evidence(&tree)?;
    let edit = next(T0, Some(&claim))?;
    ensure!(
        edit.contains("1 staged, 1 unstaged, 1 untracked") && edit.contains("git commit"),
        "{edit}"
    );
    ensure!(lab.evidence(&tree)? == before);
    lab.add("DEMO-2", "demo/**")?;
    lab.claim("DEMO-2", "other", LATER)?;
    let waiting = next(LATER, Some(&claim))?;
    ensure!(
        waiting.contains("DEMO-2") && waiting.contains("workctl block DEMO-1"),
        "{waiting}"
    );
    Ok(())
}

// @spec WCTL-NEXT-001, WCTL-NEXT-002, WCTL-HAND-006
#[test]
fn next_and_recover_show_only_the_current_answer() -> Result<()> {
    let lab = Lab::new()?;
    let old = lab.interrupted("DEMO-1")?;
    let tree = lab.tree("DEMO-1");
    let here = Call {
        dir: &tree,
        ..lab.at(T0)
    };
    let block = |claim: &str, reason: &str| -> Result<()> {
        here.claim(claim)
            .ok(&["block", "DEMO-1", "--agent", "agent-a", "--reason", reason])?;
        let waiting = here.ok(&["next"])?;
        let outside = lab.at(T0).ok(&["next"])?;
        ensure!(
            outside.contains("DEMO-1 | blocked")
                && outside.contains("go to its folder")
                && outside.contains("workctl next"),
            "{outside}"
        );
        ensure!(here.ok(&["recover", "DEMO-1"])?.contains("Ask the user"));
        ensure!(
            waiting.contains(reason)
                && waiting.contains("workctl reopen DEMO-1 --reason")
                && waiting.contains("Ask the user")
                && waiting.contains("Change nothing"),
            "{waiting}"
        );
        Ok(())
    };
    block(&old, "first question")?;
    let reopen = |answer: &str| here.ok(&["reopen", "DEMO-1", "--reason", answer]);
    reopen("first answer")?;
    let ready = here.ok(&["next"])?;
    ensure!(
        here.ok(&["recover", "DEMO-1"])?
            .contains("Ask the user before taking over")
    );
    ensure!(
        ready.contains("first answer")
            && ready.contains("workctl recover DEMO-1 --resume")
            && ready.contains("Ask the user"),
        "{ready}"
    );
    let state = lab.state("DEMO-1")?;
    let resumed = here.json(&resume("DEMO-1", "agent-a", "1", &state))?;
    let claim = resumed["claim"].as_str().context("claim")?;
    ensure!(here.claim(claim).ok(&["next"])?.contains("first answer"));
    block(claim, "second question")?;
    let refusal = here.refused(&["claim", "DEMO-1", "--agent", "other"])?;
    ensure!(
        refusal.contains("second question") && refusal.contains("workctl reopen DEMO-1"),
        "{refusal}"
    );
    let context = here.ok(&["context", "DEMO-1"])?;
    ensure!(
        !context.contains("reopened:      first answer"),
        "{context}"
    );
    for args in [&["next"][..], &["recover", "DEMO-1"]] {
        let shown = here.ok(args)?;
        ensure!(
            !shown.contains("first answer") && shown.contains("second question"),
            "{shown}"
        );
    }
    reopen("second answer")?;
    ensure!(lab.inspect("DEMO-1")?["reopened"] == "second answer");
    for args in [&["next"][..], &["recover", "DEMO-1"]] {
        let shown = here.ok(args)?;
        ensure!(
            !shown.contains("first answer") && shown.contains("second answer"),
            "{shown}"
        );
    }
    Ok(())
}

// @spec WCTL-NEXT-001, WCTL-NEXT-002, WCTL-NEXT-003
#[test]
fn next_recognizes_a_task_even_when_it_cannot_recommend_writing() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    let check = |dir: &Path| -> Result<()> {
        let before = lab.evidence(dir)?;
        let shown = Call { dir, ..lab.at(T0) }.ok(&["next", "--claim", &identity])?;
        ensure!(
            shown.contains("DEMO-1")
                && shown.contains("Stop writing")
                && !shown.contains(&identity)
        );
        ensure!(before == lab.evidence(dir)?);
        Ok(())
    };
    git(&tree, &["switch", "--detach", "-q"])?;
    check(&tree)?;
    git(&tree, &["switch", "-q", "task/demo-1"])?;
    let lease = tree.join(".worktree-lease.json");
    let original = fs::read(&lease)?;
    write(&lease, b"unreadable")?;
    check(&tree)?;
    write(&lease, &original)?;
    let moved = lab.root.join("moved");
    git(
        &lab.repo,
        &[
            "worktree",
            "move",
            tree.to_str().context("old")?,
            moved.to_str().context("new")?,
        ],
    )?;
    check(&moved)?;
    git(
        &lab.repo,
        &[
            "worktree",
            "move",
            moved.to_str().context("old")?,
            tree.to_str().context("new")?,
        ],
    )?;
    lab.db()?.execute_batch(
        "ALTER TABLE tasks DROP COLUMN claim_token; ALTER TABLE tasks DROP COLUMN claim_rules;",
    )?;
    check(&tree)?;
    Ok(())
}

// @spec WCTL-NEXT-002, WCTL-HAND-006
#[test]
fn next_suggests_an_ordinary_claim_after_reopening_clean_work() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    let here = Call {
        dir: &tree,
        ..lab.at(T0)
    };
    here.claim(&identity).ok(&[
        "block", "DEMO-1", "--agent", "agent-a", "--reason", "waiting",
    ])?;
    here.ok(&["reopen", "DEMO-1", "--reason", "go ahead"])?;
    let clean = here.ok(&["next"])?;
    ensure!(clean.contains("go ahead") && clean.contains("workctl claim DEMO-1"));
    Ok(())
}

// @spec WCTL-HAND-005, WCTL-HAND-006, WCTL-LEASE-003, WCTL-LEASE-004
#[test]
fn blocking_preserves_a_merge_and_all_three_kinds_of_edits() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let old = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    git(&lab.repo, &["commit", "-qm", "advance", "--allow-empty"])?;
    git(&tree, &["merge", "-q", "--no-commit", "--no-ff", "main"])?;
    let merging = git(&tree, &["rev-parse", "MERGE_HEAD"])?;
    leave_unfinished(&tree)?;
    let mut before = lab.evidence(&tree)?;
    let reason = "Question: which\nversion?";
    let block = ["block", "DEMO-1", "--agent", "agent-a", "--reason", reason];
    lab.at(T0).refused(&block)?;
    lab.at(T0)
        .claim(&old)
        .refused(&["block", "DEMO-1", "--agent", "wrong", "--reason", "wait"])?;
    lab.at(T0)
        .claim(&old)
        .refused(&["block", "DEMO-1", "--agent", "agent-a", "--reason", "  "])?;
    ensure!(lab.ledger()? == before.ledger);
    let shown = lab.at(T0).claim(&old).ok(&block)?;
    ensure!(
        shown.contains("wt-demo-1") && shown.contains("workctl reopen DEMO-1 --reason"),
        "{shown}"
    );
    before.ledger = lab.ledger()?;
    ensure!(lab.evidence(&tree)? == before);
    ensure!(lab.owner("DEMO-1")? == ("blocked".into(), "agent-a".into(), 1));
    let check_old = || -> Result<()> {
        let ledger = lab.ledger()?;
        let call = lab.at(T0).claim(&old);
        call.refused(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
        call.refused(&["finish", "DEMO-1", "--agent", "agent-a", "--summary", "s"])?;
        call.refused(&block)?;
        ensure!(lab.ledger()? == ledger);
        Ok(())
    };
    check_old()?;
    let error = lab.at(T0).refused(&["reopen", "DEMO-1", "--reason", " "])?;
    ensure!(error.contains("--reason") && lab.ledger()? == before.ledger);
    let reopened = lab
        .at(T0)
        .ok(&["reopen", "DEMO-1", "--reason", "use\nboth"])?;
    ensure!(reopened.contains(r"use\nboth") && reopened.lines().count() == 1);
    let context = lab.at(T0).ok(&["context", "DEMO-1"])?;
    ensure!(
        context.contains(r"reopened:      use\nboth")
            && context.contains(r"Question: which\nversion?")
    );
    let state = lab.state("DEMO-1")?;
    lab.at(LATER)
        .ok(&resume("DEMO-1", "agent-b", "1", &state))?;
    check_old()?;
    check_work_survived(&tree)?;
    ensure!(git(&tree, &["rev-parse", "MERGE_HEAD"])? == merging);
    Ok(())
}

// @spec WCTL-READY-001, WCTL-READY-002
#[test]
fn an_overlapping_claim_is_explained_and_unrelated_work_proceeds() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    lab.add("DEMO-2", "demo/greeting.txt")?;
    lab.add("DEMO-3", "other/**")?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    let error = lab
        .at(T0 + 60)
        .refused(&["claim", "DEMO-2", "--agent", "agent-b"])?;
    for part in [
        "scope conflict",
        "DEMO-1",
        "agent-a",
        "demo/greeting.txt overlaps demo/**",
        "ttl=1740s",
    ] {
        ensure!(error.contains(part), "missing `{part}` in: {error}");
    }
    lab.claim("DEMO-3", "agent-c", T0 + 60)?;
    Ok(())
}

// @spec WCTL-LEASE-002, WCTL-LEASE-008, WCTL-READY-001
#[test]
fn simultaneous_claims_on_overlapping_tasks_have_one_winner() -> Result<()> {
    let lab = Lab::new()?;
    let ids = ["DEMO-1", "DEMO-2", "DEMO-3", "DEMO-4"];
    for id in ids {
        lab.add(id, "demo/**")?;
    }
    lab.add("FREE-1", "other/**")?;
    let barrier = Barrier::new(ids.len() * 2 + 1);
    let won = std::thread::scope(|scope| -> Result<usize> {
        let mut handles = Vec::new();
        for id in ids.iter().chain(&ids).chain(&["FREE-1"]) {
            let (barrier, lab) = (&barrier, &lab);
            handles.push(scope.spawn(move || {
                barrier.wait();
                lab.at(T0).run(&["claim", id, "--agent", "racer"])
            }));
        }
        let mut won = 0;
        for handle in handles {
            let out = handle
                .join()
                .map_err(|_| anyhow::anyhow!("thread failed"))??;
            won += usize::from(out.status.success());
            // Another claim may win. Its half-made checkout must not get in the way.
            let error = String::from_utf8_lossy(&out.stderr);
            let expected = ["scope conflict", "is not claimable"];
            ensure!(
                out.status.success() || expected.iter().any(|part| error.contains(part)),
                "{error}"
            );
        }
        Ok(won)
    })?;
    ensure!(
        won == 2,
        "one overlapping task and FREE-1 should win, got {won}"
    );
    ensure!(lab.owner("FREE-1")?.0 == "claimed");
    // A refused claim leaves no worktree behind.
    let trees = ids.iter().filter(|id| lab.tree(id).exists()).count();
    ensure!(trees == 1, "{trees} worktrees");
    Ok(())
}

// @spec WCTL-REC-001, WCTL-REC-002, WCTL-DOC-004, WCTL-SUM-001
#[test]
fn inspection_and_ordinary_claim_change_nothing() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    let tree = lab.tree("DEMO-1");
    // Same content, newer timestamp: a plain `git status` would rewrite the index here.
    let base = tree.join("other/notes.txt");
    write(&base, &fs::read(&base)?)?;
    let before = lab.evidence(&tree)?;

    let doc = lab.inspect("DEMO-1")?;
    ensure!(doc["schema_version"] == 1 && doc["kind"] == "recovery_inspection");
    ensure!(doc["status"] == "recovery_required" && doc["resumable"] == true);
    ensure!(doc["previous_claim"]["agent"] == "agent-a");
    ensure!(doc["previous_claim"]["fence"] == 1);
    ensure!(doc["previous_claim"]["expired"] == true);
    ensure!(doc["previous_claim"]["lease_expires_at"] == T0 + 1800);
    let checkout = &doc["checkout"];
    ensure!(checkout["expected_path"] == "../wt-demo-1", "{checkout:#}");
    ensure!(checkout["observed_path"] == "../wt-demo-1");
    ensure!(checkout["expected_branch"] == "task/demo-1");
    ensure!(checkout["observed_branch"] == "task/demo-1");
    ensure!(checkout["head"] == before.head);
    ensure!(checkout["lease_file"] == "current");
    ensure!(
        checkout["changes"]
            == serde_json::json!({"staged":1,"unstaged":1,"untracked":1,"unmerged":0}),
        "{checkout:#}"
    );
    ensure!(doc["blockers"][0]["kind"] == "recovery");
    ensure!(doc["blockers"][0]["code"] == "dirty_checkout");
    ensure!(doc["suggested_action"]["code"] == "resume");

    let text = lab.at(LATER).ok(&["recover", "DEMO-1"])?;
    ensure!(
        text.contains("agent-a") && text.contains("1 staged, 1 unstaged, 1 untracked"),
        "{text}"
    );
    let error = lab
        .at(LATER)
        .refused(&["claim", "DEMO-1", "--agent", "agent-b"])?;
    ensure!(error.contains("workctl recover DEMO-1"), "{error}");

    // Every reporting surface reaches the same verdict without side effects.
    let explain = lab.at(LATER).json(&["explain", "DEMO-1", "--json"])?;
    ensure!(explain["status"] == "recovery_required" && explain["claimable"] == false);
    let ready = lab.at(LATER).json(&["ready", "--json"])?;
    ensure!(ready["tasks"].as_array().is_some_and(Vec::is_empty));
    let all = lab.at(LATER).ok(&["ready", "--all"])?;
    ensure!(all.contains("DEMO-1 | RECOVERY-REQUIRED"), "{all}");
    let status = lab.at(LATER).ok(&["status"])?;
    ensure!(status.contains("RECOVERY"), "{status}");
    let summary = lab.at(LATER).ok(&["summary"])?;
    ensure!(
        summary.contains("queue | (none)")
            && summary.contains("recover | DEMO-1 | dirty_checkout | agent=agent-a | fence=1 | staged=1 | unstaged=1 | untracked=1 | unmerged=0"),
        "{summary}"
    );
    let doctor = lab.at(LATER).json(&["doctor", "--json"])?;
    ensure!(doctor["leases"]["recovery_required"][0]["task_id"] == "DEMO-1");
    ensure!(doctor["leases"]["expired_claimed_leases"][0]["reclaimable"] == false);
    ensure!(doctor["leases"]["lease_file_mismatches"] == serde_json::json!([]));

    ensure!(lab.evidence(&tree)? == before, "evidence changed");
    Ok(())
}

// @spec WCTL-REC-003, WCTL-REC-006
#[test]
fn concurrent_transfers_have_one_winner_and_every_change_survives() -> Result<()> {
    for _ in 0..3 {
        let lab = Lab::new()?;
        lab.interrupted("DEMO-1")?;
        let tree = lab.tree("DEMO-1");
        let before = lab.evidence(&tree)?;
        let state = lab.state("DEMO-1")?;
        let agents = ["agent-b", "agent-c", "agent-d", "agent-e"];
        let barrier = Barrier::new(agents.len());
        let outcomes = std::thread::scope(|scope| -> Result<Vec<_>> {
            let handles: Vec<_> = agents
                .iter()
                .map(|agent| {
                    let (barrier, lab, state) = (&barrier, &lab, &state);
                    scope.spawn(move || {
                        barrier.wait();
                        lab.at(LATER).run(&resume("DEMO-1", agent, "1", state))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().map_err(|_| anyhow::anyhow!("thread failed"))?)
                .collect()
        })?;
        let winners: Vec<&str> = agents
            .iter()
            .zip(&outcomes)
            .filter(|(_, out)| out.status.success())
            .map(|(agent, _)| *agent)
            .collect();
        ensure!(winners.len() == 1, "winners: {winners:?}");
        for out in outcomes.iter().filter(|out| !out.status.success()) {
            let error = String::from_utf8_lossy(&out.stderr);
            ensure!(
                error.contains("stale") && error.contains("fence 2") && error.contains(winners[0]),
                "{error}"
            );
        }
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), winners[0].into(), 2));
        check_work_survived(&tree)?;
        let after = lab.evidence(&tree)?;
        ensure!(after.index_entries == before.index_entries);
        ensure!(after.index_file == before.index_file);
        ensure!(after.head == before.head && after.branch == before.branch);
        let lease: Value = serde_json::from_slice(&fs::read(tree.join(".worktree-lease.json"))?)?;
        ensure!(lease["fence_token"] == 2 && lease["agent"] == winners[0]);

        let log = lab
            .at(LATER)
            .json(&["timeline", "--event", "task_recovered", "--json"])?;
        ensure!(log["total_matching_events"] == 1);
        let event = &log["events"][0];
        ensure!(event["agent"] == winners[0] && event["fence_token"] == 2);
        ensure!(event["created_at"] == LATER);
        let payload = &event["payload"];
        ensure!(payload["previous_agent"] == "agent-a" && payload["previous_fence"] == 1);
        ensure!(payload["new_fence"] == 2 && payload["reason"] == "agent stopped");
        ensure!(payload["state_digest"] == state.as_str() && payload["changes"]["staged"] == 1);
        let raw = payload.to_string();
        ensure!(
            !raw.contains("greeting") && !raw.contains("render.bin"),
            "{raw}"
        );
    }
    Ok(())
}

// @spec WCTL-LEASE-004
#[test]
fn the_original_process_is_fenced_out_even_with_the_same_agent_name() -> Result<()> {
    for successor in ["agent-b", "agent-a"] {
        let lab = Lab::new()?;
        let original = lab.interrupted("DEMO-1")?;
        let tree = lab.tree("DEMO-1");
        let staged = Call {
            dir: &tree,
            ..lab.at(T0 + 10)
        };
        staged.claim(&original).ok(&["verify-write"])?;

        let state = lab.state("DEMO-1")?;
        let granted = lab
            .at(LATER)
            .json(&resume("DEMO-1", successor, "1", &state))?;
        let current = granted["claim"].as_str().context("identity")?;
        let ledger = lab.ledger()?;

        let old = lab.at(LATER + 1).claim(&original);
        let beat = old.refused(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
        ensure!(
            beat.contains("fence 1") && beat.contains("fence 2") && beat.contains(successor),
            "{beat}"
        );
        ensure!(!beat.contains(current), "rejection leaked the new identity");
        old.refused(&["finish", "DEMO-1", "--agent", "agent-a", "--summary", "x"])?;
        let in_tree = Call { dir: &tree, ..old };
        let write_check = in_tree.refused(&["verify-write"])?;
        ensure!(write_check.contains("fence 1"), "{write_check}");
        ensure!(lab.ledger()? == ledger, "a refused call changed the ledger");

        // The successor continues from exactly where the first agent stopped.
        let new = Call {
            dir: &tree,
            ..lab.at(LATER + 2)
        }
        .claim(current);
        new.ok(&["verify-write"])?;
        new.ok(&["heartbeat", "DEMO-1", "--agent", successor])?;
        git(&tree, &["add", "demo"])?;
        new.ok(&["verify-write"])?;
        git(&tree, &["commit", "-qm", "finish recovered work"])?;
        new.ok(&[
            "finish",
            "DEMO-1",
            "--agent",
            successor,
            "--summary",
            "done",
        ])?;
        ensure!(lab.owner("DEMO-1")?.0 == "in_review");
    }
    Ok(())
}

// @spec WCTL-LEASE-004
#[test]
fn an_identity_is_required_and_never_shown_again() -> Result<()> {
    let lab = Lab::new()?;
    let identity = lab.interrupted("DEMO-1")?;
    let tree = lab.tree("DEMO-1");
    lab.add("DEMO-9", "other/**")?;
    let unrelated = lab.claim("DEMO-9", "agent-a", T0)?;
    ensure!(
        identity.starts_with("f1-") && identity.len() == 35,
        "{identity}"
    );
    ensure!(identity != unrelated);

    let live = lab.at(T0 + 5);
    let missing = live.refused(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
    ensure!(missing.contains("WORKCTL_CLAIM"), "{missing}");
    let guessed = format!("f1-{}", "0".repeat(32));
    // Same fence number from another task, a copied fence, and malformed input.
    for wrong in [
        unrelated.as_str(),
        guessed.as_str(),
        "1",
        "",
        "f1",
        "f1-zz",
        "fé-é",
    ] {
        let caller = live.claim(wrong);
        caller.refused(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
        caller.refused(&["finish", "DEMO-1", "--agent", "agent-a", "--summary", "x"])?;
        Call {
            dir: &tree,
            ..caller
        }
        .refused(&["verify-write"])?;
    }
    live.claim(&identity)
        .refused(&["heartbeat", "DEMO-1", "--agent", "someone-else"])?;
    live.ok(&[
        "heartbeat",
        "DEMO-1",
        "--agent",
        "agent-a",
        "--claim",
        &identity,
    ])?;

    let secret = &identity[3..];
    for args in [
        &["status"][..],
        &["summary"],
        &["context", "DEMO-1"],
        &["timeline", "--stats", "--json"],
        &["ready", "--all", "--json"],
        &["explain", "DEMO-1", "--json"],
        &["doctor", "--json"],
        &["recover", "DEMO-1", "--json"],
        &["--help"],
        &["heartbeat", "--help"],
    ] {
        for clock in [T0 + 5, LATER + 5] {
            let out = lab.at(clock).claim(&identity).ok(args)?;
            ensure!(!out.contains(secret), "{args:?} revealed the identity");
        }
    }
    let lease = fs::read_to_string(tree.join(".worktree-lease.json"))?;
    ensure!(!lease.contains(secret));
    Ok(())
}

// @spec WCTL-REC-003
#[test]
fn any_change_after_inspection_stops_the_transfer() -> Result<()> {
    type Change = fn(&Path) -> Result<()>;
    let changes: [(&str, Change); 7] = [
        ("unstaged edit", |t| {
            write(&t.join("demo/greeting.txt"), b"changed later\n")
        }),
        ("same-size untracked edit", |t| {
            let mut bytes = BINARY.to_vec();
            bytes[4] = b'U';
            write(&t.join("demo/render.bin"), &bytes)
        }),
        ("new untracked file", |t| {
            write(&t.join("demo/new.txt"), b"")
        }),
        ("deleted untracked file", |t| {
            Ok(fs::remove_file(t.join("demo/render.bin"))?)
        }),
        ("staged", |t| git(t, &["add", "demo/render.bin"]).map(drop)),
        ("commit", |t| git(t, &["commit", "-qm", "late"]).map(drop)),
        ("merge started", |t| {
            let head = git(t, &["rev-parse", "HEAD"])?;
            let path = git(
                t,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "MERGE_HEAD",
                ],
            )?;
            write(Path::new(&path), format!("{head}\n").as_bytes())
        }),
    ];
    for (name, change) in changes {
        let lab = Lab::new()?;
        lab.interrupted("DEMO-1")?;
        let tree = lab.tree("DEMO-1");
        let state = lab.state("DEMO-1")?;
        change(&tree)?;
        let before = lab.evidence(&tree)?;
        let error = lab
            .at(LATER)
            .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
        ensure!(error.contains("changed since"), "{name}: {error}");
        ensure!(lab.evidence(&tree)? == before, "{name}");
        // Inspecting again is enough to continue.
        let fresh = lab.state("DEMO-1")?;
        ensure!(fresh != state, "{name}");
        lab.at(LATER)
            .ok(&resume("DEMO-1", "agent-b", "1", &fresh))?;
    }
    Ok(())
}

// @spec WCTL-REC-003
#[test]
fn transfer_requires_every_argument_an_expired_lease_and_the_observed_fence() -> Result<()> {
    let lab = Lab::new()?;
    let identity = lab.interrupted("DEMO-1")?;
    let state = lab.state("DEMO-1")?;
    let ledger = lab.ledger()?;

    let live = lab
        .at(T0 + 60)
        .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
    ensure!(
        live.contains("active lease") && live.contains("agent-a"),
        "{live}"
    );
    for fence in ["0", "2", "99"] {
        let error = lab
            .at(LATER)
            .refused(&resume("DEMO-1", "agent-b", fence, &state))?;
        ensure!(error.contains("stale"), "{error}");
    }
    let full = resume("DEMO-1", "agent-b", "1", &state);
    for flag in ["--agent", "--fence", "--state", "--reason"] {
        let at = full.iter().position(|a| *a == flag).context("flag")?;
        let mut partial = full.clone();
        partial.drain(at..at + 2);
        ensure!(!lab.at(LATER).run(&partial)?.status.success(), "{flag}");
        let mut blank = full.clone();
        blank[at + 1] = "  ";
        ensure!(!lab.at(LATER).run(&blank)?.status.success(), "blank {flag}");
    }
    ensure!(
        !lab.at(LATER)
            .run(&["recover", "DEMO-1", "--agent", "b"])?
            .status
            .success()
    );
    lab.at(LATER).refused(&["recover", "NOPE", "--json"])?;
    ensure!(lab.ledger()? == ledger);

    // An owner who comes back before anyone else may renew, which ends the recovery window.
    lab.at(LATER)
        .claim(&identity)
        .ok(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
    lab.at(LATER)
        .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
    Ok(())
}

// @spec WCTL-REC-003, WCTL-LEASE-005
#[test]
fn a_late_owner_and_a_late_transfer_both_respect_newer_overlapping_claims() -> Result<()> {
    let lab = Lab::new()?;
    let identity = lab.interrupted("DEMO-1")?;
    lab.add("DEMO-2", "demo/greeting.txt")?;
    lab.claim("DEMO-2", "agent-d", LATER)?;
    let late = lab.at(LATER + 1).claim(&identity).refused(&[
        "heartbeat",
        "DEMO-1",
        "--agent",
        "agent-a",
    ])?;
    ensure!(
        late.contains("DEMO-2") && late.contains("expired"),
        "{late}"
    );
    let doc = lab.at(LATER + 1).json(&["recover", "DEMO-1", "--json"])?;
    ensure!(doc["resumable"] == false && doc["suggested_action"]["code"] == "wait");
    let state = doc["state_digest"]
        .as_str()
        .unwrap_or("0000000000000000")
        .to_owned();
    let error = lab
        .at(LATER + 1)
        .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
    ensure!(error.contains("DEMO-2"), "{error}");
    check_work_survived(&lab.tree("DEMO-1"))
}

// @spec WCTL-REC-005, WCTL-DOC-005
#[test]
fn an_interrupted_transfer_keeps_the_previous_owner_and_the_same_command_finishes_it() -> Result<()>
{
    for (fault, lease_file) in [
        ("lease-temp-written", "current"),
        ("lease-installed", "ahead"),
        ("before-commit", "ahead"),
    ] {
        let lab = Lab::new()?;
        let original = lab.interrupted("DEMO-1")?;
        let tree = lab.tree("DEMO-1");
        let state = lab.state("DEMO-1")?;
        let before = lab.evidence(&tree)?;
        let args = resume("DEMO-1", "agent-b", "1", &state);
        let out = lab.at(LATER).fault(fault).run(&args)?;
        ensure!(out.status.code() == Some(FAULT_EXIT), "{fault}: {out:?}");
        ensure!(out.stdout.is_empty());

        ensure!(
            lab.owner("DEMO-1")? == ("claimed".into(), "agent-a".into(), 1),
            "{fault}"
        );
        ensure!(lab.ledger()? == before.ledger, "{fault}");
        check_work_survived(&tree)?;
        let doc = lab.inspect("DEMO-1")?;
        ensure!(
            doc["checkout"]["lease_file"] == lease_file,
            "{fault}: {doc:#}"
        );
        ensure!(doc["resumable"] == true && doc["state_digest"] == state.as_str());
        ensure!(
            doc["checkout"]["changes"]["untracked"] == 1,
            "{fault}: {doc:#}"
        );
        let doctor = lab.at(LATER).json(&["doctor", "--json"])?;
        let mismatches = doctor["leases"]["lease_file_mismatches"]
            .as_array()
            .context("mismatches")?;
        ensure!(
            mismatches.is_empty() == (lease_file == "current"),
            "{fault}"
        );
        // While somebody holds the lock, the transfer may still be running.
        let lock = fs::File::open(lab.repo.join(".git/workctl-lease.lock"))?;
        lock.lock()?;
        let doctor = lab.at(LATER).json(&["doctor", "--json"])?;
        lock.unlock()?;
        ensure!(
            doctor["leases"]["lease_file_mismatches"] == serde_json::json!([]),
            "{fault}: {doctor:#}"
        );
        // Neither side can write while the ledger and lease file disagree.
        if lease_file == "ahead" {
            Call {
                dir: &tree,
                ..lab.at(T0 + 9)
            }
            .claim(&original)
            .refused(&["verify-write"])?;
        }

        lab.at(LATER).ok(&args)?;
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 2));
        ensure!(!tree.join(".worktree-lease.json.tmp").exists());
        check_work_survived(&tree)?;
        ensure!(lab.evidence(&tree)?.index_file == before.index_file);
    }
    Ok(())
}

// @spec WCTL-REC-005
#[test]
fn a_transfer_interrupted_after_commit_is_complete_and_recoverable_again() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    let state = lab.state("DEMO-1")?;
    let args = resume("DEMO-1", "agent-b", "1", &state);
    let out = lab.at(LATER).fault("after-commit").run(&args)?;
    ensure!(out.status.code() == Some(FAULT_EXIT));
    ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 2));
    let error = lab.at(LATER).refused(&args)?;
    ensure!(
        error.contains("stale") && error.contains("fence 2"),
        "{error}"
    );
    // Nobody holds the identity for fence 2, so it expires and the next transfer proceeds.
    lab.at(LATER + 1801)
        .ok(&resume("DEMO-1", "agent-c", "2", &state))?;
    check_work_survived(&lab.tree("DEMO-1"))
}

// @spec WCTL-REC-005, WCTL-LEASE-002
#[test]
fn an_interrupted_first_claim_can_simply_be_repeated() -> Result<()> {
    for fault in [
        "worktree-provisioned",
        "lease-temp-written",
        "lease-installed",
        "before-commit",
    ] {
        let lab = Lab::new()?;
        lab.add("DEMO-1", "demo/**")?;
        let args = ["claim", "DEMO-1", "--agent", "agent-a"];
        let out = lab.at(T0).fault(fault).run(&args)?;
        ensure!(out.status.code() == Some(FAULT_EXIT), "{fault}: {out:?}");
        ensure!(
            lab.owner("DEMO-1")? == ("ready".into(), "-".into(), 0),
            "{fault}"
        );
        // A different agent may take it. Nobody owns it yet.
        lab.at(T0).ok(&["claim", "DEMO-1", "--agent", "agent-b"])?;
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 1));
        ensure!(git(&lab.tree("DEMO-1"), &["status", "--porcelain"])?.is_empty());
    }
    Ok(())
}

// @spec WCTL-REC-005
#[test]
fn a_failed_commit_restores_the_previous_lease_file() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    let tree = lab.tree("DEMO-1");
    let state = lab.state("DEMO-1")?;
    lab.db()?.execute_batch(
        "CREATE TRIGGER fixture_refusal BEFORE UPDATE OF fence_token ON tasks
         BEGIN SELECT RAISE(ABORT, 'fixture refusal'); END;",
    )?;
    let before = lab.evidence(&tree)?;
    let args = resume("DEMO-1", "agent-b", "1", &state);
    let error = lab.at(LATER).refused(&args)?;
    ensure!(error.contains("fixture refusal"), "{error}");
    ensure!(lab.evidence(&tree)? == before);
    lab.db()?.execute_batch("DROP TRIGGER fixture_refusal")?;
    lab.at(LATER).ok(&args)?;
    Ok(())
}

/// Windows refuses to replace a file that a program opened without allowing its deletion, as some
/// editors and scanners do.
// @spec WCTL-REC-005, WCTL-LEASE-002
#[cfg(windows)]
#[test]
fn a_lease_file_held_open_stops_a_new_owner_until_it_is_closed() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const SHARE_READ_AND_WRITE: u32 = 0x1 | 0x2;
    let temp = Path::new(".worktree-lease.json.tmp");
    for unfinished in [true, false] {
        let lab = Lab::new()?;
        let tree = lab.tree("DEMO-1");
        let state;
        let args = if unfinished {
            lab.interrupted("DEMO-1")?;
            state = lab.state("DEMO-1")?;
            resume("DEMO-1", "agent-b", "1", &state)
        } else {
            lab.add("DEMO-1", "demo/**")?;
            lab.claim("DEMO-1", "agent-a", T0)?;
            vec!["claim", "DEMO-1", "--agent", "agent-b"]
        };
        let before = lab.evidence(&tree)?;

        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_AND_WRITE)
            .open(tree.join(".worktree-lease.json"))?;
        // Repeating it while the file is still open must be just as harmless.
        for _ in 0..2 {
            let error = lab.at(LATER).refused(&args)?;
            ensure!(
                error.contains("failed to install the lease file"),
                "{error}"
            );
            let mut after = lab.evidence(&tree)?;
            // The prepared lease file stays behind and is ignored.
            after.files.remove(temp);
            ensure!(after == before, "the refused command changed something");
        }
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-a".into(), 1));
        drop(reader);

        lab.at(LATER).ok(&args)?;
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 2));
        let lease = fs::read_to_string(tree.join(".worktree-lease.json"))?;
        ensure!(lease.contains("agent-b"), "{lease}");
        ensure!(!tree.join(temp).exists());
        if unfinished {
            check_work_survived(&tree)?;
        }
    }
    Ok(())
}

const TEMP: &str = ".worktree-lease.json.tmp";

// @spec WCTL-LEASE-009
#[test]
fn an_edit_to_a_tracked_file_named_like_the_temporary_lease_survives() -> Result<()> {
    for case in ["edited", "taken out", "hidden"] {
        let lab = Lab::new()?;
        lab.add("DEMO-1", "**")?;
        lab.claim("DEMO-1", "agent-a", T0)?;
        let tree = lab.tree("DEMO-1");
        write(&tree.join(TEMP), b"committed\n")?;
        git(&tree, &["add", "-f", TEMP])?;
        git(&tree, &["commit", "-qm", "a file of the project"])?;
        write(&tree.join(TEMP), BINARY)?;
        match case {
            "taken out" => git(&tree, &["rm", "-q", "--cached", TEMP])?,
            // `git status` says nothing about it.
            "hidden" => git(&tree, &["update-index", "--skip-worktree", TEMP])?,
            _ => String::new(),
        };
        let before = lab.evidence(&tree)?;

        let error = lab
            .at(LATER)
            .refused(&["claim", "DEMO-1", "--agent", "agent-b"])?;
        let hidden = case == "hidden";
        let reason = if hidden { TEMP } else { "recover DEMO-1" };
        ensure!(error.contains(reason), "{case}: {error}");
        ensure!(lab.evidence(&tree)? == before, "{case}: claim");
        if !hidden {
            let shown = lab.inspect("DEMO-1")?.to_string();
            ensure!(shown.contains(TEMP), "{shown}");
        }
        let state = lab.state("DEMO-1")?;
        let error = lab
            .at(LATER)
            .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
        ensure!(
            error.contains(TEMP) && error.contains("another name"),
            "{error}"
        );
        ensure!(lab.evidence(&tree)? == before, "{case}: recover");

        // As the message says, with a new inspection.
        fs::rename(tree.join(TEMP), tree.join("kept.bin"))?;
        let state = lab.state("DEMO-1")?;
        lab.at(LATER)
            .ok(&resume("DEMO-1", "agent-b", "1", &state))?;
        ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 2));
        ensure!(fs::read(tree.join("kept.bin"))? == BINARY, "{case}");
    }
    Ok(())
}

/// A tracked name may be the temporary lease itself or a separate file.
// @spec WCTL-LEASE-009, WCTL-REC-005
#[test]
fn a_leftover_beside_a_tracked_name_in_other_letters_is_replaced() -> Result<()> {
    check_other_letters(folder::create("workctl recovery")?)?;
    #[cfg(windows)]
    {
        let folder = folder::create("workctl recovery")?;
        // Also try with case sensitivity enabled on Windows, where new folders inherit it.
        let _ = command::at(None, "fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&*folder)
            .arg("enable")
            .output();
        check_other_letters(folder)?;
    }
    Ok(())
}

fn check_other_letters(folder: Folder) -> Result<()> {
    let lab = Lab::inside(folder)?;
    let other = TEMP.to_uppercase();
    write(&lab.repo.join(&other), b"committed\n")?;
    // Only the uppercase spelling exists so far. After a claim either spelling
    // might open a file even on a disk that tells them apart.
    let same_file = lab.repo.join(TEMP).try_exists()?;
    git(&lab.repo, &["add", "-f", &other])?;
    git(&lab.repo, &["commit", "-qm", "a file of the project"])?;
    lab.add("DEMO-1", "demo/**")?;
    let claim = ["claim", "DEMO-1", "--agent", "agent-a"];
    let before = lab.ledger()?;
    let out = lab.at(T0).fault("lease-temp-written").run(&claim)?;
    let tree = lab.tree("DEMO-1");
    ensure!(fs::read(tree.join(&other))? == b"committed\n");
    if same_file {
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(
            out.status.code() == Some(1)
                && error.contains(TEMP)
                && error.contains("file of the project"),
            "{error}"
        );
        ensure!(lab.ledger()? == before && !tree.join(".worktree-lease.json").try_exists()?);
        ensure!(
            fs::read_dir(&tree)?.any(|entry| entry.is_ok_and(|e| e.file_name() == other.as_str()))
        );
        return Ok(());
    }
    ensure!(out.status.code() == Some(FAULT_EXIT));
    ensure!(tree.join(TEMP).is_file());
    lab.at(T0).ok(&claim)?;
    ensure!(!tree.join(TEMP).exists() && tree.join(".worktree-lease.json").is_file());
    ensure!(fs::read(tree.join(&other))? == b"committed\n");
    Ok(())
}

// @spec WCTL-LEASE-009
#[test]
fn a_target_branch_that_tracks_the_name_of_the_temporary_lease_is_refused() -> Result<()> {
    let lab = Lab::new()?;
    write(&lab.repo.join(TEMP), b"committed\n")?;
    git(&lab.repo, &["add", "-f", TEMP])?;
    git(&lab.repo, &["commit", "-qm", "a file of the project"])?;
    lab.add("DEMO-1", "demo/**")?;
    let before = lab.ledger()?;
    // Repeating it must be just as harmless.
    for _ in 0..2 {
        let error = lab
            .at(T0)
            .refused(&["claim", "DEMO-1", "--agent", "agent-a"])?;
        ensure!(
            error.contains(TEMP) && error.contains("another name"),
            "{error}"
        );
        ensure!(lab.ledger()? == before);
        ensure!(fs::read(lab.repo.join(TEMP))? == b"committed\n");
    }

    git(&lab.repo, &["mv", TEMP, "notes.tmp"])?;
    git(&lab.repo, &["commit", "-qm", "rename it"])?;
    // The refused claim left a checkout without a lease, and it still has the old name.
    let tree = lab.tree("DEMO-1");
    ensure!(fs::read(tree.join(TEMP))? == b"committed\n");
    ensure!(!tree.join(".worktree-lease.json").exists());
    git(&tree, &["merge", "-q", "--ff-only", "main"])?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    ensure!(fs::read(tree.join("notes.tmp"))? == b"committed\n");
    Ok(())
}

fn snapshot(dir: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut files = BTreeMap::new();
    if dir.is_dir() {
        files_under(dir, dir, &mut files)?;
        for name in ["index", "HEAD", "config"] {
            let path = dir.join(".git").join(name);
            if path.is_file() {
                files.insert(Path::new(".git").join(name), fs::read(path)?);
            }
        }
    }
    Ok(files)
}

type Tamper = fn(&Lab, &Path) -> Result<()>;

/// Ways to replace a task's checkout, with the code each one must produce.
fn unsafe_checkouts() -> [(&'static str, Tamper); 12] {
    [
        ("foreign_repository", |_, tree| {
            fs::remove_dir_all(tree)?;
            init_repo(tree)?;
            git(tree, &["checkout", "-qb", "task/demo-1"])?;
            write(&tree.join("theirs.txt"), b"not ours")
        }),
        ("foreign_repository", |lab, tree| {
            // A linked worktree has a `.git` file like ours, but belongs to another repository.
            fs::remove_dir_all(tree)?;
            let other = lab.root.join("unrelated");
            init_repo(&other)?;
            git(
                &other,
                &[
                    "worktree",
                    "add",
                    "-qb",
                    "task/demo-1",
                    &tree.to_string_lossy(),
                ],
            )
            .map(drop)
        }),
        ("unregistered_checkout", |_, tree| {
            fs::remove_dir_all(tree)?;
            write(&tree.join("theirs.txt"), b"a plain directory")
        }),
        ("not_a_directory", |_, tree| {
            fs::remove_dir_all(tree)?;
            write(tree, b"a file")
        }),
        ("path_is_link", |lab, tree| {
            let moved = lab.root.join("elsewhere");
            fs::rename(tree, &moved)?;
            link::folder(&moved, tree)
        }),
        ("path_is_link", |lab, tree| {
            fs::remove_dir_all(tree)?;
            let other = lab.root.join("unrelated");
            init_repo(&other)?;
            link::folder(&other, tree)
        }),
        ("unregistered_checkout", |lab, tree| {
            // A copied `.git` file claims to be a different, real worktree of this repository.
            let other = lab.root.join("wt-other");
            git(
                &lab.repo,
                &["worktree", "add", "-qb", "other", &other.to_string_lossy()],
            )?;
            fs::copy(other.join(".git"), tree.join(".git"))?;
            Ok(())
        }),
        ("wrong_branch", |_, tree| {
            git(tree, &["checkout", "-qb", "elsewhere"]).map(drop)
        }),
        ("detached_head", |_, tree| {
            git(tree, &["checkout", "-q", "--detach"]).map(drop)
        }),
        ("missing_checkout", |_, tree| Ok(fs::remove_dir_all(tree)?)),
        ("branch_checked_out_elsewhere", |lab, tree| {
            let moved = lab.root.join("moved");
            git(
                &lab.repo,
                &[
                    "worktree",
                    "move",
                    &tree.to_string_lossy(),
                    &moved.to_string_lossy(),
                ],
            )
            .map(drop)
        }),
        ("lease_file_unsafe", |_, tree| {
            fs::remove_file(tree.join(".worktree-lease.json"))?;
            write(&tree.join(".worktree-lease.json/keep.txt"), b"keep")
        }),
    ]
}

// @spec WCTL-REC-004
#[test]
fn an_unsafe_checkout_is_named_and_never_written() -> Result<()> {
    for (code, tamper) in unsafe_checkouts() {
        let lab = Lab::new()?;
        lab.interrupted("DEMO-1")?;
        let tree = lab.tree("DEMO-1");
        let state = lab.state("DEMO-1")?;
        tamper(&lab, &tree)?;
        let before = (snapshot(&lab.root)?, snapshot(&tree)?, lab.ledger()?);

        let doc = lab.inspect("DEMO-1")?;
        ensure!(
            doc["blockers"][0]["code"] == code,
            "expected {code}: {doc:#}"
        );
        ensure!(
            doc["resumable"] == false && doc["state_digest"].is_null(),
            "{code}"
        );
        ensure!(doc["suggested_action"]["code"] == "fix_checkout", "{code}");
        let detail = doc["blockers"][0]["detail"].as_str().context("detail")?;
        for args in [
            vec!["claim", "DEMO-1", "--agent", "agent-b"],
            resume("DEMO-1", "agent-b", "1", &state),
        ] {
            let error = lab.at(LATER).refused(&args)?;
            ensure!(error.contains(detail), "{code}: {error}");
        }
        for args in [
            &["summary"][..],
            &["doctor"],
            &["ready", "--all"],
            &["status"],
        ] {
            lab.at(LATER).ok(args)?;
        }
        let after = (snapshot(&lab.root)?, snapshot(&tree)?, lab.ledger()?);
        // The ledger's own files live under the repository and may be touched by SQLite.
        ensure!(before.1 == after.1 && before.2 == after.2, "{code}");
        ensure!(
            before.0 == after.0,
            "{code}: files outside the checkout changed"
        );
    }
    Ok(())
}

// @spec WCTL-REC-004
#[cfg(unix)]
#[test]
fn a_linked_lease_file_is_never_followed() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    let state = lab.state("DEMO-1")?;
    let lease = lab.tree("DEMO-1").join(".worktree-lease.json");
    let victim = lab.root.join("victim.json");
    fs::rename(&lease, &victim)?;
    std::os::unix::fs::symlink(&victim, &lease)?;
    let before = fs::read(&victim)?;
    ensure!(lab.inspect("DEMO-1")?["blockers"][0]["code"] == "lease_file_unsafe");
    lab.at(LATER)
        .refused(&resume("DEMO-1", "agent-b", "1", &state))?;
    ensure!(fs::read(&victim)? == before);

    // A link at the temporary name is replaced, not followed.
    fs::remove_file(&lease)?;
    fs::copy(&victim, &lease)?;
    std::os::unix::fs::symlink(&victim, lease.with_extension("json.tmp"))?;
    let state = lab.state("DEMO-1")?;
    lab.at(LATER)
        .ok(&resume("DEMO-1", "agent-b", "1", &state))?;
    ensure!(fs::read(&victim)? == before);
    ensure!(!lease.is_symlink());
    Ok(())
}

// @spec WCTL-REC-001, WCTL-REC-004, WCTL-DOC-004
#[test]
fn work_that_git_cannot_read_is_never_reported_as_clean() -> Result<()> {
    let lab = Lab::new()?;
    // The user's own settings may allow long paths.
    git(&lab.repo, &["config", "core.longpaths", "false"])?;
    lab.add("DEMO-1", "demo/**")?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    let Some(hidden) = Unreadable::inside(&tree.join("demo"))? else {
        return Ok(());
    };
    let before = lab.ledger()?;

    let doc = lab.inspect("DEMO-1")?;
    ensure!(
        doc["blockers"][0]["code"] == "unreadable_checkout"
            && doc["resumable"] == false
            && doc["state_digest"].is_null(),
        "{doc:#}"
    );
    let detail = doc["blockers"][0]["detail"].as_str().context("detail")?;
    ensure!(detail.contains("deep"), "{detail}");
    for args in [
        vec!["claim", "DEMO-1", "--agent", "agent-b"],
        resume("DEMO-1", "agent-b", "1", "0123456789abcdef"),
    ] {
        let error = lab.at(LATER).refused(&args)?;
        ensure!(error.contains(detail), "{error}");
    }
    ensure!(lab.ledger()? == before);
    hidden.check()?;

    // One unreadable checkout does not stop the reports about everything else.
    for args in [&["summary"][..], &["ready", "--all"], &["status"]] {
        lab.at(LATER).ok(args)?;
    }
    let doctor = lab.at(LATER).json(&["doctor", "--json"])?;
    let findings = doctor["findings"].as_array().context("findings")?;
    ensure!(
        findings
            .iter()
            .any(|f| f["code"] == "worktree_unreadable" && f["task_id"] == "DEMO-1"),
        "{doctor:#}"
    );
    Ok(())
}

// @spec WCTL-REC-002
#[test]
fn an_ignored_folder_that_git_cannot_read_does_not_block() -> Result<()> {
    let lab = Lab::new()?;
    git(&lab.repo, &["config", "core.longpaths", "false"])?;
    write(
        &lab.repo.join(".gitignore"),
        b".worktree-lease.json\n/build/\n",
    )?;
    git(&lab.repo, &["commit", "-qam", "ignore build output"])?;
    lab.add("DEMO-1", "demo/**")?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    let Some(hidden) = Unreadable::inside(&lab.tree("DEMO-1").join("build"))? else {
        return Ok(());
    };
    lab.claim("DEMO-1", "agent-b", LATER)?;
    hidden.check()
}

// @spec WCTL-REC-002
#[test]
fn git_trace_output_is_not_taken_for_a_warning() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    let out = command::at(Some(&lab.repo), WORKCTL)
        .args(["recover", "DEMO-1", "--json"])
        .env("WORKCTL_FIXTURE_NOW", LATER.to_string())
        .env("GIT_TRACE", "1")
        .env("GIT_TRACE_SETUP", "1")
        .output()?;
    let doc: Value = serde_json::from_slice(&out.stdout)?;
    ensure!(doc["checkout"]["status"] == "clean", "{doc:#}");
    Ok(())
}

// @spec WCTL-REC-002, WCTL-LEASE-002
#[test]
fn clean_expired_work_keeps_its_ordinary_route_and_its_commits() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    write(&tree.join("demo/committed.txt"), b"kept\n")?;
    git(&tree, &["add", "demo"])?;
    git(&tree, &["commit", "-qm", "progress"])?;
    let head = git(&tree, &["rev-parse", "HEAD"])?;

    let doc = lab.inspect("DEMO-1")?;
    ensure!(doc["status"] == "expired_reclaimable");
    ensure!(doc["suggested_action"]["code"] == "claim");
    lab.claim("DEMO-1", "agent-b", LATER)?;
    ensure!(lab.owner("DEMO-1")? == ("claimed".into(), "agent-b".into(), 2));
    ensure!(git(&tree, &["rev-parse", "HEAD"])? == head);

    // Deliberately removed worktree: recreated from the task branch, commits intact.
    fs::remove_file(tree.join(".worktree-lease.json"))?;
    git(&lab.repo, &["worktree", "remove", &tree.to_string_lossy()])?;
    let later = LATER + 1801;
    ensure!(
        lab.at(later).json(&["recover", "DEMO-1", "--json"])?["suggested_action"]["code"]
            == "claim"
    );
    lab.claim("DEMO-1", "agent-c", later)?;
    ensure!(git(&tree, &["rev-parse", "HEAD"])? == head);
    ensure!(fs::read(tree.join("demo/committed.txt"))? == b"kept\n");
    Ok(())
}

/// The first commit conflicted and was resolved. Git still has a list of what comes next, and no
/// file shows that.
// @spec WCTL-REC-001, WCTL-REC-002
#[test]
fn a_paused_sequence_needs_recovery() -> Result<()> {
    for operation in ["cherry-pick", "revert"] {
        let lab = Lab::new()?;
        lab.add("DEMO-1", "demo/**")?;
        lab.claim("DEMO-1", "agent-a", T0)?;
        let tree = lab.tree("DEMO-1");
        let commit = |name: &str, text: &str| -> Result<String> {
            write(&tree.join(name), text.as_bytes())?;
            git(&tree, &["add", "demo"])?;
            git(&tree, &["commit", "-qm", name])?;
            git(&tree, &["rev-parse", "HEAD"])
        };
        git(&tree, &["switch", "-qc", "side"])?;
        let second = commit("demo/second.txt", "second\n")?;
        let greeting = commit("demo/greeting.txt", "theirs\n")?;
        if operation == "cherry-pick" {
            git(&tree, &["switch", "-q", "task/demo-1"])?;
        } else {
            git(&tree, &["switch", "-qC", "task/demo-1"])?;
        }
        commit("demo/greeting.txt", "ours\n")?;
        let out = command::at(Some(&tree), "git")
            .args([operation, &greeting, &second])
            .output()?;
        ensure!(!out.status.success(), "{out:?}");
        commit("demo/greeting.txt", "both\n")?;

        let doc = lab.inspect("DEMO-1")?;
        ensure!(doc["checkout"]["operation"] == operation, "{doc:#}");
        ensure!(
            doc["blockers"][0]["code"] == "operation_in_progress" && doc["resumable"] == true,
            "{doc:#}"
        );
        let error = lab
            .at(LATER)
            .refused(&["claim", "DEMO-1", "--agent", "agent-b"])?;
        ensure!(
            error.contains(&format!("a {operation} in progress")),
            "{error}"
        );
        let report = lab.at(LATER).ok(&["doctor"])?;
        ensure!(report.contains("lease_recovery_required"), "{report}");
    }
    Ok(())
}

/// Git keeps both in the same folder, and `git rebase --abort` does not end a `git am`.
// @spec WCTL-REC-001, WCTL-REC-002
#[test]
fn stopped_patches_are_not_taken_for_a_rebase() -> Result<()> {
    for operation in ["git am", "rebase"] {
        let lab = Lab::new()?;
        lab.add("DEMO-1", "demo/**")?;
        lab.claim("DEMO-1", "agent-a", T0)?;
        let tree = lab.tree("DEMO-1");
        let commit = |text: &str| -> Result<String> {
            write(&tree.join("demo/greeting.txt"), text.as_bytes())?;
            git(&tree, &["add", "demo"])?;
            git(&tree, &["commit", "-qm", text])
        };
        git(&tree, &["switch", "-qc", "side"])?;
        commit("theirs")?;
        let patches = lab.root.join("patches").to_string_lossy().into_owned();
        let patch = git(&tree, &["format-patch", "-1", "-o", &patches])?;
        git(&tree, &["switch", "-q", "task/demo-1"])?;
        commit("ours")?;
        let args = if operation == "rebase" {
            ["rebase", "--apply", "side"]
        } else {
            ["am", "--quiet", &patch]
        };
        let run = |args: &[&str]| command::at(Some(&tree), "git").args(args).output();
        let out = run(&args)?;
        ensure!(!out.status.success(), "{out:?}");

        let doc = lab.inspect("DEMO-1")?;
        ensure!(doc["checkout"]["operation"] == operation, "{doc:#}");
        if operation == "git am" {
            let error = lab
                .at(LATER)
                .refused(&["claim", "DEMO-1", "--agent", "agent-b"])?;
            ensure!(error.contains("a git am in progress"), "{error}");
            let refused = run(&["rebase", "--abort"])?;
            ensure!(!refused.status.success(), "{refused:?}");
        }
        let name = operation.trim_start_matches("git ");
        git(&tree, &[name, "--abort"])?;
        ensure!(lab.inspect("DEMO-1")?["checkout"]["operation"].is_null());
    }
    Ok(())
}

// @spec WCTL-REC-002
#[test]
fn reopened_work_with_leftovers_and_a_merge_in_progress_also_need_recovery() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    write(&tree.join("demo/committed.txt"), b"submitted")?;
    git(&tree, &["add", "demo"])?;
    git(&tree, &["commit", "-qm", "first attempt"])?;
    lab.at(T0 + 1).claim(&identity).ok(&[
        "finish",
        "DEMO-1",
        "--agent",
        "agent-a",
        "--summary",
        "forgot a file",
    ])?;
    write(&tree.join("demo/forgotten.txt"), b"left behind")?;
    lab.at(T0 + 2)
        .ok(&["reopen", "DEMO-1", "--reason", "changes requested"])?;
    let doc = lab.at(T0 + 3).json(&["recover", "DEMO-1", "--json"])?;
    ensure!(doc["status"] == "recovery_required" && doc["resumable"] == true);
    ensure!(doc["previous_claim"]["agent"] == "agent-a", "{doc:#}");
    lab.at(T0 + 3)
        .refused(&["claim", "DEMO-1", "--agent", "agent-b"])?;
    let state = doc["state_digest"].as_str().context("state")?;
    lab.at(T0 + 3)
        .ok(&resume("DEMO-1", "agent-b", "1", state))?;
    ensure!(fs::read(tree.join("demo/forgotten.txt"))? == b"left behind");

    // A merge that produced no visible change is still unfinished work.
    lab.add("DEMO-2", "other/**")?;
    lab.claim("DEMO-2", "agent-a", T0)?;
    let tree = lab.tree("DEMO-2");
    git(&lab.repo, &["commit", "-qm", "advance", "--allow-empty"])?;
    git(&tree, &["merge", "-q", "--no-commit", "--no-ff", "main"])?;
    ensure!(git(&tree, &["status", "--porcelain"])?.is_empty());
    let doc = lab.inspect("DEMO-2")?;
    ensure!(doc["checkout"]["operation"] == "merge", "{doc:#}");
    ensure!(doc["blockers"][0]["code"] == "operation_in_progress");
    ensure!(doc["resumable"] == true);
    Ok(())
}

// @spec WCTL-LEASE-004, WCTL-REC-001
#[test]
fn a_ledger_from_before_claim_identities_upgrades_only_when_written() -> Result<()> {
    let lab = Lab::new()?;
    lab.interrupted("DEMO-1")?;
    lab.db()?
        .execute_batch("ALTER TABLE tasks DROP COLUMN claim_token")?;
    let has_column = || -> Result<bool> {
        let conn = lab.db()?;
        let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
        let names = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(names.iter().any(|n| n == "claim_token"))
    };
    for args in [
        &["ready", "--all"][..],
        &["summary"],
        &["doctor"],
        &["timeline"],
        &["explain", "DEMO-1"],
        &["recover", "DEMO-1"],
    ] {
        lab.at(LATER).ok(args)?;
    }
    ensure!(!has_column()?, "a read-only command migrated the ledger");
    let error = lab
        .at(T0 + 5)
        .claim(&format!("f1-{}", "a".repeat(32)))
        .refused(&["heartbeat", "DEMO-1", "--agent", "agent-a"])?;
    ensure!(error.contains("older version"), "{error}");
    ensure!(has_column()?);
    let state = lab.state("DEMO-1")?;
    lab.at(LATER)
        .ok(&resume("DEMO-1", "agent-b", "1", &state))?;
    check_work_survived(&lab.tree("DEMO-1"))
}

// @spec WCTL-LEASE-006
#[test]
fn unsafe_and_ambiguous_task_ids_never_reach_the_filesystem() -> Result<()> {
    let lab = Lab::new()?;
    let add = |id: &str| {
        lab.at(T0).run(&[
            "add",
            "--segment",
            "demo",
            "--title",
            "t",
            "--scope",
            "demo/**",
            "--",
            id,
        ])
    };
    for id in [
        "../escape",
        "a/b",
        r"a\b",
        "..",
        ".",
        "a..b",
        "-x",
        ".hidden",
        "a b",
        "x.lock",
        "x.",
        "a:b",
        "caf\u{e9}",
        "",
        "a\nb",
    ] {
        ensure!(!add(id)?.status.success(), "accepted {id:?}");
    }
    for id in ["T-1", "a.b_c-2", "0"] {
        ensure!(add(id)?.status.success(), "rejected {id:?}");
    }
    ensure!(
        !add("t-1")?.status.success(),
        "accepted a case-only variant"
    );

    // Rows that an older version could have written.
    lab.db()?.execute_batch(
        "UPDATE tasks SET id='../escape' WHERE id='0';
         INSERT INTO tasks (id,segment,title,state,scope_paths,depends_on,created_at,updated_at)
           SELECT 't-1',segment,title,state,scope_paths,depends_on,created_at,updated_at
           FROM tasks WHERE id='T-1';",
    )?;
    for (id, code) in [
        ("../escape", "unsafe_task_id"),
        ("T-1", "ambiguous_task_id"),
        ("t-1", "ambiguous_task_id"),
    ] {
        let doc = lab.at(T0).json(&["recover", id, "--json"])?;
        ensure!(doc["blockers"][0]["code"] == code, "{doc:#}");
        lab.at(T0).refused(&["claim", id, "--agent", "a"])?;
    }
    let names: Vec<_> = fs::read_dir(&lab.root)?
        .map(|e| Ok(e?.file_name()))
        .collect::<Result<_>>()?;
    ensure!(names == ["project"], "unexpected siblings: {names:?}");
    Ok(())
}

// @spec WCTL-LEASE-002
#[test]
fn a_claim_from_inside_another_worktree_still_lands_beside_the_primary_checkout() -> Result<()> {
    let lab = Lab::new()?;
    let nested = lab.root.join("deep/nested/tree");
    git(
        &lab.repo,
        &["worktree", "add", "-qb", "side", &nested.to_string_lossy()],
    )?;
    lab.add("DEMO-1", "demo/**")?;
    let call = Call {
        dir: &nested,
        ..lab.at(T0)
    };
    let doc = call.json(&["claim", "DEMO-1", "--agent", "agent-a", "--json"])?;
    ensure!(doc["schema_version"] == 1 && doc["fence_token"] == 1);
    ensure!(lab.tree("DEMO-1").join("demo/greeting.txt").is_file());
    ensure!(!lab.root.join("deep/nested/wt-demo-1").exists());
    Ok(())
}

// @spec WCTL-SCOPE-003, WCTL-SCOPE-002
#[test]
fn a_write_check_sees_both_sides_of_a_rename_type_changes_and_unusual_names() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    let check = Call {
        dir: &tree,
        ..lab.at(T0 + 1)
    }
    .claim(&identity);
    git(&tree, &["mv", "other/notes.txt", "demo/notes.txt"])?;
    let error = check.refused(&["verify-write"])?;
    ensure!(error.contains("other/notes.txt"), "{error}");
    git(&tree, &["reset", "-q", "--hard"])?;

    // A space in front makes it another folder.
    write(&tree.join(" demo/notes.txt"), b"elsewhere")?;
    git(&tree, &["add", " demo"])?;
    let error = check.refused(&["verify-write"])?;
    ensure!(error.contains("` demo/notes.txt`"), "{error}");
    git(&tree, &["reset", "-q", "--hard"])?;

    write(&tree.join("demo/caf\u{e9} menu.txt"), b"ok")?;
    git(&tree, &["add", "demo"])?;
    check.ok(&["verify-write"])?;

    // Turn a tracked file outside the scope into a symbolic link, using only the index.
    let blob = git(&tree, &["rev-parse", "HEAD:other/notes.txt"])?;
    git(
        &tree,
        &[
            "update-index",
            "--cacheinfo",
            &format!("120000,{blob},other/notes.txt"),
        ],
    )?;
    let error = check.refused(&["verify-write"])?;
    ensure!(error.contains("other/notes.txt"), "{error}");
    Ok(())
}

// @spec WCTL-INT-003
#[test]
fn a_verified_candidate_is_refused_once_main_advances_until_verified_again() -> Result<()> {
    let lab = Lab::new()?;
    lab.add("DEMO-1", "demo/**")?;
    let identity = lab.claim("DEMO-1", "agent-a", T0)?;
    let tree = lab.tree("DEMO-1");
    write(&tree.join("demo/feature.txt"), b"feature\n")?;
    git(&tree, &["add", "demo"])?;
    git(&tree, &["commit", "-qm", "feature"])?;
    lab.at(T0).claim(&identity).ok(&[
        "finish",
        "DEMO-1",
        "--agent",
        "agent-a",
        "--summary",
        "ready",
    ])?;
    let review = |call: Call<'_>, verb: &str, fence: &str| {
        call.run(&[
            "integrate",
            verb,
            "DEMO-1",
            "--agent",
            "rita",
            "--fence",
            fence,
        ])
    };
    let in_tree = Call {
        dir: &tree,
        ..lab.at(T0)
    };
    in_tree.ok(&["integrate", "claim", "DEMO-1", "--agent", "rita"])?;
    ensure!(review(in_tree, "verify", "1")?.status.success());

    write(&lab.repo.join("other/notes.txt"), b"someone else landed\n")?;
    git(&lab.repo, &["commit", "-qam", "advance main"])?;
    let advanced = git(&lab.repo, &["rev-parse", "main"])?;
    let refused = review(lab.at(T0), "publish", "1")?;
    ensure!(!refused.status.success());
    ensure!(git(&lab.repo, &["rev-parse", "main"])? == advanced);
    ensure!(!review(in_tree, "verify", "1")?.status.success());
    ensure!(review(lab.at(T0), "release", "1")?.status.success());

    let candidate = lab.root.join("candidate");
    git(
        &lab.repo,
        &[
            "worktree",
            "add",
            "-qb",
            "candidate",
            &candidate.to_string_lossy(),
            "main",
        ],
    )?;
    git(
        &candidate,
        &["merge", "-q", "--no-ff", "-m", "combine", "task/demo-1"],
    )?;
    let fresh = Call {
        dir: &candidate,
        ..lab.at(T0)
    };
    fresh.ok(&[
        "integrate",
        "claim",
        "DEMO-1",
        "--agent",
        "rita",
        "--candidate",
        "candidate",
    ])?;
    ensure!(
        !review(fresh, "publish", "2")?.status.success(),
        "published without verification"
    );
    ensure!(review(fresh, "verify", "2")?.status.success());
    ensure!(review(fresh, "publish", "2")?.status.success());
    ensure!(fs::read(lab.repo.join("demo/feature.txt"))? == b"feature\n");
    ensure!(fs::read(lab.repo.join("other/notes.txt"))? == b"someone else landed\n");
    Ok(())
}

fn get(dashboard: &Dashboard, path: &str) -> Result<Value> {
    let reply = dashboard.reply(path)?;
    let body = reply.split_once("\r\n\r\n").context("no body")?.1;
    Ok(serde_json::from_str(body)?)
}

// @spec WCTL-DASH-006, WCTL-DASH-002, WCTL-REC-002
#[test]
fn the_dashboard_reports_recovery_with_the_same_verdict_and_changes_nothing() -> Result<()> {
    let lab = Lab::new()?;
    let identity = lab.interrupted("DEMO-1")?;
    lab.add("DEMO-2", "other/**")?;
    let tree = lab.tree("DEMO-1");
    let before = lab.evidence(&tree)?;
    let mut workctl = command::at(Some(&lab.repo), WORKCTL);
    workctl.env("WORKCTL_FIXTURE_NOW", LATER.to_string());
    let dashboard = Dashboard::start(workctl)?;

    let state = get(&dashboard, "/api/state")?;
    let explain = lab.at(LATER).json(&["explain", "DEMO-1", "--json"])?;
    let task = &state["tasks"][0];
    ensure!(task["id"] == "DEMO-1" && task["claimable"] == false && task["expired"] == true);
    ensure!(task["status"] == explain["status"] && task["status"] == "recovery_required");
    ensure!(task["blockers"][0]["kind"] == "recovery", "{task:#}");
    ensure!(task["blockers"][0]["detail"] == explain["blockers"][0]["detail"]);
    ensure!(task["blockers"][0]["changes"]["untracked"] == 1);
    ensure!(state["tasks"][1]["status"] == "ready" && state["tasks"][1]["claimable"] == true);
    let detail = get(&dashboard, "/api/tasks/DEMO-1")?;
    ensure!(detail["task"]["blockers"] == task["blockers"]);
    ensure!(!state.to_string().contains(&identity[3..]));
    ensure!(!detail.to_string().contains(&identity[3..]));
    ensure!(lab.evidence(&tree)? == before);
    Ok(())
}
