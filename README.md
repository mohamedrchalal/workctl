# workctl

Let separate coding agents work on one project together. A Claude Code session in one terminal, Codex in another and an agent that some other tool started need no common orchestrator, and need not know about each other. Any agent that can run a command on your machine can join.

They coordinate through one shared list of tasks in your Git repository. Each agent sees what is ready, takes a task, works in a checkout of its own and hands the result over for review. If one stops halfway, another can pick up its work. workctl publishes only a commit that passed your checks on top of the current target branch. It does not assume a language: you list the commands that check your project.

workctl does not start agents, assign work or talk to a model. You, your agents or an orchestrator do that, and all of them use the same few commands.

Everything stays on your machine: one binary, one SQLite file inside your repository's Git directory, no accounts. Only `workctl update`, and automatic updates if you turn them on, use the network. What your own checks do is up to them.

**workctl coordinates agents that play along. It is not a sandbox.** [What you can rely on](#what-you-can-rely-on) says what it enforces, what depends on the agents and what it does not cover.

> **Status:** early development. Version 0.2.0 is the first release.

Designed and directed by Mohamed Chalal. Built with coding agents (Claude Code and Codex).

## Quickstart

**1. Install workctl.** You need Git 2.36 or later. On Windows, run this in PowerShell:

```powershell
irm https://github.com/mohamedrchalal/workctl/releases/latest/download/install.ps1 | iex
```

On macOS and Linux:

```sh
curl -fsSL https://github.com/mohamedrchalal/workctl/releases/latest/download/install.sh | sh
```

Then open a new terminal. [Installing and updating](docs/installing.md) says what this changes and what it checks. You can also [build workctl yourself](#installing).

**2. Set up your project.** In its folder, run:

```sh
workctl init
```

It asks which command proves that your project works, and suggests one, such as `npm test`, if it finds it. It creates whatever else is missing.

**3. Tell your agents.** Start as many as you like, in any tool, and begin with this sentence:

> Run `workctl guide` and follow it.

Then say what you want done. The agents add the tasks, claim them, work in folders of their own and review each other. Put the sentence into your `AGENTS.md` or `CLAUDE.md`, and you need not say it again.

To watch them, run `workctl dashboard` or `workctl summary`.

## What it does

| When | What happens |
| --- | --- |
| Agents from different tools join a project | They see the same tasks, owners and history. `ready`, `claim` and `recover` also print JSON for scripts and orchestrators. |
| A task builds on another one | It cannot be claimed until the task it depends on is done. |
| An agent takes a task | It gets its own Git worktree and branch, and a lease that others can see. |
| An agent stops halfway | Its staged, unstaged and untracked work stays put. The task shows as *needs recovery* until someone reviews and resumes it. |
| An agent finishes | The task waits for review. A reviewer pins the exact commit, runs your checks on it and publishes it. |

Some words that come up everywhere:

| Word | Meaning |
| --- | --- |
| Target branch | The branch that work is published to, `main` unless you choose another. |
| Scope | The files that a task may change, as patterns such as `src/cart/**`. |
| Lease | The time for which a task, or a review, belongs to one agent. It can be renewed, and it ends by itself if the agent disappears. |
| Submission | The commit on the task's branch when the agent ran `finish`. |
| Candidate | The commit that a review checks and publishes: the submission, or the submission merged with the target branch. |

## What you can rely on

**Enforced by the commands.** This holds as long as the agents use workctl for these steps, in one clone:

- **One holder.** If two agents claim a task at the same moment, one gets it. While a task is claimed, or somebody reviews it, a claim on a task with an overlapping scope is refused, naming the task, agent, paths and time left. Between `finish` and the review, an overlap is only a warning.
- **Late returns.** When an agent that lost its task wakes up, its old claim can no longer renew, finish or pass a write check, even under the same agent name.
- **Nothing left behind.** `finish` refuses work that is not committed and lists it. The commit that it submits is recorded, and a review stops if the branch moves afterwards.
- **What gets published.** `integrate publish` moves the target branch only to the exact commit that passed the checks, and only if the target is still where it was. If it moved, somebody has to prepare and verify a new candidate.
- **The scope, again.** The review compares every file that a candidate changes with the scope of the task, whether or not anybody checked the commits before. A file outside it needs a reason from the reviewer, which is recorded. A protected file needs a task that was added with `--hotspot`, and there is no way around that in a review.
- **Unfinished work.** Inspecting or resuming the work of a stopped agent never resets, cleans, stashes or commits anything.

**Only if everybody cooperates:**

- **Edits.** workctl cannot see or stop a program that writes to a file. The scope is compared when somebody commits, if the [hook](#check-every-commit) is installed, and again in the review.
- **The hook.** `git commit --no-verify` skips it. Without it, an agent that lost its task can still commit with plain Git in the old checkout, and its commit becomes part of what the new owner submits. The review sees which files changed, not who changed them.
- **The target branch.** Nothing keeps a person or an agent from committing to it, merging into it or pushing it with plain Git. `workctl mark-done` records such a merge afterwards. It cannot refuse what has landed, and it can list what was outside the scope only after [some kinds of merge](#merging-by-hand).
- **Names.** `--agent` is whatever the caller says. An agent that reviews its own work is recorded as such only if it uses the same name.
- **Approvals.** Any program that runs as you can approve [checks](#trusting-the-checks), use an [override](#when-a-command-refuses) or run `mark-done`. Overrides are recorded, but workctl cannot tell who gave them.

**Not covered:**

- **An agent that ignores the rules**, or any other program that works in the same folders.
- **Several clones or machines.** Each clone has a list of its own and knows nothing about the others. The SQLite file must not be shared over a network drive. One clone used from both Windows and WSL has not been tested.
- **Anyone who can write to the Git directory.** They can read identities, edit the list and move branches.
- **The moment between looking and acting.** A file that a program writes after `finish` or `gc-worktrees` has inspected a checkout, and before the command is done, is not noticed. `gc-worktrees --apply` deletes it with the checkout.
- **What your checks do.** They run with your permissions and see everything in the checkout, also files that Git ignores.

## What `init` sets up

It asks before it does anything that is yours to decide, and is safe to repeat:

| What | When |
| --- | --- |
| A Git repository | if there is none and you say yes |
| The branch to publish to | `main`. If there is none, `init` asks whether to use the one that you are on. |
| An empty first commit | if there is no commit. Your files stay uncommitted, and agents see only committed work, so commit what they need. |
| `workctl.toml` with your check | if there is none and you name a command. `init` commits this one file and touches nothing else that is staged or changed. |
| Your approval of the checks | when you name them, or when you say yes to the ones that a project brings. Until then, workctl [runs no command](#trusting-the-checks) from `workctl.toml`. |
| A [commit hook](#check-every-commit) | if you say yes. It checks commits in task checkouts only. |
| The list of tasks | always, inside the Git directory. Lease files are ignored through `.git/info/exclude`; your `.gitignore` is not changed. |

A review runs the checks in the folder of the task, without packages that you installed elsewhere. That is why `init` suggests `npm ci && npm test` for a project with dependencies. If the project has a `justfile` with the recipes `check` and `test`, reviews run those, and `init` does not ask.

Agents mostly run commands without a terminal, and `init` does not ask there. It says what to ask you, and the answers are options:

```sh
workctl init --create-repo --check "npm test" --hook
```

## What the agents run

Already on a task, or not sure? Run `workctl next` anywhere in its checkout. It finds the task, shows the latest answer if it was reopened and suggests one step. Set `WORKCTL_CLAIM` or `WORKCTL_REVIEW` if you hold it. The command changes nothing and never prints your identity.

You do not have to type these. `workctl guide` explains them to an agent, with the settings of your project. The examples from here on publish to `main`; if your project publishes to another branch, use its name.

```sh
workctl add CART-1 --segment cart --title "Round totals" --scope "src/cart/**"
workctl claim CART-1 --agent claude-1
```

`claim` creates the task's worktree and branch, `../wt-cart-1` on `task/cart-1`, from the tip of `main`. It prints a **claim identity** once. That proves who holds the claim, so the agent keeps it in the environment of the process that does the work:

```sh
export WORKCTL_CLAIM=f1-...                  # PowerShell: $env:WORKCTL_CLAIM = "f1-..."
cd ../wt-cart-1
# edit and git add
workctl verify-write                         # the hook runs this too
git commit -m "Round totals"
workctl heartbeat CART-1 --agent claude-1    # leases last 30 minutes by default
workctl finish CART-1 --agent claude-1 --summary "Rounds half up"
```

### Scopes

A scope is a list of paths from the top of the repository, separated by commas. `*` and `?` stay within one folder, and `**` goes through any number of them:

| Scope | Files |
| --- | --- |
| `src/cart/**` or `src/cart/` | everything in that folder |
| `src/cart/*.js` | the `.js` files directly in it |
| `package.json` | that file |
| `src/cart` | only a *file* of that name. For a folder, add `/` or `/**`. |

`add` refuses a path that starts with a slash or a drive, contains `..`, points into `.git`, or uses braces such as `src/{a,b}/**`. Write `src/a/**,src/b/**` instead. A commit must match the spelling of the scope exactly. Two tasks overlap even if their scopes differ in letter case.

## When work has to wait

If you need an answer before you can finish, set your claim identity and run:

```sh
workctl block CART-1 --agent ada --reason "Question: Which currency should we use?"
```

Stop editing there. Others can claim overlapping files immediately. The checkout stays as you left it, including staged changes and any merge in progress. The same command can set aside a ready task without a claim.

Once the user answers, run `workctl reopen CART-1 --reason "Use euros"`. The answer is required. Read `workctl context CART-1` for both messages and `workctl recover CART-1` for the next step. Claim a clean checkout or inspect the edits before resuming in place.

## Review and publish

The reviewer pins the submission, checks it and publishes it, in a clean checkout of the commit. If the submission already contains the current target branch, that is the checkout of the task:

```sh
cd ../wt-cart-1
workctl integrate claim CART-1 --agent codex-1
export WORKCTL_REVIEW=r1-...                 # printed by claim, once
workctl integrate verify CART-1 --agent codex-1
workctl integrate publish CART-1 --agent codex-1
```

`integrate claim` prints a **review identity**. Like the one of a claim, it proves that you hold this review. `integrate status` shows everybody else who reviews what.

`verify` first compares the changed files with the scope. Then it runs your checks. `publish` moves the local target branch and updates its checkout, if there is one. It never pushes. If that checkout has uncommitted work, or an ignored file would be overwritten, it refuses.

Sending work back is `workctl integrate release CART-1 --agent codex-1`, then `workctl reopen CART-1 --reason "..."`. The next claim continues on the same branch.

### If the target branch moved

`integrate claim` then says that the candidate does not contain the current target. The reviewer merges the two. The task's branch must stay as it was submitted, so do this without a branch, in the checkout of the task:

```sh
cd ../wt-cart-1
git switch --detach task/cart-1
git merge main                               # resolve conflicts, then git add and git commit
workctl integrate claim CART-1 --agent codex-1 --candidate HEAD
export WORKCTL_REVIEW=r1-...
workctl integrate verify CART-1 --agent codex-1
workctl integrate publish CART-1 --agent codex-1
git switch task/cart-1                       # so that cleanup recognizes the checkout
```

The hook accepts these commits because the task is in review and they contain the submission. Only the difference from the target counts against the scope, not what others published in the meantime.

### Merging by hand

You can also merge without publishing, and tell workctl afterwards. Your checks do not run, and no file is refused:

```sh
git switch main
git merge --no-ff task/cart-1
workctl mark-done CART-1
```

`mark-done` works only if the target contains the submission. It lists and records every file that the submission changed although the task may not: files outside the scope, and protected files. For that, it has to know the target as it was before. The merge commit shows it, and so does a review of this submission that was claimed before the merge.

**After a fast-forward without such a review, nothing is compared, not even with the protected files.** Plain `git merge` makes a fast-forward whenever the target has not moved, so use `--no-ff`. The same happens if somebody merges the target into the work first and then fast-forwards the target to the result. `mark-done` still completes the task. It says that the changes could not be compared, and records that.

## Check every commit

```sh
workctl init --hook
```

This installs a Git `pre-commit` hook. In the checkout of a task, it refuses a commit without a valid `WORKCTL_CLAIM`, with files outside the scope, or to the task's branch after `finish`. In every other checkout it stays silent, so your own commits go on as before. Without the hook, commits are checked only when an agent runs `workctl verify-write` itself.

A hook that somebody else wrote is never changed, and neither is a hooks folder outside this clone, such as a global one or that of husky. `init` then prints the line to add. If your clone sets `core.hooksPath` to a relative folder, `init` says how to make the hook run in task checkouts too.

**Its limits.** `git commit --no-verify` skips it. Git does not run it for a merge, rebase, cherry-pick or revert that completes without a conflict. By default, `git am` skips it too, including when you resolve a conflict and run `git am --continue`. Git can also skip it when `git rebase --continue` commits a conflict resolution. It checks commits, not edits and not pushes. It needs the copy of workctl that installed it, or one on your `PATH`: without any, it stops commits only where a lease file or a `task/` branch shows that the checkout belongs to a task. The review compares all files with the scope again, but it cannot tell who made a commit.

## When a command refuses

A command that cannot vouch for something stops and says what it found. Some refusals can be overridden. The override and what it let through are recorded in the history, which `workctl timeline CART-1` shows.

| Refused | If you want it anyway |
| --- | --- |
| `finish`, because of uncommitted changes or an unfinished merge | `--allow-dirty` submits without them |
| `finish`, because the target already contains the commit | `--allow-empty`, for a task that needed no commit |
| `finish` or `heartbeat`, because the lease expired and somebody claimed overlapping work | none; try again when nobody holds that work any more |
| `finish`, because the checkout cannot be read or is not the recorded one | none; repair it first |
| `claim`, because the task's branch has commits that workctl does not know | `--adopt-branch`, if they belong to the task |
| `integrate verify`, because of files outside the scope | `--allow-out-of-scope "<REASON>"` |
| `integrate verify`, because of a protected file | none; the task has to be added with `--hotspot` |
| `reopen`, because somebody reviews the task | `--force --reason "<TEXT>"`, or the identity of that review |
| `gc-worktrees`, because of ignored files such as `.env` | `--include-ignored`, after you read the list |

## Agent flow

Open the local URL printed by `workctl dashboard`. Select **Demo** for an in-memory simulation, or open `crates/workctl/src/dashboard/assets/index.html` directly for the same demo offline. Refresh restarts the simulation. Replies in the demo affect only that browser tab.

The dashboard listens only on your own machine and changes nothing.

The live map refreshes every five seconds while visible. Select the queue to see claimable tasks or an agent to inspect its assignment. Mint routes show work, violet routes show submissions, and amber routes mark questions and other interventions. Motion represents assignment state. It does not measure progress. **Pause motion** leaves live updates on. The map also respects reduced motion.

For a question at handoff, start the submission summary with `Question: ` followed by the question. Only use `finish` when work is ready for review. The dashboard surfaces these questions under **Needs input** and can copy a reply to paste into the agent chat. It cannot message agents, resolve requests, or change leases. A question remains visible while the task is in review or blocked.

## Task braids

[`braids/`](braids/README.md) has a second, separate view: the tasks of several projects as trees, with a strand for every claim and a mark on tasks that need your answer. It opens in a browser and as a plugin in Orca. It runs only on Windows, needs Node 24 or newer, reads the ledgers and changes nothing. It is not part of the workctl program.

## When an agent stops

```sh
workctl recover CART-1
```

```text
CART-1 | RECOVERY-REQUIRED | Round totals
  held by:    claude-1 (fence 1), lease expired 4m ago
  checkout:   ../wt-cart-1 on task/cart-1 at 8326a94a78b8
  unfinished: 1 staged, 1 unstaged, 1 untracked
              src/cart/total.js (staged, unstaged)
              src/cart/fixture.bin (untracked)
  state:      48d6dbba27a5b90a

Ask the user before taking over. With their approval, review the changes and resume in place.
  workctl recover CART-1 --resume --agent "<AGENT>" --fence 1 --state 48d6dbba27a5b90a --reason "<REASON>"
```

Inspection changes nothing. Resuming moves ownership and nothing else: no reset, clean, stash or commit. If the claim or any file changed after the inspection, it stops and asks you to look again. If it is interrupted, run the same command again.

If the checkout is not what workctl expects, such as another repository, a link, the wrong branch or a missing directory, it says so and does not write there.

An expired task with a clean checkout needs none of this. Claim it as usual.

Make sure that the old agent has really stopped before you resume its work. Its claim is worthless, but a program that still runs in that folder can go on writing files there.

## Cleaning up

```sh
workctl gc-worktrees                     # shows what could go, changes nothing
workctl gc-worktrees --apply             # deletes those checkouts and their merged branches
```

Cleanup removes a checkout only if its task is done, its branch is merged into the target, it has no uncommitted changes, and it is at the place that workctl recorded for the task. It keeps a checkout that holds anything Git would delete without a word:

- **Ignored files**, such as `.env` or a local database. They are listed. `--include-ignored` accepts them. Build output that can be made again belongs in `disposable_files`; the `rust` profile has `target/**` there.
- **Other repositories, worktrees and submodules**, junctions and folder links on Windows, other mounted file systems, and folders that cannot be read. No option overrides these. Remove the obstacle or delete the checkout yourself.

Everything is looked at again right before each removal. Close programs that work in a finished checkout first, because a file that they write after that moment is deleted too. If a checkout cannot be removed completely, the report says `FAILED` and what is left.

## Configuration

`workctl init` writes a first `workctl.toml` with your checks. Edit it for everything else, and commit it at the root of the repository:

```toml
schema_version = 1
profile = "generic"                  # or "rust", which keeps the built-in behavior as defaults

target_branch = "develop"
worktree_path = "../wt-{id}"         # relative to the primary checkout
lease_minutes = 45
protected_files = ["package.json", "package-lock.json", "infra/**"]
checks = [["npm", "run", "lint"], ["npm", "test"]]
self_review = false                  # an agent may not review a task that it held
disposable_files = ["node_modules/**", "dist/**"]   # ignored files that cleanup may delete
```

Without the file, workctl publishes to `main`, runs `just check` and `just test`, and protects a built-in list of Rust project files.

Only `schema_version` and `profile` are required. The `generic` profile assumes no toolchain: it has no protected files, no disposable files and no checks until you list them. Without checks, nothing can be verified or published. The `rust` profile fills in today's defaults and also accepts `spec_check = false`. `self_review` is `true` unless you change it. workctl then allows a self-review and marks it.

A protected file can be changed only by a task that was added with `--hotspot`. Only one such task can be claimed or under review at a time.

```sh
workctl config --check               # validate the file before you commit it
git add workctl.toml
git commit -m "Configure workctl"
workctl init --target develop        # once per clone
workctl config                       # what is in force, and where each value comes from
```

**The copy that counts is the one committed at the tip of the target branch.** A task's own checkout is written by the agent whose work is being judged, so workctl ignores any `workctl.toml` it finds there. A review uses the rules at the commit it was pinned to. `workctl.toml` itself is always protected: only a task added with `--hotspot` may change it, and the change takes effect once it is published.

The target branch is the one setting that a file cannot switch on by itself, because workctl needs to know the branch before it can read the file. You choose it with `init --target`, and a file that names a different branch is an error.

### Trusting the checks

`checks` are commands from the repository, so workctl runs none of them until you approve them:

```sh
workctl trust                        # shows each command and a digest, runs nothing
workctl trust --accept <DIGEST>
workctl trust --revoke
```

Approval is stored in the ledger, the SQLite file inside your Git directory. It is never committed, pushed or cloned. If a command, an argument or the order changes, the new list needs approval. The built-in `just` checks come from workctl and need none.

### Changing the file later

- An active claim keeps the lease length and protected files it started with. The next claim gets the new ones.
- Existing checkouts stay where they are. A new `worktree_path` applies only to tasks without one. A location inside the repository must be ignored by Git.
- An unknown or invalid setting stops new claims, reviews and verification with a message that names it. Agents that already hold a claim can renew, commit and finish.
- Fix a broken file by committing directly to the target branch. A review cannot publish one that would break it.

## Limits

[What you can rely on](#what-you-can-rely-on) has the limits that matter most. Some more:

- **Identity, not security.** An identity keeps cooperating agents apart. Anyone who can read the SQLite file can read the current ones.
- **A lost identity cannot be reprinted.** Wait for the lease to expire, then recover the task, or claim the review again.
- **Ignored files are not counted** as unfinished work. They stay in place, and a new owner does not hear about them.
- **Ignored files can influence the checks.** `verify` says how many there are, because a test can pass thanks to a file that nobody else has. It does not refuse them.
- **A slow publication makes others wait.** While `publish` updates the target branch and its checkout, other commands that write wait for up to 60 seconds and then fail with a message. Repeat them.
- **Old copies.** A copy that was built during development, before the first release, may write to the ledger of this version without its rules. Its version number does not tell: such copies call themselves 0.1.0 or 0.2.0. Let the agents finish, then replace all of them. A copy from a release refuses a ledger that is newer than it is.
- **Trust covers the command, not what it runs.** Approving `npm test` approves whatever `package.json` says at the time, including in a candidate you have not read. Checks run with your permissions and no sandbox.
- **Trust is cooperative too.** Any process that can run workctl as you can also run `workctl trust --accept`.
- **No shell for checks.** Each check is a program with exact arguments. For pipes or variables, call a script. On Windows, `.cmd` and `.bat` programs such as `npm` still pass through `cmd.exe`.
- **Simple patterns.** Scopes, `protected_files` and `disposable_files` understand `*`, `?` and `**`, relative to the repository root.

## Installing

The [Quickstart](#quickstart) installs a finished program. [Installing and updating](docs/installing.md) describes its options, the checks, updates, pinning and rollback. Updates happen only when you run `workctl update`.

To build workctl yourself, you need a recent [Rust](https://rustup.rs) and a C compiler, which is for the bundled SQLite:

```sh
cargo install --locked --git https://github.com/mohamedrchalal/workctl --tag v0.2.0
```

This puts `workctl` into `~/.cargo/bin`, which Rust adds to your `PATH`. `workctl update` does not change such a copy. From a checkout, use `cargo install --locked --path crates/workctl`. The oldest version of Git tested is 2.39.5, and of Rust 1.100.

The tests are scheduled on GitHub for every pull request and every change to `main`: on Windows and Linux with x86_64 processors and on macOS with Apple silicon. Sometimes GitHub has no Mac free, and then those on macOS do not run. **On Linux on Arm and on Intel Macs, workctl had never run before 0.2.0.** The workflow that builds a release is the first to run the tests there. The [portability plan](docs/portability-test-plan.md) says exactly what has run where.

## Development

```sh
cargo build --locked                         # target/debug/workctl
cargo test --locked                          # also needs just (https://github.com/casey/just) and curl
cargo run --locked --example recovery_demo   # the recovery story, in a temporary repository
```

Once built, the binary needs only Git and whatever your own checks use. Updates also need `curl`, or the GitHub CLI.

workctl is developed with workctl. [AGENTS.md](AGENTS.md) describes how, and applies to everyone who changes this repository.

## Documentation

- [Installing and updating](docs/installing.md)
- [Releasing](docs/releasing.md), for maintainers
- [Design](docs/intent/workctl/workctl-design.md), including the transfer sequence and what each interruption leaves behind
- [Specification](docs/intent/workctl/workctl-specs.md), whose IDs mark the code and tests that belong to them. `workctl spec-check` finds references to an ID that does not exist
- [Hardening record](docs/hardening-plan.md): what a review of the first version found, how it was fixed, and what is still open
- [Portability plan](docs/portability-test-plan.md): what has been tested on which system
- [Changelog](CHANGELOG.md)

## License

Use workctl under the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), whichever you prefer. `workctl licenses` prints both, and the notices of everything else that is in the program.
