# `workctl` EARS Specifications

## Scope & Hotspot Enforcement
- **WCTL-SCOPE-001**: When evaluating two scope glob sets, `workctl` shall detect any overlapping concrete or wildcard path patterns across normalized POSIX path separators, ignoring letter case (WCTL-SCOPE-005) and resolving `..` (WCTL-SCOPE-006).
- **WCTL-SCOPE-002**: When validating staged files against a task's `scope_paths`, `workctl` shall reject any file path that does not match at least one declared scope glob. It shall compare the path exactly as Git reports it and normalize only the glob. The same rule shall apply to protected files and to `disposable_files`. While the holder of a claim merges one commit that the target branch contains and its own branch does not, a path that is staged exactly as in that commit shall not count, so that the target can be merged into a task branch.
- **WCTL-HOTSPOT-001**: When a staged file is `workctl.toml` or matches a protected Hotspot pattern of the claim (WCTL-CFG-006), ignoring letter case, and the active task does not have `allow_hotspot = true`, `workctl` shall reject the write.
- **WCTL-SCOPE-003**: When collecting staged files, `workctl` shall report every changed path literally, including both the old and the new path of a rename and entries whose type changed, so that a rename cannot hide a removal outside the task's scope.
- **WCTL-SCOPE-004**: When `add` runs, `workctl` shall require at least one scope and refuse, without registering the task, a scope that starts with `/` or `\`, starts with a drive such as `C:`, has a `..` segment, has a `.git` segment in any letter case, or contains `{` or `}`. One refused scope shall refuse the whole list. The message shall quote the scope as it was given and say what a scope may look like. For a brace it shall say how to write the alternatives: one path each, and `?` for a brace that is part of a file name. A scope that ends with `/` shall be stored with `/**`, and `.` as `**`.
- **WCTL-SCOPE-005**: When comparing the scopes of two tasks, or a path with the protected files, `workctl` shall ignore letter case. When deciding whether a path is inside a task's scope, it shall require the exact spelling.
- **WCTL-SCOPE-006**: When a task that an older version registered has a scope with `..`, `workctl` shall resolve it before comparing it with the scopes of other tasks. The result shall cover every reading that stays in the repository: `..` after `**` can lead to several folders, and a scope that ends in `..` stands for the files in the folder it leads to. A scope that leaves the repository shall count as overlapping every other scope, because nobody can say what it means. Paths shall still be compared with the scope as it was written, so nothing that `..` leads to is ever inside it.

### Scope edge audit

| Case | Expected outcome |
| --- | --- |
| `add --scope "src/**,../other/**"` | Refused, naming `../other/**`. No task is registered. |
| `add --scope "/src/**"` | Refused as absolute. It is not shortened to `src/**`. |
| `add --scope ".GIT/hooks/**"` | Refused. |
| `add --scope "./src/**"` or `src\**` | Accepted as `src/**`. |
| `add --scope "docs/"` | Accepted as `docs/**`. |
| `add --scope "docs"` | Accepted. It matches only a file named `docs`, not what is in a folder of that name. |
| `add --scope "src/{a,b}/**"` | Refused. The comma would split it into `src/{a` and `b}/**`, which match nothing useful. |
| One task owns `Docs/**`, another `docs/a.md` | They overlap, also on a disk that tells the two apart. |
| A task with scope `docs/**` stages `Docs/a.md` | `verify-write` refuses it as out of scope. |
| A task with scope `docs/**` changes ` docs/a.md` or `docs /a.md` | Refused as out of scope. A space makes it another folder. |
| A task with scope `docs/**` changes a file whose name is `docs\a.md`, which Linux and macOS allow | Refused as out of scope. It lies at the top level. |
| A task with scope `notes.txt` changes `notes.txt ` | Refused as out of scope. |
| A task without `--hotspot` stages `cargo.toml` | Refused, because `Cargo.toml` is protected. |
| An older task owns `src/a/../b/**` | Compared with other scopes as `src/b/**`. |
| An older task owns `src/**/../b/**` | Compared as `**/b/**`, which covers every place that it can mean. |
| An older task owns `../x/**` | Overlaps every task. |

## Concurrent integrators

*Main* in this section means the target branch (WCTL-CFG-004).

- **WCTL-INT-001**: When an author finishes a task, the queue shall record its submitted commit. For a legacy submission, it shall retain the earliest review observation for that task fence. When an integrator claims a review, the queue shall grant one live owner per task, pin the submission, base and candidate commits, and issue a new numbered fence. The candidate shall contain the submission and the current tip of the target branch. The caller shall not need the candidate checked out, but `integrate verify` runs in a clean checkout of it. Other tasks remain independently claimable. Renewal, release, verification and publication shall reject a caller that does not hold the review (WCTL-INT-008).
- **WCTL-INT-002**: When verification runs, it shall require the clean candidate checkout, export the checkout-isolated `CARGO_TARGET_DIR` under the `rust` profile, execute every check in force at the pinned base there, recheck the checkout and task lease, and record success (including the checks, and `cargo_target_dir` under the `rust` profile, in the audit event payload) only for the pinned candidate and base.
- **WCTL-INT-003**: When an integrator publishes, the queue shall require a verified current submission and lease, compare the candidate with the task's scope again (WCTL-INT-005), fast-forward local main only from the recorded base, protect checked-out work, including untracked and ignored files that the disk would treat as the same file under another spelling, and record the actor and published revision. A competing stale candidate cannot replace a winning publication. Retry after a Git update and before the queue commit shall reconcile an already-landed verified candidate.
- **WCTL-INT-004**: When the legacy mark-done command is used after a manual integration, it shall require an in-review submission with its current task commit already reachable from local main, or an already completed task. It shall need no identity, also while a review of the task is live, because the merge has already happened. It shall then close that review and record it.
- **WCTL-INT-005**: When `integrate verify` runs, `workctl` shall compare the pinned base with the pinned candidate before it starts an attempt or a check. Paths shall be literal (WCTL-SCOPE-002), separated by NUL and without rename detection. Replacement objects and grafts of the clone shall have no effect on this comparison or on any other Git command that `workctl` runs, because publication moves the branch to the real commit. A path that is `workctl.toml` or protected at the pinned base shall be refused unless the task was added with `--hotspot`, and no option shall override that. A path outside the task's scope shall be refused unless WCTL-INT-006 applies. The message shall list every path with its reason. A refusal shall leave the review and any earlier receipt unchanged. `integrate publish` shall make the same comparison again before it moves a ref.
- **WCTL-INT-006**: When `integrate verify --allow-out-of-scope "<REASON>"` runs with a non-empty reason, `workctl` shall accept the paths outside the task's scope, store the reason and exactly those paths with the review (`allowed_reason`, `allowed_paths`), and record both in the payload of `integration_verify_started` and `integration_verified` as `out_of_scope: {"reason", "paths"}`. `publish` shall accept those paths and no others. Another review claim or verification shall start without them.
- **WCTL-INT-007**: When `mark-done` completes a task, `workctl` shall compare the submission with the target as it was before the submission landed: the base of the recorded review for this submission, or else the first parent of the oldest merge on the target that brought it in. It shall print every violation, record them in `task_done` as `violations: {"protected": [...], "out_of_scope": [...]}`, and succeed. If neither base exists, it shall say that the changes could not be compared and record `scope_check: "unknown"`. Otherwise it shall record `scope_check: "compared"`.
- **WCTL-INT-008**: When `integrate claim` succeeds, `workctl` shall issue a review identity `r<fence>-<32 hexadecimal digits>` with 128 random bits, store it in `integration_leases.review_token` and print it once, as `WORKCTL_REVIEW=<identity>`. No other command, event or view shall show it. `heartbeat`, `release`, `verify` and `publish` shall require it through `--review` or `WORKCTL_REVIEW` and reject a missing, malformed or different one. `--agent` shall still be required. `--fence` shall be optional and shall match if it is given. If the identity cannot be printed, the command shall fail and say how to go on: wait for the lease to expire and claim the review again. The identity shall be printed before `workctl` looks at the approval of the checks (WCTL-TRUST-001), so that stopping the command then does not lose it.
- **WCTL-INT-009**: When a review that an older version claimed has no identity, or one with another fence than the review, `release` shall accept `--agent` with `--fence`. `heartbeat`, `verify` and `publish` shall refuse and name both ways out: release it with `--fence`, or let it expire.
- **WCTL-INT-010**: When the agent of a review has the same name as an agent in a `task_claimed` or `task_recovered` event of the task, `workctl` shall record `self_review: true` with the review and in every event about it, and `integrate status` shall show `self_review=yes`. Other reviews shall record `false`. While `self_review = false` is in force (WCTL-CFG-011), `integrate claim` shall refuse such a review and name the setting.
- **WCTL-INT-011**: When verification runs, `workctl` shall count the ignored files in the candidate checkout before the first check, without lease files and those that match `disposable_files`, record the number as `ignored_files` in `integration_verified` and, if it is not zero, print a note that the checks could see them. It shall not refuse them.
- **WCTL-INT-012**: While `integrate publish` holds the ledger's write lock, it shall do only the work that must be one step with the ledger: the ref transaction, the refresh of a checked-out target and the final checks of ownership and revisions. The changed paths shall be computed before that; only the stored decision about them is checked again under the lock. A command that wants to write meanwhile, such as a renewal by another agent, shall wait up to 60 seconds. If the lock is still taken then, it shall fail, change nothing and say that another command is still writing and that it can be repeated. The message shall name only a waiting time that has really passed.

### Edge audit

| Case | Expected outcome |
| --- | --- |
| A candidate changes a file outside the task's scope, committed without a hook | `verify` lists the path and runs nothing. |
| The candidate renames a file from another task's scope into its own | Both paths count, so the old one is refused. |
| The candidate changes a protected file and `verify` got `--allow-out-of-scope` | Refused. The task must be added with `--hotspot`. |
| The candidate changes `workctl.toml` and protects nothing | Refused without `--hotspot`, whatever the candidate's own copy says. |
| `--allow-out-of-scope ""` | Refused. A reason is required. |
| `--allow-out-of-scope` is given and every path is in scope | Accepted. Nothing is recorded. |
| The candidate merges the current target with the task branch | Only the difference from the pinned base counts, so work that already landed does not. |
| A replacement object or graft in the clone makes the candidate look harmless | It is ignored. The real commits are compared. |
| Git needs 20 seconds under the write lock, because of a slow hook | A renewal waits and succeeds. |
| Git needs more than 60 seconds there | The renewal fails with a message and can be repeated. The publication is not affected. |
| A path contains a space, also at its start or end, a backslash, a line break or a letter outside ASCII | Compared and listed as it is. ` docs/a` is not in `docs/**`. |
| Somebody merges a submission with a file outside the scope by `git merge --no-ff`, then runs `mark-done` | The file is listed and recorded, and the task is done. |
| The same with a fast-forward, after a review of the submission was claimed | The same. The base of the review shows the target as it was. |
| The same with a fast-forward and no review, also if the target was merged into the work first | No file is listed. `mark-done` says that the changes could not be compared, records `scope_check: "unknown"`, and the task is done. |
| Another agent copies the reviewer's name and the fence from `integrate status` | Refused. Neither is an identity. |
| `WORKCTL_REVIEW` holds an old identity and `--fence` names the current fence | Refused. |
| `publish` is repeated after it completed | Succeeds with the same identity and changes nothing. |
| An older binary claims a review again and leaves the previous identity in the row | The fences differ, so the review counts as one without an identity. |
| The author reviews under another name | Not detected. Names are statements, and the design says so. |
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

- **WCTL-CFG-001**: When the target branch has no `workctl.toml`, `workctl` shall apply the built-in `rust` profile: target `main`, checkouts at `../wt-<id>`, 30-minute leases, the built-in protected files, `just check` then `just test`, spec checks, Cargo target isolation, self-review allowed and `target/**` as disposable files. When the file exists, a setting it omits shall take the documented default of the profile it names.
- **WCTL-CFG-002**: When `workctl.toml` cannot be read or parsed, has an unsupported `schema_version`, has an unknown or repeated key, a wrong type or a value outside its limits, `workctl` shall fail with a message naming the file, the branch and the offending setting or line, and shall not substitute a default. New claims, transfers, review claims and verification shall stop. Renewal, write checks, finishing, publication of a verified candidate and read-only views shall keep working.
- **WCTL-CFG-003**: `workctl` shall read the configuration only from the commit at the tip of the target branch, and during verification only from the base commit pinned by the review. A copy in a working tree, task branch or candidate shall never supply a rule. When a candidate contains a `workctl.toml`, verification shall require it to be valid and to name the current target. When a candidate removes the file, verification shall refuse it.
- **WCTL-CFG-004**: When `init --target <BRANCH>` runs, `workctl` shall require an existing local branch that is not a task branch and whose configuration, if any, is valid and does not name another branch, and record it in the local ledger. It shall refuse to change the target while a review lease is live or a publication is unfinished. The recorded target, or `main` if none was recorded, shall be the base of new task branches, the base of reviews, the branch advanced by publication, the ancestor required by `mark-done` and `gc-worktrees`, and the branch shown by the dashboard. The target branch, `main` and `master` shall be protected from `verify-write`, `gc-worktrees` and `doctor` pruning advice.
- **WCTL-CFG-005**: When `worktree_path` is set, `workctl` shall create new task checkouts there, relative to the primary checkout. It shall require a relative path with forward slashes, `..` only at the start, and `{id}` exactly once in the last segment. When the location is inside the repository and Git does not ignore it, claims shall be refused. A recorded checkout, or one noted by an interrupted first claim, shall keep its location when the setting changes.
- **WCTL-CFG-006**: When a claim or transfer commits, `workctl` shall store the lease length and protected files in force with the claim, and renewal and `verify-write` shall use them until the next claim. Claims without stored rules shall use the built-in ones. A review lease shall keep its own lease length and target branch.
- **WCTL-CFG-007**: When `protected_files` is set, it shall replace the profile's list. `workctl.toml` shall be protected under every configuration, including none.
- **WCTL-CFG-008**: When `config [--json]` runs, `workctl` shall show every effective setting with its source, the target branch, the commit it was read from and whether the checks are trusted, without changing anything. When `config --check` runs, it shall validate the current checkout's copy. When the target has no `workctl.toml` but the current checkout does, commands that apply the rules shall say on standard error that the copy is not in effect.
- **WCTL-CFG-009**: When the configuration is unusable, the shared evaluator shall add a `config` blocker to every task that is `ready` or expired, so that `claim`, `ready`, `explain`, `summary`, `recover`, `doctor` and the dashboard agree. `doctor` shall also report an invalid configuration as an error and untrusted or missing checks as warnings. `spec-check` and `exec-build` shall fail with the same reason and run nothing.
- **WCTL-CFG-010**: When the profile is `generic`, `workctl` shall run without Cargo or `just` installed, shall neither set nor record `CARGO_TARGET_DIR`, and shall refuse `spec-check` with an explanation. When `spec_check = false`, `spec-check` shall be refused likewise.
- **WCTL-CFG-011**: The setting `self_review` shall be `true` or `false`, and `true` in both profiles if it is absent. `integrate claim` shall use the value at the tip of the target branch (WCTL-INT-010).
- **WCTL-CFG-012**: The setting `disposable_files` shall be a list of globs with the limits of `protected_files`. If it is absent, it shall be `["target/**"]` in the `rust` profile and empty in `generic`. A list in the file shall replace that default. It shall apply only to files that Git ignores, in cleanup (WCTL-GC-005) and in the note about ignored files (WCTL-INT-011).

## Verification commands and trust

- **WCTL-TRUST-001**: When `integrate verify` would run commands from `workctl.toml`, `workctl` shall first require that the operator has approved exactly those commands in that order. Otherwise it shall run nothing, start no verification attempt, leave any earlier receipt unchanged and name `workctl trust`. When the commands in force are not approved, `integrate claim`, `integrate publish` and `summary` shall say in one line that verification will run nothing until the operator approves them, and name `workctl trust`. They shall not fail because of it, and shall not run or approve anything. When the candidate changes the list, `integrate verify` shall say so and that it runs the list from the pinned base.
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
| `disposable_files = ["dist/"]` | Refused, with `dist/**` as the suggestion. |
| `disposable_files` names a file that Git tracks | No effect. Tracked and untracked files are never disposable. |
| A ledger or claim from before this feature | Reads as built-in rules. Columns are added on the first command that writes. |

## Task leases and spec checks
- **WCTL-LEASE-001**: When `verify-write` executes on the target branch, `main` or `master`, `workctl` shall fail and block direct commits.
- **WCTL-LEASE-002**: When `claim` runs for a claimable task, `workctl` shall, while holding `workctl-lease.lock`, provision or verify the task's worktree at its recorded or configured location, install `.worktree-lease.json`, and then in one `BEGIN IMMEDIATE` transaction re-evaluate the task, increment `fence_token`, issue a lease of the configured length (30 minutes by default) and append `task_claimed`. When any step fails, ownership in the ledger shall be unchanged.
- **WCTL-LEASE-003**: When `reopen <ID> [--reason "..."]` executes on an `in_review` or `blocked` task, `workctl` shall atomically (inside `BEGIN IMMEDIATE`) set `state = 'ready'`, clear `agent` and `lease_expires_at` while preserving monotonic `fence_token`, `branch`, and `worktree_path`, append a `task_reopened` event with the reason, and reject tasks in `done`, `claimed`, or `ready` states. A live review also needs WCTL-HAND-004.
- **WCTL-LEASE-004**: When a claim or transfer succeeds, `workctl` shall issue a claim identity containing the fence and 128 random bits, return it only to that caller, and store it in the ledger without exposing it through any other command, event, lease file or dashboard view. When `heartbeat`, `finish` or `verify-write` runs, `workctl` shall require the caller's identity (`--claim` or `WORKCTL_CLAIM`) and reject a missing, malformed, superseded or unknown identity, even when the agent name matches.
- **WCTL-LEASE-005**: When a holder renews a lease that has already expired and has not been taken over, `workctl` shall renew it only if no dependency, scope or hotspot blocker exists at that moment. `finish` follows the same rule (WCTL-HAND-003).
- **WCTL-LEASE-006**: When a task is added, `workctl` shall require an ID that is a safe single path segment and does not collide with another ID when compared without case. When an existing ledger holds an unsafe or colliding ID, claim and recovery shall fail closed.
- **WCTL-LEASE-007**: When the ledger has never recorded a branch for a task and `task/<id>` exists with commits that the target branch lacks, the shared evaluator shall report a `recovery` blocker with the code `unrecorded_branch` that is not resumable, and `claim` shall refuse and list the newest ten of those commits with their number. `claim --adopt-branch` shall accept that blocker and no other, and record every such commit in `task_claimed` as `adopted_commits`. A branch without such commits, as an interrupted first claim leaves it, shall not block. A commit that somebody adds between the evaluation and the transaction shall make the claim fail with the ledger unchanged. Without a target branch, the comparison shall be with the HEAD of the checkout in which the command runs. Where the disk does not tell letter case apart, a branch whose name differs only in case shall count as the task's branch. Two such names for one branch shall stop the claim with the code `ambiguous_branch` only if one of them has commits that neither the target nor the branch that the claim continues has. The first line of the message shall be this reason. The steps that keep those commits before a name is deleted shall follow, with each command on a line of its own. `recover` shall then suggest `separate_branches`, which is to follow the steps and inspect the task again, and shall name a checkout only if there is one. When Git cannot read a branch or its commits, the code shall be `unreadable_branch`, and `recover` shall suggest `repair_branch` instead of a repair of the checkout.
- **WCTL-LEASE-008**: When another checkout of the repository has a HEAD that names no commit, whether Git is still creating it or it is damaged, `claim` and `init` shall go on as if it were not there. They shall not read it to find out whether the repository has a commit. When Git cannot list the worktrees, or `claim` cannot create one and nothing is at its place yet, any command shall try again for at least half a second before it fails, because Git also stops at the notes of a checkout that somebody is creating. It shall begin no attempt later than two seconds after the first, so that a failure that takes long is not repeated while the claim holds the lock. `doctor` shall go on to report a damaged one as unreadable.
- **WCTL-SPEC-001**: When `spec-check` executes, `workctl` shall verify that every `// @spec <ID>` annotation in `crates/**/*.rs` resolves to a spec ID defined in `docs/intent/**/*-specs.md`, unless the configuration turns spec checks off (WCTL-CFG-010).
- **WCTL-LOCK-001**: When `exec-build` runs a command, `workctl` shall hold an exclusive OS file lock on `<git-common-dir>/workctl-build.lock` for the command's duration. On Windows it shall complete a program name with the same endings as a configured check (WCTL-CHECK-001), so `npm` finds `npm.cmd`.

## Handoff

- **WCTL-HAND-001**: When `finish` runs and the task's checkout has staged, unstaged, untracked or unmerged changes, or a merge, rebase, `git am`, cherry-pick, revert or bisect in progress, `workctl` shall refuse, list every change and name `--allow-dirty`. With `--allow-dirty` it shall finish and record `uncommitted: [{"path", "changes"}]` in `task_finished`. The lease files shall never count. A cherry-pick or revert of several commits counts as in progress until its last commit is made. The kind of operation shall be recorded as `operation`. A checkout that no longer exists has nothing uncommitted. If Git still has it registered, `finish` shall accept it and say so, but only if the folder that contained it exists. Otherwise a drive may be missing, and it shall refuse. A checkout that cannot be read completely, or is not the task's checkout, shall be refused with no override. So shall a checkout that was moved away from its recorded place, if `finish` runs in it.
- **WCTL-HAND-002**: When `finish` runs and the task branch's commit is already in the target branch, `workctl` shall refuse and name `--allow-empty`. With `--allow-empty` it shall finish and record `empty: true` in `task_finished`. If there is no target branch yet, nothing is compared.
- **WCTL-HAND-003**: When the holder finishes a task whose lease has expired, `workctl` shall accept it only if no dependency, scope or hotspot blocker exists at that moment. Otherwise the message shall say what blocks it and name `workctl recover <ID>`. The task shall stay `claimed`.
- **WCTL-HAND-004**: When `reopen` runs on a task whose review is live, `workctl` shall require that review's identity (`--review` or `WORKCTL_REVIEW`), or `--force` with a non-empty `--reason`. It shall otherwise refuse and name the reviewer and the time left. `task_reopened` shall then also record `review_fence`, `reviewer` and `forced`. A live review without an identity shall need `--force`. Without a live review, `reopen` shall need neither.

### Handoff edge audit

| Case | Expected outcome |
| --- | --- |
| Only `.worktree-lease.json` or its temporary file is untracked | Finishes. |
| Ignored files, such as build output | Not listed. They were never going to be submitted. |
| One file is staged and edited again | Listed once, as staged and unstaged. |
| The checkout was removed after the last commit | Finishes. The commit is on the branch. |
| The folder was deleted, and Git still lists the worktree | Finishes and says that a moved folder could hold changes. |
| The folder that contained the checkout is gone too | Refused. It can be on a drive that is not connected. |
| The checkout was moved, and `finish` runs in it | Refused, with `git worktree repair` as the way back. |
| It was moved, has a detached HEAD, and `finish` runs elsewhere | Finishes and names the place that it did not inspect. |
| A file is written after the inspection | Not noticed. |
| A folder in the checkout cannot be opened | Refused, also with `--allow-dirty`. |
| The author forgot to commit, so the branch is still at its start | Refused as uncommitted work, or as empty if the checkout is clean. |
| The branch was merged into the target before `finish` | Refused as empty. `--allow-empty` accepts it. |
| Both overrides apply | Both are needed, and both are recorded. |
| The lease expired and nobody took over | Finishes. |
| The lease expired and an overlapping task was claimed since | Refused. The identity is still the current one, so it finishes once nothing blocks it. |
| `reopen --force` without `--reason` | Refused. |
| The review has expired or was released | Reopens without identity or `--force`. |

## Command output

- **WCTL-OUT-001**: When the reader of a command's output has gone, `workctl` shall finish the command's work and return the exit code it would have returned otherwise. When output fails for any other reason, such as a full disk, it shall report the failure.
- **WCTL-OUT-002**: When a claim or transfer has committed but its identity could not be written, `workctl` shall fail, name the task and its new owner, and explain how to regain the task. The message shall not contain the identity.
- **WCTL-OUT-003**: When `init`, `claim` or `recover --resume` shows a path to a person, `workctl` shall write `/` between folders, on Windows too. JSON output shall keep a path as the ledger has it. The text of the hook file shall not depend on this rule, because `workctl` recognizes its own hooks by their text.

## Questions to Git

- **WCTL-GIT-001**: While one process runs, `workctl` may use an answer of Git again only if nothing can change it meanwhile. These are the shared Git directory, the top of the checkout that the process was started in, and the content of an object that is named by its full ID, such as `workctl.toml` in one commit. It shall look up which commit a branch is at each time it needs to know. It shall never keep a failure, or the answer that there is no repository.

## Ledger format

- **WCTL-VER-001**: When `version --json` runs, `workctl` shall print `version` and `ledger_format`, the number of the ledger format it writes, without needing a repository. `version` and `--version` shall print the one line `workctl <version>`.
- **WCTL-VER-002**: When a command opens a ledger whose `PRAGMA user_version` is higher than its own format, `workctl` shall refuse before it reads or writes a table, name both numbers and `workctl update`, and leave the ledger unchanged. This applies to commands that only read, the dashboard and `gc-worktrees` as well.
- **WCTL-VER-003**: When a command that may write opens a ledger with a lower number, `workctl` shall add what is missing and set the number in one transaction, so that the upgrade happens completely or not at all. A ledger that has the current number and lacks a column shall get it as well. The first format is 1. The number 0 shall mean a ledger from before the number existed. A command that only reads shall accept a lower number and change nothing. `status`, `context`, `ready`, `explain`, `summary`, `timeline`, `doctor`, `integrate status`, `verify-write` and `recover` without `--resume` only read. Without a ledger they shall fail, name `workctl init` and create nothing, except that `verify-write --hook` follows WCTL-HOOK-002.
- **WCTL-VER-004**: When several commands that may write open a new ledger at the same moment, all of them shall succeed. One that finds another one creating it shall wait as in WCTL-INT-012, also where SQLite refuses without waiting. A command that only reads shall treat a ledger without tables as missing, because somebody is still creating it or could not finish. If a command was killed during its first write to a new ledger, and SQLite has to undo that write, a command that only reads shall fail, name `workctl init` and change nothing. In each of these cases, the next command that may write shall complete the ledger.

| Case | Expected outcome |
| --- | --- |
| A new ledger is created | It has format 1. |
| A ledger with number 0 is opened by `ready` | Read as before. The number stays 0. |
| The same ledger is opened by `claim` | Missing columns are added and the number becomes 1. |
| Two processes upgrade it at the same moment | Both succeed. |
| Sixteen processes run `init` in a new clone at the same moment | All succeed. |
| `ready` runs while another command is creating the ledger | It fails and names `workctl init`, or shows the tasks if the ledger is complete by then. |
| `init` fails or is killed before the tables exist | Commands that only read name `workctl init`. The next `init`, `add` or `claim` completes the ledger. |
| The ledger has format 2 and this copy writes 1 | Every command that opens the ledger is refused. `version` and `update` still work. |
| Another copy raises the number while `integrate verify` runs its checks | The result cannot be recorded. The ledger is unchanged. |
| A copy from before the number, such as 0.1, opens a ledger with format 1 | Not refused, because that copy does not look at the number. It can write claims without the fields that newer copies rely on. |

## Recovering interrupted work

- **WCTL-REC-001**: When `recover <ID> [--json]` runs without `--resume`, `workctl` shall report the previous owner, fence, expiry, expected and observed checkout and branch, HEAD, staged, unstaged, untracked and unmerged counts, lease file status, blockers, a state digest and a suggested action, without changing the ledger, index, working tree, lease file or refs. JSON output shall carry `schema_version`.
- **WCTL-REC-002**: When a `ready` or expired task has a checkout with uncommitted or untracked changes, or a merge, rebase, `git am`, cherry-pick, revert or bisect in progress, the shared evaluator shall report a `recovery` blocker and the status `recovery_required`. `claim` shall refuse and leave the changes, lease file and ownership untouched. An absent checkout or a clean, verified checkout shall not block.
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
- **WCTL-GC-002**: When evaluating a worktree for garbage collection, `workctl` shall classify it as eligible only when all of the following hold: (1) it is not the primary worktree, not the caller's current worktree, and not checked out on the target branch, `main` or `master`; (2) it is an unlocked, existing linked worktree whose `task/<slug>` branch matches a registered task in `workctl.db` in state `done`, at the path the ledger recorded for that task (WCTL-GC-004); (3) that task has no open integration lease (`phase IN ('claimed', 'checking', 'verified')`) in `integration_leases`; (4) `git status --porcelain` excluding `.worktree-lease.json` is empty and Git could open every folder; (5) its branch commit is an ancestor of the target branch; and (6) its contents allow removal (WCTL-GC-005, WCTL-GC-006).
- **WCTL-GC-003**: When `gc-worktrees --apply` executes, for each eligible worktree `workctl` shall inspect it again (WCTL-GC-007), remove `.worktree-lease.json` if present, remove the worktree with `git worktree remove <path>`, never with `--force`, delete the local merged branch with `git branch -d <branch>` or, when the target branch is not checked out, atomically at the commit found merged, append an auditable `worktree_gc` event recording the removed path and branch inside `BEGIN IMMEDIATE`, and run `git worktree prune` if at least one worktree was removed. It shall keep the branch, and say why, if another worktree has it checked out or needs it for a rebase or bisect in progress. The report shall have one line for each worktree: `REMOVED`, with a `problem` line if a later step failed, `FAILED` with what is known to be left, or `SKIPPED`. The event shall record problems as `problems`, a checkout that was removed only in part as `incomplete`, and one whose rest is not known as `unknown`. A failure shall not stop the others, and the command shall then exit with a failure.
- **WCTL-GC-004**: When a worktree is on a done task's branch but at another path than the one recorded for the task, `workctl` shall skip it with the reason `not the checkout recorded for task <ID>`. It shall also skip one whose task has no recorded path.
- **WCTL-GC-005**: When a worktree contains ignored files that are neither lease files nor match `disposable_files` in the configuration in force, `workctl` shall skip it with the reason `contains <N> ignored file(s)` and list each on its own line as `  ignored | <path>`. With `--include-ignored` it shall be eligible if nothing else stands in the way, the dry run shall list the same files, and `worktree_gc` shall record them as `ignored_files`. If the configuration cannot be read, nothing shall count as disposable.
- **WCTL-GC-006**: When a worktree contains another worktree or Git repository, contains a junction or a link to a directory on Windows, contains a submodule or a mount point of another file system, has files that Git was told not to compare (assume-unchanged or skip-worktree), has a name in several spellings of which Git tracks only one, or cannot be read completely, `workctl` shall skip it and name what stands in the way. The same shall apply if the folder is not the worktree that Git has registered there. No option shall override that. The search shall look inside ignored folders too and shall never follow a link or junction.
- **WCTL-GC-007**: When `gc-worktrees --apply` removes a worktree, `workctl` shall take `workctl-lease.lock` for that worktree alone, and repeat every check of WCTL-GC-002 and the check of the ledger format with fresh data immediately before the removal. If a check fails now, or the worktree is not the same as in the first evaluation, it shall skip that worktree with the reason and go on with the others. A program that writes into the checkout between this inspection and the removal is not noticed.

### Worktree GC edge audit

| Case | Expected outcome |
| --- | --- |
| A done task's checkout contains `.env`, ignored by Git | Skipped, and `.env` is listed. `--include-ignored` removes it and records its name. |
| It contains `target/` in the `rust` profile | Eligible. |
| It contains `node_modules/` in the `generic` profile | Skipped until the repository lists `node_modules/**` in `disposable_files`. |
| Someone added a worktree by hand for a task branch at another path | Skipped. workctl did not make it. |
| A worktree of another branch lies inside the checkout, in an ignored folder | Skipped, also with `--include-ignored`. |
| A junction in the checkout points to a folder elsewhere | Skipped on Windows. The folder behind it is not opened. |
| A symbolic link on Linux or macOS | Removed as a link. Its target is untouched. |
| A folder of the same file system is bound into the checkout with `mount --bind` | Not recognized, because it looks like an ordinary folder. |
| A file appears between the evaluation and the second inspection | The second inspection finds it. The checkout is kept. |
| Another process writes a file after the second inspection | Not noticed. The file can be deleted with the checkout. The task is `done`, so nobody should work there. |
| A task is claimed while cleanup runs | The claim waits for the lock, which is free between two checkouts. |
| Another program keeps a file of the checkout open on Windows | `FAILED`, with what is known to be left. The branch stays, and the command exits with a failure. |
| The branch is also checked out elsewhere | The checkout is removed. The branch stays, and the report says why. |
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

- **WCTL-SUM-001**: When `summary` executes, `workctl` shall print a read-only compact dashboard and shall not modify task rows, integration leases, or the event log. The dashboard shall contain one `states` line with counts for `ready`, `claimed`, `in_review`, `done`, and `blocked` plus their total. It shall list every active task lease, defined as `state = claimed` with `lease_expires_at` strictly greater than the current epoch second, ordered by task id, showing agent, fence token, remaining TTL in seconds, branch, and worktree path, using `-` when agent, branch, or worktree path is absent. It shall list every open integration lease whose phase is `claimed`, `checking`, or `verified`, ordered by task id, showing agent, integration fence, phase, and remaining TTL in seconds, or `EXPIRED` when `expires_at` is less than or equal to the current epoch second. Released and published integration leases shall be omitted, and a missing `integration_leases` table shall produce an empty integration section. It shall list the ready queue using the same claimability rules as `ready` (task state `ready` or an expired claim, every dependency `done`, and scope disjoint from every active claim), ordered by task id, tagging each row `READY` or `EXPIRED-RECLAIMABLE` and showing segment and title. It shall list every task with a `recovery` blocker under `recover`, ordered by task id, showing the reason code, previous agent, fence and change counts. When a section has no rows, that section shall print `(none)`. When the configuration is unusable, it shall also print one `config` line with the reason. When a task has a warning (WCTL-READY-004), it shall also print one `warn` line for each. When the checks in force are not approved, it shall also print one `checks` line that says so and names `workctl trust` (WCTL-TRUST-001). It shall print one `review` line for every task that is `in_review` and that nobody reviews at the moment, and one `blocked` line with the number of tasks in state `ready` that cannot be claimed now. These two lines and `config`, `warn` and `checks` shall be absent when there is nothing to say.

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
- **WCTL-READY-002**: When `ready [--all] [--task <ID>] [--json]` or `explain <ID> [--json]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one read snapshot without mutating the database, creating missing database files, migrating schemas, acquiring write locks, expiring leases, or creating worktrees. Without flags, `ready` shall preserve the compact claimable-only text format. If no task is claimable, it shall also say how many tasks in state `ready` are blocked, name `ready --all`, and list the tasks that wait for a review; `--all`, `--task <ID>`, and `explain <ID>` shall expose state, dependency (ID and current state), overlapping active scope lease (conflicting task ID, lease kind, agent, fence, remaining TTL, and overlapping scope patterns), and hotspot lock contention blockers; `--json` shall produce deterministic JSON ordered by task ID, blocker identity, and overlapping scope patterns.
- **WCTL-READY-003**: When another task holds an expired task lease (`lease_expires_at <= now`), an expired integration lease (`expires_at <= now`), a closed integration lease (`released` or `published`), or a stale integration lease (`task_fence` mismatch or task not `in_review`), the authoritative readiness evaluator and `claim` shall not treat it as an active scope or hotspot blocker, and `claim` allow/deny outcomes shall match the evaluator's `claimable` verdict 1-to-1. If the ledger is damaged and a field of a closed integration lease cannot be read, that shall stop no command that only looks for open ones. If it is an open one, the command shall fail.
- **WCTL-READY-004**: When a task in state `ready` or `claimed` overlaps the scope of a task that is `in_review` and has no live review, the shared evaluator shall add a warning, unless the first task depends on the second. A warning shall not change `claimable`, `status` or `blockers`. `claim`, `ready`, `explain`, `summary` and `doctor` shall show it with the ID of the task in review and the overlapping scopes. The JSON of a task in `ready` and `explain`, and the document of `claim --json` and `recover --resume --json`, shall have a list `warnings`, empty if there is none, of objects with `kind: "in_review_overlap"`, `task_id`, `agent`, `overlaps` (as in a `scope` blocker) and `detail`. `doctor` shall report the finding `in_review_overlap` as a warning.
- **WCTL-READY-005**: When a command that does not hold `workctl-lease.lock` finds a problem with a task's checkout or branch, and a claim is creating that checkout, or the task has had another state or fence in the ledger since the command read it, the command shall report no `recovery` blocker. It shall report a `state` blocker whose detail says that somebody is claiming the task and to look again, and the status `blocked`. `recover` shall suggest `wait`. A claim counts as creating the checkout while the lock is held and its note for that task exists. To find out, the command shall neither wait for the lock nor create a file. The note of an interrupted claim alone shall not count.
- **WCTL-READY-006**: When `explain <ID>` or `ready --task <ID>` runs, `workctl` shall inspect no other checkout than that of the task, and shall give the same verdict about it as `ready --all`.

### Readiness & blocker edge audit

| Case | Expected outcome |
| --- | --- |
| Task is `ready` with all deps `done`, disjoint scopes, and no hotspot conflict | `claimable = true`, `status = "ready"`, empty `blockers`; `claim` succeeds. |
| Task is `claimed` with `lease_expires_at <= now`, deps `done`, and no active conflicts | `claimable = true`, `expired = true`, `status = "expired_reclaimable"`, empty `blockers`; `claim` succeeds and increments `fence_token`. |
| Task depends on an incomplete (`ready`, `claimed`, `in_review`, `blocked`) or missing task | `claimable = false`; `dependency` blocker reports exact upstream task ID and current state (`missing` if unregistered); `claim` rejects. |
| Task's `scope_paths` overlap another task with an active unexpired claim lease | `claimable = false`; `scope` blocker reports conflicting task ID, `lease_kind = "task"`, holder agent, fence, positive TTL, and all overlapping scope pairs; `claim` rejects. |
| Task's `scope_paths` overlap another `in_review` task with a live open integration lease | `claimable = false`; `scope` blocker reports conflicting task ID, `lease_kind = "integration"`, integrator agent, integration fence, phase, positive TTL, and overlapping scope pairs; `claim` rejects. |
| Task's `scope_paths` overlap an `in_review` task that nobody is reviewing | `claimable = true` with one `in_review_overlap` warning. `claim` succeeds and prints it on standard output. |
| The task depends on that task in review | No warning. The `dependency` blocker already orders them. |
| Someone then claims the review | The warning becomes a `scope` blocker. |
| An existing `task/<id>` branch has commits that nobody claimed | `claimable = false` with the `recovery` blocker `unrecorded_branch` (WCTL-LEASE-007). |
| Another agent's first claim of the task is still writing files into the checkout | `status = "blocked"` with one `state` blocker that says to look again. Nothing under `recover` in `summary`. |
| Another agent claimed the task and changed a file after the ledger was read | The same. |
| That claim was interrupted, and nobody holds the lock | The checkout is judged as it is. |
| Task has `allow_hotspot = true` and another `allow_hotspot = true` task holds an active task or integration lease (even with disjoint scopes) | `claimable = false`; `hotspot` blocker reports conflicting task ID, lease kind, holder agent, fence, and positive TTL; `claim` rejects. |
| Conflicting task's claim lease or integration lease is expired (`<= now`), closed (`released`/`published`), or stale (`task_fence` mismatch / reopened) | Not treated as an active conflict; `claimable = true` when no other blocker exists; `claim` succeeds. |
| Task itself is `claimed` (active), `in_review`, `done`, or `blocked` | `claimable = false`; `state` blocker reports current state (and holder/TTL when active); `blocked` tasks also surface any dependency, scope, or hotspot blockers. |
| A `blocked` task also has an incomplete dependency and live scope/hotspot conflicts | Dashboard state and details retain the same dependency/scope/hotspot identities as readiness explanations; the existing state field continues to show `blocked` (`WCTL-DASH-004`). |
| `ready` / `explain` runs against a legacy DB without `integration_leases` or before `workctl init` | Legacy DB reads cleanly with zero migrations; missing DB fails cleanly without creating `workctl.db`. |
| Repeated `ready --json` / `explain --json` invocations against a populated DB | Output ordering is deterministic and `PRAGMA data_version` / row contents / event count remain unchanged. |

## Read-only workspace & ledger diagnostics (`workctl doctor`)

- **WCTL-DOC-001**: When `doctor [--json] [--strict]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one consistent read snapshot without mutating the database, creating a missing database file, migrating schemas, creating or removing worktrees, or acquiring SQLite or Cargo build write locks.
- **WCTL-DOC-002**: When `doctor` inspects a workspace and task ledger at observation epoch `now`, `workctl` shall run three deterministic (`BTreeMap`/`BTreeSet` sorted) diagnostic checks: (1) **Dependency DAG integrity** detecting missing/unknown dependency IDs, dependency cycles via deterministic graph traversal, and `done` tasks whose existing declared dependency is not `done`; (2) **Worktree hygiene** inspecting `git worktree list --porcelain -z` and task state to report `prunable_done_worktrees` (clean linked worktrees belonging to `done` tasks), `dirty_worktrees` (existing worktrees with uncommitted or untracked changes other than `.worktree-lease.json`), `unreadable_worktrees` (existing worktrees that Git could not inspect completely), and `missing_active_worktrees` (`claimed` or `in_review` tasks whose recorded `worktree_path` does not exist on disk); and (3) **Lease & review health** reporting `expired_claimed_leases`, `expired_integration_leases` (open integration leases with `expires_at <= now`) and `in_review_overlap` (WCTL-READY-004). It shall also list `unintegrated_in_review_tasks` (`in_review` tasks with no active unexpired open integration lease matching `task_fence`), for information only: every task waits for a reviewer at some point, so that is no finding.
- **WCTL-DOC-003**: When emitting diagnostic results, `workctl doctor` shall produce a deterministic `DoctorReport` (human-readable text by default, or JSON with `--json`) containing `schema_version`, `healthy` (`error_count == 0 && warning_count == 0`), `error_count`, `warning_count`, structured `dag`, `worktrees`, `leases` and `config` sections, and structured `findings`. `schema_version` shall be `2`. Reports without it are version 1 and had a finding `lease_unintegrated_in_review` for every entry of `leases.unintegrated_in_review_tasks`. Missing dependencies, dependency cycles, `done` tasks with incomplete dependencies, unreadable worktrees and missing active worktrees shall be classified as errors; worktree hygiene warnings and lease/review health issues shall be classified as warnings. An invalid configuration shall be an error, and untrusted or missing checks a warning (WCTL-CFG-009). When `--strict` is specified and `error_count > 0`, `workctl doctor` shall print the full report and exit with a non-zero exit status; otherwise it shall exit with status `0`.
- **WCTL-DOC-004**: When `doctor` runs, it shall report every task with a `recovery` blocker as `lease_recovery_required` and every `claimed` task whose lease file is missing, unreadable or disagrees with the ledger as `lease_file_mismatch`, both as warnings. Inspection shall not refresh or rewrite any Git index.
- **WCTL-DOC-005**: `doctor` shall not report a fault that exists only while another command works:
  - A checkout that a claim is creating, or that was completed after `doctor` read the list of worktrees, shall be left out. Git keeps a checkout locked and without an index until its files are there. If nobody holds `workctl-lease.lock` and it is still like that, `doctor` shall report it in `unreadable_worktrees`, with a reason that says to look again and that, if this stays, its creation was interrupted or it was made with `--no-checkout --lock`.
  - A checkout that is gone when `doctor` has looked at all of them shall be left out, because somebody was removing it. One that is still being removed at that moment can be reported once as changed or unreadable. Repeating `doctor` clears that.
  - A lease file shall not be reported if the task has had another state or fence in the ledger since `doctor` read it, or if it is `ahead` or unreadable while somebody holds that lock.
  - When the checkout of the target branch has changes and a publication still has to update it, the finding `worktree_dirty` shall say so, and to look again.

### Doctor edge audit

| Case | Expected outcome |
| --- | --- |
| Clean repo with valid DAG, clean worktrees, approved or built-in checks, and live/ready tasks | `healthy = true`, `error_count = 0`, `warning_count = 0`, empty `findings`; exits `0` with or without `--strict`. |
| Task depends on an unknown/unregistered task ID | Reported in `dag.missing_dependencies` as an `error`; `healthy = false`; `--strict` exits non-zero. |
| Dependency cycle (self-loop, 2-node, or multi-node cycle) | Canonicalized cycle starting at smallest task ID reported in `dag.dependency_cycles` as an `error`; diamond DAGs produce zero cycles; `--strict` exits non-zero. |
| `done` task declares an existing dependency whose state is not `done` | Reported in `dag.done_with_incomplete_dependencies` as an `error`; `--strict` exits non-zero. |
| Clean linked worktree belongs to a `done` task (only `.worktree-lease.json` untracked) | Reported in `worktrees.prunable_done_worktrees` as a `warning` and not in `dirty_worktrees`; `--strict` exits `0` when `error_count == 0`. |
| Worktree has modified, staged, or untracked files other than `.worktree-lease.json` | Reported in `worktrees.dirty_worktrees` as a `warning`; not reported in `prunable_done_worktrees`. |
| Git cannot inspect a worktree completely | Reported in `worktrees.unreadable_worktrees` as an `error`. The rest of the report is still produced; `--strict` exits non-zero. |
| A claim is creating a checkout | No finding about it. |
| `git worktree add` was killed, or somebody runs it by hand at this moment | `worktree_unreadable`, with the advice to look again. |
| A checkout was made with `git worktree add --no-checkout --lock` and has no index yet, for example to set up a sparse checkout | The same, every time, until it has an index or is unlocked. Git leaves it in the same state as an interrupted creation, so the reason names both. |
| Somebody locked a complete checkout that has changes | `worktree_dirty`, as without the lock. |
| `claimed` or `in_review` task's recorded `worktree_path` was removed from disk | Reported in `worktrees.missing_active_worktrees` as an `error` without crashing `git status` on the missing directory; `--strict` exits non-zero. |
| `claimed` task has `lease_expires_at <= now` (or absent) | Reported in `leases.expired_claimed_leases` as a `warning` with `reclaimable` flag matching `readiness.rs`. |
| `in_review` task has no active open integration lease (none, released, stale `task_fence`, or expired) | Listed in `leases.unintegrated_in_review_tasks`. No finding, and `healthy` is not affected. |
| Open integration lease (`claimed`, `checking`, or `verified`) has `expires_at <= now` | Reported in `leases.expired_integration_leases` as a `warning`; closed (`released`/`published`) leases are omitted. |
| Legacy DB without `integration_leases` table | Reads cleanly with zero schema migration; `in_review` tasks report as `unintegrated_in_review_tasks`. |
| `doctor` runs before `workctl init` (no `workctl.db`) | Exits non-zero with `workctl init` hint and creates zero database files. |
| Repeated `doctor` invocations against a populated DB | Deterministic output order; `workctl.db` mtime, row contents, and event count remain unchanged. |

## Read-only event timeline & throughput statistics (`workctl timeline`)

- **WCTL-LOG-001**: When `timeline [<ID> | --task <ID>] [--agent <NAME>] [--event <KIND>] [--limit <N>] [--stats] [--json]` executes, `workctl` shall open `workctl.db` strictly read-only (`SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`) inside one consistent read snapshot without mutating the database, creating a missing database file, migrating schemas, or acquiring SQLite write locks. When `workctl.db` is missing or uninitialized, or when `--limit 0` is supplied, `workctl` shall fail closed with a clear error message and a non-zero exit status without creating or modifying `workctl.db`. `<ID>` shall mean the same as `--task <ID>`, and both together shall be refused.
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

- **WCTL-SETUP-001**: When `init` runs where Git finds no repository, `workctl` shall create one in the current directory only after the user agrees, either at a prompt or with `--create-repo`. Without a terminal and without that flag it shall change nothing, fail, and tell the caller to ask the user. When Git reports any other problem with the repository, `workctl` shall fail and shall not create one. Other commands outside a repository shall fail and name `init`. `--create-repo` below the top of an existing repository is WCTL-SETUP-008.
- **WCTL-SETUP-002**: When `init` runs in a repository in which no ref has a commit, `workctl` shall create one empty commit on the branch given by `--target`, or else on the current branch, and shall leave the index, untracked files and hooks alone. It shall say that existing files are not committed. If Git knows no author, the commit shall be made by `workctl <workctl@localhost>` and the user told how to set one. If that branch is not `main`, it shall become the target. A repository with any commit shall get none, and a claim in one without commits shall fail and name `init`. The HEAD of another checkout shall not count (WCTL-LEASE-008).
- **WCTL-SETUP-003**: When `init`, `claim` or `recover --resume` runs, `workctl` shall make sure that `<git-common-dir>/info/exclude` ignores `.worktree-lease.json` and its temporary file, keeping what the file already contains. It shall not change a tracked file. A failure shall be reported without failing the command.
- **WCTL-SETUP-004**: When `init` runs without `--target`, none was recorded, and there is no local branch `main`, `workctl` shall say so and show the command that chooses another branch.
- **WCTL-SETUP-005**: When an installer finishes, it shall name every other `workctl` that it finds on `PATH` and say which one a new terminal will run.
- **WCTL-SETUP-006**: When the Windows installer adds its directory to the user's `PATH`, it shall put it first. If it is there already but further back, it shall move it to the front and keep the order of the rest.
- **WCTL-SETUP-007**: When the installer for macOS and Linux adds its directory to a shell profile, it shall use a file that the shell already reads. It shall not create `~/.bash_profile` while `~/.profile` or `~/.bash_login` exists, because Bash would stop reading that file.
- **WCTL-SETUP-008**: When `init --create-repo` runs in a folder that is inside a repository but not its top, `workctl` shall change nothing, fail, name the top of that repository and say that `init` without the option uses it.

## Commit hook

- **WCTL-HOOK-001**: When `init --hook` runs, `workctl` shall install a `pre-commit` hook that runs `verify-write --hook`, in the folder that Git uses for hooks. The hook shall start the copy of workctl that installed it, or `workctl` from `PATH` if that copy is gone. If there is neither, it shall refuse a commit in a checkout with a lease file or on a `task/*` branch, and let any other commit pass with a note, because the hook also runs for people who do not use workctl. A hook that workctl wrote and that nobody has edited since shall be brought up to date. Any other existing `pre-commit` hook, including a link, shall stay unchanged, and `init` shall print the line to add to it. When the folder that Git uses for hooks is outside this clone's Git directory, also through a link, it can belong to other repositories or be tracked, so `init` shall write nothing there and print a line that suits a shared file. For a folder that husky generates, it shall name the file that people edit, `.husky/pre-commit`. In all these cases `init` shall succeed. When `core.hooksPath` is relative, Git looks for the folder in each checkout. If the hook therefore does not run in task checkouts, `init` shall say so and show the command that changes this without exposing another value of the setting.
- **WCTL-HOOK-002**: When `verify-write --hook` runs in a checkout that belongs to no task, it shall succeed and print nothing. A checkout belongs to a task if it is at a path recorded for one, is on a branch recorded for one, or has a lease file. In such a checkout `--hook` shall change nothing about `verify-write`, whatever state the task is in, except that a refusal starts with `commit refused:` and the reason, and also names the task and `workctl recover <ID>`. Without a ledger, a commit shall pass unless the checkout has a lease file, and nothing shall be created. If the ledger exists but cannot be read, the commit shall be refused, and the message shall name `git commit --no-verify` for a checkout that belongs to no task.
  When `verify-write` runs in a task's checkout with a detached HEAD, with or without `--hook`, it shall accept the commit as a merge candidate only if the task is `in_review`, no rebase or bisect of its branch is in progress, and HEAD or the commit that is being merged contains the submission. While a review of the task is live, the caller shall also hold it (`--review` or `WORKCTL_REVIEW`). No claim identity shall be needed, because nobody holds a claim then. The files shall not be compared with the scope here, since a candidate also brings what landed on the target; `integrate verify` and `integrate publish` compare them. For a task in any other state, the message shall say how to get back to its branch. When Git would refuse to switch, because a merge, rebase, `git am`, cherry-pick or revert is in progress, a refusal that asks for a switch shall first say how to end that.
  Git does not run `pre-commit` for a merge that completes without a conflict. It runs `pre-merge-commit`, which `workctl` does not install. A clean merge of another branch therefore never reaches this check, and is compared with the scope only at the review (WCTL-INT-005).
- **WCTL-HOOK-003**: When `init` runs without `--hook` and no hook of workctl is installed, it shall say on standard output that commits are not checked and name `workctl init --hook`.
- **WCTL-HOOK-004**: When `verify-write --hook` looks for the task of a checkout, it shall ask Git for the list of worktrees only if the ledger has a relative path that it has to compare. Such a path counts from the primary checkout, and only older ledgers have one. If Git cannot give that list, the commit shall be refused as in WCTL-HOOK-002.

| Case | Expected outcome |
| --- | --- |
| A person commits on `main` in the primary checkout | Passes. The hook is not about their work. |
| An agent commits outside its scope with plain `git commit` | Refused by the hook. |
| An agent that lost its task commits in the old checkout | Refused. Its identity belongs to an earlier fence. |
| An agent commits to the task's branch after `finish` | Refused. The task is `in_review`. The message explains how to prepare a merge candidate. |
| An integrator resolves a merge of the target into the submission on a detached HEAD in the task's checkout | Passes. The review compares the result with the scope. |
| The same while somebody else's review is live | Refused without that review's identity. |
| `git commit --amend` on that detached HEAD replaces the submission | Not noticed by the hook, because Git does not tell it. `integrate claim` refuses the candidate, which no longer contains the submission. |
| A merge that Git completes without a conflict | The hook does not run, because Git starts `pre-commit` only for `git commit`. The review sees the result. |
| `WORKCTL_CLAIM` is not set in a task's checkout | Refused, and the message names it. |
| The clone has no ledger | Passes. Nothing is created. A checkout with a lease file is refused. |
| The copy that installed the hook is gone and `PATH` has no other | Refused in a checkout with a lease file or on a `task/*` branch. Any other commit passes with a note. |
| The hook runs with `GIT_DIR` and `GIT_INDEX_FILE` set by Git | They select the commit that is being made. |
| `git commit --no-verify` | Not checked here. The review compares the commit with the scope (WCTL-INT-005). |
| `init --hook` runs twice | One hook, and the second run says that it is there. |
| Somebody edited the hook that workctl wrote | It is left alone like any other hook. |

## Updates

- **WCTL-UPD-001**: When `update` runs, `workctl` shall replace only a copy that has `update.json` beside it. It shall install a downloaded binary only if its SHA-256 equals the one in the release's `SHA256SUMS`, it starts, and it names the expected version. A copy with a signing key shall also require WCTL-UPD-011. Any failure shall leave the installed version in place.
- **WCTL-UPD-002**: When an update replaces the binary, `workctl` shall keep the replaced one as `workctl-previous`. `update --rollback` shall swap the two, and shall also work when it is run from `workctl-previous`.
- **WCTL-UPD-003**: When `update --to <VERSION>` or `update --rollback` succeeds, `workctl` shall stay on that version until `update --unpin`. Before the first step of a swap, `workctl` shall write the change to `update.json` in one step, as `change: {"action", "version", "sha256"}`, where `action` is `update`, `to` or `rollback`. `update` shall take that record away only after it has told the user the result, and an automatic update when its swap is complete. An unsuccessful swap that was undone leaves no record. If the process dies in between, the pin shall count as soon as a later `update` action finds the recorded binary in place (WCTL-UPD-006).
- **WCTL-UPD-004**: While automatic updates are on and no version is pinned, `workctl` shall look for a new version after a successful `init` or `finish`, at most once in 24 hours, and install it only if it is in the same series: the same minor version before 1.0, the same major version after. It shall announce a version of another series without installing it. Automatic updates shall be off until the user turns them on, and shall never change the result of the command they follow. If an interrupted `--to` or `--rollback` is on record, an automatic update shall install nothing and say what was found. No other command except `update` shall use the network for workctl itself.
- **WCTL-UPD-005**: When an update replaces the binary, `workctl` shall move `workctl-previous` aside as `workctl-older` instead of deleting it. It shall delete `workctl-older` only after the new binary is in place, and shall put both back if any step fails. If only the deletion fails, the update has succeeded and WCTL-UPD-006 deletes the file later. On Windows, a copy that still runs shall be renamed to `workctl-old-<time>-<pid>` and deleted by a later update. A binary with the same content as the installed one shall not be swapped in, because WCTL-UPD-006 tells an open swap by two equal copies.
- **WCTL-UPD-006**: When any `update` action starts, and before an automatic update, `workctl` shall first finish or undo a swap that was interrupted, so that `workctl` exists and `workctl-previous` is the copy that ran before it. If `workctl` and `workctl-previous` have the same content, the new binary is not in place yet: `workctl` shall undo the swap and shall not delete `workctl-older`. The repair shall also work from `workctl-previous` and `workctl-older`, shall say what was repaired, and shall run only while it holds `update.lock`. `update --check` shall skip the repair while another process holds that lock. After the repair, `workctl` shall compare the SHA-256 of `workctl` with a change on record (WCTL-UPD-003), say whether that change is finished or did not happen, and apply its pin if it is finished. Then:
  - A record of `update` shall be closed, except that a following `--rollback` first uses it.
  - A record of `--to` or `--rollback` shall stay until the command is repeated, another version is installed, `--unpin` runs, or `--rollback` is refused as below. `--check`, `--auto`, a refused `update` and an automatic update shall not close it.
  - When `--rollback` is repeated and the interrupted one is in place, the command shall succeed without going one step further.
  - When `--rollback` follows a change that did not happen, it shall fail, change no binary and name the version that `workctl` is, because that is already the version from before. A repeated `--rollback` that had not happened shall go on.
  - When there is no record, because an older version of workctl made the change, and the files do not tell whether it was a rollback, `--rollback` shall fail and name both ways on.
- **WCTL-UPD-007**: When `update --to` or `update --rollback` is about to install a binary, `workctl` shall ask it for `version --json`. If its `ledger_format` differs from the one of the running copy, or it reports none, the command shall say so and what it means for ledgers that this copy has already written. It shall not refuse.
- **WCTL-UPD-008**: When an automatic update runs after a command, all of it, including the programs it starts, shall end within 30 seconds. It shall stop waiting after 20 seconds, so that the rest is left for ending those programs and what they started. At the limit `workctl` shall stop those programs, leave the installed version in place and try again at the next interval.
- **WCTL-UPD-009**: When `update` writes a temporary file, its name shall contain the process ID, so that two actions at once cannot use each other's files. Files that a dead process left behind shall be deleted by a later update. Files of `--check`, which can run beside another action, shall be deleted only when they are more than an hour old.
- **WCTL-UPD-010**: When `update.json` cannot be read or parsed, every `update` action shall fail and name the exact file, the problem and the way out: correct it, or run the installer again. The commands before an automatic update shall not be affected.
- **WCTL-UPD-011**: When the running copy was built with a public key in `crates/workctl/release-key.pub`, `workctl` shall install only from a release whose `SHA256SUMS` has a valid minisign signature by that key in `SHA256SUMS.minisig`. A missing or wrong signature shall be refused and shall leave everything unchanged. `update --check` installs nothing, so it shall show a refused signature in its report and succeed. Only debug builds shall accept another key, through `WORKCTL_FIXTURE_RELEASE_KEY`.
- **WCTL-UPD-012**: When the running copy was built without a key, `update` shall work as in WCTL-UPD-001 and say that the download was checked for damage only, and `update --auto on` shall be refused with the reason. If automatic updates were already on, nothing shall be installed automatically.

| Case | Expected outcome |
| --- | --- |
| The process dies at any step of the swap | The next `update` action, from whichever copy is left, restores a working `workctl` and the right `workctl-previous`. |
| On Linux or macOS, the process dies after the current binary got its second name and before the new one replaced it | `workctl` and `workctl-previous` are the same file. The next `update` action removes the second name and moves `workctl-older` back to `workctl-previous`, so `--rollback` still reaches the version from before. |
| The same on the first update, when there is no `workctl-older` | `workctl-previous` is removed. `--rollback` says that there is no previous version. |
| The process dies after the new binary is in place and before `workctl-older` is deleted | The two binaries differ, so only `workctl-older` is deleted. |
| The process dies during a repair | The files are in one of the known states again, and the next `update` action goes on from there. |
| The new binary cannot be renamed into place | The installed and the previous copy are where they were. |
| `--rollback` dies after the new binary is in place, and is run again | It reports that the rollback is finished and pinned. It does not go back to the version it came from. |
| `--to` dies before the swap, and `--check` runs | It says that the version was not installed, and keeps the record. |
| After an interrupted `--rollback` that is in place, `--unpin` runs and then `--rollback` | A new rollback. The record is gone, so it changes the version once more. |
| `update --check` runs while another update downloads | Both finish. |
| `update --check` runs while another update is between two steps of the swap | It repairs nothing, because that swap is not interrupted. |
| `finish` runs without a connection, or with one that hangs | `finish` has already succeeded and returns within 30 seconds. |
| The release server serves a changed binary with matching checksums | Refused by a copy with a key. |
| `--to` installs a version from before `version --json` | It says that this version reports no ledger format. |

## Working on workctl with workctl

- **WCTL-SELF-001**: When `cargo run --locked --example self_install` runs in any checkout of this repository, it shall build the commit at the tip of the target branch, not the current checkout, and install the result as `workctl` in `<git common dir>/bin`, also while the old copy runs. The ledger names the target branch, which is `main` if nobody chose one. In a clone without a ledger, the command shall require the name as its argument. If the ledger names another branch than the argument, the command shall refuse. The build shall be for the system that Cargo runs on, whatever target the caller's environment or Cargo settings name. Before the swap, the command shall back up the ledger, if there is one, and then make the old copy `workctl-previous`, so that a run that is stopped at any point leaves the old copy under one of the two names. If the build fails, the new copy does not answer `version --json`, or it could not read the ledger, the old copy shall stay in place. If the copy in place was already built from that commit, the command shall build and install nothing. After an installation, and also when there was nothing to install, the copy in place shall bring a hook that `init --hook` wrote up to date. `scripts/workctl` and `scripts/workctl.cmd` shall start the installed copy, and act in their own checkout when the current folder is in no repository. In a checkout that Git cannot read, they shall stop. If there is no copy, they shall name the command that builds one.
- **WCTL-SELF-002**: The integration tests and examples shall start every child process without the `WORKCTL_*` and `GIT_*` variables of their own environment, except those that the test sets. They shall pass when started from a claimed task, a Git hook or `integrate verify`.
- **WCTL-SELF-003**: Continuous integration shall run `config --check` on this repository's `workctl.toml`, and every check that this file lists. `AGENTS.md` shall name the same checks.
