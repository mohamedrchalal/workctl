# Changelog

## Unreleased

### Added

- `workctl recover <ID>` inspects interrupted work without changing it. `--resume` hands it to a new owner in place.
- `recovery_required` status in `ready --all`, `explain`, `status`, `summary`, `doctor` and the dashboard, all from one decision function.
- `claim --json` and `recover --json`, both with `schema_version`.
- `doctor` reports lease files that disagree with the ledger.
- `cargo run --example recovery_demo`.

### Changed: action needed

- **`heartbeat`, `finish` and `verify-write` require your claim identity** through `--claim` or `WORKCTL_CLAIM`. `claim` prints it once.
- **`claim` refuses an expired or reopened task whose checkout has unfinished work.** It used to take it over silently.
- **`claim` refuses an existing directory that is not the task's own worktree.** It used to accept any directory.
- **Task IDs** may contain only letters, digits, `-`, `_` and single `.` characters, must start with a letter or digit, and may not differ only by case.
- Worktrees are created beside the primary checkout, wherever `claim` runs. It used to depend on the directory you were in.
- A lease that already expired can be renewed only if no newer claim conflicts with it.
- `summary` prints a fifth section, `recover`.

### Fixed

- `verify-write` ignored the old path of a rename, so a move could remove a file outside the task's scope. It also ignored files whose type changed, and rejected valid names that Git prints quoted.
- `doctor` and `gc-worktrees` could refresh a worktree's Git index while claiming to be read-only.
- A failed claim no longer clears the previous owner. The ledger now changes last.

### Compatibility

- The ledger gains one nullable column, `tasks.claim_token`, on the first command that writes. Read-only commands never migrate.
- Claims made by an older version have no identity. Let them finish with the old binary first, or let them expire and recover them.
- Do not mix old and new binaries on one ledger. An old binary does not check identities.
- `claim_reverted` events are no longer written. Existing ones still display.
