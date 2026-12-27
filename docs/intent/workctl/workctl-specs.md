# `workctl` EARS Specifications

## Scope & Hotspot Enforcement
- **WCTL-SCOPE-001**: When evaluating two scope glob sets, `workctl` shall detect any overlapping concrete or wildcard path patterns across normalized POSIX path separators.
- **WCTL-SCOPE-002**: When validating staged files against a task's `scope_paths`, `workctl` shall reject any file path that does not match at least one declared scope glob.
- **WCTL-HOTSPOT-001**: When a staged file is `workctl.toml` or matches a protected Hotspot pattern of the claim (WCTL-CFG-006) and the active task does not have `allow_hotspot = true`, `workctl` shall reject the write.
- **WCTL-SCOPE-003**: When collecting staged files, `workctl` shall report every changed path literally, including both the old and the new path of a rename and entries whose type changed, so that a rename cannot hide a removal outside the task's scope.

## Concurrent integrators

*Main* in this section means the target branch (WCTL-CFG-004).

- **WCTL-INT-001**: When an author finishes a task, the queue shall record its submitted commit. For a legacy submission, it shall retain the earliest review observation for that task fence. When an integrator claims a review, the queue shall grant one live owner per task, pin the submission, base and candidate commits, and issue a new numbered fence. Other tasks remain independently claimable. Renewal, release and verification shall reject a stale owner or fence.
- **WCTL-INT-002**: When verification runs, it shall require the clean candidate checkout, export the checkout-isolated `CARGO_TARGET_DIR` under the `rust` profile, execute every check in force at the pinned base there, recheck the checkout and task lease, and record success (including the checks, and `cargo_target_dir` under the `rust` profile, in the audit event payload) only for the pinned candidate and base.
- **WCTL-INT-003**: When an integrator publishes, the queue shall require a verified current submission and lease, fast-forward local main only from the recorded base, protect checked-out work, including untracked and ignored files that the disk would treat as the same file under another spelling, and record the actor and published revision. A competing stale candidate cannot replace a winning publication. Retry after a Git update and before the queue commit shall reconcile an already-landed verified candidate.
- **WCTL-INT-004**: When the legacy mark-done command is used after a manual integration, it shall require an in-review submission with its current task commit already reachable from local main, or an already completed task.

### Edge audit

| Case | Expected outcome |
| --- | --- |
| Two candidates pass checks against the same base | Only one divergent candidate can advance main. The other integrator prepares and verifies an updated candidate. |
| Lease expires, task reopens, or task branch moves | A stale claim cannot verify or publish the changed submission. |
| Checks fail or alter the candidate checkout | Publication lacks a valid receipt. |
| A recipe opens a separate Git repository, such as the advisory database | The child resolves its own Git directory and index even when a Windows launcher or hook exports those of the caller. |
| Local main has uncommitted work | Publication preserves it and reports the conflict. |
| An ignored `secrets.local` is in the target checkout and the candidate adds `Secrets.local` | On a disk where both name one file, publication is refused before any ref moves and the file is unchanged. The same holds for accents and short Windows names. |
| The candidate only changes the case of a tracked file | Published. |
| Git cannot open a folder in the candidate or target checkout | Verification or publication is refused, because local work may be hidden there. |
| The process exits after the ref update but before refreshing a checked-out main | A subsequent publication or completion resumes the pending checkout. Conflicting local edits are preserved. |
| Git succeeds but the process exits before the database commits | Retrying recognizes the candidate already in main and completes the queue transition once. |

## Repository configuration

- **WCTL-CFG-001**: When the target branch has no `workctl.toml`, `workctl` shall apply the built-in `rust` profile: target `main`, checkouts at `../wt-<id>`, 30-minute leases, the built-in protected files, `just check` then `just test`, spec checks and Cargo target isolation. When the file exists, a setting it omits shall take the documented default of the profile it names.
- **WCTL-CFG-002**: When `workctl.toml` cannot be read or parsed, has an unsupported `schema_version`, has an unknown or repeated key, a wrong type or a value outside its limits, `workctl` shall fail with a message naming the file, the branch and the offending setting or line, and shall not substitute a default. New claims, transfers, review claims and verification shall stop. Renewal, write checks, finishing, publication of a verified candidate and read-only views shall keep working.
- **WCTL-CFG-003**: `workctl` shall read the configuration only from the commit at the tip of the target branch, and during verification only from the base commit pinned by the review. A copy in a working tree, task branch or candidate shall never supply a rule. When a candidate contains a `workctl.toml`, verification shall require it to be valid and to name the current target. When a candidate removes the file, verification shall refuse it.
- **WCTL-CFG-004**: When `init --target <BRANCH>` runs, `workctl` shall require an existing local branch that is not a task branch and whose configuration, if any, is valid and does not name another branch, and record it in the local ledger. It shall refuse to change the target while a review lease is live or a publication is unfinished. The recorded target, or `main` if none was recorded, shall be the base of new task branches, the base of reviews, the branch advanced by publication, the ancestor required by `mark-done` and `gc-worktrees`, and the branch shown by the dashboard. The target branch, `main` and `master` shall be protected from `verify-write`, `gc-worktrees` and `doctor` pruning advice.
- **WCTL-CFG-005**: When `worktree_path` is set, `workctl` shall create new task checkouts there, relative to the primary checkout. It shall require a relative path with forward slashes, `..` only at the start, and `{id}` exactly once in the last segment. When the location is inside the repository and Git does not ignore it, claims shall be refused. A recorded checkout, or one noted by an interrupted first claim, shall keep its location when the setting changes.
- **WCTL-CFG-006**: When a claim or transfer commits, `workctl` shall store the lease length and protected files in force with the claim, and renewal and `verify-write` shall use them until the next claim. Claims without stored rules shall use the built-in ones. A review lease shall keep its own lease length and target branch.
- **WCTL-CFG-007**: When `protected_files` is set, it shall replace the profile's list. `workctl.toml` shall be protected under every configuration, including none.
- **WCTL-CFG-008**: When `config [--json]` runs, `workctl` shall show every effective setting with its source, the target branch, the commit it was read from and whether the checks are trusted, without changing anything. When `config --check` runs, it shall validate the current checkout's copy. When the target has no `workctl.toml` but the current checkout does, commands that apply the rules shall say on standard error that the copy is not in effect.
- **WCTL-CFG-009**: When the configuration is unusable, the shared evaluator shall add a `config` blocker to every task that is `ready` or expired, so that `claim`, `ready`, `explain`, `summary`, `recover`, `doctor` and the dashboard agree. `doctor` shall also report an invalid configuration as an error and untrusted or missing checks as warnings. `spec-check` and `exec-build` shall fail with the same reason and run nothing.
- **WCTL-CFG-010**: When the profile is `generic`, `workctl` shall run without Cargo or `just` installed, shall neither set nor record `CARGO_TARGET_DIR`, and shall refuse `spec-check` with an explanation. When `spec_check = false`, `spec-check` shall be refused likewise.

## Verification commands and trust

- **WCTL-TRUST-001**: When `integrate verify` would run commands from `workctl.toml`, `workctl` shall first require that the operator has approved exactly those commands in that order. Otherwise it shall run nothing, start no verification attempt, leave any earlier receipt unchanged and name `workctl trust`.
- **WCTL-TRUST-002**: When `trust` runs without options, `workctl` shall print the commands in force, with control characters escaped, and their digest, without running or approving them. When `trust --accept <DIGEST>` runs, it shall approve them only if the digest matches the commands in force at that moment. When `trust --revoke` runs, it shall withdraw approval.
- **WCTL-TRUST-003**: `workctl` shall keep approval only in the ledger inside the Git directory. When a command, argument or their order changes, the new list shall not run without approval. Only the latest approved list counts: approving another one ends approval of the list before it.
- **WCTL-CHECK-001**: When running configured checks, `workctl` shall start each program directly with its exact arguments and no shell, in the candidate checkout and in order, stopping at the first failure. A program containing `/` shall be resolved inside the checkout. Any other shall be found on `PATH` and never in the current directory. When the configuration defines no checks, verification shall be refused.

### Configuration edge audit

| Case | Expected outcome |
| --- | --- |
| A task branch rewrites `workctl.toml` to unprotect a file and replace the checks | Its own write check, claim and verification use the target's copy. |
| The same change is reviewed and published | The old checks verify it. The new ones apply afterwards and need approval. |
| The task's claim does not allow protected files | `verify-write` refuses a change to `workctl.toml`, with or without a configuration. |
| `protected_files` gains a file that an active claim is editing | The active claim can still commit. The next claim cannot. |
| `lease_minutes` changes during a claim | Renewal keeps the claim's own length. |
| `worktree_path` changes while tasks are claimed, expired, reopened or interrupted before their first commit | Each keeps its existing checkout. |
| The target's file becomes invalid while a task is claimed | The holder can renew, commit and finish. New claims explain the error. |
| A key is misspelled, repeated or has the wrong type | Refused with line and setting. |
| `schema_version` is newer than this binary | Refused by version before unknown keys are reported. |
| `workctl.toml` is a symbolic link, directory or submodule | Refused. It is not followed. |
| The file on `main` names `develop` and no target was recorded | Refused with the exact `init --target` command. |
| The recorded target branch was deleted | Refused by name. It does not fall back to `main`. |
| Commands change between `trust` and `trust --accept` | The digest no longer matches. Nothing is approved. |
| An argument contains a terminal escape sequence | Shown escaped. |
| A program with a planted copy in the candidate's root | The copy on `PATH` runs. |
| Target is switched while a review lease is live or a checkout is pending | Refused with the reason. |
| Two worktrees use different copies of the file | Both follow the target branch. |
| A ledger or claim from before this feature | Reads as built-in rules. Columns are added on the first command that writes. |

## Task leases and spec checks
- **WCTL-LEASE-001**: When `verify-write` executes on the target branch, `main` or `master`, `workctl` shall fail and block direct commits.
- **WCTL-LEASE-002**: When `claim` runs for a claimable task, `workctl` shall, while holding `workctl-lease.lock`, provision or verify the task's worktree at its recorded or configured location, install `.worktree-lease.json`, and then in one `BEGIN IMMEDIATE` transaction re-evaluate the task, increment `fence_token`, issue a lease of the configured length (30 minutes by default) and append `task_claimed`. When any step fails, ownership in the ledger shall be unchanged.
- **WCTL-LEASE-003**: When `reopen <ID> [--reason "..."]` executes on an `in_review` or `blocked` task, `workctl` shall atomically (inside `BEGIN IMMEDIATE`) set `state = 'ready'`, clear `agent` and `lease_expires_at` while preserving monotonic `fence_token`, `branch`, and `worktree_path`, append a `task_reopened` event with the reason, and reject tasks in `done`, `claimed`, or `ready` states.
- **WCTL-LEASE-004**: When a claim or transfer succeeds, `workctl` shall issue a claim identity containing the fence and 128 random bits, return it only to that caller, and store it in the ledger without exposing it through any other command, event, lease file or dashboard view. When `heartbeat`, `finish` or `verify-write` runs, `workctl` shall require the caller's identity (`--claim` or `WORKCTL_CLAIM`) and reject a missing, malformed, superseded or unknown identity, even when the agent name matches.
- **WCTL-LEASE-005**: When a holder renews a lease that has already expired and has not been taken over, `workctl` shall renew it only if no dependency, scope or hotspot blocker exists at that moment.
- **WCTL-LEASE-006**: When a task is added, `workctl` shall require an ID that is a safe single path segment and does not collide with another ID when compared without case. When an existing ledger holds an unsafe or colliding ID, claim and recovery shall fail closed.
- **WCTL-SPEC-001**: When `spec-check` executes, `workctl` shall verify that every `// @spec <ID>` annotation in `crates/**/*.rs` resolves to a spec ID defined in `docs/intent/**/*-specs.md`, unless the configuration turns spec checks off (WCTL-CFG-010).
- **WCTL-LOCK-001**: When `exec-build` runs a command, `workctl` shall hold an exclusive OS file lock on `<git-common-dir>/workctl-build.lock` for the command's duration. On Windows it shall complete a program name with the same endings as a configured check (WCTL-CHECK-001), so `npm` finds `npm.cmd`.

## Command output

- **WCTL-OUT-001**: When the reader of a command's output has gone, `workctl` shall finish the command's work and return the exit code it would have returned otherwise. When output fails for any other reason, such as a full disk, it shall report the failure.
- **WCTL-OUT-002**: When a claim or transfer has committed but its identity could not be written, `workctl` shall fail, name the task and its new owner, and explain how to regain the task. The message shall not contain the identity.

## Recovering interrupted work

- **WCTL-REC-001**: When `recover <ID> [--json]` runs without `--resume`, `workctl` shall report the previous owner, fence, expiry, expected and observed checkout and branch, HEAD, staged, unstaged, untracked and unmerged counts, lease file status, blockers, a state digest and a suggested action, without changing the ledger, index, working tree, lease file or refs. JSON output shall carry `schema_version`.
- **WCTL-REC-002**: When a `ready` or expired task has a checkout with uncommitted or untracked changes, or a merge, rebase, cherry-pick, revert or bisect in progress, the shared evaluator shall report a `recovery` blocker and the status `recovery_required`. `claim` shall refuse and leave the changes, lease file and ownership untouched. An absent checkout or a clean, verified checkout shall not block.
- **WCTL-REC-003**: When `recover --resume` runs, `workctl` shall require a new owner, the inspected fence, the inspected state digest and a reason. It shall transfer ownership in place only if the task is `ready` or expired, no dependency, scope or hotspot blocker exists, and the fence, ledger row and checkout still match, rechecking them inside the ledger transaction. Of several callers presenting the same fence, exactly one shall succeed.
- **WCTL-REC-004**: When an expected checkout is a link, is not a directory, belongs to another repository, is not registered as a linked worktree at that path, has another branch or a detached HEAD, is registered but missing, has its branch checked out elsewhere, has an unsafe lease file, or has a folder that Git cannot open, `workctl` shall fail closed with a specific code and write nothing to that path.
- **WCTL-REC-005**: When a claim or transfer is interrupted between persistence steps, the ledger shall name either the complete previous claim or the complete new claim, unfinished work shall be intact, diagnostics shall identify a lease file that disagrees with the ledger, and repeating the same command shall complete the operation unless it had already been committed.
- **WCTL-REC-006**: When a transfer commits, `workctl` shall append one `task_recovered` event recording the new and previous owner, both fences, time, reason, branch, HEAD, state digest and change counts. It shall not record file names, file contents or the claim identity.

### Recovery edge audit

| Case | Expected outcome |
| --- | --- |
| Staged edit, a further unstaged edit to the same file and an untracked binary | All three survive inspection, a refused claim and a transfer byte for byte, with identical index entries. |
| The old process writes between inspection and transfer | The digest no longer matches. Transfer is refused with nothing changed. |
| Two operators resume with the same fence at once | One succeeds. The other gets a stale-state error naming the new fence and owner. |
| The old process continues under the same agent name | Its identity names the old fence, so renewal, finish and write checks are refused. |
| The caller copies the current fence from `status` | Refused. The fence alone is not an identity. |
| Expected path replaced by an unrelated repository, a link, a file or a plain directory | A specific code is reported and no file there is created or changed. |
| Unfinished work in a folder that Git cannot open: too deep on Windows, or without read permission | Reported as `unreadable_checkout` with Git's message. Not claimable or resumable until Git can read it. |
| The same folder is ignored by Git | Does not block, like other ignored files. |
| `.worktree-lease.json` replaced by a link to another file | Refused as `lease_file_unsafe`. The link target is unchanged. |
| Process dies after the lease file is installed and before commit | Previous owner still in the ledger, lease file reported as `ahead`, same command succeeds on retry. |
| Ledger commit fails without a crash | The previous lease file is restored. |
| Worktree removed with `git worktree remove` after expiry | Nothing on disk to protect. Ordinary claim recreates it from the task branch. |
| Worktree directory deleted by hand or moved | `missing_checkout` or `branch_checked_out_elsewhere`. The operator repairs or prunes first. |
| Holder renews after expiry while another task now holds an overlapping scope | Renewal is refused. |
| Claim made by an older version with no identity | Renewal and finish are refused with an explanation. After expiry it can be recovered. |

## Checkout-isolated Cargo build targets

- **WCTL-BUILD-001**: When resolving a Cargo target directory for a checkout, `workctl` shall derive a deterministic path bound to the checkout's canonical root (`<canonical-checkout-root>/target` by default, or `<canonical-shared-root>/<sanitized-leaf>-<fnv1a64-hex>` when `WORKCTL_CARGO_TARGET_ROOT` is set and non-empty), stripping Windows `\\?\` verbatim prefixes so distinct worktrees always resolve to distinct target directories while repeated runs in the same checkout reuse its own incremental cache.
- **WCTL-BUILD-002**: Under the `rust` profile, when `workctl integrate verify` spawns verification subprocesses, it shall explicitly export the checkout's canonical base target directory as `CARGO_TARGET_DIR`, overriding any ambient `CARGO_TARGET_DIR`, and record `cargo_target_dir` in verification audit event JSON without breaking existing fields. When `workctl exec-build` spawns a locked build subprocess, it shall explicitly export `CARGO_TARGET_DIR`, preserving an ambient `CARGO_TARGET_DIR` only when it resolves within the active checkout's base target directory and overriding any unset, blank, foreign, cross-worktree, or escaping ambient value with the active checkout's base target directory.

### Cargo target isolation edge audit

| Case | Expected outcome |
| --- | --- |
| Ambient `CARGO_TARGET_DIR` is unset or whitespace-only | Resolves to `<canonical-checkout-root>/target` and exports it explicitly, preventing global Cargo config from leaking a shared target directory. |
| Ambient `CARGO_TARGET_DIR` points to `main/target` or another worktree's `target` | Overridden in both `integrate verify` and `exec-build` with the active checkout's isolated target directory; zero cross-worktree artifact reuse. |
| Two different worktrees run verification or `exec-build` concurrently or sequentially | Each checkout resolves to a distinct target directory bound to its own canonical root. |
| Repeated runs execute inside the same checkout | Resolve deterministically to the identical target directory so incremental build cache is preserved per checkout. |
| Ambient `CARGO_TARGET_DIR` is a relative path escaping the checkout (e.g., `../main/target` or `target/../../other/target`) | Lexically and canonically resolved outside the active checkout base target directory and overridden with the active checkout's target directory. |
| Ambient `CARGO_TARGET_DIR` points to a non-target path inside the checkout (e.g., `<checkout>/custom-out` or a nested worktree's target) | Overridden to `<canonical-checkout-root>/target` so verification never writes untracked artifacts outside `target/` and nested worktrees cannot collide. |
| Ambient `CARGO_TARGET_DIR` is a checkout-local subdirectory under `<checkout>/target` (e.g., `<checkout>/target/custom`) | `exec-build` preserves that checkout-scoped absolute path; `integrate verify` pins strictly to the checkout base target directory. |
| `WORKCTL_CARGO_TARGET_ROOT` is configured to an external cache directory | Each checkout resolves to `<shared-root>/<sanitized-leaf>-<fnv1a64-hex>`; checkouts with identical leaf directory names at different paths still get distinct hashed directories, and foreign ambient `CARGO_TARGET_DIR` values are overridden. |
| Windows canonical path contains `\\?\` verbatim prefix, mixed path separators, or differing drive-letter case | Verbatim prefix is stripped before export; containment checks and checkout path hashes normalize separators and ASCII casing on Windows. |

## Worktree garbage collection

- **WCTL-GC-001**: When `gc-worktrees` executes without `--apply`, `workctl` shall run in strictly read-only dry-run mode, reporting every eligible worktree and every skipped worktree with its exact skip reason while making zero filesystem, Git, or database mutations.
- **WCTL-GC-002**: When evaluating a worktree for garbage collection, `workctl` shall classify it as eligible only when all of the following hold: (1) it is not the primary worktree, not the caller's current worktree, and not checked out on the target branch, `main` or `master`; (2) it is an unlocked, existing linked worktree whose `task/<slug>` branch matches a registered task in `workctl.db` in state `done`; (3) that task has no open integration lease (`phase IN ('claimed', 'checking', 'verified')`) in `integration_leases`; (4) `git status --porcelain` excluding `.worktree-lease.json` is empty and Git could open every folder; and (5) its branch commit is an ancestor of the target branch.
- **WCTL-GC-003**: When `gc-worktrees --apply` executes, for each eligible worktree `workctl` shall remove `.worktree-lease.json` if present, remove the worktree with `git worktree remove <path>`, delete the local merged branch with `git branch -d <branch>` or, when the target branch is not checked out, atomically at the commit found merged, append an auditable `worktree_gc` event recording the removed path and branch inside `BEGIN IMMEDIATE`, and run `git worktree prune` if at least one worktree was removed.

### Worktree GC edge audit

| Case | Expected outcome |
| --- | --- |
| Primary worktree or any worktree on `main` / `master` | Always skipped; never removed or branch-deleted. |
| Caller invokes `gc-worktrees` from inside a `done` worktree | Skipped as the active current worktree so the caller's checkout is preserved. |
| Task is `ready`, `claimed`, `in_review`, or `blocked` | Skipped with the task's current state; never removed. |
| Worktree branch is detached `HEAD`, non-`task/*`, or unregistered in `workctl.db` | Skipped; unmanaged branches and checkouts are never touched. |
| Task is `done` but still has an open row in `integration_leases` (`claimed`, `checking`, or `verified`) | Skipped until the integration lease is released or published. |
| Task is `done` and merged, and only `.worktree-lease.json` is present as untracked/ignored | Eligible; `.worktree-lease.json` is deleted before `git worktree remove` so removal succeeds without `--force`. |
| Task is `done` and merged, but worktree has uncommitted edits, staged changes, or untracked files other than `.worktree-lease.json` | Skipped as dirty; local changes are preserved. |
| Task is `done`, clean, but its branch tip is not an ancestor of `main` | Skipped as unmerged; unmerged commits are preserved. |
| Git cannot inspect the whole worktree | Skipped with Git's message. Nothing in it is removed, and other worktrees are still processed. |
| Worktree is locked or already missing on disk (`prunable`) | Skipped fail-closed without forcing removal. |
| Dry-run runs before `workctl init` (no `workctl.db` yet) | Zero database files created; all non-primary worktrees skipped as unregistered. |

## Compact multi-agent summary

- **WCTL-SUM-001**: When `summary` executes, `workctl` shall print a read-only compact dashboard and shall not modify task rows, integration leases, or the event log. The dashboard shall contain one `states` line with counts for `ready`, `claimed`, `in_review`, `done`, and `blocked` plus their total. It shall list every active task lease, defined as `state = claimed` with `lease_expires_at` strictly greater than the current epoch second, ordered by task id, showing agent, fence token, remaining TTL in seconds, branch, and worktree path, using `-` when agent, branch, or worktree path is absent. It shall list every open integration lease whose phase is `claimed`, `checking`, or `verified`, ordered by task id, showing agent, integration fence, phase, and remaining TTL in seconds, or `EXPIRED` when `expires_at` is less than or equal to the current epoch second. Released and published integration leases shall be omitted, and a missing `integration_leases` table shall produce an empty integration section. It shall list the ready queue using the same claimability rules as `ready` (task state `ready` or an expired claim, every dependency `done`, and scope disjoint from every active claim), ordered by task id, tagging each row `READY` or `EXPIRED-RECLAIMABLE` and showing segment and title. It shall list every task with a `recovery` blocker under `recover`, ordered by task id, showing the reason code, previous agent, fence and change counts. When a section has no rows, that section shall print `(none)`. When the configuration is unusable, it shall also print one `config` line with the reason.

### Summary edge audit

| Case | Expected outcome |
| --- | --- |
| No registered tasks | All five state counts and the total are zero. Lease, integration, and queue each print `(none)`. |
| Claimed lease with `lease_expires_at` in the future | Listed under `lease` with a positive TTL in seconds. Omitted from `queue`. |
| Claimed lease with `lease_expires_at` equal to or before now | Omitted from `lease`. Included in `queue` as `EXPIRED-RECLAIMABLE` only when dependencies are `done` and scopes are disjoint from active claims. |
| Ready task whose dependency is not `done` | Counted under `states` as `ready`. Omitted from `queue`. |
| Ready or expired claim whose scope overlaps an active claim | Omitted from `queue`. |
| Integration phase `released` or `published` | Omitted from `integrate`. |
| Integration phase `claimed`, `checking`, or `verified` with `expires_at` in the future | Listed with a positive TTL in seconds. |
| Integration phase open and `expires_at` equal to or before now | Listed with `ttl=EXPIRED`. |
| Expired claim whose checkout has unfinished work | Omitted from `queue`. Listed under `recover`. |
| `integration_leases` table is absent | Integration section prints `(none)` and `summary` succeeds. |
| `summary` runs against a populated queue | Task rows, integration lease rows, and the event log are unchanged. |
- **WCTL-DASH-001**: The local dashboard shall expose a consistent read-only view of tasks, dependency and scope blockers, live and expired leases, integration phases and recent events. Claimability shall match the existing queue rules. Missing optional historical tables shall remain readable without migration.
- **WCTL-DASH-002**: The dashboard server shall bind only to loopback, serve embedded assets and GET-only JSON routes, reject unsupported methods and foreign host/origin requests, and preserve the task database and build lock.
- **WCTL-DASH-003**: The supervisor interface shall support board, agent/lock and activity views, task search and status/segment filtering, task details with navigable dependencies and event history, live countdowns, empty states, and explicit stale/error feedback. Untrusted task text shall render as text.
- **WCTL-DASH-004**: When a task's state is `blocked`, dashboard state and task-detail projections shall retain the dependency, scope and hotspot blockers computed by the shared authoritative readiness evaluator. The existing state field shall represent the state blocker, while the blocker list retains its existing schema; a blocked state shall not suppress additional reasons or make the task claimable.
- **WCTL-DASH-006**: When a task needs recovery, the dashboard shall distinguish it from an active, waiting or reclaimable task on the board, in the attention count, in a filter and in task details, using the shared evaluator's `recovery` blocker, and shall show the read-only inspection command. The dashboard shall not offer to change ownership.
- **WCTL-DASH-005**: When a dashboard test uses a filesystem ledger, the fixture shall reserve an unused directory before opening any database or lock. When the fixture closes, it shall clean up only the files in the directory it reserved.

**Fixture edge audit**. A previous test with a recycled process ID may have left a populated directory. Starting two fixtures from the same candidate must yield two separate ledger paths. Closing one must leave the other's sentinel intact. Errors other than a name collision must propagate.

## Authoritative readiness & blocker explanations

- **WCTL-READY-001**: When evaluating task claimability for `claim`, `ready`, `explain`, `summary`, or `dashboard`, `workctl` shall use one shared authoritative readiness evaluator over a single observation timestamp so every surface agrees 1-to-1 on `claimable`, `expired`, and active blockers. A task shall be claimable if and only if: (1) its state is `ready`, or `claimed` with an expired lease (`lease_expires_at` absent or `<= now`); (2) every dependency in `depends_on` exists in `tasks` and is in state `done`; (3) its `scope_paths` do not overlap any other task holding an active unexpired task lease (`state = 'claimed'` and `lease_expires_at > now`) or active open integration lease (`state = 'in_review'`, matching `task_fence`, `phase IN ('claimed', 'checking', 'verified')`, and `expires_at > now`); (4) when `allow_hotspot = true`, no other task with `allow_hotspot = true` holds an active unexpired task lease or active open integration lease; (5) its expected checkout is absent or is its own verified, clean worktree (WCTL-REC-002, WCTL-REC-004); and (6) the repository's configuration is usable (WCTL-CFG-009).
- **WCTL-READY-002**: When `ready [--all] [--task <ID>] [--json]` or `explain <ID> [--json]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one read snapshot without mutating the database, creating missing database files, migrating schemas, acquiring write locks, expiring leases, or creating worktrees. Without flags, `ready` shall preserve the compact claimable-only text format; `--all`, `--task <ID>`, and `explain <ID>` shall expose state, dependency (ID and current state), overlapping active scope lease (conflicting task ID, lease kind, agent, fence, remaining TTL, and overlapping scope patterns), and hotspot lock contention blockers; `--json` shall produce deterministic JSON ordered by task ID, blocker identity, and overlapping scope patterns.
- **WCTL-READY-003**: When another task holds an expired task lease (`lease_expires_at <= now`), an expired integration lease (`expires_at <= now`), a closed integration lease (`released` or `published`), or a stale integration lease (`task_fence` mismatch or task not `in_review`), the authoritative readiness evaluator and `claim` shall not treat it as an active scope or hotspot blocker, and `claim` allow/deny outcomes shall match the evaluator's `claimable` verdict 1-to-1.

### Readiness & blocker edge audit

| Case | Expected outcome |
| --- | --- |
| Task is `ready` with all deps `done`, disjoint scopes, and no hotspot conflict | `claimable = true`, `status = "ready"`, empty `blockers`; `claim` succeeds. |
| Task is `claimed` with `lease_expires_at <= now`, deps `done`, and no active conflicts | `claimable = true`, `expired = true`, `status = "expired_reclaimable"`, empty `blockers`; `claim` succeeds and increments `fence_token`. |
| Task depends on an incomplete (`ready`, `claimed`, `in_review`, `blocked`) or missing task | `claimable = false`; `dependency` blocker reports exact upstream task ID and current state (`missing` if unregistered); `claim` rejects. |
| Task's `scope_paths` overlap another task with an active unexpired claim lease | `claimable = false`; `scope` blocker reports conflicting task ID, `lease_kind = "task"`, holder agent, fence, positive TTL, and all overlapping scope pairs; `claim` rejects. |
| Task's `scope_paths` overlap another `in_review` task with a live open integration lease | `claimable = false`; `scope` blocker reports conflicting task ID, `lease_kind = "integration"`, integrator agent, integration fence, phase, positive TTL, and overlapping scope pairs; `claim` rejects. |
| Task has `allow_hotspot = true` and another `allow_hotspot = true` task holds an active task or integration lease (even with disjoint scopes) | `claimable = false`; `hotspot` blocker reports conflicting task ID, lease kind, holder agent, fence, and positive TTL; `claim` rejects. |
| Conflicting task's claim lease or integration lease is expired (`<= now`), closed (`released`/`published`), or stale (`task_fence` mismatch / reopened) | Not treated as an active conflict; `claimable = true` when no other blocker exists; `claim` succeeds. |
| Task itself is `claimed` (active), `in_review`, `done`, or `blocked` | `claimable = false`; `state` blocker reports current state (and holder/TTL when active); `blocked` tasks also surface any dependency, scope, or hotspot blockers. |
| A `blocked` task also has an incomplete dependency and live scope/hotspot conflicts | Dashboard state and details retain the same dependency/scope/hotspot identities as readiness explanations; the existing state field continues to show `blocked` (`WCTL-DASH-004`). |
| `ready` / `explain` runs against a legacy DB without `integration_leases` or before `workctl init` | Legacy DB reads cleanly with zero migrations; missing DB fails cleanly without creating `workctl.db`. |
| Repeated `ready --json` / `explain --json` invocations against a populated DB | Output ordering is deterministic and `PRAGMA data_version` / row contents / event count remain unchanged. |

## Read-only workspace & ledger diagnostics (`workctl doctor`)

- **WCTL-DOC-001**: When `doctor [--json] [--strict]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one consistent read snapshot without mutating the database, creating a missing database file, migrating schemas, creating or removing worktrees, or acquiring SQLite or Cargo build write locks.
- **WCTL-DOC-002**: When `doctor` inspects a workspace and task ledger at observation epoch `now`, `workctl` shall run three deterministic (`BTreeMap`/`BTreeSet` sorted) diagnostic checks: (1) **Dependency DAG integrity** detecting missing/unknown dependency IDs, dependency cycles via deterministic graph traversal, and `done` tasks whose existing declared dependency is not `done`; (2) **Worktree hygiene** inspecting `git worktree list --porcelain -z` and task state to report `prunable_done_worktrees` (clean linked worktrees belonging to `done` tasks), `dirty_worktrees` (existing worktrees with uncommitted or untracked changes other than `.worktree-lease.json`), `unreadable_worktrees` (existing worktrees that Git could not inspect completely), and `missing_active_worktrees` (`claimed` or `in_review` tasks whose recorded `worktree_path` does not exist on disk); and (3) **Lease & review health** reporting `expired_claimed_leases`, `unintegrated_in_review_tasks` (`in_review` tasks with no active unexpired open integration lease matching `task_fence`), and `expired_integration_leases` (open integration leases with `expires_at <= now`).
- **WCTL-DOC-003**: When emitting diagnostic results, `workctl doctor` shall produce a deterministic `DoctorReport` (human-readable text by default, or JSON with `--json`) containing `healthy` (`error_count == 0 && warning_count == 0`), `error_count`, `warning_count`, structured `dag`, `worktrees`, and `leases` sections, and structured `findings`. Missing dependencies, dependency cycles, `done` tasks with incomplete dependencies, unreadable worktrees and missing active worktrees shall be classified as errors; worktree hygiene warnings and lease/review health issues shall be classified as warnings. When `--strict` is specified and `error_count > 0`, `workctl doctor` shall print the full report and exit with a non-zero exit status; otherwise it shall exit with status `0`.
- **WCTL-DOC-004**: When `doctor` runs, it shall report every task with a `recovery` blocker as `lease_recovery_required` and every `claimed` task whose lease file is missing, unreadable or disagrees with the ledger as `lease_file_mismatch`, both as warnings. Inspection shall not refresh or rewrite any Git index.

### Doctor edge audit

| Case | Expected outcome |
| --- | --- |
| Clean repo with valid DAG, clean worktrees, and live/ready tasks | `healthy = true`, `error_count = 0`, `warning_count = 0`, empty `findings`; exits `0` with or without `--strict`. |
| Task depends on an unknown/unregistered task ID | Reported in `dag.missing_dependencies` as an `error`; `healthy = false`; `--strict` exits non-zero. |
| Dependency cycle (self-loop, 2-node, or multi-node cycle) | Canonicalized cycle starting at smallest task ID reported in `dag.dependency_cycles` as an `error`; diamond DAGs produce zero cycles; `--strict` exits non-zero. |
| `done` task declares an existing dependency whose state is not `done` | Reported in `dag.done_with_incomplete_dependencies` as an `error`; `--strict` exits non-zero. |
| Clean linked worktree belongs to a `done` task (only `.worktree-lease.json` untracked) | Reported in `worktrees.prunable_done_worktrees` as a `warning` and not in `dirty_worktrees`; `--strict` exits `0` when `error_count == 0`. |
| Worktree has modified, staged, or untracked files other than `.worktree-lease.json` | Reported in `worktrees.dirty_worktrees` as a `warning`; not reported in `prunable_done_worktrees`. |
| Git cannot inspect a worktree completely | Reported in `worktrees.unreadable_worktrees` as an `error`. The rest of the report is still produced; `--strict` exits non-zero. |
| `claimed` or `in_review` task's recorded `worktree_path` was removed from disk | Reported in `worktrees.missing_active_worktrees` as an `error` without crashing `git status` on the missing directory; `--strict` exits non-zero. |
| `claimed` task has `lease_expires_at <= now` (or absent) | Reported in `leases.expired_claimed_leases` as a `warning` with `reclaimable` flag matching `readiness.rs`. |
| `in_review` task has no active open integration lease (none, released, stale `task_fence`, or expired) | Reported in `leases.unintegrated_in_review_tasks` as a `warning`. |
| Open integration lease (`claimed`, `checking`, or `verified`) has `expires_at <= now` | Reported in `leases.expired_integration_leases` as a `warning`; closed (`released`/`published`) leases are omitted. |
| Legacy DB without `integration_leases` table | Reads cleanly with zero schema migration; `in_review` tasks report as `unintegrated_in_review_tasks`. |
| `doctor` runs before `workctl init` (no `workctl.db`) | Exits non-zero with `workctl init` hint and creates zero database files. |
| Repeated `doctor` invocations against a populated DB | Deterministic output order; `workctl.db` mtime, row contents, and event count remain unchanged. |

## Read-only event timeline & throughput statistics (`workctl timeline`)

- **WCTL-LOG-001**: When `timeline [--task <ID>] [--agent <NAME>] [--event <KIND>] [--limit <N>] [--stats] [--json]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one consistent read snapshot without mutating the database, creating a missing database file, migrating schemas, or acquiring SQLite write locks. When `workctl.db` is missing or uninitialized, or when `--limit 0` is supplied, `workctl` shall fail closed with a clear error message and a non-zero exit status without creating or modifying `workctl.db`.
- **WCTL-LOG-002**: When querying the authoritative `events` table, `workctl timeline` shall filter rows deterministically by optional exact `--task` (`task_id`), `--agent` (`agent`), and `--event` (`event_type`) predicates, select the `N` most recent matching events (highest `events.id`) when `--limit <N>` (`N >= 1`) is specified, and return them in deterministic chronological order (`events.id ASC`) alongside `total_matching_events` and `truncated` metadata.
- **WCTL-LOG-003**: When `--stats` or `--json` is requested, `workctl timeline` shall compute deterministic per-agent throughput and handoff statistics (`AgentThroughputStats`: `agent`, `total_events`, `event_counts: BTreeMap<String, usize>`, `tasks_touched: BTreeSet<String>`, and `tasks_done_owned: usize`) ordered by `agent ASC` across all matching events prior to `--limit` truncation, counting `tasks_done_owned` from authoritative `tasks` rows with `state = 'done'` owned by that agent (constrained by `--task` when set) and excluding unattributed system events (`agent IS NULL`) from per-agent rows.

### Timeline & throughput edge audit

| Case | Expected outcome |
| --- | --- |
| `--limit 0` is supplied (with or without other flags) | Fails closed immediately with an error stating `--limit` must be at least 1; exits non-zero and makes zero DB mutations. |
| `timeline` runs before `workctl init` (missing `workctl.db`) or against an empty uninitialized SQLite file | Fails closed with an initialization hint and exits non-zero without creating or mutating `workctl.db`. |
| Populated ledger queried with `--limit N` smaller than total matching events | Returns the `N` most recent matching events ordered chronologically (`id ASC`), sets `truncated = true` and `total_matching_events` to the full matching count, and computes `agent_stats` over all matching events prior to truncation. |
| Populated ledger queried with `--task`, `--agent`, and/or `--event` filters (alone or combined) | Returns only events matching every supplied predicate in `id ASC` order; empty matches succeed with zero events and an empty `agent_stats` list (unless `--event` is unset and the filtered agent owns a matching `done` task). |
| Task is claimed and finished by `author`, then reviewed and published by `integrator` (or closed by `mark-done`) | Both `author` and `integrator` include the task in `tasks_touched` with accurate per-event breakdowns (`event_counts`), while `tasks_done_owned` credits `author` (`tasks.agent` for `state = 'done'`), not `integrator`. |
| Task is claimed by `alpha`, reopened, re-claimed and finished by `beta`, and marked `done` | Both `alpha` and `beta` appear in `tasks_touched`; only `beta` receives `tasks_done_owned = 1`, while `alpha` receives `tasks_done_owned = 0`. |
| Unattributed system events (`agent IS NULL`, such as `task_added`, `worktree_gc`, or manual `task_done`) exist in `events` | Preserved in `events` (when `--agent` is unset) and excluded from `agent_stats`. |
| Event `payload` contains valid JSON vs. legacy non-JSON text | Valid JSON decodes into a deterministically key-sorted JSON value; non-JSON text degrades safely to a JSON string without error. |
| Repeated `timeline --json` invocations against a populated DB | Byte-for-byte identical JSON output; `workctl.db` mtime, size, row contents, and event count remain unchanged. |

## First-time setup

- **WCTL-SETUP-001**: When `init` runs where Git finds no repository, `workctl` shall create one in the current directory only after the user agrees, either at a prompt or with `--create-repo`. Without a terminal and without that flag it shall change nothing, fail, and tell the caller to ask the user. When Git reports any other problem with the repository, `workctl` shall fail and shall not create one. Other commands outside a repository shall fail and name `init`.
- **WCTL-SETUP-002**: When `init` runs in a repository in which no ref has a commit, `workctl` shall create one empty commit on the branch given by `--target`, or else on the current branch, and shall leave the index, untracked files and hooks alone. It shall say that existing files are not committed. If Git knows no author, the commit shall be made by `workctl <workctl@localhost>` and the user told how to set one. If that branch is not `main`, it shall become the target. A repository with any commit shall get none, and a claim in one without commits shall fail and name `init`.
- **WCTL-SETUP-003**: When `init`, `claim` or `recover --resume` runs, `workctl` shall make sure that `<git-common-dir>/info/exclude` ignores `.worktree-lease.json` and its temporary file, keeping what the file already contains. It shall not change a tracked file. A failure shall be reported without failing the command.
- **WCTL-SETUP-004**: When `init` runs without `--target`, none was recorded, and there is no local branch `main`, `workctl` shall say so and show the command that chooses another branch.

## Updates

- **WCTL-UPD-001**: When `update` runs, `workctl` shall replace only a copy that has `update.json` beside it. It shall install a downloaded binary only if its SHA-256 equals the one in the release's `SHA256SUMS`, it starts, and it names the expected version. Any failure shall leave the installed version in place.
- **WCTL-UPD-002**: When an update replaces the binary, `workctl` shall keep the replaced one as `workctl-previous`. `update --rollback` shall swap the two, and shall also work when it is run from `workctl-previous`.
- **WCTL-UPD-003**: When `update --to <VERSION>` or `update --rollback` succeeds, `workctl` shall stay on that version until `update --unpin`.
- **WCTL-UPD-004**: While automatic updates are on and no version is pinned, `workctl` shall look for a new version after a successful `init` or `finish`, at most once in 24 hours, and install it only if it is in the same series: the same minor version before 1.0, the same major version after. It shall announce a version of another series without installing it. Automatic updates shall be off until the user turns them on, and shall never change the result of the command they follow. No other command except `update` shall use the network.
