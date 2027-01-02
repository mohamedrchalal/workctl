# Changelog

## Unreleased

- **Task braids**, a read-only view of your projects as a tree with a strand for every claim. It opens in a browser and as a plugin in Orca, and runs only on Windows. It is in [`braids/`](braids/README.md) and not part of the program or its releases.
- `workctl recover` now warns before you resume if a task awaiting review overlaps yours. It names the task and the overlapping paths in both text and JSON.
- The commit hook and `workctl verify-write` check whether an expired lease can be renewed before suggesting `workctl heartbeat`. If renewal is blocked, they tell you why.
- `workctl status` keeps the `ready` state and shows `BLOCKED` in the lease column when another task is in the way. If all queued work is blocked, `workctl ready` explains why the list is empty.
- For a one-minute lease, `workctl guide` now recommends renewing every 30 seconds.

## 0.2.1

### Protect unfinished work

**On 0.2.0, do not run `workctl gc-worktrees --apply`. Do not run `git worktree prune` when a checkout is missing, even if 0.2.0 tells you to.** Either command can discard staged work if you moved a checkout or disconnected its drive. This risk with `git worktree prune` remains after you update workctl.

- **Cleaning up one task could damage another checkout.** After removing a checkout, 0.2.0 asked Git to prune the records of missing checkouts, including their staging areas. Cleanup now leaves those records alone. If you moved a folder, move it back and run `git worktree repair` in it. If its drive is disconnected, reconnect it first.
- **Messages about a missing checkout no longer suggest `git worktree prune`.** They explain how to restore a moved folder and warn you about staged work. Where possible, they show how to inspect it before removing the record.
- **Cleanup could delete work from an unfinished merge.** This affected completed, merged tasks if Git had set edits aside for a merge in their checkout or a merge of Git notes was unfinished. `gc-worktrees` now keeps those checkouts and says how to save the work.
- **`claim` and `recover --resume` could delete a tracked file named `.worktree-lease.json.tmp`**, including edits you had not committed. Workctl uses this name for a temporary file. It now stops and tells you how to rename the project file.
- `gc-worktrees` now checks for hidden edits even when a tracked file's name differs in letter case on disk and Git was told not to compare it. Cleanup with `--include-ignored` could previously delete those edits.

**If work is already missing, act now.** In the main checkout, [`git fsck --lost-found`](https://git-scm.com/docs/git-fsck) may find file contents you staged or edits Git set aside for a merge. Look in `.git/lost-found/`. Git cannot recover edits it never stored, and it may no longer have the objects. By default, [`git gc`](https://git-scm.com/docs/git-gc) can discard unreachable objects older than two weeks. An object can already be that old when you lose the work. Settings can shorten this period, so there is no guaranteed recovery window.

### Updating on Windows

- **Running the installer during an update, or after an interrupted one, could erase the version pin** and the note workctl needs to repair the update. The installer now checks for an update in progress or an unfinished repair before writing, and tells you what to do if it cannot continue.
- `workctl update` now retries briefly when Windows reports that another program, such as a virus scanner, has a file open.

### Pause and resume

- **`workctl block` sets a task aside while you wait for an answer.** Others can then claim its files, and your edits stay in its folder. Stop editing there until you have claimed the task again.

  `workctl block <ID> --agent <NAME> --claim <IDENTITY> --reason "Question: Which currency?"`

  Once you have the answer, run `workctl reopen <ID> --reason "Use euros"`. Then `workctl recover <ID>` shows the answer and how to go on.
- **`workctl next` says what to do now.** Run it anywhere in a task checkout. It suggests a next step without changing anything. For a claimed task, it also shows who holds it and any answer recorded when it was reopened.
- If `workctl init` needs to run in another folder because the target branch is checked out there, it now tells you to repeat the same command there. The old advice left out any `--check` you had given.

### Updating from 0.2.0

**You can update while agents are working.** Claims, reviews and blocked tasks carry over without a ledger migration. Agents that share an installed copy use the new version the next time they run it.

- **If you used the installer**, run `workctl update` for the latest version once 0.2.1 is on the [releases page](https://github.com/mohamedrchalal/workctl/releases). If you pinned a version, run `workctl update --unpin` first. To install 0.2.1 and stay on it, use `workctl update --to 0.2.1` instead. See [Updating](docs/installing.md#update).
- **If you built workctl yourself**, use `--tag v0.2.1` in the [build command](README.md#installing) once the release is available. `workctl update` does not change such a copy.

If both versions work in one repository for a while, clean up and reopen blocked tasks only with 0.2.1. The old one has the faults above, lacks `block` and `next`, and can reopen a blocked task without an answer.

## 0.2.0 (2027-01-02)

The first release. Builds from before it call themselves 0.1.0 or 0.2.0.

- Programs for Windows on x86_64, macOS on Apple silicon and Intel, and Linux on x86_64 and arm64. **On Intel Macs and on Linux on arm64, workctl had never run before this release.** For Windows and Linux on x86_64 and for macOS on Apple silicon, tests are scheduled for every pull request and every push to `main`.
- Updates happen only when you run `workctl update`, because the project has no signing key yet.

### Changed: action needed

**Before you switch.** Let agents finish with the old copy first, or let their claims expire and recover them, because some of the older builds made claims without an identity. Then replace every copy from before the release, whatever version it names. See *The ledger* below for the reason.

Finishing and handing back:

- **`heartbeat`, `finish` and `verify-write` require your claim identity** through `--claim` or `WORKCTL_CLAIM`. `claim` prints it once.
- **`finish` refuses uncommitted work**, an unfinished merge, and a commit that the target branch already contains. `--allow-dirty` and `--allow-empty` override this and are recorded. A checkout that cannot be read is refused without an override.
- **`finish` and `heartbeat` refuse an expired claim** if somebody else has claimed overlapping work since. Before, `finish` accepted it.
- **`reopen` refuses a task that somebody is reviewing**, unless you pass the identity of that review, or `--force` with a `--reason`.

Reviewing:

- **`integrate claim` prints a review identity.** `heartbeat`, `release`, `verify` and `publish` under `integrate` require it through `--review` or `WORKCTL_REVIEW`. `--fence` is optional now and compared if you give it. A review that an older version claimed can be released with `--fence`, or expires.
- **`integrate verify` and `integrate publish` compare the changed files with the task's scope** and with the protected files. Files outside the scope need `verify --allow-out-of-scope "<REASON>"`. Protected files need a task that was added with `--hotspot`, without an override. Until now, only `verify-write` compared them.

Claiming and adding:

- **`claim` refuses an expired or reopened task whose checkout has unfinished work.** It used to take it over silently.
- **`claim` refuses an existing directory that is not the task's own worktree.** It used to accept any directory.
- **`claim` refuses an existing `task/<id>` branch with commits that workctl has no record of.** `--adopt-branch` accepts them. Where the disk ignores letter case, as on Windows, it also refuses if two branches differ from that name at most in letter case, such as `Task/<id>` and `task/<id>`, and one would hide commits of the other. That blocker is `ambiguous_branch`, and the message lists the steps that keep every commit.
- **`add` refuses scopes** that start with a slash or a drive, contain `..`, point into `.git`, or use braces. Such scopes on tasks added earlier keep working as far as they can be understood.
- **Letter case no longer separates tasks.** `Docs/**` and `docs/**` overlap, and `Package.json` is protected if `package.json` is. The scope check of a commit still needs the exact spelling.
- **Task IDs** may contain only letters, digits, `-`, `_` and single `.` characters, must start with a letter or digit, and may not differ only by case.
- Worktrees are created beside the primary checkout, wherever `claim` runs. It used to depend on the directory you were in.

Cleaning up:

- **`gc-worktrees` keeps a checkout with ignored files**, such as `.env`, and lists them. `--include-ignored` accepts them, and the setting `disposable_files` names those that never matter. The `rust` profile has `target/**` there.
- **It also keeps** checkouts that are not at the recorded place, and those that contain another repository or worktree, a junction or folder link on Windows, or a folder that cannot be read. There is no override.
- It exits with 1 if a removal failed.

Configuration:

- **`workctl.toml` is a protected file in every repository**, with or without one. A task needs `--hotspot` to add or change it.
- **A repository that already has an unrelated `workctl.toml`** at its root on `main` must rename it. workctl now reads it and refuses to continue if it is invalid.

Output that programs read:

- **`doctor --json` has a `schema_version`, which is 2.** Before, it had none. The finding `lease_unintegrated_in_review` is gone, because waiting for a reviewer is not a fault. There is a `config` object, a `config` category, `unreadable_worktrees` with a `worktree_unreadable` error, and warnings about overlap with work in review. Clients that reject unknown fields or kinds must be updated.
- `summary` also prints a section `recover`, tasks that wait for a review, warnings, and how many ready tasks cannot be claimed now.
- Integration events record `target_branch`. Verification events also record `checks` and `config_oid`, and have `cargo_target_dir` only under the `rust` profile.

The ledger:

- **It has a format number now, 1.** A copy refuses a ledger with a higher number than it knows. The first command that writes upgrades an older ledger. Commands that only read never create or upgrade one, and that now includes `status`, `context` and `integrate status`.
- **Some builds from before the release do not look at that number.** They call themselves 0.1.0 or 0.2.0, as those do that look at it. They can still open an upgraded ledger and write to it, some of them without identities, scope checks at review, `workctl.toml`, the target branch or trust. workctl cannot prevent that. Replace all copies from before the release, and do not mix them with this version on one ledger.

Installing:

- The installers put their folder at the front of your `PATH`, on Windows at the front of the one of your user account, which comes after the one of the system. They name every other copy of workctl that they find there. The one for Linux and macOS changes no profile if the folder is on your `PATH` already, if it does not know your shell, or if it cannot write the profile.

### Added

- **`workctl init` sets up the checks.** At a terminal it asks which command proves that the project works, suggests one that it finds, commits the answer as `workctl.toml` and approves it. `init --check "npm test"` does the same without that question. Until now, somebody had to write and commit the file, and copy a digest into `workctl trust --accept`. In a clone whose checks are not approved yet, `init` shows them and asks.
- In a repository without `main`, `workctl init` asks at a terminal whether to publish to the current branch, such as `master`.
- `workctl init` offers the commit hook at a terminal. `--hook` still installs it without a question.
- `workctl licenses` prints the licenses of workctl and the notices of everything in the released programs. A release has the same text as `LICENSES.txt`.
- `workctl guide` prints what an agent has to know to work in the repository. Telling an agent to run it is all the instruction it needs.
- A review of a project that names no check, and has no `justfile` either, says how to name one. If a check leaves files behind, `verify` names the check and the files.
- `workctl init --hook` installs a `pre-commit` hook that runs `verify-write` in task checkouts and lets all other commits pass. It never changes a hook that somebody else wrote. `git commit --no-verify` skips it, as any hook, and Git does not run it for a merge without conflicts. A refusal on a detached HEAD says how to get back to the task's branch, also in the middle of a merge, `git am`, cherry-pick or revert.
- An integrator can commit a merge candidate in the task's checkout, on a detached HEAD, while the hook is installed.
- `claim`, `ready`, `explain`, `summary` and `doctor` warn about overlap with work that waits for a review. It blocks nothing.
- Reviews by an agent who held the task are marked as self-reviews. The setting `self_review = false` refuses them. Agents are compared by the names they give.
- `verify` says how many ignored files were there during the checks, because they can influence the result.
- `workctl version --json` prints the version and the ledger format. `workctl timeline <ID>` is short for `timeline --task <ID>`.
- `init` offers to create a Git repository where there is none. `--create-repo` is the answer for callers without a terminal. In a folder inside another repository it refuses and names that repository, where earlier builds set up the outer one without a word. If the folder should have a repository of its own, run `git init` there first, then `workctl init`.
- `init` makes an empty first commit in a repository without any, and points out a missing `main`.
- `workctl update` installs released binaries after checking their SHA-256, with `--check`, `--to`, `--rollback`, `--unpin` and `--auto on|off`. It works only for copies made by the new installers, `scripts/install.sh` and `scripts/install.ps1`. An interrupted update is repaired by the next `update` command.
- Releases can be signed with a key that is kept off GitHub. **The project has no key yet.** Until it has one, `update` detects only damage, not a forged release, and automatic updates are refused. See [Releasing](docs/releasing.md#the-signing-key).
- GitHub Actions workflows that schedule the tests on Linux, macOS and Windows for every pull request and every change to `main`, and draft a release for a version tag.
- `workctl recover <ID>` inspects interrupted work without changing it. `--resume` hands it to a new owner in place.
- `recovery_required` status in `ready --all`, `explain`, `status`, `summary`, `doctor` and the dashboard, all from one decision function.
- `claim --json` and `recover --json`, both with `schema_version`.
- `doctor` reports lease files that disagree with the ledger.
- `cargo run --example recovery_demo`.
- `workctl.toml` configures the target branch, checkout location, lease length, protected files, checks and spec checks. The copy in force is the one at the tip of the target branch. See the README.
- A `generic` profile for repositories without Rust. Neither Cargo nor `just` needs to be installed.
- `workctl init --target <BRANCH>` chooses the branch that work is published to.
- `workctl config` shows the settings in force and their origin. `--check` validates a file before you commit it, and `--json` has a `schema_version`.
- `workctl trust` reviews, approves and withdraws the checks that a repository supplies. They never run before that. A merge that changes them ends the approval, and `integrate publish`, `integrate claim` and `summary` then say so.
- A `config` blocker in `ready --all`, `explain`, `recover` and the dashboard, a `config` line in `summary` and a `config` section in `doctor` when the configuration is unusable.

### Fixed

- **Cleaning up a checkout with a Windows junction deleted files behind it**, outside the checkout.
- **`git add .` in a task checkout staged the lease file** unless `.gitignore` listed it. `init`, `claim` and `recover --resume` now ignore it through `.git/info/exclude`.
- Outside a repository, or in one without commits, commands failed with a raw Git message. They now name `workctl init`.
- `verify-write` ignored the old path of a rename, so a move could remove a file outside the task's scope. It also ignored files whose type changed, and rejected valid names that Git prints quoted.
- `doctor` and `gc-worktrees` could refresh a worktree's Git index while claiming to be read-only.
- A failed claim no longer clears the previous owner. The ledger now changes last.
- **Publishing could overwrite an ignored local file** when the candidate added the same name in another case, on disks that ignore case. It is now refused, as it already was for identical names.
- **Unfinished work in a folder that Git cannot open was reported as clean**, for example past the path limit on Windows. `claim`, `recover --resume`, `integrate verify`, `integrate publish` and `gc-worktrees` now refuse or skip such a checkout and show Git's message. On Windows, `git config core.longpaths true` usually makes it readable.
- **Every command crashed when its reader stopped early**, as in `workctl summary | head -1`, and returned 101 although its work was done. `init --target` could stop before it set the target. Commands now finish normally. A claim that cannot print its identity fails and says so.
- Commands that write wait for up to 60 seconds for another one, such as a publication, and then fail with a message that says so. They gave up earlier. The message names the time that really passed. It used to claim 60 seconds also if SQLite had refused at once.
- **Commands that created the ledger of a clone at the same moment could fail**, for example several `init` or `add`, with `failed to configure SQLite WAL pragmas`. They now wait for each other.
- Commands that only read, such as `ready`, showed `no such table: tasks` while another command was creating the ledger, or after that had failed. They now say that there is no ledger yet and name `workctl init`. If the command that created it was killed, they showed `attempt to write a readonly database`. They now say that a command was interrupted and that `workctl init` repairs it.
- Git's replacement objects and grafts no longer influence what workctl reads, so they cannot hide a change from a review.
- Checks and builds that workctl starts no longer inherit the claim or review identity.
- `add` with an ID that exists showed a database error. It now says that the task exists.
- On Windows, `claim` and `init` printed paths with both `/` and `\`. They now use `/`, and new checkouts are recorded that way.
- `integrate heartbeat` and `integrate release` printed nothing. They now confirm what they did.
- `scripts/workctl` was not executable after a clone on Linux or macOS.
- `exec-build -- npm` and other `.cmd` or `.bat` tools could not be started on Windows without their ending.
- **A claim could fail because of another one.** While Git creates a checkout, its HEAD names no commit for a moment, and `claim` and `init` stopped with `bad object worktrees/…/HEAD`. A damaged checkout stopped every claim in the repository like that. They no longer look at other checkouts for this.
- Any command could fail, rarely, with `failed to read …/locked` or `…/commondir`, because `git worktree list` and `git worktree add` stop at a checkout that somebody is just creating. workctl now tries again.
- **A task that somebody was just claiming was shown as damaged.** `ready`, `explain`, `recover`, `status`, `summary`, `doctor` and the dashboard said that it needs recovery, because the files in its checkout were not all there yet, or because the new owner had begun to work. They now say that somebody is claiming it and to look again. `doctor` also reported the lease file of a task that was changing hands, and the target branch's checkout during a publication.
- `recover` gives advice about the branch, not the checkout, if Git cannot read a task's branch.
- One unreadable worktree no longer stops `doctor` and `gc-worktrees` from reporting the others.
- Commands start fewer Git processes than earlier builds of this version. Counted in a small repository: 6 instead of 12 for `verify-write --hook` in a task checkout, 24 instead of 30 for `claim`, 9 instead of 12 for `summary`. `explain <ID>` inspects only the checkout of that task, which makes 10 instead of 69 with 30 expired claims.

### Compatibility

- Without a `workctl.toml`, the target branch, checkout location, lease length, checks and Cargo isolation are unchanged.
- The ledger gains nullable columns (`tasks.claim_token`, `tasks.claim_rules`, and in `integration_leases` `target_branch`, `lease_secs`, `review_token`, `self_review`, `allowed_reason` and `allowed_paths`) and a `settings` table.
- Without a hook, commits are checked only when an agent runs `verify-write`, as before.
- `claim_reverted` events are no longer written. Existing ones still display.
