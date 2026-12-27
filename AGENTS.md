# Working on workctl

This repository is developed with workctl itself. Several agents share it, so take a task before you change a file.

## Which binary

Run `scripts/workctl` (`scripts\workctl.cmd` in PowerShell or cmd). It starts the copy in `<git common dir>/bin`, which was built from the target branch. **Never coordinate with `target/debug/workctl` or `cargo run`.** That is the program you are changing: it can be broken, it can write a newer ledger, and on Windows a running copy blocks your own build.

## A task from start to finish

```sh
scripts/workctl ready                                  # what can be claimed
scripts/workctl claim <ID> --agent <you>               # prints your claim identity once; keep it
cd ../wt-<id>                                          # your checkout. Edit only here
git add <files>
scripts/workctl verify-write --claim <identity>        # before every commit
git commit
scripts/workctl heartbeat <ID> --agent <you> --claim <identity>   # leases last two hours here
scripts/workctl finish <ID> --agent <you> --claim <identity> --summary "<handoff>"
```

A different agent reviews with `scripts/workctl integrate claim`, `verify` and `publish`.

## Rules

- Change only files in your task's scope. If you need another file, stop and say so.
- Tests must stay in their own temporary directory. They never touch this repository, its ledger, your home directory, `PATH` or the registry.
- Never run `gc-worktrees --apply`, an installer or `workctl update` against real directories.
- Every behavior has a `WCTL-…` ID in `docs/intent/workctl/workctl-specs.md` and a `// @spec` comment at its code and test.
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` must pass.
