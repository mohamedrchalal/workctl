# Portability review and test plan

Reviewed: branch `milestone-2-portable-config` at `a9d7e99`, on 2026-12-21. The evidence below describes that commit unless a line says otherwise.

**Update, same day:** G1, G2 and G4 are fixed on this branch, with tests that failed before the fix. Steps 1, 2 and 3 are done on Windows. Their Linux and macOS runs are still open, as is everything else.

Steps 4 and 5 and the fixture part of step 6 are done on Windows too.

Results at `8a7dd4f` on Windows: 151 of 151 tests pass normally, behind a junction, under an 8.3 short name, in a Unicode temp folder and with `core.autocrlf=true`. `cargo test --release` passes 100 tests. It still leaves out the 52 in `config.rs` and `recovery.rs`, but now includes a claim-to-publication flow, a recovery flow and a check that the test switches are absent.

## Verdict

**Not ready for a portable release.** Three things blocked it at `a9d7e99`. The third still does:

1. Publishing can overwrite a local ignored file on a case-insensitive disk. Reproduced on Windows, in debug and release builds.
2. Unfinished work in a folder that Git cannot open is reported as clean, so another agent can claim the task. Reproduced on Windows.
3. workctl has never been compiled or run on Linux or macOS.

The code behind the three defects below (G1, G2, G4) and the launcher's file mode (G5) are the same on `main`, so this branch did not introduce them. They were reproduced on this branch only.

| Platform | Evidence today |
|---|---|
| Windows 11 x86_64 | 133 of 133 tests pass, plus the variations below |
| Linux | No workctl evidence. Only Git and file system behavior was probed, with Git 2.43 on Ubuntu 24.04 in WSL |
| macOS | None |

## Local evidence

Windows runs used Git 2.51.1, Rust 1.100, two build jobs, `--locked --offline`, and temporary repositories.

| Run | Stands in for | Result | Time |
|---|---|---|---|
| Baseline | | 133 passed | 115 s |
| Temp folder behind a junction | macOS, where `/var` links to `/private/var` | 133 passed | 110 s |
| Temp folder as an 8.3 short name | Windows accounts with long names, some CI machines | 133 passed | 103 s |
| Temp folder `té mp 日本` | Non-English user names | 128 passed, **5 failed** (G8, a test problem) | 103 s |
| Global `core.autocrlf=true` | Common Git for Windows setting, though most fixtures override it | 133 passed | 102 s |
| `cargo test --release` | The build users would get | 89 passed, **44 not compiled** (G6) | 110 s with build |

The junction run is only a stand-in. It does not prove anything about macOS.

Full claim-to-publication flows also passed on Windows with a Unicode and emoji path, `autocrlf=true`, `worktree.useRelativePaths=true`, `core.symlinks=false`, and a 238-character file path. The Unicode, `autocrlf` and 238-character flows passed with the release binary too.

## Known limitations and their tests

"Windows only" means that the test exists but has run on no other system.

| Limitation or platform behavior | Existing test | State |
|---|---|---|
| Local files are not overwritten by publication | `protects_checkout_through_hook_rejection_and_interrupted_publication` | Same spelling only. **Gap G1** |
| Unfinished work blocks an ordinary claim | `inspection_and_ordinary_claim_change_nothing`, `reopened_work_with_leftovers_and_a_merge_in_progress_also_need_recovery` | Readable folders only. **Gap G2** |
| Ignored files are not counted as unfinished work | None found | Documented, no test |
| Links and junctions are refused as checkouts | `an_unsafe_checkout_is_named_and_never_written` | Junctions on Windows; the symlink version has never run |
| A linked lease file is never followed | `a_linked_lease_file_is_never_followed` | Unix only, so **it has never run** |
| Executable bit decides what is a program on Unix | `relative_path_entries_are_never_searched` | The Unix part has never run; no case for a file without the bit |
| Windows program endings; `.cmd` through `cmd.exe` | `programs_come_from_path_or_an_explicit_place_in_the_checkout` | Windows only; special characters untested (G9) |
| `exec-build` runs the same programs as checks | `a_generic_repository_has_no_rust_steps_and_no_silent_ones` | It uses `lint.cmd` on Windows, which hides **gap G4** |
| Exclusive claim and transfer lock | `simultaneous_claims_on_overlapping_tasks_have_one_winner`, `concurrent_transfers_have_one_winner_and_every_change_survives` | Windows only |
| Lease replacement survives interruption | `an_interrupted_transfer_keeps_the_previous_owner_and_the_same_command_finishes_it`, `a_failed_commit_restores_the_previous_lease_file` | Windows only; a file held open is untested (G7) |
| Task IDs that differ only by case | `unsafe_and_ambiguous_task_ids_never_reach_the_filesystem` | Independent of the disk; Windows only |
| Protected files are matched case-sensitively | `the_configuration_file_is_protected_even_by_an_empty_list` | Exact spelling only (G10) |
| `\\?\` prefixes and drive letter case | Unit test in `build_target.rs` | Covered on Windows |
| Checkout-isolated Cargo target folder | `build_target_isolation.rs`, 3 tests | Windows only |
| File names that are not UTF-8 | None | Possible on Linux (G11) |
| One machine, no network drive | None | Documentation only (G12) |

## Gaps

### Must be closed before a release

**G1 (fixed). Publishing overwrites an ignored file whose name differs only by case.** Affects Windows, and probably macOS with its default disk format.

The target checkout held an ignored `secrets.local`. The candidate added `Secrets.local`. `integrate publish` exited 0 and the local content was gone. With identical spelling, publication was refused correctly.

Cause: `protect_untracked` (`integration_git.rs:219`) finds the file on disk, then asks `git ls-files --others` about the candidate's spelling. That lookup is case-sensitive, so it returns nothing. `git read-tree` then replaces the file. Plain Git shows the same thing:

```sh
git init -q -b main && echo '*.local' > .gitignore && git add . && git commit -qm base
echo mine > secrets.local
git --literal-pathspecs ls-files --others -- Secrets.local   # prints nothing
git ls-files --others -- ':(icase)Secrets.local'             # prints secrets.local
```

macOS also treats differently composed accents as one name, so it needs its own test. A fix based only on `icase` would miss that, so the fix compares with the names in the folder itself and refuses when it finds no clear match. The accent case is in the test, but it only takes effect on macOS.

**G2 (fixed). A folder that Git cannot open counts as clean.** `git status` prints a warning and exits 0, and `status_output` (`checkout.rs:780`) reads only the exit status.

- Windows: with an untracked file at 356 characters and `core.longpaths` unset, `recover` reported `clean` with no changes. A second agent's ordinary `claim` then succeeded. The file was still there, but nobody was told about it.
- Linux: Git behaves the same way for a folder without read permission. workctl itself was not run there.
- `gc-worktrees` listed such a checkout as eligible. `--apply` then failed in `git worktree remove`, and the file survived.

The fix treats any message from Git during an inspection as an incomplete answer and refuses. On Windows, `git config core.longpaths true` made the hidden file visible again.

**G3. Linux and macOS are untested.** All `cfg(unix)` code is uncompiled. This machine has no Linux or macOS Rust target. WSL now has Rust 1.100 but still no C compiler, so Linux cannot be tested until one is installed. macOS needs another machine.

### Should be closed before a release

**G4 (fixed). `exec-build -- npm …` cannot work on Windows.** `exec-build -- lint` failed with `program not found` while `exec-build -- lint.cmd` worked. A configured check finds the same tool by its bare name. `exec-build` starts the name directly (`git.rs`, `spawn_inherited_with_env`) and does not use the lookup in `checks.rs`.

**G5 (fixed, not yet run on Unix). The Unix launcher is not executable.** `scripts/workctl` is stored with mode `100644`. A file with that mode, checked out on Linux, gave `Permission denied`, exit 126. No test covers either launcher, and the README does not mention them.

**G6 (reduced). The release build has little test coverage.** `tests/config.rs` and `tests/recovery.rs` need debug fault points, so `--release` drops 44 tests and still reports success. The release binary does not contain the fixture variable names, as intended.

**G7 (tested). Recovery while another program holds the lease file open.** On Windows, `recover --resume` stopped with `Access is denied`. The owner stayed the same, the work survived, and the same command succeeded once the file was closed. This is safe, but untested. A `heartbeat` was unaffected.

**G13. Minimum versions are unproven.** `rust-version` is 1.89, but only 1.100 has been used. The README gives no minimum Git version. Git 2.43 and 2.51 have been observed, but only 2.51 with workctl. From Git's release notes as I remember them, `worktree list -z` needs 2.36; check this before documenting it.

### Can follow later

- **G8 (fixed). Five tests fail when the temp path is not ASCII.** `cmd.exe` writes the fixture's log in code page 437, and `logged()` treats unreadable UTF-8 as an empty log. The fault is in the fixture: the same kind of path passed the full product flow.
- **G9. Special characters in `.cmd` arguments.** Spaces, `%`, `%USERNAME%`, `&`, `^` and quotes were passed safely and not expanded. A line break was refused. No test keeps this true.
- **G10. Case variants of protected files.** `verify-write` accepted a staged `Package.json` while `package.json` was protected. On Windows it took a hand-written index entry, and verification then refused the checkout. On Linux, an ordinary new file would be enough, and case-insensitive collaborators would receive both. Decide whether protection should ignore case.
- **G11. Paths that are not UTF-8 on Linux.** From reading the code, `git worktree list` output must be UTF-8, so one such worktree would stop commands for the whole repository. Refusing is safe; the message needs checking.
- **G12. One repository used from both Windows and WSL.** Worktree paths and locks differ between the two. Untested; I suggest documenting it as unsupported.

## Test plan

All steps use the CPU only. Steps 1 to 6 need no download.

| # | Priority | Test to add or run | Closes | Where | Passes when |
|---|---|---|---|---|---|
| 1 | P0, done on Windows | Integration test: ignored `secrets.local` in the target, candidate adds `Secrets.local`. Repeat for a folder name and for recovery of an interrupted publication | G1 | Windows now; macOS and Linux later | Publication is refused and the bytes are unchanged. On a case-sensitive disk both files exist |
| 2 | P0, done on Windows | Integration test: untracked file beyond the path limit (Windows) or in a mode `000` folder (Unix, not as root), then `recover`, `claim` and `gc-worktrees` | G2 | Windows now; Unix later | `recover` says that the checkout cannot be read, and `claim` and `gc-worktrees` refuse |
| 3 | P1, done on Windows | `exec-build` with a bare `.cmd` tool name, and its exit code (exit 7 was passed through by hand) | G4 | Windows now | Same program as a check would find |
| 4 | P1, done on Windows | Release smoke test without fault points: claim, commit, finish, trust, verify, publish, recover inspection | G6 | Windows now, then all | Passes with `cargo test --release` |
| 5 | P1, done on Windows | `recover --resume` while the lease file is held open without delete sharing | G7 | Windows now | Fails without a change of owner; the repeat succeeds |
| 6 | P2, fixture done; the other tests are open | Fix the log fixture, then add tests for `.cmd` arguments and protected names in another case | G8, G9, G10 | Windows now | The suite passes with a Unicode temp folder |
| 7 | P0 | Compile, clippy, full tests, recovery demo and release smoke test on Linux | G3 | WSL or a Linux machine | 0 failures, and `a_linked_lease_file_is_never_followed` is listed as run |
| 8 | P0 | The same on macOS, plus step 1 with composed and decomposed accents | G1, G3 | A Mac or a hosted runner | 0 failures |
| 9 | P1 | Launcher test through a fresh clone: arguments with spaces, exit code, missing binary | G5 | All | The launcher starts without `chmod` |
| 10 | P1 | Full tests with Rust 1.89 and with the oldest Git to be supported | G13 | Linux is enough at first | 0 failures, and the README states both versions |
| 11 | P2 | Unix only: check program without the executable bit, check ended by a signal, worktree path that is not UTF-8 | G11 | Linux | Clear refusal, no ownership change |

Steps 1, 2 and 3 came first because each reproduced a defect.

### Commands for each platform

```sh
cargo fmt --check
cargo clippy --locked --all-targets -j 2 -- -D warnings
cargo test --locked --no-fail-fast -j 2
cargo test --locked --release --no-fail-fast -j 2
cargo run --locked --example recovery_demo
```

Repeat the debug tests once with the temp folder behind a link (`TMPDIR` on Unix, `TMP` and `TEMP` on Windows) and once in a Unicode folder. Count the tests as well as the failures, because G6 shows that missing tests still report success.

### Release gate

- Steps 1 to 5 and 7 to 10 pass at one commit on every platform that the release claims to support.
- A platform without that evidence is described as untested.
- G12 is stated in the README limits.

## Decisions for the owner

1. Which platforms the first release claims. Windows alone removes steps 7 and 8, but not 1 or 2.
2. How to get Linux and macOS runs. Linux needs Rust and a C compiler in WSL, or a hosted runner. macOS needs a Mac or a hosted runner.
3. Whether protected file names should ignore case (G10).
