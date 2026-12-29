//! End-to-end tests for the format number of the ledger. Every test owns a disposable repository.

#[path = "support/command.rs"]
mod command;
#[path = "support/folder.rs"]
mod folder;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Barrier;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use rusqlite::config::DbConfig;
use serde_json::Value;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");
const IDENTITY: &str = "f1-00000000000000000000000000000000";

/// Every command that opens the ledger, with arguments that get it that far.
const COMMANDS: &[&[&str]] = &[
    &["init"],
    &["init", "--target", "main"],
    &["config"],
    &["trust"],
    &["trust", "--accept", "0000"],
    &["trust", "--revoke"],
    &[
        "add",
        "T-9",
        "--segment",
        "s",
        "--title",
        "t",
        "--scope",
        "z/**",
    ],
    &["ready"],
    &["ready", "--all", "--json"],
    &["explain", "T-1"],
    &["status"],
    &["summary"],
    &["context", "T-1"],
    &["claim", "T-1", "--agent", "a"],
    &["heartbeat", "T-1", "--agent", "a"],
    &["recover", "T-1"],
    &[
        "recover", "T-1", "--resume", "--agent", "a", "--fence", "0", "--state", "00", "--reason",
        "r",
    ],
    &["verify-write"],
    &["finish", "T-1", "--agent", "a", "--summary", "s"],
    &["reopen", "T-1", "--force", "--reason", "r"],
    &["mark-done", "T-1"],
    &["integrate", "status"],
    &["integrate", "claim", "T-1", "--agent", "a"],
    &[
        "integrate",
        "heartbeat",
        "T-1",
        "--agent",
        "a",
        "--fence",
        "1",
    ],
    &[
        "integrate",
        "release",
        "T-1",
        "--agent",
        "a",
        "--fence",
        "1",
    ],
    &["integrate", "verify", "T-1", "--agent", "a", "--fence", "1"],
    &[
        "integrate",
        "publish",
        "T-1",
        "--agent",
        "a",
        "--fence",
        "1",
    ],
    &["spec-check"],
    &["exec-build", "--", "git", "--version"],
    &["gc-worktrees"],
    &["gc-worktrees", "--apply"],
    &["doctor"],
    &["timeline"],
];

struct Bench {
    root: PathBuf,
    repo: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Bench {
    fn new() -> Result<Self> {
        let root = folder::create("workctl-ledger")?;
        let bench = Self {
            repo: root.join("project"),
            root,
        };
        fs::create_dir(&bench.repo)?;
        bench.git(&["init", "-q", "-b", "main"])?;
        for (key, value) in [
            ("user.name", "Ledger test"),
            ("user.email", "ledger@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            bench.git(&["config", "--local", key, value])?;
        }
        bench.git(&["commit", "-q", "--allow-empty", "-m", "base"])?;
        Ok(bench)
    }

    fn git(&self, args: &[&str]) -> Result<()> {
        let out = command::at(Some(&self.repo), "git").args(args).output()?;
        ensure!(out.status.success(), "git {args:?}: {out:?}");
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<Output> {
        Ok(command::at(Some(&self.repo), WORKCTL)
            .args(args)
            .env("WORKCTL_CLAIM", IDENTITY)
            .env("WORKCTL_REVIEW", "r1-00")
            .output()?)
    }

    fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        ensure!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8(out.stdout)?)
    }

    fn add(&self, id: &str) -> Result<()> {
        let scope = format!("{id}/**");
        self.ok(&[
            "add",
            id,
            "--segment",
            "s",
            "--title",
            "t",
            "--scope",
            &scope,
        ])?;
        Ok(())
    }

    fn file(&self, ending: &str) -> PathBuf {
        self.repo.join(format!(".git/workctl.db{ending}"))
    }

    fn db(&self) -> Result<Connection> {
        Ok(Connection::open(self.file(""))?)
    }

    fn format(&self) -> Result<i64> {
        Ok(self
            .db()?
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        Ok(self.db()?.query_row(
            "SELECT count(*) > 0 FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get(0),
        )?)
    }

    /// Turns the ledger into one from before the format number and claim identities.
    fn make_old(&self) -> Result<()> {
        self.db()?.execute_batch(
            "ALTER TABLE tasks DROP COLUMN claim_token;
             ALTER TABLE tasks DROP COLUMN claim_rules;
             DROP TABLE settings;
             DROP TABLE integration_leases;
             PRAGMA user_version = 0;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )?;
        Ok(())
    }

    /// Contents and time of the ledger and the contents of its log, if there is one.
    fn bytes(&self) -> Result<(Vec<u8>, SystemTime, Vec<u8>)> {
        let ledger = self.file("");
        Ok((
            fs::read(&ledger)?,
            fs::metadata(&ledger)?.modified()?,
            fs::read(self.file("-wal")).unwrap_or_default(),
        ))
    }

    /// Runs one command from several processes that start together.
    fn together(&self, count: usize, args: impl Fn(usize) -> Vec<String> + Sync) -> Result<()> {
        let barrier = Barrier::new(count);
        std::thread::scope(|scope| {
            let started: Vec<_> = (0..count)
                .map(|number| {
                    let (barrier, args) = (&barrier, args(number));
                    scope.spawn(move || {
                        let args: Vec<&str> = args.iter().map(String::as_str).collect();
                        barrier.wait();
                        self.ok(&args)
                    })
                })
                .collect();
            for one in started {
                one.join()
                    .map_err(|_| anyhow::anyhow!("a thread failed"))??;
            }
            Ok(())
        })
    }
}

// @spec WCTL-VER-001, WCTL-VER-003
#[test]
fn a_new_ledger_has_the_format_that_version_prints() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    let doc: Value = serde_json::from_str(&bench.ok(&["version", "--json"])?)?;
    ensure!(bench.format()? == 1 && doc["ledger_format"] == 1, "{doc}");
    Ok(())
}

// @spec WCTL-VER-003
#[test]
fn an_older_ledger_is_read_as_it_is_and_upgraded_by_the_first_write() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    bench.add("T-1")?;
    bench.make_old()?;
    let before = bench.bytes()?;
    for args in [
        &["ready", "--all"][..],
        &["explain", "T-1"],
        &["summary"],
        &["doctor"],
        &["timeline"],
        &["config"],
        &["trust"],
        &["gc-worktrees"],
        &["recover", "T-1"],
        &["status"],
        &["context", "T-1"],
        &["integrate", "status"],
        &["integrate", "status", "T-1"],
    ] {
        bench.ok(args)?;
        ensure!(bench.bytes()? == before, "{args:?} changed the ledger");
    }
    // There is nothing to verify on `main`, and finding that out changes nothing either.
    let out = bench.run(&["verify-write"])?;
    ensure!(out.status.code() == Some(1), "{out:?}");
    ensure!(bench.bytes()? == before, "verify-write changed the ledger");
    ensure!(bench.format()? == 0);

    bench.ok(&["claim", "T-1", "--agent", "a"])?;
    ensure!(bench.format()? == 1);
    for (table, column) in [
        ("tasks", "claim_token"),
        ("tasks", "claim_rules"),
        ("settings", "value"),
        ("integration_leases", "review_token"),
    ] {
        ensure!(bench.has_column(table, column)?, "{table}.{column}");
    }
    Ok(())
}

/// The first reviews had no identity and none of the later columns.
// @spec WCTL-VER-003, WCTL-INT-010
#[test]
fn reviews_and_claims_of_an_older_ledger_are_shown_and_checked_without_an_upgrade() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    for id in ["T-1", "T-2", "T-3"] {
        bench.add(id)?;
    }
    bench.ok(&["claim", "T-3", "--agent", "a"])?;
    bench.make_old()?;
    bench.db()?.execute_batch(
        "CREATE TABLE integration_leases (
             task_id TEXT PRIMARY KEY, agent TEXT NOT NULL, fence INTEGER NOT NULL,
             task_fence INTEGER NOT NULL, source_branch TEXT NOT NULL, source_oid TEXT NOT NULL,
             base_oid TEXT NOT NULL, candidate_oid TEXT NOT NULL, expires_at INTEGER NOT NULL,
             phase TEXT NOT NULL, attempt INTEGER NOT NULL);
         INSERT INTO integration_leases
             VALUES ('T-1', 'rita', 1, 1, 'task/t-1', 's', 'b', 'c', 9, 'claimed', 0);
         UPDATE tasks SET state = 'in_review', fence_token = 1 WHERE id IN ('T-1', 'T-2');
         PRAGMA wal_checkpoint(TRUNCATE);",
    )?;
    let before = bench.bytes()?;
    let shown = bench.ok(&["integrate", "status"])?;
    ensure!(
        shown.contains("T-1 | task=in_review | phase=claimed | lease=expired | agent=rita")
            && shown.contains("self_review=-")
            && shown.contains("T-2 | task=in_review | phase=unclaimed"),
        "{shown}"
    );
    let out = command::at(Some(&bench.root.join("wt-t-3")), WORKCTL)
        .arg("verify-write")
        .env("WORKCTL_CLAIM", IDENTITY)
        .output()?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(
        !out.status.success() && error.contains("older version"),
        "{error}"
    );
    ensure!(bench.bytes()? == before);
    Ok(())
}

// @spec WCTL-VER-003
#[test]
fn processes_that_create_or_upgrade_a_ledger_together_all_succeed() -> Result<()> {
    const AGENTS: usize = 6;
    let bench = Bench::new()?;
    bench.together(AGENTS, |_| vec!["init".to_owned()])?;
    ensure!(bench.format()? == 1);

    bench.make_old()?;
    let add = |number: usize| {
        let (id, scope) = (format!("T-{number}"), format!("{number}/**"));
        [
            "add",
            &id,
            "--segment",
            "s",
            "--title",
            "t",
            "--scope",
            &scope,
        ]
        .map(str::to_owned)
        .to_vec()
    };
    bench.together(AGENTS, add)?;
    ensure!(bench.format()? == 1);
    let tasks: i64 = bench
        .db()?
        .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))?;
    ensure!(tasks == 6, "{tasks}");
    Ok(())
}

/// Two commands that create the ledger meet when one holds the write lock and has not switched the
/// ledger to WAL mode yet. SQLite refuses the other one at once then, whatever its timeout is.
// @spec WCTL-VER-003, WCTL-VER-004
#[test]
fn a_ledger_that_somebody_is_creating_is_waited_for_by_every_command_that_writes() -> Result<()> {
    for args in [
        &["init"][..],
        &[
            "add",
            "T-1",
            "--segment",
            "s",
            "--title",
            "t",
            "--scope",
            "a/**",
        ],
    ] {
        let bench = Bench::new()?;
        let creating = bench.db()?;
        creating.execute_batch("BEGIN IMMEDIATE")?;
        let mut waiting = command::at(Some(&bench.repo), WORKCTL)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        std::thread::sleep(Duration::from_secs(1));
        let ended = waiting.try_wait()?;
        // Reading is possible meanwhile, and there is nothing to read yet.
        let read = bench.run(&["ready"])?;
        creating.execute_batch("ROLLBACK")?;
        let out = waiting.wait_with_output()?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(ended.is_none(), "{args:?} did not wait: {error}");
        ensure!(out.status.success(), "{args:?}: {error}");
        check_there_is_no_ledger(&read)?;
        bench.ok(&["ready"])?;
        ensure!(bench.format()? == 1);
    }
    Ok(())
}

fn check_there_is_no_ledger(out: &Output) -> Result<()> {
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.code() == Some(1) && error.contains("initialize it with workctl init"),
        "{out:?}"
    );
    Ok(())
}

/// A command that fails before it could create the tables leaves an empty file, or a ledger in WAL
/// mode without a table.
// @spec WCTL-VER-003, WCTL-VER-004
#[test]
fn a_ledger_whose_creation_failed_counts_as_none_until_the_next_command_creates_it() -> Result<()> {
    for left_behind in ["", "PRAGMA journal_mode = WAL"] {
        let bench = Bench::new()?;
        bench.db()?.execute_batch(left_behind)?;
        let before = bench.bytes()?;
        for args in [
            &["ready"][..],
            &["summary"],
            &["status"],
            &["context", "T-1"],
            &["timeline"],
            &["doctor"],
            &["verify-write"],
        ] {
            check_there_is_no_ledger(&bench.run(args)?).with_context(|| format!("{args:?}"))?;
        }
        bench.ok(&["config"])?;
        bench.ok(&["gc-worktrees"])?;
        ensure!(bench.bytes()? == before, "a command that reads changed it");
        bench.add("T-1")?;
        ensure!(bench.ok(&["ready"])?.contains("T-1"));
        ensure!(bench.format()? == 1);
    }
    Ok(())
}

/// A command that is killed during its first write leaves a journal that has to be rolled back. A
/// command that only reads cannot do that.
// @spec WCTL-VER-004
#[test]
fn a_creation_that_was_killed_is_explained_to_readers_and_repaired_by_init() -> Result<()> {
    let bench = Bench::new()?;
    let interrupted = bench.root.join("interrupted.db");
    let writing = Connection::open(&interrupted)?;
    // A cache this small makes SQLite write to the file before the transaction ends.
    writing.execute_batch(
        "PRAGMA cache_size = 1;
         BEGIN;
         CREATE TABLE filler (text);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
         INSERT INTO filler SELECT hex(randomblob(500)) FROM n;",
    )?;
    fs::copy(&interrupted, bench.file(""))?;
    fs::copy(
        bench.root.join("interrupted.db-journal"),
        bench.file("-journal"),
    )?;
    drop(writing);

    let before = bench.bytes()?;
    let out = bench.run(&["ready"])?;
    let error = String::from_utf8_lossy(&out.stderr);
    ensure!(
        out.status.code() == Some(1)
            && error.contains("was interrupted")
            && error.contains("`workctl init`"),
        "{error}"
    );
    ensure!(bench.bytes()? == before);
    bench.ok(&["init"])?;
    bench.ok(&["ready"])?;
    ensure!(bench.format()? == 1 && !bench.file("-journal").exists());
    Ok(())
}

/// Checks that no command reads or changes the ledger of `bench`, which has format 2.
fn check_every_command_is_refused(bench: &Bench) -> Result<()> {
    let before = bench.bytes()?;
    for args in COMMANDS {
        let out = bench.run(args)?;
        let error = String::from_utf8_lossy(&out.stderr);
        ensure!(out.status.code() == Some(1), "{args:?}: {out:?}");
        for part in ["format 2", "format 1", "`workctl update`"] {
            ensure!(error.contains(part), "{args:?}: {error}");
        }
        ensure!(bench.bytes()? == before, "{args:?} changed the ledger");
    }
    bench.ok(&["version", "--json"])?;
    Ok(())
}

// @spec WCTL-VER-002
#[test]
fn a_newer_ledger_is_refused_by_every_command_and_stays_as_it_is() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    bench.add("T-1")?;
    // A crash can leave the number in the log only. The ledger file itself still says 1.
    let newer = bench.db()?;
    newer.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    newer.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA user_version = 2;")?;
    drop(newer);
    ensure!(fs::metadata(bench.file("-wal"))?.len() > 0);
    check_every_command_is_refused(&bench)
}

// @spec WCTL-VER-002
#[test]
fn the_journal_mode_of_a_newer_ledger_is_not_changed() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    bench
        .db()?
        .execute_batch("PRAGMA journal_mode = DELETE; PRAGMA user_version = 2;")?;
    check_every_command_is_refused(&bench)?;
    ensure!(!bench.file("-wal").exists());
    Ok(())
}

/// Stops the dashboard when a test ends.
struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Returns everything that the dashboard sends: the status line, the headers and the body.
fn reply(address: &str, path: &str) -> Result<String> {
    let mut stream = TcpStream::connect(address)?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

fn start_dashboard(repo: &Path) -> Result<(Server, String)> {
    let mut server = Server(
        command::at(Some(repo), WORKCTL)
            .args(["dashboard", "--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().context("stdout")?).read_line(&mut line)?;
    let address = line.trim().rsplit('/').next().context("address")?;
    Ok((server, address.to_owned()))
}

// @spec WCTL-VER-002, WCTL-DASH-002
#[test]
fn a_running_dashboard_stops_reading_a_ledger_that_was_upgraded() -> Result<()> {
    let bench = Bench::new()?;
    bench.ok(&["init"])?;
    let (_server, address) = start_dashboard(&bench.repo)?;
    ensure!(reply(&address, "/api/state")?.starts_with("HTTP/1.1 200"));
    bench.db()?.pragma_update(None, "user_version", 2)?;
    let before = bench.bytes()?;
    for path in ["/api/state", "/api/tasks/T-1"] {
        let reply = reply(&address, path)?;
        ensure!(reply.starts_with("HTTP/1.1 503"), "{reply}");
        for part in ["format 2", "format 1", "`workctl update`"] {
            ensure!(reply.contains(part), "{reply}");
        }
    }
    ensure!(bench.bytes()? == before);
    Ok(())
}
