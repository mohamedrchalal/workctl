# workctl

Let separate coding agents work on one project together. A Claude Code session in one terminal, Codex in another and an agent that some other tool started need no common orchestrator, and need not know about each other. Any agent that can run a command on your machine can join.

They coordinate through one shared list of tasks in your Git repository. Each agent sees what is ready, takes a task, works in a checkout of its own and hands the result over for review. If one stops halfway, another can pick up its work. Only work that passed your checks against the current target branch is published. It works for any language.

workctl does not start agents, assign work or talk to a model. You, your agents or an orchestrator do that, and all of them use the same few commands.

Everything stays on your machine: one binary, one SQLite file inside your repository's Git directory, no accounts. Only `workctl update`, and automatic updates if you turn them on, use the network.

> **Status:** private development snapshot. The name, license and release are undecided. Nothing has been published.

## What it does

| When | What happens |
| --- | --- |
| Agents from different tools join a project | They see the same tasks, owners and history. `ready`, `claim` and `recover` also print JSON for scripts and orchestrators. |
| A task builds on another one | It cannot be claimed until the task it depends on is done. |
| An agent takes a task | It gets its own Git worktree and branch, and a lease that others can see. |
| An agent stops halfway | Its staged, unstaged and untracked work stays put. The task shows as *needs recovery* until someone reviews and resumes it. |
| An agent finishes | The task waits for review. A reviewer pins the exact commit, runs your checks on it and publishes it. |

These safeguards keep them out of each other's way:

- **Overlapping files.** Every task names the files it may change. While one is claimed, a claim on a task that overlaps it is refused, naming the task, agent, paths and time left.
- **Late returns.** When an agent that lost its task wakes up, its old claim can no longer renew, finish or pass a write check, even under the same agent name.
- **A moving target.** If the target branch moves after a review, the verified candidate is refused until it is verified again.

## Install

You need Git 2.31 or later. **There is no release to download yet**, so for now build workctl once from this repository. That takes a recent stable Rust toolchain and a C compiler for the bundled SQLite:

```sh
cargo install --locked --path crates/workctl   # puts workctl in ~/.cargo/bin, which Rust adds to your PATH
```

An installer for prebuilt binaries, with checksums, updates, pinning and rollback, is ready for the first release. [Installing and updating](docs/installing.md) describes it.

## Quickstart

Run this in your project:

```sh
workctl init
workctl add CART-1 --segment cart --title "Round totals" --scope "src/cart/**"
workctl claim CART-1 --agent claude-1
```

`init` does the setup that is still missing, and is safe to repeat:

- **No Git repository?** It asks whether to create one. An agent without a terminal is told to ask you, and then runs `workctl init --create-repo`.
- **No commits?** It makes an empty first commit. Your files stay uncommitted, and agents see only committed work, so commit what they need.
- **Lease files** are ignored through `.git/info/exclude`. Your `.gitignore` is not changed.

`claim` creates the task's worktree and branch, `../wt-cart-1` on `task/cart-1`, from the tip of `main`. For another branch, or a project that does not use Cargo and `just`, see [Configuration](#configuration).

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

## Development

```sh
cargo build --locked                         # target/debug/workctl
cargo test --locked                          # also needs just (https://github.com/casey/just) and curl
cargo run --locked --example recovery_demo   # the recovery story, in a temporary repository
```

Once built, the binary needs only Git and whatever your own checks use. Updates also need `curl`, or the GitHub CLI.

## Documentation

- [Installing and updating](docs/installing.md)
- [Releasing](docs/releasing.md), for maintainers
- [Design](docs/intent/workctl/workctl-design.md), including the transfer sequence and what each interruption leaves behind
- [Specification](docs/intent/workctl/workctl-specs.md), whose IDs are referenced by the code and checked by `workctl spec-check`
- [Changelog](CHANGELOG.md)
