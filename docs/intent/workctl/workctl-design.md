# `workctl` Low-Level Design (LLD)

`workctl` enforces multi-agent workstream isolation, fenced worktree leases, Hotspot file protection, authoritative read-only readiness evaluation, read-only ledger/worktree/lease diagnostics, read-only event timeline and throughput queries, `@spec` linkage verification, and cross-worktree build serialization. A tracked `workctl.toml` adapts it to repositories that do not use Rust. Operators inspect the shared queue through `workctl ready`, `workctl explain`, `workctl summary`, `workctl dashboard`, `workctl doctor`, `workctl recover`, and `workctl timeline`.

## Storage & Concurrency
- Shared SQLite WAL database at `<git-common-dir>/workctl.db` (`tasks` and append-only `events` tables).
- All state mutations execute inside `BEGIN IMMEDIATE` transactions. A command that finds the write lock taken waits up to 60 seconds and then says that another command is still writing. Commands that only read do not upgrade an older ledger, and never wait for a writer once the ledger is in WAL mode. While the first command switches a new ledger to that mode, they can wait for up to 5 seconds.
- Monotonic `fence_token` lets `verify-write` refuse a commit from an agent whose task was taken over. The refusal works only where `verify-write` runs, by hand or as a hook.
- `block` releases the scope in the ledger alone. The checkout, including its lease file, stays as evidence for a fresh claim or recovery. A ready task can also be blocked. Its event names the agent who set it aside.
- Review bounce-backs transition `in_review` (or `blocked`) tasks back to `ready` via `workctl reopen`, clearing `agent` and `lease_expires_at` while preserving `fence_token`, `branch`, and `worktree_path` so the next `claim` reuses the existing worktree with a fresh incremented `fence_token`.
- `PRAGMA user_version` holds the ledger format. See *Ledger format*.
- Lease transfers (`claim` and `recover --resume`), cleanup, `init --target`, the first commit of `init` and the installation of the hook serialize on `<git-common-dir>/workctl-lease.lock`. They wait up to 60 seconds for it. The operating system releases the lock if the process dies.
- Every Git command runs with replacement objects and grafts switched off, so a clone cannot show workctl another history than the one that it publishes. Programs that workctl starts, such as checks, never get `WORKCTL_CLAIM` or `WORKCTL_REVIEW`.
- Starting Git takes time, above all on Windows. An answer is used again only if it cannot change while the process runs: where the shared Git directory and the current checkout are, and the `workctl.toml` of one commit, which is kept under the full ID of that commit. Where a branch is gets looked up every time, because others publish meanwhile and the dashboard runs for days. Failures are not kept.
- Build serialization locks `<git-common-dir>/workctl-build.lock` via `std::fs::File::lock`.
- Under the `rust` profile, build and verification subprocesses run with a deterministic, checkout-isolated `CARGO_TARGET_DIR` so concurrent or sequential worktrees never reuse another checkout's Cargo artifacts.

## Refusing and overriding

A command that finds something it cannot vouch for refuses and says what it found. A person can override most refusals with an option. The option is recorded in the event history, and everything it let through is listed there by name. The refusals without an override are those where a mistake could not be undone, or where an option would remove the point of the check. An override is a statement in the history, not a permission: workctl cannot tell who gives it.

| Refusal | Override | Recorded in |
| --- | --- | --- |
| `integrate verify`, `integrate publish`: a path outside the task's scope | `verify --allow-out-of-scope "<REASON>"` | `integration_verify_started`, `integration_verified`: `out_of_scope` |
| `integrate verify`, `integrate publish`: a protected file without `--hotspot` | none | |
| `finish`: uncommitted changes, or a merge, rebase, `git am`, cherry-pick, revert or bisect in progress | `--allow-dirty` | `task_finished`: `uncommitted`, `operation` |
| `finish`: the commit is already in the target | `--allow-empty` | `task_finished`: `empty` |
| `finish`: the checkout cannot be read, is another one than recorded, or was moved | none | |
| `reopen`: someone else's live review | `--force --reason "<TEXT>"` | `task_reopened`: `forced`, `reviewer`, `review_fence` |
| `claim`: commits on a branch that the ledger never recorded | `--adopt-branch` | `task_claimed`: `adopted_commits` |
| `gc-worktrees`: ignored files | `--include-ignored` | `worktree_gc`: `ignored_files` |
| `gc-worktrees`: another worktree or repository inside, a submodule, a junction or mount point, files that Git was told not to compare, an unreadable folder | none | |

Two things only warn. Overlap with a task that waits for a review does not mean that anything is wrong, and ignored files in a candidate checkout are normal. A refused command exits with status 1 and leaves the ledger as it was. A command that only warns exits with status 0 and prints the warning on standard output.

## Ledger format

A binary that does not know a column cannot keep the rule behind it. An older copy, reached by a rollback or by another `PATH`, would write a claim without the fields that a newer copy relies on. The ledger therefore carries a number in `PRAGMA user_version`, `LEDGER_FORMAT` in `db.rs` is the number that a binary writes, and every command refuses a higher one. The number rises when an older version would misread or damage the ledger, not with every new column.

An upgrade is one transaction, and the number is set in the same one. The number is checked again before every entry in the history, because a verification can run for hours while another copy upgrades the ledger.

A new ledger is an empty file at first. Then it is switched to WAL mode, and then it gets its tables and its number in one transaction. SQLite does not apply its busy timeout to all of the switch. It reads the ledger and then asks for the write lock while it still holds the read lock. If another connection has the write lock at that moment, both could wait for each other, so SQLite returns `SQLITE_BUSY` at once. `open_db` therefore repeats the switch with short pauses for as long as a command waits for the write lock. Until the tables exist, a command that only reads treats the ledger as missing.

The number cannot protect a ledger from copies that do not look at it. Some builds from before the first release are like that, and call themselves 0.1.0 or 0.2.0. They ignore it and can open and change a new ledger, and some of them write claims without the fields above. That is why `update --to` and `--rollback` ask the other binary for `version --json` and say so when it reports no format.

Format 1 is the format of this work. Its columns:

| Column | Contents |
| --- | --- |
| `integration_leases.review_token` | The review identity. It counts only if its fence is the fence of the review. |
| `integration_leases.self_review` | 1 if the reviewer has held the task, 0 if not, empty for reviews of older versions. |
| `integration_leases.allowed_reason`, `allowed_paths` | The reason and the JSON list of paths that the last verification accepted outside the scope. Cleared by a new claim or attempt. |

## First-time setup

`setup.rs` does what used to be manual. It never stages, commits or edits a file that belongs to the user. The aim is one command for a person, `workctl init`, and one sentence for each agent.

- **Repository.** `init` asks before it runs `git init`. Agents usually have no terminal, so they get an error that tells them to ask the user and names `--create-repo`. Only Git's own "not a git repository (or any of the parent directories)" counts as missing. A broken `.git` file or a repository with an untrusted owner stays an error, because a new repository would hide the real one.
- **First commit.** Worktrees need a commit to start from. It is built with `commit-tree` from the empty tree instead of `git commit`, so staged files are not swept in and hooks do not run. Committing the user's files is their decision: they may include secrets.
- **Lease files.** The ignore rule is in `<git-common-dir>/info/exclude`, which all worktrees of a clone share and nobody has to commit. `claim` and `recover --resume` add it too, for clones that an older version set up.
- **Checks.** Without a `workctl.toml`, a review runs `just check` and `just test`, which few projects have. So `init` asks which command proves that the project works, and `starter.rs` commits the answer. Three choices behind that:
  - *The answer is the approval.* Whoever types the command has read it, so there is no digest to copy. A command that `init` finds is only a suggestion until somebody accepts it, and one that arrives with a clone is shown and needs a yes. Agents have no terminal. They are told to ask the user, and `--check` carries the answer. As with `trust --accept`, workctl cannot tell who gave it.
  - *It is committed.* Only the copy on the target branch counts, so a file that waits for a commit would be one more step. The commit is built from the tree of the tip plus this one file, with `mktree` and `commit-tree`. Nothing staged is swept in, and no hook or signature applies. The branch moves last, so a failure leaves at most a file that the user can commit. It is not undone, because by then the file or its entry in the index could be somebody else's. If the branch is not checked out, or something is unfinished, `init` says so and leaves it to the user.
  - *Commands are read without a shell.* `&&` separates two checks. Everything else that a shell would act on is refused, because it would reach the program as plain text, or split a word where nobody meant it.
- **Guide.** `workctl guide` prints what an agent has to know. It is part of the binary and not a file that `init` writes, so it always describes the copy that runs, and nobody has to update it.
- **Commit hook.** See the next section.
- **Which copy runs.** The installers name every other `workctl` on `PATH`. On Windows the installer's directory goes to the front of the user's `PATH`. The system's `PATH` still comes first, which only a message can help with.

## Commit hook

`verify-write` protects nothing if nobody runs it. `init --hook` installs a `pre-commit` hook that does. It is a choice, because hooks also affect the person who works in the clone. At a terminal, `init` asks.

**Where it applies.** In hook mode a checkout that belongs to no task passes, so the commits of people go on as before. A checkout belongs to a task if the ledger recorded its path or its branch for one, or if it has a lease file.

**What it asks.** On the task's branch it wants a claimed task, the identity of the claim, and staged files inside the scope. Three cases differ:

| Case | Rule |
| --- | --- |
| The holder merges the target branch | Files that are staged exactly as on the target do not count. Others changed them, and they were reviewed. |
| The task is `in_review` and its branch is checked out | Refused, because a commit would change what was submitted. |
| The task is `in_review` and HEAD is detached | Accepted as a merge candidate if it contains the submission. A live review also needs its identity. |

An integrator can therefore resolve a conflict with the target in the task's checkout. The files are not compared with the scope at that moment, because a candidate also has what landed on the target since. The review compares it with its base.

**Whose hook it is.** The first lines carry a digest of the rest. With it, workctl recognizes a hook that nobody has edited and updates it. Any other hook stays as it is, and `init` prints the line to add. It also writes nothing into a hook folder outside this clone's Git directory: a global `core.hooksPath` would put the check into every repository of that person. A relative `core.hooksPath` makes Git look in each checkout, so `init` says when the hook does not run in task checkouts, and how to change that.

**Which copy it starts.** The one that installed it, because `PATH` can lead to another one. If that copy is gone, the one on `PATH`. If there is none, the script can see only the lease file and the name of the branch. It refuses where one of them says that this is a task, and lets everybody else commit with a note.

**What it cannot do.** `git commit --no-verify` skips it. Git does not run `pre-commit` for a merge, rebase, cherry-pick or revert that completes without a conflict. For a clean merge it runs `pre-merge-commit`, which workctl does not install. If somebody merges another branch into the task's branch that way, only the review compares the result with the scope. A push is not checked. The hook also cannot see that `--amend` replaces a commit. The review is what decides in the end, because it compares the finished candidate with the scope.

## Repository configuration

Choices that differ between repositories live in one tracked file, `workctl.toml`, at the repository root. A repository without the file gets the built-in `rust` profile, which is how workctl behaved before the file existed.

```toml
schema_version = 1
profile = "generic"
target_branch = "develop"
worktree_path = "../wt-{id}"
lease_minutes = 45
protected_files = ["package.json", "package-lock.json"]
checks = [["npm", "run", "lint"], ["npm", "test"]]
self_review = false
disposable_files = ["node_modules/**", "dist/**"]
```

| Setting | Without it: `rust` | Without it: `generic` |
| --- | --- | --- |
| `schema_version` | required, `1` | required, `1` |
| `profile` | required | required |
| `target_branch` | the branch the file was read from | the same |
| `worktree_path` | `../wt-{id}` | `../wt-{id}` |
| `lease_minutes` | `30` | `30` |
| `protected_files` | the built-in list | none |
| `checks` | `just check`, `just test` | none, and verification refuses to run |
| `spec_check` | `true` | `false`, and `true` is refused |
| `self_review` | `true` | `true` |
| `disposable_files` | `target/**` | none |

The `rust` profile also keeps the checkout-isolated `CARGO_TARGET_DIR` for verification and `exec-build`. The `generic` profile leaves the environment alone.

Unknown keys, repeated keys, wrong types and values outside their limits are errors that name the file, line and setting. Nothing falls back to a default because it was wrong.

### Which copy counts

**The copy committed at the tip of the target branch, and no other.** `config.rs` parses text. `rules.rs` is the only place that decides where the text comes from, and it reads it out of Git's object store, never from a working tree.

- A task branch, a task checkout and a review candidate are all writable by the agent whose work is being judged. If any of them supplied the rules, the agent could unprotect a file, extend its lease or replace the checks with a command that always passes.
- The target branch changes only by publication or by the operator. A configuration change is therefore reviewed under the old rules and applies to everyone once it lands.
- An uncommitted edit in the operator's own checkout has no effect either, so every worktree of the repository sees the same rules at the same moment.

Verification reads the rules from the *base commit pinned by the review*, not from the moving branch. Publication requires the target to still be at that commit, so the checks that ran are the checks in force.

A candidate may change `workctl.toml`. Verification then also requires the candidate's copy to be valid and to name the current target, because landing a broken file would block every new claim. A candidate that deletes the file is refused: landing it would silently return the repository to built-in rules. The operator can still remove it directly.

`workctl.toml` is always a protected file, whatever the file itself says.

**Finding the target branch.** The file names the target branch, but it can only be found by already knowing that branch. The operator breaks the circle once with `workctl init --target develop`, stored in the local ledger. Until then the target is `main`. If the file on the target names another branch, nothing is guessed: commands that need the rules stop and say which command to run.

### Trusting commands

`checks` are commands that arrive with a clone or a merge. workctl does not run them until the operator has seen them.

- `workctl trust` prints the commands at the tip of the target branch and a digest of them. It runs nothing.
- `workctl trust --accept <DIGEST>` records approval if the commands still have that digest. A change between looking and accepting is refused.
- The approved commands themselves are stored in the ledger, inside the Git directory. They are not tracked, pushed or cloned. Verification compares the commands it is about to run with the stored ones, argument by argument. Any difference, including order, needs approval again. Only the latest approval counts.
- `workctl trust --revoke` withdraws it.
- The built-in `just check` and `just test` come from workctl and need no approval, as before.
- A merge that changes the list ends the approval. `integrate publish`, `integrate claim` and `summary` say so in one line, because the next reviewer would otherwise find out only when `integrate verify` refuses a finished candidate. If the candidate itself changes the list, `integrate verify` says that it runs the one from the pinned base.

Commands are lists of arguments. workctl starts the program directly and adds no shell. A program name containing `/` is resolved inside the candidate checkout. Any other name is looked up on `PATH`, on Windows with the usual `.exe`, `.cmd` and `.bat` endings so that `npm` works everywhere, and never in the current directory.

**What trust does not cover.** It covers the command, not what the command goes on to read. A task branch can edit the script behind `npm test`, just as it can edit a `justfile`. Reviewing that is the reviewer's job. Trust is also cooperative: workctl cannot tell the operator from an agent that runs `workctl trust` on the same account.

### Changing the configuration while work is in progress

- **A claim keeps the rules it started with.** Lease length and protected files are stored with the claim. Renewal and write checks use them, so neither a stricter list nor a broken file on the target can stop an agent from finishing. The price is that a newly protected file is enforced from the next claim on.
- **A checkout stays where it is.** The path recorded for a task wins over `worktree_path`. The new location applies to tasks that have no checkout yet.
- **An interrupted first claim is still found.** Before creating a worktree, `claim` writes the chosen path to `<git-common-dir>/workctl-provision/wt-<id>`. If the process dies before the ledger records the path and the setting then changes, the next claim finds the note and continues there. The note only says where to look. The directory must still pass every identity check.
- **A review keeps its lease length and target.** The target branch is stored with the review.
- **The target cannot move under a publication.** `init --target` is refused while a review lease is live or a publication has not finished updating its checkout.
- **An invalid file blocks new ownership only.** `claim`, `recover --resume`, `integrate claim` and `integrate verify` need the rules and stop. So do `spec-check` and `exec-build`, whose behavior depends on the profile. Renewal, write checks, finishing, inspection, publication of an already verified candidate and every read-only view keep working. The operator repairs the file on the target branch.

The shared evaluator reports an unusable configuration as a `config` blocker on every task that could otherwise be claimed, so the CLI and the dashboard give the same answer. `doctor` reports it as an error, and untrusted or missing checks as a warning.

`workctl config` shows every effective setting and where it came from. `workctl config --check` validates the copy in the current checkout before it is committed. If a checkout contains a `workctl.toml` while the target has none, commands that would have used it print a note that it is not in effect.

## Claim identity

A fence number says which claim is current. It does not say who is asking: fences are printed by `status`, stored in the lease file and easy for a stale agent to read back. Agent names are reused all the time. So every claim also carries an identity.

- `claim` and `recover --resume` print a claim identity such as `f2-6b1f...`: the fence, then 128 random bits. It is shown to the claimant once, in text output or `--json`.
- The ledger keeps the current identity in `tasks.claim_token`. No command, event, lease file or dashboard view prints it again.
- `heartbeat`, `finish` and `verify-write` require it through `--claim` or the `WORKCTL_CLAIM` environment variable. A Git hook inherits the variable from the process that ran `git commit`, so the original client keeps its own identity even when the checkout has a new owner.
- The embedded fence lets a rejection say precisely what happened: "you hold fence 1, fence 2 now belongs to agent-b". The rejection never contains the current identity.

A review has an identity of the same kind, `r1-9c04...`, for the same reason: `integrate status` prints the reviewer's name and the fence. `integrate claim` shows it once, and `heartbeat`, `release`, `verify` and `publish` need it through `--review` or `WORKCTL_REVIEW`. So do `reopen` during a live review, unless it is forced, and the hook for a merge candidate during a live review. It stays valid after publication, so that an interrupted `publish` can be repeated. A review from before review identities can only be released with its fence, or expire. `ReviewArg` in `integration_identity.rs` reads and compares it, also for `reopen`.

This is identity between cooperating clients, not authentication. Anyone who can open the SQLite file can read the column. A client that loses its identity waits for the lease to expire and recovers the task like anyone else.

Some commands need no identity, because nobody holds anything at that moment or because a person has to be able to use them at any time: `init`, `add`, `trust`, `claim`, `recover`, `reopen` without a live review, `gc-worktrees` and `mark-done`. `mark-done` also works during a live review and closes it, because the merge that it reports has already happened.

A holder whose lease expired without being taken over can still renew it, but renewal rechecks dependencies, scope and hotspot conflicts first, because another task may have been claimed in the meantime. `finish` follows the same rule. Otherwise two overlapping tasks could reach the review, and the second would find out only when its candidate no longer merges.

## Handoff

`finish` says that the commit on the task branch is the work. Two mistakes make that wrong, and both looked like success: the agent forgot to commit, or committed somewhere else. So `finish` inspects the checkout with the same code as `recover` and compares the branch with the target.

| Checkout | `finish` |
| --- | --- |
| Clean, or only lease files and ignored files | goes on |
| Changes, or a merge, rebase, `git am`, cherry-pick, revert or bisect in progress | refuses and lists them; `--allow-dirty` |
| Removed with `git worktree remove` | goes on, because nothing is uncommitted |
| Deleted, and Git still has it registered | goes on and says that a moved folder could hold changes |
| Missing together with the folder that contained it | refuses, because a drive may not be connected |
| Moved away, and `finish` runs inside it | refuses until it is moved back |
| Unreadable, or not this task's checkout | refuses, because nobody can say what would be left behind |

The inspection happens before the transaction, and the branch is read inside it. If the branch has moved in between, `finish` refuses. A file that is written in between is not noticed, and neither is one that is written a moment after `finish`. Ignored files are not listed. A moved checkout is noticed only if `finish` runs in it, if Git was told about the move, or if its HEAD is detached.

`reopen` takes a task away from its reviewer. A blocked task needs an answer in `--reason`. A submission without a live review needs no identity. With one it needs the reviewer's identity, or `--force` and a reason that the reviewer can read in the history.

## Recovering interrupted work

An agent can stop at any moment and leave staged edits, further unstaged edits and untracked files in its checkout. The lease expires. The work is still valuable, and nobody has looked at it yet.

**One decision.** `readiness.rs` stays the only place that decides whether a task can be claimed. It now also receives what `checkout.rs` observed on disk for every task that is `ready` or has an expired lease. A checkout that is absent or clean does not block. Anything else adds a `recovery` blocker, and the task becomes `recovery_required` in `ready --all`, `explain`, `status`, `summary`, `doctor` and the dashboard. `claim` uses the same verdict and refuses without touching anything.

**Inspect.** `workctl recover <ID> [--json]` is read-only. It reports the previous owner, fence and expiry, the expected and observed checkout, branch and HEAD, the counts and names of changed files, blockers and a suggested action. It also computes a *state* digest over HEAD, branch, index entries, any merge or rebase in progress and the contents of every changed or untracked file. Git runs with optional locks off, so inspection does not even refresh the index.

**Transfer.** `workctl recover <ID> --resume --agent <NAME> --fence <N> --state <DIGEST> --reason <TEXT>` hands the checkout over in place. The caller must present the fence and the state it inspected. If either changed, nothing is transferred. Nothing is ever reset, cleaned, stashed or committed.

### Which directory is it?

The expected checkout is the recorded path, or `worktree_path` resolved from the *primary* checkout for a first claim (`../wt-<id>` unless configured), no matter which worktree the command runs in. Before trusting an existing path, `checkout.rs` requires all of the following:

- the task ID is a safe single path segment and no other task maps to the same path;
- the path is a real directory, not a symbolic link or junction, and its `.git` is a regular file;
- Git reports that path as the top level, with this repository's common directory;
- Git's own registration points back at this path, as a linked worktree;
- the task branch is checked out there, and not somewhere else;
- `.worktree-lease.json` is a regular file or absent.

Identity is established with `git rev-parse` before `git status` runs, so configuration from an unrelated repository is never exercised. A failed check produces a specific code and an unsafe checkout cannot be claimed or resumed.

A path that Git still has registered but that is missing from disk also fails closed, since it may be a moved directory or an unmounted drive. The operator's explicit answer is to move it back and run `git worktree repair` in it, or `git worktree remove` for that path. The second one also deletes the index of the checkout, with work that is only staged there, so the message first shows how to look at it. `git worktree prune` would drop every missing checkout at once. When Git has no record of the path either, there is nothing left to protect and an ordinary claim recreates the checkout from the task branch.

### Sequence

SQLite can make its own update atomic. It cannot include Git or the filesystem in that transaction. The order is chosen so that the ledger is the last thing to change:

1. Take `workctl-lease.lock`.
2. Inspect the checkout and evaluate the task. Stop here on any blocker, fence mismatch or state mismatch.
3. For a first claim, note the chosen path under `workctl-provision/`, then create the worktree.
4. Write the next lease to `.worktree-lease.json.tmp`, flush it, and rename it over `.worktree-lease.json`.
5. In one `BEGIN IMMEDIATE` transaction, evaluate the task again, confirm that the checkout still matches step 2, move ownership to the next fence, store the new identity and append the audit event.
6. Print the new identity.

| Interrupted after | What is left | What to do |
| --- | --- | --- |
| 1 to 3 | Ledger, lease file and work unchanged. A new worktree may exist and is clean. | Run the same command again. |
| 4, before or after the rename | The lease file may name the next fence. The ledger still names the previous owner. No write check passes, because the two disagree. `recover` and `doctor` report the lease file as `ahead`. | Run the same command again. The state digest ignores the lease file, so it still matches. |
| 5, before commit | As above. SQLite rolls back. | Run the same command again. |
| 5, after commit | The transfer is complete, but the identity was never printed. | Wait for the lease to expire, then recover it with the new fence. |

**What others see meanwhile.** `git worktree add` takes a moment. At first the HEAD of the new checkout names no commit, and `git rev-list --all` fails in the whole repository, because it reads the HEAD of every checkout. So workctl asks with `--single-worktree`, which leaves the others out. Taking the lock before that question would not be enough: people create checkouts without workctl, and a damaged one stays like that. Then Git writes the files, and the index last, so until the end everything looks changed.

Two more moments stop Git itself. `git worktree list` and `git worktree add` read Git's notes about every checkout, and fail if one is still empty or if the lock of a new checkout disappears between two steps. That is rare, but it would hit any command in the repository, a commit with the hook and a publication included. So workctl tries again for two thirds of a second before it reports such a failure. Git stops there before it does anything slow. A failure that takes longer than two seconds has another reason, for example a filter that cannot reach its server, and is not repeated, because other claims wait for the lock meanwhile.

Commands that only read do not take the lock, so that they never wait and never hold up a claim. They look first, and only if something is wrong do they ask whether it is somebody else's work in progress. The note from step 3 says whose checkout is being created, and the lock says whether that claim is still running. A claim that is over has changed the ledger, so the last question is whether the task has moved on since it was read. In this order, no claim falls between two questions. The answer is then a `state` blocker that says to look again, not a `recovery` blocker.

A first claim can also meet a `task/<id>` branch that workctl never recorded. If it has no commits that the target lacks, it is what an interrupted claim leaves behind, and the claim goes on. If it has, somebody made them, and they would become part of the submission. The evaluator then reports `unrecorded_branch`, and `--adopt-branch` accepts it. `--adopt-branch` does not accept uncommitted work: such a checkout must be committed or cleaned by hand first.

On Windows and macOS, `Task/app-1` and `task/app-1` are one file in Git's directory and can still be two entries in its packed list. workctl asks the disk whether it tells the two apart and then treats them as one branch. If both exist with commits that would get lost, it stops with `ambiguous_branch`. The blocker's `detail` has the reason on its first line and the commands that keep the commits on the lines below, so that every surface shows both without rules of its own. Only the suggested action of `recover` has one, because its usual advice is about the checkout, and there the branches are the problem.

When step 5 fails without a crash, the previous lease file is put back. When two operators present the same fence, the lock orders them. The second finds a newer fence and gets a stale-state error.

**What this cannot do.** A process that ignores workctl can still write into the checkout. The checks in step 5 narrow that window. They do not close it. The same is true for an agent that lost its task and is still running in the same folder: its commits are refused by the hook, if there is one, but its edits land beside those of the new owner. Stop the old process before you resume its task.

## Checkout-isolated Cargo build targets

This section applies to the `rust` profile. Under `generic`, `CARGO_TARGET_DIR` is neither set nor recorded.

`workctl` binds Cargo build outputs to the active checkout's canonical root path whenever it spawns verification (`workctl integrate verify`) or locked build commands (`workctl exec-build`):

- By default, the checkout base target directory is `<canonical-checkout-root>/target` (stripped of Windows `\\?\` verbatim prefixes so Cargo, linkers, and shell runners accept the path cleanly).
- When `WORKCTL_CARGO_TARGET_ROOT` is set to a non-empty directory, the checkout base target directory is `<canonical-shared-root>/<sanitized-leaf>-<fnv1a64-hex>`, where the 64-bit FNV-1a hash is computed over the canonical checkout root path (case-folded on Windows, case-sensitive on Unix). Two distinct worktrees always map to distinct directories even if they share a leaf name or share `WORKCTL_CARGO_TARGET_ROOT`, while repeated runs in the same checkout deterministically reuse that checkout's incremental cache.
- `workctl integrate verify` always exports the checkout base target directory as `CARGO_TARGET_DIR` to every spawned verification subprocess, overriding any ambient `CARGO_TARGET_DIR` (as well as global Cargo configuration) and recording `cargo_target_dir` in verification audit event JSON alongside the existing fields.
- `workctl exec-build` preserves an ambient `CARGO_TARGET_DIR` only when it resolves to the active checkout's base target directory or a subdirectory within it; otherwise (unset, blank, relative path escaping the target root, another worktree's target directory, or an external shared directory) `exec-build` overrides `CARGO_TARGET_DIR` with the active checkout's base target directory.

## Local integration

*Main* below stands for the configured target branch.

Integrators sharing a Git common directory can review different tasks at the same time. A separate per-task lease pins the reviewed task revision and fence, candidate commit, current local main commit, owner, expiry and a monotonically increasing integration fence. Claim, renewal, release and verified publication are recorded in the task history. The candidate must contain the submission and the captured base. Concurrent checks use independent clean worktrees. They do not take the build lock, which only `exec-build` holds.

`workctl finish` records the submitted branch tip in the task history. For submissions made with older clients, the queue preserves the earliest recorded review tip, or pins the current tip on first review access if there is no historical revision. Moving a pinned branch requires reopening and resubmitting the task.

`workctl integrate verify` runs the checks in force at the pinned base (`just check` and `just test` unless configured) on the pinned candidate, verifies its checkout before and after each command, and records the checks, the configuration's object ID and, under the `rust` profile, `cargo_target_dir` in the verification audit events. Untrusted or missing checks, and paths that the task may not change, are refused before an attempt starts, so an earlier receipt survives the refusal. The newest verification attempt owns the result. Starting another attempt invalidates the previous receipt.

Publication admits a verified live lease under a SQLite writer lock. A local Git ref transaction checks the submitted branch and expected main commit while advancing main and recording a pending checkout. When main is checked out, the publisher updates its files and index before recording completion in the queue. A retry resumes from the pending checkout or an already-landed commit. Conflicting local edits remain available for the operator to resolve. A failed Git ref comparison leaves the task in review.

### Preparing a merge candidate

If the target branch still is where the task started, or the task's branch contains it, the submission itself is the candidate. Otherwise somebody has to merge the two. That is the integrator's work, not the author's: the submission stays what the author handed over.

1. In the task's checkout, `git switch --detach <SUBMISSION>`. The branch keeps pointing at the submission, which the review requires.
2. `git merge <TARGET>`, resolve conflicts and commit. The hook accepts the commit (WCTL-HOOK-002).
3. `workctl integrate claim <ID> --agent <NAME> --candidate HEAD` pins it. Then `verify` and `publish` run in this checkout.

If the target moves again before `publish`, the review can only be released. The next candidate merges the new target.

### What a candidate may change

`verify-write` runs in the author's checkout and can be skipped. The review is the last place where the scope can be enforced, so `verify` compares the trees of the pinned base and the pinned candidate, and `publish` compares them again. The base is the current target, so work that has already landed is not counted.

Both use `scope::violations`, the function behind `verify-write`, with the protected files in force at the pinned base. It compares each path exactly as Git reports it and normalizes only the globs. Trimming a path or turning `\` into `/` would accept a file from a folder that only looks like the right one. It returns a `Violation` for each path: `Protected`, which nothing overrides, or `OutOfScope`, which the reviewer can accept with a reason. The accepted paths are stored with the review and `publish` accepts no others.

`mark-done` is used after somebody merged by hand. It cannot refuse what has already landed, so it reports and records. To know what the submission changed, it needs the target as it was before: the base of a review of this submission from before the merge, or the first parent of the merge commit that brought it in. After a fast-forward without a review there is neither. The same is true if the target was merged into the work and then fast-forwarded to the result, because the target is not the first parent of that merge. `mark-done` then compares nothing, not even with the protected files. It says so, records `scope_check: "unknown"` and completes the task (WCTL-INT-007). A guess could blame the task for the work of others, or call it clean when it is not.

Ignored files are not part of a candidate, but its checks can read them. A test can pass because of a file that nobody else has. Requiring a checkout without ignored files would throw away every build cache, so `verify` counts them, apart from disposable ones, and says so.

Names are statements. `self_review` records that the reviewer used a name that has held the task. An agent that reviews its own work under another name is not detected.

**The write lock.** SQLite lets one process write at a time, and others wait up to 60 seconds. Publication must hold that lock while it moves the branch and updates a checkout of it, so that nobody else can take over the review in between. Everything that can be done earlier, such as finding out what the candidate changed, is done earlier. With a very slow hook or a very large checkout, Git can still need longer than the others wait. They then fail with a message, and nothing is lost: the command can be repeated, and a lease that expired meanwhile can be renewed if nothing conflicts with it.

The queue coordinates trusted integrators who share this repository's Git common directory and SQLite database. Independent clones have independent queues. The `--agent` name identifies a participant in the audit history. Assignment of publication authority remains an operator decision.

## Worktree garbage collection

`workctl gc-worktrees [--apply]` reclaims completed sibling task worktrees and their merged local `task/*` branches without risking active, unreviewed, dirty, or unmerged work.

- Default execution (without `--apply`) operates strictly read-only: it opens `workctl.db` in read-only query mode (when present), enumerates worktrees via `git worktree list --porcelain -z`, inspects working-tree status via `git status --porcelain=v1 -z`, checks merge ancestry via `git merge-base --is-ancestor`, and prints every eligible and skipped worktree with its exact skip reason while making zero filesystem, Git, or database mutations.
- A worktree is eligible for removal only when every safety invariant holds: it is a linked (non-primary) unlocked non-prunable worktree, it is not the active current working tree and not checked out on the target branch, `main` or `master`, its checked-out `task/<slug>` branch matches a registered task in `workctl.db` with `state = 'done'`, that task has no open integration lease (`phase IN ('claimed', 'checking', 'verified')`) in `integration_leases`, its working tree has no uncommitted or untracked changes other than `.worktree-lease.json`, and its branch commit is already an ancestor of the target branch.
- Apply mode (`--apply`) removes `.worktree-lease.json` if present, removes the worktree via `git -c core.longpaths=true worktree remove <path>` (without `--force`; the setting keeps Git on Windows from stopping halfway in a deep folder), deletes the merged local branch via `git branch -d <branch>` (or, when the target branch is not checked out anywhere and `branch -d` would compare with the wrong branch, an atomic ref deletion at the commit that was just found merged), appends a `worktree_gc` event to `events` inside `BEGIN IMMEDIATE` recording the removed path and branch. It does not run `git worktree prune`, which would also drop the records of other checkouts that are only missing for now.

Cleanup deletes files, so it needs more than a clean `git status`:

- **The recorded path.** A branch name does not say who made a checkout. Only the checkout at the path that the ledger recorded for the task is workctl's to remove. It must also be the worktree that Git has registered there: an ordinary folder whose `.git` file names an entry of this repository that points back at it. Two clones side by side use the same paths by default, and neither removes the checkout of the other.
- **Ignored files.** `git status` is silent about them and `git worktree remove` deletes them. An `.env` or a local database exists nowhere else. Files that match `disposable_files` can be produced again. Anything else keeps the checkout until someone says `--include-ignored`.
- **What else is inside.** `git worktree remove` deletes a worktree or repository that lies in an ignored folder, and on Windows it can follow a junction and delete what is behind it. The search looks at every entry without following links and stops at the first problem. A bare repository, a submodule, a mount point, and files marked assume-unchanged or skip-worktree count as well, because Git would delete them or hide a change in them. There is no override, because the person can remove the obstacle. The search opens every folder once, which takes about two seconds for 100,000 files in 2,000 folders.
- **The moment.** The evaluation of many checkouts takes time. The same inspection runs again for each checkout immediately before its removal, and anything that differs keeps the checkout. The second inspection and the removal of one checkout happen under `workctl-lease.lock`, so no claim can start using it in between. The lock is free between two checkouts, so claims do not wait for all of them.

What this cannot do: a program that ignores workctl can write a file between the second inspection and the removal, and that file is deleted too. On Linux and macOS, a folder that was bound into the checkout from the same file system looks like an ordinary folder.

One checkout that cannot be removed does not stop the others. The report calls it `FAILED`, says what is known to be left, and the command exits with status 1. The branch is deleted only after its checkout is gone, and not while another worktree uses it or a paused rebase or bisect needs it.

| Interrupted after | What is left | What to do |
| --- | --- | --- |
| the second inspection | Nothing changed. | Run it again. |
| the lease file was deleted | The checkout and the branch. The task is `done`, so nobody needs the lease file. | Run it again. |
| part of the files was deleted | What is left of the checkout. Git may still list it. | Look at what is left and delete it by hand, then run `git worktree remove` for its path if Git still lists it. |
| the folder was deleted | The merged branch and Git's record of the checkout. | Run `git worktree remove` for its path, then delete the branch with `git branch -d`. |
| the worktree was removed | The merged branch without a checkout, and no event. | Delete the branch with `git branch -d`. |
| the branch was deleted | No `worktree_gc` event. | Nothing. |

## Authoritative readiness & blocker explanations

A single shared evaluator in `readiness.rs` determines task claimability and blocker explanations for `workctl claim`, `workctl ready`, `workctl explain`, `workctl summary`, and `workctl dashboard`, so all surfaces agree 1-to-1 at a single observation epoch second `now`.

A task is claimable if and only if all six invariants hold:
- **Task state & own lease**: `state = 'ready'`, or `state = 'claimed'` with an expired lease (`lease_expires_at IS NULL OR lease_expires_at <= now`, tagged `EXPIRED-RECLAIMABLE`). Tasks in `claimed` (with `lease_expires_at > now`), `in_review`, `done`, or `blocked` are not claimable.
- **Unsatisfied dependencies**: every task ID listed in `depends_on` exists in `tasks` and has `state = 'done'`. Any missing or non-`done` dependency produces a `dependency` blocker naming the upstream task ID, its current state (`missing` when absent), and current holder agent (if any).
- **Overlapping active scope leases**: no other task with an active unexpired task lease (`state = 'claimed'` and `lease_expires_at > now`) or active open integration lease (`state = 'in_review'`, matching `task_fence`, `phase IN ('claimed', 'checking', 'verified')`, and `expires_at > now`) has `scope_paths` overlapping the target task's `scope_paths`. Each conflict produces a `scope` blocker listing the conflicting task ID, lease kind (`task` or `integration`), holder agent, fence, remaining TTL in seconds, integration phase (when applicable), and every overlapping `(task_scope, conflicting_scope)` glob pair. Expired, closed (`released`/`published`), or stale integration leases never block.
- **Hotspot lock contention**: when the target task has `allow_hotspot = true`, no other task with `allow_hotspot = true` may hold an active unexpired task lease or active open integration lease. Contention produces a `hotspot` blocker listing the conflicting task ID, lease kind, holder agent, fence, and remaining TTL in seconds.
- **Checkout state**: the expected checkout is absent or is this task's own clean worktree. Unfinished work or an unsafe checkout produces a `recovery` blocker with a code, change counts and whether the task can be resumed in place. See *Recovering interrupted work*. If somebody is claiming the task at that moment, it is a `state` blocker that says to look again.
- **Usable configuration**: the rules at the target branch can be read. Otherwise every task that could be claimed gets a `config` blocker.

A **warning** is not a blocker. Between `finish` and the claim of its review, a task holds nothing, and overlapping work can start. Blocking it would stop everyone whenever no reviewer is around. The evaluator therefore adds an `in_review_overlap` warning that names the task in review and the overlapping scopes, so that the next agent can choose. `claim`, `ready`, `explain`, `summary` and `doctor` show it. The dashboard has it in its data, but its page does not show it yet.

Read-only CLI commands expose this evaluator without mutating `workctl.db`, creating a missing database, acquiring write locks, expiring leases, or provisioning worktrees (`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` inside one consistent read snapshot):
- `workctl ready`: preserves the compact claimable-only text listing (`READY` / `EXPIRED-RECLAIMABLE`). When nothing is claimable, it says how many tasks in state `ready` are blocked and which tasks wait for a review.
- `workctl ready --all`: lists every registered task ordered by ID with claimability classification and indented blocker details.
- `workctl ready --task <ID>` and `workctl explain <ID>`: explain one task's full readiness classification and all active blockers.
- `--json` on `workctl ready` or `workctl explain`: emits deterministic JSON sorted by task ID, blocker identity, and overlapping glob pairs. Missing optional tables (such as `integration_leases`) are treated as empty without schema migration.

## Compact multi-agent summary

`workctl summary` prints a read-only dashboard for operators watching several agents at once. It reads tasks and integration leases and writes five sections, and further lines if there is something to say. It does not update task rows, integration leases, or the event log.

- `states` reports how many tasks are in `ready`, `claimed`, `in_review`, `done`, and `blocked`, then a total of those counts.
- `lease` lists every active task lease: `state = claimed` and `lease_expires_at` strictly after the current epoch second. Each row shows the task id, agent, fence token, remaining TTL in seconds, branch, and worktree path. A missing agent, branch, or worktree path is printed as `-`.
- `integrate` lists every open integration lease whose phase is `claimed`, `checking`, or `verified`. Each row shows the task id, agent, integration fence, phase, and remaining TTL in seconds. When `expires_at` is at or before the current epoch second, the TTL is `EXPIRED`. Released and published leases are omitted. A missing `integration_leases` table yields an empty section.
- `queue` lists the claimable ready queue using the same authoritative evaluator as `workctl ready` and `workctl claim`: the task is `ready` or its claim lease has expired, every dependency is `done`, its scope does not overlap an active task or open integration lease, and (when `allow_hotspot = true`) no other hotspot task holds an active lease. Rows are tagged `READY` or `EXPIRED-RECLAIMABLE` and include the segment and title.
- `recover` lists tasks whose checkout needs an operator before anyone can claim them, with the previous agent, fence, reason code and change counts.
- `review` is printed for each task that waits for a review, one line each.
- `blocked` is printed when tasks in state `ready` cannot be claimed now, with their number.
- `config` is printed only when the configuration is unusable, with the reason.
- `warn` is printed only for tasks with a warning, one line each: `warn | T-061 | in_review_overlap | task=T-059 | crates/a/** ~ crates/a/src/**`.

Rows in `lease`, `integrate`, `queue`, and `recover` are ordered by task id ascending. An empty section prints a single `(none)` row. State counts stay on one line even when every count is zero.

```
states | ready=1 | claimed=1 | in_review=0 | done=0 | blocked=0 | total=2
lease | T-058 | agent=grok-builder | fence=1 | ttl=1200s | branch=task/t-058 | worktree=../wt-t-058
integrate | (none)
queue | T-059 | READY | segment=canon | Record the ledger
recover | T-060 | dirty_checkout | agent=reviewer-2 | fence=3 | staged=1 | unstaged=1 | untracked=2 | unmerged=0
```

## Human supervisor dashboard

Each on-disk dashboard test reserves its own empty directory with an exclusive creation operation. Process identifiers can repeat between runs. A collision advances to a different candidate, leaving the existing database and lock untouched. The owning fixture releases its files after the database and lock handles close.

Tasks in the `blocked` state keep the dependency, scope and hotspot reasons supplied by the shared readiness evaluator in both queue and detail views. The existing state field conveys the state restriction, and the existing blocker schema carries additional reasons without recomputing admission rules.

`workctl dashboard --bind 127.0.0.1:4317` serves an embedded local web application and a read-only JSON view of the shared ledger. Each refresh opens the existing database read-only and reads one consistent transaction. Task claimability uses the queue's existing dependency and scope rules with one observation time. The view includes task and integration fencing, remaining lease time, blocking dependencies and scopes, recent events, and per-task history. The build lock is observed through the existing OS lock without claiming build ownership.

The supervisor can switch between the task board, agent and scope view, and activity stream. Search and filters apply to live data. A task drawer shows its owner, dependency links, scope globs, worktree, submission summary and audit history. Expired leases, blocked work and reviews awaiting an integrator receive visible attention. Completed work stays available through the board and search. Connection errors retain the last successful view with a stale indicator. If the ledger cannot be read, for example because a newer version upgraded it, the JSON routes answer with status 503 and the reason. The page does not show the warnings of WCTL-READY-004 yet. The application polls every five seconds while visible.

The server binds only to loopback, accepts read requests only, validates local host/origin headers, and serves embedded assets with a restrictive content policy. It performs no schema migration, task mutation or provider calls.

The interface uses the Chiaroscuro Telemetry dark palette, square geometry and shadowless surfaces. Assets and font fallbacks are local; no external font or script request is required.

## Read-only workspace & ledger diagnostics (`workctl doctor`)

`workctl doctor [--json] [--strict]` performs a strictly read-only health audit across the shared SQLite task ledger and Git worktree topology without mutating `workctl.db`, creating missing database files, running schema migrations, creating or deleting worktrees, or acquiring SQLite or Cargo build write locks.

- **Read-only snapshot**: Opens `<git-common-dir>/workctl.db` via `SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`, reading tasks and open integration leases (`integration_leases`, treated as empty when absent) inside one consistent read snapshot at a single observation epoch `now`.
- **Dependency DAG integrity** (`dag`, error-severity findings):
  - `missing_dependencies`: declared `depends_on` task IDs that do not exist in `tasks`.
  - `dependency_cycles`: cycles in the `task -> depends_on` directed graph detected via deterministic three-color DFS over sorted task IDs and sorted edges, canonicalized by rotating each cycle to its lexicographically smallest task ID and closing the loop (`[T-A, T-B, T-A]`).
  - `done_with_incomplete_dependencies`: tasks in state `done` whose existing declared dependency is not in state `done`.
- **Worktree hygiene** (`worktrees`):
  - Inspects `git worktree list --porcelain -z` and cross-references linked and primary checkouts against task rows (matching by branch name or recorded `worktree_path`).
  - `prunable_done_worktrees` (warning): existing, unlocked, non-prunable linked worktrees belonging to `done` tasks whose working tree has no uncommitted or untracked changes other than `.worktree-lease.json`.
  - `dirty_worktrees` (warning): existing non-bare, non-prunable worktrees with uncommitted, staged, or untracked changes other than `.worktree-lease.json`.
  - `unreadable_worktrees` (error): existing worktrees that Git could not inspect completely, with the reason.
  - `missing_active_worktrees` (error): `claimed`, `blocked` or `in_review` tasks whose recorded `worktree_path` does not exist on disk as a directory.
- **Lease & review health** (`leases`, warning-severity findings):
  - `expired_claimed_leases`: `claimed` tasks whose claim lease has expired (`lease_expires_at IS NULL OR lease_expires_at <= now`), paired with their authoritative `reclaimable` status from `readiness.rs`.
  - `unintegrated_in_review_tasks` (no finding): `in_review` tasks without an active unexpired open integration lease matching their current `fence_token`. Every task waits for a reviewer at some point, so this is information and does not make the report unhealthy.
  - `recovery_required`: tasks whose expired or released checkout needs inspection, with the `recovery` blocker's code and counts.
  - `lease_file_mismatches`: `claimed` tasks whose lease file is missing, unreadable or names a different claim than the ledger.
  - `in_review_overlap`: tasks whose scope overlaps one that waits for a review.
  - `expired_integration_leases`: open integration leases (`phase IN ('claimed', 'checking', 'verified')`) whose `expires_at <= now`.
- **Configuration** (`config`): an unusable configuration is an error (`config_invalid`). Checks that nobody approved (`checks_untrusted`) and missing checks (`checks_missing`) are warnings.
- **Deterministic reporting & strict exit contract**:
  - Every section and finding list is deterministically sorted using `BTreeMap`/`BTreeSet`.
  - `DoctorReport` exposes `schema_version` (2), `now_epoch`, `healthy` (`error_count == 0 && warning_count == 0`), `error_count`, `warning_count`, structured `dag`, `worktrees`, `leases` and `config` sections, and a flat sorted `findings` list. Version 1 had no number, and had a finding `lease_unintegrated_in_review` for each task that waited for a review.
  - Default output prints a concise human-readable diagnostic summary; `--json` emits deterministic pretty-printed JSON.
  - Passing `--strict` exits with a non-zero exit code whenever `error_count > 0` while still printing the full report to stdout. Warnings alone exit with code `0`.

## Read-only event timeline & throughput statistics (`workctl timeline`)

`workctl timeline [<ID> | --task <ID>] [--agent <NAME>] [--event <KIND>] [--limit <N>] [--stats] [--json]` queries the append-only `events` audit ledger and computes per-agent throughput and handoff statistics without mutating `workctl.db`, creating missing database files, running schema migrations, or acquiring SQLite or Cargo build write locks.

- **Read-only snapshot**: Opens `<git-common-dir>/workctl.db` via `SQLITE_OPEN_READ_ONLY` with `PRAGMA query_only = ON`, reading matching rows from `events` and completed task ownership from `tasks` inside one consistent read snapshot (`in_read_snapshot`). Fails closed if `workctl.db` is missing or uninitialized (without creating the file) or if `--limit 0` is supplied.
- **Deterministic filtering & chronological windowing**: Filters `events` by exact optional `--task` (`task_id`), `--agent` (`agent`), and `--event` (`event_type`). All matching events are ordered deterministically by `events.id ASC`. When `--limit <N>` (`N >= 1`) is supplied, `workctl` retains the `N` most recent matching events (highest `id`s) and emits them in chronological order (`id ASC`), reporting both `total_matching_events` and `truncated` alongside the active filter criteria. Event payloads are decoded as structured JSON values when valid (falling back to JSON strings otherwise) so serialized keys remain deterministically sorted.
- **Per-agent throughput & handoff stats (`AgentThroughputStats`)**: Aggregates over all matching events prior to `--limit` truncation (so display limiting never distorts throughput totals) and cross-references `tasks` where `state = 'done'` to compute per-agent `agent`, `total_events`, `event_counts` (`BTreeMap<String, usize>`), `tasks_touched` (`BTreeSet<String>`), and `tasks_done_owned` (count of `done` tasks owned by that agent in `tasks.agent`, constrained by `--task` when set). Unattributed system events (`agent IS NULL`) remain in `events` and are excluded from per-agent `agent_stats`. When `--event` is unset, any agent owning a matching `done` task is also represented in `agent_stats`; when `--event` is set, `agent_stats` lists only agents with at least one matching event. Entries are ordered deterministically by `agent ASC`.
- **Output modes**: Default text output prints the chronological matching events and appends the `Agent Throughput Stats` table when `--stats` is passed. `--json` emits a deterministic pretty-printed `TimelineReport` JSON document containing `filters`, `total_matching_events`, `truncated`, `events`, and `agent_stats`.

## Updates

The installers put the binary in a directory of its own with an `update.json`. That file is what allows `update.rs` to replace the binary beside it.

- **Source.** One request for `SHA256SUMS` of the latest release gives both the version and the checksum. The binary is then fetched by version, so both come from the same release. `curl` does the transfer. If it fails, the GitHub CLI is tried, because only a login can read a private repository. workctl itself contains no network code and stores no credentials.
- **Order.** Download `SHA256SUMS`, check its signature if this copy has a key, download the binary to `workctl-new-<pid>`, compare the SHA-256, start the binary with `--version`, then swap. Every step before the swap leaves the installed binary alone.
- **Record.** The files show how far a swap got, but not what it was for. A rollback that dies after its last step looks like a finished update, and repeating it would go back one version too many. So before the first step, `update.json` gets the action, the version and the SHA-256 of the new binary:

  ```json
  {
    "auto": false,
    "pin": null,
    "checked_at": 0,
    "change": { "action": "rollback", "version": "0.2.0", "sha256": "…" }
  }
  ```

  The record goes away after the result was printed. A later `update` action that finds one compares the SHA-256 of `workctl` with it: equal means that the change is finished and its pin counts, different means that it did not happen.

  | Interrupted | What the next command does |
  | --- | --- |
  | `update` | It says how that ended, and goes on with what it was asked to do. Only a `--rollback` after an update that did not happen is refused, because `workctl` already is the version from before. |
  | `--to` or `--rollback`, in place | It says so, and `workctl` stays on that version. Repeating the command confirms it and changes nothing more. |
  | `--to` or `--rollback`, not in place | It says so. Repeating the command does it now. A `--rollback` after an interrupted `--to` is refused for the same reason as above. |

  A record of `--to` or `--rollback` is the choice of a person, and several agents share one copy. So `--check`, `--auto` and automatic updates leave it alone, and an automatic update installs nothing while it is there. It ends with the same command, with another installed version, with `--unpin`, or with a `--rollback` that was refused. After that, a repeated `--rollback` is a new one.

  Versions from before the record do not write it. When the repair then finds that a swap put the previous copy back, it cannot tell a rollback from an update to the same version. `--rollback` stops there and names both ways on.
- **Swap.** The copy that was `workctl-previous` is not deleted first. It is moved aside as `workctl-older` and deleted last. In between, the two systems differ:

  | Step | Linux and macOS | Windows |
  | --- | --- | --- |
  | 1 | `workctl-previous` is renamed to `workctl-older`, if it exists. | The same. |
  | 2 | `workctl` gets `workctl-previous` as a second name (a hard link). | `workctl` is renamed to `workctl-previous`. |
  | 3 | `workctl-new-<pid>` is renamed over `workctl`, in one step. | `workctl-new-<pid>` is renamed to `workctl`. |
  | 4 | `workctl-older` is deleted. | The same. |

  Windows cannot replace a running program but can rename it, so it has no `workctl.exe` between steps 2 and 3. On Unix there always is one, but after step 2 all three files exist although the new binary is not in place. If step 2 or 3 fails, the steps before it are undone in reverse order.
- **Series.** Binaries of one series can share a ledger. Automatic updates never leave it, because other agents may still hold claims made by the old version.
- **Repair.** Every `update` action, and an automatic update before it swaps, looks at the files first and finishes or undoes an interrupted swap. *Same* and *different* refer to the content of `workctl` and `workctl-previous`:

  | Files found | Meaning | Repair |
  | --- | --- | --- |
  | `workctl` only | Nothing was replaced yet. | none |
  | `workctl`, `workctl-previous`, different | No swap is open. | none |
  | `workctl`, `workctl-previous`, same | Unix, first update: it stopped after step 2. | `workctl-previous` is removed. |
  | `workctl`, `workctl-older` | It stopped after step 1. | `workctl-older` becomes `workctl-previous`. |
  | `workctl-previous`, `workctl-older` | Windows: it stopped after step 2. | `workctl-previous` becomes `workctl`, `workctl-older` becomes `workctl-previous`. |
  | `workctl-previous` only | The same, on the first update or with an older version. | `workctl-previous` becomes `workctl`. |
  | `workctl-older` only | No swap leaves this, but it is the only copy there is. | `workctl-older` becomes `workctl`. |
  | all three, different | The new copy is in place. It stopped after step 3. | `workctl-older` is deleted. |
  | all three, same | Unix: it stopped after step 2, so the new copy is not in place. | `workctl-previous` is removed, then `workctl-older` becomes `workctl-previous`. |

  Without the last row the repair would delete the only copy of the earlier version and leave a `workctl-previous` that is no way back. The content decides, not the file number: the rule is then the same on every system and can be tested on all of them, and a previous copy that equals the current one is never worth keeping. Each repair passes only through states in this table, so it can be interrupted too.

  The repair holds `update.lock`, because an update that is under way looks like an interrupted one. `--check` works without the lock, so it repairs only if it gets it.

  On Windows there is no `workctl.exe` in two of these cases, so the person starts `workctl-previous` and that copy does the repair.

  A program that is running, such as a dashboard, cannot be deleted on Windows. It is renamed to `workctl-old-<time>-<pid>`, and a later update deletes it.
- **Signatures.** The checksum comes from the same place as the binary. It catches damage and mix-ups, not a compromised release. A minisign signature by a key that is kept off GitHub closes that gap. The public key is compiled in from `crates/workctl/release-key.pub`. The file is empty until the owner creates a key. Without a key, updates run when a person asks for them and say what was checked, and automatic ones stay off. The installers cannot check a signature, so the first installation relies on GitHub and the checksum.
- **Time.** An automatic update follows a command that has already succeeded. It ends within 30 seconds, including `curl`, `gh` and the first start of the new binary: it stops waiting after 20 and has the rest to end those programs with everything that they started.

## Modules

- `main.rs`: The list of commands. Each command has its arguments and its `run` function in the module that implements it.
- `tasks.rs`: `add`, `status` and `context`.
- `handoff.rs`: `block`, `finish`, `reopen` and the commit that a submission is pinned to.
- `hook.rs`: `verify-write`, by hand or as a Git hook, the rule for merge candidates, and the installation of the hook.
- `version.rs`: `version`, with the ledger format for other programs.
- `licenses.rs`, `licenses/notices.txt` and `licenses/musl.txt`: `workctl licenses`. `examples/licenses.rs` writes the notices.
- `integration_cli.rs`: Arguments and output of `integrate` and `mark-done`.
- `integration_identity.rs`: The caller's proof that it holds a review.
- `integration_scope.rs`: What a candidate or a landed submission changed, compared with what its task may change.
- `dashboard.rs` and `dashboard/`: Embedded supervisor application, consistent ledger projections, HTTP server and tests.
- `setup.rs`: What `init` adds to a new project: the repository, its first commit and the ignore rule for lease files.
- `starter.rs`: The first `workctl.toml`: which checks `init` suggests, how it reads the answer and how it commits it.
- `prompt.rs`: Questions to the person at the terminal.
- `guide.rs` and `guide.md`: `workctl guide`, the text that tells an agent how to work here.
- `update.rs`: The `update` commands, pins, interrupted changes and automatic updates for copies that the installer made.
- `update/install.rs`: The directory that the installer made: `update.json`, the lock, the swap and its repair.
- `update/release.rs`: Versions, checksums, signatures and the download of a release.
- `update/program.rs`: Starts other programs with a time limit and ends them with everything that they started.
- `doctor.rs`: Read-only DAG integrity, worktree hygiene, and lease/review health diagnostics (`workctl doctor`).
- `timeline.rs`: Read-only append-only event timeline query and deterministic per-agent throughput statistics (`workctl timeline`).
- `worktrees.rs`: What `git worktree list` says: the only reader of it, with the retries for a checkout that Git is just creating.
- `gc.rs`: `gc-worktrees`: which worktrees are eligible, and the report.
- `gc/ownership.rs`: Whether a folder is the worktree that Git has registered there.
- `gc/contents.rs`: What else is in a checkout: ignored files, other repositories, links and mount points.
- `gc/removal.rs`: The second inspection and the removal of one checkout after another.
- `integration.rs`: Durable review leases, verification receipts, publication and recovery.
- `integration_git.rs`: Candidate checkout verification and local Git publication.
- `config.rs`: The `workctl.toml` format, its limits and the profile defaults. Parses text and touches nothing else.
- `rules.rs`: Which configuration is in force: the recorded target branch, reading the committed copy, and `workctl config`.
- `trust.rs`: The operator's approval of the checks that a repository supplies.
- `command.rs`: Prepares the programs that workctl starts: Git without replacement objects, and no identity in the environment.
- `output.rs`: Printing, also when nobody reads any more.
- `checks.rs`: Resolves and runs verification commands.
- `db.rs`: SQLite WAL schema, the ledger format and its upgrade, the wait for the write lock, task lifecycle, write checks, and append-only event log.
- `checkout.rs`: Read-only identification and inspection of a task's Git worktree.
- `lease.rs`: Claim identities, the lease file, the lease lock and the ordered claim and transfer sequence.
- `recovery.rs`: The `recover` report and in-place transfer.
- `fixture.rs`: Debug-build test clock and fault points. Not compiled into release binaries.
- `readiness.rs`: Single authoritative read-only readiness and blocker evaluator shared by `claim`, `ready`, `explain`, `summary`, and `dashboard`.
- `scope.rs`: Path normalization, exact glob matching, glob-glob intersection DP, full overlap enumeration, Hotspot classification, the scopes that `add` accepts, and `violations`, the comparison of changed paths with a task. A scope is stored in a plain form: `docs/` as `docs/**`, `.` as `**`, `./src/**` and `src\**` as `src/**`. A folder without a slash at the end, such as `src`, stays as it is and matches only a file of that name, because workctl does not look at the disk to find out what was meant.
- `git.rs`: Minimal Git and filesystem helpers scoped to `workctl`.
- `spec_check.rs`: Static verification that every `// @spec <ID>` in `crates/**/*.rs` resolves to `docs/intent/**/*-specs.md`.
- `build_lock.rs`: `exec-build`: runs one command at a time across all worktrees, under the `rust` profile with a checkout-isolated `CARGO_TARGET_DIR`.
- `build_target.rs`: Deterministic canonical checkout-specific `CARGO_TARGET_DIR` resolution and cross-worktree ambient override protection.
- `summary.rs`: Read-only compact dashboard of state counts, active task leases, open integration leases, the ready queue, and what needs a person or a reviewer.
