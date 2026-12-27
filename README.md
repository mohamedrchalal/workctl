# workctl

Run Claude, Codex and other coding agents against one Git repository without them overwriting each other. workctl gives each task its own worktree and a lease, keeps overlapping work apart, hands over unfinished work when an agent stops, and merges only what was verified against the current target branch. It works for any language.

Everything is local: one binary, one SQLite file inside your repository's Git directory, no accounts and no network access.

> **Status:** private development snapshot. The name, license and release are undecided. Nothing has been published.

## What it does

| Situation | What happens |
| --- | --- |
| Two agents want the same files | The second claim is refused, naming the task, agent, paths and time left. |
| An agent stops halfway | Its staged, unstaged and untracked work stays put. The task shows as *needs recovery* until someone reviews and resumes it. |
| The stopped agent wakes up later | Its old claim can no longer renew, finish or pass a write check, even under the same agent name. |
| The target branch moves after a review | The verified candidate is refused until it is verified again. |

## Build

You need Git, a recent stable Rust toolchain and a C compiler for the bundled SQLite. The integration tests also use [`just`](https://github.com/casey/just). Once built, the binary needs only Git and whatever your own checks use.

```sh
cargo build --locked
cargo test --locked
cargo run --locked --example recovery_demo   # the recovery story, in a temporary repository
```

The binary is `target/debug/workctl`, or `target\debug\workctl.exe` on Windows. The examples below assume it is on your `PATH`.

## Quickstart

Run this in a repository with at least one commit on `main`. Task worktrees are created beside it, as `../wt-<task>`. For another branch, or a project that does not use Cargo and `just`, see [Configuration](#configuration).

```sh
echo .worktree-lease.json >> .gitignore      # then commit it
workctl init
workctl add CART-1 --segment cart --title "Round totals" --scope "src/cart/**"
workctl claim CART-1 --agent claude-1
```

`claim` prints a **claim identity** once. It proves that you are the one holding this claim, so keep it in the environment of the process doing the work:

```sh
export WORKCTL_CLAIM=f1-...                  # PowerShell: $env:WORKCTL_CLAIM = "f1-..."
cd ../wt-cart-1
# edit and git add
workctl verify-write                         # also works as a pre-commit hook
git commit -m "Round totals"
workctl heartbeat CART-1 --agent claude-1    # leases last 30 minutes by default
workctl finish CART-1 --agent claude-1 --summary "Rounds half up"
```

A reviewer then runs `workctl integrate claim`, `verify` and `publish`. See `workctl integrate --help`.

Watch everything with `workctl summary`, or open the read-only dashboard with `workctl dashboard`.

## Agent flow

Open the local URL printed by `workctl dashboard`. Select **Demo** for an in-memory simulation, or open `crates/workctl/src/dashboard/assets/index.html` directly for the same demo offline. Refresh restarts the simulation. Replies in the demo affect only that browser tab.

The live map refreshes every five seconds while visible. Select the queue to see claimable tasks or an agent to inspect its assignment. Mint routes show work, violet routes show submissions, and amber routes mark questions and other interventions. Motion represents assignment state. It does not measure progress. **Pause motion** leaves live updates on. The map also respects reduced motion.

For a question at handoff, start the submission summary with `Question: ` followed by the question. Only use `finish` when work is ready for review. The dashboard surfaces these questions under **Needs input** and can copy a reply to paste into the agent chat. It cannot message agents, resolve requests, or change leases. A question remains visible while the task is in review or blocked.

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

Review the changes, then resume this work in place.
  workctl recover CART-1 --resume --agent "<AGENT>" --fence 1 --state 48d6dbba27a5b90a --reason "<REASON>"
```

Inspection changes nothing. Resuming moves ownership and nothing else: no reset, clean, stash or commit. If the claim or any file changed after the inspection, it stops and asks you to look again. If it is interrupted, run the same command again.

If the checkout is not what workctl expects, such as another repository, a link, the wrong branch or a missing directory, it says so and does not write there.

An expired task with a clean checkout needs none of this. Claim it as usual.

## Configuration

Without a configuration file, workctl publishes to `main`, runs `just check` and `just test`, and protects a built-in list of Rust project files. To change that, commit a `workctl.toml` at the root of the repository:

```toml
schema_version = 1
profile = "generic"                  # or "rust", which keeps the built-in behavior as defaults

target_branch = "develop"
worktree_path = "../wt-{id}"         # relative to the primary checkout
lease_minutes = 45
protected_files = ["package.json", "package-lock.json", "infra/**"]
checks = [["npm", "run", "lint"], ["npm", "test"]]
```

Only `schema_version` and `profile` are required. The `generic` profile assumes no toolchain: it has no protected files and no checks until you list them. The `rust` profile fills in today's defaults and also accepts `spec_check = false`.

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

Approval is stored in the ledger inside your Git directory. It is never committed, pushed or cloned. If a command, an argument or the order changes, the new list needs approval. The built-in `just` checks come from workctl and need none.

### Changing the file later

- An active claim keeps the lease length and protected files it started with. The next claim gets the new ones.
- Existing checkouts stay where they are. A new `worktree_path` applies only to tasks without one. A location inside the repository must be ignored by Git.
- An unknown or invalid setting stops new claims, reviews and verification with a message that names it. Agents that already hold a claim can renew, commit and finish.
- Fix a broken file by committing directly to the target branch. A review cannot publish one that would break it.

## Limits

- **Cooperative.** Leases coordinate tools that use workctl. They cannot stop another process from writing to a file, and `verify-write` protects commits only if your agent or a Git hook runs it.
- **Identity, not security.** Anyone who can read the SQLite file can read the current claim identity.
- **A lost identity cannot be reprinted.** Wait for the lease to expire, then recover the task.
- **Ignored files are not counted** as unfinished work. They stay in place.
- **One machine.** The SQLite file must not be shared over a network drive.
- **Trust covers the command, not what it runs.** Approving `npm test` approves whatever `package.json` says at the time, including in a candidate you have not read. Checks run with your permissions and no sandbox.
- **Trust is cooperative too.** Any process that can run workctl as you can also run `workctl trust --accept`.
- **No shell for checks.** Each check is a program with exact arguments. For pipes or variables, call a script. On Windows, `.cmd` and `.bat` programs such as `npm` still pass through `cmd.exe`.
- **Simple patterns.** `protected_files` understands `*`, `?` and `**`, relative to the repository root.

## Documentation

- [Design](docs/intent/workctl/workctl-design.md), including the transfer sequence and what each interruption leaves behind
- [Specification](docs/intent/workctl/workctl-specs.md), whose IDs are referenced by the code and checked by `workctl spec-check`
- [Changelog](CHANGELOG.md)
