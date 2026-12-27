# Changelog

## Unreleased

### Added

- `init` offers to create a Git repository where there is none. `--create-repo` is the answer for callers without a terminal.
- `init` makes an empty first commit in a repository without any, and points out a missing `main`.
- `workctl update` installs released binaries after checking their SHA-256, with `--check`, `--to`, `--rollback`, `--unpin` and `--auto on|off`. It works only for copies made by the new installers, `scripts/install.sh` and `scripts/install.ps1`. **There is no release yet.**
- GitHub Actions workflows that test every change to `main` on Linux, macOS and Windows, and draft a release for a version tag.
- `workctl recover <ID>` inspects interrupted work without changing it. `--resume` hands it to a new owner in place.
- `recovery_required` status in `ready --all`, `explain`, `status`, `summary`, `doctor` and the dashboard, all from one decision function.
- `claim --json` and `recover --json`, both with `schema_version`.
- `doctor` reports lease files that disagree with the ledger.
- `cargo run --example recovery_demo`.
- `workctl.toml` configures the target branch, checkout location, lease length, protected files, checks and spec checks. The copy in force is the one at the tip of the target branch. See the README.
- A `generic` profile for repositories without Rust. Neither Cargo nor `just` needs to be installed.
- `workctl init --target <BRANCH>` chooses the branch that work is published to.
- `workctl config` shows the settings in force and their origin. `--check` validates a file before you commit it, and `--json` has a `schema_version`.
- `workctl trust` reviews, approves and withdraws the checks that a repository supplies. They never run before that.
- A `config` blocker in `ready --all`, `explain`, `recover` and the dashboard, a `config` line in `summary` and a `config` section in `doctor` when the configuration is unusable.

### Changed: action needed

- **`heartbeat`, `finish` and `verify-write` require your claim identity** through `--claim` or `WORKCTL_CLAIM`. `claim` prints it once.
- **`claim` refuses an expired or reopened task whose checkout has unfinished work.** It used to take it over silently.
- **`claim` refuses an existing directory that is not the task's own worktree.** It used to accept any directory.
- **Task IDs** may contain only letters, digits, `-`, `_` and single `.` characters, must start with a letter or digit, and may not differ only by case.
- Worktrees are created beside the primary checkout, wherever `claim` runs. It used to depend on the directory you were in.
- A lease that already expired can be renewed only if no newer claim conflicts with it.
- `summary` prints a fifth section, `recover`.
- **`workctl.toml` is a protected file in every repository**, with or without one. A task needs `--hotspot` to add or change it.
- **A repository that already has an unrelated `workctl.toml`** at its root on `main` must rename it. workctl now reads it and refuses to continue if it is invalid.
- `doctor --json` has a new `config` object, and its findings a new `config` category. It also lists `unreadable_worktrees`, with a `worktree_unreadable` error. Clients that reject unknown fields or blocker kinds must be updated.
- Integration events record `target_branch`. Verification events also record `checks` and `config_oid`, and have `cargo_target_dir` only under the `rust` profile.

### Fixed

- **`git add .` in a task checkout staged the lease file** unless `.gitignore` listed it. `init`, `claim` and `recover --resume` now ignore it through `.git/info/exclude`.
- Outside a repository, or in one without commits, commands failed with a raw Git message. They now name `workctl init`.
- `verify-write` ignored the old path of a rename, so a move could remove a file outside the task's scope. It also ignored files whose type changed, and rejected valid names that Git prints quoted.
- `doctor` and `gc-worktrees` could refresh a worktree's Git index while claiming to be read-only.
- A failed claim no longer clears the previous owner. The ledger now changes last.
- **Publishing could overwrite an ignored local file** when the candidate added the same name in another case, on disks that ignore case. It is now refused, as it already was for identical names.
- **Unfinished work in a folder that Git cannot open was reported as clean**, for example past the path limit on Windows. `claim`, `recover --resume`, `integrate verify`, `integrate publish` and `gc-worktrees` now refuse or skip such a checkout and show Git's message. On Windows, `git config core.longpaths true` usually makes it readable.
- **Every command crashed when its reader stopped early**, as in `workctl summary | head -1`, and returned 101 although its work was done. `init --target` could stop before it set the target. Commands now finish normally. A claim that cannot print its identity fails and says so.
- `add` with an ID that exists showed a database error. It now says that the task exists.
- On Windows, `claim` printed checkout paths with both `/` and `\`. New checkouts are recorded with `/`.
- `integrate heartbeat` and `integrate release` printed nothing. They now confirm what they did.
- `scripts/workctl` was not executable after a clone on Linux or macOS.
- `exec-build -- npm` and other `.cmd` or `.bat` tools could not be started on Windows without their ending.
- One unreadable worktree no longer stops `doctor` and `gc-worktrees` from reporting the others.

### Compatibility

- Without a `workctl.toml`, the target branch, checkout location, lease length, checks and Cargo isolation are unchanged.
- The ledger gains nullable columns (`tasks.claim_token`, `tasks.claim_rules`, `integration_leases.target_branch`, `integration_leases.lease_secs`) and a `settings` table on the first command that writes. Read-only commands never migrate.
- Claims made by an older version have no identity. Let them finish with the old binary first, or let them expire and recover them.
- Do not mix old and new binaries on one ledger. An old binary does not check identities, and it ignores `workctl.toml`, the target branch and trust.
- `claim_reverted` events are no longer written. Existing ones still display.
