//! End-to-end CLI tests for checkout-isolated `CARGO_TARGET_DIR` enforcement in
//! `workctl integrate verify` and `workctl exec-build`.

#[path = "../src/command.rs"]
mod command;

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

fn run_with_env(
    dir: &Path,
    bin: &str,
    args: &[&str],
    envs: &[(&str, Option<&OsStr>)],
) -> Result<Output> {
    let mut cmd = command::at(Some(dir), bin);
    cmd.args(args);
    for (key, value) in envs {
        match value {
            Some(val) => {
                cmd.env(key, val);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    cmd.output()
        .with_context(|| format!("launch {bin} {args:?}"))
}

fn ok(dir: &Path, bin: &str, args: &[&str]) -> Result<String> {
    ok_with_env(dir, bin, args, &[])
}

fn ok_with_env(
    dir: &Path,
    bin: &str,
    args: &[&str],
    envs: &[(&str, Option<&OsStr>)],
) -> Result<String> {
    let out = run_with_env(dir, bin, args, envs)?;
    ensure!(
        out.status.success(),
        "{bin} {args:?} failed: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn write_file(dir: &Path, name: &str, contents: &str) -> Result<()> {
    File::create(dir.join(name))?.write_all(contents.as_bytes())?;
    Ok(())
}

fn canonical_plain(path: &Path) -> Result<PathBuf> {
    let canon = fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        if let Some(raw) = canon.to_str() {
            if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                return Ok(PathBuf::from(format!(r"\\{unc}")));
            }
            if let Some(rest) = raw.strip_prefix(r"\\?\") {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(canon)
}

fn with_repo(test: impl FnOnce(&Path, &Path) -> Result<()>) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let root =
        std::env::temp_dir().join(format!("workctl-target-iso-{}-{stamp}", std::process::id()));
    fs::create_dir(&root)?;
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    ok(&repo, "git", &["init", "-b", "main"])?;
    for (key, val) in [
        ("user.name", "Target Isolation Test"),
        ("user.email", "tests@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        ok(&repo, "git", &["config", "--local", key, val])?;
    }
    write_file(&repo, ".gitignore", ".worktree-lease.json\n/target\n")?;
    write_file(
        &repo,
        "justfile",
        concat!(
            "set windows-shell := [\"C:/Program Files/Git/bin/bash.exe\", \"-c\"]\n",
            "check:\n",
            "    @printf 'check-target=%s\\n' \"$CARGO_TARGET_DIR\"\n",
            "test:\n",
            "    @printf 'test-target=%s\\n' \"$CARGO_TARGET_DIR\"\n",
        ),
    )?;
    write_file(&repo, "base.txt", "base\n")?;
    ok(&repo, "git", &["add", "."])?;
    ok(&repo, "git", &["commit", "-m", "base"])?;
    let result = test(&root, &repo);
    fs::remove_dir_all(&root)?;
    result
}

fn submit_task(repo: &Path, id: &str) -> Result<PathBuf> {
    let file = format!("{id}.txt");
    ok(
        repo,
        WORKCTL,
        &[
            "add",
            id,
            "--segment",
            "workctl",
            "--title",
            id,
            "--scope",
            &file,
        ],
    )?;
    ok(repo, WORKCTL, &["claim", id, "--agent", "author"])?;
    let tree = repo.with_file_name(format!("wt-{}", id.to_lowercase()));
    write_file(&tree, &file, id)?;
    ok(&tree, "git", &["add", &file])?;
    ok(&tree, "git", &["commit", "-m", id])?;
    ok(
        repo,
        WORKCTL,
        &["finish", id, "--agent", "author", "--summary", "ready"],
    )?;
    Ok(tree)
}

fn extract_prefixed_line<'a>(stdout: &'a str, prefix: &str) -> Result<&'a str> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .with_context(|| format!("missing `{prefix}` line in stdout:\n{stdout}"))
}

fn exec_build_echo_target(dir: &Path, envs: &[(&str, Option<&OsStr>)]) -> Result<String> {
    #[cfg(windows)]
    let args = [
        "exec-build",
        "--",
        "C:/Program Files/Git/bin/bash.exe",
        "-c",
        "printf '%s\\n' \"$CARGO_TARGET_DIR\"",
    ];
    #[cfg(not(windows))]
    let args = [
        "exec-build",
        "--",
        "sh",
        "-c",
        "printf '%s\\n' \"$CARGO_TARGET_DIR\"",
    ];
    ok_with_env(dir, WORKCTL, &args, envs)
}

fn verify_audit_json(repo: &Path, task_id: &str) -> Result<Value> {
    let context = ok(repo, WORKCTL, &["context", task_id])?;
    let line = context
        .lines()
        .rev()
        .find(|line| line.contains(" integration_verified "))
        .with_context(|| format!("missing integration_verified event in:\n{context}"))?;
    let json_start = line
        .find('{')
        .with_context(|| format!("missing JSON payload in event line: {line}"))?;
    serde_json::from_str(&line[json_start..]).context("parse integration_verified payload")
}

fn assert_receipt_fields(payload: &Value, expected_target: &Path) -> Result<()> {
    ensure!(
        payload.get("cargo_target_dir").and_then(Value::as_str)
            == Some(expected_target.to_string_lossy().as_ref()),
        "unexpected cargo_target_dir in receipt: {payload}"
    );
    for key in [
        "integration_fence",
        "task_fence",
        "source_branch",
        "source_oid",
        "base_oid",
        "candidate_oid",
        "phase",
        "attempt",
        "expires_at",
        "detail",
    ] {
        ensure!(
            payload.get(key).is_some(),
            "existing receipt key `{key}` missing from {payload}"
        );
    }
    Ok(())
}

// @spec WCTL-INT-002, WCTL-BUILD-001, WCTL-BUILD-002
#[test]
fn integrate_verify_overrides_cross_checkout_cargo_target_dir_and_records_receipt() -> Result<()> {
    with_repo(|_root, repo| {
        let wt_a = submit_task(repo, "A")?;
        let wt_b = submit_task(repo, "B")?;
        ok(
            &wt_a,
            WORKCTL,
            &["integrate", "claim", "A", "--agent", "alice"],
        )?;
        ok(
            &wt_b,
            WORKCTL,
            &["integrate", "claim", "B", "--agent", "bob"],
        )?;

        let main_target = canonical_plain(repo)?.join("target");
        let expected_a = canonical_plain(&wt_a)?.join("target");
        let expected_b = canonical_plain(&wt_b)?.join("target");

        // Hostile ambient CARGO_TARGET_DIR pointing at main/target must be overridden in wt-a.
        let out_a = ok_with_env(
            &wt_a,
            WORKCTL,
            &[
                "integrate",
                "verify",
                "A",
                "--agent",
                "alice",
                "--fence",
                "1",
            ],
            &[
                ("CARGO_TARGET_DIR", Some(main_target.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        let check_a = extract_prefixed_line(&out_a, "check-target=")?;
        let test_a = extract_prefixed_line(&out_a, "test-target=")?;
        ensure!(
            Path::new(check_a) == expected_a && Path::new(test_a) == expected_a,
            "expected wt-a target {}, got check={check_a}, test={test_a}",
            expected_a.display()
        );
        ensure!(
            Path::new(check_a) != main_target,
            "wt-a must not reuse main/target"
        );
        assert_receipt_fields(&verify_audit_json(repo, "A")?, &expected_a)?;

        // Hostile ambient CARGO_TARGET_DIR pointing at wt-a/target must be overridden in wt-b.
        let out_b = ok_with_env(
            &wt_b,
            WORKCTL,
            &["integrate", "verify", "B", "--agent", "bob", "--fence", "1"],
            &[
                ("CARGO_TARGET_DIR", Some(expected_a.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        let check_b = extract_prefixed_line(&out_b, "check-target=")?;
        let test_b = extract_prefixed_line(&out_b, "test-target=")?;
        ensure!(
            Path::new(check_b) == expected_b && Path::new(test_b) == expected_b,
            "expected wt-b target {}, got check={check_b}, test={test_b}",
            expected_b.display()
        );
        ensure!(
            check_a != check_b,
            "two worktrees must never share target dirs"
        );

        // Repeated verification in wt-a resolves deterministically to the same target dir.
        let repeat_a = ok_with_env(
            &wt_a,
            WORKCTL,
            &[
                "integrate",
                "verify",
                "A",
                "--agent",
                "alice",
                "--fence",
                "1",
            ],
            &[
                ("CARGO_TARGET_DIR", None),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(
            extract_prefixed_line(&repeat_a, "check-target=")? == check_a,
            "repeated verification in wt-a did not reuse its deterministic target dir"
        );
        Ok(())
    })
}

// @spec WCTL-BUILD-001, WCTL-BUILD-002
#[test]
fn shared_target_root_keys_each_checkout_deterministically_across_verify_and_exec_build()
-> Result<()> {
    with_repo(|root, repo| {
        let shared = root.join("shared-targets");
        fs::create_dir(&shared)?;
        let canonical_shared = canonical_plain(&shared)?;

        let wt_a = submit_task(repo, "A")?;
        let wt_b = submit_task(repo, "B")?;
        ok(
            &wt_a,
            WORKCTL,
            &["integrate", "claim", "A", "--agent", "alice"],
        )?;
        ok(
            &wt_b,
            WORKCTL,
            &["integrate", "claim", "B", "--agent", "bob"],
        )?;

        let main_target = canonical_plain(repo)?.join("target");
        let shared_envs = [
            ("CARGO_TARGET_DIR", Some(main_target.as_os_str())),
            ("WORKCTL_CARGO_TARGET_ROOT", Some(shared.as_os_str())),
        ];

        let out_a = ok_with_env(
            &wt_a,
            WORKCTL,
            &[
                "integrate",
                "verify",
                "A",
                "--agent",
                "alice",
                "--fence",
                "1",
            ],
            &shared_envs,
        )?;
        let out_b = ok_with_env(
            &wt_b,
            WORKCTL,
            &["integrate", "verify", "B", "--agent", "bob", "--fence", "1"],
            &shared_envs,
        )?;
        let target_a = extract_prefixed_line(&out_a, "check-target=")?;
        let target_b = extract_prefixed_line(&out_b, "check-target=")?;
        ensure!(
            target_a != target_b,
            "shared root targets collided: {target_a}"
        );
        ensure!(
            Path::new(target_a).starts_with(&canonical_shared)
                && Path::new(target_b).starts_with(&canonical_shared),
            "targets must live under shared root {}: a={target_a}, b={target_b}",
            canonical_shared.display()
        );

        let exec_a = exec_build_echo_target(&wt_a, &shared_envs)?;
        ensure!(
            exec_a == target_a,
            "exec-build ({exec_a}) and integrate verify ({target_a}) diverged under shared root"
        );
        Ok(())
    })
}

// @spec WCTL-LOCK-001, WCTL-BUILD-001, WCTL-BUILD-002
#[test]
fn exec_build_isolates_foreign_cargo_target_dir_and_preserves_checkout_scoped_subdir() -> Result<()>
{
    with_repo(|_root, repo| {
        let wt_a = submit_task(repo, "A")?;
        let wt_b = submit_task(repo, "B")?;
        let main_target = canonical_plain(repo)?.join("target");
        let expected_a = canonical_plain(&wt_a)?.join("target");
        let expected_b = canonical_plain(&wt_b)?.join("target");

        // Unset ambient defaults cleanly to <checkout>/target.
        let default_a = exec_build_echo_target(
            &wt_a,
            &[
                ("CARGO_TARGET_DIR", None),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&default_a) == expected_a);

        // Ambient pointing at main/target is overridden.
        let from_main = exec_build_echo_target(
            &wt_a,
            &[
                ("CARGO_TARGET_DIR", Some(main_target.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&from_main) == expected_a);

        // Ambient pointing at another worktree's target is overridden.
        let from_other = exec_build_echo_target(
            &wt_a,
            &[
                ("CARGO_TARGET_DIR", Some(expected_b.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&from_other) == expected_a);

        // Relative escaping path is overridden.
        let escaping = exec_build_echo_target(
            &wt_a,
            &[
                ("CARGO_TARGET_DIR", Some(OsStr::new("../repo/target"))),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&escaping) == expected_a);

        // Checkout-scoped subdirectory inside <wt-a>/target is preserved for wt-a...
        let custom_a = expected_a.join("custom");
        let scoped_a = exec_build_echo_target(
            &wt_a,
            &[
                ("CARGO_TARGET_DIR", Some(custom_a.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&scoped_a) == custom_a);

        // ...but overridden when inherited by wt-b!
        let foreign_sub_b = exec_build_echo_target(
            &wt_b,
            &[
                ("CARGO_TARGET_DIR", Some(custom_a.as_os_str())),
                ("WORKCTL_CARGO_TARGET_ROOT", None),
            ],
        )?;
        ensure!(Path::new(&foreign_sub_b) == expected_b);

        Ok(())
    })
}
