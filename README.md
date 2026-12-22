# workctl

Run Claude, Codex and other coding agents against one Git repository without them overwriting each other. workctl gives each task its own worktree and a lease, keeps overlapping work apart, hands over unfinished work when an agent stops, and merges only what was verified against the current main branch.

Everything is local: one binary, one SQLite file inside your repository's Git directory, no accounts and no network access.

> **Status:** private development snapshot. The name, license and release are undecided. Nothing has been published.

## What it does

| Situation | What happens |
| --- | --- |
| Two agents want the same files | The second claim is refused, naming the task, agent, paths and time left. |
| An agent stops halfway | Its staged, unstaged and untracked work stays put. The task shows as *needs recovery* until someone reviews and resumes it. |
| The stopped agent wakes up later | Its old claim can no longer renew, finish or pass a write check, even under the same agent name. |
| Main moves after a review | The verified candidate is refused until it is verified again. |

## Build

You need Git, a recent stable Rust toolchain and a C compiler for the bundled SQLite. The integration tests also use [`just`](https://github.com/casey/just).

```sh
cargo build --locked
cargo test --locked
cargo run --locked --example recovery_demo   # the recovery story, in a temporary repository
```

The binary is `target/debug/workctl`, or `target\debug\workctl.exe` on Windows. The examples below assume it is on your `PATH`.

## Quickstart

Run this in a repository with at least one commit on `main`. Task worktrees are created beside it, as `../wt-<task>`.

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
workctl heartbeat CART-1 --agent claude-1    # leases last 30 minutes
workctl finish CART-1 --agent claude-1 --summary "Rounds half up"
```

A reviewer then runs `workctl integrate claim`, `verify` and `publish`. See `workctl integrate --help`.

Watch everything with `workctl summary`, or open the read-only dashboard with `workctl dashboard`.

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

## Limits

- **Cooperative.** Leases coordinate tools that use workctl. They cannot stop another process from writing to a file, and `verify-write` protects commits only if your agent or a Git hook runs it.
- **Identity, not security.** Anyone who can read the SQLite file can read the current claim identity.
- **A lost identity cannot be reprinted.** Wait for the lease to expire, then recover the task.
- **Ignored files are not counted** as unfinished work. They stay in place.
- **One machine.** The SQLite file must not be shared over a network drive.
- **Rust-flavored defaults.** The target branch is `main`, verification runs `just check` and `just test`, and the protected-file list is built in. Making these configurable is next.

## Documentation

- [Design](docs/intent/workctl/workctl-design.md), including the transfer sequence and what each interruption leaves behind
- [Specification](docs/intent/workctl/workctl-specs.md), whose IDs are referenced by the code and checked by `workctl spec-check`
- [Changelog](CHANGELOG.md)
