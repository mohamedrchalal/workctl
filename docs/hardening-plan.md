# Hardening record

In December 2026, workctl was reviewed at `1606b4d` and `a89e9e9`, together with the setup and update work that followed. The question was whether workctl does what it says. This page lists every finding, what became of it and where to look, the decisions behind the fixes, and [what is still open](#still-open).

Every line was compared with the code at `b2e2f1e`. F14, F24 and what this page says about release builds and the hook were compared again at `eab2f4a`. IDs such as WCTL-INT-005 are in the [specification](intent/workctl/workctl-specs.md). `// @spec` comments with the same ID mark the code and its tests. `workctl spec-check` finds a comment whose ID does not exist, but not an ID without a comment. File names without a folder are in `crates/workctl/src`.

*Fixed* means that the fault is gone and that tests cover it. *Limit* means that workctl cannot prevent it, and that the README says so.

## Findings

| # | Severity | What was wrong | Now | Where |
| --- | --- | --- | --- | --- |
| F1 | High | A review never compared the candidate with the task's scope or the protected files. Only `verify-write` did. | Fixed. `integrate verify` and `integrate publish` compare them. `mark-done` cannot refuse what has landed, so it lists and records violations. Limit: after a fast-forward without a review, it cannot compare and only says so. See [merging by hand](#still-open). | WCTL-INT-005 to WCTL-INT-007, `integration_scope.rs`, `scope.rs` |
| F2 | High | `gc-worktrees --apply` deleted ignored files and nested worktrees that its report did not mention. | Fixed. Ignored files are listed and keep the checkout, unless you override it. Nested worktrees and repositories always keep it. | WCTL-GC-005, WCTL-GC-006, `gc/contents.rs` |
| F3 | High | Cleaning up a checkout with a Windows junction deleted a file behind it. | Fixed. A junction or folder link on Windows keeps the checkout, without an override. Limit: see [cleanup](#still-open). | WCTL-GC-006, `gc/contents.rs` |
| F4 | Medium | An interrupted update could leave no `workctl.exe` and no way back. | Fixed. The previous copy is only moved aside, and the next `update` command repairs an interruption. On Windows that can mean starting it from `workctl-previous.exe`. | WCTL-UPD-005, WCTL-UPD-006, `update/install.rs` |
| F5 | Medium | The ledger had no format number, so an old copy could write to a newer ledger. | Fixed from now on. Limit: some builds from before the first release do not look at it. They call themselves 0.1.0 or 0.2.0. `--to` and `--rollback` warn about other formats. | WCTL-VER-001 to WCTL-VER-003, WCTL-UPD-007, `db.rs` |
| F6 | Medium | `finish` accepted uncommitted work and submissions without a commit. | Fixed. It refuses both. The overrides are recorded. | WCTL-HAND-001, WCTL-HAND-002, `handoff.rs` |
| F7 | Medium | An expired claim could be finished although somebody else had claimed overlapping work. | Fixed. `finish` follows the same rule as `heartbeat`. | WCTL-HAND-003, WCTL-LEASE-005, `handoff.rs` |
| F8 | Medium | `gc-worktrees` recognized a checkout by its branch name and removed some that workctl had not made. | Fixed. It has to be at the place that the ledger recorded for the task. | WCTL-GC-004, `gc/ownership.rs` |
| F9 | Medium | Between `finish` and the review, overlapping work could be claimed without a hint. | Fixed as a warning. It blocks nothing. The dashboard's page does not show it yet, only its data. | WCTL-READY-004, `readiness.rs` |
| F10 | Medium | A reviewer was identified by a name and a number that everybody could read. Self-review was not recorded. Anybody could reopen a task under review. | Fixed with a review identity, a mark for self-reviews, and a guarded `reopen`. Limit: names are statements, so an agent under a new name counts as another agent. | WCTL-INT-008 to WCTL-INT-010, WCTL-HAND-004, WCTL-CFG-011, `integration_identity.rs` |
| F11 | Medium | Several copies of workctl could be mixed without notice. On Windows, the installer put its folder last on `PATH`. | Fixed in the installers: they put it first and name the other copies. They look only when they run. Limit: the one for Linux and macOS changes no profile if its folder is on `PATH` already, or for a shell that it does not know. It says which copy will run. | WCTL-SETUP-005, WCTL-SETUP-006, `scripts/install.sh`, `scripts/install.ps1` |
| F12 | Medium | The checksums of a release came from the same place as its binaries. | Signatures are checked and automatic updates need them. **It has no effect yet, because there is no key.** | WCTL-UPD-011, WCTL-UPD-012, `update/release.rs` |
| F13 | Low | Scopes accepted `..` and differed by letter case, so overlapping work could be claimed. | Fixed. `add` refuses such scopes, and overlap and protected files ignore letter case. | WCTL-SCOPE-004 to WCTL-SCOPE-006, `scope.rs` |
| F14 | Low | A first claim silently took over an existing `task/<id>` branch. | Fixed. `claim` lists the commits and refuses, unless it gets `--adopt-branch`. | WCTL-LEASE-007, `lease.rs`, `checkout.rs` |
| F15 | Low | A commit by an agent that lost its task could end up in the new owner's submission. | Limit. The hook refuses such a commit, but it is optional and can be skipped. The review sees which files changed, not who changed them. | WCTL-HOOK-001, WCTL-HOOK-002, `hook.rs` |
| F16 | Low | `finish` could wait almost five minutes for an automatic update. | Fixed. It ends within 30 seconds. | WCTL-UPD-008, `update/program.rs` |
| F17 | Low | `update --check` shared temporary files with a running update. | Fixed. The names contain the process ID. | WCTL-UPD-009, `update/install.rs` |
| F18 | Low | A damaged `update.json` blocked every update action without naming a way out. | Fixed. The message names the file and what to do. | WCTL-UPD-010, `update/install.rs` |
| F19 | Low | On macOS, the installer could create a `~/.bash_profile` that hid an existing `~/.profile`. | Fixed. It uses the file that the shell already reads. The test pretends to be on macOS. It has passed on Windows, on Linux and on a real macOS. | WCTL-SETUP-007, `scripts/install.sh` |
| F20 | Low | `init --create-repo` inside another repository used the outer one without a word. | Fixed. It refuses and names the outer one. | WCTL-SETUP-008, `setup.rs` |
| F21 | Low | Nothing installed `verify-write` as a hook, and `init` did not say so. | Fixed. `init --hook` installs it. Without it, `init` says that commits are not checked. | WCTL-HOOK-001 to WCTL-HOOK-003, `hook.rs`, `setup.rs` |
| F22 | Unproven | Ignored files in the checkout can influence the checks. | Limit. `verify` counts them, prints a note and records the number. It does not refuse them. | WCTL-INT-011, `integration_git.rs` |
| F23 | Unproven | A publication holds the ledger's write lock while Git works, so another agent's renewal could fail. | Reduced. Less happens under the lock, and other commands wait for up to 60 seconds. Limit: after that they fail with a message and can be repeated. | WCTL-INT-012, `db.rs`, `integration.rs` |
| F24 | Requirement | workctl has to be used to develop workctl. | Fixed. [AGENTS.md](../AGENTS.md) describes the routine. One command builds the target branch and replaces the coordinating copy, also while the old one runs. The tests also pass when they are started from a claimed task. CI runs the same checks and validates `workctl.toml`, for every pull request and every change to `main`. Limit: the tests of that command build a small stand-in, not workctl itself. | WCTL-SELF-001 to WCTL-SELF-003, `scripts/workctl`, `crates/workctl/examples/self_install.rs` |
| F25 | Docs | The README promised more than the code did. | Rewritten from the code, with the limits next to the promises. | [README](../README.md#what-you-can-rely-on) |

## Decisions

One rule is behind all of them: refuse first, and let somebody override with an option that is recorded together with what it let through. There is no override where the damage could not be undone or the refusal is the point.

1. **Scope at review.** The review compares the commits themselves, before it runs a check. Protected files have no override.
2. **Review identity.** A review has a secret identity like a claim. It keeps cooperating agents apart and is not a protection against an attacker.
3. **Self-review** is allowed and marked, because one person or agent may be all there is. `self_review = false` refuses it.
4. **Reopening** a task under review needs that review's identity, or force with a reason.
5. **Finishing** means that everything is committed and that there is a commit.
6. **An expired claim** may still finish if nobody has claimed overlapping work.
7. **Overlap with work in review** is a warning, not a blocker. Otherwise a slow review would stop everybody.
8. **An existing branch** that workctl did not record is never taken over silently.
9. **Cleanup** deletes only what it has shown, and looks again right before each removal.
10. **The ledger format** is a number. Commands that write upgrade the ledger. A copy refuses a higher number than its own.
11. **Updates** never delete the way back before the new copy is in place. What was going to be installed is written down first, so an interruption can be explained.
12. **Signatures** use a key that is not on GitHub. Without one, workctl says that it checks for damage only, and does not update by itself.
13. **Scopes** stay inside the repository. Letter case is ignored where a mistake would let two tasks collide, because one of the machines may ignore it too.
14. **The hook** checks task checkouts only and never replaces somebody else's hook. If `core.hooksPath` leads outside the clone's Git directory, `init --hook` writes nothing there and prints the line to add.
15. **Other copies** are named, not removed.
16. **Ignored files** at a review are counted, not refused.
17. **workctl works on itself** with a copy that was built from the target branch, never with the program that is being changed.

## Still open

Needs the owner:

- **There is no signing key.** `crates/workctl/release-key.pub` is empty. Until that changes, an update detects damage but not a forged release, and automatic updates are refused. [Releasing](releasing.md#the-signing-key) has the steps. The installers never check a signature, also with a key.
- **The first release has to be published.** The steps are under [Every release](releasing.md#every-release), and the [releases page](https://github.com/mohamedrchalal/workctl/releases) shows whether it has happened.
- **Look at CI before you rely on a platform.** It runs on Linux, macOS and Windows, and GitHub shows the state of the latest run. The first one compiled workctl on all three and then failed because of faults in the tests: 397 of 399 debug tests passed on Linux, 396 of 399 on macOS and 397 of 401 on Windows. It did not reach the release build. See the [portability plan](portability-test-plan.md#the-first-run-on-github). The release workflow is the only one that covers Linux on arm64 and Intel Macs.

Work that is left:

- The dashboard's page does not show the warnings about overlap with work in review.

Limits of the approach. They are not going away by themselves:

- **Commits** are checked only by a hook that is optional and that Git can skip. Git does not run it for a merge without conflicts either, so only the review notices what such a merge brought in. workctl never sees an edit or a push.
- **Merging by hand** goes around the review. `mark-done` can compare the submission with the scope and the protected files only if a merge commit on the target, or a review from before the merge, shows the target as it was. After a fast-forward without a review it lists nothing, says that it could not compare, and records `scope_check: "unknown"`. `git merge --no-ff` avoids that.
- **Identities** are not security. Anybody who can read the ledger can read them, and agent names are whatever the agents say.
- **Cleanup** cannot notice a program that writes into a checkout between the last inspection and the removal. On Linux and macOS, it recognizes mounted folders only if they are on another file system.
- **`finish`** has the same gap: a file that is written while it looks is not noticed. It notices that somebody moved the checkout only in some cases.
- **A scope such as `src`**, without a slash at the end, means a file of that name. `add` does not warn if it is a folder.
- **Old copies:** some builds from before the first release do not look at the number of the ledger format. They can open and change a ledger of this version. The version that they name, 0.1.0 or 0.2.0, does not tell which ones.
- **A publication of more than 60 seconds** makes other commands fail. They change nothing then and can be repeated.
