# Hardening plan

Closes every finding of the architecture review of `1606b4d` and `a89e9e9` plus the setup and update work, and makes workctl usable on its own repository. The findings are in the first table, the decisions that every task follows are in the second section, and the tasks are in the last.

## Findings

| # | Severity | Finding | Task |
| --- | --- | --- | --- |
| F1 | High | Review and publication never compare a candidate with the task's scope or the protected files. Only `verify-write` does. | HARD-REVIEW |
| F2 | High | `gc-worktrees --apply` deletes ignored files (such as `.env`) and nested worktrees that the report does not mention. | HARD-GC |
| F3 | High | Collecting a checkout that contained a Windows junction deleted a file behind it. | HARD-GC |
| F4 | Medium | The updater deletes the rollback copy before the swap is safe. An interruption on Windows leaves no `workctl.exe`, and the documented rollback then fails. | HARD-UPDATE |
| F5 | Medium | A ledger has no format number, so an older binary can write to a newer ledger. Rollback and `--to` do not mention it. | HARD-LEDGER, HARD-UPDATE |
| F6 | Medium | `finish` accepts uncommitted work and submissions without a commit. `mark-done` then unblocks dependents although nothing landed. | HARD-LEDGER |
| F7 | Medium | An expired claim can finish and be published although another agent claimed overlapping work since. | HARD-LEDGER |
| F8 | Medium | `gc-worktrees` identifies a checkout by branch name and removes worktrees that workctl did not make. | HARD-GC |
| F9 | Medium | Between `finish` and the review claim, overlapping work can be claimed without any hint. | HARD-CLAIM |
| F10 | Medium | A reviewer is identified by a name and a number that `integrate status` prints. Self-review is not recorded. Anyone can reopen a task under review. | HARD-REVIEW, HARD-LEDGER |
| F11 | Medium | Installed, Cargo and repository copies can be mixed without notice. On Windows the installer puts its directory last on `PATH`. | HARD-SETUP |
| F12 | Medium | A release's checksums come from the same place as its binaries, and automatic updates rely on them. | HARD-UPDATE |
| F13 | Low | Scopes keep `..` and compare letter case, so overlapping work can be claimed. Protected files are matched by exact case (G10). | HARD-SCOPE |
| F14 | Low | A first claim silently adopts an existing `task/<id>` branch with unrelated commits. | HARD-CLAIM |
| F15 | Low | A commit made with plain Git by an agent that lost the task can end up in the new owner's submission. | HARD-SETUP (hook), HARD-DOCS |
| F16 | Low | `finish` can wait almost five minutes for an automatic update. | HARD-UPDATE |
| F17 | Low | `update --check` shares temporary file names with a running update. | HARD-UPDATE |
| F18 | Low | A damaged `update.json` blocks every update action and the message names no way out. | HARD-UPDATE |
| F19 | Low | On macOS the installer can create `~/.bash_profile`, which hides an existing `~/.profile`. | HARD-SETUP |
| F20 | Low | `init --create-repo` inside another repository uses the outer one without saying so. The comment about hooks in `first_commit` is wrong. | HARD-SETUP |
| F21 | Low | Nothing installs `verify-write` as a hook, and `init` does not say so. | HARD-SETUP |
| F22 | Unproven | Ignored files in the candidate checkout can influence the checks. | HARD-REVIEW |
| F23 | Unproven | Publication holds the ledger's write lock while Git works, which could make another agent's renewal fail. | HARD-REVIEW |
| F24 | Requirement | workctl must be used to develop workctl. | HARD-SELF |
| F25 | Docs | The README promises more than the code does about scope, ignored files and overlap. | HARD-DOCS |

## Decisions

Refuse first, and let someone override with a flag that is recorded in the event history. Everything an override lets through is listed by name in the event payload.

1. **Scope at review (F1).** `integrate verify` compares pinned base and candidate before it runs any check, and `integrate publish` compares again. Paths are literal, NUL-separated and without rename detection, so both sides of a rename count. Protected files are those in force at the pinned base, plus `workctl.toml`. A protected file without `--hotspot` on the task is refused, with no override. A path outside the scope is refused unless `verify` got `--allow-out-of-scope "<reason>"`. The reason and the paths are stored with the review, and `publish` accepts exactly those paths. `mark-done` cannot refuse what already landed, so it reports violations and records them.
2. **Review identity (F10).** `integrate claim` prints a review identity once, `r<fence>-<128 random bits in hex>`, like a claim identity. `heartbeat`, `release`, `verify` and `publish` need it through `--review` or `WORKCTL_REVIEW`. `--fence` becomes optional and must match if given. Reviews that were open before the upgrade have no identity: they can be released with `--fence` or left to expire.
3. **Self-review (F10).** A review by an agent who held the task is recorded as `self_review` in the events and shown by `integrate status`. New setting `self_review = false` refuses it. The default is `true`, because one person or agent may be all there is.
4. **Reopen (F10).** `reopen` of a task with a live review needs that review's identity, or `--force` with a non-empty `--reason`.
5. **Finish (F6).** `finish` refuses a checkout with staged, unstaged or untracked changes and lists them. `--allow-dirty` overrides. It refuses a submission whose commit is already in the target branch. `--allow-empty` overrides, for tasks that need no commit. A missing checkout has nothing uncommitted. One that cannot be read is refused. The lease files never count.
6. **Expired finish (F7).** `finish` applies the rule that `heartbeat` uses: an expired claim may finish only if nothing blocks it now. The message says what blocks it and names `recover`.
7. **Overlap with work in review (F9).** Not a blocker. `claim`, `ready`, `explain`, `summary` and `doctor` show a warning that names the task in review and the overlapping paths. JSON output gets a `warnings` list.
8. **Existing branch (F14).** If the ledger has never recorded the task's branch and it has commits that the target branch lacks, `claim` refuses and lists them. `--adopt-branch` overrides and is recorded. A first claim that was interrupted can still be repeated.
9. **Cleanup (F2, F3, F8).** A checkout is eligible only if its path is the recorded one. Ignored files make it ineligible, except lease files and those matching the new setting `disposable_files`, whose default is `target/**` in the `rust` profile and empty in `generic`. `--include-ignored` overrides for ignored files, and the dry run lists them. Three things are never collected and have no override: a checkout that contains another worktree or repository, one that contains a junction or a directory link on Windows, and one that cannot be read completely. The walk never follows links. The same inspection runs again immediately before each removal, under the lease lock.
10. **Ledger format (F5).** `PRAGMA user_version` holds the format, starting at 1. Commands that write set it. Every command, reading or writing, refuses a ledger with a higher number, naming both numbers and `workctl update`. 0 means a ledger from before this change and is migrated as today. `workctl --version` stays one line; `workctl version --json` prints `version` and `ledger_format`.
11. **Updater (F4, F5, F16, F17, F18).** The previous copy is only moved aside and comes back if anything fails. Every update action first repairs an interrupted swap, also when started from `workctl-previous`. `--to` and `--rollback` say so when the other binary has a different ledger format or does not report one. Automatic updates have one overall limit of 30 seconds including child processes. Temporary names are unique to a process. A damaged `update.json` is reported with the exact file and what to do.
12. **Signatures (F12).** Releases can be signed with a minisign key that is kept off GitHub. The public key is compiled in from a file in the repository, which is empty until the owner creates a key. With a key, `update` refuses a release whose `SHA256SUMS` has no valid signature. Without one, `update` works as today and says that it checks integrity only, and `--auto on` is refused. Test keys exist only in debug builds.
13. **Scopes (F13).** `add` refuses scopes that are absolute, contain `..`, name a drive or `.git`. Overlap between tasks and protected files ignore letter case, because one of the machines may. `verify-write` still needs the exact spelling to be in scope. `..` in tasks added earlier is resolved for overlap.
14. **Hook (F15, F21).** `init --hook` installs a `pre-commit` hook that runs `verify-write --hook`. It respects `core.hooksPath` and never replaces a hook it did not write: it prints the line to add. In hook mode, checkouts that are not a task's checkout pass, so other work in the clone goes on. Without `--hook`, `init` says that commits are not checked and how to change that.
15. **Copies (F11).** The installers name any other `workctl` found on `PATH` and which one will run. The Windows installer puts its directory first in the user `PATH`.
16. **Checks and ignored files (F22).** `verify` records how many ignored paths, apart from disposable ones, were present and prints a note. The README says that checks see them.
17. **Self-hosting (F24).** One command builds the target branch and installs that copy into `<git common dir>/bin`, also while the old copy runs. Tests pass when started from inside a claimed task, a Git hook or `integrate verify`: they remove every `WORKCTL_*` and `GIT_*` variable that they do not set. CI validates `workctl.toml`.

## Tasks

`HARD-SEAMS` comes first and alone: it writes the specification for all of this, moves each command's arguments next to its code, accepts the new flags and settings without enforcing them yet, and prepares the tests. After it, the next seven change separate files and run at the same time. `HARD-SELF` and `HARD-DOCS` follow.

| Task | Owns |
| --- | --- |
| HARD-SEAMS | everything |
| HARD-REVIEW | `integration*.rs`, `tests/integrators.rs`, `tests/config.rs`, `tests/release_smoke.rs`, `tests/build_target_isolation.rs`, new `tests/review_*.rs` |
| HARD-LEDGER | `db.rs`, `handoff*.rs`, `tests/recovery.rs`, `tests/timeline.rs`, new `tests/handoff.rs`, `tests/ledger_*.rs` |
| HARD-CLAIM | `readiness.rs`, `lease.rs`, `checkout.rs`, `git.rs`, `summary.rs`, `doctor.rs`, `recovery.rs`, `dashboard/*.rs`, `tests/readiness.rs`, `tests/doctor.rs`, `tests/summary.rs`, `tests/output.rs`, new `tests/claim_*.rs` |
| HARD-GC | `gc.rs`, `gc/**`, `tests/gc_*.rs` |
| HARD-SCOPE | `scope.rs`, `config.rs`, new `tests/scopes.rs` |
| HARD-UPDATE | `update.rs`, `update/**`, `fixture.rs`, `Cargo.toml`, `Cargo.lock`, `tests/update.rs`, new `tests/update_*.rs`, `release.yml`, `docs/releasing.md`, `docs/installing.md` |
| HARD-SETUP | `setup.rs`, `hook.rs`, `tests/setup.rs`, new `tests/hook.rs`, `tests/installers.rs`, `scripts/install.*`, `scripts/try-installer.sh` |
| HARD-SELF | `scripts/**`, `examples/**`, `tests/**`, `ci.yml`, `workctl.toml`, `AGENTS.md` |
| HARD-DOCS | `README.md`, `CHANGELOG.md`, `docs/**` |
