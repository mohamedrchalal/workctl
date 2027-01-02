# Working on workctl

Already on a task, or not sure? Run `scripts/workctl next` in its folder.

This repository is developed with workctl itself. Several agents share it, so take a task before you change a file.

## Which binary

Run `scripts/workctl` (`scripts\workctl.cmd` in PowerShell or cmd). It starts the copy in `<git common dir>/bin`, which was built from the target branch. **Never coordinate with `target/debug/workctl` or `cargo run`.** That is the program you are changing: it can be broken, it can write a newer ledger, and on Windows a running copy blocks your own build.

Called by its full path, the script also works from a folder in no repository. It then acts in the checkout that it belongs to.

The target branch is a setting and not always `main`. `scripts/workctl config` shows it, with the checks in force.

## A task from start to finish

```sh
scripts/workctl ready                                  # what can be claimed
scripts/workctl claim <ID> --agent <you>               # prints your claim identity once; keep it
cd ../wt-<id>                                          # your checkout. Edit only here
git add <files>
WORKCTL_CLAIM=<identity> git commit                    # a hook runs `verify-write`, which needs the identity
scripts/workctl heartbeat <ID> --agent <you> --claim <identity>   # leases last two hours here
scripts/workctl finish <ID> --agent <you> --claim <identity> --summary "<handoff>"
```

In PowerShell, set the identity first: `$env:WORKCTL_CLAIM = "<identity>"`. `finish` refuses uncommitted work.

## A review

A different agent reviews, in the task's checkout. Prepare a merge candidate on a detached HEAD, so that no branch moves:

```sh
cd ../wt-<id>
git switch --detach <target>
git merge --no-ff task/<id>
scripts/workctl integrate claim <ID> --agent <you> --candidate HEAD   # prints your review identity once
scripts/workctl integrate verify <ID> --agent <you> --review <identity>
scripts/workctl integrate publish <ID> --agent <you> --review <identity>
```

- Every command after `claim` needs the identity: `heartbeat`, `release`, `verify` and `publish`. `WORKCTL_REVIEW=<identity>` works too.
- `verify` runs the checks and compares the candidate with the task's scope. `publish` moves the target branch.
- On a detached HEAD the hook allows only commits that contain what was submitted, for a task in review. While somebody holds the review, it also needs `WORKCTL_REVIEW`.
- The review is for one candidate. If you change it, or the target branch moves, `release` the review, prepare the candidate again and claim again.

## For the coordinator only

- After a merge that changes workctl: `cargo run --locked --example self_install`, in any checkout. It builds the tip of the target branch and replaces the copy, also while the old one runs. That one stays beside it as `workctl-previous`, in case you have to put it back, and `workctl-format-<n>-backup.db` next to the ledger is the ledger as it was then.
- After a merge that changes the checks in `workctl.toml`: read them with `scripts/workctl trust` and approve them. Until then `verify` runs none.
- In a new clone there is no copy yet, and no ledger that knows the target branch. Switch to that branch, so that it exists in the clone, and name it both times:

  ```sh
  git switch <target>
  cargo run --locked --example self_install -- <target>
  scripts/workctl init --hook --target <target>
  ```

  Then approve the checks as above.

## Rules

- Change only files in your task's scope. If you need another file, stop and say so.
- Tests must stay in their own temporary directory. They never touch this repository, its ledger, your home directory, `PATH` or the registry.
- Tests start programs only with `command::at` from `tests/support/command.rs`, which hides your claim and your repository from them.
- Never run `gc-worktrees --apply`, an installer or `workctl update` against real directories.
- Every behavior has a `WCTL-…` ID in `docs/intent/workctl/workctl-specs.md` and a `// @spec` comment at its code and test.
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked --no-fail-fast`, `cargo run --locked -- spec-check` and `node braids/check.mjs` must pass. The last one tests Task braids, needs Node 24 or newer, and on other systems than Windows only says that it ran nothing. A new check belongs in `workctl.toml`, in `ci.yml` and here.
