# Portability review and test plan

This page says what has run where, which gaps the first review found, and what has to run before a release may claim a platform.

## Verdict

**Tested on three systems, new on two.** A release has programs for five. On macOS, the debug and release tests pass on Apple silicon, in [a later run on GitHub](https://github.com/mohamedrchalal/workctl/actions/runs/52458640269) at `9e7f787`. For Linux on arm64 and for Intel Macs there is no run from before 0.2.0. The workflow that builds a release is the first to compile and test workctl there. Its run for a version tag has the results, and nobody has tried those two by hand.

The tests are scheduled on Linux, macOS and Windows for every pull request and every change to `main`. Sometimes GitHub has no Mac free, and then those on macOS do not run. GitHub shows the state of the latest run. This page does not follow it.

| Platform | Evidence at `86bc171`, on 2026-12-29 |
|---|---|
| Windows 11 x86_64, Git 2.51.1 | Debug build: 401 of 401 tests pass. Release build: 284 of 284. Formatting, clippy, `spec-check`, `config --check` and the recovery demo pass |
| The same with Git 2.56.1 and the temp folder under an 8.3 short name, as on GitHub | Debug build: 401 of 401. Release build: 284 of 284 |
| Linux x86_64, Git 2.39.5: Debian 12 in a local container, as a normal user | Debug build: 399 of 399 tests pass. Release build: 283 of 283 |
| The same with Git 2.56.1 | Debug build: 399 of 399. Release build: 283 of 283. Formatting, clippy, `spec-check`, `config --check` and the recovery demo pass, in a checkout like the one on GitHub: one commit, no local branch and no Git identity |
| The same with the temp folder behind a link, as on macOS, once with each Git | Debug build: 399 of 399. Release build: 283 of 283 |
| Ubuntu 24.04 x86_64, macOS 15 on Apple silicon and Windows Server 2025 x86_64, all on GitHub | At `9e7f787`: debug and release tests pass on all three. The [first run](#the-first-run-on-github), at `5d8068f`, failed |
| Linux on arm64, macOS on Intel | None at that commit |

All used Rust 1.100. `86bc171` is the last commit that changed code, tests or the workflow. Only documents changed after it, up to the commit that brought this table. A commit with other code has this evidence only if somebody runs the [commands](#commands-for-each-platform) again.

### The first run on GitHub

On 2026-12-29, CI ran for the first time, for a pull request at `5d8068f`. All three systems had Git 2.56.1 and Rust 1.100. workctl compiled on all of them, and formatting and clippy passed. Then tests of the debug build failed, so the steps after them did not run: the tests of the release build, `spec-check`, `config --check` and the recovery demo.

| System | Passed | Failed |
|---|---|---|
| Ubuntu 24.04, x86_64 | 397 | 2 |
| macOS 15, Apple silicon | 396 | 3 |
| Windows Server 2025, x86_64 | 397 | 4 |

Every failure was a fault in a test, not in workctl:

- Git 2.56.1 has other words than 2.51.1 for a `.git` file that leads nowhere. Two tests knew only the old ones. They failed on all three systems.
- The temp folder has two names there. On Windows, `%TEMP%` is an 8.3 short name. On macOS, `/var` is a link to `/private/var`. Git answers with the resolved name, and three tests expected the other one: two failed on Windows, one on macOS.

Each of these failures also appeared on the machine or in the container above once it had the same conditions, and `86bc171` ended them. Since then, a check that fails no longer keeps the later ones from running.

### Tests of simultaneous commands

Several agents that claim at the same moment were tested separately, at `58f899c`. `simultaneous_claims_on_overlapping_tasks_have_one_winner` passed 2000 of 2000 times in the container, started 24 at a time, and 240 of 240 times on Windows, 4 at a time. Before the fix, at `7425660`, 28 of 1600 runs in the container failed. Both Linux suites and 1000 more repetitions also passed while the container was busy with other work.

Commands that create the ledger of a new clone at the same moment were measured at `0bb6c13`, 16 at a time, with the commit before the fix, `c2eb829`, for comparison. A round counts as failed if one `init` or `add` failed. The mix has four each of `init`, `add`, `ready` and `summary`.

| System | Commands | Rounds with a failure before | Rounds with a failure now |
|---|---|---|---|
| Linux container | `init` | 13 of 7400 | 0 of 7900 |
| Linux container | Mix | 83 of 1600 | 0 of 3400 |
| Windows | `init` | 0 of 610 | 0 of 610 |
| Windows | Mix | 10 of 340 | 0 of 340 |

Before, `ready` and `summary` also often answered `no such table: tasks` in the mix. That never happened again. In the container, `init` was also killed at a random moment, 3100 times. The next `init` completed the ledger every time.

Until `c76f74d`, two tests in `tests/hook.rs` failed in a release build. They set the test clock with `WORKCTL_FIXTURE_NOW` to let a lease expire, and a release build ignores that variable on purpose. Now they change the time in their own ledger, and both run completely in either build.

A release build runs fewer tests, because many need the clock or the fault points. `claim_checks.rs`, `config.rs`, `handoff.rs` and `recovery.rs` are left out completely, and most of `update.rs` (G6).

## The first review

Branch `milestone-2-portable-config` at `a9d7e99`, on 2026-12-21, on Windows only. Three things blocked a release then. G1 and G2 are fixed. The third was that workctl had run on no other system.

Later, at `8a7dd4f` on Windows, 151 of 151 tests passed normally, behind a junction, under an 8.3 short name, in a Unicode temp folder and with `core.autocrlf=true`. Since then, only the short name and a temp folder behind a link have been repeated, as the table above says.

The runs below are from `a9d7e99`. They used Git 2.51.1, Rust 1.100, two build jobs, `--locked --offline`, and temporary repositories.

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

"Both" means that the test has passed on Windows and in the Linux container. In the first run on GitHub, all of them that exist on macOS passed there too, in a debug build.

| Limitation or platform behavior | Existing test | State |
|---|---|---|
| Local files are not overwritten by publication, also under another spelling | `protects_checkout_through_hook_rejection_and_interrupted_publication`, `publication_never_replaces_an_ignored_file_under_any_spelling` | Both. Whether spellings collide depends on the disk, and the accents of G1 collide only on macOS |
| Unfinished work blocks an ordinary claim | `inspection_and_ordinary_claim_change_nothing`, `reopened_work_with_leftovers_and_a_merge_in_progress_also_need_recovery` | Both |
| Ignored files are not counted as unfinished work | None found | Documented, no test |
| Links and junctions are refused as checkouts | `an_unsafe_checkout_is_named_and_never_written` | Both: junctions on Windows, symbolic links on Linux |
| A linked lease file is never followed | `a_linked_lease_file_is_never_followed` | Unix only; passed on Linux |
| Executable bit decides what is a program on Unix | `relative_path_entries_are_never_searched` | Both; no case for a file without the bit |
| Windows program endings; `.cmd` through `cmd.exe` | `programs_come_from_path_or_an_explicit_place_in_the_checkout` | Windows; special characters untested (G9) |
| `exec-build` runs the same programs as checks | `a_generic_repository_has_no_rust_steps_and_no_silent_ones` | Both |
| Exclusive claim and transfer lock | `simultaneous_claims_on_overlapping_tasks_have_one_winner`, `concurrent_transfers_have_one_winner_and_every_change_survives` | Both |
| A claim is not disturbed by a checkout that another one is creating, and that checkout is not called damaged | `a_checkout_whose_head_names_no_commit_stops_nobody_else`, `a_checkout_that_a_claim_is_still_writing_is_not_called_damaged`, `only_the_claim_that_creates_a_checkout_hides_what_is_in_it`, `a_lock_that_disappears_while_git_looks_stops_nobody` | Both |
| Commands that create the ledger at the same moment wait for each other, and one that failed or was killed blocks nobody | `a_ledger_that_somebody_is_creating_is_waited_for_by_every_command_that_writes`, `a_ledger_whose_creation_failed_counts_as_none_until_the_next_command_creates_it`, `a_creation_that_was_killed_is_explained_to_readers_and_repaired_by_init` | Both |
| Lease replacement survives interruption | `an_interrupted_transfer_keeps_the_previous_owner_and_the_same_command_finishes_it`, `a_failed_commit_restores_the_previous_lease_file` | Both |
| A lease file that another program holds open | `a_lease_file_held_open_stops_a_new_owner_until_it_is_closed` | Windows only, where it matters |
| Task IDs that differ only by case | `unsafe_and_ambiguous_task_ids_never_reach_the_filesystem` | Both |
| Protected files are matched without letter case | `write_checks_ignore_letter_case_for_protected_files_only` | Both |
| Cleanup stops at links that lead away | Unit tests in `gc/contents.rs`, `gc_worktrees.rs` | Junctions on Windows, mounted file systems on Linux. A folder mounted from the same file system is not recognized |
| Installers and `PATH` | `installers.rs` | Both, in a temporary home directory. The rules for macOS are tested with a pretended system everywhere, also on macOS |
| `\\?\` prefixes and drive letter case | Unit test in `build_target.rs` | Windows only |
| Checkout-isolated Cargo target folder | `build_target_isolation.rs`, 3 tests | Both |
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

macOS also treats differently composed accents as one name, so it needs its own test. A fix based only on `icase` would miss that, so the fix compares with the names in the folder itself and refuses when it finds no clear match. The accent case is in the test, but it only takes effect on macOS. The test passed there in the first run on GitHub. Its output does not show which names the disk took for the same.

**G2 (fixed). A folder that Git cannot open counts as clean.** `git status` prints a warning and exits 0, and `status_output` (`checkout.rs:780`) reads only the exit status.

- Windows: with an untracked file at 356 characters and `core.longpaths` unset, `recover` reported `clean` with no changes. A second agent's ordinary `claim` then succeeded. The file was still there, but nobody was told about it.
- Linux: Git behaves the same way for a folder without read permission. workctl itself was not run there.
- `gc-worktrees` listed such a checkout as eligible. `--apply` then failed in `git worktree remove`, and the file survived.

The fix treats any message from Git during an inspection as an incomplete answer and refuses. On Windows, `git config core.longpaths true` made the hidden file visible again.

**G3 (reduced). Other systems.** At the first review, no `cfg(unix)` code had ever been compiled. It has now been compiled and tested on Linux and, as a debug build, on macOS. No Rust code is for macOS alone, and a release build differs from a debug build only in the switches for tests and in the usual settings of the compiler. So reading the code gives no reason to expect other results on macOS, but nothing on this page proves it.

### Should be closed before a release

**G4 (fixed). `exec-build -- npm …` cannot work on Windows.** `exec-build -- lint` failed with `program not found` while `exec-build -- lint.cmd` worked. A configured check finds the same tool by its bare name. `exec-build` starts the name directly (`git.rs`, `spawn_inherited_with_env`) and does not use the lookup in `checks.rs`.

**G5 (fixed). The Unix launcher was not executable.** `scripts/workctl` was stored with mode `100644`. A file with that mode, checked out on Linux, gave `Permission denied`, exit 126. Git now has it as `100755`. `tests/own_repository.rs` starts it with arguments that contain spaces, without an installed copy, from outside a repository, and in a checkout that Git cannot read. On Windows it does the same with `scripts/workctl.cmd` as well. On Linux it uses the script as Git checked it out, so a wrong mode would fail.

**G6 (reduced). The release build has little test coverage.** Tests that need the clock or the fault points are not compiled with `--release`, and the rest still reports success. At `86bc171` on Linux, 283 tests run instead of 399, and all pass. A flow from claim to publication, a recovery and a check that the test switches are absent run in the release build.

**G7 (tested). Recovery while another program holds the lease file open.** On Windows, `recover --resume` stopped with `Access is denied`. The owner stayed the same, the work survived, and the same command succeeded once the file was closed. This is safe, and has a test now. A `heartbeat` was unaffected.

**G13 (documented, not tested). Minimum versions.** The README asks for Git 2.36, because `git worktree list --porcelain -z` came with it, according to Git's release notes. workctl has been run with 2.39.5, 2.51.1 and 2.56.1, not with 2.36 itself. `rust-version` is 1.89, but only 1.100 has been used.

### Can follow later

- **G8 (fixed). Five tests fail when the temp path is not ASCII.** `cmd.exe` writes the fixture's log in code page 437, and `logged()` treats unreadable UTF-8 as an empty log. The fault is in the fixture: the same kind of path passed the full product flow.
- **G9. Special characters in `.cmd` arguments.** Spaces, `%`, `%USERNAME%`, `&`, `^` and quotes were passed safely and not expanded. A line break was refused. No test keeps this true.
- **G10 (fixed). Case variants of protected files.** `verify-write` accepted a staged `Package.json` while `package.json` was protected. Protected files and the overlap of two tasks now ignore letter case (WCTL-SCOPE-005).
- **G11. Paths that are not UTF-8 on Linux.** From reading the code, `git worktree list` output must be UTF-8, so one such worktree would stop commands for the whole repository. Refusing is safe; the message needs checking.
- **G12 (documented). One repository used from both Windows and WSL.** Worktree paths and locks differ between the two. The README says that it has not been tested.

## Test plan

"Done" means that it ran on the systems named, at `86bc171`.

| # | Priority | Test to add or run | Closes | Where | Passes when |
|---|---|---|---|---|---|
| 1 | P0, done on Windows and Linux | Integration test: ignored `secrets.local` in the target, candidate adds `Secrets.local`. Repeat for a folder name and for recovery of an interrupted publication | G1 | Passed on macOS in a debug build | Publication is refused and the bytes are unchanged. On a case-sensitive disk both files exist |
| 2 | P0, done on Windows and Linux | Integration test: untracked file beyond the path limit (Windows) or in a mode `000` folder (Unix, not as root), then `recover`, `claim` and `gc-worktrees` | G2 | Passed on macOS in a debug build | `recover` says that the checkout cannot be read, and `claim` and `gc-worktrees` refuse |
| 3 | P1, done on Windows | `exec-build` with a bare `.cmd` tool name, and its exit code (exit 7 was passed through by hand) | G4 | Windows | Same program as a check would find |
| 4 | P1, done on Windows and Linux | Release smoke test without fault points: claim, commit, finish, trust, verify, publish, recover inspection | G6 | Passed on macOS in a debug build | `tests/release_smoke.rs` passes with `cargo test --release` |
| 5 | P1, done on Windows | `recover --resume` while the lease file is held open without delete sharing | G7 | Windows | Fails without a change of owner; the repeat succeeds |
| 6 | P2, open for `.cmd` arguments | Add tests for special characters in `.cmd` arguments. The log fixture and the protected names in another case are done | G8, G9, G10 | Windows | The suite passes with a Unicode temp folder |
| 7 | P0, done in a local container, debug tests also on GitHub | Compile, clippy, full tests, recovery demo and release tests on Linux | G3 | The first run on GitHub reached only the debug tests | 0 failures, and `a_linked_lease_file_is_never_followed` is listed as run |
| 8 | P0, begun | The same on macOS, plus step 1 with composed and decomposed accents | G1, G3 | CI. In its first run, compiling, clippy and step 1 passed | 0 failures |
| 9 | P1, done on Windows and Linux | Launcher test: arguments with spaces, exit code, missing binary, unreadable checkout | G5 | CI for macOS, where only the unreadable checkout failed at first | `tests/own_repository.rs` passes. On Unix it starts the launcher without `chmod` |
| 10 | P1 | Full tests with Rust 1.89 and with the oldest Git to be supported | G13 | Linux is enough at first | 0 failures, and the README states both versions |
| 11 | P2 | Unix only: check program without the executable bit, check ended by a signal, worktree path that is not UTF-8 | G11 | Linux | Clear refusal, no ownership change |

Steps 1, 2 and 3 came first because each reproduced a defect.

### Commands for each platform

```sh
cargo fmt --check
cargo clippy --locked --all-targets -j 2 -- -D warnings
cargo test --locked --no-fail-fast -j 2
cargo test --locked --release --no-fail-fast -j 2
cargo run --locked -- spec-check
cargo run --locked --example recovery_demo
```

Repeat the debug tests once with the temp folder behind a link (`TMPDIR` on Unix, `TMP` and `TEMP` on Windows) and once in a Unicode folder. Count the tests as well as the failures, because G6 shows that missing tests still report success.

### Release gate

- Steps 1 to 5 and 7 to 10 pass at one commit on every platform that the release claims to support.
- A platform without that evidence is described as untested.

## Decisions for the owner

1. Which platforms the first release claims. Windows alone removes steps 7 and 8, but not 1 or 2.
2. Whether Linux on arm64 and Intel Macs need tests before a release. CI covers neither. The release workflow would build for both and try the result.
